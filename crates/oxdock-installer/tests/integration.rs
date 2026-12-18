//! End-to-end proof for the generated scripts: the generic Unix
//! installer places a staged, checksummed bundle served from a
//! local directory, fails closed when the checksum lies, and
//! both variants parse under their native interpreters.

use anyhow::{Context, Result};
use oxdock_fs::{GuardedPath, PathResolver};
use oxdock_installer::{InstallerConfig, Variant, write_assets};
use sha2::{Digest, Sha256};

fn escape_dsl_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn parse_and_run(root: &GuardedPath, script: &str, envs: &[(&str, String)]) -> Result<()> {
    let steps = oxdock_core::parse_script(script)
        .map_err(|err| anyhow::anyhow!("generated fixture script failed to parse: {err}"))?;
    let mut io = oxdock_core::ExecIo::new();
    for (key, value) in envs {
        io.insert_inherit_env(key.to_string(), value.clone());
    }
    oxdock_core::run_steps_with_context_result_with_io(root, root, &steps, io)
        .map_err(|err| anyhow::anyhow!("{err:#}"))
        .map(|_| ())
}

fn generic_config() -> InstallerConfig {
    InstallerConfig {
        latest_base: "https://example.com/demo/releases/latest/download".to_string(),
        tag_base: "https://example.com/demo/releases/download".to_string(),
        product: "demo".to_string(),
        variant: Variant::Generic,
        pinned_version: None,
    }
}

fn oxdock_config() -> InstallerConfig {
    InstallerConfig {
        latest_base: "https://example.com/oxdock/releases/latest/download".to_string(),
        tag_base: "https://example.com/oxdock/releases/download".to_string(),
        product: "oxdock".to_string(),
        variant: Variant::Oxdock,
        pinned_version: Some("0.0.0-test".to_string()),
    }
}

#[cfg(unix)]
fn bash_n_script(script_path: &GuardedPath) -> String {
    indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["bash", "-n", "__SCRIPT__"]
    "#}
    .replace("__SCRIPT__", &escape_dsl_string(&script_path.display()))
}

/// Stage a one-file bundle (`demo-<target>.tar.gz` plus a correct
/// or lying `SHA256SUMS`) in `bundle`, and return the asset name.
/// The Unix target follows the host triple the script detects.
#[cfg(unix)]
fn stage_bundle(
    root: &GuardedPath,
    resolver: &PathResolver,
    bundle: &GuardedPath,
    lying: bool,
) -> Result<String> {
    #[cfg(target_os = "macos")]
    let target = "aarch64-apple-darwin";
    #[cfg(not(target_os = "macos"))]
    let target = "x86_64-unknown-linux-musl";
    let asset = format!("demo-{target}.tar.gz");
    let stage = bundle.join("stage")?;
    resolver.create_dir_all(&stage)?;
    let bin = stage.join("demo")?;
    resolver.write_file(&bin, b"#!/bin/sh\necho demo-fixture\n")?;
    let chmod_script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["chmod", "+x", "__BIN__"]
    "#}
    .replace("__BIN__", &escape_dsl_string(&bin.display()));
    parse_and_run(root, &chmod_script, &[]).context("chmod the fixture binary")?;
    let tar_path = bundle.join(&asset)?;
    let tar_script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["tar", "-czf", "__TAR__", "-C", "__STAGE__", "demo"]
    "#}
    .replace("__TAR__", &escape_dsl_string(&tar_path.display()))
    .replace("__STAGE__", &escape_dsl_string(&stage.display()));
    parse_and_run(root, &tar_script, &[]).context("tar the staged bundle")?;
    let tar_bytes = resolver.read_file(&tar_path)?;
    let mut digest = Sha256::digest(&tar_bytes);
    if lying {
        digest[0] ^= 0xff;
    }
    let sums = format!("{}  {}\n", hex(&digest), asset);
    resolver.write_file(&bundle.join("SHA256SUMS")?, sums.as_bytes())?;
    Ok(asset)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
#[cfg(unix)]
#[cfg_attr(miri, ignore = "needs host processes (tar, bash) and a tempdir")]
fn generic_sh_installs_a_staged_bundle_and_rejects_a_lying_checksum() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;

    let scripts = root.join("scripts")?;
    write_assets(&generic_config(), &scripts).context("generate installers")?;
    let install_sh = scripts.join("install.sh")?;

    // Parse gate first: a script bash cannot read never downloads.
    parse_and_run(&root, &bash_n_script(&install_sh), &[])
        .context("bash -n on the generic installer")?;

    for lying in [false, true] {
        let bundle = root.join(if lying { "bundle-lying" } else { "bundle-ok" })?;
        resolver.create_dir_all(&bundle)?;
        stage_bundle(&root, &resolver, &bundle, lying)?;
        let dest = root.join(if lying { "dest-lying" } else { "dest-ok" })?;
        let run_script = indoc::indoc! {r#"
            INHERIT_ENV [INSTALL_DIR, INSTALL_RELEASE_BASE, VERSION]
            WORKSPACE SYSTEM
            RUN ["bash", "__INSTALL__"]
        "#}
        .replace("__INSTALL__", &escape_dsl_string(&install_sh.display()));
        let envs = [
            ("INSTALL_DIR", dest.as_path().display().to_string()),
            (
                "INSTALL_RELEASE_BASE",
                format!("file://{}", bundle.display()),
            ),
            ("VERSION", "test-tag".to_string()),
        ];
        let outcome = parse_and_run(&root, &run_script, &envs);
        if lying {
            assert!(
                outcome.is_err(),
                "a lying checksum must fail closed, got success"
            );
            assert!(
                !dest.join("demo")?.exists(),
                "nothing may be placed when verification fails"
            );
        } else {
            outcome.context("the staged bundle must install")?;
            let placed = dest.join("demo")?;
            let body = resolver.read_to_string(&placed)?;
            assert_eq!(body, "#!/bin/sh\necho demo-fixture\n");
            let exec_script = indoc::indoc! {r#"
                WORKSPACE SYSTEM
                RUN ["test", "-x", "__BIN__"]
            "#}
            .replace("__BIN__", &escape_dsl_string(&placed.display()));
            parse_and_run(&root, &exec_script, &[])
                .context("the placed binary must be executable")?;
        }
    }
    Ok(())
}

#[test]
#[cfg(unix)]
#[cfg_attr(miri, ignore = "needs host processes (bash) and a tempdir")]
fn oxdock_sh_passes_bash_syntax_check() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let scripts = root.join("scripts")?;
    write_assets(&oxdock_config(), &scripts).context("generate installers")?;
    let install_sh = scripts.join("install.sh")?;
    parse_and_run(&root, &bash_n_script(&install_sh), &[])
        .context("bash -n on the oxdock installer")?;
    // The oxfile payload must stay parseable DSL in its own right.
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let oxfile = resolver.read_to_string(&scripts.join("install.oxfile")?)?;
    oxdock_core::parse_script(&oxfile)
        .map_err(|err| anyhow::anyhow!("generated install.oxfile failed to parse: {err}"))?;
    Ok(())
}

#[test]
#[cfg_attr(miri, ignore = "needs host processes (the CLI binary) and a tempdir")]
fn cli_writes_assets_and_fails_closed_on_a_bad_base() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let bin = escape_dsl_string(env!("CARGO_BIN_EXE_oxdock-installer"));
    let ok_script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["__BIN__", "--product", "demo", "--variant", "generic", "--latest-base", "https://example.com/demo/releases/latest/download", "--tag-base", "https://example.com/demo/releases/download", "--out-dir", "out"]
    "#}
    .replace("__BIN__", &bin);
    parse_and_run(&root, &ok_script, &[]).context("CLI writes the generic assets")?;
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let sh = resolver.read_to_string(&root.join("out")?.join("install.sh")?)?;
    assert!(
        sh.contains("LATEST_BASE='https://example.com/demo/releases/latest/download'"),
        "{sh}"
    );
    assert!(
        !root.join("out")?.join("install.oxfile")?.exists(),
        "the generic variant ships no oxfile"
    );

    let bad_script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["__BIN__", "--product", "demo", "--latest-base", "not a url", "--tag-base", "https://example.com/releases/download", "--out-dir", "bad"]
    "#}
    .replace("__BIN__", &bin);
    assert!(
        parse_and_run(&root, &bad_script, &[]).is_err(),
        "an invalid base must fail closed"
    );
    Ok(())
}

/// The PowerShell scripts must parse under pwsh when the host has
/// one (CI Windows legs do). Absent pwsh skips instead of failing:
/// the parse gate lives in install-smoke for the shipped copies.
#[test]
#[cfg(windows)]
#[cfg_attr(miri, ignore = "needs host processes (pwsh) and a tempdir")]
fn generated_ps1_parses_under_pwsh_when_present() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let where_script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["where", "pwsh"]
    "#};
    if parse_and_run(&root, where_script, &[]).is_err() {
        return Ok(());
    }
    for cfg in [generic_config(), oxdock_config()] {
        let scripts = root.join(format!("scripts-{}", cfg.variant.as_str()))?;
        write_assets(&cfg, &scripts).context("generate installers")?;
        let ps1 = scripts.join("install.ps1")?;
        let forward = ps1.display().replace('\\', "/");
        let probe = format!(
            "$e=$null; [void][System.Management.Automation.Language.Parser]::ParseFile(\"{}\", [ref]$e); if ($e.Count -gt 0) {{ $e | ForEach-Object {{ Write-Error $_.Message }}; exit 1 }}",
            forward.replace('"', "\\\"")
        );
        let script = indoc::indoc! {r#"
            WORKSPACE SYSTEM
            RUN ["pwsh", "-NoProfile", "-Command", "__PROBE__"]
        "#}
        .replace("__PROBE__", &escape_dsl_string(&probe));
        parse_and_run(&root, &script, &[])
            .with_context(|| format!("pwsh parse check for {}", cfg.variant.as_str()))?;
    }
    Ok(())
}
