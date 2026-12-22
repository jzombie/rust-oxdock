use indoc::indoc;
use oxdock_core::{ExecIo, run_steps_with_context_result_with_io};
use oxdock_fs::{GuardedPath, PathResolver};
use oxdock_macros::oxdock;

fn run_steps_without_snapshot(root: &GuardedPath, steps: &[oxdock_parser::Step]) {
    run_steps_with_context_result_with_io(root, root, steps, ExecIo::new()).unwrap();
}

fn read_file(root: &GuardedPath, name: &str) -> String {
    let resolver = PathResolver::new(root.root(), root.root()).unwrap();
    resolver.read_to_string(&root.join(name).unwrap()).unwrap()
}

#[test]
fn macro_nested_arithmetic_folds_and_runs() {
    // Folded-literal path through `emit_expr`: 2 * (2 * (2 + 3)) * 4 = 80.
    let steps = oxdock! {
        LET $x: INT = 2 * (2 * (2 + 3)) * 4
        WRITE nested.txt "{{ $x }}"
    };

    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &steps);
    assert_eq!(read_file(&root, "nested.txt"), "80");
}

#[test]
fn macro_modulo_matches_parsed_runtime() {
    // Modulo through `emit_math_op`: a dynamic remainder emits
    // `MathOp::Mod` and runs exactly like the parsed spelling.
    let via_macro = oxdock! {
        LET $year: INT = 2026
        LET $r: INT = $year % 4
        WRITE rem.txt "{{ $r }}"
    };
    let via_parse = oxdock_core::parse_script(indoc! {r#"
        LET $year: INT = 2026
        LET $r: INT = $year % 4
        WRITE rem.txt "{{ $r }}"
    "#})
    .unwrap();
    assert_eq!(via_macro, via_parse);

    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &via_macro);
    assert_eq!(read_file(&root, "rem.txt"), "2");
}

#[test]
fn macro_dynamic_rpn_matches_runtime() {
    // RPN path through `emit_math_op`: vars, call, ordering, Inspect op.
    let steps = oxdock! {
        IMPORT [STD]
        LET $size_str: STRING = ECHO 14
        LET $total: INT = INT($size_str) + 1
        LET $ratio: FLOAT = 1 + ($total * (2.5 - (4 / 2)))
        IF ($total * 2) > ($total + 10) {
            WRITE big.txt yes
        }
        IF $total == 15 {
            WRITE total.txt "{{ $total }}|{{ $ratio }}"
        }
    };

    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &steps);
    // 14 + 1 = 15; 1 + (15 * (2.5 - 2)) = 8.5; 30 > 25 so big.txt exists.
    assert_eq!(read_file(&root, "total.txt"), "15|8.5");
    assert_eq!(read_file(&root, "big.txt"), "yes");
}

#[test]
fn macro_wrapped_condition_matches_single_line() {
    // Rule: a condition wrapped after `&&` (here with a `$`-led
    // continuation, which the token rebuild would otherwise split)
    // expands and runs exactly like its single-line spelling.
    let via_macro = oxdock! {
        LET $a: INT = 1
        LET $b: INT = 2
        IF $a == 1 &&
            $b == 2 {
            WRITE wrapped.txt yes
        }
        IF ($a == 1 &&
            $b == 2) {
            WRITE paren.txt yes
        }
        IF $a == 9 ||
            $b == 2 {
            WRITE or.txt yes
        }
        IF $a ==
            1 {
            WRITE eq.txt yes
        }
        LET $n: INT = $b * 5 -
            $a
        WRITE arith.txt "{{ $n }}"
    };
    let via_parse = oxdock_core::parse_script(indoc! {r#"
        LET $a: INT = 1
        LET $b: INT = 2
        IF $a == 1 &&
            $b == 2 {
        WRITE wrapped.txt yes
        }
        IF ($a == 1 &&
            $b == 2) {
        WRITE paren.txt yes
        }
        IF $a == 9 ||
            $b == 2 {
        WRITE or.txt yes
        }
        IF $a ==
            1 {
        WRITE eq.txt yes
        }
        LET $n: INT = $b * 5 -
            $a
        WRITE arith.txt "{{ $n }}"
    "#})
    .unwrap();
    assert_eq!(via_macro, via_parse);

    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &via_macro);
    assert_eq!(read_file(&root, "wrapped.txt"), "yes");
    assert_eq!(read_file(&root, "paren.txt"), "yes");
    assert_eq!(read_file(&root, "or.txt"), "yes");
    assert_eq!(read_file(&root, "eq.txt"), "yes");
    assert_eq!(read_file(&root, "arith.txt"), "9");
}

#[test]
fn macro_commented_wrap_keeps_following_statements() {
    // Rule: a `#` comment on a wrapped line bounds only that line in
    // the macro frontend too: the statement after the wrapped
    // expression (and after a block holding one) still runs.
    let steps = oxdock! {
        LET $a: INT = 1
        LET $b: INT = 2
        LET $ok: BOOL = $a == 1 && # comment on line 1
            $b == 2
        IF $ok {
            WRITE wrapped.txt yes
        }
        IF true {
            LET $y: INT = 1 + # comment inside block
                2
            WRITE inner.txt "{{ $y }}"
        }
        WRITE after.txt yes
    };

    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &steps);
    assert_eq!(read_file(&root, "wrapped.txt"), "yes");
    assert_eq!(read_file(&root, "inner.txt"), "3");
    assert_eq!(read_file(&root, "after.txt"), "yes");
}

#[test]
fn macro_paren_comment_before_close() {
    // Rule: a `#` comment just before a synthesized `)`/`]` close
    // must not swallow the delimiter: the close lands on its own
    // rendered line instead of gluing onto the comment text.
    let steps = oxdock! {
        IMPORT [STD]
        LET $a: INT = 1
        LET $b: INT = 2
        IF ($a == 1 &&
            $b == 2 # comment before closing paren
        ) {
            WRITE paren_comment.txt yes
        }
        LET $xs: LIST<INT> = [1,
            2 # comment before closing bracket
        ]
        WRITE bracket_comment.txt "{{ LEN($xs) }}"
    };

    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &steps);
    assert_eq!(read_file(&root, "paren_comment.txt"), "yes");
    assert_eq!(read_file(&root, "bracket_comment.txt"), "2");
}

#[test]
fn macro_emitted_steps_equal_parsed_steps() {
    // Emit fidelity: macro expansion must equal runtime parsing, including
    // CompiledMath, Arithmetic fallback, calls, and Inspect ops.
    let via_macro = oxdock! {
        IMPORT [STD]
        LET $t: INT = $total + INT($size_str)
        LET $ok: BOOL = INSPECT($p) == INSPECT($p)
        LET $n: INT = -$v * 2
        IF $t >= 10 {
            ECHO big
        }
    };
    let via_parse = oxdock_core::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $t: INT = $total + INT($size_str)
        LET $ok: BOOL = INSPECT($p) == INSPECT($p)
        LET $n: INT = -$v * 2
        IF $t >= 10 {
        ECHO big
        }
    "#})
    .unwrap();
    assert_eq!(via_macro, via_parse);
}

#[test]
fn macro_leading_dot_float_matches_parsed_runtime() {
    // `.5` through the `rustc` token stream stages exactly like the
    // string frontend: the macro path never sees a float token here,
    // only `.` plus `5`, so both frontends must reassemble `0.5`.
    let via_macro = oxdock! {
        LET $i: FLOAT = 5
        $i = $i * .5
        LET $n: FLOAT = -.5
        WRITE ratio.txt "{{ $i }}|{{ $n }}"
    };
    let via_parse = oxdock_core::parse_script(indoc! {r#"
        LET $i: FLOAT = 5
        $i = $i * .5
        LET $n: FLOAT = -.5
        WRITE ratio.txt "{{ $i }}|{{ $n }}"
    "#})
    .unwrap();
    assert_eq!(via_macro, via_parse);

    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &via_macro);
    assert_eq!(read_file(&root, "ratio.txt"), "2.5|-0.5");
}

#[test]
fn macro_and_parse_execute_identically() {
    // Dual-path runtime parity: the same script through `oxdock!`
    // expansion and through `parse_script` must produce identical files.
    let via_macro = oxdock! {
        LET $a: INT = 6
        LET $b: INT = 7
        LET $total: INT = $a * ($b + 1) - 10 / 2
        LET $ratio: FLOAT = $total + 0.5
        WRITE out.txt "{{ $total }}|{{ $ratio }}"
    };
    let via_parse = oxdock_core::parse_script(indoc! {r#"
        LET $a: INT = 6
        LET $b: INT = 7
        LET $total: INT = $a * ($b + 1) - 10 / 2
        LET $ratio: FLOAT = $total + 0.5
        WRITE out.txt "{{ $total }}|{{ $ratio }}"
    "#})
    .unwrap();

    let temp_macro = GuardedPath::tempdir().unwrap();
    let root_macro = temp_macro.as_guarded_path().clone();
    run_steps_without_snapshot(&root_macro, &via_macro);

    let temp_parse = GuardedPath::tempdir().unwrap();
    let root_parse = temp_parse.as_guarded_path().clone();
    run_steps_without_snapshot(&root_parse, &via_parse);

    // 6 * 8 - 5 = 43; 43 + 0.5 = 43.5.
    assert_eq!(read_file(&root_macro, "out.txt"), "43|43.5");
    assert_eq!(
        read_file(&root_macro, "out.txt"),
        read_file(&root_parse, "out.txt")
    );
}
