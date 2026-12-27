use std::collections::{HashMap, HashSet};
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
use std::path::Path;
use std::sync::{Arc, Mutex};

use oxdock_diagnostics::DiagnosticResult;

use crate::diagnostics as fs_diag;

#[allow(clippy::disallowed_types)]
use crate::UnguardedPath;
use crate::{EntryKind, WorkspaceFs, to_forward_slashes};

use super::GuardedPath;

/// Write cursor for MockFs that buffers data and flushes to in-memory state on drop.
struct MockWriteCursor {
    state: Arc<Mutex<MockState>>,
    rel: String,
}

impl std::io::Write for MockWriteCursor {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // Append through the inode-sharing write path, so a
        // hardlinked sibling observes the same bytes.
        let mut state = self.state.lock().expect("mock state poisoned");
        state.write_at(&self.rel, buf, true);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        // No-op for in-memory state
        Ok(())
    }
}

/// In-memory workspace filesystem for tests and Miri runs.
#[derive(Clone)]
pub struct MockFs {
    root: GuardedPath,
    build_context: GuardedPath,
    /// Snapshot root remembered across `switch_to_local`, restored by
    /// `switch_to_snapshot` (mirrors the resolver's selection semantics
    /// without any laziness: mock paths are in-memory).
    snapshot_root: Option<GuardedPath>,
    /// Cache root remembered across switches (issue #163). The mock has no
    /// separate cache backing dir; selection is tracked so resolve behavior
    /// and scope restore mirror the real resolver.
    cache_root: Option<GuardedPath>,
    /// Cache flavor remembered alongside the cache root, so selection
    /// round-trips exactly like the real resolver.
    cache_local: bool,
    /// System marker remembered across switches (issue #163). Absolute
    /// paths resolve without confinement while system-selected.
    system_root: Option<GuardedPath>,
    current: MockCurrent,
    state: Arc<Mutex<MockState>>,
}

/// Selection mirror of `CurrentRoot` for the in-memory mock.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MockCurrent {
    Snapshot,
    Local,
    Cache,
    System,
}

#[derive(Default)]
struct MockState {
    /// File payloads keyed by inode id: hardlinked siblings share
    /// one buffer, so materializing a link is O(1) memory and a
    /// write mutates the single shared entry in place.
    contents: HashMap<u64, Vec<u8>>,
    dirs: HashSet<String>,
    /// Symlink slots: normalized rel -> verbatim target text
    /// (forward slashes). File contents stay in `files`; a link
    /// shadows no file entry (creation refuses existing paths).
    links: HashMap<String, String>,
    /// Hardlink identity: rel -> inode id. Siblings share the id;
    /// writes propagate to every path carrying it.
    inodes: HashMap<String, u64>,
    /// Unix mode bits per final rel, recorded by
    /// `set_permissions_mode_unix` (archive restore/stat parity).
    modes: HashMap<String, u32>,
    next_ino: u64,
}

impl MockState {
    fn alloc_ino(&mut self) -> u64 {
        let ino = self.next_ino.max(1);
        self.next_ino = ino + 1;
        ino
    }

    /// Chase `rel` through link slots component-wise (hop-capped,
    /// escapes past the mock root resolve to `None`).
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

    /// Payload of the file at `rel`, through its inode id.
    fn file_contents(&self, rel: &str) -> Option<&Vec<u8>> {
        self.inodes.get(rel).and_then(|ino| self.contents.get(ino))
    }

    /// Whether `rel` names a regular file (inode slot present).
    fn has_file(&self, rel: &str) -> bool {
        self.inodes.contains_key(rel)
    }

    /// Drop the file path `rel`; the shared payload goes with it
    /// only when no sibling path still carries the inode.
    fn remove_path(&mut self, rel: &str) -> bool {
        let Some(ino) = self.inodes.remove(rel) else {
            return false;
        };
        if !self.inodes.values().any(|id| *id == ino) {
            self.contents.remove(&ino);
        }
        true
    }

    /// Whether a write that followed a link to `final_rel` may
    /// land there: an existing file always may; a not-yet-existing
    /// slot may only when its parent directory exists (host parity:
    /// creating through a dangling link fails when the target's
    /// parent is missing). Direct writes (`final_rel == rel`)
    /// keep the mock's permissive seeding behavior.
    fn followed_write_parent_missing(&self, rel: &str, final_rel: &str) -> bool {
        if final_rel == rel || self.has_file(final_rel) {
            return false;
        }
        match final_rel.rfind('/') {
            Some(idx) => !self.dirs.contains(&final_rel[..idx]),
            None => false,
        }
    }

    /// Write `contents` at `rel` (truncate or append). Every
    /// path sharing the target's inode id observes the write,
    /// because they all read the one shared payload entry.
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
}

impl MockFs {
    pub fn new() -> Self {
        let root = GuardedPath::new_root_from_str(".").unwrap();
        let build_context = root.clone();
        let mut dirs = HashSet::new();
        dirs.insert(String::new());
        Self {
            root,
            build_context,
            snapshot_root: None,
            cache_root: None,
            cache_local: false,
            system_root: None,
            current: MockCurrent::Snapshot,
            state: Arc::new(Mutex::new(MockState {
                contents: HashMap::new(),
                dirs,
                links: HashMap::new(),
                inodes: HashMap::new(),
                modes: HashMap::new(),
                next_ino: 1,
            })),
        }
    }

    pub fn snapshot(&self) -> HashMap<String, Vec<u8>> {
        // Materialized per path for the caller: hardlinked
        // siblings each get their (cloned) view of the shared
        // payload, exactly like the pre-dedup file map returned.
        let state = self.state.lock().expect("mock state poisoned");
        state
            .inodes
            .iter()
            .filter_map(|(rel, ino)| {
                state
                    .contents
                    .get(ino)
                    .map(|bytes| (rel.clone(), bytes.clone()))
            })
            .collect()
    }

    fn normalize_rel(&self, base: &GuardedPath, rel: &str) -> DiagnosticResult<String> {
        let mut segments = if rel.starts_with('/') || rel.starts_with('\\') {
            Vec::new()
        } else {
            self.split_components(&self.relative_path(base))
        };
        for part in self.split_components(rel) {
            match part.as_str() {
                "" | "." => {}
                ".." => {
                    segments.pop();
                }
                other => segments.push(other.to_string()),
            }
        }
        Ok(segments.join("/"))
    }

    fn guard_from_rel(&self, rel: String) -> DiagnosticResult<GuardedPath> {
        if rel.is_empty() {
            return Ok(self.root.clone());
        }
        let native = if std::path::MAIN_SEPARATOR == '/' {
            rel
        } else {
            rel.replace('/', std::path::MAIN_SEPARATOR_STR)
        };
        self.root
            .join(native.as_str())
            .map_err(|e| fs_diag::mock_join_failed(&e))
    }

    fn relative_path(&self, path: &GuardedPath) -> String {
        let rel = path
            .as_path()
            .strip_prefix(self.root.as_path())
            .unwrap_or_else(|_| path.as_path());
        let trimmed = rel
            .to_string_lossy()
            .trim_start_matches(std::path::MAIN_SEPARATOR)
            .to_string();
        to_forward_slashes(&trimmed)
    }

    fn split_components(&self, input: &str) -> Vec<String> {
        input
            .split(['/', '\\'])
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect()
    }
}

impl Default for MockFs {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceFs for MockFs {
    fn canonicalize(&self, path: &GuardedPath) -> DiagnosticResult<GuardedPath> {
        Ok(path.clone())
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn metadata(&self, _path: &GuardedPath) -> DiagnosticResult<std::fs::Metadata> {
        Err(fs_diag::mock_metadata_unsupported())
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn metadata_unguarded(
        &self,
        _path: &crate::UnguardedPath,
    ) -> DiagnosticResult<std::fs::Metadata> {
        Err(fs_diag::mock_metadata_unsupported())
    }

    /// Lengths straight from in-memory state: files report their byte
    /// length for size fast-paths, directories answer `None` (no stat
    /// lengths to report; the caller reads and treats the failure as
    /// drift, exactly like a native stat length mismatch), and missing
    /// paths error like a failed read.
    fn file_len(&self, path: &GuardedPath) -> DiagnosticResult<Option<u64>> {
        let rel = self.relative_path(path);
        let state = self.state.lock().expect("mock state poisoned");
        let Some(final_rel) = state.resolve_follow(&rel) else {
            return Err(fs_diag::missing_file(path));
        };
        if let Some(bytes) = state.file_contents(&final_rel) {
            Ok(Some(bytes.len() as u64))
        } else if final_rel.is_empty() || state.dirs.contains(&final_rel) {
            Ok(None)
        } else {
            Err(fs_diag::missing_file(path))
        }
    }

    fn root(&self) -> &GuardedPath {
        &self.root
    }

    fn workspace_root(&self) -> Option<&GuardedPath> {
        None
    }

    fn build_context(&self) -> &GuardedPath {
        &self.build_context
    }

    fn selection(&self) -> super::WorkspaceSelection {
        match self.current {
            MockCurrent::Snapshot => super::WorkspaceSelection::Snapshot,
            MockCurrent::Local => super::WorkspaceSelection::Local,
            MockCurrent::Cache => super::WorkspaceSelection::Cache {
                local: self.cache_local,
            },
            MockCurrent::System => super::WorkspaceSelection::System,
        }
    }

    fn restore_selection(&mut self, selection: super::WorkspaceSelection) {
        match selection {
            super::WorkspaceSelection::Snapshot => self.switch_to_snapshot(),
            super::WorkspaceSelection::Local => self.switch_to_local(),
            super::WorkspaceSelection::Cache { local } => self.switch_to_cache(local),
            super::WorkspaceSelection::System => self.switch_to_system(),
        }
    }

    fn switch_to_snapshot(&mut self) {
        self.current = MockCurrent::Snapshot;
        if let Some(saved) = self.snapshot_root.clone() {
            self.root = saved;
        }
    }

    fn switch_to_local(&mut self) {
        if self.snapshot_root.is_none() {
            self.snapshot_root = Some(self.root.clone());
        }
        self.current = MockCurrent::Local;
        self.root = self.build_context.clone();
    }

    fn switch_to_cache(&mut self, local: bool) {
        self.cache_local = local;
        if self.cache_root.is_none() {
            self.cache_root = Some(self.root.clone());
        }
        self.current = MockCurrent::Cache;
    }

    fn switch_to_system(&mut self) {
        if self.system_root.is_none() {
            self.system_root = Some(self.root.clone());
        }
        self.current = MockCurrent::System;
    }

    fn system_entry_cwd(&self, cwd: &GuardedPath) -> GuardedPath {
        cwd.clone()
    }

    fn is_snapshot_pending(&self) -> bool {
        false
    }

    fn concretize_cwd(&self, cwd: &GuardedPath) -> GuardedPath {
        cwd.clone()
    }

    fn read_file(&self, path: &GuardedPath) -> DiagnosticResult<Vec<u8>> {
        let rel = self.relative_path(path);
        let state = self.state.lock().expect("mock state poisoned");
        let final_rel = state
            .resolve_follow(&rel)
            .ok_or_else(|| fs_diag::missing_file(path))?;
        state
            .file_contents(&final_rel)
            .cloned()
            .ok_or_else(|| fs_diag::missing_file(path))
    }

    #[allow(clippy::disallowed_types)]
    fn read_file_unguarded(&self, _path: &UnguardedPath) -> DiagnosticResult<Vec<u8>> {
        Err(fs_diag::mock_unguarded_unsupported())
    }

    fn read_to_string(&self, path: &GuardedPath) -> DiagnosticResult<String> {
        let bytes = self.read_file(path)?;
        String::from_utf8(bytes).map_err(|e| fs_diag::mock_read_not_utf8(&e))
    }

    #[allow(clippy::disallowed_types)]
    fn read_to_string_unguarded(&self, _path: &UnguardedPath) -> DiagnosticResult<String> {
        Err(fs_diag::mock_unguarded_unsupported())
    }

    fn read_dir_entries(&self, path: &GuardedPath) -> DiagnosticResult<Vec<crate::DirEntry>> {
        let rel = self.relative_path(path);
        let state = self.state.lock().expect("mock state poisoned");
        let Some(final_rel) = state.resolve_follow(&rel) else {
            return Err(fs_diag::mock_missing_path(path));
        };
        if !final_rel.is_empty() && !state.dirs.contains(&final_rel) {
            return Err(fs_diag::mock_missing_path(path));
        }
        let mut children: std::collections::BTreeMap<String, EntryKind> =
            std::collections::BTreeMap::new();
        let push_child =
            |key: &str,
             kind: EntryKind,
             children: &mut std::collections::BTreeMap<String, EntryKind>| {
                let rest = if final_rel.is_empty() {
                    key
                } else if let Some(rest) = key.strip_prefix(&format!("{final_rel}/")) {
                    rest
                } else {
                    return;
                };
                let Some(child) = rest.split('/').next() else {
                    return;
                };
                if child.is_empty() {
                    return;
                }
                children
                    .entry(child.to_string())
                    .and_modify(|existing| {
                        if matches!(kind, EntryKind::Dir) {
                            *existing = EntryKind::Dir;
                        }
                    })
                    .or_insert(kind);
            };
        for dir in state.dirs.iter() {
            push_child(dir, EntryKind::Dir, &mut children);
        }
        for file in state.inodes.keys() {
            push_child(file, EntryKind::File, &mut children);
        }
        let mut exact_links: Vec<String> = Vec::new();
        for link in state.links.keys() {
            // Only links under `final_rel` belong to this listing;
            // links elsewhere are skipped, never phantom children.
            let Some(rest) = (if final_rel.is_empty() {
                Some(link.as_str())
            } else {
                link.strip_prefix(&format!("{final_rel}/"))
            }) else {
                continue;
            };
            if rest.contains('/') {
                // Implicit intermediate directories of nested links
                // list as dirs, not symlinks.
                push_child(link, EntryKind::Dir, &mut children);
            } else {
                exact_links.push(rest.to_string());
            }
        }
        // Exact-child links win over implicit dir prefixes:
        // a link is a leaf slot, never a directory to list.
        for child in exact_links {
            children.insert(child, EntryKind::Symlink);
        }
        Ok(children
            .into_iter()
            .map(|(name, kind)| crate::DirEntry::new(path.as_path().join(&name), kind))
            .collect())
    }

    #[allow(clippy::disallowed_types)]
    fn read_dir_entries_unguarded(
        &self,
        _path: &UnguardedPath,
    ) -> DiagnosticResult<Vec<crate::DirEntry>> {
        Err(fs_diag::mock_unguarded_unsupported())
    }

    fn write_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()> {
        let rel = self.relative_path(path);
        let mut state = self.state.lock().expect("mock state poisoned");
        let final_rel = state
            .resolve_follow(&rel)
            .ok_or_else(|| fs_diag::missing_file(path))?;
        if state.followed_write_parent_missing(&rel, &final_rel) {
            return Err(fs_diag::missing_file(path));
        }
        state.write_at(&final_rel, contents, false);
        Ok(())
    }

    #[allow(clippy::disallowed_types)]
    fn write_file_unguarded(
        &self,
        _path: &UnguardedPath,
        _contents: &[u8],
    ) -> DiagnosticResult<()> {
        Err(fs_diag::mock_unguarded_unsupported())
    }

    fn append_file(&self, path: &GuardedPath, contents: &[u8]) -> DiagnosticResult<()> {
        let rel = self.relative_path(path);
        let mut state = self.state.lock().expect("mock state poisoned");
        let final_rel = state
            .resolve_follow(&rel)
            .ok_or_else(|| fs_diag::missing_file(path))?;
        if state.followed_write_parent_missing(&rel, &final_rel) {
            return Err(fs_diag::missing_file(path));
        }
        state.write_at(&final_rel, contents, true);
        Ok(())
    }

    #[allow(clippy::disallowed_types)]
    fn append_file_unguarded(
        &self,
        _path: &UnguardedPath,
        _contents: &[u8],
    ) -> DiagnosticResult<()> {
        Err(fs_diag::mock_unguarded_unsupported())
    }

    fn open_read(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Read + Send>> {
        let data = self.read_file(path)?;
        Ok(Box::new(std::io::Cursor::new(data)))
    }

    fn open_read_nofollow(
        &self,
        path: &GuardedPath,
        expected_root: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Read + Send>> {
        let _ = expected_root;
        let rel = self.relative_path(path);
        {
            let state = self.state.lock().expect("mock state poisoned");
            if state.links.contains_key(&rel) {
                return Err(fs_diag::from_anyhow(anyhow::anyhow!(
                    "too many levels of symbolic links: {}",
                    path.display()
                )));
            }
        }
        self.open_read(path)
    }

    fn open_write_nofollow(
        &self,
        path: &GuardedPath,
        expected_root: &GuardedPath,
    ) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        let _ = expected_root;
        let rel = self.relative_path(path);
        {
            let state = self.state.lock().expect("mock state poisoned");
            if state.links.contains_key(&rel) {
                return Err(fs_diag::from_anyhow(anyhow::anyhow!(
                    "too many levels of symbolic links: {}",
                    path.display()
                )));
            }
        }
        self.open_write(path)
    }

    fn open_write(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        let rel = self.relative_path(path);
        let mut state = self.state.lock().expect("mock state poisoned");
        let final_rel = state
            .resolve_follow(&rel)
            .ok_or_else(|| fs_diag::missing_file(path))?;
        if state.followed_write_parent_missing(&rel, &final_rel) {
            return Err(fs_diag::missing_file(path));
        }
        // Truncate (through the inode-sharing write path).
        state.write_at(&final_rel, &[], false);
        let state = self.state.clone();
        Ok(Box::new(MockWriteCursor {
            state,
            rel: final_rel,
        }))
    }

    fn open_append(&self, path: &GuardedPath) -> DiagnosticResult<Box<dyn std::io::Write + Send>> {
        let rel = self.relative_path(path);
        let state = self.state.lock().expect("mock state poisoned");
        let final_rel = state
            .resolve_follow(&rel)
            .ok_or_else(|| fs_diag::missing_file(path))?;
        if state.followed_write_parent_missing(&rel, &final_rel) {
            return Err(fs_diag::missing_file(path));
        }
        let state = self.state.clone();
        Ok(Box::new(MockWriteCursor {
            state,
            rel: final_rel,
        }))
    }

    fn create_dir_all(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        let rel = self.relative_path(path);
        let mut state = self.state.lock().expect("mock state poisoned");
        let Some(final_rel) = state.resolve_follow(&rel) else {
            return Err(fs_diag::missing_file(path));
        };
        state.dirs.insert(String::new());
        let mut prefix: Vec<String> = Vec::new();
        for comp in self.split_components(&final_rel) {
            prefix.push(comp.clone());
            state.dirs.insert(prefix.join("/"));
        }
        Ok(())
    }

    #[allow(clippy::disallowed_types)]
    fn create_dir_all_unguarded(&self, _path: &UnguardedPath) -> DiagnosticResult<()> {
        Err(fs_diag::mock_unguarded_unsupported())
    }

    fn ensure_parent_dir(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        if let Some(parent) = path.parent() {
            self.create_dir_all(&parent)?;
        }
        Ok(())
    }

    fn remove_file(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        let rel = self.relative_path(path);
        let mut state = self.state.lock().expect("mock state poisoned");
        if state.links.remove(&rel).is_some() || state.remove_path(&rel) {
            Ok(())
        } else {
            Err(fs_diag::mock_remove_no_file(path))
        }
    }

    #[allow(clippy::disallowed_types)]
    fn remove_file_unguarded(&self, _path: &UnguardedPath) -> DiagnosticResult<()> {
        Err(fs_diag::mock_unguarded_unsupported())
    }

    fn remove_dir_all(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        let rel = self.relative_path(path);
        let mut state = self.state.lock().expect("mock state poisoned");
        if !state.dirs.contains(&rel) && !state.has_file(&rel) && !state.links.contains_key(&rel) {
            return Err(fs_diag::mock_remove_no_dir(path));
        }
        let prefix = if rel.is_empty() {
            String::new()
        } else {
            format!("{rel}/")
        };
        state
            .dirs
            .retain(|d| !d.eq(&rel) && !d.starts_with(&prefix));
        state
            .links
            .retain(|p, _| !p.eq(&rel) && !p.starts_with(&prefix));
        state
            .inodes
            .retain(|p, _| !p.eq(&rel) && !p.starts_with(&prefix));
        // Payloads whose last path just went away drop with it;
        // siblings outside the removed tree keep theirs shared.
        let live: HashSet<u64> = state.inodes.values().copied().collect();
        state.contents.retain(|ino, _| live.contains(ino));
        state
            .modes
            .retain(|p, _| !p.eq(&rel) && !p.starts_with(&prefix));
        Ok(())
    }

    fn remove_empty_dir(&self, path: &GuardedPath) -> DiagnosticResult<()> {
        let rel = self.relative_path(path);
        let mut state = self.state.lock().expect("mock state poisoned");
        if !state.dirs.contains(&rel) {
            return Err(fs_diag::mock_remove_no_dir(path));
        }
        let prefix = if rel.is_empty() {
            String::new()
        } else {
            format!("{rel}/")
        };
        let has_children = state.inodes.keys().any(|p| p.starts_with(&prefix))
            || state.links.keys().any(|p| p.starts_with(&prefix))
            || state.dirs.iter().any(|d| d.starts_with(&prefix));
        if has_children {
            return Err(fs_diag::mock_remove_not_empty(path));
        }
        state.dirs.remove(&rel);
        Ok(())
    }

    fn remove_link_if_symlink(&self, cwd: &GuardedPath, rel: &str) -> DiagnosticResult<bool> {
        let target_rel = self.normalize_rel(cwd, rel)?;
        let mut state = self.state.lock().expect("mock state poisoned");
        Ok(state.links.remove(&target_rel).is_some())
    }

    #[allow(clippy::disallowed_types)]
    fn remove_dir_all_unguarded(&self, _path: &UnguardedPath) -> DiagnosticResult<()> {
        Err(fs_diag::mock_unguarded_unsupported())
    }

    fn copy_file(&self, _src: &GuardedPath, _dst: &GuardedPath) -> DiagnosticResult<u64> {
        Err(fs_diag::mock_copy_unsupported())
    }

    #[allow(clippy::disallowed_types)]
    fn copy_file_unguarded(
        &self,
        _src: &UnguardedPath,
        _dst: &UnguardedPath,
    ) -> DiagnosticResult<u64> {
        Err(fs_diag::mock_unguarded_unsupported())
    }

    fn copy_dir_recursive(&self, _src: &GuardedPath, _dst: &GuardedPath) -> DiagnosticResult<()> {
        Err(fs_diag::mock_copy_unsupported())
    }

    #[allow(clippy::disallowed_types)]
    fn copy_dir_from_unguarded(
        &self,
        _src: &crate::UnguardedPath,
        _dst: &GuardedPath,
    ) -> DiagnosticResult<()> {
        Err(fs_diag::mock_copy_unsupported())
    }

    #[allow(clippy::disallowed_types)]
    fn copy_file_from_unguarded(
        &self,
        _src: &crate::UnguardedPath,
        _dst: &GuardedPath,
    ) -> DiagnosticResult<u64> {
        Err(fs_diag::mock_copy_unsupported())
    }

    #[allow(clippy::disallowed_types)]
    fn copy_file_to_unguarded(
        &self,
        _src: &GuardedPath,
        _dst: &UnguardedPath,
    ) -> DiagnosticResult<u64> {
        Err(fs_diag::mock_unguarded_unsupported())
    }

    fn symlink(&self, src: &GuardedPath, dst: &GuardedPath) -> DiagnosticResult<()> {
        let dst_rel = self.relative_path(dst);
        let src_rel = self.relative_path(src);
        let mut state = self.state.lock().expect("mock state poisoned");
        if state.has_file(&dst_rel)
            || state.dirs.contains(&dst_rel)
            || state.links.contains_key(&dst_rel)
        {
            return Err(fs_diag::symlink_dest_exists(dst));
        }
        let Some(final_src) = state.resolve_follow(&src_rel) else {
            return Err(fs_diag::missing_file(src));
        };
        if !final_src.is_empty() && !state.has_file(&final_src) && !state.dirs.contains(&final_src)
        {
            return Err(fs_diag::missing_file(src));
        }
        if src_rel == dst_rel {
            return Err(fs_diag::symlink_self_link(dst));
        }
        // Target text relative to the link's parent, so mock
        // links stay relocatable within the tree.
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

    #[allow(clippy::disallowed_types)]
    fn symlink_with_target(
        &self,
        target: &std::path::Path,
        _kind: crate::SymlinkTargetKind,
        dst: &GuardedPath,
    ) -> DiagnosticResult<()> {
        let dst_rel = self.relative_path(dst);
        let mut state = self.state.lock().expect("mock state poisoned");
        if state.has_file(&dst_rel)
            || state.dirs.contains(&dst_rel)
            || state.links.contains_key(&dst_rel)
        {
            return Err(fs_diag::symlink_dest_exists(dst));
        }
        state
            .links
            .insert(dst_rel, target.to_string_lossy().replace('\\', "/"));
        Ok(())
    }

    fn hard_link(&self, src: &GuardedPath, dst: &GuardedPath) -> DiagnosticResult<()> {
        let src_rel = self.relative_path(src);
        let dst_rel = self.relative_path(dst);
        let mut state = self.state.lock().expect("mock state poisoned");
        if state.has_file(&dst_rel)
            || state.dirs.contains(&dst_rel)
            || state.links.contains_key(&dst_rel)
        {
            return Err(fs_diag::symlink_dest_exists(dst));
        }
        let Some(final_src) = state.resolve_follow(&src_rel) else {
            return Err(fs_diag::missing_file(src));
        };
        // One shared payload per inode: the new path joins the
        // source's inode id and copies no bytes.
        let ino = match state.inodes.get(&final_src).copied() {
            Some(ino) if state.contents.contains_key(&ino) => ino,
            _ => return Err(fs_diag::missing_file(src)),
        };
        state.inodes.insert(dst_rel, ino);
        Ok(())
    }

    #[allow(clippy::disallowed_types)]
    fn read_link(&self, parent: &GuardedPath, leaf: &str) -> DiagnosticResult<std::path::PathBuf> {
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
        let parent_rel = self.relative_path(parent);
        let rel = if parent_rel.is_empty() {
            leaf.to_string()
        } else {
            format!("{parent_rel}/{leaf}")
        };
        let state = self.state.lock().expect("mock state poisoned");
        match state.links.get(&rel) {
            Some(target) => Ok(std::path::PathBuf::from(target)),
            None => {
                let shown = parent.join(leaf).unwrap_or_else(|_| parent.clone());
                Err(fs_diag::mock_missing_path(&shown))
            }
        }
    }

    fn file_link_id(&self, path: &GuardedPath) -> DiagnosticResult<Option<crate::FileLinkId>> {
        let rel = self.relative_path(path);
        let state = self.state.lock().expect("mock state poisoned");
        let Some(final_rel) = state.resolve_follow(&rel) else {
            return Err(fs_diag::missing_file(path));
        };
        if !state.has_file(&final_rel) {
            return Err(fs_diag::missing_file(path));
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

    fn archive_member_stat(&self, path: &GuardedPath) -> DiagnosticResult<(u64, Option<u32>)> {
        let rel = self.relative_path(path);
        let state = self.state.lock().expect("mock state poisoned");
        let Some(final_rel) = state.resolve_follow(&rel) else {
            return Err(fs_diag::missing_file(path));
        };
        if let Some(bytes) = state.file_contents(&final_rel) {
            Ok((bytes.len() as u64, state.modes.get(&final_rel).copied()))
        } else if final_rel.is_empty() || state.dirs.contains(&final_rel) {
            Ok((0, None))
        } else {
            Err(fs_diag::missing_file(path))
        }
    }

    fn install_file_atomic(
        &self,
        src: &GuardedPath,
        dst: &GuardedPath,
        _mode: u32,
    ) -> DiagnosticResult<()> {
        let data = self.read_file(src)?;
        self.ensure_parent_dir(dst)?;
        self.write_file(dst, &data)?;
        Ok(())
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn open_file_unguarded(&self, _path: &crate::UnguardedPath) -> DiagnosticResult<std::fs::File> {
        Err(fs_diag::mock_open_unsupported())
    }

    fn set_permissions_mode_unix(&self, path: &GuardedPath, mode: u32) -> DiagnosticResult<()> {
        let rel = self.relative_path(path);
        let mut state = self.state.lock().expect("mock state poisoned");
        let Some(final_rel) = state.resolve_follow(&rel) else {
            return Err(fs_diag::missing_file(path));
        };
        if !state.has_file(&final_rel) && !state.dirs.contains(&final_rel) {
            return Err(fs_diag::missing_file(path));
        }
        state.modes.insert(final_rel, mode);
        Ok(())
    }

    #[allow(clippy::disallowed_types)]
    fn set_permissions_mode_unix_unguarded(
        &self,
        _path: &UnguardedPath,
        _mode: u32,
    ) -> DiagnosticResult<()> {
        Err(fs_diag::mock_unguarded_unsupported())
    }

    fn entry_kind(&self, path: &GuardedPath) -> DiagnosticResult<EntryKind> {
        let rel = self.relative_path(path);
        let state = self.state.lock().expect("mock state poisoned");
        let Some(final_rel) = state.resolve_follow(&rel) else {
            return Err(fs_diag::mock_missing_path(path));
        };
        if final_rel.is_empty() || state.dirs.contains(&final_rel) {
            Ok(EntryKind::Dir)
        } else if state.has_file(&final_rel) {
            Ok(EntryKind::File)
        } else {
            Err(fs_diag::mock_missing_path(path))
        }
    }

    fn entry_kind_no_follow(&self, path: &GuardedPath) -> DiagnosticResult<EntryKind> {
        let rel = self.relative_path(path);
        let state = self.state.lock().expect("mock state poisoned");
        if rel.is_empty() || state.dirs.contains(&rel) {
            Ok(EntryKind::Dir)
        } else if state.links.contains_key(&rel) {
            Ok(EntryKind::Symlink)
        } else if state.has_file(&rel) {
            Ok(EntryKind::File)
        } else {
            Err(fs_diag::mock_missing_path(path))
        }
    }

    #[allow(clippy::disallowed_types)]
    fn entry_kind_unguarded(&self, _path: &UnguardedPath) -> DiagnosticResult<EntryKind> {
        Err(fs_diag::mock_unguarded_unsupported())
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn resolve_workdir(
        &self,
        current: &GuardedPath,
        new_dir: &str,
    ) -> DiagnosticResult<GuardedPath> {
        let candidate = Path::new(new_dir);
        if candidate.is_absolute() {
            if self.current == MockCurrent::System {
                return Ok(system_guarded(candidate));
            }
            // Let `GuardedPath::new` (and its `guard_path`) decide whether the
            // absolute candidate escapes the allowed root. Previously we silently
            // remapped absolute paths into the mock root which allowed Windows
            // drive-prefixed paths (e.g. `C:\...`) to bypass the guard.
            return GuardedPath::new(self.root.root(), candidate);
        }
        if new_dir == "/" {
            if self.current == MockCurrent::System {
                return Ok(system_guarded(Path::new("/")));
            }
            return Ok(self.root.clone());
        }
        let target = self.normalize_rel(current, new_dir)?;
        self.guard_from_rel(target)
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn resolve_read(&self, cwd: &GuardedPath, rel: &str) -> DiagnosticResult<GuardedPath> {
        let candidate = Path::new(rel);
        if candidate.is_absolute() {
            if self.current == MockCurrent::System {
                return Ok(system_guarded(candidate));
            }
            return GuardedPath::new(self.root.root(), candidate);
        }
        let target = self.normalize_rel(cwd, rel)?;
        self.guard_from_rel(target)
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn resolve_write(&self, cwd: &GuardedPath, rel: &str) -> DiagnosticResult<GuardedPath> {
        let candidate = Path::new(rel);
        if candidate.is_absolute() {
            if self.current == MockCurrent::System {
                return Ok(system_guarded(candidate));
            }
            return GuardedPath::new(self.root.root(), candidate);
        }
        let target = self.normalize_rel(cwd, rel)?;
        self.guard_from_rel(target)
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn resolve_copy_source(&self, from: &str) -> DiagnosticResult<GuardedPath> {
        let candidate = Path::new(from);
        if candidate.is_absolute() {
            if self.current == MockCurrent::System {
                return Ok(system_guarded(candidate));
            }
            return GuardedPath::new(self.build_context.root(), candidate);
        }
        let rel = self.split_components(from).join("/");
        self.guard_from_rel(rel)
    }

    fn resolve_copy_source_from_workspace(&self, from: &str) -> DiagnosticResult<GuardedPath> {
        // Mock has no separate workspace root; treat workspace as build_context.
        self.resolve_copy_source(from)
    }

    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn resolve_copy_source_from_target(
        &self,
        root: super::CopySourceRoot,
        from: &str,
    ) -> DiagnosticResult<GuardedPath> {
        // The mock shares one in-memory namespace: only SYSTEM absolute
        // sources bypass confinement, mirroring the real resolver.
        if root == super::CopySourceRoot::System {
            let candidate = Path::new(from);
            if candidate.is_absolute() {
                return Ok(system_guarded(candidate));
            }
        }
        self.resolve_copy_source(from)
    }

    fn copy_from_git(
        &self,
        _rev: &str,
        _from: &str,
        _to: &GuardedPath,
        _include_dirty: bool,
    ) -> DiagnosticResult<()> {
        Err(fs_diag::mock_git_copy_unsupported())
    }

    fn clone_box(&self) -> Box<dyn WorkspaceFs> {
        Box::new(self.clone())
    }
}

/// Wrap an absolute path as a system guard anchored at its own filesystem
// anchor (issue #163). Mirrors the real resolver's bypass without touching
// any root-prefix containment.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn system_guarded(candidate: &Path) -> GuardedPath {
    let anchor = super::cache::system_anchor(candidate);
    GuardedPath::from_guarded_parts(anchor, candidate.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Writing through a dangling link whose target parent does not
    // exist refuses (host parity); once the parent exists the
    // create-through lands at the resolved slot.
    #[test]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn write_through_dangling_link_requires_existing_parent() {
        let fs = MockFs::new();
        let root = fs.root().clone();
        let link = root.join("dangle").expect("link path");
        fs.symlink_with_target(
            Path::new("nope/file.txt"),
            crate::SymlinkTargetKind::File,
            &link,
        )
        .expect("seed dangling link");
        assert!(
            fs.write_file(&link, b"x").is_err(),
            "dangling write with missing parent must refuse"
        );
        let parent = root.join("nope").expect("parent path");
        fs.create_dir_all(&parent).expect("create parent");
        fs.write_file(&link, b"x").expect("create through link");
        assert_eq!(fs.read_file(&link).expect("read through link"), b"x");
    }

    // A top-level symlink must not leak into subdirectory listings,
    // and implicit parents of nested links list as directories.
    #[test]
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn subdirectory_listing_excludes_top_level_links() {
        let fs = MockFs::new();
        let root = fs.root().clone();
        let sub = root.join("sub").expect("sub path");
        fs.create_dir_all(&sub).expect("create sub");
        let file = sub.join("f.txt").expect("file path");
        fs.write_file(&file, b"x").expect("seed file");
        let top = root.join("top_link").expect("top link path");
        fs.symlink_with_target(Path::new("sub/f.txt"), crate::SymlinkTargetKind::File, &top)
            .expect("seed top link");
        let deep = sub.join("deep_link").expect("deep link path");
        fs.symlink_with_target(Path::new("f.txt"), crate::SymlinkTargetKind::File, &deep)
            .expect("seed deep link");

        let names = |entries: &[crate::DirEntry]| -> Vec<(String, bool, bool)> {
            entries
                .iter()
                .map(|e| {
                    (
                        e.file_name().to_string_lossy().into_owned(),
                        e.file_type().expect("entry kind").is_dir(),
                        e.file_type().expect("entry kind").is_symlink(),
                    )
                })
                .collect()
        };
        let sub_entries = fs.read_dir_entries(&sub).expect("list sub");
        let sub_names = names(&sub_entries);
        assert!(
            !sub_names.iter().any(|(name, _, _)| name == "top_link"),
            "top-level link leaked into sub listing: {sub_names:?}"
        );
        assert!(
            sub_names
                .iter()
                .any(|(name, _, is_link)| name == "deep_link" && *is_link),
            "deep link must list as symlink in sub: {sub_names:?}"
        );
        let root_entries = fs.read_dir_entries(&root).expect("list root");
        let root_names = names(&root_entries);
        assert!(
            root_names
                .iter()
                .any(|(name, is_dir, _)| name == "sub" && *is_dir),
            "sub must list as dir at root: {root_names:?}"
        );
        assert!(
            root_names
                .iter()
                .any(|(name, _, is_link)| name == "top_link" && *is_link),
            "top_link must list as symlink at root: {root_names:?}"
        );
    }
}
