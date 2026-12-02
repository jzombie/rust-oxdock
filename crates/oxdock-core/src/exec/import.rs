//! File imports (#115): load another script as an isolated pipeline.
//!
//! `IMPORT ["<path>" AS <ALIAS>]` resolves `<path>` against the importing
//! file's directory (the entry file's parent at top level, the workspace
//! root for stdin/inline runs), parses the target with the run's module
//! table, registers its top-level `FUNC`s as `ALIAS::NAME` in the
//! caller's scope, and executes its steps in a pushed scope. `RETURN`
//! is the only value channel back; `BREAK`/`CONTINUE` cannot cross the
//! import boundary. Nested aliases register in the outermost import's
//! caller frame, so the importer's `ALIAS::` bodies keep resolving them;
//! the same file under the same alias in the same frame loads once
//! (diamond-safe).

use std::collections::{HashMap, HashSet};

use super::diagnostics as import_diag;
use oxdock_diagnostics::DiagnosticResult;
use oxdock_fs::{GuardedPath, WorkspaceFs};
use oxdock_parser::{
    ExportKind, Exports, KEYWORD_BREAK, KEYWORD_CONST, KEYWORD_CONTINUE, KEYWORD_FUNC,
    KEYWORD_TYPE, MODULE_SEPARATOR, ModuleTable, Step, StepKind, TypeTag, Value, qualify,
};
use oxdock_process::ProcessManager;

use super::state::{
    ExecState, HarvestEntry, HarvestKey, RawFuncDef, RawTarget, ScopeAliasFrame, ScopeHarvestFrame,
};
use super::steps::{Flow, StepCtx, execute_steps};

/// Import-only read exemption (#310.1): the entry tree stays readable
/// for `IMPORT` loads when the script file was explicitly named, even
/// when the entry sits outside the workspace root (workspace stays
/// CWD). Each resolved path stays guard-checked under its own root;
/// general file ops keep workspace containment. Single owner for the
/// fallback so expansion, execution, and dry-run previews agree.
fn read_import_bytes(fs: &dyn WorkspaceFs, resolved: &GuardedPath) -> DiagnosticResult<Vec<u8>> {
    match fs.read_file(resolved) {
        Ok(bytes) => Ok(bytes),
        Err(first) => {
            #[cfg(miri)]
            {
                let _ = resolved;
                Err(first)
            }
            #[cfg(not(miri))]
            {
                // Fallback resolver rooted at the resolved file's own
                // root (entry dir for outside entries): guard-checked
                // like CLI `read_script`, so sibling imports load.
                // Host-backed filesystems only: synthetic backends
                // (mocks, embedded content) fail closed with the
                // original error instead of probing the host disk.
                // Missing files fail here too; return the original
                // workspace error to preserve the containment message.
                if !fs.is_host_backed() {
                    return Err(first);
                }
                let root = resolved.root();
                match oxdock_fs::PathResolver::new(root, root) {
                    Ok(fallback) => match fallback.read_file(resolved) {
                        Ok(bytes) => Ok(bytes),
                        Err(_) => Err(first),
                    },
                    Err(_) => Err(first),
                }
            }
        }
    }
}

/// One previewed step for `--dry-run` (#115, #82): the owning file plus
/// the step itself (line/col ride on the step).
#[derive(Debug, Clone)]
pub struct DryRunStep {
    /// Owning file display path (`<stdin>` for inline runs).
    pub file: String,
    /// The step, with its parsed line/col intact.
    pub step: Step,
}

/// Expand the transitive import closure without executing anything
/// (#115 preview, #82 auditor input): every step of the entry script and
/// of every transitively imported file, pre-order, with `IMPORT` steps
/// included at their position. No handlers run, no processes spawn, no
/// FS writes happen. Cycles and depth overflow fail like execution; parse
/// errors name their file.
/// Maximum nesting depth for file imports. Cycle detection counts exact
/// repetition; this caps deep-but-acyclic chains the way call depth does
/// for functions.
pub(super) const MAX_IMPORT_DEPTH: usize = 32;

pub fn dry_run_closure(
    steps: &[Step],
    entry_label: &str,
    base: &GuardedPath,
    fs: &dyn WorkspaceFs,
    table: &ModuleTable,
) -> DiagnosticResult<Vec<DryRunStep>> {
    let mut out = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut cache: HashMap<String, Vec<Step>> = HashMap::new();
    dry_run_walk(
        steps,
        entry_label,
        base,
        fs,
        table,
        &mut stack,
        &mut cache,
        &mut out,
    )?;
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn dry_run_walk(
    steps: &[Step],
    file: &str,
    dir: &GuardedPath,
    fs: &dyn WorkspaceFs,
    table: &ModuleTable,
    stack: &mut Vec<String>,
    cache: &mut HashMap<String, Vec<Step>>,
    out: &mut Vec<DryRunStep>,
) -> DiagnosticResult<()> {
    let mut pending_enter: usize = 0;
    let mut last_own: Option<usize> = None;
    for step in steps {
        // Bare module markers are directives, never file imports: no
        // listing entry, no file load. Single owner
        // (`bare_module_marker`) decides what counts. Opaque markers
        // (unknown hosts for custom tables) skip the same way, never
        // falling through to a filesystem load. Scope enters ride
        // forward to the next emitted step so guarded blocks starting
        // with a marker stay balanced.
        if step.kind.bare_module_marker().is_some() {
            pending_enter += step.scope_enter;
            if step.scope_exit > pending_enter {
                // Trailing exit exceeds the pending enters (a block
                // ending with a bare marker): carry the excess onto
                // the last emitted step from this file only, never
                // onto steps expanded from a nested `ImportFile`.
                let excess = step.scope_exit - pending_enter;
                pending_enter = 0;
                if let Some(idx) = last_own
                    && out.get(idx).is_some_and(|s| s.file == file)
                {
                    out[idx].step.scope_exit += excess;
                }
            } else {
                pending_enter -= step.scope_exit;
            }
            continue;
        }
        let mut emitted = step.clone();
        emitted.scope_enter += pending_enter;
        pending_enter = 0;
        out.push(DryRunStep {
            file: file.to_string(),
            step: emitted,
        });
        last_own = Some(out.len() - 1);
        if let StepKind::ImportFile { path, .. } = &step.kind {
            let (key, body, nested_dir) = dry_run_load(fs, dir, path, table, stack, cache)?;
            stack.push(key.clone());
            dry_run_walk(&body, &key, &nested_dir, fs, table, stack, cache, out)?;
            stack.pop();
        }
        if let StepKind::ImportFuncs {
            path,
            func_names,
            type_names,
            ..
        } = &step.kind
            && step.kind.bare_module_marker().is_none()
        {
            // Harvests never execute the file body: only its nested
            // imports load, mirroring execution. Host type-only imports
            // have no file; skip the load when the path is a known host
            // module and the file is missing.
            let load_result = dry_run_load(fs, dir, path, table, stack, cache);
            match load_result {
                Ok((key, body, nested_dir)) => {
                    stack.push(key.clone());
                    dry_run_walk_top_imports(
                        &body,
                        &key,
                        &nested_dir,
                        fs,
                        table,
                        stack,
                        cache,
                        out,
                    )?;
                    stack.pop();
                }
                Err(e) => {
                    let is_host_type_only = func_names.is_empty()
                        && !type_names.is_empty()
                        && table.modules.contains_key(path);
                    if !is_host_type_only {
                        return Err(e);
                    }
                    // Host type harvest: no file body to preview.
                }
            }
        }
        dry_run_walk_kind(&step.kind, file, dir, fs, table, stack, cache, out)?;
    }
    Ok(())
}

/// Resolve, cycle-check, and parse one preview target, keyed for the
/// per-run cache. Shared by full and harvest imports. Returns the
/// display key, the parsed body, and the file's parent directory.
#[allow(clippy::too_many_arguments)]
fn dry_run_load(
    fs: &dyn WorkspaceFs,
    dir: &GuardedPath,
    path: &str,
    table: &ModuleTable,
    stack: &[String],
    cache: &mut HashMap<String, Vec<Step>>,
) -> DiagnosticResult<(String, Vec<Step>, GuardedPath)> {
    // Same workspace-side join as execution: imported files live in the
    // source tree, never the snapshot. Top-level staged scripts (entry
    // outside the workspace) fall back to the workspace root like
    // validation and execution, so the preview lists what the run loads.
    let resolved = dry_run_resolve(fs, dir, path, stack.is_empty())?;
    let key = resolved.display();
    if stack.iter().any(|p| p == &key) {
        let mut chain = stack.to_vec();
        chain.push(key);
        return Err(import_diag::import_cycle(&chain));
    }
    if stack.len() >= MAX_IMPORT_DEPTH {
        return Err(import_diag::import_depth_limit(MAX_IMPORT_DEPTH, path));
    }
    let nested_dir = resolved.parent().unwrap_or_else(|| dir.clone());
    if let Some(cached) = cache.get(&key) {
        return Ok((key, cached.clone(), nested_dir));
    }
    let parsed = read_and_parse_import(fs, &resolved, path, table)?;
    cache.insert(key.clone(), parsed.clone());
    Ok((key, parsed, nested_dir))
}

/// Workspace root with build-context fallback: the shared default
/// directory behind [`import_base`] and dry-run previews. Single
/// owner for the fallback rule; every other spelling is a call here.
fn workspace_fallback(fs: &dyn WorkspaceFs) -> GuardedPath {
    fs.workspace_root()
        .cloned()
        .unwrap_or_else(|| fs.build_context().clone())
}

/// Single top-level import resolver shared by runtime expansion,
/// validation, and dry-run previews. `entry_parent` probes the entry
/// directory first when set; `fallback` applies only when `dir` sits
/// outside it. Nested imports (`top == false`) stay
/// importer-relative. Probes through the passed filesystem so
/// memory-backed tests answer from their own state.
/// Single owner for top-level import candidate order: the
/// entry-parent join first (top-level units only, when it differs
/// from the importer dir), then the importer-dir join. Both the
/// filesystem-backed [`resolve_top_level_with`] and the closure-keyed
/// [`resolve_static_top_level`] walk this order and take the first
/// hit, so static and runtime can never disagree on WHICH file a
/// path names — only on HOW they test existence (fs probe vs closure
/// key membership). Joins that fail to resolve contribute no
/// candidate; callers decide the miss.
fn top_level_candidates(
    dir: &GuardedPath,
    top: bool,
    entry_parent: Option<&GuardedPath>,
    path: &str,
) -> Vec<GuardedPath> {
    let mut out = Vec::new();
    if top
        && let Some(eparent) = entry_parent
        && eparent != dir
        && let Ok(candidate) = eparent.join(path)
    {
        out.push(candidate);
    }
    if let Ok(candidate) = dir.join(path) {
        out.push(candidate);
    }
    out
}

fn resolve_top_level_with(
    fs: &dyn WorkspaceFs,
    dir: &GuardedPath,
    top: bool,
    entry_parent: Option<&GuardedPath>,
    fallback: Option<&GuardedPath>,
    path: &str,
) -> DiagnosticResult<GuardedPath> {
    for candidate in top_level_candidates(dir, top, entry_parent, path) {
        if fs.entry_kind(&candidate).is_ok() {
            return Ok(candidate);
        }
    }
    if top
        && let Some(root) = fallback
        // Both sides arrive canonicalized by construction
        // (`guard_path` canonicalizes through the nearest existing
        // ancestor), so a raw prefix check already compares canonical
        // spellings.
        && root != dir
        && !dir.as_path().starts_with(root.as_path())
        && let Ok(candidate) = root.join(path)
        && fs.entry_kind(&candidate).is_ok()
    {
        return Ok(candidate);
    }
    dir.join(path)
        .map_err(|e| import_diag::import_cannot_resolve(path, &e))
}

/// Preview-phase entry point: no entry handle here, so the workspace
/// root is the fallback directly. Nested imports stay
/// importer-relative.
fn dry_run_resolve(
    fs: &dyn WorkspaceFs,
    dir: &GuardedPath,
    path: &str,
    is_top: bool,
) -> DiagnosticResult<GuardedPath> {
    let fallback = workspace_fallback(fs);
    resolve_top_level_with(fs, dir, is_top, None, is_top.then_some(&fallback), path)
}

/// Preview a harvest target: only its top-level nested imports load,
/// mirroring [`import_funcs`].
#[allow(clippy::too_many_arguments)]
fn dry_run_walk_top_imports(
    steps: &[Step],
    file: &str,
    dir: &GuardedPath,
    fs: &dyn WorkspaceFs,
    table: &ModuleTable,
    stack: &mut Vec<String>,
    cache: &mut HashMap<String, Vec<Step>>,
    out: &mut Vec<DryRunStep>,
) -> DiagnosticResult<()> {
    for step in steps {
        // Markers are directives: no listing entry. Single owner
        // (`bare_module_marker`) decides; opaque markers skip too.
        if step.kind.bare_module_marker().is_some() {
            continue;
        }
        match &step.kind {
            StepKind::ImportFile { .. } | StepKind::ImportFuncs { .. } => {
                out.push(DryRunStep {
                    file: file.to_string(),
                    step: step.clone(),
                });
            }
            _ => {}
        }
    }
    for step in steps {
        // Markers record no file. Single owner decides; opaque skip too.
        if step.kind.bare_module_marker().is_some() {
            continue;
        }
        if let StepKind::ImportFile { path, .. } = &step.kind {
            let (key, body, nested_dir) = dry_run_load(fs, dir, path, table, stack, cache)?;
            stack.push(key.clone());
            dry_run_walk(&body, &key, &nested_dir, fs, table, stack, cache, out)?;
            stack.pop();
        }
        if let StepKind::ImportFuncs {
            path,
            func_names,
            type_names,
            ..
        } = &step.kind
            && step.kind.bare_module_marker().is_none()
        {
            match dry_run_load(fs, dir, path, table, stack, cache) {
                Ok((key, body, nested_dir)) => {
                    stack.push(key.clone());
                    dry_run_walk_top_imports(
                        &body,
                        &key,
                        &nested_dir,
                        fs,
                        table,
                        stack,
                        cache,
                        out,
                    )?;
                    stack.pop();
                }
                Err(e) => {
                    let is_host_type_only = func_names.is_empty()
                        && !type_names.is_empty()
                        && table.modules.contains_key(path);
                    if !is_host_type_only {
                        return Err(e);
                    }
                }
            }
        }
    }
    Ok(())
}

/// Recurse into a step's nested bodies so the preview names every step,
/// not just top-level ones. Bodies never introduce imports by themselves;
/// `ImportFile` is handled by the caller.
#[allow(clippy::too_many_arguments)]
fn dry_run_walk_kind(
    kind: &StepKind,
    file: &str,
    dir: &GuardedPath,
    fs: &dyn WorkspaceFs,
    table: &ModuleTable,
    stack: &mut Vec<String>,
    cache: &mut HashMap<String, Vec<Step>>,
    out: &mut Vec<DryRunStep>,
) -> DiagnosticResult<()> {
    for body in child_bodies(kind) {
        dry_run_walk(body, file, dir, fs, table, stack, cache, out)?;
    }
    Ok(())
}

/// Resolve, read, and parse one import target for preview: same loader
/// rules as execution, minus validation and registration.
fn read_and_parse_import(
    fs: &dyn WorkspaceFs,
    resolved: &GuardedPath,
    path: &str,
    table: &ModuleTable,
) -> DiagnosticResult<Vec<Step>> {
    let bytes =
        read_import_bytes(fs, resolved).map_err(|e| import_diag::import_cannot_read(path, &e))?;
    let text = std::str::from_utf8(&bytes).map_err(|e| import_diag::import_bad_utf8(path, &e))?;
    let table = table.clone();
    let mut reserved = super::native::builtin_function_names();
    reserved.extend(table.reserved_base_names());
    oxdock_parser::parse_script_with_modules(text, crate::lower_command, reserved, table)
        .map_err(|e| import_diag::import_parse_failed(path, &e))
}

/// Execute `IMPORT [[F, G FROM "<path>" (AS <ALIAS>)?]]`: load the
/// file, register only the named top-level `FUNC`s (bare, or under the
/// alias), and execute the file's own top-level nested imports so the
/// harvested functions keep their helpers. Nothing else in the file
/// runs: no top-level steps execute, so cherry-picking never triggers
/// side effects.
/// Single owner for harvest validity: every `IMPORT [NAME FROM ...]`
/// request, static or runtime, gates here. Export gate first, then the
/// defined check, with the exact historical messages, so all stages
/// fail identically on the same input. A second copy of either scan
/// anywhere else is piecemealing: route it here instead.
pub(crate) fn gate_harvested_name(
    kind: ExportKind,
    steps: &[Step],
    exports: &Exports,
    name: &str,
    path: &str,
) -> DiagnosticResult<()> {
    let (exported, kind, noun, defined) = match kind {
        ExportKind::Func => (
            &exports.funcs,
            KEYWORD_FUNC,
            "function",
            steps.iter().any(|step| {
                matches!(&step.kind, StepKind::FuncDef { name: def, .. } if def.as_str() == name)
            }),
        ),
        ExportKind::Type => (
            &exports.types,
            KEYWORD_TYPE,
            KEYWORD_TYPE,
            steps.iter().any(|step| {
                matches!(&step.kind, StepKind::TypeAlias { name: alias, .. } if alias.as_str() == name)
            }),
        ),
        // `CONST` harvests do not exist: reads arrive as `ALIAS::NAME`
        // expressions through the forward chase, never as harvest
        // requests. The arm exists so callers never restate the kind
        // split; the export scan still applies if one ever arrives.
        ExportKind::Const => (&exports.consts, KEYWORD_CONST, KEYWORD_CONST, true),
    };
    if !exported.iter().any(|e| e == name) {
        return Err(import_diag::import_missing_export(path, kind, name));
    }
    if !defined {
        return Err(import_diag::import_unknown_member(path, noun, name));
    }
    Ok(())
}

/// Execute `IMPORT [[F, G FROM "<path>" (AS <ALIAS>)?]]`: load the
/// file, register only the named top-level `FUNC`s (bare, or under the
/// alias), and execute the file's own top-level nested imports so the
/// harvested functions keep their helpers. Nothing else in the file
/// runs: no top-level steps execute, so cherry-picking never triggers
/// side effects.
pub(crate) fn import_funcs<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    path: &str,
    alias: Option<&str>,
    func_names: &[String],
    type_names: &[String],
) -> DiagnosticResult<()> {
    // Bare module marker: records `MOD -> host MOD` under the importing
    // unit so host-type resolution gates on scope. Single owner
    // (`is_bare_module_parts`) decides what counts. Opaque markers
    // (unknown hosts for custom tables) are no-ops, never file loads.
    if oxdock_parser::is_bare_module_parts(path, alias, func_names, type_names) {
        if cx.state.module_table.modules.contains_key(path) {
            record_executed_alias_full(cx.state, path, None, Some(path.to_string()), None);
        }
        return Ok(());
    }
    // Host plugin types use the same `IMPORT [TYPE X FROM MOD]` syntax as
    // script types: when the path names a known host module (not a file)
    // and only types are harvested, validate the types resolve as
    // module-owned (`MOD::X`) or globals and return. Host-module
    // entries are qualified-only (no bare persistence), so the import
    // documents the dependency and fails fast on typos. Mixed
    // func+type harvests from host modules stay unsupported: use
    // `IMPORT [MOD]` for host funcs.
    {
        // Entry-first probe shared with expansion: a sibling file named
        // like a host module routes to the file when present.
        let base = import_base(cx.state);
        let stack = cx.state.import_stack.clone();
        let file_exists = top_level_file_exists(cx.state, &base, &stack, path);
        if is_host_type_harvest_site(
            file_exists,
            cx.state.module_table.modules.contains_key(path),
            func_names,
            type_names,
        ) {
            if let Some(missing) = cx.state.type_env.missing_host_harvest(path, type_names) {
                return Err(import_diag::import_unknown_type(path, &missing, None));
            }
            if let Some(alias) = alias {
                // Aliased harvests register the alias for qualified
                // `ALIAS::TYPE` reads. Self-import gating in
                // `imported_host_modules` keeps this from opening
                // bare names.
                record_executed_alias_full(
                    cx.state,
                    alias,
                    None,
                    Some(path.to_string()),
                    Some(type_names.to_vec()),
                );
            } else {
                // Bare harvests persist per name with a qualified
                // spelling target (`MOD::T`): the harvest documents
                // the dependency and opens exactly the named bare
                // types in execution order, mirroring file harvests.
                // Builtins persist nothing: a bare `PIPE` is the
                // builtin tag everywhere, never STD's `Custom`
                // descriptor, so recording would only shadow it.
                // The marker path (`IMPORT [MOD]`) still resolves
                // every module type globally; this record only gates
                // the harvested names lexically.
                let importer = active_unit_key(cx.state);
                for name in type_names {
                    if TypeTag::builtin(name).is_some() {
                        continue;
                    }
                    let target = qualify(path, name);
                    let import = HarvestImport {
                        importer_unit: &importer,
                        name,
                        target: &target,
                        alias: None,
                        path,
                        defining: None,
                        host: Some(path),
                    };
                    insert_imported_type_for_unit(cx.state, &import)?;
                }
            }
            return Ok(());
        }
    }
    let LoadedFile {
        resolved,
        steps,
        exports,
    } = load_import(cx.state, path)?;
    let key = resolved.display();
    if let Some(alias) = alias {
        // Record under the importing unit for the runtime placeholder
        // gate (see `import_file`): zero-function harvests leave no
        // registry keys, so only this record keeps the alias known.
        record_executed_alias(cx.state, alias, Some(key.clone()));
    }
    // Join the import stack like a full import: nested loads need this
    // file on the chain for cycle/depth detection and for
    // importer-relative resolution.
    // Importer for bare-harvest persistence: captured before pushing,
    // so nested work cannot re-attribute it.
    let importer_unit = active_unit_key(cx.state);
    cx.state.import_stack.push(resolved.clone());
    let outcome: DiagnosticResult<()> = (|| {
        let aliases = super::typing::collect_type_aliases(&steps, &cx.state.type_env)?;
        cx.state.set_raw_aliases_for_unit(&key, aliases.clone());
        // Proven once, trusted thereafter: files the static closure
        // pass validated (full nested-import knowledge, same cached
        // body) skip the single-file re-proof, which would only
        // false-positive on nested calls. Unseen files still validate.
        if !cx.state.validated_modules.contains(&key) {
            super::static_check::validate_import_body_types(&steps, cx.state, &key)
                .map_err(|e| import_diag::import_failed_validation(path, e))?;
        }
        // Stateful harvests are rejected: the file body never runs, so
        // there is no initialized state for them to observe. Import the
        // file to share its module instead.
        if let Some(offender) =
            super::static_check::harvest_touches_module(cx.state, &key, &steps, func_names)
                .map_err(|e| import_diag::import_failed_validation(path, e))?
        {
            return Err(import_diag::import_stateful_harvest(path, &offender));
        }
        // Single lexical top-level pass: each live `depth == 0` import
        // runs once through the single executor below (the harvested
        // file's own `TYPE` harvests persist under its defining key via
        // `import_funcs`/`import_file`, so harvested `FUNC`s resolve
        // their declared dependencies) with the harvested file on the
        // context stack, so unit attribution matches the static pass
        // and `unit_alias_targets(&key)` is populated when
        // `resolve_script_params` runs. Harvested FUNCs referencing
        // host/file types via nested imports resolve instead of
        // failing unknown. Ambient isolation: the caller's
        // block/function scope and live call frames are parked so the
        // harvested file's own top-level imports always land in its
        // unit-top maps, never in a caller block frame that a later
        // call floor would hide. Block-nested imports run when their
        // block executes at init (with correct scopes), dead guards
        // never run. Single owner (`pre_pass_live`) shared with
        // `resolve_own_type_harvests_inner`, evaluated against the
        // isolated seed envs (never caller ambient).
        cx.state.module_stack.push(Some(key.clone()));
        let saved_scope = std::mem::take(&mut cx.state.scope_stack);
        let saved_calls = std::mem::take(&mut cx.state.call_alias_frames);
        let saved_alias_frames = std::mem::take(&mut cx.state.scope_alias_frames);
        let saved_harvest_frames = std::mem::take(&mut cx.state.scope_harvest_frames);
        let saved_init_depths = std::mem::take(&mut cx.state.init_scope_depths);
        let mut nested_cause: Option<oxdock_diagnostics::Diagnostic> = None;
        let mut depth: usize = 0;
        for step in &steps {
            depth = depth.saturating_add(step.scope_enter);
            if depth == 0 && pre_pass_live(cx, step) {
                match &step.kind {
                    StepKind::ImportFile { path, alias } => {
                        if let Err(e) = import_file(cx, path, alias) {
                            nested_cause = Some(e);
                            break;
                        }
                    }
                    StepKind::ImportFuncs {
                        path,
                        alias,
                        func_names,
                        type_names: nested_types,
                    } => {
                        if let Err(e) =
                            import_funcs(cx, path, alias.as_deref(), func_names, nested_types)
                        {
                            nested_cause = Some(e);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            depth = depth.saturating_sub(step.scope_exit);
            if nested_cause.is_some() {
                break;
            }
        }
        cx.state.scope_stack = saved_scope;
        cx.state.call_alias_frames = saved_calls;
        cx.state.scope_alias_frames = saved_alias_frames;
        cx.state.scope_harvest_frames = saved_harvest_frames;
        cx.state.init_scope_depths = saved_init_depths;
        let _ = cx.state.module_stack.pop();
        if let Some(e) = nested_cause {
            return Err(e);
        }
        for name in func_names {
            // Harvest validity lives in `gate_harvested_name` (single
            // owner): unexported means private, undefined means no such
            // function. Both fail here, before anything registers.
            gate_harvested_name(ExportKind::Func, &steps, &exports, name, path)?;
            let Some(def) = steps.iter().find_map(|step| match &step.kind {
                StepKind::FuncDef {
                    name: def_name,
                    params,
                    return_type,
                    is_async,
                    body,
                    ..
                } if def_name == name => {
                    Some((params.clone(), return_type.clone(), *is_async, body.clone()))
                }
                _ => None,
            }) else {
                // Gated above: the scan already proved the def exists.
                // This preserves loud failure without restating it.
                return Err(import_diag::import_unknown_function(path, name));
            };
            let resolved_params =
                super::native::resolve_script_params_for_unit(cx.state, &key, name, &def.0)?;
            let return_tag = cx.state.resolve_tag_for_unit(&key, &def.1)?;
            cx.state
                .check_return_tag(&format!("function `{name}` returns"), &return_tag)?;
            // Owner-tagged with the module: calls resolve names against
            // the shared store. Re-imports skip already-registered
            // names, so shared views stay idempotent. The guard reads
            // the canonical file key, never the importer alias.
            match alias {
                Some(_) => {
                    let canonical = super::native::file_func_key(&key, name);
                    if cx.state.functions.get(&canonical).is_none() {
                        cx.state.functions.define_file_func(
                            name,
                            &resolved_params,
                            return_tag.clone(),
                            &def.1,
                            def.2,
                            &def.3,
                            &key,
                        )?;
                    }
                }
                None => {
                    if cx.state.functions.get(name).is_none() {
                        cx.state.functions.define_script(
                            name,
                            &resolved_params,
                            return_tag.clone(),
                            &def.1,
                            def.2,
                            &def.3,
                            Some(&key),
                            None,
                        )?;
                    }
                    // Harvest visibility per importing unit (#322):
                    // record the defining file so calls resolve through
                    // the harvest map, surviving init pops that evict
                    // scope frames. Last harvest wins, mirroring the
                    // registry slot it replaces for lookup.
                    let unit = active_unit_key(cx.state);
                    cx.state
                        .harvest_map
                        .insert((unit, name.clone()), key.clone());
                }
            }
        }
        // Explicit TYPE harvests: gate against `EXPORT TYPE`, then
        // persist bare (plus qualified when aliased, exactly like
        // funcs) with collision checks. Harvesting an unexported type
        // fails here, before anything registers.
        {
            let file_aliases = super::typing::collect_type_aliases(&steps, &cx.state.type_env)?;
            for name in type_names {
                // Same single owner as funcs above: gate first, persist
                // after. The alias fetch below cannot miss (gated), but
                // keeps loud failure instead of restating the scan.
                gate_harvested_name(ExportKind::Type, &steps, &exports, name, path)?;
                let Some(target) = file_aliases.get(name) else {
                    return Err(import_diag::import_unknown_type(path, name, None));
                };
                let import = HarvestImport {
                    importer_unit: &importer_unit,
                    name,
                    target,
                    alias,
                    path,
                    defining: Some(&key),
                    host: None,
                };
                insert_imported_type_for_unit(cx.state, &import)?;
            }
        }
        // Jail setup for harvested FUNCs (#322): the file body never
        // ran on this path, so a module top-level `WORKSPACE` or
        // `WORKDIR` would be dropped and harvested FUNCs would serve
        // from the snapshot default instead of the module jail.
        // Ensuring init when the top-level sets a jail gives harvests
        // the exact jail whole-file imports observe; cached inits
        // return without re-running. Modules without a top-level jail
        // skip init entirely, so pure harvests stay side-effect free
        // (see `file_import_from_bare_harvest_skips_body`). Stateful
        // harvests already failed above, so only pure names reach
        // their jail.
        if module_top_level_sets_jail(&steps) {
            ensure_module_init(cx, &key, &resolved, &steps, path)?;
        }
        Ok(())
    })();
    // import_funcs pushes no scope (nothing executes), so only the
    // import stack unwinds here. Per-unit raw maps isolate by
    // construction: the file's defs live under its own key and bare
    // harvests under the importer, so no save/restore is needed.
    let _ = cx.state.import_stack.pop();
    outcome
}

/// Insert one harvested or whole-file type into the importer's map (bare
/// global, like host types). Same target re-imports idempotently;
/// differing targets fail. Qualified `ALIAS::TYPE` spellings stay
/// future work: whole-file func views namespace, but types merge
/// globally so `LET $x: PERSON` works after any import.
/// Persist one harvested or exported type under the importer's roof.
/// Unaliased harvests land bare (explicit global request, collision
/// checked); anything imported `AS C` persists only as `C::NAME`,
/// mirroring func views, so no file ever leaks bare names into its
/// importer. Same target re-imports are idempotent, differing targets
/// fail naming both files.
/// Collision-checked unit-top persistence for one harvested or
/// exported type: same target re-imports idempotently, differing
/// targets fail naming both files. Single owner for the unit-top
/// write, so scoped routing and file-own persistence share it.
/// Shape-aware: same raw spelling with different resolved shapes
/// (`LIST<INNER>` with private incompatible `INNER`s) collides via
/// the single shape owner (`tags_equal`), never passes as
/// idempotent. `new_tag` is the resolved shape in the defining
/// file's namespace (or host table); `None` when unavailable
/// (builtin or lazy path) falls back to raw comparison.
/// One bare-harvest write: everything the collision check and the
/// unit-top persist need, bundled so the arity stays small. `key`
/// is the importer-local binding (`NAME` or `ALIAS::NAME`);
/// `target` the source spelling; `defining`/`host` locate the
/// defining-namespace shape; `path`/`name` render collisions.
pub(crate) struct HarvestRecord<'a> {
    pub(crate) importer_unit: &'a str,
    pub(crate) key: &'a str,
    pub(crate) target: &'a str,
    pub(crate) name: &'a str,
    pub(crate) path: &'a str,
    pub(crate) defining: Option<&'a str>,
    pub(crate) host: Option<&'a str>,
}

/// One bare-harvest import before key resolution: `alias` still
/// unresolved (`None` for bare, `Some` for `AS ALIAS`). Lowers to
/// [`HarvestRecord`] via [`HarvestImport::record`].
pub(crate) struct HarvestImport<'a> {
    pub(crate) importer_unit: &'a str,
    pub(crate) name: &'a str,
    pub(crate) target: &'a str,
    pub(crate) alias: Option<&'a str>,
    pub(crate) path: &'a str,
    pub(crate) defining: Option<&'a str>,
    pub(crate) host: Option<&'a str>,
}

impl<'a> HarvestImport<'a> {
    pub(crate) fn record(&self, key: &'a str) -> HarvestRecord<'a> {
        HarvestRecord {
            importer_unit: self.importer_unit,
            key,
            target: self.target,
            name: self.name,
            path: self.path,
            defining: self.defining,
            host: self.host,
        }
    }
}

/// Single owner for harvest collision: same raw re-imports compare by
/// shape (identical or unknown stays idempotent, distinct collides);
/// different raws with the same resolved shape stay idempotent, else
/// collide. Both unit-top and scoped writes funnel here so the rule
/// cannot drift between them.
fn collide_harvest(
    existing_raw: &str,
    existing_shape: Option<&TypeTag>,
    new_raw: &str,
    new_tag: Option<&TypeTag>,
    fallback_equal: impl FnOnce(&str, &str) -> bool,
    path: &str,
    name: &str,
) -> DiagnosticResult<()> {
    if existing_raw == new_raw {
        if let (Some(existing_tag), Some(new)) = (existing_shape, new_tag) {
            if super::typing::tags_equal(existing_tag, new) {
                return Ok(());
            }
            return Err(import_diag::import_type_collision(
                path,
                name,
                existing_raw,
                new_raw,
            ));
        }
        return Ok(());
    }
    if let (Some(existing_tag), Some(new)) = (existing_shape, new_tag) {
        if super::typing::tags_equal(existing_tag, new) {
            return Ok(());
        }
        return Err(import_diag::import_type_collision(
            path,
            name,
            existing_raw,
            new_raw,
        ));
    }
    if fallback_equal(existing_raw, new_raw) {
        return Ok(());
    }
    Err(import_diag::import_type_collision(
        path,
        name,
        existing_raw,
        new_raw,
    ))
}

fn harvest_shape_collision<P: ProcessManager>(
    state: &ExecState<P>,
    record: &HarvestRecord<'_>,
    existing_raw: &str,
    existing_shape: Option<&TypeTag>,
    new_tag: Option<&TypeTag>,
) -> DiagnosticResult<()> {
    let HarvestRecord {
        target: new_raw,
        name,
        path,
        importer_unit,
        ..
    } = record;
    let fallback = |a: &str, b: &str| {
        state
            .resolve_tag_for_unit(importer_unit, a)
            .ok()
            .zip(state.resolve_tag_for_unit(importer_unit, b).ok())
            .is_some_and(|(x, y)| super::typing::tags_equal(&x, &y))
    };
    collide_harvest(
        existing_raw,
        existing_shape,
        new_raw,
        new_tag,
        fallback,
        path,
        name,
    )
}

/// Resolved harvest shape in the defining namespace: file harvests
/// read `type_registry.units[defining][name]` (already resolved in
/// the defining file's scope, so private `INNER`s compare
/// correctly); host harvests read the host table. Builtins and
/// unknown names yield `None` (callers fall back to raw). Single
/// owner for defining-namespace shape fetches, so unit-top and
/// scoped paths cannot drift.
fn harvest_new_tag<P: ProcessManager>(
    state: &ExecState<P>,
    defining: Option<&str>,
    host: Option<&str>,
    name: &str,
) -> Option<TypeTag> {
    if TypeTag::builtin(name).is_some() {
        return None;
    }
    if let Some(host) = host {
        return state.type_env.host_module_tag(host, name);
    }
    if let Some(defining) = defining {
        if let Some(tag) = state
            .type_env
            .type_registry
            .units
            .get(defining)
            .and_then(|m| m.get(name))
            .cloned()
        {
            return Some(tag);
        }
        // Lazy path (units not yet built): resolve in the defining
        // unit's namespace via live targets; still defining-scoped,
        // never the importer.
        return state.resolve_tag_for_unit(defining, name).ok();
    }
    None
}
fn insert_imported_type_unit_top<P: ProcessManager>(
    state: &mut ExecState<P>,
    record: &HarvestRecord<'_>,
) -> DiagnosticResult<()> {
    let new_tag = harvest_new_tag(state, record.defining, record.host, record.name);
    let key = HarvestKey(record.key.to_string());
    if let Some(existing_entry) = state
        .unit_top_harvests
        .get(record.importer_unit)
        .and_then(|m| m.get(&key))
    {
        let existing = existing_entry.raw.0.clone();
        let existing_shape = existing_entry.shape.clone();
        harvest_shape_collision(
            state,
            record,
            &existing,
            existing_shape.as_ref(),
            new_tag.as_ref(),
        )?;
    } else {
        let entry = HarvestEntry {
            raw: RawTarget(record.target.to_string()),
            shape: new_tag.clone(),
            from_host: record.host.is_some(),
        };
        state
            .unit_top_harvests
            .entry(record.importer_unit.to_string())
            .or_default()
            .insert(key.clone(), entry);
    }
    Ok(())
}

pub(crate) fn insert_imported_type_for_unit<P: ProcessManager>(
    state: &mut ExecState<P>,
    import: &HarvestImport<'_>,
) -> DiagnosticResult<()> {
    let key = match import.alias {
        Some(alias) => qualify(alias, import.name),
        None => import.name.to_string(),
    };
    let new_tag = harvest_new_tag(state, import.defining, import.host, import.name);
    // Scope routing mirrors `record_executed_alias_full` minus the
    // call-frame layer: an import executed inside a block (or a
    // function body) records into the innermost scope harvest frame
    // for its unit and depth, unwinding on scope exit, while entry
    // and module-init top levels persist in the unit-top raw map.
    // Harvest visibility needs no callee floor: every live scope
    // frame is an ancestor of the read, matching the static walk's
    // block overlays, so one rule covers aliases and harvests alike
    // on scope versus unit-top.
    let depth = state.scope_stack.len();
    if !state.scope_stack.is_empty() && !state.init_scope_depths.contains(&depth) {
        // Unit-top harvests (not locals) collide here: same key in
        // `unit_top_harvests` runs the shape check, then stays
        // idempotent without creating a scope frame.
        if let Some(existing_entry) = state
            .unit_top_harvests
            .get(import.importer_unit)
            .and_then(|m| m.get(&HarvestKey(key.clone())))
        {
            let existing = existing_entry.raw.0.clone();
            let existing_shape = existing_entry.shape.clone();
            harvest_shape_collision(
                state,
                &import.record(&key),
                &existing,
                existing_shape.as_ref(),
                new_tag.as_ref(),
            )?;
            return Ok(());
        }
        // Caller block frames below the live call floor stay hidden
        // from this callee: only scan frames at or above the floor
        // so a hidden caller harvest neither shadows nor collides.
        // Same-shape spellings stay idempotent via the shared owner.
        let live_floor = call_frame_targets_and_floor(state, import.importer_unit).1;
        let lookup_key = HarvestKey(key.clone());
        for frame in &state.scope_harvest_frames {
            if frame.unit == import.importer_unit
                && frame.depth >= live_floor
                && let Some(existing) = frame.entries.get(&lookup_key)
            {
                let existing_raw = existing.raw.0.clone();
                let existing_shape = existing.shape.clone();
                let fallback = |a: &str, b: &str| {
                    state
                        .resolve_tag_for_unit(import.importer_unit, a)
                        .ok()
                        .zip(state.resolve_tag_for_unit(import.importer_unit, b).ok())
                        .is_some_and(|(x, y)| super::typing::tags_equal(&x, &y))
                };
                collide_harvest(
                    &existing_raw,
                    existing_shape.as_ref(),
                    import.target,
                    new_tag.as_ref(),
                    fallback,
                    import.path,
                    import.name,
                )?;
                return Ok(());
            }
        }
        if let Some(frame) = state
            .scope_harvest_frames
            .iter_mut()
            .rev()
            .find(|frame| frame.depth == depth && frame.unit == import.importer_unit)
        {
            frame.entries.insert(
                HarvestKey(key.clone()),
                HarvestEntry {
                    raw: RawTarget(import.target.to_string()),
                    shape: new_tag,
                    from_host: import.host.is_some(),
                },
            );
        } else {
            let mut entries = HashMap::new();
            entries.insert(
                HarvestKey(key.clone()),
                HarvestEntry {
                    raw: RawTarget(import.target.to_string()),
                    shape: new_tag,
                    from_host: import.host.is_some(),
                },
            );
            state.scope_harvest_frames.push(ScopeHarvestFrame {
                depth,
                unit: import.importer_unit.to_string(),
                entries,
            });
        }
        return Ok(());
    }
    insert_imported_type_unit_top(state, &import.record(&key))
}

pub(crate) fn insert_imported_type<P: ProcessManager>(
    state: &mut ExecState<P>,
    name: &str,
    target: &str,
    alias: Option<&str>,
    path: &str,
    defining: Option<&str>,
    host: Option<&str>,
) -> DiagnosticResult<()> {
    let importer = active_unit_key(state);
    let import = HarvestImport {
        importer_unit: &importer,
        name,
        target,
        alias,
        path,
        defining,
        host,
    };
    insert_imported_type_for_unit(state, &import)
}
/// Execute `IMPORT ["<path>" AS <ALIAS>]`: initialize the module on
/// first import (executing its body once and draining its top-level
/// `LET`s into the shared store), then register its `EXPORT`ed
/// `FUNC`s as views under the alias. Later imports of the same file
/// skip execution and reuse the initialized module, binding the
/// cached `RETURN` value for `LET`-capture. Returns the init body's
/// `RETURN` value (`""` on fallthrough).
/// Resolve a file's own top-level TYPE harvests into the global
/// type directory (EXPORT-gated, collision-checked). Lets a file's
/// declared dependencies satisfy its own signatures and bodies
/// without every importer repeating them. Mirrors the `import_funcs`
/// harvest path; harvested funcs and nested execution still happen
/// later. Idempotent (same target) so validation, persistence, and
/// re-import points can all share it. Pushes the file while resolving
/// so nested paths join importer-relative, exactly like execution.
fn resolve_own_type_harvests<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    steps: &[Step],
    resolved: &GuardedPath,
) -> DiagnosticResult<()> {
    let pushed = if cx.state.import_stack.iter().any(|p| p == resolved) {
        false
    } else {
        cx.state.import_stack.push(resolved.clone());
        true
    };
    // Owner for own-harvest persistence: the file itself, never the
    // active importer. Bare harvests land in the file's own raw map.
    let owner = resolved.display();
    let outcome = resolve_own_type_harvests_inner(cx, steps, &owner);
    if pushed {
        let _ = cx.state.import_stack.pop();
    }
    outcome
}

fn resolve_own_type_harvests_inner<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    steps: &[Step],
    owner_unit: &str,
) -> DiagnosticResult<()> {
    // Lexical top-level pass: block-nested imports run when their
    // block executes at init (with correct scopes), never here.
    // Dead platform guards never execute anywhere, and guards false
    // against the live envs are skipped exactly like execution
    // (`guard_option_allows` in `steps.rs`) so the pre-pass cannot
    // record what init will never run. Depth rides on the flat
    // scope markers, so only `depth == 0` records. The nested-import
    // loop in `import_funcs` shares the `pre_pass_live` gate below.
    let mut depth: usize = 0;
    for step in steps {
        depth = depth.saturating_add(step.scope_enter);
        if depth == 0
            && pre_pass_live(cx, step)
            && let StepKind::ImportFuncs {
                path: harvest_path,
                alias: harvest_alias,
                func_names: harvest_funcs,
                type_names: harvest_types,
            } = &step.kind
        {
            record_own_harvest_import(
                cx,
                owner_unit,
                harvest_path,
                harvest_alias.as_deref(),
                harvest_funcs,
                harvest_types,
            )?;
        }
        depth = depth.saturating_sub(step.scope_exit);
    }
    Ok(())
}

/// Pre-pass liveness gate shared by `resolve_own_type_harvests_inner`
/// and the nested-import loop in `import_funcs`: statically dead
/// guards (`[os:windows]` off-host) never execute, and guards false
/// against the target module's isolated seed envs skip exactly like
/// init execution does (`ensure_module_init` resets to the seed before
/// running the body, so caller ambient never flows in).
/// Single owner so the pre-pass cannot record what init will never
/// run, and caller `envs` can never leak into the harvested file's
/// decisions.
fn pre_pass_live<P: ProcessManager>(cx: &StepCtx<'_, P>, step: &Step) -> bool {
    !step
        .guard
        .as_ref()
        .is_some_and(|guard| !oxdock_parser::guard_satisfiable(guard))
        && oxdock_parser::guard_option_allows(step.guard.as_ref(), &cx.state.seed)
}

/// One file's own harvest import: bare markers, host harvests, and
/// file harvests persist unit-top for the defining file. Single
/// owner for the record path; the lexical loop above owns position.
fn record_own_harvest_import<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    owner_unit: &str,
    harvest_path: &str,
    harvest_alias: Option<&str>,
    harvest_funcs: &[String],
    harvest_types: &[String],
) -> DiagnosticResult<()> {
    // A file's own bare module markers (`IMPORT [MOD]`) are its
    // permanent host deps too: record `MOD -> host MOD` unit-top
    // for the defining file so harvested FUNCs resolve host types
    // at call time. Opaque markers are no-ops. Single owner
    // (`is_bare_module_parts`) for the shape.
    if oxdock_parser::is_bare_module_parts(
        harvest_path,
        harvest_alias,
        harvest_funcs,
        harvest_types,
    ) {
        if cx.state.module_table.modules.contains_key(harvest_path) {
            let targets = cx
                .state
                .executed_alias_targets
                .entry(owner_unit.to_string())
                .or_default();
            push_alias_target(
                targets,
                harvest_path,
                None,
                Some(harvest_path.to_string()),
                None,
            );
        }
        return Ok(());
    }
    if harvest_types.is_empty() {
        return Ok(());
    }
    {
        let base = import_base(cx.state);
        let stack = cx.state.import_stack.clone();
        let file_exists = top_level_file_exists(cx.state, &base, &stack, harvest_path);
        if is_host_type_harvest_site(
            file_exists,
            cx.state.module_table.modules.contains_key(harvest_path),
            harvest_funcs,
            harvest_types,
        ) {
            if let Some(missing) = cx
                .state
                .type_env
                .missing_host_harvest(harvest_path, harvest_types)
            {
                return Err(import_diag::import_unknown_type(
                    harvest_path,
                    &missing,
                    None,
                ));
            }
            // A file's own host harvests are its permanent
            // dependencies too: aliased harvests record the alias
            // unit-top for the defining file; bare (non-builtin)
            // names persist unit-top so harvested FUNCs resolve at
            // call time. Builtins persist nothing.
            if let Some(alias) = harvest_alias {
                let targets = cx
                    .state
                    .executed_alias_targets
                    .entry(owner_unit.to_string())
                    .or_default();
                push_alias_target(
                    targets,
                    alias,
                    None,
                    Some(harvest_path.to_string()),
                    Some(harvest_types.to_vec()),
                );
                return Ok(());
            }
            for name in harvest_types {
                if TypeTag::builtin(name).is_some() {
                    continue;
                }
                let target = qualify(harvest_path, name);
                let record = HarvestRecord {
                    importer_unit: owner_unit,
                    key: name,
                    target: &target,
                    name,
                    path: harvest_path,
                    defining: None,
                    host: Some(harvest_path),
                };
                insert_imported_type_unit_top(cx.state, &record)?;
            }
            return Ok(());
        }
    }
    let harvested = load_import(cx.state, harvest_path)?;
    let file_aliases = super::typing::collect_type_aliases(&harvested.steps, &cx.state.type_env)?;
    for name in harvest_types {
        // Same single owner as `import_funcs`: gate first, persist
        // after. The fetch below cannot miss (gated), but keeps loud
        // failure instead of restating the scan.
        gate_harvested_name(
            ExportKind::Type,
            &harvested.steps,
            &harvested.exports,
            name,
            harvest_path,
        )?;
        let Some(target) = file_aliases.get(name) else {
            return Err(import_diag::import_unknown_type(harvest_path, name, None));
        };
        // A file's own harvests are its permanent dependencies:
        // they persist unit-top for the defining file no matter
        // which scope triggered the import, so later calls serve
        // from them after the importer's blocks unwind. The
        // importer's own harvests (in `import_funcs`) scope
        // instead, unwinding with their block. Defining-namespace
        // shapes ride alongside so same-spelling/different-shape
        // private types collide.
        let defining_key = harvested.resolved.display();
        let key = match harvest_alias {
            Some(alias) => qualify(alias, name),
            None => name.to_string(),
        };
        let record = HarvestRecord {
            importer_unit: owner_unit,
            key: &key,
            target,
            name,
            path: harvest_path,
            defining: Some(&defining_key),
            host: None,
        };
        insert_imported_type_unit_top(cx.state, &record)?;
    }
    Ok(())
}

/// Whether a module top-level establishes its own jail (#322): a
/// direct top-level `WORKSPACE` or `WORKDIR` step, whether or not
/// guard-gated. Block scopes (`IF`, `FOR`, `WHILE`, `SWITCH`,
/// `ISOLATED`, `TIMEOUT`) unwind `WORKSPACE` and `WORKDIR` on exit
/// and can never establish a module jail, so nested bodies never
/// count. Nested `FUNC` bodies never count: they run in their own
/// call jail, never the init flow. Single owner for the harvest
/// init-requirement gate, so the classifier can never disagree with
/// the init it triggers.
fn module_top_level_sets_jail(steps: &[Step]) -> bool {
    steps.iter().any(|step| step_sets_jail(&step.kind))
}

/// One step's contribution to [`module_top_level_sets_jail`]: only
/// direct top-level jail setters count. Block-nested setters unwind
/// on block exit and nested `FUNC` bodies run in their own call
/// jail, so neither can establish the module jail.
fn step_sets_jail(kind: &StepKind) -> bool {
    matches!(kind, StepKind::Workspace(_) | StepKind::Workdir(_))
}

/// Run a module top-level init body once per file (#322): the jail
/// the module FUNCs restore on every call. Shared by full imports
/// and harvests so both observe the same module context: a harvest
/// that skipped init would serve its FUNCs from the snapshot root
/// instead of the module top-level `WORKSPACE`/`WORKDIR`. Cached
/// inits return the stored value without re-running. The caller
/// holds no stack entry; this pushes `resolved` for the run and pops
/// it after, restoring every swapped scope on all paths.
fn ensure_module_init<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    key: &str,
    resolved: &GuardedPath,
    steps: &[Step],
    path: &str,
) -> DiagnosticResult<Value> {
    // Cached init: every alias shares the first run's state and
    // `RETURN`. Nothing pushed below, so unwinds stay balanced.
    if let Some(init) = cx
        .state
        .modules
        .get(key)
        .and_then(|record| record.init.as_ref())
    {
        return Ok(init.return_value.clone());
    }
    // The init body observes nothing of the importer: the whole
    // variable stack swaps for a fresh one, exactly like a
    // module-owned call, and restores after the scope pops. The
    // workspace, cwd, and env reset to the snapshot jail and seed
    // first, so the init top-level establishes the module own
    // context from a fixed default, never caller ambient (#322).
    let saved_vars = std::mem::take(&mut cx.state.var_scopes);
    let saved_consts = std::mem::take(&mut cx.state.const_scopes);
    let saved_isolated = std::mem::take(&mut cx.state.isolated_stack);
    let outcome: DiagnosticResult<Value> = (|| {
        let aliases = super::typing::collect_type_aliases(steps, &cx.state.type_env)?;
        cx.state.set_raw_aliases_for_unit(key, aliases);
        cx.state.import_stack.push(resolved.clone());
        // Mark the isolation scope as a module top level (not a
        // lexical block): the init body's own direct imports land on
        // the unit-top map like the entry's, while nested blocks
        // still unwind through scope frames. Removed with the scope
        // below on every path.
        cx.state
            .init_scope_depths
            .push(cx.state.scope_stack.len() + 1);
        cx.state.push_scope();
        // Frame floor for the nested walk (#322): the init body's
        // own frames start here. Popped with the scope below on
        // every path.
        cx.state
            .func_floors
            .push(cx.state.functions.scope_depth().saturating_sub(1));
        // Definition-site jails seal only at file top-level
        // (`call_depth == 0`): a module first imported inside a `FUNC`
        // body would otherwise run its init with `call_depth >= 1`
        // and silently drop every `def_jail`. Reset across init so
        // top-level `FUNC`s seal their site no matter the importer.
        // Balanced calls inside the body increment from zero and
        // restore to zero before the outer depth returns.
        let saved_call_depth = cx.state.call_depth;
        cx.state.call_depth = 0;
        // Executed `INHERIT_ENV` keys accumulate here as they run,
        // drained into `ModuleInit::inherit_names` after execution.
        cx.state.init_inherit_stack.push(Vec::new());
        // Fixed default jail for the module top-level (#322): the
        // snapshot root with the seed env. Caller workspace, cwd,
        // env, and isolated scrubs never flow into init. The init
        // body own WORKSPACE, WORKDIR, and ENV statements then build
        // the module context its FUNCs restore on every call.
        cx.state.fs.switch_to_snapshot();
        cx.state.cwd = cx.state.fs.root().clone();
        cx.state.envs = std::sync::Arc::new((*cx.state.seed).clone());
        cx.state.isolated_stack = Vec::new();
        // Baseline for the call-time env delta: the seed. Every init
        // contribution counts, importer values cannot appear by
        // construction since the live env already reset above.
        let env_before: std::collections::HashMap<String, String> = (*cx.state.seed).clone();
        // The init body runs with its module on the context stack so
        // nested definitions owner-tag correctly; lexical reads still
        // resolve through the pushed frames first.
        cx.state.module_stack.push(Some(key.to_string()));
        let flow = execute_steps(
            cx.state,
            cx.process,
            steps,
            cx.stdin.clone(),
            false,
            cx.out.clone(),
            cx.err.clone(),
            cx.out_pipe.clone(),
            cx.stdin_pipe.clone(),
            false,
        );
        // Unwind the module context on every path: nested definitions
        // below already owner-tagged while it was up. Restore the
        // caller call depth and drain executed `INHERIT_ENV` keys
        // before propagating errors, so failures never leak init
        // state into the importer.
        let _ = cx.state.module_stack.pop();
        let inherit_names = cx.state.init_inherit_stack.pop().unwrap_or_default();
        cx.state.call_depth = saved_call_depth;
        let flow = flow?;
        // Drain the init frame's top-level bindings into the shared
        // store before the scope pops: this is the module's global
        // state, visible to every module-owned function and alias.
        // Capture the init-final jail alongside: the workspace
        // selection and cwd the top-level left behind become the
        // module default its FUNCs restore on entry (#322). The pop
        // below restores the importer afterwards.
        let drained = std::mem::take(
            cx.state
                .var_scopes
                .last_mut()
                .expect("import pushed exactly one var scope"),
        );
        let drained_consts = std::mem::take(
            cx.state
                .const_scopes
                .last_mut()
                .expect("import pushed exactly one const scope"),
        );
        // Capture the init-final jail alongside: the workspace
        // selection and cwd as the top-level left them. Def-carrying
        // calls restore their own definition-site jail instead; this
        // final state serves materialized defs that never executed.
        // The pop below restores the importer afterwards.
        let init_selection = cx.state.fs.selection();
        let init_cwd = cx.state.cwd.clone();
        let value = match flow {
            Flow::Done => Value::string(String::new()),
            Flow::Return { value, .. } => value,
            Flow::Break { idx } => {
                return Err(import_diag::import_flow_crosses_boundary(
                    KEYWORD_BREAK,
                    idx + 1,
                    path,
                ));
            }
            Flow::Continue { idx } => {
                return Err(import_diag::import_flow_crosses_boundary(
                    KEYWORD_CONTINUE,
                    idx + 1,
                    path,
                ));
            }
        };
        let record = cx.state.modules.entry(key.to_string()).or_default();
        // Module call-time env (#115): the session seed plus this
        // init's own contributions. Comparing against the seed keeps
        // importer-established values out, so module functions never
        // inherit caller context. Removals (e.g. `INHERIT_ENV` of a
        // removed name) drop seed rows too. A re-inherit of an
        // already-present value leaves no delta, so `INHERIT_ENV`
        // names are additionally recorded for per-call
        // re-establishment from the host.
        let after = cx.state.envs.clone();
        let mut module_env = (*cx.state.seed).clone();
        for (name, value) in after.iter() {
            if env_before.get(name) != Some(value) {
                module_env.insert(name.clone(), value.clone());
            }
        }
        for name in env_before.keys() {
            if !after.contains_key(name) {
                module_env.remove(name);
            }
        }
        // `inherit_names` were recorded as `INHERIT_ENV` steps actually
        // executed (see `handlers::inherit_env`); no post-hoc guard
        // re-evaluation against final envs, so later `ENV` mutations
        // cannot rewrite which names ran.
        record.init = Some(super::state::ModuleInit {
            vars: drained,
            const_vars: drained_consts,
            return_value: value.clone(),
            envs: module_env,
            inherit_names,
            selection: init_selection,
            cwd: init_cwd,
        });
        Ok(value)
    })();
    let pop_res = cx.state.pop_scope();
    let _ = cx.state.func_floors.pop();
    let init_depth = cx.state.scope_stack.len() + 1;
    cx.state
        .init_scope_depths
        .retain(|depth| *depth != init_depth);
    cx.state.var_scopes = saved_vars;
    cx.state.const_scopes = saved_consts;
    cx.state.isolated_stack = saved_isolated;
    let _ = cx.state.import_stack.pop();
    // Per-unit raw maps isolate by construction: no alias restore.
    match (outcome, pop_res) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(e), _) => Err(e),
        (Ok(_), Err(e)) => Err(e),
    }
}

pub(crate) fn import_file<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    path: &str,
    alias: &str,
) -> DiagnosticResult<Value> {
    let LoadedFile {
        resolved,
        steps,
        exports,
    } = load_import(cx.state, path)?;
    let key = resolved.display();
    // Record under the importing unit for the runtime placeholder gate:
    // zero-function imports leave no registry keys, so only this record
    // keeps the alias known (mirrors static `imported_aliases`).
    record_executed_alias(cx.state, alias, Some(key.clone()));
    // Per-unit raw aliases isolate by construction: the file's defs live
    // under its own key, exports persist under the importer, so no
    // save/restore crosses the boundary.
    // Phase 1 (no pushes): record aliases, validate, init, register views.
    // Init runs before view registration so exported `FUNC` signatures
    // referencing host types (`TEST::TAG`) or the file's own harvested
    // bare types resolve against the populated `executed_alias_targets`
    // and `unit_top_harvests`. Cached re-imports reuse the populated
    // maps and skip execution. Runs on every import so new aliases
    // attach and bodies re-check.
    let aliases = super::typing::collect_type_aliases(&steps, &cx.state.type_env)?;
    cx.state.set_raw_aliases_for_unit(&key, aliases.clone());
    // Entry parity: statically validate the imported body before its
    // first step runs. Nested imports validate when their own IMPORT
    // steps execute.
    // Proven once, trusted thereafter: files the static closure
    // pass validated (full nested-import knowledge, same cached
    // body) skip the single-file re-proof, which would only
    // false-positive on nested calls. Unseen files still validate.
    if !cx.state.validated_modules.contains(&key) {
        super::static_check::validate_import_body_types(&steps, cx.state, &key)
            .map_err(|e| import_diag::import_failed_validation(path, e))?;
    }
    // Initialized modules skip execution: every alias shares the
    // first init's state and `RETURN`. Nothing pushed below, so the
    // outer unwinds stay balanced.
    let cached_value: Option<Value> = cx
        .state
        .modules
        .get(&key)
        .and_then(|record| record.init.as_ref())
        .map(|init| init.return_value.clone());
    let init_value: Value = if let Some(value) = cached_value {
        value
    } else {
        // Phase 2 (init): runs once per file. Shared with harvests so
        // both observe the same module jail (see `ensure_module_init`).
        let outcome = ensure_module_init(cx, &key, &resolved, &steps, path);
        // Re-apply the file's own harvests after the init restore: the
        // restore drops everything but exports, while harvested funcs
        // persist through the registry. Types persist like funcs do, so
        // the file's bodies resolve at call time exactly as validated.
        if outcome.is_ok() {
            resolve_own_type_harvests(cx, &steps, &resolved)?;
        }
        outcome?
    };
    // Register the imported file's EXPORTed top-level FUNCs under
    // the alias in the caller's scope: unexported means private.
    // Owner-tagged with the module so calls share its state.
    // Skips names already present: re-imports only add new views.
    // Runs after init (or on the cached path with the populated maps)
    // so signatures referencing the file's own imports resolve.
    {
        let func_exported: std::collections::HashSet<&str> =
            exports.funcs.iter().map(|e| e.as_str()).collect();
        for step in &steps {
            if let StepKind::FuncDef {
                name,
                params,
                return_type,
                is_async,
                body,
                ..
            } = &step.kind
                && func_exported.contains(name.as_str())
            {
                let canonical = super::native::file_func_key(&key, name);
                if cx.state.functions.get(&canonical).is_none() {
                    let resolved_params = super::native::resolve_script_params_for_unit(
                        cx.state, &key, name, params,
                    )?;
                    let return_tag = cx.state.resolve_tag_for_unit(&key, return_type)?;
                    cx.state
                        .check_return_tag(&format!("function `{name}` returns"), &return_tag)?;
                    cx.state.functions.define_file_func(
                        name,
                        &resolved_params,
                        return_tag,
                        return_type,
                        *is_async,
                        body,
                        &key,
                    )?;
                    // Init ran before registration, so the `seal_canonical_jail`
                    // hook in definition execution missed the canonical slot
                    // (it only seals existing entries). Copy the sealed
                    // definition-site jail from the file frame (`top_funcs`)
                    // so qualified calls restore the same site as frame-walk
                    // hits. The frame holds the jail sealed during init;
                    // the canonical starts `None` by construction.
                    if let Some(tops) = cx
                        .state
                        .modules
                        .get(&key)
                        .and_then(|record| record.top_funcs.get(name))
                    {
                        for raw in tops {
                            if let Some(jail) = raw.jail.clone() {
                                cx.state.functions.seal_canonical_jail(&canonical, jail);
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    // Persist the file's `EXPORT TYPE` names for introspection:
    // `ALIAS::NAME` under the importer (mirroring func views), gated
    // so unexported aliases never leak. Same-target re-imports are
    // idempotent; differing targets fail. Bare resolution needs no
    // persistence: qualified reads resolve in the defining unit.
    {
        let type_exported: std::collections::HashSet<&str> =
            exports.types.iter().map(|e| e.as_str()).collect();
        for (name, target) in &aliases {
            if !type_exported.contains(name.as_str()) {
                continue;
            }
            insert_imported_type(cx.state, name, target, Some(alias), path, Some(&key), None)?;
        }
    }
    Ok(init_value)
}

/// One site importing a file in the closure (#115): the alias it
/// registers under (`None` for bare harvests) and the harvested names
/// (`None` for whole-file imports, which register everything).
/// Func and type harvests track separately so `IMPORT [TYPE T, FUNC F
/// FROM "f"]` gates each kind against its own export list.
#[derive(Debug, Clone)]
pub(super) struct ClosureSite {
    pub alias: Option<String>,
    pub func_names: Option<Vec<String>>,
    pub type_names: Option<Vec<String>>,
}

/// One file in the transitive import closure (#115): the resolved path
/// plus the parsed body, with every site that loads it. Sites accumulate
/// across the walk (diamonds), each validated once. `path` is the
/// literal spelling from the first import statement, for error messages;
/// `dir` is the directory nested harvests resolve against (the file's
/// own directory, so per-file validation needs no filesystem).
#[derive(Debug, Clone)]
pub(super) struct ClosureFile {
    pub key: String,
    pub path: String,
    pub dir: GuardedPath,
    pub steps: Vec<Step>,
    pub exports: Exports,
    pub sites: Vec<ClosureSite>,
}

/// Expand the transitive import closure without executing anything:
/// every file reachable from `steps` through `ImportFile`/`ImportFuncs`
/// steps, including conditional ones (validation is conservative).
/// Cycles and depth overflow fail here, before the first step runs.
/// Parsed bodies land in the run's module registry, so execution reuses
/// them instead of re-reading.
pub(crate) fn expand_import_closure<P: ProcessManager>(
    state: &mut ExecState<P>,
    steps: &[Step],
) -> DiagnosticResult<Vec<ClosureFile>> {
    let base = import_base(state);
    let mut stack: Vec<GuardedPath> = Vec::new();
    let mut files: Vec<ClosureFile> = Vec::new();
    expand_walk(state, steps, &base, &mut stack, &mut files)?;
    Ok(files)
}

/// Walk steps collecting import sites. Full imports recurse into the
/// whole body (conditional nested imports included); harvests recurse
/// into top-level nested imports only, mirroring [`import_funcs`].
fn expand_walk<P: ProcessManager>(
    state: &mut ExecState<P>,
    steps: &[Step],
    dir: &GuardedPath,
    stack: &mut Vec<GuardedPath>,
    files: &mut Vec<ClosureFile>,
) -> DiagnosticResult<()> {
    for step in steps {
        match &step.kind {
            StepKind::ImportFile { path, alias } => {
                let target = expand_load(state, dir, stack, path)?;
                record_site(
                    files,
                    &target,
                    path.clone(),
                    ClosureSite {
                        alias: Some(alias.clone()),
                        func_names: None,
                        type_names: None,
                    },
                );
                stack.push(target.resolved);
                expand_walk(state, &target.body, &target.nested, stack, files)?;
                stack.pop();
            }
            StepKind::ImportFuncs {
                path,
                alias,
                func_names,
                type_names,
            } => {
                // Bare module markers record no file: they only seed
                // host-type scope. Single owner decides. Opaque markers
                // (unknown hosts) are no-ops too, never file loads.
                if oxdock_parser::is_bare_module_parts(
                    path,
                    alias.as_deref(),
                    func_names,
                    type_names,
                ) {
                    expand_walk_kind(state, &step.kind, dir, stack, files)?;
                    continue;
                }
                // Host plugin types share the harvest syntax: a type-only
                // harvest naming a known host module validates the types
                // resolve as module-owned (`MOD::X`) or globals and
                // records no file. Entry-first probe
                // (see `top_level_file_exists`): a sibling file named like
                // a host module routes to the file when present. Mixed
                // func+type harvests from host modules stay unsupported (use
                // `IMPORT [MOD]` for host funcs).
                {
                    let file_exists = top_level_file_exists(state, dir, stack, path);
                    if is_host_type_harvest_site(
                        file_exists,
                        state.module_table.modules.contains_key(path),
                        func_names,
                        type_names,
                    ) {
                        if let Some(missing) = state.type_env.missing_host_harvest(path, type_names)
                        {
                            return Err(import_diag::import_unknown_type(path, &missing, None));
                        }
                        // No file body to recurse into; still walk nested
                        // bodies of the step itself (none for imports).
                        expand_walk_kind(state, &step.kind, dir, stack, files)?;
                        continue;
                    }
                }
                let target = expand_load(state, dir, stack, path)?;
                record_site(
                    files,
                    &target,
                    path.clone(),
                    ClosureSite {
                        alias: alias.clone(),
                        func_names: Some(func_names.clone()),
                        type_names: Some(type_names.clone()),
                    },
                );
                stack.push(target.resolved);
                expand_walk_top(state, &target.body, &target.nested, stack, files)?;
                stack.pop();
            }
            _ => {}
        }
        expand_walk_kind(state, &step.kind, dir, stack, files)?;
    }
    Ok(())
}

/// Mirror of [`import_funcs`]' nested handling: only top-level nested
/// imports load. Conditional bodies are skipped here exactly as they
/// are at runtime.
fn expand_walk_top<P: ProcessManager>(
    state: &mut ExecState<P>,
    steps: &[Step],
    dir: &GuardedPath,
    stack: &mut Vec<GuardedPath>,
    files: &mut Vec<ClosureFile>,
) -> DiagnosticResult<()> {
    for step in steps {
        match &step.kind {
            StepKind::ImportFile { path, alias } => {
                let target = expand_load(state, dir, stack, path)?;
                record_site(
                    files,
                    &target,
                    path.clone(),
                    ClosureSite {
                        alias: Some(alias.clone()),
                        func_names: None,
                        type_names: None,
                    },
                );
                stack.push(target.resolved);
                expand_walk(state, &target.body, &target.nested, stack, files)?;
                stack.pop();
            }
            StepKind::ImportFuncs {
                path,
                alias,
                func_names,
                type_names,
            } => {
                // Bare module markers record no file (see `expand_walk`).
                // Single owner decides. Opaque markers (unknown hosts)
                // skip the same way, never falling through to a load.
                if oxdock_parser::is_bare_module_parts(
                    path,
                    alias.as_deref(),
                    func_names,
                    type_names,
                ) {
                    continue;
                }
                // Host type-only harvests record no file (same entry-first
                // probe as `expand_walk` above).
                {
                    let file_exists = top_level_file_exists(state, dir, stack, path);
                    if is_host_type_harvest_site(
                        file_exists,
                        state.module_table.modules.contains_key(path),
                        func_names,
                        type_names,
                    ) {
                        if let Some(missing) = state.type_env.missing_host_harvest(path, type_names)
                        {
                            return Err(import_diag::import_unknown_type(path, &missing, None));
                        }
                        continue;
                    }
                }
                let target = expand_load(state, dir, stack, path)?;
                record_site(
                    files,
                    &target,
                    path.clone(),
                    ClosureSite {
                        alias: alias.clone(),
                        func_names: Some(func_names.clone()),
                        type_names: Some(type_names.clone()),
                    },
                );
                stack.push(target.resolved);
                expand_walk_top(state, &target.body, &target.nested, stack, files)?;
                stack.pop();
            }
            _ => {}
        }
    }
    Ok(())
}

/// Recurse into a step's nested bodies so conditional imports join the
/// closure too (validation is conservative: anything that might load
/// gets checked).
fn expand_walk_kind<P: ProcessManager>(
    state: &mut ExecState<P>,
    kind: &StepKind,
    dir: &GuardedPath,
    stack: &mut Vec<GuardedPath>,
    files: &mut Vec<ClosureFile>,
) -> DiagnosticResult<()> {
    for body in child_bodies(kind) {
        expand_walk(state, body, dir, stack, files)?;
    }
    Ok(())
}

/// Immediate child bodies of a step, shared by expansion and dry-run.
/// Boxed sub-kinds unwrap one level; block bodies recurse per step by
/// the callers.
/// Immediate child step bodies of one step: block bodies plus inline
/// block expressions, which run in the enclosing dynamic scope (a
/// `FUNC` body does not: it owns an execution frame). Single owner
/// for nested-step traversal: closure expansion, dry-run previews,
/// harvest merging, and per-unit import walks all route through
/// here. Only direct child expressions are inspected; blocks nested
/// deeper inside collection literals never contain imports.
pub(crate) fn child_bodies(kind: &StepKind) -> Vec<&[Step]> {
    use oxdock_parser::BindRhs;
    let mut out: Vec<&[Step]> = match kind {
        StepKind::WithIo { cmd, .. } => child_bodies(cmd),
        StepKind::Bind { rhs, .. } => match rhs {
            BindRhs::Capture(cmd) => child_bodies(cmd),
            BindRhs::Async(body) => vec![body],
            BindRhs::Expr(_) | BindRhs::Await { .. } => Vec::new(),
        },
        StepKind::For { body, .. }
        | StepKind::While { body, .. }
        | StepKind::FuncDef { body, .. }
        | StepKind::Timeout { body, .. }
        | StepKind::Fail { body, .. }
        | StepKind::Isolated { body, .. }
        | StepKind::AsyncBlock { body, .. }
        | StepKind::RemoteBlock { body, .. } => vec![body],
        StepKind::If {
            then_body,
            else_ifs,
            else_body,
            ..
        } => {
            let mut out = vec![then_body.as_slice()];
            for (_, arm) in else_ifs {
                out.push(arm);
            }
            if let Some(arm) = else_body {
                out.push(arm);
            }
            out
        }
        StepKind::Switch {
            cases,
            default_body,
            ..
        } => {
            let mut out: Vec<&[Step]> = Vec::new();
            for (_, arm) in cases {
                out.push(arm);
            }
            if let Some(arm) = default_body {
                out.push(arm);
            }
            out
        }
        _ => Vec::new(),
    };
    // Inline blocks run in the enclosing dynamic scope, so their
    // contents belong to the enclosing walk, exactly like child
    // bodies above. Only direct child expressions are inspected;
    // blocks nested deeper inside collection literals never contain
    // imports. (`Return` boxes its expression; the rest do not.)
    match kind {
        StepKind::Bind {
            rhs: oxdock_parser::BindRhs::Expr(expr),
            ..
        }
        | StepKind::Set { expr, .. } => {
            if let oxdock_parser::Expr::Block(body) = expr {
                out.push(body);
            }
        }
        StepKind::Return { expr, .. } => {
            if let oxdock_parser::Expr::Block(body) = expr.as_ref() {
                out.push(body);
            }
        }
        StepKind::Call { args, .. } => {
            for arg in args {
                if let oxdock_parser::Expr::Block(body) = arg {
                    out.push(body);
                }
            }
        }
        _ => {}
    }
    out
}

/// Record an import site, deduping identical sites (diamonds share one
/// module record; each alias is a view onto it). `exports` rides
/// with the first site; every site loads the same parsed body.
fn record_site(
    files: &mut Vec<ClosureFile>,
    target: &ExpandedImport,
    path: String,
    site: ClosureSite,
) {
    let key = target.resolved.display();
    match files.iter_mut().find(|f| f.key == key) {
        Some(found) => {
            if !found.sites.iter().any(|s| {
                s.alias == site.alias
                    && s.func_names == site.func_names
                    && s.type_names == site.type_names
            }) {
                found.sites.push(site);
            }
        }
        None => files.push(ClosureFile {
            key,
            path,
            dir: target.nested.clone(),
            steps: target.body.clone(),
            exports: target.exports.clone(),
            sites: vec![site],
        }),
    }
}
/// One resolved import target during expansion: the file, its parsed
/// body, its `EXPORT` metadata (func plus type visibility gates, const
/// forwarding), and the directory nested imports resolve against.
struct ExpandedImport {
    resolved: GuardedPath,
    body: Vec<Step>,
    exports: Exports,
    nested: GuardedPath,
}

/// Load one import target during expansion. The file must exist when
/// the run starts: there is no deferred path. A script cannot
/// generate-then-import; analysis requires bytes, and bytes that do
/// not exist yet cannot be checked. Guard, cycle, depth, and absence
/// failures are all hard, before the first step runs.
fn expand_load<P: ProcessManager>(
    state: &mut ExecState<P>,
    dir: &GuardedPath,
    stack: &[GuardedPath],
    path: &str,
) -> DiagnosticResult<ExpandedImport> {
    let resolved = resolve_top_level(state, dir, stack, path)?;
    let key = resolved.display();
    if stack.iter().any(|p| p == &resolved) {
        let mut chain: Vec<String> = stack.iter().map(|p| p.display()).collect();
        chain.push(key);
        return Err(import_diag::import_cycle(&chain));
    }
    if stack.len() >= MAX_IMPORT_DEPTH {
        return Err(import_diag::import_depth_limit(MAX_IMPORT_DEPTH, path));
    }
    // The file must already exist: expansion is the analysis pass,
    // and analysis needs bytes. Probing through the run filesystem so
    // memory-backed test filesystems answer from their own state, not
    // the host disk.
    if state.fs.entry_kind(&resolved).is_err() {
        return Err(import_diag::import_not_found(path));
    }
    let LoadedFile {
        resolved,
        steps: body,
        exports,
    } = load_file(state, dir, stack, path)?;
    let nested = resolved.parent().unwrap_or_else(|| dir.clone());
    Ok(ExpandedImport {
        resolved,
        body,
        exports,
        nested,
    })
}

/// Load and parse an import target: resolve against the importer dir,
/// reject cycles and depth overflow, and reuse the per-run parse cache.
/// Returns the resolved file; the caller pushes the
/// scope frame and the import-stack entry around execution.
fn load_import<P: ProcessManager>(
    state: &mut ExecState<P>,
    path: &str,
) -> DiagnosticResult<LoadedFile> {
    let base = import_base(state);
    let stack = state.import_stack.clone();
    load_file(state, &base, &stack, path)
}

/// One resolved import target: the file, its parsed body, and its
/// `EXPORT` visibility gates.
struct LoadedFile {
    resolved: GuardedPath,
    steps: Vec<Step>,
    exports: Exports,
}

/// Shared loader core: `stack` is the active chain for cycle/depth
/// checks (the runtime stack, or the expansion walk's local one).
/// Parsed bodies and their `EXPORT` lists land in the run's module
/// registry either way, so expansion and execution never read a file
/// twice; initialization state rides the same record.
fn load_file<P: ProcessManager>(
    state: &mut ExecState<P>,
    base: &GuardedPath,
    stack: &[GuardedPath],
    path: &str,
) -> DiagnosticResult<LoadedFile> {
    // Workspace-side resolution: imported files live next to the
    // importing file in the source tree (not in the snapshot), so join
    // lexically under the importer's own guard instead of routing
    // through the run resolver's snapshot root. `join` enforces the
    // base root's containment (`..` escapes fail here); `read_file`
    // re-validates on the backend. Top-level outside-workspace
    // entries try the entry dir first (see `resolve_top_level`),
    // preserving the staged-temp fallback to the workspace root.
    let resolved = resolve_top_level(state, base, stack, path)?;
    let key = resolved.display();
    if stack.iter().any(|p| p == &resolved) {
        let mut chain: Vec<String> = stack.iter().map(|p| p.display()).collect();
        chain.push(key.clone());
        return Err(import_diag::import_cycle(&chain));
    }
    if stack.len() >= MAX_IMPORT_DEPTH {
        return Err(import_diag::import_depth_limit(MAX_IMPORT_DEPTH, path));
    }
    if let Some(record) = state.modules.get(&key) {
        return Ok(LoadedFile {
            resolved,
            steps: record.steps.clone(),
            exports: record.exports.clone(),
        });
    }
    let bytes = read_import_bytes(state.fs.as_ref(), &resolved)
        .map_err(|e| import_diag::import_cannot_read(path, &e))?;
    let text = std::str::from_utf8(&bytes).map_err(|e| import_diag::import_bad_utf8(path, &e))?;
    let table = state.module_table.clone();
    let mut reserved = super::native::builtin_function_names();
    reserved.extend(table.reserved_base_names());
    let parsed = oxdock_parser::parse_script_with_modules_and_exports(
        text,
        crate::lower_command,
        reserved,
        table,
    )
    .map_err(|e| import_diag::import_parse_failed(path, &e))?;
    state.modules.insert(
        key,
        super::state::ModuleRecord {
            steps: parsed.steps.clone(),
            exports: parsed.exports.clone(),
            init: None,
            top_funcs: collect_top_funcs(&parsed.steps),
        },
    );
    Ok(LoadedFile {
        resolved,
        steps: parsed.steps,
        exports: parsed.exports,
    })
}

/// Directory relative `IMPORT` paths resolve against, workspace-side:
/// the importing file's parent, the entry file's parent at top level,
/// or the workspace root (falling back to the build context) for
/// stdin/inline runs with no file. An entry staged outside the
/// workspace (CI runners materialize inline scripts in a temp dir)
/// carries no source-tree context, so it resolves like stdin against
/// the workspace root instead of the staging dir.
pub(crate) fn import_base<P: ProcessManager>(state: &ExecState<P>) -> GuardedPath {
    if let Some(top) = state.import_stack.last() {
        if let Some(parent) = top.parent() {
            return parent;
        }
    } else if let Some(parent) = state.entry_file.as_ref().and_then(|entry| entry.parent()) {
        let base = workspace_fallback(state.fs.as_ref());
        if !parent.as_path().starts_with(base.as_path()) {
            return base;
        }
        return parent;
    }
    workspace_fallback(state.fs.as_ref())
}

/// Runtime entry point for top-level import resolution: entry-dir
/// probe, no workspace fallback. Thin wrapper over the shared
/// [`resolve_top_level_with`]; nested imports (`stack` non-empty)
/// always stay importer-relative. Shared by expansion
/// (`expand_load`, `load_file`), runtime host-type probes, and the
/// static closure pass, so every top-level import resolves
/// identically.
pub(crate) fn resolve_top_level<P: ProcessManager>(
    state: &ExecState<P>,
    dir: &GuardedPath,
    stack: &[GuardedPath],
    path: &str,
) -> DiagnosticResult<GuardedPath> {
    resolve_top_level_with(
        state.fs.as_ref(),
        dir,
        stack.is_empty(),
        state
            .entry_file
            .as_ref()
            .and_then(|entry| entry.parent())
            .as_ref(),
        None,
        path,
    )
}

/// Unit key for entry steps in
/// [`ExecState::executed_alias_targets`]. File keys are resolved
/// display paths, which never equal this sentinel.
pub(crate) const ENTRY_UNIT: &str = "entry";

/// Frame-1 file scope, indexed once per load (#322): every top-level
/// `FUNC` of one step body in definition order, guards unevaluated.
/// Guards ride along and are evaluated with the live env at use time,
/// so gated definitions behave exactly like the previous per-call
/// step scan. Single owner for the file-frame shape; the runtime
/// frame walk reads this, never the steps directly.
pub(super) fn collect_top_funcs(steps: &[Step]) -> HashMap<String, Vec<RawFuncDef>> {
    let mut out: HashMap<String, Vec<RawFuncDef>> = HashMap::new();
    for step in steps {
        if let StepKind::FuncDef {
            name,
            params,
            return_type,
            is_async,
            body,
            ..
        } = &step.kind
        {
            out.entry(name.clone()).or_default().push(RawFuncDef {
                params: params.clone(),
                return_spelling: return_type.clone(),
                is_async: *is_async,
                body: body.clone(),
                guard: step.guard.clone(),
                jail: None,
            });
        }
    }
    out
}

/// Live top-level def of one file frame (#322): last definition wins,
/// gated definitions filtered against the live env. Mirrors the
/// previous scan's forward-overwrite order exactly.
pub(super) fn live_top_func(
    defs: &[RawFuncDef],
    envs: &impl oxdock_parser::EnvLookup,
) -> Option<RawFuncDef> {
    let mut found = None;
    for def in defs {
        if oxdock_parser::guard_option_allows(def.guard.as_ref(), envs) {
            found = Some(def.clone());
        }
    }
    found
}

/// One script resolution site (#322): the single frame walk both
/// the runtime dispatcher and the expression router share, so they
/// can never disagree. Variants carry owned data; callers build
/// entries or route on presence alone.
pub(super) enum ScriptSite<P: ProcessManager> {
    /// Live nested definition from scope frames (covers entry
    /// top-level and nested defs positionally).
    Live(super::native::FuncEntry<P>),
    /// Owning-file top-level definition: raw def plus the defining
    /// unit key for jail attribution (`None` for the entry unit,
    /// whose calls push no module context).
    File {
        raw: RawFuncDef,
        unit: Option<String>,
    },
}

/// Runtime frame-walk adapter: the [`super::native::FuncFrameView`] implementation
/// over live [`ExecState`] stores, so static and runtime share the
/// nested, home, harvest precedence through [`super::native::FuncFrameView::walk`].
struct RuntimeFrame<'a, P: ProcessManager> {
    state: &'a ExecState<P>,
    current: Option<String>,
}

impl<P: ProcessManager> super::native::FuncFrameView for RuntimeFrame<'_, P> {
    type Hit = ScriptSite<P>;
    fn find_nested(&self, base: &str) -> Option<Self::Hit> {
        // Uniform floor: the innermost call/init boundary, or 0 at
        // the top level.
        let floor = self.state.func_floors.last().copied().unwrap_or(0);
        self.state
            .functions
            .get_scoped(base, floor)
            .map(ScriptSite::Live)
    }
    fn find_home(&self, unit: &str, base: &str) -> Option<Self::Hit> {
        // Owning file frame through the one unit lookup. Entry hits
        // carry no unit key so calls push no module context.
        let tops = self.state.unit_top_funcs(unit)?;
        let defs = tops.get(base)?;
        let raw = live_top_func(defs, &self.state.envs)?;
        let unit = self.current.clone();
        Some(ScriptSite::File { raw, unit })
    }
    fn find_harvest(&self, unit: &str, base: &str) -> Option<Self::Hit> {
        // Per-unit harvests: first textual definition wins.
        let defining = self
            .state
            .harvest_map
            .get(&(unit.to_string(), base.to_string()))?;
        let raw = self
            .state
            .modules
            .get(defining)
            .and_then(|r| r.top_funcs.get(base))
            .and_then(|defs| defs.first().cloned())?;
        Some(ScriptSite::File {
            raw,
            unit: Some(defining.clone()),
        })
    }
}

/// Single frame walk for bare and `SCRIPT::` call spellings (#322):
/// nested frames down to the call/init floor, then the owning file
/// frame (entry included via its precomputed index), then the
/// per-unit harvest map. Caller frames below the floor are
/// unreachable by construction; at entry the live frames hold only
/// entry-owned and explicitly harvested defs (inits pop). Qualified
/// non-`SCRIPT` spellings and canonical matches never reach here:
/// the caller handles those through the alias matcher first.
/// Returns `None` when only hosts/natives (or nothing) answer.
pub(super) fn find_script_site<P: ProcessManager>(
    state: &ExecState<P>,
    name: &str,
) -> DiagnosticResult<Option<ScriptSite<P>>> {
    use super::native::FuncFrameView;
    let base = match name.split_once(MODULE_SEPARATOR) {
        Some((module, base)) if module == oxdock_parser::SCRIPT_MODULE_NAME => base,
        Some(_) => return Ok(None),
        None => name,
    };
    let current = state.current_module();
    let view = RuntimeFrame {
        state,
        current: current.clone(),
    };
    Ok(view.walk(unit_key(current.as_deref()), base))
}

/// Runtime #319 missing-import suffix for an unknown function:
/// empty when no loaded module exports the base name. Single
/// owner for the runtime exporter view; every runtime
/// unknown-function error appends this instead of restating the
/// module scan.
pub(crate) fn missing_import_hint<P: ProcessManager>(state: &ExecState<P>, name: &str) -> String {
    super::native::missing_import_hint(
        state
            .modules
            .iter()
            .map(|(file, record)| (file.as_str(), record.exports.funcs.as_slice())),
        &active_unit_alias_targets(state),
        name,
    )
    .unwrap_or_default()
}

/// Unit key for an owning file: the module key, or the entry
/// sentinel when `None`. Single owner for the `unwrap_or(ENTRY_UNIT)`
/// fallback, so runtime and static lookups can never restate it.
pub(crate) fn unit_key(owner: Option<&str>) -> &str {
    owner.unwrap_or(ENTRY_UNIT)
}

/// Active unit for runtime alias attribution: the innermost module
/// on the context stack, else the entry.
pub(crate) fn active_unit_key<P: ProcessManager>(state: &ExecState<P>) -> String {
    unit_key(state.current_module().as_deref()).to_string()
}

/// Alias targets for one unit: executed unit-top imports, plus the
/// live block-scope frames for that unit (outer-to-inner), plus the
/// innermost call frame for that unit, if any. Scope frames merge
/// only when deeper than the innermost live call frame's entry depth
/// (a stale forked frame carries no floor), so a caller block's
/// imports never leak into a same-unit callee. Single owner behind
/// [`active_unit_alias_targets`], so forward-chasing reads the same
/// tables the direct read does.
/// Innermost call-frame targets plus the live floor for one unit:
/// the call frame at or below the current scope depth wins (live:
/// it merges and bounds scope frames to its own invocation), while
/// a deeper frame from a forked child only lends inherited
/// visibility without bounding. Returns the merged targets and the
/// floor; scope-frame merges everywhere filter on the floor, so
/// alias and harvest visibility share one owner for callee
/// isolation and can never disagree on what a callee sees.
pub(crate) fn call_frame_targets_and_floor<P: ProcessManager>(
    state: &ExecState<P>,
    unit: &str,
) -> (super::native::AliasTargets, usize) {
    let mut out: super::native::AliasTargets = HashMap::new();
    let mut floor = 0;
    let mut inherited: Option<&super::native::AliasTargets> = None;
    for frame in state.call_alias_frames.iter().rev() {
        if frame.unit == unit {
            if frame.depth <= state.scope_stack.len() {
                for (alias, targets) in &frame.targets {
                    out.entry(alias.clone())
                        .or_default()
                        .extend(targets.iter().cloned());
                }
                floor = frame.depth;
                inherited = None;
                break;
            }
            inherited.get_or_insert(&frame.targets);
        }
    }
    if let Some(targets) = inherited {
        for (alias, alias_targets) in targets {
            out.entry(alias.clone())
                .or_default()
                .extend(alias_targets.iter().cloned());
        }
    }
    (out, floor)
}

/// Bare-harvest names visible to one unit right now: executed
/// unit-top harvests (unit-top raw keys) plus live scope harvest
/// frames for the unit at or above the innermost live call depth.
/// The floor mirrors `unit_alias_targets` shifted by one: alias
/// frames strictly above the call depth stay visible, while a
/// harvest frame AT the call depth is the body's own top level and
/// stays visible too (`>=` instead of `>`). Caller-block frames
/// below the floor stay hidden, so a callee never observes a
/// caller's block-local harvests, exactly like qualified imports.
/// With no live call frame every frame is visible. Single owner for
/// the runtime visible set; the gate itself lives in
/// `resolve_bare_frozen`.
pub(crate) fn harvest_visible_for_unit<P: ProcessManager>(
    state: &ExecState<P>,
    unit: &str,
) -> HashSet<String> {
    let mut out: HashSet<String> = state
        .unit_top_harvests
        .get(unit)
        .map(|m| m.keys().map(|k| k.0.clone()).collect())
        .unwrap_or_default();
    let live_floor = call_frame_targets_and_floor(state, unit).1;
    for frame in &state.scope_harvest_frames {
        if frame.unit == unit && frame.depth >= live_floor {
            out.extend(frame.entries.keys().map(|k| k.0.clone()));
        }
    }
    out
}

pub(crate) fn unit_alias_targets<P: ProcessManager>(
    state: &ExecState<P>,
    unit: &str,
) -> super::native::AliasTargets {
    let mut out = state
        .executed_alias_targets
        .get(unit)
        .cloned()
        .unwrap_or_default();
    // Innermost frame for the unit, preferring a live one (entry
    // depth at or below the current scope depth; a forked child
    // restarts its stack, so deeper cloned frames are stale). A
    // stale frame still merges its targets (inherited visibility),
    // but carries no floor: only a live frame bounds the scope
    // frames to its own invocation.
    let (call_targets, live_floor) = call_frame_targets_and_floor(state, unit);
    for (alias, targets) in &call_targets {
        out.entry(alias.clone())
            .or_default()
            .extend(targets.iter().cloned());
    }
    for frame in state
        .scope_alias_frames
        .iter()
        .filter(|frame| frame.unit == unit && frame.depth > live_floor)
    {
        // Append, never overwrite: the static walk layers block
        // imports over the unit table the same way, so the same
        // alias in both layers overlaps (ambiguous) here too instead
        // of the frame silently shadowing the unit map.
        for (alias, targets) in &frame.targets {
            out.entry(alias.clone())
                .or_default()
                .extend(targets.iter().cloned());
        }
    }
    out
}

/// Alias targets for the active unit: executed unit-top imports,
/// live block-scope frames, plus the innermost live call frame for
/// this unit, if any. Mirrors the static per-function overlays (unit
/// top-level plus the body's own imports, appended in the same order):
/// a callee never sees its caller's function-local imports.
/// Block imports unwind with their block: imports that never execute
/// stay absent and fall back to unknown.
pub(crate) fn active_unit_alias_targets<P: ProcessManager>(
    state: &ExecState<P>,
) -> super::native::AliasTargets {
    unit_alias_targets(state, &active_unit_key(state))
}

/// Live [`ModuleGraphView`](super::native::ModuleGraphView): raw export
/// lists, per-file unit targets, and store bindings straight off the
/// executed modules.
impl<P: ProcessManager> super::native::ModuleGraphView for ExecState<P> {
    fn const_exports(&self, file: &str) -> Option<&[String]> {
        self.modules
            .get(file)
            .map(|record| record.exports.consts.as_slice())
    }

    fn alias_targets(&self, file: &str) -> super::native::AliasTargets {
        unit_alias_targets(self, file)
    }

    fn binding(&self, file: &str, name: &str) -> super::native::BindingPresence {
        use super::native::BindingPresence;
        match self
            .modules
            .get(file)
            .and_then(|record| record.init.as_ref())
        {
            Some(init) => match init.vars.get(name) {
                Some(_) if init.const_vars.contains(name) => BindingPresence::Const,
                Some(_) => BindingPresence::Let,
                None => BindingPresence::Absent,
            },
            None => BindingPresence::Absent,
        }
    }
}

/// Resolve one `$ALIAS::NAME` read against the active unit's alias
/// targets: the single runtime owner for qualified `CONST` reads
/// (expression, math, and template positions all route here, so the
/// three can never disagree). Only `EXPORT`ed `CONST` bindings
/// resolve: `LET` bindings never cross the boundary, and an alias
/// with several live files exporting the name fails loud instead of
/// picking one. Holders and forwards resolve through the shared
/// [`native`](super::native) graph walk, so a re-export reads exactly
/// the value a direct read would.
pub(crate) fn resolve_const_ref<P: ProcessManager>(
    state: &ExecState<P>,
    alias: &str,
    name: &str,
) -> DiagnosticResult<Value> {
    use super::native::{ConstWalkError, const_terminal_files, missing_const_hint};
    let qualified = oxdock_parser::qualify(alias, name);
    let targets = active_unit_alias_targets(state);
    // One shared walk with the static tag read: holder
    // classification and forward chasing live in `native`, so a read
    // accepted at runtime was classified identically at static time.
    // Runtime targets carry no guards, so disjoint branches cannot
    // co-exist here: several holders or terminals fail loud.
    let walk = match const_terminal_files(state, &targets, alias, name, &qualified) {
        Ok(walk) => walk,
        Err(ConstWalkError::NoAlias) => {
            return Err(import_diag::import_const_no_alias(&qualified, alias));
        }
        Err(ConstWalkError::HolderAmbiguous { alias, base, files }) => {
            return Err(import_diag::import_const_ambiguous(&alias, &base, &files));
        }
        Err(ConstWalkError::Forward(diag)) => return Err(diag),
    };
    if walk.holders.len() > 1 {
        let files: std::collections::HashSet<String> = walk.holders.into_iter().collect();
        return Err(import_diag::import_const_ambiguous(alias, name, &files));
    }
    // Follow qualified forwards to the defining files: a re-export
    // reads exactly the value a direct read would, frozen flag
    // included (the clone below shares the frozen buffer).
    let terminals = walk.terminals;
    if terminals.len() > 1 {
        let files: std::collections::HashSet<String> = terminals.into_iter().collect();
        return Err(import_diag::import_const_ambiguous(alias, name, &files));
    }
    let Some(terminal) = terminals.into_iter().next() else {
        // Hint owned by `missing_const_hint`: unexported CONST or
        // private LET under the queried alias only.
        let hint = missing_const_hint(state, &targets, alias, name);
        match hint {
            Some(hint) => {
                return Err(import_diag::import_const_hinted(&qualified, &hint));
            }
            None => {
                return Err(import_diag::import_const_unknown(&qualified));
            }
        }
    };
    let Some(record) = state.modules.get(&terminal) else {
        return Err(import_diag::import_const_unknown(&qualified));
    };
    let Some(init) = record.init.as_ref() else {
        return Err(import_diag::import_const_uninitialized(&qualified));
    };
    if !init.const_vars.contains(name) {
        return Err(import_diag::import_const_is_let(&qualified));
    }
    init.vars
        .get(name)
        .map(|(_, value)| value.clone())
        .ok_or_else(|| import_diag::import_const_unknown(&qualified))
}

/// Record one executed import under the importing unit: alias to its
/// defining file key (`None` for host-only harvests, which keep the
/// alias known with an explicit host branch, mirroring the static
/// host fallback). Inside a function body the record lands on the
/// innermost call frame for the active unit when executing at the
/// call's own top level (scope depth equals the frame's entry
/// depth), never the shared unit-top map, so sibling and caller
/// scopes stay isolated. Inside a lexical block (`IF`/`FOR`/`WHILE`/
/// `SWITCH`/...) the record lands on the innermost scope frame for
/// the active unit at the current scope depth, unwinding with the
/// block on scope exit — including blocks nested in function bodies.
/// A module init's own top level and the entry top level land on the
/// unit-top map. Runtime imports execute unconditionally once taken,
/// so they record no guard.
pub(crate) fn record_executed_alias<P: ProcessManager>(
    state: &mut ExecState<P>,
    alias: &str,
    defining: Option<String>,
) {
    record_executed_alias_full(state, alias, defining, None, None);
}

/// Full alias record carrying the host module name for host-only
/// imports (`IMPORT [STD AS S]` records `S -> host STD`). File
/// imports pass `Some(key)` with `None` host; host imports pass
/// `None` file with `Some(host)`.
/// Single owner for recording one executed alias target: the
/// `(defining file, host module, guard)` triple pushed under `alias`.
/// Runtime imports execute after their step guard passed, so the
/// recorded entry carries no pending guard — on the current path the
/// import is unconditional. Static tracks pre-guard potential with
/// the same triple shape, and both classify through the shared
/// matcher, so the two sides cannot drift.
fn push_alias_target(
    targets: &mut super::native::AliasTargets,
    alias: &str,
    defining: Option<String>,
    host: Option<String>,
    allowed: Option<Vec<String>>,
) {
    targets
        .entry(alias.to_string())
        .or_default()
        .push(super::native::AliasTarget {
            file: defining,
            host,
            guard: None,
            allowed,
        });
}

pub(crate) fn record_executed_alias_full<P: ProcessManager>(
    state: &mut ExecState<P>,
    alias: &str,
    defining: Option<String>,
    host: Option<String>,
    allowed: Option<Vec<String>>,
) {
    let unit = active_unit_key(state);
    let depth = state.scope_stack.len();
    if let Some(frame) = state
        .call_alias_frames
        .iter_mut()
        .rev()
        .find(|frame| frame.unit == unit)
        && frame.depth == depth
    {
        push_alias_target(&mut frame.targets, alias, defining, host, allowed.clone());
        return;
    }
    if !state.scope_stack.is_empty() && !state.init_scope_depths.contains(&depth) {
        if let Some(frame) = state
            .scope_alias_frames
            .iter_mut()
            .rev()
            .find(|frame| frame.depth == depth && frame.unit == unit)
        {
            push_alias_target(&mut frame.targets, alias, defining, host, allowed.clone());
            return;
        }
        let mut targets = super::native::AliasTargets::new();
        push_alias_target(&mut targets, alias, defining, host, allowed.clone());
        state.scope_alias_frames.push(ScopeAliasFrame {
            depth,
            unit,
            targets,
        });
        return;
    }
    let targets = state.executed_alias_targets.entry(unit).or_default();
    push_alias_target(targets, alias, defining, host, allowed);
}

/// Closure-keyed top-level resolution over the shared candidate
/// order ([`top_level_candidates`]): no filesystem reads. Tries the
/// entry dir first for entry-unit imports when it differs from `dir`,
/// matching on closure keys (recorded by `expand_load` through
/// `resolve_top_level`); falls back to `dir.join`. Nested file units
/// pass `is_entry=false` and resolve purely against their own
/// directory.
pub(crate) fn resolve_static_top_level(
    entry_parent: Option<&GuardedPath>,
    dir: &GuardedPath,
    files: &[ClosureFile],
    path: &str,
    is_entry: bool,
) -> Option<String> {
    for candidate in top_level_candidates(dir, is_entry, entry_parent, path) {
        let key = candidate.display();
        if files.iter().any(|f| f.key == key) {
            return Some(key);
        }
    }
    None
}

/// Top-level file-existence probe shared by host-type harvest checks:
/// entry dir first (outside-workspace siblings), then `dir`. Mirrors
/// [`resolve_top_level`] without failing on unresolvable joins, so a
/// file named like a host module routes to the file when present.
pub(crate) fn top_level_file_exists<P: ProcessManager>(
    state: &ExecState<P>,
    dir: &GuardedPath,
    stack: &[GuardedPath],
    path: &str,
) -> bool {
    resolve_top_level(state, dir, stack, path)
        .is_ok_and(|resolved| state.fs.entry_kind(&resolved).is_ok())
}

/// Single owner for host-type-harvest site classification: type-only
/// harvests naming a known host module with no sibling file route to
/// the host path. All runtime and expansion probes run here so the
/// file-vs-host decision cannot drift between call sites.
pub(crate) fn is_host_type_harvest_site(
    file_exists: bool,
    modules_contains: bool,
    func_names: &[String],
    type_names: &[String],
) -> bool {
    func_names.is_empty() && !type_names.is_empty() && !file_exists && modules_contains
}
