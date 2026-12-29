//! OxDock engine schemas: the single owner for named config
//! schemas and their rolling locks. These schemas are engine
//! componentry for tools and CI pipelines built on the engine
//! (for example, the release pipeline manifest schema), never
//! caller-supplied schemas.
//!
//! - A spec is a `schema_seal::TableSchema` value in code here.
//! - Its rolling lock (`schemas/<id>.schema.json`) is committed
//!   beside this crate and embedded with `include_str!`.
//! - `VALIDATE_OXDOCK_ENGINE_SCHEMA` re-derives the spec, verifies
//!   it against the embedded lock, then strict-validates the value.
//!   A spec edit without regenerating the lock fails closed at
//!   validation time, before any value is accepted.
//!
//! Regenerate the locks after a spec change with:
//! `cargo run -p oxdock-core --example dump_sealed_schemas`

use oxdock_diagnostics::DiagnosticResult;
use oxdock_parser::Value;
use schema_seal::validate::{Validate, ValidationFailure, Validator};
use schema_seal::{ColumnSpec, LogicalType, TableSchema};

use super::diagnostics as sealed_diag;

/// Id of the generic Rust release pipeline manifest OxDock engine schema.
pub const RELEASE_SCHEMA_ID: &str = "oxdock.release";

const RELEASE_SCHEMA_LOCK: &str = include_str!("../../schemas/oxdock.release.schema.json");

fn col(name: &str, logical_type: LogicalType, description: &str) -> ColumnSpec {
    ColumnSpec::new(name, logical_type, true, description)
}

fn string_list() -> LogicalType {
    LogicalType::List {
        element: Box::new(LogicalType::Utf8),
    }
}

/// The closed `[workspace.metadata.release]` /
/// `[package.metadata.release]` schema the release pipeline
/// enforces. Descriptions mirror the defaults comments in the
/// workspace `Cargo.toml`; the lock fingerprints them, so docs
/// and enforcement cannot drift apart silently.
pub fn release_schema() -> TableSchema {
    TableSchema {
        id: RELEASE_SCHEMA_ID.to_string(),
        version: "1".to_string(),
        description: Some(
            "Closed release config for the generic Rust release pipeline.".to_string(),
        ),
        order_significant: false,
        columns: vec![
            col(
                "release_branch",
                LogicalType::Utf8,
                "Staging branch real publishes dispatch from. Default \"pre-release\".",
            ),
            col(
                "release_notes_addendum",
                LogicalType::Utf8,
                "Markdown composed into release notes above the changelog.",
            ),
            col(
                "release_usage_commands",
                LogicalType::List {
                    element: Box::new(LogicalType::Table {
                        fields: vec![
                            ColumnSpec::new(
                                "title",
                                LogicalType::Utf8,
                                false,
                                "Usage section title.",
                            ),
                            ColumnSpec::new(
                                "command",
                                LogicalType::Utf8,
                                false,
                                "Shell command whose stdout forms the section body.",
                            ),
                        ],
                    }),
                },
                "Shell commands whose stdout forms the Usage section.",
            ),
            col(
                "cargo",
                LogicalType::Table {
                    fields: vec![
                        col(
                            "build_args",
                            string_list(),
                            "Extra flags passed to cargo build. Default [\"--all-features\"].",
                        ),
                        col(
                            "publish_crates_io",
                            LogicalType::Boolean,
                            "Run cargo publish in finalize. Default false.",
                        ),
                        col(
                            "skip_verify",
                            LogicalType::Boolean,
                            "Add --no-verify to the publish probe and live rounds. Default false.",
                        ),
                    ],
                },
                "Cargo CLI keys passed to cargo build and publish.",
            ),
            col(
                "github",
                LogicalType::Table {
                    fields: vec![
                        col(
                            "release",
                            LogicalType::Boolean,
                            "Tag and cut the GitHub release in finalize. Default true.",
                        ),
                        col(
                            "bins",
                            string_list(),
                            "Products to build into release assets. Required when shipping.",
                        ),
                        col(
                            "targets",
                            string_list(),
                            "Build-matrix triples or triple@os specs.",
                        ),
                        col(
                            "artifacts",
                            string_list(),
                            "Per-leg formats, \"tarball\" and/or \"raw\". Default [\"tarball\"].",
                        ),
                        col(
                            "first_leg_assets",
                            string_list(),
                            "Files staged beside the first leg artifacts.",
                        ),
                        col(
                            "installer_variant",
                            LogicalType::Utf8,
                            "\"generic\" or \"oxdock\" installer scripts to generate.",
                        ),
                        col(
                            "installer_latest_base",
                            LogicalType::Utf8,
                            "Latest download directory URL. Default <repository>/releases/latest/download.",
                        ),
                        col(
                            "installer_tag_base",
                            LogicalType::Utf8,
                            "Per-tag download directory URL. Default <repository>/releases/download.",
                        ),
                        col(
                            "installer_product",
                            LogicalType::Utf8,
                            "Installer product name. Default first bins entry.",
                        ),
                    ],
                },
                "GitHub release keys: the build matrix and assets the release ships.",
            ),
        ],
    }
}

/// Every sealed spec shipped with the engine, for lock
/// generators and committed-lock gates.
pub fn sealed_specs() -> Vec<TableSchema> {
    vec![release_schema()]
}

fn sealed_spec(id: &str) -> Option<(TableSchema, &'static str)> {
    match id {
        RELEASE_SCHEMA_ID => Some((release_schema(), RELEASE_SCHEMA_LOCK)),
        _ => None,
    }
}

/// Value-semantics core of `VALIDATE_OXDOCK_ENGINE_SCHEMA`: verify
/// the lock, convert the script value to JSON, strict-validate, and
/// return every problem under the caller's `$prefix` as data
/// (empty list when valid) so script-side gates render the full
/// diagnostic. Lock drift, unknown ids, and unconvertible values
/// are engine failures, not value problems: they error here.
pub(crate) fn validate_from_value(
    schema_id: &str,
    value: Value,
    prefix: &str,
) -> DiagnosticResult<Value> {
    let (spec, lock) =
        sealed_spec(schema_id).ok_or_else(|| sealed_diag::sealed_schema_unknown_id(schema_id))?;
    spec.verify_lockfile_json(lock)
        .map_err(|err| sealed_diag::sealed_schema_lock_drift(schema_id, &err.to_string()))?;
    let validator = Validator::strict(&spec)
        .map_err(|err| sealed_diag::sealed_schema_spec_invalid(schema_id, &err.to_string()))?;
    let prefix = prefix.trim_end_matches('.');
    let json = to_json_value(&value, prefix)?;
    let problems = collect_problems(&spec, &validator, &json, prefix);
    Ok(Value::list(
        problems.into_iter().map(Value::string).collect(),
    ))
}

/// The validator reports one failure per pass; collect them all
/// by repairing each failure in a probe clone between passes.
/// Repairs are schema-guided: declared values are replaced (or
/// inserted, when a non-nullable field is missing) with a valid
/// placeholder so array indices never shift and no phantom
/// missing-field error follows, while undeclared keys are deleted
/// by their actual probe key. The probe only shapes the
/// diagnostic: the verdict is the validator's, and any problem
/// still fails closed.
fn collect_problems(
    spec: &TableSchema,
    validator: &Validator<'_>,
    value: &serde_json::Value,
    prefix: &str,
) -> Vec<String> {
    let mut problems = Vec::new();
    let mut probe = value.clone();
    for _ in 0..iteration_bound(value) {
        match validator.validate(&probe) {
            Ok(()) => break,
            Err(failure) => {
                problems.push(format_problem(&spec.id, prefix, &failure));
                let Some(rest) = relative_path(&spec.id, &failure.path) else {
                    break;
                };
                let before = probe.clone();
                if !repair_at(
                    &mut probe,
                    Expected::Table(&spec.columns),
                    rest,
                    &failure.message,
                ) {
                    break;
                }
                if probe == before {
                    break;
                }
            }
        }
    }
    problems
}

/// Upper bound on repair passes: every pass resolves at least one
/// offending node, key, or missing field of the original value.
fn iteration_bound(value: &serde_json::Value) -> usize {
    1024 + count_nodes(value).saturating_mul(32)
}

fn count_nodes(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::Array(items) => 1 + items.iter().map(count_nodes).sum::<usize>(),
        serde_json::Value::Object(entries) => 1 + entries.values().map(count_nodes).sum::<usize>(),
        _ => 1,
    }
}

/// The failure path below the spec id, or `None` when the path is
/// not rooted at the id on a segment boundary (empty, `.`, or `[`).
fn relative_path<'a>(spec_id: &str, path: &'a str) -> Option<&'a str> {
    let rest = path.strip_prefix(spec_id)?;
    if rest.is_empty() || rest.starts_with('.') || rest.starts_with('[') {
        Some(rest)
    } else {
        None
    }
}

fn format_problem(spec_id: &str, prefix: &str, failure: &ValidationFailure) -> String {
    let prefix = prefix.trim_end_matches('.');
    match relative_path(spec_id, &failure.path) {
        Some(rest) => {
            let joined = if rest.is_empty() {
                prefix.to_string()
            } else if prefix.is_empty() {
                rest.strip_prefix('.').unwrap_or(rest).to_string()
            } else {
                format!("{prefix}{rest}")
            };
            if joined.is_empty() {
                failure.message.clone()
            } else {
                format!("{joined}: {}", failure.message)
            }
        }
        None => {
            if prefix.is_empty() {
                format!("{}: {}", failure.path, failure.message)
            } else {
                format!("{prefix}: {failure}")
            }
        }
    }
}

/// The schema shape expected at one probe node while repairing.
enum Expected<'a> {
    Table(&'a [ColumnSpec]),
    Type(&'a LogicalType),
}

/// A valid placeholder for one logical type. Tables carry valid
/// placeholders for their non-nullable fields so later passes see
/// a conforming sub-value instead of a phantom missing field.
fn placeholder_for_type(logical_type: &LogicalType) -> serde_json::Value {
    match logical_type {
        LogicalType::Null => serde_json::Value::Null,
        LogicalType::Boolean => serde_json::Value::Bool(false),
        LogicalType::Int8
        | LogicalType::Int16
        | LogicalType::Int32
        | LogicalType::Int64
        | LogicalType::UInt8
        | LogicalType::UInt16
        | LogicalType::UInt32
        | LogicalType::UInt64
        | LogicalType::Date32
        | LogicalType::Date64
        | LogicalType::Time32Seconds
        | LogicalType::Time32Millis
        | LogicalType::Time64Micros
        | LogicalType::Time64Nanos
        | LogicalType::TimestampSecondsUtc
        | LogicalType::TimestampMillisUtc
        | LogicalType::TimestampMicrosUtc
        | LogicalType::TimestampNanosUtc
        | LogicalType::DurationSeconds
        | LogicalType::DurationMillis
        | LogicalType::DurationMicros
        | LogicalType::DurationNanos
        | LogicalType::IntervalYearMonth
        | LogicalType::IntervalDayTime
        | LogicalType::IntervalMonthDayNano => serde_json::Value::Number(0.into()),
        LogicalType::Float16 | LogicalType::Float32 | LogicalType::Float64 => {
            serde_json::Number::from_f64(0.0)
                .map(serde_json::Value::Number)
                .unwrap_or_else(|| serde_json::Value::Number(0.into()))
        }
        LogicalType::Decimal128 { .. } | LogicalType::Decimal256 { .. } => {
            serde_json::Value::String("0".to_string())
        }
        LogicalType::Utf8
        | LogicalType::LargeUtf8
        | LogicalType::Binary
        | LogicalType::LargeBinary
        | LogicalType::Custom { .. } => serde_json::Value::String(String::new()),
        LogicalType::List { .. } => serde_json::Value::Array(Vec::new()),
        LogicalType::Map { .. } => serde_json::Value::Object(serde_json::Map::new()),
        LogicalType::Table { fields } => placeholder_table(fields),
    }
}

fn placeholder_table(fields: &[ColumnSpec]) -> serde_json::Value {
    let mut entries = serde_json::Map::new();
    for field in fields {
        if !field.nullable {
            entries.insert(
                field.name.clone(),
                placeholder_for_type(&field.logical_type),
            );
        }
    }
    serde_json::Value::Object(entries)
}

fn replace_with_placeholder(
    current: &mut serde_json::Value,
    placeholder: serde_json::Value,
) -> bool {
    if *current == placeholder {
        return false;
    }
    *current = placeholder;
    true
}

/// Repair the probe node at `rest` (the failure path below the
/// current node) in place. Returns whether the probe changed.
fn repair_at(
    current: &mut serde_json::Value,
    expected: Expected<'_>,
    rest: &str,
    message: &str,
) -> bool {
    match expected {
        Expected::Table(fields) => repair_table(current, fields, rest, message),
        Expected::Type(LogicalType::Table { fields }) => {
            repair_table(current, fields, rest, message)
        }
        Expected::Type(LogicalType::List { element }) => {
            repair_list(current, element, rest, message)
        }
        Expected::Type(LogicalType::Map { value, .. }) => repair_map(current, value, rest, message),
        Expected::Type(logical_type) => {
            if rest.is_empty() {
                replace_with_placeholder(current, placeholder_for_type(logical_type))
            } else {
                false
            }
        }
    }
}

fn repair_table(
    current: &mut serde_json::Value,
    fields: &[ColumnSpec],
    rest: &str,
    message: &str,
) -> bool {
    if rest.is_empty() {
        return replace_with_placeholder(current, placeholder_table(fields));
    }
    let Some(tail) = rest.strip_prefix('.') else {
        return false;
    };
    // Undeclared paths are the raw key appended to the parent path,
    // so at the owning table the tail is the exact probe key (dots,
    // brackets, quotes, and the empty key included). Only an exact
    // removal here: a non-exact tail belongs to a descendant
    // container, which the declared-field recursion below reaches.
    // Deleting the longest matching ancestor key instead would
    // erase the whole subtable or list and drop sibling problems.
    if message.starts_with("undeclared field")
        && let Some(entries) = current.as_object_mut()
        && entries.remove(tail).is_some()
    {
        return true;
    }
    if tail.is_empty() {
        return false;
    }
    if let Some(field) = fields
        .iter()
        .filter(|field| {
            tail == field.name
                || tail
                    .strip_prefix(field.name.as_str())
                    .is_some_and(|after| after.starts_with(['.', '[']))
        })
        .max_by_key(|field| field.name.len())
    {
        let remainder = &tail[field.name.len()..];
        let Some(entries) = current.as_object_mut() else {
            return false;
        };
        if remainder.is_empty() {
            return match entries.get_mut(&field.name) {
                Some(slot) => {
                    replace_with_placeholder(slot, placeholder_for_type(&field.logical_type))
                }
                None => {
                    entries.insert(
                        field.name.clone(),
                        placeholder_for_type(&field.logical_type),
                    );
                    true
                }
            };
        }
        if let Some(slot) = entries.get_mut(&field.name) {
            return repair_at(
                slot,
                Expected::Type(&field.logical_type),
                remainder,
                message,
            );
        }
        // The declared container is absent, so no descendant of it
        // produced this failure: fall through to remove the flat
        // unknown key that did, instead of inserting a placeholder
        // container that changes nothing.
    }
    // No declared field (present as a container) prefixes the tail:
    // the exact key, else the longest actual key that prefixes it,
    // is an unknown key, deleted whole.
    if remove_key(current, tail) {
        return true;
    }
    match longest_actual_key(current, tail) {
        Some(key) => remove_key(current, &key),
        None => false,
    }
}

fn longest_actual_key(current: &serde_json::Value, tail: &str) -> Option<String> {
    let entries = current.as_object()?;
    entries
        .keys()
        .filter(|key| {
            tail == key.as_str()
                || tail
                    .strip_prefix(key.as_str())
                    .is_some_and(|after| after.starts_with(['.', '[']))
        })
        .max_by_key(|key| key.len())
        .cloned()
}

fn remove_key(current: &mut serde_json::Value, key: &str) -> bool {
    current
        .as_object_mut()
        .map(|entries| entries.remove(key).is_some())
        .unwrap_or(false)
}

fn repair_list(
    current: &mut serde_json::Value,
    element: &LogicalType,
    rest: &str,
    message: &str,
) -> bool {
    if rest.is_empty() {
        return replace_with_placeholder(current, serde_json::Value::Array(Vec::new()));
    }
    let Some(after_open) = rest.strip_prefix('[') else {
        return false;
    };
    let Some(close) = after_open.find(']') else {
        return false;
    };
    let Ok(index) = after_open[..close].parse::<usize>() else {
        return false;
    };
    let remainder = &after_open[close + 1..];
    let Some(items) = current.as_array_mut() else {
        return false;
    };
    let Some(slot) = items.get_mut(index) else {
        return false;
    };
    if remainder.is_empty() {
        replace_with_placeholder(slot, placeholder_for_type(element))
    } else {
        // Element repairs never delete: list indices stay put.
        repair_at(slot, Expected::Type(element), remainder, message)
    }
}

fn repair_map(
    current: &mut serde_json::Value,
    value_type: &LogicalType,
    rest: &str,
    message: &str,
) -> bool {
    if rest.is_empty() {
        return replace_with_placeholder(
            current,
            serde_json::Value::Object(serde_json::Map::new()),
        );
    }
    let Some((key, remainder)) = parse_quoted_key(rest) else {
        return false;
    };
    let Some(entries) = current.as_object_mut() else {
        return false;
    };
    let Some(slot) = entries.get_mut(&key) else {
        return false;
    };
    if remainder.is_empty() {
        replace_with_placeholder(slot, placeholder_for_type(value_type))
    } else {
        repair_at(slot, Expected::Type(value_type), remainder, message)
    }
}

/// Parse a bracket-quoted map key segment (`["a.b"]`, remainder
/// after the closing bracket). Map paths use Rust `{:?}` quoting,
/// so backslash escapes follow `Debug` string rules.
fn parse_quoted_key(rest: &str) -> Option<(String, &str)> {
    let mut chars = rest.strip_prefix("[\"")?.chars();
    let mut key = String::new();
    loop {
        match chars.next()? {
            '"' => break,
            '\\' => match chars.next()? {
                '"' => key.push('"'),
                '\\' => key.push('\\'),
                'n' => key.push('\n'),
                'r' => key.push('\r'),
                't' => key.push('\t'),
                '0' => key.push('\0'),
                '\'' => key.push('\''),
                'u' => {
                    if chars.next()? != '{' {
                        return None;
                    }
                    let mut hex = String::new();
                    loop {
                        match chars.next()? {
                            '}' => break,
                            c => hex.push(c),
                        }
                    }
                    key.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                _ => return None,
            },
            c => key.push(c),
        }
    }
    let remainder = chars.as_str().strip_prefix(']')?;
    Some((key, remainder))
}

/// Join one map key onto a diagnostic path: empty or
/// trailing-dotted bases never gain a leading or doubled dot.
fn join_key_path(path: &str, key: &str) -> String {
    let base = path.trim_end_matches('.');
    if base.is_empty() {
        key.to_string()
    } else {
        format!("{base}.{key}")
    }
}

fn join_index_path(path: &str, index: usize) -> String {
    format!("{}[{index}]", path.trim_end_matches('.'))
}

fn to_json_value(value: &Value, path: &str) -> DiagnosticResult<serde_json::Value> {
    if value.is_null() {
        return Ok(serde_json::Value::Null);
    }
    if let Some(flag) = value.as_bool() {
        return Ok(serde_json::Value::Bool(flag));
    }
    if let Some(text) = value.as_str() {
        return Ok(serde_json::Value::String(text.to_string()));
    }
    if let Some(number) = value.as_i64() {
        return Ok(serde_json::Value::Number(number.into()));
    }
    if let Some(number) = value.as_f64() {
        return serde_json::Number::from_f64(number)
            .map(serde_json::Value::Number)
            .ok_or_else(|| sealed_diag::sealed_schema_unconvertible(path, value.type_name()));
    }
    if let Some(items) = value.as_list() {
        let mut out = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            out.push(to_json_value(item, &join_index_path(path, index))?);
        }
        return Ok(serde_json::Value::Array(out));
    }
    if let Some(entries) = value.as_map() {
        let mut out = serde_json::Map::new();
        for (key, entry) in entries {
            out.insert(
                key.clone(),
                to_json_value(entry, &join_key_path(path, key))?,
            );
        }
        return Ok(serde_json::Value::Object(out));
    }
    Err(sealed_diag::sealed_schema_unconvertible(
        path,
        value.type_name(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn map(entries: &[(&str, Value)]) -> Value {
        Value::map(
            entries
                .iter()
                .map(|(key, entry)| ((*key).to_string(), entry.clone()))
                .collect::<BTreeMap<_, _>>(),
        )
    }

    #[test]
    fn committed_lock_matches_release_spec() {
        release_schema()
            .verify_lockfile_json(RELEASE_SCHEMA_LOCK)
            .expect("embedded rolling lock matches the release spec");
    }

    #[test]
    fn tampered_lock_fails_verification() {
        let tampered = RELEASE_SCHEMA_LOCK.replace("skip_verify", "skip_verifx");
        assert!(release_schema().verify_lockfile_json(&tampered).is_err());
    }

    #[test]
    #[cfg_attr(miri, ignore = "reads the committed schema lock from the source tree")]
    fn rolling_lockfiles_on_disk_match_specs() {
        let dir = oxdock_fs::GuardedPath::new_root_from_str(env!("CARGO_MANIFEST_DIR"))
            .expect("manifest dir guard")
            .join("schemas")
            .expect("schemas guard");
        schema_seal::testing::assert_lockfiles_match(&sealed_specs(), dir.as_path(), true);
    }

    #[test]
    fn valid_release_value_passes() {
        let value = map(&[
            ("release_branch", Value::string("pre-release".to_string())),
            (
                "cargo",
                map(&[
                    (
                        "build_args",
                        Value::list(vec![Value::string("--all-features".to_string())]),
                    ),
                    ("skip_verify", Value::bool(true)),
                ]),
            ),
            (
                "github",
                map(&[("bins", Value::list(vec![Value::string("demo".to_string())]))]),
            ),
        ]);
        let validated = validate_from_value(RELEASE_SCHEMA_ID, value, "workspace.metadata.release")
            .expect("valid release value passes");
        assert_eq!(validated, Value::list(vec![]));
    }

    #[test]
    fn every_problem_is_named_with_the_caller_prefix() {
        let value = map(&[
            (
                "release_bins",
                Value::list(vec![Value::string("demo".to_string())]),
            ),
            (
                "cargo",
                map(&[
                    ("bogus", Value::bool(true)),
                    ("skip_verify", Value::string("maybe".to_string())),
                ]),
            ),
            ("github", Value::bool(false)),
        ]);
        let problems = validate_from_value(RELEASE_SCHEMA_ID, value, "workspace.metadata.release")
            .expect("validation problems return as data");
        let message = problems
            .as_list()
            .expect("problem list")
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        for problem in [
            "workspace.metadata.release.release_bins",
            "workspace.metadata.release.cargo.bogus",
            "workspace.metadata.release.cargo.skip_verify: expected boolean",
            "workspace.metadata.release.github: expected JSON object (table)",
        ] {
            assert!(message.contains(problem), "missing {problem}: {message}");
        }
    }

    fn problems_of(value: Value, prefix: &str) -> Vec<String> {
        let problems = validate_from_value(RELEASE_SCHEMA_ID, value, prefix)
            .expect("validation problems return as data");
        problems
            .as_list()
            .expect("problem list")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn every_invalid_list_element_is_reported_at_its_own_index() {
        let value = map(&[(
            "github",
            map(&[("bins", Value::list(vec![Value::int(1), Value::int(2)]))]),
        )]);
        let problems = problems_of(value, "workspace.metadata.release");
        for index in [0, 1] {
            let expected =
                format!("workspace.metadata.release.github.bins[{index}]: expected string");
            assert_eq!(
                problems
                    .iter()
                    .filter(|problem| **problem == expected)
                    .count(),
                1,
                "index {index} reported exactly once: {problems:?}"
            );
        }
        assert_eq!(problems.len(), 2, "{problems:?}");
    }

    #[test]
    fn usage_command_type_errors_spawn_no_phantom_missing_fields() {
        let value = map(&[
            (
                "release_usage_commands",
                Value::list(vec![map(&[
                    ("title", Value::int(1)),
                    ("command", Value::int(2)),
                ])]),
            ),
            ("cargo", map(&[("bogus", Value::bool(true))])),
        ]);
        let problems = problems_of(value, "workspace.metadata.release");
        for expected in [
            "workspace.metadata.release.release_usage_commands[0].title: expected string",
            "workspace.metadata.release.release_usage_commands[0].command: expected string",
            "workspace.metadata.release.cargo.bogus",
        ] {
            assert!(
                problems.iter().any(|problem| problem.starts_with(expected)),
                "missing {expected}: {problems:?}"
            );
        }
        assert!(
            !problems
                .iter()
                .any(|problem| problem.contains("missing non-nullable")),
            "repaired fields must not reappear as missing: {problems:?}"
        );
        assert_eq!(problems.len(), 3, "{problems:?}");
    }

    #[test]
    fn usage_command_missing_fields_are_each_reported_once() {
        let value = map(&[
            ("release_usage_commands", Value::list(vec![map(&[])])),
            ("cargo", map(&[("bogus", Value::bool(true))])),
        ]);
        let problems = problems_of(value, "workspace.metadata.release");
        for expected in [
            "workspace.metadata.release.release_usage_commands[0].title: missing non-nullable field",
            "workspace.metadata.release.release_usage_commands[0].command: missing non-nullable field",
            "workspace.metadata.release.cargo.bogus",
        ] {
            assert!(
                problems.iter().any(|problem| problem.starts_with(expected)),
                "missing {expected}: {problems:?}"
            );
        }
        assert_eq!(problems.len(), 3, "{problems:?}");
    }

    #[test]
    fn quoted_dotted_unknown_keys_are_each_collected() {
        let value = map(&[
            (
                "github.bins",
                Value::list(vec![Value::string("demo".to_string())]),
            ),
            ("cargo.skip_verify", Value::bool(true)),
            ("release_branch", Value::string("pre-release".to_string())),
        ]);
        let problems = problems_of(value, "workspace.metadata.release");
        assert_eq!(problems.len(), 2, "{problems:?}");
        for expected in [
            "workspace.metadata.release.github.bins",
            "workspace.metadata.release.cargo.skip_verify",
        ] {
            assert!(
                problems.iter().any(|problem| problem.starts_with(expected)),
                "missing {expected}: {problems:?}"
            );
        }
    }

    #[test]
    fn special_unknown_keys_are_each_collected() {
        let value = map(&[
            ("a]b", Value::bool(true)),
            ("a\"b", Value::bool(true)),
            ("a.b", Value::bool(true)),
        ]);
        let problems = problems_of(value, "workspace.metadata.release");
        assert_eq!(problems.len(), 3, "{problems:?}");
        for expected in [
            "workspace.metadata.release.a]b",
            "workspace.metadata.release.a\"b",
            "workspace.metadata.release.a.b",
        ] {
            assert!(
                problems.iter().any(|problem| problem.starts_with(expected)),
                "missing {expected}: {problems:?}"
            );
        }
    }

    #[test]
    fn multiple_unknown_keys_in_one_subtable_are_all_collected() {
        // Regression: an undeclared field inside cargo/github must
        // delete only that key at its owning table, never the whole
        // declared ancestor subtable (which would end collection
        // on the next pass and drop every sibling problem).
        let value = map(&[
            (
                "cargo",
                map(&[
                    ("bogus_a", Value::bool(true)),
                    ("bogus_b", Value::bool(true)),
                ]),
            ),
            (
                "github",
                map(&[
                    (
                        "release_bins",
                        Value::list(vec![Value::string("a".to_string())]),
                    ),
                    (
                        "release_targets",
                        Value::list(vec![Value::string("b".to_string())]),
                    ),
                ]),
            ),
        ]);
        let problems = problems_of(value, "workspace.metadata.release");
        assert_eq!(problems.len(), 4, "{problems:?}");
        for expected in [
            "workspace.metadata.release.cargo.bogus_a",
            "workspace.metadata.release.cargo.bogus_b",
            "workspace.metadata.release.github.release_bins",
            "workspace.metadata.release.github.release_targets",
        ] {
            assert!(
                problems.iter().any(|problem| problem.starts_with(expected)),
                "missing {expected}: {problems:?}"
            );
        }
    }

    #[test]
    fn unknown_keys_in_usage_command_element_keep_later_elements() {
        // Regression: an undeclared field inside
        // release_usage_commands[0] must delete only that key in
        // element 0, never the whole declared list (which would
        // drop element 0 siblings and every [1] problem).
        let value = map(&[(
            "release_usage_commands",
            Value::list(vec![
                map(&[
                    ("title", Value::string("a".to_string())),
                    ("command", Value::string("b".to_string())),
                    ("bad_one", Value::int(1)),
                    ("bad_two", Value::int(2)),
                ]),
                map(&[("title", Value::int(99)), ("command", Value::int(42))]),
            ]),
        )]);
        let problems = problems_of(value, "workspace.metadata.release");
        assert_eq!(problems.len(), 4, "{problems:?}");
        for expected in [
            "workspace.metadata.release.release_usage_commands[0].bad_one",
            "workspace.metadata.release.release_usage_commands[0].bad_two",
            "workspace.metadata.release.release_usage_commands[1].title: expected string",
            "workspace.metadata.release.release_usage_commands[1].command: expected string",
        ] {
            assert!(
                problems.iter().any(|problem| problem.starts_with(expected)),
                "missing {expected}: {problems:?}"
            );
        }
    }

    #[test]
    fn empty_unknown_key_does_not_abort_collection() {
        // Regression: the empty-string key reports at the trailing
        // dot path ("oxdock.release."). It must be removed by exact
        // key before the empty-tail guard, so collection continues
        // to the cargo problem instead of stopping at pass one.
        let value = map(&[
            ("", Value::bool(true)),
            ("cargo", map(&[("bogus", Value::bool(true))])),
        ]);
        let problems = problems_of(value, "workspace.metadata.release");
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(
            problems.iter().any(
                |problem| problem.starts_with("workspace.metadata.release.:")
                    && problem.contains("undeclared field")
            ),
            "empty key must be named: {problems:?}"
        );
        assert!(
            problems
                .iter()
                .any(|problem| problem.starts_with("workspace.metadata.release.cargo.bogus")),
            "cargo problem must survive empty-key collection: {problems:?}"
        );
    }

    #[test]
    fn empty_and_trailing_dot_prefixes_join_cleanly() {
        let nested = map(&[("cargo", map(&[("bogus", Value::bool(true))]))]);
        let problems = problems_of(nested, "");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].starts_with("cargo.bogus:"),
            "empty prefix must not lead with a dot: {problems:?}"
        );
        let root = problems_of(Value::bool(false), "");
        assert_eq!(root.len(), 1, "{root:?}");
        assert!(
            !root[0].starts_with([':', '.']),
            "root failure under an empty prefix is the bare message: {root:?}"
        );
        let dotted = problems_of(
            map(&[("cargo", map(&[("bogus", Value::bool(true))]))]),
            "workspace.metadata.release.",
        );
        assert_eq!(dotted.len(), 1, "{dotted:?}");
        assert!(
            dotted[0].starts_with("workspace.metadata.release.cargo.bogus:"),
            "trailing-dot prefix must not double the dot: {dotted:?}"
        );
    }

    #[test]
    fn non_finite_floats_fail_unconvertible_with_joined_paths() {
        let value = map(&[("cargo", map(&[("skip_verify", Value::float(f64::NAN))]))]);
        let err =
            validate_from_value(RELEASE_SCHEMA_ID, value, "").expect_err("NaN has no JSON form");
        assert_eq!(
            err.key(),
            super::sealed_diag::KEY_DSL_SEALED_SCHEMA_UNCONVERTIBLE
        );
        assert!(
            err.message().contains("cannot validate cargo.skip_verify:"),
            "{}",
            err.message()
        );
        let listed = map(&[(
            "github",
            map(&[("bins", Value::list(vec![Value::float(f64::INFINITY)]))]),
        )]);
        let err = validate_from_value(RELEASE_SCHEMA_ID, listed, "workspace.metadata.release.")
            .expect_err("infinity has no JSON form");
        assert_eq!(
            err.key(),
            super::sealed_diag::KEY_DSL_SEALED_SCHEMA_UNCONVERTIBLE
        );
        assert!(
            err.message()
                .contains("cannot validate workspace.metadata.release.github.bins[0]:"),
            "{}",
            err.message()
        );
        assert!(
            !err.message().contains(".."),
            "trailing-dot prefix must not double in conversion paths: {}",
            err.message()
        );
    }

    #[test]
    fn unknown_schema_id_fails_closed() {
        let err = validate_from_value("oxdock.missing", map(&[]), "workspace.metadata.release")
            .expect_err("unknown schema id fails");
        assert!(
            err.message()
                .contains("unknown OxDock engine schema `oxdock.missing`"),
            "{}",
            err.message()
        );
    }
}
