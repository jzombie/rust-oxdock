#[cfg(not(miri))]
use oxdock_diagnostics::Diagnostic;
use oxdock_diagnostics::DiagnosticResult;
#[cfg(not(miri))]
use std::fs;

use super::{AccessMode, FileLinkId, PathResolver, SymlinkTargetKind};
use crate::GuardedPath;
use crate::diagnostics as fs_diag;

#[allow(clippy::disallowed_types)]
use crate::UnguardedPath;

/// Transitional lift for bare `std::io` failures (B4l): `anyhow` is
/// only the transport into the single owner `from_anyhow`, with the
/// historic context string replayed natively via `with_contexts`.
/// Mirrors the `access.rs`/`copy.rs` helpers; confined here so the
/// eventual typed-ctor migration touches one place, not every call
/// site.
#[cfg(not(miri))]
fn lift_io_err(err: std::io::Error) -> Diagnostic {
    fs_diag::from_anyhow(anyhow::Error::from(err))
}

/// Context-carrying form of [`lift_io_err`]: the historic
/// `.with_context(|| ...)` string lands as one native frame.
#[cfg(not(miri))]
fn lift_io_ctx(err: std::io::Error, ctx: String) -> Diagnostic {
    lift_io_err(err).with_contexts(vec![ctx])
}

/// Refuse a final-component symlink at `path` without following it:/// a missing final is fine (fresh files have nothing planted), any
/// other `lstat` failure denies. Skipped under Miri, whose synthetic
/// state holds no links.
#[allow(clippy::disallowed_methods)]
fn refuse_final_symlink(path: &GuardedPath) -> DiagnosticResult<()> {
    #[cfg(miri)]
    {
        let _ = path;
        Ok(())
    }
    #[cfg(not(miri))]
    {
        match std::fs::symlink_metadata(path.as_path()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(lift_io_ctx(
                e,
                format!("lstat denied for {}", path.display()),
            )),
            Ok(meta) if meta.file_type().is_symlink() => Err(fs_diag::refuses_symlink_final(path)),
            Ok(_) => Ok(()),
        }
    }
}

// Guarded filesystem IO helpers (read/write/metadata etc.).
impl PathResolver {
    #[allow(clippy::disallowed_methods)]
    pub fn create_dir_all(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "create_dir_all denied for {}",
                    path.display()
                )])
            })?;
        self.backend.create_dir_all(self.effective_root(), &guarded)
    }

    #[allow(clippy::disallowed_methods)]
    pub fn read_dir_entries(&self, path: &GuardedPath) -> DiagnosticResult<Vec<super::DirEntry>> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Read)
            .or_else(|_| {
                self.check_access_with_root(&self.build_context, path.as_path(), AccessMode::Read)
            })
            .map_err(|diag| {
                diag.with_contexts(vec![format!("read_dir denied for {}", path.display())])
            })?;
        self.backend.read_dir_entries(&guarded)
    }

    #[allow(clippy::disallowed_methods)]
    pub fn read_file(&self, path: &GuardedPath) -> DiagnosticResult<Vec<u8>> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Read)
            .or_else(|_| {
                self.check_access_with_root(&self.build_context, path.as_path(), AccessMode::Read)
            })
            .map_err(|diag| {
                diag.with_contexts(vec![format!("read denied for {}", path.display())])
            })?;
        self.backend.read_file(&guarded)
    }

    #[allow(clippy::disallowed_methods)]
    pub fn open_read(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Read + Send>> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Read)
            .or_else(|_| {
                self.check_access_with_root(&self.build_context, path.as_path(), AccessMode::Read)
            })
            .map_err(|diag| {
                diag.with_contexts(vec![format!("open_read denied for {}", path.display())])
            })?;
        self.backend.open_read(&guarded)
    }

    #[allow(clippy::disallowed_methods)]
    pub fn open_write(
        &self,
        path: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("open_write denied for {}", path.display())])
            })?;
        self.backend.open_write(&guarded)
    }

    #[allow(clippy::disallowed_methods)]
    pub fn open_append(
        &self,
        path: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("open_append denied for {}", path.display())])
            })?;
        self.backend.open_append(&guarded)
    }

    /// Guard-checked link-refusing read open: containment of the
    /// current resolution first, then a no-follow `lstat` refusal of a
    /// visible final-component link, then an `O_NOFOLLOW` open of the
    /// raw path (Unix) whose descriptor path must stay under
    /// `expected_root`, so a link swapped in after the `lstat` fails
    /// instead of redirecting the IO.
    #[allow(clippy::disallowed_methods)]
    pub fn open_read_nofollow(
        &self,
        path: &GuardedPath,
        expected_root: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Read + Send>> {
        self.check_access(path.as_path(), AccessMode::Read)
            .or_else(|_| {
                self.check_access_with_root(&self.build_context, path.as_path(), AccessMode::Read)
            })
            .map_err(|diag| {
                diag.with_contexts(vec![format!("open_read denied for {}", path.display())])
            })?;
        refuse_final_symlink(path)?;
        self.backend.open_read_nofollow(path, expected_root)
    }

    /// Guard-checked link-refusing write open (same construction, plus
    /// best-effort rollback of the just-created file on mismatch).
    #[allow(clippy::disallowed_methods)]
    pub fn open_write_nofollow(
        &self,
        path: &GuardedPath,
        expected_root: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        self.check_access(path.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("open_write denied for {}", path.display())])
            })?;
        refuse_final_symlink(path)?;
        self.backend.open_write_nofollow(path, expected_root)
    }

    /// Refuse planted intermediate links under `base` along `rel`: a
    /// sanitized rel is pure descent, so walking `base` extended by
    /// each rel prefix stays in one path-normalization domain (no
    /// verbatim/short-name/slash drift between joined paths) and can
    /// never address anything above `base`. Every existing prefix is
    /// `lstat`ed without following; missing ones are fresh paths with
    /// nothing planted. Runs in every workspace mode, including
    /// `SYSTEM`, where guard containment is vacuous. Skipped under
    /// Miri: synthetic state holds no links.
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    pub fn refuse_link_ancestors(base: &GuardedPath, rel: &str) -> DiagnosticResult<()> {
        #[cfg(miri)]
        {
            let _ = (base, rel);
            Ok(())
        }
        #[cfg(not(miri))]
        {
            let mut current = base.as_path().to_path_buf();
            for part in rel.split('/') {
                // Defensive: the sanitizer removes these upstream, and
                // `..` must never walk above base.
                if part.is_empty() || part == "." {
                    continue;
                }
                if part == ".." {
                    return Err(fs_diag::refuses_parent_reference(base));
                }
                current.push(part);
                match std::fs::symlink_metadata(&current) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(lift_io_ctx(
                            e,
                            format!("lstat denied for {}", current.display()),
                        ));
                    }
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return Err(fs_diag::refuses_link_ancestor(&current));
                    }
                    Ok(_) => {}
                }
            }
            Ok(())
        }
    }

    #[cfg(not(miri))]
    #[allow(clippy::disallowed_methods)]
    pub fn read_to_string(&self, path: &GuardedPath) -> DiagnosticResult<String> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Read)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("read denied for {}", path.display())])
            })?;
        let s = fs::read_to_string(guarded.as_path())
            .map_err(lift_io_err)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("failed to read {}", guarded.display())])
            })?;
        Ok(s)
    }

    #[cfg(miri)]
    pub fn read_to_string(&self, path: &GuardedPath) -> DiagnosticResult<String> {
        let bytes = self.read_file(path)?;
        let s = String::from_utf8(bytes)
            .map_err(|e| fs_diag::from_anyhow(e.into()))
            .map_err(|diag| diag.with_contexts(vec![format!("{path} is not UTF-8")]))?;
        Ok(s)
    }

    #[allow(clippy::disallowed_methods)]
    pub fn write_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("write denied for {}", path.display())])
            })?;
        self.backend.write_file(&guarded, contents)
    }

    #[allow(clippy::disallowed_methods)]
    pub fn append_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("append denied for {}", path.display())])
            })?;
        self.backend.append_file(&guarded, contents)
    }

    pub fn ensure_parent_dir(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        if let Some(parent) = path.as_path().parent() {
            let parent_guard = self
                .check_access(parent, AccessMode::Write)
                .or_else(|_| {
                    self.check_access_with_root(&self.build_context, parent, AccessMode::Write)
                })
                .map_err(|diag| {
                    diag.with_contexts(vec![format!("parent {} escapes root", parent.display())])
                })?;
            self.backend
                .create_dir_all(self.effective_root(), &parent_guard)?;
        }
        Ok(())
    }

    #[allow(clippy::disallowed_methods)]
    pub fn canonicalize(&self, path: &GuardedPath) -> DiagnosticResult<GuardedPath> {
        let cand = self
            .check_access(path.as_path(), AccessMode::Read)
            .or_else(|_| {
                self.check_access_with_root(&self.build_context, path.as_path(), AccessMode::Read)
            })
            .map_err(|diag| {
                diag.with_contexts(vec![format!("canonicalize denied for {}", path.display())])
            })?;
        self.backend.canonicalize(cand)
    }

    #[allow(clippy::disallowed_methods)]
    pub fn metadata(&self, path: &GuardedPath) -> DiagnosticResult<std::fs::Metadata> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Read)
            .or_else(|_| {
                self.check_access_with_root(&self.build_context, path.as_path(), AccessMode::Read)
            })
            .map_err(|diag| {
                diag.with_contexts(vec![format!("metadata denied for {}", path.display())])
            })?;
        self.backend.metadata(&guarded)
    }

    /// Byte length plus real Unix mode bits for one archive member (see
    /// [`crate::WorkspaceFs::archive_member_stat`]). Guard checks mirror
    /// [`Self::metadata`]; the backend answers without a host `stat` where
    /// it cannot perform one.
    pub fn archive_member_stat(&self, path: &GuardedPath) -> DiagnosticResult<(u64, Option<u32>)> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Read)
            .or_else(|_| {
                self.check_access_with_root(&self.build_context, path.as_path(), AccessMode::Read)
            })
            .map_err(|diag| {
                diag.with_contexts(vec![format!("metadata denied for {}", path.display())])
            })?;
        self.backend.archive_member_stat(&guarded)
    }

    pub fn entry_kind(&self, path: &GuardedPath) -> DiagnosticResult<super::EntryKind> {
        self.backend.entry_kind(path)
    }

    /// No-follow variant of [`Self::entry_kind`]: reports symlinks as
    /// [`super::EntryKind::Symlink`] instead of resolving through them.
    pub fn entry_kind_no_follow(&self, path: &GuardedPath) -> DiagnosticResult<super::EntryKind> {
        self.backend.entry_kind_no_follow(path)
    }

    /// Lightweight existence check that avoids host `stat` calls under Miri.
    pub fn exists(&self, path: &GuardedPath) -> bool {
        self.backend.entry_kind(path).is_ok()
    }

    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    pub fn metadata_unguarded(&self, path: &UnguardedPath) -> DiagnosticResult<std::fs::Metadata> {
        #[cfg(not(miri))]
        {
            let meta = std::fs::metadata(path.as_path())
                .map_err(lift_io_err)
                .map_err(|diag| {
                    diag.with_contexts(vec![format!(
                        "failed to stat external {}",
                        path.as_path().display()
                    )])
                })?;
            Ok(meta)
        }
        #[cfg(miri)]
        {
            let _ = path;
            Err(fs_diag::metadata_unguarded_miri())
        }
    }
    #[cfg(not(miri))]
    #[allow(clippy::disallowed_methods)]
    pub fn set_permissions_mode_unix(&self, path: &GuardedPath, mode: u32) -> DiagnosticResult<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let guarded = self
                .check_access(path.as_path(), AccessMode::Write)
                .map_err(|diag| {
                    diag.with_contexts(vec![format!(
                        "set_permissions denied for {}",
                        path.display()
                    )])
                })?;
            fs::set_permissions(guarded.as_path(), fs::Permissions::from_mode(mode))
                .map_err(lift_io_err)
                .map_err(|diag| {
                    diag.with_contexts(vec![format!(
                        "failed to set permissions on {}",
                        guarded.display()
                    )])
                })?;
        }
        #[cfg(not(unix))]
        {
            // Parity probe: Unix stats the file through set_permissions
            // and fails on a missing path, so the no-op must stat too.
            // Only the bit is platform-specific; a ghost fails
            // everywhere with the same context.
            let guarded = self
                .check_access(path.as_path(), AccessMode::Write)
                .map_err(|diag| {
                    diag.with_contexts(vec![format!(
                        "set_permissions denied for {}",
                        path.display()
                    )])
                })?;
            std::fs::metadata(guarded.as_path())
                .map_err(lift_io_err)
                .map_err(|diag| {
                    diag.with_contexts(vec![format!(
                        "failed to set permissions on {}",
                        guarded.display()
                    )])
                })?;
            let _ = mode;
        }
        Ok(())
    }

    #[cfg(miri)]
    pub fn set_permissions_mode_unix(
        &self,
        _path: &GuardedPath,
        _mode: u32,
    ) -> DiagnosticResult<()> {
        Ok(())
    }

    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    pub fn open_file_unguarded(&self, path: &UnguardedPath) -> DiagnosticResult<std::fs::File> {
        #[cfg(not(miri))]
        {
            let f = fs::File::open(path.as_path())
                .map_err(lift_io_err)
                .map_err(|diag| {
                    diag.with_contexts(vec![format!("failed to open {}", path.as_path().display())])
                })?;
            Ok(f)
        }
        #[cfg(miri)]
        {
            let _ = path;
            Err(fs_diag::open_file_unguarded_miri())
        }
    }

    /// Remove a file after validating it is within allowed roots.
    #[allow(clippy::disallowed_methods)]
    pub fn remove_file(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("remove_file denied for {}", path.display())])
            })?;
        self.backend.remove_file(&guarded)
    }

    /// Remove a directory and its contents after validating it is within allowed roots.
    #[allow(clippy::disallowed_methods)]
    pub fn remove_dir_all(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "remove_dir_all denied for {}",
                    path.display()
                )])
            })?;
        self.backend.remove_dir_all(&guarded)
    }

    /// Remove an empty directory after validating it is within allowed
    /// roots. Fails when the directory holds entries, so `REMOVE` without
    /// `--recursive` never deletes a tree.
    #[allow(clippy::disallowed_methods)]
    pub fn remove_empty_dir(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "remove_empty_dir denied for {}",
                    path.display()
                )])
            })?;
        self.backend.remove_empty_dir(&guarded)
    }

    /// Remove the symlink at the lexical path when one stands there,
    /// deleting the link itself, never its target. Returns whether a link
    /// was removed; `false` means the caller falls through to ordinary
    /// file/dir handling. Canonical resolution routes through the final
    /// link, so the parent resolves while the file name joins lexically;
    /// the link is re-verified with `symlink_metadata` immediately before
    /// removal. Host only; the synthetic backends hold no symlinks and
    /// report `false`.
    pub fn remove_link_if_symlink(&self, cwd: &GuardedPath, rel: &str) -> DiagnosticResult<bool> {
        #[cfg(miri)]
        {
            let _ = (cwd, rel);
            Ok(false)
        }
        #[cfg(not(miri))]
        {
            self.remove_link_if_symlink_host(cwd, rel)
        }
    }

    #[cfg(not(miri))]
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    fn remove_link_if_symlink_host(&self, cwd: &GuardedPath, rel: &str) -> DiagnosticResult<bool> {
        use super::to_forward_slashes;
        use std::path::Path;
        let normalized = to_forward_slashes(rel);
        let rel_path = Path::new(&normalized);
        let Some(name) = rel_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
        else {
            return Err(fs_diag::remove_link_no_file_name(rel));
        };
        if name == "." || name == ".." {
            return Err(fs_diag::remove_link_no_file_name(rel));
        }
        let parent_str = rel_path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|p| !p.is_empty());
        let parent_guard = match parent_str {
            Some(parent) => self.resolve_write(cwd, &parent)?,
            None => self.resolve_write(cwd, ".")?,
        };
        let link_path = parent_guard.as_path().join(&name);
        if !link_path.starts_with(parent_guard.as_path()) {
            return Err(fs_diag::remove_link_escapes_root(rel));
        }
        let meta = match std::fs::symlink_metadata(&link_path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => {
                return Err(lift_io_ctx(e, format!("failed to stat {rel}")));
            }
        };
        if !meta.file_type().is_symlink() {
            return Ok(false);
        }
        #[cfg(windows)]
        {
            let is_dir_link = std::fs::metadata(&link_path)
                .map(|m| m.is_dir())
                .unwrap_or(false);
            if is_dir_link {
                std::fs::remove_dir(&link_path)
                    .map_err(lift_io_err)
                    .map_err(|diag| {
                        diag.with_contexts(vec![format!("failed to remove link {rel}")])
                    })?;
                return Ok(true);
            }
        }
        std::fs::remove_file(&link_path)
            .map_err(lift_io_err)
            .map_err(|diag| diag.with_contexts(vec![format!("failed to remove link {rel}")]))?;
        Ok(true)
    }

    /// Create a new spill file with read/write access (fails if it exists).
    /// Backs large stdout capture / pipe backlog under a guarded tempdir.
    /// Host only; Miri callers stay memory-only and never call this.
    #[cfg(not(miri))]
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    pub fn create_spill_file(&self, path: &GuardedPath) -> DiagnosticResult<SpillFile> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("spill create denied for {}", path.display())])
            })?;
        if let Some(parent) = guarded.as_path().parent() {
            std::fs::create_dir_all(parent)
                .map_err(lift_io_err)
                .map_err(|diag| {
                    diag.with_contexts(vec![format!("creating dir {}", parent.display())])
                })?;
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(guarded.as_path())
            .map_err(lift_io_err)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "failed to create spill {}",
                    guarded.display()
                )])
            })?;
        Ok(SpillFile { file })
    }

    /// Open an existing spill file with read/write access.
    #[cfg(not(miri))]
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    pub fn open_spill_file(&self, path: &GuardedPath) -> DiagnosticResult<SpillFile> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("spill open denied for {}", path.display())])
            })?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(guarded.as_path())
            .map_err(lift_io_err)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("failed to open spill {}", guarded.display())])
            })?;
        Ok(SpillFile { file })
    }

    /// Truncate a spill file to `len` bytes.
    #[cfg(not(miri))]
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    pub fn truncate_spill_file(&self, path: &GuardedPath, len: u64) -> DiagnosticResult<()> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "spill truncate denied for {}",
                    path.display()
                )])
            })?;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(guarded.as_path())
            .map_err(lift_io_err)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("failed to open spill {}", guarded.display())])
            })?;
        file.set_len(len).map_err(lift_io_err).map_err(|diag| {
            diag.with_contexts(vec![format!(
                "failed to truncate spill {}",
                guarded.display()
            )])
        })?;
        Ok(())
    }

    #[cfg(miri)]
    pub fn create_spill_file(&self, _path: &GuardedPath) -> DiagnosticResult<SpillFile> {
        Err(fs_diag::spill_files_miri())
    }

    #[cfg(miri)]
    pub fn open_spill_file(&self, _path: &GuardedPath) -> DiagnosticResult<SpillFile> {
        Err(fs_diag::spill_files_miri())
    }

    #[cfg(miri)]
    pub fn truncate_spill_file(&self, _path: &GuardedPath, _len: u64) -> DiagnosticResult<()> {
        Err(fs_diag::spill_files_miri())
    }

    /// Write a secret file with `0600` enforced at open time (never
    /// write-then-chmod): `create_new` plus `mode(0o600)` on Unix, so key
    /// bytes never land under default umask permissions. Fails when the
    /// file already exists; callers fall back to validating and reading
    /// the existing file. Host only; Miri callers bail.
    #[cfg(not(miri))]
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    pub fn write_private_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()> {
        let guarded = self
            .check_access(path.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("private write denied for {}", path.display())])
            })?;
        if let Some(parent) = guarded.as_path().parent() {
            std::fs::create_dir_all(parent)
                .map_err(lift_io_err)
                .map_err(|diag| {
                    diag.with_contexts(vec![format!("creating dir {}", parent.display())])
                })?;
        }
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options
            .open(guarded.as_path())
            .map_err(lift_io_err)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "failed to create private {}",
                    guarded.display()
                )])
            })?;
        std::io::Write::write_all(&mut file, contents)
            .map_err(lift_io_err)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "failed to write private {}",
                    guarded.display()
                )])
            })?;
        Ok(())
    }

    #[cfg(miri)]
    pub fn write_private_file(
        &self,
        _path: &GuardedPath,
        _contents: &[u8],
    ) -> DiagnosticResult<()> {
        Err(fs_diag::private_files_miri())
    }
}

/// Read/write/seek handle for a guarded spill file (host only).
/// Wraps `std::fs::File`; construction goes through `PathResolver`
/// so access checks apply. Under Miri this type exists but can never
/// be constructed (callers stay memory-only).
#[cfg(not(miri))]
#[allow(clippy::disallowed_types)]
pub struct SpillFile {
    file: std::fs::File,
}

#[cfg(not(miri))]
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
impl SpillFile {
    pub fn set_len(&self, len: u64) -> DiagnosticResult<()> {
        self.file
            .set_len(len)
            .map_err(lift_io_err)
            .map_err(|diag| {
                diag.with_contexts(vec!["failed to truncate spill file".to_string()])
            })?;
        Ok(())
    }
}

#[cfg(not(miri))]
#[allow(clippy::disallowed_types)]
impl std::io::Read for SpillFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.file.read(buf)
    }
}

#[cfg(not(miri))]
#[allow(clippy::disallowed_types)]
impl std::io::Write for SpillFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

#[cfg(not(miri))]
#[allow(clippy::disallowed_types)]
impl std::io::Seek for SpillFile {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.file.seek(pos)
    }
}

#[cfg(miri)]
pub struct SpillFile {
    _private: (),
}

impl PathResolver {
    #[cfg(not(miri))]
    #[allow(clippy::disallowed_methods)]
    pub fn symlink(&self, src: &GuardedPath, dst: &GuardedPath) -> DiagnosticResult<()> {
        let guarded_src = self.recheck_resolved_source(src).map_err(|diag| {
            diag.with_contexts(vec![format!("symlink source denied for {}", src.display())])
        })?;
        let guarded_dst = self
            .check_access(dst.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "symlink destination denied for {}",
                    dst.display()
                )])
            })?;

        if guarded_dst.as_path().exists() {
            return Err(fs_diag::symlink_dest_exists(&guarded_dst));
        }
        if guarded_src.as_path() == guarded_dst.as_path() {
            return Err(fs_diag::symlink_self_link(&guarded_src));
        }

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(guarded_src.as_path(), guarded_dst.as_path())
                .map_err(lift_io_err)
                .map_err(|diag| {
                    diag.with_contexts(vec![format!(
                        "failed to symlink {} -> {}",
                        guarded_src.display(),
                        guarded_dst.display()
                    )])
                })?;
            Ok(())
        }

        #[cfg(all(windows, not(unix)))]
        {
            use std::os::windows::fs::{symlink_dir, symlink_file};
            let meta = fs::metadata(guarded_src.as_path())
                .map_err(lift_io_err)
                .map_err(|diag| {
                    diag.with_contexts(vec![format!(
                        "failed to stat symlink source {}",
                        guarded_src.display()
                    )])
                })?;

            let try_link = if meta.is_dir() {
                symlink_dir(guarded_src.as_path(), guarded_dst.as_path())
            } else {
                symlink_file(guarded_src.as_path(), guarded_dst.as_path())
            };

            try_link.map_err(lift_io_err).map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "failed to symlink {} -> {}",
                    guarded_src.display(),
                    guarded_dst.display()
                )])
            })?;
            Ok(())
        }

        #[cfg(not(any(unix, windows)))]
        {
            return Err(fs_diag::symlink_unsupported_platform(
                &guarded_src,
                &guarded_dst,
            ));
        }
    }

    /// Symlink at `dst` carrying `target` verbatim (see the
    /// `WorkspaceFs::symlink_with_target` contract).
    #[cfg(not(miri))]
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    pub fn symlink_with_target(
        &self,
        target: &std::path::Path,
        kind: SymlinkTargetKind,
        dst: &GuardedPath,
    ) -> DiagnosticResult<()> {
        let _ = kind;
        let guarded_dst = self
            .check_access(dst.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "symlink destination denied for {}",
                    dst.display()
                )])
            })?;
        if std::fs::symlink_metadata(guarded_dst.as_path()).is_ok() {
            return Err(fs_diag::symlink_dest_exists(&guarded_dst));
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, guarded_dst.as_path())
                .map_err(lift_io_err)
                .map_err(|diag| {
                    diag.with_contexts(vec![format!(
                        "failed to symlink {} -> {}",
                        target.display(),
                        guarded_dst.display()
                    )])
                })?;
            Ok(())
        }
        #[cfg(all(windows, not(unix)))]
        {
            use std::os::windows::fs::{symlink_dir, symlink_file};
            // Kind is caller-resolved (post-pass target), so the
            // file/dir reparse point is correct by construction.
            // Unprivileged file symlinks (1314) fall back to a
            // hard link, which needs no privilege and shares the
            // inode; directory links surface the OS error.
            let context = format!(
                "failed to symlink {} -> {}",
                target.display(),
                guarded_dst.display()
            );
            // Link text with forward slashes (`../real.txt` from an
            // archive) creates but cannot be opened on Windows
            // (ERROR_INVALID_NAME, os 123): re-spell the target with
            // native separators, components unchanged.
            let native_target: std::path::PathBuf = target.components().collect();
            let attempt = match kind {
                SymlinkTargetKind::Dir => symlink_dir(&native_target, guarded_dst.as_path()),
                SymlinkTargetKind::File => symlink_file(&native_target, guarded_dst.as_path()),
            };
            match attempt {
                Ok(()) => Ok(()),
                Err(err)
                    if matches!(kind, SymlinkTargetKind::File)
                        && err.raw_os_error() == Some(1314) =>
                {
                    // The fallback dereferences `target` as a real
                    // path (unlike storing it as link text), so it
                    // must re-validate containment: resolve the
                    // candidate through the guard and require a
                    // regular in-root file before linking.
                    let Some(candidate) = guarded_dst
                        .as_path()
                        .parent()
                        .map(|p| p.join(&native_target))
                    else {
                        return Err(lift_io_err(err).with_contexts(vec![context]));
                    };
                    let guarded_src = self
                        .check_access(&candidate, AccessMode::Read)
                        .map_err(|diag| {
                            diag.with_contexts(vec![format!(
                                "symlink fallback source denied for {}",
                                candidate.display()
                            )])
                        })
                        .map_err(|diag| diag.with_contexts(vec![context.clone()]))?;
                    let meta = std::fs::metadata(guarded_src.as_path())
                        .map_err(|e| lift_io_err(e).with_contexts(vec![context.clone()]))?;
                    if !meta.is_file() {
                        return Err(lift_io_err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!(
                                "symlink fallback source is not a regular file: {}",
                                guarded_src.display()
                            ),
                        ))
                        .with_contexts(vec![context]));
                    }
                    std::fs::hard_link(guarded_src.as_path(), guarded_dst.as_path())
                        .map_err(|e| lift_io_err(e).with_contexts(vec![context]))
                }
                Err(err) => Err(lift_io_err(err).with_contexts(vec![context])),
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(lift_io_err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "symlink creation unsupported on this platform",
            )))
        }
    }

    /// Hard-link `src` to `dst` (see the `WorkspaceFs::hard_link`
    /// contract).
    #[cfg(not(miri))]
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    pub fn hard_link(&self, src: &GuardedPath, dst: &GuardedPath) -> DiagnosticResult<()> {
        let guarded_src = self.recheck_resolved_source(src).map_err(|diag| {
            diag.with_contexts(vec![format!(
                "hard link source denied for {}",
                src.display()
            )])
        })?;
        let guarded_dst = self
            .check_access(dst.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "hard link destination denied for {}",
                    dst.display()
                )])
            })?;
        if std::fs::symlink_metadata(guarded_dst.as_path()).is_ok() {
            return Err(fs_diag::symlink_dest_exists(&guarded_dst));
        }
        let meta = std::fs::symlink_metadata(guarded_src.as_path()).map_err(lift_io_err)?;
        if !meta.is_file() {
            return Err(lift_io_err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "hard link source is not a regular file: {}",
                    guarded_src.display()
                ),
            )));
        }
        std::fs::hard_link(guarded_src.as_path(), guarded_dst.as_path())
            .map_err(lift_io_err)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "failed to hard link {} -> {}",
                    guarded_src.display(),
                    guarded_dst.display()
                )])
            })
    }

    /// Read the target text of the symlink named by `leaf` in
    /// `parent` (no-follow): only the parent is access-checked
    /// (and resolved); the leaf is joined without canonicalizing
    /// it, so the link itself is inspected, not its target.
    #[cfg(not(miri))]
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    pub fn read_link(
        &self,
        parent: &GuardedPath,
        leaf: &str,
    ) -> DiagnosticResult<std::path::PathBuf> {
        if leaf.is_empty()
            || leaf.contains('/')
            || leaf.contains('\\')
            || leaf == "."
            || leaf == ".."
        {
            return Err(lift_io_err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("read link leaf must be one path component: {leaf:?}"),
            )));
        }
        let guarded_parent = self
            .check_access(parent.as_path(), AccessMode::Read)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("read link denied for {}", parent.display())])
            })?;
        let raw = guarded_parent.as_path().join(leaf);
        let meta = std::fs::symlink_metadata(&raw).map_err(lift_io_err)?;
        if !meta.file_type().is_symlink() {
            return Err(lift_io_err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("not a symlink: {}", raw.display()),
            )));
        }
        std::fs::read_link(&raw).map_err(lift_io_err)
    }

    /// Link identity of the regular file at `path` when multiply
    /// linked (see the `WorkspaceFs::file_link_id` contract).
    #[cfg(not(miri))]
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    pub fn file_link_id(&self, path: &GuardedPath) -> DiagnosticResult<Option<FileLinkId>> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = std::fs::metadata(path.as_path()).map_err(lift_io_err)?;
            Ok(if meta.nlink() > 1 {
                Some(FileLinkId {
                    volume: meta.dev(),
                    file_id: meta.ino() as u128,
                })
            } else {
                None
            })
        }
        #[cfg(windows)]
        {
            // By-handle info via windows-sys (std's by-handle
            // metadata APIs are unstable): metadata-only open (no
            // access requested, full sharing so concurrent handles
            // never trip sharing violations), read volume + file
            // index + link count, close.
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
            use windows_sys::Win32::Storage::FileSystem::{
                BY_HANDLE_FILE_INFORMATION, CreateFileW, GetFileInformationByHandle,
            };
            let wide: Vec<u16> = path
                .as_path()
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    0,
                    0x0000_0001 | 0x0000_0002 | 0x0000_0004,
                    std::ptr::null(),
                    3,
                    0x0200_0000,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(lift_io_err(std::io::Error::last_os_error()));
            }
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
            let os_err = std::io::Error::last_os_error();
            unsafe {
                CloseHandle(handle);
            };
            if ok == 0 {
                return Err(lift_io_err(os_err));
            }
            Ok(if info.nNumberOfLinks > 1 {
                Some(FileLinkId {
                    volume: u64::from(info.dwVolumeSerialNumber),
                    file_id: (u128::from(info.nFileIndexHigh) << 32)
                        | u128::from(info.nFileIndexLow),
                })
            } else {
                None
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Ok(None)
        }
    }

    #[cfg(miri)]
    pub fn symlink(&self, src: &GuardedPath, dst: &GuardedPath) -> DiagnosticResult<()> {
        let guarded_src = self.recheck_resolved_source(src).map_err(|diag| {
            diag.with_contexts(vec![format!("symlink source denied for {}", src.display())])
        })?;
        let guarded_dst = self
            .check_access_with_root(self.effective_root(), dst.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "symlink destination denied for {}",
                    dst.display()
                )])
            })?;

        if self.entry_kind(&guarded_dst).is_ok() {
            return Err(fs_diag::symlink_dest_exists(&guarded_dst));
        }

        let _ = self.entry_kind(&guarded_src)?;
        self.backend.symlink_record(&guarded_src, &guarded_dst)
    }

    #[cfg(miri)]
    #[allow(clippy::disallowed_types)]
    pub fn symlink_with_target(
        &self,
        target: &std::path::Path,
        _kind: SymlinkTargetKind,
        dst: &GuardedPath,
    ) -> DiagnosticResult<()> {
        let guarded_dst = self
            .check_access_with_root(self.effective_root(), dst.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "symlink destination denied for {}",
                    dst.display()
                )])
            })?;
        if self.entry_kind(&guarded_dst).is_ok() {
            return Err(fs_diag::symlink_dest_exists(&guarded_dst));
        }
        self.backend
            .symlink_with_target(&guarded_dst, &target.to_string_lossy().replace('\\', "/"))
    }

    #[cfg(miri)]
    pub fn hard_link(&self, src: &GuardedPath, dst: &GuardedPath) -> DiagnosticResult<()> {
        let guarded_src = self.recheck_resolved_source(src).map_err(|diag| {
            diag.with_contexts(vec![format!(
                "hard link source denied for {}",
                src.display()
            )])
        })?;
        let guarded_dst = self
            .check_access_with_root(self.effective_root(), dst.as_path(), AccessMode::Write)
            .map_err(|diag| {
                diag.with_contexts(vec![format!(
                    "hard link destination denied for {}",
                    dst.display()
                )])
            })?;
        self.backend.hard_link(&guarded_src, &guarded_dst)
    }

    #[cfg(miri)]
    #[allow(clippy::disallowed_types)]
    pub fn read_link(
        &self,
        parent: &GuardedPath,
        leaf: &str,
    ) -> DiagnosticResult<std::path::PathBuf> {
        let guarded_parent = self
            .check_access_with_root(self.effective_root(), parent.as_path(), AccessMode::Read)
            .map_err(|diag| {
                diag.with_contexts(vec![format!("read link denied for {}", parent.display())])
            })?;
        self.backend.read_link(&guarded_parent, leaf)
    }

    #[cfg(miri)]
    pub fn file_link_id(&self, path: &GuardedPath) -> DiagnosticResult<Option<FileLinkId>> {
        self.backend.file_link_id(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace_fs::GuardedPath;

    #[cfg_attr(
        miri,
        ignore = "exercises host std::fs open calls; blocked under Miri isolation"
    )]
    #[test]
    fn resolver_read_write_and_cleanup_file() {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        let resolver = PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver");

        let file = root.join("dir/nested.txt").expect("join");
        resolver.ensure_parent_dir(&file).expect("ensure parent");
        resolver.write_file(&file, b"hello").expect("write");
        resolver
            .set_permissions_mode_unix(&file, 0o644)
            .expect("chmod");

        let contents = resolver.read_to_string(&file).expect("read_to_string");
        assert_eq!(contents, "hello");

        let canonical = resolver.canonicalize(&file).expect("canonicalize");
        assert_eq!(canonical.as_path(), file.as_path());

        let entries = resolver
            .read_dir_entries(&root.join("dir").expect("dir"))
            .expect("read_dir_entries");
        assert!(!entries.is_empty());

        let meta = resolver.metadata(&file).expect("metadata");
        assert!(meta.is_file());

        #[allow(clippy::disallowed_types)]
        {
            let unguarded = UnguardedPath::external(file.to_path_buf());
            let _ = resolver.open_file_unguarded(&unguarded).expect("open");
            let _ = resolver.metadata_unguarded(&unguarded).expect("stat");
        }

        resolver.remove_file(&file).expect("remove file");
        assert!(!resolver.exists(&file));
        resolver
            .remove_dir_all(&root.join("dir").expect("dir"))
            .expect("remove dir");
    }

    fn symlink_capable_root() -> Option<(GuardedPath, PathResolver)> {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        if !oxdock_sys_test_utils::can_create_symlinks(root.as_path()) {
            eprintln!("skipping: symlink creation unavailable on this host");
            return None;
        }
        let resolver = PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver");
        Some((root, resolver))
    }

    #[cfg_attr(miri, ignore = "exercises real symlinks; blocked under Miri isolation")]
    #[test]
    fn symlink_rejects_existing_destination() {
        let Some((root, resolver)) = symlink_capable_root() else {
            return;
        };

        let src = root.join("src.txt").expect("src");
        resolver.write_file(&src, b"body").expect("write src");
        let dst = root.join("dst.txt").expect("dst");
        resolver.write_file(&dst, b"existing").expect("write dst");

        let err = resolver.symlink(&src, &dst).expect_err("must bail");
        assert!(
            err.to_string().contains("already exists"),
            "unexpected error: {err}"
        );
    }

    #[cfg_attr(miri, ignore = "exercises real symlinks; blocked under Miri isolation")]
    #[test]
    fn symlink_rejects_self_destination() {
        let Some((root, resolver)) = symlink_capable_root() else {
            return;
        };

        // The destination must not exist so we reach the identity check
        // rather than tripping the earlier "already exists" gate.
        let ghost = root.join("ghost-self.txt").expect("self");

        let err = resolver.symlink(&ghost, &ghost).expect_err("must bail");
        assert!(
            err.to_string().contains("destination itself"),
            "unexpected error: {err}"
        );
    }

    #[cfg_attr(miri, ignore = "exercises real symlinks; blocked under Miri isolation")]
    #[test]
    fn symlink_creates_readable_link_within_workspace() {
        let Some((root, resolver)) = symlink_capable_root() else {
            return;
        };

        let src = root.join("real.txt").expect("src");
        resolver
            .write_file(&src, b"through-link")
            .expect("write src");
        let link = root.join("alias.txt").expect("link dst");

        resolver.symlink(&src, &link).expect("symlink");

        let contents = resolver.read_to_string(&link).expect("read through link");
        assert_eq!(contents, "through-link");
    }
}
