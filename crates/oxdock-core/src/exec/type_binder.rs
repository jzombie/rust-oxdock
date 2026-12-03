use std::collections::{HashMap, HashSet};

use super::closure::{LoweredStep, SitedDirective, UnitId};
use oxdock_parser::StepKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeId(pub u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeKind {
    UnitRoot,
    Block,
    FuncBody { name: String },
}

#[derive(Debug, Clone)]
pub struct ScopeNode {
    pub unit: UnitId,
    pub parent: Option<ScopeId>,
    pub kind: ScopeKind,
}

#[derive(Debug, Clone)]
pub struct ScopeGraph {
    pub unit: UnitId,
    pub scopes: Vec<ScopeNode>,
    pub root: ScopeId,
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
    graph.scopes.push(ScopeNode { unit, parent, kind });
    id
}

fn walk_lowered(graph: &mut ScopeGraph, root: ScopeId, lowered: &[LoweredStep], current: ScopeId) {
    for node in lowered {
        match node {
            LoweredStep::Block { body, .. } => {
                let child = push_scope(graph, graph.unit, Some(current), ScopeKind::Block);
                walk_lowered(graph, root, body, child);
            }
            LoweredStep::Leaf(step) => walk_leaf(graph, root, step, current),
        }
    }
}

fn walk_leaf(graph: &mut ScopeGraph, root: ScopeId, step: &oxdock_parser::Step, current: ScopeId) {
    if let StepKind::FuncDef { name, body, .. } = &step.kind {
        let func_scope = push_scope(
            graph,
            graph.unit,
            Some(root),
            ScopeKind::FuncBody { name: name.clone() },
        );
        let lowered_body = super::closure::lower_blocks(body);
        walk_lowered(graph, root, &lowered_body, func_scope);
        return;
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

pub fn build_scope_graph(unit: UnitId, lowered: &[LoweredStep]) -> ScopeGraph {
    let mut graph = ScopeGraph {
        unit,
        scopes: Vec::new(),
        root: ScopeId(0),
    };
    let root = push_scope(&mut graph, unit, None, ScopeKind::UnitRoot);
    graph.root = root;
    walk_lowered(&mut graph, root, lowered, root);
    graph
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
