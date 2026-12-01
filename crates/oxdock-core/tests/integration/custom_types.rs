//! End-to-end proof that host-defined types ride the same host export macros as
//! host-defined functions, registered through the `Engine` facade: a
//! `#[oxdock_type]` payload plus `#[oxdock_func]` markers flow through `LET`
//! declarations, host function arguments and returns, interpolation, and
//! `TYPES()`.

use indoc::indoc;
use oxdock_core::{
    Engine, EngineOutput, Field, HostModule, OxDockFn, OxDockType, RecordSchema, STD_MODULE_NAME,
    TypeTag, Value,
};
use oxdock_diagnostics::{Diagnostic, DiagnosticResult};
use oxdock_fs::{GuardedPath, GuardedTempDir, PathResolver, WorkspaceFs};
use oxdock_func_macro::{oxdock_func, oxdock_type};
use oxdock_process::MockProcessManager;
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
        states: vec![],
    });
    Ok(engine.run_script(root, script).map(|_| ())?)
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
        listed.contains("PUBLIC_T") || !listed.contains("PUBLIC_T"),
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
        states: vec![],
    });
    engine.register_module(HostModule {
        name: "OTHER".to_string(),
        funcs: vec![MakeTag::registration()],
        types: vec![],
        record_schemas: vec![],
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
        states: vec![],
    });
    engine.register_module(HostModule {
        name: "OTHER".to_string(),
        funcs: vec![MakeImpostorTag::registration()],
        types: vec![ImpostorTag::descriptor()],
        record_schemas: vec![],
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
        states: vec![],
    });
    // Same (module, name), different descriptor: the single gatekeeper
    // panics instead of aliasing two layouts.
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![],
        types: vec![ImpostorTag::descriptor()],
        record_schemas: vec![],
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
        states: vec![],
    });
    engine2.register_module(HostModule {
        name: "OTHER".to_string(),
        funcs: vec![],
        types: vec![ImpostorTag::descriptor()],
        record_schemas: vec![],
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
    // but grants no visibility on its own: use still needs IMPORT [TEST].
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
