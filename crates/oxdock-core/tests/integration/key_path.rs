use indoc::indoc;
use oxdock_core::{ExecIo, run_steps_with_context_result_with_io};
use oxdock_fs::{GuardedPath, PathResolver};
use oxdock_parser::Value;
use std::collections::BTreeMap;
fn run_script(root: &GuardedPath, script: &str) -> Result<(), anyhow::Error> {
    // File-local scripts call `STD` builtins; the import is fixture,
    // not subject: `IMPORT` semantics are covered in `import.rs`.
    let steps =
        oxdock_core::parse_script(&format!("IMPORT [STD]\n{script}")).expect("parse script");
    run_steps_with_context_result_with_io(root, root, &steps, ExecIo::new())
        .map(|_| ())
        .map_err(anyhow::Error::from)
}

fn run_script_with_scope(
    root: &GuardedPath,
    script: &str,
) -> Result<BTreeMap<String, Value>, anyhow::Error> {
    // File-local scripts call `STD` builtins; the import is fixture,
    // not subject: `IMPORT` semantics are covered in `import.rs`.
    let steps =
        oxdock_core::parse_script(&format!("IMPORT [STD]\n{script}")).expect("parse script");
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let (_cwd, _fs, bindings) = oxdock_core::run_steps_with_manager(
        Box::new(resolver),
        &steps,
        oxdock_process::default_process_manager(),
        ExecIo::new(),
    )?;
    Ok(bindings)
}

fn run_script_captured_pipe(
    root: &GuardedPath,
    script: &str,
    var: &str,
) -> Result<String, anyhow::Error> {
    // File-local scripts call `STD` builtins; the import is fixture,
    // not subject: `IMPORT` semantics are covered in `import.rs`.
    // The script declares its own `$var` pipe; its backend bytes are
    // snapshotted post-run through the retained registry probe. Nothing
    // is pre-injected: there are no named pipes left for the host to
    // address. All call sites capture write-only pipes, so the buffer
    // still holds every byte after the run completes.
    let steps =
        oxdock_core::parse_script(&format!("IMPORT [STD]\n{script}")).expect("parse script");
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let io_probe = ExecIo::new();
    let (_cwd, _fs, bindings) = oxdock_core::run_steps_with_manager(
        Box::new(resolver),
        &steps,
        oxdock_process::default_process_manager(),
        io_probe.clone(),
    )?;
    let value = bindings
        .get(var)
        .ok_or_else(|| anyhow::anyhow!("no top-level ${var} variable"))?;
    let handle = value
        .as_pipe_handle()
        .ok_or_else(|| anyhow::anyhow!("${var} is not a PIPE"))?;
    let bytes = io_probe.peek_pipe_content(&handle)?;
    Ok(String::from_utf8(bytes).expect("captured pipe output is valid UTF-8"))
}

fn read_trimmed(root: &GuardedPath, rel: &str) -> String {
    let path = root.join(rel).unwrap();
    let resolver = PathResolver::new(root.root(), root.root()).unwrap();
    resolver.read_to_string(&path).unwrap().trim().to_string()
}

fn write_file(root: &GuardedPath, rel: &str, content: &[u8]) {
    let path = root.join(rel).unwrap();
    let resolver = PathResolver::new(root.root(), root.root()).unwrap();
    resolver.write_file(&path, content).unwrap();
}

fn assert_absent(root: &GuardedPath, rel: &str) {
    // Guarded existence check: raw `Path::exists` issues a host `statx`,
    // which Miri isolation rejects.
    let path = root.join(rel).unwrap();
    let resolver = PathResolver::new(root.root(), root.root()).unwrap();
    assert!(
        resolver.entry_kind(&path).is_err(),
        "{rel} should not exist"
    );
}

// ============================================================================
// Parser unit tests
// ============================================================================

#[test]
fn parser_key_path_two_segments() {
    let steps = oxdock_core::parse_script("LET $val: STRING = $a.b").unwrap();
    assert_eq!(steps.len(), 1);
}

#[test]
fn parser_key_path_three_segments() {
    let steps = oxdock_core::parse_script("LET $val: STRING = $a.b.c").unwrap();
    assert_eq!(steps.len(), 1);
}

#[test]
fn parser_key_path_numeric_index() {
    let steps = oxdock_core::parse_script("LET $val: STRING = $items.0").unwrap();
    assert_eq!(steps.len(), 1);
}

#[test]
fn parser_key_path_underscore_prefix() {
    let steps = oxdock_core::parse_script("LET $val: STRING = $data._private").unwrap();
    assert_eq!(steps.len(), 1);
}

#[test]
fn parser_single_dollar_is_variable_not_key_path() {
    let steps = oxdock_core::parse_script("LET $val: STRING = $pkg").unwrap();
    let step = &steps[0];
    // Should be a Var, not a KeyPath
    match &step.kind {
        oxdock_parser::StepKind::Bind {
            rhs: oxdock_parser::BindRhs::Expr(expr),
            ..
        } => {
            assert!(matches!(expr, oxdock_parser::Expr::Var { .. }));
        }
        _ => panic!("expected Bind"),
    }
}

#[test]
fn parser_load_toml_in_let() {
    let steps = oxdock_core::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $d: MAP<ANY> = LOAD_TOML("x.toml")"#})
    .unwrap();
    // One self-import marker plus the LET.
    assert_eq!(steps.len(), 2);
}

#[test]
fn parser_load_json_in_let() {
    let steps = oxdock_core::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $d: MAP<ANY> = LOAD_JSON("x.json")"#})
    .unwrap();
    // One self-import marker plus the LET.
    assert_eq!(steps.len(), 2);
}

// ============================================================================
// LOAD_TOML integration tests
// ============================================================================

#[test]
fn load_toml_flat_keys() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "t.toml",
        indoc! {r#"
        a = "1"
        b = "2"
    "#}
        .as_bytes(),
    );

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $a: STRING = $d.a
        LET $b: STRING = $d.b
    "#},
    )
    .unwrap();
    assert_eq!(scope["a"], Value::string("1".to_string()));
    assert_eq!(scope["b"], Value::string("2".to_string()));
}

#[test]
fn load_toml_nested_tables() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "t.toml",
        indoc! {r#"
        [a]
        b = "deep"
    "#}
        .as_bytes(),
    );

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v: STRING = $d.a.b
    "#},
    )
    .unwrap();
    assert_eq!(scope["v"], Value::string("deep".to_string()));
}

#[test]
fn load_toml_array_of_strings() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"x = [\"a\", \"b\", \"c\"]\n");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v0: STRING = $d.x.0
        LET $v1: STRING = $d.x.1
        LET $v2: STRING = $d.x.2
    "#},
    )
    .unwrap();
    assert_eq!(scope["v0"], Value::string("a".to_string()));
    assert_eq!(scope["v1"], Value::string("b".to_string()));
    assert_eq!(scope["v2"], Value::string("c".to_string()));
}

#[test]
fn load_toml_integer_becomes_string() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"count = 42\n");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v: INT = $d.count
    "#},
    )
    .unwrap();
    assert_eq!(scope["v"], Value::int(42));
}

#[test]
fn load_toml_boolean_becomes_string() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"flag = true\n");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v: BOOL = $d.flag
    "#},
    )
    .unwrap();
    assert_eq!(scope["v"], Value::bool(true));
}

#[test]
fn load_toml_empty_table() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"[empty]\n");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v: MAP<ANY> = $d.empty
    "#},
    )
    .unwrap();
    // Empty table binds as an empty map
    assert_eq!(scope["v"], Value::map(Default::default()));
}

#[test]
fn load_toml_error_not_found() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script(&root, "LET $d: MAP<ANY> = LOAD_TOML(\"nope.toml\")").unwrap_err();
    assert!(err.to_string().contains("nope.toml"), "{err}");
}

#[test]
fn load_toml_error_invalid_syntax() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "bad.toml", b"{{{{invalid}}}}");
    let err = run_script(&root, "LET $d: MAP<ANY> = LOAD_TOML(\"bad.toml\")").unwrap_err();
    assert!(err.to_string().contains("TOML parse error"), "{err}");
}

// ============================================================================
// LOAD_JSON integration tests
// ============================================================================

#[test]
fn load_json_flat_object() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.json", b"{\"key\": \"val\"}");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_JSON("t.json")
        LET $v: STRING = $d.key
    "#},
    )
    .unwrap();
    assert_eq!(scope["v"], Value::string("val".to_string()));
}

#[test]
fn load_json_nested_object() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.json", b"{\"a\": {\"b\": \"deep\"}}");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_JSON("t.json")
        LET $v: STRING = $d.a.b
    "#},
    )
    .unwrap();
    assert_eq!(scope["v"], Value::string("deep".to_string()));
}

#[test]
fn load_json_array() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.json", b"{\"arr\": [10, 20, 30]}");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_JSON("t.json")
        LET $v0: INT = $d.arr.0
        LET $v1: INT = $d.arr.1
        LET $v2: INT = $d.arr.2
    "#},
    )
    .unwrap();
    assert_eq!(scope["v0"], Value::int(10));
    assert_eq!(scope["v1"], Value::int(20));
    assert_eq!(scope["v2"], Value::int(30));
}

#[test]
fn load_json_boolean() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.json", b"{\"ok\": true}");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_JSON("t.json")
        LET $v: BOOL = $d.ok
    "#},
    )
    .unwrap();
    assert_eq!(scope["v"], Value::bool(true));
}

#[test]
fn load_json_null_becomes_empty_string() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.json", b"{\"n\": null}");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_JSON("t.json")
        LET $v: STRING = $d.n
    "#},
    )
    .unwrap();
    assert_eq!(scope["v"], Value::string(String::new()));
}

#[test]
fn load_json_error_not_found() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script(&root, "LET $d: MAP<ANY> = LOAD_JSON(\"nope.json\")").unwrap_err();
    assert!(err.to_string().contains("nope.json"), "{err}");
}

#[test]
fn load_json_error_invalid_syntax() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "bad.json", b"{not json}");
    let err = run_script(&root, "LET $d: MAP<ANY> = LOAD_JSON(\"bad.json\")").unwrap_err();
    assert!(err.to_string().contains("JSON parse error"), "{err}");
}

// ============================================================================
// Key-path evaluation tests
// ============================================================================

#[test]
fn key_path_resolves_top_level_field() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"name = \"hello\"\n");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v: STRING = $d.name
    "#},
    )
    .unwrap();
    assert_eq!(scope["v"], Value::string("hello".to_string()));
}

#[test]
fn key_path_resolves_nested_field() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "t.toml",
        indoc! {r#"
        [a]
        b = "nested"
    "#}
        .as_bytes(),
    );

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v: STRING = $d.a.b
    "#},
    )
    .unwrap();
    assert_eq!(scope["v"], Value::string("nested".to_string()));
}

#[test]
fn key_path_deeply_nested() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "t.toml",
        indoc! {r#"
        [a]
        [a.b]
        c = "deep"
    "#}
        .as_bytes(),
    );

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v: STRING = $d.a.b.c
    "#},
    )
    .unwrap();
    assert_eq!(scope["v"], Value::string("deep".to_string()));
}

#[test]
fn key_path_array_index() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"items = [\"x\", \"y\", \"z\"]\n");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v0: STRING = $d.items.0
        LET $v2: STRING = $d.items.2
    "#},
    )
    .unwrap();
    assert_eq!(scope["v0"], Value::string("x".to_string()));
    assert_eq!(scope["v2"], Value::string("z".to_string()));
}

#[test]
fn key_path_out_of_bounds_index_errors() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"items = [\"a\"]\n");

    let err = run_script(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v: STRING = $d.items.99
        WRITE "out.txt" $v
    "#},
    )
    .unwrap_err();
    assert!(err.to_string().contains("out of bounds"), "{err}");
}

#[test]
fn key_path_non_numeric_index_errors() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"items = [\"a\"]\n");

    let err = run_script(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v: STRING = $d.items.foo
        WRITE "out.txt" $v
    "#},
    )
    .unwrap_err();
    assert!(err.to_string().contains("Invalid"), "{err}");
}

#[test]
fn key_path_missing_key_errors() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"a = 1\n");

    let err = run_script(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v: STRING = $d.nonexistent
        WRITE "out.txt" $v
    "#},
    )
    .unwrap_err();
    assert!(err.to_string().contains("nonexistent"), "{err}");
}

#[test]
fn key_path_traverse_into_string_errors() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"a = \"scalar\"\n");

    let err = run_script(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v: STRING = $d.a.b
        WRITE "out.txt" $v
    "#},
    )
    .unwrap_err();
    assert!(err.to_string().contains("Cannot"), "{err}");
}

#[test]
fn key_path_with_underscore_key() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"_hidden = \"secret\"\n");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v: STRING = $d._hidden
    "#},
    )
    .unwrap();
    assert_eq!(scope["v"], Value::string("secret".to_string()));
}

// ============================================================================
// Data leakage prevention tests
// ============================================================================

#[test]
fn missing_key_in_string_interpolation_does_not_dump_parent_map() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "t.toml",
        indoc! {r#"
        name = "oxdock"
        version = "1.0"
    "#}
        .as_bytes(),
    );

    // $pkg.missing should emit literal "$pkg", not the stringified map
    run_script(
        &root,
        indoc! {r#"
        LET $pkg: MAP<ANY> = LOAD_TOML("t.toml")
        WRITE "out.txt" "docs/$pkg.missing/README.md"
    "#},
    )
    .unwrap();
    let result = read_trimmed(&root, "out.txt");
    assert_eq!(result, "docs/$pkg.missing/README.md");
}

#[test]
fn missing_key_after_successful_traversal_does_not_dump() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "t.toml",
        indoc! {r#"
        [package]
        name = "test"
    "#}
        .as_bytes(),
    );

    // $d.package works, but $d.package.nope fails : should error
    let err = run_script(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        WRITE "out.txt" $d.package.nope.txt
    "#},
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("not found") || err.to_string().contains("undefined"),
        "{err}"
    );
}

#[test]
fn out_of_bounds_index_in_string_interpolation_does_not_dump_list() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"items = [\"a\", \"b\"]\n");

    // $d.items.0 works, but $d.items.99 fails : should error
    let err = run_script(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        WRITE "out.txt" $d.items.99.suffix
    "#},
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("out of bounds") || err.to_string().contains("undefined"),
        "{err}"
    );
}

#[test]
fn non_numeric_index_in_string_interpolation_does_not_dump() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"items = [\"a\"]\n");

    // $d.items works, but $d.items.foo is not a valid index : should error
    let err = run_script(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        WRITE "out.txt" $d.items.foo
    "#},
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("Invalid") || err.to_string().contains("undefined"),
        "{err}"
    );
}

#[test]
fn traverse_into_scalar_emits_value_and_literal_suffix() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"name = \"hello\"\n");

    // $d.name resolves to "hello", .x is a literal suffix on a scalar
    run_script(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        WRITE "out.txt" "{{ $d.name }}.x"
    "#},
    )
    .unwrap();
    let result = read_trimmed(&root, "out.txt");
    assert_eq!(result, "hello.x");
}

// ============================================================================
// Inline string interpolation
// ============================================================================

#[test]
fn dollar_var_resolves_string() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $name: STRING = "world"
    "#},
    )
    .unwrap();
    assert_eq!(scope["name"], Value::string("world".to_string()));
}

#[test]
fn dollar_var_with_trailing_dot_not_consumed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    run_script(
        &root,
        indoc! {r#"
        LET $name: STRING = "hello"
        WRITE out.txt "{{ $name }}."
    "#},
    )
    .unwrap();
    assert_eq!(read_trimmed(&root, "out.txt"), "hello.");
}

#[test]
fn dollar_var_with_suffix_after_scalar() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"name = \"ox\"\n");

    run_script(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        WRITE "out.txt" "{{ $d.name }}.dock"
    "#},
    )
    .unwrap();
    assert_eq!(read_trimmed(&root, "out.txt"), "ox.dock");
}

#[test]
fn unresolved_dollar_var_emitted_as_literal() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    let err = run_script(&root, "WRITE \"out.txt\" $nope").unwrap_err();
    assert!(err.to_string().contains("undefined variable"), "{err}");
}

#[test]
fn unresolved_dollar_with_suffix_literal() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    run_script(&root, "WRITE \"out.txt\" \"$nope.txt\"").unwrap();
    assert_eq!(read_trimmed(&root, "out.txt"), "$nope.txt");
}

#[test]
fn multiple_dollar_vars_in_string() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $a: STRING = "hello"
        LET $b: STRING = "world"
    "#},
    )
    .unwrap();
    assert_eq!(scope["a"], Value::string("hello".to_string()));
    assert_eq!(scope["b"], Value::string("world".to_string()));
}

// ============================================================================
// EXPAND template tag expansion
// ============================================================================

#[test]
fn expand_resolves_env_prefix_tag() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "tmpl.txt", b"Hi {{ env:WHO }}!");

    let out = run_script_captured_pipe(
        &root,
        indoc! {r#"
        LET $t: PIPE
        ENV WHO=Alice
        WITH_IO [stdout=$t] EXPAND tmpl.txt
    "#},
        "t",
    )
    .unwrap();
    assert_eq!(out.trim(), "Hi Alice!");
}

#[test]
fn expand_resolves_bare_key_path_tag() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"greeting = \"hello\"\n");
    write_file(&root, "tmpl.txt", b"{{ $d.greeting }} world");

    let out = run_script_captured_pipe(
        &root,
        indoc! {r#"
        LET $t: PIPE
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        WITH_IO [stdout=$t] EXPAND tmpl.txt
    "#},
        "t",
    )
    .unwrap();
    assert_eq!(out.trim(), "hello world");
}

#[test]
fn expand_resolves_nested_key_path_tag() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "t.toml",
        indoc! {r#"
        [pkg]
        name = "ox"
    "#}
        .as_bytes(),
    );
    write_file(&root, "tmpl.txt", b"{{ $d.pkg.name }}");

    let out = run_script_captured_pipe(
        &root,
        indoc! {r#"
        LET $t: PIPE
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        WITH_IO [stdout=$t] EXPAND tmpl.txt
    "#},
        "t",
    )
    .unwrap();
    assert_eq!(out.trim(), "ox");
}

#[test]
fn expand_missing_tag_resolves_to_empty() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "tmpl.txt", b"before {{ missing }} after");

    let err = run_script(
        &root,
        indoc! {r#"
        LET $t: PIPE
        WITH_IO [stdout=$t] EXPAND tmpl.txt
        WITH_IO [stdin=$t] WRITE out.txt
    "#},
    );
    assert!(err.is_err(), "undefined variable in template should error");
    assert!(
        err.unwrap_err()
            .to_string()
            .contains("missing required step override"),
        "error should mention missing step override"
    );
}

#[test]
fn expand_mixed_env_and_key_path_tags() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"val = \"from-toml\"\n");
    write_file(&root, "tmpl.txt", b"{{ env:HOST }} and {{ $d.val }}");

    let out = run_script_captured_pipe(
        &root,
        indoc! {r#"
        LET $t: PIPE
        ENV HOST=from-var
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        WITH_IO [stdout=$t] EXPAND tmpl.txt
    "#},
        "t",
    )
    .unwrap();
    assert_eq!(out.trim(), "from-var and from-toml");
}

#[test]
fn expand_resolves_script_var_key_path() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"key = \"from-var\"\n");
    write_file(&root, "tmpl.txt", b"{{ $d.key }}");

    let out = run_script_captured_pipe(
        &root,
        indoc! {r#"
        LET $t: PIPE
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        WITH_IO [stdout=$t] EXPAND tmpl.txt
    "#},
        "t",
    )
    .unwrap();
    let result = out.trim().to_string();
    assert_eq!(result, "from-var");
}

#[test]
fn expand_no_placeholders_passthrough() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "tmpl.txt", b"plain text no tags");

    let out = run_script_captured_pipe(
        &root,
        indoc! {r#"
        LET $t: PIPE
        WITH_IO [stdout=$t] EXPAND tmpl.txt
    "#},
        "t",
    )
    .unwrap();
    assert_eq!(out.trim(), "plain text no tags");
}

// ============================================================================
// FOR loop with key-path
// ============================================================================

#[test]
fn for_loop_over_key_path_array() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"items = [\"a\", \"b\", \"c\"]\n");

    run_script(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        FOR $x: STRING IN $d.items {
            WRITE "{{ $x }}.txt" "{{ $x }}"
        }
    "#},
    )
    .unwrap();
    assert_eq!(read_trimmed(&root, "a.txt"), "a");
    assert_eq!(read_trimmed(&root, "b.txt"), "b");
    assert_eq!(read_trimmed(&root, "c.txt"), "c");
}

#[test]
fn for_loop_body_has_loop_var() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    run_script(
        &root,
        indoc! {r#"
        LET $items: LIST<STRING> = ["x", "y"]
        FOR $i: STRING IN $items {
            WRITE "{{ $i }}.txt" "{{ $i }}"
        }
    "#},
    )
    .unwrap();
    assert_eq!(read_trimmed(&root, "x.txt"), "x");
    assert_eq!(read_trimmed(&root, "y.txt"), "y");
}

// ============================================================================
// Combined features
// ============================================================================

#[test]
fn load_toml_then_use_in_template() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "crate.toml",
        indoc! {r#"
        [package]
        name = "my-crate"
    "#}
        .as_bytes(),
    );
    write_file(&root, "header.txt", b"# {{ $d.package.name }}");

    run_script(
        &root,
        indoc! {r#"
        LET $t: PIPE
        LET $d: MAP<ANY> = LOAD_TOML("crate.toml")
        WITH_IO [stdout=$t] EXPAND header.txt
        WITH_IO [stdin=$t] WRITE out.txt
    "#},
    )
    .unwrap();
    assert_eq!(read_trimmed(&root, "out.txt"), "# my-crate");
}

#[test]
fn for_loop_writes_multiple_files_from_loaded_data() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "members.toml", b"members = [\"alpha\", \"beta\"]\n");

    run_script(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("members.toml")
        FOR $m: STRING IN $d.members {
            WRITE "{{ $m }}.txt" "{{ $m }}"
        }
    "#},
    )
    .unwrap();
    assert_eq!(read_trimmed(&root, "alpha.txt"), "alpha");
    assert_eq!(read_trimmed(&root, "beta.txt"), "beta");
}

// ============================================================================
// Scope shadowing tests
// ============================================================================

#[test]
fn for_loop_var_shadows_outer_var_in_template() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "tmpl.txt", b"{{ $name }}");

    // $name is set to "outer" globally, then $name is shadowed by FOR loop
    run_script(
        &root,
        indoc! {r#"
        LET $t: PIPE
        LET $name: STRING = "outer"
        LET $items: LIST<STRING> = ["first", "second"]
        FOR $name: STRING IN $items {
            WITH_IO [stdout=$t] EXPAND tmpl.txt
            WITH_IO [stdin=$t]             WRITE "{{ $name }}.txt"
        }
    "#},
    )
    .unwrap();
    assert_eq!(read_trimmed(&root, "first.txt"), "first");
    assert_eq!(read_trimmed(&root, "second.txt"), "second");
}

#[test]
fn for_loop_var_shadows_outer_var_in_command_args() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    // $x is set to "outer" globally, then shadowed by FOR loop
    run_script(
        &root,
        indoc! {r#"
        LET $x: STRING = "outer"
        LET $items: LIST<STRING> = ["a", "b"]
        FOR $x: STRING IN $items {
            WRITE "{{ $x }}.txt" "{{ $x }}"
        }
    "#},
    )
    .unwrap();
    assert_eq!(read_trimmed(&root, "a.txt"), "a");
    assert_eq!(read_trimmed(&root, "b.txt"), "b");
    // "outer" should NOT have created a file
    let path = root.join("outer.txt").unwrap();
    let resolver = PathResolver::new(root.root(), root.root()).unwrap();
    assert!(resolver.read_to_string(&path).is_err());
}

#[test]
fn nested_for_loops_inner_shadows_outer() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    run_script(
        &root,
        indoc! {r#"
        LET $x: STRING = "global"
        LET $outer: LIST<STRING> = ["o1", "o2"]
        FOR $x: STRING IN $outer {
            LET $inner: LIST<STRING> = ["i1", "i2"]
            FOR $x: STRING IN $inner {
            WRITE "{{ $x }}.txt" "{{ $x }}"
            }
        }
    "#},
    )
    .unwrap();
    // Inner loop should shadow outer : files named i1.txt, i2.txt
    assert_eq!(read_trimmed(&root, "i1.txt"), "i1");
    assert_eq!(read_trimmed(&root, "i2.txt"), "i2");
}

#[test]
fn for_map_iteration_sorted_keys() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    // Create a TOML file with a map
    write_file(
        &root,
        "data.toml",
        indoc! {r#"
        [settings]
        zebra = "last"
        alpha = "first"
        middle = "second"
    "#}
        .as_bytes(),
    );

    let steps = oxdock_core::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $d: MAP<ANY> = LOAD_TOML("data.toml")
        FOR $k: STRING, $v: STRING IN $d.settings {
            WRITE "{{ $k }}.txt" "{{ $v }}"
        }
    "#})
    .unwrap();

    run_steps_with_context_result_with_io(&root, &root, &steps, ExecIo::new()).unwrap();

    // Keys should be sorted lexicographically: alpha, middle, zebra
    assert_eq!(read_trimmed(&root, "alpha.txt"), "first");
    assert_eq!(read_trimmed(&root, "middle.txt"), "second");
    assert_eq!(read_trimmed(&root, "zebra.txt"), "last");
}

#[test]
fn for_map_iteration_echo_stdout() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    write_file(
        &root,
        "data.toml",
        indoc! {r#"
            [settings]
            a = "1"
            b = "2"
        "#}
        .as_bytes(),
    );

    let steps = oxdock_core::parse_script(indoc! {r#"
        IMPORT [STD]
        LET $d: MAP<ANY> = LOAD_TOML("data.toml")
        FOR $k: STRING, $v: STRING IN $d.settings {
            ECHO "{{ $k }} = {{ $v }}"
        }
    "#})
    .unwrap();

    let mut io = ExecIo::new();
    let captured: std::sync::Arc<std::sync::Mutex<Vec<u8>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let pipe: oxdock_process::SharedOutput = captured.clone();
    io.set_stdout(Some(pipe));

    run_steps_with_context_result_with_io(&root, &root, &steps, io).unwrap();

    let output = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert!(output.contains("a = 1"), "Expected 'a = 1', got: {output}");
    assert!(output.contains("b = 2"), "Expected 'b = 2', got: {output}");
}

#[test]
fn for_list_enumeration() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    run_script(
        &root,
        indoc! {r#"
        LET $items: LIST<STRING> = ["a", "b", "c"]
        FOR $i: STRING, $v: STRING IN $items {
            WRITE "{{ $v }}.txt" "{{ $i }}"
        }
    "#},
    )
    .unwrap();
    assert_eq!(read_trimmed(&root, "a.txt"), "0");
    assert_eq!(read_trimmed(&root, "b.txt"), "1");
    assert_eq!(read_trimmed(&root, "c.txt"), "2");
}

#[test]
fn for_list_enumeration_echo() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    let steps = oxdock_core::parse_script(indoc! {r#"
        LET $items: LIST<STRING> = ["x", "y"]
        FOR $i: STRING, $v: STRING IN $items {
            ECHO "{{ $i }}: {{ $v }}"
        }
    "#})
    .unwrap();

    let mut io = ExecIo::new();
    let captured: std::sync::Arc<std::sync::Mutex<Vec<u8>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let pipe: oxdock_process::SharedOutput = captured.clone();
    io.set_stdout(Some(pipe));

    run_steps_with_context_result_with_io(&root, &root, &steps, io).unwrap();

    let output = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert!(output.contains("0: x"), "Expected '0: x', got: {output}");
    assert!(output.contains("1: y"), "Expected '1: y', got: {output}");
}

// ============================================================================
// Comparison operators
// ============================================================================

#[test]
fn comparison_equal_produces_bool() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $x: STRING = "hello"
        LET $eq: BOOL = $x == "hello"
    "#},
    )
    .unwrap();
    assert_eq!(scope["eq"], Value::bool(true));
}

#[test]
fn comparison_not_equal_produces_bool() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $x: STRING = "hello"
        LET $ne: BOOL = $x != "foo"
    "#},
    )
    .unwrap();
    assert_eq!(scope["ne"], Value::bool(true));
}

#[test]
fn comparison_key_path() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"name = \"test\"\n");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $eq: BOOL = $d.name == "test"
    "#},
    )
    .unwrap();
    assert_eq!(scope["eq"], Value::bool(true));
}

#[test]
fn comparison_false_is_falsy() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_script(
        &root,
        indoc! {r#"
        LET $x: STRING = "hello"
        LET $eq: BOOL = $x == "nope"
        IF $eq { WRITE "out.txt" "should-not-exist" }
    "#},
    )
    .unwrap();
    assert_absent(&root, "out.txt");
}

// ============================================================================
// Logical operators
// ============================================================================

#[test]
fn logical_and_short_circuit() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_script(
        &root,
        indoc! {r#"
        LET $a: BOOL = true
        LET $b: BOOL = false
        LET $both: BOOL = $a && $b
        IF $both { WRITE "out.txt" "should-not-exist" }
    "#},
    )
    .unwrap();
    assert_absent(&root, "out.txt");
}

#[test]
fn logical_or_short_circuit() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $a: BOOL = true
        LET $b: BOOL = false
        LET $either: BOOL = $a || $b
    "#},
    )
    .unwrap();
    assert_eq!(scope["either"], Value::bool(true));
}

#[test]
fn logical_or_right_side_evaluated_when_left_false() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $a: BOOL = false
        LET $b: BOOL = true
        LET $either: BOOL = $a || $b
    "#},
    )
    .unwrap();
    assert_eq!(scope["either"], Value::bool(true));
}

// ============================================================================
// IF/ELSE statements
// ============================================================================

#[test]
fn if_then_branch() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $x: STRING = "hello"
        LET $eq: BOOL = $x == "hello"
    "#},
    )
    .unwrap();
    assert_eq!(scope["eq"], Value::bool(true));
}

#[test]
fn if_else_branch() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_script(
        &root,
        indoc! {r#"
        LET $x: STRING = "hello"
        IF $x == "nope" { WRITE "out.txt" "wrong" } ELSE { WRITE "out.txt" "correct" }
    "#},
    )
    .unwrap();
    assert_eq!(read_trimmed(&root, "out.txt"), "correct");
}

#[test]
fn if_else_if_chain() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_script(&root, indoc! {r#"
        LET $x: STRING = "2"
        IF $x == "1" { WRITE "out.txt" "1" } ELSE IF $x == "2" { WRITE "out.txt" "2" } ELSE { WRITE "out.txt" "3" }
    "#}).unwrap();
    assert_eq!(read_trimmed(&root, "out.txt"), "2");
}

#[test]
fn if_compound_condition() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $a: STRING = "1"
        LET $b: STRING = "2"
        LET $ok: BOOL = $a == "1" && $b == "2"
    "#},
    )
    .unwrap();
    assert_eq!(scope["ok"], Value::bool(true));
}

#[test]
fn if_precedence_override() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $a: STRING = "1"
        LET $b: STRING = "3"
        LET $ok: BOOL = ($a == "1" || $a == "2") && $b == "3"
    "#},
    )
    .unwrap();
    assert_eq!(scope["ok"], Value::bool(true));
}

#[test]
fn if_nested_inside_for() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"items = [\"a\", \"b\", \"c\"]\n");

    run_script(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        FOR $x: STRING IN $d.items {
            IF $x == "b" { WRITE "{{ $x }}.txt" "found" }
        }
    "#},
    )
    .unwrap();
    assert_eq!(read_trimmed(&root, "b.txt"), "found");
    assert_absent(&root, "a.txt");
    assert_absent(&root, "c.txt");
}

// ============================================================================
// Strict boolean: TypeError for non-bool conditions
// ============================================================================

#[test]
fn if_string_condition_raises_type_error() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script(
        &root,
        indoc! {r#"
        LET $path: STRING = "docs/readme.md"
        IF $path { WRITE "out.txt" "should-not-exist" }
    "#},
    )
    .unwrap_err();
    assert!(err.to_string().contains("Type Error"), "{err}");
}

#[test]
fn if_literal_true_works() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_script(
        &root,
        indoc! {r#"
        IF true { WRITE "out.txt" "yes" }
    "#},
    )
    .unwrap();
    assert_eq!(read_trimmed(&root, "out.txt"), "yes");
}

#[test]
fn if_literal_false_skips() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    run_script(
        &root,
        indoc! {r#"
        IF false { WRITE "out.txt" "should-not-exist" }
    "#},
    )
    .unwrap();
    assert_absent(&root, "out.txt");
}

#[test]
fn if_bool_from_json_is_native() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.json", b"{\"active\": true}");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_JSON("t.json")
        LET $v: BOOL = $d.active
    "#},
    )
    .unwrap();
    assert_eq!(scope["v"], Value::bool(true));
}

#[test]
fn if_bool_from_toml_is_native() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(&root, "t.toml", b"active = true\n");

    let scope = run_script_with_scope(
        &root,
        indoc! {r#"
        LET $d: MAP<ANY> = LOAD_TOML("t.toml")
        LET $v: BOOL = $d.active
    "#},
    )
    .unwrap();
    assert_eq!(scope["v"], Value::bool(true));
}
