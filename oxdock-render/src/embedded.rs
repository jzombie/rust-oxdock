//! Embedded pipeline files: the binary's scripts, served from memory.
//!
//! The pipeline entry plus every default lifecycle file lives in the
//! binary via `include_bytes!` and is served from memory through this
//! filesystem wrapper, so consumer repos never receive pipeline files
//! on disk. What runs is always the binary's version: no written
//! copies exist that could rot. An on-disk file shadowing an embedded
//! path is ignored; `warn_on_shadowed_dist` names it so repos
//! carrying stale copies from older releases know to delete them.

use oxdock_diagnostics::DiagnosticResult;

use crate::diagnostics as render_diag;
#[allow(clippy::disallowed_types)]
use oxdock_fs::UnguardedPath;
use oxdock_fs::{
    CopySourceRoot, DirEntry, EntryKind, FileLinkId, GuardedPath, PathResolver, SymlinkTargetKind,
    WorkspaceFs, WorkspaceSelection, to_forward_slashes,
};

/// Pipeline files the binary carries: entry, renderer, stage order,
/// shared types, and the default hook set, keyed by workspace-relative
/// path. Served from memory (see [`EmbeddedFiles`]), never written to disk.
const DIST: &[(&str, &[u8])] = &[
    ("oxdock-render/src/run.oxfile", include_bytes!("run.oxfile")),
    (
        "oxdock-render/src/render.oxfile",
        include_bytes!("render.oxfile"),
    ),
    (
        "oxdock-render/src/stages.oxfile",
        include_bytes!("stages.oxfile"),
    ),
    (
        "oxdock-render/src/types.oxfile",
        include_bytes!("types.oxfile"),
    ),
    (
        "oxdock-render/src/lifecycle/scanner.oxfile",
        include_bytes!("lifecycle/scanner.oxfile"),
    ),
    (
        "oxdock-render/src/lifecycle/generic.oxfile",
        include_bytes!("lifecycle/generic.oxfile"),
    ),
    (
        "oxdock-render/src/lifecycle/oxdock.oxfile",
        include_bytes!("lifecycle/oxdock.oxfile"),
    ),
];

/// Embedded bytes for a workspace-relative dist path, if it names one.
fn embedded(rel: &str) -> Option<&'static [u8]> {
    DIST.iter()
        .find_map(|(path, bytes)| (*path == rel).then_some(*bytes))
}

/// Whether a workspace-relative path names an embedded virtual entry:
/// a dist file itself or a directory prefix of one.
fn is_embedded_rel(rel: &str) -> bool {
    DIST.iter().any(|(path, _)| {
        *path == rel
            || path
                .strip_prefix(rel)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Embedded pipeline bytes for a guarded path, when it names a dist file.
fn embedded_for(path: &GuardedPath) -> Option<&'static [u8]> {
    let rel = path.as_path().strip_prefix(path.root()).ok()?;
    let rel = to_forward_slashes(&rel.to_string_lossy());
    embedded(rel.as_str())
}

/// Filesystem wrapper serving the binary's embedded pipeline files
/// from memory: reads (`read_file`, `open_read`, `read_to_string`)
/// and `entry_kind` of dist paths return the embedded bytes/status
/// even when the disk holds a stale copy or nothing at all. `metadata`
/// and `canonicalize` intentionally delegate to disk: drift detection
/// (`shadowed_dist_paths`) runs on the raw resolver, never this
/// wrapper, so those probes must see disk truth, not the virtual
/// file. Everything else delegates to the inner resolver, so
/// consumer trees stay free of pipeline files.
#[derive(Clone)]
pub(crate) struct EmbeddedFiles {
    inner: PathResolver,
}

impl EmbeddedFiles {
    /// Wrap a configured resolver; the wrapper serves dist paths.
    pub(crate) fn new(inner: PathResolver) -> Self {
        Self { inner }
    }
}

/// Workspace-relative dist paths whose on-disk copies differ from the
/// embedded bytes: they are ignored (the embedded copy wins), and
/// repos carrying stale copies from older releases use this list to
/// find what to delete. Missing files and byte-identical copies are
/// never listed, so only real drift shows up.
pub(crate) fn shadowed_dist_paths(resolver: &PathResolver, root: &GuardedPath) -> Vec<String> {
    let mut stale = Vec::new();
    for (rel, bytes) in DIST {
        let path = match root.join(rel) {
            Ok(path) => path,
            Err(_) => continue,
        };
        // Existence and length first: only read the file when a
        // byte-for-byte comparison is actually needed. `file_len`
        // answers from stat where the backend can stat and reports
        // unsupported where it cannot (synthetic and mock
        // filesystems), so the native size fast-path stays while
        // those backends read bytes instead. A length hit with an
        // unreadable file (directory shadowing a file path,
        // permission error) counts as drift: the disk entry cannot be
        // the embedded bytes. A broken symlink has no target for
        // stat (which follows links) but still shadows the path:
        // `entry_kind_no_follow` sees the link itself, so that case
        // counts as drift instead of silently passing as missing.
        let differs = match resolver.file_len(&path) {
            Err(_) => resolver.entry_kind_no_follow(&path).is_ok(),
            Ok(Some(len)) if len as usize != bytes.len() => true,
            Ok(_) => match resolver.read_file(&path) {
                Ok(disk) => disk.as_slice() != *bytes,
                Err(_) => true,
            },
        };
        if differs {
            stale.push((*rel).to_string());
        }
    }
    stale
}

/// Warn about on-disk files shadowing embedded dist paths: they are
/// ignored (the embedded copy is authoritative), and deleting them
/// silences the warning. Repos provisioned by older releases use this
/// to find their stale copies.
pub(crate) fn warn_on_shadowed_dist(resolver: &PathResolver, root: &GuardedPath) {
    for rel in shadowed_dist_paths(resolver, root) {
        eprintln!(
            "render: ignoring on-disk '{rel}' (it differs from this binary's embedded pipeline, which is authoritative); delete it to silence this warning"
        );
    }
}

impl WorkspaceFs for EmbeddedFiles {
    fn canonicalize(&self, path: &GuardedPath) -> DiagnosticResult<GuardedPath> {
        self.inner.canonicalize(path)
    }

    #[allow(clippy::disallowed_types)]
    fn metadata(&self, path: &GuardedPath) -> DiagnosticResult<std::fs::Metadata> {
        self.inner.metadata(path)
    }

    #[allow(clippy::disallowed_types)]
    fn metadata_unguarded(&self, path: &UnguardedPath) -> DiagnosticResult<std::fs::Metadata> {
        self.inner.metadata_unguarded(path)
    }

    fn root(&self) -> &GuardedPath {
        self.inner.root()
    }

    fn workspace_root(&self) -> Option<&GuardedPath> {
        self.inner.workspace_root()
    }

    fn build_context(&self) -> &GuardedPath {
        self.inner.build_context()
    }

    fn selection(&self) -> WorkspaceSelection {
        self.inner.selection()
    }

    fn restore_selection(&mut self, selection: WorkspaceSelection) {
        self.inner.restore_selection(selection)
    }

    fn switch_to_snapshot(&mut self) {
        self.inner.switch_to_snapshot()
    }

    fn switch_to_local(&mut self) {
        self.inner.switch_to_local()
    }

    fn switch_to_cache(&mut self, local: bool) {
        self.inner.switch_to_cache(local)
    }

    fn switch_to_system(&mut self) {
        self.inner.switch_to_system()
    }

    fn system_entry_cwd(&self, cwd: &GuardedPath) -> GuardedPath {
        self.inner.system_entry_cwd(cwd)
    }

    fn is_snapshot_pending(&self) -> bool {
        self.inner.is_snapshot_pending()
    }

    fn concretize_cwd(&self, cwd: &GuardedPath) -> GuardedPath {
        self.inner.concretize_cwd(cwd)
    }

    fn read_file(&self, path: &GuardedPath) -> DiagnosticResult<Vec<u8>> {
        if let Some(bytes) = embedded_for(path) {
            return Ok(bytes.to_vec());
        }
        self.inner.read_file(path)
    }

    #[allow(clippy::disallowed_types)]
    fn read_file_unguarded(&self, path: &UnguardedPath) -> DiagnosticResult<Vec<u8>> {
        self.inner.read_file_unguarded(path)
    }

    fn open_read(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Read + Send>> {
        if let Some(bytes) = embedded_for(path) {
            return Ok(Box::new(std::io::Cursor::new(bytes)));
        }
        self.inner.open_read(path)
    }

    fn open_write(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        self.inner.open_write(path)
    }

    fn open_append(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        self.inner.open_append(path)
    }

    fn open_read_nofollow(
        &self,
        path: &GuardedPath,
        expected_root: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Read + Send>> {
        if let Some(bytes) = embedded_for(path) {
            return Ok(Box::new(std::io::Cursor::new(bytes)));
        }
        self.inner.open_read_nofollow(path, expected_root)
    }

    fn open_write_nofollow(
        &self,
        path: &GuardedPath,
        expected_root: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        self.inner.open_write_nofollow(path, expected_root)
    }

    fn read_to_string(&self, path: &GuardedPath) -> DiagnosticResult<String> {
        if let Some(bytes) = embedded_for(path) {
            return String::from_utf8(bytes.to_vec()).map_err(|_| render_diag::embedded_not_utf8());
        }
        self.inner.read_to_string(path)
    }

    #[allow(clippy::disallowed_types)]
    fn read_to_string_unguarded(&self, path: &UnguardedPath) -> DiagnosticResult<String> {
        self.inner.read_to_string_unguarded(path)
    }

    fn read_dir_entries(&self, path: &GuardedPath) -> DiagnosticResult<Vec<DirEntry>> {
        self.inner.read_dir_entries(path)
    }

    #[allow(clippy::disallowed_types)]
    fn read_dir_entries_unguarded(&self, path: &UnguardedPath) -> DiagnosticResult<Vec<DirEntry>> {
        self.inner.read_dir_entries_unguarded(path)
    }

    fn write_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()> {
        self.inner.write_file(path, contents)
    }

    #[allow(clippy::disallowed_types)]
    fn write_file_unguarded(&self, path: &UnguardedPath, contents: &[u8]) -> DiagnosticResult<()> {
        self.inner.write_file_unguarded(path, contents)
    }

    fn append_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()> {
        self.inner.append_file(path, contents)
    }

    #[allow(clippy::disallowed_types)]
    fn append_file_unguarded(&self, path: &UnguardedPath, contents: &[u8]) -> DiagnosticResult<()> {
        self.inner.append_file_unguarded(path, contents)
    }

    fn create_dir_all(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        self.inner.create_dir_all(path)
    }

    #[allow(clippy::disallowed_types)]
    fn create_dir_all_unguarded(&self, path: &UnguardedPath) -> DiagnosticResult<()> {
        self.inner.create_dir_all_unguarded(path)
    }

    fn ensure_parent_dir(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        self.inner.ensure_parent_dir(path)
    }

    fn remove_file(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        self.inner.remove_file(path)
    }

    #[allow(clippy::disallowed_types)]
    fn remove_file_unguarded(&self, path: &UnguardedPath) -> DiagnosticResult<()> {
        self.inner.remove_file_unguarded(path)
    }

    fn remove_dir_all(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        self.inner.remove_dir_all(path)
    }

    #[allow(clippy::disallowed_types)]
    fn remove_dir_all_unguarded(&self, path: &UnguardedPath) -> DiagnosticResult<()> {
        self.inner.remove_dir_all_unguarded(path)
    }

    fn remove_empty_dir(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        self.inner.remove_empty_dir(path)
    }

    fn remove_link_if_symlink(&self, cwd: &GuardedPath, rel: &str) -> DiagnosticResult<bool> {
        self.inner.remove_link_if_symlink(cwd, rel)
    }

    fn copy_file(&self, src: &GuardedPath, dst: &GuardedPath) -> DiagnosticResult<u64> {
        self.inner.copy_file(src, dst)
    }

    #[allow(clippy::disallowed_types)]
    fn copy_file_unguarded(
        &self,
        src: &UnguardedPath,
        dst: &UnguardedPath,
    ) -> DiagnosticResult<u64> {
        self.inner.copy_file_unguarded(src, dst)
    }

    #[allow(clippy::disallowed_types)]
    fn copy_file_from_unguarded(
        &self,
        src: &UnguardedPath,
        dst: &GuardedPath,
    ) -> DiagnosticResult<u64> {
        self.inner.copy_file_from_unguarded(src, dst)
    }

    #[allow(clippy::disallowed_types)]
    fn copy_file_to_unguarded(
        &self,
        src: &GuardedPath,
        dst: &UnguardedPath,
    ) -> DiagnosticResult<u64> {
        self.inner.copy_file_to_unguarded(src, dst)
    }

    fn copy_dir_recursive(&self, src: &GuardedPath, dst: &GuardedPath) -> DiagnosticResult<()> {
        self.inner.copy_dir_recursive(src, dst)
    }

    #[allow(clippy::disallowed_types)]
    fn copy_dir_from_unguarded(
        &self,
        src: &UnguardedPath,
        dst: &GuardedPath,
    ) -> DiagnosticResult<()> {
        self.inner.copy_dir_from_unguarded(src, dst)
    }

    fn symlink(&self, src: &GuardedPath, dst: &GuardedPath) -> DiagnosticResult<()> {
        self.inner.symlink(src, dst)
    }

    // Link creation observes disk truth, reads observe overlay
    // truth: an embedded-only `src` fails NotFound at the inner
    // resolver, and a link at an embedded `dst` lands on disk
    // underneath the overlay (inert; reads still serve embedded).
    #[allow(clippy::disallowed_types)]
    fn symlink_with_target(
        &self,
        target: &std::path::Path,
        kind: SymlinkTargetKind,
        dst: &GuardedPath,
    ) -> DiagnosticResult<()> {
        self.inner.symlink_with_target(target, kind, dst)
    }

    fn hard_link(&self, src: &GuardedPath, dst: &GuardedPath) -> DiagnosticResult<()> {
        self.inner.hard_link(src, dst)
    }

    #[allow(clippy::disallowed_types)]
    fn read_link(&self, parent: &GuardedPath, leaf: &str) -> DiagnosticResult<std::path::PathBuf> {
        // An embedded virtual file or directory at parent/leaf is not
        // a symlink, whatever a shadowed host entry underneath says:
        // refuse from the overlay instead of leaking its target.
        // Fail closed when the parent cannot be expressed relative
        // to its root: that is not proof the leaf is non-embedded.
        let abspath = format!("{}/{}", parent.display(), leaf);
        let rel = parent.as_path().strip_prefix(parent.root());
        let rel = match rel {
            Ok(rel) => to_forward_slashes(&rel.to_string_lossy()),
            Err(_) => return Err(render_diag::embedded_not_symlink(&abspath)),
        };
        let candidate = if rel.is_empty() {
            leaf.to_string()
        } else {
            format!("{rel}/{leaf}")
        };
        if is_embedded_rel(&candidate) {
            return Err(render_diag::embedded_not_symlink(&abspath));
        }
        self.inner.read_link(parent, leaf)
    }

    fn file_link_id(&self, path: &GuardedPath) -> DiagnosticResult<Option<FileLinkId>> {
        // Embedded static bytes are never OS hardlinks: answer from
        // the overlay so virtual files absent on disk do not fail
        // NotFound and a shadowed host file's link id never leaks.
        if embedded_for(path).is_some() {
            return Ok(None);
        }
        self.inner.file_link_id(path)
    }

    fn install_file_atomic(
        &self,
        src: &GuardedPath,
        dst: &GuardedPath,
        mode: u32,
    ) -> DiagnosticResult<()> {
        self.inner.install_file_atomic(src, dst, mode)
    }

    #[allow(clippy::disallowed_types)]
    fn open_file_unguarded(&self, path: &UnguardedPath) -> DiagnosticResult<std::fs::File> {
        self.inner.open_file_unguarded(path)
    }

    fn set_permissions_mode_unix(&self, path: &GuardedPath, mode: u32) -> DiagnosticResult<()> {
        self.inner.set_permissions_mode_unix(path, mode)
    }

    #[allow(clippy::disallowed_types)]
    fn set_permissions_mode_unix_unguarded(
        &self,
        path: &UnguardedPath,
        mode: u32,
    ) -> DiagnosticResult<()> {
        self.inner.set_permissions_mode_unix_unguarded(path, mode)
    }

    fn resolve_workdir(
        &self,
        current: &GuardedPath,
        new_dir: &str,
    ) -> DiagnosticResult<GuardedPath> {
        self.inner.resolve_workdir(current, new_dir)
    }

    fn resolve_read(&self, cwd: &GuardedPath, rel: &str) -> DiagnosticResult<GuardedPath> {
        self.inner.resolve_read(cwd, rel)
    }

    fn resolve_write(&self, cwd: &GuardedPath, rel: &str) -> DiagnosticResult<GuardedPath> {
        self.inner.resolve_write(cwd, rel)
    }

    fn resolve_copy_source(&self, from: &str) -> DiagnosticResult<GuardedPath> {
        self.inner.resolve_copy_source(from)
    }

    fn resolve_copy_source_from_workspace(&self, from: &str) -> DiagnosticResult<GuardedPath> {
        self.inner.resolve_copy_source_from_workspace(from)
    }

    fn resolve_copy_source_from_target(
        &self,
        root: CopySourceRoot,
        from: &str,
    ) -> DiagnosticResult<GuardedPath> {
        self.inner.resolve_copy_source_from_target(root, from)
    }

    fn entry_kind(&self, path: &GuardedPath) -> DiagnosticResult<EntryKind> {
        if embedded_for(path).is_some() {
            return Ok(EntryKind::File);
        }
        self.inner.entry_kind(path)
    }

    #[allow(clippy::disallowed_types)]
    fn entry_kind_unguarded(&self, path: &UnguardedPath) -> DiagnosticResult<EntryKind> {
        self.inner.entry_kind_unguarded(path)
    }

    fn entry_kind_no_follow(&self, path: &GuardedPath) -> DiagnosticResult<EntryKind> {
        if embedded_for(path).is_some() {
            return Ok(EntryKind::File);
        }
        self.inner.entry_kind_no_follow(path)
    }

    fn copy_from_git(
        &self,
        rev: &str,
        from: &str,
        to: &GuardedPath,
        include_dirty: bool,
    ) -> DiagnosticResult<()> {
        self.inner.copy_from_git(rev, from, to, include_dirty)
    }

    fn clone_box(&self) -> Box<dyn WorkspaceFs> {
        Box::new(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    fn fixture_root() -> (oxdock_fs::GuardedTempDir, GuardedPath, PathResolver) {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        let resolver = PathResolver::new(root.as_path(), root.as_path()).expect("resolver");
        (temp, root, resolver)
    }

    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    fn write_rel(resolver: &PathResolver, root: &GuardedPath, rel: &str, contents: &[u8]) {
        if let Some((parent, _)) = rel.rsplit_once('/') {
            let dir = root.join(parent).expect("join dir");
            resolver.create_dir_all(&dir).expect("mkdir");
        }
        let path = root.join(rel).expect("join file");
        resolver.write_file(&path, contents).expect("write");
    }

    #[test]
    fn missing_dist_file_is_not_shadowed() {
        let (_temp, root, resolver) = fixture_root();
        assert!(
            shadowed_dist_paths(&resolver, &root).is_empty(),
            "absent files carry no stale copy"
        );
    }

    #[test]
    fn identical_dist_file_is_not_shadowed() {
        let (_temp, root, resolver) = fixture_root();
        let (rel, bytes) = DIST[0];
        write_rel(&resolver, &root, rel, bytes);
        assert!(
            shadowed_dist_paths(&resolver, &root).is_empty(),
            "byte-identical copy is not drift"
        );
    }

    #[test]
    fn stale_dist_file_is_shadowed() {
        let (_temp, root, resolver) = fixture_root();
        let (rel, _) = DIST[0];
        write_rel(&resolver, &root, rel, b"stale pipeline");
        assert_eq!(
            shadowed_dist_paths(&resolver, &root),
            vec![rel.to_string()],
            "different bytes list the path"
        );
    }

    #[test]
    fn same_length_dist_file_is_shadowed() {
        // The length fast path must not mask drift: equal-length
        // bytes still compare byte-for-byte.
        let (_temp, root, resolver) = fixture_root();
        let (rel, bytes) = DIST[0];
        let mut drifted = bytes.to_vec();
        drifted[0] ^= 0xff;
        assert_eq!(drifted.len(), bytes.len(), "fixture keeps the length");
        write_rel(&resolver, &root, rel, &drifted);
        assert_eq!(
            shadowed_dist_paths(&resolver, &root),
            vec![rel.to_string()],
            "same-length drift still lists the path"
        );
    }

    #[test]
    fn embedded_reads_win_over_stale_disk() {
        // The embedded copy is authoritative: reads of a dist path
        // return binary bytes even when the disk holds a stale copy,
        // while ordinary paths delegate to the disk.
        let (_temp, root, resolver) = fixture_root();
        let (rel, bytes) = DIST[0];
        write_rel(&resolver, &root, rel, b"stale pipeline");
        write_rel(&resolver, &root, "plain.txt", b"from disk");
        let embedded = EmbeddedFiles::new(resolver);
        let path = root.join(rel).expect("join dist");
        assert_eq!(
            embedded.read_to_string(&path).expect("read dist"),
            String::from_utf8(bytes.to_vec()).expect("embedded is UTF-8")
        );
        let plain = root.join("plain.txt").expect("join plain");
        assert_eq!(
            embedded.read_to_string(&plain).expect("read plain"),
            "from disk"
        );
        assert_eq!(embedded.entry_kind(&path).expect("kind"), EntryKind::File);
    }

    #[test]
    fn embedded_file_link_id_answers_from_overlay() {
        // Virtual dist bytes are never OS hardlinks: link identity is
        // None both when the dist path is absent from disk (delegating
        // would fail NotFound) and when a multiply-linked host file
        // sits underneath (delegating would leak the host link id into
        // ARCHIVE as a bogus hardlink edge).
        let (_temp, root, resolver) = fixture_root();
        let (rel, _) = DIST[0];
        let embedded = EmbeddedFiles::new(resolver.clone());
        let path = root.join(rel).expect("join dist");
        assert_eq!(
            embedded.file_link_id(&path).expect("absent dist link id"),
            None
        );
        write_rel(&resolver, &root, "payload.txt", b"host bytes");
        let payload = root.join("payload.txt").expect("join payload");
        if let Some((parent, _)) = rel.rsplit_once('/') {
            resolver
                .create_dir_all(&root.join(parent).expect("join dir"))
                .expect("mkdir");
        }
        resolver.hard_link(&payload, &path).expect("hard link");
        // No is_some() precondition: file_link_id may answer None on
        // platforms without a stable file id. The overlay outcome
        // below (None for a shadowed path) must hold either way.
        let _ = resolver.file_link_id(&path).expect("host link id");
        assert_eq!(
            embedded.file_link_id(&path).expect("shadowed link id"),
            None,
            "overlay must not leak the shadowed host link id"
        );
    }

    #[cfg(unix)]
    #[cfg_attr(
        miri,
        ignore = "requires symlink support; Miri synthetic fs cannot create symlinks"
    )]
    #[test]
    fn read_link_refuses_symlink_shadowed_by_embedded_entry() {
        // A host symlink under an embedded virtual file must not leak
        // its target through the overlay: the virtual entry is a
        // regular file, never a symlink.
        let (_temp, root, resolver) = fixture_root();
        let (rel, _) = DIST[0];
        let (parent_rel, leaf) = rel.rsplit_once('/').expect("dist parent/leaf");
        let parent = root.join(parent_rel).expect("join parent");
        resolver.create_dir_all(&parent).expect("mkdir");
        let path = parent.join(leaf).expect("join leaf");
        #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
        std::os::unix::fs::symlink("plain.txt", path.as_path()).expect("symlink");
        let embedded = EmbeddedFiles::new(resolver);
        let err = embedded
            .read_link(&parent, leaf)
            .expect_err("shadowed host symlink target must not leak through the overlay");
        assert_eq!(err.key(), render_diag::KEY_EMBEDDED_NOT_SYMLINK);
        assert_eq!(
            err.message(),
            format!("not a symlink: {}/{}", parent.display(), leaf)
        );
    }

    #[cfg(unix)]
    #[cfg_attr(
        miri,
        ignore = "requires symlink support; Miri synthetic fs cannot create symlinks"
    )]
    #[test]
    fn read_link_delegates_non_embedded_symlink() {
        // Positive path: a host symlink outside the embedded tree
        // still delegates and returns its verbatim target.
        let (_temp, root, resolver) = fixture_root();
        write_rel(&resolver, &root, "plain.txt", b"target");
        let path = root.join("plain_link").expect("join leaf");
        #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
        std::os::unix::fs::symlink("plain.txt", path.as_path()).expect("symlink");
        let embedded = EmbeddedFiles::new(resolver);
        #[allow(clippy::disallowed_types)]
        let target: std::path::PathBuf =
            embedded.read_link(&root, "plain_link").expect("read link");
        assert_eq!(target.to_string_lossy(), "plain.txt");
    }

    #[cfg(unix)]
    #[cfg_attr(
        miri,
        ignore = "requires symlink support; Miri synthetic fs cannot create symlinks"
    )]
    #[test]
    fn broken_symlink_at_dist_path_counts_as_drift() {
        // A broken symlink has no target for `metadata` (which follows
        // links), but the link itself still shadows the dist path: the
        // no-follow probe sees it, so it lists as drift instead of
        // silently passing as missing.
        let (_temp, root, resolver) = fixture_root();
        let (rel, _) = DIST[0];
        let path = root.join(rel).expect("join dist");
        if let Some((parent, _)) = rel.rsplit_once('/') {
            let dir = root.join(parent).expect("join dir");
            resolver.create_dir_all(&dir).expect("mkdir");
        }
        #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
        std::os::unix::fs::symlink("/nonexistent-target", path.as_path()).expect("symlink");
        assert_eq!(
            shadowed_dist_paths(&resolver, &root),
            vec![rel.to_string()],
            "broken symlink lists as drift"
        );
    }
}
