//! Cargo workspace resolution behind `CARGO_WORKSPACE_MEMBERS`,
//! `CARGO_WORKSPACE_EXCLUDED`, and `CARGO_PACKAGE_DIR`.
//!
//! - One resolver owns the walk: root manifest, member expansion,
//!   exclude expansion, and exclusion checks stay identical across
//!   all three builtins.
//! - Resolution anchors at the workspace root, never the script
//!   working directory.
//! - Plain member entries fail closed without a manifest file.
//!   Glob members keep only directories holding one.
//! - Manifest probes follow symlinks, like the reads they gate.

use std::collections::BTreeSet;

use oxdock_diagnostics::{DiagnosticResult, flatten_chain};
use oxdock_fs::{EntryKind, GlobPattern, GuardedPath, to_forward_slashes};
use oxdock_parser::Value;
use oxdock_process::ProcessManager;

use super::diagnostics as args_diag;
use super::steps::StepCtx;

/// Resolved Cargo workspace facts: the single owner behind
/// `CARGO_WORKSPACE_MEMBERS`, `CARGO_WORKSPACE_EXCLUDED`, and
/// `CARGO_PACKAGE_DIR`, so all three read the workspace identically.
struct CargoWorkspace {
    members: Vec<String>,
    excluded: Vec<String>,
    root_manifest: Value,
}

/// Normalize one `workspace.members` or `workspace.exclude` entry to a
/// folded, workspace-root-relative directory spelling: folded slashes,
/// no trailing slash, no empty or `.` segments, `.` for the root.
/// Absolute entries and `..` segments fail closed instead of escaping
/// the workspace.
fn normalize_cargo_dir_entry(field: &str, entry: &str) -> DiagnosticResult<String> {
    let slashed = to_forward_slashes(entry);
    if slashed.is_empty() {
        return Err(args_diag::std_cargo_workspace_invalid_entry(
            field,
            entry,
            "entry must not be empty",
        ));
    }
    let bytes = slashed.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if slashed.starts_with('/') || drive {
        return Err(args_diag::std_cargo_workspace_invalid_entry(
            field,
            entry,
            "entry must be relative to the workspace root",
        ));
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in slashed.split('/') {
        if segment == ".." {
            return Err(args_diag::std_cargo_workspace_invalid_entry(
                field,
                entry,
                "entry must not contain a '..' component",
            ));
        }
        if !segment.is_empty() && segment != "." {
            segments.push(segment);
        }
    }
    if segments.is_empty() {
        return Ok(".".to_string());
    }
    Ok(segments.join("/"))
}

/// True when a normalized entry carries glob metacharacters.
fn cargo_entry_is_glob(entry: &str) -> bool {
    entry.bytes().any(|b| matches!(b, b'*' | b'?' | b'['))
}

/// Manifest path for one member directory: `"Cargo.toml"` at the root,
/// `"{dir}/Cargo.toml"` below it.
fn cargo_manifest_rel(dir: &str) -> String {
    if dir == "." {
        "Cargo.toml".to_string()
    } else {
        format!("{dir}/Cargo.toml")
    }
}

/// Sorted, deduplicated workspace-relative hits for one glob pattern,
/// expanded against the workspace root like `GLOB`.
fn cargo_glob_rel(root: &GuardedPath, pattern: &str) -> DiagnosticResult<Vec<String>> {
    let root_path = root.as_path().to_path_buf();
    let hits = root
        .glob_paths(pattern)
        .map_err(|err| args_diag::std_cargo_workspace_glob_failed(pattern, &format!("{err}")))?;
    let mut out: Vec<String> = hits
        .iter()
        .filter_map(|p| {
            let rel = p.strip_prefix(&root_path).ok()?;
            let rel = to_forward_slashes(&rel.to_string_lossy());
            // Walker dot artifacts name no directory entry: patterns
            // like ".*" yield the root itself as ".", which must not
            // leak in as a hit (root matching is the injected
            // zero-segment case below, never a walker artifact).
            let mut segments: Vec<&str> = Vec::new();
            for segment in rel.split('/') {
                if segment == ".." {
                    return None;
                }
                if !segment.is_empty() && segment != "." {
                    segments.push(segment);
                }
            }
            if segments.is_empty() {
                None
            } else {
                Some(segments.join("/"))
            }
        })
        .collect();
    // All-recursive patterns match zero segments: the root itself
    // is a hit even though the walker yields only descendants.
    if cargo_glob_matches_root(pattern) {
        out.push(".".to_string());
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// Read and parse one Cargo manifest already resolved under the root.
/// Decode and parse failures name the manifest they came from.
fn load_cargo_manifest<P: ProcessManager>(
    cx: &StepCtx<'_, P>,
    rel: &str,
    target: &GuardedPath,
) -> DiagnosticResult<Value> {
    let content =
        cx.state.fs.read_file(target).map_err(|err| {
            args_diag::std_cargo_workspace_manifest_failed(rel, &flatten_chain(&err))
        })?;
    let text = std::str::from_utf8(&content)
        .map_err(|err| args_diag::std_cargo_workspace_manifest_failed(rel, &format!("{err}")))?;
    super::args::load_toml_value(text)
        .map_err(|err| args_diag::std_cargo_workspace_manifest_failed(rel, &flatten_chain(&err)))
}

/// Read and parse the Cargo manifest at `rel` under the workspace
/// root. Resolution failures fail closed naming the manifest.
fn read_cargo_manifest<P: ProcessManager>(
    cx: &StepCtx<'_, P>,
    root: &GuardedPath,
    rel: &str,
) -> DiagnosticResult<Value> {
    let target =
        cx.state.fs.resolve_read(root, rel).map_err(|err| {
            args_diag::std_cargo_workspace_manifest_failed(rel, &flatten_chain(&err))
        })?;
    load_cargo_manifest(cx, rel, &target)
}

/// Fail closed unless `dir` holds a regular-file manifest. The
/// reason carries the probe failure verbatim, so a missing manifest,
/// a directory in its place, and a stat failure each name their own
/// cause instead of collapsing into one guess.
fn require_cargo_manifest_file<P: ProcessManager>(
    cx: &StepCtx<'_, P>,
    root: &GuardedPath,
    dir: &str,
) -> DiagnosticResult<()> {
    let rel = cargo_manifest_rel(dir);
    let target = cx.state.fs.resolve_read(root, &rel).map_err(|err| {
        args_diag::std_cargo_workspace_manifest_failed(&rel, &flatten_chain(&err))
    })?;
    match cx.state.fs.entry_kind(&target) {
        Ok(EntryKind::File) => Ok(()),
        Ok(EntryKind::Dir) => Err(args_diag::std_cargo_workspace_manifest_failed(
            &rel,
            "manifest path is a directory, not a regular file",
        )),
        Ok(EntryKind::Symlink) => Err(args_diag::std_cargo_workspace_manifest_failed(
            &rel,
            "manifest path is a symlink, not a regular file",
        )),
        Err(err) => Err(args_diag::std_cargo_workspace_manifest_failed(
            &rel,
            &flatten_chain(&err),
        )),
    }
}

/// Root-relative probe: true iff the path names an ordinary file.
/// Follows symlinks, like the reads these probes gate. Glob
/// selection only: named paths fail closed through
/// [`require_cargo_manifest_file`] instead.
fn cargo_path_is_file<P: ProcessManager>(
    cx: &StepCtx<'_, P>,
    root: &GuardedPath,
    rel: &str,
) -> bool {
    let Ok(target) = cx.state.fs.resolve_read(root, rel) else {
        return false;
    };
    matches!(cx.state.fs.entry_kind(&target), Ok(EntryKind::File))
}

/// Root-relative probe: true iff the path names a directory.
/// Follows symlinks, like [`cargo_path_is_file`].
fn cargo_path_is_dir<P: ProcessManager>(
    cx: &StepCtx<'_, P>,
    root: &GuardedPath,
    rel: &str,
) -> bool {
    let Ok(target) = cx.state.fs.resolve_read(root, rel) else {
        return false;
    };
    matches!(cx.state.fs.entry_kind(&target), Ok(EntryKind::Dir))
}

/// One `workspace` string-list field (`members` or `exclude`) as owned
/// strings. A missing field reads as the empty list; a present field
/// of any other shape fails naming the field and index.
fn cargo_string_list(value: Option<&Value>, field: &str) -> DiagnosticResult<Vec<String>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(list) = value.as_list() else {
        return Err(args_diag::std_cargo_workspace_invalid_shape(
            field,
            "a list of strings",
            value.type_name(),
        ));
    };
    let mut out = Vec::with_capacity(list.len());
    for (idx, item) in list.iter().enumerate() {
        let Some(text) = item.as_str() else {
            return Err(args_diag::std_cargo_workspace_invalid_shape(
                &format!("{field}[{idx}]"),
                "a string",
                item.type_name(),
            ));
        };
        out.push(text.to_string());
    }
    Ok(out)
}

/// Expand normalized `workspace.exclude` entries: glob entries
/// expand to the directories they match, plain entries stay as
/// written so a directory prefix still excludes members nested
/// under it.
fn expand_cargo_excluded<P: ProcessManager>(
    cx: &StepCtx<'_, P>,
    root: &GuardedPath,
    entries: &[String],
) -> DiagnosticResult<Vec<String>> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    for normalized in entries {
        if cargo_entry_is_glob(normalized) {
            for hit in cargo_glob_rel(root, normalized)? {
                if cargo_path_is_dir(cx, root, &hit) {
                    out.insert(hit);
                }
            }
        } else {
            out.insert(normalized.clone());
        }
    }
    Ok(out.into_iter().collect())
}

/// Expand `workspace.members` entries: glob entries keep only
/// directories holding a `Cargo.toml`, plain entries stay as written
/// (normalized), and `.` survives only for a root package, glob hits
/// included. The root package joins implicitly whenever the root
/// manifest defines both `[package]` and `[workspace]`.
fn expand_cargo_members<P: ProcessManager>(
    cx: &StepCtx<'_, P>,
    root: &GuardedPath,
    entries: &[String],
    has_root_package: bool,
) -> DiagnosticResult<BTreeSet<String>> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    for entry in entries {
        let normalized = normalize_cargo_dir_entry("workspace.members", entry)?;
        if cargo_entry_is_glob(&normalized) {
            for hit in cargo_glob_rel(root, &normalized)? {
                if hit == "." && !has_root_package {
                    continue;
                }
                if cargo_path_is_file(cx, root, &cargo_manifest_rel(&hit)) {
                    out.insert(hit);
                }
            }
        } else if normalized == "." {
            if has_root_package {
                out.insert(normalized);
            }
        } else {
            out.insert(normalized);
        }
    }
    if has_root_package {
        out.insert(".".to_string());
    }
    Ok(out)
}

/// True when `member` is `excluded` itself or nested under it at a
/// segment boundary, so excluding `crates/foo` never swallows
/// `crates/foo-bar`, and excluding `.` swallows only the root.
fn cargo_dir_is_excluded(member: &str, excluded: &[String]) -> bool {
    excluded.iter().any(|dir| {
        member == dir
            || member
                .strip_prefix(dir.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// True when every segment of the pattern is recursive (`**`),
/// which is exactly when the pattern matches zero segments and
/// therefore the workspace root itself. Single owner for
/// zero-segment root matching: filesystem expansion and syntactic
/// exclusion both ask here, so `EXCLUDED` and `MEMBERS` agree.
fn cargo_glob_matches_root(raw_pattern: &str) -> bool {
    raw_pattern.split('/').all(|segment| segment == "**")
}

/// Syntactic glob exclusion for one normalized pattern: the member
/// or any ancestor directory matches the pattern segment by segment.
/// This is what lets a glob exclude drop a plain member whose
/// directory does not exist on disk, where filesystem expansion
/// alone would disagree with membership. The walk never ascends to
/// `.`: root exclusion is the zero-segment question above, so
/// patterns like `.*` or `?` can only match real path segments.
fn cargo_glob_excludes(pattern: &GlobPattern, raw_pattern: &str, member: &str) -> bool {
    if member == "." {
        return cargo_glob_matches_root(raw_pattern);
    }
    let mut current = member;
    loop {
        if pattern.matches_path(current) {
            return true;
        }
        match current.rsplit_once('/') {
            Some((parent, _)) => current = parent,
            None => return false,
        }
    }
}

/// Resolve the Cargo workspace at the current workspace root: the
/// single walk behind all three `CARGO_*` builtins. Anchored at the
/// root (never the script cwd) so entry scripts, imported modules,
/// and hooks all read the same manifest.
fn resolve_cargo_workspace<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<CargoWorkspace> {
    // Ride the snapshot choke point like `GLOB`, anchored at the
    // workspace root so a missing or moved script cwd can never
    // block resolution: a pending snapshot materializes on this
    // read, then the root resolves concretely.
    let root_anchor = cx.state.fs.root().clone();
    let _ = cx.state.fs.resolve_read(&root_anchor, ".").map_err(|err| {
        args_diag::std_cargo_workspace_manifest_failed("Cargo.toml", &flatten_chain(&err))
    })?;
    let root = cx.state.fs.root().clone();
    let doc = read_cargo_manifest(cx, &root, "Cargo.toml")?;
    let Some(workspace) = doc.as_map().and_then(|map| map.get("workspace")).cloned() else {
        return Err(args_diag::std_cargo_workspace_no_workspace("Cargo.toml"));
    };
    let Some(ws_map) = workspace.as_map() else {
        return Err(args_diag::std_cargo_workspace_invalid_shape(
            "workspace",
            "a table",
            workspace.type_name(),
        ));
    };
    let has_root_package = match doc.as_map().and_then(|map| map.get("package")) {
        None => false,
        Some(pkg) if pkg.as_map().is_some() => true,
        Some(pkg) => {
            return Err(args_diag::std_cargo_workspace_invalid_shape(
                "Cargo.toml package",
                "a table",
                pkg.type_name(),
            ));
        }
    };
    let member_entries = cargo_string_list(ws_map.get("members"), "workspace.members")?;
    let exclude_entries = cargo_string_list(ws_map.get("exclude"), "workspace.exclude")?;
    let mut normalized_excludes: Vec<String> = Vec::with_capacity(exclude_entries.len());
    for entry in &exclude_entries {
        normalized_excludes.push(normalize_cargo_dir_entry("workspace.exclude", entry)?);
    }
    let mut exclude_patterns: Vec<(String, GlobPattern)> = Vec::new();
    for normalized in &normalized_excludes {
        if cargo_entry_is_glob(normalized) {
            let pattern = GlobPattern::new(normalized).map_err(|err| {
                args_diag::std_cargo_workspace_glob_failed(normalized, &err.to_string())
            })?;
            exclude_patterns.push((normalized.clone(), pattern));
        }
    }
    let excluded = expand_cargo_excluded(cx, &root, &normalized_excludes)?;
    let expanded = expand_cargo_members(cx, &root, &member_entries, has_root_package)?;
    let mut members: Vec<String> = Vec::new();
    for member in expanded {
        if cargo_dir_is_excluded(&member, &excluded) {
            continue;
        }
        if exclude_patterns
            .iter()
            .any(|(raw, pattern)| cargo_glob_excludes(pattern, raw, &member))
        {
            continue;
        }
        members.push(member);
    }
    // Plain members are named, not discovered: every surviving one
    // must hold a manifest file, or the workspace is broken. Glob
    // members already passed the same probe during expansion.
    for member in &members {
        if member != "." {
            require_cargo_manifest_file(cx, &root, member)?;
        }
    }
    Ok(CargoWorkspace {
        members,
        excluded,
        root_manifest: doc,
    })
}

/// Value core of `CARGO_WORKSPACE_MEMBERS()`: effective member
/// directories of the workspace at the current root.
pub(crate) fn cargo_workspace_members<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Value> {
    let ws = resolve_cargo_workspace(cx)?;
    Ok(Value::list(
        ws.members.into_iter().map(Value::string).collect(),
    ))
}

/// Value core of `CARGO_WORKSPACE_EXCLUDED()`: expanded excluded
/// directories of the workspace at the current root.
pub(crate) fn cargo_workspace_excluded<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Value> {
    let ws = resolve_cargo_workspace(cx)?;
    Ok(Value::list(
        ws.excluded.into_iter().map(Value::string).collect(),
    ))
}

/// Value core of `CARGO_PACKAGE_DIR()`: the effective member directory
/// whose manifest `[package] name` equals `name`. Only effective
/// members are consulted, so a same-named package in a non-member
/// directory never wins; a member manifest that exists but does not
/// parse fails closed instead of reading as a miss.
pub(crate) fn cargo_package_dir<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    name: &str,
) -> DiagnosticResult<Value> {
    let ws = resolve_cargo_workspace(cx)?;
    let root = cx.state.fs.root().clone();
    let mut hits: Vec<String> = Vec::new();
    for dir in &ws.members {
        let rel = cargo_manifest_rel(dir);
        // Resolution already proved every effective member holds a
        // manifest file, so the read fails closed on any manifest
        // that cannot be loaded instead of skipping a member.
        let doc = if dir == "." {
            ws.root_manifest.clone()
        } else {
            read_cargo_manifest(cx, &root, &rel)?
        };
        let Some(pkg) = doc.as_map().and_then(|map| map.get("package")) else {
            continue;
        };
        let Some(pkg_map) = pkg.as_map() else {
            return Err(args_diag::std_cargo_workspace_invalid_shape(
                &format!("{rel} package"),
                "a table",
                pkg.type_name(),
            ));
        };
        let Some(name_value) = pkg_map.get("name") else {
            continue;
        };
        let Some(pkg_name) = name_value.as_str() else {
            return Err(args_diag::std_cargo_workspace_invalid_shape(
                &format!("{rel} package.name"),
                "a string",
                name_value.type_name(),
            ));
        };
        if pkg_name == name {
            hits.push(dir.clone());
        }
    }
    match hits.len() {
        0 => Err(args_diag::std_cargo_package_not_found(name, &ws.members)),
        1 => Ok(Value::string(hits.remove(0))),
        _ => Err(args_diag::std_cargo_package_ambiguous(name, &hits)),
    }
}
