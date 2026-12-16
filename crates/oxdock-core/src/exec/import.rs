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
use std::sync::Arc;

use super::diagnostics as import_diag;
use oxdock_diagnostics::DiagnosticResult;
use oxdock_fs::{GuardedPath, WorkspaceFs};
use oxdock_parser::{
    ExportKind, Exports, KEYWORD_BREAK, KEYWORD_CONST, KEYWORD_CONTINUE, KEYWORD_FUNC,
    KEYWORD_TYPE, MODULE_SEPARATOR, Step, StepKind, TypeTag, Value, qualify,
};
use oxdock_process::ProcessManager;

use super::state::{ExecState, RawFuncDef, ScopeSiteFrame};
use super::steps::{Flow, StepCtx};

/// Import-only read exemption (#310.1): the entry tree stays readable
/// for `IMPORT` loads when the script file was explicitly named, even
/// when the entry sits outside the workspace root (workspace stays
/// CWD). Each resolved path stays guard-checked under its own root;
/// general file ops keep workspace containment. Single owner for the
/// fallback so expansion, execution, and dry-run previews agree.
pub(super) fn read_import_bytes(
    fs: &dyn WorkspaceFs,
    resolved: &GuardedPath,
) -> DiagnosticResult<Vec<u8>> {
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
                // root (the entry tree root for outside entries):
                // guard-checked like CLI `read_script`, so sibling
                // imports load.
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

/// Maximum nesting depth for file imports. Cycle detection counts exact
/// repetition; this caps deep-but-acyclic chains the way call depth does
/// for functions.
pub(super) const MAX_IMPORT_DEPTH: usize = 32;

pub(super) fn workspace_fallback(fs: &dyn WorkspaceFs) -> GuardedPath {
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

pub(super) fn resolve_top_level_with(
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
/// Defined-ness rides the input: the runtime scans its raw steps
/// through `harvest_defined_in_steps`, the static pass passes its
/// precomputed lowered sets, so neither side restates the other.
pub(crate) struct HarvestGateInput<'a> {
    pub kind: ExportKind,
    pub exports: &'a Exports,
    pub name: &'a str,
    pub path: &'a str,
    pub defined: bool,
}

/// Raw-step defined check behind the runtime gate: top-level defs
/// only (block-nested defs ride flat scope-marked siblings, dead
/// leaves count), mirroring the lowered precompute exactly.
pub(crate) fn harvest_defined_in_steps(kind: ExportKind, steps: &[Step], name: &str) -> bool {
    match kind {
        ExportKind::Func => steps.iter().any(|step| {
            matches!(&step.kind, StepKind::FuncDef { name: def, .. } if def.as_str() == name)
        }),
        ExportKind::Type => steps.iter().any(|step| {
            matches!(&step.kind, StepKind::TypeAlias { name: alias, .. } if alias.as_str() == name)
        }),
        // `CONST` harvests do not exist: reads arrive as `ALIAS::NAME`
        // expressions through the forward chase, never as harvest
        // requests. The defined check stays vacuous so callers never
        // restate the kind split; the export scan still applies if
        // one ever arrives.
        ExportKind::Const => true,
    }
}

/// Run the harvest gate: export membership first, then the
/// caller-supplied defined flag, with the historical messages.
pub(crate) fn gate_harvested_name(input: &HarvestGateInput<'_>) -> DiagnosticResult<()> {
    let (exported, kind, noun) = match input.kind {
        ExportKind::Func => (&input.exports.funcs, KEYWORD_FUNC, "function"),
        ExportKind::Type => (&input.exports.types, KEYWORD_TYPE, KEYWORD_TYPE),
        ExportKind::Const => (&input.exports.consts, KEYWORD_CONST, KEYWORD_CONST),
    };
    if !exported.iter().any(|e| e == input.name) {
        return Err(import_diag::import_missing_export(
            input.path, kind, input.name,
        ));
    }
    if !input.defined && !matches!(input.kind, ExportKind::Const) {
        return Err(import_diag::import_unknown_member(
            input.path, noun, input.name,
        ));
    }
    Ok(())
}

/// One harvested `FUNC` definition as collected: async flag plus
/// definition site. Single owner for the collected shape, so
/// `import_funcs` never indexes tuple positions. Params and return
/// resolve through the bound-only signature owner, never from raw
/// spellings borrowed from the defining frame. The bound body
/// resolves through retention, never the raw body.
struct HarvestedFuncView {
    is_async: bool,
    /// Definition site: selects the bound signature
    /// through the unit-top cache gate, like every other `FUNC`
    /// definition path.
    site: super::type_binder::DefSite,
}

/// One validated harvest pending commit: the live view plus the
/// bound-only signature and body. Staging the whole directive
/// before touching `functions` keeps multi-function harvests
/// all-or-nothing: a later name failing validation leaves no
/// partial registration behind.
struct StagedHarvest {
    name: String,
    is_async: bool,
    site: super::type_binder::DefSite,
    params: Vec<(String, TypeTag, bool)>,
    return_tag: TypeTag,
    return_spelling: String,
    bound_body: Arc<[super::type_binder::BoundStep]>,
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
            let site_key = super::closure::ImportSiteKey::HostModule {
                host: path.to_string(),
            };
            record_active_import_site(cx.state, Some(site_key))?;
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
                let site_key = super::closure::ImportSiteKey::HostTypes {
                    host: path.to_string(),
                    alias: Some(alias.to_string()),
                    types: type_names.to_vec(),
                };
                record_active_import_site(cx.state, Some(site_key))?;
            } else {
                // Bare harvests open exactly the named bare types in
                // execution order, mirroring file harvests. Builtins
                // resolve globally, so they need no record: the site bit
                // below still tracks the step for introspection, while
                // the collision gate inside site recording skips
                // builtins exactly like the old per-name inserts did.
                // The marker path (`IMPORT [MOD]`) still resolves
                // every module type globally; this record only gates
                // the harvested names lexically.
                let importer = active_unit_key(cx.state);
                // Exact-step site bit for import-scoped introspection.
                let site_key = super::closure::ImportSiteKey::HostTypes {
                    host: path.to_string(),
                    alias: None,
                    types: type_names.to_vec(),
                };
                record_executed_import_site(cx.state, &importer, Some(site_key))?;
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
    // Importer for site attribution: captured before pushing, so nested
    // work cannot re-attribute it. The executed site is recorded only
    // after the export gates below succeed, so failed harvests never
    // pollute the executed set and collision checks observe populated
    // raw aliases.
    let importer_unit = active_unit_key(cx.state);
    // Join the import stack like a full import: nested loads need this
    // file on the chain for cycle/depth detection and for
    // importer-relative resolution.
    cx.state.import_stack.push(resolved.clone());
    let outcome: DiagnosticResult<()> = (|| {
        let aliases = super::typing::collect_type_aliases(steps.as_ref(), &cx.state.type_env)?;
        cx.state.set_raw_aliases_for_unit(&key, aliases.clone());
        // Seed the defining unit's root so unit-top `TYPE` aliases
        // report live under `is_live_local_alias(&key, ...)` during
        // the bound gate and later calls into harvested bodies.
        // Whole-file imports seed via `ensure_module_init`; selective
        // harvests never init, so the pre-pass seeds here. Idempotent.
        cx.state.seed_unit_root(&key);
        // Single lexical top-level pass first: each live `depth == 0`
        // import runs once through the single executor below (the
        // harvested file's own `TYPE` harvests persist under its
        // defining key via `import_funcs`/`import_file`, so harvested
        // `FUNC`s resolve their declared dependencies) with the
        // harvested file on the context stack, so unit attribution
        // matches the static pass and `unit_alias_targets(&key)` is
        // populated before validation and registration. Harvested
        // FUNCs referencing host/file types via nested imports
        // resolve instead of failing unknown. Ambient isolation: the
        // caller's block/function scope and live call frames are
        // parked so the harvested file's own top-level imports always
        // land in its unit-top maps, never in a caller block frame
        // that a later call floor would hide. Block-nested imports
        // run when their block executes at init (with correct
        // scopes), dead guards never run. Single owner
        // (`walk_live_top_level`) shared with
        // `resolve_own_type_harvests_inner`, evaluated against the
        // isolated seed envs (never caller ambient).
        cx.state.module_stack.push(Some(key.clone()));
        let saved_scope = std::mem::take(&mut cx.state.scope_stack);
        let saved_calls = std::mem::take(&mut cx.state.call_site_frames);
        let saved_init_depths = std::mem::take(&mut cx.state.init_scope_depths);
        // One shared pass: the file-vs-harvest choice lives once in
        // `handlers::run_import` (parser-owned `StepKind::as_import`
        // classification), so the pre-pass cannot drift from
        // execution on what each shape runs.
        let pass_outcome = walk_live_top_level(&steps, &mut *cx, |cx, step| {
            if let Some(import) = step.kind.as_import() {
                super::handlers::run_import(import, cx)
            } else {
                Ok(())
            }
        });
        cx.state.scope_stack = saved_scope;
        cx.state.call_site_frames = saved_calls;
        cx.state.init_scope_depths = saved_init_depths;
        let _ = cx.state.module_stack.pop();
        pass_outcome?;
        // Phase 1 (validate plus collect, zero `functions`
        // mutation): every requested name resolves its live view,
        // bound gate, and bound body into a staging vec. A later
        // name failing leaves no partial registration behind: the
        // registry stays untouched until every name validates.
        let mut staged: Vec<StagedHarvest> = Vec::with_capacity(func_names.len());
        for name in func_names {
            // Harvest validity lives in `gate_harvested_name` (single
            // owner): unexported means private, undefined means no such
            // function. Both fail here, before anything registers.
            gate_harvested_name(&HarvestGateInput {
                kind: ExportKind::Func,
                exports: &exports,
                name,
                path,
                defined: harvest_defined_in_steps(ExportKind::Func, steps.as_ref(), name),
            })?;
            // Share the defining file's `top_funcs` body (allocated once
            // at load): harvesting clones the `Arc`, never the steps,
            // and borrows the spellings (no params/return clone per
            // func). Live-overload selection: disjoint guarded
            // top-level `FUNC`s share one export name, so the first
            // definition may be dead. Mirror dispatch (`live_top_func`):
            // the last overload whose guard passes against the defining
            // file's isolated seed envs wins. The pre-pass above
            // evaluates nested-import guards against the same seed, so
            // selection can never disagree with the recorded sites.
            // Falls back to the first def (fail-closed at the gate)
            // when no overload is live, preserving the previous
            // skipped-consulted behavior instead of silently dropping.
            let Some(def) = cx
                .state
                .modules
                .get(&key)
                .and_then(|record| record.top_funcs.get(name))
                .and_then(|defs| {
                    live_top_func(defs, &cx.state.seed)
                        .or_else(|| defs.first())
                        .map(|raw| HarvestedFuncView {
                            is_async: raw.is_async,
                            site: raw.site,
                        })
                })
                .or_else(|| {
                    steps
                        .iter()
                        .filter_map(|step| match &step.kind {
                            StepKind::FuncDef {
                                name: def_name,
                                is_async,
                                ..
                            } if def_name == name
                                && oxdock_parser::guard_option_allows(
                                    step.guard.as_ref(),
                                    &cx.state.seed,
                                ) =>
                            {
                                Some(HarvestedFuncView {
                                    is_async: *is_async,
                                    site: super::type_binder::def_site_from_step(step),
                                })
                            }
                            _ => None,
                        })
                        .next_back()
                })
                .or_else(|| {
                    steps.iter().find_map(|step| match &step.kind {
                        StepKind::FuncDef {
                            name: def_name,
                            is_async,
                            ..
                        } if def_name == name => Some(HarvestedFuncView {
                            is_async: *is_async,
                            site: super::type_binder::def_site_from_step(step),
                        }),
                        _ => None,
                    })
                })
            else {
                // Gated above: the scan already proved the def exists.
                // This preserves loud failure without restating it.
                return Err(import_diag::import_unknown_function(path, name));
            };
            let super::native::ResolvedFuncSig {
                params: resolved_params,
                return_tag,
            } = super::native::bound_func_sig_for_unit(cx.state, &key, name, def.site)?;
            // Bound-only registration: params and return come from the
            // compile-once bound header gated unit-scoped, never from
            // raw spellings. A miss fails closed above with no
            // spelling fallback.
            // Owner-tagged with the module: calls resolve names against
            // the shared store. The bound body resolves through the
            // same retained lookup the frame walk shares, so harvested
            // calls dispatch bound. A miss is a binder bug and fails
            // closed: no registration runs raw.
            let bound_body = cx
                .state
                .closure
                .bound_func_body(&key, name, def.site)
                .ok_or_else(|| import_diag::eval_closure_missing(&key))?;
            // Canonical return spelling renders from the bound tag, so
            // the registry never stores a raw spelling string.
            let return_spelling = oxdock_types::render_structural(&return_tag);
            staged.push(StagedHarvest {
                name: name.clone(),
                is_async: def.is_async,
                site: def.site,
                params: resolved_params,
                return_tag,
                return_spelling,
                bound_body,
            });
        }
        // Phase 2 (single-pass statefulness check): one walk over
        // `steps` for the whole directive, never one per function.
        // Phase 1 already ran the bound gate for every name, so a
        // skipped-consulted import still fails with its gate key
        // before the probe can preempt it; and the probe resolves the
        // defining file's own harvested types through the recorded
        // pre-pass sites. The file body never runs, so there is no
        // initialized state for harvested funcs to observe. Import
        // the file to share its module instead.
        if !func_names.is_empty()
            && let Some(offender) = super::static_check::harvest_touches_module(
                cx.state,
                &key,
                steps.as_ref(),
                func_names,
            )
            .map_err(|e| import_diag::import_failed_validation(path, e))?
        {
            return Err(import_diag::import_stateful_harvest(path, &offender));
        }
        // Phase 3 (commit): mutate `functions` only after the entire
        // directive validates. Re-imports skip already-registered
        // names, so shared views stay idempotent. The guard reads
        // the canonical file key, never the importer alias.
        for item in staged {
            match alias {
                Some(_) => {
                    let canonical = super::native::file_func_key(&key, &item.name);
                    if cx.state.functions.get(&canonical).is_none() {
                        cx.state.functions.define_file_func(
                            &item.name,
                            &item.params,
                            item.return_tag.clone(),
                            &item.return_spelling,
                            item.is_async,
                            item.bound_body,
                            &key,
                            item.site,
                        )?;
                    }
                }
                None => {
                    if cx.state.functions.get(&item.name).is_none() {
                        cx.state.functions.define_script(
                            &item.name,
                            &item.params,
                            item.return_tag.clone(),
                            &item.return_spelling,
                            item.is_async,
                            item.bound_body,
                            Some(key.as_str()),
                            None,
                            item.site,
                        )?;
                    }
                }
            }
        }
        // Explicit TYPE harvests: gate against `EXPORT TYPE`.
        // Harvesting an unexported type fails here, before anything
        // registers. Visibility and collisions ride the executed site
        // recorded below, so no per-name persist here.
        {
            for name in type_names {
                // Same single owner as funcs above: gate first. The
                // alias fetch below cannot miss (gated), but keeps loud
                // failure instead of restating the scan.
                gate_harvested_name(&HarvestGateInput {
                    kind: ExportKind::Type,
                    exports: &exports,
                    name,
                    path,
                    defined: harvest_defined_in_steps(ExportKind::Type, steps.as_ref(), name),
                })?;
                if !aliases.contains_key(name) {
                    return Err(import_diag::import_unknown_type(path, name, None));
                }
            }
        }
        // Record the executed site only after every gate above
        // succeeded: export failures return before this point, so the
        // executed set never carries a failed harvest. Raw aliases for
        // the defining file are populated above, so the collision check
        // observes real spellings instead of empty fallbacks. Routing
        // observes the restored caller scopes, exactly as if recorded
        // before the push, and the alias stays known for later steps
        // (zero-function harvests leave no registry keys, so only this
        // record keeps the alias visible through the projection).
        {
            let site_key = super::closure::ImportSiteKey::FileHarvest {
                path: path.to_string(),
                alias: alias.map(|s| s.to_string()),
                funcs: func_names.to_vec(),
                types: type_names.to_vec(),
            };
            record_executed_import_site(cx.state, &importer_unit, Some(site_key))?;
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
/// Single owner for harvest collision: same raw re-imports compare by
/// shape (identical or unknown stays idempotent, distinct collides);
/// different raws with the same resolved shape stay idempotent, else
/// collide. Site recording funnels here so the rule cannot drift.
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
    // loop in `import_funcs` shares `walk_live_top_level` below.
    walk_live_top_level(steps, cx, |cx, step| {
        // Single payload owner (`StepKind::as_import`, shared with
        // `import_parts`): the `ImportFile` / `ImportFuncs` match
        // lives once in the parser, so the pre-pass never restates
        // the discriminant to read payloads. `Full` records nothing
        // here (only harvests persist); `Harvest` persists the file's
        // own type harvests under its defining key. Exhaustive with
        // no wildcard and zero `unreachable!()`: a future import
        // shape fails compilation at this match.
        let Some(import) = step.kind.as_import() else {
            return Ok(());
        };
        match import {
            oxdock_parser::StepImport::Full { .. } => Ok(()),
            oxdock_parser::StepImport::Harvest {
                path,
                alias,
                func_names,
                type_names,
            } => record_own_harvest_import(cx, owner_unit, path, alias, func_names, type_names),
        }
    })
}

/// Lexical top-level pass over flat steps: consumes the closure
/// top-level iterator plus the `pre_pass_live` liveness gate,
/// invoking `visit` once per live top-level step. Single consumer
/// shared by the `import_funcs` nested-import loop and
/// `resolve_own_type_harvests_inner`, so the pre-pass cannot record
/// or run what init will never run: block-nested imports run when
/// their block executes at init, dead guards never execute.
/// Marker arithmetic lives once in `super::closure::flat_top_level_steps`.
/// Unit-tested directly (`walk_live_top_level_skips_nested_and_dead_steps`).
pub(crate) fn walk_live_top_level<P: ProcessManager>(
    steps: &[Step],
    cx: &mut StepCtx<'_, P>,
    mut visit: impl FnMut(&mut StepCtx<'_, P>, &Step) -> DiagnosticResult<()>,
) -> DiagnosticResult<()> {
    for step in super::closure::flat_top_level_steps(steps) {
        if pre_pass_live(cx, step) {
            visit(cx, step)?;
        }
    }
    Ok(())
}

/// Pre-pass liveness gate called once per step by
/// `walk_live_top_level`: statically dead guards (`[os:windows]`
/// off-host) never execute, and guards false against the target
/// module's isolated seed envs skip exactly like init execution
/// does (`ensure_module_init` resets to the seed before running
/// the body, so caller ambient never flows in).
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
    // permanent host deps too: mark the owner's `HostModule` sites
    // executed so harvested FUNCs resolve host types at call time.
    // Opaque markers are no-ops. Single owner
    // (`is_bare_module_parts`) for the shape.
    if oxdock_parser::is_bare_module_parts(
        harvest_path,
        harvest_alias,
        harvest_funcs,
        harvest_types,
    ) {
        if cx.state.module_table.modules.contains_key(harvest_path) {
            mark_owner_sites_executed(cx.state, owner_unit, |sited| {
                matches!(
                    &sited.directive,
                    super::closure::ImportDirective::HostModule { host, .. }
                    if host == harvest_path && sited.is_unit_top
                )
            })?;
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
            // dependencies too: mark the owner's `HostTypes` sites
            // executed so harvested FUNCs resolve at call time.
            // Builtins need no site (global), but marking is harmless.
            mark_owner_sites_executed(cx.state, owner_unit, |sited| {
                matches!(
                    &sited.directive,
                    super::closure::ImportDirective::HostTypes {
                        host,
                        alias,
                        types,
                        ..
                    } if host == harvest_path
                        && alias.as_deref() == harvest_alias
                        && types.as_slice() == harvest_types
                        && sited.is_unit_top
                )
            })?;
            return Ok(());
        }
    }
    let harvested = load_import(cx.state, harvest_path)?;
    let file_aliases =
        super::typing::collect_type_aliases(harvested.steps.as_ref(), &cx.state.type_env)?;
    for name in harvest_types {
        // Same single owner as `import_funcs`: gate first, persist
        // after. The fetch below cannot miss (gated), but keeps loud
        // failure instead of restating the scan.
        gate_harvested_name(&HarvestGateInput {
            kind: ExportKind::Type,
            exports: &harvested.exports,
            name,
            path: harvest_path,
            defined: harvest_defined_in_steps(ExportKind::Type, harvested.steps.as_ref(), name),
        })?;
        if !file_aliases.contains_key(name) {
            return Err(import_diag::import_unknown_type(harvest_path, name, None));
        }
    }
    // Persist the defining file's raw aliases before any site becomes
    // visible: transitive owner harvests otherwise project empty raw
    // targets in bindings and collision checks.
    cx.state
        .set_raw_aliases_for_unit(&harvested.resolved.display(), file_aliases);
    // A file's own harvests are its permanent dependencies: mark the
    // owner's `FileHarvest` sites executed so later calls serve from
    // them after the importer's blocks unwind.
    mark_owner_sites_executed(cx.state, owner_unit, |sited| {
        matches!(
            &sited.directive,
            super::closure::ImportDirective::FileHarvest {
                path,
                alias,
                funcs,
                types,
                ..
            } if path == harvest_path
                && alias.as_deref() == harvest_alias
                && funcs.as_slice() == harvest_funcs
                && types.as_slice() == harvest_types
                && sited.is_unit_top
        )
    })?;
    Ok(())
}

/// Mark matching owner-unit directive sites executed (unit-top only):
/// the owner's permanent dependencies for harvested FUNCs. Collision
/// checks run per site against the pre-insert visible set, so same
/// key/different shape still fails closed. Single owner for the
/// owner-site write; importers route through `record_executed_import_site`.
fn mark_owner_sites_executed<P: ProcessManager>(
    state: &mut ExecState<P>,
    owner_unit: &str,
    matches: impl Fn(&super::closure::SitedDirective) -> bool,
) -> DiagnosticResult<()> {
    let targets: Vec<super::closure::SitedDirective> = {
        let empty: Vec<super::closure::SitedDirective> = Vec::new();
        let directives = state.closure.directives.get(owner_unit).unwrap_or(&empty);
        directives
            .iter()
            .filter(|sited| matches(sited))
            .cloned()
            .collect()
    };
    for sited in targets {
        let executed = executed_import_sites_for_unit(state, owner_unit);
        if executed.contains(&sited.site) {
            continue;
        }
        // Collision reads ride the single-name projection (one entry
        // per new harvest key), never a full-map rebuild per site.
        let query = super::state::HarvestQuery {
            snapshot: &state.type_env,
            unit: owner_unit,
            executed: &executed,
        };
        check_site_harvest_collision(state, &sited, &query)?;
        state
            .executed_import_sites
            .entry(owner_unit.to_string())
            .or_default()
            .insert(sited.site);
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
    // Lexical isolation for the init body: park the importer's
    // cursor so body markers resolve under the module's own graph
    // instead of the caller's frames. Restored after the init frame
    // pops below; error paths abort the run, so a leaked park cannot
    // observe stale scopes.
    let parked_cursor = cx.state.park_scope_cursor();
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
        // Lexical isolation for the init body: the module root is
        // seeded live (never cleared, see `pop_scope`) and the init
        // frame pushes onto the empty cursor so body markers resolve
        // under it. Restored after the init frame pops below.
        cx.state.seed_unit_root(key);
        match cx.state.closure.scopes.get(key).map(|graph| graph.root) {
            Some(root) => cx.state.push_mapped_scope(key, root),
            None => cx.state.push_scope(),
        }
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
        // Bound init bodies dispatch through the retained per-unit
        // steps (length and needle bookkeeping ride the raw slice).
        // Misses (never-bound units) and length divergence fail
        // closed before any init step runs; no raw fallback. The
        // `Arc` clone keeps the bound slice alive while the state
        // borrows mutably below. Errors funnel through the shared
        // unwind below (never early `return`), so failures never
        // leak init state into the importer.
        let flow = (|| {
            let retained = Arc::clone(&cx.state.closure);
            let bound = retained
                .steps
                .get(key)
                .ok_or_else(|| super::diagnostics::eval_closure_missing(key))?;
            super::steps::execute_bound_program(super::steps::BoundProgramArgs {
                state: cx.state,
                process: cx.process,
                bound,
                stdin: cx.stdin.clone(),
                expose_stdin: false,
                out: cx.out.clone(),
                err: cx.err.clone(),
                out_pipe: cx.out_pipe.clone(),
                stdin_pipe: cx.stdin_pipe.clone(),
                wait_at_end: false,
            })
        })();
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
            envs: Arc::new(module_env),
            inherit_names: Arc::from(inherit_names),
            selection: init_selection,
            cwd: init_cwd,
        });
        Ok(value)
    })();
    let pop_res = cx.state.pop_scope();
    // Restore the importer's lexical cursor parked before the init
    // frame pushed: init-body markers resolved under the module
    // root, and the caller never observes the module's scopes.
    cx.state.restore_scope_cursor(parked_cursor);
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
    // Per-unit raw aliases isolate by construction: the file's defs live
    // under its own key, exports persist under the importer, so no
    // save/restore crosses the boundary.
    // Phase 1 (no pushes): validate, record sites, init, register views.
    // Init runs before view registration so exported `FUNC` signatures
    // referencing host types (`TEST::TAG`) or the file's own harvested
    // bare types resolve against projected sites plus retained edges.
    // Cached re-imports reuse executed sites and skip execution. Runs
    // on every import so new sites attach and bodies re-check.
    let aliases = super::typing::collect_type_aliases(steps.as_ref(), &cx.state.type_env)?;
    cx.state.set_raw_aliases_for_unit(&key, aliases.clone());
    // Record under the importing unit for the runtime placeholder gate:
    // zero-function imports leave no registry keys, so only this record
    // keeps the alias known (mirrors static `imported_aliases`).
    // Recorded after the alias collection above succeeds, so a broken
    // export never pollutes the executed set, and collision checks for
    // qualified `ALIAS::TYPE` entries observe populated raw aliases.
    let site_key = super::closure::ImportSiteKey::FileFull {
        path: path.to_string(),
        alias: alias.to_string(),
    };
    record_active_import_site(cx.state, Some(site_key))?;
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
        let outcome = ensure_module_init(cx, &key, &resolved, steps.as_ref(), path);
        // Re-apply the file's own harvests after the init restore: the
        // restore drops everything but exports, while harvested funcs
        // persist through the registry. Types persist like funcs do, so
        // the file's bodies resolve at call time exactly as validated.
        if outcome.is_ok() {
            resolve_own_type_harvests(cx, steps.as_ref(), &resolved)?;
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
        // Live-overload registration: disjoint guarded top-level
        // `FUNC`s share one export name, so the first parsed step may
        // be dead. The executed definition (sealed jail from
        // `ensure_module_init`) wins; without a sealed def, the last
        // overload whose guard passes against the module's initialized
        // envs wins. Registering the first step unconditionally would
        // bind the dead overload and fail its gate. Falls back to the
        // first parsed step (fail-closed at the gate) when no overload
        // is live, preserving the previous behavior for all-dead
        // definitions instead of silently dropping the export.
        let init_envs = cx
            .state
            .modules
            .get(&key)
            .and_then(|record| record.init.as_ref())
            .map(|init| std::sync::Arc::clone(&init.envs));
        for name in exports.funcs.iter() {
            {
                let canonical = super::native::file_func_key(&key, name);
                if cx.state.functions.get(&canonical).is_some() {
                    continue;
                }
            }
            let selected: Option<(bool, super::type_binder::DefSite)> = cx
                .state
                .modules
                .get(&key)
                .and_then(|record| record.top_funcs.get(name))
                .and_then(|defs| {
                    if let Some(raw) = defs.iter().rev().find(|raw| raw.jail.is_some()) {
                        return Some((raw.is_async, raw.site));
                    }
                    init_envs.as_ref().and_then(|envs| {
                        live_top_func(defs, &**envs).map(|raw| (raw.is_async, raw.site))
                    })
                })
                .or_else(|| {
                    init_envs.as_ref().and_then(|envs| {
                        steps
                            .iter()
                            .filter_map(|step| match &step.kind {
                                StepKind::FuncDef {
                                    name: def_name,
                                    is_async,
                                    ..
                                } if def_name == name
                                    && oxdock_parser::guard_option_allows(
                                        step.guard.as_ref(),
                                        &**envs,
                                    ) =>
                                {
                                    Some((*is_async, super::type_binder::def_site_from_step(step)))
                                }
                                _ => None,
                            })
                            .next_back()
                    })
                })
                .or_else(|| {
                    steps.iter().find_map(|step| match &step.kind {
                        StepKind::FuncDef {
                            name: def_name,
                            is_async,
                            ..
                        } if def_name == name => {
                            Some((*is_async, super::type_binder::def_site_from_step(step)))
                        }
                        _ => None,
                    })
                });
            let Some((is_async, site)) = selected else {
                continue;
            };
            {
                let canonical = super::native::file_func_key(&key, name);
                if cx.state.functions.get(&canonical).is_none() {
                    // Bound-only registration (Cut 5b): the site comes
                    // from the live definition, but params and return come
                    // from the compile-once bound signature. A miss
                    // fails closed: no spelling re-resolve.
                    let super::native::ResolvedFuncSig {
                        params: resolved_params,
                        return_tag,
                    } = super::native::bound_func_sig_for_unit(cx.state, &key, name, site)?;
                    // Share the defining file's `top_funcs` body for this
                    // exact definition site. The bound body resolves
                    // through the same retained lookup the frame walk
                    // shares, so file calls dispatch bound.
                    let bound_body = cx
                        .state
                        .closure
                        .bound_func_body(&key, name, site)
                        .ok_or_else(|| import_diag::eval_closure_missing(&key))?;
                    let return_spelling = oxdock_types::render_structural(&return_tag);
                    cx.state.functions.define_file_func(
                        name,
                        &resolved_params,
                        return_tag,
                        &return_spelling,
                        is_async,
                        bound_body,
                        &key,
                        site,
                    )?;
                    // Init ran before registration, so the `seal_canonical_jail`
                    // hook in definition execution missed the canonical slot
                    // (it only seals existing entries). Copy the sealed
                    // definition-site jail from the file frame (`top_funcs`)
                    // so qualified calls restore the same site as frame-walk
                    // hits. The frame holds the jail sealed during init;
                    // the canonical starts `None` by construction.
                    // Prefer the selected overload's own jail so a dead
                    // overload's jail (none: it never executed) can never
                    // leak onto the live registration.
                    if let Some(tops) = cx
                        .state
                        .modules
                        .get(&key)
                        .and_then(|record| record.top_funcs.get(name))
                    {
                        let jailed = tops
                            .iter()
                            .find(|raw| raw.site == site && raw.jail.is_some())
                            .or_else(|| tops.iter().find(|raw| raw.jail.is_some()));
                        if let Some(raw) = jailed
                            && let Some(jail) = raw.jail.clone()
                        {
                            cx.state.functions.seal_canonical_jail(&canonical, jail);
                        }
                    }
                }
            }
        }
    }
    // Qualified `ALIAS::TYPE` introspection and collision checks read
    // the retained-to-binding projection, so no per-name persist here.
    // Bare resolution needs no persistence: qualified reads resolve in
    // the defining unit.
    Ok(init_value)
}

/// One site importing a file in the closure (#115): the alias it
/// registers under (`None` for bare harvests) and the harvested names
/// (`None` for whole-file imports, which register everything).
/// Func and type harvests track separately so `IMPORT [TYPE T, FUNC F
/// FROM "f"]` gates each kind against its own export list.
#[derive(Debug, Clone)]
pub struct ClosureSite {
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
/// `steps` is `Arc`-shared with the module registry record: diamond
/// sites share the pointer, never the step vector.
#[derive(Debug, Clone)]
pub struct ClosureFile {
    pub key: String,
    pub path: String,
    pub dir: GuardedPath,
    pub steps: Arc<[Step]>,
    /// Bound mirror of `steps`, backfilled by `compile_closure` once
    /// every file unit binds. Empty during expansion.
    pub bound_steps: Arc<[super::type_binder::BoundStep]>,
    pub exports: Exports,
    pub sites: Vec<ClosureSite>,
}

/// Expand the transitive import closure without executing anything:
/// every file reachable from `steps` through `ImportFile`/`ImportFuncs`
/// steps, including conditional ones (validation is conservative).
/// Cycles and depth overflow fail here, before the first step runs.
/// Parsed bodies land in the run's module registry, so execution reuses
/// them instead of re-reading.
/// Test seam over the builder: the expansion pin path. Production
/// builds consume `ClosureBuilder::build` directly.
#[cfg(test)]
pub(crate) fn expand_import_closure<P: ProcessManager>(
    state: &mut ExecState<P>,
    steps: &[Step],
) -> DiagnosticResult<Vec<ClosureFile>> {
    Ok(super::closure::ClosureBuilder::build(state, steps)?.files)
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
    // Expression-inline blocks lower as steps at runtime, so the walk
    // binds them before arm bodies, matching the lowering's
    // all-exprs-then-bodies order. Only top-level blocks are listed
    // here (a block interior walks recursively when its body is
    // visited); deeper nesting inside collection literals is collected
    // through the same immediate-expression order the lowering
    // consumes, so `(0, 0)` repeats resolve in walk order.
    let mut expr_blocks: Vec<&[Step]> = Vec::new();
    kind.walk_exprs(&mut |expr| collect_top_block_bodies(expr, &mut expr_blocks));
    if !expr_blocks.is_empty() {
        let mut full = std::mem::take(&mut expr_blocks);
        full.extend(out);
        out = full;
    }
    // Legacy direct shapes stay covered by the generic collector above
    // (`Bind`/`Set`/`Return`/`Call` direct blocks ride `walk_exprs`),
    // so no second push here: one owner for expression blocks.
    out
}

/// Top-level inline block bodies inside one immediate expression:
/// a direct `Block` names its body and stops (its interior walks
/// recursively), while composite expressions recurse into their
/// children in the same order the lowering consumes them.
pub(crate) fn collect_top_block_bodies<'a>(
    expr: &'a oxdock_parser::Expr,
    out: &mut Vec<&'a [oxdock_parser::Step]>,
) {
    match expr {
        oxdock_parser::Expr::Block(body) => {
            out.push(body);
        }
        oxdock_parser::Expr::Call { args, .. } => {
            for arg in args {
                collect_top_block_bodies(arg, out);
            }
        }
        oxdock_parser::Expr::List(items) => {
            for item in items {
                collect_top_block_bodies(item, out);
            }
        }
        oxdock_parser::Expr::Map(entries) => {
            for (_, value) in entries {
                collect_top_block_bodies(value, out);
            }
        }
        oxdock_parser::Expr::Compare { left, right, .. }
        | oxdock_parser::Expr::Arithmetic { left, right, .. }
        | oxdock_parser::Expr::Logical { left, right, .. } => {
            collect_top_block_bodies(left, out);
            collect_top_block_bodies(right, out);
        }
        oxdock_parser::Expr::Not(inner) => collect_top_block_bodies(inner, out),
        _ => {}
    }
}

/// Record an import site, deduping identical sites (diamonds share one
/// module record; each alias is a view onto it). `exports` rides
/// with the first site; every site loads the same parsed body.
pub(crate) fn record_site(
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
            steps: Arc::clone(&target.body),
            bound_steps: Arc::from([]),
            exports: target.exports.clone(),
            sites: vec![site],
        }),
    }
}
/// One resolved import target during expansion: the file, its parsed
/// body, its `EXPORT` metadata (func plus type visibility gates, const
/// forwarding), and the directory nested imports resolve against.
/// `body` is `Arc`-shared with the module registry record, never
/// cloned per expansion site.
pub(crate) struct ExpandedImport {
    pub resolved: GuardedPath,
    pub body: Arc<[Step]>,
    pub exports: Exports,
    pub nested: GuardedPath,
}

/// Load one import target during expansion. The file must exist when
/// the run starts: there is no deferred path. A script cannot
/// generate-then-import; analysis requires bytes, and bytes that do
/// not exist yet cannot be checked. Guard, cycle, depth, and absence
/// failures are all hard, before the first step runs.
pub(crate) fn expand_load<P: ProcessManager>(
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
/// `pub(super)` so the `exec` test suite can drive the production
/// loader twice and pin cache-hit `Arc` sharing.
pub(super) fn load_import<P: ProcessManager>(
    state: &mut ExecState<P>,
    path: &str,
) -> DiagnosticResult<LoadedFile> {
    let base = import_base(state);
    let stack = state.import_stack.clone();
    load_file(state, &base, &stack, path)
}

/// One resolved import target: the file, its parsed body, and its
/// `EXPORT` visibility gates. `steps` is `Arc`-shared: cache hits
/// clone the pointer, never the step vector.
pub(super) struct LoadedFile {
    resolved: GuardedPath,
    pub(super) steps: Arc<[Step]>,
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
            steps: Arc::clone(&record.steps),
            exports: record.exports.clone(),
        });
    }
    let bytes = read_import_bytes(state.fs.as_ref(), &resolved)
        .map_err(|e| import_diag::import_cannot_read(path, &e))?;
    let text = std::str::from_utf8(&bytes).map_err(|e| import_diag::import_bad_utf8(path, &e))?;
    let table = state.module_table.clone();
    let mut reserved = super::native::builtin_function_names();
    reserved.extend(table.reserved_base_names());
    // Cut 5b seam: module source parses through the binder-owned
    // entry, never by naming the parser directly from the executor.
    let parsed = super::type_binder::parse_import_module(text, reserved, table)
        .map_err(|e| import_diag::import_parse_failed(path, &e))?;
    let top_funcs = collect_top_funcs(&parsed.steps);
    let shared: Arc<[Step]> = Arc::from(parsed.steps);
    state.modules.insert(
        key,
        super::state::ModuleRecord {
            steps: Arc::clone(&shared),
            bound_steps: Arc::from([]),
            exports: parsed.exports.clone(),
            init: None,
            top_funcs,
        },
    );
    Ok(LoadedFile {
        resolved,
        steps: shared,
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

/// Unit key for entry steps. File keys are resolved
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
            ..
        } = &step.kind
        {
            out.entry(name.clone()).or_default().push(RawFuncDef {
                params: params.clone(),
                return_spelling: return_type.clone(),
                is_async: *is_async,
                guard: step.guard.clone(),
                jail: None,
                site: super::type_binder::def_site_from_step(step),
            });
        }
    }
    out
}

/// Live top-level def of one file frame (#322): last definition wins,
/// gated definitions filtered against the live env. Mirrors the
/// previous scan's forward-overwrite order exactly. Borrows the
/// winning overload (body shared by `Arc` at the use site) instead
/// of cloning params/guard strings per dispatch.
pub(super) fn live_top_func<'a>(
    defs: &'a [RawFuncDef],
    envs: &impl oxdock_parser::EnvLookup,
) -> Option<&'a RawFuncDef> {
    let mut found = None;
    for def in defs {
        if oxdock_parser::guard_option_allows(def.guard.as_ref(), envs) {
            found = Some(def);
        }
    }
    found
}

/// One script resolution site (#322): the single frame walk both
/// the runtime dispatcher and the expression router share, so they
/// can never disagree. `Live` carries its entry (already `Arc`-shared
/// bodies); `File` borrows the defining file's `top_funcs` overload
/// (body `Arc`-cloned at entry construction), so dispatch never clones
/// params/guard strings.
pub(super) enum ScriptSite<'a, P: ProcessManager> {
    /// Live nested definition from scope frames (covers entry
    /// top-level and nested defs positionally).
    Live(super::native::FuncEntry<P>),
    /// Owning-file top-level definition: raw def plus the defining
    /// unit key for jail attribution (`None` for the entry unit,
    /// whose calls push no module context).
    File {
        raw: &'a RawFuncDef,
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

impl<'a, P: ProcessManager> super::native::FuncFrameView for RuntimeFrame<'a, P> {
    type Hit = ScriptSite<'a, P>;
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
        // Sited harvests only: the closure is authoritative. Retained
        // edges carry their own `ImportSiteId`, filtered by the
        // executed set (unit-top bits plus live scope frames), so
        // skipped `[env:...]` guards and out-of-scope harvests never
        // resolve. Harvests survive init pops through the executed
        // site set, never through scope frames.
        let executed = executed_import_sites_for_unit(self.state, unit);
        let defining = self
            .state
            .closure
            .find_executed_harvest(unit, &executed, base)?;
        let raw = self
            .state
            .modules
            .get(defining)
            .and_then(|r| r.top_funcs.get(base))
            .and_then(|defs| defs.first())?;
        Some(ScriptSite::File {
            raw,
            unit: Some(defining.to_string()),
        })
    }
}

/// Single frame walk for bare and `SCRIPT::` call spellings (#322):
/// nested frames down to the call/init floor, then the owning file
/// frame (entry included via its precomputed index), then the sited
/// harvest edges. Caller frames below the floor are
/// unreachable by construction; at entry the live frames hold only
/// entry-owned and explicitly harvested defs (inits pop). Qualified
/// non-`SCRIPT` spellings and canonical matches never reach here:
/// the caller handles those through the alias matcher first.
/// Returns `None` when only hosts/natives (or nothing) answer.
pub(super) fn find_script_site<'a, P: ProcessManager>(
    state: &'a ExecState<P>,
    name: &str,
) -> DiagnosticResult<Option<ScriptSite<'a, P>>> {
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
/// Innermost call-frame view for one unit: the call frame at or
/// below the current scope depth wins (live: it merges and bounds
/// scope frames to its own invocation), while a deeper frame from a
/// forked child only lends inherited visibility without bounding.
/// Returns the merged executed site bits and the live floor. Single
/// owner for the floor rule, so alias targets, harvest visibility,
/// and site visibility can never disagree on what a callee sees.
fn call_frame_view<P: ProcessManager>(
    state: &ExecState<P>,
    unit: &str,
) -> (super::closure::ImportSiteSet, usize) {
    let mut out_sites = super::closure::ImportSiteSet::new();
    let mut floor = 0;
    let mut inherited_sites: Option<&super::closure::ImportSiteSet> = None;
    for frame in state.call_site_frames.iter().rev() {
        if frame.unit == unit {
            if frame.depth <= state.scope_stack.len() {
                for site in frame.sites.iter() {
                    out_sites.insert(site);
                }
                floor = frame.depth;
                inherited_sites = None;
                break;
            }
            inherited_sites.get_or_insert(&frame.sites);
        }
    }
    if let Some(sites) = inherited_sites {
        for site in sites.iter() {
            out_sites.insert(site);
        }
    }
    (out_sites, floor)
}

/// Executed import sites visible to one unit right now: unit-top
/// executed bits, plus the innermost live call frame's bits, plus
/// live block-level site frames at or above the call floor.
/// Mirrors `unit_alias_targets` merging (scope frames bounded by the
/// same floor), so site-filtered introspection agrees with name
/// resolution on what the unit sees.
pub(crate) fn executed_import_sites_for_unit<P: ProcessManager>(
    state: &ExecState<P>,
    unit: &str,
) -> super::closure::ImportSiteSet {
    let mut out = state
        .executed_import_sites
        .get(unit)
        .cloned()
        .unwrap_or_default();
    let (call_sites, live_floor) = call_frame_view(state, unit);
    for site in call_sites.iter() {
        out.insert(site);
    }
    for frame in &state.scope_site_frames {
        if frame.unit == unit && frame.depth >= live_floor {
            for site in frame.sites.iter() {
                out.insert(site);
            }
        }
    }
    out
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
    let executed = executed_import_sites_for_unit(state, unit);
    let scope = super::state::HarvestSiteScope {
        unit,
        executed: &executed,
    };
    state.closure.harvest_names_for_executed(&scope)
}

/// Directive-times-sites alias projection: executed `ImportSiteId`
/// bits filtered through the unit's compile-once `SitedDirective`
/// list produce live `AliasTargets`. Single owner for the
/// site-to-target rule so runtime reads never restate the directive
/// match arms. File directives use the compile-once `defining` key
/// (host fallback when `None`); host directives use their module;
/// bare harvests contribute no alias. Guards stay `None`: executed
/// imports already passed, so they are unconditional here.
pub(crate) fn alias_targets_through_sites(
    directives: &[super::closure::SitedDirective],
    executed: &super::closure::ImportSiteSet,
) -> super::native::AliasTargets {
    use super::closure::ImportDirective;
    let mut out: super::native::AliasTargets = HashMap::new();
    for sited in directives {
        if !executed.contains(&sited.site) {
            continue;
        }
        match &sited.directive {
            ImportDirective::HostModule { host, .. } => {
                out.entry(host.clone())
                    .or_default()
                    .push(super::native::AliasTarget {
                        file: None,
                        host: Some(host.clone()),
                        guard: None,
                        allowed: None,
                    });
            }
            ImportDirective::HostTypes {
                host, alias, types, ..
            } => {
                let Some(alias) = alias else {
                    continue;
                };
                out.entry(alias.clone())
                    .or_default()
                    .push(super::native::AliasTarget {
                        file: None,
                        host: Some(host.clone()),
                        guard: None,
                        allowed: Some(types.clone()),
                    });
            }
            ImportDirective::FileFull { path, alias, .. } => {
                let defining = sited.defining.clone();
                let host = if defining.is_none() {
                    Some(path.clone())
                } else {
                    None
                };
                out.entry(alias.clone())
                    .or_default()
                    .push(super::native::AliasTarget {
                        file: defining,
                        host,
                        guard: None,
                        allowed: None,
                    });
            }
            ImportDirective::FileHarvest {
                path, alias, types, ..
            } => {
                let Some(alias) = alias else {
                    continue;
                };
                let defining = sited.defining.clone();
                let host = if defining.is_none() {
                    Some(path.clone())
                } else {
                    None
                };
                let allowed = if host.is_some() && !types.is_empty() {
                    Some(types.clone())
                } else {
                    None
                };
                out.entry(alias.clone())
                    .or_default()
                    .push(super::native::AliasTarget {
                        file: defining,
                        host,
                        guard: None,
                        allowed,
                    });
            }
        }
    }
    out
}

/// Alias-visible executed sites for one unit: unit-top bits plus the
/// innermost live call frame's bits plus block-level site frames
/// strictly deeper than the call floor. Mirrors the old
/// `unit_alias_targets` floor (`>`), so caller block imports never
/// leak into a same-unit callee while the body's own blocks stay
/// visible. Single owner for the alias floor; harvest/site reads use
/// the inclusive (`>=`) set instead.
pub(crate) fn alias_visible_sites_for_unit<P: ProcessManager>(
    state: &ExecState<P>,
    unit: &str,
) -> super::closure::ImportSiteSet {
    let mut out = state
        .executed_import_sites
        .get(unit)
        .cloned()
        .unwrap_or_default();
    let (call_sites, live_floor) = call_frame_view(state, unit);
    for site in call_sites.iter() {
        out.insert(site);
    }
    for frame in &state.scope_site_frames {
        if frame.unit == unit && frame.depth > live_floor {
            for site in frame.sites.iter() {
                out.insert(site);
            }
        }
    }
    out
}

pub(crate) fn unit_alias_targets<P: ProcessManager>(
    state: &ExecState<P>,
    unit: &str,
) -> super::native::AliasTargets {
    let empty: Vec<super::closure::SitedDirective> = Vec::new();
    let directives = state.closure.directives.get(unit).unwrap_or(&empty);
    let visible = alias_visible_sites_for_unit(state, unit);
    alias_targets_through_sites(directives, &visible)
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

/// Record one executed import under the importing unit. Inside a
/// function body the record lands on the innermost call frame for the
/// active unit when executing at the call's own top level (scope depth
/// equals the frame's entry depth), never the shared unit-top map, so
/// sibling and caller scopes stay isolated. Inside a lexical block
/// (`IF`/`FOR`/`WHILE`/`SWITCH`/...) the record lands on the
/// innermost scope frame for the active unit at the current scope
/// depth, unwinding with the block on scope exit, including blocks
/// nested in function bodies. A module init's own top level and the
/// entry top level land on the unit-top map. Runtime imports execute
/// unconditionally once taken, so they record no guard.
/// `site_key` carries the structural import key for executed-site
/// tracking (`None` only where no directive exists).
pub(crate) fn record_active_import_site<P: ProcessManager>(
    state: &mut ExecState<P>,
    site_key: Option<super::closure::ImportSiteKey>,
) -> DiagnosticResult<()> {
    let unit = active_unit_key(state);
    record_executed_import_site(state, &unit, site_key)
}

/// One routing decision for an executed import: the innermost live
/// call frame for the unit at entry depth, else the live block
/// scope, else the unit-top map. Single owner for the 3-way rule;
/// alias targets and site bits both route through it.
enum ImportRoute {
    Call(usize),
    Scope,
    UnitTop,
}

fn import_route<P: ProcessManager>(state: &ExecState<P>, unit: &str) -> ImportRoute {
    let depth = state.scope_stack.len();
    if let Some(idx) = state
        .call_site_frames
        .iter()
        .rposition(|frame| frame.unit == unit && frame.depth == depth)
    {
        return ImportRoute::Call(idx);
    }
    if !state.scope_stack.is_empty() && !state.init_scope_depths.contains(&depth) {
        return ImportRoute::Scope;
    }
    ImportRoute::UnitTop
}

/// Record one executed import site under the unit's 3-way routing:
/// call frame at entry depth, live scope frame, or unit-top set.
/// The site lookup uses the routing's own scope flag, so lookup
/// and store can never disagree. Exact structural key only (subset
/// matching would light sibling directives); callers pass the full
/// step key.
/// Record one executed import site under the unit's 3-way routing:
/// call frame at entry depth, live scope frame, or unit-top set.
/// The site lookup uses the routing's own scope flag, so lookup
/// and store can never disagree. Exact structural key only (subset
/// matching would light sibling directives); callers pass the full
/// step key. Harvest collisions (same bare or qualified key with a
/// different defining-namespace shape) fail closed here, so block
/// shadowing with a different shape never silences the old error.
pub(crate) fn record_executed_import_site<P: ProcessManager>(
    state: &mut ExecState<P>,
    unit: &str,
    site_key: Option<super::closure::ImportSiteKey>,
) -> DiagnosticResult<()> {
    let Some(key) = site_key.as_ref() else {
        return Ok(());
    };
    let route = import_route(state, unit);
    let unit_top = matches!(route, ImportRoute::UnitTop);
    // Borrow the directive list before mutating frame stores: the
    // lookup only reads, and cloning per executed IMPORT would
    // allocate on the hot path.
    let (site, sited) = {
        let empty: Vec<super::closure::SitedDirective> = Vec::new();
        let directives = state.closure.directives.get(unit).unwrap_or(&empty);
        let Some(site) = super::closure::find_import_site(directives, key, unit_top) else {
            return Ok(());
        };
        let Some(sited) = directives.iter().find(|s| s.site == site).cloned() else {
            return Ok(());
        };
        (site, sited)
    };
    // Harvest collision gate: same key with a different shape fails,
    // mirroring the old per-name insert checks. Existing bindings come
    // from the pre-insert executed set (new site not yet visible), so
    // a new edge never shadows itself into silence.
    {
        let executed = executed_import_sites_for_unit(state, unit);
        // New site already executed (re-import): idempotent, no check.
        if !executed.contains(&site) {
            // Collision reads ride the single-name projection (one
            // entry per new harvest key), never a full-map rebuild
            // per import record.
            let query = super::state::HarvestQuery {
                snapshot: &state.type_env,
                unit,
                executed: &executed,
            };
            check_site_harvest_collision(state, &sited, &query)?;
        }
    }
    match route {
        ImportRoute::Call(idx) => {
            state.call_site_frames[idx].sites.insert(site);
        }
        ImportRoute::Scope => {
            let depth = state.scope_stack.len();
            if let Some(frame) = state
                .scope_site_frames
                .iter_mut()
                .rev()
                .find(|frame| frame.depth == depth && frame.unit == unit)
            {
                frame.sites.insert(site);
            } else {
                let mut sites = super::closure::ImportSiteSet::new();
                sites.insert(site);
                state.scope_site_frames.push(ScopeSiteFrame {
                    depth,
                    unit: unit.to_string(),
                    sites,
                });
            }
        }
        ImportRoute::UnitTop => {
            state
                .executed_import_sites
                .entry(unit.to_string())
                .or_default()
                .insert(site);
        }
    }
    Ok(())
}

/// Single owner for harvest collision on site record: every bare or
/// qualified harvest name a directive provides is checked against the
/// already-visible entries (pre-insert set, read one name at a time
/// through the single-name projection). Same raw or same shape
/// stays idempotent; distinct shapes fail with the keyed
/// `dsl.import.type_collision` diagnostic. Whole-file imports
/// contribute one qualified entry per exported type, so a later
/// harvest under the same alias collides exactly like the old
/// per-name persists did. Host-aliased harvests and host markers
/// contribute no bindings, matching the old paths that never
/// persisted them.
fn check_site_harvest_collision<P: ProcessManager>(
    state: &ExecState<P>,
    sited: &super::closure::SitedDirective,
    query: &super::state::HarvestQuery<'_>,
) -> DiagnosticResult<()> {
    use super::closure::ImportDirective;
    struct NewHarvest {
        key: String,
        raw: String,
        shape: Option<TypeTag>,
        name: String,
        path: String,
    }
    let mut news: Vec<NewHarvest> = Vec::new();
    match &sited.directive {
        ImportDirective::HostModule { .. } => {}
        ImportDirective::FileFull { path, alias, .. } => {
            let Some(defining) = sited.defining.clone() else {
                return Ok(());
            };
            let Some(exported) = state.closure.file_exports.get(&defining) else {
                return Ok(());
            };
            for name in exported {
                if TypeTag::builtin(name).is_some() {
                    continue;
                }
                let harvest = state.closure.defining_harvest_shape(&defining, name);
                news.push(NewHarvest {
                    key: qualify(alias, name),
                    raw: harvest.raw,
                    shape: harvest.shape,
                    name: name.clone(),
                    path: path.clone(),
                });
            }
        }
        ImportDirective::HostTypes { .. } => {
            // Single bare-type owner like retention, binder
            // visibility, and the spelling gates: the bare shape
            // (`alias: None` plus non-empty `types`) lives once in
            // `bare_type_harvest`, so collision collection cannot
            // disagree with them. Aliased harvests contribute no
            // bindings here, like the old paths.
            let Some(super::closure::BareHarvestSite::Host { host, types }) =
                sited.directive.bare_type_harvest()
            else {
                return Ok(());
            };
            for name in types {
                if TypeTag::builtin(name).is_some() {
                    continue;
                }
                news.push(NewHarvest {
                    key: name.clone(),
                    raw: qualify(host, name),
                    shape: state.type_env.host_owned_tag_free(host, name),
                    name: name.clone(),
                    path: host.to_string(),
                });
            }
        }
        ImportDirective::FileHarvest { .. } => {
            // Single projection owner like the merge scans: the
            // alias-agnostic non-empty-types shape lives once in
            // `type_harvest`, so collision collection cannot
            // disagree with it. Bare harvests bind bare names
            // (file or host fallback when unresolvable, mirroring
            // retention origins); aliased harvests bind qualified
            // names only.
            let Some(super::closure::TypeHarvestSite::File { path, alias, types }) =
                sited.directive.type_harvest()
            else {
                return Ok(());
            };
            // Borrowed defining key: the map reads only borrow,
            // so no owned clone is needed on the record path.
            let defining = sited.defining.as_deref();
            match alias {
                None => {
                    for name in types {
                        if TypeTag::builtin(name).is_some() {
                            continue;
                        }
                        match defining {
                            Some(file) => {
                                let harvest = state.closure.defining_harvest_shape(file, name);
                                news.push(NewHarvest {
                                    key: name.clone(),
                                    raw: harvest.raw,
                                    shape: harvest.shape,
                                    name: name.clone(),
                                    path: path.to_string(),
                                });
                            }
                            None => {
                                // Unresolvable file harvest falls back to
                                // host, mirroring retention origins.
                                news.push(NewHarvest {
                                    key: name.clone(),
                                    raw: qualify(path, name),
                                    shape: state.type_env.host_owned_tag_free(path, name),
                                    name: name.clone(),
                                    path: path.to_string(),
                                });
                            }
                        }
                    }
                }
                Some(alias) => {
                    let Some(defining) = defining else {
                        return Ok(());
                    };
                    for name in types {
                        if TypeTag::builtin(name).is_some() {
                            continue;
                        }
                        let harvest = state.closure.defining_harvest_shape(defining, name);
                        news.push(NewHarvest {
                            key: qualify(alias, name),
                            raw: harvest.raw,
                            shape: harvest.shape,
                            name: name.clone(),
                            path: path.to_string(),
                        });
                    }
                }
            }
        }
    }
    for new in news {
        // Pre-insert visible entry only (the new site is not executed
        // yet): single-name read, borrowed with no clones per new key.
        let Some(existing_entry) = state.closure.harvest_entry_for_name(query, &new.key) else {
            continue;
        };
        // Reuse the single harvest-collision owner; the site record
        // carries the same path/name context the old per-name inserts
        // did, so messages cannot drift. The spelling fallback lives
        // with the resolution owner in `typing.rs`, so this gate
        // never restates the resolve-plus-compare pair.
        collide_harvest(
            &existing_entry.raw.0,
            existing_entry.shape.as_ref(),
            &new.raw,
            new.shape.as_ref(),
            |a, b| state.harvest_fallback_shapes_equal(query.unit, a, b),
            &new.path,
            &new.name,
        )?;
    }
    Ok(())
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
