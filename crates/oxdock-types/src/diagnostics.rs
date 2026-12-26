//! Value and type diagnostics owned by `oxdock-types`.
//!
//! These constructors back the leaf vocabulary (shape checks, numeric
//! token parses, literal rendering). They live here so `check_value`,
//! `parse_duration`, `parse_byte_count`, and the literal renderers
//! report without depending on `oxdock-parser`. Spelling and command
//! diagnostics stay in `oxdock-parser`.

use oxdock_diagnostics::Diagnostic;

use crate::constants::KEYWORD_TIMEOUT;
use crate::tag::FLOAT_TYPE_NAME;

const FIELD_COMMAND: &str = "command";
const FIELD_GOT: &str = "got";
const FIELD_FIELD: &str = "field";
const FIELD_PATH: &str = "path";
const FIELD_EXPECTED: &str = "expected";

pub const KEY_DSL_VALIDATION_INVALID_NUMERIC_TOKEN: &str = "dsl.validation.invalid_numeric_token";

/// Numeric token with more than one whitespace-separated part or a
/// non-numeric shape. Takes the raw token; quoting lives nowhere
/// (bytes stay identical to the legacy bail). One key covers the
/// too-many-parts and bad-shape arms: the failure mode is identical.
pub fn invalid_numeric_token(got: &str) -> Diagnostic {
    let message = format!("invalid numeric token: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_INVALID_NUMERIC_TOKEN,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_INVALID_TIMEOUT_DURATION: &str =
    "dsl.validation.invalid_timeout_duration";

/// `TIMEOUT` duration whose digits do not parse. Takes the compacted
/// token; bytes stay identical to the legacy bail.
pub fn invalid_timeout_duration(got: &str) -> Diagnostic {
    let message = format!("invalid {KEYWORD_TIMEOUT} duration: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_INVALID_TIMEOUT_DURATION,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_TIMEOUT), (FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_TIMEOUT_DURATION_OUT_OF_RANGE: &str =
    "dsl.validation.timeout_duration_out_of_range";

/// `TIMEOUT` duration overflowing `u64` milliseconds. Takes the
/// compacted token.
pub fn timeout_duration_out_of_range(got: &str) -> Diagnostic {
    let message = format!("{KEYWORD_TIMEOUT} duration out of range: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_TIMEOUT_DURATION_OUT_OF_RANGE,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_TIMEOUT), (FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_TIMEOUT_DURATION_NOT_POSITIVE: &str =
    "dsl.validation.timeout_duration_not_positive";

/// `TIMEOUT` duration of zero. Takes the compacted token.
pub fn timeout_duration_not_positive(got: &str) -> Diagnostic {
    let message = format!("{KEYWORD_TIMEOUT} duration must be positive, got: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_TIMEOUT_DURATION_NOT_POSITIVE,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_TIMEOUT), (FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_INVALID_BYTE_COUNT: &str = "dsl.validation.invalid_byte_count";

/// Byte-count token whose digits do not parse. Takes the compacted
/// token; bytes stay identical to the legacy bail.
pub fn invalid_byte_count(got: &str) -> Diagnostic {
    let message = format!("invalid byte count: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_INVALID_BYTE_COUNT,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_BYTE_COUNT_OUT_OF_RANGE: &str =
    "dsl.validation.byte_count_out_of_range";

/// Byte-count token overflowing `u64` bytes. Takes the compacted token.
pub fn byte_count_out_of_range(got: &str) -> Diagnostic {
    let message = format!("byte count out of range: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_BYTE_COUNT_OUT_OF_RANGE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_BYTE_COUNT_NOT_POSITIVE: &str =
    "dsl.validation.byte_count_not_positive";

/// Byte-count token of zero. Takes the compacted token.
pub fn byte_count_not_positive(got: &str) -> Diagnostic {
    let message = format!("byte count must be positive, got: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_BYTE_COUNT_NOT_POSITIVE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_RENDER_NO_LITERAL_FORM: &str = "dsl.render.no_literal_form";

/// Value whose type has no DSL literal form. Takes the runtime type
/// name; wording lives here. Bytes stay identical to the legacy
/// bail.
pub fn render_no_literal_form(actual: &str) -> Diagnostic {
    let message = format!("value of type {actual} has no DSL literal form");
    Diagnostic::new(
        KEY_DSL_RENDER_NO_LITERAL_FORM,
        message,
        Diagnostic::make_fields(&[("actual", actual)]),
    )
}

pub const KEY_DSL_RENDER_NON_FINITE_FLOAT: &str = "dsl.render.non_finite_float";

/// Non-finite float, which cannot round-trip through the parser.
/// Parameterless: the type name is a shared constant.
pub fn render_non_finite_float() -> Diagnostic {
    let message = format!("non-finite {FLOAT_TYPE_NAME} has no DSL literal form");
    Diagnostic::new(
        KEY_DSL_RENDER_NON_FINITE_FLOAT,
        message,
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_TYPE_MISMATCH: &str = "dsl.type.mismatch";

/// Value failing its shape check at a caller-chosen path. Takes the
/// path prefix, the expected shape rendering, and the actual type
/// name; the `{path}: expected {expected}, got {got}` template lives
/// here so `check_value_at` call sites stay `format!`-free. Single
/// owner for every scalar, list, map, union, and custom mismatch:
/// the message matches the retired `bail!` bytes exactly.
pub fn type_mismatch_at(path: &str, expected: &str, got: &str) -> Diagnostic {
    let message = format!("{path}: expected {expected}, got {got}");
    Diagnostic::new(
        KEY_DSL_TYPE_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PATH, path),
            (FIELD_EXPECTED, expected),
            (FIELD_GOT, got),
        ]),
    )
}

pub const KEY_DSL_TYPE_LITERAL_NOT_ALLOWED: &str = "dsl.type.literal_not_allowed";

/// String failing a closed literal set. Takes the path prefix, the
/// admitted literals, and the rendered offending value (debug-quoted
/// strings, bare type names otherwise); joining and quoting live
/// here so `check_value_at` stays format-free.
pub fn literal_not_allowed(path: &str, allowed: &[String], got: &str) -> Diagnostic {
    let joined = allowed
        .iter()
        .map(|member| format!("{member:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let message = format!("{path}: expected one of {joined}, got {got}");
    Diagnostic::new(
        KEY_DSL_TYPE_LITERAL_NOT_ALLOWED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PATH, path),
            (FIELD_EXPECTED, &joined),
            (FIELD_GOT, got),
        ]),
    )
}

pub const KEY_DSL_TYPE_RECORD_MISSING_FIELD: &str = "dsl.type.record_missing_field";

/// Record missing a required field. Takes the path prefix, the
/// missing field name, and the pre-rendered expected-fields list;
/// quoting lives here. Message matches the retired `bail!` bytes.
pub fn record_missing_field(path: &str, field: &str, expected_fields: &str) -> Diagnostic {
    let message = format!("{path}: missing field '{field}'; expected fields: {expected_fields}");
    Diagnostic::new(
        KEY_DSL_TYPE_RECORD_MISSING_FIELD,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PATH, path),
            (FIELD_FIELD, field),
            (FIELD_EXPECTED, expected_fields),
        ]),
    )
}

pub const KEY_DSL_TYPE_RECORD_UNKNOWN_FIELD: &str = "dsl.type.record_unknown_field";

/// Record holding an undeclared field. Takes the path prefix, the
/// unknown key, and the pre-rendered expected-fields list; quoting
/// lives here. Message matches the retired `bail!` bytes.
pub fn record_unknown_field(path: &str, field: &str, expected_fields: &str) -> Diagnostic {
    let message = format!("{path}: unknown field '{field}'; expected fields: {expected_fields}");
    Diagnostic::new(
        KEY_DSL_TYPE_RECORD_UNKNOWN_FIELD,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PATH, path),
            (FIELD_FIELD, field),
            (FIELD_EXPECTED, expected_fields),
        ]),
    )
}
