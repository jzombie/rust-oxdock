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
    ignore = "reads .github/workflows/release.yml from the repository checkout layout"
)]
fn release_workflow_declares_staging_branch_on_both_triggers() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/release.yml")?;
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
    ignore = "reads .github/workflows/release.yml from the repository checkout layout"
)]
fn release_workflow_declares_contract_inputs_on_both_triggers() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/release.yml")?;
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
    ignore = "reads .github/workflows/release.yml from the repository checkout layout"
)]
fn release_matrix_and_assets_come_from_resolve() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/release.yml")?;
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
    ignore = "reads .github/workflows/release.yml from the repository checkout layout"
)]
fn release_engine_comes_from_one_bootstrap() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/release.yml")?;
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
        "echo \"$CARGO_HOME/bin\" >> \"$GITHUB_PATH\"",
        "echo \"CARGO_HOME=$CARGO_HOME\" >> \"$GITHUB_ENV\"",
        "echo \"RUSTUP_HOME=$RUSTUP_HOME\" >> \"$GITHUB_ENV\"",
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
    ignore = "reads .github/workflows/release.yml from the repository checkout layout"
)]
fn release_tag_guard_precedes_publish() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/release.yml")?;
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
        release_body.contains("git tag -f \"v$RELEASE_VERSION\" HEAD"),
        "tag creation must force-point at HEAD for resume convergence"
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

/// The sweep is pipeline-owned DSL, not inline bash: the workflow
/// invokes `gha-release-sweep.oxfile` via `oxdock`, then sorts the
/// swept list for determinism. The script itself owns leg arrival,
/// dotfile, collision, and bare-name checks.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/release.yml from the repository checkout layout"
)]
fn release_sweep_uses_find_not_glob() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    let at = text
        .find("- name: Sweep the staged artifacts")
        .context("sweep step")?;
    let section = &text[at..];
    let end = section[1..]
        .find("- name:")
        .map(|i| i + 1)
        .unwrap_or(section.len());
    let body = &section[..end];
    assert!(
        body.contains("gha-release-sweep.oxfile"),
        "the sweep must invoke the pipeline-owned sweep script"
    );
    assert!(
        body.contains("oxdock \"$SWEEP_SCRIPT\""),
        "the sweep must run through oxdock, not inline bash"
    );
    assert!(
        body.contains("LC_ALL=C sort -u"),
        "the sweep must sort the swept list for determinism"
    );
    assert!(
        !body.contains("target/artifacts"),
        "the sweep must not touch the workspace: {body:.200}"
    );
    // Script-owned checks live in the oxfile, not the YAML.
    let sweep_path = resolver
        .root()
        .join(".github/scripts/gha-release-sweep.oxfile")?;
    let sweep = resolver.read_to_string(&sweep_path)?;
    for needle in [
        "filename collision across legs",
        "unexpected entry under by-leg",
        "leg staged no files",
        "unattachable filename",
    ] {
        assert!(
            sweep.contains(needle),
            "sweep script must fail closed on {needle:?}"
        );
    }
    assert!(
        sweep.contains("/.*"),
        "sweep script must enumerate dotfiles explicitly"
    );
    assert!(
        !sweep.contains("WORKDIR \"{{ env:BY_LEG_DIR }}\""),
        "sweep must not rebase WORKDIR into BY_LEG_DIR"
    );
    Ok(())
}

/// Installer ownership is one flag: checksums, the sweep, and
/// release creation include install.sh/ps1/oxfile only when the
/// Rust preset stages them, so custom scripts never double-attach.
/// sha256sum takes `--` so leading-hyphen names parse as files,
/// not flags.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/release.yml from the repository checkout layout"
)]
fn release_installer_ownership_is_one_flag() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    for step in [
        "- name: Write checksums file",
        "- name: Sweep the staged artifacts",
        "- name: Create the GitHub release",
    ] {
        let at = text.find(step).context(format!("{step} step"))?;
        let section = &text[at..];
        let end = section[1..]
            .find("- name:")
            .map(|i| i + 1)
            .unwrap_or(section.len());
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
    assert_eq!(
        text.matches(
            "ALLOW_PRESET_INSTALLERS: ${{ needs.resolve.outputs.allow_preset_installers }}"
        )
        .count(),
        3,
        "the flag must flow from the resolve output in every consumer"
    );
    assert!(
        text.contains("IS_PRESET: ${{ steps.script.outputs.is_preset }}"),
        "the contract must derive preset-ness from the pick step"
    );
    Ok(())
}

/// The pipeline invokes exactly one exported entry per step via
/// `oxdock --call`: resolve, build, and publish each name their
/// FUNC explicitly, never via phase env dispatch.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/release.yml from the repository checkout layout"
)]
fn release_uses_call_for_phases() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    for entry in [
        "oxdock --call DO_RESOLVE",
        "oxdock --call DO_BUILD",
        "oxdock --call DO_PUBLISH",
    ] {
        assert!(
            text.contains(entry),
            "workflow must invoke {entry:?} via --call"
        );
    }
    assert!(
        !text.contains("OXDOCK_RELEASE_PHASE"),
        "workflow must not dispatch via OXDOCK_RELEASE_PHASE"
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
    ignore = "reads .github/workflows/release.yml from the repository checkout layout"
)]
fn release_pipeline_checkouts_scrub_credentials() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/release.yml")?;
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
    let workflow_path = resolver.root().join(".github/workflows/release.yml")?;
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
    ignore = "reads .github/workflows/release.yml from the repository checkout layout"
)]
fn release_tag_identity_queries_origin() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/release.yml")?;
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
    // Persistent self-hosted runners can retain an unpushed local
    // tag from an aborted run while origin is clean: both checks
    // drop it instead of letting it ride a later push.
    assert_eq!(
        text.matches("git tag -d \"v$RELEASE_VERSION\"").count(),
        2,
        "both tag-identity checks must purge stale local tags"
    );
    // Tag creation force-points at HEAD: the check just verified
    // origin either lacks the tag or points it at HEAD, so `-f`
    // converges resumed runs while a concurrent push of the same
    // tag still fails closed at push time.
    assert!(
        text.contains("git tag -f \"v$RELEASE_VERSION\" HEAD"),
        "tag creation must force-point at HEAD"
    );
    assert!(
        !text.contains("if ! git rev-parse -q --verify"),
        "tag creation must not skip tagging when a stale local tag exists"
    );
    assert!(
        !text.contains("git rev-list -n 1 \"v$RELEASE_VERSION\""),
        "tag lookups must not use an unqualified ref (a branch or file could shadow the tag)"
    );
    assert!(
        text.contains("git rev-list -n 1 \"refs/tags/v$RELEASE_VERSION\" --"),
        "tag lookups must pin the refs/tags namespace with a path separator"
    );
    Ok(())
}

/// Pipeline-staged files stay out of the checkout: leg artifacts,
/// SHA256SUMS, installer copies, and release notes all live under
/// $RUNNER_TEMP/oxdock-release, so clean-tree publishers and npm
/// packing never see pipeline scratch.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/release.yml from the repository checkout layout"
)]
fn release_staging_stays_out_of_workspace() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    assert!(
        !text.contains("target/artifacts") && !text.contains("target/release-notes"),
        "no staged path may live under target/"
    );
    for staged in [
        "OXDOCK_ARTIFACT_OUT: ${{ runner.temp }}/oxdock-release/artifacts",
        "path: ${{ runner.temp }}/oxdock-release/artifacts",
        "ARTIFACT_DIR: ${{ runner.temp }}/oxdock-release/artifacts",
        "RELEASE_NOTES_OUT: ${{ runner.temp }}/oxdock-release/release-notes.md",
    ] {
        assert!(
            text.contains(staged),
            "workflow must stage via the runner-temp dir: {staged}"
        );
    }
    // Persistent self-hosted runners must not leak one run's
    // staging into the next: every job that touches the staging
    // dir clears it right after moving the pipeline checkout in.
    assert_eq!(
        text.matches("rm -rf \"$RUNNER_TEMP/oxdock-release\"")
            .count(),
        3,
        "validate, build, and release must each clear stale staging"
    );
    Ok(())
}

/// Publish-side auth: OIDC for keyless trusted publishing plus a
/// generic token/secret-map for registries without dedicated
/// secrets, so non-Rust ecosystems publish without workflow edits.
/// Permissions ride the caller grant: the release job declares no
/// `permissions:` block of its own (a declared grant would fail
/// every caller granting less), so OIDC and package grants work
/// exactly when the calling job declares them.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/release.yml from the repository checkout layout"
)]
fn release_publish_supports_oidc_and_generic_secrets() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let canonical =
        resolver.read_to_string(&resolver.root().join(".github/workflows/release.yml")?)?;
    // The documented caller snippet carries the full grant:
    // `contents: write` always, OIDC and package grants only when
    // the registries use them.
    let example_at = canonical
        .find("Downstream caller")
        .context("canonical workflow must document the caller snippet")?;
    let example = &canonical[example_at..];
    let open_at = example.find("```").context("snippet must open")?;
    let after_open = &example[open_at + 3..];
    let close_at = after_open.find("```").context("snippet must close")?;
    let snippet = &after_open[..close_at];
    for permission in [
        "permissions:",
        "contents: write",
        "id-token: write",
        "packages: write",
    ] {
        assert!(
            snippet.contains(permission),
            "the caller snippet must document {permission}"
        );
    }
    // No job may declare OIDC or package grants of its own: any
    // such declaration fails callers that grant less at startup. A
    // requesting grant is a YAML block line (six-space indent at
    // line start); `#`-prefixed mentions in comments and the header
    // example document the caller side, not a request.
    assert!(
        !canonical.contains("\n      id-token: write")
            && !canonical.contains("\n      packages: write"),
        "no job may hardcode OIDC or package grants"
    );
    // The release job inherits the caller grant: no permissions
    // block between `environment: release` and its first step.
    let release_at = canonical
        .find("\n  release:\n")
        .context("release job must exist")?;
    let release_body = &canonical[release_at..];
    let steps_at = release_body
        .find("\n    steps:\n")
        .context("release job must have steps")?;
    assert!(
        !release_body[..steps_at].contains("\n    permissions:"),
        "the release job must not declare a permissions block"
    );
    for secret in [
        "PUBLISH_TOKEN:",
        "PUBLISH_SECRETS_JSON:",
        "PUBLISH_TOKEN: ${{ secrets.PUBLISH_TOKEN }}",
        "PUBLISH_SECRETS_JSON: ${{ secrets.PUBLISH_SECRETS_JSON }}",
    ] {
        assert!(
            canonical.contains(secret),
            "workflow must declare and forward {secret}"
        );
    }
    Ok(())
}

/// The publish script receives the resolved version and the staged
/// artifact dir on its environment, so non-Rust publishers upload
/// prebuilt matrix artifacts without hardcoding pipeline internals.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/release.yml from the repository checkout layout"
)]
fn release_publish_receives_artifacts_and_version() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(".github/workflows/release.yml")?;
    let text = resolver.read_to_string(&workflow_path)?;
    let at = text
        .find("Run the publish phase")
        .context("publish phase step")?;
    let section = &text[at..];
    let end = section.find("- name:").unwrap_or(section.len());
    let body = &section[..end];
    for var in [
        "OXDOCK_RELEASE_VERSION: ${{ needs.resolve.outputs.version }}",
        "OXDOCK_ARTIFACT_DIR: ${{ runner.temp }}/oxdock-release/artifacts",
    ] {
        assert!(body.contains(var), "the publish phase must expose {var}");
    }
    Ok(())
}
