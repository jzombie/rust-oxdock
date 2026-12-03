use std::collections::{HashMap, HashSet};

use oxdock_diagnostics::DiagnosticResult;
use oxdock_parser::{StepKind, TypeTag};

use super::closure::{LoweredStep, SitedDirective, UnitId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeId(pub u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeKind {
    UnitRoot,
    Block,
    FuncBody {
        name: String,
        line: usize,
        col: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotId(pub u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotBinding {
    pub name: String,
    pub scope: ScopeId,
    pub is_const: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SlotTable {
    pub slots: Vec<SlotBinding>,
}

#[derive(Debug, Clone)]
pub struct ScopeNode {
    pub unit: UnitId,
    pub parent: Option<ScopeId>,
    pub kind: ScopeKind,
    pub slots: Vec<SlotId>,
}

#[derive(Debug, Clone)]
pub struct ScopeGraph {
    pub unit: UnitId,
    pub scopes: Vec<ScopeNode>,
    pub root: ScopeId,
    pub slots: SlotTable,
}

impl ScopeGraph {
    pub fn parent(&self, id: ScopeId) -> Option<ScopeId> {
        self.scopes.get(id.0 as usize).and_then(|n| n.parent)
    }

    pub fn kind(&self, id: ScopeId) -> Option<&ScopeKind> {
        self.scopes.get(id.0 as usize).map(|n| &n.kind)
    }
}

fn push_scope(
    graph: &mut ScopeGraph,
    unit: UnitId,
    parent: Option<ScopeId>,
    kind: ScopeKind,
) -> ScopeId {
    let id = ScopeId(graph.scopes.len() as u32);
    graph.scopes.push(ScopeNode {
        unit,
        parent,
        kind,
        slots: Vec::new(),
    });
    id
}

fn declare(graph: &mut ScopeGraph, scope: ScopeId, name: String, is_const: bool) {
    let id = SlotId(graph.slots.slots.len() as u32);
    graph.slots.slots.push(SlotBinding {
        name: oxdock_parser::strip_sigil(&name).to_string(),
        scope,
        is_const,
    });
    if let Some(node) = graph.scopes.get_mut(scope.0 as usize) {
        node.slots.push(id);
    }
}

fn walk_lowered(graph: &mut ScopeGraph, root: ScopeId, lowered: &[LoweredStep], current: ScopeId) {
    for node in lowered {
        match node {
            LoweredStep::Block { body, guard, .. } => {
                if guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    continue;
                }
                let child = push_scope(graph, graph.unit, Some(current), ScopeKind::Block);
                walk_lowered(graph, root, body, child);
            }
            LoweredStep::Leaf(step) => walk_leaf(graph, root, step, current),
        }
    }
}

fn walk_leaf(graph: &mut ScopeGraph, root: ScopeId, step: &oxdock_parser::Step, current: ScopeId) {
    if !step_live(step) {
        return;
    }
    if let StepKind::FuncDef {
        name, params, body, ..
    } = &step.kind
    {
        let func_scope = push_scope(
            graph,
            graph.unit,
            Some(root),
            ScopeKind::FuncBody {
                name: name.clone(),
                line: step.line,
                col: step.col,
            },
        );
        for (param, _, _) in params {
            declare(graph, func_scope, param.clone(), false);
        }
        let lowered_body = super::closure::lower_blocks(body);
        walk_lowered(graph, root, &lowered_body, func_scope);
        return;
    }
    if let StepKind::For { key_var, var, .. } = &step.kind {
        for child_body in super::import::child_bodies(&step.kind) {
            if child_body.is_empty() {
                continue;
            }
            let child = push_scope(graph, graph.unit, Some(current), ScopeKind::Block);
            if let Some(key) = key_var {
                declare(graph, child, key.clone(), false);
            }
            declare(graph, child, var.clone(), false);
            let lowered_body = super::closure::lower_blocks(child_body);
            walk_lowered(graph, root, &lowered_body, child);
        }
        return;
    }
    if let Some((var, _, is_const)) = step_decl_binding(&step.kind) {
        declare(graph, current, var.to_string(), is_const);
    }
    for child_body in super::import::child_bodies(&step.kind) {
        if child_body.is_empty() {
            continue;
        }
        let child = push_scope(graph, graph.unit, Some(current), ScopeKind::Block);
        let lowered_body = super::closure::lower_blocks(child_body);
        walk_lowered(graph, root, &lowered_body, child);
    }
}

/// One classifier for every variable-binding step (`LET` / `CONST`
/// with its declared spelling, `READ_LINE` / `PROMPT` with none):
/// single owner shared by the scope walk (slot declaration) and the
/// bind pass (tag resolution), so the two can never disagree on
/// which step kinds declare. Returns the raw parser variable name,
/// the declared type spelling when one exists, and constness.
fn step_decl_binding(kind: &StepKind) -> Option<(&str, Option<&str>, bool)> {
    match kind {
        StepKind::Bind {
            var,
            decl_type,
            is_const,
            ..
        } => Some((var.as_str(), Some(decl_type.as_str()), *is_const)),
        StepKind::ReadLine { var } | StepKind::Prompt { var, .. } => {
            Some((var.as_str(), None, false))
        }
        _ => None,
    }
}

pub fn build_scope_graph(unit: UnitId, lowered: &[LoweredStep]) -> ScopeGraph {
    let mut graph = ScopeGraph {
        unit,
        scopes: Vec::new(),
        root: ScopeId(0),
        slots: SlotTable::default(),
    };
    let root = push_scope(&mut graph, unit, None, ScopeKind::UnitRoot);
    graph.root = root;
    walk_lowered(&mut graph, root, lowered, root);
    graph
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FuncSymId(pub u32);

#[derive(Debug, Clone)]
pub struct BoundFuncSig {
    pub sym: FuncSymId,
    pub name: String,
    pub params: Vec<(String, TypeTag, bool)>,
    pub return_tag: TypeTag,
    pub scope: ScopeId,
    pub is_async: bool,
}

pub fn func_scope_id(scopes: &ScopeGraph, name: &str, line: usize, col: usize) -> Option<ScopeId> {
    scopes
        .scopes
        .iter()
        .position(
            |node| matches!(&node.kind, ScopeKind::FuncBody { name: candidate, line: l, col: c } if candidate == name && *l == line && *c == col),
        )
        .map(|idx| ScopeId(idx as u32))
}

pub fn bind_unit_func_sigs(
    lowered: &[LoweredStep],
    scopes: &ScopeGraph,
    resolve_params: &mut impl FnMut(
        &str,
        &[(String, String, bool)],
    ) -> DiagnosticResult<Vec<(String, TypeTag, bool)>>,
    resolve_return: &mut impl FnMut(&str, &str) -> DiagnosticResult<TypeTag>,
) -> DiagnosticResult<Vec<BoundFuncSig>> {
    let mut out = Vec::new();
    collect_sigs_top(lowered, scopes, resolve_params, resolve_return, &mut out)?;
    Ok(out)
}

fn collect_sigs_top(
    lowered: &[LoweredStep],
    scopes: &ScopeGraph,
    resolve_params: &mut impl FnMut(
        &str,
        &[(String, String, bool)],
    ) -> DiagnosticResult<Vec<(String, TypeTag, bool)>>,
    resolve_return: &mut impl FnMut(&str, &str) -> DiagnosticResult<TypeTag>,
    out: &mut Vec<BoundFuncSig>,
) -> DiagnosticResult<()> {
    for node in lowered {
        let LoweredStep::Leaf(step) = node else {
            continue;
        };
        if !step_live(step) {
            continue;
        }
        let StepKind::FuncDef {
            name,
            params,
            return_type,
            is_async,
            ..
        } = &step.kind
        else {
            continue;
        };
        let params = resolve_params(name, params)?;
        let return_tag = resolve_return(name, return_type)?;
        let Some(scope) = func_scope_id(scopes, name, step.line, step.col) else {
            return Err(oxdock_diagnostics::Diagnostic::new(
                "dsl.eval.closure_missing",
                format!("unit has no scope for function `{name}`"),
                oxdock_diagnostics::Diagnostic::make_fields(&[("function", name)]),
            ));
        };
        out.push(BoundFuncSig {
            sym: FuncSymId(out.len() as u32),
            name: name.clone(),
            params,
            return_tag,
            scope,
            is_async: *is_async,
        });
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct BoundBind {
    pub slot: SlotId,
    pub name: String,
    pub tag: TypeTag,
    pub scope: ScopeId,
    pub is_const: bool,
}

pub fn bind_unit_binds(
    lowered: &[LoweredStep],
    scopes: &ScopeGraph,
    resolve: &mut impl FnMut(&str, &str) -> DiagnosticResult<TypeTag>,
) -> DiagnosticResult<Vec<BoundBind>> {
    let root_slots: &[SlotId] = scopes
        .scopes
        .get(scopes.root.0 as usize)
        .map(|node| node.slots.as_slice())
        .unwrap_or(&[]);
    let mut out = Vec::new();
    let mut cursor = 0usize;
    for node in lowered {
        let LoweredStep::Leaf(step) = node else {
            continue;
        };
        if !step_live(step) {
            continue;
        }
        let Some((var, spelling, is_const)) = step_decl_binding(&step.kind) else {
            continue;
        };
        let stripped = oxdock_parser::strip_sigil(var);
        let tag = match spelling {
            Some(spelling) => resolve(stripped, spelling)?,
            None => TypeTag::String,
        };
        let aligned = root_slots.get(cursor).copied().is_some_and(|slot| {
            scopes
                .slots
                .slots
                .get(slot.0 as usize)
                .is_some_and(|binding| binding.name == stripped)
        });
        if !aligned {
            return Err(oxdock_diagnostics::Diagnostic::new(
                "dsl.eval.closure_missing",
                format!("unit has no slot for binding `${stripped}`"),
                oxdock_diagnostics::Diagnostic::make_fields(&[("binding", stripped)]),
            ));
        }
        let slot = root_slots[cursor];
        cursor += 1;
        out.push(BoundBind {
            slot,
            name: stripped.to_string(),
            tag,
            scope: scopes.root,
            is_const,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct FuncReturnProof {
    pub sym: FuncSymId,
    pub effective_return: TypeTag,
    pub has_return: bool,
    pub falls_through: bool,
}

pub fn async_payload_tag(tag: &TypeTag) -> Option<TypeTag> {
    match tag {
        TypeTag::Handle => Some(TypeTag::Any),
        TypeTag::HandleOf(inner) => Some((**inner).clone()),
        _ => None,
    }
}

pub fn prove_unit_func_returns(
    lowered: &[LoweredStep],
    sigs: &[BoundFuncSig],
    scopes: &ScopeGraph,
) -> DiagnosticResult<Vec<FuncReturnProof>> {
    let mut bodies: HashMap<ScopeId, &[oxdock_parser::Step]> = HashMap::new();
    for node in lowered {
        let LoweredStep::Leaf(step) = node else {
            continue;
        };
        if !step_live(step) {
            continue;
        }
        let StepKind::FuncDef { name, body, .. } = &step.kind else {
            continue;
        };
        if let Some(scope) = func_scope_id(scopes, name, step.line, step.col) {
            bodies.insert(scope, body.as_slice());
        }
    }
    let mut out = Vec::with_capacity(sigs.len());
    for sig in sigs {
        let Some(body) = bodies.get(&sig.scope).copied() else {
            return Err(oxdock_diagnostics::Diagnostic::new(
                "dsl.eval.closure_missing",
                format!("unit has no body for function `{}`", sig.name),
                oxdock_diagnostics::Diagnostic::make_fields(&[("function", sig.name.as_str())]),
            ));
        };
        let effective_return = if sig.is_async {
            async_payload_tag(&sig.return_tag).ok_or_else(|| {
                super::diagnostics::check_async_decl_not_handle(&sig.name, &sig.return_tag)
            })?
        } else {
            sig.return_tag.clone()
        };
        let proof = proof_body(body);
        let is_void = matches!(effective_return, TypeTag::Void);
        if proof.has_return && proof.falls_through && !is_void {
            return Err(super::diagnostics::check_func_fallthrough(
                &sig.name,
                &effective_return,
            ));
        }
        if !proof.has_return {
            if is_void || !proof.falls_through {
                out.push(FuncReturnProof {
                    sym: sig.sym,
                    effective_return,
                    has_return: false,
                    falls_through: proof.falls_through,
                });
                continue;
            }
            return Err(super::diagnostics::check_func_no_return(
                &sig.name,
                &effective_return,
            ));
        }
        if proof.bare_return && !is_void {
            return Err(super::diagnostics::check_func_bare_return(
                &sig.name,
                &effective_return,
            ));
        }
        out.push(FuncReturnProof {
            sym: sig.sym,
            effective_return,
            has_return: true,
            falls_through: proof.falls_through,
        });
    }
    Ok(out)
}

struct ProofOut {
    has_return: bool,
    bare_return: bool,
    falls_through: bool,
}

fn proof_body(steps: &[oxdock_parser::Step]) -> ProofOut {
    let mut out = ProofOut {
        has_return: false,
        bare_return: false,
        falls_through: true,
    };
    for step in steps {
        if !step_live(step) {
            continue;
        }
        if proof_guard_conditional(step.guard.as_ref()) {
            let inner = proof_kind(&step.kind);
            out.has_return |= inner.has_return;
            out.bare_return |= inner.bare_return;
            continue;
        }
        let inner = proof_kind(&step.kind);
        out.has_return |= inner.has_return;
        out.bare_return |= inner.bare_return;
        if !inner.falls_through {
            out.falls_through = false;
            return out;
        }
    }
    out
}

fn proof_guard_conditional(guard: Option<&oxdock_parser::GuardExpr>) -> bool {
    match guard {
        None => false,
        Some(expr) => oxdock_parser::guard_satisfiable(expr) && !oxdock_parser::guard_valid(expr),
    }
}

fn proof_kind(kind: &StepKind) -> ProofOut {
    let live = |falls_through: bool| ProofOut {
        has_return: false,
        bare_return: false,
        falls_through,
    };
    match kind {
        StepKind::Return { is_bare, .. } => ProofOut {
            has_return: true,
            bare_return: *is_bare,
            falls_through: false,
        },
        StepKind::Exit(_) => live(false),
        StepKind::Break | StepKind::Continue => live(true),
        StepKind::If {
            then_body,
            else_ifs,
            else_body,
            ..
        } => {
            let mut out = live(true);
            let mut arms_terminal = true;
            let mut arms: Vec<&[oxdock_parser::Step]> = vec![then_body.as_slice()];
            for (_, arm) in else_ifs {
                arms.push(arm.as_slice());
            }
            for arm in arms {
                let arm_out = proof_body(arm);
                out.has_return |= arm_out.has_return;
                out.bare_return |= arm_out.bare_return;
                arms_terminal &= !arm_out.falls_through;
            }
            match else_body {
                Some(arm) => {
                    let arm_out = proof_body(arm);
                    out.has_return |= arm_out.has_return;
                    out.bare_return |= arm_out.bare_return;
                    arms_terminal &= !arm_out.falls_through;
                }
                None => arms_terminal = false,
            }
            out.falls_through = !arms_terminal;
            out
        }
        StepKind::Switch {
            cases,
            default_body,
            ..
        } => {
            let mut out = live(true);
            let mut arms_terminal = true;
            for (_, arm) in cases {
                let arm_out = proof_body(arm);
                out.has_return |= arm_out.has_return;
                out.bare_return |= arm_out.bare_return;
                arms_terminal &= !arm_out.falls_through;
            }
            match default_body {
                Some(arm) => {
                    let arm_out = proof_body(arm);
                    out.has_return |= arm_out.has_return;
                    out.bare_return |= arm_out.bare_return;
                    arms_terminal &= !arm_out.falls_through;
                }
                None => arms_terminal = false,
            }
            out.falls_through = !arms_terminal;
            out
        }
        StepKind::For { body, .. } | StepKind::While { body, .. } => {
            let body_out = proof_body(body);
            ProofOut {
                has_return: body_out.has_return,
                bare_return: body_out.bare_return,
                falls_through: true,
            }
        }
        StepKind::Timeout { body, .. } | StepKind::Isolated { body, .. } => {
            let inner = proof_body(body);
            ProofOut {
                has_return: inner.has_return,
                bare_return: inner.bare_return,
                falls_through: inner.falls_through,
            }
        }
        // Scope-marker leaf: a parsed `WITH_IO [..] { .. }` block is
        // consumed into an io scope, so block contents (if any) ride
        // as siblings in the linear walk, never as children here.
        StepKind::WithIoBlock { .. } => live(true),
        StepKind::Fail { body, .. } => {
            let inner = proof_body(body);
            ProofOut {
                has_return: inner.has_return,
                bare_return: inner.bare_return,
                falls_through: false,
            }
        }
        StepKind::WithIo { cmd, .. } => proof_kind(cmd),
        StepKind::RemoteBlock { .. } | StepKind::AsyncBlock { .. } => live(true),
        StepKind::FuncDef { .. } => live(true),
        _ => {
            let mut out = live(true);
            for child in super::import::child_bodies(kind) {
                let inner = proof_body(child);
                out.has_return |= inner.has_return;
                out.bare_return |= inner.bare_return;
            }
            out
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CallGraph {
    pub earliest: HashMap<String, usize>,
}

pub fn visible_imports_for_func(
    func: &str,
    calls: &CallGraph,
    unit_directives: &[SitedDirective],
) -> HashSet<super::closure::ImportSiteId> {
    let unit_top = unit_directives.iter().filter(|sited| sited.is_unit_top);
    let Some(&at) = calls.earliest.get(func) else {
        return unit_top.map(|sited| sited.site).collect();
    };
    unit_top
        .filter(|sited| sited.step_idx < at)
        .map(|sited| sited.site)
        .collect()
}

pub fn build_visible_imports(
    lowered: &[LoweredStep],
    calls: &CallGraph,
    unit_directives: &[SitedDirective],
) -> HashMap<String, HashSet<super::closure::ImportSiteId>> {
    let mut names: HashSet<String> = calls.earliest.keys().cloned().collect();
    collect_defined_funcs(lowered, &mut names);
    names
        .into_iter()
        .map(|name| {
            let visible = visible_imports_for_func(&name, calls, unit_directives);
            (name, visible)
        })
        .collect()
}

fn step_live(step: &oxdock_parser::Step) -> bool {
    step.guard
        .as_ref()
        .is_none_or(oxdock_parser::guard_satisfiable)
}

fn collect_defined_funcs(lowered: &[LoweredStep], out: &mut HashSet<String>) {
    for node in lowered {
        match node {
            LoweredStep::Block { body, guard, .. } => {
                if guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    continue;
                }
                collect_defined_funcs(body, out);
            }
            LoweredStep::Leaf(step) => collect_slice_defined(std::slice::from_ref(step), out),
        }
    }
}

fn collect_slice_defined(steps: &[oxdock_parser::Step], out: &mut HashSet<String>) {
    for step in steps {
        if !step_live(step) {
            continue;
        }
        if let StepKind::FuncDef { name, .. } = &step.kind {
            out.insert(name.clone());
        }
        for child in super::import::child_bodies(&step.kind) {
            collect_slice_defined(child, out);
        }
    }
}

pub fn build_call_graph(lowered: &[LoweredStep]) -> CallGraph {
    let mut top_direct: HashMap<String, usize> = HashMap::new();
    let mut callees: HashMap<String, Vec<String>> = HashMap::new();
    let mut idx = 0usize;
    collect_top_direct(lowered, &mut top_direct, &mut callees, &mut idx);
    let mut earliest = top_direct;
    for _ in 0..callees.len().saturating_add(1) {
        let mut changed = false;
        for (caller, targets) in callees.clone() {
            let Some(&at) = earliest.get(&caller) else {
                continue;
            };
            for target in targets {
                let entry = earliest.entry(target).or_insert(usize::MAX);
                if *entry > at {
                    *entry = at;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    earliest.retain(|_, at| *at != usize::MAX);
    CallGraph { earliest }
}

fn leaf_names(kind: &StepKind, enter_funcdefs: bool, out: &mut Vec<String>) {
    if let StepKind::Call { name, .. } = kind {
        super::static_check::push_entry_call_name(name, out);
    }
    super::static_check::step_call_names(kind, enter_funcdefs, out);
}

fn collect_top_direct(
    lowered: &[LoweredStep],
    top_direct: &mut HashMap<String, usize>,
    callees: &mut HashMap<String, Vec<String>>,
    idx: &mut usize,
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
                collect_top_direct(body, top_direct, callees, idx);
            }
            LoweredStep::Leaf(step) => {
                if let StepKind::FuncDef { name, body, .. } = &step.kind {
                    if step_live(step) {
                        record_funcdef_callees(name, body, callees);
                    }
                    *idx += 1;
                    continue;
                }
                if step_live(step) {
                    let mut names = Vec::new();
                    leaf_names(&step.kind, false, &mut names);
                    for name in names {
                        top_direct
                            .entry(name)
                            .and_modify(|at| *at = (*at).min(*idx))
                            .or_insert(*idx);
                    }
                    for child in super::import::child_bodies(&step.kind) {
                        collect_nested_funcdefs(child, callees);
                    }
                }
                *idx += 1;
            }
        }
    }
}

fn record_funcdef_callees(
    name: &str,
    body: &[oxdock_parser::Step],
    callees: &mut HashMap<String, Vec<String>>,
) {
    let mut names = Vec::new();
    collect_body_calls(body, &mut names);
    callees.entry(name.to_string()).or_default().extend(names);
    collect_nested_funcdefs(body, callees);
}

fn collect_body_calls(steps: &[oxdock_parser::Step], out: &mut Vec<String>) {
    for step in steps {
        if !step_live(step) {
            continue;
        }
        leaf_names(&step.kind, false, out);
    }
}

fn collect_nested_funcdefs(
    steps: &[oxdock_parser::Step],
    callees: &mut HashMap<String, Vec<String>>,
) {
    for step in steps {
        if !step_live(step) {
            continue;
        }
        if let StepKind::FuncDef { name, body, .. } = &step.kind {
            record_funcdef_callees(name, body, callees);
            continue;
        }
        for child in super::import::child_bodies(&step.kind) {
            collect_nested_funcdefs(child, callees);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxdock_parser::{Guard, GuardExpr, Ns, StepKind};

    fn leaf(kind: StepKind) -> LoweredStep {
        LoweredStep::Leaf(Box::new(oxdock_parser::Step {
            guard: None,
            kind,
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        }))
    }

    fn guarded_leaf(kind: StepKind, guard: GuardExpr) -> LoweredStep {
        LoweredStep::Leaf(Box::new(oxdock_parser::Step {
            guard: Some(guard),
            kind,
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        }))
    }

    fn dead_guard() -> GuardExpr {
        GuardExpr::All(vec![
            GuardExpr::Predicate(Guard::Attr {
                ns: Ns::Bool,
                key: None,
                val: Some("true".to_string()),
            }),
            GuardExpr::Predicate(Guard::Attr {
                ns: Ns::Bool,
                key: None,
                val: Some("false".to_string()),
            }),
        ])
    }

    #[test]
    fn func_body_parents_to_root() {
        let lowered = vec![leaf(StepKind::FuncDef {
            name: "F".to_string(),
            params: Vec::new(),
            return_type: "VOID".to_string(),
            is_async: false,
            body: Vec::new(),
            docs: None,
        })];
        let graph = build_scope_graph(UnitId::ENTRY, &lowered);
        assert_eq!(graph.scopes.len(), 2);
        let func_id = ScopeId(1);
        assert_eq!(graph.parent(func_id), Some(graph.root));
        assert!(matches!(
            graph.kind(func_id),
            Some(ScopeKind::FuncBody { .. })
        ));
    }

    #[test]
    fn nested_blocks_nest_scopes() {
        let lowered = vec![LoweredStep::Block {
            guard: None,
            body: vec![leaf(StepKind::Break)],
            line: 0,
            col: 0,
        }];
        let graph = build_scope_graph(UnitId::ENTRY, &lowered);
        assert_eq!(graph.scopes.len(), 2);
        assert_eq!(graph.parent(ScopeId(1)), Some(graph.root));
    }

    fn bind(var: &str, is_const: bool) -> LoweredStep {
        leaf(StepKind::Bind {
            var: var.to_string(),
            decl_type: "STRING".to_string(),
            is_const,
            rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                name: "$other".to_string(),
            }),
        })
    }

    #[test]
    fn slots_cover_let_params_and_loop_vars() {
        let lowered = vec![
            bind("$a", true),
            leaf(StepKind::FuncDef {
                name: "F".to_string(),
                params: vec![("$p".to_string(), "STRING".to_string(), false)],
                return_type: "VOID".to_string(),
                is_async: false,
                body: vec![oxdock_parser::Step {
                    guard: None,
                    kind: StepKind::Bind {
                        var: "$b".to_string(),
                        decl_type: "STRING".to_string(),
                        is_const: false,
                        rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                            name: "$p".to_string(),
                        }),
                    },
                    scope_enter: 0,
                    scope_exit: 0,
                    line: 0,
                    col: 0,
                }],
                docs: None,
            }),
            leaf(StepKind::For {
                key_var: None,
                key_type: None,
                var: "$x".to_string(),
                var_type: "STRING".to_string(),
                in_expr: oxdock_parser::Expr::Var {
                    name: "$items".to_string(),
                },
                body: vec![oxdock_parser::Step {
                    guard: None,
                    kind: StepKind::Break,
                    scope_enter: 0,
                    scope_exit: 0,
                    line: 0,
                    col: 0,
                }],
            }),
        ];
        let graph = build_scope_graph(UnitId::ENTRY, &lowered);
        let names: Vec<&str> = graph
            .slots
            .slots
            .iter()
            .map(|slot| slot.name.as_str())
            .collect();
        assert_eq!(names, ["a", "p", "b", "x"]);
        assert!(graph.slots.slots[0].is_const);
        assert!(!graph.slots.slots[1].is_const);
        assert_eq!(graph.scopes.len(), 3);
        assert_eq!(graph.scopes[0].slots, vec![SlotId(0)]);
        assert_eq!(graph.scopes[1].slots, vec![SlotId(1), SlotId(2)]);
        assert_eq!(graph.scopes[2].slots, vec![SlotId(3)]);
        assert_eq!(graph.slots.slots[3].scope, ScopeId(2));
    }

    #[test]
    fn dead_guarded_bind_declares_no_slot() {
        let lowered = vec![guarded_leaf(
            StepKind::Bind {
                var: "$a".to_string(),
                decl_type: "STRING".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                    name: "$other".to_string(),
                }),
            },
            dead_guard(),
        )];
        let graph = build_scope_graph(UnitId::ENTRY, &lowered);
        assert!(graph.slots.slots.is_empty());
        assert_eq!(graph.scopes.len(), 1);
    }

    #[test]
    fn earliest_call_skips_funcdef_bodies() {
        let call = leaf(StepKind::Call {
            name: "F".to_string(),
            args: Vec::new(),
        });
        let def = leaf(StepKind::FuncDef {
            name: "G".to_string(),
            params: Vec::new(),
            return_type: "VOID".to_string(),
            is_async: false,
            body: vec![oxdock_parser::Step {
                guard: None,
                kind: StepKind::Call {
                    name: "H".to_string(),
                    args: Vec::new(),
                },
                scope_enter: 0,
                scope_exit: 0,
                line: 0,
                col: 0,
            }],
            docs: None,
        });
        let graph = build_call_graph(&[call, def]);
        assert_eq!(graph.earliest.get("F"), Some(&0));
        assert!(!graph.earliest.contains_key("H"));
    }

    #[test]
    fn transitive_callee_inherits_caller_index() {
        let top = leaf(StepKind::Call {
            name: "OUTER".to_string(),
            args: Vec::new(),
        });
        let outer = leaf(StepKind::FuncDef {
            name: "OUTER".to_string(),
            params: Vec::new(),
            return_type: "VOID".to_string(),
            is_async: false,
            body: vec![oxdock_parser::Step {
                guard: None,
                kind: StepKind::Call {
                    name: "HELPER".to_string(),
                    args: Vec::new(),
                },
                scope_enter: 0,
                scope_exit: 0,
                line: 0,
                col: 0,
            }],
            docs: None,
        });
        let helper = leaf(StepKind::FuncDef {
            name: "HELPER".to_string(),
            params: Vec::new(),
            return_type: "VOID".to_string(),
            is_async: false,
            body: Vec::new(),
            docs: None,
        });
        let graph = build_call_graph(&[top, outer, helper]);
        assert_eq!(graph.earliest.get("OUTER"), Some(&0));
        assert_eq!(graph.earliest.get("HELPER"), Some(&0));
    }

    #[test]
    fn dead_guarded_calls_do_not_pin_earliest() {
        assert!(!oxdock_parser::guard_satisfiable(&dead_guard()));
        let dead = guarded_leaf(
            StepKind::Call {
                name: "F".to_string(),
                args: Vec::new(),
            },
            dead_guard(),
        );
        let live = leaf(StepKind::Call {
            name: "F".to_string(),
            args: Vec::new(),
        });
        let graph = build_call_graph(&[dead.clone(), live]);
        assert_eq!(graph.earliest.get("F"), Some(&1));
        let only_dead = build_call_graph(&[dead]);
        assert!(!only_dead.earliest.contains_key("F"));
    }

    #[test]
    fn dead_guarded_body_calls_do_not_propagate() {
        let outer = leaf(StepKind::FuncDef {
            name: "OUTER".to_string(),
            params: Vec::new(),
            return_type: "VOID".to_string(),
            is_async: false,
            body: vec![oxdock_parser::Step {
                guard: Some(dead_guard()),
                kind: StepKind::Call {
                    name: "WIN_HELPER".to_string(),
                    args: Vec::new(),
                },
                scope_enter: 0,
                scope_exit: 0,
                line: 0,
                col: 0,
            }],
            docs: None,
        });
        let top = leaf(StepKind::Call {
            name: "OUTER".to_string(),
            args: Vec::new(),
        });
        let graph = build_call_graph(&[top, outer]);
        assert_eq!(graph.earliest.get("OUTER"), Some(&0));
        assert!(!graph.earliest.contains_key("WIN_HELPER"));
    }

    fn funcdef(
        name: &str,
        params: Vec<(String, String, bool)>,
        body: Vec<oxdock_parser::Step>,
    ) -> LoweredStep {
        leaf(StepKind::FuncDef {
            name: name.to_string(),
            params,
            return_type: "STRING".to_string(),
            is_async: false,
            body,
            docs: None,
        })
    }

    fn stub_params(
        _name: &str,
        params: &[(String, String, bool)],
    ) -> oxdock_diagnostics::DiagnosticResult<Vec<(String, TypeTag, bool)>> {
        Ok(params
            .iter()
            .map(|(name, _, optional)| {
                (
                    oxdock_parser::strip_sigil(name).to_string(),
                    TypeTag::String,
                    *optional,
                )
            })
            .collect())
    }

    fn stub_return(_name: &str, _spelling: &str) -> oxdock_diagnostics::DiagnosticResult<TypeTag> {
        Ok(TypeTag::String)
    }

    #[test]
    fn func_sigs_bind_params_return_and_scope() {
        let lowered = vec![
            funcdef(
                "F",
                vec![("$p".to_string(), "STRING".to_string(), false)],
                Vec::new(),
            ),
            funcdef("G", Vec::new(), Vec::new()),
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let sigs = bind_unit_func_sigs(&lowered, &scopes, &mut stub_params, &mut stub_return)
            .expect("stubs resolve");
        assert_eq!(sigs.len(), 2);
        assert_eq!(sigs[0].sym, FuncSymId(0));
        assert_eq!(sigs[1].sym, FuncSymId(1));
        assert_eq!(sigs[0].params.len(), 1);
        assert_eq!(sigs[0].params[0].0, "p");
        assert!(super::super::typing::tags_equal(
            &sigs[0].return_tag,
            &TypeTag::String
        ));
        assert_eq!(
            sigs[0].scope,
            func_scope_id(&scopes, "F", 0, 0).expect("func scope")
        );
        assert_eq!(
            sigs[1].scope,
            func_scope_id(&scopes, "G", 0, 0).expect("func scope")
        );
        assert_ne!(sigs[0].scope, sigs[1].scope);
    }

    #[test]
    fn func_sigs_skip_dead_nested_and_block_local() {
        let lowered = vec![
            LoweredStep::Leaf(Box::new(oxdock_parser::Step {
                guard: Some(dead_guard()),
                kind: StepKind::FuncDef {
                    name: "DEAD".to_string(),
                    params: Vec::new(),
                    return_type: "STRING".to_string(),
                    is_async: false,
                    body: Vec::new(),
                    docs: None,
                },
                scope_enter: 0,
                scope_exit: 0,
                line: 0,
                col: 0,
            })),
            leaf(StepKind::If {
                cond: Box::new(oxdock_parser::Expr::Var {
                    name: "$flag".to_string(),
                }),
                then_body: vec![oxdock_parser::Step {
                    guard: None,
                    kind: StepKind::FuncDef {
                        name: "NESTED".to_string(),
                        params: Vec::new(),
                        return_type: "STRING".to_string(),
                        is_async: false,
                        body: Vec::new(),
                        docs: None,
                    },
                    scope_enter: 0,
                    scope_exit: 0,
                    line: 0,
                    col: 0,
                }],
                else_ifs: Vec::new(),
                else_body: None,
            }),
            LoweredStep::Block {
                guard: None,
                body: vec![funcdef("BLOCKED", Vec::new(), Vec::new())],
                line: 0,
                col: 0,
            },
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let sigs = bind_unit_func_sigs(&lowered, &scopes, &mut stub_params, &mut stub_return)
            .expect("stubs resolve");
        assert!(sigs.is_empty());
    }

    #[test]
    fn dead_func_body_declares_no_scopes_or_slots() {
        let inner = oxdock_parser::Step {
            guard: None,
            kind: StepKind::Bind {
                var: "$inner".to_string(),
                decl_type: "STRING".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                    name: "$other".to_string(),
                }),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        };
        let lowered = vec![LoweredStep::Leaf(Box::new(oxdock_parser::Step {
            guard: Some(dead_guard()),
            kind: StepKind::FuncDef {
                name: "DEAD".to_string(),
                params: vec![("$p".to_string(), "STRING".to_string(), false)],
                return_type: "STRING".to_string(),
                is_async: false,
                body: vec![inner],
                docs: None,
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        }))];
        let graph = build_scope_graph(UnitId::ENTRY, &lowered);
        assert_eq!(graph.scopes.len(), 1);
        assert!(graph.slots.slots.is_empty());
    }

    #[test]
    fn sibling_same_name_funcs_bind_distinct_scopes() {
        fn funcdef_at(name: &str, line: usize, col: usize) -> LoweredStep {
            LoweredStep::Leaf(Box::new(oxdock_parser::Step {
                guard: None,
                kind: StepKind::FuncDef {
                    name: name.to_string(),
                    params: Vec::new(),
                    return_type: "STRING".to_string(),
                    is_async: false,
                    body: Vec::new(),
                    docs: None,
                },
                scope_enter: 0,
                scope_exit: 0,
                line,
                col,
            }))
        }
        let lowered = vec![funcdef_at("F", 1, 1), funcdef_at("F", 2, 5)];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let first = func_scope_id(&scopes, "F", 1, 1).expect("first scope");
        let second = func_scope_id(&scopes, "F", 2, 5).expect("second scope");
        assert_ne!(first, second);
        let sigs = bind_unit_func_sigs(&lowered, &scopes, &mut stub_params, &mut stub_return)
            .expect("stubs resolve");
        assert_eq!(sigs.len(), 2);
        assert_eq!(sigs[0].scope, first);
        assert_eq!(sigs[1].scope, second);
    }

    #[test]
    fn func_sigs_propagate_resolver_errors() {
        let lowered = vec![funcdef("F", Vec::new(), Vec::new())];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let mut failing = |_name: &str, _spelling: &str| {
            stub_return("unreachable", "unreachable").and_then(|_| {
                Err(oxdock_diagnostics::Diagnostic::new(
                    "dsl.test.failing",
                    "failing".to_string(),
                    oxdock_diagnostics::Diagnostic::make_fields(&[]),
                ))
            })
        };
        assert!(bind_unit_func_sigs(&lowered, &scopes, &mut stub_params, &mut failing).is_err());
    }

    fn stub_tag(_var: &str, _spelling: &str) -> oxdock_diagnostics::DiagnosticResult<TypeTag> {
        Ok(TypeTag::String)
    }

    fn readline(var: &str) -> LoweredStep {
        leaf(StepKind::ReadLine {
            var: var.to_string(),
        })
    }

    #[test]
    fn binds_resolve_tags_and_link_slots() {
        let lowered = vec![bind("$a", true), bind("$b", false), readline("$c")];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let binds = bind_unit_binds(&lowered, &scopes, &mut stub_tag).expect("stubs resolve");
        assert_eq!(binds.len(), 3);
        assert_eq!(binds[0].name, "a");
        assert_eq!(binds[1].name, "b");
        assert_eq!(binds[2].name, "c");
        assert!(binds[0].is_const);
        assert!(!binds[1].is_const);
        assert!(!binds[2].is_const);
        for bind in &binds {
            assert_eq!(bind.scope, scopes.root);
            assert!(super::super::typing::tags_equal(
                &bind.tag,
                &TypeTag::String
            ));
        }
        assert_eq!(binds[0].slot, SlotId(0));
        assert_eq!(binds[1].slot, SlotId(1));
        assert_eq!(binds[2].slot, SlotId(2));
        assert_eq!(scopes.slots.slots[1].name, "b");
    }

    #[test]
    fn binds_skip_dead_and_block_local() {
        let lowered = vec![
            bind("$top", false),
            guarded_leaf(
                StepKind::Bind {
                    var: "$dead".to_string(),
                    decl_type: "STRING".to_string(),
                    is_const: false,
                    rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                        name: "$other".to_string(),
                    }),
                },
                dead_guard(),
            ),
            LoweredStep::Block {
                guard: None,
                body: vec![bind("$inner", false)],
                line: 0,
                col: 0,
            },
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let binds = bind_unit_binds(&lowered, &scopes, &mut stub_tag).expect("stubs resolve");
        assert_eq!(binds.len(), 1);
        assert_eq!(binds[0].name, "top");
        assert_eq!(binds[0].slot, SlotId(0));
    }

    #[test]
    fn binds_propagate_resolver_errors() {
        let lowered = vec![bind("$a", false)];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let mut failing = |var: &str, _spelling: &str| {
            assert!(
                !var.starts_with('$'),
                "resolver sees sigil-stripped names, got `{var}`"
            );
            stub_tag("unreachable", "unreachable").and_then(|_| {
                Err(oxdock_diagnostics::Diagnostic::new(
                    "dsl.test.failing",
                    "failing".to_string(),
                    oxdock_diagnostics::Diagnostic::make_fields(&[]),
                ))
            })
        };
        assert!(bind_unit_binds(&lowered, &scopes, &mut failing).is_err());
    }

    #[test]
    fn binds_fail_closed_on_scope_mismatch() {
        let lowered = vec![bind("$a", false), bind("$b", false)];
        let scopes = build_scope_graph(UnitId::ENTRY, &[bind("$a", false)]);
        let err = bind_unit_binds(&lowered, &scopes, &mut stub_tag).expect_err("slot must align");
        assert_eq!(err.key(), "dsl.eval.closure_missing");
    }

    fn raw_step(kind: StepKind) -> oxdock_parser::Step {
        oxdock_parser::Step {
            guard: None,
            kind,
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        }
    }

    fn ret_step() -> oxdock_parser::Step {
        raw_step(StepKind::Return {
            expr: Box::new(oxdock_parser::Expr::Literal(oxdock_parser::Value::string(
                "ok".to_string(),
            ))),
            is_bare: false,
        })
    }

    fn bare_ret_step() -> oxdock_parser::Step {
        raw_step(StepKind::Return {
            expr: Box::new(oxdock_parser::Expr::Literal(oxdock_parser::Value::string(
                "".to_string(),
            ))),
            is_bare: true,
        })
    }

    fn func_leaf(
        name: &str,
        return_type: &str,
        is_async: bool,
        body: Vec<oxdock_parser::Step>,
    ) -> LoweredStep {
        LoweredStep::Leaf(Box::new(oxdock_parser::Step {
            guard: None,
            kind: StepKind::FuncDef {
                name: name.to_string(),
                params: Vec::new(),
                return_type: return_type.to_string(),
                is_async,
                body,
                docs: None,
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        }))
    }

    fn sigs_for(lowered: &[LoweredStep], scopes: &ScopeGraph) -> Vec<BoundFuncSig> {
        bind_unit_func_sigs(
            lowered,
            scopes,
            &mut stub_params,
            &mut |_, spelling| match spelling {
                "VOID" => Ok(TypeTag::Void),
                "HANDLE" => Ok(TypeTag::Handle),
                "HANDLE<VOID>" => Ok(TypeTag::HandleOf(std::sync::Arc::new(TypeTag::Void))),
                s if s.starts_with("HANDLE<") => {
                    Ok(TypeTag::HandleOf(std::sync::Arc::new(TypeTag::String)))
                }
                _ => Ok(TypeTag::String),
            },
        )
        .expect("sigs resolve")
    }

    #[test]
    fn return_proofs_cover_void_and_value_paths() {
        let lowered = vec![
            func_leaf("VOID_OK", "VOID", false, Vec::new()),
            func_leaf("VAL_OK", "STRING", false, vec![ret_step()]),
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let sigs = sigs_for(&lowered, &scopes);
        let proofs = prove_unit_func_returns(&lowered, &sigs, &scopes).expect("proofs hold");
        assert_eq!(proofs.len(), 2);
        assert!(!proofs[0].has_return);
        assert!(proofs[1].has_return);
        assert!(!proofs[1].falls_through);
    }

    #[test]
    fn return_proofs_reject_missing_and_fallthrough_and_bare() {
        let missing = vec![func_leaf("MISSING", "STRING", false, Vec::new())];
        let scopes = build_scope_graph(UnitId::ENTRY, &missing);
        let sigs = sigs_for(&missing, &scopes);
        assert!(prove_unit_func_returns(&missing, &sigs, &scopes).is_err());

        let fallthrough = vec![func_leaf(
            "FALL",
            "STRING",
            false,
            vec![raw_step(StepKind::If {
                cond: Box::new(oxdock_parser::Expr::Literal(oxdock_parser::Value::bool(
                    true,
                ))),
                then_body: vec![ret_step()],
                else_ifs: Vec::new(),
                else_body: None,
            })],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &fallthrough);
        let sigs = sigs_for(&fallthrough, &scopes);
        assert!(prove_unit_func_returns(&fallthrough, &sigs, &scopes).is_err());

        let bare = vec![func_leaf("BARE", "STRING", false, vec![bare_ret_step()])];
        let scopes = build_scope_graph(UnitId::ENTRY, &bare);
        let sigs = sigs_for(&bare, &scopes);
        assert!(prove_unit_func_returns(&bare, &sigs, &scopes).is_err());
    }

    #[test]
    fn return_proofs_gate_async_handle_shape() {
        let bad_async = vec![func_leaf("BAD_ASYNC", "STRING", true, vec![ret_step()])];
        let scopes = build_scope_graph(UnitId::ENTRY, &bad_async);
        let sigs = sigs_for(&bad_async, &scopes);
        assert!(prove_unit_func_returns(&bad_async, &sigs, &scopes).is_err());

        let good_async = vec![func_leaf(
            "GOOD_ASYNC",
            "HANDLE<STRING>",
            true,
            vec![ret_step()],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &good_async);
        let sigs = sigs_for(&good_async, &scopes);
        let proofs = prove_unit_func_returns(&good_async, &sigs, &scopes).expect("handle holds");
        assert_eq!(proofs.len(), 1);
        assert!(async_payload_tag(&sigs[0].return_tag).is_some());
    }

    #[test]
    fn return_proofs_branch_coverage_needs_all_arms() {
        let both_arms = vec![func_leaf(
            "BOTH",
            "STRING",
            false,
            vec![raw_step(StepKind::If {
                cond: Box::new(oxdock_parser::Expr::Literal(oxdock_parser::Value::bool(
                    true,
                ))),
                then_body: vec![ret_step()],
                else_ifs: Vec::new(),
                else_body: Some(vec![ret_step()]),
            })],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &both_arms);
        let sigs = sigs_for(&both_arms, &scopes);
        let proofs = prove_unit_func_returns(&both_arms, &sigs, &scopes).expect("both arms end");
        assert!(!proofs[0].falls_through);
    }

    #[test]
    fn return_proofs_accept_async_void_payloads() {
        let empty = vec![func_leaf("BG_EMPTY", "HANDLE<VOID>", true, Vec::new())];
        let scopes = build_scope_graph(UnitId::ENTRY, &empty);
        let sigs = sigs_for(&empty, &scopes);
        let proofs = prove_unit_func_returns(&empty, &sigs, &scopes).expect("void payload holds");
        assert_eq!(proofs.len(), 1);
        assert!(!proofs[0].has_return);
        assert!(super::super::typing::tags_equal(
            &proofs[0].effective_return,
            &TypeTag::Void
        ));

        let bare = vec![func_leaf(
            "BG_BARE",
            "HANDLE<VOID>",
            true,
            vec![bare_ret_step()],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &bare);
        let sigs = sigs_for(&bare, &scopes);
        prove_unit_func_returns(&bare, &sigs, &scopes).expect("bare void return holds");
    }

    #[test]
    fn return_proofs_accept_diverging_exit_and_fail() {
        let exit = vec![func_leaf(
            "ABORT",
            "STRING",
            false,
            vec![raw_step(StepKind::Exit(oxdock_parser::Arg::String(
                "1".to_string(),
                false,
            )))],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &exit);
        let sigs = sigs_for(&exit, &scopes);
        let proofs = prove_unit_func_returns(&exit, &sigs, &scopes).expect("exit diverges");
        assert!(!proofs[0].has_return);
        assert!(!proofs[0].falls_through);

        let fail = vec![func_leaf(
            "DIE",
            "STRING",
            false,
            vec![raw_step(StepKind::Fail {
                code: None,
                message: None,
                body: Vec::new(),
            })],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &fail);
        let sigs = sigs_for(&fail, &scopes);
        let proofs = prove_unit_func_returns(&fail, &sigs, &scopes).expect("fail diverges");
        assert!(!proofs[0].falls_through);
    }

    #[test]
    fn return_proofs_see_through_with_io_forms() {
        let single = vec![func_leaf(
            "PIPED",
            "STRING",
            false,
            vec![raw_step(StepKind::WithIo {
                bindings: Vec::new(),
                cmd: Box::new(StepKind::Return {
                    expr: Box::new(oxdock_parser::Expr::Literal(oxdock_parser::Value::string(
                        "ok".to_string(),
                    ))),
                    is_bare: false,
                }),
            })],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &single);
        let sigs = sigs_for(&single, &scopes);
        let proofs = prove_unit_func_returns(&single, &sigs, &scopes).expect("with-io holds");
        assert!(proofs[0].has_return);
        assert!(!proofs[0].falls_through);

        let marker = oxdock_parser::Step {
            guard: None,
            kind: StepKind::WithIoBlock {
                bindings: Vec::new(),
            },
            scope_enter: 1,
            scope_exit: 0,
            line: 0,
            col: 0,
        };
        let tail = oxdock_parser::Step {
            guard: None,
            kind: StepKind::Return {
                expr: Box::new(oxdock_parser::Expr::Literal(oxdock_parser::Value::string(
                    "ok".to_string(),
                ))),
                is_bare: false,
            },
            scope_enter: 0,
            scope_exit: 1,
            line: 0,
            col: 0,
        };
        let block = vec![func_leaf("BLOCKED", "STRING", false, vec![marker, tail])];
        let scopes = build_scope_graph(UnitId::ENTRY, &block);
        let sigs = sigs_for(&block, &scopes);
        let proofs = prove_unit_func_returns(&block, &sigs, &scopes).expect("block holds");
        assert!(proofs[0].has_return);
        assert!(!proofs[0].falls_through);
    }

    #[test]
    fn visible_imports_follow_call_dominance() {
        use super::super::closure::{lower_imports, with_sites};
        let table = oxdock_parser::ModuleTable::default();
        let lowered = vec![
            leaf(StepKind::ImportFuncs {
                path: "STD".to_string(),
                alias: None,
                func_names: Vec::new(),
                type_names: Vec::new(),
            }),
            leaf(StepKind::Call {
                name: "F".to_string(),
                args: Vec::new(),
            }),
            leaf(StepKind::ImportFile {
                path: "lib.oxfile".to_string(),
                alias: "L".to_string(),
            }),
        ];
        let directives = with_sites(UnitId::ENTRY, lower_imports(&lowered, &table, |_| false));
        assert_eq!(directives.len(), 2);
        let calls = build_call_graph(&lowered);
        assert_eq!(calls.earliest.get("F"), Some(&1));
        let visible = visible_imports_for_func("F", &calls, &directives);
        assert!(visible.contains(&super::super::closure::ImportSiteId(0)));
        assert!(!visible.contains(&super::super::closure::ImportSiteId(1)));
        let uncalled = visible_imports_for_func("NEVER", &calls, &directives);
        assert_eq!(uncalled.len(), 2);
        let mut per_unit = HashMap::new();
        per_unit.insert(UnitId::ENTRY, directives);
        per_unit.insert(
            UnitId(1),
            with_sites(
                UnitId(1),
                lower_imports(
                    &[leaf(StepKind::ImportFuncs {
                        path: "STD".to_string(),
                        alias: None,
                        func_names: Vec::new(),
                        type_names: Vec::new(),
                    })],
                    &table,
                    |_| false,
                ),
            ),
        );
        assert_eq!(per_unit[&UnitId::ENTRY].len(), 2);
        assert_eq!(per_unit[&UnitId(1)].len(), 1);
        let entry_visible = visible_imports_for_func("F", &calls, &per_unit[&UnitId::ENTRY]);
        assert_eq!(entry_visible.len(), 1);
    }

    #[test]
    fn block_scoped_imports_stay_out_of_func_visibility() {
        use super::super::closure::{ImportSiteId, lower_imports, with_sites};
        let table = oxdock_parser::ModuleTable::default();
        let lowered = vec![
            leaf(StepKind::ImportFuncs {
                path: "STD".to_string(),
                alias: None,
                func_names: Vec::new(),
                type_names: Vec::new(),
            }),
            LoweredStep::Block {
                guard: None,
                body: vec![leaf(StepKind::ImportFuncs {
                    path: "TEST".to_string(),
                    alias: None,
                    func_names: Vec::new(),
                    type_names: Vec::new(),
                })],
                line: 0,
                col: 0,
            },
            LoweredStep::Block {
                guard: Some(dead_guard()),
                body: vec![leaf(StepKind::ImportFile {
                    path: "dead.oxfile".to_string(),
                    alias: "D".to_string(),
                })],
                line: 0,
                col: 0,
            },
            leaf(StepKind::Call {
                name: "F".to_string(),
                args: Vec::new(),
            }),
        ];
        let directives = with_sites(UnitId::ENTRY, lower_imports(&lowered, &table, |_| false));
        assert_eq!(directives.len(), 2);
        assert!(directives[0].is_unit_top);
        assert!(!directives[1].is_unit_top);
        let calls = build_call_graph(&lowered);
        assert_eq!(calls.earliest.get("F"), Some(&2));
        let visible = visible_imports_for_func("F", &calls, &directives);
        assert!(visible.contains(&ImportSiteId(0)));
        assert!(!visible.contains(&ImportSiteId(1)));
        let uncalled = visible_imports_for_func("NEVER", &calls, &directives);
        assert_eq!(uncalled, HashSet::from([ImportSiteId(0)]));
    }
}
