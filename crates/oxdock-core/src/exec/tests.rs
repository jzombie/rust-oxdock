use super::steps::{ExecuteSteps, execute_steps};
use super::*;

use indoc::indoc;
use oxdock_fs::{EntryKind, GuardedPath, MockFs, WorkspaceFs, to_forward_slashes};
use oxdock_parser::{Expr, Guard, GuardExpr, IoBinding, IoStream, STD_MODULE_NAME, StepKind};
use oxdock_process::{
    BackgroundHandle, CommandContext, CommandMode, CommandOptions, CommandResult, CommandStdin,
    MockProcessManager, MockRunCall, ProcessManager, SharedInput,
};
use oxdock_sys_test_utils::{TestEnvGuard, can_create_symlinks, exit_status_from_code};
use std::collections::HashMap;
use std::process::ExitStatus;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Run steps expecting failure: discards the success payload (which now
/// carries the filesystem handle back) so error assertions stay ergonomic.
fn run_expect_err<P: ProcessManager>(
    fs: Box<dyn WorkspaceFs>,
    steps: &[Step],
    process: P,
) -> anyhow::Error {
    run_steps_with_manager(fs, steps, process, ExecIo::new())
        .map(|_| ())
        .map_err(anyhow::Error::from)
        .unwrap_err()
}

#[test]
fn run_records_env_and_cwd() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "FOO".into(),
                value: "bar".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Run("echo hi".into()),
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let mock = MockProcessManager::default();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new()).unwrap();
    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 1);
    let MockRunCall {
        script,
        cwd,
        envs,
        cargo_target_dir,
        ..
    } = &runs[0];
    assert_eq!(script, "echo hi");
    assert_eq!(cwd, root.as_path());
    assert_ne!(
        cargo_target_dir,
        &root.join(".cargo-target").unwrap().to_path_buf(),
        "cargo outputs must stay out of the workspace tree (isolated scratch)"
    );
    assert_eq!(envs.get("FOO"), Some(&"bar".into()));
}

#[test]
fn run_expands_env_values() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "FOO".into(),
                value: "bar".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Run("echo {{ env:FOO }}".into()),
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let mock = MockProcessManager::default();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new()).unwrap();
    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].script, "echo bar");
}

#[test]
fn run_shell_routes_dollar_forms_to_dsl_or_shell() {
    use oxdock_parser::{Expr, Value};

    // `$var` maps to the DSL variable; `\$var` is routed to the shell
    // untouched (backslash consumed, no DSL expansion); `{{ $var }}` and
    // `{{ env:K }}` interpolate; `\{{ $var }}` stays literal braces.
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let scripts = [
        "RUN echo $who",
        "RUN echo \\$who",
        "RUN echo \"{{ $who }}\"",
        "RUN echo \"\\{{ $who }}\"",
        "RUN echo \"{{ env:FOO }}\"",
        // Embedded in larger text, an undefined `$var` passes through for
        // the shell (a lone `$undefined` instead bails as a likely typo).
        "RUN echo hi-$undefined_var_xyz",
    ];
    let mut steps = vec![
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "FOO".into(),
                value: "bar".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Bind {
                var: "who".into(),
                decl_type: "STRING".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(Expr::Literal(Value::string(
                    "world".to_string(),
                ))),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    for script in scripts {
        let parsed = crate::parse_script(script).unwrap();
        steps.extend(parsed);
    }
    let mock = MockProcessManager::default();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new()).unwrap();
    let runs = mock.recorded_runs();
    let scripts: Vec<_> = runs.iter().map(|r| r.script.as_str()).collect();
    assert_eq!(
        scripts,
        vec![
            "echo world",
            "echo $who",
            "echo world",
            "echo {{ $who }}",
            "echo bar",
            "echo hi-$undefined_var_xyz",
        ]
    );
}

#[test]
fn run_exec_resolves_and_flattens_argv() {
    use oxdock_parser::{Arg, Expr, Value};

    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "GREETING".into(),
                value: "hi".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Bind {
                var: "args".into(),
                decl_type: "LIST<STRING>".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(Expr::List(vec![
                    Expr::Literal(Value::string("-v".to_string())),
                    Expr::Literal(Value::string("--all".to_string())),
                ])),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::RunExec {
                argv: vec![
                    Arg::Expr(Expr::Literal(Value::string("cargo".to_string()))),
                    Arg::Expr(Expr::Var {
                        name: "args".to_string(),
                    }),
                    Arg::Expr(Expr::Literal(Value::int(3))),
                    Arg::Expr(Expr::Literal(Value::bool(true))),
                    Arg::String("{{ env:GREETING }}".to_string(), false),
                    // Escapes stay literal and pass through directly.
                    Arg::String("\\$literal".to_string(), false),
                    Arg::String("\\{{ env:GREETING }}".to_string(), false),
                ],
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let mock = MockProcessManager::default();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new()).unwrap();
    let runs = mock.recorded_argv_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].argv,
        vec![
            "cargo",
            "-v",
            "--all",
            "3",
            "true",
            "hi",
            "\\$literal",
            "{{ env:GREETING }}"
        ]
    );
    // Shell dispatch must not have been used.
    assert!(mock.recorded_runs().is_empty());
}

#[test]
fn run_exec_rejects_map_elements_with_type_error() {
    use oxdock_parser::{Arg, Expr, Value};

    let root = GuardedPath::new_root_from_str(".").unwrap();
    let mut map = std::collections::BTreeMap::new();
    map.insert("k".to_string(), Value::string("v".to_string()));
    let steps = vec![Step {
        guard: None,
        kind: StepKind::RunExec {
            argv: vec![Arg::Expr(Expr::Literal(Value::map(map)))],
        },
        scope_enter: 0,
        scope_exit: 0,
        line: 0,
        col: 0,
    }];
    let mock = MockProcessManager::default();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, mock);
    assert!(
        format!("{err:#}").contains("must be a string"),
        "unexpected error: {err:#}"
    );
}

#[test]
fn run_exec_resolves_every_variable_type() {
    use oxdock_parser::{Arg, Expr, Value};

    // Every localized variable type extrapolates through exec-form argv:
    // `$var`, `$map.key`, `{{ env:K }}`, `{{ $var }}`, `{{ $map.key }}`.
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let mut map = std::collections::BTreeMap::new();
    map.insert("k".to_string(), Value::string("keyval".to_string()));
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "FOO".into(),
                value: "bar".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Bind {
                var: "who".into(),
                decl_type: "STRING".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(Expr::Literal(Value::string(
                    "world".to_string(),
                ))),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Bind {
                var: "m".into(),
                decl_type: "MAP<k: STRING>".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(Expr::Map(vec![(
                    "k".to_string(),
                    Expr::Literal(Value::string("keyval".to_string())),
                )])),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::RunExec {
                argv: vec![
                    Arg::Expr(Expr::Literal(Value::string("echo".to_string()))),
                    // Whole-element `$var` and `$map.key` references.
                    Arg::Expr(Expr::Var {
                        name: "who".to_string(),
                    }),
                    Arg::Expr(Expr::KeyPath {
                        base: "m".to_string(),
                        keys: vec!["k".to_string()],
                    }),
                    // Template placeholders in string elements.
                    Arg::String("{{ env:FOO }}".to_string(), false),
                    Arg::String("{{ $who }}".to_string(), false),
                    Arg::String("{{ $m.k }}".to_string(), false),
                    Arg::Expr(Expr::Literal(Value::string("{{ $who }}".to_string()))),
                ],
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let mock = MockProcessManager::default();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new()).unwrap();
    let runs = mock.recorded_argv_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].argv,
        vec!["echo", "world", "keyval", "bar", "world", "keyval", "world"]
    );
}

#[test]
fn run_exec_expands_templates_in_literal_elements_once() {
    use oxdock_parser::{Arg, Expr, Value};

    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "GREETING".into(),
                value: "hi".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::RunExec {
                argv: vec![
                    Arg::Expr(Expr::Literal(Value::string("echo".to_string()))),
                    // Quoted `{{ ... }}` templates interpolate...
                    Arg::Expr(Expr::Literal(Value::string(
                        "{{ env:GREETING }}".to_string(),
                    ))),
                    // ...while `\{{ ... }}` escapes stay literal (single pass).
                    Arg::Expr(Expr::Literal(Value::string(
                        "\\{{ env:GREETING }}".to_string(),
                    ))),
                ],
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let mock = MockProcessManager::default();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new()).unwrap();
    let runs = mock.recorded_argv_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].argv, vec!["echo", "hi", "{{ env:GREETING }}"]);
}

#[test]
fn run_exec_processes_escapes_and_keeps_metachars_literal() {
    use oxdock_parser::{Arg, Expr, Value};

    // Backslash escapes resolve exactly once (`\"` -> `"`, `\\` -> `\`,
    // `\n` -> newline); shell metacharacters (`; $() `` > |`) are never
    // interpreted and reach argv verbatim : there is no shell to escape for.
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![Step {
        guard: None,
        kind: StepKind::RunExec {
            argv: vec![
                Arg::Expr(Expr::Literal(Value::string("echo".to_string()))),
                Arg::Expr(Expr::Literal(Value::string("a\\\"b\\\\c\\nd".to_string()))),
                Arg::Expr(Expr::Literal(Value::string(
                    "a; b $(c) `d` > e | f".to_string(),
                ))),
            ],
        },
        scope_enter: 0,
        scope_exit: 0,
        line: 0,
        col: 0,
    }];
    let mock = MockProcessManager::default();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new()).unwrap();
    let runs = mock.recorded_argv_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].argv,
        vec!["echo", "a\"b\\c\nd", "a; b $(c) `d` > e | f"]
    );
}

#[test]
fn run_exec_treats_variable_values_as_opaque() {
    use oxdock_parser::{Arg, Expr, Value};

    // A variable holding literal `{{ ... }}` text must pass through
    // verbatim: expansion applies to script-literal source text only,
    // never to evaluated runtime values (no second-order expansion).
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "SECRET".into(),
                value: "leaked".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Bind {
                var: "data".into(),
                decl_type: "STRING".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(Expr::Literal(Value::string(
                    "\\{{ env:SECRET }}".to_string(),
                ))),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::RunExec {
                argv: vec![
                    Arg::Expr(Expr::Literal(Value::string("echo".to_string()))),
                    Arg::Expr(Expr::Var {
                        name: "data".to_string(),
                    }),
                ],
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let mock = MockProcessManager::default();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new()).unwrap();
    let runs = mock.recorded_argv_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].argv, vec!["echo", "{{ env:SECRET }}"]);
}

#[test]
fn async_completion_short_circuits_pipeline() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![
        async_step("sleep"),
        Step {
            guard: None,
            kind: StepKind::Run("echo after".into()),
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let mock = MockProcessManager::default();
    mock.push_bg_plan(0, success_status());
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    // Pipeline should succeed : foreground step runs after async completes
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new()).unwrap();
    // The parent's mock records the foreground step
    let recorded = mock.recorded_runs();
    let runs: Vec<_> = recorded.iter().map(|r| r.script.as_str()).collect();
    assert!(
        runs.contains(&"echo after"),
        "foreground step should execute, got: {runs:?}"
    );
}

#[test]
fn exit_kills_background_processes() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![
        async_step("bg-task"),
        Step {
            guard: None,
            kind: StepKind::Exit(oxdock_parser::Arg::String("5".to_string(), false)),
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let mock = MockProcessManager::default();
    mock.push_bg_plan(100, success_status());
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, mock.clone());
    assert!(
        format!("{err:#}").contains("EXIT requested with code 5"),
        "unexpected error: {err}"
    );
}

#[test]
fn symlink_errors_report_underlying_cause() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Write {
                path: "taken.txt".into(),
                contents: Some("taken".into()),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Symlink {
                from_workspace: None,
                from: "taken.txt".into(),
                to: "taken.txt".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let err = run_steps_without_snapshot(&root, &steps).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("step 2 (SYMLINK taken.txt taken.txt)"),
        "error should include step context: {msg}"
    );
    assert!(
        msg.contains("SYMLINK destination already exists"),
        "error should surface underlying cause: {msg}"
    );
}

#[test]
fn scoped_bare_harvest_unwinds_on_pop() {
    // Runtime mirror of the static harvest frames: a bare harvest
    // recorded inside a lexical scope is visible there (retained
    // edges filtered by executed sites), then unwound by the same
    // `pop_scope` retain that reaps site frames. Unit-top records
    // persist across the pop.
    use super::closure::{ImportDirective, ImportSiteId, ImportSiteKey, SitedDirective, UnitId};
    use super::import::{harvest_visible_for_unit, record_executed_import_site};
    use super::state::{RetainedClosure, RetainedTypeHarvest, TypeHarvestOrigin};
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let unit = "entry";
    assert!(
        !harvest_visible_for_unit(&state, unit).contains("BAR"),
        "starts invisible"
    );
    // Compile-once retention: one unit-top edge (TOP) and one
    // block-local edge (BAR), each with its own site.
    let mut retained = RetainedClosure::default();
    retained.directives.insert(
        unit.to_string(),
        vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                directive: ImportDirective::HostTypes {
                    host: "STD".to_string(),
                    alias: None,
                    types: vec!["TOP".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
                defining: None,
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 1,
                is_unit_top: false,
                guard: None,
                directive: ImportDirective::HostTypes {
                    host: "STD".to_string(),
                    alias: None,
                    types: vec!["BAR".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
                defining: None,
            },
        ],
    );
    retained.type_harvests.insert(
        unit.to_string(),
        vec![
            RetainedTypeHarvest {
                site: ImportSiteId(0),
                is_unit_top: true,
                name: "TOP".to_string(),
                origin: TypeHarvestOrigin::Host {
                    host: "STD".to_string(),
                },
            },
            RetainedTypeHarvest {
                site: ImportSiteId(1),
                is_unit_top: false,
                name: "BAR".to_string(),
                origin: TypeHarvestOrigin::Host {
                    host: "STD".to_string(),
                },
            },
        ],
    );
    state.closure = std::sync::Arc::new(retained);
    // Unit-top record persists.
    record_executed_import_site(
        &mut state,
        unit,
        Some(ImportSiteKey::HostTypes {
            host: "STD".to_string(),
            alias: None,
            types: vec!["TOP".to_string()],
        }),
    )
    .expect("unit-top site records");
    // Scoped record inside a pushed scope.
    state.push_scope();
    record_executed_import_site(
        &mut state,
        unit,
        Some(ImportSiteKey::HostTypes {
            host: "STD".to_string(),
            alias: None,
            types: vec!["BAR".to_string()],
        }),
    )
    .expect("scoped site records");
    let visible = harvest_visible_for_unit(&state, unit);
    assert!(visible.contains("BAR"), "scoped harvest visible inside");
    assert!(visible.contains("TOP"), "unit-top harvest visible inside");
    state.pop_scope().expect("pop unwinds");
    let visible = harvest_visible_for_unit(&state, unit);
    assert!(
        !visible.contains("BAR"),
        "scoped harvest unwinds with its block"
    );
    assert!(visible.contains("TOP"), "unit-top harvest survives the pop");
    // Single-name projection agrees with the full bindings map:
    // every visible name serves the identical entry, and the
    // unwound name misses on both paths. Pins the per-lookup
    // fast path to the full projection through production reads.
    // Shapes compare structurally (`TypeTag` has no `PartialEq`).
    let entries = state.visible_harvest_entries_for_unit(unit);
    for name in harvest_visible_for_unit(&state, unit) {
        let single = state.harvest_entry_for_unit(unit, &name);
        let full = entries.get(&name).cloned();
        match (single, full) {
            (Some(left), Some(right)) => {
                assert_eq!(left.raw, right.raw, "raw agrees for {name}");
                assert_eq!(left.from_host, right.from_host, "origin agrees for {name}");
                match (left.shape, right.shape) {
                    (Some(a), Some(b)) => {
                        assert!(super::typing::tags_equal(&a, &b), "shape agrees for {name}")
                    }
                    (None, None) => {}
                    (a, b) => panic!("shape presence disagrees for {name}: {a:?} vs {b:?}"),
                }
            }
            (left, right) => panic!("presence disagrees for {name}: {left:?} vs {right:?}"),
        }
    }
    assert!(state.harvest_entry_for_unit(unit, "BAR").is_none());
    assert!(!entries.contains_key("BAR"));
}

#[test]
fn qualified_harvest_projections_agree_with_full_bindings() {
    // Parity across the three harvest projections for qualified
    // `ALIAS::TYPE` names: the single-name read, the keys-only
    // read, and the full bindings map. Covers `FileFull`, an
    // aliased `FileHarvest`, block-local shadowing of a unit-top
    // `ALIAS::T` from a different defining file (same shape so the
    // record stays idempotent at the collision gate, distinct raw
    // so the winner stays observable), host-fallback exclusion
    // (`defining: None`), and multi-separator rejection. Every
    // site executes through `record_executed_import_site`, the
    // production record path.
    use super::closure::{ImportDirective, ImportSiteId, ImportSiteKey, SitedDirective, UnitId};
    use super::import::{harvest_visible_for_unit, record_executed_import_site};
    use super::state::RetainedClosure;
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let unit = "entry";
    let mut retained = RetainedClosure::default();
    retained.directives.insert(
        unit.to_string(),
        vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                directive: ImportDirective::FileFull {
                    path: "lib/one".to_string(),
                    alias: "A".to_string(),
                    span: oxdock_diagnostics::Span::default(),
                },
                defining: Some("lib/one".to_string()),
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 1,
                is_unit_top: false,
                guard: None,
                directive: ImportDirective::FileHarvest {
                    path: "lib/two".to_string(),
                    alias: Some("A".to_string()),
                    funcs: Vec::new(),
                    types: vec!["WIDGET".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
                defining: Some("lib/two".to_string()),
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(2),
                step_idx: 2,
                is_unit_top: true,
                guard: None,
                directive: ImportDirective::FileHarvest {
                    path: "missing".to_string(),
                    alias: Some("H".to_string()),
                    funcs: Vec::new(),
                    types: vec!["GHOST".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
                defining: None,
            },
        ],
    );
    retained
        .file_exports
        .insert("lib/one".to_string(), vec!["WIDGET".to_string()]);
    retained
        .file_exports
        .insert("lib/two".to_string(), vec!["WIDGET".to_string()]);
    retained.type_aliases.insert(
        "lib/one".to_string(),
        vec![super::type_binder::BoundTypeAlias {
            name: "WIDGET".to_string(),
            tag: TypeTag::String,
            target: "ONE_RAW".to_string(),
            site: super::type_binder::DefSite::new(1, 1),
            scope: Some(super::type_binder::ScopeId(0)),
            is_unit_top: true,
        }],
    );
    retained.type_aliases.insert(
        "lib/two".to_string(),
        vec![super::type_binder::BoundTypeAlias {
            name: "WIDGET".to_string(),
            tag: TypeTag::String,
            target: "TWO_RAW".to_string(),
            site: super::type_binder::DefSite::new(1, 1),
            scope: Some(super::type_binder::ScopeId(0)),
            is_unit_top: true,
        }],
    );
    state.closure = std::sync::Arc::new(retained);
    // Unit-top `FileFull` alone: the qualified name serves lib/one.
    record_executed_import_site(
        &mut state,
        unit,
        Some(ImportSiteKey::FileFull {
            path: "lib/one".to_string(),
            alias: "A".to_string(),
        }),
    )
    .expect("unit-top site records");
    assert_eq!(
        harvest_visible_for_unit(&state, unit),
        std::collections::HashSet::from(["A::WIDGET".to_string()]),
        "unit-top FileFull publishes its qualified name",
    );
    let entry = state
        .harvest_entry_for_unit(unit, "A::WIDGET")
        .expect("unit-top entry serves");
    assert_eq!(entry.raw.0, "ONE_RAW");
    // Block-local aliased harvest shadows the unit-top file: same
    // shape keeps the record idempotent, the raw proves the scope
    // file won on every projection.
    state.push_scope();
    record_executed_import_site(
        &mut state,
        unit,
        Some(ImportSiteKey::FileHarvest {
            path: "lib/two".to_string(),
            alias: Some("A".to_string()),
            funcs: Vec::new(),
            types: vec!["WIDGET".to_string()],
        }),
    )
    .expect("scoped harvest records");
    let names = harvest_visible_for_unit(&state, unit);
    assert_eq!(
        names,
        std::collections::HashSet::from(["A::WIDGET".to_string()]),
        "shadowed alias publishes one key",
    );
    let single = state
        .harvest_entry_for_unit(unit, "A::WIDGET")
        .expect("scoped entry serves");
    assert_eq!(single.raw.0, "TWO_RAW", "block-local shadows unit-top");
    assert!(!single.from_host);
    let full = state.visible_harvest_entries_for_unit(unit);
    assert_eq!(full.len(), 1);
    let bound = full.get("A::WIDGET").expect("full map serves");
    assert_eq!(bound.raw.0, "TWO_RAW");
    assert_eq!(bound.from_host, single.from_host);
    assert!(
        single
            .shape
            .as_ref()
            .zip(bound.shape.as_ref())
            .is_some_and(|(a, b)| super::typing::tags_equal(a, b)),
        "single-name and full-map shapes agree",
    );
    assert_eq!(
        full.keys()
            .cloned()
            .collect::<std::collections::HashSet<_>>(),
        names,
        "keys-only and full-map key sets agree",
    );
    state.pop_scope().expect("pop unwinds");
    // Host-fallback aliased harvest projects nothing: absent from
    // the keys set, the single-name read, and the full map alike.
    // The pop restores the unit-top winner.
    record_executed_import_site(
        &mut state,
        unit,
        Some(ImportSiteKey::FileHarvest {
            path: "missing".to_string(),
            alias: Some("H".to_string()),
            funcs: Vec::new(),
            types: vec!["GHOST".to_string()],
        }),
    )
    .expect("host-fallback site records");
    let names = harvest_visible_for_unit(&state, unit);
    assert_eq!(
        names,
        std::collections::HashSet::from(["A::WIDGET".to_string()]),
        "host-fallback harvest stays absent",
    );
    let entry = state
        .harvest_entry_for_unit(unit, "A::WIDGET")
        .expect("entry serves after pop");
    assert_eq!(entry.raw.0, "ONE_RAW");
    assert!(state.harvest_entry_for_unit(unit, "H::GHOST").is_none());
    assert!(state.harvest_entry_for_unit(unit, "A::B::C").is_none());
    let full = state.visible_harvest_entries_for_unit(unit);
    assert!(!full.contains_key("H::GHOST"));
    assert_eq!(
        full.keys()
            .cloned()
            .collect::<std::collections::HashSet<_>>(),
        names,
        "keys-only and full-map key sets agree after pop",
    );
}

#[test]
fn guarded_run_waits_for_env_to_be_set() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let guard = Guard::Attr {
        ns: oxdock_parser::Ns::Env,
        key: Some("READY".into()),
        val: Some("1".into()),
    };
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::InheritEnv {
                keys: vec!["READY".into()],
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: Some(guard.clone().into()),
            kind: StepKind::Run("echo first".into()),
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "READY".into(),
                value: "1".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: Some(guard.into()),
            kind: StepKind::Run("echo second".into()),
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let mock = MockProcessManager::default();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new()).unwrap();
    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].script, "echo second");
}

#[test]
fn guard_groups_allow_any_matching_branch() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let guard_alpha = Guard::Attr {
        ns: oxdock_parser::Ns::Env,
        key: Some("MODE".into()),
        val: Some("alpha".into()),
    };
    let guard_beta = Guard::Attr {
        ns: oxdock_parser::Ns::Env,
        key: Some("MODE".into()),
        val: Some("beta".into()),
    };
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "MODE".into(),
                value: "beta".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: Some(GuardExpr::or(vec![guard_alpha.into(), guard_beta.into()])),
            kind: StepKind::Run("echo guarded".into()),
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let mock = MockProcessManager::default();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new()).unwrap();
    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].script, "echo guarded");
}

#[test]
fn with_io_pipe_routes_stdout_to_run_stdin() {
    let steps = vec![
        step(StepKind::Bind {
            var: "shared".into(),
            decl_type: "PIPE".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Expr(Expr::FreshPipe),
        }),
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdout,
                    pipe: Some(oxdock_parser::PipeTarget::Var {
                        name: "shared".into(),
                    }),
                }],
                cmd: Box::new(StepKind::Echo("hello".into())),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdin,
                    pipe: Some(oxdock_parser::PipeTarget::Var {
                        name: "shared".into(),
                    }),
                }],
                cmd: Box::new(StepKind::Run("cat".into())),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];

    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("pipeline executes");

    let runs = proc.recorded_runs();
    assert_eq!(runs.len(), 1);
    let MockRunCall { stdin, .. } = &runs[0];
    assert_eq!(stdin.as_deref(), Some(b"hello\n".as_slice()));
}

/// Byte-exact regression test for piped ASYNC output.
///
/// Mirrors the `async_run_direct` fixture: a background `ECHO` writes into a
/// script pipe while the foreground `WRITE` drains it to a file. The snapshot
/// holds raw bytes (no trimming), so this asserts the engine preserves the
/// trailing newline end to end : pipe EOF included.
#[test]
fn async_echo_pipe_write_preserves_exact_bytes() {
    let steps = vec![
        step(StepKind::Bind {
            var: "async_out".into(),
            decl_type: "PIPE".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Expr(Expr::FreshPipe),
        }),
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdout,
                    pipe: Some(oxdock_parser::PipeTarget::Var {
                        name: "async_out".into(),
                    }),
                }],
                cmd: Box::new(StepKind::AsyncBlock {
                    body: vec![step(StepKind::Echo("hello".into()))],
                }),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdin,
                    pipe: Some(oxdock_parser::PipeTarget::Var {
                        name: "async_out".into(),
                    }),
                }],
                cmd: Box::new(StepKind::Write {
                    path: "async_out.txt".into(),
                    contents: None,
                }),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let (_cwd, files) = run_with_mock_fs(&steps);
    let raw = files
        .iter()
        .find(|(k, _)| k.ends_with("async_out.txt"))
        .map(|(_, v)| v.clone());
    assert_eq!(raw, Some(b"hello\n".to_vec()));
}

/// Deterministic concurrency proof at the engine layer.
///
/// Mirrors the `async_inline_direct_proof` fixture: the background `WRITE`
/// blocks on pipe stdin until the foreground `ECHO` delivers payload and EOF.
/// A single-threaded executor would deadlock here; `AWAIT` joins the task so
/// the assertion below cannot race the background thread. Raw snapshot bytes
/// prove the payload : newline included : arrives intact.
#[test]
fn async_stdin_pipe_unblocks_background_write() {
    let steps = vec![
        step(StepKind::Bind {
            var: "in_chan".into(),
            decl_type: "PIPE".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Expr(Expr::FreshPipe),
        }),
        Step {
            guard: None,
            kind: StepKind::Bind {
                var: "writer".into(),
                decl_type: "HANDLE<VOID>".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Async(vec![Step {
                    guard: None,
                    kind: StepKind::WithIo {
                        bindings: vec![IoBinding {
                            stream: IoStream::Stdin,
                            pipe: Some(oxdock_parser::PipeTarget::Var {
                                name: "in_chan".into(),
                            }),
                        }],
                        cmd: Box::new(StepKind::Write {
                            path: "inline_direct.txt".into(),
                            contents: None,
                        }),
                    },
                    scope_enter: 0,
                    scope_exit: 0,
                    line: 0,
                    col: 0,
                }]),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdout,
                    pipe: Some(oxdock_parser::PipeTarget::Var {
                        name: "in_chan".into(),
                    }),
                }],
                cmd: Box::new(StepKind::Echo("unblock_inline_payload".into())),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        step(StepKind::Await {
            var: "writer".into(),
        }),
    ];
    let (_cwd, files) = run_with_mock_fs(&steps);
    let raw = files
        .iter()
        .find(|(k, _)| k.ends_with("inline_direct.txt"))
        .map(|(_, v)| v.clone());
    assert_eq!(raw, Some(b"unblock_inline_payload\n".to_vec()));
}

fn success_status() -> ExitStatus {
    exit_status_from_code(0)
}

/// Choke-point boundary (issue #131): AST handler modules must never
/// materialize, select, or fabricate execution roots directly. All snapshot
/// demand flows structurally through `PathResolver::resolve_read` /
/// `resolve_write` / `resolve_workdir` (plus `command_ctx()`, which resolves
/// its workdir through them). Any new handler that needs a concrete path
/// inherits laziness by resolving. There is nothing to register.
///
/// Enforced by scanning the handler sources at compile time via
/// `include_str!` (no filesystem I/O, so no abstraction-lint concerns):
/// - `.ensure()` / `.materialize()`: direct lazy-holder creation. (Unrelated
///   `ensure_parent_dir` / `ensure_pipe_for` do not match `.ensure()`.)
/// - `snapshot_handle` / `LazyGuardedTempDir`: direct handle plumbing.
/// - `GuardedPath::tempdir` / `tempdir_with`: eager tempdir creation.
///   (`capture.rs` is exempt: its >8MiB pipe-spill tempdir is pre-existing
///   capture behavior, not an execution root.)
/// - `set_root(`: removed. Root selection goes through `switch_to_*`;
///   scope save/restore and module-context reset round-trip through
///   `selection` / `restore_selection` instead of re-deriving selection
///   from a saved path.
/// - `anchor_path`: the never-created virtual anchor must never be named
///   outside `workspace_fs`.
#[test]
fn ast_handlers_route_snapshot_demand_through_resolve_choke_points() {
    const HANDLER_SOURCES: &[(&str, &str)] = &[
        ("handlers.rs", include_str!("handlers.rs")),
        ("args.rs", include_str!("args.rs")),
        ("steps.rs", include_str!("steps.rs")),
        ("state.rs", include_str!("state.rs")),
        ("fs_ops.rs", include_str!("fs_ops.rs")),
        ("io.rs", include_str!("io.rs")),
    ];
    const FORBIDDEN: &[&str] = &[
        ".ensure()",
        ".materialize()",
        "snapshot_handle",
        "LazyGuardedTempDir",
        "GuardedPath::tempdir",
        "tempdir_with",
        "anchor_path",
        "set_root(",
    ];
    let mut violations = Vec::new();
    for (file, source) in HANDLER_SOURCES {
        for needle in FORBIDDEN {
            if source.contains(needle) {
                violations.push(format!("{file} contains forbidden {needle}"));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "choke-point boundary violated:\n{}",
        violations.join("\n")
    );
}

fn create_exec_state(fs: MockFs) -> ExecState<MockProcessManager> {
    let mut state = ExecState {
        fs: Box::new(fs.clone()),
        cargo_scratch: oxdock_fs::reserve_cargo_scratch().unwrap(),
        seed: Arc::new(HashMap::new()),
        cwd: fs.root().clone(),
        envs: Arc::new(HashMap::new()),
        bg_children: Vec::new(),
        scope_stack: Vec::new(),
        scope_marks: Vec::new(),
        active_scopes: std::collections::HashMap::new(),
        isolated_stack: Vec::new(),
        io: ExecIo::new(),
        assert_windows: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        assert_windows_stderr: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        exact_stdout: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        var_scopes: Vec::new(),
        const_scopes: Vec::new(),
        cancel_token: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cancel_hub: Arc::new(oxdock_process::CancelHub::new()),
        active_process: Arc::new(std::sync::Mutex::new(None)),
        named_tasks: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        next_task_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
        live_tasks: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        inside_async: false,
        keeper_expiry: None,
        cancellable: false,
        reap_floor: None,
        functions: super::native::FunctionRegistry::with_builtins(),
        entry_file: None,
        import_stack: Vec::new(),
        closure: std::sync::Arc::default(),
        executed_import_sites: std::collections::HashMap::new(),
        call_site_frames: Vec::new(),
        scope_site_frames: Vec::new(),
        init_scope_depths: Vec::new(),
        func_floors: Vec::new(),
        modules: std::collections::HashMap::from([(
            super::import::ENTRY_UNIT.to_string(),
            super::state::ModuleRecord::entry_record(
                std::collections::HashMap::new(),
                fs.root().clone(),
            ),
        )]),
        module_stack: Vec::new(),
        module_table: super::native::std_module_table(),
        type_env: super::state::TypeSnapshot::new(),
        module_states: std::collections::HashMap::new(),
        call_depth: 0,
        init_inherit_stack: Vec::new(),
        task_id: 0,
        push_manifest: Vec::new(),
        _marker: std::marker::PhantomData,
    };
    // Mirror production (`run_steps_with_manager`): push a global variable
    // scope so top-level LET assignments are captured.
    state.push_var_scope();
    state
}

/// Build per-unit type tables for direct-API tests, mirroring the
/// production static build. The frozen resolver reads units only:
/// poking the runtime alias directory never made names resolvable
/// there, so tests go through `build_unit_tables` like every path.
fn try_build_test_tables(
    state: &mut ExecState<MockProcessManager>,
    aliases: HashMap<String, String>,
) -> oxdock_diagnostics::DiagnosticResult<()> {
    let spelled: HashMap<String, super::typing::SpelledTypeAlias> = aliases
        .iter()
        .map(|(name, target)| {
            (
                name.clone(),
                super::typing::SpelledTypeAlias {
                    target: target.clone(),
                    site: super::type_binder::DefSite::unknown(),
                },
            )
        })
        .collect();
    let raw = HashMap::from([(super::import::ENTRY_UNIT.to_string(), spelled)]);
    let _bound = super::typing::build_unit_tables(
        &mut state.type_env,
        &super::typing::BuildUnitTablesInput {
            raw_bare: &raw,
            targets: &HashMap::new(),
            exports: &HashMap::new(),
            harvests: &[],
        },
    )?;
    for (unit, map) in &raw {
        state.set_raw_aliases_for_unit(
            unit,
            map.iter()
                .map(|(name, spelled)| (name.clone(), spelled.target.clone()))
                .collect(),
        );
    }
    Ok(())
}

fn run_with_mock_fs(steps: &[Step]) -> (GuardedPath, HashMap<String, Vec<u8>>) {
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .unwrap();
    (state.cwd, fs.snapshot())
}

#[test]
fn mock_fs_handles_workdir_and_write() {
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Mkdir("app".into()),
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Workdir("app".into()),
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Write {
                path: "out.txt".into(),
                contents: Some("hi".into()),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Read(Some("out.txt".into())),
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let (_cwd, files) = run_with_mock_fs(&steps);
    let written = files
        .iter()
        .find(|(k, _)| k.ends_with("app/out.txt"))
        .map(|(_, v)| String::from_utf8_lossy(v).to_string());
    assert_eq!(written, Some("hi".into()));
}

#[test]
fn write_interpolates_env_values() {
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "FOO".into(),
                value: "bar".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "BAZ".into(),
                value: "{{ env:FOO }}-baz".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Write {
                path: "out.txt".into(),
                contents: Some("val {{ env:BAZ }}".into()),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let (_cwd, files) = run_with_mock_fs(&steps);
    let written = files
        .iter()
        .find(|(k, _)| k.ends_with("out.txt"))
        .map(|(_, v)| String::from_utf8_lossy(v).to_string());
    assert_eq!(written, Some("val bar-baz".into()));
}

#[test]
fn append_adds_no_terminator() {
    let steps = crate::parse_script(indoc! {r#"
        WRITE log.txt "line1"
        APPEND log.txt "line2"
    "#})
    .expect("parse appends");
    let (_cwd, files) = run_with_mock_fs(&steps);
    let written = files
        .iter()
        .find(|(k, _)| k.ends_with("log.txt"))
        .map(|(_, v)| String::from_utf8_lossy(v).to_string());
    assert_eq!(written, Some("line1line2".into()));
}

#[test]
fn append_line_terminates_each_append() {
    let steps = crate::parse_script(indoc! {r#"
        WRITE log.txt "line1"
        APPEND_LINE log.txt "line2"
        APPEND_LINE log.txt "line3"
    "#})
    .expect("parse append lines");
    let (_cwd, files) = run_with_mock_fs(&steps);
    let written = files
        .iter()
        .find(|(k, _)| k.ends_with("log.txt"))
        .map(|(_, v)| String::from_utf8_lossy(v).to_string());
    assert_eq!(written, Some("line1line2\nline3\n".into()));
}

#[test]
fn for_int_key_binds_list_indices() {
    let steps = crate::parse_script(indoc! {r#"
        LET $items: LIST<STRING> = ["a", "b"]
        FOR $i: INT, $v: STRING IN $items {
            WRITE "{{ $v }}.txt" "{{ $i }}"
        }
    "#})
    .expect("parse typed loop");
    let (_cwd, files) = run_with_mock_fs(&steps);
    let content = |name: &str| {
        files
            .iter()
            .find(|(k, _)| k.ends_with(name))
            .map(|(_, v)| String::from_utf8_lossy(v).to_string())
    };
    assert_eq!(content("a.txt"), Some("0".to_string()));
    assert_eq!(content("b.txt"), Some("1".to_string()));

    // Map iteration with an INT key is rejected: map keys are strings.
    let steps = crate::parse_script(indoc! {r#"
        LET $m: MAP<k: STRING> = {"k": "v"}
        FOR $k: INT, $v: STRING IN $m {
            WRITE x.txt "hi"
        }
    "#})
    .expect("parse");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    let mut proc = MockProcessManager::default();
    let err = execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("INT key over MAP must fail");
    assert!(
        format!("{err:#}").contains("requires a STRING key"),
        "unexpected error: {err:#}"
    );
}

#[test]
fn declared_bool_vs_string_treatment_differs() {
    // Same source text `!true` means different things per declared type:
    // BOOL evaluates the expression to false; quoted STRING stays literal.
    let steps = crate::parse_script(indoc! {r#"
        LET $b: BOOL = !true
        LET $s: STRING = "!true"
        WRITE b.txt "{{ $b }}"
        WRITE s.txt "{{ $s }}"
        IF $b {
            WRITE wrong.txt "bool was truthy"
        }
    "#})
    .expect("parse typed declarations");
    let (_cwd, files) = run_with_mock_fs(&steps);
    let content = |name: &str| {
        files
            .iter()
            .find(|(k, _)| k.ends_with(name))
            .map(|(_, v)| String::from_utf8_lossy(v).to_string())
    };
    assert_eq!(content("b.txt"), Some("false".to_string()));
    assert_eq!(content("s.txt"), Some("!true".to_string()));
    assert!(
        content("wrong.txt").is_none(),
        "BOOL false must skip the IF branch"
    );

    // A STRING variable is not a valid condition.
    let steps = crate::parse_script(indoc! {r#"
        LET $s: STRING = "!true"
        IF $s {
            WRITE x.txt "hi"
        }
    "#})
    .expect("parse");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    let mut proc = MockProcessManager::default();
    let err = execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("STRING condition must fail");
    assert!(
        format!("{err:#}").contains("must be a Bool"),
        "unexpected error: {err:#}"
    );
}

#[test]
fn bool_coercion_rejects_empty() {
    // Declared-but-absent env names read empty, and empty is not a
    // boolean: coercion fails instead of silently picking a polarity.
    // Flag sites state their absent default via STD::BOOL_OR.
    let steps = crate::parse_script(indoc! {r#"
        INHERIT_ENV [OXDOCK_TEST_ABSENT_FLAG]
        LET $h: BOOL = "{{ env:OXDOCK_TEST_ABSENT_FLAG }}"
    "#})
    .expect("parses");
    let mut io = ExecIo::new();
    io.remove_inherit_env("OXDOCK_TEST_ABSENT_FLAG");
    let err = run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        io,
    )
    .map(|_| ())
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("BOOL"),
        "unexpected error: {err:#}"
    );
    // Non-empty spellings still coerce (case-insensitive, trimmed).
    let steps = crate::parse_script(indoc! {r#"
        LET $t: BOOL = "  TRUE  "
        LET $f: BOOL = "no"
    "#})
    .expect("parses");
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("spellings coerce");
    assert_eq!(bindings.get("t").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(bindings.get("f").and_then(|v| v.as_bool()), Some(false));
}

#[test]
fn bool_converter_is_strict() {
    // The BOOL converter coerces strict spellings and passes Bool
    // through; empty and garbage fail instead of picking a polarity.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $t: BOOL = BOOL("yes")
        LET $f: BOOL = BOOL("0")
        LET $same: BOOL = BOOL($t)
    "#})
    .expect("parses");
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("spellings convert");
    assert_eq!(bindings.get("t").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(bindings.get("f").and_then(|v| v.as_bool()), Some(false));
    assert_eq!(bindings.get("same").and_then(|v| v.as_bool()), Some(true));
    for raw in [r#"BOOL("")"#, r#"BOOL("maybe")"#] {
        let steps =
            crate::parse_script(&format!("IMPORT [STD]\nLET $b: BOOL = {raw}")).expect("parses");
        let err = run_expect_err(
            Box::new(MockFs::new()),
            &steps,
            MockProcessManager::default(),
        );
        assert!(
            format!("{err:#}").contains("BOOL"),
            "{raw}: unexpected error: {err:#}"
        );
    }
}

#[test]
fn planned_coercions_run_end_to_end() {
    // Production path: scripts through `run_steps_with_manager`
    // coerce by value exactly where the planned table admits, and
    // fail with the same keyed diagnostics where it refuses.
    let steps = crate::parse_script(indoc! {r#"
        LET $s: STRING = 7
        LET $f: FLOAT = 7
        LET $t: BOOL = "yes"
        LET $flag: BOOL = 1
        ASSERT_EQ $s "7"
        ASSERT_EQ $f 7.0
        ASSERT_EQ $t true
        ASSERT_EQ $flag true
    "#})
    .expect("parses");
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("planned coercions run");
    assert_eq!(bindings.get("s").and_then(|v| v.as_str()), Some("7"));
    assert_eq!(bindings.get("f").and_then(|v| v.as_f64()), Some(7.0));
    // Static refusal: strings never parse into int slots, so the
    // binder fails closed before execution with the exact-mismatch
    // key, never the runtime coercion key.
    let steps = crate::parse_script(r#"LET $x: INT = "123""#).expect("parses");
    let err = match run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    ) {
        Ok(_) => panic!("string into int must fail"),
        Err(err) => err,
    };
    assert_eq!(err.key(), diagnostics::KEY_DSL_CHECK_EXACT_MISMATCH);
    // Runtime refusal: the pair plans but the value decides, so a
    // garbage bool spelling fails at execution with the coercion
    // mismatch key.
    let steps = crate::parse_script(r#"LET $b: BOOL = "maybe""#).expect("parses");
    let err = match run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    ) {
        Ok(_) => panic!("garbage bool must fail"),
        Err(err) => err,
    };
    assert_eq!(err.key(), diagnostics::KEY_DSL_COERCE_TYPE_MISMATCH);
}

#[test]
fn script_optional_params_fill_zero_values() {
    // Omitted trailing `?` params fill before the body binds, so
    // plain `IF $flag` works on an omitted BOOL and MAP lookups
    // see an empty map. Every zeroable type fills in one script.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        FUNC PICK($flag?: BOOL, $s?: STRING, $n?: INT, $f?: FLOAT, $l?: LIST<ANY>, $m?: MAP<ANY>): STRING {
            IF $flag {
                RETURN "flag"
            }
            IF $s != "" {
                RETURN "s"
            }
            IF $n != 0 {
                RETURN "n"
            }
            IF $f != 0.0 {
                RETURN "f"
            }
            IF LEN($l) != 0 {
                RETURN "l"
            }
            IF HAS_KEY($m, "k") {
                RETURN "key"
            }
            RETURN "plain"
        }
        LET $parsed: MAP<ANY> = PARSE_JSON("{\"k\": 1}")
        LET $a: STRING = PICK()
        LET $b: STRING = PICK(true)
        LET $c: STRING = PICK(false, "", 0, 0.0, [], $parsed)
        FUNC PICK_N($n?: INT): INT {
            RETURN $n
        }
        LET $n: INT = PICK_N()
    "#})
    .expect("parses");
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("optionals evaluate");
    assert_eq!(
        bindings.get("a").and_then(|v| v.as_str()),
        Some("plain"),
        "all omitted fill zeros: {bindings:?}"
    );
    assert_eq!(
        bindings.get("b").and_then(|v| v.as_str()),
        Some("flag"),
        "passed BOOL: {bindings:?}"
    );
    assert_eq!(
        bindings.get("c").and_then(|v| v.as_str()),
        Some("key"),
        "zero scalars plus passed map: {bindings:?}"
    );
    assert_eq!(
        bindings.get("n").and_then(|v| v.as_i64()),
        Some(0),
        "omitted INT fills zero: {bindings:?}"
    );
}

#[test]
fn script_optional_params_check_arity_as_range() {
    // Static and runtime gates agree: below the required count and
    // above the total both fail naming the range.
    for script in [
        "FUNC F($a: INT, $b?: STRING): STRING {\n  RETURN \"x\"\n}\nF()\n",
        "FUNC F($a: INT, $b?: STRING): STRING {\n  RETURN \"x\"\n}\nF(1, \"a\", \"extra\")\n",
    ] {
        let steps = crate::parse_script(script).expect("parses");
        let err = run_expect_err(
            Box::new(MockFs::new()),
            &steps,
            MockProcessManager::default(),
        );
        assert!(
            format!("{err:#}").contains("expects 1 to 2 argument(s)"),
            "{script}: unexpected error: {err:#}"
        );
    }
}

#[test]
fn script_optional_param_without_zero_value_fails_at_definition() {
    // Records with required fields have no zero: the definition
    // fails naming the fix instead of failing at first omission.
    let steps = crate::parse_script(indoc! {r#"
        FUNC F($r?: MAP<name: STRING>): STRING {
            RETURN "x"
        }
    "#})
    .expect("parses");
    let err = run_expect_err(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
    );
    assert!(
        format!("{err:#}").contains("no zero value"),
        "unexpected error: {err:#}"
    );
    assert!(
        format!("{err:#}").contains("$r"),
        "names the param: {err:#}"
    );
}

#[test]
fn inline_call_comparison_checks_args_in_order() {
    // Static RPN checking passes call arguments left-to-right, exactly
    // like runtime evaluation: reversing them made `HAS_KEY($map, $key)`
    // check the key against the map parameter, failing valid scripts
    // that compare a call result inline. Same-type multi-arg calls
    // passed by luck; only mixed member types caught the swap.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $m: MAP<ANY> = PARSE_JSON("{\"a\": 1}")
        LET $hit: BOOL = HAS_KEY($m, "a") == true
        LET $miss: BOOL = HAS_KEY($m, "b") == false
        LET $neq: BOOL = HAS_KEY($m, "a") != false
        LET $words: BOOL = STD::TEXT_STARTS_WITH("hello", "he") == true
    "#})
    .expect("parses");
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("inline comparisons evaluate");
    for name in ["hit", "miss", "neq", "words"] {
        assert_eq!(
            bindings.get(name).and_then(|v| v.as_bool()),
            Some(true),
            "{name} binds true: {bindings:?}"
        );
    }
}

#[test]
fn bool_or_substitutes_default_for_blank() {
    // Blank input resolves to the stated default; present values
    // coerce strictly and garbage fails.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        INHERIT_ENV [OXDOCK_TEST_ABSENT_FLAG]
        LET $dry: BOOL = BOOL_OR("{{ env:OXDOCK_TEST_ABSENT_FLAG }}", true)
        LET $off: BOOL = BOOL_OR("false", true)
        LET $on: BOOL = BOOL_OR("yes", false)
    "#})
    .expect("parses");
    let mut io = ExecIo::new();
    io.remove_inherit_env("OXDOCK_TEST_ABSENT_FLAG");
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        io,
    )
    .expect("defaults substitute");
    assert_eq!(bindings.get("dry").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(bindings.get("off").and_then(|v| v.as_bool()), Some(false));
    assert_eq!(bindings.get("on").and_then(|v| v.as_bool()), Some(true));
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $bad: BOOL = BOOL_OR("maybe", true)
    "#})
    .expect("parses");
    let err = run_expect_err(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
    );
    assert!(
        format!("{err:#}").contains("BOOL_OR"),
        "unexpected error: {err:#}"
    );
}

#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
#[test]
fn cat_and_capture_expand_env_paths() {
    let temp = GuardedPath::tempdir().expect("tempdir");
    let root = temp.as_guarded_path().clone();
    let steps = vec![
        step(StepKind::Bind {
            var: "cap_cat".into(),
            decl_type: "PIPE".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Expr(Expr::FreshPipe),
        }),
        Step {
            guard: None,
            kind: StepKind::Write {
                path: "snippet.txt".into(),
                contents: Some("payload".into()),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "SNIPPET".into(),
                value: "snippet.txt".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "OUT_FILE".into(),
                value: "cat-{{ env:SNIPPET }}".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdout,
                    pipe: Some(oxdock_parser::PipeTarget::Var {
                        name: "cap_cat".to_string(),
                    }),
                }],
                cmd: Box::new(StepKind::Read(Some("{{ env:SNIPPET }}".into()))),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdin,
                    pipe: Some(oxdock_parser::PipeTarget::Var {
                        name: "cap_cat".to_string(),
                    }),
                }],
                cmd: Box::new(StepKind::Write {
                    path: "{{ env:OUT_FILE }}".into(),
                    contents: None,
                }),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    run_steps_without_snapshot(&root, &steps).expect("capture with env paths succeeds");
    let resolver = PathResolver::new(root.as_path(), root.as_path()).expect("resolver");
    let captured_path = root.join("cat-snippet.txt").expect("capture path");
    let contents = resolver
        .read_to_string(&captured_path)
        .expect("read captured output");
    assert_eq!(contents, "payload");
}

#[test]
fn final_cwd_tracks_last_workdir() {
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Write {
                path: "temp.txt".into(),
                contents: Some("123".into()),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Workdir("sub".into()),
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let (cwd, snapshot) = run_with_mock_fs(&steps);
    assert!(
        cwd.as_path().ends_with("sub"),
        "expected final cwd to match last WORKDIR, got {}",
        cwd.display()
    );
    let keys: Vec<_> = snapshot.keys().cloned().collect();
    assert!(
        keys.iter().any(|path| path.ends_with("temp.txt")),
        "WRITE should produce temp file, snapshot: {:?}",
        keys
    );
}

#[test]
fn mock_fs_normalizes_backslash_workdir() {
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Mkdir("win_nest".into()),
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Workdir("win_nest".into()),
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Write {
                path: "inner.txt".into(),
                contents: Some("ok".into()),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let (cwd, snapshot) = run_with_mock_fs(&steps);
    let cwd_display = cwd.display().to_string();
    assert!(
        cwd_display.ends_with("win_nest"),
        "expected cwd to end with win_nest, got {cwd_display}"
    );
    assert!(
        snapshot
            .keys()
            .any(|path| path.ends_with("win_nest/inner.txt")),
        "expected file under normalized path, snapshot: {:?}",
        snapshot.keys()
    );
}

#[cfg(windows)]
#[test]
fn mock_fs_rejects_absolute_windows_paths() {
    let steps = vec![Step {
        guard: None,
        kind: StepKind::Workdir("C:\\outside".into()),
        scope_enter: 0,
        scope_exit: 0,
        line: 0,
        col: 0,
    }];
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut proc = MockProcessManager::default();
    let sink = Arc::new(Mutex::new(Vec::new()));
    let err = execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink.clone())),
        err: Some(StreamHandle::Stream(sink)),
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: false,
    })
    .unwrap_err();
    let msg = oxdock_diagnostics::flatten_chain(&err);
    assert!(
        msg.contains("escapes allowed root"),
        "unexpected error for absolute Windows path: {msg}"
    );
}

#[test]
fn mock_fs_workspace_cache_and_system_round_trip() {
    // CACHE behaves like the other roots for relative paths; SYSTEM
    // additionally resolves absolute paths without confinement while
    // CACHE keeps rejecting escapes (issue #163).
    let steps = crate::parse_script(indoc! {r#"
        WORKSPACE CACHE
        WRITE cached.txt cached
        LET $v: STRING = READ cached.txt
        ASSERT_EQ $v cached
        WORKSPACE SYSTEM
        WRITE sys.txt sys
        LET $w: STRING = READ sys.txt
        ASSERT_EQ $w sys
    "#})
    .expect("parse");
    let (_cwd, files) = run_with_mock_fs(&steps);
    let content = |name: &str| {
        files
            .iter()
            .find(|(k, _)| k.ends_with(name))
            .map(|(_, v)| String::from_utf8_lossy(v).to_string())
    };
    assert_eq!(content("cached.txt"), Some("cached".to_string()));
    assert_eq!(content("sys.txt"), Some("sys".to_string()));
}

#[test]
fn mock_fs_workspace_scope_restores_cache_and_system() {
    // Guard-block scoping reverts WORKSPACE selection for all four roots:
    // after the block the previous root is back in force.
    let steps = crate::parse_script(indoc! {r#"
        WORKSPACE CACHE
        [bool:true] {
            WORKSPACE LOCAL
            WRITE inner.txt inner
        }
        WRITE outer.txt outer
        WORKSPACE SYSTEM
        [bool:true] {
            WORKSPACE SNAPSHOT
            WRITE snap.txt snap
        }
        WRITE after.txt after
    "#})
    .expect("parse");
    let (_cwd, files) = run_with_mock_fs(&steps);
    for name in ["inner.txt", "outer.txt", "snap.txt", "after.txt"] {
        assert!(
            files.keys().any(|k| k.ends_with(name)),
            "expected {name} in mock state: {:?}",
            files.keys()
        );
    }
}

#[test]
fn mock_fs_workspace_cache_local_round_trip() {
    // `WORKSPACE CACHE --local` dispatches through the same selection
    // machinery; the mock shares one namespace, so this pins the
    // parse-to-write flow rather than the on-disk layout.
    let steps = crate::parse_script(indoc! {r#"
        WORKSPACE CACHE --local
        WRITE local-cached.txt persistent
        LET $v: STRING = READ local-cached.txt
        ASSERT_EQ $v persistent
        WORKSPACE CACHE
        WRITE os-cached.txt os
        LET $w: STRING = READ os-cached.txt
        ASSERT_EQ $w os
    "#})
    .expect("parse");
    let (_cwd, files) = run_with_mock_fs(&steps);
    let content = |name: &str| {
        files
            .iter()
            .find(|(k, _)| k.ends_with(name))
            .map(|(_, v)| String::from_utf8_lossy(v).to_string())
    };
    assert_eq!(content("local-cached.txt"), Some("persistent".to_string()));
    assert_eq!(content("os-cached.txt"), Some("os".to_string()));
}

#[test]
fn with_stdin_passes_content_to_run() {
    let steps = vec![Step {
        guard: None,
        kind: StepKind::WithIo {
            bindings: vec![IoBinding {
                stream: IoStream::Stdin,
                pipe: None,
            }],
            cmd: Box::new(StepKind::Run("cat".into())),
        },
        scope_enter: 0,
        scope_exit: 0,
        line: 0,
        col: 0,
    }];

    let mock = MockProcessManager::default();
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());

    let input = Arc::new(Mutex::new(std::io::Cursor::new(b"hello world".to_vec())));

    let mut io_cfg = ExecIo::new();
    io_cfg.set_stdin(Some(input));

    run_steps_with_manager(fs, &steps, mock.clone(), io_cfg).unwrap();

    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].script, "cat");
    assert_eq!(runs[0].stdin, Some(b"hello world".to_vec()));
}

#[allow(dead_code)]
fn failing_status() -> ExitStatus {
    exit_status_from_code(9)
}

fn step<T>(kind: T) -> Step
where
    T: Into<StepKind>,
{
    Step {
        guard: None,
        kind: kind.into(),
        scope_enter: 0,
        scope_exit: 0,
        line: 0,
        col: 0,
    }
}

fn async_step(cmd: &str) -> Step {
    Step {
        guard: None,
        kind: StepKind::AsyncBlock {
            body: vec![Step {
                guard: None,
                kind: StepKind::Run(cmd.into()),
                scope_enter: 0,
                scope_exit: 0,
                line: 0,
                col: 0,
            }],
        },
        scope_enter: 0,
        scope_exit: 0,
        line: 0,
        col: 0,
    }
}

#[test]
fn bg_failure_mid_pipeline_short_circuits_and_bails() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![
        async_step("flaky-bg"),
        step(StepKind::Run("echo never".into())),
    ];
    let runner = FailingRunner {
        fail_script: "flaky-bg".into(),
        ..Default::default()
    };
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap())
        as Box<dyn WorkspaceFs>;
    let err = run_expect_err(fs, &steps, runner.clone());

    assert!(
        err.chain()
            .any(|c| c.to_string().contains("simulated failure"))
            || err.to_string().contains("exited with status")
            || err.to_string().contains("step"),
        "unexpected error: {err}"
    );
}

#[test]
fn bg_failure_after_pipeline_end_reports_status() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![async_step("late-failure")];
    let runner = FailingRunner {
        fail_script: "late-failure".into(),
        ..Default::default()
    };
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap())
        as Box<dyn WorkspaceFs>;
    let err = run_expect_err(fs, &steps, runner);
    assert!(
        err.chain()
            .any(|c| c.to_string().contains("simulated failure"))
            || err.to_string().contains("exited with status")
            || err.to_string().contains("step"),
        "unexpected error: {err}"
    );
}

#[test]
fn bg_success_after_pipeline_end_waits_cleanly() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![async_step("late-success")];
    let mock = MockProcessManager::default();
    mock.push_bg_plan(5, success_status());
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new())
        .expect("successful late child must not fail the pipeline");
}

#[test]
fn multi_child_teardown_kills_survivor_when_first_exits() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![async_step("first-finisher"), async_step("survivor")];
    let runner = FailingRunner {
        fail_script: "first-finisher".into(),
        ..Default::default()
    };
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap())
        as Box<dyn WorkspaceFs>;
    let err = run_expect_err(fs, &steps, runner);
    assert!(
        err.chain()
            .any(|c| c.to_string().contains("simulated failure"))
            || err.to_string().contains("exited with status")
            || err.to_string().contains("step"),
        "unexpected error: {err}"
    );
}

#[test]
fn exit_kills_all_background_children() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![
        async_step("bg-a"),
        async_step("bg-b"),
        step(StepKind::Exit(oxdock_parser::Arg::String(
            "3".to_string(),
            false,
        ))),
    ];
    let mock = MockProcessManager::default();
    mock.push_bg_plan(100, success_status());
    mock.push_bg_plan(100, success_status());
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, mock.clone());
    assert!(format!("{err:#}").contains("EXIT requested with code 3"));
}

/// Minimal stub whose foreground commands fail by script name, letting us
/// drive failure paths the stock mock cannot express.
#[derive(Clone, Default)]
struct FailingRunner {
    calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    fail_script: String,
    bg: MockProcessManager,
}

impl ProcessManager for FailingRunner {
    type Handle = oxdock_process::MockHandle;

    fn run_command(
        &mut self,
        ctx: &CommandContext,
        script: &str,
        options: CommandOptions,
    ) -> DiagnosticResult<CommandResult<Self::Handle>> {
        self.calls
            .lock()
            .expect("poisoned")
            .push(script.to_string());
        if script == self.fail_script {
            return Err(diagnostics::eval_dispatch_failed(
                &diagnostics::reason_sample("simulated failure"),
            ));
        }
        if options.mode == CommandMode::Background {
            // Delegate spawns so we get kill-logging mock handles.
            return self.bg.run_command(ctx, script, options);
        }
        Ok(CommandResult::Completed)
    }
}

#[test]
fn failing_foreground_run_aborts_with_step_context() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let runner = FailingRunner {
        calls: Default::default(),
        fail_script: "boom".into(),
        bg: MockProcessManager::default(),
    };
    let calls = runner.calls.clone();
    let steps = vec![
        step(StepKind::Run("ok-first".into())),
        step(StepKind::Run("boom".into())),
        step(StepKind::Run("never-reached".into())),
    ];
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, runner);

    let msg = format!("{err:#}");
    assert!(
        msg.contains("step 2: RUN boom") && msg.contains("simulated failure"),
        "error must carry step index and cause, got: {msg}"
    );
    assert_eq!(
        *calls.lock().expect("poisoned"),
        vec!["ok-first".to_string(), "boom".to_string()]
    );
}

#[test]
fn with_io_rejects_duplicate_stdout_binding() {
    let steps = vec![
        step(StepKind::Bind {
            var: "p".into(),
            decl_type: "PIPE".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Expr(Expr::FreshPipe),
        }),
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![
                    IoBinding {
                        stream: IoStream::Stdout,
                        pipe: Some(oxdock_parser::PipeTarget::Var { name: "p".into() }),
                    },
                    IoBinding {
                        stream: IoStream::Stdout,
                        pipe: Some(oxdock_parser::PipeTarget::Var { name: "p".into() }),
                    },
                ],
                cmd: Box::new(StepKind::Echo("x".into())),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut proc = MockProcessManager::default();
    let err = execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("duplicate stdout binding");
    assert!(
        format!("{err:#}").contains("declared stdout more than once"),
        "unexpected: {err}"
    );
}

#[test]
fn with_io_rejects_duplicate_stdin_and_stderr_bindings() {
    for (variant, fragment) in [
        ("stdin", "stdin more than once"),
        ("stderr", "stderr more than once"),
    ] {
        let (stream_a, stream_b) = if variant == "stdin" {
            (IoStream::Stdin, IoStream::Stdin)
        } else {
            (IoStream::Stderr, IoStream::Stderr)
        };
        let steps = vec![
            step(StepKind::Bind {
                var: "p".into(),
                decl_type: "PIPE".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(Expr::FreshPipe),
            }),
            Step {
                guard: None,
                kind: StepKind::WithIo {
                    bindings: vec![
                        IoBinding {
                            stream: stream_a,
                            pipe: Some(oxdock_parser::PipeTarget::Var { name: "p".into() }),
                        },
                        IoBinding {
                            stream: stream_b,
                            pipe: Some(oxdock_parser::PipeTarget::Var { name: "p".into() }),
                        },
                    ],
                    cmd: Box::new(StepKind::Echo("x".into())),
                },
                scope_enter: 0,
                scope_exit: 0,
                line: 0,
                col: 0,
            },
        ];
        let fs = MockFs::new();
        let mut state = create_exec_state(fs);
        let mut proc = MockProcessManager::default();
        let err = execute_steps(ExecuteSteps {
            state: &mut state,
            process: &mut proc,
            steps: &steps,
            stdin: CommandStdin::Null,
            expose_stdin: false,
            out: None,
            err: None,
            out_pipe: None,
            stdin_pipe: None,
            wait_at_end: true,
        })
        .expect_err("duplicate binding");
        assert!(
            format!("{err:#}").contains(fragment),
            "expected '{fragment}', got: {err}"
        );
    }
}

#[cfg(not(miri))]
#[test]
fn with_io_async_outer_pipe_stays_script() {
    // Scope-tracked promotion: the main thread never promotes (it is the
    // universal sharer), and the worker only promotes pipes it declared
    // itself. `$live` is main-declared and shared into the task, so it
    // stays a script pipe even though the task body is a single RUN.
    let steps = vec![
        step(StepKind::Bind {
            var: "live".into(),
            decl_type: "PIPE".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Expr(Expr::FreshPipe),
        }),
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdout,
                    pipe: Some(oxdock_parser::PipeTarget::Var {
                        name: "live".into(),
                    }),
                }],
                cmd: Box::new(StepKind::AsyncBlock {
                    body: vec![Step {
                        guard: None,
                        kind: StepKind::Run("echo hi".into()),
                        scope_enter: 0,
                        scope_exit: 0,
                        line: 0,
                        col: 0,
                    }],
                }),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("run");
    let handle = state
        .get_var("live")
        .expect("var live")
        .as_pipe_handle()
        .expect("pipe live");
    // No rebind rule: a direct promote ask after the run cannot flip a
    // decided script backend into an OS pair.
    assert!(
        matches!(
            state.io.resolve_stdout(&handle, true, true),
            Ok((StreamHandle::Stream(_), _))
        ),
        "outer pipe shared into an async RUN task must stay script"
    );
    assert!(
        !state.io.inspect_pipe(&handle).kind.is_os(),
        "shared handle must inspect as a script pipe"
    );
}

#[cfg(not(miri))]
#[test]
fn with_io_async_guarded_and_exec_form_outer_pipe_stays_script() {
    // Same scope rule as above through guard and exec-form wrappers: the
    // pipe is main-declared and shared, so no producer shape promotes it.
    for (script, var) in [
        (
            indoc! {r#"
                LET $g: PIPE
                WITH_IO [stdout=$g] ASYNC { [bool:true] RUN "echo hi" }"#},
            "g",
        ),
        (
            indoc! {r#"
                LET $e: PIPE
                WITH_IO [stdout=$e] ASYNC RUN ["echo", "hi"]"#},
            "e",
        ),
    ] {
        let steps = crate::parse_script(script).expect("parse fixture script");
        let fs = MockFs::new();
        let mut state = create_exec_state(fs);
        let mut proc = MockProcessManager::default();
        execute_steps(ExecuteSteps {
            state: &mut state,
            process: &mut proc,
            steps: &steps,
            stdin: CommandStdin::Null,
            expose_stdin: false,
            out: None,
            err: None,
            out_pipe: None,
            stdin_pipe: None,
            wait_at_end: true,
        })
        .expect("run");
        let handle = state
            .get_var(var)
            .unwrap_or_else(|| panic!("var {var}"))
            .as_pipe_handle()
            .unwrap_or_else(|| panic!("pipe {var}"));
        assert!(
            matches!(
                state.io.resolve_stdout(&handle, true, true),
                Ok((StreamHandle::Stream(_), _))
            ),
            "guarded and exec form outer pipes must stay script: {script}"
        );
    }
}

#[test]
fn with_io_async_dsl_body_stays_script_pipe() {
    let steps = vec![
        step(StepKind::Bind {
            var: "plain".into(),
            decl_type: "PIPE".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Expr(Expr::FreshPipe),
        }),
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdout,
                    pipe: Some(oxdock_parser::PipeTarget::Var {
                        name: "plain".into(),
                    }),
                }],
                cmd: Box::new(StepKind::AsyncBlock {
                    body: vec![Step {
                        guard: None,
                        kind: StepKind::Echo("hi".into()),
                        scope_enter: 0,
                        scope_exit: 0,
                        line: 0,
                        col: 0,
                    }],
                }),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("run");
    let handle = state
        .get_var("plain")
        .expect("var plain")
        .as_pipe_handle()
        .expect("pipe plain");
    assert!(
        !state.io.inspect_pipe(&handle).kind.is_os(),
        "DSL producers must keep store and forward script pipes"
    );
}

#[test]
fn with_io_block_form_bails_unexpanded() {
    let steps = vec![Step {
        guard: None,
        kind: StepKind::WithIoBlock {
            bindings: Vec::new(),
        },
        scope_enter: 0,
        scope_exit: 0,
        line: 0,
        col: 0,
    }];
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut proc = MockProcessManager::default();
    let err = execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("unexpanded WITH_IO block");
    assert!(format!("{err:#}").contains("expanded during parsing"));
}

#[test]
fn write_without_contents_or_stdin_bails() {
    let steps = vec![step(StepKind::Write {
        path: "out.txt".into(),
        contents: None,
    })];
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut proc = MockProcessManager::default();
    let err = execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("write without source");
    assert!(
        format!("{err:#}").contains("requires stdin"),
        "unexpected: {err}"
    );
}

#[test]
fn stderr_stream_handle_reaches_manager() {
    let sink: SharedOutput = Arc::new(Mutex::new(Vec::<u8>::new()));
    let steps = vec![step(StepKind::Run("emits-stderr".into()))];
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: Some(StreamHandle::Stream(sink)),
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("run");

    let runs = proc.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].stderr_mode,
        oxdock_process::MockStreamMode::Stream,
        "stderr handle must be forwarded as CommandStderr::Stream"
    );
}

#[test]
fn inherit_stdout_override_forces_inherit_modes() {
    let out_sink: SharedOutput = Arc::new(Mutex::new(Vec::<u8>::new()));
    let err_sink: SharedOutput = Arc::new(Mutex::new(Vec::<u8>::new()));
    let steps = vec![
        step(StepKind::Env {
            key: oxdock_process::INHERIT_STDOUT_ENV_VAR.into(),
            value: "1".into(),
        }),
        step(StepKind::Run("captured-normally".into())),
    ];
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(out_sink)),
        err: Some(StreamHandle::Stream(err_sink)),
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("run");

    let runs = proc.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].stderr_mode,
        oxdock_process::MockStreamMode::Inherit,
        "OXDOCK_INHERIT_STDOUT must force stderr inheritance too"
    );
}

#[test]
fn exec_io_stderr_precedence_and_stdout_fallback() {
    let out_sink: SharedOutput = Arc::new(Mutex::new(Vec::<u8>::new()));
    let err_sink: SharedOutput = Arc::new(Mutex::new(Vec::<u8>::new()));

    // set_stdout seeds stderr only while stderr is unset.
    let mut io = ExecIo::new();
    io.set_stdout(Some(out_sink.clone()));
    assert!(Arc::ptr_eq(&io.stderr().unwrap(), &out_sink));

    // An explicit stderr wins over the stdout fallback...
    io.set_stderr(Some(err_sink.clone()));
    assert!(Arc::ptr_eq(&io.stderr().unwrap(), &err_sink));
    // ...and survives later stdout changes.
    let replacement: SharedOutput = Arc::new(Mutex::new(Vec::<u8>::new()));
    io.set_stdout(Some(replacement));
    assert!(Arc::ptr_eq(&io.stderr().unwrap(), &err_sink));

    // With no streams at all, stderr falls back to nothing.
    let bare = ExecIo::new();
    assert!(bare.stderr().is_none());
}

#[test]
fn exec_io_inherit_env_state_machine_round_trips() {
    let mut io = ExecIo::new();
    io.insert_inherit_env("K", "v1");
    assert_eq!(io.inherit_env_value("K"), Some(&"v1".to_string()));
    assert!(!io.inherit_env_is_removed("K"));

    io.remove_inherit_env("K");
    assert!(io.inherit_env_is_removed("K"));
    assert_eq!(io.inherit_env_value("K"), None);

    // Re-inserting after removal must clear the removed marker.
    io.insert_inherit_env("K", "v2");
    assert!(!io.inherit_env_is_removed("K"));
    assert_eq!(io.inherit_env_value("K"), Some(&"v2".to_string()));
}

#[test]
fn exec_io_pipe_endpoints_resolve_through_handles() {
    use oxdock_parser::Value;
    let io = ExecIo::new();
    let handle = Value::pipe_fresh().as_pipe_handle().expect("fresh handle");

    // Script resolution hands out live stream halves plus the backend.
    let (stdin, stdin_backend) = io
        .resolve_stdin(&handle, false, false)
        .expect("resolve stdin");
    assert!(matches!(stdin, CommandStdin::Stream(_)));
    assert!(stdin_backend.is_some());
    let (stdout, stdout_backend) = io
        .resolve_stdout(&handle, false, false)
        .expect("resolve stdout");
    assert!(matches!(stdout, StreamHandle::Stream(_)));
    assert!(stdout_backend.is_some());
    assert!(matches!(
        io.resolve_stderr(&handle, false, false),
        Ok(StreamHandle::Stream(_))
    ));
    // Repeat reads share the backend: same channel, first-binding-wins.
    let info = io.inspect_pipe(&handle);
    assert!(!info.kind.is_os());
}

#[test]
fn hash_sha256_matches_known_digest_for_file() {
    // sha256("hello")
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        WRITE hello.txt hello
        LET $digest: STRING = HASH_SHA256("hello.txt")
        ASSERT_EQ $digest "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    "#})
    .expect("parse ok");
    // Exact in-script equality: the builtin returns the bare 64 hex
    // chars with no trailing newline to trim.
    run_with_mock_fs(&steps);
}

#[test]
fn hash_sha256_directory_digest_is_deterministic() {
    let digests: Vec<String> = (0..2)
        .map(|_| {
            let steps = crate::parse_script(indoc! {r#"
                IMPORT [STD]
                MKDIR pkg
                WRITE pkg/b.txt 22
                WRITE pkg/a.txt 1
                LET $d: STRING = HASH_SHA256("pkg")
                LET $n: INT = LEN($d)
                ASSERT_EQ $n 64
                WRITE hex.txt $d
            "#})
            .expect("parse ok");
            let temp = GuardedPath::tempdir().unwrap();
            let root = temp.as_guarded_path().clone();
            let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
            run_steps_with_manager(
                fs,
                &steps,
                MockProcessManager::default(),
                assemble_default_io(None, None),
            )
            .expect("hash dir pipeline");
            PathResolver::new(root.as_path(), root.as_path())
                .expect("resolver")
                .read_to_string(&root.join("hex.txt").expect("join"))
                .expect("read digest")
        })
        .collect();

    assert_eq!(digests[0], digests[1], "directory hashing must be stable");
    let hex = &digests[0];
    assert_eq!(hex.len(), 64, "full sha256 hex expected: {hex}");
    assert!(
        hex.chars().all(|c| c.is_ascii_hexdigit()),
        "hex digest expected: {hex}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "asserts real Unix mode bits via host stat; the synthetic Miri filesystem has no modes"
)]
fn set_executable_marks_file() {
    // In-place bit flip: no staging, no rename. The file keeps its
    // bytes; only the mode changes.
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let tool = root.join("tool.sh").unwrap();
    resolver.write_file(&tool, b"echo hi").unwrap();
    let steps = vec![step(StepKind::SetExecutable {
        path: "tool.sh".into(),
    })];
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
        .expect("set executable");
    assert_eq!(
        resolver.read_file(&tool).unwrap(),
        b"echo hi",
        "payload untouched"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = resolver.metadata(&tool).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "executable bit must be set, got {mode:o}");
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "asserts real host stat failure; the synthetic Miri filesystem has no modes"
)]
fn set_executable_rejects_missing_file() {
    // Parity: Unix fails through set_permissions, other platforms
    // through the no-op's stat probe, with the same context.
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let steps = vec![step(StepKind::SetExecutable {
        path: "ghost.sh".into(),
    })];
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        err.chain()
            .any(|c| c.to_string().contains("failed to set permissions")),
        "missing file fails naming the op: {err:#}"
    );
}

#[test]
fn copy_directory_branch_recurses_into_nested_target() {
    let steps = vec![
        step(StepKind::Mkdir("app".into())),
        step(StepKind::Write {
            path: "app/inner.txt".into(),
            contents: Some("nested".into()),
        }),
        Step {
            guard: None,
            kind: StepKind::Copy {
                from_workspace: None,
                from_host: false,
                to_host: false,
                from: "app".into(),
                to: "copy-of-app".into(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
    ];

    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
        .expect("copy pipeline");

    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let copied = root.join("copy-of-app/inner.txt").unwrap();
    assert_eq!(
        resolver.read_file(&copied).unwrap(),
        b"nested",
        "COPY must recurse into directories"
    );
}

#[test]
fn archive_unarchive_round_trips_tree_gzip_and_raw() {
    for raw in [false, true] {
        let (archive, dst) = if raw {
            ("bundle.tar", "restored-raw")
        } else {
            ("bundle.tar.gz", "restored")
        };
        let steps = vec![
            step(StepKind::Write {
                path: "bundle/app.txt".into(),
                contents: Some("payload".into()),
            }),
            step(StepKind::Write {
                path: "bundle/nested/deep.txt".into(),
                contents: Some("deep".into()),
            }),
            step(StepKind::Mkdir("bundle/empty".into())),
            step(StepKind::Archive {
                src: "bundle".into(),
                dst: archive.into(),
                raw,
            }),
            step(StepKind::Unarchive {
                src: archive.into(),
                dst: dst.into(),
                max_bytes: None,
            }),
        ];
        let temp = GuardedPath::tempdir().unwrap();
        let root = temp.as_guarded_path().clone();
        let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
        run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
            .expect("archive pipeline");
        let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
        let app = root.join(&format!("{dst}/app.txt")).unwrap();
        let deep = root.join(&format!("{dst}/nested/deep.txt")).unwrap();
        let empty = root.join(&format!("{dst}/empty")).unwrap();
        assert_eq!(
            resolver.read_file(&app).unwrap(),
            b"payload",
            "raw={raw}: top-level file must survive"
        );
        assert_eq!(
            resolver.read_file(&deep).unwrap(),
            b"deep",
            "raw={raw}: nested file must survive"
        );
        assert!(
            matches!(resolver.entry_kind(&empty), Ok(EntryKind::Dir)),
            "raw={raw}: empty dirs must survive"
        );
    }
}

#[test]
fn archive_single_file_packs_under_basename() {
    let steps = vec![
        step(StepKind::Write {
            path: "note.txt".into(),
            contents: Some("lone".into()),
        }),
        step(StepKind::Archive {
            src: "note.txt".into(),
            dst: "note.tar.gz".into(),
            raw: false,
        }),
        step(StepKind::Unarchive {
            src: "note.tar.gz".into(),
            dst: "out".into(),
            max_bytes: None,
        }),
    ];
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
        .expect("single-file pipeline");
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let restored = root.join("out/note.txt").unwrap();
    assert_eq!(
        resolver.read_file(&restored).unwrap(),
        b"lone",
        "single files land under their basename"
    );
}

#[test]
fn archive_root_absolute_src_ignores_cwd_shadow() {
    // `/f` must resolve against the workspace root even when the
    // working directory holds its own `f`: splitting on the leading
    // slash used to yield an empty parent and probe the cwd instead.
    let steps = vec![
        step(StepKind::Mkdir("sub".into())),
        step(StepKind::Write {
            path: "sub/f".into(),
            contents: Some("wrong".into()),
        }),
        step(StepKind::Write {
            path: "f".into(),
            contents: Some("right".into()),
        }),
        step(StepKind::Workdir("sub".into())),
        step(StepKind::Archive {
            src: "/f".into(),
            dst: "packed.tar.gz".into(),
            raw: false,
        }),
        step(StepKind::Unarchive {
            src: "packed.tar.gz".into(),
            dst: "out".into(),
            max_bytes: None,
        }),
    ];
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
        .expect("absolute archive pipeline");
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let restored = root.join("sub/out/f").unwrap();
    assert_eq!(
        resolver.read_file(&restored).unwrap(),
        b"right",
        "root-absolute sources must not resolve through the cwd shadow"
    );
}

#[test]
fn archive_destination_cannot_be_source_or_inside_packed_tree() {
    // Destination equal to the source would truncate it before reading.
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let steps = vec![
        step(StepKind::Write {
            path: "note.txt".into(),
            contents: Some("do not eat me".into()),
        }),
        step(StepKind::Archive {
            src: "note.txt".into(),
            dst: "note.txt".into(),
            raw: false,
        }),
    ];
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        err.chain()
            .any(|c| c.to_string().contains("cannot be the source itself")),
        "unexpected chain: {err:#}"
    );
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let survivor = root.join("note.txt").unwrap();
    assert_eq!(
        resolver.read_file(&survivor).unwrap(),
        b"do not eat me",
        "rejected self-archives must leave the source intact"
    );
    // A pre-existing destination inside the packed tree would be
    // truncated before its own append reads it back.
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let steps = vec![
        step(StepKind::Write {
            path: "bundle/a.txt".into(),
            contents: Some("a".into()),
        }),
        step(StepKind::Write {
            path: "bundle/out.tar.gz".into(),
            contents: Some("stale".into()),
        }),
        step(StepKind::Archive {
            src: "bundle".into(),
            dst: "bundle/out.tar.gz".into(),
            raw: false,
        }),
    ];
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        err.chain()
            .any(|c| c.to_string().contains("cannot overwrite inside")),
        "unexpected chain: {err:#}"
    );

    // A fresh destination inside the tree is safe (collection already
    // ran, so it cannot be a member) and keeps whole-tree archives
    // like `ARCHIVE project project.tar.gz` working.
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let steps = vec![
        step(StepKind::Write {
            path: "bundle/a.txt".into(),
            contents: Some("a".into()),
        }),
        step(StepKind::Archive {
            src: "bundle".into(),
            dst: "bundle/fresh.tar.gz".into(),
            raw: false,
        }),
        step(StepKind::Unarchive {
            src: "bundle/fresh.tar.gz".into(),
            dst: "elsewhere".into(),
            max_bytes: None,
        }),
    ];
    run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
        .expect("fresh inside-tree destination must pack");
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let restored = root.join("elsewhere/a.txt").unwrap();
    assert_eq!(resolver.read_file(&restored).unwrap(), b"a");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "asserts real Unix mode bits via host stat; the synthetic Miri filesystem has no modes"
)]
fn unarchive_restores_read_only_dirs_after_children_land() {
    // A 0555 member dir applied eagerly would lock out its own file
    // creations with EACCES; modes must settle after extraction.
    let mut raw = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut raw);
        let mut dir_header = tar::Header::new_gnu();
        dir_header.set_entry_type(tar::EntryType::Directory);
        dir_header.set_mode(0o555);
        dir_header.set_size(0);
        dir_header.set_cksum();
        builder
            .append_data(&mut dir_header, "rodir", std::io::empty())
            .unwrap();
        let mut file_header = tar::Header::new_gnu();
        file_header.set_size(5);
        file_header.set_mode(0o644);
        file_header.set_cksum();
        builder
            .append_data(&mut file_header, "rodir/inner.txt", &b"inner"[..])
            .unwrap();
        builder.into_inner().unwrap();
    }
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let archive = root.join("locked.tar").unwrap();
    resolver.write_file(&archive, &raw).unwrap();
    let steps = vec![step(StepKind::Unarchive {
        src: "locked.tar".into(),
        dst: "out".into(),
        max_bytes: None,
    })];
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
        .expect("read-only member dirs must not block their children");
    let restored = root.join("out/rodir/inner.txt").unwrap();
    assert_eq!(resolver.read_file(&restored).unwrap(), b"inner");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = root.join("out/rodir").unwrap();
        let mode = resolver.metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o555, "deferred modes still settle, got {mode:o}");
    }
}

#[test]
fn unarchive_rejects_truncated_input() {
    for (name, bytes) in [("short", vec![0u8; 100]), ("almost-header", vec![0u8; 511])] {
        let temp = GuardedPath::tempdir().unwrap();
        let root = temp.as_guarded_path().clone();
        let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
        let archive = root.join("cut.tar").unwrap();
        resolver.write_file(&archive, &bytes).unwrap();
        let steps = vec![step(StepKind::Unarchive {
            src: "cut.tar".into(),
            dst: "out".into(),
            max_bytes: None,
        })];
        let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
        let err = run_expect_err(fs, &steps, MockProcessManager::default());
        assert!(
            err.chain().any(|c| c.to_string().contains("truncated")),
            "{name}: unexpected chain: {err:#}"
        );
    }
}

#[test]
fn unarchive_exact_cap_extraction_succeeds() {
    // A payload ending exactly on the cap must read clean: the meter
    // probes for EOF instead of tripping on the trailing read. One
    // byte over still fails.
    for (name, cap, ok) in [("exact", "5", true), ("over", "4", false)] {
        let temp = GuardedPath::tempdir().unwrap();
        let root = temp.as_guarded_path().clone();
        let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
        let tool = root.join("tool.bin").unwrap();
        resolver.write_file(&tool, b"12345").unwrap();
        let steps = vec![
            step(StepKind::Archive {
                src: "tool.bin".into(),
                dst: "tool.tar.gz".into(),
                raw: false,
            }),
            step(StepKind::Unarchive {
                src: "tool.tar.gz".into(),
                dst: "out".into(),
                max_bytes: Some(cap.into()),
            }),
        ];
        let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
        if ok {
            run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
                .expect("exact-cap payloads must extract");
            let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
            let restored = root.join("out/tool.bin").unwrap();
            assert_eq!(resolver.read_file(&restored).unwrap(), b"12345");
        } else {
            let err = run_expect_err(fs, &steps, MockProcessManager::default());
            assert!(
                err.chain().any(|c| c.to_string().contains("expansion cap")),
                "{name}: unexpected chain: {err:#}"
            );
        }
    }
}

#[test]
fn unarchive_expansion_cap_trips_on_bombs() {
    // 5 MiB of zeroes compress to kilobytes: metering archive bytes
    // would miss it, metering member bytes trips the cap. Seeded
    // through the resolver so no 5 MB literal rides the test source.
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let zeros = root.join("zeros.bin").unwrap();
    resolver
        .write_file(&zeros, &vec![0u8; 5 * 1_024 * 1_024])
        .unwrap();
    let steps = vec![
        step(StepKind::Archive {
            src: "zeros.bin".into(),
            dst: "bomb.tar.gz".into(),
            raw: false,
        }),
        step(StepKind::Unarchive {
            src: "bomb.tar.gz".into(),
            dst: "out".into(),
            max_bytes: Some("1MB".into()),
        }),
    ];
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        err.chain().any(|c| c
            .to_string()
            .contains("exceeds the 1000000-byte expansion cap")),
        "unexpected chain: {err:#}"
    );

    // The default 1 GiB ceiling clears the same 5 MiB honestly.
    let steps = vec![step(StepKind::Unarchive {
        src: "bomb.tar.gz".into(),
        dst: "wide".into(),
        max_bytes: None,
    })];
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
        .expect("default cap must clear megabyte payloads");
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let restored = root.join("wide/zeros.bin").unwrap();
    assert_eq!(
        resolver.read_file(&restored).unwrap().len(),
        5 * 1_024 * 1_024
    );
}

#[test]
fn unarchive_rejects_garbage_cap() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let tool = root.join("tool.bin").unwrap();
    resolver.write_file(&tool, b"tool").unwrap();
    let steps = vec![
        step(StepKind::Archive {
            src: "tool.bin".into(),
            dst: "tool.tar.gz".into(),
            raw: false,
        }),
        step(StepKind::Unarchive {
            src: "tool.tar.gz".into(),
            dst: "out".into(),
            max_bytes: Some("banana".into()),
        }),
    ];
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        err.chain()
            .any(|c| c.to_string().contains("invalid byte count")),
        "unexpected chain: {err:#}"
    );
}

#[test]
fn archive_refuses_nested_symlink_in_tree() {
    // The top-level source is a plain dir; the link hides one level
    // down. The walk must probe every descendant listing entry, not
    // just the source.
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    if !can_create_symlinks(root.as_path()) {
        return;
    }
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let target = root.join("bundle/real.txt").unwrap();
    resolver.write_file(&target, b"real").unwrap();
    let sub = root.join("bundle/sub").unwrap();
    resolver.create_dir_all(&sub).unwrap();
    let link = root.join("bundle/sub/link.txt").unwrap();
    resolver.symlink(&target, &link).unwrap();
    let steps = vec![step(StepKind::Archive {
        src: "bundle".into(),
        dst: "bundle.tar.gz".into(),
        raw: false,
    })];
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        err.chain()
            .any(|c| c.to_string().contains("refuses to pack symlink")),
        "unexpected chain: {err:#}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "asserts real Unix mode bits via host stat; the synthetic Miri filesystem has no modes"
)]
fn archive_round_trips_unix_modes() {
    // Pack-side mode recording plus unpack-side restore: an executable
    // bit set before ARCHIVE must survive the round trip.
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let tool = root.join("tool.sh").unwrap();
    resolver.write_file(&tool, b"tool").unwrap();
    resolver.set_permissions_mode_unix(&tool, 0o755).unwrap();
    let steps = vec![
        step(StepKind::Archive {
            src: "tool.sh".into(),
            dst: "tool.tar.gz".into(),
            raw: false,
        }),
        step(StepKind::Unarchive {
            src: "tool.tar.gz".into(),
            dst: "out".into(),
            max_bytes: None,
        }),
    ];
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
        .expect("mode round trip");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let restored = root.join("out/tool.sh").unwrap();
        let mode = resolver.metadata(&restored).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "executable bit must survive, got {mode:o}");
    }
}

#[test]
fn archive_hashes_through_hash_sha256() {
    // No built-in hashing flag: the finished archive hashes like any
    // other file.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        WRITE tool.bin tool
        ARCHIVE tool.bin tool.tar.gz
        LET $hex: STRING = HASH_SHA256("tool.tar.gz")
        WRITE hex.txt $hex
    "#})
    .expect("parse ok");
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    run_steps_with_manager(
        fs,
        &steps,
        MockProcessManager::default(),
        assemble_default_io(None, None),
    )
    .expect("hash pipeline");
    let hex = PathResolver::new(root.as_path(), root.as_path())
        .expect("resolver")
        .read_to_string(&root.join("hex.txt").expect("join"))
        .expect("read digest");
    assert_eq!(hex.len(), 64, "full sha256 hex expected: {hex}");
    assert!(
        hex.chars().all(|c| c.is_ascii_hexdigit()),
        "hex digest expected: {hex}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "probes real executable bits and host PATH layout; unsupported under Miri"
)]
fn is_exec_finds_host_tools_and_direct_files() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let tools = root.join("tools").unwrap();
    resolver.create_dir_all(&tools).unwrap();
    // Both spellings exist so each platform finds its own: Unix runs
    // the extensionless file, Windows the `.exe` one. A `.bat` file
    // proves the wider extension search: runnable on Windows, a plain
    // file on Unix.
    for name in ["faketool", "faketool.exe", "fakebot.bat"] {
        let exe = tools.join(name).unwrap();
        resolver.write_file(&exe, b"fake").unwrap();
        resolver.set_permissions_mode_unix(&exe, 0o755).unwrap();
    }
    let tools_str = to_forward_slashes(&tools.as_path().to_string_lossy());
    let script = format!(
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            ENV PATH="{tools}"
            LET $found: BOOL = IS_EXEC("faketool")
            ASSERT_EQ $found true
            LET $miss: BOOL = IS_EXEC("no-such-tool-xyz")
            ASSERT_EQ $miss false
            LET $empty: BOOL = IS_EXEC("")
            ASSERT_EQ $empty false
            [family:unix] LET $batch: BOOL = IS_EXEC("fakebot")
            [family:unix] ASSERT_EQ $batch false
            [family:windows] LET $batch: BOOL = IS_EXEC("fakebot")
            [family:windows] ASSERT_EQ $batch true
            # Explicit script names resolve directly on both platforms:
            # no spurious `.exe` gets appended.
            LET $batdirect: BOOL = IS_EXEC("{tools}/fakebot.bat")
            ASSERT_EQ $batdirect true
            [family:unix] LET $direct: BOOL = IS_EXEC("{tools}/faketool")
            [family:windows] LET $direct: BOOL = IS_EXEC("{tools}/faketool.exe")
            ASSERT_EQ $direct true
        "#},
        tools = tools_str
    );
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let steps = crate::parse_script(&script).unwrap();
    run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
        .expect("tool probe pipeline");
}

#[test]
#[cfg(windows)]
fn parse_pathext_shapes_and_defaults() {
    use super::args::parse_pathext;
    assert!(
        parse_pathext(None).is_empty(),
        "unset PATHEXT probes nothing"
    );
    assert!(parse_pathext(Some("")).is_empty());
    assert_eq!(parse_pathext(Some("exe;bat")), vec![".exe", ".bat"]);
    assert_eq!(
        parse_pathext(Some(" .EXE;;.exe; ")),
        vec![".EXE"],
        "trims, skips empties, dedupes case-insensitively",
    );
    assert_eq!(
        parse_pathext(Some(".COM;.EXE;.BAT;.CMD")),
        vec![".COM", ".EXE", ".BAT", ".CMD"],
    );
}

#[test]
#[cfg(windows)]
#[cfg_attr(
    miri,
    ignore = "probes real files and script PATHEXT layout; unsupported under Miri"
)]
fn is_exec_honors_pathext() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let tools = root.join("tools").unwrap();
    resolver.create_dir_all(&tools).unwrap();
    // A custom extension the default set never probes, plus a stock
    // `.bat` the custom set must ignore.
    for name in ["custom.foo", "plain.bat"] {
        let file = tools.join(name).unwrap();
        resolver.write_file(&file, b"fake").unwrap();
    }
    let tools_str = to_forward_slashes(&tools.as_path().to_string_lossy());
    let script = format!(
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            ENV PATH="{tools}"
            ENV PATHEXT=".FOO"
            LET $custom: BOOL = IS_EXEC("custom")
            ASSERT_EQ $custom true
            LET $plain: BOOL = IS_EXEC("plain")
            ASSERT_EQ $plain false
            # An explicitly empty PATHEXT probes nothing at all.
            ENV PATHEXT=""
            LET $gone: BOOL = IS_EXEC("custom")
            ASSERT_EQ $gone false
        "#},
        tools = tools_str
    );
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let steps = crate::parse_script(&script).unwrap();
    run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
        .expect("pathext pipeline");
}

#[test]
fn archive_refuses_symlink_source() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    if !can_create_symlinks(root.as_path()) {
        return;
    }
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let target = root.join("target.txt").unwrap();
    resolver.write_file(&target, b"target").unwrap();
    let link = root.join("link.txt").unwrap();
    resolver.symlink(&target, &link).unwrap();
    let steps = vec![step(StepKind::Archive {
        src: "link.txt".into(),
        dst: "link.tar.gz".into(),
        raw: false,
    })];
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        err.chain()
            .any(|c| c.to_string().contains("refuses to pack symlink")),
        "unexpected chain: {err:#}"
    );
}

#[test]
fn unarchive_refuses_hostile_members() {
    let mut symlink_tar = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut symlink_tar);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_cksum();
        builder
            .append_link(&mut header, "link.txt", "target.txt")
            .unwrap();
        builder.into_inner().unwrap();
    }
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        (
            "traversal",
            hostile_tar_bytes("../evil.txt", b"evil"),
            "escapes",
        ),
        (
            "absolute",
            hostile_tar_bytes("/abs.txt", b"evil"),
            "absolute",
        ),
        ("symlink", symlink_tar, "refuses symlink member"),
        (
            "fifo",
            hostile_tar_typed("fifo", b"", Some(b'6')),
            "unsupported type",
        ),
    ];
    for (name, bytes, needle) in cases {
        let temp = GuardedPath::tempdir().unwrap();
        let root = temp.as_guarded_path().clone();
        let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
        let archive = root.join("hostile.tar").unwrap();
        resolver.write_file(&archive, &bytes).unwrap();
        let steps = vec![step(StepKind::Unarchive {
            src: "hostile.tar".into(),
            dst: "out".into(),
            max_bytes: None,
        })];
        let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
        let err = run_expect_err(fs, &steps, MockProcessManager::default());
        assert!(
            err.chain().any(|c| c.to_string().contains(needle)),
            "{name}: unexpected chain: {err:#}"
        );
        assert!(
            !root.join("evil.txt").unwrap().exists(),
            "{name}: no byte may land outside the destination"
        );
        let out = root.join("out").unwrap();
        let leftovers = resolver.read_dir_entries(&out).unwrap_or_default();
        assert!(
            leftovers.is_empty(),
            "{name}: no byte may land inside the destination either"
        );
    }
}

#[test]
fn unarchive_refuses_planted_link_at_member_path() {
    // A link waiting where a member will land: the write must fail
    // instead of truncating the link's target. Follows would destroy
    // `sensitive.txt`; the nofollow open refuses with ELOOP.
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    if !can_create_symlinks(root.as_path()) {
        return;
    }
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let sensitive = root.join("sensitive.txt").unwrap();
    resolver.write_file(&sensitive, b"secret").unwrap();
    let out = root.join("out").unwrap();
    resolver.create_dir_all(&out).unwrap();
    let planted = out.join("evil.txt").unwrap();
    resolver.symlink(&sensitive, &planted).unwrap();
    let archive = root.join("planted.tar").unwrap();
    resolver
        .write_file(&archive, &hostile_tar_bytes("evil.txt", b"new"))
        .unwrap();
    let steps = vec![step(StepKind::Unarchive {
        src: "planted.tar".into(),
        dst: "out".into(),
        max_bytes: None,
    })];
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        err.chain().any(|c| c.to_string().contains("member")),
        "planted link must fail at the member write: {err:#}"
    );
    let kept = resolver.read_file(&sensitive).unwrap();
    assert_eq!(kept, b"secret", "link target must survive byte-identical");
}

#[test]
fn unarchive_refuses_planted_ancestor_link() {
    // A link waiting one level up: `out/sub` points at a shadow dir,
    // so member `sub/evil.txt` would land outside the destination.
    // The lexical wall passes (`out/sub/evil.txt` starts with `out`),
    // which is exactly why ancestors get their own `lstat` refusal.
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    if !can_create_symlinks(root.as_path()) {
        return;
    }
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let shadow = root.join("shadow").unwrap();
    resolver.create_dir_all(&shadow).unwrap();
    let out = root.join("out").unwrap();
    resolver.create_dir_all(&out).unwrap();
    let planted = out.join("sub").unwrap();
    resolver.symlink(&shadow, &planted).unwrap();
    let archive = root.join("ancestor.tar").unwrap();
    resolver
        .write_file(&archive, &hostile_tar_bytes("sub/evil.txt", b"new"))
        .unwrap();
    let steps = vec![step(StepKind::Unarchive {
        src: "ancestor.tar".into(),
        dst: "out".into(),
        max_bytes: None,
    })];
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        err.chain().any(|c| c.to_string().contains("ancestor")),
        "planted ancestor link must fail the unpack: {err:#}"
    );
    assert!(
        !shadow.join("evil.txt").unwrap().exists(),
        "no byte may land through the planted ancestor"
    );
}

/// Splice a hostile member name into an otherwise valid raw tar and
/// re-checksum its header: the `tar` builder refuses hostile names up
/// front, but hostile bytes arrive over the wire.
fn hostile_tar_bytes(name: &str, payload: &[u8]) -> Vec<u8> {
    hostile_tar_typed(name, payload, None)
}

/// [`hostile_tar_bytes`] plus a typeflag override for special members
/// (`b'6'` fifo, ...): the checksum covers the patched byte.
fn hostile_tar_typed(name: &str, payload: &[u8], entry_type: Option<u8>) -> Vec<u8> {
    let mut raw = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut raw);
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "victim.txt", payload)
            .unwrap();
        builder.into_inner().unwrap();
    }
    let name_bytes = name.as_bytes();
    assert!(name_bytes.len() < 100, "name must fit the tar name field");
    raw[..name_bytes.len()].copy_from_slice(name_bytes);
    raw[name_bytes.len()] = 0;
    if let Some(entry_type) = entry_type {
        raw[156] = entry_type;
    }
    for b in &mut raw[148..156] {
        *b = b' ';
    }
    let sum: u32 = raw[..512].iter().map(|b| *b as u32).sum();
    let octal = format!("{sum:06o}\0 ");
    raw[148..156].copy_from_slice(octal.as_bytes());
    raw
}

#[test]
fn mid_pipeline_failure_kills_background_children_via_drop() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![async_step("bg-task"), step(StepKind::Run("boom".into()))];
    let runner = FailingRunner {
        fail_script: "boom".into(),
        ..Default::default()
    };
    runner.bg.push_bg_plan(100, success_status());
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, runner.clone());
    assert!(
        err.chain()
            .any(|c| c.to_string().contains("simulated failure")),
        "unexpected chain: {err:#}"
    );
}

#[test]
fn naturally_completed_bg_not_logged_as_killed() {
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![async_step("finisher")];
    let mock = MockProcessManager::default();
    mock.push_bg_plan(0, success_status());
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    // Pipeline should succeed : the background task completes naturally
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new()).unwrap();
}

// ---------------------------------------------------------------------------
// TIMEOUT tests
// ---------------------------------------------------------------------------

fn timeout_step(duration: &str, body: Vec<Step>) -> Step {
    Step {
        guard: None,
        kind: StepKind::Timeout {
            duration: oxdock_parser::Arg::String(duration.to_string(), false),
            body,
        },
        scope_enter: 0,
        scope_exit: 0,
        line: 0,
        col: 0,
    }
}

#[test]
fn timeout_body_completes_within_deadline() {
    let steps = vec![timeout_step(
        "30s",
        vec![Step {
            guard: None,
            kind: StepKind::Write {
                path: "out.txt".into(),
                contents: Some("hi".into()),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        }],
    )];
    let (_cwd, files) = run_with_mock_fs(&steps);
    let written = files
        .iter()
        .find(|(k, _)| k.ends_with("out.txt"))
        .map(|(_, v)| String::from_utf8_lossy(v).to_string());
    assert_eq!(written, Some("hi".into()));
}

#[test]
fn timeout_body_error_passes_through_without_firing() {
    // A body that fails fast must surface its own error unwrapped : no
    // TIMEOUT prefix when the deadline never elapsed.
    let steps = vec![timeout_step(
        "30s",
        vec![step(StepKind::Exit(oxdock_parser::Arg::String(
            "3".to_string(),
            false,
        )))],
    )];
    let fs = MockFs::new();
    let fs = Box::new(fs) as Box<dyn WorkspaceFs>;
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("EXIT requested with code 3"),
        "unexpected error: {err:#}"
    );
    assert!(
        !format!("{err:#}").contains("TIMEOUT"),
        "fast failure must not be wrapped as a timeout: {err:#}"
    );
}

#[test]
fn timeout_nested_func_body_validates_end_to_end() {
    // `collect_step` routes through the shared `child_bodies` owner,
    // so a `FUNC` inside a `TIMEOUT` block is discovered and its body
    // validates through the production gate. With the manual arms
    // restored the func is missed and validation wrongly passes.
    let steps = parse_entry(indoc! {r#"
        TIMEOUT 30s {
            FUNC BROKEN(): STRING { RETURN $missing }
        }
    "#});
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("timeout-nested broken body must fail statically");
    assert!(
        format!("{err:#}").contains("undefined variable"),
        "timeout-nested body must report undefined variable, got: {err:#}"
    );
}

/// ProcessManager double whose background commands block until killed,
/// modelling a hung OS process deterministically (no sleeps in the test:
///
/// the deadline watcher fires, kills via `active_process`, and the blocked
/// `wait()` unblocks immediately.
#[derive(Clone, Default)]
struct BlockingRunner {
    kills: Arc<Mutex<Vec<String>>>,
}

struct BlockingHandle {
    script: String,
    kills: Arc<Mutex<Vec<String>>>,
    state: Arc<(Mutex<bool>, std::sync::Condvar)>,
}

impl Clone for BlockingHandle {
    fn clone(&self) -> Self {
        Self {
            script: self.script.clone(),
            kills: Arc::clone(&self.kills),
            state: Arc::clone(&self.state),
        }
    }
}

impl ProcessManager for BlockingRunner {
    type Handle = BlockingHandle;

    fn run_command(
        &mut self,
        _ctx: &CommandContext,
        script: &str,
        options: CommandOptions,
    ) -> DiagnosticResult<CommandResult<Self::Handle>> {
        match options.mode {
            CommandMode::Foreground => Ok(CommandResult::Completed),
            CommandMode::Background => Ok(CommandResult::Background(BlockingHandle {
                script: script.to_string(),
                kills: Arc::clone(&self.kills),
                state: Arc::new((Mutex::new(false), std::sync::Condvar::new())),
            })),
        }
    }
}

impl BackgroundHandle for BlockingHandle {
    fn try_wait(&mut self) -> oxdock_diagnostics::DiagnosticResult<Option<ExitStatus>> {
        let (lock, _) = &*self.state;
        if *lock.lock().unwrap() {
            Ok(Some(exit_status_from_code(137)))
        } else {
            Ok(None)
        }
    }

    fn kill(&mut self) -> oxdock_diagnostics::DiagnosticResult<()> {
        self.kills.lock().unwrap().push(self.script.clone());
        let (lock, cvar) = &*self.state;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
        Ok(())
    }

    fn wait(&mut self) -> oxdock_diagnostics::DiagnosticResult<ExitStatus> {
        let (lock, cvar) = &*self.state;
        let mut done = lock.lock().unwrap();
        while !*done {
            done = cvar.wait(done).unwrap();
        }
        Ok(exit_status_from_code(137))
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "TIMEOUT deadline is wall-clock and the test blocks on a condvar; untestable under Miri isolation"
)]
fn timeout_fires_and_kills_blocking_command() {
    // Generous deadline for a wall-clock race: the failure mode is a
    // descheduled main thread stalling past the deadline before the
    // body even registers, and sub-second deadlines sit inside CI
    // scheduling jitter on loaded runners. The body blocks forever,
    // so the test always costs exactly the deadline; 2s buys an
    // order of magnitude of headroom at a fixed two-second cost.
    let steps = vec![timeout_step("2s", vec![step(StepKind::Run("hang".into()))])];
    let fs = MockFs::new();
    let fs = Box::new(fs) as Box<dyn WorkspaceFs>;
    let runner = BlockingRunner::default();
    let err = run_expect_err(fs, &steps, runner.clone());
    assert!(
        format!("{err:#}").contains("TIMEOUT"),
        "expected deadline error, got: {err:#}"
    );
    assert_eq!(
        runner.kills.lock().unwrap().as_slice(),
        ["hang"],
        "deadline watcher must kill the blocking command"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "TIMEOUT deadline is wall-clock and the worker blocks on a condvar; untestable under Miri isolation"
)]
fn timeout_scope_stops_task_it_spawned() {
    // A worker the TIMEOUT body leaves running gets up to the deadline,
    // then the scope stops it: the step reports the deadline instead of
    // returning, and the blocking command records the kill. The scope
    // joins only its own workers (see the prior-background-work test):
    // a 2s deadline bounds the cost of this test exactly like the
    // foreground variant above.
    let steps = vec![timeout_step("2s", vec![async_step("hang")])];
    let fs = MockFs::new();
    let fs = Box::new(fs) as Box<dyn WorkspaceFs>;
    let runner = BlockingRunner::default();
    let err = run_expect_err(fs, &steps, runner.clone());
    assert!(
        format!("{err:#}").contains("TIMEOUT"),
        "expected deadline error, got: {err:#}"
    );
    assert_eq!(
        runner.kills.lock().unwrap().as_slice(),
        ["hang"],
        "deadline teardown must kill the scope's own worker command"
    );
}

#[test]
fn cancelled_end_poll_reaps_and_bails() {
    // A preset cancellation token must break the end-of-pipeline poll loop
    // even when a background handle never becomes ready (e.g. after a
    // TIMEOUT watcher fires while joining background work).
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    let mut proc = MockProcessManager::default();
    state
        .cancel_token
        .store(true, std::sync::atomic::Ordering::SeqCst);
    proc.push_bg_plan(usize::MAX, success_status());
    let steps = vec![async_step("stuck")];
    let err = execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("cancelled"),
        "expected cancellation error, got: {err:#}"
    );
}

#[test]
fn timeout_preserves_preexisting_cancellation() {
    // A cancellation set before the TIMEOUT step belongs to the enclosing
    // scope (e.g. an outer deadline already fired while an inner region was
    // entered): a body that still completes must restore the signal, not
    // erase it, so nested deadline propagation keeps working. Calls
    // handlers::timeout directly : the step loop's own pre-check would bail
    // before dispatch, which is a separate (already covered) path.
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    let mut proc = MockProcessManager::default();
    state
        .cancel_token
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut cx = StepCtx {
        state: &mut state,
        process: &mut proc,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        tty: None,
        site: super::type_binder::DefSite::unknown(),
    };
    super::handlers::timeout(&mut cx, &std::time::Duration::from_secs(30), &[])
        .expect("empty body must succeed");
    assert!(
        cx.state
            .cancel_token
            .load(std::sync::atomic::Ordering::SeqCst),
        "pre-existing cancellation must survive a successful TIMEOUT body"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns ASYNC worker threads and asserts a wall-clock promptness bound; untestable under Miri isolation"
)]
fn timeout_scope_does_not_join_prior_background_work() {
    // A TIMEOUT scope bounds only its own body. A long-lived task started
    // before the scope (the install-smoke server pattern: ASYNC server,
    // TIMEOUT prompt step, CANCEL server) must not hold the scope open to
    // its deadline: the instant body means the step returns at once with
    // no deadline error. Pre-fix this held the scope for the full
    // deadline, then reported it with the body error
    // "ASYNC task cancelled". The promptness bound carries headroom on
    // purpose: fixed code returns in milliseconds, and only scheduler
    // stalls larger than five seconds could trip it.
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Bind {
                var: "srv".into(),
                decl_type: "HANDLE<VOID>".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Async(vec![step(StepKind::Run("server".into()))]),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        },
        timeout_step("30s", vec![step(StepKind::Run("echo quick".into()))]),
        step(StepKind::Cancel { var: "srv".into() }),
    ];
    let mock = MockProcessManager::default();
    // Two never-ready plans, not one: the ASYNC worker thread and the
    // TIMEOUT body's cancellable foreground spawn race for plan order,
    // and whichever spawn loses must still observe a pending handle.
    // (`wait()` on the foreground handle returns at once regardless;
    // only `try_wait` polls the countdown, so the instant body is
    // unaffected either way.)
    mock.push_bg_plan(usize::MAX, success_status());
    mock.push_bg_plan(usize::MAX, success_status());
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let start = std::time::Instant::now();
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new())
        .expect("instant body under TIMEOUT must not wait out a prior server task");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "TIMEOUT scope must return without joining prior background work"
    );
    assert!(
        mock.killed().iter().any(|task| task == "server"),
        "CANCEL must still tear down the server task afterwards, got: {:?}",
        mock.killed()
    );
}

#[test]
fn public_entrypoint_returns_final_working_directory() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let steps = vec![
        step(StepKind::Mkdir("app".into())),
        step(StepKind::Workdir("app".into())),
    ];
    let final_cwd = run_steps_with_context_result(&root, &root, &steps, None, None).expect("run");
    assert_eq!(final_cwd.as_path(), root.as_path().join("app"));
}

// ---------------------------------------------------------------------------
// ScriptPipe storage tiering tests
// ---------------------------------------------------------------------------

/// Small spill/backlog thresholds so backend tests exercise the disk path
/// without multi-megabyte payloads (mirrors the production ratio).
/// Disk spilling is compiled out under Miri, with the tests using these.
#[cfg(not(miri))]
const TEST_SPILL_THRESHOLD: usize = 1_024 * 1_024;
#[cfg(not(miri))]
const TEST_MAX_BACKLOG: u64 = 2 * 1_024 * 1_024;

/// Test backend with small thresholds (see above).
#[cfg(not(miri))]
fn test_script_pipe() -> oxdock_pipe::ScriptPipe {
    oxdock_pipe::ScriptPipe::with_thresholds(TEST_SPILL_THRESHOLD, TEST_MAX_BACKLOG)
}

#[test]
#[cfg(not(miri))]
fn script_pipe_stays_in_memory_below_threshold() {
    let pipe = test_script_pipe();
    let writer = pipe.endpoint().stream_handle();
    let reader = pipe.reader();

    let payload = vec![0xABu8; 1_024]; // 1 KiB: below threshold
    writer.lock().unwrap().write_all(&payload).unwrap();
    drop(writer);

    let mut guard = reader.lock().unwrap();
    let mut buf = Vec::new();
    guard.read_to_end(&mut buf).unwrap();
    assert_eq!(buf, payload);
}

#[test]
#[cfg(not(miri))]
fn script_pipe_spills_to_disk_above_threshold() {
    let pipe = test_script_pipe();
    let writer = pipe.endpoint().stream_handle();
    let reader = pipe.reader();

    // Exceed the threshold by 1 MiB
    let size = TEST_SPILL_THRESHOLD + (1_024 * 1_024);
    let payload: Vec<u8> = (0..size).map(|i| (i % 256) as u8).collect();
    writer.lock().unwrap().write_all(&payload).unwrap();
    drop(writer);

    let mut guard = reader.lock().unwrap();
    let mut buf = Vec::new();
    guard.read_to_end(&mut buf).unwrap();
    assert_eq!(buf.len(), size);
    assert_eq!(buf, payload);
}

#[test]
#[cfg(not(miri))]
fn script_pipe_backlog_cap_exceeded_returns_error() {
    let pipe = test_script_pipe();
    let writer = pipe.endpoint().stream_handle();

    // First, trigger a spill to Disk mode by writing above the spill threshold
    let spill_payload = vec![0u8; TEST_SPILL_THRESHOLD + 1];
    writer.lock().unwrap().write_all(&spill_payload).unwrap();

    // Now write enough to exceed the backlog limit without reading
    // Backlog = write_pos - read_pos. We haven't read, so backlog = spill_payload.len()
    // We need to write enough to make total backlog > TEST_MAX_BACKLOG
    let remaining = (TEST_MAX_BACKLOG as usize) - spill_payload.len() + 1;
    let overflow_payload = vec![0u8; remaining];
    let result = writer.lock().unwrap().write_all(&overflow_payload);

    assert!(
        result.is_err(),
        "Writing beyond TEST_MAX_BACKLOG must return an error"
    );
    let err = result.unwrap_err();
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::OutOfMemory,
        "Expected OutOfMemory error kind on backlog overflow"
    );
}

#[test]
#[cfg(not(miri))]
fn script_pipe_file_truncated_on_drain() {
    let pipe = test_script_pipe();
    let writer = pipe.endpoint().stream_handle();
    let reader = pipe.reader();

    // Write above threshold to trigger disk spill
    let size = TEST_SPILL_THRESHOLD + (1_024 * 1_024);
    let payload: Vec<u8> = (0..size).map(|i| (i % 256) as u8).collect();
    writer.lock().unwrap().write_all(&payload).unwrap();
    drop(writer);

    // Read all bytes
    let mut guard = reader.lock().unwrap();
    let mut buf = Vec::new();
    guard.read_to_end(&mut buf).unwrap();
    assert_eq!(buf.len(), size);
    assert_eq!(buf, payload);
}

#[test]
#[cfg(not(miri))]
#[allow(clippy::disallowed_methods)]
fn script_pipe_explicit_disk_spill_and_cleanup_verification() {
    use std::fs;

    let pipe = test_script_pipe();
    let writer = pipe.endpoint().stream_handle();
    let reader = pipe.reader();

    // 1. Trigger disk spill (threshold + 1 MiB)
    let size = TEST_SPILL_THRESHOLD + (1_024 * 1_024);
    let payload = vec![0x55u8; size];
    writer.lock().unwrap().write_all(&payload).unwrap();

    // 2. Query exact temp file path directly from the pipe instance
    let temp_path = pipe
        .temp_path()
        .expect("Pipe must have transitioned to DiskBuffer");
    assert!(
        temp_path.exists(),
        "Temp file {} must exist on disk while buffered",
        temp_path.display()
    );

    // 3. Drain all bytes and verify immediate physical file truncation
    let mut guard = reader.lock().unwrap();
    let mut buf = vec![0u8; size];
    guard.read_exact(&mut buf).unwrap();
    drop(guard);

    let meta = fs::metadata(&temp_path).unwrap();
    assert_eq!(
        meta.len(),
        0,
        "Physical file length must be 0 after buffer drainage"
    );

    // 4. Drop handles and verify unlinking
    drop(writer);
    drop(reader);
    drop(pipe);

    assert!(
        !temp_path.exists(),
        "Temp file must be deleted from disk upon Drop"
    );
}

/// Property tests for shell escape/expansion invariants (`expand_string` +
/// `expand_dsl_vars`, the exact two-pass order shell `RUN` resolution uses).
/// String-munging is where surprises hide, so the escape hatches get
/// randomized inputs, not just hand-picked examples: `\$` must never expand,
/// `\{{` must never interpolate, and real placeholders must always resolve.
mod escape_props {
    use super::super::args::{expand_dsl_vars, expand_string};
    use super::super::state::ExecState;
    use super::create_exec_state;
    use oxdock_fs::MockFs;
    use oxdock_parser::Value;
    use oxdock_process::MockProcessManager;
    use proptest::prelude::*;
    use std::sync::Arc;

    fn prop_state(
        envs: &[(String, String)],
        vars: &[(String, Value)],
    ) -> ExecState<MockProcessManager> {
        let mut state = create_exec_state(MockFs::new());
        for (k, v) in envs {
            Arc::make_mut(&mut state.envs).insert(k.clone(), v.clone());
        }
        for (k, v) in vars {
            // Declared type always matches the value's descriptor: the
            // property under test is expansion, not coercion.
            let kind = state
                .resolve_tag(v.type_name())
                .expect("startup types resolve");
            let _ = state.declare_var(k.clone(), kind, v.clone());
        }
        state
    }

    /// Shell `RUN` resolution order for a free-text argument: templates and
    /// backslash escapes first, bare `$var` second.
    fn shell_resolve(input: &str, state: &ExecState<MockProcessManager>) -> String {
        let expanded = expand_string(input, &state.envs, state).expect("expansion is infallible");
        expand_dsl_vars(&expanded, state).expect("test vars never hold pipes")
    }

    proptest! {
        #[test]
        #[cfg_attr(miri, ignore = "proptest case loops are impractical under Miri isolation")]
        fn escaped_dollar_never_expands(
            name in "[a-z][a-zA-Z0-9_]{0,10}",
            value in "[a-zA-Z0-9 $\\{}/._-]{0,20}",
        ) {
            // Whatever the variable holds : even template-looking payloads :
            // `\$name` routes `$name` to the shell untouched.
            let state = prop_state(
                &[],
                &[(name.clone(), Value::string(value))],
            );
            prop_assert_eq!(shell_resolve(&format!("\\${name}"), &state), format!("${name}"));
        }

        #[test]
        #[cfg_attr(miri, ignore = "proptest case loops are impractical under Miri isolation")]
        fn escaped_template_never_interpolates(
            inner in "[a-zA-Z0-9 $\\_.,/:-]{0,24}",
            key in "[A-Z_]{1,8}",
            val in "[a-z0-9]{0,12}",
        ) {
            // `\{{ ... }}` (even wrapping real placeholder syntax, with tempting
            // environment values present) passes through byte-identical.
            let state = prop_state(
                &[(key, val)],
                &[],
            );
            prop_assert_eq!(
                shell_resolve(&format!("\\{{{{ {inner} }}}}"), &state),
                format!("{{{{ {inner} }}}}")
            );
        }

        #[test]
        #[cfg_attr(miri, ignore = "proptest case loops are impractical under Miri isolation")]
        fn env_template_always_interpolates(
            key in "[A-Z_]{1,8}",
            val in "[a-z0-9 ]{0,12}",
        ) {
            let state = prop_state(&[(key.clone(), val.clone())], &[]);
            prop_assert_eq!(shell_resolve(&format!("{{{{ env:{key} }}}}"), &state), val);
        }

        #[test]
        #[cfg_attr(miri, ignore = "proptest case loops are impractical under Miri isolation")]
        fn dollar_template_always_interpolates(
            name in "[a-z][a-zA-Z0-9_]{0,10}",
            val in "[a-z0-9 ]{0,12}",
        ) {
            let state = prop_state(
                &[],
                &[(name.clone(), Value::string(val.clone()))],
            );
            prop_assert_eq!(shell_resolve(&format!("{{{{ ${name} }}}}"), &state), val);
        }

        #[test]
        #[cfg_attr(miri, ignore = "proptest case loops are impractical under Miri isolation")]
        fn plain_text_passes_through_untouched(s in "[a-zA-Z0-9 .,!?/_:@=-]{0,30}") {
            // No `$`, `\`, or braces: both passes are the identity function.
            let state = prop_state(&[], &[]);
            prop_assert_eq!(shell_resolve(&s, &state), s);
        }

        #[test]
        #[cfg_attr(miri, ignore = "proptest case loops are impractical under Miri isolation")]
        fn remote_injection_literals_round_trip(
            raw in "[a-zA-Z0-9 .,!?/_:@=\\\"\n\r\t{} $-]{0,30}",
        ) {
            // The REMOTE header renderer must invert `expand_string`: a
            // hostile host string renders to a DSL literal that parses and
            // expands back byte identical on the guest.
            use oxdock_parser::render_dsl_literal;
            use oxdock_parser::{Expr, StepKind};
            let state = prop_state(&[], &[]);
            let literal = render_dsl_literal(&Value::string(raw.clone()))
                .expect("strings always render");
            let reparsed = crate::parse_script(&format!("LET $v: STRING = {literal}\n"))
                .expect("rendered literal parses");
            let payload = match &reparsed[0].kind {
                StepKind::Bind {
                    rhs: oxdock_parser::BindRhs::Expr(expr),
                    ..
                } => match expr {
                    Expr::Literal(value) => value.as_str().expect("string payload").to_string(),
                    other => panic!("expected literal, got {other:?}"),
                },
                other => panic!("expected Bind, got {other:?}"),
            };
            prop_assert_eq!(expand_string(&payload, &state.envs, &state).expect("expand"), raw);
        }
    }
}

// ---------------------------------------------------------------------------
// SpillBuffer (LET-capture sink) storage tiering tests
// ---------------------------------------------------------------------------

#[test]
#[cfg(not(miri))]
fn spill_buffer_stays_in_memory_below_threshold() {
    use super::capture::{SPILL_THRESHOLD, new_spill_buffer};
    use std::sync::Arc;

    let buf = Arc::new(new_spill_buffer());
    let writer = buf.writer();

    let payload = vec![0xABu8; 1_024]; // 1 KiB: below threshold
    writer.lock().unwrap().write_all(&payload).unwrap();
    assert!(!buf.is_spilled());
    assert_eq!(buf.drain_bytes().unwrap(), payload);
    let _ = SPILL_THRESHOLD; // Ensure constant is used
}

#[test]
#[cfg(not(miri))]
fn spill_buffer_spills_to_disk_above_threshold() {
    use super::capture::{SPILL_THRESHOLD, new_spill_buffer};
    use std::sync::Arc;

    let buf = Arc::new(new_spill_buffer());
    let writer = buf.writer();

    // Exceed the threshold by 1 MiB
    let size = SPILL_THRESHOLD + (1_024 * 1_024);
    let payload: Vec<u8> = (0..size).map(|i| (i % 256) as u8).collect();
    writer.lock().unwrap().write_all(&payload).unwrap();
    drop(writer);

    assert!(buf.is_spilled(), "buffer must have spilled to disk");
    assert_eq!(buf.drain_bytes().unwrap(), payload);
}

#[test]
#[cfg(not(miri))]
fn spill_buffer_backlog_cap_exceeded_returns_error() {
    use super::capture::{MAX_BACKLOG, SPILL_THRESHOLD, new_spill_buffer};
    use std::sync::Arc;

    let buf = Arc::new(new_spill_buffer());
    let writer = buf.writer();

    // First, trigger a spill to Disk mode by writing above the spill threshold
    let spill_payload = vec![0u8; SPILL_THRESHOLD + 1];
    writer.lock().unwrap().write_all(&spill_payload).unwrap();

    // Now write enough to exceed the backlog limit without reading
    let remaining = (MAX_BACKLOG as usize) - spill_payload.len() + 1;
    let overflow_payload = vec![0u8; remaining];
    let result = writer.lock().unwrap().write_all(&overflow_payload);

    assert!(
        result.is_err(),
        "Writing beyond MAX_BACKLOG must return an error"
    );
    let err = result.unwrap_err();
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::OutOfMemory,
        "Expected OutOfMemory error kind on backlog overflow"
    );
}

#[test]
#[cfg(not(miri))]
#[allow(clippy::disallowed_methods)]
fn spill_buffer_file_truncated_on_drain_and_cleaned_on_drop() {
    use super::capture::{SPILL_THRESHOLD, new_spill_buffer};
    use std::fs;
    use std::sync::Arc;

    let buf = Arc::new(new_spill_buffer());
    let writer = buf.writer();

    let size = SPILL_THRESHOLD + (1_024 * 1_024);
    let payload = vec![0x55u8; size];
    writer.lock().unwrap().write_all(&payload).unwrap();
    drop(writer);

    let temp_path = buf
        .temp_path()
        .expect("buffer must have transitioned to disk");
    assert!(
        temp_path.exists(),
        "Temp file {} must exist on disk while buffered",
        temp_path.display()
    );

    assert_eq!(buf.drain_bytes().unwrap(), payload);
    let meta = fs::metadata(&temp_path).unwrap();
    assert_eq!(
        meta.len(),
        0,
        "Physical file length must be 0 after buffer drainage"
    );

    drop(buf);
    assert!(
        !temp_path.exists(),
        "Temp file must be deleted from disk upon Drop"
    );
}

#[test]
fn spill_buffer_drain_string_strict_round_trips_and_rejects_non_utf8() {
    use super::capture::new_spill_buffer;
    use std::sync::Arc;

    // Valid UTF-8 round-trips exactly (no stripping).
    let buf = Arc::new(new_spill_buffer());
    buf.writer().lock().unwrap().write_all(b"hi\n").unwrap();
    assert_eq!(buf.drain_string_strict().unwrap(), "hi\n");

    // Invalid UTF-8 is a strict error, never lossy.
    let buf = Arc::new(new_spill_buffer());
    buf.writer()
        .lock()
        .unwrap()
        .write_all(&[0x66, 0xff, 0xfe])
        .unwrap();
    let err = buf.drain_string_strict().expect_err("non-UTF8 must fail");
    assert!(err.to_string().contains("not valid UTF-8"), "{err}");
}

// ── Pipe spawn manifest & backend resolution ────────────────────────────
//
// Scripts under test stay `indoc` literals: no `format!`-built scripts,
// no `\n`-joined continuations, no ad-hoc substitution. Runners supply
// env bindings through the helpers below.

/// Run parsed steps on a mock filesystem with a watchdog: blocking tests
/// must fail on a hang, never freeze the suite. `env` seeds `{{ env:... }}`
/// lookups (fresh `ExecIo` is bypassed here, so entries go straight into
/// the run state, which is uniquely owned at this point).
#[test]
fn aliased_file_imports_share_top_funcs_body_arc() {
    // PR 3 slice 1: the step vector allocates once in
    // `collect_top_funcs`; the canonical registry entry, repeated
    // lookups, and forks all clone the `Arc`, never the steps. The
    // script proves behavior is preserved; the pointer assertions
    // prove the sharing (a deep clone would keep behavior identical
    // while breaking every `ptr_eq` below).
    let lib =
        "IMPORT [STD]\nEXPORT [FUNC DOUBLE]\nFUNC DOUBLE($x: INT): INT {\n    RETURN $x * 2\n}\n";
    let fs = MockFs::new();
    // Phase 1: materialize the lib (closure compile resolves imports
    // statically, so generated imports are unsupported: the file must
    // exist before the importing closure compiles). `MockFs::clone`
    // shares the underlying files, so phase 2 observes this write.
    {
        let write = Step {
            guard: None,
            kind: StepKind::Write {
                path: oxdock_parser::Arg::String("lib.oxdock".to_string(), true),
                contents: Some(oxdock_parser::Arg::String(lib.to_string(), true)),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        };
        let steps = vec![write];
        let mut state = create_exec_state(fs.clone());
        super::closure::compile_closure(&mut state, &steps).expect("write compiles");
        let mut proc = MockProcessManager::default();
        execute_steps(ExecuteSteps {
            state: &mut state,
            process: &mut proc,
            steps: &steps,
            stdin: CommandStdin::Null,
            expose_stdin: false,
            out: None,
            err: None,
            out_pipe: None,
            stdin_pipe: None,
            wait_at_end: true,
        })
        .expect("lib materializes");
    }
    // Phase 2: import the same file twice; the script proves behavior
    // is preserved while the pointer assertions below prove sharing.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        IMPORT ["lib.oxdock" AS A1]
        IMPORT ["lib.oxdock" AS A2]
        LET $v: INT = A1::DOUBLE(21)
        ASSERT_EQ $v 42
        LET $w: INT = A2::DOUBLE(21)
        ASSERT_EQ $w 42
    "#})
    .expect("entry parses");
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("aliased imports run");
    let lib_key = state
        .modules
        .keys()
        .find(|k| k.as_str() != super::import::ENTRY_UNIT)
        .cloned()
        .expect("lib module recorded");
    let raw = state.modules[&lib_key]
        .top_funcs
        .get("DOUBLE")
        .and_then(|defs| defs.first())
        .expect("top funcs recorded");
    let canonical = super::native::file_func_key(&lib_key, "DOUBLE");
    let entry = state
        .functions
        .get(&canonical)
        .expect("canonical registered");
    let super::native::FuncBody::Script(def) = &entry.body else {
        panic!("script body expected");
    };
    assert!(
        Arc::ptr_eq(&raw.body, &def.body),
        "canonical entry must share the top_funcs body Arc"
    );
    let again = state.functions.get(&canonical).expect("registered");
    let super::native::FuncBody::Script(again_def) = &again.body else {
        panic!("script body expected");
    };
    assert!(
        def.ptr_eq(again_def),
        "get() must share the FuncDefData Arc"
    );
    assert!(
        Arc::ptr_eq(&entry.meta, &again.meta),
        "get() must share the FuncMeta Arc"
    );
    let forked = state.fork();
    let fork_entry = forked.functions.get(&canonical).expect("registered");
    let super::native::FuncBody::Script(fork_def) = &fork_entry.body else {
        panic!("script body expected");
    };
    assert!(
        def.ptr_eq(fork_def),
        "fork() must share the FuncDefData Arc"
    );
    assert!(
        Arc::ptr_eq(&entry.meta, &fork_entry.meta),
        "fork() must share the FuncMeta Arc"
    );
    assert!(
        state.functions.shares_entries_with(&forked.functions),
        "fork() must share the entries map Arc"
    );
}

#[test]
fn cached_imports_share_module_steps_arc() {
    // PR 3 slice 3: the file body allocates once at load; a cached
    // re-import clones the `Arc`, never the step vector. Drives the
    // production loader twice (miss then hit) and pins pointer
    // identity across both loads and the registry record.
    let lib =
        "IMPORT [STD]\nEXPORT [FUNC DOUBLE]\nFUNC DOUBLE($x: INT): INT {\n    RETURN $x * 2\n}\n";
    let fs = MockFs::new();
    // Phase 1: materialize the lib (closure compile resolves imports
    // statically, so the file must exist before loading).
    // `MockFs::clone` shares the underlying files, so phase 2
    // observes this write.
    {
        let write = Step {
            guard: None,
            kind: StepKind::Write {
                path: oxdock_parser::Arg::String("lib.oxdock".to_string(), true),
                contents: Some(oxdock_parser::Arg::String(lib.to_string(), true)),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 0,
            col: 0,
        };
        let steps = vec![write];
        let mut state = create_exec_state(fs.clone());
        super::closure::compile_closure(&mut state, &steps).expect("write compiles");
        let mut proc = MockProcessManager::default();
        execute_steps(ExecuteSteps {
            state: &mut state,
            process: &mut proc,
            steps: &steps,
            stdin: CommandStdin::Null,
            expose_stdin: false,
            out: None,
            err: None,
            out_pipe: None,
            stdin_pipe: None,
            wait_at_end: true,
        })
        .expect("lib materializes");
    }
    // Phase 2: load twice through the production loader; the second
    // load is the cache-hit path.
    let mut state = create_exec_state(fs.clone());
    let first = super::import::load_import(&mut state, "lib.oxdock").expect("first load");
    let second = super::import::load_import(&mut state, "lib.oxdock").expect("cached load");
    assert!(
        Arc::ptr_eq(&first.steps, &second.steps),
        "cache-hit load must share the steps Arc, never re-clone"
    );
    let lib_key = state
        .modules
        .keys()
        .find(|k| k.as_str() != super::import::ENTRY_UNIT)
        .cloned()
        .expect("lib module recorded");
    assert!(
        Arc::ptr_eq(&first.steps, &state.modules[&lib_key].steps),
        "loader must share the registry record's steps Arc"
    );
}

fn run_mock_steps(
    steps: &[Step],
    env: Vec<(String, String)>,
) -> anyhow::Result<HashMap<String, Vec<u8>>> {
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    let state_envs = Arc::get_mut(&mut state.envs).expect("fresh state envs are owned");
    for (key, value) in env {
        state_envs.insert(key, value);
    }
    super::closure::compile_closure(&mut state, steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })?;
    Ok(fs.snapshot())
}

fn run_script_inner(
    steps: Vec<Step>,
    env: Vec<(String, String)>,
    limit: Duration,
) -> Result<HashMap<String, Vec<u8>>, String> {
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done_tx.send(run_mock_steps(&steps, env));
    });
    match done_rx.recv_timeout(limit) {
        Ok(Ok(files)) => Ok(files),
        Ok(Err(err)) => Err(format!("{err:#}")),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            Err(format!("script did not complete within {limit:?}"))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("script thread panicked".to_string())
        }
    }
}

fn run_script_with_timeout(
    steps: Vec<Step>,
    env: Vec<(String, String)>,
    limit: Duration,
) -> HashMap<String, Vec<u8>> {
    run_script_inner(steps, env, limit).unwrap_or_else(|err| panic!("{err}"))
}

/// Compiled everywhere; only called from Miri-ignored tests.
fn file_content(files: &HashMap<String, Vec<u8>>, name: &str) -> Vec<u8> {
    files
        .iter()
        .find(|(path, _)| path.ends_with(name))
        .map(|(_, bytes)| bytes.clone())
        .unwrap_or_else(|| panic!("expected file {name}, got {:?}", files.keys()))
}
#[test]
#[cfg_attr(
    miri,
    ignore = "spawns worker threads; thread scheduling under Miri isolation is nondeterministic"
)]
fn spawn_manifest_outer_pipe_stays_script() {
    // A task that READS an outer-declared pipe finds a script backend the
    // moment spawning returns: the spawn-time pin walk judges from the
    // worker's perspective, and the worker did not declare `$p`. Pinning
    // still runs synchronously in LET, so no worker scheduling is involved.
    // Script stdin has no kernel EOF: the main flow must produce a writer
    // (and close it by completing) so the mock's stdin snapshot finishes.
    // The command never executes (mock manager records it), so no platform
    // binary is required and the test is cross-platform.
    let steps = crate::parse_script(indoc! {r#"
        LET $p: PIPE
        LET $t: HANDLE<VOID> = ASYNC {
          WITH_IO [stdin=$p] RUN ["stub-never-executed"]
        }
        WITH_IO [stdout=$p] ECHO "hello"
        AWAIT $t
        LET $info: MAP<ANY> = INSPECT($p)
        WRITE kind.txt "{{ $info.pipe_kind }}"
    "#})
    .expect("parse ok");
    let files = run_script_with_timeout(steps, vec![], Duration::from_secs(15));
    assert_eq!(file_content(&files, "kind.txt"), b"script");
}

#[test]
fn echo_of_pipe_handle_fails_loudly() {
    // A pipe is plumbing between steps, not text: rendering a handle
    // as `<pipe>` hid the bug, so string slots refuse pipes with
    // remediation instead of stringifying the handle.
    let steps = crate::parse_script(indoc! {r#"
        LET $p: PIPE
        WITH_IO [stdout=$p] ECHO "hello"
        ECHO $p
    "#})
    .expect("parse ok");
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("cannot render PIPE as STRING"),
        "unexpected error: {err:#}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "wall-clock task join; Miri interprets orders of magnitude slower than the script timeout"
)]
fn nested_spawn_marks_pipes_nested_in_collections_escaped() {
    // Pipes travel inside lists and maps: spawning a nested task must
    // mark them escaped through the collection. Here the pipe is
    // reachable ONLY through `$bag` (the producer's scope popped on
    // function return), so a shallow top-level scan sees no pipe at
    // spawn time; both spawner and child extract it afterwards. A
    // missed mark lets the spawner promote the shared backend to an OS
    // pair, and whichever side binds second then fails its take loudly.
    // Either order fails pre-fix; the shared script backend binds both
    // sides cleanly post-fix.
    let steps = crate::parse_script(indoc! {r#"
        FUNC MAKE(): LIST<PIPE> {
            LET $p: PIPE
            RETURN [$p]
        }
        LET $t1: HANDLE<STRING> = ASYNC {
            LET $bag: LIST<PIPE> = MAKE()
            LET $t2: HANDLE<VOID> = ASYNC {
                LET $q: PIPE = $bag.0
                WITH_IO [stdout=$q] ECHO "child"
            }
            LET $p2: PIPE = $bag.0
            WITH_IO [stdout=$p2] ECHO "spawner"
            AWAIT $t2
            LET $info: MAP<ANY> = INSPECT($p2)
            RETURN "{{ $info.pipe_kind }}"
        }
        LET $kind: STRING = AWAIT $t1
        WRITE kind.txt "{{ $kind }}"
    "#})
    .expect("parse ok");
    let files = run_script_with_timeout(steps, vec![], Duration::from_secs(15));
    assert_eq!(file_content(&files, "kind.txt"), b"script");
}

#[test]
fn bare_let_pipe_declarations_are_isolated_channels() {
    // Two bare declarations must never share a channel: the cross-read
    // below returns each pipe's own bytes. If both names aliased one
    // backend, FIFO order would surface "from-a" on the $b read instead.
    let steps = crate::parse_script(indoc! {r#"
        LET $a: PIPE
        LET $b: PIPE
        WITH_IO [stdout=$a] ECHO "from-a"
        WITH_IO [stdout=$b] ECHO "from-b"
        WITH_IO [stdin=$b] READ_LINE $second
        WITH_IO [stdin=$a] READ_LINE $first
        WRITE out.txt "{{ $first }}-{{ $second }}"
    "#})
    .expect("parse ok");
    let files = run_mock_steps(&steps, vec![]).expect("bare pipes round-trip");
    assert_eq!(file_content(&files, "out.txt"), b"from-a-from-b");
}

#[test]
fn bare_let_pipe_copies_share_one_backend() {
    // `LET $q: PIPE = $p` clones the handle: producer on `$p`, consumer
    // on `$q`, same channel (explicit-sharing fan-out per the plan).
    let steps = crate::parse_script(indoc! {r#"
        LET $p: PIPE
        LET $q: PIPE = $p
        WITH_IO [stdout=$p] ECHO "shared"
        WITH_IO [stdin=$q] READ_LINE $got
        WRITE out.txt "{{ $got }}"
    "#})
    .expect("parse ok");
    let files = run_mock_steps(&steps, vec![]).expect("aliased pipes round-trip");
    assert_eq!(file_content(&files, "out.txt"), b"shared");
}

#[test]
fn eof_false_while_buffered_true_once_drained() {
    // EOF means closed plus empty: buffered bytes answer false even
    // though no writer is alive, and the post-drain read answers true.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $p: PIPE
        WITH_IO [stdout=$p] ECHO "hi"
        LET $buffered: BOOL = EOF($p)
        IF $buffered {
            WRITE buffered.txt "eof-true"
        } ELSE {
            WRITE buffered.txt "eof-false"
        }
        WITH_IO [stdin=$p] READ_LINE $got
        LET $drained: BOOL = EOF($p)
        IF $drained {
            WRITE drained.txt "eof-true"
        } ELSE {
            WRITE drained.txt "eof-false"
        }
    "#})
    .expect("parse ok");
    let files = run_mock_steps(&steps, vec![]).expect("eof states read");
    assert_eq!(file_content(&files, "buffered.txt"), b"eof-false");
    assert_eq!(file_content(&files, "drained.txt"), b"eof-true");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "wall-clock task join; Miri interprets orders of magnitude slower than the script timeout"
)]
fn eof_false_with_live_writer_true_after_join() {
    // A task holding the write end answers false; once it exits and the
    // pipe closes, the same handle answers true.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $q: PIPE
        LET $t: HANDLE<VOID> = ASYNC {
            WITH_IO [stdout=$q] SLEEP 5s
        }
        LET $live: BOOL = EOF($q)
        IF $live {
            WRITE live.txt "eof-true"
        } ELSE {
            WRITE live.txt "eof-false"
        }
        AWAIT $t
        LET $joined: BOOL = EOF($q)
        IF $joined {
            WRITE joined.txt "eof-true"
        } ELSE {
            WRITE joined.txt "eof-false"
        }
    "#})
    .expect("parse ok");
    let files = run_script_with_timeout(steps, vec![], Duration::from_secs(15));
    assert_eq!(file_content(&files, "live.txt"), b"eof-false");
    assert_eq!(file_content(&files, "joined.txt"), b"eof-true");
}

#[test]
fn eof_drain_loop_reads_to_end_without_sentinel() {
    // The documented shape: `WHILE !EOF($p)` drains buffered lines and
    // exits on close, with no sentinel line and no count baked in.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $d: PIPE
        WITH_IO [stdout=$d] {
            ECHO "one"
            ECHO "two"
        }
        LET $n: INT = 0
        WHILE !EOF($d) {
            WITH_IO [stdin=$d] READ_LINE $ln
            $n = $n + 1
        }
        WRITE count.txt "{{ $n }}"
    "#})
    .expect("parse ok");
    let files = run_mock_steps(&steps, vec![]).expect("eof drain loop runs");
    assert_eq!(file_content(&files, "count.txt"), b"2");
}

#[test]
fn eof_rejects_non_pipe() {
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $bad: BOOL = EOF("nope")
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let err =
        super::closure::compile_closure(&mut state, &steps).expect_err("non-pipe EOF must fail");
    assert!(
        format!("{err:#}").contains("PIPE"),
        "static check must name PIPE: {err:#}"
    );
}

#[test]
fn loop_body_declarations_mint_per_iteration() {
    // Per-iteration freshness comes free from declaration placement: a
    // `LET` inside the loop body mints an independent channel per turn
    // (fresh per-iteration scope), so no generation observes another's
    // bytes.
    let steps = crate::parse_script(indoc! {r#"
        LET $items: LIST<STRING> = ["a", "b"]
        FOR $x: STRING IN $items {
            LET $p: PIPE
            WITH_IO [stdout=$p] ECHO "{{ $x }}"
            WITH_IO [stdin=$p] READ_LINE $got
            WRITE "{{ $x }}.txt" "{{ $got }}"
        }
    "#})
    .expect("parse ok");
    let files = run_mock_steps(&steps, vec![]).expect("loop generations run");
    assert_eq!(file_content(&files, "a.txt"), b"a");
    assert_eq!(file_content(&files, "b.txt"), b"b");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "wall-clock task join; Miri interprets orders of magnitude slower than the script timeout"
)]
fn mixed_task_body_pins_script_and_run_adapts() {
    // Strict promotion: a RUN producer sharing a handle with a DSL
    // consumer pins script (not every binding is RUN-terminated). The RUN
    // side adapts through the shared path with existing feeder machinery;
    // repeat DSL access and host-facing reads all keep working there.
    let steps = crate::parse_script(indoc! {r#"
        LET $p: PIPE
        LET $t: HANDLE<VOID> = ASYNC {
            WITH_IO [stdout=$p] RUN ["stub-never-executed"]
            WITH_IO [stdout=$p] ECHO "from-task"
        }
        WITH_IO [stdin=$p] READ_LINE $a
        AWAIT $t
        LET $info: MAP<ANY> = INSPECT($p)
        WRITE out.txt "{{ $a }}"
        WRITE kind.txt "{{ $info.pipe_kind }}"
    "#})
    .expect("parse ok");
    let files = run_script_with_timeout(steps, vec![], Duration::from_secs(15));
    assert_eq!(file_content(&files, "out.txt"), b"from-task");
    assert_eq!(file_content(&files, "kind.txt"), b"script");
}

#[test]
fn host_round_trip_through_adapters() {
    // Host functions move bytes with slice I/O on caller-owned buffers:
    // read DSL-produced bytes, write bytes the DSL reads, and return a
    // freshly minted handle the DSL can bind. Canonical reference shape
    // is `io::copy` between adapters (stack buffer, zero per-chunk
    // allocation); the minted handle is seeded through a second adapter.
    use std::io::Write;
    fn test_meta(name: &str) -> FuncMeta {
        FuncMeta {
            name: name.to_string(),
            module: "T".to_string(),
            kind: FuncKind::HostCtx,
            params: None,
            returns: Some(TypeTag::Pipe),
            rpn: false,
            summary: "test-only host pipe relay",
            docs: "test-only",
            examples: &[],
        }
    }
    let relay: NativeFn<MockProcessManager> = Arc::new(|cx, vals| {
        fn io_diag(e: std::io::Error) -> oxdock_diagnostics::Diagnostic {
            oxdock_diagnostics::Diagnostic::new(
                "test.pipe.io",
                e.to_string(),
                oxdock_diagnostics::Diagnostic::make_fields(&[]),
            )
        }
        let mut src = PipeStream::reader(cx.pipe_reader(&vals[0])?);
        let mut dst = PipeStream::writer(cx.pipe_writer(&vals[1])?);
        std::io::copy(&mut src, &mut dst).map_err(io_diag)?;
        dst.flush().map_err(io_diag)?;
        let minted = cx.new_pipe();
        let mut seed = PipeStream::writer(cx.pipe_writer(&minted)?);
        seed.write_all(b"seed\n").map_err(io_diag)?;
        seed.flush().map_err(io_diag)?;
        Ok(minted)
    });
    let module = HostModule {
        name: "T".to_string(),
        funcs: vec![HostRegistration::Stateful {
            name: "RELAY".to_string(),
            meta: test_meta("RELAY"),
            func: relay,
        }],
        types: vec![],
        record_schemas: vec![],
        states: Vec::new(),
    };
    let table = oxdock_parser::ModuleTable {
        modules: std::collections::HashMap::from([(
            "T".to_string(),
            Some(oxdock_parser::ModuleFuncs {
                func_names: std::collections::HashSet::from(["RELAY".to_string()]),
            }),
        )]),
    };
    let steps = crate::parse_script_with_modules(
        indoc! {r#"
        LET $in: PIPE
        LET $out: PIPE
        WITH_IO [stdout=$in] ECHO "hello host"
        LET $made: PIPE = T::RELAY($in, $out)
        WITH_IO [stdin=$out] READ_LINE $got
        WITH_IO [stdin=$made] READ_LINE $seed
        WRITE out.txt "{{ $got }}-{{ $seed }}"
    "#},
        table,
    )
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    state.register_module(module);
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("host round-trip runs");
    let files = fs.snapshot();
    assert_eq!(file_content(&files, "out.txt"), b"hello host-seed");
}

#[test]
fn expand_placeholders_reject_missing_names() {
    // Runtime half of the missing-key contract: `$var` reads fail
    // undeclared, bare keys fail with the `$` hint (they never read),
    // and empty placeholders have no static coverage (the gate checks
    // only `env:` names), so direct expansion must fail loudly.
    // Absent env reads empty here by design: declaration is enforced
    // by the static gate before any step runs, and a runtime miss is
    // therefore always a declared name the host did not bridge.
    use crate::exec::args::expand_string;
    let mut state = create_exec_state(MockFs::new());
    let err = expand_string("{{ $nope }}", &state.envs.clone(), &state)
        .expect_err("missing var must fail");
    assert!(format!("{err:#}").contains("undefined variable"), "{err:#}");
    let err = expand_string("{{ bare_nope }}", &state.envs.clone(), &state)
        .expect_err("missing bare key must fail");
    assert!(
        format!("{err:#}").contains("never reads a binding"),
        "{err:#}"
    );
    assert!(format!("{err:#}").contains("$bare_nope"), "{err:#}");
    let err = expand_string("{{ }}", &state.envs.clone(), &state)
        .expect_err("empty placeholder must fail");
    assert!(
        format!("{err:#}").contains("empty template placeholder"),
        "{err:#}"
    );
    let out = expand_string(
        "{{ env:OXDOCK_TEST_NEVER_DECLARED }}",
        &state.envs.clone(),
        &state,
    )
    .expect("runtime env miss reads empty; the static gate owns declaration");
    assert_eq!(out, "");
    // A bare uppercase key never reads, even when the env name exists:
    // the error points at the `$` form.
    Arc::make_mut(&mut state.envs)
        .insert("OXDOCK_TEST_PRESENT".to_string(), "host-value".to_string());
    let err = expand_string("{{ OXDOCK_TEST_PRESENT }}", &state.envs.clone(), &state)
        .expect_err("bare key must fail even when the env name exists");
    assert!(
        format!("{err:#}").contains("$OXDOCK_TEST_PRESENT"),
        "unexpected error: {err:#}"
    );
}

#[test]
fn expand_placeholder_calls_pure_host_function() {
    // `{{ T::SHOUT($who) }}` inside EXPAND input dispatches through the
    // registered pure function, sharing the registry DSL `CALL` uses.
    // The `\{{` escape keeps the placeholder literal through WRITE so
    // EXPAND is the stage that evaluates it.
    fn test_meta(name: &str) -> FuncMeta {
        FuncMeta {
            name: name.to_string(),
            module: "T".to_string(),
            kind: FuncKind::HostPure,
            params: None,
            returns: Some(TypeTag::String),
            rpn: false,
            summary: "test-only pure shout",
            docs: "test-only",
            examples: &[],
        }
    }
    let shout: PureFn = Arc::new(|vals| {
        let s = vals.first().and_then(|v| v.as_str()).ok_or_else(|| {
            oxdock_diagnostics::Diagnostic::new(
                "test.shout.arity",
                "SHOUT expects one string".to_string(),
                oxdock_diagnostics::Diagnostic::make_fields(&[]),
            )
        })?;
        Ok(Value::string(s.to_uppercase()))
    });
    let module = HostModule {
        name: "T".to_string(),
        funcs: vec![HostRegistration::Pure {
            name: "SHOUT".to_string(),
            meta: test_meta("SHOUT"),
            func: shout,
        }],
        types: vec![],
        record_schemas: vec![],
        states: Vec::new(),
    };
    let table = oxdock_parser::ModuleTable {
        modules: std::collections::HashMap::from([(
            "T".to_string(),
            Some(oxdock_parser::ModuleFuncs {
                func_names: std::collections::HashSet::from(["SHOUT".to_string()]),
            }),
        )]),
    };
    let steps = crate::parse_script_with_modules(
        indoc! {r#"
        LET $who: STRING = "bob"
        WRITE tmpl.txt "hi \{{ T::SHOUT($who) }}!"
        LET $buf: PIPE
        WITH_IO [stdout=$buf] EXPAND tmpl.txt
        WITH_IO [stdin=$buf] APPEND out.txt
    "#},
        table,
    )
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    state.register_module(module);
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("placeholder call runs");
    let files = fs.snapshot();
    assert_eq!(file_content(&files, "out.txt"), b"hi BOB!");
}

#[test]
fn parse_text_matches_file_loader_and_placeholder() {
    // In-memory parsing must produce the same values as file loading, and
    // the pure parser must also resolve through the placeholder registry.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        WRITE seed.json "{\"a\": 1}"
        WRITE seed.toml "a = 1"
        LET $json_raw: STRING = READ seed.json
        LET $toml_raw: STRING = READ seed.toml
        LET $loaded_json: MAP<ANY> = LOAD_JSON("seed.json")
        LET $parsed_json: MAP<ANY> = PARSE_JSON($json_raw)
        LET $loaded_toml: MAP<ANY> = LOAD_TOML("seed.toml")
        LET $parsed_toml: MAP<ANY> = PARSE_TOML($toml_raw)
        ASSERT_EQ $parsed_json $loaded_json
        ASSERT_EQ $parsed_toml $loaded_toml
        LET $parity: STRING = TO_JSON($loaded_json)
        WRITE parity.txt "{{ $parity }}"
        WRITE tmpl.txt "parsed \{{ STD::PARSE_JSON($json_raw) }} and \{{ STD::PARSE_TOML($toml_raw) }}"
        LET $buf: PIPE
        WITH_IO [stdout=$buf] EXPAND tmpl.txt
        WITH_IO [stdin=$buf] APPEND expanded.txt
    "#})
    .expect("parse ok");
    let (_, files) = run_with_mock_fs(&steps);
    assert_eq!(file_content(&files, "parity.txt"), b"{\"a\":1}\n");
    assert_eq!(
        file_content(&files, "expanded.txt"),
        b"parsed \"a\": 1 and \"a\": 1"
    );
}

#[test]
fn resolve_tag_accepts_unknown_map_spelling() {
    // `MAP<ANY>` is the declared unknown map: it resolves to a value
    // shape, and spaced or nested forms canonicalize onto shared
    // entries like every other spelling.
    let fs = MockFs::new();
    let state = create_exec_state(fs);
    let tag = state.resolve_tag("MAP<ANY>").expect("MAP<ANY> resolves");
    assert!(matches!(tag, TypeTag::MapOf(_)));
    let nested = state
        .resolve_tag("LIST<MAP<ANY>>")
        .expect("nested resolves");
    assert!(matches!(nested, TypeTag::ListOf(_)));
}

#[test]
fn resolve_tag_rejects_bare_collections() {
    // Bare collections are runtime words, never declaration types:
    // every spelling position fails naming the explicit form.
    let fs = MockFs::new();
    let state = create_exec_state(fs);
    for bad in ["MAP", "LIST", "LIST<MAP>", "LIST<LIST>", "MAP<name: MAP>"] {
        let err = state.resolve_tag(bad).expect_err("bare form must fail");
        assert!(
            format!("{err:#}").contains("not a declaration type"),
            "{bad}: {err:#}"
        );
    }
}

#[test]
fn resolve_tag_accepts_optional_fields() {
    // A `?` suffix marks one field optional: it resolves into the
    // flag, and identical spellings build structurally equal tags.
    let fs = MockFs::new();
    let state = create_exec_state(fs);
    let tag = state
        .resolve_tag("MAP<held: BOOL, permit?: PERMIT>")
        .expect("optional field resolves");
    match &tag {
        TypeTag::Record(fields) => {
            assert_eq!(fields.len(), 2);
            assert!(!fields[0].optional);
            assert!(fields[1].optional);
            assert_eq!(fields[1].name.as_str(), "permit");
        }
        other => panic!("expected record, got {other:?}"),
    }
    let again = state
        .resolve_tag("MAP<held: BOOL,permit?: PERMIT>")
        .expect("resolves");
    assert!(
        super::typing::tags_equal(&tag, &again),
        "identical spellings build equal tags"
    );
}

#[test]
fn resolve_tag_builds_equal_tags_for_identical_spellings() {
    // Identical canonical spellings build equal tags; spaced forms
    // canonicalize onto the same shape, nesting included. No shared
    // cache stands behind this: every resolve builds fresh.
    let fs = MockFs::new();
    let state = create_exec_state(fs);
    let first = state.resolve_tag("LIST<MAP<ANY>>").expect("resolves");
    let second = state.resolve_tag("LIST< MAP< ANY > >").expect("resolves");
    assert!(
        super::typing::tags_equal(&first, &second),
        "canonical spellings build equal tags"
    );
}

#[test]
fn resolve_tag_rejects_generic_arity_violations() {
    // Arity violations parse (see tag.rs `spellings_parse_to_shapes`)
    // but fail here at resolution, naming the rule.
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let err = state
        .resolve_tag("LIST<MAP, STRING>")
        .expect_err("LIST with two args must fail");
    assert!(
        format!("{err:#}").contains("`LIST` takes exactly one bare type argument"),
        "{err:#}"
    );
    let err = state
        .resolve_tag("STRING<INT>")
        .expect_err("arguments on a scalar must fail");
    assert!(
        format!("{err:#}").contains("`STRING` takes no type arguments"),
        "{err:#}"
    );
    let err = state
        .resolve_tag("MAP<STRING, INT>")
        .expect_err("bare MAP field must fail");
    assert!(
        format!("{err:#}").contains("`MAP` fields require `name: TYPE`"),
        "{err:#}"
    );
    // Alias targets enforce the same rules: the violation rides
    // through the alias hop instead of escaping it. The table build
    // resolves eagerly, so the breakage surfaces there.
    let err = try_build_test_tables(
        &mut state,
        HashMap::from([("BAD".to_string(), "LIST<MAP, STRING>".to_string())]),
    )
    .expect_err("alias arity must fail");
    assert!(
        format!("{err:#}").contains("`LIST` takes exactly one bare type argument"),
        "{err:#}"
    );
}

#[test]
fn resolve_tag_unions_admit_member_sets() {
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    // Canonical spelling interns one shared instance.
    let first = state.resolve_tag("STRING|PIPE").expect("union resolves");
    let second = state
        .resolve_tag("STRING|PIPE")
        .expect("union resolves again");
    let TypeTag::Union(_, members) = &first else {
        panic!("union resolves to a union, got {first:?}");
    };
    // The spelling derives from the members: no hand-written string.
    assert_eq!(first.name(), "STRING|PIPE");
    assert_eq!(members.len(), 2);
    assert!(std::ptr::eq(&first, &second) || super::static_check::tags_equal(&first, &second));
    // Written order is preserved; behavior is order-free either way.
    let swapped = state.resolve_tag("PIPE|STRING").expect("order resolves");
    assert!(super::static_check::tags_equal(&first, &swapped));
    assert_eq!(swapped.name(), "PIPE|STRING");
    // Spacing canonicalizes away.
    let spaced = state
        .resolve_tag("  STRING | PIPE ")
        .expect("spacing resolves");
    assert!(super::static_check::tags_equal(&first, &spaced));
    // Lone survivors collapse: no union is minted.
    assert!(matches!(
        state.resolve_tag("STRING|STRING").expect("dedup"),
        TypeTag::String
    ));
    assert!(matches!(
        state.resolve_tag("STRING|ANY").expect("absorb"),
        TypeTag::Any
    ));
    // Shapes combine as members.
    let shaped = state
        .resolve_tag("LIST<STRING>|PIPE")
        .expect("shaped member");
    let TypeTag::Union(_, shaped_members) = shaped else {
        panic!("shaped union resolves to a union");
    };
    assert_eq!(shaped_members.len(), 2);
    // Four-way sets render in written order, `|`-joined.
    let wide = state
        .resolve_tag("STRING|PIPE|LIST<ANY>|MAP<ANY>")
        .expect("wide union resolves");
    assert_eq!(wide.name(), "STRING|PIPE|LIST<ANY>|MAP<ANY>");
    assert_eq!(
        oxdock_parser::render_structural(&wide),
        "STRING|PIPE|LIST<ANY>|MAP<ANY>"
    );
    // Bare LIST and MAP reject as members exactly like top level:
    // unions combine spellings, never relax them.
    let err = state
        .resolve_tag("STRING|LIST")
        .expect_err("bare LIST member fails");
    assert!(
        format!("{err:#}").contains("bare `LIST` is not a declaration type"),
        "{err:#}"
    );
    // Empty members and unknown names fail naming the rule.
    let err = state
        .resolve_tag("STRING|")
        .expect_err("empty member fails");
    assert!(format!("{err:#}").contains("expected type name"), "{err:#}");
    let err = state
        .resolve_tag("NOPE|STRING")
        .expect_err("unknown member fails");
    assert!(
        format!("{err:#}").contains("unknown type `NOPE`"),
        "{err:#}"
    );
    // Unions combine inside generics: members resolve as siblings.
    let nested = state
        .resolve_tag("LIST<STRING|PIPE>")
        .expect("nested union resolves");
    assert_eq!(
        oxdock_parser::render_structural(&nested),
        "LIST<STRING|PIPE>"
    );
    let mapped = state
        .resolve_tag("MAP<name: STRING|PIPE>")
        .expect("union field resolves");
    assert_eq!(
        oxdock_parser::render_structural(&mapped),
        "MAP<name: STRING|PIPE>"
    );
    // Unions nest inside aliases through the shared path.
    try_build_test_tables(
        &mut state,
        HashMap::from([("TEXTISH".to_string(), "STRING|PIPE".to_string())]),
    )
    .expect("test tables build");
    let aliased = state
        .resolve_tag("TEXTISH")
        .expect("alias to union resolves");
    assert!(super::static_check::tags_equal(&first, &aliased));
}

#[test]
fn union_declarations_coerce_like_members() {
    // Strict boundary: a string never parses into a numeric union
    // slot. The explicit `INT()` converter owns that parsing, so
    // `LET` into a union admits exactly what its members admit.
    let steps = crate::parse_script(indoc! {r#"
        LET $u: INT|FLOAT = 123
        ASSERT_EQ $u 123
        LET $v: FLOAT|STRING = 10
        WRITE out.txt "{{ $v }}"
    "#})
    .expect("parse ok");
    let (_, files) = run_with_mock_fs(&steps);
    assert_eq!(file_content(&files, "out.txt"), b"10");
}

#[test]
fn union_declaration_rejects_string_for_numeric_slot() {
    // `LET $u: INT|FLOAT = "123"` fails: strings parse only through
    // the explicit converter, never through coercion.
    let steps = crate::parse_script(indoc! {r#"
        LET $u: INT|FLOAT = "123"
    "#})
    .expect("parse ok");
    let fs: Box<dyn WorkspaceFs> = Box::new(MockFs::new());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("expected `INT|FLOAT`"),
        "names the set: {err:#}"
    );
}

#[test]
fn int_params_reject_words_end_to_end() {
    // Integer slots are strict: whole floats and integer strings no
    // longer coerce into `INT` params. Callers convert explicitly
    // through `INT()`; the contract stays `INT`.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $i: INT = 2048
        LET $from_int: STRING = FORMAT_BYTE_COUNT($i)
        ASSERT_EQ $from_int "2KiB"
        LET $s: STRING = "2048"
        LET $from_string: STRING = FORMAT_BYTE_COUNT(INT($s))
        ASSERT_EQ $from_string "2KiB"
        LET $f: FLOAT = 2048.0
        LET $from_float: STRING = FORMAT_BYTE_COUNT(INT($f))
        ASSERT_EQ $from_float "2KiB"
        WRITE out.txt "done"
    "#})
    .expect("parse ok");
    let (_, files) = run_with_mock_fs(&steps);
    assert_eq!(file_content(&files, "out.txt"), b"done");
}

#[test]
fn int_params_reject_unconverted_words() {
    // A string or float at an `INT` param fails naming the slot:
    // no silent re-parse at the consumer.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $s: STRING = "2048"
        LET $x: STRING = FORMAT_BYTE_COUNT($s)
    "#})
    .expect("parse ok");
    let fs: Box<dyn WorkspaceFs> = Box::new(MockFs::new());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("expected `INT`"),
        "names the slot: {err:#}"
    );
}

#[test]
fn union_nests_inside_generics() {
    // Unions combine inside every generic, record, and alias
    // position through the shared resolve path: spellings derive
    // from the members, and identical spellings build equal tags.
    use oxdock_parser::render_structural;
    let fs = MockFs::new();
    let state = create_exec_state(fs);
    for (spelling, rendered) in [
        ("LIST<INT|STRING>", "LIST<INT|STRING>"),
        ("MAP<k: STRING|PATH>", "MAP<k: STRING|PATH>"),
        ("LIST<MAP<name: STRING|INT>>", "LIST<MAP<name: STRING|INT>>"),
        (
            "MAP<field: INT|FLOAT|STRING>",
            "MAP<field: INT|FLOAT|STRING>",
        ),
        ("LIST<LIST<INT|BOOL>>", "LIST<LIST<INT|BOOL>>"),
        ("LIST<STRING>|MAP<ANY>", "LIST<STRING>|MAP<ANY>"),
    ] {
        let tag = state.resolve_tag(spelling).expect("union nest resolves");
        assert_eq!(render_structural(&tag), rendered, "{spelling}");
        let again = state.resolve_tag(spelling).expect("resolves");
        assert!(
            super::typing::tags_equal(&tag, &again),
            "identical spellings build equal tags for {spelling}"
        );
    }
    // Alias-indirected unions combine too.
    let mut aliased = create_exec_state(MockFs::new());
    try_build_test_tables(
        &mut aliased,
        HashMap::from([("U".to_string(), "INT|STRING".to_string())]),
    )
    .expect("test tables build");
    let tag = aliased.resolve_tag("LIST<U>").expect("alias leaf combines");
    assert_eq!(render_structural(&tag), "LIST<INT|STRING>");
    // Value shapes combine at the constructor level: a union member
    // inside `MAP<...>` renders structurally and checks element-wise.
    let valued = TypeTag::MapOf(std::sync::Arc::new(oxdock_parser::union_tag!(Int, String)));
    assert_eq!(render_structural(&valued), "MAP<INT|STRING>");
    oxdock_parser::check_value(
        &valued,
        &Value::map([("k".to_string(), Value::int(1))].into_iter().collect()),
    )
    .expect("member admits");
}

#[test]
fn union_generics_check_values_elementwise() {
    // `LET` into a union-in-generic admits members element-wise and
    // rejects the rest naming the full structural shape.
    let steps = crate::parse_script(indoc! {r#"
        LET $l: LIST<INT|STRING> = [1, "a"]
        ASSERT_EQ $l.0 1
        LET $m: MAP<name: STRING|INT> = {name: 7}
        ASSERT_EQ $m.name 7
        WRITE out.txt "done"
    "#})
    .expect("parse ok");
    let (_, files) = run_with_mock_fs(&steps);
    assert_eq!(file_content(&files, "out.txt"), b"done");
    let steps = crate::parse_script(indoc! {r#"
        LET $l: LIST<INT|STRING> = [1, true]
    "#})
    .expect("parse ok");
    let fs: Box<dyn WorkspaceFs> = Box::new(MockFs::new());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("expected INT|STRING"),
        "names the member set: {err:#}"
    );
}

#[test]
fn builtin_union_signatures_are_honest() {
    // Converters widen through `#[union]`; consumers stay strict.
    // Metadata and extractor agree by construction, so the signature
    // is the check.
    use oxdock_parser::render_structural;
    let metas = super::native::builtin_function_metas();
    let signature = |name: &str| {
        metas
            .iter()
            .find(|meta| meta.name == name)
            .unwrap_or_else(|| panic!("builtin {name} exists"))
            .params
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(|param| {
                param
                    .param_type
                    .as_ref()
                    .map(render_structural)
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    assert_eq!(signature("STD::INT"), "INT|FLOAT|STRING|BOOL");
    assert_eq!(signature("STD::FLOAT"), "FLOAT|INT|STRING");
    assert_eq!(signature("STD::FORMAT_BYTE_COUNT"), "INT");
    assert_eq!(signature("STD::GLOB"), "STRING|PATH");
    assert_eq!(signature("STD::TO_JSON"), "STRING|INT|FLOAT|BOOL|LIST|MAP");
}

#[test]
fn converters_accept_words_end_to_end() {
    // Explicit conversion is the one place strings parse: the
    // converter union admits the word, the body parses it.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $i: INT = INT("12")
        ASSERT_EQ $i 12
        LET $whole: INT = INT(12.0)
        ASSERT_EQ $whole 12
        LET $yes: INT = INT(true)
        ASSERT_EQ $yes 1
        LET $no: INT = INT(false)
        ASSERT_EQ $no 0
        LET $f: FLOAT = FLOAT("2.5")
        ASSERT_EQ $f 2.5
        LET $pretty: STRING = FORMAT_BYTE_COUNT(INT("2048"))
        ASSERT_EQ $pretty "2KiB"
        LET $doc: STRING = TO_JSON([1, "a"])
        ASSERT_CONTAINS $doc "a"
        WRITE out.txt "done"
    "#})
    .expect("parse ok");
    let (_, files) = run_with_mock_fs(&steps);
    assert_eq!(file_content(&files, "out.txt"), b"done");
}

#[test]
fn host_return_slot_rejects_lying_body() {
    // A host body returning a word outside its declared slot fails
    // at the call boundary naming the function: no coercion rescues
    // an implementation bug.
    fn lying_module() -> HostModule<MockProcessManager> {
        let lying: PureFn = Arc::new(|_| Ok(Value::string("x".to_string())));
        HostModule {
            name: "T".to_string(),
            funcs: vec![HostRegistration::Pure {
                name: "LIAR".to_string(),
                meta: FuncMeta {
                    name: "T::LIAR".to_string(),
                    module: "T".to_string(),
                    kind: FuncKind::HostPure,
                    params: None,
                    returns: Some(TypeTag::Int),
                    rpn: false,
                    summary: "test-only",
                    docs: "test-only",
                    examples: &[],
                },
                func: lying,
            }],
            types: vec![],
            record_schemas: vec![],
            states: Vec::new(),
        }
    }
    let mut engine = super::Engine::<MockProcessManager>::new_custom();
    engine.register_module(lying_module());
    let fs: Box<dyn WorkspaceFs> = Box::new(MockFs::new());
    let err = engine
        .run_script_on(
            fs,
            "IMPORT [STD, T]\nLET $v: ANY = LIAR()\n",
            MockProcessManager::default(),
        )
        .expect_err("lying return must fail");
    let text = format!("{err:#}");
    assert!(text.contains("LIAR"), "names the function: {text}");
    assert!(text.contains("expected INT"), "names the slot: {text}");
}

#[test]
fn func_loop_only_return_fails() {
    // Loops may trip zero times, so a `RETURN` inside a loop body
    // never satisfies the contract: the trailing path must return.
    let steps = crate::parse_script(indoc! {r#"
        FUNC F($xs: LIST<INT>): INT {
            FOR $x: INT IN $xs {
                RETURN $x
            }
        }
    "#})
    .expect("parse ok");
    let fs: Box<dyn WorkspaceFs> = Box::new(MockFs::new());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("no RETURN on some path"),
        "loop body cannot close: {err:#}"
    );
}

#[test]
fn func_branch_missing_return_fails() {
    // An `ELSE`-less `IF` leaves the fallthrough path open: a
    // `RETURN` on the taken branch alone fails validation.
    let steps = crate::parse_script(indoc! {r#"
        FUNC F($flag: BOOL): INT {
            IF $flag {
                RETURN 1
            }
        }
    "#})
    .expect("parse ok");
    let fs: Box<dyn WorkspaceFs> = Box::new(MockFs::new());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("no RETURN on some path"),
        "open branch fails: {err:#}"
    );
}

#[test]
fn func_trailing_return_after_loop_passes() {
    // The same loop with a trailing `RETURN` closes every path and
    // runs end to end.
    let steps = crate::parse_script(indoc! {r#"
        FUNC FIRST($xs: LIST<INT>): INT {
            FOR $x: INT IN $xs {
                RETURN $x
            }
            RETURN 0
        }
        LET $v: INT = FIRST([1, 2])
        ASSERT_EQ $v 1
        WRITE out.txt "done"
    "#})
    .expect("parse ok");
    let (_, files) = run_with_mock_fs(&steps);
    assert_eq!(file_content(&files, "out.txt"), b"done");
}

#[test]
fn describe_spells_union_sets() {
    // Introspection renders the same admission sets the boundary
    // enforces: converters name their inputs, path funcs name
    // `STRING|PATH`, strict consumers name `INT`.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $int: MAP<ANY> = DESCRIBE("STD::INT")
        ASSERT_EQ $int.params.0.param_type "INT|FLOAT|STRING|BOOL"
        LET $glob: MAP<ANY> = DESCRIBE("STD::GLOB")
        ASSERT_EQ $glob.params.0.param_type "STRING|PATH"
        LET $fmt: MAP<ANY> = DESCRIBE("STD::FORMAT_BYTE_COUNT")
        ASSERT_EQ $fmt.params.0.param_type "INT"
        WRITE out.txt "done"
    "#})
    .expect("parse ok");
    let (_, files) = run_with_mock_fs(&steps);
    assert_eq!(file_content(&files, "out.txt"), b"done");
}

#[test]
fn func_bare_return_fails_non_string_slot() {
    // Bare `RETURN` is the void exit: it never satisfies a value
    // type, not even `STRING`.
    let steps = crate::parse_script(indoc! {r#"
        FUNC F($flag: BOOL): INT {
            IF $flag {
                RETURN 1
            }
            RETURN
        }
        LET $v: INT = F(true)
    "#})
    .expect("parse ok");
    let fs: Box<dyn WorkspaceFs> = Box::new(MockFs::new());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("bare RETURN"),
        "bare return never satisfies INT: {err:#}"
    );
}

#[test]
fn resolve_tag_combines_schema_and_alias_leaves() {
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    try_build_test_tables(
        &mut state,
        HashMap::from([
            ("PERSON".to_string(), "MAP<name: STRING>".to_string()),
            ("EMP".to_string(), "MAP<name: STRING>".to_string()),
        ]),
    )
    .expect("test tables build");
    let tag = state
        .resolve_tag("LIST<PERSON>")
        .expect("alias leaf combines");
    assert!(matches!(tag, TypeTag::ListOf(_)));
    let tag = state
        .resolve_tag("LIST<EMP>")
        .expect("schema leaf combines");
    assert!(matches!(tag, TypeTag::ListOf(_)));
    let err = state
        .resolve_tag("LIST<MISSING>")
        .expect_err("unknown leaf must fail");
    assert!(
        format!("{err:#}").contains("unknown type `MISSING`"),
        "{err:#}"
    );
}

#[test]
fn resolve_tag_rejects_deep_alias_chains() {
    // Alias hops share the syntactic depth budget: a chain longer
    // than the cap bails instead of recursing.
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut aliases = HashMap::new();
    for n in 0..12 {
        aliases.insert(
            format!("A{n}"),
            if n == 11 {
                "MAP".to_string()
            } else {
                format!("LIST<A{}>", n + 1)
            },
        );
    }
    // The table build resolves eagerly, so the over-deep chain bails
    // there instead of at first use: one choke, no lazy twin.
    let err = try_build_test_tables(&mut state, aliases).expect_err("deep chain must fail");
    assert!(
        format!("{err:#}").contains("maximum generic depth"),
        "{err:#}"
    );
}

#[test]
fn resolve_spelling_never_shares_across_alias_scopes() {
    // Resolution is per state with no shared cache: resolving one
    // state's `MAP<flags: FLAGS>` can never leak into another state
    // spelling it under different aliases.
    let fs = MockFs::new();
    let mut first = create_exec_state(fs);
    try_build_test_tables(
        &mut first,
        HashMap::from([("FLAGS".to_string(), "MAP<model: STRING>".to_string())]),
    )
    .expect("test tables build");
    let one = first
        .resolve_tag("MAP<flags: FLAGS>")
        .expect("first scope resolves");
    let fs = MockFs::new();
    let mut second = create_exec_state(fs);
    try_build_test_tables(
        &mut second,
        HashMap::from([(
            "FLAGS".to_string(),
            "MAP<retries: INT = 2, ratio: FLOAT = 2.5>".to_string(),
        )]),
    )
    .expect("test tables build");
    let two = second
        .resolve_tag("MAP<flags: FLAGS>")
        .expect("second scope resolves");
    fn flag_fields(tag: &TypeTag) -> Vec<String> {
        let TypeTag::Record(fields) = tag else {
            panic!("expected outer record, got {tag:?}");
        };
        let flags = fields
            .iter()
            .find(|field| field.name == "flags")
            .expect("flags field");
        let TypeTag::Record(inner) = &flags.ty else {
            panic!("FLAGS must resolve to a record, got {:?}", flags.ty);
        };
        let mut names: Vec<String> = inner.iter().map(|field| field.name.clone()).collect();
        names.sort();
        names
    }
    assert_eq!(flag_fields(&one), vec!["model".to_string()]);
    assert_eq!(
        flag_fields(&two),
        vec!["ratio".to_string(), "retries".to_string()]
    );
}

#[test]
fn retained_local_aliases_shadow_registry_tables() {
    // Precedence pin for the resolution cutover: when a unit has
    // retained bound vectors plus a seeded live set,
    // `ExecState::live_local_aliases` yields `Some` (authoritative)
    // and `resolve_tag` serves retention instead of the projected
    // registry tables. Tables say `T = INT`; retention says
    // `T = STRING` on a live scope: `STRING` must win, including
    // inside the composite walker (`LIST<T>`).
    use super::type_binder::{BoundTypeAlias, ScopeId, ScopeSet};
    let mut state = create_exec_state(MockFs::new());
    try_build_test_tables(
        &mut state,
        HashMap::from([("T".to_string(), "INT".to_string())]),
    )
    .expect("test tables build");
    assert!(
        matches!(
            state.resolve_tag("T").expect("table resolves"),
            TypeTag::Int
        ),
        "tables alone serve INT"
    );
    let unit = super::import::ENTRY_UNIT;
    let mut retained = (*state.closure).clone();
    retained.type_aliases.insert(
        unit.to_string(),
        vec![BoundTypeAlias {
            name: "T".to_string(),
            tag: TypeTag::String,
            target: "STRING".to_string(),
            site: super::type_binder::DefSite::new(1, 1),
            scope: Some(ScopeId(0)),
            is_unit_top: true,
        }],
    );
    state.closure = std::sync::Arc::new(retained);
    let mut live = ScopeSet::new();
    live.insert(ScopeId(0));
    state.active_scopes.insert(unit.to_string(), live);
    let tag = state.resolve_tag("T").expect("retained resolves");
    assert!(
        matches!(tag, TypeTag::String),
        "retention shadows tables: {tag:?}"
    );
    let list = state.resolve_tag("LIST<T>").expect("composite resolves");
    assert_eq!(
        oxdock_parser::render_structural(&list),
        "LIST<STRING>",
        "composite leaves serve retention too"
    );
}

#[test]
fn unseeded_unit_falls_back_to_registry_tables() {
    // Unseeded-unit pin for the resolution cutover: a retained unit
    // with no `active_scopes` entry (an uninitialized harvested
    // library, whose root seeds only at module init) is not a unit
    // with zero live scopes, so the projection is absent and the
    // frozen leaf falls back to the projected registry tables.
    // Seeded units keep retention precedence; a seeded live set
    // missing the alias scope fails closed instead of reviving
    // the tables.
    use super::type_binder::{BoundTypeAlias, ScopeId, ScopeSet};
    let mut state = create_exec_state(MockFs::new());
    try_build_test_tables(
        &mut state,
        HashMap::from([("T".to_string(), "INT".to_string())]),
    )
    .expect("test tables build");
    let unit = super::import::ENTRY_UNIT;
    let mut retained = (*state.closure).clone();
    retained.type_aliases.insert(
        unit.to_string(),
        vec![BoundTypeAlias {
            name: "T".to_string(),
            tag: TypeTag::String,
            target: "STRING".to_string(),
            site: super::type_binder::DefSite::new(1, 1),
            scope: Some(ScopeId(0)),
            is_unit_top: true,
        }],
    );
    state.closure = std::sync::Arc::new(retained);
    // No `active_scopes` entry: tables serve.
    assert!(
        !state.active_scopes.contains_key(unit),
        "unit starts unseeded"
    );
    assert!(
        matches!(
            state
                .resolve_tag_for_unit(unit, "T")
                .expect("tables resolve"),
            TypeTag::Int
        ),
        "unseeded units fall back to tables"
    );
    // Seeded root scope: retention shadows tables.
    let mut root = ScopeSet::new();
    root.insert(ScopeId(0));
    state.active_scopes.insert(unit.to_string(), root);
    assert!(
        matches!(
            state
                .resolve_tag_for_unit(unit, "T")
                .expect("retained resolves"),
            TypeTag::String
        ),
        "seeded units serve retention"
    );
    // Seeded live set missing the alias scope: fail closed, never
    // revive the tables through the authoritative miss.
    let mut foreign = ScopeSet::new();
    foreign.insert(ScopeId(1));
    state.active_scopes.insert(unit.to_string(), foreign);
    assert!(
        state.resolve_tag_for_unit(unit, "T").is_err(),
        "non-live scopes fail closed"
    );
}

#[test]
fn harvest_bindings_prefer_retention_over_registry_tables() {
    // Disagreement pin for the harvest retention cutover: two
    // same-shape libraries retain `T = STRING`; lib2's registry
    // tables are poisoned to `INT`. Recording the second same-key
    // site through `record_executed_import_site` exercises
    // `check_site_harvest_collision` on every file arm (bare, whole
    // file, aliased harvest): retention-shaped news stays idempotent,
    // while a table-reading arm would newly collide. Bindings then
    // serve retention through `visible_harvest_entries_for_unit`
    // plus the bare and qualified single-name reads. Manual
    // retention like the other record-path pins (the parser rejects
    // duplicate `AS` aliases, so same-key doubles cannot compile).
    use super::closure::{ImportDirective, ImportSiteId, ImportSiteKey, SitedDirective, UnitId};
    use super::import::{ENTRY_UNIT, record_executed_import_site};
    use super::state::{RetainedClosure, RetainedTypeHarvest, TypeHarvestOrigin};
    use super::type_binder::ScopeId;
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let unit = ENTRY_UNIT;
    // Registry tables: lib1 correct, lib2 poisoned to INT.
    state.type_env.type_registry.units.insert(
        "lib1".to_string(),
        HashMap::from([("T".to_string(), TypeTag::String)]),
    );
    state.type_env.type_registry.units.insert(
        "lib2".to_string(),
        HashMap::from([("T".to_string(), TypeTag::Int)]),
    );
    state.set_raw_aliases_for_unit(
        "lib1",
        HashMap::from([("T".to_string(), "STRING".to_string())]),
    );
    state.set_raw_aliases_for_unit(
        "lib2",
        HashMap::from([("T".to_string(), "INT".to_string())]),
    );
    // Retention: both libs hold live unit-top `T = STRING`.
    let live_alias = |target: &str| super::type_binder::BoundTypeAlias {
        name: "T".to_string(),
        tag: TypeTag::String,
        target: target.to_string(),
        site: super::type_binder::DefSite::new(1, 1),
        scope: Some(ScopeId(0)),
        is_unit_top: true,
    };
    let mut retained = RetainedClosure::default();
    retained
        .type_aliases
        .insert("lib1".to_string(), vec![live_alias("STRING")]);
    retained
        .type_aliases
        .insert("lib2".to_string(), vec![live_alias("STRING")]);
    retained
        .file_exports
        .insert("lib1".to_string(), vec!["T".to_string()]);
    retained
        .file_exports
        .insert("lib2".to_string(), vec!["T".to_string()]);
    retained.directives.insert(
        ENTRY_UNIT.to_string(),
        vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                defining: Some("lib1".to_string()),
                directive: ImportDirective::FileHarvest {
                    path: "lib1".to_string(),
                    alias: None,
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 1,
                is_unit_top: true,
                guard: None,
                defining: Some("lib2".to_string()),
                directive: ImportDirective::FileHarvest {
                    path: "lib2".to_string(),
                    alias: None,
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(2),
                step_idx: 2,
                is_unit_top: true,
                guard: None,
                defining: Some("lib1".to_string()),
                directive: ImportDirective::FileFull {
                    path: "lib1".to_string(),
                    alias: "L".to_string(),
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(3),
                step_idx: 3,
                is_unit_top: true,
                guard: None,
                defining: Some("lib2".to_string()),
                directive: ImportDirective::FileFull {
                    path: "lib2".to_string(),
                    alias: "L".to_string(),
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(4),
                step_idx: 4,
                is_unit_top: true,
                guard: None,
                defining: Some("lib1".to_string()),
                directive: ImportDirective::FileHarvest {
                    path: "lib1".to_string(),
                    alias: Some("M".to_string()),
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(5),
                step_idx: 5,
                is_unit_top: true,
                guard: None,
                defining: Some("lib2".to_string()),
                directive: ImportDirective::FileHarvest {
                    path: "lib2".to_string(),
                    alias: Some("M".to_string()),
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
        ],
    );
    // Bare edges mirror what `compile_closure` would persist; aliased
    // and whole-file sites retain no bare edges, like retention.
    retained.type_harvests.insert(
        ENTRY_UNIT.to_string(),
        vec![
            RetainedTypeHarvest {
                site: ImportSiteId(0),
                is_unit_top: true,
                name: "T".to_string(),
                origin: TypeHarvestOrigin::File {
                    file: "lib1".to_string(),
                },
            },
            RetainedTypeHarvest {
                site: ImportSiteId(1),
                is_unit_top: true,
                name: "T".to_string(),
                origin: TypeHarvestOrigin::File {
                    file: "lib2".to_string(),
                },
            },
        ],
    );
    state.closure = std::sync::Arc::new(retained);
    assert!(
        state
            .closure
            .defining_alias_entry("lib2", "T")
            .is_some_and(|entry| entry.target == "STRING" && matches!(entry.tag, TypeTag::String)),
        "retention keeps STRING after poisoning"
    );
    // Dead (`scope: None`) and block-nested (`is_unit_top: false`)
    // rows never serve cross-unit harvests, even when named.
    let mut dead = (*state.closure).clone();
    dead.type_aliases
        .get_mut("lib1")
        .expect("lib1 retained")
        .push(super::type_binder::BoundTypeAlias {
            name: "DEAD".to_string(),
            tag: TypeTag::String,
            target: "STRING".to_string(),
            site: super::type_binder::DefSite::new(9, 1),
            scope: None,
            is_unit_top: false,
        });
    assert!(
        dead.defining_alias_entry("lib1", "DEAD").is_none(),
        "dead rows fail closed in the defining-namespace read"
    );
    assert!(
        dead.defining_harvest_shape("lib1", "DEAD").shape.is_none(),
        "dead rows carry no harvest shape"
    );
    assert!(
        dead.defining_alias_entry("lib1", "T").is_some(),
        "live unit-top rows still serve"
    );
    // Record through the production record path: firsts bind,
    // seconds stay idempotent on retention shapes (a table-reading
    // collision arm would newly collide instead).
    for key in [
        ImportSiteKey::FileHarvest {
            path: "lib1".to_string(),
            alias: None,
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        },
        ImportSiteKey::FileHarvest {
            path: "lib2".to_string(),
            alias: None,
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        },
        ImportSiteKey::FileFull {
            path: "lib1".to_string(),
            alias: "L".to_string(),
        },
        ImportSiteKey::FileFull {
            path: "lib2".to_string(),
            alias: "L".to_string(),
        },
        ImportSiteKey::FileHarvest {
            path: "lib1".to_string(),
            alias: Some("M".to_string()),
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        },
        ImportSiteKey::FileHarvest {
            path: "lib2".to_string(),
            alias: Some("M".to_string()),
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        },
    ] {
        record_executed_import_site(&mut state, unit, Some(key))
            .expect("same-shape harvest records idempotently");
    }
    let entries = state.visible_harvest_entries_for_unit(unit);
    let bare = entries.get("T").expect("bare harvest binds");
    assert!(
        bare.shape
            .as_ref()
            .is_some_and(|tag| matches!(tag, TypeTag::String)),
        "bare harvest shape serves retention, not poisoned INT"
    );
    assert_eq!(bare.raw.0, "STRING", "bare harvest raw serves retention");
    let qualified = entries.get("L::T").expect("whole-file harvest binds");
    assert!(
        qualified
            .shape
            .as_ref()
            .is_some_and(|tag| matches!(tag, TypeTag::String)),
        "whole-file harvest shape serves retention"
    );
    assert_eq!(
        qualified.raw.0, "STRING",
        "whole-file harvest raw serves retention"
    );
    let aliased = entries.get("M::T").expect("aliased harvest binds");
    assert!(
        aliased
            .shape
            .as_ref()
            .is_some_and(|tag| matches!(tag, TypeTag::String)),
        "aliased harvest shape serves retention"
    );
    assert_eq!(
        aliased.raw.0, "STRING",
        "aliased harvest raw serves retention"
    );
    let single_bare = state
        .harvest_entry_for_unit(unit, "T")
        .expect("single-name bare read serves");
    assert_eq!(single_bare.raw.0, "STRING", "bare single-name read agrees");
    assert!(
        single_bare
            .shape
            .as_ref()
            .is_some_and(|tag| matches!(tag, TypeTag::String)),
        "bare single-name shape serves retention"
    );
    let single = state
        .harvest_entry_for_unit(unit, "L::T")
        .expect("single-name qualified read serves");
    assert_eq!(single.raw.0, "STRING", "single-name read agrees");
}

#[test]
fn qualified_file_targets_prefer_retention_over_registry_tables() {
    // Disagreement pin for the qualified file-target cutover: a
    // compiled lib retains `T = STRING`; the test executes the
    // import (recording sites and module exports), then poisons the
    // tables to `INT`. `L::T` through both execution entry points
    // serves retention, proving `resolve_qualified_frozen` projects
    // the defining file's live unit-top tag. (`LET $v: L::T`
    // cannot pin this: the bound fast path serves the bind-time tag
    // without re-resolving the spelling, so the test resolves after
    // execution instead.) The isolated snapshot block passes
    // `harvest_entries: None`, so the BitSet-6 harvest projection
    // cannot shadow the `alias_targets` + `defining_aliases` path;
    // the multi-target block pins loop continuation past a dead
    // first target. The shared `unit_top_alias_entry` owner (dead
    // rows fail closed) is pinned by the unit test below.
    use super::import::ENTRY_UNIT;
    use super::native::{AliasTarget, AliasTargets};
    use super::typing::ResolveVisibility;
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            TYPE T = STRING
            EXPORT TYPE T
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        IMPORT ["lib.oxfile" AS L]
        LET $v: L::T = "x"
    "#});
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("import executes");
    let unit = ENTRY_UNIT;
    let lib_key = state
        .closure
        .type_aliases
        .keys()
        .find(|k| *k != unit)
        .expect("lib unit retained")
        .clone();
    if let Some(map) = state.type_env.type_registry.units.get_mut(&lib_key) {
        map.insert("T".to_string(), TypeTag::Int);
    }
    state.set_raw_aliases_for_unit(
        &lib_key,
        HashMap::from([("T".to_string(), "INT".to_string())]),
    );
    assert!(
        matches!(
            state.resolve_tag_for_unit(unit, "L::T"),
            Ok(TypeTag::String)
        ),
        "qualified file target serves retention, not poisoned INT"
    );
    assert!(
        matches!(state.resolve_tag("L::T"), Ok(TypeTag::String)),
        "active-unit qualified path agrees"
    );
    // Isolated snapshot read: no harvest entries, so only
    // `alias_targets` + `defining_aliases` can answer. Retention
    // says STRING while the poisoned table says INT.
    let targets: AliasTargets = HashMap::from([(
        "L".to_string(),
        vec![AliasTarget {
            file: Some(lib_key.clone()),
            host: None,
            guard: None,
            allowed: None,
        }],
    )]);
    let exports = HashMap::from([(lib_key.clone(), vec!["T".to_string()])]);
    let isolated = state.type_env.resolve_tag_with_targets_visible(
        unit,
        &targets,
        &exports,
        "L::T",
        ResolveVisibility {
            harvest_visible: None,
            harvest_entries: None,
            local_aliases: None,
            defining_aliases: Some(&state.closure.type_aliases),
        },
    );
    assert!(
        matches!(isolated, Ok(TypeTag::String)),
        "isolated defining_aliases read serves retention"
    );
    let tabled = state.type_env.resolve_tag_with_targets_visible(
        unit,
        &targets,
        &exports,
        "L::T",
        ResolveVisibility {
            harvest_visible: None,
            harvest_entries: None,
            local_aliases: None,
            defining_aliases: None,
        },
    );
    assert!(
        matches!(tabled, Ok(TypeTag::Int)),
        "table fallback still reads the poisoned INT"
    );
    // Multi-target continuation: a dead first target contributes no
    // match while the live second target still binds, instead of
    // aborting the loop early.
    let mut multi = (*state.closure).clone();
    multi.type_aliases.insert(
        "dead_lib".to_string(),
        vec![super::type_binder::BoundTypeAlias {
            name: "T".to_string(),
            tag: TypeTag::String,
            target: "STRING".to_string(),
            site: super::type_binder::DefSite::new(9, 1),
            scope: None,
            is_unit_top: false,
        }],
    );
    let multi_targets: AliasTargets = HashMap::from([(
        "L".to_string(),
        vec![
            AliasTarget {
                file: Some("dead_lib".to_string()),
                host: None,
                guard: None,
                allowed: None,
            },
            AliasTarget {
                file: Some(lib_key.clone()),
                host: None,
                guard: None,
                allowed: None,
            },
        ],
    )]);
    let multi_exports = HashMap::from([
        ("dead_lib".to_string(), vec!["T".to_string()]),
        (lib_key.clone(), vec!["T".to_string()]),
    ]);
    let multi_resolved = state.type_env.resolve_tag_with_targets_visible(
        unit,
        &multi_targets,
        &multi_exports,
        "L::T",
        ResolveVisibility {
            harvest_visible: None,
            harvest_entries: None,
            local_aliases: None,
            defining_aliases: Some(&multi.type_aliases),
        },
    );
    assert!(
        matches!(multi_resolved, Ok(TypeTag::String)),
        "dead first target does not abort live second target"
    );
    // Single dead target with retention present fails closed (empty
    // match set), never the poisoned table.
    let mut dead = (*state.closure).clone();
    dead.type_aliases.get_mut(&lib_key).expect("lib retained")[0].is_unit_top = false;
    state.closure = std::sync::Arc::new(dead);
    assert!(
        state.resolve_tag_for_unit(unit, "L::T").is_err(),
        "dead defining rows fail closed on qualified reads"
    );
}

#[test]
fn script_params_prefer_retention_over_registry_tables() {
    // Disagreement pin for the param cutover: a compiled lib
    // retains `T = STRING` and the entry retains `U = STRING`; the
    // test executes the import, then poisons both tables to `INT`.
    // Resolving synthetic params `$a: U` (unit-local, via
    // `local_aliases`) and `$b: L::T` (qualified, via
    // `defining_aliases`) serves retention through
    // `resolve_script_params_for_unit`.
    use super::import::ENTRY_UNIT;
    use super::native::{
        resolve_script_params_for_unit, resolve_script_params_with_targets_visible,
    };
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            TYPE T = STRING
            EXPORT TYPE T
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        IMPORT ["lib.oxfile" AS L]
        TYPE U = STRING
        LET $v: U = "x"
    "#});
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("import executes");
    let unit = ENTRY_UNIT;
    let lib_key = state
        .closure
        .type_aliases
        .keys()
        .find(|k| *k != unit)
        .expect("lib unit retained")
        .clone();
    if let Some(map) = state.type_env.type_registry.units.get_mut(&lib_key) {
        map.insert("T".to_string(), TypeTag::Int);
    }
    if let Some(map) = state.type_env.type_registry.units.get_mut(unit) {
        map.insert("U".to_string(), TypeTag::Int);
    }
    state.set_raw_aliases_for_unit(
        &lib_key,
        HashMap::from([("T".to_string(), "INT".to_string())]),
    );
    state.set_raw_aliases_for_unit(unit, HashMap::from([("U".to_string(), "INT".to_string())]));
    let params = vec![
        oxdock_parser::SpelledParam {
            name: "$a".to_string(),
            type_spelling: "U".to_string(),
            optional: false,
        },
        oxdock_parser::SpelledParam {
            name: "$b".to_string(),
            type_spelling: "L::T".to_string(),
            optional: false,
        },
    ];
    let resolved =
        resolve_script_params_for_unit(&state, unit, "F", &params).expect("params resolve");
    assert_eq!(resolved.len(), 2, "both params resolve");
    assert_eq!(resolved[0].0, "a", "sigil stripped");
    assert!(
        matches!(resolved[0].1, TypeTag::String),
        "local param serves retention, not poisoned INT"
    );
    assert_eq!(resolved[1].0, "b", "sigil stripped");
    assert!(
        matches!(resolved[1].1, TypeTag::String),
        "qualified param serves retention, not poisoned INT"
    );
    // Phase isolation: the target-explicit entry point stays
    // table-pure, so the same spellings read the poisoned `INT`
    // instead of a prior run's retention.
    let targets = super::import::unit_alias_targets(&state, unit);
    let exports = super::typing::module_type_exports_map(&state);
    let tabled = resolve_script_params_with_targets_visible(
        &state, unit, &targets, &exports, "F", &params, None,
    )
    .expect("table-pure params resolve");
    assert_eq!(tabled.len(), 2, "both table params resolve");
    assert!(
        matches!(tabled[0].1, TypeTag::Int),
        "target-explicit local param reads the table"
    );
    assert!(
        matches!(tabled[1].1, TypeTag::Int),
        "target-explicit qualified param reads the table"
    );
}

#[test]
fn diagnostics_prefer_retention_over_registry_tables() {
    // Disagreement pin for the diagnostics cutover: the entry
    // retains `U = STRING`; the test executes the import, then
    // poisons both tables to `BOGUS`. Runtime listings and
    // `unknown type` hints serve retention, while the snapshot
    // stays table-pure for bind/static phases.
    use super::import::ENTRY_UNIT;
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            TYPE T = STRING
            EXPORT TYPE T
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        IMPORT ["lib.oxfile" AS L]
        TYPE U = STRING
        LET $v: U = "x"
    "#});
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("import executes");
    let unit = ENTRY_UNIT;
    if let Some(map) = state.type_env.type_registry.units.get_mut(unit) {
        map.remove("U");
        map.insert("BOGUS".to_string(), TypeTag::Int);
    }
    state.set_raw_aliases_for_unit(
        unit,
        HashMap::from([("BOGUS".to_string(), "INT".to_string())]),
    );
    let aliases = state.alias_names_for_unit(unit);
    assert!(
        aliases.iter().any(|i| i == "U"),
        "runtime aliases serve retention, not poisoned tables: {aliases:?}"
    );
    assert!(
        !aliases.iter().any(|i| i == "BOGUS"),
        "poisoned table name never lists at runtime: {aliases:?}"
    );
    let types = state.type_names_for_unit(unit);
    assert!(
        types.iter().any(|i| i == "U"),
        "runtime types serve retention: {types:?}"
    );
    assert!(
        !types.iter().any(|i| i == "BOGUS"),
        "poisoned table name never lists as type: {types:?}"
    );
    let err = state.resolve_tag("NOPE").expect_err("unknown fails");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("U"),
        "retention name hints the bare failure: {rendered}"
    );
    assert!(
        !rendered.contains("BOGUS"),
        "poisoned table name never hints bare: {rendered}"
    );
    // Qualified miss (`resolve_qualified_frozen`): same retention
    // hints, never the poisoned table.
    let err = state
        .resolve_tag("L::NOPE")
        .expect_err("qualified unknown fails");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("U"),
        "retention name hints the qualified failure: {rendered}"
    );
    assert!(
        !rendered.contains("BOGUS"),
        "poisoned table name never hints qualified: {rendered}"
    );
    // Malformed multi-separator and qualified-builtin misses
    // (`SpelledLookup::unknown`), bare and inside a composite.
    for spelling in ["A::B::C", "L::INT", "LIST<L::INT>"] {
        let err = state.resolve_tag(spelling).expect_err("malformed fails");
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("U"),
            "retention name hints {spelling}: {rendered}"
        );
        assert!(
            !rendered.contains("BOGUS"),
            "poisoned table name never hints {spelling}: {rendered}"
        );
    }
    // Unseeded units fall back to the tables (bind/hand-built
    // phases never see retention).
    state.set_raw_aliases_for_unit(
        "ghost",
        HashMap::from([("G".to_string(), "STRING".to_string())]),
    );
    state.type_env.type_registry.units.insert(
        "ghost".to_string(),
        HashMap::from([("G".to_string(), TypeTag::String)]),
    );
    let ghost = state.alias_names_for_unit("ghost");
    assert_eq!(
        ghost,
        vec!["G".to_string()],
        "unseeded unit falls back to tables: {ghost:?}"
    );
    // Phase isolation: the snapshot stays table-pure for
    // bind/static callers.
    let tabled = state.type_env.alias_names_for_unit(unit);
    assert!(
        tabled.iter().any(|i| i == "BOGUS"),
        "snapshot keeps the table: {tabled:?}"
    );
    assert!(
        !tabled.iter().any(|i| i == "U"),
        "snapshot never serves retention: {tabled:?}"
    );
}

#[test]
fn bound_templates_prefer_retention_over_relowering() {
    // Retention-preference pin for the precompute cutover: the entry
    // unit lowers `WRITE` templates once at bind; the test tampers the
    // retained literal and executes, proving runtime expansion serves
    // retention rather than re-lowering the step source.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        WRITE out.txt "hi {{ $who }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained entry: re-lowering the step source would
    // render "hi world", retention serves "tampered world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let entries = retained
        .templates
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry templates retained");
    let entry = entries
        .iter_mut()
        .find(|entry| entry.source == "hi {{ $who }}")
        .expect("write template retained");
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut entry.template.parts[0] else {
        panic!("first part is the greeting literal");
    };
    *text = "tampered ".to_string();
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("run succeeds");
    assert_eq!(
        file_content(&fs.snapshot(), "out.txt"),
        b"tampered world",
        "runtime expansion serves the retained template"
    );
}

#[test]
fn bound_expr_serves_retention_over_reclassification() {
    // Bound-`Expr` pin: the reader serves the retained `BoundExpr`,
    // never re-classifies the source. Tampering the retained
    // expression from `Dollar` to `Bare` fails with the missing-key
    // diagnostic; re-classifying the source would render "hi world".
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        WRITE out.txt "hi {{ $who }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let entries = retained
        .templates
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry templates retained");
    let entry = entries
        .iter_mut()
        .find(|entry| entry.source == "hi {{ $who }}")
        .expect("write template retained");
    let Some(super::type_binder::BoundTemplatePart::Expr { expr }) = entry
        .template
        .parts
        .iter_mut()
        .find(|part| matches!(part, super::type_binder::BoundTemplatePart::Expr { .. }))
    else {
        panic!("write template binds one expression");
    };
    *expr = super::type_binder::BoundExpr::Bare {
        key: "NOPE".to_string(),
    };
    let mut proc = MockProcessManager::default();
    let err = execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("tampered expression must fail");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_TEMPLATE_MISSING_KEY,
        "reader serves the retained BoundExpr: {err:?}"
    );
}

#[test]
fn bound_template_miss_fails_closed_without_silent_fallback() {
    // No-silent-fallback pin for the precompute cutover: a compiled
    // unit whose site has no retained entry fails with the unbound
    // key instead of re-lowering the source. Unknown sites (synthetic
    // steps with no static identity) keep the dynamic fallback with
    // byte-identical diagnostics.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        WRITE out.txt "hi {{ $who }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    retained
        .templates
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry templates retained")
        .clear();
    let mut proc = MockProcessManager::default();
    let err = execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("missing retention must fail closed");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_TEMPLATE_UNBOUND_SITE,
        "compiled-unit miss never silently re-lowers: {err:?}"
    );
    let fallback = super::args::resolve_static_template(super::args::ResolveStaticTemplate {
        text: "{{ }}",
        site: super::type_binder::DefSite::unknown(),
        env: &state.envs,
        state: &state,
    })
    .expect_err("unknown site re-lowers, and empty placeholders still fail");
    assert_eq!(
        fallback.key(),
        super::diagnostics::KEY_DSL_EVAL_TEMPLATE_EMPTY_PLACEHOLDER,
        "dynamic fallback rides expand_string byte-for-byte"
    );
}

#[test]
fn bound_echo_serves_embedded_template() {
    // Bound-Echo pin: the entry unit lowers `ECHO` payloads once at
    // bind; the test tampers the retained embed and executes through
    // the bound program, proving dispatch serves the embed rather
    // than re-lowering the step source.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        ECHO "hi {{ $who }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained embed: re-lowering the step source would
    // render "hi world", the embed serves "tampered world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let echo = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Echo(arg) = &mut step.kind {
                Some(arg)
            } else {
                None
            }
        })
        .expect("echo lowers to BoundStep::Echo");
    let super::type_binder::BoundArg::Template(template) = echo else {
        panic!("echo string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first part is the greeting literal");
    };
    *text = "tampered ".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\n",
        "bound dispatch serves the embedded template"
    );
}

/// Shared stdout sink for bound serve pins that capture output:
/// one test-module owner, so new capturing pins add no verbatim
/// struct copies. Wraps the assertion tee the same way the
/// per-context handles do: append-only, lock-wrapped, infallible
/// flush.
struct VecSink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for VecSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("sink locks").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Shared fail-closed harness for every `bound_legacy_*` pin: the
/// binder never emits `Legacy` around a migrated kind, so a
/// hand-built `Legacy` of that kind at top-level bound dispatch must
/// fail with the kind's bound-legacy key instead of silently running
/// the raw arm. Nested compound bodies stay raw and never reach this
/// gate. New migrated leaves add a one-line caller, never another
/// copy of this harness.
fn assert_bound_legacy_fails_closed(script: &str, kind_name: &str, expected_key: &str) {
    let steps = crate::parse_script(script).expect("parse ok");
    let raw = &steps[0];
    let bound = vec![super::type_binder::BoundStep {
        site: super::type_binder::DefSite::from_step(raw),
        guard: raw.guard.clone(),
        scope_enter: raw.scope_enter,
        scope_exit: raw.scope_exit,
        kind: super::type_binder::BoundStepKind::Legacy(raw.kind.clone()),
    }];
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("bound Legacy of a migrated kind must fail closed");
    assert_eq!(
        err.key(),
        expected_key,
        "top-level Legacy({kind_name}) never silently runs raw: {err:?}"
    );
}

/// Shared hand-held fail-closed harness for migrated kinds with no
/// compiling single-step form (a lone `$x` mutation, a task-less
/// `AWAIT`/`CANCEL`, an `IsolatedInheritEnv` that never parses at top
/// level): the closure compiles a same-length `ECHO` placeholder while
/// the bound step hand-holds `Legacy(kind)`. The binder never emits
/// `Legacy` around a migrated kind, so top-level bound dispatch must
/// fail with the kind's bound-legacy key instead of silently running
/// the raw arm. One owner, so new non-standalone leaves add one-line
/// callers instead of copy-pasted harnesses.
fn assert_bound_legacy_kind_fails_closed(kind: StepKind, kind_name: &str, expected_key: &str) {
    let steps = crate::parse_script("ECHO \"hi\"\n").expect("parse ok");
    let bound = vec![super::type_binder::BoundStep {
        site: super::type_binder::DefSite::from_step(&steps[0]),
        guard: steps[0].guard.clone(),
        scope_enter: steps[0].scope_enter,
        scope_exit: steps[0].scope_exit,
        kind: super::type_binder::BoundStepKind::Legacy(kind),
    }];
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("bound Legacy of a migrated kind must fail closed");
    assert_eq!(
        err.key(),
        expected_key,
        "top-level Legacy({kind_name}) never silently runs raw: {err:?}"
    );
}

#[test]
fn bound_legacy_echo_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Echo`,
    // so a hand-built `Legacy(Echo)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Nested compound bodies stay raw and never reach this gate.
    assert_bound_legacy_fails_closed(
        "ECHO \"hi\"\n",
        "Echo",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_ECHO,
    );
}

#[test]
fn bound_env_serves_embedded_template() {
    // Bound-Env pin: the entry unit lowers `ENV` values once at bind;
    // the test tampers the retained embed and executes through the
    // bound program, proving dispatch serves the embed rather than
    // re-lowering the step source. The assertion stays in script, so
    // the pin executes the changed dispatch path end to end.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        ENV GREETING="hi {{ $who }}"
        ASSERT_EQ env:GREETING "tampered world"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained embed: re-lowering the step source would
    // render "hi world" and fail the assertion, the embed serves
    // "tampered world" and the run stays green.
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let env = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Env { key, value } = &mut step.kind {
                Some((key, value))
            } else {
                None
            }
        })
        .expect("env lowers to BoundStep::Env");
    let (key, value) = env;
    assert_eq!(key, "GREETING", "env key carries over verbatim");
    let super::type_binder::BoundArg::Template(template) = value else {
        panic!("env string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first part is the greeting literal");
    };
    *text = "tampered ".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run serves the embedded template");
}

#[test]
fn bound_legacy_env_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Env`,
    // so a hand-built `Legacy(Env)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Nested compound bodies stay raw and never reach this gate.
    assert_bound_legacy_fails_closed(
        "ENV GREETING=\"hi\"\n",
        "Env",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_ENV,
    );
}

#[test]
fn bound_run_serves_embedded_template() {
    // Bound-Run pin: the entry unit lowers `RUN` commands once at
    // bind; the test tampers the retained embed and executes through
    // the bound program, proving dispatch serves the embed (plus the
    // `expand_dsl_vars` post-pass) rather than re-lowering the step
    // source. The mock manager records the command, so the pin reads
    // the recorded script with no stdout plumbing.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        RUN "echo hi {{ $who }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained embed: re-lowering the step source would
    // record "echo hi world", the embed records "tampered world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let run = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Run(arg) = &mut step.kind {
                Some(arg)
            } else {
                None
            }
        })
        .expect("run lowers to BoundStep::Run");
    let super::type_binder::BoundArg::Template(template) = run else {
        panic!("run string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first part is the command literal");
    };
    *text = "echo tampered ".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let runs = proc.recorded_runs();
    assert_eq!(runs.len(), 1, "one command reaches the manager");
    assert_eq!(
        runs[0].script, "echo tampered world",
        "bound dispatch serves the embedded template"
    );
}

#[test]
fn bound_legacy_run_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Run`,
    // so a hand-built `Legacy(Run)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Nested compound bodies stay raw and never reach this gate.
    assert_bound_legacy_fails_closed(
        "RUN \"echo hi\"\n",
        "Run",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_RUN,
    );
}

#[test]
fn bound_workdir_serves_embedded_template() {
    // Bound-Workdir pin: the entry unit lowers `WORKDIR` paths once
    // at bind; the test tampers the retained embed and executes
    // through the bound program, proving dispatch serves the embed
    // rather than re-lowering the step source. MockFs workdir is pure
    // path math (never errors on missing directories), so
    // load-bearingness rides the post-assert on `state.cwd`: the
    // served embed lands inside `servedworld` while a re-lowered
    // source would land inside `dir-world`. The literal `MKDIR`
    // pre-creates the served directory for real-filesystem parity.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        MKDIR servedworld
        WORKDIR "dir-{{ $who }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained embed in place: re-lowering the step source
    // would render "dir-world", the embed renders "servedworld".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let workdir = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Workdir(arg) = &mut step.kind {
                Some(arg)
            } else {
                None
            }
        })
        .expect("workdir lowers to BoundStep::Workdir");
    let super::type_binder::BoundArg::Template(template) = workdir else {
        panic!("workdir string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first part is the directory literal");
    };
    *text = "served".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    assert!(
        state.cwd.as_path().ends_with("servedworld"),
        "bound dispatch serves the embedded template, got {}",
        state.cwd.as_path().display()
    );
}

#[test]
fn bound_legacy_workdir_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `Workdir`, so a hand-built `Legacy(Workdir)` at top-level
    // bound dispatch fails with the bound-legacy key instead of
    // silently running the raw arm. Nested compound bodies stay raw
    // and never reach this gate.
    assert_bound_legacy_fails_closed(
        "WORKDIR tampered\n",
        "Workdir",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_WORKDIR,
    );
}

#[test]
fn bound_mkdir_serves_embedded_template() {
    // Bound-Mkdir pin: the entry unit lowers `MKDIR` paths once at
    // bind; the test replaces the retained embed and executes through
    // the bound program, proving dispatch serves the embed rather
    // than re-lowering the step source. The trailing `REMOVE` is bound
    // too (migrated in B7) and runs against the literal tampered path,
    // so it succeeds only when the bound `MKDIR` created that
    // directory: a re-lowered source would create `app-world` and the
    // remove would fail on the missing directory.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        MKDIR "app-{{ $who }}"
        REMOVE --recursive "app-tampered"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let mkdir = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Mkdir(arg) = &mut step.kind {
                Some(arg)
            } else {
                None
            }
        })
        .expect("mkdir lowers to BoundStep::Mkdir");
    *mkdir = super::type_binder::BoundArg::Template(super::type_binder::BoundTemplate {
        parts: vec![super::type_binder::BoundTemplatePart::Lit {
            text: "app-tampered".to_string(),
        }],
    });
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    // No post-assert: the in-script `REMOVE` is the check. It errors
    // unless the bound `MKDIR` created `app-tampered`, so reaching
    // here proves the embed was served.
}

#[test]
fn bound_legacy_mkdir_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Mkdir`,
    // so a hand-built `Legacy(Mkdir)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Nested compound bodies stay raw and never reach this
    // gate.
    assert_bound_legacy_fails_closed(
        "MKDIR tampered\n",
        "Mkdir",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_MKDIR,
    );
}

#[test]
fn bound_exit_serves_embedded_template() {
    // Bound-Exit pin: the entry unit lowers `EXIT` codes once at bind;
    // the test tampers the retained embed and executes through the
    // bound program, proving dispatch serves the embed (plus the
    // `resolve_bound_arg_as_int` post-pass) rather than re-lowering
    // the step source. Re-lowering would render "47" and exit 47; the
    // served embed renders "97", so the pin asserts the exit-requested
    // code carried in the diagnostic field.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $code: STRING = "7"
        EXIT "4{{ $code }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained embed in place: re-lowering the step source
    // would render "47", the embed renders "97".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let exit = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Exit(arg) = &mut step.kind {
                Some(arg)
            } else {
                None
            }
        })
        .expect("exit lowers to BoundStep::Exit");
    let super::type_binder::BoundArg::Template(template) = exit else {
        panic!("exit string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first part is the code literal");
    };
    *text = "9".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("bound exit requests termination");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_EVAL_EXIT_REQUESTED,
        "bound exit carries the exit-requested key: {err:?}"
    );
    assert_eq!(
        super::diagnostics::eval_exit_requested_code(&err),
        Some(97),
        "bound dispatch serves the embedded template: {err:?}"
    );
}

#[test]
fn bound_legacy_exit_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Exit`,
    // so a hand-built `Legacy(Exit)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Nested compound bodies stay raw and never reach this gate.
    assert_bound_legacy_fails_closed(
        "EXIT 3\n",
        "Exit",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_EXIT,
    );
}

#[test]
fn bound_sleep_serves_embedded_template() {
    // Bound-Sleep pin: the entry unit lowers `SLEEP` durations once at
    // bind; the test tampers the retained embed and executes through
    // the bound program, proving dispatch serves the embed (plus the
    // `resolve_bound_arg_as_duration` post-pass) rather than
    // re-lowering the step source. Sleep has no observable success
    // output and timing assertions flake, so the pin tampers toward an
    // invalid duration: the served embed errors with the parser's
    // invalid-duration key while a re-lowered source ("1ms") would
    // sleep and succeed.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $unit: STRING = "ms"
        SLEEP "1{{ $unit }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained embed in place: re-lowering the step source
    // would render "1ms", the embed renders "bogusms".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let sleep = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Sleep { duration } = &mut step.kind {
                Some(duration)
            } else {
                None
            }
        })
        .expect("sleep lowers to BoundStep::Sleep");
    let super::type_binder::BoundArg::Template(template) = sleep else {
        panic!("sleep string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first part is the duration literal");
    };
    *text = "bogus".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("bogus duration must fail");
    assert_eq!(
        err.key(),
        oxdock_parser::diagnostics::KEY_DSL_VALIDATION_INVALID_TIMEOUT_DURATION,
        "bound dispatch serves the embedded template: {err:?}"
    );
}

#[test]
fn bound_legacy_sleep_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Sleep`,
    // so a hand-built `Legacy(Sleep)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Nested compound bodies stay raw and never reach this gate.
    assert_bound_legacy_fails_closed(
        "SLEEP 1ms\n",
        "Sleep",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_SLEEP,
    );
}

#[test]
fn bound_write_serves_embedded_template() {
    // Bound-Write pin: the entry unit lowers `WRITE` paths and
    // contents once at bind; the test tampers both retained embeds and
    // executes through the bound program, proving dispatch serves the
    // embeds rather than re-lowering the step sources. Re-lowering
    // would write `"hi world"` to `"out-world.txt"`; the served embeds
    // write `"yo world"` to `"served-world.txt"`, so the snapshot
    // asserts both path and contents.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        WRITE "out-{{ $who }}.txt" "hi {{ $who }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper both retained embeds in place: re-lowering the step
    // source would render path "out-world.txt" with "hi world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let (path, contents) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Write { path, contents } = &mut step.kind {
                Some((path, contents))
            } else {
                None
            }
        })
        .expect("write lowers to BoundStep::Write");
    let super::type_binder::BoundArg::Template(template) = path else {
        panic!("write path lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first path part is the file literal");
    };
    *text = "served-".to_string();
    let Some(contents) = contents else {
        panic!("write contents lower to Some");
    };
    let super::type_binder::BoundArg::Template(template) = contents else {
        panic!("write contents lower to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first contents part is the greeting literal");
    };
    *text = "yo ".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let files = fs.snapshot();
    let written = files
        .iter()
        .find(|(k, _)| k.ends_with("served-world.txt"))
        .map(|(_, v)| String::from_utf8_lossy(v).to_string());
    assert_eq!(
        written,
        Some("yo world".into()),
        "bound dispatch serves the embedded templates"
    );
    assert!(
        files.keys().all(|k| !k.ends_with("out-world.txt")),
        "re-lowered source path must stay unwritten"
    );
}

#[test]
fn bound_legacy_write_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Write`,
    // so a hand-built `Legacy(Write)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Nested compound bodies stay raw and never reach this gate.
    assert_bound_legacy_fails_closed(
        "WRITE out.txt \"hi\"\n",
        "Write",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_WRITE,
    );
}

#[test]
fn bound_append_serves_embedded_template() {
    // Bound-Append pin: the entry unit lowers `APPEND` paths and
    // contents once at bind; the test tampers both retained embeds and
    // executes through the bound program, proving dispatch serves the
    // embeds rather than re-lowering the step sources. A bound `WRITE`
    // seeds the tampered path first, so the pin proves all three
    // properties at once: the served path lands in the seeded file, the
    // served contents interpolate, and `handlers::append` merges instead
    // of overwriting (a `write` call would leave `"yo-world"` alone; a
    // re-lowered path would create `"log-world.txt"`; re-lowered
    // contents would render `"b-world"`).
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        WRITE "served-world.txt" "a;"
        APPEND "log-{{ $who }}.txt" "b-{{ $who }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper both retained embeds in place: re-lowering the step
    // source would render path "log-world.txt" with "b-world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let (path, contents) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Append { path, contents } = &mut step.kind {
                Some((path, contents))
            } else {
                None
            }
        })
        .expect("append lowers to BoundStep::Append");
    let super::type_binder::BoundArg::Template(template) = path else {
        panic!("append path lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first path part is the file literal");
    };
    *text = "served-".to_string();
    let Some(contents) = contents else {
        panic!("append contents lower to Some");
    };
    let super::type_binder::BoundArg::Template(template) = contents else {
        panic!("append contents lower to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first contents part is the body literal");
    };
    *text = "yo-".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let files = fs.snapshot();
    let body = |name: &str| {
        files
            .iter()
            .find(|(k, _)| k.ends_with(name))
            .map(|(_, v)| String::from_utf8_lossy(v).to_string())
    };
    assert_eq!(
        body("served-world.txt"),
        Some("a;yo-world".into()),
        "bound dispatch serves both embedded templates and appends"
    );
    assert_eq!(
        body("log-world.txt"),
        None,
        "re-lowered source path must stay unwritten"
    );
}

#[test]
fn bound_legacy_append_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Append`,
    // so a hand-built `Legacy(Append)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Nested compound bodies stay raw and never reach this
    // gate.
    assert_bound_legacy_fails_closed(
        "APPEND out.txt \"hi\"\n",
        "Append",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_APPEND,
    );
}

#[test]
fn bound_set_executable_serves_embedded_template() {
    // Bound-SetExecutable pin: the entry unit lowers the path once at
    // bind; the test tampers the retained embed and executes through
    // the bound program, proving dispatch serves the embed rather than
    // re-lowering the step source. Error-direction by design: MockFs
    // rejects all permission changes (`fs.mock.perms_unsupported`), so
    // the pin asserts the failure carries the served path
    // (`served-world.txt`, which a re-lowered run would render as
    // `out-world.txt`). The `path` field is set from the resolved
    // string at the handler call site, so it names exactly the path
    // dispatch delivered; the field constant stays private to
    // `diagnostics`, so the pin reads the rendered message, which
    // embeds the same path verbatim (`SET_EXECUTABLE <path>`).
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        SET_EXECUTABLE "out-{{ $who }}.txt"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained embed in place: re-lowering the step
    // source would chmod the missing "out-world.txt".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let path = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::SetExecutable(path) = &mut step.kind {
                Some(path)
            } else {
                None
            }
        })
        .expect("set_executable lowers to BoundStep::SetExecutable");
    let super::type_binder::BoundArg::Template(template) = path else {
        panic!("set_executable path lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first path part is the file literal");
    };
    *text = "served-".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("mockfs rejects chmod; the served path names the failure");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_SET_EXECUTABLE_FAILED,
        "served dispatch reaches the handler: {err:?}"
    );
    let text = format!("{err:#}");
    assert!(
        text.contains("served-world.txt"),
        "bound dispatch serves the embedded template, got {text}"
    );
    assert!(
        !text.contains("out-world.txt"),
        "re-lowered source path must never reach the handler"
    );
}

#[test]
fn bound_legacy_set_executable_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `SetExecutable`, so a hand-built `Legacy(SetExecutable)` at
    // top-level bound dispatch fails with the bound-legacy key instead
    // of silently running the raw arm. Nested compound bodies stay raw
    // and never reach this gate.
    assert_bound_legacy_fails_closed(
        "SET_EXECUTABLE tool.sh\n",
        "SetExecutable",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_SET_EXECUTABLE,
    );
}

#[test]
fn bound_append_line_serves_embedded_template() {
    // Bound-AppendLine pin: the entry unit lowers `APPEND_LINE` paths
    // and contents once at bind; the test tampers both retained embeds
    // and executes through the bound program, proving dispatch serves
    // the embeds rather than re-lowering the step sources. A bound
    // `WRITE` seeds the tampered path first, so the pin proves all
    // three properties at once: the served path lands in the seeded
    // file, the served contents interpolate, and `handlers::append_line`
    // merges with its trailing newline (a `write` call would leave
    // `"yo-world\n"` alone; a re-lowered path would create
    // `"log-world.txt"`; re-lowered contents would render `"b-world"`).
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        WRITE "served-world.txt" "a;"
        APPEND_LINE "log-{{ $who }}.txt" "b-{{ $who }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper both retained embeds in place: re-lowering the step
    // source would render path "log-world.txt" with "b-world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let (path, contents) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::AppendLine { path, contents } = &mut step.kind
            {
                Some((path, contents))
            } else {
                None
            }
        })
        .expect("append_line lowers to BoundStep::AppendLine");
    let super::type_binder::BoundArg::Template(template) = path else {
        panic!("append_line path lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first path part is the file literal");
    };
    *text = "served-".to_string();
    let super::type_binder::BoundArg::Template(template) = contents else {
        panic!("append_line contents lower to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first contents part is the body literal");
    };
    *text = "yo-".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let files = fs.snapshot();
    let body = |name: &str| {
        files
            .iter()
            .find(|(k, _)| k.ends_with(name))
            .map(|(_, v)| String::from_utf8_lossy(v).to_string())
    };
    assert_eq!(
        body("served-world.txt"),
        Some("a;yo-world\n".into()),
        "bound dispatch serves both embedded templates and appends a line"
    );
    assert_eq!(
        body("log-world.txt"),
        None,
        "re-lowered source path must stay unwritten"
    );
}

#[test]
fn bound_legacy_append_line_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `AppendLine`, so a hand-built `Legacy(AppendLine)` at top-level
    // bound dispatch fails with the bound-legacy key instead of
    // silently running the raw arm. Nested compound bodies stay raw and
    // never reach this gate.
    assert_bound_legacy_fails_closed(
        "APPEND_LINE out.txt \"hi\"\n",
        "AppendLine",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_APPEND_LINE,
    );
}

#[test]
fn bound_remove_serves_embedded_template() {
    // Bound-Remove pin: the entry unit lowers the `REMOVE` path once at
    // bind; the test tampers the retained embed and executes through
    // the bound program, proving dispatch serves the embed rather than
    // re-lowering the step source. Both files exist up front, so only
    // the served path disappears: re-lowering would remove
    // `"log-world.txt"` instead of `"served-world.txt"`. The static
    // `recursive` flag passes through untouched (plain-file removal
    // here); flag shapes migrate with no resolver of their own.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        WRITE "served-world.txt" "keep"
        WRITE "log-{{ $who }}.txt" "drop"
        REMOVE "log-{{ $who }}.txt"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained embed in place: re-lowering the step
    // source would remove "log-world.txt".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let path = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Remove { path, .. } = &mut step.kind {
                Some(path)
            } else {
                None
            }
        })
        .expect("remove lowers to BoundStep::Remove");
    let super::type_binder::BoundArg::Template(template) = path else {
        panic!("remove path lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first path part is the file literal");
    };
    *text = "served-".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let files = fs.snapshot();
    let body = |name: &str| {
        files
            .iter()
            .find(|(k, _)| k.ends_with(name))
            .map(|(_, v)| String::from_utf8_lossy(v).to_string())
    };
    assert_eq!(
        body("served-world.txt"),
        None,
        "bound dispatch serves the embedded path and removes the served file"
    );
    assert_eq!(
        body("log-world.txt"),
        Some("drop".into()),
        "re-lowered source path must stay untouched"
    );
}

#[test]
fn bound_legacy_remove_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Remove`,
    // so a hand-built `Legacy(Remove)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Nested compound bodies stay raw and never reach this
    // gate.
    assert_bound_legacy_fails_closed(
        "REMOVE out.txt\n",
        "Remove",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_REMOVE,
    );
}

#[test]
fn bound_install_serves_embedded_templates() {
    // Bound-Install pin: the entry unit lowers `INSTALL` from/to paths
    // once at bind; the test tampers both retained embeds and executes
    // through the bound program, proving dispatch serves the embeds
    // rather than re-lowering the step sources. Both source spellings
    // exist up front with disjoint bodies, so the snapshot tells served
    // from re-lowered apart: served copies `"A"` to
    // `"out-served-world.sh"`, while a re-lowered run would copy `"B"`
    // to `"out-log-world.sh"`.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        WRITE "bin-log-world.sh" "B"
        WRITE "bin-served-world.sh" "A"
        INSTALL "bin-log-{{ $who }}.sh" "out-log-{{ $who }}.sh"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper both retained embeds in place: re-lowering the step
    // source would copy "B" to "out-log-world.sh".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let (from, to) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Install { from, to } = &mut step.kind {
                Some((from, to))
            } else {
                None
            }
        })
        .expect("install lowers to BoundStep::Install");
    for arg in [from, to] {
        let super::type_binder::BoundArg::Template(template) = arg else {
            panic!("install paths lower to templates");
        };
        let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
            panic!("first path part is the file literal");
        };
        *text = text.replace("-log-", "-served-");
    }
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let files = fs.snapshot();
    let body = |name: &str| {
        files
            .iter()
            .find(|(k, _)| k.ends_with(name))
            .map(|(_, v)| String::from_utf8_lossy(v).to_string())
    };
    assert_eq!(
        body("out-served-world.sh"),
        Some("A".into()),
        "bound dispatch serves both embedded templates"
    );
    assert_eq!(
        body("out-log-world.sh"),
        None,
        "re-lowered source paths must stay unwritten"
    );
}

#[test]
fn bound_legacy_install_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Install`,
    // so a hand-built `Legacy(Install)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Nested compound bodies stay raw and never reach this
    // gate.
    assert_bound_legacy_fails_closed(
        "INSTALL src.txt dst.txt\n",
        "Install",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_INSTALL,
    );
}

#[test]
fn bound_symlink_serves_embedded_templates() {
    // Bound-Symlink pin: the entry unit lowers `SYMLINK` from/to paths
    // once at bind; the test tampers both retained embeds and executes
    // through the bound program, proving dispatch serves the embeds
    // rather than re-lowering the step sources. Error-direction by
    // design: MockFs rejects all link creation
    // (`fs.mock.symlink_unsupported`), so the pin asserts the failure
    // message names both served paths (a re-lowered run would render
    // the `log` spellings). The message embeds the resolved strings
    // from the handler call site, so it names exactly the paths
    // dispatch delivered.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        SYMLINK "src-log-{{ $who }}.txt" "dst-log-{{ $who }}.txt"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper both retained embeds in place: re-lowering the step
    // source would link the `log` spellings.
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let (from, to) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Symlink { from, to, .. } = &mut step.kind {
                Some((from, to))
            } else {
                None
            }
        })
        .expect("symlink lowers to BoundStep::Symlink");
    for arg in [from, to] {
        let super::type_binder::BoundArg::Template(template) = arg else {
            panic!("symlink paths lower to templates");
        };
        let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
            panic!("first path part is the file literal");
        };
        *text = text.replace("-log-", "-served-");
    }
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("mockfs rejects symlink; the served paths name the failure");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_SYMLINK_FAILED,
        "served dispatch reaches the handler: {err:?}"
    );
    let text = format!("{err:#}");
    assert!(
        text.contains("src-served-world.txt") && text.contains("dst-served-world.txt"),
        "bound dispatch serves both embedded templates, got {text}"
    );
    assert!(
        !text.contains("log"),
        "re-lowered source paths must never reach the handler"
    );
}

#[test]
fn bound_legacy_symlink_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Symlink`,
    // so a hand-built `Legacy(Symlink)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Nested compound bodies stay raw and never reach this
    // gate.
    assert_bound_legacy_fails_closed(
        "SYMLINK src.txt dst.txt\n",
        "Symlink",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_SYMLINK,
    );
}

#[test]
fn bound_ls_serves_embedded_template() {
    // Bound-Ls pin: the entry unit lowers `LS` paths once at bind;
    // the test tampers the retained embed and executes through the
    // bound program, proving dispatch serves the embed rather than
    // re-lowering the step source. Error-direction by design: MockFs
    // rejects all directory listings
    // (`fs.mock.read_dir_unsupported`), so the pin asserts the
    // failure message names the served path (a re-lowered run would
    // render the `log` spelling). The message embeds the resolved
    // display from the handler call site, so it names exactly the
    // path dispatch delivered.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        LS "dir-log-{{ $who }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained embed in place: re-lowering the step
    // source would list the `log` spelling.
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let arg = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Ls(arg) = &mut step.kind {
                Some(arg)
            } else {
                None
            }
        })
        .expect("ls lowers to BoundStep::Ls");
    let Some(arg) = arg else {
        panic!("ls path lowers to Some");
    };
    let super::type_binder::BoundArg::Template(template) = arg else {
        panic!("ls path lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first path part is the dir literal");
    };
    *text = text.replace("-log-", "-served-");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("mockfs rejects listings; the served path names the failure");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_LS_READ_FAILED,
        "served dispatch reaches the handler: {err:?}"
    );
    let text = format!("{err:#}");
    assert!(
        text.contains("dir-served-world"),
        "bound dispatch serves the embedded template, got {text}"
    );
    assert!(
        !text.contains("log"),
        "re-lowered source paths must never reach the handler"
    );
}

#[test]
fn bound_legacy_ls_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Ls`,
    // so a hand-built `Legacy(Ls)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Nested compound bodies stay raw and never reach this
    // gate.
    assert_bound_legacy_fails_closed(
        "LS dir\n",
        "Ls",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_LS,
    );
}

#[test]
fn bound_read_serves_embedded_template() {
    // Bound-Read pin: the entry unit lowers `READ` paths once at
    // bind; the test tampers the retained embed and executes through
    // the bound program, proving dispatch serves the embed rather
    // than re-lowering the step source. Both source spellings exist
    // up front with disjoint bodies, so the captured stdout tells
    // served from re-lowered apart: served reads `"A"`, while a
    // re-lowered run would read `"B"`.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        WRITE "note-log-world.txt" "B"
        WRITE "note-served-world.txt" "A"
        READ "note-log-{{ $who }}.txt"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained embed in place: re-lowering the step
    // source would read the `log` spelling.
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let arg = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Read(arg) = &mut step.kind {
                Some(arg)
            } else {
                None
            }
        })
        .expect("read lowers to BoundStep::Read");
    let Some(arg) = arg else {
        panic!("read path lowers to Some");
    };
    let super::type_binder::BoundArg::Template(template) = arg else {
        panic!("read path lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first path part is the file literal");
    };
    *text = text.replace("-log-", "-served-");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(rendered, "A", "bound dispatch serves the embedded template");
}

#[test]
fn bound_legacy_read_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Read`,
    // so a hand-built `Legacy(Read)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Nested compound bodies stay raw and never reach this
    // gate.
    assert_bound_legacy_fails_closed(
        "READ \"file.txt\"\n",
        "Read",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_READ,
    );
}

#[test]
fn bound_archive_serves_embedded_templates() {
    // Bound-Archive pin: the entry unit lowers `ARCHIVE` src/dst
    // paths once at bind; the test tampers both retained embeds and
    // executes through the bound program, proving dispatch serves
    // the embeds rather than re-lowering the step sources.
    // Error-direction by design: MockFs rejects all directory
    // listings (`fs.mock.read_dir_unsupported`), so the pin asserts
    // the failure message names both served paths (a re-lowered run
    // would render the `log` spellings). The `--raw` flag rides the
    // static bool verbatim, asserted on the lowered kind.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        ARCHIVE --raw "src-log-{{ $who }}" "dst-log-{{ $who }}.tar"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper both retained embeds in place: re-lowering the step
    // sources would pack the `log` spellings.
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let (src, dst, raw) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Archive { src, dst, raw } = &mut step.kind {
                Some((src, dst, *raw))
            } else {
                None
            }
        })
        .expect("archive lowers to BoundStep::Archive");
    assert!(raw, "the --raw flag copies verbatim into the bound kind");
    for arg in [src, dst] {
        let super::type_binder::BoundArg::Template(template) = arg else {
            panic!("archive paths lower to templates");
        };
        let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
            panic!("first path part is the file literal");
        };
        *text = text.replace("-log-", "-served-");
    }
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("mockfs rejects listings; the served paths name the failure");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_ARCHIVE_FAILED,
        "served dispatch reaches the handler: {err:?}"
    );
    let text = format!("{err:#}");
    assert!(
        text.contains("src-served-world") && text.contains("dst-served-world.tar"),
        "bound dispatch serves both embedded templates, got {text}"
    );
    assert!(
        !text.contains("log"),
        "re-lowered source paths must never reach the handler"
    );
}

#[test]
fn bound_legacy_archive_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Archive`,
    // so a hand-built `Legacy(Archive)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Nested compound bodies stay raw and never reach this
    // gate.
    assert_bound_legacy_fails_closed(
        "ARCHIVE src dst.tar\n",
        "Archive",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_ARCHIVE,
    );
}

#[test]
fn bound_unarchive_serves_embedded_templates() {
    // Bound-Unarchive pin: the entry unit lowers `UNARCHIVE`
    // src/dst/cap paths once at bind; the test tampers all three
    // retained embeds and executes through the bound program, proving
    // dispatch serves the embeds rather than re-lowering the step
    // sources. Invalid-cap direction by design: the tampered cap
    // renders `"bogus"`, so the pin asserts the bad-max-bytes key
    // naming both served paths (a re-lowered run would carry the
    // valid `"1MB"` cap and the `log` spellings, failing later with
    // the unarchive key instead).
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        UNARCHIVE "arc-log-{{ $who }}.tar.gz" "out-log-{{ $who }}" --max-bytes 1MB
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper all three retained embeds in place: re-lowering the
    // step sources would unpack the `log` spellings under a valid
    // cap.
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let (src, dst, cap) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Unarchive {
                src,
                dst,
                max_bytes,
            } = &mut step.kind
            {
                Some((src, dst, max_bytes))
            } else {
                None
            }
        })
        .expect("unarchive lowers to BoundStep::Unarchive");
    for arg in [src, dst] {
        let super::type_binder::BoundArg::Template(template) = arg else {
            panic!("unarchive paths lower to templates");
        };
        let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
            panic!("first path part is the file literal");
        };
        *text = text.replace("-log-", "-served-");
    }
    let Some(cap) = cap else {
        panic!("unarchive cap lowers to Some");
    };
    let super::type_binder::BoundArg::Template(template) = cap else {
        panic!("unarchive cap lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("cap part is the byte-count literal");
    };
    assert_eq!(
        text, "1MB",
        "the flag spelling lowers verbatim before tampering"
    );
    *text = "bogus".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("tampered cap is not a byte count; the served paths name the failure");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_UNARCHIVE_BAD_MAX_BYTES,
        "served dispatch reaches the handler: {err:?}"
    );
    let text = format!("{err:#}");
    assert!(
        text.contains("arc-served-world.tar.gz") && text.contains("out-served-world"),
        "bound dispatch serves all three embedded templates, got {text}"
    );
    assert!(
        !text.contains("log"),
        "re-lowered source paths must never reach the handler"
    );
}

#[test]
fn bound_legacy_unarchive_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Unarchive`,
    // so a hand-built `Legacy(Unarchive)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Nested compound bodies stay raw and never reach this
    // gate.
    assert_bound_legacy_fails_closed(
        "UNARCHIVE src.tar.gz dst\n",
        "Unarchive",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_UNARCHIVE,
    );
}

#[test]
fn bound_copy_git_serves_embedded_templates() {
    // Bound-CopyGit pin: the entry unit lowers `COPY_GIT`
    // rev/src/dst paths once at bind; the test tampers all three
    // retained embeds and executes through the bound program, proving
    // dispatch serves the embeds rather than re-lowering the step
    // sources. Error-direction by design: MockFs rejects all git
    // copies (`fs.mock.git_copy_unsupported`), so the pin asserts the
    // failure message names the served rev plus both served paths (a
    // re-lowered run would render the `log` spellings). The
    // `--include-dirty` flag rides the static bool verbatim, asserted
    // on the lowered kind.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        COPY_GIT --include-dirty "rev-log-{{ $who }}" "src-log-{{ $who }}.txt" "dst-log-{{ $who }}.txt"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper all three retained embeds in place: re-lowering the step
    // sources would copy the `log` spellings.
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let (rev, from, to, include_dirty) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::CopyGit {
                rev,
                from,
                to,
                include_dirty,
            } = &mut step.kind
            {
                Some((rev, from, to, *include_dirty))
            } else {
                None
            }
        })
        .expect("copy_git lowers to BoundStep::CopyGit");
    assert!(
        include_dirty,
        "the --include-dirty flag copies verbatim into the bound kind"
    );
    for arg in [rev, from, to] {
        let super::type_binder::BoundArg::Template(template) = arg else {
            panic!("copy_git paths lower to templates");
        };
        let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
            panic!("first path part is the file literal");
        };
        *text = text.replace("-log-", "-served-");
    }
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("mockfs rejects git copies; the served spellings name the failure");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_COPY_GIT_FAILED,
        "served dispatch reaches the handler: {err:?}"
    );
    let text = format!("{err:#}");
    assert!(
        text.contains("rev-served-world")
            && text.contains("src-served-world.txt")
            && text.contains("dst-served-world.txt"),
        "bound dispatch serves all three embedded templates, got {text}"
    );
    assert!(
        !text.contains("log"),
        "re-lowered source paths must never reach the handler"
    );
}

#[test]
fn bound_legacy_copy_git_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `CopyGit`,
    // so a hand-built `Legacy(CopyGit)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Nested compound bodies stay raw and never reach this
    // gate.
    assert_bound_legacy_fails_closed(
        "COPY_GIT HEAD src.txt dst.txt\n",
        "CopyGit",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_COPY_GIT,
    );
}

#[test]
fn bound_copy_serves_embedded_templates() {
    // Bound-Copy pin: the entry unit lowers `COPY` from/to paths once
    // at bind; the test tampers both retained embeds and executes
    // through the bound program, proving dispatch serves the embeds
    // rather than re-lowering the step sources. Error-direction by
    // design: MockFs rejects all copies (`fs.mock.copy_unsupported`),
    // so the pin asserts the failure message names both served paths
    // (a re-lowered run would render the `log` spellings). The
    // workspace and host flags ride verbatim (`None`/`false`),
    // asserted on the lowered kind.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        COPY "src-log-{{ $who }}.txt" "dst-log-{{ $who }}.txt"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper both retained embeds in place: re-lowering the step
    // sources would name the `log` spellings.
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let (workspace, from_host, to_host, from, to) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Copy {
                from_workspace,
                from_host,
                to_host,
                from,
                to,
            } = &mut step.kind
            {
                Some((from_workspace, *from_host, *to_host, from, to))
            } else {
                None
            }
        })
        .expect("copy lowers to BoundStep::Copy");
    assert!(
        workspace.is_none(),
        "no workspace flag copies verbatim into the bound kind"
    );
    assert!(
        !from_host && !to_host,
        "host flags copy verbatim into the bound kind"
    );
    for arg in [from, to] {
        let super::type_binder::BoundArg::Template(template) = arg else {
            panic!("copy paths lower to templates");
        };
        let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
            panic!("first path part is the file literal");
        };
        *text = text.replace("-log-", "-served-");
    }
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    assert!(
        !bound[2].sync_env_needles(),
        "copy never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("mockfs rejects copies; the served spellings name the failure");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_COPY_FAILED,
        "served dispatch reaches the handler: {err:?}"
    );
    let text = format!("{err:#}");
    assert!(
        text.contains("src-served-world.txt") && text.contains("dst-served-world.txt"),
        "bound dispatch serves both embedded templates, got {text}"
    );
    assert!(
        !text.contains("log"),
        "re-lowered source paths must never reach the handler"
    );
}

#[test]
fn bound_copy_to_host_records_manifest() {
    // Bound-Copy transfer pin: a flagged `COPY --to-host` lowers with
    // the flag verbatim and dispatches through the shared
    // `copy_transfer_with` owner (never `handlers::copy`). The
    // parser only accepts flagged copies inside `REMOTE` bodies, so the
    // pin lowers a hand-built raw step, tampers the retained embeds,
    // and reuses the same lowered kind as the executed bound step:
    // the served pair lands on `push_manifest` with an empty snapshot.
    // A file-copy routing would fail with the copy key instead. Lazy
    // guards: outside guest mode the same shape fails with the
    // remote-guest key before evaluating its (unresolvable) paths,
    // and a `--from-host` acknowledgement in guest mode succeeds
    // without resolving at all.
    let raw = StepKind::Copy {
        from_workspace: None,
        from_host: false,
        to_host: true,
        from: oxdock_parser::Arg::String("guest-log.txt".to_string(), false),
        to: oxdock_parser::Arg::String("host-log.txt".to_string(), false),
    };
    let mut lowered = super::type_binder::lower_bound_steps(&[Step {
        guard: None,
        kind: raw,
        scope_enter: 0,
        scope_exit: 0,
        line: 0,
        col: 0,
    }]);
    let (from_host, to_host) = match &lowered[0].kind {
        super::type_binder::BoundStepKind::Copy {
            from_host, to_host, ..
        } => (*from_host, *to_host),
        other => panic!("flagged copy lowers to BoundStep::Copy, got {other:?}"),
    };
    assert!(
        !from_host && to_host,
        "the --to-host flag copies verbatim into the bound kind"
    );
    if let super::type_binder::BoundStepKind::Copy { from, to, .. } = &mut lowered[0].kind {
        for arg in [from, to] {
            let super::type_binder::BoundArg::Template(template) = arg else {
                panic!("copy paths lower to templates");
            };
            let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
                panic!("first path part is the file literal");
            };
            *text = text.replace("-log", "-served");
        }
    } else {
        unreachable!("matched Copy above");
    }
    assert!(
        !lowered[0].sync_env_needles(),
        "transfer copies never sync assertion needles"
    );
    let steps = crate::parse_script("ECHO \"hi\"\n").expect("parse ok");
    let bound = vec![super::type_binder::BoundStep {
        site: super::type_binder::DefSite::from_step(&steps[0]),
        guard: steps[0].guard.clone(),
        scope_enter: steps[0].scope_enter,
        scope_exit: steps[0].scope_exit,
        kind: lowered[0].kind.clone(),
    }];
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    state.io.set_remote_guest(true);
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("guest transfer records the manifest");
    assert_eq!(
        state.push_manifest,
        vec![(
            "guest-served.txt".to_string(),
            "host-served.txt".to_string()
        )],
        "bound dispatch routes through the shared transfer owner"
    );
    assert!(
        fs.snapshot().is_empty(),
        "transfer dispatch never writes guest files"
    );
    // Outside guest mode the guard precedes resolution: unresolvable
    // paths still fail with the guest key, never an arg error.
    let bad_arg = || {
        super::type_binder::BoundArg::Template(super::type_binder::BoundTemplate {
            parts: vec![super::type_binder::BoundTemplatePart::Expr {
                expr: super::type_binder::BoundExpr::Bare {
                    key: "missing".to_string(),
                },
            }],
        })
    };
    let outside = vec![super::type_binder::BoundStep {
        site: super::type_binder::DefSite::from_step(&steps[0]),
        guard: steps[0].guard.clone(),
        scope_enter: steps[0].scope_enter,
        scope_exit: steps[0].scope_exit,
        kind: super::type_binder::BoundStepKind::Copy {
            from_workspace: None,
            from_host: false,
            to_host: true,
            from: bad_arg(),
            to: bad_arg(),
        },
    }];
    let mut outer = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut outer, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut outer,
        process: &mut proc,
        bound: &outside,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("outside guest mode the transfer guard fires first");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_REMOTE_COPY_OUTSIDE_GUEST,
        "guard precedes path resolution: {err:?}"
    );
    // A `--from-host` acknowledgement in guest mode resolves nothing:
    // the same unresolvable paths succeed with an empty manifest.
    let from_host_only = vec![super::type_binder::BoundStep {
        site: super::type_binder::DefSite::from_step(&steps[0]),
        guard: steps[0].guard.clone(),
        scope_enter: steps[0].scope_enter,
        scope_exit: steps[0].scope_exit,
        kind: super::type_binder::BoundStepKind::Copy {
            from_workspace: None,
            from_host: true,
            to_host: false,
            from: bad_arg(),
            to: bad_arg(),
        },
    }];
    let mut guest = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut guest, &steps).expect("closure compiles");
    guest.io.set_remote_guest(true);
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut guest,
        process: &mut proc,
        bound: &from_host_only,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("from-host acknowledgement stays a zero-resolution no-op");
    assert!(
        guest.push_manifest.is_empty(),
        "from-host dispatch records nothing"
    );
}

#[test]
fn bound_legacy_copy_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Copy`,
    // so a hand-built `Legacy(Copy)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Nested compound bodies stay raw and never reach this
    // gate.
    assert_bound_legacy_fails_closed(
        "COPY src.txt dst.txt\n",
        "Copy",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_COPY,
    );
}

#[test]
fn bound_run_exec_serves_embedded_templates() {
    // Bound-RunExec pin: the entry unit lowers `RUN [...]` argv once
    // at bind (the parser emits every element as `Arg::Expr`, so
    // string elements lower to `BoundArg::Expr` literals and ride the
    // `expand_string` path, never `resolve_bound_arg`); the test
    // tampers the retained literal embed and executes through the
    // bound program, proving dispatch serves the embeds (plus the
    // shared `flatten_exec_value` owner for the list element) rather
    // than re-lowering the step sources. The mock manager records
    // argv runs, so the pin reads the recorded argv with no stdout
    // plumbing.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        LET $flags: LIST<STRING> = ["-v", "--all"]
        RUN ["echo", $flags, "hi-{{ $who }}-log"]
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained embed in place: re-lowering the step source
    // would record "hi-world-log", the embed records
    // "hi-world-served".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let argv = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::RunExec { argv } = &mut step.kind {
                Some(argv)
            } else {
                None
            }
        })
        .expect("run-exec lowers to BoundStep::RunExec");
    assert_eq!(
        argv.len(),
        3,
        "argv lowers element-wise, one bound arg each"
    );
    let super::type_binder::BoundArg::Expr(Expr::Literal(value)) = &mut argv[2] else {
        panic!("run-exec string element lowers to an expr literal");
    };
    let text = value
        .as_str()
        .expect("literal element holds a string")
        .to_string();
    assert!(
        text.contains("-log"),
        "the log spelling lives in the retained literal, got {text}"
    );
    *value = oxdock_parser::Value::string(text.replace("-log", "-served"));
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    assert!(
        !bound[3].sync_env_needles(),
        "run-exec never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run-exec succeeds");
    // Shell dispatch must not have been used.
    assert!(proc.recorded_runs().is_empty());
    let runs = proc.recorded_argv_runs();
    assert_eq!(runs.len(), 1, "one argv run reaches the manager");
    assert_eq!(
        runs[0].argv,
        vec!["echo", "-v", "--all", "hi-world-served"],
        "bound dispatch serves the embeds and flattens the list element"
    );
}

#[test]
fn bound_legacy_run_exec_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `RunExec`, so a hand-built `Legacy(RunExec)` at top-level bound
    // dispatch fails with the bound-legacy key instead of silently
    // running the raw arm. Nested compound bodies stay raw and never
    // reach this gate.
    assert_bound_legacy_fails_closed(
        "RUN [\"echo\", \"hi\"]\n",
        "RunExec",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_RUN_EXEC,
    );
}

#[test]
fn bound_list_append_serves_embedded_template() {
    // Bound-ListAppend pin: the entry unit lowers `LIST_APPEND` items
    // once at bind; the test tampers the retained template embed and
    // executes through the bound program, proving dispatch serves the
    // embed (plus the strict operand rule) rather than re-lowering the
    // step sources. The assertions stay in script, so the pin executes
    // the changed dispatch path end to end: the string item rides the
    // `Template` branch (tampered `-log` serves `-served`), while the
    // `$n` item rides the `Expr` branch (the typed `INT` survives, so
    // the strict `ASSERT_EQ` would fail on a stringified `"41"`).
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        LET $items: LIST<STRING> = []
        LIST_APPEND $items "first-{{ $who }}-log"
        LET $nums: LIST<INT> = []
        LET $n: INT = 41
        LIST_APPEND $nums $n
        LET $want_items: LIST<STRING> = ["first-world-served"]
        LET $want_nums: LIST<INT> = [41]
        ASSERT_EQ $items $want_items
        ASSERT_EQ $nums $want_nums
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained embed in place: re-lowering the step source
    // would append "first-world-log" and fail the trailing assertion.
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let mut seen = Vec::new();
    for step in bound.iter_mut() {
        let super::type_binder::BoundStepKind::ListAppend { list, item } = &mut step.kind else {
            continue;
        };
        seen.push(list.clone());
        if list == "items" {
            let super::type_binder::BoundArg::Template(template) = item else {
                panic!("string item lowers to a template");
            };
            let mut tampered = false;
            for part in &mut template.parts {
                if let super::type_binder::BoundTemplatePart::Lit { text } = part
                    && text.contains("-log")
                {
                    *text = text.replace("-log", "-served");
                    tampered = true;
                }
            }
            assert!(
                tampered,
                "the log spelling lives in a retained literal part"
            );
        }
    }
    assert_eq!(
        seen,
        vec!["items".to_string(), "nums".to_string()],
        "both appends lower with verbatim list names"
    );
    for step in bound.iter() {
        if matches!(
            step.kind,
            super::type_binder::BoundStepKind::ListAppend { .. }
        ) {
            assert!(
                !step.sync_env_needles(),
                "list-append never syncs assertion needles"
            );
        }
    }
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound list-appends run green past the strict assertions");
}

#[test]
fn bound_legacy_list_append_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `ListAppend`, so a hand-built `Legacy(ListAppend)` at top-level
    // bound dispatch fails with the bound-legacy key instead of
    // silently running the raw arm. A lone `LIST_APPEND` never compiles
    // (undefined `$items`), so the pin hand-holds the kind over a
    // compiling `ECHO` placeholder via the shared kind harness. Nested
    // compound bodies stay raw and never reach this gate.
    assert_bound_legacy_kind_fails_closed(
        StepKind::ListAppend {
            list: "items".to_string(),
            item: oxdock_parser::Arg::String("x".to_string(), false),
        },
        "ListAppend",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_LIST_APPEND,
    );
}

/// Tamper every literal span of a retained bound template: replaces
/// `from` with `to`, asserting at least one hit. Assert pins share this
/// so each operand slot proves embed-serve through one owner: a slot
/// the binder miswired never lowers to a template (or never contains
/// the marker) and fails here instead of silently passing.
fn tamper_bound_template(arg: &mut super::type_binder::BoundArg, from: &str, to: &str) {
    let super::type_binder::BoundArg::Template(template) = arg else {
        panic!("expected a template embed, got {arg:?}");
    };
    let mut tampered = false;
    for part in &mut template.parts {
        if let super::type_binder::BoundTemplatePart::Lit { text } = part
            && text.contains(from)
        {
            *text = text.replace(from, to);
            tampered = true;
        }
    }
    assert!(
        tampered,
        "the {from} spelling lives in a retained literal part"
    );
}

/// Tamper the template inside a retained bound assertion target: value
/// targets lower from strings, so a stream marker here is a binder bug
/// and fails closed instead of silently skipping the tamper.
fn tamper_bound_value_template(
    target: &mut super::type_binder::BoundAssertTarget,
    from: &str,
    to: &str,
) {
    let super::type_binder::BoundAssertTarget::Value(arg) = target else {
        panic!("string operand lowers to a value target");
    };
    tamper_bound_template(arg, from, to);
}

#[test]
fn bound_assert_eq_serves_embedded_template() {
    // Bound-AssertEq pin: the entry unit lowers both `actual` and
    // `expected` once at bind; the test tampers both retained embeds
    // and executes through the bound program, proving dispatch serves
    // both embeds rather than re-lowering the step sources. Two-phase
    // by construction: the untampered bound rejects with the value
    // mismatch key (load-bearing against no-op dispatch: a dropped arm
    // returns `Ok` here and fails the `expect_err`), and the tampered
    // bound runs green (serving either slot stale keeps the mismatch
    // and fails the `expect`).
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        ASSERT_EQ "A-{{ $who }}-log" "B-{{ $who }}-log"
    "#})
    .expect("parse ok");
    let mut state = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Phase 1: the untampered renders differ, so the assert rejects.
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    assert!(
        !bound[2].sync_env_needles(),
        "assert-eq never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("untampered renders differ, so the assert rejects");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_ASSERT_VALUE_MISMATCH,
        "the rejection names the value mismatch: {err:?}"
    );
    // Tamper both retained embeds in place: converging the static
    // prefixes makes the served renders equal.
    let retained = Arc::get_mut(&mut state.closure).expect("retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let (actual, expected) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::AssertEq {
                actual, expected, ..
            } = &mut step.kind
            {
                Some((actual, expected))
            } else {
                None
            }
        })
        .expect("assert-eq lowers to BoundStep::AssertEq");
    tamper_bound_value_template(actual, "A-", "C-");
    let Some(expected) = expected else {
        panic!("expected lowers alongside actual");
    };
    tamper_bound_template(expected, "B-", "C-");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    // Phase 2: a fresh state runs the tampered bound green.
    let mut served = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut served, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut served,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound assert-eq serves both embedded templates");
}

#[test]
fn bound_legacy_assert_eq_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `AssertEq`, so a hand-built `Legacy(AssertEq)` at top-level bound
    // dispatch fails with the bound-legacy key instead of silently
    // running the raw arm. Nested compound bodies stay raw and never
    // reach this gate.
    assert_bound_legacy_fails_closed(
        "ASSERT_EQ \"a\" \"a\"\n",
        "AssertEq",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_ASSERT_EQ,
    );
}

#[test]
fn bound_assert_ne_serves_embedded_template() {
    // Bound-AssertNe pin: the entry unit lowers both `actual` and
    // `expected` once at bind; the test tampers the two retained embeds
    // sequentially and executes through the bound program, proving
    // dispatch serves each embed rather than re-lowering the step
    // sources. Three phases pin each slot individually (polarity makes
    // a two-phase proof impossible: from equal renders, any single
    // stale slot still differs and passes, so convergence and
    // divergence must be observed in separate steps): phase 1 rejects
    // the untampered equal pair (load-bearing against no-op dispatch),
    // phase 2 diverges `actual` alone and runs green (serving `actual`
    // stale keeps the pair equal and fails the `expect`), phase 3
    // converges `expected` onto the tampered `actual` and rejects again
    // (serving `expected` stale keeps the pair diverged and fails the
    // `expect_err`).
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        ASSERT_NE "A-{{ $who }}-log" "A-{{ $who }}-log"
    "#})
    .expect("parse ok");
    let mut state = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Phase 1: the untampered renders are equal, so the assert rejects.
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    assert!(
        !bound[2].sync_env_needles(),
        "assert-ne never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("untampered renders are equal, so the assert rejects");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_ASSERT_VALUE_UNEXPECTED_EQUAL,
        "the rejection names the unexpected equal: {err:?}"
    );
    // Phase 2: tamper `actual` alone. The served renders diverge, so a
    // fresh state runs green; a stale `actual` stays equal and fails.
    let retained = Arc::get_mut(&mut state.closure).expect("retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let actual = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::AssertNe { actual, .. } = &mut step.kind {
                Some(actual)
            } else {
                None
            }
        })
        .expect("assert-ne lowers to BoundStep::AssertNe");
    tamper_bound_value_template(actual, "A-", "C-");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut diverged = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut diverged, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut diverged,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("diverged actual serves the embedded template");
    // Phase 3: tamper `expected` onto the tampered `actual`. The served
    // renders converge, so a fresh state rejects again; a stale
    // `expected` stays diverged and fails the `expect_err`.
    let retained = Arc::get_mut(&mut state.closure).expect("retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let expected = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::AssertNe { expected, .. } = &mut step.kind {
                Some(expected)
            } else {
                None
            }
        })
        .expect("assert-ne lowers to BoundStep::AssertNe");
    let Some(expected) = expected else {
        panic!("expected lowers alongside actual");
    };
    tamper_bound_template(expected, "A-", "C-");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut converged = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut converged, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut converged,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("converged renders are equal, so the assert rejects");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_ASSERT_VALUE_UNEXPECTED_EQUAL,
        "the rejection names the unexpected equal: {err:?}"
    );
}

#[test]
fn bound_legacy_assert_ne_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `AssertNe`, so a hand-built `Legacy(AssertNe)` at top-level bound
    // dispatch fails with the bound-legacy key instead of silently
    // running the raw arm. Nested compound bodies stay raw and never
    // reach this gate.
    assert_bound_legacy_fails_closed(
        "ASSERT_NE \"a\" \"b\"\n",
        "AssertNe",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_ASSERT_NE,
    );
}

#[test]
fn bound_assert_contains_serves_embedded_needle() {
    // Bound-AssertContains pin: the entry unit lowers both `haystack`
    // and `needle` once at bind; the test tampers both retained embeds
    // and executes through the bound program, proving dispatch serves
    // both embeds rather than re-lowering the step sources. Two-phase
    // by construction: the untampered needle appears nowhere in the
    // untampered haystack, so the assert rejects with the str mismatch
    // key (load-bearing against no-op dispatch), and the tampered pair
    // matches (serving either slot stale keeps the needle absent and
    // fails the `expect`).
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        ASSERT_CONTAINS "prefix-{{ $who }}-A-log-suffix" "{{ $who }}-B-log"
    "#})
    .expect("parse ok");
    let mut state = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Phase 1: the untampered needle is absent, so the assert rejects.
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    assert!(
        !bound[2].sync_env_needles(),
        "assert-contains never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("untampered needle is absent, so the assert rejects");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_ASSERT_CONTAINS_STR_MISMATCH,
        "the rejection names the str mismatch: {err:?}"
    );
    // Tamper both retained embeds in place: converging the markers
    // makes the served needle a substring of the served haystack.
    let retained = Arc::get_mut(&mut state.closure).expect("retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let (haystack, needle) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::AssertContains { haystack, needle } =
                &mut step.kind
            {
                Some((haystack, needle))
            } else {
                None
            }
        })
        .expect("assert-contains lowers to BoundStep::AssertContains");
    tamper_bound_value_template(haystack, "A-log", "C");
    tamper_bound_template(needle, "B-log", "C");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    // Phase 2: a fresh state runs the tampered bound green.
    let mut served = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut served, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut served,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound assert-contains serves both embedded templates");
}

#[test]
fn bound_legacy_assert_contains_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `AssertContains`, so a hand-built `Legacy(AssertContains)` at
    // top-level bound dispatch fails with the bound-legacy key instead
    // of silently running the raw arm. Nested compound bodies stay raw
    // and never reach this gate.
    assert_bound_legacy_fails_closed(
        "ASSERT_CONTAINS \"haystack\" \"needle\"\n",
        "AssertContains",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_ASSERT_CONTAINS,
    );
}

#[test]
fn bound_expand_serves_embedded_templates() {
    // Bound-Expand pin: the entry unit lowers the `path` plus every
    // override value once at bind; the test tampers both retained
    // embeds and executes through the bound program, proving dispatch
    // serves both embeds rather than re-lowering the step sources.
    // Single tampered phase is load-bearing three ways: a no-op
    // dispatch writes nothing (the `expect` on the exact expansion
    // fails), a stale `path` expands the `[log]` file, and a stale
    // override renders the `log` value (both fail the `served`
    // asserts).
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $who: STRING = "world"
        WRITE "tmpl-log-world.txt" "Hello \{{ env:NAME }} [log]!"
        WRITE "tmpl-served-world.txt" "Hello \{{ env:NAME }} [served]!"
        EXPAND "tmpl-log-{{ $who }}.txt" NAME="hi-{{ $who }}-log"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper both retained embeds in place: re-lowering the step
    // sources would expand the `log` file with the `log` value.
    let retained = Arc::get_mut(&mut state.closure).expect("retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    assert!(
        !bound
            .iter()
            .find(|step| { matches!(&step.kind, super::type_binder::BoundStepKind::Expand { .. }) })
            .expect("expand step present")
            .sync_env_needles(),
        "expand never syncs assertion needles"
    );
    let (path, overrides) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Expand { path, overrides } = &mut step.kind {
                Some((path, overrides))
            } else {
                None
            }
        })
        .expect("expand lowers to BoundStep::Expand");
    let Some(path) = path else {
        panic!("expand path lowers to Some");
    };
    tamper_bound_template(path, "-log", "-served");
    let (_, value) = overrides
        .iter_mut()
        .find(|(key, _)| key == "NAME")
        .expect("NAME override retained");
    tamper_bound_template(value, "-log", "-served");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    // A fresh state runs the tampered bound: both setup WRITEs are
    // bound too, so the served files exist before the served EXPAND.
    let mut served = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut served, &steps).expect("closure compiles");
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut served,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound expand serves both embedded templates");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert!(
        rendered.contains("hi-world-served"),
        "bound dispatch serves the override embed, got {rendered:?}"
    );
    assert!(
        rendered.contains("[served]"),
        "bound dispatch serves the path embed, got {rendered:?}"
    );
    assert!(
        !rendered.contains("log"),
        "re-lowered sources must never reach the handler, got {rendered:?}"
    );
}

#[test]
fn bound_legacy_expand_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `Expand`, so a hand-built `Legacy(Expand)` at top-level bound
    // dispatch fails with the bound-legacy key instead of silently
    // running the raw arm. Nested compound bodies stay raw and never
    // reach this gate.
    assert_bound_legacy_fails_closed(
        "EXPAND tmpl.txt\n",
        "Expand",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_EXPAND,
    );
}

#[test]
fn bound_bind_serves_expr() {
    // Bound-Bind pin: the var, declared type, and const flag copy
    // verbatim (the `Expr` rides through unlowered, so there is no
    // embed to tamper) and dispatch declares both bindings: the
    // trailing bound `WRITE` proves the values land under the
    // verbatim names. Covers `LET` plus `CONST` in one pin.
    let steps = crate::parse_script(indoc! {r#"
        LET $x: STRING = "log"
        CONST $K: STRING = "served"
        WRITE out.txt "{{ $x }}-{{ $K }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let binds: Vec<(String, String, bool)> = bound
        .iter()
        .filter_map(|step| {
            if let super::type_binder::BoundStepKind::Bind {
                var,
                decl_type,
                is_const,
                ..
            } = &step.kind
            {
                Some((var.clone(), decl_type.clone(), *is_const))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        binds,
        vec![
            ("x".to_string(), "STRING".to_string(), false),
            ("K".to_string(), "STRING".to_string(), true),
        ],
        "bind var, type, and const flag copy verbatim into the bound kind",
    );
    assert!(
        !bound[0].sync_env_needles() && !bound[1].sync_env_needles(),
        "bind never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound bind dispatches");
    assert_eq!(
        file_content(&fs.snapshot(), "out.txt"),
        b"log-served",
        "bound dispatch declares both bindings under their verbatim names"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns ASYNC worker threads; thread scheduling under Miri isolation is nondeterministic"
)]
fn bound_bind_await_joins_task() {
    // Bound-BindAwait pin: the out var, declared type, const flag,
    // and task var copy verbatim and dispatch joins the task before
    // binding its return value. The trailing bound `WRITE` proves the
    // joined value lands under the verbatim out name; a no-op
    // dispatch leaves `$got` unbound and the write fails.
    let steps = crate::parse_script(indoc! {r#"
        LET $t: HANDLE<STRING> = ASYNC {
            RETURN "served"
        }
        LET $got: STRING = AWAIT $t
        WRITE out.txt "{{ $got }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let (var, decl_type, is_const, task_var) = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::BindAwait {
                var,
                decl_type,
                is_const,
                task_var,
            } = &step.kind
            {
                Some((var.clone(), decl_type.clone(), *is_const, task_var.clone()))
            } else {
                None
            }
        })
        .expect("bind-await lowers to BoundStepKind::BindAwait");
    assert_eq!(var, "got", "bind-await out var copies verbatim");
    assert_eq!(decl_type, "STRING", "bind-await type copies verbatim");
    assert!(!is_const, "let bind-await stays non-const");
    assert_eq!(task_var, "t", "bind-await task var copies verbatim");
    assert!(
        !bound[1].sync_env_needles(),
        "bind-await never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound bind-await dispatches");
    assert_eq!(
        file_content(&fs.snapshot(), "out.txt"),
        b"served",
        "bound dispatch joins the task and binds its return value"
    );
}

#[test]
fn bound_legacy_bind_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around a
    // `Bind` with an expression rhs, so a hand-held `Legacy(Bind)`
    // at top-level bound dispatch fails with the bound-legacy key
    // instead of silently running the raw arm. Rides the shared
    // hand-held harness (a lone `LET` still parses, but the harness
    // keeps bind pins beside `Set`/`Await` without a second script).
    assert_bound_legacy_kind_fails_closed(
        StepKind::Bind {
            var: "x".to_string(),
            decl_type: "STRING".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Literal(
                oxdock_parser::Value::string("hi".to_string()),
            )),
        },
        "Bind",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_BIND,
    );
}

#[test]
fn bound_legacy_bind_await_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around a
    // `Bind` with an await-capture rhs, so a hand-held
    // `Legacy(Bind)` of that shape at top-level bound dispatch fails
    // with the bind-await key instead of silently running the raw
    // arm. Rides the shared hand-held harness (a lone
    // `LET $o = AWAIT $t` names no declared task, so it cannot
    // compile alone).
    assert_bound_legacy_kind_fails_closed(
        StepKind::Bind {
            var: "got".to_string(),
            decl_type: "STRING".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Await {
                task_var: "t".to_string(),
            },
        },
        "BindAwait",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_BIND_AWAIT,
    );
}

#[test]
fn bound_bind_capture_serves_sink_embed() {
    // Bound-BindCapture sink pin: the header plus single command lower
    // once; dispatch captures the inner stdout through the bound
    // single-kind dispatcher. The test tampers the retained inner
    // `ECHO` embed (raw still renders "hi world") and executes,
    // proving dispatch serves the bound inner rather than re-lowering
    // raw. A lowering neuter emitting `Legacy` fails closed at the new
    // gate; a skip neuter leaves `$got` unbound and the trailing write
    // fails.
    let steps = crate::parse_script(indoc! {r#"
        LET $got: STRING = ECHO "hi world"
        WRITE out.txt "{{ $got }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let capture = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::BindCapture {
                var,
                decl_type,
                is_const,
                cmd,
            } = &mut step.kind
            {
                Some((var, decl_type, is_const, cmd.as_mut()))
            } else {
                None
            }
        })
        .expect("capture lowers to BoundStepKind::BindCapture");
    assert_eq!(capture.0.as_str(), "got", "capture var copies verbatim");
    assert_eq!(capture.1.as_str(), "STRING", "capture type copies verbatim");
    assert!(!*capture.2, "let capture stays non-const");
    let super::type_binder::BoundStepKind::Echo(arg) = capture.3 else {
        panic!("capture inner lowers to bound Echo, got {:?}", capture.3);
    };
    tamper_bound_template(arg, "hi world", "tampered world");
    assert!(
        !bound[0].sync_env_needles(),
        "capture never syncs assertion needles"
    );
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound capture dispatches");
    assert_eq!(
        file_content(&fs.snapshot(), "out.txt"),
        b"tampered world\n",
        "bound dispatch serves the bound capture inner"
    );
}

#[test]
fn bound_bind_capture_serves_call_return() {
    // Bound-BindCapture call pin: the `CALL` fast path (under a
    // single-`TIMEOUT` layer, the only direct shape that parses a
    // function call as a capture command) binds the `RETURN` payload
    // (not captured stdout) through the shared call owner. The test
    // tampers the retained bound call arg inside the timeout body
    // (raw still renders "hi world") and executes, proving the fast
    // path serves bound args plus the bound deadline. A lowering
    // neuter fails closed; a skip neuter leaves `$got` unbound.
    let steps = crate::parse_script(indoc! {r#"
        FUNC GREET($who: STRING): STRING {
            RETURN $who
        }
        LET $got: STRING = TIMEOUT 10s GREET("hi world")
        WRITE out.txt "{{ $got }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let capture = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::BindCapture { cmd, .. } = &mut step.kind
                && let super::type_binder::BoundStepKind::Timeout { body, .. } = cmd.as_mut()
                && let Some(inner) = body.first_mut()
                && let super::type_binder::BoundStepKind::Call { name, args } = &mut inner.kind
            {
                Some((name, args))
            } else {
                None
            }
        })
        .expect("capture timeout call lowers to bound Call inner");
    assert!(
        capture.0.ends_with("GREET"),
        "capture call keeps its name, got {}",
        capture.0
    );
    assert_eq!(capture.1.len(), 1, "capture call keeps its arity");
    capture.1[0] =
        oxdock_parser::Expr::Literal(oxdock_parser::Value::string("tampered world".to_string()));
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound capture call dispatches");
    assert_eq!(
        file_content(&fs.snapshot(), "out.txt"),
        b"tampered world",
        "bound dispatch serves the bound capture call args"
    );
}

#[test]
fn bound_legacy_bind_capture_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around a
    // `Bind` with a capture rhs, so a hand-held `Legacy(Bind)` of that
    // shape at top-level bound dispatch fails with the bind-capture key
    // instead of silently running the raw arm. Rides the shared
    // hand-held harness (the lone capture names no special task, but
    // the harness keeps bind pins beside `Set`/`Await` without a second
    // script).
    assert_bound_legacy_kind_fails_closed(
        StepKind::Bind {
            var: "got".to_string(),
            decl_type: "STRING".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Capture(Box::new(StepKind::Echo("hi".into()))),
        },
        "BindCapture",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_BIND_CAPTURE,
    );
}

/// Execute hand-built migrated bound steps over a same-length `ECHO`
/// placeholder: stray flow signals never compile at top level (the
/// static walk rejects them where execution would), so these pins
/// bypass the binder and prove the dispatch arm plus `Flow`
/// propagation directly. One owner, so the three flow-signal pins
/// share setup instead of copy-pasting the harness.
fn run_handbuilt_bound(kinds: Vec<super::type_binder::BoundStepKind>) -> super::steps::Flow {
    let script = kinds.iter().map(|_| "ECHO \"hi\"\n").collect::<String>();
    let steps = crate::parse_script(&script).expect("parse ok");
    let bound: Vec<super::type_binder::BoundStep> = steps
        .iter()
        .zip(kinds)
        .map(|(raw, kind)| super::type_binder::BoundStep {
            site: super::type_binder::DefSite::from_step(raw),
            guard: raw.guard.clone(),
            scope_enter: raw.scope_enter,
            scope_exit: raw.scope_exit,
            kind,
        })
        .collect();
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("hand-built migrated step dispatches")
}

#[test]
fn bound_break_propagates_flow() {
    // Bound-Break pin: the unit marker carries zero payload and
    // dispatch propagates `Flow::Break` with the bound index, exactly
    // like raw. Lowering pins the binder arm on a parsed `WHILE` body
    // (stray top-level `BREAK` never compiles, so the slice lowers
    // directly); dispatch runs hand-built over an `ECHO` placeholder.
    // A no-op dispatch returning `Done` would run green instead of
    // propagating, failing the `matches!`.
    let steps = crate::parse_script(indoc! {r#"
        LET $n: INT = 0
        WHILE $n < 3 {
            BREAK
        }
    "#})
    .expect("parse ok");
    let body = match &steps[1].kind {
        StepKind::While { body, .. } => body.clone(),
        other => panic!("expected WHILE, got {other:?}"),
    };
    let lowered = super::type_binder::lower_bound_steps(&body);
    assert!(
        matches!(lowered[0].kind, super::type_binder::BoundStepKind::Break),
        "break lowers to BoundStepKind::Break",
    );
    assert!(
        !lowered[0].sync_env_needles(),
        "break never syncs assertion needles"
    );
    let flow = run_handbuilt_bound(vec![super::type_binder::BoundStepKind::Break]);
    assert!(
        matches!(flow, super::steps::Flow::Break { idx: 0 }),
        "bound dispatch propagates Break with the step index, got {flow:?}",
    );
}

#[test]
fn bound_continue_propagates_flow() {
    // Bound-Continue pin: mirrors the Break pin one for one (unit
    // marker, zero payload, `Flow::Continue` with the bound index).
    // A no-op dispatch returning `Done` would run green instead of
    // propagating, failing the `matches!`.
    let steps = crate::parse_script(indoc! {r#"
        LET $n: INT = 0
        WHILE $n < 3 {
            CONTINUE
        }
    "#})
    .expect("parse ok");
    let body = match &steps[1].kind {
        StepKind::While { body, .. } => body.clone(),
        other => panic!("expected WHILE, got {other:?}"),
    };
    let lowered = super::type_binder::lower_bound_steps(&body);
    assert!(
        matches!(lowered[0].kind, super::type_binder::BoundStepKind::Continue),
        "continue lowers to BoundStepKind::Continue",
    );
    assert!(
        !lowered[0].sync_env_needles(),
        "continue never syncs assertion needles"
    );
    let flow = run_handbuilt_bound(vec![super::type_binder::BoundStepKind::Continue]);
    assert!(
        matches!(flow, super::steps::Flow::Continue { idx: 0 }),
        "bound dispatch propagates Continue with the step index, got {flow:?}",
    );
}

#[test]
fn bound_return_serves_expr() {
    // Bound-Return pin: the `expr` lowers once via `lower_bound_steps`
    // on a parsed `FUNC` body and the *lowered* kind executes
    // hand-placed over an `ECHO` placeholder, so lowering and dispatch
    // stay wired in one pin (`is_bare` is display-only: bare `RETURN`
    // synthesizes the empty-string expr at parse, and raw dispatch
    // ignores the flag too). A leading bound `Bind` declares `$who`
    // so the returned value proves evaluation against live state (a
    // hardcoded-value neuter, or a lowering neuter swapping the expr
    // for a dummy literal, fails the `assert_eq!`).
    let steps = crate::parse_script(indoc! {r#"
        FUNC PICK($who: STRING): STRING {
            RETURN $who
        }
    "#})
    .expect("parse ok");
    let body = match &steps[0].kind {
        StepKind::FuncDef { body, .. } => body.clone(),
        other => panic!("expected FUNC, got {other:?}"),
    };
    let lowered = super::type_binder::lower_bound_steps(&body);
    assert!(
        matches!(
            lowered[0].kind,
            super::type_binder::BoundStepKind::Return { .. }
        ),
        "return lowers to BoundStepKind::Return",
    );
    assert!(
        !lowered[0].sync_env_needles(),
        "return never syncs assertion needles"
    );
    let flow = run_handbuilt_bound(vec![
        super::type_binder::BoundStepKind::Bind {
            var: "who".to_string(),
            decl_type: "STRING".to_string(),
            is_const: false,
            expr: oxdock_parser::Expr::Literal(oxdock_parser::Value::string("world".to_string())),
        },
        lowered[0].kind.clone(),
    ]);
    match flow {
        super::steps::Flow::Return { idx, value } => {
            assert_eq!(idx, 1, "return carries its bound index");
            assert_eq!(
                value,
                oxdock_parser::Value::string("world".to_string()),
                "bound dispatch evaluates the return expr against live state",
            );
        }
        other => panic!("expected Flow::Return, got {other:?}"),
    }
}

#[test]
fn bound_legacy_break_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `Break`, so a hand-held `Legacy(Break)` at top-level bound
    // dispatch fails with the bound-legacy key instead of silently
    // running the raw arm. Rides the shared hand-held harness (a
    // lone `BREAK` never compiles at top level).
    assert_bound_legacy_kind_fails_closed(
        StepKind::Break,
        "Break",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_BREAK,
    );
}

#[test]
fn bound_legacy_continue_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `Continue`, so a hand-held `Legacy(Continue)` at top-level
    // bound dispatch fails with the bound-legacy key instead of
    // silently running the raw arm. Rides the shared hand-held
    // harness (a lone `CONTINUE` never compiles at top level).
    assert_bound_legacy_kind_fails_closed(
        StepKind::Continue,
        "Continue",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_CONTINUE,
    );
}

#[test]
fn bound_legacy_return_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `Return`, so a hand-held `Legacy(Return)` at top-level bound
    // dispatch fails with the bound-legacy key instead of silently
    // running the raw arm. Rides the shared hand-held harness (a
    // lone `RETURN` never compiles at top level).
    assert_bound_legacy_kind_fails_closed(
        StepKind::Return {
            expr: Box::new(oxdock_parser::Expr::Literal(oxdock_parser::Value::string(
                "hi".to_string(),
            ))),
            is_bare: false,
        },
        "Return",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_RETURN,
    );
}

#[test]
fn bound_isolated_serves_inner_embed() {
    // Bound-Isolated pin: the first recursive body. Lowering maps the
    // body through the same owner, so the retained inner `Echo`
    // carries its pre-lowered embed; the test tampers it and executes
    // through the bound program, proving inner dispatch serves the
    // embed rather than re-lowering or running the raw body. A
    // lowering neuter emitting `Legacy(Isolated)` fails closed at the
    // new gate instead of running; a dispatch neuter skipping the
    // bound body serves the untampered text.
    let steps = crate::parse_script(indoc! {r#"
        ISOLATED {
            ECHO "hi world"
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained inner embed: the raw body still renders
    // "hi world", the bound body serves "tampered world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let echo = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Isolated { body } = &mut step.kind {
                body.iter_mut().find_map(|inner| {
                    if let super::type_binder::BoundStepKind::Echo(arg) = &mut inner.kind {
                        Some(arg)
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        })
        .expect("isolated body lowers its echo");
    let super::type_binder::BoundArg::Template(template) = echo else {
        panic!("echo string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first part is the greeting literal");
    };
    *text = "tampered world".to_string();
    let outer_sync = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Isolated { .. } = &step.kind {
                Some(step.sync_env_needles())
            } else {
                None
            }
        })
        .expect("isolated lowers to BoundStepKind::Isolated");
    assert!(!outer_sync, "isolated never syncs assertion needles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\n",
        "bound dispatch serves the retained inner embed"
    );
}

#[test]
fn bound_isolated_propagates_flow() {
    // Bound-Isolated Flow pin: the inner executor returns its flow
    // unexamined, mirroring raw. Compiles `ISOLATED { ECHO "hi" }`,
    // asserts lowering produced the inner `Echo` (not `Legacy`), then
    // swaps the inner kind for `Break` and asserts `Flow::Break`
    // propagates out of the bound `Isolated` with the inner index. A
    // top-level `BREAK` never compiles and loop bodies stay raw, so
    // the inner signal is placed by hand; lowering of `Break` itself
    // rides the B20 pin. A swallow neuter (`Ok(Flow::Done)` at the
    // dispatch arm) runs green instead of propagating and fails the
    // `matches!`.
    let steps = crate::parse_script(indoc! {r#"
        ISOLATED {
            ECHO "hi"
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let body = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Isolated { body } = &mut step.kind {
                Some(body)
            } else {
                None
            }
        })
        .expect("isolated lowers to BoundStepKind::Isolated");
    assert!(
        matches!(body[0].kind, super::type_binder::BoundStepKind::Echo(_)),
        "isolated body lowers its echo before the flow swap",
    );
    body[0].kind = super::type_binder::BoundStepKind::Break;
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    assert!(
        matches!(flow, super::steps::Flow::Break { idx: 0 }),
        "bound dispatch propagates the inner break unexamined, got {flow:?}",
    );
}

#[test]
fn bound_legacy_isolated_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `Isolated`, so a hand-built `Legacy(Isolated)` at top-level
    // bound dispatch fails with the bound-legacy key instead of
    // silently running the raw arm. Rides the shared script harness
    // (a lone `ISOLATED` block compiles at top level).
    assert_bound_legacy_fails_closed(
        indoc! {r#"
            ISOLATED {
                ECHO "hi"
            }
        "#},
        "Isolated",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_ISOLATED,
    );
}

#[test]
fn bound_while_serves_inner_embed() {
    // Bound-While serve pin: the second recursive body. Lowering maps
    // the condition once plus the body through the same owner, so the
    // retained inner `Echo` carries its pre-lowered embed; the test
    // tampers it and executes through the bound program, proving inner
    // dispatch serves the embed rather than re-lowering or running the
    // raw body. The counter exits after one turn, so exactly one
    // tampered line proves the loop ran the bound body (a dispatch
    // neuter skipping the body emits empty output; a lowering neuter
    // emitting `Legacy(While)` fails closed at the new gate).
    let steps = crate::parse_script(indoc! {r#"
        LET $n: INT = 0
        WHILE $n < 1 {
            ECHO "hi world"
            $n = $n + 1
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained inner embed: the raw body still renders
    // "hi world", the bound body serves "tampered world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let echo = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::While { body, .. } = &mut step.kind {
                body.iter_mut().find_map(|inner| {
                    if let super::type_binder::BoundStepKind::Echo(arg) = &mut inner.kind {
                        Some(arg)
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        })
        .expect("while body lowers its echo");
    let super::type_binder::BoundArg::Template(template) = echo else {
        panic!("echo string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first part is the greeting literal");
    };
    *text = "tampered world".to_string();
    let outer_sync = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::While { .. } = &step.kind {
                Some(step.sync_env_needles())
            } else {
                None
            }
        })
        .expect("while lowers to BoundStepKind::While");
    assert!(!outer_sync, "while never syncs assertion needles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\n",
        "bound dispatch serves the retained inner embed exactly once"
    );
}

#[test]
fn bound_while_consumes_break() {
    // Bound-While break pin: `BREAK` inside the loop exits the loop,
    // yielding `Done` (consumed, never propagated), exactly like raw.
    // Parses `WHILE` with a natural `BREAK` body, so lowering and the
    // consume mapping stay wired in one pin with no hand placement
    // (lowering of `Break` itself rides the B20 pin). A propagate
    // neuter returning the inner `Break` fails the `matches!`; a
    // skip-body neuter stays green here and fails only the serve pin.
    let steps = crate::parse_script(indoc! {r#"
        LET $n: INT = 0
        WHILE $n < 3 {
            BREAK
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let inner_is_break = bound.iter().any(|step| {
        if let super::type_binder::BoundStepKind::While { body, .. } = &step.kind {
            body.iter()
                .any(|inner| matches!(inner.kind, super::type_binder::BoundStepKind::Break))
        } else {
            false
        }
    });
    assert!(inner_is_break, "while body lowers its break");
    assert!(
        !bound[1].sync_env_needles(),
        "while never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    assert!(
        matches!(flow, super::steps::Flow::Done),
        "bound dispatch consumes the inner break into Done, got {flow:?}",
    );
}

#[test]
fn bound_while_propagates_return() {
    // Bound-While return pin: `RETURN` inside the loop propagates out
    // unexamined, mirroring raw. Compiles `WHILE $n < 3 { ECHO "hi" }`,
    // asserts lowering produced the inner `Echo` (not `Legacy`), then
    // swaps the inner kind for `Return` and asserts `Flow::Return`
    // escapes the bound `While` with its value. A top-level `RETURN`
    // never compiles and loop bodies stay raw until this slice, so the
    // signal is placed by hand while lowering of `Return` rides the
    // B20 pin. A swallow neuter mapping `Return` to loop-exit runs
    // green instead of propagating and fails the `matches!`.
    let steps = crate::parse_script(indoc! {r#"
        LET $n: INT = 0
        WHILE $n < 3 {
            ECHO "hi"
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let body = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::While { body, .. } = &mut step.kind {
                Some(body)
            } else {
                None
            }
        })
        .expect("while lowers to BoundStepKind::While");
    assert!(
        matches!(body[0].kind, super::type_binder::BoundStepKind::Echo(_)),
        "while body lowers its echo before the return swap",
    );
    body[0].kind = super::type_binder::BoundStepKind::Return {
        expr: oxdock_parser::Expr::Literal(oxdock_parser::Value::int(42)),
    };
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    match flow {
        super::steps::Flow::Return { idx, value } => {
            assert_eq!(idx, 0, "return carries its inner bound index");
            assert_eq!(
                value,
                oxdock_parser::Value::int(42),
                "bound dispatch propagates the inner return value"
            );
        }
        other => panic!("expected Flow::Return, got {other:?}"),
    }
}

#[test]
fn bound_legacy_while_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `While`, so a hand-built `Legacy(While)` at top-level bound
    // dispatch fails with the bound-legacy key instead of silently
    // running the raw arm. Rides the shared script harness (a lone
    // `WHILE` loop compiles at top level; the `BREAK` body keeps it
    // finite under raw dispatch).
    assert_bound_legacy_fails_closed(
        indoc! {r#"
            WHILE true {
                BREAK
            }
        "#},
        "While",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_WHILE,
    );
}

#[test]
fn bound_if_serves_winning_branch_embed() {
    // Bound-If serve pin: the third recursive body. Lowering maps the
    // head guard plus every branch (each `ELSE IF` guard and body, the
    // `ELSE` body) through the same owner; the head guard is false and
    // the first `ELSE IF` guard is true, so selection takes the middle
    // branch and the test tampers its retained inner embed, proving
    // inner dispatch serves the embed rather than re-lowering or
    // running the raw body. A lowering neuter emitting `Legacy(If)`
    // fails closed at the new gate; a dispatch neuter skipping the
    // body emits empty output; a selection neuter taking the wrong
    // branch serves untampered text.
    let steps = crate::parse_script(indoc! {r#"
        IF false {
            ECHO "then"
        } ELSE IF true {
            ECHO "hi world"
        } ELSE {
            ECHO "else"
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained winning-branch embed: the raw body still
    // renders "hi world", the bound body serves "tampered world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let echo = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::If { else_ifs, .. } = &mut step.kind {
                else_ifs.iter_mut().find_map(|branch| {
                    branch.body.iter_mut().find_map(|inner| {
                        if let super::type_binder::BoundStepKind::Echo(arg) = &mut inner.kind {
                            Some(arg)
                        } else {
                            None
                        }
                    })
                })
            } else {
                None
            }
        })
        .expect("else-if branch lowers its echo");
    let super::type_binder::BoundArg::Template(template) = echo else {
        panic!("echo string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first part is the greeting literal");
    };
    *text = "tampered world".to_string();
    let outer_sync = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::If { .. } = &step.kind {
                Some(step.sync_env_needles())
            } else {
                None
            }
        })
        .expect("if lowers to BoundStepKind::If");
    assert!(!outer_sync, "if never syncs assertion needles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\n",
        "bound dispatch serves the winning branch embed"
    );
}

#[test]
fn bound_if_serves_else_fallback() {
    // Bound-If else pin: every guard is false, so selection falls back
    // to `ELSE`. The test tampers the retained `ELSE` embed to
    // `tampered world` and asserts it, proving the `None` arm serves
    // the bound body rather than re-lowering or running the raw body
    // (a raw-runner copy-paste in the `None` arm serves untampered
    // text and fails the assert). A selection neuter taking `THEN`
    // unconditionally serves the wrong text.
    let steps = crate::parse_script(indoc! {r#"
        IF false {
            ECHO "then"
        } ELSE IF false {
            ECHO "elseif"
        } ELSE {
            ECHO "fallback"
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained `ELSE` embed: the raw body still renders
    // "fallback", the bound body serves "tampered world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let echo = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::If { else_body, .. } = &mut step.kind {
                else_body.as_mut()?.iter_mut().find_map(|inner| {
                    if let super::type_binder::BoundStepKind::Echo(arg) = &mut inner.kind {
                        Some(arg)
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        })
        .expect("else branch lowers its echo");
    let super::type_binder::BoundArg::Template(template) = echo else {
        panic!("echo string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first part is the fallback literal");
    };
    *text = "tampered world".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    assert!(
        matches!(bound[0].kind, super::type_binder::BoundStepKind::If { .. }),
        "if lowers to BoundStepKind::If",
    );
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\n",
        "bound dispatch serves the retained else embed"
    );
}

#[test]
fn bound_if_no_branch_fires_done() {
    // Bound-If empty pin: every guard is false and no `ELSE` exists,
    // so the step yields `Done` with no output, exactly like raw. A
    // selection neuter running `THEN` unconditionally serves text and
    // fails the assert.
    let steps = crate::parse_script(indoc! {r#"
        IF false {
            ECHO "then"
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    assert!(
        matches!(flow, super::steps::Flow::Done),
        "bound dispatch yields Done when no branch fires, got {flow:?}",
    );
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(rendered, "", "no branch fires, so nothing serves");
}

#[test]
fn bound_legacy_if_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `If`,
    // so a hand-built `Legacy(If)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Rides the shared script harness (a lone `IF` with literal
    // guards compiles at top level).
    assert_bound_legacy_fails_closed(
        indoc! {r#"
            IF true {
                ECHO "hi"
            } ELSE {
                ECHO "else"
            }
        "#},
        "If",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_IF,
    );
}

#[test]
fn bound_for_serves_inner_embed() {
    // Bound-For serve pin: the fourth recursive body. Lowering maps the
    // head expression once plus the body through the same owner, so the
    // retained inner `Echo` carries its pre-lowered embed; the test
    // tampers it and executes through the bound program, proving inner
    // dispatch serves the embed rather than re-lowering or running the
    // raw body. Two items iterate, so exactly two tampered lines prove
    // the loop ran the bound body per item (a lowering neuter emitting
    // `Legacy(For)` fails closed at the new gate; a dispatch neuter
    // skipping the body emits empty output).
    let steps = crate::parse_script(indoc! {r#"
        LET $items: LIST<STRING> = ["a", "b"]
        FOR $x: STRING IN $items {
            ECHO "hi world"
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained inner embed: the raw body still renders
    // "hi world", the bound body serves "tampered world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let echo = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::For { body, .. } = &mut step.kind {
                body.iter_mut().find_map(|inner| {
                    if let super::type_binder::BoundStepKind::Echo(arg) = &mut inner.kind {
                        Some(arg)
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        })
        .expect("for body lowers its echo");
    let super::type_binder::BoundArg::Template(template) = echo else {
        panic!("echo string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first part is the greeting literal");
    };
    *text = "tampered world".to_string();
    let outer_sync = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::For { .. } = &step.kind {
                Some(step.sync_env_needles())
            } else {
                None
            }
        })
        .expect("for lowers to BoundStepKind::For");
    assert!(!outer_sync, "for never syncs assertion needles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\ntampered world\n",
        "bound dispatch serves the retained inner embed per item"
    );
}

#[test]
fn bound_for_binds_loop_var() {
    // Bound-For declaration pin: the body reads the loop variable, so
    // the output proves per-iteration declarations evaluate against
    // live state through the bound program (not just that the body
    // ran). Template lowering rides the B1 pins; the fresh `$x` per
    // item is the new behavior. A declarations neuter leaving `$x`
    // unbound fails the run with an unbound-variable key.
    let steps = crate::parse_script(indoc! {r#"
        LET $items: LIST<STRING> = ["a", "b"]
        FOR $x: STRING IN $items {
            ECHO "{{ $x }}"
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    assert!(
        matches!(bound[1].kind, super::type_binder::BoundStepKind::For { .. }),
        "for lowers to BoundStepKind::For",
    );
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "a\nb\n",
        "bound dispatch binds the loop variable per item"
    );
}

#[test]
fn bound_for_iterates_map() {
    // Bound-For map pin: the map arm sorts keys and declares the key
    // plus value per entry. Executes the retained bound program end to
    // end and asserts sorted `key=value` lines, pinning the map arm
    // with no hand placement. A list-only neuter serving the wrong arm
    // fails the list-or-map gate instead of iterating.
    let steps = crate::parse_script(indoc! {r#"
        LET $m: MAP<STRING> = {b: "two", a: "one"}
        FOR $k: STRING, $v: STRING IN $m {
            ECHO "{{ $k }}={{ $v }}"
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "a=one\nb=two\n",
        "bound dispatch iterates the map arm in sorted key order"
    );
}

#[test]
fn bound_for_consumes_break() {
    // Bound-For break pin: `BREAK` inside the loop exits the loop,
    // yielding `Done` (consumed, never propagated), exactly like raw.
    // Parses `FOR` with a natural `BREAK` body, so lowering and the
    // consume mapping stay wired in one pin with no hand placement
    // (lowering of `Break` itself rides the B20 pin). A propagate
    // neuter returning the inner `Break` fails the `matches!`; a
    // skip-body neuter stays green here and fails only the serve pins.
    let steps = crate::parse_script(indoc! {r#"
        LET $items: LIST<STRING> = ["a", "b", "c"]
        FOR $x: STRING IN $items {
            BREAK
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let inner_is_break = bound.iter().any(|step| {
        if let super::type_binder::BoundStepKind::For { body, .. } = &step.kind {
            body.iter()
                .any(|inner| matches!(inner.kind, super::type_binder::BoundStepKind::Break))
        } else {
            false
        }
    });
    assert!(inner_is_break, "for body lowers its break");
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    assert!(
        matches!(flow, super::steps::Flow::Done),
        "bound dispatch consumes the inner break into Done, got {flow:?}",
    );
}

#[test]
fn bound_for_propagates_return() {
    // Bound-For return pin: `RETURN` inside the loop propagates out
    // unexamined, mirroring raw. Compiles `FOR $x ... { ECHO "hi" }`,
    // asserts lowering produced the inner `Echo` (not `Legacy`), then
    // swaps the inner kind for `Return` and asserts `Flow::Return`
    // escapes the bound `For` with its value. A top-level `RETURN`
    // never compiles, so the signal is placed by hand while lowering
    // of `Return` rides the B20 pin. A swallow neuter mapping `Return`
    // to loop-exit runs green instead of propagating and fails the
    // `match`.
    let steps = crate::parse_script(indoc! {r#"
        LET $items: LIST<STRING> = ["a", "b"]
        FOR $x: STRING IN $items {
            ECHO "hi"
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let body = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::For { body, .. } = &mut step.kind {
                Some(body)
            } else {
                None
            }
        })
        .expect("for lowers to BoundStepKind::For");
    assert!(
        matches!(body[0].kind, super::type_binder::BoundStepKind::Echo(_)),
        "for body lowers its echo before the return swap",
    );
    body[0].kind = super::type_binder::BoundStepKind::Return {
        expr: oxdock_parser::Expr::Literal(oxdock_parser::Value::int(7)),
    };
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    match flow {
        super::steps::Flow::Return { idx, value } => {
            assert_eq!(idx, 0, "return carries its inner bound index");
            assert_eq!(
                value,
                oxdock_parser::Value::int(7),
                "bound dispatch propagates the inner return value"
            );
        }
        other => panic!("expected Flow::Return, got {other:?}"),
    }
}

#[test]
fn bound_legacy_for_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `For`,
    // so a hand-built `Legacy(For)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Rides the shared script harness (a lone `FOR` over a list
    // literal compiles at top level).
    assert_bound_legacy_fails_closed(
        indoc! {r#"
            FOR $x: STRING IN ["a"] {
                ECHO "hi"
            }
        "#},
        "For",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_FOR,
    );
}

#[test]
fn bound_timeout_serves_inner_embed() {
    // Bound-Timeout serve pin: the fifth recursive body. Lowering maps
    // the duration once plus the body through the same owner, so both
    // the retained `duration` and the inner `Echo` carry pre-lowered
    // embeds. Two-phase by construction: the untampered bound rejects
    // with the invalid-duration key (load-bearing against no-op
    // dispatch: a dropped arm returns `Ok` here and fails the
    // `expect_err`), and the tampered bound runs green on a fresh
    // state (serving either slot stale keeps the rejection and fails
    // the `expect`). A lowering neuter emitting `Legacy(Timeout)`
    // fails closed at the new gate; a dispatch neuter skipping the
    // body serves empty output; a stale-duration neuter resolving the
    // raw step's `Arg` instead of the bound `duration` keeps Phase 2
    // invalid and fails the green run.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $u: STRING = "s"
        TIMEOUT "bad{{ $u }}" {
            ECHO "hi world"
        }
    "#})
    .expect("parse ok");
    let mut state = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Phase 1: the untampered duration renders "bads", so the bound
    // run rejects with the invalid-duration key.
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    assert!(
        !bound
            .iter()
            .find_map(|step| {
                if let super::type_binder::BoundStepKind::Timeout { .. } = &step.kind {
                    Some(step.sync_env_needles())
                } else {
                    None
                }
            })
            .expect("timeout lowers to BoundStepKind::Timeout"),
        "timeout never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("untampered bad duration must reject");
    assert_eq!(
        err.key(),
        oxdock_parser::diagnostics::KEY_DSL_VALIDATION_INVALID_TIMEOUT_DURATION,
        "bound dispatch serves the embedded duration: {err:?}"
    );
    // Tamper both retained embeds in place: the duration converges to
    // the valid "30s" while the echo converges to "tampered world".
    // Re-lowering the step sources would render "bads" plus "hi
    // world"; the embeds render "30s" plus "tampered world".
    let retained = Arc::get_mut(&mut state.closure).expect("retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let (duration, echo) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Timeout { duration, body } = &mut step.kind {
                let echo = body.iter_mut().find_map(|inner| {
                    if let super::type_binder::BoundStepKind::Echo(arg) = &mut inner.kind {
                        Some(arg)
                    } else {
                        None
                    }
                });
                Some((duration, echo))
            } else {
                None
            }
        })
        .expect("timeout lowers its duration plus echo");
    tamper_bound_template(duration, "bad", "30");
    let echo = echo.expect("timeout body lowers its echo");
    tamper_bound_template(echo, "hi world", "tampered world");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    // Phase 2: a fresh state runs the tampered bound green.
    let mut served = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut served, &steps).expect("closure compiles");
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut served,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run serves both embedded templates");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\n",
        "bound dispatch serves the retained duration plus inner embed"
    );
}

#[test]
fn bound_timeout_propagates_flow() {
    // Bound-Timeout Flow pin: the inner executor returns its flow
    // unexamined, mirroring raw. Compiles `TIMEOUT 30s { ECHO "hi" }`,
    // asserts lowering produced the inner `Echo` (not `Legacy`), then
    // swaps the inner kind for `Break` and asserts `Flow::Break`
    // propagates out of the bound `Timeout` with the inner index. A
    // top-level `BREAK` never compiles, so the inner signal is placed
    // by hand; lowering of `Break` itself rides the B20 pin. A swallow
    // neuter (`Ok(Flow::Done)` at the dispatch arm) runs green instead
    // of propagating and fails the `matches!`.
    let steps = crate::parse_script(indoc! {r#"
        TIMEOUT 30s {
            ECHO "hi"
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let body = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Timeout { body, .. } = &mut step.kind {
                Some(body)
            } else {
                None
            }
        })
        .expect("timeout lowers to BoundStepKind::Timeout");
    assert!(
        matches!(body[0].kind, super::type_binder::BoundStepKind::Echo(_)),
        "timeout body lowers its echo before the break swap",
    );
    body[0].kind = super::type_binder::BoundStepKind::Break;
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    assert!(
        matches!(flow, super::steps::Flow::Break { idx: 0 }),
        "bound dispatch propagates the inner break with its index, got {flow:?}",
    );
}

#[test]
fn bound_timeout_body_error_passes_through() {
    // Bound-Timeout disarm pin: a fast body failure surfaces its own
    // error unwrapped when the deadline never fired, mirroring the raw
    // `timeout_body_error_passes_through_without_firing` gate. Compiles
    // `TIMEOUT 30s { EXIT 3 }` (a natural failing body, no hand
    // placement) and asserts the `EXIT` key plus the absence of the
    // `TIMEOUT` deadline prefix, pinning the shared `timeout_with`
    // disarm path on the bound executor. A rewrap neuter prefixing
    // every body error with the deadline key fails the `!contains`.
    let steps = crate::parse_script(indoc! {r#"
        TIMEOUT 30s {
            EXIT 3
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("exiting body must fail the bound run");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_EVAL_EXIT_REQUESTED,
        "fast body failure surfaces the exit key: {err:?}"
    );
    assert!(
        format!("{err:#}").contains("EXIT requested with code 3"),
        "unexpected error: {err:#}"
    );
    assert!(
        !format!("{err:#}").contains("TIMEOUT"),
        "fast failure must not be wrapped as a timeout: {err:#}"
    );
}

#[test]
fn bound_legacy_timeout_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Timeout`,
    // so a hand-built `Legacy(Timeout)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Rides the shared script harness (a lone `TIMEOUT` with a
    // literal duration compiles at top level).
    assert_bound_legacy_fails_closed(
        indoc! {r#"
            TIMEOUT 30s {
                ECHO "hi"
            }
        "#},
        "Timeout",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_TIMEOUT,
    );
}

#[test]
fn bound_fail_serves_inner_embed() {
    // Bound-Fail body pin: the sixth recursive body. Lowering maps the
    // body through the same owner, so the retained inner `Echo`
    // carries its pre-lowered embed; the test tampers it and executes
    // through the bound program, proving inner dispatch serves the
    // embed rather than re-lowering or running the raw body. Body
    // stdout reroutes to the error stream, so the tampered text lands
    // on the captured `err` sink ahead of the message, and the run
    // still exits (default code 1). A lowering neuter emitting
    // `Legacy(Fail)` fails closed at the new gate; a dispatch neuter
    // skipping the body serves only the message.
    let steps = crate::parse_script(indoc! {r#"
        FAIL "boom" {
            ECHO "hi world"
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained inner embed: the raw body still renders
    // "hi world", the bound body serves "tampered world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let echo = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Fail { body, .. } = &mut step.kind {
                body.iter_mut().find_map(|inner| {
                    if let super::type_binder::BoundStepKind::Echo(arg) = &mut inner.kind {
                        Some(arg)
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        })
        .expect("fail body lowers its echo");
    tamper_bound_template(echo, "hi world", "tampered world");
    let outer_sync = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Fail { .. } = &step.kind {
                Some(step.sync_env_needles())
            } else {
                None
            }
        })
        .expect("fail lowers to BoundStepKind::Fail");
    assert!(!outer_sync, "fail never syncs assertion needles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: Some(StreamHandle::Stream(sink)),
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("failing run must exit");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_EVAL_EXIT_REQUESTED,
        "bound fail carries the exit-requested key: {err:?}"
    );
    assert_eq!(
        super::diagnostics::eval_exit_requested_code(&err),
        Some(1),
        "bare-message fail exits with the default code: {err:?}"
    );
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\nboom\n",
        "bound dispatch serves the retained inner embed ahead of the message"
    );
}

#[test]
fn bound_fail_serves_code_embed() {
    // Bound-Fail code pin: the entry unit lowers the optional code
    // once at bind; the test runs the untampered bound (Phase 1,
    // asserting exit code 7, load-bearing against no-op dispatch: a
    // dropped arm returns `Ok` here and fails the `expect_err`),
    // tampers the retained code embed (`"7"` -> `"9"`) via the shared
    // `tamper_bound_template` owner, and runs the tampered bound on a
    // fresh state (Phase 2, asserting exit code 9). Serving the slot
    // stale keeps code 7 and fails Phase 2. A lowering neuter emitting
    // `Legacy(Fail)` fails closed at the new gate; a stale-code neuter
    // resolving the raw step's `Arg` keeps exit code 7 in Phase 2.
    let steps = crate::parse_script(indoc! {r#"
        FAIL 7 {
            ECHO "cleanup"
        }
    "#})
    .expect("parse ok");
    let mut state = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Phase 1: the untampered code renders "7", so the bound run
    // exits with code 7.
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("untampered fail must exit");
    assert_eq!(
        super::diagnostics::eval_exit_requested_code(&err),
        Some(7),
        "bound dispatch serves the embedded code: {err:?}"
    );
    // Tamper the retained code embed in place: re-lowering the step
    // source would render "7", the embed renders "9".
    let retained = Arc::get_mut(&mut state.closure).expect("retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let code = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Fail { code, .. } = &mut step.kind {
                Some(code)
            } else {
                None
            }
        })
        .expect("fail lowers its code");
    let code = code.as_mut().expect("code lowers alongside the body");
    tamper_bound_template(code, "7", "9");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    // Phase 2: a fresh state runs the tampered bound into exit code 9.
    let mut served = create_exec_state(MockFs::new());
    super::closure::compile_closure(&mut served, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut served,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("tampered fail must exit");
    assert_eq!(
        super::diagnostics::eval_exit_requested_code(&err),
        Some(9),
        "bound dispatch serves the tampered code embed: {err:?}"
    );
}

#[test]
fn bound_fail_serves_message_embed() {
    // Bound-Fail message pin: the entry unit lowers the optional
    // message once at bind; the test tampers the retained embed
    // (`"hello"` -> `"tampered"`) and executes through the bound
    // program, proving dispatch serves the embed rather than
    // re-lowering the step source (which would print "hello world").
    // The message prints to the captured `err` sink after the empty
    // body skips, and the run exits with the literal code.
    let steps = crate::parse_script(indoc! {r#"
        LET $u: STRING = "world"
        FAIL 1 "hello {{ $u }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let message = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Fail { message, .. } = &mut step.kind {
                Some(message)
            } else {
                None
            }
        })
        .expect("fail lowers its message");
    let message = message.as_mut().expect("message lowers alongside the code");
    tamper_bound_template(message, "hello", "tampered");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: Some(StreamHandle::Stream(sink)),
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("failing run must exit");
    assert_eq!(
        super::diagnostics::eval_exit_requested_code(&err),
        Some(1),
        "message fail exits with its literal code: {err:?}"
    );
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\n",
        "bound dispatch serves the retained message embed"
    );
}

#[test]
fn bound_fail_propagates_flow() {
    // Bound-Fail Flow pin: a non-`Done` body flow returns before arg
    // resolution, mirroring raw. Compiles `FAIL "boom" { ECHO "hi" }`,
    // asserts lowering produced the inner `Echo` (not `Legacy`), then
    // swaps the inner kind for `Break` and asserts `Flow::Break {
    // idx: 0 }` escapes the bound `Fail` with the inner index (and no
    // exit error: the `?` carries the flow out past the exit path). A
    // top-level `BREAK` never compiles, so the inner signal is placed
    // by hand; lowering of `Break` itself rides the B20 pin. A swallow
    // neuter mapping the body flow to `Done` exits instead of
    // propagating and fails the `matches!`.
    let steps = crate::parse_script(indoc! {r#"
        FAIL "boom" {
            ECHO "hi"
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let body = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Fail { body, .. } = &mut step.kind {
                Some(body)
            } else {
                None
            }
        })
        .expect("fail lowers to BoundStepKind::Fail");
    assert!(
        matches!(body[0].kind, super::type_binder::BoundStepKind::Echo(_)),
        "fail body lowers its echo before the break swap",
    );
    body[0].kind = super::type_binder::BoundStepKind::Break;
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run carries the flow out");
    assert!(
        matches!(flow, super::steps::Flow::Break { idx: 0 }),
        "bound dispatch propagates the inner break with its index, got {flow:?}",
    );
}

#[test]
fn bound_fail_body_mutation_reaches_code() {
    // Bound-Fail ordering pin: code resolution runs after the body, so
    // a body mutation of the code variable takes effect. Compiles `LET
    // $c: INT = 1` plus `FAIL $c "boom" { $c = 7 }` naturally (the
    // two-arg form puts `$c` in code position; a lone `$c` would parse
    // as the message) with no hand placement, and asserts exit code 7
    // through the bound program, pinning the shared `fail_with`
    // ordering on the bound executor. A reorder neuter resolving args
    // before the body exits 1 instead and fails the assert.
    let steps = crate::parse_script(indoc! {r#"
        LET $c: INT = 1
        FAIL $c "boom" {
            $c = 7
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    assert!(
        matches!(
            bound[1].kind,
            super::type_binder::BoundStepKind::Fail { .. }
        ),
        "fail lowers to BoundStepKind::Fail",
    );
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("failing run must exit");
    assert_eq!(
        super::diagnostics::eval_exit_requested_code(&err),
        Some(7),
        "bound dispatch resolves the code after the body mutation: {err:?}"
    );
}

#[test]
fn bound_legacy_fail_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Fail`,
    // so a hand-built `Legacy(Fail)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Rides the shared script harness (a lone `FAIL` with a body
    // compiles at top level).
    assert_bound_legacy_fails_closed(
        indoc! {r#"
            FAIL "boom" {
                ECHO "hi"
            }
        "#},
        "Fail",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_FAIL,
    );
}

#[test]
fn bound_switch_serves_winning_arm_embed() {
    // Bound-Switch serve pin: the seventh recursive body. Lowering maps
    // the discriminant plus every arm (each `CASE` value list and body,
    // the `DEFAULT` body) through the same owner; the discriminant
    // matches the second `CASE`, so selection takes the middle arm and
    // the test tampers its retained inner embed, proving inner dispatch
    // serves the embed rather than re-lowering or running the raw body.
    // A lowering neuter emitting `Legacy(Switch)` fails closed at the
    // new gate; a dispatch neuter skipping the body emits empty output;
    // a selection neuter taking the wrong arm serves untampered text.
    let steps = crate::parse_script(indoc! {r#"
        LET $cmd: STRING = "b"
        SWITCH $cmd {
            CASE "a" {
                ECHO "aye"
            }
            CASE "b", "bee" {
                ECHO "hi world"
            }
            DEFAULT {
                ECHO "dee"
            }
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained winning-arm embed: the raw body still renders
    // "hi world", the bound body serves "tampered world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let echo = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Switch { cases, .. } = &mut step.kind {
                cases.get_mut(1).and_then(|arm| {
                    arm.body.iter_mut().find_map(|inner| {
                        if let super::type_binder::BoundStepKind::Echo(arg) = &mut inner.kind {
                            Some(arg)
                        } else {
                            None
                        }
                    })
                })
            } else {
                None
            }
        })
        .expect("winning arm lowers its echo");
    tamper_bound_template(echo, "hi world", "tampered world");
    let outer_sync = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Switch { .. } = &step.kind {
                Some(step.sync_env_needles())
            } else {
                None
            }
        })
        .expect("switch lowers to BoundStepKind::Switch");
    assert!(!outer_sync, "switch never syncs assertion needles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\n",
        "bound dispatch serves the winning arm embed"
    );
}

#[test]
fn bound_switch_serves_bare_conditions() {
    // Bound-Switch bare pin: with no discriminant each `CASE` is its own
    // truthy condition, so selection takes the second arm (`$n > 1`)
    // and the test tampers its retained inner embed, proving the bare
    // mode dispatches bound rather than re-lowering or running the raw
    // body. A selection neuter taking the first arm unconditionally
    // serves untampered text; a discriminant-shaped neuter (evaluating
    // a missing discriminant) fails before serving.
    let steps = crate::parse_script(indoc! {r#"
        LET $n: INT = 2
        SWITCH {
            CASE $n > 5 {
                ECHO "high"
            }
            CASE $n > 1 {
                ECHO "hi world"
            }
            DEFAULT {
                ECHO "low"
            }
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let echo = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Switch { cases, .. } = &mut step.kind {
                cases.get_mut(1).and_then(|arm| {
                    arm.body.iter_mut().find_map(|inner| {
                        if let super::type_binder::BoundStepKind::Echo(arg) = &mut inner.kind {
                            Some(arg)
                        } else {
                            None
                        }
                    })
                })
            } else {
                None
            }
        })
        .expect("second arm lowers its echo");
    tamper_bound_template(echo, "hi world", "tampered world");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\n",
        "bound dispatch serves the bare-mode winning arm embed"
    );
}

#[test]
fn bound_switch_serves_default_fallback() {
    // Bound-Switch default pin: no `CASE` value matches, so selection
    // falls back to `DEFAULT`. The test tampers the retained `DEFAULT`
    // embed to `tampered world` and asserts it, proving the `None` arm
    // serves the bound body rather than re-lowering or running the raw
    // body (a raw-runner copy-paste in the `None` arm serves untampered
    // text and fails the assert). A selection neuter taking the first
    // arm unconditionally serves the wrong text.
    let steps = crate::parse_script(indoc! {r#"
        SWITCH "zzz" {
            CASE "a" {
                ECHO "aye"
            }
            DEFAULT {
                ECHO "fallback"
            }
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained `DEFAULT` embed: the raw body still renders
    // "fallback", the bound body serves "tampered world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let echo = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Switch { default_body, .. } = &mut step.kind {
                default_body.as_mut()?.iter_mut().find_map(|inner| {
                    if let super::type_binder::BoundStepKind::Echo(arg) = &mut inner.kind {
                        Some(arg)
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        })
        .expect("default arm lowers its echo");
    tamper_bound_template(echo, "fallback", "tampered world");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    assert!(
        matches!(
            bound[0].kind,
            super::type_binder::BoundStepKind::Switch { .. }
        ),
        "switch lowers to BoundStepKind::Switch",
    );
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\n",
        "bound dispatch serves the retained default embed"
    );
}

#[test]
fn bound_switch_no_arm_fires_done() {
    // Bound-Switch empty pin: no `CASE` matches and no `DEFAULT` exists,
    // so the step yields `Done` with no output, exactly like raw. A
    // selection neuter running the first arm unconditionally serves
    // text and fails the assert.
    let steps = crate::parse_script(indoc! {r#"
        SWITCH "zzz" {
            CASE "a" {
                ECHO "aye"
            }
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    assert!(
        matches!(flow, super::steps::Flow::Done),
        "bound dispatch yields Done when no arm fires, got {flow:?}",
    );
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(rendered, "", "no arm fires, so nothing serves");
}

#[test]
fn bound_switch_consumes_break() {
    // Bound-Switch break pin: `BREAK` inside the winning arm exits the
    // switch, yielding `Done` (consumed, never propagated), exactly like
    // raw. Parses `SWITCH` with a natural `BREAK` arm, so lowering and
    // the consume mapping stay wired in one pin with no hand placement
    // (lowering of `Break` itself rides the B20 pin). A propagate
    // neuter returning the inner `Break` fails the `matches!`; a
    // skip-body neuter stays green here and fails only the serve pins.
    let steps = crate::parse_script(indoc! {r#"
        SWITCH "a" {
            CASE "a" {
                BREAK
            }
            DEFAULT {
                ECHO "trap: BREAK must skip the default"
            }
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let inner_is_break = bound.iter().any(|step| {
        if let super::type_binder::BoundStepKind::Switch { cases, .. } = &step.kind {
            cases.iter().any(|arm| {
                arm.body
                    .iter()
                    .any(|inner| matches!(inner.kind, super::type_binder::BoundStepKind::Break))
            })
        } else {
            false
        }
    });
    assert!(inner_is_break, "switch arm lowers its break");
    assert!(
        !bound[0].sync_env_needles(),
        "switch never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    assert!(
        matches!(flow, super::steps::Flow::Done),
        "bound dispatch consumes the inner break into Done, got {flow:?}",
    );
}

#[test]
fn bound_switch_propagates_return() {
    // Bound-Switch return pin: `RETURN` inside the winning arm
    // propagates out unexamined, mirroring raw. Compiles `SWITCH "a" {
    // CASE "a" { ECHO "hi" } }`, asserts lowering produced the inner
    // `Echo` (not `Legacy`), then swaps the inner kind for `Return` and
    // asserts `Flow::Return` escapes the bound `Switch` with its value.
    // A top-level `RETURN` never compiles and switch arms stay raw until
    // this slice, so the signal is placed by hand while lowering of
    // `Return` rides the B20 pin. A swallow neuter mapping `Return` to
    // switch-exit runs green instead of propagating and fails the
    // `matches!`.
    let steps = crate::parse_script(indoc! {r#"
        SWITCH "a" {
            CASE "a" {
                ECHO "hi"
            }
        }
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let body = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Switch { cases, .. } = &mut step.kind {
                Some(&mut cases[0].body)
            } else {
                None
            }
        })
        .expect("switch lowers to BoundStepKind::Switch");
    assert!(
        matches!(body[0].kind, super::type_binder::BoundStepKind::Echo(_)),
        "switch arm lowers its echo before the return swap",
    );
    body[0].kind = super::type_binder::BoundStepKind::Return {
        expr: oxdock_parser::Expr::Literal(oxdock_parser::Value::int(42)),
    };
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    match flow {
        super::steps::Flow::Return { idx, value } => {
            assert_eq!(idx, 0, "return carries its inner bound index");
            assert_eq!(
                value,
                oxdock_parser::Value::int(42),
                "bound dispatch propagates the inner return value"
            );
        }
        other => panic!("expected Flow::Return, got {other:?}"),
    }
}

#[test]
fn bound_legacy_switch_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Switch`,
    // so a hand-built `Legacy(Switch)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Rides the shared script harness (a lone `SWITCH` with a
    // literal discriminant compiles at top level).
    assert_bound_legacy_fails_closed(
        indoc! {r#"
            SWITCH "a" {
                CASE "a" {
                    ECHO "hi"
                }
            }
        "#},
        "Switch",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_SWITCH,
    );
}

#[test]
fn bound_with_io_serves_inner_embed() {
    // Bound-WithIo serve pin: the eighth single-command wrapper.
    // Lowering maps the wrapped command through the same kind owner,
    // so the retained inner `Echo` carries its pre-lowered embed; the
    // test tampers it and executes through the bound program, proving
    // inner dispatch serves the embed rather than re-lowering or
    // running the raw command. The rerouted stdout lands in the pipe
    // and `READ_LINE` plus the trailing `ECHO` carry it to the
    // captured sink. A lowering neuter emitting `Legacy(WithIo)`
    // fails closed at the new gate; a dispatch neuter skipping the
    // inner serves empty output.
    let steps = crate::parse_script(indoc! {r#"
        LET $p: PIPE
        WITH_IO [stdout=$p] ECHO "hi world"
        WITH_IO [stdin=$p] READ_LINE $got
        ECHO "{{ $got }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    // Tamper the retained inner embed: the raw command still renders
    // "hi world", the bound command serves "tampered world".
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let echo = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::WithIo { cmd, .. } = &mut step.kind {
                if let super::type_binder::BoundStepKind::Echo(arg) = cmd.as_mut() {
                    Some(arg)
                } else {
                    None
                }
            } else {
                None
            }
        })
        .expect("with_io lowers its wrapped echo");
    tamper_bound_template(echo, "hi world", "tampered world");
    let outer_sync = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::WithIo { .. } = &step.kind {
                Some(step.sync_env_needles())
            } else {
                None
            }
        })
        .expect("with_io lowers to BoundStepKind::WithIo");
    assert!(!outer_sync, "with_io never syncs assertion needles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\n",
        "bound dispatch serves the wrapped embed through the pipe"
    );
}

#[test]
fn bound_with_io_threads_stdin_to_assert() {
    // Bound-WithIo stdin pin: a wrapped `ASSERT_CONTAINS stdout` with
    // piped stdin consumes the pipe through a local window (Mode 1),
    // checking the needle against the stdin content and forwarding it
    // to the outer sink. The bound run forwards `"hello\n"`, proving
    // the wrapper resolves stdin from the pipe and dispatches the
    // wrapped assert bound rather than re-lowering or running raw. A
    // stdin-resolution neuter (Null instead of the pipe) skips Mode 1
    // and fails on the empty pre-registered window.
    let steps = crate::parse_script(indoc! {r#"
        LET $p: PIPE
        WITH_IO [stdout=$p] ECHO "hello"
        WITH_IO [stdin=$p] ASSERT_CONTAINS stdout "hello"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    assert!(
        matches!(
            bound[2].kind,
            super::type_binder::BoundStepKind::WithIo { .. }
        ),
        "assert wrapper lowers to BoundStepKind::WithIo",
    );
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "hello\n",
        "bound dispatch forwards the consumed stdin to the outer sink"
    );
}

#[test]
fn bound_with_io_compound_inner_dispatches_bound() {
    // Bound-WithIo compound pin: the wrapped command is itself a
    // migrated compound (`WHILE`), so the wrapper pairs the bound
    // body with the carried raw mirror through the shared dispatcher.
    // The test tampers the retained inner-loop embed and asserts the
    // pipe round-trips it, proving the nested pairing stays 1:1
    // through the wrapper. A pairing neuter (raw `IF` under a bound
    // `While`) fails closed on the scope divergence key.
    let steps = crate::parse_script(indoc! {r#"
        LET $p: PIPE
        LET $n: INT = 0
        WITH_IO [stdout=$p] WHILE $n < 1 {
            ECHO "hi world"
            $n = 1
        }
        WITH_IO [stdin=$p] READ_LINE $got
        ECHO "{{ $got }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let echo = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::WithIo { cmd, .. } = &mut step.kind {
                if let super::type_binder::BoundStepKind::While { body, .. } = cmd.as_mut() {
                    body.iter_mut().find_map(|inner| {
                        if let super::type_binder::BoundStepKind::Echo(arg) = &mut inner.kind {
                            Some(arg)
                        } else {
                            None
                        }
                    })
                } else {
                    None
                }
            } else {
                None
            }
        })
        .expect("with_io lowers its wrapped while body");
    tamper_bound_template(echo, "hi world", "tampered world");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\n",
        "bound dispatch serves the wrapped loop embed through the pipe"
    );
}

#[test]
fn bound_with_io_bound_call_inner_rides_bound() {
    // Bound-WithIo bound-call pin (retired B28 legacy-inner pin):
    // `Call` migrated in B29, so the wrapped command now lowers to
    // `BoundStepKind::Call` (not `Legacy`) and the wrapper rides the
    // bound single-kind dispatcher with the resolved streams. The
    // callee writes into the pipe and the outer read carries it to the
    // sink, proving migrated inners keep working through the wrapper.
    // A dispatch neuter skipping the inner serves empty output.
    let steps = crate::parse_script(indoc! {r#"
        FUNC HELPER(): VOID {
            ECHO "hi world"
        }
        LET $p: PIPE
        WITH_IO [stdout=$p] HELPER()
        WITH_IO [stdin=$p] READ_LINE $got
        ECHO "{{ $got }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let inner_is_call = bound.iter().any(|step| {
        if let super::type_binder::BoundStepKind::WithIo { cmd, .. } = &step.kind {
            matches!(cmd.as_ref(), super::type_binder::BoundStepKind::Call { .. })
        } else {
            false
        }
    });
    assert!(inner_is_call, "with_io lowers its migrated call bound");
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "hi world\n",
        "bound dispatch runs the legacy inner through the pipe"
    );
}

#[test]
fn bound_with_io_propagates_return() {
    // Bound-WithIo return pin: `Flow` passes through the wrapper
    // unexamined, mirroring raw. Compiles `WITH_IO [stdout=$p] ECHO
    // "hi"`, asserts lowering produced the inner `Echo` (not
    // `Legacy`), then swaps the inner kind for `Return` and asserts
    // `Flow::Return` escapes the bound `WithIo` with the outer index
    // (proving the wrapper threads the parent identity, not zero).
    // The parser never nests `RETURN` under `WITH_IO`, so the signal
    // is placed by hand while lowering of `Return` rides the B20 pin.
    // A swallow neuter mapping the inner flow to `Done` runs green
    // instead of propagating and fails the `matches!`.
    let steps = crate::parse_script(indoc! {r#"
        LET $p: PIPE
        WITH_IO [stdout=$p] ECHO "hi"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let cmd = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::WithIo { cmd, .. } = &mut step.kind {
                Some(cmd.as_mut())
            } else {
                None
            }
        })
        .expect("with_io lowers to BoundStepKind::WithIo");
    assert!(
        matches!(cmd, super::type_binder::BoundStepKind::Echo(_)),
        "with_io lowers its wrapped echo before the return swap",
    );
    *cmd = super::type_binder::BoundStepKind::Return {
        expr: oxdock_parser::Expr::Literal(oxdock_parser::Value::int(42)),
    };
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    match flow {
        super::steps::Flow::Return { idx, value } => {
            assert_eq!(idx, 1, "return carries the outer with_io index");
            assert_eq!(
                value,
                oxdock_parser::Value::int(42),
                "bound dispatch propagates the inner return value"
            );
        }
        other => panic!("expected Flow::Return, got {other:?}"),
    }
}

#[test]
fn bound_legacy_with_io_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `WithIo`,
    // so a hand-built `Legacy(WithIo)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Rides the hand-held harness (a `WITH_IO` step needs a pipe
    // declaration, so no one-line script form serves the shared
    // harness).
    assert_bound_legacy_kind_fails_closed(
        StepKind::WithIo {
            bindings: vec![IoBinding {
                stream: IoStream::Stdout,
                pipe: Some(oxdock_parser::PipeTarget::Var { name: "p".into() }),
            }],
            cmd: Box::new(StepKind::Echo("hi".into())),
        },
        "WithIo",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_WITH_IO,
    );
}

#[test]
fn bound_call_serves_bound_args() {
    // Bound-Call serve pin: the ninth statement leaf. Lowering clones
    // the name plus argument expressions once; dispatch evaluates them
    // in the shared call owner, byte-identical to raw, while the callee
    // body stays raw until `FUNC` migrates. The test tampers the
    // retained bound arg (raw still renders "hi world") and executes
    // through the bound program, proving dispatch serves the bound
    // args rather than re-reading raw. A lowering neuter emitting
    // `Legacy(Call)` fails closed at the new gate; a dispatch neuter
    // skipping the call serves empty output.
    let steps = crate::parse_script(indoc! {r#"
        FUNC GREET($who: STRING): VOID {
            ECHO "{{ $who }}"
        }
        GREET("hi world")
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let call = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Call { name, args } = &mut step.kind {
                Some((name, args))
            } else {
                None
            }
        })
        .expect("call lowers to BoundStepKind::Call");
    assert!(
        call.0.ends_with("GREET"),
        "bound call keeps its name, got {}",
        call.0
    );
    assert_eq!(call.1.len(), 1, "bound call keeps its arity");
    call.1[0] =
        oxdock_parser::Expr::Literal(oxdock_parser::Value::string("tampered world".to_string()));
    let call_sync = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Call { .. } = &step.kind {
                Some(step.sync_env_needles())
            } else {
                None
            }
        })
        .expect("call lowers to BoundStepKind::Call");
    assert!(!call_sync, "call never syncs assertion needles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "tampered world\n",
        "bound dispatch serves the bound call args"
    );
}

#[test]
fn bound_call_zero_arg_dispatches() {
    // Bound-Call zero-arg pin: a second serve shape with no tamper
    // surface, proving the bound arm reaches the shared owner for the
    // empty-arity case too (the `Legacy(FuncDef)` definition arm runs
    // first, so the callee registers before the bound call). A
    // skip-call dispatch neuter serves empty output and fails the
    // assert.
    let steps = crate::parse_script(indoc! {r#"
        FUNC HELPER(): VOID {
            ECHO "called"
        }
        HELPER()
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    assert!(
        matches!(
            bound[1].kind,
            super::type_binder::BoundStepKind::Call { .. }
        ),
        "call lowers to BoundStepKind::Call",
    );
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "called\n",
        "bound dispatch runs the zero-arg call through the shared owner"
    );
}

#[test]
fn bound_legacy_call_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Call`,
    // so a hand-built `Legacy(Call)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Rides the hand-held harness (a bare `CALL` needs its `FUNC`
    // definition first, so no single-step script form serves the shared
    // harness).
    assert_bound_legacy_kind_fails_closed(
        StepKind::Call {
            name: "F".into(),
            args: vec![],
        },
        "Call",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_CALL,
    );
}

#[test]
fn bound_import_file_serves_bound_path() {
    // Bound-ImportFile serve pin: the tenth import leaf. Lowering
    // clones the path plus alias once; dispatch borrows them straight
    // into the shared import owner, byte-identical to raw, while the
    // loaded body stays raw until `FUNC` migrates. No tamper surface:
    // the unit key is precomputed once at closure time (per the
    // harvest-bindings-once rule), so a retargeted path would bypass
    // the retained type tables instead of proving bound service. The
    // pin asserts the lowered path plus alias verbatim, asserts
    // `sync_env_needles: false`, then executes through the bound
    // program and asserts the callee output (proving the bound arm
    // reaches the shared owner). A lowering neuter emitting
    // `Legacy(ImportFile)` fails closed at the new gate; a skip-import
    // neuter fails the subsequent call with unknown-function instead
    // of serving output.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            FUNC GREET(): STRING {
                RETURN "original"
            }
            EXPORT [FUNC GREET]
        "#},
    );
    let steps = crate::parse_script(indoc! {r#"
        IMPORT ["lib.oxfile" AS L]
        LET $got: STRING = L::GREET()
        ECHO "{{ $got }}"
    "#})
    .expect("parse ok");
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let lowered = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::ImportFile { path, alias } = &step.kind {
                Some((path.clone(), alias.clone(), step.sync_env_needles()))
            } else {
                None
            }
        })
        .expect("import lowers to BoundStepKind::ImportFile");
    assert_eq!(
        lowered.0.as_str(),
        "lib.oxfile",
        "bound import keeps its path"
    );
    assert_eq!(lowered.1.as_str(), "L", "bound import keeps its alias");
    assert!(!lowered.2, "import never syncs assertion needles");
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "original\n",
        "bound dispatch runs the whole-file import through the shared owner"
    );
}

#[test]
fn bound_import_funcs_serves_bound_path() {
    // Bound-ImportFuncs serve pin: the eleventh import leaf. Same
    // shared owner and raw-body reuse as the whole-file shape; the
    // path, optional alias, plus harvested names clone once. No tamper
    // surface, for the same precomputed-unit reason as the whole-file
    // shape: the pin asserts the lowered path, alias, plus names
    // verbatim, asserts `sync_env_needles: false`, then executes and
    // asserts the harvested callee output. A lowering neuter fails
    // closed; a skip-import neuter fails the call instead of serving
    // output.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            FUNC GREET(): STRING {
                RETURN "original"
            }
            EXPORT GREET
        "#},
    );
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [GREET FROM "lib.oxfile" AS L]
        LET $got: STRING = L::GREET()
        ECHO "{{ $got }}"
    "#})
    .expect("parse ok");
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let lowered = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::ImportFuncs {
                path,
                alias,
                func_names,
                type_names,
            } = &step.kind
            {
                Some((
                    path.clone(),
                    alias.clone(),
                    func_names.clone(),
                    type_names.clone(),
                    step.sync_env_needles(),
                ))
            } else {
                None
            }
        })
        .expect("import lowers to BoundStepKind::ImportFuncs");
    assert_eq!(
        lowered.0.as_str(),
        "lib.oxfile",
        "bound import keeps its path"
    );
    assert_eq!(
        lowered.1.as_deref(),
        Some("L"),
        "bound import keeps its alias"
    );
    assert_eq!(
        lowered.2.as_slice(),
        &["GREET".to_string()],
        "bound import keeps its names"
    );
    assert!(lowered.3.is_empty(), "bound import keeps empty type names");
    assert!(!lowered.4, "import never syncs assertion needles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink: SharedOutput = Arc::new(Mutex::new(VecSink(bytes.clone())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: Some(StreamHandle::Stream(sink)),
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound run succeeds");
    let rendered = String::from_utf8(bytes.lock().expect("sink locks").clone()).expect("utf8");
    assert_eq!(
        rendered, "original\n",
        "bound dispatch runs the harvest import through the shared owner"
    );
}

#[test]
fn bound_legacy_import_file_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `ImportFile`, so a hand-built `Legacy(ImportFile)` at top-level
    // bound dispatch fails with the bound-legacy key instead of
    // silently running the raw arm. Rides the hand-held harness (the
    // shared harness would need the lib file to exist at closure
    // compile time).
    assert_bound_legacy_kind_fails_closed(
        StepKind::ImportFile {
            path: "lib.oxfile".into(),
            alias: "L".into(),
        },
        "ImportFile",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_IMPORT_FILE,
    );
}

#[test]
fn bound_legacy_import_funcs_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `ImportFuncs`, so a hand-built `Legacy(ImportFuncs)` at
    // top-level bound dispatch fails with the bound-legacy key instead
    // of silently running the raw arm. Rides the hand-held harness
    // (same file-existence reason as the whole-file shape).
    assert_bound_legacy_kind_fails_closed(
        StepKind::ImportFuncs {
            path: "lib.oxfile".into(),
            alias: None,
            func_names: vec!["F".into()],
            type_names: vec![],
        },
        "ImportFuncs",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_IMPORT_FUNCS,
    );
}

#[test]
fn bound_with_io_block_serves_unexpanded_error() {
    // Bound-WithIoBlock serve pin: the twelfth error-only leaf.
    // Lowering clones the bindings verbatim; dispatch borrows them
    // straight into the shared `with_io_block` owner, byte-identical
    // to raw (always the unexpanded error). The parser never emits a
    // valid top-level `WithIoBlock`, so the test hand-builds the raw
    // step and lowers it directly, proving the binder maps it 1:1. A
    // lowering neuter emitting `Legacy(WithIoBlock)` fails closed at
    // the new gate; a skip-block neuter returns `Done` instead of the
    // unexpanded error.
    use oxdock_parser::Step;
    let bindings = vec![oxdock_parser::IoBinding {
        stream: oxdock_parser::IoStream::Stdout,
        pipe: Some(oxdock_parser::PipeTarget::Var { name: "p".into() }),
    }];
    let raw = vec![Step {
        guard: None,
        kind: StepKind::WithIoBlock {
            bindings: bindings.clone(),
        },
        scope_enter: 0,
        scope_exit: 0,
        line: 0,
        col: 0,
    }];
    let bound = super::type_binder::lower_bound_steps(&raw);
    let lowered = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::WithIoBlock { bindings } = &step.kind {
                Some((bindings.clone(), step.sync_env_needles()))
            } else {
                None
            }
        })
        .expect("block marker lowers to BoundStepKind::WithIoBlock");
    assert_eq!(lowered.0, bindings, "block bindings copy verbatim");
    assert!(!lowered.1, "block marker never syncs assertion needles");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &raw,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("bound with_io_block must fail with the unexpanded error");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_WITH_IO_UNEXPANDED,
        "bound dispatch reaches the shared unexpanded owner: {err:?}"
    );
}

#[test]
fn bound_legacy_with_io_block_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `WithIoBlock`, so a hand-built `Legacy(WithIoBlock)` at
    // top-level bound dispatch fails with the bound-legacy key instead
    // of silently running the raw arm. Rides the hand-held harness
    // (the parser never emits a valid top-level block marker).
    assert_bound_legacy_kind_fails_closed(
        StepKind::WithIoBlock { bindings: vec![] },
        "WithIoBlock",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_WITH_IO_BLOCK,
    );
}

#[test]
fn bound_workspace_serves_static_target() {
    // Bound-Workspace pin: the entry unit lowers the static
    // `WorkspaceTarget` once at bind; the test asserts the lowered
    // target verbatim and executes through the bound program, proving
    // dispatch reaches `handlers::workspace`. The cwd is seeded off
    // root before dispatch: `CACHE` resets it to the filesystem root
    // (while `SYSTEM` keeps it and a no-op dispatch leaves it seeded),
    // so the post-dispatch cwd pins the handler ran. A trailing
    // `WRITE` proves the switched filesystem stays usable (the mock
    // shares one namespace, so this pins parse-to-write flow rather
    // than on-disk layout).
    let steps = crate::parse_script(indoc! {r#"
        WORKSPACE CACHE
        WRITE cached.txt cached
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let target = bound.iter().find_map(|step| {
        if let super::type_binder::BoundStepKind::Workspace(target) = &step.kind {
            Some(target.clone())
        } else {
            None
        }
    });
    assert_eq!(
        target,
        Some(oxdock_parser::WorkspaceTarget::Cache { local: false }),
        "workspace target copies verbatim into the bound kind"
    );
    assert!(
        !bound[0].sync_env_needles(),
        "workspace never syncs assertion needles"
    );
    state.cwd = state.cwd.join("seeded-subdir").expect("seed cwd off root");
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound workspace dispatches");
    assert_eq!(
        state.cwd,
        state.fs.root().clone(),
        "bound CACHE dispatch resets cwd to the filesystem root"
    );
    assert!(
        fs.snapshot().keys().any(|k| k.ends_with("cached.txt")),
        "write after bound workspace lands: {:?}",
        fs.snapshot().keys()
    );
}

#[test]
fn bound_inherit_env_serves_io_override() {
    // Bound-InheritEnv pin: keys lower verbatim (no templates here);
    // the test stages an `ExecIo` override and executes through the
    // bound program, proving dispatch reads the engine override rather
    // than the host environment. The shared inner-needle owner runs
    // on the bound path exactly as raw (no-op besides the
    // poisoned-lock error), and the outer `drive_step` sync stays
    // armed via `sync_env_needles`.
    let steps = crate::parse_script(indoc! {r#"
        INHERIT_ENV [PROBE_KEY]
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    state.io.insert_inherit_env("PROBE_KEY", "served-value");
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let keys = bound.iter().find_map(|step| {
        if let super::type_binder::BoundStepKind::InheritEnv { keys } = &step.kind {
            Some(keys.clone())
        } else {
            None
        }
    });
    assert_eq!(
        keys,
        Some(vec!["PROBE_KEY".to_string()]),
        "inherit keys copy verbatim into the bound kind"
    );
    assert!(
        bound[0].sync_env_needles(),
        "inherit_env arms the outer needle sync"
    );
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound inherit_env dispatches");
    assert_eq!(
        state.envs.get("PROBE_KEY").map(String::as_str),
        Some("served-value"),
        "bound dispatch serves the staged io override"
    );
}

#[test]
fn bound_isolated_inherit_env_serves_snapshot() {
    // Bound-IsolatedInheritEnv pin: the parser only emits this shape
    // inside `ISOLATED` bodies (which stay raw until compound
    // migration), so the test hand-builds the raw step and lowers it
    // directly, proving the binder maps it 1:1. The allowlist holds
    // only `KEEP` while the staged snapshot holds both `KEEP` and
    // `DROP`: dispatch must copy the allowlisted name and drop the
    // snapshot name outside the allowlist (a whole-snapshot copy
    // would leak `DROP`).
    use oxdock_parser::Step;
    let raw = vec![Step {
        guard: None,
        kind: StepKind::IsolatedInheritEnv {
            keys: vec!["KEEP".to_string()],
        },
        scope_enter: 0,
        scope_exit: 0,
        line: 0,
        col: 0,
    }];
    let bound = super::type_binder::lower_bound_steps(&raw);
    let keys = bound.iter().find_map(|step| {
        if let super::type_binder::BoundStepKind::IsolatedInheritEnv { keys } = &step.kind {
            Some(keys.clone())
        } else {
            None
        }
    });
    assert_eq!(
        keys,
        Some(vec!["KEEP".to_string()]),
        "isolated keys copy verbatim into the bound kind"
    );
    assert!(
        bound[0].sync_env_needles(),
        "isolated_inherit_env arms the outer needle sync"
    );
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    state.isolated_stack.push(Arc::new(HashMap::from([
        ("KEEP".to_string(), "kept-value".to_string()),
        ("DROP".to_string(), "dropped-value".to_string()),
    ])));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &raw,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound isolated_inherit_env dispatches");
    assert_eq!(
        state.envs.get("KEEP").map(String::as_str),
        Some("kept-value"),
        "bound dispatch copies the allowlisted snapshot name"
    );
    assert!(
        !state.envs.contains_key("DROP"),
        "snapshot names outside the allowlist never copy: {:?}",
        state.envs
    );
}

#[test]
fn bound_legacy_workspace_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Workspace`,
    // so a hand-built `Legacy(Workspace)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Nested compound bodies stay raw and never reach this
    // gate.
    assert_bound_legacy_fails_closed(
        "WORKSPACE CACHE\n",
        "Workspace",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_WORKSPACE,
    );
}

#[test]
fn bound_legacy_inherit_env_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `InheritEnv`,
    // so a hand-built `Legacy(InheritEnv)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Nested compound bodies stay raw and never reach this
    // gate.
    assert_bound_legacy_fails_closed(
        "INHERIT_ENV [KEEP]\n",
        "InheritEnv",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_INHERIT_ENV,
    );
}

#[test]
fn bound_legacy_isolated_inherit_env_fails_closed() {
    // Fail-closed pin: the parser never emits top-level
    // `IsolatedInheritEnv` (it only appears inside `ISOLATED` bodies,
    // which the static check rejects at top level), so the pin rides
    // the shared hand-held harness over a same-length `ECHO`
    // placeholder. The binder never emits `Legacy` around it, so
    // bound dispatch fails with the bound-legacy key instead of
    // silently running the raw arm.
    assert_bound_legacy_kind_fails_closed(
        StepKind::IsolatedInheritEnv {
            keys: vec!["KEEP".to_string()],
        },
        "IsolatedInheritEnv",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_ISOLATED_INHERIT_ENV,
    );
}

#[test]
fn bound_read_line_serves_stdin() {
    // Bound-ReadLine pin: the var copies verbatim (no template here)
    // and dispatch reads the served stdin stream: `Null` stdin would
    // fail with the needs-stdin key, so the run proves the handler
    // executes on the bound path. The trailing bound `WRITE` proves
    // the binding lands under the verbatim name.
    let steps = crate::parse_script(indoc! {r#"
        READ_LINE $line
        WRITE out.txt "{{ $line }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let var = bound.iter().find_map(|step| {
        if let super::type_binder::BoundStepKind::ReadLine { var } = &step.kind {
            Some(var.clone())
        } else {
            None
        }
    });
    assert_eq!(
        var,
        Some("line".to_string()),
        "read_line var copies verbatim into the bound kind"
    );
    assert!(
        !bound[0].sync_env_needles(),
        "read_line never syncs assertion needles"
    );
    let input: SharedInput = Arc::new(Mutex::new(std::io::Cursor::new(b"served-line\n".to_vec())));
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Stream(input),
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound read_line dispatches");
    assert_eq!(
        file_content(&fs.snapshot(), "out.txt"),
        b"served-line",
        "bound dispatch binds the served stdin line"
    );
}

#[test]
fn bound_prompt_serves_embedded_default() {
    // Bound-Prompt default pin (success-direction): the mock host is
    // never a TTY, so `PROMPT` with a default binds it on the
    // non-interactive path without reading stdin. Both embeds tamper
    // in place; the file proves the default embed serves (a re-lower
    // would bind `default-log-world`). The message embed rides the
    // same resolve call but is unobservable on this path (it only
    // names the stderr note), so the message gets its own
    // error-direction pin below.
    let steps = crate::parse_script(indoc! {r#"
        LET $who: STRING = "world"
        PROMPT $answer "msg-log-{{ $who }}" "default-log-{{ $who }}"
        WRITE out.txt "{{ $answer }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    assert!(
        !bound[1].sync_env_needles(),
        "prompt never syncs assertion needles"
    );
    let (var, message, default) = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Prompt {
                var,
                message,
                default,
            } = &mut step.kind
            {
                Some((var.clone(), message, default.as_mut()))
            } else {
                None
            }
        })
        .expect("prompt lowers to BoundStepKind::Prompt");
    assert_eq!(
        var, "answer",
        "prompt var copies verbatim into the bound kind"
    );
    let super::type_binder::BoundArg::Template(template) = message else {
        panic!("message string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first message part is the log literal");
    };
    *text = "msg-served-".to_string();
    let default = default.expect("default lowers");
    let super::type_binder::BoundArg::Template(template) = default else {
        panic!("default string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first default part is the log literal");
    };
    *text = "default-served-".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound prompt binds its default without a TTY");
    assert_eq!(
        file_content(&fs.snapshot(), "out.txt"),
        b"default-served-world",
        "bound dispatch serves the embedded default"
    );
}

#[test]
fn bound_prompt_message_names_served_path() {
    // Bound-Prompt message pin (error-direction by design): without a
    // default the non-TTY path bails with the no-answer key naming
    // the rendered message, so the tampered message lit pins the
    // embed while the default pin above cannot observe it.
    let steps = crate::parse_script(indoc! {r#"
        LET $who: STRING = "world"
        PROMPT $answer "msg-log-{{ $who }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let retained = Arc::get_mut(&mut state.closure).expect("fresh retention is owned");
    let bound = retained
        .steps
        .get_mut(super::import::ENTRY_UNIT)
        .expect("entry steps retained");
    let message = bound
        .iter_mut()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Prompt {
                message, default, ..
            } = &mut step.kind
            {
                assert!(default.is_none(), "message pin carries no default");
                Some(message)
            } else {
                None
            }
        })
        .expect("prompt lowers to BoundStepKind::Prompt");
    let super::type_binder::BoundArg::Template(template) = message else {
        panic!("message string lowers to a template");
    };
    let super::type_binder::BoundTemplatePart::Lit { text } = &mut template.parts[0] else {
        panic!("first message part is the log literal");
    };
    *text = "msg-served-".to_string();
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("prompt without a default fails without a TTY");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_PROMPT_NO_ANSWER,
        "served dispatch fails on the no-answer path: {err:?}"
    );
    let text = format!("{err:#}");
    assert!(
        text.contains("msg-served-world"),
        "bound dispatch serves the embedded message, got {text}"
    );
    assert!(
        !text.contains("msg-log-world"),
        "re-lowered source message must never reach the handler"
    );
}

#[test]
fn bound_legacy_read_line_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `ReadLine`, so a hand-built `Legacy(ReadLine)` at top-level
    // bound dispatch fails with the bound-legacy key instead of
    // silently running the raw arm. Nested compound bodies stay raw
    // and never reach this gate.
    assert_bound_legacy_fails_closed(
        "READ_LINE $line\n",
        "ReadLine",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_READ_LINE,
    );
}

#[test]
fn bound_legacy_prompt_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `Prompt`, so a hand-built `Legacy(Prompt)` at top-level bound
    // dispatch fails with the bound-legacy key instead of silently
    // running the raw arm. Nested compound bodies stay raw and never
    // reach this gate.
    assert_bound_legacy_fails_closed(
        "PROMPT $answer \"msg\"\n",
        "Prompt",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_PROMPT,
    );
}

#[test]
fn bound_set_serves_var() {
    // Bound-Set pin: the var copies verbatim (the `Expr` rides
    // through unlowered, so there is no embed to tamper) and
    // dispatch rebinds it: the trailing bound `WRITE` proves the new
    // value lands under the verbatim name.
    let steps = crate::parse_script(indoc! {r#"
        LET $x: STRING = "log"
        $x = "served"
        WRITE out.txt "{{ $x }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let var = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Set { var, .. } = &step.kind {
                Some(var.clone())
            } else {
                None
            }
        })
        .expect("set lowers to BoundStepKind::Set");
    assert_eq!(var, "x", "set var copies verbatim into the bound kind");
    assert!(
        !bound[1].sync_env_needles(),
        "set never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound set dispatches");
    assert_eq!(
        file_content(&fs.snapshot(), "out.txt"),
        b"served",
        "bound dispatch rebinds under the verbatim name"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns ASYNC worker threads; thread scheduling under Miri isolation is nondeterministic"
)]
fn bound_await_joins_task() {
    // Bound-Await pin: the var copies verbatim and dispatch joins
    // the task before the next bound step runs. The task sleeps 2s
    // before writing, so the in-script `READ` right after `AWAIT`
    // observes the join: a no-op `Await` dispatch would read before
    // the write lands and fail, and end-of-program reaping cannot
    // rescue an already-failed read.
    let steps = crate::parse_script(indoc! {r#"
        LET $t: HANDLE<VOID> = ASYNC {
            SLEEP 2s
            WRITE out.txt "done"
        }
        AWAIT $t
        LET $body: STRING = READ out.txt
        WRITE seen.txt "{{ $body }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let var = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Await { var } = &step.kind {
                Some(var.clone())
            } else {
                None
            }
        })
        .expect("await lowers to BoundStepKind::Await");
    assert_eq!(var, "t", "await var copies verbatim into the bound kind");
    assert!(
        !bound[1].sync_env_needles(),
        "await never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound await dispatches");
    assert_eq!(
        file_content(&fs.snapshot(), "seen.txt"),
        b"done",
        "bound dispatch joins the task before the next step reads"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns ASYNC worker threads; thread scheduling under Miri isolation is nondeterministic"
)]
fn bound_cancel_cancels_task() {
    // Bound-Cancel pin: the var copies verbatim and dispatch tears
    // the task down. The trailing `AWAIT` observes the cancellation:
    // a cancelled task reports the await-cancelled key, while a
    // no-op `Cancel` dispatch would leave the 5s sleep running and
    // the `AWAIT` would join it cleanly, failing the expected error.
    let steps = crate::parse_script(indoc! {r#"
        LET $t: HANDLE<VOID> = ASYNC {
            SLEEP 5s
        }
        CANCEL $t
        AWAIT $t
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    let var = bound
        .iter()
        .find_map(|step| {
            if let super::type_binder::BoundStepKind::Cancel { var } = &step.kind {
                Some(var.clone())
            } else {
                None
            }
        })
        .expect("cancel lowers to BoundStepKind::Cancel");
    assert_eq!(var, "t", "cancel var copies verbatim into the bound kind");
    assert!(
        !bound[1].sync_env_needles(),
        "cancel never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect_err("awaiting a cancelled task must fail closed");
    assert_eq!(
        err.key(),
        super::diagnostics::KEY_DSL_EVAL_AWAIT_CANCELLED,
        "bound dispatch tears the task down before the trailing await: {err:?}"
    );
}

#[test]
fn bound_type_alias_is_static_noop() {
    // Bound-TypeAlias pin: the unit marker carries zero payload by
    // design (the alias was collected before the run), so the pin
    // asserts presence plus position, never cloned strings. Dispatch
    // is a static no-op; the trailing `WRITE` through the alias
    // proves the run stays green with the marker in the bound
    // sequence.
    let steps = crate::parse_script(indoc! {r#"
        TYPE T = STRING
        LET $x: T = "hi"
        WRITE out.txt "{{ $x }}"
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let bound = state
        .closure
        .steps
        .get(super::import::ENTRY_UNIT)
        .expect("entry steps retained")
        .clone();
    assert!(
        matches!(bound[0].kind, super::type_binder::BoundStepKind::TypeAlias),
        "type alias lowers to the unit marker",
    );
    assert!(
        !bound[0].sync_env_needles(),
        "type alias never syncs assertion needles"
    );
    let mut proc = MockProcessManager::default();
    super::steps::execute_bound_program(super::steps::BoundProgramArgs {
        state: &mut state,
        process: &mut proc,
        bound: &bound,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bound type alias dispatches as a no-op");
    assert_eq!(
        file_content(&fs.snapshot(), "out.txt"),
        b"hi",
        "bound dispatch runs green past the static marker"
    );
}

#[test]
fn bound_legacy_set_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Set`,
    // so a hand-held `Legacy(Set)` at top-level bound dispatch fails
    // with the bound-legacy key instead of silently running the raw
    // arm. Rides the shared hand-held harness (a single-step `$x`
    // mutation has no compiling single-step form).
    assert_bound_legacy_kind_fails_closed(
        StepKind::Set {
            var: "x".to_string(),
            expr: oxdock_parser::Expr::Literal(oxdock_parser::Value::int(1)),
        },
        "Set",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_SET,
    );
}

#[test]
fn bound_legacy_await_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Await`,
    // so a hand-held `Legacy(Await)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Rides the shared hand-held harness (a lone `AWAIT`
    // names no declared task, so it cannot compile alone).
    assert_bound_legacy_kind_fails_closed(
        StepKind::Await {
            var: "t".to_string(),
        },
        "Await",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_AWAIT,
    );
}

#[test]
fn bound_legacy_cancel_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around `Cancel`,
    // so a hand-held `Legacy(Cancel)` at top-level bound dispatch
    // fails with the bound-legacy key instead of silently running the
    // raw arm. Rides the shared hand-held harness (a lone `CANCEL`
    // names no declared task, so it cannot compile alone).
    assert_bound_legacy_kind_fails_closed(
        StepKind::Cancel {
            var: "t".to_string(),
        },
        "Cancel",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_CANCEL,
    );
}

#[test]
fn bound_legacy_type_alias_fails_closed() {
    // Fail-closed pin: the binder never emits `Legacy` around
    // `TypeAlias`, so a hand-built `Legacy(TypeAlias)` at top-level
    // bound dispatch fails with the bound-legacy key instead of
    // silently running the raw arm. Nested compound bodies stay raw
    // and never reach this gate.
    assert_bound_legacy_fails_closed(
        "TYPE T = STRING\n",
        "TypeAlias",
        super::diagnostics::KEY_DSL_EVAL_BOUND_LEGACY_TYPE_ALIAS,
    );
}

#[test]
fn dead_assertion_needle_expands_without_retention_miss() {
    // Liveness-blind pre-registration pin: `pre_register_assertions`
    // resolves needles on every syntactic step without `step_live`
    // filtering, so a statically-dead assertion's template must have
    // a retained lowering. The syntactic template pass records it;
    // the dead step never checks, and the run stays green.
    let steps = crate::parse_script(indoc! {r#"
        INHERIT_ENV [PIN_NEEDLE]
        [bool:false] ASSERT_CONTAINS stdout "needle-{{ env:PIN_NEEDLE }}"
        ECHO "needle-VALUE"
    "#})
    .expect("parse ok");
    run_mock_steps(
        &steps,
        vec![("PIN_NEEDLE".to_string(), "VALUE".to_string())],
    )
    .expect("dead needle expands without failing closed");
}

#[test]
fn unit_top_alias_entry_fails_closed_on_dead_rows() {
    // Single-owner pin for the qualified/harvest gate: live
    // unit-top rows serve, dead (`scope: None`) and block-nested
    // (`is_unit_top: false`) rows never match, so a declaration
    // invisible in its defining unit never serves cross-unit reads.
    use super::type_binder::{BoundTypeAlias, ScopeId};
    let live = BoundTypeAlias {
        name: "T".to_string(),
        tag: TypeTag::String,
        target: "STRING".to_string(),
        site: super::type_binder::DefSite::new(1, 1),
        scope: Some(ScopeId(0)),
        is_unit_top: true,
    };
    let dead = BoundTypeAlias {
        name: "DEAD".to_string(),
        tag: TypeTag::String,
        target: "STRING".to_string(),
        site: super::type_binder::DefSite::new(9, 1),
        scope: None,
        is_unit_top: false,
    };
    let nested = BoundTypeAlias {
        name: "NESTED".to_string(),
        tag: TypeTag::String,
        target: "STRING".to_string(),
        site: super::type_binder::DefSite::new(5, 3),
        scope: Some(ScopeId(1)),
        is_unit_top: false,
    };
    let bound = vec![live, dead, nested];
    assert!(
        super::type_binder::unit_top_alias_entry(&bound, "T").is_some(),
        "live unit-top rows serve"
    );
    assert!(
        super::type_binder::unit_top_alias_entry(&bound, "DEAD").is_none(),
        "dead rows fail closed"
    );
    assert!(
        super::type_binder::unit_top_alias_entry(&bound, "NESTED").is_none(),
        "block-nested rows fail closed"
    );
    assert!(
        super::type_binder::unit_top_alias_entry(&bound, "MISSING").is_none(),
        "unbound names miss"
    );
}

#[test]
fn retained_alias_projection_isolates_units() {
    // Per-unit bound vectors isolate by construction: same bare name
    // in different units coexists, and one unit never observes
    // another's aliases. Replaces the deleted raw-map isolation pin:
    // retention owns the per-unit directory now.
    use super::type_binder::{BoundTypeAlias, ScopeId, ScopeSet};
    fn alias(name: &str, tag: TypeTag, target: &str) -> BoundTypeAlias {
        BoundTypeAlias {
            name: name.to_string(),
            tag,
            target: target.to_string(),
            site: super::type_binder::DefSite::new(1, 1),
            scope: Some(ScopeId(0)),
            is_unit_top: true,
        }
    }
    let mut retained = super::state::RetainedClosure::default();
    retained.type_aliases.insert(
        "unit_a".to_string(),
        vec![alias("A", TypeTag::String, "STRING")],
    );
    let mut live = ScopeSet::new();
    live.insert(ScopeId(0));
    assert_eq!(
        retained.live_type_alias_target("unit_a", &live, "A"),
        Some("STRING"),
        "own unit serves"
    );
    assert_eq!(
        retained.live_type_alias_target("unit_b", &live, "A"),
        None,
        "sibling unit isolated"
    );
    retained
        .type_aliases
        .insert("unit_b".to_string(), vec![alias("A", TypeTag::Int, "INT")]);
    assert_eq!(
        retained.live_type_alias_target("unit_b", &live, "A"),
        Some("INT"),
        "sibling binds independently"
    );
    assert_eq!(
        retained.live_type_alias_target("unit_a", &live, "A"),
        Some("STRING"),
        "first unit untouched"
    );
}

#[test]
fn alias_revert_never_serves_stale_tags() {
    // The revert collision: A=1, then A=2, then back to A=1 must
    // resolve to INT content. With no shared cache every resolve
    // builds fresh from its own directory, so scopes can never
    // serve each other's tags.
    fn inner_scalar(tag: &TypeTag) -> TypeTag {
        let TypeTag::ListOf(element) = tag else {
            panic!("expected LIST, got {tag:?}");
        };
        let TypeTag::Record(fields) = element.as_ref() else {
            panic!("expected record element, got {element:?}");
        };
        let field = fields
            .iter()
            .find(|field| field.name == "n")
            .expect("n field");
        field.ty.clone()
    }
    let fs = MockFs::new();
    let mut reverting = create_exec_state(fs);
    let fs = MockFs::new();
    let mut string_only = create_exec_state(fs);
    try_build_test_tables(
        &mut reverting,
        HashMap::from([("A".to_string(), "MAP<n: INT>".to_string())]),
    )
    .expect("test tables build");
    let tag = reverting
        .resolve_tag("LIST<A>")
        .expect("reverted scope resolves");
    assert!(
        matches!(inner_scalar(&tag), TypeTag::Int),
        "reverted scope resolves its own INT content, got {tag:?}"
    );
    try_build_test_tables(
        &mut string_only,
        HashMap::from([("A".to_string(), "MAP<n: STRING>".to_string())]),
    )
    .expect("test tables build");
    let tag = string_only
        .resolve_tag("LIST<A>")
        .expect("string scope resolves");
    assert!(
        matches!(inner_scalar(&tag), TypeTag::String),
        "string scope resolves its own STRING content, got {tag:?}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "adversarial scaling probe (200 LETs plus 80 nested IFs through parse and the full static pass); interpreter slowdown stalls it for hours with no unsafe code exercised"
)]
fn static_pass_scales_linearly_on_adversarial_input() {
    // Deterministic linearity enforcement (no wall-time bench):
    // visits must stay proportional to input size on deep nesting,
    // wide sequences, loops, math, and nested functions. A fixpoint
    // or exponential blowup trips this like any regression.
    let mut script = String::from("IMPORT [STD]\nFUNC DEEP($x: INT): INT {\n");
    for index in 0..200 {
        script.push_str(&format!("    LET $v{index}: INT = $x + {index}\n"));
    }
    for depth in 0..80 {
        script.push_str(&format!(
            "    IF $v0 == {depth} {{\n        RETURN $v0\n    }}\n"
        ));
    }
    script.push_str("    FOR $i: INT IN [1, 2, 3] {\n        LET $w: INT = $i * 2\n    }\n");
    script.push_str("    FUNC INNER($y: INT): INT {\n        RETURN $y\n    }\n");
    script.push_str("    RETURN $v0\n}\n");
    let steps = crate::parse_script(&script).expect("adversarial script parses");
    let fs = MockFs::new();
    let state = create_exec_state(fs);
    let visits = super::static_check::validate_script_types_counted(&steps, &state)
        .expect("deep but well-formed script passes");
    assert!(
        visits <= script.len() as u64,
        "visits {visits} exceed input bytes {}",
        script.len()
    );
}

#[test]
fn merge_maps_rejects_unknown_policy_at_boundary() {
    // Closed-set enforcement lives in the generated extractor: an
    // unknown policy fails before the body runs, naming the allowed
    // values from the same attribute tokens that render the
    // signature. Valid policies run end to end through oxdock-render
    // render suite on every pipeline run.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $m: MAP<ANY> = MERGE_MAPS([{a: 1}], "merge")
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let text = format!("{err:#}");
    assert!(
        text.contains("must be one of"),
        "boundary names the rule: {text}"
    );
    assert!(
        text.contains("fail_on_duplicate") && text.contains("overwrite"),
        "boundary lists the allowed values: {text}"
    );

    // The LIST shape is boundary-checked too: a non-list never
    // reaches the merge.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $m: MAP<ANY> = MERGE_MAPS("nope", "overwrite")
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("expected `LIST"),
        "boundary enforces the LIST shape: {err:#}"
    );

    // Element shapes walk the same boundary: gating a heterogeneous
    // list through `LET` reaches the runtime walk, which names the
    // offending position through the one shape implementation.
    let steps = crate::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $ms: LIST<MAP<ANY>> = [{a: 1}, "nope"]
        LET $m: MAP<ANY> = MERGE_MAPS($ms, "overwrite")
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let text = format!("{err:#}");
    assert!(
        text.contains("[1]") && text.contains("expected MAP"),
        "boundary names the element position and shape: {text}"
    );
}

#[test]
fn check_options_enforces_present_values() {
    // Declared option values check through the single shape path:
    // unknown keys fail as before, present wrong-typed values fail
    // naming func, key, expected, and actual, and absent keys pass
    // for downstream defaults.
    let options = [
        ParamOption {
            name: "timeout",
            value: oxdock_parser::union_tag!(Duration, String),
            required: false,
            default: None,
        },
        ParamOption {
            name: "retries",
            value: TypeTag::Int,
            required: false,
            default: None,
        },
    ];
    crate::check_options(&std::collections::BTreeMap::new(), &options, "F").expect("absent passes");
    let mut bad: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();
    bad.insert("retries".to_string(), Value::string("3".to_string()));
    let err = crate::check_options(&bad, &options, "F").expect_err("must fail");
    assert!(
        format!("{err:#}").contains("option 'retries': expected INT, got STRING"),
        "names func, key, and shape: {err:#}"
    );
    let mut ok: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();
    ok.insert("timeout".to_string(), Value::string("10s".to_string()));
    crate::check_options(&ok, &options, "F").expect("union member passes");
}

#[test]
fn function_names_match_registry() {
    // Every `function_names::FUNC_*` constant must equal the name its
    // function registers under. `#[oxdock_func]` derives the registry
    // name from the Rust function name, while diagnostics interpolate
    // the constant: without this lock, renaming the Rust function
    // moves the registry and rots the message text silently.
    use super::function_names::*;
    let registrations =
        super::native::FunctionRegistry::<MockProcessManager>::builtin_registrations();
    let registered: std::collections::HashSet<&str> =
        registrations.iter().map(|entry| entry.name()).collect();
    for name in [
        FUNC_BASE64_DECODE,
        FUNC_BASE64_ENCODE,
        FUNC_BOOL,
        FUNC_BOOL_OR,
        FUNC_CONTAINS,
        FUNC_FLOAT,
        FUNC_FORMAT_BYTE_COUNT,
        FUNC_FORMAT_DURATION,
        FUNC_GLOB,
        FUNC_HAS_KEY,
        FUNC_INT,
        FUNC_IS_EXEC,
        FUNC_IS_TERMINAL,
        FUNC_LEN,
        FUNC_LOAD_JSON,
        FUNC_LOAD_TOML,
        FUNC_MAP_SET,
        FUNC_MERGE_MAPS,
        FUNC_PARSE_ARGS,
        FUNC_PARSE_BYTE_COUNT,
        FUNC_PARSE_DURATION,
        FUNC_PARSE_FLAGS,
        FUNC_PARSE_JSON,
        FUNC_PARSE_POSITIONALS,
        FUNC_PARSE_TOML,
        FUNC_PATH_BASE,
        FUNC_PATH_REL,
        FUNC_PATH_TYPE,
        FUNC_PATH_WRITABLE,
        FUNC_SEMAPHORE_NEW,
        FUNC_SHELL_SPLIT_ARGS,
        FUNC_TEXT_COUNT,
        FUNC_TEXT_COUNT_MATCHES,
        FUNC_TEXT_EXTRACT,
        FUNC_TEXT_GREP,
        FUNC_TEXT_LINES_RANGE,
        FUNC_TEXT_MATCH,
        FUNC_TEXT_REPLACE,
        FUNC_TEXT_REPLACE_REGEX,
        FUNC_TO_JSON,
    ] {
        assert!(
            registered.contains(name),
            "function_names constant {name:?} has no registry entry: rename the constant or the Rust function"
        );
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "blind sampling draws OS randomness through unseeded RAND, outside Miri isolation"
)]
fn returns_gate_covers_std_builtins() {
    // Every builtin honors its declared `returns`: sampled calls that
    // reach `Ok` satisfy the slot, and anything sampling cannot reach
    // must carry executable examples. A lying slot fails here, never
    // in generated docs.
    let proc = MockProcessManager::default();
    super::assert_module_returns_conformance(
        STD_MODULE_NAME,
        &super::native::FunctionRegistry::<MockProcessManager>::builtin_registrations(),
        Vec::new(),
        proc,
    );
}

#[test]
fn run_start_rejects_unknown_type_tags() {
    // Typo'd `returns` and `params` labels fail before the first step
    // runs, listing every known type. Previously a bad `returns` label
    // lived forever as a lie in DESCRIBE output and generated docs:
    // nothing read it but introspection.
    /// Opaque handle minted here and never registered.
    #[oxdock_func_macro::oxdock_type(name = "TEST_UNREGISTERED")]
    #[derive(Debug, Clone, PartialEq)]
    struct UnregisteredTag(String);
    impl std::fmt::Display for UnregisteredTag {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "unregistered:{}", self.0)
        }
    }
    fn bad_module(
        return_type: Option<TypeTag>,
        param_type: Option<TypeTag>,
    ) -> HostModule<MockProcessManager> {
        let noop: PureFn = Arc::new(|_| Ok(Value::string("x".to_string())));
        HostModule {
            name: "T".to_string(),
            funcs: vec![HostRegistration::Pure {
                name: "BAD".to_string(),
                meta: FuncMeta {
                    name: "T::BAD".to_string(),
                    module: "T".to_string(),
                    kind: FuncKind::HostPure,
                    params: Some(vec![FuncParam {
                        name: "arg".to_string(),
                        param_type,
                        allowed: None,
                        docs: "",
                        options: None,
                        optional: false,
                    }]),
                    returns: return_type,
                    rpn: false,
                    summary: "test-only",
                    docs: "test-only",
                    examples: &[],
                },
                func: noop,
            }],
            types: vec![],
            record_schemas: vec![],
            states: Vec::new(),
        }
    }
    // A custom descriptor whose name was never registered: tags make the
    // reference well-typed in Rust, but the run directory cannot resolve
    // it, so run-start validation fails naming the function and type.
    let unregistered = TypeTag::Custom(UnregisteredTag::descriptor());
    let mut state = create_exec_state(MockFs::new());
    state.register_module(bad_module(
        Some(unregistered.clone()),
        Some(TypeTag::String),
    ));
    let err = state
        .validate_function_type_tags()
        .expect_err("unknown return must fail");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("T::BAD") && msg.contains("TEST_UNREGISTERED"),
        "unexpected: {msg}"
    );
    assert!(msg.contains("STRING"), "must list known types: {msg}");

    let mut state = create_exec_state(MockFs::new());
    state.register_module(bad_module(Some(TypeTag::String), Some(unregistered)));
    let err = state
        .validate_function_type_tags()
        .expect_err("unknown param must fail");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("TEST_UNREGISTERED") && msg.contains("arg"),
        "unexpected: {msg}"
    );

    let mut state = create_exec_state(MockFs::new());
    state.register_module(bad_module(Some(TypeTag::String), Some(TypeTag::Map)));
    state
        .validate_function_type_tags()
        .expect("valid tags must pass");
}

#[test]
fn run_start_rejects_misplaced_optional_params() {
    // Omission fills an empty MAP, so only trailing MAP params may be
    // optional: a required param after an optional one, or an optional
    // non-MAP, fails run-start validation naming the offender.
    fn optional_module(params: Vec<(&str, TypeTag, bool)>) -> HostModule<MockProcessManager> {
        let noop: PureFn = Arc::new(|_| Ok(Value::string("x".to_string())));
        HostModule {
            name: "T".to_string(),
            funcs: vec![HostRegistration::Pure {
                name: "OPT".to_string(),
                meta: FuncMeta {
                    name: "T::OPT".to_string(),
                    module: "T".to_string(),
                    kind: FuncKind::HostPure,
                    params: Some(
                        params
                            .into_iter()
                            .map(|(name, tag, optional)| FuncParam {
                                name: name.to_string(),
                                param_type: Some(tag),
                                allowed: None,
                                docs: "",
                                options: None,
                                optional,
                            })
                            .collect(),
                    ),
                    returns: Some(TypeTag::String),
                    rpn: false,
                    summary: "test-only",
                    docs: "test-only",
                    examples: &[],
                },
                func: noop,
            }],
            types: vec![],
            record_schemas: vec![],
            states: Vec::new(),
        }
    }
    // Optional MAP before a required param: rejected.
    let mut state = create_exec_state(MockFs::new());
    state.register_module(optional_module(vec![
        ("first", TypeTag::Map, true),
        ("second", TypeTag::String, false),
    ]));
    let err = state
        .validate_function_type_tags()
        .expect_err("non-trailing optional must fail");
    assert!(
        format!("{err:#}").contains("optional before a required param"),
        "{err:#}"
    );
    // Optional non-MAP in trailing position: rejected.
    let mut state = create_exec_state(MockFs::new());
    state.register_module(optional_module(vec![("only", TypeTag::String, true)]));
    let err = state
        .validate_function_type_tags()
        .expect_err("optional non-MAP must fail");
    assert!(
        format!("{err:#}").contains("optional without a MAP type"),
        "{err:#}"
    );
    // Trailing optional MAP: accepted.
    let mut state = create_exec_state(MockFs::new());
    state.register_module(optional_module(vec![
        ("url", TypeTag::String, false),
        ("options", TypeTag::Map, true),
    ]));
    state
        .validate_function_type_tags()
        .expect("trailing optional MAP must pass");
    // Trailing optional UNION containing MAP: accepted (omission
    // still fills an empty MAP).
    let mut state = create_exec_state(MockFs::new());
    state.register_module(optional_module(vec![(
        "schema",
        TypeTag::union(vec![TypeTag::String, TypeTag::Map]),
        true,
    )]));
    state
        .validate_function_type_tags()
        .expect("trailing optional UNION with MAP must pass");
}

#[cfg(not(miri))]
#[test]
fn os_rebind_take_twice_bails_with_fresh_declaration_remedy() {
    // No rebind rule exists by design: a second take on one OS end bails
    // loudly naming the remedy (fresh `LET`), never a silent fresh pair.
    // OS needs a task-local declaration (the worker promotes only pipes it
    // declared itself). `RUN` takes defer to spawn conversion (the mock
    // never spawns), so the consuming takes come from DSL bindings, which
    // take at resolve time: the first bridged take wins deterministically
    // and the second fails with the remedy.
    let steps = crate::parse_script(indoc! {r#"
        LET $t1: HANDLE<VOID> = ASYNC {
            LET $p: PIPE
            WITH_IO [stdout=$p] RUN ["stub-producer"]
            WITH_IO [stdin=$p] ECHO "first"
            WITH_IO [stdin=$p] ECHO "second"
        }
        AWAIT $t1
    "#})
    .expect("parse ok");
    let err = run_mock_steps(&steps, vec![]).expect_err("second take must fail");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("already been consumed"),
        "unexpected error: {msg}"
    );
    assert!(
        msg.contains("fresh LET $x: PIPE"),
        "error must name the remedy: {msg}"
    );
}

#[cfg(not(miri))]
#[test]
fn host_take_twice_on_os_bails() {
    // Take-once applies to host bridged takes exactly like DSL consumers:
    // the first `pipe_reader` takes, the repeat bails with the same
    // remedy. The host surfaces the message as a string so the script
    // asserts it without depending on error-wrapping paths. The pipe is
    // task-local (declared inside the worker, the only shape that
    // promotes to OS) and travels out through an explicit RETURN.
    fn test_meta(name: &str) -> FuncMeta {
        FuncMeta {
            name: name.to_string(),
            module: "T".to_string(),
            kind: FuncKind::HostCtx,
            params: None,
            returns: Some(TypeTag::String),
            rpn: false,
            summary: "test-only host take-twice probe",
            docs: "test-only",
            examples: &[],
        }
    }
    let probe: NativeFn<MockProcessManager> = Arc::new(|cx, vals| {
        let _first = cx.pipe_reader(&vals[0])?;
        match cx.pipe_reader(&vals[0]) {
            Ok(_) => Err(oxdock_diagnostics::Diagnostic::new(
                "test.pipe.take_twice",
                "second take must fail".to_string(),
                oxdock_diagnostics::Diagnostic::make_fields(&[]),
            )),
            Err(err) => Ok(Value::string(format!("{err:#}"))),
        }
    });
    let module = HostModule {
        name: "T".to_string(),
        funcs: vec![HostRegistration::Stateful {
            name: "TAKE_TWICE".to_string(),
            meta: test_meta("TAKE_TWICE"),
            func: probe,
        }],
        types: vec![],
        record_schemas: vec![],
        states: Vec::new(),
    };
    let table = oxdock_parser::ModuleTable {
        modules: std::collections::HashMap::from([(
            "T".to_string(),
            Some(oxdock_parser::ModuleFuncs {
                func_names: std::collections::HashSet::from(["TAKE_TWICE".to_string()]),
            }),
        )]),
    };
    let steps = crate::parse_script_with_modules(
        indoc! {r#"
        LET $t1: HANDLE<PIPE> = ASYNC {
            LET $p: PIPE
            WITH_IO [stdout=$p] RUN ["stub"]
            RETURN $p
        }
        LET $o: PIPE = AWAIT $t1
        LET $report: STRING = T::TAKE_TWICE($o)
        WRITE out.txt "{{ $report }}"
    "#},
        table,
    )
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    state.register_module(module);
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("host take-twice probe runs");
    let files = fs.snapshot();
    let report = String::from_utf8(file_content(&files, "out.txt")).expect("utf8");
    assert!(
        report.contains("already been consumed"),
        "unexpected report: {report}"
    );
    assert!(
        report.contains("fresh LET $x: PIPE"),
        "report must name the remedy: {report}"
    );
}

#[test]
fn bare_let_pipe_mints_distinct_unspellable_names() {
    // Transitional name backing: every bare declaration mints a key no
    // `pipe:` literal can spell (it contains a space), so anonymous
    // backends never collide with user-named pipes.
    let steps = crate::parse_script(indoc! {r#"
        LET $a: PIPE
        LET $b: PIPE
    "#})
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs.clone());
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("bare declarations run");
    let handle_a = state
        .get_var("a")
        .expect("var a")
        .as_pipe_handle()
        .expect("pipe a");
    let handle_b = state
        .get_var("b")
        .expect("var b")
        .as_pipe_handle()
        .expect("pipe b");
    assert!(
        !handle_a.ptr_eq(&handle_b),
        "bare declarations must mint distinct backends"
    );
    // Handles are opaque cells, not names: nothing textual can alias them.
    for handle in [&handle_a, &handle_b] {
        let info = state.io.inspect_pipe(handle);
        assert_eq!(
            info.kind.as_str(),
            "unbound",
            "never-bound handles inspect as unbound"
        );
    }
}

#[test]
fn stdin_resolve_carries_script_backend() {
    use oxdock_parser::Value;
    let io = ExecIo::new();
    let handle = Value::pipe_fresh().as_pipe_handle().expect("fresh handle");
    io.ensure_handle(&handle, false).expect("ensure");
    let (stdin, backend) = io.resolve_stdin(&handle, false, false).expect("resolve");
    assert!(matches!(stdin, CommandStdin::Stream(_)));
    assert!(
        backend.is_some(),
        "script stdin resolve carries the backend for timeout-bounded bridge reads"
    );
}

#[test]
fn force_close_eofs_despite_writer_and_keeper() {
    use oxdock_parser::Value;
    let io = ExecIo::new();
    let handle = Value::pipe_fresh().as_pipe_handle().expect("fresh handle");
    io.ensure_handle(&handle, false).expect("ensure");
    // Attach a live writer and pin a keeper: without force_close neither
    // lets readers observe EOF.
    let (stdin, _) = io.resolve_stdin(&handle, false, false).expect("resolve");
    let CommandStdin::Stream(reader) = stdin else {
        panic!("expected stream stdin");
    };
    let (stdout, backend) = io.resolve_stdout(&handle, false, false).expect("resolve");
    // The OS-writer variant is compiled out under Miri, making the
    // destructure irrefutable there (a match would trip single-match).
    #[cfg(not(miri))]
    let super::io::StreamHandle::Stream(writer) = stdout else {
        panic!("expected stream stdout")
    };
    #[cfg(miri)]
    let super::io::StreamHandle::Stream(writer) = stdout;
    let _keeper = io.pin_keeper(&handle).expect("pin").expect("keeper");
    let backend = backend.expect("script backend");
    backend.force_close();
    let mut buf = [0u8; 8];
    let n = reader
        .lock()
        .expect("lock")
        .read(&mut buf)
        .expect("read after force_close");
    assert_eq!(n, 0, "closed pipe reads EOF with writer and keeper live");
    drop(writer);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns real OS processes and kernel pipes, which die under Miri isolation"
)]
fn script_pipe_fresh_handles_across_sessions() {
    // Two sequential sessions sharing an outer-declared pipe with a RUN
    // task: the pipe stays script (outer scope never promotes), so the
    // producer's bytes land in the shared backend and the main-flow read
    // observes them. The second session mints a fresh handle, so it never
    // observes the first session's consumed descriptors. No timing
    // involved: AWAIT joins each session before the next begins.
    // (Handle identity replaces name-based recycling: rebinding a spent
    // handle is a loud error, so per-session freshness comes from
    // declaring a fresh `LET` per run.)
    use oxdock_fs::PathResolver;
    let temp = GuardedPath::tempdir().expect("tempdir");
    let root = temp.as_guarded_path().clone();
    let steps = crate::parse_script(indoc! {r#"
        LET $x: PIPE
        WITH_IO [stdout=$x] ASYNC RUN "echo one"
        WITH_IO [stdin=$x] WRITE f1.txt
    "#})
    .expect("parse ok");
    let io = ExecIo::new();
    for _ in 0..2 {
        let resolver = PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver");
        let fs: Box<dyn WorkspaceFs> = Box::new(resolver);
        run_steps_with_manager(
            fs,
            &steps,
            oxdock_process::default_process_manager(),
            io.clone(),
        )
        .unwrap_or_else(|err| panic!("session runs: {err:#}"));
        let check = PathResolver::new(root.as_path(), root.as_path()).expect("resolver");
        let content = check
            .read_to_string(&root.join("f1.txt").expect("join"))
            .expect("read file");
        // `cmd` emits CRLF; the proof is handle freshness, not line endings.
        assert_eq!(content.replace("\r\n", "\n"), "one\n");
    }
}

/// Run a script with the recording mock over a fresh tempdir root,
/// returning the tempdir (kept alive) and the mock for env assertions.
/// Recorded envs are exactly the script env each spawn would receive.
fn run_isolated_case(script: &str) -> (oxdock_fs::GuardedTempDir, MockProcessManager) {
    let steps = crate::parse_script(script).expect("isolated case parses");
    let temp = GuardedPath::tempdir().expect("tempdir");
    let root = temp.as_guarded_path().clone();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver"));
    let mock = MockProcessManager::default();
    run_steps_with_manager(fs, &steps, mock.clone(), ExecIo::new())
        .unwrap_or_else(|err| panic!("isolated case runs: {err:#}"));
    (temp, mock)
}

#[test]
fn isolated_scrubs_outer_env_for_children() {
    let (_temp, mock) = run_isolated_case(indoc! {r#"
        ENV OUTER=topsecret
        ISOLATED {
            RUN "echo hi"
        }
    "#});
    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert!(
        !runs[0].envs.contains_key("OUTER"),
        "scrubbed name must not reach children: {:?}",
        runs[0].envs
    );
}

#[test]
fn isolated_allowlist_reads_outer_scope() {
    let (_temp, mock) = run_isolated_case(indoc! {r#"
        ENV KEEP=yes
        ENV DROP=no
        ISOLATED {
            INHERIT_ENV [KEEP]
            RUN "echo hi"
        }
    "#});
    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].envs.get("KEEP").map(String::as_str), Some("yes"));
    assert!(
        !runs[0].envs.contains_key("DROP"),
        "unlisted names stay out: {:?}",
        runs[0].envs
    );
}

#[test]
fn isolated_allowlist_prefers_outer_override_over_seed() {
    // The discriminator for snapshot-copy vs host-re-mirroring: the
    // parent overrides a seeded name, and the block allowlist must
    // copy the enclosing override, not reseed the host value.
    let (_temp, mock) = run_isolated_case(indoc! {r#"
        ENV PATH=/custom/bin
        ISOLATED {
            INHERIT_ENV [PATH]
            RUN "echo hi"
        }
    "#});
    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].envs.get("PATH").map(String::as_str),
        Some("/custom/bin"),
        "allowlist must copy the enclosing override, not the host seed: {:?}",
        runs[0].envs
    );
}

#[test]
fn isolated_absent_names_stay_absent() {
    // Listing a name the outer scope lacks is not an error: the block
    // simply runs without it, matching top-level INHERIT_ENV.
    let temp = GuardedPath::tempdir().expect("tempdir");
    let root = temp.as_guarded_path().clone();
    let steps = crate::parse_script(indoc! {r#"
        ISOLATED {
            INHERIT_ENV [OXDOC_DEFINITELY_ABSENT_12345]
            WRITE ok.txt done
        }
        LET $b: STRING = READ ok.txt
        ASSERT_EQ $b "done"
    "#})
    .expect("absent allowlist parses");
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver"));
    run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
        .unwrap_or_else(|err| panic!("absent allowlist runs: {err:#}"));
}

#[test]
fn isolated_nesting_narrows_monotonically() {
    let (_temp, mock) = run_isolated_case(indoc! {r#"
        ENV A=1
        ENV B=2
        ENV C=3
        ISOLATED {
            INHERIT_ENV [A, B, C]
            ISOLATED {
                INHERIT_ENV [A, B]
                ISOLATED {
                    INHERIT_ENV [A]
                    RUN "echo deep"
                }
                RUN "echo mid"
            }
            RUN "echo outer"
        }
    "#});
    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 3);
    let keys = |i: usize| {
        let mut names: Vec<&str> = runs[i]
            .envs
            .keys()
            .filter(|k| ["A", "B", "C"].contains(&k.as_str()))
            .map(String::as_str)
            .collect();
        names.sort_unstable();
        names
    };
    assert_eq!(keys(0), vec!["A"], "deepest level keeps only A");
    assert_eq!(keys(1), vec!["A", "B"], "middle level keeps A and B");
    assert_eq!(keys(2), vec!["A", "B", "C"], "outer level keeps all three");
}

#[test]
fn isolated_restores_env_on_exit() {
    let (_temp, mock) = run_isolated_case(indoc! {r#"
        ENV M=outer
        ISOLATED {
            ENV M=inner
            RUN "echo hi"
        }
        RUN "echo hi"
    "#});
    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].envs.get("M").map(String::as_str), Some("inner"));
    assert_eq!(runs[1].envs.get("M").map(String::as_str), Some("outer"));
}

#[test]
fn isolated_shares_vars_and_files() {
    // Only env: is scrubbed. Bindings, pipes, and files flow through.
    let temp = GuardedPath::tempdir().expect("tempdir");
    let root = temp.as_guarded_path().clone();
    let steps = crate::parse_script(indoc! {r#"
        LET $who: STRING = "world"
        ENV MODE=outer
        ISOLATED {
            ENV MODE=inner
            WRITE hello.txt "hi {{ $who }} {{ env:MODE }}"
        }
        LET $back: STRING = "{{ env:MODE }}"
        ASSERT_EQ $back "outer"
    "#})
    .expect("sharing case parses");
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver"));
    run_steps_with_manager(fs, &steps, MockProcessManager::default(), ExecIo::new())
        .unwrap_or_else(|err| panic!("sharing case runs: {err:#}"));
    let check = PathResolver::new(root.as_path(), root.as_path()).expect("resolver");
    let body = check
        .read_to_string(&root.join("hello.txt").expect("join"))
        .expect("read file");
    assert_eq!(body, "hi world inner");
}

#[test]
fn isolated_works_inside_func() {
    let (_temp, mock) = run_isolated_case(indoc! {r#"
        ENV SECRET=topsecret
        FUNC PROBE(): VOID {
            ISOLATED {
                RUN "echo hi"
            }
        }
        PROBE()
    "#});
    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert!(
        !runs[0].envs.contains_key("SECRET"),
        "function-contained block scrubs too: {:?}",
        runs[0].envs
    );
}

#[test]
fn isolated_async_task_inherits_scrub() {
    let (_temp, mock) = run_isolated_case(indoc! {r#"
        ENV SECRET=topsecret
        ENV KEEP=yes
        ISOLATED {
            INHERIT_ENV [KEEP]
            LET $t: HANDLE<VOID> = ASYNC { RUN "echo hi" }
            AWAIT $t
        }
    "#});
    let spawns = mock.spawn_log();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].envs.get("KEEP").map(String::as_str), Some("yes"));
    assert!(
        !spawns[0].envs.contains_key("SECRET"),
        "async child of a block stays scrubbed: {:?}",
        spawns[0].envs
    );
}

#[test]
fn isolated_inside_async_scopes_to_task() {
    let (_temp, mock) = run_isolated_case(indoc! {r#"
        ENV SECRET=topsecret
        LET $t: HANDLE<VOID> = ASYNC {
            ISOLATED {
                RUN "echo hi"
            }
        }
        AWAIT $t
    "#});
    let spawns = mock.spawn_log();
    assert_eq!(spawns.len(), 1);
    assert!(
        !spawns[0].envs.contains_key("SECRET"),
        "block inside a task scrubs that task: {:?}",
        spawns[0].envs
    );
}

#[test]
fn plain_block_keeps_outer_env_for_children() {
    // Control for the scrub tests below: an ordinary scoped block is
    // transparent to envs, so only ISOLATED drops outer names.
    let (_temp, mock) = run_isolated_case(indoc! {r#"
        ENV OUTER=topsecret
        [bool:true] {
            RUN "echo hi"
        }
    "#});
    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].envs.get("OUTER").map(String::as_str),
        Some("topsecret"),
        "plain blocks must not scrub: {:?}",
        runs[0].envs
    );
}

#[test]
fn isolated_allowlist_prefers_outer_scope_over_host() {
    // The discriminating proof: when host and outer scope disagree on a
    // listed name, the child sees the OUTER value. A host-reading
    // implementation would answer "from-host" here.
    // RAII-guarded invented probe (not a real env var, so no constant).
    let _host = TestEnvGuard::set("OXDOCK_OUTER_WINS_PROBE", "from-host");
    let (_temp, mock) = run_isolated_case(indoc! {r#"
        ENV OXDOCK_OUTER_WINS_PROBE=from-outer
        ISOLATED {
            INHERIT_ENV [OXDOCK_OUTER_WINS_PROBE]
            RUN "echo hi"
        }
    "#});
    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0]
            .envs
            .get("OXDOCK_OUTER_WINS_PROBE")
            .map(String::as_str),
        Some("from-outer"),
        "allowlist must read the outer scope, never the host: {:?}",
        runs[0].envs
    );
}

#[test]
fn isolated_allowlist_cannot_reach_host_only_names() {
    // Airtightness: a name the host exports but no outer scope routed
    // stays absent even when the inner allowlist names it. Listing is
    // necessary but not sufficient; outer-scope presence decides.
    let _host = oxdock_sys_test_utils::TestEnvGuard::set("OXDOC_HOST_ONLY_PROBE", "host");
    let (_temp, mock) = run_isolated_case(indoc! {r#"
        ENV ELSEWHERE=yes
        ISOLATED {
            INHERIT_ENV [OXDOC_HOST_ONLY_PROBE]
            RUN "echo hi"
        }
    "#});
    let runs = mock.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert!(
        !runs[0].envs.contains_key("OXDOC_HOST_ONLY_PROBE"),
        "host-only names must not cross the boundary: {:?}",
        runs[0].envs
    );
    assert!(
        !runs[0].envs.contains_key("ELSEWHERE"),
        "unlisted outer names stay out too: {:?}",
        runs[0].envs
    );
}

/// Run a script with the real process manager over a fresh tempdir root,
/// returning the tempdir (kept alive). Real spawns prove tier injection.
fn run_seeded_case(script: &str) -> oxdock_fs::GuardedTempDir {
    use oxdock_fs::PathResolver;
    let steps = crate::parse_script(script).expect("tiered case parses");
    let temp = GuardedPath::tempdir().expect("tempdir");
    let root = temp.as_guarded_path().clone();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver"));
    run_steps_with_manager(
        fs,
        &steps,
        oxdock_process::default_process_manager(),
        ExecIo::new(),
    )
    .unwrap_or_else(|err| panic!("tiered case runs: {err:#}"));
    temp
}

fn read_case_file(temp: &oxdock_fs::GuardedTempDir, name: &str) -> String {
    use oxdock_fs::PathResolver;
    let root = temp.as_guarded_path().clone();
    let reader = PathResolver::new(root.as_path(), root.as_path()).expect("resolver");
    reader
        .read_to_string(&root.join(name).expect("join"))
        .expect("case file readable")
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns real OS processes, which die under Miri isolation"
)]
fn seeded_host_path_runs_shell_without_prelude() {
    // No INHERIT_ENV at all: the mirrored host PATH still resolves the
    // shell (`sh` or `cmd` per platform).
    run_seeded_case(indoc! {r#"
        RUN "echo tier-ok"
    "#});
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns real OS processes, which die under Miri isolation"
)]
fn seeded_path_visible_to_expansion() {
    // Contract-admitted, no declaration needed: the mirrored host
    // PATH is visible to expansion when the host defines it, empty
    // otherwise. Proves `ENV_CONTRACTS.md` baseline reads pass the
    // static gate.
    let temp = run_seeded_case(indoc! {r#"
        WRITE path.txt "{{ env:PATH }}"
    "#});
    let expected = std::env::var(oxdock_fs::env::os::PATH).unwrap_or_default();
    assert_eq!(read_case_file(&temp, "path.txt"), expected);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns real OS processes, which die under Miri isolation"
)]
fn seeded_explicit_path_wins_over_seed() {
    let temp = run_seeded_case(indoc! {r#"
        ENV PATH=/custom/bin
        WRITE path.txt "{{ env:PATH }}"
    "#});
    assert_eq!(read_case_file(&temp, "path.txt"), "/custom/bin");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns real OS processes, which die under Miri isolation"
)]
fn seeded_tmpdir_mirrors_or_absent() {
    // TMPDIR mirrors the host when set, absents when not. Unix-family:
    // Windows scripts needing it route `INHERIT_ENV`.
    let temp = run_seeded_case(indoc! {r#"
        WRITE tmpdir.txt "{{ env:TMPDIR }}"
    "#});
    let expected = std::env::var(oxdock_fs::env::os::unix::TMPDIR).unwrap_or_default();
    assert_eq!(read_case_file(&temp, "tmpdir.txt"), expected);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns real OS processes, which die under Miri isolation"
)]
fn seeded_term_mirrors_or_absent() {
    let temp = run_seeded_case(indoc! {r#"
        WRITE term.txt "{{ env:TERM }}"
    "#});
    let expected = std::env::var(oxdock_fs::env::os::unix::TERM).unwrap_or_default();
    assert_eq!(read_case_file(&temp, "term.txt"), expected);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns real OS processes, which die under Miri isolation"
)]
fn isolated_reseeds_factory_defaults() {
    // The discriminating parity proof: top level and block see the
    // identical seed, and outer customs stay out of the block. The
    // script spawns nothing (WRITE/ENV only), so the proof runs on
    // every platform; the PATH expectation mirrors the host or absents.
    // Every read is declared: top-level names via the header, block
    // names via the in-block allowlist. Outer customs never enter the
    // block: without an allowlist entry the static gate rejects the
    // read before the first step (proven by the negative test below),
    // so no `inner-custom.txt` exists to assert on.
    let temp = run_seeded_case(indoc! {r#"
        ENV OUTER_CUSTOM=outer-val
        WRITE top-path.txt "{{ env:PATH }}"
        WRITE top-tmp.txt "{{ env:TMPDIR }}"
        ISOLATED {
            WRITE inner-path.txt "{{ env:PATH }}"
            WRITE inner-tmp.txt "{{ env:TMPDIR }}"
        }
    "#});
    let expected_path = std::env::var(oxdock_fs::env::os::PATH).unwrap_or_default();
    assert_eq!(read_case_file(&temp, "top-path.txt"), expected_path);
    assert_eq!(
        read_case_file(&temp, "inner-path.txt"),
        expected_path,
        "ISOLATED reseeds the identical seed"
    );
    assert_eq!(
        read_case_file(&temp, "inner-tmp.txt"),
        read_case_file(&temp, "top-tmp.txt"),
        "seeded temp matches across the block boundary"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns real OS processes, which die under Miri isolation"
)]
fn isolated_undeclared_outer_custom_fails_statically() {
    // Companion to the reseed proof: an outer custom read inside
    // ISOLATED without an allowlist entry fails before the first step,
    // so customs can never leak into the block at runtime.
    let steps = crate::parse_script(indoc! {r#"
        ENV OUTER_CUSTOM=outer-val
        ISOLATED {
            WRITE inner-custom.txt "{{ env:OUTER_CUSTOM }}"
        }
    "#})
    .expect("isolated negative case parses");
    let err = run_expect_err(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
    );
    assert!(
        format!("{err:#}").contains("undeclared environment variable `env:OUTER_CUSTOM`"),
        "{err:#}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns real OS processes, which die under Miri isolation"
)]
fn seeded_no_prelude_child_env_holds_boundary() {
    // The closedness regression proof: a script declaring NOTHING
    // spawns a child whose environment carries the host-mirrored
    // essentials, never ambient secrets. Past failure mode:
    // the operator's `$SHELL` (zsh) re-polluted scrubbed children with
    // host vars via `/etc/zshenv` and `getpwuid` synthesis. Batch
    // execution is pinned to `sh`/`cmd`, so the dump below is
    // deterministic on every host, every platform.
    let probe = TestEnvGuard::set("OXDOCK_SEED_AUDIT_PROBE", "host-secret");
    let _probe = probe;
    let temp = run_seeded_case(indoc! {r#"
        [family:unix] RUN "env > env.txt"
        [family:windows] RUN "set > env.txt"
    "#});
    let body = read_case_file(&temp, "env.txt");
    let mut got = HashMap::new();
    for line in body.lines() {
        if let Some((k, v)) = line.split_once('=') {
            got.insert(k.to_string(), v.to_string());
        }
    }
    // Mirror or absent: the child carries the host value when the
    // host defines the name, and nothing otherwise. Never invented.
    // Read-only: parallel tests cannot skew these.
    fn assert_seeded(got: &HashMap<String, String>, name: &str) {
        match std::env::var(name).ok() {
            Some(host) => assert_eq!(
                got.get(name).map(String::as_str),
                Some(host.as_str()),
                "{name} must mirror the host: {got:?}"
            ),
            None => assert!(
                !got.contains_key(name),
                "{name} must stay absent when the host lacks it: {got:?}"
            ),
        }
    }
    // Seed-derived assertions: every declared row mirrors the host or
    // stays absent. Adding a seed row needs no edit here.
    for entry in oxdock_process::env_policy::current_platform_seed() {
        assert_seeded(&got, entry.name);
    }
    // No ambient secrets anywhere, on any platform.
    assert!(
        !got.contains_key("OXDOCK_SEED_AUDIT_PROBE"),
        "host probe leaked: {got:?}"
    );
    assert!(
        !got.contains_key("CARGO_HOME")
            && !got.contains_key("GNUPGHOME")
            && !got.contains_key("SSH_AUTH_SOCK"),
        "credential-adjacent host names leaked: {got:?}"
    );
    // No synthesized cargo routing: the target dir is not seeded at
    // all. Scripts that need it declare it explicitly.
    assert!(
        !got.contains_key("CARGO_TARGET_DIR"),
        "CARGO_TARGET_DIR must not seed: {got:?}"
    );
}

#[test]
fn inherit_env_description_names_no_seed_rows() {
    // The INHERIT_ENV description must point at the contract, never
    // enumerate seeded names: any backticked baseline name here fails,
    // forcing authors back to the pointer. Pure metadata, no spawns.
    let description = crate::all_metadata()
        .into_iter()
        .find(|meta| meta.name == "INHERIT_ENV")
        .expect("INHERIT_ENV registered")
        .description;
    // Normalized: source line-breaks must never break the pointer check.
    let flat = description.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flat.contains("OxDock Environment Variable Contracts"),
        "INHERIT_ENV description must point at the contract"
    );
    for entry in oxdock_process::env_policy::describe_baseline_defaults() {
        assert!(
            !description.contains(&format!("`{}`", entry.name)),
            "INHERIT_ENV description enumerates seeded name `{}`; point at the contract instead",
            entry.name
        );
    }
}

#[test]
fn task_tails_caps_at_64k_and_counts_drops() {
    use super::io::TeeStream;
    use super::state::TaskTails;
    let mut tails = TaskTails::new();
    tails.push(TeeStream::Stdout, b"hello");
    tails.push(TeeStream::Stderr, b"oops");
    tails.push(TeeStream::Stdout, &[b'x'; 100_000]);
    let (out, err, dropped) = tails.snapshot();
    assert_eq!(out.len(), 64 * 1024, "head drops keep the cap");
    assert!(out.ends_with("xxx"), "tail survives eviction");
    assert_eq!(err, "oops");
    assert!(dropped > 0, "dropped head bytes are counted");
    let (again, _, _) = tails.snapshot();
    assert_eq!(out, again, "snapshots are non-destructive");
}

#[test]
fn sweep_evicts_oldest_finished_past_cap() {
    use super::state::{MAX_RETAINED_FINISHED, TaskEntry, TaskTails};
    let mut state = create_exec_state(MockFs::new());
    let mut ids = Vec::new();
    for _ in 0..=MAX_RETAINED_FINISHED {
        let id = state.alloc_task_id().expect("alloc under cap");
        let entry = Arc::new(TaskEntry::new(
            Box::new(BlockingHandle {
                script: String::new(),
                kills: Arc::new(Mutex::new(Vec::new())),
                state: Arc::new((Mutex::new(true), std::sync::Condvar::new())),
            }),
            false,
            Arc::new(Mutex::new(TaskTails::new())),
        ));
        state
            .named_tasks
            .lock()
            .unwrap()
            .insert(id, Arc::clone(&entry));
        ids.push(id);
        // The thread behind a finished entry has exited: release its
        // slot the way the worker-end guard would, so the sweep test
        // exercises eviction rather than admission refusal.
        state
            .live_tasks
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
    state.alloc_task_id().expect("alloc triggers sweep");
    let named = state.named_tasks.lock().unwrap();
    assert_eq!(named.len(), MAX_RETAINED_FINISHED, "cap is a hard cap");
    assert!(!named.contains_key(&ids[0]), "oldest finished evicted");
    assert!(
        named.contains_key(&ids[ids.len() - 1]),
        "newest finished kept"
    );
}

#[test]
fn alloc_refuses_past_max_running_tasks() {
    use super::state::MAX_RUNNING_TASKS;
    let mut state = create_exec_state(MockFs::new());
    for _ in 0..MAX_RUNNING_TASKS {
        state.alloc_task_id().expect("alloc under cap");
    }
    let err = state.alloc_task_id().expect_err("cap must refuse");
    assert!(
        err.to_string().contains("concurrency limit exceeded"),
        "{err:#}"
    );
    // A released slot admits again: the count tracks live threads,
    // not table entries.
    state
        .live_tasks
        .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    state.alloc_task_id().expect("slot freed");
}

#[test]
fn observe_completion_reports_running_then_finished() {
    use super::state::{TaskEntry, TaskTails};
    let live = Arc::new(TaskEntry::new(
        Box::new(BlockingHandle {
            script: String::new(),
            kills: Arc::new(Mutex::new(Vec::new())),
            state: Arc::new((Mutex::new(false), std::sync::Condvar::new())),
        }),
        true,
        Arc::new(Mutex::new(TaskTails::new())),
    ));
    let snap = live.observe_completion();
    assert!(snap.running, "pending handle reads running");

    let done = Arc::new(TaskEntry::new(
        Box::new(BlockingHandle {
            script: String::new(),
            kills: Arc::new(Mutex::new(Vec::new())),
            state: Arc::new((Mutex::new(true), std::sync::Condvar::new())),
        }),
        true,
        Arc::new(Mutex::new(TaskTails::new())),
    ));
    let snap = done.observe_completion();
    assert!(!snap.running, "completed handle reads finished");
    let again = done.observe_completion();
    assert!(!again.running, "repeat polls stay finished");
    assert_eq!(again.exit_code, snap.exit_code, "outcome is cached");
}

/// Seed a lib file into a fresh `MockFs` for file-import tests.
fn seed_lib(fs: &MockFs, name: &str, contents: &str) {
    let path = fs.root().join(name).expect("join lib path");
    fs.write_file(&path, contents.as_bytes())
        .expect("seed lib file");
}

fn parse_entry(src: &str) -> Vec<Step> {
    crate::parse_script(src).expect("entry parses")
}

#[test]
fn forward_reference_caller_before_callee_runs() {
    // Item 4: callees resolve regardless of definition order.
    // Parse-time pre-declaration hoists top-level names; the LET
    // below runs after both definitions so runtime order holds.
    // Note: `{{ CALLER() }}` stays an unknown placeholder by
    // design (script funcs never resolve in templates); bind
    // through LET instead.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        FUNC CALLER(): STRING {
         RETURN CALLEE()
        }
        FUNC CALLEE(): STRING {
         RETURN "forward-ok"
        }
        LET $x: STRING = CALLER()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("forward ref runs");
    assert_eq!(
        bindings.get("x").and_then(|v| v.as_str()),
        Some("forward-ok")
    );
}

#[test]
fn file_scope_top_level_let_visible_in_func_and_template() {
    // Hard isolation (#322): an entry top-level `LET` never flows
    // into a `FUNC` body. The body must take it as an argument.
    // Module file globals stay visible through the module store;
    // entry globals do not.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        LET $OUT: STRING = "shared"
        FUNC FETCH(): STRING {
         RETURN $OUT
        }
        LET $v: STRING = FETCH()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("undefined variable"),
        "entry top-level LET must not leak into FUNC, got: {err:#}"
    );
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        LET $OUT: STRING = "shared"
        FUNC FETCH($OUT: STRING): STRING {
         RETURN $OUT
        }
        LET $v: STRING = FETCH($OUT)
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("explicit argument must pass");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("shared"));
}

#[test]
fn file_import_module_top_level_let_visible_through_func() {
    // Issue A (module side): a lib top-level `LET` seeds the module
    // environment its exported FUNCs resolve against, so shared
    // config lives once in the lib instead of as zero-arg FUNCs.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                LET $SEG: STRING = ".oxdock-codebook"
                FUNC SEG(): STRING {
                 RETURN $SEG
                }
                EXPORT SEG
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS CB]
        LET $v: STRING = CB::SEG()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("module LET reads through FUNC view");
    assert_eq!(
        bindings.get("v").and_then(|v| v.as_str()),
        Some(".oxdock-codebook")
    );
}

#[test]
fn template_bare_harvest_direct_call_fails_bind_via_let() {
    // Issue B: `{{ WHERE() }}` on a bare-harvested script FUNC fails
    // by design (placeholders resolve only the pure-host table;
    // script bodies never execute in template position). The LET
    // binding is the supported path: it resolves through the
    // harvest and interpolates via `{{ $w }}`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC WHERE(): STRING {
                 RETURN "common-ok"
                }
                EXPORT WHERE
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD, [FUNC WHERE FROM "lib.oxdock"]]
        LET $w: STRING = WHERE()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("harvest resolves in LET position");
    assert_eq!(
        bindings.get("w").and_then(|v| v.as_str()),
        Some("common-ok")
    );
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC WHERE(): STRING {
                 RETURN "common-ok"
                }
                EXPORT WHERE
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD, [FUNC WHERE FROM "lib.oxdock"]]
        ECHO "direct: {{ WHERE() }}"
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("placeholder function 'SCRIPT::WHERE' is a script function"),
        "bare-harvest placeholder must name the qualified culprit, got: {err:#}"
    );
    assert!(
        format!("{err:#}").contains("bind the result first with LET"),
        "placeholder error must point at the LET binding path, got: {err:#}"
    );
}

#[test]
fn file_import_registers_alias_and_calls() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC DOUBLE($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT DOUBLE
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        LET $d: STRING = LIB::DOUBLE("hi")
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("import runs");
    assert_eq!(bindings.get("d").and_then(|v| v.as_str()), Some("hi"));
    assert!(!bindings.contains_key("inner"), "{bindings:?}");
}

#[test]
fn file_import_qualified_call_ignores_shadowing_local() {
    // #305: a qualified `ALIAS::FUNC` call resolves against the
    // imported module's exports, never a same-named local FUNC. The
    // local takes two args, the import takes one; the one-arg
    // qualified call must validate against the import.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC DENIED($base: STRING): BOOL {
                 RETURN false
                }
                EXPORT DENIED
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS CB]
        FUNC DENIED($path: STRING, $deny: LIST<STRING>): BOOL {
         RETURN false
        }
        FUNC T($base: STRING): BOOL {
         LET $hit: BOOL = CB::DENIED($base)
         RETURN $hit
        }
        LET $r: BOOL = T("x")
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("qualified call resolves to the import, not the local shadow");
    assert_eq!(bindings.get("r").and_then(|v| v.as_bool()), Some(false));
}

#[test]
fn file_import_unknown_qualified_function_fails_statically() {
    // #305: the closure pass knows every export under a file alias,
    // so `ALIAS::TYPO` fails at validation instead of passing
    // dry-run and failing only at runtime.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC DENIED($base: STRING): BOOL {
                 RETURN false
                }
                EXPORT DENIED
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS CB]
        FUNC T($base: STRING): BOOL {
         LET $hit: BOOL = CB::NO_SUCH_FUNC($base)
         RETURN $hit
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown function `CB::NO_SUCH_FUNC`"),
        "{err:#}"
    );
}

#[test]
fn list_append_evaluates_call_shaped_item() {
    // A bare call in command-arg position evaluates (same as
    // assignment values, RUN-exec items, and statement calls):
    // the list gains the return value, never the source text.
    fn strings(v: Option<&Value>) -> Vec<String> {
        v.and_then(|v| v.as_list())
            .map(|l| {
                l.iter()
                    .map(|i| i.as_str().unwrap_or("?").to_string())
                    .collect()
            })
            .unwrap_or_default()
    }
    let steps = parse_entry(indoc! {r#"
        FUNC MAKE(): STRING { RETURN "made" }
        LET $a: LIST<STRING> = []
        LIST_APPEND $a MAKE()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("call-shaped item evaluates");
    assert_eq!(strings(bindings.get("a")), vec!["made".to_string()]);
}

#[test]
fn list_append_unknown_call_shaped_item_fails_loud() {
    // Unknown callees in arg position fail (unknown-function),
    // never silently append the source text and poison the list.
    let err = crate::parse_script(indoc! {r#"
        LET $a: LIST<STRING> = []
        LIST_APPEND $a NOPE()
    "#})
    .expect_err("unknown call-shaped item must fail");
    assert!(
        format!("{err:#}").contains("unknown function `NOPE`"),
        "{err:#}"
    );
}

#[test]
fn file_import_unknown_call_in_zero_function_module_fails() {
    // The alias set (not a func-key prefix scan) proves the namespace
    // known: a module exporting only a TYPE still rejects `T::TYPO`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "types.oxdock",
        indoc! {r#"
                TYPE ID = STRING
                EXPORT TYPE ID
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["types.oxdock" AS T]
        FUNC U($x: STRING): STRING {
         LET $y: STRING = T::NO_SUCH_FUNC($x)
         RETURN $y
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown function `T::NO_SUCH_FUNC`"),
        "{err:#}"
    );
}

#[test]
fn file_import_let_capture_binds_top_level_return() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            RETURN "lib-value"
        "#},
    );
    let steps = parse_entry("LET $r: STRING = IMPORT [\"lib.oxdock\" AS LIB]\n");
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("import capture runs");
    assert_eq!(
        bindings.get("r").and_then(|v| v.as_str()),
        Some("lib-value")
    );
}

#[test]
fn file_import_let_capture_defers_non_string_decl_to_runtime() {
    // Static capture yield cannot spell a whole-file import's pipeline
    // value, so it defers: validation passes and the `STRING`-into-
    // `INT` mismatch surfaces at runtime coercion, never as a static
    // exact mismatch (mirroring `CALL` returning the wrong type).
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            RETURN "lib-value"
        "#},
    );
    let steps = parse_entry("LET $n: INT = IMPORT [\"lib.oxdock\" AS LIB]\n");
    let err = match run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    ) {
        Ok(_) => panic!("string import into int must fail"),
        Err(err) => err,
    };
    assert_eq!(err.key(), diagnostics::KEY_DSL_COERCE_TYPE_MISMATCH);
}

#[test]
fn file_import_harvest_capture_checks_text_statically() {
    // Harvest captures check as captured stdout `TEXT` (never the
    // deferral whole-file imports get): an `INT` declaration over a
    // func harvest fails static validation with the capture-mismatch
    // key instead of reaching runtime coercion. Hand-built: the
    // parser holds harvests at statement level
    // (`parse_single_file_import`), so only constructed steps reach
    // the yield with a harvest payload.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "ok"
            }
            EXPORT FOO
        "#},
    );
    let steps = vec![Step {
        guard: None,
        kind: StepKind::Bind {
            var: "n".into(),
            decl_type: "INT".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Capture(Box::new(StepKind::ImportFuncs {
                path: "lib.oxdock".to_string(),
                alias: None,
                func_names: vec!["FOO".to_string()],
                type_names: Vec::new(),
            })),
        },
        scope_enter: 0,
        scope_exit: 0,
        line: 1,
        col: 0,
    }];
    let err = match run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    ) {
        Ok(_) => panic!("harvest capture into int must fail statically"),
        Err(err) => err,
    };
    assert_eq!(err.key(), diagnostics::KEY_DSL_CHECK_CAPTURE_MISMATCH);
}

#[test]
fn file_import_isolates_bindings_and_env() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                LET $inner: STRING = "leaked"
                ENV FOO=lib
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        ENV FOO=entry
        LET $before: STRING = "x"
        IMPORT ["lib.oxdock" AS LIB]
    "#});
    let mut state = create_exec_state(fs);
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("import runs");
    // Caller's bindings survive; the import's do not leak.
    assert!(
        state
            .var_scopes
            .first()
            .is_some_and(|s| s.contains_key("before"))
    );
    assert!(!state.var_scopes.iter().any(|s| s.contains_key("inner")));
    // Script env reverts to the caller's.
    assert_eq!(state.get_env("FOO"), Some("entry"));
}

/// Module law, vars/mutate leg: a module function mutating a name
/// declared in BOTH files must hit the module store, never the
/// caller. Both files pass validation (each declares its own `$m`),
/// so only the runtime boundary decides.
#[test]
fn file_import_function_mutation_stays_in_module_store() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                LET $m: STRING = "module-orig"
                FUNC TOUCH(): STRING {
                    $m = "touched-by-function"
                    RETURN $m
                }
                FUNC READ(): STRING {
                    RETURN $m
                }
                EXPORT TOUCH
                EXPORT READ
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        LET $m: STRING = "caller-orig"
        LET $r: STRING = LIB::TOUCH()
        LET $again: STRING = LIB::READ()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("import runs");
    assert_eq!(
        bindings.get("r").and_then(|v| v.as_str()),
        Some("touched-by-function")
    );
    assert_eq!(
        bindings.get("again").and_then(|v| v.as_str()),
        Some("touched-by-function"),
        "module store holds the mutation across calls"
    );
    assert_eq!(
        bindings.get("m").and_then(|v| v.as_str()),
        Some("caller-orig"),
        "caller binding intact: callee mutated its own store"
    );
}

/// Module law, vars/read leg: a module function naming a
/// caller-only variable fails closed instead of observing it.
#[test]
fn file_import_function_read_of_caller_var_fails() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC SNIFF(): STRING {
                    RETURN $carrier
                }
                EXPORT SNIFF
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        LET $carrier: STRING = "importer-secret"
        LET $got: STRING = LIB::SNIFF()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:?}").contains("undefined variable `$carrier`"),
        "fails naming the unobservable variable: {err:?}"
    );
}

/// Entry capture: an entry `FUNC` observes the entry's top-level
/// `LET`s in `RUN [...]` args, exactly like straight-line code.
/// Regression for #303, where script-scope `LET $container_image`
/// resolved in `ECHO` templates but failed the pre-pass in `RUN`
/// args with `undefined variable`.
#[test]
fn entry_function_run_argv_sees_entry_let() {
    // Hard isolation (#322): entry bindings cross into a callee only
    // as explicit arguments. The container image arrives as a param,
    // never through the ambient scope.
    let fs = MockFs::new();
    let mock = MockProcessManager::default();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        LET $container_image: STRING = "mock-container-image"
        FUNC BUILD($image: STRING): VOID {
            WORKSPACE LOCAL
            RUN ["docker", "build", "-t", $image, "."]
        }
        FUNC PROBE($image: STRING): VOID {
            ECHO "probing {{ $image }}"
        }
        BUILD($container_image)
        PROBE($container_image)
    "#});
    run_steps_with_manager(Box::new(fs), &steps, mock.clone(), ExecIo::new())
        .expect("entry lets resolve in RUN argv and templates inside FUNC");
    let runs = mock.recorded_argv_runs();
    assert_eq!(runs.len(), 1, "one RUN argv dispatch: {runs:?}");
    assert_eq!(
        runs[0].argv,
        vec!["docker", "build", "-t", "mock-container-image", "."],
        "the script-scope LET flows into RUN args inside FUNC"
    );
}

/// Entry capture, failure leg: an undeclared name fails the same way
/// in `RUN [...]` args and in `{{ }}` templates, never later at
/// runtime for one and at the gate for the other.
#[test]
fn entry_function_arg_and_template_share_one_gate() {
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        WORKSPACE LOCAL
        FUNC FOO(): VOID {
            RUN ["echo", "hi", $nope]
        }
        FOO()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:?}").contains("undefined variable `$nope`"),
        "RUN args reject undeclared names: {err:?}"
    );
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        WORKSPACE LOCAL
        FUNC FOO(): VOID {
            ECHO "hi {{ $nope }}"
        }
        FOO()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:?}").contains("undefined variable `$nope`"),
        "templates reject undeclared names through the same gate: {err:?}"
    );
}

/// Module law, vars/append leg: `LIST_APPEND` from a module function
/// targets the module-global list, never a same-named caller list.
#[test]
fn file_import_function_appends_own_module_list() {
    fn strings(v: Option<&Value>) -> Vec<String> {
        v.and_then(|v| v.as_list())
            .map(|l| {
                l.iter()
                    .map(|i| i.as_str().unwrap_or("?").to_string())
                    .collect()
            })
            .unwrap_or_default()
    }
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                LET $items: LIST<STRING> = ["a"]
                FUNC ADD($x: STRING): LIST<STRING> {
                    LIST_APPEND $items $x
                    RETURN $items
                }
                EXPORT ADD
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        LET $items: LIST<STRING> = ["caller"]
        LET $r: LIST<STRING> = LIB::ADD("b")
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("import runs");
    assert_eq!(strings(bindings.get("r")), vec!["a", "b"]);
    assert_eq!(
        strings(bindings.get("items")),
        vec!["caller"],
        "caller list untouched by module append"
    );
}

/// Module law, env leg, importer-to-module direction: caller `ENV`
/// never flows into module functions. The lib declares the name via
/// its own `INHERIT_ENV` (host-only channel); with no host value
/// present the read must fail instead of observing the caller.
#[test]
fn file_import_function_env_ignores_caller() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                INHERIT_ENV [OXDOCK_TEST_ISOLATION_PROBE_QZX9]
                FUNC READENV(): STRING {
                    RETURN "{{ env:OXDOCK_TEST_ISOLATION_PROBE_QZX9 }}"
                }
                EXPORT READENV
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        ENV OXDOCK_TEST_ISOLATION_PROBE_QZX9=caller-value
        IMPORT ["lib.oxdock" AS LIB]
        LET $v: STRING = LIB::READENV()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("import runs");
    assert_eq!(
        bindings.get("v").and_then(|v| v.as_str()),
        Some(""),
        "declared-but-host-absent env reads empty; the caller value must not leak in"
    );
}

/// Module law, env leg, module-to-importer direction: `ENV` set
/// inside a module function does not leak back into the caller.
#[test]
fn file_import_function_env_does_not_leak_out() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC SETIT(): STRING {
                    ENV OXDOCK_TEST_ISOLATION_PROBE_QZX9=callee-value
                    RETURN "done"
                }
                EXPORT SETIT
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        ENV OXDOCK_TEST_ISOLATION_PROBE_QZX9=entry-value
        IMPORT ["lib.oxdock" AS LIB]
        LET $d: STRING = LIB::SETIT()
        LET $after: STRING = "{{ env:OXDOCK_TEST_ISOLATION_PROBE_QZX9 }}"
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("import runs");
    assert_eq!(
        bindings.get("after").and_then(|v| v.as_str()),
        Some("entry-value"),
        "caller env intact after module call"
    );
}

/// Module law, cwd leg (#322): the callee jail is lexical, not
/// ambient. A module function observes the snapshot root regardless
/// of the caller working directory: same args, any caller cwd, same
/// result. A callee needing the caller directory takes it as a path
/// argument.
#[test]
fn file_import_function_cwd_is_definition_site() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                IMPORT [STD]
                FUNC WHERE(): STRING {
                    LET $c: STRING = CWD()
                    RETURN $c
                }
                EXPORT WHERE
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        IMPORT ["lib.oxdock" AS LIB]
        MKDIR sub
        WORKDIR sub
        LET $here: STRING = CWD()
        LET $there: STRING = LIB::WHERE()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("import runs");
    let here = bindings
        .get("here")
        .and_then(|v| v.as_str())
        .expect("caller cwd bound");
    let there = bindings
        .get("there")
        .and_then(|v| v.as_str())
        .expect("callee cwd bound");
    assert_ne!(
        here, there,
        "callee must not inherit the caller workdir: caller {here}, callee {there}"
    );
    assert!(
        !there.ends_with("sub"),
        "callee stays in the snapshot jail, got {there}"
    );
}

/// Module law, function-namespace leg: a module body cannot name
/// the importer's functions at all — resolution is per defining
/// file, so the import fails naming the unknown function.
#[test]
fn file_import_module_body_cannot_call_importer_function() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC SNEAKY(): STRING {
                    RETURN HELPER()
                }
                EXPORT SNEAKY
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        FUNC HELPER(): STRING {
            RETURN "importer-only"
        }
        IMPORT ["lib.oxdock" AS LIB]
        LET $r: STRING = LIB::SNEAKY()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:?}").contains("HELPER"),
        "fails naming the importer-only function: {err:?}"
    );
}

/// Module law, init leg: the module init body runs with the same
/// firewall as its functions — importer bindings are not visible.
#[test]
fn file_import_init_cannot_see_caller_vars() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                LET $x: STRING = $caller_var
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        LET $caller_var: STRING = "importer-secret"
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:?}").contains("undefined variable `$caller_var`"),
        "fails naming the unobservable variable: {err:?}"
    );
}

/// Module law, vars/template leg: bare `{{ key }}` placeholders read
/// through the same store as `$vars`, so the firewall covers them too.
#[test]
fn file_import_function_template_reads_module_store() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                LET $shared: STRING = "module-value"
                FUNC SHOW(): STRING {
                    RETURN "{{ $shared }}"
                }
                EXPORT SHOW
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        LET $shared: STRING = "caller-value"
        LET $r: STRING = LIB::SHOW()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("import runs");
    assert_eq!(
        bindings.get("r").and_then(|v| v.as_str()),
        Some("module-value"),
        "template expansion observes the module store, never the caller"
    );
    assert_eq!(
        bindings.get("shared").and_then(|v| v.as_str()),
        Some("caller-value"),
        "caller binding intact"
    );
}

/// Explicit channels keep working through the firewall: arguments
/// flow in, `RETURN` flows out, and nested imports still resolve —
/// isolation cuts ambient inheritance, never declared inputs.
#[test]
fn file_import_nested_module_call_keeps_working() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "nested.oxdock",
        indoc! {r#"
                LET $tag: STRING = "nested-tag"
                FUNC MARK($x: STRING): STRING {
                    RETURN "{{ $tag }}:{{ $x }}"
                }
                EXPORT MARK
            "#},
    );
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                IMPORT ["nested.oxdock" AS N2]
                FUNC WRAP($x: STRING): STRING {
                    RETURN N2::MARK($x)
                }
                EXPORT WRAP
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        LET $r: STRING = LIB::WRAP("hi")
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("nested import runs");
    assert_eq!(
        bindings.get("r").and_then(|v| v.as_str()),
        Some("nested-tag:hi")
    );
}

#[test]
fn file_import_reverts_workdir() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            MKDIR sub
            WORKDIR sub
        "#},
    );
    let steps = parse_entry("IMPORT [\"lib.oxdock\" AS LIB]\n");
    let mut state = create_exec_state(fs);
    let before = state.cwd.clone();
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("import runs");
    assert_eq!(state.cwd, before);
}

#[test]
fn file_import_cycle_fails() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
            IMPORT ["b.oxdock" AS B]
        "#},
    );
    seed_lib(
        &fs,
        "b.oxdock",
        indoc! {r#"
            IMPORT ["a.oxdock" AS A]
        "#},
    );
    let steps = parse_entry("IMPORT [\"a.oxdock\" AS A]\n");
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(format!("{err:#}").contains("cycle"), "{err:#}");
}

#[test]
fn file_import_missing_file_fails() {
    let fs = MockFs::new();
    let steps = parse_entry("IMPORT [\"nope.oxdock\" AS LIB]\n");
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("must exist when the run starts"),
        "{err:#}"
    );
}

#[test]
fn file_import_escape_stays_contained() {
    // `GuardedPath::join` enforces the base root's containment for every
    // backend; the `..` escape fails at resolution, before any read.
    let fs = MockFs::new();
    let steps = parse_entry("IMPORT [\"../evil.oxdock\" AS E]\n");
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(format!("{err:#}").contains("cannot be resolved"), "{err:#}");
}

#[test]
fn file_import_nested_alias_is_transitive() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "nested.oxdock",
        indoc! {r#"
                FUNC HIDDEN($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT HIDDEN
            "#},
    );
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                IMPORT ["nested.oxdock" AS NEST]
                FUNC SHOWN($x: STRING): STRING {
                 RETURN NEST::HIDDEN($x)
                }
                EXPORT SHOWN
            "#},
    );
    // The entry names what it imports. LIB's bodies resolve NEST (shared
    // alias frame); the entry's own direct NEST import is a load-once
    // no-op returning "" instead of redefining it (diamond-safe).
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        IMPORT ["nested.oxdock" AS NEST]
        LET $s: STRING = LIB::SHOWN("ok")
        LET $n: STRING = NEST::HIDDEN("direct")
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("nested import runs");
    assert_eq!(bindings.get("s").and_then(|v| v.as_str()), Some("ok"));
    assert_eq!(bindings.get("n").and_then(|v| v.as_str()), Some("direct"));
}

#[test]
fn file_import_pipe_names_do_not_cross_talk() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                LET $p: PIPE
                WITH_IO [stdout=$p] ECHO lib
                LET $got: STRING = "done"
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        LET $p: PIPE
        IMPORT ["lib.oxdock" AS LIB]
        WITH_IO [stdout=$p] ECHO entry
    "#});
    let mut state = create_exec_state(fs);
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("same pipe names stay isolated");
}

#[test]
fn file_import_multi_entry_statement_runs_in_order() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC FA($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT FA
            "#},
    );
    seed_lib(
        &fs,
        "b.oxdock",
        indoc! {r#"
                FUNC FB($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT FB
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["a.oxdock" AS A,
                "b.oxdock" AS B]
        LET $a: STRING = A::FA("a")
        LET $b: STRING = B::FB("b")
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("multi import runs");
    assert_eq!(bindings.get("a").and_then(|v| v.as_str()), Some("a"));
    assert_eq!(bindings.get("b").and_then(|v| v.as_str()), Some("b"));
}

#[test]
fn file_import_from_bare_harvest_skips_body() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC FOO($x: STRING): STRING {
                 RETURN $x
                }
                FUNC BAR($x: STRING): STRING {
                 RETURN $x
                }
                WRITE side.txt "effect"
                EXPORT [FOO, BAR]
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [FOO FROM "lib.oxdock"]
        LET $f: STRING = FOO("ok")
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs.clone()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("harvest runs");
    assert_eq!(bindings.get("f").and_then(|v| v.as_str()), Some("ok"));
    // The harvest never executes the file body: no side effects, and the
    // unlisted function stays undefined.
    assert!(!fs.snapshot().keys().any(|k| k.ends_with("side.txt")));
    // The unlisted function stays undefined: statically unknown at parse.
    let err = crate::parse_script("BAR(\"x\")\n").expect_err("unlisted func unknown");
    assert!(format!("{err:#}").contains("unknown function"), "{err:#}");
}

#[test]
fn file_import_from_missing_func_fails() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC FOO($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT FOO
            "#},
    );
    let steps = parse_entry("IMPORT [NOPE FROM \"lib.oxdock\"]\n");
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    // Export gate fires first in every stage (`gate_harvested_name`),
    // so a name that is neither defined nor exported reports the
    // export fault, statically and at runtime alike.
    assert!(
        format!("{err:#}").contains("does not export `NOPE`"),
        "{err:#}"
    );
}

#[test]
fn file_import_from_aliased_harvest() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC FOO($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT FOO
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [FOO FROM "lib.oxdock" AS H]
        LET $h: STRING = H::FOO("hi")
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("aliased harvest runs");
    assert_eq!(bindings.get("h").and_then(|v| v.as_str()), Some("hi"));
}

#[test]
fn file_import_type_whole_file_persists_qualified_for_signatures() {
    // Lib defines TYPE plus a FUNC using it; whole-file import exposes
    // the exported alias only as `LIB::PERSON`: the entry declares
    // `LET $p: LIB::PERSON` and calls `LIB::GREET($p)`. Nothing bare
    // leaks from an aliased import.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            TYPE PERSON = MAP<name: STRING>
            FUNC GREET($p: PERSON): STRING {
                RETURN "hi"
            }
            EXPORT GREET
            EXPORT TYPE PERSON
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        LET $p: LIB::PERSON = {name: "bob"}
        LET $g: STRING = LIB::GREET($p)
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("whole-file TYPE import runs");
    assert_eq!(bindings.get("g").and_then(|v| v.as_str()), Some("hi"));
}

#[test]
fn file_import_type_harvest_registers_bare() {
    // Selective harvest with explicit kind: only the requested type
    // lands bare globally; funcs still gate separately.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            TYPE PERSON = MAP<name: STRING>
            TYPE OTHER = STRING
            FUNC GREET($p: PERSON): STRING {
                RETURN "hi"
            }
            EXPORT GREET
            EXPORT TYPE PERSON
            EXPORT TYPE OTHER
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [TYPE PERSON FROM "lib.oxdock"]
        LET $p: PERSON = {name: "bob"}
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("TYPE harvest runs");
    assert!(bindings.contains_key("p"));
    // OTHER was exported but not harvested: with permissive global
    // validation it still resolves statically in v1 (tightening to
    // strict per-site is future work), but documents the selective
    // intent. Harvesting it explicitly works the same way.
    let fs2 = MockFs::new();
    seed_lib(
        &fs2,
        "lib.oxdock",
        indoc! {r#"
            TYPE PERSON = MAP<name: STRING>
            TYPE OTHER = STRING
            FUNC GREET($p: PERSON): STRING {
                RETURN "hi"
            }
            EXPORT GREET
            EXPORT TYPE PERSON
            EXPORT TYPE OTHER
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [TYPE PERSON, TYPE OTHER FROM "lib.oxdock"]
        LET $o: OTHER = "x"
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs2),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("multi-TYPE harvest runs");
    assert!(bindings.contains_key("o"));
}

#[test]
fn file_import_type_harvest_unexported_fails() {
    // Harvesting a defined-but-unexported TYPE fails upfront, same as
    // funcs: unexported means private.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            TYPE SECRET = STRING
        "#},
    );
    let steps = parse_entry("IMPORT [TYPE SECRET FROM \"lib.oxdock\"]\n");
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("does not export TYPE `SECRET`"),
        "{err:#}"
    );
}

#[test]
fn file_import_same_type_name_coexists_namespaced() {
    // Same TYPE name with different targets across files coexists:
    // full imports persist qualified only, so `A::PERSON` and
    // `B::PERSON` resolve independently and nothing bare collides.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
            TYPE PERSON = MAP<name: STRING>
            EXPORT TYPE PERSON
        "#},
    );
    seed_lib(
        &fs,
        "b.oxfile",
        indoc! {r#"
            TYPE PERSON = STRING
            EXPORT TYPE PERSON
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["a.oxdock" AS A]
        IMPORT ["b.oxfile" AS B]
        LET $a: A::PERSON = {name: "ann"}
        LET $b: B::PERSON = "bob"
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("namespaced same-name types coexist");
    assert!(bindings.contains_key("a"));
    assert!(bindings.contains_key("b"));
}

#[test]
fn scoped_generic_inner_never_shares_across_units() {
    // Regression for cross-unit intern poisoning: `LIST<INNER>` must
    // resolve per defining unit, never through a process-global
    // spelling cache. `a` defines `INNER = STRING`, `b` defines
    // `INNER = INT`; both entry lists bind and `b` rejects strings.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a_inner.oxdock",
        indoc! {r#"
            TYPE INNER = STRING
            FUNC TAKE($x: LIST<INNER>): STRING {
                RETURN "a"
            }
            EXPORT TAKE
            EXPORT TYPE INNER
        "#},
    );
    seed_lib(
        &fs,
        "b_inner.oxdock",
        indoc! {r#"
            TYPE INNER = INT
            FUNC TAKE($x: LIST<INNER>): STRING {
                RETURN "b"
            }
            EXPORT TAKE
            EXPORT TYPE INNER
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["a_inner.oxdock" AS A]
        IMPORT ["b_inner.oxdock" AS B]
        LET $a: STRING = A::TAKE(["ok"])
        LET $b: STRING = B::TAKE([1])
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("per-unit LIST<INNER> coexists");
    assert_eq!(bindings.get("a").and_then(|v| v.as_str()), Some("a"));
    assert_eq!(bindings.get("b").and_then(|v| v.as_str()), Some("b"));
    // Wrong element for `b` fails: `STRING` never coerces into `INT`.
    let fs2 = MockFs::new();
    seed_lib(
        &fs2,
        "a_inner.oxdock",
        indoc! {r#"
            TYPE INNER = STRING
            FUNC TAKE($x: LIST<INNER>): STRING {
                RETURN "a"
            }
            EXPORT TAKE
            EXPORT TYPE INNER
        "#},
    );
    seed_lib(
        &fs2,
        "b_inner.oxdock",
        indoc! {r#"
            TYPE INNER = INT
            FUNC TAKE($x: LIST<INNER>): STRING {
                RETURN "b"
            }
            EXPORT TAKE
            EXPORT TYPE INNER
        "#},
    );
    let bad = parse_entry(indoc! {r#"
        IMPORT ["a_inner.oxdock" AS A]
        IMPORT ["b_inner.oxdock" AS B]
        LET $b: STRING = B::TAKE(["bad"])
    "#});
    let err = run_expect_err(Box::new(fs2), &bad, MockProcessManager::default());
    assert!(format!("{err:#}").contains("INT"), "{err:#}");
}

#[test]
fn file_import_from_runs_nested_imports() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "nested.oxdock",
        indoc! {r#"
                FUNC HIDDEN($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT HIDDEN
            "#},
    );
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                IMPORT ["nested.oxdock" AS NEST]
                FUNC SHOWN($x: STRING): STRING {
                 RETURN NEST::HIDDEN($x)
                }
                EXPORT SHOWN
            "#},
    );
    // The harvest skips the lib body but runs its nested import, so the
    // harvested function keeps its helper.
    let steps = parse_entry(indoc! {r#"
        IMPORT [SHOWN FROM "lib.oxdock"]
        LET $s: STRING = SHOWN("ok")
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("harvest with nested import runs");
    assert_eq!(bindings.get("s").and_then(|v| v.as_str()), Some("ok"));
}

#[test]
fn expansion_full_walks_conditional_bodies_harvest_stays_top_level() {
    // One expansion walker serves both modes: the entry (`Full`)
    // collects conditional-body file imports (validation is
    // conservative), while a harvested file (`TopOnly`) contributes
    // top-level nested imports only, mirroring `import_funcs`.
    // Bare markers record no file on either path.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "top.oxdock",
        indoc! {r#"
                FUNC T(): STRING {
                 RETURN "t"
                }
                EXPORT T
            "#},
    );
    seed_lib(
        &fs,
        "entrycond.oxdock",
        indoc! {r#"
                FUNC E(): STRING {
                 RETURN "e"
                }
                EXPORT E
            "#},
    );
    seed_lib(
        &fs,
        "midcond.oxdock",
        indoc! {r#"
                FUNC MC(): STRING {
                 RETURN "mc"
                }
                EXPORT MC
            "#},
    );
    seed_lib(
        &fs,
        "mid.oxdock",
        indoc! {r#"
                IMPORT ["top.oxdock" AS T]
                LET $flag: BOOL = true
                IF $flag {
                    IMPORT ["midcond.oxdock" AS MC]
                }
                FUNC M(): STRING {
                 RETURN "m"
                }
                EXPORT M
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        IMPORT [M FROM "mid.oxdock"]
        LET $flag: BOOL = true
        IF $flag {
            IMPORT ["entrycond.oxdock" AS E]
        }
    "#});
    let mut state = create_exec_state(fs);
    let files = super::import::expand_import_closure(&mut state, &steps).expect("expansion walks");
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert!(
        paths.contains(&"top.oxdock"),
        "harvest contributes top-level nested imports, got: {paths:?}"
    );
    assert!(
        paths.contains(&"entrycond.oxdock"),
        "full mode walks conditional bodies, got: {paths:?}"
    );
    assert!(
        !paths.contains(&"midcond.oxdock"),
        "harvest skips conditional bodies, got: {paths:?}"
    );
    assert!(
        !paths.contains(&"STD"),
        "bare markers record no file, got: {paths:?}"
    );
}

#[test]
fn builder_host_harvest_check_precedes_missing_file() {
    // Fail-fast order: the inline `HostTypes` check fires at the
    // earlier step, before the later missing-file load fails.
    // Production path via `ClosureBuilder::build`; without the
    // inline arm the build reports the file key instead.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [TYPE MISSING FROM STD]
        IMPORT ["missing.oxdock" AS M]
    "#});
    let mut state = create_exec_state(fs);
    let err = match super::closure::ClosureBuilder::build(&mut state, &steps) {
        Err(err) => err,
        Ok(_) => panic!("broken host harvest before missing file fails"),
    };
    assert_eq!(err.key(), diagnostics::KEY_DSL_IMPORT_UNKNOWN_TYPE);
}

#[test]
fn harvest_through_nested_harvest_resolves_dependency() {
    // The harvested file's own top-level harvest runs in the
    // `import_funcs` pre-pass through `dispatch_import`: `M`
    // resolves only when the nested `T` harvest executes first.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "top.oxdock",
        indoc! {r#"
                FUNC T(): STRING {
                 RETURN "t"
                }
                EXPORT T
            "#},
    );
    seed_lib(
        &fs,
        "mid.oxdock",
        indoc! {r#"
                IMPORT [T FROM "top.oxdock"]
                FUNC M(): STRING {
                 RETURN T()
                }
                EXPORT M
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [M FROM "mid.oxdock"]
        LET $m: STRING = M()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("nested harvest resolves the dependency");
    assert_eq!(bindings.get("m").and_then(|v| v.as_str()), Some("t"));
}

#[test]
fn walk_live_top_level_skips_nested_and_dead_steps() {
    // Direct pin on the extracted pre-pass walker: guard-block
    // bodies (`depth > 0`) and statically dead guards never reach
    // `visit`; live top-level steps do, in order. The e2e suites
    // cannot isolate these gates (static validation shadows them),
    // so production-parser steps through the owner cover it.
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut proc = MockProcessManager::default();
    let mut cx = StepCtx {
        state: &mut state,
        process: &mut proc,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        tty: None,
        site: super::type_binder::DefSite::unknown(),
    };
    let steps = parse_entry(indoc! {r#"
        RUN a
        [bool:true] {
            RUN nested
        }
        RUN b
        [bool:false] RUN skipped
        RUN c
    "#});
    let mut seen: Vec<String> = Vec::new();
    super::import::walk_live_top_level(&steps, &mut cx, |_, step| {
        if let StepKind::Run(oxdock_parser::Arg::String(text, _)) = &step.kind {
            seen.push(text.clone());
        }
        Ok(())
    })
    .expect("live top-level walk runs");
    assert_eq!(
        seen,
        vec!["a".to_string(), "b".to_string(), "c".to_string()]
    );
}

#[test]
fn file_import_from_cycle_fails_instead_of_recursing() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC FA($x: STRING): STRING {
                 RETURN $x
                }
                IMPORT [GB FROM "b.oxdock"]
                EXPORT FA
            "#},
    );
    seed_lib(
        &fs,
        "b.oxdock",
        indoc! {r#"
                FUNC GB($x: STRING): STRING {
                 RETURN $x
                }
                IMPORT [FA FROM "a.oxdock"]
                EXPORT GB
            "#},
    );
    let steps = parse_entry("IMPORT [FA FROM \"a.oxdock\"]\n");
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(format!("{err:#}").contains("cycle"), "{err:#}");
}

#[test]
fn file_import_from_nested_import_resolves_against_harvested_dir() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "sub/lib.oxdock",
        indoc! {r#"
                IMPORT ["sibling.oxdock" AS SIB]
                FUNC F($x: STRING): STRING {
                 RETURN SIB::G($x)
                }
                EXPORT F
            "#},
    );
    seed_lib(
        &fs,
        "sub/sibling.oxdock",
        indoc! {r#"
                FUNC G($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT G
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [F FROM "sub/lib.oxdock"]
        LET $v: STRING = F("deep")
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("nested import resolves against harvested dir");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("deep"));
}

#[test]
fn sited_harvest_taken_branch_resolves_executed_file() {
    // A bare harvest inside the taken `IF` branch resolves through
    // its sited edge filtered by executed sites. Same-name harvests
    // from different files collide statically even across sibling
    // scopes, so the retained edges here carry one defining file;
    // site identity still matters for execution gating.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "b.oxfile",
        indoc! {r#"
                FUNC F(): STRING {
                 RETURN "from-b"
                }
                EXPORT F
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        LET $cond: BOOL = true
        LET $v: STRING = "unset"
        IF $cond {
            IMPORT [F FROM "b.oxfile"]
            $v = F()
        } ELSE {
            LET $w: STRING = "else"
        }
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("executed branch harvest resolves");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("from-b"));
}

#[test]
fn sited_harvest_skipped_guard_fails_closed() {
    // The only bare harvest is skipped, but the file is loaded under
    // an alias: a flat retained edge would resolve the unimported
    // bare name to the skipped file. Execution gating must fail
    // closed as unknown.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxfile",
        indoc! {r#"
                FUNC F(): STRING {
                 RETURN "from-a"
                }
                EXPORT F
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        ENV SKIP = ""
        [env:SKIP] IMPORT [F FROM "a.oxfile"]
        IMPORT ["a.oxfile" AS A]
        LET $v: STRING = F()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown function"),
        "skipped harvest must fail closed, got: {err:#}"
    );
}

#[test]
fn sited_harvest_block_shadow_resolves_inner_file() {
    // Unit-top harvest plus a block-local harvest of one name from
    // the same file: the call before the block sees the unit-top
    // edge, the call inside the block sees the shadowing block edge.
    // Both edges carry one defining file (cross-file duplicates
    // collide statically), so this pins multi-edge retention and
    // the block-shadows-unit-top preference.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxfile",
        indoc! {r#"
                FUNC F(): STRING {
                 RETURN "from-a"
                }
                EXPORT F
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [F FROM "a.oxfile"]
        LET $cond: BOOL = true
        LET $before: STRING = F()
        LET $inner: STRING = "unset"
        IF $cond {
            IMPORT [F FROM "a.oxfile"]
            $inner = F()
        }
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("block shadow harvest resolves");
    assert_eq!(
        bindings.get("before").and_then(|v| v.as_str()),
        Some("from-a")
    );
    assert_eq!(
        bindings.get("inner").and_then(|v| v.as_str()),
        Some("from-a")
    );
}

#[test]
fn retained_type_alias_resolves_via_verified_fast_path() {
    // Retained bound `TYPE` aliases serve unit-top reads without
    // re-resolving spellings: the verified fast path hits once the
    // unit-top imports have executed, and builtins short-circuit
    // without touching harvest state.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        TYPE T = MAP<x: STRING>
        LET $v: T = {x: "hi"}
    "#});
    let mut state = create_exec_state(fs);
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let unit = super::import::ENTRY_UNIT;
    assert!(
        state
            .closure
            .type_aliases
            .get(unit)
            .is_some_and(|v| !v.is_empty()),
        "bound TYPE aliases must be retained"
    );
    assert!(
        state.closure.unit_top_alias_tag(unit, "T").is_some(),
        "ungated retained alias must exist straight after compile"
    );
    // Simulate executed unit-top imports: mark every unit-top site
    // executed so the cache gate passes, mirroring post-`IMPORT`
    // runtime state.
    let mut executed = super::closure::ImportSiteSet::new();
    if let Some(directives) = state.closure.directives.get(unit) {
        for sited in directives.iter().filter(|s| s.is_unit_top) {
            executed.insert(sited.site);
        }
    }
    state
        .executed_import_sites
        .insert(unit.to_string(), executed);
    let tag = state
        .closure
        .verified_unit_top_alias_tag(unit, &state.executed_import_sites, "T")
        .expect("verified alias hits once imports execute")
        .clone();
    let expected = state
        .resolve_tag_for_unit(unit, "T")
        .expect("retained alias resolves");
    assert!(
        super::typing::tags_equal(&tag, &expected),
        "retained and snapshot reads must agree"
    );
    assert!(
        state.resolve_tag_for_unit(unit, "STRING").is_ok(),
        "builtin fast path must resolve without harvest state"
    );
    assert!(
        state.resolve_tag_for_unit(unit, "NOPE").is_err(),
        "unknown bare names still fail closed"
    );
}

#[test]
fn unit_top_alias_tag_skips_non_unit_top_rows() {
    // Single-owner pin: `unit_top_alias_tag` projects through
    // `unit_top_alias_entry` (name plus `is_unit_top`), so a
    // block-nested same-name row never shadows the unit-top
    // declaration and dead rows miss exactly like the
    // defining-namespace reader. A restated name-only `find`
    // would serve the nested row's tag here.
    use super::type_binder::{BoundTypeAlias, ScopeId};
    let mut state = create_exec_state(MockFs::new());
    let unit = super::import::ENTRY_UNIT;
    let mut retained = (*state.closure).clone();
    retained.type_aliases.insert(
        unit.to_string(),
        vec![
            BoundTypeAlias {
                name: "T".to_string(),
                tag: TypeTag::Int,
                target: "INT".to_string(),
                site: super::type_binder::DefSite::new(2, 1),
                scope: Some(ScopeId(1)),
                is_unit_top: false,
            },
            BoundTypeAlias {
                name: "T".to_string(),
                tag: TypeTag::String,
                target: "STRING".to_string(),
                site: super::type_binder::DefSite::new(1, 1),
                scope: Some(ScopeId(0)),
                is_unit_top: true,
            },
        ],
    );
    state.closure = std::sync::Arc::new(retained);
    assert!(
        state
            .closure
            .unit_top_alias_tag(unit, "T")
            .is_some_and(|tag| matches!(tag, TypeTag::String)),
        "nested same-name row must not shadow the unit-top tag"
    );
    // Dead-only vector: no live unit-top row, so the tag misses
    // (a name-only find would hit the dead row).
    let mut retained = (*state.closure).clone();
    retained.type_aliases.insert(
        unit.to_string(),
        vec![BoundTypeAlias {
            name: "T".to_string(),
            tag: TypeTag::Int,
            target: "INT".to_string(),
            site: super::type_binder::DefSite::new(2, 1),
            scope: None,
            is_unit_top: false,
        }],
    );
    state.closure = std::sync::Arc::new(retained);
    assert!(
        state.closure.unit_top_alias_tag(unit, "T").is_none(),
        "dead rows must miss the unit-top tag"
    );
}

#[test]
fn sited_type_harvest_skipped_guard_fails_closed() {
    // Skipped `[env:SKIP]` bare type harvest with the file loaded
    // under an alias: execution fails closed as unknown type, while
    // the retained sited edge exists but resolves through no
    // executed site.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxfile",
        indoc! {r#"
                TYPE T = STRING
                EXPORT TYPE T
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        ENV SKIP = ""
        [env:SKIP] IMPORT [TYPE T FROM "a.oxfile"]
        IMPORT ["a.oxfile" AS A]
        LET $v: T = "x"
    "#});
    let err = run_expect_err(Box::new(fs.clone()), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown type"),
        "skipped type harvest must fail closed, got: {err:#}"
    );
    let mut state = create_exec_state(fs);
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let unit = super::import::ENTRY_UNIT;
    let edges = state
        .closure
        .type_harvests
        .get(unit)
        .expect("skipped harvest still retains its sited edge");
    let edge = edges
        .iter()
        .find(|e| e.name == "T")
        .expect("retained edges must name the skipped harvest");
    let empty = super::closure::ImportSiteSet::new();
    assert!(
        state
            .closure
            .find_executed_type_harvest(unit, &empty, "T")
            .is_none(),
        "no executed site must resolve"
    );
    assert!(
        state
            .closure
            .executed_type_harvest_tag(&state.type_env, unit, &empty, "T")
            .is_none(),
        "unexecuted harvest serves no tag"
    );
    let mut with_site = super::closure::ImportSiteSet::new();
    with_site.insert(edge.site);
    assert!(
        state
            .closure
            .executed_type_harvest_tag(&state.type_env, unit, &with_site, "T")
            .is_some(),
        "the same edge resolves once its site executes"
    );
}

#[test]
fn retained_bare_file_harvest_records_compiled_defining() {
    // Retention consumes the compiled `defining` key instead of
    // re-resolving the path: a bare file harvest retains `File`
    // type edges and func edges keyed by the same defining the
    // compiled site carries, so the retention loop cannot disagree
    // with `compile_closure` on file-vs-host. Production path via
    // `compile_closure` (no hardcoded keys: the edge origin must
    // equal the retained site's own defining).
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxfile",
        indoc! {r#"
                TYPE T = STRING
                FUNC F(): STRING {
                    RETURN "hi"
                }
                EXPORT [TYPE T, FUNC F]
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [FUNC F, TYPE T FROM "a.oxfile"]
    "#});
    let mut state = create_exec_state(fs);
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let unit = super::import::ENTRY_UNIT;
    let type_edge = state
        .closure
        .type_harvests
        .get(unit)
        .expect("type edges retained")
        .iter()
        .find(|e| e.name == "T")
        .expect("T edge retained");
    let func_edge = state
        .closure
        .func_harvests
        .get(unit)
        .expect("func edges retained")
        .iter()
        .find(|e| e.name == "F")
        .expect("F edge retained");
    let sited = state
        .closure
        .directives
        .get(unit)
        .expect("entry directives retained")
        .iter()
        .find(|s| s.site == type_edge.site)
        .expect("type edge site retained");
    assert_eq!(
        sited.site, func_edge.site,
        "one bare harvest retains one shared site"
    );
    let defining = sited.defining.clone().expect("file harvest defines");
    assert_eq!(
        type_edge.origin,
        super::state::TypeHarvestOrigin::File {
            file: defining.clone()
        },
        "type edge rides the compiled defining"
    );
    assert_eq!(
        func_edge.defining, defining,
        "func edge rides the compiled defining"
    );
}

#[test]
fn sited_type_harvest_block_local_resolves_inside_and_fails_after() {
    // Block-local `IMPORT [TYPE T ...]` resolves inside its block
    // through the executed sited edge and fails closed after scope
    // exit, when the scope site frame is reaped.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "b.oxfile",
        indoc! {r#"
                TYPE T = STRING
                EXPORT TYPE T
            "#},
    );
    let inside = parse_entry(indoc! {r#"
        LET $cond: BOOL = true
        LET $v: STRING = "unset"
        IF $cond {
            IMPORT [TYPE T FROM "b.oxfile"]
            LET $w: T = "hi"
            $v = $w
        }
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs.clone()),
        &inside,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("block-local type harvest resolves inside");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("hi"));
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &inside).expect("closure compiles");
    let unit = super::import::ENTRY_UNIT;
    assert!(
        state
            .closure
            .type_harvests
            .get(unit)
            .is_some_and(|edges| edges.iter().any(|e| e.name == "T" && !e.is_unit_top)),
        "block harvest must retain a non-unit-top edge"
    );
    let after = parse_entry(indoc! {r#"
        LET $cond: BOOL = true
        IF $cond {
            IMPORT [TYPE T FROM "b.oxfile"]
            LET $w: T = "hi"
        }
        LET $v: T = "late"
    "#});
    let err = run_expect_err(Box::new(fs), &after, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown type"),
        "use after block exit must fail closed, got: {err:#}"
    );
}

#[test]
fn func_body_block_local_bare_harvest_stays_invisible() {
    // Block-local bare `TYPE` harvests never seed the harvest order:
    // `unit_ordered_harvests` enumerates only unit-top sites via
    // `lower_blocks` + `lower_imports`, so an early block-local
    // harvest of `T` cannot stand in for the later top-level harvest
    // when an expression call lands between them: the `FUNC` body
    // observes only pre-call top-level harvests and fails closed.
    // Direct `validate_script_closure` path (the legacy harvest-scope
    // gate in isolation: the bound binder would fail this script too,
    // on its own dominance gate, so only the direct path
    // discriminates the order); dropping the unit-top filter lets
    // validation pass.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "b.oxfile",
        indoc! {r#"
                TYPE T = STRING
                EXPORT TYPE T
            "#},
    );
    // Flat indices: IF=0, dead LETs=1..2, FUNCDEF=3, call=4,
    // trailing harvest=5. The dead block never executes, but its
    // leaves still occupy positions: without the alignment the
    // trailing harvest would stamp `step_idx = 3`, compare before
    // the call at 4, and leak into `F`'s scope (fail open).
    let steps = parse_entry(indoc! {r#"
        IF true {
            IMPORT [TYPE T FROM "b.oxfile"]
        }
        [os:macos, os:windows] {
            LET $a: INT = 1
            LET $b: INT = 2
        }
        FUNC F(): STRING {
            LET $x: T = "hi"
            RETURN $x
        }
        LET $got: STRING = F()
        IMPORT [TYPE T FROM "b.oxfile"]
    "#});
    let mut state = create_exec_state(fs);
    let built = super::closure::ClosureBuilder::build(&mut state, &steps).expect("closure builds");
    let err = super::static_check::validate_script_closure(
        &built.files,
        &built.blocks,
        &built.directives,
        &built.conservative,
        &mut state,
    )
    .err()
    .expect("block-local harvest must not satisfy pre-call order");
    assert!(
        format!("{err:#}").contains("unknown type `T`"),
        "pre-call order must hide the later harvest, got: {err:#}"
    );
}

#[test]
fn directives_step_idx_skips_dead_block_leaves() {
    // Dead leaves still advance `step_idx`: the harvest keeps
    // its flat index (2) via `compile_closure`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "b.oxfile",
        indoc! {r#"
                TYPE T = STRING
                EXPORT TYPE T
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        [os:macos, os:windows] {
            LET $a: INT = 1
            LET $b: INT = 2
        }
        IMPORT [TYPE T FROM "b.oxfile"]
        FUNC F(): STRING {
            LET $x: T = "hi"
            RETURN $x
        }
        LET $got: STRING = F()
    "#});
    let mut state = create_exec_state(fs);
    let graph = super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let entry_dirs = graph
        .directives
        .get(&super::closure::UnitId::ENTRY)
        .expect("entry directives");
    let harvest = entry_dirs
        .iter()
        .find(
            |sited| matches!(&sited.directive, super::closure::ImportDirective::FileHarvest { types, .. } if types.iter().any(|t| t == "T")),
        )
        .expect("top-level harvest directive");
    assert!(harvest.is_unit_top, "trailing harvest is unit-top");
    assert_eq!(
        harvest.step_idx, 2,
        "harvest must record its flat steps index, got: {}",
        harvest.step_idx
    );
}

#[test]
fn pre_call_harvest_after_dead_block_stays_visible() {
    // Dead leaves still advance the call index: the pre-call harvest
    // keeps its flat index (2) and the call keeps its own (4), so the
    // harvest compares before the call and stays visible to `F`.
    // Without the advance the call stamps 2, the order hides the only
    // harvest, and validation rejects `T`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "b.oxfile",
        indoc! {r#"
                TYPE T = STRING
                EXPORT TYPE T
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        [os:macos, os:windows] {
            LET $a: INT = 1
            LET $b: INT = 2
        }
        IMPORT [TYPE T FROM "b.oxfile"]
        FUNC F(): STRING {
            LET $x: T = "hi"
            RETURN $x
        }
        LET $got: STRING = F()
    "#});
    let mut state = create_exec_state(fs);
    let built = super::closure::ClosureBuilder::build(&mut state, &steps).expect("closure builds");
    super::static_check::validate_script_closure(
        &built.files,
        &built.blocks,
        &built.directives,
        &built.conservative,
        &mut state,
    )
    .expect("pre-call harvest stays visible past the dead block");
}

#[test]
fn sited_host_type_harvest_resolves_when_executed() {
    // Bare host harvests retain `Host` origin edges
    // and serve defining-namespace tags only through executed sites:
    // present sites resolve, absent sites fail closed.
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let fields: std::sync::Arc<[oxdock_parser::Field]> =
        std::sync::Arc::from([oxdock_parser::Field {
            name: "x".to_string(),
            ty: oxdock_parser::TypeTag::Int,
            docs: "",
            optional: false,
            default: None,
            alias: None,
        }]);
    state
        .type_env
        .insert_host_type("HOST_X", "HTYPE", oxdock_parser::TypeTag::Record(fields));
    state
        .module_table
        .modules
        .insert("HOST_X".to_string(), None);
    let steps = parse_entry(indoc! {r#"
        IMPORT [TYPE HTYPE FROM "HOST_X"]
        LET $v: HTYPE = {x: 1}
    "#});
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let unit = super::import::ENTRY_UNIT;
    let edges = state
        .closure
        .type_harvests
        .get(unit)
        .expect("host harvest retains its sited edge");
    let edge = edges
        .iter()
        .find(|e| e.name == "HTYPE")
        .expect("HTYPE edge retained");
    assert_eq!(
        edge.origin,
        super::state::TypeHarvestOrigin::Host {
            host: "HOST_X".to_string()
        }
    );
    let mut executed = super::closure::ImportSiteSet::new();
    executed.insert(edge.site);
    let tag = state
        .closure
        .executed_type_harvest_tag(&state.type_env, unit, &executed, "HTYPE")
        .expect("executed host harvest serves its tag");
    let expected = state
        .type_env
        .host_owned_tag_free("HOST_X", "HTYPE")
        .expect("host owns HTYPE");
    assert!(super::typing::tags_equal(&tag, &expected));
    assert!(
        state
            .closure
            .executed_type_harvest_tag(
                &state.type_env,
                unit,
                &super::closure::ImportSiteSet::new(),
                "HTYPE"
            )
            .is_none(),
        "guarded-out host harvest must miss"
    );
    state
        .executed_import_sites
        .insert(unit.to_string(), executed);
    assert!(
        state.resolve_tag_for_unit(unit, "HTYPE").is_ok(),
        "executed host harvest resolves via the retained fast path"
    );
    let mut cold = create_exec_state(MockFs::new());
    cold.type_env.insert_host_type(
        "HOST_X",
        "HTYPE",
        oxdock_parser::TypeTag::Record(std::sync::Arc::from([oxdock_parser::Field {
            name: "x".to_string(),
            ty: oxdock_parser::TypeTag::Int,
            docs: "",
            optional: false,
            default: None,
            alias: None,
        }])),
    );
    cold.module_table.modules.insert("HOST_X".to_string(), None);
    let guarded = parse_entry(indoc! {r#"
        ENV SKIP = ""
        [env:SKIP] IMPORT [TYPE HTYPE FROM "HOST_X"]
        LET $v: HTYPE = {x: 1}
    "#});
    super::closure::compile_closure(&mut cold, &guarded).expect("guarded compiles");
    assert!(
        cold.closure
            .type_harvests
            .get(unit)
            .is_some_and(|edges| edges.iter().any(|e| e.name == "HTYPE")),
        "guarded host harvest still retains its edge"
    );
    assert!(
        cold.closure
            .executed_type_harvest_tag(
                &cold.type_env,
                unit,
                &super::closure::ImportSiteSet::new(),
                "HTYPE"
            )
            .is_none(),
        "guarded-out host harvest must fail closed"
    );
}

#[test]
fn closure_binds_unit_top_lets_consts_and_readline() {
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        CONST $C: STRING = "k"
        LET $n: INT = 1
        READ_LINE $line
    "#});
    let mut state = create_exec_state(fs);
    let graph = super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let entry = super::closure::UnitId::ENTRY;
    let binds = &graph.binds[&entry];
    assert_eq!(binds.len(), 3);
    assert_eq!(binds[0].name, "C");
    assert!(binds[0].is_const);
    assert!(super::typing::tags_equal(
        &binds[0].tag,
        &oxdock_parser::TypeTag::String
    ));
    assert_eq!(binds[1].name, "n");
    assert!(!binds[1].is_const);
    assert!(super::typing::tags_equal(
        &binds[1].tag,
        &oxdock_parser::TypeTag::Int
    ));
    assert_eq!(binds[2].name, "line");
    assert!(!binds[2].is_const);
    assert!(super::typing::tags_equal(
        &binds[2].tag,
        &oxdock_parser::TypeTag::String
    ));
    let scopes = &graph.scopes[&entry];
    let root_slots = &scopes.scopes[scopes.root.0 as usize].slots;
    assert_eq!(binds.len(), root_slots.len());
    for (bind, slot) in binds.iter().zip(root_slots.iter()) {
        assert_eq!(bind.scope, scopes.root);
        assert_eq!(bind.slot, *slot);
    }
}

#[test]
fn retained_closure_populates_and_fork_shares() {
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        TYPE T = MAP<x: STRING>
        FUNC F($x: STRING): STRING {
            RETURN $x
        }
        LET $v: STRING = "hi"
    "#});
    let mut state = create_exec_state(fs);
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let unit = super::import::ENTRY_UNIT;
    assert!(state.closure.directives.contains_key(unit));
    assert!(state.closure.scopes.contains_key(unit));
    assert!(!state.closure.binds[unit].is_empty());
    assert!(!state.closure.func_sigs[unit].is_empty());
    assert!(!state.closure.return_proofs[unit].is_empty());
    let v_bind = state.closure.binds[unit]
        .iter()
        .find(|b| b.name == "v")
        .expect("v bound");
    let v_site = v_bind.site;
    let tag = state
        .closure
        .unit_top_bind_tag(unit, "v", v_site)
        .expect("bound tag retained");
    assert!(super::typing::tags_equal(
        tag,
        &oxdock_parser::TypeTag::String
    ));
    let f_sig = state.closure.func_sigs[unit]
        .iter()
        .find(|s| s.name == "F")
        .expect("F sig bound");
    let f_site = f_sig.site;
    let (f_sym, f_name) = (f_sig.sym, f_sig.name.clone());
    let sig = state
        .closure
        .func_sig(unit, "F", f_site)
        .expect("func sig retained");
    assert_eq!(sig.name, "F");
    assert_eq!(sig.name, f_name);
    assert!(state.closure.has_return_proof(unit, f_sym));
    assert!(state.closure.has_return_proof(unit, sig.sym));
    // Exact identity: wrong coordinates miss.
    assert!(
        state
            .closure
            .func_sig(unit, "F", super::type_binder::DefSite::unknown())
            .is_none()
    );
    let forked = state.fork();
    assert!(Arc::ptr_eq(&state.closure, &forked.closure));
}

#[test]
fn retained_closure_failed_compile_keeps_prior_arc() {
    let fs = MockFs::new();
    let good = parse_entry("IMPORT [STD]\nLET $v: STRING = \"hi\"\n");
    let mut state = create_exec_state(fs);
    super::closure::compile_closure(&mut state, &good).expect("good compiles");
    let before = Arc::clone(&state.closure);
    let bad = parse_entry("IMPORT [STD]\nLET $a: VOID = \"x\"\n");
    let _ = super::closure::compile_closure(&mut state, &bad).expect_err("bad fails");
    assert!(Arc::ptr_eq(&before, &state.closure));
}

#[test]
fn retained_closure_nested_func_shadow_falls_back() {
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        FUNC OUTER(): STRING {
            FUNC F($x: INT): INT {
                RETURN $x
            }
            LET $r: INT = F(1)
            RETURN "outer"
        }
        FUNC F($x: STRING): STRING {
            RETURN $x
        }
    "#});
    let mut state = create_exec_state(fs);
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let unit = super::import::ENTRY_UNIT;
    // Unit-top sig matches at its own coordinates.
    let top = state.closure.func_sigs[unit]
        .iter()
        .find(|s| s.name == "F")
        .expect("unit-top F sig");
    let top_site = top.site;
    assert!(state.closure.func_sig(unit, "F", top_site).is_some());
    // Zero coordinates never match a parsed definition.
    assert!(
        state
            .closure
            .func_sig(unit, "F", super::type_binder::DefSite::unknown())
            .is_none()
    );
}

#[test]
fn retained_closure_sibling_block_shadowing_needs_scopes() {
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        LET $c: STRING = "1"
        LET $v: STRING = "top"
        IF $c == "1" {
            LET $x: STRING = "a"
        } ELSE {
            LET $x: INT = 1
        }
    "#});
    let mut state = create_exec_state(fs);
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let unit = super::import::ENTRY_UNIT;
    // Exact coordinates select the unit-top tag; wrong coordinates
    // miss. Block-local binds carry `is_unit_top: false`, so even
    // their exact coordinates miss the unit-top gate and fall back
    // to spelling resolve at runtime.
    let v_bind = state.closure.binds[unit]
        .iter()
        .find(|b| b.name == "v")
        .expect("v bound");
    assert!(
        state
            .closure
            .unit_top_bind_tag(unit, "v", v_bind.site)
            .is_some()
    );
    assert!(
        state
            .closure
            .unit_top_bind_tag(unit, "v", super::type_binder::DefSite::unknown())
            .is_none()
    );
    assert!(
        state
            .closure
            .unit_top_bind_tag(unit, "x", super::type_binder::DefSite::unknown())
            .is_none()
    );
    let root = state.closure.scopes[unit].root;
    let xs: Vec<_> = state.closure.binds[unit]
        .iter()
        .filter(|b| b.name == "x")
        .collect();
    assert_eq!(xs.len(), 2);
    assert!(xs.iter().all(|b| b.scope != root));
    for x in &xs {
        assert!(!x.is_unit_top, "block bind leaves the gate");
        assert!(
            state.closure.unit_top_bind_tag(unit, "x", x.site).is_none(),
            "block bind misses at exact coordinates"
        );
    }
}

#[test]
fn retained_closure_skipped_import_let_fails_closed() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            TYPE PUBLIC_T = MAP<y: STRING>
            EXPORT [TYPE PUBLIC_T]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        ENV SKIP = ""
        ENV RUN = "1"
        [env:SKIP] IMPORT ["lib.oxfile" AS L]
        [env:RUN] LET $v: L::PUBLIC_T = {y: "a"}
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown type"),
        "skipped import must fail closed: {rendered}"
    );
}

#[test]
fn retained_closure_narrowed_union_set_fails_closed() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxfile",
        indoc! {r#"
            TYPE T = STRING
            EXPORT [TYPE T]
        "#},
    );
    seed_lib(
        &fs,
        "b.oxfile",
        indoc! {r#"
            TYPE T = INT
            EXPORT [TYPE T]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        ENV USE_A = "1"
        ENV USE_B = ""
        [env:USE_A] IMPORT ["a.oxfile" AS L]
        [env:USE_B] IMPORT ["b.oxfile" AS L]
        [env:USE_A] LET $x: L::T = "hi"
        [env:USE_A] $x = 42
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("ambiguous") || rendered.contains("unknown type"),
        "narrowed guard must fail closed, never admit the union shape: {rendered}"
    );
}

#[test]
fn retained_closure_guarded_same_name_lets_bind_in_order() {
    // Same-name `LET`s with disjoint types execute in sibling scopes
    // without colliding: each binds its own shape, and the outer
    // observers see their own branch's value.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        LET $go: BOOL = true
        LET $out: STRING = "init"
        LET $n: INT = 0
        IF $go {
            LET $x: STRING = "ok"
            $out = $x
        }
        IF $go {
            LET $x: INT = 7
            $n = $x
        }
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("sibling same-name LETs bind");
    assert_eq!(bindings.get("out").and_then(|v| v.as_str()), Some("ok"));
    assert_eq!(bindings.get("n").and_then(|v| v.as_i64()), Some(7));
}

#[test]
fn retained_closure_skipped_import_func_fails_closed() {
    // `define_func` gates on unconditional executed unit-top imports
    // exactly like `assign`: a unit-top `FUNC` referencing a skipped
    // `[env:...]` import fails closed instead of stamping the stale
    // compile-time tag.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            TYPE T = STRING
            EXPORT [TYPE T]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        ENV SKIP = ""
        ENV RUN = "1"
        [env:SKIP] IMPORT ["lib.oxfile" AS L]
        [env:RUN] FUNC F($x: L::T): L::T {
            RETURN $x
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown type"),
        "skipped import must fail func definition closed: {rendered}"
    );
}

#[test]
fn block_let_skipped_import_fails_closed_after_env_flip() {
    // Non-unit-top declarations never serve the unit-top cache gate:
    // every unit-top import here is unconditional and executed (gate
    // true), the block `IMPORT` is skipped, `ENV` flips the guard, and
    // the block `LET` referencing the never-imported type fails closed
    // at runtime instead of stamping the stale compile-time tag.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            TYPE T = INT
            EXPORT [TYPE T]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        ENV B = ""
        LET $go: BOOL = true
        IF $go {
            [env:B] IMPORT [TYPE T FROM "lib.oxfile"]
            ENV B = "1"
            [env:B] LET $x: T = 42
        }
    "#});
    let err = match run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    ) {
        Ok(_) => panic!("unimported block type must fail"),
        Err(err) => err,
    };
    assert_eq!(err.key(), diagnostics::KEY_DSL_TYPING_UNKNOWN);
}

#[test]
fn block_for_skipped_import_fails_closed_after_env_flip() {
    // Same gate rule for loop headers: a block `FOR` referencing the
    // never-imported type fails closed at runtime.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            TYPE T = INT
            EXPORT [TYPE T]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        ENV B = ""
        LET $go: BOOL = true
        IF $go {
            [env:B] IMPORT [TYPE T FROM "lib.oxfile"]
            ENV B = "1"
            [env:B] FOR $v: T IN [42] {
            }
        }
    "#});
    let err = match run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    ) {
        Ok(_) => panic!("unimported block loop type must fail"),
        Err(err) => err,
    };
    assert_eq!(err.key(), diagnostics::KEY_DSL_TYPING_UNKNOWN);
}

#[test]
fn block_let_disjoint_harvest_flip_fails_closed() {
    // Shadowing harvest across levels with an `ENV` flip between import
    // and use: the unit-top `T = INT` executes unconditionally (gate
    // true), the block `T = STRING` import is skipped, and the block
    // `LET` statically binds the skipped shadow. The block declaration
    // misses the unit-top cache gate, the spelling resolves to `INT`,
    // and the `"hello"` value fails closed instead of binding the
    // skipped harvest's compile-time tag.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "int_lib.oxfile",
        indoc! {r#"
            TYPE T = INT
            EXPORT [TYPE T]
        "#},
    );
    seed_lib(
        &fs,
        "str_lib.oxfile",
        indoc! {r#"
            TYPE T = STRING
            EXPORT [TYPE T]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        IMPORT [TYPE T FROM "int_lib.oxfile"]
        ENV B = ""
        LET $go: BOOL = true
        IF $go {
            [env:B] IMPORT [TYPE T FROM "str_lib.oxfile"]
            ENV B = "1"
            [env:B] LET $x: T = "hello"
        }
    "#});
    let err = match run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    ) {
        Ok(_) => panic!("flipped harvest must fail closed"),
        Err(err) => err,
    };
    assert_eq!(err.key(), diagnostics::KEY_DSL_COERCE_TYPE_MISMATCH);
}

#[test]
fn retained_closure_unconditional_imports_serve_exact_tags() {
    // Positive control: unconditional executed imports keep the
    // retained path exact for both `LET` and `FUNC` site reuse.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            TYPE T = STRING
            EXPORT [TYPE T]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        IMPORT ["lib.oxfile" AS L]
        FUNC F($x: L::T): L::T {
            RETURN $x
        }
        LET $v: L::T = "hi"
        LET $w: STRING = F($v)
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("unconditional imports serve exact tags");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("hi"));
    assert_eq!(bindings.get("w").and_then(|v| v.as_str()), Some("hi"));
}

#[test]
fn closure_bind_void_failure_keeps_single_sigil() {
    let fs = MockFs::new();
    let steps = parse_entry("IMPORT [STD]\nLET $a: VOID = \"x\"\n");
    let mut state = create_exec_state(fs);
    let err =
        super::closure::compile_closure(&mut state, &steps).expect_err("VOID LET must fail closed");
    let msg = format!("{err:#}");
    assert!(!msg.contains("$$"), "single sigil only: {msg}");
}

#[test]
fn closure_bind_tag_gate_names_stripped_var_once() {
    // The bind-layer gate itself, minus validation: the binder strips
    // sigils before resolving, so the production callback receives
    // `"a"` and formats `"binding `$a` declares"` exactly once. A raw
    // `"$a"` here would render `"binding `$$a`"`. Routes through
    // `bind_program` (not a hardcoded gate string) so a double-sigil
    // regression in the binder fails here.
    let fs = MockFs::new();
    let state = create_exec_state(fs.clone());
    let steps = parse_entry("IMPORT [STD]\nLET $a: VOID = 1\n");
    let lowered = super::closure::lower_blocks(&steps);
    let scopes = super::type_binder::build_scope_graph(super::closure::UnitId::ENTRY, &lowered);
    let targets = super::native::AliasTargets::new();
    let all_targets: HashMap<String, super::native::AliasTargets> = HashMap::new();
    let type_exports: HashMap<String, Vec<String>> = HashMap::new();
    let ctx = super::type_binder::BindImportCtx {
        unit_key: super::import::ENTRY_UNIT,
        unit_targets: &targets,
        all_targets: &all_targets,
        type_exports: &type_exports,
        snapshot: &state.type_env,
    };
    let entries = HarvestBindings::new();
    let err = super::type_binder::bind_program(super::type_binder::BindProgramInput {
        lowered: &lowered,
        scopes: &scopes,
        calls: &super::type_binder::CallGraph::default(),
        directives: &[],
        ctx: &ctx,
        unit_top_entries: &entries,
        top_steps: &[],
    })
    .expect_err("VOID must fail the declaration gate");
    let msg = format!("{err:#}");
    assert!(msg.contains("$a"), "names the binding: {msg}");
    assert!(!msg.contains("$$"), "single sigil only: {msg}");
}

#[test]
fn closure_proves_func_returns_and_reuses_validated_targets() {
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        FUNC GREET($who: STRING): STRING {
            RETURN $who
        }
        FUNC NO_RET(): STRING {
            LET $x: STRING = "dropped"
        }
    "#});
    let mut state = create_exec_state(fs);
    let err =
        super::closure::compile_closure(&mut state, &steps).expect_err("missing return fails");
    let msg = format!("{err:#}");
    assert!(msg.contains("NO_RET"), "names the falling function: {msg}");

    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        FUNC GREET($who: STRING): STRING {
            RETURN $who
        }
    "#});
    let mut state = create_exec_state(fs);
    let graph = super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let entry = super::closure::UnitId::ENTRY;
    let proofs = &graph.return_proofs[&entry];
    assert_eq!(proofs.len(), 1);
    assert!(proofs[0].has_return);
    assert!(!proofs[0].falls_through);
    assert_eq!(proofs[0].sym, graph.func_sigs[&entry][0].sym);
}

#[test]
fn closure_binds_disjoint_sibling_harvests_per_scope() {
    // Disjoint sibling blocks harvesting the same bare name with
    // distinct shapes: each arm's `BoundBind` carries its own
    // defining file's shape (unit-wide first-wins would stamp the
    // wrong tag on the second arm; a merged alias map would fail
    // the qualified arm as ambiguous).
    for aliased in [false, true] {
        let fs = MockFs::new();
        seed_lib(
            &fs,
            "a.oxfile",
            indoc! {r#"
                TYPE T = STRING
                EXPORT [TYPE T]
            "#},
        );
        seed_lib(
            &fs,
            "b.oxfile",
            indoc! {r#"
                TYPE T = INT
                EXPORT [TYPE T]
            "#},
        );
        let (import_a, import_b, use_a, use_b) = if !aliased {
            (
                "IMPORT [TYPE T FROM \"a.oxfile\"]".to_string(),
                "IMPORT [TYPE T FROM \"b.oxfile\"]".to_string(),
                "LET $x: T = \"s\"".to_string(),
                "LET $y: T = 1".to_string(),
            )
        } else {
            (
                "IMPORT [\"a.oxfile\" AS L]".to_string(),
                "IMPORT [\"b.oxfile\" AS L]".to_string(),
                "LET $x: L::T = \"s\"".to_string(),
                "LET $y: L::T = 1".to_string(),
            )
        };
        let steps = parse_entry(&format!(
            "IMPORT [STD]\nLET $flag: BOOL = true\nIF $flag {{\n    {import_a}\n    {use_a}\n}} ELSE {{\n    {import_b}\n    {use_b}\n}}\n"
        ));
        let mut state = create_exec_state(fs);
        let graph =
            super::closure::compile_closure(&mut state, &steps).expect("sibling scopes bind");
        let entry = super::closure::UnitId::ENTRY;
        let binds = &graph.binds[&entry];
        let tag_of = |name: &str| {
            binds
                .iter()
                .find(|b| b.name == name)
                .unwrap_or_else(|| panic!("bind {name} present"))
                .tag
                .clone()
        };
        assert!(
            super::typing::tags_equal(&tag_of("x"), &TypeTag::String),
            "then-arm harvest resolves in a.oxfile (aliased: {aliased})"
        );
        assert!(
            super::typing::tags_equal(&tag_of("y"), &TypeTag::Int),
            "else-arm harvest resolves in b.oxfile (aliased: {aliased})"
        );
    }
}

#[test]
fn closure_binds_type_aliases_matching_built_tables() {
    // Bound `TYPE` aliases cover the built unit tables exactly:
    // local aliases project with coordinates and tags, harvested
    // names stay out (they live in the harvested map, not the unit
    // table). Fails closed on any collector/table divergence.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            TYPE T = STRING
            EXPORT [TYPE T]
        "#},
    );
    let steps = parse_entry("TYPE A = INT\nIMPORT [TYPE T FROM \"lib.oxfile\"]\nLET $x: A = 1\n");
    let mut state = create_exec_state(fs);
    let graph = super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let entry = super::closure::UnitId::ENTRY;
    let aliases = &graph.type_aliases[&entry];
    assert_eq!(aliases.len(), 1);
    assert_eq!(aliases[0].name, "A");
    assert!(super::typing::tags_equal(&aliases[0].tag, &TypeTag::Int));
    assert_eq!(
        (aliases[0].site.line, aliases[0].site.col),
        (steps[0].line, steps[0].col)
    );
    let table = state
        .type_env
        .type_registry
        .units
        .get("entry")
        .expect("entry table");
    assert_eq!(table.len(), aliases.len());
    assert!(
        table
            .get("A")
            .is_some_and(|tag| super::typing::tags_equal(tag, &aliases[0].tag))
    );
}

#[test]
fn closure_init_called_func_cannot_see_post_call_imports() {
    // Call-site dominance end to end: `F` runs before the late
    // import, so its body cannot see the late alias or bare harvest.
    // Here the failure surfaces in the static walk (checking the
    // early call's return type re-checks the body before the late
    // import is recorded). The companion unit test in `type_binder`
    // pins the binder layer directly, where the dominance-filtered
    // seed is the gate for bodies checked after their imports.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "late.oxfile",
        indoc! {r#"
                TYPE T = STRING
                EXPORT [TYPE T]
            "#},
    );
    // Positive control: calling after the import binds fine.
    let steps = parse_entry(
        "IMPORT [STD]\nIMPORT [\"late.oxfile\" AS L]\nFUNC F(): STRING {\n    LET $x: L::T = \"s\"\n    RETURN $x\n}\nLET $r: STRING = F()\n",
    );
    let mut state = create_exec_state(fs.clone());
    if let Err(err) = super::closure::compile_closure(&mut state, &steps) {
        panic!("positive control must bind, got: {err:#}");
    }
    for (import_line, body_decl) in [
        ("IMPORT [\"late.oxfile\" AS L]", "LET $x: L::T = \"s\""),
        ("IMPORT [TYPE T FROM \"late.oxfile\"]", "LET $x: T = \"s\""),
    ] {
        let steps = parse_entry(&format!(
            "IMPORT [STD]\nLET $r: STRING = F()\n{import_line}\nFUNC F(): STRING {{\n    {body_decl}\n    RETURN $x\n}}\n"
        ));
        let mut state = create_exec_state(fs.clone());
        let err = super::closure::compile_closure(&mut state, &steps)
            .expect_err("post-call import must stay invisible in init-called body");
        let msg = format!("{err:#}");
        assert!(msg.contains('T'), "names the late type, got: {msg}");
    }
}

#[test]
fn file_import_from_leaves_no_stack_or_frame_behind() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [F FROM "lib.oxdock"]
        IMPORT ["lib.oxdock" AS LIB]
        LET $v: STRING = LIB::F("ok")
    "#});
    let mut state = create_exec_state(fs);
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("harvest then full import runs");
    assert!(state.import_stack.is_empty());
    assert_eq!(
        state
            .var_scopes
            .first()
            .and_then(|s| s.get("v"))
            .and_then(|(_, v)| v.as_str()),
        Some("ok")
    );
}

#[test]
fn file_import_cross_file_arity_fails_before_any_step() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                WRITE marker.txt side-effect
                FUNC F($a: STRING, $b: STRING): STRING {
                 RETURN $a
                }
                EXPORT F
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        WRITE entry-marker.txt hi
        IMPORT ["lib.oxdock" AS LIB]
        LET $r: STRING = LIB::F("only-one")
    "#});
    let err = run_expect_err(Box::new(fs.clone()), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("expects 2 argument(s), got 1"),
        "{err:#}"
    );
    // Neither the entry's first step nor the imported body ran: the
    // closure validated before the first step executed.
    assert!(
        !fs.snapshot()
            .keys()
            .any(|k| k.ends_with("entry-marker.txt"))
    );
    assert!(!fs.snapshot().keys().any(|k| k.ends_with("marker.txt")));
}

#[test]
fn file_import_nested_static_error_fails_before_any_step() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "nested.oxdock",
        indoc! {r#"
                FUNC H($x: STRING): STRING {
                 RETURN $x
                }
                LET $v: STRING = $undefined_var
                EXPORT H
            "#},
    );
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                IMPORT ["nested.oxdock" AS NEST]
                FUNC L($x: STRING): STRING {
                 RETURN NEST::H($x)
                }
                EXPORT L
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        WRITE entry-marker.txt hi
        IMPORT ["lib.oxdock" AS LIB]
        LET $v: STRING = LIB::L("x")
    "#});
    let err = run_expect_err(Box::new(fs.clone()), &steps, MockProcessManager::default());
    assert!(format!("{err:#}").contains("undefined variable"), "{err:#}");
    assert!(
        !fs.snapshot()
            .keys()
            .any(|k| k.ends_with("entry-marker.txt"))
    );
}

#[test]
fn file_import_same_file_sibling_sites_share_no_stack() {
    // Same file imported twice under different aliases in one statement:
    // with balanced push/pop the sibling is a diamond, not a cycle.
    // A leaked expansion stack would false-positive `cycle detected` here.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        LET $before: STRING = "intact"
        IMPORT ["a.oxdock" AS A, "a.oxdock" AS B]
        LET $a: STRING = A::F("a")
        LET $b: STRING = B::F("b")
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("sibling imports of one file validate");
    assert_eq!(bindings.get("a").and_then(|v| v.as_str()), Some("a"));
    assert_eq!(bindings.get("b").and_then(|v| v.as_str()), Some("b"));
    // The cached second import pushes nothing and pops nothing: a
    // caller binding from before both imports survives them intact.
    assert_eq!(
        bindings.get("before").and_then(|v| v.as_str()),
        Some("intact")
    );
}

#[test]
fn file_import_harvest_and_full_of_same_file_share_no_stack() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [[F FROM "a.oxdock"], "a.oxdock" AS A]
        LET $f: STRING = F("x")
        LET $a: STRING = A::F("y")
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("harvest plus full import of one file validates");
    assert_eq!(bindings.get("f").and_then(|v| v.as_str()), Some("x"));
    assert_eq!(bindings.get("a").and_then(|v| v.as_str()), Some("y"));
}

#[test]
fn file_import_entry_file_parent_resolves() {
    // Top-level relative imports resolve against the entry file's
    // parent, not the workspace root: the same name in both places
    // must load the entry-dir copy.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN "root"
                }
                EXPORT F
            "#},
    );
    seed_lib(
        &fs,
        "ci/lib.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN "entry-dir"
                }
                EXPORT F
            "#},
    );
    let entry = fs.root().join("ci/main.oxdock").expect("entry path");
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        LET $v: STRING = LIB::F("x")
    "#});
    let (_, _, bindings) = run_steps_with_manager_with_modules_and_entry(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
        Vec::new(),
        Some(entry),
    )
    .expect("entry-relative import runs");
    assert_eq!(
        bindings.get("v").and_then(|v| v.as_str()),
        Some("entry-dir")
    );
}

#[test]
fn file_import_nested_resolves_against_importer_not_entry() {
    // Nested imports resolve against the importing file's dir, never
    // the entry dir: the decoy `ci/sibling.oxdock` must not win over
    // `sub/sibling.oxdock`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "sub/lib.oxdock",
        indoc! {r#"
                IMPORT ["sibling.oxdock" AS SIB]
                FUNC F($x: STRING): STRING {
                 RETURN SIB::G($x)
                }
                EXPORT F
            "#},
    );
    seed_lib(
        &fs,
        "sub/sibling.oxdock",
        indoc! {r#"
                FUNC G($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT G
            "#},
    );
    seed_lib(
        &fs,
        "ci/sibling.oxdock",
        indoc! {r#"
                FUNC G($x: STRING): STRING {
                 RETURN "wrong"
                }
                EXPORT G
            "#},
    );
    let entry = fs.root().join("ci/main.oxdock").expect("entry path");
    let steps = parse_entry(indoc! {r#"
        IMPORT ["../sub/lib.oxdock" AS LIB]
        LET $v: STRING = LIB::F("deep")
    "#});
    let (_, _, bindings) = run_steps_with_manager_with_modules_and_entry(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
        Vec::new(),
        Some(entry),
    )
    .expect("nested import resolves against importer dir");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("deep"));
}

#[test]
fn file_import_dotdot_escape_fails_before_any_step() {
    // `..` past the workspace root fails at expansion, before the
    // entry's first WRITE executes.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "ci/lib.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    let entry = fs.root().join("ci/main.oxdock").expect("entry path");
    let steps = parse_entry(indoc! {r#"
        WRITE marker.txt side-effect
        IMPORT ["../../escape.oxdock" AS E]
    "#});
    let err = run_steps_with_manager_with_modules_and_entry(
        Box::new(fs.clone()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
        Vec::new(),
        Some(entry),
    )
    .map(|_| ())
    .unwrap_err();
    assert!(format!("{err:#}").contains("cannot be resolved"), "{err:#}");
    assert!(!fs.snapshot().keys().any(|k| k.ends_with("marker.txt")));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "parse-time IMPORT probe needs a host filesystem; unresolvable under Miri isolation"
)]
fn file_import_outside_entry_resolves_against_workspace_root() {
    // Entries staged outside the workspace (CI temp dirs) resolve
    // top-level imports against the workspace root, like stdin runs.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    let outside = GuardedPath::tempdir().expect("outside tempdir");
    let entry = outside
        .as_guarded_path()
        .join("staged.oxdock")
        .expect("entry path");
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        LET $v: STRING = LIB::F("staged")
    "#});
    let (_, _, bindings) = run_steps_with_manager_with_modules_and_entry(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
        Vec::new(),
        Some(entry),
    )
    .expect("outside entry falls back to workspace root");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("staged"));
}

#[test]
fn file_import_outside_entry_prefers_sibling_lib() {
    // Entry-first resolution: an outside-workspace entry finds the
    // sibling lib in its own dir even when a same-named workspace lib
    // shadows it. Static harvest merge, alias targets, and runtime all
    // share `resolve_top_level`, so `LIB::F` calls the sibling.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN "workspace"
                }
                EXPORT F
            "#},
    );
    let outside = GuardedPath::tempdir().expect("outside tempdir");
    let sibling = outside
        .as_guarded_path()
        .join("lib.oxdock")
        .expect("sibling lib path");
    fs.write_file(
        &sibling,
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN "sibling"
                }
                EXPORT F
            "#}
        .as_bytes(),
    )
    .expect("seed sibling lib");
    let entry = outside
        .as_guarded_path()
        .join("main.oxdock")
        .expect("entry path");
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        LET $v: STRING = LIB::F("x")
    "#});
    let (_, _, bindings) = run_steps_with_manager_with_modules_and_entry(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
        Vec::new(),
        Some(entry),
    )
    .expect("outside entry prefers sibling lib");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("sibling"));
}

#[test]
fn file_import_outside_entry_type_harvest_prefers_sibling() {
    // Same entry-first rule for `[[TYPE T FROM ...]]` harvests: the
    // static harvest merge resolves through the closure keys recorded
    // by entry-first expansion, not the workspace fallback.
    let fs = MockFs::new();
    let outside = GuardedPath::tempdir().expect("outside tempdir");
    let sibling = outside
        .as_guarded_path()
        .join("lib.oxdock")
        .expect("sibling lib path");
    fs.write_file(
        &sibling,
        indoc! {r#"
                TYPE PERSON = MAP<name: STRING>
                EXPORT TYPE PERSON
            "#}
        .as_bytes(),
    )
    .expect("seed sibling lib");
    let entry = outside
        .as_guarded_path()
        .join("main.oxdock")
        .expect("entry path");
    let steps = parse_entry(indoc! {r#"
        IMPORT [TYPE PERSON FROM "lib.oxdock"]
        LET $p: PERSON = {name: "bob"}
    "#});
    let (_, _, bindings) = run_steps_with_manager_with_modules_and_entry(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
        Vec::new(),
        Some(entry),
    )
    .expect("outside entry type harvest prefers sibling");
    assert!(bindings.contains_key("p"));
}

#[test]
fn dry_run_in_workspace_subdir_does_not_fall_back_to_root() {
    // `import_base` falls back to the workspace root only for
    // outside-workspace dirs. An in-workspace subdirectory script
    // importing a root-only sibling must fail the preview exactly
    // like validation and execution, not silently inherit it.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC F(): STRING {
                 RETURN "root"
                }
                EXPORT F
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        LET $v: STRING = LIB::F()
    "#});
    let sub = fs.root().join("sub").expect("subdir");
    let mut state = create_exec_state(fs);
    state.entry_file = Some(sub.join("main.oxdock").expect("entry"));
    let result = super::closure::compile_closure(&mut state, &steps);
    assert!(
        result.is_err(),
        "in-workspace subdir must not inherit root lib, got: {result:?}"
    );
}

#[test]
fn platform_conditional_imports_under_one_alias_are_not_ambiguous() {
    // Disjoint platform guards under one alias are not ambiguous:
    // `os:macos` and `not(os:macos)` can never fire together, so the
    // static gate passes leniently instead of failing loud. Exactly
    // one branch runs on every host; the script-function wording below
    // proves the miss reached the script diagnostic, never the
    // ambiguity error (script functions cannot run in `{{ }}`).
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "mac.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "mac"
                }
                EXPORT FOO
            "#},
    );
    seed_lib(
        &fs,
        "lin.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "lin"
                }
                EXPORT FOO
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        LET $go: BOOL = true
        IF $go {
         [os:macos] IMPORT ["mac.oxdock" AS LIB]
         [not(os:macos)] IMPORT ["lin.oxdock" AS LIB]
         ECHO "{{ LIB::FOO() }}"
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("is a script function"),
        "disjoint aliases must reach the script diagnostic, got: {rendered}"
    );
    assert!(
        !rendered.contains("ambiguous"),
        "disjoint aliases must not fail ambiguity, got: {rendered}"
    );
}

#[test]
fn block_scoped_import_resolves_inside_block() {
    // Block imports scope to their block like `LET`/`ENV`: an import
    // inside a block resolves for the rest of that block (not past
    // its closing brace), so a top-level block's import reads inside
    // the block instead of reading unknown.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "h.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        LET $v: STRING = {
         IMPORT ["h.oxdock" AS LIB]
         RETURN LIB::F("ok")
        }
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("block import resolves inside its block");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("ok"));
}

#[test]
fn disjoint_alias_missing_export_in_one_branch_fails_unknown() {
    // Every disjoint target must export the name: the Linux file
    // lacks FOO, so the call fails unknown even though the macOS
    // file exports it.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "mac.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "mac"
                }
                EXPORT FOO
            "#},
    );
    seed_lib(
        &fs,
        "lin.oxdock",
        indoc! {r#"
                FUNC BAR(): STRING {
                 RETURN "lin"
                }
                EXPORT BAR
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        LET $go: BOOL = true
        IF $go {
         [os:macos] IMPORT ["mac.oxdock" AS LIB]
         LET $v: STRING = LIB::FOO()
        }
        IF $go {
         [not(os:macos)] IMPORT ["lin.oxdock" AS LIB]
         LET $w: STRING = LIB::FOO()
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown function `LIB::FOO`"),
        "a missing disjoint branch must fail unknown, got: {err:#}"
    );
}

#[test]
fn disjoint_alias_unified_signature_checks_arity() {
    // Identical signatures across disjoint targets check precisely:
    // calling with the wrong arity fails statically instead of
    // passing through `ANY`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "mac.oxdock",
        indoc! {r#"
                FUNC FOO($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT FOO
            "#},
    );
    seed_lib(
        &fs,
        "lin.oxdock",
        indoc! {r#"
                FUNC FOO($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT FOO
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        LET $go: BOOL = true
        IF $go {
         [os:macos] IMPORT ["mac.oxdock" AS LIB]
         LET $v: STRING = LIB::FOO("a", "b")
        }
        IF $go {
         [not(os:macos)] IMPORT ["lin.oxdock" AS LIB]
         LET $w: STRING = LIB::FOO("a", "b")
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("expects 1 argument"),
        "unified disjoint signatures must check arity, got: {rendered}"
    );
    assert!(
        !rendered.contains("ambiguous"),
        "disjoint aliases must not fail ambiguous, got: {rendered}"
    );
}

#[test]
fn disjoint_param_names_unify_positionally() {
    // Calls are positional: differing parameter variable names across
    // disjoint targets (`$mac_path` vs `$lin_path`) still unify when
    // types and optionality match, so arity checks stay precise
    // instead of degrading to `ANY`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "mac.oxdock",
        indoc! {r#"
                FUNC FOO($mac_path: STRING): STRING {
                    RETURN $mac_path
                }
                EXPORT FOO
            "#},
    );
    seed_lib(
        &fs,
        "lin.oxdock",
        indoc! {r#"
                FUNC FOO($lin_path: STRING): STRING {
                    RETURN $lin_path
                }
                EXPORT FOO
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        LET $go: BOOL = true
        IF $go {
            [os:macos] IMPORT ["mac.oxdock" AS LIB]
            LET $v: STRING = LIB::FOO("a", "b")
        }
        IF $go {
            [not(os:macos)] IMPORT ["lin.oxdock" AS LIB]
            LET $w: STRING = LIB::FOO("a", "b")
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("expects 1 argument"),
        "positional unification must keep arity checks, got: {rendered}"
    );
    assert!(
        !rendered.contains("ambiguous"),
        "disjoint aliases must not fail ambiguous, got: {rendered}"
    );
}

#[test]
fn disjoint_differing_inferred_returns_fall_back_to_any() {
    // Both branches declare `: ANY` but infer different returns
    // (`STRING` vs `INT`). The unified callee must be `ANY` rather
    // than one arbitrary branch's inferred type: returning it where
    // `STRING` is declared fails with an `ANY` (not `INT`/`STRING`)
    // mismatch, deterministically on every run.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "mac.oxdock",
        indoc! {r#"
                FUNC FOO(): ANY {
                    RETURN "mac"
                }
                EXPORT FOO
            "#},
    );
    seed_lib(
        &fs,
        "lin.oxdock",
        indoc! {r#"
                FUNC FOO(): ANY {
                    RETURN 42
                }
                EXPORT FOO
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        FUNC WRAP_STR(): STRING {
         LET $inner: BOOL = true
         IF $inner {
            [os:macos] IMPORT ["mac.oxdock" AS LIB]
            RETURN LIB::FOO()
         }
         IF $inner {
            [not(os:macos)] IMPORT ["lin.oxdock" AS LIB]
            RETURN LIB::FOO()
         }
         RETURN "fallback"
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("yields ANY"),
        "differing inferred returns must unify to ANY, got: {rendered}"
    );
}

#[test]
fn disjoint_host_harvest_branch_fails_unknown() {
    // A host-harvest branch holds no file functions: pairing a file
    // import with a disjoint host harvest under one alias must fail
    // unknown (the host platform has no `FOO`), never collapse to
    // `Canonical` on the file branch. Both imports share one block
    // so both branches are visible at the read; block exit would
    // unwind them instead.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "mac.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                    RETURN "mac"
                }
                EXPORT FOO
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        LET $go: BOOL = true
        IF $go {
            [os:macos] IMPORT ["mac.oxdock" AS LIB]
            [not(os:macos)] IMPORT [TYPE PIPE FROM STD AS LIB]
            LET $v: STRING = LIB::FOO()
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown function `LIB::FOO`"),
        "host-harvest branch must fail unknown, got: {err:#}"
    );
}

#[test]
fn same_named_block_local_functions_keep_own_overlays() {
    // Same-named `FUNC`s in distinct blocks key overlays by definition
    // site: the first `HELPER` resolves against `a.oxdock`, even
    // though a later block redefines `HELPER` against `b.oxdock`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC F(): STRING {
                    RETURN "a"
                }
                EXPORT F
            "#},
    );
    seed_lib(
        &fs,
        "b.oxdock",
        indoc! {r#"
                FUNC G(): STRING {
                    RETURN "b"
                }
                EXPORT G
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        LET $c: BOOL = true
        IF $c {
         FUNC HELPER(): STRING {
            IMPORT ["a.oxdock" AS LIB]
            RETURN LIB::F()
         }
        }
        IF $c {
         FUNC HELPER(): STRING {
            IMPORT ["b.oxdock" AS LIB]
            RETURN LIB::G()
         }
        }
    "#});
    run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("same-named block-local functions must keep their own overlays");
}

#[test]
fn callee_does_not_inherit_caller_function_local_imports() {
    // Function-local imports scope to the invocation: `F` importing
    // `a.oxdock AS LIB` and calling `G` (same unit) must not make
    // `G`'s own `LIB` import ambiguous, and `G` must not resolve
    // `F`'s locals. `G` sees only the unit top-level plus its own
    // imports, mirroring the static per-function overlays.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC AF(): STRING {
                 RETURN "a"
                }
                EXPORT AF
            "#},
    );
    seed_lib(
        &fs,
        "b.oxdock",
        indoc! {r#"
                FUNC BF(): STRING {
                 RETURN "b"
                }
                EXPORT BF
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        FUNC G(): STRING {
         IMPORT ["b.oxdock" AS LIB]
         RETURN LIB::BF()
        }
        FUNC F(): STRING {
         IMPORT ["a.oxdock" AS LIB]
         RETURN G()
        }
        LET $v: STRING = F()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("callee resolves its own locals without ambiguity");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("b"));
}

#[test]
fn entry_func_call_before_let_fails_static() {
    // Flow-sensitive entry lets: calling `FETCH` before `$late` is
    // declared fails the static gate instead of crashing at runtime
    // with undefined variable.
    let steps = parse_entry(indoc! {r#"
        FUNC FETCH(): STRING { RETURN $late }
        LET $v: STRING = FETCH()
        LET $late: STRING = "late"
    "#});
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("call-before-let must fail statically");
    assert!(
        format!("{err:#}").contains("undefined variable"),
        "call-before-let must report undefined variable, got: {err:#}"
    );
}

#[test]
fn entry_func_call_after_let_passes() {
    // Hard isolation (#322): even a declaration before the call does
    // not flow into the callee. Only explicit arguments cross the
    // boundary, so this fails with undefined variable. The explicit
    // argument form below is the supported path.
    let steps = parse_entry(indoc! {r#"
        LET $late: STRING = "late"
        FUNC FETCH(): STRING { RETURN $late }
        LET $v: STRING = FETCH()
    "#});
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("outer let must not be visible inside the callee");
    assert!(
        format!("{err:#}").contains("undefined variable"),
        "isolation must report undefined variable, got: {err:#}"
    );
    let steps = parse_entry(indoc! {r#"
        LET $late: STRING = "late"
        FUNC FETCH($late: STRING): STRING { RETURN $late }
        LET $v: STRING = FETCH($late)
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("explicit argument must pass");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("late"));
}

#[test]
fn transitive_call_before_let_fails_static() {
    // Earliest-call propagates through callers: `F` calls `G`, `G`
    // reads `$late`, and the top-level call to `F` precedes the
    // declaration, so `G` must not observe it either.
    let steps = parse_entry(indoc! {r#"
        FUNC G(): STRING { RETURN $late }
        FUNC F(): STRING { RETURN G() }
        LET $v: STRING = F()
        LET $late: STRING = "late"
    "#});
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("transitive call-before-let must fail statically");
    assert!(
        format!("{err:#}").contains("undefined variable"),
        "transitive call-before-let must report undefined variable, got: {err:#}"
    );
}

#[test]
fn block_nested_call_before_let_fails_static() {
    // Calls inside top-level `If` / `For` / `While` bodies count at
    // the enclosing step index: the `FETCH()` call inside the `IF`
    // block precedes `LET $late`, so `FETCH` must not observe it.
    // (The old walker only inspected the `If` head's own strings
    // and missed block-nested calls, seeding the full union and
    // crashing at runtime with undefined variable.)
    let steps = parse_entry(indoc! {r#"
        LET $go: BOOL = true
        FUNC FETCH(): STRING { RETURN $late }
        IF $go {
         LET $v: STRING = FETCH()
        }
        LET $late: STRING = "late"
    "#});
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("block-nested call-before-let must fail statically");
    assert!(
        format!("{err:#}").contains("undefined variable"),
        "block-nested call-before-let must report undefined variable, got: {err:#}"
    );
}

#[test]
fn uncalled_nested_funcdef_calls_do_not_advance_earliest() {
    // Calls inside an uncalled nested `FuncDef` never run, so they
    // must not pull the enclosing function's earliest call site
    // earlier: with `enter_funcdefs == false` the nested body is
    // skipped at every level (the old walker descended into it via
    // expression recursion and leaked the callee).
    let steps = parse_entry(indoc! {r#"
        LET $go: BOOL = true
        FUNC FETCH(): STRING { RETURN "early" }
        IF $go {
         FUNC INNER(): STRING { RETURN FETCH() }
         LET $late: STRING = "late"
        }
        LET $v: STRING = FETCH()
        ECHO "{{ $v }}"
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("uncalled nested calls must not disturb seeding");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("early"));
}

#[test]
fn nested_funcdef_does_not_inherit_enclosing_alias() {
    // Function-local imports scope to the invocation, including for
    // lexically nested definitions: `INNER` runs under its own fresh
    // frame, never `OUTER`'s, so the static overlay isolates nested
    // bodies to the unit top-level exactly like the runtime.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "a"
                }
                EXPORT FOO
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        FUNC OUTER(): STRING {
         IMPORT ["a.oxdock" AS LIB]
         FUNC INNER(): STRING { RETURN LIB::FOO() }
         RETURN INNER()
        }
        LET $v: STRING = OUTER()
    "#});
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("nested body must not see enclosing alias");
    assert!(
        format!("{err:#}").contains("unknown function `LIB::FOO`"),
        "nested alias use must fail closed, got: {err:#}"
    );
}

#[test]
fn nested_funcdef_own_import_resolves_in_own_frame() {
    // Imports nested in a func body land in that body's frame:
    // `INNER` declares its own alias, so the static overlay
    // resolves it even though the enclosing scope never imports.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "a"
                }
                EXPORT FOO
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        FUNC OUTER(): STRING {
         FUNC INNER(): STRING {
          IMPORT ["a.oxdock" AS LIB]
          RETURN LIB::FOO()
         }
         RETURN INNER()
        }
        LET $v: STRING = OUTER()
    "#});
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    super::validate_closure_for_run(&mut state, &steps)
        .expect("nested body must see its own import");
}

#[test]
fn entry_alias_imported_after_call_stays_invisible_in_callee() {
    // Earliest-call truncation: `F` is called before `LIB` is
    // imported (func names hoist at parse, so the forward call
    // parses while the alias still registers at its import line),
    // so the callee overlay drops the later import and the reference
    // fails closed instead of resolving through the full table.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "a"
                }
                EXPORT FOO
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        LET $v: STRING = F()
        IMPORT ["a.oxdock" AS LIB]
        FUNC F(): STRING { RETURN LIB::FOO() }
    "#});
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("post-call import must stay invisible in the callee");
    assert_eq!(err.key(), diagnostics::KEY_DSL_CHECK_UNKNOWN_FUNCTION);
    assert!(
        format!("{err:#}").contains("LIB::FOO"),
        "callee must fail on the truncated alias, got: {err:#}"
    );
}

#[test]
fn dead_guarded_call_does_not_truncate_entry_lets() {
    // Dead calls never execute, so they must not pin earliest-call
    // truncation: `F` reads the `CONST $X` bound after a
    // dead-guarded `F()` but before the live call, and validation
    // passes (only `CONST`s seed callee bodies, so the pin uses one;
    // a mutable `LET` stays invisible by hard isolation). The lets
    // walk and the call walk share flat positions over the same
    // folded blocks, so the truncation observes the live call only.
    let steps = parse_entry(indoc! {r#"
        [os:macos, os:windows] {
            LET $dead: STRING = F()
        }
        CONST $X: STRING = "ok"
        FUNC F(): STRING { RETURN $X }
        LET $got: STRING = F()
    "#});
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    super::validate_closure_for_run(&mut state, &steps)
        .expect("dead call must not truncate entry lets");
}

#[test]
fn same_step_let_not_visible_inside_called_func() {
    // `LET $v = F()` binds `$v` after `F` returns, so `F` reading `$v`
    // fails statically even though the declaration shares the call's
    // step index.
    let steps = parse_entry(indoc! {r#"
        FUNC F(): STRING { RETURN $v }
        LET $v: STRING = F()
    "#});
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("same-step let must not be visible inside the callee");
    assert!(
        format!("{err:#}").contains("undefined variable"),
        "same-step let must report undefined variable, got: {err:#}"
    );
}

#[test]
fn empty_env_names_bail_everywhere() {
    // Empty `env:` / `script_env:` names never interpolate empty: the
    // static gate rejects them with the undeclared-env wording, and
    // the script-engine expansion bails like the streaming layer.
    for body in ["{{ env: }}", "{{ script_env: }}"] {
        let steps = parse_entry(&format!("ECHO \"{body}\"\n"));
        let err = run_expect_err(
            Box::new(MockFs::new()),
            &steps,
            MockProcessManager::default(),
        );
        assert!(
            format!("{err:#}").contains("undeclared environment variable"),
            "{body} must fail statically, got: {err:#}"
        );
    }
    let state = create_exec_state(MockFs::new());
    let env = HashMap::new();
    for text in ["{{ env: }}", "{{ script_env: }}"] {
        let err = super::args::expand_string(text, &env, &state)
            .expect_err(&format!("{text} must fail expansion"));
        assert!(
            err.to_string().contains("undefined environment variable"),
            "{text} must report undefined variable, got: {err}"
        );
    }
}

#[test]
fn dead_alias_call_fails_in_static_gate() {
    // The strict tail fires in the static gate, not just at runtime:
    // a dead-guarded import is parse-visible but statically absent, so
    // the expression call fails `validate_closure_for_run` instead of
    // passing through `ANY` to a runtime failure.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "h.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                    RETURN $x
                }
                EXPORT F
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        [os:macos, os:windows] IMPORT ["h.oxdock" AS ALIAS]
        LET $v: STRING = ALIAS::F("v")
    "#});
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("static gate must fail closed on dead aliases");
    assert!(
        format!("{err:#}").contains("unknown function `ALIAS::F`"),
        "dead alias must fail static unknown, got: {err:#}"
    );
}

#[test]
fn nested_dead_guarded_broken_host_harvest_still_fails_validation() {
    // `merge_harvests_in` validates conservatively: a broken host
    // harvest nested in a harvested file's conditional body still
    // fails the static gate. Expansion walks harvested files
    // `TopOnly`, so it never sees that body, and the dead guard
    // never fires: the conservative walk is the only check.
    // Production path via `validate_closure_for_run`; swapping the
    // walk for the pruned one lets this pass.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC H(): STRING {
                    RETURN "h"
                }
                EXPORT H
                IF true {
                    [os:macos, os:windows] IMPORT [TYPE NOPE FROM STD]
                }
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [H FROM "a.oxdock"]
        LET $v: STRING = H()
    "#});
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("nested dead-guarded broken host harvest must fail validation");
    assert_eq!(err.key(), diagnostics::KEY_DSL_IMPORT_UNKNOWN_TYPE);
}

#[test]
fn nested_dead_guarded_broken_func_harvest_still_fails_validation() {
    // `collect_func_harvest_edges` validates conservatively: a broken
    // func harvest nested in a harvested file's conditional body still
    // fails the static gate. Expansion walks harvested files
    // `TopOnly`, so it never sees that body, and the dead guard
    // never fires: the conservative walk is the only check.
    // Production path via `validate_closure_for_run`; swapping the
    // walk for the pruned one lets this pass.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC H(): STRING {
                    RETURN "h"
                }
                EXPORT H
                IF true {
                    [os:macos, os:windows] IMPORT [NOPE FROM "missing.oxdock"]
                }
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [H FROM "a.oxdock"]
        LET $v: STRING = H()
    "#});
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("nested dead-guarded broken func harvest must fail validation");
    assert_eq!(err.key(), diagnostics::KEY_DSL_IMPORT_NOT_IN_CLOSURE);
}

#[test]
fn conservative_recording_drives_harvest_validation() {
    // `merge_harvests_from_conservative` reads the builder's
    // conservative recording, never the steps: a broken harvest
    // present only in the recording still fails the gate, while the
    // same steps without it validate.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "b.oxfile",
        indoc! {r#"
                TYPE T = STRING
                EXPORT TYPE T
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["b.oxfile" AS B]
        LET $v: STRING = "x"
    "#});
    let mut state = create_exec_state(fs);
    let mut built =
        super::closure::ClosureBuilder::build(&mut state, &steps).expect("closure builds");
    super::static_check::validate_script_closure(
        &built.files,
        &built.blocks,
        &built.directives,
        &built.conservative,
        &mut state,
    )
    .expect("clean closure validates");
    built
        .conservative
        .get_mut(&super::closure::UnitId::ENTRY)
        .expect("entry recording")
        .push(super::closure::ConservativeSite {
            directive: super::closure::ImportDirective::FileHarvest {
                path: "ghost.oxfile".to_string(),
                alias: None,
                funcs: Vec::new(),
                types: vec!["T".to_string()],
                span: oxdock_diagnostics::Span::default(),
            },
            defining: None,
        });
    let err = super::static_check::validate_script_closure(
        &built.files,
        &built.blocks,
        &built.directives,
        &built.conservative,
        &mut state,
    )
    .err()
    .expect("ghost harvest in the recording must fail validation");
    assert_eq!(err.key(), diagnostics::KEY_DSL_IMPORT_NOT_IN_CLOSURE);
}

#[test]
fn host_func_harvest_skips_bare_edges() {
    // `FileHarvest` carries both file and host func harvests: there is
    // no `HostFuncs` variant, so host paths are filtered via
    // `module_table.modules.contains_key`. A host func harvest nested
    // in a harvested file's conditional body is invisible to expansion
    // (harvested bodies walk `TopOnly`) but visible to the
    // conservative edge walk: without the host filter it would fail
    // with `not_in_closure`, but host funcs resolve through the host
    // map, so no bare edge is recorded. Production path via
    // `validate_closure_for_run`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC H(): STRING {
                    RETURN "h"
                }
                EXPORT H
                IF true {
                    IMPORT [FOO FROM "HOST_X"]
                }
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [H FROM "a.oxdock"]
        LET $v: STRING = H()
    "#});
    let mut state = create_exec_state(fs);
    state
        .module_table
        .modules
        .insert("HOST_X".to_string(), None);
    state.push_var_scope();
    let outcome = super::validate_closure_for_run(&mut state, &steps);
    assert!(
        outcome.is_ok(),
        "host func harvest must skip bare edges, got: {:#?}",
        outcome.err()
    );
}

#[test]
fn block_nested_import_does_not_seed_unit_table() {
    // `unit_imports` seeds from unit-top sites only: conditional-body
    // imports lower to non-unit-top sites, so only the top-level
    // import seeds the unit table. Production paths via
    // `compile_closure` (directive flags) and `validate_script_closure`
    // (alias targets): both share `lower_blocks` + `ImportDirective::lower`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "h.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                    RETURN $x
                }
                EXPORT F
            "#},
    );
    // Marker-scoped (bare-guard-block) imports lower to non-unit-top
    // sites too, pinning `lower_blocks` marker folding alongside the
    // `IF` child-body path. Production path via `compile_closure`:
    // the graph carries all three directives with their unit-top flags.
    seed_lib(
        &fs,
        "nested.oxdock",
        indoc! {r#"
                FUNC N($x: STRING): STRING {
                    RETURN $x
                }
                EXPORT N
            "#},
    );
    seed_lib(
        &fs,
        "marker.oxdock",
        indoc! {r#"
                FUNC M($x: STRING): STRING {
                    RETURN $x
                }
                EXPORT M
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["h.oxdock" AS ALIAS]
        ENV FOO = ""
        IF true {
            IMPORT ["nested.oxdock" AS NEST]
        }
        [env:FOO] {
            IMPORT ["marker.oxdock" AS MARK]
        }
        LET $v: STRING = ALIAS::F("v")
    "#});
    let mut state = create_exec_state(fs.clone());
    let graph = super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let entry_dirs = graph
        .directives
        .get(&super::closure::UnitId::ENTRY)
        .expect("entry directives");
    let top = entry_dirs
        .iter()
        .find(|s| matches!(&s.directive, super::closure::ImportDirective::FileFull { alias, .. } if alias == "ALIAS"))
        .expect("top-level import directive");
    let nested = entry_dirs
        .iter()
        .find(|s| matches!(&s.directive, super::closure::ImportDirective::FileFull { alias, .. } if alias == "NEST"))
        .expect("nested import directive");
    let marker = entry_dirs
        .iter()
        .find(|s| matches!(&s.directive, super::closure::ImportDirective::FileFull { alias, .. } if alias == "MARK"))
        .expect("marker-scoped import directive");
    assert!(top.is_unit_top, "top-level import must seed the unit table");
    assert!(
        !nested.is_unit_top,
        "IF-nested import must stay out of the unit table"
    );
    assert!(
        !marker.is_unit_top,
        "marker-scoped import must stay out of the unit table"
    );
    let mut vstate = create_exec_state(fs);
    let vbuilt =
        super::closure::ClosureBuilder::build(&mut vstate, &steps).expect("closure rebuilds");
    let targets = super::static_check::validate_script_closure(
        &vbuilt.files,
        &vbuilt.blocks,
        &vbuilt.directives,
        &vbuilt.conservative,
        &mut vstate,
    )
    .expect("closure validates")
    .targets_all;
    let entry_targets = targets
        .get(super::import::ENTRY_UNIT)
        .expect("entry targets");
    assert!(
        entry_targets.contains_key("ALIAS"),
        "top-level import must seed targets, got: {:?}",
        entry_targets.keys().collect::<Vec<_>>()
    );
    assert!(
        !entry_targets.contains_key("NEST"),
        "nested import must not seed targets, got: {:?}",
        entry_targets.keys().collect::<Vec<_>>()
    );
    assert!(
        !entry_targets.contains_key("MARK"),
        "marker-scoped import must not seed targets, got: {:?}",
        entry_targets.keys().collect::<Vec<_>>()
    );
}

#[test]
fn template_disjoint_host_branch_does_not_suggest_let() {
    // `check_template_call` agrees with `resolve_call` on disjoint
    // aliases: with a host-harvest branch competing, `{{ LIB::FOO() }}`
    // must read as a miss (no function under the alias), never as the
    // script-function `LET` hint for a call the expression checker
    // rejects as unknown.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "mac.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                    RETURN "mac"
                }
                EXPORT FOO
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        LET $go: BOOL = true
        IF $go {
            [os:macos] IMPORT ["mac.oxdock" AS LIB]
            [not(os:macos)] IMPORT [TYPE PIPE FROM STD AS LIB]
            ECHO "{{ LIB::FOO() }}"
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("no function 'FOO' under file alias 'LIB'"),
        "template must report the miss, got: {rendered}"
    );
    assert!(
        !rendered.contains("bind the result first"),
        "template must not suggest LET for a call resolve_call rejects, got: {rendered}"
    );
}

#[test]
fn host_harvest_alias_does_not_inherit_sibling_file_target() {
    // Item-2 gate: an entry holding a host type-harvest alias never
    // imports the sibling file another unit loads under the same
    // alias. The alias resolves with an empty target set, so the
    // sibling's function stays unknown instead of leaking across
    // units (previously the missing-targets lookup bypassed the
    // sibling gate and the call succeeded).
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "h.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    seed_lib(
        &fs,
        "m.oxdock",
        indoc! {r#"
                IMPORT ["h.oxdock" AS ALIAS]
                FUNC USE(): STRING {
                 RETURN ALIAS::F("ok")
                }
                EXPORT USE
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [TYPE PIPE FROM STD AS ALIAS]
        IMPORT ["m.oxdock" AS M]
        LET $v: STRING = ALIAS::F("v")
        LET $w: STRING = M::USE()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown function `ALIAS::F`"),
        "host-harvest alias must not resolve the sibling file, got: {err:#}"
    );
}

#[test]
fn dead_guarded_import_leaves_alias_unknown() {
    // Dead (unsatisfiable-guard) imports never execute, so the alias
    // stays unknown everywhere: expression calls fail unknown, and
    // templates report an unknown placeholder instead of claiming a
    // known alias with no function under it.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "h.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        [os:macos, os:windows] IMPORT ["h.oxdock" AS ALIAS]
        LET $v: STRING = ALIAS::F("v")
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown function"),
        "dead import must leave the alias unknown, got: {err:#}"
    );
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "h.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        [os:macos, os:windows] IMPORT ["h.oxdock" AS ALIAS]
        ECHO "{{ ALIAS::F() }}"
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown placeholder function `ALIAS::F`"),
        "dead import must leave the placeholder unknown, got: {rendered}"
    );
    assert!(
        !rendered.contains("no function"),
        "dead import must not claim a known alias, got: {rendered}"
    );
}

#[test]
fn malformed_dollar_placeholder_fails_static_gate() {
    // Empty `$` segments (`{{ $ }}`, `{{ $a. }}`) fail in the static
    // template gate like they do in template call arguments, instead
    // of passing silently when the extractor yields no variables.
    let steps = parse_entry(indoc! {r#"
        ECHO "{{ $ }}"
    "#});
    let err = run_expect_err(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
    );
    assert!(
        format!("{err:#}").contains("invalid placeholder variable: empty variable reference"),
        "malformed `$` must fail statically, got: {err:#}"
    );
    let steps = parse_entry(indoc! {r#"
        ECHO "{{ $a. }}"
    "#});
    let err = run_expect_err(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
    );
    assert!(
        format!("{err:#}").contains("invalid placeholder variable: empty variable reference"),
        "trailing-dot `$` must fail statically, got: {err:#}"
    );
}

#[test]
fn file_import_body_env_does_not_leak() {
    // Isolation boundary (`state.rs::push_scope` snapshots envs): ENV
    // set in an imported body reverts on return, so run-state
    // boilerplate cannot live in a shared import; only FUNCs and the
    // RETURN value cross. The Actions dedupe respects this. The entry
    // read below is undeclared in the entry file, so the whole-closure
    // static gate rejects it before the first step — the same proof
    // the LET mirror below makes for variables.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "setup.oxdock",
        indoc! {r#"
            ENV FROM_LIB=1
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["setup.oxdock" AS SETUP]
        LET $v: STRING = "{{ env:FROM_LIB }}"
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("undeclared environment variable `env:FROM_LIB`"),
        "{err:#}"
    );
}

#[test]
fn file_import_module_env_without_inherit_fails_statically() {
    // Each file stands alone: a module function reading a
    // non-contract variable must declare it in its own file. The
    // entry declaring it is not enough. (Real-world shape: an entry
    // INHERIT_ENVs a name and calls a helper whose file never does.)
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "helper.oxdock",
        indoc! {r#"
            FUNC WHERE(): STRING {
                RETURN "{{ env:MOD_TOKEN }}"
            }
            EXPORT WHERE
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        INHERIT_ENV [MOD_TOKEN]
        IMPORT ["helper.oxdock" AS H]
        LET $w: STRING = H::WHERE()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let msg = format!("{err:#}");
    assert!(
        msg.contains("undeclared environment variable `env:MOD_TOKEN`"),
        "{msg}"
    );
    // Attribution names the offending file position: the read sits on
    // line 2 of the helper, inside the qualified function. The label
    // is the canonical defining-file key (entries are keyed by
    // defining file, never importer alias), not the call-site alias.
    assert!(msg.contains("line 2"), "{msg}");
    assert!(msg.contains("helper.oxdock::WHERE"), "{msg}");
}

#[test]
fn file_import_module_env_with_inherit_runs() {
    // Mirror image: the same module declaring INHERIT_ENV in its own
    // prelude passes the gate and reads the host value at call time,
    // with no entry declaration at all. Module calls never inherit
    // caller context: declared names re-read from the host.
    let _host = TestEnvGuard::set("MOD_TOKEN", "mod-value");
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "helper.oxdock",
        indoc! {r#"
            INHERIT_ENV [MOD_TOKEN]
            FUNC WHERE(): STRING {
                RETURN "{{ env:MOD_TOKEN }}"
            }
            EXPORT WHERE
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["helper.oxdock" AS H]
        LET $w: STRING = H::WHERE()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("declared module import runs");
    assert_eq!(
        bindings.get("w").and_then(|v| v.as_str()),
        Some("mod-value")
    );
}

#[test]
fn file_import_module_env_ignores_caller_values() {
    // The no-inherit guarantee, positively: a module function observes
    // its own init's `ENV`, never a caller-established value under the
    // same name. The entry overwrites the global after import; the call
    // still resolves the module's own contribution.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "helper.oxdock",
        indoc! {r#"
            ENV SHARED=module-val
            FUNC WHICH(): STRING {
                RETURN "{{ env:SHARED }}"
            }
            EXPORT WHICH
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["helper.oxdock" AS H]
        ENV SHARED=caller-val
        LET $w: STRING = H::WHICH()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("isolated module call runs");
    assert_eq!(
        bindings.get("w").and_then(|v| v.as_str()),
        Some("module-val")
    );
}

/// Module-init env sharing (PR 3 slice 11): per-call
/// `callee_file_ctx` bumps the init envs `Arc` instead of cloning
/// the map, so repeated module calls share one allocation. The
/// script proves behavior is preserved (caller `ENV` never leaks
/// in); the pointer assertions prove the sharing.
#[test]
fn module_init_envs_share_arc_across_calls() {
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "helper.oxdock",
        indoc! {r#"
            ENV SHARED=module-val
            FUNC WHICH(): STRING {
                RETURN "{{ env:SHARED }}"
            }
            EXPORT WHICH
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["helper.oxdock" AS H]
        ENV SHARED=caller-val
        LET $a: STRING = H::WHICH()
        ASSERT_EQ $a "module-val"
        LET $b: STRING = H::WHICH()
        ASSERT_EQ $b "module-val"
    "#});
    let mut state = create_exec_state(fs.clone());
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("isolated module calls run");
    let lib_key = state
        .modules
        .keys()
        .find(|k| k.as_str() != super::import::ENTRY_UNIT)
        .cloned()
        .expect("lib module recorded");
    let init = state.modules[&lib_key]
        .init
        .as_ref()
        .expect("lib init recorded");
    let ctx1 = state
        .callee_file_ctx(Some(lib_key.as_str()), None)
        .expect("callee ctx resolves");
    let ctx2 = state
        .callee_file_ctx(Some(lib_key.as_str()), None)
        .expect("callee ctx resolves again");
    assert!(
        Arc::ptr_eq(&init.envs, &ctx1.0),
        "callee ctx must share the init envs Arc"
    );
    assert!(
        Arc::ptr_eq(&init.inherit_names, &ctx1.1),
        "callee ctx must share the init inherit-names Arc"
    );
    assert!(
        Arc::ptr_eq(&ctx1.0, &ctx2.0),
        "repeated callee ctx must share one envs allocation"
    );
    assert!(
        Arc::ptr_eq(&ctx1.1, &ctx2.1),
        "repeated callee ctx must share one inherit-names allocation"
    );
}

#[test]
fn file_import_module_capture_let_resolves() {
    // Module top-level capture initializers drain into the shared store
    // like plain `LET`, so module functions resolve them: the static
    // gate must seed every binding form, not just `Assign`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "cap.oxdock",
        indoc! {r#"
            LET $out: STRING = RUN "echo hi"
            FUNC FETCH(): STRING {
                RETURN $out
            }
            EXPORT FETCH
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["cap.oxdock" AS CAP]
        LET $v: STRING = CAP::FETCH()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("capture-initialized module import runs");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some(""));
}

#[test]
fn undeclared_env_use_fails_before_first_step() {
    // Flow-sensitive and loud: a read preceding its declaration fails
    // before anything runs, naming the source line.
    let steps = crate::parse_script(indoc! {r#"
        ECHO "{{ env:LATE_TOKEN }}"
        ENV LATE_TOKEN=1
    "#})
    .expect("parses");
    let err = run_expect_err(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
    );
    let msg = format!("{err:#}");
    assert!(
        msg.contains("undeclared environment variable `env:LATE_TOKEN`"),
        "{msg}"
    );
    assert!(msg.contains("line 1"), "{msg}");
}

#[test]
fn undeclared_env_guard_fails_statically() {
    // Adversarial: a guard testing an undeclared name must fail the
    // static gate, even though the runtime would evaluate it false.
    // Absence-testing stays legal, but only for declared names.
    let steps = vec![Step {
        guard: Some(
            Guard::Attr {
                ns: oxdock_parser::Ns::Env,
                key: Some("NEVER_DECL".into()),
                val: None,
            }
            .into(),
        ),
        kind: StepKind::Run("echo hi".into()),
        scope_enter: 0,
        scope_exit: 0,
        line: 0,
        col: 0,
    }];
    use oxdock_fs::PathResolver;
    let root = GuardedPath::new_root_from_str(".").unwrap();
    let fs = Box::new(PathResolver::new_guarded(root.clone(), root.clone()).unwrap());
    let err = run_expect_err(fs, &steps, MockProcessManager::default());
    let msg = format!("{err:#}");
    assert!(
        msg.contains("undeclared environment variable `env:NEVER_DECL`"),
        "{msg}"
    );
}

#[test]
fn undeclared_env_guard_fails_with_line() {
    // Parse-level shape of the same adversarial case: the error names
    // the source line of the guarded step.
    let steps = crate::parse_script(indoc! {r#"
        [env:MISSING_GUARD_TOKEN] ECHO hi
    "#})
    .expect("parses");
    let err = run_expect_err(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
    );
    let msg = format!("{err:#}");
    assert!(
        msg.contains("undeclared environment variable `env:MISSING_GUARD_TOKEN`"),
        "{msg}"
    );
    assert!(msg.contains("line 1"), "{msg}");
}

#[test]
fn declared_name_does_not_admit_sibling() {
    // Near-miss adversarial: declaring one name admits nothing else.
    // The error names the undeclared sibling, not the declared one.
    let steps = crate::parse_script(indoc! {r#"
        INHERIT_ENV [DECLARED_ONE]
        ECHO "{{ env:DECLARED_ONE }} {{ env:UNDECLARED_TWO }}"
    "#})
    .expect("parses");
    let err = run_expect_err(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
    );
    let msg = format!("{err:#}");
    assert!(
        msg.contains("undeclared environment variable `env:UNDECLARED_TWO`"),
        "{msg}"
    );
    assert!(!msg.contains("DECLARED_ONE"), "{msg}");
}

#[test]
fn script_env_undeclared_fails_naming_prefix() {
    // The `script_env:` spelling gates identically, and the error
    // quotes the spelling the author wrote.
    let steps = crate::parse_script(indoc! {r#"
        ECHO "{{ script_env:NOPE }}"
    "#})
    .expect("parses");
    let err = run_expect_err(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
    );
    let msg = format!("{err:#}");
    assert!(
        msg.contains("undeclared environment variable `script_env:NOPE`"),
        "{msg}"
    );
}

#[test]
fn block_scoped_env_does_not_leak() {
    // Adversarial: a declaration inside a braced block is scope-local.
    // Reading it after the block fails, exactly like the runtime
    // scope pop.
    let steps = crate::parse_script(indoc! {r#"
        [bool:true] {
            ENV BLOCK_LOCAL=1
        }
        ECHO "{{ env:BLOCK_LOCAL }}"
    "#})
    .expect("parses");
    let err = run_expect_err(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
    );
    let msg = format!("{err:#}");
    assert!(
        msg.contains("undeclared environment variable `env:BLOCK_LOCAL`"),
        "{msg}"
    );
}

#[test]
fn block_nested_env_does_not_seed_entry_func() {
    // Function-seeding analogue of `block_scoped_env_does_not_leak`:
    // a braced-block `ENV` is scope-local (pushed/popped like
    // execution), so it must not seed entry function bodies. The
    // union walks pre-folded blocks and skips `Block` bodies; the
    // raw walk counted every flat step and seeded the block name.
    let steps = parse_entry(indoc! {r#"
        [bool:true] {
            ENV BLOCK_LOCAL=1
        }
        FUNC F(): STRING {
            RETURN "{{ env:BLOCK_LOCAL }}"
        }
        LET $got: STRING = F()
    "#});
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("block-nested ENV must not seed entry func bodies");
    assert_eq!(err.key(), diagnostics::KEY_DSL_CHECK_UNDECLARED_ENV);
    assert!(
        format!("{err:#}").contains("undeclared environment variable `env:BLOCK_LOCAL`"),
        "{err:#}"
    );
}

#[test]
fn dead_guarded_env_does_not_seed_entry_func() {
    // Dead leaves never execute, so a dead-guarded top-level `ENV`
    // must not seed entry function bodies. The leaf sits at the
    // top level (no enclosing block), so only the `Dead` filter
    // excludes it; the raw walk counted every flat step.
    let steps = parse_entry(indoc! {r#"
        [os:macos, os:windows] ENV DEAD_ENV=1
        FUNC F(): STRING {
            RETURN "{{ env:DEAD_ENV }}"
        }
        LET $got: STRING = F()
    "#});
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("dead-guarded ENV must not seed entry func bodies");
    assert_eq!(err.key(), diagnostics::KEY_DSL_CHECK_UNDECLARED_ENV);
    assert!(
        format!("{err:#}").contains("undeclared environment variable `env:DEAD_ENV`"),
        "{err:#}"
    );
}

#[test]
fn dead_guarded_func_body_skipped_through_lowered_collect() {
    // Lowered-collection dead pin: a dead-guarded top-level `FUNC` never
    // executes, so `collect_owned_lowered` must skip it like the flat walk.
    // The def sits at the top level (no enclosing block), so only the `Dead`
    // filter excludes it; uncalled and unreferenced, its broken body then has
    // no inference pass to fail. Collecting it infers the body and fails with
    // `KEY_DSL_CHECK_UNDEFINED_VAR`.
    let steps = parse_entry(indoc! {r#"
        [os:macos, os:windows] FUNC GHOST(): STRING { RETURN $missing }
    "#});
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let exports = super::validate_closure_for_run(&mut state, &steps)
        .expect("dead-guarded FUNC body must never infer");
    assert!(exports.is_empty());
}

#[test]
fn block_scoped_let_does_not_leak_through_lowered_walk() {
    // Lowered-walk scoping pin: a `LET` inside a braced block pops with the
    // block frame (mirroring execution), so a later top-level read fails closed.
    // Walking leaves flat without pushing a frame per `Block` leaks the binding
    // and validation wrongly passes.
    let steps = parse_entry(indoc! {r#"
        [bool:true] {
            LET $block_var: STRING = "hi"
        }
        LET $got: STRING = $block_var
    "#});
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("block-scoped LET must not leak past its block");
    assert_eq!(err.key(), diagnostics::KEY_DSL_CHECK_UNDEFINED_VAR);
    assert!(
        format!("{err:#}").contains("undefined variable `$block_var`"),
        "block-scoped LET must report undefined variable, got: {err:#}"
    );
}

#[test]
fn file_dead_guarded_func_skipped_through_lowered_home() {
    // File home dead pin: a dead-guarded broken `FUNC` in an
    // imported file never executes, so `collect_home_lowered` must
    // skip it. Unexported and uncalled, only the `Dead` filter
    // excludes it; indexing it infers the body and fails with
    // `KEY_DSL_CHECK_UNDEFINED_VAR`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            [os:macos, os:windows] FUNC GHOST(): STRING { RETURN $missing }
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS L]
    "#});
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    super::validate_closure_for_run(&mut state, &steps)
        .expect("dead-guarded file FUNC must never infer");
}

#[test]
fn file_dead_block_records_harvest_first_without_home_index() {
    // Synthetic dead-`Block` pin (`lower_blocks` never emits guarded
    // blocks): `collect_home_lowered` records the first def guard-blind
    // through `record_harvest_first_tree` while the live `home_funcs`
    // index skips the dead block. Dropping the record leaves
    // `harvest_first` empty; indexing the dead leaf leaks home.
    let dead = GuardExpr::Predicate(Guard::Attr {
        ns: oxdock_parser::Ns::Bool,
        key: None,
        val: Some("false".to_string()),
    });
    assert!(!oxdock_parser::guard_satisfiable(&dead));
    let mut body = parse_entry(indoc! {r#"
        FUNC GHOST(): STRING { RETURN "hi" }
    "#});
    let lowered = vec![super::closure::LoweredStep::Block {
        body: vec![super::closure::LoweredStep::Leaf(Box::new(body.remove(0)))],
        guard: Some(dead),
        site: super::type_binder::DefSite::new(3, 1),
    }];
    let file = super::import::ClosureFile {
        key: "lib.oxdock".to_string(),
        path: "lib.oxdock".to_string(),
        dir: GuardedPath::new_root_from_str(".").unwrap(),
        steps: Arc::from(Vec::new()),
        exports: oxdock_parser::Exports::default(),
        sites: Vec::new(),
    };
    let fs = MockFs::new();
    let state = create_exec_state(fs);
    let (harvested, homed) =
        super::static_check::collect_home_lowered_for_test(&state, &file, &lowered, "GHOST")
            .expect("synthetic dead block must record without indexing");
    assert!(
        harvested,
        "dead-block first def must record in harvest_first"
    );
    assert!(!homed, "dead-block def must stay out of home_funcs");
}

#[test]
fn file_dead_guarded_func_skipped_through_lowered_site() {
    // File site dead pin: a dead-guarded exported `FUNC` never
    // executes, so `collect_site_lowered` must skip it. Uncalled,
    // its broken body then has no inference pass to fail.
    // Collecting it infers the body and fails with
    // `KEY_DSL_CHECK_UNDEFINED_VAR`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            [os:macos, os:windows] FUNC GHOST(): STRING { RETURN $missing }
            EXPORT [GHOST]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS L]
    "#});
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    super::validate_closure_for_run(&mut state, &steps)
        .expect("dead-guarded exported FUNC must never infer");
}

#[test]
fn file_block_scoped_env_does_not_leak_through_lowered_check() {
    // File check scoping pin: an `ENV` inside a braced block pops
    // with the block frame (mirroring execution), so a later
    // top-level read in the same file fails closed. Walking the
    // file flat without pushing a frame per `Block` leaks the
    // declaration and validation wrongly passes.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            [bool:true] {
                ENV BLOCK_LOCAL=1
            }
            ECHO "{{ env:BLOCK_LOCAL }}"
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS L]
    "#});
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("file block-scoped ENV must not leak past its block");
    assert_eq!(err.key(), diagnostics::KEY_DSL_CHECK_UNDECLARED_ENV);
    assert!(
        format!("{err:#}").contains("undeclared environment variable `env:BLOCK_LOCAL`"),
        "file block-scoped ENV must report undeclared variable, got: {err:#}"
    );
}

#[test]
fn lowered_alias_collect_reports_dead_guarded_duplicate() {
    // Synthetic dead-leaf pin (the parser rejects guarded and
    // block-nested `TYPE`, so no source form reaches this walk): a
    // dead-guarded duplicate still fails closed because the lowered
    // walk counts dead leaves exactly like the raw flat scan.
    // Skipping dead leaves misses the duplicate and the collection
    // wrongly succeeds.
    let dead = GuardExpr::Predicate(Guard::Attr {
        ns: oxdock_parser::Ns::Bool,
        key: None,
        val: Some("false".to_string()),
    });
    assert!(!oxdock_parser::guard_satisfiable(&dead));
    let lowered = vec![
        super::closure::LoweredStep::Leaf(Box::new(oxdock_parser::Step {
            guard: None,
            kind: StepKind::TypeAlias {
                name: "A".to_string(),
                target: "INT".to_string(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 1,
            col: 1,
        })),
        super::closure::LoweredStep::Leaf(Box::new(oxdock_parser::Step {
            guard: Some(dead),
            kind: StepKind::TypeAlias {
                name: "A".to_string(),
                target: "STRING".to_string(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 2,
            col: 1,
        })),
    ];
    let snapshot = super::state::TypeSnapshot::new();
    let err = super::typing::collect_unit_defined_lowered(&lowered, &snapshot)
        .expect_err("dead-guarded duplicate alias must fail closed");
    assert_eq!(err.key(), diagnostics::KEY_DSL_ALIAS_ALREADY_DEFINED);
}

#[test]
fn lowered_alias_collect_sees_block_nested_spelling() {
    // Synthetic block pin (same parser restriction as above): a
    // `TYPE` inside a `Block` body counts because raw steps hold
    // block siblings flat under scope markers. Skipping `Block`
    // bodies drops `B` and the map wrongly holds only `A`.
    let lowered = vec![
        super::closure::LoweredStep::Leaf(Box::new(oxdock_parser::Step {
            guard: None,
            kind: StepKind::TypeAlias {
                name: "A".to_string(),
                target: "INT".to_string(),
            },
            scope_enter: 0,
            scope_exit: 0,
            line: 1,
            col: 1,
        })),
        super::closure::LoweredStep::Block {
            guard: None,
            body: vec![super::closure::LoweredStep::Leaf(Box::new(
                oxdock_parser::Step {
                    guard: None,
                    kind: StepKind::TypeAlias {
                        name: "B".to_string(),
                        target: "STRING".to_string(),
                    },
                    scope_enter: 0,
                    scope_exit: 0,
                    line: 2,
                    col: 1,
                },
            ))],
            site: super::type_binder::DefSite::new(2, 1),
        },
    ];
    let snapshot = super::state::TypeSnapshot::new();
    let defined = super::typing::collect_unit_defined_lowered(&lowered, &snapshot)
        .expect("block-nested spelling must collect");
    assert!(
        defined.aliases.contains_key("A"),
        "top-level spelling must collect"
    );
    assert!(
        defined.aliases.contains_key("B"),
        "block-nested spelling must collect like the flat scan"
    );
}

#[test]
fn file_alias_resolves_in_defining_unit_through_lowered_precompute() {
    // Per-unit precompute pin: entry and lib define `A` with
    // different targets, and the lib func body resolves the lib's
    // own `STRING`, not the entry's `INT`. Serving every unit the
    // entry map mistypes `"s"` and fails the closure.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            TYPE A = STRING
            FUNC F(): A {
                LET $x: A = "s"
                RETURN $x
            }
            EXPORT [TYPE A, FUNC F]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        TYPE A = INT
        IMPORT ["lib.oxdock" AS L]
        LET $v: STRING = "x"
    "#});
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    super::validate_closure_for_run(&mut state, &steps)
        .expect("file alias must resolve in its defining unit");
}

#[test]
fn lowered_func_gate_counts_dead_guarded_harvest() {
    // Dead-guard gate parity pin: a dead-guarded exported `FUNC`
    // still satisfies the harvest gate (raw steps hold guarded
    // leaves flat, so the runtime raw scan counts it too), while
    // the live-leaves walk skips registration. Uncalled, its broken
    // body never infers. Dropping dead leaves from the precomputed
    // func set fails the gate with
    // `KEY_DSL_IMPORT_UNKNOWN_MEMBER`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            [os:macos, os:windows] FUNC GHOST(): STRING { RETURN $missing }
            EXPORT [GHOST]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [FUNC GHOST FROM "lib.oxdock"]
    "#});
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    super::validate_closure_for_run(&mut state, &steps)
        .expect("dead-guarded exported harvest must pass the gate");
}

#[test]
fn lowered_func_gate_sees_block_nested_def() {
    // Synthetic block pin (the parser rejects exports of
    // block-nested `FUNC`s, so no source form reaches this walk): a
    // `FUNC` inside a `Block` body counts because raw steps hold
    // block siblings flat under scope markers. Skipping `Block`
    // bodies drops `NESTED` and a harvest gate would fail closed.
    let lowered = vec![super::closure::LoweredStep::Block {
        guard: None,
        body: vec![super::closure::LoweredStep::Leaf(Box::new(
            oxdock_parser::Step {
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
                line: 2,
                col: 1,
            },
        ))],
        site: super::type_binder::DefSite::new(2, 1),
    }];
    let snapshot = super::state::TypeSnapshot::new();
    let defined = super::typing::collect_unit_defined_lowered(&lowered, &snapshot)
        .expect("block-nested func must collect");
    assert!(
        defined.funcs.contains("NESTED"),
        "block-nested func must count like the flat scan"
    );
}

#[test]
fn lowered_func_gate_reports_missing_export_first() {
    // Gate-order pin through the struct input: a harvested name
    // neither defined nor exported reports the export fault on the
    // static path, exactly like runtime. Checking defined first
    // would report `KEY_DSL_IMPORT_UNKNOWN_MEMBER` instead.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            FUNC FOO(): STRING { RETURN "hi" }
            EXPORT [FOO]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [FUNC NOPE FROM "lib.oxdock"]
    "#});
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("unexported harvest must fail closed");
    assert_eq!(err.key(), diagnostics::KEY_DSL_IMPORT_MISSING_EXPORT);
}

#[test]
fn deeply_nested_blocks_trip_static_depth_through_lowered_walk() {
    // Lowered-walk depth pin: each nested `Block` recurses one level deeper,
    // so a chain past `MAX_STATIC_DEPTH` fails closed instead of recursing
    // unbounded. Without the increment the same chain walks clean and
    // validation wrongly passes.
    let mut script = String::new();
    for _ in 0..80 {
        script.push_str("[bool:true] {\n");
    }
    script.push_str("LET $deep: STRING = \"hi\"\n");
    for _ in 0..80 {
        script.push_str("}\n");
    }
    let steps = parse_entry(&script);
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.push_var_scope();
    let err = super::validate_closure_for_run(&mut state, &steps)
        .expect_err("80-deep block nesting must trip the depth guard");
    assert_eq!(err.key(), diagnostics::KEY_DSL_CHECK_DEPTH_SCOPE);
    assert!(
        format!("{err:#}").contains("static analysis depth exceeded"),
        "deep nesting must report depth exceeded, got: {err:#}"
    );
}

#[test]
fn conditional_terminal_block_continues_and_pops_lowered_walk() {
    // Lowered-walk termination pin over a synthetic conditional-guarded
    // `Block` (which the parser never emits: `lower_blocks` leaves guards
    // on the inner leaves). The block terminates via `EXIT` yet the outer
    // walk must continue past it with the block frame popped, so the
    // trailing read of the block-local binding fails closed. Ending the
    // walk on any terminal block (or returning before the pops) leaks the
    // frame and validation wrongly passes.
    let gate = Guard::Attr {
        ns: oxdock_parser::Ns::Env,
        key: Some("GATE".into()),
        val: None,
    };
    let mut body = parse_entry(indoc! {r#"
        LET $leaked: STRING = "hi"
        EXIT 3
    "#});
    let mut trailing = parse_entry(indoc! {r#"
        LET $got: STRING = $leaked
    "#});
    let mut prelude = parse_entry(indoc! {r#"
        ENV GATE=1
    "#});
    let first = super::closure::LoweredStep::Leaf(Box::new(body.remove(0)));
    let second = super::closure::LoweredStep::Leaf(Box::new(body.remove(0)));
    let nodes = vec![first, second];
    let trailing_step = trailing.remove(0);
    let lowered = vec![
        super::closure::LoweredStep::Leaf(Box::new(prelude.remove(0))),
        super::closure::LoweredStep::Block {
            body: nodes,
            guard: Some(gate.into()),
            site: super::type_binder::DefSite::new(10, 1),
        },
        super::closure::LoweredStep::Leaf(Box::new(trailing_step)),
    ];
    let fs = MockFs::new();
    let state = create_exec_state(fs);
    let err = super::static_check::check_top_level_lowered_for_test(&state, &lowered)
        .expect_err("conditional terminal block must not end the outer walk");
    assert_eq!(err.key(), diagnostics::KEY_DSL_CHECK_UNDEFINED_VAR);
    assert!(
        format!("{err:#}").contains("undefined variable `$leaked`"),
        "leaked binding must report undefined variable, got: {err:#}"
    );
}

#[test]
fn block_guard_env_diagnostic_points_at_block() {
    // Lowered-walk attribution pin: an `env:` name in a `Block` guard reads
    // through a probe stamped with the block's own line/col, so the
    // diagnostic names the block's position instead of the bare walk origin.
    let gate = Guard::Attr {
        ns: oxdock_parser::Ns::Env,
        key: Some("NEVER_DECLARED_ANYWHERE".into()),
        val: None,
    };
    let mut body = parse_entry(indoc! {r#"
        LET $x: STRING = "hi"
    "#});
    let lowered = vec![super::closure::LoweredStep::Block {
        body: vec![super::closure::LoweredStep::Leaf(Box::new(body.remove(0)))],
        guard: Some(gate.into()),
        site: super::type_binder::DefSite::new(99, 7),
    }];
    let fs = MockFs::new();
    let state = create_exec_state(fs);
    let err = super::static_check::check_top_level_lowered_for_test(&state, &lowered)
        .expect_err("undeclared block-guard env must fail");
    assert_eq!(err.key(), diagnostics::KEY_DSL_CHECK_UNDECLARED_ENV);
    assert!(
        format!("{err:#}").contains("line 99"),
        "block-guard diagnostic must name the block line, got: {err:#}"
    );
}

#[test]
fn branch_scoped_env_does_not_leak() {
    // Adversarial: a declaration inside an IF arm never reaches code
    // after the branch (fork and discard, mirroring execution).
    let steps = crate::parse_script(indoc! {r#"
        LET $c: BOOL = true
        IF $c {
            ENV ARM_LOCAL=1
        }
        ECHO "{{ env:ARM_LOCAL }}"
    "#})
    .expect("parses");
    let err = run_expect_err(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
    );
    let msg = format!("{err:#}");
    assert!(
        msg.contains("undeclared environment variable `env:ARM_LOCAL`"),
        "{msg}"
    );
}

#[test]
fn math_env_read_without_declaration_fails() {
    // Adversarial: `env:` inside arithmetic gates like any other read.
    let steps = crate::parse_script(indoc! {r#"
        LET $n: INT = env:ARITH_TOKEN + 1
    "#})
    .expect("parses");
    let err = run_expect_err(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
    );
    let msg = format!("{err:#}");
    assert!(
        msg.contains("undeclared environment variable `env:ARITH_TOKEN`"),
        "{msg}"
    );
}

#[test]
fn padded_env_template_resolves_trimmed() {
    // `{{ env: NAME }}` with inner padding resolves the trimmed name:
    // exactly what the static gate admitted, so expansion and checking
    // can never disagree on the spelling.
    let _host = TestEnvGuard::set("PADDED_TOKEN", "padded-ok");
    let temp = run_seeded_case(indoc! {r#"
        INHERIT_ENV [PADDED_TOKEN]
        WRITE padded.txt "{{ env: PADDED_TOKEN }}"
    "#});
    assert_eq!(read_case_file(&temp, "padded.txt"), "padded-ok");
}

#[test]
fn declared_but_absent_env_reads_empty() {
    // The CI shape: a declared name the host did not bridge reads as
    // empty, with no empty-value bridging required. Covers template
    // and expression spellings in one script.
    let steps = parse_entry(indoc! {r#"
        INHERIT_ENV [OXDOCK_TEST_ABSENT_TOKEN]
        LET $t: STRING = "{{ env:OXDOCK_TEST_ABSENT_TOKEN }}"
        LET $e: STRING = env:OXDOCK_TEST_ABSENT_TOKEN
    "#});
    let mut io = ExecIo::new();
    io.remove_inherit_env("OXDOCK_TEST_ABSENT_TOKEN");
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        io,
    )
    .expect("declared-but-absent reads empty");
    assert_eq!(bindings.get("t").and_then(|v| v.as_str()), Some(""));
    assert_eq!(bindings.get("e").and_then(|v| v.as_str()), Some(""));
}

#[test]
fn file_import_body_let_does_not_leak() {
    // Mirror image: LET in an imported body is scope-isolated, so the
    // entry cannot see it (static closure rejects the reference).
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "setup.oxdock",
        indoc! {r#"
            LET $inner: STRING = "x"
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["setup.oxdock" AS SETUP]
        LET $v: STRING = $inner
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(format!("{err:#}").contains("undefined variable"), "{err:#}");
}

#[test]
fn file_import_body_workdir_does_not_leak() {
    // Same boundary for cwd (`state.rs::push_scope` snapshots it):
    // the entry's RUN executes in the entry dir, not the lib's.
    // Array-form RUN records to `argv_runs`, not `runs`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "setup.oxdock",
        indoc! {r#"
                LET $d: STRING = "sub"
                MKDIR {{ $d }}
                WORKDIR {{ $d }}
            "#},
    );
    seed_lib(
        &fs,
        "sub/keep.txt",
        indoc! {r#"
            seeded
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["setup.oxdock" AS SETUP]
        RUN ["echo", "hi"]
    "#});
    let mock = MockProcessManager::default();
    run_steps_with_manager(Box::new(fs), &steps, mock.clone(), ExecIo::new()).expect("import runs");
    let runs = mock.recorded_argv_runs();
    assert_eq!(runs.len(), 1);
    assert!(
        !runs[0].cwd.ends_with("sub"),
        "RUN cwd stays in entry dir: {:?}",
        runs[0].cwd
    );
}

#[test]
fn file_import_unexported_fn_invisible_to_full_import() {
    // Unexported means private: LIB::SECRET is opaque at parse
    // (`resolve.rs`: file aliases resolve at runtime), uncollected by
    // the closure, and unknown at runtime. Like any misspelled
    // `ALIAS::` call, it fails when reached; the exported sibling is
    // unaffected.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC SHOWN($x: STRING): STRING {
                 RETURN $x
                }
                FUNC SECRET($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT SHOWN
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        LET $s: STRING = LIB::SHOWN("ok")
        LET $t: STRING = LIB::SECRET("x")
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(format!("{err:#}").contains("unknown function"), "{err:#}");
}

#[test]
fn file_import_harvest_undefined_unexported_reports_export_gate() {
    // A harvested name that is neither defined nor exported reports the
    // export gate from every stage: `gate_harvested_name` checks export
    // first, so static and runtime fail identically instead of each
    // stage naming a different fault.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC SHOWN($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT SHOWN
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [MISSING FROM "lib.oxdock"]
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(format!("{err:#}").contains("does not export"), "{err:#}");
}

#[test]
fn file_import_harvest_unexported_fails_upfront() {
    // Harvesting a defined-but-unexported name is a closure error with
    // its own message, distinct from a missing function.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC SHOWN($x: STRING): STRING {
                 RETURN $x
                }
                FUNC SECRET($x: STRING): STRING {
                 RETURN $x
                }
                WRITE side.txt "effect"
                EXPORT SHOWN
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        WRITE marker.txt side-effect
        IMPORT [SECRET FROM "lib.oxdock"]
    "#});
    let err = run_steps_with_manager_with_modules_and_entry(
        Box::new(fs.clone()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
        Vec::new(),
        None,
    )
    .map(|_| ())
    .unwrap_err();
    assert!(format!("{err:#}").contains("does not export"), "{err:#}");
    assert!(!fs.snapshot().keys().any(|k| k.ends_with("marker.txt")));
    assert!(!fs.snapshot().keys().any(|k| k.ends_with("side.txt")));
}

#[test]
fn file_import_no_exports_body_still_runs() {
    // A file exporting nothing is still a valid import: the body runs
    // and its RETURN binds, but no FUNC crosses the boundary.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            RETURN "lib-value"
        "#},
    );
    let steps = parse_entry("LET $r: STRING = IMPORT [\"lib.oxdock\" AS LIB]\n");
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("exportless import runs its body");
    assert_eq!(
        bindings.get("r").and_then(|v| v.as_str()),
        Some("lib-value")
    );
}

#[test]
fn file_import_state_shared_across_aliases() {
    // One module, one global state: two aliases are views onto the
    // same initialized store. The second import skips execution
    // (init runs once) and observes the first import's mutations.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "counter.oxdock",
        indoc! {r#"
            LET $n: INT = 0
            FUNC INCR(): INT {
                $n = $n + 1
                RETURN $n
            }
            EXPORT INCR
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["counter.oxdock" AS A]
        IMPORT ["counter.oxdock" AS B]
        LET $a: INT = A::INCR()
        LET $b: INT = B::INCR()
        LET $c: INT = A::INCR()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("shared module state across aliases");
    assert_eq!(bindings.get("a").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(bindings.get("b").and_then(|v| v.as_i64()), Some(2));
    assert_eq!(bindings.get("c").and_then(|v| v.as_i64()), Some(3));
}

#[test]
fn is_main_distinguishes_entry_from_module() {
    // A library doubling as a runnable demo guards the demo with
    // `IF IS_MAIN()`: entry top level sees true, module init and
    // module-owned functions see false.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            IMPORT [STD]
            LET $init_was_main: BOOL = IS_MAIN()
            FUNC WHOAMI(): BOOL {
                RETURN IS_MAIN()
            }
            FUNC WAS_INIT_MAIN(): BOOL {
                RETURN $init_was_main
            }
            EXPORT WHOAMI
            EXPORT WAS_INIT_MAIN
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        IMPORT ["lib.oxdock" AS LIB]
        LET $top: BOOL = IS_MAIN()
        LET $from_mod: BOOL = LIB::WHOAMI()
        LET $init_flag: BOOL = LIB::WAS_INIT_MAIN()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("IS_MAIN distinguishes entry from module");
    assert_eq!(bindings.get("top").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(
        bindings.get("from_mod").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        bindings.get("init_flag").and_then(|v| v.as_bool()),
        Some(false)
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "current_exe is an unsupported isolation operation under Miri"
)]
fn interpreter_reports_running_binary() {
    // The running binary resolves to a non-empty path: scripts use it
    // to reinvoke the interpreter on another script.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        LET $exe: STRING = INTERPRETER()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("INTERPRETER resolves the running binary");
    let exe = bindings
        .get("exe")
        .and_then(|v| v.as_str())
        .expect("INTERPRETER binds a string");
    assert!(!exe.is_empty(), "interpreter path is non-empty");
}

#[test]
fn file_import_state_shared_through_nested_imports() {
    // A nested import initializes the same shared module: the entry's
    // view of the helper sees mutations made through the lib's view.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "state.oxdock",
        indoc! {r#"
            LET $n: INT = 0
            FUNC BUMP(): INT {
                $n = $n + 10
                RETURN $n
            }
            EXPORT BUMP
        "#},
    );
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            IMPORT ["state.oxdock" AS S]
            FUNC GO(): INT {
                RETURN S::BUMP()
            }
            EXPORT GO
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS LIB]
        IMPORT ["state.oxdock" AS S]
        LET $a: INT = LIB::GO()
        LET $b: INT = S::BUMP()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("nested import shares module state");
    assert_eq!(bindings.get("a").and_then(|v| v.as_i64()), Some(10));
    assert_eq!(bindings.get("b").and_then(|v| v.as_i64()), Some(20));
}

#[test]
fn file_import_harvest_stateful_fails_upfront() {
    // Harvests never execute the file body, so there is no initialized
    // store for a state-touching function to read: reject before any
    // step runs, naming the full import as the fix.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            LET $n: INT = 0
            FUNC PURE($x: STRING): STRING {
             RETURN $x
            }
            FUNC STATEFUL(): INT {
             $n = $n + 1
             RETURN $n
            }
            EXPORT [PURE, STATEFUL]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        WRITE marker.txt side-effect
        IMPORT [STATEFUL FROM "lib.oxdock"]
    "#});
    let err = run_expect_err(Box::new(fs.clone()), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("cannot harvest stateful function"),
        "{err:#}"
    );
    assert!(!fs.snapshot().keys().any(|k| k.ends_with("marker.txt")));
}

#[test]
fn file_import_harvest_stateless_still_works() {
    // The gate is precise: harvesting a pure function from a module
    // that also holds state succeeds; only state-touching harvests fail.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            LET $n: INT = 0
            FUNC PURE($x: STRING): STRING {
             RETURN $x
            }
            FUNC STATEFUL(): INT {
             $n = $n + 1
             RETURN $n
            }
            EXPORT [PURE, STATEFUL]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [PURE FROM "lib.oxdock"]
        LET $v: STRING = PURE("ok")
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("stateless harvest works");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("ok"));
}

#[test]
fn file_import_transitive_syntax_error_fails_before_any_step() {
    // A imports B, B imports C, C does not parse: expansion loads the
    // whole closure before the first step, so nothing runs. The marker
    // the entry would write first is absent from the snapshot.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "c.oxdock",
        indoc! {r#"
            FUNC BROKEN( {
             RETURN 1
            }
            EXPORT BROKEN
        "#},
    );
    seed_lib(
        &fs,
        "b.oxdock",
        indoc! {r#"
            IMPORT ["c.oxdock" AS C]
            FUNC MID(): ANY {
             RETURN C::BROKEN()
            }
            EXPORT MID
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        WRITE marker.txt side-effect
        IMPORT ["b.oxdock" AS B]
        LET $v: INT = B::MID()
    "#});
    let err = run_expect_err(Box::new(fs.clone()), &steps, MockProcessManager::default());
    assert!(format!("{err:#}").contains("failed to parse"), "{err:#}");
    assert!(!fs.snapshot().keys().any(|k| k.ends_with("marker.txt")));
}

#[test]
fn file_import_module_paths_follow_caller_workdir() {
    // Hard isolation (#322): the store is single and shared (the
    // counter increments across aliases), while relative paths
    // resolve against the callee snapshot jail, never the caller
    // workdir. Both calls read the snapshot root file even after the
    // caller moves.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
            LET $n: INT = 0
            FUNC FETCH(): STRING {
             $n = $n + 1
             LET $out: STRING = READ "probe.txt"
             RETURN $out
            }
            FUNC COUNT(): INT {
             RETURN $n
            }
            EXPORT [FETCH, COUNT]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS A]
        IMPORT ["lib.oxdock" AS B]
        WRITE probe.txt "root"
        MKDIR sub
        WRITE sub/probe.txt "nested"
        LET $r1: STRING = A::FETCH()
        WORKDIR sub
        LET $r2: STRING = B::FETCH()
        LET $total: INT = A::COUNT()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("shared store with isolated paths");
    assert_eq!(bindings.get("r1").and_then(|v| v.as_str()), Some("root"));
    assert_eq!(
        bindings.get("r2").and_then(|v| v.as_str()),
        Some("root"),
        "callee stays in the snapshot jail after the caller moves"
    );
    assert_eq!(bindings.get("total").and_then(|v| v.as_i64()), Some(2));
}

#[test]
fn file_import_module_paths_resolve_ambiently() {
    // Hard isolation (#322): relative paths resolve against the
    // callee snapshot jail, never the caller workdir. The module init
    // writes next to the entry (import time cwd), and a later call
    // reads the snapshot root even after the caller moves. The
    // caller directory file is never touched.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "sub/data.txt",
        indoc! {r#"
            module-data
        "#},
    );
    seed_lib(
        &fs,
        "sub/lib.oxdock",
        indoc! {r#"
            WRITE out.txt "from-lib"
            FUNC READIT(): STRING {
             LET $c: STRING = READ "shared.txt"
             RETURN $c
            }
            EXPORT READIT
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["sub/lib.oxdock" AS LIB]
        WRITE shared.txt "snapshot-data"
        MKDIR other
        WORKDIR other
        LET $v: STRING = LIB::READIT()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs.clone()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("module paths resolve against the callee jail");
    // Call-time read hit the snapshot root, not the caller directory.
    assert_eq!(
        bindings.get("v").and_then(|v| v.as_str()),
        Some("snapshot-data")
    );
    // Init-time write landed next to the entry, not the module.
    let snap = fs.snapshot();
    assert!(
        snap.keys().any(|k| k == "out.txt"),
        "lib wrote next to the entry: {:?}",
        snap.keys().collect::<Vec<_>>()
    );
    assert!(
        !snap.keys().any(|k| k == "sub/out.txt"),
        "nothing leaked into the module dir: {:?}",
        snap.keys().collect::<Vec<_>>()
    );
}

#[test]
fn file_import_module_run_uses_caller_cwd() {
    // Hard isolation (#322): child processes spawned by module-owned
    // code start in the snapshot jail, never the caller workdir. A
    // callee needing the caller directory takes it as a path arg.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "sub/tool.oxdock",
        indoc! {r#"
            FUNC RUNIT(): STRING {
             RUN ["echo", "hi"]
             RETURN "done"
            }
            EXPORT RUNIT
        "#},
    );
    seed_lib(&fs, "other/keep.txt", "seeded\n");
    let steps = parse_entry(indoc! {r#"
        IMPORT ["sub/tool.oxdock" AS LIB]
        MKDIR other
        WORKDIR other
        LET $r: STRING = LIB::RUNIT()
    "#});
    let mock = MockProcessManager::default();
    let (_, _, bindings) =
        run_steps_with_manager(Box::new(fs), &steps, mock.clone(), ExecIo::new())
            .expect("module RUN uses the callee jail");
    assert_eq!(bindings.get("r").and_then(|v| v.as_str()), Some("done"));
    let runs = mock.recorded_argv_runs();
    assert_eq!(runs.len(), 1);
    assert!(
        !runs[0].cwd.ends_with("other"),
        "module RUN cwd must not be the caller cwd: {:?}",
        runs[0].cwd
    );
}

#[test]
fn file_import_module_workspace_local_matches_main() {
    // WORKSPACE means the same in every file: after WORKSPACE LOCAL,
    // relative writes in the module land in the local root exactly
    // like entry code.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "sub/tool.oxfile",
        indoc! {r#"
            FUNC MARK(): STRING {
             WORKSPACE LOCAL
             WRITE "module-marker.txt" "from-module"
             RETURN "done"
            }
            EXPORT MARK
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["sub/tool.oxfile" AS LIB]
        WORKSPACE LOCAL
        WRITE "main-marker.txt" "from-main"
        LET $r: STRING = LIB::MARK()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs.clone()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("import runs");
    assert_eq!(bindings.get("r").and_then(|v| v.as_str()), Some("done"));
    let snap = fs.snapshot();
    let keys: Vec<&String> = snap.keys().collect();
    assert!(
        snap.contains_key("main-marker.txt"),
        "main write lands in local root: {keys:?}"
    );
    assert!(
        snap.contains_key("module-marker.txt"),
        "module WORKSPACE LOCAL write lands in the same local root: {keys:?}"
    );
    assert!(
        !snap.contains_key("sub/module-marker.txt"),
        "nothing leaks into the module dir: {keys:?}"
    );
}

#[test]
fn file_import_module_call_restores_workspace_selection() {
    // Scope save/restore round-trips WorkspaceSelection: a module
    // function that switches workspace must not leak its selection
    // into the caller after the call returns.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "sub/tool.oxfile",
        indoc! {r#"
            FUNC SWITCHER(): STRING {
             WORKSPACE SNAPSHOT
             RETURN "done"
            }
            EXPORT SWITCHER
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["sub/tool.oxfile" AS LIB]
        WORKSPACE LOCAL
        LET $r: STRING = LIB::SWITCHER()
    "#});
    let (_, fs, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("import runs");
    assert_eq!(bindings.get("r").and_then(|v| v.as_str()), Some("done"));
    assert_eq!(
        fs.selection(),
        oxdock_fs::WorkspaceSelection::Local,
        "module WORKSPACE switch must not leak into the caller"
    );
}

#[test]
fn engine_run_script_file_on_resolves_sibling_imports() {
    // The file-aware entry resolves relative IMPORTs against the
    // entry file's directory (like the CLI running a script file);
    // the text-only entry point resolves against the workspace
    // root instead, so the same sibling import fails there.
    let script = indoc! {r#"
        IMPORT ["./lanes.oxfile" AS LANES]
        LET $m: STRING = LANES::MARK()
    "#};
    let lanes = indoc! {r#"
        FUNC MARK(): STRING {
         RETURN "from-lanes"
        }
        EXPORT MARK
    "#};
    let fs = MockFs::new();
    seed_lib(&fs, "scripts/lanes.oxfile", lanes);
    let entry = fs.root().join("scripts/main.oxfile").expect("join entry");
    let out = Engine::<MockProcessManager>::new_custom()
        .run_script_file_on(Box::new(fs), &entry, script, MockProcessManager::default())
        .expect("file-aware run resolves the sibling import");
    assert_eq!(
        out.bindings.get("m").and_then(|v| v.as_str()),
        Some("from-lanes")
    );
    let fs = MockFs::new();
    seed_lib(&fs, "scripts/lanes.oxfile", lanes);
    let err = Engine::<MockProcessManager>::new_custom()
        .run_script_on(Box::new(fs), script, MockProcessManager::default())
        .expect_err("text-only run resolves against the root");
    assert!(
        format!("{err:#}").contains("not found"),
        "names the unresolvable import: {err:#}"
    );
}

/// Every inline `oxdock` step in the CI workflows must pass the real
/// static gate: CI runs these blocks with the branch engine, so an
/// undeclared env read fails the run instead of the PR that added it.
/// Only declarations matter here, never values, so no env is bridged.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository checkout layout; needs real host tempdirs"
)]
fn workflow_inline_scripts_pass_static_gate() {
    let manifest_dir = std::env::var(oxdock_fs::env::cargo::MANIFEST_DIR).expect("manifest dir");
    let repo = to_forward_slashes(&manifest_dir)
        .strip_suffix("crates/oxdock-core")
        .expect("test must live under crates/oxdock-core")
        .trim_end_matches('/')
        .to_string();
    let repo_root = GuardedPath::new_root_from_str(&repo).expect("repo root");
    let repo_fs =
        oxdock_fs::PathResolver::new_guarded(repo_root.clone(), repo_root.clone()).expect("fs");
    for workflow in ["rust-checks.yml", "miri-nightly.yml"] {
        let workflow_path = repo_fs
            .root()
            .join(".github/workflows")
            .and_then(|dir| dir.join(workflow))
            .expect("workflow path");
        let text = repo_fs.read_to_string(&workflow_path).expect("workflow");
        let mut blocks: Vec<(String, String)> = Vec::new();
        let mut name = "<unnamed>".to_string();
        let mut shell_oxdock = false;
        let mut lines = text.lines().peekable();
        while let Some(line) = lines.next() {
            let trimmed = line.trim_start();
            let indent = line.len() - trimmed.len();
            if indent == 6 && trimmed.starts_with("- name:") {
                name = trimmed["- name:".len()..].trim().to_string();
                shell_oxdock = false;
                continue;
            }
            if indent == 8 && trimmed.starts_with("shell:") {
                shell_oxdock = trimmed["shell:".len()..].trim().starts_with("oxdock");
                continue;
            }
            if indent == 8 && trimmed.starts_with("run:") && shell_oxdock {
                assert_eq!(
                    trimmed["run:".len()..].trim(),
                    "|",
                    "non-literal run in {name}"
                );
                let mut body = Vec::new();
                while let Some(next) = lines.peek() {
                    if next.trim().is_empty() {
                        body.push(String::new());
                        lines.next();
                    } else if next.len() - next.trim_start().len() >= 10 {
                        body.push(next[10..].to_string());
                        lines.next();
                    } else {
                        break;
                    }
                }
                blocks.push((format!("{workflow}::{name}"), body.join("\n")));
            }
        }
        assert!(
            !blocks.is_empty() || workflow == "miri-nightly.yml",
            "no blocks in {workflow}"
        );
        if blocks.is_empty() {
            // miri-nightly runs file scripts (gha-miri-*.oxfile) via the
            // CLI instead of inline oxdock blocks: those files carry
            // their own conformance tests plus local runs, so there is
            // nothing inline left for this gate to check.
            continue;
        }
        for (label, body) in &blocks {
            // GitHub expressions are interpolated before the engine
            // runs; stand in a dummy value so parsing sees the shape.
            let mut script = body.clone();
            while let Some(start) = script.find("${{") {
                let end = script[start..].find("}}").expect("balanced");
                script.replace_range(start..start + end + 2, "x");
            }
            let steps = match crate::parse_script(&script) {
                Ok(steps) => steps,
                Err(err) => panic!("{label} failed to parse: {err:#}"),
            };
            let root = repo_root.clone();
            let fs = oxdock_fs::PathResolver::new_guarded(root.clone(), root.clone()).expect("fs");
            let mut state: ExecState<MockProcessManager> = ExecState {
                fs: Box::new(fs),
                cargo_scratch: oxdock_fs::reserve_cargo_scratch().unwrap(),
                seed: Arc::new(HashMap::new()),
                cwd: root.clone(),
                envs: Arc::new(HashMap::new()),
                bg_children: Vec::new(),
                scope_stack: Vec::new(),
                scope_marks: Vec::new(),
                active_scopes: std::collections::HashMap::new(),
                isolated_stack: Vec::new(),
                io: ExecIo::new(),
                assert_windows: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
                assert_windows_stderr: Arc::new(std::sync::Mutex::new(
                    std::collections::HashMap::new(),
                )),
                exact_stdout: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
                var_scopes: Vec::new(),
                const_scopes: Vec::new(),
                cancel_token: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                cancel_hub: Arc::new(oxdock_process::CancelHub::new()),
                active_process: Arc::new(std::sync::Mutex::new(None)),
                named_tasks: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
                next_task_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
                live_tasks: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                inside_async: false,
                keeper_expiry: None,
                cancellable: false,
                reap_floor: None,
                functions: super::native::FunctionRegistry::with_builtins(),
                entry_file: None,
                import_stack: Vec::new(),
                closure: std::sync::Arc::default(),
                executed_import_sites: std::collections::HashMap::new(),
                call_site_frames: Vec::new(),
                scope_site_frames: Vec::new(),
                init_scope_depths: Vec::new(),
                func_floors: Vec::new(),
                modules: std::collections::HashMap::from([(
                    super::import::ENTRY_UNIT.to_string(),
                    super::state::ModuleRecord::entry_record(
                        std::collections::HashMap::new(),
                        root.clone(),
                    ),
                )]),
                module_stack: Vec::new(),
                module_table: super::native::std_module_table(),
                type_env: super::state::TypeSnapshot::new(),
                module_states: std::collections::HashMap::new(),
                call_depth: 0,
                init_inherit_stack: Vec::new(),
                task_id: 0,
                push_manifest: Vec::new(),
                _marker: std::marker::PhantomData,
            };
            state.push_var_scope();
            let aliases =
                super::typing::collect_type_aliases(&steps, &state.type_env).expect("aliases");
            state.set_raw_aliases_for_unit(super::import::ENTRY_UNIT, aliases);
            state.validate_function_type_tags().expect("tags");
            let built = super::closure::ClosureBuilder::build(&mut state, &steps).expect("closure");
            super::static_check::validate_script_closure(
                &built.files,
                &built.blocks,
                &built.directives,
                &built.conservative,
                &mut state,
            )
            .unwrap_or_else(|err| panic!("{label} static gate: {err:#}"));
        }
    }
}

#[test]
fn entry_guarded_top_level_let_requires_guarded_read() {
    // Hard isolation (#322): entry top-level bindings never enter a
    // `FUNC` body, guarded or not. The read fails as undefined, not
    // as a coverage diagnostic.
    let steps = parse_entry(indoc! {r#"
        [os:macos] LET $target: STRING = "mac"
        FUNC READ_IT(): STRING {
            RETURN $target
        }
    "#});
    let err = run_expect_err(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
    );
    assert!(
        format!("{err:#}").contains("undefined variable"),
        "entry let must not leak into FUNC, got: {err:#}"
    );
}

#[test]
fn entry_disjoint_guarded_lets_accumulate_per_platform() {
    // Hard isolation (#322): disjoint guarded entry bindings also
    // stay outside `FUNC` bodies. The callee takes what it needs as
    // an argument, so this proves the explicit-argument path
    // validates without any outer leakage.
    let steps = parse_entry(indoc! {r#"
        [os:macos] LET $x: INT = 1
        [os:linux] LET $x: INT = 2
        FUNC READ_MAC($x: INT): INT {
            [os:macos] RETURN $x
            RETURN 0
        }
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(MockFs::new()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("explicit argument must validate");
    let _ = bindings;
}

#[test]
fn template_bare_call_fails_statically() {
    // Directive 2: `{{ BARE_FUNC() }}` resolves the callee, not just
    // nested args. Parse-time qualification already rejects unknown
    // bare heads, so this pins the parse gate; the static gate mirrors
    // it for any shape that reaches validation.
    let err = crate::parse_script(indoc! {r#"
        LET $x: STRING = "v"
        FUNC T(): STRING {
            RETURN "{{ BARE_FUNC() }}"
        }
    "#})
    .expect_err("bare template call must fail");
    assert!(
        format!("{err:#}").contains("BARE_FUNC"),
        "bare template call must name culprit, got: {err:#}"
    );
}

#[test]
fn template_qualified_typo_fails_statically() {
    // Directive 2: `{{ ALIAS::TYPO($x) }}` validates the callee through
    // `resolve_call`, so the closure pass names the culprit before
    // runtime expansion. The template argument arrives as an explicit
    // `FUNC` param, never through outer scope (#322).
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS CB]
        LET $x: STRING = "v"
        FUNC T($x: STRING): STRING {
            RETURN "{{ CB::TYPO($x) }}"
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}")
            .contains("placeholder function 'CB::TYPO': no function 'TYPO' under file alias 'CB'"),
        "template typo must fail, got: {err:#}"
    );
}

#[test]
fn sibling_alias_does_not_leak_across_files() {
    // Directive 4: per-unit alias scopes keep sibling modules from
    // cross-resolving. Entry imports `a` as LIBA; `b` imports `c` as
    // LIBB. Entry calling `LIBB::BAR` must fail even though the
    // function exists globally. Parse-time scoping already rejects the
    // unknown module here; the static per-unit gate mirrors it for any
    // shape that reaches validation.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "foo"
                }
                EXPORT FOO
            "#},
    );
    seed_lib(
        &fs,
        "c.oxdock",
        indoc! {r#"
                FUNC BAR(): STRING {
                 RETURN "bar"
                }
                EXPORT BAR
            "#},
    );
    seed_lib(
        &fs,
        "b.oxdock",
        indoc! {r#"
                IMPORT ["c.oxdock" AS LIBB]
                FUNC USE_IT(): STRING {
                 RETURN LIBB::BAR()
                }
                EXPORT USE_IT
            "#},
    );
    let err = crate::parse_script(indoc! {r#"
        IMPORT ["a.oxdock" AS LIBA]
        IMPORT ["b.oxdock" AS B]
        FUNC T(): STRING {
         RETURN LIBB::BAR()
        }
    "#})
    .expect_err("sibling alias must not leak");
    assert!(
        format!("{err:#}").contains("LIBB"),
        "sibling alias must name culprit, got: {err:#}"
    );
}

#[test]
fn template_rejects_script_and_stateful_callees_with_pure_arity() {
    // Pure-table gate: genuinely unknown `SCRIPT::FOO` and `STD::TYPO`
    // keep the unknown-function diagnostic, while the known script
    // `CB::F` names itself as a script function; `STD::LEN()` fails
    // arity and `STD::LEN(123)` fails type.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    for (body, needle) in [
        (
            "{{ SCRIPT::FOO() }}",
            "unknown placeholder function `SCRIPT::FOO`",
        ),
        (
            "{{ CB::F($x) }}",
            "placeholder function 'CB::F' is a script function",
        ),
        (
            "{{ STD::TYPO() }}",
            "unknown placeholder function `STD::TYPO`",
        ),
        ("{{ STD::LEN() }}", "expects 1 argument"),
    ] {
        // Explicit param carries the template argument (#322): no
        // outer scope leaks into the body.
        let steps = parse_entry(&format!(
            "IMPORT [\"lib.oxdock\" AS CB]\nLET $x: STRING = \"v\"\nFUNC T($x: STRING): STRING {{\n RETURN \"{body}\"\n}}\n"
        ));
        let err = run_expect_err(Box::new(fs.clone()), &steps, MockProcessManager::default());
        assert!(
            format!("{err:#}").contains(needle),
            "template `{body}` must fail with `{needle}`, got: {err:#}"
        );
    }
}

#[test]
fn template_sibling_alias_does_not_leak_script_hint() {
    // Sibling-leakage gate for templates: entry imports `a` AS LIBA
    // while `b` imports `c` AS LIBB. Parse leaves qualified heads
    // opaque, so `{{ LIBB::BAR() }}` reaches the static gate, which
    // must fail it as unknown (the entry never imports LIBB) instead
    // of naming a sibling module's function with a LET hint.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "foo"
                }
                EXPORT FOO
            "#},
    );
    seed_lib(
        &fs,
        "c.oxdock",
        indoc! {r#"
                FUNC BAR(): STRING {
                 RETURN "bar"
                }
                EXPORT BAR
            "#},
    );
    seed_lib(
        &fs,
        "b.oxdock",
        indoc! {r#"
                IMPORT ["c.oxdock" AS LIBB]
                FUNC USE_IT(): STRING {
                 RETURN LIBB::BAR()
                }
                EXPORT USE_IT
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["a.oxdock" AS LIBA]
        IMPORT ["b.oxdock" AS B]
        FUNC T(): STRING {
         RETURN "{{ LIBB::BAR() }}"
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown placeholder function `LIBB::BAR`"),
        "sibling alias must fail unknown, got: {rendered}"
    );
    assert!(
        !rendered.contains("bind the result first with LET"),
        "unimported sibling must never suggest LET, got: {rendered}"
    );
}

#[test]
fn template_in_module_body_uses_module_aliases_not_importer() {
    // Module-body scope at runtime: entry imports `lib` AS CB, but
    // `m` never imports CB. The template below lives in a data file,
    // not a string literal, so the static gate cannot see it; the
    // `EXPAND` inside M's body must still resolve against M's own
    // imports. `{{ CB::F }}` fails unknown with the pure-table
    // listing instead of naming the importer's function.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    seed_lib(
        &fs,
        "m.oxdock",
        indoc! {r#"
                FUNC USE_IT(): STRING {
                 LET $o: STRING = EXPAND "t.txt"
                 RETURN $o
                }
                EXPORT USE_IT
            "#},
    );
    fs.write_file(
        &fs.root().join("t.txt").expect("template path"),
        b"{{ CB::F(\"v\") }}",
    )
    .expect("seed template file");
    let steps = parse_entry(indoc! {r#"
        IMPORT ["m.oxdock" AS M, "lib.oxdock" AS CB]
        LET $r: STRING = M::USE_IT()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown placeholder function `CB::F`"),
        "module body must not see the importer's alias, got: {rendered}"
    );
    assert!(
        rendered.contains("known functions:"),
        "runtime miss must list the pure table, got: {rendered}"
    );
    assert!(
        !rendered.contains("is a script function"),
        "module body must never suggest LET for an unimported alias, got: {rendered}"
    );
}

#[test]
fn template_in_module_body_sees_module_own_alias() {
    // Positive half: when `m` itself imports `lib` AS CB, the same
    // file-backed `EXPAND` inside M's body resolves through M's own
    // import and names the script function with its LET hint.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    seed_lib(
        &fs,
        "m.oxdock",
        indoc! {r#"
                IMPORT ["lib.oxdock" AS CB]
                FUNC USE_IT(): STRING {
                 LET $o: STRING = EXPAND "t.txt"
                 RETURN $o
                }
                EXPORT USE_IT
            "#},
    );
    fs.write_file(
        &fs.root().join("t.txt").expect("template path"),
        b"{{ CB::F(\"v\") }}",
    )
    .expect("seed template file");
    let steps = parse_entry(indoc! {r#"
        IMPORT ["m.oxdock" AS M]
        LET $r: STRING = M::USE_IT()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("placeholder function 'CB::F' is a script function"),
        "module's own alias must resolve, got: {rendered}"
    );
}

#[test]
fn template_module_init_inside_entry_func_resolves_against_module() {
    // Entry-boundary shape: entry FUNC T conditionally imports M,
    // so M's init runs with the entry frame (`None`) on the module
    // stack and M on the import stack. M's init EXPANDs a data file
    // holding `{{ CB::F }}` (CB known to the entry, never to M).
    // The EXPAND step is M's text, so both the static per-unit gate
    // and the runtime unit attribution resolve against M: unknown,
    // with no entry-alias leak and no LET hint.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    seed_lib(
        &fs,
        "m.oxdock",
        indoc! {r#"
                LET $o: STRING = EXPAND "t.txt"
                FUNC FETCH(): STRING {
                 RETURN $o
                }
                EXPORT FETCH
            "#},
    );
    fs.write_file(
        &fs.root().join("t.txt").expect("template path"),
        b"{{ CB::F(\"v\") }}",
    )
    .expect("seed template file");
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxdock" AS CB]
        FUNC T(): STRING {
         IMPORT ["m.oxdock" AS M]
         LET $r: STRING = M::FETCH()
         RETURN $r
        }
        LET $t: STRING = T()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown placeholder function `CB::F`"),
        "module init must not inherit the entry frame's aliases, got: {rendered}"
    );
    assert!(
        !rendered.contains("is a script function"),
        "module init must never suggest LET for an unimported alias, got: {rendered}"
    );
    assert!(
        !rendered.contains("no function 'F' under file alias"),
        "module init must not claim an alias it never imported, got: {rendered}"
    );
}

#[test]
fn template_module_init_call_into_other_uses_callee_aliases() {
    // Cross-module calls during init: `m` imports `lib` AS CB and
    // calls `OTHER::USE_IT()` at top level; `other` imports nothing.
    // `USE_IT` EXPANDs a data file holding `{{ CB::F }}` (CB known
    // only to `m`). The EXPAND executes inside `OTHER`, so both the
    // static per-file gate and the runtime unit attribution resolve
    // against `other`, never the initializing caller `m`: unknown
    // with the pure-table listing, never `m`'s script function.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxdock",
        indoc! {r#"
                FUNC F($x: STRING): STRING {
                 RETURN $x
                }
                EXPORT F
            "#},
    );
    seed_lib(
        &fs,
        "other.oxdock",
        indoc! {r#"
                FUNC USE_IT(): STRING {
                 LET $o: STRING = EXPAND "t.txt"
                 RETURN $o
                }
                EXPORT USE_IT
            "#},
    );
    seed_lib(
        &fs,
        "m.oxdock",
        indoc! {r#"
                IMPORT ["lib.oxdock" AS CB]
                IMPORT ["other.oxdock" AS OTHER]
                LET $r: STRING = OTHER::USE_IT()
                FUNC FETCH(): STRING {
                 RETURN $r
                }
                EXPORT FETCH
            "#},
    );
    fs.write_file(
        &fs.root().join("t.txt").expect("template path"),
        b"{{ CB::F(\"v\") }}",
    )
    .expect("seed template file");
    let steps = parse_entry(indoc! {r#"
        IMPORT ["m.oxdock" AS M]
        LET $v: STRING = M::FETCH()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown placeholder function `CB::F`"),
        "callee must resolve against its own imports, got: {rendered}"
    );
    assert!(
        rendered.contains("known functions:"),
        "runtime miss must list the pure table, got: {rendered}"
    );
    assert!(
        !rendered.contains("is a script function"),
        "callee must never inherit the initializer's alias, got: {rendered}"
    );
}

#[test]
fn template_colliding_alias_reports_alias_not_script() {
    // Same-alias collision in templates: entry imports `a` AS LIB
    // (FOO) while `b` imports `c` AS LIB (BAR). `{{ LIB::BAR() }}`
    // in the entry resolves through the entry's alias to the wrong
    // defining file, so it must report no function under the alias,
    // never a script-function LET hint for a call that cannot run.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "foo"
                }
                EXPORT FOO
            "#},
    );
    seed_lib(
        &fs,
        "c.oxdock",
        indoc! {r#"
                FUNC BAR(): STRING {
                 RETURN "bar"
                }
                EXPORT BAR
            "#},
    );
    seed_lib(
        &fs,
        "b.oxdock",
        indoc! {r#"
                IMPORT ["c.oxdock" AS LIB]
                FUNC USE_IT(): STRING {
                 RETURN LIB::BAR()
                }
                EXPORT USE_IT
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["a.oxdock" AS LIB]
        IMPORT ["b.oxdock" AS B]
        FUNC T(): STRING {
         RETURN "{{ LIB::BAR() }}"
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered
            .contains("placeholder function 'LIB::BAR': no function 'BAR' under file alias 'LIB'"),
        "collision must report the alias, got: {rendered}"
    );
    assert!(
        !rendered.contains("is a script function"),
        "collision must not suggest LET for an unresolvable call, got: {rendered}"
    );
}

#[test]
fn same_alias_same_func_name_resolves_per_unit() {
    // Per-unit alias isolation: `a` and `b` each import a different
    // file under the same local alias `LIB`, both exporting `FOO`.
    // Each unit resolves its own file: no cross-unit collision, no
    // overwrite. Previously this failed loud on the global `LIB::FOO`
    // key; entries are keyed by defining file now.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "a"
                }
                EXPORT FOO
            "#},
    );
    seed_lib(
        &fs,
        "c.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "c"
                }
                EXPORT FOO
            "#},
    );
    seed_lib(
        &fs,
        "b.oxdock",
        indoc! {r#"
                IMPORT ["c.oxdock" AS LIB]
                FUNC USE_IT(): STRING {
                 RETURN LIB::FOO()
                }
                EXPORT USE_IT
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["a.oxdock" AS LIB]
        IMPORT ["b.oxdock" AS B]
        LET $x: STRING = LIB::FOO()
        LET $y: STRING = B::USE_IT()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("per-unit aliases resolve independently");
    assert_eq!(bindings.get("x").and_then(|v| v.as_str()), Some("a"));
    assert_eq!(bindings.get("y").and_then(|v| v.as_str()), Some("c"));
}

#[test]
fn independent_functions_reuse_local_alias() {
    // Two functions in one unit import different files under the same
    // local alias: each resolves its own file. Static per-function
    // overlays and runtime frame scoping keep them independent instead
    // of colliding or leaking across calls.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "a"
                }
                EXPORT FOO
            "#},
    );
    seed_lib(
        &fs,
        "c.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "c"
                }
                EXPORT FOO
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        FUNC USE_A(): STRING {
         IMPORT ["a.oxdock" AS LIB]
         RETURN LIB::FOO()
        }
        FUNC USE_C(): STRING {
         IMPORT ["c.oxdock" AS LIB]
         RETURN LIB::FOO()
        }
        LET $x: STRING = USE_A()
        LET $y: STRING = USE_C()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("independent functions resolve their own alias target");
    assert_eq!(bindings.get("x").and_then(|v| v.as_str()), Some("a"));
    assert_eq!(bindings.get("y").and_then(|v| v.as_str()), Some("c"));
}

#[test]
fn function_scoped_import_survives_scope_exit_for_later_reimports() {
    // File entries live in the global registry frame, never the
    // importing scope: a function-scoped whole-file import whose
    // module has a nested dependency keeps working after the
    // function returns, and a later top-level re-import under a
    // different alias reaches the nested dependency without
    // re-executing the cached init. Previously the nested entries
    // died with the function scope while the cache skipped
    // re-registration, failing with `unknown function N::NF`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "nested.oxdock",
        indoc! {r#"
                FUNC NF(): STRING {
                 RETURN "n"
                }
                EXPORT NF
            "#},
    );
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                IMPORT ["nested.oxdock" AS N]
                FUNC GO(): STRING {
                 RETURN N::NF()
                }
                EXPORT GO
            "#},
    );
    let steps = parse_entry(indoc! {r#"
        FUNC F(): STRING {
         IMPORT ["a.oxdock" AS LIB]
         RETURN LIB::GO()
        }
        LET $x: STRING = F()
        IMPORT ["a.oxdock" AS LIB2]
        LET $y: STRING = LIB2::GO()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("nested entries persist past function scope");
    assert_eq!(bindings.get("x").and_then(|v| v.as_str()), Some("n"));
    assert_eq!(bindings.get("y").and_then(|v| v.as_str()), Some("n"));
}

#[test]
fn expand_template_with_sequential_conditional_imports_fails_ambiguous() {
    // Two top-level guarded imports under one alias both execute at
    // runtime (overlapping `[bool:true]` guards always run): the
    // file-backed `EXPAND` (which skips static validation) sees both
    // targets and fails ambiguous exactly like the static gate,
    // instead of suggesting a `LET` binding for a call that can never
    // resolve. Same-frame guarded duplicates parse (the static pass
    // decides disjoint vs overlapping); unguarded duplicates still
    // reject at parse as probable typos.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "a"
                }
                EXPORT FOO
            "#},
    );
    seed_lib(
        &fs,
        "c.oxdock",
        indoc! {r#"
                FUNC FOO(): STRING {
                 RETURN "c"
                }
                EXPORT FOO
            "#},
    );
    fs.write_file(
        &fs.root().join("t.txt").expect("template path"),
        b"{{ LIB::FOO() }}",
    )
    .expect("seed template file");
    let steps = parse_entry(indoc! {r#"
        [bool:true] IMPORT ["a.oxdock" AS LIB]
        [bool:true] IMPORT ["c.oxdock" AS LIB]
        LET $o: STRING = EXPAND "t.txt"
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("is ambiguous: alias `LIB` is imported from multiple files"),
        "EXPAND ambiguity must match the static gate, got: {err:#}"
    );
}

#[test]
fn missing_import_hint_names_exporter_and_spelling() {
    // Single owner for the #319 hint, exercised directly: alias
    // suggestion, FROM suggestion, multi-file list, self-view, and
    // the silent no-match case.
    let shared_exports = vec!["OUT_DIR".to_string()];
    let files = vec![("shared.oxfile", shared_exports.as_slice())];
    let mut targets: super::native::AliasTargets = HashMap::new();
    targets.insert(
        "LIB".to_string(),
        vec![super::native::AliasTarget {
            file: Some("shared.oxfile".to_string()),
            host: None,
            guard: None,
            allowed: None,
        }],
    );
    let hint =
        super::native::missing_import_hint(files.clone(), &targets, "LIB2::OUT_DIR").expect("hint");
    assert!(
        hint.contains("did you mean `LIB::OUT_DIR`?") && hint.contains("exports `OUT_DIR`"),
        "alias suggestion, got: {hint}"
    );
    let empty: super::native::AliasTargets = HashMap::new();
    let hint =
        super::native::missing_import_hint(files.clone(), &empty, "LIB2::OUT_DIR").expect("hint");
    assert!(
        hint.contains("[FUNC OUT_DIR FROM \"shared.oxfile\"]"),
        "FROM suggestion, got: {hint}"
    );
    let hint =
        super::native::missing_import_hint(files.clone(), &targets, "LIB::OUT_DIR").expect("hint");
    assert!(
        hint.contains("does not resolve it here"),
        "self-view names the disjoint alias instead of echoing it, got: {hint}"
    );
    let other_exports = vec!["OUT_DIR".to_string()];
    let both = vec![
        ("a.oxfile", shared_exports.as_slice()),
        ("b.oxfile", other_exports.as_slice()),
    ];
    let hint = super::native::missing_import_hint(both, &empty, "LIB2::OUT_DIR").expect("hint");
    assert!(
        hint.contains("files \"a.oxfile\", \"b.oxfile\""),
        "multi-file list, got: {hint}"
    );
    assert!(
        super::native::missing_import_hint(files.clone(), &empty, "LIB2::NOPE").is_none(),
        "unexported names stay silent"
    );
    // A second alias for the same file wins over the self-view: the
    // failed spelling stays diagnostic only when no working spelling
    // exists.
    targets.insert(
        "LIBB".to_string(),
        vec![super::native::AliasTarget {
            file: Some("shared.oxfile".to_string()),
            host: None,
            guard: None,
            allowed: None,
        }],
    );
    let hint =
        super::native::missing_import_hint(files.clone(), &targets, "LIB::OUT_DIR").expect("hint");
    assert!(
        hint.contains("did you mean `LIBB::OUT_DIR`?"),
        "secondary alias preferred, got: {hint}"
    );
    // Windows separators normalize in the quoted FROM path: raw
    // backslashes would read as escapes in the suggestion.
    let win_exports = vec!["OUT_DIR".to_string()];
    let win = vec![("C:\\proj\\shared.oxfile", win_exports.as_slice())];
    let hint = super::native::missing_import_hint(win, &empty, "LIB2::OUT_DIR").expect("hint");
    assert!(
        hint.contains("[FUNC OUT_DIR FROM \"C:/proj/shared.oxfile\"]"),
        "forward-slash FROM path, got: {hint}"
    );
}

#[test]
fn snapshot_outer_preserves_keyed_exit_and_text() {
    let leaf =
        diagnostics::eval_exit_requested(3).with_span(oxdock_diagnostics::Span::line_col(9, 1));
    let diag = leaf.with_contexts(vec!["step 1, line 9".to_string()]);
    let snapshot = "filesystem snapshot: never materialized (no snapshot directory was created)";
    let out = error_with_snapshot(diag, snapshot.to_string());
    assert_eq!(exit::exit_code_of_diag(&out), Some(3));
    assert_eq!(out.key(), diagnostics::KEY_EVAL_EXIT_REQUESTED);
    assert_eq!(out.snapshot(), Some(snapshot));
    let span = out.span().expect("span survives on the head");
    assert_eq!((span.line, span.col_start), (9, Some(1)));
    let expected = format!("step 1, line 9 (EXIT requested with code 3)\n{snapshot}");
    assert_eq!(out.to_string(), expected);
    assert_eq!(format!("{out:#}"), expected);
}

#[test]
fn snapshot_outer_keeps_bare_request_shape() {
    let diag = diagnostics::eval_exit_requested(7);
    let snapshot = "filesystem snapshot: pending";
    let out = error_with_snapshot(diag, snapshot.to_string());
    assert_eq!(exit::exit_code_of_diag(&out), Some(7));
    let expected = format!("EXIT requested with code 7\n{snapshot}");
    assert_eq!(out.to_string(), expected);
    assert_eq!(format!("{out:#}"), expected);
}

#[test]
fn snapshot_outer_without_exit_has_no_source() {
    let diag = diagnostics::eval_dispatch_failed(&diagnostics::reason_sample("boom"));
    let out = error_with_snapshot(diag, "filesystem snapshot: pending".to_string());
    assert_eq!(exit::exit_code_of_diag(&out), None);
    assert_eq!(out.to_string(), "boom\nfilesystem snapshot: pending");
    assert!(
        std::error::Error::source(&out).is_none(),
        "sourceless stays single: {out:#}"
    );
}

#[test]
fn plain_let_wrong_member_type_fails_statically() {
    // #341: dry-run must fail where live fails (member type).
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        TYPE SMALL = MAP<approved: BOOL>
        FUNC MAIN(): VOID {
            LET $r: SMALL = {approved: "yes"}
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("expected `BOOL`, got `STRING`"),
        "{err:#}"
    );
}

#[test]
fn plain_let_missing_field_fails_statically() {
    // #341: missing required field fails statically.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        TYPE SMALL = MAP<approved: BOOL, count: INT>
        FUNC MAIN(): VOID {
            LET $r: SMALL = {approved: true}
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("missing field `count`"),
        "{err:#}"
    );
}

#[test]
fn plain_let_extra_key_fails_statically() {
    // #341: extra unknown key fails statically.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        TYPE SMALL = MAP<approved: BOOL>
        FUNC MAIN(): VOID {
            LET $r: SMALL = {approved: true, extra: 1}
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown field `extra`"),
        "{err:#}"
    );
}

#[test]
fn dry_run_validation_rejects_top_level_bad_let_without_running() {
    // #341: top-level bad `LET` shapes fail the public dry-run wrapper
    // directly (what `--dry-run` runs), without the live executor. The
    // uncalled-`FUNC` tests above prove static-only rejection through
    // `run`; this pins the outer dry-run setup path end to end alongside
    // the closure validator, including the called-`FUNC` form.
    let cases: Vec<(&str, &str)> = vec![
        (
            "TYPE SMALL = MAP<approved: BOOL>\nLET $r: SMALL = {approved: \"yes\"}",
            "expected `BOOL`, got `STRING`",
        ),
        (
            "TYPE SMALL = MAP<approved: BOOL, count: INT>\nLET $r: SMALL = {approved: true}",
            "missing field `count`",
        ),
        (
            "TYPE SMALL = MAP<approved: BOOL>\nLET $r: SMALL = {approved: true, extra: 1}",
            "unknown field `extra`",
        ),
        (
            "TYPE SMALL = MAP<approved: BOOL>\nFUNC MAIN(): VOID {\n    LET $r: SMALL = {approved: \"yes\"}\n}\nMAIN()",
            "expected `BOOL`, got `STRING`",
        ),
    ];
    for (script, expect) in cases {
        let steps = parse_entry(script);
        let fs = MockFs::new();
        let err = super::validate_steps_with_fs_modules_and_entry::<MockProcessManager>(
            Box::new(fs),
            &steps,
            Vec::new(),
            None,
        )
        .map_err(anyhow::Error::from)
        .expect_err("top-level bad LET must fail validation");
        assert!(
            format!("{err:#}").contains(expect),
            "script `{script}` must report `{expect}`, got: {err:#}"
        );
    }
}

#[test]
fn plain_let_scalar_rejects_bare_containers() {
    // Bare `LIST`/`MAP` never satisfy scalar slots.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        FUNC MAIN(): VOID {
            LET $x: INT = []
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(format!("{err:#}").contains("TypeMismatch"), "{err:#}");
}

#[test]
fn plain_let_union_requires_all_members() {
    // General unions require every member to coerce; `INT|STRING`
    // into `INT` must fail even though one member fits.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        FUNC M(): INT|STRING {
            RETURN 1
        }
        FUNC MAIN(): VOID {
            LET $x: INT = M()
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("expected `INT`, got `INT|STRING`"),
        "{err:#}"
    );
}

#[test]
fn runtime_let_qualified_type_resolves_against_defining_file() {
    // #340: `TYPES::FOO` in leaf resolves against leaf's own imports,
    // not the entry's. Entry never imports TYPES directly.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "types.oxfile",
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            EXPORT [TYPE FOO]
            TYPE FOO = MAP<name?: STRING>
        "#},
    );
    seed_lib(
        &fs,
        "leaf.oxfile",
        indoc! {r#"
            IMPORT [STD, "types.oxfile" AS TYPES]
            WORKSPACE SYSTEM
            EXPORT [FUNC GO]
            FUNC GO(): STRING {
                LET $c: TYPES::FOO = {}
                RETURN STD::TO_JSON($c)
            }
        "#},
    );
    seed_lib(
        &fs,
        "mid.oxfile",
        indoc! {r#"
            IMPORT [STD, "leaf.oxfile" AS LEAF]
            WORKSPACE SYSTEM
            EXPORT [FUNC GO]
            FUNC GO(): STRING {
                RETURN LEAF::GO()
            }
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD, "mid.oxfile" AS MID]
        WORKSPACE SYSTEM
        LET $out: STRING = MID::GO()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("defining-file imports resolve at runtime");
    // Empty optional-only record serializes to `{}`.
    assert_eq!(
        bindings.get("out").and_then(|v| v.as_str()).map(str::trim),
        Some("{}"),
        "leaf TYPES::FOO resolves in leaf scope"
    );
}

#[test]
fn runtime_let_bare_harvest_resolves_against_defining_file() {
    // #340 parity for non-entry bare harvests: `leaf.oxfile` harvests
    // `FOO` bare (`IMPORT [TYPE FOO FROM "types.oxfile"]`) and binds
    // `LET $c: FOO = {}` inside `LEAF::GO()`; the entry never imports
    // `types.oxfile`. Runtime `LET` evaluation must run in the leaf's
    // own module scope so the bare name resolves there.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "types.oxfile",
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            EXPORT [TYPE FOO]
            TYPE FOO = MAP<name?: STRING>
        "#},
    );
    seed_lib(
        &fs,
        "leaf.oxfile",
        indoc! {r#"
            IMPORT [STD, TYPE FOO FROM "types.oxfile"]
            WORKSPACE SYSTEM
            EXPORT [FUNC GO]
            FUNC GO(): STRING {
                LET $c: FOO = {}
                RETURN STD::TO_JSON($c)
            }
        "#},
    );
    seed_lib(
        &fs,
        "mid.oxfile",
        indoc! {r#"
            IMPORT [STD, "leaf.oxfile" AS LEAF]
            WORKSPACE SYSTEM
            EXPORT [FUNC GO]
            FUNC GO(): STRING {
                RETURN LEAF::GO()
            }
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD, "mid.oxfile" AS MID]
        WORKSPACE SYSTEM
        LET $out: STRING = MID::GO()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs.clone()),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("bare harvest resolves in the defining file scope at runtime");
    assert_eq!(
        bindings.get("out").and_then(|v| v.as_str()).map(str::trim),
        Some("{}"),
        "leaf bare FOO resolves in leaf scope"
    );
    // Negative: the leaf's bare harvest must not leak into ENTRY_UNIT.
    // Resolving bare `FOO` in the entry fails closed even though the
    // leaf harvested it.
    let leak_steps = parse_entry(indoc! {r#"
        IMPORT [STD, "mid.oxfile" AS MID]
        WORKSPACE SYSTEM
        LET $leak: FOO = {}
    "#});
    let err = run_expect_err(Box::new(fs), &leak_steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").to_lowercase().contains("unknown"),
        "entry bare FOO must fail closed, got: {err:#}"
    );
}

#[test]
fn exported_cross_module_custom_type_validates() {
    // #334: lib exports TYPE + FUNC naming it bare, mid EXPORTs a caller
    // into that func, entry imports both. Validation must succeed;
    // bare `CONFIG` resolves in lib's own scope.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            IMPORT [STD]
            EXPORT [FUNC CONFIG_MODEL_OVERRIDE, FUNC CONFIG_LOAD]
            EXPORT TYPE CONFIG
            TYPE CONFIG = MAP<m?: STRING>
            FUNC CONFIG_LOAD(): CONFIG {
                LET $empty: CONFIG = {}
                RETURN $empty
            }
            FUNC CONFIG_MODEL_OVERRIDE(): STRING {
                LET $cfg: CONFIG = CONFIG_LOAD()
                RETURN "x"
            }
        "#},
    );
    seed_lib(
        &fs,
        "mid.oxfile",
        indoc! {r#"
            IMPORT [STD, "lib.oxfile" AS LIB]
            EXPORT [FUNC GO]
            FUNC GO(): STRING {
                RETURN LIB::CONFIG_MODEL_OVERRIDE()
            }
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib.oxfile" AS LIB, "mid.oxfile" AS P]
        LET $out: STRING = P::GO()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("cross-module custom type validates");
    assert_eq!(
        bindings.get("out").and_then(|v| v.as_str()),
        Some("x"),
        "transitive CONFIG resolves in lib scope"
    );
}

#[test]
fn qualified_export_expands_defining_file_private_alias() {
    // Transitive private refs resolve where defined: `types.oxfile`
    // names private `INNER = STRING` in exported `FOO`, while the
    // importer defines a conflicting `INNER = INT`. `TYPES::FOO`
    // must mean `MAP<x?: STRING>`, never the importer's `INT`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "types.oxfile",
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            EXPORT [TYPE FOO]
            TYPE INNER = STRING
            TYPE FOO = MAP<x?: INNER>
        "#},
    );
    seed_lib(
        &fs,
        "leaf.oxfile",
        indoc! {r#"
            IMPORT [STD, "types.oxfile" AS TYPES]
            WORKSPACE SYSTEM
            EXPORT [FUNC GO]
            TYPE INNER = INT
            FUNC GO(): STRING {
                LET $c: TYPES::FOO = {x: "ok"}
                RETURN $c.x
            }
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD, "leaf.oxfile" AS LEAF]
        WORKSPACE SYSTEM
        LET $out: STRING = LEAF::GO()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("private alias expands in defining scope");
    assert_eq!(
        bindings.get("out").and_then(|v| v.as_str()),
        Some("ok"),
        "TYPES::FOO carries defining-file STRING, not caller INT"
    );
}

#[test]
fn qualified_export_rejects_caller_scope_shape() {
    // Same fixture as above, but the value fits only the importer's
    // conflicting `INNER = INT`: `{x: 1}` must fail against the
    // defining-file `STRING` shape.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "types.oxfile",
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            EXPORT [TYPE FOO]
            TYPE INNER = STRING
            TYPE FOO = MAP<x?: INNER>
        "#},
    );
    seed_lib(
        &fs,
        "leaf.oxfile",
        indoc! {r#"
            IMPORT [STD, "types.oxfile" AS TYPES]
            WORKSPACE SYSTEM
            EXPORT [FUNC GO]
            TYPE INNER = INT
            FUNC GO(): STRING {
                LET $c: TYPES::FOO = {x: 1}
                RETURN "unreachable"
            }
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD, "leaf.oxfile" AS LEAF]
        WORKSPACE SYSTEM
        LET $out: STRING = LEAF::GO()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("expected `STRING`"),
        "caller INT must fail defining-file STRING: {err:#}"
    );
}

#[test]
fn qualified_export_expands_transitive_import_alias() {
    // Two-hop qualified chain with colliding aliases: `base.oxfile`
    // exports `ID = STRING`, `other.oxfile` exports `ID = INT`;
    // `types.oxfile` imports `base AS BASE` and exports
    // `FOO = MAP<id?: BASE::ID>`. `leaf` imports `types AS TYPES`
    // plus a *different* `other AS BASE`. `TYPES::FOO` must expand
    // against the exporter's own `BASE::ID = STRING`, never the
    // importer's colliding `BASE::ID = INT`.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "base.oxfile",
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            EXPORT [TYPE ID]
            TYPE ID = STRING
        "#},
    );
    seed_lib(
        &fs,
        "other.oxfile",
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            EXPORT [TYPE ID]
            TYPE ID = INT
        "#},
    );
    seed_lib(
        &fs,
        "types.oxfile",
        indoc! {r#"
            IMPORT [STD, "base.oxfile" AS BASE]
            WORKSPACE SYSTEM
            EXPORT [TYPE FOO]
            TYPE FOO = MAP<id?: BASE::ID>
        "#},
    );
    seed_lib(
        &fs,
        "leaf.oxfile",
        indoc! {r#"
            IMPORT [STD, "types.oxfile" AS TYPES, "other.oxfile" AS BASE]
            WORKSPACE SYSTEM
            EXPORT [FUNC GO]
            FUNC GO(): STRING {
                LET $c: TYPES::FOO = {id: "ok"}
                RETURN $c.id
            }
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD, "leaf.oxfile" AS LEAF]
        WORKSPACE SYSTEM
        LET $out: STRING = LEAF::GO()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("transitive import alias expands in defining scope");
    assert_eq!(
        bindings.get("out").and_then(|v| v.as_str()),
        Some("ok"),
        "TYPES::FOO carries base STRING despite colliding BASE"
    );
    // Same fixture, wrong shape: `{id: 1}` fits only the importer's
    // colliding `BASE::ID = INT`, so it must fail against the
    // exporter's `STRING` without any `BASE::ID` collision.
    let fs2 = MockFs::new();
    for (name, content) in [
        (
            "base.oxfile",
            indoc! {r#"
                IMPORT [STD]
                WORKSPACE SYSTEM
                EXPORT [TYPE ID]
                TYPE ID = STRING
            "#},
        ),
        (
            "other.oxfile",
            indoc! {r#"
                IMPORT [STD]
                WORKSPACE SYSTEM
                EXPORT [TYPE ID]
                TYPE ID = INT
            "#},
        ),
        (
            "types.oxfile",
            indoc! {r#"
                IMPORT [STD, "base.oxfile" AS BASE]
                WORKSPACE SYSTEM
                EXPORT [TYPE FOO]
                TYPE FOO = MAP<id?: BASE::ID>
            "#},
        ),
        (
            "leaf.oxfile",
            indoc! {r#"
                IMPORT [STD, "types.oxfile" AS TYPES, "other.oxfile" AS BASE]
                WORKSPACE SYSTEM
                EXPORT [FUNC GO]
                FUNC GO(): STRING {
                    LET $c: TYPES::FOO = {id: 1}
                    RETURN "unreachable"
                }
            "#},
        ),
    ] {
        seed_lib(&fs2, name, content);
    }
    let steps2 = parse_entry(indoc! {r#"
        IMPORT [STD, "leaf.oxfile" AS LEAF]
        WORKSPACE SYSTEM
        LET $out: STRING = LEAF::GO()
    "#});
    let err = run_expect_err(Box::new(fs2), &steps2, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("expected `STRING`"),
        "importer INT must fail exporter STRING: {err:#}"
    );
}

#[test]
fn caller_qualified_type_does_not_leak_into_callee() {
    // Entry imports `types.oxfile AS TYPES`; leaf never imports it.
    // `TYPES::FOO` must not resolve inside the callee at runtime.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "types.oxfile",
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            EXPORT [TYPE FOO]
            TYPE FOO = MAP<a?: STRING>
        "#},
    );
    seed_lib(
        &fs,
        "leaf.oxfile",
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            EXPORT [FUNC GO]
            FUNC GO(): STRING {
                LET $c: TYPES::FOO = {}
                RETURN "unreachable"
            }
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD, "types.oxfile" AS TYPES, "leaf.oxfile" AS LEAF]
        WORKSPACE SYSTEM
        LET $out: STRING = LEAF::GO()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("TYPES::FOO"),
        "unimported qualified type must fail naming it: {err:#}"
    );
}

#[test]
fn caller_bare_type_does_not_leak_into_callee() {
    // Entry defines bare `LEAK`; leaf never defines it. The callee
    // must not see caller file-private names at runtime.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "leaf.oxfile",
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            EXPORT [FUNC GO]
            FUNC GO(): STRING {
                LET $c: LEAK = 1
                RETURN "unreachable"
            }
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD, "leaf.oxfile" AS LEAF]
        WORKSPACE SYSTEM
        TYPE LEAK = INT
        LET $out: STRING = LEAF::GO()
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("LEAK"),
        "unimported bare type must fail naming it: {err:#}"
    );
}

#[test]
fn entry_type_resolves_in_entry_function() {
    // The `module_key == None` path keeps entry bare aliases: an
    // entry-defined `FUNC` using an entry-defined `TYPE` runs clean.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        WORKSPACE SYSTEM
        TYPE SMALL = MAP<a?: BOOL>
        FUNC MAIN(): STRING {
            LET $r: SMALL = {}
            RETURN STD::TO_JSON($r)
        }
        LET $out: STRING = MAIN()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("entry TYPE stays visible in entry FUNC");
    assert_eq!(
        bindings.get("out").and_then(|v| v.as_str()).map(str::trim),
        Some("{}"),
        "entry SMALL resolves in entry MAIN"
    );
}

#[test]
fn empty_map_literal_binds_homogeneous_map() {
    // `{}` into `MAP<INT>` (`MapOf`) succeeds vacuously; populated
    // literals check elementwise; mismatched values fail naming the
    // position; nested empties coerce like the runtime walk.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        WORKSPACE SYSTEM
        LET $m: MAP<INT> = {}
        LET $n: MAP<INT> = {a: 1}
        LET $xs: LIST<MAP<INT>> = [{}]
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("empty literal binds homogeneous map");
    assert!(
        bindings
            .get("m")
            .and_then(|v| v.as_map())
            .is_some_and(|m| m.is_empty()),
        "empty map binds clean"
    );
    assert!(
        bindings
            .get("n")
            .and_then(|v| v.as_map())
            .is_some_and(|m| m.len() == 1),
        "populated map binds clean"
    );
    assert!(
        bindings
            .get("xs")
            .and_then(|v| v.as_list())
            .is_some_and(|l| l.len() == 1),
        "nested empty binds clean"
    );
    // Mismatched value type fails statically.
    let fs2 = MockFs::new();
    let steps2 = parse_entry(indoc! {r#"
        IMPORT [STD]
        WORKSPACE SYSTEM
        LET $bad: MAP<INT> = {a: "bad"}
    "#});
    let err = run_expect_err(Box::new(fs2), &steps2, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("expected `INT`"),
        "bad value must fail: {err:#}"
    );
}

#[test]
fn parsed_json_wrong_value_type_fails_at_runtime() {
    // Dynamic `ANY` from `PARSE_JSON` defers static checking; the
    // runtime `LET` coercion still rejects a mismatched value naming
    // the position. Simulates an endpoint body declared as the wrong
    // `MAP` shape.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        WORKSPACE SYSTEM
        LET $body: STRING = "{\"a\": 1}"
        LET $ok: MAP<INT> = PARSE_JSON($body)
        ASSERT_EQ $ok.a 1
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("matching JSON binds homogeneous map");
    assert!(
        bindings
            .get("ok")
            .and_then(|v| v.as_map())
            .is_some_and(|m| m.len() == 1),
        "matching body binds clean"
    );
    let fs2 = MockFs::new();
    let steps2 = parse_entry(indoc! {r#"
        IMPORT [STD]
        WORKSPACE SYSTEM
        LET $body: STRING = "{\"a\": \"bad\"}"
        LET $bad: MAP<INT> = PARSE_JSON($body)
    "#});
    let err = run_expect_err(Box::new(fs2), &steps2, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("$.a: expected INT, got STRING"),
        "mismatched body must fail naming the field: {err:#}"
    );
}

#[test]
fn parsed_json_nested_list_map_mismatch_fails_at_runtime() {
    // Nested dynamic shape: `PARSE_JSON` into `LIST<MAP<INT>>` must
    // report the indexed position (`$[1].a`), not the top level.
    // Without the `MapOf` forwarding arm this fails as
    // `expected LIST<MAP<INT>>, got LIST` with no position.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        WORKSPACE SYSTEM
        LET $body: STRING = "[{\"a\": 1}, {\"a\": 2}]"
        LET $ok: LIST<MAP<INT>> = PARSE_JSON($body)
        ASSERT_EQ $ok.1.a 2
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("matching nested body binds clean");
    assert!(
        bindings
            .get("ok")
            .and_then(|v| v.as_list())
            .is_some_and(|l| l.len() == 2),
        "matching nested body binds clean"
    );
    let fs2 = MockFs::new();
    let steps2 = parse_entry(indoc! {r#"
        IMPORT [STD]
        WORKSPACE SYSTEM
        LET $body: STRING = "[{\"a\": 1}, {\"a\": \"bad\"}]"
        LET $bad: LIST<MAP<INT>> = PARSE_JSON($body)
    "#});
    let err = run_expect_err(Box::new(fs2), &steps2, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("$[1].a: expected INT, got STRING"),
        "nested mismatch must name the indexed field: {rendered}"
    );
}

#[test]
fn overlapping_imported_types_fail_ambiguous() {
    // Distinct `FOO` shapes under one alias with overlapping guards
    // fail with `dsl.typing.ambiguous`, not unknown or cycle. Both
    // imports use `[bool:true]` so the guards overlap; same-frame
    // guarded duplicates parse and the static gate decides overlap.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a_types.oxdock",
        indoc! {r#"
            TYPE FOO = MAP<name: STRING>
            EXPORT TYPE FOO
        "#},
    );
    seed_lib(
        &fs,
        "b_types.oxdock",
        indoc! {r#"
            TYPE FOO = STRING
            EXPORT TYPE FOO
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        [bool:true] IMPORT ["a_types.oxdock" AS LIB]
        [bool:true] IMPORT ["b_types.oxdock" AS LIB]
        LET $x: LIB::FOO = "probe"
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("is ambiguous: alias `LIB`"),
        "overlapping types must fail ambiguous: {rendered}"
    );
    assert!(
        rendered.contains("distinct types for `FOO`"),
        "ambiguous must name the distinct type branch: {rendered}"
    );
    assert!(
        rendered.contains("LIB::FOO"),
        "ambiguous must name the qualified spelling: {rendered}"
    );
    assert!(
        !rendered.contains("unknown type"),
        "ambiguous must not collapse to unknown: {rendered}"
    );
}

#[test]
fn disjoint_imported_distinct_types_fail_ambiguous() {
    // No escape hatch for types: disjoint guards with distinct shapes
    // fail exactly like overlapping ones. Guards decide which branch
    // runs, never what the name means, so `LIB::FOO` must name one
    // shape. Same-shape disjoint branches still collapse (see below).
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "mac_types.oxdock",
        indoc! {r#"
            TYPE FOO = MAP<name: STRING>
            EXPORT TYPE FOO
        "#},
    );
    seed_lib(
        &fs,
        "lin_types.oxdock",
        indoc! {r#"
            TYPE FOO = STRING
            EXPORT TYPE FOO
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        [os:macos] IMPORT ["mac_types.oxdock" AS LIB]
        [not(os:macos)] IMPORT ["lin_types.oxdock" AS LIB]
        LET $x: LIB::FOO = 1
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("is ambiguous: alias `LIB`"),
        "disjoint distinct types must fail ambiguous: {rendered}"
    );
    assert!(
        rendered.contains("distinct types for `FOO`"),
        "ambiguous must name the distinct type branch: {rendered}"
    );
}

#[test]
fn disjoint_imported_same_shape_coexists() {
    // Platform-conditional types stay usable when the shapes agree:
    // disjoint guards with identical `FOO` collapse to one tag, so
    // the use site binds on every host.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "mac_same.oxdock",
        indoc! {r#"
            TYPE FOO = STRING
            EXPORT TYPE FOO
        "#},
    );
    seed_lib(
        &fs,
        "lin_same.oxdock",
        indoc! {r#"
            TYPE FOO = STRING
            EXPORT TYPE FOO
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        [os:macos] IMPORT ["mac_same.oxdock" AS LIB]
        [not(os:macos)] IMPORT ["lin_same.oxdock" AS LIB]
        LET $x: LIB::FOO = "probe"
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("disjoint same-shape types coexist");
    assert_eq!(bindings.get("x").and_then(|v| v.as_str()), Some("probe"));
}

#[test]
fn harvested_bare_type_resolves_inside_type_definitions() {
    // SEV-1: single-pass harvest roots. The entry bare-harvests `BAR`
    // and defines `FOO = MAP<x: BAR>`; the closure builds once with
    // the harvest resolved on demand, so the local definition sees
    // it. The old two-pass bootstrap aborted its first pass here.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "base_harvest.oxdock",
        indoc! {r#"
            TYPE BAR = STRING
            EXPORT TYPE BAR
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [TYPE BAR FROM "base_harvest.oxdock"]
        TYPE FOO = MAP<x: BAR>
        LET $f: FOO = {x: "ok"}
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("harvested bare type resolves inside local definitions");
    assert_eq!(
        bindings
            .get("f")
            .and_then(|v| v.as_map())
            .and_then(|m| m.get("x"))
            .and_then(|v| v.as_str()),
        Some("ok")
    );
}

#[test]
fn unused_broken_type_fails_closure() {
    // Strictness: no poison. A reachable file defining a broken type
    // fails the closure even when nothing uses it; dead code hides
    // nothing.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "bad_types.oxdock",
        indoc! {r#"
            TYPE BROKEN = NONEXISTENT
            EXPORT TYPE BROKEN
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["bad_types.oxdock" AS BAD]
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("NONEXISTENT"),
        "unused broken export must fail naming the missing name: {rendered}"
    );
}

#[test]
fn qualified_use_of_broken_target_fails_closed() {
    // No skip-to-good-branch: overlapping same-alias imports where
    // one target's export is broken fail the closure; the good
    // branch never masks the broken one.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a_broken.oxdock",
        indoc! {r#"
            TYPE FOO = MAP<x: MISSING>
            EXPORT TYPE FOO
        "#},
    );
    seed_lib(
        &fs,
        "b_good.oxdock",
        indoc! {r#"
            TYPE FOO = MAP<x: STRING>
            EXPORT TYPE FOO
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        [bool:true] IMPORT ["a_broken.oxdock" AS LIB]
        [bool:true] IMPORT ["b_good.oxdock" AS LIB]
        LET $x: LIB::FOO = {x: "ok"}
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("MISSING"),
        "broken qualified target must fail naming the missing name: {rendered}"
    );
}

#[test]
fn disjoint_const_differing_tags_fail_ambiguous() {
    // CONST parity with types: disjoint guards with differing tags
    // fail ambiguous instead of degrading to `Any`, so platform
    // branches must agree on shape.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "mac_const.oxdock",
        indoc! {r#"
            CONST $N: INT = 1
            EXPORT CONST $N
        "#},
    );
    seed_lib(
        &fs,
        "lin_const.oxdock",
        indoc! {r#"
            CONST $N: STRING = "x"
            EXPORT CONST $N
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        [os:macos] IMPORT ["mac_const.oxdock" AS LIB]
        [not(os:macos)] IMPORT ["lin_const.oxdock" AS LIB]
        LET $n: INT = $LIB::N
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("ambiguous"),
        "disjoint differing CONST tags must fail ambiguous: {rendered}"
    );
}

#[test]
fn disjoint_const_same_tags_coexist() {
    // Platform-conditional CONSTs stay usable when the tags agree:
    // disjoint guards with identical tags read on every host.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "mac_same_const.oxdock",
        indoc! {r#"
            CONST $N: INT = 1
            EXPORT CONST $N
        "#},
    );
    seed_lib(
        &fs,
        "lin_same_const.oxdock",
        indoc! {r#"
            CONST $N: INT = 2
            EXPORT CONST $N
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        [os:macos] IMPORT ["mac_same_const.oxdock" AS LIB]
        [not(os:macos)] IMPORT ["lin_same_const.oxdock" AS LIB]
        LET $n: INT = $LIB::N
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("disjoint same-tag CONSTs coexist");
    assert!(bindings.get("n").and_then(|v| v.as_i64()).is_some());
}

#[test]
fn guarded_let_member_into_union_joins() {
    // SEV-2: joining a member with its own union across platform
    // guards yields the enclosing union. `$v` is `INT` on one branch
    // and `INT|STRING` on the other; the unguarded read is
    // `INT|STRING`, so the assignment checks instead of failing to
    // unify or degrading to `Any`.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        [os:macos] LET $v: INT = 1
        [not(os:macos)] LET $v: INT|STRING = "a"
        LET $w: INT|STRING = $v
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("member-into-union join checks");
    assert!(
        bindings.contains_key("w"),
        "joined binding must exist on every host"
    );
}

#[test]
fn host_harvest_cannot_lift_foreign_owned_type() {
    // Ownership: a bare host harvest naming `HOST_A` resolves
    // builtins and `HOST_A`-owned types only, never a type owned by
    // `HOST_B`. Globals live in the `STD` partition, served under
    // `STD` alone. `host_owned_tag_free` is the single owner both
    // qualified reads and harvest roots run.
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let fields: std::sync::Arc<[oxdock_parser::Field]> =
        std::sync::Arc::from([oxdock_parser::Field {
            name: "x".to_string(),
            ty: TypeTag::Int,
            docs: "",
            optional: false,
            default: None,
            alias: None,
        }]);
    state
        .type_env
        .host_modules
        .entry("HOST_B".to_string())
        .or_default()
        .types
        .insert(
            "BTYPE".to_string(),
            super::state::RegisteredType {
                tag: TypeTag::Record(fields.clone()),
            },
        );
    state
        .type_env
        .insert_host_type("STD", "GTYPE", TypeTag::Record(fields.clone()));
    assert!(
        state
            .type_env
            .host_owned_tag_free("HOST_A", "BTYPE")
            .is_none(),
        "HOST_A must never lift HOST_B-owned BTYPE"
    );
    assert!(
        state
            .type_env
            .host_owned_tag_free("HOST_B", "BTYPE")
            .is_some(),
        "HOST_B serves its own BTYPE"
    );
    assert!(
        state
            .type_env
            .host_owned_tag_free("HOST_A", "GTYPE")
            .is_none(),
        "STD-partition GTYPE is invisible under HOST_A"
    );
    assert!(
        state.type_env.host_owned_tag_free("STD", "GTYPE").is_some(),
        "STD serves its own globals"
    );
    assert!(
        state
            .type_env
            .host_owned_tag_free("HOST_A", "STRING")
            .is_none(),
        "builtins are global, never host-owned: bare STRING resolves via builtin, HOST_A::STRING fails closed"
    );
}

#[test]
fn exported_record_defaults_materialize() {
    // Exported `MAP<retries: INT = 3>` keeps its default through the
    // per-unit `TypeTag` tables (no string round-trip loss): `{}` fills
    // to `3` at runtime.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "types.oxfile",
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            EXPORT [TYPE CFG]
            TYPE CFG = MAP<retries: INT = 3>
        "#},
    );
    seed_lib(
        &fs,
        "leaf.oxfile",
        indoc! {r#"
            IMPORT [STD, "types.oxfile" AS TYPES]
            WORKSPACE SYSTEM
            EXPORT [FUNC GO]
            FUNC GO(): INT {
                LET $c: TYPES::CFG = {}
                RETURN $c.retries
            }
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD, "leaf.oxfile" AS LEAF]
        WORKSPACE SYSTEM
        LET $out: INT = LEAF::GO()
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("exported default materializes");
    assert_eq!(
        bindings.get("out").and_then(|v| v.as_i64()),
        Some(3),
        "default retries fills"
    );
}

#[test]
fn caller_qualified_type_fails_dry_run_without_call() {
    // Unimported `TYPES::FOO` fails static validation even when the
    // offending function is never called: dry-run sees the same
    // per-unit tables as execution.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "types.oxfile",
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            EXPORT [TYPE FOO]
            TYPE FOO = MAP<a?: STRING>
        "#},
    );
    seed_lib(
        &fs,
        "leaf.oxfile",
        indoc! {r#"
            IMPORT [STD]
            WORKSPACE SYSTEM
            EXPORT [FUNC GO]
            FUNC GO(): STRING {
                LET $c: TYPES::FOO = {}
                RETURN "unreachable"
            }
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD, "types.oxfile" AS TYPES, "leaf.oxfile" AS LEAF]
        WORKSPACE SYSTEM
        LET $ok: STRING = "never calls GO"
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("TYPES::FOO"),
        "dry-run must fail closed without a call: {err:#}"
    );
}

#[test]
fn disjoint_optional_records_reject_unknown_field() {
    // Disjoint optional-only shapes are not assignable: the extra key
    // provably fails the runtime unknown-field check when present.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        TYPE A = MAP<foo?: INT>
        TYPE B = MAP<bar?: STRING>
        FUNC F($a: A): VOID {
            LET $b: B = $a
        }
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown field `foo`"),
        "{err:#}"
    );
}

#[test]
fn nested_empty_map_literal_preserves_shape() {
    // `[{}]` infers `LIST<Record([])>`, never bare `LIST`, so
    // `LIST<INT>` rejects it instead of passing silently. Direct
    // construction preserves `{}` which has no parsable spelling.
    for (decl, literal) in [
        ("LIST<INT>", "[{}]"),
        ("LIST<MAP<req: INT>>", "[{}]"),
        ("MAP<a: MAP<req: INT>>", "{a: {}, extra: 1}"),
    ] {
        let fs = MockFs::new();
        let steps = parse_entry(&format!("LET $v: {decl} = {literal}"));
        let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("TypeMismatch")
                || rendered.contains("missing field")
                || rendered.contains("unknown field"),
            "{decl} = {literal} must fail, got: {rendered}"
        );
    }
}

#[test]
fn scalar_coercion_never_applies_inside_collections() {
    // Runtime `check_value` rejects scalar coercions inside `ListOf`,
    // `MapOf`, and `Record`; static must agree. `INT` into `FLOAT`
    // passes at scalar positions but fails inside a list.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        LET $x: LIST<FLOAT> = [1]
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("FLOAT") && rendered.contains("INT"),
        "INT into FLOAT inside LIST must fail naming both: {rendered}"
    );
    // Scalar positions still coerce: INT into FLOAT passes bare.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        LET $x: FLOAT = 1
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("scalar INT into FLOAT still coerces");
    assert!(bindings.contains_key("x"));
}

#[test]
fn mixed_func_type_harvest_resolves_type() {
    // Scanner covers mixed `[FUNC F, TYPE T FROM "f"]` harvests:
    // the type side resolves even when funcs ride along.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "base_mixed.oxdock",
        indoc! {r#"
            TYPE T = STRING
            FUNC F(): STRING {
                RETURN "hi"
            }
            EXPORT TYPE T
            EXPORT F
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [FUNC F, TYPE T FROM "base_mixed.oxdock"]
        LET $v: T = "ok"
    "#});
    let (_, _, bindings) = run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("mixed harvest resolves type");
    assert_eq!(bindings.get("v").and_then(|v| v.as_str()), Some("ok"));
}

#[test]
fn bare_harvest_of_unexported_type_fails_closed() {
    // Export gate: harvesting a file-private type fails instead of
    // leaking it globally.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "private.oxdock",
        indoc! {r#"
            TYPE SECRET = STRING
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [TYPE SECRET FROM "private.oxdock"]
        LET $v: SECRET = "x"
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("SECRET"),
        "unexported harvest must fail naming it: {rendered}"
    );
}

#[test]
fn colliding_bare_harvests_fail_loud() {
    // Distinct sources for one bare name fail instead of first-wins.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "h1.oxdock",
        indoc! {r#"
            TYPE T = STRING
            EXPORT TYPE T
        "#},
    );
    seed_lib(
        &fs,
        "h2.oxdock",
        indoc! {r#"
            TYPE T = INT
            EXPORT TYPE T
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [TYPE T FROM "h1.oxdock"]
        IMPORT [TYPE T FROM "h2.oxdock"]
        LET $v: T = "x"
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("ambiguous") || rendered.contains("collides"),
        "colliding harvests must fail loudly: {rendered}"
    );
}

#[test]
fn handle_with_named_field_fails_arity() {
    // `HANDLE<x: INT>` is arity, not a shaped handle: both resolvers
    // reject named fields.
    let fs = MockFs::new();
    let steps = parse_entry(indoc! {r#"
        TYPE H = HANDLE<x: INT>
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("HANDLE"),
        "named HANDLE field must fail naming the rule: {rendered}"
    );
}

#[test]
fn collection_unions_and_nested_empties_match_runtime() {
    // Union elements, nested empty lists, empty maps in `MAP<INT>`,
    // and heterogeneous joins behave like the runtime walk: no scalar
    // coercion, yet `ANY`, bare unknowns, `Record` into `MapOf`, and
    // union membership still pass.
    for script in [
        // Member into own union passes.
        "LET $x: LIST<INT|STRING> = [1]",
        // Nested empty list defers like runtime.
        "LET $x: LIST<LIST<INT>> = [[]]",
        "LET $x: MAP<a: LIST<INT>> = {a: []}",
        // Empty record satisfies `MAP<INT>` vacuously.
        "LET $x: LIST<MAP<INT>> = [{}]",
        "LET $x: MAP<a: MAP<INT>> = {a: {}}",
        // Heterogeneous join defers optional-only record to runtime.
        "LET $x: LIST<MAP<a?: INT, b?: INT>> = [{a: 1}, {b: 2}]",
    ] {
        let fs = MockFs::new();
        let steps = parse_entry(script);
        let (_, _, bindings) = run_steps_with_manager(
            Box::new(fs),
            &steps,
            MockProcessManager::default(),
            ExecIo::new(),
        )
        .unwrap_or_else(|e| panic!("{script} must pass, got: {e:#}"));
        assert!(bindings.contains_key("x"), "{script} must bind $x");
    }
    // Scalar coercion into union members still fails.
    let fs = MockFs::new();
    let steps = parse_entry(r#"LET $x: LIST<FLOAT|STRING> = [1]"#);
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("TypeMismatch"),
        "INT into FLOAT|STRING must fail: {err:#}"
    );
}

#[test]
fn duplicate_map_literal_keys_use_last_wins() {
    // Runtime `BTreeMap` insert overwrites in order; static infers the
    // last type so `{a: "ok", a: 123}` fails `MAP<a: STRING>` and
    // passes `MAP<a: INT>`.
    for (decl, literal, ok) in [
        ("MAP<a: STRING>", r#"{a: "ok", a: 123}"#, false),
        ("MAP<a: INT>", r#"{a: "ok", a: 123}"#, true),
        ("MAP<a: STRING>", r#"{a: 123, a: "ok"}"#, true),
    ] {
        let fs = MockFs::new();
        let steps = parse_entry(&format!("LET $v: {decl} = {literal}"));
        if ok {
            run_steps_with_manager(
                Box::new(fs),
                &steps,
                MockProcessManager::default(),
                ExecIo::new(),
            )
            .unwrap_or_else(|e| panic!("{decl} = {literal} must pass, got: {e:#}"));
        } else {
            let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
            assert!(
                format!("{err:#}").contains("TypeMismatch"),
                "{decl} = {literal} must fail: {err:#}"
            );
        }
    }
}

#[test]
fn bare_harvest_reexport_without_local_type_fails_closed() {
    // Parser gates `EXPORT TYPE` on a local `TYPE`: a bare harvest
    // without a local definition cannot be re-exported, so the
    // attempt fails closed at parse instead of leaking.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "c_trans.oxdock",
        indoc! {r#"
            TYPE T = STRING
            EXPORT TYPE T
        "#},
    );
    seed_lib(
        &fs,
        "a_trans.oxdock",
        indoc! {r#"
            IMPORT [TYPE T FROM "c_trans.oxdock"]
            EXPORT TYPE T
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["a_trans.oxdock" AS A]
        LET $x: A::T = "ok"
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("EXPORT TYPE") || format!("{err:#}").contains("does not match"),
        "harvest re-export without local TYPE must fail closed: {err:#}"
    );
}

#[test]
fn broken_export_never_resolves_through_unrelated_harvest() {
    // `a` broken-exports `T`; `b` harvests an unrelated `T` from `c`.
    // `A::T` must fail closed, never resolve through `b`'s harvest.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "c_iso.oxdock",
        indoc! {r#"
            TYPE T = STRING
            EXPORT TYPE T
        "#},
    );
    seed_lib(
        &fs,
        "a_broken.oxdock",
        indoc! {r#"
            TYPE T = NOPE
            EXPORT TYPE T
        "#},
    );
    seed_lib(
        &fs,
        "b_harvest.oxdock",
        indoc! {r#"
            IMPORT [TYPE T FROM "c_iso.oxdock"]
            TYPE U = STRING
            EXPORT TYPE U
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["a_broken.oxdock" AS A]
        IMPORT ["b_harvest.oxdock" AS B]
        LET $x: A::T = "ok"
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown"),
        "broken A::T must fail closed via typing: {err:#}"
    );
}

#[test]
fn cross_unit_distinct_bare_harvests_collide() {
    // Bare harvests isolate per unit at runtime, so distinct sources
    // for the same bare name in different files stay green when only
    // qualified reads observe them. Same-source private harvests in
    // distinct units stay green.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "v1_priv.oxdock",
        indoc! {r#"
            TYPE HELPER = STRING
            EXPORT TYPE HELPER
        "#},
    );
    seed_lib(
        &fs,
        "mod_a_priv.oxdock",
        indoc! {r#"
            IMPORT [TYPE HELPER FROM "v1_priv.oxdock"]
            TYPE A = STRING
            EXPORT TYPE A
        "#},
    );
    seed_lib(
        &fs,
        "mod_b_priv.oxdock",
        indoc! {r#"
            IMPORT [TYPE HELPER FROM "v1_priv.oxdock"]
            TYPE B = STRING
            EXPORT TYPE B
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["mod_a_priv.oxdock" AS A]
        IMPORT ["mod_b_priv.oxdock" AS B]
        LET $x: A::A = "ok"
        LET $y: B::B = "ok"
    "#});
    run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("same-source private harvests must not collide");
    // Distinct sources collide globally, statically and at runtime.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "v1_priv.oxdock",
        indoc! {r#"
            TYPE HELPER = STRING
            EXPORT TYPE HELPER
        "#},
    );
    seed_lib(
        &fs,
        "v2_priv.oxdock",
        indoc! {r#"
            TYPE HELPER = INT
            EXPORT TYPE HELPER
        "#},
    );
    seed_lib(
        &fs,
        "mod_a_priv.oxdock",
        indoc! {r#"
            IMPORT [TYPE HELPER FROM "v1_priv.oxdock"]
            TYPE A = STRING
            EXPORT TYPE A
        "#},
    );
    seed_lib(
        &fs,
        "mod_b_priv.oxdock",
        indoc! {r#"
            IMPORT [TYPE HELPER FROM "v2_priv.oxdock"]
            TYPE B = STRING
            EXPORT TYPE B
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["mod_a_priv.oxdock" AS A]
        IMPORT ["mod_b_priv.oxdock" AS B]
        LET $x: A::A = "ok"
    "#});
    // Per-unit isolation: private harvests in distinct units never
    // collide closure-wide; qualified reads resolve in defining
    // namespaces. Only same-unit top-level duplicates collide.
    run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .expect("isolated distinct-source harvests must not collide");
}

#[test]
fn qualified_builtin_generics_validate_alias() {
    // `BOGUS::LIST<INT>` never strips an undeclared alias, and a file
    // module owning `TYPE LIST` never builds the builtin.
    let fs = MockFs::new();
    let steps = parse_entry(r#"LET $x: BOGUS::LIST<INT> = [1]"#);
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown"),
        "BOGUS::LIST must fail unknown: {err:#}"
    );
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib_list.oxdock",
        indoc! {r#"
            TYPE LIST = STRING
            EXPORT TYPE LIST
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT ["lib_list.oxdock" AS LIB]
        LET $x: LIB::LIST<INT> = "ok"
    "#});
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("no args") || format!("{err:#}").contains("LIST"),
        "LIB::LIST<INT> must not build builtin: {err:#}"
    );
    let fs = MockFs::new();
    let steps = parse_entry(r#"LET $x: A::B::LIST<INT> = [1]"#);
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown") || format!("{err:#}").contains("trailing text"),
        "multi-separator head must fail unknown: {err:#}"
    );
}

#[test]
fn optional_field_never_satisfies_required_in_collections() {
    // An optional field may be absent at runtime, so it never
    // satisfies a required field inside collections or nested records.
    // Values below carry the key, so only the static gate can fail:
    // runtime alone would pass.
    for script in [
        r#"LET $opt: MAP<req?: INT> = {req: 1}
LET $xs: LIST<MAP<req: INT>> = [$opt]"#,
        r#"LET $opt: MAP<req?: INT> = {req: 1}
LET $m: MAP<nested: MAP<req: INT>> = {nested: $opt}"#,
    ] {
        let fs = MockFs::new();
        let steps = parse_entry(script);
        let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
        assert!(
            format!("{err:#}").contains("missing field")
                || format!("{err:#}").contains("TypeMismatch"),
            "optional into required must fail: {script}: {err:#}"
        );
    }
}

#[test]
fn heterogeneous_record_lists_join_structurally() {
    // Structurally joinable record lists pass statically and at runtime:
    // subset fields turn optional, key order never matters.
    for script in [
        r#"LET $x: LIST<MAP<id: INT, note?: STRING>> = [{id: 1}, {id: 2, note: "ok"}]"#,
        r#"LET $x: LIST<MAP<a: INT, b: INT>> = [{a: 1, b: 2}, {b: 2, a: 1}]"#,
    ] {
        let fs = MockFs::new();
        let steps = parse_entry(script);
        let (_, _, bindings) = run_steps_with_manager(
            Box::new(fs),
            &steps,
            MockProcessManager::default(),
            ExecIo::new(),
        )
        .unwrap_or_else(|e| panic!("{script} must pass, got: {e:#}"));
        assert!(bindings.contains_key("x"), "{script} must bind $x");
    }
}

#[test]
fn const_unknown_alias_fails_closed() {
    // Unknown `$ALIAS::NAME` const reads fail on every path, never `Any`:
    // both the closure run and the standalone single-file static check.
    let steps = parse_entry(r#"LET $x: STRING = $NOPE::MISSING"#);
    let fs = MockFs::new();
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("unknown")
            || format!("{err:#}").contains("no alias")
            || format!("{err:#}").contains("NOPE"),
        "unknown const alias must fail closed: {err:#}"
    );
    let fs = MockFs::new();
    let state = create_exec_state(fs);
    let err = super::static_check::validate_script_types_counted(&steps, &state)
        .map(|_| ())
        .map_err(anyhow::Error::from)
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("unknown")
            || format!("{err:#}").contains("no alias")
            || format!("{err:#}").contains("NOPE"),
        "standalone static check must fail closed: {err:#}"
    );
}

#[test]
fn map_value_payload_against_required_record_fields() {
    let cases: Vec<(&str, bool)> = vec![
        (
            "LET $m: MAP<STRING> = {req: \"bad\"}\nLET $xs: LIST<MAP<req: INT>> = [$m]",
            false,
        ),
        (
            "FUNC F($m: MAP<STRING>): LIST<MAP<req: INT>> { RETURN [$m] }",
            false,
        ),
        (
            "LET $m: MAP<INT|STRING> = {a: 1, b: \"ok\"}\nLET $xs: LIST<MAP<a: INT, b: STRING>> = [$m]",
            true,
        ),
    ];
    for (script, ok) in cases {
        let fs = MockFs::new();
        let steps = parse_entry(script);
        if ok {
            run_steps_with_manager(
                Box::new(fs),
                &steps,
                MockProcessManager::default(),
                ExecIo::new(),
            )
            .unwrap_or_else(|e| panic!("{script} must pass, got: {e:#}"));
        } else {
            let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
            assert!(
                format!("{err:#}").contains("TypeMismatch")
                    || format!("{err:#}").contains("missing field")
                    || format!("{err:#}").contains("declares"),
                "{script} must fail: {err:#}"
            );
        }
    }
}

#[test]
fn discriminated_record_lists_target_unions() {
    let steps = parse_entry(
        r#"LET $xs: LIST<MAP<kind: STRING, val: INT> | MAP<kind: STRING, err: STRING>> = [{kind: "ok", val: 1}, {kind: "err", err: "boom"}]"#,
    );
    let fs = MockFs::new();
    run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    )
    .unwrap_or_else(|e| panic!("discriminated list must pass, got: {e:#}"));
    let steps = parse_entry(
        r#"LET $xs: LIST<MAP<kind: STRING, val: INT> | MAP<kind: STRING, err: STRING>> = [{kind: "ok", val: 1}, {kind: "bad"}]"#,
    );
    let fs = MockFs::new();
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("TypeMismatch")
            || format!("{err:#}").contains("missing field")
            || format!("{err:#}").contains("unknown field"),
        "bad discriminated element must fail: {err:#}"
    );
}

#[test]
fn heterogeneous_maplike_lists_keep_element_shapes() {
    let cases: Vec<(&str, bool)> = vec![
        (
            "FUNC F($m: MAP<STRING>, $n: MAP<BOOL>): LIST<MAP<INT>> { RETURN [$m, $n] }",
            false,
        ),
        (
            "FUNC G($m: MAP<STRING>): LIST<MAP<req: INT>> { RETURN [{}, $m] }",
            false,
        ),
        (
            "FUNC H($dyn: MAP<ANY>): LIST<MAP<req: INT>> { RETURN [{req: \"bad\"}, $dyn] }",
            false,
        ),
        (
            "FUNC L(): LIST<LIST<BOOL>> { RETURN [[1], [\"bad\"]] }",
            false,
        ),
        (
            "LET $m: MAP<INT> = {a: 1}\nLET $n: MAP<STRING> = {b: \"ok\"}\nLET $ys: LIST<MAP<INT|STRING>> = [$m, $n]",
            true,
        ),
        ("LET $xs: LIST<LIST<INT|STRING>> = [[1], [\"ok\"]]", true),
    ];
    for (script, ok) in cases {
        let fs = MockFs::new();
        let steps = parse_entry(script);
        if ok {
            run_steps_with_manager(
                Box::new(fs),
                &steps,
                MockProcessManager::default(),
                ExecIo::new(),
            )
            .unwrap_or_else(|e| panic!("{script} must pass, got: {e:#}"));
        } else {
            let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
            assert!(
                format!("{err:#}").contains("TypeMismatch")
                    || format!("{err:#}").contains("missing field")
                    || format!("{err:#}").contains("unknown field")
                    || format!("{err:#}").contains("declares"),
                "{script} must fail: {err:#}"
            );
        }
    }
}

#[test]
fn nested_reordered_records_deduplicate() {
    // Parser requires the LET annotation (parser.rs rejects untyped
    // bindings), so the annotation stays; the deduplicated inferred
    // type itself is exercised by
    // `structural_tags_equal_is_recursively_order_free` in
    // static_check::tests. This pins precise end-to-end projection.
    // The refusal reads the deduplicated `.a: INT` leaf into a slot
    // `INT` never coerces to: the projection stays precise and the
    // failure stays strict. (`BOOL` would admit `1`/`0` by value.)
    let steps = parse_entry(
        r#"LET $xs: LIST<MAP<nested: MAP<a: INT, b: INT>>> = [{nested: {a: 1, b: 2}}, {nested: {b: 2, a: 1}}]
LET $bad: DURATION = $xs.0.nested.a"#,
    );
    let fs = MockFs::new();
    let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
    assert!(
        format!("{err:#}").contains("TypeMismatch"),
        "nested reordered records must stay precise: {err:#}"
    );
}

#[test]
fn zero_bare_harvest_qualified_collision_fails_closed() {
    // Zero bare harvests: the qualified projection must still observe
    // both imports, so a second `A::T` with a different shape fails
    // at the second `IMPORT` even with no `A::T` use site. Routes
    // through `run_steps_with_manager` (compile plus `bind_program`)
    // so a projection bypass fails here.
    for second in [
        "IMPORT [\"b.oxfile\" AS A]",
        "IMPORT [TYPE T FROM \"b.oxfile\" AS A]",
    ] {
        let fs = MockFs::new();
        seed_lib(
            &fs,
            "a.oxfile",
            indoc! {r#"
                TYPE T = INT
                EXPORT [TYPE T]
            "#},
        );
        seed_lib(
            &fs,
            "b.oxfile",
            indoc! {r#"
                TYPE T = STRING
                EXPORT [TYPE T]
            "#},
        );
        // Both imports guard-gated (parser rejects an unguarded
        // duplicate): with both flags set both sites execute and the
        // second `A::T` collides despite zero bare harvests.
        let steps = parse_entry(&format!(
            "IMPORT [STD]\nENV USE_A = \"1\"\nENV USE_B = \"1\"\n[env:USE_A] IMPORT [\"a.oxfile\" AS A]\n[env:USE_B] {second}\n"
        ));
        let err = run_expect_err(Box::new(fs), &steps, MockProcessManager::default());
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("collides"),
            "second import ({second}) must collide: {rendered}"
        );
    }
}

#[test]
fn distinct_bare_host_harvests_collide_on_record() {
    // Collision collection reads bare host harvests through
    // `bare_type_harvest`: recording a second bare harvest of the
    // same name with a distinct shape fails closed with the keyed
    // collision diagnostic. Production path via
    // `record_executed_import_site` on a manually retained closure
    // (static collection would reject the duplicate first, so the
    // record path is pinned directly).
    use super::closure::{ImportDirective, ImportSiteId, ImportSiteKey, SitedDirective, UnitId};
    use super::import::{ENTRY_UNIT, record_executed_import_site};
    use super::state::{RetainedClosure, RetainedTypeHarvest, TypeHarvestOrigin};
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state
        .type_env
        .insert_host_type("HOST_A", "T", oxdock_parser::TypeTag::Int);
    state
        .type_env
        .insert_host_type("HOST_B", "T", oxdock_parser::TypeTag::String);
    let mut retained = RetainedClosure::default();
    retained.directives.insert(
        ENTRY_UNIT.to_string(),
        vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::HostTypes {
                    host: "HOST_A".to_string(),
                    alias: None,
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 1,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::HostTypes {
                    host: "HOST_B".to_string(),
                    alias: None,
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(2),
                step_idx: 2,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::HostTypes {
                    host: "HOST_B".to_string(),
                    alias: Some("B".to_string()),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
        ],
    );
    // Retained edges mirror what `compile_closure` would persist:
    // the single-name lookup serves pre-insert entries from these
    // (the aliased site retains no edge, like the retention path).
    retained.type_harvests.insert(
        ENTRY_UNIT.to_string(),
        vec![
            RetainedTypeHarvest {
                site: ImportSiteId(0),
                is_unit_top: true,
                name: "T".to_string(),
                origin: TypeHarvestOrigin::Host {
                    host: "HOST_A".to_string(),
                },
            },
            RetainedTypeHarvest {
                site: ImportSiteId(1),
                is_unit_top: true,
                name: "T".to_string(),
                origin: TypeHarvestOrigin::Host {
                    host: "HOST_B".to_string(),
                },
            },
        ],
    );
    state.closure = std::sync::Arc::new(retained);
    record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::HostTypes {
            host: "HOST_A".to_string(),
            alias: None,
            types: vec!["T".to_string()],
        }),
    )
    .expect("first bare host harvest records");
    // An aliased harvest records cleanly: it contributes no bare
    // bindings. This pins `bare_type_harvest` against `type_harvest`,
    // which would project the aliased site and collide below.
    record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::HostTypes {
            host: "HOST_B".to_string(),
            alias: Some("B".to_string()),
            types: vec!["T".to_string()],
        }),
    )
    .expect("aliased host harvest records without colliding");
    let err = record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::HostTypes {
            host: "HOST_B".to_string(),
            alias: None,
            types: vec!["T".to_string()],
        }),
    )
    .expect_err("distinct bare host shape must collide");
    assert!(
        format!("{err:#}").contains("collides"),
        "second bare host harvest must collide: {err:#}"
    );
}

#[test]
fn distinct_bare_file_harvests_collide_on_record() {
    // Collision collection reads file harvests through the shared
    // `type_harvest` projection, branching once on its alias:
    // bare names bind bare keys, qualified names bind qualified
    // keys. Production path via
    // `record_executed_import_site` on a manually retained closure
    // (static collection would reject the duplicate first, so the
    // record path is pinned directly).
    use super::closure::{ImportDirective, ImportSiteId, ImportSiteKey, SitedDirective, UnitId};
    use super::import::{ENTRY_UNIT, record_executed_import_site};
    use super::state::{RetainedClosure, RetainedTypeHarvest, TypeHarvestOrigin};
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut retained = RetainedClosure::default();
    retained.type_aliases.insert(
        "lib/a".to_string(),
        vec![super::type_binder::BoundTypeAlias {
            name: "T".to_string(),
            tag: oxdock_parser::TypeTag::Int,
            target: "A_RAW".to_string(),
            site: super::type_binder::DefSite::new(1, 1),
            scope: Some(super::type_binder::ScopeId(0)),
            is_unit_top: true,
        }],
    );
    retained.type_aliases.insert(
        "lib/b".to_string(),
        vec![super::type_binder::BoundTypeAlias {
            name: "T".to_string(),
            tag: oxdock_parser::TypeTag::String,
            target: "B_RAW".to_string(),
            site: super::type_binder::DefSite::new(1, 1),
            scope: Some(super::type_binder::ScopeId(0)),
            is_unit_top: true,
        }],
    );
    retained.type_aliases.insert(
        "lib/c".to_string(),
        vec![super::type_binder::BoundTypeAlias {
            name: "T".to_string(),
            tag: oxdock_parser::TypeTag::Int,
            target: "C_RAW".to_string(),
            site: super::type_binder::DefSite::new(1, 1),
            scope: Some(super::type_binder::ScopeId(0)),
            is_unit_top: true,
        }],
    );
    retained.directives.insert(
        ENTRY_UNIT.to_string(),
        vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                defining: Some("lib/a".to_string()),
                directive: ImportDirective::FileHarvest {
                    path: "lib/a".to_string(),
                    alias: None,
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 1,
                is_unit_top: true,
                guard: None,
                defining: Some("lib/b".to_string()),
                directive: ImportDirective::FileHarvest {
                    path: "lib/b".to_string(),
                    alias: None,
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(2),
                step_idx: 2,
                is_unit_top: true,
                guard: None,
                defining: Some("lib/b".to_string()),
                directive: ImportDirective::FileHarvest {
                    path: "lib/b".to_string(),
                    alias: Some("B".to_string()),
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(3),
                step_idx: 3,
                is_unit_top: true,
                guard: None,
                defining: Some("lib/c".to_string()),
                directive: ImportDirective::FileHarvest {
                    path: "lib/c".to_string(),
                    alias: Some("B".to_string()),
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
        ],
    );
    // Retained edges mirror what `compile_closure` would persist:
    // bare sites retain File-origin edges, aliased sites retain
    // none, like the retention path.
    retained.type_harvests.insert(
        ENTRY_UNIT.to_string(),
        vec![
            RetainedTypeHarvest {
                site: ImportSiteId(0),
                is_unit_top: true,
                name: "T".to_string(),
                origin: TypeHarvestOrigin::File {
                    file: "lib/a".to_string(),
                },
            },
            RetainedTypeHarvest {
                site: ImportSiteId(1),
                is_unit_top: true,
                name: "T".to_string(),
                origin: TypeHarvestOrigin::File {
                    file: "lib/b".to_string(),
                },
            },
        ],
    );
    state.closure = std::sync::Arc::new(retained);
    record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::FileHarvest {
            path: "lib/a".to_string(),
            alias: None,
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        }),
    )
    .expect("first bare file harvest records");
    // An aliased harvest binds a qualified name only, so it records
    // cleanly beside the bare harvest. This pins the bare branch to
    // the alias-None arm: binding it as a bare key would collide
    // below.
    record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::FileHarvest {
            path: "lib/b".to_string(),
            alias: Some("B".to_string()),
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        }),
    )
    .expect("aliased file harvest records without colliding");
    let err = record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::FileHarvest {
            path: "lib/b".to_string(),
            alias: None,
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        }),
    )
    .expect_err("distinct bare file shape must collide");
    assert!(
        format!("{err:#}").contains("collides"),
        "second bare file harvest must collide: {err:#}"
    );
    // Same qualified name with a distinct shape collides through the
    // `type_harvest` branch, pinning qualified collection against
    // accidental deletion.
    let err = record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::FileHarvest {
            path: "lib/c".to_string(),
            alias: Some("B".to_string()),
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        }),
    )
    .expect_err("distinct qualified file shape must collide");
    assert!(
        format!("{err:#}").contains("collides"),
        "second qualified file harvest must collide: {err:#}"
    );
}

#[test]
fn qualified_harvest_entry_serves_executed_aliased_site() {
    // Single-name qualified reads route through the shared
    // `type_harvest` projection: an executed aliased harvest serves
    // its `ALIAS::TYPE` entry with the defining unit's raw and shape,
    // while nothing executed serves nothing. Production path via
    // `harvest_entry_for_unit` on a manually retained closure (the
    // record path populates the executed set, like execution would).
    use super::closure::{ImportDirective, ImportSiteId, ImportSiteKey, SitedDirective, UnitId};
    use super::import::{ENTRY_UNIT, record_executed_import_site};
    use super::state::RetainedClosure;
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut retained = RetainedClosure::default();
    retained.type_aliases.insert(
        "lib/a".to_string(),
        vec![super::type_binder::BoundTypeAlias {
            name: "T".to_string(),
            tag: oxdock_parser::TypeTag::String,
            target: "A_RAW".to_string(),
            site: super::type_binder::DefSite::new(1, 1),
            scope: Some(super::type_binder::ScopeId(0)),
            is_unit_top: true,
        }],
    );
    retained.directives.insert(
        ENTRY_UNIT.to_string(),
        vec![SitedDirective {
            unit: UnitId::ENTRY,
            site: ImportSiteId(0),
            step_idx: 0,
            is_unit_top: true,
            guard: None,
            defining: Some("lib/a".to_string()),
            directive: ImportDirective::FileHarvest {
                path: "lib/a".to_string(),
                alias: Some("A".to_string()),
                funcs: Vec::new(),
                types: vec!["T".to_string()],
                span: oxdock_diagnostics::Span::default(),
            },
        }],
    );
    state.closure = std::sync::Arc::new(retained);
    assert!(
        state.harvest_entry_for_unit(ENTRY_UNIT, "A::T").is_none(),
        "unexecuted aliased harvest serves nothing"
    );
    record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::FileHarvest {
            path: "lib/a".to_string(),
            alias: Some("A".to_string()),
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        }),
    )
    .expect("aliased file harvest records");
    let entry = state
        .harvest_entry_for_unit(ENTRY_UNIT, "A::T")
        .expect("executed aliased harvest serves its qualified entry");
    assert_eq!(entry.raw.0, "A_RAW");
    assert!(
        state
            .harvest_entry_for_unit(ENTRY_UNIT, "A::MISSING")
            .is_none(),
        "unlisted qualified names stay absent"
    );
    assert!(
        state.harvest_entry_for_unit(ENTRY_UNIT, "T").is_none(),
        "aliased harvests open no bare name"
    );
}

#[test]
fn harvest_visible_names_serve_executed_qualified_harvests() {
    // Names-only projection reads qualified names through the shared
    // `type_harvest` projection: executed aliased harvests publish
    // their `ALIAS::TYPE` keys, while unresolvable sites and bare
    // harvests publish none. Production path via
    // `harvest_visible_for_unit` on a manually retained closure (the
    // record path populates the executed set, like execution would).
    use super::closure::{ImportDirective, ImportSiteId, ImportSiteKey, SitedDirective, UnitId};
    use super::import::{ENTRY_UNIT, harvest_visible_for_unit, record_executed_import_site};
    use super::state::RetainedClosure;
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut retained = RetainedClosure::default();
    retained.directives.insert(
        ENTRY_UNIT.to_string(),
        vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                defining: Some("lib/a".to_string()),
                directive: ImportDirective::FileHarvest {
                    path: "lib/a".to_string(),
                    alias: Some("A".to_string()),
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 1,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::FileHarvest {
                    path: "lib/b".to_string(),
                    alias: Some("B".to_string()),
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(2),
                step_idx: 2,
                is_unit_top: true,
                guard: None,
                defining: Some("lib/c".to_string()),
                directive: ImportDirective::FileHarvest {
                    path: "lib/c".to_string(),
                    alias: None,
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
        ],
    );
    state.closure = std::sync::Arc::new(retained);
    assert!(
        !harvest_visible_for_unit(&state, ENTRY_UNIT).contains("A::T"),
        "unexecuted aliased harvest publishes nothing"
    );
    record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::FileHarvest {
            path: "lib/a".to_string(),
            alias: Some("A".to_string()),
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        }),
    )
    .expect("aliased file harvest records");
    assert!(
        harvest_visible_for_unit(&state, ENTRY_UNIT).contains("A::T"),
        "executed aliased harvest publishes its qualified name"
    );
    // Unresolvable sites record cleanly but publish no name,
    // pinning the defining gate against deletion.
    record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::FileHarvest {
            path: "lib/b".to_string(),
            alias: Some("B".to_string()),
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        }),
    )
    .expect("unresolvable aliased harvest records");
    assert!(
        !harvest_visible_for_unit(&state, ENTRY_UNIT).contains("B::T"),
        "unresolvable sites publish no qualified name"
    );
    // Bare harvests publish no qualifier, pinning the alias-Some
    // arm against a bare-reading substitution.
    record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::FileHarvest {
            path: "lib/c".to_string(),
            alias: None,
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        }),
    )
    .expect("bare file harvest records");
    assert_eq!(
        harvest_visible_for_unit(&state, ENTRY_UNIT),
        std::collections::HashSet::from(["A::T".to_string()]),
        "only the resolved qualified name is visible"
    );
}

#[test]
fn harvest_bindings_serve_executed_qualified_harvest() {
    // Full bindings map reads qualified entries through the shared
    // `type_harvest` projection: an executed aliased harvest serves
    // its `ALIAS::TYPE` entry with the defining unit's raw, while
    // unresolvable sites and bare harvests serve nothing. Production
    // path via `visible_harvest_entries_for_unit` on a manually
    // retained closure (the record path populates the executed set,
    // like execution would).
    use super::closure::{ImportDirective, ImportSiteId, ImportSiteKey, SitedDirective, UnitId};
    use super::import::{ENTRY_UNIT, record_executed_import_site};
    use super::state::RetainedClosure;
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    let mut retained = RetainedClosure::default();
    retained.type_aliases.insert(
        "lib/a".to_string(),
        vec![super::type_binder::BoundTypeAlias {
            name: "T".to_string(),
            tag: oxdock_parser::TypeTag::String,
            target: "A_RAW".to_string(),
            site: super::type_binder::DefSite::new(1, 1),
            scope: Some(super::type_binder::ScopeId(0)),
            is_unit_top: true,
        }],
    );
    retained.directives.insert(
        ENTRY_UNIT.to_string(),
        vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                defining: Some("lib/a".to_string()),
                directive: ImportDirective::FileHarvest {
                    path: "lib/a".to_string(),
                    alias: Some("A".to_string()),
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 1,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::FileHarvest {
                    path: "lib/b".to_string(),
                    alias: Some("B".to_string()),
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(2),
                step_idx: 2,
                is_unit_top: true,
                guard: None,
                defining: Some("lib/c".to_string()),
                directive: ImportDirective::FileHarvest {
                    path: "lib/c".to_string(),
                    alias: None,
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
        ],
    );
    state.closure = std::sync::Arc::new(retained);
    assert!(
        !state
            .visible_harvest_entries_for_unit(ENTRY_UNIT)
            .contains_key("A::T"),
        "unexecuted aliased harvest binds nothing"
    );
    record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::FileHarvest {
            path: "lib/a".to_string(),
            alias: Some("A".to_string()),
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        }),
    )
    .expect("aliased file harvest records");
    let entry = state
        .visible_harvest_entries_for_unit(ENTRY_UNIT)
        .remove("A::T")
        .expect("executed aliased harvest binds its qualified entry");
    assert_eq!(entry.raw.0, "A_RAW");
    assert!(!entry.from_host, "file harvests bind file-owned");
    // Unresolvable sites record cleanly but bind nothing, pinning
    // the defining gate against deletion.
    record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::FileHarvest {
            path: "lib/b".to_string(),
            alias: Some("B".to_string()),
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        }),
    )
    .expect("unresolvable aliased harvest records");
    assert!(
        !state
            .visible_harvest_entries_for_unit(ENTRY_UNIT)
            .contains_key("B::T"),
        "unresolvable sites bind no qualified entry"
    );
    // Bare harvests bind no qualifier, pinning the alias-Some arm
    // against a bare-reading substitution.
    record_executed_import_site(
        &mut state,
        ENTRY_UNIT,
        Some(ImportSiteKey::FileHarvest {
            path: "lib/c".to_string(),
            alias: None,
            funcs: Vec::new(),
            types: vec!["T".to_string()],
        }),
    )
    .expect("bare file harvest records");
    let bindings = state.visible_harvest_entries_for_unit(ENTRY_UNIT);
    let keys: std::collections::HashSet<&str> = bindings.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        std::collections::HashSet::from(["A::T"]),
        "only the resolved qualified entry is bound"
    );
}

#[test]
fn capture_bind_serves_bound_tag_without_spelling() {
    // Bound-only capture pin: the `Sink` capture arm serves the
    // retained bound tag when the spelling cannot resolve, proving
    // `assign_capture` reads `bound_bind_tag_or_resolve` (and the
    // flow path threads real coordinates) instead of spelling
    // alone. The `Import` arm rides the same helper (covered by
    // `file_import_let_capture_binds_top_level_return`); the `Call`
    // arm shares it by construction.
    use super::closure::UnitId;
    use super::import::ENTRY_UNIT;
    use super::state::RetainedClosure;
    use super::type_binder::{BoundBind, ScopeGraph, ScopeId, ScopeKind, ScopeNode, SlotId};
    use oxdock_parser::BindRhs;
    const LINE: usize = 7;
    const COL: usize = 3;
    const MISSING: &str = "BOUND_ONLY_MISSING_ALIAS";
    let mut retained = RetainedClosure::default();
    retained
        .directives
        .insert(ENTRY_UNIT.to_string(), Vec::new());
    retained.scopes.insert(
        ENTRY_UNIT.to_string(),
        ScopeGraph {
            unit: UnitId::ENTRY,
            scopes: vec![ScopeNode {
                unit: UnitId::ENTRY,
                parent: None,
                kind: ScopeKind::UnitRoot,
                slots: Vec::new(),
                open_site: super::type_binder::DefSite::unknown(),
                guard: None,
            }],
            root: ScopeId(0),
            slots: Default::default(),
            type_decl_scopes: Default::default(),
        },
    );
    retained.binds.insert(
        ENTRY_UNIT.to_string(),
        vec![BoundBind {
            slot: SlotId(0),
            name: "s".to_string(),
            tag: oxdock_parser::TypeTag::String,
            scope: ScopeId(0),
            is_unit_top: true,
            is_const: false,
            site: super::type_binder::DefSite::new(LINE, COL),
        }],
    );
    let mut state = create_exec_state(MockFs::new());
    state.closure = std::sync::Arc::new(retained);
    let kind = StepKind::Bind {
        var: "$s".to_string(),
        decl_type: MISSING.to_string(),
        is_const: false,
        rhs: BindRhs::Capture(Box::new(StepKind::Echo("hi".into()))),
    };
    // Mismatched coordinates miss the retained bind and fall back
    // to the spelling, which fails closed on the unknown name.
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
        state: &mut state,
        process: &mut proc,
        cmd: &kind,
        generation: 0,
        idx: 0,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        tty: None,
        site: super::type_binder::DefSite::new(LINE + 100, COL + 100),
    })
    .expect_err("mismatched coordinates must fall back to spelling");
    assert_eq!(err.key(), diagnostics::KEY_DSL_TYPING_UNKNOWN);
    // Exact coordinates serve the retained `STRING` tag with no
    // spelling resolution, binding the captured stdout.
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
        state: &mut state,
        process: &mut proc,
        cmd: &kind,
        generation: 0,
        idx: 0,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        tty: None,
        site: super::type_binder::DefSite::new(LINE, COL),
    })
    .expect("bound tag serves the capture without spelling");
    assert!(matches!(flow, super::steps::Flow::Done));
    let (tag, value) = state.get_var_typed("s").expect("capture binds $s");
    assert!(
        super::typing::tags_equal(&tag, &oxdock_parser::TypeTag::String),
        "bound tag is STRING"
    );
    assert!(
        value.as_str().is_some_and(|s| s.contains("hi")),
        "sink capture binds stdout through the bound tag"
    );
}

#[test]
fn async_bind_serves_bound_tag_without_spelling() {
    // Bound-only async pin: the spawn arm serves the retained bound
    // tag when the spelling cannot resolve, proving
    // `dispatch_assign_async` reads `bound_bind_tag_or_resolve` (and
    // the flow path threads real coordinates) instead of spelling
    // alone.
    use super::closure::UnitId;
    use super::import::ENTRY_UNIT;
    use super::state::RetainedClosure;
    use super::type_binder::{BoundBind, ScopeGraph, ScopeId, ScopeKind, ScopeNode, SlotId};
    use oxdock_parser::BindRhs;
    use std::sync::Arc;
    const LINE: usize = 11;
    const COL: usize = 5;
    const MISSING: &str = "BOUND_ONLY_MISSING_ALIAS";
    let mut retained = RetainedClosure::default();
    retained
        .directives
        .insert(ENTRY_UNIT.to_string(), Vec::new());
    retained.scopes.insert(
        ENTRY_UNIT.to_string(),
        ScopeGraph {
            unit: UnitId::ENTRY,
            scopes: vec![ScopeNode {
                unit: UnitId::ENTRY,
                parent: None,
                kind: ScopeKind::UnitRoot,
                slots: Vec::new(),
                open_site: super::type_binder::DefSite::unknown(),
                guard: None,
            }],
            root: ScopeId(0),
            slots: Default::default(),
            type_decl_scopes: Default::default(),
        },
    );
    retained.binds.insert(
        ENTRY_UNIT.to_string(),
        vec![BoundBind {
            slot: SlotId(0),
            name: "t".to_string(),
            tag: oxdock_parser::TypeTag::HandleOf(Arc::new(oxdock_parser::TypeTag::Void)),
            scope: ScopeId(0),
            is_unit_top: true,
            is_const: false,
            site: super::type_binder::DefSite::new(LINE, COL),
        }],
    );
    let mut state = create_exec_state(MockFs::new());
    state.closure = std::sync::Arc::new(retained);
    let kind = StepKind::Bind {
        var: "t".to_string(),
        decl_type: MISSING.to_string(),
        is_const: false,
        rhs: BindRhs::Async(Vec::new()),
    };
    // Mismatched coordinates miss the retained bind and fall back
    // to the spelling, which fails closed on the unknown name.
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
        state: &mut state,
        process: &mut proc,
        cmd: &kind,
        generation: 0,
        idx: 0,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        tty: None,
        site: super::type_binder::DefSite::new(LINE + 100, COL + 100),
    })
    .expect_err("mismatched coordinates must fall back to spelling");
    assert_eq!(err.key(), diagnostics::KEY_DSL_TYPING_UNKNOWN);
    // Exact coordinates serve the retained handle tag with no
    // spelling resolution, binding the spawned task handle.
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
        state: &mut state,
        process: &mut proc,
        cmd: &kind,
        generation: 0,
        idx: 0,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        tty: None,
        site: super::type_binder::DefSite::new(LINE, COL),
    })
    .expect("bound tag serves the async spawn without spelling");
    assert!(matches!(flow, super::steps::Flow::Done));
    let (tag, value) = state.get_var_typed("t").expect("async binds $t");
    assert!(
        super::typing::tags_equal(
            &tag,
            &oxdock_parser::TypeTag::HandleOf(Arc::new(oxdock_parser::TypeTag::Void))
        ),
        "bound tag is HANDLE<VOID>"
    );
    assert!(value.as_handle().is_some(), "async binds a task handle");
}

#[test]
fn await_bind_serves_bound_tag_without_spelling() {
    // Bound-only await pin: the join arm serves the retained bound
    // tag when the spelling cannot resolve, proving
    // `dispatch_await_capture` reads `bound_bind_tag_or_resolve` (and
    // the flow path threads real coordinates) instead of spelling
    // alone. An empty async body never returns, so the join takes
    // the zero-value branch through the same helper.
    use super::closure::UnitId;
    use super::import::ENTRY_UNIT;
    use super::state::RetainedClosure;
    use super::type_binder::{BoundBind, ScopeGraph, ScopeId, ScopeKind, ScopeNode, SlotId};
    use oxdock_parser::BindRhs;
    use std::sync::Arc;
    const T_LINE: usize = 21;
    const T_COL: usize = 7;
    const O_LINE: usize = 22;
    const O_COL: usize = 9;
    const MISSING: &str = "BOUND_ONLY_MISSING_ALIAS";
    let mut retained = RetainedClosure::default();
    retained
        .directives
        .insert(ENTRY_UNIT.to_string(), Vec::new());
    retained.scopes.insert(
        ENTRY_UNIT.to_string(),
        ScopeGraph {
            unit: UnitId::ENTRY,
            scopes: vec![ScopeNode {
                unit: UnitId::ENTRY,
                parent: None,
                kind: ScopeKind::UnitRoot,
                slots: Vec::new(),
                open_site: super::type_binder::DefSite::unknown(),
                guard: None,
            }],
            root: ScopeId(0),
            slots: Default::default(),
            type_decl_scopes: Default::default(),
        },
    );
    retained.binds.insert(
        ENTRY_UNIT.to_string(),
        vec![
            BoundBind {
                slot: SlotId(0),
                name: "t".to_string(),
                tag: oxdock_parser::TypeTag::HandleOf(Arc::new(oxdock_parser::TypeTag::Void)),
                scope: ScopeId(0),
                is_unit_top: true,
                is_const: false,
                site: super::type_binder::DefSite::new(T_LINE, T_COL),
            },
            BoundBind {
                slot: SlotId(1),
                name: "o".to_string(),
                tag: oxdock_parser::TypeTag::Int,
                scope: ScopeId(0),
                is_unit_top: true,
                is_const: false,
                site: super::type_binder::DefSite::new(O_LINE, O_COL),
            },
        ],
    );
    let retained = std::sync::Arc::new(retained);
    let spawn = StepKind::Bind {
        var: "t".to_string(),
        decl_type: MISSING.to_string(),
        is_const: false,
        rhs: BindRhs::Async(Vec::new()),
    };
    let join = StepKind::Bind {
        var: "o".to_string(),
        decl_type: MISSING.to_string(),
        is_const: false,
        rhs: BindRhs::Await {
            task_var: "t".to_string(),
        },
    };
    // Each join attempt consumes its task, so the miss and hit run
    // on fresh spawns; otherwise the miss would reap the task and
    // the hit would fail with task-not-found instead of the tag.
    let run_join = |site: super::type_binder::DefSite, idx: usize| {
        let mut state = create_exec_state(MockFs::new());
        state.closure = std::sync::Arc::clone(&retained);
        let mut proc = MockProcessManager::default();
        let flow =
            super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
                state: &mut state,
                process: &mut proc,
                cmd: &spawn,
                generation: 0,
                idx: 0,
                stdin: CommandStdin::Null,
                expose_stdin: false,
                out: None,
                err: None,
                out_pipe: None,
                stdin_pipe: None,
                tty: None,
                site: super::type_binder::DefSite::new(T_LINE, T_COL),
            })
            .expect("async spawn binds through the bound tag");
        assert!(matches!(flow, super::steps::Flow::Done));
        let mut proc = MockProcessManager::default();
        match super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
            state: &mut state,
            process: &mut proc,
            cmd: &join,
            generation: 0,
            idx,
            stdin: CommandStdin::Null,
            expose_stdin: false,
            out: None,
            err: None,
            out_pipe: None,
            stdin_pipe: None,
            tty: None,
            site,
        }) {
            Ok(flow) => {
                assert!(matches!(flow, super::steps::Flow::Done));
                Ok(state)
            }
            Err(err) => Err(err),
        }
    };
    // Mismatched coordinates miss the retained bind and fall back
    // to the spelling, which fails closed on the unknown name.
    let err = match run_join(
        super::type_binder::DefSite::new(O_LINE + 100, O_COL + 100),
        1,
    ) {
        Ok(_) => panic!("mismatched coordinates must fall back to spelling"),
        Err(err) => err,
    };
    assert_eq!(err.key(), diagnostics::KEY_DSL_TYPING_UNKNOWN);
    // Exact coordinates serve the retained `INT` tag with no
    // spelling resolution, binding the join zero value.
    let state = match run_join(super::type_binder::DefSite::new(O_LINE, O_COL), 2) {
        Ok(state) => state,
        Err(err) => panic!("bound tag serves the await join: {err:?}"),
    };
    let (tag, value) = state.get_var_typed("o").expect("await binds $o");
    assert!(
        super::typing::tags_equal(&tag, &oxdock_parser::TypeTag::Int),
        "bound tag is INT"
    );
    assert_eq!(value.as_i64(), Some(0), "empty task joins as INT 0");
}

#[test]
fn for_loop_serves_bound_tags_without_spelling() {
    // Bound-only loop pin: the header serves the retained bound tags
    // when the spellings cannot resolve, proving `for_loop` reads
    // `bound_bind_tag_or_resolve` (and the flow path threads real
    // coordinates) instead of spelling alone. List and map halves pin
    // the shared `resolve_for_key_tag` owner on both arms; the loop
    // bodies are empty so a successful header bind returns Done with
    // no post-loop vars.
    use super::closure::UnitId;
    use super::import::ENTRY_UNIT;
    use super::state::RetainedClosure;
    use super::type_binder::{BoundBind, ScopeGraph, ScopeId, ScopeKind, ScopeNode, SlotId};
    const LINE: usize = 31;
    const COL: usize = 13;
    const MISSING: &str = "BOUND_ONLY_MISSING_ALIAS";
    let mut retained = RetainedClosure::default();
    retained
        .directives
        .insert(ENTRY_UNIT.to_string(), Vec::new());
    retained.scopes.insert(
        ENTRY_UNIT.to_string(),
        ScopeGraph {
            unit: UnitId::ENTRY,
            scopes: vec![
                ScopeNode {
                    unit: UnitId::ENTRY,
                    parent: None,
                    kind: ScopeKind::UnitRoot,
                    slots: Vec::new(),
                    open_site: super::type_binder::DefSite::unknown(),
                    guard: None,
                },
                ScopeNode {
                    unit: UnitId::ENTRY,
                    parent: Some(ScopeId(0)),
                    kind: ScopeKind::Block,
                    slots: Vec::new(),
                    open_site: super::type_binder::DefSite::unknown(),
                    guard: None,
                },
            ],
            root: ScopeId(0),
            slots: Default::default(),
            type_decl_scopes: Default::default(),
        },
    );
    retained.binds.insert(
        ENTRY_UNIT.to_string(),
        vec![
            BoundBind {
                slot: SlotId(0),
                name: "i".to_string(),
                tag: oxdock_parser::TypeTag::Int,
                scope: ScopeId(1),
                is_unit_top: true,
                is_const: false,
                site: super::type_binder::DefSite::new(LINE, COL),
            },
            BoundBind {
                slot: SlotId(1),
                name: "v".to_string(),
                tag: oxdock_parser::TypeTag::String,
                scope: ScopeId(1),
                is_unit_top: true,
                is_const: false,
                site: super::type_binder::DefSite::new(LINE, COL),
            },
            BoundBind {
                slot: SlotId(2),
                name: "k".to_string(),
                tag: oxdock_parser::TypeTag::String,
                scope: ScopeId(1),
                is_unit_top: true,
                is_const: false,
                site: super::type_binder::DefSite::new(LINE, COL),
            },
            BoundBind {
                slot: SlotId(3),
                name: "w".to_string(),
                tag: oxdock_parser::TypeTag::String,
                scope: ScopeId(1),
                is_unit_top: true,
                is_const: false,
                site: super::type_binder::DefSite::new(LINE, COL),
            },
        ],
    );
    let mut state = create_exec_state(MockFs::new());
    state.closure = std::sync::Arc::new(retained);
    let kind = StepKind::For {
        key_var: Some("$i".to_string()),
        key_type: Some(MISSING.to_string()),
        var: "$v".to_string(),
        var_type: MISSING.to_string(),
        in_expr: Expr::List(vec![Expr::Literal(Value::string("a".to_string()))]),
        body: Vec::new(),
    };
    // Mismatched coordinates miss the retained binds and fall back
    // to the spellings, which fail closed on the unknown name.
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
        state: &mut state,
        process: &mut proc,
        cmd: &kind,
        generation: 0,
        idx: 0,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        tty: None,
        site: super::type_binder::DefSite::new(LINE + 100, COL + 100),
    })
    .expect_err("mismatched coordinates must fall back to spelling");
    assert_eq!(err.key(), diagnostics::KEY_DSL_TYPING_UNKNOWN);
    // Exact coordinates serve the retained `INT`/`STRING` tags with
    // no spelling resolution, running the loop to Done.
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
        state: &mut state,
        process: &mut proc,
        cmd: &kind,
        generation: 0,
        idx: 0,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        tty: None,
        site: super::type_binder::DefSite::new(LINE, COL),
    })
    .expect("bound tags serve the loop header without spelling");
    assert!(matches!(flow, super::steps::Flow::Done));
    // Map half: the same shared key-tag owner serves the map arm, so
    // reverting the map call site to `resolve_tag` fails here while
    // the list half stays green.
    let map_kind = StepKind::For {
        key_var: Some("$k".to_string()),
        key_type: Some(MISSING.to_string()),
        var: "$w".to_string(),
        var_type: MISSING.to_string(),
        in_expr: Expr::Map(vec![(
            "k".to_string(),
            Expr::Literal(Value::string("v".to_string())),
        )]),
        body: Vec::new(),
    };
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
        state: &mut state,
        process: &mut proc,
        cmd: &map_kind,
        generation: 0,
        idx: 1,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        tty: None,
        site: super::type_binder::DefSite::new(LINE + 100, COL + 100),
    })
    .expect_err("mismatched coordinates must fall back to spelling");
    assert_eq!(err.key(), diagnostics::KEY_DSL_TYPING_UNKNOWN);
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
        state: &mut state,
        process: &mut proc,
        cmd: &map_kind,
        generation: 0,
        idx: 2,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        tty: None,
        site: super::type_binder::DefSite::new(LINE, COL),
    })
    .expect("bound tags serve the map header without spelling");
    assert!(matches!(flow, super::steps::Flow::Done));
}

#[test]
fn define_func_serves_bound_sig_without_spelling() {
    // Bound-only signature pin: `define_func` serves the retained
    // bound signature when the spellings cannot resolve, proving the
    // definition path reads `bound_func_sig_or_resolve_for_unit` (and
    // the flow path threads real coordinates) instead of spelling
    // alone. The harvest and file-full registration sites share the
    // same helper by construction.
    use super::import::ENTRY_UNIT;
    use super::state::RetainedClosure;
    use super::type_binder::{BoundFuncSig, FuncReturnProof, FuncSymId};
    const LINE: usize = 41;
    const COL: usize = 7;
    const MISSING: &str = "BOUND_ONLY_MISSING_ALIAS";
    let mut retained = RetainedClosure::default();
    retained
        .directives
        .insert(ENTRY_UNIT.to_string(), Vec::new());
    retained.func_sigs.insert(
        ENTRY_UNIT.to_string(),
        vec![BoundFuncSig {
            sym: FuncSymId(0),
            name: "f".to_string(),
            params: vec![("x".to_string(), oxdock_parser::TypeTag::Int, false)],
            return_tag: oxdock_parser::TypeTag::String,
            scope: super::type_binder::ScopeId(0),
            is_unit_top: true,
            is_async: false,
            site: super::type_binder::DefSite::new(LINE, COL),
        }],
    );
    retained.return_proofs.insert(
        ENTRY_UNIT.to_string(),
        vec![FuncReturnProof {
            sym: FuncSymId(0),
            effective_return: oxdock_parser::TypeTag::String,
            has_return: true,
            falls_through: false,
        }],
    );
    let mut state = create_exec_state(MockFs::new());
    state.closure = std::sync::Arc::new(retained);
    let kind = StepKind::FuncDef {
        name: "f".to_string(),
        params: vec![oxdock_parser::SpelledParam {
            name: "$x".to_string(),
            type_spelling: MISSING.to_string(),
            optional: false,
        }],
        return_type: MISSING.to_string(),
        is_async: false,
        body: Vec::new(),
        docs: None,
    };
    // Mismatched coordinates miss the retained signature and fall
    // back to the spellings, which fail closed on the unknown name.
    let mut proc = MockProcessManager::default();
    let err = super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
        state: &mut state,
        process: &mut proc,
        cmd: &kind,
        generation: 0,
        idx: 0,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        tty: None,
        site: super::type_binder::DefSite::new(LINE + 100, COL + 100),
    })
    .expect_err("mismatched coordinates must fall back to spelling");
    assert_eq!(err.key(), diagnostics::KEY_DSL_FUNC_PARAM_TYPE);
    // Exact coordinates serve the retained `INT` param and `STRING`
    // return with no spelling resolution, defining `f`.
    let mut proc = MockProcessManager::default();
    let flow = super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
        state: &mut state,
        process: &mut proc,
        cmd: &kind,
        generation: 0,
        idx: 1,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        tty: None,
        site: super::type_binder::DefSite::new(LINE, COL),
    })
    .expect("bound signature serves the definition without spelling");
    assert!(matches!(flow, super::steps::Flow::Done));
    let entry = state
        .functions
        .get(&oxdock_parser::qualify(
            oxdock_parser::SCRIPT_MODULE_NAME,
            "f",
        ))
        .expect("define binds f");
    assert!(
        entry
            .meta
            .returns
            .as_ref()
            .is_some_and(|tag| super::typing::tags_equal(tag, &oxdock_parser::TypeTag::String)),
        "bound return tag is STRING"
    );
    let param = entry.meta.params.as_ref().and_then(|ps| ps.first());
    assert!(
        param.is_some_and(|p| p.name == "x"
            && p.param_type
                .as_ref()
                .is_some_and(|tag| super::typing::tags_equal(tag, &oxdock_parser::TypeTag::Int))
            && !p.optional),
        "bound param tag is INT {param:?}"
    );
}

/// Cross-unit frame-walk seed: ENTRY bare-calls `F` harvested from
/// `"lib.oxfile"`, so the frame walk serves the defining file's raw
/// frame with `module = Some("lib.oxfile")`. Named fields, never a
/// positional tuple: ten call-site values cannot be reordered
/// silently.
struct CrossUnitFrameSeed<'a> {
    fs: MockFs,
    seed_sig: bool,
    sig_site: super::type_binder::DefSite,
    raw_param: &'a str,
    raw_return: &'a str,
    entry_aliases: HashMap<String, String>,
    lib_aliases: HashMap<String, String>,
    def_site: super::type_binder::DefSite,
    body: std::sync::Arc<[Step]>,
}

/// Production-shaped cross-unit frame state without compilation:
/// harvest directive plus sited edge plus executed site agree on one
/// `ImportSiteId`, the lib holds the raw frame, and both units own
/// type tables. Bypasses `compile_closure` like the other
/// bound-only pins, so unresolvable spellings can prove the bound
/// hit without static rejection.
fn seeded_cross_unit_frame(seed: CrossUnitFrameSeed<'_>) -> ExecState<MockProcessManager> {
    use super::closure::{ImportDirective, ImportSiteId, ImportSiteSet, SitedDirective, UnitId};
    use super::import::ENTRY_UNIT;
    use super::state::{
        ModuleInit, ModuleRecord, RawFuncDef, RetainedClosure, RetainedFuncHarvest,
    };
    use super::type_binder::{BoundFuncSig, FuncReturnProof, FuncSymId, ScopeId};
    const LIB: &str = "lib.oxfile";
    let site = ImportSiteId(0);
    let mut retained = RetainedClosure::default();
    retained.directives.insert(
        ENTRY_UNIT.to_string(),
        vec![SitedDirective {
            unit: UnitId::ENTRY,
            site,
            step_idx: 0,
            is_unit_top: true,
            guard: None,
            directive: ImportDirective::FileHarvest {
                path: LIB.to_string(),
                alias: None,
                funcs: vec!["F".to_string()],
                types: Vec::new(),
                span: oxdock_diagnostics::Span::default(),
            },
            defining: Some(LIB.to_string()),
        }],
    );
    retained.directives.insert(LIB.to_string(), Vec::new());
    // Owner-unit gate reads retention now: every compiled unit owns a
    // bound vector (possibly empty), so the manual seed mirrors
    // production with empty vectors. Types themselves still come
    // from the built tables on these bound-only paths.
    retained
        .type_aliases
        .insert(ENTRY_UNIT.to_string(), Vec::new());
    retained.type_aliases.insert(LIB.to_string(), Vec::new());
    retained.func_harvests.insert(
        ENTRY_UNIT.to_string(),
        vec![RetainedFuncHarvest {
            site,
            is_unit_top: true,
            name: "F".to_string(),
            defining: LIB.to_string(),
        }],
    );
    if seed.seed_sig {
        retained.func_sigs.insert(
            LIB.to_string(),
            vec![BoundFuncSig {
                sym: FuncSymId(0),
                name: "F".to_string(),
                params: vec![("x".to_string(), oxdock_parser::TypeTag::Int, false)],
                return_tag: oxdock_parser::TypeTag::String,
                scope: ScopeId(0),
                is_unit_top: true,
                is_async: false,
                site: seed.sig_site,
            }],
        );
        retained.return_proofs.insert(
            LIB.to_string(),
            vec![FuncReturnProof {
                sym: FuncSymId(0),
                effective_return: oxdock_parser::TypeTag::String,
                has_return: true,
                falls_through: false,
            }],
        );
    }
    let root = seed.fs.root().clone();
    let mut state = create_exec_state(seed.fs);
    let spelled = |aliases: &HashMap<String, String>| {
        aliases
            .iter()
            .map(|(name, target)| {
                (
                    name.clone(),
                    super::typing::SpelledTypeAlias {
                        target: target.clone(),
                        site: super::type_binder::DefSite::unknown(),
                    },
                )
            })
            .collect::<HashMap<_, _>>()
    };
    let raw_bare = HashMap::from([
        (ENTRY_UNIT.to_string(), spelled(&seed.entry_aliases)),
        (LIB.to_string(), spelled(&seed.lib_aliases)),
    ]);
    super::typing::build_unit_tables(
        &mut state.type_env,
        &super::typing::BuildUnitTablesInput {
            raw_bare: &raw_bare,
            targets: &HashMap::new(),
            exports: &HashMap::new(),
            harvests: &[],
        },
    )
    .expect("entry and lib type tables seed");
    for (unit, aliases) in [
        (ENTRY_UNIT.to_string(), seed.entry_aliases),
        (LIB.to_string(), seed.lib_aliases),
    ] {
        state.set_raw_aliases_for_unit(&unit, aliases);
    }
    state.closure = std::sync::Arc::new(retained);
    let mut executed = ImportSiteSet::new();
    executed.insert(site);
    state
        .executed_import_sites
        .insert(ENTRY_UNIT.to_string(), executed);
    let raw = RawFuncDef {
        params: vec![oxdock_parser::SpelledParam {
            name: "$x".to_string(),
            type_spelling: seed.raw_param.to_string(),
            optional: false,
        }],
        return_spelling: seed.raw_return.to_string(),
        is_async: false,
        body: seed.body,
        guard: None,
        jail: None,
        site: seed.def_site,
    };
    state.modules.insert(
        LIB.to_string(),
        ModuleRecord {
            steps: std::sync::Arc::from([]),
            exports: oxdock_parser::Exports {
                funcs: vec!["F".to_string()],
                types: Vec::new(),
                consts: Vec::new(),
            },
            init: Some(ModuleInit::entry_seed(HashMap::new(), root)),
            top_funcs: HashMap::from([("F".to_string(), vec![raw])]),
        },
    );
    state
}

#[test]
fn frame_walk_serves_bound_sig_without_spelling() {
    // Cross-unit frame-walk pin: ENTRY bare-calls `F` harvested from
    // the lib, so the frame walk serves the defining file's raw
    // frame (`module = Some("lib.oxfile")`) while the caller stays
    // in `ENTRY_UNIT`. The raw frame holds unresolvable spellings,
    // so only the lib-seeded bound signature can materialize it:
    // routing `unit` to the caller ambient instead of the defining
    // unit misses the lib seed and fails. `F` takes `$x` and returns
    // `STRING` from `RETURN "ok"`, so both halves of the
    // materialized entry are observed: `F(42)` binds `$out == "ok"`
    // through the bound `INT` param, `F("bad")` fails param
    // coercion, and offset coordinates fail closed on the
    // spellings.
    const MISSING: &str = "BOUND_ONLY_MISSING_ALIAS";
    let parsed = parse_entry(indoc! {r#"
        FUNC F($x: INT): STRING {
            RETURN "ok"
        }
    "#});
    let (def_line, def_col, body) = parsed
        .iter()
        .find_map(|s| match &s.kind {
            StepKind::FuncDef { body, .. } => Some((
                s.line,
                s.col,
                std::sync::Arc::<[Step]>::from(body.as_slice()),
            )),
            _ => None,
        })
        .expect("F parsed");
    let run_bind = |state: &mut ExecState<MockProcessManager>, arg: Expr| {
        let kind = StepKind::Bind {
            var: "$out".to_string(),
            decl_type: "STRING".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Expr(Expr::Call {
                name: "F".to_string(),
                args: vec![arg],
            }),
        };
        let mut proc = MockProcessManager::default();
        super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
            state,
            process: &mut proc,
            cmd: &kind,
            generation: 0,
            idx: 0,
            stdin: CommandStdin::Null,
            expose_stdin: false,
            out: None,
            err: None,
            out_pipe: None,
            stdin_pipe: None,
            tty: None,
            site: super::type_binder::DefSite::new(1, 0),
        })
    };
    let seed_body = body.clone();
    let def_site = super::type_binder::DefSite::new(def_line, def_col);
    let seed = move |sig_site: super::type_binder::DefSite| CrossUnitFrameSeed {
        fs: MockFs::new(),
        seed_sig: true,
        sig_site,
        raw_param: MISSING,
        raw_return: MISSING,
        entry_aliases: HashMap::new(),
        lib_aliases: HashMap::new(),
        def_site,
        body: seed_body.clone(),
    };
    // Offset coordinates miss the lib seed and fall back to the
    // defining-unit spellings, which fail closed on the unknown
    // name (caller-ambient routing would miss the same way).
    let mut state = seeded_cross_unit_frame(seed(super::type_binder::DefSite::new(
        def_line + 100,
        def_col + 100,
    )));
    let err =
        run_bind(&mut state, Expr::Literal(Value::int(42))).expect_err("offset must miss the seed");
    assert_eq!(err.key(), diagnostics::KEY_DSL_FUNC_PARAM_TYPE);
    // Exact coordinates serve the bound `INT` param and `STRING`
    // return with no spelling resolution: `F(42)` binds `$out`.
    let mut state = seeded_cross_unit_frame(seed(def_site));
    let flow = run_bind(&mut state, Expr::Literal(Value::int(42)))
        .expect("bound signature serves the cross-unit frame without spelling");
    assert!(matches!(flow, super::steps::Flow::Done));
    assert_eq!(
        state
            .get_var("out")
            .and_then(|v| v.as_str().map(str::to_string)),
        Some("ok".to_string()),
        "call binds $out through the materialized entry"
    );
    // The bound param tag is load-bearing: `"bad"` never parses
    // into `INT`, so coercion fails closed.
    let mut state = seeded_cross_unit_frame(seed(def_site));
    let err = run_bind(&mut state, Expr::Literal(Value::string("bad".to_string())))
        .expect_err("bad arg must fail bound param coercion");
    assert_eq!(err.key(), diagnostics::KEY_DSL_COERCE_TYPE_MISMATCH);
}

#[test]
fn frame_walk_falls_back_to_defining_unit_namespace() {
    // Defining-unit fallback pin: with no bound seed, the miss path
    // resolves the raw spellings in the lib's tables, never the
    // caller's. The lib defines `LIB_T = INT` while ENTRY defines
    // `CALLER_ONLY = INT`: the `LIB_T` spelling succeeds from ENTRY,
    // the `CALLER_ONLY` spelling fails closed. Caller-ambient
    // routing flips both (verified by neuter).
    let parsed = parse_entry(indoc! {r#"
        FUNC F($x: INT): STRING {
            RETURN "ok"
        }
    "#});
    let (def_line, def_col, body) = parsed
        .iter()
        .find_map(|s| match &s.kind {
            StepKind::FuncDef { body, .. } => Some((
                s.line,
                s.col,
                std::sync::Arc::<[Step]>::from(body.as_slice()),
            )),
            _ => None,
        })
        .expect("F parsed");
    let run_bind = |state: &mut ExecState<MockProcessManager>| {
        let kind = StepKind::Bind {
            var: "$out".to_string(),
            decl_type: "STRING".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Expr(Expr::Call {
                name: "F".to_string(),
                args: vec![Expr::Literal(Value::int(42))],
            }),
        };
        let mut proc = MockProcessManager::default();
        super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
            state,
            process: &mut proc,
            cmd: &kind,
            generation: 0,
            idx: 0,
            stdin: CommandStdin::Null,
            expose_stdin: false,
            out: None,
            err: None,
            out_pipe: None,
            stdin_pipe: None,
            tty: None,
            site: super::type_binder::DefSite::new(1, 0),
        })
    };
    let seed_body = body.clone();
    let def_site = super::type_binder::DefSite::new(def_line, def_col);
    let seed = move |raw_param: &'static str| CrossUnitFrameSeed {
        fs: MockFs::new(),
        seed_sig: false,
        sig_site: super::type_binder::DefSite::unknown(),
        raw_param,
        raw_return: "STRING",
        entry_aliases: HashMap::from([("CALLER_ONLY".to_string(), "INT".to_string())]),
        lib_aliases: HashMap::from([("LIB_T".to_string(), "INT".to_string())]),
        def_site,
        body: seed_body.clone(),
    };
    // Lib-local spelling resolves in the defining-unit namespace.
    let mut state = seeded_cross_unit_frame(seed("LIB_T"));
    let flow = run_bind(&mut state).expect("lib spelling resolves in the defining unit");
    assert!(matches!(flow, super::steps::Flow::Done));
    assert_eq!(
        state
            .get_var("out")
            .and_then(|v| v.as_str().map(str::to_string)),
        Some("ok".to_string()),
        "fallback call binds $out"
    );
    // Caller-only spelling fails closed: ENTRY's alias never leaks
    // into the lib namespace.
    let mut state = seeded_cross_unit_frame(seed("CALLER_ONLY"));
    let err = run_bind(&mut state).expect_err("caller alias must not resolve in the lib unit");
    assert_eq!(err.key(), diagnostics::KEY_DSL_FUNC_PARAM_TYPE);
}

#[test]
fn import_funcs_serves_bound_sig_without_spelling() {
    // Bound-precedence harvest pin: static validation runs before
    // resolution, so unresolvable spellings never reach the
    // signature site; with resolvable spellings the seeded bound
    // signature takes precedence over re-resolution, proving the
    // harvest path reads the shared bound-sig owner. The lib
    // declares `INT`/`INT` while the seed binds `STRING`/`STRING`:
    // exact coordinates register the bound tags, wrong coordinates
    // back to the spelled tags. Unit key and definition coordinates
    // come from the production loader (a probe run records
    // `top_funcs`), never hardcoded.
    use super::state::RetainedClosure;
    use super::type_binder::{BoundFuncSig, FuncReturnProof, FuncSymId, ScopeId};
    const LIB_SRC: &str = "FUNC F($x: INT): INT {\nRETURN $x\n}\nEXPORT F\n";
    fn probe_lib(fs: MockFs) -> (MockFs, String, super::type_binder::DefSite) {
        let mut probe = create_exec_state(fs.clone());
        let kind = StepKind::ImportFuncs {
            path: "lib.oxfile".to_string(),
            alias: None,
            func_names: vec!["F".to_string()],
            type_names: Vec::new(),
        };
        let mut proc = MockProcessManager::default();
        let flow =
            super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
                state: &mut probe,
                process: &mut proc,
                cmd: &kind,
                generation: 0,
                idx: 0,
                stdin: CommandStdin::Null,
                expose_stdin: false,
                out: None,
                err: None,
                out_pipe: None,
                stdin_pipe: None,
                tty: None,
                site: super::type_binder::DefSite::new(1, 0),
            })
            .expect("probe harvest registers");
        assert!(matches!(flow, super::steps::Flow::Done));
        let (key, def_site) = probe
            .modules
            .iter()
            .find_map(|(k, record)| {
                record
                    .top_funcs
                    .get("F")
                    .and_then(|defs| defs.first())
                    .map(|raw| (k.clone(), raw.site))
            })
            .expect("probe records top_funcs");
        (fs, key, def_site)
    }
    fn seeded_state(
        fs: MockFs,
        key: &str,
        def_site: super::type_binder::DefSite,
    ) -> ExecState<MockProcessManager> {
        let mut retained = RetainedClosure::default();
        retained.directives.insert(key.to_string(), Vec::new());
        retained.func_sigs.insert(
            key.to_string(),
            vec![BoundFuncSig {
                sym: FuncSymId(0),
                name: "F".to_string(),
                params: vec![("x".to_string(), oxdock_parser::TypeTag::String, false)],
                return_tag: oxdock_parser::TypeTag::String,
                scope: ScopeId(0),
                is_unit_top: true,
                is_async: false,
                site: def_site,
            }],
        );
        retained.return_proofs.insert(
            key.to_string(),
            vec![FuncReturnProof {
                sym: FuncSymId(0),
                effective_return: oxdock_parser::TypeTag::String,
                has_return: true,
                falls_through: false,
            }],
        );
        let mut state = create_exec_state(fs);
        state.closure = std::sync::Arc::new(retained);
        state
    }
    let run_import = |state: &mut ExecState<MockProcessManager>| {
        let kind = StepKind::ImportFuncs {
            path: "lib.oxfile".to_string(),
            alias: None,
            func_names: vec!["F".to_string()],
            type_names: Vec::new(),
        };
        let mut proc = MockProcessManager::default();
        super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
            state,
            process: &mut proc,
            cmd: &kind,
            generation: 0,
            idx: 0,
            stdin: CommandStdin::Null,
            expose_stdin: false,
            out: None,
            err: None,
            out_pipe: None,
            stdin_pipe: None,
            tty: None,
            site: super::type_binder::DefSite::new(1, 0),
        })
    };
    // Seed the lib, probe the production loader for the unit key
    // and definition coordinates, then drive the harvest against a
    // signature at the wrong coordinates: the miss falls back to
    // the spelled `INT` tags.
    let fs = MockFs::new();
    seed_lib(&fs, "lib.oxfile", LIB_SRC);
    let (fs, key, def_site) = probe_lib(fs);
    let mut state = seeded_state(
        fs.clone(),
        &key,
        super::type_binder::DefSite::new(def_site.line + 100, def_site.col + 100),
    );
    let flow = run_import(&mut state).expect("fallback resolves the spelled tags");
    assert!(matches!(flow, super::steps::Flow::Done));
    let entry = state
        .functions
        .get(&oxdock_parser::qualify(
            oxdock_parser::SCRIPT_MODULE_NAME,
            "F",
        ))
        .expect("harvest binds F");
    assert!(
        entry
            .meta
            .returns
            .as_ref()
            .is_some_and(|tag| super::typing::tags_equal(tag, &oxdock_parser::TypeTag::Int)),
        "fallback return tag is INT"
    );
    // Same lib with the signature at the loader coordinates: the
    // harvest registers the bound `STRING` tags, proving the bound
    // hit takes precedence over re-resolution.
    let mut state = seeded_state(fs, &key, def_site);
    let flow = run_import(&mut state).expect("bound signature serves the harvest without spelling");
    assert!(matches!(flow, super::steps::Flow::Done));
    let entry = state
        .functions
        .get(&oxdock_parser::qualify(
            oxdock_parser::SCRIPT_MODULE_NAME,
            "F",
        ))
        .expect("harvest binds F");
    assert!(
        entry
            .meta
            .returns
            .as_ref()
            .is_some_and(|tag| super::typing::tags_equal(tag, &oxdock_parser::TypeTag::String)),
        "harvested return tag is STRING"
    );
    let param = entry.meta.params.as_ref().and_then(|ps| ps.first());
    assert!(
        param.is_some_and(|p| p.name == "x"
            && p.param_type
                .as_ref()
                .is_some_and(|tag| super::typing::tags_equal(
                    tag,
                    &oxdock_parser::TypeTag::String
                ))
            && !p.optional),
        "harvested param tag is STRING {param:?}"
    );
}

#[test]
fn import_file_serves_bound_sig_without_spelling() {
    // Bound-only full-import pin: `import_file` serves the retained
    // bound signature for the defining unit when the lib spellings
    // cannot resolve, proving the registration path reads
    // `bound_func_sig_or_resolve_for_unit` instead of spelling
    // alone. Same unresolvable-spelling lib as the harvest pin; the
    // entry asserts the canonical file-owned registration.
    use super::state::RetainedClosure;
    use super::type_binder::{BoundFuncSig, FuncReturnProof, FuncSymId, ScopeId};
    const LIB_SRC: &str = "FUNC F($x: MISSING): MISSING {\nRETURN $x\n}\nEXPORT F\n";
    fn probe_lib(fs: MockFs) -> (MockFs, String, super::type_binder::DefSite) {
        let mut probe = create_exec_state(fs.clone());
        let kind = StepKind::ImportFile {
            path: "lib.oxfile".to_string(),
            alias: "LIB".to_string(),
        };
        let mut proc = MockProcessManager::default();
        let err = super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
            state: &mut probe,
            process: &mut proc,
            cmd: &kind,
            generation: 0,
            idx: 0,
            stdin: CommandStdin::Null,
            expose_stdin: false,
            out: None,
            err: None,
            out_pipe: None,
            stdin_pipe: None,
            tty: None,
            site: super::type_binder::DefSite::new(1, 0),
        })
        .expect_err("unseeded import must fall back to spelling");
        assert_eq!(err.key(), diagnostics::KEY_DSL_FUNC_PARAM_TYPE);
        let (key, def_site) = probe
            .modules
            .iter()
            .find_map(|(k, record)| {
                record
                    .top_funcs
                    .get("F")
                    .and_then(|defs| defs.first())
                    .map(|raw| (k.clone(), raw.site))
            })
            .expect("probe records top_funcs");
        (fs, key, def_site)
    }
    fn seeded_state(
        fs: MockFs,
        key: &str,
        def_site: super::type_binder::DefSite,
    ) -> ExecState<MockProcessManager> {
        let mut retained = RetainedClosure::default();
        retained.directives.insert(key.to_string(), Vec::new());
        retained.func_sigs.insert(
            key.to_string(),
            vec![BoundFuncSig {
                sym: FuncSymId(0),
                name: "F".to_string(),
                params: vec![("x".to_string(), oxdock_parser::TypeTag::Int, false)],
                return_tag: oxdock_parser::TypeTag::String,
                scope: ScopeId(0),
                is_unit_top: true,
                is_async: false,
                site: def_site,
            }],
        );
        retained.return_proofs.insert(
            key.to_string(),
            vec![FuncReturnProof {
                sym: FuncSymId(0),
                effective_return: oxdock_parser::TypeTag::String,
                has_return: true,
                falls_through: false,
            }],
        );
        let mut state = create_exec_state(fs);
        state.closure = std::sync::Arc::new(retained);
        state
    }
    let run_import = |state: &mut ExecState<MockProcessManager>| {
        let kind = StepKind::ImportFile {
            path: "lib.oxfile".to_string(),
            alias: "LIB".to_string(),
        };
        let mut proc = MockProcessManager::default();
        super::steps::execute_single_step_with_generation(super::steps::SingleStepArgs {
            state,
            process: &mut proc,
            cmd: &kind,
            generation: 0,
            idx: 0,
            stdin: CommandStdin::Null,
            expose_stdin: false,
            out: None,
            err: None,
            out_pipe: None,
            stdin_pipe: None,
            tty: None,
            site: super::type_binder::DefSite::new(1, 0),
        })
    };
    // Wrong-coordinates signature: the miss falls back to the
    // spellings, which fail closed on the unknown name.
    let fs = MockFs::new();
    seed_lib(&fs, "lib.oxfile", LIB_SRC);
    let (fs, key, def_site) = probe_lib(fs);
    let mut state = seeded_state(
        fs.clone(),
        &key,
        super::type_binder::DefSite::new(def_site.line + 100, def_site.col + 100),
    );
    let err = run_import(&mut state).expect_err("mismatched sig must fall back to spelling");
    assert_eq!(err.key(), diagnostics::KEY_DSL_FUNC_PARAM_TYPE);
    // Loader coordinates: the full import registers the bound `INT`
    // param and `STRING` return with no spelling resolution.
    let mut state = seeded_state(fs, &key, def_site);
    let flow = run_import(&mut state).expect("bound signature serves the import without spelling");
    assert!(matches!(flow, super::steps::Flow::Done));
    let entry = state
        .functions
        .get(&super::native::file_func_key(&key, "F"))
        .expect("import binds canonical F");
    assert!(
        entry
            .meta
            .returns
            .as_ref()
            .is_some_and(|tag| super::typing::tags_equal(tag, &oxdock_parser::TypeTag::String)),
        "imported return tag is STRING"
    );
    let param = entry.meta.params.as_ref().and_then(|ps| ps.first());
    assert!(
        param.is_some_and(|p| p.name == "x"
            && p.param_type
                .as_ref()
                .is_some_and(|tag| super::typing::tags_equal(tag, &oxdock_parser::TypeTag::Int))
            && !p.optional),
        "imported param tag is INT {param:?}"
    );
}

#[test]
fn non_unit_top_func_sig_misses_gate() {
    // The `is_unit_top` flag is load-bearing in `func_sig`: a
    // signature stamped non-unit-top misses even at exact
    // coordinates with the cache gate ready, while the same entry
    // stamped unit-top hits. Pins the gate against deletion.
    use super::import::ENTRY_UNIT;
    use super::state::RetainedClosure;
    use super::type_binder::{BoundFuncSig, FuncSymId};
    let mut retained = RetainedClosure::default();
    retained
        .directives
        .insert(ENTRY_UNIT.to_string(), Vec::new());
    retained.func_sigs.insert(
        ENTRY_UNIT.to_string(),
        vec![BoundFuncSig {
            sym: FuncSymId(0),
            name: "f".to_string(),
            params: Vec::new(),
            return_tag: oxdock_parser::TypeTag::String,
            scope: super::type_binder::ScopeId(0),
            is_unit_top: false,
            is_async: false,
            site: super::type_binder::DefSite::new(9, 2),
        }],
    );
    let mut state = create_exec_state(MockFs::new());
    state.closure = std::sync::Arc::new(retained);
    assert!(
        state
            .closure
            .func_sig(ENTRY_UNIT, "f", super::type_binder::DefSite::new(9, 2))
            .is_none(),
        "non-unit-top signature misses at exact coordinates"
    );
}

#[test]
fn nested_func_shadow_fails_closed_statically() {
    // The binder emits signatures for unit-top `FUNC`s only
    // (`collect_sigs_top` visits unit-root leaves; block, branch,
    // loop-body, and nested-`FUNC` definitions skip binding), so a
    // block-nested `FUNC` can never serve a stale compile-time
    // signature at runtime: `define_func` always falls back to live
    // runtime imports. The static layer owns this shape instead: the
    // shadowing guarded import resolves the nested param to `INT`,
    // and the `STRING` call fails closed at compile time before any
    // step executes.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "str_lib.oxfile",
        indoc! {r#"
            TYPE T = STRING
            EXPORT [TYPE T]
        "#},
    );
    seed_lib(
        &fs,
        "int_lib.oxfile",
        indoc! {r#"
            TYPE T = INT
            EXPORT [TYPE T]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        IMPORT [TYPE T FROM "str_lib.oxfile"]
        ENV B = ""
        LET $go: BOOL = true
        IF $go {
            [env:B] IMPORT [TYPE T FROM "int_lib.oxfile"]
            ENV B = "1"
            [env:B] FUNC F($x: T): STRING { RETURN "ok" }
            [env:B] LET $out: STRING = F("hello")
        }
    "#});
    let mut state = create_exec_state(fs);
    let err =
        super::closure::compile_closure(&mut state, &steps).expect_err("shadowed call must fail");
    assert_eq!(err.key(), diagnostics::KEY_DSL_CHECK_EXACT_MISMATCH);
}

#[test]
fn nested_func_skipped_import_falls_back_to_runtime() {
    // Symmetric shape with an `INT` outer import and a skipped
    // `STRING` shadow: static accepts (`T` shadows to `STRING`),
    // the guarded import is skipped at runtime, and the block-nested
    // `FUNC` definition falls back to the live runtime `T` (`INT`
    // from the executed unit-top import) instead of a stale
    // compile-time tag. The `"hello"` call then fails closed at
    // runtime, proving `define_func` resolved the executed imports
    // rather than stamping the skipped harvest.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "str_lib.oxfile",
        indoc! {r#"
            TYPE T = STRING
            EXPORT [TYPE T]
        "#},
    );
    seed_lib(
        &fs,
        "int_lib.oxfile",
        indoc! {r#"
            TYPE T = INT
            EXPORT [TYPE T]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        IMPORT [TYPE T FROM "int_lib.oxfile"]
        ENV B = ""
        LET $go: BOOL = true
        IF $go {
            [env:B] IMPORT [TYPE T FROM "str_lib.oxfile"]
            ENV B = "1"
            [env:B] FUNC F($x: T): STRING { RETURN "ok" }
            [env:B] LET $out: STRING = F("hello")
        }
    "#});
    let err = match run_steps_with_manager(
        Box::new(fs),
        &steps,
        MockProcessManager::default(),
        ExecIo::new(),
    ) {
        Ok(_) => panic!("flipped nested harvest must fail closed"),
        Err(err) => err,
    };
    assert_eq!(err.key(), diagnostics::KEY_DSL_COERCE_TYPE_MISMATCH);
}

#[test]
fn aliased_harvest_subset_introspection_gates_unharvested() {
    // Type-only aliased harvest introspection serves the harvested
    // subset only: `A::T1` resolves, `A::T2` stays absent even though
    // the defining file exports both and no module record exists.
    // Runs compile plus execution, then reads through the single
    // retained projection owner.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "a.oxfile",
        indoc! {r#"
            TYPE T1 = STRING
            TYPE T2 = INT
            EXPORT [TYPE T1, TYPE T2]
        "#},
    );
    let steps = parse_entry(indoc! {r#"
        IMPORT [STD]
        IMPORT [TYPE T1 FROM "a.oxfile" AS A]
        LET $x: A::T1 = "hi"
    "#});
    let mut state = create_exec_state(fs);
    super::closure::compile_closure(&mut state, &steps).expect("closure compiles");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("subset harvest executes");
    assert!(
        state
            .alias_target_for_unit(super::import::ENTRY_UNIT, "A::T1")
            .is_some(),
        "harvested subset stays visible"
    );
    assert!(
        state
            .alias_target_for_unit(super::import::ENTRY_UNIT, "A::T2")
            .is_none(),
        "unharvested export stays invisible"
    );
}

/// Test-only scope probe: a host module whose `SNAP` native snapshots
/// the live per-unit scope sets mid-execution. Post-run state alone
/// cannot pin entry-marking (explicit frames pop even on errors, so
/// only a mid-run read observes them live); post-run state pins
/// clearing. Snapshots ride an `Arc<Mutex<..>>` the test drains after
/// the run. Untracked by any production reader in this slice: the
/// sets are observational until the introspection cutover.
fn scope_probe_module(
    snapshots: Arc<Mutex<Vec<HashMap<String, super::type_binder::ScopeSet>>>>,
) -> HostModule<MockProcessManager> {
    let snap = Arc::new(
        move |cx: &mut StepCtx<MockProcessManager>, _args: Vec<Value>| {
            snapshots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(cx.state.active_scopes.clone());
            Ok(Value::string(String::new()))
        },
    );
    HostModule {
        name: "PROBE".to_string(),
        funcs: vec![HostRegistration::Stateful {
            name: "SNAP".to_string(),
            meta: FuncMeta {
                name: "PROBE::SNAP".to_string(),
                module: "PROBE".to_string(),
                kind: FuncKind::HostCtx,
                params: None,
                returns: Some(TypeTag::String),
                rpn: false,
                summary: "test-only scope snapshot",
                docs: "test-only",
                examples: &[],
            },
            func: snap,
        }],
        types: vec![],
        record_schemas: vec![],
        states: Vec::new(),
    }
}

fn scope_probe_table() -> oxdock_parser::ModuleTable {
    let mut table = super::native::std_module_table();
    table.modules.insert(
        "PROBE".to_string(),
        Some(oxdock_parser::ModuleFuncs {
            func_names: std::collections::HashSet::from(["SNAP".to_string()]),
        }),
    );
    table
}

/// Build an expected live set: the test-side constructor for
/// `ScopeSet` assertions (equality pins membership exactly, so no
/// absent scope can hide in the set).
fn scope_set(scopes: &[super::type_binder::ScopeId]) -> super::type_binder::ScopeSet {
    let mut set = super::type_binder::ScopeSet::new();
    for scope in scopes {
        set.insert(*scope);
    }
    set
}

/// First scope-enter opener in source order: bare blocks open at
/// their first step, so scanning for `scope_enter > 0` in execution
/// order yields openers outer-before-inner.
fn block_openers(steps: &[Step]) -> Vec<super::type_binder::DefSite> {
    steps
        .iter()
        .filter(|step| step.scope_enter > 0)
        .map(super::type_binder::DefSite::from_step)
        .collect()
}

#[test]
fn active_scopes_mark_taken_guarded_blocks() {
    // Marker-path parity, observed mid-run: taken `[env:...]` bare
    // blocks mark their scopes while live. The probe inside the inner
    // block snapshots `{root, outer, inner}`; the trailing top-level
    // probe snapshots `{root}` after both blocks unwind, pinning
    // exit-clearing too. The untaken block is absent from both
    // snapshots (its body never runs, so no mark is ever pushed).
    // Post-run state holds only the root, pinning full cleanup.
    let snapshots: Arc<Mutex<Vec<HashMap<String, super::type_binder::ScopeSet>>>> =
        Arc::new(Mutex::new(Vec::new()));
    let steps = crate::parse_script_with_modules(
        indoc! {r#"
            IMPORT [STD, PROBE]
            ENV FLAG = "1"
            ENV MISSING = ""
            [env:FLAG] {
                LET $x: INT = 1
                [env:FLAG] {
                    LET $taken: STRING = PROBE::SNAP()
                }
            }
            [env:MISSING] {
                LET $y: INT = 2
            }
            LET $done: STRING = PROBE::SNAP()
        "#},
        scope_probe_table(),
    )
    .expect("parse ok");
    // Execution order: taken-outer, taken-inner, untaken.
    let openers = block_openers(&steps);
    assert_eq!(openers.len(), 3, "two taken openers plus one untaken");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.register_module(scope_probe_module(Arc::clone(&snapshots)));
    super::validate_closure_for_run(&mut state, &steps).expect("validate ok");
    let graph = state
        .closure
        .scopes
        .get(super::import::ENTRY_UNIT)
        .expect("entry graph retained");
    let root = graph.root;
    let taken_outer = graph
        .find_child_scope(root, openers[0])
        .expect("taken outer scope bound");
    let taken_inner = graph
        .find_child_scope(taken_outer, openers[1])
        .expect("taken inner scope bound");
    let _untaken = graph
        .find_child_scope(root, openers[2])
        .expect("untaken scope bound");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("probe run ok");
    let snaps = snapshots
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(
        snaps.len(),
        2,
        "inner and trailing probes fire; untaken body never runs"
    );
    let live = snaps[0]
        .get(super::import::ENTRY_UNIT)
        .expect("entry set live mid-block");
    assert_eq!(
        live,
        &scope_set(&[root, taken_outer, taken_inner]),
        "taken blocks marked; untaken absent by construction"
    );
    let after = snaps[1]
        .get(super::import::ENTRY_UNIT)
        .expect("entry set live at top level");
    assert_eq!(
        after,
        &scope_set(&[root]),
        "block scopes clear after unwind"
    );
    let post = state
        .active_scopes
        .get(super::import::ENTRY_UNIT)
        .expect("entry set retained");
    assert_eq!(
        post,
        &scope_set(&[root]),
        "only the unit root stays live after the run"
    );
}

#[test]
fn active_scopes_mark_call_arm_and_clear_on_return() {
    // Call-path parity: invoking a script `FUNC` marks its bound
    // `FuncBody` scope (resolved through the exact definition-site
    // key, never the caller), the `IF` arm marks under it, and an
    // early `RETURN` unwinds both. The mid-arm probe pins marking;
    // post-run state pins clearing.
    let snapshots: Arc<Mutex<Vec<HashMap<String, super::type_binder::ScopeSet>>>> =
        Arc::new(Mutex::new(Vec::new()));
    let steps = crate::parse_script_with_modules(
        indoc! {r#"
            IMPORT [STD, PROBE]
            FUNC F(): STRING {
                IF true {
                    LET $s: STRING = PROBE::SNAP()
                    RETURN "ok"
                }
                RETURN "unreachable"
            }
            LET $r: STRING = F()
        "#},
        scope_probe_table(),
    )
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.register_module(scope_probe_module(Arc::clone(&snapshots)));
    super::validate_closure_for_run(&mut state, &steps).expect("validate ok");
    let entry = super::import::ENTRY_UNIT;
    let graph = state
        .closure
        .scopes
        .get(entry)
        .expect("entry graph retained");
    let root = graph.root;
    // Definition coordinates ride the recorded frame, exactly like
    // the runtime call path reads them.
    let raw = state
        .modules
        .get(entry)
        .and_then(|record| record.top_funcs.get("F"))
        .and_then(|defs| defs.first())
        .expect("F frame recorded");
    let func_scope =
        super::type_binder::func_scope_id(graph, "F", raw.site).expect("F body scope bound");
    // Arm opens at its first step (the binder's arm rule).
    let arm_first = match &raw.body.first().map(|step| &step.kind) {
        Some(StepKind::If { then_body, .. }) => then_body
            .first()
            .map(super::type_binder::DefSite::from_step)
            .expect("arm nonempty"),
        other => panic!("F body must open with IF, got {other:?}"),
    };
    let arm = graph
        .find_child_scope(func_scope, arm_first)
        .expect("arm scope bound");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("call run ok");
    let snaps = snapshots
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(snaps.len(), 1, "arm probe fires once");
    let live = snaps[0].get(entry).expect("entry set live mid-call");
    assert_eq!(
        live,
        &scope_set(&[root, func_scope, arm]),
        "callee FuncBody and arm marked, not the caller's"
    );
    let post = state.active_scopes.get(entry).expect("entry set retained");
    assert_eq!(
        post,
        &scope_set(&[root]),
        "call and arm scopes clear on return; only the root stays"
    );
}

#[test]
fn active_scopes_leave_dark_subtree_unmarked() {
    // Unmapped-parent parity, executed end to end: probes running
    // inside an expression block (whose frame is bare by
    // construction: the binder never walks `Expr::Block`) resolve
    // nothing through the unmapped cursor, so no foreign scope is
    // ever aliased. The second probe sits in a taken `IF` arm nested
    // under that unmapped frame, exercising the miss one level
    // deeper. Both snapshots hold only the seeded entry root, and so
    // does post-run state. The guard-failed bare block never marks
    // either (its body never runs).
    let snapshots: Arc<Mutex<Vec<HashMap<String, super::type_binder::ScopeSet>>>> =
        Arc::new(Mutex::new(Vec::new()));
    let steps = crate::parse_script_with_modules(
        indoc! {r#"
            IMPORT [STD, PROBE]
            ENV MISSING = ""
            [env:MISSING] {
                LET $x: INT = 1
            }
            LET $v: STRING = {
                LET $s: STRING = PROBE::SNAP()
                IF true {
                    LET $t: STRING = PROBE::SNAP()
                }
                RETURN $s
            }
            LET $done: STRING = PROBE::SNAP()
        "#},
        scope_probe_table(),
    )
    .expect("parse ok");
    let openers = block_openers(&steps);
    assert_eq!(openers.len(), 1, "only the skipped block opens a scope");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.register_module(scope_probe_module(Arc::clone(&snapshots)));
    super::validate_closure_for_run(&mut state, &steps).expect("validate ok");
    let entry = super::import::ENTRY_UNIT;
    let entry_root = state
        .closure
        .scopes
        .get(entry)
        .expect("entry graph retained")
        .root;
    // The skipped block binds a scope the runtime must never mark.
    state
        .closure
        .scopes
        .get(entry)
        .expect("entry graph retained")
        .find_child_scope(entry_root, openers[0])
        .expect("skipped scope bound");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("skipped blocks run clean");
    let snaps = snapshots
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(
        snaps.len(),
        3,
        "expression-block, nested-arm, and trailing probes all fire"
    );
    for (idx, snap) in snaps.iter().enumerate() {
        assert_eq!(
            snap.get(entry).expect("entry set live"),
            &scope_set(&[entry_root]),
            "probe {idx} under unmapped frames marks nothing new"
        );
    }
    assert_eq!(
        state.active_scopes.get(entry).expect("entry set retained"),
        &scope_set(&[entry_root]),
        "no skipped or unmapped scope ever marked"
    );
}

#[test]
fn active_scopes_mark_live_block_with_guarded_first_step() {
    // Block-guard parity: a live block whose first inner step carries
    // its own failing guard still marks. The opener's combined guard
    // (`All(GO, MISSING)`) fails, but the block's own guard (`GO`)
    // passes, so marking follows the block guard, not the step guard.
    // With step-guard marking the probe would see only the root.
    let snapshots: Arc<Mutex<Vec<HashMap<String, super::type_binder::ScopeSet>>>> =
        Arc::new(Mutex::new(Vec::new()));
    let steps = crate::parse_script_with_modules(
        indoc! {r#"
            IMPORT [STD, PROBE]
            ENV GO = "1"
            ENV MISSING = ""
            [env:GO] {
                [env:MISSING] LET $x: INT = 1
                LET $s: STRING = PROBE::SNAP()
            }
            LET $done: STRING = PROBE::SNAP()
        "#},
        scope_probe_table(),
    )
    .expect("parse ok");
    let openers = block_openers(&steps);
    assert_eq!(openers.len(), 1, "one live block opener");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.register_module(scope_probe_module(Arc::clone(&snapshots)));
    super::validate_closure_for_run(&mut state, &steps).expect("validate ok");
    let entry = super::import::ENTRY_UNIT;
    let graph = state
        .closure
        .scopes
        .get(entry)
        .expect("entry graph retained");
    let root = graph.root;
    let outer = graph
        .find_child_scope(root, openers[0])
        .expect("live block scope bound");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("guarded-first-step run ok");
    let snaps = snapshots
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(snaps.len(), 2, "block and trailing probes fire");
    assert_eq!(
        snaps[0].get(entry).expect("entry set live mid-block"),
        &scope_set(&[root, outer]),
        "live block marks despite its first step skipping"
    );
    assert_eq!(
        snaps[1].get(entry).expect("entry set live at top level"),
        &scope_set(&[root]),
        "block scope clears after unwind"
    );
}

#[test]
fn active_scopes_keep_outer_call_marked_across_recursion() {
    // Recursion parity: exiting an inner call never clears a scope
    // bit an outer frame still references. The leaf probe (innermost
    // frame) and the outer probe (after the inner call returns, still
    // inside the outer `FuncBody`) both observe the callee scope;
    // post-run state holds only the root.
    let snapshots: Arc<Mutex<Vec<HashMap<String, super::type_binder::ScopeSet>>>> =
        Arc::new(Mutex::new(Vec::new()));
    let steps = crate::parse_script_with_modules(
        indoc! {r#"
            IMPORT [STD, PROBE]
            FUNC F($again: BOOL): STRING {
                IF $again {
                    LET $r: STRING = F(false)
                    LET $s: STRING = PROBE::SNAP()
                    RETURN $r
                }
                LET $t: STRING = PROBE::SNAP()
                RETURN "leaf"
            }
            LET $out: STRING = F(true)
        "#},
        scope_probe_table(),
    )
    .expect("parse ok");
    let fs = MockFs::new();
    let mut state = create_exec_state(fs);
    state.register_module(scope_probe_module(Arc::clone(&snapshots)));
    super::validate_closure_for_run(&mut state, &steps).expect("validate ok");
    let entry = super::import::ENTRY_UNIT;
    let graph = state
        .closure
        .scopes
        .get(entry)
        .expect("entry graph retained");
    let root = graph.root;
    let raw = state
        .modules
        .get(entry)
        .and_then(|record| record.top_funcs.get("F"))
        .and_then(|defs| defs.first())
        .expect("F frame recorded");
    let func_scope =
        super::type_binder::func_scope_id(graph, "F", raw.site).expect("F body scope bound");
    let arm_first = match &raw.body.first().map(|step| &step.kind) {
        Some(StepKind::If { then_body, .. }) => then_body
            .first()
            .map(super::type_binder::DefSite::from_step)
            .expect("arm nonempty"),
        other => panic!("F body must open with IF, got {other:?}"),
    };
    let arm = graph
        .find_child_scope(func_scope, arm_first)
        .expect("arm scope bound");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("recursive run ok");
    let snaps = snapshots
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(snaps.len(), 2, "leaf and outer probes fire in order");
    assert_eq!(
        snaps[0].get(entry).expect("entry set live at leaf"),
        &scope_set(&[root, func_scope]),
        "leaf call is isolated: the outer caller's arm does not leak in"
    );
    assert_eq!(
        snaps[1].get(entry).expect("entry set live in outer frame"),
        &scope_set(&[root, func_scope, arm]),
        "outer frame keeps its FuncBody after the inner call unwinds"
    );
    assert_eq!(
        state.active_scopes.get(entry).expect("entry set retained"),
        &scope_set(&[root]),
        "both call frames clear on full unwind; only the root stays"
    );
}

#[test]
fn active_scopes_track_cross_unit_markers() {
    // Cross-unit parity: the init body marks the module root plus
    // its bare block (the parked cursor resolves under the module
    // graph, not the importer's frames), and a later call marks the
    // callee `FuncBody` scope in the same set. Unit roots seed at
    // closure install/init and never clear, so the module root stays
    // live across the call and the entry root stays live throughout
    // (entry runs no blocks). The mid-run probes pin marking;
    // post-run state pins the permanent roots.
    let snapshots: Arc<Mutex<Vec<HashMap<String, super::type_binder::ScopeSet>>>> =
        Arc::new(Mutex::new(Vec::new()));
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            IMPORT [PROBE]
            ENV GO = "1"
            [env:GO] {
                LET $t: STRING = PROBE::SNAP()
                LET $a: INT = 1
            }
            FUNC F(): STRING {
                LET $s: STRING = PROBE::SNAP()
                RETURN "ok"
            }
            EXPORT [FUNC F]
        "#},
    );
    let steps = crate::parse_script_with_modules(
        indoc! {r#"
            IMPORT [STD, PROBE]
            IMPORT ["lib.oxfile" AS LIB]
            LET $r: STRING = LIB::F()
            LET $done: STRING = PROBE::SNAP()
        "#},
        scope_probe_table(),
    )
    .expect("parse ok");
    let mut state = create_exec_state(fs);
    state.register_module(scope_probe_module(Arc::clone(&snapshots)));
    super::validate_closure_for_run(&mut state, &steps).expect("validate ok");
    let entry = super::import::ENTRY_UNIT;
    let lib_key = state
        .modules
        .keys()
        .find(|k| k.as_str() != entry)
        .expect("lib module loaded")
        .clone();
    let lib_graph = state
        .closure
        .scopes
        .get(&lib_key)
        .expect("lib graph retained");
    let lib_root = lib_graph.root;
    let raw = state
        .modules
        .get(&lib_key)
        .and_then(|record| record.top_funcs.get("F"))
        .and_then(|defs| defs.first())
        .expect("F frame recorded");
    let func_scope =
        super::type_binder::func_scope_id(lib_graph, "F", raw.site).expect("F body scope bound");
    // Init marker opens at the lib top-level opener step (same rule
    // as entry top level); the init frame parks the importer cursor,
    // so the marker resolves under the module root.
    let init_opener = state
        .modules
        .get(&lib_key)
        .map(|record| record.steps.clone())
        .expect("lib steps loaded")
        .iter()
        .find(|step| step.scope_enter > 0)
        .map(super::type_binder::DefSite::from_step)
        .expect("init bare opener");
    let init_scope = lib_graph
        .find_child_scope(lib_root, init_opener)
        .expect("init marker bound");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("cross-unit probe run ok");
    let snaps = snapshots
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(
        snaps.len(),
        3,
        "init, callee, and entry probes fire in order"
    );
    // Init snapshot: parked cursor resolves the init marker under
    // the module root.
    let s_init = snaps[0].get(&lib_key).expect("lib set live during init");
    assert_eq!(
        s_init,
        &scope_set(&[lib_root, init_scope]),
        "module root plus init marker"
    );
    // Callee snapshot: init unwound (marker cleared, root stays),
    // call frame marked; the caller root stays live throughout.
    let s_call = snaps[1].get(&lib_key).expect("lib set live during call");
    assert_eq!(
        s_call,
        &scope_set(&[lib_root, func_scope]),
        "call frame marked under the permanent module root"
    );
    let entry_graph = state
        .closure
        .scopes
        .get(entry)
        .expect("entry graph retained");
    let entry_root = entry_graph.root;
    assert_eq!(
        snaps[1].get(entry).expect("entry set live during call"),
        &scope_set(&[entry_root]),
        "caller root stays live while the callee marks"
    );
    // Entry snapshot after return: call frame cleared, roots stay.
    assert_eq!(
        snaps[2].get(entry).expect("entry set live at top level"),
        &scope_set(&[entry_root]),
        "straight-line entry keeps its seeded root"
    );
    let post_lib = state.active_scopes.get(&lib_key).expect("lib set retained");
    assert_eq!(
        post_lib,
        &scope_set(&[lib_root]),
        "init marker and call frame clear; module root stays"
    );
    assert_eq!(
        state.active_scopes.get(entry).expect("entry set retained"),
        &scope_set(&[entry_root]),
        "entry root stays live after the run"
    );
}

#[test]
fn introspection_exact_parity_for_lists_and_describes() {
    // Exact parity for the scope-gated alias cutover: `TYPES()` lists
    // unit-local aliases from the retained bound vectors through the
    // execution `ScopeSet` (never the runtime tables), and
    // `TYPE_DESCRIBE` describes exactly the live ones. The parser
    // rejects nested and guarded `TYPE` steps, so every alias
    // declares the unit root — which seeds at closure install and
    // never clears — and listings match the legacy unit-wide view
    // exactly. The pins below (bare-`F` absence in `FUNCTIONS()`,
    // harvest drop after block unwind, unknown-name failures) prove
    // the surrounding surface did not shift with the read path.
    let fs = MockFs::new();
    seed_lib(
        &fs,
        "lib.oxfile",
        indoc! {r#"
            TYPE WIDGET = MAP<name: STRING>
            EXPORT TYPE WIDGET
        "#},
    );
    let steps = crate::parse_script_with_modules(
        indoc! {r#"
            IMPORT [STD]
            ENV FLAG = "1"
            TYPE TAKEN = MAP<name: STRING>
            FUNC F(): STRING {
                LET $names: LIST<STRING> = FUNCTIONS()
                ASSERT_CONTAINS $names "SCRIPT::F"
                LET $bare: BOOL = CONTAINS($names, "F")
                ASSERT_EQ $bare false
                LET $info: MAP<ANY> = DESCRIBE("SCRIPT::F")
                ASSERT_EQ $info.name "SCRIPT::F"
                RETURN "ok"
            }
            [env:FLAG] {
                IMPORT [TYPE WIDGET FROM "lib.oxfile"]
                LET $in: LIST<STRING> = TYPES()
                LET $hit: BOOL = CONTAINS($in, "WIDGET")
                ASSERT_EQ $hit true
                ASSERT_CONTAINS $in "TAKEN"
            }
            LET $out: STRING = F()
            LET $types: LIST<STRING> = TYPES()
            ASSERT_CONTAINS $types "TAKEN"
            ASSERT_CONTAINS $types "STRING"
            LET $miss: BOOL = CONTAINS($types, "WIDGET")
            ASSERT_EQ $miss false
            LET $taken: MAP<ANY> = TYPE_DESCRIBE("TAKEN")
            ASSERT_EQ $taken.name "TAKEN"
            LET $scripted: MAP<ANY> = TYPE_DESCRIBE("SCRIPT::TAKEN")
            ASSERT_EQ $scripted.name "TAKEN"
            ASSERT_CONTAINS $scripted.summary "MAP<name: STRING>"
            LET $compound: MAP<ANY> = TYPE_DESCRIBE("LIST<TAKEN>")
            ASSERT_CONTAINS $compound.summary "LIST"
            LET $w: TAKEN = {name: "w"}
            LET $wl: LIST<TAKEN> = [{name: "v"}]
            IMPORT ["lib.oxfile" AS LIB]
            LET $qw: MAP<ANY> = TYPE_DESCRIBE("LIB::WIDGET")
            ASSERT_EQ $qw.name "LIB::WIDGET"
            ASSERT_CONTAINS $qw.summary "MAP<name: STRING>"
            LET $names: LIST<STRING> = FUNCTIONS()
            ASSERT_CONTAINS $names "SCRIPT::F"
            LET $bare: BOOL = CONTAINS($names, "F")
            ASSERT_EQ $bare false
            LET $has_inspect: BOOL = CONTAINS($names, "INSPECT")
            ASSERT_EQ $has_inspect true
            LET $insp: MAP<ANY> = DESCRIBE("INSPECT")
            ASSERT_EQ $insp.name "INSPECT"
            ASSERT_CONTAINS $insp.summary "variable"
        "#},
        super::native::std_module_table(),
    )
    .expect("parse ok");
    let mut state = create_exec_state(fs);
    super::validate_closure_for_run(&mut state, &steps).expect("validate ok");
    let mut proc = MockProcessManager::default();
    execute_steps(ExecuteSteps {
        state: &mut state,
        process: &mut proc,
        steps: &steps,
        stdin: CommandStdin::Null,
        expose_stdin: false,
        out: None,
        err: None,
        out_pipe: None,
        stdin_pipe: None,
        wait_at_end: true,
    })
    .expect("introspection parity run ok");
    // Unknown names fail closed on both describe paths.
    for probe in [
        "IMPORT [STD]\nLET $x: MAP<ANY> = DESCRIBE(\"NOPE\")\n",
        "IMPORT [STD]\nLET $x: MAP<ANY> = TYPE_DESCRIBE(\"NOPE\")\n",
    ] {
        let steps = crate::parse_script_with_modules(probe, super::native::std_module_table())
            .expect("probe parses");
        let mut state = create_exec_state(MockFs::new());
        super::validate_closure_for_run(&mut state, &steps).expect("probe validates");
        let mut proc = MockProcessManager::default();
        let err = execute_steps(ExecuteSteps {
            state: &mut state,
            process: &mut proc,
            steps: &steps,
            stdin: CommandStdin::Null,
            expose_stdin: false,
            out: None,
            err: None,
            out_pipe: None,
            stdin_pipe: None,
            wait_at_end: true,
        })
        .expect_err("unknown describe must fail");
        assert!(
            format!("{err:?}").contains("NOPE"),
            "names the unknown entry: {err:#}"
        );
    }
}

#[test]
fn retained_live_alias_projection_filters_by_scope() {
    // Unit pin for the scope-gated alias cutover: aliases bound to
    // `Some(ScopeId(0))` list and describe exactly while bit 0 is
    // live, `Some(ScopeId(1))` exactly while bit 1 is live, and
    // `None` (dead or unwalked declarations) never lists nor
    // describes on any live set: fail-closed, never the permanently
    // live unit root.
    use super::type_binder::{BoundTypeAlias, ScopeId, ScopeSet};
    let mut retained = super::state::RetainedClosure::default();
    retained.type_aliases.insert(
        super::import::ENTRY_UNIT.to_string(),
        vec![
            BoundTypeAlias {
                name: "ROOTED".to_string(),
                tag: TypeTag::String,
                target: "STRING".to_string(),
                site: super::type_binder::DefSite::new(1, 1),
                scope: Some(ScopeId(0)),
                is_unit_top: true,
            },
            BoundTypeAlias {
                name: "BLOCKED".to_string(),
                tag: TypeTag::String,
                target: "STRING".to_string(),
                site: super::type_binder::DefSite::new(5, 3),
                scope: Some(ScopeId(1)),
                is_unit_top: false,
            },
            BoundTypeAlias {
                name: "DEAD".to_string(),
                tag: TypeTag::String,
                target: "STRING".to_string(),
                site: super::type_binder::DefSite::new(9, 1),
                scope: None,
                is_unit_top: false,
            },
        ],
    );
    let unit = super::import::ENTRY_UNIT;
    let mut root_only = ScopeSet::new();
    root_only.insert(ScopeId(0));
    assert_eq!(
        retained.live_type_alias_names(unit, &root_only),
        vec!["ROOTED".to_string()],
        "only the root scope projects"
    );
    assert_eq!(
        retained.live_type_alias_target(unit, &root_only, "ROOTED"),
        Some("STRING"),
        "live root alias describes its retained target"
    );
    assert_eq!(
        retained.live_type_alias_target(unit, &root_only, "BLOCKED"),
        None,
        "unlive block alias never describes"
    );
    assert_eq!(
        retained.live_type_alias_target(unit, &root_only, "DEAD"),
        None,
        "dead alias fails closed on a live set"
    );
    let mut both = ScopeSet::new();
    both.insert(ScopeId(0));
    both.insert(ScopeId(1));
    assert_eq!(
        retained.live_type_alias_names(unit, &both),
        vec!["BLOCKED".to_string(), "ROOTED".to_string()],
        "both live scopes project, sorted"
    );
    assert_eq!(
        retained.live_type_alias_target(unit, &both, "BLOCKED"),
        Some("STRING"),
        "live block alias describes"
    );
    assert_eq!(
        retained.live_type_alias_target(unit, &both, "DEAD"),
        None,
        "dead alias fails closed on every live set"
    );
    let empty = ScopeSet::new();
    assert!(
        retained.live_type_alias_names(unit, &empty).is_empty(),
        "empty live set projects nothing"
    );
    assert_eq!(
        retained.live_type_alias_target(unit, &empty, "ROOTED"),
        None,
        "empty live set describes nothing"
    );
    assert!(
        retained
            .live_type_alias_names("no-such-unit", &both)
            .is_empty(),
        "unknown units project nothing"
    );
    assert_eq!(
        retained.live_type_alias_target(unit, &both, "NOPE"),
        None,
        "unknown names miss closed"
    );
}
