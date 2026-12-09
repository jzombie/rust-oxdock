use std::collections::HashMap;
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use oxdock_diagnostics::{Diagnostic, DiagnosticResult, Span};
use oxdock_fs::GuardedPath;
use oxdock_parser::{
    Arg, AssertTarget, Command, KEYWORD_BREAK, KEYWORD_CONTINUE, KEYWORD_RETURN, Step, StepKind,
    Value, guard_option_allows,
};
use oxdock_process::{BackgroundHandle, CommandStdin, ProcessManager, SharedInput, SharedOutput};

/// Create an ExitStatus from a raw exit code. Cross-platform.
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

use super::diagnostics as step_diag;
use super::handlers;
use super::io::{ExactCapture, SlidingWindow, StreamHandle};
use super::native::PureTable;
use super::state::{ExecState, TaskEntry, TaskPhase};
use oxdock_pipe::PipeInner;

/// A background handle wrapping a `std::thread::JoinHandle` for ASYNC blocks
/// that execute commands in a background thread.
pub(super) struct ThreadJoinHandle {
    join: Option<std::thread::JoinHandle<DiagnosticResult<()>>>,
    cancel_token: Arc<AtomicBool>,
    cancel_hub: Arc<oxdock_process::CancelHub>,
    active_process: Arc<Mutex<Option<Box<dyn BackgroundHandle>>>>,
    /// Identity of the worker thread, published by the child on entry.
    /// Forked worker state shares the parent task registry via `Arc`, so a
    /// parent that errors out can drop its registry reference while the
    /// worker is still alive. The worker then becomes the last registry
    /// owner and would drop (and join) its own handle on thread exit, which
    /// is undefined behavior (`pthread_join` on self). Detect that case and
    /// detach instead of joining.
    worker: Arc<Mutex<Option<std::thread::ThreadId>>>,
    /// Preserved error from the child thread, if any. Stored as a
    /// `Diagnostic` (`Clone` removes the flatten re-emit): key and
    /// span survive the join boundary without string flattening.
    /// Outer frames ride separately in `thread_context` and re-attach
    /// natively via `with_contexts` on re-emit (no anyhow layers),
    /// so the handle crosses `DiagnosticResult` boundaries.
    thread_error: Option<Diagnostic>,
    /// Plain-text contexts captured above the reclaimed diagnostic
    /// (outer `step N` positions, call frames), outermost first.
    /// They replay natively via `with_contexts` on re-emit; the
    /// diagnostic itself already carries its innermost position
    /// natively via `step_error`'s `with_span` sync.
    /// `ExitRequest` nodes are never captured here; the code rides in
    /// `thread_exit_code` instead.
    thread_context: Vec<String>,
    /// `EXIT` code from the child thread, if it exited. The code rides
    /// alongside because the join boundary cannot move the typed
    /// request by value; re-emit re-attaches it when the stored
    /// diagnostic chain lacks one.
    thread_exit_code: Option<i64>,
}

impl ThreadJoinHandle {
    pub(super) fn new(
        join: std::thread::JoinHandle<DiagnosticResult<()>>,
        cancel_token: Arc<AtomicBool>,
        cancel_hub: Arc<oxdock_process::CancelHub>,
        active_process: Arc<Mutex<Option<Box<dyn BackgroundHandle>>>>,
        worker: Arc<Mutex<Option<std::thread::ThreadId>>>,
    ) -> Self {
        Self {
            join: Some(join),
            cancel_token,
            cancel_hub,
            active_process,
            worker,
            thread_error: None,
            thread_context: Vec::new(),
            thread_exit_code: None,
        }
    }

    /// Re-emit the preserved thread error as a `Diagnostic`. Branches
    /// on the stored pair: a diagnostic clones directly (key, message,
    /// span, hint, and fields survive, with an `EXIT` code chained
    /// through the request itself only when the stored chain lacks
    /// one); a bare exit relays as the keyed exit-requested diagnostic
    /// (code in the field, no identical source); neither stored means
    /// the thread vanished without an error. Captured plain-text
    /// contexts replay natively via `with_contexts` (outermost first),
    /// preserving the full call path without anyhow layers.
    fn reemit_error(&self) -> Diagnostic {
        let diag = match (self.thread_error.clone(), self.thread_exit_code) {
            (Some(mut diag), maybe_code) => {
                if let Some(code) = maybe_code
                    && super::exit::exit_code_of_diag(&diag).is_none()
                {
                    let exit = match diag.shared_source() {
                        Some(prior) => super::exit::ExitRequest::with_source(code, prior),
                        None => super::exit::ExitRequest::new(code),
                    };
                    diag = diag.with_source(Arc::new(exit));
                }
                diag
            }
            (None, Some(code)) => step_diag::eval_exit_requested(code),
            (None, None) => {
                step_diag::eval_async_thread_panicked("background thread failed without an error")
            }
        };
        diag.with_contexts(self.thread_context.clone())
    }

    /// Whether the caller is the worker thread owned by this handle.
    fn is_self(&self) -> bool {
        let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        guard.is_some_and(|id| id == std::thread::current().id())
    }

    /// Reap the thread if finished, preserving any error.
    fn reap(&mut self) {
        if self.join.is_none() {
            return;
        }
        if self.is_self() {
            // The worker is dropping the last registry reference on its own
            // exit path (parent already tore down or errored out). Detach
            // instead of joining self, which is undefined behavior.
            let _ = self.join.take();
            return;
        }
        let handle = self.join.take().unwrap();
        match handle.join() {
            Ok(Ok(())) => {}
            Ok(Err(diag)) => {
                // Native `DiagnosticResult` thread boundary: the worker
                // returns the keyed payload directly (frames already
                // native via `step_error`), so no chain walk and no
                // anyhow fallback: `exit_code_of_diag` reads the code.
                // The code rides inside the chain (worker dispatch
                // lifts every `ExitRequest` onto a keyed carrier);
                // a bare exit without a diagnostic is impossible by
                // type, and the re-emit branch below stays only for
                // directly-constructed handles.
                self.thread_exit_code = super::exit::exit_code_of_diag(&diag);
                self.thread_error = Some(diag);
            }
            Err(panic) => {
                let msg = if let Some(s) = panic.downcast_ref::<&str>() {
                    s.to_string()
                } else if let Some(s) = panic.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "thread panicked".to_string()
                };
                self.thread_error = Some(step_diag::eval_async_thread_panicked(&msg));
            }
        }
    }
}

impl BackgroundHandle for ThreadJoinHandle {
    fn try_wait(&mut self) -> DiagnosticResult<Option<ExitStatus>> {
        if let Some(join) = &self.join {
            if join.is_finished() {
                self.reap();
            } else {
                return Ok(None);
            }
        }
        // The stored diagnostic clones directly, so repeated polls
        // re-emit without moving or flattening the chain. A bare
        // exit (no diagnostic) re-emits too.
        if self.thread_error.is_some() || self.thread_exit_code.is_some() {
            Err(self.reemit_error())
        } else {
            Ok(Some(exit_status_from_code(0)))
        }
    }

    fn kill(&mut self) -> DiagnosticResult<()> {
        // Signal cancellation
        self.cancel_token.store(true, Ordering::SeqCst);
        // Fan out to pump supervisors waiting on the hub (blocking
        // reads and channel waits cannot poll the token).
        self.cancel_hub.mark_cancelled();
        // Kill any active OS process to interrupt blocking wait
        if let Ok(mut guard) = self.active_process.lock()
            && let Some(ref mut proc) = *guard
        {
            let _ = proc.kill();
        }
        // Join the thread to ensure it completes before returning
        self.reap();
        Ok(())
    }

    fn wait(&mut self) -> DiagnosticResult<ExitStatus> {
        self.reap();
        // Same chain-preserving re-emit as `try_wait` above.
        if self.thread_error.is_some() || self.thread_exit_code.is_some() {
            Err(self.reemit_error())
        } else {
            Ok(exit_status_from_code(0))
        }
    }
}

impl Drop for ThreadJoinHandle {
    fn drop(&mut self) {
        let _ = self.kill();
    }
}

/// Monotonically increasing generation counter for assert_windows key scoping.
/// Each execute_steps invocation gets a unique generation, preventing key
/// collisions between nested scopes (for_loop bodies, WithIo blocks).
static ASSERT_GENERATION: AtomicUsize = AtomicUsize::new(0);

/// Intra-thread control-flow signal (`BREAK`/`CONTINUE`/`RETURN`).
/// Produced by steps, consumed by the nearest loop (`Break`/`Continue`) or
/// `call_func` (`Return`). Anything reaching a thread boundary (`ASYNC`
/// spawn, `await` reaping) or the pipeline top becomes a step-numbered
/// error. `idx` is the 0-based index of the originating step in its own
/// body, so boundary errors can name it.
#[derive(Debug)]
pub(super) enum Flow {
    Done,
    Break { idx: usize },
    Continue { idx: usize },
    Return { idx: usize, value: Value },
}

pub(super) fn allocate_assert_generation() -> usize {
    ASSERT_GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// Which stream a stream-targeted assertion observes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AssertStream {
    Stdout,
    Stderr,
}

/// Extract the substring needle from a step asserting over a stream:
/// `ASSERT_CONTAINS stdout|stderr`, handling both top-level and
/// WITH_IO-wrapped variants. Returns the observed stream and the needle.
fn extract_stream_needle(kind: &StepKind) -> Option<(AssertStream, &Arg)> {
    let step = match kind {
        StepKind::WithIo { cmd, .. } => cmd.as_ref(),
        other => other,
    };
    match step {
        StepKind::AssertContains { haystack, needle } => match haystack {
            AssertTarget::Stdout => Some((AssertStream::Stdout, needle)),
            AssertTarget::Stderr => Some((AssertStream::Stderr, needle)),
            _ => None,
        },
        _ => None,
    }
}

/// Whether the step needs the exact-match stdout accumulator:
/// `ASSERT_EQ`/`ASSERT_NE stdout`, top-level or WITH_IO-wrapped.
fn needs_exact_stdout(kind: &StepKind) -> bool {
    let step = match kind {
        StepKind::WithIo { cmd, .. } => cmd.as_ref(),
        other => other,
    };
    matches!(
        step,
        StepKind::AssertEq {
            actual: AssertTarget::Stdout,
            ..
        } | StepKind::AssertNe {
            actual: AssertTarget::Stdout,
            ..
        }
    )
}

/// An assertion first argument evaluated far enough to check:
/// values stay typed, streams stay references to live buffers.
pub(super) enum ResolvedAssertTarget {
    Value(Value),
    Stdout,
    Stderr,
    Pipe(Vec<u8>),
}

/// Evaluate an assertion target. `Arg::Expr` evaluates typed;
/// strings, templates, and parts render to `String`; stream markers
/// resolve to live buffers (peeked, never consumed). A `$var` holding a
/// `PIPE` likewise peeks its backend bytes: lowering cannot know variable
/// types, so the pipe dispatch lives here where the value exists.
pub(super) fn resolve_assert_target<P: ProcessManager>(
    target: &AssertTarget,
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<ResolvedAssertTarget> {
    match target {
        AssertTarget::Value(arg) => {
            let value = super::args::evaluate_assert_operand(arg, cx)?;
            finalize_assert_target_value(value, cx)
        }
        AssertTarget::Stdout => Ok(ResolvedAssertTarget::Stdout),
        AssertTarget::Stderr => Ok(ResolvedAssertTarget::Stderr),
    }
}

/// Single owner for the evaluated-value tail of assertion-target
/// resolution: a `$var` holding a `PIPE` peeks its backend bytes,
/// every other value stays typed. Raw and bound target resolvers share
/// this, so pipe-peek semantics cannot drift until `execute_steps`
/// retires.
fn finalize_assert_target_value<P: ProcessManager>(
    value: Value,
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<ResolvedAssertTarget> {
    if let Some(handle) = value.as_pipe_handle() {
        let bytes = cx
            .state
            .io
            .peek_pipe_content(&handle)
            .map_err(|e| step_diag::eval_pipe_assertion_read_failed(&e))?;
        return Ok(ResolvedAssertTarget::Pipe(bytes));
    }
    Ok(ResolvedAssertTarget::Value(value))
}

/// Evaluate a pre-lowered assertion target: the bound twin of
/// [`resolve_assert_target`], same strict rule (expressions evaluate
/// typed through `evaluate_bound_assert_operand`, a `$var` holding a
/// `PIPE` peeks its backend bytes, stream markers resolve to live
/// buffers). Assert leaves ride this instead of restating the match
/// at the dispatch site.
pub(super) fn resolve_bound_assert_target<P: ProcessManager>(
    target: &super::type_binder::BoundAssertTarget,
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<ResolvedAssertTarget> {
    use super::type_binder::BoundAssertTarget;
    match target {
        BoundAssertTarget::Value(arg) => {
            let value = super::args::evaluate_bound_assert_operand(arg, cx)?;
            finalize_assert_target_value(value, cx)
        }
        BoundAssertTarget::Stdout => Ok(ResolvedAssertTarget::Stdout),
        BoundAssertTarget::Stderr => Ok(ResolvedAssertTarget::Stderr),
    }
}

/// Pre-register stream assertion observers so tees feed them data before
/// the steps execute. Substring needles (`ASSERT_CONTAINS stdout|stderr`)
/// get per-step `SlidingWindow`s; `ASSERT_EQ`/`ASSERT_NE stdout` allocates the
/// generation's exact accumulator. Uses `args::resolve_arg_state` for
/// actual template expansion. Handles both top-level and WITH_IO-wrapped
/// assertions via `extract_stream_needle` / `needs_exact_stdout`.
pub(super) fn pre_register_assertions<P: ProcessManager>(
    state: &mut ExecState<P>,
    steps: &[Step],
    generation: usize,
) -> DiagnosticResult<()> {
    let mut windows = match state.assert_windows.lock() {
        Ok(guard) => guard,
        Err(_) => {
            return Err(super::diagnostics::std_assert_lock_poisoned(
                "assert_windows",
            ));
        }
    };
    let mut stderr_windows = match state.assert_windows_stderr.lock() {
        Ok(guard) => guard,
        Err(_) => {
            return Err(super::diagnostics::std_assert_lock_poisoned(
                "assert_windows_stderr",
            ));
        }
    };
    let mut exact = match state.exact_stdout.lock() {
        Ok(guard) => guard,
        Err(_) => return Err(super::diagnostics::std_assert_lock_poisoned("exact_stdout")),
    };
    for (idx, step) in steps.iter().enumerate() {
        if let Some((stream, arg)) = extract_stream_needle(&step.kind) {
            let resolved = super::args::resolve_arg_state(
                arg,
                state,
                super::type_binder::DefSite::from_step(step),
            )?;
            let map = match stream {
                AssertStream::Stdout => &mut windows,
                AssertStream::Stderr => &mut stderr_windows,
            };
            map.insert((generation, idx), SlidingWindow::new(resolved.into_bytes()));
        }
        if needs_exact_stdout(&step.kind) {
            exact.entry(generation).or_insert_with(ExactCapture::new);
        }
    }
    Ok(())
}

/// After an environment mutation (ENV or INHERIT_ENV), re-expand all
/// substring assertion needles for the current generation to reflect new
/// env values. Preserves ring buffer history via `update_needle`. Handles
/// both top-level and WITH_IO-wrapped assertions. Exact accumulators hold
/// no needle and need no sync.
#[allow(clippy::collapsible_if)]
pub(super) fn sync_iteration_assert_needles<P: ProcessManager>(
    state: &ExecState<P>,
    steps: &[Step],
    generation: usize,
) -> DiagnosticResult<()> {
    let mut windows = match state.assert_windows.lock() {
        Ok(guard) => guard,
        Err(_) => {
            return Err(super::diagnostics::std_assert_lock_poisoned(
                "assert_windows",
            ));
        }
    };
    let mut stderr_windows = match state.assert_windows_stderr.lock() {
        Ok(guard) => guard,
        Err(_) => {
            return Err(super::diagnostics::std_assert_lock_poisoned(
                "assert_windows_stderr",
            ));
        }
    };
    for (idx, step) in steps.iter().enumerate() {
        if let Some((stream, arg)) = extract_stream_needle(&step.kind) {
            let map = match stream {
                AssertStream::Stdout => &mut windows,
                AssertStream::Stderr => &mut stderr_windows,
            };
            if let Some(w) = map.get_mut(&(generation, idx)) {
                let resolved = super::args::resolve_arg_state(
                    arg,
                    state,
                    super::type_binder::DefSite::from_step(step),
                )?;
                w.update_needle(resolved.into_bytes());
            }
        }
    }
    Ok(())
}

/// Single owner for the `InheritEnv` inner needle sync: the raw arm
/// runs this after `handlers::inherit_env`, and bound dispatch runs
/// the same owner after its own `handlers::inherit_env` call. The
/// synthetic single step carries the same keys the handler just
/// consumed (today `extract_stream_needle` returns `None` for it, so
/// the pass is a no-op besides the poisoned-lock error; the shared
/// owner keeps both call sites byte-identical when that changes).
/// The outer `drive_step` post-dispatch sync stays separate via
/// `sync_env_needles`, exactly as raw does both.
fn sync_inherit_env_inner_needles<P: ProcessManager>(
    state: &ExecState<P>,
    keys: &[String],
    generation: usize,
) -> DiagnosticResult<()> {
    sync_iteration_assert_needles(
        state,
        &[Step {
            guard: None,
            kind: StepKind::InheritEnv {
                keys: keys.to_vec(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        }],
        generation,
    )
}

/// Pseudo-terminal request carried from `WITH_IO [tty]` bindings to
/// the `RUN` handlers: terminal geometry for the pty master. `None`
/// (the common case) keeps hermetic pipes. Only `with_io` populates
/// this from the step bindings; every other context constructs `None`.
/// Dimensions stay optional until spawn: unnamed sides read the host
/// terminal when one sits behind our own stdio, falling back to the
/// shared default otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TtyRequest {
    /// Terminal rows (`rows = <int>`), or `None` to read the host.
    pub rows: Option<u16>,
    /// Terminal columns (`cols = <int>`), or `None` to read the host.
    pub cols: Option<u16>,
}

/// Per-step execution context handed to every command handler.
///
/// Host-registered functions receive this context: read script state through
/// the public accessors (`get_var`, `get_env`, `cwd`) and return a `Value`.
/// The fields stay crate-private so execution invariants hold for hosts.
///
/// Output contract (load-bearing for `LET`-capture, pipes, and stream assertions):
/// handlers must emit stdout/stderr ONLY through `out`/`err` : via
/// `write_stdout` or `StreamHandle::to_stdout`/`to_stderr` : and never write
/// to host stdout directly. The step runner swaps these handles per context:
/// `LET $x: STRING = <command>` installs a spillable capture sink, `WITH_IO`
/// installs named-pipe endpoints, and the root installs the assertion tee. A handler that bypasses its context handles silently breaks all three.
pub struct StepCtx<'a, P: ProcessManager> {
    pub(super) state: &'a mut ExecState<P>,
    pub(super) process: &'a mut P,
    pub(super) stdin: CommandStdin,
    pub(super) expose_stdin: bool,
    pub(super) out: Option<StreamHandle>,
    pub(super) err: Option<StreamHandle>,
    /// Pipe backend backing `out`, when a `WITH_IO` stdout binding resolved
    /// to a script pipe. Uniform context enrichment (populated for every
    /// command, read only by consumers that need the backend, like the
    /// network bridge). `None` for inherited, captured, and tee outputs,
    /// and for OS pairs (kernel bytes are invisible).
    pub(super) out_pipe: Option<Arc<PipeInner>>,
    /// Pipe backend backing `stdin`, when a `WITH_IO` stdin binding
    /// resolved to a script pipe. Lets bridge workers run timeout-bounded
    /// reads without touching shared pipe semantics (`None` for OS pairs,
    /// which fall back to blocking reads).
    pub(super) stdin_pipe: Option<Arc<PipeInner>>,
    /// Pseudo-terminal request from an enclosing `WITH_IO [tty]`
    /// binding. `RUN` handlers spawn through the shared pty pump when
    /// this is `Some`; every other command ignores it (lowering rejects
    /// `tty` outside `RUN` before execution reaches them).
    pub(super) tty: Option<TtyRequest>,
    /// Static site of the step being executed: the dispatch stamps
    /// the step's own coordinates here, so arg evaluation resolves
    /// pre-lowered templates from retention without re-scanning.
    /// Re-dispatches of the same step (`WITH_IO`, capture) forward
    /// the parent's site; synthetic contexts (MCP, tests) stamp
    /// `DefSite::unknown()`, selecting the dynamic fallback. Fresh
    /// per dispatch, so nested executions never observe a stale site.
    pub(super) site: super::type_binder::DefSite,
}

impl<'a, P: ProcessManager> StepCtx<'a, P> {
    /// Minimal context for headless MCP tool dispatch: no stdin, caller
    /// supplied output handles, no pipe backends. Stdin is always Null
    /// so tools can never block on host input.
    pub(super) fn for_mcp(
        state: &'a mut ExecState<P>,
        process: &'a mut P,
        stdin: CommandStdin,
        out: Option<StreamHandle>,
        err: Option<StreamHandle>,
    ) -> Self {
        Self {
            state,
            process,
            stdin,
            expose_stdin: false,
            out,
            err,
            out_pipe: None,
            stdin_pipe: None,
            tty: None,
            site: super::type_binder::DefSite::unknown(),
        }
    }

    /// Shared writer behind the step error stream, when one exists (never
    /// for OS kernel pairs). Lets streaming hosts pump guest stderr live
    /// instead of buffering it to the end of the block.
    pub(super) fn err_shared(&self) -> Option<SharedOutput> {
        match self.err.clone() {
            Some(StreamHandle::Stream(writer)) => Some(writer),
            _ => None,
        }
    }

    /// Look up a script variable by name (innermost scope first).
    pub fn get_var(&self, key: &str) -> Option<Value> {
        self.state.get_var(key)
    }

    /// Look up an environment variable visible to the script: the
    /// script map, seeded at session start. Exact hit first,
    /// case-insensitive fallback on Windows.
    pub fn get_env(&self, key: &str) -> Option<String> {
        self.state.get_env(key).map(str::to_string)
    }

    /// Snapshot of the script-visible environment: `ENV` assignments
    /// layered over inherited entries, as currently scoped. Hosts staging
    /// child processes layer this over the host environment (the same
    /// contract `RUN` honors through `CommandContext`), so block-scoped
    /// `ENV` reaches the child and reverts at scope exit with no extra
    /// machinery.
    pub fn env_snapshot(&self) -> HashMap<String, String> {
        self.state.envs.as_ref().clone()
    }

    /// Materialize the session scratch hierarchy (root + `tmp`) for
    /// spawn sites that stage children without a `CommandContext`
    /// (PTY): the seeded `HOME`/`TMPDIR` paths must exist when the
    /// guest writes them, even when no `RUN` step ran first.
    pub fn ensure_scratch_materialized(&self) -> DiagnosticResult<()> {
        self.state
            .cargo_scratch
            .ensure_materialized()
            .map_err(|err| super::diagnostics::eval_scratch_materialize_failed(&err))
    }

    /// Current working directory (guarded; stays inside the workspace).
    pub fn cwd(&self) -> &GuardedPath {
        &self.state.cwd
    }

    /// Run root (guarded): the workspace the run was launched over.
    /// Unlike [`cwd`](Self::cwd), this never follows module-scope
    /// directories, so host helpers that read run-level files resolve
    /// identically from entry and hook scope.
    pub fn workspace_root(&self) -> &GuardedPath {
        self.state.fs.root()
    }

    /// Shared snapshot of every registered pure function, keyed by
    /// qualified name. Lets host-driven expansion resolve
    /// `{{ MODULE::FUNC(args) }}` through the live registry instead of
    /// hardcoding module or function names. Stateful, script, and pipe
    /// backed entries never appear here: placeholder evaluation has no
    /// step context and must stay side effect free. Dual entries
    /// contribute their template arm.
    pub fn pure_functions(&self) -> std::sync::Arc<PureTable> {
        self.state.pure_function_table()
    }

    /// Mint a fresh unbound pipe handle, like bare `LET $p: PIPE`. The
    /// backend materializes lazily on first binding; return it from a
    /// host function to hand the DSL a pipe it can bind. Tagged with the
    /// current task so promotion checks see the declaration origin.
    pub fn new_pipe(&self) -> Value {
        Value::pipe_fresh_in_task(self.state.task_id)
    }

    /// Borrow the read half of a `PIPE` value for byte streaming (see
    /// [`PipeStream`](super::PipeStream)). Unbound handles materialize as script pipes :
    /// hosts cannot spawn `RUN`, so script is the only sensible kind,
    /// and a later `RUN` binding adapts through the shared path. DSL,
    /// bridge, and host bindings on an OS-materialized handle resolve
    /// through the single-take bridge: the first call takes, repeats bail
    /// loudly (same contract as DSL consumers; use script-backed pipes
    /// for repeat or multi access).
    pub fn pipe_reader(&self, value: &Value) -> DiagnosticResult<SharedInput> {
        use oxdock_pipe::{Materialized, materialize};
        let Some(handle) = value.as_pipe_handle() else {
            return Err(super::diagnostics::std_pipe_needs_pipe(
                "pipe_reader",
                value.type_name(),
            ));
        };
        match materialize(&handle, false)? {
            Materialized::Script(backend) => Ok(backend.reader_handle()),
            #[cfg(not(miri))]
            Materialized::Os(entry) => {
                let owned = entry
                    .reader
                    .take()
                    .map_err(|_| super::diagnostics::std_pipe_handle_spent())?;
                Ok(Arc::new(Mutex::new(owned)))
            }
        }
    }

    /// Borrow the write half of a `PIPE` value for byte streaming (see
    /// [`PipeStream`](super::PipeStream)). Same materialization and take-once contract as
    /// [`StepCtx::pipe_reader`].
    pub fn pipe_writer(&self, value: &Value) -> DiagnosticResult<SharedOutput> {
        use oxdock_pipe::{Materialized, materialize};
        let Some(handle) = value.as_pipe_handle() else {
            return Err(super::diagnostics::std_pipe_needs_pipe(
                "pipe_writer",
                value.type_name(),
            ));
        };
        match materialize(&handle, false)? {
            Materialized::Script(backend) => Ok(backend.writer_handle()),
            #[cfg(not(miri))]
            Materialized::Os(entry) => {
                let owned = entry
                    .writer
                    .take()
                    .map_err(|_| super::diagnostics::std_pipe_handle_spent())?;
                Ok(Arc::new(Mutex::new(owned)))
            }
        }
    }

    /// Explicitly close a script pipe: readers drain buffered bytes, then
    /// observe EOF regardless of live writers or keeper pins. Unbound
    /// handles bail (closing a never-bound pipe is a caller bug), and
    /// OS-materialized handles bail (kernel pairs close by dropping their
    /// taken halves : drop the value instead).
    pub fn close_pipe(&self, value: &Value) -> DiagnosticResult<()> {
        let Some(handle) = value.as_pipe_handle() else {
            return Err(super::diagnostics::std_pipe_needs_pipe(
                "close_pipe",
                value.type_name(),
            ));
        };
        let Some(backend) = oxdock_pipe::script_backend(&handle) else {
            return Err(super::diagnostics::std_pipe_close_needs_script());
        };
        backend.force_close();
        Ok(())
    }

    /// Whether the current task was cancelled (`CANCEL`/`TIMEOUT`). For
    /// external host modules running blocking pumps: poll each tick so
    /// silent-but-open pipes cannot strand the task thread.
    pub fn is_cancelled(&self) -> bool {
        self.state
            .cancel_token
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Shared cancellation flag for pump threads spawned by host
    /// functions: clone into the worker and poll each tick, same as
    /// `is_cancelled`, so `CANCEL`/`TIMEOUT` ends the pump and its
    /// writer drop closes the output pipe for downstream readers.
    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.state.cancel_token)
    }

    /// Event hub for the same cancellation: supervisors of blocking
    /// pumps wait on this instead of polling the token, and every
    /// `kill`/`TIMEOUT` path marks it alongside the token store.
    pub fn cancel_hub(&self) -> Arc<oxdock_process::CancelHub> {
        Arc::clone(&self.state.cancel_hub)
    }

    /// Whether this step runs on an `ASYNC` task thread. Blocking pumps
    /// must refuse the main sequential flow.
    pub fn is_async_task(&self) -> bool {
        self.state.inside_async
    }

    /// Module-shared state stashed at registration (`HostModule::with_state`).
    /// Lets `#[oxdock_func]` bodies reach state that cannot ride in a
    /// value (endpoint registries) without hand-built closures. `None`
    /// when the module registered no such state: a programmer error at
    /// module-build time, never a script failure.
    pub fn module_state<T: Send + Sync + 'static>(
        &self,
        module: &str,
    ) -> Option<std::sync::Arc<T>> {
        self.state
            .module_states
            .get(&(module.to_string(), std::any::TypeId::of::<T>()))?
            .clone()
            .downcast::<T>()
            .ok()
    }

    /// Resolve an explicitly passed `PIPE` value to its script backend for
    /// backend-aware pump operations (explicit close, cancel). This is value-based on
    /// purpose: the ambient `out_pipe`/`stdin_pipe` fields only populate via
    /// engine-level `WITH_IO` resolution, which never runs for host function
    /// calls. Returns `None` for unbound and OS-materialized handles, which
    /// fall back to plain blocking I/O.
    pub fn pipe_backend(&self, value: &Value) -> Option<Arc<PipeInner>> {
        let handle = value.as_pipe_handle()?;
        oxdock_pipe::script_backend(&handle)
    }
}

/// Bundled inputs for [`execute_steps`]. One struct parameter keeps
/// the entry point under the argument-count lint without an
/// override; `generation` is allocated inside and threaded to
/// [`execute_steps_inner`] with the rest.
pub(super) struct ExecuteSteps<'a, P: ProcessManager> {
    pub(super) state: &'a mut ExecState<P>,
    pub(super) process: &'a mut P,
    pub(super) steps: &'a [Step],
    pub(super) stdin: CommandStdin,
    pub(super) expose_stdin: bool,
    pub(super) out: Option<StreamHandle>,
    pub(super) err: Option<StreamHandle>,
    pub(super) out_pipe: Option<Arc<PipeInner>>,
    pub(super) stdin_pipe: Option<Arc<PipeInner>>,
    pub(super) wait_at_end: bool,
}

pub(super) fn execute_steps<P: ProcessManager>(
    args: ExecuteSteps<'_, P>,
) -> DiagnosticResult<Flow> {
    let ExecuteSteps {
        state,
        process,
        steps,
        stdin,
        expose_stdin,
        out,
        err,
        out_pipe,
        stdin_pipe,
        wait_at_end,
    } = args;
    let generation = allocate_assert_generation();
    let flow = match execute_steps_inner(InnerArgs {
        state,
        process,
        generation,
        steps,
        stdin,
        expose_stdin,
        out,
        err,
        out_pipe,
        stdin_pipe,
        wait_at_end,
    }) {
        Ok(flow) => flow,
        Err(e) => {
            // A step failed before end-of-pipeline reaping ran. Join
            // background work now so the parent owns teardown: otherwise the
            // parent drops its task-registry reference while a worker still
            // lives, leaving the worker as the last registry owner to drop
            // (and join) its own handle on thread exit.
            teardown_tasks_on_error(state);
            cleanup_assertion_generation(state, generation)?;
            return Err(e);
        }
    };
    // Cleanup: remove all assertion state for this generation
    cleanup_assertion_generation(state, generation)?;
    Ok(flow)
}

/// Remove per-generation assertion observers. Runs on success and on step
/// failure so a failed pipeline never leaks windows into later runs.
fn cleanup_assertion_generation<P: ProcessManager>(
    state: &mut ExecState<P>,
    generation: usize,
) -> DiagnosticResult<()> {
    let mut windows = match state.assert_windows.lock() {
        Ok(guard) => guard,
        Err(_) => {
            return Err(super::diagnostics::std_assert_lock_poisoned(
                "assert_windows",
            ));
        }
    };
    windows.retain(|(g, _), _| *g != generation);
    let mut stderr_windows = match state.assert_windows_stderr.lock() {
        Ok(guard) => guard,
        Err(_) => {
            return Err(super::diagnostics::std_assert_lock_poisoned(
                "assert_windows_stderr",
            ));
        }
    };
    stderr_windows.retain(|(g, _), _| *g != generation);
    let mut exact = match state.exact_stdout.lock() {
        Ok(guard) => guard,
        Err(_) => return Err(super::diagnostics::std_assert_lock_poisoned("exact_stdout")),
    };
    exact.retain(|g, _| *g != generation);
    Ok(())
}

/// Join background work after a step failure, mirroring the end-of-pipeline
/// fail-fast teardown. Anonymous handles always belong to the current
/// thread. Named entries are root-owned: worker threads must never block on
/// sibling tasks, which may depend on the worker via AWAIT.
fn teardown_tasks_on_error<P: ProcessManager>(state: &mut ExecState<P>) {
    for survivor in state.bg_children.iter_mut() {
        let _ = survivor.handle.kill();
    }
    state.bg_children.clear();
    if state.inside_async {
        return;
    }
    let entries: Vec<Arc<TaskEntry>> = {
        let named = state.named_tasks.lock().unwrap_or_else(|e| e.into_inner());
        named.values().cloned().collect()
    };
    let mut to_kill: Vec<(Arc<TaskEntry>, Box<dyn BackgroundHandle>)> = Vec::new();
    for entry in &entries {
        let mut guard = entry.state.lock().unwrap_or_else(|e| e.into_inner());
        match guard.phase {
            TaskPhase::Running | TaskPhase::Awaiting => {
                guard.phase = TaskPhase::Cancelled;
                if let Some(handle) = guard.handle.take() {
                    to_kill.push((Arc::clone(entry), handle));
                }
            }
            TaskPhase::Cancelled | TaskPhase::Completed => {}
        }
    }
    for (entry, mut handle) in to_kill {
        let _ = handle.kill();
        entry.finish_teardown();
    }
}

/// Single owner for flow-vs-leaf routing. The single-step `match cmd`
/// dispatches through this; `routing_tests` pins it via the test-only
/// `step_routes_to_flow`, so a new compound shape updates once.
macro_rules! compound_step_pat {
    () => {
        StepKind::FuncDef { .. }
            | StepKind::Call { .. }
            | StepKind::Return { .. }
            | StepKind::ImportFile { .. }
            | StepKind::ImportFuncs { .. }
            | StepKind::While { .. }
            | StepKind::Break
            | StepKind::Continue
            | StepKind::For { .. }
            | StepKind::If { .. }
            | StepKind::Switch { .. }
            | StepKind::Timeout { .. }
            | StepKind::Fail { .. }
            | StepKind::Isolated { .. }
            | StepKind::WithIo { .. }
            | StepKind::Bind {
                rhs: oxdock_parser::BindRhs::Capture(_),
                ..
            }
    };
}

/// Test-only router consuming the single structural pattern. Production
/// needs no router: the single-step `match cmd` below dispatches through
/// its own `compound_step_pat!` arm.
#[cfg(test)]
fn step_routes_to_flow(cmd: &StepKind) -> bool {
    if let compound_step_pat!() = cmd {
        return true;
    }
    false
}

/// Bundled inputs for [`execute_single_step_with_generation`]. One
/// struct parameter keeps the call sites readable without an
/// argument-count override; `with_io`, capture setup, and the inner
/// loop all construct it from the same named fields.
pub(super) struct SingleStepArgs<'a, P: ProcessManager> {
    pub(super) state: &'a mut ExecState<P>,
    pub(super) process: &'a mut P,
    pub(super) cmd: &'a StepKind,
    pub(super) generation: usize,
    pub(super) idx: usize,
    pub(super) stdin: CommandStdin,
    pub(super) expose_stdin: bool,
    pub(super) out: Option<StreamHandle>,
    pub(super) err: Option<StreamHandle>,
    pub(super) out_pipe: Option<Arc<PipeInner>>,
    pub(super) stdin_pipe: Option<Arc<PipeInner>>,
    pub(super) tty: Option<TtyRequest>,
    pub(super) site: super::type_binder::DefSite,
}

/// Execute a single step with an explicit generation and index.
/// Used by `with_io` to preserve the parent step's index for assertion window keys.
pub(super) fn execute_single_step_with_generation<P: ProcessManager>(
    args: SingleStepArgs<'_, P>,
) -> DiagnosticResult<Flow> {
    let SingleStepArgs {
        state,
        process,
        cmd,
        generation,
        idx,
        stdin,
        expose_stdin,
        out,
        err,
        out_pipe,
        stdin_pipe,
        tty,
        site,
    } = args;
    let mut cx = StepCtx {
        state,
        process,
        stdin,
        expose_stdin,
        out,
        err,
        out_pipe,
        stdin_pipe,
        tty,
        site,
    };
    // Compound steps (loops, functions, imports, scoped wrappers)
    // participate in Flow and dispatch through the Flow path; every
    // other variant runs a leaf arm below and yields Done. `Bind`
    // captures run through the flow path; every other `Bind` rhs
    // runs leaf. The compound arm lives once in `compound_step_pat!`,
    // so this `match` stays wildcard-free with zero `unreachable!`.
    match cmd {
        StepKind::Run(arg) => {
            let cmd = super::args::resolve_arg(arg, &mut cx)?;
            let cmd = super::args::expand_dsl_vars(&cmd, cx.state)?;
            handlers::run(&mut cx, &cmd)
        }
        StepKind::RunExec { argv } => {
            let resolved = handlers::resolve_run_exec_argv(argv, &mut cx)?;
            handlers::run_argv(&mut cx, &resolved)
        }
        StepKind::Echo(arg) => {
            let msg = super::args::resolve_arg(arg, &mut cx)?;
            handlers::echo(&mut cx, &msg)
        }
        StepKind::AsyncBlock { .. } => handlers::dispatch_async_block(cmd, &mut cx),
        StepKind::Workdir(arg) => {
            let path = super::args::resolve_arg(arg, &mut cx)?;
            handlers::workdir(&mut cx, &path)
        }
        StepKind::Workspace(target) => handlers::workspace(&mut cx, target),
        StepKind::RemoteBlock {
            target,
            vars,
            env,
            body,
        } => super::remote::run_remote_block(&mut cx, target, vars, env, body),
        StepKind::Env { key, value } => {
            let resolved = super::args::resolve_arg(value, &mut cx)?;
            handlers::env(&mut cx, key, &resolved)
        }
        StepKind::InheritEnv { keys } => {
            handlers::inherit_env(&mut cx, keys)?;
            sync_inherit_env_inner_needles(cx.state, keys, generation)?;
            Ok(())
        }
        StepKind::IsolatedInheritEnv { keys } => {
            handlers::isolated_inherit_env(&mut cx, keys)?;
            Ok(())
        }
        StepKind::Copy {
            from_workspace,
            from_host,
            to_host,
            from,
            to,
        } => {
            if *from_host || *to_host {
                super::remote::copy_transfer(&mut cx, *from_host, *to_host, from, to)
            } else {
                let from_resolved = super::args::resolve_arg(from, &mut cx)?;
                let to_resolved = super::args::resolve_arg(to, &mut cx)?;
                handlers::copy(
                    &mut cx,
                    from_workspace.clone(),
                    &from_resolved,
                    &to_resolved,
                )
            }
        }
        StepKind::CopyGit {
            rev,
            from,
            to,
            include_dirty,
        } => {
            let rev_resolved = super::args::resolve_arg(rev, &mut cx)?;
            let from_resolved = super::args::resolve_arg(from, &mut cx)?;
            let to_resolved = super::args::resolve_arg(to, &mut cx)?;
            handlers::copy_git(
                &mut cx,
                &rev_resolved,
                &from_resolved,
                &to_resolved,
                *include_dirty,
            )
        }
        StepKind::Archive { src, dst, raw } => {
            let src_resolved = super::args::resolve_arg(src, &mut cx)?;
            let dst_resolved = super::args::resolve_arg(dst, &mut cx)?;
            handlers::archive(&mut cx, &src_resolved, &dst_resolved, *raw)
        }
        StepKind::Unarchive {
            src,
            dst,
            max_bytes,
        } => {
            let src_resolved = super::args::resolve_arg(src, &mut cx)?;
            let dst_resolved = super::args::resolve_arg(dst, &mut cx)?;
            let cap_resolved = super::args::resolve_arg_opt(max_bytes, &mut cx)?;
            handlers::unarchive(
                &mut cx,
                &src_resolved,
                &dst_resolved,
                cap_resolved.as_deref(),
            )
        }
        StepKind::Symlink {
            from_workspace,
            from,
            to,
        } => {
            let from_resolved = super::args::resolve_arg(from, &mut cx)?;
            let to_resolved = super::args::resolve_arg(to, &mut cx)?;
            handlers::symlink(
                &mut cx,
                from_workspace.clone(),
                &from_resolved,
                &to_resolved,
            )
        }
        StepKind::Mkdir(arg) => {
            let path = super::args::resolve_arg(arg, &mut cx)?;
            handlers::mkdir(&mut cx, &path)
        }
        StepKind::Install { from, to } => {
            let from_resolved = super::args::resolve_arg(from, &mut cx)?;
            let to_resolved = super::args::resolve_arg(to, &mut cx)?;
            handlers::install(&mut cx, &from_resolved, &to_resolved)
        }
        StepKind::SetExecutable { path } => {
            let resolved = super::args::resolve_arg(path, &mut cx)?;
            handlers::set_executable(&mut cx, &resolved)
        }
        StepKind::Ls(arg) => {
            let resolved = super::args::resolve_arg_opt(arg, &mut cx)?;
            handlers::ls(&mut cx, &resolved)
        }
        StepKind::Read(arg) => {
            let resolved = super::args::resolve_arg_opt(arg, &mut cx)?;
            handlers::read(&mut cx, &resolved)
        }
        StepKind::ReadLine { var } => handlers::read_line(&mut cx, var),
        StepKind::Prompt {
            var,
            message,
            default,
        } => {
            let message_resolved = super::args::resolve_arg(message, &mut cx)?;
            let default_resolved = match default {
                Some(d) => Some(super::args::resolve_arg(d, &mut cx)?),
                None => None,
            };
            handlers::prompt(&mut cx, var, &message_resolved, default_resolved.as_deref())
        }
        StepKind::ListAppend { list, item } => {
            let value = super::args::evaluate_assert_operand(item, &mut cx)?;
            handlers::push_into(&mut cx, list, value)
        }
        StepKind::Write { path, contents } => {
            let path_resolved = super::args::resolve_arg(path, &mut cx)?;
            let contents_resolved = super::args::resolve_arg_opt(contents, &mut cx)?;
            handlers::write(&mut cx, &path_resolved, contents_resolved.as_deref())
        }
        StepKind::Append { path, contents } => {
            let path_resolved = super::args::resolve_arg(path, &mut cx)?;
            let contents_resolved = super::args::resolve_arg_opt(contents, &mut cx)?;
            handlers::append(&mut cx, &path_resolved, contents_resolved.as_deref())
        }
        StepKind::AppendLine { path, contents } => {
            let path_resolved = super::args::resolve_arg(path, &mut cx)?;
            let contents_resolved = super::args::resolve_arg(contents, &mut cx)?;
            handlers::append_line(&mut cx, &path_resolved, &contents_resolved)
        }
        StepKind::Remove { path, recursive } => {
            let path_resolved = super::args::resolve_arg(path, &mut cx)?;
            handlers::remove(&mut cx, &path_resolved, *recursive)
        }
        StepKind::Expand { path, overrides } => {
            let path_resolved = super::args::resolve_arg_opt(path, &mut cx)?;
            let overrides_resolved = super::args::resolve_overrides(overrides, &mut cx)?;
            handlers::replace(&mut cx, &path_resolved, &overrides_resolved)
        }
        StepKind::AssertEq {
            hash,
            actual,
            expected,
        }
        | StepKind::AssertNe {
            hash,
            actual,
            expected,
        } => {
            let (verb, expect_equal) = match cmd {
                StepKind::AssertEq { .. } => (Command::AssertEq.as_str(), true),
                _ => (Command::AssertNe.as_str(), false),
            };
            let target = resolve_assert_target(actual, &mut cx)?;
            let expected_resolved = match expected {
                Some(e) => Some(super::args::evaluate_assert_operand(e, &mut cx)?),
                None => None,
            };
            handlers::assert_equality(
                &mut cx,
                generation,
                verb,
                expect_equal,
                hash,
                &target,
                expected_resolved.as_ref(),
            )
        }
        StepKind::AssertContains { haystack, needle } => {
            let target = resolve_assert_target(haystack, &mut cx)?;
            let needle = super::args::resolve_arg(needle, &mut cx)?;
            handlers::assert_contains(&mut cx, generation, idx, &target, &needle)
        }
        StepKind::WithIoBlock { .. } => Err(step_diag::eval_with_io_unexpanded()),
        StepKind::Exit(code) => {
            let code = super::args::resolve_arg_as_int(code, &mut cx)?;
            handlers::exit(&mut cx, code)
        }
        StepKind::Bind {
            var,
            decl_type,
            is_const,
            rhs: oxdock_parser::BindRhs::Expr(expr),
        } => handlers::assign(&mut cx, var, decl_type.clone(), expr, *is_const, site),
        StepKind::Bind {
            var,
            decl_type,
            is_const,
            rhs: oxdock_parser::BindRhs::Async(body),
        } => handlers::dispatch_assign_async(
            &mut cx,
            handlers::AssignAsync {
                var,
                decl_type,
                body,
                is_const: *is_const,
                site,
            },
        ),
        StepKind::Bind {
            var,
            decl_type,
            is_const,
            rhs: oxdock_parser::BindRhs::Await { task_var, .. },
        } => handlers::dispatch_await_capture(
            &mut cx,
            handlers::AwaitBind {
                out_var: var,
                out_type: decl_type,
                task_var,
                is_const: *is_const,
                site,
            },
        ),
        StepKind::Set { var, expr } => handlers::set_var_value(&mut cx, var, expr),
        StepKind::Await { var, .. } => handlers::dispatch_await(var, &mut cx),
        StepKind::Cancel { var, .. } => handlers::dispatch_cancel(var, &mut cx),
        StepKind::Sleep { duration } => {
            let duration = super::args::resolve_arg_as_duration(duration, &mut cx)?;
            handlers::sleep(&mut cx, &duration)
        }
        StepKind::TypeAlias { .. } => {
            // Static declaration: collected before the run and
            // resolved at first coercion. Nothing to execute.
            Ok(())
        }
        // Single compound dispatch owner: every flow shape runs the
        // Flow path straight from its arm, so there is no pre-match
        // gate and zero `unreachable!()` branches.
        compound_step_pat!() => {
            return dispatch_flow_step(cmd, &mut cx, generation, idx, site);
        }
    }?;
    Ok(Flow::Done)
}

#[allow(clippy::too_many_arguments)]
/// Position context wrapping a failing step's error: `step N` plus
/// `line L` / `col C` when the step carries coordinates (parsed
/// scripts do; hand-built steps keep the historical bare rendering).
/// Applied once per dispatch level, so nested bodies chain outer and
/// inner positions like a call path. The text prefix stays
/// byte-identical; when the step carries coordinates the position
/// also attaches natively via `with_span` on the reclaimed
/// diagnostic (innermost wins: span-less only, so outer dispatch
/// levels never clobber the inner span).
fn step_error(steps: &[Step], step: &Step, idx: usize, mut err: Diagnostic) -> Diagnostic {
    let visible = oxdock_parser::visible_step_number(steps, idx);
    let mut loc = format!("step {visible}");
    if step.line > 0 {
        loc.push_str(&format!(", line {}", step.line));
        if step.col > 0 {
            loc.push_str(&format!(", col {}", step.col));
        }
    }
    if step.line > 0 {
        let span = if step.col > 0 {
            Span::line_col(step.line, step.col)
        } else {
            Span::line_only(step.line)
        };
        // Innermost wins: outer dispatch levels never clobber the
        // inner span, so the position stays at the failure site.
        if err.span().is_none() {
            err = err.with_span(span);
        }
    }
    // Native frame storage (outermost first via prepend): renders
    // byte-identical to the historic anyhow `.context(loc)` chain.
    err.with_contexts(vec![loc])
}

/// Bundled inputs for [`execute_steps_inner`]. One struct parameter
/// keeps the function under the argument-count lint without an
/// override; call sites construct it from the same values.
struct InnerArgs<'a, P: ProcessManager> {
    state: &'a mut ExecState<P>,
    process: &'a mut P,
    generation: usize,
    steps: &'a [Step],
    stdin: CommandStdin,
    expose_stdin: bool,
    out: Option<StreamHandle>,
    err: Option<StreamHandle>,
    out_pipe: Option<Arc<PipeInner>>,
    stdin_pipe: Option<Arc<PipeInner>>,
    wait_at_end: bool,
}

/// Positional identity of one loop iteration, step agnostic: the
/// site, guard, scope counts, index, generation, env needle sync
/// flag, and raw slice. Single owner so the driver and every loop
/// (raw and bound) cannot disagree on identity. The raw slice
/// serves keeper expiry and needle sync by slice identity; the bound
/// loop passes the same 1:1 slice, so keeper parity holds on both
/// paths and only the needle flag differs per step.
struct StepView<'a> {
    site: super::type_binder::DefSite,
    guard: Option<&'a oxdock_parser::GuardExpr>,
    scope_enter: usize,
    scope_exit: usize,
    idx: usize,
    generation: usize,
    sync_env_needles: bool,
    steps: &'a [Step],
}

/// Bundled per-step driver input: mutable engine handles plus the
/// step view plus dispatch and error wrap policies. One struct
/// parameter so the driver takes no positional bool or usize soup.
/// Raw execution supplies `execute_single_step_with_generation`
/// and `step_error`; bound execution supplies its own dispatch and
/// wrap without rewriting the driver.
struct DriveStep<'a, 'b, P, D, W>
where
    P: ProcessManager,
    D: FnOnce(&mut ExecState<P>, &mut P) -> DiagnosticResult<Flow>,
    W: FnOnce(Diagnostic) -> Diagnostic,
{
    state: &'a mut ExecState<P>,
    process: &'a mut P,
    view: StepView<'b>,
    dispatch: D,
    wrap_err: W,
}

/// Single owner for one indexed step: cancel check, guard gate,
/// scope-enter pushes, dispatch policy, position wrap policy,
/// scope-exit restore, and keeper expiry. Verbatim semantics of the
/// former `execute_steps_inner` loop, so the raw loop rides it with
/// zero behavior change and the bound loop reuses it directly.
fn drive_step<P, D, W>(args: DriveStep<'_, '_, P, D, W>) -> DiagnosticResult<Flow>
where
    P: ProcessManager,
    D: FnOnce(&mut ExecState<P>, &mut P) -> DiagnosticResult<Flow>,
    W: FnOnce(Diagnostic) -> Diagnostic,
{
    let DriveStep {
        state,
        process,
        view,
        dispatch,
        wrap_err,
    } = args;
    let StepView {
        site,
        guard,
        scope_enter,
        scope_exit,
        idx,
        generation,
        sync_env_needles,
        steps,
    } = view;
    // Check for cancellation before each step
    if state.cancel_token.load(Ordering::SeqCst) {
        return Err(step_diag::eval_async_cancelled());
    }
    // Block-guard marking: the block's own static guard decides
    // (see `enter_block_scope`), not the opening step's combined
    // guard, so a live block whose first inner step carries its
    // own failing guard still marks. The push itself stays
    // structural either way.
    let should_run = guard_option_allows(guard, &state.envs);
    if scope_enter > 0 {
        let unit = super::import::active_unit_key(state);
        for _ in 0..scope_enter {
            state.enter_block_scope(&unit, site);
        }
    }
    // One position wrap per iteration: the closure funnels every
    // error path (including `?` inside match arms, which would
    // otherwise return past a post-hoc wrap) through the wrap
    // policy.
    let flow_result: DiagnosticResult<Flow> = (|| {
        if !should_run {
            Ok(Flow::Done)
        } else {
            let flow = dispatch(state, process)?;
            if sync_env_needles {
                sync_iteration_assert_needles(state, steps, generation)?;
            }
            Ok(flow)
        }
    })()
    .map_err(wrap_err);

    let restore_result = restore_scopes(state, scope_exit);
    // Keeper expiry: drop spawn-time pins whose final producer step
    // just completed, so later consumer steps in the same task observe
    // EOF. Gated on slice identity, so nested bodies executing through
    // this same loop never discharge the worker's top-level map.
    let expiry_drained = if let Some(expiry) = state.keeper_expiry.as_mut() {
        expiry.expire_step(steps, idx)
    } else {
        false
    };
    if expiry_drained {
        state.keeper_expiry = None;
    }
    let flow = flow_result?;
    restore_result?;
    Ok(flow)
}

fn execute_steps_inner<P: ProcessManager>(args: InnerArgs<'_, P>) -> DiagnosticResult<Flow> {
    let InnerArgs {
        state,
        process,
        generation,
        steps,
        stdin,
        expose_stdin,
        out,
        err,
        out_pipe,
        stdin_pipe,
        wait_at_end,
    } = args;
    // Pre-register assertion windows for this generation
    pre_register_assertions(state, steps, generation)?;

    for (idx, step) in steps.iter().enumerate() {
        let flow = drive_step(DriveStep {
            state,
            process,
            view: StepView {
                site: super::type_binder::DefSite::from_step(step),
                guard: step.guard.as_ref(),
                scope_enter: step.scope_enter,
                scope_exit: step.scope_exit,
                idx,
                generation,
                sync_env_needles: matches!(
                    &step.kind,
                    StepKind::Env { .. }
                        | StepKind::InheritEnv { .. }
                        | StepKind::IsolatedInheritEnv { .. }
                ),
                steps,
            },
            dispatch: |state: &mut ExecState<P>, process: &mut P| {
                execute_single_step_with_generation(SingleStepArgs {
                    state,
                    process,
                    cmd: &step.kind,
                    generation,
                    idx,
                    stdin: stdin.clone(),
                    expose_stdin,
                    out: out.clone(),
                    err: err.clone(),
                    out_pipe: out_pipe.clone(),
                    stdin_pipe: stdin_pipe.clone(),
                    tty: None,
                    site: super::type_binder::DefSite::from_step(step),
                })
            },
            wrap_err: |err| step_error(steps, step, idx, err),
        })?;
        match flow {
            Flow::Done => {}
            Flow::Break { .. } | Flow::Continue { .. } | Flow::Return { .. } => {
                return Ok(flow);
            }
        }
    }

    reap_pipeline_end(state, wait_at_end)
}

/// Single owner for the end-of-pipeline reap: anonymous background
/// handles plus un-awaited named tasks join here (or fail fast with
/// shared teardown). Both the raw and the bound pipeline tails ride
/// this owner, so reaping semantics live once. Verbatim body of the
/// former `execute_steps_inner` tail.
fn reap_pipeline_end<P: ProcessManager>(
    state: &mut ExecState<P>,
    wait_at_end: bool,
) -> DiagnosticResult<Flow> {
    // Poll anonymous background handles at end-of-pipeline. The shared
    // named_tasks entries are reaped only by the root context: task threads
    // must never block on sibling tasks, which may depend on this thread
    // via AWAIT (three-way deadlock). Un-awaited named tasks are still
    // reaped by the root end-poll, and explicitly awaited tasks join via
    // AWAIT. Entries are retained as Cancelled/Completed tombstones so
    // later AWAIT/CANCEL report precise errors.
    let reap_named = !state.inside_async;
    // Scope floor for `TIMEOUT`: only tasks at or above the floor join
    // at scope end. Older tasks keep running past the scope instead of
    // holding it open; `None` (pipeline top, every other scope) joins
    // everything, exactly as before.
    let floor = state.reap_floor;
    let in_scope = |id: u64| floor.map(|f| id >= f).unwrap_or(true);
    let has_bg = state.bg_children.iter().any(|c| in_scope(c.task_id));
    let named_pending = |state: &ExecState<P>| {
        reap_named
            && state
                .named_tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|(id, entry)| {
                    in_scope(*id) && !entry.state.lock().unwrap_or_else(|e| e.into_inner()).reaped
                })
    };
    let has_named = named_pending(state);
    if wait_at_end && (has_bg || has_named) {
        loop {
            let mut failed_status: Option<Diagnostic> = None;

            // Cancellation (deadline watcher or parent teardown) must break
            // the poll loop: without this, a stuck background handle would
            // hang the reaper forever. Flows into the shared fail-fast
            // teardown below.
            if failed_status.is_none() && state.cancel_token.load(Ordering::SeqCst) {
                failed_status = Some(step_diag::eval_async_cancelled());
            }

            // 1. Poll anonymous background handles. Handles below the
            // scope floor belong to outer work: never poll them here, or
            // the scope would wait out tasks it did not spawn.
            let mut i = 0;
            while i < state.bg_children.len() {
                if !in_scope(state.bg_children[i].task_id) {
                    i += 1;
                    continue;
                }
                match state.bg_children[i].handle.try_wait() {
                    Ok(Some(status)) => {
                        if !status.success() && failed_status.is_none() {
                            failed_status = Some(step_diag::eval_async_exit_status(None, &status));
                            break;
                        }
                        state.bg_children.swap_remove(i);
                    }
                    Ok(None) => {
                        i += 1;
                    }
                    Err(e) => {
                        if failed_status.is_none() {
                            failed_status = Some(e);
                        }
                        break;
                    }
                }
            }

            // 2. Poll un-awaited named tasks (root context only). Each entry
            // is probed under a short entry lock; terminal entries are
            // retained as tombstones, never removed.
            if failed_status.is_none() && reap_named {
                let entries: Vec<(u64, Arc<TaskEntry>)> = {
                    let named = state.named_tasks.lock().unwrap_or_else(|e| e.into_inner());
                    named
                        .iter()
                        .map(|(id, entry)| (*id, Arc::clone(entry)))
                        .collect()
                };
                for (id, entry) in &entries {
                    if !in_scope(*id) {
                        continue;
                    }
                    enum Poll {
                        Pending,
                        CompletedOk,
                        CompletedErr(Diagnostic),
                    }
                    let poll = {
                        let mut guard = entry.state.lock().unwrap_or_else(|e| e.into_inner());
                        match guard.phase {
                            TaskPhase::Running | TaskPhase::Awaiting => {
                                match guard.handle.as_mut() {
                                    Some(handle) => match handle.try_wait() {
                                        Ok(Some(status)) => {
                                            let _ = guard.handle.take();
                                            guard.phase = TaskPhase::Completed;
                                            if status.success() {
                                                Poll::CompletedOk
                                            } else {
                                                Poll::CompletedErr(
                                                    step_diag::eval_async_exit_status(
                                                        Some(*id),
                                                        &status,
                                                    ),
                                                )
                                            }
                                        }
                                        Ok(None) => Poll::Pending,
                                        Err(e) => {
                                            let _ = guard.handle.take();
                                            guard.phase = TaskPhase::Completed;
                                            Poll::CompletedErr(e)
                                        }
                                    },
                                    // Handle taken by a concurrent CANCEL/AWAIT
                                    // teardown; the barrier below rendezvouses.
                                    None => Poll::Pending,
                                }
                            }
                            TaskPhase::Cancelled | TaskPhase::Completed => Poll::Pending,
                        }
                    };
                    match poll {
                        Poll::Pending => {}
                        Poll::CompletedOk => {
                            entry.finish_teardown();
                        }
                        Poll::CompletedErr(e) => {
                            entry.finish_teardown();
                            if failed_status.is_none() {
                                failed_status = Some(e);
                            }
                            break;
                        }
                    }
                }
            }

            // 3. Fail-fast teardown (named entries are root-owned; task
            // threads only tear down their own anonymous children).
            // Handles are taken under short locks and killed outside every
            // lock; tombstones are retained.
            if let Some(err) = failed_status {
                for survivor in state.bg_children.iter_mut() {
                    if in_scope(survivor.task_id) {
                        let _ = survivor.handle.kill();
                    }
                }
                if reap_named {
                    let entries: Vec<(u64, Arc<TaskEntry>)> = {
                        let named = state.named_tasks.lock().unwrap_or_else(|e| e.into_inner());
                        named
                            .iter()
                            .map(|(id, entry)| (*id, Arc::clone(entry)))
                            .collect()
                    };
                    let mut to_kill: Vec<(Arc<TaskEntry>, Box<dyn BackgroundHandle>)> = Vec::new();
                    for (id, entry) in &entries {
                        if !in_scope(*id) {
                            continue;
                        }
                        let mut guard = entry.state.lock().unwrap_or_else(|e| e.into_inner());
                        match guard.phase {
                            TaskPhase::Running | TaskPhase::Awaiting => {
                                guard.phase = TaskPhase::Cancelled;
                                if let Some(handle) = guard.handle.take() {
                                    to_kill.push((Arc::clone(entry), handle));
                                }
                            }
                            TaskPhase::Cancelled | TaskPhase::Completed => {}
                        }
                    }
                    for (entry, mut handle) in to_kill {
                        let _ = handle.kill();
                        entry.finish_teardown();
                    }
                }
                // Drop only the scope's own handles: outer work keeps
                // running past a scope teardown, and the pipeline-top
                // teardown still owns it.
                state.bg_children.retain(|c| !in_scope(c.task_id));
                return Err(err);
            }

            let bg_empty = !state.bg_children.iter().any(|c| in_scope(c.task_id));
            if bg_empty && !named_pending(state) {
                return Ok(Flow::Done);
            }
            // Rendezvous: a concurrent CANCEL/AWAIT on another thread may
            // own teardown of a Cancelled-but-unreaped entry. Wait for it
            // instead of spinning, so this thread never outruns the join.
            if reap_named {
                let unreaped: Vec<Arc<TaskEntry>> = {
                    let named = state.named_tasks.lock().unwrap_or_else(|e| e.into_inner());
                    named
                        .iter()
                        .filter(|(id, entry)| {
                            if !in_scope(**id) {
                                return false;
                            }
                            let guard = entry.state.lock().unwrap_or_else(|e| e.into_inner());
                            matches!(guard.phase, TaskPhase::Cancelled) && !guard.reaped
                        })
                        .map(|(_, entry)| Arc::clone(entry))
                        .collect()
                };
                for entry in &unreaped {
                    entry.wait_reaped();
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    Ok(Flow::Done)
}

/// Bundled inputs for [`execute_bound_program`]: the retained
/// entry-unit bound steps plus the raw top-level slice they stay
/// 1:1 with. The raw slice serves positions, needles, and the
/// length-divergence tripwire only; dispatch never reads raw args.
/// One struct parameter so the entry point takes no positional soup.
pub(super) struct BoundProgramArgs<'a, 'b, P: ProcessManager> {
    pub(super) state: &'a mut ExecState<P>,
    pub(super) process: &'a mut P,
    pub(super) bound: &'b [super::type_binder::BoundStep],
    pub(super) steps: &'b [Step],
    pub(super) stdin: CommandStdin,
    pub(super) expose_stdin: bool,
    pub(super) out: Option<StreamHandle>,
    pub(super) err: Option<StreamHandle>,
    pub(super) out_pipe: Option<Arc<PipeInner>>,
    pub(super) stdin_pipe: Option<Arc<PipeInner>>,
    pub(super) wait_at_end: bool,
}

/// Bound pipeline body inputs: the outer bundle plus the allocated
/// generation. One struct parameter so the body takes no positional
/// bool or usize soup.
struct BoundInnerArgs<'a, 'b, P: ProcessManager> {
    state: &'a mut ExecState<P>,
    process: &'a mut P,
    bound: &'b [super::type_binder::BoundStep],
    steps: &'b [Step],
    generation: usize,
    stdin: CommandStdin,
    expose_stdin: bool,
    out: Option<StreamHandle>,
    err: Option<StreamHandle>,
    out_pipe: Option<Arc<PipeInner>>,
    stdin_pipe: Option<Arc<PipeInner>>,
    wait_at_end: bool,
}

pub(super) fn execute_bound_program<P: ProcessManager>(
    args: BoundProgramArgs<'_, '_, P>,
) -> DiagnosticResult<Flow> {
    let BoundProgramArgs {
        state,
        process,
        bound,
        steps,
        stdin,
        expose_stdin,
        out,
        err,
        out_pipe,
        stdin_pipe,
        wait_at_end,
    } = args;
    let generation = allocate_assert_generation();
    let flow = match execute_bound_inner(BoundInnerArgs {
        state,
        process,
        bound,
        steps,
        generation,
        stdin,
        expose_stdin,
        out,
        err,
        out_pipe,
        stdin_pipe,
        wait_at_end,
    }) {
        Ok(flow) => flow,
        Err(e) => {
            // A step failed before end-of-pipeline reaping ran. Join
            // background work now so the parent owns teardown: otherwise the
            // parent drops its task-registry reference while a worker still
            // lives, leaving the worker as the last registry owner to drop
            // (and join) its own handle on thread exit.
            teardown_tasks_on_error(state);
            cleanup_assertion_generation(state, generation)?;
            return Err(e);
        }
    };
    // Cleanup: remove all assertion state for this generation
    cleanup_assertion_generation(state, generation)?;
    Ok(flow)
}

/// Bundled bound dispatch input: the bound kind plus its 1:1 raw
/// mirror, the enclosing bound step (fail-closed coordinates), and
/// the assertion generation plus step index. One struct parameter so
/// the top-level loop and the `WITH_IO` single-command wrapper ride
/// the same dispatch identity without positional soup.
pub(super) struct BoundDispatch<'a> {
    pub kind: &'a super::type_binder::BoundStepKind,
    pub raw: &'a StepKind,
    pub bstep: &'a super::type_binder::BoundStep,
    pub idx: usize,
    pub generation: usize,
}

/// Single owner for bound kind dispatch: every migrated leaf plus the
/// compound bodies plus the `Legacy` gate table lives in this one
/// match. The top-level bound loop rides it per step and the `WITH_IO`
/// single-command wrapper rides it for the wrapped command, so inner
/// dispatch never duplicates the match. New migrated leaves add
/// handler lines inside this match only, never another driver.
pub(super) fn dispatch_bound_kind<P: ProcessManager>(
    mut cx: StepCtx<'_, P>,
    args: BoundDispatch<'_>,
) -> DiagnosticResult<Flow> {
    use super::type_binder::BoundStepKind;
    let BoundDispatch {
        kind,
        raw,
        bstep,
        idx,
        generation,
    } = args;
    match kind {
        BoundStepKind::Echo(arg) => {
            let msg = super::args::resolve_bound_arg(arg, &mut cx)?;
            handlers::echo(&mut cx, &msg)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Env { key, value } => {
            let resolved = super::args::resolve_bound_arg(value, &mut cx)?;
            handlers::env(&mut cx, key, &resolved)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Run(arg) => {
            let cmd = super::args::resolve_bound_arg(arg, &mut cx)?;
            let cmd = super::args::expand_dsl_vars(&cmd, cx.state)?;
            handlers::run(&mut cx, &cmd)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Workdir(arg) => {
            let path = super::args::resolve_bound_arg(arg, &mut cx)?;
            handlers::workdir(&mut cx, &path)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Mkdir(arg) => {
            let path = super::args::resolve_bound_arg(arg, &mut cx)?;
            handlers::mkdir(&mut cx, &path)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Exit(arg) => {
            let code = super::args::resolve_bound_arg_as_int(arg, &mut cx)?;
            handlers::exit(&mut cx, code)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Sleep { duration } => {
            let duration = super::args::resolve_bound_arg_as_duration(duration, &mut cx)?;
            handlers::sleep(&mut cx, &duration)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Write { path, contents } => {
            let path = super::args::resolve_bound_arg(path, &mut cx)?;
            let contents = super::args::resolve_bound_arg_opt(contents, &mut cx)?;
            handlers::write(&mut cx, &path, contents.as_deref())?;
            Ok(Flow::Done)
        }
        BoundStepKind::Append { path, contents } => {
            let path = super::args::resolve_bound_arg(path, &mut cx)?;
            let contents = super::args::resolve_bound_arg_opt(contents, &mut cx)?;
            handlers::append(&mut cx, &path, contents.as_deref())?;
            Ok(Flow::Done)
        }
        BoundStepKind::SetExecutable(path) => {
            let path = super::args::resolve_bound_arg(path, &mut cx)?;
            handlers::set_executable(&mut cx, &path)?;
            Ok(Flow::Done)
        }
        BoundStepKind::AppendLine { path, contents } => {
            let path = super::args::resolve_bound_arg(path, &mut cx)?;
            let contents = super::args::resolve_bound_arg(contents, &mut cx)?;
            handlers::append_line(&mut cx, &path, &contents)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Remove { path, recursive } => {
            let path = super::args::resolve_bound_arg(path, &mut cx)?;
            handlers::remove(&mut cx, &path, *recursive)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Install { from, to } => {
            let from = super::args::resolve_bound_arg(from, &mut cx)?;
            let to = super::args::resolve_bound_arg(to, &mut cx)?;
            handlers::install(&mut cx, &from, &to)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Symlink {
            from_workspace,
            from,
            to,
        } => {
            let from = super::args::resolve_bound_arg(from, &mut cx)?;
            let to = super::args::resolve_bound_arg(to, &mut cx)?;
            handlers::symlink(&mut cx, from_workspace.clone(), &from, &to)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Ls(arg) => {
            let resolved = super::args::resolve_bound_arg_opt(arg, &mut cx)?;
            handlers::ls(&mut cx, &resolved)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Read(arg) => {
            let resolved = super::args::resolve_bound_arg_opt(arg, &mut cx)?;
            handlers::read(&mut cx, &resolved)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Archive { src, dst, raw } => {
            let src = super::args::resolve_bound_arg(src, &mut cx)?;
            let dst = super::args::resolve_bound_arg(dst, &mut cx)?;
            handlers::archive(&mut cx, &src, &dst, *raw)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Unarchive {
            src,
            dst,
            max_bytes,
        } => {
            let src = super::args::resolve_bound_arg(src, &mut cx)?;
            let dst = super::args::resolve_bound_arg(dst, &mut cx)?;
            let cap = super::args::resolve_bound_arg_opt(max_bytes, &mut cx)?;
            handlers::unarchive(&mut cx, &src, &dst, cap.as_deref())?;
            Ok(Flow::Done)
        }
        BoundStepKind::CopyGit {
            rev,
            from,
            to,
            include_dirty,
        } => {
            let rev = super::args::resolve_bound_arg(rev, &mut cx)?;
            let from = super::args::resolve_bound_arg(from, &mut cx)?;
            let to = super::args::resolve_bound_arg(to, &mut cx)?;
            handlers::copy_git(&mut cx, &rev, &from, &to, *include_dirty)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Workspace(target) => {
            handlers::workspace(&mut cx, target)?;
            Ok(Flow::Done)
        }
        BoundStepKind::InheritEnv { keys } => {
            handlers::inherit_env(&mut cx, keys)?;
            sync_inherit_env_inner_needles(cx.state, keys, generation)?;
            Ok(Flow::Done)
        }
        BoundStepKind::IsolatedInheritEnv { keys } => {
            handlers::isolated_inherit_env(&mut cx, keys)?;
            Ok(Flow::Done)
        }
        BoundStepKind::ReadLine { var } => {
            handlers::read_line(&mut cx, var)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Prompt {
            var,
            message,
            default,
        } => {
            let message = super::args::resolve_bound_arg(message, &mut cx)?;
            let default = super::args::resolve_bound_arg_opt(default, &mut cx)?;
            handlers::prompt(&mut cx, var, &message, default.as_deref())?;
            Ok(Flow::Done)
        }
        BoundStepKind::Set { var, expr } => {
            handlers::set_var_value(&mut cx, var, expr)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Await { var } => {
            handlers::dispatch_await(var, &mut cx)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Cancel { var } => {
            handlers::dispatch_cancel(var, &mut cx)?;
            Ok(Flow::Done)
        }
        BoundStepKind::TypeAlias => {
            // Static declaration: collected before the run and
            // resolved at first coercion. Nothing to execute.
            Ok(Flow::Done)
        }
        BoundStepKind::Copy {
            from_workspace,
            from_host,
            to_host,
            from,
            to,
        } => {
            if *from_host || *to_host {
                super::remote::copy_transfer_bound(&mut cx, *from_host, *to_host, from, to)?;
            } else {
                let from = super::args::resolve_bound_arg(from, &mut cx)?;
                let to = super::args::resolve_bound_arg(to, &mut cx)?;
                handlers::copy(&mut cx, from_workspace.clone(), &from, &to)?;
            }
            Ok(Flow::Done)
        }
        BoundStepKind::RunExec { argv } => {
            let resolved = handlers::resolve_bound_run_exec_argv(argv, &mut cx)?;
            handlers::run_argv(&mut cx, &resolved)?;
            Ok(Flow::Done)
        }
        BoundStepKind::ListAppend { list, item } => {
            let value = super::args::evaluate_bound_assert_operand(item, &mut cx)?;
            handlers::push_into(&mut cx, list, value)?;
            Ok(Flow::Done)
        }
        BoundStepKind::AssertEq {
            hash,
            actual,
            expected,
        } => {
            let target = resolve_bound_assert_target(actual, &mut cx)?;
            let expected = match expected {
                Some(e) => Some(super::args::evaluate_bound_assert_operand(e, &mut cx)?),
                None => None,
            };
            handlers::assert_equality(
                &mut cx,
                generation,
                Command::AssertEq.as_str(),
                true,
                hash,
                &target,
                expected.as_ref(),
            )?;
            Ok(Flow::Done)
        }
        BoundStepKind::AssertNe {
            hash,
            actual,
            expected,
        } => {
            let target = resolve_bound_assert_target(actual, &mut cx)?;
            let expected = match expected {
                Some(e) => Some(super::args::evaluate_bound_assert_operand(e, &mut cx)?),
                None => None,
            };
            handlers::assert_equality(
                &mut cx,
                generation,
                Command::AssertNe.as_str(),
                false,
                hash,
                &target,
                expected.as_ref(),
            )?;
            Ok(Flow::Done)
        }
        BoundStepKind::AssertContains { haystack, needle } => {
            let target = resolve_bound_assert_target(haystack, &mut cx)?;
            let needle = super::args::resolve_bound_arg(needle, &mut cx)?;
            handlers::assert_contains(&mut cx, generation, idx, &target, &needle)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Expand { path, overrides } => {
            let path = super::args::resolve_bound_arg_opt(path, &mut cx)?;
            let overrides = super::args::resolve_bound_overrides(overrides, &mut cx)?;
            handlers::replace(&mut cx, &path, &overrides)?;
            Ok(Flow::Done)
        }
        BoundStepKind::Bind {
            var,
            decl_type,
            is_const,
            expr,
        } => {
            let site = cx.site;
            handlers::assign(&mut cx, var, decl_type.clone(), expr, *is_const, site)?;
            Ok(Flow::Done)
        }
        BoundStepKind::BindAwait {
            var,
            decl_type,
            is_const,
            task_var,
        } => {
            let site = cx.site;
            handlers::dispatch_await_capture(
                &mut cx,
                handlers::AwaitBind {
                    out_var: var,
                    out_type: decl_type,
                    task_var,
                    is_const: *is_const,
                    site,
                },
            )?;
            Ok(Flow::Done)
        }
        BoundStepKind::BindCapture {
            var,
            decl_type,
            is_const,
            cmd,
        } => {
            // Same 1:1 mirror contract as the single-command
            // wrapper: the raw command carries spans plus the shape
            // probe while the bound command dispatches. A non-`Bind`
            // capture raw step here is a binder bug, failed closed on
            // the scope divergence key.
            let site = cx.site;
            match raw {
                StepKind::Bind {
                    rhs: oxdock_parser::BindRhs::Capture(raw_cmd),
                    ..
                } => handlers::assign_capture_bound(
                    &mut cx,
                    handlers::AssignCaptureBound {
                        generation,
                        idx,
                        var,
                        decl_type,
                        cmd,
                        raw_cmd,
                        is_const: *is_const,
                        site,
                        bstep,
                    },
                ),
                _ => Err(step_diag::eval_closure_missing_scope_diverged()),
            }
        }
        BoundStepKind::BindAsync {
            var,
            decl_type,
            is_const,
            body,
        } => {
            // Same 1:1 mirror contract as the other `Bind` shapes: the
            // raw body carries keeper expiry, the returns-value walk,
            // spans, and needles while the bound body dispatches in the
            // worker thread. A non-`Async` raw step here is a binder
            // bug, failed closed on the scope divergence key.
            let site = cx.site;
            match raw {
                StepKind::Bind {
                    rhs: oxdock_parser::BindRhs::Async(raw_body),
                    ..
                } => {
                    handlers::assign_async_bound(
                        &mut cx,
                        handlers::AssignAsyncBound {
                            var,
                            decl_type,
                            body,
                            raw_body,
                            is_const: *is_const,
                            site,
                        },
                    )?;
                    Ok(Flow::Done)
                }
                _ => Err(step_diag::eval_closure_missing_scope_diverged()),
            }
        }
        BoundStepKind::Break => Ok(Flow::Break { idx }),
        BoundStepKind::Continue => Ok(Flow::Continue { idx }),
        BoundStepKind::Return { expr } => handlers::handle_return(&mut cx, idx, expr),
        BoundStepKind::Isolated { body } => {
            // The carried raw slice is the binder's 1:1
            // mirror: needle windows, keeper expiry, and
            // error spans ride it while dispatch rides the
            // bound body. A non-`Isolated` raw step here
            // is a binder bug, failed closed on the scope
            // divergence key.
            let raw_body = match raw {
                StepKind::Isolated { body } => body,
                _ => return Err(step_diag::eval_closure_missing_scope_diverged()),
            };
            handlers::isolated_bound(&mut cx, body, raw_body)
        }
        BoundStepKind::While { cond, body } => {
            // Same 1:1 mirror contract as `Isolated`: the
            // raw body carries spans and needles while the
            // bound body dispatches. A non-`While` raw step
            // here is a binder bug, failed closed on the
            // scope divergence key.
            let raw_body = match raw {
                StepKind::While { body, .. } => body,
                _ => return Err(step_diag::eval_closure_missing_scope_diverged()),
            };
            handlers::while_loop_bound(&mut cx, cond, body, raw_body)
        }
        BoundStepKind::If {
            cond,
            then_body,
            else_ifs,
            else_body,
        } => {
            // Same 1:1 mirror contract: every raw branch
            // carries spans and needles while its bound twin
            // dispatches. A non-`If` raw step here is a
            // binder bug, failed closed on the scope
            // divergence key; inner shape mismatches fail
            // closed inside the handler owner.
            match raw {
                StepKind::If {
                    then_body: then_raw,
                    else_ifs: else_ifs_raw,
                    else_body: else_raw,
                    ..
                } => handlers::if_then_bound(
                    &mut cx,
                    handlers::IfBound {
                        cond,
                        then_bound: then_body,
                        else_ifs,
                        else_bound: else_body,
                        then_raw,
                        else_ifs_raw,
                        else_raw,
                    },
                ),
                _ => Err(step_diag::eval_closure_missing_scope_diverged()),
            }
        }
        BoundStepKind::For {
            key_var,
            key_type,
            var,
            var_type,
            in_expr,
            body,
        } => {
            // Same 1:1 mirror contract: the raw body carries
            // spans and needles while the bound body
            // dispatches per iteration. A non-`For` raw step
            // here is a binder bug, failed closed on the
            // scope divergence key.
            let site = cx.site;
            match raw {
                StepKind::For { body: raw_body, .. } => handlers::for_loop_bound(
                    &mut cx,
                    handlers::ForLoopBound {
                        key_var: key_var.as_deref(),
                        key_type: key_type.as_deref(),
                        val_var: var,
                        val_type: var_type,
                        in_expr,
                        bound: body,
                        raw: raw_body,
                        site,
                    },
                ),
                _ => Err(step_diag::eval_closure_missing_scope_diverged()),
            }
        }
        BoundStepKind::Timeout { duration, body } => {
            // Same 1:1 mirror contract: the duration
            // resolves through the shared bound arg reader
            // (byte-identical to raw) and the raw body
            // carries spans and needles while the bound body
            // dispatches. A non-`Timeout` raw step here is a
            // binder bug, failed closed on the scope
            // divergence key.
            let duration = super::args::resolve_bound_arg_as_duration(duration, &mut cx)?;
            match raw {
                StepKind::Timeout { body: raw_body, .. } => {
                    handlers::timeout_bound(&mut cx, &duration, body, raw_body)
                }
                _ => Err(step_diag::eval_closure_missing_scope_diverged()),
            }
        }
        BoundStepKind::Fail {
            code,
            message,
            body,
        } => {
            // Same 1:1 mirror contract: the raw body carries
            // spans and needles while the bound body
            // dispatches; code plus message resolve through
            // the shared bound readers after the body,
            // inside the handler owner. A non-`Fail` raw
            // step here is a binder bug, failed closed on
            // the scope divergence key.
            match raw {
                StepKind::Fail { body: raw_body, .. } => handlers::fail_bound(
                    &mut cx,
                    handlers::FailBound {
                        code,
                        message,
                        bound: body,
                        raw: raw_body,
                    },
                ),
                _ => Err(step_diag::eval_closure_missing_scope_diverged()),
            }
        }
        BoundStepKind::Switch {
            discriminant,
            cases,
            default_body,
        } => {
            // Same 1:1 mirror contract: every raw arm
            // carries spans and needles while its bound twin
            // dispatches. A non-`Switch` raw step here is a
            // binder bug, failed closed on the scope
            // divergence key; arm-count and `DEFAULT`-shape
            // mismatches fail closed inside the handler
            // owner before guard evaluation.
            match raw {
                StepKind::Switch {
                    cases: cases_raw,
                    default_body: default_raw,
                    ..
                } => handlers::switch_run_bound(
                    &mut cx,
                    handlers::SwitchBound {
                        discriminant: discriminant.as_ref(),
                        cases,
                        default_bound: default_body,
                        cases_raw,
                        default_raw,
                    },
                ),
                _ => Err(step_diag::eval_closure_missing_scope_diverged()),
            }
        }
        BoundStepKind::WithIo { bindings, cmd } => {
            // Single-kind wrapper: the raw command carries spans
            // and needles while its bound twin dispatches. A
            // non-`WithIo` raw step here is a binder bug, failed
            // closed on the scope divergence key.
            match raw {
                StepKind::WithIo { cmd: raw_cmd, .. } => handlers::with_io_bound(
                    &mut cx,
                    handlers::WithIoBound {
                        bindings,
                        cmd,
                        raw_cmd,
                        bstep,
                        idx,
                        generation,
                    },
                ),
                _ => Err(step_diag::eval_closure_missing_scope_diverged()),
            }
        }
        BoundStepKind::Call { name, args } => {
            // Statement call: arguments evaluate in the shared
            // call owner, byte-identical to raw; the callee body
            // stays raw until `FUNC` migrates. The return value
            // discards, exactly like the raw statement arm.
            let _ = handlers::call_func_value(&mut cx, name, args)?;
            Ok(Flow::Done)
        }
        BoundStepKind::ImportFile { path, alias } => {
            // Whole-file import: the path plus alias borrow straight
            // into the shared import owner, byte-identical to raw;
            // the loaded body stays raw until `FUNC` migrates.
            handlers::run_import(oxdock_parser::StepImport::Full { path, alias }, &mut cx)?;
            Ok(Flow::Done)
        }
        BoundStepKind::ImportFuncs {
            path,
            alias,
            func_names,
            type_names,
        } => {
            // Harvest import: same shared owner, same raw-body reuse
            // as the whole-file shape.
            handlers::run_import(
                oxdock_parser::StepImport::Harvest {
                    path,
                    alias: alias.as_deref(),
                    func_names,
                    type_names,
                },
                &mut cx,
            )?;
            Ok(Flow::Done)
        }
        BoundStepKind::WithIoBlock { bindings } => {
            // Unexpanded block marker: bindings borrow straight into
            // the shared owner, byte-identical to raw (always errors).
            handlers::with_io_block(&mut cx, generation, idx, bindings)?;
            Ok(Flow::Done)
        }
        BoundStepKind::AsyncBlock { body } => {
            // Fire-and-forget spawn: the raw body carries spans and
            // keeper-expiry walks while the bound body dispatches in
            // the worker thread. Length divergence fails closed
            // synchronously inside the handler owner, before any
            // spawn side effect. A non-`AsyncBlock` raw step here is
            // a binder bug, failed closed on the scope divergence
            // key.
            match raw {
                StepKind::AsyncBlock { body: raw_body } => {
                    handlers::async_block_bound(
                        &mut cx,
                        handlers::AsyncBlockBound { body, raw_body },
                    )?;
                    Ok(Flow::Done)
                }
                _ => Err(step_diag::eval_closure_missing_scope_diverged()),
            }
        }
        BoundStepKind::RemoteBlock {
            target,
            vars,
            env,
            body,
        } => {
            // Sealed remote body: the header borrows straight into
            // the shared owner; guest mode dispatches the bound body
            // locally while host mode ships from the raw mirror,
            // byte-identical to raw. Length divergence fails closed
            // synchronously inside the handler owner, before any
            // session or transport side effect. A non-`RemoteBlock`
            // raw step here is a binder bug, failed closed on the
            // scope divergence key.
            match raw {
                StepKind::RemoteBlock { body: raw_body, .. } => {
                    handlers::remote_bound(
                        &mut cx,
                        handlers::RemoteBound {
                            target,
                            vars,
                            env,
                            body,
                            raw_body,
                        },
                    )?;
                    Ok(Flow::Done)
                }
                _ => Err(step_diag::eval_closure_missing_scope_diverged()),
            }
        }
        BoundStepKind::Legacy(kind) => {
            // Single gate table for migrated families: the
            // binder never emits `Legacy` around these, so
            // reaching one is a binder bug and fails closed.
            // Every other kind falls through to the raw
            // re-dispatch below. A new migrated leaf adds one
            // arm here, never another `if matches!`.
            match kind {
                StepKind::Echo(_) => {
                    return Err(step_diag::eval_bound_legacy_echo(bstep));
                }
                StepKind::Env { .. } => {
                    return Err(step_diag::eval_bound_legacy_env(bstep));
                }
                StepKind::Run(_) => {
                    return Err(step_diag::eval_bound_legacy_run(bstep));
                }
                StepKind::Workdir(_) => {
                    return Err(step_diag::eval_bound_legacy_workdir(bstep));
                }
                StepKind::Mkdir(_) => {
                    return Err(step_diag::eval_bound_legacy_mkdir(bstep));
                }
                StepKind::Exit(_) => {
                    return Err(step_diag::eval_bound_legacy_exit(bstep));
                }
                StepKind::Sleep { .. } => {
                    return Err(step_diag::eval_bound_legacy_sleep(bstep));
                }
                StepKind::Write { .. } => {
                    return Err(step_diag::eval_bound_legacy_write(bstep));
                }
                StepKind::Append { .. } => {
                    return Err(step_diag::eval_bound_legacy_append(bstep));
                }
                StepKind::SetExecutable { .. } => {
                    return Err(step_diag::eval_bound_legacy_set_executable(bstep));
                }
                StepKind::AppendLine { .. } => {
                    return Err(step_diag::eval_bound_legacy_append_line(bstep));
                }
                StepKind::Remove { .. } => {
                    return Err(step_diag::eval_bound_legacy_remove(bstep));
                }
                StepKind::Install { .. } => {
                    return Err(step_diag::eval_bound_legacy_install(bstep));
                }
                StepKind::Symlink { .. } => {
                    return Err(step_diag::eval_bound_legacy_symlink(bstep));
                }
                StepKind::Ls(_) => {
                    return Err(step_diag::eval_bound_legacy_ls(bstep));
                }
                StepKind::Read(_) => {
                    return Err(step_diag::eval_bound_legacy_read(bstep));
                }
                StepKind::Archive { .. } => {
                    return Err(step_diag::eval_bound_legacy_archive(bstep));
                }
                StepKind::Unarchive { .. } => {
                    return Err(step_diag::eval_bound_legacy_unarchive(bstep));
                }
                StepKind::CopyGit { .. } => {
                    return Err(step_diag::eval_bound_legacy_copy_git(bstep));
                }
                StepKind::Workspace(_) => {
                    return Err(step_diag::eval_bound_legacy_workspace(bstep));
                }
                StepKind::InheritEnv { .. } => {
                    return Err(step_diag::eval_bound_legacy_inherit_env(bstep));
                }
                StepKind::IsolatedInheritEnv { .. } => {
                    return Err(step_diag::eval_bound_legacy_isolated_inherit_env(bstep));
                }
                StepKind::ReadLine { .. } => {
                    return Err(step_diag::eval_bound_legacy_read_line(bstep));
                }
                StepKind::Prompt { .. } => {
                    return Err(step_diag::eval_bound_legacy_prompt(bstep));
                }
                StepKind::Set { .. } => {
                    return Err(step_diag::eval_bound_legacy_set(bstep));
                }
                StepKind::Await { .. } => {
                    return Err(step_diag::eval_bound_legacy_await(bstep));
                }
                StepKind::Cancel { .. } => {
                    return Err(step_diag::eval_bound_legacy_cancel(bstep));
                }
                StepKind::TypeAlias { .. } => {
                    return Err(step_diag::eval_bound_legacy_type_alias(bstep));
                }
                StepKind::Copy { .. } => {
                    return Err(step_diag::eval_bound_legacy_copy(bstep));
                }
                StepKind::RunExec { .. } => {
                    return Err(step_diag::eval_bound_legacy_run_exec(bstep));
                }
                StepKind::ListAppend { .. } => {
                    return Err(step_diag::eval_bound_legacy_list_append(bstep));
                }
                StepKind::AssertEq { .. } => {
                    return Err(step_diag::eval_bound_legacy_assert_eq(bstep));
                }
                StepKind::AssertNe { .. } => {
                    return Err(step_diag::eval_bound_legacy_assert_ne(bstep));
                }
                StepKind::AssertContains { .. } => {
                    return Err(step_diag::eval_bound_legacy_assert_contains(bstep));
                }
                StepKind::Expand { .. } => {
                    return Err(step_diag::eval_bound_legacy_expand(bstep));
                }
                StepKind::Bind {
                    rhs: oxdock_parser::BindRhs::Expr(_),
                    ..
                } => {
                    return Err(step_diag::eval_bound_legacy_bind(bstep));
                }
                StepKind::Bind {
                    rhs: oxdock_parser::BindRhs::Await { .. },
                    ..
                } => {
                    return Err(step_diag::eval_bound_legacy_bind_await(bstep));
                }
                StepKind::Bind {
                    rhs: oxdock_parser::BindRhs::Capture(_),
                    ..
                } => {
                    return Err(step_diag::eval_bound_legacy_bind_capture(bstep));
                }
                StepKind::Bind {
                    rhs: oxdock_parser::BindRhs::Async(_),
                    ..
                } => {
                    return Err(step_diag::eval_bound_legacy_bind_async(bstep));
                }
                StepKind::Break => {
                    return Err(step_diag::eval_bound_legacy_break(bstep));
                }
                StepKind::Continue => {
                    return Err(step_diag::eval_bound_legacy_continue(bstep));
                }
                StepKind::Return { .. } => {
                    return Err(step_diag::eval_bound_legacy_return(bstep));
                }
                StepKind::Isolated { .. } => {
                    return Err(step_diag::eval_bound_legacy_isolated(bstep));
                }
                StepKind::While { .. } => {
                    return Err(step_diag::eval_bound_legacy_while(bstep));
                }
                StepKind::If { .. } => {
                    return Err(step_diag::eval_bound_legacy_if(bstep));
                }
                StepKind::For { .. } => {
                    return Err(step_diag::eval_bound_legacy_for(bstep));
                }
                StepKind::Timeout { .. } => {
                    return Err(step_diag::eval_bound_legacy_timeout(bstep));
                }
                StepKind::Fail { .. } => {
                    return Err(step_diag::eval_bound_legacy_fail(bstep));
                }
                StepKind::Switch { .. } => {
                    return Err(step_diag::eval_bound_legacy_switch(bstep));
                }
                StepKind::WithIo { .. } => {
                    return Err(step_diag::eval_bound_legacy_with_io(bstep));
                }
                StepKind::Call { .. } => {
                    return Err(step_diag::eval_bound_legacy_call(bstep));
                }
                StepKind::ImportFile { .. } => {
                    return Err(step_diag::eval_bound_legacy_import_file(bstep));
                }
                StepKind::ImportFuncs { .. } => {
                    return Err(step_diag::eval_bound_legacy_import_funcs(bstep));
                }
                StepKind::WithIoBlock { .. } => {
                    return Err(step_diag::eval_bound_legacy_with_io_block(bstep));
                }
                StepKind::AsyncBlock { .. } => {
                    return Err(step_diag::eval_bound_legacy_async_block(bstep));
                }
                StepKind::RemoteBlock { .. } => {
                    return Err(step_diag::eval_bound_legacy_remote_block(bstep));
                }
                _ => {}
            }
            let StepCtx {
                state,
                process,
                stdin,
                expose_stdin,
                out,
                err,
                out_pipe,
                stdin_pipe,
                tty,
                site,
            } = cx;
            execute_single_step_with_generation(SingleStepArgs {
                state,
                process,
                cmd: kind,
                generation,
                idx,
                stdin,
                expose_stdin,
                out,
                err,
                out_pipe,
                stdin_pipe,
                tty,
                site,
            })
        }
    }
}

/// Bound pipeline body: pre-registers needles from the raw slice,
/// drives each bound step through the shared driver, then rides the
/// shared reap tail. One `drive_step` call per iteration over one
/// header-built `StepView` and one `StepCtx`: migrated leaves
/// resolve their embedded payloads (the embed is the single
/// source: no retention lookup, no re-lower); `Legacy` reuses
/// single-step dispatch on its embedded kind, and a `Legacy` holding a migrated kind fails closed instead
/// of silently running the raw arm. Length divergence between the
/// bound sequence and the raw slice fails closed before the first
/// dispatch. New leaves add handler lines inside `dispatch_bound_kind`
/// only.
fn execute_bound_inner<P: ProcessManager>(
    args: BoundInnerArgs<'_, '_, P>,
) -> DiagnosticResult<Flow> {
    let BoundInnerArgs {
        state,
        process,
        bound,
        steps,
        generation,
        stdin,
        expose_stdin,
        out,
        err,
        out_pipe,
        stdin_pipe,
        wait_at_end,
    } = args;
    if bound.len() != steps.len() {
        return Err(step_diag::eval_closure_missing_scope_diverged());
    }
    // Pre-register assertion windows for this generation
    pre_register_assertions(state, steps, generation)?;

    for (idx, bstep) in bound.iter().enumerate() {
        // One view plus one driver call per iteration: the header
        // feeds the view, a single `StepCtx` feeds every leaf arm,
        // and the kind match holds only handler sequences. New
        // leaves add 3-5 lines inside `dispatch`, never another
        // `drive_step`, `wrap_err`, view, or context assembly.
        let view = StepView {
            site: bstep.site,
            guard: bstep.guard.as_ref(),
            scope_enter: bstep.scope_enter,
            scope_exit: bstep.scope_exit,
            idx,
            generation,
            sync_env_needles: bstep.sync_env_needles(),
            steps,
        };
        // Assert leaves need the step index and generation inside
        // `dispatch`, which takes only state and process: copy the two
        // `Copy` scalars out before `view` moves into the driver.
        let step_idx = view.idx;
        let step_generation = view.generation;
        let flow = drive_step(DriveStep {
            state,
            process,
            view,
            dispatch: |state: &mut ExecState<P>, process: &mut P| {
                let cx = StepCtx {
                    state,
                    process,
                    stdin: stdin.clone(),
                    expose_stdin,
                    out: out.clone(),
                    err: err.clone(),
                    out_pipe: out_pipe.clone(),
                    stdin_pipe: stdin_pipe.clone(),
                    tty: None,
                    site: bstep.site,
                };
                dispatch_bound_kind(
                    cx,
                    BoundDispatch {
                        kind: &bstep.kind,
                        raw: &steps[step_idx].kind,
                        bstep,
                        idx: step_idx,
                        generation: step_generation,
                    },
                )
            },
            wrap_err: |err| step_error(steps, &steps[idx], idx, err),
        })?;
        match flow {
            Flow::Done => {}
            Flow::Break { .. } | Flow::Continue { .. } | Flow::Return { .. } => {
                return Ok(flow);
            }
        }
    }

    reap_pipeline_end(state, wait_at_end)
}

fn restore_scopes<P: ProcessManager>(
    state: &mut ExecState<P>,
    count: usize,
) -> DiagnosticResult<()> {
    for _ in 0..count {
        state.pop_scope()?;
    }
    Ok(())
}

/// Single owner for the remote-body flow mapping: a completed body
/// yields `Ok`, while stray control-flow signals crossing the block
/// edge become step-numbered errors, mirroring the pipeline-top
/// mapping. Raw and bound scoped remote bodies share it, so the arms
/// live once no matter how many executors ride below.
fn map_remote_body_flow(flow: Flow) -> DiagnosticResult<()> {
    match flow {
        Flow::Done => Ok(()),
        Flow::Break { idx } => Err(step_diag::eval_flow_crosses_remote(idx + 1, KEYWORD_BREAK)),
        Flow::Continue { idx } => Err(step_diag::eval_flow_crosses_remote(
            idx + 1,
            KEYWORD_CONTINUE,
        )),
        Flow::Return { idx, .. } => {
            Err(step_diag::eval_flow_crosses_remote(idx + 1, KEYWORD_RETURN))
        }
    }
}

/// Execute a `REMOTE` body locally inside a fresh lexical scope: the
/// guest-mode path, where the shipped text keeps its `REMOTE` wrapper and
/// the session already fulfilled the transfer declarations. Scope,
/// pipes, and filesystem effects behave exactly like any local block;
/// control-flow signals crossing the block edge become step-numbered
/// errors, mirroring the pipeline-top mapping.
#[allow(clippy::too_many_arguments)]
pub(super) fn execute_scoped_remote_body<P: ProcessManager>(
    state: &mut ExecState<P>,
    process: &mut P,
    steps: &[Step],
    stdin: CommandStdin,
    expose_stdin: bool,
    out: Option<StreamHandle>,
    err: Option<StreamHandle>,
    out_pipe: Option<Arc<PipeInner>>,
    stdin_pipe: Option<Arc<PipeInner>>,
) -> DiagnosticResult<()> {
    let flow = execute_scoped_steps(
        state,
        process,
        steps,
        stdin,
        expose_stdin,
        out,
        err,
        out_pipe,
        stdin_pipe,
        true,
    )?;
    map_remote_body_flow(flow)
}

/// Bound mirror of [`execute_scoped_remote_body`]: the same scoped
/// machinery around the bound program over the carried raw slice
/// (length and needle bookkeeping ride the raw steps, dispatch rides
/// the bound ones), sharing the stray-flow mapping with raw.
/// Takes the existing [`BoundProgramArgs`] bundle, so no new
/// positional soup and no new lint override.
pub(super) fn execute_bound_scoped_remote_body<P: ProcessManager>(
    args: BoundProgramArgs<'_, '_, P>,
) -> DiagnosticResult<()> {
    let flow = execute_bound_scoped_steps(args)?;
    map_remote_body_flow(flow)
}

/// Opening coordinates of a raw step body: its first step's
/// position. Single owner for the arm-scope rule the binder walk
/// uses (first lowered element), so scoped bodies, loop bodies, and
/// the walk agree without sharing code. `None` for empty bodies,
/// which own no compile-time scope.
pub(super) fn first_step_coords(steps: &[Step]) -> Option<super::type_binder::DefSite> {
    steps.first().map(super::type_binder::DefSite::from_step)
}

/// Single owner for scoped-body framing: arm-open scope entry
/// around a body run plus the restoring pop. Raw and bound scoped
/// bodies share it, so the arm-open rule lives once no matter how
/// many executors ride below.
fn with_body_scope<P, F>(state: &mut ExecState<P>, steps: &[Step], run: F) -> DiagnosticResult<Flow>
where
    P: ProcessManager,
    F: FnOnce(&mut ExecState<P>) -> DiagnosticResult<Flow>,
{
    // Arm scope marking rides the body's first step (the binder's
    // arm-open rule); empty bodies take a bare frame.
    match first_step_coords(steps) {
        Some(site) => {
            let unit = super::import::active_unit_key(state);
            state.enter_scope(&unit, site);
        }
        None => state.push_scope(),
    }
    let res = run(state);
    // Restore the scope even when the body failed, but never let an
    // unwinding failure mask the body's own error.
    let pop_res = state.pop_scope();
    match (res, pop_res) {
        (Ok(flow), Ok(())) => Ok(flow),
        (Err(e), _) => Err(e),
        (Ok(_), Err(e)) => Err(e),
    }
}

/// Execute steps inside a fresh lexical scope (IF branches, TIMEOUT bodies).
/// Blocks scope everything (LET/ENV/WORKDIR/WORKSPACE); only pipes and
/// filesystem effects cross. Restores even when the body fails. Propagates
/// Flow signals (BREAK/CONTINUE/RETURN) to the caller after restoring.
#[allow(clippy::too_many_arguments)]
pub(super) fn execute_scoped_steps<P: ProcessManager>(
    state: &mut ExecState<P>,
    process: &mut P,
    steps: &[Step],
    stdin: CommandStdin,
    expose_stdin: bool,
    out: Option<StreamHandle>,
    err: Option<StreamHandle>,
    out_pipe: Option<Arc<PipeInner>>,
    stdin_pipe: Option<Arc<PipeInner>>,
    wait_at_end: bool,
) -> DiagnosticResult<Flow> {
    with_body_scope(state, steps, |state| {
        execute_steps(ExecuteSteps {
            state,
            process,
            steps,
            stdin,
            expose_stdin,
            out,
            err,
            out_pipe,
            stdin_pipe,
            wait_at_end,
        })
    })
}

/// Bound mirror of [`execute_scoped_steps`]: the same scope framing
/// around the bound program over the carried raw slice (length and
/// needle bookkeeping ride the raw steps, dispatch rides the bound
/// ones). Takes the existing [`BoundProgramArgs`] bundle, so no new
/// positional soup and no new lint override. `Flow` propagates
/// unexamined, exactly like the raw owner.
pub(super) fn execute_bound_scoped_steps<P: ProcessManager>(
    args: BoundProgramArgs<'_, '_, P>,
) -> DiagnosticResult<Flow> {
    let BoundProgramArgs {
        state,
        process,
        bound,
        steps,
        stdin,
        expose_stdin,
        out,
        err,
        out_pipe,
        stdin_pipe,
        wait_at_end,
    } = args;
    with_body_scope(state, steps, |state| {
        execute_bound_program(BoundProgramArgs {
            state,
            process,
            bound,
            steps,
            stdin,
            expose_stdin,
            out,
            err,
            out_pipe,
            stdin_pipe,
            wait_at_end,
        })
    })
}

/// Dispatch one compound step (loops, functions, scoped wrappers) through
/// the Flow path. Called with the caller's generation/idx so assertion
/// windows and error attribution match the leaf pipeline.
fn dispatch_flow_step<P: ProcessManager>(
    cmd: &StepKind,
    cx: &mut StepCtx<'_, P>,
    generation: usize,
    idx: usize,
    site: super::type_binder::DefSite,
) -> DiagnosticResult<Flow> {
    // Single import-dispatch owner (`handlers::run_import`, shared
    // with the pipeline table via `dispatch_import` and the pre-pass):
    // the `ImportFile` / `ImportFuncs` match lives once in parser-owned
    // `StepKind::as_import`, so the flow table never restates the
    // discriminant. Any import shape runs here; everything else falls
    // through to the compound match. The gated payload passes straight
    // to `run_import`, so `as_import()` evaluates once per import.
    if let Some(import) = cmd.as_import() {
        handlers::run_import(import, cx)?;
        return Ok(Flow::Done);
    }
    match cmd {
        StepKind::FuncDef {
            name,
            params,
            return_type,
            is_async,
            body,
            ..
        } => {
            handlers::define_func(
                cx,
                handlers::DefineFunc {
                    name,
                    params,
                    return_type,
                    is_async: *is_async,
                    body,
                    site,
                },
            )?;
            Ok(Flow::Done)
        }
        StepKind::Call { name, args } => {
            let _ = handlers::call_func_value(cx, name, args)?;
            Ok(Flow::Done)
        }
        StepKind::Return { expr, .. } => handlers::handle_return(cx, idx, expr),
        StepKind::While { cond, body } => handlers::while_loop(cx, cond, body),
        StepKind::Break => Ok(Flow::Break { idx }),
        StepKind::Continue => Ok(Flow::Continue { idx }),
        StepKind::For {
            key_var,
            key_type,
            var,
            var_type,
            in_expr,
            body,
        } => handlers::for_loop(
            cx,
            handlers::ForLoop {
                key_var: key_var.as_deref(),
                key_type: key_type.as_deref(),
                val_var: var,
                val_type: var_type,
                in_expr,
                body,
                site,
            },
        ),
        StepKind::If {
            cond,
            then_body,
            else_ifs,
            else_body,
        } => handlers::if_then(cx, cond, then_body, else_ifs, else_body),
        StepKind::Switch {
            discriminant,
            cases,
            default_body,
        } => handlers::switch_run(cx, discriminant, cases, default_body),
        StepKind::Timeout { duration, body } => {
            let duration = super::args::resolve_arg_as_duration(duration, cx)?;
            handlers::timeout(cx, &duration, body)
        }
        StepKind::Fail {
            code,
            message,
            body,
        } => handlers::fail(cx, code, message, body),
        StepKind::Isolated { body } => handlers::isolated(cx, body),
        StepKind::WithIo { bindings, cmd } => handlers::with_io(cx, generation, idx, bindings, cmd),
        StepKind::Bind {
            var,
            decl_type,
            is_const,
            rhs: oxdock_parser::BindRhs::Capture(cmd),
        } => handlers::assign_capture(
            cx,
            handlers::AssignCapture {
                generation,
                idx,
                var,
                decl_type,
                cmd,
                is_const: *is_const,
                site,
            },
        ),
        _ => {
            unreachable!("dispatch_flow_step handles only compound steps")
        }
    }
}

#[cfg(test)]
mod thread_handle_tests {
    use super::super::exit::exit_code_of_diag;
    use super::*;

    fn bare_handle(
        join: Option<std::thread::JoinHandle<DiagnosticResult<()>>>,
    ) -> ThreadJoinHandle {
        ThreadJoinHandle {
            join,
            cancel_token: Arc::new(AtomicBool::new(false)),
            cancel_hub: Arc::new(oxdock_process::CancelHub::new()),
            active_process: Arc::new(Mutex::new(None)),
            worker: Arc::new(Mutex::new(None)),
            thread_error: None,
            thread_context: Vec::new(),
            thread_exit_code: None,
        }
    }

    #[test]
    fn panic_payload_reports_thread_panicked_key() {
        let join = std::thread::spawn(|| -> DiagnosticResult<()> {
            panic!("boom-payload");
        });
        let mut handle = bare_handle(Some(join));
        let diag = handle.wait().expect_err("panic must surface");
        assert_eq!(diag.key(), step_diag::KEY_EVAL_ASYNC_THREAD_PANICKED);
        assert!(diag.message().contains("boom-payload"));
    }

    #[test]
    fn wrapped_diagnostic_keeps_key_and_outer_context() {
        let leaf = step_diag::eval_async_cancelled();
        let join = std::thread::spawn(|| -> DiagnosticResult<()> {
            Err(leaf.with_contexts(vec!["step 1".to_string(), "step 2".to_string()]))
        });
        let mut handle = bare_handle(Some(join));
        let diag = handle.wait().expect_err("wrapped failure must surface");
        assert_eq!(diag.key(), step_diag::KEY_EVAL_ASYNC_CANCELLED);
        assert_eq!(
            diag.contexts(),
            &["step 1".to_string(), "step 2".to_string()],
            "each outer frame replays natively in order: {diag:#}"
        );
        assert_eq!(diag.to_string(), "step 1: step 2: ASYNC task cancelled");
    }

    #[test]
    fn sourceless_diagnostic_keeps_key_and_exit_code() {
        let mut handle = bare_handle(None);
        handle.thread_error = Some(step_diag::eval_async_cancelled());
        handle.thread_exit_code = Some(7);
        let diag = handle.reemit_error();
        assert_eq!(exit_code_of_diag(&diag), Some(7));
        assert_eq!(diag.key(), step_diag::KEY_EVAL_ASYNC_CANCELLED);
    }

    #[test]
    fn sourced_diagnostic_keeps_key_source_and_exit_code() {
        let sourced = step_diag::eval_async_cancelled().with_source(Arc::new(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "gone",
        )));
        assert!(
            std::error::Error::source(&sourced).is_some(),
            "fixture must carry a source to cover the chained branch"
        );
        let mut handle = bare_handle(None);
        handle.thread_error = Some(sourced);
        handle.thread_exit_code = Some(7);
        let diag = handle.reemit_error();
        let err = anyhow::Error::new(diag.clone());
        assert_eq!(exit_code_of_diag(&diag), Some(7));
        assert_eq!(diag.key(), step_diag::KEY_EVAL_ASYNC_CANCELLED);
        let io = err
            .chain()
            .find_map(|cause| cause.downcast_ref::<std::io::Error>())
            .expect("original source survives behind the exit code");
        assert_eq!(io.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(
            format!("{err:#}"),
            "ASYNC task cancelled: EXIT requested with code 7: gone"
        );
    }

    #[test]
    fn bare_exit_request_relays_as_keyed_diagnostic() {
        // Workers return `DiagnosticResult`, so a guest/host EXIT
        // arrives already keyed (dispatch lifts every `ExitRequest`
        // onto the carrier); the join reads the code natively.
        let join = std::thread::spawn(|| -> DiagnosticResult<()> {
            Err(step_diag::eval_exit_requested(7).with_contexts(vec!["step 2".to_string()]))
        });
        let mut handle = bare_handle(Some(join));
        let diag = handle.wait().expect_err("exit request must surface");
        assert_eq!(exit_code_of_diag(&diag), Some(7));
        assert_eq!(diag.key(), step_diag::KEY_EVAL_EXIT_REQUESTED);
        assert_eq!(
            diag.fields().get(step_diag::FIELD_CODE),
            Some(&"7".to_string())
        );
        assert_eq!(format!("{diag:#}"), "step 2: EXIT requested with code 7");
    }

    #[test]
    fn bare_exit_code_without_diagnostic_reemits_exit_requested() {
        // Directly-constructed handles (never worker threads, which
        // always return a keyed carrier) keep the bare-exit relay.
        let mut handle = bare_handle(None);
        handle.thread_exit_code = Some(7);
        let diag = handle.reemit_error();
        assert_eq!(exit_code_of_diag(&diag), Some(7));
        assert_eq!(diag.key(), step_diag::KEY_EVAL_EXIT_REQUESTED);
        assert_eq!(
            diag.fields().get(step_diag::FIELD_CODE),
            Some(&"7".to_string())
        );
    }
}

#[cfg(test)]
mod step_error_tests {
    use super::*;
    use oxdock_parser::StepKind;

    fn step_at(line: usize, col: usize) -> Step {
        Step {
            guard: None,
            kind: StepKind::Break,
            scope_enter: 0,
            scope_exit: 0,
            line,
            col,
        }
    }

    #[test]
    fn coordinates_attach_span_and_keep_text_prefix() {
        let leaf = step_diag::eval_async_cancelled();
        assert!(leaf.span().is_none());
        let err = step_error(&[step_at(5, 3)], &step_at(5, 3), 0, leaf);
        let span = err.span().expect("coordinates attach natively");
        assert_eq!(span.line, 5);
        assert_eq!(span.col_start, Some(3));
        assert!(
            format!("{err:#}").starts_with("step 1, line 5, col 3: "),
            "text prefix stays byte-identical: {err:#}"
        );
    }

    #[test]
    fn innermost_span_wins_on_nested_dispatch() {
        let leaf = step_diag::eval_async_cancelled();
        let inner = step_error(&[step_at(5, 3)], &step_at(5, 3), 1, leaf);
        let outer = step_error(&[step_at(9, 1)], &step_at(9, 1), 0, inner);
        let span = outer.span().expect("span survives");
        assert_eq!((span.line, span.col_start), (5, Some(3)));
        assert!(
            format!("{outer:#}").starts_with("step 1, line 9, col 1: step 2, line 5, col 3: "),
            "both text frames chain like a call path: {outer:#}"
        );
    }

    #[test]
    fn unknown_position_keeps_bare_prefix_without_span() {
        let leaf = step_diag::eval_async_cancelled();
        let err = step_error(&[step_at(0, 0)], &step_at(0, 0), 0, leaf);
        assert!(err.span().is_none());
        assert_eq!(format!("{err:#}"), "step 1: ASYNC task cancelled");
    }

    #[test]
    fn prespanned_outermost_diagnostic_keeps_its_span() {
        // Innermost wins: a prespanned head keeps its span, the outer
        // step only prepends its text frame.
        let leaf = step_diag::eval_async_cancelled().with_span(Span::line_col(2, 4));
        let err = step_error(&[step_at(9, 1)], &step_at(9, 1), 0, leaf);
        let span = err.span().expect("span survives");
        assert_eq!((span.line, span.col_start), (2, Some(4)));
    }

    #[test]
    fn synthetic_inner_yields_to_parsed_outer_coordinates() {
        // The inner step carries no coordinates, so its wrap leaves the
        // diagnostic span-less; the outer parsed step still attaches
        // natively.
        let leaf = step_diag::eval_async_cancelled();
        let inner = step_error(&[step_at(0, 0)], &step_at(0, 0), 1, leaf);
        let outer = step_error(&[step_at(9, 1)], &step_at(9, 1), 0, inner);
        let span = outer.span().expect("outer coordinates attach");
        assert_eq!((span.line, span.col_start), (9, Some(1)));
        assert!(
            format!("{outer:#}").starts_with("step 1, line 9, col 1: step 2: "),
            "inner text frame replays under the outer prefix: {outer:#}"
        );
    }

    #[test]
    fn line_without_column_attaches_line_only_span() {
        let leaf = step_diag::eval_async_cancelled();
        let err = step_error(&[step_at(7, 0)], &step_at(7, 0), 0, leaf);
        let span = err.span().expect("line-only span attaches");
        assert_eq!(span.line, 7);
        assert_eq!(span.col_start, None);
        assert!(
            format!("{err:#}").starts_with("step 1, line 7: "),
            "prefix names the line with no column: {err:#}"
        );
    }
}

#[cfg(test)]
mod routing_tests {
    use super::step_routes_to_flow;
    use oxdock_parser::StepKind;

    /// Both import shapes route to Flow through the single
    /// `compound_step_pat!()` owner. Dropping the macro's import pair
    /// fails compilation (`E0004`) at
    /// `execute_single_step_with_generation`.
    #[test]
    fn both_import_shapes_route_to_flow() {
        let full = StepKind::ImportFile {
            path: "mod.ox".to_string(),
            alias: "m".to_string(),
        };
        assert!(step_routes_to_flow(&full), "full import routes to Flow");
        let harvest = StepKind::ImportFuncs {
            path: "mod.ox".to_string(),
            alias: None,
            func_names: vec!["f".to_string()],
            type_names: vec![],
        };
        assert!(
            step_routes_to_flow(&harvest),
            "harvest import routes to Flow"
        );
    }

    #[test]
    fn leaf_and_compound_sanity() {
        use oxdock_parser::BindRhs;
        use oxdock_parser::Expr;
        let ctrl = StepKind::Break;
        // Break is compound (loop control), so it routes to Flow.
        assert!(step_routes_to_flow(&ctrl));
        let leaf = StepKind::TypeAlias {
            name: "T".to_string(),
            target: "TEXT".to_string(),
        };
        assert!(!step_routes_to_flow(&leaf), "leaf TYPE stays leaf");
        // `Bind` splits on payload: `Capture` runs the Flow path,
        // every other rhs runs leaf.
        let capture = StepKind::Bind {
            var: "x".to_string(),
            decl_type: "TEXT".to_string(),
            is_const: false,
            rhs: BindRhs::Capture(Box::new(StepKind::Break)),
        };
        assert!(step_routes_to_flow(&capture), "bind capture routes to Flow");
        let expr = StepKind::Bind {
            var: "x".to_string(),
            decl_type: "TEXT".to_string(),
            is_const: false,
            rhs: BindRhs::Expr(Expr::FreshPipe),
        };
        assert!(!step_routes_to_flow(&expr), "bind expr stays leaf");
    }
}
