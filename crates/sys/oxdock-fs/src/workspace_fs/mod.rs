// Workspace-scoped path resolver with guarded file operations.
// Methods are split across submodules by concern (access checks, IO, copy, git, resolve helpers).

use crate::diagnostics as fs_diag;
#[cfg(not(miri))]
use oxdock_diagnostics::Diagnostic;
use oxdock_diagnostics::DiagnosticResult;

use backend::Backend;
use std::sync::{Arc, OnceLock};

// Directory entry carried across the fs trait boundary: one
// constructible shape for host, mock, and synthetic backends
// alike (mock/synthetic listings synthesize entries the host
// `std::fs::DirEntry` cannot be constructed as), with the kind
// pre-resolved by the listing backend (see `synthetic_entry`).

/// Lift a bare `std::io::Error` into the single `from_anyhow` owner
/// (transport via `anyhow::Error::from`, key reclaimed inside).
#[cfg(not(miri))]
fn lift_io_err(err: std::io::Error) -> Diagnostic {
    fs_diag::from_anyhow(anyhow::Error::from(err))
}

#[allow(clippy::disallowed_types)]
mod synthetic_entry {
    use super::EntryKind;
    use std::ffi::OsString;
    use std::io;
    use std::path::PathBuf;

    #[derive(Clone, Copy)]
    pub struct FileType {
        kind: EntryKind,
    }

    impl FileType {
        pub fn is_dir(&self) -> bool {
            matches!(self.kind, EntryKind::Dir)
        }

        pub fn is_file(&self) -> bool {
            matches!(self.kind, EntryKind::File)
        }

        pub fn is_symlink(&self) -> bool {
            matches!(self.kind, EntryKind::Symlink)
        }
    }

    #[derive(Clone)]
    pub struct DirEntry {
        path: PathBuf,
        file_name: OsString,
        file_type: FileType,
    }

    impl DirEntry {
        pub(crate) fn new(path: PathBuf, kind: EntryKind) -> Self {
            let file_name = path
                .file_name()
                .map(|n| n.to_os_string())
                .unwrap_or_default();
            Self {
                path,
                file_name,
                file_type: FileType { kind },
            }
        }

        pub fn path(&self) -> PathBuf {
            self.path.clone()
        }

        pub fn file_name(&self) -> OsString {
            self.file_name.clone()
        }

        pub fn file_type(&self) -> io::Result<FileType> {
            Ok(self.file_type)
        }
    }

    impl std::fmt::Debug for DirEntry {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("DirEntry")
                .field("path", &self.path)
                .finish()
        }
    }

    impl std::fmt::Debug for FileType {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("FileType")
                .field("kind", &self.kind)
                .finish()
        }
    }
}

pub use synthetic_entry::{DirEntry, FileType};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    File,
    Dir,
    /// Link itself, never the target: only returned by no-follow inspection
    /// (`entry_kind_no_follow`). Following `entry_kind` never yields this.
    Symlink,
}

/// Identity of a multiply-linked file, for archive hardlink
/// packing without inode/platform APIs at call sites: Unix
/// `(dev, ino)`, Windows `(volume serial, file index)`, in-memory
/// filesystems `(0, inode id)`. Only reported when the file has
/// more than one link.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct FileLinkId {
    pub volume: u64,
    pub file_id: u128,
}

/// Whether a symlink target is a file or a directory, for
/// platforms whose symlink creation is kind-sensitive (Windows).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SymlinkTargetKind {
    File,
    Dir,
}

/// Reserved session scratch root (issue #131).
///
/// Nested `cargo` inside `RUN` steps shares the host build environment
/// with the OxDock host process itself, so an explicit
/// `CARGO_TARGET_DIR` (script `ENV`, `INHERIT_ENV` from a host that
/// sets it, or a harness bridge) is the supported way to redirect it:
/// without redirection a nested `cargo` writes into the host `target/`
/// directory, risking `Cargo.lock` contention, build deadlocks, and
/// corruption of the host compilation state. The interpreter never
/// synthesizes a value: a host without the variable leaves it absent
/// and `cargo` defaults to `./target` under the child cwd.
///
/// `cargo` natively honors `CARGO_TARGET_DIR` as a global override across
/// every subcommand (`build`, `check`, `test`), so redirecting through this
/// single variable needs no argument injection and no config mutation. Other
/// toolchains need no equivalent: `npm` keeps dependencies in the in-tree
/// `node_modules/` hierarchy, `pip` resolves into virtual environments or
/// site packages, and `go` defaults to user level caches outside the project
/// root. Only `cargo` shares the host build environment with the OxDock host
/// process itself, so only `cargo` needs this documented escape hatch. Non cargo tools
/// follow root selection as usual: under `WORKSPACE LOCAL` their artifacts
/// land in the live tree, under `WORKSPACE SNAPSHOT` in the isolated
/// snapshot directory.
///
/// Opaque by design: the inner guarded root is not exposed, so neither
/// snapshot style `ensure()` creation nor `create_dir_all` can name it.
/// Passing a `CargoScratch` where a `&GuardedPath` is required is a compile
/// error. The only operations are materializing the temp hierarchy for
/// child writes and recording the root in test doubles
/// (`to_path_buf`). The root materializes lazily: construction performs
/// no filesystem I/O, so interpretive-only sessions never touch disk.
#[derive(Clone)]
pub struct CargoScratch {
    root: Arc<LazyGuardedTempDir>,
}

#[allow(clippy::disallowed_types)]
impl std::fmt::Debug for CargoScratch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CargoScratch(..)")
    }
}

#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
impl CargoScratch {
    fn target(&self) -> DiagnosticResult<GuardedPath> {
        self.root.ensure()?.join("target")
    }

    fn tmp(&self) -> DiagnosticResult<GuardedPath> {
        let tmp = self.root.ensure()?.join("tmp")?;
        #[cfg(not(miri))]
        {
            std::fs::create_dir_all(tmp.as_path()).map_err(lift_io_err)?;
        }
        Ok(tmp)
    }

    /// Materialize the scratch hierarchy before spawn: root plus `tmp`
    /// (native; flag flip under Miri). Called in `command_ctx`, the
    /// choke point every real spawn flows through, so seeded
    /// `HOME`/`TMPDIR` paths exist when children write them.
    pub fn ensure_materialized(&self) -> DiagnosticResult<()> {
        self.root.ensure().map(|_| ())?;
        self.tmp().map(|_| ())?;
        Ok(())
    }

    /// Owned raw scratch root for test-double recording. Must never be
    /// created through; it exists so mocks can assert on the value.
    pub fn to_path_buf(&self) -> std::path::PathBuf {
        self.target().map(|t| t.to_path_buf()).unwrap_or_default()
    }
}

/// Reserve a [`CargoScratch`] session root inside the system temp hierarchy.
///
/// Pure lazy reservation: no filesystem I/O on native targets (the root
/// materializes on first subpath access through `LazyGuardedTempDir`).
/// Build outputs stay a managed, guarded location instead of an arbitrary
/// relative string (or the live workspace tree).
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub fn reserve_cargo_scratch() -> DiagnosticResult<CargoScratch> {
    Ok(CargoScratch {
        root: Arc::new(LazyGuardedTempDir::new()),
    })
}

pub mod path;
pub use path::{
    FileLock, GlobPattern, GlobPatternError, GuardedPath, GuardedTempDir, LazyGuardedTempDir,
    lock_file_exclusive, lock_user_temp_key,
};
pub use path::{
    command_path, embed_path, join_native, normalize_dir_spelling, normalized_path, path_base,
    path_dir, path_rel, to_forward_slashes,
};
pub(crate) mod cache;
pub(crate) mod io;
pub use io::SpillFile;

#[allow(clippy::disallowed_types)]
pub use path::UnguardedPath;

pub mod policy;
pub use policy::{GuardPolicy, PolicyPath};

pub mod git;

#[allow(clippy::disallowed_types)]
use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub(crate) enum AccessMode {
    Read,
    Write,
}

impl AccessMode {
    fn name(&self) -> &'static str {
        match self {
            AccessMode::Read => "READ",
            AccessMode::Write => "WRITE",
        }
    }
}

/// Which workspace root the resolver currently addresses (issue #131, extended by issue #163).
/// `WORKSPACE SNAPSHOT` selects the lazily-created snapshot dir, `WORKSPACE
/// LOCAL` selects the build context, `WORKSPACE CACHE` selects the
/// persistent per-project cache dir, and `WORKSPACE SYSTEM` bypasses
/// root-prefix containment entirely. Mutated only through the `&mut` switch
/// methods; resolution itself stays `&self`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CurrentRoot {
    Snapshot,
    Local,
    Cache,
    System,
}

/// COPY source root selected by `COPY --from-workspace` (issue #163).
/// Mirrors `oxdock_parser::WorkspaceTarget` without pulling the parser
/// into this leaf crate: `oxdock-core` maps between them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopySourceRoot {
    Snapshot,
    Local,
    Cache,
    System,
}

/// Four-way workspace selector plus the cache flavor, for exact
/// save/restore through scope push/pop and module-context reset.
/// Unlike re-deriving selection from a saved path, this round-trips
/// the applied selection itself, so restores can never misread a
/// recomputed guard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceSelection {
    Snapshot,
    Local,
    Cache { local: bool },
    System,
}

/// Cross-clone synchronized snapshot backing (issue #131). Fork clones share
/// the same `Arc<SharedSnapshot>`, so the first snapshot-targeted choke point
/// on any clone materializes the ONE physical directory and every clone
/// observes it through `concrete` without per-clone remapping.
pub(crate) struct SharedSnapshot {
    lazy: Arc<LazyGuardedTempDir>,
    concrete: OnceLock<GuardedPath>,
}

impl SharedSnapshot {
    fn new() -> Self {
        Self {
            lazy: Arc::new(LazyGuardedTempDir::new()),
            concrete: OnceLock::new(),
        }
    }
}

/// Resolves and validates filesystem paths within a confined workspace and build context.
#[derive(Clone)]
pub struct PathResolver {
    /// Snapshot root anchor: the virtual (never created) lexical base while
    /// pending on native, the reserved synthetic path on Miri, the eager
    /// snapshot root for legacy constructors. Never mutated after
    /// construction and never passed to a syscall (see `effective_root`).
    root: GuardedPath,
    current: CurrentRoot,
    shared: Arc<SharedSnapshot>,
    build_context: GuardedPath,
    workspace_root: Option<GuardedPath>,
    backend: Backend,
    /// Persistent cache guard (issue #163): self-rooted at the project cache
    /// group directory, OS-native or project-local per `cache_local`. Built
    /// with no filesystem I/O; the directory is created on first
    /// cache-targeted resolve through `ensure_cache`. Always reflects the
    /// current flavor, so selection restore keeps working.
    cache_guard: GuardedPath,
    /// Application identity for the OS-native cache root, resolved once at
    /// construction (explicit builder argument over the auto-detect chain).
    cache_app: String,
    /// True while the project-local (`<project>/.cache`) flavor is
    /// selected (`WORKSPACE CACHE --local`).
    cache_local: bool,
    /// Display-only SYSTEM base (issue #163): self-rooted at the filesystem
    /// anchor of the build context (`/` on Unix, the drive or UNC share on
    /// Windows). Never used for containment: SYSTEM resolution bypasses
    /// root-prefix checks and anchors each result at its own anchor.
    system_anchor: GuardedPath,
}

impl PathResolver {
    /// Build a resolver rooted at `CARGO_MANIFEST_DIR`, using that same
    /// directory as the build context. This centralizes env lookup and path
    /// creation so callers avoid ad-hoc path construction.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub fn from_manifest_env() -> DiagnosticResult<Self> {
        let manifest_dir = std::env::var(crate::env::cargo::MANIFEST_DIR)
            .map_err(|e| fs_diag::manifest_dir_missing(&e))?;
        let path = Path::new(&manifest_dir);
        Self::new(path, path)
    }

    #[allow(clippy::disallowed_types)]
    pub fn new(root: &Path, build_context: &Path) -> DiagnosticResult<Self> {
        let root_guard = GuardedPath::new_root(root)?;
        let build_guard = GuardedPath::new_root(build_context)?;
        Self::from_eager_roots(root_guard, build_guard)
    }

    pub fn new_guarded(root: GuardedPath, build_context: GuardedPath) -> DiagnosticResult<Self> {
        Self::from_eager_roots(root, build_context)
    }

    /// Shared eager-constructor core: the given root is already a real
    /// directory, so it is published as the concrete snapshot root up front
    /// and resolution never triggers lazy creation (legacy behavior kept).
    fn from_eager_roots(root: GuardedPath, build_context: GuardedPath) -> DiagnosticResult<Self> {
        let backend = Backend::new(&root, &build_context)?;
        let shared = Arc::new(SharedSnapshot::new());
        let _ = shared.concrete.set(root.clone());
        Ok(Self {
            system_anchor: Self::system_anchor_for(&build_context),
            cache_guard: cache::cache_guard_for(None),
            cache_app: cache::auto_detect_app_name(None),
            cache_local: false,
            root,
            current: CurrentRoot::Snapshot,
            shared,
            build_context,
            workspace_root: None,
            backend,
        })
    }

    /// Build a resolver whose snapshot root starts pending: no directory is
    /// created until the first snapshot-targeted resolution (issue #131).
    /// The build context (local root) is used as-is.
    pub fn new_lazy(build_context: GuardedPath) -> DiagnosticResult<Self> {
        let shared = Arc::new(SharedSnapshot::new());
        #[cfg(not(miri))]
        let root = virtual_snapshot_anchor();
        #[cfg(miri)]
        let root = shared
            .lazy
            .reserved_path()
            .expect("miri lazy holder reserves its synthetic path at construction");
        let backend = Backend::new(&root, &build_context)?;
        Ok(Self {
            system_anchor: Self::system_anchor_for(&build_context),
            cache_guard: cache::cache_guard_for(None),
            cache_app: cache::auto_detect_app_name(None),
            cache_local: false,
            root,
            current: CurrentRoot::Snapshot,
            shared,
            build_context,
            workspace_root: None,
            backend,
        })
    }

    /// Override the cache application identity after construction (issue
    /// #163). Recomputes the cache guard with no filesystem I/O; pass the
    /// consuming application's name (for example its crate name) so the
    /// persistent cache is namespaced per project. Entry points that
    /// know their identity should prefer this over the auto-detected chain.
    pub fn with_cache_app(mut self, app: &str) -> Self {
        self.cache_app = cache::sanitize_app_name(app);
        self.refresh_cache_guard();
        self
    }

    /// Mutating form of `with_cache_app`.
    pub fn set_cache_app(&mut self, app: &str) {
        self.cache_app = cache::sanitize_app_name(app);
        self.refresh_cache_guard();
    }

    /// Recompute the cache guard for the current flavor with no filesystem
    /// I/O. The local flavor anchors at the workspace root (falling back
    /// to the build context when no workspace root is set yet); the
    /// OS-native flavor derives from the stored application identity.
    fn refresh_cache_guard(&mut self) {
        if self.cache_local {
            let anchor = self
                .workspace_root
                .as_ref()
                .unwrap_or(&self.build_context)
                .clone();
            self.cache_guard = cache::cache_guard_for_local(&anchor);
        } else {
            self.cache_guard = cache::cache_guard_for(Some(self.cache_app.as_str()));
        }
    }

    /// Display-only SYSTEM base for a build context: self-rooted at the
    /// filesystem anchor of the context path. Never used for containment.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn system_anchor_for(build_context: &GuardedPath) -> GuardedPath {
        let anchor = cache::system_anchor(build_context.as_path());
        let anchor = if anchor.as_os_str().is_empty() {
            build_context.as_path().to_path_buf()
        } else {
            anchor
        };
        GuardedPath::from_guarded_parts(anchor.clone(), anchor)
    }

    /// Share ownership of the snapshot backing dir (execution results, shell
    /// entry materialization). The directory lives as long as the last clone.
    pub fn snapshot_handle(&self) -> Arc<LazyGuardedTempDir> {
        Arc::clone(&self.shared.lazy)
    }

    /// The root currently in force for guard checks and I/O: the build
    /// context while local, the shared concrete snapshot root once
    /// materialized, otherwise the (never created) virtual anchor. The anchor
    /// only ever feeds lexical joins and the pending display. Never a
    /// syscall, because every snapshot-targeted choke point materializes
    /// before any guard or I/O runs.
    /// The cache guard feeds lexical joins until the first cache-targeted
    /// choke point ensures its directory. The system anchor is display-only
    /// and never feeds containment: SYSTEM resolution bypasses root-prefix
    /// checks (issue #163).
    pub(crate) fn effective_root(&self) -> &GuardedPath {
        match self.current {
            CurrentRoot::Local => &self.build_context,
            CurrentRoot::Snapshot => self.shared.concrete.get().unwrap_or(&self.root),
            CurrentRoot::Cache => &self.cache_guard,
            CurrentRoot::System => &self.system_anchor,
        }
    }

    /// The never-created virtual anchor (native) for lexical fail-closed
    /// checks. Never passed to a syscall.
    #[allow(clippy::disallowed_types)]
    pub(crate) fn anchor_path(&self) -> &Path {
        self.root.as_path()
    }

    /// Choke point (issue #131): the single place that may demand a concrete
    /// snapshot path. Returns the cross-clone shared concrete root,
    /// materializing exactly once on first call. Callers must invoke this
    /// before any join/guard/I/O when snapshot-targeted.
    pub(crate) fn snapshot_concrete(&self) -> DiagnosticResult<&GuardedPath> {
        if let Some(concrete) = self.shared.concrete.get() {
            return Ok(concrete);
        }
        let live = self.shared.lazy.ensure()?;
        let _ = self.shared.concrete.set(live.clone());
        Ok(self
            .shared
            .concrete
            .get()
            .expect("snapshot concrete published by choke point"))
    }

    /// Rebase a possibly anchor-rooted `cwd` onto the shared concrete root.
    /// Snapshot-targeted callers must route `cwd` through here first: it
    /// materializes when needed, passes through already-concrete paths, and
    /// performs purely lexical prefix surgery otherwise (no creation).
    /// Local callers pass through untouched.
    fn rebased_cwd(&self, cwd: &GuardedPath) -> DiagnosticResult<GuardedPath> {
        if !matches!(self.current, CurrentRoot::Snapshot) {
            return Ok(cwd.clone());
        }
        let concrete = self.snapshot_concrete()?;
        if cwd.root() == concrete.root() {
            return Ok(cwd.clone());
        }
        let rel = cwd
            .as_path()
            .strip_prefix(self.root.as_path())
            .map_err(|_| fs_diag::cwd_outside_snapshot_root(cwd))?;
        GuardedPath::new(concrete.root(), &concrete.as_path().join(rel))
    }

    /// Select the snapshot root without touching the disk (`WORKSPACE
    /// SNAPSHOT`). The pending anchor serves lexical joins until the first
    /// snapshot-targeted choke point swaps in the concrete root.
    pub fn switch_to_snapshot(&mut self) {
        self.current = CurrentRoot::Snapshot;
    }

    /// Select the local (build-context) root (`WORKSPACE LOCAL`). Never
    /// touches the snapshot handle.
    pub fn switch_to_local(&mut self) {
        self.current = CurrentRoot::Local;
    }

    /// Selection last applied through `switch_to_*`, for exact
    /// save/restore through scope push/pop and module-context reset.
    pub fn selection(&self) -> WorkspaceSelection {
        match self.current {
            CurrentRoot::Snapshot => WorkspaceSelection::Snapshot,
            CurrentRoot::Local => WorkspaceSelection::Local,
            CurrentRoot::Cache => WorkspaceSelection::Cache {
                local: self.cache_local,
            },
            CurrentRoot::System => WorkspaceSelection::System,
        }
    }

    /// Restore a selection previously read from [`Self::selection`].
    /// Equivalent to re-running the matching `switch_to_*`; the cache
    /// guard recomputes purely, so no saved path can go stale.
    pub fn restore_selection(&mut self, selection: WorkspaceSelection) {
        match selection {
            WorkspaceSelection::Snapshot => self.switch_to_snapshot(),
            WorkspaceSelection::Local => self.switch_to_local(),
            WorkspaceSelection::Cache { local } => self.switch_to_cache(local),
            WorkspaceSelection::System => self.switch_to_system(),
        }
    }

    /// Select the persistent cache root (`WORKSPACE CACHE`, issue #163).
    /// With `local`, the cache lives in the project tree
    /// (`<workspace-root>/.cache/workspace`, falling back to the build
    /// context when no workspace root is set); otherwise it lives under
    /// the OS per-user cache. Never deletes: the directory is created on
    /// first cache-targeted resolve and survives restarts. No disk I/O
    /// here; the guard is recomputed so scope restore keeps working.
    pub fn switch_to_cache(&mut self, local: bool) {
        self.cache_local = local;
        self.refresh_cache_guard();
        self.current = CurrentRoot::Cache;
    }

    /// Select full filesystem access (`WORKSPACE SYSTEM`). No disk I/O and
    /// no confinement: resolution bypasses root-prefix checks (issue #163).
    pub fn switch_to_system(&mut self) {
        self.current = CurrentRoot::System;
    }

    /// True while the cache root is selected.
    pub(crate) fn is_cache(&self) -> bool {
        matches!(self.current, CurrentRoot::Cache)
    }

    /// True while full filesystem access is selected.
    pub(crate) fn is_system(&self) -> bool {
        matches!(self.current, CurrentRoot::System)
    }

    /// Choke point for cache-targeted resolution (issue #163): ensures the
    /// persistent cache directory exists (creation only, never eviction)
    /// and returns its guard. Idempotent; safe to call on every resolve.
    /// Ensures the project root, not the guard itself: `ensure_cache_dir`
    /// appends the group segment, and the guard already carries it.
    pub(crate) fn ensure_cache(&self) -> DiagnosticResult<GuardedPath> {
        let root = self
            .cache_guard
            .as_path()
            .parent()
            .ok_or_else(|| fs_diag::cache_guard_no_parent(&self.cache_guard))?;
        cache::ensure_cache_dir(root)?;
        Ok(self.cache_guard.clone())
    }

    /// Entry working directory for `WORKSPACE SYSTEM` (issue #163). The
    /// never-created snapshot anchor must not leak into unconfined
    /// resolution (which would create it as a side effect), so an
    /// anchor-rooted `cwd` is rebased onto the shared concrete root when
    /// materialized and reset to the system anchor otherwise. Every other
    /// `cwd` passes through untouched so relative paths keep working from
    /// where the script already was. Nested (not let-chained): this crate
    /// carries no MSRV pin.
    #[allow(clippy::collapsible_if)]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub fn system_entry_cwd(&self, cwd: &GuardedPath) -> GuardedPath {
        if !cwd.as_path().starts_with(self.anchor_path()) {
            return cwd.clone();
        }
        if let Some(concrete) = self.shared.concrete.get() {
            if let Ok(rel) = cwd.as_path().strip_prefix(self.anchor_path()) {
                return GuardedPath::from_guarded_parts(
                    concrete.root().to_path_buf(),
                    concrete.as_path().join(rel),
                );
            }
        }
        self.system_anchor.clone()
    }

    /// True while snapshot-selected but with no concrete root published yet
    /// (drives the pending display sentinel defined as
    /// `oxdock_core::SNAPSHOT_PENDING_DISPLAY`). Keyed off the
    /// shared concrete publication. Eager constructors pre-publish their
    /// root, so they never read pending. Never off the lazy flag alone.
    pub fn is_snapshot_pending(&self) -> bool {
        matches!(self.current, CurrentRoot::Snapshot) && self.shared.concrete.get().is_none()
    }

    /// Map a possibly anchor-rooted path onto the shared concrete root when
    /// materialized; otherwise return it unchanged. Best-effort convergence
    /// for final-cwd reporting and display. Never creates.
    pub fn concretize_cwd(&self, cwd: &GuardedPath) -> GuardedPath {
        if !matches!(self.current, CurrentRoot::Snapshot) {
            return cwd.clone();
        }
        let Some(concrete) = self.shared.concrete.get() else {
            return cwd.clone();
        };
        if cwd.root() == concrete.root() {
            return cwd.clone();
        }
        cwd.as_path()
            .strip_prefix(self.root.as_path())
            .ok()
            .and_then(|rel| GuardedPath::new(concrete.root(), &concrete.as_path().join(rel)).ok())
            .unwrap_or_else(|| cwd.clone())
    }

    pub fn root(&self) -> &GuardedPath {
        self.effective_root()
    }

    pub fn build_context(&self) -> &GuardedPath {
        &self.build_context
    }

    pub fn workspace_root(&self) -> Option<&GuardedPath> {
        self.workspace_root.as_ref()
    }

    pub fn set_workspace_root(&mut self, root: GuardedPath) {
        self.workspace_root = Some(root);
    }

    /// Replace the build context (local root) before execution starts. Used by
    /// test harnesses that select the context per case. Safe for both
    /// backends: the native backend is stateless and the Miri backend keys
    /// build state by role, not by path. Must not be called mid-run.
    pub fn set_build_context(&mut self, build_context: GuardedPath) {
        self.build_context = build_context;
    }
}

/// Display-only lexical base for the pending snapshot root (native only).
/// Never created, opened, or followed: it feeds purely in-memory joins until
/// the choke point swaps in the atomically-created concrete root, and
/// pending-state display renders the `oxdock_core::SNAPSHOT_PENDING_DISPLAY`
/// sentinel instead of this value.
/// Squatting it gains an attacker nothing. No syscall of ours ever names it.
#[cfg(not(miri))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn virtual_snapshot_anchor() -> GuardedPath {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ANCHOR_COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = ANCHOR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let leaf = format!("oxdock-pending-{}-{id}", std::process::id());
    let abs = std::env::temp_dir().join(leaf);
    GuardedPath::from_guarded_parts(abs.clone(), abs)
}
pub(crate) mod access;
mod backend;
mod copy;
mod install;
mod resolve;
use access::guard_path;

#[cfg(feature = "mock-fs")]
pub mod mock;
