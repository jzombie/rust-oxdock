use super::AccessMode;
use super::PathResolver;
use super::guard_path;
use crate::PathLike;
use crate::diagnostics as fs_diag;
#[cfg(not(miri))]
use oxdock_diagnostics::Diagnostic;
use oxdock_diagnostics::DiagnosticResult;
use std::borrow::Cow;
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
use std::fs::File;
#[cfg(not(miri))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
use std::fs::OpenOptions;
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
use std::path::{Path, PathBuf};
#[cfg(not(miri))]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(miri))]
use std::time::Duration;
#[allow(clippy::disallowed_types)]
use tempfile::{Builder, TempDir};
#[cfg(not(miri))]
use tracing::warn;

#[cfg(miri)]
static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Lift a bare `std::io::Error` into the single `from_anyhow` owner
/// (transport via `anyhow::Error::from`, key reclaimed inside).
#[cfg(not(miri))]
fn lift_io_err(err: std::io::Error) -> Diagnostic {
    fs_diag::from_anyhow(anyhow::Error::from(err))
}

/// Process-local counter for pre-computed scratch candidates: the leaf
/// is unique within this process, the PID namespaces it across live
/// processes. Uniqueness, not secrecy: the marker/lock protocol proves
/// ownership for the GC sweep.
#[cfg(not(miri))]
static CANDIDATE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[cfg_attr(miri, allow(dead_code))]
const OXDOCK_TEMP_PREFIX: &str = "oxdock-";
#[cfg_attr(miri, allow(dead_code))]
const OXDOCK_TEMP_MARKER: &str = ".oxdock-tempdir";
#[cfg_attr(miri, allow(dead_code))]
const OXDOCK_TEMP_LOCK: &str = ".oxdock-tempdir.lock";

/// Path guaranteed to stay within a guard root. The root is stored alongside the
/// resolved absolute path so consumers cannot escape without constructing a new
/// guard explicitly.
#[derive(Clone, Eq, PartialEq)]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub struct GuardedPath {
    root: PathBuf,
    path: PathBuf,
}

impl GuardedPath {
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub fn new(root: &Path, candidate: &Path) -> DiagnosticResult<Self> {
        let guarded = guard_path(root, candidate, AccessMode::Read)?;
        Ok(Self {
            root: root.to_path_buf(),
            path: guarded,
        })
    }

    /// Build a guard from string paths without requiring callers to reference `std::path` types.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub fn new_from_str(root: &str, candidate: &str) -> DiagnosticResult<Self> {
        Self::new(Path::new(root), Path::new(candidate))
    }

    /// Create a guard where the root is the path itself.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub fn new_root(root: &Path) -> DiagnosticResult<Self> {
        let guarded = guard_path(root, root, AccessMode::Read)?;
        Ok(Self {
            root: guarded.clone(),
            path: guarded,
        })
    }

    /// Build a root guard from a string path without exposing `std::path` types to callers.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub fn new_root_from_str(root: &str) -> DiagnosticResult<Self> {
        Self::new_root(Path::new(root))
    }

    /// Create a guarded temporary directory using `tempfile::Builder`.
    #[cfg(not(miri))]
    pub fn tempdir() -> DiagnosticResult<GuardedTempDir> {
        Self::tempdir_with(|_| {})
    }

    /// Create a guarded temporary directory with a custom `tempfile::Builder`
    /// configuration (e.g., prefixes). The temporary directory is deleted when
    /// the returned `GuardedTempDir` is dropped unless it is persisted.
    #[cfg(not(miri))]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub fn tempdir_with<F>(configure: F) -> DiagnosticResult<GuardedTempDir>
    where
        F: FnOnce(&mut Builder),
    {
        let mut builder = Builder::new();
        builder.prefix(OXDOCK_TEMP_PREFIX);
        configure(&mut builder);
        let tempdir = builder.tempdir().map_err(lift_io_err)?;
        let guard = GuardedPath::new_root(tempdir.path())?;
        // Write the PID lock BEFORE the marker: cleanup scans on marker
        // existence and reclaims marker-without-lock dirs, so publishing the
        // marker last makes this directory invisible to a concurrent startup
        // sweep until the lock (with our live PID) is durably in place. The
        // accepted trade-off is that a crash inside this two-write window
        // leaves an unmarked dir the GC never reclaims.
        let lock = write_temp_lock(&guard)?;
        write_temp_marker(&guard)?;
        Ok(GuardedTempDir::new(guard, Some(tempdir), Some(lock), None))
    }

    /// Create a synthetic temporary directory when running under Miri.
    /// No host filesystem operations are performed to keep isolation intact.
    #[cfg(miri)]
    pub fn tempdir() -> DiagnosticResult<GuardedTempDir> {
        Self::tempdir_with(|_| {})
    }

    /// Miri-safe variant of `tempdir_with` that allocates a synthetic root path
    /// without touching the host filesystem.
    #[cfg(miri)]
    #[allow(clippy::disallowed_types)]
    pub fn tempdir_with<F>(_configure: F) -> DiagnosticResult<GuardedTempDir>
    where
        F: FnOnce(&mut Builder),
    {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(format!("/miri/tempdir-{id}"));
        let guard = GuardedPath {
            root: path.clone(),
            path,
        };
        Ok(GuardedTempDir::new(guard, None, None, None))
    }

    /// Remove any stale tempdirs created by OxDock in the system temp dir. This helps
    /// recover space when a process was terminated with SIGKILL and drops did not run.
    #[cfg(not(miri))]
    pub fn cleanup_stale_tempdirs() -> DiagnosticResult<()> {
        cleanup_marked_tempdirs()
    }

    /// No-op placeholder under Miri where no host tempdirs are created.
    #[cfg(miri)]
    pub fn cleanup_stale_tempdirs() -> DiagnosticResult<()> {
        Ok(())
    }

    #[allow(clippy::disallowed_types)]
    /// Audited escape hatch: yields a raw std path reference.
    /// Prefer guarded operations; do not persist the value beyond the
    /// guarded operation that produced it.
    pub fn as_path(&self) -> &Path {
        &self.path
    }

    /// Backend-aware existence check that avoids host `stat` when running under Miri.
    pub fn exists(&self) -> bool {
        PathResolver::new(self.root(), self.root())
            .map(|resolver| resolver.exists(self))
            .unwrap_or(false)
    }

    #[allow(clippy::disallowed_types)]
    /// Audited escape hatch: yields a raw std path reference to the guard root.
    /// Prefer guarded operations; do not persist the value beyond the
    /// guarded operation that produced it.
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[allow(clippy::disallowed_types)]
    /// Audited escape hatch: yields an owned std path outside the guard.
    /// Prefer guarded operations; do not persist the value beyond the
    /// guarded operation that produced it.
    pub fn to_path_buf(&self) -> PathBuf {
        self.path.clone()
    }

    pub fn display(&self) -> String {
        command_path(self).display().to_string()
    }

    pub fn join(&self, rel: &str) -> DiagnosticResult<Self> {
        GuardedPath::new(&self.root, &self.path.join(rel))
    }

    /// Join a CLI script argument: relative paths resolve under the
    /// guard root (existing behavior); absolute paths inside the guard
    /// root keep it, so the entry resolves exactly like its relative
    /// spelling. Only absolute paths outside the root re-root, so an
    /// explicit location loads like stdin text instead of failing
    /// guard containment: at the git tree root containing the entry
    /// when one exists, else at the entry's own parent. The git-root
    /// choice keeps the whole tree readable for nested IMPORTs when
    /// a pipeline checkout lives outside the caller workspace (its
    /// scripts import shared helpers beside their own directory);
    /// a non-git entry keeps the tighter parent-scoped root. Never
    /// creates directories: a missing parent fails instead of
    /// materializing (unlike `new_root`, which ensures its root).
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub fn join_script(&self, text: &str) -> DiagnosticResult<Self> {
        let raw = Path::new(text);
        if !raw.is_absolute() {
            return self.join(text);
        }
        // Absolute paths inside the guard root keep the root: the
        // entry participates in the workspace exactly like its
        // relative spelling, so parent-relative IMPORTs (`../shared`)
        // keep resolving instead of escaping a parent-scoped root.
        // Only genuinely outside paths re-root: at their git tree
        // root when the parent sits in one, else at their own parent.
        // Host check only (mirrors the pre-emption below): the
        // missing-parent early error must survive, so an absent
        // parent skips the keep-root attempt entirely.
        #[cfg(not(miri))]
        if let Some(parent) = raw.parent()
            && parent.exists()
            && let Ok(guarded) = Self::new(&self.root, raw)
        {
            return Ok(guarded);
        }
        let parent = raw
            .parent()
            .ok_or_else(|| fs_diag::script_no_parent(text))?;
        // Host check only: under Miri the guard below is pure and
        // creates nothing, so there is nothing to pre-empt.
        #[cfg(not(miri))]
        if !parent.exists() {
            return Err(fs_diag::script_not_found(text));
        }
        // `git_root_from_path` walks lexical ancestors, so it must see
        // the canonical parent: a lexical `..` exit or a symlink would
        // otherwise match (or miss) the wrong `.git`. If the git-rooted
        // guard still rejects the entry, fall back to the historical
        // parent-scoped root so the outcome is never stricter.
        #[cfg(not(miri))]
        let canon_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        #[cfg(miri)]
        let canon_parent = parent.to_path_buf();
        let root = super::git::git_root_from_path(&canon_parent).unwrap_or(canon_parent);
        Self::new(&root, raw).or_else(|_| Self::new(parent, raw))
    }

    /// Return the parent directory as a guarded path, if it exists within the same root.
    pub fn parent(&self) -> Option<Self> {
        let parent = self.path.parent()?.to_path_buf();
        GuardedPath::new(&self.root, &parent).ok()
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub(crate) fn from_guarded_parts(root: PathBuf, path: PathBuf) -> Self {
        Self { root, path }
    }

    /// Evaluate a glob pattern against the sandbox root.
    /// Normalizes backslashes, escapes the root path, and returns absolute
    /// paths joined onto the guard root.
    /// Patterns are sandbox-root-relative; any `..` component is rejected
    /// up front (empty result, no filesystem traversal) so iteration can
    /// never start outside the root.
    #[allow(
        clippy::disallowed_types,
        clippy::disallowed_methods,
        clippy::disallowed_macros
    )]
    pub fn glob_paths(&self, pattern: &str) -> std::result::Result<Vec<PathBuf>, std::io::Error> {
        let clean = if cfg!(not(windows)) && pattern.as_bytes().get(1) == Some(&b':') {
            &pattern[2..]
        } else {
            pattern
        };
        // Verbatim disk roots (`\\?\C:\...`, slash-normalized below to
        // `//?/C:/...`) compare in plain drive form like the search root
        // below, so an absolute pattern under a verbatim root strips
        // against it. Without this, the strip misses, the fallback
        // trims the pattern into garbage, the glob matches nothing, and
        // callers read the miss as empty results (assemble SCAN staging
        // empty fragment groups on Windows, failing every `$files`
        // lookup at render).
        let slashed = to_forward_slashes(clean);
        let posix = strip_verbatim_prefix(&slashed).to_string();
        if posix.split('/').any(|segment| segment == "..") {
            return Ok(Vec::new());
        }
        let path_pattern = Path::new(&posix);

        // Windows verbatim roots (`\\?\C:\...`, from canonicalization): the
        // glob engine returns nothing for verbatim patterns, and yielded
        // paths would never match the verbatim root either. Compare in plain
        // drive form (same location) and rebase results onto the guarded
        // root, which keeps `strip_prefix` callers working unchanged.
        let root_str =
            strip_verbatim_prefix(&to_forward_slashes(&self.root.to_string_lossy())).to_string();
        let search_root = Path::new(&root_str);

        let rel_pattern = if path_pattern.is_absolute() {
            path_pattern
                .strip_prefix(search_root)
                .map(|p| to_forward_slashes(&p.to_string_lossy()))
                .unwrap_or_else(|_| posix.trim_start_matches('/').to_string())
        } else {
            posix.trim_start_matches('/').to_string()
        };

        let escaped_root = glob::Pattern::escape(&root_str);
        let search = format!("{}/{}", escaped_root, rel_pattern);

        let mut results = Vec::new();
        for entry in glob::glob_with(&search, GlobPattern::match_options())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?
        {
            let path = entry?;
            // Defense in depth: only root-bounded results without `..`
            // escapes, rebased onto the guarded root.
            let rel = match path.strip_prefix(search_root) {
                Ok(rel) => rel,
                Err(_) => continue,
            };
            if rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                continue;
            }
            results.push(self.root.join(rel));
        }
        Ok(results)
    }
}

/// One compiled glob pattern for syntactic path matching.
///
/// - The matcher lives beside [`GuardedPath::glob_paths`] so
///   filesystem expansion and string matching share one owner:
///   both run on `GlobPattern::match_options()`, the single glob
///   configuration for this crate.
/// - Matching is case-sensitive and dotfiles match, exactly like
///   the `glob` walker defaults.
/// - `*` never crosses `/`: the walker traverses segment by
///   segment, and string matching must enforce the same boundary.
#[derive(Clone, Debug)]
pub struct GlobPattern {
    pattern: glob::Pattern,
}

/// Glob pattern compilation failure. Carries the rendered
/// underlying error text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GlobPatternError {
    message: String,
}

impl std::fmt::Display for GlobPatternError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GlobPatternError {}

impl GlobPattern {
    /// Compile `pattern`. An invalid pattern fails instead of
    /// matching nothing.
    pub fn new(pattern: &str) -> Result<Self, GlobPatternError> {
        glob::Pattern::new(pattern)
            .map(|pattern| Self { pattern })
            .map_err(|err| GlobPatternError {
                message: err.to_string(),
            })
    }

    /// The one matcher configuration behind this type and the
    /// [`GuardedPath::glob_paths`] walker: case-sensitive, dotfiles
    /// matchable, `*` confined to one path segment.
    pub(crate) fn match_options() -> glob::MatchOptions {
        glob::MatchOptions {
            case_sensitive: true,
            require_literal_separator: true,
            require_literal_leading_dot: false,
        }
    }

    /// True iff the normalized relative `path` matches segment by
    /// segment. The workspace root itself is not a matchable path:
    /// callers decide zero-segment matches separately.
    pub fn matches_path(&self, path: &str) -> bool {
        self.pattern.matches_with(path, Self::match_options())
    }
}

/// Strip a Windows verbatim-disk prefix (`\\?\C:\...`, already
/// forward-slashed to `//?/C:/...`) to the plain drive form the glob engine
/// and path comparisons understand. Returns the input unchanged otherwise.
/// Notably UNC/device forms (`//?/UNC/...`) keep their prefix.
fn strip_verbatim_prefix(path: &str) -> &str {
    if let Some(rest) = path.strip_prefix("//?/") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'/'
        {
            return rest;
        }
    }
    path
}

#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
impl std::fmt::Display for GuardedPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        command_path(self).display().fmt(f)
    }
}

impl std::fmt::Debug for GuardedPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let root = GuardedPath::from_guarded_parts(self.root.clone(), self.root.clone());
        f.debug_struct("GuardedPath")
            .field("root", &normalized_path(&root))
            .field("path", &normalized_path(self))
            .finish()
    }
}

#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
impl PathLike for GuardedPath {
    fn as_path(&self) -> &Path {
        self.as_path()
    }

    fn root(&self) -> &Path {
        self.root()
    }

    fn to_path_buf(&self) -> PathBuf {
        self.to_path_buf()
    }

    fn join(&self, rel: &str) -> DiagnosticResult<Self> {
        self.join(rel)
    }

    fn parent(&self) -> Option<Self> {
        self.parent()
    }

    fn new_from_str(root: &str, candidate: &str) -> DiagnosticResult<Self> {
        GuardedPath::new(Path::new(root), Path::new(candidate))
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn new_root(root: &Path) -> DiagnosticResult<Self> {
        GuardedPath::new_root(root)
    }
}

/// Temporary directory that cleans itself up on drop while exposing the guarded path.
#[allow(clippy::disallowed_types)]
pub struct GuardedTempDir {
    guard: Option<GuardedPath>,
    tempdir: Option<TempDir>,
    lock: Option<File>,
    cleanup: Option<PathCleanupGuard>,
}

/// Owned cleanup for a natively materialized pre-computed candidate:
/// `tempfile::TempDir` cannot wrap a pre-existing path, so candidate
/// roots carry this guard instead and delete synchronously on drop.
#[cfg_attr(miri, allow(dead_code))]
#[allow(clippy::disallowed_types)]
pub struct PathCleanupGuard(PathBuf);

impl Drop for PathCleanupGuard {
    fn drop(&mut self) {
        #[cfg(not(miri))]
        remove_tree_best_effort(&self.0);
    }
}

impl GuardedTempDir {
    #[allow(clippy::disallowed_types)]
    fn new(
        guard: GuardedPath,
        tempdir: Option<TempDir>,
        lock: Option<File>,
        cleanup: Option<PathCleanupGuard>,
    ) -> Self {
        Self {
            guard: Some(guard),
            tempdir,
            lock,
            cleanup,
        }
    }

    /// Materialize a pre-computed candidate leaf: create the directory,
    /// then publish lock-before-marker exactly like `tempdir_with`, so
    /// the startup GC sweep treats candidate roots identically.
    /// `create_dir` (not `create_dir_all`) detects cross-process
    /// collisions: a pre-existing leaf is a should-be-impossible bug
    /// (the leaf carries PID, counter, and wall-clock nanos), failed
    /// fast so the baked seed map can never desynchronize from disk.
    #[cfg(not(miri))]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn try_candidate(path: &Path) -> DiagnosticResult<Self> {
        match std::fs::create_dir(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(fs_diag::scratch_collided(path));
            }
            Err(e) => return Err(lift_io_err(e)),
        }
        let guard = GuardedPath::new_root(path)?;
        let lock = write_temp_lock(&guard)?;
        write_temp_marker(&guard)?;
        Ok(Self::new(
            guard,
            None,
            Some(lock),
            Some(PathCleanupGuard(path.to_path_buf())),
        ))
    }

    pub fn as_guarded_path(&self) -> &GuardedPath {
        self.guard.as_ref().unwrap()
    }

    #[allow(clippy::disallowed_types)]
    pub fn into_parts(mut self) -> (Option<TempDir>, GuardedPath) {
        let _ = self.lock.take();
        // Persisted by the caller: forget the cleanup guard so `Drop`
        // cannot delete a directory that outlives this handle.
        std::mem::forget(self.cleanup.take());
        (self.tempdir.take(), self.guard.take().unwrap())
    }
}

impl std::ops::Deref for GuardedTempDir {
    type Target = GuardedPath;

    fn deref(&self) -> &Self::Target {
        self.guard.as_ref().unwrap()
    }
}

#[allow(clippy::disallowed_methods)]
impl Drop for GuardedTempDir {
    fn drop(&mut self) {
        // Ensure the lock file is closed before the TempDir is dropped so
        // platform-specific file-handle semantics (Windows) don't prevent
        // directory removal. Taking the `lock` here moves the `File` into a
        // temporary which is dropped at the end of this function (before
        // the fields are automatically dropped), ensuring the handle is
        // released prior to `tempdir`'s removal.
        let _ = self.lock.take();

        // Best-effort explicit cleanup: some platforms may leave the tempdir
        // behind if `tempfile::TempDir` cannot delete while a handle lingers.
        // By taking ownership and dropping the TempDir early we can retry a
        // removal if it somehow survives.
        #[cfg(not(miri))]
        if let Some(tempdir) = self.tempdir.take() {
            let path = tempdir.path().to_path_buf();
            drop(tempdir);
            remove_tree_best_effort(&path);
        }
        // Candidate roots carry no `TempDir`: the owned cleanup guard
        // fires here, after the lock handle above released, so Windows
        // never deletes a tree containing our open lock file.
        #[cfg(not(miri))]
        drop(self.cleanup.take());

        #[cfg(miri)]
        {
            if let Some(guard) = &self.guard {
                super::backend::cleanup_synthetic_root(guard.root());
            }
        }
    }
}

#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
impl std::fmt::Display for GuardedTempDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.guard.as_ref().unwrap().fmt(f)
    }
}

/// Lazily-created guarded temporary directory backing the execution snapshot
/// (issue #131).
///
/// Construction performs no filesystem I/O on native targets: the lexical
/// candidate path is pre-computed (PID-namespaced counter leaf under the
/// system temp root) and the directory materializes on the first
/// `ensure()` call, preserving marker/lock order. Under Miri a synthetic
/// id is reserved at construction so deterministic numbering is
/// unaffected by laziness.
///
/// Ownership is unified: the single `OnceLock<GuardedTempDir>` cell owns the
/// directory guard AND its `GuardedPath`, so a path reference can never
/// outlive its backing directory. There is deliberately no extraction API;
/// consumers share ownership through `Arc` and the directory lives exactly as
/// long as the last clone.
pub struct LazyGuardedTempDir {
    cell: Box<std::sync::OnceLock<GuardedTempDir>>,
    init_lock: std::sync::Mutex<()>,
    materialized: std::sync::atomic::AtomicBool,
    /// Lexical candidate path, fixed at construction (native): the seed
    /// renders it before any spawn materializes it.
    #[cfg(not(miri))]
    #[allow(clippy::disallowed_types)]
    candidate: PathBuf,
}

impl Default for LazyGuardedTempDir {
    fn default() -> Self {
        Self::new()
    }
}

impl LazyGuardedTempDir {
    /// Reserve the lazy holder. No filesystem I/O on native targets: the
    /// lexical candidate is pre-computed for seed rendering while the
    /// directory materializes on first `ensure()`. Under Miri the
    /// synthetic path is reserved (and boxed) synchronously so
    /// deterministic numbering follows instantiation order, while the
    /// materialized flag still flips only in `ensure()`.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub fn new() -> Self {
        #[cfg(not(miri))]
        {
            Self {
                cell: Box::new(std::sync::OnceLock::new()),
                init_lock: std::sync::Mutex::new(()),
                materialized: std::sync::atomic::AtomicBool::new(false),
                candidate: fresh_candidate(),
            }
        }
        #[cfg(miri)]
        {
            let id = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = PathBuf::from(format!("/miri/tempdir-{id}"));
            let seeded = GuardedTempDir::new(
                GuardedPath {
                    root: path.clone(),
                    path,
                },
                None,
                None,
                None,
            );
            let cell = Box::new(std::sync::OnceLock::new());
            let _ = cell.set(seeded);
            Self {
                cell,
                init_lock: std::sync::Mutex::new(()),
                materialized: std::sync::atomic::AtomicBool::new(false),
            }
        }
    }

    /// Miri-only: the reserved synthetic path, regardless of materialization.
    /// Never touches the host filesystem. Native targets have no reserved
    /// identity (the directory is allocated atomically at `ensure()` time).
    #[cfg(miri)]
    pub(crate) fn reserved_path(&self) -> Option<GuardedPath> {
        self.cell.get().map(|dir| dir.as_guarded_path().clone())
    }

    /// Whether the directory has been physically created (flag flip on Miri).
    pub fn is_materialized(&self) -> bool {
        self.materialized.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Borrow the guarded path iff materialized, `None` otherwise. This holds
    /// even when the cell is populated (Miri reserves its synthetic path up
    /// front, so the flag is the sole source of truth, never the cell state).
    pub fn get(&self) -> Option<&GuardedPath> {
        if !self.is_materialized() {
            return None;
        }
        self.cell.get().map(GuardedTempDir::as_guarded_path)
    }

    /// Create the directory on first call and return its guarded path.
    /// Idempotent and thread-safe: concurrent first touches serialize on the
    /// init lock while steady-state reads stay lock-free. Crate-internal by
    /// design. Product code reaches this only through the `PathResolver`
    /// choke points (`resolve_read`/`resolve_write`/`resolve_workdir`).
    pub(crate) fn ensure(&self) -> DiagnosticResult<&GuardedPath> {
        if let Some(path) = self.get() {
            return Ok(path);
        }
        let _init_guard = self
            .init_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(path) = self.get() {
            return Ok(path);
        }
        // Native: materialize the pre-computed candidate. Miri:
        // the cell was seeded at construction; only the flag flips here
        // so the store below runs on both targets.
        #[cfg(not(miri))]
        {
            let dir = GuardedTempDir::try_candidate(&self.candidate_path())?;
            let _ = self.cell.set(dir);
        }
        self.materialized
            .store(true, std::sync::atomic::Ordering::Release);
        Ok(self
            .cell
            .get()
            .map(GuardedTempDir::as_guarded_path)
            .expect("lazy tempdir cell populated by ensure"))
    }

    /// Lexical candidate path for seed rendering: fixed at construction
    /// on native targets, the reserved synthetic path under Miri.
    /// Never touches the host filesystem.
    #[allow(clippy::disallowed_types)]
    pub fn candidate_path(&self) -> PathBuf {
        #[cfg(not(miri))]
        {
            self.candidate.clone()
        }
        #[cfg(miri)]
        {
            self.cell
                .get()
                .map(|dir| dir.as_guarded_path().to_path_buf())
                .expect("miri lazy tempdir cell seeded at construction")
        }
    }

    /// Force physical creation without borrowing the path. Entry points
    /// only (e.g. interactive shell entry, which must hand a concrete
    /// directory to an external consumer). Step handlers must resolve through
    /// `PathResolver` instead of calling this.
    pub fn materialize(&self) -> DiagnosticResult<()> {
        self.ensure().map(|_| ())
    }
}

/// Path wrapper that intentionally skips guard checks. Use only for paths that
/// originate outside the guarded workspace (e.g., external file handles).
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub struct UnguardedPath {
    path: PathBuf,
}

#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
impl UnguardedPath {
    /// Constructs an unguarded handle for a path that originates OUTSIDE the
    /// guarded workspace (host tooling, TTY devices, CLI-provided paths).
    /// Every call site asserts, by name, that escaping the guard is
    /// intentional. Audited escape hatch: prefer guarded operations.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub fn external(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    #[allow(clippy::disallowed_types)]
    pub fn as_path(&self) -> &Path {
        &self.path
    }

    #[allow(clippy::disallowed_types)]
    pub fn to_path_buf(&self) -> PathBuf {
        self.path.clone()
    }
}

#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
impl std::fmt::Display for UnguardedPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.path.display().fmt(f)
    }
}

#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
impl PathLike for UnguardedPath {
    fn as_path(&self) -> &Path {
        self.as_path()
    }

    fn root(&self) -> &Path {
        // For UnguardedPath the "root" is the path itself; callers expecting a
        // root should handle this semantic difference.
        self.as_path()
    }

    fn to_path_buf(&self) -> PathBuf {
        self.to_path_buf()
    }

    fn join(&self, rel: &str) -> DiagnosticResult<Self> {
        // Preserve forward-slash style when the original path or the
        // incoming relative fragment uses `/`. On Windows `Path::join`
        // will format with backslashes which breaks tests that expect
        // normalized forward-slash strings. If either side contains a
        // forward slash treat the join as a string join and construct a
        // `PathBuf` from the resulting string so the underlying OsString
        // keeps the `/` characters.
        let base = self.path.to_string_lossy();
        if base.contains('/') || rel.contains('/') {
            let base = base.trim_end_matches('/');
            let rel = rel.trim_start_matches('/');
            let joined = format!("{}/{}", base, rel);
            Ok(UnguardedPath::external(PathBuf::from(joined)))
        } else {
            Ok(UnguardedPath::external(self.path.join(rel)))
        }
    }

    fn parent(&self) -> Option<Self> {
        self.path
            .parent()
            .map(|p| UnguardedPath::external(p.to_path_buf()))
    }

    fn new_from_str(_root: &str, candidate: &str) -> DiagnosticResult<Self> {
        Ok(UnguardedPath::external(Path::new(candidate).to_path_buf()))
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn new_root(root: &Path) -> DiagnosticResult<Self> {
        Ok(UnguardedPath::external(root.to_path_buf()))
    }
}

/// Convert a guarded path into a platform-normalized `Path` suitable for
/// passing to system `Command` APIs. This lives in `oxdock-fs` so that
/// usage of `std::path::Path` stays inside the crate that is allowed to touch
/// host path types and syscalls.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub fn command_path(path: &GuardedPath) -> Cow<'_, std::path::Path> {
    use std::path::{Component, Prefix};

    let mut components = path.as_path().components();
    if let Some(Component::Prefix(prefix)) = components.next() {
        match prefix.kind() {
            Prefix::VerbatimDisk(drive) => {
                let mut buf = PathBuf::from(format!("{}:", char::from(drive)));
                buf.extend(components);
                return Cow::Owned(buf);
            }
            Prefix::VerbatimUNC(server, share) => {
                let mut buf = PathBuf::from(r"\\");
                buf.push(server);
                buf.push(share);
                buf.extend(components);
                return Cow::Owned(buf);
            }
            Prefix::Verbatim(_) => {
                let mut buf = PathBuf::new();
                buf.push(prefix.as_os_str());
                buf.extend(components);
                return Cow::Owned(buf);
            }
            _ => {}
        }
    }

    Cow::Borrowed(path.as_path())
}

/// Normalize a path string to use forward slashes, replacing backslashes.
/// This is useful for consistent path representation (e.g. when embedding files or in mocks).
pub fn to_forward_slashes(s: &str) -> String {
    s.replace('\\', "/")
}

/// Final segment of a lexical path.
/// Pure string surgery with no filesystem access: backslashes normalize
/// to slashes, trailing slashes trim (root stays `/`), then the text
/// after the last slash binds. Empty input fails closed.
pub fn path_base(path: &str) -> DiagnosticResult<String> {
    if path.is_empty() {
        return Err(fs_diag::path_base_empty());
    }
    let normalized = to_forward_slashes(path);
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        if normalized.starts_with('/') {
            return Ok("/".to_string());
        }
        return Err(fs_diag::path_base_empty());
    }
    match trimmed.rfind('/') {
        Some(idx) => Ok(trimmed[idx + 1..].to_string()),
        None => Ok(trimmed.to_string()),
    }
}

/// Parent directory of a lexical path.
/// Pure string surgery with no filesystem access: backslashes normalize
/// to slashes, any leading root (`/` or a drive prefix like `C:/`) is
/// kept apart, then the segments before the last one bind joined with
/// single slashes. A single segment binds `.`; a root-only path binds
/// the root itself. Empty input fails closed.
pub fn path_dir(path: &str) -> DiagnosticResult<String> {
    if path.is_empty() {
        return Err(fs_diag::path_dir_empty());
    }
    let normalized = to_forward_slashes(path);
    let bytes = normalized.as_bytes();
    let (root, rest) = if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes[2] == b'/'
    {
        (Some(&normalized[..3]), &normalized[3..])
    } else if let Some(stripped) = normalized.strip_prefix('/') {
        (Some("/"), stripped)
    } else {
        (None, normalized.as_str())
    };
    let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    match (root, segments.as_slice()) {
        (Some(r), [] | [_]) => Ok(r.to_string()),
        (Some(r), segs) => Ok(format!("{r}{}", segs[..segs.len() - 1].join("/"))),
        (None, [] | [_]) => Ok(".".to_string()),
        (None, segs) => Ok(segs[..segs.len() - 1].join("/")),
    }
}

/// Segments of an already slash-normalized spelling with empty and
/// `.` segments dropped. The one owner for that segment rule:
/// `normalize_dir_spelling` joins these segments verbatim, and
/// `path_rel` prefix-checks them, rejecting `..` itself.
fn clean_segments(normalized: &str) -> Vec<&str> {
    normalized
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect()
}

/// Root prefix of a slash-normalized spelling, kept apart from its
/// cleaned segments: a drive root (`C:/`), a UNC root (`//`), or a
/// plain root (`/`). Empty when the spelling is relative.
fn slash_root(slashed: &str) -> (&str, &str) {
    let bytes = slashed.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/' {
        (&slashed[..3], &slashed[3..])
    } else if slashed.starts_with("//") && !slashed.starts_with("///") {
        ("//", slashed.trim_start_matches('/'))
    } else if slashed.starts_with('/') {
        ("/", slashed.trim_start_matches('/'))
    } else {
        ("", slashed)
    }
}

/// Directory spelling normalized for comparison.
/// Pure string surgery: backslashes become slashes first, then empty
/// and `.` segments drop, so trailing or repeated slashes, a leading
/// `./`, and interior `a/./b` collapse. Empty, all-slash, and all-dot
/// spellings bind `""`. `..` segments stay verbatim. Leading roots
/// drop with the empty segments: `/a/b` binds `a/b` and
/// `//server/share/a` binds `server/share/a`. A drive segment stays
/// ordinary text, so `C:/foo` binds `C:/foo` and bare `C:/` binds
/// `C:`.
pub fn normalize_dir_spelling(path: &str) -> String {
    clean_segments(&to_forward_slashes(path)).join("/")
}

/// Lexical relativization: remainder of `path` below `base`.
/// Pure string surgery with no filesystem access: both sides normalize
/// backslashes to slashes, trim trailing slashes (root stays `/`), split
/// on slashes ignoring empty and `.` segments, then require `base`
/// segments prefix `path` segments on a segment boundary. Equal paths bind
/// `.`; non-prefix inputs fail closed naming both sides. Absolute and
/// relative shapes never mix.
pub fn path_rel(base: &str, path: &str) -> DiagnosticResult<String> {
    if base.is_empty() || path.is_empty() {
        return Err(fs_diag::path_rel_empty());
    }
    let norm_base = to_forward_slashes(base);
    let norm_path = to_forward_slashes(path);
    let trim_root = |s: &str| -> String {
        let t = s.trim_end_matches('/');
        if t.is_empty() && s.starts_with('/') {
            "/".to_string()
        } else {
            t.to_string()
        }
    };
    let clean_base = trim_root(&norm_base);
    let clean_path = trim_root(&norm_path);
    let split = |s: &str| -> DiagnosticResult<(bool, Vec<String>)> {
        let absolute = s.starts_with('/');
        let mut segs = Vec::new();
        for seg in clean_segments(s) {
            // `..` never relativizes: it escapes the base lexically, so
            // fail closed naming both sides instead of emitting `../`.
            if seg == ".." {
                return Err(fs_diag::path_rel_dotdot(base, path));
            }
            segs.push(seg.to_string());
        }
        Ok((absolute, segs))
    };
    let (base_abs, base_segs) = split(&clean_base)?;
    let (path_abs, path_segs) = split(&clean_path)?;
    if base_abs != path_abs {
        return Err(fs_diag::path_rel_mixed(base, path));
    }
    if base_segs.len() > path_segs.len()
        || base_segs.iter().zip(path_segs.iter()).any(|(b, p)| b != p)
    {
        return Err(fs_diag::path_rel_not_prefix(base, path));
    }
    let rest = &path_segs[base_segs.len()..];
    if rest.is_empty() {
        return Ok(".".to_string());
    }
    Ok(rest.join("/"))
}

/// Join a directory and a file name with the host-native separator.
/// Pure string join with `std::path` semantics and no filesystem
/// access: the parent may not exist yet. Lives here (not in
/// `oxdock-core`) because host path types stay inside this crate.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub fn join_native(dir: &str, name: &str) -> String {
    std::path::Path::new(dir)
        .join(name)
        .to_string_lossy()
        .into_owned()
}

/// Convert a guarded path into a stable, forward-slash string suitable for
/// serialization, embedding, logging, or CLI output. This strips Windows
/// verbatim prefixes, ensures separators are `/`, and drops empty and
/// `.` segments through the same `clean_segments` core as
/// `NORMALIZE_DIR`. The root (`/`, `//`, or drive) stays rooted, and
/// an empty relative result binds `.`.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub fn normalized_path(path: &GuardedPath) -> String {
    let slashed = to_forward_slashes(&command_path(path).to_string_lossy());
    let (root, rest) = slash_root(&slashed);
    let cleaned = clean_segments(rest).join("/");
    if cleaned.is_empty() {
        if root.is_empty() {
            ".".to_string()
        } else {
            root.to_string()
        }
    } else {
        format!("{root}{cleaned}")
    }
}

/// Backward-compatible alias for `normalized_path`. Prefer `normalized_path`
/// in new code to make intent clearer.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub fn embed_path(path: &GuardedPath) -> String {
    normalized_path(path)
}

#[cfg_attr(miri, allow(dead_code))]
#[cfg(not(miri))]
fn write_temp_marker(guard: &GuardedPath) -> DiagnosticResult<()> {
    let resolver = PathResolver::new_guarded(guard.clone(), guard.clone())?;
    let marker = guard.join(OXDOCK_TEMP_MARKER)?;
    resolver.write_file(&marker, b"oxdock-tempdir")?;
    Ok(())
}

#[cfg_attr(miri, allow(dead_code))]
#[cfg(miri)]
fn write_temp_marker(_guard: &GuardedPath) -> DiagnosticResult<()> {
    Ok(())
}

#[cfg_attr(miri, allow(dead_code))]
#[cfg(not(miri))]
fn write_temp_lock(guard: &GuardedPath) -> DiagnosticResult<File> {
    #[allow(clippy::disallowed_methods)]
    let pid = std::process::id();
    let lock_path = guard.join(OXDOCK_TEMP_LOCK)?;
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(lock_path.as_path())
        .map_err(lift_io_err)?;
    use std::io::Write;
    writeln!(file, "{pid}").map_err(lift_io_err)?;
    #[allow(clippy::disallowed_methods)]
    file.sync_all().map_err(lift_io_err)?;
    Ok(file)
}

#[cfg_attr(miri, allow(dead_code))]
#[cfg(miri)]
fn write_temp_lock(_guard: &GuardedPath) -> DiagnosticResult<File> {
    Err(fs_diag::temp_lock_miri())
}

/// Best-effort synchronous tree removal with Windows teardown retries:
/// scanners can briefly hold handles after our lock released, so one
/// pass is not enough to avoid debris that breaks assertions.
#[cfg(not(miri))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn remove_tree_best_effort(path: &Path) {
    if !path.exists() {
        return;
    }
    let _ = std::fs::remove_dir_all(path);
    if path.exists() {
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(10));
            if !path.exists() {
                break;
            }
            let _ = std::fs::remove_dir_all(path);
            if !path.exists() {
                break;
            }
        }
    }
}

/// Pre-compute the lexical candidate leaf for a lazy scratch root:
/// `<tmp>/oxdock-<pid>-<n>-<nanos>`. No filesystem I/O (base
/// canonicalization is a read-only `stat`): the seed renders this path
/// before any spawn materializes it. PID namespaces live processes,
/// the counter disambiguates instances, wall-clock nanos defeat PID
/// reuse after a SIGKILLed predecessor: a colliding leaf is a
/// should-be-impossible bug, failed fast at `ensure()`, never bumped
/// (a bumped path would desynchronize the baked seed map from disk).
#[cfg(not(miri))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn fresh_candidate() -> PathBuf {
    let n = CANDIDATE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut base = std::env::temp_dir();
    if let Ok(canonical) = base.canonicalize() {
        base = canonical;
    }
    #[allow(clippy::disallowed_methods)]
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    base.join(format!("{OXDOCK_TEMP_PREFIX}{pid}-{n}-{nanos}"))
}

#[cfg(not(miri))]
fn cleanup_marked_tempdirs() -> DiagnosticResult<()> {
    cleanup_marked_tempdirs_in(std::env::temp_dir())
}

#[cfg(not(miri))]
pub(crate) fn run_temp_cleanup_once() {
    static CLEANUP: OnceLock<()> = OnceLock::new();
    CLEANUP.get_or_init(|| {
        if let Err(err) = cleanup_marked_tempdirs() {
            warn!(%err, "failed to cleanup stale oxdock tempdirs");
        }
    });
}

#[cfg(miri)]
pub(crate) fn run_temp_cleanup_once() {}

#[cfg(not(miri))]
#[allow(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::collapsible_if
)]
fn cleanup_marked_tempdirs_in(base: std::path::PathBuf) -> DiagnosticResult<()> {
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    for entry in std::fs::read_dir(&base).map_err(lift_io_err)? {
        let entry = entry.map_err(lift_io_err)?;
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if !name.starts_with(OXDOCK_TEMP_PREFIX) {
            continue;
        }

        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        let marker = path.join(OXDOCK_TEMP_MARKER);
        if !marker.exists() {
            continue;
        }

        let lock_path = path.join(OXDOCK_TEMP_LOCK);
        if let Some(pid) = read_lock_pid(&lock_path) {
            if is_pid_alive(pid) {
                continue;
            }
        }

        #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
        match std::fs::remove_dir_all(&path) {
            Ok(_) => {}
            Err(err) => warn!(?path, %err, "failed to remove stale oxdock tempdir"),
        }
    }
    Ok(())
}

#[cfg(miri)]
#[allow(dead_code, clippy::disallowed_types)]
fn cleanup_marked_tempdirs_in(_base: std::path::PathBuf) -> DiagnosticResult<()> {
    Ok(())
}

#[cfg_attr(miri, allow(dead_code))]
#[cfg(not(miri))]
#[allow(clippy::disallowed_types)]
fn read_lock_pid(lock_path: &Path) -> Option<u32> {
    if !lock_path.exists() {
        return None;
    }
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    match std::fs::read_to_string(lock_path) {
        Ok(contents) => contents.trim().parse::<u32>().ok(),
        Err(_) => None,
    }
}

#[cfg_attr(miri, allow(dead_code))]
#[cfg(miri)]
#[allow(clippy::disallowed_types)]
fn read_lock_pid(_lock_path: &Path) -> Option<u32> {
    None
}

#[cfg_attr(miri, allow(dead_code))]
#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[allow(clippy::disallowed_methods)]
    let res = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if res == 0 {
        return true;
    }
    let errno = std::io::Error::last_os_error().raw_os_error();
    match errno {
        Some(libc::EPERM) => true,
        Some(libc::ESRCH) => false,
        _ => true, // default to conservative keep-alive
    }
}

#[cfg_attr(miri, allow(dead_code))]
#[cfg(windows)]
fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, HANDLE, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    unsafe {
        let handle: HANDLE = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            // A NULL handle usually means the PID is gone, except
            // ERROR_ACCESS_DENIED, where a live (elevated/foreign-session)
            // process simply refused us. Like the Unix EPERM arm, default to
            // keep-alive so the tempdir GC never deletes a live owner's dirs.
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut code as *mut u32);
        CloseHandle(handle);
        if ok == 0 {
            true
        } else {
            code == (STILL_ACTIVE as u32)
        }
    }
}

#[cfg_attr(miri, allow(dead_code))]
#[cfg(not(any(unix, windows)))]
fn is_pid_alive(_pid: u32) -> bool {
    true
}

/// How long [`lock_file_exclusive`] polls for the advisory lock before
/// giving up. The kernel releases the lock when the holder dies, so a
/// timeout only fires when a live holder outlasts every reasonable
/// materialization.
#[cfg(not(miri))]
const FILE_LOCK_TIMEOUT: Duration = Duration::from_secs(300);

/// Exclusive advisory lock on a persistent file, held while this
/// guard lives. The lock file is never unlinked by the locker:
/// unlinking would split waiters across inodes and break the lock.
/// The kernel releases the lock on process death or file close, so
/// no stale-stealing or heartbeat protocol exists.
pub struct FileLock {
    #[cfg_attr(miri, allow(dead_code))]
    _file: Option<File>,
}

/// Per-user temp lock file path for `key`.
///
/// ## Path layout
/// - Unix: `<base>/<prefix>-<euid>/<key>.lock`
///   - `<base>` is a usable `XDG_RUNTIME_DIR` when one is set.
///   - Otherwise `<base>` is the system temp dir (shared `/tmp`).
/// - Windows: `<temp_dir>/<prefix>-<username>/<key>.lock`
///   - `<username>` comes from `GetUserNameW`, never the env.
/// - Elsewhere: `<temp_dir>/<prefix>/<key>.lock`.
///
/// ## Directory rules
/// - The per-user dir is created and hardened here, so callers
///   never touch `libc` or guess at shared-`/tmp` safety.
/// - Unix: real dir (never a symlink), owned by the euid, no
///   group/other bits. Ours-but-loose dirs tighten to `0700`.
/// - Windows: real dir, no reparse point.
/// - Refused dirs fail loudly with the keyed
///   [`crate::diagnostics::lock_dir_refused`]; never followed.
///
/// ## Shared-temp fallback (Unix, no usable `XDG_RUNTIME_DIR`)
/// - The primary `<prefix>-<euid>` name is predictable, so any
///   local UID can squat it in sticky world-writable `/tmp`.
/// - A refused primary therefore does not brick every build:
///   a discovered-or-created owner-only sibling under
///   `<prefix>-<euid>-*` is used instead (see
///   `ensure_unix_temp_lock_dir`).
/// - Refusal surfaces only when no sibling is usable either.
/// - Under a usable `XDG_RUNTIME_DIR` there is no fallback: the
///   base is already private to this UID, so a squat there is a
///   same-UID attack and stays a loud refusal.
///
/// ## Arguments and pairing
/// - `prefix` and `key` are single path components: no
///   separators, `.`/`..`, or NUL.
/// - The lock file itself is not created here. Pair the returned
///   path with [`lock_file_exclusive`] (Unix `O_NOFOLLOW`,
///   Windows reparse refusal).
/// - Under Miri: pure path arithmetic, no filesystem access.
#[cfg_attr(miri, allow(dead_code))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub fn lock_user_temp_key(prefix: &str, key: &str) -> DiagnosticResult<PathBuf> {
    for (label, value) in [("prefix", prefix), ("key", key)] {
        if value.is_empty()
            || value == "."
            || value == ".."
            || value.contains('/')
            || value.contains('\\')
            || value.contains('\0')
        {
            return Err(fs_diag::from_anyhow(anyhow::anyhow!(
                "invalid {label} for user temp lock path: {value:?}"
            )));
        }
    }
    #[cfg(all(unix, not(miri)))]
    let dir = {
        let euid = unsafe { libc::geteuid() };
        let dir_name = format!("{prefix}-{euid}");
        let xdg_base = std::env::var_os("XDG_RUNTIME_DIR").and_then(|raw| {
            if raw.is_empty() {
                return None;
            }
            let base = PathBuf::from(raw);
            (base.is_absolute() && xdg_runtime_dir_usable(&base)).then_some(base)
        });
        match xdg_base {
            // Private base: squatting the subdir needs this UID,
            // so refusal stays loud (no fallback).
            Some(base) => {
                let dir = base.join(&dir_name);
                ensure_secure_lock_dir(&dir)?;
                dir
            }
            // Shared temp: a squatted primary falls back to an
            // owner-only sibling instead of bricking builds.
            None => ensure_unix_temp_lock_dir(prefix, euid)?,
        }
    };
    #[cfg(all(windows, not(miri)))]
    let dir = std::env::temp_dir().join(format!("{prefix}-{}", windows_lock_user_suffix()));
    #[cfg(not(any(all(unix, not(miri)), all(windows, not(miri)))))]
    let dir = std::env::temp_dir().join(prefix);
    #[cfg(all(windows, not(miri)))]
    ensure_windows_lock_dir(&dir)?;
    Ok(dir.join(format!("{key}.lock")))
}

/// Create `dir` with owner-only permissions, or validate an existing
/// one: shared `/tmp` is sticky world-writable, so another local user
/// could pre-create the predictable per-UID path. Creation races a
/// same-UID peer, so `AlreadyExists` falls through to validation.
#[cfg(all(unix, not(miri)))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn ensure_secure_lock_dir(dir: &Path) -> DiagnosticResult<()> {
    use std::os::unix::fs::DirBuilderExt;
    let euid = unsafe { libc::geteuid() };
    match std::fs::symlink_metadata(dir) {
        Ok(_) => validate_secure_lock_dir(dir, euid),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::DirBuilder::new().mode(0o700).create(dir) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    validate_secure_lock_dir(dir, euid)
                }
                Err(err) => Err(lift_io_err(err)),
            }
        }
        Err(err) => Err(lift_io_err(err)),
    }
}

/// Reject symlink/non-directory/other-owned lock dirs outright; tighten
/// an own dir with broader bits to `0700` (umask-created dirs and
/// previously-loose dirs) and re-verify after the chmod.
#[cfg(all(unix, not(miri)))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn validate_secure_lock_dir(dir: &Path, euid: u32) -> DiagnosticResult<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let md = std::fs::symlink_metadata(dir).map_err(lift_io_err)?;
    if md.file_type().is_symlink() || !md.is_dir() {
        return Err(fs_diag::lock_dir_refused(dir, "is not a real directory"));
    }
    if md.uid() != euid {
        return Err(fs_diag::lock_dir_refused(
            dir,
            &format!("is owned by another user (uid {} != {euid})", md.uid()),
        ));
    }
    if md.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(lift_io_err)?;
        let md = std::fs::symlink_metadata(dir).map_err(lift_io_err)?;
        if md.file_type().is_symlink()
            || !md.is_dir()
            || md.uid() != euid
            || md.permissions().mode() & 0o077 != 0
        {
            return Err(fs_diag::lock_dir_refused(
                dir,
                "could not be secured to owner-only permissions",
            ));
        }
    }
    Ok(())
}

/// Ensure the shared-temp Unix lock dir for `prefix`/`euid`.
///
/// - Primary `<temp>/<prefix>-<euid>` wins when usable.
/// - A refused primary (squatted symlink/file/other-owned dir)
///   falls back to an owner-only sibling instead of failing:
///   the primary name is predictable to every local UID, so
///   refusing outright lets one squat brick all builds.
/// - Fallback order: bounded sorted scan of existing
///   `<prefix>-<euid>-*` siblings (first valid wins, so peer
///   processes converge on one dir), then up to three fresh
///   `0700` creations (`<prefix>-<euid>-<pid>-<n>-<nanos>`).
/// - The original refusal surfaces only when nothing is usable.
#[cfg(all(unix, not(miri)))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn ensure_unix_temp_lock_dir(prefix: &str, euid: u32) -> DiagnosticResult<PathBuf> {
    let base = std::env::temp_dir();
    let primary = base.join(format!("{prefix}-{euid}"));
    let primary_err = match ensure_secure_lock_dir(&primary) {
        Ok(()) => return Ok(primary),
        Err(err) if err.key() == fs_diag::KEY_LOCK_DIR_REFUSED => err,
        Err(err) => return Err(err),
    };
    if let Some(dir) = find_unix_lock_fallback(&base, prefix, euid) {
        return Ok(dir);
    }
    Err(primary_err)
}

/// Discover or create a usable owner-only fallback sibling
/// under `base` for `prefix`/`euid` (see
/// [`ensure_unix_temp_lock_dir`]). `None` when the scan finds
/// nothing valid and fresh creation keeps failing.
#[cfg(all(unix, not(miri)))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn find_unix_lock_fallback(base: &Path, prefix: &str, euid: u32) -> Option<PathBuf> {
    // Bounded scan: sibling names are attacker-fillable, so cap
    // the validations per call regardless of directory size.
    const MAX_SCAN: usize = 256;
    let stem = format!("{prefix}-{euid}-");
    let mut names: Vec<String> = match std::fs::read_dir(base) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.starts_with(&stem).then_some(name)
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort_unstable();
    names.truncate(MAX_SCAN);
    for name in names {
        let candidate = base.join(&name);
        if ensure_secure_lock_dir(&candidate).is_ok() {
            return Some(candidate);
        }
    }
    // Nothing discovered (first victim after a squat, or peer
    // dirs all invalid): create a fresh unpredictable sibling.
    // Later processes discover it via the scan above.
    for _ in 0..3 {
        #[allow(clippy::disallowed_methods)]
        let pid = std::process::id();
        let n = CANDIDATE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let candidate = base.join(format!("{stem}{pid}-{n}-{nanos}"));
        match ensure_secure_lock_dir(&candidate) {
            Ok(()) => return Some(candidate),
            Err(err) if err.key() == fs_diag::KEY_LOCK_DIR_REFUSED => continue,
            Err(_) => return None,
        }
    }
    None
}

/// Whether `XDG_RUNTIME_DIR` is usable as the lock parent: a real
/// (non-symlink) directory owned by the effective UID with no
/// group/other bits. Anything else (unset handled by the caller,
/// relative, loose, other-owned, unreachable) falls back to the
/// system temp dir rather than failing the lock outright.
#[cfg(all(unix, not(miri)))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn xdg_runtime_dir_usable(base: &Path) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let euid = unsafe { libc::geteuid() };
    match std::fs::symlink_metadata(base) {
        Ok(md) => {
            md.is_dir()
                && !md.file_type().is_symlink()
                && md.uid() == euid
                && md.permissions().mode() & 0o077 == 0
        }
        Err(_) => false,
    }
}

/// Per-user suffix for the Windows lock directory.
///
/// - Source: `GetUserNameW` (the logon session's account name).
/// - Never the `USERNAME` env var: any process can set that,
///   which would aim the lock dir at another account's space.
/// - Reduced to plain path-safe characters; `user` on failure.
/// - A squatted directory under another account's name is
///   refused by the reparse/real-dir validation in
///   [`ensure_windows_lock_dir`]; same-account peers share the
///   directory by design (single-user machine semantics).
#[cfg(all(windows, not(miri)))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn windows_lock_user_suffix() -> String {
    use windows_sys::Win32::System::WindowsProgramming::GetUserNameW;
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    let ok = unsafe { GetUserNameW(buf.as_mut_ptr(), &mut len) };
    let raw = if ok != 0 {
        let end = buf.iter().position(|ch| *ch == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    } else {
        String::new()
    };
    let cleaned: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
        .collect();
    if cleaned.is_empty() {
        "user".to_string()
    } else {
        cleaned
    }
}

/// Create the Windows lock `dir`, or validate an existing one:
/// it must be a real directory carrying no reparse point
/// (symlink/junction), refused with the same keyed diagnostic as
/// the Unix squat cases.
#[cfg(all(windows, not(miri)))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn ensure_windows_lock_dir(dir: &Path) -> DiagnosticResult<()> {
    fn validate(dir: &Path) -> DiagnosticResult<()> {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x0000_0400;
        let md = std::fs::symlink_metadata(dir).map_err(lift_io_err)?;
        if md.file_type().is_symlink() || md.file_attributes() & REPARSE_POINT != 0 || !md.is_dir()
        {
            return Err(fs_diag::lock_dir_refused(dir, "is not a real directory"));
        }
        Ok(())
    }
    match std::fs::symlink_metadata(dir) {
        Ok(_) => validate(dir),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => match std::fs::create_dir(dir) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => validate(dir),
            Err(err) => Err(lift_io_err(err)),
        },
        Err(err) => Err(lift_io_err(err)),
    }
}

/// Map one lock-file open failure.
///
/// - Unix `ELOOP` (planted symlink under `O_NOFOLLOW`) becomes
///   the keyed [`crate::diagnostics::lock_file_refused`].
/// - Everything else stays an ordinary I/O failure.
#[cfg(not(miri))]
#[allow(clippy::disallowed_types)]
fn lock_open_error(path: &Path, err: std::io::Error) -> Diagnostic {
    #[cfg(unix)]
    if err.raw_os_error() == Some(libc::ELOOP) {
        return fs_diag::lock_file_refused(path, "is a symlink");
    }
    #[allow(unused_variables)]
    let _ = path;
    lift_io_err(err)
}

/// Take the exclusive advisory lock on `path`.
///
/// - Creates the file (and parents) when needed.
/// - Polls without stealing: a live holder is waited out; a
///   dead holder's lock is already gone.
/// - Read-only existing file falls back to a read-only handle,
///   which still locks on Unix.
/// - Planted link at `path` refuses loudly, never locks the
///   link's target file:
///   - Unix: `O_NOFOLLOW` open, `ELOOP` keyed as
///     [`crate::diagnostics::lock_file_refused`].
///   - Windows: `FILE_FLAG_OPEN_REPARSE_POINT` open, reparse
///     detected by handle attributes, same key.
/// - Under Miri: no-op success (no host lock surface).
#[cfg(not(miri))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub fn lock_file_exclusive(path: &Path) -> DiagnosticResult<FileLock> {
    // Skip parent creation when the lock file already exists: on a
    // read-only mount even `create_dir_all` of an existing tree must
    // not be attempted before the read-only fallback below.
    if !path.exists()
        && let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(lift_io_err)?;
    }
    let mut primary = OpenOptions::new();
    primary.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        primary.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: open a planted link itself
        // so the post-open attribute check below can refuse it
        // instead of locking the target it points at.
        primary.custom_flags(0x0020_0000);
    }
    let file = match primary.open(path) {
        Ok(file) => file,
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            let mut fallback = OpenOptions::new();
            fallback.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                fallback.custom_flags(libc::O_NOFOLLOW);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                fallback.custom_flags(0x0020_0000);
            }
            fallback
                .open(path)
                .map_err(|err| lock_open_error(path, err))?
        }
        Err(err) => return Err(lock_open_error(path, err)),
    };
    // Windows parity with Unix `O_NOFOLLOW`: the open above used
    // `FILE_FLAG_OPEN_REPARSE_POINT`, so a planted link opened
    // itself; refuse it by handle attributes instead of locking
    // the file the link points at.
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        // FILE_ATTRIBUTE_REPARSE_POINT.
        const REPARSE_POINT: u32 = 0x0000_0400;
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        if ok == 0 {
            return Err(lift_io_err(std::io::Error::last_os_error()));
        }
        if info.dwFileAttributes & REPARSE_POINT != 0 {
            return Err(fs_diag::lock_file_refused(path, "is a reparse point"));
        }
    }
    let deadline = std::time::Instant::now() + FILE_LOCK_TIMEOUT;
    loop {
        if try_lock_file(&file)? {
            return Ok(FileLock { _file: Some(file) });
        }
        if std::time::Instant::now() >= deadline {
            return Err(fs_diag::from_anyhow(anyhow::anyhow!(
                "timed out waiting for file lock {}",
                path.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// One non-blocking lock attempt; `Ok(false)` means a live holder owns it.
#[cfg(not(miri))]
#[cfg(unix)]
#[allow(clippy::disallowed_methods)]
fn try_lock_file(file: &File) -> DiagnosticResult<bool> {
    use std::os::unix::io::AsRawFd;
    loop {
        let ret = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if ret == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EWOULDBLOCK) => return Ok(false),
            _ => return Err(lift_io_err(err)),
        }
    }
}

/// One non-blocking lock attempt; `Ok(false)` means a live holder owns it.
#[cfg(not(miri))]
#[cfg(windows)]
#[allow(clippy::disallowed_methods)]
fn try_lock_file(file: &File) -> DiagnosticResult<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Storage::FileSystem::LockFileEx;
    // LOCKFILE_EXCLUSIVE_LOCK (0x2) | LOCKFILE_FAIL_IMMEDIATELY (0x1);
    // ERROR_LOCK_VIOLATION (33) means a live holder owns the range.
    let mut overlapped = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            0x0000_0002 | 0x0000_0001,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if ok != 0 {
        return Ok(true);
    }
    let err = unsafe { GetLastError() };
    if err == 33 {
        Ok(false)
    } else {
        Err(lift_io_err(std::io::Error::from_raw_os_error(err as i32)))
    }
}

/// One non-blocking lock attempt on platforms without an advisory
/// lock: holding the open file is the best available exclusion.
#[cfg(not(miri))]
#[cfg(not(any(unix, windows)))]
fn try_lock_file(_file: &File) -> DiagnosticResult<bool> {
    Ok(true)
}

/// Miri has no host files to lock; the guard always succeeds.
#[cfg(miri)]
#[allow(clippy::disallowed_types)]
pub fn lock_file_exclusive(_path: &Path) -> DiagnosticResult<FileLock> {
    Ok(FileLock { _file: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_user_temp_key_rejects_non_components() {
        for (prefix, key) in [
            ("", "key"),
            ("prefix", ""),
            (".", "key"),
            ("prefix", ".."),
            ("../evil", "key"),
            ("prefix", "a/b"),
            ("pre\\fix", "key"),
        ] {
            assert!(
                lock_user_temp_key(prefix, key).is_err(),
                "must reject prefix={prefix:?} key={key:?}"
            );
        }
    }

    #[cfg(all(unix, not(miri)))]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn unique_lock_test_prefix(tag: &str) -> String {
        format!(
            "oxdock-{tag}-{}-{}",
            std::process::id(),
            CANDIDATE_COUNTER.fetch_add(1, Ordering::SeqCst)
        )
    }

    #[test]
    #[cfg(all(unix, not(miri)))]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn lock_user_temp_key_creates_owner_only_dir() {
        use std::os::unix::fs::MetadataExt;
        let prefix = unique_lock_test_prefix("lockdir");
        let path = lock_user_temp_key(&prefix, "deadbeef").expect("lock path");
        let dir = path.parent().expect("parent");
        let md = std::fs::symlink_metadata(dir).expect("dir metadata");
        assert!(
            !md.file_type().is_symlink() && md.is_dir(),
            "real directory"
        );
        assert_eq!(md.uid(), unsafe { libc::geteuid() }, "owned by euid");
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&md.permissions()) & 0o077,
            0,
            "no group/other bits"
        );
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("deadbeef.lock")
        );
        // Idempotent, and the lock itself takes on the returned path.
        let again = lock_user_temp_key(&prefix, "deadbeef").expect("lock path again");
        assert_eq!(again, path);
        let _lock = lock_file_exclusive(&path).expect("lock");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[cfg(all(unix, not(miri)))]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn lock_user_temp_key_falls_back_when_primary_symlinked() {
        // Shared-temp squat of the predictable primary name must
        // not brick builds: the call succeeds via an owner-only
        // sibling (or the private XDG subdir on hosts that have
        // one), never through the planted link.
        use std::os::unix::fs::MetadataExt;
        let prefix = unique_lock_test_prefix("locklink");
        let euid = unsafe { libc::geteuid() };
        let link = std::env::temp_dir().join(format!("{prefix}-{euid}"));
        let target = GuardedPath::tempdir().expect("tempdir");
        std::os::unix::fs::symlink(target.as_guarded_path().as_path(), &link).expect("symlink");
        let result = lock_user_temp_key(&prefix, "deadbeef");
        let again = lock_user_temp_key(&prefix, "deadbeef");
        let _ = std::fs::remove_file(&link);
        let path = result.expect("squatted primary must fall back, not fail");
        assert_eq!(again.expect("second call"), path, "fallback must converge");
        let dir = path.parent().expect("parent");
        assert_ne!(dir, link.as_path(), "must not use the planted link");
        let md = std::fs::symlink_metadata(dir).expect("dir metadata");
        assert!(
            !md.file_type().is_symlink() && md.is_dir(),
            "fallback must be a real directory"
        );
        assert_eq!(md.uid(), euid, "fallback owned by euid");
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&md.permissions()) & 0o077,
            0,
            "fallback has no group/other bits"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[cfg(all(unix, not(miri)))]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn lock_file_exclusive_refuses_symlink_file() {
        let prefix = unique_lock_test_prefix("lockfile");
        let path = lock_user_temp_key(&prefix, "cafe").expect("lock path");
        let dir = path.parent().expect("parent").to_path_buf();
        let victim = GuardedPath::tempdir().expect("tempdir");
        let victim_file = victim.as_guarded_path().as_path().join("victim.txt");
        std::fs::write(&victim_file, b"untouched").expect("victim");
        std::os::unix::fs::symlink(&victim_file, &path).expect("symlink lock file");
        let result = lock_file_exclusive(&path);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir_all(&dir);
        let err = match result {
            Ok(_) => panic!("O_NOFOLLOW must refuse a symlinked lock file"),
            Err(err) => err,
        };
        assert_eq!(
            err.key(),
            fs_diag::KEY_LOCK_FILE_REFUSED,
            "planted lock-file link must surface the keyed refusal"
        );
        assert_eq!(
            std::fs::read(&victim_file).expect("victim read"),
            b"untouched",
            "victim file must stay untouched"
        );
    }

    #[test]
    fn guarded_path_join_and_parent_round_trip() {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        let child = root.join("child/grandchild").expect("join");
        let parent = child.parent().expect("parent");
        assert_eq!(parent.as_path(), root.as_path().join("child"));
        assert_eq!(child.root(), root.root());
    }

    // Assemble SCAN globs from absolute patterns under a verbatim workspace
    // root (child --root tempdirs canonicalize to `\\?\` on Windows):
    // the pattern must strip to the same plain drive form as the
    // search root, or the glob matches nothing and fragment groups
    // read empty at render. Windows-only: verbatim prefixes only
    // arise from canonicalization there.
    #[test]
    #[cfg(windows)]
    fn glob_verbatim_rooted_absolute_pattern_lists_members() {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        let resolver = PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver");
        let dir = root.join("fragments/sec").expect("join");
        resolver.create_dir_all(&dir).expect("dirs");
        let file = root.join("fragments/sec/a.md.tmpl").expect("join");
        resolver.write_file(&file, b"A").expect("file");
        let canonical = resolver.canonicalize(&root).expect("canonicalize");
        let verbatim = to_forward_slashes(&canonical.as_path().to_string_lossy());
        assert!(
            verbatim.starts_with("//?/"),
            "canonicalized tempdir must carry the verbatim prefix on Windows: {verbatim}"
        );
        let pattern = format!("{verbatim}/fragments/sec/*.md.tmpl");
        let hits = root.glob_paths(&pattern).expect("glob");
        assert_eq!(
            hits.len(),
            1,
            "verbatim-rooted pattern must list the member: {pattern}"
        );
        assert!(
            to_forward_slashes(&hits[0].to_string_lossy()).ends_with("fragments/sec/a.md.tmpl"),
            "unexpected hit: {:?}",
            hits[0]
        );
    }

    #[test]
    fn join_script_matches_join_for_relative_paths() {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        let scripted = root.join_script("sub/step.ox").expect("relative");
        assert_eq!(scripted, root.join("sub/step.ox").expect("join"));
    }

    #[test]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg_attr(
        miri,
        ignore = "asserts host directories are created; blocked under Miri isolation"
    )]
    fn join_script_keeps_root_for_absolute_paths_inside_it() {
        // Absolute entries inside the workspace resolve exactly like
        // their relative spelling (same guard root), so
        // parent-relative IMPORTs (`../shared`) keep resolving no
        // matter how the entry was spelled on the command line.
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        std::fs::create_dir_all(root.as_path().join("sub")).expect("subdir");
        let text = root
            .as_path()
            .join("sub/step.ox")
            .to_string_lossy()
            .into_owned();
        let scripted = root.join_script(&text).expect("absolute inside root");
        assert_eq!(scripted, root.join("sub/step.ox").expect("join"));
        assert_eq!(scripted.root(), root.as_path());
    }

    #[test]
    fn join_script_roots_absolute_paths_at_their_parent() {
        let workspace = GuardedPath::tempdir().expect("tempdir");
        let outside = GuardedPath::tempdir().expect("outside");
        let root = workspace.as_guarded_path().clone();
        let text = outside
            .as_guarded_path()
            .as_path()
            .join("step.ox")
            .to_string_lossy()
            .into_owned();
        let resolved = root.join_script(&text).expect("absolute");
        assert_eq!(resolved.as_path().to_string_lossy(), text);
        assert_eq!(resolved.root(), outside.as_guarded_path().as_path());
    }

    #[test]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg_attr(
        miri,
        ignore = "exercises host filesystem git-root discovery; blocked under Miri isolation"
    )]
    fn join_script_roots_outside_paths_at_their_git_tree() {
        let workspace = GuardedPath::tempdir().expect("tempdir");
        let outside = GuardedPath::tempdir().expect("outside");
        let root = workspace.as_guarded_path().clone();
        let outside_root = outside.as_guarded_path().as_path().to_path_buf();
        std::fs::create_dir_all(outside_root.join(".git")).expect("git marker");
        std::fs::create_dir_all(outside_root.join("sub")).expect("subdir");
        let text = outside_root
            .join("sub")
            .join("step.ox")
            .to_string_lossy()
            .into_owned();
        let resolved = root.join_script(&text).expect("absolute");
        assert_eq!(resolved.root(), outside_root.as_path());
        // Parent-relative imports stay inside the tree root, so a
        // pipeline checkout outside the workspace can still load
        // shared helpers beside the entry directory.
        let shared = resolved
            .parent()
            .expect("parent")
            .join("../shared.oxfile")
            .expect("parent-relative import inside the tree");
        assert_eq!(shared.root(), outside_root.as_path());
    }

    #[test]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg_attr(
        miri,
        ignore = "exercises host filesystem git-root discovery; blocked under Miri isolation"
    )]
    fn join_script_resolves_dotdot_exit_before_git_root_lookup() {
        // Lexical `..` exits the git tree: ancestors of the raw parent
        // visit the git dir lexically, so the lookup must run on the
        // canonical parent, which sits outside the tree entirely.
        let workspace = GuardedPath::tempdir().expect("tempdir");
        let base = GuardedPath::tempdir().expect("outside");
        let root = workspace.as_guarded_path().clone();
        let base_root = base.as_guarded_path().as_path().to_path_buf();
        let git_dir = base_root.join("tree");
        std::fs::create_dir_all(git_dir.join(".git")).expect("git marker");
        std::fs::create_dir_all(base_root.join("sibling")).expect("sibling");
        let text = git_dir
            .join("../sibling/step.ox")
            .to_string_lossy()
            .into_owned();
        let resolved = root.join_script(&text).expect("dotdot exit resolves");
        assert_eq!(resolved.root(), base_root.join("sibling").as_path());
    }

    #[test]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg_attr(
        miri,
        ignore = "exercises host filesystem git-root discovery; blocked under Miri isolation"
    )]
    fn join_script_symlink_inside_git_tree_pointing_out_roots_at_target() {
        // The lexical parent sits inside a git tree, but canonicalizes
        // outside it: the entry must root at the target, not the tree.
        let workspace = GuardedPath::tempdir().expect("tempdir");
        let git_base = GuardedPath::tempdir().expect("git tree");
        let outside = GuardedPath::tempdir().expect("outside");
        let root = workspace.as_guarded_path().clone();
        let git_root = git_base.as_guarded_path().as_path().to_path_buf();
        let outside_root = outside.as_guarded_path().as_path().to_path_buf();
        std::fs::create_dir_all(git_root.join(".git")).expect("git marker");
        if !oxdock_sys_test_utils::can_create_symlinks(workspace.as_guarded_path().as_path()) {
            eprintln!("skipping: symlink creation unavailable on this host");
            return;
        }
        let link = git_root.join("link_out");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside_root, &link).expect("symlink");
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&outside_root, &link).expect("symlink");
        let text = link.join("step.ox").to_string_lossy().into_owned();
        let resolved = root.join_script(&text).expect("symlink out resolves");
        assert_eq!(resolved.root(), outside_root.as_path());
    }

    #[test]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg_attr(
        miri,
        ignore = "exercises host filesystem git-root discovery; blocked under Miri isolation"
    )]
    fn join_script_symlink_outside_pointing_into_git_tree_roots_at_tree() {
        // The lexical parent sits outside any git tree, but
        // canonicalizes into one: the entry must root at the tree so
        // `../` imports across the checkout resolve.
        let workspace = GuardedPath::tempdir().expect("tempdir");
        let git_base = GuardedPath::tempdir().expect("git tree");
        let outside = GuardedPath::tempdir().expect("outside");
        let root = workspace.as_guarded_path().clone();
        let git_root = git_base.as_guarded_path().as_path().to_path_buf();
        let outside_root = outside.as_guarded_path().as_path().to_path_buf();
        std::fs::create_dir_all(git_root.join(".git")).expect("git marker");
        let deep = git_root.join("sub/deep");
        std::fs::create_dir_all(&deep).expect("deep subdir");
        if !oxdock_sys_test_utils::can_create_symlinks(workspace.as_guarded_path().as_path()) {
            eprintln!("skipping: symlink creation unavailable on this host");
            return;
        }
        let link = outside_root.join("pipeline-link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&deep, &link).expect("symlink");
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&deep, &link).expect("symlink");
        let text = link.join("step.ox").to_string_lossy().into_owned();
        let resolved = root.join_script(&text).expect("symlink in resolves");
        assert_eq!(resolved.root(), git_root.as_path());
    }

    #[cfg_attr(
        miri,
        ignore = "asserts host directories are never created; blocked under Miri isolation"
    )]
    #[test]
    fn join_script_missing_parent_fails_without_creating() {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        let missing = root.as_path().join("no-such-dir");
        let text = missing.join("step.ox").to_string_lossy().into_owned();
        let err = root
            .join_script(&text)
            .expect_err("missing parent must fail");
        assert!(err.to_string().contains("script not found"), "{err:?}");
        assert!(
            !missing.exists(),
            "join_script must never materialize parents"
        );
    }

    #[allow(clippy::disallowed_types)]
    #[test]
    fn unguarded_path_join_and_parent_work() {
        let root = UnguardedPath::external("/tmp/oxdock-fs-test");
        let joined = root.join("child").expect("join");
        assert_eq!(
            joined.as_path().to_string_lossy(),
            "/tmp/oxdock-fs-test/child"
        );
        let parent = joined.parent().expect("parent");
        assert_eq!(parent.as_path().to_string_lossy(), "/tmp/oxdock-fs-test");
    }

    #[test]
    fn normalized_path_normalizes_backslashes() {
        // Avoid using a hard-coded Windows drive prefix as the root when
        // running cross-platform tests. Construct a guarded root from a
        // temporary directory and synthesize a path that contains
        // backslashes so `normalized_path` still exercises the
        // backslash-to-forward-slash normalization.
        #[cfg(not(miri))]
        {
            let tmp = GuardedPath::tempdir().expect("tempdir");
            let root_buf = tmp.as_guarded_path().root().to_path_buf();
            let root_display = root_buf.to_string_lossy();

            #[allow(clippy::disallowed_types)]
            let path_with_backslashes =
                std::path::PathBuf::from(format!("{}\\foo\\bar", root_display));
            let guard = GuardedPath::from_guarded_parts(root_buf, path_with_backslashes);
            let normalized = normalized_path(&guard);
            assert!(!normalized.contains('\\'));
            assert!(normalized.contains("foo"));
            assert!(normalized.contains("bar"));
        }

        // Under Miri we don't touch the host filesystem; exercise the
        // normalization helper directly instead.
        #[cfg(miri)]
        {
            let s = r"C:\sandbox\foo\bar";
            let replaced = to_forward_slashes(s);
            assert!(!replaced.contains('\\'));
            assert!(replaced.contains("sandbox"));
            assert!(replaced.contains("foo"));
            assert!(replaced.contains("bar"));
        }
    }

    /// The shared clean-segments core drops empty and `.` segments
    /// from guarded serializations too, while a relative dot path
    /// still binds `.`.
    #[test]
    fn normalized_path_drops_dot_segments() {
        #[cfg(not(miri))]
        {
            let tmp = GuardedPath::tempdir().expect("tempdir");
            let root_buf = tmp.as_guarded_path().root().to_path_buf();
            #[allow(clippy::disallowed_types)]
            let guard = GuardedPath::from_guarded_parts(
                root_buf.clone(),
                std::path::PathBuf::from("./foo/./bar//baz"),
            );
            assert_eq!(normalized_path(&guard), "foo/bar/baz");
            #[allow(clippy::disallowed_types)]
            let dot =
                GuardedPath::from_guarded_parts(root_buf.clone(), std::path::PathBuf::from("."));
            assert_eq!(normalized_path(&dot), ".");
            // Rooted spellings keep their root through the same core:
            // plain, triple-slash, UNC, and drive spellings.
            for (spelling, expected) in [
                ("/", "/"),
                ("/./", "/"),
                ("///foo/./bar", "/foo/bar"),
                ("//server/share/./foo", "//server/share/foo"),
                ("C:/.", "C:/"),
                ("C:/foo/./bar/", "C:/foo/bar"),
                ("C:\\foo\\bar", "C:/foo/bar"),
            ] {
                #[allow(clippy::disallowed_types)]
                let guarded = GuardedPath::from_guarded_parts(
                    root_buf.clone(),
                    std::path::PathBuf::from(spelling),
                );
                assert_eq!(normalized_path(&guarded), expected, "path {spelling:?}");
            }
        }
    }

    #[cfg_attr(
        miri,
        ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
    )]
    #[test]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn cleanup_stale_tempdirs_removes_marked_dirs() {
        #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
        let base = std::env::temp_dir().join("oxdock-cleanup-test");
        #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
        std::fs::create_dir_all(&base).expect("create temp sandbox");

        // Create a tempdir and intentionally leak it to simulate a killed process.
        let mut builder = Builder::new();
        builder.prefix(OXDOCK_TEMP_PREFIX);
        #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
        let tempdir = builder.tempdir_in(&base).expect("tempdir_in");
        let guard = GuardedPath::new_root(tempdir.path()).expect("guarded root");
        write_temp_marker(&guard).expect("marker");
        let lock = write_temp_lock(&guard).expect("lock");
        let temp = GuardedTempDir::new(guard, Some(tempdir), Some(lock), None);
        let path = temp.as_guarded_path().to_path_buf();
        std::mem::forget(temp);

        // Ensure marker exists (already written by tempdir())
        let marker = path.join(OXDOCK_TEMP_MARKER);
        assert!(marker.exists());
        assert!(path.exists());

        // Simulate a dead process by removing the lock so cleanup can reclaim it.
        let lock = path.join(OXDOCK_TEMP_LOCK);
        let _ = std::fs::remove_file(&lock);

        cleanup_marked_tempdirs_in(base.clone()).expect("cleanup");
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(base);
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg_attr(
        miri,
        ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
    )]
    #[test]
    fn cleanup_skips_live_pid_marked_dir() {
        let base = std::env::temp_dir().join("oxdock-cleanup-live-test");
        std::fs::create_dir_all(&base).expect("create base");

        let mut builder = Builder::new();
        builder.prefix(OXDOCK_TEMP_PREFIX);
        let tempdir = builder.tempdir_in(&base).expect("tempdir_in");
        let guard = GuardedPath::new_root(tempdir.path()).expect("guard");
        write_temp_marker(&guard).expect("marker");
        let _lock = write_temp_lock(&guard).expect("lock");
        #[allow(deprecated)]
        let leaked = tempdir.into_path();

        cleanup_marked_tempdirs_in(base.clone()).expect("cleanup");
        assert!(leaked.exists(), "live pid should prevent removal");

        let _ = std::fs::remove_dir_all(&leaked);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn plant_marked_dir(
        base: &std::path::Path,
        name: &str,
        lock_bytes: Option<Vec<u8>>,
        with_marker: bool,
    ) -> std::path::PathBuf {
        let dir = base.join(name);
        std::fs::create_dir_all(&dir).expect("plant dir");
        if with_marker {
            std::fs::write(dir.join(OXDOCK_TEMP_MARKER), b"oxdock-tempdir").expect("marker");
        }
        if let Some(bytes) = lock_bytes {
            std::fs::write(dir.join(OXDOCK_TEMP_LOCK), bytes).expect("lock");
        }
        dir
    }

    /// Pins the full reclaim/skip decision matrix of the stale-tempdir GC,
    /// including the corrupt-lock trade-off: an unreadable/unparseable lock
    /// falls through to RECLAIM because the marker proves ownership and a
    /// crashed writer must stay recoverable (see plan D2).
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg_attr(
        miri,
        ignore = "plants host tempdir fixtures; blocked under Miri isolation"
    )]
    #[test]
    fn cleanup_decision_matrix_pins_reclaim_semantics() {
        let base = std::env::temp_dir().join(format!("oxdock-matrix-{}", std::process::id()));
        std::fs::create_dir_all(&base).expect("sandbox");

        let self_pid = std::process::id();
        let removed: Vec<std::path::PathBuf> = vec![
            plant_marked_dir(&base, "oxdock-empty-lock", Some(Vec::new()), true),
            plant_marked_dir(
                &base,
                "oxdock-garbage-lock",
                Some(b"not-a-pid".to_vec()),
                true,
            ),
            plant_marked_dir(
                &base,
                "oxdock-multiline-lock",
                Some(b"123\n456".to_vec()),
                true,
            ),
            plant_marked_dir(&base, "oxdock-negative-lock", Some(b"-5".to_vec()), true),
            plant_marked_dir(&base, "oxdock-non-utf8-lock", Some(vec![0xff, 0xfe]), true),
            plant_marked_dir(&base, "oxdock-missing-lock", None, true),
        ];
        let kept: Vec<std::path::PathBuf> = vec![
            // Whitespace around a valid live PID still parses and keeps the dir.
            plant_marked_dir(
                &base,
                "oxdock-padded-live-lock",
                Some(format!("\n {self_pid}\n ").into_bytes()),
                true,
            ),
            // Lock present but marker absent: invisible to the sweep by design
            // (this is the invariant the lock-before-marker creation order
            // relies on).
            plant_marked_dir(
                &base,
                "oxdock-locked-unmarked",
                Some(self_pid.to_string().into_bytes()),
                false,
            ),
            // Prefixed non-directory entries are ignored.
            {
                let file = base.join("oxdock-stray-file.txt");
                std::fs::write(&file, b"x").expect("stray file");
                file
            },
            // Unmarked prefixed directory: not provably ours... actually it IS
            // skipped because the marker gate runs first.
            plant_marked_dir(&base, "oxdock-plain-unmarked", None, false),
        ];

        cleanup_marked_tempdirs_in(base.clone()).expect("sweep");

        for path in &removed {
            assert!(!path.exists(), "expected reclaim: {}", path.display());
        }
        for path in &kept {
            assert!(path.exists(), "expected keep: {}", path.display());
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    /// The system's raison d'être: a marked tempdir whose lock names a
    /// genuinely dead (spawned + reaped) owner gets reclaimed.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg_attr(
        miri,
        ignore = "spawns a probe process and touches host tempdirs; blocked under Miri"
    )]
    #[test]
    fn cleanup_reclaims_tempdir_of_reaped_owner() {
        let mut child = {
            #[cfg(windows)]
            {
                std::process::Command::new("cmd")
                    .args(["/C", "exit 0"])
                    .spawn()
                    .expect("spawn probe")
            }
            #[cfg(not(windows))]
            {
                std::process::Command::new("sh")
                    .args(["-c", "exit 0"])
                    .spawn()
                    .expect("spawn probe")
            }
        };
        child.wait().expect("reap probe");
        let dead_pid = child.id();

        let base = std::env::temp_dir().join(format!("oxdock-dead-owner-{}", std::process::id()));
        std::fs::create_dir_all(&base).expect("sandbox");
        let stale = plant_marked_dir(
            &base,
            "oxdock-victim",
            Some(format!("{dead_pid}").into_bytes()),
            true,
        );

        cleanup_marked_tempdirs_in(base.clone()).expect("sweep");
        assert!(!stale.exists(), "tempdir of reaped owner must be reclaimed");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg_attr(miri, ignore = "liveness probing is stubbed to true under Miri")]
    #[test]
    fn is_pid_alive_probes_known_pids() {
        assert!(!is_pid_alive(0), "PID 0 is never a live owner");
        assert!(is_pid_alive(std::process::id()), "own PID must read alive");
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg_attr(miri, ignore = "spawns a probe process; blocked under Miri isolation")]
    #[test]
    fn is_pid_alive_reports_reaped_child_dead() {
        let mut child = {
            #[cfg(windows)]
            {
                std::process::Command::new("cmd")
                    .args(["/C", "exit 0"])
                    .spawn()
                    .expect("spawn probe")
            }
            #[cfg(not(windows))]
            {
                std::process::Command::new("sh")
                    .args(["-c", "exit 0"])
                    .spawn()
                    .expect("spawn probe")
            }
        };
        child.wait().expect("reap probe");
        assert!(
            !is_pid_alive(child.id()),
            "a reaped child's PID must report dead (modulo exotic PID reuse)"
        );
    }

    /// Contract test for what `tempdir_with` actually writes: caller-supplied
    /// builder configuration applies, the marker identifies ownership, and
    /// the lock carries our PID followed by a newline.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg_attr(
        miri,
        ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
    )]
    #[test]
    fn tempdir_with_custom_configurator_writes_marker_and_pid_lock() {
        let temp = GuardedPath::tempdir_with(|builder| {
            builder.prefix("oxdock-contract-");
        })
        .expect("dir");
        let path = temp.as_guarded_path().to_path_buf();

        let name = path
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        assert!(
            name.starts_with("oxdock-contract-"),
            "custom prefix applied: {name}"
        );

        let marker = std::fs::read(path.join(OXDOCK_TEMP_MARKER)).expect("marker readable");
        assert_eq!(marker, b"oxdock-tempdir".to_vec());

        let lock = std::fs::read_to_string(path.join(OXDOCK_TEMP_LOCK)).expect("lock readable");
        assert_eq!(lock, format!("{}\n", std::process::id()));
    }

    /// `into_parts` transfers persistence ownership to the caller: the
    /// directory survives losing the `GuardedTempDir`, and is removed only
    /// when the handed-out `TempDir` itself drops.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg_attr(
        miri,
        ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
    )]
    #[test]
    fn into_parts_transfers_ownership_beyond_guard_drop() {
        let temp = GuardedPath::tempdir().expect("dir");
        let path = temp.as_guarded_path().to_path_buf();

        let (inner, guard) = temp.into_parts();
        drop(guard);

        let inner = inner.expect("host tempdir present");
        assert!(path.exists(), "survives guard drop while persisted");

        drop(inner);
        assert!(!path.exists(), "dropping the TempDir removes it");
    }

    /// Parent-dir patterns never reach traversal: `..` in any component
    /// returns empty before any directory iteration begins.    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg_attr(
        miri,
        ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
    )]
    #[test]
    fn glob_parent_patterns_return_empty_without_traversal() {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        for pattern in ["../", "../*", "a/../../*", "..\\*"] {
            let hits = root.glob_paths(pattern).expect("glob");
            assert!(
                hits.is_empty(),
                "pattern {pattern} must return empty, got {hits:?}"
            );
        }
    }

    /// Normal patterns still list sandbox contents, including names that
    /// merely contain dots (only exact `..` components are rejected).
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    #[cfg_attr(
        miri,
        ignore = "glob traversal needs host filesystem iteration; blocked under Miri isolation"
    )]
    #[test]
    fn glob_lists_sandbox_contents() {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        let resolver =
            crate::PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver");
        for name in ["a.txt", "a..b.txt"] {
            let file = root.join(name).expect("join");
            resolver.write_file(&file, b"data").expect("write");
        }
        let mut hits: Vec<String> = root
            .glob_paths("*.txt")
            .expect("glob")
            .iter()
            .map(|p| p.file_name().expect("name").to_string_lossy().into_owned())
            .collect();
        hits.sort();
        assert_eq!(hits, vec!["a..b.txt".to_string(), "a.txt".to_string()]);
    }

    /// Pure string matching: safe everywhere, including Miri.
    #[test]
    fn glob_pattern_matches_segment_by_segment() {
        let star = GlobPattern::new("crates/*").expect("pattern");
        assert!(star.matches_path("crates/alpha"));
        assert!(!star.matches_path("crates/foo/inner"));
        assert!(!star.matches_path("crates"));
        let recursive = GlobPattern::new("crates/**").expect("pattern");
        assert!(recursive.matches_path("crates/foo/inner"));
        let dotfiles = GlobPattern::new(".*").expect("pattern");
        assert!(dotfiles.matches_path(".hidden"));
        assert!(!dotfiles.matches_path("crates/alpha"));
        assert!(GlobPattern::new("crates/[").is_err());
    }

    /// Pure string transform: safe everywhere, including Miri.
    #[test]
    fn strip_verbatim_prefix_keeps_plain_paths() {
        assert_eq!(strip_verbatim_prefix("C:/a/b"), "C:/a/b");
        assert_eq!(strip_verbatim_prefix("//?/C:/a/b"), "C:/a/b");
        assert_eq!(strip_verbatim_prefix("//?/c:/a/b"), "c:/a/b");
        assert_eq!(strip_verbatim_prefix("//?/UNC/srv/sh"), "//?/UNC/srv/sh");
        assert_eq!(strip_verbatim_prefix("/tmp/x"), "/tmp/x");
        assert_eq!(strip_verbatim_prefix("a/../b"), "a/../b");
        // Non-drive prefixes must not strip: only `[A-Za-z]:/` qualifies.
        assert_eq!(strip_verbatim_prefix("//?/_:/a"), "//?/_:/a");
        assert_eq!(strip_verbatim_prefix("//?/1:/a"), "//?/1:/a");
        assert_eq!(strip_verbatim_prefix("//?/:/a"), "//?/:/a");
    }

    /// The lazy holder reserves nothing observable until `ensure()`: the flag
    /// stays false and `get()` stays `None` across both targets.
    #[test]
    fn lazy_tempdir_defers_creation_until_ensure() {
        let lazy = LazyGuardedTempDir::new();
        assert!(!lazy.is_materialized());
        assert!(lazy.get().is_none());
    }

    /// First `ensure()` materializes exactly once with a stable path; later
    /// calls (and `get()`) observe the same directory. Safe under Miri: the
    /// synthetic path flips from unmaterialized to materialized with no host
    /// filesystem interaction.
    #[test]
    fn lazy_tempdir_ensure_is_idempotent_with_stable_path() {
        let lazy = LazyGuardedTempDir::new();
        let first = lazy.ensure().expect("ensure").clone();
        assert!(lazy.is_materialized());
        assert_eq!(lazy.get(), Some(&first));
        let second = lazy.ensure().expect("re-ensure").clone();
        assert_eq!(first.as_path(), second.as_path());
    }

    /// Native `ensure()` really creates the directory on disk (marker/lock
    /// written by the shared `tempdir` constructor).
    #[cfg(not(miri))]
    #[test]
    fn lazy_tempdir_ensure_creates_directory_on_disk() {
        let lazy = LazyGuardedTempDir::new();
        let path = lazy.ensure().expect("ensure").clone();
        assert!(path.exists(), "materialized snapshot root must exist");
    }

    /// Pure string transform: safe everywhere, including Miri. Roots
    /// stay rooted (`/` and drive prefixes like `C:/`), duplicate
    /// slashes collapse, and a lone segment binds `.`.
    #[test]
    fn path_dir_keeps_roots_and_collapses_slashes() {
        assert!(path_dir("").is_err(), "empty input fails closed");
        for (input, expected) in [
            ("/", "/"),
            ("///", "/"),
            ("\\", "/"),
            ("/a", "/"),
            ("/a/", "/"),
            ("/a/b", "/a"),
            ("C:\\", "C:/"),
            ("C:/", "C:/"),
            ("C:\\foo", "C:/"),
            ("C:/foo/", "C:/"),
            ("C:\\foo\\bar", "C:/foo"),
            ("a", "."),
            ("a/", "."),
            ("a/b", "a"),
            ("a//b//c", "a/b"),
        ] {
            assert_eq!(
                path_dir(input).expect("parent directory"),
                expected,
                "parent of {input:?}"
            );
        }
        let drive_parent = path_dir("C:/foo").expect("drive parent");
        assert_eq!(
            path_rel(&drive_parent, "C:/foo").expect("relativize below drive root"),
            "foo"
        );
        assert_eq!(
            path_dir(&drive_parent).expect("parent of drive root"),
            "C:/"
        );
    }

    /// Directory spellings normalize for comparison: backslashes
    /// become slashes, empty and `.` segments drop (leading roots
    /// drop with them), `..` stays verbatim, empty or all-slash or
    /// all-dot spellings bind the empty string, and a drive segment
    /// stays ordinary text (`C:/` binds `C:`).
    #[test]
    fn normalize_dir_spelling_drops_empty_and_dot_segments() {
        for (input, expected) in [
            ("", ""),
            ("/", ""),
            ("///", ""),
            (".", ""),
            ("./", ""),
            ("/./", ""),
            ("a/b", "a/b"),
            ("a/b/", "a/b"),
            ("a//b//", "a/b"),
            ("./a/b", "a/b"),
            ("a/./b/./c", "a/b/c"),
            ("/a/b/", "a/b"),
            ("a\\b\\", "a/b"),
            ("\\a\\b", "a/b"),
            ("C:\\foo\\bar", "C:/foo/bar"),
            ("../a/./b", "../a/b"),
            ("..\\a", "../a"),
            ("C:\\", "C:"),
            ("\\\\server\\share\\a", "server/share/a"),
        ] {
            assert_eq!(
                normalize_dir_spelling(input),
                expected,
                "normalize {input:?}"
            );
        }
    }

    /// Every root branch splits exactly: plain, triple-slash
    /// collapse, UNC, drive, and relative spellings.
    #[test]
    fn slash_root_splits_each_root_branch() {
        for (input, root, rest) in [
            ("/", "/", ""),
            ("/./", "/", "./"),
            ("///foo/./bar", "/", "foo/./bar"),
            ("//server/share/./foo", "//", "server/share/./foo"),
            ("//", "//", ""),
            ("C:/.", "C:/", "."),
            ("C:/foo/./bar/", "C:/", "foo/./bar/"),
            ("a/b", "", "a/b"),
            ("C:foo", "", "C:foo"),
        ] {
            assert_eq!(slash_root(input), (root, rest), "root of {input:?}");
        }
    }
}
