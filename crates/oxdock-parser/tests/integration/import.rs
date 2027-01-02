use std::collections::{HashMap, HashSet};

use crate::common::mock_lower;

use indoc::indoc;
use oxdock_parser::{
    Expr, ModuleFuncs, ModuleTable, STD_MODULE_NAME, StepKind, parse_script_with_modules,
};

/// Fictional modules exercising resolution logic: `ALPHA` (several
/// functions), `BETA` (overlapping `GLOB`), and opaque `OPAQ` (membership
/// unknown, the compile-time `modules:` prefix shape). Names are arbitrary;
/// real builtin membership lives in `oxdock-core` and is covered by its
/// `reference_examples` test, so nothing here can drift from it.
fn table() -> ModuleTable {
    let std_functions: HashSet<String> = ["GLOB", "LOAD_JSON", "INT"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let docs_functions: HashSet<String> = ["SYNC", "GLOB"].iter().map(|s| s.to_string()).collect();
    ModuleTable {
        modules: HashMap::from([
            (
                "ALPHA".to_string(),
                Some(ModuleFuncs {
                    func_names: std_functions,
                }),
            ),
            (
                "BETA".to_string(),
                Some(ModuleFuncs {
                    func_names: docs_functions,
                }),
            ),
            ("OPAQ".to_string(), None),
        ]),
    }
}

fn parse(script: &str) -> Result<Vec<oxdock_parser::Step>, oxdock_parser::ParseError> {
    parse_script_with_modules(script, mock_lower, HashSet::new(), table())
}

/// Meaningful steps minus modules-only self-import markers: `IMPORT
/// [MOD]` records `MOD -> host MOD` for import-scoped type gating,
/// so tests about calls and files skip the directive steps. Tests
/// about mixed module/file imports pin the markers explicitly.
fn meaningful(steps: Vec<oxdock_parser::Step>) -> Vec<oxdock_parser::Step> {
    crate::common::strip_self_import_markers(steps)
}

fn call_name(steps: &[oxdock_parser::Step], idx: usize) -> String {
    match &steps[idx].kind {
        StepKind::Call { name, .. } => name.clone(),
        other => panic!("expected Call, got {other:?}"),
    }
}

#[test]
fn import_brings_bare_calls_into_scope() {
    let steps = meaningful(
        parse(indoc! {r#"
        IMPORT [ALPHA]
        GLOB("*.txt")
    "#})
        .expect("import parses"),
    );
    // Modules-only IMPORT records one self-import marker; the call is
    // the one meaningful step.
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(call_name(&steps, 0), "ALPHA::GLOB");
}

#[test]
fn import_bare_module_form_works() {
    let steps = meaningful(
        parse(indoc! {r#"
        IMPORT ALPHA
        GLOB("*.txt")
    "#})
        .expect("bare import parses"),
    );
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(call_name(&steps, 0), "ALPHA::GLOB");
}

#[test]
fn import_accepts_trailing_comma_same_line_and_multi_line() {
    // The shared trailing-comma rule: the module imports exactly
    // like the comma-free spelling, so bare calls resolve.
    for script in [
        indoc! {r#"
            IMPORT [ALPHA,]
            GLOB("*.txt")"#},
        indoc! {r#"
            IMPORT [
            ALPHA,
            ]
            GLOB("*.txt")"#},
    ] {
        let steps = meaningful(parse(script).expect("trailing-comma import parses"));
        assert_eq!(steps.len(), 1, "{steps:?}");
        assert_eq!(call_name(&steps, 0), "ALPHA::GLOB");
    }
}

#[test]
fn import_in_let_rhs_resolves() {
    let steps = meaningful(
        parse(indoc! {r#"
        IMPORT [ALPHA]
        LET $files: LIST = GLOB("*.txt")
    "#})
        .expect("import parses"),
    );
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::Bind {
        rhs: oxdock_parser::BindRhs::Expr(expr),
        ..
    } = &steps[0].kind
    else {
        panic!("expected Assign, got {:?}", steps[0].kind);
    };
    assert!(
        matches!(expr, Expr::Call { name, .. } if name == "ALPHA::GLOB"),
        "{expr:?}"
    );
}

#[test]
fn qualified_call_checks_membership() {
    let steps = parse("ALPHA::GLOB(\"*.txt\")\n").expect("qualified parses");
    assert_eq!(call_name(&steps, 0), "ALPHA::GLOB");
    let err = parse("ALPHA::NOPE(\"*.txt\")\n").expect_err("missing function must fail");
    assert!(
        err.to_string().contains("unknown function `ALPHA::NOPE`"),
        "{err}"
    );
    let err = parse("NOPE::GLOB(\"*.txt\")\n").expect_err("unknown module must fail");
    assert!(err.to_string().contains("unknown module `NOPE`"), "{err}");
}

#[test]
fn unimported_bare_call_suggests_import() {
    // LOAD_JSON lives in ALPHA alone, so the suggestion names one module.
    let err = parse("LOAD_JSON(\"a.json\")\n").expect_err("unimported call must fail");
    let text = err.to_string();
    assert!(text.contains("unknown function `LOAD_JSON`"), "{text}");
    assert!(text.contains("IMPORT [ALPHA]"), "{text}");
}

#[test]
fn unknown_bare_call_has_no_suggestion() {
    let err = parse("FROBNICATE(\"x\")\n").expect_err("unknown call must fail");
    let text = err.to_string();
    assert!(text.contains("unknown function `FROBNICATE`"), "{text}");
    assert!(!text.contains("IMPORT"), "{text}");
}

#[test]
fn ambiguous_bare_call_across_modules_fails() {
    // Both ALPHA and BETA export GLOB: importing both leaves bare GLOB
    // ambiguous instead of shadowing silently.
    let err = parse(indoc! {r#"
        IMPORT [ALPHA, BETA]
        GLOB("*.txt")
    "#})
    .expect_err("ambiguous must fail");
    let text = err.to_string();
    assert!(text.contains("ambiguous function `GLOB`"), "{text}");
    assert!(text.contains("ALPHA::GLOB"), "{text}");
}

#[test]
fn import_reverts_on_block_exit() {
    let err = parse(indoc! {r#"
        [bool:true] {
        IMPORT [ALPHA]
        WRITE a.txt x
        }
        GLOB("*.txt")
    "#})
    .expect_err("call after block must fail");
    assert!(err.to_string().contains("unknown function `GLOB`"), "{err}");
}

#[test]
fn import_inside_block_applies_within() {
    let steps = meaningful(
        parse(indoc! {r#"
        [bool:true] {
        IMPORT [ALPHA]
        GLOB("*.txt")
        }
    "#})
        .expect("block import parses"),
    );
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(call_name(&steps, 0), "ALPHA::GLOB");
}

#[test]
fn script_definitions_win_over_opaque_imports() {
    // Opaque membership is unknown, so a SCRIPT definition deterministically
    // wins: no ambiguity to report. (Known-module names stay reserved, see
    // func_shadow_native and func_cannot_shadow_module_function.)
    let steps = meaningful(
        parse(indoc! {r#"
        FUNC FOO($p: STRING): STRING {
        RETURN $p
        }
        IMPORT [OPAQ]
        FOO("x")
    "#})
        .expect("script def parses"),
    );
    assert_eq!(call_name(&steps, 1), "SCRIPT::FOO");
}

#[test]
fn func_cannot_shadow_module_function() {
    let err = parse(indoc! {r#"
        IMPORT [ALPHA]
        FUNC GLOB($p: STRING): STRING {
        RETURN $p
        }
    "#})
    .expect_err("shadow must fail");
    assert!(
        err.to_string()
            .contains("cannot shadow reserved function `GLOB`"),
        "{err}"
    );
}

#[test]
fn import_bracket_list_with_comments_fails_with_full_error() {
    // Same shared rule as EXPORT: comments inside the brackets miss
    // the list shape and fail with the one keyed diagnostic naming
    // the comment, not the generic statement error.
    let expected = "IMPORT lists do not allow comments inside the brackets: move the comment above the statement\n  --> line 2, col 5-21\n  2 |     # leading comment\n    |     ^^^^^^^^^^^^^^^^^";
    let err = parse(indoc! {r#"
        IMPORT [
            # leading comment
            ALPHA,
        ]
        GLOB("*.txt")
    "#})
    .expect_err("commented import must fail");
    assert_eq!(err.to_string(), expected, "entire error differs");
    assert_eq!(
        err.key(),
        Some("dsl.spelling.bracket_list_comment"),
        "commented import carries the shared key"
    );
}

#[test]
fn export_multiline_list_with_comments_fails_with_full_error() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    // Baseline: a multi-line bracket list with no comments parses.
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            FUNC BAR(): STRING {
                RETURN "y"
            }
            EXPORT [
                FOO,
                BAR,
            ]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("comment-free multiline export parses");
    assert_eq!(
        parsed.exports.funcs,
        vec!["FOO".to_string(), "BAR".to_string()]
    );

    // Comments inside the bracket list miss the `EXPORT` shape, so
    // the statement fails with the shared bracket-list diagnostic
    // naming the comment, not the generic statement error. Each
    // comment spelling fails with its entire error, byte for byte:
    // the span localizes to the offending comment token itself, so
    // the longer `//` comment underlines one caret further.
    let commented = [
        (
            indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            FUNC BAR(): STRING {
                RETURN "y"
            }
            EXPORT [
                # leading comment
                FOO,
                # middle comment
                BAR,
            ]
        "#},
            "EXPORT lists do not allow comments inside the brackets: move the comment above the statement\n  --> line 8, col 5-21\n  8 |     # leading comment\n    |     ^^^^^^^^^^^^^^^^^",
        ),
        (
            indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            FUNC BAR(): STRING {
                RETURN "y"
            }
            EXPORT [
                // leading comment
                FOO,
                // middle comment
                BAR,
            ]
        "#},
            "EXPORT lists do not allow comments inside the brackets: move the comment above the statement\n  --> line 8, col 5-22\n  8 |     // leading comment\n    |     ^^^^^^^^^^^^^^^^^^",
        ),
    ];
    for (script, expected) in commented {
        let err =
            parse_script_with_modules_and_exports(script, mock_lower, HashSet::new(), table())
                .expect_err("commented export must fail");
        assert_eq!(err.to_string(), expected, "entire error differs");
        assert_eq!(
            err.key(),
            Some("dsl.spelling.bracket_list_comment"),
            "commented export carries the shared key"
        );
    }
}

#[test]
fn export_single_and_list_forms() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            EXPORT FOO
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("single export parses");
    assert_eq!(parsed.exports.funcs, vec!["FOO".to_string()]);
    assert_eq!(parsed.steps.len(), 1);

    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            FUNC BAR(): STRING {
                RETURN "y"
            }
            EXPORT [FOO, BAR]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("list export parses");
    assert_eq!(
        parsed.exports.funcs,
        vec!["FOO".to_string(), "BAR".to_string()]
    );
}

#[test]
fn export_forward_reference_allowed() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            EXPORT FOO
            FUNC FOO(): STRING {
                RETURN "x"
            }
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("forward export parses");
    assert_eq!(parsed.exports.funcs, vec!["FOO".to_string()]);
}

#[test]
fn export_unknown_name_fails() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let err = parse_script_with_modules_and_exports(
        "EXPORT MISSING\n",
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect_err("unknown export must fail");
    assert!(
        err.to_string()
            .contains("does not match any top-level FUNC"),
        "{err}"
    );
}

#[test]
fn export_qualified_host_name_passes() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            EXPORT [FOO, ALPHA::GLOB]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("qualified export parses");
    assert_eq!(
        parsed.exports.funcs,
        vec!["FOO".to_string(), "ALPHA::GLOB".to_string()]
    );
}

#[test]
fn export_qualified_script_name_passes() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            EXPORT SCRIPT::FOO
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("SCRIPT-qualified export parses");
    assert_eq!(parsed.exports.funcs, vec!["SCRIPT::FOO".to_string()]);
}

#[test]
fn export_qualified_unknown_member_fails() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let err = parse_script_with_modules_and_exports(
        "EXPORT ALPHA::MISSING\n",
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect_err("unknown member export must fail");
    assert!(err.to_string().contains("ALPHA::MISSING"), "{err}");
}

#[test]
fn export_qualified_unknown_module_fails() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let err = parse_script_with_modules_and_exports(
        "EXPORT NOPE::FOO\n",
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect_err("unknown module export must fail");
    assert!(err.to_string().contains("NOPE::FOO"), "{err}");
}

#[test]
fn export_qualified_opaque_module_passes() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        "EXPORT OPAQ::ANYTHING\n",
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("opaque module export parses; the registry resolves it or fails serving");
    assert_eq!(parsed.exports.funcs, vec!["OPAQ::ANYTHING".to_string()]);
}

#[test]
fn export_duplicate_fails() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let err = parse_script_with_modules_and_exports(
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            EXPORT [FOO, FOO]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect_err("duplicate export must fail");
    assert!(err.to_string().contains("duplicate EXPORT"), "{err}");
}

#[test]
fn export_func_same_base_distinct_spelling_fails() {
    // One base name rides exactly one export kind: a bare `EXPORT FOO`
    // and a qualified `EXPORT LIB::FOO` name one servable tool, so the
    // second spelling is the same duplicate, not a distinct serve.
    use oxdock_parser::parse_script_with_modules_and_exports;
    let err = parse_script_with_modules_and_exports(
        indoc! {r#"
            IMPORT ["./lib.oxdock" AS LIB]
            FUNC FOO(): STRING {
                RETURN "x"
            }
            EXPORT [FOO, LIB::FOO]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect_err("same-base distinct-spelling func exports must fail");
    assert!(err.to_string().contains("duplicate EXPORT"), "{err}");
}

#[test]
fn export_type_same_base_distinct_spelling_fails() {
    // Same base rule for types: `EXPORT TYPE A` and
    // `EXPORT TYPE LIB::A` collide on base `A`.
    use oxdock_parser::parse_script_with_modules_and_exports;
    let err = parse_script_with_modules_and_exports(
        indoc! {r#"
            IMPORT ["./lib.oxdock" AS LIB]
            TYPE A = STRING
            EXPORT TYPE [A, LIB::A]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect_err("same-base distinct-spelling type exports must fail");
    assert!(err.to_string().contains("duplicate EXPORT"), "{err}");
}

#[test]
fn export_distinct_bases_pass() {
    // The base test only rejects shared bases: a local tool plus a
    // re-export under another base parses and validates.
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            IMPORT ["./lib.oxdock" AS LIB]
            FUNC FOO(): STRING {
                RETURN "x"
            }
            EXPORT [FOO, LIB::BAZ]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("distinct-base exports parse");
    assert_eq!(
        parsed.exports.funcs,
        vec!["FOO".to_string(), "LIB::BAZ".to_string()]
    );
}

#[test]
fn export_type_single_and_list_forms() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            TYPE PERSON = MAP<name: STRING>
            EXPORT TYPE PERSON
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("single TYPE export parses");
    assert!(parsed.exports.funcs.is_empty());
    assert_eq!(parsed.exports.types, vec!["PERSON".to_string()]);

    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            TYPE A = STRING
            TYPE B = INT
            EXPORT TYPE [A, B]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("TYPE list export parses");
    assert_eq!(parsed.exports.types, vec!["A".to_string(), "B".to_string()]);
}

#[test]
fn export_lists_span_lines() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            FUNC BAR(): STRING {
                RETURN "y"
            }
            TYPE A = STRING
            TYPE B = INT
            EXPORT [
                FOO,
                BAR
            ]
            EXPORT TYPE [
                A,
                B
            ]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("multi-line EXPORT lists parse");
    assert_eq!(
        parsed.exports.funcs,
        vec!["FOO".to_string(), "BAR".to_string()]
    );
    assert_eq!(parsed.exports.types, vec!["A".to_string(), "B".to_string()]);

    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            TYPE PERSON = MAP<name: STRING>
            FUNC MAKE(): STRING {
                RETURN "x"
            }
            EXPORT [
                TYPE PERSON,
                MAKE
            ]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("multi-line mixed EXPORT parses");
    assert_eq!(parsed.exports.funcs, vec!["MAKE".to_string()]);
    assert_eq!(parsed.exports.types, vec!["PERSON".to_string()]);

    // A trailing comma leaves an empty final entry; it carries no
    // name and must not fail the list (single- or multi-line).
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            FUNC BAR(): STRING {
                RETURN "y"
            }
            EXPORT [
                FOO,
                BAR,
            ]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("trailing comma in multi-line EXPORT parses");
    assert_eq!(
        parsed.exports.funcs,
        vec!["FOO".to_string(), "BAR".to_string()]
    );
}

#[test]
fn export_trailing_comma_covers_both_list_loops_and_rejects_empty_items() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    // Explicit-kind loop (`EXPORT FUNC [...]` / `EXPORT TYPE [...]`),
    // same-line trailing comma.
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            FUNC BAR(): STRING {
                RETURN "y"
            }
            EXPORT FUNC [FOO, BAR,]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("same-line trailing comma in explicit FUNC list parses");
    assert_eq!(
        parsed.exports.funcs,
        vec!["FOO".to_string(), "BAR".to_string()]
    );
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            TYPE PERSON = MAP<name: STRING>
            EXPORT TYPE [
                PERSON,
            ]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("multi-line trailing comma in explicit TYPE list parses");
    assert_eq!(parsed.exports.types, vec!["PERSON".to_string()]);
    // Mixed loop, same-line trailing comma.
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            TYPE PERSON = MAP<name: STRING>
            FUNC MAKE(): STRING {
                RETURN "x"
            }
            EXPORT [TYPE PERSON, MAKE,]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("same-line trailing comma in mixed list parses");
    assert_eq!(parsed.exports.funcs, vec!["MAKE".to_string()]);
    assert_eq!(parsed.exports.types, vec!["PERSON".to_string()]);
    // Empty items still fail in both loops: comma-only and doubled.
    for script in [
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            EXPORT [,]
        "#},
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            FUNC BAR(): STRING {
                RETURN "y"
            }
            EXPORT [FOO,, BAR]
        "#},
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            EXPORT FUNC [,]
        "#},
    ] {
        assert!(
            parse_script_with_modules_and_exports(script, mock_lower, HashSet::new(), table())
                .is_err(),
            "empty EXPORT item must fail: {script:?}"
        );
    }
}

#[test]
fn export_mixed_type_and_func_list_parses() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            TYPE PERSON = MAP<name: STRING>
            FUNC MAKE(): STRING {
                RETURN "x"
            }
            EXPORT [TYPE PERSON, MAKE]
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("mixed TYPE/FUNC export parses");
    assert_eq!(parsed.exports.funcs, vec!["MAKE".to_string()]);
    assert_eq!(parsed.exports.types, vec!["PERSON".to_string()]);
}

#[test]
fn export_type_unknown_name_fails() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let err = parse_script_with_modules_and_exports(
        "EXPORT TYPE MISSING\n",
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect_err("unknown TYPE export must fail");
    assert!(
        err.to_string()
            .contains("does not match any top-level TYPE"),
        "{err}"
    );
}

#[test]
fn export_type_duplicate_across_kinds_fails() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let err = parse_script_with_modules_and_exports(
        indoc! {r#"
            TYPE PERSON = MAP<name: STRING>
            FUNC PERSON(): STRING {
                RETURN "x"
            }
            EXPORT PERSON
            EXPORT TYPE PERSON
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect_err("duplicate across kinds must fail");
    assert!(err.to_string().contains("duplicate EXPORT"), "{err}");
}

#[test]
fn export_type_qualified_rejected_at_parse() {
    // Qualified `ALIAS::TYPE` is unservable downstream (MCP takes
    // bare only, closure validation matches top-level TYPEs in the
    // file), so parse rejects it instead of stranding a reader.
    use oxdock_parser::parse_script_with_modules_and_exports;
    let err = parse_script_with_modules_and_exports(
        indoc! {r#"
            IMPORT ["./lib.oxdock" AS LIB]
            TYPE A = STRING
            EXPORT TYPE LIB::A
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect_err("qualified TYPE export must fail at parse");
    assert!(err.to_string().contains("must be bare"), "{err}");
}

#[test]
fn export_type_reexport_with_local_func_same_name_passes() {
    // Regression: bare `EXPORT TYPE F` must not be rejected merely
    // because a local *function* shares the name. Func and type
    // namespaces are disjoint; the re-export defers to import loading.
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            IMPORT ["lib.oxdock" AS LIB]
            FUNC FOO(): STRING {
                RETURN "x"
            }
            EXPORT TYPE FOO
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("TYPE re-export with same-named local func parses");
    assert_eq!(parsed.exports.types, vec!["FOO".to_string()]);
}

#[test]
fn export_cannot_be_guarded() {
    let err = parse(indoc! {r#"
        [env:FOO]
        EXPORT FOO
    "#})
    .expect_err("guarded export must fail");
    assert!(err.to_string().contains("cannot be guarded"), "{err}");
}

#[test]
fn export_docs_collected_from_hash_comments() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            # Adds one.
            # Second line.
            FUNC FOO(): STRING {
                RETURN "x"
            }
            EXPORT FOO
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("export with docs parses");
    let (summary, docs) = parsed.func_docs.get("FOO").expect("docs collected");
    assert_eq!(summary, "Adds one.");
    assert!(docs.contains("Second line"), "{docs}");
}

#[test]
fn export_docs_absent_without_comments() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            FUNC FOO(): STRING {
                RETURN "x"
            }
            EXPORT FOO
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("export without docs parses");
    assert!(
        !parsed.func_docs.contains_key("FOO"),
        "no docs without comments"
    );
}

#[test]
fn export_docs_ignore_slash_comments() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            // Adds one.
            // Second line.
            FUNC FOO(): STRING {
                RETURN "x"
            }
            EXPORT FOO
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("export with slash comments parses");
    assert!(
        !parsed.func_docs.contains_key("FOO"),
        "slash comments are not docs"
    );
}

#[test]
fn import_cannot_be_guarded() {
    let err = parse(indoc! {r#"
        [env:FOO]
        IMPORT [ALPHA]
    "#})
    .expect_err("guarded import must fail");
    assert!(err.to_string().contains("cannot be guarded"), "{err}");
}

#[test]
fn lone_opaque_import_determines_target() {
    let steps = meaningful(
        parse(indoc! {r#"
        IMPORT [OPAQ]
        FOO("x")
    "#})
        .expect("opaque import parses"),
    );
    assert_eq!(call_name(&steps, 0), "OPAQ::FOO");
}

#[test]
fn several_opaque_imports_are_ambiguous() {
    let table = ModuleTable {
        modules: HashMap::from([("OPAQ".to_string(), None), ("OPAQ2".to_string(), None)]),
    };
    let err = parse_script_with_modules(
        indoc! {r#"
            IMPORT [OPAQ, OPAQ2]
            FOO("x")
        "#},
        mock_lower,
        HashSet::new(),
        table,
    )
    .expect_err("two opaques must fail");
    assert!(
        err.to_string().contains("ambiguous function `FOO`"),
        "{err}"
    );
}

#[test]
fn lowercase_qualified_parts_are_rejected() {
    // Fully lowercase heads never reach lowering: the uppercase-only
    // `func_call_head` rule rejects them at lex time.
    let err = parse("std::glob(\"*.txt\")\n").expect_err("lowercase must fail");
    assert!(!err.to_string().is_empty(), "{err}");
    // A lowercase tail parses as a name, then fails the UPPERCASE check
    // with a span.
    let err = parse("ALPHA::glob(\"*.txt\")\n").expect_err("lowercase tail must fail");
    assert!(err.to_string().contains("UPPERCASE"), "{err}");
}

#[test]
fn deep_paths_are_rejected() {
    let err = parse_script_with_modules("A::B::F(\"x\")\n", mock_lower, HashSet::new(), table())
        .expect_err("deep path must fail");
    assert!(!err.to_string().is_empty(), "{err}");
}

#[test]
fn module_qualified_inspect_is_rejected() {
    let err = parse(indoc! {r#"
        LET $v: STRING = "x"
        LET $m: STRING = ALPHA::INSPECT($v)
    "#})
    .expect_err("qualified INSPECT must fail");
    assert!(
        err.to_string().contains("cannot be module-qualified"),
        "{err}"
    );
}

#[test]
fn bare_inspect_needs_no_import() {
    let steps = parse(indoc! {r#"
        LET $v: STRING = "x"
        LET $m: MAP = INSPECT($v)
    "#})
    .expect("bare INSPECT parses");
    assert_eq!(steps.len(), 2, "{steps:?}");
}

#[test]
fn import_directive_is_not_a_function() {
    let err = parse("IMPORT(\"ALPHA\")\n").expect_err("call-shaped IMPORT must fail");
    assert!(
        err.to_string().contains("directive, not a function"),
        "{err}"
    );
}

#[test]
fn file_import_bracket_form_emits_step() {
    let steps = parse(indoc! {r#"
        IMPORT ["./lib.oxdock" AS LIB]
    "#})
    .expect("file import parses");
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::ImportFile { path, alias } = &steps[0].kind else {
        panic!("expected ImportFile, got {:?}", steps[0].kind);
    };
    assert_eq!(path, "./lib.oxdock");
    assert_eq!(alias, "LIB");
}

#[test]
fn file_import_bare_form_emits_step() {
    let steps = parse("IMPORT \"./lib.oxdock\" AS LIB\n").expect("bare file import parses");
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::ImportFile { path, alias } = &steps[0].kind else {
        panic!("expected ImportFile, got {:?}", steps[0].kind);
    };
    assert_eq!(path, "./lib.oxdock");
    assert_eq!(alias, "LIB");
}

#[test]
fn file_import_registers_alias_for_calls() {
    let steps = parse(indoc! {r#"
        IMPORT ["./lib.oxdock" AS LIB]
        LIB::FOO("a")
    "#})
    .expect("qualified call through alias parses");
    assert_eq!(steps.len(), 2, "{steps:?}");
    assert_eq!(call_name(&steps, 1), "LIB::FOO");
}

#[test]
fn file_import_alias_enables_bare_calls() {
    let steps = parse(indoc! {r#"
        IMPORT ["./lib.oxdock" AS LIB]
        FOO("a")
    "#})
    .expect("bare call through alias parses");
    assert_eq!(call_name(&steps, 1), "LIB::FOO");
}

#[test]
fn file_import_unimported_alias_fails() {
    let err = parse("LIB::FOO(\"a\")\n").expect_err("unknown module must fail");
    assert!(err.to_string().contains("unknown module `LIB`"), "{err}");
}

#[test]
fn file_import_missing_alias_fails() {
    let err = parse("IMPORT \"./lib.oxdock\"\n").expect_err("missing AS must fail");
    assert!(err.to_string().contains("IMPORT"), "{err}");
}

#[test]
fn file_import_lowercase_alias_fails() {
    let err = parse("IMPORT [\"./lib.oxdock\" AS lib]\n").expect_err("lowercase alias must fail");
    assert!(err.to_string().contains("UPPERCASE"), "{err}");
}

#[test]
fn file_import_alias_colliding_with_module_fails() {
    let err = parse("IMPORT [\"./lib.oxdock\" AS ALPHA]\n").expect_err("collision must fail");
    assert!(
        err.to_string().contains("collides with module `ALPHA`"),
        "{err}"
    );
}

#[test]
fn file_import_duplicate_alias_fails() {
    let err = parse(indoc! {r#"
        IMPORT ["./a.oxdock" AS LIB]
        IMPORT ["./b.oxdock" AS LIB]
    "#})
    .expect_err("duplicate alias must fail");
    assert!(
        err.to_string().contains("duplicate IMPORT alias `LIB`"),
        "{err}"
    );
}

#[test]
fn file_import_template_path_fails() {
    let err =
        parse("IMPORT [\"./{{ $x }}.oxdock\" AS LIB]\n").expect_err("template path must fail");
    assert!(err.to_string().contains("literal"), "{err}");
}

#[test]
fn file_import_remote_url_defers_to_270() {
    let err = parse("IMPORT [\"https://example.com/lib.oxdock\" AS LIB]\n")
        .expect_err("remote URL must fail");
    assert!(err.to_string().contains("#270"), "{err}");
}

#[test]
fn file_import_in_let_captures_return() {
    let steps = parse(indoc! {r#"
        IMPORT ["./lib.oxdock" AS LIB]
        LET $r: STRING = IMPORT ["./other.oxdock" AS OTHER]
    "#})
    .expect("LET IMPORT parses");
    assert_eq!(steps.len(), 2, "{steps:?}");
    let StepKind::Bind {
        rhs: oxdock_parser::BindRhs::Capture(cmd),
        ..
    } = &steps[1].kind
    else {
        panic!("expected AssignCapture, got {:?}", steps[1].kind);
    };
    assert!(
        matches!(cmd.as_ref(), StepKind::ImportFile { alias, .. } if alias == "OTHER"),
        "{cmd:?}"
    );
}

#[test]
fn file_import_in_let_async_spawns_task() {
    let steps = parse(indoc! {r#"
        IMPORT ["./lib.oxdock" AS LIB]
        LET $t: HANDLE = ASYNC IMPORT ["./other.oxdock" AS OTHER]
    "#})
    .expect("LET ASYNC IMPORT parses");
    assert_eq!(steps.len(), 2, "{steps:?}");
    let StepKind::Bind {
        rhs: oxdock_parser::BindRhs::Async(body),
        ..
    } = &steps[1].kind
    else {
        panic!("expected AssignAsync, got {:?}", steps[1].kind);
    };
    assert_eq!(body.len(), 1, "{body:?}");
    assert!(
        matches!(&body[0].kind, StepKind::ImportFile { alias, .. } if alias == "OTHER"),
        "{:?}",
        body[0].kind
    );
}

#[test]
fn file_import_reexport_parses_for_visible_alias() {
    // Re-exporting an import is how an entry promotes an imported
    // function to its own tool surface: the alias must be a visible
    // import (checked here); whether the file exports the name is
    // checked where the import loads.
    let parsed = oxdock_parser::parse_script_with_modules_and_exports(
        indoc! {r#"
            IMPORT ["./lib.oxdock" AS LIB]
            EXPORT LIB::FOO
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("re-export of visible alias parses");
    assert_eq!(parsed.exports.funcs, vec!["LIB::FOO".to_string()]);
}

#[test]
fn file_import_reexport_unknown_alias_fails() {
    let err = oxdock_parser::parse_script_with_modules_and_exports(
        indoc! {r#"
            IMPORT ["./lib.oxdock" AS LIB]
            EXPORT NOSUCH::FOO
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect_err("re-export of unknown alias must fail");
    assert!(
        err.to_string()
            .contains("does not match any top-level FUNC"),
        "{err}"
    );
}

#[test]
fn file_import_multiple_files_emit_ordered_steps() {
    let steps =
        parse("IMPORT [\"a.oxdock\" AS A, \"b.oxdock\" AS B]\n").expect("multi-file import parses");
    assert_eq!(steps.len(), 2, "{steps:?}");
    for (idx, (path, alias)) in [("a.oxdock", "A"), ("b.oxdock", "B")].iter().enumerate() {
        let StepKind::ImportFile { path: p, alias: a } = &steps[idx].kind else {
            panic!("expected ImportFile, got {:?}", steps[idx].kind);
        };
        assert_eq!((p.as_str(), a.as_str()), (*path, *alias));
    }
}

#[test]
fn file_import_mixed_modules_and_files() {
    let steps = parse(indoc! {r#"
        IMPORT [ALPHA, "./lib.oxdock" AS LIB]
        GLOB("*.txt")
        LIB::FOO("a")
    "#})
    .expect("mixed import parses");
    // The module entry emits one self-import marker ahead of the file
    // entry; meaningful calls follow in source order.
    assert_eq!(steps.len(), 4, "{steps:?}");
    assert!(matches!(
        &steps[0].kind,
        StepKind::ImportFuncs {
            alias: None,
            func_names,
            type_names,
            ..
        } if func_names.is_empty() && type_names.is_empty()
    ));
    assert!(matches!(&steps[1].kind, StepKind::ImportFile { alias, .. } if alias == "LIB"));
    assert_eq!(call_name(&steps, 2), "ALPHA::GLOB");
    assert_eq!(call_name(&steps, 3), "LIB::FOO");
}

#[test]
fn file_import_multiline_mixed_form() {
    let steps = parse(indoc! {r#"
        IMPORT [ALPHA,
                "./lib.oxdock" AS LIB, "./nested.oxdock" AS NEST]
    "#})
    .expect("multiline mixed import parses");
    assert_eq!(steps.len(), 3, "{steps:?}");
    assert!(matches!(
        &steps[0].kind,
        StepKind::ImportFuncs {
            alias: None,
            func_names,
            type_names,
            ..
        } if func_names.is_empty() && type_names.is_empty()
    ));
    let StepKind::ImportFile { alias: a0, .. } = &steps[1].kind else {
        panic!("expected ImportFile, got {:?}", steps[1].kind);
    };
    let StepKind::ImportFile { alias: a1, .. } = &steps[2].kind else {
        panic!("expected ImportFile, got {:?}", steps[2].kind);
    };
    assert_eq!((a0.as_str(), a1.as_str()), ("LIB", "NEST"));
}

#[test]
fn file_import_bare_module_still_works() {
    let steps = meaningful(
        parse(indoc! {r#"
        IMPORT ALPHA
        GLOB("*.txt")
    "#})
        .expect("bare module import still parses"),
    );
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(call_name(&steps, 0), "ALPHA::GLOB");
}

#[test]
fn file_import_let_rejects_multi() {
    let err = parse("LET $r: STRING = IMPORT [\"a.oxdock\" AS A, \"b.oxdock\" AS B]\n")
        .expect_err("multi-file LET must fail");
    assert!(err.to_string().contains("single file import"), "{err}");
}

#[test]
fn file_import_let_rejects_modules() {
    let err = parse("LET $r: STRING = IMPORT [ALPHA]\n").expect_err("module LET must fail");
    assert!(err.to_string().contains("single file import"), "{err}");
}

#[test]
fn file_import_mixed_guarded_top_level_fails() {
    let err = parse(indoc! {r#"
        [env:FOO]
        IMPORT [ALPHA, "a.oxdock" AS A]
    "#})
    .expect_err("guarded mixed top-level must fail");
    assert!(err.to_string().contains("cannot be guarded"), "{err}");
}

#[test]
fn file_import_bad_entry_fails() {
    let err = parse("IMPORT [ALPHA, \"a.oxdock\"]\n").expect_err("bad entry must fail");
    assert!(err.to_string().contains("IMPORT"), "{err}");
}

#[test]
fn file_import_duplicate_alias_in_one_statement_fails() {
    let err = parse("IMPORT [\"a.oxdock\" AS A, \"b.oxdock\" AS A]\n")
        .expect_err("duplicate alias in one statement must fail");
    assert!(
        err.to_string().contains("duplicate IMPORT alias `A`"),
        "{err}"
    );
}

#[test]
fn file_import_from_bare_form_harvests() {
    let steps = parse("IMPORT [[FOO, BAR FROM \"lib.oxdock\"]]\n").expect("FROM parses");
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::ImportFuncs {
        path,
        alias,
        func_names,
        type_names,
    } = &steps[0].kind
    else {
        panic!("expected ImportFuncs, got {:?}", steps[0].kind);
    };
    assert_eq!(path, "lib.oxdock");
    assert_eq!(alias, &None);
    assert_eq!(func_names, &["FOO".to_string(), "BAR".to_string()]);
    assert!(type_names.is_empty());
}

#[test]
fn file_import_type_harvest_parses() {
    let steps = parse("IMPORT [[TYPE PERSON FROM \"lib.oxdock\"]]\n").expect("TYPE harvest parses");
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::ImportFuncs {
        path,
        alias,
        func_names,
        type_names,
    } = &steps[0].kind
    else {
        panic!("expected ImportFuncs, got {:?}", steps[0].kind);
    };
    assert_eq!(path, "lib.oxdock");
    assert_eq!(alias, &None);
    assert!(func_names.is_empty());
    assert_eq!(type_names, &["PERSON".to_string()]);
}

#[test]
fn file_import_mixed_type_func_harvest_parses() {
    let steps =
        parse("IMPORT [[TYPE PERSON, FOO FROM \"lib.oxdock\"]]\n").expect("mixed harvest parses");
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::ImportFuncs {
        path,
        alias,
        func_names,
        type_names,
    } = &steps[0].kind
    else {
        panic!("expected ImportFuncs, got {:?}", steps[0].kind);
    };
    assert_eq!(path, "lib.oxdock");
    assert_eq!(alias, &None);
    assert_eq!(func_names, &["FOO".to_string()]);
    assert_eq!(type_names, &["PERSON".to_string()]);
}

#[test]
fn host_type_harvest_bare_module_parses() {
    let steps = parse("IMPORT [TYPE PIPE FROM STD]\n").expect("bare host harvest parses");
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::ImportFuncs {
        path,
        alias,
        func_names,
        type_names,
    } = &steps[0].kind
    else {
        panic!("expected ImportFuncs, got {:?}", steps[0].kind);
    };
    assert_eq!(path, STD_MODULE_NAME);
    assert_eq!(alias, &None);
    assert!(func_names.is_empty());
    assert_eq!(type_names, &["PIPE".to_string()]);
}

#[test]
fn file_import_from_aliased_form() {
    let steps = parse("IMPORT [[FOO FROM \"lib.oxdock\" AS H]]\n").expect("aliased FROM parses");
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::ImportFuncs {
        path,
        alias,
        func_names,
        type_names,
    } = &steps[0].kind
    else {
        panic!("expected ImportFuncs, got {:?}", steps[0].kind);
    };
    assert_eq!(path, "lib.oxdock");
    assert_eq!(alias, &Some("H".to_string()));
    assert_eq!(func_names, &["FOO".to_string()]);
    assert!(type_names.is_empty());
}

#[test]
fn file_import_from_mixed_with_modules() {
    let steps = parse(indoc! {r#"
        IMPORT [[FUNC_A, FUNC_B FROM "some_file.xdock"], ALPHA]
        FUNC_A("x")
        GLOB("*.txt")
    "#})
    .expect("mixed FROM parses");
    assert_eq!(steps.len(), 4, "{steps:?}");
    assert!(matches!(
        &steps[0].kind,
        StepKind::ImportFuncs {
            alias: None,
            func_names,
            type_names,
            ..
        } if func_names.is_empty() && type_names.is_empty()
    ));
    assert!(matches!(&steps[1].kind, StepKind::ImportFuncs { .. }));
    assert_eq!(call_name(&steps, 2), "SCRIPT::FUNC_A");
    assert_eq!(call_name(&steps, 3), "ALPHA::GLOB");
}

#[test]
fn file_import_from_multiline() {
    let steps = parse(indoc! {r#"
        IMPORT [[FUNC_A,
                 FUNC_B FROM "some_file.xdock"]]
    "#})
    .expect("multiline FROM parses");
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::ImportFuncs { func_names, .. } = &steps[0].kind else {
        panic!("expected ImportFuncs, got {:?}", steps[0].kind);
    };
    assert_eq!(func_names, &["FUNC_A".to_string(), "FUNC_B".to_string()]);
}

#[test]
fn file_import_from_lowercase_name_fails() {
    let err = parse("IMPORT [[foo FROM \"x.oxdock\"]]\n").expect_err("lowercase must fail");
    assert!(err.to_string().contains("UPPERCASE"), "{err}");
}

#[test]
fn file_import_from_reserved_name_fails() {
    let err = parse_script_with_modules(
        "IMPORT [[GLOB FROM \"x.oxdock\"]]\n",
        mock_lower,
        HashSet::from(["GLOB".to_string()]),
        table(),
    )
    .expect_err("reserved must fail");
    assert!(
        err.to_string()
            .contains("cannot shadow reserved function `GLOB`"),
        "{err}"
    );
}

#[test]
fn file_import_from_missing_names_fails() {
    let err = parse("IMPORT [[FROM \"x.oxdock\"]]\n").expect_err("empty names must fail");
    assert!(err.to_string().contains("IMPORT"), "{err}");
}

#[test]
fn file_import_from_duplicate_bare_name_fails() {
    let err = parse("IMPORT [[F FROM \"a.oxdock\"], [F FROM \"b.oxdock\"]]\n")
        .expect_err("duplicate harvest must fail");
    assert!(
        err.to_string()
            .contains("duplicate function `F` in same scope"),
        "{err}"
    );
}

#[test]
fn file_import_from_remote_defers_to_270() {
    let err = parse("IMPORT [[F FROM \"https://example.com/x.oxdock\"]]\n")
        .expect_err("remote must fail");
    assert!(err.to_string().contains("#270"), "{err}");
}

#[test]
fn file_import_from_rejected_in_let() {
    let err = parse("LET $r: STRING = IMPORT [[F FROM \"x.oxdock\"]]\n")
        .expect_err("FROM in LET must fail");
    assert!(err.to_string().contains("single file import"), "{err}");
}

#[test]
fn file_import_from_bare_unbracketed_misses() {
    let err = parse("IMPORT FOO FROM \"x.oxdock\"\n").expect_err("unbracketed FROM must fail");
    assert!(err.to_string().contains("IMPORT"), "{err}");
}

#[test]
fn file_import_from_reexport_allowed_like_alias() {
    use oxdock_parser::parse_script_with_modules_and_exports;
    let parsed = parse_script_with_modules_and_exports(
        indoc! {r#"
            IMPORT [[FOO FROM "lib.oxdock" AS LIB]]
            EXPORT LIB::FOO
        "#},
        mock_lower,
        HashSet::new(),
        table(),
    )
    .expect("re-export of harvest alias parses");
    assert_eq!(parsed.exports.funcs, vec!["LIB::FOO".to_string()]);
}

#[test]
fn file_import_mixed_entries_emit_in_source_order() {
    let steps = parse("IMPORT [\"b.oxdock\" AS B, [F FROM \"f.oxdock\"], \"a.oxdock\" AS A]\n")
        .expect("mixed entries parse");
    assert_eq!(steps.len(), 3, "{steps:?}");
    assert!(matches!(&steps[0].kind, StepKind::ImportFile { alias, .. } if alias == "B"));
    assert!(
        matches!(&steps[1].kind, StepKind::ImportFuncs { func_names, .. } if func_names == &["F".to_string()])
    );
    assert!(matches!(&steps[2].kind, StepKind::ImportFile { alias, .. } if alias == "A"));
}

#[test]
fn file_import_from_single_bracket_harvests() {
    // Single harvests need no inner brackets: the FROM keyword scopes
    // the entry. Multi-name harvests keep [[F, G FROM ...]] so the
    // comma stays grouped.
    let steps = parse("IMPORT [FOO FROM \"lib.oxdock\"]\n").expect("single FROM parses");
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::ImportFuncs {
        path,
        alias,
        func_names,
        type_names,
    } = &steps[0].kind
    else {
        panic!("expected ImportFuncs, got {:?}", steps[0].kind);
    };
    assert_eq!(path, "lib.oxdock");
    assert_eq!(alias, &None);
    assert_eq!(func_names, &["FOO".to_string()]);
    assert!(type_names.is_empty());
}

#[test]
fn file_import_from_single_bracket_aliased() {
    let steps =
        parse("IMPORT [FOO FROM \"lib.oxdock\" AS H]\n").expect("aliased single FROM parses");
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::ImportFuncs {
        path,
        alias,
        func_names,
        type_names,
    } = &steps[0].kind
    else {
        panic!("expected ImportFuncs, got {:?}", steps[0].kind);
    };
    assert_eq!(path, "lib.oxdock");
    assert_eq!(alias, &Some("H".to_string()));
    assert_eq!(func_names, &["FOO".to_string()]);
    assert!(type_names.is_empty());
}

#[test]
fn file_import_from_single_bracket_mixed() {
    let steps = parse("IMPORT [ALPHA, FOO FROM \"lib.oxdock\", \"b.oxdock\" AS B]\n")
        .expect("mixed single FROM parses");
    assert_eq!(steps.len(), 3, "{steps:?}");
    assert!(matches!(
        &steps[0].kind,
        StepKind::ImportFuncs {
            alias: None,
            func_names,
            type_names,
            ..
        } if func_names.is_empty() && type_names.is_empty()
    ));
    assert!(matches!(&steps[1].kind, StepKind::ImportFuncs { .. }));
    assert!(matches!(&steps[2].kind, StepKind::ImportFile { .. }));
}

#[test]
fn file_import_from_single_bracket_value_position_rejected() {
    let err = parse("LET $r: STRING = IMPORT [FOO FROM \"x.oxdock\"]\n")
        .expect_err("harvest in value position must fail");
    assert!(err.to_string().contains("single file import"), "{err}");
}

#[test]
fn file_import_single_bracket_multi_type_harvest() {
    let steps = parse("IMPORT [TYPE ALPHA, TYPE BETA FROM \"lib.oxfile\"]\n")
        .expect("multi-type harvest parses");
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::ImportFuncs {
        path,
        alias,
        func_names,
        type_names,
    } = &steps[0].kind
    else {
        panic!("expected ImportFuncs, got {:?}", steps[0].kind);
    };
    assert_eq!(path, "lib.oxfile");
    assert_eq!(alias, &None);
    assert!(func_names.is_empty());
    assert_eq!(type_names, &["ALPHA".to_string(), "BETA".to_string()]);
}

#[test]
fn file_import_single_bracket_multi_func_harvest() {
    let steps = parse("IMPORT [FUNC FOO, FUNC BAR FROM \"lib.oxfile\"]\n")
        .expect("multi-func harvest parses");
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::ImportFuncs {
        func_names,
        type_names,
        ..
    } = &steps[0].kind
    else {
        panic!("expected ImportFuncs, got {:?}", steps[0].kind);
    };
    assert_eq!(func_names, &["FOO".to_string(), "BAR".to_string()]);
    assert!(type_names.is_empty());
}

#[test]
fn file_import_single_bracket_aliased_multi_type_harvest() {
    let steps = parse("IMPORT [TYPE ALPHA, TYPE BETA FROM \"lib.oxfile\" AS H]\n")
        .expect("aliased harvest parses");
    assert_eq!(steps.len(), 1, "{steps:?}");
    let StepKind::ImportFuncs {
        alias, type_names, ..
    } = &steps[0].kind
    else {
        panic!("expected ImportFuncs, got {:?}", steps[0].kind);
    };
    assert_eq!(alias, &Some("H".to_string()));
    assert_eq!(type_names, &["ALPHA".to_string(), "BETA".to_string()]);
}

#[test]
fn file_import_single_bracket_bare_word_keeps_module_reading() {
    let steps = parse("IMPORT [ALPHA, TYPE BETA FROM \"lib.oxfile\"]\n")
        .expect("module plus harvest parses");
    assert_eq!(steps.len(), 2, "{steps:?}");
    let StepKind::ImportFuncs { type_names, .. } = &steps[1].kind else {
        panic!("expected ImportFuncs, got {:?}", steps[1].kind);
    };
    assert_eq!(type_names, &["BETA".to_string()]);
}

#[test]
fn file_import_bare_multi_harvest_suggests_explicit_kinds() {
    let err = parse("IMPORT [FOO, BAR FROM \"lib.oxdock\"]\n").expect_err("bare multi must fail");
    let msg = err.to_string();
    assert!(msg.contains("unknown module `FOO`"), "{msg}");
    assert!(msg.contains("IMPORT [FUNC FOO, FUNC BAR FROM"), "{msg}");
    assert!(!msg.contains("[["), "no double-bracket suggestion: {msg}");
}

#[test]
fn file_import_known_module_plus_harvest_keeps_module_reading() {
    let steps = parse("IMPORT [ALPHA, TYPE BETA FROM \"lib.oxdock\"]\n")
        .expect("module plus harvest parses");
    assert_eq!(steps.len(), 2, "{steps:?}");
    let StepKind::ImportFuncs { type_names, .. } = &steps[1].kind else {
        panic!("expected ImportFuncs, got {:?}", steps[1].kind);
    };
    assert_eq!(type_names, &["BETA".to_string()]);
}
