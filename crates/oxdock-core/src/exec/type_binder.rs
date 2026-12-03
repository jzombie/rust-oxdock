use std::collections::HashMap;

use super::closure::{LoweredStep, UnitId};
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
            LoweredStep::Block { body, .. } => collect_top_direct(body, top_direct, callees, idx),
            LoweredStep::Leaf(step) => {
                if let StepKind::FuncDef { name, body, .. } = &step.kind {
                    let mut names = Vec::new();
                    for sub in body {
                        leaf_names(&sub.kind, true, &mut names);
                    }
                    callees.entry(name.clone()).or_default().extend(names);
                    *idx += 1;
                    continue;
                }
                let live = step
                    .guard
                    .as_ref()
                    .is_none_or(oxdock_parser::guard_satisfiable);
                if live {
                    let mut names = Vec::new();
                    leaf_names(&step.kind, false, &mut names);
                    for name in names {
                        top_direct
                            .entry(name)
                            .and_modify(|at| *at = (*at).min(*idx))
                            .or_insert(*idx);
                    }
                }
                *idx += 1;
            }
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
}
