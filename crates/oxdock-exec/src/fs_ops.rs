//! Filesystem helpers over `WorkspaceFs`: recursive copy, directory
//! listing, and streaming content hashing.
//!
//! The chunk-read failure diagnostic lives here with its caller,
//! so the key predicate has one owner. `FIELD_REASON` spells the
//! same `"reason"` wire field used by the remaining core
//! diagnostics; core builds read-file failure diagnostics only
//! through the re-exported constructor below.

use oxdock_diagnostics::{Diagnostic, DiagnosticResult};
use oxdock_fs::{EntryKind, GuardedPath, WorkspaceFs, to_forward_slashes};
use sha2::{Digest, Sha256};
use std::io::Read;

/// Structured `reason` field key for the read-file failure
/// diagnostic. Mirrors the core diagnostics spelling.
const FIELD_REASON: &str = "reason";

pub const KEY_DSL_EVAL_READ_FILE_FAILED: &str = "dsl.eval.read_file_failed";

/// `READ` chunk-read failure. Takes the underlying I/O failure; the
/// static wording lives here so call sites pass no prose. Bare outer
/// context plus chained source.
pub fn eval_read_file_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    Diagnostic::new(
        KEY_DSL_EVAL_READ_FILE_FAILED,
        "failed to read from file".to_string(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new(std::io::Error::new(
        reason.kind(),
        reason.to_string(),
    )))
}

pub fn copy_entry(
    fs: &dyn WorkspaceFs,
    src: &GuardedPath,
    dst: &GuardedPath,
) -> DiagnosticResult<()> {
    match fs.entry_kind(src)? {
        EntryKind::Dir => {
            fs.copy_dir_recursive(src, dst)?;
        }
        EntryKind::File => {
            fs.ensure_parent_dir(dst)?;
            fs.copy_file(src, dst)?;
        }
        // Following inspection resolves through links.
        EntryKind::Symlink => unreachable!("following entry_kind never reports symlinks"),
    }
    Ok(())
}

pub fn canonical_cwd(fs: &dyn WorkspaceFs, cwd: &GuardedPath) -> DiagnosticResult<String> {
    Ok(fs.canonicalize(cwd)?.display().to_string())
}

pub fn describe_dir(
    fs: &dyn WorkspaceFs,
    root: &GuardedPath,
    max_depth: usize,
    max_entries: usize,
) -> String {
    fn helper(
        fs: &dyn WorkspaceFs,
        guard_root: &GuardedPath,
        path: &GuardedPath,
        depth: usize,
        max_depth: usize,
        left: &mut usize,
        out: &mut String,
    ) {
        if *left == 0 {
            return;
        }
        let indent = "  ".repeat(depth);
        if depth > 0 {
            out.push_str(&format!(
                "{}{}\n",
                indent,
                path.as_path()
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ));
        }
        if depth >= max_depth {
            return;
        }
        let entries = match fs.read_dir_entries(path) {
            Ok(e) => e,
            Err(_) => return,
        };
        let mut names: Vec<_> = entries.into_iter().collect();
        names.sort_by_key(|a| a.file_name());
        for entry in names {
            if *left == 0 {
                return;
            }
            *left -= 1;
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };
            let p = entry.path();
            let guarded_child = match GuardedPath::new(guard_root.root(), &p) {
                Ok(child) => child,
                Err(_) => continue,
            };
            if file_type.is_dir() {
                helper(
                    fs,
                    guard_root,
                    &guarded_child,
                    depth + 1,
                    max_depth,
                    left,
                    out,
                );
            } else {
                out.push_str(&format!(
                    "{}  {}\n",
                    indent,
                    entry.file_name().to_string_lossy()
                ));
            }
        }
    }

    let mut out = String::new();
    let mut left = max_entries;
    helper(fs, root, root, 0, max_depth, &mut left, &mut out);
    out
}

pub fn hash_path(
    fs: &dyn WorkspaceFs,
    path: &GuardedPath,
    rel: &str,
    hasher: &mut Sha256,
) -> DiagnosticResult<()> {
    match fs.entry_kind(path)? {
        EntryKind::Dir => {
            hasher.update(b"D\0");
            hasher.update(rel.as_bytes());
            hasher.update(b"\0");
            let mut entries = fs.read_dir_entries(path)?;
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let name = entry.file_name().to_string_lossy().to_string();
                let child = path.join(&name)?;
                let child_rel = if rel.is_empty() {
                    name
                } else {
                    format!("{}/{}", rel, name)
                };
                let child_rel = to_forward_slashes(&child_rel);
                hash_path(fs, &child, &child_rel, hasher)?;
            }
        }
        EntryKind::File => {
            // Use streaming read instead of loading entire file into memory
            let mut reader = fs.open_read(path)?;
            if !rel.is_empty() {
                hasher.update(b"F\0");
                hasher.update(rel.as_bytes());
                hasher.update(b"\0");
            }
            let mut buf = [0u8; super::io::CHUNK_SIZE];
            loop {
                let n = reader
                    .read(&mut buf)
                    .map_err(|err| eval_read_file_failed(&err))?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
        }
        // Following inspection resolves through links.
        EntryKind::Symlink => unreachable!("following entry_kind never reports symlinks"),
    }
    Ok(())
}
