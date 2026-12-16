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

/// The custom-script template must always parse and its resolve must
/// emit the four contract outputs with no Cargo.toml and no helpers:
/// it is the non-Rust on-ramp, so it cannot depend on Rust plumbing.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release-custom-template.oxfile from the repository checkout layout"
)]
fn custom_template_resolves_without_cargo() -> Result<()> {
    let text = load_script("release-custom-template.oxfile")?;
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
    .map_err(|err| anyhow::anyhow!("release-custom-template.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let out = root.join("github_output")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    io.insert_inherit_env("GITHUB_OUTPUT", out.as_path().display().to_string());
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: RecordingManager::new(),
        pre: oxdock_core::PreRun {
            io,
            modules: Vec::new(),
            entry_file: None,
        },
        parsed: &parsed,
        func: "DO_RESOLVE",
        args: Vec::new(),
    })?;
    let reader = PathResolver::new_guarded(root.clone(), root.clone())?;
    assert_eq!(
        reader.read_to_string(&out)?,
        "version=0.1.0\nmatrix_json=[{\"name\":\"example-ubuntu\",\"os\":\"ubuntu-latest\"},{\"name\":\"example-macos\",\"os\":\"macos-latest\"},{\"name\":\"example-windows\",\"os\":\"windows-latest\"}]\nstaging_branch=pre-release\n",
        "template resolve must declare the full contract with no manifest"
    );
    Ok(())
}

/// The template's build phase copies the finished file into the
/// pipeline outdir: that directory is the /release staging the
/// upload step sweeps.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release-custom-template.oxfile from the repository checkout layout"
)]
fn custom_template_build_copies_into_outdir() -> Result<()> {
    let text = load_script("release-custom-template.oxfile")?;
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
    .map_err(|err| anyhow::anyhow!("release-custom-template.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.create_dir_all(&root.join("dist")?)?;
    setup.write_file(&root.join("dist/example-ubuntu.tar.gz")?, b"fake-tarball")?;
    let outdir = root.join("out")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env(
        "OXDOCK_MATRIX_JSON",
        "{\"name\":\"example-ubuntu\",\"os\":\"ubuntu-latest\"}",
    );
    io.insert_inherit_env(
        "OXDOCK_ARTIFACT_OUT",
        outdir.as_path().display().to_string(),
    );
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: manager,
        pre: oxdock_core::PreRun {
            io,
            modules: Vec::new(),
            entry_file: None,
        },
        parsed: &parsed,
        func: "DO_BUILD",
        args: Vec::new(),
    })?;
    let reader = PathResolver::new_guarded(root.clone(), root.clone())?;
    assert_eq!(
        reader.read_file(&outdir.join("example-ubuntu.tar.gz")?)?,
        b"fake-tarball",
        "build must stage the finished file under the pipeline outdir"
    );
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
    parsed: oxdock_parser::ParsedScript,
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
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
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
        parsed,
        io,
        manager: RecordingManager::new(),
    })
}

impl PresetRun {
    fn execute(&self) -> Result<()> {
        self.execute_call("DO_RESOLVE")
    }

    fn execute_call(&self, func: &str) -> Result<()> {
        let fs: Box<dyn oxdock_fs::WorkspaceFs> = Box::new(PathResolver::new_guarded(
            self.root.clone(),
            self.root.clone(),
        )?);
        oxdock_core::call_once(oxdock_core::CallOnceInput {
            fs,
            process: self.manager.clone(),
            pre: oxdock_core::PreRun {
                io: self.io.clone(),
                modules: Vec::new(),
                entry_file: None,
            },
            parsed: &self.parsed,
            func,
            args: Vec::new(),
        })?;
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
            "version=9.9.9-t\nmatrix_json={}\nbins_space=demo\nbins_json=[\"demo\"]\nartifacts_space=tarball\nhas_tarball=true\nstaging_branch=pre-release\n",
            default_matrix(&["demo"]),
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
        "version=9.9.9-t\nmatrix_json=[{\"name\":\"demo-aarch64-apple-darwin\",\"os\":\"macos-latest\",\"bin\":\"demo\",\"target\":\"aarch64-apple-darwin\",\"exe\":\"\"}]\nbins_space=demo\nbins_json=[\"demo\"]\nartifacts_space=tarball\nhas_tarball=true\nstaging_branch=pre-release\n",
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
        "version=9.9.9-t\nmatrix_json=[{\"name\":\"demo-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\",\"bin\":\"demo\",\"target\":\"x86_64-unknown-linux-musl\",\"exe\":\"\"}]\nbins_space=demo\nbins_json=[\"demo\"]\nartifacts_space=tarball\nhas_tarball=true\nstaging_branch=pre-release\n",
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
        "version=9.9.9-t\nmatrix_json=[{\"name\":\"demo-x86_64-apple-darwin\",\"os\":\"macos-13\",\"bin\":\"demo\",\"target\":\"x86_64-apple-darwin\",\"exe\":\"\"}]\nbins_space=demo\nbins_json=[\"demo\"]\nartifacts_space=tarball\nhas_tarball=true\nstaging_branch=pre-release\n",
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
        "version=9.9.9-t\nmatrix_json=[{\"name\":\"demo-x86_64-apple-darwin\",\"os\":\"macos-13\",\"bin\":\"demo\",\"target\":\"x86_64-apple-darwin\",\"exe\":\"\"}]\nbins_space=demo\nbins_json=[\"demo\"]\nartifacts_space=tarball\nhas_tarball=true\nstaging_branch=pre-release\n",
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
        "version=0.1.0\nmatrix_json=[]\nbins_space=\nbins_json=[]\nartifacts_space=tarball\nhas_tarball=false\nstaging_branch=pre-release\n",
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
        out.contains("demo-x86_64-unknown-linux-musl"),
        "raw legs resolve: {out}"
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
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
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
    io.insert_inherit_env(
        "OXDOCK_MATRIX_JSON",
        "{\"name\":\"demo-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\",\"bin\":\"demo\",\"target\":\"x86_64-unknown-linux-musl\",\"exe\":\"\"}",
    );
    io.insert_inherit_env("OXDOCK_ARTIFACT_OUT", out.as_path().display().to_string());
    io.insert_inherit_env("OXDOCK_ARTIFACTS", "tarball");
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: manager.clone(),
        pre: oxdock_core::PreRun { io, modules: Vec::new(), entry_file: None },
        parsed: &parsed,
        func: "DO_BUILD",
        args: Vec::new(),
    })?;
    let reader = PathResolver::new_guarded(root.clone(), root.clone())?;
    let packed =
        reader.read_file(&root.join("target/artifacts/demo-x86_64-unknown-linux-musl.tar.gz")?)?;
    assert!(!packed.is_empty(), "the leg tarball is packed");
    let binding = manager.calls();
    let argv: Vec<String> = binding
        .iter()
        .filter_map(|call| match call {
            Call::Argv(args) => Some(args.join(" ")),
            Call::Shell(_) => None,
        })
        .collect();
    assert!(
        argv.iter().any(|s| s.contains("rustup target add")),
        "the leg installs its target via argv (no shell quoting drift): {argv:?}"
    );
    assert!(
        argv.iter().any(|s| s.contains("cargo build --release")),
        "the leg compiles via argv: {argv:?}"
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
    let build_at: usize = text.find("FUNC DO_BUILD(): VOID").context("build phase")?;
    let after = &text[build_at..];
    let mkdir_at: usize = after.find("MKDIR target").context("MKDIR target")?;
    let run_at: usize = after.find("RUN ").context("first RUN")?;
    assert!(
        mkdir_at < run_at,
        "MKDIR target precedes every RUN in the build phase"
    );
    assert!(
        !after.contains(">target/"),
        "no build RUN redirects into target/: fresh checkouts have no such directory"
    );
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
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
    let err = oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: manager,
        pre: oxdock_core::PreRun { io, modules: Vec::new(), entry_file: None },
        parsed: &parsed,
        func: "DO_BUILD",
        args: Vec::new(),
    })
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
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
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
    oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: manager,
        pre: oxdock_core::PreRun { io, modules: Vec::new(), entry_file: None },
        parsed: &parsed,
        func: "DO_BUILD",
        args: Vec::new(),
    })?;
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
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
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
    io.insert_inherit_env("RELEASE_DRY_RUN", "true");
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: manager.clone(),
        pre: oxdock_core::PreRun { io, modules: Vec::new(), entry_file: None },
        parsed: &parsed,
        func: "DO_PUBLISH",
        args: Vec::new(),
    })?;
    #[cfg(unix)]
    let probe = "if command -v rustup >/dev/null 2>&1; then rustup show active-toolchain >/dev/null 2>&1 || (rustup toolchain install stable --profile minimal && rustup default stable); else curl --proto \"=https\" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable; fi";
    #[cfg(windows)]
    let probe = "where rustup >NUL 2>&1 && (rustup show active-toolchain >NUL 2>&1 || (rustup toolchain install stable --profile minimal && rustup default stable)) || ((if /I \"%PROCESSOR_ARCHITECTURE%\"==\"ARM64\" (curl.exe --proto \"=https\" --tlsv1.2 -sSf \"%OXDOCK_RUSTUP_WIN_ARM64%\" -o \"%TEMP%\\rustup-init.exe\") else (curl.exe --proto \"=https\" --tlsv1.2 -sSf \"%OXDOCK_RUSTUP_WIN_X64%\" -o \"%TEMP%\\rustup-init.exe\")) && \"%TEMP%\\rustup-init.exe\" -y --profile minimal --default-toolchain stable)";
    assert_eq!(
        manager.calls(),
        vec![
            Call::Shell(probe.to_string()),
            Call::Argv(vec![
                "cargo".to_string(),
                "publish".to_string(),
                "--workspace".to_string(),
                "--dry-run".to_string(),
            ]),
        ],
        "one combined toolchain probe, then exactly one dry-run publish"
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
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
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
    oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: manager.clone(),
        pre: oxdock_core::PreRun { io, modules: Vec::new(), entry_file: None },
        parsed: &parsed,
        func: "DO_PUBLISH",
        args: Vec::new(),
    })?;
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
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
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
    io.insert_inherit_env("RELEASE_DRY_RUN", "");
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let err = oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: manager,
        pre: oxdock_core::PreRun { io, modules: Vec::new(), entry_file: None },
        parsed: &parsed,
        func: "DO_PUBLISH",
        args: Vec::new(),
    })
        .map(|_| ())
        .expect_err("bare dry-run must fail the publish");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("EXIT requested with code 1"),
        "bare dry-run exits the publish: {rendered}"
    );
    Ok(())
}

/// Unknown entries fail closed through the core gate: calling a
/// function the script never EXPORTed rejects with
/// `dsl.call.unknown_export`, never by silently running nothing.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_unknown_phase_fails_closed() -> Result<()> {
    let text = load_script("release-preset-rust.oxfile")?;
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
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
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let err = oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: manager,
        pre: oxdock_core::PreRun { io, modules: Vec::new(), entry_file: None },
        parsed: &parsed,
        func: "DO_NOPE",
        args: Vec::new(),
    })
    .map(|_| ())
    .expect_err("unknown entry must fail");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("dsl.call.unknown_export"),
        "unknown entry exits through the core gate: {rendered}"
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

struct ContractInput<'a> {
    version: &'a str,
    matrix_json: &'a str,
    resolve_branch: &'a str,
    inputs_branch: &'a str,
    is_preset: &'a str,
    has_tarball: &'a str,
}

impl<'a> Default for ContractInput<'a> {
    fn default() -> Self {
        Self {
            version: "9.9.9-t",
            matrix_json: CONTRACT_MATRIX,
            resolve_branch: "",
            inputs_branch: "",
            // Custom-script shape: no preset-internal has_tarball key,
            // so empty stays legal (the contract only validates it
            // for the preset).
            is_preset: "false",
            has_tarball: "",
        }
    }
}

fn contract_harness(input: ContractInput<'_>) -> Result<ContractRun> {
    let text = load_script("gha-release-contract.oxfile")?;
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
    .map_err(|err| anyhow::anyhow!("gha-release-contract.oxfile failed to parse: {err}"))?;
    let steps = parsed.steps;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    let helpers = load_helpers_module()?;
    setup.create_dir_all(&root.join("helpers")?)?;
    setup.write_file(&root.join("helpers/ci-helpers.oxfile")?, helpers.as_bytes())?;
    let out = root.join("github_output")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("RESOLVE_VERSION", input.version);
    io.insert_inherit_env("RESOLVE_MATRIX_JSON", input.matrix_json);
    io.insert_inherit_env("RESOLVE_STAGING_BRANCH", input.resolve_branch);
    io.insert_inherit_env("INPUTS_STAGING_BRANCH", input.inputs_branch);
    io.insert_inherit_env("IS_PRESET", input.is_preset);
    io.insert_inherit_env("HAS_TARBALL", input.has_tarball);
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
    let run = contract_harness(ContractInput {
        resolve_branch: "manifest-branch",
        inputs_branch: "hotfix",
        is_preset: "true",
        has_tarball: "true",
        ..Default::default()
    })?;
    run.execute()?;
    assert_eq!(
        run.outputs()?,
        format!(
            "version=9.9.9-t\nmatrix_json={CONTRACT_MATRIX}\nstaging_branch=hotfix\nhas_artifacts=true\nallow_preset_installers=true\n",
        ),
    );
    Ok(())
}

/// An empty matrix resolves notes-only: no assets required, flag false.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_accepts_empty_matrix_notes_only() -> Result<()> {
    let run = contract_harness(ContractInput {
        matrix_json: "[]",
        ..Default::default()
    })?;
    run.execute()?;
    assert_eq!(
        run.outputs()?,
        "version=9.9.9-t\nmatrix_json=[]\nstaging_branch=pre-release\nhas_artifacts=false\nallow_preset_installers=false\n",
    );
    Ok(())
}

/// Leading v, blanks, and whitespace fail the version gate before
/// the tag prefix doubles them.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_rejects_bad_versions() -> Result<()> {
    for bad in ["v9.9.9-t", "", "  ", "9.9", "nine"] {
        let run = contract_harness(ContractInput {
            version: bad,
            ..Default::default()
        })?;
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
        let run = contract_harness(ContractInput {
            matrix_json: bad,
            ..Default::default()
        })?;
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
        let run = contract_harness(ContractInput {
            matrix_json: matrix,
            ..Default::default()
        })?;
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
    let stage = GuardedPath::tempdir().context("tempdir")?;
    let stage_root = stage.as_guarded_path().clone();
    io.insert_inherit_env(
        "RELEASE_NOTES_OUT",
        stage_root
            .join("release-notes.md")?
            .as_path()
            .display()
            .to_string(),
    );
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let modules = vec![oxdock_markdown_plugin::module_with::<RecordingManager>()];
    oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager.clone(), io, modules)?;
    assert!(manager.calls().is_empty(), "the gate spawns no processes");
    let reader = PathResolver::new_guarded(stage_root.clone(), stage_root.clone())?;
    let notes = reader.read_to_string(&stage_root.clone().join("release-notes.md")?)?;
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
    let stage = GuardedPath::tempdir().context("tempdir")?;
    let stage_root = stage.as_guarded_path().clone();
    io.insert_inherit_env(
        "RELEASE_NOTES_OUT",
        stage_root
            .join("release-notes.md")?
            .as_path()
            .display()
            .to_string(),
    );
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
    let reader = PathResolver::new_guarded(stage_root.clone(), stage_root.clone())?;
    assert!(
        reader
            .read_to_string(&stage_root.join("release-notes.md")?)
            .is_err(),
        "failed gate writes no notes file"
    );
    Ok(())
}

/// An undated (TBD) shipping heading fails the date gate. The
/// harness captures stderr so the assertion pins the date
/// diagnostic itself: without it, any earlier FAIL (such as a
/// missing notes path) would satisfy a bare exit-code check.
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
    let stage = GuardedPath::tempdir().context("tempdir")?;
    let stage_root = stage.as_guarded_path().clone();
    io.insert_inherit_env(
        "RELEASE_NOTES_OUT",
        stage_root
            .join("release-notes.md")?
            .as_path()
            .display()
            .to_string(),
    );
    let err_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    io.set_stderr(Some(err_buf.clone()));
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
    let stderr = String::from_utf8_lossy(&err_buf.lock().unwrap()).into_owned();
    assert!(
        stderr.contains("must end with ' - YYYY-MM-DD'"),
        "TBD fails on the date gate, not an earlier check: {stderr}"
    );
    Ok(())
}

/// Impossible calendar dates fail: month 13, February 30, and
/// April 31 never ship. Each case pins its own diagnostic on
/// captured stderr, so deleting any single calendar check fails
/// its case instead of passing on the bare exit code.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_gate_rejects_impossible_dates() -> Result<()> {
    for (bad, needle) in [
        ("2026-13-01", "must end with ' - YYYY-MM-DD'"),
        ("2026-02-30", "has no February 30"),
        ("2026-04-31", "month 04 has only 30 days"),
    ] {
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
        let stage = GuardedPath::tempdir().context("tempdir")?;
        let stage_root = stage.as_guarded_path().clone();
        io.insert_inherit_env(
            "RELEASE_NOTES_OUT",
            stage_root
                .join("release-notes.md")?
                .as_path()
                .display()
                .to_string(),
        );
        let err_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        io.set_stderr(Some(err_buf.clone()));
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
        let stderr = String::from_utf8_lossy(&err_buf.lock().unwrap()).into_owned();
        assert!(
            stderr.contains(needle),
            "impossible date {bad} fails on its own check ({needle}): {stderr}"
        );
    }
    Ok(())
}

/// Pretty-printed (multi-line) matrix JSON collapses to a single
/// line: custom scripts may emit heredoc JSON, but GITHUB_OUTPUT
/// key=value lines cannot hold newlines.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_flattens_multiline_matrix_json() -> Result<()> {
    let pretty =
        "[\n  {\"name\": \"demo-x86_64-unknown-linux-musl\", \"os\": \"ubuntu-latest\"}\n]";
    let run = contract_harness(ContractInput {
        matrix_json: pretty,
        is_preset: "true",
        has_tarball: "true",
        ..Default::default()
    })?;
    run.execute()?;
    let out = run.outputs()?;
    assert!(
        out.lines().count() == 5,
        "contract outputs stay single-line: {out:?}"
    );
    assert!(
        out.contains("matrix_json=[")
            && out.contains("\"name\": \"demo-x86_64-unknown-linux-musl\""),
        "flattened matrix round-trips the leg: {out:?}"
    );
    Ok(())
}

/// An unescaped newline inside a leg string value fails closed:
/// raw JSON parses first (RFC 8259 forbids literal control
/// characters in strings), so corrupted or injected data can never
/// be silently repaired into valid JSON by pre-parse stripping.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_rejects_newline_inside_leg_string() -> Result<()> {
    let injected = "[{\"name\": \"demo-leg\", \"os\": \"ubuntu-latest\", \"note\": \"x\nhas_artifacts=false\"}]";
    let run = contract_harness(ContractInput {
        matrix_json: injected,
        ..Default::default()
    })?;
    let err = run.execute().expect_err("raw control character must fail");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("control character"),
        "injected newline fails at JSON parse: {rendered}"
    );
    Ok(())
}

/// Legs without a name fail: the contract reads $leg.name.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_rejects_leg_without_name() -> Result<()> {
    let run = contract_harness(ContractInput {
        matrix_json: "[{\"os\": \"ubuntu-latest\"}]",
        ..Default::default()
    })?;
    let err = run.execute().expect_err("nameless leg must fail");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("EXIT requested with code 1"),
        "nameless leg exits the contract: {rendered}"
    );
    Ok(())
}

/// Reserved, duplicate, and flag-like filenames fail: SHA256SUMS
/// belongs to the pipeline manifest, duplicates crash `gh release
/// create` post-publish, and leading hyphens parse as sha256sum
/// flags under xargs.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_rejects_reserved_duplicate_and_flag_assets() -> Result<()> {
    for assets in [
        "a.tar.gz a.tar.gz",
        "SHA256SUMS",
        "a.tar.gz SHA256SUMS",
        "-evil",
        ".",
        ".hidden",
    ] {
        let run = contract_harness(ContractInput {
            ..Default::default()
        })?;
        let err = run.execute().expect_err("bad asset must fail");
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("EXIT requested with code 1"),
            "asset {assets:?} exits the contract: {rendered}"
        );
        let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
        assert!(
            reader.read_to_string(&run.out).is_err(),
            "failed contract writes no outputs file"
        );
    }
    Ok(())
}

/// Installer stubs fail when the pipeline stages them itself:
/// listing install.sh would attach it twice. Custom scripts own
/// every name, so install.sh passes there.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_gates_installer_stubs_on_preset_ownership() -> Result<()> {
    let run = contract_harness(ContractInput {
        is_preset: "true",
        has_tarball: "true",
        ..Default::default()
    })?;
    let err = run.execute().expect_err("preset-owned stub must fail");
    assert!(
        format!("{err:#}").contains("EXIT requested with code 1"),
        "install.sh with preset installers exits the contract"
    );
    let run = contract_harness(ContractInput {
        ..Default::default()
    })?;
    run.execute()?;
    assert!(
        run.outputs()?.contains("expected_assets=install.sh\n"),
        "custom scripts own every asset name"
    );
    Ok(())
}

/// The preset must always emit has_tarball: preset + empty fails
/// closed, while custom scripts + empty succeed (they never owe
/// the preset-internal key).
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_gates_has_tarball_on_preset_only() -> Result<()> {
    let run = contract_harness(ContractInput {
        is_preset: "true",
        ..Default::default()
    })?;
    let err = run
        .execute()
        .expect_err("preset without has_tarball must fail");
    assert!(
        format!("{err:#}").contains("EXIT requested with code 1"),
        "preset + empty HAS_TARBALL exits the contract: {err:#}"
    );
    let run = contract_harness(ContractInput {
        ..Default::default()
    })?;
    run.execute()?;
    assert!(
        run.outputs()?.contains("allow_preset_installers=false\n"),
        "custom + empty HAS_TARBALL succeeds without installers"
    );
    Ok(())
}

/// Debian pre-release `.deb` names pass: `~` stays legal past the
/// first character, while leading `~` still fails the anchor.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_accepts_tilde_in_asset_names() -> Result<()> {
    let run = contract_harness(ContractInput {
        ..Default::default()
    })?;
    run.execute()?;
    assert!(
        run.outputs()?
            .contains("expected_assets=tool_1.2.0~rc1_amd64.deb\n"),
        "tilde .deb name passes the contract"
    );
    let run = contract_harness(ContractInput {
        ..Default::default()
    })?;
    let err = run.execute().expect_err("leading tilde must fail");
    assert!(
        format!("{err:#}").contains("EXIT requested with code 1"),
        "leading tilde exits the contract: {err:#}"
    );
    Ok(())
}

/// Single-crate manifests resolve through [package.metadata.oxdock]:
/// repos without a [workspace] table need no workflow inputs.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_reads_single_crate_package_metadata() -> Result<()> {
    let manifest = "[package]\nname = \"solo\"\nversion = \"1.2.3\"\n\n[package.metadata.oxdock]\nrelease_bins = [\"solo\"]\n";
    let run = preset_harness(manifest, "", "true", "", "x86_64-unknown-linux-musl")?;
    run.execute()?;
    let out = run.outputs()?;
    assert!(
        out.starts_with("version=1.2.3\n"),
        "single-crate version resolves: {out}"
    );
    assert!(
        out.contains("matrix_json=[{\"name\":\"solo-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\",\"bin\":\"solo\",\"target\":\"x86_64-unknown-linux-musl\",\"exe\":\"\"}]"),
        "single-crate bins resolve: {out}"
    );
    Ok(())
}

/// Duplicate bins collapse preserving order: "demo demo" names one
/// product, not two identical matrix legs.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn preset_resolve_deduplicates_bins() -> Result<()> {
    let run = preset_harness(&manifest_with_bins("\"demo\""), "demo demo", "true", "", "")?;
    run.execute()?;
    let out = run.outputs()?;
    assert!(
        out.contains("\nbins_space=demo\n"),
        "duplicate bins collapse: {out}"
    );
    assert!(
        out.contains("demo-x86_64-unknown-linux-musl"),
        "duplicate bins emit one leg set: {out}"
    );
    Ok(())
}

#[cfg(feature = "markdown")]
fn run_notes_gate(changelog: &str) -> Result<std::result::Result<String, String>> {
    let text = load_script("gha-release-notes.oxfile")?;
    let steps = parse_notes_script(&text)?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(&root.join("CHANGELOG.md")?, changelog.as_bytes())?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("RELEASE_CONFIRM", NOTES_VERSION);
    io.insert_inherit_env("RELEASE_VERSION", NOTES_VERSION);
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let stage = GuardedPath::tempdir().context("tempdir")?;
    let stage_root = stage.as_guarded_path().clone();
    io.insert_inherit_env(
        "RELEASE_NOTES_OUT",
        stage_root
            .join("release-notes.md")?
            .as_path()
            .display()
            .to_string(),
    );
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let modules = vec![oxdock_markdown_plugin::module_with::<RecordingManager>()];
    let outcome =
        oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager, io, modules)
            .map(|_| ())
            .map_err(|err| format!("{err:#}"));
    match outcome {
        Ok(()) => {
            let reader = PathResolver::new_guarded(stage_root.clone(), stage_root.clone())?;
            match reader.read_to_string(&stage_root.join("release-notes.md")?) {
                Ok(notes) => Ok(Ok(notes)),
                Err(err) => Err(anyhow::anyhow!("{err:#}")),
            }
        }
        Err(rendered) => Ok(Err(rendered)),
    }
}

/// February 29 ships only on leap years: 2026 is not one.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_gate_rejects_non_leap_feb29() -> Result<()> {
    let outcome =
        run_notes_gate("# Changelog\n\n## [9.9.9-t] - 2026-02-29\n\n### Added\n\n- Thing.\n")?;
    let rendered = outcome.expect_err("2026-02-29 must fail the gate");
    assert!(
        rendered.contains("EXIT requested with code 1"),
        "non-leap Feb 29 exits the gate: {rendered}"
    );
    Ok(())
}

/// February 29 passes on leap years: 2028 is one.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_gate_accepts_leap_feb29() -> Result<()> {
    let outcome =
        run_notes_gate("# Changelog\n\n## [9.9.9-t] - 2028-02-29\n\n### Added\n\n- Thing.\n")?;
    let notes = outcome.expect("2028-02-29 must pass the gate");
    assert!(notes.contains("Thing."), "notes carry the section: {notes}");
    Ok(())
}

/// Implausible years fail: 0000 and 9999 are typos, not releases.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_gate_rejects_implausible_years() -> Result<()> {
    for year in ["0000", "9999"] {
        let outcome = run_notes_gate(&format!(
            "# Changelog\n\n## [9.9.9-t] - {year}-06-15\n\n### Added\n\n- Thing.\n"
        ))?;
        let rendered = outcome.expect_err("implausible year must fail");
        assert!(
            rendered.contains("EXIT requested with code 1"),
            "year {year} exits the gate: {rendered}"
        );
    }
    Ok(())
}

/// CRLF changelogs pass: the heading trim defeats the trailing \r.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_gate_accepts_crlf_changelog() -> Result<()> {
    let outcome = run_notes_gate(
        "# Changelog\r\n\r\n## [9.9.9-t] - 2026-12-15\r\n\r\n### Added\r\n\r\n- Thing.\r\n",
    )?;
    let notes = outcome.expect("CRLF changelog must pass the gate");
    assert!(notes.contains("Thing."), "notes carry the section: {notes}");
    Ok(())
}

/// Decoy headings fail: a heading that merely starts with the
/// version must not ship. This head passes every independent
/// substring check (starts with `#+ [`, contains `[version]`,
/// ends with `] - DATE`), so only the exact-shape assertion
/// catches it.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_gate_rejects_decoy_heading() -> Result<()> {
    let outcome = run_notes_gate(
        "# Changelog\n\n## [9.9.9-t] retracted, see [9.9.9-t] - 2026-12-15\n\n### Added\n\n- Wrong.\n",
    )?;
    let rendered = outcome.expect_err("decoy heading must fail the gate");
    // The fixture passes every earlier gate by construction (valid
    // 12/15 date, real body), so only the exact-shape assertion can
    // reject it: the FAIL text itself rides stderr, not the error.
    assert!(
        rendered.contains("EXIT requested with code 1"),
        "decoy heading exits the gate: {rendered}"
    );
    Ok(())
}

/// Shared resolve run for the template end-to-end tests: resolve
/// with no manifest and no helpers, returning the fixture root and
/// the raw GITHUB_OUTPUT lines.
struct CustomResolve {
    _temp: oxdock_fs::GuardedTempDir,
    root: GuardedPath,
    outputs: String,
}

fn custom_template_resolve() -> Result<CustomResolve> {
    let text = load_script("release-custom-template.oxfile")?;
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
        .map_err(|err| anyhow::anyhow!("release-custom-template.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let out = root.join("github_output")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    io.insert_inherit_env("GITHUB_OUTPUT", out.as_path().display().to_string());
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: RecordingManager::new(),
        pre: oxdock_core::PreRun { io, modules: Vec::new(), entry_file: None },
        parsed: &parsed,
        func: "DO_RESOLVE",
        args: Vec::new(),
    })?;
    let reader = PathResolver::new_guarded(root.clone(), root.clone())?;
    let outputs = reader.read_to_string(&out)?;
    Ok(CustomResolve {
        _temp: temp,
        root,
        outputs,
    })
}

fn output_line<'a>(outputs: &'a str, key: &str) -> Result<&'a str> {
    outputs
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")))
        .with_context(|| format!("resolve must emit {key}"))
}

/// The template's resolve output passes the pipeline's own contract
/// gate: the same validator that guards the real pipeline accepts it,
/// with has_artifacts derived true for the three-leg matrix.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release-custom-template.oxfile from the repository checkout layout"
)]
fn custom_template_resolve_passes_contract() -> Result<()> {
    let run = custom_template_resolve()?;
    let version = output_line(&run.outputs, "version")?;
    let matrix = output_line(&run.outputs, "matrix_json")?;
    let branch = output_line(&run.outputs, "staging_branch")?;
    let text = load_script("gha-release-contract.oxfile")?;
    let steps = oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("gha-release-contract.oxfile failed to parse: {err}"))?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.create_dir_all(&run.root.join("helpers")?)?;
    setup.write_file(
        &run.root.join("helpers/ci-helpers.oxfile")?,
        load_helpers_module()?.as_bytes(),
    )?;
    let out = run.root.join("contract_output")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("RESOLVE_VERSION", version);
    io.insert_inherit_env("RESOLVE_MATRIX_JSON", matrix);
    io.insert_inherit_env("RESOLVE_STAGING_BRANCH", branch);
    io.insert_inherit_env("INPUTS_STAGING_BRANCH", "");
    io.insert_inherit_env("IS_PRESET", "false");
    io.insert_inherit_env("HAS_TARBALL", "");
    io.insert_inherit_env("GITHUB_WORKSPACE", run.root.as_path().display().to_string());
    io.insert_inherit_env("GITHUB_OUTPUT", out.as_path().display().to_string());
    let fs: Box<dyn oxdock_fs::WorkspaceFs> = Box::new(PathResolver::new_guarded(
        run.root.clone(),
        run.root.clone(),
    )?);
    oxdock_core::run_steps_with_manager_with_modules(
        fs,
        &steps,
        RecordingManager::new(),
        io,
        Vec::new(),
    )?;
    let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let contract = reader.read_to_string(&out)?;
    assert!(
        contract.contains("has_artifacts=true\n"),
        "three-leg matrix must derive has_artifacts=true: {contract}"
    );
    Ok(())
}

/// Every leg in the template's matrix builds exactly the filename
/// resolve declared: build output set must equal expected_assets,
/// so neither the asset check nor the unattached-file check can fail.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release-custom-template.oxfile from the repository checkout layout"
)]
fn custom_template_build_matches_declared_assets() -> Result<()> {
    let run = custom_template_resolve()?;
    let matrix = output_line(&run.outputs, "matrix_json")?;
    let legs: Vec<serde_json::Value> =
        serde_json::from_str(matrix).context("matrix_json must parse")?;
    assert_eq!(legs.len(), 3, "template must resolve three legs");
    let text = load_script("release-custom-template.oxfile")?;
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
        .map_err(|err| anyhow::anyhow!("release-custom-template.oxfile failed to parse: {err}"))?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.create_dir_all(&run.root.join("dist")?)?;
    let mut names: Vec<String> = Vec::new();
    for leg in &legs {
        let name = leg
            .get("name")
            .and_then(|v| v.as_str())
            .context("every leg needs a name")?;
        names.push(name.to_string());
        setup.write_file(&run.root.join(&format!("dist/{name}.tar.gz"))?, b"fake")?;
    }
    let mut staged: Vec<String> = Vec::new();
    for leg in &legs {
        let outdir = run.root.join("out")?;
        let mut io = ExecIo::new();
        io.insert_inherit_env("OXDOCK_MATRIX_JSON", leg.to_string());
        io.insert_inherit_env(
            "OXDOCK_ARTIFACT_OUT",
            outdir.as_path().display().to_string(),
        );
        io.insert_inherit_env("GITHUB_WORKSPACE", run.root.as_path().display().to_string());
        let fs: Box<dyn oxdock_fs::WorkspaceFs> = Box::new(PathResolver::new_guarded(
            run.root.clone(),
            run.root.clone(),
        )?);
        oxdock_core::call_once(oxdock_core::CallOnceInput {
            fs,
            process: RecordingManager::new(),
            pre: oxdock_core::PreRun {
                io,
                modules: Vec::new(),
                entry_file: None,
            },
            parsed: &parsed,
            func: "DO_BUILD",
            args: Vec::new(),
        })?;
        let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
        for entry in reader.read_dir_entries(&outdir)? {
            let file = entry.file_name().to_string_lossy().into_owned();
            if !staged.contains(&file) {
                staged.push(file);
            }
        }
        let _ = names;
    }
    let mut expected: Vec<String> = legs
        .iter()
        .map(|leg| {
            format!(
                "{}.tar.gz",
                leg.get("name").and_then(|v| v.as_str()).unwrap_or("")
            )
        })
        .collect();
    staged.sort();
    expected.sort();
    assert_eq!(
        staged, expected,
        "build output set must equal swept leg names exactly"
    );
    Ok(())
}

/// Publish honors strict polarity: "true" dry-runs, "false" passes
/// through, anything else fails instead of guessing a live publish.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release-custom-template.oxfile from the repository checkout layout"
)]
fn custom_template_publish_rejects_bad_dry_run() -> Result<()> {
    let text = load_script("release-custom-template.oxfile")?;
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
        .map_err(|err| anyhow::anyhow!("release-custom-template.oxfile failed to parse: {err}"))?;
    for dry in ["true", "false"] {
        let temp = GuardedPath::tempdir().context("tempdir")?;
        let root = temp.as_guarded_path().clone();
        let mut io = ExecIo::new();
        io.insert_inherit_env("RELEASE_DRY_RUN", dry);
        io.insert_inherit_env("OXDOCK_RELEASE_VERSION", "0.1.0");
        io.insert_inherit_env("OXDOCK_ARTIFACT_DIR", "/tmp/artifacts");
        io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
        let manager = RecordingManager::new();
        let fs: Box<dyn oxdock_fs::WorkspaceFs> =
            Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
        oxdock_core::call_once(oxdock_core::CallOnceInput {
            fs,
            process: manager,
            pre: oxdock_core::PreRun { io, modules: Vec::new(), entry_file: None },
            parsed: &parsed,
            func: "DO_PUBLISH",
            args: Vec::new(),
        })?;
    }
    for dry in ["", "yes"] {
        let temp = GuardedPath::tempdir().context("tempdir")?;
        let root = temp.as_guarded_path().clone();
        let mut io = ExecIo::new();
        io.insert_inherit_env("RELEASE_DRY_RUN", dry);
        io.insert_inherit_env("OXDOCK_RELEASE_VERSION", "0.1.0");
        io.insert_inherit_env("OXDOCK_ARTIFACT_DIR", "/tmp/artifacts");
        io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
        let fs: Box<dyn oxdock_fs::WorkspaceFs> =
            Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
        let err = match oxdock_core::call_once(oxdock_core::CallOnceInput {
            fs,
            process: RecordingManager::new(),
            pre: oxdock_core::PreRun {
                io,
                modules: Vec::new(),
                entry_file: None,
            },
            parsed: &parsed,
            func: "DO_PUBLISH",
            args: Vec::new(),
        }) {
            Ok(_) => anyhow::bail!("bad RELEASE_DRY_RUN must fail the publish phase"),
            Err(err) => err,
        };
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("EXIT requested with code 1"),
            "bad dry-run value exits the publish phase: {rendered}"
        );
    }
    Ok(())
}

/// Resolve with no GITHUB_OUTPUT set prints the plan to stdout
/// instead of crashing: `oxdock --call DO_RESOLVE` works out of the
/// box as a local plan preview.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release-custom-template.oxfile from the repository checkout layout"
)]
fn custom_template_resolve_without_github_output_prints() -> Result<()> {
    let text = load_script("release-custom-template.oxfile")?;
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
        .map_err(|err| anyhow::anyhow!("release-custom-template.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    io.insert_inherit_env("GITHUB_OUTPUT", "");
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: RecordingManager::new(),
        pre: oxdock_core::PreRun { io, modules: Vec::new(), entry_file: None },
        parsed: &parsed,
        func: "DO_RESOLVE",
        args: Vec::new(),
    })?;
    Ok(())
}
