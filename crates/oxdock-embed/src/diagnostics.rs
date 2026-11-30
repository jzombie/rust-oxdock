//! Binary-embedding gather failures behind single constructors with stable keys.
//!
//! This module owns every embed template and key (`embed.*`). It builds on
//! the generic [`oxdock_diagnostics::Diagnostic`] transport but owns its
//! wording: changing embed text happens here, never at the call sites.
//! Call sites pass structured data only, never `format!` strings.
//! Failures wrapping a keyed [`Diagnostic`] inline the flattened chain
//! (sourceless, same shape as the `exec` inlining family and
//! `build.assets.collect_failed`); concrete-typed failures
//! (`std::io::Error`, [`std::path::StripPrefixError`]) ride as the
//! chained source so `Error::source` keeps them.

use oxdock_diagnostics::{Diagnostic, flatten_chain};

/// Structured field keys. Single spelling for the whole module:
/// constructors reference these, never literals, so a key rename is
/// one edit.
const FIELD_DIR: &str = "dir";
const FIELD_ENTRY: &str = "entry";
const FIELD_ERR: &str = "err";
const FIELD_PATH: &str = "path";
const FIELD_REASON: &str = "reason";
const FIELD_REL: &str = "rel";
const FIELD_ROOT: &str = "root";

/// Asset directory listing failed. Takes the directory plus the
/// underlying keyed failure; the flattened chain lives here so the
/// call site stays `format!`-free.
pub fn read_assets_failed(dir: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to read assets in {dir}: {reason_text}");
    Diagnostic::new(
        "embed.gather.read_assets_failed",
        message,
        Diagnostic::make_fields(&[(FIELD_DIR, dir), (FIELD_REASON, &reason_text)]),
    )
}

/// Guarding a discovered entry under the asset root failed. Takes the
/// entry plus the underlying keyed failure; the flattened chain lives
/// here so the call site stays `format!`-free.
pub fn guard_entry_failed(entry: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to guard entry {entry}: {reason_text}");
    Diagnostic::new(
        "embed.gather.guard_entry_failed",
        message,
        Diagnostic::make_fields(&[(FIELD_ENTRY, entry), (FIELD_REASON, &reason_text)]),
    )
}

/// Entry file-type read failed. Takes the path plus the typed I/O
/// failure; rendering lives here. Bare message with the typed I/O
/// error as the chained source (never inlined: `flatten_chain` and
/// `Display` already join the source once, so inlining would print
/// the cause twice).
pub fn file_type_failed(path: &str, err: &std::io::Error) -> Diagnostic {
    let err_text = err.to_string();
    let message = format!("failed to read file type for {path}");
    Diagnostic::new(
        "embed.gather.file_type_failed",
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_ERR, err_text.as_str())]),
    )
    .with_source(std::sync::Arc::new(std::io::Error::new(
        err.kind(),
        err_text,
    )))
}

/// Discovered entry is not under the asset root. Takes both paths plus
/// the typed strip failure; rendering lives here. Bare message with
/// the strip error as the chained source (never inlined: the join
/// renders the depth once, so inlining would print the cause twice).
pub fn entry_not_under_root(
    entry: &str,
    root: &str,
    reason: std::path::StripPrefixError,
) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("embedded file {entry} not under {root}");
    Diagnostic::new(
        "embed.gather.entry_not_under_root",
        message,
        Diagnostic::make_fields(&[
            (FIELD_ENTRY, entry),
            (FIELD_ROOT, root),
            (FIELD_REASON, reason_text.as_str()),
        ]),
    )
    .with_source(std::sync::Arc::new(reason))
}

/// Discovered entry path is not valid UTF-8. Takes the path;
/// parameterless beyond it since the wording is fixed.
pub fn entry_path_not_utf8(path: &str) -> Diagnostic {
    let message = format!("embedded file path is not valid UTF-8: {path}");
    Diagnostic::new(
        "embed.gather.entry_path_not_utf8",
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path)]),
    )
}

/// Asset file read for hashing failed. Takes the forward-slash
/// relative path plus the underlying keyed failure; the flattened
/// chain lives here so the call site stays `format!`-free.
pub fn read_file_failed(rel: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to read {rel} for hashing: {reason_text}");
    Diagnostic::new(
        "embed.gather.read_file_failed",
        message,
        Diagnostic::make_fields(&[(FIELD_REL, rel), (FIELD_REASON, &reason_text)]),
    )
}

/// Asset metadata read failed. Takes the forward-slash relative path
/// plus the underlying keyed failure; the flattened chain lives here
/// so the call site stays `format!`-free.
pub fn read_metadata_failed(rel: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to read metadata for {rel}: {reason_text}");
    Diagnostic::new(
        "embed.gather.read_metadata_failed",
        message,
        Diagnostic::make_fields(&[(FIELD_REL, rel), (FIELD_REASON, &reason_text)]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reason_sample(msg: &str) -> Diagnostic {
        Diagnostic::new(
            "test.reason.sample",
            msg.to_string(),
            Diagnostic::make_fields(&[]),
        )
    }

    /// A `StripPrefixError` needs a real path pair to exist; this is
    /// test-only sample construction (no filesystem access), so the
    /// path-abstraction lints are waived on this helper alone.
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    fn sample_strip_error() -> std::path::StripPrefixError {
        std::path::Path::new("a")
            .strip_prefix("b")
            .expect_err("disjoint paths must not strip")
    }

    #[test]
    fn gather_keys_are_stable() {
        let io_err = std::io::Error::other("boom");
        let strip_err = sample_strip_error();
        assert_eq!(
            read_assets_failed("dir", &reason_sample("inner")).key(),
            "embed.gather.read_assets_failed"
        );
        assert_eq!(
            guard_entry_failed("entry", &reason_sample("inner")).key(),
            "embed.gather.guard_entry_failed"
        );
        assert_eq!(
            file_type_failed("path", &io_err).key(),
            "embed.gather.file_type_failed"
        );
        assert_eq!(
            entry_not_under_root("a", "b", strip_err).key(),
            "embed.gather.entry_not_under_root"
        );
        assert_eq!(
            entry_path_not_utf8("path").key(),
            "embed.gather.entry_path_not_utf8"
        );
        assert_eq!(
            read_file_failed("rel", &reason_sample("inner")).key(),
            "embed.gather.read_file_failed"
        );
        assert_eq!(
            read_metadata_failed("rel", &reason_sample("inner")).key(),
            "embed.gather.read_metadata_failed"
        );
    }

    #[test]
    fn gather_wrappers_inline_the_inner_chain() {
        let inner = reason_sample("inner cause");
        let message = read_assets_failed("assets", &inner).message().to_string();
        assert!(
            message.contains("failed to read assets in assets"),
            "{message}"
        );
        assert!(message.contains("inner cause"), "{message}");
    }

    #[test]
    fn file_type_failure_keeps_io_source() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "gone");
        let diag = file_type_failed("path", &io_err);
        // Bare message: the cause rides as the chained source, never
        // inlined, so the join below prints it exactly once.
        assert_eq!(diag.message(), "failed to read file type for path");
        let source = std::error::Error::source(&diag).expect("io source kept");
        assert!(source.to_string().contains("gone"));
    }

    #[test]
    fn sourced_constructors_print_the_cause_once() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "gone");
        let diag = file_type_failed("path", &io_err);
        assert_eq!(
            flatten_chain(&diag),
            "failed to read file type for path: gone"
        );
        let strip_err = sample_strip_error();
        let strip_text = strip_err.to_string();
        let diag = entry_not_under_root("a", "b", strip_err);
        assert_eq!(
            flatten_chain(&diag),
            format!("embedded file a not under b: {strip_text}")
        );
    }
}
