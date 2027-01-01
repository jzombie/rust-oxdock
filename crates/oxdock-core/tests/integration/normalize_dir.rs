//! `STD::NORMALIZE_DIR` through the script engine: `STRING` and `PATH`
//! inputs in AST assignment, RPN inline comparison, and template
//! positions, plus rejection of non-`STRING|PATH` values.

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

fn text(
    bindings: &std::collections::BTreeMap<String, oxdock_core::Value>,
    name: &str,
) -> Option<String> {
    bindings
        .get(name)
        .and_then(oxdock_core::Value::as_str)
        .map(str::to_string)
}

#[test]
fn normalize_dir_ast_assignment_accepts_string_and_path() {
    let bindings = run_bindings(indoc! {r#"
        IMPORT [STD]
        LET $from_string: STRING = NORMALIZE_DIR("some-dir\\sub/./")
        LET $path: PATH = "some-dir//sub/"
        LET $from_path: STRING = NORMALIZE_DIR($path)
    "#});
    assert_eq!(
        text(&bindings, "from_string"),
        Some("some-dir/sub".to_string())
    );
    assert_eq!(
        text(&bindings, "from_path"),
        Some("some-dir/sub".to_string())
    );
}

#[test]
fn normalize_dir_rpn_inline_and_template_positions_evaluate() {
    // Inline comparison compiles the call to RPN; the pure builtin
    // also runs inside placeholders like every template call.
    let bindings = run_bindings(indoc! {r#"
        IMPORT [STD]
        LET $same: BOOL = NORMALIZE_DIR("a//b/./") == "a/b"
        LET $msg: STRING = 'dir:{{ NORMALIZE_DIR("a\\b") }}'
    "#});
    assert_eq!(
        bindings.get("same").and_then(oxdock_core::Value::as_bool),
        Some(true)
    );
    assert_eq!(text(&bindings, "msg"), Some("dir:a/b".to_string()));
}

#[test]
fn normalize_dir_rejects_non_string_path_values() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let steps = parse_script(indoc! {r#"
        IMPORT [STD]
        LET $dir: STRING = NORMALIZE_DIR(42)
    "#})
    .expect("parse script");
    let err = match Engine::new().run_steps(&root, &steps) {
        Ok(_) => panic!("INT input must fail closed"),
        Err(err) => err,
    };
    let rendered = err.to_string();
    assert!(
        rendered.contains("NORMALIZE_DIR"),
        "rejection names the builtin: {rendered}"
    );
}
