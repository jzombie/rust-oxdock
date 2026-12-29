//! `STD::VALIDATE_OXDOCK_ENGINE_SCHEMA` through the script engine: problems
//! return as data in both the AST (direct assignment) and RPN
//! (inline comparison/arithmetic) call positions.

use indoc::indoc;
use oxdock_core::{Engine, parse_script};
use oxdock_fs::GuardedPath;

fn run_bindings(script: &str) -> std::collections::BTreeMap<String, oxdock_core::Value> {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let steps = parse_script(script).expect("parse script");
    Engine::new()
        .run_steps(&root, &steps)
        .expect("run script")
        .bindings
}

fn problems(
    bindings: &std::collections::BTreeMap<String, oxdock_core::Value>,
    name: &str,
) -> Vec<String> {
    bindings
        .get(name)
        .and_then(oxdock_core::Value::as_list)
        .expect("problem list binding")
        .iter()
        .filter_map(oxdock_core::Value::as_str)
        .map(str::to_string)
        .collect()
}

#[test]
fn validate_oxdock_engine_schema_ast_assignment_reports_each_list_index() {
    let bindings = run_bindings(indoc! {r#"
        IMPORT [STD]
        LET $problems: LIST<STRING> = VALIDATE_OXDOCK_ENGINE_SCHEMA("oxdock.release", {github: {bins: [1, 2]}}, "workspace.metadata.release")
    "#});
    let found = problems(&bindings, "problems");
    assert_eq!(
        found,
        vec![
            "workspace.metadata.release.github.bins[0]: expected string".to_string(),
            "workspace.metadata.release.github.bins[1]: expected string".to_string(),
        ]
    );
}

#[test]
fn validate_oxdock_engine_schema_rpn_inline_calls_evaluate() {
    // Inline comparison and arithmetic positions compile the call
    // to RPN math: both must return the sealed problem list.
    let bindings = run_bindings(indoc! {r#"
        IMPORT [STD]
        LET $clean: BOOL = LEN(VALIDATE_OXDOCK_ENGINE_SCHEMA("oxdock.release", {release_branch: "main"}, "workspace.metadata.release")) == 0
        LET $dirty: INT = LEN(VALIDATE_OXDOCK_ENGINE_SCHEMA("oxdock.release", {github: {bins: [1, 2]}}, "workspace.metadata.release")) + 10
    "#});
    assert_eq!(
        bindings.get("clean").and_then(oxdock_core::Value::as_bool),
        Some(true)
    );
    assert_eq!(
        bindings.get("dirty").and_then(oxdock_core::Value::as_i64),
        Some(12)
    );
}
