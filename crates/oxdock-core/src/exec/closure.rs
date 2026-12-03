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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitedDirective {
    pub unit: UnitId,
    pub site: ImportSiteId,
    pub step_idx: usize,
    pub is_unit_top: bool,
    pub directive: ImportDirective,
}

pub fn lower_imports(
    lowered: &[LoweredStep],
    table: &ModuleTable,
    mut probe_file: impl FnMut(&str) -> bool,
) -> Vec<(ImportDirective, usize, bool)> {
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
    out: &mut Vec<(ImportDirective, usize, bool)>,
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
                if matches!(step.kind, StepKind::FuncDef { .. }) {
                    continue;
                }
                if step
                    .guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    continue;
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
                    out.push((directive, at, !in_block));
                }
            }
        }
    }
}

pub(crate) fn with_sites(
    unit: UnitId,
    directives: Vec<(ImportDirective, usize, bool)>,
) -> Vec<SitedDirective> {
    directives
        .into_iter()
        .enumerate()
        .map(|(idx, (directive, step_idx, is_unit_top))| SitedDirective {
            unit,
            site: ImportSiteId(idx as u32),
            step_idx,
            is_unit_top,
            directive,
        })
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
    pub visible: HashMap<UnitId, HashMap<String, std::collections::HashSet<ImportSiteId>>>,
    pub func_sigs: HashMap<UnitId, Vec<super::type_binder::BoundFuncSig>>,
    pub binds: HashMap<UnitId, Vec<super::type_binder::BoundBind>>,
}

impl ClosureGraph {
    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

pub(crate) fn resolve_bind_tag<P: oxdock_process::ProcessManager>(
    state: &super::state::ExecState<P>,
    key: &str,
    targets: &super::native::AliasTargets,
    type_exports: &HashMap<String, Vec<String>>,
    var: &str,
    spelling: &str,
) -> DiagnosticResult<TypeTag> {
    state
        .resolve_tag_with_targets(key, targets, type_exports, spelling)
        .map_err(|err| super::diagnostics::check_var_tag(var, err))
        .and_then(|tag| {
            state
                .check_declaration_tag(&format!("binding `${var}` declares"), &tag)
                .map_err(|err| super::diagnostics::check_var_tag(var, err))?;
            Ok(tag)
        })
}

pub(crate) fn compile_closure<P: oxdock_process::ProcessManager>(
    state: &mut super::state::ExecState<P>,
    steps: &[Step],
) -> DiagnosticResult<ClosureGraph> {
    let files = super::import::expand_import_closure(state, steps)?;
    super::static_check::validate_script_closure(steps, &files, state)?;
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
    let host_mods = assign_host_mods(&directives);
    let mut scopes = HashMap::new();
    let mut calls = HashMap::new();
    for (unit, lowered) in &blocks {
        scopes.insert(*unit, super::type_binder::build_scope_graph(*unit, lowered));
        calls.insert(*unit, super::type_binder::build_call_graph(lowered));
    }
    let mut visible = HashMap::new();
    for (unit, lowered) in &blocks {
        let unit_calls = calls.get(unit).cloned().unwrap_or_default();
        let unit_directives = directives.get(unit).cloned().unwrap_or_default();
        visible.insert(
            *unit,
            super::type_binder::build_visible_imports(lowered, &unit_calls, &unit_directives),
        );
    }
    let mut func_sigs = HashMap::new();
    let mut binds = HashMap::new();
    let entry_base = super::import::import_base(state);
    let entry_parent = state.entry_file.as_ref().and_then(|entry| entry.parent());
    let mut targets_all: HashMap<String, super::native::AliasTargets> = HashMap::new();
    {
        let mut entry_targets = HashMap::new();
        super::static_check::unit_imports(
            steps,
            &entry_base,
            &files,
            entry_parent.as_ref(),
            &mut entry_targets,
            &table,
        );
        targets_all.insert(super::import::ENTRY_UNIT.to_string(), entry_targets);
        for file in &files {
            let mut targets = HashMap::new();
            super::static_check::unit_imports(
                &file.steps,
                &file.dir,
                &files,
                None,
                &mut targets,
                &table,
            );
            targets_all.insert(file.key.clone(), targets);
        }
    }
    let type_exports: HashMap<String, Vec<String>> = files
        .iter()
        .map(|file| (file.key.clone(), file.exports.types.clone()))
        .collect();
    let mut ordered: Vec<UnitId> = blocks.keys().copied().collect();
    ordered.sort_by_key(|unit| unit.0);
    for unit in ordered {
        let lowered = &blocks[&unit];
        let key: &str = if unit == UnitId::ENTRY {
            super::import::ENTRY_UNIT
        } else {
            files
                .get(unit.0 as usize - 1)
                .map(|file| file.key.as_str())
                .unwrap_or(super::import::ENTRY_UNIT)
        };
        let unit_scopes = &scopes[&unit];
        let empty_targets: super::native::AliasTargets = HashMap::new();
        let targets = targets_all.get(key).unwrap_or(&empty_targets);
        func_sigs.insert(
            unit,
            super::type_binder::bind_unit_func_sigs(
                lowered,
                unit_scopes,
                &mut |name, params| {
                    super::native::resolve_script_params_with_targets_visible(
                        state,
                        key,
                        targets,
                        &type_exports,
                        name,
                        params,
                        None,
                    )
                },
                &mut |name, spelling| {
                    state
                        .resolve_tag_with_targets(key, targets, &type_exports, spelling)
                        .map_err(|err| super::diagnostics::check_func_tag(name, err))
                        .and_then(|tag| {
                            state
                                .check_return_tag(&format!("function `{name}` returns"), &tag)
                                .map_err(|err| super::diagnostics::check_func_tag(name, err))?;
                            Ok(tag)
                        })
                },
            )?,
        );
        binds.insert(
            unit,
            super::type_binder::bind_unit_binds(lowered, unit_scopes, &mut |var, spelling| {
                resolve_bind_tag(state, key, targets, &type_exports, var, spelling)
            })?,
        );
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
