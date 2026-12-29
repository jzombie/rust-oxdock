//! Completed-capture and live-spawn runs for embedded hosts (#465):
//! `run_steps_captured` runs to completion into temp-file backed
//! stdout/stderr captures; `spawn_steps_captured` adds a handle for
//! long-lived scripts. Both take an explicit guarded root. Script
//! args are empty unless the caller supplies them explicitly; the
//! host process argv is never staged implicitly.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
#[allow(clippy::disallowed_types)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;

use oxdock_diagnostics::DiagnosticResult;
use oxdock_fs::{GuardedPath, GuardedTempDir};
use oxdock_parser::Step;
use oxdock_process::{CancelHub, SharedOutput};

use super::io::{ActiveProcessSlot, ExecIo};
use super::{exit_code_of_diag, run_steps_with_lazy_snapshot};

/// Exit code reported when the spawned worker thread itself panics
/// (or is lost without sending a capture): reserved nonzero so it
/// cannot be confused with an inner command exit.
const WORKER_PANIC_EXIT_CODE: i32 = 101;

/// Capture files rooted in one oxdock-fs managed temp directory
/// (PID-locked, garbage-collected with stale tempdirs). The
/// directory is deleted when the last owner (the `SpawnedExec` or
/// an `ExecOutput` built from it) drops.
struct CapturePair {
    temp: GuardedTempDir,
    #[allow(clippy::disallowed_types)]
    stdout_path: PathBuf,
    #[allow(clippy::disallowed_types)]
    stderr_path: PathBuf,
}

#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn create_capture_pair() -> DiagnosticResult<Arc<CapturePair>> {
    let temp = GuardedPath::tempdir()?;
    let root = temp.as_guarded_path().clone();
    let stdout_path = root.join("stdout.log")?.as_path().to_path_buf();
    let stderr_path = root.join("stderr.log")?.as_path().to_path_buf();
    for path in [&stdout_path, &stderr_path] {
        OpenOptions::new()
            .read(true)
            .append(true)
            .create_new(true)
            .open(path)
            .map_err(|err| {
                super::diagnostics::eval_dispatch_fallback(&format!(
                    "failed to create capture temp file {}: {err}",
                    path.display()
                ))
            })?;
    }
    Ok(Arc::new(CapturePair {
        temp,
        stdout_path,
        stderr_path,
    }))
}

/// Append-mode writer over a capture file: every write lands at EOF,
/// so no reader seek can share or move the writer's cursor. Each
/// handle is an independent descriptor (open or clone of the append
/// file), never a seek-shared reader.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn capture_writer(path: &PathBuf) -> DiagnosticResult<File> {
    OpenOptions::new()
        .read(true)
        .append(true)
        .open(path)
        .map_err(|err| super::diagnostics::eval_dispatch_fallback(&err.to_string()))
}

/// Independent read-only handle over a capture file, with its own
/// OS file offset.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn capture_reader(path: &PathBuf) -> DiagnosticResult<File> {
    OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|err| super::diagnostics::eval_dispatch_fallback(&err.to_string()))
}

impl CapturePair {
    /// Last-resort reader when the capture file cannot be reopened:
    /// a fresh empty file inside the still-alive capture directory,
    /// then its null device. Neither allocates a leaked temp file
    /// outside the managed directory nor panics.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn reader_or_fallback(&self, path: &PathBuf, spare: &File) -> File {
        if let Ok(file) = OpenOptions::new().read(true).open(path) {
            return file;
        }
        let fallback_path = self
            .temp
            .as_guarded_path()
            .join("fallback.log")
            .map(|g| g.as_path().to_path_buf());
        if let Ok(fallback_path) = fallback_path
            && let Ok(file) = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&fallback_path)
        {
            return file;
        }
        if let Ok(clone) = spare.try_clone() {
            return clone;
        }
        #[cfg(windows)]
        let null: &str = "NUL";
        #[cfg(not(windows))]
        let null: &str = "/dev/null";
        OpenOptions::new()
            .read(true)
            .open(null)
            .unwrap_or_else(|_| {
                spare.try_clone().unwrap_or_else(|_| {
                    OpenOptions::new()
                        .read(true)
                        .open(path)
                        .expect("capture file inside its managed tempdir must reopen")
                })
            })
    }
}

/// Completed capture of one run: separate seekable temp files for
/// stdout and stderr plus the exit code. The temp directory is
/// owned by this value (last owner wins) and deleted on drop, after
/// the stream handles close. A failed run still returns its
/// captures; the failure diagnostic is appended to stderr.
#[allow(clippy::disallowed_types)]
pub struct ExecOutput {
    pub stdout: File,
    pub stderr: File,
    pub exit_code: i32,
    _captures: Arc<CapturePair>,
}

impl ExecOutput {
    pub fn stdout_string(&mut self) -> io::Result<String> {
        read_from_start_string(&mut self.stdout)
    }

    pub fn stderr_string(&mut self) -> io::Result<String> {
        read_from_start_string(&mut self.stderr)
    }

    /// Raw stdout capture bytes from the start.
    pub fn stdout_bytes(&mut self) -> io::Result<Vec<u8>> {
        read_from_start_bytes(&mut self.stdout)
    }

    /// Raw stderr capture bytes from the start.
    pub fn stderr_bytes(&mut self) -> io::Result<Vec<u8>> {
        read_from_start_bytes(&mut self.stderr)
    }
}

fn read_from_start_string(file: &mut File) -> io::Result<String> {
    file.seek(SeekFrom::Start(0))?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

fn read_from_start_bytes(file: &mut File) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn captured_io(
    script_args: Option<Vec<String>>,
    stdout_writer: &File,
    stderr_writer: &File,
) -> DiagnosticResult<ExecIo> {
    let stdout_sink: SharedOutput =
        Arc::new(Mutex::new(stdout_writer.try_clone().map_err(|err| {
            super::diagnostics::eval_dispatch_fallback(&err.to_string())
        })?));
    let stderr_sink: SharedOutput =
        Arc::new(Mutex::new(stderr_writer.try_clone().map_err(|err| {
            super::diagnostics::eval_dispatch_fallback(&err.to_string())
        })?));
    let mut io = ExecIo::new();
    // No implicit host argv: omitted args stage an empty argv, and
    // callers wanting host CLI arguments pass them explicitly.
    io.set_script_args(script_args.unwrap_or_default());
    io.set_stdout(Some(stdout_sink));
    io.set_stderr(Some(stderr_sink));
    Ok(io)
}

fn finish_output(
    stdout_reader: File,
    stderr_reader: File,
    mut stderr_writer: File,
    captures: Arc<CapturePair>,
    result: DiagnosticResult<super::LazyRunOutput>,
) -> ExecOutput {
    match result {
        Ok(_) => ExecOutput {
            stdout: stdout_reader,
            stderr: stderr_reader,
            exit_code: 0,
            _captures: captures,
        },
        Err(diag) => {
            let code = exit_code_of_diag(&diag)
                .and_then(|code| i32::try_from(code).ok())
                .unwrap_or(1);
            // Append-mode writer: the diagnostic lands at EOF
            // regardless of any reader cursor.
            let _ = writeln!(stderr_writer, "{diag:#}");
            ExecOutput {
                stdout: stdout_reader,
                stderr: stderr_reader,
                exit_code: code,
                _captures: captures,
            }
        }
    }
}

/// Run steps to completion, capturing stdout and stderr separately
/// into temp files. `script_args` overrides argv staging when
/// supplied; omitted args stage an empty argv (never the host
/// process argv). Nonzero inner exits (and step failures) return
/// `Ok` with a nonzero `exit_code`; `Err` is reserved for capture
/// setup failures.
pub fn run_steps_captured(
    build_context: &GuardedPath,
    steps: &[Step],
    script_args: Option<Vec<String>>,
) -> DiagnosticResult<ExecOutput> {
    let captures = create_capture_pair()?;
    let stdout_writer = capture_writer(&captures.stdout_path)?;
    let stderr_writer = capture_writer(&captures.stderr_path)?;
    let stdout_reader = capture_reader(&captures.stdout_path)?;
    let stderr_reader = capture_reader(&captures.stderr_path)?;
    let io = captured_io(script_args, &stdout_writer, &stderr_writer)?;
    let result = run_steps_with_lazy_snapshot(build_context, steps, io);
    Ok(finish_output(
        stdout_reader,
        stderr_reader,
        stderr_writer,
        captures,
        result,
    ))
}

/// Handle for a script running on a background thread. `try_wait`
/// polls for completion, `wait` blocks for the completed capture,
/// and `kill` signals cancellation (including the active RUN child,
/// when registered) and reaps. The worker thread is joined in
/// `wait`, `kill`, and `Drop`, so background execution never
/// outlives a borrowed workspace directory.
pub struct SpawnedExec {
    rx: Option<mpsc::Receiver<ExecOutput>>,
    worker: Option<JoinHandle<()>>,
    finished: Option<ExecOutput>,
    finished_code: Option<i32>,
    stdout_spare: File,
    stderr_spare: File,
    cancel_token: Arc<AtomicBool>,
    cancel_hub: Arc<CancelHub>,
    active_process: ActiveProcessSlot,
    // Last on purpose: fields drop in declaration order, so the
    // spare handles must close before the final `CapturePair` drop
    // removes the capture tempdir. On Windows an earlier drop
    // would leave the files linked but undeletable-parented, and
    // `RemoveDirectoryW` would fail with `ERROR_DIR_NOT_EMPTY`.
    captures: Arc<CapturePair>,
}

#[allow(clippy::disallowed_methods)]
impl SpawnedExec {
    fn join_worker(&mut self) {
        if let Some(worker) = self.worker.take() {
            // A panicking worker was already converted to a capture
            // by the catch-unwind boundary; a join error here only
            // means that boundary itself failed, which loses nothing.
            let _ = worker.join();
        }
    }

    fn poll(&mut self) {
        if self.finished.is_some() {
            return;
        }
        let Some(rx) = self.rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(output) => {
                self.finished_code = Some(output.exit_code);
                self.finished = Some(output);
                self.rx = None;
                // The send already happened; the worker is exiting.
                self.join_worker();
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.rx = None;
                self.join_worker();
                self.finished_code = Some(WORKER_PANIC_EXIT_CODE);
                self.finished = Some(self.output_from_paths(WORKER_PANIC_EXIT_CODE));
            }
        }
    }

    fn output_from_paths(&self, exit_code: i32) -> ExecOutput {
        let stdout = self
            .captures
            .reader_or_fallback(&self.captures.stdout_path, &self.stdout_spare);
        let stderr = self
            .captures
            .reader_or_fallback(&self.captures.stderr_path, &self.stderr_spare);
        ExecOutput {
            stdout,
            stderr,
            exit_code,
            _captures: Arc::clone(&self.captures),
        }
    }

    /// Exit code if the run has finished, `None` while still running.
    pub fn try_wait(&mut self) -> Option<i32> {
        self.poll();
        self.finished_code
    }

    /// Receive the worker's capture into `finished` (without
    /// consuming it) and join the worker thread.
    fn collect_finished(&mut self) {
        if self.finished.is_none()
            && let Some(rx) = self.rx.take()
        {
            match rx.recv() {
                Ok(output) => {
                    self.finished_code = Some(output.exit_code);
                    self.finished = Some(output);
                }
                Err(_) => {
                    self.finished_code = Some(WORKER_PANIC_EXIT_CODE);
                    self.finished = Some(self.output_from_paths(WORKER_PANIC_EXIT_CODE));
                }
            }
        }
        self.join_worker();
    }

    /// Block until the run finishes and return its completed capture.
    /// Repeat calls rebuild the capture from the temp files.
    pub fn wait(&mut self) -> ExecOutput {
        self.collect_finished();
        match self.finished.take() {
            Some(output) => output,
            None => self.output_from_paths(self.finished_code.unwrap_or(WORKER_PANIC_EXIT_CODE)),
        }
    }

    fn signal(&self) {
        self.cancel_token.store(true, Ordering::SeqCst);
        self.cancel_hub.mark_cancelled();
        // Recover a poisoned mutex instead of silently skipping the
        // kill: the registration is still readable through the
        // recovered guard.
        let mut guard = self
            .active_process
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(proc) = guard.as_mut() {
            let _ = proc.kill();
        }
    }

    /// Signal cancellation and reap by waiting for the run to end
    /// and joining the worker thread. The completed capture stays
    /// in `finished`, so a follow-up `wait` returns the original
    /// `ExecOutput` handles instead of rebuilt ones.
    pub fn kill(&mut self) -> DiagnosticResult<()> {
        self.signal();
        self.collect_finished();
        Ok(())
    }

    /// Current stdout capture contents, readable while running.
    pub fn stdout_string(&self) -> io::Result<String> {
        std::fs::read_to_string(&self.captures.stdout_path)
    }

    /// Current stderr capture contents, readable while running.
    pub fn stderr_string(&self) -> io::Result<String> {
        std::fs::read_to_string(&self.captures.stderr_path)
    }

    /// Current raw stdout capture bytes, readable while running.
    pub fn stdout_bytes(&self) -> io::Result<Vec<u8>> {
        std::fs::read(&self.captures.stdout_path)
    }

    /// Current raw stderr capture bytes, readable while running.
    pub fn stderr_bytes(&self) -> io::Result<Vec<u8>> {
        std::fs::read(&self.captures.stderr_path)
    }
}

impl Drop for SpawnedExec {
    fn drop(&mut self) {
        // A completed run (worker joined, capture collected) needs
        // no signal; anything else signals, then joins: the worker
        // (and any child it spawned) is reaped before a borrowed
        // workspace can be torn down.
        if self.worker.is_none() && (self.finished.is_some() || self.finished_code.is_some()) {
            return;
        }
        self.signal();
        self.join_worker();
    }
}

fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(msg) = payload.downcast_ref::<String>() {
        msg.clone()
    } else if let Some(msg) = payload.downcast_ref::<&str>() {
        (*msg).to_string()
    } else {
        "unknown panic".to_string()
    }
}

/// Spawn steps on a background thread with captured stdout/stderr
/// and cancellation registered from the start, so `kill` interrupts
/// a blocking RUN child instead of only future steps. A worker
/// panic is caught at the thread boundary: its message lands in
/// the stderr capture with the reserved `WORKER_PANIC_EXIT_CODE`
/// instead of vanishing into a fabricated exit code.
pub fn spawn_steps_captured(
    build_context: &GuardedPath,
    steps: Vec<Step>,
    script_args: Option<Vec<String>>,
) -> DiagnosticResult<SpawnedExec> {
    let captures = create_capture_pair()?;
    let stdout_writer = capture_writer(&captures.stdout_path)?;
    let stderr_writer = capture_writer(&captures.stderr_path)?;
    let stdout_reader = capture_reader(&captures.stdout_path)?;
    let stderr_reader = capture_reader(&captures.stderr_path)?;
    let stdout_spare = stdout_reader
        .try_clone()
        .map_err(|err| super::diagnostics::eval_dispatch_fallback(&err.to_string()))?;
    let stderr_spare = stderr_reader
        .try_clone()
        .map_err(|err| super::diagnostics::eval_dispatch_fallback(&err.to_string()))?;
    // Independent append handle for the panic path, kept outside
    // the catch-unwind closure the engine moves into.
    let panic_stderr = stderr_writer
        .try_clone()
        .map_err(|err| super::diagnostics::eval_dispatch_fallback(&err.to_string()))?;
    let mut io = captured_io(script_args, &stdout_writer, &stderr_writer)?;
    let cancel_token = Arc::new(AtomicBool::new(false));
    let cancel_hub = Arc::new(CancelHub::with_counter(io.worker_counter()));
    let active_process: ActiveProcessSlot = Arc::new(Mutex::new(None));
    io.set_cancel_token(Arc::clone(&cancel_token));
    io.set_cancel_hub(Arc::clone(&cancel_hub));
    io.set_active_process(Arc::clone(&active_process));
    io.set_cancellable(true);

    let root = build_context.clone();
    let (tx, rx) = mpsc::channel();
    let worker_captures = Arc::clone(&captures);
    let worker = std::thread::spawn(move || {
        let mut panic_stderr = panic_stderr;
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_steps_with_lazy_snapshot(&root, &steps, io)
        }));
        let output = match caught {
            Ok(result) => finish_output(
                stdout_reader,
                stderr_reader,
                stderr_writer,
                worker_captures,
                result,
            ),
            Err(payload) => {
                let msg = panic_message(&payload);
                let _ = writeln!(panic_stderr, "oxdock: spawned run panicked: {msg}");
                ExecOutput {
                    stdout: stdout_reader,
                    stderr: stderr_reader,
                    exit_code: WORKER_PANIC_EXIT_CODE,
                    _captures: worker_captures,
                }
            }
        };
        let _ = tx.send(output);
    });

    Ok(SpawnedExec {
        rx: Some(rx),
        worker: Some(worker),
        finished: None,
        finished_code: None,
        captures,
        stdout_spare,
        stderr_spare,
        cancel_token,
        cancel_hub,
        active_process,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxdock_fs::GuardedTempDir;

    fn root(temp: &GuardedTempDir) -> GuardedPath {
        temp.as_guarded_path().clone()
    }

    fn tempdir() -> GuardedTempDir {
        GuardedPath::tempdir().expect("tempdir")
    }

    #[cfg_attr(
        miri,
        ignore = "opens real capture temp files; blocked under Miri isolation"
    )]
    #[test]
    fn captured_run_separates_streams_and_reports_exit_zero() {
        let temp = tempdir();
        let steps = crate::parse_script("WORKSPACE LOCAL\nECHO hello-out").expect("parse");
        let mut output = run_steps_captured(&root(&temp), &steps, Some(Vec::new())).expect("run");
        assert_eq!(output.exit_code, 0);
        assert!(
            output
                .stdout_string()
                .expect("stdout")
                .contains("hello-out")
        );
        assert!(
            !output
                .stderr_string()
                .expect("stderr")
                .contains("hello-out")
        );
        assert!(
            output
                .stdout_bytes()
                .expect("bytes")
                .windows(b"hello-out".len())
                .any(|w| w == b"hello-out")
        );
    }

    #[cfg(unix)]
    #[cfg_attr(
        miri,
        ignore = "spawns a real child process into capture files; unsupported under Miri"
    )]
    #[test]
    fn captured_run_reports_nonzero_exit_and_keeps_stderr() {
        let temp = tempdir();
        let steps =
            crate::parse_script("WORKSPACE LOCAL\nRUN [\"sh\", \"-c\", \"echo oops >&2; exit 3\"]")
                .expect("parse");
        let mut output = run_steps_captured(&root(&temp), &steps, Some(Vec::new())).expect("run");
        assert_ne!(output.exit_code, 0);
        assert!(output.stderr_string().expect("stderr").contains("oops"));
    }

    #[cfg_attr(
        miri,
        ignore = "opens real capture temp files; blocked under Miri isolation"
    )]
    #[test]
    fn script_args_override_reaches_argv() {
        let temp = tempdir();
        let script = "IMPORT [STD]\nWORKSPACE LOCAL\nLET $a: LIST<STRING> = ARGV()\nECHO {{ $a }}";
        let steps = crate::parse_script(script).expect("parse");
        let mut output =
            run_steps_captured(&root(&temp), &steps, Some(vec!["--flag=value".to_string()]))
                .expect("run");
        assert_eq!(output.exit_code, 0);
        assert!(
            output
                .stdout_string()
                .expect("stdout")
                .contains("--flag=value"),
            "argv override missing from capture"
        );
    }

    #[cfg_attr(
        miri,
        ignore = "opens real capture temp files; blocked under Miri isolation"
    )]
    #[test]
    fn omitted_script_args_stage_empty_argv_not_process_argv() {
        let temp = tempdir();
        let script = "IMPORT [STD]\nWORKSPACE LOCAL\nLET $a: LIST<STRING> = ARGV()\nECHO {{ $a }}";
        let steps = crate::parse_script(script).expect("parse");
        let mut implicit =
            run_steps_captured(&root(&temp), &steps, None).expect("run without args");
        let mut explicit = run_steps_captured(&root(&temp), &steps, Some(Vec::new()))
            .expect("run with empty args");
        assert_eq!(
            implicit.stdout_string().expect("stdout"),
            explicit.stdout_string().expect("stdout"),
            "omitted args must stage an empty argv, never host process argv"
        );
    }

    #[cfg_attr(
        miri,
        ignore = "opens real capture temp files; blocked under Miri isolation"
    )]
    #[test]
    fn spawned_run_try_wait_wait_and_live_streams() {
        let temp = tempdir();
        let steps = crate::parse_script("WORKSPACE LOCAL\nECHO spawned-out").expect("parse");
        let mut spawned =
            spawn_steps_captured(&root(&temp), steps, Some(Vec::new())).expect("spawn");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            if spawned.try_wait() == Some(0) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "spawn never finished");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            spawned
                .stdout_string()
                .expect("live stdout")
                .contains("spawned-out")
        );
        assert!(
            spawned
                .stdout_bytes()
                .expect("live bytes")
                .windows(b"spawned-out".len())
                .any(|w| w == b"spawned-out")
        );
        let mut output = spawned.wait();
        assert_eq!(output.exit_code, 0);
        assert!(
            output
                .stdout_string()
                .expect("stdout")
                .contains("spawned-out")
        );
    }

    #[cfg(unix)]
    #[cfg_attr(
        miri,
        ignore = "spawns a real child process into capture files; unsupported under Miri"
    )]
    #[test]
    fn spawned_kill_interrupts_blocking_run() {
        let temp = tempdir();
        let steps = crate::parse_script("WORKSPACE LOCAL\nRUN [\"sleep\", \"30\"]").expect("parse");
        let mut spawned =
            spawn_steps_captured(&root(&temp), steps, Some(Vec::new())).expect("spawn");
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(spawned.try_wait(), None);
        let started = std::time::Instant::now();
        spawned.kill().expect("kill");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert_ne!(spawned.wait().exit_code, 0);
    }

    #[cfg(unix)]
    #[cfg_attr(
        miri,
        ignore = "spawns a real child process into capture files; unsupported under Miri"
    )]
    #[test]
    fn spawned_drop_kills_and_joins_worker() {
        let temp = tempdir();
        let steps = crate::parse_script("WORKSPACE LOCAL\nRUN [\"sleep\", \"30\"]").expect("parse");
        let spawned = spawn_steps_captured(&root(&temp), steps, Some(Vec::new())).expect("spawn");
        std::thread::sleep(std::time::Duration::from_millis(300));
        let started = std::time::Instant::now();
        drop(spawned);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "drop must join the worker instead of detaching it"
        );
    }

    #[cfg(unix)]
    #[cfg_attr(
        miri,
        ignore = "spawns a real child process into capture files; unsupported under Miri"
    )]
    #[test]
    fn spawned_kill_interrupts_async_child_blocked_in_await() {
        // The foreground thread blocks in AWAIT while the ASYNC task
        // blocks in a RUN child on its own cells. Top-level
        // cancellation reaches the child through the parent token
        // AWAIT polls, which kills the task handle (and with it the
        // child's active process) instead of deadlocking the join.
        let temp = tempdir();
        let script =
            "WORKSPACE LOCAL\nLET $t: HANDLE<VOID> = ASYNC {\nRUN [\"sleep\", \"30\"]\n}\nAWAIT $t";
        let steps = crate::parse_script(script).expect("parse");
        let mut spawned =
            spawn_steps_captured(&root(&temp), steps, Some(Vec::new())).expect("spawn");
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(spawned.try_wait(), None);
        let started = std::time::Instant::now();
        spawned.kill().expect("kill");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "kill must interrupt the ASYNC child through AWAIT"
        );
        // kill() preserves the collected capture: wait() returns the
        // original output (same nonzero exit), not a rebuilt shell.
        let first = spawned.wait();
        assert_ne!(first.exit_code, 0);
        let second = spawned.wait();
        assert_eq!(second.exit_code, first.exit_code);
    }

    #[cfg_attr(
        miri,
        ignore = "opens real capture temp files; blocked under Miri isolation"
    )]
    #[test]
    fn capture_files_are_deleted_when_last_owner_drops() {
        let temp = tempdir();
        let steps = crate::parse_script("WORKSPACE LOCAL\nECHO owned").expect("parse");
        let mut spawned =
            spawn_steps_captured(&root(&temp), steps, Some(Vec::new())).expect("spawn");
        let stdout_path = spawned.captures.stdout_path.clone();
        let output = spawned.wait();
        drop(spawned);
        assert!(
            stdout_path.exists(),
            "capture must survive while its ExecOutput lives"
        );
        drop(output);
        assert!(
            !stdout_path.exists(),
            "capture tempdir must be deleted with the last owner"
        );
    }

    #[cfg_attr(
        miri,
        ignore = "opens real capture temp files; blocked under Miri isolation"
    )]
    #[test]
    fn capture_files_deleted_when_output_dropped_before_spawned() {
        // Reverse ownership order: the ExecOutput drops first, then
        // SpawnedExec (without wait) is the last CapturePair owner.
        // Its spare handles must close before the tempdir removal
        // (field drop order), so the capture path is gone.
        let temp = tempdir();
        let steps = crate::parse_script("WORKSPACE LOCAL\nECHO owned").expect("parse");
        let mut spawned =
            spawn_steps_captured(&root(&temp), steps, Some(Vec::new())).expect("spawn");
        let stdout_path = spawned.captures.stdout_path.clone();
        let output = spawned.wait();
        drop(output);
        assert!(stdout_path.exists(), "spawned still owns the capture");
        drop(spawned);
        assert!(
            !stdout_path.exists(),
            "capture tempdir must be deleted when the last owner drops"
        );
    }

    #[cfg_attr(
        miri,
        ignore = "opens real capture temp files; blocked under Miri isolation"
    )]
    #[test]
    fn capture_files_deleted_when_spawned_dropped_without_wait() {
        let temp = tempdir();
        let steps = crate::parse_script("WORKSPACE LOCAL\nECHO owned").expect("parse");
        let spawned = spawn_steps_captured(&root(&temp), steps, Some(Vec::new())).expect("spawn");
        let stdout_path = spawned.captures.stdout_path.clone();
        drop(spawned);
        assert!(
            !stdout_path.exists(),
            "capture tempdir must be deleted on drop without wait"
        );
    }
}
