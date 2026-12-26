//! Keyed render failures (`render.*`). Wording lives here; call
//! sites pass structured data only, never `format!` strings.

use oxdock_diagnostics::Diagnostic;

pub const KEY_EMBEDDED_NOT_SYMLINK: &str = "render.embedded.not_symlink";

/// Structured field keys. Single spelling for the whole module:
/// constructors reference these, never literals, so a key rename is
/// one edit.
const FIELD_ABSPATH: &str = "abspath";
const FIELD_DIR: &str = "dir";
const FIELD_FRAGMENT: &str = "fragment";
const FIELD_INDENT: &str = "indent";
const FIELD_KEY: &str = "key";
const FIELD_KNOWN: &str = "known";
const FIELD_LINE: &str = "line";
const FIELD_MARKER: &str = "marker";
const FIELD_MODULE: &str = "module";
const FIELD_REASON: &str = "reason";
const FIELD_SOURCE: &str = "source";
const FIELD_TARGET: &str = "target";
const FIELD_TITLE: &str = "title";
const FIELD_TYPE: &str = "type";

/// Embedded virtual entry read as a symlink. Takes the absolute
/// path; the wording matches the host resolver's not-a-symlink
/// refusal so overlay and disk reads fail identically.
pub fn embedded_not_symlink(abspath: &str) -> Diagnostic {
    let message = format!("not a symlink: {abspath}");
    Diagnostic::new(
        KEY_EMBEDDED_NOT_SYMLINK,
        message,
        Diagnostic::make_fields(&[(FIELD_ABSPATH, abspath)]),
    )
}

/// Embedded pipeline bytes that are not UTF-8. Parameterless: the
/// wording is fixed (byte-identical to the historic anyhow context).
pub fn embedded_not_utf8() -> Diagnostic {
    Diagnostic::new(
        "render.embedded.not_utf8",
        "embedded pipeline is not UTF-8".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Fragment path with no placeholder-safe stem. Takes the path;
/// `Debug` quoting lives here.
pub fn fragment_unsafe_stem(text: &str) -> Diagnostic {
    let message = format!(
        "fragment '{text}' has no placeholder-safe stem; rename it to [A-Za-z0-9_-] segments"
    );
    Diagnostic::new(
        "render.fragment.unsafe_stem",
        message,
        Diagnostic::make_fields(&[(FIELD_FRAGMENT, text)]),
    )
}

/// Fragment vars scope that is not a map. Takes the type name.
pub fn expand_vars_not_map(type_name: &str) -> Diagnostic {
    let message = format!("EXPAND_TEMPLATE expects a MAP as its vars argument, got {type_name}");
    Diagnostic::new(
        "render.expand.vars_not_map",
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, type_name)]),
    )
}

/// Fragment env scope that is not a map. Takes the type name.
pub fn expand_env_not_map(type_name: &str) -> Diagnostic {
    let message = format!("EXPAND_TEMPLATE expects a MAP as its env argument, got {type_name}");
    Diagnostic::new(
        "render.expand.env_not_map",
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, type_name)]),
    )
}

/// Fragment env entry that is not a string. Takes the key plus the
/// value type name; rendering lives here.
pub fn expand_env_key_not_string(key: &str, type_name: &str) -> Diagnostic {
    let message = format!("EXPAND_TEMPLATE env key '{key}' must be a STRING, got {type_name}");
    Diagnostic::new(
        "render.expand.env_key_not_string",
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key), (FIELD_TYPE, type_name)]),
    )
}

/// Fragment expansion that produced non-UTF-8 bytes. Parameterless:
/// the wording is fixed (byte-identical to the historic anyhow
/// context). Practically unreachable: templates are read as UTF-8
/// before expansion.
pub fn expand_not_utf8() -> Diagnostic {
    Diagnostic::new(
        "render.expand.not_utf8",
        "expand fragment produced non-UTF-8".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Template path escaping the workspace root. Takes the absolute
/// path; `Debug` quoting lives here.
pub fn template_escapes_root(abspath: &str) -> Diagnostic {
    let message = format!("template escapes workspace root: {abspath:?}");
    Diagnostic::new(
        "render.template.escapes_root",
        message,
        Diagnostic::make_fields(&[(FIELD_ABSPATH, abspath)]),
    )
}

/// Comment marker that is blank or carries whitespace. Takes the
/// marker; `Debug` quoting lives here.
pub fn comment_marker_invalid(marker: &str) -> Diagnostic {
    let message = format!("marker must be one non-blank token, got {marker:?}");
    Diagnostic::new(
        "render.comment.marker_invalid",
        message,
        Diagnostic::make_fields(&[(FIELD_MARKER, marker)]),
    )
}

/// Section title that is empty or spans lines. Takes the title.
pub fn comment_section_title_invalid(title: &str) -> Diagnostic {
    let message = format!("section title must be one non-empty line, got {title:?}");
    Diagnostic::new(
        "render.comment.section_title_invalid",
        message,
        Diagnostic::make_fields(&[(FIELD_TITLE, title)]),
    )
}

/// Section indent carrying non-whitespace. Takes the indent.
pub fn comment_section_indent_invalid(indent: &str) -> Diagnostic {
    let message = format!("section indent must be whitespace only, got {indent:?}");
    Diagnostic::new(
        "render.comment.section_indent_invalid",
        message,
        Diagnostic::make_fields(&[(FIELD_INDENT, indent)]),
    )
}

/// Section title too long to leave a trailing rule. Takes the title.
pub fn comment_section_title_too_long(title: &str) -> Diagnostic {
    let message = format!("section title too long: {title:?}");
    Diagnostic::new(
        "render.comment.section_title_too_long",
        message,
        Diagnostic::make_fields(&[(FIELD_TITLE, title)]),
    )
}

/// Section title leaving no trailing rule. Takes the title.
pub fn comment_section_no_trailing_rule(title: &str) -> Diagnostic {
    let message = format!("section title leaves no trailing rule: {title:?}");
    Diagnostic::new(
        "render.comment.section_no_trailing_rule",
        message,
        Diagnostic::make_fields(&[(FIELD_TITLE, title)]),
    )
}

/// Section body line carrying a carriage return. Takes the line.
pub fn comment_section_body_carriage_return(line: &str) -> Diagnostic {
    let message = format!("section body lines must not carry carriage returns, got {line:?}");
    Diagnostic::new(
        "render.comment.section_body_carriage_return",
        message,
        Diagnostic::make_fields(&[(FIELD_LINE, line)]),
    )
}

/// Banner title that is empty or spans lines. Takes the title.
pub fn comment_banner_title_invalid(title: &str) -> Diagnostic {
    let message = format!("banner title must be one non-empty line, got {title:?}");
    Diagnostic::new(
        "render.comment.banner_title_invalid",
        message,
        Diagnostic::make_fields(&[(FIELD_TITLE, title)]),
    )
}

/// Banner template dir spanning lines. Takes the dir.
pub fn comment_banner_dir_invalid(template_dir: &str) -> Diagnostic {
    let message = format!("banner template dir must be one line, got {template_dir:?}");
    Diagnostic::new(
        "render.comment.banner_dir_invalid",
        message,
        Diagnostic::make_fields(&[(FIELD_DIR, template_dir)]),
    )
}

/// Banner title too long for the canonical width. Takes the title.
pub fn comment_banner_title_too_long(title: &str) -> Diagnostic {
    let message = format!("banner title too long: {title:?}");
    Diagnostic::new(
        "render.comment.banner_title_too_long",
        message,
        Diagnostic::make_fields(&[(FIELD_TITLE, title)]),
    )
}

/// Banner body line carrying a carriage return. Takes the line.
pub fn comment_banner_body_carriage_return(line: &str) -> Diagnostic {
    let message = format!("banner body lines must not carry carriage returns, got {line:?}");
    Diagnostic::new(
        "render.comment.banner_body_carriage_return",
        message,
        Diagnostic::make_fields(&[(FIELD_LINE, line)]),
    )
}

/// Manifest that fails to parse as TOML. Takes the concrete parser
/// failure; the text rides inline so the message matches the
/// retired `parse Cargo.toml` context chain byte-identically.
pub fn manifest_parse_failed(reason: &toml_edit::TomlError) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("parse Cargo.toml: {reason_text}");
    Diagnostic::new(
        "render.manifest.parse_failed",
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, reason_text.as_str())]),
    )
}

/// Root manifest missing its workspace member list. Parameterless:
/// the wording is fixed.
pub fn cargo_members_missing() -> Diagnostic {
    Diagnostic::new(
        "render.cargo.members_missing",
        "workspace.members not found or not an array".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Root manifest missing its workspace package table.
/// Parameterless: the wording is fixed.
pub fn cargo_package_missing() -> Diagnostic {
    Diagnostic::new(
        "render.cargo.package_missing",
        "workspace.package not found in Cargo.toml".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Root manifest missing its workspace authors list. Parameterless:
/// the wording is fixed.
pub fn cargo_authors_missing() -> Diagnostic {
    Diagnostic::new(
        "render.cargo.authors_missing",
        "workspace.package.authors not found in Cargo.toml".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Root manifest with an empty workspace authors list.
/// Parameterless: the wording is fixed.
pub fn cargo_authors_empty() -> Diagnostic {
    Diagnostic::new(
        "render.cargo.authors_empty",
        "workspace.package.authors is empty in Cargo.toml".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Root manifest author entry with no display name before the email.
/// Parameterless: the wording is fixed.
pub fn cargo_author_display_missing() -> Diagnostic {
    Diagnostic::new(
        "render.cargo.author_display_missing",
        "workspace.package.authors has no display name in Cargo.toml".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Root manifest missing its workspace license. Parameterless: the
/// wording is fixed.
pub fn cargo_license_missing() -> Diagnostic {
    Diagnostic::new(
        "render.cargo.license_missing",
        "workspace.package.license not found in Cargo.toml".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Root manifest missing its workspace repository. Parameterless:
/// the wording is fixed.
pub fn cargo_repository_missing() -> Diagnostic {
    Diagnostic::new(
        "render.cargo.repository_missing",
        "workspace.package.repository not found in Cargo.toml".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Author entry with no `<email>` suffix. Takes the raw entry;
/// `Debug` quoting lives here.
pub fn cargo_author_no_email_suffix(raw: &str) -> Diagnostic {
    let message = format!("workspace.package.authors entry {raw:?} needs an `<email>` suffix");
    Diagnostic::new(
        "render.cargo.author_no_email_suffix",
        message,
        Diagnostic::make_fields(&[(FIELD_SOURCE, raw)]),
    )
}

/// Author entry with an unclosed email bracket. Takes the raw entry.
pub fn cargo_author_no_email_close(raw: &str) -> Diagnostic {
    let message =
        format!("workspace.package.authors entry {raw:?} needs a closing `>` after the email");
    Diagnostic::new(
        "render.cargo.author_no_email_close",
        message,
        Diagnostic::make_fields(&[(FIELD_SOURCE, raw)]),
    )
}

/// Author entry with an empty email. Takes the raw entry.
pub fn cargo_author_empty_email(raw: &str) -> Diagnostic {
    let message = format!("workspace.package.authors entry {raw:?} has an empty email");
    Diagnostic::new(
        "render.cargo.author_empty_email",
        message,
        Diagnostic::make_fields(&[(FIELD_SOURCE, raw)]),
    )
}

/// Author entry with no display name before the email. Takes the raw
/// entry.
pub fn cargo_author_entry_no_display_name(raw: &str) -> Diagnostic {
    let message = format!("workspace.package.authors entry {raw:?} has no display name");
    Diagnostic::new(
        "render.cargo.author_entry_no_display_name",
        message,
        Diagnostic::make_fields(&[(FIELD_SOURCE, raw)]),
    )
}

/// Author entry without given plus family names. Takes the raw entry.
pub fn cargo_author_needs_given_family(raw: &str) -> Diagnostic {
    let message = format!(
        "workspace.package.authors entry {raw:?} needs given plus family names (`Given Family <email>`)"
    );
    Diagnostic::new(
        "render.cargo.author_needs_given_family",
        message,
        Diagnostic::make_fields(&[(FIELD_SOURCE, raw)]),
    )
}

/// Root manifest missing its workspace package version.
/// Parameterless: the wording is fixed.
pub fn version_missing() -> Diagnostic {
    Diagnostic::new(
        "render.version.missing",
        "workspace.package.version not found in Cargo.toml".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Member values JSON that fails to encode. Takes the concrete
/// serialization failure; the text rides inline so the message
/// matches the retired `encode values` context chain
/// byte-identically. Practically unreachable (strings serialize
/// infallibly); the constructor exists so the fallible signature
/// stays honest.
pub fn values_encode_failed(reason: &serde_json::Error) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("encode values: {reason_text}");
    Diagnostic::new(
        "render.rust.values_encode_failed",
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, reason_text.as_str())]),
    )
}

/// Expression that fails to lower to RPN. Takes the source plus the
/// concrete parser failure; the text rides inline so the message
/// matches the retired `cannot lower` mapping byte-identically.
pub fn oxdock_lower_failed(source: &str, reason: &oxdock_parser::ParseError) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("cannot lower {source:?}: {reason_text}");
    Diagnostic::new(
        "render.oxdock.lower_failed",
        message,
        Diagnostic::make_fields(&[(FIELD_SOURCE, source), (FIELD_REASON, &reason_text)]),
    )
}

/// Unknown generated-input key. Takes the key plus the known keys;
/// the list renders here.
pub fn oxdock_unknown_generated_key(key: &str, known: &[&str]) -> Diagnostic {
    let known_text = known.join(", ");
    let message = format!("unknown generated key '{key}'; known keys: {known_text}");
    Diagnostic::new(
        "render.oxdock.unknown_generated_key",
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key), (FIELD_KNOWN, known_text.as_str())]),
    )
}

/// Unknown plugin module name. Takes the module plus the known
/// modules; the list renders here.
pub fn oxdock_unknown_plugin_module(module: &str, known: &[&str]) -> Diagnostic {
    let known_text = known.join(", ");
    let message = format!("unknown plugin module '{module}'; known modules: {known_text}");
    Diagnostic::new(
        "render.oxdock.unknown_plugin_module",
        message,
        Diagnostic::make_fields(&[(FIELD_MODULE, module), (FIELD_KNOWN, known_text.as_str())]),
    )
}

/// Deferral target that is not a `MODULE::FUNC` entry. Takes the
/// target; `Debug` quoting lives here. Shared by the empty, solo,
/// and malformed-part rejections: one key, one mode.
pub fn defer_target_invalid_shape(target: &str) -> Diagnostic {
    let message = format!("DEFER::DEFER target must be MODULE::FUNC, got {target:?}");
    Diagnostic::new(
        "render.defer.target_invalid_shape",
        message,
        Diagnostic::make_fields(&[(FIELD_TARGET, target)]),
    )
}

/// Sentinel span with corrupt framing. Parameterless: the wording is
/// fixed.
pub fn defer_sentinel_invalid_framing() -> Diagnostic {
    Diagnostic::new(
        "render.defer.sentinel_invalid_framing",
        "deferred sentinel has invalid framing".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Sentinel payload that is not base64url. Parameterless: the
/// wording is fixed.
pub fn defer_sentinel_not_base64url() -> Diagnostic {
    Diagnostic::new(
        "render.defer.sentinel_not_base64url",
        "deferred sentinel payload is not base64url".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Sentinel payload that is not JSON. Parameterless: the wording is
/// fixed.
pub fn defer_sentinel_not_json() -> Diagnostic {
    Diagnostic::new(
        "render.defer.sentinel_not_json",
        "deferred sentinel payload is not JSON".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Sentinel envelope missing its target. Parameterless: the wording
/// is fixed.
pub fn defer_sentinel_missing_target() -> Diagnostic {
    Diagnostic::new(
        "render.defer.sentinel_missing_target",
        "deferred sentinel is missing its target".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Sentinel envelope missing its args. Parameterless: the wording is
/// fixed.
pub fn defer_sentinel_missing_args() -> Diagnostic {
    Diagnostic::new(
        "render.defer.sentinel_missing_args",
        "deferred sentinel is missing its args".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Decoded deferral target that is not a `MODULE::FUNC` entry. Takes
/// the target.
pub fn defer_target_not_qualified(target: &str) -> Diagnostic {
    let message = format!("deferred target '{target}' is not MODULE::FUNC");
    Diagnostic::new(
        "render.defer.target_not_qualified",
        message,
        Diagnostic::make_fields(&[(FIELD_TARGET, target)]),
    )
}

/// Deferred target naming no registered function. Takes the target
/// plus the known functions; the list renders here.
pub fn defer_unknown_target(target: &str, known: &[String]) -> Diagnostic {
    let known_text = known.join(", ");
    let message = format!("unknown deferred target '{target}'; known functions: {known_text}");
    Diagnostic::new(
        "render.defer.unknown_target",
        message,
        Diagnostic::make_fields(&[(FIELD_TARGET, target), (FIELD_KNOWN, known_text.as_str())]),
    )
}

/// Deferred call whose target invocation failed. Takes the target
/// plus the concrete call failure, reclaimed verbatim with the
/// deferred frame attached as the outer context. Inputs are always
/// keyed (`PureFn` returns `DiagnosticResult`), so there is no
/// unkeyed fallback: the payload keeps its key and the frame rides
/// `contexts()`, never the message.
pub fn defer_call_failed(target: &str, err: &Diagnostic) -> Diagnostic {
    let frame = format!("deferred call '{target}' failed");
    err.clone().with_contexts(vec![frame])
}

/// Deferred call returning a non-string. Takes the target plus the
/// value type name; rendering lives here.
pub fn defer_call_not_string(target: &str, type_name: &str) -> Diagnostic {
    let message = format!("deferred call '{target}' must return a STRING, got {type_name}");
    Diagnostic::new(
        "render.defer.call_not_string",
        message,
        Diagnostic::make_fields(&[(FIELD_TARGET, target), (FIELD_TYPE, type_name)]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toml_err() -> toml_edit::TomlError {
        "bad = [".parse::<toml_edit::DocumentMut>().unwrap_err()
    }

    fn serde_err() -> serde_json::Error {
        serde_json::from_slice::<serde_json::Value>(b"{bad}").unwrap_err()
    }

    fn parse_err_sample() -> oxdock_parser::ParseError {
        use oxdock_parser::{ParseErrorKind, SpanContext};
        oxdock_parser::ParseError::from_diagnostic(
            ParseErrorKind::Syntax,
            Diagnostic::new(
                "test.reason.sample",
                "boom".to_string(),
                Diagnostic::make_fields(&[]),
            ),
            &SpanContext::line_only(0),
        )
    }

    fn parse_err_fallback_sample() -> oxdock_parser::ParseError {
        use oxdock_parser::SpanContext;
        oxdock_parser::ParseError::syntax(
            "boom".to_string(),
            Vec::new(),
            None,
            &SpanContext::line_only(0),
        )
    }

    #[test]
    fn each_failure_has_a_distinct_key() {
        let keys = [
            embedded_not_utf8().key(),
            embedded_not_symlink("/ws/run.oxfile").key(),
            fragment_unsafe_stem("a/b.md").key(),
            expand_vars_not_map("STRING").key(),
            expand_env_not_map("INT").key(),
            expand_env_key_not_string("KEY", "INT").key(),
            expand_not_utf8().key(),
            template_escapes_root("/elsewhere/a.tmpl").key(),
            comment_marker_invalid("").key(),
            comment_section_title_invalid("").key(),
            comment_section_indent_invalid("\n").key(),
            comment_section_title_too_long("x").key(),
            comment_section_no_trailing_rule("x").key(),
            comment_section_body_carriage_return("a\rb").key(),
            comment_banner_title_invalid("").key(),
            comment_banner_dir_invalid("a\rb").key(),
            comment_banner_title_too_long("x").key(),
            comment_banner_body_carriage_return("a\rb").key(),
            manifest_parse_failed(&toml_err()).key(),
            cargo_members_missing().key(),
            cargo_package_missing().key(),
            cargo_authors_missing().key(),
            cargo_authors_empty().key(),
            cargo_author_display_missing().key(),
            cargo_license_missing().key(),
            cargo_repository_missing().key(),
            cargo_author_no_email_suffix("raw").key(),
            cargo_author_no_email_close("raw").key(),
            cargo_author_empty_email("raw").key(),
            cargo_author_entry_no_display_name("raw").key(),
            cargo_author_needs_given_family("raw").key(),
            version_missing().key(),
            values_encode_failed(&serde_err()).key(),
            oxdock_lower_failed("1 +", &parse_err_fallback_sample()).key(),
            oxdock_unknown_generated_key("nope", &["command_index"]).key(),
            oxdock_unknown_plugin_module("NOPE", &["SSH"]).key(),
            defer_target_invalid_shape("TOC").key(),
            defer_sentinel_invalid_framing().key(),
            defer_sentinel_not_base64url().key(),
            defer_sentinel_not_json().key(),
            defer_sentinel_missing_target().key(),
            defer_sentinel_missing_args().key(),
            defer_target_not_qualified("a::b::c").key(),
            defer_unknown_target("NOPE::MISSING", &["MARKDOWN::TOC".to_string()]).key(),
            // `defer_call_failed` reclaims its input's key by
            // construction (frame rides `contexts()`), so it mints
            // no key of its own; the reclaim test below pins it.
            defer_call_not_string("MARKDOWN::TOC", "INT").key(),
        ];
        let mut seen = std::collections::HashSet::new();
        for k in keys {
            assert!(seen.insert(k), "duplicate key {k}");
        }
    }

    #[test]
    fn messages_match_canonical_wording() {
        assert_eq!(
            embedded_not_utf8().message(),
            "embedded pipeline is not UTF-8"
        );
        assert_eq!(
            embedded_not_symlink("/ws/run.oxfile").message(),
            "not a symlink: /ws/run.oxfile"
        );
        assert_eq!(
            fragment_unsafe_stem("a/usage-(build.rs).md").message(),
            "fragment 'a/usage-(build.rs).md' has no placeholder-safe stem; rename it to [A-Za-z0-9_-] segments"
        );
        assert_eq!(
            expand_vars_not_map("STRING").message(),
            "EXPAND_TEMPLATE expects a MAP as its vars argument, got STRING"
        );
        assert_eq!(
            expand_env_not_map("INT").message(),
            "EXPAND_TEMPLATE expects a MAP as its env argument, got INT"
        );
        assert_eq!(
            expand_env_key_not_string("KEY", "INT").message(),
            "EXPAND_TEMPLATE env key 'KEY' must be a STRING, got INT"
        );
        assert_eq!(
            expand_not_utf8().message(),
            "expand fragment produced non-UTF-8"
        );
        assert_eq!(
            template_escapes_root("/elsewhere/a.tmpl").message(),
            "template escapes workspace root: \"/elsewhere/a.tmpl\""
        );
        assert_eq!(
            comment_marker_invalid("").message(),
            "marker must be one non-blank token, got \"\""
        );
        assert_eq!(
            comment_section_title_invalid("a\nb").message(),
            "section title must be one non-empty line, got \"a\\nb\""
        );
        assert_eq!(
            comment_section_indent_invalid("  \n ").message(),
            "section indent must be whitespace only, got \"  \\n \""
        );
        assert_eq!(
            comment_section_title_too_long("x").message(),
            "section title too long: \"x\""
        );
        assert_eq!(
            comment_section_no_trailing_rule("x").message(),
            "section title leaves no trailing rule: \"x\""
        );
        assert_eq!(
            comment_section_body_carriage_return("a\rb").message(),
            "section body lines must not carry carriage returns, got \"a\\rb\""
        );
        assert_eq!(
            comment_banner_title_invalid("").message(),
            "banner title must be one non-empty line, got \"\""
        );
        assert_eq!(
            comment_banner_dir_invalid("a\rb").message(),
            "banner template dir must be one line, got \"a\\rb\""
        );
        assert_eq!(
            comment_banner_title_too_long("x").message(),
            "banner title too long: \"x\""
        );
        assert_eq!(
            comment_banner_body_carriage_return("a\rb").message(),
            "banner body lines must not carry carriage returns, got \"a\\rb\""
        );
        assert!(
            manifest_parse_failed(&toml_err())
                .message()
                .starts_with("parse Cargo.toml: "),
            "keeps the retired context prefix with the parser text inline"
        );
        assert_eq!(
            cargo_members_missing().message(),
            "workspace.members not found or not an array"
        );
        assert_eq!(
            cargo_package_missing().message(),
            "workspace.package not found in Cargo.toml"
        );
        assert_eq!(
            cargo_authors_missing().message(),
            "workspace.package.authors not found in Cargo.toml"
        );
        assert_eq!(
            cargo_authors_empty().message(),
            "workspace.package.authors is empty in Cargo.toml"
        );
        assert_eq!(
            cargo_author_display_missing().message(),
            "workspace.package.authors has no display name in Cargo.toml"
        );
        assert_eq!(
            cargo_license_missing().message(),
            "workspace.package.license not found in Cargo.toml"
        );
        assert_eq!(
            cargo_repository_missing().message(),
            "workspace.package.repository not found in Cargo.toml"
        );
        assert_eq!(
            cargo_author_no_email_suffix("Jeremy Harris").message(),
            "workspace.package.authors entry \"Jeremy Harris\" needs an `<email>` suffix"
        );
        assert_eq!(
            cargo_author_no_email_close("Jeremy Harris <a").message(),
            "workspace.package.authors entry \"Jeremy Harris <a\" needs a closing `>` after the email"
        );
        assert_eq!(
            cargo_author_empty_email("Jeremy Harris <>").message(),
            "workspace.package.authors entry \"Jeremy Harris <>\" has an empty email"
        );
        assert_eq!(
            cargo_author_entry_no_display_name("<a@b.c>").message(),
            "workspace.package.authors entry \"<a@b.c>\" has no display name"
        );
        assert_eq!(
            cargo_author_needs_given_family("Jeremy").message(),
            "workspace.package.authors entry \"Jeremy\" needs given plus family names (`Given Family <email>`)"
        );
        assert_eq!(
            version_missing().message(),
            "workspace.package.version not found in Cargo.toml"
        );
        assert!(
            values_encode_failed(&serde_err())
                .message()
                .starts_with("encode values: "),
            "keeps the retired context prefix with the serializer text inline"
        );
        assert!(
            oxdock_lower_failed("1 +", &parse_err_fallback_sample())
                .message()
                .starts_with("cannot lower \"1 +\": "),
            "keeps the retired mapping prefix with the parser text inline"
        );
        assert!(
            oxdock_lower_failed("1 +", &parse_err_sample())
                .message()
                .starts_with("cannot lower \"1 +\": "),
            "keyed parser payloads render inline the same way"
        );
        assert_eq!(
            oxdock_unknown_generated_key("nope", &["command_index", "command_body"]).message(),
            "unknown generated key 'nope'; known keys: command_index, command_body"
        );
        assert_eq!(
            oxdock_unknown_plugin_module("NOPE", &["NET", "SSH"]).message(),
            "unknown plugin module 'NOPE'; known modules: NET, SSH"
        );
        assert_eq!(
            defer_target_invalid_shape("TOC").message(),
            "DEFER::DEFER target must be MODULE::FUNC, got \"TOC\""
        );
        assert_eq!(
            defer_sentinel_invalid_framing().message(),
            "deferred sentinel has invalid framing"
        );
        assert_eq!(
            defer_sentinel_not_base64url().message(),
            "deferred sentinel payload is not base64url"
        );
        assert_eq!(
            defer_sentinel_not_json().message(),
            "deferred sentinel payload is not JSON"
        );
        assert_eq!(
            defer_sentinel_missing_target().message(),
            "deferred sentinel is missing its target"
        );
        assert_eq!(
            defer_sentinel_missing_args().message(),
            "deferred sentinel is missing its args"
        );
        assert_eq!(
            defer_target_not_qualified("a::b::c").message(),
            "deferred target 'a::b::c' is not MODULE::FUNC"
        );
        assert_eq!(
            defer_unknown_target("NOPE::MISSING", &["MARKDOWN::TOC".to_string()]).message(),
            "unknown deferred target 'NOPE::MISSING'; known functions: MARKDOWN::TOC"
        );
        // `defer_call_failed` keeps the payload verbatim and rides
        // the deferred frame on `contexts()`; the reclaim test
        // pins the frame, the key, and the message together.
        assert_eq!(
            defer_call_failed("MARKDOWN::TOC", &embedded_not_utf8()).message(),
            embedded_not_utf8().message()
        );
        assert_eq!(
            defer_call_not_string("MARKDOWN::TOC", "INT").message(),
            "deferred call 'MARKDOWN::TOC' must return a STRING, got INT"
        );
    }

    #[test]
    fn deferred_call_failure_reclaims_keyed_causes() {
        let reclaimed = defer_call_failed("MARKDOWN::TOC", &embedded_not_utf8());
        assert_eq!(reclaimed.key(), embedded_not_utf8().key());
        assert_eq!(reclaimed.message(), embedded_not_utf8().message());
        assert_eq!(
            reclaimed.contexts(),
            &["deferred call 'MARKDOWN::TOC' failed".to_string()]
        );
    }
}
