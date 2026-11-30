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
    engine.register_type::<Tag>();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![],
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
        IMPORT [[TYPE TAG FROM "TEST"]]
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
            IMPORT [[TYPE NOPE FROM "TEST"]]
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
    // `collect_type_aliases` rejects names the host owns: a custom
    // type and a registered record schema both win over `TYPE`.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let mut engine = Engine::new();
    engine.register_type::<Tag>();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![],
        record_schemas: vec![RecordSchema {
            name: "EMP",
            fields: emp_fields(),
        }],
        states: vec![],
    });
    let err = engine
        .run_script(&root, "TYPE TAG = MAP\n")
        .expect_err("host type collision must fail");
    assert!(
        err.to_string()
            .contains("collides with registered host type `TAG`"),
        "{err}"
    );
    let err = engine
        .run_script(&root, "TYPE EMP = MAP\n")
        .expect_err("schema collision must fail");
    assert!(
        err.to_string()
            .contains("collides with registered record schema `EMP`"),
        "{err}"
    );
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
    engine.register_type::<Tag>();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![],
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
    engine.register_type::<Matrix>();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![
            MakeMatrix::registration(),
            MatrixGet::registration(),
            MatrixRows::registration(),
        ],
        types: vec![],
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
    engine.register_type::<Tag>();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![],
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
#[should_panic(expected = "already registered for a different descriptor")]
fn conflicting_payload_type_for_live_name_panics() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let mut engine = Engine::new();
    engine.register_type::<Tag>();
    engine.register_module(HostModule {
        name: "TEST".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        types: vec![],
        record_schemas: vec![],
        states: vec![],
    });
    engine.register_type::<ImpostorTag>();
    engine
        .run_script(
            &root,
            indoc! {r#"
                IMPORT [STD, TEST]
                LET $t: TAG = MAKE_TAG()
            "#},
        )
        .unwrap();
}
