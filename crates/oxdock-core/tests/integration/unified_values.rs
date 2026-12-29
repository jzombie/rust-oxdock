//! End-to-end unified string values: ENV/EXPAND overrides resolve exactly like
//! every other command's free text (bare `$var` evaluates, `{{ }}`
//! interpolates, quoted whitespace is exact).

use indoc::indoc;
use oxdock_core::{
    Engine, ExecIo, HostModule, OxDockFn, TypeTag, Value, run_steps_with_context_result_with_io,
};
use oxdock_diagnostics::DiagnosticResult;
use oxdock_fs::{GuardedPath, PathResolver};
use oxdock_func_macro::oxdock_func;

/// Pure host returning null: proves statically-null template call
/// results fail the render gate while null call arguments pass.
#[oxdock_func(pure, returns = TypeTag::Null)]
fn returns_null() -> DiagnosticResult<Value> {
    Ok(Value::null())
}

fn run_script(root: &GuardedPath, script: &str) -> Result<(), anyhow::Error> {
    let steps = oxdock_core::parse_script(script).expect("parse script");
    run_steps_with_context_result_with_io(root, root, &steps, ExecIo::new())
        .map(|_| ())
        .map_err(anyhow::Error::from)
}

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
fn env_quoted_spaces_round_trip() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            ENV SET_FORTH="outer scope"
            ECHO "{{ env:SET_FORTH }}"
        "#},
    )
    .unwrap();
    assert_eq!(out, "outer scope\n");
}

#[test]
fn env_bare_variable_evaluates() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            LET $who: STRING = "Alice"
            ENV GREETING=$who
            ECHO "{{ env:GREETING }}"
        "#},
    )
    .unwrap();
    assert_eq!(out, "Alice\n");
}

#[test]
fn env_template_value_interpolates() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            LET $who: STRING = "Alice Smith"
            ENV GREETING="{{ $who }}!"
            ECHO "{{ env:GREETING }}"
        "#},
    )
    .unwrap();
    assert_eq!(out, "Alice Smith!\n");
}

#[test]
fn env_preserves_non_string_expr_types() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            LET $pair: LIST<INT> = [1, 2]
            ENV PAIR=$pair
            ECHO "{{ env:PAIR }}"
        "#},
    )
    .unwrap();
    assert_eq!(out, "1 2\n");
}

#[test]
fn echo_mixed_variable_keeps_value() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_script(
        &root,
        indoc! {r#"
            LET $who: STRING = "Alice"
            ECHO $who hello
            ASSERT_CONTAINS stdout "Alice hello"
        "#},
    )
    .unwrap();
}

#[test]
fn expand_override_with_spaces() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_script(
        &root,
        indoc! {r#"
            WRITE template.md "Hello \{{ env:NAME }}!"
            EXPAND template.md NAME="Alice Smith"
            ASSERT_CONTAINS stdout "Hello Alice Smith!"
        "#},
    )
    .unwrap();
}

#[test]
fn expand_bare_variable_override() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_script(
        &root,
        indoc! {r#"
            LET $who: STRING = "Bob"
            WRITE template.md "Hi \{{ env:WHO }}!"
            EXPAND template.md WHO=$who
            ASSERT_CONTAINS stdout "Hi Bob!"
        "#},
    )
    .unwrap();
}

#[test]
fn expand_template_override() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_script(
        &root,
        indoc! {r#"
            LET $who: STRING = "Carol"
            WRITE template.md "Hi \{{ env:WHO }}!"
            EXPAND template.md WHO="{{ $who }}!!"
            ASSERT_CONTAINS stdout "Hi Carol!!"
        "#},
    )
    .unwrap();
}

#[test]
fn null_json_round_trip_and_strict_equality() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $m: MAP<ANY> = PARSE_JSON("{\"a\":null}")
            LET $j: STRING = TO_JSON($m)
            ECHO $j
            IF $m.a == null { ECHO eq-null } ELSE { ECHO FAIL }
            IF $m.a == "" { ECHO FAIL } ELSE { ECHO ne-empty }
            ASSERT_EQ $m.a null
        "#},
    )
    .unwrap();
    assert_eq!(out, "{\"a\":null}\n\neq-null\nne-empty\n");
}

#[test]
fn null_binding_to_concrete_types_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $m: MAP<ANY> = PARSE_JSON("{\"a\":null}")
            LET $s: STRING = $m.a
            ECHO "bound:$s"
        "#},
    )
    .expect_err("binding null to STRING must fail closed");
    let message = format!("{err}");
    assert!(
        message.contains("expected") && message.contains("NULL"),
        "binding error must name the NULL mismatch: {message}"
    );
}

#[test]
fn null_literal_typed_binding_and_records() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            TYPE BODY = MAP<restrictions: NULL, strict: BOOL>
            LET $n: NULL = null
            LET $b: BODY = {restrictions: null, strict: true}
            LET $j: STRING = TO_JSON($b)
            ECHO $j
            IF $n == null { ECHO typed-ok }
        "#},
    )
    .unwrap();
    assert_eq!(out, "{\"restrictions\":null,\"strict\":true}\n\ntyped-ok\n");
    let err = run_script(
        &root,
        indoc! {r#"
            TYPE BODY = MAP<restrictions: NULL, strict: BOOL>
            LET $bad: BODY = {restrictions: "x", strict: true}
        "#},
    )
    .expect_err("a string in a NULL record field must fail closed");
    assert!(
        format!("{err}").contains("NULL"),
        "record field error must name NULL: {err}"
    );
}

#[test]
fn null_interpolation_fails_closed_but_command_word_stays() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script(
        &root,
        indoc! {r#"
            LET $x: ANY = null
            ECHO "{{ $x }}"
        "#},
    )
    .expect_err("interpolating null into text must fail closed");
    assert!(
        format!("{err}").contains("cannot render NULL"),
        "interpolation error must name the render refusal: {err}"
    );
    let out = run_script_captured(&root, "ECHO null").unwrap();
    assert_eq!(out, "null\n");
}

#[test]
fn null_literal_binding_and_interpolation_fail_closed() {
    // The README examples, encoded: a literal null bound to a
    // concrete type, or interpolated into text or a path, fails
    // closed instead of degrading to empty text.
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script(
        &root,
        indoc! {r#"
            LET $s: STRING = null
            ECHO $s
        "#},
    )
    .expect_err("binding literal null to STRING must fail closed");
    let message = format!("{err}");
    assert!(
        message.contains("TypeMismatch: expected `STRING`, got `NULL`"),
        "literal binding error must name the mismatch: {message}"
    );
    let err = run_script(
        &root,
        indoc! {r#"
            LET $x: NULL = null
            LET $s: STRING = "value={{ $x }}"
            ECHO $s
        "#},
    )
    .expect_err("interpolating null into text must fail closed");
    let message = format!("{err}");
    assert!(
        message.contains("cannot render NULL as STRING inside a template"),
        "text interpolation error must name the render refusal: {message}"
    );
    let err = run_script(
        &root,
        indoc! {r#"
            LET $x: NULL = null
            LET $p: PATH = "dir/{{ $x }}"
            ECHO $p
        "#},
    )
    .expect_err("interpolating null into a path must fail closed");
    let message = format!("{err}");
    assert!(
        message.contains("cannot render NULL as STRING inside a template"),
        "path interpolation error must name the render refusal: {message}"
    );
}

#[test]
fn null_union_record_json_round_trip() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            TYPE R = MAP<val: STRING|NULL>
            LET $a: R = PARSE_JSON("{\"val\":\"abc\"}")
            LET $n: R = PARSE_JSON("{\"val\":null}")
            ECHO TO_JSON($a)
            ECHO TO_JSON($n)
        "#},
    )
    .unwrap();
    assert!(
        out.contains("{\"val\":\"abc\"}"),
        "string union member: {out}"
    );
    assert!(out.contains("{\"val\":null}"), "null union member: {out}");
}

#[test]
fn null_union_narrowing_in_branches_and_guards() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            TYPE R = MAP<val: STRING|NULL>
            LET $r: R = PARSE_JSON("{\"val\":\"abc\"}")
            IF $r.val != null { LET $s: STRING = $r.val
            ECHO $s } ELSE { ECHO was-null }
            LET $x: STRING|NULL = null
            IF $x == null { ECHO was-null } ELSE { LET $t: STRING = $x
            ECHO $t }
        "#},
    )
    .unwrap();
    assert!(out.contains("abc"), "!= null branch narrows field: {out}");
    assert!(out.contains("was-null"), "== null branch: {out}");
    let out = run_script_captured(
        &root,
        indoc! {r#"
            FUNC F($v: STRING|NULL): STRING {
            IF $v == null { RETURN "was-null" }
            RETURN $v
            }
            ECHO F(null)
            ECHO F("hi")
        "#},
    )
    .unwrap();
    assert_eq!(out, "was-null\nhi\n");
}

#[test]
fn null_interpolation_rejected_statically_in_dead_branch() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script(
        &root,
        indoc! {r#"
            LET $x: NULL = null
            IF false { ECHO "{{ $x }}" }
            ECHO alive
        "#},
    )
    .expect_err("statically-null interpolation must fail before execution");
    assert!(
        format!("{err}").contains("cannot render NULL"),
        "static rejection names the render refusal: {err}"
    );
}

fn null_call_fixture(root: &GuardedPath) -> (GuardedPath, oxdock_parser::ParsedScript) {
    let entry = root.join("callfn.oxfile").expect("entry path");
    let text = indoc! {r#"
        FUNC F($x: NULL): STRING {
        IF $x == null { RETURN "was-null" }
        RETURN "other"
        }
        FUNC G($x: STRING|NULL): STRING {
        IF $x == null { RETURN "was-null" }
        RETURN $x
        }
        EXPORT [FUNC F, FUNC G]
    "#};
    oxdock_fs::PathResolver::new_guarded(root.clone(), root.clone())
        .expect("resolver")
        .write_file(&entry, text.as_bytes())
        .expect("write entry");
    let engine = Engine::new();
    let parsed = oxdock_core::parse_script_with_modules_and_exports(text, engine.module_table())
        .expect("entry parses");
    (entry, parsed)
}

fn call_null_entry(
    root: &GuardedPath,
    entry: &GuardedPath,
    parsed: &oxdock_parser::ParsedScript,
    func: &str,
    value: Value,
) -> DiagnosticResult<(Value, GuardedPath)> {
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(oxdock_fs::PathResolver::new_guarded(root.clone(), root.clone()).expect("fs"));
    oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: oxdock_process::default_process_manager(),
        pre: oxdock_core::PreRun {
            io: ExecIo::new(),
            modules: vec![],
            entry_file: Some(entry.clone()),
        },
        parsed,
        func,
        args: vec![value],
    })
}

#[test]
fn null_typed_call_preserves_null_string() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let (entry, parsed) = null_call_fixture(&root);
    // Dispatch preserves values verbatim on every path: the string
    // "null" is a string for `STRING|NULL` and is rejected for bare
    // `NULL`. CLI argv binds by this same rule (see the binary test
    // in `oxdock/tests/integration/cli_bin.rs`).
    assert!(
        call_null_entry(&root, &entry, &parsed, "F", Value::string("null".into())).is_err(),
        "bare NULL rejects the string"
    );
    let (value, _) =
        call_null_entry(&root, &entry, &parsed, "F", Value::null()).expect("typed null binds NULL");
    assert_eq!(value.as_str(), Some("was-null"));
    let (value, _) = call_null_entry(&root, &entry, &parsed, "G", Value::string("null".into()))
        .expect("union string passes");
    assert_eq!(value.as_str(), Some("null"));
    let (value, _) =
        call_null_entry(&root, &entry, &parsed, "G", Value::null()).expect("union null passes");
    assert_eq!(value.as_str(), Some("was-null"));
    let (value, _) = call_null_entry(&root, &entry, &parsed, "G", Value::string("hello".into()))
        .expect("union text passes");
    assert_eq!(value.as_str(), Some("hello"));
}

#[test]
fn null_word_string_survives_union_slots() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            FUNC G($v: STRING|NULL): STRING {
            IF $v == null { RETURN "was-null" }
            RETURN $v
            }
            LET $x: STRING|NULL = "null"
            IF $x == "null" { ECHO "word" }
            IF $x == null { ECHO "was-null" }
            ECHO "{{ $x }}"
            ECHO G("null")
            LET $s: STRING|NULL = PARSE_JSON("\"null\"")
            IF $s == "null" { ECHO "json-word" }
        "#},
    )
    .unwrap();
    assert_eq!(out, "word\nnull\nnull\njson-word\n");
}

#[test]
fn null_json_string_field_round_trips() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            TYPE R = MAP<val: STRING|NULL>
            LET $r: R = PARSE_JSON("{\"val\":\"null\"}")
            ECHO TO_JSON($r)
        "#},
    )
    .unwrap();
    assert!(
        out.contains("{\"val\":\"null\"}"),
        "JSON string stays a string: {out}"
    );
    assert!(
        !out.contains("{\"val\":null}"),
        "JSON string must not become null: {out}"
    );
}

#[test]
fn null_word_string_binding_to_null_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script(
        &root,
        indoc! {r#"
            LET $n: NULL = "null"
            ECHO ok
        "#},
    )
    .expect_err("string literal must not coerce to NULL");
    assert!(
        format!("{err}").contains("expected `NULL`, got `\"null\"`"),
        "bare NULL slot names the mismatch: {err}"
    );
    let err = run_script(
        &root,
        indoc! {r#"
            TYPE B = MAP<restrictions: NULL>
            LET $b: B = {restrictions: "null"}
            ECHO ok
        "#},
    )
    .expect_err("record field string must not coerce to NULL");
    assert!(
        format!("{err}").contains("expected `NULL`, got `\"null\"`"),
        "record NULL field names the mismatch: {err}"
    );
}

#[test]
fn template_call_arguments_accept_statically_null() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $x: NULL = null
            ECHO "{{ TO_JSON($x) }}"
            ECHO "{{ TYPE_OF($x) }}"
        "#},
    )
    .unwrap();
    assert_eq!(out, "null\n\nNULL\n");
}

#[test]
fn template_null_returning_call_rejected_statically() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![ReturnsNull::registration()],
        types: vec![],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    let err = engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [TEST]
                ECHO "{{ TEST::RETURNS_NULL() }}"
            "#},
        )
        .expect_err("statically null call result must not render");
    assert!(
        format!("{err}").contains("cannot render NULL"),
        "render gate names the refusal: {err}"
    );
}

#[test]
fn map_keypath_null_check_does_not_narrow_map() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $m: MAP<STRING|NULL> = PARSE_JSON("{\"a\":\"1\",\"b\":\"2\"}")
            IF $m.a != null { LET $b: STRING = $m.b
            ECHO $b }
        "#},
    )
    .expect_err("checking one map key must not certify its siblings");
    assert!(
        format!("{err}").contains("expected `STRING`, got `STRING|NULL`"),
        "sibling key keeps its union type: {err}"
    );
}

#[test]
fn typeof_null_word_narrows_in_branches() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let out = run_script_captured(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $x: STRING|NULL = "hi"
            IF TYPE_OF($x) != "NULL" { LET $s: STRING = $x
            ECHO $s } ELSE { ECHO was-null }
            IF TYPE_OF($x) == "NULL" { ECHO was-null } ELSE { LET $t: STRING = $x
            ECHO $t }
        "#},
    )
    .unwrap();
    assert_eq!(out, "hi\nhi\n");
    let err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $x: STRING|NULL = "hi"
            IF TYPE_OF($x) == "NULL" { LET $s: STRING = $x
            ECHO $s } ELSE { ECHO other }
        "#},
    )
    .expect_err("the null branch narrows to NULL, not STRING");
    assert!(
        format!("{err}").contains("expected `STRING`, got `NULL`"),
        "null branch carries the NULL tag: {err}"
    );
}

#[test]
fn path_producers_compose_without_string_demotion() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]

            LET $joined: PATH = PATH_JOIN("some-dir", "sub")
            LET $deep: PATH = PATH_JOIN($joined, "file.txt")
            LET $rel: PATH = PATH_REL("some-dir", $deep)
            LET $expect_rel: PATH = "sub/file.txt"
            ASSERT_EQ $rel $expect_rel

            LET $parent: PATH = PATH_DIR($deep)
            LET $expect_parent: PATH = "some-dir/sub"
            ASSERT_EQ $parent $expect_parent

            LET $rebuilt: PATH = PATH_JOIN($parent, "file.txt")
            ASSERT_EQ $rebuilt $deep

            LET $parent_rel: PATH = PATH_REL("some-dir", $parent)
            LET $expect_parent_rel: PATH = "sub"
            ASSERT_EQ $parent_rel $expect_parent_rel

            LET $parent_rendered: STRING = 'parent:{{ PATH_DIR($deep) }}'
            ASSERT_EQ $parent_rendered "parent:some-dir/sub"

            WRITE $deep "payload"
            LET $body: STRING = READ $deep
            ASSERT_EQ $body "payload"

            LET $cwd: PATH = CWD()
            LET $abs: PATH = PATH_JOIN($cwd, "marker.txt")
            LET $back: PATH = PATH_REL($cwd, $abs)
            LET $expect_back: PATH = "marker.txt"
            ASSERT_EQ $back $expect_back

            LET $cwd_parent: PATH = PATH_DIR($cwd)
            LET $cwd_rel: PATH = PATH_REL($cwd_parent, $cwd)
            LET $cwd_rebuilt: PATH = PATH_JOIN($cwd_parent, $cwd_rel)
            ASSERT_EQ $cwd_rebuilt $cwd

            LET $abs_again: PATH = PATH_ABS($abs)
            ASSERT_EQ $abs_again $abs

            LET $here_abs: PATH = PATH_ABS(".")
            ASSERT_EQ $here_abs $cwd

            WORKDIR some-dir
            LET $sub_here: PATH = PATH_ABS(".")
            LET $sub_cwd: PATH = CWD()
            ASSERT_EQ $sub_here $sub_cwd

            LET $sub_abs: PATH = PATH_ABS("sub/file.txt")
            LET $expect_sub_abs: PATH = PATH_JOIN($sub_cwd, "sub/file.txt")
            ASSERT_EQ $sub_abs $expect_sub_abs

            LET $sub_rel: PATH = PATH_REL(PATH_ABS("."), $sub_abs)
            LET $expect_sub: PATH = "sub/file.txt"
            ASSERT_EQ $sub_rel $expect_sub

            LET $root_abs: PATH = PATH_ABS("../root.txt")
            LET $expect_root_abs: PATH = PATH_JOIN(PATH_DIR($sub_cwd), "root.txt")
            ASSERT_EQ $root_abs $expect_root_abs

            WRITE $abs "here"
            ASSERT_EQ PATH_TYPE($abs) "file"

            LET $joined_text: STRING = $joined
            [family:unix] ASSERT_EQ $joined_text "some-dir/sub"
            [family:windows] ASSERT_EQ $joined_text "some-dir\\sub"

            LET $rendered: STRING = 'deep:{{ $deep }}'
            [family:unix] ASSERT_EQ $rendered "deep:some-dir/sub/file.txt"
            [family:windows] ASSERT_EQ $rendered "deep:some-dir\\sub\\file.txt"
        "#},
    )
    .expect("typed PATH composition must run end to end");
}

#[test]
fn path_abs_escape_above_root_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $abs: PATH = PATH_ABS("../outside.txt")
        "#},
    )
    .expect_err("escaping the workspace root must fail");
    assert!(
        err.to_string().contains("PATH_ABS:"),
        "escape must fail under the PATH_ABS key, got: {err}"
    );
}

#[test]
fn path_abs_empty_input_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $abs: PATH = PATH_ABS("")
        "#},
    )
    .expect_err("empty PATH_ABS input must fail");
    assert!(
        err.to_string().contains("PATH_ABS needs a non-empty path"),
        "empty input must name the PATH_ABS failure, got: {err}"
    );
}

#[test]
fn path_abs_nested_escape_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            WORKDIR some-dir
            LET $abs: PATH = PATH_ABS("../../outside.txt")
        "#},
    )
    .expect_err("escaping from a nested working directory must fail");
    assert!(
        err.to_string().contains("PATH_ABS:"),
        "nested escape must fail under the PATH_ABS key, got: {err}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "creates host symlinks; unsupported under Miri isolation"
)]
fn path_abs_symlink_escape_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let outside = GuardedPath::tempdir().unwrap();
    let outside_root = outside.as_guarded_path().clone();
    let secret = outside_root.join("secret.txt").unwrap();
    PathResolver::new_guarded(outside_root.clone(), outside_root)
        .unwrap()
        .write_file(&secret, b"top secret")
        .unwrap();

    if !oxdock_sys_test_utils::can_create_symlinks(root.as_path()) {
        eprintln!("skipping test: cannot create symlinks on host");
        return;
    }
    let link_path = root.as_path().join("leak.txt");
    #[cfg(unix)]
    std::os::unix::fs::symlink(secret.as_path(), &link_path).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(secret.as_path(), &link_path).unwrap();

    let err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $abs: PATH = PATH_ABS("leak.txt")
        "#},
    )
    .expect_err("absolutizing through an escaping symlink must fail");
    assert!(
        err.to_string().contains("PATH_ABS:"),
        "symlink escape must fail under the PATH_ABS key, got: {err}"
    );
}

#[test]
fn path_producers_reject_cross_type_equality_and_int_binding() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $p: PATH = PATH_JOIN("some-dir", "file")
            [family:unix] ASSERT_EQ $p "some-dir/file"
            [family:windows] ASSERT_EQ $p "some-dir\\file"
        "#},
    )
    .expect_err("PATH against STRING literal must mismatch");
    assert!(
        format!("{err}").contains("ASSERT_EQ mismatch"),
        "cross-type equality names the mismatch: {err}"
    );
    let err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $n: INT = PATH_JOIN("some-dir", "file")
        "#},
    )
    .expect_err("binding a PATH word as INT must fail");
    assert!(
        format!("{err}").contains("expected `INT`, got `PATH`"),
        "int binding names the PATH tag: {err}"
    );
    let err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $d: PATH = PATH_DIR("")
        "#},
    )
    .expect_err("empty PATH_DIR input must fail closed");
    assert!(
        format!("{err}").contains("PATH_DIR needs a non-empty path"),
        "empty parent names the PATH_DIR failure: {err}"
    );
    let err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $p: PATH = PATH_ABS(".")
            ASSERT_EQ $p "."
        "#},
    )
    .expect_err("PATH_ABS against STRING literal must mismatch");
    assert!(
        format!("{err}").contains("ASSERT_EQ mismatch"),
        "cross-type equality names the mismatch: {err}"
    );
    let err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $n: INT = PATH_ABS(".")
        "#},
    )
    .expect_err("binding a PATH_ABS word as INT must fail");
    assert!(
        format!("{err}").contains("expected `INT`, got `PATH`"),
        "int binding names the PATH tag: {err}"
    );
    run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $p: STRING = PATH_JOIN("some-dir", "file")
            [family:unix] ASSERT_EQ $p "some-dir/file"
            [family:windows] ASSERT_EQ $p "some-dir\\file"
        "#},
    )
    .expect("STRING binding keeps working through PATH demotion");
}

#[test]
fn expand_multi_assignment_overrides_resolve() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_script(
        &root,
        indoc! {r#"
            LET $first: STRING = "Ada"
            LET $last: STRING = "Lovelace"
            WRITE template.md "Hi \{{ env:FIRST }} \{{ env:LAST }}!"
            EXPAND template.md FIRST=$first LAST=$last
            ASSERT_CONTAINS stdout "Hi Ada Lovelace!"
        "#},
    )
    .unwrap();
}
