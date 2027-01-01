//! Release pipeline shape tests: the reusable prepare workflow, the
//! finalize composite action, and OxDock's own caller workflow. This
//! file pins inputs, matrix fan-out, artifact verification, secret
//! plumbing, and trigger parity so a structural break fails here
//! instead of on release day. Ecosystem behavior (the Rust blocks,
//! the contract gate, the sweep) lives in release_oxdock_conformance.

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

/// Every external `uses: <action>@<ref>` line must pin the
/// action to a full 40-character lowercase hex commit SHA.
/// A mutable tag (`@v7`, `@v4`) can be repointed under a
/// secret-bearing or `pull_request_target` job, silently
/// swapping audited code for unaudited code between runs.
/// Checking one named action per file misses new steps, so
/// this inspects every non-local `uses:` (same-repo `./` and
/// `$/` references carry their own commit and are exempt;
/// comment lines are documentation, not steps).
fn assert_all_external_actions_sha_pinned(text: &str, what: &str) {
    let mut found = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("uses: ") else {
            continue;
        };
        let target = rest.split_whitespace().next().unwrap_or("");
        if target.starts_with("./") || target.starts_with("$/") {
            continue;
        }
        found = true;
        let pin = target.rsplit('@').next().unwrap_or("");
        assert!(
            target.contains('@')
                && pin.len() == 40
                && pin
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "{what} must pin every external action to a 40-character hex commit SHA, got {target:?} in {line:?}"
        );
    }
    assert!(found, "{what} must use at least one external action");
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

/// The branch list declared by `on.push.branches` in a scanned
/// workflow header, split from its inline `[a, b]` spelling.
fn listed_push_branches(values: &std::collections::HashMap<String, String>) -> Option<Vec<String>> {
    values.get("on.push.branches").map(|branches| {
        branches
            .trim_start_matches('[')
            .trim_end_matches(']')
            .split(',')
            .map(|part| part.trim().to_string())
            .collect()
    })
}

fn read_repo(path: &str) -> Result<String> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let workflow_path = resolver.root().join(path)?;
    // Windows checkouts deliver CRLF; conformance asserts on LF
    // shape, so normalize at this single read owner.
    Ok(line_ending::LineEnding::normalize(
        &resolver.read_to_string(&workflow_path)?,
    ))
}

/// The render post-hook regenerates the committed root
/// installers: `.oxdock-render.json` declares it, and both scripts
/// parse. The regeneration itself lives outside
/// `oxdock-render` (hook script plus `--call` wrapper over
/// the shared pipeline resolvers), so generic render runs in
/// repos without the hook never touch installer files.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .oxdock-render.json and hook scripts from the repository checkout layout"
)]
fn render_hook_regenerates_root_installers() -> Result<()> {
    let config = read_repo(".oxdock-render.json")?;
    assert!(
        config.contains(".github/scripts/internal/render-root-installers.oxfile"),
        ".oxdock-render.json post hook regenerates root installers"
    );
    let hook = read_repo(".github/scripts/internal/render-root-installers.oxfile")?;
    oxdock_core::parse_script(&hook).context("render hook failed to parse")?;

    // Traced run against a fixture manifest: the hook derives
    // bases, product, and pinned version from the manifest and
    // invokes the installer crate with a literal argv list.
    let temp = GuardedPath::tempdir()?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("Cargo.toml")?,
        indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "1.2.3"
            repository = "https://example.com/acme/widget"
            [workspace.metadata.release]
            github.bins = ["widget"]
            github.installer_variant = "generic"
        "#}
        .as_bytes(),
    )?;
    let mut io = oxdock_core::ExecIo::new();
    io.insert_inherit_env(
        "OXDOCK_WORKSPACE_ROOT",
        root.as_path().display().to_string(),
    );
    io.insert_inherit_env("CRATE_VERSION", "");
    let engine: oxdock_core::Engine<oxdock_logic_tests::recording::RecordingManager> =
        oxdock_core::Engine::new_custom().with_io(io);
    let parsed = oxdock_core::parse_script_with_modules(&hook, engine.module_table())
        .context("render hook failed to parse with modules")?;
    let manager = oxdock_logic_tests::recording::RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    engine
        .run_steps_on(fs, &parsed, manager.clone())
        .context("render hook run failed")?;
    let calls = oxdock_logic_tests::recording::argv_calls(&manager.calls());
    let expected: Vec<String> = [
        "cargo",
        "run",
        "--quiet",
        "--locked",
        "-p",
        "oxdock-installer",
        "--",
        "--product",
        "widget",
        "--variant",
        "generic",
        "--latest-base",
        "https://example.com/acme/widget/releases/latest/download",
        "--tag-base",
        "https://example.com/acme/widget/releases/download",
        "--out-dir",
        ".",
    ]
    .iter()
    .map(|part| (*part).to_string())
    .collect();
    assert!(
        calls.iter().any(|argv| argv == &expected),
        "hook must invoke the installer crate with the manifest-derived argv, got {calls:?}"
    );
    // No github table at all: the hook no-ops instead of crashing on
    // the unguarded table or variant reads.
    setup.write_file(
        &root.join("Cargo.toml")?,
        indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "1.2.3"
            repository = "https://example.com/acme/widget"
            [workspace.metadata.release]
            release_branch = "pre-release"
        "#}
        .as_bytes(),
    )?;
    let manager = oxdock_logic_tests::recording::RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    engine
        .run_steps_on(fs, &parsed, manager.clone())
        .context("render hook without installer_variant must no-op")?;
    assert!(
        oxdock_logic_tests::recording::argv_calls(&manager.calls()).is_empty(),
        "hook without installer_variant must not invoke the installer crate"
    );
    // installer_product without bins: the override wins and the
    // absent bins list is never indexed.
    setup.write_file(
        &root.join("Cargo.toml")?,
        indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "1.2.3"
            repository = "https://example.com/acme/widget"
            [workspace.metadata.release.github]
            installer_variant = "generic"
            installer_product = "widget"
        "#}
        .as_bytes(),
    )?;
    let manager = oxdock_logic_tests::recording::RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    engine
        .run_steps_on(fs, &parsed, manager.clone())
        .context("render hook with product override and no bins failed")?;
    let calls = oxdock_logic_tests::recording::argv_calls(&manager.calls());
    assert!(
        calls.iter().any(|argv| argv == &expected),
        "product override without bins must reach the installer crate: {calls:?}"
    );
    Ok(())
}

/// The grouped release schema is the only spelling left in the
/// pipeline surface: none of the eleven deleted flat release_*
/// keys may reappear in the manifest or the pipeline scripts.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads pipeline scripts and workflows from the repository checkout layout"
)]
fn grouped_release_schema_bans_flat_keys() -> Result<()> {
    let banned = [
        "release_bins",
        "release_targets",
        "release_artifacts",
        "release_build_args",
        "release_first_leg_assets",
        "release_installer_variant",
        "release_installer_latest_base",
        "release_installer_tag_base",
        "release_installer_product",
        "release_publish_crates_io",
        "release_github_release",
    ];
    for path in [
        "Cargo.toml",
        ".github/scripts/release/oxdock-release.oxfile",
        ".github/scripts/release/helpers/rust-helpers.oxfile",
        ".github/scripts/internal/render-root-installers.oxfile",
        ".github/workflows/generic-prepare-release.yml",
    ] {
        let text = read_repo(path)?;
        for key in banned {
            assert!(
                !text.contains(key),
                "{path} must not carry the deleted flat key {key}"
            );
        }
    }
    Ok(())
}

/// The schema enforcer is the OxDock engine schema, not an
/// oxfile allowlist: rust-helpers delegates to
/// VALIDATE_OXDOCK_ENGINE_SCHEMA and the hand-rolled unknown-key
/// collector stays deleted.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads pipeline scripts from the repository checkout layout"
)]
fn release_schema_enforced_by_engine_schema() -> Result<()> {
    let text = read_repo(".github/scripts/release/helpers/rust-helpers.oxfile")?;
    assert!(
        text.contains("VALIDATE_OXDOCK_ENGINE_SCHEMA(\"oxdock.release\""),
        "ASSERT_RELEASE_SCHEMA must delegate to the OxDock engine schema validator"
    );
    assert!(
        !text.contains("COLLECT_UNKNOWN_KEYS"),
        "hand-rolled schema collector must stay deleted"
    );
    Ok(())
}

/// The prepare workflow declares staging_branch, release_oxfile,
/// and pre_build_artifact under both triggers, and nothing else:
/// bins, artifacts, targets,
/// and binaries left with the deleted preset. A caller-side input
/// missing from either trigger fails here instead of silently
/// ignoring the downstream's declaration.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/generic-prepare-release.yml from the repository checkout layout"
)]
fn release_workflow_declares_contract_inputs_on_both_triggers() -> Result<()> {
    let text = read_repo(".github/workflows/generic-prepare-release.yml")?;
    let (children, _) = scan_workflow_header(&text);
    for trigger in ["on.workflow_dispatch.inputs", "on.workflow_call.inputs"] {
        for input in ["release_oxfile", "staging_branch", "pre_build_artifact"] {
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
        for removed in ["bins", "artifacts", "targets", "binaries"] {
            assert!(
                !children.contains_key(&format!("{trigger}.{removed}")),
                "preset input {removed} must not survive the generic split"
            );
        }
    }
    Ok(())
}

/// The build matrix fans out over the resolve phase, and the stage
/// job verifies exact assets: no hardcoded triples, no substring
/// `contains()` gates, no glob that a crate named `raw-*` can
/// collide with. Leg uploads are namespaced (`leg-<name>`) so the
/// download side matches exactly one glob.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/generic-prepare-release.yml from the repository checkout layout"
)]
fn release_matrix_and_assets_come_from_resolve() -> Result<()> {
    let text = read_repo(".github/workflows/generic-prepare-release.yml")?;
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
        "IS_PRESET",
        "ALLOW_PRESET",
        "HAS_TARBALL",
        "has_tarball",
        "artifacts_space",
        "artifacts_json",
    ] {
        assert!(
            !text.contains(banned),
            "the pipeline must not match artifacts by substring, bare glob, interpolated shell, or preset plumbing: {banned}"
        );
    }
    // The pre-build hook contract stages its artifact dir in
    // this one env var; no other OXDOCK_ plumbing may grow
    // here. Scan whole [A-Z0-9_] identifiers so a longer name
    // sharing the prefix cannot slip through a substring strip.
    let is_ident_char = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
    for token in text.split(|c| !is_ident_char(c)) {
        if token.starts_with("OXDOCK_") {
            assert_eq!(
                token, "OXDOCK_PRE_BUILD_ARTIFACT_DIR",
                "the pipeline must not grow new OXDOCK_ env plumbing beyond the pre-build artifact dir"
            );
        }
    }
    assert!(
        text.contains("needs.resolve.outputs.has_artifacts == 'true'"),
        "matrix and artifact steps must switch on the validated has_artifacts flag"
    );
    assert!(
        text.contains("oxdock --call DO_RESOLVE \"$SCRIPT_PATH\""),
        "resolve must invoke the entry with the quoted script path"
    );
    assert!(
        text.contains("oxdock --call DO_BUILD \"$SCRIPT_PATH\""),
        "build must invoke the entry with the quoted script path"
    );
    assert!(
        text.contains("oxdock \"$SWEEP_SCRIPT\""),
        "the sweep must run through oxdock with the quoted script path"
    );
    assert!(
        !text.contains("STAGE_RELEASE_NOTES"),
        "pipeline must not stage notes via --call (DO_RESOLVE owns the file)"
    );
    assert!(
        !text.contains("oxdock --call GET_CHANGELOG_VERSION_NOTES"),
        "pipeline must not chain the getter through bash (JSON quoting corrupts newlines)"
    );
    assert!(
        !text.contains("oxdock --call COMPOSE_RELEASE_NOTES"),
        "pipeline must not chain composition through bash (interpolation owns it)"
    );
    assert!(
        !text.contains("oxdock --call CREATE_RELEASE_NOTES"),
        "pipeline must not write notes via --call (DO_RESOLVE owns the file)"
    );
    assert!(
        text.contains("[ \"$RELEASE_CONFIRM\" != \"$RELEASE_VERSION\" ]"),
        "resolve must refuse a mismatched confirmation before publishing notes"
    );
    assert!(
        text.contains("tr -d '[:space:]'"),
        "resolve must fail closed on empty or whitespace-only notes"
    );
    assert!(
        text.contains("name: release-notes"),
        "resolve must upload the notes artifact for stage"
    );
    assert!(
        text.contains("name: Download the release notes"),
        "stage must download the resolve notes verbatim"
    );
    assert!(
        text.contains("if-no-files-found: error"),
        "empty leg uploads must fail the build"
    );
    Ok(())
}

/// The optional caller pre-build hook is generic machinery:
/// DETECT owns validation, path-chain probes, the tracked
/// check, and stale clearing in `prepare-release/pre-build-hook.oxfile`;
/// the YAML wires DETECT and CLEANUP to that script and runs
/// the caller hook directly as a top-level process, so its
/// INHERIT_ENV sees the full runner environment and no probe
/// lives in the workflow. The wrapper and its render template
/// declare and forward the input, and no caller-specific names
/// may appear in the generic pipeline. Executed
/// DETECT/CLEANUP boundary cases live with the other script
/// suites in `release_oxdock_conformance`.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/generic-prepare-release.yml from the repository checkout layout"
)]
fn release_pre_build_hook_stages_runs_and_cleans_up() -> Result<()> {
    let text = read_repo(".github/workflows/generic-prepare-release.yml")?;
    let script_path =
        "$PIPELINE_DIR/.github/scripts/internal/prepare-release/pre-build-hook.oxfile";
    for required in [
        "- name: Detect pre-build hook",
        "id: pre-build-hook",
        "PRE_BUILD_ARTIFACT: ${{ inputs.pre_build_artifact }}",
        &format!("oxdock --call DETECT \"{script_path}\""),
        "GITHUB_OUTPUT=\"${GITHUB_OUTPUT//",
        "export PIPELINE_DIR GITHUB_WORKSPACE GITHUB_OUTPUT",
        "- name: Download pre-build artifact",
        "if: ${{ steps.pre-build-hook.outputs.download == 'true' }}",
        "actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8",
        "name: ${{ inputs.pre_build_artifact }}",
        "path: .oxdock-pre-build-artifact",
        "- name: Run pre-build hook",
        "if: ${{ steps.pre-build-hook.outputs.present == 'true' }}",
        "STAGE_ARTIFACT: ${{ steps.pre-build-hook.outputs.download }}",
        "export OXDOCK_PRE_BUILD_ARTIFACT_DIR=.oxdock-pre-build-artifact",
        "unset OXDOCK_PRE_BUILD_ARTIFACT_DIR",
        "oxdock .oxdock/hooks/pre-build.oxfile",
        "- name: Remove pre-build artifact staging",
        "if: ${{ always() && steps.pre-build-hook.outputs.download == 'true' }}",
        &format!("oxdock --call CLEANUP \"{script_path}\""),
        "oxdock --call DO_BUILD \"$SCRIPT_PATH\"",
    ] {
        assert!(
            text.contains(required),
            "pre-build hook wiring must include {required}"
        );
    }
    // One owner: validation, probes, and staging removal live
    // in the script, so the workflow carries none of the old
    // inline shell and no step restates the artifact gate.
    for banned in [
        "docker-embed",
        "prebuilt-containers",
        "non_space=",
        "[[:cntrl:]]",
        "git ls-files",
        "inputs.pre_build_artifact != ''",
        "Clear stale pre-build artifact staging",
        "path: ${{ runner.temp }}/oxdock-pre-build-artifact",
        "mv \"$PRE_BUILD_ARTIFACT_DIR\" .oxdock-pre-build-artifact",
        "--call RUN",
    ] {
        assert!(
            !text.contains(banned),
            "generic pipeline must not include {banned}"
        );
    }
    let script = read_repo(".github/scripts/internal/prepare-release/pre-build-hook.oxfile")?;
    for required in [
        "FUNC DETECT(): VOID",
        "FUNC CLEANUP(): VOID",
        "EXPORT [FUNC DETECT, FUNC CLEANUP]",
        "PATH_TYPE(PATH_JOIN($ws, \".oxdock\"))",
        "PATH_TYPE(PATH_JOIN($ws, \".oxdock/hooks\"))",
        "IF $dot_kind != \"dir\"",
        "IF $hooks_kind != \"dir\"",
        "FAIL_IF_MISSING_HOOK($raw)",
        ":(icase).oxdock-pre-build-artifact",
        "APPEND_LINE $gh_out \"present=true\"",
        "APPEND_LINE $gh_out \"download=true\"",
    ] {
        assert!(
            script.contains(required),
            "prepare-release/pre-build-hook.oxfile must own {required}"
        );
    }
    // The caller hook is never nested through this script: a
    // nested spawn starts with a cleared environment and would
    // strip the runner variables its INHERIT_ENV expects. The
    // workflow Run step executes it directly instead.
    for banned in [
        "FUNC RUN",
        "ENV OXDOCK_PRE_BUILD_ARTIFACT_DIR",
        "RUN [\"oxdock\", \".oxdock/hooks/pre-build.oxfile\"]",
    ] {
        assert!(
            !script.contains(banned),
            "prepare-release/pre-build-hook.oxfile must not nest the caller hook: {banned}"
        );
    }
    let detect = text
        .find("- name: Detect pre-build hook")
        .expect("detect step");
    let build_job = text.find("\n  build:\n").expect("build job");
    assert!(build_job < detect, "build job must precede the detect step");
    let bootstrap = build_job
        + text[build_job..detect]
            .find("bootstrap-engine.sh")
            .expect("leg bootstrap before detect");
    let download = text
        .find("- name: Download pre-build artifact")
        .expect("download step");
    let run_hook = text.find("- name: Run pre-build hook").expect("run step");
    let cleanup = text
        .find("- name: Remove pre-build artifact staging")
        .expect("cleanup step");
    let do_build = text
        .find("oxdock --call DO_BUILD")
        .expect("DO_BUILD invocation");
    assert!(
        bootstrap < detect
            && detect < download
            && download < run_hook
            && run_hook < cleanup
            && cleanup < do_build,
        "hook must run after engine bootstrap and download and finish, cleanup included, before DO_BUILD"
    );
    let wrapper = read_repo(".github/workflows/generic-release.yml")?;
    // Structural declaration check: the input must nest under
    // the inputs of every trigger the wrapper declares, not
    // merely appear once somewhere in the file.
    let (wrapper_children, _) = scan_workflow_header(&wrapper);
    let triggers = wrapper_children
        .get("on")
        .expect("generic-release.yml must declare triggers");
    assert!(
        !triggers.is_empty(),
        "generic-release.yml must declare at least one trigger"
    );
    for trigger in triggers {
        let path = format!("on.{trigger}.inputs.pre_build_artifact");
        assert!(
            wrapper_children.contains_key(&path),
            "generic-release.yml must nest pre_build_artifact under on.{trigger}.inputs"
        );
    }
    assert!(
        wrapper.contains("pre_build_artifact: ${{ inputs.pre_build_artifact }}"),
        "generic-release.yml must forward pre_build_artifact to prepare"
    );
    // The rendered wrapper is generated from its template, so
    // the template must declare and forward the same input:
    // an edit to either file alone would otherwise drift silently.
    let template =
        read_repo(".oxdock/template/github-actions/generic-release/generic-release.yml.tmpl")?;
    for required in [
        "      pre_build_artifact:",
        "pre_build_artifact: $\\{{ inputs.pre_build_artifact }}",
    ] {
        assert!(
            template.contains(required),
            "generic-release.yml.tmpl must declare and forward pre_build_artifact: {required}"
        );
    }
    Ok(())
}

/// The pin is derived once and the engine is bootstrapped from one
/// script: per-job `job.workflow_ref` derivations and inline tar
/// extractions drift, so they fail here.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/generic-prepare-release.yml from the repository checkout layout"
)]
fn release_engine_comes_from_one_bootstrap() -> Result<()> {
    let text = read_repo(".github/workflows/generic-prepare-release.yml")?;
    assert_eq!(
        text.matches("JOB_WORKFLOW_REF##").count(),
        1,
        "the pipeline pin derives exactly once, in resolve"
    );
    assert!(
        text.contains("needs.resolve.outputs.pipeline_ref"),
        "validate, build, and stage must consume the resolve pin"
    );
    assert!(
        !text.contains("tar -xzf"),
        "engine extraction must live in the bootstrap script, not inline YAML"
    );
    assert!(
        !text.contains("dtolnay/rust-toolchain"),
        "the workflow must not install a language toolchain: legs own their toolchains"
    );
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let bootstrap = resolver.read_to_string(
        &resolver
            .root()
            .join(".github/scripts/internal/bootstrap-engine.sh")?,
    )?;
    for required in [
        "GH_TOKEN is empty",
        "--force-local",
        "RUNNER_TEMP/pipeline-bin",
        "command -v cargo",
        "echo \"$CARGO_HOME/bin\" >> \"$GITHUB_PATH\"",
        "echo \"CARGO_HOME=$CARGO_HOME\" >> \"$GITHUB_ENV\"",
        "echo \"RUSTUP_HOME=$RUSTUP_HOME\" >> \"$GITHUB_ENV\"",
        "\"refs/tags/$pin_ref\" \"refs/tags/$pin_ref^{}\"",
    ] {
        assert!(
            bootstrap.contains(required),
            "bootstrap-engine.sh must handle {required}"
        );
    }
    Ok(())
}

/// The pipeline pin derives from the called workflow's own
/// identity (`job.workflow_ref` / `job.workflow_sha`), which
/// GitHub sets to this workflow as invoked in any caller
/// repository, so the `uses:` ref is the single source of
/// truth on GitHub.com and callers pass no pin input there.
/// `pipeline_ref` remains as the fallback for runners
/// without called-workflow identity (GitHub Enterprise
/// Server, old self-hosted runners, which leave
/// `job.workflow_*` empty): the pin step requires it
/// exactly when `job.workflow_sha` is empty and fails
/// closed when both are empty, rather than guessing from
/// the caller workflow ref. When identity is present a
/// disagreeing input fails in the pin step and pin-sha
/// verifies the checkout against `job.workflow_sha`; on
/// the fallback path there is no called-workflow SHA to
/// verify against, and finalize's `github.action_ref`
/// parity check still applies downstream. The resolved
/// ref is validated before it reaches `GITHUB_OUTPUT`, so
/// automated pin bumps cannot drift apart.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/generic-prepare-release.yml from the repository checkout layout"
)]
fn pipeline_pin_derives_from_called_workflow_identity() -> Result<()> {
    let prepare = read_repo(".github/workflows/generic-prepare-release.yml")?;
    assert_eq!(
        prepare
            .matches("description: \"Pipeline ref override required only where job.workflow_* is unavailable")
            .count(),
        2,
        "pipeline_ref must be declared under both workflow_dispatch and workflow_call"
    );
    assert!(
        prepare.contains("PIPELINE_REF_INPUT: ${{ inputs.pipeline_ref }}"),
        "the pin step must receive the optional pipeline_ref fallback input"
    );
    for pin in [
        "JOB_WORKFLOW_REF: ${{ job.workflow_ref }}",
        "JOB_WORKFLOW_SHA: ${{ job.workflow_sha }}",
        "JOB_WORKFLOW_REPOSITORY: ${{ job.workflow_repository }}",
        "ref=\"${JOB_WORKFLOW_REF##*@}\"",
    ] {
        assert!(
            prepare.contains(pin),
            "the pin step must derive from called-workflow identity: {pin:?} missing"
        );
    }
    assert!(
        prepare.contains("[ \"$JOB_WORKFLOW_REPOSITORY\" != \"jzombie/rust-oxdock\" ]"),
        "a job context naming a different repository means this runner cannot identify the called workflow: fail closed"
    );
    // The conditional guards are the fallback contract, and
    // the two halves must stay paired: empty job.workflow_sha
    // is reachable in pin-sha only because the pin step
    // requires pipeline_ref in exactly that case, and
    // whenever job.workflow_sha is present pin-sha must
    // verify the checkout against it unconditionally.
    assert!(
        prepare.contains("[ -z \"$JOB_WORKFLOW_SHA\" ]")
            && prepare.contains("job.workflow_sha is empty and pipeline_ref is not set"),
        "empty job.workflow_sha must require an explicit pipeline_ref and fail closed when both are empty"
    );
    assert!(
        prepare.contains("[ -n \"$JOB_WORKFLOW_SHA\" ] && [ \"$sha\" != \"$JOB_WORKFLOW_SHA\" ]"),
        "pin-sha must verify the checkout against job.workflow_sha whenever identity is present"
    );
    assert!(
        prepare.contains("disagrees with the pin derived from job.workflow_ref"),
        "a supplied pipeline_ref must fail when it disagrees with the derived pin on identity-capable runners"
    );
    assert!(
        prepare.contains("jzombie/rust-oxdock/*@*"),
        "the pin step must reject a job.workflow_ref without the pipeline prefix and @ref suffix before stripping"
    );
    assert!(
        prepare.contains("pass pipeline_ref matching the uses pin, or upgrade the runner"),
        "no called-workflow identity without pipeline_ref must fail closed, never fall back to the caller workflow ref"
    );
    assert!(
        !prepare.contains("CALLER_REPO"),
        "the pin must not branch on caller identity: job.workflow_* describes this workflow in any caller repository"
    );
    assert!(
        prepare.contains("does not match job.workflow_sha"),
        "a checked-out SHA that moved from job.workflow_sha must fail the pin-sha step"
    );
    assert!(
        prepare.contains("ref=\"${ref#refs/tags/}\"")
            && prepare.contains("ref=\"${ref#refs/heads/}\""),
        "the derived ref must strip refs/tags/ and refs/heads/ prefixes from job.workflow_ref"
    );
    let validated_at = prepare
        .find("pipeline_ref must be a plain tag, branch, or commit SHA")
        .expect("the pin step must validate the resolved ref shape");
    let written_at = prepare
        .find("echo \"ref=$ref\" >> \"$GITHUB_OUTPUT\"")
        .expect("the pin step must write the resolved ref");
    assert!(
        validated_at < written_at,
        "ref validation must run before the GITHUB_OUTPUT write"
    );
    assert!(
        prepare.contains("# pipeline_ref: <tag-or-sha>  # must match the uses pin")
            && prepare.contains("GitHub Enterprise Server / old runners only"),
        "the header caller example must show pipeline_ref only as the GHES/old-runner fallback, not a GitHub.com requirement"
    );
    let finalize = read_repo(".github/actions/generic-finalize-release/action.yml")?;
    // The action is generated from its oxdock template: the banner
    // expands via $template_dir (a placeholder over the streaming
    // scan limit would leak the literal macro instead), and the
    // caller example pin renders from CRATE_VERSION.
    assert!(
        finalize.contains(
            "GENERATED by oxdock-render from `.oxdock/template/github-actions/generic-finalize-release/`"
        ) && !finalize.contains("{{ COMMENT::BANNER"),
        "finalize banner must expand with its template dir, not leak the template macro"
    );
    let manifest_text = read_repo("Cargo.toml")?;
    let manifest: toml_edit::DocumentMut = manifest_text
        .parse()
        .context("Cargo.toml must parse as TOML")?;
    let version = manifest
        .get("workspace")
        .and_then(|ws| ws.get("package"))
        .and_then(|pkg| pkg.get("version"))
        .and_then(toml_edit::Item::as_str)
        .context("[workspace.package] version must be a string")?;
    assert_eq!(
        finalize
            .matches(&format!(
                "generic-finalize-release@v{version}  # or-custom-pin"
            ))
            .count(),
        2,
        "both caller example pins must render the workspace version and allow a custom pin"
    );
    assert!(
        finalize.contains("ACTION_REF: ${{ github.action_ref }}"),
        "finalize must receive its own uses ref for the parity check"
    );
    assert!(
        finalize.contains("\"$PIN_REF\" == refs/tags/* || \"$PIN_REF\" == refs/heads/*"),
        "finalize must reject refs/tags/ and refs/heads/ prefixed pipeline_ref values"
    );
    assert!(
        finalize.contains("[ \"$ACTION_REF\" != \"$PIN_REF\" ]"),
        "finalize must compare its uses ref against pipeline_ref"
    );
    assert!(
        finalize.contains("[ \"$ACTION_REF\" != \"$PIPELINE_SHA\" ]"),
        "finalize must allow a SHA-pinned uses ref equal to pipeline_sha"
    );
    Ok(())
}

/// Tag identity guards atomicity on both sides of the matrix, and
/// again in finalize: validate predicts the conflict before any
/// build, and finalize re-checks before the registry publish. Tag
/// creation is idempotent so resumed runs converge instead of
/// aborting. Single owner: both checks call CHECK_TAG_IDENTITY in
/// gha-finalize.oxfile, which also owns tagging, confirmation, and
/// release creation; the YAML holds no inline git or gh.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflows and actions from the checkout layout"
)]
fn release_tag_guard_precedes_publish() -> Result<()> {
    let gates = read_repo(".github/scripts/internal/gha-finalize.oxfile")?;
    assert!(
        gates.contains("git tag -f"),
        "tag creation must force-point at HEAD for resume convergence"
    );
    assert!(
        gates.contains("git rev-list -n 1 \"refs/tags/v{{ $version }}\" --"),
        "tag lookups must pin the refs/tags namespace with a path separator"
    );
    for banned in [
        "git rev-list -n 1 \"v{{ $version }}\"",
        "2>/dev/null || true",
    ] {
        assert!(
            !gates.contains(banned),
            "tag checks must not mask failures: {banned}"
        );
    }
    assert_eq!(
        gates.matches("git tag -d \"v{{ $version }}\"").count(),
        1,
        "the stale-local-tag purge must live in exactly one place"
    );
    let prepare = read_repo(".github/workflows/generic-prepare-release.yml")?;
    let validate_at = prepare.find("name: validate").context("validate job")?;
    let build_at = prepare.find("name: build").context("build job")?;
    let validate_tag = prepare[validate_at..build_at].find("Check the tag identity");
    assert!(
        validate_tag.is_some(),
        "validate must check tag identity before the matrix"
    );
    assert!(
        !prepare.contains("git tag -f"),
        "prepare must not tag: tagging belongs to finalize"
    );
    assert!(
        prepare[validate_at..build_at].contains("oxdock --call CHECK_TAG_IDENTITY"),
        "validate must call the shared gate, not restate it"
    );
    let finalize = read_repo(".github/actions/generic-finalize-release/action.yml")?;
    let publish = finalize
        .find("Run the publish phase")
        .context("publish phase")?;
    let pre_check = finalize[..publish]
        .find("Check the tag identity")
        .context("finalize must check tag identity before the publish phase")?;
    let _ = pre_check;
    for call in [
        "oxdock --call CHECK_TAG_IDENTITY",
        "oxdock --call TAG_RELEASE",
        "oxdock --call CONFIRM_TAG_IDENTITY",
        "oxdock --call CREATE_RELEASE",
    ] {
        assert!(
            finalize.contains(call),
            "finalize git/gh orchestration must run through the shared script: {call}"
        );
    }
    for banned in [
        "git ls-remote",
        "git tag -f",
        "git tag -d",
        "gh release create",
        "gh release delete",
    ] {
        assert!(
            !finalize.contains(banned),
            "no inline git/gh may survive beside the shared gates: {banned}"
        );
    }
    Ok(())
}

/// CI matrices never run for `main`: `rust-checks` and
/// `install-smoke` ignore PRs targeting `main` and push only on
/// the staging branch, where the merged tree gets certified
/// after landing (direct pushes, admin bypasses, and conflict
/// edits the PR run never saw) and where gate contexts keep
/// reporting on every tip. Real publishes dispatch from that
/// branch and the release pipeline runs no test suites, so its
/// tip must always carry a verified build. Promotion to `main`
/// runs no matrices and is gated by `promotion-gate` instead
/// (see `promotion_gate_certifies_the_staging_tip`).
///
/// The staging branch name itself is pinned against the resolved
/// `DO_RESOLVE` output in
/// `release_branch_push_triggers_track_resolved_staging_branch`;
/// this test pins `main` exclusion and the trigger shapes.
/// `on.push.branches` lists that single staging branch and
/// never `main`: certifying `main` instead would leave the
/// branch real publishes dispatch from unverified, and
/// running these matrices on promotion PRs would duplicate
/// the certification `promotion-gate` already performs.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflows from the checkout layout"
)]
fn ci_workflows_run_on_pull_requests_and_release_branch_pushes() -> Result<()> {
    for workflow in [
        ".github/workflows/oxdock-rust-checks.yml",
        ".github/workflows/oxdock-install-smoke.yml",
    ] {
        let text = read_repo(workflow)?;
        let (children, values) = scan_workflow_header(&text);
        let triggers = children.get("on").cloned().unwrap_or_default();
        assert!(
            triggers.iter().any(|trigger| trigger == "pull_request"),
            "{workflow} must declare on.pull_request so PRs gate merges"
        );
        let pr_children = children.get("on.pull_request").cloned().unwrap_or_default();
        assert_eq!(
            pr_children,
            vec!["branches-ignore".to_string()],
            "{workflow} on.pull_request must filter only by branches-ignore"
        );
        assert_eq!(
            values
                .get("on.pull_request.branches-ignore")
                .map(String::as_str),
            Some("[main]"),
            "{workflow} on.pull_request.branches-ignore must be [main] so promotion PRs run no matrices"
        );
        assert!(
            triggers.iter().any(|trigger| trigger == "push"),
            "{workflow} must declare on.push so merged trees on release branches are certified after landing"
        );
        let push_children = children.get("on.push").cloned().unwrap_or_default();
        assert_eq!(
            push_children,
            vec!["branches".to_string()],
            "{workflow} on.push must filter only by branches (no paths/paths-ignore restrictions)"
        );
        let listed = listed_push_branches(&values)
            .with_context(|| format!("{workflow} must list on.push.branches"))?;
        assert!(
            listed.len() == 1 && listed[0] != "main",
            "{workflow} on.push.branches {listed:?} must list only the staging branch, never main"
        );
    }
    Ok(())
}

/// Release-branch push triggers follow the resolved staging
/// branch: releases dispatch from the branch DO_RESOLVE actually
/// returns (the pipeline default when no input or manifest key
/// names another), so `rust-checks` and `install-smoke` must
/// both run on pushes to that branch only, and
/// `promotion-gate` must fetch that same branch as its
/// certification source. A
/// `release_branch` rename in the manifest without a trigger
/// update would leave the renamed staging branch uncertified
/// after merges. The branch comes from executing the real
/// resolve entry, not from a hardcoded literal: changing the
/// default breaks this test. Hardcoding `main` in any of
/// these places, or letting either manifest key drift from
/// the resolved branch, either blocks valid staging
/// dispatches or certifies a branch releases never dispatch
/// from.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflows and scripts from the checkout layout"
)]
#[cfg(feature = "markdown")]
fn release_branch_push_triggers_track_resolved_staging_branch() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let text = resolver.read_to_string(
        &resolver
            .root()
            .join(".github/scripts/release/oxdock-release.oxfile")?,
    )?;
    let mut engine = oxdock_core::Engine::new();
    engine.register_module(oxdock_markdown_plugin::module());
    let parsed = oxdock_core::parse_script_with_modules_and_exports(&text, engine.module_table())
        .map_err(|err| anyhow::anyhow!("oxdock-release.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let fixture = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(fixture.clone(), fixture.clone())?;
    setup.write_file(
        &fixture.join("Cargo.toml")?,
        indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "1.0.0-t"

            [workspace.metadata.release]
            github.bins = ["oxdock", "oxdock-render"]
        "#}
        .as_bytes(),
    )?;
    setup.write_file(
        &fixture.join("CHANGELOG.md")?,
        b"# Changelog\n\n## [1.0.0-t] - 2026-12-15\n\n### Added\n\n- Thing.\n",
    )?;
    for name in ["install.sh", "install.ps1", "install.oxfile"] {
        let source = resolver
            .read_to_string(&resolver.root().join(name)?)
            .context(format!("{name} must exist at the repository root"))?;
        setup.write_file(&fixture.join(name)?, source.as_bytes())?;
    }
    setup.create_dir_all(&fixture.join(".github/scripts/release/helpers")?)?;
    for name in [
        "release-helpers.oxfile",
        "rust-helpers.oxfile",
        "changelog-helpers.oxfile",
    ] {
        let source = resolver.read_to_string(
            &resolver
                .root()
                .join(format!(".github/scripts/release/helpers/{name}").as_str())?,
        )?;
        setup.write_file(
            &fixture.join(&format!(".github/scripts/release/helpers/{name}"))?,
            source.as_bytes(),
        )?;
    }
    setup.create_dir_all(&fixture.join(".github/scripts/helpers")?)?;
    let cargo_source = resolver.read_to_string(
        &resolver
            .root()
            .join(".github/scripts/helpers/cargo-helpers.oxfile")?,
    )?;
    setup.write_file(
        &fixture.join(".github/scripts/helpers/cargo-helpers.oxfile")?,
        cargo_source.as_bytes(),
    )?;
    let credit_source = resolver.read_to_string(
        &resolver
            .root()
            .join(".github/scripts/release/helpers/release-notes-credit.txt")?,
    )?;
    setup.write_file(
        &fixture.join(".github/scripts/release/helpers/release-notes-credit.txt")?,
        credit_source.as_bytes(),
    )?;
    let entry = fixture.join(".github/scripts/release/oxdock-release.oxfile")?;
    setup.write_file(&entry, text.as_bytes())?;
    let mut io = oxdock_core::ExecIo::new();
    io.insert_inherit_env("STAGING_BRANCH", "");
    io.insert_inherit_env("GITHUB_WORKSPACE", fixture.as_path().display().to_string());
    io.insert_inherit_env(
        "RUNNER_TEMP",
        fixture.join("runner-tmp")?.as_path().display().to_string(),
    );
    io.insert_inherit_env("PIPELINE_DIR", fixture.as_path().display().to_string());
    let manager = oxdock_logic_tests::recording::RecordingManager::new();
    manager.respond("log", "test commit\n");
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(fixture.clone(), fixture.clone())?);
    let (value, _) = oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: manager,
        pre: oxdock_core::PreRun {
            io,
            modules: vec![oxdock_markdown_plugin::module_with::<
                oxdock_logic_tests::recording::RecordingManager,
            >()],
            entry_file: Some(entry),
        },
        parsed: &parsed,
        func: "DO_RESOLVE",
        args: Vec::new(),
    })?;
    let plan: serde_json::Value = serde_json::from_str(&oxdock_core::call_result_json(&value)?)?;
    let branch = plan["staging_branch"]
        .as_str()
        .context("resolve must return a staging branch")?;
    for workflow in [
        ".github/workflows/oxdock-rust-checks.yml",
        ".github/workflows/oxdock-install-smoke.yml",
    ] {
        let text = read_repo(workflow)?;
        let (_, values) = scan_workflow_header(&text);
        let listed = listed_push_branches(&values)
            .with_context(|| format!("{workflow} must declare on.push.branches"))?;
        assert_eq!(
            listed,
            vec![branch.to_string()],
            "{workflow} on.push.branches must be exactly the resolved staging branch '{branch}' (promotion to main is gated separately)"
        );
    }
    let gate = read_repo(".github/workflows/generic-promotion-gate.yml")?;
    for needle in [
        "+refs/heads/{{ $branch }}:refs/remotes/origin/{{ $branch }}",
        "refs/remotes/origin/{{ $branch }}",
        "branch={{ $branch }}",
        ".head_branch ==",
        "staging_branch",
    ] {
        assert!(
            gate.contains(needle),
            "promotion-gate.yml must fetch the resolved staging branch '{branch}': {needle:?} missing"
        );
    }
    // Release dispatch and promotion staging are separate
    // manifest sections (`release_branch` under
    // `[workspace.metadata.release]`, `staging_branch` under
    // `[workspace.metadata.promotion_gate]`) declaring the same
    // branch: renaming one without the other would let the
    // gate certify a branch releases never dispatch from.
    let manifest_text = read_repo("Cargo.toml")?;
    let manifest: toml_edit::DocumentMut = manifest_text
        .parse()
        .context("Cargo.toml must parse as TOML")?;
    let metadata = manifest
        .get("workspace")
        .and_then(|ws| ws.get("metadata"))
        .context("Cargo.toml must declare [workspace.metadata]")?;
    let release_branch = metadata
        .get("release")
        .and_then(|release| release.get("release_branch"))
        .and_then(toml_edit::Item::as_str)
        .context("[workspace.metadata.release] release_branch must be a string")?;
    let staging_branch = metadata
        .get("promotion_gate")
        .and_then(|gate| gate.get("staging_branch"))
        .and_then(toml_edit::Item::as_str)
        .context("[workspace.metadata.promotion_gate] staging_branch must be a string")?;
    assert_eq!(
        release_branch, branch,
        "[workspace.metadata.release] release_branch must equal the resolved staging branch '{branch}'"
    );
    assert_eq!(
        staging_branch, branch,
        "[workspace.metadata.promotion_gate] staging_branch must equal the resolved staging branch '{branch}'"
    );
    Ok(())
}

/// The promotion gate certifies a merge to `main`.
///
/// - Reusable only (`workflow_call`): a thin caller wrapper
///   carries the `pull_request_target`/`merge_group` triggers,
///   so the gate definition comes from the base branch. A push
///   trigger would race later staging commits against the
///   promoted tip, and plain `pull_request` would let a gated
///   PR rewrite its own gate.
/// - The PR merge tree must equal the staging tip tree: it is
///   `HEAD^{tree}` under `merge_group`, otherwise
///   `git merge-tree --write-tree` over the immutable base and
///   PR head SHAs. The fetched pull head ref is transport
///   only; its OID must equal the trigger head SHA, so a
///   racing push cannot move the evaluated tree.
/// - The latest push run per required check must be completed
///   and successful. Check names come from
///   `[workspace.metadata.promotion_gate] required_checks` in
///   the caller's Cargo.toml, read by the embedded script.
///   Latest overall matters: after a re-run starts, an older
///   green run must not pass while the new attempt is queued.
///   Only GitHub Actions push runs on the staging branch
///   count; other apps, events, or branches sharing the tip
///   SHA never satisfy the gate.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflows from the checkout layout"
)]
fn promotion_gate_certifies_the_staging_tip() -> Result<()> {
    let workflow = ".github/workflows/generic-promotion-gate.yml";
    let text = read_repo(workflow)?;
    let (children, _values) = scan_workflow_header(&text);
    let triggers = children.get("on").cloned().unwrap_or_default();
    assert_eq!(
        triggers,
        vec!["workflow_call".to_string()],
        "{workflow} must be reusable-only (workflow_call): direct triggers live in the caller wrapper so no repo-specific branch is hardcoded in the gate"
    );
    let caller = read_repo(".github/workflows/oxdock-promotion-gate.yml")?;
    let (caller_children, caller_values) = scan_workflow_header(&caller);
    let caller_triggers = caller_children.get("on").cloned().unwrap_or_default();
    assert_eq!(
        caller_triggers,
        vec!["pull_request_target".to_string(), "merge_group".to_string()],
        "oxdock-promotion-gate.yml must trigger on pull_request_target and merge_group only (base-branch definition, no push trigger)"
    );
    assert!(
        caller.contains("uses: ./.github/workflows/generic-promotion-gate.yml"),
        "oxdock-promotion-gate.yml must call the reusable gate in this repo"
    );
    // Event facts must ride inputs from the caller: inside the
    // reusable workflow `github.event_name` reads as the call
    // itself, so a gate-side read would certify merge groups
    // through the pull-request branch.
    for pin in [
        "event_name: ${{ github.event_name }}",
        "base_ref: ${{ github.event.pull_request.base.ref || github.event.merge_group.base_ref }}",
        "base_sha: ${{ github.event.pull_request.base.sha || github.event.merge_group.base_sha }}",
        "pr_number: ${{ github.event.pull_request.number || '' }}",
        "pr_head_sha: ${{ github.event.pull_request.head.sha || github.event.merge_group.head_sha }}",
    ] {
        assert!(
            caller.contains(pin),
            "oxdock-promotion-gate.yml must pass {pin:?} to the reusable gate"
        );
    }
    for trigger in ["pull_request_target", "merge_group"] {
        let trigger_children = caller_children
            .get(&format!("on.{trigger}"))
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            trigger_children,
            vec!["branches".to_string()],
            "oxdock-promotion-gate.yml on.{trigger} must filter only by branches (no paths/paths-ignore restrictions)"
        );
        assert_eq!(
            caller_values
                .get(&format!("on.{trigger}.branches"))
                .map(String::as_str),
            Some("[main]"),
            "oxdock-promotion-gate.yml on.{trigger}.branches must be [main]"
        );
    }
    // The caller wrapper runs with the base branch definition
    // under pull_request_target privileges, so its permissions
    // stay read-only: contents, checks, and actions read, and
    // no write grant anywhere in the file.
    for pin in ["contents: read", "checks: read", "actions: read"] {
        assert!(
            caller.contains(pin),
            "oxdock-promotion-gate.yml must grant {pin} and nothing wider"
        );
    }
    assert!(
        !caller.contains(": write"),
        "oxdock-promotion-gate.yml must not grant any write permission"
    );
    for pin in [
        "\"git\", \"fetch\"",
        "\"merge-tree\", \"--write-tree\"",
        "$base_sha, $head_sha",
        "HAS_KEY($manifest, \"package\")",
        "TEXT_TRIM(\"{{ env:PR_NUMBER }}\")",
        "TEXT_TRIM(\"{{ env:PR_HEAD_SHA }}\")",
        "LET $found_prom: BOOL = false",
        "IF !$found_prom",
        "TEXT_TRIM($branch_raw)",
        "TEXT_TRIM($target_raw)",
        "TEXT_TRIM($entry)",
        "HEAD^{tree}",
        "$pr_head_oid != $head_sha",
        "inputs.event_name",
        "inputs.base_sha",
        "inputs.pr_number",
        "inputs.pr_head_sha",
        "\"git\", \"show\"",
        "{{ $base_sha }}:Cargo.toml",
        "PARSE_TOML($base_toml_raw)",
        "refs/pull/{{ $pr_number }}/head",
        "fetch-depth: 0",
        "required_checks",
        "staging_branch",
        "target_branch",
        "\"promotion_gate\"",
        "actions/runs?head_sha=",
        "check-runs?per_page=100",
        "app.slug",
        "event=push",
        "actions: read",
        "checks: read",
    ] {
        assert!(
            text.contains(pin),
            "{workflow} must pin {pin:?} so tree identity and latest-attempt verdicts cannot drift"
        );
    }
    assert_all_external_actions_sha_pinned(&text, workflow);
    // The callee job owns the certify context name. Sliced by
    // job block (line-based, CRLF-safe) rather than a bare-LF
    // byte needle, which fails on Windows CRLF checkouts.
    let certify_block =
        workflow_job_block(&text, "certify").context("gate must declare the certify job")?;
    assert!(
        certify_block
            .lines()
            .any(|line| line == "    name: certify"),
        "{workflow} certify job must own the certify context name"
    );
    // The engine setup ref and its version input are one pair:
    // the trailing comment names the release the SHA pins, and
    // the step must pass that same release explicitly instead
    // of floating on the setup action's default.
    let setup_line = text
        .lines()
        .find(|line| line.contains("uses: jzombie/rust-oxdock@"))
        .context("gate must install the engine via the setup action")?;
    let setup_version = setup_line
        .split('#')
        .nth(1)
        .map(str::trim)
        .filter(|version| !version.is_empty())
        .context("setup pin must carry its release as a trailing version comment")?;
    assert!(
        text.contains(&format!("version: {setup_version}")),
        "{workflow} must pass explicit `version: {setup_version}` matching the pinned setup ref, never the floating default"
    );
    // Policy anchoring: the manifest must come from the base
    // commit object. Reading the checkout tree would source
    // it from the queued PR under merge_group.
    assert!(
        !text.contains("LOAD_TOML(PATH_JOIN"),
        "{workflow} must not load Cargo.toml from the checkout tree"
    );
    // Comment lines are exempt: the header documents the
    // caller wrapper, which is exactly where github.event_name
    // is faithful. Executable lines must never read it
    // gate-side, where it would report the call itself.
    let executable: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !executable.contains("${{ github.event_name }}"),
        "{workflow} must not read the trigger event name gate-side: inside a reusable workflow it reads as the call"
    );
    // Parse the manifest and pin exact equality, not substring
    // presence: an extra or typo'd required_checks entry would
    // pass a contains check and deadlock promotion at run time.
    let manifest_text = read_repo("Cargo.toml")?;
    let manifest: toml_edit::DocumentMut = manifest_text
        .parse()
        .context("Cargo.toml must parse as TOML")?;
    let promotion = manifest
        .get("workspace")
        .and_then(|ws| ws.get("metadata"))
        .and_then(|md| md.get("promotion_gate"))
        .context("Cargo.toml must declare [workspace.metadata.promotion_gate]")?;
    let staging_branch = promotion
        .get("staging_branch")
        .and_then(toml_edit::Item::as_str)
        .context("[workspace.metadata.promotion_gate] staging_branch must be a string")?;
    let target_branch = promotion
        .get("target_branch")
        .and_then(toml_edit::Item::as_str)
        .context("[workspace.metadata.promotion_gate] target_branch must be a string")?;
    let required_array = promotion
        .get("required_checks")
        .and_then(toml_edit::Item::as_array)
        .context("[workspace.metadata.promotion_gate] required_checks must be an array")?;
    let mut required_checks: Vec<String> = Vec::new();
    for entry in required_array.iter() {
        required_checks.push(
            entry
                .as_str()
                .context(
                    "[workspace.metadata.promotion_gate] required_checks entries must be strings",
                )?
                .to_string(),
        );
    }
    assert!(
        !required_checks.is_empty(),
        "[workspace.metadata.promotion_gate] required_checks must not be empty"
    );
    let settings: serde_json::Value = serde_json::from_str(&read_repo(".github/settings.json")?)?;
    let staging_contexts: Vec<String> = settings["repos"][0]["branches"]
        .as_array()
        .context("settings.json must declare branches")?
        .iter()
        .find(|branch| branch["name"].as_str() == Some(staging_branch))
        .with_context(|| {
            format!("settings.json must declare the staging branch '{staging_branch}'")
        })?["required_status_checks"]
        .as_array()
        .context("staging branch must declare required_status_checks")?
        .iter()
        .filter_map(|ctx| ctx.as_str().map(str::to_string))
        .collect();
    assert_eq!(
        required_checks, staging_contexts,
        "Cargo.toml [workspace.metadata.promotion_gate] required_checks must exactly equal the staging branch's required_status_checks in settings.json"
    );
    let caller_target = caller_values
        .get("on.pull_request_target.branches")
        .map(|branches| branches.trim_matches(|c| c == '[' || c == ']'));
    assert_eq!(
        Some(target_branch),
        caller_target,
        "Cargo.toml [workspace.metadata.promotion_gate] target_branch must match the caller wrapper's trigger branches"
    );
    // The embedded certification program is real code: extract
    // it and parse it, so syntax or static-check regressions
    // fail here instead of on the first promotion attempt.
    let embedded = embedded_run_script(&text, "oxdock --script {0}")
        .context("gate must embed its certification script in an oxdock --script step")?;
    oxdock_core::parse_script(&embedded)
        .map_err(|err| anyhow::anyhow!("embedded promotion script failed to parse: {err}"))?;
    assert!(
        !embedded.contains("${{"),
        "{workflow} embedded script must not carry GitHub expressions: they interpolate before the engine runs, so event facts travel through env only"
    );
    assert!(
        text.contains("ASSERT_EQ $best_status \"completed\"")
            && text.contains("ASSERT_EQ $best_conclusion \"success\""),
        "{workflow} must require the latest run per required check to be completed and successful"
    );
    Ok(())
}

/// The sweep is pipeline-owned DSL, not inline bash: prepare invokes
/// `gha-release-sweep.oxfile` via `oxdock`, then sorts the swept
/// list for determinism. The script itself owns leg arrival,
/// dotfile, collision, and bare-name checks.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/generic-prepare-release.yml from the repository checkout layout"
)]
fn release_sweep_uses_find_not_glob() -> Result<()> {
    let text = read_repo(".github/workflows/generic-prepare-release.yml")?;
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
    // Script-owned checks live in the oxfile and the shared
    // asset-name gate, never in the YAML.
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let sweep_path = resolver
        .root()
        .join(".github/scripts/internal/gha-release-sweep.oxfile")?;
    let sweep = resolver.read_to_string(&sweep_path)?;
    for needle in [
        "filename collision across legs",
        "unexpected entry under by-leg",
        "leg staged no files",
        "REL::ASSERT_ASSET_NAME",
    ] {
        assert!(
            sweep.contains(needle),
            "sweep script must fail closed on {needle:?}"
        );
    }
    let helper_path = resolver
        .root()
        .join(".github/scripts/release/helpers/release-helpers.oxfile")?;
    let helper = resolver.read_to_string(&helper_path)?;
    for needle in [
        "reserved filename",
        "non-bare filename",
        "unattachable filename",
    ] {
        assert!(
            helper.contains(needle),
            "the shared asset-name gate must fail closed on {needle:?}"
        );
    }
    assert!(
        sweep.contains("/.*"),
        "sweep script must enumerate dotfiles explicitly"
    );
    assert!(
        !sweep.contains("WORKSPACE \"{{ env:BY_LEG_DIR }}\""),
        "sweep must not rebase WORKDIR into BY_LEG_DIR"
    );
    assert!(
        !sweep.contains("install.sh"),
        "the sweep must not reserve installer names: release scripts stage them as ordinary files"
    );
    Ok(())
}

/// Generated installers ride the normal sweep: OxDock's own
/// release file generates them on one build leg through the
/// shared staging primitive, and the pipeline attaches whatever
/// the sweep lists with zero per-name special cases. No step may
/// name ALLOW_PRESET_INSTALLERS and no step may stage installers
/// outside the legs.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflows and scripts from the checkout layout"
)]
fn release_installers_ride_normal_sweep() -> Result<()> {
    let prepare = read_repo(".github/workflows/generic-prepare-release.yml")?;
    for banned in [
        "ALLOW_PRESET_INSTALLERS",
        "allow_preset_installers",
        "Stage installer files",
    ] {
        assert!(
            !prepare.contains(banned),
            "prepare must not special-case installers: {banned}"
        );
    }
    let finalize = read_repo(".github/actions/generic-finalize-release/action.yml")?;
    assert!(
        !finalize.contains("install.sh")
            && !finalize.contains("install.ps1")
            && !finalize.contains("install.oxfile")
            && !finalize.contains("INSTALL.md"),
        "finalize must attach the swept set, never named installer files"
    );
    let own = read_repo(".github/scripts/release/oxdock-release.oxfile")?;
    assert!(
        own.contains("STAGE_FIRST_LEG_ASSETS"),
        "OxDock's own release must stage manifest assets through the shared primitive"
    );
    assert!(
        own.contains("STAGE_INSTALLER_SCRIPTS"),
        "OxDock's own release must generate installers through the shared primitive, dogfooding the downstream path"
    );
    assert!(
        !own.contains("install.sh")
            && !own.contains("install.ps1")
            && !own.contains("install.oxfile")
            && !own.contains("INSTALL.md"),
        "installer filenames must not be hardcoded in the release script: generation owns them"
    );
    let helpers = read_repo(".github/scripts/release/helpers/rust-helpers.oxfile")?;
    assert!(
        helpers.contains("oxdock-installer"),
        "the shared staging primitive must invoke the oxdock-installer crate from the pipeline checkout"
    );
    // Boundary: the crate owns installer text (command lines,
    // platform gate, notes section). The DSL only passes
    // coordinates and target triples through argv.
    for banned in ["powershell -c", "curl -fsSL", "## Install", "cargo install"] {
        assert!(
            !helpers.contains(banned),
            "rust-helpers must not spell installer text ({banned}): oxdock-installer owns it"
        );
    }
    for needle in [
        "--instructions-out-dir",
        "--print-instructions",
        "--targets",
        "--cargo-installs",
        "--bins",
        "INSTALL.md",
    ] {
        assert!(
            helpers.contains(needle),
            "staging must ask the crate for its install instructions: {needle}"
        );
    }
    // Resolve composes via the creation owner; staging verifies only.
    let rel_helpers = read_repo(".github/scripts/release/helpers/release-helpers.oxfile")?;
    assert!(
        rel_helpers.contains("FUNC CREATE_RELEASE_NOTES")
            && rel_helpers.contains("release-notes.sha256"),
        "the single creation owner must write the notes and pin their digest"
    );
    assert!(
        own.contains("RUST::GENERATE_INSTALL_INSTRUCTIONS")
            && own.contains("REL::CREATE_RELEASE_NOTES"),
        "DO_RESOLVE must generate the install section and compose notes through the owner"
    );
    assert!(
        helpers.contains("FUNC RUN_OXDOCK_INSTALLER")
            && helpers.contains("FUNC GENERATE_INSTALL_INSTRUCTIONS"),
        "both generation sites must share the one installer invocation owner"
    );
    assert!(
        !prepare.contains("sha256sum release-notes.md"),
        "staging must not re-pin a digest the creation owner already wrote"
    );
    assert!(
        !prepare.contains("- name: Append the installer section to the release notes"),
        "no bash step appends to notes the creation owner already composed"
    );
    for needle in [
        "Copy the installer instructions out of the leg artifacts",
        "Verify the installer section matches the preview",
        "INSTALL.md",
        "oxdock-install.throwaway.md",
        "head -c \"$size\" \"$notes\" | cmp -s - \"$INSTRUCTIONS_PULL\"",
        "[ ! -s \"$RUNNER_TEMP/oxdock-release/release-notes.sha256\" ]",
    ] {
        assert!(
            prepare.contains(needle),
            "prepare staging must verify the leg instructions against the previewed notes: {needle}"
        );
    }
    let installer_lib = read_repo("crates/oxdock-installer/src/lib.rs")?;
    assert!(
        installer_lib.contains("\"INSTALL.md\""),
        "the crate owns the instructions filename staging copies"
    );
    // The shipped file is Markdown prepended verbatim:
    // top-level heading and fenced blocks required.
    for needle in ["## Install", "```sh"] {
        assert!(
            installer_lib.contains(needle),
            "the crate must spell Markdown install structure: {needle}"
        );
    }
    // One fence language everywhere: the wrapped PowerShell
    // invocation is a shell command line, fenced `sh` in the
    // crate output and in the README install block alike.
    assert!(
        !installer_lib.contains("```powershell"),
        "install instructions must fence every command block as sh"
    );
    assert!(
        !installer_lib.contains("install-notes.md"),
        "the single instructions file replaces the notes scratch file"
    );
    // Copy, never move: the shipped file must stay in the leg
    // tree for the sweep while its copy feeds the verify step.
    assert!(
        prepare.contains("cp \"$f\" \"$INSTRUCTIONS_PULL\""),
        "staging must copy the instructions file, leaving the shipped original for the sweep"
    );
    assert!(
        !prepare.contains("mv \"$f\""),
        "staging must never move the instructions file out of the sweep"
    );
    let verify_at = prepare
        .find("- name: Verify the installer section matches the preview")
        .context("verify step")?;
    let verify_section = &prepare[verify_at..];
    let verify_end = verify_section[1..]
        .find("- name:")
        .map(|i| i + 1)
        .unwrap_or(verify_section.len());
    assert!(
        verify_section[..verify_end].contains("cmp -s - \"$INSTRUCTIONS_PULL\""),
        "the verify step must compare the leg file against the notes head"
    );
    assert!(
        verify_section[..verify_end].contains("GITHUB_STEP_SUMMARY"),
        "the verify step must show the final notes in the stage job summary"
    );
    assert!(
        !verify_section[..verify_end].contains("sha256sum"),
        "staging verifies bytes, never re-pins the digest the owner wrote"
    );
    // The variant reaches the stage job only through declared
    // outputs: the contract step writes it, jobs.resolve
    // republishes it, and the workflow_call surface forwards
    // it. An undeclared expansion would silently read empty.
    assert!(
        prepare.contains("value: ${{ jobs.resolve.outputs.installer_variant }}"),
        "workflow_call outputs must republish the resolve installer_variant"
    );
    let contract_script = read_repo(".github/scripts/internal/gha-release-contract.oxfile")?;
    assert!(
        contract_script.contains("installer_variant={{ $installer_variant_out }}"),
        "the contract step must write installer_variant to GITHUB_OUTPUT"
    );
    // Generation fails fast on an unselectable triple, before
    // release binaries compile: staging precedes CARGO_BUILD.
    let stage_at = own
        .find("RUST::STAGE_INSTALLER_SCRIPTS($leg.name")
        .context("installer staging call in DO_BUILD")?;
    let cargo_at = own
        .find("RUST::CARGO_BUILD($leg.bin")
        .context("cargo build call in DO_BUILD")?;
    assert!(
        stage_at < cargo_at,
        "DO_BUILD must stage installers before CARGO_BUILD so an unsupported target fails before compiling"
    );
    // The latest base serves releases/latest/download semantics
    // (newest non-prerelease): finalize must never mark the
    // releases it creates as prereleases, or the latest base
    // 404s for every installer consumer.
    let finalize_gates = read_repo(".github/scripts/internal/gha-finalize.oxfile")?;
    assert!(
        !finalize_gates.contains("--prerelease"),
        "finalize must not mark releases prerelease: latest/download would stop serving them"
    );
    assert!(
        prepare.contains("github.installer_variant"),
        "prepare must document the installer manifest keys beside the asset destinations"
    );
    // The declared extras ride the plan into the preview: the
    // workflow outputs and the plan summary name the first-leg
    // assets and installer coordinates resolve declared.
    for needle in [
        "first_leg_assets: ${{ steps.contract.outputs.first_leg_assets }}",
        "installer_variant: ${{ steps.contract.outputs.installer_variant }}",
        "installer_latest_base: ${{ steps.contract.outputs.installer_latest_base }}",
        "first-leg assets:",
        "installer: $RELEASE_INSTALLER_VARIANT",
    ] {
        assert!(
            prepare.contains(needle),
            "prepare preview must surface the declared extras: {needle}"
        );
    }
    let manifest = read_repo("Cargo.toml")?;
    assert!(
        manifest.contains("installer_variant = \"oxdock\""),
        "OxDock's own manifest must dogfood installer generation with its variant"
    );
    Ok(())
}

/// The pipeline invokes exactly one exported entry per step via
/// `oxdock --call`: resolve and build in prepare, publish in
/// finalize. Nothing dispatches via phase env.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflows and actions from the checkout layout"
)]
fn release_uses_call_for_phases() -> Result<()> {
    let prepare = read_repo(".github/workflows/generic-prepare-release.yml")?;
    for entry in ["oxdock --call DO_RESOLVE", "oxdock --call DO_BUILD"] {
        assert!(
            prepare.contains(entry),
            "prepare must invoke {entry:?} via --call"
        );
    }
    assert!(
        !prepare.contains("oxdock --call DO_PUBLISH"),
        "prepare must not publish: publishing belongs to finalize"
    );
    let finalize = read_repo(".github/actions/generic-finalize-release/action.yml")?;
    assert!(
        finalize.contains("oxdock --call DO_PUBLISH"),
        "finalize must invoke DO_PUBLISH via --call"
    );
    for text in [&prepare, &finalize] {
        assert!(
            !text.contains("OXDOCK_RELEASE_PHASE"),
            "nothing must dispatch via OXDOCK_RELEASE_PHASE"
        );
    }
    Ok(())
}

/// Pipeline checkouts never persist credentials: the checkout moves
/// out of the workspace, so the post-step scrub cannot find the
/// token, and $RUNNER_TEMP/oxdock-pipeline/.git/config would keep
/// it otherwise.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/generic-prepare-release.yml from the repository checkout layout"
)]
fn release_pipeline_checkouts_scrub_credentials() -> Result<()> {
    let text = read_repo(".github/workflows/generic-prepare-release.yml")?;
    let checkouts = text.matches("Checkout pipeline source").count();
    assert!(checkouts > 0, "pipeline checkouts must exist");
    assert_eq!(
        text.matches("persist-credentials: false").count(),
        checkouts,
        "every pipeline checkout must scrub credentials"
    );
    Ok(())
}

/// Script picking is one file: the pipeline-owned oxfile owns
/// trimming, backslash and newline rejection, and symlink refusal.
/// It runs on the pinned engine like every other pipeline script,
/// so there is no shell flavor split.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflow and scripts from the checkout layout"
)]
fn release_pick_script_is_single_owner() -> Result<()> {
    let prepare = read_repo(".github/workflows/generic-prepare-release.yml")?;
    assert_eq!(
        prepare
            .matches("oxdock \"$PIPELINE_DIR/.github/scripts/internal/pick-release-script.oxfile\"")
            .count(),
        2,
        "resolve and build must both call the pick script on the pinned engine"
    );
    assert!(
        !prepare.contains("pick-release-script.sh"),
        "no bash pick script may survive beside the oxfile"
    );
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let script = resolver.read_to_string(
        &resolver
            .root()
            .join(".github/scripts/internal/pick-release-script.oxfile")?,
    )?;
    for required in [
        "without backslashes",
        "without newlines",
        "not a symlink",
        "not found in the caller checkout",
        ".github/scripts/release/oxdock-release.oxfile",
    ] {
        assert!(
            script.contains(required),
            "pick-release-script.oxfile must handle {required}"
        );
    }
    oxdock_core::parse_script(&script)
        .map_err(|err| anyhow::anyhow!("pick-release-script.oxfile failed to parse: {err}"))?;
    Ok(())
}

/// Tag identity queries origin first: the old
/// `git fetch ... 2>/dev/null || true` swallowed clobber
/// rejections and transport failures, letting publishing proceed
/// against a stale local tag. Single owner: gha-finalize.oxfile
/// holds the mechanics; both YAML call sites hold one --call each.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflows and actions from the checkout layout"
)]
fn release_tag_identity_queries_origin() -> Result<()> {
    for path in [
        ".github/workflows/generic-prepare-release.yml",
        ".github/actions/generic-finalize-release/action.yml",
    ] {
        let text = read_repo(path)?;
        assert!(
            text.contains("oxdock --call CHECK_TAG_IDENTITY"),
            "{path}: tag checks must call the shared gate, not restate it"
        );
        assert!(
            !text.contains("2>/dev/null || true"),
            "{path}: tag checks must not mask clobbers or network errors"
        );
    }
    let gates = read_repo(".github/scripts/internal/gha-finalize.oxfile")?;
    for required in [
        "git ls-remote --tags",
        "git fetch --force",
        "git rev-list -n 1 \"refs/tags/v{{ $version }}\" --",
        "git tag -d \"v{{ $version }}\"",
    ] {
        assert!(
            gates.contains(required),
            "gha-finalize.oxfile must hold the origin-first check: {required}"
        );
    }
    assert!(
        !gates.contains("git rev-list -n 1 \"v{{ $version }}\""),
        "tag lookups must not use an unqualified ref (a branch or file could shadow the tag)"
    );
    // Persistent self-hosted runners can retain an unpushed local
    // tag from an aborted run while origin is clean: the shared
    // check drops it instead of letting it ride a later push.
    assert_eq!(
        gates.matches("git tag -d \"v{{ $version }}\"").count(),
        1,
        "the stale-local-tag purge must live in exactly one place"
    );
    // Tag creation force-points at HEAD: the check just verified
    // origin either lacks the tag or points it at HEAD, so `-f`
    // converges resumed runs while a concurrent push of the same
    // tag still fails closed at push time.
    let finalize = read_repo(".github/actions/generic-finalize-release/action.yml")?;
    assert!(
        gates.contains("git tag -f"),
        "tag creation must force-point at HEAD"
    );
    assert!(
        !finalize.contains("if ! git rev-parse -q --verify"),
        "tag creation must not skip tagging when a stale local tag exists"
    );
    Ok(())
}

/// Pipeline-staged files stay out of the checkout: leg artifacts,
/// SHA256SUMS, and release notes all live under
/// $RUNNER_TEMP/oxdock-release, so clean-tree publishers and npm
/// packing never see pipeline scratch.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/generic-prepare-release.yml from the repository checkout layout"
)]
fn release_staging_stays_out_of_workspace() -> Result<()> {
    let text = read_repo(".github/workflows/generic-prepare-release.yml")?;
    assert!(
        !text.contains("target/artifacts") && !text.contains("target/release-notes"),
        "no staged path may live under target/"
    );
    for staged in [
        "path: ${{ runner.temp }}/oxdock-release/artifacts",
        "OUT_DIR: ${{ runner.temp }}/oxdock-release/artifacts",
    ] {
        assert!(
            text.contains(staged),
            "prepare must stage via the runner-temp dir: {staged}"
        );
    }
    assert!(
        !text.contains("RELEASE_NOTES_OUT"),
        "no custom notes path env: DO_RESOLVE owns the fixed runner-temp file"
    );
    assert!(
        !text.contains("OXDOCK_ARTIFACT_OUT"),
        "no magic outbox env: the out dir rides as a call arg"
    );
    // Persistent self-hosted runners must not leak one run's
    // staging into the next: every job that touches the staging
    // dir clears it right after moving the pipeline checkout in.
    assert_eq!(
        text.matches("rm -rf \"$RUNNER_TEMP/oxdock-release\"")
            .count(),
        4,
        "resolve, validate, build, and stage must each clear stale staging"
    );
    let finalize = read_repo(".github/actions/generic-finalize-release/action.yml")?;
    assert!(
        finalize.contains("rm -rf \"$STAGING_DIR\""),
        "finalize must clear stale staging before fetching release-bundle"
    );
    Ok(())
}

/// No registry names in the pipeline: prepare declares no secrets
/// of its own, and finalize forwards none by name. The caller's own
/// job maps whatever its DO_PUBLISH needs; the pipeline only ever
/// sees the automatic GITHUB_TOKEN.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflows and actions from the checkout layout"
)]
fn release_pipeline_names_no_registries() -> Result<()> {
    for path in [
        ".github/workflows/generic-prepare-release.yml",
        ".github/actions/generic-finalize-release/action.yml",
    ] {
        let text = read_repo(path)?;
        for banned in [
            "CARGO_REGISTRY_TOKEN",
            "NPM_TOKEN",
            "PYPI_API_TOKEN",
            "PUBLISH_TOKEN",
            "PUBLISH_SECRETS_JSON",
        ] {
            assert!(
                !text.contains(banned),
                "{path} must not name registry secrets: {banned}"
            );
        }
    }
    let caller = read_repo(".github/workflows/oxdock-release.yml")?;
    assert!(
        caller.contains("CARGO_REGISTRY_TOKEN: ${{ secrets.CARGO_REGISTRY_TOKEN }}"),
        "OxDock's own caller maps its crates.io token explicitly"
    );
    Ok(())
}

/// The end-to-end wrapper nests prepare locally (same repo, same
/// ref) under a read ceiling and runs both finalize shapes
/// itself: live finalize behind the caller repo's `release`
/// environment with the publish token mapped onto its step
/// alone, dry-run finalize with no credential loaded. The
/// finalize action is called from the pipeline checkout at the
/// SHA prepare recorded, because a local action path resolves
/// in the caller workspace and `uses:` refs cannot carry
/// expressions. The live job carries no permissions block (it
/// inherits the caller job's declared map exactly), and the
/// crates.io OIDC exchange runs only when prepare's
/// publish_crates_io output is true, so non-crates.io callers
/// mint their own tokens in DO_PUBLISH without contacting
/// crates.io.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/generic-release.yml from the repository checkout layout"
)]
fn generic_release_wraps_prepare_and_finalize() -> Result<()> {
    let text = read_repo(".github/workflows/generic-release.yml")?;
    assert!(
        text.contains("uses: ./.github/workflows/generic-prepare-release.yml"),
        "prepare must be nested by local path so it resolves at the caller's pinned ref"
    );
    assert_eq!(
        text.matches("uses: ./.oxdock-pipeline/.github/actions/generic-finalize-release")
            .count(),
        2,
        "both finalize jobs must call the action from the pinned pipeline checkout"
    );
    let dry_at = text.find("\n  release-dry-run:").context("dry-run job")?;
    let release_at = text.find("\n  release:\n").context("live release job")?;
    let live = &text[release_at..dry_at];
    assert!(
        live.contains("environment: release"),
        "live finalize must keep the caller environment gate"
    );
    // No permissions block on the live job: it inherits the
    // caller job's exact map. A static id-token: write request
    // would fail validation for every {contents: write} caller.
    assert!(
        !live.contains("\n    permissions:"),
        "live job must omit permissions so it inherits the caller map exactly"
    );
    assert!(
        !text[dry_at..].contains("CARGO_REGISTRY_TOKEN"),
        "the dry-run job must never load the publish token"
    );
    // Token arrives step-scoped: stored secret first, else the
    // crates.io OIDC exchange step's output. Never $GITHUB_ENV,
    // which would expose it to every later step in the job.
    assert!(
        text.contains("rust-lang/crates-io-auth-action")
            && text.contains(
                "CARGO_REGISTRY_TOKEN: ${{ secrets.CARGO_REGISTRY_TOKEN || steps.oidc.outputs.token }}"
            )
            && !text.contains(">> \"$GITHUB_ENV\"")
            && !text.contains("secrets.CARGO_REGISTRY_TOKEN =="),
        "registry token must map onto the finalize step only, from secret or OIDC exchange"
    );
    // The exchange is gated on the resolve plan declaring
    // crates.io publishing: non-Rust OIDC callers and
    // crates-off Rust repos must reach DO_PUBLISH (minting
    // their own tokens there) without ever contacting
    // crates.io, where an unregistered repo would 4xx and
    // abort the job before finalize ran.
    let creds_body =
        yaml_step_section(&text, "Check registry credentials").context("creds probe step")?;
    let exchange_body = yaml_step_section(
        &text,
        "Exchange OIDC token for a crates.io token when none is present",
    )
    .context("OIDC exchange step")?;
    assert!(
        creds_body.contains("needs.prepare.outputs.publish_crates_io == 'true'"),
        "credential probe must skip when the plan did not declare crates.io publishing"
    );
    assert!(
        exchange_body.contains(
            "needs.prepare.outputs.publish_crates_io == 'true' && steps.creds.outputs.has_token == 'false' && steps.creds.outputs.has_oidc_url == 'true'"
        ),
        "OIDC exchange must require declared crates.io publishing plus no token secret"
    );
    // Every external action is pinned to a full commit SHA,
    // mirroring actions/checkout: a floating tag or branch in
    // the privileged release environment would run unreviewed
    // code with write and OIDC minting privileges. Local
    // checkouts and the pipeline action resolve in-tree.
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix("uses:") else {
            continue;
        };
        let rest = rest.trim();
        if rest.starts_with("./") {
            continue;
        }
        let pin = rest
            .split('@')
            .nth(1)
            .and_then(|tail| tail.split_whitespace().next())
            .unwrap_or("");
        assert!(
            pin.len() == 40 && pin.bytes().all(|b| b.is_ascii_hexdigit()),
            "external uses: must pin a full commit SHA: {line}"
        );
    }
    let template = read_repo(".github/scripts/release/generic-release-template.oxfile")?;
    assert!(
        template.contains("ACTIONS_ID_TOKEN_REQUEST_URL, ACTIONS_ID_TOKEN_REQUEST_TOKEN")
            && template.contains("generic-prepare-release.yml workflow inputs"),
        "custom scripts must whitelist OIDC request vars and name the right prepare file"
    );
    // The pipeline checkout lives inside the caller tree: it is
    // git-excluded so cargo publish stays clean, and sparse so
    // only the finalize action definition materializes.
    assert_eq!(
        text.matches("echo '.oxdock-pipeline/' >> .git/info/exclude")
            .count(),
        2,
        "both finalize jobs must exclude the pipeline checkout from git status"
    );
    assert_eq!(
        text.matches("sparse-checkout: .github/actions/generic-finalize-release")
            .count(),
        2,
        "both pipeline checkouts must sparse-checkout only the finalize action"
    );
    // Empty confirmation is the wrapper's explicit opt-in, never
    // prepare's default: direct callers stay fail-closed.
    assert!(
        text.contains("allow_empty_confirm: true"),
        "the wrapper must pass allow_empty_confirm to prepare explicitly"
    );
    let prepare = read_repo(".github/workflows/generic-prepare-release.yml")?;
    assert!(
        prepare.contains("allow_empty_confirm:")
            && prepare.contains("confirm_version is empty")
            && prepare.contains("\"$ALLOW_EMPTY_CONFIRM\" != \"true\""),
        "prepare must fail closed on empty confirm unless allow_empty_confirm is true"
    );
    // publish_crates_io threads manifest toggle to the wrapper
    // gate: Rust resolve declares it, the contract gate passes
    // it through (absent defaults false for non-Rust plans),
    // prepare re-exports it, and the wrapper re-exports it to
    // its own callers.
    assert!(
        prepare.contains("publish_crates_io: ${{ steps.contract.outputs.publish_crates_io }}")
            && prepare.contains("value: ${{ jobs.resolve.outputs.publish_crates_io }}")
            && text.contains("value: ${{ jobs.prepare.outputs.publish_crates_io }}"),
        "publish_crates_io must thread contract gate through prepare into the wrapper"
    );
    let contract = read_repo(".github/scripts/internal/gha-release-contract.oxfile")?;
    // Both GHA toggles flow through the one GHA_BOOL wrapper
    // with $gha_-prefixed outputs: no inline STRING-default
    // toggle blocks restating the conversion per key.
    assert!(
        contract.contains("FUNC GHA_BOOL($plan: GATE_PLAN, $key: STRING, $default: BOOL): STRING")
            && contract.contains(
                "LET $gha_publish_crates_io: STRING = GHA_BOOL($plan, \"publish_crates_io\", false)"
            )
            && contract.contains(
                "LET $gha_github_release: STRING = GHA_BOOL($plan, \"github_release\", true)"
            )
            && contract.contains("publish_crates_io={{ $gha_publish_crates_io }}")
            && !contract.contains("HAS_KEY($plan, \"publish_crates_io\")")
            && !contract.contains("HAS_KEY($plan, \"github_release\")"),
        "contract gate must convert plan bools to GHA outputs only through GHA_BOOL"
    );
    let own_release = read_repo(".github/scripts/release/oxdock-release.oxfile")?;
    let helpers = read_repo(".github/scripts/release/helpers/rust-helpers.oxfile")?;
    assert!(
        own_release.contains("publish_crates_io: $publish_crates_io")
            && helpers.contains("publish_crates_io?: BOOL"),
        "Rust resolve must declare publish_crates_io and RELEASE_PLAN must carry it optionally"
    );
    for output in ["version", "pipeline_ref", "pipeline_sha", "commit_sha"] {
        assert!(
            text.contains(&format!("value: ${{{{ jobs.prepare.outputs.{output} }}}}")),
            "wrapper outputs must re-export prepare's: {output}"
        );
    }
    // The wrapper is generated from its oxdock template: the
    // banner expands via $template_dir, and the caller example
    // pin renders from CRATE_VERSION.
    assert!(
        text.contains(
            "GENERATED by oxdock-render from `.oxdock/template/github-actions/generic-release/`"
        ) && !text.contains("{{ COMMENT::BANNER"),
        "wrapper banner must expand with its template dir, not leak the template macro"
    );
    assert!(
        !text.contains("each job narrows")
            && text.contains("narrow to `contents: read`")
            && text.contains("has no permissions block: it inherits the caller"),
        "banner must state prepare and dry-run narrow while release inherits the caller map"
    );
    let manifest_text = read_repo("Cargo.toml")?;
    let manifest: toml_edit::DocumentMut = manifest_text
        .parse()
        .context("Cargo.toml must parse as TOML")?;
    let version = manifest
        .get("workspace")
        .and_then(|ws| ws.get("package"))
        .and_then(|pkg| pkg.get("version"))
        .and_then(toml_edit::Item::as_str)
        .context("[workspace.package] version must be a string")?;
    assert!(
        text.contains(&format!("generic-release.yml@v{version}  # or-custom-pin")),
        "caller example pin must render the workspace version dynamically and allow a custom pin"
    );
    Ok(())
}

/// The finalize publish step receives the resolved version, the
/// staged artifact dir, and the dry-run polarity as typed call args
/// through env only: composite action inputs are untyped strings,
/// so interpolating them into `run:` would allow single-quote
/// breakout into arbitrary shell inside the secret-bearing
/// release environment. The artifact dir is created before the
/// call so notes-only runs (no artifacts dir staged) still pass a
/// real directory to DO_PUBLISH.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/actions/generic-finalize-release/action.yml from the checkout layout"
)]
fn release_publish_receives_artifacts_and_version() -> Result<()> {
    let text = read_repo(".github/actions/generic-finalize-release/action.yml")?;
    let at = text
        .find("Run the publish phase")
        .context("publish phase step")?;
    let section = &text[at..];
    let end = section.find("- name:").unwrap_or(section.len());
    let body = &section[..end];
    assert!(
        body.contains("oxdock --call DO_PUBLISH"),
        "the publish phase must invoke DO_PUBLISH via --call"
    );
    for var in [
        "SCRIPT_PATH: ${{ steps.script.outputs.path }}",
        "RELEASE_VERSION: ${{ inputs.version }}",
        "ARTIFACT_DIR: ${{ runner.temp }}/oxdock-release/artifacts",
        "DRY_RUN: ${{ inputs.dry_run }}",
    ] {
        assert!(body.contains(var), "the publish phase must map {var}");
    }
    assert!(
        body.contains("mkdir -p \"$ARTIFACT_DIR\""),
        "the publish phase must create the artifact dir for notes-only runs"
    );
    assert!(
        body.contains(
            "oxdock --call DO_PUBLISH \"$SCRIPT_PATH\" -- \"$RELEASE_VERSION\" \"$ARTIFACT_DIR\" \"$DRY_RUN\""
        ),
        "call args must ride shell variables, never interpolations"
    );
    let script = body
        .find("run:")
        .map(|at| &body[at..])
        .context("publish phase must have a run block")?;
    assert!(
        !script.contains("${{"),
        "no expression may interpolate into the publish script: {script:.300}"
    );
    assert!(
        !body.contains("OXDOCK_"),
        "the publish phase must not read magic env: args carry everything"
    );
    Ok(())
}

/// One YAML step section, matched by its `- name: <step>` header
/// (never a bare phrase a comment could mention) and bounded by
/// the next step header at either workflow indent.
fn yaml_step_section<'a>(text: &'a str, step: &str) -> Option<&'a str> {
    let header = format!("- name: {step}");
    let start = text.find(&header)?;
    let after = start + header.len();
    let mut end = text.len();
    for marker in ["\n    - name:", "\n      - name:"] {
        if let Some(rel) = text[after..].find(marker) {
            end = end.min(after + rel);
        }
    }
    Some(&text[start..end])
}

/// One top-level job block, matched by its indent-2 `  <job>:`
/// header line and bounded by the next indent-2 key (or a
/// top-level key). Line-based via `str::lines`, which strips
/// `\r`, so CRLF checkouts slice identically to LF ones:
/// a byte search for `"\n  release:\n"` returns `None` there
/// because the colon is followed by `\r`.
fn workflow_job_block(text: &str, job: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let header = format!("  {job}:");
    let start = lines.iter().position(|line| *line == header)?;
    let mut end = lines.len();
    for (index, line) in lines.iter().enumerate().skip(start + 1) {
        let indent2_key = line.len() > 2
            && line.starts_with("  ")
            && !line.starts_with("   ")
            && !line[2..].starts_with('#');
        let top_level_key = !line.is_empty() && !line.starts_with(' ');
        if indent2_key || top_level_key {
            end = index;
            break;
        }
    }
    Some(lines[start..end].join("\n"))
}

/// The `run: |` body of the step whose `shell:` line matches,
/// dedented by the block's own indentation. Line-based for the
/// same CRLF reason as `workflow_job_block`.
fn embedded_run_script(text: &str, shell: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let shell_at = lines
        .iter()
        .position(|line| line.trim() == format!("shell: {shell}"))?;
    let run_at = lines[shell_at..]
        .iter()
        .position(|line| line.trim() == "run: |")
        .map(|rel| shell_at + rel)?;
    let run_indent = lines[run_at].len() - lines[run_at].trim_start().len();
    let mut script: Vec<&str> = Vec::new();
    let mut dedent: Option<usize> = None;
    for line in &lines[run_at + 1..] {
        if line.trim().is_empty() {
            script.push("");
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent <= run_indent {
            break;
        }
        let strip = *dedent.get_or_insert(indent);
        script.push(line.get(strip..).unwrap_or(line.trim_start()));
    }
    if script.is_empty() {
        return None;
    }
    Some(script.join("\n"))
}

/// The GitHub-release toggle threads manifest to finalize:
/// prepare exposes the contract gate's github_release output,
/// finalize validates it strictly and gates every tag/release
/// step on it (registry publish still runs when false), and this
/// repo's caller passes the prepare output through. The validate
/// job's pre-matrix tag check skips too: no tag will be pushed.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/actions/generic-finalize-release/action.yml from the checkout layout"
)]
fn finalize_gates_github_release_toggle() -> Result<()> {
    let finalize = read_repo(".github/actions/generic-finalize-release/action.yml")?;
    // No trailing newline in the needle: Windows checkouts may
    // carry CRLF, where the colon is followed by \r, not \n.
    let input_at = finalize
        .find("\n  github_release:")
        .context("finalize must declare the github_release input")?;
    // Bound the block at the next two-space YAML key (a key line,
    // not a four-space description indent), never a byte count.
    let mut input_end = finalize.len();
    let mut scan = input_at + 1;
    while scan + 3 < finalize.len() {
        let bytes = finalize.as_bytes();
        if bytes[scan] == b'\n'
            && bytes[scan + 1] == b' '
            && bytes[scan + 2] == b' '
            && bytes[scan + 3] != b' '
        {
            input_end = scan;
            break;
        }
        scan += 1;
    }
    let input_block = &finalize[input_at..input_end];
    assert!(
        input_block.contains("default: \"true\""),
        "github_release must default true for existing callers: {input_block}"
    );
    assert!(
        finalize.contains("github_release must be 'true' or 'false'"),
        "finalize must validate the toggle strictly, like dry_run"
    );
    for step in [
        "Check the tag identity",
        "Tag the release",
        "Confirm the tag identity",
        "Create the GitHub release",
    ] {
        let body =
            yaml_step_section(&finalize, step).with_context(|| format!("finalize step {step}"))?;
        assert!(
            body.contains("inputs.github_release == 'true'"),
            "finalize step {step} must gate on github_release"
        );
    }
    for step in [
        "Tag the release",
        "Confirm the tag identity",
        "Create the GitHub release",
    ] {
        let body =
            yaml_step_section(&finalize, step).with_context(|| format!("finalize step {step}"))?;
        assert!(
            body.contains("inputs.dry_run != 'true' && inputs.github_release == 'true'"),
            "finalize step {step} must require both live run and toggle on"
        );
    }
    let publish_section =
        yaml_step_section(&finalize, "Run the publish phase").context("publish phase")?;
    assert!(
        !publish_section.contains("github_release"),
        "the publish phase itself must not gate on github_release (DO_PUBLISH owns the crates.io toggle)"
    );

    let prepare = read_repo(".github/workflows/generic-prepare-release.yml")?;
    assert!(
        prepare.contains("github_release: ${{ steps.contract.outputs.github_release }}"),
        "resolve job must expose the contract gate toggle"
    );
    assert!(
        prepare.contains("value: ${{ jobs.resolve.outputs.github_release }}"),
        "prepare workflow outputs must carry the toggle to callers"
    );
    let validate_at = prepare.find("name: validate").context("validate job")?;
    let build_at = prepare.find("name: build").context("build job")?;
    let validate = &prepare[validate_at..build_at];
    let tag_body =
        yaml_step_section(validate, "Check the tag identity").context("validate tag check")?;
    assert!(
        tag_body.contains("needs.resolve.outputs.github_release == 'true'"),
        "validate tag check must skip when github_release is false"
    );

    let release = read_repo(".github/workflows/oxdock-release.yml")?;
    assert!(
        release.contains("github_release: ${{ needs.prepare.outputs.github_release }}"),
        "this repo caller must pass the prepare toggle into finalize"
    );
    Ok(())
}

/// Finalize is a real composite action: static `uses:` steps work in
/// composite actions, so the engine arrives via checkout and the
/// bundle via download-artifact (which rides the runner token, no
/// `actions: read` grant needed). Script resolution shares the same
/// pick step as prepare. Inputs document the prepare outputs they
/// consume, including the commit SHA the inputs gate verifies.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/actions/generic-finalize-release/action.yml from the checkout layout"
)]
fn release_finalize_is_composite() -> Result<()> {
    let text = read_repo(".github/actions/generic-finalize-release/action.yml")?;
    assert!(
        text.contains("using: \"composite\""),
        "finalize must be a composite action"
    );
    assert_all_external_actions_sha_pinned(
        &text,
        ".github/actions/generic-finalize-release/action.yml",
    );
    assert!(
        !text.contains("uses: actions/checkout@v"),
        "finalize runs secret-bearing: no mutable checkout tag may survive beside the SHA pin"
    );
    assert!(
        !text.contains("git clone"),
        "no manual git clone may survive beside the checkout step"
    );
    // download-artifact pinning is covered by the
    // all-external-actions check above (finalize has exactly
    // two external actions: checkout and download-artifact).
    assert!(
        !text.contains("uses: actions/download-artifact@v"),
        "finalize runs secret-bearing: no mutable download-artifact tag may survive beside the SHA pin (bundle arrival itself rides the runner token, no actions: read)"
    );
    assert!(
        !text.contains("gh run download"),
        "no gh run download may survive: it needs actions: read the caller does not grant"
    );
    for step in [
        "Validate finalize inputs",
        "Enforce staging branch for real publishes",
        "Setup pipeline engine",
        "Download the release bundle",
        "Verify the staged bundle",
        "Pick the release script",
        "Check the tag identity",
        "Run the publish phase",
        "Re-verify the staged bundle after publish",
        "Tag the release",
        "Confirm the tag identity",
        "Create the GitHub release",
    ] {
        assert!(text.contains(step), "finalize must own the {step} step");
    }
    for input in [
        "version:",
        "staging_branch:",
        "has_artifacts:",
        "dry_run:",
        "release_oxfile:",
        "pipeline_ref:",
        "pipeline_sha:",
        "commit_sha:",
    ] {
        assert!(
            text.contains(input),
            "finalize must declare the {input} input"
        );
    }
    assert!(
        text.contains("git rev-parse HEAD"),
        "the inputs gate must verify HEAD equals the commit prepare built"
    );
    Ok(())
}

/// OxDock's own caller wires prepare to finalize: dispatch inputs in,
/// prepare outputs across, the release job under `environment:
/// release` with `contents: write`, and the crates.io token mapped
/// explicitly. No `workflow_call`: downstream repos copy this
/// pattern with their own release file and secrets.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/oxdock-release.yml from the repository checkout layout"
)]
fn release_caller_wires_prepare_to_finalize() -> Result<()> {
    let text = read_repo(".github/workflows/oxdock-release.yml")?;
    let (children, _) = scan_workflow_header(&text);
    assert!(
        children.contains_key("on.workflow_dispatch.inputs"),
        "the caller must dispatch directly"
    );
    assert!(
        !children.contains_key("on.workflow_call"),
        "the caller must not be reusable: downstream repos copy the pattern"
    );
    assert!(
        text.contains("./.github/workflows/generic-prepare-release.yml"),
        "the caller must run the prepare workflow"
    );
    assert!(
        text.contains("./.github/actions/generic-finalize-release"),
        "the caller must run the finalize action"
    );
    assert!(
        text.contains("staging_branch: ${{ inputs.staging_branch }}"),
        "the caller must forward its staging_branch input into prepare"
    );
    assert!(
        text.contains("environment: release"),
        "the release job must sit behind the release environment"
    );
    assert!(
        text.contains("contents: write"),
        "the release job must grant contents: write for tags and releases"
    );
    for output in [
        "needs.prepare.outputs.version",
        "needs.prepare.outputs.staging_branch",
        "needs.prepare.outputs.has_artifacts",
        "needs.prepare.outputs.pipeline_ref",
        "needs.prepare.outputs.pipeline_sha",
        "needs.prepare.outputs.commit_sha",
    ] {
        assert!(
            text.contains(output),
            "the caller must forward {output} into finalize"
        );
    }
    assert!(
        text.matches("release_oxfile: \".github/scripts/release/oxdock-release.oxfile\"")
            .count()
            >= 2,
        "the caller must name its checked-in release script in both prepare and finalize"
    );
    Ok(())
}

/// OxDock's own caller splits live publishes from dry trials:
/// the `release` job alone sits behind `environment: release`
/// with `contents: write` and the crates.io token scoped to
/// its finalize step, passing `dry_run: "false"` explicitly;
/// `release-dry-run` exercises the same finalize action with
/// `dry_run: "true"` but carries `contents: read`, no
/// environment, and no token, so a trial can never load a
/// credential. Concurrency queues the modes separately, with
/// preview dispatches in their own group. The job conditions
/// stay mode-driven (`inputs.dry_run` plus
/// `inputs.preview_release_notes`, which skips both finalize
/// jobs), never ref-driven: gating `release` on
/// `github.ref == 'refs/heads/main'` would block every real
/// publish dispatched from the resolved staging branch
/// (`pre-release` here, a downstream caller's configured
/// branch there), and gating `release-dry-run` on `main`
/// would break tokenless trials from staging branches.
/// Branch correctness is enforced at runtime inside
/// `generic-prepare-release.yml` and the finalize action
/// against the resolved `staging_branch`, for real publishes
/// only. A ref-based condition here must fail this test
/// instead of failing on release day.
/// Removing the dry job, leaking the token into it, or
/// collapsing the groups must fail here, not on release day.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/workflows/oxdock-release.yml from the repository checkout layout"
)]
fn release_caller_splits_live_and_dry_run_finalize() -> Result<()> {
    let workflow = ".github/workflows/oxdock-release.yml";
    let text = read_repo(workflow)?;
    assert!(
        text.contains(
            "group: release-${{ inputs.preview_release_notes && 'preview' || inputs.dry_run && 'dry-run' || 'live' }}"
        ),
        "{workflow} concurrency must queue previews, dry runs, and live publishes in separate groups"
    );
    assert!(
        text.contains("cancel-in-progress: false"),
        "{workflow} must never cancel a release dispatch already in flight"
    );
    assert_all_external_actions_sha_pinned(&text, workflow);
    // Line-based slicing (`str::lines` strips `\r`): a byte
    // search for "\n  release:\n" returns None on CRLF
    // checkouts, where the header line ends "\r\n".
    let live_at = text
        .lines()
        .position(|line| line == "  release:")
        .context("release.yml must declare the live release job")?;
    let dry_at = text
        .lines()
        .position(|line| line == "  release-dry-run:")
        .context("release.yml must declare the release-dry-run job")?;
    assert!(
        live_at < dry_at,
        "{workflow} must declare release before release-dry-run so their blocks can be told apart"
    );
    let live = workflow_job_block(&text, "release")
        .context("release.yml must declare the live release job")?;
    let dry = workflow_job_block(&text, "release-dry-run")
        .context("release.yml must declare the release-dry-run job")?;
    for pin in [
        "if: ${{ !inputs.dry_run && !inputs.preview_release_notes }}",
        "environment: release",
        "contents: write",
        "dry_run: \"false\"",
        "CARGO_REGISTRY_TOKEN: ${{ secrets.CARGO_REGISTRY_TOKEN }}",
    ] {
        assert!(
            live.contains(pin),
            "{workflow} release job must pin {pin:?} (privileged live publish only)"
        );
    }
    for pin in [
        "if: ${{ inputs.dry_run && !inputs.preview_release_notes }}",
        "contents: read",
        "dry_run: \"true\"",
    ] {
        assert!(
            dry.contains(pin),
            "{workflow} release-dry-run job must pin {pin:?} (tokenless trial of the same finalize action)"
        );
    }
    for banned in ["environment:", "CARGO_REGISTRY_TOKEN", "contents: write"] {
        assert!(
            !dry.contains(banned),
            "{workflow} release-dry-run must never carry {banned:?}: dry runs load no credential"
        );
    }
    assert_eq!(
        text.matches("CARGO_REGISTRY_TOKEN: ${{ secrets.CARGO_REGISTRY_TOKEN }}")
            .count(),
        1,
        "{workflow} must map the crates.io token exactly once, on the live finalize step"
    );
    Ok(())
}

/// Captured usage and preview dispatch are wired through
/// every layer exactly once: the manifest key and both bin
/// entries in this repo's Cargo.toml, the resolver in the
/// Rust blocks, the capture owner and the single creation
/// owner in the release helpers, the append sequence in
/// DO_RESOLVE, and the `preview_release_notes` input declared
/// and forwarded at the caller, the generic wrapper (source
/// template and rendered workflow alike), and prepare (both
/// triggers), with prepare's validate gate collapsing the
/// downstream chain and the resolve summary pinning the
/// notes digest beside the exact notes bytes. Dropping any
/// layer must fail here, not on release day.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release scripts and workflows from the repository checkout layout"
)]
fn release_usage_capture_and_preview_wiring() -> Result<()> {
    let manifest = read_repo("Cargo.toml")?;
    for needle in [
        "release_usage_commands",
        "{ title = \"oxdock\", command = \"cargo run --locked -p oxdock --all-features -- -h\" }",
        "{ title = \"oxdock-render\", command = \"cargo run --locked -p oxdock-render --all-features -- -h\" }",
    ] {
        assert!(
            manifest.contains(needle),
            "this repo's Cargo.toml must declare its captured usage entries: {needle}"
        );
    }
    let rust_helpers = read_repo(".github/scripts/release/helpers/rust-helpers.oxfile")?;
    let rel_helpers = read_repo(".github/scripts/release/helpers/release-helpers.oxfile")?;
    let own = read_repo(".github/scripts/release/oxdock-release.oxfile")?;
    let template = read_repo(".github/scripts/release/generic-release-template.oxfile")?;
    let finalize = read_repo(".github/scripts/internal/gha-finalize.oxfile")?;
    for (text, needle, what) in [
        (
            &rust_helpers,
            "FUNC RESOLVE_RELEASE_USAGE_COMMANDS",
            "the Rust blocks must resolve the manifest usage entries",
        ),
        (
            &rel_helpers,
            "FUNC VALIDATE_RELEASE_USAGE_ENTRIES",
            "the release helpers must own the shared usage entry rules",
        ),
        (
            &rel_helpers,
            "FUNC CAPTURE_RELEASE_USAGE_SECTION($entries: LIST<RELEASE_USAGE_COMMAND>, $path_override: STRING)",
            "the release helpers must own usage capture behind an explicit PATH override",
        ),
        (
            &rust_helpers,
            "FUNC CAPTURE_RELEASE_USAGE_SECTION($entries: LIST<RELEASE_USAGE_COMMAND>): STRING",
            "the Rust blocks must wrap capture with the toolchain bootstrap",
        ),
        (
            &rust_helpers,
            "REL::CAPTURE_RELEASE_USAGE_SECTION($entries, \"{{ env:PATH }}\")",
            "the Rust wrapper must pass its cargo-augmented PATH across the module boundary",
        ),
        (
            &rel_helpers,
            "FUNC CREATE_RELEASE_NOTES($sections: LIST<STRING>)",
            "the release helpers must own composition from the appended section list",
        ),
        (
            &own,
            "RUST::RESOLVE_RELEASE_USAGE_COMMANDS",
            "DO_RESOLVE must resolve the usage entries",
        ),
        (
            &own,
            "RUST::CAPTURE_RELEASE_USAGE_SECTION($usage_entries)",
            "DO_RESOLVE must capture the usage section through the Rust wrapper (toolchain plus PATH)",
        ),
        (
            &own,
            "FUNC DO_BUILD($leg: RELEASE_LEG, $out_dir: PATH)",
            "DO_BUILD must take its output directory as PATH",
        ),
        (
            &own,
            "FUNC DO_PUBLISH($version: STRING, $artifact_dir: PATH, $dry_run: BOOL)",
            "DO_PUBLISH must take its artifact directory as PATH",
        ),
        (
            &template,
            "FUNC DO_BUILD($leg: RELEASE_LEG, $out_dir: PATH)",
            "the generic template must take its output directory as PATH",
        ),
        (
            &template,
            "FUNC DO_PUBLISH($version: STRING, $artifact_dir: PATH, $dry_run: BOOL)",
            "the generic template must take its artifact directory as PATH",
        ),
        (
            &own,
            "LIST_APPEND $sections $install_section",
            "DO_RESOLVE must append the install section first",
        ),
        (
            &own,
            "LIST_APPEND $sections $usage_section",
            "DO_RESOLVE must append usage above the addendum and changelog",
        ),
        (
            &own,
            "LIST_APPEND $sections $addendum",
            "DO_RESOLVE must append the addendum above the changelog",
        ),
        (
            &own,
            "LIST_APPEND $sections CHANGELOG::GET_CHANGELOG_VERSION_NOTES($version)",
            "DO_RESOLVE must append the changelog body last",
        ),
        (
            &own,
            "REL::CREATE_RELEASE_NOTES($sections)",
            "DO_RESOLVE must compose through the single creation owner",
        ),
        (
            &template,
            "LIST_APPEND $sections $addendum",
            "the generic template must append its addendum first",
        ),
        (
            &template,
            "LIST_APPEND $sections $body",
            "the generic template must append its body last",
        ),
        (
            &template,
            "REL::CREATE_RELEASE_NOTES($sections)",
            "the generic template must compose through the same creation owner",
        ),
        (
            &finalize,
            "FUNC VERIFY_BUNDLE($staging_dir: PATH, $artifact_dir: PATH, $want_artifacts: BOOL)",
            "finalize bundle verification must take its directories as PATH",
        ),
        (
            &finalize,
            "FUNC CREATE_RELEASE($version: STRING, $want_artifacts: BOOL, $staging_dir: PATH)",
            "finalize release creation must take its staging directory as PATH",
        ),
    ] {
        assert!(text.contains(needle), "{what}: {needle}");
    }
    for (text, what) in [
        (&rel_helpers, "release-helpers.oxfile"),
        (&own, "oxdock-release.oxfile"),
        (&template, "generic-release-template.oxfile"),
    ] {
        for banned in ["PREPEND_RELEASE_NOTES_ADDENDUM", "PREPEND_NOTES_SECTION"] {
            assert!(
                !text.contains(banned),
                "{what} must not keep a prepend-style join ({banned}): sections append in final order"
            );
        }
    }
    let append_order = [
        "LIST_APPEND $sections $install_section",
        "LIST_APPEND $sections $usage_section",
        "LIST_APPEND $sections $addendum",
        "LIST_APPEND $sections CHANGELOG::GET_CHANGELOG_VERSION_NOTES($version)",
    ];
    let positions: Vec<usize> = append_order
        .iter()
        .map(|needle| own.find(needle).expect("append needle pinned above"))
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "DO_RESOLVE must append sections in final top-to-bottom order: {positions:?}"
    );

    let caller = read_repo(".github/workflows/oxdock-release.yml")?;
    let generic = read_repo(".github/workflows/generic-release.yml")?;
    let generic_template =
        read_repo(".oxdock/template/github-actions/generic-release/generic-release.yml.tmpl")?;
    let prepare = read_repo(".github/workflows/generic-prepare-release.yml")?;
    for (text, needle, what) in [
        (
            &caller,
            "preview_release_notes:\n        description: \"Preview only:",
            "the caller dispatch must declare the preview input",
        ),
        (
            &caller,
            "preview_release_notes: ${{ inputs.preview_release_notes }}",
            "the caller must forward preview into prepare",
        ),
        (
            &caller,
            "dry_run: ${{ inputs.dry_run || inputs.preview_release_notes }}",
            "the caller must fold preview into the dry_run prepare receives",
        ),
        (
            &caller,
            "if: ${{ !inputs.dry_run && !inputs.preview_release_notes }}",
            "the live finalize job must skip preview dispatches",
        ),
        (
            &caller,
            "if: ${{ inputs.dry_run && !inputs.preview_release_notes }}",
            "the dry finalize job must skip preview dispatches",
        ),
        (
            &generic,
            "preview_release_notes: ${{ inputs.preview_release_notes }}",
            "the generic wrapper must forward preview into prepare",
        ),
        (
            &generic,
            "dry_run: ${{ inputs.dry_run || inputs.preview_release_notes }}",
            "the generic wrapper must fold preview into the dry_run prepare receives",
        ),
        (
            &generic_template,
            "preview_release_notes: $\\{{ inputs.preview_release_notes }}",
            "the generic wrapper template must forward preview into prepare",
        ),
        (
            &generic_template,
            "dry_run: $\\{{ inputs.dry_run || inputs.preview_release_notes }}",
            "the generic wrapper template must fold preview into the dry_run prepare receives",
        ),
        (
            &generic_template,
            "if: $\\{{ !inputs.dry_run && !inputs.preview_release_notes }}",
            "the template live finalize job must skip preview dispatches",
        ),
        (
            &generic_template,
            "if: $\\{{ inputs.dry_run && !inputs.preview_release_notes }}",
            "the template dry finalize job must skip preview dispatches",
        ),
        (
            &prepare,
            "if: ${{ !inputs.preview_release_notes }}",
            "prepare must gate validate (and so the whole downstream chain) on preview",
        ),
        (
            &prepare,
            "EFFECTIVE_DRY_RUN: ${{ inputs.dry_run || inputs.preview_release_notes }}",
            "prepare resolve must fold preview into its effective dry-run condition",
        ),
        (
            &prepare,
            "if: ${{ !inputs.dry_run && !inputs.preview_release_notes }}",
            "prepare validate must enforce the staging branch only outside effective dry runs",
        ),
        (
            &prepare,
            "release-notes.sha256: $(cat \"$RUNNER_TEMP/oxdock-release/release-notes.sha256\")",
            "the resolve summary must pin the digest beside the exact notes bytes",
        ),
    ] {
        assert!(text.contains(needle), "{what}: {needle}");
    }
    assert_eq!(
        prepare.matches("preview_release_notes:").count(),
        2,
        "prepare must declare the preview input on both workflow_dispatch and workflow_call"
    );
    Ok(())
}

/// The reusable boundary re-exports every consumed output:
/// GitHub drops job outputs across `workflow_call` unless
/// `on.workflow_call.outputs` re-exports them, so each
/// `needs.prepare.outputs.*` key the caller forwards must be
/// declared there. A missing entry evaluates to "" downstream,
/// aborting real runs at the staging-branch guard and dry runs
/// at the engine fetch.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflows from the checkout layout"
)]
fn release_prepare_reexports_consumed_outputs() -> Result<()> {
    let caller = read_repo(".github/workflows/oxdock-release.yml")?;
    let mut needed: Vec<String> = Vec::new();
    for part in caller.split("needs.prepare.outputs.") {
        let key: String = part
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !key.is_empty() && !needed.contains(&key) {
            needed.push(key);
        }
    }
    assert!(
        !needed.is_empty(),
        "the caller must consume prepare outputs"
    );
    let prepare = read_repo(".github/workflows/generic-prepare-release.yml")?;
    let boundary = prepare
        .find("workflow_call:")
        .map(|at| &prepare[at..])
        .context("prepare must declare workflow_call")?;
    let boundary = boundary
        .find("outputs:")
        .map(|at| &boundary[at..])
        .context("workflow_call must declare outputs")?;
    let boundary = boundary
        .find("jobs:")
        .map(|at| &boundary[..at])
        .unwrap_or(boundary);
    for key in needed {
        assert!(
            boundary.contains(&format!("{key}:")),
            "workflow_call.outputs must re-export '{key}' or the caller reads empty"
        );
    }
    Ok(())
}

/// Release workflows deny Actions cache access at the workflow
/// level. Prepare and finalize execute checked-out pipeline code,
/// and real publishes hold the registry token, so the cache
/// service must refuse every job here: no step in either workflow
/// restores or saves a cache today, and a future step must not
/// silently gain that reach. Cache-using workflows such as
/// rust-checks keep their own cache steps outside this rule: the
/// pin covers only the release path, where no cache is needed.
/// The caller workflow also declares a read-only default token:
/// only its real release job widens permissions, for itself only.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflows from the checkout layout"
)]
fn release_workflows_deny_cache_access() -> Result<()> {
    let prepare = read_repo(".github/workflows/generic-prepare-release.yml")?;
    let (_, prepare_values) = scan_workflow_header(&prepare);
    assert_eq!(
        prepare_values.get("cache-mode").map(String::as_str),
        Some("none"),
        "prepare must set cache-mode: none at workflow level, before jobs"
    );
    let caller = read_repo(".github/workflows/oxdock-release.yml")?;
    let (caller_children, caller_values) = scan_workflow_header(&caller);
    assert_eq!(
        caller_values.get("cache-mode").map(String::as_str),
        Some("none"),
        "caller must set cache-mode: none at workflow level, before jobs"
    );
    assert_eq!(
        caller_children
            .get("permissions")
            .cloned()
            .unwrap_or_default(),
        vec!["contents".to_string()],
        "caller workflow-level permissions must declare only contents"
    );
    assert_eq!(
        caller_values
            .get("permissions.contents")
            .map(String::as_str),
        Some("read"),
        "caller workflow-level permissions.contents must be read"
    );
    // Both example jobs in the finalize caller shape deny cache
    // too: downstream callers copy that shape, and the composite
    // action itself cannot set a job-level key.
    let finalize = read_repo(".github/actions/generic-finalize-release/action.yml")?;
    assert_eq!(
        finalize.matches("#   cache-mode: none").count(),
        2,
        "both finalize example jobs must set cache-mode: none"
    );
    let template =
        read_repo(".oxdock/template/github-actions/generic-finalize-release/action.yml.tmpl")?;
    assert_eq!(
        template.matches("#   cache-mode: none").count(),
        2,
        "the finalize template example must stay in step with the generated action"
    );
    Ok(())
}

/// Computed values cross the shell boundary through env only:
/// `${{ }}` inside a `run:` script interpolates untrusted values
/// (matrix legs, version strings) into shell, where a single quote
/// breaks out into arbitrary commands on build runners and inside
/// the secret-bearing release environment. Every `run:` body in
/// prepare and finalize must be interpolation-free; values arrive
/// via `env:` and shell variables instead.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflows and actions from the checkout layout"
)]
fn release_run_blocks_take_no_interpolations() -> Result<()> {
    for path in [
        ".github/workflows/generic-prepare-release.yml",
        ".github/actions/generic-finalize-release/action.yml",
    ] {
        let text = read_repo(path)?;
        let mut script: Vec<&str> = Vec::new();
        let mut indent: Option<usize> = None;
        let flush = |script: &mut Vec<&str>| {
            let body = script.join("\n");
            script.clear();
            body
        };
        for line in text.lines() {
            let trimmed = line.trim_start();
            let leading = line.len() - trimmed.len();
            if let Some(run_at) = indent {
                if trimmed.is_empty() {
                    script.push(line);
                    continue;
                }
                if leading > run_at {
                    script.push(line);
                    continue;
                }
                let body = flush(&mut script);
                indent = None;
                assert!(
                    !body.contains("${{"),
                    "{path}: interpolated expression inside run:: {body:.200}"
                );
            }
            if let Some(rest) = trimmed.strip_prefix("run:") {
                let rest = rest.trim_start();
                if rest.starts_with('|') || rest.starts_with('>') || rest.is_empty() {
                    // Block scalar (`|`, `>`) or a plain multiline
                    // scalar: the body rides on the deeper-indented
                    // lines that follow. An empty rest with no
                    // continuation flushes an empty body, harmless.
                    indent = Some(leading);
                } else {
                    assert!(
                        !rest.contains("${{"),
                        "{path}: interpolated expression inside run:: {rest:.200}"
                    );
                }
            }
        }
        if indent.is_some() {
            let body = flush(&mut script);
            assert!(
                !body.contains("${{"),
                "{path}: interpolated expression inside run:: {body:.200}"
            );
        }
    }
    Ok(())
}

/// The staged bundle ships verified and lean: the per-leg download
/// tree is stripped before upload (it proved arrival for the sweep
/// and would otherwise duplicate every byte), SHA256SUMS sits beside
/// the bundle instead of inside the publish dir, and finalize
/// verifies notes, asset list, and checksums before deleting any
/// existing release. Verification lives in one entry
/// (VERIFY_BUNDLE in gha-finalize.oxfile), called before publish
/// and again after publish before tagging, so the two gates can
/// never drift.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflows and actions from the checkout layout"
)]
fn release_bundle_stays_verified_and_lean() -> Result<()> {
    let prepare = read_repo(".github/workflows/generic-prepare-release.yml")?;
    assert!(
        prepare.contains("rm -rf \"$STAGING_DIR/by-leg\""),
        "stage must strip the per-leg download tree before uploading the bundle"
    );
    assert!(
        !prepare.contains("$ARTIFACT_DIR/SHA256SUMS"),
        "SHA256SUMS must not ride inside the publish dir"
    );
    assert!(
        prepare.contains("CHECKSUMS_FILE:"),
        "the checksums step must target a file beside the bundle"
    );
    let gates = read_repo(".github/scripts/internal/gha-finalize.oxfile")?;
    for needle in [
        "release-notes.md missing from the bundle",
        "release-notes.md is empty",
        "swept-assets.txt missing from the bundle",
        "SHA256SUMS missing from the bundle",
        "checksum mismatch",
        "has no checksum",
        "was never swept",
        "outside the swept set",
        "swept-assets.txt and SHA256SUMS list different files",
    ] {
        assert!(
            gates.contains(needle),
            "the verify entry must fail closed on {needle:?}"
        );
    }
    for banned in ["sha256sum", "sort -u", "cut -c", "test -s", "test -f"] {
        assert!(
            !gates.contains(banned),
            "the verify entry must not shell out: {banned}"
        );
    }
    let finalize = read_repo(".github/actions/generic-finalize-release/action.yml")?;
    assert!(
        !finalize.contains("artifacts/SHA256SUMS"),
        "finalize must not read checksums from inside the publish dir"
    );
    let gates = read_repo(".github/scripts/internal/gha-finalize.oxfile")?;
    assert!(
        gates.contains("gh release delete"),
        "the shared script must delete-then-create for resume safety"
    );
    assert!(
        gates.contains("\"gh\", \"release\", \"create\""),
        "the notes-only path stays argv-form with one element per path"
    );
    assert!(
        gates.contains("swept-assets.txt") && gates.contains("\"$@\""),
        "the artifact path reads the validated list through ENV positional params"
    );
    assert!(
        !gates.contains("assets=(") && !gates.contains("${assets[@]}"),
        "no bash arrays in /bin/sh (dash rejects them after publish)"
    );
    assert!(
        !gates.contains("$assets"),
        "no nested LIST<STRING> may ride inside RUN [...] (no argv spread in the DSL)"
    );
    assert_eq!(
        finalize.matches("oxdock --call VERIFY_BUNDLE").count(),
        2,
        "finalize must call the verify entry twice (pre-publish and post-publish)"
    );
    let verify_at = finalize
        .find("Verify the staged bundle")
        .context("finalize must verify the bundle")?;
    let publish_at = finalize
        .find("Run the publish phase")
        .context("finalize must publish")?;
    let reverify_at = finalize
        .find("Re-verify the staged bundle after publish")
        .context("finalize must re-verify after publish")?;
    let tag_at = finalize
        .find("Tag the release")
        .context("finalize must tag")?;
    let create_at = finalize
        .find("Create the GitHub release")
        .context("finalize must delete-then-create for resume safety")?;
    assert!(
        verify_at < publish_at,
        "pre-publish verification must precede DO_PUBLISH"
    );
    assert!(
        publish_at < reverify_at && reverify_at < tag_at && tag_at < create_at,
        "post-publish re-verification must sit between publish and tag, before the release creation"
    );
    Ok(())
}

/// The pipeline pin splits in two: `pipeline_ref` stays the tag
/// name the engine bootstrap resolves to a release binary, and
/// `pipeline_sha` is the recorded commit SHA every downstream
/// checkout takes, so an approval wait cannot shift the pipeline
/// mid-run. OxDock's own caller names its release script
/// explicitly instead of loading it from the pipeline checkout.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads the repository workflows from the checkout layout"
)]
fn release_pipeline_pin_is_a_commit_sha() -> Result<()> {
    let prepare = read_repo(".github/workflows/generic-prepare-release.yml")?;
    assert!(
        prepare.contains("git -C .oxdock-pipeline-tmp rev-parse HEAD"),
        "resolve must record the pipeline checkout SHA"
    );
    assert!(
        prepare.contains("pipeline_ref: ${{ steps.pin.outputs.ref }}"),
        "resolve must export the tag ref as the engine pin"
    );
    assert!(
        prepare.contains("pipeline_sha: ${{ steps.pin-sha.outputs.sha }}"),
        "resolve must export the recorded SHA as the checkout pin"
    );
    assert!(
        prepare.contains("ref: ${{ needs.resolve.outputs.pipeline_sha }}"),
        "downstream checkouts must take the recorded SHA, not the moving ref"
    );
    assert!(
        prepare.contains("PIN_REF: ${{ needs.resolve.outputs.pipeline_ref }}"),
        "engine bootstraps must take the tag ref for release-binary lookup"
    );
    let finalize = read_repo(".github/actions/generic-finalize-release/action.yml")?;
    assert!(
        finalize.contains("pipeline_sha:"),
        "finalize must declare the pipeline_sha input"
    );
    assert!(
        finalize.contains("ref: ${{ inputs.pipeline_sha }}"),
        "finalize must check out the pinned SHA, never an unpinned ref"
    );
    assert!(
        finalize.contains("PIN_REF: ${{ inputs.pipeline_ref }}"),
        "finalize must bootstrap the engine from the tag ref"
    );
    assert!(
        finalize.contains("PIPELINE_SHA: ${{ inputs.pipeline_sha }}"),
        "finalize must gate on the SHA before checking out"
    );
    let caller = read_repo(".github/workflows/oxdock-release.yml")?;
    assert!(
        !caller.contains("release_oxfile: \"\""),
        "the caller must name its release script explicitly, never empty"
    );
    assert!(
        caller.contains("release_oxfile: \".github/scripts/release/oxdock-release.oxfile\""),
        "the caller must run its own checked-in release script"
    );
    assert!(
        caller.contains("pipeline_sha: ${{ needs.prepare.outputs.pipeline_sha }}"),
        "the caller must forward the recorded SHA into finalize"
    );
    Ok(())
}
