#[cfg(windows)]
use std::os::windows::io::OwnedHandle;
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
use std::process::{Child, ExitStatus};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use crate::contract::BackgroundHandle;
use crate::diagnostics as proc_diag;
use oxdock_diagnostics::DiagnosticResult;

/// Shared inner state for `ChildHandle`, enabling safe cloning.
/// The OS PID is stored separately so `kill()` can signal
/// the process without needing `&mut Child`, avoiding undefined behavior.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
struct ChildInner {
    child: Option<Child>,
    io_threads: Vec<std::thread::JoinHandle<()>>,
    reaped: bool,
    exit_status: Option<ExitStatus>,
    killed: AtomicBool,
}

#[derive(Clone)]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub struct ChildHandle {
    inner: Arc<Mutex<ChildInner>>,
    /// OS process ID: the reap sentinel guarding `kill` on both platforms,
    /// and the process-group kill key on Unix.
    pid: Arc<AtomicU32>,
    /// Windows job covering the whole spawn tree; shared across clones.
    #[cfg(windows)]
    job: Arc<OwnedHandle>,
    /// Unix parent-death supervisor (helper process plus pipe write
    /// end) behind its own lock, deliberately outside `inner`:
    /// `kill()` must disarm it immediately from deadline watchers even
    /// while a concurrent `wait()` holds `inner` across the OS wait
    /// and pump joins. The write end is held only here (close-on-exec,
    /// never handed to any spawn), so its closure by kernel process
    /// teardown on owner death is the EOF the supervisor blocks on.
    #[cfg(all(unix, not(miri)))]
    supervisor: Arc<Mutex<Option<(Child, std::io::PipeWriter)>>>,
}

impl ChildHandle {
    #[allow(clippy::disallowed_types, clippy::disallowed_methods, unused_variables)]
    pub(crate) fn new(
        child: Child,
        stdin_thread: Option<std::thread::JoinHandle<()>>,
        io_threads: Vec<std::thread::JoinHandle<()>>,
        supervised: bool,
    ) -> DiagnosticResult<Self> {
        // The stdin feeder is deliberately detached, never joined (see
        // below): it blocks reading the producer pipe, whose writers may
        // legitimately outlive a short-lived child (a session pump feeding
        // the next command), so joining would hang `wait()` forever : the
        // same reason `Drop` below never joins pump threads. The detached
        // thread ends on pipe EOF or write failure and releases its
        // handles then; it holds no lock anyone else needs (fresh reader
        // handle per spawn).
        let _ = stdin_thread;
        let pid = child.id();
        #[cfg(windows)]
        let job = match assign_job(&child, supervised) {
            Ok(job) => Arc::new(job),
            Err(err) => {
                // A live child with no job would escape teardown: end it
                // and reap it (no zombie) before surfacing the failure.
                let mut child = child;
                let _ = child.kill();
                let _ = child.wait();
                return Err(err);
            }
        };
        // Unix supervised spawns get a parent-death supervisor: a helper
        // process blocked reading a pipe whose write end only this
        // handle holds. Owner-process death (SIGKILL, crash, shell kill)
        // closes it in kernel teardown, the helper sees EOF and kills
        // the child's process group. Foreground spawns stay unarmed.
        // The helper starts after the spawn, so owner death inside the
        // spawn syscall itself is the same bounded window as the
        // Windows job assignment below.
        // Failure parity with the Windows job assignment above: a
        // supervised spawn whose enforcement cannot be armed ends the
        // just-spawned child and surfaces the error instead of running
        // it unguarded.
        #[cfg(all(unix, not(miri)))]
        let supervisor: Arc<Mutex<Option<(Child, std::io::PipeWriter)>>> = {
            let slot = if supervised {
                match spawn_supervisor(pid) {
                    Ok(pair) => Some(pair),
                    Err(err) => {
                        // End the whole tree and reap the leader:
                        // dropping `Child` alone would leave a zombie
                        // on every failed arm.
                        let mut child = child;
                        kill_tree(pid);
                        let _ = child.wait();
                        return Err(err);
                    }
                }
            } else {
                None
            };
            Arc::new(Mutex::new(slot))
        };
        Ok(Self {
            inner: Arc::new(Mutex::new(ChildInner {
                child: Some(child),
                io_threads,
                reaped: false,
                exit_status: None,
                killed: AtomicBool::new(false),
            })),
            pid: Arc::new(AtomicU32::new(pid)),
            #[cfg(windows)]
            job,
            #[cfg(all(unix, not(miri)))]
            supervisor,
        })
    }
}

impl BackgroundHandle for ChildHandle {
    fn try_wait(&mut self) -> DiagnosticResult<Option<ExitStatus>> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut child) = guard.child {
            match child.try_wait().map_err(|e| proc_diag::wait_failed(&e))? {
                Some(status) => {
                    // Same post-reap sweep as `wait`: an escapee that
                    // outlived the kill keeps the group (and the pump
                    // EOF it holds open) alive until this fires.
                    #[cfg(unix)]
                    if guard.killed.load(Ordering::SeqCst) {
                        sweep_process_group(self.pid.load(Ordering::SeqCst));
                    }
                    guard.reaped = true;
                    guard.exit_status = Some(status);
                    // Reaped: stand the parent-death enforcement down so
                    // daemon grandchildren that outlive a natural exit
                    // survive on both platforms (job close must not kill
                    // them later, nor may a stale EOF target the pgid).
                    #[cfg(all(unix, not(miri)))]
                    disarm_supervisor(&self.supervisor);
                    #[cfg(windows)]
                    clear_kill_on_close(self.job.as_ref());
                    // Zero PID to prevent killing recycled PIDs
                    self.pid.store(0, Ordering::SeqCst);
                    // Join output pumps only: their EOF is guaranteed by
                    // child exit, while the stdin feeder may legitimately
                    // outlive it (the stdin feeder is detached in `new`).
                    for thread in guard.io_threads.drain(..) {
                        let _ = thread.join();
                    }
                    guard.child = None;
                    Ok(Some(status))
                }
                None => Ok(None),
            }
        } else if guard.reaped {
            // Process already reaped : return cached exit status
            Ok(Some(
                guard
                    .exit_status
                    .unwrap_or_else(|| exit_status_from_code(0)),
            ))
        } else {
            // wait() is executing on another thread : process is still running
            Ok(None)
        }
    }

    fn wait(&mut self) -> DiagnosticResult<ExitStatus> {
        // Take the child out of the mutex. This ensures only one thread
        // performs the blocking OS wait, preventing ECHILD from dual waitpid.
        let child_opt = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.child.take()
        };

        if let Some(mut child) = child_opt {
            let status = child.wait().map_err(|e| proc_diag::wait_failed(&e))?;
            // Re-acquire lock to store result and join IO threads.
            // Output pumps only: the stdin feeder is detached in `new`
            // since its producer may outlive the child.
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // Sweep after the leader is reaped: a grandchild forked
            // between the kill's group enumeration and the leader's
            // death escaped that signal, and the group stays
            // addressable at the same pgid while any such member
            // lives. Without the sweep the pump join below stalls on
            // the escapee's inherited pipe write ends until it exits.
            #[cfg(unix)]
            if guard.killed.load(Ordering::SeqCst) {
                sweep_process_group(self.pid.load(Ordering::SeqCst));
            }
            // Reaped: stand parent-death enforcement down (see try_wait).
            #[cfg(all(unix, not(miri)))]
            disarm_supervisor(&self.supervisor);
            #[cfg(windows)]
            clear_kill_on_close(self.job.as_ref());
            // Zero PID to prevent killing recycled PIDs
            self.pid.store(0, Ordering::SeqCst);
            for thread in guard.io_threads.drain(..) {
                let _ = thread.join();
            }
            guard.reaped = true;
            guard.exit_status = Some(status);
            Ok(status)
        } else {
            // Already reaped : return cached exit status
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            Ok(guard
                .exit_status
                .unwrap_or_else(|| exit_status_from_code(0)))
        }
    }

    fn kill(&mut self) -> DiagnosticResult<()> {
        let pid = self.pid.load(Ordering::SeqCst);
        if pid == 0 {
            return Ok(());
        }
        // Flag before signaling: the reaper reads `killed` after the
        // leader dies, and must see the post-reap sweep as required even
        // if it wins the inner lock before this thread stores the flag.
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .killed
            .store(true, Ordering::SeqCst);
        #[cfg(unix)]
        kill_tree(pid);
        #[cfg(windows)]
        terminate_job(self.job.as_ref());
        // Tree already terminated by us: the supervisor must not fire
        // later against a recycled pgid.
        #[cfg(all(unix, not(miri)))]
        disarm_supervisor(&self.supervisor);
        Ok(())
    }
}

/// Kill the whole tree rooted at `pid` via its process group: a background
/// child owns its group (see `run_prepared`), so orphaned grandchildren
/// die with the direct child instead of holding pipe write ends open past
/// the kill and stalling pump EOF. Best-effort: a fully exited tree
/// reports ESRCH, which is the already-dead outcome teardown wants.
#[cfg(unix)]
fn kill_tree(pid: u32) {
    // Negative PID signals the whole process group.
    let group = -(pid as i32);
    let rc = unsafe { libc::kill(group, libc::SIGKILL) };
    if rc != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
        unsafe {
            libc::kill(pid as i32, libc::SIGKILL);
        }
    }
}

/// Spawn the Unix parent-death supervisor for a supervised child whose
/// process group id is `pgid` (supervised spawns run in their own group,
/// so pgid equals the leader pid).
///
/// The helper is a `/bin/sh` blocked in `read` on a pipe whose write end
/// only this process holds (close-on-exec, kept in the `ChildHandle`
/// supervisor slot, never handed to the target, the helper, or any
/// pump). It runs in its own process group so terminal signals to the
/// owner's foreground group (Ctrl-C `SIGINT`, `SIGHUP`) cannot kill it
/// and silently strip enforcement while the owner lives on. Kernel process
/// teardown closes that write end when the owner dies without unwinding
/// (`SIGKILL`, crash, shell kill), the helper's read hits EOF with no
/// polling, and it SIGKILLs the whole process group: leader plus any
/// grandchildren holding the group. This replaces the rejected designs:
/// Linux `PR_SET_PDEATHSIG` fires on spawning-thread exit (a short-lived
/// worker that spawned the child would kill it while the owner lives)
/// and misdetects PID-1 containers and subreapers; a `pre_exec`-forked
/// polling watchdog needs platform `sysctl`/`proc_pidinfo` structs, an
/// unbounded fd-close loop, and carries PID-reuse races. Pipe EOF is
/// process-scoped, kernel delivered, and zero-polling on every Unix.
/// The helper inherits no other descriptor: stdio is the pipe read end
/// plus nulls, and every other held fd is close-on-exec, so no pump or
/// capture EOF can be starved. Setup failure is loud, with parity to
/// Windows job assignment: the caller ends the just-spawned child and
/// surfaces the error rather than running it unguarded.
///
/// Disarm (helper SIGKILLed and reaped, write end dropped) happens at
/// reap, explicit kill, and last-clone drop in `ChildHandle`, so a
/// normal completion never leaves a live supervisor able to fire
/// against a recycled pgid; daemon grandchildren of a naturally exited
/// leader then survive, matching foreground Windows job semantics.
#[cfg(all(unix, not(miri)))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn spawn_supervisor(pgid: u32) -> DiagnosticResult<(Child, std::io::PipeWriter)> {
    use std::os::unix::process::CommandExt;

    let (reader, writer) =
        std::io::pipe().map_err(|e| proc_diag::supervisor_io_failed("pipe", &e))?;
    let script = "while IFS= read -r _; do :; done; kill -s KILL -- -$1 2>/dev/null";
    let helper = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .arg("sh")
        .arg(pgid.to_string())
        .process_group(0)
        .stdin(std::process::Stdio::from(reader))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| proc_diag::supervisor_io_failed("spawn /bin/sh", &e))?;
    Ok((helper, writer))
}

/// Stand the Unix parent-death supervisor down: take the slot first
/// (so the helper kill and reap below run outside the lock and a
/// concurrent `kill()` disarm returns immediately), kill and reap the
/// helper (so it can never act on the EOF), then drop the write end.
/// Idempotent: a second call finds nothing held.
#[cfg(all(unix, not(miri)))]
#[allow(clippy::disallowed_types)]
fn disarm_supervisor(supervisor: &Mutex<Option<(Child, std::io::PipeWriter)>>) {
    let taken = supervisor.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some((mut helper, writer)) = taken {
        let _ = helper.kill();
        let _ = helper.wait();
        drop(writer);
    }
}

/// Create an unnamed job object and assign `child` to it. Assignment
/// happens after spawn because std exposes no `CREATE_SUSPENDED` with a
/// resume handle, so a grandchild the child forks before this call would
/// join only by inheritance from an already-assigned member; the window
/// is bounded by the caller's post-spawn setup and is the same class of
/// bound std users accept. Supervised spawns set
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` BEFORE assignment, so the limit
/// is active from the moment the child joins the job: owner death in
/// the gap between assign and a later limit-set would otherwise leave
/// the tree unguarded. The kernel then terminates the tree when this
/// process dies without unwinding (job handle closed by process
/// teardown), matching the Unix supervisor killing the process group.
/// Once the leader is reaped, `clear_kill_on_close` removes the limit,
/// so `ChildHandle` drop after natural completion does not kill daemon
/// grandchildren: supervised teardown on both platforms is "whole tree
/// dies with the owner while the leader runs; survivors of a natural
/// leader exit live". Foreground spawns never set the limit.
#[cfg(windows)]
#[allow(clippy::disallowed_types)]
fn assign_job(child: &Child, supervised: bool) -> DiagnosticResult<OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        let io_err = std::io::Error::last_os_error();
        return Err(proc_diag::job_assign_io_failed("CreateJobObjectW", &io_err));
    }
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    if supervised {
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                &info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            let io_err = std::io::Error::last_os_error();
            return Err(proc_diag::job_assign_io_failed(
                "SetInformationJobObject",
                &io_err,
            ));
        }
    }
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
        let io_err = std::io::Error::last_os_error();
        return Err(proc_diag::job_assign_io_failed(
            "AssignProcessToJobObject",
            &io_err,
        ));
    }
    Ok(job)
}

/// Remove the kill-on-close limit after the leader was reaped, so the
/// job handle closing at `ChildHandle` drop cannot terminate daemon
/// grandchildren that legitimately survived a natural leader exit.
/// Best-effort: only the just-set flag is cleared (all other limit
/// fields are zero, matching what `assign_job` set).
#[cfg(windows)]
#[allow(clippy::disallowed_types)]
fn clear_kill_on_close(job: &OwnedHandle) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    let info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            &info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
    }
}

/// Terminate every current member of the job in one kernel call, and
/// mark it terminating so members created afterwards die at creation:
/// no enumeration, so the Unix fork-during-kill race class has no
/// Windows counterpart and no post-reap sweep is needed.
#[cfg(windows)]
fn terminate_job(job: &OwnedHandle) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::TerminateJobObject;

    unsafe {
        TerminateJobObject(job.as_raw_handle(), 1);
    }
}

/// Signal a killed child's process group once more after its leader has
/// been reaped. Signal delivery to the leader is deferred to its next
/// kernel transition, so a grandchild the leader forked after the first
/// kill's group enumeration escapes that signal while the leader still
/// dies. The group persists at the same pgid as long as any such member
/// lives, so this reaches the escapees that would otherwise stall pump
/// EOF. Group only, never the raw pid: the leader's pid may already be
/// recycled. Probes first with signal 0, so an already-empty group is
/// left alone instead of risking a recycled pgid.
#[cfg(unix)]
fn sweep_process_group(pid: u32) {
    if pid == 0 {
        return;
    }
    let group = -(pid as i32);
    if unsafe { libc::kill(group, 0) } != 0 {
        return;
    }
    unsafe {
        libc::kill(group, libc::SIGKILL);
    }
}

impl Drop for ChildHandle {
    fn drop(&mut self) {
        // Only the last clone (when Arc refcount is 1) runs the actual cleanup.
        if Arc::strong_count(&self.inner) > 1 {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.reaped {
            return;
        }
        // Anything but a confirmed natural exit counts as running: an
        // `Err` from `try_wait` must not disarm supervision beside a
        // live leader, so the kill-and-reap below fails closed.
        let running = guard
            .child
            .as_mut()
            .is_some_and(|child| !matches!(child.try_wait(), Ok(Some(_))));
        if running {
            // Tree kill, not `child.kill()`: a direct-child-only kill
            // leaves orphaned grandchildren holding inherited pipe write
            // ends open, and whoever joins the pumps then stalls until
            // they exit on their own.
            guard.killed.store(true, Ordering::SeqCst);
            #[cfg(unix)]
            kill_tree(self.pid.load(Ordering::SeqCst));
            #[cfg(windows)]
            terminate_job(self.job.as_ref());
            if let Some(child) = guard.child.as_mut() {
                let _ = child.wait();
            }
        }
        // Sweep when killed even if the leader already exited: an
        // escapee forked during the kill's enumeration outlives the
        // leader and keeps the group alive. Matches wait and try_wait.
        #[cfg(unix)]
        if guard.killed.load(Ordering::SeqCst) {
            sweep_process_group(self.pid.load(Ordering::SeqCst));
        }
        // Last clone dropping: never leave a live supervisor behind.
        // The reaped early return above already disarmed at reap time.
        #[cfg(all(unix, not(miri)))]
        disarm_supervisor(&self.supervisor);
        // Not explicitly killed: clear kill-on-close before the job
        // handle closes so dropping after a natural leader exit keeps
        // daemon grandchildren alive, matching the Unix disarm above.
        // The killed path already terminated the tree, so the limit
        // state there is moot.
        #[cfg(windows)]
        if !guard.killed.load(Ordering::SeqCst) {
            clear_kill_on_close(self.job.as_ref());
        }
        guard.reaped = true;
        // `io_threads` are deliberately NOT joined: a grandchild inheriting
        // the pipe can keep pump threads alive indefinitely. They terminate
        // on pipe EOF after the kill and only ever write into Arc'd buffers.
    }
}

/// Helper to create an exit status from a raw code. Used for synthetic statuses.
fn exit_status_from_code(code: i32) -> ExitStatus {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        ExitStatus::from_raw(code << 8)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::ExitStatusExt;
        ExitStatus::from_raw(code as u32)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::sweep_process_group;
    use std::os::unix::process::CommandExt;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    /// The post-escape state: the leader is reaped, but a grandchild it
    /// forked after the first kill's group enumeration still lives and
    /// keeps the group addressable. The sweep must end that group, which
    /// is what unblocks pump EOF in `wait`/`try_wait`.
    #[cfg_attr(miri, ignore = "spawns a real child process, unsupported under Miri")]
    #[test]
    fn sweep_process_group_kills_escapee_that_outlives_the_leader() {
        #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
        let mut leader = std::process::Command::new("sh")
            .arg("-c")
            // Background the sleeper so the shell can announce it: once
            // "started" is read the grandchild is guaranteed to exist in
            // the leader's group (no job control under `sh -c`, so `&`
            // keeps the same group). `wait` holds the shell alive.
            .arg("sleep 30 & echo started; wait")
            .process_group(0)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn leader");
        let pid = leader.id();
        {
            use std::io::BufRead;
            let mut line = String::new();
            let stdout = leader.stdout.as_mut().expect("leader stdout");
            std::io::BufReader::new(stdout)
                .read_line(&mut line)
                .expect("read readiness line");
            assert_eq!(line.trim(), "started");
        }
        // Leader-only signal: the sleeper escapes, exactly as it would
        // when the first group kill's enumeration raced the shell's
        // fork of it.
        unsafe {
            libc::kill(pid as i32, libc::SIGKILL);
        }
        let _ = leader.wait();
        assert_eq!(
            unsafe { libc::kill(-(pid as i32), 0) },
            0,
            "orphaned sleeper should keep the group alive"
        );
        sweep_process_group(pid);
        let deadline = Instant::now() + Duration::from_secs(5);
        while unsafe { libc::kill(-(pid as i32), 0) } == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            unsafe { libc::kill(-(pid as i32), 0) },
            -1,
            "sweep must end the escapee's process group"
        );
    }

    /// Driver-side cleanup for the helper test process and its
    /// supervised sleep: any panic or deadline failure in the driver
    /// still kills both instead of leaking long-lived processes.
    #[allow(clippy::disallowed_types)]
    struct HelperGuard {
        child: std::process::Child,
        pid_file: std::path::PathBuf,
        target_pid: Option<i32>,
    }

    impl Drop for HelperGuard {
        fn drop(&mut self) {
            if let Some(pid) = self.target_pid
                && unsafe { libc::kill(pid, 0) } == 0
            {
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
            #[allow(clippy::disallowed_methods)]
            let _ = std::fs::remove_file(&self.pid_file);
        }
    }

    /// Parent-death enforcement end to end: a helper instance of this
    /// very test spawns a supervised `sleep`, announces its pid, then
    /// idles; the driver SIGKILLs the helper (no unwinding, so no Drop
    /// teardown runs there) and the sleep must die via the pipe
    /// supervisor instead of surviving as an orphan.
    #[cfg_attr(miri, ignore = "spawns real child processes, unsupported under Miri")]
    #[allow(clippy::disallowed_methods)]
    #[test]
    fn supervised_child_dies_when_owner_is_sigkilled() {
        const PID_FILE_ENV: &str = "OXDOCK_PARENT_DEATH_TEST_PID_FILE";
        if let Ok(pid_file) = std::env::var(PID_FILE_ENV) {
            // Helper mode: own the supervised sleep, publish its pid,
            // then idle until the driver kills this process.
            let handle = crate::CommandBuilder::new("sleep")
                .arg("30")
                .spawn()
                .expect("helper supervised spawn");
            let pid = handle.pid.load(Ordering::SeqCst);
            std::fs::write(&pid_file, pid.to_string()).expect("write pid file");
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
        // Driver mode: run this test binary again as the helper owner.
        let pid_file = std::env::temp_dir().join(format!(
            "oxdock-parent-death-{}-{}.pid",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
        let mut guard = HelperGuard {
            child: std::process::Command::new(std::env::current_exe().expect("current exe"))
                .arg("child::tests::supervised_child_dies_when_owner_is_sigkilled")
                .arg("--exact")
                .env(PID_FILE_ENV, &pid_file)
                .spawn()
                .expect("spawn helper test process"),
            pid_file,
            target_pid: None,
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        let sleep_pid: i32 = loop {
            if let Ok(text) = std::fs::read_to_string(&guard.pid_file)
                && let Ok(pid) = text.trim().parse()
            {
                break pid;
            }
            assert!(
                Instant::now() < deadline,
                "helper never announced the sleep pid"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        guard.target_pid = Some(sleep_pid);
        // SIGKILL: the helper cannot unwind, so only kernel-level
        // parent-death enforcement (pipe EOF) can end the sleep.
        unsafe {
            libc::kill(guard.child.id() as i32, libc::SIGKILL);
        }
        let _ = guard.child.wait();
        let deadline = Instant::now() + Duration::from_secs(5);
        while unsafe { libc::kill(sleep_pid, 0) } == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        let alive = unsafe { libc::kill(sleep_pid, 0) } == 0;
        assert!(!alive, "supervised sleep survived its SIGKILLed owner");
        // Guard drop (scope exit or panic unwind) kills and reaps the
        // helper, ends any surviving sleep, and removes the pid file.
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::ChildHandle;
    use crate::CommandBuilder;
    use crate::contract::BackgroundHandle;
    use std::os::windows::io::AsRawHandle;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
        QueryInformationJobObject,
    };

    fn active_processes(handle: &ChildHandle) -> u32 {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        let ok = unsafe {
            QueryInformationJobObject(
                handle.job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                &mut info as *mut _ as *mut _,
                std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(
            ok,
            0,
            "QueryInformationJobObject failed: {}",
            std::io::Error::last_os_error()
        );
        info.ActiveProcesses
    }

    /// Assignment lands the whole tree in the job: `cmd` keeps running
    /// its own foreground ping while `start /b` backgrounds a second
    /// ping, so the job holds leader plus grandchild. The kill must end
    /// both; a direct-child-only kill would leave the orphaned ping
    /// running and ActiveProcesses nonzero past the deadline.
    #[cfg_attr(miri, ignore = "spawns a real child process, unsupported under Miri")]
    #[test]
    fn kill_terminates_grandchild_that_outlives_the_leader() {
        let mut handle = CommandBuilder::new("cmd")
            .args(["/c", "start /b ping -n 30 127.0.0.1 & ping -n 30 127.0.0.1"])
            .spawn()
            .expect("spawn");
        let deadline = Instant::now() + Duration::from_secs(5);
        while active_processes(&handle) < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            active_processes(&handle) >= 2,
            "leader and grandchild should both be in the job"
        );
        handle.kill().expect("kill");
        handle.wait().expect("wait");
        let deadline = Instant::now() + Duration::from_secs(5);
        while active_processes(&handle) != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            active_processes(&handle),
            0,
            "job kill must terminate the grandchild too"
        );
    }

    fn process_alive(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let mut code = 0u32;
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
        unsafe {
            CloseHandle(handle);
        }
        ok != 0 && code == STILL_ACTIVE as u32
    }

    /// Driver-side cleanup for the helper test process and its
    /// supervised ping: any panic or deadline failure in the driver
    /// still terminates both instead of leaking long-lived processes.
    #[allow(clippy::disallowed_types)]
    struct HelperGuard {
        child: std::process::Child,
        pid_file: std::path::PathBuf,
        target_pid: Option<u32>,
    }

    impl Drop for HelperGuard {
        fn drop(&mut self) {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Threading::{
                OpenProcess, PROCESS_TERMINATE, TerminateProcess,
            };

            if let Some(pid) = self.target_pid
                && process_alive(pid)
            {
                let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
                if !handle.is_null() {
                    unsafe {
                        TerminateProcess(handle, 1);
                        CloseHandle(handle);
                    }
                }
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
            #[allow(clippy::disallowed_methods)]
            let _ = std::fs::remove_file(&self.pid_file);
        }
    }

    /// Parent-death enforcement end to end: a helper instance of this
    /// very test spawns a supervised `ping`, announces its pid, then
    /// idles; the driver terminates the helper (no unwinding, so no
    /// Drop teardown runs there) and the ping must die via the job's
    /// kill-on-close limit instead of surviving as an orphan.
    #[cfg_attr(miri, ignore = "spawns real child processes, unsupported under Miri")]
    #[allow(clippy::disallowed_methods)]
    #[test]
    fn supervised_child_dies_when_owner_is_terminated() {
        const PID_FILE_ENV: &str = "OXDOCK_PARENT_DEATH_TEST_PID_FILE";
        if let Ok(pid_file) = std::env::var(PID_FILE_ENV) {
            // Helper mode: own the supervised ping, publish its pid,
            // then idle until the driver terminates this process.
            let handle = CommandBuilder::new("ping")
                .args(["-n", "30", "127.0.0.1"])
                .spawn()
                .expect("helper supervised spawn");
            let pid = handle.pid.load(Ordering::SeqCst);
            std::fs::write(&pid_file, pid.to_string()).expect("write pid file");
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
        // Driver mode: run this test binary again as the helper owner.
        let pid_file = std::env::temp_dir().join(format!(
            "oxdock-parent-death-{}-{}.pid",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
        let mut guard = HelperGuard {
            child: std::process::Command::new(std::env::current_exe().expect("current exe"))
                .arg("child::windows_tests::supervised_child_dies_when_owner_is_terminated")
                .arg("--exact")
                .env(PID_FILE_ENV, &pid_file)
                .spawn()
                .expect("spawn helper test process"),
            pid_file,
            target_pid: None,
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        let ping_pid: u32 = loop {
            if let Ok(text) = std::fs::read_to_string(&guard.pid_file)
                && let Ok(pid) = text.trim().parse()
            {
                break pid;
            }
            assert!(
                Instant::now() < deadline,
                "helper never announced the ping pid"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        guard.target_pid = Some(ping_pid);
        // TerminateProcess: the helper cannot unwind, so only the
        // job kill-on-close limit (handle closed by teardown) can end
        // the ping.
        guard.child.kill().expect("terminate helper");
        let _ = guard.child.wait();
        let deadline = Instant::now() + Duration::from_secs(5);
        while process_alive(ping_pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        let alive = process_alive(ping_pid);
        assert!(!alive, "supervised ping survived its terminated owner");
        // Guard drop (scope exit or panic unwind) terminates and reaps
        // the helper, ends any surviving ping, removes the pid file.
    }
}
