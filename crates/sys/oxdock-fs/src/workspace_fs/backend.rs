use oxdock_diagnostics::{Diagnostic, DiagnosticResult};
use std::fs;

use super::{DirEntry, GuardedPath};
use crate::diagnostics as fs_diag;

/// Transitional lift for bare `std::io` failures (B4c): `anyhow` is
/// only the transport into the single owner `from_anyhow`, with the
/// historic context string replayed natively via `with_contexts`.
/// Confined here so the eventual typed-ctor migration touches one
/// place, not every call site.
fn lift_io_err(err: std::io::Error) -> Diagnostic {
    fs_diag::from_anyhow(anyhow::Error::from(err))
}

/// Context-carrying form of [`lift_io_err`]: the historic
/// `.with_context(|| ...)` string lands as one native frame.
fn lift_io_ctx(err: std::io::Error, ctx: String) -> Diagnostic {
    lift_io_err(err).with_contexts(vec![ctx])
}

/// Private trait describing the backend IO interface. Kept private to avoid
/// expanding the public API surface; used to ensure host/miri implementations
/// remain in sync.
trait BackendImpl: Send + Sync {
    fn create_dir_all(&self, root: &GuardedPath, path: &GuardedPath) -> DiagnosticResult<()>;
    fn read_dir_entries(&self, path: &GuardedPath) -> DiagnosticResult<Vec<DirEntry>>;
    fn read_file(&self, path: &GuardedPath) -> DiagnosticResult<Vec<u8>>;
    fn write_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()>;
    fn append_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()>;
    fn open_read(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Read + Send>>;
    fn open_write(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Write + Send>>;
    fn open_append(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Write + Send>>;
    /// Link-refusing opens for TOCTOU-exposed paths: a final-component
    /// symlink fails instead of redirecting the IO. Archive pack/unpack
    /// use these after their listing probes so a planted link cannot
    /// redirect bytes mid-run.
    fn open_read_nofollow(
        &self,
        path: &GuardedPath,
        expected_root: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Read + Send>>;
    fn open_write_nofollow(
        &self,
        path: &GuardedPath,
        expected_root: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Write + Send>>;
    fn canonicalize(&self, path: GuardedPath) -> DiagnosticResult<GuardedPath>;
    fn metadata(&self, path: &GuardedPath) -> DiagnosticResult<std::fs::Metadata>;
    /// Byte length plus real Unix mode bits for one archive member, for
    /// callers that cannot use a host `stat`. The default implementation
    /// stats the host path, preserving exact native behavior; backends
    /// without a host filesystem override it from their own state
    /// (exact lengths, `None` mode so callers fall back to conventional
    /// defaults).
    fn archive_member_stat(&self, path: &GuardedPath) -> DiagnosticResult<(u64, Option<u32>)> {
        let meta = self.metadata(path)?;
        let len = meta.len();
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            Some(meta.permissions().mode() & 0o7777)
        };
        #[cfg(not(unix))]
        let mode: Option<u32> = None;
        Ok((len, mode))
    }
    fn entry_kind(&self, path: &GuardedPath) -> DiagnosticResult<super::EntryKind>;
    fn entry_kind_no_follow(&self, path: &GuardedPath) -> DiagnosticResult<super::EntryKind>;
    fn resolve_workdir(&self, resolved: GuardedPath) -> DiagnosticResult<GuardedPath>;
    fn resolve_copy_source(&self, guarded: GuardedPath) -> DiagnosticResult<GuardedPath>;
    fn remove_file(&self, path: &GuardedPath) -> DiagnosticResult<()>;
    fn remove_dir_all(&self, path: &GuardedPath) -> DiagnosticResult<()>;
    fn remove_empty_dir(&self, path: &GuardedPath) -> DiagnosticResult<()>;
}

// Host implementation (used when not under Miri)
#[cfg(not(miri))]
#[derive(Clone, Copy)]
pub(in crate::workspace_fs) struct HostBackend;

/// Win32 `FILE_FLAG_OPEN_REPARSE_POINT` for
/// `OpenOptionsExt::custom_flags`: open the link itself so subsequent
/// IO fails instead of following. Stable API constant, spelled out to
/// avoid a dependency for one flag.
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// True path of an open file descriptor: Linux reads its `/proc`
/// self-link, macOS asks `fcntl(F_GETPATH)`. The descriptor is
/// pinned, so later swaps cannot redirect its IO: checking this path
/// closes the validation-to-open race on that side completely.
#[cfg(target_os = "linux")]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
#[cfg_attr(miri, allow(dead_code))]
fn fd_path(file: &fs::File) -> DiagnosticResult<std::path::PathBuf> {
    use std::os::unix::io::AsRawFd;
    let link = format!("/proc/self/fd/{}", file.as_raw_fd());
    std::fs::read_link(&link).map_err(|e| fs_diag::fd_path_failed(&e))
}

/// True path of an open file descriptor via `fcntl(F_GETPATH)`.
#[cfg(target_os = "macos")]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
#[cfg_attr(miri, allow(dead_code))]
fn fd_path(file: &fs::File) -> DiagnosticResult<std::path::PathBuf> {
    use std::os::unix::io::AsRawFd;
    let mut buf = vec![0 as libc::c_char; libc::MAXPATHLEN as usize];
    // fcntl on a live descriptor with a caller-owned buffer: no
    // aliasing, returns -1 with errno on failure.
    let ret = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) };
    if ret == -1 {
        return Err(fs_diag::fd_path_failed(&std::io::Error::last_os_error()));
    }
    let path = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    Ok(std::path::PathBuf::from(path))
}

/// True path of an open file handle via `GetFinalPathNameByHandleW`,
/// returned verbatim (extended-length form, uppercase drive). No
/// normalization: `std::fs::canonicalize`, which produced the expected
/// root, uses the same API with the same flags, so both sides already
/// agree on case and prefixes for the same file.
#[cfg(windows)]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
#[cfg_attr(miri, allow(dead_code))]
fn fd_path(file: &fs::File) -> DiagnosticResult<std::path::PathBuf> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
    };

    let handle = file.as_raw_handle();
    let mut buf = vec![0u16; 1024];
    let mut len = unsafe {
        GetFinalPathNameByHandleW(
            handle as _,
            buf.as_mut_ptr(),
            buf.len() as u32,
            FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
        )
    };
    if len as usize >= buf.len() {
        buf.resize(len as usize + 1, 0);
        len = unsafe {
            GetFinalPathNameByHandleW(
                handle as _,
                buf.as_mut_ptr(),
                buf.len() as u32,
                FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
            )
        };
    }
    if len == 0 {
        return Err(fs_diag::fd_path_failed(&std::io::Error::last_os_error()));
    }
    Ok(std::path::PathBuf::from(String::from_utf16_lossy(
        &buf[..len as usize],
    )))
}

/// Verify an opened file still lives under its expected tree, using
/// the descriptor's own path. The expected root is canonicalized
/// through the same API first: guard roots arrive in mixed forms
/// (verbatim canonical under confinement, lexical under `SYSTEM`),
/// while descriptor paths are always fully resolved, so comparing
/// without converging the domain false-rejects legitimate opens.
/// Linux, macOS, and Windows: other hosts keep the `lstat` +
/// open-flag layers, which close pre-planting but leave a swap-race
/// microsecond.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
#[cfg_attr(miri, allow(dead_code))]
fn verify_fd_within(
    file: &fs::File,
    expected_root: &GuardedPath,
    path: &GuardedPath,
) -> DiagnosticResult<()> {
    let actual = fd_path(file)?;
    let root = std::fs::canonicalize(expected_root.as_path()).map_err(|e| {
        lift_io_ctx(
            e,
            format!(
                "failed to canonicalize expected tree {}",
                expected_root.display()
            ),
        )
    })?;
    if cmp_form(&actual).starts_with(cmp_form(&root)) {
        Ok(())
    } else {
        Err(fs_diag::opened_outside_tree(path, expected_root, &actual))
    }
}

/// Comparison form for descriptor verification. macOS folds case:
/// `realpath` preserves caller spelling while `F_GETPATH` reports
/// on-disk case, and default volumes are case-insensitive, so exact
/// compare false-rejects divergent spellings of one file. Folding
/// cannot accept a distinct file here: the guard already pinned the
/// exact file pre-swap, and a same-letters doppelganger is either the
/// same file or unreachable through guard-resolved paths. All other
/// hosts compare exact: both sides resolve identically there
/// (Windows shares one API for both; Linux kernels agree).
#[cfg(target_os = "macos")]
#[allow(clippy::disallowed_types)]
#[cfg_attr(miri, allow(dead_code))]
fn cmp_form(path: &std::path::Path) -> std::path::PathBuf {
    std::path::PathBuf::from(path.as_os_str().to_string_lossy().to_lowercase())
}

/// Comparison form for descriptor verification (exact outside macOS).
#[cfg(not(target_os = "macos"))]
#[allow(clippy::disallowed_types)]
#[cfg_attr(miri, allow(dead_code))]
fn cmp_form(path: &std::path::Path) -> std::path::PathBuf {
    path.to_path_buf()
}

/// Other hosts cannot resolve descriptor paths with std + libc
/// alone, so verification stays a no-op there (documented gap, not
/// silent: the `lstat` + flag layers still run).
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
#[allow(clippy::disallowed_types)]
#[cfg_attr(miri, allow(dead_code))]
fn verify_fd_within(
    file: &fs::File,
    expected_root: &GuardedPath,
    path: &GuardedPath,
) -> DiagnosticResult<()> {
    let _ = (file, expected_root, path);
    Ok(())
}

#[cfg(not(miri))]
impl HostBackend {
    fn new(_root: &GuardedPath, _build: &GuardedPath) -> DiagnosticResult<Self> {
        Ok(Self {})
    }
}

#[cfg(not(miri))]
#[allow(clippy::disallowed_methods)]
impl BackendImpl for HostBackend {
    fn create_dir_all(&self, root: &GuardedPath, path: &GuardedPath) -> DiagnosticResult<()> {
        if !root.as_path().exists() {
            fs::create_dir_all(root.as_path()).map_err(|e| {
                lift_io_ctx(e, format!("creating resolver root {}", root.display()))
            })?;
        }
        fs::create_dir_all(path.as_path())
            .map_err(|e| lift_io_ctx(e, format!("creating dir {}", path.display())))?;
        Ok(())
    }

    fn read_dir_entries(&self, path: &GuardedPath) -> DiagnosticResult<Vec<DirEntry>> {
        let entries = fs::read_dir(path.as_path())
            .map_err(|e| lift_io_ctx(e, format!("failed to read dir {}", path.display())))?;

        let mut result = Vec::new();
        for entry in entries {
            let entry = entry.map_err(lift_io_err)?;
            let file_type = entry.file_type().map_err(lift_io_err)?;
            let kind = if file_type.is_symlink() {
                super::EntryKind::Symlink
            } else if file_type.is_dir() {
                super::EntryKind::Dir
            } else {
                super::EntryKind::File
            };
            result.push(DirEntry::new(entry.path(), kind));
        }
        Ok(result)
    }

    fn read_file(&self, path: &GuardedPath) -> DiagnosticResult<Vec<u8>> {
        let data = fs::read(path.as_path())
            .map_err(|e| lift_io_ctx(e, format!("failed to read {}", path.display())))?;
        Ok(data)
    }

    fn write_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()> {
        if let Some(parent) = path.as_path().parent() {
            fs::create_dir_all(parent)
                .map_err(|e| lift_io_ctx(e, format!("creating dir {}", parent.display())))?;
        }
        fs::write(path.as_path(), contents)
            .map_err(|e| lift_io_ctx(e, format!("writing {}", path.display())))?;
        Ok(())
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn append_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()> {
        if let Some(parent) = path.as_path().parent() {
            fs::create_dir_all(parent)
                .map_err(|e| lift_io_ctx(e, format!("creating dir {}", parent.display())))?;
        }
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path.as_path())
            .map_err(|e| lift_io_ctx(e, format!("opening {} for append", path.display())))?;
        std::io::Write::write_all(&mut file, contents)
            .map_err(|e| lift_io_ctx(e, format!("appending to {}", path.display())))?;
        Ok(())
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn open_read(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Read + Send>> {
        let file = fs::File::open(path.as_path()).map_err(|e| {
            lift_io_ctx(e, format!("failed to open {} for reading", path.display()))
        })?;
        Ok(Box::new(file))
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn open_write(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        if let Some(parent) = path.as_path().parent() {
            fs::create_dir_all(parent)
                .map_err(|e| lift_io_ctx(e, format!("creating dir {}", parent.display())))?;
        }
        let file = fs::File::create(path.as_path()).map_err(|e| {
            lift_io_ctx(e, format!("failed to open {} for writing", path.display()))
        })?;
        Ok(Box::new(file))
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn open_append(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        if let Some(parent) = path.as_path().parent() {
            fs::create_dir_all(parent)
                .map_err(|e| lift_io_ctx(e, format!("creating dir {}", parent.display())))?;
        }
        let file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path.as_path())
            .map_err(|e| {
                lift_io_ctx(
                    e,
                    format!("failed to open {} for appending", path.display()),
                )
            })?;
        Ok(Box::new(file))
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn open_read_nofollow(
        &self,
        path: &GuardedPath,
        expected_root: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Read + Send>> {
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(windows)]
        use std::os::windows::fs::OpenOptionsExt;
        let mut options = fs::OpenOptions::new();
        options.read(true);
        // Unix refuses a link final component at open (ELOOP); Windows
        // opens the reparse point itself, so the subsequent IO fails
        // instead of following. Either way a swapped-in link errors
        // atomically rather than redirecting.
        #[cfg(unix)]
        options.custom_flags(libc::O_NOFOLLOW);
        #[cfg(windows)]
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        let file = options.open(path.as_path()).map_err(|e| {
            lift_io_ctx(e, format!("failed to open {} for reading", path.display()))
        })?;
        verify_fd_within(&file, expected_root, path)?;
        Ok(Box::new(file))
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn open_write_nofollow(
        &self,
        path: &GuardedPath,
        expected_root: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        if let Some(parent) = path.as_path().parent() {
            fs::create_dir_all(parent)
                .map_err(|e| lift_io_ctx(e, format!("creating dir {}", parent.display())))?;
        }
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(windows)]
        use std::os::windows::fs::OpenOptionsExt;
        let mut options = fs::OpenOptions::new();
        // No truncate here: truncation lands on the pinned descriptor
        // only after verification, so a redirected open cannot destroy
        // bytes before the check runs.
        options.write(true).create(true);
        #[cfg(unix)]
        options.custom_flags(libc::O_NOFOLLOW);
        #[cfg(windows)]
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        // Existence before the open decides rollback later: only files
        // this open creates may be removed on mismatch.
        let pre_existing = path.as_path().exists();
        let file = options.open(path.as_path()).map_err(|e| {
            lift_io_ctx(e, format!("failed to open {} for writing", path.display()))
        })?;
        if let Err(e) = verify_fd_within(&file, expected_root, path) {
            drop(file);
            // Roll back only files this open created: removing a
            // pre-existing redirect target would destroy the bytes
            // verification exists to protect. A concurrent create
            // racing the precheck can only strand an empty file.
            if !pre_existing {
                let _ = fs::remove_file(path.as_path());
            }
            return Err(e);
        }
        // Truncate the verified descriptor itself: later swaps cannot
        // redirect an open handle.
        file.set_len(0)
            .map_err(|e| lift_io_ctx(e, format!("failed to truncate {}", path.display())))?;
        Ok(Box::new(file))
    }

    fn canonicalize(&self, path: GuardedPath) -> DiagnosticResult<GuardedPath> {
        Ok(path)
    }

    fn metadata(&self, path: &GuardedPath) -> DiagnosticResult<std::fs::Metadata> {
        let m = fs::metadata(path.as_path())
            .map_err(|e| lift_io_ctx(e, format!("failed to stat {}", path.display())))?;
        Ok(m)
    }

    fn entry_kind(&self, path: &GuardedPath) -> DiagnosticResult<super::EntryKind> {
        let meta = self.metadata(path)?;
        if meta.is_dir() {
            Ok(super::EntryKind::Dir)
        } else if meta.is_file() {
            Ok(super::EntryKind::File)
        } else {
            Err(fs_diag::unsupported_file_type(path.as_path()))
        }
    }

    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    fn entry_kind_no_follow(&self, path: &GuardedPath) -> DiagnosticResult<super::EntryKind> {
        let meta = fs::symlink_metadata(path.as_path())
            .map_err(|e| lift_io_ctx(e, format!("failed to stat {}", path.display())))?;
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            Ok(super::EntryKind::Symlink)
        } else if file_type.is_dir() {
            Ok(super::EntryKind::Dir)
        } else if file_type.is_file() {
            Ok(super::EntryKind::File)
        } else {
            Err(fs_diag::unsupported_file_type(path.as_path()))
        }
    }

    fn resolve_workdir(&self, resolved: GuardedPath) -> DiagnosticResult<GuardedPath> {
        if let Ok(meta) = fs::metadata(resolved.as_path()) {
            if !meta.is_dir() {
                return Err(fs_diag::workdir_not_dir(&resolved));
            }
            return Ok(resolved);
        }

        fs::create_dir_all(resolved.as_path()).map_err(|e| {
            lift_io_ctx(
                e,
                format!("failed to create WORKDIR {}", resolved.display()),
            )
        })?;
        Ok(resolved)
    }

    fn resolve_copy_source(&self, guarded: GuardedPath) -> DiagnosticResult<GuardedPath> {
        if !guarded.as_path().exists() {
            return Err(fs_diag::copy_source_missing(&guarded));
        }
        Ok(guarded)
    }

    fn remove_file(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        match std::fs::remove_file(path.as_path()) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(lift_io_ctx(
                    e,
                    format!("failed to remove file {}", path.display()),
                ));
            }
        }
        Ok(())
    }

    fn remove_dir_all(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        std::fs::remove_dir_all(path.as_path())
            .map_err(|e| lift_io_ctx(e, format!("failed to remove dir {}", path.display())))?;
        Ok(())
    }

    fn remove_empty_dir(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        std::fs::remove_dir(path.as_path())
            .map_err(|e| lift_io_ctx(e, format!("failed to remove dir {}", path.display())))?;
        Ok(())
    }
}

// Miri implementation (keeps synthetic state + mirrors to host)
#[cfg(miri)]
#[allow(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::duplicated_attributes
)]
mod miri_backend {
    use super::super::EntryKind;
    use super::*;
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::io::Write;
    use std::path::Component;
    use std::sync::{Arc, Mutex, OnceLock};

    static STATE_REGISTRY: OnceLock<
        Mutex<HashMap<std::path::PathBuf, Arc<Mutex<SyntheticRootState>>>>,
    > = OnceLock::new();

    /// A write cursor that buffers data and flushes to synthetic state on drop.
    struct MiriWriteCursor {
        state: Arc<Mutex<SyntheticRootState>>,
        rel: String,
        cursor: std::io::Cursor<Vec<u8>>,
    }

    impl std::io::Write for MiriWriteCursor {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.cursor.write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.cursor.flush()?;
            // Flush to synthetic state
            let data = self.cursor.get_ref().clone();
            self.state
                .lock()
                .expect("miri state poisoned")
                .write_file(&self.rel, &data)
                .map_err(|diag| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, diag.message().to_string())
                })?;
            Ok(())
        }
    }

    impl Drop for MiriWriteCursor {
        fn drop(&mut self) {
            // Ensure data is flushed to synthetic state
            let _ = self.flush();
        }
    }

    pub(in crate::workspace_fs) struct MiriBackend {
        root_state: Option<Arc<Mutex<SyntheticRootState>>>,
        build_state: Option<Arc<Mutex<SyntheticRootState>>>,
        root_path: std::path::PathBuf,
    }

    impl Clone for MiriBackend {
        fn clone(&self) -> Self {
            Self {
                root_state: self.root_state.as_ref().map(Arc::clone),
                build_state: self.build_state.as_ref().map(Arc::clone),
                root_path: self.root_path.clone(),
            }
        }
    }

    impl MiriBackend {
        pub(super) fn new(root: &GuardedPath, build: &GuardedPath) -> DiagnosticResult<Self> {
            let root_state = shared_state_for(root.as_path());

            if root.as_path() == build.as_path() {
                Ok(Self {
                    root_state: Some(root_state.clone()),
                    build_state: Some(root_state),
                    root_path: root.as_path().to_path_buf(),
                })
            } else {
                let build_state = shared_state_for(build.as_path());
                Ok(Self {
                    root_state: Some(root_state),
                    build_state: Some(build_state),
                    root_path: root.as_path().to_path_buf(),
                })
            }
        }

        fn state_for_guard_rc(
            &self,
            guard: &GuardedPath,
        ) -> DiagnosticResult<Arc<Mutex<SyntheticRootState>>> {
            if guard.root() == self.root_path.as_path() {
                self.root_state
                    .clone()
                    .ok_or_else(fs_diag::synthetic_state_missing_for_root)
            } else {
                self.build_state
                    .clone()
                    .ok_or_else(fs_diag::synthetic_state_missing_for_build)
            }
        }

        pub(super) fn symlink_record(
            &self,
            src: &GuardedPath,
            dst: &GuardedPath,
        ) -> DiagnosticResult<()> {
            let dst_rel = normalize_rel(dst);
            let src_rel = normalize_rel(src);
            let binding = self.state_for_guard_rc(dst)?;
            let mut state = binding.lock().expect("miri state poisoned");
            if state.has_file(&dst_rel)
                || state.dirs.contains(&dst_rel)
                || state.links.contains_key(&dst_rel)
            {
                return Err(fs_diag::symlink_dest_exists(dst));
            }
            let Some(final_src) = state.resolve_follow(&src_rel) else {
                return Err(fs_diag::synthetic_missing_file(&src_rel));
            };
            if !final_src.is_empty()
                && !state.has_file(&final_src)
                && !state.dirs.contains(&final_src)
            {
                return Err(fs_diag::synthetic_missing_file(&src_rel));
            }
            if src_rel == dst_rel {
                return Err(fs_diag::symlink_self_link(dst));
            }
            let dst_parts: Vec<&str> = dst_rel.split('/').collect();
            let parent_parts = &dst_parts[..dst_parts.len().saturating_sub(1)];
            let src_parts: Vec<&str> = final_src.split('/').filter(|s| !s.is_empty()).collect();
            let mut common = 0;
            while common < parent_parts.len()
                && common < src_parts.len()
                && parent_parts[common] == src_parts[common]
            {
                common += 1;
            }
            let mut target_parts: Vec<String> = Vec::new();
            for _ in common..parent_parts.len() {
                target_parts.push("..".to_string());
            }
            target_parts.extend(src_parts[common..].iter().map(|s| s.to_string()));
            let target = if target_parts.is_empty() {
                ".".to_string()
            } else {
                target_parts.join("/")
            };
            state.links.insert(dst_rel, target);
            Ok(())
        }

        pub(super) fn symlink_with_target(
            &self,
            path: &GuardedPath,
            target: &str,
        ) -> DiagnosticResult<()> {
            let rel = normalize_rel(path);
            let binding = self.state_for_guard_rc(path)?;
            let mut state = binding.lock().expect("miri state poisoned");
            if state.has_file(&rel) || state.dirs.contains(&rel) || state.links.contains_key(&rel) {
                return Err(fs_diag::symlink_dest_exists(path));
            }
            state.links.insert(rel, target.replace('\\', "/"));
            Ok(())
        }

        pub(super) fn hard_link(
            &self,
            src: &GuardedPath,
            dst: &GuardedPath,
        ) -> DiagnosticResult<()> {
            let src_rel = normalize_rel(src);
            let dst_rel = normalize_rel(dst);
            let binding = self.state_for_guard_rc(dst)?;
            let mut state = binding.lock().expect("miri state poisoned");
            if state.has_file(&dst_rel)
                || state.dirs.contains(&dst_rel)
                || state.links.contains_key(&dst_rel)
            {
                return Err(fs_diag::symlink_dest_exists(dst));
            }
            let Some(final_src) = state.resolve_follow(&src_rel) else {
                return Err(fs_diag::synthetic_missing_file(&src_rel));
            };
            // One shared payload per inode (MockFs parity): the
            // new path joins the source's inode id, copying nothing.
            let ino = match state.inodes.get(&final_src).copied() {
                Some(ino) if state.contents.contains_key(&ino) => ino,
                _ => return Err(fs_diag::synthetic_missing_file(&src_rel)),
            };
            state.inodes.insert(dst_rel, ino);
            Ok(())
        }

        pub(super) fn read_link(
            &self,
            parent: &GuardedPath,
            leaf: &str,
        ) -> DiagnosticResult<std::path::PathBuf> {
            // Same single-component contract as the host resolver.
            if leaf.is_empty()
                || leaf.contains('/')
                || leaf.contains('\\')
                || leaf == "."
                || leaf == ".."
            {
                return Err(fs_diag::from_anyhow(anyhow::Error::from(
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("read link leaf must be one path component: {leaf:?}"),
                    ),
                )));
            }
            let parent_rel = normalize_rel(parent);
            let rel = if parent_rel.is_empty() {
                leaf.to_string()
            } else {
                format!("{parent_rel}/{leaf}")
            };
            let binding = self.state_for_guard_rc(parent)?;
            let state = binding.lock().expect("miri state poisoned");
            state
                .links
                .get(&rel)
                .map(std::path::PathBuf::from)
                .ok_or_else(|| fs_diag::synthetic_missing_file(&rel))
        }

        pub(super) fn file_link_id(
            &self,
            path: &GuardedPath,
        ) -> DiagnosticResult<Option<crate::FileLinkId>> {
            let rel = normalize_rel(path);
            let binding = self.state_for_guard_rc(path)?;
            let state = binding.lock().expect("miri state poisoned");
            let Some(final_rel) = state.resolve_follow(&rel) else {
                return Err(fs_diag::synthetic_missing_file(&rel));
            };
            if !state.has_file(&final_rel) {
                return Err(fs_diag::synthetic_missing_file(&rel));
            }
            let Some(ino) = state.inodes.get(&final_rel).copied() else {
                return Ok(None);
            };
            let links = state.inodes.values().filter(|id| **id == ino).count();
            Ok(if links > 1 {
                Some(crate::FileLinkId {
                    volume: 0,
                    file_id: u128::from(ino),
                })
            } else {
                None
            })
        }
    }

    fn shared_state_for(path: &std::path::Path) -> Arc<Mutex<SyntheticRootState>> {
        let registry = STATE_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = registry.lock().expect("miri state registry poisoned");
        guard
            .entry(path.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(SyntheticRootState::new())))
            .clone()
    }

    impl BackendImpl for MiriBackend {
        fn create_dir_all(&self, _root: &GuardedPath, path: &GuardedPath) -> DiagnosticResult<()> {
            let state = self.state_for_guard_rc(path)?;
            let rel = normalize_rel(path);
            state.lock().expect("miri state poisoned").ensure_dir(&rel);
            Ok(())
        }

        fn read_dir_entries(&self, path: &GuardedPath) -> DiagnosticResult<Vec<DirEntry>> {
            let rel = normalize_rel(path);
            let state_ref = self.state_for_guard_rc(path)?;
            let state = state_ref.lock().expect("miri state poisoned");
            if !state.dir_exists(&rel) {
                return Err(fs_diag::synthetic_dir_missing(path));
            }
            let children = state.list_children(&rel);
            Ok(children
                .into_iter()
                .map(|(name, kind)| DirEntry::new(path.as_path().join(name), kind))
                .collect())
        }

        fn read_file(&self, path: &GuardedPath) -> DiagnosticResult<Vec<u8>> {
            let rel = normalize_rel(path);
            let data = self
                .state_for_guard_rc(path)?
                .lock()
                .expect("miri state poisoned")
                .read_file(&rel)?;
            Ok(data)
        }

        fn write_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()> {
            let rel = normalize_rel(path);
            let binding = self.state_for_guard_rc(path)?;
            binding
                .lock()
                .expect("miri state poisoned")
                .write_file(&rel, contents)
        }

        fn append_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()> {
            let rel = normalize_rel(path);
            let binding = self.state_for_guard_rc(path)?;
            binding
                .lock()
                .expect("miri state poisoned")
                .append_file(&rel, contents)
        }

        fn open_read(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Read + Send>> {
            let data = self.read_file(path)?;
            Ok(Box::new(std::io::Cursor::new(data)))
        }

        // Synthetic state holds no links, so plain opens are exact.
        // The expected root still typechecks the caller's intent.
        fn open_read_nofollow(
            &self,
            path: &GuardedPath,
            expected_root: &GuardedPath,
        ) -> DiagnosticResult<Box<dyn std::io::Read + Send>> {
            let _ = expected_root;
            self.open_read(path)
        }

        fn open_write_nofollow(
            &self,
            path: &GuardedPath,
            expected_root: &GuardedPath,
        ) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
            let _ = expected_root;
            self.open_write(path)
        }

        fn open_write(
            &self,
            path: &GuardedPath,
        ) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
            // Under Miri, we write to a Cursor and then flush to synthetic state
            let rel = normalize_rel(path);
            let state = self.state_for_guard_rc(path)?;
            // Create an empty file first, then return a Cursor that will be flushed
            state
                .lock()
                .expect("miri state poisoned")
                .write_file(&rel, &[])?;
            Ok(Box::new(MiriWriteCursor {
                state,
                rel,
                cursor: std::io::Cursor::new(Vec::new()),
            }))
        }

        fn open_append(
            &self,
            path: &GuardedPath,
        ) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
            let rel = normalize_rel(path);
            let state = self.state_for_guard_rc(path)?;
            // Read existing content
            let existing = state
                .lock()
                .expect("miri state poisoned")
                .read_file(&rel)
                .unwrap_or_default();
            let mut cursor = std::io::Cursor::new(existing);
            cursor.set_position(cursor.get_ref().len() as u64); // Seek to end
            Ok(Box::new(MiriWriteCursor { state, rel, cursor }))
        }

        fn canonicalize(&self, path: GuardedPath) -> DiagnosticResult<GuardedPath> {
            Ok(path)
        }

        fn metadata(&self, path: &GuardedPath) -> DiagnosticResult<std::fs::Metadata> {
            let rel = normalize_rel(path);
            let binding = self.state_for_guard_rc(path)?;
            let state = binding.lock().expect("miri state poisoned");
            if let Some(kind) = state.entry_kind(&rel) {
                synthetic_metadata(kind)
            } else {
                return Err(fs_diag::synthetic_stat_failed(path));
            }
        }

        /// Archive facts without a host `stat` (which Miri isolation
        /// forbids): exact lengths from synthetic state, no modes (the
        /// synthetic filesystem has none, so callers use conventional
        /// defaults, matching the non-Unix behavior).
        fn archive_member_stat(&self, path: &GuardedPath) -> DiagnosticResult<(u64, Option<u32>)> {
            let rel = normalize_rel(path);
            let binding = self.state_for_guard_rc(path)?;
            let state = binding.lock().expect("miri state poisoned");
            match state.entry_kind(&rel) {
                Some(EntryKind::File) => {
                    let len = state.read_file(&rel)?.len() as u64;
                    let mode = state
                        .resolve_follow(&rel)
                        .and_then(|f| state.modes.get(&f).copied());
                    Ok((len, mode))
                }
                Some(EntryKind::Dir) => Ok((0, state.modes.get(&rel).copied())),
                Some(EntryKind::Symlink) => {
                    return Err(fs_diag::synthetic_archive_member_symlink(path));
                }
                None => return Err(fs_diag::synthetic_stat_failed(path)),
            }
        }

        fn entry_kind(&self, path: &GuardedPath) -> DiagnosticResult<EntryKind> {
            let rel = normalize_rel(path);
            let binding = self.state_for_guard_rc(path)?;
            let state = binding.lock().expect("miri state poisoned");
            state
                .entry_kind(&rel)
                .ok_or_else(|| fs_diag::synthetic_entry_kind_missing(path))
        }

        fn entry_kind_no_follow(&self, path: &GuardedPath) -> DiagnosticResult<EntryKind> {
            let rel = normalize_rel(path);
            let binding = self.state_for_guard_rc(path)?;
            let state = binding.lock().expect("miri state poisoned");
            state
                .entry_kind_no_follow(&rel)
                .ok_or_else(|| fs_diag::synthetic_entry_kind_missing(path))
        }

        fn resolve_workdir(&self, resolved: GuardedPath) -> DiagnosticResult<GuardedPath> {
            let rel = normalize_rel(&resolved);
            let state = self.state_for_guard_rc(&resolved)?;

            {
                let mut state_mut = state.lock().expect("miri state poisoned");
                if state_mut.entry_kind(&rel).is_none() {
                    state_mut.ensure_dir(&rel);
                }
            }

            Ok(resolved)
        }

        fn resolve_copy_source(&self, guarded: GuardedPath) -> DiagnosticResult<GuardedPath> {
            let rel = normalize_rel(&guarded);
            let kind = self
                .state_for_guard_rc(&guarded)?
                .lock()
                .expect("miri state poisoned")
                .entry_kind(&rel)
                .ok_or_else(|| fs_diag::copy_source_missing(&guarded))?;
            if matches!(kind, EntryKind::Dir | EntryKind::File) {
                Ok(guarded)
            } else {
                Err(fs_diag::copy_source_unsupported_kind(&guarded))
            }
        }

        fn remove_file(&self, path: &GuardedPath) -> DiagnosticResult<()> {
            let rel = normalize_rel(path);
            self.state_for_guard_rc(path)?
                .lock()
                .expect("miri state poisoned")
                .remove_file(&rel);
            Ok(())
        }

        fn remove_dir_all(&self, path: &GuardedPath) -> DiagnosticResult<()> {
            let rel = normalize_rel(path);
            self.state_for_guard_rc(path)?
                .lock()
                .expect("miri state poisoned")
                .remove_dir_all(&rel);
            Ok(())
        }

        fn remove_empty_dir(&self, path: &GuardedPath) -> DiagnosticResult<()> {
            let rel = normalize_rel(path);
            self.state_for_guard_rc(path)?
                .lock()
                .expect("miri state poisoned")
                .remove_empty_dir(&rel)
                .map_err(|diag| {
                    diag.with_contexts(vec![format!("failed to remove dir {}", path.display())])
                })?;
            Ok(())
        }
    }

    fn synthetic_metadata(_kind: EntryKind) -> DiagnosticResult<std::fs::Metadata> {
        #[cfg(unix)]
        {
            // Use a stable FD (/dev/null) to obtain metadata without path-based statx.
            let f = fs::File::open("/dev/null").map_err(|e| {
                lift_io_ctx(
                    e,
                    "failed to open /dev/null for synthetic metadata".to_string(),
                )
            })?;
            f.metadata()
                .map_err(|e| lift_io_ctx(e, "failed to fetch synthetic metadata".to_string()))
        }

        #[cfg(not(unix))]
        {
            // Conservative fallback: metadata is not available under Miri on this platform.
            let _ = _kind;
            Err(fs_diag::synthetic_metadata_unsupported())
        }
    }

    #[cfg(miri)]
    fn normalize_rel(guard: &GuardedPath) -> String {
        let rel = guard
            .as_path()
            .strip_prefix(guard.root())
            .unwrap_or(guard.as_path())
            .to_path_buf();
        let mut parts: Vec<String> = Vec::new();
        for part in rel.components() {
            match part {
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir => {
                    parts.pop();
                }
                Component::Normal(s) => parts.push(s.to_string_lossy().to_string()),
                Component::Prefix(p) => parts.push(p.as_os_str().to_string_lossy().to_string()),
            }
        }
        parts.join("/")
    }

    #[derive(Default)]
    struct SyntheticRootState {
        /// File payloads keyed by inode id: hardlinked siblings
        /// share one buffer (MockFs parity), so a materialized
        /// link copies no bytes and writes land in place.
        contents: HashMap<u64, Vec<u8>>,
        dirs: HashSet<String>,
        /// Symlink slots: normalized rel -> verbatim target text
        /// (forward slashes), mirroring MockFs link storage.
        links: HashMap<String, String>,
        /// Hardlink identity: rel -> inode id (siblings share).
        inodes: HashMap<String, u64>,
        modes: HashMap<String, u32>,
        next_ino: u64,
    }

    #[cfg(miri)]
    impl SyntheticRootState {
        fn new() -> Self {
            let mut dirs = HashSet::new();
            dirs.insert(String::new());
            Self {
                contents: HashMap::new(),
                dirs,
                links: HashMap::new(),
                inodes: HashMap::new(),
                modes: HashMap::new(),
                next_ino: 1,
            }
        }

        fn alloc_ino(&mut self) -> u64 {
            let ino = self.next_ino.max(1);
            self.next_ino = ino + 1;
            ino
        }

        /// Payload of the file at `rel`, through its inode id.
        fn file_contents(&self, rel: &str) -> Option<&Vec<u8>> {
            self.inodes.get(rel).and_then(|ino| self.contents.get(ino))
        }

        /// Whether `rel` names a regular file (inode slot present).
        fn has_file(&self, rel: &str) -> bool {
            self.inodes.contains_key(rel)
        }

        /// Drop the file path `rel`; the shared payload goes with
        /// it only when no sibling still carries the inode.
        fn remove_path(&mut self, rel: &str) -> bool {
            let Some(ino) = self.inodes.remove(rel) else {
                return false;
            };
            if !self.inodes.values().any(|id| *id == ino) {
                self.contents.remove(&ino);
            }
            true
        }

        /// Chase `rel` through link slots component-wise (hop-capped).
        fn resolve_follow(&self, rel: &str) -> Option<String> {
            let mut parts: Vec<String> = rel
                .split('/')
                .filter(|s| !s.is_empty() && *s != ".")
                .map(str::to_string)
                .collect();
            let mut hops = 0u32;
            loop {
                let mut current = String::new();
                let mut hit: Option<(usize, String)> = None;
                for (idx, part) in parts.iter().enumerate() {
                    if !current.is_empty() {
                        current.push('/');
                    }
                    current.push_str(part);
                    if let Some(target) = self.links.get(&current) {
                        hit = Some((idx, target.clone()));
                        break;
                    }
                }
                let Some((idx, target)) = hit else {
                    return Some(parts.join("/"));
                };
                hops += 1;
                if hops > 32 {
                    return None;
                }
                let mut next: Vec<String> = if target.starts_with('/') {
                    Vec::new()
                } else {
                    parts[..idx].to_vec()
                };
                for seg in target.split('/') {
                    match seg {
                        "" | "." => {}
                        ".." => {
                            next.pop()?;
                        }
                        other => next.push(other.to_string()),
                    }
                }
                next.extend(parts[idx + 1..].iter().cloned());
                parts = next;
            }
        }

        /// Write at final `rel`. Every path sharing the inode id
        /// observes the write through the one shared payload.
        fn write_at(&mut self, rel: &str, contents: &[u8], append: bool) {
            let new_bytes = if append {
                let mut base = self.file_contents(rel).cloned().unwrap_or_default();
                base.extend_from_slice(contents);
                base
            } else {
                contents.to_vec()
            };
            let ino = match self.inodes.get(rel).copied() {
                Some(ino) => ino,
                None => {
                    let ino = self.alloc_ino();
                    self.inodes.insert(rel.to_string(), ino);
                    self.modes.remove(rel);
                    ino
                }
            };
            self.contents.insert(ino, new_bytes);
        }

        fn ensure_dir(&mut self, rel: &str) {
            self.dirs.insert(String::new());
            if rel.is_empty() {
                return;
            }
            let mut current = Vec::new();
            for comp in rel.split('/') {
                if comp.is_empty() {
                    continue;
                }
                current.push(comp.to_string());
                self.dirs.insert(current.join("/"));
            }
        }

        // A followed link to a not-yet-existing slot may only land
        // when its parent directory already exists (MockFs parity);
        // direct writes keep the permissive seeding path.
        fn ensure_write_parent(&mut self, rel: &str, final_rel: &str) -> DiagnosticResult<()> {
            if final_rel != rel && !self.has_file(final_rel) {
                if let Some((parent, _)) = final_rel.rsplit_once('/')
                    && !self.dirs.contains(parent)
                {
                    return Err(fs_diag::synthetic_missing_file(rel));
                }
            }
            match final_rel.rsplit_once('/') {
                Some((parent, _)) => self.ensure_dir(parent),
                None => self.ensure_dir(""),
            }
            Ok(())
        }

        fn write_file(&mut self, rel: &str, contents: &[u8]) -> DiagnosticResult<()> {
            let final_rel = self
                .resolve_follow(rel)
                .ok_or_else(|| fs_diag::synthetic_missing_file(rel))?;
            self.ensure_write_parent(rel, &final_rel)?;
            self.write_at(&final_rel, contents, false);
            Ok(())
        }

        fn append_file(&mut self, rel: &str, contents: &[u8]) -> DiagnosticResult<()> {
            let final_rel = self
                .resolve_follow(rel)
                .ok_or_else(|| fs_diag::synthetic_missing_file(rel))?;
            self.ensure_write_parent(rel, &final_rel)?;
            self.write_at(&final_rel, contents, true);
            Ok(())
        }

        fn read_file(&self, rel: &str) -> DiagnosticResult<Vec<u8>> {
            let final_rel = self
                .resolve_follow(rel)
                .ok_or_else(|| fs_diag::synthetic_missing_file(rel))?;
            self.file_contents(&final_rel)
                .cloned()
                .ok_or_else(|| fs_diag::synthetic_missing_file(rel))
        }

        fn remove_file(&mut self, rel: &str) {
            if self.links.remove(rel).is_some() {
                return;
            }
            self.remove_path(rel);
            self.modes.remove(rel);
        }

        fn remove_dir_all(&mut self, rel: &str) {
            let prefix = if rel.is_empty() {
                String::new()
            } else {
                format!("{rel}/")
            };
            self.dirs
                .retain(|dir| !dir.eq(rel) && !dir.starts_with(&prefix));
            self.links
                .retain(|path, _| !path.eq(rel) && !path.starts_with(&prefix));
            self.inodes
                .retain(|path, _| !path.eq(rel) && !path.starts_with(&prefix));
            // Payloads whose last path just went away drop with
            // it; siblings outside the tree keep theirs shared.
            let live: HashSet<u64> = self.inodes.values().copied().collect();
            self.contents.retain(|ino, _| live.contains(ino));
            self.modes
                .retain(|path, _| !path.eq(rel) && !path.starts_with(&prefix));
        }

        fn remove_empty_dir(&mut self, rel: &str) -> DiagnosticResult<()> {
            if !self.dir_exists(rel) {
                return Err(fs_diag::synthetic_remove_dir_missing(rel));
            }
            if !self.list_children(rel).is_empty() {
                return Err(fs_diag::synthetic_remove_dir_not_empty(rel));
            }
            self.dirs.remove(rel);
            Ok(())
        }

        fn dir_exists(&self, rel: &str) -> bool {
            rel.is_empty() || self.dirs.contains(rel)
        }

        fn entry_kind(&self, rel: &str) -> Option<EntryKind> {
            let final_rel = self.resolve_follow(rel)?;
            if final_rel.is_empty() {
                return Some(EntryKind::Dir);
            }
            if self.has_file(&final_rel) {
                Some(EntryKind::File)
            } else if self.dirs.contains(&final_rel) {
                Some(EntryKind::Dir)
            } else {
                None
            }
        }

        fn entry_kind_no_follow(&self, rel: &str) -> Option<EntryKind> {
            if rel.is_empty() {
                return Some(EntryKind::Dir);
            }
            if self.links.contains_key(rel) {
                Some(EntryKind::Symlink)
            } else if self.has_file(rel) {
                Some(EntryKind::File)
            } else if self.dirs.contains(rel) {
                Some(EntryKind::Dir)
            } else {
                None
            }
        }

        fn list_children(&self, rel: &str) -> Vec<(String, EntryKind)> {
            let mut entries: BTreeMap<String, EntryKind> = BTreeMap::new();
            let prefix = if rel.is_empty() {
                None
            } else {
                Some(format!("{rel}/"))
            };

            // Takes the already-stripped child name (callers strip
            // `{rel}/` and split first); MockFs's push_child differs:
            // it takes full keys and strips internally.
            let mut push_child = |child: &str, kind: EntryKind| {
                if child.is_empty() {
                    return;
                }
                entries
                    .entry(child.to_string())
                    .and_modify(|existing| {
                        if matches!(kind, EntryKind::Dir) {
                            *existing = EntryKind::Dir;
                        }
                    })
                    .or_insert(kind);
            };

            for dir in self.dirs.iter() {
                if rel.is_empty() {
                    if dir.is_empty() {
                        continue;
                    }
                    if let Some(child) = dir.split('/').next() {
                        push_child(child, EntryKind::Dir);
                    }
                } else if let Some(prefix) = prefix.as_ref()
                    && let Some(rest) = dir.strip_prefix(prefix)
                {
                    if let Some(child) = rest.split('/').next() {
                        push_child(child, EntryKind::Dir);
                    }
                }
            }

            for file in self.inodes.keys() {
                if rel.is_empty() {
                    if let Some(child) = file.split('/').next() {
                        push_child(child, EntryKind::File);
                    }
                } else if let Some(prefix) = prefix.as_ref()
                    && let Some(rest) = file.strip_prefix(prefix)
                {
                    if let Some(child) = rest.split('/').next() {
                        push_child(child, EntryKind::File);
                    }
                }
            }

            let mut exact_links: Vec<String> = Vec::new();
            for link in self.links.keys() {
                // Only links under `rel` belong to this listing;
                // links elsewhere are skipped, never phantom children.
                let Some(rest) = (if rel.is_empty() {
                    Some(link.as_str())
                } else {
                    link.strip_prefix(&format!("{rel}/"))
                }) else {
                    continue;
                };
                if rest.contains('/') {
                    // Implicit intermediate directories of nested
                    // links list as dirs, not symlinks.
                    if let Some(child) = rest.split('/').next() {
                        push_child(child, EntryKind::Dir);
                    }
                } else {
                    exact_links.push(rest.to_string());
                }
            }
            for child in exact_links {
                entries.insert(child, EntryKind::Symlink);
            }

            entries.into_iter().collect()
        }
    }

    pub(super) fn cleanup_root(path: &std::path::Path) {
        if let Some(registry) = STATE_REGISTRY.get() {
            let mut guard = registry.lock().expect("miri state registry poisoned");
            guard.remove(path);
        }
    }
}

#[cfg(miri)]
#[allow(clippy::disallowed_types)]
pub(super) fn cleanup_synthetic_root(root: &std::path::Path) {
    miri_backend::cleanup_root(root);
}

/// Public backend delegator used by `PathResolver`. It holds either a host
/// or miri backend and forwards calls to the concrete implementation.
pub(super) enum Backend {
    #[cfg(not(miri))]
    Host(HostBackend),
    #[cfg(miri)]
    Miri(miri_backend::MiriBackend),
}

impl Clone for Backend {
    fn clone(&self) -> Self {
        match self {
            #[cfg(not(miri))]
            Backend::Host(h) => Backend::Host(*h),
            #[cfg(miri)]
            Backend::Miri(m) => Backend::Miri(m.clone()),
        }
    }
}

impl Backend {
    pub(super) fn new(root: &GuardedPath, build: &GuardedPath) -> DiagnosticResult<Self> {
        #[cfg(miri)]
        {
            Ok(Backend::Miri(miri_backend::MiriBackend::new(root, build)?))
        }
        #[cfg(not(miri))]
        {
            Ok(Backend::Host(HostBackend::new(root, build)?))
        }
    }

    fn as_impl(&self) -> &dyn BackendImpl {
        match self {
            #[cfg(not(miri))]
            Backend::Host(h) => h,
            #[cfg(miri)]
            Backend::Miri(m) => m,
        }
    }

    pub(super) fn create_dir_all(
        &self,
        root: &GuardedPath,
        path: &GuardedPath,
    ) -> DiagnosticResult<()> {
        self.as_impl().create_dir_all(root, path)
    }

    pub(super) fn read_dir_entries(&self, path: &GuardedPath) -> DiagnosticResult<Vec<DirEntry>> {
        self.as_impl().read_dir_entries(path)
    }

    pub(super) fn read_file(&self, path: &GuardedPath) -> DiagnosticResult<Vec<u8>> {
        self.as_impl().read_file(path)
    }

    pub(super) fn write_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()> {
        self.as_impl().write_file(path, contents)
    }

    pub(super) fn append_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()> {
        self.as_impl().append_file(path, contents)
    }

    pub(super) fn open_read(
        &self,
        path: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Read + Send>> {
        self.as_impl().open_read(path)
    }

    pub(super) fn open_write(
        &self,
        path: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        self.as_impl().open_write(path)
    }

    pub(super) fn open_append(
        &self,
        path: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        self.as_impl().open_append(path)
    }

    pub(super) fn open_read_nofollow(
        &self,
        path: &GuardedPath,
        expected_root: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Read + Send>> {
        self.as_impl().open_read_nofollow(path, expected_root)
    }

    pub(super) fn open_write_nofollow(
        &self,
        path: &GuardedPath,
        expected_root: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        self.as_impl().open_write_nofollow(path, expected_root)
    }

    pub(super) fn canonicalize(&self, path: GuardedPath) -> DiagnosticResult<GuardedPath> {
        self.as_impl().canonicalize(path)
    }

    pub(super) fn metadata(&self, path: &GuardedPath) -> DiagnosticResult<std::fs::Metadata> {
        self.as_impl().metadata(path)
    }

    pub(super) fn archive_member_stat(
        &self,
        path: &GuardedPath,
    ) -> DiagnosticResult<(u64, Option<u32>)> {
        self.as_impl().archive_member_stat(path)
    }

    pub(super) fn entry_kind(&self, path: &GuardedPath) -> DiagnosticResult<super::EntryKind> {
        self.as_impl().entry_kind(path)
    }

    pub(super) fn entry_kind_no_follow(
        &self,
        path: &GuardedPath,
    ) -> DiagnosticResult<super::EntryKind> {
        self.as_impl().entry_kind_no_follow(path)
    }

    #[cfg(miri)]
    pub(super) fn symlink_record(
        &self,
        src: &GuardedPath,
        dst: &GuardedPath,
    ) -> DiagnosticResult<()> {
        match self {
            Backend::Miri(m) => m.symlink_record(src, dst),
            #[cfg(not(miri))]
            _ => unreachable!(),
        }
    }

    #[cfg(miri)]
    pub(super) fn symlink_with_target(
        &self,
        path: &GuardedPath,
        target: &str,
    ) -> DiagnosticResult<()> {
        match self {
            Backend::Miri(m) => m.symlink_with_target(path, target),
            #[cfg(not(miri))]
            _ => unreachable!(),
        }
    }

    #[cfg(miri)]
    pub(super) fn hard_link(&self, src: &GuardedPath, dst: &GuardedPath) -> DiagnosticResult<()> {
        match self {
            Backend::Miri(m) => m.hard_link(src, dst),
            #[cfg(not(miri))]
            _ => unreachable!(),
        }
    }

    #[cfg(miri)]
    #[allow(clippy::disallowed_types)]
    pub(super) fn read_link(
        &self,
        parent: &GuardedPath,
        leaf: &str,
    ) -> DiagnosticResult<std::path::PathBuf> {
        match self {
            Backend::Miri(m) => m.read_link(parent, leaf),
            #[cfg(not(miri))]
            _ => unreachable!(),
        }
    }

    #[cfg(miri)]
    pub(super) fn file_link_id(
        &self,
        path: &GuardedPath,
    ) -> DiagnosticResult<Option<super::FileLinkId>> {
        match self {
            Backend::Miri(m) => m.file_link_id(path),
            #[cfg(not(miri))]
            _ => unreachable!(),
        }
    }

    pub(super) fn resolve_workdir(&self, resolved: GuardedPath) -> DiagnosticResult<GuardedPath> {
        self.as_impl().resolve_workdir(resolved)
    }

    pub(super) fn resolve_copy_source(
        &self,
        guarded: GuardedPath,
    ) -> DiagnosticResult<GuardedPath> {
        self.as_impl().resolve_copy_source(guarded)
    }

    pub(super) fn remove_file(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        self.as_impl().remove_file(path)
    }

    pub(super) fn remove_dir_all(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        self.as_impl().remove_dir_all(path)
    }

    pub(super) fn remove_empty_dir(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        self.as_impl().remove_empty_dir(path)
    }
}
