use std::collections::HashMap;

use oxdock_diagnostics::{DiagnosticResult, Span};
use oxdock_fs::{GuardedPath, WorkspaceFs};
use oxdock_parser::{GuardExpr, ModuleTable, Step, StepKind, TypeTag};

use super::diagnostics as import_diag;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UnitId(pub u32);

impl UnitId {
    pub const ENTRY: UnitId = UnitId(0);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HostModId(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImportSiteId(pub u32);

/// Bit set over a unit's `ImportSiteId` values: one bit per site
/// index. Single owner for executed-import tracking (`TYPES()` /
/// `TYPE_DESCRIBE()` / `FUNCS()` / `DESCRIBE()` filter the same
/// `ScopeGraph` through these bits). Dense, no hash lookups at
/// runtime.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportSiteSet {
    bits: Vec<u64>,
}

impl ImportSiteSet {
    pub fn new() -> Self {
        Self { bits: Vec::new() }
    }

    pub fn insert(&mut self, site: ImportSiteId) {
        let idx = site.0 as usize;
        let word = idx / 64;
        if self.bits.len() <= word {
            self.bits.resize(word + 1, 0);
        }
        self.bits[word] |= 1u64 << (idx % 64);
    }

    pub fn contains(&self, site: &ImportSiteId) -> bool {
        let idx = site.0 as usize;
        let word = idx / 64;
        self.bits
            .get(word)
            .is_some_and(|w| (w & (1u64 << (idx % 64))) != 0)
    }

    pub fn len(&self) -> usize {
        self.bits.iter().map(|w| w.count_ones() as usize).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = ImportSiteId> + '_ {
        self.bits.iter().enumerate().flat_map(|(word, bits)| {
            (0..64).filter_map(move |bit| {
                ((bits >> bit) & 1 == 1).then_some(ImportSiteId((word * 64 + bit) as u32))
            })
        })
    }
}

impl FromIterator<ImportSiteId> for ImportSiteSet {
    fn from_iter<I: IntoIterator<Item = ImportSiteId>>(iter: I) -> Self {
        let mut set = Self::new();
        for site in iter {
            set.insert(site);
        }
        set
    }
}

impl<'a> FromIterator<&'a ImportSiteId> for ImportSiteSet {
    fn from_iter<I: IntoIterator<Item = &'a ImportSiteId>>(iter: I) -> Self {
        let mut set = Self::new();
        for site in iter {
            set.insert(*site);
        }
        set
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportDirective {
    HostModule {
        host: String,
        span: Span,
    },
    HostTypes {
        host: String,
        alias: Option<String>,
        types: Vec<String>,
        span: Span,
    },
    FileFull {
        path: String,
        alias: String,
        span: Span,
    },
    FileHarvest {
        path: String,
        alias: Option<String>,
        funcs: Vec<String>,
        types: Vec<String>,
        span: Span,
    },
}

impl ImportDirective {
    pub fn lower(
        kind: &StepKind,
        span: Span,
        file_exists: bool,
        modules_contains: bool,
    ) -> Option<ImportDirective> {
        match kind {
            StepKind::ImportFile { path, alias } => Some(ImportDirective::FileFull {
                path: path.clone(),
                alias: alias.clone(),
                span,
            }),
            StepKind::ImportFuncs {
                path,
                alias,
                func_names,
                type_names,
            } => {
                if oxdock_parser::is_bare_module_parts(
                    path,
                    alias.as_deref(),
                    func_names,
                    type_names,
                ) {
                    return Some(ImportDirective::HostModule {
                        host: path.clone(),
                        span,
                    });
                }
                if super::import::is_host_type_harvest_site(
                    file_exists,
                    modules_contains,
                    func_names,
                    type_names,
                ) {
                    return Some(ImportDirective::HostTypes {
                        host: path.clone(),
                        alias: alias.clone(),
                        types: type_names.clone(),
                        span,
                    });
                }
                Some(ImportDirective::FileHarvest {
                    path: path.clone(),
                    alias: alias.clone(),
                    funcs: func_names.clone(),
                    types: type_names.clone(),
                    span,
                })
            }
            _ => None,
        }
    }

    fn host(&self) -> Option<&str> {
        match self {
            ImportDirective::HostModule { host, .. } | ImportDirective::HostTypes { host, .. } => {
                Some(host)
            }
            ImportDirective::FileFull { .. } | ImportDirective::FileHarvest { .. } => None,
        }
    }

    /// Span-ignoring structural equality: same variant with equal
    /// fields, so runtime executed directives match compile-time
    /// unit-top entries without span noise. Single owner for the
    /// comparison; `unit_top_cache_ready` is the only caller.
    pub(crate) fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (
                ImportDirective::HostModule { host, .. },
                ImportDirective::HostModule { host: h, .. },
            ) => host == h,
            (
                ImportDirective::HostTypes {
                    host, alias, types, ..
                },
                ImportDirective::HostTypes {
                    host: h,
                    alias: a,
                    types: t,
                    ..
                },
            ) => host == h && alias == a && types == t,
            (
                ImportDirective::FileFull { path, alias, .. },
                ImportDirective::FileFull {
                    path: p, alias: a, ..
                },
            ) => path == p && alias == a,
            (
                ImportDirective::FileHarvest {
                    path,
                    alias,
                    funcs,
                    types,
                    ..
                },
                ImportDirective::FileHarvest {
                    path: p,
                    alias: a,
                    funcs: f,
                    types: t,
                    ..
                },
            ) => path == p && alias == a && funcs == f && types == t,
            _ => false,
        }
    }
}

/// Structural key for one runtime import: mirrors
/// `ImportDirective::lower` field for field (spans excluded), so
/// execution maps an executed `IMPORT` step back to its
/// compile-time `ImportSiteId`. Call sites construct the variant
/// matching the branch taken, so no probe is restated at record
/// time. Single owner for the lowering mirror.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ImportSiteKey {
    HostModule {
        host: String,
    },
    HostTypes {
        host: String,
        alias: Option<String>,
        types: Vec<String>,
    },
    FileFull {
        path: String,
        alias: String,
    },
    FileHarvest {
        path: String,
        alias: Option<String>,
        funcs: Vec<String>,
        types: Vec<String>,
    },
}

fn site_key_matches(directive: &ImportDirective, key: &ImportSiteKey) -> bool {
    match (directive, key) {
        (ImportDirective::HostModule { host, .. }, ImportSiteKey::HostModule { host: h }) => {
            host == h
        }
        (
            ImportDirective::HostTypes {
                host, alias, types, ..
            },
            ImportSiteKey::HostTypes {
                host: h,
                alias: a,
                types: t,
            },
        ) => host == h && alias == a && types == t,
        (
            ImportDirective::FileFull { path, alias, .. },
            ImportSiteKey::FileFull { path: p, alias: a },
        ) => path == p && alias == a,
        (
            ImportDirective::FileHarvest {
                path,
                alias,
                funcs,
                types,
                ..
            },
            ImportSiteKey::FileHarvest {
                path: p,
                alias: a,
                funcs: f,
                types: t,
            },
        ) => path == p && alias == a && funcs == f && types == t,
        _ => false,
    }
}

/// First site in `directives` whose directive structurally matches
/// `key` and whose `is_unit_top` matches `unit_top`. First-wins is
/// observationally sufficient: duplicate imports expose identical
/// names, and the executed-set container (unit-top vs live frame)
/// carries the scoping, never the site identity.
pub(crate) fn find_import_site(
    directives: &[SitedDirective],
    key: &ImportSiteKey,
    unit_top: bool,
) -> Option<ImportSiteId> {
    directives
        .iter()
        .filter(|sited| sited.is_unit_top == unit_top)
        .find(|sited| site_key_matches(&sited.directive, key))
        .map(|sited| sited.site)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitedDirective {
    pub unit: UnitId,
    pub site: ImportSiteId,
    pub step_idx: usize,
    pub is_unit_top: bool,
    pub guard: Option<GuardExpr>,
    pub directive: ImportDirective,
    /// Resolved defining file key for file imports (`FileFull` /
    /// `FileHarvest`): `Some` when the path resolves to a closure
    /// file, `None` for host directives or unresolvable paths (host
    /// fallback). Computed once in `compile_closure` so runtime
    /// alias projection never re-resolves paths.
    pub defining: Option<String>,
}

pub fn lower_imports(
    lowered: &[LoweredStep],
    table: &ModuleTable,
    mut probe_file: impl FnMut(&str) -> bool,
) -> Vec<(
    ImportDirective,
    usize,
    bool,
    Option<oxdock_parser::GuardExpr>,
)> {
    let mut out = Vec::new();
    let mut idx = 0usize;
    collect_imports(lowered, table, &mut probe_file, &mut idx, false, &mut out);
    out
}

fn collect_imports(
    lowered: &[LoweredStep],
    table: &ModuleTable,
    probe_file: &mut impl FnMut(&str) -> bool,
    idx: &mut usize,
    in_block: bool,
    out: &mut Vec<(
        ImportDirective,
        usize,
        bool,
        Option<oxdock_parser::GuardExpr>,
    )>,
) {
    for node in lowered {
        match node {
            LoweredStep::Block { body, guard, .. } => {
                if guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    continue;
                }
                collect_imports(body, table, probe_file, idx, true, out);
            }
            LoweredStep::Leaf(step) => {
                let at = *idx;
                *idx += 1;
                if step
                    .guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    continue;
                }
                // Function bodies and structured arms (`IF` / `FOR` /
                // `WHILE` / `SWITCH` / ...) hold live imports too: they
                // execute when the body runs, so the closure tracks
                // them as non-unit-top sites. A throwaway counter keeps
                // the unit-top leaf sequence aligned with the call
                // graph; non-unit-top sites never compare step
                // indices (visibility filters them out).
                if let StepKind::FuncDef { body, .. } = &step.kind {
                    let mut nested = 0usize;
                    collect_imports(
                        &lower_blocks(body),
                        table,
                        probe_file,
                        &mut nested,
                        true,
                        out,
                    );
                    continue;
                }
                for child_body in super::import::child_bodies(&step.kind) {
                    if child_body.is_empty() {
                        continue;
                    }
                    let mut nested = 0usize;
                    collect_imports(
                        &lower_blocks(child_body),
                        table,
                        probe_file,
                        &mut nested,
                        true,
                        out,
                    );
                }
                let is_import = matches!(
                    step.kind,
                    StepKind::ImportFile { .. } | StepKind::ImportFuncs { .. }
                );
                if !is_import {
                    continue;
                }
                let (file_exists, modules_contains) = match &step.kind {
                    StepKind::ImportFile { path, .. } => (probe_file(path), false),
                    StepKind::ImportFuncs { path, .. } => {
                        let exists = probe_file(path);
                        let known = table.modules.contains_key(path);
                        (exists, known)
                    }
                    _ => (false, false),
                };
                if let Some(directive) =
                    ImportDirective::lower(&step.kind, step.span(), file_exists, modules_contains)
                {
                    out.push((directive, at, !in_block, step.guard.clone()));
                }
            }
        }
    }
}

pub(crate) fn with_sites(
    unit: UnitId,
    directives: Vec<(
        ImportDirective,
        usize,
        bool,
        Option<oxdock_parser::GuardExpr>,
    )>,
) -> Vec<SitedDirective> {
    directives
        .into_iter()
        .enumerate()
        .map(
            |(idx, (directive, step_idx, is_unit_top, guard))| SitedDirective {
                unit,
                site: ImportSiteId(idx as u32),
                step_idx,
                is_unit_top,
                guard,
                directive,
                defining: None,
            },
        )
        .collect()
}

fn assign_host_mods(directives: &HashMap<UnitId, Vec<SitedDirective>>) -> Vec<(String, HostModId)> {
    let mut units: Vec<UnitId> = directives.keys().copied().collect();
    units.sort_by_key(|unit| unit.0);
    let mut hosts: Vec<(String, HostModId)> = Vec::new();
    for unit in units {
        for sited in &directives[&unit] {
            if let Some(name) = sited.directive.host()
                && !hosts.iter().any(|(h, _)| h == name)
            {
                hosts.push((name.to_string(), HostModId(hosts.len() as u16)));
            }
        }
    }
    hosts
}

#[derive(Debug, Clone)]
pub enum LoweredStep {
    Leaf(Box<Step>),
    Block {
        guard: Option<GuardExpr>,
        body: Vec<LoweredStep>,
        line: usize,
        col: usize,
    },
}

pub fn lower_blocks(steps: &[Step]) -> Vec<LoweredStep> {
    let mut stack: Vec<Vec<LoweredStep>> = vec![Vec::new()];
    let mut block_meta: Vec<(Option<GuardExpr>, usize, usize)> = Vec::new();
    for step in steps {
        for _ in 0..step.scope_enter {
            stack.push(Vec::new());
            block_meta.push((None, step.line, step.col));
        }
        let mut leaf = step.clone();
        leaf.scope_enter = 0;
        leaf.scope_exit = 0;
        if let Some(top) = stack.last_mut() {
            top.push(LoweredStep::Leaf(Box::new(leaf)));
        }
        for _ in 0..step.scope_exit {
            if stack.len() <= 1 {
                break;
            }
            let body = stack.pop().unwrap_or_default();
            let (guard, line, col) = block_meta.pop().unwrap_or((None, step.line, step.col));
            let block = LoweredStep::Block {
                guard,
                body,
                line,
                col,
            };
            if let Some(top) = stack.last_mut() {
                top.push(block);
            }
        }
    }
    while stack.len() > 1 {
        let body = stack.pop().unwrap_or_default();
        let (guard, line, col) = block_meta.pop().unwrap_or((None, 0, 0));
        let block = LoweredStep::Block {
            guard,
            body,
            line,
            col,
        };
        if let Some(top) = stack.last_mut() {
            top.push(block);
        }
    }
    stack.pop().unwrap_or_default()
}

#[derive(Debug, Clone, Default)]
pub struct ClosureGraph {
    pub files: Vec<super::import::ClosureFile>,
    pub exports: Vec<String>,
    pub directives: HashMap<UnitId, Vec<SitedDirective>>,
    pub host_mods: Vec<(String, HostModId)>,
    pub blocks: HashMap<UnitId, Vec<LoweredStep>>,
    pub scopes: HashMap<UnitId, super::type_binder::ScopeGraph>,
    pub calls: HashMap<UnitId, super::type_binder::CallGraph>,
    pub visible: HashMap<UnitId, HashMap<String, ImportSiteSet>>,
    pub func_sigs: HashMap<UnitId, Vec<super::type_binder::BoundFuncSig>>,
    pub binds: HashMap<UnitId, Vec<super::type_binder::BoundBind>>,
    pub type_aliases: HashMap<UnitId, Vec<super::type_binder::BoundTypeAlias>>,
    pub bound_exprs: HashMap<UnitId, Vec<super::type_binder::BoundVarRef>>,
    pub return_proofs: HashMap<UnitId, Vec<super::type_binder::FuncReturnProof>>,
}

impl ClosureGraph {
    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// File-existence probes for one unit's every `IMPORT` path:
/// precomputed once so the binder lowers imports without I/O.
/// Stack and dir mirror the `lower_imports` probe at each unit.
fn probe_import_paths<P: oxdock_process::ProcessManager>(
    state: &super::state::ExecState<P>,
    dir: &GuardedPath,
    stack: &[GuardedPath],
    directives: &[SitedDirective],
) -> HashMap<String, bool> {
    let mut out = HashMap::new();
    for sited in directives {
        let path =
            match &sited.directive {
                ImportDirective::HostModule { host, .. }
                | ImportDirective::HostTypes { host, .. } => host.clone(),
                ImportDirective::FileFull { path, .. }
                | ImportDirective::FileHarvest { path, .. } => path.clone(),
            };
        out.entry(path.clone())
            .or_insert_with(|| super::import::top_level_file_exists(state, dir, stack, &path));
    }
    out
}

pub(crate) fn compile_closure<P: oxdock_process::ProcessManager>(
    state: &mut super::state::ExecState<P>,
    steps: &[Step],
) -> DiagnosticResult<ClosureGraph> {
    let files = super::import::expand_import_closure(state, steps)?;
    let resolved = super::static_check::validate_script_closure(steps, &files, state)?;
    let mut exports = Vec::new();
    for file in &files {
        exports.extend(file.exports.types.iter().cloned());
    }
    let table = state.module_table.clone();
    let base = super::import::import_base(state);
    let mut blocks = HashMap::new();
    blocks.insert(UnitId::ENTRY, lower_blocks(steps));
    for (idx, file) in files.iter().enumerate() {
        blocks.insert(
            UnitId((idx as u32).saturating_add(1)),
            lower_blocks(&file.steps),
        );
    }
    let mut directives: HashMap<UnitId, Vec<SitedDirective>> = HashMap::new();
    directives.insert(
        UnitId::ENTRY,
        with_sites(
            UnitId::ENTRY,
            lower_imports(&blocks[&UnitId::ENTRY], &table, |path| {
                super::import::top_level_file_exists(state, &base, &[], path)
            }),
        ),
    );
    for (idx, file) in files.iter().enumerate() {
        let unit = UnitId((idx as u32).saturating_add(1));
        let dir = file.dir.clone();
        directives.insert(
            unit,
            with_sites(
                unit,
                lower_imports(&blocks[&unit], &table, |path| {
                    super::import::top_level_file_exists(
                        state,
                        &dir,
                        std::slice::from_ref(&dir),
                        path,
                    )
                }),
            ),
        );
    }
    // Compile-once file-key resolution for alias projection: every
    // `FileFull` / `FileHarvest` site records its defining file key
    // now, so runtime never re-resolves paths. Host directives and
    // unresolvable paths keep `None` (host fallback at read time).
    {
        let entry_parent = state.entry_file.as_ref().and_then(|entry| entry.parent());
        let mut units: Vec<UnitId> = directives.keys().copied().collect();
        units.sort_by_key(|unit| unit.0);
        for unit in units {
            let (dir, is_entry) = if unit == UnitId::ENTRY {
                (base.clone(), true)
            } else {
                match files.get(unit.0 as usize - 1) {
                    Some(file) => (file.dir.clone(), false),
                    None => continue,
                }
            };
            if let Some(list) = directives.get_mut(&unit) {
                for sited in list.iter_mut() {
                    let path = match &sited.directive {
                        ImportDirective::FileFull { path, .. }
                        | ImportDirective::FileHarvest { path, .. } => path.clone(),
                        ImportDirective::HostModule { .. } | ImportDirective::HostTypes { .. } => {
                            continue;
                        }
                    };
                    sited.defining = super::import::resolve_static_top_level(
                        entry_parent.as_ref(),
                        &dir,
                        &files,
                        &path,
                        is_entry,
                    );
                }
            }
        }
    }
    let host_mods = assign_host_mods(&directives);
    /// Single owner for `UnitId` retention keys: entry maps to the
    /// entry sentinel, file units map to their file key. Fails closed
    /// with a keyed diagnostic on out-of-bounds units.
    fn retention_key(
        unit: &UnitId,
        files: &[super::import::ClosureFile],
    ) -> DiagnosticResult<String> {
        if *unit == UnitId::ENTRY {
            return Ok(super::import::ENTRY_UNIT.to_string());
        }
        files
            .get(unit.0 as usize - 1)
            .map(|f| f.key.clone())
            .ok_or_else(|| super::diagnostics::eval_closure_missing(&format!("unit {}", unit.0)))
    }
    let mut scopes = HashMap::new();
    let mut calls = HashMap::new();
    for (unit, lowered) in &blocks {
        scopes.insert(*unit, super::type_binder::build_scope_graph(*unit, lowered));
        calls.insert(*unit, super::type_binder::build_call_graph(lowered));
    }
    let mut visible = HashMap::new();
    for (unit, lowered) in &blocks {
        let empty_calls = super::type_binder::CallGraph::default();
        let unit_calls = calls.get(unit).unwrap_or(&empty_calls);
        let empty: Vec<SitedDirective> = Vec::new();
        let unit_directives = directives.get(unit).unwrap_or(&empty);
        visible.insert(
            *unit,
            super::type_binder::build_visible_imports(lowered, unit_calls, unit_directives),
        );
    }
    let mut func_sigs: HashMap<UnitId, Vec<super::type_binder::BoundFuncSig>> = HashMap::new();
    let mut binds = HashMap::new();
    let mut type_aliases: HashMap<UnitId, Vec<super::type_binder::BoundTypeAlias>> = HashMap::new();
    let mut bound_exprs = HashMap::new();
    let mut return_proofs = HashMap::new();
    let targets_all = resolved.targets_all;
    let type_exports = resolved.type_exports;
    let entry_parent = state.entry_file.as_ref().and_then(|entry| entry.parent());
    let table = &state.module_table;
    let snapshot = &state.type_env;
    let mut ordered: Vec<UnitId> = blocks.keys().copied().collect();
    ordered.sort_by_key(|unit| unit.0);
    for unit in ordered {
        let lowered = &blocks[&unit];
        let (key, dir, is_entry, probe_stack): (&str, GuardedPath, bool, Vec<GuardedPath>) =
            if unit == UnitId::ENTRY {
                (super::import::ENTRY_UNIT, base.clone(), true, Vec::new())
            } else {
                let file = files
                    .get(unit.0 as usize - 1)
                    .unwrap_or_else(|| panic!("closure unit without file"));
                let stack = vec![file.dir.clone()];
                (file.key.as_str(), file.dir.clone(), false, stack)
            };
        let unit_scopes = &scopes[&unit];
        let empty_calls = super::type_binder::CallGraph::default();
        let unit_calls = calls.get(&unit).unwrap_or(&empty_calls);
        let empty_targets: super::native::AliasTargets = HashMap::new();
        let targets = targets_all.get(key).unwrap_or(&empty_targets);
        let empty_directives: Vec<SitedDirective> = Vec::new();
        let unit_directives = directives.get(&unit).unwrap_or(&empty_directives);
        let file_exists = probe_import_paths(state, &dir, &probe_stack, unit_directives);
        let bind_ctx = super::type_binder::BindImportCtx {
            unit_key: key,
            unit_targets: targets,
            all_targets: &targets_all,
            type_exports: &type_exports,
            snapshot,
            files: &files,
            dir: dir.clone(),
            entry_parent: entry_parent.clone(),
            is_entry,
            table,
            file_exists,
        };
        let unit_entries = super::type_binder::unit_top_harvest_view(unit_directives, &bind_ctx)?;
        // One lexical pass per unit: binds, refs, and import
        // frames share the scope cursor and env, so they can never
        // disagree.
        let program = super::type_binder::bind_program(super::type_binder::BindProgramInput {
            lowered,
            scopes: unit_scopes,
            calls: unit_calls,
            directives: unit_directives,
            ctx: &bind_ctx,
            unit_top_entries: &unit_entries,
        })?;
        func_sigs.insert(
            unit,
            super::type_binder::bind_unit_func_sigs(
                lowered,
                unit_scopes,
                &mut |name, params| {
                    snapshot.resolve_script_params_visible(
                        key,
                        targets,
                        &type_exports,
                        name,
                        params,
                        None,
                        Some(&unit_entries),
                    )
                },
                &mut |name, spelling| {
                    snapshot
                        .resolve_tag_with_targets_visible(
                            key,
                            targets,
                            &type_exports,
                            spelling,
                            None,
                            Some(&unit_entries),
                        )
                        .map_err(|err| super::diagnostics::check_func_tag(name, err))
                        .and_then(|tag| {
                            snapshot
                                .check_return_tag(&format!("function `{name}` returns"), &tag)
                                .map_err(|err| super::diagnostics::check_func_tag(name, err))?;
                            Ok(tag)
                        })
                },
            )?,
        );
        binds.insert(unit, program.binds);
        bound_exprs.insert(unit, program.refs);
        return_proofs.insert(
            unit,
            super::type_binder::prove_unit_func_returns(lowered, &func_sigs[&unit], unit_scopes)?,
        );
    }
    // Bound `TYPE` aliases per unit: single owner is the table build
    // above (`build_unit_tables` returns the bound vectors it
    // projected the tables from). Reused here without a second table
    // lookup so tables and bound vectors can never drift. Length
    // equality against the registry stays the exact-coverage gate.
    {
        let units = &state.type_env.type_registry.units;
        let mut resolved_aliases = resolved.type_aliases;
        let entry_bound = resolved_aliases
            .remove(super::import::ENTRY_UNIT)
            .ok_or_else(|| super::diagnostics::eval_closure_missing(super::import::ENTRY_UNIT))?;
        let entry_table = units
            .get(super::import::ENTRY_UNIT)
            .ok_or_else(|| super::diagnostics::eval_closure_missing(super::import::ENTRY_UNIT))?;
        if entry_bound.len() != entry_table.len() {
            return Err(super::diagnostics::eval_closure_missing(
                super::import::ENTRY_UNIT,
            ));
        }
        type_aliases.insert(UnitId::ENTRY, entry_bound);
        for (idx, file) in files.iter().enumerate() {
            let unit = UnitId((idx as u32).saturating_add(1));
            let file_bound = resolved_aliases
                .remove(file.key.as_str())
                .ok_or_else(|| super::diagnostics::eval_closure_missing(file.key.as_str()))?;
            let file_table = units
                .get(file.key.as_str())
                .ok_or_else(|| super::diagnostics::eval_closure_missing(file.key.as_str()))?;
            if file_bound.len() != file_table.len() {
                return Err(super::diagnostics::eval_closure_missing(file.key.as_str()));
            }
            type_aliases.insert(unit, file_bound);
        }
    }
    // Atomic retention: all fallible passes succeeded, so publish
    // the bound program once. Failed compilations leave the prior
    // `Arc` untouched instead of tearing half-mutated maps.
    // `ClosureGraph` still owns the `UnitId`-keyed tables until the
    // bound executor retires it; retention clones the vectors once.
    {
        let mut retained = super::state::RetainedClosure::default();
        for (unit, list) in &directives {
            retained
                .directives
                .insert(retention_key(unit, &files)?, list.clone());
        }
        for (unit, graph) in &scopes {
            retained
                .scopes
                .insert(retention_key(unit, &files)?, graph.clone());
        }
        for (unit, list) in &binds {
            retained
                .binds
                .insert(retention_key(unit, &files)?, list.clone());
        }
        for (unit, list) in &func_sigs {
            retained
                .func_sigs
                .insert(retention_key(unit, &files)?, list.clone());
        }
        for (unit, list) in &return_proofs {
            retained
                .return_proofs
                .insert(retention_key(unit, &files)?, list.clone());
        }
        for (unit, list) in &type_aliases {
            retained
                .type_aliases
                .insert(retention_key(unit, &files)?, list.clone());
        }
        for file in &files {
            retained
                .file_exports
                .insert(file.key.clone(), file.exports.types.clone());
        }
        // Sited bare harvest edges: one entry per `FileHarvest` or
        // `HostTypes` site per harvested name, resolved to the
        // defining file key (or owning host) now so runtime filters
        // by executed sites without re-resolving paths. Dead guards
        // never appear here (directive lowering pruned them), so
        // skipped imports cannot shadow executed ones. Builtin names
        // are never retained: they resolve through the builtin branch
        // exactly like unharvested names.
        for (unit, list) in &directives {
            let unit_key = retention_key(unit, &files)?;
            let (dir, is_entry) = if *unit == UnitId::ENTRY {
                (base.clone(), true)
            } else {
                let file = files.get(unit.0 as usize - 1).ok_or_else(|| {
                    super::diagnostics::eval_closure_missing(&format!("unit {}", unit.0))
                })?;
                (file.dir.clone(), false)
            };
            for sited in list {
                match &sited.directive {
                    ImportDirective::FileHarvest {
                        path,
                        alias: None,
                        funcs,
                        types,
                        ..
                    } => {
                        if funcs.is_empty() && types.is_empty() {
                            continue;
                        }
                        let defining = super::import::resolve_static_top_level(
                            entry_parent.as_ref(),
                            &dir,
                            &files,
                            path,
                            is_entry,
                        );
                        if !funcs.is_empty()
                            && let Some(defining_key) = defining.clone()
                        {
                            let edges = retained.func_harvests.entry(unit_key.clone()).or_default();
                            for name in funcs {
                                edges.push(super::state::RetainedFuncHarvest {
                                    site: sited.site,
                                    is_unit_top: sited.is_unit_top,
                                    name: name.clone(),
                                    defining: defining_key.clone(),
                                });
                            }
                        }
                        if !types.is_empty() {
                            let edges = retained.type_harvests.entry(unit_key.clone()).or_default();
                            for name in types {
                                if TypeTag::builtin(name).is_some() {
                                    continue;
                                }
                                let origin = match &defining {
                                    Some(file) => {
                                        super::state::TypeHarvestOrigin::File { file: file.clone() }
                                    }
                                    None => {
                                        super::state::TypeHarvestOrigin::Host { host: path.clone() }
                                    }
                                };
                                edges.push(super::state::RetainedTypeHarvest {
                                    site: sited.site,
                                    is_unit_top: sited.is_unit_top,
                                    name: name.clone(),
                                    origin,
                                });
                            }
                        }
                    }
                    ImportDirective::HostTypes {
                        host,
                        alias: None,
                        types,
                        ..
                    } => {
                        if types.is_empty() {
                            continue;
                        }
                        let edges = retained.type_harvests.entry(unit_key.clone()).or_default();
                        for name in types {
                            if TypeTag::builtin(name).is_some() {
                                continue;
                            }
                            edges.push(super::state::RetainedTypeHarvest {
                                site: sited.site,
                                is_unit_top: sited.is_unit_top,
                                name: name.clone(),
                                origin: super::state::TypeHarvestOrigin::Host {
                                    host: host.clone(),
                                },
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        state.closure = std::sync::Arc::new(retained);
    }
    Ok(ClosureGraph {
        files,
        exports,
        directives,
        host_mods,
        blocks,
        scopes,
        calls,
        visible,
        func_sigs,
        binds,
        type_aliases,
        bound_exprs,
        return_proofs,
    })
}

#[derive(Debug, Clone)]
pub struct DryRunStep {
    pub file: String,
    pub step: Step,
}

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
        if step.kind.bare_module_marker().is_some() {
            pending_enter += step.scope_enter;
            if step.scope_exit > pending_enter {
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
        if let StepKind::ImportFuncs { path, .. } = &step.kind
            && step.kind.bare_module_marker().is_none()
            && !is_host_type_preview(&step.kind, dir, fs, table, stack)
        {
            let (key, body, nested_dir) = dry_run_load(fs, dir, path, table, stack, cache)?;
            stack.push(key.clone());
            dry_run_walk_top_imports(&body, &key, &nested_dir, fs, table, stack, cache, out)?;
            stack.pop();
        }
        dry_run_walk_kind(&step.kind, file, dir, fs, table, stack, cache, out)?;
    }
    Ok(())
}

fn is_host_type_preview(
    kind: &StepKind,
    dir: &GuardedPath,
    fs: &dyn WorkspaceFs,
    table: &ModuleTable,
    stack: &[String],
) -> bool {
    let StepKind::ImportFuncs { path, .. } = kind else {
        return false;
    };
    let file_exists = dry_run_resolve(fs, dir, path, stack.is_empty())
        .is_ok_and(|resolved| fs.entry_kind(&resolved).is_ok());
    matches!(
        ImportDirective::lower(
            kind,
            Span::default(),
            file_exists,
            table.modules.contains_key(path)
        ),
        Some(ImportDirective::HostTypes { .. })
    )
}

#[allow(clippy::too_many_arguments)]
fn dry_run_load(
    fs: &dyn WorkspaceFs,
    dir: &GuardedPath,
    path: &str,
    table: &ModuleTable,
    stack: &[String],
    cache: &mut HashMap<String, Vec<Step>>,
) -> DiagnosticResult<(String, Vec<Step>, GuardedPath)> {
    let resolved = dry_run_resolve(fs, dir, path, stack.is_empty())?;
    let key = resolved.display();
    if stack.iter().any(|p| p == &key) {
        let mut chain = stack.to_vec();
        chain.push(key);
        return Err(import_diag::import_cycle(&chain));
    }
    if stack.len() >= super::import::MAX_IMPORT_DEPTH {
        return Err(import_diag::import_depth_limit(
            super::import::MAX_IMPORT_DEPTH,
            path,
        ));
    }
    let nested_dir = resolved.parent().unwrap_or_else(|| dir.clone());
    if let Some(cached) = cache.get(&key) {
        return Ok((key, cached.clone(), nested_dir));
    }
    let parsed = read_and_parse_import(fs, &resolved, path, table)?;
    cache.insert(key.clone(), parsed.clone());
    Ok((key, parsed, nested_dir))
}

fn dry_run_resolve(
    fs: &dyn WorkspaceFs,
    dir: &GuardedPath,
    path: &str,
    is_top: bool,
) -> DiagnosticResult<GuardedPath> {
    let fallback = super::import::workspace_fallback(fs);
    super::import::resolve_top_level_with(fs, dir, is_top, None, is_top.then_some(&fallback), path)
}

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
        if step.kind.bare_module_marker().is_some() {
            continue;
        }
        if let StepKind::ImportFile { path, .. } = &step.kind {
            let (key, body, nested_dir) = dry_run_load(fs, dir, path, table, stack, cache)?;
            stack.push(key.clone());
            dry_run_walk(&body, &key, &nested_dir, fs, table, stack, cache, out)?;
            stack.pop();
        }
        if let StepKind::ImportFuncs { path, .. } = &step.kind
            && step.kind.bare_module_marker().is_none()
            && !is_host_type_preview(&step.kind, dir, fs, table, stack)
        {
            let (key, body, nested_dir) = dry_run_load(fs, dir, path, table, stack, cache)?;
            stack.push(key.clone());
            dry_run_walk_top_imports(&body, &key, &nested_dir, fs, table, stack, cache, out)?;
            stack.pop();
        }
    }
    Ok(())
}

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
    for body in super::import::child_bodies(kind) {
        dry_run_walk(body, file, dir, fs, table, stack, cache, out)?;
    }
    Ok(())
}

fn read_and_parse_import(
    fs: &dyn WorkspaceFs,
    resolved: &GuardedPath,
    path: &str,
    table: &ModuleTable,
) -> DiagnosticResult<Vec<Step>> {
    let bytes = super::import::read_import_bytes(fs, resolved)
        .map_err(|e| import_diag::import_cannot_read(path, &e))?;
    let text = std::str::from_utf8(&bytes).map_err(|e| import_diag::import_bad_utf8(path, &e))?;
    let table = table.clone();
    let mut reserved = super::native::builtin_function_names();
    reserved.extend(table.reserved_base_names());
    oxdock_parser::parse_script_with_modules(text, crate::lower_command, reserved, table)
        .map_err(|e| import_diag::import_parse_failed(path, &e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxdock_parser::StepKind;

    fn leaf_step(kind: StepKind, enter: usize, exit: usize) -> Step {
        Step {
            guard: None,
            kind,
            scope_enter: enter,
            scope_exit: exit,
            line: 0,
            col: 0,
        }
    }

    #[test]
    fn site_set_tracks_bits_without_hash() {
        let mut set = ImportSiteSet::new();
        assert!(set.is_empty());
        set.insert(ImportSiteId(0));
        set.insert(ImportSiteId(65));
        assert!(set.contains(&ImportSiteId(0)));
        assert!(set.contains(&ImportSiteId(65)));
        assert!(!set.contains(&ImportSiteId(1)));
        assert_eq!(set.len(), 2);
        let round: Vec<ImportSiteId> = set.iter().collect();
        assert!(round.contains(&ImportSiteId(0)));
        assert!(round.contains(&ImportSiteId(65)));
    }

    #[test]
    fn block_fold_nests_flat_markers() {
        let steps = vec![
            leaf_step(StepKind::Break, 1, 0),
            leaf_step(StepKind::Break, 0, 1),
        ];
        let tree = lower_blocks(&steps);
        assert_eq!(tree.len(), 1);
        match &tree[0] {
            LoweredStep::Block { body, .. } => assert_eq!(body.len(), 2),
            LoweredStep::Leaf(_) => panic!("expected a block"),
        }
    }

    #[test]
    fn bare_markers_keep_block_boundaries() {
        let marker = Step {
            guard: None,
            kind: StepKind::ImportFuncs {
                path: "STD".to_string(),
                alias: None,
                func_names: Vec::new(),
                type_names: Vec::new(),
            },
            scope_enter: 1,
            scope_exit: 1,
            line: 0,
            col: 0,
        };
        let tree = lower_blocks(&[marker]);
        assert_eq!(tree.len(), 1);
        match &tree[0] {
            LoweredStep::Block { body, .. } => {
                assert_eq!(body.len(), 1);
                match &body[0] {
                    LoweredStep::Leaf(step) => {
                        assert_eq!(step.scope_enter, 0);
                        assert_eq!(step.scope_exit, 0);
                    }
                    LoweredStep::Block { .. } => panic!("marker stays a leaf"),
                }
            }
            LoweredStep::Leaf(_) => panic!("block boundary lost"),
        }
    }

    #[test]
    fn import_directive_shapes_lower_once() {
        let bare = StepKind::ImportFuncs {
            path: "STD".to_string(),
            alias: None,
            func_names: Vec::new(),
            type_names: Vec::new(),
        };
        assert!(matches!(
            ImportDirective::lower(&bare, Span::default(), false, true),
            Some(ImportDirective::HostModule { .. })
        ));
        let harvest = StepKind::ImportFuncs {
            path: "lib.oxfile".to_string(),
            alias: Some("L".to_string()),
            func_names: vec!["F".to_string()],
            type_names: Vec::new(),
        };
        assert!(matches!(
            ImportDirective::lower(&harvest, Span::default(), true, false),
            Some(ImportDirective::FileHarvest { .. })
        ));
        let full = StepKind::ImportFile {
            path: "lib.oxfile".to_string(),
            alias: "L".to_string(),
        };
        assert!(matches!(
            ImportDirective::lower(&full, Span::default(), true, false),
            Some(ImportDirective::FileFull { .. })
        ));
        let host_types = StepKind::ImportFuncs {
            path: "STD".to_string(),
            alias: None,
            func_names: Vec::new(),
            type_names: vec!["T".to_string()],
        };
        assert!(matches!(
            ImportDirective::lower(&host_types, Span::default(), false, true),
            Some(ImportDirective::HostTypes { .. })
        ));
        assert!(matches!(
            ImportDirective::lower(&host_types, Span::default(), true, true),
            Some(ImportDirective::FileHarvest { .. })
        ));
    }

    #[test]
    fn site_and_host_ids_assign_in_order() {
        let table = oxdock_parser::ModuleTable::default();
        let steps = vec![
            leaf_step(
                StepKind::ImportFuncs {
                    path: "STD".to_string(),
                    alias: None,
                    func_names: Vec::new(),
                    type_names: Vec::new(),
                },
                0,
                0,
            ),
            leaf_step(
                StepKind::ImportFile {
                    path: "lib.oxfile".to_string(),
                    alias: "L".to_string(),
                },
                0,
                0,
            ),
        ];
        let lowered = lower_blocks(&steps);
        let sited = with_sites(UnitId::ENTRY, lower_imports(&lowered, &table, |_| false));
        assert_eq!(sited.len(), 2);
        assert_eq!(sited[0].site, ImportSiteId(0));
        assert_eq!(sited[1].site, ImportSiteId(1));
        assert_eq!(sited[0].step_idx, 0);
        assert_eq!(sited[1].step_idx, 1);
        assert!(sited[0].is_unit_top && sited[1].is_unit_top);
        let mut per_unit = HashMap::new();
        per_unit.insert(UnitId::ENTRY, sited);
        let hosts = assign_host_mods(&per_unit);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0], ("STD".to_string(), HostModId(0)));
    }

    #[test]
    fn dry_run_preview_skips_host_type_files() {
        use oxdock_fs::{MockFs, WorkspaceFs};
        let fs = MockFs::new();
        let table = super::super::native::std_module_table();
        let dir = fs.root().clone();
        let stack: Vec<String> = Vec::new();
        let host_types = StepKind::ImportFuncs {
            path: "STD".to_string(),
            alias: None,
            func_names: Vec::new(),
            type_names: vec!["T".to_string()],
        };
        assert!(is_host_type_preview(&host_types, &dir, &fs, &table, &stack));
        let path = dir.join("lib.oxfile").expect("join");
        fs.write_file(&path, b"EXPORT TYPE T = STRING\n")
            .expect("seed");
        let file_harvest = StepKind::ImportFuncs {
            path: "lib.oxfile".to_string(),
            alias: None,
            func_names: Vec::new(),
            type_names: vec!["T".to_string()],
        };
        assert!(!is_host_type_preview(
            &file_harvest,
            &dir,
            &fs,
            &table,
            &stack
        ));
    }
}
