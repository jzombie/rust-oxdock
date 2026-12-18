//! CI cache hygiene: no `actions/cache` step may list `target/` or
//! `~/.cargo/bin/` in its `path:` block. A same-lockfile
//! different-tree `target/` restore poisoned `cargo doc` with a stale
//! `oxdock-types` rlib (E0432 on correct sources), and a restored bin
//! dir shadows the freshly installed toolchain. Registry content is
//! addressed by the lockfile, so sharing it across trees stays safe.

use anyhow::{Context, Result};
use oxdock_fs::{GuardedPath, PathResolver};

fn repo_root() -> Result<String> {
    // Same layout derivation as the release conformance tests:
    // normalize separators first since Windows CARGO_MANIFEST_DIR
    // uses backslashes.
    let manifest_dir = oxdock_fs::to_forward_slashes(
        &std::env::var(oxdock_fs::env::cargo::MANIFEST_DIR)
            .context("CARGO_MANIFEST_DIR missing")?,
    );
    Ok(manifest_dir
        .strip_suffix("crates/oxdock-logic-tests")
        .context("test must live under crates/oxdock-logic-tests")?
        .trim_end_matches('/')
        .to_string())
}

/// Miri deliberately shares one commit-scoped `target/` entry across
/// shards and nights to avoid multi-hour rebuilds: same source reuses,
/// different source rebuilds. Accepted because the workflow is
/// nightly-only and never gates merges: worst case is one failed
/// nightly run, not a blocked pull request. `~/.cargo/bin/` stays
/// banned everywhere, miri included.
const TARGET_EXEMPT_WORKFLOWS: &[&str] = &["oxdock-miri-nightly.yml"];

/// Strip one layer of surrounding single or double quotes, then any
/// leading `./` segments, so quoted or dot-prefixed spellings cannot
/// dodge the ban.
fn normalize_entry(entry: &str) -> String {
    let mut text = entry.trim().to_string();
    if text.len() >= 2 {
        let bytes = text.as_bytes();
        let first = bytes[0];
        let last = bytes[text.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            text = text[1..text.len() - 1].to_string();
        }
    }
    text = text.trim().to_string();
    while text.starts_with("./") {
        text = text[2..].to_string();
    }
    text
}

fn is_target_entry(entry: &str) -> bool {
    let text = normalize_entry(entry);
    text == "target"
        || text.starts_with("target/")
        || text.starts_with("target/*")
        || text == "**/target"
        || text.starts_with("**/target/")
        || text.starts_with("**/target*")
}

fn is_bin_entry(entry: &str) -> bool {
    let text = normalize_entry(entry);
    text == "~/.cargo/bin"
        || text.starts_with("~/.cargo/bin/")
        || text.starts_with("~/.cargo/bin*")
        || text == "$HOME/.cargo/bin"
        || text.starts_with("$HOME/.cargo/bin/")
        || text.starts_with("$HOME/.cargo/bin*")
        || text == "${HOME}/.cargo/bin"
        || text.starts_with("${HOME}/.cargo/bin/")
        || text.starts_with("${HOME}/.cargo/bin*")
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// Every `path:` entry of every `actions/cache` step in one workflow
/// file, paired with the step name, the step's `key:` and
/// `restore-keys:` (empty when absent) for actionable failures.
fn cache_step_paths(text: &str) -> Vec<(String, String, String, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    let mut step = "<unnamed>".to_string();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        if indent_of(lines[i]) == 6 && trimmed.starts_with("- name:") {
            step = trimmed["- name:".len()..].trim().to_string();
            i += 1;
            continue;
        }
        // Steps may be unnamed (`- uses:` with no `- name:` above),
        // so strip one leading list marker before matching. An inline
        // list item carries its own boundary: siblings sit at the same
        // indent, so the body ends there. A bare `uses:` key belongs to
        // the `- name:` item above it, whose dash sits two spaces
        // further left.
        let is_list_item = trimmed.starts_with("- ");
        let uses_candidate = trimmed.strip_prefix("- ").unwrap_or(trimmed).trim_start();
        if !(uses_candidate.starts_with("uses:") && uses_candidate.contains("actions/cache")) {
            i += 1;
            continue;
        }
        if is_list_item {
            step = "<unnamed>".to_string();
        }
        let uses_indent = indent_of(lines[i]);
        let step_end = if is_list_item {
            uses_indent
        } else {
            uses_indent.saturating_sub(2)
        };
        // The step body runs until the next sibling item or mapping.
        let mut body_end = i + 1;
        while body_end < lines.len() {
            let probe = lines[body_end].trim_start();
            if probe.is_empty() || probe.starts_with('#') {
                body_end += 1;
                continue;
            }
            if indent_of(lines[body_end]) <= step_end {
                break;
            }
            body_end += 1;
        }
        // The `key:` may sit before or after `path:`, so resolve it
        // over the whole body first.
        let mut key = String::new();
        for candidate in lines.iter().take(body_end).skip(i + 1) {
            let candidate = candidate.trim_start();
            if candidate.is_empty() || candidate.starts_with('#') {
                continue;
            }
            if candidate == "key:" || candidate.starts_with("key: ") {
                key = candidate["key:".len()..].trim().to_string();
                break;
            }
        }
        // `restore-keys:` gets the same whole-body treatment: inline
        // scalar, or the following more-indented block lines joined.
        let mut restore_keys = String::new();
        for idx in (i + 1)..body_end {
            let candidate = lines[idx].trim_start();
            if candidate.is_empty() || candidate.starts_with('#') {
                continue;
            }
            if candidate == "restore-keys:" || candidate.starts_with("restore-keys: ") {
                let rest = candidate["restore-keys:".len()..].trim();
                if rest.is_empty() || rest.starts_with('|') || rest.starts_with('>') {
                    let restore_indent = indent_of(lines[idx]);
                    let mut parts: Vec<&str> = Vec::new();
                    for follow in lines.iter().skip(idx + 1).take(body_end - idx - 1) {
                        let entry = follow.trim_start();
                        if entry.is_empty() || entry.starts_with('#') {
                            continue;
                        }
                        if indent_of(follow) <= restore_indent {
                            break;
                        }
                        parts.push(entry.trim());
                    }
                    restore_keys = parts.join("\n");
                } else {
                    restore_keys = rest.to_string();
                }
                break;
            }
        }
        let mut j = i + 1;
        while j < body_end {
            let inner = lines[j].trim_start();
            if inner.is_empty() || inner.starts_with('#') {
                j += 1;
                continue;
            }
            if inner == "path:"
                || inner.starts_with("path: ")
                || inner.starts_with("path: |")
                || inner.starts_with("path: >")
            {
                let path_indent = indent_of(lines[j]);
                // A `path: |` / `path: >` suffix is a YAML block-scalar
                // header (with optional chomping/indent indicators), not
                // a cached path: only an inline scalar after `path:`
                // counts as an entry here.
                let rest = inner["path:".len()..].trim();
                if !rest.is_empty() && !rest.starts_with('|') && !rest.starts_with('>') {
                    found.push((
                        step.clone(),
                        rest.to_string(),
                        key.clone(),
                        restore_keys.clone(),
                    ));
                }
                j += 1;
                while j < lines.len() {
                    let entry = lines[j].trim_start();
                    if entry.is_empty() || entry.starts_with('#') {
                        j += 1;
                        continue;
                    }
                    if indent_of(lines[j]) <= path_indent {
                        break;
                    }
                    // Literal `path: |` blocks hold bare lines; a block
                    // sequence would hold `- ` items. Accept both so the
                    // guard cannot be dodged by restyling the list.
                    let item = entry.strip_prefix("- ").unwrap_or(entry);
                    found.push((
                        step.clone(),
                        item.trim().to_string(),
                        key.clone(),
                        restore_keys.clone(),
                    ));
                    j += 1;
                }
                break;
            }
            j += 1;
        }
        i += 1;
    }
    found
}

/// No workflow cache restores build outputs or binaries: registry and
/// git caches are content-addressed by the lockfile, while `target/`
/// and `~/.cargo/bin/` carry tree-specific state that poisons
/// callers on a different tree with the same lockfile. `target/` is
/// allowed only in TARGET_EXEMPT_WORKFLOWS (miri's deliberate
/// same-run sharing); `~/.cargo/bin/` is banned everywhere with no
/// exemption.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/*.yml from the repository checkout layout"
)]
fn workflow_cache_excludes_build_outputs() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let workflows = resolver.root().join(".github/workflows/")?;
    let mut names: Vec<String> = resolver
        .read_dir_entries(&workflows)?
        .iter()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".yml") || name.ends_with(".yaml"))
        .collect();
    names.sort();
    assert!(
        !names.is_empty(),
        "expected workflow files under .github/workflows"
    );
    let mut checked = 0;
    for name in &names {
        let target_exempt = TARGET_EXEMPT_WORKFLOWS.contains(&name.as_str());
        let text = resolver.read_to_string(&workflows.join(name)?)?;
        for (step, entry, key, _restore_keys) in cache_step_paths(&text) {
            checked += 1;
            assert!(
                !is_bin_entry(&entry),
                "workflow {name} step {step:?} caches poisonable path {entry:?}: \
                 restore only registry/git caches, never ~/.cargo/bin/"
            );
            if !target_exempt {
                assert!(
                    !is_target_entry(&entry),
                    "workflow {name} step {step:?} caches poisonable path {entry:?} (key {key:?}): \
                     restore only registry/git caches, never target/"
                );
            } else if is_target_entry(&entry) {
                assert!(
                    key.contains("github.sha") || key.contains("github.run_id"),
                    "workflow {name} step {step:?} caches target/ with unscoped key {key:?}: \
                     scope exempt target/ caches to the commit or run so different sources rebuild"
                );
            }
        }
    }
    assert!(
        checked > 0,
        "expected at least one actions/cache step in .github/workflows"
    );
    Ok(())
}

/// The cache-seed workflow refreshes the rust-checks caches on
/// the default branch weekly: PR-run caches are scoped to
/// `refs/pull/N/merge` and cannot seed sibling PRs, which
/// restore only from their base branch or the default branch.
/// Every rust-checks cache step must have an exact (path, key,
/// restore-keys) mirror here, or PRs restore from a cache the
/// seed never refreshes. The seed runs on schedule and manual
/// dispatch only: push runs belong to rust-checks, which writes
/// the branch keys itself, and a second writer racing it for
/// the same key on lockfile changes gains nothing. It installs
/// only the prebuilt release engine before the restore, and
/// populates only on a cache miss.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/*.yml from the repository checkout layout"
)]
fn cache_seed_shares_registry_key_with_rust_checks() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let workflows = resolver.root().join(".github/workflows/")?;
    let seed = resolver.read_to_string(&workflows.join("oxdock-cache-seed.yml")?)?;
    let checks = resolver.read_to_string(&workflows.join("oxdock-rust-checks.yml")?)?;
    // No key filter: every rust-checks cache step must mirror here.
    let shapes = |text: &str| {
        cache_step_paths(text)
            .into_iter()
            .map(|(_, entry, key, restore_keys)| (key, entry, restore_keys))
            .collect::<std::collections::BTreeSet<_>>()
    };
    let seed_shapes = shapes(&seed);
    let check_shapes = shapes(&checks);
    assert!(
        !check_shapes.is_empty(),
        "rust-checks must declare at least one cache step to seed"
    );
    assert_eq!(
        seed_shapes, check_shapes,
        "cache-seed must mirror every rust-checks cache step (key, path, restore-keys) exactly"
    );
    let mut on_lines = Vec::new();
    let mut in_on = false;
    for line in seed.lines() {
        if !in_on {
            in_on = line == "on:";
            continue;
        }
        if !line.trim().is_empty() && !line.trim_start().starts_with('#') && indent_of(line) == 0 {
            break;
        }
        on_lines.push(line);
    }
    assert!(in_on, "cache-seed must declare an on: trigger block");
    assert!(
        on_lines
            .iter()
            .any(|line| line.trim_start().starts_with("schedule:")),
        "cache-seed must run on a weekly schedule to refresh the default branch entry"
    );
    assert!(
        !on_lines
            .iter()
            .any(|line| line.trim_start().starts_with("push:")),
        "cache-seed must not declare a push trigger: rust-checks push runs already write the branch keys, and concurrent saves race on the same key"
    );
    let cache_at = seed
        .find("uses: actions/cache@v4")
        .context("cache-seed must declare an actions/cache step")?;
    let fetch_at = seed
        .find("cargo\", \"fetch\"")
        .context("cache-seed must populate via cargo fetch")?;
    assert!(
        cache_at < fetch_at,
        "cache-seed must restore the cache before fetching"
    );
    let toolchain_at = seed
        .find("uses: dtolnay/rust-toolchain")
        .context("cache-seed must install Rust to fetch on miss")?;
    assert!(
        cache_at < toolchain_at && toolchain_at < fetch_at,
        "cache-seed must install Rust after the restore and before fetching"
    );
    assert_eq!(
        seed.matches("steps.cache.outputs.cache-hit != 'true'")
            .count(),
        2,
        "both cache-seed population steps (toolchain, fetch) must gate on exact cache miss"
    );
    assert!(
        seed.contains("CARGO_HELPERS::LOCKFILE_HASH()"),
        "cache-seed must hash via the single owner CARGO_HELPERS::LOCKFILE_HASH"
    );
    assert!(
        seed.contains("OXDOCK_ENGINE_SOURCE: release")
            && !seed.contains("OXDOCK_ENGINE_SOURCE: local")
            && !seed.contains("hashFiles("),
        "cache-seed must use the prebuilt release engine, never a local source build or a hash shim"
    );
    let engine_at = seed
        .find("Install OxDock engine")
        .context("cache-seed must install the engine to hash the lockfile")?;
    assert!(
        engine_at < cache_at,
        "cache-seed installs the release engine before the cache restore; release binaries never touch the registry"
    );
    let helpers = resolver.read_to_string(
        &resolver
            .root()
            .join(".github/scripts/helpers/cargo-helpers.oxfile")?,
    )?;
    assert!(
        helpers.contains("HASH_SHA256(PATH_JOIN(env:GITHUB_WORKSPACE, \"Cargo.lock\"))"),
        "LOCKFILE_HASH must stay the raw-file SHA-256 so seed and rust-checks keys coincide"
    );
    assert!(
        !seed.contains("cargo test") && !seed.contains("cargo clippy"),
        "cache-seed must stay lightweight: fetch only, no test matrices"
    );
    Ok(())
}

/// An unnamed `- uses: actions/cache` step ends at the next sibling
/// `- ` item: a later step's `path:` must not be attributed to the
/// cache step, and the cache step reports as unnamed rather than
/// inheriting the previous step's name.
#[test]
fn cache_step_paths_stops_at_sibling_boundary() {
    let text = indoc::indoc! {r#"
        jobs:
          x:
            steps:
              - name: Previous
                run: echo hi
              - uses: actions/cache@v4
                with:
                  path: |
                    ~/.cargo/registry/index/
                  key: cache-key
              - name: Upload
                uses: actions/upload-artifact@v4
                with:
                  path: target/out
        "#};
    let found = cache_step_paths(text);
    assert_eq!(
        found,
        vec![(
            "<unnamed>".to_string(),
            "~/.cargo/registry/index/".to_string(),
            "cache-key".to_string(),
            String::new(),
        )],
        "sibling step paths must not leak into the unnamed cache step"
    );
}
