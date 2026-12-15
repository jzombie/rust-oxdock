//! Release pipeline contract tests: the reusable workflow's shape,
//! not any ecosystem script's behavior. Ecosystem behavior (the Rust
//! preset phases, the notes gate) lives in release_preset_conformance;
//! this file pins the workflow's inputs, matrix fan-out, asset
//! verification, and trigger parity so a structural break fails here
//! instead of on release day.

use anyhow::{Context, Result};
use oxdock_fs::{GuardedPath, PathResolver, to_forward_slashes};

fn repo_root() -> Result<String> {
    // Same layout derivation as docs_conformance: normalize separators
    // first since Windows CARGO_MANIFEST_DIR uses backslashes.
    let manifest_dir = to_forward_slashes(
        &std::env::var(oxdock_fs::env::cargo::MANIFEST_DIR)
            .context("CARGO_MANIFEST_DIR missing")?,
    );
    Ok(manifest_dir
        .strip_suffix("crates/oxdock-logic-tests")
        .context("test must live under crates/oxdock-logic-tests")?
        .trim_end_matches('/')
        .to_string())
}

/// Minimal workflow header scanner: each `key:` line at indent N pops
/// the stack to N and pushes its dotted path; list items and blanks
/// never disturb mapping ancestry. Stops at top-level `jobs:` and
/// rejects tab indentation, so `run: |` block scalars below cannot
/// pollute the key map. Returns child keys plus scalar values per
/// path. Enough to pin nesting without a YAML dependency.
fn scan_workflow_header(
    text: &str,
) -> (
    std::collections::HashMap<String, Vec<String>>,
    std::collections::HashMap<String, String>,
) {
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut children: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut values: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for line in text.lines() {
        if line == "jobs:" {
            break;
        }
        let trimmed = line.trim_start();
        assert!(
            !line[..line.len() - trimmed.len()].contains('\t'),
            "workflow header must not use tab indentation: {line:?}"
        );
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('-') {
            continue;
        }
        let Some(colon) = trimmed.find(':') else {
            continue;
        };
        let (key, rest) = trimmed.split_at(colon);
        if key.contains(' ') || !(rest == ":" || rest.starts_with(": ")) {
            continue;
        }
        let indent = line.len() - trimmed.len();
        while stack.last().is_some_and(|(n, _)| *n >= indent) {
            stack.pop();
        }
        let path = match stack.last() {
            Some((_, parent)) => format!("{parent}.{key}"),
            None => key.to_string(),
        };
        if let Some((_, parent)) = stack.last() {
            children
                .entry(parent.clone())
                .or_default()
                .push(key.to_string());
        }
        children.entry(path.clone()).or_default();
        let value = rest[1..].trim().to_string();
        if !value.is_empty() {
            values.insert(path.clone(), value);
        }
        stack.push((indent, path));
    }
    (children, values)
}

/// The workflow declares staging_branch under both triggers with
/// proper nesting: the earlier indentation break placed the dispatch
/// input as a peer of `inputs:`, which GitHub rejects at load. Key
/// paths resolve structurally (indent stack, not string matching), so
/// a misnested key or malformed children fail the test.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/rust-release.yml from the repository checkout layout"
)]
fn release_workflow_declares_staging_branch_on_both_triggers() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/rust-release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    let (children, _) = scan_workflow_header(&text);
    for trigger in ["on.workflow_dispatch.inputs", "on.workflow_call.inputs"] {
        let path = format!("{trigger}.staging_branch");
        assert!(
            children.contains_key(&path),
            "workflow must nest staging_branch under {trigger}"
        );
        for child in ["description", "required", "default", "type"] {
            assert!(
                children[&path].iter().any(|i| i == child),
                "{path} must declare {child}"
            );
        }
    }
    Ok(())
}

/// The workflow declares the downstream contract inputs under both
/// triggers: `release_oxfile` selects the three-phase script and
/// `targets` tunes the Rust preset's platforms. A caller-side input
/// missing from either trigger fails here instead of silently
/// ignoring the downstream's declaration.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/rust-release.yml from the repository checkout layout"
)]
fn release_workflow_declares_contract_inputs_on_both_triggers() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/rust-release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    let (children, _) = scan_workflow_header(&text);
    for trigger in ["on.workflow_dispatch.inputs", "on.workflow_call.inputs"] {
        for input in ["release_oxfile", "targets"] {
            let path = format!("{trigger}.{input}");
            assert!(
                children.contains_key(&path),
                "workflow must nest {input} under {trigger}"
            );
            for child in ["description", "required", "default", "type"] {
                assert!(
                    children[&path].iter().any(|i| i == child),
                    "{path} must declare {child}"
                );
            }
        }
    }
    Ok(())
}

/// The build matrix fans out over the resolve phase, and the release
/// job verifies exact assets: no hardcoded triples, no substring
/// `contains()` gates, no glob that a crate named `raw-*` can
/// collide with. Leg uploads are namespaced (`leg-<name>`) so the
/// download side matches exactly one glob.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/rust-release.yml from the repository checkout layout"
)]
fn release_matrix_and_assets_come_from_resolve() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/rust-release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    assert!(
        text.contains("leg: ${{ fromJson(needs.resolve.outputs.matrix_json) }}"),
        "the build matrix must fan out over resolve legs"
    );
    assert!(
        text.contains("runs-on: ${{ matrix.leg.os }}"),
        "each leg must carry its own runner"
    );
    assert!(
        text.contains("name: leg-${{ matrix.leg.name }}"),
        "leg uploads must be namespaced per leg"
    );
    assert!(
        text.contains("pattern: \"leg-*\""),
        "the download side must match exactly the leg namespace"
    );
    for banned in [
        "contains(needs.resolve.outputs.artifacts_space",
        "pattern: \"*-*.tar.gz\"",
        "pattern: \"raw-*\"",
        "matrix_json != '[]'",
        "run: oxdock ${{",
        "if [ \"${{ needs.resolve",
    ] {
        assert!(
            !text.contains(banned),
            "the pipeline must not match artifacts by substring, bare glob, or interpolated shell: {banned}"
        );
    }
    assert!(
        text.contains("needs.resolve.outputs.has_artifacts == 'true'"),
        "matrix and artifact steps must switch on the validated has_artifacts flag"
    );
    assert!(
        text.contains("oxdock \"$SCRIPT_PATH\""),
        "script execution must quote the resolved path"
    );
    assert!(
        text.contains("if-no-files-found: error"),
        "empty leg uploads must fail the build"
    );
    Ok(())
}

/// The pin is derived once and the engine is bootstrapped from one
/// script: per-job `GITHUB_WORKFLOW_REF` derivations and inline tar
/// extractions drift, so they fail here.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/rust-release.yml from the repository checkout layout"
)]
fn release_engine_comes_from_one_bootstrap() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/rust-release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    assert_eq!(
        text.matches("GITHUB_WORKFLOW_REF##").count(),
        1,
        "the pipeline pin derives exactly once, in resolve"
    );
    assert!(
        text.contains("needs.resolve.outputs.pipeline_ref"),
        "validate, build, and release must consume the resolve pin"
    );
    assert!(
        !text.contains("tar -xzf"),
        "engine extraction must live in the bootstrap script, not inline YAML"
    );
    assert!(
        !text.contains("dtolnay/rust-toolchain"),
        "the workflow must not install a language toolchain: legs own their toolchains"
    );
    let bootstrap = resolver.read_to_string(
        &resolver
            .root()
            .join(".github/scripts/bootstrap-engine.sh")?,
    )?;
    for required in [
        "GH_TOKEN is empty",
        "--force-local",
        "RUNNER_TEMP/pipeline-bin",
        "command -v cargo",
    ] {
        assert!(
            bootstrap.contains(required),
            "bootstrap-engine.sh must handle {required}"
        );
    }
    Ok(())
}

/// Tag identity guards publish atomicity on both sides of the
/// matrix: validate predicts the conflict before any build, and
/// release re-checks before the registry publish. Tag creation is
/// idempotent so resumed runs converge instead of aborting.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/rust-release.yml from the repository checkout layout"
)]
fn release_tag_guard_precedes_publish() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/rust-release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    let validate_at = text.find("name: validate").context("validate job")?;
    let build_at = text.find("name: build").context("build job")?;
    let validate_tag = text[validate_at..build_at].find("Check the tag identity");
    assert!(
        validate_tag.is_some(),
        "validate must check tag identity before the matrix"
    );
    let release_at = text.find("name: release").context("release job")?;
    let release_body = &text[release_at..];
    let pre_check = release_body
        .find("Check the tag identity")
        .context("release tag pre-check")?;
    let publish = release_body
        .find("Run the publish phase")
        .context("publish phase")?;
    assert!(
        pre_check < publish,
        "the tag-identity check must run before the publish phase"
    );
    assert!(
        release_body.contains("if ! git rev-parse -q --verify"),
        "tag creation must be idempotent for resume convergence"
    );
    Ok(())
}

/// Push-trigger parity with the manifest: `release_branch` in the root
/// Cargo.toml is the single source of truth for the staging branch, so
/// rust-checks and install-smoke must list exactly that branch under
/// on.push.branches (alongside main, which covers the merge-back).
/// A manifest rename without a trigger update would silently stop
/// post-merge CI on the staging branch.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository manifest and workflows from the checkout layout"
)]
fn push_triggers_track_manifest_release_branch() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let manifest_text = resolver.read_to_string(&resolver.root().join("Cargo.toml")?)?;
    let document: toml_edit::DocumentMut = manifest_text
        .parse()
        .context("root Cargo.toml must parse")?;
    let branch = document["workspace"]["metadata"]["oxdock"]["release_branch"]
        .as_str()
        .context("workspace.metadata.oxdock release_branch must exist")?;
    for workflow in [
        ".github/workflows/rust-checks.yml",
        ".github/workflows/install-smoke.yml",
    ] {
        let text = resolver.read_to_string(&resolver.root().join(workflow)?)?;
        let (_, values) = scan_workflow_header(&text);
        let branches = values
            .get("on.push.branches")
            .context(format!("{workflow} must declare on.push.branches"))?;
        let listed: Vec<String> = branches
            .trim_start_matches('[')
            .trim_end_matches(']')
            .split(',')
            .map(|part| part.trim().to_string())
            .collect();
        assert!(
            listed.iter().any(|i| i == branch),
            "{workflow} on.push.branches {listed:?} must list manifest release_branch '{branch}'"
        );
        assert!(
            listed.iter().any(|i| i == "main"),
            "{workflow} on.push.branches {listed:?} must keep main for merge-back coverage"
        );
    }
    Ok(())
}

/// The unattached-file check scans with find, never shell globs:
/// a `set -f` + `target/artifacts/*` loop never expands and checks
/// nothing, silently passing stragglers.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/rust-release.yml from the repository checkout layout"
)]
fn release_unattached_check_uses_find_not_glob() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/rust-release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    let at = text
        .find("Check for unattached files")
        .context("unattached check step")?;
    let section = &text[at..];
    let end = section.find("- name:").unwrap_or(section.len());
    let body = &section[..end];
    assert!(
        body.contains("find target/artifacts -mindepth 1 -print0"),
        "the check must enumerate with find (dotfiles and subdirs included)"
    );
    assert!(
        !body.contains("target/artifacts/*"),
        "the check must not glob: {body:.200}"
    );
    assert!(
        !body.contains("set -f"),
        "the check must not disable globbing around a glob loop"
    );
    Ok(())
}

/// Installer ownership is one flag: checksums, the unattached
/// check, and release creation include install.sh/ps1/oxfile only
/// when the Rust preset stages them, so custom scripts never
/// double-attach. sha256sum takes `--` so leading-hyphen names
/// parse as files, not flags.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/rust-release.yml from the repository checkout layout"
)]
fn release_installer_ownership_is_one_flag() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/rust-release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    for step in [
        "Write checksums file",
        "Check for unattached files",
        "Create the GitHub release",
    ] {
        let at = text.find(step).context(format!("{step} step"))?;
        let section = &text[at..];
        let end = section.find("- name:").unwrap_or(section.len());
        let body = &section[..end];
        assert!(
            body.contains("ALLOW_PRESET_INSTALLERS"),
            "{step} must gate installer inclusion on ALLOW_PRESET_INSTALLERS"
        );
    }
    assert!(
        text.contains("xargs -0 sha256sum --"),
        "checksums must pass -- to sha256sum"
    );
    assert!(
        text.matches("ALLOW_PRESET_INSTALLERS: ${{ inputs.release_oxfile")
            .count()
            >= 3,
        "the flag must derive from preset-vs-custom in every consumer"
    );
    Ok(())
}

/// Pipeline checkouts never persist credentials: the checkout
/// moves out of the workspace, so the post-step scrub cannot find
/// the token, and $RUNNER_TEMP/oxdock-pipeline/.git/config would
/// keep it otherwise.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/rust-release.yml from the repository checkout layout"
)]
fn release_pipeline_checkouts_scrub_credentials() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/rust-release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    let checkouts = text.matches("Checkout pipeline source").count();
    assert!(checkouts > 0, "pipeline checkouts must exist");
    assert_eq!(
        text.matches("persist-credentials: false").count(),
        checkouts,
        "every pipeline checkout must scrub credentials"
    );
    Ok(())
}

/// Script picking is one file: the triplicated inline block
/// drifted, so pick-release-script.sh owns trimming, backslash
/// and newline rejection, and realpath confinement.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflow and scripts from the checkout layout"
)]
fn release_pick_script_is_single_owner() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/rust-release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    assert_eq!(
        text.matches("run: bash \"$PIPELINE_DIR/.github/scripts/pick-release-script.sh\"")
            .count(),
        3,
        "resolve, build, and release must all call the pick script"
    );
    assert!(
        !text.contains("release_oxfile must be a workspace-relative path"),
        "the inline pick block must not survive beside the script"
    );
    let script = resolver.read_to_string(
        &resolver
            .root()
            .join(".github/scripts/pick-release-script.sh")?,
    )?;
    for required in [
        "realpath -e",
        "escapes the caller checkout",
        "without backslashes",
        "newlines",
    ] {
        assert!(
            script.contains(required),
            "pick-release-script.sh must handle {required}"
        );
    }
    Ok(())
}

/// Tag identity queries origin first: the old
/// `git fetch ... 2>/dev/null || true` swallowed clobber
/// rejections and transport failures, letting publishing proceed
/// against a stale local tag.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/rust-release.yml from the repository checkout layout"
)]
fn release_tag_identity_queries_origin() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/rust-release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    assert!(
        text.contains("git ls-remote --tags"),
        "tag checks must query origin without swallowing failures"
    );
    assert!(
        text.contains("git fetch --force"),
        "tag checks must force-update the local ref before comparing"
    );
    assert!(
        !text.contains("2>/dev/null || true"),
        "tag checks must not mask clobbers or network errors"
    );
    Ok(())
}
