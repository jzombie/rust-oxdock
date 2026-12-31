mod args;
mod captured;
mod cargo_workspace;
// `capture`, `exit`, `fs_ops`, plus `function_names` live in
// `oxdock-exec`. The re-exports keep every `super::` path resolving
// while the code has one owner. The `CHUNK_SIZE` buffer policy also
// lives in the executor (`oxdock_exec::io`); core `io` re-exports
// it while the stream handles stay here.
pub(crate) use oxdock_exec::capture;
pub(crate) mod closure;
#[cfg(any(test, feature = "test-harness"))]
pub mod conformance;
pub mod diagnostics;
mod engine;
pub(crate) use oxdock_exec::exit;
pub(crate) use oxdock_exec::fs_ops;
pub(crate) use oxdock_exec::function_names;
mod handlers;
mod import;
mod io;
pub mod mcp;
mod native;
pub mod remote;
pub mod sealed_schemas;
mod state;
mod static_check;
mod steps;
#[cfg(test)]
mod tests;
pub(crate) mod type_binder;
mod typing;

pub use self::remote::{
    RemoteRequest, RemoteResponse, RemoteRunner, TransferStage, apply_push_dir, apply_push_file,
    apply_push_hardlink, apply_push_symlink,
};

pub use self::args::{
    json_to_value, json_to_value_typed, strip_json_comments, value_to_json, value_to_json_string,
    value_to_json_typed,
};
pub use self::captured::{ExecOutput, SpawnedExec, run_steps_captured, spawn_steps_captured};
pub use self::closure::{
    ClosureGraph, DryRunInput, DryRunStep, HostModId, ImportDirective, ImportSiteId, LoweredStep,
    UnitId, dry_run_listing,
};
#[cfg(any(test, feature = "test-harness"))]
pub use self::conformance::assert_module_returns_conformance;
pub use self::engine::{Engine, EngineOutput};
pub use self::exit::{ExitRequest, exit_code_of_diag};
pub use self::io::ExecIo;
pub use self::io::PipeStream;
pub use self::io::PushManifestSink;
pub use self::io::{StreamChunk, StreamHook, TeeStream};
pub use self::mcp::{McpCallOutput, McpSession};
pub use self::native::{
    FuncKind, FuncMeta, FuncParam, HostModule, HostRegistration, LiteralTypeEntry, NativeFn,
    OxDockFn, ParamOption, PreRunCheck, PureFn, PureTable, RecordSchema, StreamingResolveInput,
    TemplateCallResolver, builtin_function_metas, builtin_function_names, check_script_param_tags,
    fill_optional_args, optional_zero_value, placeholder_resolver, required_arity,
    resolve_script_params_for_unit, std_module_table, streaming_placeholder_resolver,
};
pub use self::state::{ExecState, MAX_RUNNING_TASKS, const_mutation_error};
pub use self::static_check::check_exact_tags;
pub use self::steps::StepCtx;
pub use self::typing::{
    Field, LIST_TAG, MAP_TAG, OxDockType, TypeDescriptor, TypeTag, Value, ValuePayload,
    check_options, check_value, check_value_at, clone_boxed, clone_copy, clone_shared, drop_boxed,
    drop_noop, drop_shared, eq_boxed, eq_inline, eq_shared, fmt_boxed, fmt_inline, fmt_shared,
    load_inline, startup_descriptors, store_inline, type_anchor, unshare_boxed, unshare_inline,
    unshare_shared,
};

use oxdock_diagnostics::{Diagnostic, DiagnosticResult};
use oxdock_fs::{
    GuardedPath, LazyGuardedTempDir, PathResolver, WorkspaceFs, reserve_cargo_scratch,
};
use oxdock_parser::Step;
use oxdock_parser::{KEYWORD_BREAK, KEYWORD_CONTINUE};
use oxdock_process::{
    BuiltinEnv, DefaultProcessManager, ProcessManager, SharedInput, SharedOutput,
    default_process_manager,
};

use std::collections::BTreeMap;
use std::sync::Arc;

use self::fs_ops::describe_dir;
use self::io::{StreamHandle, assemble_default_io, teed_stderr, teed_stdout};
use self::steps::{BoundProgramArgs, execute_bound_program};

/// Display text emitted by `CWD` while the snapshot root is selected but not
/// yet materialized (issue #131). Single source of truth: the `cwd` handler
/// prints this value, and the logic-test harness resolves the same value
/// from `@SNAPSHOT_PENDING@` fixture tokens.
pub const SNAPSHOT_PENDING_DISPLAY: &str = "<snapshot:pending>";

/// Fallback tree body used when a materialized snapshot cannot be described
/// while building a run error (issue #131). Single source of truth for the
/// lazy error path.
pub const SNAPSHOT_TREE_UNAVAILABLE: &str = "<unavailable>";

/// Execute the DSL with the CLI default: a lazily-created snapshot.
/// No temporary directory exists until the first snapshot-targeted
/// resolution. Reads of existing workspace files fall through to the
/// build context, but directory listings (GLOB, LS) are snapshot-scoped,
/// so workspace discovery belongs before the lazy run or under
/// `WORKSPACE LOCAL`. Fire-and-forget form of
/// [`run_steps_with_lazy_snapshot`]: for bindings and the snapshot
/// handle, call that directly. For runs that must land exactly in a
/// given root with no snapshot, use [`run_steps_without_snapshot`].
pub fn run_steps(build_context: &GuardedPath, steps: &[Step], io: ExecIo) -> DiagnosticResult<()> {
    run_steps_with_lazy_snapshot(build_context, steps, io).map(|_| ())
}

/// Without snapshot: execute directly against `fs_root` with no snapshot, so
/// writes land exactly in the given root and read-backs observe them.
/// Tests pinning on-disk state and hosts with caller-built filesystems
/// want this; interactive runs want [`run_steps`].
pub fn run_steps_without_snapshot(fs_root: &GuardedPath, steps: &[Step]) -> DiagnosticResult<()> {
    run_steps_with_context(fs_root, fs_root, steps)
}

pub fn run_steps_with_context(
    fs_root: &GuardedPath,
    build_context: &GuardedPath,
    steps: &[Step],
) -> DiagnosticResult<()> {
    run_steps_with_context_result(fs_root, build_context, steps, None, None).map(|_| ())
}

/// Execute the DSL and return the final working directory after all steps.
pub fn run_steps_with_context_result(
    fs_root: &GuardedPath,
    build_context: &GuardedPath,
    steps: &[Step],
    stdin: Option<SharedInput>,
    stdout: Option<SharedOutput>,
) -> DiagnosticResult<GuardedPath> {
    let io = assemble_default_io(stdin, stdout);
    run_steps_with_context_result_with_io(fs_root, build_context, steps, io)
}

pub fn run_steps_with_context_result_with_io(
    fs_root: &GuardedPath,
    build_context: &GuardedPath,
    steps: &[Step],
    io: ExecIo,
) -> DiagnosticResult<GuardedPath> {
    match run_steps_inner(fs_root, build_context, steps, io) {
        Ok(final_cwd) => Ok(final_cwd),
        Err(err) => {
            let fs = PathResolver::new(fs_root.as_path(), build_context.as_path())?;
            let tree = describe_dir(&fs, fs_root, 2, 24);
            let snapshot = format!(
                "filesystem snapshot (root {}):\n{}",
                fs_root.display(),
                tree
            );
            Err(error_with_snapshot(err, snapshot))
        }
    }
}

/// Build a single error message with the top cause plus a caller-provided
/// filesystem-snapshot section. Shared by the eager and lazy runners so both
/// render identical chains and only differ in the snapshot section.
fn error_with_snapshot(diag: Diagnostic, snapshot_section: String) -> Diagnostic {
    // The failure is already a keyed diagnostic by the time it reaches
    // the runner boundary (step failures carry their key from
    // `step_error`, foreign errors arrive keyed with the
    // `dispatch_failed` fallback wrapping unkeyed tails at their own
    // site, bare exits ride the keyed
    // `exit_requested` carrier): the snapshot section attaches as
    // provenance with the exit code and call-path frames riding
    // natively. The `snapshot_context` constructor stays reserved for
    // unkeyed fallbacks (B1j) but nothing reaches it past this
    // boundary anymore.
    diag.with_snapshot(&snapshot_section)
}

fn run_steps_inner(
    fs_root: &GuardedPath,
    build_context: &GuardedPath,
    steps: &[Step],
    io: ExecIo,
) -> DiagnosticResult<GuardedPath> {
    let mut resolver = PathResolver::new_guarded(fs_root.clone(), build_context.clone())?;
    resolver.set_workspace_root(build_context.clone());
    run_steps_with_fs_with_io(Box::new(resolver), steps, io)
}

/// Output of a lazily-executed run (issue #131): the final working directory
/// (concretized as of return), shared ownership of the snapshot backing dir,
/// and the filesystem handle for post-hoc convergence (e.g. concretizing the
/// cwd after shell-entry materialization).
pub struct LazyRunOutput {
    pub final_cwd: GuardedPath,
    pub snapshot: Arc<LazyGuardedTempDir>,
    pub fs: Box<dyn WorkspaceFs>,
    /// Top-level script variable bindings captured at `Flow::Done`, keyed by
    /// variable name with deterministic ordering. Read-only introspection for
    /// hosts that assert on in-memory evaluation without file round trips.
    /// Ephemeral block scopes are excluded; see `run_steps_with_manager`.
    pub bindings: BTreeMap<String, Value>,
}

/// Execute the DSL against a lazily-created snapshot: no temporary directory
/// exists until the first snapshot-targeted resolution. The snapshot handle
/// is shared with the resolver, so all clones observe the same directory.
pub fn run_steps_with_lazy_snapshot(
    build_context: &GuardedPath,
    steps: &[Step],
    io: ExecIo,
) -> DiagnosticResult<LazyRunOutput> {
    run_steps_with_lazy_snapshot_and_modules(build_context, steps, io, Vec::new())
}

/// Same as [`run_steps_with_lazy_snapshot`], plus host modules
/// (see [`run_steps_with_manager_with_modules`]). Lets binary hosts that
/// run on the lazy snapshot path expose plugin surface without changing
/// CLI semantics.
pub fn run_steps_with_lazy_snapshot_and_modules(
    build_context: &GuardedPath,
    steps: &[Step],
    io: ExecIo,
    modules: Vec<HostModule<DefaultProcessManager>>,
) -> DiagnosticResult<LazyRunOutput> {
    run_steps_with_lazy_snapshot_and_modules_and_entry(build_context, steps, io, modules, None)
}

/// Same as [`run_steps_with_lazy_snapshot_and_modules`], plus the entry
/// script file (#115): top-level relative `IMPORT` paths resolve against
/// its parent directory.
pub fn run_steps_with_lazy_snapshot_and_modules_and_entry(
    build_context: &GuardedPath,
    steps: &[Step],
    io: ExecIo,
    modules: Vec<HostModule<DefaultProcessManager>>,
    entry_file: Option<GuardedPath>,
) -> DiagnosticResult<LazyRunOutput> {
    let mut resolver = PathResolver::new_lazy(build_context.clone())?;
    resolver.set_workspace_root(build_context.clone());
    let snapshot = resolver.snapshot_handle();
    let fs: Box<dyn WorkspaceFs> = Box::new(resolver);
    match run_steps_with_manager_with_modules_and_entry(
        fs,
        steps,
        default_process_manager(),
        io,
        modules,
        entry_file,
    ) {
        Ok((final_cwd, fs, bindings)) => Ok(LazyRunOutput {
            final_cwd,
            snapshot,
            fs,
            bindings,
        }),
        Err(err) => Err(enrich_lazy_error(&snapshot, build_context, err)),
    }
}

/// Error enrichment for lazy runs: a materialized snapshot gets the same
/// filesystem-snapshot treatment as eager runs; a pending one reports that
/// no snapshot directory was ever created instead of describing a tree.
/// Chain rendering is identical to the eager path (shared renderer).
pub fn enrich_lazy_error(
    snapshot: &Arc<LazyGuardedTempDir>,
    build_context: &GuardedPath,
    err: Diagnostic,
) -> Diagnostic {
    match snapshot.get() {
        Some(concrete) => {
            let tree = match PathResolver::new(concrete.as_path(), build_context.as_path()) {
                Ok(describe_fs) => describe_dir(&describe_fs, concrete, 2, 24),
                Err(_) => String::from(SNAPSHOT_TREE_UNAVAILABLE),
            };
            let snapshot_msg = format!(
                "filesystem snapshot (root {}):\n{}",
                concrete.display(),
                tree
            );
            error_with_snapshot(err, snapshot_msg)
        }
        None => error_with_snapshot(
            err,
            String::from(
                "filesystem snapshot: never materialized (no snapshot directory was created)",
            ),
        ),
    }
}

pub fn run_steps_with_fs(
    fs: Box<dyn WorkspaceFs>,
    steps: &[Step],
    stdin: Option<SharedInput>,
    stdout: Option<SharedOutput>,
) -> DiagnosticResult<GuardedPath> {
    let io = assemble_default_io(stdin, stdout);
    run_steps_with_fs_with_io(fs, steps, io)
}

pub fn run_steps_with_fs_with_io(
    fs: Box<dyn WorkspaceFs>,
    steps: &[Step],
    io: ExecIo,
) -> DiagnosticResult<GuardedPath> {
    run_steps_with_manager(fs, steps, default_process_manager(), io).map(|(cwd, _, _)| cwd)
}

/// Base name of a qualified `MODULE::NAME` reference for human-facing
/// errors. Single source lives in `oxdock-parser`; listings (`FUNCTIONS()`,
/// `DESCRIBE`) keep the qualified form while step errors name the callable
/// as written.
pub(crate) use oxdock_parser::base_name;

/// Host introspection entry point: execute the DSL against a caller-provided
/// filesystem and return the final working directory, the filesystem handle,
/// and the top-level script variable bindings captured at `Flow::Done`.
/// Bindings are read from the root variable scope only, so ephemeral
/// variables from `FUNC` bodies, `FOR`/`WHILE` iterations, and `ASYNC` blocks
/// are excluded. On script failure the scope is discarded with the error and
/// no bindings are returned.
#[allow(clippy::type_complexity)]
pub fn run_steps_with_manager<P: ProcessManager>(
    fs: Box<dyn WorkspaceFs>,
    steps: &[Step],
    process: P,
    io: ExecIo,
) -> DiagnosticResult<(GuardedPath, Box<dyn WorkspaceFs>, BTreeMap<String, Value>)> {
    run_steps_with_manager_with_modules(fs, steps, process, io, Vec::new())
}

/// Same as [`run_steps_with_manager`], plus host modules. Each
/// module's functions become callable as `MODULE::NAME` with full step
/// context; each module's types become visible to `TYPES()` after
/// `IMPORT [MODULE]` and valid for bare `LET $x: NAME` declarations.
/// Authors should derive entries with `#[oxdock_func]` / `#[oxdock_type]`
/// (see `oxdock-func-macro`) and group them into [`HostModule`] instead of
/// hand-writing metadata and glue.
#[allow(clippy::type_complexity)]
pub fn run_steps_with_manager_with_modules<P: ProcessManager>(
    fs: Box<dyn WorkspaceFs>,
    steps: &[Step],
    process: P,
    io: ExecIo,
    modules: Vec<HostModule<P>>,
) -> DiagnosticResult<(GuardedPath, Box<dyn WorkspaceFs>, BTreeMap<String, Value>)> {
    run_steps_with_manager_with_modules_and_entry(fs, steps, process, io, modules, None)
}

/// Same as [`run_steps_with_manager_with_modules`], plus the entry script
/// file (#115): top-level relative `IMPORT` paths resolve against its
/// parent directory. `None` resolves imports against the workspace root.
#[allow(clippy::type_complexity)]
pub fn run_steps_with_manager_with_modules_and_entry<P: ProcessManager>(
    fs: Box<dyn WorkspaceFs>,
    steps: &[Step],
    process: P,
    io: ExecIo,
    modules: Vec<HostModule<P>>,
    entry_file: Option<GuardedPath>,
) -> DiagnosticResult<(GuardedPath, Box<dyn WorkspaceFs>, BTreeMap<String, Value>)> {
    let mut state = new_state(fs, io)?;
    state.entry_file = entry_file;
    for module in &modules {
        // Pre-run checks first: unmapped services fail here, before the
        // first step executes and with zero side effects.
        module.check_pre_run(steps)?;
    }
    for module in modules {
        state.register_module(module);
    }
    finish_run(state, process, steps)
}

pub(crate) fn new_state<P: ProcessManager>(
    fs: Box<dyn WorkspaceFs>,
    io: ExecIo,
) -> DiagnosticResult<ExecState<P>> {
    let cwd = fs.root().clone();
    let build_context = fs.build_context().clone();
    let cargo_scratch = reserve_cargo_scratch()?;
    // Seeded script environment: sandbox defaults first, then explicit
    // layers win (BuiltinEnv sanctions, `io` overrides route host
    // entries). The pure seed is stored alongside for `ISOLATED`
    // resets and transport sanitize.
    let seed = Arc::new(oxdock_process::seed_defaults());
    let mut envs = (*seed).clone();
    envs.extend(BuiltinEnv::collect(&build_context).into_envs());
    for (key, value) in io.inherit_env_overrides() {
        envs.insert(key.clone(), value.clone());
    }
    let envs = Arc::new(envs);
    let assert_windows = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let assert_windows_stderr = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let exact_stdout = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    // Run-scoped worker telemetry: the root hub adopts the staged
    // counter so every pump worker this run spawns attributes to it.
    let worker_counter = io.worker_counter();
    let entry_seed_envs = (*seed).clone();
    let entry_cwd = cwd.clone();
    // Caller-staged cancellation cells (spawn handles) win over fresh
    // ones so an outside owner can interrupt this run.
    let cancel_token = io
        .cancel_token()
        .unwrap_or_else(|| Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let cancel_hub = io.cancel_hub().unwrap_or_else(|| {
        Arc::new(oxdock_process::CancelHub::with_counter(Arc::clone(
            &worker_counter,
        )))
    });
    let active_process = io
        .active_process()
        .unwrap_or_else(|| Arc::new(std::sync::Mutex::new(None)));
    let cancellable = io.cancellable();
    let mut state = ExecState {
        fs,
        cargo_scratch,
        seed,
        cwd: cwd.clone(),
        envs,
        bg_children: Vec::new(),
        scope_stack: Vec::new(),
        scope_marks: Vec::new(),
        active_scopes: std::collections::HashMap::new(),
        isolated_stack: Vec::new(),
        io,
        assert_windows: assert_windows.clone(),
        assert_windows_stderr: assert_windows_stderr.clone(),
        exact_stdout: exact_stdout.clone(),
        var_scopes: Vec::new(),
        const_scopes: Vec::new(),
        cancel_token,
        cancel_hub,
        active_process,
        named_tasks: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        next_task_id: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1)),
        live_tasks: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        inside_async: false,
        in_run_shell_arg: false,
        keeper_expiry: None,
        cancellable,
        reap_floor: None,
        functions: self::native::FunctionRegistry::with_builtins(),
        entry_file: None,
        import_stack: Vec::new(),
        closure: std::sync::Arc::default(),
        executed_import_sites: std::collections::HashMap::new(),
        call_site_frames: Vec::new(),
        scope_site_frames: Vec::new(),
        init_scope_depths: Vec::new(),
        func_floors: Vec::new(),
        modules: std::collections::HashMap::from([(
            self::import::ENTRY_UNIT.to_string(),
            self::state::ModuleRecord::entry_record(entry_seed_envs, entry_cwd),
        )]),
        module_stack: Vec::new(),
        module_table: self::native::std_module_table(),
        type_env: self::state::TypeSnapshot::new(),
        module_states: std::collections::HashMap::new(),
        call_depth: 0,
        init_inherit_stack: Vec::new(),
        // Root flow is task 0; worker ids start at 1 (see next_task_id).
        task_id: 0,
        push_manifest: Vec::new(),
        _marker: std::marker::PhantomData,
    };

    // Push a global variable scope so top-level LET assignments are captured.
    state.push_var_scope();

    Ok(state)
}

/// Shared validation-only entry: builds no snapshot output, runs no
/// steps. Dry-run calls this before printing the closure so it fails
/// where execution and `--mcp` would on script errors. Service
/// mapping (`check_pre_run`) is deliberately excluded: dry-run
/// previews without binding sockets, and mappings are a deployment
/// concern validated at execution and MCP-init time.
pub fn validate_steps_with_fs_modules_and_entry<P: ProcessManager>(
    fs: Box<dyn WorkspaceFs>,
    steps: &[Step],
    modules: Vec<HostModule<P>>,
    entry_file: Option<GuardedPath>,
) -> DiagnosticResult<()> {
    let mut state = new_state_with_modules(fs, modules, entry_file)?;
    validate_closure_for_run(&mut state, steps).map(|_| ())
}

/// Compile the closure for `--dry-run` listing: the same
/// execution-grade check as validation, but returning the compiled
/// graph so the preview walks bound units instead of re-parsing
/// files. The CLI compiles once through here (authoritative
/// errors) and lists from the returned graph.
pub fn compile_graph_with_fs_modules_and_entry<P: ProcessManager>(
    fs: Box<dyn WorkspaceFs>,
    steps: &[Step],
    modules: Vec<HostModule<P>>,
    entry_file: Option<GuardedPath>,
) -> DiagnosticResult<ClosureGraph> {
    let mut state = new_state_with_modules(fs, modules, entry_file)?;
    validate_closure_inner(&mut state, steps).map(|(_, graph)| graph)
}

/// Shared state setup for whole-run validation and dry-run
/// compilation: fresh state, entry file, and host modules. Single
/// owner so both entry points register identically.
fn new_state_with_modules<P: ProcessManager>(
    fs: Box<dyn WorkspaceFs>,
    modules: Vec<HostModule<P>>,
    entry_file: Option<GuardedPath>,
) -> DiagnosticResult<ExecState<P>> {
    let mut state = new_state(fs, ExecIo::new())?;
    state.entry_file = entry_file;
    for module in modules {
        state.register_module(module);
    }
    Ok(state)
}

/// Shared run boundary: typo'd param and return tags plus the full
/// script-side closure check (terminal unification, MissingReturn,
/// undeclared variables, ungated ANY). Every entry point funnels
/// through here so `--dry-run`, execution, and `--mcp` agree. Restores
/// type aliases on success. Returns every type name exported anywhere
/// in the closure for callers needing export metadata (the closure
/// itself stays private to the module).
pub fn validate_closure_for_run<P: ProcessManager>(
    state: &mut ExecState<P>,
    steps: &[Step],
) -> DiagnosticResult<Vec<String>> {
    validate_closure_inner(state, steps).map(|(exports, _)| exports)
}

/// Shared closure build for validation and dry-run compilation:
/// aliases, function tags, entry frame, then the single compile.
/// Callers split on the return: execution reads exports, the dry-run
/// preview reads the graph. One build, never two spellings of it.
fn validate_closure_inner<P: ProcessManager>(
    state: &mut ExecState<P>,
    steps: &[Step],
) -> DiagnosticResult<(Vec<String>, ClosureGraph)> {
    let aliases = self::typing::collect_type_aliases(steps, &state.type_env)?;
    state.set_raw_aliases_for_unit(self::import::ENTRY_UNIT, aliases);
    state.validate_function_type_tags()?;
    // Entry Frame-1 file scope (#322): index the entry top-level
    // `FUNC`s once. Every execution path (Engine, MCP, dry run)
    // funnels through here with the steps it is about to run, so
    // one build covers them all and entry calls resolve their own
    // file without scanning steps. The entry is one `ModuleRecord`
    // under the entry sentinel, so frame walks read entry and
    // modules through the same `unit_top_funcs` lookup.
    let top_funcs = self::import::collect_top_funcs(steps);
    // In-place entry refresh: re-validation must keep the live
    // prelude (`init`) and any sealed jails, updating only the
    // freshly indexed steps and file frame.
    let entry_record = state
        .modules
        .entry(self::import::ENTRY_UNIT.to_string())
        .or_default();
    entry_record.steps = Arc::from(steps);
    entry_record.top_funcs = top_funcs;
    let graph = self::closure::compile_closure(state, steps)?;
    let exports = graph.exports.clone();
    // Unit-root lifetime (defense in depth with the `compile_closure`
    // install-site seed): the entry root is live once the closure
    // publishes, so straight-line runs project unit-top declarations.
    state.seed_unit_root(self::import::ENTRY_UNIT);
    Ok((exports, graph))
}

#[allow(clippy::type_complexity)]
fn finish_run<P: ProcessManager>(
    mut state: ExecState<P>,
    process: P,
    steps: &[Step],
) -> DiagnosticResult<(GuardedPath, Box<dyn WorkspaceFs>, BTreeMap<String, Value>)> {
    validate_closure_for_run(&mut state, steps)?;
    // Bound cutover: the compiled entry-unit steps drive execution
    // through the shared driver. A compiled unit with no retained
    // steps fails closed (the run bypassed step binding); there is
    // no silent fallback to the raw loop on this path. The `Arc`
    // clone keeps the bound slice alive while the state borrows
    // mutably below. Fetched before the stream handles so the
    // stderr decision can scan for stderr observers (assertion
    // windows only exist after pre-registration, which runs after
    // the handles are built).
    let retained = Arc::clone(&state.closure);
    let bound = retained
        .steps
        .get(self::import::ENTRY_UNIT)
        .ok_or_else(|| self::diagnostics::eval_closure_missing(self::import::ENTRY_UNIT))?;
    // A static scan for stderr observers across every compiled
    // unit: pre-registration has not run yet, so the live window map
    // is always empty here and cannot answer whether the tee is
    // needed. Nested bodies (including `FUNC` bodies, which execute
    // under later generations) inherit these handles, so the scan
    // walks whole trees, not top-level slices.
    let needs_stderr_tee = retained
        .steps
        .values()
        .any(|unit| self::steps::bound_tree_observes_stderr(unit));
    let assert_windows = Arc::clone(&state.assert_windows);
    let assert_windows_stderr = Arc::clone(&state.assert_windows_stderr);
    let exact_stdout = Arc::clone(&state.exact_stdout);
    let _default_stdout = std::io::stdout();
    let stdin = state.io.stdin().into();
    // Every emitted byte flows through the tee so stream assertions see both
    // interpreter output and streamed child output, even when no capture
    // sink was configured (forwarding to real stdout in that case).
    let stdout = Some(StreamHandle::Stream(teed_stdout(
        state.io.stdout(),
        assert_windows,
        exact_stdout,
        None,
    )));
    // A capture sink, a live stderr window, or a statically present
    // stderr observer needs the tee; otherwise None so child RUN
    // processes inherit the OS stderr descriptor (isatty(2) stays
    // true).
    let stderr = match state.io.stderr() {
        Some(sink) => Some(StreamHandle::Stream(teed_stderr(
            Some(sink),
            Arc::clone(&assert_windows_stderr),
            None,
        ))),
        None => match assert_windows_stderr.lock() {
            Ok(windows) if !windows.is_empty() || needs_stderr_tee => Some(StreamHandle::Stream(
                teed_stderr(None, Arc::clone(&assert_windows_stderr), None),
            )),
            _ => None,
        },
    };
    let mut proc_mgr = process;
    let flow = execute_bound_program(BoundProgramArgs {
        state: &mut state,
        process: &mut proc_mgr,
        bound,
        stdin,
        expose_stdin: false,
        out: stdout,
        err: stderr,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })?;
    match flow {
        // Concretize on the way out so a bare pending anchor never escapes as
        // the reported final directory (shell entry / OUT_DIR sync need real
        // paths; a pending run reports the local root or concretizes after
        // shell-entry materialization through the returned fs handle).
        self::steps::Flow::Done => {
            // Root-scope isolation: at Done all blocks have popped, so the
            // first scope is the global one. Read it explicitly (rather than
            // a flattened all-scopes view) and strip declared types so hosts
            // see plain values.
            let bindings: BTreeMap<String, Value> = state
                .var_scopes
                .first()
                .map(|scope| {
                    scope
                        .iter()
                        .map(|(k, (_, v))| (k.clone(), v.clone()))
                        .collect()
                })
                .unwrap_or_default();
            Ok((state.fs.concretize_cwd(&state.cwd), state.fs, bindings))
        }
        self::steps::Flow::Break { idx } => Err(self::diagnostics::check_flow_outside_loop(
            idx + 1,
            KEYWORD_BREAK,
        )),
        self::steps::Flow::Continue { idx } => Err(self::diagnostics::check_flow_outside_loop(
            idx + 1,
            KEYWORD_CONTINUE,
        )),
        self::steps::Flow::Return { idx, .. } => {
            // Values only cross a boundary: a function call, an ASYNC
            // task, or an inline LET block. With none enclosing, the
            // pipeline top rejects it like any other escaped flow.
            Err(self::diagnostics::check_return_outside(idx + 1))
        }
    }
}

/// Pre-run wiring: owned IO, owned host modules, and the entry file.
/// Built once per execution (linear runs and `--call` alike) so the
/// `net` / lean module setup lives in exactly one place. Nested into
/// [`CallOnceInput`] rather than re-listed there.
pub struct PreRun<P: ProcessManager> {
    pub io: ExecIo,
    pub modules: Vec<HostModule<P>>,
    pub entry_file: Option<GuardedPath>,
}

/// Single-shot `--call` input: everything [`call_once`] needs in one
/// value, so the entry point stays a single-parameter function.
pub struct CallOnceInput<'a, P: ProcessManager> {
    pub fs: Box<dyn WorkspaceFs>,
    pub process: P,
    pub pre: PreRun<P>,
    pub parsed: &'a oxdock_parser::ParsedScript,
    pub func: &'a str,
    pub args: Vec<Value>,
}

/// Single owner for export-visibility: map a bare `--call` / tool
/// name to its qualified export, or `None` when the entry script did
/// not `EXPORT` it. Exact matches qualify under the entry module;
/// otherwise the first export with the same base name wins (qualified
/// re-exports like `ALIAS::FUNC` answer under their base name).
/// Anything else — unexported top-level `FUNC`s, child-module `FUNC`s
/// the entry never re-exported, unknown names — resolves to `None`
/// and every caller fails closed through [`diagnostics::call_unknown_export`].
pub fn resolve_exported_func(exports: &oxdock_parser::Exports, base: &str) -> Option<String> {
    if exports.funcs.iter().any(|e| e == base) {
        return Some(oxdock_parser::qualify(
            oxdock_parser::SCRIPT_MODULE_NAME,
            base,
        ));
    }
    exports
        .funcs
        .iter()
        .find(|e| oxdock_parser::base_name(e) == base)
        .cloned()
}

/// Single owner for `(stdin, stdout, stderr)` handles: linear runs
/// and single-shot calls share this so `ASSERT_CONTAINS stderr`,
/// piped stdin, and capture sinks behave identically. A capture sink,
/// a live stderr window, or a statically present stderr observer
/// needs the tee; otherwise `None` so child `RUN` processes inherit
/// the OS stderr descriptor (isatty stays true). `hook` is the MCP
/// live-stream tap (`None` on the CLI path).
fn build_stream_handles<P: ProcessManager>(
    state: &ExecState<P>,
    hook: Option<StreamHook>,
) -> (
    oxdock_process::CommandStdin,
    Option<StreamHandle>,
    Option<StreamHandle>,
) {
    let assert_windows = Arc::clone(&state.assert_windows);
    let assert_windows_stderr = Arc::clone(&state.assert_windows_stderr);
    let exact_stdout = Arc::clone(&state.exact_stdout);
    let stdin = state.io.stdin().into();
    let out = Some(StreamHandle::Stream(teed_stdout(
        state.io.stdout(),
        assert_windows,
        exact_stdout,
        hook.clone(),
    )));
    // Static scan for stderr observers across every compiled unit:
    // pre-registration has not run yet, so the live window map is
    // always empty here and cannot answer whether the tee is needed.
    let needs_stderr_tee = state
        .closure
        .steps
        .values()
        .any(|unit| self::steps::bound_tree_observes_stderr(unit));
    let err = match state.io.stderr() {
        Some(sink) => Some(StreamHandle::Stream(teed_stderr(
            Some(sink),
            Arc::clone(&assert_windows_stderr),
            hook,
        ))),
        None => match assert_windows_stderr.lock() {
            Ok(windows) if !windows.is_empty() || needs_stderr_tee => Some(StreamHandle::Stream(
                teed_stderr(None, Arc::clone(&assert_windows_stderr), hook),
            )),
            _ => None,
        },
    };
    (stdin, out, err)
}

/// Single owner for the entry top-level run: the compiled entry-unit
/// steps drive execution through the shared bound driver, then stray
/// flow signals map to core boundary errors. Linear runs, `--call`,
/// and MCP share this path so setup behaves identically.
pub fn run_top_level_setup<P: ProcessManager>(
    state: &mut ExecState<P>,
    process: &mut P,
) -> DiagnosticResult<()> {
    let retained = Arc::clone(&state.closure);
    let bound = retained
        .steps
        .get(self::import::ENTRY_UNIT)
        .ok_or_else(|| self::diagnostics::eval_closure_missing(self::import::ENTRY_UNIT))?;
    let (stdin, out, err) = build_stream_handles(state, None);
    let flow = execute_bound_program(BoundProgramArgs {
        state,
        process,
        bound,
        stdin,
        expose_stdin: false,
        out,
        err,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })?;
    match flow {
        self::steps::Flow::Done => Ok(()),
        self::steps::Flow::Break { idx } => Err(self::diagnostics::check_flow_outside_loop(
            idx + 1,
            KEYWORD_BREAK,
        )),
        self::steps::Flow::Continue { idx } => Err(self::diagnostics::check_flow_outside_loop(
            idx + 1,
            KEYWORD_CONTINUE,
        )),
        self::steps::Flow::Return { idx, .. } => {
            Err(self::diagnostics::check_return_outside(idx + 1))
        }
    }
}

/// Single owner for single-shot state build: fresh state, entry file,
/// pre-run module checks, module registration, script docs, closure
/// validation, entry top-level, then `EXPORT` validation (funcs plus
/// the entry `TYPE` gate). Both `--call` and MCP init funnel through
/// here so neither maintains a shadow copy.
pub fn build_call_state<P: ProcessManager>(
    fs: Box<dyn WorkspaceFs>,
    process: P,
    pre: PreRun<P>,
    parsed: &oxdock_parser::ParsedScript,
) -> DiagnosticResult<(ExecState<P>, P)> {
    let PreRun {
        io,
        modules,
        entry_file,
    } = pre;
    let mut state = new_state(fs, io)?;
    state.entry_file = entry_file;
    for module in &modules {
        module.check_pre_run(&parsed.steps)?;
    }
    for module in modules {
        state.register_module(module);
    }
    state.functions.set_script_docs(&parsed.func_docs);
    let closure_type_exports = validate_closure_for_run(&mut state, &parsed.steps)?;
    {
        use oxdock_parser::StepKind;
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
                return Err(self::diagnostics::mcp_export_type_unknown(name));
            }
        }
    }
    let mut process = process;
    run_top_level_setup(&mut state, &mut process)?;
    state.functions.exported_metas(
        &parsed.exports.funcs,
        &self::import::active_unit_alias_targets(&state),
    )?;
    Ok((state, process))
}

/// Whether a `STRING` argument targeting this tag should first be
/// JSON-decoded: compounds never admit raw strings (coercion fails
/// them closed), so a string here can only mean caller-side JSON
/// (CLI `--call` args arrive as strings). Scalars and `ANY` pass
/// through untouched, so plain strings never change meaning.
fn wants_json_arg(tag: &TypeTag) -> bool {
    match tag {
        TypeTag::List
        | TypeTag::Map
        | TypeTag::ListOf(_)
        | TypeTag::MapOf(_)
        | TypeTag::Record(..) => true,
        TypeTag::Union(_, members) => members.iter().any(wants_json_arg),
        _ => false,
    }
}

/// Single owner for `--call` result rendering: a returned [`Value`]
/// as compact single-line JSON, mirroring `TO_JSON` without the
/// trailing newline. Fails closed on unencodable words (handles),
/// so the pipeline never captures a half-rendered map.
pub fn call_result_json(value: &Value) -> DiagnosticResult<String> {
    let json = self::args::value_to_json(value)?;
    serde_json::to_string(&json).map_err(|err| self::diagnostics::std_to_json_encode_failed(&err))
}

/// Single owner for exported-function invocation: resolve through
/// [`resolve_exported_func`], JSON-decode string args targeting
/// compound params, pass every scalar value through untouched
/// (a string `"null"` stays a string, so it binds `STRING|NULL`
/// and fails a bare `NULL`), build args as bound literals, share
/// the stream builder, and dispatch through the normal call path
/// with standard safe borrows. Fails closed with
/// `dsl.call.unknown_export` when `base` is not exported, and with
/// the `PARSE_JSON` diagnostic when a compound-targeted string is
/// not valid JSON.
pub fn call_exported_func<P: ProcessManager>(
    state: &mut ExecState<P>,
    process: &mut P,
    exports: &oxdock_parser::Exports,
    base: &str,
    args: Vec<Value>,
    hook: Option<StreamHook>,
) -> DiagnosticResult<Value> {
    let Some(qualified) = resolve_exported_func(exports, base) else {
        return Err(self::diagnostics::call_unknown_export(base));
    };
    let tags: Vec<Option<TypeTag>> = state
        .functions
        .get(&qualified)
        .and_then(|entry| entry.meta.params.clone())
        .map(|params| params.into_iter().map(|param| param.param_type).collect())
        .unwrap_or_default();
    let mut values = Vec::with_capacity(args.len());
    for (idx, value) in args.into_iter().enumerate() {
        let Some(tag) = tags.get(idx).and_then(|tag| tag.as_ref()) else {
            values.push(value);
            continue;
        };
        if wants_json_arg(tag)
            && let Some(text) = value.as_str()
        {
            let text = text.to_string();
            values.push(self::args::parse_json_from_value(Value::string(text))?);
            continue;
        }
        values.push(value);
    }
    let (stdin, out, err) = build_stream_handles(state, hook);
    let mut ctx = self::steps::StepCtx::for_mcp(state, process, stdin, out, err);
    self::handlers::call_func_value_verbatim(&mut ctx, &qualified, values)
}

/// Single-shot `--call` entry: build state once via
/// [`build_call_state`], then dispatch exactly one `EXPORT`ed `FUNC`
/// by bare base name. Unlike the persistent MCP session, the caller
/// supplies the full [`ExecIo`] (script args, stdin, stdout/stderr
/// sinks, remote runners), so CLI output streams directly instead of
/// draining into tail rings. Arguments bind verbatim on every path,
/// CLI argv included: scalar strings never rewrite to other types,
/// so `-- null` reaches `STRING|NULL` as the string and fails a
/// bare `NULL`; absent values cross only inside compound JSON.
pub fn call_once<P: ProcessManager>(
    input: CallOnceInput<'_, P>,
) -> DiagnosticResult<(Value, GuardedPath)> {
    let CallOnceInput {
        fs,
        process,
        pre,
        parsed,
        func: base,
        args,
    } = input;
    let exports = parsed.exports.clone();
    let (mut state, mut process) = build_call_state(fs, process, pre, parsed)?;
    let value = call_exported_func(&mut state, &mut process, &exports, base, args, None)?;
    let final_cwd = state.cwd.clone();
    Ok((value, final_cwd))
}
