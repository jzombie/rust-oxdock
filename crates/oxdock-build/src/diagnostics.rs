//! Build-script asset errors behind single constructors with stable keys.
//!
//! This module owns every build template and key (`build.*`). It builds on
//! the generic [`oxdock_diagnostics::Diagnostic`] transport but owns its
//! wording: changing build text happens here, never at the call sites.
//! Call sites pass structured data only, never `format!` strings.
//! Chain passthroughs render the flattened chain inline (never `with_source`,
//! since `Display` does not render `source` and `anyhow` would print a
//! chained source twice).

use oxdock_core::exec::diagnostics::flatten_chain;
use oxdock_diagnostics::Diagnostic;
use oxdock_fs::env as oxdock_env;

/// Structured field keys. Single spelling for the whole module:
/// constructors reference these, never literals, so a key rename is
/// one edit.
const FIELD_OUT_DIR: &str = "out_dir";
const FIELD_REL: &str = "rel";
const FIELD_REASON: &str = "reason";
const FIELD_TARGET: &str = "target";
const FIELD_WORKDIR: &str = "workdir";

pub const KEY_BUILD_ASSETS_COLLECT_FAILED: &str = "build.assets.collect_failed";

/// Asset collection from the materialized tree failed. Takes the
/// underlying failure; the flattened chain lives here so call sites
/// stay `format!`-free. Sourceless inlining wrapper (same shape as
/// the `exec` inlining family): the chain text is the message.
pub fn collect_assets_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to collect assets: {reason_text}");
    Diagnostic::new(
        KEY_BUILD_ASSETS_COLLECT_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_OUT_DIR_INVALID: &str = "build.out_dir.invalid";

/// `$OUT_DIR` does not name a guarded root. Takes the raw value plus
/// the underlying failure; the `OUT_DIR` spelling derives from the
/// declared env contract, never a literal.
pub fn invalid_out_dir(out: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!(
        "invalid {} {out}: {reason_text}",
        oxdock_env::cargo::build::OUT_DIR,
    );
    Diagnostic::new(
        KEY_BUILD_OUT_DIR_INVALID,
        message,
        Diagnostic::make_fields(&[(FIELD_OUT_DIR, out), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_MODULE_PATH_REJECTED: &str = "build.module.path_rejected";

/// Generated module path rejected by the guard. Takes the underlying
/// failure; the flattened chain lives here.
pub fn module_path_rejected(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("generated module path rejected: {reason_text}");
    Diagnostic::new(
        KEY_BUILD_MODULE_PATH_REJECTED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_SCRIPT_ESCAPES_MANIFEST: &str = "build.script.escapes_manifest";

/// DSL file path escapes the manifest dir. Takes the relative path
/// plus the underlying failure; quoting lives here.
pub fn dsl_path_escapes_manifest(rel: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("DSL path {rel} escapes manifest dir: {reason_text}");
    Diagnostic::new(
        KEY_BUILD_SCRIPT_ESCAPES_MANIFEST,
        message,
        Diagnostic::make_fields(&[(FIELD_REL, rel), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_SCRIPT_PARSE_FAILED: &str = "build.script.parse_failed";

/// DSL text failed to parse. Takes the underlying failure;
/// the flattened chain lives here so call sites stay
/// `format!`-free. Shared by both parse sites (one key, one mode).
pub fn script_parse_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("parse error: {reason_text}");
    Diagnostic::new(
        KEY_BUILD_SCRIPT_PARSE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_SCRIPT_EXECUTION_FAILED: &str = "build.script.execution_failed";

/// DSL execution failed. Takes the underlying failure; the full
/// flattened chain lives here.
pub fn script_execution_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("execution error: {reason_text}");
    Diagnostic::new(
        KEY_BUILD_SCRIPT_EXECUTION_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_WORKDIR_MISSING: &str = "build.workdir.missing";

/// Final workdir missing after the build. Takes the display path plus
/// the underlying failure; rendering lives here.
pub fn final_workdir_missing(workdir: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("final workdir missing after build: {workdir} ({reason_text})");
    Diagnostic::new(
        KEY_BUILD_WORKDIR_MISSING,
        message,
        Diagnostic::make_fields(&[(FIELD_WORKDIR, workdir), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_WORKDIR_NOT_DIR: &str = "build.workdir.not_dir";

/// Final workdir exists but is not a directory. Takes the display
/// path; rendering lives here.
pub fn final_workdir_not_dir(workdir: &str) -> Diagnostic {
    let message = format!("final workdir is not a directory: {workdir}");
    Diagnostic::new(
        KEY_BUILD_WORKDIR_NOT_DIR,
        message,
        Diagnostic::make_fields(&[(FIELD_WORKDIR, workdir)]),
    )
}

pub const KEY_BUILD_OUT_DIR_NOT_DIR: &str = "build.out_dir.not_dir";

/// `$OUT_DIR` destination exists but is not a directory. Takes the
/// display path; the `OUT_DIR` spelling derives from the declared env
/// contract, never a literal.
pub fn out_dir_target_not_dir(target: &str) -> Diagnostic {
    let message = format!(
        "{} destination exists but is not a directory: {target}",
        oxdock_env::cargo::build::OUT_DIR,
    );
    Diagnostic::new(
        KEY_BUILD_OUT_DIR_NOT_DIR,
        message,
        Diagnostic::make_fields(&[(FIELD_TARGET, target)]),
    )
}

pub const KEY_BUILD_OUT_DIR_CREATE_FAILED: &str = "build.out_dir.create_failed";

/// Materialize target could not be created. Takes the display path
/// plus the underlying failure; rendering lives here.
pub fn out_dir_create_failed(target: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to create {target}: {reason_text}");
    Diagnostic::new(
        KEY_BUILD_OUT_DIR_CREATE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_TARGET, target), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_OUT_DIR_MISSING: &str = "build.out_dir.missing";

/// `$OUT_DIR` is unset (not running as a build script). Takes the
/// concrete env failure (chainless, so the `Display` equals the
/// flattened text); the `OUT_DIR` spelling derives from the declared env
/// contract, never a literal.
pub fn out_dir_missing(reason: &std::env::VarError) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!(
        "{} missing (not running as a build script?): {reason_text}",
        oxdock_env::cargo::build::OUT_DIR,
    );
    Diagnostic::new(
        KEY_BUILD_OUT_DIR_MISSING,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_MANIFEST_DIR_MISSING_FOR_DSL_RESOLUTION: &str =
    "build.manifest_dir.missing_for_dsl_resolution";

/// Manifest dir unavailable when resolving a file-based DSL source.
/// Takes the wrapped resolver failure; the chain renders inline.
/// Distinct key from the sibling manifest-dir ctors below: the retired
/// context wordings differ, and bytes stay identical.
pub fn manifest_dir_missing_for_dsl_resolution(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!(
        "{} missing for DSL resolution: {reason_text}",
        oxdock_env::cargo::MANIFEST_DIR,
    );
    Diagnostic::new(
        KEY_BUILD_MANIFEST_DIR_MISSING_FOR_DSL_RESOLUTION,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_MANIFEST_DIR_MISSING_FOR_DIRECTIVES: &str =
    "build.manifest_dir.missing_for_directives";

/// Manifest dir unavailable when computing rerun directives. Takes
/// the concrete env failure; rendering lives here. Distinct key:
/// the retired wording carries the build-script hint.
pub fn manifest_dir_missing_for_directives(reason: &std::env::VarError) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!(
        "{} missing (not running as a build script?): {reason_text}",
        oxdock_env::cargo::MANIFEST_DIR,
    );
    Diagnostic::new(
        KEY_BUILD_MANIFEST_DIR_MISSING_FOR_DIRECTIVES,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_MANIFEST_DIR_MISSING: &str = "build.manifest_dir.missing";

/// Manifest dir unavailable when materializing. Takes the wrapped
/// resolver failure; the chain renders inline. Distinct key: the
/// retired wording is the bare missing text.
pub fn manifest_dir_missing(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{} missing: {reason_text}", oxdock_env::cargo::MANIFEST_DIR,);
    Diagnostic::new(
        KEY_BUILD_MANIFEST_DIR_MISSING,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_SCRIPT_READ_FAILED: &str = "build.script.read_failed";

/// DSL source file unreadable. Takes the relative path plus the
/// wrapped filesystem failure; quoting lives here, the chain renders
/// inline.
pub fn dsl_script_read_failed(rel: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to read DSL script {rel}: {reason_text}");
    Diagnostic::new(
        KEY_BUILD_SCRIPT_READ_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REL, rel), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_WORKSPACE_ROOT_DISCOVER_FAILED: &str = "build.workspace_root.discover_failed";

/// Workspace root discovery failed. Takes the wrapped failure; the
/// chain renders inline.
pub fn workspace_root_discover_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to discover workspace root: {reason_text}");
    Diagnostic::new(
        KEY_BUILD_WORKSPACE_ROOT_DISCOVER_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_STAGE_COPY_FAILED: &str = "build.stage.copy_failed";

/// Built tree could not be copied into staging. Takes the underlying
/// failure; the flattened chain lives here.
pub fn stage_copy_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to copy build output into staging: {reason_text}");
    Diagnostic::new(
        KEY_BUILD_STAGE_COPY_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_ASSETS_EMIT_FAILED: &str = "build.assets.emit_failed";

/// Embed module emission failed. Takes the concrete `syn::Error`
/// from `oxdock_embed::emit_embed_module` (foreign `syn::Result`,
/// no `Diagnostic` channel); the message is the syn text verbatim
/// (same bytes the retired `from_anyhow` fallback produced), so
/// call sites stay `format!`-free. Distinct key from
/// `build.operation.failed`: the emit path is its own owner.
pub fn emit_module_failed(reason: &syn::Error) -> Diagnostic {
    let reason_text = reason.to_string();
    Diagnostic::new(
        KEY_BUILD_ASSETS_EMIT_FAILED,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_BUILD_ASSETS_DIR_ENTRY_TYPE_FAILED: &str = "build.assets.dir_entry_type_failed";

/// Directory entry type query failed. Takes the concrete
/// `std::io::Error` from `DirEntry::file_type`; the message is the
/// io text verbatim (same bytes the retired `from_anyhow`
/// fallback produced). Distinct key: the entry path is not
/// available at the `file_type` call, so the reason stands alone.
pub fn dir_entry_type_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = reason.to_string();
    Diagnostic::new(
        KEY_BUILD_ASSETS_DIR_ENTRY_TYPE_FAILED,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

/// Generic build-operation failure. Takes the underlying failure;
/// the flattened chain lives here so call sites stay
/// `format!`-free. Message is the reason verbatim.
pub fn operation_failed(reason: &Diagnostic) -> Diagnostic {
    operation_failed_fallback(&flatten_chain(reason))
}

pub const KEY_BUILD_OPERATION_FAILED: &str = "build.operation.failed";

/// Unkeyed build-operation fallback. Takes the pre-rendered chain
/// text verbatim (like `eval_dispatch_fallback`); rendering
/// lives here.
pub fn operation_failed_fallback(reason_text: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_BUILD_OPERATION_FAILED,
        reason_text.to_string(),
        Diagnostic::make_fields(&[(FIELD_REASON, reason_text)]),
    )
}

#[cfg(test)]
pub(crate) fn reason_sample(msg: &str) -> Diagnostic {
    Diagnostic::new(
        "test.reason.sample",
        msg.to_string(),
        Diagnostic::make_fields(&[]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var_err() -> std::env::VarError {
        std::env::var("OXDOCK_BUILD_TEST_DEFINITELY_UNSET_VAR").unwrap_err()
    }

    fn syn_error_sample() -> syn::Error {
        syn::Error::new(proc_macro2::Span::call_site(), "boom")
    }

    #[test]
    fn each_failure_has_a_distinct_key() {
        let err = reason_sample("boom");
        let keys = [
            collect_assets_failed(&err).key(),
            invalid_out_dir("out", &err).key(),
            module_path_rejected(&err).key(),
            dsl_path_escapes_manifest("a.oxdock", &err).key(),
            script_parse_failed(&err).key(),
            script_execution_failed(&err).key(),
            final_workdir_missing("/tmp/w", &err).key(),
            final_workdir_not_dir("/tmp/w").key(),
            out_dir_target_not_dir("/tmp/t").key(),
            out_dir_create_failed("/tmp/t", &err).key(),
            out_dir_missing(&var_err()).key(),
            manifest_dir_missing_for_dsl_resolution(&err).key(),
            manifest_dir_missing_for_directives(&var_err()).key(),
            manifest_dir_missing(&err).key(),
            dsl_script_read_failed("a.oxdock", &err).key(),
            workspace_root_discover_failed(&err).key(),
            stage_copy_failed(&err).key(),
            emit_module_failed(&syn_error_sample()).key(),
            dir_entry_type_failed(&std::io::Error::other("x")).key(),
            operation_failed(&err).key(),
        ];
        let mut seen = std::collections::HashSet::new();
        for k in keys {
            assert!(seen.insert(k), "duplicate key {k}");
        }
    }

    #[test]
    fn each_failure_key_matches_its_const() {
        // Pins the const wiring: every constructor cites its KEY_*.
        let err = reason_sample("boom");
        assert_eq!(
            collect_assets_failed(&err).key(),
            super::KEY_BUILD_ASSETS_COLLECT_FAILED
        );
        assert_eq!(
            invalid_out_dir("out", &err).key(),
            super::KEY_BUILD_OUT_DIR_INVALID
        );
        assert_eq!(
            module_path_rejected(&err).key(),
            super::KEY_BUILD_MODULE_PATH_REJECTED
        );
        assert_eq!(
            dsl_path_escapes_manifest("a.oxdock", &err).key(),
            super::KEY_BUILD_SCRIPT_ESCAPES_MANIFEST
        );
        assert_eq!(
            script_parse_failed(&err).key(),
            super::KEY_BUILD_SCRIPT_PARSE_FAILED
        );
        assert_eq!(
            script_execution_failed(&err).key(),
            super::KEY_BUILD_SCRIPT_EXECUTION_FAILED
        );
        assert_eq!(
            final_workdir_missing("/tmp/w", &err).key(),
            super::KEY_BUILD_WORKDIR_MISSING
        );
        assert_eq!(
            final_workdir_not_dir("/tmp/w").key(),
            super::KEY_BUILD_WORKDIR_NOT_DIR
        );
        assert_eq!(
            out_dir_target_not_dir("/tmp/t").key(),
            super::KEY_BUILD_OUT_DIR_NOT_DIR
        );
        assert_eq!(
            out_dir_create_failed("/tmp/t", &err).key(),
            super::KEY_BUILD_OUT_DIR_CREATE_FAILED
        );
        assert_eq!(
            out_dir_missing(&var_err()).key(),
            super::KEY_BUILD_OUT_DIR_MISSING
        );
        assert_eq!(
            manifest_dir_missing_for_dsl_resolution(&err).key(),
            super::KEY_BUILD_MANIFEST_DIR_MISSING_FOR_DSL_RESOLUTION
        );
        assert_eq!(
            manifest_dir_missing_for_directives(&var_err()).key(),
            super::KEY_BUILD_MANIFEST_DIR_MISSING_FOR_DIRECTIVES
        );
        assert_eq!(
            manifest_dir_missing(&err).key(),
            super::KEY_BUILD_MANIFEST_DIR_MISSING
        );
        assert_eq!(
            dsl_script_read_failed("a.oxdock", &err).key(),
            super::KEY_BUILD_SCRIPT_READ_FAILED
        );
        assert_eq!(
            workspace_root_discover_failed(&err).key(),
            super::KEY_BUILD_WORKSPACE_ROOT_DISCOVER_FAILED
        );
        assert_eq!(
            stage_copy_failed(&err).key(),
            super::KEY_BUILD_STAGE_COPY_FAILED
        );
        assert_eq!(
            emit_module_failed(&syn_error_sample()).key(),
            super::KEY_BUILD_ASSETS_EMIT_FAILED
        );
        assert_eq!(
            dir_entry_type_failed(&std::io::Error::other("x")).key(),
            super::KEY_BUILD_ASSETS_DIR_ENTRY_TYPE_FAILED
        );
        assert_eq!(
            operation_failed(&err).key(),
            super::KEY_BUILD_OPERATION_FAILED
        );
    }

    #[test]
    fn messages_match_canonical_wording() {
        let err = reason_sample("boom");
        assert_eq!(
            collect_assets_failed(&err).message(),
            "failed to collect assets: boom"
        );
        assert_eq!(
            invalid_out_dir("out", &err).message(),
            "invalid OUT_DIR out: boom"
        );
        assert_eq!(
            module_path_rejected(&err).message(),
            "generated module path rejected: boom"
        );
        assert_eq!(
            dsl_path_escapes_manifest("a.oxdock", &err).message(),
            "DSL path a.oxdock escapes manifest dir: boom"
        );
        assert_eq!(script_parse_failed(&err).message(), "parse error: boom");
        assert_eq!(
            script_execution_failed(&err).message(),
            "execution error: boom"
        );
        assert_eq!(
            final_workdir_missing("/tmp/w", &err).message(),
            "final workdir missing after build: /tmp/w (boom)"
        );
        assert_eq!(
            final_workdir_not_dir("/tmp/w").message(),
            "final workdir is not a directory: /tmp/w"
        );
        assert_eq!(
            out_dir_target_not_dir("/tmp/t").message(),
            "OUT_DIR destination exists but is not a directory: /tmp/t"
        );
        assert_eq!(
            out_dir_create_failed("/tmp/t", &err).message(),
            "failed to create /tmp/t: boom"
        );
        assert_eq!(
            out_dir_missing(&var_err()).message(),
            "OUT_DIR missing (not running as a build script?): environment variable not found"
        );
        assert_eq!(
            manifest_dir_missing_for_dsl_resolution(&err).message(),
            "CARGO_MANIFEST_DIR missing for DSL resolution: boom"
        );
        assert_eq!(
            manifest_dir_missing_for_directives(&var_err()).message(),
            "CARGO_MANIFEST_DIR missing (not running as a build script?): environment variable not found"
        );
        assert_eq!(
            manifest_dir_missing(&err).message(),
            "CARGO_MANIFEST_DIR missing: boom"
        );
        assert_eq!(
            dsl_script_read_failed("a.oxdock", &err).message(),
            "failed to read DSL script a.oxdock: boom"
        );
        assert_eq!(
            workspace_root_discover_failed(&err).message(),
            "failed to discover workspace root: boom"
        );
        assert_eq!(
            stage_copy_failed(&err).message(),
            "failed to copy build output into staging: boom"
        );
        assert_eq!(operation_failed(&err).message(), "boom");
        assert_eq!(operation_failed_fallback("boom").message(), "boom");
        assert_eq!(emit_module_failed(&syn_error_sample()).message(), "boom");
        assert_eq!(
            emit_module_failed(&syn_error_sample()).key(),
            super::KEY_BUILD_ASSETS_EMIT_FAILED
        );
        assert_eq!(
            dir_entry_type_failed(&std::io::Error::other("denied")).message(),
            "denied"
        );
        assert_eq!(
            dir_entry_type_failed(&std::io::Error::other("x")).key(),
            super::KEY_BUILD_ASSETS_DIR_ENTRY_TYPE_FAILED
        );
    }

    #[test]
    fn out_dir_spelling_follows_env_contract() {
        let err = reason_sample("boom");
        assert!(
            invalid_out_dir("out", &err)
                .message()
                .contains(oxdock_env::cargo::build::OUT_DIR)
        );
        assert!(
            out_dir_target_not_dir("/tmp/t")
                .message()
                .contains(oxdock_env::cargo::build::OUT_DIR)
        );
        assert!(
            out_dir_missing(&var_err())
                .message()
                .contains(oxdock_env::cargo::build::OUT_DIR)
        );
        assert!(
            manifest_dir_missing_for_dsl_resolution(&err)
                .message()
                .contains(oxdock_env::cargo::MANIFEST_DIR)
        );
        assert!(
            manifest_dir_missing_for_directives(&var_err())
                .message()
                .contains(oxdock_env::cargo::MANIFEST_DIR)
        );
        assert!(
            manifest_dir_missing(&err)
                .message()
                .contains(oxdock_env::cargo::MANIFEST_DIR)
        );
    }
}
