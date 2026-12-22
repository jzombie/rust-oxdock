//! DSL arithmetic (#112): infix ops with promotion, ordering comparisons,
//! and `INT()`/`FLOAT()` conversions over `LET`-captured strings.

use indoc::indoc;
use oxdock_core::exec::diagnostics as exec_diag;
use oxdock_core::{Engine, ExecIo, run_steps_with_context_result_with_io};
use oxdock_fs::{GuardedPath, GuardedTempDir};

fn guard_root(temp: &GuardedTempDir) -> GuardedPath {
    temp.as_guarded_path().clone()
}

fn run_script(root: &GuardedPath, script: &str) -> Result<(), anyhow::Error> {
    // File-local scripts call `STD` builtins; the import is fixture,
    // not subject: `IMPORT` semantics are covered in `import.rs`.
    let steps = oxdock_core::parse_script(&indoc::formatdoc! {r#"
        IMPORT [STD]
        {script}"#})
    .expect("parse script");
    run_steps_with_context_result_with_io(root, root, &steps, ExecIo::new())
        .map(|_| ())
        .map_err(anyhow::Error::from)
}

#[test]
fn arithmetic_over_captured_strings() {
    // The #112 bridge: capture yields `"41\n"`, `INT()` trims, `+ 1` promotes.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $size_str: STRING = ECHO 41
        LET $total: INT = INT($size_str) + 1
        ASSERT_EQ $total 42
    "#};
    run_script(&root, script).expect("captured arithmetic");
}

#[test]
fn leading_dot_floats_evaluate_like_zero_led() {
    // The issue repro end to end: `.5` after an operator in an
    // assignment stages the `0.5` float and evaluates to 2.5.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $i: FLOAT = 5
        $i = $i * .5
        ASSERT_EQ $i 2.5
        LET $n: FLOAT = -.5
        LET $neg: BOOL = $n < 0
        ASSERT_EQ $neg true
        LET $h: FLOAT = 1
        $h = $h * .5
        ASSERT_EQ $h .5
    "#};
    run_script(&root, script).expect("leading-dot floats evaluate");
}

#[test]
fn logical_operators_short_circuit() {
    // Short-circuiting is a runtime evaluation rule only: the
    // static checker walks both operands, so an undefined name on
    // the right fails before execution even when the left side
    // would skip it. A declared right side still never evaluates
    // when skipped (no side effect, no division by zero).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for script in [
        "LET $a: BOOL = true || $missing\n",
        "LET $b: BOOL = false && $missing\n",
    ] {
        let err =
            run_script(&root, script).expect_err("undefined right operand must fail statically");
        assert!(err.to_string().contains("undefined variable"), "{err}");
    }
    let script = indoc! {r#"
        FUNC TOUCH(): BOOL {
            WRITE touched.txt yes
            RETURN true
        }
        LET $a: BOOL = true || TOUCH()
        LET $b: BOOL = false && TOUCH()
        ASSERT_EQ $a true
        ASSERT_EQ $b false
        LET $t: STRING = PATH_TYPE("touched.txt")
        ASSERT_EQ $t "absent"
        LET $x: INT = 0
        LET $c: BOOL = $x != 0 && 10 / $x > 2
        ASSERT_EQ $c false
    "#};
    run_script(&root, script).expect("short-circuit skips evaluation");
}

#[test]
fn wrapped_conditions_evaluate() {
    // Rule: a condition may wrap after a binary operator (or before a
    // leading one); the wrapped form executes exactly like its
    // single-line spelling, short-circuit included.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $a: INT = 1
        LET $b: INT = 2
        IF $a == 1 &&
            $b == 2 {
            WRITE both.txt yes
        }
        IF $a == 1 &&
            $b == 3 {
            WRITE unexpected.txt no
        } ELSE {
            WRITE fallback.txt yes
        }
        IF false &&
            $a {
            WRITE bad.txt no
        } ELSE {
            WRITE sc.txt yes
        }
        LET $n: INT = 0
        WHILE $n < 3 &&
            $n >= 0 {
            $n = $n + 1
        }
        ASSERT_EQ $n 3
        LET $both: STRING = READ both.txt
        LET $fb: STRING = READ fallback.txt
        LET $sc: STRING = READ sc.txt
        ASSERT_EQ $both "yes"
        ASSERT_EQ $fb "yes"
        ASSERT_EQ $sc "yes"
        LET $t: STRING = PATH_TYPE("unexpected.txt")
        ASSERT_EQ $t "absent"
        // A trailing comment on the wrapped line ends that line's
        // continuation hunt: the following statement still runs.
        LET $ok: BOOL = $a == 1 && # comment on the wrapped line
            $b == 2
        IF $ok {
            WRITE after-comment.txt yes
        }
        IF true {
            LET $y: INT = 1 + # comment inside the block
                2
            WRITE inner-y.txt "{{ $y }}"
        }
        WRITE after-block.txt yes
        LET $ac: STRING = READ after-comment.txt
        ASSERT_EQ $ac "yes"
        LET $iy: STRING = READ inner-y.txt
        ASSERT_EQ $iy "3"
        LET $ab: STRING = READ after-block.txt
        ASSERT_EQ $ab "yes"
        // Every operator class wraps at execution: `||`, comparisons,
        // and each arithmetic operator, in LET, IF, and RETURN.
        LET $or_ok: BOOL = $a == 9 ||
            $b == 2
        IF $or_ok {
            WRITE or.txt yes
        }
        IF $a !=
            9 {
            WRITE ne.txt yes
        }
        LET $sum: INT = $b * 5 -
            $a
        ASSERT_EQ $sum 9
        LET $prod: INT = $b *
            4
        ASSERT_EQ $prod 8
        LET $quot: INT = $b * 10 /
            $a
        ASSERT_EQ $quot 20
        FUNC PICK($x: INT, $y: INT): BOOL {
            RETURN $x == 9 ||
                $y == 2
        }
        IF PICK($a, $b) {
            WRITE pick.txt yes
        }
        LET $or_body: STRING = READ or.txt
        LET $ne_body: STRING = READ ne.txt
        LET $pick_body: STRING = READ pick.txt
        ASSERT_EQ $or_body "yes"
        ASSERT_EQ $ne_body "yes"
        ASSERT_EQ $pick_body "yes"
        // Comment-only lines and inline block comments ride wraps:
        // the operand after them still belongs to the expression.
        IF $a == 1 &&
            # explain second clause
            $b == 2 {
            WRITE comment-line.txt yes
        }
        IF $a == 1 /* note */ &&
            $b == 2 {
            WRITE inline-block.txt yes
        }
        LET $cl_body: STRING = READ comment-line.txt
        LET $ib_body: STRING = READ inline-block.txt
        ASSERT_EQ $cl_body "yes"
        ASSERT_EQ $ib_body "yes"
    "#};
    run_script(&root, script).expect("wrapped conditions");
}

#[test]
fn float_equality_is_exact_without_epsilon() {
    // Same gotcha as the LET reference documents: exact binary fractions
    // compare true, decimal fractions may compare false. Dynamic operands
    // exercise the RPN comparator rather than the parse-time fold.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $a: FLOAT = 0.1
        LET $b: FLOAT = 0.2
        LET $c: FLOAT = 0.3
        LET $sum: FLOAT = $a + $b
        IF $sum == $c {
            WRITE unexpected.txt no
        }
        IF $sum > 0.299999 && $sum < 0.300001 {
            WRITE bounded.txt yes
        }
        LET $e: FLOAT = 0.5
        LET $f: FLOAT = 0.25
        LET $g: FLOAT = 0.75
        IF $e + $f == $g {
            WRITE exact.txt yes
        }
        LET $ok: STRING = READ bounded.txt
        LET $exact_ok: STRING = READ exact.txt
        ASSERT_EQ $ok "yes"
        ASSERT_EQ $exact_ok "yes"
        LET $t: STRING = PATH_TYPE("unexpected.txt")
        ASSERT_EQ $t "absent"
    "#};
    run_script(&root, script).expect("float equality");
}

#[test]
fn float_promotion_and_ordering() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $ratio: FLOAT = 1 + 2.5
        ASSERT_EQ $ratio 3.5
        IF $ratio > 3.0 {
            WRITE big.txt yes
        }
        IF 1 == 1.0 {
            WRITE eq.txt yes
        }
        IF 3 < 4.5 {
            WRITE lt.txt yes
        }
        LET $big: STRING = READ big.txt
        LET $eq: STRING = READ eq.txt
        LET $lt: STRING = READ lt.txt
        ASSERT_EQ $big "yes"
        ASSERT_EQ $eq "yes"
        ASSERT_EQ $lt "yes"
    "#};
    run_script(&root, script).expect("float promotion");
}

#[test]
fn running_total_accumulates() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $total: INT = 0
        LET $a: STRING = ECHO 7
        $total = $total + INT($a)
        LET $b: STRING = ECHO 8
        $total = $total + INT($b)
        ASSERT_EQ $total 15
    "#};
    run_script(&root, script).expect("running total");
}

#[test]
fn int_float_conversions_valid() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $n: INT = INT("  123  ")
        LET $f: FLOAT = FLOAT($n)
        LET $g: FLOAT = FLOAT("2.5")
        ASSERT_EQ $n 123
        ASSERT_EQ $f 123.0
        ASSERT_EQ $g 2.5
    "#};
    run_script(&root, script).expect("conversions");
}

#[test]
fn int_float_conversions_invalid_fail() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for script in [
        "LET $n: INT = INT(\"abc\")\n",
        "LET $n: INT = INT(\"3.5\")\n",
        "LET $f: FLOAT = FLOAT(\"abc\")\n",
        "LET $f: FLOAT = FLOAT(\"nan\")\n",
        "LET $f: FLOAT = FLOAT(\"inf\")\n",
    ] {
        run_script(&root, script).expect_err("invalid conversion must fail");
    }
}

#[test]
fn div_zero_and_overflow_fail() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for (script, needle) in [
        (
            "LET $x: INT = 1 / 0\n",
            "arithmetic error: integer overflow or division by zero",
        ),
        (
            indoc! {r#"
                LET $a: INT = 5
                LET $x: INT = $a / 0
            "#},
            "arithmetic error: integer overflow or division by zero",
        ),
        (
            "LET $x: FLOAT = 1.0 / 0.0\n",
            "arithmetic error: float division by zero",
        ),
        (
            indoc! {r#"
                LET $a: INT = 9223372036854775807
                LET $x: INT = $a + 1
            "#},
            "arithmetic error: integer overflow or division by zero",
        ),
    ] {
        let err = run_script(&root, script).expect_err("arithmetic error must fail");
        assert!(
            err.to_string().contains(needle),
            "wrong error for {script:?}, got: {err:#}"
        );
    }
}

#[test]
fn every_int_op_overflows_loudly() {
    // Add is pinned above; Sub/Mul/Div/Neg share the checked path but each
    // gets its own pin so a future shortcut on one op cannot slip through.
    // All operands ride variables so the overflow surfaces at runtime.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for (script, needle) in [
        (
            indoc! {r#"
                LET $m: INT = -9223372036854775808
                LET $x: INT = $m - 1
            "#},
            "arithmetic error: integer overflow or division by zero",
        ),
        (
            indoc! {r#"
                LET $a: INT = 9223372036854775807
                LET $x: INT = $a * 2
            "#},
            "arithmetic error: integer overflow or division by zero",
        ),
        (
            indoc! {r#"
                LET $m: INT = -9223372036854775808
                LET $n: INT = 0 - 1
                LET $x: INT = $m / $n
            "#},
            "arithmetic error: integer overflow or division by zero",
        ),
        (
            indoc! {r#"
                LET $m: INT = -9223372036854775808
                LET $x: INT = -$m
            "#},
            "arithmetic error: integer overflow",
        ),
    ] {
        let err = run_script(&root, script).expect_err("int overflow must fail");
        assert!(
            err.to_string().contains(needle),
            "wrong error for {script:?}, got: {err:#}"
        );
    }
}

#[test]
fn float_overflow_to_infinity_fails() {
    // Numeric literals have no exponent syntax, so enter through
    // `FLOAT("1e308")`: ten times that is +inf, which bails instead of
    // storing a non-finite value.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $big: FLOAT = FLOAT("1e308")
        LET $x: FLOAT = $big * 10.0
    "#};
    let err = run_script(&root, script).expect_err("float overflow must fail");
    assert!(
        err.to_string()
            .contains("arithmetic error: non-finite float result"),
        "wrong error, got: {err:#}"
    );
}

#[test]
fn string_operands_never_convert_implicitly() {
    // The reference promises this: `"100" + 1` is a Type Error, not 101.
    // Cross the boundary explicitly with INT() / FLOAT() instead.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(&root, "LET $x: INT = \"100\" + 1\n").expect_err("string math must fail");
    run_script(&root, "LET $x: BOOL = \"3.14\" > 2.0\n").expect_err("string ordering must fail");
}

#[test]
fn ordering_on_non_numerics_fails() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(&root, "LET $x: BOOL = \"a\" < \"b\"\n").expect_err("ordering strings must fail");
}

#[test]
fn not_operand_uses_truthiness() {
    // `!` reads every operand through the one truthiness rule:
    // zero numbers and empty collections negate to true, nonzero
    // to false, and `STRING` operands read through the `BOOL`
    // spellings. Handles and `VOID` have no truthiness and fail
    // statically naming `!`, before any step executes.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                LET $a: BOOL = !0
                ASSERT_EQ $a true
                LET $b: BOOL = !5
                ASSERT_EQ $b false
                LET $c: BOOL = !0.0
                ASSERT_EQ $c true
                LET $d: BOOL = !LEN("")
                ASSERT_EQ $d true
                LET $e: BOOL = !LEN("x")
                ASSERT_EQ $e false
                LET $f: BOOL = !"false"
                ASSERT_EQ $f true
                LET $g: BOOL = !"true"
                ASSERT_EQ $g false
                LET $h: BOOL = ![]
                ASSERT_EQ $h true
            "#},
        )
        .expect("truthy and falsy `!` operands pass");
    // Static means before execution: the leading `WRITE` never runs.
    let script = indoc! {r#"
        WRITE marker.txt "ran"
        LET $p: PIPE
        LET $b: BOOL = !$p
    "#};
    let err = Engine::new()
        .run_script(&root, script)
        .expect_err("handle `!` operand must fail statically");
    assert_eq!(err.key(), exec_diag::KEY_DSL_CHECK_NOT_TYPE);
    assert!(
        err.to_string()
            .contains("unary '!' requires a truthy value, got PIPE"),
        "{err}"
    );
    assert!(!root.join("marker.txt").unwrap().exists());
    // A `VOID` operand is rejected on the void path, not as a type miss.
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                FUNC PING(): VOID {
                    ECHO hi
                }
                LET $b: BOOL = !PING()
            "#},
        )
        .expect_err("VOID `!` operand must fail statically");
    assert_eq!(err.key(), exec_diag::KEY_DSL_CHECK_VOID_TO_NOT);
    assert!(
        err.to_string().contains("VOID has no value to negate"),
        "{err}"
    );
}

#[test]
fn not_operand_any_defers_to_runtime() {
    // An `ANY` operand defers truthiness to the runtime guard:
    // `0` is falsy so `!$x` passes, while text with no boolean
    // spelling fails naming `!`, not a condition.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                LET $x: ANY = 0
                LET $b: BOOL = !$x
                ASSERT_EQ $b true
                LET $y: ANY = "false"
                LET $c: BOOL = !$y
                ASSERT_EQ $c true
                LET $z: ANY = 2
                LET $d: BOOL = !$z
                ASSERT_EQ $d false
            "#},
        )
        .expect("ANY truthiness passes the guard");
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                LET $x: ANY = "hello"
                LET $b: BOOL = !$x
            "#},
        )
        .expect_err("runtime `!` on unparseable STRING must fail");
    assert_eq!(err.key(), exec_diag::KEY_DSL_EVAL_NOT_NEEDS_BOOL);
    assert!(
        err.to_string()
            .contains("unary '!' requires a truthy value, found STRING(\"hello\")"),
        "{err}"
    );
    assert!(
        !err.to_string()
            .contains("condition requires a truthy value"),
        "{err}"
    );
}

#[test]
fn not_operand_bool_passes_both_layers() {
    // The adjacent legal shapes: `$flag: BOOL` negates
    // statically and at runtime, double negation round-trips, and
    // `LEN("") == 0` remains available for emptiness.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                LET $flag: BOOL = true
                LET $b: BOOL = !$flag
                ASSERT_EQ $b false
                LET $dbl: BOOL = !!$flag
                ASSERT_EQ $dbl true
                LET $empty: BOOL = LEN("") == 0
                ASSERT_EQ $empty true
                LET $off: BOOL = false
                IF !$off {
                    WRITE negated.txt "yes"
                }
                LET $txt: STRING = READ negated.txt
                ASSERT_EQ $txt "yes"
            "#},
        )
        .expect("BOOL `!` operands pass both layers");
}

#[test]
fn condition_operands_use_truthiness() {
    // Every truthiness context shares the one rule and the static
    // owner: `INT` conditions pass in `IF`, `ELSE IF`, `WHILE`,
    // bare `SWITCH` cases, and both `&&`/`||` operands, while
    // handles reject statically in each of them.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                LET $n: INT = 2
                IF $n {
                    WRITE if.txt yes
                }
                IF false {
                    WRITE bad1.txt no
                } ELSE IF $n {
                    WRITE elseif.txt yes
                }
                LET $m: INT = 0
                WHILE $m {
                    WRITE bad2.txt no
                }
                SWITCH {
                    CASE $n {
                        WRITE switch.txt yes
                    }
                    DEFAULT {
                        WRITE bad3.txt no
                    }
                }
                LET $b: BOOL = $n && true
                ASSERT_EQ $b true
                LET $c: BOOL = true && $n
                ASSERT_EQ $c true
                LET $z: INT = 0
                LET $d: BOOL = $z || false
                ASSERT_EQ $d false
                LET $s: STRING = "false"
                IF $s {
                    WRITE bad4.txt no
                } ELSE {
                    WRITE str.txt falsy
                }
                LET $t: STRING = "true"
                IF $t {
                    WRITE strue.txt yes
                }
                LET $if_body: STRING = READ if.txt
                ASSERT_EQ $if_body "yes"
                LET $elseif_body: STRING = READ elseif.txt
                ASSERT_EQ $elseif_body "yes"
                LET $switch_body: STRING = READ switch.txt
                ASSERT_EQ $switch_body "yes"
                LET $str_body: STRING = READ str.txt
                ASSERT_EQ $str_body "falsy"
                LET $strue_body: STRING = READ strue.txt
                ASSERT_EQ $strue_body "yes"
            "#},
        )
        .expect("INT and BOOL-spelled STRING conditions pass");
    for script in [
        indoc! {r#"
            LET $p: PIPE
            IF $p {
                ECHO hi
            }
        "#},
        indoc! {r#"
            LET $p: PIPE
            IF false {
                ECHO hi
            } ELSE IF $p {
                ECHO hi
            }
        "#},
        indoc! {r#"
            LET $p: PIPE
            WHILE $p {
                ECHO hi
            }
        "#},
        indoc! {r#"
            LET $p: PIPE
            LET $b: BOOL = $p && true
        "#},
        indoc! {r#"
            LET $p: PIPE
            LET $b: BOOL = true && $p
        "#},
        indoc! {r#"
            LET $p: PIPE
            SWITCH {
                CASE $p {
                    ECHO hi
                }
            }
        "#},
    ] {
        let err = Engine::new()
            .run_script(&root, script)
            .expect_err("handle condition must fail statically");
        assert_eq!(
            err.key(),
            exec_diag::KEY_DSL_CHECK_CONDITION_TYPE,
            "{script}"
        );
        assert!(
            err.to_string()
                .contains("condition requires a truthy value, got PIPE"),
            "{err}"
        );
    }
    // A `VOID` condition is rejected on the void path.
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                FUNC PING(): VOID {
                    ECHO hi
                }
                IF PING() {
                    ECHO hi
                }
            "#},
        )
        .expect_err("VOID condition must fail statically");
    assert_eq!(err.key(), exec_diag::KEY_DSL_CHECK_VOID_TO_CONDITION);
    assert!(
        err.to_string().contains("VOID has no value in a condition"),
        "{err}"
    );
}

#[test]
fn condition_any_defers_to_runtime_guard() {
    // `ANY` conditions defer to the binder-inserted runtime guard:
    // reached operands convert through truthiness (text with no
    // boolean spelling fails naming the condition), while
    // short-circuited operands never evaluate and stay sound
    // even when their value has no truthiness.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for script in [
        indoc! {r#"
            LET $x: ANY = "hello"
            IF $x {
                ECHO hi
            }
        "#},
        indoc! {r#"
            LET $x: ANY = "hello"
            LET $b: BOOL = true && $x
        "#},
    ] {
        let err = Engine::new()
            .run_script(&root, script)
            .expect_err("runtime condition guard must reject unparseable STRING");
        assert_eq!(
            err.key(),
            exec_diag::KEY_DSL_EVAL_CONDITION_NEEDS_BOOL,
            "{script}"
        );
        assert!(
            err.to_string()
                .contains("condition requires a truthy value, found STRING(\"hello\")"),
            "{err}"
        );
    }
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                LET $x: ANY = 0
                IF $x {
                    WRITE bad.txt no
                }
                LET $t: STRING = PATH_TYPE("bad.txt")
                ASSERT_EQ $t "absent"
                LET $b: BOOL = true && $x
                ASSERT_EQ $b false
                LET $y: ANY = "hello"
                LET $c: BOOL = false && $y
                ASSERT_EQ $c false
                LET $d: BOOL = true || $y
                ASSERT_EQ $d true
            "#},
        )
        .expect("falsy ANY passes; short-circuited operands never reach the guard");
}

#[test]
fn concrete_string_without_boolean_spelling_fails_at_runtime() {
    // A concrete `STRING` is statically truthy-typed, so text with
    // no boolean spelling (empty string included) passes the
    // static pass and fails at the runtime guard in both `IF` and
    // `!`. The adjacent legal spellings (`"false"`/`"true"`) pass
    // in `condition_operands_use_truthiness`.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for (script, key, needle) in [
        (
            indoc! {r#"
                LET $s: STRING = "hello"
                IF $s {
                    ECHO hi
                }
            "#},
            exec_diag::KEY_DSL_EVAL_CONDITION_NEEDS_BOOL,
            "condition requires a truthy value, found STRING(\"hello\")",
        ),
        (
            indoc! {r#"
                LET $s: STRING = ""
                IF $s {
                    ECHO hi
                }
            "#},
            exec_diag::KEY_DSL_EVAL_CONDITION_NEEDS_BOOL,
            "condition requires a truthy value, found STRING(\"\")",
        ),
        (
            indoc! {r#"
                LET $s: STRING = "hello"
                LET $b: BOOL = !$s
            "#},
            exec_diag::KEY_DSL_EVAL_NOT_NEEDS_BOOL,
            "unary '!' requires a truthy value, found STRING(\"hello\")",
        ),
        (
            indoc! {r#"
                LET $s: STRING = ""
                LET $b: BOOL = !$s
            "#},
            exec_diag::KEY_DSL_EVAL_NOT_NEEDS_BOOL,
            "unary '!' requires a truthy value, found STRING(\"\")",
        ),
    ] {
        let err = Engine::new()
            .run_script(&root, script)
            .expect_err("concrete unspellable STRING must fail at runtime");
        assert_eq!(err.key(), key, "{script}");
        assert!(err.to_string().contains(needle), "{err}");
    }
}

#[test]
fn numeric_guards_defer_for_any() {
    // Numeric contexts share the same ownership split: concrete
    // non-numerics fail statically (covered by the arithmetic
    // suite), `ANY` operands defer to the binder-inserted guards
    // on both the AST and compiled-math paths, and numeric `ANY`
    // values pass.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for (script, key, message) in [
        (
            indoc! {r#"
                LET $a: ANY = "s"
                LET $n: INT = -$a
            "#},
            exec_diag::KEY_DSL_EVAL_NEG_NEEDS_NUMERIC,
            "unary '-' requires Int or Float, found STRING(\"s\")",
        ),
        (
            indoc! {r#"
                LET $a: ANY = "s"
                LET $n: INT = $a + 1
            "#},
            exec_diag::KEY_DSL_EVAL_ARITH_OPERAND_NEEDS_NUMERIC,
            "arithmetic requires Int or Float, found STRING(\"s\")",
        ),
        (
            indoc! {r#"
                LET $a: ANY = "s"
                LET $n: INT = $a + { RETURN 1 }
            "#},
            exec_diag::KEY_DSL_EVAL_ARITH_OPERAND_NEEDS_NUMERIC,
            "arithmetic requires Int or Float, found STRING(\"s\")",
        ),
        (
            indoc! {r#"
                LET $a: ANY = "s"
                LET $b: BOOL = $a < 1
            "#},
            exec_diag::KEY_DSL_EVAL_ORDERING_OPERAND_NEEDS_NUMERIC,
            "ordering comparison requires Int or Float, found STRING(\"s\")",
        ),
    ] {
        let err = Engine::new()
            .run_script(&root, script)
            .expect_err("runtime numeric guard must reject STRING");
        assert_eq!(err.key(), key, "{script}");
        assert!(err.to_string().contains(message), "{err}");
    }
    // A concrete non-numeric operand rejects statically even when
    // its sibling is `ANY`: `Reject` precedes `Defer`, so `$a + "s"`
    // can never defer in the hope that `$a` holds a number.
    for (script, key) in [
        (
            indoc! {r#"
                LET $a: ANY = 2
                LET $n: INT = $a + "s"
            "#},
            exec_diag::KEY_DSL_CHECK_ARITHMETIC_TYPE,
        ),
        (
            indoc! {r#"
                LET $a: ANY = 2
                LET $n: INT = "s" + $a
            "#},
            exec_diag::KEY_DSL_CHECK_ARITHMETIC_TYPE,
        ),
        (
            indoc! {r#"
                LET $a: ANY = 2
                LET $b: BOOL = $a < "s"
            "#},
            exec_diag::KEY_DSL_CHECK_ORDERING_TYPE,
        ),
        (
            indoc! {r#"
                LET $a: ANY = 2
                LET $b: BOOL = "s" < $a
            "#},
            exec_diag::KEY_DSL_CHECK_ORDERING_TYPE,
        ),
    ] {
        let err = Engine::new()
            .run_script(&root, script)
            .expect_err("concrete non-numeric beside ANY must fail statically");
        assert_eq!(err.key(), key, "{script}: {err}");
    }
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                LET $a: ANY = 2
                LET $n: INT = $a + 1
                ASSERT_EQ $n 3
                LET $m: INT = -$a
                LET $neg: INT = -2
                ASSERT_EQ $m $neg
                LET $b: BOOL = $a < 3
                ASSERT_EQ $b true
            "#},
        )
        .expect("numeric ANY values pass the guards");
}

#[test]
fn modulo_remainder_precedence_and_leap_years() {
    // `%` is INT remainder at the `*`/`/` tier: 2026 % 4 leaves 2,
    // precedence and left associativity match `*` and `/`, and the
    // sign follows the dividend (truncated division).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                LET $r: INT = 2026 % 4
                ASSERT_EQ $r 2
                LET $p: INT = 2 + 10 % 4 * 3
                ASSERT_EQ $p 8
                LET $assoc: INT = 20 % 6 % 4
                ASSERT_EQ $assoc 2
                LET $neg: INT = -7 % 3
                LET $neg_one: INT = -1
                ASSERT_EQ $neg $neg_one
                LET $year: INT = 2026
                LET $step: INT = 4
                LET $dyn: INT = $year % $step
                ASSERT_EQ $dyn 2
            "#},
        )
        .expect("modulo computes remainders");
    // The leap-year rule that motivated `%`: divisible-by-4 years
    // leap, century years do not, quadricentennial years leap again.
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                LET $year: INT = 2000
                LET $leap: BOOL = false
                IF $year % 4 == 0 {
                    $leap = true
                }
                IF $year % 100 == 0 {
                    $leap = false
                }
                IF $year % 400 == 0 {
                    $leap = true
                }
                ASSERT_EQ $leap true
                $year = 1900
                $leap = false
                IF $year % 4 == 0 {
                    $leap = true
                }
                IF $year % 100 == 0 {
                    $leap = false
                }
                IF $year % 400 == 0 {
                    $leap = true
                }
                ASSERT_EQ $leap false
                $year = 2024
                $leap = false
                IF $year % 4 == 0 {
                    $leap = true
                }
                IF $year % 100 == 0 {
                    $leap = false
                }
                IF $year % 400 == 0 {
                    $leap = true
                }
                ASSERT_EQ $leap true
                $year = 2023
                $leap = false
                IF $year % 4 == 0 {
                    $leap = true
                }
                IF $year % 100 == 0 {
                    $leap = false
                }
                IF $year % 400 == 0 {
                    $leap = true
                }
                ASSERT_EQ $leap false
                $year = 2100
                $leap = false
                IF $year % 4 == 0 {
                    $leap = true
                }
                IF $year % 100 == 0 {
                    $leap = false
                }
                IF $year % 400 == 0 {
                    $leap = true
                }
                ASSERT_EQ $leap false
            "#},
        )
        .expect("leap-year rule over % 4, % 100, and % 400");
}

#[test]
fn modulo_rejects_float_and_bad_operands() {
    // Modulo is INT only on both paths: concrete FLOAT (or any
    // concrete non-INT) operands fail statically with the modulo
    // key, `ANY` operands defer to the integer guard, and the
    // guard names the found value. Remainder by zero fails closed
    // at runtime with the shared overflow/divide-by-zero key.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for (script, key) in [
        (
            indoc! {r#"
                LET $f: FLOAT = 5.5
                LET $n: INT = $f % 2
            "#},
            exec_diag::KEY_DSL_CHECK_MOD_TYPE,
        ),
        (
            indoc! {r#"
                LET $n: INT = 5 % 2.0
            "#},
            exec_diag::KEY_DSL_CHECK_MOD_TYPE,
        ),
        (
            indoc! {r#"
                LET $s: STRING = "s"
                LET $n: INT = $s % 2
            "#},
            exec_diag::KEY_DSL_CHECK_MOD_TYPE,
        ),
        (
            // Reject precedes Defer: a concrete FLOAT beside an
            // `ANY` sibling rejects statically, never deferring.
            indoc! {r#"
                LET $a: ANY = 2
                LET $n: INT = $a % 1.5
            "#},
            exec_diag::KEY_DSL_CHECK_MOD_TYPE,
        ),
        (
            indoc! {r#"
                LET $a: ANY = 5.5
                LET $n: INT = $a % 2
            "#},
            exec_diag::KEY_DSL_EVAL_MOD_OPERAND_NEEDS_INT,
        ),
        (
            indoc! {r#"
                LET $a: ANY = "s"
                LET $n: INT = $a % { RETURN 1 }
            "#},
            exec_diag::KEY_DSL_EVAL_MOD_OPERAND_NEEDS_INT,
        ),
        (
            indoc! {r#"
                LET $z: INT = 0
                LET $n: INT = 2026 % $z
            "#},
            exec_diag::KEY_DSL_EVAL_ARITH_OVERFLOW_DIV_ZERO,
        ),
        (
            indoc! {r#"
                LET $n: INT = 5 % 0
            "#},
            exec_diag::KEY_DSL_EVAL_ARITH_OVERFLOW_DIV_ZERO,
        ),
    ] {
        let err = Engine::new()
            .run_script(&root, script)
            .expect_err("bad modulo operand must fail closed");
        assert_eq!(err.key(), key, "{script}: {err}");
    }
    // The adjacent legal shapes still pass: an `ANY` holding an
    // INT passes through both the compiled-math and AST paths.
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                LET $a: ANY = 2026
                LET $n: INT = $a % 4
                ASSERT_EQ $n 2
                LET $m: INT = $a % { RETURN 4 }
                ASSERT_EQ $m 2
            "#},
        )
        .expect("INT modulo passes");
}

#[test]
fn modulo_guard_rejects_before_right_side_effects() {
    // Guard elision is domain-aware: the left operand is an
    // arithmetic node whose Numeric result does not satisfy the
    // Mod context's Integer domain, so it keeps its Mod guard.
    // On the AST path that guard rejects the FLOAT(2.5) sum
    // before the right operand's block ever runs: no leaked
    // write, and the failure names the modulo key.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                LET $a: ANY = 1.5
                LET $n: INT = ($a + { RETURN 1 }) % { WRITE leaked.txt "ran"; RETURN 2 }
            "#},
        )
        .expect_err("FLOAT arithmetic result must fail the modulo guard");
    assert_eq!(err.key(), exec_diag::KEY_DSL_EVAL_MOD_OPERAND_NEEDS_INT);
    assert!(
        err.to_string()
            .contains("modulo requires Int, found FLOAT(2.5)"),
        "{err}"
    );
    assert!(
        !root.join("leaked.txt").unwrap().exists(),
        "right operand must not run after the left guard rejects"
    );
    // The adjacent legal shapes pass the same guard: an INT sum
    // through the AST path, and a modulo result (Integer domain)
    // nested under modulo, which elides soundly.
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                LET $a: ANY = 2026
                LET $n: INT = ($a + { RETURN 1 }) % { RETURN 4 }
                ASSERT_EQ $n 3
                LET $m: INT = ($a % 100) % 4
                ASSERT_EQ $m 2
            "#},
        )
        .expect("INT modulo operands pass");
}

#[test]
fn inspect_equality_through_rpn() {
    // `INSPECT($p)` inside a comparison lowers to name-preserving RPN ops.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $p: PIPE
        IF INSPECT($p) == INSPECT($p) {
            WRITE same.txt yes
        }
        LET $ok: STRING = READ same.txt
        ASSERT_EQ $ok "yes"
    "#};
    run_script(&root, script).expect("inspect compare");
}

#[test]
fn subtraction_operand_order() {
    // Non-commutative ops must restore left-to-right order (`5 - 3 == 2`).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $a: INT = 5
        LET $b: INT = 3
        LET $d: INT = $a - $b
        ASSERT_EQ $d 2
    "#};
    run_script(&root, script).expect("subtraction order");
}

#[test]
fn negative_literal_binds() {
    // Negative literals bind directly. Note: `ASSERT_EQ $neg -5` would
    // parse `- 5` as subtraction of the first argument, so the expected
    // value is bound separately; both routes must yield Int(-5).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $neg: INT = -5
        LET $e: INT = 0 - 5
        ASSERT_EQ $neg $e
    "#};
    run_script(&root, script).expect("negative literal");
}

#[test]
fn subtraction_yields_negative() {
    // `3 - 8` is -5, pinning signed results (nothing covered these before).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $d: INT = 3 - 8
        LET $e: INT = 0 - 5
        ASSERT_EQ $d $e
    "#};
    run_script(&root, script).expect("negative subtraction");
}

#[test]
fn negative_multiplication() {
    // Sign handling across multiplication: `-3 * 4` and `3 * -4` are -12.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $a: INT = -3 * 4
        LET $b: INT = 3 * -4
        LET $e: INT = 0 - 12
        ASSERT_EQ $a $e
        ASSERT_EQ $b $e
    "#};
    run_script(&root, script).expect("negative multiplication");
}

#[test]
fn negative_division_truncates_toward_zero() {
    // Integer division truncates toward zero: `-7 / 2` is -3 (not floored -4).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $x: INT = 0 - 7
        LET $q: INT = $x / 2
        LET $r: INT = 7 / (0 - 2)
        LET $e: INT = 0 - 3
        ASSERT_EQ $q $e
        ASSERT_EQ $r $e
    "#};
    run_script(&root, script).expect("negative division");
}

#[test]
fn negative_float_division() {
    // Float division keeps the sign and fraction: `-7.0 / 2` is -3.5.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $f: FLOAT = -7.0 / 2
        LET $e: FLOAT = 0.0 - 3.5
        ASSERT_EQ $f $e
    "#};
    run_script(&root, script).expect("negative float division");
}

#[test]
fn deep_dynamic_nesting_evaluates() {
    // Right-nested parens through the RPN loop: 2 * (2 * (2 + 3)) = 20.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $a: INT = 2
        LET $b: INT = 2
        LET $c: INT = 2
        LET $d: INT = 3
        LET $x: INT = $a * ($b * ($c + $d))
        ASSERT_EQ $x 20
    "#};
    run_script(&root, script).expect("deep nesting");
}

#[test]
fn right_nested_division_order() {
    // `$x / ($y / $z)` is 20; left-assoc `($x / $y) / $z` would be 5.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $x: INT = 100
        LET $y: INT = 10
        LET $z: INT = 2
        LET $q: INT = $x / ($y / $z)
        ASSERT_EQ $q 20
    "#};
    run_script(&root, script).expect("division order");
}

#[test]
fn call_embedded_in_nested_arithmetic_evaluates() {
    // `MathOp::Call` arg restore inside nested terms: 10 + 3 * (12 + 2) = 52.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $s: STRING = "  12  "
        LET $x: INT = 10 + (3 * (INT($s) + 2))
        ASSERT_EQ $x 52
    "#};
    run_script(&root, script).expect("nested call");
}

#[test]
fn mixed_promotion_dynamic() {
    // Int division at the leaf, Float promotion outward: 4.0.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $h: INT = 1
        LET $i: INT = 2
        LET $j: FLOAT = 3.5
        LET $k: INT = 4
        LET $l: INT = 2
        LET $x: FLOAT = $h + ($i * ($j - ($k / $l)))
        ASSERT_EQ $x 4.0
    "#};
    run_script(&root, script).expect("mixed promotion");
}

#[test]
fn ordering_over_complex_dynamic_subtrees() {
    // Both comparison sides compile to RPN: 8 <= 8 is true.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $a: INT = 2
        LET $b: INT = 3
        LET $c: INT = 1
        LET $d: INT = 10
        LET $e: INT = 1
        LET $f: INT = 2
        IF ($a * ($b + $c)) <= ($d - ($e * $f)) {
            WRITE ok.txt yes
        }
        LET $ok: STRING = READ ok.txt
        ASSERT_EQ $ok "yes"
    "#};
    run_script(&root, script).expect("complex ordering");
}

#[test]
fn unary_interleaved_dynamic() {
    // `-$a * -($b + $c)` = -2 * -17 = 34.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $a: INT = 2
        LET $b: INT = 3
        LET $c: INT = 14
        LET $x: INT = -$a * -($b + $c)
        ASSERT_EQ $x 34
    "#};
    run_script(&root, script).expect("unary interleaved");
}

#[test]
fn script_calls_resolve_inside_arithmetic() {
    // RPN math routes script calls through the same resolution and
    // execution as statement calls (was: unknown function SCRIPT::*).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC DOUBLE(): INT {
            RETURN 21
        }
        FUNC QUAD(): INT {
            RETURN DOUBLE() * 2
        }
        LET $top: INT = DOUBLE() * 2
        ASSERT_EQ $top 42
        LET $q: INT = QUAD()
        ASSERT_EQ $q 42
    "#};
    run_script(&root, script).expect("script calls serve arithmetic");
}

#[test]
fn math_calls_enforce_arity() {
    // The shared gate rides along into math: arity mismatches fail
    // before executing. (Depth is pinned by the statement-call BOOM
    // test through the same gate owner; a 64-deep RPN recursion
    // overflows test-thread stacks, so it stays a manual check:
    // `FUNC F(): ANY { RETURN F() + 1 }` trips the budget on the CLI.)
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(
        &root,
        indoc! {r#"
            FUNC ONE($a: INT): INT {
                RETURN $a
            }
            LET $r: INT = ONE() * 2
        "#},
    )
    .expect_err("math calls must enforce arity");
    assert!(
        format!("{err:#}").contains("expects 1 argument(s), got 0"),
        "{err:#}"
    );
}
