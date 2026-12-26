//! JSON Schema projection for exported function signatures.
//!
//! The MCP `tools/list` surface needs machine types, not the DSL's
//! display spellings. This module maps `TypeTag` to JSON Schema objects
//! and rejects opaque host types before the reactor opens (fail fast).

use oxdock_diagnostics::DiagnosticResult;
use oxdock_parser::{
    ANY_TYPE_NAME, BOOL_TYPE_NAME, DURATION_TYPE_NAME, FLOAT_TYPE_NAME, HANDLE_TYPE_NAME,
    INT_TYPE_NAME, LIST_TYPE_NAME, MAP_TYPE_NAME, NULL_TYPE_NAME, PATH_TYPE_NAME, PERMIT_TYPE_NAME,
    PIPE_TYPE_NAME, SEMAPHORE_TYPE_NAME, STRING_TYPE_NAME, TypeTag, VOID_TYPE_NAME,
    render_structural,
};
use serde_json::{Map, Value};

use crate::diagnostics as mcp_diag;

/// JSON Schema member names. Single spellings for the projection:
/// arms insert through these instead of restating literals, so a key
/// rename is one edit.
const SCHEMA_TYPE: &str = "type";
const SCHEMA_PROPERTIES: &str = "properties";
const SCHEMA_REQUIRED: &str = "required";
const SCHEMA_ADDITIONAL_PROPERTIES: &str = "additionalProperties";
const SCHEMA_ITEMS: &str = "items";
const SCHEMA_ANY_OF: &str = "anyOf";
const SCHEMA_ENUM: &str = "enum";
const SCHEMA_MINIMUM: &str = "minimum";

/// JSON-compatible leaves. Anything else fails validation naming the type.
fn leaf_type(tag: &TypeTag) -> Option<&'static str> {
    match tag {
        TypeTag::String => Some("string"),
        TypeTag::Int => Some("integer"),
        TypeTag::Float => Some("number"),
        TypeTag::Bool => Some("boolean"),
        TypeTag::Null => Some("null"),
        TypeTag::List => Some("array"),
        TypeTag::Map => Some("object"),
        TypeTag::Any => None,
        _ => None,
    }
}

/// Emit the JSON Schema for one `TypeTag`. `Any`/ unconstrained renders
/// `{}` (accepts anything). Opaque words bail naming the type so the
/// caller fails fast before serving.
pub fn schema_for_tag(tag: &TypeTag) -> DiagnosticResult<Value> {
    match tag {
        TypeTag::String | TypeTag::Int | TypeTag::Float | TypeTag::Bool | TypeTag::Null => {
            let mut map = Map::new();
            map.insert(
                SCHEMA_TYPE.to_string(),
                Value::String(leaf_type(tag).unwrap_or("string").to_string()),
            );
            Ok(Value::Object(map))
        }
        TypeTag::List => {
            let mut map = Map::new();
            map.insert(SCHEMA_TYPE.to_string(), Value::String("array".to_string()));
            Ok(Value::Object(map))
        }
        TypeTag::Map => {
            let mut map = Map::new();
            map.insert(SCHEMA_TYPE.to_string(), Value::String("object".to_string()));
            Ok(Value::Object(map))
        }
        TypeTag::Any => Ok(Value::Object(Map::new())),
        TypeTag::Handle | TypeTag::HandleOf(_) => {
            let mut id = Map::new();
            id.insert(
                SCHEMA_TYPE.to_string(),
                Value::String("integer".to_string()),
            );
            id.insert(SCHEMA_MINIMUM.to_string(), Value::Number(1.into()));
            let mut properties = Map::new();
            properties.insert("task_id".to_string(), Value::Object(id));
            let mut map = Map::new();
            map.insert(SCHEMA_TYPE.to_string(), Value::String("object".to_string()));
            map.insert(SCHEMA_PROPERTIES.to_string(), Value::Object(properties));
            map.insert(
                SCHEMA_REQUIRED.to_string(),
                Value::Array(vec![Value::String("task_id".to_string())]),
            );
            map.insert(SCHEMA_ADDITIONAL_PROPERTIES.to_string(), Value::Bool(false));
            Ok(Value::Object(map))
        }
        TypeTag::ListOf(element) => {
            let mut map = Map::new();
            map.insert(SCHEMA_TYPE.to_string(), Value::String("array".to_string()));
            map.insert(SCHEMA_ITEMS.to_string(), schema_for_tag(element)?);
            Ok(Value::Object(map))
        }
        TypeTag::MapOf(values) => {
            let mut map = Map::new();
            map.insert(SCHEMA_TYPE.to_string(), Value::String("object".to_string()));
            map.insert(
                SCHEMA_ADDITIONAL_PROPERTIES.to_string(),
                schema_for_tag(values)?,
            );
            Ok(Value::Object(map))
        }
        TypeTag::Record(fields, allow_extra) => {
            let mut properties = Map::new();
            let mut required = Vec::new();
            for field in fields.iter() {
                properties.insert(field.name.clone(), schema_for_tag(&field.ty)?);
                if !field.optional {
                    required.push(Value::String(field.name.clone()));
                }
            }
            let mut map = Map::new();
            map.insert(SCHEMA_TYPE.to_string(), Value::String("object".to_string()));
            map.insert(SCHEMA_PROPERTIES.to_string(), Value::Object(properties));
            if !required.is_empty() {
                map.insert(SCHEMA_REQUIRED.to_string(), Value::Array(required));
            }
            // Closed records admit no keys beyond the pinned
            // properties; open records (trailing `...`) admit extras
            // unchecked, which JSON Schema spells `true`.
            map.insert(
                SCHEMA_ADDITIONAL_PROPERTIES.to_string(),
                Value::Bool(*allow_extra),
            );
            Ok(Value::Object(map))
        }
        TypeTag::Union(_, members) => {
            let mut variants = Vec::with_capacity(members.len());
            for member in members.iter() {
                variants.push(schema_for_tag(member)?);
            }
            let mut map = Map::new();
            map.insert(SCHEMA_ANY_OF.to_string(), Value::Array(variants));
            Ok(Value::Object(map))
        }
        TypeTag::LiteralUnion(_, members) => {
            // An empty set would emit `"enum": []`, which JSON Schema
            // forbids (`enum` needs at least one value). Construction
            // already panics on empty; this refuses hand-built tags.
            if members.is_empty() {
                return Err(mcp_diag::schema_opaque_type("empty literal union"));
            }
            let mut map = Map::new();
            map.insert(SCHEMA_TYPE.to_string(), Value::String("string".to_string()));
            map.insert(
                SCHEMA_ENUM.to_string(),
                Value::Array(
                    members
                        .iter()
                        .map(|member| Value::String(member.clone()))
                        .collect(),
                ),
            );
            Ok(Value::Object(map))
        }
        TypeTag::Pipe
        | TypeTag::Void
        | TypeTag::Duration
        | TypeTag::Path
        | TypeTag::Semaphore
        | TypeTag::Permit
        | TypeTag::Custom(_) => Err(mcp_diag::schema_opaque_type(&tag_name(tag))),
    }
}

/// Short display name for error messages.
fn tag_name(tag: &TypeTag) -> String {
    match tag {
        TypeTag::String => STRING_TYPE_NAME.to_string(),
        TypeTag::Int => INT_TYPE_NAME.to_string(),
        TypeTag::Float => FLOAT_TYPE_NAME.to_string(),
        TypeTag::Bool => BOOL_TYPE_NAME.to_string(),
        TypeTag::Null => NULL_TYPE_NAME.to_string(),
        TypeTag::List => LIST_TYPE_NAME.to_string(),
        TypeTag::Map => MAP_TYPE_NAME.to_string(),
        TypeTag::Pipe => PIPE_TYPE_NAME.to_string(),
        TypeTag::Handle | TypeTag::HandleOf(_) => HANDLE_TYPE_NAME.to_string(),
        TypeTag::Duration => DURATION_TYPE_NAME.to_string(),
        TypeTag::Path => PATH_TYPE_NAME.to_string(),
        TypeTag::Semaphore => SEMAPHORE_TYPE_NAME.to_string(),
        TypeTag::Permit => PERMIT_TYPE_NAME.to_string(),
        TypeTag::Void => VOID_TYPE_NAME.to_string(),
        TypeTag::Any => ANY_TYPE_NAME.to_string(),
        TypeTag::Custom(descriptor) => descriptor.name.to_string(),
        // Shaped tags delegate to the structural renderer: the
        // single owner for nested spellings, extra-key markers
        // included, instead of restating the format here.
        TypeTag::ListOf(_) | TypeTag::MapOf(_) | TypeTag::Record(..) => render_structural(tag),
        TypeTag::Union(spelling, _) => spelling.to_string(),
        TypeTag::LiteralUnion(spelling, _) => spelling.to_string(),
    }
}

/// Whether a tag survives the JSON value boundary. Mirrors the
/// `value_to_json` accept set plus the shaped containers built from it.
/// `HANDLE` projects as `{"task_id": N}`. All other opaque words return
/// false so callers can fail fast with context.
pub fn is_json_compatible(tag: &TypeTag) -> bool {
    match tag {
        TypeTag::String
        | TypeTag::Int
        | TypeTag::Float
        | TypeTag::Bool
        | TypeTag::Null
        | TypeTag::List
        | TypeTag::Map
        | TypeTag::Any
        | TypeTag::Handle
        | TypeTag::HandleOf(_) => true,
        // An empty hand-built set projects to no valid schema.
        TypeTag::LiteralUnion(_, members) => !members.is_empty(),
        TypeTag::ListOf(element) => is_json_compatible(element),
        TypeTag::MapOf(values) => is_json_compatible(values),
        TypeTag::Record(fields, _) => fields.iter().all(|field| is_json_compatible(&field.ty)),
        TypeTag::Union(_, members) => members.iter().all(is_json_compatible),
        TypeTag::Pipe
        | TypeTag::Void
        | TypeTag::Duration
        | TypeTag::Path
        | TypeTag::Semaphore
        | TypeTag::Permit
        | TypeTag::Custom(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_literal_union_never_renders_an_empty_enum() {
        // Audit directive 4: JSON Schema forbids `"enum": []`, so a
        // hand-built empty set is refused outright instead of
        // emitting an invalid schema.
        let empty_members: std::sync::Arc<[String]> = std::sync::Arc::from([]);
        let empty = TypeTag::LiteralUnion(std::sync::Arc::from(""), empty_members);
        assert!(schema_for_tag(&empty).is_err());
        assert!(!is_json_compatible(&empty));
        // The admitted twin still renders its members as the enum.
        let set = TypeTag::literal_union(vec!["a".to_string()]);
        let schema = schema_for_tag(&set).expect("non-empty set renders");
        assert_eq!(schema["enum"][0], Value::String("a".to_string()));
        assert!(is_json_compatible(&set));
    }
}
