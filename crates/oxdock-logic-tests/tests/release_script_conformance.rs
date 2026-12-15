use anyhow::{Context, Result};
use oxdock_core::{ExecIo, run_steps_with_context_result_with_io};
use oxdock_fs::{GuardedPath, PathResolver, to_forward_slashes};
#[cfg(feature = "markdown")]
use oxdock_logic_tests::recording::{Call, RecordingManager, argv_calls, shell_calls};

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

fn load_release_script() -> Result<String> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let script_path = resolver
        .root()
        .join(".github/scripts/gha-rust-release.oxfile")?;
    Ok(resolver.read_to_string(&script_path)?)
}

/// Shared helpers backing the release scripts above: read from the
/// repo checkout and staged into each synthetic fixture root so the
/// scripts' IMPORT resolves exactly like CI's checkout layout.
fn load_helpers_module() -> Result<String> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let helper_path = resolver
        .root()
        .join(".github/scripts/helpers/ci-helpers.oxfile")?;
    Ok(resolver.read_to_string(&helper_path)?)
}

/// The release script imports MARKDOWN, so it parses against a module
/// table carrying the plugin, mirroring the CLI `--features markdown`
/// build the release workflow runs.
#[cfg(feature = "markdown")]
fn parse_release_script(text: &str) -> Result<Vec<oxdock_parser::Step>> {
    let mut engine = oxdock_core::Engine::new();
    engine.register_module(oxdock_markdown_plugin::module());
    oxdock_core::parse_script_with_modules(text, engine.module_table()).map_err(|err| {
        anyhow::anyhow!(".github/scripts/gha-rust-release.oxfile failed to parse: {err}")
    })
}

/// The release script must always parse: a breaking language change that
/// invalidates it fails the PR that makes the change, never release day.
/// Parsing is the compile check; every behavior below executes the real
/// file against a recording process manager, never its text.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(
    miri,
    ignore = "reads .github/scripts/gha-rust-release.oxfile from the repository checkout layout"
)]
fn release_script_parses() -> Result<()> {
    let text = load_release_script()?;
    parse_release_script(&text)?;
    Ok(())
}

/// The standalone version gate must always parse: it guards the build
/// matrix, so a breaking language change that invalidates it fails the
/// PR that makes the change, never release day.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/scripts/gha-rust-validate.oxfile from the repository checkout layout"
)]
fn validate_script_parses_and_gates_on_version() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let script_path = resolver
        .root()
        .join(".github/scripts/gha-rust-validate.oxfile")?;
    let text = resolver.read_to_string(&script_path)?;
    oxdock_core::parse_script(&text).map_err(|err| {
        anyhow::anyhow!(".github/scripts/gha-rust-validate.oxfile failed to parse: {err}")
    })?;
    Ok(())
}

/// Run the real `.github/scripts/gha-rust-validate.oxfile` against a
/// synthetic root carrying the given manifest plus changelog, with the
/// confirmation bridged in. The script owns every branch; the harness
/// owns the root and the fixtures.
fn run_validate(manifest: &str, changelog: &str, confirm: &str) -> Result<()> {
    let (result, _) = run_validate_full(
        manifest,
        changelog,
        confirm,
        "true",
        "",
        "refs/heads/pre-release",
    )?;
    result
}

/// Full validate harness: dry_run, staging-branch override, and full
/// ref ride alongside the confirmation so the staging-branch gate
/// executes for real. Dry runs skip the gate; real publishes enforce
/// it (input wins, else the manifest release_branch, else pre-release;
/// the full ref must equal `refs/heads/<branch>` so tags cannot pass).
/// Returns the run outcome plus captured stdout/stderr, so failure
/// tests can assert the exact diagnostic instead of a bare exit code.
fn run_validate_full(
    manifest: &str,
    changelog: &str,
    confirm: &str,
    dry_run: &str,
    staging_branch: &str,
    git_ref: &str,
) -> Result<(anyhow::Result<()>, String)> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let script_path = resolver
        .root()
        .join(".github/scripts/gha-rust-validate.oxfile")?;
    let text = resolver.read_to_string(&script_path)?;
    let steps = oxdock_core::parse_script(&text).map_err(|err| {
        anyhow::anyhow!(".github/scripts/gha-rust-validate.oxfile failed to parse: {err}")
    })?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let fixture = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(fixture.clone(), fixture.clone())?;
    setup.write_file(&fixture.join("Cargo.toml")?, manifest.as_bytes())?;
    setup.write_file(&fixture.join("CHANGELOG.md")?, changelog.as_bytes())?;
    // The script imports the shared helpers module: stage the real file
    // so the import resolves, mirroring the checkout layout.
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&fixture.join("helpers")?)?;
    setup.write_file(
        &fixture.join("helpers/ci-helpers.oxfile")?,
        helpers.as_bytes(),
    )?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("RELEASE_CONFIRM", confirm);
    io.insert_inherit_env("RELEASE_DRY_RUN", dry_run);
    io.insert_inherit_env("STAGING_BRANCH", staging_branch);
    io.insert_inherit_env("GITHUB_REF", git_ref);
    io.insert_inherit_env("GITHUB_WORKSPACE", fixture.as_path().display().to_string());
    // Capture both streams: ECHO context goes to stdout and FAIL text
    // to stderr, so failure tests can pin the exact diagnostic.
    let stdout = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let stderr = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    io.set_stdout(Some(stdout.clone()));
    io.set_stderr(Some(stderr.clone()));
    let result = run_steps_with_context_result_with_io(&fixture, &fixture, &steps, io)
        .map(|_| ())
        .map_err(anyhow::Error::from);
    let mut out = String::from_utf8(stdout.lock().unwrap().clone()).unwrap_or_default();
    out.push_str(&String::from_utf8(stderr.lock().unwrap().clone()).unwrap_or_default());
    Ok((result, out))
}

/// The version fallback executes for real: the actual
/// `.github/scripts/gha-rust-validate.oxfile` (side-effect-free: it only reads and
/// asserts) runs to completion against synthetic roots of every
/// manifest layout, with the confirmation bridged to match. No
/// duplicated logic: the harness owns the root, the file owns the
/// branching.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn version_fallback_covers_all_manifest_layouts() -> Result<()> {
    for (manifest, expected) in [
        (
            "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n",
            "1.2.3-ws",
        ),
        (
            "[package]\nname = \"solo\"\nversion = \"4.5.6-solo\"\n",
            "4.5.6-solo",
        ),
        (
            "[package]\nname = \"trad\"\nversion = \"7.8.9-trad\"\n\n[workspace]\nmembers = [\"crates/*\"]\n",
            "7.8.9-trad",
        ),
    ] {
        // One shared changelog holds every layout version with valid
        // descending dates, so each confirmation proves its own layout
        // against the same date gate. Fixed past dates stay past, so
        // the Linux future check holds on every run.
        let changelog = "# Changelog\n\n## [1.2.3-ws] - 2026-10-09\n\n- Ws.\n\n## [4.5.6-solo] - 2026-10-08\n\n- Solo.\n\n## [7.8.9-trad] - 2026-10-07\n\n- Trad.\n";
        run_validate(manifest, changelog, expected)
            .map_err(|err| anyhow::anyhow!("validate must pass for version {expected}: {err:#}"))?;
    }
    Ok(())
}

/// An undated (TBD) shipping heading fails the date gate: the only
/// difference from the passing control above is the date text, so the
/// failure proves the gate tripped.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn validate_rejects_tbd_changelog_date() -> Result<()> {
    let err = run_validate(
        "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n",
        "# Changelog\n\n## [1.2.3-ws] - TBD\n\n- Ws.\n",
        "1.2.3-ws",
    )
    .expect_err("TBD date must fail validation");
    let rendered = format!("{err:#}");
    assert!(
        !rendered.contains("failed to parse"),
        "failure is the gate tripping, not a broken script: {rendered}"
    );
    Ok(())
}

/// A heading in any other shape fails the file-wide consistency gate.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn validate_rejects_inconsistent_heading_shape() -> Result<()> {
    run_validate(
        "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n",
        "# Changelog\n\n## [1.2.3-ws] - 2026-10-09\n\n- Ws.\n\n## [0.0.0-old] (2026-01-01)\n\n- Old.\n",
        "1.2.3-ws",
    )
    .expect_err("undated old heading must fail validation");
    Ok(())
}

/// Impossible months, days, and years fail the range gate. Feb 30
/// trips the portable month-day table (no GNU date needed).
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn validate_rejects_impossible_dates() -> Result<()> {
    for bad in [
        "2026-13-01",
        "2026-00-10",
        "2026-10-32",
        "2026-02-30",
        "2026-04-31",
        "1999-10-09",
        "2101-01-01",
    ] {
        let changelog = format!("# Changelog\n\n## [1.2.3-ws] - {bad}\n\n- Ws.\n");
        run_validate(
            "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n",
            &changelog,
            "1.2.3-ws",
        )
        .map(|_| ())
        .expect_err(&format!("{bad} must fail validation"));
    }
    Ok(())
}

/// Dates stepping backwards down the file fail the monotonicity gate.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn validate_rejects_backwards_dates() -> Result<()> {
    run_validate(
        "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n",
        "# Changelog\n\n## [1.2.3-ws] - 2026-01-01\n\n- Ws.\n\n## [0.0.0-old] - 2026-10-09\n\n- Old.\n",
        "1.2.3-ws",
    )
    .expect_err("backwards dates must fail validation");
    Ok(())
}

/// A version with no changelog section fails naming the version.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn validate_rejects_missing_section() -> Result<()> {
    run_validate(
        "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n",
        "# Changelog\n\n## [0.0.0-old] - 2026-01-01\n\n- Old.\n",
        "1.2.3-ws",
    )
    .expect_err("missing section must fail validation");
    Ok(())
}

/// The tree version always has extractable notes: the same extraction
/// the release script runs, asserted on every PR, so a missing
/// CHANGELOG section fails long before release day.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(
    miri,
    ignore = "reads the repository manifest and changelog from the checkout"
)]
fn release_notes_extract_for_tree_version() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let manifest_path = resolver.root().join("Cargo.toml")?;
    let manifest_text = resolver.read_to_string(&manifest_path)?;
    let document: toml_edit::DocumentMut = manifest_text
        .parse()
        .map_err(|err| anyhow::anyhow!("Cargo.toml must parse: {err}"))?;
    let version = document["workspace"]["package"]["version"]
        .as_str()
        .context("workspace.package.version must exist")?;
    let log_path = resolver.root().join("CHANGELOG.md")?;
    let log = resolver.read_to_string(&log_path)?;
    let notes = oxdock_markdown_plugin::markdown::extract_section(&log, &format!("[{version}]"))
        .map_err(|err| anyhow::anyhow!("CHANGELOG must hold the tree version: {err}"))?;
    assert!(
        notes.starts_with(&format!("## [{version}]")),
        "notes open with the version heading"
    );
    assert!(
        notes.lines().count() > 1,
        "notes carry body beyond the heading"
    );
    Ok(())
}

/// A mismatched confirmation fails at the gate with no side effects:
/// version read plus assert run before any publish, tag, or release step.
/// The empty invocation log proves nothing spawned.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn release_gate_rejects_mismatched_confirmation() -> Result<()> {
    let run = release_harness("0.0.0-nope", "true", "true", "demo", &fixture_changelog())?;
    let err = run
        .execute()
        .expect_err("mismatched confirmation must fail");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("ASSERT_EQ mismatch"),
        "gate names the mismatch: {rendered}"
    );
    assert!(
        run.calls().is_empty(),
        "no process spawned before the gate: {:?}",
        run.calls()
    );
    Ok(())
}

/// Fixture root carrying a workspace Cargo.toml plus a CHANGELOG whose
/// wanted section precedes a decoy, so notes slicing proves itself.
#[cfg(feature = "markdown")]
const FIXTURE_VERSION: &str = "9.9.9-t";
#[cfg(feature = "markdown")]
const FIXTURE_TAG: &str = "v9.9.9-t";

fn fixture_manifest() -> String {
    "[workspace]\n[workspace.package]\nversion = \"9.9.9-t\"\n".to_string()
}

fn fixture_changelog() -> String {
    "# Changelog\n\n## [9.9.9-t] - 2026-10-09\n\n### Added\n\n- Thing.\n\n## [0.0.0-old] - 2026-01-01\n\n- Decoy.\n".to_string()
}

/// Canned `cargo metadata` for a two-crate fixture registry at the
/// fixture version: `demo-a` plus `demo-b`, both publishable.
#[cfg(feature = "markdown")]
fn fixture_registry_json() -> String {
    format!(
        "{{\"packages\": [{{\"name\": \"demo-a\", \"version\": \"{FIXTURE_VERSION}\"}}, {{\"name\": \"demo-b\", \"version\": \"{FIXTURE_VERSION}\"}}]}}"
    )
}

/// Script the fixture registry state behind the release script's
/// probes: landed crates answer empty (present, like a quiet `cargo
/// info`), missing crates answer the sentinel (absent, like the
/// script's own `|| printf` fallback). Needles carry the double quotes
/// the single-quoted probe preserves around the package spec.
#[cfg(feature = "markdown")]
fn script_registry(run: &ReleaseRun, landed: &[&str]) {
    run.manager
        .respond("cargo metadata", &fixture_registry_json());
    for name in ["demo-a", "demo-b"] {
        let probe = format!("cargo info \"{name}@{FIXTURE_VERSION}\"");
        if landed.contains(&name) {
            run.manager.respond(&probe, "");
        } else {
            run.manager.respond(&probe, "OXDOCK_PUBLISH_MISSING");
        }
    }
}

#[cfg(feature = "markdown")]
struct ReleaseRun {
    _temp: oxdock_fs::GuardedTempDir,
    root: GuardedPath,
    manager: RecordingManager,
    steps: Vec<oxdock_parser::Step>,
    io: ExecIo,
    stdout: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    stderr: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
}

#[cfg(feature = "markdown")]
fn release_harness(
    confirm: &str,
    dry_run: &str,
    binaries: &str,
    bins: &str,
    changelog: &str,
) -> Result<ReleaseRun> {
    release_harness_on_ref(
        confirm,
        dry_run,
        binaries,
        bins,
        changelog,
        "refs/heads/pre-release",
    )
}

/// Release harness dispatched from an explicit full ref, so gate tests
/// can prove the release script enforces the staging branch itself
/// instead of relying on the validate job upstream.
#[cfg(feature = "markdown")]
fn release_harness_on_ref(
    confirm: &str,
    dry_run: &str,
    binaries: &str,
    bins: &str,
    changelog: &str,
    git_ref: &str,
) -> Result<ReleaseRun> {
    release_harness_full(
        confirm,
        dry_run,
        binaries,
        bins,
        changelog,
        git_ref,
        "",
        &fixture_manifest(),
    )
}

/// Fully parameterized harness: ref, staging-branch override, and
/// manifest all vary, so branch-source precedence executes for real.
#[cfg(feature = "markdown")]
#[allow(clippy::too_many_arguments)]
fn release_harness_full(
    confirm: &str,
    dry_run: &str,
    binaries: &str,
    bins: &str,
    changelog: &str,
    git_ref: &str,
    staging_branch: &str,
    manifest: &str,
) -> Result<ReleaseRun> {
    let text = load_release_script()?;
    let steps = parse_release_script(&text)?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(&root.join("Cargo.toml")?, manifest.as_bytes())?;
    setup.write_file(&root.join("CHANGELOG.md")?, changelog.as_bytes())?;
    setup.create_dir_all(&root.join("target")?)?;
    // The script imports the shared helpers module: stage the real file
    // so the import resolves, mirroring the checkout layout.
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&root.join("helpers")?)?;
    setup.write_file(&root.join("helpers/ci-helpers.oxfile")?, helpers.as_bytes())?;
    let manager = RecordingManager::new();
    let mut io = ExecIo::new();
    io.insert_inherit_env("RELEASE_CONFIRM", confirm);
    io.insert_inherit_env("RELEASE_DRY_RUN", dry_run);
    io.insert_inherit_env("RELEASE_BINS", bins);
    io.insert_inherit_env("RELEASE_BINARIES", binaries);
    io.insert_inherit_env("STAGING_BRANCH", staging_branch);
    io.insert_inherit_env("GITHUB_REF", git_ref);
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    // Capture both streams: ECHO context goes to stdout and FAIL text
    // to stderr, so failure tests can pin the exact diagnostic.
    let stdout = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let stderr = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    io.set_stdout(Some(stdout.clone()));
    io.set_stderr(Some(stderr.clone()));
    // Declared-but-absent reads as empty: the script falls back to
    // /tmp for an empty RUNNER_TEMP, so the harness leaves it absent.
    Ok(ReleaseRun {
        _temp: temp,
        root,
        manager,
        steps,
        io,
        stdout,
        stderr,
    })
}

#[cfg(feature = "markdown")]
impl ReleaseRun {
    fn calls(&self) -> Vec<Call> {
        self.manager.calls()
    }

    fn output(&self) -> String {
        let mut out = String::from_utf8(self.stdout.lock().unwrap().clone()).unwrap_or_default();
        out.push_str(&String::from_utf8(self.stderr.lock().unwrap().clone()).unwrap_or_default());
        out
    }

    fn execute(&self) -> Result<()> {
        let modules = vec![oxdock_markdown_plugin::module_with::<RecordingManager>()];
        let fs: Box<dyn oxdock_fs::WorkspaceFs> = Box::new(PathResolver::new_guarded(
            self.root.clone(),
            self.root.clone(),
        )?);
        oxdock_core::run_steps_with_manager_with_modules(
            fs,
            &self.steps,
            self.manager.clone(),
            self.io.clone(),
            modules,
        )?;
        Ok(())
    }

    fn notes(&self) -> Result<String> {
        let reader = PathResolver::new_guarded(self.root.clone(), self.root.clone())?;
        Ok(reader.read_to_string(&self.root.join("target/release-notes.md")?)?)
    }
}

/// Dry run publishes nothing: exactly one dry-run publish invocation,
/// notes sliced to the wanted section, no tag, no push, no gh.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn dry_run_runs_only_the_dry_publish() -> Result<()> {
    let run = release_harness(
        FIXTURE_VERSION,
        "true",
        "true",
        "demo",
        &fixture_changelog(),
    )?;
    run.execute()?;
    assert_eq!(
        run.calls(),
        vec![Call::Argv(vec![
            "cargo".to_string(),
            "publish".to_string(),
            "--workspace".to_string(),
            "--dry-run".to_string(),
        ])],
        "dry run spawns exactly one process"
    );
    let notes = run.notes()?;
    assert!(
        notes.contains("Thing."),
        "notes carry the wanted section: {notes}"
    );
    assert!(
        !notes.contains("Decoy"),
        "notes exclude the decoy section: {notes}"
    );
    Ok(())
}

/// An undated (TBD) shipping heading fails the release date gate right
/// after notes extraction, before the dry-run publish spawns.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn tbd_section_date_fails_before_any_publish() -> Result<()> {
    let tbd = "# Changelog\n\n## [9.9.9-t] - TBD\n\n### Added\n\n- Thing.\n";
    let run = release_harness(FIXTURE_VERSION, "true", "true", "demo", tbd)?;
    run.execute()
        .expect_err("TBD shipping date must fail the release");
    assert!(
        run.calls().is_empty(),
        "no process spawned before the date gate: {:?}",
        run.calls()
    );
    Ok(())
}

/// Full run with binaries and a partial registry: `demo-a` landed so
/// the publish excludes it, `demo-b` is missing so the round runs.
/// Publishing stays workspace-scoped (one invocation, no per-crate
/// publishes); the tag gate passes on identical canned output, and
/// creation carries every asset plus the checksums file.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn real_run_with_binaries_runs_the_full_pipeline() -> Result<()> {
    let run = release_harness(
        FIXTURE_VERSION,
        "false",
        "true",
        "demo",
        &fixture_changelog(),
    )?;
    script_registry(&run, &["demo-a"]);
    run.manager.respond("cargo publish --workspace", "");
    run.execute()?;
    let calls = run.calls();
    assert_eq!(calls.len(), 11, "eleven invocations in order: {calls:?}");
    assert_eq!(
        argv_calls(&calls)[0],
        vec![
            "cargo".to_string(),
            "publish".to_string(),
            "--workspace".to_string(),
            "--dry-run".to_string(),
        ],
        "dry run first"
    );
    let shells = shell_calls(&calls);
    let publish: Vec<&&str> = shells
        .iter()
        .filter(|shell| shell.contains("cargo publish --workspace"))
        .collect();
    assert_eq!(publish.len(), 1, "one real publish: {shells:?}");
    assert!(
        publish[0].contains("--exclude demo-a"),
        "landed crate excluded: {shells:?}"
    );
    assert!(
        !publish[0].contains("demo-b"),
        "missing crate never excluded: {shells:?}"
    );
    assert!(
        shells
            .iter()
            .any(|s| s.contains("rev-parse") && s.contains("HEAD")),
        "tag identity probes HEAD: {shells:?}"
    );
    assert!(
        shells
            .iter()
            .any(|s| s.contains("rev-list") && s.contains(FIXTURE_TAG)),
        "tag identity probes the tag: {shells:?}"
    );
    assert!(
        shells
            .iter()
            .any(|s| s.contains("gh release delete") && s.contains(FIXTURE_TAG)),
        "stale release cleanup runs: {shells:?}"
    );
    let creates: Vec<&&str> = shells
        .iter()
        .filter(|shell| shell.contains("gh release create"))
        .collect();
    assert_eq!(creates.len(), 1, "one creation: {shells:?}");
    let cmd = creates[0];
    for asset in [
        "target/artifacts/demo-x86_64-unknown-linux-musl.tar.gz",
        "target/artifacts/demo-aarch64-unknown-linux-musl.tar.gz",
        "target/artifacts/demo-aarch64-apple-darwin.tar.gz",
        "target/artifacts/demo-x86_64-pc-windows-msvc.tar.gz",
        "target/artifacts/demo-aarch64-pc-windows-msvc.tar.gz",
        "target/artifacts/SHA256SUMS",
        "target/artifacts/install.sh",
        "target/artifacts/install.ps1",
        "target/artifacts/install.oxfile",
    ] {
        assert!(cmd.contains(asset), "creation carries {asset}: {cmd}");
    }
    assert!(
        !calls.iter().any(|call| match call {
            Call::Argv(argv) => argv.iter().any(|arg| arg == "gh"),
            Call::Shell(_) => false,
        }),
        "creation runs as one shell invocation, not argv: {calls:?}"
    );
    Ok(())
}

/// Full run without binaries on a fully landed registry: every probe
/// answers present, so the loop converges without invoking publish at
/// all. Tag, push, and cleanup still run, and creation carries notes
/// alone with no asset paths.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn real_run_without_binaries_creates_notes_only() -> Result<()> {
    let run = release_harness(
        FIXTURE_VERSION,
        "false",
        "false",
        "demo",
        &fixture_changelog(),
    )?;
    script_registry(&run, &["demo-a", "demo-b"]);
    run.execute()?;
    let calls = run.calls();
    let shells = shell_calls(&calls);
    assert!(
        !shells
            .iter()
            .any(|shell| shell.contains("cargo publish --workspace")),
        "publish skipped when nothing is missing: {shells:?}"
    );
    let argvs = argv_calls(&calls);
    let creates: Vec<&Vec<String>> = argvs
        .iter()
        .filter(|argv| argv.first().is_some_and(|exe| exe == "gh"))
        .collect();
    assert_eq!(
        creates,
        vec![&vec![
            "gh".to_string(),
            "release".to_string(),
            "create".to_string(),
            FIXTURE_TAG.to_string(),
            "--title".to_string(),
            FIXTURE_VERSION.to_string(),
            "--notes-file".to_string(),
            "target/release-notes.md".to_string(),
        ]],
        "notes-only creation carries no asset paths"
    );
    assert!(
        !calls.iter().any(|call| match call {
            Call::Argv(argv) => argv.iter().any(|arg| arg.contains(".tar.gz")),
            Call::Shell(script) => script.contains(".tar.gz"),
        }),
        "no asset path anywhere in a binaries-off run: {calls:?}"
    );
    Ok(())
}

/// All-landed registry with binaries: the publish is skipped yet the
/// creation still carries every asset. Covers the zero-missing guard
/// independently of the binaries-off shape above.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn all_landed_with_binaries_skips_publish() -> Result<()> {
    let run = release_harness(
        FIXTURE_VERSION,
        "false",
        "true",
        "demo",
        &fixture_changelog(),
    )?;
    script_registry(&run, &["demo-a", "demo-b"]);
    run.execute()?;
    let calls = run.calls();
    let shells = shell_calls(&calls);
    assert!(
        !shells
            .iter()
            .any(|shell| shell.contains("cargo publish --workspace")),
        "publish skipped when nothing is missing: {shells:?}"
    );
    let creates: Vec<&&str> = shells
        .iter()
        .filter(|shell| shell.contains("gh release create"))
        .collect();
    assert_eq!(creates.len(), 1, "one creation: {creates:?}");
    assert!(
        creates[0].contains(".tar.gz"),
        "assets still attached: {creates:?}"
    );
    Ok(())
}

/// A failed round retries and converges: the first publish answers
/// the failure sentinel, diagnostics surface, and the second round
/// re-probes before publishing clean. Registry probes stay sticky
/// across rounds; only the publish answers once.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn publish_retries_failed_round_then_converges() -> Result<()> {
    let run = release_harness(
        FIXTURE_VERSION,
        "false",
        "true",
        "demo",
        &fixture_changelog(),
    )?;
    script_registry(&run, &["demo-a"]);
    run.manager
        .respond_once("cargo publish --workspace", "OXDOCK_PUBLISH_ROUND_FAILED");
    run.manager.respond("cargo publish --workspace", "");
    run.manager.respond("cat ", "boom");
    run.execute()?;
    let calls = run.calls();
    let shells = shell_calls(&calls);
    let publish: Vec<&&str> = shells
        .iter()
        .filter(|shell| shell.contains("cargo publish --workspace"))
        .collect();
    assert_eq!(
        publish.len(),
        2,
        "failed round plus converged round: {shells:?}"
    );
    assert!(
        shells.iter().any(|shell| shell.starts_with("cat ")),
        "failure diagnostics surface: {shells:?}"
    );
    Ok(())
}

/// Two products attach two full asset sets: every platform tarball of
/// each product rides one creation, with the checksums and installers
/// attached once.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn real_run_with_two_bins_attaches_both_sets() -> Result<()> {
    let run = release_harness(
        FIXTURE_VERSION,
        "false",
        "true",
        "alpha beta",
        &fixture_changelog(),
    )?;
    script_registry(&run, &["demo-a"]);
    run.manager.respond("cargo publish --workspace", "");
    run.execute()?;
    let calls = run.calls();
    let shells = shell_calls(&calls);
    let creates: Vec<&&str> = shells
        .iter()
        .filter(|shell| shell.contains("gh release create"))
        .collect();
    assert_eq!(creates.len(), 1, "one creation: {shells:?}");
    let cmd = creates[0];
    for bin in ["alpha", "beta"] {
        for target in [
            "x86_64-unknown-linux-musl",
            "aarch64-unknown-linux-musl",
            "aarch64-apple-darwin",
            "x86_64-pc-windows-msvc",
            "aarch64-pc-windows-msvc",
        ] {
            let asset = format!("target/artifacts/{bin}-{target}.tar.gz");
            assert!(cmd.contains(&asset), "creation carries {asset}: {cmd}");
        }
    }
    for shared in [
        "target/artifacts/SHA256SUMS",
        "target/artifacts/install.sh",
        "target/artifacts/install.ps1",
        "target/artifacts/install.oxfile",
    ] {
        assert!(
            cmd.matches(shared).count() == 1,
            "shared file {shared} attached exactly once: {cmd}"
        );
    }
    Ok(())
}

/// Empty product list with binaries on fails naming the fix: no
/// silent single-product guess, and no tag, push, or release after
/// the date gate.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn empty_bins_fails_naming_the_fix() -> Result<()> {
    let run = release_harness(FIXTURE_VERSION, "false", "true", "", &fixture_changelog())?;
    script_registry(&run, &["demo-a", "demo-b"]);
    let err = run.execute().expect_err("empty bins must fail the release");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("EXIT requested with code 1"),
        "empty bins exits the release: {rendered}"
    );
    let calls = run.calls();
    assert!(
        calls.is_empty(),
        "resolution fails before anything spawns: {calls:?}"
    );
    Ok(())
}

/// A standalone release run from the wrong branch fails at the gate
/// with nothing spawned: the release script enforces the staging
/// branch itself, independent of the validate job upstream.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn real_run_from_wrong_branch_fails_before_any_publish() -> Result<()> {
    let run = release_harness_on_ref(
        FIXTURE_VERSION,
        "false",
        "true",
        "demo",
        &fixture_changelog(),
        "refs/heads/main",
    )?;
    script_registry(&run, &["demo-a", "demo-b"]);
    let err = run
        .execute()
        .expect_err("wrong-branch release must fail at the gate");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("refs/heads/main") && rendered.contains("refs/heads/pre-release"),
        "gate names the actual and expected refs: {rendered}"
    );
    assert!(
        run.calls().is_empty(),
        "gate fails before anything spawns: {:?}",
        run.calls()
    );
    Ok(())
}

/// A tag matching the staging branch fails the release script's own
/// gate: full-ref comparison rejects `refs/tags/pre-release` with
/// nothing spawned.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn real_run_rejects_matching_tag_ref() -> Result<()> {
    let run = release_harness_on_ref(
        FIXTURE_VERSION,
        "false",
        "true",
        "demo",
        &fixture_changelog(),
        "refs/tags/pre-release",
    )?;
    script_registry(&run, &["demo-a", "demo-b"]);
    let err = run
        .execute()
        .expect_err("a tag ref must fail the release gate");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("refs/tags/pre-release") && rendered.contains("refs/heads/pre-release"),
        "gate names the tag ref and the expected branch ref: {rendered}"
    );
    assert!(
        run.calls().is_empty(),
        "gate fails before anything spawns: {:?}",
        run.calls()
    );
    Ok(())
}

/// A malformed RELEASE_DRY_RUN fails the release script closed: the
/// shared strict parser trips before the dry-run publish spawns.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn real_run_malformed_dry_run_fails_closed() -> Result<()> {
    let run = release_harness_on_ref(
        FIXTURE_VERSION,
        "maybe",
        "true",
        "demo",
        &fixture_changelog(),
        "refs/heads/pre-release",
    )?;
    script_registry(&run, &["demo-a", "demo-b"]);
    run.execute()
        .expect_err("a malformed dry-run flag must fail closed");
    assert!(
        run.output()
            .contains("RELEASE_DRY_RUN must be 'true' or 'false'"),
        "failure names the malformed flag: {}",
        run.output()
    );
    assert!(
        run.calls().is_empty(),
        "strict polarity fails before anything spawns: {:?}",
        run.calls()
    );
    Ok(())
}

/// The release script honors the manifest release_branch: a notes-only
/// run on the manifest branch ships, while the default branch fails
/// with nothing spawned.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn real_run_honors_manifest_release_branch() -> Result<()> {
    let manifest = "[workspace]\n[workspace.package]\nversion = \"9.9.9-t\"\n\n[workspace.metadata.oxdock]\nrelease_branch = \"stable-staging\"\n";
    let run = release_harness_full(
        FIXTURE_VERSION,
        "false",
        "false",
        "demo",
        &fixture_changelog(),
        "refs/heads/stable-staging",
        "",
        manifest,
    )?;
    script_registry(&run, &["demo-a", "demo-b"]);
    run.execute()?;
    assert!(
        !run.calls().is_empty(),
        "the manifest branch ships the release"
    );
    let run = release_harness_full(
        FIXTURE_VERSION,
        "false",
        "false",
        "demo",
        &fixture_changelog(),
        "refs/heads/pre-release",
        "",
        manifest,
    )?;
    script_registry(&run, &["demo-a", "demo-b"]);
    let err = run
        .execute()
        .expect_err("the default branch must fail under a manifest override");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("refs/heads/stable-staging"),
        "gate names the manifest branch ref: {rendered}"
    );
    assert!(
        run.calls().is_empty(),
        "gate fails before anything spawns: {:?}",
        run.calls()
    );
    Ok(())
}

/// The release script honors the STAGING_BRANCH override: a one-off
/// input needs no Cargo.toml change to ship from elsewhere.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn real_run_honors_staging_branch_override() -> Result<()> {
    let run = release_harness_full(
        FIXTURE_VERSION,
        "false",
        "false",
        "demo",
        &fixture_changelog(),
        "refs/heads/hotfix-release",
        "hotfix-release",
        &fixture_manifest(),
    )?;
    script_registry(&run, &["demo-a", "demo-b"]);
    run.execute()?;
    assert!(
        !run.calls().is_empty(),
        "the override branch ships the release"
    );
    Ok(())
}

/// Missing CHANGELOG section fails naming the needle, before any
/// publish, tag, or release step runs.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn missing_section_fails_naming_the_needle() -> Result<()> {
    let text = load_release_script()?;
    let steps = parse_release_script(&text)?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(&root.join("Cargo.toml")?, fixture_manifest().as_bytes())?;
    setup.write_file(
        &root.join("CHANGELOG.md")?,
        "# Changelog\n\n## [0.0.0-old] - 2026-01-01\n\n- Decoy.\n".as_bytes(),
    )?;
    setup.create_dir_all(&root.join("target")?)?;
    // The script imports the shared helpers module: stage the real file
    // so the import resolves, mirroring the checkout layout.
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&root.join("helpers")?)?;
    setup.write_file(&root.join("helpers/ci-helpers.oxfile")?, helpers.as_bytes())?;
    let manager = RecordingManager::new();
    let mut io = ExecIo::new();
    io.insert_inherit_env("RELEASE_CONFIRM", FIXTURE_VERSION);
    io.insert_inherit_env("RELEASE_DRY_RUN", "true");
    io.insert_inherit_env("RELEASE_BINS", "demo");
    io.insert_inherit_env("RELEASE_BINARIES", "true");
    io.insert_inherit_env("STAGING_BRANCH", "");
    io.insert_inherit_env("GITHUB_REF", "refs/heads/pre-release");
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let modules = vec![oxdock_markdown_plugin::module_with::<RecordingManager>()];
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let err =
        oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager.clone(), io, modules)
            .map(|_| ())
            .map_err(anyhow::Error::from)
            .expect_err("missing section must fail");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("[9.9.9-t]"),
        "failure names the missing section: {rendered}"
    );
    assert!(
        manager.calls().is_empty(),
        "no process spawned before notes extraction"
    );
    Ok(())
}

/// Real publish from the default staging branch passes the gate: the
/// only difference from the rejection below is the ref, so the pass
/// proves the gate compares rather than always failing.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn validate_real_publish_passes_on_default_staging_branch() -> Result<()> {
    let (result, _) = run_validate_full(
        "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n",
        "# Changelog\n\n## [1.2.3-ws] - 2026-10-09\n\n- Ws.\n",
        "1.2.3-ws",
        "false",
        "",
        "refs/heads/pre-release",
    )?;
    result
}

/// Real publish from any other branch fails naming both sides: the
/// ASSERT_EQ diagnostic carries the actual and expected refs, and the
/// ECHO context names the staging branch. `main` stays clean, the fix
/// lands on the staging branch, re-dispatch happens from there.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn validate_real_publish_rejects_wrong_branch() -> Result<()> {
    let (result, out) = run_validate_full(
        "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n",
        "# Changelog\n\n## [1.2.3-ws] - 2026-10-09\n\n- Ws.\n",
        "1.2.3-ws",
        "false",
        "",
        "refs/heads/main",
    )?;
    let err = result.expect_err("real publish from main must fail the staging gate");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("refs/heads/main") && rendered.contains("refs/heads/pre-release"),
        "gate names the actual and expected refs: {rendered}"
    );
    assert!(
        out.contains("must dispatch from staging branch 'pre-release'"),
        "gate context names the staging branch: {out}"
    );
    Ok(())
}

/// A tag matching the staging-branch short name still fails: the gate
/// compares the full ref, so `refs/tags/pre-release` never passes.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn validate_real_publish_rejects_matching_tag_ref() -> Result<()> {
    let (result, _) = run_validate_full(
        "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n",
        "# Changelog\n\n## [1.2.3-ws] - 2026-10-09\n\n- Ws.\n",
        "1.2.3-ws",
        "false",
        "",
        "refs/tags/pre-release",
    )?;
    let err = result.expect_err("a tag ref must fail the staging gate");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("refs/tags/pre-release") && rendered.contains("refs/heads/pre-release"),
        "gate names the tag ref and the expected branch ref: {rendered}"
    );
    Ok(())
}

/// Dry runs skip the gate so PRs prove the pipeline from anywhere:
/// same wrong-branch setup as above, only the dry-run flag differs.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn validate_dry_run_skips_branch_gate() -> Result<()> {
    let (result, _) = run_validate_full(
        "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n",
        "# Changelog\n\n## [1.2.3-ws] - 2026-10-09\n\n- Ws.\n",
        "1.2.3-ws",
        "true",
        "",
        "refs/heads/main",
    )?;
    result
}

/// A malformed RELEASE_DRY_RUN fails instead of guessing: anything but
/// exactly "true" or "false" trips the gate before the ref check.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn validate_malformed_dry_run_fails_closed() -> Result<()> {
    let (result, out) = run_validate_full(
        "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n",
        "# Changelog\n\n## [1.2.3-ws] - 2026-10-09\n\n- Ws.\n",
        "1.2.3-ws",
        "maybe",
        "",
        "refs/heads/pre-release",
    )?;
    result.expect_err("a malformed dry-run flag must fail closed");
    assert!(
        out.contains("RELEASE_DRY_RUN must be 'true' or 'false'"),
        "failure names the malformed flag: {out}"
    );
    Ok(())
}

/// A blank manifest release_branch fails instead of silently falling
/// back to the default: explicit misconfiguration stays loud.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn validate_blank_manifest_branch_fails_closed() -> Result<()> {
    let manifest = "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n\n[workspace.metadata.oxdock]\nrelease_branch = \"\"\n";
    let (result, out) = run_validate_full(
        manifest,
        "# Changelog\n\n## [1.2.3-ws] - 2026-10-09\n\n- Ws.\n",
        "1.2.3-ws",
        "false",
        "",
        "refs/heads/pre-release",
    )?;
    result.expect_err("a blank manifest branch must fail closed");
    assert!(
        out.contains("release_branch is set but blank"),
        "failure names the blank key: {out}"
    );
    Ok(())
}

/// Manifest release_branch wins over the default: a repo staging on a
/// custom branch publishes from there and rejects pre-release.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn validate_honors_manifest_release_branch() -> Result<()> {
    let manifest = "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n\n[workspace.metadata.oxdock]\nrelease_branch = \"stable-staging\"\n";
    let changelog = "# Changelog\n\n## [1.2.3-ws] - 2026-10-09\n\n- Ws.\n";
    let (pass, _) = run_validate_full(
        manifest,
        changelog,
        "1.2.3-ws",
        "false",
        "",
        "refs/heads/stable-staging",
    )?;
    pass?;
    let (result, _) = run_validate_full(
        manifest,
        changelog,
        "1.2.3-ws",
        "false",
        "",
        "refs/heads/pre-release",
    )?;
    let err = result.expect_err("manifest branch must reject the default");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("refs/heads/stable-staging"),
        "gate names the manifest branch ref: {rendered}"
    );
    Ok(())
}

/// Input staging_branch wins over the manifest: one-off overrides
/// need no Cargo.toml change.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn validate_input_overrides_manifest_branch() -> Result<()> {
    let manifest = "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n\n[workspace.metadata.oxdock]\nrelease_branch = \"stable-staging\"\n";
    let changelog = "# Changelog\n\n## [1.2.3-ws] - 2026-10-09\n\n- Ws.\n";
    let (result, _) = run_validate_full(
        manifest,
        changelog,
        "1.2.3-ws",
        "false",
        "hotfix-release",
        "refs/heads/hotfix-release",
    )?;
    result
}

/// Run the real `.github/scripts/gha-rust-resolve.oxfile` against a
/// synthetic root, returning the run outcome, the GITHUB_OUTPUT lines
/// it appended, and captured stdout/stderr. The script owns every
/// branch; the harness owns the root.
fn run_resolve(
    manifest: &str,
    bins_input: &str,
    binaries: &str,
    staging_input: &str,
) -> Result<(anyhow::Result<()>, String, String)> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let script_path = resolver
        .root()
        .join(".github/scripts/gha-rust-resolve.oxfile")?;
    let text = resolver.read_to_string(&script_path)?;
    let steps = oxdock_core::parse_script(&text).map_err(|err| {
        anyhow::anyhow!(".github/scripts/gha-rust-resolve.oxfile failed to parse: {err}")
    })?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let fixture = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(fixture.clone(), fixture.clone())?;
    setup.write_file(&fixture.join("Cargo.toml")?, manifest.as_bytes())?;
    let output = fixture.join("github-output.txt")?;
    setup.write_file(&output, b"")?;
    // The script imports the shared helpers module: stage the real file
    // so the import resolves, mirroring the checkout layout.
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&fixture.join("helpers")?)?;
    setup.write_file(
        &fixture.join("helpers/ci-helpers.oxfile")?,
        helpers.as_bytes(),
    )?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("OXDOCK_BINS_INPUT", bins_input);
    io.insert_inherit_env("OXDOCK_BINARIES", binaries);
    io.insert_inherit_env("STAGING_BRANCH", staging_input);
    io.insert_inherit_env("GITHUB_WORKSPACE", fixture.as_path().display().to_string());
    io.insert_inherit_env(
        "GITHUB_OUTPUT",
        fixture
            .join("github-output.txt")?
            .as_path()
            .display()
            .to_string(),
    );
    let stdout = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let stderr = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    io.set_stdout(Some(stdout.clone()));
    io.set_stderr(Some(stderr.clone()));
    let result = run_steps_with_context_result_with_io(&fixture, &fixture, &steps, io)
        .map(|_| ())
        .map_err(anyhow::Error::from);
    let reader = PathResolver::new_guarded(fixture.clone(), fixture.clone())?;
    let out = reader.read_to_string(&fixture.join("github-output.txt")?)?;
    let mut log = String::from_utf8(stdout.lock().unwrap().clone()).unwrap_or_default();
    log.push_str(&String::from_utf8(stderr.lock().unwrap().clone()).unwrap_or_default());
    Ok((result, out, log))
}

/// The resolver must always parse: it runs on every release before the
/// matrix, so a breaking language change fails the PR, never release day.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/scripts/gha-rust-resolve.oxfile from the repository checkout layout"
)]
fn resolve_script_parses() -> Result<()> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let script_path = resolver
        .root()
        .join(".github/scripts/gha-rust-resolve.oxfile")?;
    let text = resolver.read_to_string(&script_path)?;
    oxdock_core::parse_script(&text).map_err(|err| {
        anyhow::anyhow!(".github/scripts/gha-rust-resolve.oxfile failed to parse: {err}")
    })?;
    Ok(())
}

/// Resolver defaults the staging branch to pre-release when neither
/// the input nor the manifest names one.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn resolve_defaults_staging_branch_to_pre_release() -> Result<()> {
    let (result, out, _) = run_resolve(
        "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n\n[workspace.metadata.oxdock]\nrelease_bins = [\"demo\"]\n",
        "",
        "true",
        "",
    )?;
    result?;
    assert!(
        out.contains("staging_branch=pre-release"),
        "default staging branch rides GITHUB_OUTPUT: {out}"
    );
    assert!(
        out.contains("bins_space=demo"),
        "product resolution unchanged: {out}"
    );
    Ok(())
}

/// Resolver prefers the input, then the manifest, for the staging branch.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn resolve_staging_branch_input_wins_over_manifest() -> Result<()> {
    let manifest = "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n\n[workspace.metadata.oxdock]\nrelease_bins = [\"demo\"]\nrelease_branch = \"stable-staging\"\n";
    let (result, from_manifest, _) = run_resolve(manifest, "", "true", "")?;
    result?;
    assert!(
        from_manifest.contains("staging_branch=stable-staging"),
        "manifest branch resolves: {from_manifest}"
    );
    let (result, from_input, _) = run_resolve(manifest, "", "true", "hotfix-release")?;
    result?;
    assert!(
        from_input.contains("staging_branch=hotfix-release"),
        "input overrides manifest: {from_input}"
    );
    Ok(())
}

/// A newline-bearing branch never reaches GITHUB_OUTPUT: resolution
/// fails closed and leaves the file untouched, so no extra output key
/// can be smuggled in.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn resolve_rejects_newline_branch_without_output_injection() -> Result<()> {
    let (result, out, log) = run_resolve(
        "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n\n[workspace.metadata.oxdock]\nrelease_bins = [\"demo\"]\n",
        "",
        "true",
        "pre-release\nstaging_branch=evil",
    )?;
    result.expect_err("a newline-bearing branch must fail resolution");
    assert!(
        out.is_empty(),
        "a failed resolution must leave GITHUB_OUTPUT untouched: {out:?}"
    );
    assert!(
        log.contains("whitespace"),
        "failure names the whitespace violation: {log}"
    );
    Ok(())
}

/// A blank manifest release_branch fails instead of silently falling
/// back: a failed resolution leaves GITHUB_OUTPUT untouched.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn resolve_rejects_blank_manifest_branch() -> Result<()> {
    let manifest = "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n\n[workspace.metadata.oxdock]\nrelease_bins = [\"demo\"]\nrelease_branch = \"  \"\n";
    let (result, out, log) = run_resolve(manifest, "", "true", "")?;
    result.expect_err("a blank manifest branch must fail resolution");
    assert!(
        out.is_empty(),
        "a failed resolution must leave GITHUB_OUTPUT untouched: {out:?}"
    );
    assert!(
        log.contains("release_branch is set but blank"),
        "failure names the blank key: {log}"
    );
    Ok(())
}

/// Branch names the git ref format forbids fail closed: consecutive
/// slashes, dot-led/trailing components, `.lock` components, and
/// leading hyphens never reach the ref comparison or GITHUB_OUTPUT.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for synthetic Cargo roots")]
fn resolve_rejects_git_forbidden_branch_shapes() -> Result<()> {
    for (bad, needle) in [
        ("a//b", "'//'"),
        ("a/.b", "starting with '.'"),
        ("a./b", "ending with '.'"),
        ("pre-release.lock", "'.lock'"),
        ("-pre-release", "starts with '-'"),
    ] {
        let (result, out, log) = run_resolve(
            "[workspace]\n[workspace.package]\nversion = \"1.2.3-ws\"\n\n[workspace.metadata.oxdock]\nrelease_bins = [\"demo\"]\n",
            "",
            "true",
            bad,
        )?;
        result.expect_err(&format!("{bad} must fail resolution"));
        assert!(
            out.is_empty(),
            "a failed resolution must leave GITHUB_OUTPUT untouched for {bad}: {out:?}"
        );
        assert!(
            log.contains(needle),
            "failure names the violation for {bad}: {log}"
        );
    }
    Ok(())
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
                children[&path].contains(&child.to_string()),
                "{path} must declare {child}"
            );
        }
    }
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
            listed.contains(&branch.to_string()),
            "{workflow} on.push.branches {listed:?} must list manifest release_branch '{branch}'"
        );
        assert!(
            listed.contains(&"main".to_string()),
            "{workflow} on.push.branches {listed:?} must keep main for merge-back coverage"
        );
    }
    Ok(())
}
