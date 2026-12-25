//! Tool table, JSON Schema projection, and argument mapping.

use oxdock_core::{FuncMeta, FuncParam};
use oxdock_mcp::{
    build_tool_table,
    schema::{is_json_compatible, schema_for_tag},
    tools::map_json_args,
};
use oxdock_parser::{SCRIPT_MODULE_NAME, TypeTag};
use serde_json::json;

use std::sync::Arc;

fn param(name: &str, tag: TypeTag) -> FuncParam {
    FuncParam {
        name: name.to_string(),
        param_type: Some(tag),
        allowed: None,
        docs: "",
        options: None,
        optional: false,
    }
}

fn meta(name: &str, params: Vec<FuncParam>) -> FuncMeta {
    meta_docs(name, params, "summary", "docs")
}

fn meta_docs(
    name: &str,
    params: Vec<FuncParam>,
    summary: &'static str,
    docs: &'static str,
) -> FuncMeta {
    FuncMeta {
        name: name.to_string(),
        module: SCRIPT_MODULE_NAME.to_string(),
        kind: oxdock_core::FuncKind::Script,
        params: Some(params),
        returns: None,
        rpn: false,
        summary,
        docs,
        examples: &[],
    }
}

#[test]
fn schema_leaves_map_to_json_types() {
    let cases = [
        (TypeTag::String, "string"),
        (TypeTag::Int, "integer"),
        (TypeTag::Float, "number"),
        (TypeTag::Bool, "boolean"),
        (TypeTag::Null, "null"),
        (TypeTag::List, "array"),
        (TypeTag::Map, "object"),
    ];
    for (tag, expected) in cases {
        let schema = schema_for_tag(&tag).expect("leaf schema");
        assert_eq!(schema["type"], expected, "{tag:?}");
    }
    assert!(schema_for_tag(&TypeTag::Any).expect("any").is_object());
    assert!(is_json_compatible(&TypeTag::Null));
}

#[test]
fn schema_null_and_nullable_union() {
    assert_eq!(
        schema_for_tag(&TypeTag::Null).expect("null schema"),
        json!({"type": "null"})
    );
    let nullable = TypeTag::Union(
        "STRING|NULL".into(),
        vec![TypeTag::String, TypeTag::Null].into(),
    );
    assert!(is_json_compatible(&nullable));
    assert_eq!(
        schema_for_tag(&nullable).expect("union schema"),
        json!({"anyOf": [{"type": "string"}, {"type": "null"}]})
    );
    assert_eq!(
        schema_for_tag(&TypeTag::ListOf(Arc::new(TypeTag::Null))).expect("list schema")["items"],
        json!({"type": "null"})
    );
}

#[test]
fn schema_nesting_projects() {
    let list_int = schema_for_tag(&TypeTag::ListOf(Arc::new(TypeTag::Int))).expect("list schema");
    assert_eq!(list_int["type"], "array");
    assert_eq!(list_int["items"]["type"], "integer");

    let map_values =
        schema_for_tag(&TypeTag::MapOf(Arc::new(TypeTag::String))).expect("map schema");
    assert_eq!(map_values["type"], "object");
    assert_eq!(map_values["additionalProperties"]["type"], "string");

    let record = schema_for_tag(&TypeTag::Record(
        vec![
            oxdock_parser::Field {
                name: "name".to_string(),
                ty: TypeTag::String,
                docs: "",
                optional: false,
                default: None,

                alias: None,
            },
            oxdock_parser::Field {
                name: "nick".to_string(),
                ty: TypeTag::String,
                docs: "",
                optional: true,
                default: None,

                alias: None,
            },
        ]
        .into(),
        false,
    ))
    .expect("record schema");
    assert_eq!(record["type"], "object");
    assert_eq!(record["required"], json!(["name"]));
    assert_eq!(record["additionalProperties"], json!(false));

    // An open record (trailing `...`) projects extras as admitted.
    let open = schema_for_tag(&TypeTag::Record(
        vec![oxdock_parser::Field {
            name: "name".to_string(),
            ty: TypeTag::String,
            docs: "",
            optional: false,
            default: None,
            alias: None,
        }]
        .into(),
        true,
    ))
    .expect("open record schema");
    assert_eq!(open["required"], json!(["name"]));
    assert_eq!(open["additionalProperties"], json!(true));

    let union = schema_for_tag(&TypeTag::Union(
        "STRING|INT".into(),
        vec![TypeTag::String, TypeTag::Int].into(),
    ))
    .expect("union schema");
    assert_eq!(union["anyOf"][0]["type"], "string");
    assert_eq!(union["anyOf"][1]["type"], "integer");

    // #342: literal unions render as string enums, nested included.
    let literals = TypeTag::literal_union(vec!["full".to_string(), "prose".to_string()]);
    assert!(is_json_compatible(&literals));
    let schema = schema_for_tag(&literals).expect("literal union schema");
    assert_eq!(schema["type"], "string");
    assert_eq!(schema["enum"], json!(["full", "prose"]));
    let nested = schema_for_tag(&TypeTag::ListOf(Arc::new(literals))).expect("nested schema");
    assert_eq!(nested["items"]["enum"], json!(["full", "prose"]));
}

#[test]
fn schema_rejects_opaque_types() {
    for tag in [
        TypeTag::Pipe,
        TypeTag::Duration,
        TypeTag::Path,
        TypeTag::Semaphore,
        TypeTag::Permit,
        TypeTag::Void,
    ] {
        schema_for_tag(&tag).expect_err(format!("{tag:?} must fail").as_str());
        assert!(!is_json_compatible(&tag));
    }
    assert!(is_json_compatible(&TypeTag::ListOf(Arc::new(TypeTag::Int))));
    assert!(!is_json_compatible(&TypeTag::ListOf(Arc::new(
        TypeTag::Pipe
    ))));
}

#[test]
fn schema_projects_handle_as_task_id_object() {
    assert!(is_json_compatible(&TypeTag::Handle));
    let schema = schema_for_tag(&TypeTag::Handle).expect("handle schema");
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["properties"]["task_id"]["type"], "integer");
    assert_eq!(schema["properties"]["task_id"]["minimum"], 1);
    assert_eq!(schema["required"], json!(["task_id"]));
    assert_eq!(schema["additionalProperties"], false);
    assert!(is_json_compatible(&TypeTag::ListOf(Arc::new(
        TypeTag::Handle
    ))));
    // Parameterized handles project identically: the payload is
    // phantom on the wire, so HANDLE<T> serves like HANDLE.
    let shaped = TypeTag::HandleOf(Arc::new(TypeTag::String));
    assert!(is_json_compatible(&shaped));
    let schema = schema_for_tag(&shaped).expect("HANDLE<T> schema");
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["properties"]["task_id"]["type"], "integer");
}

#[test]
fn tool_table_builds_schema_and_validates() {
    let metas = vec![meta(
        "SCRIPT::ADD",
        vec![param("a", TypeTag::Int), param("b", TypeTag::Int)],
    )];
    let table = build_tool_table(metas, &Default::default()).expect("table");
    assert_eq!(table.len(), 1);
    assert_eq!(table[0].name, "ADD");
    assert_eq!(table[0].qualified, "SCRIPT::ADD");
    assert_eq!(table[0].input_schema["required"], json!(["a", "b"]));
}

#[test]
fn tool_table_rejects_duplicates_and_opaque() {
    let dupes = vec![meta("SCRIPT::FOO", vec![]), meta("SCRIPT::FOO", vec![])];
    build_tool_table(dupes, &Default::default()).expect_err("duplicates must fail");

    let opaque = vec![meta("SCRIPT::P", vec![param("p", TypeTag::Pipe)])];
    build_tool_table(opaque, &Default::default()).expect_err("opaque params must fail");

    let mut returns_pipe = meta("SCRIPT::Q", vec![]);
    returns_pipe.returns = Some(TypeTag::Pipe);
    build_tool_table(vec![returns_pipe], &Default::default())
        .expect_err("opaque returns must fail");

    let mut returns_handle = meta("SCRIPT::H", vec![param("t", TypeTag::Handle)]);
    returns_handle.returns = Some(TypeTag::Handle);
    let table = build_tool_table(vec![returns_handle], &Default::default())
        .expect("handle signatures must serve");
    assert_eq!(table[0].input_schema["properties"]["t"]["type"], "object");
    assert_eq!(
        table[0].output_schema["properties"]["result"]["type"],
        "object"
    );
}

#[test]
fn tool_description_prefers_script_docs() {
    use std::collections::HashMap;
    let metas = vec![meta("SCRIPT::FOO", vec![])];
    let mut docs = HashMap::new();
    docs.insert(
        "SCRIPT::FOO".to_string(),
        (
            "Adds one.".to_string(),
            "Adds one.\nSecond line.".to_string(),
        ),
    );
    let table = build_tool_table(metas, &docs).expect("table");
    assert_eq!(table[0].description, "Adds one.\nSecond line.");
}

#[test]
fn tool_description_falls_back_to_meta() {
    use std::collections::HashMap;
    let metas = vec![meta("SCRIPT::FOO", vec![])];
    let table = build_tool_table(metas, &HashMap::new()).expect("table");
    assert_eq!(table[0].description, "summary\ndocs");
}

#[test]
fn tool_description_empty_without_any_docs() {
    use std::collections::HashMap;
    let metas = vec![meta_docs("SCRIPT::FOO", vec![], "", "")];
    let table = build_tool_table(metas, &HashMap::new()).expect("table");
    assert_eq!(table[0].description, "");
}

#[test]
fn map_json_args_orders_and_fills() {
    let params = vec![param("a", TypeTag::Int), param("b", TypeTag::Int)];
    let values = map_json_args(&params, &json!({"b": 3, "a": 2})).expect("ordered");
    assert_eq!(values.len(), 2);
    assert_eq!(values[0].as_i64(), Some(2));
    assert_eq!(values[1].as_i64(), Some(3));

    map_json_args(&params, &json!({"a": 1})).expect_err("missing required must fail");
    map_json_args(&params, &json!({"a": 1, "b": 2, "c": 3})).expect_err("surplus must fail");
    map_json_args(&params, &json!([1, 2])).expect_err("non-object must fail");
}

#[test]
fn map_json_args_distinguishes_json_null_from_string_null() {
    // JSON-RPC args arrive typed: `json_to_value` keeps JSON `null`
    // and the JSON string `"null"` apart, and dispatch must too.
    let params = vec![param(
        "x",
        TypeTag::Union(
            "STRING|NULL".into(),
            vec![TypeTag::String, TypeTag::Null].into(),
        ),
    )];
    let null_values = map_json_args(&params, &json!({"x": null})).expect("json null maps");
    assert!(
        null_values[0].is_null(),
        "JSON null stays null: {:?}",
        null_values[0]
    );
    let string_values = map_json_args(&params, &json!({"x": "null"})).expect("json string maps");
    assert_eq!(
        string_values[0].as_str(),
        Some("null"),
        "JSON string stays the word"
    );
}

#[test]
fn map_json_args_projects_handles_through_task_id() {
    use oxdock_mcp::tools::value_to_json_result;
    let params = vec![param("t", TypeTag::Handle)];
    let values = map_json_args(&params, &json!({"t": {"task_id": 7}})).expect("handle maps");
    assert_eq!(values[0].as_handle(), Some(7));

    map_json_args(&params, &json!({"t": 7})).expect_err("bare integer must fail");
    map_json_args(&params, &json!({"t": {"task_id": 0}})).expect_err("zero id must fail");
    map_json_args(&params, &json!({"t": {"task_id": 7, "x": 1}}))
        .expect_err("surplus keys must fail");
    map_json_args(&params, &json!({"t": {"task_id": "7"}})).expect_err("string id must fail");
    map_json_args(&params, &json!({})).expect_err("missing handle must fail");

    let back = value_to_json_result(Some(&TypeTag::Handle), &values[0]).expect("round trip");
    assert_eq!(back, json!({"task_id": 7}));
}

#[test]
fn output_envelope_is_always_an_object() {
    use oxdock_mcp::{output_schema_for, wrap_structured};
    // Bare primitives wrap intact: the client-reported contract bug.
    for value in [json!(6), json!("hi"), json!(true), json!([1, 2])] {
        let wrapped = wrap_structured(value.clone());
        assert!(wrapped.is_object(), "{wrapped}");
        assert_eq!(wrapped["result"], value);
    }
    let int_meta = meta("SCRIPT::ADD", vec![param("a", TypeTag::Int)]);
    let schema = output_schema_for(&int_meta).expect("output schema");
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["required"], json!(["result"]));

    let mut returns_int = meta("SCRIPT::ADD", vec![]);
    returns_int.returns = Some(TypeTag::Int);
    let typed = output_schema_for(&returns_int).expect("typed output schema");
    assert_eq!(typed["properties"]["result"]["type"], "integer");

    // Opaque returns fail here, before the reactor opens.
    returns_int.returns = Some(TypeTag::Pipe);
    output_schema_for(&returns_int).expect_err("opaque returns must fail");

    // VOID has no value to project: tools must not serve it.
    returns_int.returns = Some(TypeTag::Void);
    output_schema_for(&returns_int).expect_err("VOID returns must fail");

    // HANDLE payloads project as task-id objects, VOID included only
    // in the shape sense (a void task still yields a joinable handle).
    returns_int.returns = Some(TypeTag::HandleOf(Arc::new(TypeTag::String)));
    let typed = output_schema_for(&returns_int).expect("HANDLE<T> output schema");
    assert_eq!(typed["properties"]["result"]["type"], "object");
}

#[test]
fn map_json_args_optional_trailing_fills() {
    let mut opt = param("opts", TypeTag::Map);
    opt.optional = true;
    let values =
        map_json_args(&[param("a", TypeTag::Int), opt], &json!({"a": 1})).expect("optional fills");
    assert_eq!(values.len(), 2);
    assert!(values[1].as_map().is_some());
}
