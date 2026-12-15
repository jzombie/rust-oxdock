use anyhow::{Context, Result};
use oxdock_core::ExecIo;
use oxdock_fs::{GuardedPath, PathResolver, to_forward_slashes};
use oxdock_logic_tests::recording::{Call, RecordingManager};

fn repo_root() -> Result<String> {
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

fn load_script(name: &str) -> Result<String> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    resolver
        .read_to_string(
            &resolver
                .root()
                .join(format!(".github/scripts/{name}").as_str())?,
        )
        .context("read script")
}

fn load_helpers_module() -> Result<String> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    resolver
        .read_to_string(
            &resolver
                .root()
                .join(".github/scripts/helpers/ci-helpers.oxfile")?,
        )
        .context("read helpers")
}

/// The Rust preset must always parse: the release workflow runs it
/// for every phase, so a breaking language change fails the PR that
/// makes the change, never release day.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release-preset-rust.oxfile from the repository checkout layout"
)]
fn preset_script_parses() -> Result<()> {
    let text = load_script("release-preset-rust.oxfile")?;
    oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("release-preset-rust.oxfile failed to parse: {err}"))?;
    Ok(())
}

#[cfg(feature = "markdown")]
fn parse_notes_script(text: &str) -> Result<Vec<oxdock_parser::Step>> {
    let mut engine = oxdock_core::Engine::new();
    engine.register_module(oxdock_markdown_plugin::module());
    oxdock_core::parse_script_with_modules(text, engine.module_table()).map_err(|err| {
        anyhow::anyhow!(".github/scripts/gha-release-notes.oxfile failed to parse: {err}")
    })
}

/// The pipeline-owned notes gate must always parse, for the same
/// pre-matrix reason.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(
    miri,
    ignore = "reads gha-release-notes.oxfile from the repository checkout layout"
)]
fn notes_script_parses() -> Result<()> {
    let text = load_script("gha-release-notes.oxfile")?;
    parse_notes_script(&text)?;
    Ok(())
}

struct PresetRun {
    _temp: oxdock_fs::GuardedTempDir,
    root: GuardedPath,
    out: GuardedPath,
    steps: Vec<oxdock_parser::Step>,
    io: ExecIo,
    manager: RecordingManager,
}

fn preset_harness(
    manifest: &str,
    bins_input: &str,
    binaries: &str,
    artifacts_input: &str,
    targets_input: &str,
) -> Result<PresetRun> {
    let text = load_script("release-preset-rust.oxfile")?;
    let steps = oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("release-preset-rust.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(&root.join("Cargo.toml")?, manifest.as_bytes())?;
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&root.join("helpers")?)?;
    setup.write_file(&root.join("helpers/ci-helpers.oxfile")?, helpers.as_bytes())?;
    let out = root.join("github_output")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("OXDOCK_RELEASE_PHASE", "resolve");
    io.insert_inherit_env("OXDOCK_BINS_INPUT", bins_input);
    io.insert_inherit_env("OXDOCK_BINARIES", binaries);
    io.insert_inherit_env("OXDOCK_ARTIFACTS_INPUT", artifacts_input);
    io.insert_inherit_env("OXDOCK_TARGETS_INPUT", targets_input);
    io.insert_inherit_env("STAGING_BRANCH", "");
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    io.insert_inherit_env("GITHUB_OUTPUT", out.as_path().display().to_string());
    Ok(PresetRun {
        _temp: temp,
        root,
        out,
        steps,
        io,
        manager: RecordingManager::new(),
    })
}

impl PresetRun {
    fn execute(&self) -> Result<()> {
        let fs: Box<dyn oxdock_fs::WorkspaceFs> = Box::new(PathResolver::new_guarded(
            self.root.clone(),
            self.root.clone(),
        )?);
        oxdock_core::run_steps_with_manager_with_modules(
            fs,
            &self.steps,
            self.manager.clone(),
            self.io.clone(),
            Vec::new(),
        )?;
        Ok(())
    }

    fn outputs(&self) -> Result<String> {
        let reader = PathResolver::new_guarded(self.root.clone(), self.root.clone())?;
        reader.read_to_string(&self.out).context("read outputs")
    }
}

fn manifest_with_bins(bins: &str) -> String {
    format!(
        "[workspace]\n[workspace.package]\nversion = \"9.9.9-t\"\n\n[workspace.metadata.oxdock]\nrelease_bins = [{bins}]\n"
    )
}

fn default_matrix(bins: &[&str]) -> String {
    let legs: Vec<String> = bins
        .iter()
        .flat_map(|bin| {
            [
                ("ubuntu-latest", "x86_64-unknown-linux-musl", ""),
                ("ubuntu-26.04-arm", "aarch64-unknown-linux-musl", ""),
                ("macos-latest", "aarch64-apple-darwin", ""),
                ("windows-latest", "x86_64-pc-windows-msvc", ".exe"),
                ("windows-11-arm", "aarch64-pc-windows-msvc", ".exe"),
            ]
            .iter()
            .map(|(os, target, exe)| {
                format!(
                    "{{\"name\":\"{bin}-{target}\",\"os\":\"{os}\",\"bin\":\"{bin}\",\"target\":\"{target}\",\"exe\":\"{exe}\"}}"
                )
            })
            .collect::<Vec<_>>()
        })
        .collect();
    format!("[{}]", legs.join(","))
}

fn default_assets(bins: &[&str]) -> String {
    bins.iter()
        .flat_map(|bin| {
            [
                "x86_64-unknown-linux-musl",
                "aarch64-unknown-linux-musl",
                "aarch64-apple-darwin",
                "x86_64-pc-windows-msvc",
                "aarch64-pc-windows-msvc",
            ]
            .iter()
            .map(|target| format!("{bin}-{target}.tar.gz"))
            .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The resolve phase declares the whole release: version, build
/// legs, exact expected assets, and the staging branch. Tarball is
/// the default format and all five platforms the default matrix.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_declares_version_matrix_and_assets() -> Result<()> {
    let run = preset_harness(&manifest_with_bins("\"demo\""), "", "true", "", "")?;
    run.execute()?;
    assert_eq!(
        run.outputs()?,
        format!(
            "version=9.9.9-t\nmatrix_json={}\nexpected_assets={}\nbins_space=demo\nbins_json=[\"demo\"]\nartifacts_space=tarball\nhas_tarball=true\nstaging_branch=pre-release\n",
            default_matrix(&["demo"]),
            default_assets(&["demo"]),
        ),
    );
    assert!(
        run.manager.calls().is_empty(),
        "resolve shells out for nothing on the tarball path"
    );
    Ok(())
}

/// An explicit targets input narrows the matrix and the asset list
/// together: the downstream repo declares its platforms.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_targets_input_narrows_matrix() -> Result<()> {
    let run = preset_harness(
        &manifest_with_bins("\"demo\""),
        "",
        "true",
        "",
        "aarch64-apple-darwin",
    )?;
    run.execute()?;
    assert_eq!(
        run.outputs()?,
        "version=9.9.9-t\nmatrix_json=[{\"name\":\"demo-aarch64-apple-darwin\",\"os\":\"macos-latest\",\"bin\":\"demo\",\"target\":\"aarch64-apple-darwin\",\"exe\":\"\"}]\nexpected_assets=demo-aarch64-apple-darwin.tar.gz\nbins_space=demo\nbins_json=[\"demo\"]\nartifacts_space=tarball\nhas_tarball=true\nstaging_branch=pre-release\n",
    );
    Ok(())
}

/// The manifest release_targets list resolves when no input wins.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_targets_reads_manifest_list() -> Result<()> {
    let manifest = "[workspace]\n[workspace.package]\nversion = \"9.9.9-t\"\n\n[workspace.metadata.oxdock]\nrelease_bins = [\"demo\"]\nrelease_targets = [\"x86_64-unknown-linux-musl\"]\n";
    let run = preset_harness(manifest, "", "true", "", "")?;
    run.execute()?;
    assert_eq!(
        run.outputs()?,
        "version=9.9.9-t\nmatrix_json=[{\"name\":\"demo-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\",\"bin\":\"demo\",\"target\":\"x86_64-unknown-linux-musl\",\"exe\":\"\"}]\nexpected_assets=demo-x86_64-unknown-linux-musl.tar.gz\nbins_space=demo\nbins_json=[\"demo\"]\nartifacts_space=tarball\nhas_tarball=true\nstaging_branch=pre-release\n",
    );
    Ok(())
}

/// The manifest list carries triple@os specs too: downstream repos
/// declare non-default archs in one manifest entry.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_manifest_custom_target() -> Result<()> {
    let manifest = "[workspace]\n[workspace.package]\nversion = \"9.9.9-t\"\n\n[workspace.metadata.oxdock]\nrelease_bins = [\"demo\"]\nrelease_targets = [\"x86_64-apple-darwin@macos-13\"]\n";
    let run = preset_harness(manifest, "", "true", "", "")?;
    run.execute()?;
    assert_eq!(
        run.outputs()?,
        "version=9.9.9-t\nmatrix_json=[{\"name\":\"demo-x86_64-apple-darwin\",\"os\":\"macos-13\",\"bin\":\"demo\",\"target\":\"x86_64-apple-darwin\",\"exe\":\"\"}]\nexpected_assets=demo-x86_64-apple-darwin.tar.gz\nbins_space=demo\nbins_json=[\"demo\"]\nartifacts_space=tarball\nhas_tarball=true\nstaging_branch=pre-release\n",
    );
    Ok(())
}

/// Unknown targets fail before any output lands, naming the
/// triple@os form instead of fanning out a runnerless matrix.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_unknown_target_fails_closed() -> Result<()> {
    let run = preset_harness(
        &manifest_with_bins("\"demo\""),
        "",
        "true",
        "",
        "wasm32-unknown-unknown",
    )?;
    let err = run
        .execute()
        .expect_err("unknown target must fail resolution");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("EXIT requested with code 1"),
        "unknown target exits the resolver: {rendered}"
    );
    let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    assert!(
        reader.read_to_string(&run.out).is_err(),
        "failed resolution writes no outputs file"
    );
    Ok(())
}

/// A custom triple names its runner inline: Rust releases are not
/// capped at the default five archs.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_custom_target_names_its_runner() -> Result<()> {
    let run = preset_harness(
        &manifest_with_bins("\"demo\""),
        "",
        "true",
        "",
        "x86_64-apple-darwin@macos-13",
    )?;
    run.execute()?;
    assert_eq!(
        run.outputs()?,
        "version=9.9.9-t\nmatrix_json=[{\"name\":\"demo-x86_64-apple-darwin\",\"os\":\"macos-13\",\"bin\":\"demo\",\"target\":\"x86_64-apple-darwin\",\"exe\":\"\"}]\nexpected_assets=demo-x86_64-apple-darwin.tar.gz\nbins_space=demo\nbins_json=[\"demo\"]\nartifacts_space=tarball\nhas_tarball=true\nstaging_branch=pre-release\n",
    );
    Ok(())
}

/// Malformed specs fail closed: empty halves and extra @ signs name
/// the triple or triple@os shape instead of guessing.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_malformed_target_fails_closed() -> Result<()> {
    for bad in ["demo@", "@macos-13", "a@b@c"] {
        let run = preset_harness(&manifest_with_bins("\"demo\""), "", "true", "", bad)?;
        let err = run.execute().expect_err("malformed spec must fail");
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("EXIT requested with code 1"),
            "malformed spec {bad} exits the resolver: {rendered}"
        );
        let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
        assert!(
            reader.read_to_string(&run.out).is_err(),
            "failed resolution writes no outputs file"
        );
    }
    Ok(())
}

/// Empty products with binaries on fail before any output lands: no
/// partial outputs file for downstream jobs to consume.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_empty_with_binaries_fails_closed() -> Result<()> {
    let run = preset_harness(
        "[package]\nname = \"solo\"\nversion = \"0.1.0\"\n",
        "",
        "true",
        "",
        "",
    )?;
    let err = run
        .execute()
        .expect_err("empty products must fail resolution");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("EXIT requested with code 1"),
        "empty products exit the resolver: {rendered}"
    );
    let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    assert!(
        reader.read_to_string(&run.out).is_err(),
        "failed resolution writes no outputs file"
    );
    Ok(())
}

/// Empty products with binaries off resolve to an empty matrix: the
/// release ships notes only.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_empty_without_binaries_resolves_empty() -> Result<()> {
    let run = preset_harness(
        "[package]\nname = \"solo\"\nversion = \"0.1.0\"\n",
        "",
        "false",
        "",
        "",
    )?;
    run.execute()?;
    assert_eq!(
        run.outputs()?,
        "version=0.1.0\nmatrix_json=[]\nexpected_assets=\nbins_space=\nbins_json=[]\nartifacts_space=tarball\nhas_tarball=false\nstaging_branch=pre-release\n",
    );
    Ok(())
}

/// Raw with a multi-binary product fails at resolve, before the
/// matrix burns any time: raw names one file per binary.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_raw_multi_bin_fails_before_matrix() -> Result<()> {
    let run = preset_harness(&manifest_with_bins("\"demo\""), "", "true", "raw", "")?;
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"demo\", \"kind\": [\"bin\"]}, {\"name\": \"demo-child\", \"kind\": [\"bin\"]}]}]}",
    );
    let err = run
        .execute()
        .expect_err("raw multi-bin must fail resolution");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("EXIT requested with code 1"),
        "raw multi-bin exits the resolver: {rendered}"
    );
    let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    assert!(
        reader.read_to_string(&run.out).is_err(),
        "failed resolution writes no outputs file"
    );
    Ok(())
}

/// A whitespace-only artifacts input counts as unset: the manifest
/// still wins instead of resolving an empty format list.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_whitespace_artifacts_falls_through() -> Result<()> {
    let manifest = "[workspace]\n[workspace.package]\nversion = \"9.9.9-t\"\n\n[workspace.metadata.oxdock]\nrelease_bins = [\"demo\"]\nrelease_artifacts = [\"raw\"]\n";
    let run = preset_harness(manifest, "", "true", "   ", "")?;
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"demo\", \"kind\": [\"bin\"]}]}]}",
    );
    run.execute()?;
    let out = run.outputs()?;
    assert!(
        out.contains("artifacts_space=raw\n"),
        "manifest raw wins over blank input: {out}"
    );
    assert!(
        out.contains("expected_assets=demo-x86_64-unknown-linux-musl "),
        "raw assets resolve: {out}"
    );
    Ok(())
}

/// An explicitly empty manifest release_artifacts list fails closed
/// when binaries are on instead of shipping a zero-binary release.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_empty_manifest_artifacts_fails_closed() -> Result<()> {
    let manifest = "[workspace]\n[workspace.package]\nversion = \"9.9.9-t\"\n\n[workspace.metadata.oxdock]\nrelease_bins = [\"demo\"]\nrelease_artifacts = []\n";
    let run = preset_harness(manifest, "", "true", "", "")?;
    let err = run.execute().expect_err("empty manifest formats must fail");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("EXIT requested with code 1"),
        "empty formats exit the resolver: {rendered}"
    );
    let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    assert!(
        reader.read_to_string(&run.out).is_err(),
        "failed resolution writes no outputs file"
    );
    Ok(())
}

/// The build phase compiles one leg and writes target-qualified
/// release files into OXDOCK_ARTIFACT_OUT. Toolchain installs and
/// the cargo build are recorded, never spawned; staging and packing
/// hit the real fixture tree.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_build_packs_one_leg_into_artifact_out() -> Result<()> {
    let text = load_script("release-preset-rust.oxfile")?;
    let steps = oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("release-preset-rust.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("Cargo.toml")?,
        manifest_with_bins("\"demo\"").as_bytes(),
    )?;
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&root.join("helpers")?)?;
    setup.write_file(&root.join("helpers/ci-helpers.oxfile")?, helpers.as_bytes())?;
    let target = "x86_64-unknown-linux-musl";
    let bin_path = root.join(&format!("target/{target}/release/demo"))?;
    setup.create_dir_all(&bin_path.parent().context("parent")?)?;
    setup.write_file(&bin_path, b"bin-a")?;
    let out = root.join("target/artifacts")?;
    let manager = RecordingManager::new();
    manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"demo\", \"kind\": [\"bin\"]}]}]}",
    );
    let mut io = ExecIo::new();
    io.insert_inherit_env("OXDOCK_RELEASE_PHASE", "build");
    io.insert_inherit_env(
        "OXDOCK_MATRIX_JSON",
        "{\"name\":\"demo-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\",\"bin\":\"demo\",\"target\":\"x86_64-unknown-linux-musl\",\"exe\":\"\"}",
    );
    io.insert_inherit_env("OXDOCK_ARTIFACT_OUT", out.as_path().display().to_string());
    io.insert_inherit_env("OXDOCK_ARTIFACTS", "tarball");
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager.clone(), io, Vec::new())?;
    let reader = PathResolver::new_guarded(root.clone(), root.clone())?;
    let packed =
        reader.read_file(&root.join("target/artifacts/demo-x86_64-unknown-linux-musl.tar.gz")?)?;
    assert!(!packed.is_empty(), "the leg tarball is packed");
    let binding = manager.calls();
    let shells: Vec<&str> = binding
        .iter()
        .filter_map(|call| match call {
            Call::Shell(script) => Some(script.as_str()),
            Call::Argv(_) => None,
        })
        .collect();
    assert!(
        shells.iter().any(|s| s.contains("rustup target add")),
        "the leg installs its target: {shells:?}"
    );
    assert!(
        shells.iter().any(|s| s.contains("cargo build --release")),
        "the leg compiles: {shells:?}"
    );
    Ok(())
}

/// The build phase starts on a fresh checkout: target/ is created
/// by the script, never assumed, and no RUN redirects into it (a
/// real shell evaluates redirections before spawning, so
/// `>target/build.log` would abort every macOS and Windows leg
/// before cargo runs). A Darwin leg with no binaries on disk runs
/// every RUN mocked and fails only at the stage copy, naming the
/// missing binary.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_build_runs_on_fresh_checkout() -> Result<()> {
    let text = load_script("release-preset-rust.oxfile")?;
    let build_at: usize = text.find("IF $phase == \"build\"").context("build phase")?;
    let after = &text[build_at..];
    let mkdir_at: usize = after.find("MKDIR target").context("MKDIR target")?;
    let run_at: usize = after.find("RUN '").context("first RUN")?;
    assert!(
        mkdir_at < run_at,
        "MKDIR target precedes every RUN in the build phase"
    );
    assert!(
        !after.contains(">target/"),
        "no build RUN redirects into target/: fresh checkouts have no such directory"
    );
    let steps = oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("release-preset-rust.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("Cargo.toml")?,
        manifest_with_bins("\"demo\"").as_bytes(),
    )?;
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&root.join("helpers")?)?;
    setup.write_file(&root.join("helpers/ci-helpers.oxfile")?, helpers.as_bytes())?;
    let manager = RecordingManager::new();
    manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"demo\", \"kind\": [\"bin\"]}]}]}",
    );
    let mut io = ExecIo::new();
    io.insert_inherit_env("OXDOCK_RELEASE_PHASE", "build");
    io.insert_inherit_env(
        "OXDOCK_MATRIX_JSON",
        "{\"name\":\"demo-aarch64-apple-darwin\",\"os\":\"macos-latest\",\"bin\":\"demo\",\"target\":\"aarch64-apple-darwin\",\"exe\":\"\"}",
    );
    io.insert_inherit_env(
        "OXDOCK_ARTIFACT_OUT",
        root.join("target/artifacts")?
            .as_path()
            .display()
            .to_string(),
    );
    io.insert_inherit_env("OXDOCK_ARTIFACTS", "tarball");
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let err = oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager, io, Vec::new())
        .map(|_| ())
        .expect_err("missing binary must fail the stage");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("demo"),
        "the stage names the missing binary, not a missing directory: {rendered}"
    );
    Ok(())
}

/// Raw artifacts name the binary, not the package: a product whose
/// package and binary names differ ships the binary name.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_build_raw_names_binary_not_package() -> Result<()> {
    let text = load_script("release-preset-rust.oxfile")?;
    let steps = oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("release-preset-rust.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("Cargo.toml")?,
        manifest_with_bins("\"demo-pkg\"").as_bytes(),
    )?;
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&root.join("helpers")?)?;
    setup.write_file(&root.join("helpers/ci-helpers.oxfile")?, helpers.as_bytes())?;
    let target = "x86_64-unknown-linux-musl";
    let bin_path = root.join(&format!("target/{target}/release/demo-bin"))?;
    setup.create_dir_all(&bin_path.parent().context("parent")?)?;
    setup.write_file(&bin_path, b"bin-a")?;
    let manager = RecordingManager::new();
    manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo-pkg\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"demo-bin\", \"kind\": [\"bin\"]}]}]}",
    );
    let mut io = ExecIo::new();
    io.insert_inherit_env("OXDOCK_RELEASE_PHASE", "build");
    io.insert_inherit_env(
        "OXDOCK_MATRIX_JSON",
        "{\"name\":\"demo-pkg-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\",\"bin\":\"demo-pkg\",\"target\":\"x86_64-unknown-linux-musl\",\"exe\":\"\"}",
    );
    io.insert_inherit_env(
        "OXDOCK_ARTIFACT_OUT",
        root.join("target/artifacts")?
            .as_path()
            .display()
            .to_string(),
    );
    io.insert_inherit_env("OXDOCK_ARTIFACTS", "raw");
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager, io, Vec::new())?;
    let reader = PathResolver::new_guarded(root.clone(), root.clone())?;
    let raw =
        reader.read_file(&root.join("target/artifacts/demo-bin-x86_64-unknown-linux-musl")?)?;
    assert_eq!(raw, b"bin-a");
    Ok(())
}

/// The publish phase dry-runs exactly one registry probe and stops:
/// no tag, no push, no release creation (the pipeline owns those).
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_publish_dry_run_probes_only() -> Result<()> {
    let text = load_script("release-preset-rust.oxfile")?;
    let steps = oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("release-preset-rust.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("Cargo.toml")?,
        manifest_with_bins("\"demo\"").as_bytes(),
    )?;
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&root.join("helpers")?)?;
    setup.write_file(&root.join("helpers/ci-helpers.oxfile")?, helpers.as_bytes())?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("OXDOCK_RELEASE_PHASE", "publish");
    io.insert_inherit_env("RELEASE_DRY_RUN", "true");
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager.clone(), io, Vec::new())?;
    assert_eq!(
        manager.calls(),
        vec![
            Call::Shell(
                "rustup show active-toolchain >/dev/null 2>&1 || rustup toolchain install stable --profile minimal"
                    .to_string()
            ),
            Call::Argv(vec![
                "cargo".to_string(),
                "publish".to_string(),
                "--workspace".to_string(),
                "--dry-run".to_string(),
            ]),
        ],
        "toolchain guard then exactly one dry-run publish"
    );
    Ok(())
}

/// A failed publish round converges: the first round answers
/// failure, the probe rechecks the registry, and the second round
/// lands the missing crate. The tag gate and release creation stay
/// pipeline-owned, so publish stops at convergence.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_publish_retries_failed_round_then_converges() -> Result<()> {
    let text = load_script("release-preset-rust.oxfile")?;
    let steps = oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("release-preset-rust.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("Cargo.toml")?,
        manifest_with_bins("\"demo\"").as_bytes(),
    )?;
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&root.join("helpers")?)?;
    setup.write_file(&root.join("helpers/ci-helpers.oxfile")?, helpers.as_bytes())?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("OXDOCK_RELEASE_PHASE", "publish");
    io.insert_inherit_env("RELEASE_DRY_RUN", "false");
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let manager = RecordingManager::new();
    manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo-a\", \"version\": \"9.9.9-t\"}, {\"name\": \"demo-b\", \"version\": \"9.9.9-t\"}]}",
    );
    manager.respond("cargo info \"demo-a@9.9.9-t\"", "");
    manager.respond("cargo info \"demo-b@9.9.9-t\"", "OXDOCK_PUBLISH_MISSING");
    manager.respond_once("cargo publish --workspace", "OXDOCK_PUBLISH_ROUND_FAILED");
    manager.respond("cargo publish --workspace", "");
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager.clone(), io, Vec::new())?;
    let binding = manager.calls();
    let shells: Vec<&str> = binding
        .iter()
        .filter_map(|call| match call {
            Call::Shell(script) => Some(script.as_str()),
            Call::Argv(_) => None,
        })
        .collect();
    let publishes: Vec<&&str> = shells
        .iter()
        .filter(|s| s.contains("cargo publish --workspace "))
        .collect();
    assert_eq!(publishes.len(), 2, "failed round retries once: {shells:?}");
    assert!(
        !shells.iter().any(|s| s.contains("gh release")),
        "publish never tags or releases: {shells:?}"
    );
    Ok(())
}

/// Strict dry-run polarity: anything but "true" or "false" fails
/// instead of guessing a publish polarity.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_publish_rejects_bare_dry_run() -> Result<()> {
    let text = load_script("release-preset-rust.oxfile")?;
    let steps = oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("release-preset-rust.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("Cargo.toml")?,
        manifest_with_bins("\"demo\"").as_bytes(),
    )?;
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&root.join("helpers")?)?;
    setup.write_file(&root.join("helpers/ci-helpers.oxfile")?, helpers.as_bytes())?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("OXDOCK_RELEASE_PHASE", "publish");
    io.insert_inherit_env("RELEASE_DRY_RUN", "");
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let err = oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager, io, Vec::new())
        .map(|_| ())
        .expect_err("bare dry-run must fail the publish");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("EXIT requested with code 1"),
        "bare dry-run exits the publish: {rendered}"
    );
    Ok(())
}

/// Unknown phases fail naming the three entrypoints instead of
/// silently running nothing.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_unknown_phase_fails_closed() -> Result<()> {
    let text = load_script("release-preset-rust.oxfile")?;
    let steps = oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("release-preset-rust.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("Cargo.toml")?,
        manifest_with_bins("\"demo\"").as_bytes(),
    )?;
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&root.join("helpers")?)?;
    setup.write_file(&root.join("helpers/ci-helpers.oxfile")?, helpers.as_bytes())?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("OXDOCK_RELEASE_PHASE", "package");
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let err = oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager, io, Vec::new())
        .map(|_| ())
        .expect_err("unknown phase must fail");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("EXIT requested with code 1"),
        "unknown phase exits: {rendered}"
    );
    Ok(())
}

const NOTES_VERSION: &str = "9.9.9-t";

fn notes_changelog() -> String {
    "# Changelog\n\n## [9.9.9-t] - 2026-12-15\n\n### Added\n\n- Thing.\n".to_string()
}

/// The resolve contract must always parse: the pipeline runs it
/// after every resolve phase, so a breaking language change fails
/// the PR that makes the change, never release day.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads gha-release-contract.oxfile from the repository checkout layout"
)]
fn contract_script_parses() -> Result<()> {
    let text = load_script("gha-release-contract.oxfile")?;
    oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("gha-release-contract.oxfile failed to parse: {err}"))?;
    Ok(())
}

struct ContractRun {
    _temp: oxdock_fs::GuardedTempDir,
    root: GuardedPath,
    out: GuardedPath,
    steps: Vec<oxdock_parser::Step>,
    io: ExecIo,
}

fn contract_harness(
    version: &str,
    matrix_json: &str,
    expected_assets: &str,
    resolve_branch: &str,
    inputs_branch: &str,
) -> Result<ContractRun> {
    let text = load_script("gha-release-contract.oxfile")?;
    let steps = oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("gha-release-contract.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&root.join("helpers")?)?;
    setup.write_file(&root.join("helpers/ci-helpers.oxfile")?, helpers.as_bytes())?;
    let out = root.join("github_output")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("RESOLVE_VERSION", version);
    io.insert_inherit_env("RESOLVE_MATRIX_JSON", matrix_json);
    io.insert_inherit_env("RESOLVE_EXPECTED_ASSETS", expected_assets);
    io.insert_inherit_env("RESOLVE_STAGING_BRANCH", resolve_branch);
    io.insert_inherit_env("INPUTS_STAGING_BRANCH", inputs_branch);
    io.insert_inherit_env("GITHUB_OUTPUT", out.as_path().display().to_string());
    Ok(ContractRun {
        _temp: temp,
        root,
        out,
        steps,
        io,
    })
}

impl ContractRun {
    fn execute(&self) -> Result<()> {
        oxdock_core::run_steps_with_context_result_with_io(
            &self.root,
            &self.root,
            &self.steps,
            self.io.clone(),
        )?;
        Ok(())
    }

    fn outputs(&self) -> Result<String> {
        let reader = PathResolver::new_guarded(self.root.clone(), self.root.clone())?;
        reader.read_to_string(&self.out).context("read outputs")
    }
}

const CONTRACT_MATRIX: &str =
    "[{\"name\":\"demo-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\"}]";

/// A well-formed resolve passes through with has_artifacts true and
/// the input staging branch winning over the resolve output.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_accepts_well_formed_resolve() -> Result<()> {
    let run = contract_harness(
        "9.9.9-t",
        CONTRACT_MATRIX,
        "demo-x86_64-unknown-linux-musl.tar.gz",
        "manifest-branch",
        "hotfix",
    )?;
    run.execute()?;
    assert_eq!(
        run.outputs()?,
        format!(
            "version=9.9.9-t\nmatrix_json={CONTRACT_MATRIX}\nexpected_assets=demo-x86_64-unknown-linux-musl.tar.gz\nstaging_branch=hotfix\nhas_artifacts=true\n",
        ),
    );
    Ok(())
}

/// An empty matrix resolves notes-only: no assets required, flag false.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_accepts_empty_matrix_notes_only() -> Result<()> {
    let run = contract_harness("9.9.9-t", "[]", "", "", "")?;
    run.execute()?;
    assert_eq!(
        run.outputs()?,
        "version=9.9.9-t\nmatrix_json=[]\nexpected_assets=\nstaging_branch=pre-release\nhas_artifacts=false\n",
    );
    Ok(())
}

/// Leading v, blanks, and whitespace fail the version gate before
/// the tag prefix doubles them.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_rejects_bad_versions() -> Result<()> {
    for bad in ["v9.9.9-t", "", "  ", "9.9", "nine"] {
        let run = contract_harness(bad, CONTRACT_MATRIX, "a.tar.gz", "", "")?;
        let err = run.execute().expect_err("bad version must fail");
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("EXIT requested with code 1"),
            "bad version {bad:?} exits the contract: {rendered}"
        );
    }
    Ok(())
}

/// Malformed matrices fail: non-list JSON, legs without runners,
/// non-slug names, and duplicate names.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_rejects_malformed_matrix() -> Result<()> {
    for bad in [
        "{}",
        "",
        "[{\"name\":\"a\"}]",
        "[{\"name\":\"a b\",\"os\":\"ubuntu-latest\"}]",
        "[{\"name\":\"a\",\"os\":\"ubuntu-latest\"},{\"name\":\"a\",\"os\":\"macos-latest\"}]",
    ] {
        let run = contract_harness("9.9.9-t", bad, "a", "", "")?;
        let err = run.execute().expect_err("bad matrix must fail");
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("EXIT requested with code 1")
                || rendered.contains("expected ")
                || rendered.contains("parse error")
                || rendered.contains("failed"),
            "bad matrix {bad:?} fails closed with no outputs: {rendered}"
        );
        let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
        assert!(
            reader.read_to_string(&run.out).is_err(),
            "failed contract writes no outputs file"
        );
    }
    Ok(())
}

/// Asset lists must match the matrix: legs need assets, notes-only
/// needs none, and names stay bare filenames.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_rejects_asset_mismatches() -> Result<()> {
    for (matrix, assets) in [
        (CONTRACT_MATRIX, ""),
        ("[]", "a.tar.gz"),
        (CONTRACT_MATRIX, "sub/dir.tar.gz"),
        (CONTRACT_MATRIX, "../evil.tar.gz"),
        (CONTRACT_MATRIX, "a*.tar.gz"),
        (CONTRACT_MATRIX, "back\\slash.tar.gz"),
    ] {
        let run = contract_harness("9.9.9-t", matrix, assets, "", "")?;
        let err = run.execute().expect_err("asset mismatch must fail");
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("EXIT requested with code 1"),
            "asset mismatch {assets:?} exits the contract: {rendered}"
        );
        let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
        assert!(
            reader.read_to_string(&run.out).is_err(),
            "failed contract writes no outputs file"
        );
    }
    Ok(())
}

/// The notes gate writes the resolved section and nothing else: the
/// confirmation matches, the heading carries a real date.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_gate_writes_the_resolved_section() -> Result<()> {
    let text = load_script("gha-release-notes.oxfile")?;
    let steps = parse_notes_script(&text)?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(&root.join("CHANGELOG.md")?, notes_changelog().as_bytes())?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("RELEASE_CONFIRM", NOTES_VERSION);
    io.insert_inherit_env("RELEASE_VERSION", NOTES_VERSION);
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let modules = vec![oxdock_markdown_plugin::module_with::<RecordingManager>()];
    oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager.clone(), io, modules)?;
    assert!(manager.calls().is_empty(), "the gate spawns no processes");
    let reader = PathResolver::new_guarded(root.clone(), root.clone())?;
    let notes = reader.read_to_string(&root.join("target/release-notes.md")?)?;
    assert!(notes.contains("Thing."), "notes carry the section: {notes}");
    Ok(())
}

/// A mistyped confirmation fails before any file lands.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_gate_rejects_confirmation_mismatch() -> Result<()> {
    let text = load_script("gha-release-notes.oxfile")?;
    let steps = parse_notes_script(&text)?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(&root.join("CHANGELOG.md")?, notes_changelog().as_bytes())?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("RELEASE_CONFIRM", "0.0.0-nope");
    io.insert_inherit_env("RELEASE_VERSION", NOTES_VERSION);
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let modules = vec![oxdock_markdown_plugin::module_with::<RecordingManager>()];
    let err = oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager, io, modules)
        .map(|_| ())
        .expect_err("mismatched confirmation must fail");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("ASSERT_EQ mismatch"),
        "mismatch exits the gate: {rendered}"
    );
    let reader = PathResolver::new_guarded(root.clone(), root.clone())?;
    assert!(
        reader
            .read_to_string(&root.join("target/release-notes.md")?)
            .is_err(),
        "failed gate writes no notes file"
    );
    Ok(())
}

/// An undated (TBD) shipping heading fails the date gate.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_gate_rejects_undated_heading() -> Result<()> {
    let text = load_script("gha-release-notes.oxfile")?;
    let steps = parse_notes_script(&text)?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("CHANGELOG.md")?,
        "# Changelog\n\n## [9.9.9-t] - TBD\n\n### Added\n\n- Thing.\n".as_bytes(),
    )?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("RELEASE_CONFIRM", NOTES_VERSION);
    io.insert_inherit_env("RELEASE_VERSION", NOTES_VERSION);
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let modules = vec![oxdock_markdown_plugin::module_with::<RecordingManager>()];
    let err = oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager, io, modules)
        .map(|_| ())
        .expect_err("TBD heading must fail the gate");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("EXIT requested with code 1"),
        "TBD exits the gate: {rendered}"
    );
    Ok(())
}

/// Impossible calendar dates fail: month 13, February 30, and
/// April 31 never ship.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_gate_rejects_impossible_dates() -> Result<()> {
    for bad in ["2026-13-01", "2026-02-30", "2026-04-31"] {
        let text = load_script("gha-release-notes.oxfile")?;
        let steps = parse_notes_script(&text)?;
        let temp = GuardedPath::tempdir().context("tempdir")?;
        let root = temp.as_guarded_path().clone();
        let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
        setup.write_file(
            &root.join("CHANGELOG.md")?,
            format!("# Changelog\n\n## [9.9.9-t] - {bad}\n\n### Added\n\n- Thing.\n").as_bytes(),
        )?;
        let mut io = ExecIo::new();
        io.insert_inherit_env("RELEASE_CONFIRM", NOTES_VERSION);
        io.insert_inherit_env("RELEASE_VERSION", NOTES_VERSION);
        io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
        let manager = RecordingManager::new();
        let fs: Box<dyn oxdock_fs::WorkspaceFs> =
            Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
        let modules = vec![oxdock_markdown_plugin::module_with::<RecordingManager>()];
        let err =
            oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager, io, modules)
                .map(|_| ())
                .expect_err("impossible date must fail the gate");
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("EXIT requested with code 1"),
            "impossible date {bad} exits the gate: {rendered}"
        );
    }
    Ok(())
}
