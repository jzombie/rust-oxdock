use anyhow::{Context, Result};
use oxdock_core::ExecIo;
use oxdock_fs::{GuardedPath, PathResolver, to_forward_slashes};
use oxdock_logic_tests::recording::{Call, RecordingManager};

/// Single owners for the script function names and dotted manifest
/// keys this harness drives by string: change the name once here,
/// every call site and fixture key follows.
const FN_RESOLVE_PUBLISH_CRATES_IO: &str = "RESOLVE_PUBLISH_CRATES_IO";
const FN_RESOLVE_GITHUB_RELEASE: &str = "RESOLVE_GITHUB_RELEASE";
const FN_RESOLVE_SKIP_VERIFY: &str = "RESOLVE_SKIP_VERIFY";
const KEY_CARGO_BUILD_ARGS: &str = "cargo.build_args";
const KEY_CARGO_PUBLISH_CRATES_IO: &str = "cargo.publish_crates_io";
const KEY_CARGO_SKIP_VERIFY: &str = "cargo.skip_verify";
const KEY_GITHUB_ARTIFACTS: &str = "github.artifacts";
const KEY_GITHUB_BINS: &str = "github.bins";
const KEY_GITHUB_FIRST_LEG_ASSETS: &str = "github.first_leg_assets";
const KEY_GITHUB_INSTALLER_PRODUCT: &str = "github.installer_product";
const KEY_GITHUB_RELEASE: &str = "github.release";
const KEY_GITHUB_TARGETS: &str = "github.targets";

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

fn load_cargo_helper() -> Result<String> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    resolver
        .read_to_string(
            &resolver
                .root()
                .join(".github/scripts/helpers/cargo-helpers.oxfile")?,
        )
        .context("read cargo helpers")
}

fn load_helper_file(name: &str) -> Result<String> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    resolver
        .read_to_string(
            &resolver
                .root()
                .join(format!(".github/scripts/release/helpers/{name}").as_str())?,
        )
        .context("read helpers")
}

/// Expected credit footer: the version tracks the workspace
/// version, never a hardcoded literal.
fn credit_footer() -> String {
    format!(
        "<sub>Release notes assembled by <a href=\"https://github.com/jzombie/rust-oxdock\">OxDock</a> v{}.</sub>",
        env!("CARGO_PKG_VERSION")
    )
}

/// OxDock's own release file must always parse: the release
/// workflow runs it for every phase, so a breaking language change
/// fails the PR that makes the change, never release day.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release/oxdock-release.oxfile from the repository checkout layout"
)]
fn oxdock_script_parses() -> Result<()> {
    let text = load_script("release/oxdock-release.oxfile")?;
    oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("release/oxdock-release.oxfile failed to parse: {err}"))?;
    Ok(())
}

/// The template's resolve returns the release plan as JSON with
/// no Cargo.toml and no helper imports: it is the self-contained
/// non-Rust on-ramp, so it declares its two closed pipeline
/// shapes locally.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release/generic-release-template.oxfile from the repository checkout layout"
)]
fn custom_template_resolves_without_cargo() -> Result<()> {
    let text = load_script("release/generic-release-template.oxfile")?;
    let parsed =
        oxdock_core::parse_script_with_modules_and_exports(&text, oxdock_core::std_module_table())
            .map_err(|err| {
                anyhow::anyhow!("release/generic-release-template.oxfile failed to parse: {err}")
            })?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    copy_helpers(&setup, &root)?;
    let entry = root.join(".github/scripts/release/generic-release-template.oxfile")?;
    setup.create_dir_all(&entry.parent().context("parent")?)?;
    setup.write_file(&entry, text.as_bytes())?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let runner_tmp = root.join("runner-tmp")?.as_path().display().to_string();
    io.insert_inherit_env("RUNNER_TEMP", runner_tmp.clone());
    io.insert_inherit_env(
        "PIPELINE_DIR",
        root.join("pipeline")?.as_path().display().to_string(),
    );
    let manager = RecordingManager::new();
    manager.respond("git log", "template commit\n");
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let (value, _) = oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: manager,
        pre: oxdock_core::PreRun {
            io,
            modules: Vec::new(),
            entry_file: Some(entry),
        },
        parsed: &parsed,
        func: "DO_RESOLVE",
        args: Vec::new(),
    })?;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&oxdock_core::call_result_json(&value)?)?,
        serde_json::json!({
            "version": "0.1.0",
            "staging_branch": "pre-release",
            "github_release": true,
            "legs": [
                {"name": "example-ubuntu", "os": "ubuntu-latest"},
                {"name": "example-macos", "os": "macos-latest"},
                {"name": "example-windows", "os": "windows-latest"},
            ],
        }),
        "template resolve must declare the full contract with no manifest"
    );
    let notes = read_runner_notes(&root)?;
    assert!(
        notes.contains("Release 0.1.0.") && notes.contains("template commit"),
        "template resolve writes version plus commit notes: {notes}"
    );
    Ok(())
}

/// The template's build phase copies the finished file into the
/// pipeline outdir: that directory is the /release staging the
/// upload step sweeps.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release/generic-release-template.oxfile from the repository checkout layout"
)]
fn custom_template_build_copies_into_outdir() -> Result<()> {
    let text = load_script("release/generic-release-template.oxfile")?;
    let parsed =
        oxdock_core::parse_script_with_modules_and_exports(&text, oxdock_core::std_module_table())
            .map_err(|err| {
                anyhow::anyhow!("release/generic-release-template.oxfile failed to parse: {err}")
            })?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    copy_helpers(&setup, &root)?;
    let entry = root.join(".github/scripts/release/generic-release-template.oxfile")?;
    setup.create_dir_all(&entry.parent().context("parent")?)?;
    setup.write_file(&entry, text.as_bytes())?;
    setup.create_dir_all(&root.join("dist")?)?;
    setup.write_file(&root.join("dist/example-ubuntu.tar.gz")?, b"fake-tarball")?;
    let outdir = root.join("out")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    io.insert_inherit_env(
        "RUNNER_TEMP",
        root.join("runner-tmp")?.as_path().display().to_string(),
    );
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: manager,
        pre: oxdock_core::PreRun {
            io,
            modules: Vec::new(),
            entry_file: Some(entry),
        },
        parsed: &parsed,
        func: "DO_BUILD",
        args: vec![
            oxdock_core::Value::string(
                "{\"name\":\"example-ubuntu\",\"os\":\"ubuntu-latest\"}".to_string(),
            ),
            oxdock_core::Value::string(outdir.as_path().display().to_string()),
        ],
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
        anyhow::anyhow!("release/helpers/changelog-helpers.oxfile failed to parse: {err}")
    })
}

/// The changelog extractor must always parse.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(
    miri,
    ignore = "reads changelog-helpers.oxfile from the repository checkout layout"
)]
fn notes_script_parses() -> Result<()> {
    let text = load_helper_file("changelog-helpers.oxfile")?;
    parse_notes_script(&text)?;
    Ok(())
}

/// The Rust library must always parse: every release phase runs
/// through it, so a breaking language change fails the PR that
/// makes the change, never release day.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release/helpers/rust-helpers.oxfile from the repository checkout layout"
)]
fn rust_release_lib_parses() -> Result<()> {
    let text = load_script("release/helpers/rust-helpers.oxfile")?;
    oxdock_core::parse_script(&text).map_err(|err| {
        anyhow::anyhow!("release/helpers/rust-helpers.oxfile failed to parse: {err}")
    })?;
    Ok(())
}

/// The branch policy must always parse: the contract gate and every
/// Rust entry resolve through it.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release/helpers/release-helpers.oxfile from the repository checkout layout"
)]
fn release_helpers_parses() -> Result<()> {
    let text = load_helper_file("release-helpers.oxfile")?;
    oxdock_core::parse_script(&text).map_err(|err| {
        anyhow::anyhow!("release/helpers/release-helpers.oxfile failed to parse: {err}")
    })?;
    Ok(())
}

/// The cargo readers must always parse: general CI hashes and lists
/// through them on every PR.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads helpers/cargo-helpers.oxfile from the repository checkout layout"
)]
fn cargo_helpers_parses() -> Result<()> {
    let text = load_cargo_helper()?;
    oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("helpers/cargo-helpers.oxfile failed to parse: {err}"))?;
    Ok(())
}

/// The Miri matrix script must always parse: nightly enumeration
/// runs it before any shard boots.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads gha-miri-matrix.oxfile from the repository checkout layout"
)]
fn miri_matrix_script_parses() -> Result<()> {
    let text = load_script("internal/gha-miri-matrix.oxfile")?;
    oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("gha-miri-matrix.oxfile failed to parse: {err}"))?;
    Ok(())
}

#[cfg(feature = "markdown")]
struct OxdockRun {
    _temp: oxdock_fs::GuardedTempDir,
    root: GuardedPath,
    entry: GuardedPath,
    parsed: oxdock_parser::ParsedScript,
    io: ExecIo,
    manager: RecordingManager,
}

fn copy_helpers(setup: &PathResolver, root: &GuardedPath) -> Result<()> {
    // Mirror the repo layout so relative IMPORTs resolve exactly as
    // they do in CI: release helpers beside the release script,
    // cargo helpers outside `release/`.
    setup.create_dir_all(&root.join(".github/scripts/release/helpers")?)?;
    for name in [
        "release-helpers.oxfile",
        "rust-helpers.oxfile",
        "changelog-helpers.oxfile",
    ] {
        setup.write_file(
            &root.join(&format!(".github/scripts/release/helpers/{name}"))?,
            load_helper_file(name)?.as_bytes(),
        )?;
    }
    setup.create_dir_all(&root.join(".github/scripts/helpers")?)?;
    setup.write_file(
        &root.join(".github/scripts/helpers/cargo-helpers.oxfile")?,
        load_cargo_helper()?.as_bytes(),
    )?;
    setup.create_dir_all(&root.join("pipeline/.github/scripts/release/helpers")?)?;
    setup.write_file(
        &root.join("pipeline/.github/scripts/release/helpers/release-notes-credit.txt")?,
        load_helper_file("release-notes-credit.txt")?.as_bytes(),
    )?;
    Ok(())
}

#[cfg(feature = "markdown")]
fn oxdock_harness(manifest: &str) -> Result<OxdockRun> {
    let text = load_script("release/oxdock-release.oxfile")?;
    let parsed = {
        let mut engine = oxdock_core::Engine::new();
        engine.register_module(oxdock_markdown_plugin::module());
        oxdock_core::parse_script_with_modules_and_exports(&text, engine.module_table()).map_err(
            |err| anyhow::anyhow!("release/oxdock-release.oxfile failed to parse: {err}"),
        )?
    };
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(&root.join("Cargo.toml")?, manifest.as_bytes())?;
    copy_helpers(&setup, &root)?;
    setup.write_file(
        &root.join("CHANGELOG.md")?,
        b"# Changelog\n\n## [9.9.9-t] - 2026-12-15\n\n### Added\n\n- Thing.\n",
    )?;
    let entry = root.join(".github/scripts/release/oxdock-release.oxfile")?;
    setup.write_file(&entry, text.as_bytes())?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("STAGING_BRANCH", "");
    io.insert_inherit_env("RUNNER_OS", "Linux");
    io.insert_inherit_env("RUNNER_ARCH", "X64");
    io.insert_inherit_env("PATH", "/usr/bin:/bin");
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let runner_tmp = root.join("runner-tmp")?.as_path().display().to_string();
    io.insert_inherit_env("RUNNER_TEMP", runner_tmp);
    // The pinned pipeline checkout beside the fixture workspace:
    // installer generation builds its crate from here.
    let pipeline_dir = root.join("pipeline")?.as_path().display().to_string();
    io.insert_inherit_env("PIPELINE_DIR", pipeline_dir);
    let run = OxdockRun {
        _temp: temp,
        root,
        entry,
        parsed,
        io,
        manager: RecordingManager::new(),
    };
    run.manager.respond("git log", "test commit body\n");
    Ok(run)
}

#[cfg(feature = "markdown")]
impl OxdockRun {
    fn execute(&self) -> Result<serde_json::Value> {
        self.execute_call("DO_RESOLVE", Vec::new())
    }

    /// Script `text` as stdout for `--print-instructions` runs.
    fn simulate_installer_stdout(&self, text: &str) {
        let text = text.as_bytes().to_vec();
        self.manager
            .on_argv(std::sync::Arc::new(move |argv: &[String]| {
                if argv
                    .windows(2)
                    .any(|pair| pair[0] == "-p" && pair[1] == "oxdock-installer")
                    && argv.iter().any(|arg| arg == "--print-instructions")
                {
                    Some(text.clone())
                } else {
                    None
                }
            }));
    }

    fn pre(&self) -> oxdock_core::PreRun<RecordingManager> {
        let modules = vec![oxdock_markdown_plugin::module_with::<RecordingManager>()];
        oxdock_core::PreRun {
            io: self.io.clone(),
            modules,
            entry_file: Some(self.entry.clone()),
        }
    }

    fn execute_call(&self, func: &str, args: Vec<oxdock_core::Value>) -> Result<serde_json::Value> {
        let fs: Box<dyn oxdock_fs::WorkspaceFs> = Box::new(PathResolver::new_guarded(
            self.root.clone(),
            self.root.clone(),
        )?);
        let (value, _) = oxdock_core::call_once(oxdock_core::CallOnceInput {
            fs,
            process: self.manager.clone(),
            pre: self.pre(),
            parsed: &self.parsed,
            func,
            args,
        })?;
        Ok(serde_json::from_str(&oxdock_core::call_result_json(
            &value,
        )?)?)
    }

    /// Failing call: returns the rendered error chain plus the
    /// captured stderr, where FAIL diagnostics print their message.
    fn execute_call_err(&self, func: &str, args: Vec<oxdock_core::Value>) -> (String, String) {
        let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut io = self.io.clone();
        io.set_stderr(Some(buffer.clone()));
        let modules = vec![oxdock_markdown_plugin::module_with::<RecordingManager>()];
        let fs: Box<dyn oxdock_fs::WorkspaceFs> = Box::new(
            PathResolver::new_guarded(self.root.clone(), self.root.clone()).expect("fixture root"),
        );
        let err = oxdock_core::call_once(oxdock_core::CallOnceInput {
            fs,
            process: self.manager.clone(),
            pre: oxdock_core::PreRun {
                io,
                modules,
                entry_file: Some(self.entry.clone()),
            },
            parsed: &self.parsed,
            func,
            args,
        })
        .expect_err("expected failure");
        (
            format!("{err:#}"),
            String::from_utf8_lossy(&buffer.lock().unwrap()).into_owned(),
        )
    }
}

fn manifest_with_bins(bins: &str) -> String {
    format!(
        indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"

            [workspace.metadata.release]
            github.bins = [{bins}]
        "#},
        bins = bins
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

/// The resolve phase declares the whole release: version from the
/// manifest, ten build legs (two products by five targets), and the
/// staging branch. OxDock's own file reads its products and targets
/// from `[workspace.metadata.release]`; configurability lives in the
/// shared library, tested below through direct calls.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_declares_version_and_legs() -> Result<()> {
    let manifest = indoc::indoc! {r#"
        [workspace]
        [workspace.package]
        version = "9.9.9-t"

        [workspace.metadata.release]
        github.bins = ["oxdock", "oxdock-render"]
    "#};
    let run = oxdock_harness(manifest)?;
    let plan = run.execute()?;
    let expected_legs: serde_json::Value =
        serde_json::from_str(&default_matrix(&["oxdock", "oxdock-render"]))?;
    assert_eq!(
        plan,
        serde_json::json!({
            "version": "9.9.9-t",
            "staging_branch": "pre-release",
            "github_release": true,
            "legs": expected_legs,
            "publish_crates_io": false,
            "first_leg_assets": [],
            "installer_variant": "",
            "installer_product": "",
            "installer_latest_base": "",
            "installer_tag_base": "",
        }),
    );
    assert!(
        run.manager.calls().is_empty(),
        "resolve shells out for nothing"
    );
    let notes = read_runner_notes(&run.root)?;
    assert!(
        notes.contains("[9.9.9-t]") && notes.contains("Thing."),
        "resolve writes the changelog section verbatim: {notes}"
    );
    Ok(())
}

/// A non-virtual workspace root inherits version and repository
/// from [workspace.package] (`version.workspace = true` parses as
/// a table, never a STRING): resolve binds both manifest shapes
/// and reads the workspace version without shelling out.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_reads_workspace_inheritance() -> Result<()> {
    let manifest = indoc::indoc! {r#"
        [workspace]
        [workspace.package]
        version = "9.9.9-t"
        repository = "https://example.com/demo/demo"

        [package]
        name = "demo"
        version.workspace = true
        repository.workspace = true

        [workspace.metadata.release]
        github.bins = ["demo"]
    "#};
    let run = oxdock_harness(manifest)?;
    let plan = run.execute()?;
    let expected_legs: serde_json::Value = serde_json::from_str(&default_matrix(&["demo"]))?;
    assert_eq!(
        plan,
        serde_json::json!({
            "version": "9.9.9-t",
            "staging_branch": "pre-release",
            "github_release": true,
            "legs": expected_legs,
            "publish_crates_io": false,
            "first_leg_assets": [],
            "installer_variant": "",
            "installer_product": "",
            "installer_latest_base": "",
            "installer_tag_base": "",
        }),
    );
    assert!(
        run.manager.calls().is_empty(),
        "resolve shells out for nothing"
    );
    Ok(())
}

/// The inheritance union stays pinned: a non-string,
/// non-inheritance [package] version (`version = 123`) still
/// fails at the CARGO_MANIFEST bind naming its path.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_rejects_non_string_package_version() -> Result<()> {
    let manifest = indoc::indoc! {r#"
        [workspace]
        [workspace.package]
        version = "9.9.9-t"

        [package]
        name = "demo"
        version = 123

        [workspace.metadata.release]
        github.bins = ["demo"]
    "#};
    let run = oxdock_harness(manifest)?;
    let (chain, stderr) = run.execute_call_err("DO_RESOLVE", Vec::new());
    assert!(
        chain.contains("$.package.version") || stderr.contains("$.package.version"),
        "mistyped package version must fail at the bind naming its path: {chain} {stderr}"
    );
    Ok(())
}

/// OxDock's resolve reads the whole manifest surface: raw-only
/// formats pass the single-binary raw check at resolve, and
/// github.release=false rides the plan to the contract
/// gate (finalize then skips tag and release creation) while
/// cargo.publish_crates_io=true rides it too (the wrapper
/// then permits its crates.io OIDC exchange in finalize).
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_reads_full_manifest_config() -> Result<()> {
    let manifest = indoc::indoc! {r#"
        [workspace]
        [workspace.package]
        version = "9.9.9-t"

        [workspace.metadata.release]
        github.bins = ["demo"]
        github.artifacts = ["raw"]
        github.release = false
        cargo.publish_crates_io = true
    "#};
    let run = oxdock_harness(manifest)?;
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"demo\", \"kind\": [\"bin\"]}]}]}",
    );
    let plan = run.execute()?;
    let expected_legs: serde_json::Value = serde_json::from_str(&default_matrix(&["demo"]))?;
    assert_eq!(
        plan,
        serde_json::json!({
            "version": "9.9.9-t",
            "staging_branch": "pre-release",
            "github_release": false,
            "legs": expected_legs,
            "publish_crates_io": true,
            "first_leg_assets": [],
            "installer_variant": "",
            "installer_product": "",
            "installer_latest_base": "",
            "installer_tag_base": "",
        }),
    );
    Ok(())
}

#[cfg(feature = "markdown")]
fn oxdock_manifest(extra: &str) -> String {
    format!(
        indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"

            [workspace.metadata.release]
            {extra}"#},
        extra = extra
    )
}

/// Library-only repos resolve through OxDock's own file with no
/// script edits: no github.bins key means zero legs, and the
/// notes-only plan still carries version, branch, and toggle.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_library_only_has_no_legs() -> Result<()> {
    let run = oxdock_harness(&oxdock_manifest("cargo.publish_crates_io = true\n"))?;
    let plan = run.execute()?;
    assert_eq!(
        plan,
        serde_json::json!({
            "version": "9.9.9-t",
            "staging_branch": "pre-release",
            "github_release": true,
            "legs": [],
            "publish_crates_io": true,
            "first_leg_assets": [],
            "installer_variant": "",
            "installer_product": "",
            "installer_latest_base": "",
            "installer_tag_base": "",
        }),
    );
    Ok(())
}

/// The whole manifest surface validates at resolve, before any
/// matrix leg exists: both toggles false is a green no-op release
/// and fails, first-leg assets need a leg to ride and a regular
/// file on disk, and bad build args or an unconvertible publish
/// toggle fail here instead of mid-build or inside finalize.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_validates_full_manifest_surface() -> Result<()> {
    for extra in [
        indoc::indoc! {r#"
            github.bins = ["demo"]
            github.release = false
            cargo.publish_crates_io = false
        "#},
        indoc::indoc! {r#"
            github.bins = ["demo"]
            github.release = false
        "#},
    ] {
        let run = oxdock_harness(&oxdock_manifest(extra))?;
        let (chain, stderr) = run.execute_call_err("DO_RESOLVE", Vec::new());
        let rendered = format!("{chain}{stderr}");
        assert!(
            rendered.contains("cannot both be false"),
            "both toggles false must fail at resolve: {rendered}"
        );
    }
    let run = oxdock_harness(&oxdock_manifest(indoc::indoc! {r#"
            cargo.publish_crates_io = true
            github.first_leg_assets = ["install.sh"]
        "#}))?;
    let (chain, stderr) = run.execute_call_err("DO_RESOLVE", Vec::new());
    let rendered = format!("{chain}{stderr}");
    assert!(
        rendered.contains("requires non-empty github.bins"),
        "assets without bins must fail at resolve: {rendered}"
    );
    for directory in [false, true] {
        let run = oxdock_harness(&oxdock_manifest(indoc::indoc! {r#"
                github.bins = ["demo"]
                cargo.publish_crates_io = true
                github.first_leg_assets = ["install.sh"]
            "#}))?;
        if directory {
            let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
            setup.create_dir_all(&run.root.join("install.sh")?)?;
        }
        let (chain, stderr) = run.execute_call_err("DO_RESOLVE", Vec::new());
        let rendered = format!("{chain}{stderr}");
        assert!(
            rendered.contains("must exist as a regular file"),
            "missing or non-regular asset must fail at resolve: {rendered}"
        );
    }
    let run = oxdock_harness(&oxdock_manifest(indoc::indoc! {r#"
            github.bins = ["demo"]
            cargo.publish_crates_io = true
            cargo.build_args = ["not-a-flag"]
        "#}))?;
    let (chain, stderr) = run.execute_call_err("DO_RESOLVE", Vec::new());
    let rendered = format!("{chain}{stderr}");
    assert!(
        rendered.contains("invalid build arg"),
        "bad build args must fail at resolve: {rendered}"
    );
    let run = oxdock_harness(&oxdock_manifest(indoc::indoc! {r#"
            github.bins = ["demo"]
            cargo.publish_crates_io = "maybe"
        "#}))?;
    let (chain, stderr) = run.execute_call_err("DO_RESOLVE", Vec::new());
    let rendered = format!("{chain}{stderr}");
    assert!(
        rendered.contains("expected boolean"),
        "unconvertible publish toggle must fail at resolve: {rendered}"
    );
    let run = oxdock_harness(&oxdock_manifest(indoc::indoc! {r#"
            github.bins = ["demo"]
            cargo.publish_crates_io = true
            cargo.skip_verify = "maybe"
        "#}))?;
    let (chain, stderr) = run.execute_call_err("DO_RESOLVE", Vec::new());
    let rendered = format!("{chain}{stderr}");
    assert!(
        rendered.contains("expected boolean"),
        "unconvertible skip_verify must fail at resolve: {rendered}"
    );
    // String spellings of the toggles convert at the engine BOOL
    // binding, but the sealed gate demands native TOML booleans
    // and runs first: "true" and "false" fail DO_RESOLVE too.
    for (extra, toggle) in [
        (
            indoc::indoc! {r#"
                github.bins = ["demo"]
                cargo.publish_crates_io = "true"
            "#},
            KEY_CARGO_PUBLISH_CRATES_IO,
        ),
        (
            indoc::indoc! {r#"
                github.bins = ["demo"]
                cargo.publish_crates_io = true
                cargo.skip_verify = "false"
            "#},
            KEY_CARGO_SKIP_VERIFY,
        ),
        (
            indoc::indoc! {r#"
                github.bins = ["demo"]
                github.release = "true"
            "#},
            KEY_GITHUB_RELEASE,
        ),
    ] {
        let run = oxdock_harness(&oxdock_manifest(extra))?;
        let (chain, stderr) = run.execute_call_err("DO_RESOLVE", Vec::new());
        let rendered = format!("{chain}{stderr}");
        assert!(
            rendered.contains(&format!(
                "workspace.metadata.release.{toggle}: expected boolean"
            )),
            "string spelling of {toggle} must fail at resolve: {rendered}"
        );
    }
    Ok(())
}

/// The release schema is closed: outdated flat keys, typos, and
/// unknown group keys all fail at resolve in one diagnostic naming
/// every unknown key, before any staging or build work runs. There
/// is no alias path: yesterday's flat keys are simply unknown.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_rejects_unknown_release_keys_listing_every_unknown() -> Result<()> {
    let run = oxdock_harness(indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"

            [workspace.metadata.release]
            release_bins = ["demo"]
            release_publish_crates_io = true
            typo_key = true
            cargo.publish_arg = true
            cargo.bogus_key = true
            github.bogus_key = true
            github.release_bins = ["demo"]
        "#})?;
    let (chain, stderr) = run.execute_call_err("DO_RESOLVE", Vec::new());
    let rendered = format!("{chain}{stderr}");
    for unknown in [
        "workspace.metadata.release.release_bins",
        "workspace.metadata.release.release_publish_crates_io",
        "workspace.metadata.release.typo_key",
        "workspace.metadata.release.cargo.publish_arg",
        "workspace.metadata.release.cargo.bogus_key",
        "workspace.metadata.release.github.bogus_key",
        "workspace.metadata.release.github.release_bins",
    ] {
        assert!(
            rendered.contains(unknown),
            "one diagnostic must name every unknown key ({unknown}): {rendered}"
        );
    }
    assert!(
        run.manager.calls().is_empty(),
        "unknown keys must fail before any staging or build work"
    );
    Ok(())
}

/// ASSERT_RELEASE_SCHEMA through the library harness (no markdown
/// feature needed): workspace and single-crate package prefixes,
/// dual-table rejection, and non-table groups reported in the same
/// diagnostic as every other unknown key.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_assert_release_schema_covers_shapes() -> Result<()> {
    let run = rust_lib_harness()?;
    let workspace_unknowns = manifest_value(
        true,
        vec![
            ("release_bins", list_value(&["demo"])),
            ("cargo.bogus", oxdock_core::Value::bool(true)),
            ("github.nope", oxdock_core::Value::bool(true)),
        ],
    );
    let (chain, stderr) = run.call_err("ASSERT_RELEASE_SCHEMA", vec![workspace_unknowns]);
    let rendered = format!("{chain}{stderr}");
    for unknown in [
        "workspace.metadata.release.release_bins",
        "workspace.metadata.release.cargo.bogus",
        "workspace.metadata.release.github.nope",
    ] {
        assert!(
            rendered.contains(unknown),
            "workspace diagnostic must name {unknown}: {rendered}"
        );
    }
    let package_unknowns = manifest_value(
        false,
        vec![
            ("release_bins", list_value(&["demo"])),
            ("cargo.bogus", oxdock_core::Value::bool(true)),
        ],
    );
    let (chain, stderr) = run.call_err("ASSERT_RELEASE_SCHEMA", vec![package_unknowns]);
    let rendered = format!("{chain}{stderr}");
    for unknown in [
        "package.metadata.release.release_bins",
        "package.metadata.release.cargo.bogus",
    ] {
        assert!(
            rendered.contains(unknown),
            "package diagnostic must name {unknown}: {rendered}"
        );
    }
    assert!(
        !rendered.contains("workspace.metadata.release.release_bins"),
        "package diagnostic must not invent a workspace path: {rendered}"
    );
    use std::collections::BTreeMap;
    let empty_release = || oxdock_core::Value::map(BTreeMap::new());
    let mut ws_metadata = BTreeMap::new();
    ws_metadata.insert("release".to_string(), empty_release());
    let mut ws = BTreeMap::new();
    ws.insert("metadata".to_string(), oxdock_core::Value::map(ws_metadata));
    let mut pkg_metadata = BTreeMap::new();
    pkg_metadata.insert("release".to_string(), empty_release());
    let mut pkg = BTreeMap::new();
    pkg.insert(
        "metadata".to_string(),
        oxdock_core::Value::map(pkg_metadata),
    );
    let mut dual = BTreeMap::new();
    dual.insert("workspace".to_string(), oxdock_core::Value::map(ws));
    dual.insert("package".to_string(), oxdock_core::Value::map(pkg));
    let (chain, stderr) =
        run.call_err("ASSERT_RELEASE_SCHEMA", vec![oxdock_core::Value::map(dual)]);
    let rendered = format!("{chain}{stderr}");
    assert!(
        rendered.contains("both workspace.metadata.release and package.metadata.release"),
        "dual release tables must fail closed naming both: {rendered}"
    );
    let non_tables = manifest_value(
        true,
        vec![
            ("release_bins", list_value(&["demo"])),
            ("cargo", oxdock_core::Value::bool(true)),
            ("github", oxdock_core::Value::bool(false)),
        ],
    );
    let (chain, stderr) = run.call_err("ASSERT_RELEASE_SCHEMA", vec![non_tables]);
    let rendered = format!("{chain}{stderr}");
    // Non-table groups fail the precise MANIFEST bind naming their
    // path, before the schema validator runs: mistyped pinned
    // fields are bind errors, unknown keys stay validator errors.
    assert!(
        rendered.contains("$.workspace.metadata.release.cargo: expected MAP, got BOOL"),
        "non-table cargo must fail naming its path: {rendered}"
    );
    let wrong_type = manifest_value(false, vec![(KEY_GITHUB_BINS, str_value("demo"))]);
    let (chain, stderr) = run.call_err("ASSERT_RELEASE_SCHEMA", vec![wrong_type]);
    let rendered = format!("{chain}{stderr}");
    assert!(
        rendered.contains("$.package.metadata.release.github.bins: expected LIST, got STRING"),
        "wrong-typed value must fail naming its path: {rendered}"
    );
    // String spellings convert at the engine BOOL binding, but the
    // sealed gate demands native booleans for every toggle.
    for (key, spelling) in [
        (KEY_CARGO_PUBLISH_CRATES_IO, "true"),
        (KEY_CARGO_SKIP_VERIFY, "false"),
        (KEY_GITHUB_RELEASE, "true"),
    ] {
        let toggles = manifest_value(true, vec![(key, str_value(spelling))]);
        let (chain, stderr) = run.call_err("ASSERT_RELEASE_SCHEMA", vec![toggles]);
        let rendered = format!("{chain}{stderr}");
        assert!(
            rendered.contains(&format!(
                "workspace.metadata.release.{key}: expected boolean"
            )),
            "string spelling of {key} must fail the schema gate: {rendered}"
        );
    }
    let legal = manifest_value(
        false,
        vec![
            ("release_branch", str_value("hotfix")),
            (KEY_CARGO_SKIP_VERIFY, oxdock_core::Value::bool(true)),
            (KEY_GITHUB_BINS, list_value(&["demo"])),
            (KEY_GITHUB_RELEASE, oxdock_core::Value::bool(true)),
        ],
    );
    run.call("ASSERT_RELEASE_SCHEMA", vec![legal])?;
    Ok(())
}

/// Library harness: direct calls into the shared Rust blocks, so
/// the generic paths get coverage alongside OxDock's own
/// manifest-driven file.
struct LibRun {
    _temp: oxdock_fs::GuardedTempDir,
    root: GuardedPath,
    entry: GuardedPath,
    parsed: oxdock_parser::ParsedScript,
    io: ExecIo,
    manager: RecordingManager,
}

fn rust_lib_harness() -> Result<LibRun> {
    let text = load_script("release/helpers/rust-helpers.oxfile")?;
    let parsed =
        oxdock_core::parse_script_with_modules_and_exports(&text, oxdock_core::std_module_table())
            .map_err(|err| {
                anyhow::anyhow!("release/helpers/rust-helpers.oxfile failed to parse: {err}")
            })?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("Cargo.toml")?,
        indoc::indoc! {r#"
        [workspace]
    "#}
        .as_bytes(),
    )?;
    copy_helpers(&setup, &root)?;
    let entry = root.join(".github/scripts/release/helpers/rust-helpers.oxfile")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    Ok(LibRun {
        _temp: temp,
        root,
        entry,
        parsed,
        io,
        manager: RecordingManager::new(),
    })
}

/// Release-helper harness: direct calls into release-helpers.oxfile
/// for the staging-branch policy the contract gate and the entries
/// share.
fn rel_lib_harness() -> Result<LibRun> {
    let text = load_helper_file("release-helpers.oxfile")?;
    let parsed =
        oxdock_core::parse_script_with_modules_and_exports(&text, oxdock_core::std_module_table())
            .map_err(|err| {
                anyhow::anyhow!("release/helpers/release-helpers.oxfile failed to parse: {err}")
            })?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("Cargo.toml")?,
        indoc::indoc! {r#"
        [workspace]
    "#}
        .as_bytes(),
    )?;
    copy_helpers(&setup, &root)?;
    let entry = root.join(".github/scripts/release/helpers/release-helpers.oxfile")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let runner_tmp = root.join("runner-tmp")?.as_path().display().to_string();
    io.insert_inherit_env("RUNNER_TEMP", runner_tmp);
    io.insert_inherit_env(
        "PIPELINE_DIR",
        root.join("pipeline")?.as_path().display().to_string(),
    );
    io.insert_inherit_env("RUNNER_OS", "Linux");
    io.insert_inherit_env("RUNNER_ARCH", "X64");
    io.insert_inherit_env("PATH", "/usr/bin:/bin");
    Ok(LibRun {
        _temp: temp,
        root,
        entry,
        parsed,
        io,
        manager: RecordingManager::new(),
    })
}

/// Cargo-helper harness: direct calls into cargo-helpers.oxfile
/// for the workspace readers general CI shares.
fn cargo_lib_harness() -> Result<LibRun> {
    let text = load_cargo_helper()?;
    let parsed =
        oxdock_core::parse_script_with_modules_and_exports(&text, oxdock_core::std_module_table())
            .map_err(|err| {
                anyhow::anyhow!("helpers/cargo-helpers.oxfile failed to parse: {err}")
            })?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("Cargo.toml")?,
        indoc::indoc! {r#"
        [workspace]
    "#}
        .as_bytes(),
    )?;
    let entry = root.join(".github/scripts/helpers/cargo-helpers.oxfile")?;
    setup.create_dir_all(&entry.parent().context("parent")?)?;
    setup.write_file(&entry, text.as_bytes())?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    Ok(LibRun {
        _temp: temp,
        root,
        entry,
        parsed,
        io,
        manager: RecordingManager::new(),
    })
}

impl LibRun {
    fn call(&self, func: &str, args: Vec<oxdock_core::Value>) -> Result<serde_json::Value> {
        let fs: Box<dyn oxdock_fs::WorkspaceFs> = Box::new(PathResolver::new_guarded(
            self.root.clone(),
            self.root.clone(),
        )?);
        let (value, _) = oxdock_core::call_once(oxdock_core::CallOnceInput {
            fs,
            process: self.manager.clone(),
            pre: oxdock_core::PreRun {
                io: self.io.clone(),
                modules: Vec::new(),
                entry_file: Some(self.entry.clone()),
            },
            parsed: &self.parsed,
            func,
            args,
        })?;
        Ok(serde_json::from_str(&oxdock_core::call_result_json(
            &value,
        )?)?)
    }

    /// Failing call: returns the rendered error chain plus the
    /// captured stderr, where FAIL diagnostics print their message.
    fn call_err(&self, func: &str, args: Vec<oxdock_core::Value>) -> (String, String) {
        let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut io = self.io.clone();
        io.set_stderr(Some(buffer.clone()));
        let fs: Box<dyn oxdock_fs::WorkspaceFs> = Box::new(
            PathResolver::new_guarded(self.root.clone(), self.root.clone()).expect("fixture root"),
        );
        let err = oxdock_core::call_once(oxdock_core::CallOnceInput {
            fs,
            process: self.manager.clone(),
            pre: oxdock_core::PreRun {
                io,
                modules: Vec::new(),
                entry_file: Some(self.entry.clone()),
            },
            parsed: &self.parsed,
            func,
            args,
        })
        .expect_err("expected failure");
        (
            format!("{err:#}"),
            String::from_utf8_lossy(&buffer.lock().unwrap()).into_owned(),
        )
    }
}

/// Runner-temp release notes via the guarded fs: the file
/// DO_RESOLVE writes, read without raw std::fs. Every harness stages
/// RUNNER_TEMP under the fixture root, so the path is single-owned
/// here instead of restated per test.
fn read_runner_notes(root: &GuardedPath) -> Result<String> {
    let reader = PathResolver::new_guarded(root.clone(), root.clone())?;
    reader
        .read_to_string(
            &root
                .join("runner-tmp")?
                .join("oxdock-release/release-notes.md")?,
        )
        .map_err(|err| anyhow::anyhow!("{err}"))
}

/// Runner-temp notes digest via the guarded fs: the sibling
/// file the creation owner pins beside the notes.
fn read_runner_digest(root: &GuardedPath) -> Result<String> {
    let reader = PathResolver::new_guarded(root.clone(), root.clone())?;
    reader
        .read_to_string(
            &root
                .join("runner-tmp")?
                .join("oxdock-release/release-notes.sha256")?,
        )
        .map_err(|err| anyhow::anyhow!("{err}"))
}

fn str_value(s: &str) -> oxdock_core::Value {
    oxdock_core::Value::string(s.to_string())
}

fn list_value(items: &[&str]) -> oxdock_core::Value {
    oxdock_core::Value::list(items.iter().map(|s| str_value(s)).collect())
}

fn usage_entry_value(title: &str, command: &str) -> oxdock_core::Value {
    use std::collections::BTreeMap;
    let mut entry = BTreeMap::new();
    entry.insert("title".to_string(), str_value(title));
    entry.insert("command".to_string(), str_value(command));
    oxdock_core::Value::map(entry)
}

/// Forward slashes for engine inputs that GLOB or exact path
/// comparisons consume. GLOB returns forward slashes, so sweep
/// staging dirs and pick expectations normalize to match; call args
/// stay native (verbatim binding preserves backslashes, and Windows
/// CI must exercise the real `D:\a\_temp/...` shapes production
/// passes). Rust-side assertions keep native GuardedPaths.
fn engine_path(path: &GuardedPath) -> String {
    to_forward_slashes(&path.as_path().display().to_string())
}

/// Minimal manifest value carrying just metadata.release overrides
/// for the library tests. Dotted keys (`github.bins`,
/// `github.release`) nest under their group table; flat keys stay
/// flat. Set `workspace` false for the single-crate
/// [package.metadata.release] shape.
fn manifest_value(
    workspace: bool,
    release_keys: Vec<(&str, oxdock_core::Value)>,
) -> oxdock_core::Value {
    use std::collections::BTreeMap;
    let mut release = BTreeMap::new();
    let mut groups: BTreeMap<String, BTreeMap<String, oxdock_core::Value>> = BTreeMap::new();
    for (key, value) in release_keys {
        if let Some((group, sub)) = key.split_once('.') {
            groups
                .entry(group.to_string())
                .or_default()
                .insert(sub.to_string(), value);
        } else {
            release.insert(key.to_string(), value);
        }
    }
    for (group, subtable) in groups {
        release.insert(group, oxdock_core::Value::map(subtable));
    }
    let mut metadata = BTreeMap::new();
    metadata.insert("release".to_string(), oxdock_core::Value::map(release));
    let mut table = BTreeMap::new();
    if workspace {
        let mut ws = BTreeMap::new();
        ws.insert("metadata".to_string(), oxdock_core::Value::map(metadata));
        table.insert("workspace".to_string(), oxdock_core::Value::map(ws));
    } else {
        let mut pkg = BTreeMap::new();
        pkg.insert("metadata".to_string(), oxdock_core::Value::map(metadata));
        table.insert("package".to_string(), oxdock_core::Value::map(pkg));
    }
    oxdock_core::Value::map(table)
}

/// The library resolves bins from the manifest, lets an explicit
/// override win, deduplicates preserving order, and fails closed on
/// empty products when binaries are on.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_resolve_bins_reads_manifest_and_dedupes() -> Result<()> {
    let run = rust_lib_harness()?;
    let manifest = manifest_value(
        true,
        vec![(KEY_GITHUB_BINS, list_value(&["demo", "other"]))],
    );
    let bins = run.call(
        "RESOLVE_BINS",
        vec![
            manifest.clone(),
            str_value(""),
            oxdock_core::Value::bool(true),
        ],
    )?;
    assert_eq!(bins, serde_json::json!(["demo", "other"]));
    let bins = run.call(
        "RESOLVE_BINS",
        vec![
            manifest,
            str_value("demo demo"),
            oxdock_core::Value::bool(true),
        ],
    )?;
    assert_eq!(bins, serde_json::json!(["demo"]), "duplicate bins collapse");
    let err = run
        .call(
            "RESOLVE_BINS",
            vec![
                manifest_value(true, vec![]),
                str_value(""),
                oxdock_core::Value::bool(true),
            ],
        )
        .expect_err("empty products with binaries on must fail");
    assert!(
        format!("{err:#}").contains("EXIT requested with code 1"),
        "empty bins exit: {err:#}"
    );
    let bins = run.call(
        "RESOLVE_BINS",
        vec![
            manifest_value(true, vec![]),
            str_value(""),
            oxdock_core::Value::bool(false),
        ],
    )?;
    assert_eq!(bins, serde_json::json!([]), "binaries off resolves empty");
    for bad in ["-bad", ".lead-dot", "_lead-under"] {
        let (_, stderr) = run.call_err(
            "RESOLVE_BINS",
            vec![
                manifest_value(true, vec![]),
                str_value(bad),
                oxdock_core::Value::bool(true),
            ],
        );
        assert!(
            stderr.contains("invalid"),
            "RESOLVE_BINS({bad:?}) must fail closed: {stderr}"
        );
    }
    Ok(())
}

/// One `cargo metadata` package entry as the resolver reads it:
/// name, version, bin targets, and the publish field (`None`
/// omits the key, as older fixtures do).
fn metadata_package_value(
    name: &str,
    version: &str,
    publish: Option<oxdock_core::Value>,
    bins: &[&str],
) -> oxdock_core::Value {
    use std::collections::BTreeMap;
    let targets: Vec<oxdock_core::Value> = bins
        .iter()
        .map(|bin| {
            let mut target = BTreeMap::new();
            target.insert("name".to_string(), str_value(bin));
            target.insert("kind".to_string(), list_value(&["bin"]));
            oxdock_core::Value::map(target)
        })
        .collect();
    let mut package = BTreeMap::new();
    package.insert("name".to_string(), str_value(name));
    package.insert("version".to_string(), str_value(version));
    package.insert("targets".to_string(), oxdock_core::Value::list(targets));
    if let Some(publish) = publish {
        package.insert("publish".to_string(), publish);
    }
    oxdock_core::Value::map(package)
}

/// The Cargo resolver names the publishable package behind a
/// product (by package name or renamed bin) with its exact
/// version, reads unpublished and registry-restricted packages
/// as no Cargo coordinates, and fails closed when two packages
/// produce one product.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_resolve_installer_cargo_gates_on_publish() -> Result<()> {
    let run = rust_lib_harness()?;
    let blank = serde_json::json!({"package": "", "version": ""});
    let resolve = |run: &LibRun,
                   packages: Vec<oxdock_core::Value>,
                   product: &str|
     -> Result<serde_json::Value> {
        run.call(
            "RESOLVE_INSTALLER_CARGO",
            vec![oxdock_core::Value::list(packages), str_value(product)],
        )
    };
    // Publish null (the `cargo metadata` spelling of publishable
    // to the default registry): exact package and version.
    let got = resolve(
        &run,
        vec![metadata_package_value(
            "demo",
            "1.2.3",
            Some(oxdock_core::Value::null()),
            &["demo"],
        )],
        "demo",
    )?;
    assert_eq!(
        got,
        serde_json::json!({"package": "demo", "version": "1.2.3"})
    );
    // Renamed bin: the package name wins over the bin name, and
    // an absent publish key (older metadata) reads publishable.
    let got = resolve(
        &run,
        vec![metadata_package_value("demo-pkg", "2.0.0", None, &["demo"])],
        "demo",
    )?;
    assert_eq!(
        got,
        serde_json::json!({"package": "demo-pkg", "version": "2.0.0"}),
        "renamed bin resolves to its package"
    );
    // publish = false reads back as an empty list: no coordinates.
    let got = resolve(
        &run,
        vec![metadata_package_value(
            "demo",
            "1.2.3",
            Some(oxdock_core::Value::list(vec![])),
            &["demo"],
        )],
        "demo",
    )?;
    assert_eq!(got, blank, "publish=false must not render a Cargo block");
    // Restricted to a named registry: a bare `cargo install`
    // cannot serve it, so no coordinates either.
    let got = resolve(
        &run,
        vec![metadata_package_value(
            "demo",
            "1.2.3",
            Some(list_value(&["my-reg"])),
            &["demo"],
        )],
        "demo",
    )?;
    assert_eq!(
        got, blank,
        "registry-restricted must not render a Cargo block"
    );
    // No package produces the product: blank, not a guess.
    let got = resolve(
        &run,
        vec![metadata_package_value(
            "demo",
            "1.2.3",
            Some(oxdock_core::Value::null()),
            &["demo"],
        )],
        "other",
    )?;
    assert_eq!(got, blank, "unknown product resolves blank");
    // A library-only package named like the product has no bin
    // to install: blank, never a broken install command.
    let got = resolve(
        &run,
        vec![metadata_package_value(
            "demo",
            "1.2.3",
            Some(oxdock_core::Value::null()),
            &[],
        )],
        "demo",
    )?;
    assert_eq!(got, blank, "library-only package must not resolve");
    // The same library beside the binary package that provides
    // the product bin: only the binary package matches, with no
    // false ambiguity.
    let got = resolve(
        &run,
        vec![
            metadata_package_value("demo", "1.2.3", Some(oxdock_core::Value::null()), &[]),
            metadata_package_value(
                "demo-cli",
                "2.0.0",
                Some(oxdock_core::Value::null()),
                &["demo"],
            ),
        ],
        "demo",
    )?;
    assert_eq!(
        got,
        serde_json::json!({"package": "demo-cli", "version": "2.0.0"}),
        "library-only namesake must not collide with the bin provider"
    );
    // Two packages producing one product: fail closed naming both.
    let (_, stderr) = run.call_err(
        "RESOLVE_INSTALLER_CARGO",
        vec![
            oxdock_core::Value::list(vec![
                metadata_package_value(
                    "demo-a",
                    "1.2.3",
                    Some(oxdock_core::Value::null()),
                    &["demo"],
                ),
                metadata_package_value(
                    "demo-b",
                    "1.2.3",
                    Some(oxdock_core::Value::null()),
                    &["demo"],
                ),
            ]),
            str_value("demo"),
        ],
    );
    assert!(
        stderr.contains("multiple packages"),
        "ambiguous product must fail closed: {stderr}"
    );
    // The plural resolver names every publishable release bin
    // in bin order and skips the rest: two publishable bins
    // ride, the unpublished one does not.
    let got = run.call(
        "RESOLVE_INSTALLER_CARGOS",
        vec![
            oxdock_core::Value::list(vec![
                metadata_package_value(
                    "demo",
                    "1.2.3",
                    Some(oxdock_core::Value::null()),
                    &["demo"],
                ),
                metadata_package_value(
                    "demo-render",
                    "1.2.3",
                    Some(oxdock_core::Value::null()),
                    &["demo-render"],
                ),
                metadata_package_value(
                    "demo-secret",
                    "1.2.3",
                    Some(oxdock_core::Value::list(vec![])),
                    &["demo-secret"],
                ),
            ]),
            list_value(&["demo", "demo-render", "demo-secret"]),
        ],
    )?;
    assert_eq!(
        got,
        serde_json::json!([
            {"package": "demo", "version": "1.2.3"},
            {"package": "demo-render", "version": "1.2.3"}
        ]),
        "every publishable release bin gets its own cargo line, in bin order"
    );
    // Two bins backed by one multi-binary package resolve to
    // that package once, in first-seen order.
    let got = run.call(
        "RESOLVE_INSTALLER_CARGOS",
        vec![
            oxdock_core::Value::list(vec![metadata_package_value(
                "demo",
                "1.2.3",
                Some(oxdock_core::Value::null()),
                &["demo", "demo-helper"],
            )]),
            list_value(&["demo", "demo-helper"]),
        ],
    )?;
    assert_eq!(
        got,
        serde_json::json!([{"package": "demo", "version": "1.2.3"}]),
        "a multi-binary package named by two bins rides once"
    );
    Ok(())
}

/// The library resolves formats from the override, then the
/// manifest, else tarball; unknown or empty-when-wanted formats
/// fail closed.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_resolve_formats_defaults_and_validates() -> Result<()> {
    let run = rust_lib_harness()?;
    let manifest = manifest_value(true, vec![(KEY_GITHUB_ARTIFACTS, list_value(&["raw"]))]);
    let formats = run.call(
        "RESOLVE_FORMATS",
        vec![
            manifest.clone(),
            str_value("   "),
            oxdock_core::Value::bool(true),
        ],
    )?;
    assert_eq!(
        formats,
        serde_json::json!(["raw"]),
        "blank input falls through"
    );
    let formats = run.call(
        "RESOLVE_FORMATS",
        vec![
            manifest_value(true, vec![]),
            str_value(""),
            oxdock_core::Value::bool(true),
        ],
    )?;
    assert_eq!(
        formats,
        serde_json::json!(["tarball"]),
        "default is tarball"
    );
    let err = run
        .call(
            "RESOLVE_FORMATS",
            vec![
                manifest_value(true, vec![]),
                str_value("zip"),
                oxdock_core::Value::bool(true),
            ],
        )
        .expect_err("unknown format must fail");
    assert!(
        format!("{err:#}").contains("expected one of \"tarball\", \"raw\", got \"zip\""),
        "unknown format names the closed set: {err:#}"
    );
    let err = run
        .call(
            "RESOLVE_FORMATS",
            vec![
                manifest_value(
                    true,
                    vec![(KEY_GITHUB_ARTIFACTS, oxdock_core::Value::list(vec![]))],
                ),
                str_value(""),
                oxdock_core::Value::bool(true),
            ],
        )
        .expect_err("explicitly empty formats must fail");
    assert!(
        format!("{err:#}").contains("EXIT requested with code 1"),
        "empty formats exit: {err:#}"
    );
    Ok(())
}

/// Build args resolve from the manifest list when the key is
/// present (explicit empty means none), else the caller default;
/// deduplicated and validated as single shell-safe tokens.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_resolve_build_args_defaults_and_validates() -> Result<()> {
    let run = rust_lib_harness()?;
    let args = run.call(
        "RESOLVE_BUILD_ARGS",
        vec![
            manifest_value(true, vec![]),
            list_value(&["--all-features"]),
        ],
    )?;
    assert_eq!(
        args,
        serde_json::json!(["--all-features"]),
        "absent key falls back to the caller default"
    );
    let args = run.call(
        "RESOLVE_BUILD_ARGS",
        vec![
            manifest_value(
                true,
                vec![(KEY_CARGO_BUILD_ARGS, list_value(&["--no-default-features"]))],
            ),
            list_value(&["--all-features"]),
        ],
    )?;
    assert_eq!(
        args,
        serde_json::json!(["--no-default-features"]),
        "manifest list wins over the default"
    );
    let args = run.call(
        "RESOLVE_BUILD_ARGS",
        vec![
            manifest_value(
                true,
                vec![(KEY_CARGO_BUILD_ARGS, oxdock_core::Value::list(vec![]))],
            ),
            list_value(&["--all-features"]),
        ],
    )?;
    assert_eq!(
        args,
        serde_json::json!([]),
        "explicit empty list means no extra flags, not the default"
    );
    let args = run.call(
        "RESOLVE_BUILD_ARGS",
        vec![
            manifest_value(true, vec![]),
            list_value(&["--all-features", "--all-features"]),
        ],
    )?;
    assert_eq!(
        args,
        serde_json::json!(["--all-features"]),
        "duplicate flags collapse"
    );
    for bad in ["all-features", "--features=x;rm -rf", "-"] {
        let (_, stderr) = run.call_err(
            "RESOLVE_BUILD_ARGS",
            vec![
                manifest_value(true, vec![(KEY_CARGO_BUILD_ARGS, list_value(&[bad]))]),
                list_value(&[]),
            ],
        );
        assert!(
            stderr.contains("invalid build arg"),
            "bad token {bad:?} must fail closed: {stderr}"
        );
    }
    Ok(())
}

/// Want-bins derives from the manifest alone: absent or empty
/// github.bins means library-only (false), a declared product
/// means true, and a non-list value fails closed at the binding.
/// Both manifest shapes answer identically.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_resolve_want_bins_derives_from_manifest() -> Result<()> {
    let run = rust_lib_harness()?;
    for workspace in [true, false] {
        let got = run.call("RESOLVE_WANT_BINS", vec![manifest_value(workspace, vec![])])?;
        assert_eq!(got, serde_json::json!(false), "absent github.bins");
        let got = run.call(
            "RESOLVE_WANT_BINS",
            vec![manifest_value(
                workspace,
                vec![(KEY_GITHUB_BINS, oxdock_core::Value::list(vec![]))],
            )],
        )?;
        assert_eq!(got, serde_json::json!(false), "empty github.bins");
        let got = run.call(
            "RESOLVE_WANT_BINS",
            vec![manifest_value(
                workspace,
                vec![(KEY_GITHUB_BINS, list_value(&["demo"]))],
            )],
        )?;
        assert_eq!(got, serde_json::json!(true), "declared github.bins");
        let (chain, stderr) = run.call_err(
            "RESOLVE_WANT_BINS",
            vec![manifest_value(
                workspace,
                vec![(KEY_GITHUB_BINS, str_value("demo"))],
            )],
        );
        let rendered = format!("{chain}{stderr}");
        assert!(
            rendered.contains("LIST") || rendered.contains("EXIT requested"),
            "non-list github.bins must fail closed: {rendered}"
        );
    }
    Ok(())
}

/// First-leg assets resolve from the manifest list, else none;
/// traversal, absolute, and backslash paths fail closed, and two
/// paths sharing one basename fail (staging flattens names). The
/// first-leg name derives from the same lists BUILD_LEGS consumes.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_resolve_first_leg_assets_defaults_and_validates() -> Result<()> {
    let run = rust_lib_harness()?;
    let assets = run.call(
        "RESOLVE_FIRST_LEG_ASSETS",
        vec![manifest_value(true, vec![])],
    )?;
    assert_eq!(assets, serde_json::json!([]), "absent key stages nothing");
    let assets = run.call(
        "RESOLVE_FIRST_LEG_ASSETS",
        vec![manifest_value(
            true,
            vec![(
                KEY_GITHUB_FIRST_LEG_ASSETS,
                list_value(&["install.sh", "extras/NOTICE.txt"]),
            )],
        )],
    )?;
    assert_eq!(
        assets,
        serde_json::json!(["install.sh", "extras/NOTICE.txt"])
    );
    for bad in [
        "../evil.sh",
        "/abs.sh",
        "a\\b.sh",
        ".hidden.sh",
        "",
        "a//b.sh",
        "a/../b.sh",
    ] {
        let (_, stderr) = run.call_err(
            "RESOLVE_FIRST_LEG_ASSETS",
            vec![manifest_value(
                true,
                vec![(KEY_GITHUB_FIRST_LEG_ASSETS, list_value(&[bad]))],
            )],
        );
        assert!(
            stderr.contains("invalid first-leg asset path"),
            "bad path {bad:?} must fail closed: {stderr}"
        );
    }
    // Basenames re-validate through the sweep's single-owner name
    // rule at resolve: reserved and ".."-holding names fail here.
    for (bad, needle) in [
        ("SHA256SUMS", "reserved filename"),
        ("extras/SHA256SUMS", "reserved filename"),
        ("extras/foo..bar", "non-bare filename"),
    ] {
        let (_, stderr) = run.call_err(
            "RESOLVE_FIRST_LEG_ASSETS",
            vec![manifest_value(
                true,
                vec![(KEY_GITHUB_FIRST_LEG_ASSETS, list_value(&[bad]))],
            )],
        );
        assert!(
            stderr.contains(needle),
            "reserved or traversal basename {bad:?} must fail closed: {stderr}"
        );
    }
    let (_, stderr) = run.call_err(
        "RESOLVE_FIRST_LEG_ASSETS",
        vec![manifest_value(
            true,
            vec![(
                KEY_GITHUB_FIRST_LEG_ASSETS,
                list_value(&["a/NOTICE", "b/NOTICE"]),
            )],
        )],
    );
    assert!(
        stderr.contains("duplicate first-leg asset basename"),
        "colliding basenames must fail closed: {stderr}"
    );
    let first = run.call(
        "FIRST_LEG_NAME",
        vec![
            list_value(&["demo", "demo-two"]),
            list_value(&[
                "x86_64-unknown-linux-musl@ubuntu-latest",
                "aarch64-apple-darwin@macos-latest",
            ]),
        ],
    )?;
    assert_eq!(first, serde_json::json!("demo-x86_64-unknown-linux-musl"));
    Ok(())
}

/// Publish is opt-in (absent key means off, so a repo that never
/// set it can never publish by accident); the GitHub release is
/// on by default. Values ride the engine `BOOL` binding: string
/// spellings convert, unconvertible values fail closed there.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_resolve_toggles_default_and_typecheck() -> Result<()> {
    let run = rust_lib_harness()?;
    let publish_off = run.call(
        FN_RESOLVE_PUBLISH_CRATES_IO,
        vec![manifest_value(true, vec![])],
    )?;
    assert_eq!(
        publish_off,
        serde_json::json!(false),
        "absent publish key defaults off"
    );
    for (given, want) in [(true, true), (false, false)] {
        let got = run.call(
            FN_RESOLVE_PUBLISH_CRATES_IO,
            vec![manifest_value(
                true,
                vec![(KEY_CARGO_PUBLISH_CRATES_IO, oxdock_core::Value::bool(given))],
            )],
        )?;
        assert_eq!(got, serde_json::json!(want), "explicit publish={given}");
    }
    let release_on = run.call(
        FN_RESOLVE_GITHUB_RELEASE,
        vec![manifest_value(true, vec![])],
    )?;
    assert_eq!(
        release_on,
        serde_json::json!(true),
        "absent github_release key defaults on"
    );
    for (given, want) in [(true, true), (false, false)] {
        let got = run.call(
            FN_RESOLVE_GITHUB_RELEASE,
            vec![manifest_value(
                true,
                vec![(KEY_GITHUB_RELEASE, oxdock_core::Value::bool(given))],
            )],
        )?;
        assert_eq!(
            got,
            serde_json::json!(want),
            "explicit github_release={given}"
        );
    }
    let skip_off = run.call(FN_RESOLVE_SKIP_VERIFY, vec![manifest_value(true, vec![])])?;
    assert_eq!(
        skip_off,
        serde_json::json!(false),
        "absent skip_verify key defaults off (cargo verifies)"
    );
    for (given, want) in [(true, true), (false, false)] {
        let got = run.call(
            FN_RESOLVE_SKIP_VERIFY,
            vec![manifest_value(
                true,
                vec![(KEY_CARGO_SKIP_VERIFY, oxdock_core::Value::bool(given))],
            )],
        )?;
        assert_eq!(got, serde_json::json!(want), "explicit skip_verify={given}");
    }
    // String spellings ride the same engine BOOL binding every
    // typed BOOL parameter uses; unconvertible values fail there.
    for (func, key, given, want) in [
        (
            FN_RESOLVE_PUBLISH_CRATES_IO,
            KEY_CARGO_PUBLISH_CRATES_IO,
            "true",
            true,
        ),
        (
            FN_RESOLVE_GITHUB_RELEASE,
            KEY_GITHUB_RELEASE,
            "false",
            false,
        ),
        (FN_RESOLVE_SKIP_VERIFY, KEY_CARGO_SKIP_VERIFY, "true", true),
    ] {
        let got = run.call(
            func,
            vec![manifest_value(true, vec![(key, str_value(given))])],
        )?;
        assert_eq!(
            got,
            serde_json::json!(want),
            "{func} string {given:?} converts through the BOOL binding"
        );
        let (chain, stderr) = run.call_err(
            func,
            vec![manifest_value(true, vec![(key, str_value("maybe"))])],
        );
        let rendered = format!("{chain}{stderr}");
        assert!(
            rendered.contains("BOOL") || rendered.contains("EXIT requested"),
            "{func} with an unconvertible value must fail closed: {rendered}"
        );
    }
    Ok(())
}

/// Installer product: first bin by default, explicit wins.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_resolve_installer_product_defaults_to_first_bin() -> Result<()> {
    let run = rust_lib_harness()?;
    let bins = || list_value(&["oxdock", "oxdock-render"]);
    for variant in ["generic", "oxdock"] {
        let got = run.call(
            "RESOLVE_INSTALLER_PRODUCT",
            vec![manifest_value(true, vec![]), bins(), str_value(variant)],
        )?;
        assert_eq!(
            got,
            serde_json::json!("oxdock"),
            "{variant} defaults to the first bin of many"
        );
    }
    let got = run.call(
        "RESOLVE_INSTALLER_PRODUCT",
        vec![
            manifest_value(
                true,
                vec![(KEY_GITHUB_INSTALLER_PRODUCT, str_value("oxdock-render"))],
            ),
            bins(),
            str_value("generic"),
        ],
    )?;
    assert_eq!(
        got,
        serde_json::json!("oxdock-render"),
        "explicit product wins over the first bin"
    );
    let got = run.call(
        "RESOLVE_INSTALLER_PRODUCT",
        vec![
            manifest_value(
                true,
                vec![(KEY_GITHUB_INSTALLER_PRODUCT, str_value("custom"))],
            ),
            list_value(&[]),
            str_value("generic"),
        ],
    )?;
    assert_eq!(
        got,
        serde_json::json!("custom"),
        "explicit product with no bins resolved names the product alone"
    );
    let (chain, stderr) = run.call_err(
        "RESOLVE_INSTALLER_PRODUCT",
        vec![
            manifest_value(
                true,
                vec![(KEY_GITHUB_INSTALLER_PRODUCT, str_value("oxdock-render"))],
            ),
            bins(),
            str_value("oxdock"),
        ],
    );
    let rendered = format!("{chain}{stderr}");
    assert!(
        rendered.contains("only ships product oxdock"),
        "oxdock variant rejects a foreign product: {rendered}"
    );
    let (chain, stderr) = run.call_err(
        "RESOLVE_INSTALLER_PRODUCT",
        vec![
            manifest_value(true, vec![]),
            list_value(&[]),
            str_value("generic"),
        ],
    );
    let rendered = format!("{chain}{stderr}");
    assert!(
        rendered.contains("no release bins"),
        "no bins and no explicit product fails closed: {rendered}"
    );
    let (chain, stderr) = run.call_err(
        "RESOLVE_INSTALLER_PRODUCT",
        vec![
            manifest_value(true, vec![(KEY_GITHUB_INSTALLER_PRODUCT, str_value("  "))]),
            bins(),
            str_value("generic"),
        ],
    );
    let rendered = format!("{chain}{stderr}");
    assert!(
        rendered.contains("set but blank"),
        "blank explicit product fails closed: {rendered}"
    );
    Ok(())
}

/// Raw with a multi-binary product fails at resolve, before the
/// matrix burns any time: raw names one file per binary.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_assert_raw_compatible_fails_multi_bin() -> Result<()> {
    let run = rust_lib_harness()?;
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"demo\", \"kind\": [\"bin\"]}, {\"name\": \"demo-child\", \"kind\": [\"bin\"]}]}]}",
    );
    let err = run
        .call(
            "ASSERT_RAW_COMPATIBLE",
            vec![
                list_value(&["demo"]),
                list_value(&["raw"]),
                oxdock_core::Value::bool(true),
            ],
        )
        .expect_err("raw multi-bin must fail resolution");
    assert!(
        format!("{err:#}").contains("EXIT requested with code 1"),
        "raw multi-bin exits: {err:#}"
    );
    Ok(())
}

/// Legs build one entry per product and canonical triple@os spec,
/// carrying the runner the build job fans out over.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_build_legs_types_legs() -> Result<()> {
    let run = rust_lib_harness()?;
    let legs = run.call(
        "BUILD_LEGS",
        vec![
            list_value(&["demo"]),
            list_value(&["x86_64-unknown-linux-musl@ubuntu-latest"]),
            oxdock_core::Value::bool(true),
        ],
    )?;
    assert_eq!(
        legs,
        serde_json::json!([{"name":"demo-x86_64-unknown-linux-musl","os":"ubuntu-latest","bin":"demo","target":"x86_64-unknown-linux-musl","exe":""}]),
    );
    let legs = run.call(
        "BUILD_LEGS",
        vec![
            list_value(&["demo"]),
            list_value(&["x86_64-unknown-linux-musl@ubuntu-latest"]),
            oxdock_core::Value::bool(false),
        ],
    )?;
    assert_eq!(legs, serde_json::json!([]), "binaries off builds no legs");
    let tarball = run.call(
        "HAS_TARBALL",
        vec![list_value(&["tarball"]), oxdock_core::Value::bool(true)],
    )?;
    assert_eq!(tarball, serde_json::json!(true));
    let raw_only = run.call(
        "HAS_TARBALL",
        vec![list_value(&["raw"]), oxdock_core::Value::bool(true)],
    )?;
    assert_eq!(raw_only, serde_json::json!(false));
    Ok(())
}

/// The build phase compiles one leg and writes target-qualified
/// release files into the per-leg out dir. Toolchain installs and
/// the cargo build are recorded, never spawned; staging and packing
/// hit the real fixture tree.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_build_packs_one_leg_into_artifact_out() -> Result<()> {
    let run = oxdock_harness(&manifest_with_bins("\"demo\""))?;
    let root = run.root.clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(&root.join("install.sh")?, b"sh")?;
    setup.write_file(&root.join("install.ps1")?, b"ps1")?;
    setup.write_file(&root.join("install.oxfile")?, b"oxfile")?;
    let target = "x86_64-unknown-linux-musl";
    let bin_path = root.join(&format!("target/{target}/release/demo"))?;
    setup.create_dir_all(&bin_path.parent().context("parent")?)?;
    setup.write_file(&bin_path, b"bin-a")?;
    let out = root.join("target/artifacts")?;
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"demo\", \"kind\": [\"bin\"]}]}]}",
    );
    run.execute_call(
        "DO_BUILD",
        vec![
            oxdock_core::Value::string("{\"name\":\"demo-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\",\"bin\":\"demo\",\"target\":\"x86_64-unknown-linux-musl\",\"exe\":\"\"}".to_string()),
            oxdock_core::Value::string(out.as_path().display().to_string()),
        ],
    )?;
    let reader = PathResolver::new_guarded(root.clone(), root.clone())?;
    let packed =
        reader.read_file(&root.join("target/artifacts/demo-x86_64-unknown-linux-musl.tar.gz")?)?;
    assert!(!packed.is_empty(), "the leg tarball is packed");
    let binding = run.manager.calls();
    let argv: Vec<String> = binding
        .iter()
        .filter_map(|call| match call {
            Call::Argv(args) => Some(args.join(" ")),
            Call::Shell(_) => None,
        })
        .collect();
    let shells: Vec<String> = binding
        .iter()
        .filter_map(|call| match call {
            Call::Shell(script) => Some(script.clone()),
            Call::Argv(_) => None,
        })
        .collect();
    assert!(
        argv.iter().any(|s| s.contains("rustup target add")),
        "the leg installs its target via argv (no shell quoting drift): {argv:?}"
    );
    // RUN $argv spawns direct argv (#481): the cargo invocation is
    // recorded as exact argv words (triple, package, caller-passed
    // flags), and no shell call carries cargo build.
    let argv_calls: Vec<Vec<String>> = binding
        .iter()
        .filter_map(|call| match call {
            Call::Argv(args) => Some(args.clone()),
            Call::Shell(_) => None,
        })
        .collect();
    let expected: Vec<String> = [
        "cargo",
        "build",
        "--release",
        "--target",
        "x86_64-unknown-linux-musl",
        "-p",
        "demo",
        "--all-features",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert!(
        argv_calls.contains(&expected),
        "the leg compiles via direct argv: {argv_calls:?}"
    );
    assert!(
        !shells.iter().any(|s| s.contains("cargo build")),
        "cargo build must not ride the shell: {shells:?}"
    );
    Ok(())
}

/// Generated installers ride the first matrix leg: DO_BUILD on
/// the bins-and-targets-derived first leg runs the pipeline
/// checkout's oxdock-installer crate with the manifest-derived
/// repo, product, variant, and version, while any other leg
/// generates nothing. No installer files exist in the fixture
/// checkout: generation never copies committed stubs. The leg
/// name comes from the same two lists that build the matrix, so
/// reordering products or targets renames the gate automatically.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_build_installer_leg_generates_scripts() -> Result<()> {
    let run = oxdock_harness(indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"
            repository = "https://github.com/acme/demo"

            [workspace.metadata.release]
            github.bins = ["oxdock", "oxdock-render"]
            cargo.publish_crates_io = true
            github.installer_variant = "oxdock"
        "#})?;
    let root = run.root.clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    let target = "x86_64-unknown-linux-musl";
    for bin in ["oxdock", "oxdock-render"] {
        let bin_path = root.join(&format!("target/{target}/release/{bin}"))?;
        setup.create_dir_all(&bin_path.parent().context("parent")?)?;
        setup.write_file(&bin_path, b"bin-a")?;
    }
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"oxdock\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"oxdock\", \"kind\": [\"bin\"]}]}, {\"name\": \"oxdock-render\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"oxdock-render\", \"kind\": [\"bin\"]}]}]}",
    );
    let first_leg = "{\"name\":\"oxdock-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\",\"bin\":\"oxdock\",\"target\":\"x86_64-unknown-linux-musl\",\"exe\":\"\"}";
    let other_leg = "{\"name\":\"oxdock-render-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\",\"bin\":\"oxdock-render\",\"target\":\"x86_64-unknown-linux-musl\",\"exe\":\"\"}";
    let first_out = root.join("target/artifacts-installer")?;
    let other_out = root.join("target/artifacts-plain")?;
    for (leg, out) in [(first_leg, &first_out), (other_leg, &other_out)] {
        run.execute_call(
            "DO_BUILD",
            vec![
                oxdock_core::Value::string(leg.to_string()),
                oxdock_core::Value::string(out.as_path().display().to_string()),
            ],
        )?;
    }
    // Exactly one generation runs, on the first leg, with the
    // manifest-derived coordinates verbatim: bases derived from
    // the https repository URL, product the first bin, version
    // the manifest version, output the first leg's out dir.
    let pipeline = engine_path(&root.join("pipeline")?);
    let runner_tmp = engine_path(&root.join("runner-tmp")?);
    let expected = vec![
        "cargo".to_string(),
        "run".to_string(),
        "--quiet".to_string(),
        "--locked".to_string(),
        "--target-dir".to_string(),
        format!("{runner_tmp}/oxdock-installer-target"),
        "--manifest-path".to_string(),
        format!("{pipeline}/Cargo.toml"),
        "-p".to_string(),
        "oxdock-installer".to_string(),
        "--".to_string(),
        "--product".to_string(),
        "oxdock".to_string(),
        "--variant".to_string(),
        "oxdock".to_string(),
        "--latest-base".to_string(),
        "https://github.com/acme/demo/releases/latest/download".to_string(),
        "--tag-base".to_string(),
        "https://github.com/acme/demo/releases/download".to_string(),
        "--pinned-version".to_string(),
        "9.9.9-t".to_string(),
        "--cargo-installs".to_string(),
        "oxdock@9.9.9-t,oxdock-render@9.9.9-t".to_string(),
        "--bins".to_string(),
        "oxdock,oxdock-render".to_string(),
        "--out-dir".to_string(),
        engine_path(&first_out),
        "--instructions-out-dir".to_string(),
        engine_path(&first_out),
        "--targets".to_string(),
        "x86_64-unknown-linux-musl,aarch64-unknown-linux-musl,aarch64-apple-darwin,x86_64-pc-windows-msvc,aarch64-pc-windows-msvc"
            .to_string(),
    ];
    // A literal argv records each element separately: assert the
    // structured argv so element boundaries are part of the proof.
    let generations: Vec<Vec<String>> = run
        .manager
        .calls()
        .iter()
        .filter_map(|call| match call {
            Call::Argv(args)
                if args
                    .windows(2)
                    .any(|pair| pair[0] == "-p" && pair[1] == "oxdock-installer") =>
            {
                Some(args.clone())
            }
            _ => None,
        })
        .collect();
    // PATH_JOIN renders native separators: compare slash-normalized
    // so the proof pins elements and coordinates, not the separator.
    let generations: Vec<Vec<String>> = generations
        .into_iter()
        .map(|args| {
            args.iter()
                .map(|arg| to_forward_slashes(arg))
                .collect::<Vec<String>>()
        })
        .collect();
    assert_eq!(
        generations,
        [expected],
        "only the first leg generates, with the exact cargo invocation"
    );
    // Caller cargo/rust overrides stay unset for the generation
    // build: an ENV KEY= scrub would pass empty values real
    // cargo and rustup reject, so absence is the scrub.
    let calls = run.manager.calls();
    let envs = run.manager.call_envs();
    let generation_envs: Vec<_> = calls
        .iter()
        .zip(envs.iter())
        .filter_map(|(call, staged)| match call {
            Call::Argv(args)
                if args
                    .windows(2)
                    .any(|pair| pair[0] == "-p" && pair[1] == "oxdock-installer") =>
            {
                Some(staged.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        generation_envs.len(),
        generations.len(),
        "every generation invocation must stage an env"
    );
    for key in [
        "CARGO_BUILD_TARGET",
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "RUSTUP_TOOLCHAIN",
    ] {
        assert!(
            generation_envs.iter().all(|env| !env.contains_key(key)),
            "generation must leave {key} unset, never empty"
        );
    }
    Ok(())
}

/// The generic variant generates through the same first-leg
/// path with bases derived from a non-GitHub ssh repository:
/// no host is assumed, no repo slug or pinned version rides the
/// invocation, and resolve accepts the derivation whole.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_build_generic_installer_derives_bases_from_any_host() -> Result<()> {
    let run = oxdock_harness(indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"
            repository = "git@git.example.com:/acme/demo.git"

            [workspace.metadata.release]
            github.bins = ["demo"]
            cargo.publish_crates_io = true
            github.installer_variant = "generic"
        "#})?;
    // Resolve composes the final notes now: it reads cargo
    // metadata for the Cargo pairs and runs the installer
    // crate for the previewed section, both before the build.
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"demo\", \"kind\": [\"bin\"]}]}]}",
    );
    run.simulate_installer_stdout("## Install\n\nFixture install section.\n");
    let plan = run.execute()?;
    assert_eq!(
        plan.get("version"),
        Some(&serde_json::json!("9.9.9-t")),
        "generic resolve accepts the ssh repository derivation"
    );
    let root = run.root.clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    let bin_path = root.join("target/x86_64-unknown-linux-musl/release/demo")?;
    setup.create_dir_all(&bin_path.parent().context("parent")?)?;
    setup.write_file(&bin_path, b"bin-a")?;
    let out = root.join("target/artifacts generic")?;
    run.execute_call(
        "DO_BUILD",
        vec![
            oxdock_core::Value::string(
                "{\"name\":\"demo-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\",\"bin\":\"demo\",\"target\":\"x86_64-unknown-linux-musl\",\"exe\":\"\"}"
                    .to_string(),
            ),
            oxdock_core::Value::string(out.as_path().display().to_string()),
        ],
    )?;
    // A literal argv records each element separately: assert
    // structured flag/value pairs, including the spaced out-dir
    // as a single element.
    let generations: Vec<Vec<String>> = run
        .manager
        .calls()
        .iter()
        .filter_map(|call| match call {
            Call::Argv(args)
                if args
                    .windows(2)
                    .any(|pair| pair[0] == "-p" && pair[1] == "oxdock-installer") =>
            {
                Some(args.clone())
            }
            _ => None,
        })
        .collect();
    let out_display = out.as_path().display().to_string();
    // Two generations ran: the resolve preview in print mode,
    // and this build leg into its out dir.
    let preview_generations: Vec<&Vec<String>> = generations
        .iter()
        .filter(|argv| argv.iter().any(|arg| arg == "--print-instructions"))
        .collect();
    assert_eq!(
        preview_generations.len(),
        1,
        "resolve previews exactly one install section: {generations:?}"
    );
    assert!(
        preview_generations[0]
            .windows(2)
            .any(|pair| { pair[0] == "--cargo-installs" && pair[1] == "demo@9.9.9-t" }),
        "resolve preview carries the publishable Cargo pairs: {:?}",
        preview_generations[0]
    );
    let build_generations: Vec<&Vec<String>> = generations
        .iter()
        .filter(|argv| {
            argv.windows(2)
                .any(|pair| pair[0] == "--out-dir" && pair[1] == out_display)
        })
        .collect();
    assert_eq!(
        build_generations.len(),
        1,
        "one build-leg generation besides the resolve preview: {generations:?}"
    );
    let argv = build_generations[0];
    let has_pair = |flag: &str, value: &str| {
        argv.windows(2)
            .any(|pair| pair[0] == flag && pair[1] == value)
    };
    for (flag, value) in [
        (
            "--latest-base",
            "https://git.example.com/acme/demo/releases/latest/download",
        ),
        (
            "--tag-base",
            "https://git.example.com/acme/demo/releases/download",
        ),
        ("--product", "demo"),
        ("--variant", "generic"),
        ("--pinned-version", "9.9.9-t"),
        ("--cargo-installs", "demo@9.9.9-t"),
        ("--out-dir", out_display.as_str()),
        ("--instructions-out-dir", out_display.as_str()),
        (
            "--targets",
            "x86_64-unknown-linux-musl,aarch64-unknown-linux-musl,aarch64-apple-darwin,x86_64-pc-windows-msvc,aarch64-pc-windows-msvc",
        ),
    ] {
        assert!(
            has_pair(flag, value),
            "argv must carry {flag} {value} as a pair: {argv:?}"
        );
    }
    assert!(
        !argv.iter().any(|arg| arg == "--repo"),
        "generic argv must not carry --repo: {argv:?}"
    );
    assert!(
        !argv.iter().any(|arg| arg.contains("github.com")),
        "generic argv must not carry a github.com host: {argv:?}"
    );
    Ok(())
}

/// A GitHub-only release (`cargo.publish_crates_io = false`)
/// never publishes, so generation receives the blank Cargo installs flag
/// even when the package itself is publishable: the instructions
/// must not advertise an install version that will not exist.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_build_skips_cargo_block_when_crates_io_publish_is_off() -> Result<()> {
    let run = oxdock_harness(indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"
            repository = "https://github.com/acme/demo"

            [workspace.metadata.release]
            github.bins = ["demo"]
            cargo.publish_crates_io = false
            github.installer_variant = "generic"
        "#})?;
    let root = run.root.clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    let bin_path = root.join("target/x86_64-unknown-linux-musl/release/demo")?;
    setup.create_dir_all(&bin_path.parent().context("parent")?)?;
    setup.write_file(&bin_path, b"bin-a")?;
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo\", \"version\": \"9.9.9-t\", \"publish\": null, \"targets\": [{\"name\": \"demo\", \"kind\": [\"bin\"]}]}]}",
    );
    let out = root.join("target/artifacts")?;
    run.execute_call(
        "DO_BUILD",
        vec![
            oxdock_core::Value::string(
                "{\"name\":\"demo-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\",\"bin\":\"demo\",\"target\":\"x86_64-unknown-linux-musl\",\"exe\":\"\"}"
                    .to_string(),
            ),
            oxdock_core::Value::string(out.as_path().display().to_string()),
        ],
    )?;
    let generations: Vec<Vec<String>> = run
        .manager
        .calls()
        .iter()
        .filter_map(|call| match call {
            Call::Argv(args)
                if args
                    .windows(2)
                    .any(|pair| pair[0] == "-p" && pair[1] == "oxdock-installer") =>
            {
                Some(args.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(generations.len(), 1, "one generation: {generations:?}");
    let argv = &generations[0];
    let has_pair = |flag: &str, value: &str| {
        argv.windows(2)
            .any(|pair| pair[0] == flag && pair[1] == value)
    };
    assert!(
        has_pair("--cargo-installs", ""),
        "publish off must pass the blank cargo installs flag: {argv:?}"
    );
    assert!(
        !has_pair("--cargo-installs", "demo@9.9.9-t"),
        "publish off must not advertise a crates.io install: {argv:?}"
    );
    Ok(())
}

/// The installer config fails closed on a blank variant: the
/// config variant is `ACTIVE_INSTALLER_VARIANT`-typed, so `""`
/// (the no-scripts sentinel) can never bind into an active
/// config and reach the installer CLI. Callers guard the
/// sentinel before constructing a config.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn rust_lib_generate_install_instructions_rejects_blank_variant() -> Result<()> {
    use std::collections::BTreeMap;
    let run = rust_lib_harness()?;
    let mut config = BTreeMap::new();
    config.insert("variant".to_string(), str_value(""));
    config.insert("product".to_string(), str_value("demo"));
    config.insert(
        "latest_base".to_string(),
        str_value("https://example.com/latest"),
    );
    config.insert(
        "tag_base".to_string(),
        str_value("https://example.com/tags"),
    );
    config.insert("version".to_string(), str_value("9.9.9-t"));
    let (err, stderr) = run.call_err(
        "GENERATE_INSTALL_INSTRUCTIONS",
        vec![
            oxdock_core::Value::map(config),
            list_value(&["x86_64-unknown-linux-musl"]),
        ],
    );
    let rendered = format!("{err}\n{stderr}");
    assert!(
        rendered.contains("expected one of \"generic\", \"oxdock\", got \"\""),
        "blank variant must fail the active-set bind naming the set: {rendered}"
    );
    Ok(())
}

/// Installer configuration validates whole at resolve: an
/// unknown variant, generation without bins or without the
/// tarball format the scripts download, and a repository the
/// bases cannot derive from each fail naming the fix, before
/// any leg spins up.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_rejects_invalid_installer_config() -> Result<()> {
    let cases: &[(&str, &str)] = &[
        (
            indoc::indoc! {r#"
                [workspace]
                [workspace.package]
                version = "9.9.9-t"
                repository = "https://example.com/acme/demo"

                [workspace.metadata.release]
                github.bins = ["demo"]
                github.installer_variant = "plain"
            "#},
            "invalid github.installer_variant 'plain' (want generic or oxdock, or remove the key to ship no installer scripts)",
        ),
        (
            indoc::indoc! {r#"
                [workspace]
                [workspace.package]
                version = "9.9.9-t"
                repository = "https://example.com/acme/demo"

                [workspace.metadata.release]
                github.installer_variant = "generic"
            "#},
            "github.installer_variant requires non-empty github.bins",
        ),
        (
            indoc::indoc! {r#"
                [workspace]
                [workspace.package]
                version = "9.9.9-t"
                repository = "https://example.com/acme/demo"

                [workspace.metadata.release]
                github.bins = ["demo"]
                github.artifacts = ["raw"]
                github.installer_variant = "generic"
            "#},
            "github.installer_variant requires the tarball format",
        ),
        (
            indoc::indoc! {r#"
                [workspace]
                [workspace.package]
                version = "9.9.9-t"

                [workspace.metadata.release]
                github.bins = ["demo"]
                github.installer_variant = "generic"
            "#},
            "cannot derive installer bases from repository ''",
        ),
        (
            indoc::indoc! {r#"
                [workspace]
                [workspace.package]
                version = "9.9.9-t"
                repository = "https://example.com"

                [workspace.metadata.release]
                github.bins = ["demo"]
                github.installer_variant = "generic"
            "#},
            "cannot derive installer bases from repository 'https://example.com'",
        ),
        (
            indoc::indoc! {r#"
                [workspace]
                [workspace.package]
                version = "9.9.9-t"
                repository = "https://example.com/acme/demo"

                [workspace.metadata.release]
                github.bins = ["demo"]
                github.installer_variant = "generic"
                github.installer_latest_base = "https://example.com/$(evil)/latest"
            "#},
            "invalid installer latest base",
        ),
    ];
    for (manifest, needle) in cases {
        let run = oxdock_harness(manifest)?;
        let (chain, stderr) = run.execute_call_err("DO_RESOLVE", Vec::new());
        let rendered = format!("{chain}\n{stderr}");
        assert!(
            rendered.contains(needle),
            "manifest {manifest:?} must fail naming {needle:?}: {rendered}"
        );
    }
    Ok(())
}

/// A declared first-leg asset colliding with a generated
/// installer name fails at resolve, before any leg compiles,
/// naming the generation ownership instead of dying mid-build.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_rejects_installer_name_collisions() -> Result<()> {
    for generated in ["install.sh", "INSTALL.md", "installers.json"] {
        let manifest = format!(
            indoc::indoc! {r#"
                [workspace]
                [workspace.package]
                version = "9.9.9-t"
                repository = "https://example.com/acme/demo"

                [workspace.metadata.release]
                github.bins = ["demo"]
                github.first_leg_assets = ["{generated}"]
                github.installer_variant = "generic"
            "#},
            generated = generated
        );
        let run = oxdock_harness(&manifest)?;
        let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
        setup.write_file(&run.root.join(generated)?, b"x")?;
        let (chain, stderr) = run.execute_call_err("DO_RESOLVE", Vec::new());
        let rendered = format!("{chain}\n{stderr}");
        assert!(
            rendered.contains(&format!("collides with generated installer '{generated}'")),
            "{generated} collision must fail at resolve naming generation ownership: {rendered}"
        );
    }
    Ok(())
}

/// Resolve encodes the declared extras into the plan: the
/// first-leg asset list as written and the fully resolved
/// installer coordinates (derived bases, defaulted product), so
/// the contract preview shows what the build leg will stage and
/// generate before any leg runs.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_encodes_declared_extras_into_plan() -> Result<()> {
    let run = oxdock_harness(indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"
            repository = "https://example.com/acme/demo"

            [workspace.metadata.release]
            github.bins = ["demo"]
            github.first_leg_assets = ["NOTICE.txt", "extras/demo.bash"]
            github.installer_variant = "generic"
        "#})?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.write_file(&run.root.join("NOTICE.txt")?, b"notice")?;
    setup.create_dir_all(&run.root.join("extras")?)?;
    setup.write_file(&run.root.join("extras/demo.bash")?, b"bash")?;
    run.simulate_installer_stdout("## Install\n\nFixture install section.\n");
    let plan = run.execute()?;
    assert_eq!(
        plan,
        serde_json::json!({
            "version": "9.9.9-t",
            "staging_branch": "pre-release",
            "github_release": true,
            "legs": serde_json::from_str::<serde_json::Value>(&default_matrix(&["demo"]))?,
            "publish_crates_io": false,
            "first_leg_assets": ["NOTICE.txt", "extras/demo.bash"],
            "installer_variant": "generic",
            "installer_product": "demo",
            "installer_latest_base": "https://example.com/acme/demo/releases/latest/download",
            "installer_tag_base": "https://example.com/acme/demo/releases/download",
        }),
    );
    Ok(())
}

/// Resolve prepends the install section, pins the digest,
/// and generates exactly once in print mode after bootstrap.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_composes_install_section_and_pins_digest() -> Result<()> {
    let run = oxdock_harness(indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"
            repository = "https://github.com/acme/demo"

            [workspace.metadata.release]
            github.bins = ["demo"]
            cargo.publish_crates_io = true
            github.installer_variant = "generic"
        "#})?;
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"demo\", \"kind\": [\"bin\"]}]}]}",
    );
    let cfg = oxdock_installer::InstallerConfig {
        latest_base: "https://github.com/acme/demo/releases/latest/download".to_string(),
        tag_base: "https://github.com/acme/demo/releases/download".to_string(),
        product: "demo".to_string(),
        variant: oxdock_installer::Variant::Generic,
        pinned_version: Some("9.9.9-t".to_string()),
        cargo_installs: vec![("demo".to_string(), "9.9.9-t".to_string())],
        bins: vec!["demo".to_string()],
    };
    let install_md =
        cfg.render_install_instructions(&["x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"])?;
    run.simulate_installer_stdout(&install_md);
    let plan = run.execute()?;
    assert_eq!(
        plan.get("version"),
        Some(&serde_json::json!("9.9.9-t")),
        "resolve returns the plan after composing notes"
    );
    let notes = read_runner_notes(&run.root)?;
    assert!(
        notes.contains("```\n\n## [9.9.9-t]"),
        "notes join the install section to the changelog body with one blank line: {notes}"
    );
    assert!(
        notes.starts_with(&install_md),
        "notes open with the crate-rendered section verbatim: {notes}"
    );
    assert_eq!(
        read_runner_digest(&run.root)?.trim(),
        sha256_hex(notes.as_bytes()),
        "owner pins the digest over exactly the composed bytes"
    );
    let calls = run.manager.calls();
    assert!(
        calls
            .iter()
            .any(|call| matches!(call, Call::Shell(script) if script.contains("rustup"))),
        "resolve bootstraps the toolchain before running cargo: {calls:?}"
    );
    let generations: Vec<Vec<String>> = calls
        .iter()
        .filter_map(|call| match call {
            Call::Argv(args)
                if args
                    .windows(2)
                    .any(|pair| pair[0] == "-p" && pair[1] == "oxdock-installer") =>
            {
                Some(args.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        generations.len(),
        1,
        "resolve generates the install section exactly once: {generations:?}"
    );
    let argv = &generations[0];
    for (flag, needle) in [
        ("--variant", "generic"),
        ("--cargo-installs", "demo@9.9.9-t"),
        ("--pinned-version", "9.9.9-t"),
    ] {
        assert!(
            argv.windows(2)
                .any(|pair| pair[0] == flag && pair[1] == needle),
            "resolve generation carries {flag} {needle}: {argv:?}"
        );
    }
    assert!(
        argv.iter().any(|arg| arg == "--print-instructions")
            && !argv.iter().any(|arg| arg == "--out-dir"),
        "resolve generation prints the section and writes no files: {argv:?}"
    );
    Ok(())
}

/// A manifest release_notes_addendum composes above the
/// changelog body, and the digest pins the composed bytes.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_composes_manifest_addendum_above_changelog_body() -> Result<()> {
    let manifest = indoc::indoc! {r#"
        [workspace]
        [workspace.package]
        version = "9.9.9-t"

        [workspace.metadata.release]
        github.bins = ["demo"]
        release_notes_addendum = """
        > [!IMPORTANT]
        > Before upgrading, stop the gateway daemon.
        """
    "#};
    let run = oxdock_harness(manifest)?;
    run.execute()?;
    let notes = read_runner_notes(&run.root)?;
    let want = indoc::indoc! {r#"
        > [!IMPORTANT]
        > Before upgrading, stop the gateway daemon.

        ## [9.9.9-t] - 2026-12-15

        ### Added

        - Thing.

        __CREDIT_FOOTER__
    "#}
    .replace("__CREDIT_FOOTER__", &credit_footer());
    assert_eq!(notes, want);
    assert_eq!(
        read_runner_digest(&run.root)?.trim(),
        sha256_hex(notes.as_bytes()),
        "owner pins the digest over exactly the composed bytes"
    );
    Ok(())
}

/// Three-way composition: with an installer variant the
/// notes open byte-for-byte with the install section (the
/// staging head-parity prefix), then the addendum, then the
/// changelog body, then the credit footer.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_composes_install_addendum_and_changelog_in_order() -> Result<()> {
    let manifest = indoc::indoc! {r#"
        [workspace]
        [workspace.package]
        version = "9.9.9-t"
        repository = "https://github.com/acme/demo"

        [workspace.metadata.release]
        github.bins = ["demo"]
        github.installer_variant = "generic"
        release_notes_addendum = """
        > [!IMPORTANT]
        > Before upgrading, stop the gateway daemon.
        """
    "#};
    let run = oxdock_harness(manifest)?;
    let cfg = oxdock_installer::InstallerConfig {
        latest_base: "https://github.com/acme/demo/releases/latest/download".to_string(),
        tag_base: "https://github.com/acme/demo/releases/download".to_string(),
        product: "demo".to_string(),
        variant: oxdock_installer::Variant::Generic,
        pinned_version: Some("9.9.9-t".to_string()),
        cargo_installs: vec![],
        bins: vec!["demo".to_string()],
    };
    let install_md =
        cfg.render_install_instructions(&["x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"])?;
    run.simulate_installer_stdout(&install_md);
    run.execute()?;
    let notes = read_runner_notes(&run.root)?;
    assert!(
        notes.starts_with(&install_md),
        "notes open byte-for-byte with the install section: {notes}"
    );
    let want_tail = indoc::indoc! {r#"
        > [!IMPORTANT]
        > Before upgrading, stop the gateway daemon.

        ## [9.9.9-t] - 2026-12-15

        ### Added

        - Thing.

        __CREDIT_FOOTER__
    "#}
    .replace("__CREDIT_FOOTER__", &credit_footer());
    let want = format!("{}\n\n{}", install_md.trim_end_matches('\n'), want_tail);
    assert_eq!(notes, want);
    assert_eq!(
        read_runner_digest(&run.root)?.trim(),
        sha256_hex(notes.as_bytes()),
        "owner pins the digest over exactly the composed bytes"
    );
    Ok(())
}

/// Four-way composition: install section first, then the
/// captured usage section, then the addendum, then the
/// changelog body, then the credit footer. Each usage command
/// runs exactly once at resolve and its text never enters
/// the notes; the digest pins the composed bytes.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_composes_install_usage_addendum_and_changelog_in_order() -> Result<()> {
    let manifest = indoc::indoc! {r#"
        [workspace]
        [workspace.package]
        version = "9.9.9-t"
        repository = "https://github.com/acme/demo"

        [workspace.metadata.release]
        github.bins = ["demo"]
        github.installer_variant = "generic"
        release_notes_addendum = "Addendum line."
        release_usage_commands = [
          {title = "Demo Tool", command = "demo-help"},
        ]
    "#};
    let run = oxdock_harness(manifest)?;
    let cfg = oxdock_installer::InstallerConfig {
        latest_base: "https://github.com/acme/demo/releases/latest/download".to_string(),
        tag_base: "https://github.com/acme/demo/releases/download".to_string(),
        product: "demo".to_string(),
        variant: oxdock_installer::Variant::Generic,
        pinned_version: Some("9.9.9-t".to_string()),
        cargo_installs: vec![],
        bins: vec!["demo".to_string()],
    };
    let install_md =
        cfg.render_install_instructions(&["x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"])?;
    run.simulate_installer_stdout(&install_md);
    run.manager.respond("demo-help", "demo usage output\n");
    run.execute()?;
    let notes = read_runner_notes(&run.root)?;
    let want_tail = indoc::indoc! {r#"
        ## Usage

        <sub>Captured on Linux (X64) by the release resolve job. Platform-specific wording or wrapping may differ on other operating systems.</sub>

        ### Demo Tool

        ```text
        demo usage output
        ```

        Addendum line.

        ## [9.9.9-t] - 2026-12-15

        ### Added

        - Thing.

        __CREDIT_FOOTER__
    "#}
    .replace("__CREDIT_FOOTER__", &credit_footer());
    let want = format!("{}\n\n{}", install_md.trim_end_matches('\n'), want_tail);
    assert_eq!(notes, want);
    assert!(
        !notes.contains("demo-help"),
        "the usage command itself never enters the notes: {notes}"
    );
    assert_eq!(
        read_runner_digest(&run.root)?.trim(),
        sha256_hex(notes.as_bytes()),
        "owner pins the digest over exactly the composed bytes"
    );
    let captures = run
        .manager
        .calls()
        .iter()
        .filter(|call| matches!(call, Call::Shell(script) if script.contains("demo-help")))
        .count();
    assert_eq!(captures, 1, "the usage command ran exactly once at resolve");
    Ok(())
}

/// A present-but-blank release_notes_addendum fails resolve
/// closed, naming the key, instead of shipping empty notes.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_fails_closed_on_blank_addendum() -> Result<()> {
    let manifest = indoc::indoc! {r#"
        [workspace]
        [workspace.package]
        version = "9.9.9-t"

        [workspace.metadata.release]
        github.bins = ["demo"]
        release_notes_addendum = "   "
    "#};
    let run = oxdock_harness(manifest)?;
    let (err, stderr) = run.execute_call_err("DO_RESOLVE", Vec::new());
    assert!(
        err.contains("release_notes_addendum is set but blank")
            || stderr.contains("release_notes_addendum is set but blank"),
        "blank addendum fails closed naming the key: {err} {stderr}"
    );
    Ok(())
}

/// Manifest formats and build args drive DO_BUILD: tarball and
/// raw both stage, the configured flags reach cargo, and the
/// configured first-leg assets (including a subdirectory path,
/// staged by basename) ride only the first leg.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_build_stages_both_formats_and_configured_assets() -> Result<()> {
    let manifest = indoc::indoc! {r#"
        [workspace]
        [workspace.package]
        version = "9.9.9-t"

        [workspace.metadata.release]
        github.bins = ["demo"]
        github.artifacts = ["tarball", "raw"]
        cargo.build_args = ["--no-default-features"]
        github.first_leg_assets = ["install.sh", "extras/NOTICE"]
    "#};
    let run = oxdock_harness(manifest)?;
    let root = run.root.clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(&root.join("install.sh")?, b"sh")?;
    setup.create_dir_all(&root.join("extras")?)?;
    setup.write_file(&root.join("extras/NOTICE")?, b"notice")?;
    for target in ["x86_64-unknown-linux-musl", "aarch64-apple-darwin"] {
        let bin_path = root.join(&format!("target/{target}/release/demo"))?;
        setup.create_dir_all(&bin_path.parent().context("parent")?)?;
        setup.write_file(&bin_path, b"bin-a")?;
    }
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"demo\", \"kind\": [\"bin\"]}]}]}",
    );
    let reader = PathResolver::new_guarded(root.clone(), root.clone())?;
    for (leg, target, assets) in [
        (
            "{\"name\":\"demo-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\",\"bin\":\"demo\",\"target\":\"x86_64-unknown-linux-musl\",\"exe\":\"\"}",
            "x86_64-unknown-linux-musl",
            true,
        ),
        (
            "{\"name\":\"demo-aarch64-apple-darwin\",\"os\":\"macos-latest\",\"bin\":\"demo\",\"target\":\"aarch64-apple-darwin\",\"exe\":\"\"}",
            "aarch64-apple-darwin",
            false,
        ),
    ] {
        let out = root.join(&format!(
            "target/artifacts-{}",
            if assets { "first" } else { "other" }
        ))?;
        run.execute_call(
            "DO_BUILD",
            vec![
                oxdock_core::Value::string(leg.to_string()),
                oxdock_core::Value::string(out.as_path().display().to_string()),
            ],
        )?;
        let packed = reader.read_file(&out.join(&format!("demo-{target}.tar.gz"))?)?;
        assert!(!packed.is_empty(), "leg {target} must pack its tarball");
        let raw = reader.read_file(&out.join(&format!("demo-{target}"))?)?;
        assert_eq!(raw, b"bin-a", "leg {target} must stage its raw binary");
        for asset in ["install.sh", "NOTICE"] {
            assert_eq!(
                reader.exists(&out.join(asset)?),
                assets,
                "leg {target} {} {asset}",
                if assets {
                    "must stage"
                } else {
                    "must not stage"
                }
            );
        }
    }
    let calls = run.manager.calls();
    let shells: Vec<String> = calls
        .iter()
        .filter_map(|call| match call {
            Call::Shell(script) => Some(script.clone()),
            Call::Argv(_) => None,
        })
        .collect();
    // RUN $argv spawns direct argv (#481): manifest build args reach
    // cargo as exact argv words, never as a joined shell string.
    let argv_calls: Vec<Vec<String>> = calls
        .iter()
        .filter_map(|call| match call {
            Call::Argv(args) => Some(args.clone()),
            Call::Shell(_) => None,
        })
        .collect();
    let expected: Vec<String> = [
        "cargo",
        "build",
        "--release",
        "--target",
        "x86_64-unknown-linux-musl",
        "-p",
        "demo",
        "--no-default-features",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert!(
        argv_calls.contains(&expected),
        "manifest build args reach cargo as argv: {argv_calls:?}"
    );
    assert!(
        !shells.iter().any(|s| s.contains("cargo build")),
        "cargo build must not ride the shell: {shells:?}"
    );
    Ok(())
}

/// Without github.first_leg_assets in the manifest, no leg stages
/// installer stubs even when the files sit in the checkout: the
/// asset list is manifest-driven, never hardcoded per repo.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_build_without_configured_assets_stages_none() -> Result<()> {
    let run = oxdock_harness(&manifest_with_bins("\"demo\""))?;
    let root = run.root.clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(&root.join("install.sh")?, b"sh")?;
    let target = "x86_64-unknown-linux-musl";
    let bin_path = root.join(&format!("target/{target}/release/demo"))?;
    setup.create_dir_all(&bin_path.parent().context("parent")?)?;
    setup.write_file(&bin_path, b"bin-a")?;
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"demo\", \"kind\": [\"bin\"]}]}]}",
    );
    let out = root.join("target/artifacts")?;
    run.execute_call(
        "DO_BUILD",
        vec![
            oxdock_core::Value::string("{\"name\":\"demo-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\",\"bin\":\"demo\",\"target\":\"x86_64-unknown-linux-musl\",\"exe\":\"\"}".to_string()),
            oxdock_core::Value::string(out.as_path().display().to_string()),
        ],
    )?;
    let reader = PathResolver::new_guarded(root.clone(), root.clone())?;
    assert!(
        reader
            .read_file(&out.join("demo-x86_64-unknown-linux-musl.tar.gz")?)
            .map(|packed| !packed.is_empty())
            .unwrap_or(false),
        "the leg still packs its default tarball"
    );
    assert!(
        !reader.exists(&out.join("install.sh")?),
        "unconfigured installer stubs must not stage"
    );
    Ok(())
}

/// Staging must never overwrite a same-leg artifact: PACK_ARTIFACTS
/// runs first into the same out dir, and the sweep only detects
/// cross-leg collisions. A colliding basename fails with the
/// built file untouched, and a non-regular source fails before
/// any copy.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_stage_first_leg_assets_rejects_collisions_and_nonfiles() -> Result<()> {
    let run = rust_lib_harness()?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.write_file(&run.root.join("install.sh")?, b"asset")?;
    let out = run.root.join("out")?;
    setup.create_dir_all(&out)?;
    setup.write_file(&out.join("install.sh")?, b"built")?;
    let out_arg = out.as_path().display().to_string();
    let leg = "demo-x86_64-unknown-linux-musl";
    let (chain, stderr) = run.call_err(
        "STAGE_FIRST_LEG_ASSETS",
        vec![
            str_value(leg),
            str_value(leg),
            list_value(&["install.sh"]),
            str_value(&out_arg),
        ],
    );
    let rendered = format!("{chain}{stderr}");
    assert!(
        rendered.contains("collides with an existing staged file"),
        "same-leg collision must fail closed: {rendered}"
    );
    let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    assert_eq!(
        reader.read_file(&out.join("install.sh")?)?,
        b"built",
        "a colliding asset must not overwrite the built artifact"
    );
    setup.create_dir_all(&run.root.join("assetdir")?)?;
    let empty_out = run.root.join("out-empty")?;
    setup.create_dir_all(&empty_out)?;
    let (chain, stderr) = run.call_err(
        "STAGE_FIRST_LEG_ASSETS",
        vec![
            str_value(leg),
            str_value(leg),
            list_value(&["assetdir"]),
            str_value(empty_out.as_path().display().to_string().as_str()),
        ],
    );
    let rendered = format!("{chain}{stderr}");
    assert!(
        rendered.contains("must exist as a regular file"),
        "a directory asset must fail closed: {rendered}"
    );
    assert!(
        !reader.exists(&empty_out.join("assetdir")?),
        "a non-regular asset must never stage"
    );
    Ok(())
}

/// The build phase starts on a fresh checkout: target/ is created
/// by the compile step before cargo runs, never assumed by staging,
/// and no RUN redirects into it (a real shell evaluates redirections
/// before spawning, so `>target/build.log` would abort every macOS
/// and Windows leg before cargo runs). A Darwin leg with no binaries
/// on disk runs every RUN mocked and fails only at the stage copy,
/// naming the missing binary.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_build_runs_on_fresh_checkout() -> Result<()> {
    let lib = load_script("release/helpers/rust-helpers.oxfile")?;
    let build_at: usize = lib.find("FUNC CARGO_BUILD(").context("build phase")?;
    let pack_at: usize = lib.find("FUNC PACK_ARTIFACTS(").context("pack phase")?;
    assert!(
        build_at < pack_at,
        "CARGO_BUILD must precede PACK_ARTIFACTS"
    );
    let build = &lib[build_at..pack_at];
    let mkdir_at: usize = build.find("MKDIR target").context("MKDIR target")?;
    let run_at: usize = build.find("RUN ").context("first RUN")?;
    assert!(
        mkdir_at < run_at,
        "MKDIR target precedes every RUN in the build phase"
    );
    assert!(
        !lib[pack_at..].contains("MKDIR target"),
        "staging never creates target/: the build step owns it"
    );
    assert!(
        !build.contains(">target/") && !lib[pack_at..].contains(">target/"),
        "no build RUN redirects into target/: fresh checkouts have no such directory"
    );
    let text = load_script("release/oxdock-release.oxfile")?;
    assert!(
        text.contains("RUST::PACK_ARTIFACTS"),
        "oxdock DO_BUILD delegates staging to the shared pack step"
    );
    let run = oxdock_harness(&manifest_with_bins("\"demo\""))?;
    let root = run.root.clone();
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo\", \"version\": \"9.9.9-t\", \"targets\": [{\"name\": \"demo\", \"kind\": [\"bin\"]}]}]}",
    );
    let out = root
        .join("target/artifacts")?
        .as_path()
        .display()
        .to_string();
    let err = run
        .execute_call(
            "DO_BUILD",
            vec![
                oxdock_core::Value::string("{\"name\":\"demo-aarch64-apple-darwin\",\"os\":\"macos-latest\",\"bin\":\"demo\",\"target\":\"aarch64-apple-darwin\",\"exe\":\"\"}".to_string()),
                oxdock_core::Value::string(out),
            ],
        )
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
/// package and binary names differ ships the binary name. Exercises
/// the shared pack step directly with the raw format.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn oxdock_build_raw_names_binary_not_package() -> Result<()> {
    let run = rust_lib_harness()?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("Cargo.toml")?,
        indoc::indoc! {r#"
        [workspace]
    "#}
        .as_bytes(),
    )?;
    copy_helpers(&setup, &root)?;
    let target = "x86_64-unknown-linux-musl";
    let bin_path = root.join(&format!("target/{target}/release/demo-bin"))?;
    setup.create_dir_all(&bin_path.parent().context("parent")?)?;
    setup.write_file(&bin_path, b"bin-a")?;
    let out = root.join("target/artifacts")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let (value, _) = oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: run.manager.clone(),
        pre: oxdock_core::PreRun {
            io,
            modules: Vec::new(),
            entry_file: Some(run.entry.clone()),
        },
        parsed: &run.parsed,
        func: "PACK_ARTIFACTS",
        args: vec![
            oxdock_core::Value::string("demo-pkg".to_string()),
            oxdock_core::Value::string(target.to_string()),
            oxdock_core::Value::string(String::new()),
            oxdock_core::Value::string(out.as_path().display().to_string()),
            oxdock_core::Value::string("[\"raw\"]".to_string()),
            oxdock_core::Value::list(vec![oxdock_core::Value::string("demo-bin".to_string())]),
        ],
    })?;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&oxdock_core::call_result_json(&value)?)?,
        serde_json::json!(""),
        "pack returns void"
    );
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
#[cfg(feature = "markdown")]
fn oxdock_publish_dry_run_probes_only() -> Result<()> {
    let run = oxdock_harness(indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"

            [workspace.metadata.release]
            cargo.publish_crates_io = true
        "#})?;
    run.execute_call(
        "DO_PUBLISH",
        vec![
            oxdock_core::Value::string("9.9.9-t".to_string()),
            oxdock_core::Value::string("/tmp/artifacts".to_string()),
            oxdock_core::Value::bool(true),
        ],
    )?;
    #[cfg(unix)]
    let probe = "if command -v rustup >/dev/null 2>&1; then rustup show active-toolchain >/dev/null 2>&1 || (rustup toolchain install stable --profile minimal && rustup default stable); else curl --proto \"=https\" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable; fi";
    #[cfg(windows)]
    let probe = "where rustup >NUL 2>&1 && (rustup show active-toolchain >NUL 2>&1 || (rustup toolchain install stable --profile minimal && rustup default stable)) || ((if /I \"%PROCESSOR_ARCHITECTURE%\"==\"ARM64\" (curl.exe --proto \"=https\" --tlsv1.2 -sSf \"%RUSTUP_WIN_ARM64%\" -o \"%TEMP%\\rustup-init.exe\") else (curl.exe --proto \"=https\" --tlsv1.2 -sSf \"%RUSTUP_WIN_X64%\" -o \"%TEMP%\\rustup-init.exe\")) && \"%TEMP%\\rustup-init.exe\" -y --profile minimal --default-toolchain stable)";
    assert_eq!(
        run.manager.calls(),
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

/// cargo.skip_verify=true rides the dry-run probe: a pipeline dry
/// run proves the same packaging the live publish will run, so the
/// probe carries `--no-verify` beside `--dry-run` instead of failing
/// on a verify build the caller opted out of.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_publish_skip_verify_rides_dry_run_probe() -> Result<()> {
    let run = oxdock_harness(indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"

            [workspace.metadata.release]
            cargo.publish_crates_io = true
            cargo.skip_verify = true
        "#})?;
    run.execute_call(
        "DO_PUBLISH",
        vec![
            oxdock_core::Value::string("9.9.9-t".to_string()),
            oxdock_core::Value::string("/tmp/artifacts".to_string()),
            oxdock_core::Value::bool(true),
        ],
    )?;
    let binding = run.manager.calls();
    let argvs: Vec<&Vec<String>> = binding
        .iter()
        .filter_map(|call| match call {
            Call::Argv(argv) => Some(argv),
            Call::Shell(_) => None,
        })
        .collect();
    assert_eq!(
        argvs,
        vec![&vec![
            "cargo".to_string(),
            "publish".to_string(),
            "--workspace".to_string(),
            "--dry-run".to_string(),
            "--no-verify".to_string(),
        ]],
        "skip_verify appends --no-verify to the dry-run probe argv"
    );
    Ok(())
}

/// cargo.skip_verify=true also rides every live convergence round,
/// beside the managed excludes, so live publishes skip the verify
/// build exactly like the probe did.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_publish_skip_verify_rides_live_rounds() -> Result<()> {
    let run = oxdock_harness(indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"

            [workspace.metadata.release]
            cargo.publish_crates_io = true
            cargo.skip_verify = true
        "#})?;
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo-a\", \"version\": \"9.9.9-t\", \"targets\": []}]}",
    );
    run.manager
        .respond("cargo info \"demo-a@9.9.9-t\"", "CARGO_PUBLISH_MISSING");
    run.manager.respond("cargo publish --workspace", "");
    run.execute_call(
        "DO_PUBLISH",
        vec![
            oxdock_core::Value::string("9.9.9-t".to_string()),
            oxdock_core::Value::string("/tmp/artifacts".to_string()),
            oxdock_core::Value::bool(false),
        ],
    )?;
    let binding = run.manager.calls();
    let shells: Vec<&str> = binding
        .iter()
        .filter_map(|call| match call {
            Call::Shell(script) => Some(script.as_str()),
            Call::Argv(_) => None,
        })
        .collect();
    let rounds: Vec<&&str> = shells
        .iter()
        .filter(|s| s.contains("cargo publish --workspace"))
        .collect();
    assert_eq!(rounds.len(), 1, "one live round lands: {shells:?}");
    assert!(
        rounds[0].contains("--no-verify"),
        "live round carries --no-verify: {}",
        rounds[0]
    );
    Ok(())
}

/// With the crates.io toggle off (absent or explicit false), the
/// publish phase stops after the version check: no toolchain
/// probe, no registry call. Publishing is opt-in so a downstream
/// repo that never set the key can never publish by accident.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_publish_skips_when_crates_io_disabled() -> Result<()> {
    for manifest in [
        indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"
        "#},
        indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"

            [workspace.metadata.release]
            cargo.publish_crates_io = false
        "#},
    ] {
        let run = oxdock_harness(manifest)?;
        run.execute_call(
            "DO_PUBLISH",
            vec![
                oxdock_core::Value::string("9.9.9-t".to_string()),
                oxdock_core::Value::string("/tmp/artifacts".to_string()),
                oxdock_core::Value::bool(false),
            ],
        )?;
        assert!(
            run.manager.calls().is_empty(),
            "disabled publish must not probe the toolchain or the registry"
        );
    }
    Ok(())
}

/// The publish phase refuses a version that does not match the
/// manifest: finalize hands back prepare's output, so a miswired
/// input would otherwise publish one version to the registry and
/// tag HEAD with another.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_publish_rejects_version_mismatch() -> Result<()> {
    let run = oxdock_harness(indoc::indoc! {r#"
        [workspace]
        [workspace.package]
        version = "9.9.9-t"
    "#})?;
    let (chain, stderr) = run.execute_call_err(
        "DO_PUBLISH",
        vec![
            oxdock_core::Value::string("1.0.0".to_string()),
            oxdock_core::Value::string("/tmp/artifacts".to_string()),
            oxdock_core::Value::bool(true),
        ],
    );
    assert!(
        chain.contains("EXIT requested with code 1"),
        "mismatch exits closed: {chain}"
    );
    assert!(
        stderr.contains("does not match the manifest version"),
        "mismatch names the rule: {stderr}"
    );
    Ok(())
}

/// A failed publish round converges: the first round answers
/// failure, the probe rechecks the registry, and the second round
/// lands the missing crate. The tag gate and release creation stay
/// pipeline-owned, so publish stops at convergence.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_publish_retries_failed_round_then_converges() -> Result<()> {
    let run = oxdock_harness(indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"

            [workspace.metadata.release]
            cargo.publish_crates_io = true
        "#})?;
    run.manager.respond(
        "cargo metadata",
        "{\"packages\": [{\"name\": \"demo-a\", \"version\": \"9.9.9-t\", \"targets\": []}, {\"name\": \"demo-b\", \"version\": \"9.9.9-t\", \"targets\": []}]}",
    );
    run.manager.respond("cargo info \"demo-a@9.9.9-t\"", "");
    run.manager
        .respond("cargo info \"demo-b@9.9.9-t\"", "CARGO_PUBLISH_MISSING");
    run.manager
        .respond_once("cargo publish --workspace", "CARGO_PUBLISH_ROUND_FAILED");
    run.manager.respond("cargo publish --workspace", "");
    run.execute_call(
        "DO_PUBLISH",
        vec![
            oxdock_core::Value::string("9.9.9-t".to_string()),
            oxdock_core::Value::string("/tmp/artifacts".to_string()),
            oxdock_core::Value::bool(false),
        ],
    )?;
    let binding = run.manager.calls();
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
        !shells.iter().any(|s| s.contains("--no-verify")),
        "unset skip_verify must never add --no-verify: {shells:?}"
    );
    assert!(
        !shells.iter().any(|s| s.contains("gh release")),
        "publish never tags or releases: {shells:?}"
    );
    Ok(())
}

/// Arity and type gate the publish: a missing dry_run or a
/// non-bool dry_run fails before any registry probe runs. Polarity
/// itself rides the engine's `BOOL` param, so the pipeline passes
/// real booleans and never hand-rolls "true"/"false" strings.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_publish_rejects_missing_dry_run() -> Result<()> {
    for args in [
        Vec::new(),
        vec![
            oxdock_core::Value::string("9.9.9-t".to_string()),
            oxdock_core::Value::string("/tmp/artifacts".to_string()),
        ],
        vec![
            oxdock_core::Value::string("9.9.9-t".to_string()),
            oxdock_core::Value::string("/tmp/artifacts".to_string()),
            oxdock_core::Value::list(vec![oxdock_core::Value::string("true".to_string())]),
        ],
    ] {
        let run = oxdock_harness(indoc::indoc! {r#"
            [workspace]
            [workspace.package]
            version = "9.9.9-t"
        "#})?;
        let arg_count = args.len();
        let err = run
            .execute_call("DO_PUBLISH", args)
            .map(|_| ())
            .expect_err("bad publish args must fail");
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("EXIT requested with code 1")
                || rendered.contains("arity")
                || rendered.contains("expects ")
                || rendered.contains("expected ")
                || rendered.contains("mismatch"),
            "publish with {arg_count} args exits closed: {rendered}"
        );
        assert!(
            run.manager.calls().is_empty(),
            "failed publish arg binding must not probe the registry"
        );
    }
    Ok(())
}

/// Unknown entries fail closed through the core gate: calling a
/// function the script never EXPORTed rejects with
/// `dsl.call.unknown_export`, never by silently running nothing.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_unknown_phase_fails_closed() -> Result<()> {
    let run = oxdock_harness(indoc::indoc! {r#"
        [workspace]
        [workspace.package]
        version = "9.9.9-t"
    "#})?;
    let err = run
        .execute_call("DO_NOPE", Vec::new())
        .map(|_| ())
        .expect_err("unknown entry must fail");
    let key = err
        .downcast_ref::<oxdock_core::Diagnostic>()
        .map(oxdock_core::Diagnostic::key);
    assert_eq!(
        key,
        Some("dsl.call.unknown_export"),
        "unknown entry exits through the core gate: {err:#}"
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
    let text = load_script("internal/gha-release-contract.oxfile")?;
    oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("gha-release-contract.oxfile failed to parse: {err}"))?;
    Ok(())
}

struct ContractRun {
    _temp: oxdock_fs::GuardedTempDir,
    root: GuardedPath,
    out: GuardedPath,
    entry: GuardedPath,
    steps: Vec<oxdock_parser::Step>,
    io: ExecIo,
}

struct ContractInput<'a> {
    plan: &'a str,
    inputs_branch: &'a str,
}

impl<'a> Default for ContractInput<'a> {
    fn default() -> Self {
        Self {
            plan: CONTRACT_PLAN,
            inputs_branch: "",
        }
    }
}

fn contract_harness(input: ContractInput<'_>) -> Result<ContractRun> {
    let text = load_script("internal/gha-release-contract.oxfile")?;
    let parsed =
        oxdock_core::parse_script_with_modules_and_exports(&text, oxdock_core::std_module_table())
            .map_err(|err| anyhow::anyhow!("gha-release-contract.oxfile failed to parse: {err}"))?;
    let steps = parsed.steps;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    // Mirror the repo layout so the contract script's relative
    // IMPORT of release-helpers resolves exactly as in CI: the
    // entry sits under scripts/internal/, helpers beside it
    // under scripts/release/helpers/.
    setup.create_dir_all(&root.join(".github/scripts/internal")?)?;
    let entry = root.join(".github/scripts/internal/gha-release-contract.oxfile")?;
    setup.write_file(&entry, text.as_bytes())?;
    copy_helpers(&setup, &root)?;
    let out = root.join("github_output")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("RESOLVE_JSON", input.plan);
    io.insert_inherit_env("INPUTS_STAGING_BRANCH", input.inputs_branch);
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    io.insert_inherit_env("GITHUB_OUTPUT", out.as_path().display().to_string());
    Ok(ContractRun {
        _temp: temp,
        root,
        out,
        entry,
        steps,
        io,
    })
}

impl ContractRun {
    fn execute(&self) -> Result<()> {
        // Production path with the entry file, like the sweep
        // harness: the entry carries the relative IMPORT of
        // release-helpers from scripts/internal/.
        oxdock_core::run_steps_with_lazy_snapshot_and_modules_and_entry(
            &self.root,
            &self.steps,
            self.io.clone(),
            Vec::new(),
            Some(self.entry.clone()),
        )?;
        Ok(())
    }

    fn outputs(&self) -> Result<String> {
        let reader = PathResolver::new_guarded(self.root.clone(), self.root.clone())?;
        reader.read_to_string(&self.out).context("read outputs")
    }
}

const CONTRACT_PLAN: &str = "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"legs\":[{\"name\":\"demo-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\"}]}";

/// A well-formed resolve passes through with has_artifacts true and
/// the input staging branch winning over the resolve output.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_accepts_well_formed_resolve() -> Result<()> {
    let run = contract_harness(ContractInput {
        plan: CONTRACT_PLAN,
        inputs_branch: "hotfix",
    })?;
    run.execute()?;
    assert_eq!(
        run.outputs()?,
        "version=9.9.9-t\nmatrix_json=[{\"name\":\"demo-x86_64-unknown-linux-musl\",\"os\":\"ubuntu-latest\"}]\nstaging_branch=hotfix\nhas_artifacts=true\ngithub_release=true\npublish_crates_io=false\nfirst_leg_assets=\ninstaller_variant=\ninstaller_product=\ninstaller_latest_base=\ninstaller_tag_base=\n",
    );
    Ok(())
}

/// An empty plan resolves notes-only: no legs, no installers.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_accepts_empty_matrix_notes_only() -> Result<()> {
    let run = contract_harness(ContractInput {
        plan: "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"legs\":[]}",
        ..Default::default()
    })?;
    run.execute()?;
    assert_eq!(
        run.outputs()?,
        "version=9.9.9-t\nmatrix_json=[]\nstaging_branch=pre-release\nhas_artifacts=false\ngithub_release=true\npublish_crates_io=false\nfirst_leg_assets=\ninstaller_variant=\ninstaller_product=\ninstaller_latest_base=\ninstaller_tag_base=\n",
    );
    Ok(())
}

/// The plan github_release key defaults true when absent and
/// rides through when false. String spellings convert through
/// the engine `BOOL` binding like every typed `BOOL` parameter;
/// unconvertible values fail closed there.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_github_release_toggle() -> Result<()> {
    let off = contract_harness(ContractInput {
        plan: "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"github_release\":false,\"legs\":[]}",
        ..Default::default()
    })?;
    off.execute()?;
    assert_eq!(
        off.outputs()?,
        "version=9.9.9-t\nmatrix_json=[]\nstaging_branch=pre-release\nhas_artifacts=false\ngithub_release=false\npublish_crates_io=false\nfirst_leg_assets=\ninstaller_variant=\ninstaller_product=\ninstaller_latest_base=\ninstaller_tag_base=\n",
    );
    let spelled = contract_harness(ContractInput {
        plan: "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"github_release\":\"false\",\"legs\":[]}",
        ..Default::default()
    })?;
    spelled.execute()?;
    assert!(
        spelled.outputs()?.contains("github_release=false\n"),
        "string spelling converts through the BOOL binding"
    );
    let bad = contract_harness(ContractInput {
        plan: "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"github_release\":\"maybe\",\"legs\":[]}",
        ..Default::default()
    })?;
    bad.execute()
        .expect_err("unconvertible github_release must fail closed");
    Ok(())
}

/// The plan publish_crates_io key defaults false when absent (so
/// non-Rust plans never trigger the wrapper's crates.io OIDC
/// exchange) and rides through when true. The inverse default
/// to github_release: absence is the safe shape here. String
/// spellings convert through the engine `BOOL` binding like every
/// typed `BOOL` parameter; unconvertible values fail closed there.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_publish_crates_io_toggle() -> Result<()> {
    let absent = contract_harness(ContractInput {
        plan: "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"legs\":[]}",
        ..Default::default()
    })?;
    absent.execute()?;
    assert!(
        absent.outputs()?.contains("publish_crates_io=false\n"),
        "absent publish_crates_io must default false"
    );
    let on = contract_harness(ContractInput {
        plan: "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"publish_crates_io\":true,\"legs\":[]}",
        ..Default::default()
    })?;
    on.execute()?;
    assert!(
        on.outputs()?.contains("publish_crates_io=true\n"),
        "declared publish_crates_io must ride through true"
    );
    let spelled = contract_harness(ContractInput {
        plan: "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"publish_crates_io\":\"true\",\"legs\":[]}",
        ..Default::default()
    })?;
    spelled.execute()?;
    assert!(
        spelled.outputs()?.contains("publish_crates_io=true\n"),
        "string spelling converts through the BOOL binding"
    );
    let bad = contract_harness(ContractInput {
        plan: "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"publish_crates_io\":\"maybe\",\"legs\":[]}",
        ..Default::default()
    })?;
    bad.execute()
        .expect_err("unconvertible publish_crates_io must fail closed");
    Ok(())
}

/// Declared extras ride the plan into contract outputs verbatim:
/// first-leg assets comma-join into one line and the installer
/// coordinates echo as their own outputs, so the workflow preview
/// shows exactly what resolve declared. Absent keys read as
/// empty (covered by the exact-output tests above), and a
/// mistyped declaration fails closed at the typed binding.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_declared_extras_ride_to_outputs() -> Result<()> {
    let run = contract_harness(ContractInput {
        plan: "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"legs\":[],\"first_leg_assets\":[\"NOTICE.txt\",\"extras/demo.bash\"],\"installer_variant\":\"generic\",\"installer_product\":\"demo\",\"installer_latest_base\":\"https://example.com/demo/releases/latest/download\",\"installer_tag_base\":\"https://example.com/demo/releases/download\"}",
        ..Default::default()
    })?;
    run.execute()?;
    let outputs = run.outputs()?;
    for needle in [
        "first_leg_assets=NOTICE.txt,extras/demo.bash\n",
        "installer_variant=generic\n",
        "installer_product=demo\n",
        "installer_latest_base=https://example.com/demo/releases/latest/download\n",
        "installer_tag_base=https://example.com/demo/releases/download\n",
    ] {
        assert!(
            outputs.contains(needle),
            "outputs must carry {needle:?}: {outputs}"
        );
    }
    let bad = contract_harness(ContractInput {
        plan: "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"legs\":[],\"first_leg_assets\":\"NOTICE.txt\"}",
        ..Default::default()
    })?;
    bad.execute()
        .expect_err("a string first_leg_assets must fail closed at the binding");
    Ok(())
}

/// A newline in any declared extra would split its GITHUB_OUTPUT
/// line into forged outputs, so each of the five new outputs
/// fails closed at the contract boundary. Legal single-line
/// values still ride through (the test above).
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_rejects_newline_in_declared_extras() -> Result<()> {
    for key in [
        "first_leg_assets",
        "installer_variant",
        "installer_product",
        "installer_latest_base",
        "installer_tag_base",
    ] {
        let value = if key == "first_leg_assets" {
            "[\"x\\ny\"]".to_string()
        } else {
            "\"x\\ny\"".to_string()
        };
        let plan = format!(
            "{{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"legs\":[],\"{key}\":{value}}}"
        );
        let run = contract_harness(ContractInput {
            plan: &plan,
            ..Default::default()
        })?;
        let err = run
            .execute()
            .expect_err(&format!("newline in {key} must fail closed"));
        assert!(
            format!("{err:#}").contains("EXIT requested with code 1"),
            "{key}: newlines must fail the single-line guard: {err:#}"
        );
        let outputs = run.outputs().unwrap_or_default();
        assert!(
            !outputs.lines().any(|line| line == "y"),
            "{key}: no forged GITHUB_OUTPUT line may be written: {outputs}"
        );
    }
    Ok(())
}

/// Leading v, blanks, and whitespace fail the version gate before
/// the tag prefix doubles them.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_rejects_bad_versions() -> Result<()> {
    for bad in ["v9.9.9-t", "", "  ", "9.9", "nine"] {
        let plan =
            format!("{{\"version\":\"{bad}\",\"staging_branch\":\"pre-release\",\"legs\":[]}}");
        let run = contract_harness(ContractInput {
            plan: &plan,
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

/// Malformed plans fail: unparseable JSON, missing keys, non-list
/// legs, legs without runners, non-slug names, and duplicate names.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_rejects_malformed_matrix() -> Result<()> {
    for bad in [
        "",
        "{}",
        "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\"}",
        "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"legs\":{}}",
        "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"legs\":[{\"name\":\"a\"}]}",
        "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"legs\":[{\"name\":\"a b\",\"os\":\"ubuntu-latest\"}]}",
        "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"legs\":[{\"name\":\"a\",\"os\":\"ubuntu-latest\"},{\"name\":\"a\",\"os\":\"macos-latest\"}]}",
    ] {
        let run = contract_harness(ContractInput {
            plan: bad,
            ..Default::default()
        })?;
        let err = run.execute().expect_err("bad plan must fail");
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("EXIT requested with code 1")
                || rendered.contains("expected ")
                || rendered.contains("parse error")
                || rendered.contains("failed"),
            "bad plan {bad:?} fails closed with no outputs: {rendered}"
        );
        let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
        assert!(
            reader.read_to_string(&run.out).is_err(),
            "failed contract writes no outputs file"
        );
    }
    Ok(())
}

/// The notes gate writes the resolved section plus the
/// credit footer and nothing else: the confirmation matches
/// and the heading carries a real date.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_gate_writes_the_resolved_section() -> Result<()> {
    let run = notes_lib_harness(&notes_changelog())?;
    let notes = run.call(NOTES_VERSION, NOTES_VERSION)?;
    let want = indoc::indoc! {r#"
        ## [9.9.9-t] - 2026-12-15

        ### Added

        - Thing.

        __CREDIT_FOOTER__
    "#}
    .replace("__CREDIT_FOOTER__", &credit_footer());
    assert_eq!(notes, want);
    Ok(())
}

/// A mistyped confirmation fails before any file lands.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_gate_rejects_unknown_version() -> Result<()> {
    let run = notes_lib_harness(&notes_changelog())?;
    let (rendered, _stderr) = run.call_err("0.0.0-nope", "0.0.0-nope");
    assert!(
        rendered.contains("MARKDOWN::SECTION") || rendered.contains("has no [0.0.0-nope] section"),
        "unknown version exits the extraction gate: {rendered}"
    );
    assert!(
        run.read_notes().is_err(),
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
    let run = notes_lib_harness("# Changelog\n\n## [9.9.9-t] - TBD\n\n### Added\n\n- Thing.\n")?;
    let (rendered, stderr) = run.call_err(NOTES_VERSION, NOTES_VERSION);
    assert!(
        rendered.contains("EXIT requested with code 1"),
        "TBD exits the gate: {rendered}"
    );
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
        let run = notes_lib_harness(&format!(
            "# Changelog\n\n## [9.9.9-t] - {bad}\n\n### Added\n\n- Thing.\n"
        ))?;
        let (rendered, stderr) = run.call_err(NOTES_VERSION, NOTES_VERSION);
        assert!(
            rendered.contains("EXIT requested with code 1"),
            "impossible date {bad} exits the gate: {rendered}"
        );
        assert!(
            stderr.contains(needle),
            "impossible date {bad} fails on its own check ({needle}): {stderr}"
        );
    }
    Ok(())
}

/// The setter writes caller-supplied text plus the credit
/// footer, literal or interpolated first. No CHANGELOG
/// needed, no confirmation gate: the caller owns content.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_setter_writes_caller_text() -> Result<()> {
    let run = notes_lib_harness(&notes_changelog())?;
    let literal = "Hotfix notes: ship it.\n";
    let written = run.set(literal)?;
    assert_eq!(
        written,
        format!("Hotfix notes: ship it.\n\n{}\n", credit_footer()),
        "the setter persists literal text plus the credit footer"
    );
    let interpolated = format!("Release {NOTES_VERSION} ships Thing.\n");
    let written = run.set(&interpolated)?;
    assert_eq!(
        written,
        format!(
            "Release {NOTES_VERSION} ships Thing.\n\n{}\n",
            credit_footer()
        ),
        "the setter persists interpolated text plus the credit footer"
    );
    Ok(())
}

/// The setter refuses empty text instead of writing an empty file.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_setter_rejects_empty_text() -> Result<()> {
    let run = notes_lib_harness(&notes_changelog())?;
    let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut io = run.io.clone();
    io.set_stderr(Some(buffer.clone()));
    let err = run
        .invoke_rel("CREATE_RELEASE_NOTES", vec![list_value(&["  \n"])], io)
        .expect_err("empty text must fail");
    assert!(
        err.contains("EXIT requested"),
        "empty text fails closed: {err}"
    );
    let stderr = String::from_utf8_lossy(&buffer.lock().unwrap()).into_owned();
    assert!(
        stderr.contains("empty"),
        "empty text names the reason: {stderr}"
    );
    assert!(run.read_notes().is_err(), "failed set writes no notes file");
    Ok(())
}

/// Extra notes prepend above the changelog section;
/// empty extra leaves the changelog bytes verbatim.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn notes_write_concatenates_changelog_and_extra() -> Result<()> {
    let run = notes_lib_harness(&notes_changelog())?;
    let plain = run.call(NOTES_VERSION, NOTES_VERSION)?;
    let want_plain = indoc::indoc! {r#"
        ## [9.9.9-t] - 2026-12-15

        ### Added

        - Thing.

        __CREDIT_FOOTER__
    "#}
    .replace("__CREDIT_FOOTER__", &credit_footer());
    assert_eq!(
        plain, want_plain,
        "empty extra writes the changelog section plus the credit footer"
    );
    let extra = "Verify with the attached SHA256SUMS.";
    let combined = run.call_extra(NOTES_VERSION, NOTES_VERSION, extra)?;
    let want_combined = indoc::indoc! {r#"
        Verify with the attached SHA256SUMS.

        ## [9.9.9-t] - 2026-12-15

        ### Added

        - Thing.

        __CREDIT_FOOTER__
    "#}
    .replace("__CREDIT_FOOTER__", &credit_footer());
    assert_eq!(combined, want_combined);
    Ok(())
}

/// Pretty-printed (multi-line) matrix JSON collapses to a single
/// line: custom scripts may emit heredoc JSON, but GITHUB_OUTPUT
/// key=value lines cannot hold newlines.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn contract_flattens_multiline_matrix_json() -> Result<()> {
    let pretty = "{\"version\": \"9.9.9-t\", \"staging_branch\": \"pre-release\", \"legs\": [\n  {\"name\": \"demo-x86_64-unknown-linux-musl\", \"os\": \"ubuntu-latest\"}\n]}";
    let run = contract_harness(ContractInput {
        plan: pretty,
        ..Default::default()
    })?;
    run.execute()?;
    let out = run.outputs()?;
    assert!(
        out.lines().count() == 11,
        "contract outputs stay single-line: {out:?}"
    );
    assert!(
        out.contains("matrix_json=[")
            && out.contains("\"name\":\"demo-x86_64-unknown-linux-musl\""),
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
    let injected = "{\"version\": \"9.9.9-t\", \"staging_branch\": \"pre-release\", \"legs\": [{\"name\": \"demo-leg\", \"os\": \"ubuntu-latest\", \"note\": \"x\nhas_artifacts=false\"}]}";
    let run = contract_harness(ContractInput {
        plan: injected,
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
        plan: "{\"version\":\"9.9.9-t\",\"staging_branch\":\"pre-release\",\"legs\":[{\"os\": \"ubuntu-latest\"}]}",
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

/// Sweep harness: matrix JSON plus staged per-leg files, returning
/// the swept list path and the run result plumbing. Stderr is
/// captured: FAIL diagnostics print there, so assertions can pin
/// which leg or file failed instead of just the exit code.
struct SweepRun {
    _temp: oxdock_fs::GuardedTempDir,
    root: GuardedPath,
    list: GuardedPath,
    steps: Vec<oxdock_parser::Step>,
    entry: GuardedPath,
    io: ExecIo,
    stderr: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
}

/// One staged leg: its name plus (filename, bytes) files. The alias
/// keeps the harness signature under the complexity lint.
type StagedLeg<'a> = (&'a str, &'a [(&'a str, &'a [u8])]);

fn sweep_harness(matrix_json: &str, legs: &[StagedLeg]) -> Result<SweepRun> {
    let text = load_script("internal/gha-release-sweep.oxfile")?;
    let steps = oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("gha-release-sweep.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    // Mirror the repo layout so the sweep's relative IMPORT of
    // release-helpers resolves exactly as it does in CI.
    setup.create_dir_all(&root.join(".github/scripts")?)?;
    let entry = root.join(".github/scripts/internal/gha-release-sweep.oxfile")?;
    setup.write_file(&entry, text.as_bytes())?;
    copy_helpers(&setup, &root)?;
    for (leg, files) in legs {
        for (name, bytes) in *files {
            let path = root.join(&format!("by-leg/leg-{leg}/{name}"))?;
            setup.create_dir_all(&path.parent().context("parent")?)?;
            setup.write_file(&path, bytes)?;
        }
    }
    let list = root.join("swept-assets.txt")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("RESOLVE_MATRIX_JSON", matrix_json);
    io.insert_inherit_env("BY_LEG_DIR", engine_path(&root.join("by-leg")?));
    io.insert_inherit_env("ARTIFACT_DIR", engine_path(&root.join("artifacts")?));
    io.insert_inherit_env("SWEEP_LIST", engine_path(&list));
    let stderr = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    io.set_stderr(Some(stderr.clone()));
    Ok(SweepRun {
        _temp: temp,
        root,
        list,
        steps,
        entry,
        io,
        stderr,
    })
}

impl SweepRun {
    fn execute(&self) -> Result<()> {
        // Production path (lazy snapshot resolver), not the eager
        // guarded fs: the sweep takes absolute host dirs
        // ($RUNNER_TEMP style) and GLOB/PATH_TYPE resolve them the
        // way the release job does. The entry file carries the
        // sweep's relative IMPORT of release-helpers.
        oxdock_core::run_steps_with_lazy_snapshot_and_modules_and_entry(
            &self.root,
            &self.steps,
            self.io.clone(),
            Vec::new(),
            Some(self.entry.clone()),
        )?;
        Ok(())
    }

    fn swept(&self) -> Result<Vec<String>> {
        let reader = PathResolver::new_guarded(self.root.clone(), self.root.clone())?;
        Ok(reader
            .read_to_string(&self.list)?
            .lines()
            .map(str::to_string)
            .collect())
    }

    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.stderr.lock().unwrap()).into_owned()
    }
}

const SWEEP_MATRIX: &str =
    "[{\"name\":\"a\",\"os\":\"ubuntu-latest\"},{\"name\":\"b\",\"os\":\"macos-latest\"}]";

/// The sweep flattens every leg's files into the artifact dir and
/// lists each basename once, in matrix order.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn sweep_attaches_every_leg_file_once() -> Result<()> {
    let run = sweep_harness(
        SWEEP_MATRIX,
        &[
            ("a", &[("a.tar.gz", b"a".as_slice())]),
            ("b", &[("b.tar.gz", b"b".as_slice())]),
        ],
    )?;
    run.execute()?;
    assert_eq!(run.swept()?, vec!["a.tar.gz", "b.tar.gz"]);
    let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    assert_eq!(
        reader.read_file(&run.root.join("artifacts/a.tar.gz")?)?,
        b"a"
    );
    assert_eq!(
        reader.read_file(&run.root.join("artifacts/b.tar.gz")?)?,
        b"b"
    );
    Ok(())
}

/// The generated instructions file rides the sweep from the
/// first leg like the scripts: it lands in the artifact dir
/// byte-for-byte and in the swept list finalize attaches.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn sweep_attaches_installer_instructions_from_first_leg() -> Result<()> {
    let instructions: &[u8] = b"## Install\n\nInstall demo with confidence.\n";
    let run = sweep_harness(
        SWEEP_MATRIX,
        &[
            (
                "a",
                &[
                    ("INSTALL.md", instructions),
                    ("install.sh", b"sh".as_slice()),
                ],
            ),
            ("b", &[("b.tar.gz", b"b".as_slice())]),
        ],
    )?;
    run.execute()?;
    let swept = run.swept()?;
    assert_eq!(swept.len(), 3, "every first-leg file rides: {swept:?}");
    assert!(
        swept.iter().any(|name| name == "INSTALL.md"),
        "instructions file must be swept for attach: {swept:?}"
    );
    let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    assert_eq!(
        reader.read_file(&run.root.join("artifacts/INSTALL.md")?)?,
        instructions
    );
    Ok(())
}

/// A leg named in the matrix but missing on disk fails: no partial
/// release ships.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn sweep_fails_missing_leg() -> Result<()> {
    let run = sweep_harness(SWEEP_MATRIX, &[("a", &[("a.tar.gz", b"a".as_slice())])])?;
    let err = format!("{:#}", run.execute().expect_err("missing leg must fail"));
    assert!(
        run.stderr().contains("leg is missing"),
        "missing leg names the leg: {err}"
    );
    Ok(())
}

/// A leg that staged nothing fails instead of attaching an empty set.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn sweep_fails_empty_leg() -> Result<()> {
    let run = sweep_harness(SWEEP_MATRIX, &[("b", &[("b.tar.gz", b"b".as_slice())])])?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.create_dir_all(&run.root.join("by-leg/leg-a")?)?;
    let err = format!("{:#}", run.execute().expect_err("empty leg must fail"));
    assert!(
        run.stderr().contains("staged no files"),
        "empty leg names the leg: {err}"
    );
    Ok(())
}

/// Two legs sharing a filename fail: the attach set must stay
/// collision-free across legs.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn sweep_fails_collision_across_legs() -> Result<()> {
    let run = sweep_harness(
        SWEEP_MATRIX,
        &[
            ("a", &[("same.tar.gz", b"a".as_slice())]),
            ("b", &[("same.tar.gz", b"b".as_slice())]),
        ],
    )?;
    let err = format!("{:#}", run.execute().expect_err("collision must fail"));
    assert!(
        run.stderr().contains("filename collision"),
        "collision names the file: {err}"
    );
    Ok(())
}

/// Reserved and unattachable names fail in the sweep: SHA256SUMS
/// belongs to the pipeline manifest, and leading hyphens, dots,
/// tildes, and slashes never reach `gh release create`. Installer
/// stubs pass like any other staged file: the owning release
/// script stages them on a build leg and the sweep attaches them
/// with zero pipeline special cases.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn sweep_rejects_reserved_and_flag_names() -> Result<()> {
    for name in ["SHA256SUMS", "-evil", ".hidden", "~leading"] {
        let run = sweep_harness(
            "[{\"name\":\"a\",\"os\":\"ubuntu-latest\"}]",
            &[("a", &[(name, b"x".as_slice())])],
        )?;
        let err = run.execute().expect_err("bad name must fail");
        assert!(
            format!("{err:#}").contains("EXIT requested with code 1"),
            "name {name:?} exits the sweep: {err:#}"
        );
    }
    // Installer stubs are ordinary staged files.
    let run = sweep_harness(
        "[{\"name\":\"a\",\"os\":\"ubuntu-latest\"}]",
        &[("a", &[("install.sh", b"x".as_slice())])],
    )?;
    run.execute()?;
    assert_eq!(run.swept()?, vec!["install.sh"]);
    Ok(())
}

/// Debian pre-release `.deb` names pass: `~` stays legal past the
/// first character.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn sweep_accepts_tilde_inside_asset_names() -> Result<()> {
    let run = sweep_harness(
        "[{\"name\":\"a\",\"os\":\"ubuntu-latest\"}]",
        &[("a", &[("tool_1.2.0~rc1_amd64.deb", b"x".as_slice())])],
    )?;
    run.execute()?;
    assert_eq!(run.swept()?, vec!["tool_1.2.0~rc1_amd64.deb"]);
    Ok(())
}

/// Pick harness: caller checkout plus pipeline dir, running the
/// linear pick script the way prepare does. Stderr is captured:
/// FAIL diagnostics print there, so assertions pin the reason.
struct PickRun {
    _temp: oxdock_fs::GuardedTempDir,
    root: GuardedPath,
    pipe: GuardedPath,
    out: GuardedPath,
    steps: Vec<oxdock_parser::Step>,
    stderr: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
}

fn pick_harness(files: &[(&str, &[u8])]) -> Result<PickRun> {
    let text = load_script("internal/pick-release-script.oxfile")?;
    let steps = oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("pick-release-script.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    for (name, bytes) in files {
        let path = root.join(name)?;
        setup.create_dir_all(&path.parent().context("parent")?)?;
        setup.write_file(&path, bytes)?;
    }
    let pipe = root.join("pipeline")?;
    let out = root.join("github_output")?;
    Ok(PickRun {
        _temp: temp,
        root,
        pipe,
        out,
        steps,
        stderr: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
    })
}

impl PickRun {
    fn execute(&self, release_oxfile: &str) -> Result<()> {
        let mut io = ExecIo::new();
        io.insert_inherit_env("RELEASE_OXFILE", release_oxfile);
        io.insert_inherit_env(
            "GITHUB_WORKSPACE",
            self.root.as_path().display().to_string(),
        );
        io.insert_inherit_env("PIPELINE_DIR", self.pipe.as_path().display().to_string());
        io.insert_inherit_env("GITHUB_OUTPUT", self.out.as_path().display().to_string());
        io.set_stderr(Some(self.stderr.clone()));
        oxdock_core::run_steps_with_lazy_snapshot_and_modules_and_entry(
            &self.root,
            &self.steps,
            io,
            Vec::new(),
            None,
        )?;
        Ok(())
    }

    fn outputs(&self) -> Result<String> {
        let reader = PathResolver::new_guarded(self.root.clone(), self.root.clone())?;
        reader.read_to_string(&self.out).context("read outputs")
    }

    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.stderr.lock().unwrap()).into_owned()
    }
}

/// Empty input selects OxDock's own release file from the pipeline
/// checkout: the default path needs no caller file at all.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn pick_defaults_to_oxdock_release() -> Result<()> {
    for empty in ["", "   "] {
        let run = pick_harness(&[])?;
        run.execute(empty)?;
        let expected = format!(
            "path={}/.github/scripts/release/oxdock-release.oxfile\n",
            engine_path(&run.pipe)
        );
        assert_eq!(
            to_forward_slashes(&run.outputs()?),
            expected,
            "empty input selects the default"
        );
    }
    Ok(())
}

/// A present workspace-relative script resolves against the caller
/// checkout, including nested paths.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn pick_accepts_workspace_relative_path() -> Result<()> {
    let run = pick_harness(&[("custom.oxfile", b"x"), ("sub/deep.oxfile", b"x")])?;
    run.execute("sub/deep.oxfile")?;
    let expected = format!("path={}/sub/deep.oxfile\n", engine_path(&run.root));
    assert_eq!(to_forward_slashes(&run.outputs()?), expected);
    Ok(())
}

/// Missing, absolute, drive-letter, parent-escape, backslash, and
/// newline inputs fail naming the rule instead of resolving.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn pick_rejects_bad_inputs() -> Result<()> {
    for (bad, needle) in [
        ("nope.oxfile", "not found in the caller checkout"),
        ("/tmp/x.oxfile", "workspace-relative"),
        ("C:\\x.oxfile", "without backslashes"),
        ("a\\b.oxfile", "without backslashes"),
        ("sub/../x.oxfile", "without '..'"),
        ("..\\x.oxfile", "without backslashes"),
        ("a\nb.oxfile", "single line without newlines"),
    ] {
        let run = pick_harness(&[("sub/x.oxfile", b"x")])?;
        let err = run.execute(bad).expect_err("bad input must fail");
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("EXIT requested with code 1"),
            "input {bad:?} exits closed: {rendered}"
        );
        assert!(
            run.stderr().contains(needle),
            "input {bad:?} names the rule ({needle}): {}",
            run.stderr()
        );
    }
    Ok(())
}

/// Symlinks fail closed instead of resolving: a committed symlink
/// pointing outside the checkout must never execute, and without
/// a resolver the script cannot tell inside from outside, so every
/// symlink is refused with a message naming the fix.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn pick_rejects_symlinks() -> Result<()> {
    let run = pick_harness(&[])?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.write_file(&run.root.join("real.oxfile")?, b"x")?;
    let real = run.root.join("real.oxfile")?;
    let link = run.root.join("link.oxfile")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(real.as_path(), link.as_path()).context("link fixture")?;
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(real.as_path(), link.as_path()).context("link fixture")?;
    let err = run.execute("link.oxfile").expect_err("symlink must fail");
    assert!(
        format!("{err:#}").contains("EXIT requested with code 1"),
        "symlink exits closed: {err:#}"
    );
    assert!(
        run.stderr().contains("not a symlink"),
        "symlink names the fix: {}",
        run.stderr()
    );
    Ok(())
}

/// Single-crate manifests resolve through [package.metadata.release]:
/// the metadata lookup checks the package table when no workspace
/// table exists. The bins lookup is exercised here; branch
/// precedence lives in release-helpers and takes plain strings.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn oxdock_resolve_reads_single_crate_package_metadata() -> Result<()> {
    let run = rust_lib_harness()?;
    let manifest = manifest_value(false, vec![(KEY_GITHUB_BINS, list_value(&["solo"]))]);
    let bins = run.call(
        "RESOLVE_BINS",
        vec![
            manifest.clone(),
            str_value(""),
            oxdock_core::Value::bool(true),
        ],
    )?;
    assert_eq!(bins, serde_json::json!(["solo"]));
    let ci = rel_lib_harness()?;
    let branch = ci.call(
        "RESOLVE_STAGING_BRANCH",
        vec![str_value("hotfix"), str_value("")],
    )?;
    assert_eq!(branch, serde_json::json!("hotfix"));
    Ok(())
}

/// CREATE_RELEASE_NOTES writes the fixed path and pins the
/// digest; empty body fails closed.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rel_create_release_notes_writes_fixed_path() -> Result<()> {
    let run = rel_lib_harness()?;
    run.call("CREATE_RELEASE_NOTES", vec![list_value(&["Hello.\n"])])?;
    assert_eq!(
        read_runner_notes(&run.root)?,
        format!("Hello.\n\n{}\n", credit_footer()),
        "a lone section writes the body plus the credit footer"
    );
    assert_eq!(
        read_runner_digest(&run.root)?.trim(),
        sha256_hex(format!("Hello.\n\n{}\n", credit_footer()).as_bytes()),
        "owner pins the digest beside the notes"
    );
    run.call(
        "CREATE_RELEASE_NOTES",
        vec![list_value(&["Extra note.", "Changelog body.\n\n"])],
    )?;
    assert_eq!(
        read_runner_notes(&run.root)?,
        format!("Extra note.\n\nChangelog body.\n\n{}\n", credit_footer()),
        "install section opens above the body, credit footer closes it"
    );
    assert_eq!(
        read_runner_digest(&run.root)?.trim(),
        sha256_hex(format!("Extra note.\n\nChangelog body.\n\n{}\n", credit_footer()).as_bytes()),
        "digest covers the joined bytes"
    );
    for body in ["  \n", ""] {
        let (_, stderr) = run.call_err(
            "CREATE_RELEASE_NOTES",
            vec![list_value(&["Extra note.", body])],
        );
        assert!(
            stderr.contains("empty"),
            "empty last section fails closed even with a section above it: {stderr}"
        );
    }
    Ok(())
}

/// CREATE_RELEASE_NOTES fails closed without the credit:
/// unset PIPELINE_DIR, a missing snippet, and a blank
/// snippet all refuse instead of shipping uncredited notes.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rel_create_release_notes_fails_closed_without_credit() -> Result<()> {
    let mut unset = rel_lib_harness()?;
    let root = unset.root.clone();
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    io.insert_inherit_env(
        "RUNNER_TEMP",
        root.join("runner-tmp")?.as_path().display().to_string(),
    );
    unset.io = io;
    let (chain, stderr) = unset.call_err("CREATE_RELEASE_NOTES", vec![list_value(&["Body.\n"])]);
    assert!(
        chain.contains("PIPELINE_DIR is unset") || stderr.contains("PIPELINE_DIR is unset"),
        "unset PIPELINE_DIR fails closed naming the requirement: {chain} {stderr}"
    );

    let mut missing = rel_lib_harness()?;
    missing
        .io
        .insert_inherit_env("PIPELINE_DIR", missing.root.as_path().display().to_string());
    let (chain, stderr) = missing.call_err("CREATE_RELEASE_NOTES", vec![list_value(&["Body.\n"])]);
    assert!(
        chain.contains("release-notes-credit.txt") || stderr.contains("release-notes-credit.txt"),
        "missing credit snippet fails closed naming the file: {chain} {stderr}"
    );

    let blank = rel_lib_harness()?;
    let setup = PathResolver::new_guarded(blank.root.clone(), blank.root.clone())?;
    setup.write_file(
        &blank
            .root
            .join("pipeline/.github/scripts/release/helpers/release-notes-credit.txt")?,
        b"  \n",
    )?;
    let (chain, stderr) = blank.call_err("CREATE_RELEASE_NOTES", vec![list_value(&["Body.\n"])]);
    assert!(
        chain.contains("credit snippet is empty") || stderr.contains("credit snippet is empty"),
        "blank credit snippet fails closed naming the guard: {chain} {stderr}"
    );
    Ok(())
}

/// CREATE_RELEASE_NOTES joins the appended sections in
/// list order (final top-to-bottom), one blank line at each
/// seam, skipping blank sections entirely: callers append
/// install, usage, and addendum above the changelog body as
/// necessary without conditional plumbing. A blank last
/// section (the changelog body) fails closed instead of
/// shipping section-only notes.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rel_create_release_notes_orders_sections_and_skips_blanks() -> Result<()> {
    let run = rel_lib_harness()?;
    run.call(
        "CREATE_RELEASE_NOTES",
        vec![list_value(&[
            "Install.\n",
            "",
            "Usage.\n",
            "\nAddendum.\n\n",
            "\nBody.\n",
        ])],
    )?;
    let want = format!(
        "Install.\n\nUsage.\n\nAddendum.\n\nBody.\n\n{}\n",
        credit_footer()
    );
    assert_eq!(
        read_runner_notes(&run.root)?,
        want,
        "sections join in list order with blanks skipped, one blank line per seam"
    );
    assert_eq!(
        read_runner_digest(&run.root)?.trim(),
        sha256_hex(want.as_bytes()),
        "digest covers the joined bytes"
    );
    for sections in [vec!["Addendum.\n", "  \n\n"], vec!["", "  \n"]] {
        let (chain, stderr) = run.call_err("CREATE_RELEASE_NOTES", vec![list_value(&sections)]);
        assert!(
            chain.contains("empty") || stderr.contains("empty"),
            "blank last section fails closed instead of shipping section-only notes: {chain} {stderr}"
        );
    }
    Ok(())
}

/// RESOLVE_RELEASE_USAGE_COMMANDS reads the declared
/// {title, command} entries in order with titles unvalidated
/// against github.bins (an arbitrary heading, and a second
/// entry for a shipped bin, both pass); absent key and empty
/// list both resolve to no entries.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_resolve_usage_commands_reads_entries_in_order() -> Result<()> {
    let run = rust_lib_harness()?;
    for manifest in [
        manifest_value(true, vec![]),
        manifest_value(
            true,
            vec![("release_usage_commands", oxdock_core::Value::list(vec![]))],
        ),
    ] {
        let entries = run.call("RESOLVE_RELEASE_USAGE_COMMANDS", vec![manifest])?;
        assert_eq!(
            entries,
            serde_json::json!([]),
            "absent or empty usage commands resolve to none"
        );
    }
    let manifest = manifest_value(
        true,
        vec![
            (KEY_GITHUB_BINS, list_value(&["demo"])),
            (
                "release_usage_commands",
                oxdock_core::Value::list(vec![
                    usage_entry_value("Not A Bin", "printf 'a\\n'"),
                    usage_entry_value("demo", "printf 'b\\n'"),
                ]),
            ),
        ],
    );
    let entries = run.call("RESOLVE_RELEASE_USAGE_COMMANDS", vec![manifest])?;
    assert_eq!(
        entries,
        serde_json::json!([
            {"title": "Not A Bin", "command": "printf 'a\\n'"},
            {"title": "demo", "command": "printf 'b\\n'"},
        ]),
        "entries keep declaration order and arbitrary titles"
    );
    Ok(())
}

/// Blank titles, blank commands, missing fields, duplicate
/// titles, newline titles, unknown keys, and non-string
/// fields each fail resolve naming the entry instead of
/// shipping a half-declared usage section.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_resolve_usage_commands_rejects_bad_entries() -> Result<()> {
    use std::collections::BTreeMap;
    let run = rust_lib_harness()?;
    let mut missing_title = BTreeMap::new();
    missing_title.insert("command".to_string(), str_value("printf 'a\\n'"));
    let mut extra_key = BTreeMap::new();
    extra_key.insert("title".to_string(), str_value("Demo"));
    extra_key.insert("command".to_string(), str_value("printf 'a\\n'"));
    extra_key.insert("extra".to_string(), str_value("nope"));
    let mut int_title = BTreeMap::new();
    int_title.insert("title".to_string(), oxdock_core::Value::int(123));
    int_title.insert("command".to_string(), str_value("printf 'a\\n'"));
    let cases: Vec<(Vec<oxdock_core::Value>, &str)> = vec![
        (
            vec![usage_entry_value("  ", "printf 'a\\n'")],
            "blank title",
        ),
        (vec![usage_entry_value("Demo", "  ")], "blank command"),
        (
            vec![oxdock_core::Value::map(missing_title)],
            "missing title",
        ),
        (
            vec![
                usage_entry_value("Demo", "printf 'a\\n'"),
                usage_entry_value("Demo", "printf 'b\\n'"),
            ],
            "duplicate",
        ),
        (
            vec![usage_entry_value("two\nlines", "printf 'a\\n'")],
            "newline",
        ),
        (vec![oxdock_core::Value::map(extra_key)], "unknown"),
        (vec![oxdock_core::Value::map(int_title)], "expected STRING"),
    ];
    for (entries, needle) in cases {
        let manifest = manifest_value(
            true,
            vec![("release_usage_commands", oxdock_core::Value::list(entries))],
        );
        let (chain, stderr) = run.call_err("RESOLVE_RELEASE_USAGE_COMMANDS", vec![manifest]);
        assert!(
            chain.contains(needle) || stderr.contains(needle),
            "bad usage entry must fail closed naming {needle}: {chain} {stderr}"
        );
    }
    Ok(())
}

/// CAPTURE_RELEASE_USAGE_SECTION runs each command once and
/// renders one `## Usage` section: the provenance `<sub>`
/// naming the runner OS/arch, then a `### <title>` fenced
/// block per entry holding exactly its stdout. The command
/// strings never appear in the section.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rel_capture_usage_section_renders_titles_and_provenance() -> Result<()> {
    let run = rel_lib_harness()?;
    run.manager.respond("demo-help", "demo output line\n");
    run.manager
        .respond("render-help", "render output\nsecond line\n");
    let section = run.call(
        "CAPTURE_RELEASE_USAGE_SECTION",
        vec![
            oxdock_core::Value::list(vec![
                usage_entry_value("Demo Tool", "demo-help # trailing comment"),
                usage_entry_value("demo", "render-help"),
            ]),
            str_value(""),
        ],
    )?;
    let want = indoc::indoc! {r#"
        ## Usage

        <sub>Captured on Linux (X64) by the release resolve job. Platform-specific wording or wrapping may differ on other operating systems.</sub>

        ### Demo Tool

        ```text
        demo output line
        ```

        ### demo

        ```text
        render output
        second line
        ```
    "#};
    assert_eq!(section, serde_json::json!(want.trim_end_matches('\n')));
    let section = section.as_str().context("usage section must be text")?;
    assert!(
        !section.contains("demo-help")
            && !section.contains("render-help")
            && !section.contains("trailing comment"),
        "command strings stay out of the notes: {section}"
    );
    let calls: Vec<String> = run
        .manager
        .calls()
        .iter()
        .filter_map(|call| match call {
            Call::Shell(script) if script.contains("-help") => Some(script.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        calls.len(),
        2,
        "each entry captures exactly once, in order: {calls:?}"
    );
    Ok(())
}

/// Empty entries capture to no section without reading the
/// runner env at all; a failed capture aborts at its RUN
/// step (the entry title rides the preceding stderr line;
/// see the #243 TODO in the capture owner), empty output
/// and a triple-backtick fence fail naming the entry, and
/// a missing runner OS, arch, or `PATH` fails naming the env
/// var instead of guessing a platform, while a non-blank
/// `$path_override` rescues an empty `PATH`. The runner-env
/// cases pin every inherit key capture reads (blank in
/// `bare` below) so ambient CI runner variables cannot
/// leak through the engine's `std::env` fallback.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rel_capture_usage_section_fails_closed() -> Result<()> {
    let mut bare = {
        let mut run = rel_lib_harness()?;
        let root = run.root.clone();
        let mut io = ExecIo::new();
        io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
        io.insert_inherit_env(
            "RUNNER_TEMP",
            root.join("runner-tmp")?.as_path().display().to_string(),
        );
        io.insert_inherit_env(
            "PIPELINE_DIR",
            root.join("pipeline")?.as_path().display().to_string(),
        );
        io.insert_inherit_env("RUNNER_OS", "");
        io.insert_inherit_env("RUNNER_ARCH", "");
        io.insert_inherit_env("PATH", "");
        run.io = io;
        run
    };
    let section = bare.call(
        "CAPTURE_RELEASE_USAGE_SECTION",
        vec![oxdock_core::Value::list(vec![]), str_value("")],
    )?;
    assert_eq!(
        section,
        serde_json::json!(""),
        "no entries means no section and no runner env read"
    );
    let (chain, stderr) = bare.call_err(
        "CAPTURE_RELEASE_USAGE_SECTION",
        vec![
            oxdock_core::Value::list(vec![usage_entry_value("Demo", "demo-help")]),
            str_value(""),
        ],
    );
    assert!(
        chain.contains("RUNNER_OS is not set") || stderr.contains("RUNNER_OS is not set"),
        "blank runner OS fails closed naming the env var: {chain} {stderr}"
    );
    bare.io.insert_inherit_env("RUNNER_OS", "Linux");
    {
        let (chain, stderr) = bare.call_err(
            "CAPTURE_RELEASE_USAGE_SECTION",
            vec![
                oxdock_core::Value::list(vec![usage_entry_value("Demo", "demo-help")]),
                str_value(""),
            ],
        );
        assert!(
            chain.contains("RUNNER_ARCH is not set") || stderr.contains("RUNNER_ARCH is not set"),
            "blank runner arch fails closed naming the env var: {chain} {stderr}"
        );
    }
    bare.io.insert_inherit_env("RUNNER_ARCH", "X64");
    bare.io.insert_inherit_env("PATH", "");
    {
        let (chain, stderr) = bare.call_err(
            "CAPTURE_RELEASE_USAGE_SECTION",
            vec![
                oxdock_core::Value::list(vec![usage_entry_value("Demo", "demo-help")]),
                str_value(""),
            ],
        );
        assert!(
            chain.contains("PATH is not set") || stderr.contains("PATH is not set"),
            "blank PATH with no override fails closed naming the env var: {chain} {stderr}"
        );
    }
    bare.manager.respond("demo-help", "demo output\n");
    let section = bare.call(
        "CAPTURE_RELEASE_USAGE_SECTION",
        vec![
            oxdock_core::Value::list(vec![usage_entry_value("Demo", "demo-help")]),
            str_value("/custom/cargo/bin"),
        ],
    )?;
    let section = section.as_str().context("usage section must be text")?;
    assert!(
        section.contains("Captured on Linux (X64)") && section.contains("demo output"),
        "a non-blank path override rescues an empty PATH: {section}"
    );

    let run = rel_lib_harness()?;
    run.manager.respond_fail("broken-help");
    run.manager.respond("empty-help", "  \n");
    run.manager.respond("fence-help", "before\n```text\nx\n");
    run.manager.respond_fail("broken-multi");
    for (command, needle) in [
        ("broken-help", "failed"),
        ("empty-help", "no output"),
        ("fence-help", "triple-backtick"),
        ("broken-multi; printf later", "failed"),
    ] {
        let (chain, stderr) = run.call_err(
            "CAPTURE_RELEASE_USAGE_SECTION",
            vec![
                oxdock_core::Value::list(vec![usage_entry_value("Demo", command)]),
                str_value(""),
            ],
        );
        assert!(
            (chain.contains(needle) || stderr.contains(needle))
                && (chain.contains("Demo") || stderr.contains("Demo")),
            "{command} capture must fail closed naming the entry and {needle}: {chain} {stderr}"
        );
    }
    // Direct capture callers get the same entry rules the
    // manifest resolver enforces (the one validator): blank
    // or newline titles, blank or newline commands, and
    // duplicate titles fail before any shell runs instead
    // of corrupting the notes, truncating at a newline, or
    // surfacing as raw shell syntax errors.
    let bad_entries: Vec<(Vec<oxdock_core::Value>, &str)> = vec![
        (vec![usage_entry_value("  ", "demo-help")], "blank title"),
        (vec![usage_entry_value("Demo", "  ")], "blank command"),
        (
            vec![usage_entry_value("two\nlines", "demo-help")],
            "newline",
        ),
        (
            vec![usage_entry_value("Demo", "demo-help\nrender-help")],
            "contains a newline",
        ),
        (
            vec![
                usage_entry_value("Demo", "demo-help"),
                usage_entry_value(" Demo ", "render-help"),
            ],
            "duplicate",
        ),
    ];
    for (entries, needle) in bad_entries {
        let (chain, stderr) = run.call_err(
            "CAPTURE_RELEASE_USAGE_SECTION",
            vec![oxdock_core::Value::list(entries), str_value("")],
        );
        assert!(
            chain.contains(needle) || stderr.contains(needle),
            "bad entry must fail closed naming {needle} before capture: {chain} {stderr}"
        );
    }
    Ok(())
}

/// Single-crate manifests report [package] version: MANIFEST_VERSION
/// falls back to the package table when no workspace table exists.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn oxdock_manifest_version_reads_single_crate_package() -> Result<()> {
    let run = cargo_lib_harness()?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.write_file(
        &run.root.join("Cargo.toml")?,
        indoc::indoc! {r#"
            [package]
            name = "solo"
            version = "1.2.3-solo"
        "#}
        .as_bytes(),
    )?;
    let version = run.call("MANIFEST_VERSION", Vec::new())?;
    assert_eq!(version, serde_json::json!("1.2.3-solo"));
    Ok(())
}

/// Non-virtual roots inherit [package] version from
/// [workspace.package]: MANIFEST_VERSION returns the workspace
/// value and never binds the inheritance table as STRING.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn oxdock_manifest_version_reads_workspace_inheritance() -> Result<()> {
    let run = cargo_lib_harness()?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.write_file(
        &run.root.join("Cargo.toml")?,
        indoc::indoc! {r#"
            [workspace]

            [workspace.package]
            version = "9.9.9-ws"

            [package]
            name = "demo"
            version.workspace = true
        "#}
        .as_bytes(),
    )?;
    let version = run.call("MANIFEST_VERSION", Vec::new())?;
    assert_eq!(version, serde_json::json!("9.9.9-ws"));
    Ok(())
}

/// Inheritance with no [workspace.package] version is a broken
/// manifest: the [package] fallback binds as STRING through
/// MAP_GET and fails closed instead of returning the table.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn oxdock_manifest_version_inheritance_without_workspace_version_fails() -> Result<()> {
    let run = cargo_lib_harness()?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.write_file(
        &run.root.join("Cargo.toml")?,
        indoc::indoc! {r#"
            [workspace]

            [package]
            name = "demo"
            version.workspace = true
        "#}
        .as_bytes(),
    )?;
    let (chain, stderr) = run.call_err("MANIFEST_VERSION", Vec::new());
    assert!(
        chain.contains("expected STRING, got MAP") || stderr.contains("expected STRING, got MAP"),
        "broken inheritance must fail closed naming the STRING bind: {chain} {stderr}"
    );
    Ok(())
}

/// Manifest value with a [package] repository spelling (`pkg`)
/// and an optional [workspace.package] repository (`ws`), for
/// the MANIFEST_REPOSITORY direct-call tests below.
fn manifest_with_repository(ws: Option<&str>, pkg: oxdock_core::Value) -> oxdock_core::Value {
    use std::collections::BTreeMap;
    let mut package = BTreeMap::new();
    package.insert("repository".to_string(), pkg);
    let mut table = BTreeMap::new();
    table.insert("package".to_string(), oxdock_core::Value::map(package));
    if let Some(repo) = ws {
        let mut ws_package = BTreeMap::new();
        ws_package.insert("repository".to_string(), str_value(repo));
        let mut workspace = BTreeMap::new();
        workspace.insert("package".to_string(), oxdock_core::Value::map(ws_package));
        table.insert("workspace".to_string(), oxdock_core::Value::map(workspace));
    }
    oxdock_core::Value::map(table)
}

/// Inheritance table spelling: `repository.workspace = true`.
fn inheritance_repository_value() -> oxdock_core::Value {
    use std::collections::BTreeMap;
    let mut table = BTreeMap::new();
    table.insert("workspace".to_string(), oxdock_core::Value::bool(true));
    oxdock_core::Value::map(table)
}

/// Repository derivation resolves [workspace.package] first: a
/// root package inheriting repository derives the latest base
/// from the workspace string and never binds the inheritance
/// table; a plain single-crate [package] repository falls back
/// verbatim. Driven through RESOLVE_INSTALLER_LATEST_BASE, the
/// exported derivation entry over MANIFEST_REPOSITORY.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_manifest_repository_inheritance_and_fallback() -> Result<()> {
    let run = rust_lib_harness()?;
    let inherited = run.call(
        "RESOLVE_INSTALLER_LATEST_BASE",
        vec![manifest_with_repository(
            Some("https://example.com/demo/demo"),
            inheritance_repository_value(),
        )],
    )?;
    assert_eq!(
        inherited,
        serde_json::json!("https://example.com/demo/demo/releases/latest/download")
    );
    let solo = run.call(
        "RESOLVE_INSTALLER_LATEST_BASE",
        vec![manifest_with_repository(
            None,
            str_value("https://example.com/solo/solo"),
        )],
    )?;
    assert_eq!(
        solo,
        serde_json::json!("https://example.com/solo/solo/releases/latest/download")
    );
    Ok(())
}

/// Inheritance with no [workspace.package] repository is a broken
/// manifest: the [package] fallback binds as STRING through
/// MAP_GET and fails closed instead of returning the table.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_manifest_repository_inheritance_without_workspace_fails() -> Result<()> {
    let run = rust_lib_harness()?;
    let (chain, stderr) = run.call_err(
        "RESOLVE_INSTALLER_LATEST_BASE",
        vec![manifest_with_repository(
            None,
            inheritance_repository_value(),
        )],
    );
    assert!(
        chain.contains("expected STRING, got MAP") || stderr.contains("expected STRING, got MAP"),
        "broken inheritance must fail closed naming the STRING bind: {chain} {stderr}"
    );
    Ok(())
}

/// Duplicate bins collapse preserving order: "demo demo" names one
/// product, not two identical matrix legs.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn oxdock_resolve_deduplicates_bins() -> Result<()> {
    let run = rust_lib_harness()?;
    let manifest = manifest_value(true, vec![(KEY_GITHUB_BINS, list_value(&["demo"]))]);
    let bins = run.call(
        "RESOLVE_BINS",
        vec![
            manifest,
            str_value("demo demo"),
            oxdock_core::Value::bool(true),
        ],
    )?;
    assert_eq!(bins, serde_json::json!(["demo"]), "duplicate bins collapse");
    Ok(())
}

/// Target resolution precedence: an explicit override wins over the
/// manifest list, which wins over the default five. Well-known
/// triples infer their runner; anything else names it inline as
/// triple@os. Repeats collapse preserving order.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_github_targets_precedence_and_shapes() -> Result<()> {
    let run = rust_lib_harness()?;
    let defaults = run.call(
        "RELEASE_TARGETS",
        vec![manifest_value(true, vec![]), str_value("")],
    )?;
    assert_eq!(
        defaults,
        serde_json::json!([
            "x86_64-unknown-linux-musl@ubuntu-latest",
            "aarch64-unknown-linux-musl@ubuntu-26.04-arm",
            "aarch64-apple-darwin@macos-latest",
            "x86_64-pc-windows-msvc@windows-latest",
            "aarch64-pc-windows-msvc@windows-11-arm",
        ]),
        "nothing configured resolves the default five"
    );
    let manifest = manifest_value(
        true,
        vec![(KEY_GITHUB_TARGETS, list_value(&["aarch64-apple-darwin"]))],
    );
    let specs = run.call("RELEASE_TARGETS", vec![manifest.clone(), str_value("")])?;
    assert_eq!(
        specs,
        serde_json::json!(["aarch64-apple-darwin@macos-latest"]),
        "the manifest list wins when no override is set"
    );
    let specs = run.call(
        "RELEASE_TARGETS",
        vec![manifest, str_value("x86_64-unknown-linux-musl")],
    )?;
    assert_eq!(
        specs,
        serde_json::json!(["x86_64-unknown-linux-musl@ubuntu-latest"]),
        "an explicit override wins over the manifest"
    );
    let specs = run.call(
        "RELEASE_TARGETS",
        vec![
            manifest_value(true, vec![]),
            str_value("riscv64gc-unknown-linux-gnu@ubuntu-latest riscv64gc-unknown-linux-gnu@ubuntu-latest"),
        ],
    )?;
    assert_eq!(
        specs,
        serde_json::json!(["riscv64gc-unknown-linux-gnu@ubuntu-latest"]),
        "custom triples name their runner inline and dedupe"
    );
    let specs = run.call(
        "RELEASE_TARGETS",
        vec![
            manifest_value(true, vec![(KEY_GITHUB_TARGETS, list_value(&[]))]),
            str_value(""),
        ],
    )?;
    assert_eq!(
        specs,
        serde_json::json!([]),
        "an explicitly empty manifest list resolves empty"
    );
    Ok(())
}

/// Unknown triples, malformed specs, and one triple on two runners
/// fail closed naming the rule instead of guessing a runner.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_lib_github_targets_rejects_bad_specs() -> Result<()> {
    let run = rust_lib_harness()?;
    for bad in [
        "mips-unknown-linux-gnu",
        "a@b@c",
        "@ubuntu-latest",
        "x86_64-unknown-linux-musl@",
        "-bad",
        "-bad@ubuntu-latest",
        "x86_64-unknown-linux-musl@-bad",
    ] {
        let err = run
            .call(
                "RELEASE_TARGETS",
                vec![manifest_value(true, vec![]), str_value(bad)],
            )
            .expect_err("bad target must fail");
        assert!(
            format!("{err:#}").contains("EXIT requested with code 1"),
            "input {bad:?} exits closed: {err:#}"
        );
    }
    let (chain, stderr) = run.call_err(
        "RELEASE_TARGETS",
        vec![
            manifest_value(true, vec![]),
            str_value(
                "x86_64-unknown-linux-musl@ubuntu-latest x86_64-unknown-linux-musl@self-hosted",
            ),
        ],
    );
    assert!(
        chain.contains("EXIT requested with code 1"),
        "duplicate triple exits closed: {chain}"
    );
    assert!(
        stderr.contains("duplicate release target triple"),
        "duplicate triple names the rule: {stderr}"
    );
    Ok(())
}

#[cfg(feature = "markdown")]
struct NotesRun {
    _temp: oxdock_fs::GuardedTempDir,
    root: GuardedPath,
    io: ExecIo,
    manager: RecordingManager,
    changelog_parsed: oxdock_parser::ParsedScript,
    changelog_entry: GuardedPath,
    rel_parsed: oxdock_parser::ParsedScript,
    rel_entry: GuardedPath,
}

/// Notes harness: changelog extractor plus fixed-path writer.
#[cfg(feature = "markdown")]
fn notes_lib_harness(changelog: &str) -> Result<NotesRun> {
    let changelog_text = load_helper_file("changelog-helpers.oxfile")?;
    let rel_text = load_helper_file("release-helpers.oxfile")?;
    let mut engine = oxdock_core::Engine::new();
    engine.register_module(oxdock_markdown_plugin::module());
    let changelog_parsed =
        oxdock_core::parse_script_with_modules_and_exports(&changelog_text, engine.module_table())
            .map_err(|err| anyhow::anyhow!("changelog-helpers.oxfile failed to parse: {err}"))?;
    let rel_parsed = oxdock_core::parse_script_with_modules_and_exports(
        &rel_text,
        oxdock_core::std_module_table(),
    )
    .map_err(|err| anyhow::anyhow!("release-helpers.oxfile failed to parse: {err}"))?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(&root.join("CHANGELOG.md")?, changelog.as_bytes())?;
    copy_helpers(&setup, &root)?;
    let changelog_entry = root.join(".github/scripts/release/helpers/changelog-helpers.oxfile")?;
    let rel_entry = root.join(".github/scripts/release/helpers/release-helpers.oxfile")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let runner_tmp = root.join("runner-tmp")?.as_path().display().to_string();
    io.insert_inherit_env("RUNNER_TEMP", runner_tmp);
    io.insert_inherit_env(
        "PIPELINE_DIR",
        root.join("pipeline")?.as_path().display().to_string(),
    );
    Ok(NotesRun {
        _temp: temp,
        root,
        io,
        manager: RecordingManager::new(),
        changelog_parsed,
        changelog_entry,
        rel_parsed,
        rel_entry,
    })
}

#[cfg(feature = "markdown")]
impl NotesRun {
    fn notes_file(&self) -> Result<GuardedPath> {
        Ok(self
            .root
            .join("runner-tmp")?
            .join("oxdock-release/release-notes.md")?)
    }

    fn read_notes(&self) -> Result<String> {
        let reader = PathResolver::new_guarded(self.root.clone(), self.root.clone())?;
        reader
            .read_to_string(&self.notes_file()?)
            .context("read notes")
    }

    fn pre(&self, io: ExecIo, markdown: bool) -> oxdock_core::PreRun<RecordingManager> {
        let modules = if markdown {
            vec![oxdock_markdown_plugin::module_with::<RecordingManager>()]
        } else {
            Vec::new()
        };
        let entry = if markdown {
            self.changelog_entry.clone()
        } else {
            self.rel_entry.clone()
        };
        oxdock_core::PreRun {
            io,
            modules,
            entry_file: Some(entry),
        }
    }

    fn fs(&self) -> Result<Box<dyn oxdock_fs::WorkspaceFs>> {
        Ok(Box::new(PathResolver::new_guarded(
            self.root.clone(),
            self.root.clone(),
        )?))
    }

    fn invoke_changelog(
        &self,
        func: &str,
        args: Vec<oxdock_core::Value>,
        io: ExecIo,
    ) -> std::result::Result<oxdock_core::Value, String> {
        let (value, _) = oxdock_core::call_once(oxdock_core::CallOnceInput {
            fs: self.fs().map_err(|err| format!("{err:#}"))?,
            process: self.manager.clone(),
            pre: self.pre(io, true),
            parsed: &self.changelog_parsed,
            func,
            args,
        })
        .map_err(|err| format!("{err:#}"))?;
        Ok(value)
    }

    fn invoke_rel(
        &self,
        func: &str,
        args: Vec<oxdock_core::Value>,
        io: ExecIo,
    ) -> std::result::Result<oxdock_core::Value, String> {
        let (value, _) = oxdock_core::call_once(oxdock_core::CallOnceInput {
            fs: self.fs().map_err(|err| format!("{err:#}"))?,
            process: self.manager.clone(),
            pre: self.pre(io, false),
            parsed: &self.rel_parsed,
            func,
            args,
        })
        .map_err(|err| format!("{err:#}"))?;
        Ok(value)
    }

    fn call(&self, version: &str, _confirm: &str) -> Result<String> {
        let changelog = self.release_notes(version)?;
        self.create(&changelog, "")
    }

    fn call_extra(&self, version: &str, _confirm: &str, extra: &str) -> Result<String> {
        let changelog = self.release_notes(version)?;
        self.create(&changelog, extra)
    }

    /// Compose final notes through the single creation owner:
    /// the harness appends install above changelog in final
    /// order, the DSL func owns the join, the write, and the
    /// digest.
    fn create(&self, changelog: &str, install: &str) -> Result<String> {
        self.invoke_rel(
            "CREATE_RELEASE_NOTES",
            vec![oxdock_core::Value::list(vec![
                str_value(install),
                str_value(changelog),
            ])],
            self.io.clone(),
        )
        .map_err(|rendered| anyhow::anyhow!("{rendered}"))?;
        self.read_notes()
    }

    fn call_err(&self, version: &str, _confirm: &str) -> (String, String) {
        let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut io = self.io.clone();
        io.set_stderr(Some(buffer.clone()));
        let err = self
            .invoke_changelog("GET_CHANGELOG_VERSION_NOTES", vec![str_value(version)], io)
            .expect_err("expected failure");
        (
            err,
            String::from_utf8_lossy(&buffer.lock().unwrap()).into_owned(),
        )
    }

    fn release_notes(&self, version: &str) -> Result<String> {
        let value = self
            .invoke_changelog(
                "GET_CHANGELOG_VERSION_NOTES",
                vec![str_value(version)],
                self.io.clone(),
            )
            .map_err(|rendered| anyhow::anyhow!("{rendered}"))?;
        let json: serde_json::Value =
            serde_json::from_str(&oxdock_core::call_result_json(&value)?)?;
        json.as_str()
            .map(str::to_string)
            .context("GET_CHANGELOG_VERSION_NOTES must return a string")
    }

    fn set(&self, notes: &str) -> Result<String> {
        self.create(notes, "")
    }
}

#[cfg(feature = "markdown")]
fn run_notes_gate(changelog: &str) -> Result<std::result::Result<String, String>> {
    let run = notes_lib_harness(changelog)?;
    match run.call(NOTES_VERSION, NOTES_VERSION) {
        Ok(notes) => Ok(Ok(notes)),
        Err(err) => Ok(Err(format!("{err:#}"))),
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

/// Golden pin: extractor + crate renderer through
/// CREATE_RELEASE_NOTES, byte for byte, install first.
#[test]
#[cfg(feature = "markdown")]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn release_notes_golden_changelog_plus_install_block() -> Result<()> {
    let changelog = indoc::indoc! {r#"
        # Changelog

        ## [9.9.9-t] - 2026-12-15

        ### Added

        - Thing one.

        ### Fixed

        - Thing two.

        ## [9.9.8-t] - 2026-12-01

        ### Added

        - Older thing.
    "#};
    let run = notes_lib_harness(changelog)?;
    let changelog_notes = run.release_notes(NOTES_VERSION)?;

    let cfg = oxdock_installer::InstallerConfig {
        latest_base: "https://github.com/acme/demo/releases/latest/download".to_string(),
        tag_base: "https://github.com/acme/demo/releases/download".to_string(),
        product: "oxdock".to_string(),
        variant: oxdock_installer::Variant::Oxdock,
        pinned_version: Some(NOTES_VERSION.to_string()),
        cargo_installs: vec![
            ("oxdock".to_string(), NOTES_VERSION.to_string()),
            ("oxdock-render".to_string(), NOTES_VERSION.to_string()),
        ],
        bins: vec!["oxdock".to_string(), "oxdock-render".to_string()],
    };
    let install_md = cfg.render_install_instructions(&[
        "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl",
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "x86_64-pc-windows-msvc",
        "aarch64-pc-windows-msvc",
    ])?;

    let final_notes = run.create(&changelog_notes, &install_md)?;
    let want = indoc::indoc! {r#"
        ## Install `oxdock` v9.9.9-t (`oxdock-render` also available)

        Supported platforms: Linux (x86_64), Linux (ARM64), macOS (ARM64), macOS (Intel), Windows (x86_64), and Windows (ARM64).

        ### Linux and macOS

        `oxdock`:

        ```sh
        curl -fsSL https://github.com/acme/demo/releases/download/v9.9.9-t/install.sh | bash
        ```

        `oxdock-render`:

        ```sh
        (export OXDOCK_PRODUCT=oxdock-render; curl -fsSL https://github.com/acme/demo/releases/download/v9.9.9-t/install.sh | bash)
        ```

        ### Windows

        `oxdock`:

        ```sh
        powershell -c "(irm https://github.com/acme/demo/releases/download/v9.9.9-t/install.ps1) | iex"
        ```

        `oxdock-render`:

        ```sh
        powershell -c "Set-Item Env:OXDOCK_PRODUCT oxdock-render; (irm https://github.com/acme/demo/releases/download/v9.9.9-t/install.ps1) | iex"
        ```

        ### Cargo

        ```sh
        cargo install --locked oxdock@9.9.9-t
        cargo install --locked oxdock-render@9.9.9-t
        ```

        ## [9.9.9-t] - 2026-12-15

        ### Added

        - Thing one.

        ### Fixed

        - Thing two.

        __CREDIT_FOOTER__
    "#}
    .replace("__CREDIT_FOOTER__", &credit_footer());
    assert_eq!(final_notes, want);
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
/// with no manifest, returning the fixture root and the plan JSON.
struct CustomResolve {
    _temp: oxdock_fs::GuardedTempDir,
    root: GuardedPath,
    entry: GuardedPath,
    parsed: oxdock_parser::ParsedScript,
    plan: serde_json::Value,
}

fn custom_template_resolve() -> Result<CustomResolve> {
    let text = load_script("release/generic-release-template.oxfile")?;
    let parsed =
        oxdock_core::parse_script_with_modules_and_exports(&text, oxdock_core::std_module_table())
            .map_err(|err| {
                anyhow::anyhow!("release/generic-release-template.oxfile failed to parse: {err}")
            })?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    copy_helpers(&setup, &root)?;
    let entry = root.join(".github/scripts/release/generic-release-template.oxfile")?;
    setup.create_dir_all(&entry.parent().context("parent")?)?;
    setup.write_file(&entry, text.as_bytes())?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let runner_tmp = root.join("runner-tmp")?.as_path().display().to_string();
    io.insert_inherit_env("RUNNER_TEMP", runner_tmp);
    io.insert_inherit_env(
        "PIPELINE_DIR",
        root.join("pipeline")?.as_path().display().to_string(),
    );
    let manager = RecordingManager::new();
    manager.respond("git log", "template commit\n");
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let (value, _) = oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: manager,
        pre: oxdock_core::PreRun {
            io,
            modules: Vec::new(),
            entry_file: Some(entry.clone()),
        },
        parsed: &parsed,
        func: "DO_RESOLVE",
        args: Vec::new(),
    })?;
    let plan: serde_json::Value = serde_json::from_str(&oxdock_core::call_result_json(&value)?)?;
    Ok(CustomResolve {
        _temp: temp,
        root,
        entry,
        parsed,
        plan,
    })
}

/// The template's resolve output passes the pipeline's own contract
/// gate: the same validator that guards the real pipeline accepts it,
/// with has_artifacts derived true for the three-leg matrix.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release/generic-release-template.oxfile from the repository checkout layout"
)]
fn custom_template_resolve_passes_contract() -> Result<()> {
    let run = custom_template_resolve()?;
    let text = load_script("internal/gha-release-contract.oxfile")?;
    let steps = oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("gha-release-contract.oxfile failed to parse: {err}"))?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    // Mirror the repo layout (entry under scripts/internal/,
    // helpers under scripts/release/helpers/) so the contract
    // script's relative IMPORT resolves as in CI.
    setup.create_dir_all(&run.root.join(".github/scripts/internal")?)?;
    let entry = run
        .root
        .join(".github/scripts/internal/gha-release-contract.oxfile")?;
    setup.write_file(&entry, text.as_bytes())?;
    copy_helpers(&setup, &run.root)?;
    let out = run.root.join("contract_output")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("RESOLVE_JSON", run.plan.to_string());
    io.insert_inherit_env("INPUTS_STAGING_BRANCH", "");
    io.insert_inherit_env("GITHUB_WORKSPACE", run.root.as_path().display().to_string());
    io.insert_inherit_env("GITHUB_OUTPUT", out.as_path().display().to_string());
    oxdock_core::run_steps_with_lazy_snapshot_and_modules_and_entry(
        &run.root,
        &steps,
        io,
        Vec::new(),
        Some(entry),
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
/// resolve declared: build output set must equal the swept set, so
/// neither the sweep nor the unattached-file check can fail.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release/generic-release-template.oxfile from the repository checkout layout"
)]
fn custom_template_build_matches_declared_assets() -> Result<()> {
    let run = custom_template_resolve()?;
    let legs = run.plan["legs"]
        .as_array()
        .context("plan must carry legs")?;
    assert_eq!(legs.len(), 3, "template must resolve three legs");
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.create_dir_all(&run.root.join("dist")?)?;
    let mut names: Vec<String> = Vec::new();
    for leg in legs {
        let name = leg
            .get("name")
            .and_then(|v| v.as_str())
            .context("every leg needs a name")?;
        names.push(name.to_string());
        setup.write_file(&run.root.join(&format!("dist/{name}.tar.gz"))?, b"fake")?;
    }
    let mut staged: Vec<String> = Vec::new();
    for leg in legs {
        let outdir = run.root.join("out")?;
        let mut io = ExecIo::new();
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
                entry_file: Some(run.entry.clone()),
            },
            parsed: &run.parsed,
            func: "DO_BUILD",
            args: vec![
                oxdock_core::Value::string(leg.to_string()),
                oxdock_core::Value::string(outdir.as_path().display().to_string()),
            ],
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

/// Publish arity and type gate the phase: missing or mistyped args
/// fail closed instead of guessing a live publish.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release/generic-release-template.oxfile from the repository checkout layout"
)]
fn custom_template_publish_rejects_bad_dry_run() -> Result<()> {
    let text = load_script("release/generic-release-template.oxfile")?;
    let parsed =
        oxdock_core::parse_script_with_modules_and_exports(&text, oxdock_core::std_module_table())
            .map_err(|err| {
                anyhow::anyhow!("release/generic-release-template.oxfile failed to parse: {err}")
            })?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    copy_helpers(&setup, &root)?;
    let entry = root.join(".github/scripts/release/generic-release-template.oxfile")?;
    setup.create_dir_all(&entry.parent().context("parent")?)?;
    setup.write_file(&entry, text.as_bytes())?;
    for dry in [true, false] {
        let mut io = ExecIo::new();
        io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
        io.insert_inherit_env(
            "RUNNER_TEMP",
            root.join("runner-tmp")?.as_path().display().to_string(),
        );
        let fs: Box<dyn oxdock_fs::WorkspaceFs> =
            Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
        oxdock_core::call_once(oxdock_core::CallOnceInput {
            fs,
            process: RecordingManager::new(),
            pre: oxdock_core::PreRun {
                io,
                modules: Vec::new(),
                entry_file: Some(entry.clone()),
            },
            parsed: &parsed,
            func: "DO_PUBLISH",
            args: vec![
                oxdock_core::Value::string("0.1.0".to_string()),
                oxdock_core::Value::string("/tmp/artifacts".to_string()),
                oxdock_core::Value::bool(dry),
            ],
        })?;
    }
    for args in [
        Vec::new(),
        vec![
            oxdock_core::Value::string("0.1.0".to_string()),
            oxdock_core::Value::string("/tmp/artifacts".to_string()),
        ],
    ] {
        let mut io = ExecIo::new();
        io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
        let fs: Box<dyn oxdock_fs::WorkspaceFs> =
            Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
        let err = match oxdock_core::call_once(oxdock_core::CallOnceInput {
            fs,
            process: RecordingManager::new(),
            pre: oxdock_core::PreRun {
                io,
                modules: Vec::new(),
                entry_file: Some(entry.clone()),
            },
            parsed: &parsed,
            func: "DO_PUBLISH",
            args,
        }) {
            Ok(_) => anyhow::bail!("bad publish args must fail the publish phase"),
            Err(err) => err,
        };
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("EXIT requested with code 1")
                || rendered.contains("arity")
                || rendered.contains("expects ")
                || rendered.contains("expected "),
            "bad dry-run value exits the publish phase: {rendered}"
        );
    }
    Ok(())
}

/// Resolve needs no GITHUB_OUTPUT: `oxdock --call DO_RESOLVE`
/// returns the plan as JSON and works out of the box as a local
/// plan preview.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads release/generic-release-template.oxfile from the repository checkout layout"
)]
fn custom_template_resolve_without_github_output_prints() -> Result<()> {
    let run = custom_template_resolve()?;
    assert_eq!(
        run.plan["version"],
        serde_json::json!("0.1.0"),
        "resolve returns the plan with no GITHUB_OUTPUT set"
    );
    Ok(())
}

/// Module top-level ENV reaches the module's own FUNCs across an
/// import: the release helpers set the cargo bin dir and the Windows
/// installer URLs once at the top of their file, and every FUNC below
/// spawns from that scope. If the boundary ever reverted it, bare
/// runners would lose `cargo` right after installing it. Pinned here
/// with a minimal two-file fixture so the invariant never silently
/// inverts again.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn module_top_level_env_reaches_imported_funcs() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("lib.oxfile")?,
        b"IMPORT [STD]\nENV PROBE_TOP_LEVEL=\"top-level-value\"\nFUNC SHOW(): STRING {\n  RETURN \"{{ env:PROBE_TOP_LEVEL }}\"\n}\nEXPORT SHOW\n",
    )?;
    let text = "IMPORT [STD, \"lib.oxfile\" AS LIB]\nWORKSPACE SYSTEM\nFUNC MAIN(): STRING {\n  RETURN LIB::SHOW()\n}\nEXPORT MAIN\n";
    let entry = root.join("main.oxfile")?;
    setup.write_file(&entry, text.as_bytes())?;
    let parsed =
        oxdock_core::parse_script_with_modules_and_exports(text, oxdock_core::std_module_table())
            .map_err(|err| anyhow::anyhow!("fixture entry failed to parse: {err}"))?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let (value, _) = oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: RecordingManager::new(),
        pre: oxdock_core::PreRun {
            io,
            modules: Vec::new(),
            entry_file: Some(entry),
        },
        parsed: &parsed,
        func: "MAIN",
        args: Vec::new(),
    })?;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&oxdock_core::call_result_json(&value)?)?,
        serde_json::json!("top-level-value"),
        "imported FUNC must see its own module top-level ENV"
    );
    Ok(())
}

/// DO_RESOLVE against the repository's real checked-in Cargo.toml:
/// the release must resolve both products over the default five
/// targets (10 legs). Synthetic fixtures hide a missing or
/// mistyped `[workspace.metadata.release]` table; this test fails
/// if the real manifest stops satisfying its own release.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
#[cfg(feature = "markdown")]
fn oxdock_resolve_against_real_manifest() -> Result<()> {
    let repo = repo_root()?;
    let guard = GuardedPath::new_root_from_str(&repo)?;
    let repo_resolver = PathResolver::new_guarded(guard.clone(), guard.clone())?;
    let real = repo_resolver
        .read_to_string(&guard.join("Cargo.toml")?)
        .context("read real Cargo.toml")?;
    let run = oxdock_harness(&real)?;
    let manifest_version = real
        .lines()
        .find_map(|line| {
            let trimmed = line.trim();
            trimmed
                .strip_prefix("version = \"")
                .and_then(|rest| rest.strip_suffix('"'))
                .map(str::to_string)
        })
        .context("real Cargo.toml must declare a version")?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.write_file(
        &run.root.join("CHANGELOG.md")?,
        format!("# Changelog\n\n## [{manifest_version}] - 2026-12-15\n\n### Added\n\n- Thing.\n")
            .as_bytes(),
    )?;
    // Resolve runs cargo now: metadata for the Cargo pairs and
    // the installer crate in print mode for the previewed
    // section. Script both before executing.
    run.manager.respond(
        "cargo metadata",
        &serde_json::json!({
            "packages": [
                {
                    "name": "oxdock",
                    "version": manifest_version,
                    "targets": [{"name": "oxdock", "kind": ["bin"]}],
                },
                {
                    "name": "oxdock-render",
                    "version": manifest_version,
                    "targets": [{"name": "oxdock-render", "kind": ["bin"]}],
                },
            ],
        })
        .to_string(),
    );
    run.simulate_installer_stdout("## Install\n\nFixture install section.\n");
    // The real manifest declares captured usage for both bins:
    // script each `cargo run` capture before executing.
    run.manager.respond(
        "cargo run --locked -p oxdock --all-features",
        "oxdock fixture usage\n",
    );
    run.manager.respond(
        "cargo run --locked -p oxdock-render --all-features",
        "oxdock-render fixture usage\n",
    );
    let plan = run.execute()?;
    let version = plan
        .get("version")
        .and_then(|v| v.as_str())
        .context("plan has a version string")?;
    assert!(
        !version.is_empty(),
        "real-manifest resolve must report a version"
    );
    assert_eq!(
        plan.get("staging_branch"),
        Some(&serde_json::json!("pre-release")),
        "real manifest staging branch"
    );
    let legs = plan.get("legs").context("plan has legs")?.clone();
    let names: Vec<&str> = legs
        .as_array()
        .context("legs is an array")?
        .iter()
        .map(|leg| leg.get("name").and_then(|n| n.as_str()).unwrap_or(""))
        .collect();
    let mut expected = Vec::new();
    for bin in ["oxdock", "oxdock-render"] {
        for triple in [
            "x86_64-unknown-linux-musl",
            "aarch64-unknown-linux-musl",
            "aarch64-apple-darwin",
            "x86_64-pc-windows-msvc",
            "aarch64-pc-windows-msvc",
        ] {
            expected.push(format!("{bin}-{triple}"));
        }
    }
    assert_eq!(
        names,
        expected.iter().map(String::as_str).collect::<Vec<_>>(),
        "real manifest must resolve 10 product-target legs in order"
    );
    let notes = read_runner_notes(&run.root)?;
    for needle in [
        "## Usage\n\n<sub>Captured on Linux (X64) by the release resolve job.",
        "### oxdock\n\n```text\noxdock fixture usage\n```",
        "### oxdock-render\n\n```text\noxdock-render fixture usage\n```",
    ] {
        assert!(
            notes.contains(needle),
            "real-manifest resolve must compose the captured usage section: {needle}"
        );
    }
    assert!(
        !notes.contains("cargo run"),
        "usage commands stay out of the notes: {notes}"
    );
    Ok(())
}

/// RUST::STAGING_BRANCH reads both manifest shapes, lets an
/// explicit override win, defaults when absent, and fails closed
/// on a present-but-blank release_branch.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_staging_branch_reads_both_manifest_shapes() -> Result<()> {
    let run = rust_lib_harness()?;
    for workspace in [true, false] {
        let manifest = manifest_value(workspace, vec![("release_branch", str_value("hotfix"))]);
        let branch = run.call("STAGING_BRANCH", vec![manifest, str_value("")])?;
        assert_eq!(branch, serde_json::json!("hotfix"));
        let manifest = manifest_value(workspace, vec![("release_branch", str_value("hotfix"))]);
        let branch = run.call("STAGING_BRANCH", vec![manifest, str_value("other")])?;
        assert_eq!(branch, serde_json::json!("other"), "override wins");
        let manifest = manifest_value(workspace, vec![]);
        let branch = run.call("STAGING_BRANCH", vec![manifest, str_value("")])?;
        assert_eq!(
            branch,
            serde_json::json!("pre-release"),
            "absent key defaults"
        );
        let manifest = manifest_value(workspace, vec![("release_branch", str_value("  "))]);
        let (_, stderr) = run.call_err("STAGING_BRANCH", vec![manifest, str_value("")]);
        assert!(
            stderr.contains("blank"),
            "blank release_branch must fail closed: {stderr}"
        );
    }
    Ok(())
}

/// SETUP_TARGET and CARGO_BUILD reject leading-hyphen slugs and
/// non-flag extra args before touching any runner.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn rust_build_guards_reject_bad_slugs_and_flags() -> Result<()> {
    let run = rust_lib_harness()?;
    for bad_target in ["-bad", "", ".lead-dot"] {
        let (_, stderr) = run.call_err("SETUP_TARGET", vec![str_value(bad_target)]);
        assert!(
            stderr.contains("invalid"),
            "SETUP_TARGET({bad_target:?}) must fail closed: {stderr}"
        );
    }
    let (_, stderr) = run.call_err(
        "CARGO_BUILD",
        vec![
            str_value("-bad"),
            str_value("x86_64-unknown-linux-musl"),
            oxdock_core::Value::list(Vec::new()),
        ],
    );
    assert!(
        stderr.contains("invalid"),
        "leading-hyphen product must fail: {stderr}"
    );
    let (_, stderr) = run.call_err(
        "CARGO_BUILD",
        vec![
            str_value("oxdock"),
            str_value("-bad"),
            oxdock_core::Value::list(Vec::new()),
        ],
    );
    assert!(
        stderr.contains("invalid"),
        "leading-hyphen target must fail: {stderr}"
    );
    for bad_flag in [
        "not-a-flag",
        "--all-features; rm -rf",
        "--flag with-space",
        "$(evil)",
    ] {
        let (_, stderr) = run.call_err(
            "CARGO_BUILD",
            vec![
                str_value("oxdock"),
                str_value("x86_64-unknown-linux-musl"),
                oxdock_core::Value::list(vec![str_value(bad_flag)]),
            ],
        );
        assert!(
            stderr.contains("invalid build arg"),
            "extra arg {bad_flag:?} must fail closed: {stderr}"
        );
    }
    Ok(())
}

/// Staged child env of the recorded `cargo build` invocation
/// (`RUN $argv` spawns direct argv, #481), index-aligned with the
/// call log.
fn cargo_child_env(run: &LibRun) -> std::collections::HashMap<String, String> {
    run.manager
        .calls()
        .iter()
        .zip(run.manager.call_envs().iter())
        .find_map(|(call, staged)| match call {
            Call::Argv(argv)
                if argv.first().map(String::as_str) == Some("cargo")
                    && argv.get(1).map(String::as_str) == Some("build") =>
            {
                Some(staged.clone())
            }
            _ => None,
        })
        .expect("cargo build invocation must be recorded")
}

/// Recorded executions of built `.exe` programs. The Windows
/// import check is passive (`WINDOWS_PE_IMPORTS`), so this
/// count stays zero on every leg: built exes are read as
/// files, never run (cross-arch exes could not run anyway).
fn exe_runs(run: &LibRun) -> usize {
    run.manager
        .calls()
        .iter()
        .filter(|call| match call {
            Call::Argv(argv) => argv.first().is_some_and(|arg| arg.ends_with(".exe")),
            Call::Shell(_) => false,
        })
        .count()
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

/// Minimal PE32+ image: one section whose import directory
/// names `import_dll`, with `embedded` bytes sitting in the
/// same section unreferenced (the .rdata-literal shape).
/// The check must judge only the imported name.
fn synthetic_pe(import_dll: &str, embedded: &str) -> Vec<u8> {
    const SECTION_RVA: u32 = 0x1000;
    const SECTION_RAW: usize = 0x200;
    let mut bytes = vec![0u8; 0x400];
    bytes[0] = b'M';
    bytes[1] = b'Z';
    put_u32(&mut bytes, 60, 64);
    bytes[64..68].copy_from_slice(b"PE\0\0");
    let coff = 68;
    put_u16(&mut bytes, coff + 2, 1);
    put_u16(&mut bytes, coff + 16, 240);
    let optional = coff + 20;
    put_u16(&mut bytes, optional, 0x20B);
    put_u32(&mut bytes, optional + 108, 16);
    put_u32(&mut bytes, optional + 112 + 8, SECTION_RVA);
    put_u32(&mut bytes, optional + 112 + 12, 40);
    let section = optional + 240;
    bytes[section..section + 8].copy_from_slice(b".idata\0\0");
    put_u32(&mut bytes, section + 8, 0x200);
    put_u32(&mut bytes, section + 12, SECTION_RVA);
    put_u32(&mut bytes, section + 16, 0x200);
    put_u32(&mut bytes, section + 20, SECTION_RAW as u32);
    let name_offset = SECTION_RAW + 40;
    let name_rva = SECTION_RVA + (name_offset - SECTION_RAW) as u32;
    put_u32(&mut bytes, SECTION_RAW + 12, name_rva);
    put_u32(&mut bytes, SECTION_RAW + 16, name_rva);
    bytes[name_offset..name_offset + import_dll.len()].copy_from_slice(import_dll.as_bytes());
    let embedded_offset = name_offset + import_dll.len() + 16;
    bytes[embedded_offset..embedded_offset + embedded.len()].copy_from_slice(embedded.as_bytes());
    bytes
}

/// CARGO_BUILD stages its per-target flags only on the branch
/// that uses them, with the cargo RUN inside the same block.
/// ENV inside IF is block-scoped and reverts at block exit
/// (the original shape silently shipped dynamic-CRT Windows
/// binaries), so the RUN moved inside instead. Branches that
/// stage nothing pass no empty RUSTFLAGS or CC_* at all: an
/// empty-but-present var would override cargo config rustflags
/// and break build scripts probing for presence. Windows legs
/// additionally check every produced exe's PE imports for
/// dynamic-CRT DLLs (passively, never executing them);
/// other legs never check.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn cargo_build_stages_target_flags_in_cargo_child_env() -> Result<()> {
    // Windows leg: static-CRT rustflags reach the cargo child,
    // and every produced exe (two synthetic PEs staged here,
    // since the mocked cargo produces none) passes the
    // passive import check. The embedded VCRUNTIME140.dll
    // string is unreferenced data: only imports count, so
    // the leg must pass with it present.
    let run = rust_lib_harness()?;
    let release_dir = run.root.join("target/x86_64-pc-windows-msvc/release")?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.create_dir_all(&release_dir)?;
    let clean_pe = synthetic_pe("KERNEL32.dll", "VCRUNTIME140.dll");
    setup.write_file(&release_dir.join("oxdock.exe")?, &clean_pe)?;
    setup.write_file(&release_dir.join("oxdock-render.exe")?, &clean_pe)?;
    run.call(
        "CARGO_BUILD",
        vec![
            str_value("oxdock"),
            str_value("x86_64-pc-windows-msvc"),
            list_value(&[]),
        ],
    )?;
    let staged = cargo_child_env(&run);
    assert_eq!(
        staged.get("RUSTFLAGS").map(String::as_str),
        Some("-C target-feature=+crt-static"),
        "Windows cargo child must carry the static-CRT rustflags: {staged:?}"
    );
    assert!(
        !staged.contains_key("CC_x86_64_unknown_linux_musl"),
        "Windows leg must not stage the x86_64 musl CC: {staged:?}"
    );
    assert!(
        !staged.contains_key("CC_aarch64_unknown_linux_musl"),
        "Windows leg must not stage the aarch64 musl CC: {staged:?}"
    );
    // The import check is passive: no built exe was executed.
    assert_eq!(
        exe_runs(&run),
        0,
        "Windows import check must never run built exes: {:?}",
        run.manager.calls()
    );
    // A darwin leg right after in the same run adds no check.
    run.call(
        "CARGO_BUILD",
        vec![
            str_value("oxdock"),
            str_value("aarch64-apple-darwin"),
            list_value(&[]),
        ],
    )?;
    assert_eq!(
        exe_runs(&run),
        0,
        "non-Windows legs must not run built exes: {:?}",
        run.manager.calls()
    );
    // Non-Windows leg: no rustflags staged at all, no check.
    let run = rust_lib_harness()?;
    run.call(
        "CARGO_BUILD",
        vec![
            str_value("oxdock"),
            str_value("aarch64-apple-darwin"),
            list_value(&[]),
        ],
    )?;
    let staged = cargo_child_env(&run);
    assert!(
        !staged.contains_key("RUSTFLAGS"),
        "non-Windows cargo child must leave RUSTFLAGS absent (present-but-empty would override cargo config): {staged:?}"
    );
    assert!(
        !staged.contains_key("CC_x86_64_unknown_linux_musl")
            && !staged.contains_key("CC_aarch64_unknown_linux_musl"),
        "non-musl leg must leave both CC vars absent: {staged:?}"
    );
    assert_eq!(exe_runs(&run), 0, "non-Windows legs must not run exes");
    // Musl leg on its matching host arch: the CC wrapper stages.
    let run = rust_lib_harness()?;
    run.manager.respond("uname -m", "x86_64\n");
    run.call(
        "CARGO_BUILD",
        vec![
            str_value("oxdock"),
            str_value("x86_64-unknown-linux-musl"),
            list_value(&[]),
        ],
    )?;
    let staged = cargo_child_env(&run);
    assert_eq!(
        staged
            .get("CC_x86_64_unknown_linux_musl")
            .map(String::as_str),
        Some("musl-gcc"),
        "matched musl host must stage musl-gcc: {staged:?}"
    );
    assert!(
        !staged.contains_key("RUSTFLAGS"),
        "musl cargo child must leave RUSTFLAGS absent: {staged:?}"
    );
    assert!(
        !staged.contains_key("CC_aarch64_unknown_linux_musl"),
        "matched x86_64 musl host must not stage the aarch64 CC: {staged:?}"
    );
    assert_eq!(exe_runs(&run), 0, "musl legs must not run exes");
    // Musl leg on the other host arch: neither wrapper stages
    // (absent, not empty: build scripts probing presence must
    // see unset), pinning that nothing stages a wrong-arch
    // wrapper.
    let run = rust_lib_harness()?;
    run.manager.respond("uname -m", "x86_64\n");
    run.call(
        "CARGO_BUILD",
        vec![
            str_value("oxdock"),
            str_value("aarch64-unknown-linux-musl"),
            list_value(&[]),
        ],
    )?;
    let staged = cargo_child_env(&run);
    assert!(
        !staged.contains_key("CC_aarch64_unknown_linux_musl"),
        "mismatched musl host must leave the CC absent, never empty: {staged:?}"
    );
    assert!(
        !staged.contains_key("CC_x86_64_unknown_linux_musl"),
        "mismatched musl host must not stage the other-arch CC: {staged:?}"
    );
    assert!(
        !staged.contains_key("RUSTFLAGS"),
        "musl cargo child must leave RUSTFLAGS absent: {staged:?}"
    );
    Ok(())
}

/// Windows legs fail closed when the build produced no exe to
/// check: shipping unchecked binaries is the silent
/// STATUS_DLL_NOT_FOUND failure the check exists to prevent.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn cargo_build_windows_leg_without_executables_fails_closed() -> Result<()> {
    let run = rust_lib_harness()?;
    let (_, stderr) = run.call_err(
        "CARGO_BUILD",
        vec![
            str_value("oxdock"),
            str_value("aarch64-pc-windows-msvc"),
            list_value(&[]),
        ],
    );
    assert!(
        stderr.contains("no Windows executables"),
        "missing exes must fail closed naming the unchecked stage: {stderr}"
    );
    assert!(
        run.manager.calls().iter().any(|call| matches!(
            call,
            Call::Argv(argv)
                if argv.first().map(String::as_str) == Some("cargo")
                    && argv.get(1).map(String::as_str) == Some("build")
        )),
        "cargo itself runs (mocked, direct argv) before the import gate"
    );
    Ok(())
}

/// A Windows leg whose built exe imports a dynamic-CRT DLL
/// fails closed, named by the imported DLL. The check is
/// passive: the exe is read as a file, never executed.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn cargo_build_windows_leg_fails_when_exe_imports_dynamic_crt() -> Result<()> {
    let run = rust_lib_harness()?;
    let release_dir = run.root.join("target/x86_64-pc-windows-msvc/release")?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.create_dir_all(&release_dir)?;
    setup.write_file(
        &release_dir.join("oxdock.exe")?,
        &synthetic_pe("VCRUNTIME140_1.dll", ""),
    )?;
    let (_, stderr) = run.call_err(
        "CARGO_BUILD",
        vec![
            str_value("oxdock"),
            str_value("x86_64-pc-windows-msvc"),
            list_value(&[]),
        ],
    );
    assert!(
        stderr.contains("VCRUNTIME140_1.dll") && stderr.contains("crt-static"),
        "dynamic-CRT import must fail naming the DLL and the flag: {stderr}"
    );
    assert_eq!(
        exe_runs(&run),
        0,
        "import check must never run built exes: {:?}",
        run.manager.calls()
    );
    Ok(())
}

/// Module top-level ENV reaches child processes spawned by the
/// module's own FUNCs: interpolation in RETURN is not enough, the
/// staged child env behind RUN must carry the value too.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn module_top_level_env_reaches_child_processes() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    setup.write_file(
        &root.join("lib.oxfile")?,
        b"IMPORT [STD]\nENV PROBE_TOP_LEVEL=\"top-level-value\"\nFUNC TOUCH(): STRING {\n  RUN \"echo hi\"\n  RETURN \"ok\"\n}\nEXPORT TOUCH\n",
    )?;
    let text = "IMPORT [STD, \"lib.oxfile\" AS LIB]\nWORKSPACE SYSTEM\nFUNC MAIN(): STRING {\n  RETURN LIB::TOUCH()\n}\nEXPORT MAIN\n";
    let entry = root.join("main.oxfile")?;
    setup.write_file(&entry, text.as_bytes())?;
    let parsed =
        oxdock_core::parse_script_with_modules_and_exports(text, oxdock_core::std_module_table())
            .map_err(|err| anyhow::anyhow!("fixture entry failed to parse: {err}"))?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    let manager = RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(root.clone(), root.clone())?);
    let (value, _) = oxdock_core::call_once(oxdock_core::CallOnceInput {
        fs,
        process: manager.clone(),
        pre: oxdock_core::PreRun {
            io,
            modules: Vec::new(),
            entry_file: Some(entry),
        },
        parsed: &parsed,
        func: "MAIN",
        args: Vec::new(),
    })?;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&oxdock_core::call_result_json(&value)?)?,
        serde_json::json!("ok"),
    );
    let envs = manager.call_envs();
    assert!(!envs.is_empty(), "RUN must stage at least one child env");
    assert!(
        envs.iter()
            .any(|staged| staged.get("PROBE_TOP_LEVEL").map(String::as_str)
                == Some("top-level-value")),
        "imported FUNC child env must carry its module top-level ENV: {envs:?}"
    );
    Ok(())
}

/// Finalize-gate harness: direct calls into gha-finalize.oxfile
/// with git and gh mocked by the recording manager.
fn finalize_lib_harness() -> Result<LibRun> {
    let text = load_script("internal/gha-finalize.oxfile")?;
    let parsed =
        oxdock_core::parse_script_with_modules_and_exports(&text, oxdock_core::std_module_table())
            .map_err(|err| {
                anyhow::anyhow!(
                    ".github/scripts/internal/gha-finalize.oxfile failed to parse: {err}"
                )
            })?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    copy_helpers(&setup, &root)?;
    let entry = root.join(".github/scripts/internal/gha-finalize.oxfile")?;
    setup.write_file(&entry, text.as_bytes())?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    Ok(LibRun {
        _temp: temp,
        root,
        entry,
        parsed,
        io,
        manager: RecordingManager::new(),
    })
}

/// The finalize gates must always parse: prepare's validate and
/// finalize's release job both call them, so a breaking language
/// change fails the PR that makes it, never release day.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads gha-finalize.oxfile from the repository checkout layout"
)]
fn finalize_gates_parse() -> Result<()> {
    let text = load_script("internal/gha-finalize.oxfile")?;
    oxdock_core::parse_script(&text)
        .map_err(|err| anyhow::anyhow!("gha-finalize.oxfile failed to parse: {err}"))?;
    Ok(())
}

/// Pre-build hook harness: direct calls into
/// prepare-release/pre-build-hook.oxfile against a tempdir checkout
/// fixture. The tracked check is argv-form, so `git ls-files`
/// answers ride `on_argv` hooks (`respond` covers shell-form
/// calls only); each test registers the listing it needs.
fn pre_build_hook_harness() -> Result<LibRun> {
    pre_build_hook_harness_inner(true)
}

/// Harness variant for the Remove-step environment: the
/// workflow CLEANUP step sets only GITHUB_WORKSPACE, so
/// `with_optional_env = false` removes GITHUB_OUTPUT and
/// PRE_BUILD_ARTIFACT from the inherited env outright
/// (deterministic even on a GitHub Actions host, where
/// GITHUB_OUTPUT exists in the real environment).
fn pre_build_hook_harness_inner(with_optional_env: bool) -> Result<LibRun> {
    let text = load_script("internal/prepare-release/pre-build-hook.oxfile")?;
    let parsed = oxdock_core::parse_script_with_modules_and_exports(
        &text,
        oxdock_core::std_module_table(),
    )
    .map_err(|err| {
        anyhow::anyhow!(
            ".github/scripts/internal/prepare-release/pre-build-hook.oxfile failed to parse: {err}"
        )
    })?;
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(root.clone(), root.clone())?;
    let entry = root.join(".github/scripts/internal/prepare-release/pre-build-hook.oxfile")?;
    setup.create_dir_all(&entry.parent().context("parent")?)?;
    setup.write_file(&entry, text.as_bytes())?;
    let gh_out = root.join("github-output.txt")?;
    setup.write_file(&gh_out, b"")?;
    let mut io = ExecIo::new();
    io.insert_inherit_env("GITHUB_WORKSPACE", root.as_path().display().to_string());
    if with_optional_env {
        io.insert_inherit_env("GITHUB_OUTPUT", gh_out.as_path().display().to_string());
        io.insert_inherit_env("PRE_BUILD_ARTIFACT", "");
    } else {
        io.remove_inherit_env("GITHUB_OUTPUT");
        io.remove_inherit_env("PRE_BUILD_ARTIFACT");
    }
    Ok(LibRun {
        _temp: temp,
        root,
        entry,
        parsed,
        io,
        manager: RecordingManager::new(),
    })
}

/// Answer the argv-form `git ls-files` probe with `listing`
/// (empty stdout = absent from the index).
fn pre_build_answer_ls_files(run: &LibRun, listing: &'static [u8]) {
    run.manager
        .on_argv(std::sync::Arc::new(move |argv: &[String]| {
            if argv.iter().any(|arg| arg == "ls-files") {
                Some(listing.to_vec())
            } else {
                None
            }
        }));
}

fn pre_build_write(run: &LibRun, rel: &str, contents: &str) -> Result<()> {
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let path = run.root.join(rel)?;
    if let Some(parent) = path.parent() {
        setup.create_dir_all(&parent)?;
    }
    setup.write_file(&path, contents.as_bytes())?;
    Ok(())
}

fn pre_build_hook_file(run: &LibRun) -> Result<()> {
    pre_build_write(run, ".oxdock/hooks/pre-build.oxfile", "# caller hook\n")
}

fn pre_build_output(run: &LibRun) -> Result<String> {
    let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    reader
        .read_to_string(&run.root.join("github-output.txt")?)
        .map_err(|err| anyhow::anyhow!("{err}"))
}

/// A failed DETECT must publish no step outputs: the runner
/// parses GITHUB_OUTPUT even on failed steps, so any line
/// written before a FAIL would leak a gate the check meant
/// to refuse.
fn pre_build_assert_output_empty(run: &LibRun) -> Result<()> {
    let out = pre_build_output(run)?;
    assert!(
        out.is_empty(),
        "a failed DETECT must write no step outputs: {out:?}"
    );
    Ok(())
}

fn pre_build_set_artifact(run: &mut LibRun, value: &str) {
    run.io.insert_inherit_env("PRE_BUILD_ARTIFACT", value);
}

fn pre_build_call_err(run: &LibRun, func: &str) -> String {
    let (chain, stderr) = run.call_err(func, Vec::new());
    format!("{chain}\n{stderr}")
}

/// The pre-build hook gates must always parse: the build job
/// calls them on the pinned engine, so a breaking language
/// change fails the PR that makes it, never release day.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads prepare-release/pre-build-hook.oxfile from the repository checkout layout"
)]
fn pre_build_hook_gates_parse() -> Result<()> {
    let text = load_script("internal/prepare-release/pre-build-hook.oxfile")?;
    oxdock_core::parse_script(&text).map_err(|err| {
        anyhow::anyhow!(
            ".github/scripts/internal/prepare-release/pre-build-hook.oxfile failed to parse: {err}"
        )
    })?;
    Ok(())
}

/// Hook present, no artifact configured: DETECT reports the
/// hook only, and the git probe never runs (no staging will
/// be cleared or removed, so nothing needs proving).
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn pre_build_detect_writes_present_without_artifact() -> Result<()> {
    let run = pre_build_hook_harness()?;
    pre_build_hook_file(&run)?;
    run.call("DETECT", Vec::new())?;
    let out = pre_build_output(&run)?;
    assert!(
        out.contains("present=true"),
        "hook present must be reported: {out:?}"
    );
    assert!(
        !out.contains("download=true"),
        "no artifact configured must not request a download: {out:?}"
    );
    assert!(
        !oxdock_logic_tests::recording::argv_calls(&run.manager.calls())
            .iter()
            .any(|argv| argv.iter().any(|arg| arg == "ls-files")),
        "the tracked check must not run without an artifact"
    );
    Ok(())
}

/// Hook plus artifact: DETECT probes the index case-folded,
/// clears stale staging, and reports both outputs.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn pre_build_detect_downloads_and_clears_stale() -> Result<()> {
    let mut run = pre_build_hook_harness()?;
    pre_build_hook_file(&run)?;
    pre_build_write(&run, ".oxdock-pre-build-artifact/stale.txt", "stale\n")?;
    pre_build_set_artifact(&mut run, "demo-artifact");
    pre_build_answer_ls_files(&run, b"");
    run.call("DETECT", Vec::new())?;
    let out = pre_build_output(&run)?;
    assert!(
        out.contains("present=true") && out.contains("download=true"),
        "both outputs must be written: {out:?}"
    );
    assert!(
        !run.root
            .join(".oxdock-pre-build-artifact")?
            .as_path()
            .exists(),
        "stale staging must be cleared before download"
    );
    let argvs = oxdock_logic_tests::recording::argv_calls(&run.manager.calls());
    assert!(
        argvs.contains(&vec![
            "git".to_string(),
            "ls-files".to_string(),
            ":(icase).oxdock-pre-build-artifact".to_string(),
        ]),
        "the tracked check must query the index case-insensitively: {argvs:?}"
    );
    Ok(())
}

/// Malformed artifact names fail in DETECT, before any
/// download step sees them. The adjacent legal shape (inner
/// space, dot) still passes.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn pre_build_detect_rejects_malformed_artifact_names() -> Result<()> {
    for bad in [
        "   ",
        " artifact",
        "artifact ",
        "a\tb",
        "a\nb",
        "a\rb",
        "..",
        "a..b",
        "a/b",
        "a\\b",
        "a:b",
        "a*b",
        "a?b",
        "a\"b",
        "a<b",
        "a>b",
        "a|b",
    ] {
        let mut run = pre_build_hook_harness()?;
        pre_build_hook_file(&run)?;
        pre_build_set_artifact(&mut run, bad);
        let diag = pre_build_call_err(&run, "DETECT");
        assert!(
            diag.contains("pre_build_artifact"),
            "malformed artifact name {bad:?} must fail in DETECT: {diag}"
        );
        pre_build_assert_output_empty(&run)?;
    }
    let mut run = pre_build_hook_harness()?;
    pre_build_hook_file(&run)?;
    pre_build_set_artifact(&mut run, "my artifact.v2");
    pre_build_answer_ls_files(&run, b"");
    run.call("DETECT", Vec::new())?;
    assert!(
        pre_build_output(&run)?.contains("download=true"),
        "an inner space and dot are legal in an artifact name"
    );
    Ok(())
}

/// Every component of the hook path is probed no-follow: a
/// symlinked `.oxdock`, `.oxdock/hooks`, hook file, or broken
/// hook link fails in DETECT instead of executing through it.
#[test]
#[cfg_attr(miri, ignore = "exercises real symlinks; blocked under Miri isolation")]
fn pre_build_detect_rejects_symlink_chain() -> Result<()> {
    use oxdock_fs::SymlinkTargetKind;
    for case in ["dot-oxdock", "hooks", "hook-file", "broken-hook"] {
        let mut run = pre_build_hook_harness()?;
        if !oxdock_sys_test_utils::can_create_symlinks(run.root.as_path()) {
            eprintln!("skipping: symlink creation unavailable on this host");
            continue;
        }
        let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
        let make_link = |target, kind: SymlinkTargetKind, rel: &str| -> Result<()> {
            let dst = run.root.join(rel)?;
            if let Some(parent) = dst.parent() {
                setup.create_dir_all(&parent)?;
            }
            setup.symlink_with_target(target, kind, &dst)?;
            Ok(())
        };
        match case {
            "dot-oxdock" => {
                pre_build_write(&run, "elsewhere/hooks/pre-build.oxfile", "# outside\n")?;
                let target = run.root.join("elsewhere")?;
                make_link(target.as_path(), SymlinkTargetKind::Dir, ".oxdock")?;
            }
            "hooks" => {
                pre_build_write(&run, "elsewhere/pre-build.oxfile", "# outside\n")?;
                pre_build_write(&run, ".oxdock/keep.txt", "")?;
                let target = run.root.join("elsewhere")?;
                make_link(target.as_path(), SymlinkTargetKind::Dir, ".oxdock/hooks")?;
            }
            "hook-file" => {
                pre_build_write(&run, "real-hook.oxfile", "# real\n")?;
                pre_build_write(&run, ".oxdock/hooks/keep.txt", "")?;
                let target = run.root.join("real-hook.oxfile")?;
                make_link(
                    target.as_path(),
                    SymlinkTargetKind::File,
                    ".oxdock/hooks/pre-build.oxfile",
                )?;
            }
            _ => {
                pre_build_write(&run, ".oxdock/hooks/keep.txt", "")?;
                let target = run.root.join("missing.oxfile")?;
                make_link(
                    target.as_path(),
                    SymlinkTargetKind::File,
                    ".oxdock/hooks/pre-build.oxfile",
                )?;
            }
        }
        pre_build_set_artifact(&mut run, "art");
        let diag = pre_build_call_err(&run, "DETECT");
        assert!(
            diag.contains("must not be reached through a symlink"),
            "symlink case {case} must fail in DETECT: {diag}"
        );
        pre_build_assert_output_empty(&run)?;
    }
    Ok(())
}

/// A hook path that exists as a directory is not a hook:
/// DETECT fails closed instead of silently skipping it.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn pre_build_detect_rejects_non_regular_hook() -> Result<()> {
    let run = pre_build_hook_harness()?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    setup.create_dir_all(&run.root.join(".oxdock/hooks/pre-build.oxfile")?)?;
    let diag = pre_build_call_err(&run, "DETECT");
    assert!(
        diag.contains("exists but is not a regular file"),
        "a directory at the hook path must fail in DETECT: {diag}"
    );
    pre_build_assert_output_empty(&run)?;
    Ok(())
}

/// A regular file at `.oxdock` or `.oxdock/hooks` ends the
/// probe chain as absent: clean exit with no artifact
/// configured, the missing-hook failure with one. Descendants
/// under a non-directory are never probed.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn pre_build_detect_treats_non_directory_parents_as_absent() -> Result<()> {
    for (parent, artifact) in [
        (".oxdock", ""),
        (".oxdock", "art"),
        (".oxdock/hooks", ""),
        (".oxdock/hooks", "art"),
    ] {
        let mut run = pre_build_hook_harness()?;
        pre_build_write(&run, parent, "not a directory\n")?;
        pre_build_set_artifact(&mut run, artifact);
        if artifact.is_empty() {
            run.call("DETECT", Vec::new())?;
        } else {
            let diag = pre_build_call_err(&run, "DETECT");
            assert!(
                diag.contains("does not exist in the caller checkout"),
                "non-directory parent {parent} with an artifact set must fail as missing: {diag}"
            );
        }
        pre_build_assert_output_empty(&run)?;
    }
    Ok(())
}

/// A git-tracked staging path (here: the probe reports the
/// `:(icase)` match) fails DETECT and the tracked bytes stay
/// exactly as checked out.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn pre_build_detect_rejects_tracked_staging_path() -> Result<()> {
    let mut run = pre_build_hook_harness()?;
    pre_build_hook_file(&run)?;
    pre_build_write(
        &run,
        ".oxdock-pre-build-artifact/keep.txt",
        "caller bytes\n",
    )?;
    pre_build_set_artifact(&mut run, "art");
    pre_build_answer_ls_files(&run, b".oxdock-pre-build-artifact/keep.txt\n");
    let diag = pre_build_call_err(&run, "DETECT");
    assert!(
        diag.contains("tracked by git in the caller checkout"),
        "a tracked staging path must fail in DETECT: {diag}"
    );
    pre_build_assert_output_empty(&run)?;
    let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let kept = reader.read_to_string(&run.root.join(".oxdock-pre-build-artifact/keep.txt")?)?;
    assert_eq!(kept, "caller bytes\n", "tracked bytes must survive DETECT");
    Ok(())
}

/// Artifact configured without a hook file fails in DETECT
/// instead of mid-build.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn pre_build_detect_rejects_missing_hook_when_artifact_set() -> Result<()> {
    let mut run = pre_build_hook_harness()?;
    pre_build_set_artifact(&mut run, "art");
    let diag = pre_build_call_err(&run, "DETECT");
    assert!(
        diag.contains("does not exist in the caller checkout"),
        "a missing hook with an artifact set must fail in DETECT: {diag}"
    );
    pre_build_assert_output_empty(&run)?;
    Ok(())
}

/// CLEANUP removes staged trees, a stale staging symlink by
/// unlinking the link itself, and tolerates an absent path.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn pre_build_cleanup_removes_staging() -> Result<()> {
    use oxdock_fs::SymlinkTargetKind;
    let run = pre_build_hook_harness()?;
    pre_build_write(&run, ".oxdock-pre-build-artifact/payload.txt", "data\n")?;
    run.call("CLEANUP", Vec::new())?;
    assert!(
        !run.root
            .join(".oxdock-pre-build-artifact")?
            .as_path()
            .exists(),
        "CLEANUP must remove the staging tree"
    );
    run.call("CLEANUP", Vec::new())?;
    if oxdock_sys_test_utils::can_create_symlinks(run.root.as_path()) {
        pre_build_write(&run, "elsewhere/keep.txt", "precious\n")?;
        let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
        let dst = run.root.join(".oxdock-pre-build-artifact")?;
        let target = run.root.join("elsewhere")?;
        setup.symlink_with_target(target.as_path(), SymlinkTargetKind::Dir, &dst)?;
        run.call("CLEANUP", Vec::new())?;
        assert!(
            !dst.as_path().exists(),
            "CLEANUP must unlink a staging symlink itself"
        );
        let reader = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
        let kept = reader.read_to_string(&run.root.join("elsewhere/keep.txt")?)?;
        assert_eq!(
            kept, "precious\n",
            "the symlink target must survive CLEANUP"
        );
    }
    Ok(())
}

/// The Remove-step env sets only GITHUB_WORKSPACE: with
/// GITHUB_OUTPUT and PRE_BUILD_ARTIFACT removed from the
/// inherited env, INHERIT_ENV of a host-absent name stays
/// absent silently and CLEANUP still removes staging.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn pre_build_cleanup_without_optional_env() -> Result<()> {
    let run = pre_build_hook_harness_inner(false)?;
    pre_build_write(&run, ".oxdock-pre-build-artifact/payload.txt", "data\n")?;
    run.call("CLEANUP", Vec::new())?;
    assert!(
        !run.root
            .join(".oxdock-pre-build-artifact")?
            .as_path()
            .exists(),
        "CLEANUP must remove staging without PRE_BUILD_ARTIFACT inherited"
    );
    Ok(())
}

/// Tag identity with no remote tag and no local tag: probes origin,
/// finds nothing, drops nothing, fetches nothing.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_check_tag_identity_clean_when_no_tag_anywhere() -> Result<()> {
    let run = finalize_lib_harness()?;
    run.manager.respond("ls-remote", "");
    run.manager.respond("rev-parse -q --verify", "STALE_ABSENT");
    run.call("CHECK_TAG_IDENTITY", vec![str_value("1.2.3")])?;
    let calls = run.manager.calls();
    let shells = oxdock_logic_tests::recording::shell_calls(&calls);
    assert!(
        shells.iter().any(|s| s.contains("ls-remote")),
        "must probe origin: {shells:?}"
    );
    assert!(
        !shells.iter().any(|s| s.contains("fetch")),
        "no fetch with no remote tag: {shells:?}"
    );
    assert!(
        !shells.iter().any(|s| s.contains("tag -d")),
        "no local tag to drop: {shells:?}"
    );
    Ok(())
}

/// Tag identity with no remote tag but a stale local tag: the local
/// tag is dropped so it can never ride a later push.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_check_tag_identity_drops_stale_local_tag() -> Result<()> {
    let run = finalize_lib_harness()?;
    run.manager.respond("ls-remote", "");
    run.manager.respond("rev-parse -q --verify", "abc123");
    run.call("CHECK_TAG_IDENTITY", vec![str_value("1.2.3")])?;
    let calls = run.manager.calls();
    let shells = oxdock_logic_tests::recording::shell_calls(&calls);
    assert!(
        shells.iter().any(|s| s.contains("tag -d")),
        "stale local tag must drop: {shells:?}"
    );
    assert!(
        !shells.iter().any(|s| s.contains("fetch")),
        "no fetch with no remote tag: {shells:?}"
    );
    Ok(())
}

/// Tag identity with the remote tag at HEAD: fetches, compares, passes.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_check_tag_identity_passes_when_remote_matches_head() -> Result<()> {
    let run = finalize_lib_harness()?;
    run.manager
        .respond("ls-remote", "abc123\trefs/tags/v1.2.3\n");
    run.manager.respond("rev-parse HEAD", "abc123\n");
    run.manager.respond("rev-list", "abc123\n");
    run.call("CHECK_TAG_IDENTITY", vec![str_value("1.2.3")])?;
    let calls = run.manager.calls();
    let shells = oxdock_logic_tests::recording::shell_calls(&calls);
    assert!(
        shells.iter().any(|s| s.contains("fetch --force")),
        "must refresh the local ref: {shells:?}"
    );
    Ok(())
}

/// Tag identity with the remote tag at another commit: fails closed
/// naming the mismatch, before anything publishes.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_check_tag_identity_fails_when_remote_points_elsewhere() -> Result<()> {
    let run = finalize_lib_harness()?;
    run.manager
        .respond("ls-remote", "abc123\trefs/tags/v1.2.3\n");
    run.manager.respond("rev-parse HEAD", "abc123\n");
    run.manager.respond("rev-list", "def456\n");
    let (_, stderr) = run.call_err("CHECK_TAG_IDENTITY", vec![str_value("1.2.3")]);
    assert!(
        stderr.contains("already exists"),
        "mismatch must fail closed: {stderr}"
    );
    assert!(
        stderr.contains("def456"),
        "mismatch names the tag commit: {stderr}"
    );
    Ok(())
}

/// Tag and confirm round-trip at HEAD: force-tags, pushes, confirms.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_tag_and_confirm_round_trip_at_head() -> Result<()> {
    let run = finalize_lib_harness()?;
    run.manager.respond("rev-parse HEAD", "abc123\n");
    run.manager.respond("rev-list", "abc123\n");
    run.call("TAG_RELEASE", vec![str_value("1.2.3")])?;
    run.call("CONFIRM_TAG_IDENTITY", vec![str_value("1.2.3")])?;
    let calls = run.manager.calls();
    let shells = oxdock_logic_tests::recording::shell_calls(&calls);
    assert!(
        shells.iter().any(|s| s.contains("git tag -f")),
        "must force-point the tag: {shells:?}"
    );
    assert!(
        shells.iter().any(|s| s.contains("git push origin")),
        "must push the tag: {shells:?}"
    );
    Ok(())
}

/// Confirm rejects a tag pointing elsewhere: wrong-version binaries
/// can never hide under an old tag.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_confirm_rejects_tag_pointing_elsewhere() -> Result<()> {
    let run = finalize_lib_harness()?;
    run.manager.respond("rev-parse HEAD", "abc123\n");
    run.manager.respond("rev-list", "def456\n");
    let (_, stderr) = run.call_err("CONFIRM_TAG_IDENTITY", vec![str_value("1.2.3")]);
    assert!(
        stderr.contains("points at"),
        "confirm must fail closed: {stderr}"
    );
    Ok(())
}

/// Staged bundle fixture: real files under the harness root with
/// real digests. VERIFY_BUNDLE reads the filesystem, so only git
/// and gh stay mocked (and VERIFY needs neither: a clean run
/// spawns no child process at all).
struct BundlePaths {
    staging: String,
    artifacts: String,
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn stage_bundle(run: &LibRun, notes: &[u8], assets: &[(&str, &[u8])]) -> Result<BundlePaths> {
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    let artifacts = run.root.join("staging/artifacts")?;
    setup.create_dir_all(&artifacts)?;
    setup.write_file(&staging.join("release-notes.md")?, notes)?;
    setup.write_file(
        &staging.join("release-notes.sha256")?,
        sha256_hex(notes).as_bytes(),
    )?;
    let mut list = String::new();
    let mut sums = String::new();
    for (name, bytes) in assets {
        setup.write_file(&artifacts.join(name)?, bytes)?;
        list.push_str(name);
        list.push('\n');
        sums.push_str(&sha256_hex(bytes));
        sums.push_str("  ");
        sums.push_str(name);
        sums.push('\n');
    }
    setup.write_file(&staging.join("swept-assets.txt")?, list.as_bytes())?;
    setup.write_file(&staging.join("SHA256SUMS")?, sums.as_bytes())?;
    Ok(BundlePaths {
        staging: engine_path(&staging),
        artifacts: engine_path(&artifacts),
    })
}

fn verify_ok(run: &LibRun, paths: &BundlePaths, want: bool) -> Result<()> {
    run.call(
        "VERIFY_BUNDLE",
        vec![
            str_value(&paths.staging),
            str_value(&paths.artifacts),
            oxdock_core::Value::bool(want),
        ],
    )?;
    assert!(
        run.manager.calls().is_empty(),
        "verify is fully native: no child process may spawn"
    );
    Ok(())
}

fn verify_err(run: &LibRun, staging: &str, artifacts: &str, want: bool) -> String {
    let (_, stderr) = run.call_err(
        "VERIFY_BUNDLE",
        vec![
            str_value(staging),
            str_value(artifacts),
            oxdock_core::Value::bool(want),
        ],
    );
    stderr
}

/// Release creation with artifacts attaches SHA256SUMS first, then
/// exactly the swept set, after deleting any existing release.
/// The attach loop reads the validated list file through ENV-only
/// staging paths (no argv spread, no bundle bytes in shell words).
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_create_release_attaches_swept_set() -> Result<()> {
    let run = finalize_lib_harness()?;
    let paths = stage_bundle(&run, b"notes\n", &[("a.tar.gz", b"A"), ("b.tar.gz", b"B")])?;
    run.call(
        "CREATE_RELEASE",
        vec![
            str_value("1.2.3"),
            oxdock_core::Value::bool(true),
            str_value(&paths.staging),
        ],
    )?;
    let calls = run.manager.calls();
    let shells = oxdock_logic_tests::recording::shell_calls(&calls);
    assert!(
        shells.iter().any(|s| s.contains("gh release delete")),
        "delete-then-create: {shells:?}"
    );
    assert!(
        shells.iter().any(|s| s.contains("gh release create")
            && s.contains("swept-assets.txt")
            && s.contains("SHA256SUMS")),
        "attach loop reads the validated list with checksums first: {shells:?}"
    );
    assert!(
        !shells
            .iter()
            .any(|s| s.contains("a.tar.gz") && s.contains("b.tar.gz") && s.contains("/artifacts/")),
        "bundle filenames must not interpolate into shell words (loop reads the file): {shells:?}"
    );
    let argv = oxdock_logic_tests::recording::argv_calls(&calls);
    assert!(
        argv.is_empty(),
        "artifact attach runs through the shell loop, never argv spread: {argv:?}"
    );
    Ok(())
}

/// Release creation without artifacts attaches nothing: notes only.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_create_release_notes_only_attaches_nothing() -> Result<()> {
    let run = finalize_lib_harness()?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    setup.create_dir_all(&staging)?;
    setup.write_file(&staging.join("release-notes.md")?, b"notes\n")?;
    let dir = engine_path(&staging);
    run.call(
        "CREATE_RELEASE",
        vec![
            str_value("1.2.3"),
            oxdock_core::Value::bool(false),
            str_value(&dir),
        ],
    )?;
    let calls = run.manager.calls();
    assert!(
        !calls
            .iter()
            .any(|c| format!("{c:?}").contains("swept-assets")),
        "notes-only never reads the asset list: {calls:?}"
    );
    let argv = oxdock_logic_tests::recording::argv_calls(&calls);
    let notes = oxdock_fs::join_native(&dir, "release-notes.md");
    assert!(
        argv.iter().any(|v| v
            == &vec![
                "gh".to_string(),
                "release".to_string(),
                "create".to_string(),
                "v1.2.3".to_string(),
                "--title".to_string(),
                "1.2.3".to_string(),
                "--notes-file".to_string(),
                notes.clone(),
            ]),
        "notes-only attaches no files: {argv:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|c| format!("{c:?}").contains("SHA256SUMS")),
        "notes-only attaches no checksums: {calls:?}"
    );
    Ok(())
}

/// Release creation re-validates every name and rejects duplicates
/// before gh ever runs: a tampered list aborts with no create.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_create_release_rejects_bad_lists() -> Result<()> {
    for (list, needle) in [
        ("a.tar.gz\na.tar.gz\n", "duplicate swept asset"),
        ("a.tar.gz\n$(evil)\n", "unattachable filename"),
        ("", "empty"),
    ] {
        let run = finalize_lib_harness()?;
        let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
        let staging = run.root.join("staging")?;
        let artifacts = run.root.join("staging/artifacts")?;
        setup.create_dir_all(&artifacts)?;
        setup.write_file(&staging.join("release-notes.md")?, b"notes\n")?;
        setup.write_file(&artifacts.join("a.tar.gz")?, b"A")?;
        setup.write_file(&staging.join("swept-assets.txt")?, list.as_bytes())?;
        let dir = engine_path(&staging);
        let (_, stderr) = run.call_err(
            "CREATE_RELEASE",
            vec![
                str_value("1.2.3"),
                oxdock_core::Value::bool(true),
                str_value(&dir),
            ],
        );
        assert!(
            stderr.contains(needle),
            "list {list:?} must fail on {needle}: {stderr}"
        );
        let calls = run.manager.calls();
        assert!(
            calls.is_empty(),
            "validation sits above delete: no gh may run with a bad list: {calls:?}"
        );
        assert!(
            !calls.iter().any(|c| format!("{c:?}").contains("evil")),
            "bundle bytes must never reach a child process: {calls:?}"
        );
    }
    Ok(())
}

/// Finalize gates reject a non-version before touching git: the
/// shell never sees an unvalidated string.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_gates_reject_non_versions_before_git() -> Result<()> {
    let run = finalize_lib_harness()?;
    let (_, stderr) = run.call_err("CHECK_TAG_IDENTITY", vec![str_value("not-a-version")]);
    assert!(
        stderr.contains("plain version"),
        "bad version must fail closed: {stderr}"
    );
    assert!(
        run.manager.calls().is_empty(),
        "no git call before validation"
    );
    Ok(())
}

/// Bundle verification with artifacts present: notes, digest,
/// list, and checksums all check out against real files.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_passes_on_complete_bundle() -> Result<()> {
    let run = finalize_lib_harness()?;
    let paths = stage_bundle(
        &run,
        b"notes v1.2.3\n",
        &[("a.tar.gz", b"A"), ("b.tar.gz", b"B")],
    )?;
    verify_ok(&run, &paths, true)?;
    Ok(())
}

/// Bundle verification without artifacts checks notes only: no
/// asset reads, no artifact dir required.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_notes_only_skips_artifacts() -> Result<()> {
    let run = finalize_lib_harness()?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    setup.create_dir_all(&staging)?;
    setup.write_file(&staging.join("release-notes.md")?, b"notes\n")?;
    setup.write_file(
        &staging.join("release-notes.sha256")?,
        sha256_hex(b"notes\n").as_bytes(),
    )?;
    let dir = engine_path(&staging);
    let ghost = format!("{dir}/artifacts");
    run.call(
        "VERIFY_BUNDLE",
        vec![
            str_value(&dir),
            str_value(&ghost),
            oxdock_core::Value::bool(false),
        ],
    )?;
    assert!(
        run.manager.calls().is_empty(),
        "notes-only verify spawns nothing: {:?}",
        run.manager.calls()
    );
    Ok(())
}

/// Bundle verification fails closed on missing notes, before
/// touching anything else.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_rejects_missing_notes() -> Result<()> {
    let run = finalize_lib_harness()?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    setup.create_dir_all(&staging)?;
    let dir = engine_path(&staging);
    let stderr = verify_err(&run, &dir, &format!("{dir}/artifacts"), true);
    assert!(
        stderr.contains("release-notes.md missing"),
        "missing notes must fail closed: {stderr}"
    );
    Ok(())
}

/// Bundle verification fails closed on empty notes and on notes
/// rewritten after the digest was recorded.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_rejects_notes_drift() -> Result<()> {
    let run = finalize_lib_harness()?;
    let paths = stage_bundle(&run, b"", &[("a.tar.gz", b"A")])?;
    let stderr = verify_err(&run, &paths.staging, &paths.artifacts, true);
    assert!(
        stderr.contains("release-notes.md is empty"),
        "empty notes must fail closed: {stderr}"
    );

    let run = finalize_lib_harness()?;
    let paths = stage_bundle(&run, b"approved\n", &[("a.tar.gz", b"A")])?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    setup.write_file(
        &staging.join("release-notes.md")?,
        b"rewritten by publish\n",
    )?;
    let stderr = verify_err(&run, &paths.staging, &paths.artifacts, true);
    assert!(
        stderr.contains("changed since"),
        "rewritten notes must fail closed: {stderr}"
    );
    Ok(())
}

/// Bundle verification fails closed when the digest record itself
/// is missing or malformed.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_rejects_missing_digest() -> Result<()> {
    let run = finalize_lib_harness()?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    let artifacts = run.root.join("staging/artifacts")?;
    setup.create_dir_all(&artifacts)?;
    setup.write_file(&staging.join("release-notes.md")?, b"notes\n")?;
    let dir = engine_path(&staging);
    let stderr = verify_err(&run, &dir, &format!("{dir}/artifacts"), true);
    assert!(
        stderr.contains("release-notes.sha256 missing"),
        "missing digest must fail closed: {stderr}"
    );

    setup.write_file(&staging.join("release-notes.sha256")?, b"not-a-digest\n")?;
    let stderr = verify_err(&run, &dir, &format!("{dir}/artifacts"), true);
    assert!(
        stderr.contains("malformed"),
        "malformed digest must fail closed: {stderr}"
    );
    Ok(())
}

/// Bundle verification fails closed on a missing asset list, after
/// notes pass.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_rejects_missing_asset_list() -> Result<()> {
    let run = finalize_lib_harness()?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    let artifacts = run.root.join("staging/artifacts")?;
    setup.create_dir_all(&artifacts)?;
    setup.write_file(&staging.join("release-notes.md")?, b"notes\n")?;
    setup.write_file(
        &staging.join("release-notes.sha256")?,
        sha256_hex(b"notes\n").as_bytes(),
    )?;
    setup.write_file(&artifacts.join("a.tar.gz")?, b"A")?;
    let dir = engine_path(&staging);
    let stderr = verify_err(&run, &dir, &format!("{dir}/artifacts"), true);
    assert!(
        stderr.contains("swept-assets.txt missing"),
        "missing list must fail closed: {stderr}"
    );
    Ok(())
}

/// Bundle verification fails closed naming the swept file absent
/// from disk.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_rejects_missing_asset() -> Result<()> {
    let run = finalize_lib_harness()?;
    let paths = stage_bundle(&run, b"notes\n", &[("a.tar.gz", b"A")])?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    let listed = setup.read_to_string(&staging.join("swept-assets.txt")?)?;
    setup.write_file(
        &staging.join("swept-assets.txt")?,
        format!("{listed}b.tar.gz\n").as_bytes(),
    )?;
    let stderr = verify_err(&run, &paths.staging, &paths.artifacts, true);
    assert!(
        stderr.contains("b.tar.gz") && stderr.contains("missing on disk"),
        "missing asset must fail naming it: {stderr}"
    );
    Ok(())
}

/// Bundle verification fails closed on duplicate swept lines: the
/// old shell form collapsed them with `sort -u`, the native form
/// rejects them before anything publishes.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_rejects_duplicate_swept_lines() -> Result<()> {
    let run = finalize_lib_harness()?;
    let paths = stage_bundle(&run, b"notes\n", &[("a.tar.gz", b"A")])?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    setup.write_file(&staging.join("swept-assets.txt")?, b"a.tar.gz\na.tar.gz\n")?;
    let stderr = verify_err(&run, &paths.staging, &paths.artifacts, true);
    assert!(
        stderr.contains("duplicate swept asset"),
        "duplicates must fail closed: {stderr}"
    );
    Ok(())
}

/// Bundle verification fails closed on blank swept lines: an
/// interior blank line is malformed, while the trailing newline
/// every text file carries is normalized away.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_rejects_blank_swept_lines() -> Result<()> {
    let run = finalize_lib_harness()?;
    let paths = stage_bundle(&run, b"notes\n", &[("a.tar.gz", b"A"), ("b.tar.gz", b"B")])?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    setup.write_file(
        &staging.join("swept-assets.txt")?,
        b"a.tar.gz\n\nb.tar.gz\n",
    )?;
    let stderr = verify_err(&run, &paths.staging, &paths.artifacts, true);
    assert!(
        stderr.contains("empty"),
        "blank lines must fail closed: {stderr}"
    );
    Ok(())
}

/// Bundle verification fails closed on hostile filenames without
/// spawning anything: command substitutions, escapes, flags, and
/// spaced names never reach a child process.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_rejects_malicious_names() -> Result<()> {
    for name in [
        "$(evil)",
        "`evil`",
        "../escape",
        "-flag",
        "a b.tar.gz",
        "SHA256SUMS",
        ".hidden",
        "a/b",
    ] {
        let run = finalize_lib_harness()?;
        let paths = stage_bundle(&run, b"notes\n", &[("a.tar.gz", b"A")])?;
        let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
        let staging = run.root.join("staging")?;
        setup.write_file(
            &staging.join("swept-assets.txt")?,
            format!("a.tar.gz\n{name}\n").as_bytes(),
        )?;
        let stderr = verify_err(&run, &paths.staging, &paths.artifacts, true);
        assert!(!stderr.is_empty(), "name {name:?} must fail");
        assert!(
            run.manager.calls().is_empty(),
            "name {name:?} must fail with no child process: {:?}",
            run.manager.calls()
        );
    }
    Ok(())
}

/// Bundle verification fails closed on corrupt bytes: the recorded
/// digest no longer matches the file.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_rejects_checksum_mismatch() -> Result<()> {
    let run = finalize_lib_harness()?;
    let paths = stage_bundle(&run, b"notes\n", &[("a.tar.gz", b"A")])?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let artifacts = run.root.join("staging/artifacts")?;
    setup.write_file(&artifacts.join("a.tar.gz")?, b"TAMPERED")?;
    let stderr = verify_err(&run, &paths.staging, &paths.artifacts, true);
    assert!(
        stderr.contains("checksum mismatch"),
        "corrupt bytes must fail closed: {stderr}"
    );
    Ok(())
}

/// Bundle verification fails closed when the swept set and the
/// hashed set differ, before any release is deleted.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_rejects_parity_mismatch() -> Result<()> {
    let run = finalize_lib_harness()?;
    let paths = stage_bundle(&run, b"notes\n", &[("a.tar.gz", b"A"), ("b.tar.gz", b"B")])?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    setup.write_file(
        &staging.join("SHA256SUMS")?,
        format!("{}  a.tar.gz\n", sha256_hex(b"A")).as_bytes(),
    )?;
    let stderr = verify_err(&run, &paths.staging, &paths.artifacts, true);
    assert!(
        stderr.contains("list different files"),
        "parity mismatch must fail closed: {stderr}"
    );
    Ok(())
}

/// Bundle verification fails closed on malformed checksums lines,
/// including the backslash-escaped shape GNU sha256sum emits for
/// hostile names.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_rejects_malformed_sums_lines() -> Result<()> {
    for sums in [
        "not-a-digest  a.tar.gz\n",
        "\\e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  a.tar.gz\n",
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 a.tar.gz\n",
    ] {
        let run = finalize_lib_harness()?;
        let paths = stage_bundle(&run, b"notes\n", &[("a.tar.gz", b"A")])?;
        let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
        let staging = run.root.join("staging")?;
        setup.write_file(&staging.join("SHA256SUMS")?, sums.as_bytes())?;
        let stderr = verify_err(&run, &paths.staging, &paths.artifacts, true);
        assert!(
            stderr.contains("malformed SHA256SUMS"),
            "sums {sums:?} must fail closed: {stderr}"
        );
    }
    Ok(())
}

/// Bundle verification fails closed on extra files a publish phase
/// could drop into the artifact dir: re-verify catches them.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_rejects_extra_files_on_disk() -> Result<()> {
    let run = finalize_lib_harness()?;
    let paths = stage_bundle(&run, b"notes\n", &[("a.tar.gz", b"A")])?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let artifacts = run.root.join("staging/artifacts")?;
    setup.write_file(&artifacts.join("rogue.tar.gz")?, b"R")?;
    let stderr = verify_err(&run, &paths.staging, &paths.artifacts, true);
    assert!(
        stderr.contains("outside the swept set") || stderr.contains("unexpected file"),
        "extra files must fail closed: {stderr}"
    );

    // A dot-named artifact dir: the dot-glob self-entry filter must
    // not mask a stray child sharing the directory basename. The
    // clean bundle verifies; the same-named stray fails closed.
    let run = finalize_lib_harness()?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    let artifacts = run.root.join("staging/.artifacts")?;
    setup.create_dir_all(&artifacts)?;
    setup.write_file(&staging.join("release-notes.md")?, b"notes\n")?;
    setup.write_file(
        &staging.join("release-notes.sha256")?,
        sha256_hex(b"notes\n").as_bytes(),
    )?;
    setup.write_file(&artifacts.join("a.tar.gz")?, b"A")?;
    setup.write_file(&staging.join("swept-assets.txt")?, b"a.tar.gz\n")?;
    setup.write_file(
        &staging.join("SHA256SUMS")?,
        format!("{}  a.tar.gz\n", sha256_hex(b"A")).as_bytes(),
    )?;
    let dir = engine_path(&staging);
    let dot_artifacts = format!("{dir}/.artifacts");
    verify_ok(
        &run,
        &BundlePaths {
            staging: dir.clone(),
            artifacts: dot_artifacts.clone(),
        },
        true,
    )?;

    let run = finalize_lib_harness()?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    let artifacts = run.root.join("staging/.artifacts")?;
    setup.create_dir_all(&artifacts)?;
    setup.write_file(&staging.join("release-notes.md")?, b"notes\n")?;
    setup.write_file(
        &staging.join("release-notes.sha256")?,
        sha256_hex(b"notes\n").as_bytes(),
    )?;
    setup.write_file(&artifacts.join("a.tar.gz")?, b"A")?;
    setup.write_file(&artifacts.join(".artifacts")?, b"R")?;
    setup.write_file(&staging.join("swept-assets.txt")?, b"a.tar.gz\n")?;
    setup.write_file(
        &staging.join("SHA256SUMS")?,
        format!("{}  a.tar.gz\n", sha256_hex(b"A")).as_bytes(),
    )?;
    let dir = engine_path(&staging);
    let stderr = verify_err(&run, &dir, &format!("{dir}/.artifacts"), true);
    assert!(
        stderr.contains("outside the swept set") || stderr.contains("unexpected file"),
        "same-named stray in a dot-named dir must fail closed: {stderr}"
    );
    Ok(())
}

/// Bundle verification fails closed when notes-only runs carry a
/// list, checksums, or a non-empty artifact dir.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn finalize_verify_bundle_notes_only_rejects_strays() -> Result<()> {
    let run = finalize_lib_harness()?;
    let paths = stage_bundle(&run, b"notes\n", &[("a.tar.gz", b"A")])?;
    let stderr = verify_err(&run, &paths.staging, &paths.artifacts, false);
    assert!(
        stderr.contains("notes-only run"),
        "stray bundle files must fail a notes-only run: {stderr}"
    );

    let run = finalize_lib_harness()?;
    let setup = PathResolver::new_guarded(run.root.clone(), run.root.clone())?;
    let staging = run.root.join("staging")?;
    let artifacts = run.root.join("staging/artifacts")?;
    setup.create_dir_all(&artifacts)?;
    setup.write_file(&staging.join("release-notes.md")?, b"notes\n")?;
    setup.write_file(
        &staging.join("release-notes.sha256")?,
        sha256_hex(b"notes\n").as_bytes(),
    )?;
    setup.write_file(&artifacts.join("rogue.tar.gz")?, b"R")?;
    let dir = engine_path(&staging);
    let stderr = verify_err(&run, &dir, &format!("{dir}/artifacts"), false);
    assert!(
        stderr.contains("not empty"),
        "stray artifacts must fail a notes-only run: {stderr}"
    );
    Ok(())
}
