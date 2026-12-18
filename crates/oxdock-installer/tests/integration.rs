//! End-to-end proof for the generated scripts: the generic Unix
//! installer places a staged, checksummed bundle served from a
//! local directory, fails closed when the checksum lies, and
//! both variants parse under their native interpreters.

use anyhow::{Context, Result};
use oxdock_fs::{GuardedPath, PathResolver};
use oxdock_installer::{InstallerConfig, Variant, write_assets};
#[cfg(unix)]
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
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let target = "aarch64-apple-darwin";
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    let target = "x86_64-apple-darwin";
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let target = "aarch64-unknown-linux-musl";
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    let target = "x86_64-unknown-linux-musl";
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64")
    )))]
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

#[cfg(unix)]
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

    // Both generic scripts warn when the destination is off PATH:
    // the default ~/.local/bin is absent from stock macOS PATH,
    // and a silently unfindable binary looks like a broken install.
    let sh_text = resolver.read_to_string(&install_sh)?;
    assert!(
        sh_text.contains("is not on PATH"),
        "generic sh must warn when DEST is off PATH: {sh_text}"
    );
    // The warning must be copy-pastable: the export stands alone on
    // its own line, with a ready-made append for the platform shell
    // profile (macOS login zsh, otherwise bash).
    assert!(
        sh_text.contains("this shell: export PATH=")
            && sh_text.contains("future shells: echo 'export PATH=")
            && sh_text.contains("profile='~/.zprofile'")
            && sh_text.contains("profile='~/.bashrc'"),
        "generic sh PATH warning must give copy-pastable commands with literal ~/ profiles: {sh_text}"
    );
    let ps1_text = resolver.read_to_string(&scripts.join("install.ps1")?)?;
    assert!(
        ps1_text.contains("ensure $Dest is on PATH"),
        "generic ps1 must warn when Dest is off PATH: {ps1_text}"
    );
    // PowerShell 5.1 defaults stall silently against TLS-1.2-only
    // hosts, and an unbounded download stalls forever: force
    // TLS 1.2 on 5.1 and time out both generic downloads.
    assert!(
        ps1_text.contains("[Net.SecurityProtocolType]::Tls12"),
        "generic ps1 must force TLS 1.2 on PowerShell 5.1: {ps1_text}"
    );
    assert_eq!(
        ps1_text.matches("-TimeoutSec 60").count(),
        2,
        "both generic ps1 downloads must time out instead of hanging: {ps1_text}"
    );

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

    // The off-PATH notice runs under set -u after placement: with
    // HOME unset (explicit INSTALL_DIR, minimal environments) it
    // must not abort a successful install, and its profile path is
    // a literal ~/ that survives spaces in the home directory.
    let no_home_dest = root.join("dest-no-home")?;
    let bundle_ok = root.join("bundle-ok")?;
    let run_script = indoc::indoc! {r#"
        INHERIT_ENV [INSTALL_DIR, INSTALL_RELEASE_BASE, VERSION]
        WORKSPACE SYSTEM
        RUN ["env", "-u", "HOME", "bash", "__INSTALL__"]
    "#}
    .replace("__INSTALL__", &escape_dsl_string(&install_sh.display()));
    let envs = [
        ("INSTALL_DIR", no_home_dest.as_path().display().to_string()),
        (
            "INSTALL_RELEASE_BASE",
            format!("file://{}", bundle_ok.display()),
        ),
        ("VERSION", "test-tag".to_string()),
    ];
    parse_and_run(&root, &run_script, &envs)
        .context("install with HOME unset and off-PATH destination must succeed")?;
    assert!(
        no_home_dest.join("demo")?.exists(),
        "the binary must be placed even when HOME is unset"
    );
    Ok(())
}

/// A bundle whose name is absent from `SHA256SUMS` must fail
/// closed: the awk END guard exits nonzero on zero matches, so
/// an empty verification pipeline cannot pass (BusyBox
/// `sha256sum -c` accepts empty input with exit 0). Every
/// verification site in both variants carries the guard; the
/// adjacent legal case passes in the install test above.
#[test]
#[cfg(unix)]
#[cfg_attr(miri, ignore = "needs host processes (tar, bash) and a tempdir")]
fn generic_sh_rejects_a_bundle_missing_from_sha256sums() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;

    let scripts = root.join("scripts-missing")?;
    write_assets(&generic_config(), &scripts).context("generate installers")?;
    let install_sh = scripts.join("install.sh")?;

    for (cfg_name, cfg, guards) in [
        ("generic", generic_config(), 2usize),
        ("oxdock", oxdock_config(), 8usize),
    ] {
        let dir = root.join(&format!("guard-{cfg_name}"))?;
        write_assets(&cfg, &dir).context("generate installers")?;
        let sh = resolver.read_to_string(&dir.join("install.sh")?)?;
        assert_eq!(
            sh.matches("END { exit (n != 1) }").count(),
            guards,
            "{cfg_name} install.sh must guard every verification site"
        );
    }

    let bundle = root.join("bundle-missing")?;
    resolver.create_dir_all(&bundle)?;
    stage_bundle(&root, &resolver, &bundle, false)?;
    resolver.write_file(
        &bundle.join("SHA256SUMS")?,
        format!("{}  {}\n", "0".repeat(64), "demo-other.tar.gz").as_bytes(),
    )?;
    let dest = root.join("dest-missing")?;
    let cache = root.join("cache-missing")?;
    let run_script = indoc::indoc! {r#"
        INHERIT_ENV [INSTALL_DIR, INSTALL_RELEASE_BASE, VERSION, OXDOCK_CACHE_DIR]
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
        ("VERSION", "test-tag-missing".to_string()),
        ("OXDOCK_CACHE_DIR", cache.as_path().display().to_string()),
    ];
    let outcome = parse_and_run(&root, &run_script, &envs);
    assert!(
        outcome.is_err(),
        "a missing SHA256SUMS entry must fail closed, got success"
    );
    assert!(
        !dest.join("demo")?.exists(),
        "nothing may be placed when verification finds no entry"
    );
    Ok(())
}

/// `gh_curl` in the engine variant sends the token only over
/// https to github.com or to a hosted `$GITHUB_SERVER_URL`: an
/// http:// server and a bare https:// server receive nothing,
/// while both eligible origins still authenticate.
#[test]
#[cfg(unix)]
#[cfg_attr(miri, ignore = "needs host processes (bash) and a tempdir")]
fn oxdock_sh_gh_curl_sends_token_only_to_https_origins() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;

    let scripts = root.join("scripts-ghcurl")?;
    write_assets(&oxdock_config(), &scripts).context("generate installers")?;
    let sh = resolver.read_to_string(&scripts.join("install.sh")?)?;
    let start = sh.find("gh_curl() {").context("gh_curl definition")?;
    let rest = &sh[start..];
    let rel_end = rest.find("\n}\n").context("gh_curl definition end")?;
    let mut probe = rest[..rel_end + 3].to_string();
    for line in [
        "curl() { printf '%s\\n' \"$*\"; }",
        "export GITHUB_TOKEN=secret-token",
        "export GITHUB_SERVER_URL=http://git.example.com",
        "gh_curl http://git.example.com/demo.tar.gz -o out >> \"$PROBE_OUT\"",
        "gh_curl https://github.com/demo.tar.gz -o out >> \"$PROBE_OUT\"",
        "export GITHUB_SERVER_URL=https://",
        "gh_curl https://evil.example/demo.tar.gz -o out >> \"$PROBE_OUT\"",
        "export GITHUB_SERVER_URL=https://git.example.com",
        "gh_curl https://git.example.com/demo.tar.gz -o out >> \"$PROBE_OUT\"",
        "gh_curl https://evil.example/demo.tar.gz -o out >> \"$PROBE_OUT\"",
    ] {
        probe.push_str(line);
        probe.push('\n');
    }
    let probe_path = root.join("gh_curl_probe.sh")?;
    resolver.write_file(&probe_path, probe.as_bytes())?;
    let probe_out = root.join("gh_curl_probe.out")?;
    let run_script = indoc::indoc! {r#"
        INHERIT_ENV [PROBE_OUT]
        WORKSPACE SYSTEM
        RUN ["bash", "__PROBE__"]
    "#}
    .replace("__PROBE__", &escape_dsl_string(&probe_path.display()));
    let envs = [("PROBE_OUT", probe_out.as_path().display().to_string())];
    parse_and_run(&root, &run_script, &envs).context("gh_curl probe")?;

    let text = resolver.read_to_string(&probe_out)?;
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 5, "one recorded curl call per probe: {text}");
    let auth = "Authorization: Bearer secret-token";
    assert!(
        !lines[0].contains(auth),
        "http server must never receive the token: {}",
        lines[0]
    );
    assert!(
        lines[1].contains(auth),
        "github.com over https still authenticates: {}",
        lines[1]
    );
    assert!(
        !lines[2].contains(auth),
        "bare https:// server must never receive the token: {}",
        lines[2]
    );
    assert!(
        lines[3].contains(auth),
        "matching https server still authenticates: {}",
        lines[3]
    );
    assert!(
        !lines[4].contains(auth),
        "non-matching https origin must not receive the token: {}",
        lines[4]
    );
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

/// Run one PowerShell program's parser over `ps1` and fail on any
/// parse error. The path rides a single-quoted literal (doubled
/// quote escape) so a `$` in a temp path never interpolates, the
/// token out-parameter binds a real variable on both grammars, and
/// errors reach the console with their extents intact.
fn run_powershell_parse(root: &GuardedPath, program: &str, ps1: &GuardedPath) -> Result<()> {
    let literal = ps1.display().replace('\'', "''");
    let probe = format!(
        "$t=$null; $e=$null; [void][System.Management.Automation.Language.Parser]::ParseFile('{literal}', [ref]$t, [ref]$e); if ($e.Count -gt 0) {{ foreach ($err in $e) {{ [Console]::Error.WriteLine($err.ToString()) }}; exit 1 }}"
    );
    let script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["__PROG__", "-NoProfile", "-NonInteractive", "-Command", "__PROBE__"]
    "#}
    .replace("__PROG__", program)
    .replace("__PROBE__", &escape_dsl_string(&probe));
    parse_and_run(root, &script, &[])
}

fn pwsh_present(root: &GuardedPath) -> bool {
    let probe = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["pwsh", "--version"]
    "#};
    parse_and_run(root, probe, &[]).is_ok()
}

/// The generated scripts must parse under Windows PowerShell 5.1
/// (their documented runtime) and under pwsh 7 when the host has
/// one: 5.1 rejects PS7-only syntax (ternary, `??`, `&&`/`||`
/// chains) that pwsh accepts, so a pwsh-only gate passes scripts
/// that crash on stock Windows. pwsh runs wherever it is
/// installed; `powershell.exe` is mandatory on Windows. Off
/// Windows without pwsh there is nothing to run here, so the test
/// returns before generating assets (the install-smoke parse
/// jobs gate the shipped copies under both grammars).
#[test]
#[cfg_attr(miri, ignore = "needs host processes (powershell) and a tempdir")]
fn generated_ps1_parses_under_powershell_grammars() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let with_pwsh = pwsh_present(&root);
    #[cfg(windows)]
    let ps51_mandatory = true;
    #[cfg(not(windows))]
    let ps51_mandatory = false;
    if !ps51_mandatory && !with_pwsh {
        return Ok(());
    }
    for cfg in [generic_config(), oxdock_config()] {
        let scripts = root.join(&format!("scripts-{}", cfg.variant.as_str()))?;
        write_assets(&cfg, &scripts).context("generate installers")?;
        let ps1 = scripts.join("install.ps1")?;
        #[cfg(windows)]
        run_powershell_parse(&root, "powershell.exe", &ps1).with_context(|| {
            format!(
                "Windows PowerShell 5.1 parse check for {}",
                cfg.variant.as_str()
            )
        })?;
        if with_pwsh {
            run_powershell_parse(&root, "pwsh", &ps1)
                .with_context(|| format!("pwsh parse check for {}", cfg.variant.as_str()))?;
        }
    }
    Ok(())
}
