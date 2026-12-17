//! Persistent MCP host session: thin stateful wrapper over the core
//! engine. All lifecycle (state build, closure validation, top-level
//! setup, export resolution, stream handles, invocation) lives in
//! `super` (`exec/mod.rs`); this file owns only the capture rings,
//! the live-stream hook, and the MCP response shape.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use oxdock_diagnostics::DiagnosticResult;
use oxdock_parser::ParsedScript;
use oxdock_process::{ProcessManager, SharedOutput};

use super::Value;
use super::diagnostics as mcp_diag;
use super::io::{ExecIo, StreamHook};
use super::native::{FuncMeta, HostModule};
use super::state::ExecState;
use oxdock_fs::WorkspaceFs;

/// One tool invocation result: the return value plus drained captures.
#[derive(Debug, Clone)]
pub struct McpCallOutput {
    pub value: Value,
    pub stdout: String,
    pub stderr: String,
}

/// Persistent host for `--mcp`. Owns the initialized `ExecState`,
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
    /// Build the session: capture sinks into `ExecIo`, then delegate the
    /// full lifecycle to the core engine (`build_call_state`). Drains the
    /// setup bytes so the first tool call starts clean.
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
        let pre = super::PreRun {
            io,
            modules,
            entry_file,
        };
        let (state, process) = super::build_call_state(fs, process, pre, parsed)?;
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
    pub fn call(&mut self, base: &str, args: Vec<Value>) -> DiagnosticResult<McpCallOutput> {
        let hook = self.stream_hook.clone();
        let exports = self.exports.clone();
        match super::call_exported_func(
            &mut self.state,
            &mut self.process,
            &exports,
            base,
            args,
            hook,
        ) {
            Ok(value) => {
                let stdout = capped_drain(&self.stdout_buf);
                let stderr = capped_drain(&self.stderr_buf);
                Ok(McpCallOutput {
                    value,
                    stdout,
                    stderr,
                })
            }
            Err(err) => {
                let stdout = capped_drain(&self.stdout_buf);
                let stderr = capped_drain(&self.stderr_buf);
                Err(mcp_diag::mcp_call_failed(&err, &stdout, &stderr))
            }
        }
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

/// Captured output cap per call. Matches the assertion-capture scale:
/// larger outputs truncate with a marker instead of breaking framing.
const MCP_TAIL_CAP: usize = 64 * 1024;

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

#[cfg(test)]
mod tests {
    use super::*;

    fn exports_with(funcs: &[&str]) -> oxdock_parser::Exports {
        oxdock_parser::Exports {
            funcs: funcs.iter().map(|s| s.to_string()).collect(),
            types: Vec::new(),
            consts: Vec::new(),
        }
    }

    #[test]
    fn resolve_exact_export_qualifies_under_entry() {
        let exports = exports_with(&["DO_RESOLVE"]);
        let got = super::super::resolve_exported_func(&exports, "DO_RESOLVE")
            .expect("exact export resolves");
        assert_eq!(
            got,
            oxdock_parser::qualify(oxdock_parser::SCRIPT_MODULE_NAME, "DO_RESOLVE")
        );
    }

    #[test]
    fn resolve_qualified_reexport_answers_under_base() {
        let exports = exports_with(&["HELPERS::DO_BUILD"]);
        let got = super::super::resolve_exported_func(&exports, "DO_BUILD")
            .expect("base-name match resolves");
        assert_eq!(got, "HELPERS::DO_BUILD");
    }

    #[test]
    fn resolve_rejects_unexported_top_level_func() {
        let exports = exports_with(&["DO_RESOLVE"]);
        assert!(
            super::super::resolve_exported_func(&exports, "DO_PUBLISH").is_none(),
            "unexported top-level FUNC must not resolve"
        );
    }

    #[test]
    fn resolve_rejects_child_export_without_reexport() {
        let exports = exports_with(&["DO_RESOLVE"]);
        assert!(
            super::super::resolve_exported_func(&exports, "SHARED").is_none(),
            "child-module FUNC without entry re-export must not resolve"
        );
    }

    #[test]
    fn resolve_rejects_unknown_name() {
        let exports = exports_with(&["DO_RESOLVE"]);
        assert!(
            super::super::resolve_exported_func(&exports, "NOPE").is_none(),
            "unknown name must not resolve"
        );
    }

    #[test]
    fn call_once_rejects_non_exported_func() {
        let script = "IMPORT [STD]\nFUNC HIDDEN(): VOID {\n  ECHO \"hidden\"\n}\nFUNC SHOWN(): VOID {\n  ECHO \"shown\"\n}\nEXPORT [FUNC SHOWN]\n";
        let parsed = crate::parse_script_with_modules_and_exports(
            script,
            super::super::native::std_module_table(),
        )
        .expect("parse ok");
        assert!(
            !parsed.exports.funcs.iter().any(|e| e == "HIDDEN"),
            "fixture must leave HIDDEN unexported"
        );
        let fs = oxdock_fs::MockFs::new();
        let io = ExecIo::new();
        let err = super::super::call_once(super::super::CallOnceInput {
            fs: Box::new(fs),
            process: oxdock_process::MockProcessManager::default(),
            pre: super::super::PreRun {
                io,
                modules: Vec::new(),
                entry_file: None,
            },
            parsed: &parsed,
            func: "HIDDEN",
            args: Vec::new(),
        })
        .expect_err("non-exported FUNC must fail");
        assert_eq!(
            err.key(),
            "dsl.call.unknown_export",
            "unified gate key: {err:?}"
        );
    }

    #[test]
    fn call_once_binds_host_string_args_verbatim() {
        // Host strings are data, never DSL source: backslash escapes
        // (`\r`, `\t`) and `{{ }}` placeholders inside caller data
        // (such as Windows paths) must survive entry binding
        // byte-identical instead of unescaping or interpolating.
        // HOME is inherited and populated so the assertion is not
        // vacuous: any regression to template expansion would render
        // `/secret-home` and fail the match.
        let script = "IMPORT [STD]\nINHERIT_ENV [HOME]\nFUNC ECHO_ARG($path: STRING): STRING {\n  RETURN $path\n}\nEXPORT [FUNC ECHO_ARG]\n";
        let parsed = crate::parse_script_with_modules_and_exports(
            script,
            super::super::native::std_module_table(),
        )
        .expect("parse ok");
        let host = "C:\\Temp\\oxdock-X\\target\\runner {{ env:HOME }} \\n literal";
        let fs = oxdock_fs::MockFs::new();
        let mut io = ExecIo::new();
        io.insert_inherit_env("HOME", "/secret-home");
        let (value, _) = super::super::call_once(super::super::CallOnceInput {
            fs: Box::new(fs),
            process: oxdock_process::MockProcessManager::default(),
            pre: super::super::PreRun {
                io,
                modules: Vec::new(),
                entry_file: None,
            },
            parsed: &parsed,
            func: "ECHO_ARG",
            args: vec![super::Value::string(host.to_string())],
        })
        .expect("call ok");
        assert_eq!(
            value.as_str(),
            Some(host),
            "host arg must round-trip verbatim"
        );
    }

    #[test]
    fn call_once_binds_compound_json_args_verbatim() {
        // The compound branch of `call_exported_func` JSON-decodes
        // string args for MAP/LIST params (the path `DO_BUILD` takes
        // for `matrix.leg`): decoded fields must bind verbatim, never
        // expanding `{{ }}` or unescaping backslashes. HOME is
        // inherited and populated so expansion would be visible.
        let script = "IMPORT [STD]\nINHERIT_ENV [HOME]\nFUNC ECHO_MAP($m: MAP<ANY>): ANY {\n  RETURN $m.tpl\n}\nFUNC ECHO_PATH($m: MAP<ANY>): ANY {\n  RETURN $m.path\n}\nEXPORT [FUNC ECHO_MAP, FUNC ECHO_PATH]\n";
        let parsed = crate::parse_script_with_modules_and_exports(
            script,
            super::super::native::std_module_table(),
        )
        .expect("parse ok");
        let host_json =
            "{\"path\":\"C:\\\\Temp\\\\oxdock-X\\\\target\",\"tpl\":\"{{ env:HOME }}\"}";
        for (func, want) in [
            ("ECHO_MAP", "{{ env:HOME }}"),
            ("ECHO_PATH", "C:\\Temp\\oxdock-X\\target"),
        ] {
            let fs = oxdock_fs::MockFs::new();
            let mut io = ExecIo::new();
            io.insert_inherit_env("HOME", "/secret-home");
            let (value, _) = super::super::call_once(super::super::CallOnceInput {
                fs: Box::new(fs),
                process: oxdock_process::MockProcessManager::default(),
                pre: super::super::PreRun {
                    io,
                    modules: Vec::new(),
                    entry_file: None,
                },
                parsed: &parsed,
                func,
                args: vec![super::Value::string(host_json.to_string())],
            })
            .expect("call ok");
            assert_eq!(
                value.as_str(),
                Some(want),
                "decoded {func} field must bind verbatim"
            );
        }
    }

    #[test]
    fn mcp_and_call_share_the_gate() {
        let exports = exports_with(&["SHOWN"]);
        assert!(super::super::resolve_exported_func(&exports, "HIDDEN").is_none());
        let script = "IMPORT [STD]\nFUNC HIDDEN(): VOID {\n  ECHO \"hidden\"\n}\nFUNC SHOWN(): VOID {\n  ECHO \"shown\"\n}\nEXPORT [FUNC SHOWN]\n";
        let parsed = crate::parse_script_with_modules_and_exports(
            script,
            super::super::native::std_module_table(),
        )
        .expect("parse ok");
        let fs = oxdock_fs::MockFs::new();
        let io = ExecIo::new();
        let mut state = super::super::new_state(Box::new(fs), io).expect("state builds");
        state.functions.set_script_docs(&parsed.func_docs);
        super::super::validate_closure_for_run(&mut state, &parsed.steps)
            .expect("closure compiles");
        let mut proc = oxdock_process::MockProcessManager::default();
        super::super::run_top_level_setup(&mut state, &mut proc).expect("top-level runs");
        state
            .functions
            .exported_metas(
                &parsed.exports.funcs,
                &super::super::import::active_unit_alias_targets(&state),
            )
            .expect("exports validate");
        assert!(
            super::super::resolve_exported_func(&parsed.exports, "HIDDEN").is_none(),
            "MCP path sees the same closed gate"
        );
    }
}
