//! Stable host key load-or-create behind the workspace guard.
//!
//! `SSH_SERVE` with `key_path` set keeps one Ed25519 host key across
//! restarts so `known_hosts` stays valid. Empty or absent `key_path`
//! keeps the traceless ephemeral key (fresh in memory per call).
//! Creation is atomic `0600` at open time (never write-then-chmod);
//! pre-existing files load only with safe Unix permissions. Losers of a
//! first-start race re-read briefly in case they caught a partial write.

use oxdock_diagnostics::{Diagnostic, DiagnosticResult};

use crate::diagnostics as ssh_diag;
use oxdock_core::StepCtx;
use oxdock_fs::{GuardedPath, PathResolver, to_forward_slashes};
use oxdock_process::ProcessManager;
use russh::keys::{Algorithm, PrivateKey};

/// Load or create the Ed25519 host key for `SSH_SERVE`. Returns `None`
/// when `key_path` is absent or blank (ephemeral in-memory key).
pub fn load_or_create_host_key<P: ProcessManager>(
    cx: &StepCtx<P>,
    func: &str,
    key_path: Option<String>,
) -> DiagnosticResult<Option<PrivateKey>> {
    let Some(raw) = key_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let root = cx.cwd().root();
    let guarded = anchor_key_path(root, raw, func)?;
    let resolver =
        PathResolver::new(root, root).map_err(|e| ssh_diag::host_key_resolver_failed(func, &e))?;
    if !resolver.exists(&guarded) {
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
            .map_err(ssh_diag::host_key_generate_failed)?;
        let pem = key
            .to_openssh(russh::keys::ssh_key::LineEnding::LF)
            .map_err(ssh_diag::host_key_encode_failed)?;
        match resolver.write_private_file(&guarded, pem.as_bytes()) {
            Ok(()) => return Ok(Some(key)),
            Err(err) if is_io_kind(&err, std::io::ErrorKind::AlreadyExists) => {
                // Lost the first-start race: the winner creates the file
                // empty (`create_new`) and fills it after, so a first
                // read here can catch a partial PEM. Retry briefly; a
                // temp-file-plus-rename would avoid the window but break
                // the single-winner invariant (last-writer-wins leaves
                // the loser's in-memory key diverging from the file).
                return read_existing_key_retry(&resolver, &guarded, func);
            }
            Err(err) => {
                // We created the file but failed to fill it; remove the
                // partial so the next boot regenerates instead of
                // tripping the parse gate on our own rubbish.
                let _ = resolver.remove_file(&guarded);
                return Err(err);
            }
        }
    }
    // Every read below is retry-guarded: whether this caller lost the
    // `create_new` race above or observed `exists() == true` while the
    // winner is still filling the PEM bytes, a first parse failure may
    // be transient.
    read_existing_key_retry(&resolver, &guarded, func)
}

/// Anchor a user-supplied `key_path` to the workspace root, mirroring
/// READ/WRITE/WORKDIR: a leading `/` means the workspace root (not the
/// filesystem root), genuinely in-root absolutes are preserved, and
/// anything escaping still bails. Relative paths stay root-anchored.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn anchor_key_path(root: &std::path::Path, raw: &str, func: &str) -> DiagnosticResult<GuardedPath> {
    let normalized = to_forward_slashes(raw);
    let rel_path = std::path::Path::new(&normalized);
    if PathResolver::is_absolute_or_rooted(rel_path) {
        if let Ok(guarded) = GuardedPath::new(root, rel_path) {
            return Ok(guarded);
        }
        let rel = PathResolver::root_relative_path(rel_path);
        let Some(rel_str) = rel.to_str().filter(|s| !s.is_empty()) else {
            return Err(ssh_diag::key_path_escapes(func, raw));
        };
        return GuardedPath::new_root(root)
            .map_err(|e| ssh_diag::key_guard_failed(func, &e))?
            .join(rel_str)
            .map_err(|e| ssh_diag::key_path_join_failed(func, raw, &e));
    }
    GuardedPath::new_root(root)
        .map_err(|e| ssh_diag::key_guard_failed(func, &e))?
        .join(&normalized)
        .map_err(|e| ssh_diag::key_path_join_failed(func, raw, &e))
}

/// Bounded re-read for every host-key load: the winner's PEM bytes land
/// microseconds after the file appears, so a read or parse failure may be
/// transient regardless of which path the caller took (lost `create_new`
/// race, or `exists()` already true mid-write). Only the byte read plus
/// OpenSSH parse retries; the metadata and permission gate runs once up
/// front and the key-type check runs on the success path, so deterministic
/// failures (bad permissions, non-Ed25519 key) fast-fail with no sleep.
fn read_existing_key_retry(
    resolver: &PathResolver,
    guarded: &GuardedPath,
    func: &str,
) -> DiagnosticResult<Option<PrivateKey>> {
    let meta = resolver
        .metadata(guarded)
        .map_err(|e| ssh_diag::host_key_stat_failed(&guarded.display().to_string(), &e))?;
    assert_safe_mode(guarded, &meta, func)?;
    let mut attempts = 0;
    loop {
        match read_and_parse_key(resolver, guarded, func) {
            Ok(key) => {
                if key.algorithm() != Algorithm::Ed25519 {
                    return Err(ssh_diag::host_key_must_be_ed25519(
                        func,
                        &guarded.display().to_string(),
                        &key.algorithm(),
                    ));
                }
                return Ok(Some(key));
            }
            Err(_) if attempts < 5 => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(err) => return Err(err),
        }
    }
}

/// Read and OpenSSH-parse a pre-existing host key file: the only stage
/// subject to first-start partial writes, hence the only stage retried.
fn read_and_parse_key(
    resolver: &PathResolver,
    guarded: &GuardedPath,
    func: &str,
) -> DiagnosticResult<PrivateKey> {
    let bytes = resolver
        .read_file(guarded)
        .map_err(|e| ssh_diag::host_key_read_failed(func, &guarded.display().to_string(), &e))?;
    PrivateKey::from_openssh(&bytes)
        .map_err(|e| ssh_diag::host_key_parse_failed(func, &guarded.display().to_string(), e))
}

/// Bail when group or world have any access to a pre-existing key file
/// (Unix-only; Windows ACLs are a follow-up).
fn assert_safe_mode(
    guarded: &GuardedPath,
    meta: &std::fs::Metadata,
    func: &str,
) -> DiagnosticResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(ssh_diag::host_key_insecure_permissions(
                func,
                &guarded.display().to_string(),
                mode,
            ));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (guarded, meta, func);
    }
    Ok(())
}

/// True when any error in the chain is a std IO error of `kind`.
/// Walks `std::error::Error::source` links from the keyed payload,
/// so context frames above a typed source stay visible natively.
fn is_io_kind(err: &Diagnostic, kind: std::io::ErrorKind) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> =
        Some(err as &(dyn std::error::Error + 'static));
    while let Some(node) = current {
        if node
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == kind)
        {
            return true;
        }
        current = node.source();
    }
    false
}
