//! Null narrowing regression fixtures: ELSE IF conditions read
//! under prior negations, writes keep the declared type (only
//! reads narrow), and platform-guarded siblings survive a
//! narrowing.

use indoc::indoc;
use oxdock_core::{ExecIo, run_steps_with_context_result_with_io};
use oxdock_fs::GuardedPath;

fn run_script_captured(root: &GuardedPath, script: &str) -> Result<String, anyhow::Error> {
    let steps = oxdock_core::parse_script(script).expect("parse script");
    let captured: std::sync::Arc<std::sync::Mutex<Vec<u8>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut io_cfg = ExecIo::new();
    io_cfg.set_stdout(Some(captured.clone()));
    run_steps_with_context_result_with_io(root, root, &steps, io_cfg).map(|_| ())?;
    let bytes = captured.lock().unwrap().clone();
    Ok(String::from_utf8(bytes).expect("captured stdout is valid UTF-8"))
}

#[test]
fn else_if_condition_reads_prior_negation() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $x: STRING|NULL = "hi"
            IF $x == null {
              ECHO "null"
            } ELSE IF TEXT_STARTS_WITH($x, "h") {
              ECHO $x
            }
        "#},
    )
    .expect("else-if condition must read $x as non-null");
    assert_eq!(out, "hi\n");
}

#[test]
fn reassign_nullable_after_early_exit_guard() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            FUNC F(): STRING|NULL {
              LET $x: STRING|NULL = "hi"
              IF $x == null { RETURN null }
              $x = null
              RETURN $x
            }
            LET $r: STRING|NULL = F()
            IF $r == null { ECHO "null-again" }
        "#},
    )
    .expect("assignment must check against the declared type, not the narrowed read type");
    assert_eq!(out, "null-again\n");
}

#[test]
fn reassign_nullable_inside_narrowed_branch() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $x: STRING|NULL = "hi"
            IF $x != null {
              $x = null
            }
            IF $x == null { ECHO "was-null" } ELSE { ECHO "still" }
        "#},
    )
    .expect("assignment inside a narrowed branch must accept the declared type");
    assert_eq!(out, "was-null\n");
}

#[test]
fn platform_guarded_siblings_survive_narrowing() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            FUNC F(): STRING {
              [family:unix] LET $x: STRING|NULL = "u"
              [family:windows] LET $x: STRING|NULL = "w"
              [family:unix] IF $x == null { RETURN "u-null" }
              [family:unix] LET $s: STRING = $x
              [family:unix] RETURN $s
              [family:windows] IF $x != null { RETURN $x }
              RETURN "done"
            }
            ECHO F()
        "#},
    )
    .expect("narrowing one platform sibling must not erase the other");
    assert!(
        out == "u\n" || out == "w\n",
        "unix returns the narrowed $s, windows returns $x: {out:?}"
    );
}

#[test]
fn std_typeof_qualified_narrows() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $x: STRING|NULL = "hi"
            IF STD::TYPE_OF($x) != "NULL" {
              ECHO $x
            }
        "#},
    )
    .expect("qualified STD::TYPE_OF comparisons narrow like bare TYPE_OF");
    assert_eq!(out, "hi\n");
}

#[test]
fn branch_mutation_after_early_exit_guard_rejected() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            FUNC F(): STRING {
              LET $x: STRING|NULL = "hi"
              IF $x == null { RETURN "null" }
              IF true {
                $x = null
              }
              LET $s: STRING = $x
              RETURN $s
            }
            ECHO F()
        "#},
    )
    .expect_err("assignment inside a fallthrough arm voids the outer narrowing");
    assert!(
        err.to_string().contains("STRING|NULL"),
        "static rejection names the declared type: {err}"
    );
}

#[test]
fn loop_back_edge_mutation_rejected() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $x: STRING|NULL = "hi"
            IF $x != null {
              FOR $i: INT IN [1, 2] {
                LET $s: STRING = $x
                $x = null
              }
            }
            ECHO "survived"
        "#},
    )
    .expect_err("loop-assigned variables read at their declared type inside the body");
    assert!(
        err.to_string().contains("STRING|NULL"),
        "static rejection names the declared type: {err}"
    );
}

#[test]
fn sub_guard_narrowing_shadows_broader_declaration() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            FUNC F(): STRING {
              [family:unix] LET $x: STRING|NULL = "u"
              [os:linux] IF $x == null { RETURN "null" }
              [os:linux] LET $s: STRING = $x
              RETURN "done"
            }
            ECHO F()
        "#},
    )
    .expect("stricter sub-guard narrowing shadows the broader declaration");
    assert_eq!(out, "done\n");
}

#[test]
fn unguarded_read_after_guarded_early_exit() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            FUNC F(): STRING|NULL {
              [family:unix] LET $x: STRING|NULL = "u"
              [family:windows] LET $x: STRING|NULL = "w"
              [family:unix] IF $x == null { RETURN "u-null" }
              RETURN $x
            }
            ECHO F()
        "#},
    )
    .expect("unguarded read unifies the latest entry per platform guard");
    assert!(
        out == "u\n" || out == "w\n",
        "the platform sibling value survives: {out:?}"
    );
}
