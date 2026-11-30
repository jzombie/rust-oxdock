#[cfg(not(miri))]
use oxdock_diagnostics::Diagnostic;
use oxdock_diagnostics::DiagnosticResult;

#[cfg(not(miri))]
#[allow(clippy::disallowed_types)]
use std::ffi::OsString;
#[allow(clippy::disallowed_types)]
use std::path::Path;
#[cfg(miri)]
#[cfg_attr(miri, allow(clippy::disallowed_types, clippy::disallowed_methods))]
use std::path::PathBuf;
#[cfg(not(miri))]
#[allow(clippy::disallowed_types)]
use std::path::PathBuf;

use super::{AccessMode, GuardedPath, PathResolver};
use crate::diagnostics as fs_diag;

/// Transitional lift for bare `std::io` failures (B4e): `anyhow` is
/// only the transport into the single owner `from_anyhow`, with the
/// historic context string replayed natively via `with_contexts`.
/// Mirrors the `backend.rs`/`copy.rs` helpers; confined here so the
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

/// Ensure `candidate` stays within `root`, even if parts of the path do not yet exist.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub(crate) fn guard_path(
    root: &Path,
    candidate: &Path,
    mode: AccessMode,
) -> DiagnosticResult<std::path::PathBuf> {
    #[cfg(miri)]
    {
        guard_path_miri(root, candidate, mode)
    }

    #[cfg(not(miri))]
    {
        if !root.exists() {
            std::fs::create_dir_all(root)
                .map_err(|e| lift_io_ctx(e, format!("failed to create root {}", root.display())))?;
        }
        let root_abs = std::fs::canonicalize(root).map_err(|e| {
            lift_io_ctx(e, format!("failed to canonicalize root {}", root.display()))
        })?;

        let cand_abs = normalize_candidate(&root_abs, candidate)?;
        if !cand_abs.starts_with(&root_abs) {
            return Err(fs_diag::guard_access_escapes(
                mode.name(),
                &cand_abs,
                &root_abs,
            ));
        }

        Ok(cand_abs)
    }
}

#[cfg(not(miri))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn normalize_candidate(root_abs: &Path, candidate: &Path) -> DiagnosticResult<PathBuf> {
    if let Ok(cand_abs) = std::fs::canonicalize(candidate) {
        return Ok(cand_abs);
    }

    let mut ancestor = candidate;
    while !ancestor.exists() {
        if let Some(parent) = ancestor.parent() {
            ancestor = parent;
        } else {
            ancestor = root_abs;
            break;
        }
    }

    let ancestor_abs = std::fs::canonicalize(ancestor).map_err(|e| {
        lift_io_ctx(
            e,
            format!("failed to canonicalize ancestor {}", ancestor.display()),
        )
    })?;

    let mut rem_components: Vec<OsString> = Vec::new();
    {
        let mut skip = ancestor.components();
        let mut full = candidate.components();
        loop {
            match (skip.next(), full.next()) {
                (Some(s), Some(f)) if s == f => continue,
                (_opt_s, opt_f) => {
                    if let Some(f) = opt_f {
                        rem_components.push(f.as_os_str().to_os_string());
                        for comp in full {
                            rem_components.push(comp.as_os_str().to_os_string());
                        }
                    }
                    break;
                }
            }
        }
    }

    let mut cand_abs = ancestor_abs.clone();
    for c in rem_components.iter() {
        let s = std::ffi::OsStr::new(&c);
        if s == "." {
            continue;
        }
        if s == ".." {
            cand_abs = cand_abs
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or(cand_abs);
            continue;
        }
        cand_abs.push(s);
    }

    Ok(cand_abs)
}

#[cfg(miri)]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn guard_path_miri(root: &Path, candidate: &Path, mode: AccessMode) -> DiagnosticResult<PathBuf> {
    // Avoid host filesystem syscalls under Miri by normalizing paths purely in memory.
    let root_abs = if root.is_absolute() {
        normalize_no_fs(root)
    } else {
        normalize_no_fs(&Path::new("/miri").join(root))
    };

    let candidate_abs = if candidate.is_absolute() {
        normalize_no_fs(candidate)
    } else {
        normalize_no_fs(&root_abs.join(candidate))
    };

    if !candidate_abs.starts_with(&root_abs) {
        return Err(fs_diag::guard_access_escapes(
            mode.name(),
            &candidate_abs,
            &root_abs,
        ));
    }

    Ok(candidate_abs)
}

#[cfg(miri)]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn normalize_no_fs(path: &Path) -> PathBuf {
    let mut parts: Vec<PathBuf> = Vec::new();
    let is_abs = path.is_absolute();

    for comp in path.components() {
        match comp {
            std::path::Component::RootDir => parts.clear(),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if let Some(last) = parts.last()
                    && !last.as_os_str().is_empty()
                {
                    parts.pop();
                }
            }
            std::path::Component::Normal(seg) => parts.push(seg.into()),
            std::path::Component::Prefix(p) => parts.push(PathBuf::from(p.as_os_str())),
        }
    }

    let mut out = if is_abs {
        PathBuf::from("/")
    } else {
        PathBuf::new()
    };
    for seg in parts {
        out.push(seg);
    }
    out
}

// Guard and canonicalize paths under the configured roots.
impl PathResolver {
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub(crate) fn check_access_with_root(
        &self,
        root: &GuardedPath,
        candidate: &Path,
        mode: AccessMode,
    ) -> DiagnosticResult<GuardedPath> {
        match guard_path(root.as_path(), candidate, mode) {
            Ok(guarded) => {
                #[cfg(miri)]
                {
                    Ok(GuardedPath::from_guarded_parts(
                        root.root().to_path_buf(),
                        guarded,
                    ))
                }

                #[cfg(not(miri))]
                {
                    Ok(GuardedPath::from_guarded_parts(root.to_path_buf(), guarded))
                }
            }
            Err(primary) => {
                #[cfg(not(miri))]
                {
                    if root.as_path() == self.effective_root().as_path()
                        && let Some(workspace_root) = &self.workspace_root
                        && let Ok(root_abs) = std::fs::canonicalize(root.as_path())
                        && let Ok(canon) = normalize_candidate(&root_abs, candidate)
                        && canon.starts_with(workspace_root.as_path())
                    {
                        return Ok(GuardedPath::from_guarded_parts(
                            root.to_path_buf(),
                            candidate.to_path_buf(),
                        ));
                    }
                }
                Err(primary)
            }
        }
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub(crate) fn check_access(
        &self,
        candidate: &Path,
        mode: AccessMode,
    ) -> DiagnosticResult<GuardedPath> {
        // Fail closed (issue #131): the never-created virtual anchor must not
        // reach `guard_path` (which would create it). Snapshot-targeted
        // callers materialize through the resolve choke points first, so an
        // anchor-rooted candidate arriving here while still pending bypassed
        // them. Bail instead of creating.
        if self.is_snapshot_pending() && candidate.starts_with(self.anchor_path()) {
            return Err(fs_diag::guard_snapshot_not_materialized(candidate));
        }
        // SYSTEM bypass: anchor each result at its own filesystem anchor
        // (drive root, UNC share, or `/`) instead of the single
        // build-context drive, so every drive and share resolves. Upward
        // escape past an anchor is impossible by construction, and a
        // missing drive fails closed when the anchor will not create.
        // Relative candidates keep the effective-root chain below.
        if self.is_system() && candidate.is_absolute() {
            let anchor = super::cache::system_anchor(candidate);
            let anchored = GuardedPath::from_guarded_parts(anchor.clone(), anchor);
            return self.check_access_with_root(&anchored, candidate, mode);
        }
        self.check_access_with_root(self.effective_root(), candidate, mode)
    }
}

#[cfg(test)]
mod security_tests {
    use crate::GuardedPath;
    use crate::workspace_fs::PathResolver;

    /// An adversarial symlink inside the root pointing OUTSIDE must never
    /// yield a guarded path: canonicalization resolves the link and the
    /// containment check rejects the resolved location.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg(not(miri))]
    #[test]
    fn guard_rejects_symlink_escaping_root() {
        let inside = GuardedPath::tempdir().expect("inside root");
        let outside = GuardedPath::tempdir().expect("outside target");
        let root = inside.as_guarded_path().clone();

        if !oxdock_sys_test_utils::can_create_symlinks(root.as_path()) {
            eprintln!("skipping: symlink creation unavailable on this host");
            return;
        }

        let escape_target = outside
            .as_guarded_path()
            .join("secret.txt")
            .expect("target");
        std::fs::write(escape_target.as_path(), b"leak").expect("outside file");

        let link = root.join("door").expect("link path");
        {
            #[cfg(unix)]
            std::os::unix::fs::symlink(escape_target.as_path(), link.as_path())
                .expect("create symlink");
            #[cfg(windows)]
            std::os::windows::fs::symlink_file(escape_target.as_path(), link.as_path())
                .expect("create symlink");
        }

        // Direct guard construction.
        let direct = GuardedPath::new(root.as_path(), link.as_path());
        assert!(direct.is_err(), "symlink to outside root must be rejected");

        // And through a resolver read.
        let resolver = PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver");
        assert!(
            resolver.read_file(&link).is_err(),
            "reading through an escaping symlink must be rejected"
        );
    }

    /// `..` traversal matrix: mid-path escapes are rejected, `..` that lands
    /// back on the root itself is allowed, and climbing above the filesystem
    /// root cannot smuggle a candidate past containment.
    #[test]
    fn traversal_matrix_is_clamped_to_root() {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        let resolver = PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver");

        assert!(
            resolver
                .resolve_read(&root, "sub/../../escape.txt")
                .is_err(),
            "mid-path traversal must be rejected"
        );
        assert!(
            resolver.resolve_read(&root, "../../../escape.txt").is_err(),
            "above-root traversal must be rejected"
        );

        let back_to_root = resolver.resolve_read(&root, "sub/..").expect("clamped");
        assert_eq!(back_to_root.as_path(), root.as_path());

        let dotform = resolver
            .resolve_read(&root, "./sub/./file.txt")
            .expect("dot components allowed");
        assert!(dotform.as_path().starts_with(root.as_path()));
        assert!(dotform.as_path().ends_with("sub/file.txt"));
    }

    /// Drive mapping reclaimed on drop, so a failing assert cannot leak
    /// a virtual drive into the developer session.
    #[cfg(windows)]
    struct SubstGuard(String);

    #[cfg(windows)]
    impl Drop for SubstGuard {
        #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
        fn drop(&mut self) {
            let _ = std::process::Command::new("cmd")
                .args(["/C", "subst", &self.0, "/d"])
                .status();
        }
    }

    /// SYSTEM full access must not depend on drive coincidence: a second
    /// drive letter mapped at a tempdir (no hardware needed) receives
    /// writes under `WORKSPACE SYSTEM` exactly like the build drive
    /// does. Fails while containment compares against the single
    /// build-context drive instead of each result's own anchor.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg(windows)]
    #[test]
    fn system_reaches_other_drives() {
        use std::process::Command;
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        // Claim a free letter; subst maps it at the tempdir.
        let candidates = ["Z:", "Y:", "X:", "W:", "V:", "U:", "T:", "S:"];
        let mut guard = None;
        for candidate in candidates {
            let status = Command::new("cmd")
                .args(["/C", "subst", candidate])
                .arg(root.as_path())
                .status()
                .expect("spawn subst");
            if status.success() {
                guard = Some(SubstGuard(candidate.to_string()));
                break;
            }
        }
        let guard = guard.expect("a free drive letter for subst test");
        let drive = std::path::PathBuf::from(&guard.0);
        let target = GuardedPath::from_guarded_parts(drive.clone(), drive.join("out.txt"));
        let mut resolver = PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver");
        resolver.switch_to_system();
        resolver
            .write_file(&target, b"fleet")
            .expect("SYSTEM writes must reach drives other than the build context drive");
        let back = resolver.read_file(&target).expect("read back");
        assert_eq!(back, b"fleet");
        // `guard` drops here and runs `subst /d` on every outcome.
    }
}
