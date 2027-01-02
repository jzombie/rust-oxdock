//! Real-macro corpus: every case here invokes the actual `oxdock!`
//! proc macro (real rustc token streams, real spans), never a
//! hand-parsed `TokenStream`. Scripts self-assert inside the DSL where
//! possible, so a passing test means expansion, lowering, and runtime
//! all agreed; file-effect cases assert bytes on disk.

use oxdock_core::{ExecIo, SCRIPT_MODULE_NAME, run_steps_with_context_result_with_io};
use oxdock_fs::{GuardedPath, PathResolver};
use oxdock_logic_tests::mock_remote::MockRemoteRunner;
use oxdock_macros::oxdock;
use std::io::Cursor;
use std::sync::{Arc, Mutex};

fn run_steps_without_snapshot(root: &GuardedPath, steps: &[oxdock_parser::Step]) {
    run_steps_with_context_result_with_io(root, root, steps, ExecIo::new()).unwrap();
}

fn read_file(root: &GuardedPath, name: &str) -> String {
    let resolver = PathResolver::new(root.root(), root.root()).unwrap();
    resolver.read_to_string(&root.join(name).unwrap()).unwrap()
}

/// Macro-first guarantee: steps produced by the real `oxdock!` macro
/// must render to strings that reparse identically. The string form is
/// derived from the macro product here, never the primary input.
/// Comparison is content-exact: quoting flags are parse provenance
/// (Display defensively quotes values like `six.txt`, flipping the
/// flag on reparse), so they compare separately in
/// `macro_emitted_quoting_flags_survive` below, not here. The whole
/// script reparses at once so cross-step context (FUNC definitions for
/// later calls) survives the round trip.
fn assert_macro_string_roundtrip(steps: &[oxdock_parser::Step]) {
    let text = steps
        .iter()
        .map(|step| step.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    // SCRIPT-opaque table: the macro resolves bare calls to `SCRIPT::`
    // at expansion, so the reparse admits the qualifier the same way.
    let mut table = oxdock_core::std_module_table();
    table.modules.insert(SCRIPT_MODULE_NAME.to_string(), None);
    let reparsed = oxdock_core::parse_script_with_modules(&text, table)
        .expect("macro output must reparse as string");
    assert_eq!(
        reparsed.len(),
        steps.len(),
        "macro script split on reparse: {text}"
    );
    for (index, (got, want)) in reparsed.iter().zip(steps.iter()).enumerate() {
        assert!(
            kind_covered(&got.kind),
            "reparsed kind must be classified: {text}"
        );
        assert!(
            step_content_eq(got, want),
            "step {index} differs after reparse: {text}"
        );
    }
}

#[test]
fn macro_emitted_quoting_flags_survive() {
    // Emitter fidelity, directly on the macro product: source quoting
    // must survive expansion (dropping it changes runtime typing: an
    // unquoted `200` in ASSERT position converts to INT).
    let steps = oxdock! {
        ASSERT_EQ $x "200"
        ECHO bare
    };
    match &steps[0].kind {
        oxdock_parser::StepKind::AssertEq {
            expected: Some(arg),
            ..
        } => {
            assert_eq!(arg, &oxdock_parser::Arg::String("200".to_string(), true));
        }
        other => panic!("expected AssertEq, got {:?}", other),
    }
    match &steps[1].kind {
        oxdock_parser::StepKind::Echo(arg) => {
            assert_eq!(arg, &oxdock_parser::Arg::String("bare".to_string(), false));
        }
        other => panic!("expected Echo, got {:?}", other),
    }
}

#[test]
fn macro_echo_stderr_emits_against_reexported_parser() {
    // Emission fidelity for the stderr twin: the macro product must
    // carry the EchoStderr variant, and render back to a script that
    // reparses identically.
    let steps: Vec<oxdock_parser::Step> = oxdock! {
        ECHO_STDERR "warn-line"
    };
    match &steps[0].kind {
        oxdock_parser::StepKind::EchoStderr(arg) => {
            assert_eq!(
                arg,
                &oxdock_parser::Arg::String("warn-line".to_string(), true)
            );
        }
        other => panic!("expected EchoStderr, got {other:?}"),
    }
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_append_line_emits_against_reexported_parser() {
    // Emission fidelity for the line-append twin: the macro product
    // must carry the AppendLine variant, and render back to a script
    // that reparses identically (a missing Command::parse arm glued it
    // onto the previous step, found by multistep fuzz as APPEND_LINE
    // after SLEEP).
    let steps: Vec<oxdock_parser::Step> = oxdock! {
        SLEEP 2m
        APPEND_LINE "a" "b"
    };
    match &steps[1].kind {
        oxdock_parser::StepKind::AppendLine { path, contents } => {
            assert_eq!(path, &oxdock_parser::Arg::String("a".to_string(), true));
            assert_eq!(contents, &oxdock_parser::Arg::String("b".to_string(), true));
        }
        other => panic!("expected AppendLine, got {other:?}"),
    }
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_assert_ne_emits_against_reexported_parser() {
    // Emission fidelity for the inequality twin: the macro product must
    // carry the NE variant with the quoted literal intact, and render
    // back to a script that reparses identically.
    let steps: Vec<oxdock_parser::Step> = oxdock! {
        ASSERT_NE $x "200"
    };
    match &steps[0].kind {
        oxdock_parser::StepKind::AssertNe {
            hash,
            actual,
            expected,
        } => {
            assert!(hash.is_none());
            assert!(
                matches!(actual, oxdock_parser::AssertTarget::Value(_)),
                "unexpected actual: {actual:?}"
            );
            assert_eq!(
                expected,
                &Some(oxdock_parser::Arg::String("200".to_string(), true))
            );
        }
        other => panic!("expected AssertNe, got {:?}", other),
    }
    assert_macro_string_roundtrip(&steps);
}

fn arg_content_eq(a: &oxdock_parser::Arg, b: &oxdock_parser::Arg) -> bool {
    use oxdock_parser::Arg;
    match (a, b) {
        (Arg::String(x, _), Arg::String(y, _)) => x == y,
        (Arg::Expr(x), Arg::Expr(y)) => x == y,
        (Arg::Parts(x), Arg::Parts(y)) => {
            x.len() == y.len()
                && x.iter().zip(y.iter()).all(|(p, q)| match (p, q) {
                    (oxdock_parser::ArgPart::Text(s, _), oxdock_parser::ArgPart::Text(t, _)) => {
                        s == t
                    }
                    (oxdock_parser::ArgPart::Expr(s), oxdock_parser::ArgPart::Expr(t)) => s == t,
                    _ => false,
                })
        }
        _ => false,
    }
}

fn opt_arg_eq(a: &Option<oxdock_parser::Arg>, b: &Option<oxdock_parser::Arg>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => arg_content_eq(x, y),
        _ => false,
    }
}

fn target_eq(a: &oxdock_parser::AssertTarget, b: &oxdock_parser::AssertTarget) -> bool {
    use oxdock_parser::AssertTarget;
    match (a, b) {
        (AssertTarget::Value(x), AssertTarget::Value(y)) => arg_content_eq(x, y),
        _ => a == b,
    }
}

fn steps_content_eq(a: &[oxdock_parser::Step], b: &[oxdock_parser::Step]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| step_content_eq(x, y))
}

#[test]
fn macro_block_dedent_self_asserts() {
    let steps = oxdock! {
        LET $prompt: STRING = """
            SELECT *
            FROM users
            """
        ASSERT_EQ $prompt "SELECT *\nFROM users"
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_block_variants_self_assert() {
    let steps = oxdock! {
        LET $inline: STRING = """hello
            world
            """
        ASSERT_EQ $inline "hello\nworld"
        LET $empty: STRING = """"""
        ASSERT_EQ $empty ""
        LET $escaped: STRING = """
            code \"\"\" here
            """
        ASSERT_EQ $escaped "code \"\"\" here"
        LET $blank: STRING = """
            outer

            tail
            """
        ASSERT_EQ $blank "outer\n\ntail"
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_block_interpolation_self_asserts() {
    let steps = oxdock! {
        LET $table: STRING = "users"
        LET $query: STRING = """
            SELECT * FROM {{ $table }}
            WHERE active
            """
        ASSERT_EQ $query "SELECT * FROM users\nWHERE active"
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_let_scalars_and_collections_write_file() {
    let steps = oxdock! {
        LET $name: STRING = "ada"
        LET $n: INT = 42
        LET $pi: FLOAT = 3.5
        LET $flag: BOOL = true
        LET $items: LIST<STRING> = ["a", "b"]
        WRITE scalars.txt "{{ $name }}|{{ $n }}|{{ $pi }}|{{ $flag }}|{{ $items.0 }}{{ $items.1 }}"
    };
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &steps);
    assert_macro_string_roundtrip(&steps);
    assert_eq!(read_file(&root, "scalars.txt"), "ada|42|3.5|true|ab");
}

#[test]
fn macro_if_else_for_control_flow() {
    let steps = oxdock! {
        LET $total: INT = 0
        FOR $i: INT IN [1, 2, 3] {
            $total = $total + $i
        }
        ASSERT_EQ $total 6
        IF $total == 6 {
            WRITE six.txt yes
        } ELSE {
            WRITE six.txt no
        }
    };
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &steps);
    assert_macro_string_roundtrip(&steps);
    assert_eq!(read_file(&root, "six.txt"), "yes");
}

#[test]
fn macro_guarded_write_only_runs_when_set() {
    let steps = oxdock! {
        INHERIT_ENV [OXDOCK_CORPUS_FLAG]
        [env:OXDOCK_CORPUS_FLAG] WRITE corpus-gated.txt ran
    };
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let mut io = ExecIo::new();
    io.insert_inherit_env("OXDOCK_CORPUS_FLAG", "1");
    run_steps_with_context_result_with_io(&root, &root, &steps, io).unwrap();
    assert_macro_string_roundtrip(&steps);
    assert_eq!(read_file(&root, "corpus-gated.txt"), "ran");
}

#[test]
fn macro_env_block_value_round_trips() {
    let steps = oxdock! {
        ENV GREETING = """
            hi there
            """
        WRITE env.txt "{{ env:GREETING }}"
    };
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &steps);
    assert_macro_string_roundtrip(&steps);
    assert_eq!(read_file(&root, "env.txt"), "hi there");
}

#[test]
fn macro_assert_block_expected() {
    let steps = oxdock! {
        LET $got: STRING = "line one\nline two"
        ASSERT_EQ $got """
            line one
            line two
            """
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_while_break_continue() {
    let steps = oxdock! {
        LET $i: INT = 0
        WHILE $i < 10 {
            $i = $i + 1
            IF $i == 2 {
                CONTINUE
            }
            IF $i == 5 {
                BREAK
            }
        }
        ASSERT_EQ $i 5
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_func_call_return() {
    let steps = oxdock! {
        FUNC ADD($a: INT, $b: INT): INT {
            RETURN $a + $b
        }
        LET $s: INT = ADD(1, 2)
        ASSERT_EQ $s 3
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_map_and_keypath() {
    let steps = oxdock! {
        LET $m: MAP<name: STRING, city: STRING> = {name: "ada", city: "london"}
        ASSERT_EQ $m.name "ada"
        ASSERT_EQ $m.city "london"
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_bool_logic_and_comparison() {
    let steps = oxdock! {
        LET $ok: BOOL = true && !false
        ASSERT_EQ $ok true
        IF 2 + 3 == 5 {
            WRITE five.txt yes
        }
    };
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &steps);
    assert_macro_string_roundtrip(&steps);
    assert_eq!(read_file(&root, "five.txt"), "yes");
}

#[test]
fn macro_timeout_runs_fast_command() {
    let steps = oxdock! {
        TIMEOUT 30s ECHO quick
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_async_await_task() {
    let steps = oxdock! {
        LET $t: HANDLE<VOID> = ASYNC ECHO background
        AWAIT $t
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_with_io_pipe_round_trip() {
    let steps = oxdock! {
        LET $p: PIPE
        WITH_IO [stdout=$p] ECHO piped
        WITH_IO [stdin=$p] READ_LINE $line
        ASSERT_EQ $line "piped"
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_isolated_runs_quietly() {
    let steps = oxdock! {
        ISOLATED {
            WRITE iso.txt yes
        }
    };
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &steps);
    assert_macro_string_roundtrip(&steps);
    assert_eq!(read_file(&root, "iso.txt"), "yes");
}

#[test]
fn macro_type_alias_and_list_append() {
    let steps = oxdock! {
        TYPE PERSON = MAP<name: STRING>
        LET $p: PERSON = {name: "ada"}
        ASSERT_EQ $p.name "ada"
        LET $l: LIST<STRING> = ["a"]
        LIST_APPEND $l "b"
        ASSERT_EQ $l.1 "b"
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_prompt_binds_default_off_terminal() {
    let steps = oxdock! {
        PROMPT $city "City?" "london"
        ASSERT_EQ $city "london"
    };
    let temp = GuardedPath::tempdir().unwrap();
    // Bind an explicit non-TTY stdin: a redirected stdin can never answer
    // an interactive prompt, so PROMPT binds the default even when the
    // ambient test process owns a terminal. Without this the test blocks
    // on read_line when run from a terminal.
    let mut io = ExecIo::new();
    io.set_stdin(Some(Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())))));
    run_steps_with_context_result_with_io(
        temp.as_guarded_path(),
        temp.as_guarded_path(),
        &steps,
        io,
    )
    .unwrap();
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_std_call_through_import() {
    let steps = oxdock! {
        IMPORT [STD]
        LET $n: INT = STD::LEN("hello")
        ASSERT_EQ $n 5
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_trailing_commas_parse_like_comma_free() {
    // The one trailing-comma rule on the real macro frontend:
    // same-line `IMPORT`/`STD::LEN` commas and multi-line
    // `INHERIT_ENV`/list commas execute exactly like comma-free.
    let steps = oxdock! {
        INHERIT_ENV [
            OXDOCK_CORPUS_FLAG,
        ]
        IMPORT [STD,]
        LET $items: LIST<STRING> = [
            "a",
            "b",
        ]
        LET $n: INT = STD::LEN("hi",)
        WRITE trailing.txt "{{ $items.0 }}{{ $items.1 }}|{{ $n }}"
    };
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &steps);
    assert_macro_string_roundtrip(&steps);
    assert_eq!(read_file(&root, "trailing.txt"), "ab|2");
}

#[test]
fn macro_dynamic_math_and_inline_block() {
    let steps = oxdock! {
        LET $a: INT = 3
        LET $b: INT = 4
        LET $sum: INT = $a + $b
        ASSERT_EQ $sum 7
        LET $both: BOOL = ($a == 3) && ($b == 4)
        ASSERT_EQ $both true
        LET $neg: BOOL = !$both
        ASSERT_EQ $neg false
        LET $greeting: STRING = { RETURN "hi" }
        ASSERT_EQ $greeting "hi"
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_inspect_and_fresh_pipe() {
    let steps = oxdock! {
        LET $x: STRING = "hi"
        LET $info: MAP<ANY> = INSPECT($x)
        ASSERT_EQ $info.type "STRING"
        LET $p: PIPE
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_isolated_inherit_env_rewrites() {
    let steps = oxdock! {
        INHERIT_ENV [OXDOCK_CORPUS_ABSENT_XYZ]
        ISOLATED {
            INHERIT_ENV [OXDOCK_CORPUS_ABSENT_XYZ]
            WRITE iso-inherit.txt yes
        }
    };
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &steps);
    assert_macro_string_roundtrip(&steps);
    assert_eq!(read_file(&root, "iso-inherit.txt"), "yes");
}

#[test]
fn macro_remote_block_runs_on_mock_transport() {
    let steps = oxdock! {
        LET $cap: PIPE
        WITH_IO [stdout=$cap] REMOTE guest {
            ECHO "guest says hi"
        }
        WITH_IO [stdin=$cap] READ_LINE $line
        ASSERT_EQ $line "guest says hi"
    };
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let mut io = ExecIo::new();
    io.set_remote_runner_for_target("guest".to_string(), Arc::new(MockRemoteRunner));
    run_steps_with_context_result_with_io(&root, &root, &steps, io).unwrap();
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_with_io_block_consumes_node() {
    let steps = oxdock! {
        LET $p: PIPE
        WITH_IO [stdout=$p] {
            ECHO blockhello
        }
        WITH_IO [stdin=$p] READ_LINE $line
        ASSERT_EQ $line "blockhello"
    };
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_steps_without_snapshot(&root, &steps);
    assert_macro_string_roundtrip(&steps);
    assert!(
        !steps
            .iter()
            .any(|s| matches!(s.kind, oxdock_parser::StepKind::WithIoBlock { .. })),
        "transient node leaked into macro product"
    );
}

#[test]
fn macro_sleep_and_exit_code() {
    let steps = oxdock! {
        SLEEP 1ms
    };
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &steps);
    assert_macro_string_roundtrip(&steps);
    let failing = oxdock! {
        EXIT 3
    };
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let io = ExecIo::new();
    assert!(
        run_steps_with_context_result_with_io(&root, &root, &failing, io).is_err(),
        "EXIT must fail the run"
    );
}

#[test]
fn macro_hash_comments_and_gapless_interpolation() {
    // Only the `#` portions are load-bearing here: `//` and `/* */`
    // never reach the macro (rustc strips them from the TokenStream
    // before expansion). `#` comments work because interpolation
    // claims only gapless `#var`: a gapped `#` rebuilds as a `# ...`
    // line, which the string grammar reads as a comment.
    let word = "hi";
    let plain = oxdock! {
        ECHO #word
        IF true {
            ECHO #word
        }
    };
    let commented = oxdock! {
        // leading line comment
        # leading hash comment
        ECHO #word // trailing line comment
        # hash comment between steps
        /* block comment between steps */
        IF true {
            // comment inside a block
            # hash comment inside a block
            ECHO #word
        }
        # trailing hash comment
        /* trailing
           multi-line block */
    };
    // Interpolation fired (not literal passthrough): the `#` proved
    // it works by producing a value.
    for step in plain.iter().chain(commented.iter()) {
        match &step.kind {
            oxdock_parser::StepKind::Echo(arg) => {
                assert_eq!(arg, &oxdock_parser::Arg::String("hi".to_string(), false));
            }
            oxdock_parser::StepKind::If { .. } => {}
            other => panic!("unexpected kind under comments: {other:?}"),
        }
    }
    assert_eq!(commented.len(), plain.len(), "comments must not add steps");
    for (index, (got, want)) in commented.iter().zip(plain.iter()).enumerate() {
        assert!(
            step_content_eq(got, want),
            "step {index} differs under comments"
        );
    }
    let temp = GuardedPath::tempdir().unwrap();
    run_steps_without_snapshot(temp.as_guarded_path(), &commented);
    assert_macro_string_roundtrip(&commented);
    // A comment alone parses to nothing: this invocation carries a
    // single `#` comment line and must expand to zero steps, proving
    // the `#` was read as a comment rather than interpolation (which
    // would demand a Rust variable named `some`).
    let only_comment: Vec<oxdock_parser::Step> = oxdock! {
        # some comment
    };
    assert!(
        only_comment.is_empty(),
        "comment-only macro must expand to zero steps"
    );
}

#[test]
fn macro_hash_comment_with_url_and_punctuation_stays_opaque() {
    // Rule (issue #326): `#` text is opaque to end of line.
    let word = "hi";
    let steps = oxdock! {
        # Does {things}; fast.
        FUNC GREET(): STRING {
            RETURN "hi"
        }
        IF true {
            # type the doc; see https://github.com/jzombie/rust-oxdock/issues/254
            # shapes { foo } (bar) [baz]; done
            # { foo }; bar
            // type the doc; see https://example.com/issues/254; done
            ECHO #word
        }
    };
    assert_eq!(steps.len(), 2, "comments must not add steps: {steps:?}");
    match &steps[0].kind {
        oxdock_parser::StepKind::FuncDef { docs, .. } => assert_eq!(
            docs.as_ref().map(|(_, full)| full.as_str()),
            Some("Does {things}; fast."),
            "doc punctuation must survive verbatim"
        ),
        other => panic!("expected FuncDef, got {other:?}"),
    }
    match &steps[1].kind {
        oxdock_parser::StepKind::If { then_body, .. } => {
            assert_eq!(then_body.len(), 1, "nested comments add no steps");
            match &then_body[0].kind {
                oxdock_parser::StepKind::Echo(arg) => {
                    assert_eq!(arg, &oxdock_parser::Arg::String("hi".to_string(), false));
                }
                other => panic!("expected Echo, got {other:?}"),
            }
        }
        other => panic!("expected If, got {other:?}"),
    }
    assert_macro_string_roundtrip(&steps);
    // Captured tokens after a generated comment stay live code.
    macro_rules! generated {
        ($($t:tt)*) => {
            oxdock! {
                # generated; note
                $($t)*
            }
        };
    }
    let generated_steps = generated! { ECHO #word };
    assert_eq!(
        generated_steps.len(),
        1,
        "captured step swallowed: {generated_steps:?}"
    );
    match &generated_steps[0].kind {
        oxdock_parser::StepKind::Echo(arg) => {
            assert_eq!(arg, &oxdock_parser::Arg::String("hi".to_string(), false));
        }
        other => panic!("expected Echo, got {other:?}"),
    }
    // Quoted `#` is payload: `;` splits and the block still lowers.
    let glued = oxdock! {
        ECHO "a#b"; IF true { ECHO #word }
    };
    assert_eq!(glued.len(), 2, "steps: {glued:?}");
    match &glued[0].kind {
        oxdock_parser::StepKind::Echo(arg) => assert_eq!(arg.as_str(), "a#b"),
        other => panic!("expected Echo, got {other:?}"),
    }
    assert!(
        matches!(glued[1].kind, oxdock_parser::StepKind::If { .. }),
        "block lowering lost: {glued:?}"
    );
    // Glued `#` stays payload inside nested blocks.
    let nested = oxdock! {
        IF true { RUN echo --color=#123; ECHO #word }
    };
    assert_eq!(nested.len(), 1, "steps: {nested:?}");
    match &nested[0].kind {
        oxdock_parser::StepKind::If { then_body, .. } => {
            assert_eq!(then_body.len(), 2, "then_body: {then_body:?}");
            match &then_body[0].kind {
                oxdock_parser::StepKind::Run(arg) => {
                    assert_eq!(arg.as_str(), "echo --color=#123")
                }
                other => panic!("expected Run, got {other:?}"),
            }
            match &then_body[1].kind {
                oxdock_parser::StepKind::Echo(arg) => {
                    assert_eq!(arg, &oxdock_parser::Arg::String("hi".to_string(), false));
                }
                other => panic!("expected Echo, got {other:?}"),
            }
        }
        other => panic!("expected If, got {other:?}"),
    }
}

#[test]
fn macro_func_docs_associate_per_function_including_nested() {
    // Association proof inside the real macro: distinct docs per
    // function, a blank-line orphan attaching to nothing, and a nested
    // definition staying undocumented. Docs are read back off the
    // steps themselves.
    let steps = oxdock! {
        # First does A.
        FUNC AAA(): STRING {
            RETURN "a"
        }
        # Second does B.
        # With two lines.
        FUNC BBB(): STRING {
            RETURN "b"
        }
        # Orphaned by a blank line.

        FUNC CCC(): STRING {
            RETURN "c"
        }
        IF true {
            # Looks like docs but nested.
            FUNC NESTED(): STRING {
                RETURN "n"
            }
        }
    };
    let doc_of = |want: &str| {
        steps
            .iter()
            .flat_map(|s| match &s.kind {
                oxdock_parser::StepKind::FuncDef { name, docs, .. } if name == want => {
                    Some(docs.clone())
                }
                oxdock_parser::StepKind::If { then_body, .. } => {
                    then_body.iter().find_map(|s| match &s.kind {
                        oxdock_parser::StepKind::FuncDef { name, docs, .. } if name == want => {
                            Some(docs.clone())
                        }
                        _ => None,
                    })
                }
                _ => None,
            })
            .next()
            .unwrap_or(None)
    };
    assert_eq!(
        doc_of("AAA"),
        Some(("First does A.".to_string(), "First does A.".to_string())),
        "AAA owns its docs"
    );
    assert_eq!(
        doc_of("BBB"),
        Some((
            "Second does B.".to_string(),
            "Second does B.\nWith two lines.".to_string()
        )),
        "BBB owns its two lines"
    );
    assert_eq!(doc_of("CCC"), None, "blank line orphans the docs");
    assert_eq!(doc_of("NESTED"), None, "nested defs stay undocumented");
    assert_macro_string_roundtrip(&steps);
}

#[test]
fn macro_func_doc_comment_rides_on_the_step() {
    // The demand: a `#` doc comment above a FUNC must describe the
    // function inside the DSL product itself. `docs` rides on
    // `StepKind::FuncDef` on every path (string, braced, macro),
    // stamped from the same map that feeds `func_docs`.
    let steps = oxdock! {
        # This function does something
        FUNC DO_SOMETHING(): STRING {
            RETURN "done"
        }
    };
    assert_eq!(steps.len(), 1);
    match &steps[0].kind {
        oxdock_parser::StepKind::FuncDef { docs, .. } => {
            let (summary, full) = docs.as_ref().expect("docs must ride on FuncDef");
            assert_eq!(summary, "This function does something");
            assert!(full.contains("This function does something"), "{full}");
        }
        other => panic!("expected FuncDef, got {other:?}"),
    }
    assert_macro_string_roundtrip(&steps);
}

/// Coverage gate twin to the fuzzer inventory: every `StepKind`
/// variant appears here with no wildcard, so a new variant fails
/// compilation until classified. The comparison below stays total
/// over classified pairs; unclassified pairs compare false and fail
/// loudly at runtime.
#[allow(clippy::match_same_arms)]
fn kind_covered(kind: &oxdock_parser::StepKind) -> bool {
    use oxdock_parser::StepKind;
    match kind {
        StepKind::Workdir(..)
        | StepKind::Echo(..)
        | StepKind::EchoStderr(..)
        | StepKind::Run(..)
        | StepKind::Mkdir(..)
        | StepKind::Exit(..)
        | StepKind::Env { .. }
        | StepKind::InheritEnv { .. }
        | StepKind::IsolatedInheritEnv { .. }
        | StepKind::Workspace(..)
        | StepKind::Copy { .. }
        | StepKind::CopyGit { .. }
        | StepKind::Symlink { .. }
        | StepKind::Install { .. }
        | StepKind::SetExecutable { .. }
        | StepKind::Archive { .. }
        | StepKind::Unarchive { .. }
        | StepKind::Ls(..)
        | StepKind::Read(..)
        | StepKind::ReadLine { .. }
        | StepKind::Prompt { .. }
        | StepKind::Write { .. }
        | StepKind::Append { .. }
        | StepKind::AppendLine { .. }
        | StepKind::Remove { .. }
        | StepKind::Expand { .. }
        | StepKind::AssertEq { .. }
        | StepKind::AssertNe { .. }
        | StepKind::AssertContains { .. }
        | StepKind::Sleep { .. }
        | StepKind::ListAppend { .. }
        | StepKind::Bind { .. }
        | StepKind::Set { .. }
        | StepKind::AsyncBlock { .. }
        | StepKind::Await { .. }
        | StepKind::Cancel { .. }
        | StepKind::Timeout { .. }
        | StepKind::Fail { .. }
        | StepKind::Isolated { .. }
        | StepKind::RemoteBlock { .. }
        | StepKind::RunExec { .. }
        | StepKind::FuncDef { .. }
        | StepKind::Call { .. }
        | StepKind::Return { .. }
        | StepKind::ImportFile { .. }
        | StepKind::ImportFuncs { .. }
        | StepKind::While { .. }
        | StepKind::Break
        | StepKind::Continue
        | StepKind::For { .. }
        | StepKind::If { .. }
        | StepKind::Switch { .. }
        | StepKind::WithIo { .. }
        | StepKind::WithIoBlock { .. }
        | StepKind::TypeAlias { .. } => true,
    }
}

/// Content comparison over classified pairs. Mismatched kinds compare
/// false (loud runtime failure); unclassified kinds cannot reach here
/// unnoticed because `kind_covered` above refuses to compile them.
fn step_content_eq(a: &oxdock_parser::Step, b: &oxdock_parser::Step) -> bool {
    use oxdock_parser::StepKind;
    if a.guard != b.guard {
        return false;
    }
    match (&a.kind, &b.kind) {
        (StepKind::Workdir(x), StepKind::Workdir(y))
        | (StepKind::Echo(x), StepKind::Echo(y))
        | (StepKind::EchoStderr(x), StepKind::EchoStderr(y))
        | (StepKind::Run(x), StepKind::Run(y))
        | (StepKind::Mkdir(x), StepKind::Mkdir(y))
        | (StepKind::Exit(x), StepKind::Exit(y)) => arg_content_eq(x, y),
        (StepKind::Env { key: kx, value: vx }, StepKind::Env { key: ky, value: vy }) => {
            kx == ky && arg_content_eq(vx, vy)
        }
        (StepKind::InheritEnv { keys: x }, StepKind::InheritEnv { keys: y }) => x == y,
        (StepKind::IsolatedInheritEnv { keys: x }, StepKind::IsolatedInheritEnv { keys: y }) => {
            x == y
        }
        (StepKind::Workspace(x), StepKind::Workspace(y)) => x == y,
        (
            StepKind::Copy {
                from: fx, to: tx, ..
            },
            StepKind::Copy {
                from: fy, to: ty, ..
            },
        ) => arg_content_eq(fx, fy) && arg_content_eq(tx, ty),
        (
            StepKind::CopyGit {
                rev: rx,
                from: fx,
                to: tx,
                ..
            },
            StepKind::CopyGit {
                rev: ry,
                from: fy,
                to: ty,
                ..
            },
        ) => arg_content_eq(rx, ry) && arg_content_eq(fx, fy) && arg_content_eq(tx, ty),
        (
            StepKind::Symlink {
                from: fx, to: tx, ..
            },
            StepKind::Symlink {
                from: fy, to: ty, ..
            },
        ) => arg_content_eq(fx, fy) && arg_content_eq(tx, ty),
        (StepKind::Install { from: fx, to: tx }, StepKind::Install { from: fy, to: ty }) => {
            arg_content_eq(fx, fy) && arg_content_eq(tx, ty)
        }
        (StepKind::SetExecutable { path: px }, StepKind::SetExecutable { path: py }) => {
            arg_content_eq(px, py)
        }
        (
            StepKind::Archive {
                src: sx, dst: dx, ..
            },
            StepKind::Archive {
                src: sy, dst: dy, ..
            },
        ) => arg_content_eq(sx, sy) && arg_content_eq(dx, dy),
        (
            StepKind::Unarchive {
                src: sx, dst: dx, ..
            },
            StepKind::Unarchive {
                src: sy, dst: dy, ..
            },
        ) => arg_content_eq(sx, sy) && arg_content_eq(dx, dy),
        (StepKind::Ls(x), StepKind::Ls(y)) => opt_arg_eq(x, y),
        (StepKind::Read(x), StepKind::Read(y)) => opt_arg_eq(x, y),
        (StepKind::ReadLine { var: x }, StepKind::ReadLine { var: y }) => x == y,
        (
            StepKind::Prompt {
                var: vx,
                message: mx,
                default: dx,
            },
            StepKind::Prompt {
                var: vy,
                message: my,
                default: dy,
            },
        ) => vx == vy && arg_content_eq(mx, my) && opt_arg_eq(dx, dy),
        (
            StepKind::Write {
                path: px,
                contents: cx,
            },
            StepKind::Write {
                path: py,
                contents: cy,
            },
        ) => arg_content_eq(px, py) && opt_arg_eq(cx, cy),
        (
            StepKind::Append {
                path: px,
                contents: cx,
            },
            StepKind::Append {
                path: py,
                contents: cy,
            },
        ) => arg_content_eq(px, py) && opt_arg_eq(cx, cy),
        (
            StepKind::AppendLine {
                path: px,
                contents: cx,
            },
            StepKind::AppendLine {
                path: py,
                contents: cy,
            },
        ) => arg_content_eq(px, py) && arg_content_eq(cx, cy),
        (StepKind::Remove { path: x, .. }, StepKind::Remove { path: y, .. }) => {
            arg_content_eq(x, y)
        }
        (
            StepKind::Expand {
                path: px,
                overrides: ox,
            },
            StepKind::Expand {
                path: py,
                overrides: oy,
            },
        ) => {
            opt_arg_eq(px, py)
                && ox.len() == oy.len()
                && ox
                    .iter()
                    .zip(oy.iter())
                    .all(|((kx, vx), (ky, vy))| kx == ky && arg_content_eq(vx, vy))
        }
        (
            StepKind::AssertEq {
                hash: hx,
                actual: ax,
                expected: ex,
            },
            StepKind::AssertEq {
                hash: hy,
                actual: ay,
                expected: ey,
            },
        ) => hx == hy && target_eq(ax, ay) && opt_arg_eq(ex, ey),
        (
            StepKind::AssertNe {
                hash: hx,
                actual: ax,
                expected: ex,
            },
            StepKind::AssertNe {
                hash: hy,
                actual: ay,
                expected: ey,
            },
        ) => hx == hy && target_eq(ax, ay) && opt_arg_eq(ex, ey),
        (
            StepKind::AssertContains {
                haystack: hx,
                needle: nx,
            },
            StepKind::AssertContains {
                haystack: hy,
                needle: ny,
            },
        ) => target_eq(hx, hy) && arg_content_eq(nx, ny),
        (StepKind::Sleep { duration: x }, StepKind::Sleep { duration: y }) => arg_content_eq(x, y),
        (
            StepKind::ListAppend { list: lx, item: ix },
            StepKind::ListAppend { list: ly, item: iy },
        ) => lx == ly && arg_content_eq(ix, iy),
        (
            StepKind::Bind {
                var: vx,
                decl_type: tx,
                is_const: ix,
                rhs: oxdock_parser::BindRhs::Expr(ex),
            },
            StepKind::Bind {
                var: vy,
                decl_type: ty,
                is_const: iy,
                rhs: oxdock_parser::BindRhs::Expr(ey),
            },
        ) => vx == vy && tx == ty && ex == ey && ix == iy,
        (StepKind::Set { var: vx, expr: ex }, StepKind::Set { var: vy, expr: ey }) => {
            vx == vy && ex == ey
        }
        (
            StepKind::Bind {
                var: vx,
                decl_type: tx,
                is_const: ix,
                rhs: oxdock_parser::BindRhs::Capture(cx),
            },
            StepKind::Bind {
                var: vy,
                decl_type: ty,
                is_const: iy,
                rhs: oxdock_parser::BindRhs::Capture(cy),
            },
        ) => vx == vy && tx == ty && ix == iy && step_content_eq(&step_shell(cx), &step_shell(cy)),
        (
            StepKind::Bind {
                var: ox,
                decl_type: tx,
                is_const: cx,
                rhs: oxdock_parser::BindRhs::Await { task_var: vx },
            },
            StepKind::Bind {
                var: oy,
                decl_type: ty,
                is_const: cy,
                rhs: oxdock_parser::BindRhs::Await { task_var: vy },
            },
        ) => ox == oy && tx == ty && vx == vy && cx == cy,
        (StepKind::AsyncBlock { body: x }, StepKind::AsyncBlock { body: y }) => {
            steps_content_eq(x, y)
        }
        (
            StepKind::Bind {
                var: vx,
                decl_type: tx,
                is_const: ix,
                rhs: oxdock_parser::BindRhs::Async(bx),
            },
            StepKind::Bind {
                var: vy,
                decl_type: ty,
                is_const: iy,
                rhs: oxdock_parser::BindRhs::Async(by),
            },
        ) => vx == vy && tx == ty && ix == iy && steps_content_eq(bx, by),
        (StepKind::Await { var: x }, StepKind::Await { var: y }) => x == y,
        (StepKind::Cancel { var: x }, StepKind::Cancel { var: y }) => x == y,
        (
            StepKind::Timeout {
                duration: dx,
                body: bx,
            },
            StepKind::Timeout {
                duration: dy,
                body: by,
            },
        ) => arg_content_eq(dx, dy) && steps_content_eq(bx, by),
        (
            StepKind::Fail {
                code: cx,
                message: mx,
                body: bx,
            },
            StepKind::Fail {
                code: cy,
                message: my,
                body: by,
            },
        ) => opt_arg_eq(cx, cy) && opt_arg_eq(mx, my) && steps_content_eq(bx, by),
        (StepKind::Isolated { body: x }, StepKind::Isolated { body: y }) => steps_content_eq(x, y),
        (
            StepKind::RemoteBlock {
                target: tx,
                vars: vx,
                env: ex,
                body: bx,
            },
            StepKind::RemoteBlock {
                target: ty,
                vars: vy,
                env: ey,
                body: by,
            },
        ) => tx == ty && vx == vy && ex == ey && steps_content_eq(bx, by),
        (StepKind::RunExec { argv: x }, StepKind::RunExec { argv: y }) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(a, b)| arg_content_eq(a, b))
        }
        (
            StepKind::FuncDef {
                name: nx,
                params: px,
                return_type: rx,
                is_async: ax,
                body: bx,
                docs: dx,
            },
            StepKind::FuncDef {
                name: ny,
                params: py,
                return_type: ry,
                is_async: ay,
                body: by,
                docs: dy,
            },
        ) => nx == ny && px == py && rx == ry && ax == ay && dx == dy && steps_content_eq(bx, by),
        (StepKind::Call { name: nx, args: ax }, StepKind::Call { name: ny, args: ay }) => {
            nx == ny && ax == ay
        }
        (
            StepKind::Return {
                expr: x,
                is_bare: bx,
            },
            StepKind::Return {
                expr: y,
                is_bare: by,
            },
        ) => x == y && bx == by,
        (
            StepKind::ImportFile {
                path: px,
                alias: ax,
            },
            StepKind::ImportFile {
                path: py,
                alias: ay,
            },
        ) => px == py && ax == ay,
        (
            StepKind::ImportFuncs {
                path: px,
                alias: ax,
                func_names: nx,
                ..
            },
            StepKind::ImportFuncs {
                path: py,
                alias: ay,
                func_names: ny,
                ..
            },
        ) => px == py && ax == ay && nx == ny,
        (StepKind::While { cond: cx, body: bx }, StepKind::While { cond: cy, body: by }) => {
            cx == cy && steps_content_eq(bx, by)
        }
        (StepKind::Break, StepKind::Break) => true,
        (StepKind::Continue, StepKind::Continue) => true,
        (
            StepKind::For {
                key_var: kx,
                key_type: tx,
                var: vx,
                var_type: wx,
                in_expr: ix,
                body: bx,
            },
            StepKind::For {
                key_var: ky,
                key_type: ty,
                var: vy,
                var_type: wy,
                in_expr: iy,
                body: by,
            },
        ) => kx == ky && tx == ty && vx == vy && wx == wy && ix == iy && steps_content_eq(bx, by),
        (
            StepKind::If {
                cond: cx,
                then_body: tx,
                else_ifs: ex,
                else_body: bx,
            },
            StepKind::If {
                cond: cy,
                then_body: ty,
                else_ifs: ey,
                else_body: by,
            },
        ) => {
            cx == cy
                && steps_content_eq(tx, ty)
                && ex.len() == ey.len()
                && ex
                    .iter()
                    .zip(ey.iter())
                    .all(|((c1, b1), (c2, b2))| c1 == c2 && steps_content_eq(b1, b2))
                && match (bx, by) {
                    (None, None) => true,
                    (Some(x), Some(y)) => steps_content_eq(x, y),
                    _ => false,
                }
        }
        (
            StepKind::Switch {
                discriminant: dx,
                cases: cx,
                default_body: bx,
            },
            StepKind::Switch {
                discriminant: dy,
                cases: cy,
                default_body: by,
            },
        ) => {
            dx == dy
                && cx.len() == cy.len()
                && cx
                    .iter()
                    .zip(cy.iter())
                    .all(|((v1, b1), (v2, b2))| v1 == v2 && steps_content_eq(b1, b2))
                && match (bx, by) {
                    (None, None) => true,
                    (Some(x), Some(y)) => steps_content_eq(x, y),
                    _ => false,
                }
        }
        (
            StepKind::WithIo {
                bindings: bx,
                cmd: cx,
            },
            StepKind::WithIo {
                bindings: by,
                cmd: cy,
            },
        ) => bx == by && step_content_eq(&step_shell(cx), &step_shell(cy)),
        (StepKind::WithIoBlock { bindings: bx }, StepKind::WithIoBlock { bindings: by }) => {
            bx == by
        }
        (
            StepKind::TypeAlias {
                name: nx,
                target: tx,
            },
            StepKind::TypeAlias {
                name: ny,
                target: ty,
            },
        ) => nx == ny && tx == ty,
        _ => false,
    }
}

/// Wrap a boxed step kind in a shell step for content comparison.
fn step_shell(kind: &oxdock_parser::StepKind) -> oxdock_parser::Step {
    oxdock_parser::Step {
        guard: None,
        kind: kind.clone(),
        scope: oxdock_parser::ScopeMarkers::NONE,
        line: 0,
        col: 0,
    }
}

#[test]
fn macro_triple_block_bare_runs_render_verbatim() {
    // Bare runs between inner quotes shred into digit and ident
    // tokens in a real `rustc` stream. The macro rebuild must keep
    // them verbatim: no invented padding around `14` or `auto`,
    // exactly as the CLI string path renders the same block.
    let steps: Vec<oxdock_parser::Step> = oxdock! {
        ECHO """<svg width="14" height="auto"></svg>"""
    };
    match &steps[0].kind {
        oxdock_parser::StepKind::Echo(arg) => {
            assert_eq!(
                arg,
                &oxdock_parser::Arg::String(
                    "<svg width=\"14\" height=\"auto\"></svg>".to_string(),
                    true
                )
            );
        }
        other => panic!("expected Echo, got {:?}", other),
    }
}

#[test]
fn macro_odd_quote_blocks_split_at_consumed_boundary() {
    // Each block carries an odd inner-quote count, so `rustc` pairs
    // the first block's third closing quote with the second block's
    // first opening quote into one spanning literal. The rebuild
    // splits at the consumed boundary: both blocks and the second
    // `ECHO` stay exact, with no padding around `5` or `14`.
    let steps: Vec<oxdock_parser::Step> = oxdock! {
        ECHO """3" 4"""
        ECHO """5" pipe width="14" ok"""
    };
    assert_eq!(steps.len(), 2, "got: {steps:?}");
    for (step, want) in [&steps[0], &steps[1]]
        .into_iter()
        .zip(["3\" 4", "5\" pipe width=\"14\" ok"])
    {
        match &step.kind {
            oxdock_parser::StepKind::Echo(arg) => {
                assert_eq!(arg.as_str(), want);
            }
            other => panic!("expected Echo, got {:?}", other),
        }
    }
}

#[test]
fn macro_group_straddled_blocks_render_verbatim() {
    // The `(` in the first block and the `)` in the second pair
    // into one `rustc` group token carrying both block boundaries.
    // Its verbatim spelling keeps both payloads exact.
    let steps: Vec<oxdock_parser::Step> = oxdock! {
        ECHO """open "(" """
        ECHO """ ")" width="14" """
    };
    assert_eq!(steps.len(), 2, "got: {steps:?}");
    for (step, want) in [&steps[0], &steps[1]]
        .into_iter()
        .zip(["open \"(\" ", " \")\" width=\"14\" "])
    {
        match &step.kind {
            oxdock_parser::StepKind::Echo(arg) => {
                assert_eq!(arg.as_str(), want);
            }
            other => panic!("expected Echo, got {:?}", other),
        }
    }
}

#[test]
fn macro_glued_prefix_block_renders_verbatim() {
    // A glued prefix ahead of `"""` (here `--svg=`) hides nothing:
    // the block still opens and its digit run stays unpadded.
    let steps: Vec<oxdock_parser::Step> = oxdock! {
        ECHO --svg="""<svg width="14"></svg>"""
    };
    match &steps[0].kind {
        oxdock_parser::StepKind::Echo(arg) => {
            assert!(
                arg.as_str().contains("width=\"14\""),
                "digit run padded in glued arg: {}",
                arg.as_str()
            );
            assert!(
                !arg.as_str().contains("\" 14 \""),
                "digit run padded in glued arg: {}",
                arg.as_str()
            );
        }
        other => panic!("expected Echo, got {:?}", other),
    }
    let expected = oxdock_parser::parse_script(
        "ECHO --svg=\"\"\"<svg width=\"14\"></svg>\"\"\"",
        oxdock_parser::lower_command,
    )
    .expect("string parse");
    assert!(
        step_content_eq(&steps[0], &expected[0]),
        "glued macro arg differs from string path: {:?} vs {:?}",
        steps[0].kind,
        expected[0].kind
    );
}

#[test]
fn macro_interleaved_string_between_odd_quote_blocks() {
    // A normal quoted string between two odd-inner-quote blocks:
    // `rustc` pairs each block boundary with a quote of `"hello"`,
    // leaving a dangling quote around the bare `hello` ident. Raw
    // collection must stay active across that open quote (not only
    // across open blocks) or the middle string is lost and the
    // third block seizes up with invented padding. The first block
    // uses a digit segment: an ident glued to a quote is a `rustc`
    // prefixed-literal lex error in a real `.rs` file (the `bolt`
    // form is covered by the fallback-fed unit tests).
    let steps: Vec<oxdock_parser::Step> = oxdock! {
        ECHO """3" 4"""
        ECHO "hello"
        ECHO """5" ok"""
    };
    assert_eq!(steps.len(), 3, "got: {steps:?}");
    for (step, want) in [&steps[0], &steps[1], &steps[2]]
        .into_iter()
        .zip(["3\" 4", "hello", "5\" ok"])
    {
        match &step.kind {
            oxdock_parser::StepKind::Echo(arg) => {
                assert_eq!(arg.as_str(), want);
            }
            other => panic!("expected Echo, got {:?}", other),
        }
    }
}

#[test]
fn macro_multiline_bare_run_keeps_indentation() {
    // A bare run wrapped onto a continued line keeps that line's
    // leading indentation: dedent strips only the closing
    // delimiter's baseline, never the run's own indent.
    let steps: Vec<oxdock_parser::Step> = oxdock! {
        ECHO """
            <svg viewBox="0 0
                100 100"></svg>
            """
    };
    match &steps[0].kind {
        oxdock_parser::StepKind::Echo(arg) => {
            assert_eq!(arg.as_str(), "<svg viewBox=\"0 0\n    100 100\"></svg>");
        }
        other => panic!("expected Echo, got {:?}", other),
    }
}
