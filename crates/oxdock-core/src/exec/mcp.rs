//! Persistent MCP host session: linear init once, then per-call dispatch.
//!
//! The reactor owns one `ExecState` for the process lifetime. `init`
//! executes the script's top-level steps (globals, `LET`, `WORKSPACE`,
//! `ENV`, function definitions) so exported tools see a fully built
//! ambient scope, then validates `EXPORT` and hands the live state to
//! the caller. Each `call` dispatches one exported `FUNC` by qualified
//! name, drains the capture sinks into the result, and truncates them
//! to zero before the next request (no unbounded growth).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use oxdock_diagnostics::DiagnosticResult;
use oxdock_parser::{ParsedScript, StepKind};
use oxdock_process::{CommandStdin, ProcessManager, SharedOutput};

use super::Value;
use super::diagnostics as mcp_diag;
use super::handlers::call_func_value;
use super::io::{ExecIo, StreamHandle, StreamHook, teed_stderr, teed_stdout};
use super::native::{FuncMeta, HostModule};
use super::state::ExecState;
use super::steps::Flow;
use oxdock_fs::WorkspaceFs;

/// Captured output cap per call. Matches the assertion-capture scale:
/// larger outputs truncate with a marker instead of breaking framing.
const MCP_TAIL_CAP: usize = 64 * 1024;

/// One tool invocation result: the return value plus drained captures.
#[derive(Debug, Clone)]
pub struct McpCallOutput {
    pub value: Value,
    pub stdout: String,
    pub stderr: String,
}

/// Persistent host session for `--mcp`. Owns the initialized `ExecState`,
/// the process manager, the export list, and the capture sinks.
pub struct McpSession<P: ProcessManager> {
    state: ExecState<P>,
    process: P,
    exports: oxdock_parser::Exports,
    stdout_buf: Arc<Mutex<TailRing>>,
    stderr_buf: Arc<Mutex<TailRing>>,
    /// Live-stream tap installed by the host per call. `None` outside a
    /// streaming call; the per-call tees clone it so only default-routed
    /// bytes stream, never redirected ones.
    stream_hook: Option<StreamHook>,
}

impl<P: ProcessManager> McpSession<P> {
    /// Build the session: create state with capture sinks, register
    /// modules, install script docs, run static validation, execute the
    /// linear steps once, then validate `EXPORT`. Never discards steps.
    /// `entry_file` anchors top-level relative `IMPORT` paths to the
    /// script's directory, exactly like script mode; `None` resolves
    /// against the workspace root.
    #[allow(clippy::too_many_arguments)]
    pub fn init(
        fs: Box<dyn WorkspaceFs>,
        process: P,
        modules: Vec<HostModule<P>>,
        parsed: &ParsedScript,
        entry_file: Option<oxdock_fs::GuardedPath>,
    ) -> DiagnosticResult<Self> {
        let stdout_buf: Arc<Mutex<TailRing>> = Arc::new(Mutex::new(TailRing {
            buf: Vec::new(),
            total: 0,
        }));
        let stderr_buf: Arc<Mutex<TailRing>> = Arc::new(Mutex::new(TailRing {
            buf: Vec::new(),
            total: 0,
        }));
        let stdout_sink: SharedOutput = stdout_buf.clone();
        let stderr_sink: SharedOutput = stderr_buf.clone();
        let mut io = ExecIo::new();
        io.set_stdout(Some(stdout_sink));
        io.set_stderr(Some(stderr_sink));

        let mut state = super::new_state(fs, io)?;
        state.entry_file = entry_file;
        for module in &modules {
            module.check_pre_run(&parsed.steps)?;
        }
        for module in modules {
            state.register_module(module);
        }
        state.functions.set_script_docs(&parsed.func_docs);

        let closure_type_exports = super::validate_closure_for_run(&mut state, &parsed.steps)?;
        // Entry `EXPORT TYPE` names must be locally defined or re-exported
        // from the closure. Qualified `ALIAS::TYPE` never reaches here:
        // `validate_exports` rejects it at parse. MCP skips types for
        // tools, but typos still fail here.
        {
            let mut local = std::collections::HashSet::new();
            for step in &parsed.steps {
                if let StepKind::TypeAlias { name, .. } = &step.kind {
                    local.insert(name.clone());
                }
            }
            let mut exported_available = std::collections::HashSet::new();
            for name in &closure_type_exports {
                exported_available.insert(name.clone());
            }
            for name in &parsed.exports.types {
                if !local.contains(name) && !exported_available.contains(name) {
                    return Err(mcp_diag::mcp_export_type_unknown(name));
                }
            }
        }

        let mut process = process;
        Self::run_entry_top_level(&mut state, &mut process, parsed)?;

        state.functions.exported_metas(
            &parsed.exports.funcs,
            &super::import::active_unit_alias_targets(&state),
        )?;
        drain_buf(&stdout_buf);
        drain_buf(&stderr_buf);

        Ok(Self {
            state,
            process,
            exports: parsed.exports.clone(),
            stdout_buf,
            stderr_buf,
            stream_hook: None,
        })
    }

    /// Run the entry top-level once for an MCP session: the compiled
    /// entry-unit steps drive execution through the shared bound driver
    /// (length and needle bookkeeping ride the raw slice), then stray
    /// flow signals map to MCP boundary errors. A compiled unit with no
    /// retained steps fails closed (the run bypassed step binding);
    /// length divergence fails the same way. No silent fallback to the
    /// raw loop on this path. The `Arc` clone keeps the bound slice
    /// alive while the state borrows mutably below. Single owner for
    /// the MCP linear run, so `init` and pin harnesses share one path.
    pub(super) fn run_entry_top_level(
        state: &mut ExecState<P>,
        process: &mut P,
        parsed: &ParsedScript,
    ) -> DiagnosticResult<()> {
        let assert_windows = Arc::clone(&state.assert_windows);
        let assert_windows_stderr = Arc::clone(&state.assert_windows_stderr);
        let exact_stdout = Arc::clone(&state.exact_stdout);
        let stdout = Some(StreamHandle::Stream(teed_stdout(
            state.io.stdout(),
            assert_windows,
            exact_stdout,
            None,
        )));
        let stderr = state
            .io
            .stderr()
            .map(|sink| StreamHandle::Stream(teed_stderr(Some(sink), assert_windows_stderr, None)));
        let stdin = state.io.stdin().into();
        let retained = Arc::clone(&state.closure);
        let bound = retained
            .steps
            .get(super::import::ENTRY_UNIT)
            .ok_or_else(|| super::diagnostics::eval_closure_missing(super::import::ENTRY_UNIT))?;
        if super::type_binder::bound_leaf_count(bound) != parsed.steps.len() {
            return Err(super::diagnostics::eval_closure_missing_scope_diverged());
        }
        let flow = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
            state,
            process,
            bound,
            steps: &parsed.steps,
            stdin,
            expose_stdin: false,
            out: stdout,
            err: stderr,
            out_pipe: None,
            stdin_pipe: None,
            wait_at_end: true,
        })?;
        match flow {
            Flow::Done => Ok(()),
            Flow::Break { idx } => Err(mcp_diag::mcp_break_outside_loop(idx + 1)),
            Flow::Continue { idx } => Err(mcp_diag::mcp_continue_outside_loop(idx + 1)),
            Flow::Return { idx, .. } => Err(mcp_diag::mcp_return_outside_function(idx + 1)),
        }
    }

    /// Func export list in source order.
    pub fn func_exports(&self) -> &[String] {
        &self.exports.funcs
    }

    /// Install (or clear with `None`) the live-stream tap for the next
    /// `call`. The host sets this per call around dispatch and clears
    /// it after; only default-routed bytes stream while installed.
    pub fn set_stream_hook(&mut self, hook: Option<StreamHook>) {
        self.stream_hook = hook;
    }

    /// Tool metadata for the export list, in source order. Fails fast
    /// naming the first missing export.
    pub fn tool_metas(&self) -> DiagnosticResult<Vec<FuncMeta>> {
        self.state.functions.exported_metas(
            &self.exports.funcs,
            &super::import::active_unit_alias_targets(&self.state),
        )
    }

    /// Script `#` docs for a qualified name, if collected at parse.
    pub fn tool_doc(&self, qualified: &str) -> Option<(String, String)> {
        self.state.functions.script_doc_for(qualified)
    }

    /// Dispatch one exported tool by bare base name with ordered args.
    /// Arity and type coercion ride the normal call path. Tail rings
    /// drain into the result and reset to zero before returning, on
    /// success and on failure alike, so a failed call never pollutes
    /// the next one. On failure the drained tails ride the error.
    /// Qualified exports (`STD::INT`) answer under their base name;
    /// tool-name duplicates fail at table build, so the match is unique.
    pub fn call(&mut self, base: &str, args: Vec<Value>) -> DiagnosticResult<McpCallOutput> {
        let qualified = if self.exports.funcs.iter().any(|e| e == base) {
            oxdock_parser::qualify(oxdock_parser::SCRIPT_MODULE_NAME, base)
        } else {
            match self
                .exports
                .funcs
                .iter()
                .find(|e| oxdock_parser::base_name(e) == base)
            {
                Some(export) => export.clone(),
                None => {
                    return Err(mcp_diag::mcp_unknown_tool(base));
                }
            }
        };
        let exprs: Vec<super::type_binder::BoundExpr> = args
            .into_iter()
            .map(super::type_binder::BoundExpr::Literal)
            .collect();
        let assert_windows = Arc::clone(&self.state.assert_windows);
        let assert_windows_stderr = Arc::clone(&self.state.assert_windows_stderr);
        let exact_stdout = Arc::clone(&self.state.exact_stdout);
        let hook = self.stream_hook.clone();
        let out = Some(StreamHandle::Stream(teed_stdout(
            self.state.io.stdout(),
            assert_windows,
            exact_stdout,
            hook.clone(),
        )));
        let err =
            self.state.io.stderr().map(|sink| {
                StreamHandle::Stream(teed_stderr(Some(sink), assert_windows_stderr, hook))
            });
        let value = {
            let state_ptr: *mut ExecState<P> = &mut self.state;
            let process_ptr: *mut P = &mut self.process;
            let mut ctx = super::steps::StepCtx::for_mcp(
                unsafe { &mut *state_ptr },
                unsafe { &mut *process_ptr },
                CommandStdin::Null,
                out,
                err,
            );
            match call_func_value(&mut ctx, &qualified, &exprs) {
                Ok(value) => value,
                Err(err) => {
                    // Drain on failure too: the next call must not see
                    // this call's bytes, and the tails are the diagnosis.
                    let stdout = capped_drain(&self.stdout_buf);
                    let stderr = capped_drain(&self.stderr_buf);
                    return Err(mcp_diag::mcp_call_failed(&err, &stdout, &stderr));
                }
            }
        };
        let stdout = capped_drain(&self.stdout_buf);
        let stderr = capped_drain(&self.stderr_buf);
        Ok(McpCallOutput {
            value,
            stdout,
            stderr,
        })
    }
}

/// Fixed-size tail ring for MCP stdout/stderr. Never grows: the buffer
/// holds at most `MCP_TAIL_CAP` bytes no matter how much a tool writes,
/// and the live stream (not this ring) is how clients see the full
/// output. The final result carries only the tail, so non-streaming
/// clients still see how a call ended. `total` records every byte ever
/// written so the drain can report when the head was dropped.
/// Reports full consumption: capture is lossy by design, and
/// backpressure into script execution would risk deadlocking pumps.
struct TailRing {
    buf: Vec<u8>,
    total: u64,
}

impl std::io::Write for TailRing {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.total += bytes.len() as u64;
        self.buf.extend_from_slice(bytes);
        let excess = self.buf.len().saturating_sub(MCP_TAIL_CAP);
        if excess > 0 {
            self.buf.drain(..excess);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Lock and truncate a tail ring, resetting its total.
fn drain_buf(buf: &Arc<Mutex<TailRing>>) {
    if let Ok(mut guard) = buf.lock() {
        guard.buf.clear();
        guard.total = 0;
    }
}

/// Drain a tail ring into a lossy string. Truncates to zero. When the
/// tool wrote more than the ring holds, only the tail is returned with
/// a note naming the dropped head: the live stream (not this string)
/// is the complete record.
fn capped_drain(buf: &Arc<Mutex<TailRing>>) -> String {
    let mut text = String::new();
    if let Ok(mut guard) = buf.lock() {
        let ring = std::mem::replace(
            &mut *guard,
            TailRing {
                buf: Vec::new(),
                total: 0,
            },
        );
        if ring.total > ring.buf.len() as u64 {
            text = format!(
                "\n[truncated: showing last {} of {} bytes; full output went to the live stream]",
                ring.buf.len(),
                ring.total
            );
            text = String::from_utf8_lossy(&ring.buf).into_owned() + &text;
        } else {
            text = String::from_utf8_lossy(&ring.buf).into_owned();
        }
    }
    text
}

/// Script docs keyed by bare base name, for tests.
#[allow(dead_code)]
pub fn docs_for_test(
    docs: &HashMap<String, (String, String)>,
    base: &str,
) -> Option<(String, String)> {
    docs.get(base).cloned()
}
