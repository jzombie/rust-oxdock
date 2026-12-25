//! End-to-end proof that host-defined types ride the same host export macros as
//! host-defined functions, registered through the `Engine` facade: a
//! `#[oxdock_type]` payload plus `#[oxdock_func]` markers flow through `LET`
//! declarations, host function arguments and returns, interpolation, and
//! `TYPES()`.

use indoc::indoc;
use oxdock_core::{
    DryRunInput, Engine, EngineOutput, Field, HostModule, HostRegistration, LiteralTypeEntry,
    OxDockFn, OxDockLiteralEnum, OxDockType, RecordSchema, STD_MODULE_NAME, TypeTag, Value,
    compile_graph_with_fs_modules_and_entry, dry_run_listing,
};
use oxdock_diagnostics::{Diagnostic, DiagnosticResult};
use oxdock_fs::{GuardedPath, GuardedTempDir, PathResolver, WorkspaceFs};
use oxdock_func_macro::{oxdock_enum, oxdock_func, oxdock_type};
use oxdock_process::{MockProcessManager, ProcessManager};
use std::fmt;

/// Walk one `Diagnostic` source chain for a needle: wrappers render
/// one layer only, so gating reasons (inner `unknown type`) live
/// down-chain, never in the outer message.
fn diagnostic_chain_contains(err: &Diagnostic, needle: &str) -> bool {
    let mut current: Option<&dyn std::error::Error> = Some(err);
    while let Some(node) = current {
        if node.to_string().contains(needle) {
            return true;
        }
        current = std::error::Error::source(node);
    }
    false
}

/// Opaque label type.
///
/// The annotated struct IS the payload: the macro derives monomorphic heap
/// adapters over `Tag`, the same derivation the startup-registered types use.
#[oxdock_type(name = "TAG")]
#[derive(Debug, Clone, PartialEq)]
struct Tag(String);

impl fmt::Display for Tag {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "tag:{}", self.0)
    }
}

/// Mint one opaque label.
#[oxdock_func(pure)]
fn make_tag() -> DiagnosticResult<Value> {
    Ok(Value::mint_heap(Tag::descriptor(), Tag("demo".to_string())))
}

/// Read the payload back out through a descriptor-checked typed read.
#[oxdock_func(pure, returns = TypeTag::String)]
fn read_tag(val: Value) -> DiagnosticResult<Value> {
    let Some(tag) = val.read_heap::<Tag>(Tag::descriptor()) else {
        return Err(Diagnostic::new(
            "test.tag.expects_tag",
            "READ_TAG() expects an opaque TAG value".to_string(),
            Diagnostic::make_fields(&[]),
        ));
    };
    Ok(Value::string(tag.0.clone()))
}

fn run_with_tag_hosts(root: &GuardedPath, script: &str) -> Result<(), anyhow::Error> {
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![Tag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    Ok(engine.run_script(root, script).map(|_| ())?)
}

/// Two sibling host-owned label types for import-scope tests: same
/// registration shape as `TAG`, distinct names so `TYPES()` can list
/// one without the other.
#[oxdock_type(name = "T1")]
#[derive(Debug, Clone, PartialEq)]
struct H1(String);

impl fmt::Display for H1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "h1:{}", self.0)
    }
}

#[oxdock_type(name = "T2")]
#[derive(Debug, Clone, PartialEq)]
struct H2(String);

impl fmt::Display for H2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "h2:{}", self.0)
    }
}

fn engine_with_two_host_types() -> Engine<oxdock_process::DefaultProcessManager> {
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![H1::descriptor(), H2::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    engine
}

/// Explicit `IMPORT [TYPE TAG FROM "TEST"]` documents the host
/// dependency the same way script harvests do: the import validates the
/// type resolves globally and records no file. Bare `LET $t: TAG` keeps
/// working with or without the explicit line (host types stay global),
/// but the explicit form fails fast on typos.
#[test]
fn host_type_explicit_import_validates_globally() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD, TEST]
        IMPORT [TYPE TAG FROM "TEST"]
        LET $t: TAG = MAKE_TAG()
        LET $s: STRING = READ_TAG($t)
        WRITE tag.txt "{{ $s }}"
    "#};
    run_with_tag_hosts(&root, script).expect("host TYPE harvest runs");
    assert_eq!(read_trimmed(&root.join("tag.txt").unwrap()), "demo");

    let err = run_with_tag_hosts(
        &root,
        indoc! {r#"
            IMPORT [STD, TEST]
            IMPORT [TYPE NOPE FROM "TEST"]
        "#},
    )
    .expect_err("unknown host TYPE must fail");
    assert!(err.to_string().contains("has no such TYPE `NOPE`"), "{err}");
}

/// `TYPES()` lists exactly the executed harvest subset: an
/// env-skipped `IMPORT [TYPE T1, TYPE T2 FROM "TEST"]` followed by
/// `IMPORT [TYPE T1 FROM "TEST"]` lists `T1` without leaking `T2`.
/// Subset site matching would light the skipped site and expose
/// the unimported name.
#[test]
fn types_lists_only_executed_subset_harvest() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    engine_with_two_host_types()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                ENV OXDOCK_SKIP = ""
                [env:OXDOCK_SKIP] IMPORT [TYPE T1, TYPE T2 FROM "TEST"]
                IMPORT [TYPE T1 FROM "TEST"]
                LET $names: LIST<STRING> = TYPES()
                WRITE names.txt "{{ $names }}"
            "#},
        )
        .expect("TYPES runs");
    let listed = read_trimmed(&root.join("names.txt").unwrap());
    assert!(listed.contains("T1"), "executed harvest listed: {listed}");
    assert!(
        !listed.contains("T2"),
        "unexecuted harvest stays hidden: {listed}"
    );
}

/// `TYPES()` hides function-local harvests from same-unit callees
/// and after return: `CALLER()` importing `TYPE TAG FROM TEST` (at
/// its top level and inside a block) sees `TAG`, while `CALLEE()`
/// and the top level after both calls do not.
#[test]
fn types_hide_function_local_harvests() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_with_tag_hosts(
        &root,
        indoc! {r#"
            IMPORT [STD]
            FUNC CALLER(): STRING {
                IMPORT [TYPE TAG FROM TEST]
                LET $names: LIST<STRING> = TYPES()
                ASSERT_CONTAINS $names "TAG"
                RETURN "ok"
            }
            FUNC CALLER_BLOCK(): STRING {
                LET $go: BOOL = true
                IF $go {
                    IMPORT [TYPE TAG FROM TEST]
                    LET $names: LIST<STRING> = TYPES()
                    ASSERT_CONTAINS $names "TAG"
                }
                RETURN "ok"
            }
            FUNC CALLER_EARLY(): STRING {
                [bool:true] {
                    IMPORT [TYPE TAG FROM TEST]
                    LET $names: LIST<STRING> = TYPES()
                    ASSERT_CONTAINS $names "TAG"
                    RETURN "ok"
                }
                RETURN "unreached"
            }
            FUNC CALLEE(): STRING {
                LET $names: LIST<STRING> = TYPES()
                WRITE callee.txt "{{ $names }}"
                RETURN "ok"
            }
            LET $a: STRING = CALLER()
            LET $b: STRING = CALLER_BLOCK()
            LET $e: STRING = CALLER_EARLY()
            LET $c: STRING = CALLEE()
            LET $names: LIST<STRING> = TYPES()
            WRITE top.txt "{{ $names }}"
        "#},
    )
    .expect("function-local harvests stay scoped");
    let callee = read_trimmed(&root.join("callee.txt").unwrap());
    assert!(
        !callee.contains("TAG"),
        "callee hides CALLER harvest: {callee}"
    );
    let top = read_trimmed(&root.join("top.txt").unwrap());
    assert!(!top.contains("TAG"), "top hides returned harvest: {top}");
}

fn guard_root(temp: &GuardedTempDir) -> GuardedPath {
    temp.as_guarded_path().clone()
}

/// One host-owned record shape for the alias-collision proof below.
fn emp_fields() -> std::sync::Arc<[Field]> {
    std::sync::Arc::from([Field {
        name: "name".to_string(),
        ty: TypeTag::String,
        docs: "",
        optional: false,
        default: None,

        alias: None,
    }])
}

/// Second host-owned shape under the same bare name: distinct field
/// so cross-module coexistence proves qualified isolation.
fn emp_other_fields() -> std::sync::Arc<[Field]> {
    std::sync::Arc::from([Field {
        name: "title".to_string(),
        ty: TypeTag::String,
        docs: "",
        optional: false,
        default: None,

        alias: None,
    }])
}

fn read_trimmed(path: &GuardedPath) -> String {
    let resolver = PathResolver::new(path.root(), path.root()).unwrap();
    resolver
        .read_to_string(path)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn write_lib(root: &GuardedPath, rel: &str, contents: &str) {
    let resolver = PathResolver::new(root.as_path(), root.as_path()).unwrap();
    let path = root.join(rel).unwrap();
    resolver.write_file(&path, contents.as_bytes()).unwrap();
}

/// File-private `TYPE`s never leak through `TYPES()` or errors: an
/// unexported `PRIVATE_T` in an imported `.oxfile` stays invisible to
/// the importer even though the closure built its table.
#[test]
fn private_alias_never_leaks_into_importer_types() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE PRIVATE_T = MAP<x: STRING>
            TYPE PUBLIC_T = MAP<y: STRING>
            FUNC MK($y: STRING): STRING {
                LET $t: PUBLIC_T = {y: $y}
                RETURN $t.y
            }
            EXPORT [TYPE PUBLIC_T, FUNC MK]
        "#},
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT ["lib.oxfile" AS L]
                LET $names: LIST<STRING> = TYPES()
                WRITE out.txt "{{ $names }}"
            "#},
        )
        .expect("TYPES lists");
    let listed = read_trimmed(&root.join("out.txt").unwrap());
    assert!(
        !listed.contains("PRIVATE_T"),
        "private alias must not leak via TYPES(): got {listed}"
    );
    assert!(
        !listed.contains("PUBLIC_T") && !listed.contains("L::PUBLIC_T"),
        "importer-local TYPES() stays scoped (PUBLIC_T needs L:: prefix): got {listed}"
    );
    // Direct use of the private name fails closed naming only visible names.
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT ["lib.oxfile" AS L]
                LET $x: PRIVATE_T = {x: "a"}
            "#},
        )
        .expect_err("private bare use must fail");
    assert!(
        !err.to_string().contains("PRIVATE_T; known types")
            || err.to_string().contains("unknown type"),
        "private use fails closed: {err}"
    );
}

/// Full imports namespace types: `["d" AS D]` and `["e" AS E]` can
/// both export `THING` with different shapes. Each file's body
/// checks against its own defs, qualified references resolve, and
/// nothing bare leaks between them.
#[test]
fn aliased_same_name_types_coexist_per_file() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "d.oxfile",
        indoc! {r#"
            TYPE THING = MAP<x: STRING>
            FUNC MK($x: STRING): STRING {
                LET $t: THING = {x: $x}
                RETURN $t.x
            }
            EXPORT [TYPE THING, FUNC MK]
        "#},
    );
    write_lib(
        &root,
        "e.oxfile",
        indoc! {r#"
            TYPE THING = MAP<y: STRING>
            FUNC MK($y: STRING): STRING {
                LET $t: THING = {y: $y}
                RETURN $t.y
            }
            EXPORT [TYPE THING, FUNC MK]
        "#},
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT ["d.oxfile" AS D]
                IMPORT ["e.oxfile" AS E]
                LET $a: STRING = D::MK("a")
                LET $b: STRING = E::MK("b")
                LET $t: D::THING = {x: "q"}
                WRITE out.txt "{{ $a }} {{ $b }} {{ $t.x }}"
            "#},
        )
        .expect("same-name types coexist namespaced");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "a b q");
    // Reversed import order behaves identically: scoping is per-file,
    // never last-wins, so order cannot change the result.
    let temp_rev = GuardedPath::tempdir().unwrap();
    let root_rev = guard_root(&temp_rev);
    for (rel, contents) in [
        (
            "d.oxfile",
            indoc! {r#"
                TYPE THING = MAP<x: STRING>
                FUNC MK($x: STRING): STRING {
                    LET $t: THING = {x: $x}
                    RETURN $t.x
                }
                EXPORT [TYPE THING, FUNC MK]
            "#},
        ),
        (
            "e.oxfile",
            indoc! {r#"
                TYPE THING = MAP<y: STRING>
                FUNC MK($y: STRING): STRING {
                    LET $t: THING = {y: $y}
                    RETURN $t.y
                }
                EXPORT [TYPE THING, FUNC MK]
            "#},
        ),
    ] {
        write_lib(&root_rev, rel, contents);
    }
    Engine::new()
        .run_script(
            &root_rev,
            indoc! {r#"
                IMPORT ["e.oxfile" AS E]
                IMPORT ["d.oxfile" AS D]
                LET $a: STRING = D::MK("a")
                LET $b: STRING = E::MK("b")
                WRITE out.txt "{{ $a }} {{ $b }}"
            "#},
        )
        .expect("reversed import order behaves identically");
    assert_eq!(read_trimmed(&root_rev.join("out.txt").unwrap()), "a b");
}

/// Bare harvests of the same name with different targets fail loud
/// naming both files instead of silently picking one.
#[test]
fn bare_harvest_type_collision_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "d.oxfile",
        indoc! {r#"
            TYPE THING = MAP<x: STRING>
            EXPORT [TYPE THING]
        "#},
    );
    write_lib(
        &root,
        "e.oxfile",
        indoc! {r#"
            TYPE THING = MAP<y: STRING>
            EXPORT [TYPE THING]
        "#},
    );
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [TYPE THING FROM "d.oxfile"]
                IMPORT [TYPE THING FROM "e.oxfile"]
                ECHO "ok"
            "#},
        )
        .expect_err("different-target harvest collision must fail");
    assert!(
        err.to_string().contains("collides"),
        "collision names the conflict: {err}"
    );
}
/// Nothing bare leaks from an aliased import: `["d" AS D]` exposes
/// `D::THING` only. A bare `THING` in the importer fails naming the
/// unknown type.
#[test]
fn aliased_import_exposes_types_only_qualified() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "d.oxfile",
        indoc! {r#"
            TYPE THING = MAP<x: STRING>
            FUNC MK($x: STRING): STRING {
                LET $t: THING = {x: $x}
                RETURN $t.x
            }
            EXPORT [TYPE THING, FUNC MK]
        "#},
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT ["d.oxfile" AS D]
                LET $t: D::THING = {x: "hi"}
                LET $y: STRING = D::MK("yo")
                WRITE out.txt "{{ $t.x }} {{ $y }}"
            "#},
        )
        .expect("qualified type resolves");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "hi yo");
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT ["d.oxfile" AS D]
                LET $t: THING = {x: "hi"}
                WRITE out2.txt "nope"
            "#},
        )
        .expect_err("bare use of an aliased import must fail");
    assert!(
        err.to_string().contains("unknown type `THING`"),
        "bare name stays unknown: {err}"
    );
}

/// A library's own TYPE harvest satisfies its own file: importing
/// `lib.oxfile` (which harvests POINT from `types.oxfile`) needs no
/// entry-side TYPE import, neither for the import gate nor when its
/// functions run.
#[test]
fn aliased_file_own_type_harvest_covers_signatures_and_bodies() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "types.oxfile",
        indoc! {r#"
            TYPE POINT = MAP<x: STRING, y?: STRING>
            EXPORT [TYPE POINT]
        "#},
    );
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            IMPORT [TYPE POINT FROM "types.oxfile"]
            FUNC MAKE($x: STRING): STRING {
                LET $p: POINT = {x: $x}
                RETURN $p.x
            }
            FUNC SHOW($p: POINT): STRING {
                RETURN $p.x
            }
            EXPORT [MAKE, SHOW]
        "#},
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT ["lib.oxfile" AS L]
                LET $y: STRING = L::MAKE("hi")
                LET $z: STRING = L::SHOW({x: "yo"})
                WRITE out.txt "{{ $y }}::{{ $z }}"
            "#},
        )
        .expect("own harvest covers validation and execution");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "hi::yo");
}

#[test]
fn custom_type_flows_through_declare_and_hosts() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD, TEST]
        LET $t: TAG = MAKE_TAG()
        LET $s: STRING = READ_TAG($t)
        WRITE tag.txt "{{ $s }}::{{ $t }}"
        LET $ts: LIST<STRING> = TYPES()
        WRITE types.txt "{{ $ts }}"
        LET $td: MAP<name: STRING, summary: STRING, docs: STRING> = TYPE_DESCRIBE("TAG")
        WRITE tag-doc.txt "{{ $td.summary }}"
    "#};
    run_with_tag_hosts(&root, script).expect("custom type runs");
    assert_eq!(
        read_trimmed(&root.join("tag.txt").unwrap()),
        "demo::tag:demo"
    );
    assert!(
        read_trimmed(&root.join("types.txt").unwrap()).contains("TAG"),
        "TYPES() must list the registered custom type"
    );
    assert_eq!(
        read_trimmed(&root.join("tag-doc.txt").unwrap()),
        "Opaque label type."
    );
}

#[test]
fn type_alias_collisions_with_host_type_and_schema_fail() {
    // Builtins win over `TYPE`: `TYPE STRING` fails. Module-owned host
    // types never block a bare alias: `TYPE TAG` alongside `TEST::TAG`
    // and `TYPE EMP` alongside `TEST::EMP` both run.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![Tag::descriptor()],
        record_schemas: vec![RecordSchema {
            name: "EMP",
            fields: emp_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
    let err = engine
        .run_script(&root, "TYPE STRING = MAP\n")
        .expect_err("builtin collision must fail");
    assert!(
        err.to_string().contains("collides with a builtin type"),
        "{err}"
    );
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                TYPE EMP = MAP<name: STRING>
                LET $e: EMP = {name: "a"}
                WRITE out.txt "{{ $e.name }}"
            "#},
        )
        .expect("bare alias alongside module-owned host schema runs");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "a");
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                TYPE TAG2 = TAG
                LET $t: TAG2 = MAKE_TAG()
                WRITE tag2.txt "ok"
            "#},
        )
        .expect("bare alias of imported host type runs");
    assert_eq!(read_trimmed(&root.join("tag2.txt").unwrap()), "ok");
}

#[test]
fn unregistered_custom_type_fails_at_coercion() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD, TEST]
        LET $x: NOPE = MAKE_TAG()
    "#};
    let err = run_with_tag_hosts(&root, script).expect_err("unknown custom type must fail");
    assert!(err.to_string().contains("unknown type `NOPE`"), "{err}");
}

#[test]
fn custom_value_rejected_by_builtin_declaration() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD, TEST]
        LET $x: STRING = MAKE_TAG()
    "#};
    let err =
        run_with_tag_hosts(&root, script).expect_err("custom value must not coerce to STRING");
    assert!(format!("{err:#}").contains("TypeMismatch"), "{err:#}");
}

/// A custom process manager flows through the same facade: the manager is
/// the engine's type parameter, so sandboxed harnesses stage host surface
/// exactly like default runs and read back the same run output.
#[test]
fn engine_runs_with_custom_process_manager() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let resolver = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
    let fs: Box<dyn WorkspaceFs> = Box::new(resolver);
    let mut engine = Engine::<MockProcessManager>::new_custom();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![Tag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    let run = engine
        .run_script_on(
            fs,
            indoc! {r#"
                IMPORT [STD, TEST]
                LET $t: TAG = MAKE_TAG()
            "#},
            MockProcessManager::default(),
        )
        .expect("custom manager runs");
    assert_eq!(run.bindings.len(), 1);
    assert_eq!(format!("{}", run.bindings["t"]), "tag:demo");
}

#[test]
fn queryable_container_reads_through_host_accessors() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD, TEST]
        LET $m: MATRIX = MAKE_MATRIX()
        LET $cell: INT = MATRIX_GET($m, 0, 1)
        ASSERT_EQ $cell 2
        LET $rows: INT = MATRIX_ROWS($m)
        ASSERT_EQ $rows 2
    "#};
    let run = run_with_matrix_hosts(&root, script).expect("matrix reads run");
    assert_eq!(run.bindings.len(), 3);
    assert_eq!(format!("{}", run.bindings["m"]), "matrix[2x2]");
}

#[test]
fn container_accessors_reject_bad_reads() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_with_matrix_hosts(
        &root,
        indoc! {r#"
            IMPORT [STD, TEST]
            LET $m: MATRIX = MAKE_MATRIX()
            LET $cell: INT = MATRIX_GET($m, 9, 9)
        "#},
    )
    .expect_err("out-of-bounds cell must fail");
    assert!(format!("{err:#}").contains("out of bounds"), "{err:#}");
    let err = run_with_matrix_hosts(
        &root,
        indoc! {r#"
            IMPORT [STD, TEST]
            LET $w: STRING = "hi"
            LET $cell: INT = MATRIX_GET($w, 0, 0)
        "#},
    )
    .expect_err("foreign value must fail");
    assert!(
        format!("{err:#}").contains("expects a MATRIX value"),
        "{err:#}"
    );
}

#[test]
fn custom_type_rejects_key_path_traversal() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_with_tag_hosts(
        &root,
        indoc! {r#"
            IMPORT [STD, TEST]
            LET $t: TAG = MAKE_TAG()
            LET $x: STRING = $t.label
        "#},
    )
    .expect_err("key path into opaque type must fail");
    assert!(
        format!("{err:#}").contains("cannot traverse into scalar"),
        "{err:#}"
    );
}

#[test]
fn custom_type_rejects_for_iteration() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_with_tag_hosts(
        &root,
        indoc! {r#"
            IMPORT [STD, TEST]
            LET $t: TAG = MAKE_TAG()
            FOR $x: TAG IN $t { ECHO hi }
        "#},
    )
    .expect_err("iteration over opaque type must fail");
    assert!(
        format!("{err:#}").contains("FOR loop requires a List or Map iterable"),
        "{err:#}"
    );
}

/// Queryable container with no literal syntax: a small integer grid.
/// Scripts read it only through host accessor functions; key paths and
/// `FOR` loops stay `LIST`/`MAP`-only (pinned below).
#[oxdock_type(name = "MATRIX")]
#[derive(Debug, Clone, PartialEq)]
struct Matrix(Vec<Vec<i64>>);

impl fmt::Display for Matrix {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "matrix[{}x{}]",
            self.0.len(),
            self.0.first().map_or(0, Vec::len)
        )
    }
}

/// Mint a fixed 2x2 grid.
#[oxdock_func(pure)]
fn make_matrix() -> DiagnosticResult<Value> {
    Ok(Value::mint_heap(
        Matrix::descriptor(),
        Matrix(vec![vec![1, 2], vec![3, 4]]),
    ))
}

/// Read one cell by row and column. Out-of-bounds indices are an error.
#[oxdock_func(pure, returns = TypeTag::Int)]
fn matrix_get(board: Value, row: i64, col: i64) -> DiagnosticResult<Value> {
    let Some(grid) = board.read_heap::<Matrix>(Matrix::descriptor()) else {
        return Err(Diagnostic::new(
            "test.matrix.expects_matrix",
            "MATRIX_GET() expects a MATRIX value".to_string(),
            Diagnostic::make_fields(&[]),
        ));
    };
    let cell = usize::try_from(row)
        .ok()
        .and_then(|r| grid.0.get(r))
        .and_then(|r| usize::try_from(col).ok().and_then(|c| r.get(c)))
        .copied()
        .ok_or_else(|| {
            Diagnostic::new(
                "test.matrix.out_of_bounds",
                format!("MATRIX_GET() index [{row}, {col}] out of bounds"),
                Diagnostic::make_fields(&[]),
            )
        })?;
    Ok(Value::int(cell))
}

/// Count the rows.
#[oxdock_func(pure, returns = TypeTag::Int)]
fn matrix_rows(board: Value) -> DiagnosticResult<Value> {
    let Some(grid) = board.read_heap::<Matrix>(Matrix::descriptor()) else {
        return Err(Diagnostic::new(
            "test.matrix.expects_matrix",
            "MATRIX_ROWS() expects a MATRIX value".to_string(),
            Diagnostic::make_fields(&[]),
        ));
    };
    Ok(Value::int(grid.0.len() as i64))
}

fn run_with_matrix_hosts(root: &GuardedPath, script: &str) -> Result<EngineOutput, anyhow::Error> {
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![
            MakeMatrix::registration(),
            MatrixGet::registration(),
            MatrixRows::registration(),
        ],
        types: vec![Matrix::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    Ok(engine.run_script(root, script)?)
}

/// Same descriptor name, different Rust payload: running with both must
/// fail loudly instead of aliasing two layouts.
#[oxdock_type(name = "TAG")]
#[derive(Debug, Clone, PartialEq)]
struct ImpostorTag(String);

impl std::fmt::Display for ImpostorTag {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "impostor:{}", self.0)
    }
}

/// Mint the impostor payload (same bare `TAG`, distinct descriptor).
#[oxdock_func(pure)]
fn make_impostor_tag() -> DiagnosticResult<Value> {
    Ok(Value::mint_heap(
        ImpostorTag::descriptor(),
        ImpostorTag("impostor".to_string()),
    ))
}

#[test]
#[should_panic(expected = "duplicate function registration `TEST::MAKE_TAG`")]
fn duplicate_qualified_registration_panics() {
    let mut engine = Engine::new();
    let module = || HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration()],
        types: vec![],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    };
    engine.register_module(module());
    engine.register_module(module());
}

#[test]
#[should_panic(expected = "duplicate function registration `STD::GLOB`")]
fn host_module_cannot_reclaim_std_name() {
    use oxdock_core::{FuncMeta, FuncParam, HostRegistration};
    use std::sync::Arc;
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: STD_MODULE_NAME.to_string(),
        funcs: vec![HostRegistration::Pure {
            name: "GLOB".to_string(),
            meta: FuncMeta {
                name: "GLOB".to_string(),
                module: String::new(),
                kind: oxdock_core::FuncKind::HostPure,
                params: Some(vec![FuncParam {
                    name: "pattern".to_string(),
                    param_type: Some(TypeTag::String),
                    allowed: None,
                    docs: "",
                    options: None,
                    optional: false,
                }]),
                returns: Some(TypeTag::List),
                rpn: false,
                summary: "Shadow attempt.",
                docs: "Must never replace the builtin.",
                examples: &[],
            },
            func: Arc::new(|_| Ok(Value::string(String::new()))),
        }],
        types: vec![],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
}

#[test]
fn same_base_name_in_different_modules_coexists() {
    // `TEST::MAKE_TAG` and `OTHER::MAKE_TAG` are distinct entries: modules
    // isolate, so only the qualified name must be unique.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![Tag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    engine.register_module(HostModule {
        name: "OTHER".to_string(),
        funcs: vec![MakeTag::registration()],
        types: vec![],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [TEST]
                LET $t: TAG = MAKE_TAG()
                LET $o: TAG = OTHER::MAKE_TAG()
                WRITE both.txt "{{ $t }}::{{ $o }}"
            "#},
        )
        .expect("distinct qualified names coexist");
    assert_eq!(
        read_trimmed(&root.join("both.txt").unwrap()),
        "tag:demo::tag:demo"
    );
}

#[test]
fn union_preserves_distinct_customs_sharing_bare_name() {
    // `TEST::TAG` and `OTHER::TAG` share bare `TAG` with distinct
    // descriptors: union construction must keep both members instead
    // of collapsing on the erased name.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration()],
        types: vec![Tag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    engine.register_module(HostModule {
        name: "OTHER".to_string(),
        funcs: vec![MakeImpostorTag::registration()],
        types: vec![ImpostorTag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST, OTHER]
                LET $a: TEST::TAG | OTHER::TAG = MAKE_TAG()
                LET $b: TEST::TAG | OTHER::TAG = OTHER::MAKE_IMPOSTOR_TAG()
                WRITE out.txt "{{ $a }}::{{ $b }}"
            "#},
        )
        .expect("union keeps both customs");
    assert_eq!(
        read_trimmed(&root.join("out.txt").unwrap()),
        "tag:demo::impostor:impostor"
    );
}

#[test]
#[should_panic(expected = "already registered with different shape")]
fn conflicting_payload_type_for_live_name_panics() {
    let _temp = GuardedPath::tempdir().unwrap();
    let _root = guard_root(&_temp);
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![Tag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    // Same (module, name), different descriptor: the single gatekeeper
    // panics instead of aliasing two layouts.
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![ImpostorTag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
}

/// Host record schemas resolve import-gated: `TEST::EMP` needs
/// `IMPORT [TEST]`, bare `EMP` needs exactly one imported holder.
/// `IMPORT [STD]` alone leaves both spellings unknown; same-shape
/// re-imports stay idempotent.
#[test]
fn host_record_schema_resolves_qualified_and_bare() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "EMP",
            fields: emp_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                LET $qual: TEST::EMP = {name: "b"}
                LET $bare: EMP = {name: "a"}
                FUNC ECHO_EMP($e: TEST::EMP): TEST::EMP {
                    RETURN $e
                }
                LET $round: TEST::EMP = ECHO_EMP({name: "c"})
                WRITE out.txt "{{ $qual.name }}::{{ $bare.name }}::{{ $round.name }}"
            "#},
        )
        .expect("imported qualified and bare resolve");
    assert_eq!(
        read_trimmed(&root.join("out.txt").unwrap()),
        "b::a::c",
        "single import serves both spellings"
    );
    // Both bare and qualified introspect as record schemas.
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                LET $a: MAP<name: STRING, summary: STRING, docs: STRING> = TYPE_DESCRIBE("EMP")
                LET $b: MAP<name: STRING, summary: STRING, docs: STRING> = TYPE_DESCRIBE("TEST::EMP")
                WRITE out2.txt "{{ $a.name }}::{{ $b.name }}"
            "#},
        )
        .expect("bare and qualified record schemas describe");
    assert_eq!(
        read_trimmed(&root.join("out2.txt").unwrap()),
        "EMP::EMP",
        "TYPE_DESCRIBE serves both spellings"
    );
    // Without the module import both spellings fail closed.
    for spelling in ["EMP", "TEST::EMP"] {
        let err = engine
            .run_script(
                &root,
                &format!("IMPORT [STD]\nLET $x: {spelling} = {{name: \"z\"}}\n"),
            )
            .expect_err("unimported host type must fail");
        assert!(
            err.to_string().contains("unknown type"),
            "{spelling} fails closed without import: {err}"
        );
    }
}

/// Block-local and nested `FUNC` signatures stay validation-gated:
/// closure signature binding covers unit-top `FUNC`s only, so a
/// `FUNC` declared inside an `IF` block or an outer `FUNC` body
/// resolves its parameter and return types through the same unit-top
/// tables the collection uses. A block- or function-local `IMPORT`
/// is invisible to those signatures: each shape fails closed with
/// the validation `unknown type` error, and none may surface
/// `dsl.eval.closure_missing` from signature binding. A unit-top
/// signature over a unit-top import keeps passing as the control.
#[test]
fn nested_and_block_local_func_sigs_stay_validation_gated() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE PUBLIC_T = MAP<y: STRING>
            TYPE BAR = MAP<y: STRING>
            FUNC MK($y: STRING): MAP<y: STRING> {
                RETURN {y: $y}
            }
            EXPORT [TYPE PUBLIC_T, TYPE BAR, FUNC MK]
        "#},
    );
    // Control: unit-top signature over a unit-top import binds and runs.
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT ["lib.oxfile" AS L]
                FUNC F($x: L::PUBLIC_T): L::PUBLIC_T {
                    RETURN $x
                }
                LET $v: L::PUBLIC_T = F({y: "a"})
                WRITE out.txt "{{ $v.y }}"
            "#},
        )
        .expect("unit-top signature over unit-top import runs");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "a");
    // (a) `IF`-nested signature over a block-local file alias.
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IF true {
                    IMPORT ["lib.oxfile" AS L]
                    FUNC F($x: L::PUBLIC_T): L::PUBLIC_T {
                        RETURN $x
                    }
                }
            "#},
        )
        .expect_err("block-local alias must fail the nested signature");
    assert!(
        diagnostic_chain_contains(&err, "unknown type"),
        "nested signature fails closed naming the type: {err}"
    );
    assert!(
        !diagnostic_chain_contains(&err, "closure_missing"),
        "signature binding must not claim a missing scope: {err}"
    );
    // (b) function-nested signature over a function-local host import.
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![Tag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    let err = engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                FUNC OUTER(): STRING {
                    IMPORT [TEST]
                    FUNC INNER($t: TEST::TAG): STRING {
                        RETURN READ_TAG($t)
                    }
                    RETURN INNER(MAKE_TAG())
                }
                LET $v: STRING = OUTER()
                WRITE out2.txt "{{ $v }}"
            "#},
        )
        .expect_err("function-local import must fail the nested signature");
    assert!(
        diagnostic_chain_contains(&err, "unknown type"),
        "nested signature fails closed naming the type: {err}"
    );
    assert!(
        !diagnostic_chain_contains(&err, "closure_missing"),
        "signature binding must not claim a missing scope: {err}"
    );
    // (c) `IF`-nested signature over a block-local `TYPE` harvest.
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IF true {
                    IMPORT [TYPE BAR FROM "lib.oxfile"]
                    FUNC F($x: BAR): BAR {
                        RETURN $x
                    }
                }
            "#},
        )
        .expect_err("block-local harvest must fail the nested signature");
    assert!(
        diagnostic_chain_contains(&err, "unknown type"),
        "nested signature fails closed naming the type: {err}"
    );
    assert!(
        !diagnostic_chain_contains(&err, "closure_missing"),
        "signature binding must not claim a missing scope: {err}"
    );
}

/// Two host modules sharing one bare schema name stay isolated:
/// each qualified spelling keeps its own shape when imported, bare
/// resolves with exactly one importer and fails ambiguous with two.
/// Same qualified with different fields panics at registration.
#[test]
fn host_record_schemas_share_bare_across_modules_via_qualified() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "EMP",
            fields: emp_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
    engine.register_module(HostModule {
        name: "OTHER".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "EMP",
            fields: emp_other_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST, OTHER]
                LET $a: TEST::EMP = {name: "a"}
                LET $b: OTHER::EMP = {title: "b"}
                WRITE out.txt "{{ $a.name }}::{{ $b.title }}"
            "#},
        )
        .expect("qualified isolates cross-module bare collision");
    assert_eq!(
        read_trimmed(&root.join("out.txt").unwrap()),
        "a::b",
        "each qualified keeps its shape"
    );
    // Single import: bare resolves to the one holder.
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                LET $bare: EMP = {name: "c"}
                WRITE bare.txt "{{ $bare.name }}"
            "#},
        )
        .expect("single-import bare resolves");
    assert_eq!(read_trimmed(&root.join("bare.txt").unwrap()), "c");
    // Two importers with distinct shapes: bare fails ambiguous, never
    // first-winner.
    let err = engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST, OTHER]
                LET $bare: EMP = {name: "c"}
            "#},
        )
        .expect_err("dual-import bare must fail ambiguous");
    assert!(
        err.to_string().contains("ambiguous") || err.to_string().contains("collides"),
        "bare ambiguity fails closed: {err:#}"
    );
    // Unimported qualified stays invisible.
    let err = engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                LET $b: OTHER::EMP = {title: "x"}
            "#},
        )
        .expect_err("unimported qualified must fail");
    assert!(
        err.to_string().contains("unknown type"),
        "unimported qualified fails closed: {err}"
    );
    // Shape mismatch on a qualified spelling still fails closed.
    let err = engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                LET $bad: TEST::EMP = {title: "nope"}
            "#},
        )
        .expect_err("qualified with foreign shape must fail");
    assert!(
        format!("{err:#}").contains("missing field")
            || format!("{err:#}").contains("TypeMismatch")
            || err.to_string().contains("mismatch"),
        "qualified mismatch fails closed: {err:#}"
    );
}

#[test]
#[should_panic(expected = "type name `TEST::EMP` already registered with different shape")]
fn duplicate_qualified_record_schema_panics() {
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "EMP",
            fields: emp_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "EMP",
            fields: emp_other_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
}

/// Host descriptor types live in their owning module: `TEST::TAG` names
/// the payload with `IMPORT [TEST]`, and bare `TAG` resolves only while
/// `TEST` is imported. Unimported modules leave both spellings unknown,
/// while each qualified spelling keeps its own shape.
#[test]
fn host_descriptor_types_resolve_qualified() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![Tag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                LET $t: TEST::TAG = MAKE_TAG()
                LET $bare: TAG = MAKE_TAG()
                LET $s: STRING = READ_TAG($t)
                LET $info: MAP<name: STRING, summary: STRING, docs: STRING> = TYPE_DESCRIBE("TEST::TAG")
                WRITE out.txt "{{ $s }}::{{ $info.name }}"
            "#},
        )
        .expect("qualified descriptor resolves");
    assert_eq!(
        read_trimmed(&root.join("out.txt").unwrap()),
        "demo::TAG",
        "qualified descriptor names the payload"
    );
    // Same bare different descriptors across modules coexist.
    let temp2 = GuardedPath::tempdir().unwrap();
    let root2 = guard_root(&temp2);
    let mut engine2 = Engine::new();
    engine2.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration()],
        types: vec![Tag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    engine2.register_module(HostModule {
        name: "OTHER".to_string(),
        funcs: vec![],
        types: vec![ImpostorTag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    engine2
        .run_script(
            &root2,
            indoc! {r#"
                IMPORT [STD, TEST, OTHER]
                LET $t: TEST::TAG = MAKE_TAG()
                LET $a: MAP<name: STRING, summary: STRING, docs: STRING> = TYPE_DESCRIBE("TEST::TAG")
                LET $b: MAP<name: STRING, summary: STRING, docs: STRING> = TYPE_DESCRIBE("OTHER::TAG")
                WRITE out.txt "{{ $a.name }}::{{ $b.name }}"
            "#},
        )
        .expect("cross-module descriptors coexist via qualified");
    assert_eq!(
        read_trimmed(&root2.join("out.txt").unwrap()),
        "TAG::TAG",
        "both qualified descriptors resolve"
    );
    // Introspection is scoped too: OTHER stays invisible without import.
    let err = engine2
        .run_script(
            &root2,
            indoc! {r#"
                IMPORT [STD, TEST]
                LET $b: MAP<name: STRING, summary: STRING, docs: STRING> = TYPE_DESCRIBE("OTHER::TAG")
            "#},
        )
        .expect_err("unimported TYPE_DESCRIBE must fail");
    assert!(
        diagnostic_chain_contains(&err, "unknown type"),
        "introspection respects imports: {err:#}"
    );
    // Bare with a single importer resolves to that holder.
    engine2
        .run_script(
            &root2,
            indoc! {r#"
                IMPORT [STD, TEST]
                LET $t: TAG = MAKE_TAG()
            "#},
        )
        .expect("single-import bare resolves");
    // Both importers with distinct descriptors: bare is ambiguous.
    let err = engine2
        .run_script(
            &root2,
            indoc! {r#"
                IMPORT [STD, TEST, OTHER]
                LET $t: TAG = MAKE_TAG()
            "#},
        )
        .expect_err("dual-import bare with distinct descriptors must fail");
    assert!(
        err.to_string().contains("ambiguous") || err.to_string().contains("collides"),
        "bare ambiguity fails closed: {err:#}"
    );
}

/// Bare and qualified host-module types without an explicit import
/// fail closed: `EMP` never leaks globally and `TEST::EMP` needs
/// `IMPORT [TEST]`. An explicit `IMPORT [TYPE EMP FROM "TEST"]`
/// harvest documents the dependency.
#[test]
fn bare_host_module_type_fails_closed_naming_qualified() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![
            RecordSchema {
                name: "EMP",
                fields: emp_fields(),
            },
            RecordSchema {
                name: "SECRET",
                fields: emp_fields(),
            },
        ],
        literal_types: vec![],
        states: vec![],
    });
    let err = engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                LET $e: EMP = {name: "a"}
            "#},
        )
        .expect_err("bare module-owned schema must fail");
    assert!(
        err.to_string().contains("unknown type `EMP`"),
        "bare fails closed: {err}"
    );
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                LET $e: TEST::EMP = {name: "a"}
                WRITE out.txt "{{ $e.name }}"
            "#},
        )
        .expect("qualified resolves with import");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "a");
    for spelling in ["EMP", "TEST::EMP"] {
        let err = engine
            .run_script(
                &root,
                &format!("IMPORT [STD]\nLET $x: {spelling} = {{name: \"z\"}}\n"),
            )
            .expect_err("unimported host type must fail");
        assert!(
            err.to_string().contains("unknown type"),
            "{spelling} fails closed without import: {err}"
        );
    }
    // Explicit host harvest validates the dependency (typo check)
    // and opens bare visibility lexically from its own position,
    // even with no marker: see host_bare_harvest_is_lexical_without_marker.
    let err = engine
        .run_script(&root, "IMPORT [STD]\nIMPORT [TYPE NOPE FROM \"TEST\"]\n")
        .expect_err("unknown host TYPE harvest must fail");
    assert!(
        err.to_string().contains("NOPE"),
        "harvest typo fails closed: {err}"
    );
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                IMPORT [TYPE EMP FROM "TEST"]
                LET $bare: EMP = {name: "b"}
                LET $qual: TEST::EMP = {name: "c"}
                WRITE out2.txt "{{ $bare.name }}::{{ $qual.name }}"
            "#},
        )
        .expect("harvest alongside module import validates");
    // Aliased harvests filter qualified reads: T::SECRET was never
    // harvested, so it fails closed even though TEST owns it.
    let err = engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT [TYPE EMP FROM "TEST" AS T]
                LET $x: T::SECRET = {name: "s"}
            "#},
        )
        .expect_err("unharvested T::SECRET must fail");
    assert!(
        err.to_string().contains("unknown type"),
        "allowlist fails closed: {err}"
    );
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT [TYPE EMP FROM "TEST" AS T]
                LET $x: T::EMP = {name: "ok"}
                WRITE ok.txt "{{ $x.name }}"
            "#},
        )
        .expect("harvested T::EMP resolves");
    assert_eq!(read_trimmed(&root.join("out2.txt").unwrap()), "b::c");
}

/// File aliases cannot collide with host module names: `IMPORT
/// ["d.oxfile" AS TEST]` with host `TEST` registered fails at parse,
/// so an unimported host module can never hijack an explicit file
/// alias through qualified reads (file targets bind first anyway).
#[test]
fn file_alias_shadows_host_module_for_qualified_types() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "d.oxfile",
        indoc! {r#"
            TYPE THING = MAP<x: STRING>
            EXPORT [TYPE THING]
        "#},
    );
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "THING",
            fields: emp_other_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
    let err = engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                IMPORT ["d.oxfile" AS TEST]
                LET $t: TEST::THING = {x: "hi"}
            "#},
        )
        .expect_err("alias colliding with host module must fail");
    assert!(
        err.to_string().contains("collides with module"),
        "parse guards the alias: {err}"
    );
}

/// Shape equality is exact: same field names with different field
/// types, optionality, or defaults are different shapes, so
/// re-registering the qualified schema panics instead of merging.
#[test]
#[should_panic(expected = "type name `TEST::EMP` already registered with different shape")]
fn duplicate_qualified_record_schema_distinct_field_types_panics() {
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "EMP",
            fields: emp_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "EMP",
            fields: std::sync::Arc::from([Field {
                name: "name".to_string(),
                ty: TypeTag::Int,
                docs: "",
                optional: false,
                default: None,
                alias: None,
            }]),
        }],
        literal_types: vec![],
        states: vec![],
    });
}

/// Same field names with different optionality are different shapes.
#[test]
#[should_panic(expected = "type name `TEST::EMP` already registered with different shape")]
fn duplicate_qualified_record_schema_distinct_optional_panics() {
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "EMP",
            fields: emp_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "EMP",
            fields: std::sync::Arc::from([Field {
                name: "name".to_string(),
                ty: TypeTag::String,
                docs: "",
                optional: true,
                default: None,
                alias: None,
            }]),
        }],
        literal_types: vec![],
        states: vec![],
    });
}

/// Registration validates names: empty module names, `::` in any
/// name, and builtin-shadowing type names all panic fast instead of
/// poisoning the directory.
#[test]
#[should_panic(expected = "non-empty")]
fn empty_host_module_name_panics() {
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: String::new(),
        funcs: vec![],
        types: vec![Tag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
}

/// A host type name containing `::` panics: qualified spellings are
/// composed, never registered literally.
#[test]
#[should_panic(expected = "must not contain")]
fn qualified_spelling_as_type_name_panics() {
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "BAD::NAME",
            fields: emp_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
}

/// A host type shadowing a builtin (`STRING`, `INT`, ...) panics:
/// builtins always win, so the registration is rejected loudly.
#[test]
#[should_panic(expected = "shadows a builtin type")]
fn builtin_shadowing_host_schema_panics() {
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "STRING",
            fields: emp_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
}

/// Introspection is import-scoped: `TYPES()` lists globals plus the
/// calling unit's imported modules only, never unimported ones.
#[test]
fn types_lists_only_imported_host_modules() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "EMP",
            fields: emp_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
    engine.register_module(HostModule {
        name: "OTHER".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "FROB",
            fields: emp_other_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
    let out = engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                LET $names: LIST<STRING> = TYPES()
                WRITE names.txt "{{ $names }}"
            "#},
        )
        .expect("TYPES runs");
    assert_eq!(out.bindings.len(), 1);
    let listed = read_trimmed(&root.join("names.txt").unwrap());
    assert!(listed.contains("EMP"), "imported module listed: {listed}");
    assert!(
        !listed.contains("FROB"),
        "unimported module never leaks: {listed}"
    );
}

/// Lexical order: a qualified `ALIAS::TYPE` use before its `IMPORT`
/// fails closed statically, exactly like runtime (which records on
/// execution). The ordered form passes. Single owner: the top-level
/// walk accumulates imports in visit order, never from a whole-file
/// pre-seed.
#[test]
fn qualified_type_use_before_import_fails_lexically() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE PUBLIC_T = MAP<y: STRING>
            FUNC MK($y: STRING): STRING {
                LET $t: PUBLIC_T = {y: $y}
                RETURN $t.y
            }
            EXPORT [TYPE PUBLIC_T, FUNC MK]
        "#},
    );
    // Use before import: static must fail, matching runtime order.
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                LET $t: L::PUBLIC_T = {y: "a"}
                IMPORT ["lib.oxfile" AS L]
            "#},
        )
        .expect_err("use before import must fail statically");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown type") && rendered.contains("L"),
        "use-before-import fails closed naming the alias: {rendered}"
    );
    // Ordered form passes.
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT ["lib.oxfile" AS L]
                LET $t: L::PUBLIC_T = {y: "a"}
                ASSERT_EQ $t.y "a"
            "#},
        )
        .expect("ordered import passes");
}

/// Block pop parity for `IMPORT [MOD]`: a bare-module marker inside a
/// block gates bare host-type reads for the rest of that block only.
/// Past the closing brace both layers fail closed.
#[test]
fn bare_module_marker_is_block_scoped_for_types() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    // Inside the block the marker opens bare `TAG`.
    run_with_tag_hosts(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $go: BOOL = true
            IF $go {
                IMPORT [TEST]
                LET $t: TAG = MAKE_TAG()
                LET $s: STRING = READ_TAG($t)
                ASSERT_EQ $s "demo"
            }
        "#},
    )
    .expect("block marker opens bare TAG inside");
    // Past the block the marker has unwound: static and runtime agree.
    let err = run_with_tag_hosts(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $go: BOOL = true
            IF $go {
                IMPORT [TEST]
            }
            LET $t: TAG = MAKE_TAG()
        "#},
    )
    .expect_err("block marker must not leak past its block");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown function") || rendered.contains("unknown type"),
        "unwound block import fails closed (func and type unwind together): {rendered}"
    );
}

/// Lexical order for bare `TYPE` harvests: the harvest opens its
/// name for the rest of the unit only. A use before the `IMPORT`
/// fails closed statically, exactly like runtime execution order
/// (which records on execution); the ordered form passes in both
/// layers. Locals stay order-free (forward references are
/// unit-wide); only harvested names gate on position.
#[test]
fn bare_type_use_before_import_fails_lexically() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE BAR = MAP<x: STRING>
            EXPORT [TYPE BAR]
        "#},
    );
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                LET $t: BAR = {x: "a"}
                IMPORT [TYPE BAR FROM "lib.oxfile"]
            "#},
        )
        .expect_err("use before bare harvest must fail");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown type") && rendered.contains("BAR"),
        "use-before-harvest fails closed naming the type: {rendered}"
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT [TYPE BAR FROM "lib.oxfile"]
                LET $t: BAR = {x: "a"}
                ASSERT_EQ $t.x "a"
            "#},
        )
        .expect("ordered bare harvest passes");
}

/// Block pop parity for bare harvests: an `IMPORT [TYPE ...]`
/// inside a block opens the name for the rest of that block only.
/// Past the closing brace the static walk has unwound its frame;
/// the runtime unwinds its scope frame on the same `pop_scope`
/// that reaps alias imports, so both layers fail closed.
#[test]
fn bare_type_harvest_is_block_scoped() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE BAR = MAP<x: STRING>
            EXPORT [TYPE BAR]
        "#},
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                LET $go: BOOL = true
                IF $go {
                    IMPORT [TYPE BAR FROM "lib.oxfile"]
                    LET $t: BAR = {x: "a"}
                    ASSERT_EQ $t.x "a"
                }
            "#},
        )
        .expect("block harvest opens bare BAR inside");
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                LET $go: BOOL = true
                IF $go {
                    IMPORT [TYPE BAR FROM "lib.oxfile"]
                }
                LET $t: BAR = {x: "a"}
            "#},
        )
        .expect_err("block harvest must not leak past its block");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown type") && rendered.contains("BAR"),
        "unwound bare BAR fails closed: {rendered}"
    );
}

/// Function-local bare harvests isolate like function-local alias
/// imports: the harvesting body resolves its name, the unit top
/// level does not, and a sibling body using only the unit's
/// top-level harvests is unaffected. The runtime records the
/// harvest into its call-scope frame (unwound on return) while the
/// static walk accumulates it into the body's own env frame, so
/// neither leaks past the call.
#[test]
fn function_local_bare_harvest_isolates() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE BAR = MAP<x: STRING>
            EXPORT [TYPE BAR]
        "#},
    );
    write_lib(
        &root,
        "other.oxfile",
        indoc! {r#"
            TYPE BAZ = MAP<y: STRING>
            EXPORT [TYPE BAZ]
        "#},
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT [TYPE BAZ FROM "other.oxfile"]
                FUNC USE_IT(): STRING {
                    IMPORT [TYPE BAR FROM "lib.oxfile"]
                    LET $t: BAR = {x: "a"}
                    RETURN $t.x
                }
                FUNC USE_TOP(): STRING {
                    LET $u: BAZ = {y: "b"}
                    RETURN $u.y
                }
                LET $a: STRING = USE_IT()
                LET $b: STRING = USE_TOP()
                ASSERT_EQ $a "a"
                ASSERT_EQ $b "b"
            "#},
        )
        .expect("function-local harvest resolves in its own body");
    // The unit top level never sees the function-local harvest, in
    // either layer: the walk's top env never visits the body import,
    // and the runtime reaps the call-scope frame on return.
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                FUNC USE_IT(): STRING {
                    IMPORT [TYPE BAR FROM "lib.oxfile"]
                    LET $t: BAR = {x: "a"}
                    RETURN $t.x
                }
                LET $a: STRING = USE_IT()
                LET $t: BAR = {x: "late"}
            "#},
        )
        .expect_err("function-local harvest must not leak to top level");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown type") && rendered.contains("BAR"),
        "leaked function-local harvest fails closed: {rendered}"
    );
    // A sibling body never sees another function's local harvest:
    // bodies seed from top-level harvests only.
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                FUNC USE_IT(): STRING {
                    IMPORT [TYPE BAR FROM "lib.oxfile"]
                    LET $t: BAR = {x: "a"}
                    RETURN $t.x
                }
                FUNC SNEAK(): STRING {
                    LET $t: BAR = {x: "sneak"}
                    RETURN $t.x
                }
                LET $a: STRING = USE_IT()
                LET $b: STRING = SNEAK()
            "#},
        )
        .expect_err("sibling body must not see another function harvest");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown type") && rendered.contains("BAR"),
        "sibling harvest leak fails closed: {rendered}"
    );
}

/// Host harvests never shadow builtins through aliases either: a
/// `TYPE FOO = LIST<PIPE>` in a file that harvests `PIPE` resolves
/// the element to the builtin tag, exactly like a bare `PIPE` use.
/// The on-demand build path (which write-time filtering cannot
/// reach) falls through to the builtin branch instead of serving
/// STD's `Custom` descriptor, so both spellings agree; a mismatch
/// would fail the pipe round-trip below.
#[test]
fn host_harvest_never_shadows_builtin_through_alias() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            IMPORT [TYPE PIPE FROM "STD"]
            TYPE FOO = LIST<PIPE>
            EXPORT [TYPE FOO]
        "#},
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, [TYPE PIPE FROM STD]]
                IMPORT ["lib.oxfile" AS L]
                LET $p: PIPE
                LET $fs: L::FOO = [$p]
                LET $r: PIPE = $fs.0
                WITH_IO [stdout=$r] ECHO hello
                WITH_IO [stdin=$r] READ_LINE $line
                ASSERT_EQ $line "hello"
            "#},
        )
        .expect("builtin harvest resolves to the builtin tag everywhere");
}

/// Lexical order for host bare harvests without a marker: the
/// explicit `IMPORT [TYPE TAG FROM "TEST"]` opens `TAG` from its
/// own position on, even with no `IMPORT [TEST]` marker in scope.
/// A use before the line fails closed; the ordered form passes.
/// (With a marker present, the marker path already opens the name
/// globally, so this test omits it to isolate the harvest gate.
/// Signatures carry the probe: calling `MAKE_TAG` with no marker
/// would fail on the unimported function before reaching the type.)
#[test]
fn host_bare_harvest_is_lexical_without_marker() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_with_tag_hosts(
        &root,
        indoc! {r#"
            IMPORT [STD]
            FUNC NEEDS_IT($t: TAG): STRING {
                RETURN "x"
            }
            IMPORT [TYPE TAG FROM "TEST"]
        "#},
    )
    .expect_err("use before host harvest must fail");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("unknown type") && rendered.contains("TAG"),
        "use-before-harvest fails closed naming the type: {rendered}"
    );
    run_with_tag_hosts(
        &root,
        indoc! {r#"
            IMPORT [STD]
            IMPORT [TYPE TAG FROM "TEST"]
            FUNC NEEDS_IT($t: TAG): STRING {
                RETURN "x"
            }
        "#},
    )
    .expect("ordered host harvest passes without marker");
}

/// Same raw spelling with different private shapes collides: both
/// files spell `WRAP` as `LIST<INNER>`, so the raw targets match
/// byte-for-byte, but each `INNER` is file-private with an
/// incompatible shape. Raw-only dedupe would call the second
/// import idempotent and silently pick the first shape; the
/// defining-namespace shape table (`tags_equal` on the resolved
/// `LIST<INNER>`) must fail closed naming both files. The
/// same-shape twin (identical `INNER`) stays idempotent.
#[test]
fn same_raw_different_private_shape_harvest_collides() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "d.oxfile",
        indoc! {r#"
            TYPE INNER = MAP<x: STRING>
            TYPE WRAP = LIST<INNER>
            EXPORT [TYPE WRAP]
        "#},
    );
    write_lib(
        &root,
        "e.oxfile",
        indoc! {r#"
            TYPE INNER = MAP<y: STRING>
            TYPE WRAP = LIST<INNER>
            EXPORT [TYPE WRAP]
        "#},
    );
    write_lib(
        &root,
        "f.oxfile",
        indoc! {r#"
            TYPE INNER = MAP<x: STRING>
            TYPE WRAP = LIST<INNER>
            EXPORT [TYPE WRAP]
        "#},
    );
    // Same spelling, different private shapes: must collide.
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT [TYPE WRAP FROM "d.oxfile"]
                IMPORT [TYPE WRAP FROM "e.oxfile"]
                ECHO "ok"
            "#},
        )
        .expect_err("same-raw different-shape harvest must collide");
    assert!(
        err.to_string().contains("collides"),
        "shape collision names the conflict: {err}"
    );
    // Same spelling, same shape from a different file: idempotent.
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT [TYPE WRAP FROM "d.oxfile"]
                IMPORT [TYPE WRAP FROM "f.oxfile"]
                ECHO "ok"
            "#},
        )
        .expect("same-shape re-harvest from another file stays idempotent");
}

/// Script alias to a custom host type introspects under the alias
/// name: `TYPE MY_TAG = TEST::TAG` describes as `MY_TAG`, never as
/// the host descriptor `TAG`.
#[test]
fn type_describe_alias_to_custom_reports_alias() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![Tag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                TYPE MY_TAG = TEST::TAG
                LET $info: MAP<name: STRING, summary: STRING, docs: STRING> = TYPE_DESCRIBE("MY_TAG")
                ASSERT_EQ $info.name "MY_TAG"
                ASSERT_CONTAINS $info.summary "TEST::TAG"
            "#},
        )
        .expect("alias to custom describes under alias name");
}

/// `MAX_GENERIC_DEPTH` is exact and order-independent: a 13-hop
/// scalar alias chain fails whether it sorts head-first (`A0`)
/// or tail-first (`Z0`), and an 8-hop chain passes either way.
/// Alphabetical build order must never decide the budget.
#[test]
fn generic_depth_parity_across_identifier_order() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for prefix in ["A", "Z"] {
        let mut lines = vec!["IMPORT [STD]".to_string()];
        for n in (0..13).rev() {
            if n == 12 {
                lines.push(format!("TYPE {prefix}12 = INT"));
            } else {
                lines.push(format!("TYPE {prefix}{n} = {prefix}{}", n + 1));
            }
        }
        lines.push(format!("LET $x: {prefix}0 = 1"));
        let script = lines.join("\n") + "\n";
        let err = Engine::new()
            .run_script(&root, &script)
            .expect_err("13-hop chain must fail regardless of prefix");
        assert!(
            err.to_string().contains("maximum generic depth"),
            "{prefix} chain must hit depth, got: {err}"
        );
    }
    for prefix in ["A", "Z"] {
        let mut lines = vec!["IMPORT [STD]".to_string()];
        for n in (0..8).rev() {
            if n == 7 {
                lines.push(format!("TYPE {prefix}7 = INT"));
            } else {
                lines.push(format!("TYPE {prefix}{n} = {prefix}{}", n + 1));
            }
        }
        lines.push(format!("LET $x: {prefix}0 = 1"));
        lines.push("ECHO \"ok\"".to_string());
        let script = lines.join("\n") + "\n";
        Engine::new()
            .run_script(&root, &script)
            .expect("8-hop chain must pass regardless of prefix");
    }
}

/// Depth-8 `LIST` nesting budgets identically for inline uses,
/// local aliases, qualified reads, harvests, and unions.
/// `TYPE U = INT | STRING` costs nothing extra: wrapping it in
/// 8 `LIST`s passes exactly like the inline union.
#[test]
fn generic_depth_parity_across_alias_harvest_qualified_union() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    fn list_nesting(inner: &str, depth: usize) -> String {
        let mut out = inner.to_string();
        for _ in 0..depth {
            out = format!("LIST<{out}>");
        }
        out
    }
    let deep8 = list_nesting("INT", 8);
    // Inline depth-8 passes.
    Engine::new()
        .run_script(
            &root,
            &format!("IMPORT [STD]\nLET $x: {deep8} = []\nECHO \"ok\"\n"),
        )
        .expect("inline depth-8 passes");
    // Local alias depth-8 passes; depth-9 fails.
    let deep9 = list_nesting("INT", 9);
    Engine::new()
        .run_script(
            &root,
            &format!("IMPORT [STD]\nTYPE T8 = {deep8}\nLET $x: T8 = []\nECHO \"ok\"\n"),
        )
        .expect("local depth-8 passes");
    let err = Engine::new()
        .run_script(
            &root,
            &format!("IMPORT [STD]\nTYPE T9 = {deep9}\nLET $x: T9 = []\n"),
        )
        .expect_err("local depth-9 must fail");
    assert!(
        err.to_string().contains("maximum generic depth"),
        "depth-9 must hit depth, got: {err}"
    );
    // Qualified read of an exported depth-8 type passes.
    write_lib(
        &root,
        "lib.oxfile",
        &format!("TYPE T8 = {deep8}\nEXPORT [TYPE T8]\n"),
    );
    Engine::new()
        .run_script(
            &root,
            "IMPORT [STD, \"lib.oxfile\" AS L]\nLET $x: L::T8 = []\nECHO \"ok\"\n",
        )
        .expect("qualified depth-8 passes");
    // Harvest of an exported depth-8 type passes at import time.
    Engine::new()
        .run_script(
            &root,
            "IMPORT [STD]\nIMPORT [TYPE T8 FROM \"lib.oxfile\"]\nLET $x: T8 = []\nECHO \"ok\"\n",
        )
        .expect("harvested depth-8 passes");
    // Union alias costs nothing extra: 8 LISTs over `U` pass.
    Engine::new()
        .run_script(
            &root,
            &format!(
                "IMPORT [STD]\nTYPE U = INT | STRING\nTYPE W8 = {outer}\nLET $x: W8 = []\nECHO \"ok\"\n",
                outer = list_nesting("U", 8),
            ),
        )
        .expect("union alias depth-8 passes");
}

/// Multiple targets under one alias never first-win: the same alias
/// bound to a file export on one conditional branch and to an aliased
/// host harvest on another, with distinct shapes, fails closed as
/// ambiguous instead of picking a branch. Distinct guards keep both
/// imports live (neither dead nor shadowed).
#[test]
fn cross_branch_file_vs_host_alias_collision() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE W = MAP<k: INT>
            EXPORT [TYPE W]
        "#},
    );
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "W",
            fields: std::sync::Arc::from([Field {
                name: "k".to_string(),
                ty: TypeTag::String,
                docs: "",
                optional: false,
                default: None,
                alias: None,
            }]),
        }],
        literal_types: vec![],
        states: vec![],
    });
    let err = engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                [env:OXDOCK_FILE_BRANCH] IMPORT ["lib.oxfile" AS L]
                [env:OXDOCK_HOST_BRANCH] IMPORT [TYPE W FROM "TEST" AS L]
                LET $x: L::W = {k: 1}
            "#},
        )
        .expect_err("file-vs-host alias collision must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("ambiguous"),
        "collision must name ambiguity, got: {err}"
    );
}

/// Bare harvests collide across file and host sources too: the same
/// bare name harvested from a file and from a host module with
/// distinct shapes fails closed instead of picking one.
#[test]
fn file_vs_host_bare_harvest_collision() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE W = MAP<k: INT>
            EXPORT [TYPE W]
        "#},
    );
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "W",
            fields: std::sync::Arc::from([Field {
                name: "k".to_string(),
                ty: TypeTag::String,
                docs: "",
                optional: false,
                default: None,
                alias: None,
            }]),
        }],
        literal_types: vec![],
        states: vec![],
    });
    let err = engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                IMPORT [TYPE W FROM "lib.oxfile"]
                IMPORT [TYPE W FROM "TEST"]
                ECHO "ok"
            "#},
        )
        .expect_err("file-vs-host bare harvest collision must fail");
    assert!(
        err.to_string().contains("collides"),
        "collision names the conflict: {err}"
    );
}

/// Earliest-call gating for host imports: a top-level call before
/// `IMPORT [TEST]` fails closed statically (the runtime call would
/// read uninitialized state), even when the call site is skipped at
/// runtime by an unset env guard. Calling after the import passes.
#[test]
fn call_before_host_import_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "W",
            fields: emp_fields(),
        }],
        literal_types: vec![],
        states: vec![],
    });
    let err = engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                FUNC F(): STRING {
                    LET $t: TEST::W = {name: "a"}
                    RETURN $t.name
                }
                [env:OXDOCK_SCOPING_PROBE] {
                    LET $r: STRING = F()
                }
                IMPORT [TEST]
                ECHO "ok"
            "#},
        )
        .expect_err("call before host import must fail statically");
    assert!(
        err.to_string().contains("unknown type"),
        "gate names the unimported type: {err}"
    );
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                FUNC F(): STRING {
                    LET $t: TEST::W = {name: "a"}
                    RETURN $t.name
                }
                LET $r: STRING = F()
                WRITE out.txt "{{ $r }}"
            "#},
        )
        .expect("call after host import passes");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "a");
}

/// Earliest-call gating for file harvests at the entry: a top-level
/// call before `IMPORT [TYPE T ...]` fails closed statically, even
/// when skipped at runtime. The ordered form passes. (Qualified
/// alias uses additionally gate on the module itself: `L::T` before
/// the alias import reports the unknown module.)
#[test]
fn call_before_file_import_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE T = MAP<x: STRING>
            EXPORT [TYPE T]
        "#},
    );
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                FUNC F(): STRING {
                    LET $t: T = {x: "hi"}
                    RETURN $t.x
                }
                [env:OXDOCK_SCOPING_PROBE] {
                    LET $r: STRING = F()
                }
                IMPORT [TYPE T FROM "lib.oxfile"]
                ECHO "ok"
            "#},
        )
        .expect_err("call before file harvest must fail statically");
    assert!(
        err.to_string().contains("unknown type"),
        "gate names the unharvested type: {err}"
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT [TYPE T FROM "lib.oxfile"]
                FUNC F(): STRING {
                    LET $t: T = {x: "hi"}
                    RETURN $t.x
                }
                LET $r: STRING = F()
                WRITE out.txt "{{ $r }}"
            "#},
        )
        .expect("call after file harvest passes");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "hi");
}

/// Nested bodies inherit the caller's earliest truncation: a nested
/// `FUNC` called (via its outer) before an import observes only
/// pre-call imports, even though its definition sits after them
/// textually. Uncalled nested bodies keep the full union (lenient
/// dead code). Before the earliest-call patch covered nested defs,
/// the inner body kept the full unit table and missed the gate.
#[test]
fn nested_call_before_import_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE T = MAP<x: STRING>
            FUNC MK($x: STRING): T {
                LET $t: T = {x: $x}
                RETURN $t
            }
            EXPORT [TYPE T, FUNC MK]
        "#},
    );
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                FUNC OUTER(): STRING {
                    FUNC INNER(): STRING {
                        LET $t: L::T = L::MK("hi")
                        RETURN $t.x
                    }
                    RETURN INNER()
                }
                [env:OXDOCK_SCOPING_PROBE] {
                    LET $r: STRING = OUTER()
                }
                IMPORT ["lib.oxfile" AS L]
                ECHO "ok"
            "#},
        )
        .expect_err("nested call before import must fail statically");
    assert!(
        err.to_string().contains("unknown"),
        "gate names the unimported alias: {err}"
    );
}

/// Disjoint sibling branches reuse one bare name with distinct
/// shapes: each `IF`/`ELSE` arm resolves its own harvest shape for
/// bare uses, `LIST<T>`, and `FUNC` params. The frozen table holds
/// the first shape for listings; the walk leaf serves each arm's
/// own shape exactly like the runtime scope frames.
#[test]
fn disjoint_branch_harvest_shapes_resolve_per_scope() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "a.oxfile",
        indoc! {r#"
            TYPE T = MAP<x: STRING>
            EXPORT [TYPE T]
        "#},
    );
    write_lib(
        &root,
        "b.oxfile",
        indoc! {r#"
            TYPE T = MAP<x: INT>
            EXPORT [TYPE T]
        "#},
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                LET $flag: BOOL = true
                IF $flag {
                    IMPORT [TYPE T FROM "a.oxfile"]
                    LET $v: T = {x: "hi"}
                    LET $l: LIST<T> = [{x: "yo"}]
                    WRITE out.txt "{{ $v.x }}"
                } ELSE {
                    IMPORT [TYPE T FROM "b.oxfile"]
                    LET $v: T = {x: 1}
                    LET $l: LIST<T> = [{x: 2}]
                    WRITE out.txt "other"
                }
            "#},
        )
        .expect("disjoint branches resolve per scope");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "hi");
}

/// Same-block distinct harvests fail closed: two bare harvests of
/// one name with different shapes in the same block collide like
/// the runtime scope frame does, instead of first-wins silently
/// picking one.
#[test]
fn same_block_harvest_collision_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "a.oxfile",
        indoc! {r#"
            TYPE T = MAP<x: STRING>
            EXPORT [TYPE T]
        "#},
    );
    write_lib(
        &root,
        "b.oxfile",
        indoc! {r#"
            TYPE T = MAP<x: INT>
            EXPORT [TYPE T]
        "#},
    );
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                LET $flag: BOOL = true
                IF $flag {
                    IMPORT [TYPE T FROM "a.oxfile"]
                    IMPORT [TYPE T FROM "b.oxfile"]
                    ECHO "ok"
                }
            "#},
        )
        .expect_err("same-block distinct harvests must collide");
    assert!(
        err.to_string().contains("collides") || err.to_string().contains("ambiguous"),
        "collision names the conflict: {err}"
    );
}

/// Cross-unit isolation: a file cannot observe the entry's private
/// `FUNC`s, and an entry call before its module import fails at the
/// call site (the callee body itself keeps the file's full union
/// because init always runs before any external call lands).
/// Full union for external calls is sound, not a gap: init order
/// guarantees the whole file ran.
#[test]
fn cross_unit_isolation_holds() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            FUNC F(): STRING {
                RETURN "lib"
            }
            EXPORT [F]
        "#},
    );
    // File cannot see entry's private func.
    write_lib(
        &root,
        "caller.oxfile",
        indoc! {r#"
            FUNC G(): STRING {
                RETURN F()
            }
            EXPORT [G]
        "#},
    );
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                FUNC F(): STRING {
                    RETURN "entry"
                }
                IMPORT ["caller.oxfile" AS C]
                LET $r: STRING = C::G()
            "#},
        )
        .expect_err("file calling entry func must fail");
    assert!(
        err.to_string().contains("unknown"),
        "isolation names the unknown callee: {err}"
    );
    // Entry calling before import fails at the call site.
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                LET $r: STRING = L::F()
                IMPORT ["lib.oxfile" AS L]
            "#},
        )
        .expect_err("entry call before import must fail");
    assert!(
        err.to_string().contains("unknown"),
        "gate names the unimported alias: {err}"
    );
}

/// Full-file imports register views after init: an `.oxfile` declaring
/// `IMPORT [STD, TEST]` and exporting `FUNC ECHO_TAG($t: TEST::TAG)`
/// plus `FUNC USE_HARVEST($x: T)` (with `T` from another file)
/// resolves both signatures when imported via `AS L`. Before the
/// post-init registration fix, phase-one resolved views before
/// `ensure_module_init` ran, so both signatures failed unknown.
#[test]
fn imported_file_with_host_and_harvest_signatures_resolves() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "types.oxfile",
        indoc! {r#"
            TYPE T = MAP<x: STRING>
            EXPORT [TYPE T]
        "#},
    );
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            IMPORT [STD, TEST]
            IMPORT [TYPE T FROM "types.oxfile"]
            FUNC ECHO_TAG($t: TEST::TAG): TEST::TAG {
                RETURN $t
            }
            FUNC USE_HARVEST($x: T): T {
                RETURN $x
            }
            EXPORT [FUNC ECHO_TAG, FUNC USE_HARVEST]
        "#},
    );
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![Tag::descriptor()],
        record_schemas: vec![],
        literal_types: vec![],
        states: vec![],
    });
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                IMPORT ["lib.oxfile" AS L]
                LET $t: TEST::TAG = MAKE_TAG()
                LET $echo: TEST::TAG = L::ECHO_TAG($t)
                LET $v: MAP<x: STRING> = L::USE_HARVEST({x: "hi"})
                LET $s: STRING = $v.x
                WRITE out.txt "{{ $s }}:{{ READ_TAG($echo) }}"
            "#},
        )
        .expect("lib with host and harvest signatures resolves");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "hi:demo");
}

/// Function-local harvests never poison the unit table: a `FUNC LOCAL`
/// body harvesting `T` from `a.oxfile` placed above a top-level harvest
/// of `T` from `b.oxfile` (distinct shapes) keeps both scopes precise.
/// The frozen table holds only the top-level shape; the local shape
/// resolves through live frames. Before the `top_level == false`
/// exclusion, the local seeded first and the top-level collided.
#[test]
fn function_local_harvest_never_poisons_unit_table() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "a.oxfile",
        indoc! {r#"
            TYPE T = MAP<x: INT>
            EXPORT [TYPE T]
        "#},
    );
    write_lib(
        &root,
        "b.oxfile",
        indoc! {r#"
            TYPE T = MAP<y: STRING>
            EXPORT [TYPE T]
        "#},
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                FUNC LOCAL(): STRING {
                    IMPORT [TYPE T FROM "a.oxfile"]
                    LET $v: T = {x: 1}
                    RETURN "local-ok"
                }
                LET $r: STRING = LOCAL()
                IMPORT [TYPE T FROM "b.oxfile"]
                LET $v: T = {y: "hi"}
                WRITE out.txt "{{ $v.y }}:{{ $r }}"
            "#},
        )
        .expect("local and top-level harvests coexist");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "hi:local-ok");
}

/// Nested bare-harvest inheritance: calling `OUTER()` before
/// `IMPORT [TYPE T ...]` gates `INNER()` too. The inner body inherits
/// the outer's truncated seed instead of resetting to the full union,
/// so it fails closed exactly like the runtime call floor does.
#[test]
fn nested_bare_harvest_call_before_import_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE T = MAP<x: STRING>
            EXPORT [TYPE T]
        "#},
    );
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                FUNC OUTER(): STRING {
                    FUNC INNER(): STRING {
                        LET $t: T = {x: "hi"}
                        RETURN $t.x
                    }
                    RETURN INNER()
                }
                [env:OXDOCK_SCOPING_PROBE] {
                    LET $r: STRING = OUTER()
                }
                IMPORT [TYPE T FROM "lib.oxfile"]
                ECHO "ok"
            "#},
        )
        .expect_err("nested bare harvest before import must fail");
    assert!(
        err.to_string().contains("unknown"),
        "gate names the unharvested type: {err}"
    );
}

/// `--dry-run` validation with plugin (host) types: the shared
/// closure validator accepts qualified and bare host types after
/// `IMPORT [STD, TEST]`, and the dry-run listing expands without
/// executing. Unknown names fail closed the same way.
#[test]
fn dry_run_validation_with_host_types() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    fn tag_module() -> HostModule<MockProcessManager> {
        HostModule {
            name: "TEST".to_string(),
            funcs: vec![MakeTag::registration(), ReadTag::registration()],
            types: vec![Tag::descriptor()],
            record_schemas: vec![],
            literal_types: vec![],
            states: vec![],
        }
    }
    let mut table = oxdock_core::std_module_table();
    table.modules.insert("TEST".to_string(), None);
    let script = indoc! {r#"
        IMPORT [STD, TEST]
        LET $t: TEST::TAG = MAKE_TAG()
        LET $u: TAG = MAKE_TAG()
        LET $s: STRING = READ_TAG($t)
    "#};
    let steps =
        oxdock_core::parse_script_with_modules(script, table.clone()).expect("parses with TEST");
    let fs: Box<dyn WorkspaceFs> =
        Box::new(PathResolver::new(root.as_path(), root.as_path()).unwrap());
    oxdock_core::validate_steps_with_fs_modules_and_entry(fs, &steps, vec![tag_module()], None)
        .expect("dry-run validation accepts host types");
    let fs: Box<dyn WorkspaceFs> =
        Box::new(PathResolver::new(root.as_path(), root.as_path()).unwrap());
    let graph = compile_graph_with_fs_modules_and_entry(fs, &steps, vec![tag_module()], None)
        .expect("listing compiles");
    let listing = dry_run_listing(&DryRunInput {
        graph: &graph,
        entry_label: "<stdin>",
    })
    .expect("dry-run listing expands");
    assert_eq!(listing.len(), 3, "listing previews every step: {listing:?}");
    let bad = oxdock_core::parse_script_with_modules(
        "IMPORT [STD, TEST]\nLET $x: NOPE = MAKE_TAG()\n",
        table,
    )
    .expect("parses");
    let fs: Box<dyn WorkspaceFs> =
        Box::new(PathResolver::new(root.as_path(), root.as_path()).unwrap());
    let err =
        oxdock_core::validate_steps_with_fs_modules_and_entry(fs, &bad, vec![tag_module()], None)
            .expect_err("unknown host type fails dry-run validation");
    assert!(
        err.to_string().contains("unknown type"),
        "gate names the type: {err}"
    );
}

/// Earliest-call gating inside `.oxfile` init: a top-level call
/// before the file's own `IMPORT [TYPE T ...]` fails closed
/// statically (init runs lexically, so the runtime call would read
/// uninitialized state). The ordered file passes end to end.
#[test]
fn file_init_call_before_harvest_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "types.oxfile",
        indoc! {r#"
            TYPE T = MAP<x: STRING>
            EXPORT [TYPE T]
        "#},
    );
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            FUNC F(): STRING {
                LET $t: T = {x: "a"}
                RETURN $t.x
            }
            [env:OXDOCK_SCOPING_PROBE] {
                LET $r: STRING = F()
            }
            IMPORT [TYPE T FROM "types.oxfile"]
            EXPORT [F]
        "#},
    );
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT ["lib.oxfile" AS L]
                LET $r: STRING = L::F()
            "#},
        )
        .expect_err("in-file call before harvest must fail statically");
    assert!(
        err.to_string().contains("unknown type"),
        "gate names the unharvested type: {err}"
    );
    write_lib(
        &root,
        "ordered.oxfile",
        indoc! {r#"
            IMPORT [TYPE T FROM "types.oxfile"]
            FUNC F(): STRING {
                LET $t: T = {x: "a"}
                RETURN $t.x
            }
            EXPORT [F]
        "#},
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT ["ordered.oxfile" AS O]
                LET $r: STRING = O::F()
                WRITE out.txt "{{ $r }}"
            "#},
        )
        .expect("ordered file passes");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "a");
}
/// `TYPE_DESCRIBE` site gating: `SCRIPT::` reads the unit-local
/// alias, compound spellings gate each leaf, bare harvests never
/// open qualifiers, and func-only aliases expose no types.
#[test]
fn type_describe_script_qualifier_passes() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                TYPE LOCAL_T = MAP<x: STRING>
                LET $info: MAP<ANY> = TYPE_DESCRIBE("SCRIPT::LOCAL_T")
                WRITE out.txt "{{ $info.name }}"
                LET $compound: MAP<ANY> = TYPE_DESCRIBE("LIST<SCRIPT::LOCAL_T>")
                WRITE compound.txt "{{ $compound.name }}"
            "#},
        )
        .expect("SCRIPT:: local describes");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "LOCAL_T");
    assert_eq!(
        read_trimmed(&root.join("compound.txt").unwrap()),
        "LIST<SCRIPT::LOCAL_T>"
    );
    for bad in ["SCRIPT::STRING", "SCRIPT::NOPE"] {
        let script = format!(
            "IMPORT [STD]\nTYPE LOCAL_T = MAP<x: STRING>\nLET $info: MAP<ANY> = TYPE_DESCRIBE(\"{bad}\")\n"
        );
        let err = Engine::new()
            .run_script(&root, &script)
            .expect_err(&format!("{bad} must fail closed"));
        assert!(
            diagnostic_chain_contains(&err, "unknown type"),
            "{bad} fails closed: {err:#}"
        );
    }
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                TYPE LOCAL_T = MAP<x: STRING>
                LET $info: MAP<ANY> = TYPE_DESCRIBE("SCRIPT::NOPE")
            "#},
        )
        .expect_err("SCRIPT::NOPE must fail closed");
    assert!(
        diagnostic_chain_contains(&err, "SCRIPT::NOPE"),
        "diagnostic preserves qualifier: {err:#}"
    );
}

#[test]
fn type_describe_script_qualifier_rejects_bare_harvest() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE PUBLIC_T = MAP<x: STRING>
            FUNC MK($x: STRING): STRING {
                RETURN $x
            }
            EXPORT [TYPE PUBLIC_T, FUNC MK]
        "#},
    );
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT [TYPE PUBLIC_T FROM "lib.oxfile"]
                LET $info: MAP<ANY> = TYPE_DESCRIBE("SCRIPT::PUBLIC_T")
            "#},
        )
        .expect_err("SCRIPT:: over bare harvest must fail closed");
    assert!(
        diagnostic_chain_contains(&err, "unknown type"),
        "SCRIPT::PUBLIC_T fails closed: {err:#}"
    );
}

#[test]
fn type_describe_myscript_alias_survives_script_strip() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE PUBLIC_T = MAP<x: STRING>
            FUNC MK($x: STRING): STRING {
                RETURN $x
            }
            EXPORT [TYPE PUBLIC_T, FUNC MK]
        "#},
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT ["lib.oxfile" AS MYSCRIPT]
                LET $info: MAP<ANY> = TYPE_DESCRIBE("MYSCRIPT::PUBLIC_T")
                WRITE out.txt "{{ $info.name }}"
                LET $compound: MAP<ANY> = TYPE_DESCRIBE("LIST<MYSCRIPT::PUBLIC_T>")
                WRITE compound.txt "{{ $compound.name }}"
            "#},
        )
        .expect("MYSCRIPT alias describes");
    assert!(
        read_trimmed(&root.join("out.txt").unwrap()).contains("PUBLIC_T"),
        "MYSCRIPT qualifier describes"
    );
    assert_eq!(
        read_trimmed(&root.join("compound.txt").unwrap()),
        "LIST<MYSCRIPT::PUBLIC_T>"
    );
}

#[test]
fn type_describe_compound_leaf_gates_on_executed_import() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE PUBLIC_T = MAP<x: STRING>
            FUNC MK($x: STRING): STRING {
                RETURN $x
            }
            EXPORT [TYPE PUBLIC_T, FUNC MK]
        "#},
    );
    Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT ["lib.oxfile" AS L]
                LET $info: MAP<ANY> = TYPE_DESCRIBE("LIST<L::PUBLIC_T>")
                WRITE out.txt "{{ $info.name }}"
            "#},
        )
        .expect("executed compound describes");
    assert_eq!(
        read_trimmed(&root.join("out.txt").unwrap()),
        "LIST<L::PUBLIC_T>"
    );
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                ENV OXDOCK_SKIP = ""
                [env:OXDOCK_SKIP] IMPORT ["lib.oxfile" AS L]
                LET $info: MAP<ANY> = TYPE_DESCRIBE("LIST<L::PUBLIC_T>")
            "#},
        )
        .expect_err("skipped compound must fail");
    assert!(
        diagnostic_chain_contains(&err, "unknown type"),
        "skipped leaf fails closed: {err:#}"
    );
}

#[test]
fn type_describe_bare_harvest_never_opens_qualifier() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let engine = engine_with_two_host_types();
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT [TYPE T1 FROM "TEST"]
                LET $ok: MAP<ANY> = TYPE_DESCRIBE("T1")
                WRITE out.txt "{{ $ok.name }}"
            "#},
        )
        .expect("bare harvest describes");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "T1");
    for bad in ["TEST::T1", "TEST::T2"] {
        let err = engine
            .run_script(
                &root,
                &format!(
                    "IMPORT [STD]\nIMPORT [TYPE T1 FROM \"TEST\"]\nLET $bad: MAP<ANY> = TYPE_DESCRIBE(\"{bad}\")\n"
                ),
            )
            .expect_err("unimported module qualifier must fail");
        assert!(
            diagnostic_chain_contains(&err, "unknown type"),
            "{bad} fails closed: {err:#}"
        );
    }
}

#[test]
fn type_describe_func_only_alias_exposes_no_types() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_lib(
        &root,
        "lib.oxfile",
        indoc! {r#"
            TYPE PUBLIC_T = MAP<x: STRING>
            FUNC MK($x: STRING): STRING {
                RETURN $x
            }
            EXPORT [TYPE PUBLIC_T, FUNC MK]
        "#},
    );
    let err = Engine::new()
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD]
                IMPORT [FUNC MK FROM "lib.oxfile" AS L]
                LET $bad: MAP<ANY> = TYPE_DESCRIBE("L::PUBLIC_T")
            "#},
        )
        .expect_err("func-only alias exposes no types");
    assert!(
        diagnostic_chain_contains(&err, "unknown type"),
        "allowlist gates the base: {err:#}"
    );
}

/// A Rust enum shared as a closed OxDock string set: the macro
/// derives spellings and conversion, the host module registers the
/// set as a script-visible type, and both sides read one list.
#[oxdock_enum(rename_all = "kebab-case")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    FastPath,
    SlowPath,
}

/// Describe an optional mode: `Mode` when present, `none`
/// when the argument is omitted or `NULL`.
#[oxdock_func(pure, returns = TypeTag::String)]
fn describe_mode(
    /// Optional mode spelling.
    #[optional]
    #[literal_enum]
    mode: Option<Mode>,
) -> DiagnosticResult<Value> {
    Ok(Value::string(match mode {
        Some(mode) => mode.to_literal().to_string(),
        None => "none".to_string(),
    }))
}

fn mode_module<P: ProcessManager>() -> HostModule<P> {
    let mut module = HostModule::new("TEST");
    module.funcs = vec![DescribeMode::registration()];
    module.with_literal_type::<Mode>("MODE")
}

fn run_with_mode_host(root: &GuardedPath, script: &str) -> DiagnosticResult<EngineOutput> {
    let mut engine = Engine::new();
    engine.register_module(mode_module());
    engine.run_script(root, script)
}

#[test]
fn exported_enum_registers_as_literal_type() {
    // Derivation: spellings, round trip, and the shared tag.
    assert_eq!(Mode::VARIANTS, &["fast-path", "slow-path"]);
    assert_eq!(Mode::LITERALS, Mode::VARIANTS);
    assert_eq!(Mode::from_literal("fast-path"), Some(Mode::FastPath));
    assert_eq!(Mode::from_literal("FastPath"), None);
    assert_eq!(Mode::SlowPath.to_literal(), "slow-path");
    assert_eq!(
        Mode::oxdock_type_tag().name(),
        "\"fast-path\" | \"slow-path\""
    );

    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    // Bare and qualified spellings bind admitted members live.
    run_with_mode_host(
        &root,
        indoc! {r#"
            IMPORT [STD, TEST]
            LET $m: MODE = "fast-path"
            LET $q: TEST::MODE = "slow-path"
            ASSERT_EQ $m "fast-path"
            ASSERT_EQ $q "slow-path"
        "#},
    )
    .expect("admitted enum literals run");

    // A non-member fails naming the set and the value.
    let err = run_with_mode_host(
        &root,
        indoc! {r#"
            IMPORT [STD, TEST]
            LET $m: MODE = "bogus"
        "#},
    )
    .expect_err("non-member enum literal must fail");
    assert!(
        diagnostic_chain_contains(
            &err,
            "expected `\"fast-path\" | \"slow-path\"`, got `\"bogus\"`"
        ),
        "gate names the exported set: {err:#}"
    );

    // Dry-run validation applies the same gate without executing.
    let mut table = oxdock_core::std_module_table();
    table.modules.insert("TEST".to_string(), None);
    let bad = oxdock_core::parse_script_with_modules(
        "IMPORT [STD, TEST]\nLET $m: MODE = \"bogus\"\n",
        table.clone(),
    )
    .expect("parses");
    let fs: Box<dyn WorkspaceFs> =
        Box::new(PathResolver::new(root.as_path(), root.as_path()).unwrap());
    let err = oxdock_core::validate_steps_with_fs_modules_and_entry(
        fs,
        &bad,
        vec![mode_module::<MockProcessManager>()],
        None,
    )
    .expect_err("dry-run must reject non-member enum literals");
    assert!(
        format!("{err}").contains("expected `\"fast-path\" | \"slow-path\"`, got `\"bogus\"`"),
        "dry-run gate names the exported set: {err}"
    );

    let good = oxdock_core::parse_script_with_modules(
        "IMPORT [STD, TEST]\nLET $m: MODE = \"fast-path\"\n",
        table,
    )
    .expect("parses");
    let fs: Box<dyn WorkspaceFs> =
        Box::new(PathResolver::new(root.as_path(), root.as_path()).unwrap());
    oxdock_core::validate_steps_with_fs_modules_and_entry(
        fs,
        &good,
        vec![mode_module::<MockProcessManager>()],
        None,
    )
    .expect("dry-run validation accepts admitted enum literals");
}

#[test]
fn exported_enum_optional_literal_param_binds() {
    // Audit directive 6: `#[optional] #[literal_enum] mode:
    // Option<Mode>` extracts `None` when omitted or `NULL`, the
    // enum when present, and carries the closed set in metadata.
    match <DescribeMode as OxDockFn<MockProcessManager>>::registration() {
        HostRegistration::Stateful { meta, .. }
        | HostRegistration::Pure { meta, .. }
        | HostRegistration::Both { meta, .. } => {
            let params = meta.params.expect("params declared");
            assert_eq!(params.len(), 1);
            assert_eq!(params[0].allowed, Some(Mode::VARIANTS));
            assert!(params[0].optional, "trailing optional param");
            let tag = params[0].param_type.clone().expect("tag declared");
            assert!(
                matches!(&tag, TypeTag::Union(_, members)
                    if members.iter().any(|m| matches!(m, TypeTag::LiteralUnion(..)))
                        && members.iter().any(|m| matches!(m, TypeTag::Null))),
                "param tag admits the set beside NULL: {tag:?}"
            );
        }
    }

    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_with_mode_host(
        &root,
        indoc! {r#"
            IMPORT [STD, TEST]
            LET $omitted: STRING = DESCRIBE_MODE()
            LET $present: STRING = DESCRIBE_MODE("fast-path")
            LET $null_mode: MODE|NULL = null
            LET $null: STRING = DESCRIBE_MODE($null_mode)
            ASSERT_EQ $omitted "none"
            ASSERT_EQ $present "fast-path"
            ASSERT_EQ $null "none"
        "#},
    )
    .expect("optional literal enum binds omitted, present, and null");

    let err = run_with_mode_host(
        &root,
        indoc! {r#"
            IMPORT [STD, TEST]
            LET $bad: STRING = DESCRIBE_MODE("bogus")
        "#},
    )
    .expect_err("non-member optional literal must fail");
    assert!(
        diagnostic_chain_contains(&err, "\"bogus\""),
        "failure names the bogus value: {err:#}"
    );
}

#[test]
fn exported_enum_inspect_names_literal_set() {
    // Audit directive 8: `INSPECT` names the closed set for both a
    // script-defined literal union and a host-exported one, so the
    // sets are visible through the same introspection surface as
    // every other declared type.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_with_mode_host(
        &root,
        indoc! {r#"
            IMPORT [STD, TEST]
            TYPE ROLE = "full" | "prose"
            LET $r: ROLE = "full"
            LET $script_info: MAP<ANY> = INSPECT($r)
            LET $script_type: STRING = $script_info.type
            ASSERT_EQ $script_type "\"full\" | \"prose\""
            LET $m: MODE = "fast-path"
            LET $host_info: MAP<ANY> = INSPECT($m)
            LET $host_type: STRING = $host_info.type
            ASSERT_EQ $host_type "\"fast-path\" | \"slow-path\""
        "#},
    )
    .expect("INSPECT names both literal sets");
}

/// Hand-written empty closed set: construction paths must refuse it
/// loudly instead of minting a bottom type.
#[derive(Clone, Copy)]
struct EmptyMode;

impl OxDockLiteralEnum for EmptyMode {
    const VARIANTS: &'static [&'static str] = &[];

    fn from_literal(_value: &str) -> Option<Self> {
        None
    }

    fn to_literal(self) -> &'static str {
        unreachable!("empty set has no literals")
    }
}

#[test]
#[should_panic(expected = "at least one variant")]
fn with_literal_type_rejects_empty_enum() {
    let _module =
        HostModule::<MockProcessManager>::new("TEST").with_literal_type::<EmptyMode>("EMPTY");
}

#[test]
#[should_panic(expected = "at least one variant")]
fn hand_built_empty_literal_entry_rejects_at_registration() {
    let mut engine = Engine::new();
    let mut module = HostModule::new("TEST");
    module.literal_types.push(LiteralTypeEntry {
        name: "EMPTY",
        variants: &[],
    });
    engine.register_module(module);
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let _ = engine.run_script(&root, "IMPORT [TEST]\n");
}
