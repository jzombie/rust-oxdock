//! End-to-end proof for the generated scripts: the generic Unix
//! installer places a staged, checksummed bundle served from a
//! local directory, fails closed when the checksum lies, and
//! both variants parse under their native interpreters.

mod common;

use anyhow::{Context, Result};
use oxdock_fs::{GuardedPath, PathResolver};
use oxdock_installer::{InstallerConfig, Variant, write_assets};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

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
        cargo_installs: Vec::new(),
        bins: Vec::new(),
    }
}

fn oxdock_config() -> InstallerConfig {
    InstallerConfig {
        latest_base: "https://example.com/oxdock/releases/latest/download".to_string(),
        tag_base: "https://example.com/oxdock/releases/download".to_string(),
        product: "oxdock".to_string(),
        variant: Variant::Oxdock,
        pinned_version: Some("0.0.0-test".to_string()),
        cargo_installs: Vec::new(),
        bins: Vec::new(),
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

/// The Unix release target the generated scripts detect on this host.
#[cfg(unix)]
fn bundle_target() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "aarch64-unknown-linux-musl"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "x86_64-unknown-linux-musl"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
        "x86_64-unknown-linux-musl"
    }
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
    let target = bundle_target();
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

/// Stage one tarball per product (`oxdock-<target>` holding
/// `oxdock`, `oxdock-render-<target>` holding `oxdock-render`)
/// with a correct two-line `SHA256SUMS`.
#[cfg(unix)]
fn stage_product_bundles(
    root: &GuardedPath,
    resolver: &PathResolver,
    bundle: &GuardedPath,
) -> Result<()> {
    let target = bundle_target();
    let mut sums = String::new();
    for (product, body) in [
        ("oxdock", "#!/bin/sh\necho oxdock-fixture\n"),
        ("oxdock-render", "#!/bin/sh\necho render-fixture\n"),
    ] {
        let asset = format!("{product}-{target}.tar.gz");
        let stage = bundle.join(&format!("stage-{product}"))?;
        resolver.create_dir_all(&stage)?;
        let bin = stage.join(product)?;
        resolver.write_file(&bin, body.as_bytes())?;
        let chmod_script = indoc::indoc! {r#"
            WORKSPACE SYSTEM
            RUN ["chmod", "+x", "__BIN__"]
        "#}
        .replace("__BIN__", &escape_dsl_string(&bin.display()));
        parse_and_run(root, &chmod_script, &[]).context("chmod the fixture binary")?;
        let tar_path = bundle.join(&asset)?;
        let tar_script = indoc::indoc! {r#"
            WORKSPACE SYSTEM
            RUN ["tar", "-czf", "__TAR__", "-C", "__STAGE__", "__PRODUCT__"]
        "#}
        .replace("__TAR__", &escape_dsl_string(&tar_path.display()))
        .replace("__STAGE__", &escape_dsl_string(&stage.display()))
        .replace("__PRODUCT__", product);
        parse_and_run(root, &tar_script, &[]).context("tar the product bundle")?;
        let tar_bytes = resolver.read_file(&tar_path)?;
        let digest = Sha256::digest(&tar_bytes);
        sums.push_str(&format!("{}  {}\n", hex(&digest), asset));
    }
    resolver.write_file(&bundle.join("SHA256SUMS")?, sums.as_bytes())?;
    Ok(())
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
    assert!(
        ps1_text.contains("$DownloadTimeoutSec = 60"),
        "generic ps1 must resolve the download timeout owner: {ps1_text}"
    );
    assert_eq!(
        ps1_text.matches("Invoke-DownloadFile").count(),
        3,
        "generic ps1 downloads (asset, sums) plus the helper definition must route through Invoke-DownloadFile: {ps1_text}"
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
            INHERIT_ENV [INSTALL_DIR, INSTALL_RELEASE_BASE]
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

    // An ambient VERSION is ignored: the script installs its
    // baked release (here via the explicit base), so a caller
    // export for its own project cannot skew or break the run.
    let ambient_dest = root.join("dest-ambient-version")?;
    let ambient_script = indoc::indoc! {r#"
        INHERIT_ENV [INSTALL_DIR, INSTALL_RELEASE_BASE, VERSION]
        WORKSPACE SYSTEM
        RUN ["bash", "__INSTALL__"]
    "#}
    .replace("__INSTALL__", &escape_dsl_string(&install_sh.display()));
    let ambient_envs = [
        ("INSTALL_DIR", ambient_dest.as_path().display().to_string()),
        (
            "INSTALL_RELEASE_BASE",
            format!("file://{}", root.join("bundle-ok")?.display()),
        ),
        ("VERSION", "v9.9.9-ambient".to_string()),
    ];
    parse_and_run(&root, &ambient_script, &ambient_envs)
        .context("ambient VERSION must be ignored against a valid bundle")?;
    assert!(
        ambient_dest.join("demo")?.exists(),
        "ambient VERSION must not block the baked-release install"
    );

    // The off-PATH notice runs under set -u after placement: with
    // HOME unset (explicit INSTALL_DIR, minimal environments) it
    // must not abort a successful install, and its profile path is
    // a literal ~/ that survives spaces in the home directory.
    let no_home_dest = root.join("dest-no-home")?;
    let bundle_ok = root.join("bundle-ok")?;
    let run_script = indoc::indoc! {r#"
        INHERIT_ENV [INSTALL_DIR, INSTALL_RELEASE_BASE]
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
    ];
    parse_and_run(&root, &run_script, &envs)
        .context("install with HOME unset and off-PATH destination must succeed")?;
    assert!(
        no_home_dest.join("demo")?.exists(),
        "the binary must be placed even when HOME is unset"
    );
    Ok(())
}

/// Each product ships its own tarball: the default command
/// installs `oxdock`, `OXDOCK_PRODUCT=oxdock-render` installs
/// `oxdock-render` from the same script and release.
#[test]
#[cfg(unix)]
#[cfg_attr(miri, ignore = "needs host processes (tar, bash) and a tempdir")]
fn generic_sh_installs_each_product_from_its_own_tarball() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;

    let mut cfg = generic_config();
    cfg.product = "oxdock".to_string();
    let scripts = root.join("scripts-multi")?;
    write_assets(&cfg, &scripts).context("generate installers")?;
    let install_sh = scripts.join("install.sh")?;
    let ps1_text = resolver.read_to_string(&scripts.join("install.ps1")?)?;
    assert!(
        ps1_text.contains("if ($env:OXDOCK_PRODUCT)"),
        "generic ps1 must honor the product override: {ps1_text}"
    );
    assert!(
        ps1_text.contains("-notmatch '^[A-Za-z0-9][A-Za-z0-9_-]*$'"),
        "generic ps1 must validate the product slug: {ps1_text}"
    );

    let bundle = root.join("bundle-multi")?;
    resolver.create_dir_all(&bundle)?;
    stage_product_bundles(&root, &resolver, &bundle)?;

    let run_script = indoc::indoc! {r#"
        INHERIT_ENV [INSTALL_DIR, INSTALL_RELEASE_BASE, OXDOCK_PRODUCT]
        WORKSPACE SYSTEM
        RUN ["bash", "__INSTALL__"]
    "#}
    .replace("__INSTALL__", &escape_dsl_string(&install_sh.display()));
    for (selector, placed_name, body, absent) in [
        (
            None,
            "oxdock",
            "#!/bin/sh\necho oxdock-fixture\n",
            "oxdock-render",
        ),
        (
            Some("oxdock-render"),
            "oxdock-render",
            "#!/bin/sh\necho render-fixture\n",
            "oxdock",
        ),
    ] {
        let dest = root.join(&format!("dest-{placed_name}"))?;
        let mut envs = vec![
            ("INSTALL_DIR", dest.as_path().display().to_string()),
            (
                "INSTALL_RELEASE_BASE",
                format!("file://{}", bundle.display()),
            ),
        ];
        if let Some(product) = selector {
            envs.push(("OXDOCK_PRODUCT", product.to_string()));
        }
        parse_and_run(&root, &run_script, &envs)
            .with_context(|| format!("install {placed_name}"))?;
        let placed = dest.join(placed_name)?;
        assert_eq!(
            resolver.read_to_string(&placed)?,
            body,
            "{placed_name} lands from its own tarball"
        );
        let exec_script = indoc::indoc! {r#"
            WORKSPACE SYSTEM
            RUN ["test", "-x", "__BIN__"]
        "#}
        .replace("__BIN__", &escape_dsl_string(&placed.display()));
        parse_and_run(&root, &exec_script, &[])
            .with_context(|| format!("{placed_name} must be executable"))?;
        assert!(
            !dest.join(absent)?.exists(),
            "the other product stays out of {placed_name} install"
        );
    }

    for (idx, evil) in ["../evil", "a/b", "a b", "-lead", "..evil"]
        .iter()
        .enumerate()
    {
        let dest = root.join(&format!("dest-evil-{idx}"))?;
        let envs = [
            ("INSTALL_DIR", dest.as_path().display().to_string()),
            (
                "INSTALL_RELEASE_BASE",
                format!("file://{}", bundle.display()),
            ),
            ("OXDOCK_PRODUCT", (*evil).to_string()),
        ];
        let outcome = parse_and_run(&root, &run_script, &envs);
        assert!(
            outcome.is_err(),
            "malformed OXDOCK_PRODUCT {evil:?} must fail closed"
        );
        assert!(
            !dest.join("oxdock")?.exists(),
            "nothing places for malformed OXDOCK_PRODUCT {evil:?}"
        );
    }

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

    for (cfg_name, cfg, guards, new_guards) in [
        ("generic", generic_config(), 0usize, 1usize),
        ("oxdock", oxdock_config(), 11usize, 0usize),
    ] {
        let dir = root.join(&format!("guard-{cfg_name}"))?;
        write_assets(&cfg, &dir).context("generate installers")?;
        let sh = resolver.read_to_string(&dir.join("install.sh")?)?;
        assert_eq!(
            sh.matches("END { exit (n != 1) }").count(),
            guards,
            "{cfg_name} install.sh must guard every verification site"
        );
        assert_eq!(
            sh.matches("exit 10").count(),
            new_guards,
            "{cfg_name} install.sh plain sums guard count"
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
        INHERIT_ENV [INSTALL_DIR, INSTALL_RELEASE_BASE, OXDOCK_CACHE_DIR]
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
        "export DOWNLOAD_TIMEOUT=2",
        "gh_curl https://github.com/demo.tar.gz -o out >> \"$PROBE_OUT\"",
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
    assert_eq!(lines.len(), 6, "one recorded curl call per probe: {text}");
    // Every recorded invocation carries the Step 2 bounds: connect
    // timeout and mid-body inactivity follow DOWNLOAD_TIMEOUT
    // (default 60), redirect hops are capped, and the scheme lock
    // follows the URL scheme.
    for (idx, line) in lines.iter().enumerate() {
        assert!(
            line.contains("--speed-limit 1024") && line.contains("--max-redirs 10"),
            "probe line {idx} must carry the inactivity limit and redirect cap: {line}"
        );
    }
    for line in &lines[..5] {
        assert!(
            line.contains("--connect-timeout 60") && line.contains("--speed-time 60"),
            "default DOWNLOAD_TIMEOUT=60 must bound every call: {line}"
        );
    }
    assert!(
        lines[0].contains("--proto =http,https --proto-redir =http,https"),
        "http URLs lock to http,https: {}",
        lines[0]
    );
    for line in [&lines[1], &lines[3], &lines[4], &lines[5]] {
        assert!(
            line.contains("--proto =https --proto-redir =https"),
            "https URLs lock to https only: {line}"
        );
    }
    assert!(
        lines[5].contains("--connect-timeout 2") && lines[5].contains("--speed-time 2"),
        "DOWNLOAD_TIMEOUT=2 must reach connect and inactivity bounds: {}",
        lines[5]
    );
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
        sh.contains("RELEASE_BASE='https://example.com/demo/releases/latest/download'"),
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

/// CLI file mode with `--instructions-out-dir` also writes
/// `installers.json` beside `INSTALL.md`.
#[test]
#[cfg_attr(miri, ignore = "needs host process (installer binary) and a tempdir")]
fn cli_writes_installers_json_beside_instructions() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let bin = escape_dsl_string(env!("CARGO_BIN_EXE_oxdock-installer"));
    let script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["__BIN__", "--product", "demo", "--variant", "generic", "--latest-base", "https://example.com/demo/releases/latest/download", "--tag-base", "https://example.com/demo/releases/download", "--out-dir", "out", "--instructions-out-dir", "out", "--targets", "x86_64-unknown-linux-musl"]
    "#}
    .replace("__BIN__", &bin);
    parse_and_run(&root, &script, &[]).context("CLI writes assets plus instructions")?;
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let index = resolver.read_to_string(&root.join("out")?.join("installers.json")?)?;
    assert_eq!(
        index,
        generic_config().render_installers_json(&["x86_64-unknown-linux-musl"])?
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

// ---------------------------------------------------------------------------
// Loopback harness (issue category (a)): ephemeral-port servers that
// stall, trickle, or serve staged files. Rust harness code driving a
// subprocess; never a fixed port.
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum LoopbackMode {
    Stall,
    Trickle,
    Record(Arc<HashMap<String, Vec<u8>>>),
    Truncated(Vec<u8>),
    RedirectOnce {
        location: String,
        body: Vec<u8>,
    },
    /// The first `failures` requests answer 503, later ones serve
    /// `body` with 200. `usize::MAX` failures never recovers.
    Flaky {
        failures: usize,
        body: Vec<u8>,
    },
    /// Answers 503 headers and a partial body, then stalls:
    /// transport fails mid-body while `-w` still reports 503.
    /// Unix-only: construction lives in the `#[cfg(unix)]` sh tests.
    #[cfg(unix)]
    StallAfter503,
}

struct LoopbackGuard {
    addr: String,
    recorded: Arc<Mutex<Vec<String>>>,
    recorded_auth: Arc<Mutex<Vec<(String, String)>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LoopbackGuard {
    fn recorded_paths(&self) -> Vec<String> {
        self.recorded.lock().expect("record lock").clone()
    }

    fn recorded_auth(&self) -> Vec<(String, String)> {
        self.recorded_auth
            .lock()
            .expect("auth record lock")
            .iter()
            .map(|(path, auth)| (path.clone(), common::normalize_auth_scheme(auth)))
            .collect()
    }
}

impl Drop for LoopbackGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_loopback(mode: LoopbackMode) -> LoopbackGuard {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let addr = format!("http://{}", listener.local_addr().expect("local addr"));
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_auth = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let recorded_thread = Arc::clone(&recorded);
    let recorded_auth_thread = Arc::clone(&recorded_auth);
    let stop_thread = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !stop_thread.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                    let mut buf: Vec<u8> = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while buf.len() < 16 * 1024 {
                        match stream.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(n) => {
                                buf.extend_from_slice(&chunk[..n]);
                                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(_) => {
                                if stop_thread.load(Ordering::Relaxed) {
                                    break;
                                }
                            }
                        }
                    }
                    let text = String::from_utf8_lossy(&buf);
                    let path = text.split_whitespace().nth(1).unwrap_or("/").to_string();
                    recorded_thread
                        .lock()
                        .expect("record lock")
                        .push(path.clone());
                    // Header names match case-insensitively. The value
                    // keeps its original case: credentials are
                    // case-sensitive, only the scheme is normalized
                    // (in recorded_auth, via common).
                    let auth = text
                        .lines()
                        .find_map(|l| {
                            let (name, value) = l.split_once(':')?;
                            name.trim()
                                .eq_ignore_ascii_case("authorization")
                                .then(|| value.trim().to_string())
                        })
                        .unwrap_or_default();
                    recorded_auth_thread
                        .lock()
                        .expect("auth record lock")
                        .push((path.clone(), auth));
                    let hold = |stop: &AtomicBool| {
                        while !stop.load(Ordering::Relaxed) {
                            thread::sleep(Duration::from_millis(25));
                        }
                    };
                    match &mode {
                        LoopbackMode::Stall => hold(&stop_thread),
                        #[cfg(unix)]
                        LoopbackMode::StallAfter503 => {
                            let _ = stream.write_all(
                                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4096\r\nConnection: close\r\n\r\nbusy",
                            );
                            let _ = stream.flush();
                            hold(&stop_thread);
                        }
                        LoopbackMode::Trickle => {
                            let head = "HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(head.as_bytes());
                            let _ = stream.write_all(&[b'x'; 64]);
                            let _ = stream.flush();
                            hold(&stop_thread);
                        }
                        LoopbackMode::Record(files) => {
                            let name = path
                                .rsplit('/')
                                .next()
                                .unwrap_or("")
                                .split('?')
                                .next()
                                .unwrap_or("");
                            match files.get(name) {
                                Some(body) => {
                                    let head = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                        body.len()
                                    );
                                    let _ = stream.write_all(head.as_bytes());
                                    let _ = stream.write_all(body);
                                }
                                None => {
                                    let _ = stream.write_all(
                                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                    );
                                }
                            }
                            let _ = stream.flush();
                        }
                        LoopbackMode::Truncated(partial) => {
                            let head = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                partial.len() + 4096
                            );
                            let _ = stream.write_all(head.as_bytes());
                            let _ = stream.write_all(partial);
                            let _ = stream.flush();
                            // Clean FIN before close: on Windows a bare
                            // drop can RST mid-CopyTo (WSAECONNRESET)
                            // instead of delivering the truncated body.
                            let _ = stream.shutdown(std::net::Shutdown::Write);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                            let mut drain = [0u8; 256];
                            while matches!(stream.read(&mut drain), Ok(n) if n > 0) {}
                        }
                        LoopbackMode::RedirectOnce { location, body } => {
                            if path.starts_with("/start") {
                                let head = format!(
                                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                );
                                let _ = stream.write_all(head.as_bytes());
                            } else {
                                let head = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                );
                                let _ = stream.write_all(head.as_bytes());
                                let _ = stream.write_all(body);
                            }
                            let _ = stream.flush();
                        }
                        LoopbackMode::Flaky { failures, body } => {
                            let hits = recorded_thread.lock().expect("record lock").len();
                            if hits <= *failures {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy",
                                );
                            } else {
                                let head = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                );
                                let _ = stream.write_all(head.as_bytes());
                                let _ = stream.write_all(body);
                            }
                            let _ = stream.flush();
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => thread::sleep(Duration::from_millis(5)),
            }
        }
    });
    LoopbackGuard {
        addr,
        recorded,
        recorded_auth,
        stop,
        handle: Some(handle),
    }
}

#[cfg(unix)]
fn run_generated_sh(
    root: &GuardedPath,
    install_sh: &GuardedPath,
    envs: &[(&str, String)],
    inherit: &str,
) -> Result<()> {
    let run_script =
        format!("INHERIT_ENV [{inherit}]\nWORKSPACE SYSTEM\nRUN [\"bash\", \"__INSTALL__\"]\n")
            .replace("__INSTALL__", &escape_dsl_string(&install_sh.display()));
    parse_and_run(root, &run_script, envs)
}

/// Like `run_generated_sh`, but captures the child's stderr so the
/// announcements a run prints can be asserted exactly.
#[cfg(unix)]
fn run_generated_sh_capturing_stderr(
    root: &GuardedPath,
    install_sh: &GuardedPath,
    envs: &[(&str, String)],
    inherit: &str,
) -> Result<String> {
    let run_script =
        format!("INHERIT_ENV [{inherit}]\nWORKSPACE SYSTEM\nRUN [\"bash\", \"__INSTALL__\"]\n")
            .replace("__INSTALL__", &escape_dsl_string(&install_sh.display()));
    let steps = oxdock_core::parse_script(&run_script)
        .map_err(|err| anyhow::anyhow!("generated fixture script failed to parse: {err}"))?;
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let mut io = oxdock_core::ExecIo::new();
    io.set_stderr(Some(buffer.clone()));
    for (key, value) in envs {
        io.insert_inherit_env(key.to_string(), value.clone());
    }
    oxdock_core::run_steps_with_context_result_with_io(root, root, &steps, io)
        .map_err(|err| anyhow::anyhow!("{err:#}"))?;
    Ok(String::from_utf8_lossy(&buffer.lock().expect("stderr buffer lock")).into_owned())
}

#[test]
#[cfg(unix)]
#[cfg_attr(miri, ignore = "needs host processes (bash) and a tempdir")]
fn invalid_download_timeouts_fail_closed_before_network() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let scripts = root.join("scripts-invalid-timeout")?;
    write_assets(&generic_config(), &scripts).context("generate installers")?;
    let install_sh = scripts.join("install.sh")?;
    let dest = root.join("dest-invalid-timeout")?;
    for bad in [
        "abc",
        "0",
        "0.5",
        "0x10",
        "+60",
        " 60",
        "86401",
        "0000060",
        "99999999999999999999",
    ] {
        let envs = [
            ("INSTALL_DIR", dest.as_path().display().to_string()),
            (
                "INSTALL_RELEASE_BASE",
                "https://example.invalid/releases".to_string(),
            ),
            ("INSTALL_DOWNLOAD_TIMEOUT", bad.to_string()),
        ];
        let outcome = run_generated_sh(
            &root,
            &install_sh,
            &envs,
            "INSTALL_DIR, INSTALL_RELEASE_BASE, INSTALL_DOWNLOAD_TIMEOUT",
        );
        assert!(
            outcome.is_err(),
            "timeout {bad:?} must fail closed, got success"
        );
        assert!(
            !dest.join("demo")?.exists(),
            "nothing may be placed on invalid timeout {bad:?}"
        );
    }
    Ok(())
}

#[test]
#[cfg(unix)]
#[cfg_attr(
    miri,
    ignore = "needs host processes (bash, curl), loopback listener, tempdir"
)]
fn generic_sh_stall_and_trickle_fail_bounded() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let scripts = root.join("scripts-stall")?;
    write_assets(&generic_config(), &scripts).context("generate installers")?;
    let install_sh = scripts.join("install.sh")?;
    for (label, mode) in [
        ("stall", LoopbackMode::Stall),
        ("trickle", LoopbackMode::Trickle),
    ] {
        let server = serve_loopback(mode);
        let dest = root.join(&format!("dest-{label}"))?;
        let envs = [
            ("INSTALL_DIR", dest.as_path().display().to_string()),
            ("INSTALL_RELEASE_BASE", server.addr.clone()),
            ("INSTALL_DOWNLOAD_TIMEOUT", "2".to_string()),
        ];
        let started = Instant::now();
        let outcome = run_generated_sh(
            &root,
            &install_sh,
            &envs,
            "INSTALL_DIR, INSTALL_RELEASE_BASE, INSTALL_DOWNLOAD_TIMEOUT",
        );
        let elapsed = started.elapsed();
        assert!(
            outcome.is_err(),
            "{label} server must fail bounded, got success"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "{label} failure must be bounded: {elapsed:?}"
        );
        assert!(!dest.join("demo")?.exists(), "{label} must place nothing");
        drop(server);
    }
    Ok(())
}

/// Step 5 request order (category (a)): the generic sh fetches
/// SHA256SUMS first and never requests the tarball when the asset
/// entry is missing or duplicated; a CRLF sums file installs fine.
#[test]
#[cfg(unix)]
#[cfg_attr(
    miri,
    ignore = "needs host processes (bash, curl), loopback listener, tempdir"
)]
fn generic_sh_sums_first_missing_duplicate_and_crlf() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let scripts = root.join("scripts-sumsorder")?;
    write_assets(&generic_config(), &scripts).context("generate installers")?;
    let install_sh = scripts.join("install.sh")?;
    let bundle = root.join("bundle-sumsorder")?;
    resolver.create_dir_all(&bundle)?;
    let asset = stage_bundle(&root, &resolver, &bundle, false)?;
    let tar_bytes = resolver.read_file(&bundle.join(&asset)?)?;
    let digest = hex(&Sha256::digest(&tar_bytes));

    let serve_and_run = |tag: &str, sums: String| -> Result<(Result<()>, Vec<String>)> {
        let mut files = HashMap::new();
        files.insert("SHA256SUMS".to_string(), sums.into_bytes());
        files.insert(asset.clone(), tar_bytes.clone());
        let record = serve_loopback(LoopbackMode::Record(Arc::new(files)));
        let dest = root.join(&format!("dest-{tag}"))?;
        let envs = [
            ("INSTALL_DIR", dest.as_path().display().to_string()),
            ("INSTALL_RELEASE_BASE", record.addr.clone()),
            ("INSTALL_DOWNLOAD_TIMEOUT", "5".to_string()),
        ];
        let outcome = run_generated_sh(
            &root,
            &install_sh,
            &envs,
            "INSTALL_DIR, INSTALL_RELEASE_BASE, INSTALL_DOWNLOAD_TIMEOUT",
        );
        let paths = record.recorded_paths();
        drop(record);
        Ok((outcome, paths))
    };
    let asset_path = format!("/{asset}");

    // Missing entry: sums fetched, tarball never requested.
    let (outcome, paths) = serve_and_run(
        "missing",
        format!("{}  demo-other.tar.gz\n", "0".repeat(64)),
    )?;
    assert!(outcome.is_err(), "missing sums entry must fail closed");
    assert!(
        paths.iter().any(|p| p.ends_with("/SHA256SUMS")),
        "sums must be fetched first: {paths:?}"
    );
    assert!(
        !paths.iter().any(|p| p == &asset_path),
        "tarball must not be requested on missing entry: {paths:?}"
    );

    // Duplicate entry: same refusal before the tarball request.
    let dup = format!("{digest}  {asset}\n{digest}  {asset}\n");
    let (outcome, paths) = serve_and_run("duplicate", dup)?;
    assert!(outcome.is_err(), "duplicate sums entry must fail closed");
    assert!(
        !paths.iter().any(|p| p == &asset_path),
        "tarball must not be requested on duplicate entry: {paths:?}"
    );

    // CRLF sums: installs, in sums-first order.
    let crlf = format!("{digest}  {asset}\r\n");
    let (outcome, paths) = serve_and_run("crlf", crlf)?;
    outcome.context("CRLF SHA256SUMS must install")?;
    assert!(
        paths.first().is_some_and(|p| p.ends_with("/SHA256SUMS"))
            && paths.iter().any(|p| p == &asset_path),
        "happy path must be sums-first then asset: {paths:?}"
    );
    assert!(
        root.join("dest-crlf")?.join("demo")?.exists(),
        "CRLF install must place the binary"
    );
    Ok(())
}

#[test]
#[cfg(unix)]
#[cfg_attr(
    miri,
    ignore = "needs host processes (bash, curl), loopback listener, tempdir"
)]
fn engine_sh_cold_stall_fails_bounded() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let scripts = root.join("scripts-engine-stall")?;
    write_assets(&oxdock_config(), &scripts).context("generate installers")?;
    let install_sh = scripts.join("install.sh")?;
    let server = serve_loopback(LoopbackMode::Stall);
    let cache = root.join("cache-cold")?;
    let envs = [
        ("OXDOCK_CACHE_DIR", cache.as_path().display().to_string()),
        ("OXDOCK_RELEASE_BASE", server.addr.clone()),
        ("INSTALL_DOWNLOAD_TIMEOUT", "2".to_string()),
    ];
    let started = Instant::now();
    let outcome = run_generated_sh(
        &root,
        &install_sh,
        &envs,
        "OXDOCK_CACHE_DIR, OXDOCK_RELEASE_BASE, INSTALL_DOWNLOAD_TIMEOUT",
    );
    let elapsed = started.elapsed();
    assert!(outcome.is_err(), "cold stall download must fail bounded");
    assert!(
        elapsed < Duration::from_secs(10),
        "engine stall must be bounded: {elapsed:?}"
    );
    let version_dir = cache.join("latest")?;
    assert!(
        !version_dir
            .join(&format!("oxdock-{}.tar.gz", bundle_target()))?
            .exists(),
        "no asset may land in a cold stalled cache"
    );
    Ok(())
}

/// Warm-cache latest probe semantics (Step 2): a stalled probe aborts
/// loudly within the bound and leaves the warm cache untouched.
#[test]
#[cfg(unix)]
#[cfg_attr(
    miri,
    ignore = "needs host processes (bash, curl, tar), loopback listener, tempdir"
)]
fn engine_sh_warm_cache_stalled_probe_fails_bounded_and_keeps_cache() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let scripts = root.join("scripts-warm")?;
    // Unpinned generation: the probe semantics under test are
    // latest-mode only (a pinned copy skips the probe entirely).
    let mut cfg = oxdock_config();
    cfg.pinned_version = None;
    write_assets(&cfg, &scripts).context("generate installers")?;
    let install_sh = scripts.join("install.sh")?;
    let install_ps1_bytes = resolver.read_file(&scripts.join("install.ps1")?)?;
    let install_sh_bytes = resolver.read_file(&install_sh)?;

    // Stage a fake engine bundle: the tarball's `oxdock` binary exits
    // 0, so population completes without a real interpreter.
    let bundle = root.join("bundle-warm")?;
    resolver.create_dir_all(&bundle)?;
    let stage = bundle.join("stage")?;
    resolver.create_dir_all(&stage)?;
    let fake_bin = stage.join("oxdock")?;
    resolver.write_file(&fake_bin, b"#!/bin/sh\nexit 0\n")?;
    let chmod_script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["chmod", "+x", "__BIN__"]
    "#}
    .replace("__BIN__", &escape_dsl_string(&fake_bin.display()));
    parse_and_run(&root, &chmod_script, &[]).context("chmod fake engine")?;
    let asset = format!("oxdock-{}.tar.gz", bundle_target());
    let tar_path = bundle.join(&asset)?;
    let tar_script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["tar", "-czf", "__TAR__", "-C", "__STAGE__", "oxdock"]
    "#}
    .replace("__TAR__", &escape_dsl_string(&tar_path.display()))
    .replace("__STAGE__", &escape_dsl_string(&stage.display()));
    parse_and_run(&root, &tar_script, &[]).context("tar fake bundle")?;
    let oxfile_bytes = b"# dummy installer logic\n".to_vec();
    let mut files: HashMap<String, Vec<u8>> = HashMap::new();
    files.insert(asset.clone(), resolver.read_file(&tar_path)?);
    files.insert("install.sh".to_string(), install_sh_bytes);
    files.insert("install.ps1".to_string(), install_ps1_bytes);
    files.insert("install.oxfile".to_string(), oxfile_bytes.clone());
    let mut sums = String::new();
    for name in [
        asset.as_str(),
        "install.sh",
        "install.ps1",
        "install.oxfile",
    ] {
        let digest = Sha256::digest(&files[name]);
        sums.push_str(&format!("{}  {}\n", hex(&digest), name));
    }
    files.insert("SHA256SUMS".to_string(), sums.into_bytes());
    let record = serve_loopback(LoopbackMode::Record(Arc::new(files)));

    let cache = root.join("cache-warm")?;
    let envs = [
        ("OXDOCK_CACHE_DIR", cache.as_path().display().to_string()),
        ("OXDOCK_RELEASE_BASE", record.addr.clone()),
    ];
    run_generated_sh(
        &root,
        &install_sh,
        &envs,
        "OXDOCK_CACHE_DIR, OXDOCK_RELEASE_BASE",
    )
    .context("first (populating) engine run")?;
    let cached_asset = cache.join("latest")?.join(&asset)?;
    let before = resolver.read_file(&cached_asset)?;
    assert!(!before.is_empty(), "warm cache must hold the asset");

    let stall = serve_loopback(LoopbackMode::Stall);
    let envs = [
        ("OXDOCK_CACHE_DIR", cache.as_path().display().to_string()),
        ("OXDOCK_RELEASE_BASE", stall.addr.clone()),
        ("INSTALL_DOWNLOAD_TIMEOUT", "1".to_string()),
    ];
    let started = Instant::now();
    let outcome = run_generated_sh(
        &root,
        &install_sh,
        &envs,
        "OXDOCK_CACHE_DIR, OXDOCK_RELEASE_BASE, INSTALL_DOWNLOAD_TIMEOUT",
    );
    let elapsed = started.elapsed();
    assert!(
        outcome.is_err(),
        "stalled latest probe must abort loudly, got success"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "warm probe stall must be bounded: {elapsed:?}"
    );
    let after = resolver.read_file(&cached_asset)?;
    assert_eq!(before, after, "stalled probe must not touch the warm cache");
    assert_eq!(
        stall.recorded_paths(),
        vec!["/SHA256SUMS".to_string()],
        "the stalled request must be the warm-cache sums probe, not a cold download"
    );
    Ok(())
}

/// Unpinned-to-pinned handoff: an unpinned engine stub facing a
/// bundle with a bundled pinned stub downloads only the stub
/// first and hands off, so the payload lands once under the
/// pinned tag key and never under `latest`. The warm re-run
/// hands off from the cached stub with no download announcement
/// and no payload or stub requests.
#[test]
#[cfg(unix)]
#[cfg_attr(
    miri,
    ignore = "needs host processes (bash, curl, tar), loopback listener, tempdir"
)]
fn engine_sh_unpinned_stub_hands_off_before_downloading_the_payload() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;

    // Pinned generation: the bundle shapes the outer stub faces.
    let pinned_dir = root.join("scripts-pinned")?;
    write_assets(&oxdock_config(), &pinned_dir).context("generate pinned installers")?;
    // Unpinned generation: the outer stub under test.
    let mut outer_cfg = oxdock_config();
    outer_cfg.pinned_version = None;
    let outer_dir = root.join("scripts-outer")?;
    write_assets(&outer_cfg, &outer_dir).context("generate unpinned installers")?;
    let outer_sh = outer_dir.join("install.sh")?;

    // Stage a fake engine bundle: the tarball's `oxdock` binary
    // exits 0, so population completes without a real interpreter.
    let bundle = root.join("bundle-handoff")?;
    resolver.create_dir_all(&bundle)?;
    let stage = bundle.join("stage")?;
    resolver.create_dir_all(&stage)?;
    let fake_bin = stage.join("oxdock")?;
    resolver.write_file(&fake_bin, b"#!/bin/sh\nexit 0\n")?;
    let chmod_script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["chmod", "+x", "__BIN__"]
    "#}
    .replace("__BIN__", &escape_dsl_string(&fake_bin.display()));
    parse_and_run(&root, &chmod_script, &[]).context("chmod fake engine")?;
    let asset = format!("oxdock-{}.tar.gz", bundle_target());
    let tar_path = bundle.join(&asset)?;
    let tar_script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["tar", "-czf", "__TAR__", "-C", "__STAGE__", "oxdock"]
    "#}
    .replace("__TAR__", &escape_dsl_string(&tar_path.display()))
    .replace("__STAGE__", &escape_dsl_string(&stage.display()));
    parse_and_run(&root, &tar_script, &[]).context("tar fake bundle")?;
    let mut files: HashMap<String, Vec<u8>> = HashMap::new();
    files.insert(asset.clone(), resolver.read_file(&tar_path)?);
    for name in ["install.sh", "install.ps1"] {
        files.insert(
            name.to_string(),
            resolver.read_file(&pinned_dir.join(name)?)?,
        );
    }
    files.insert(
        "install.oxfile".to_string(),
        b"# dummy installer logic\n".to_vec(),
    );
    let mut sums = String::new();
    for name in [
        asset.as_str(),
        "install.sh",
        "install.ps1",
        "install.oxfile",
    ] {
        let digest = Sha256::digest(&files[name]);
        sums.push_str(&format!("{}  {}\n", hex(&digest), name));
    }
    files.insert("SHA256SUMS".to_string(), sums.into_bytes());
    let record = serve_loopback(LoopbackMode::Record(Arc::new(files)));

    let cache = root.join("cache-handoff")?;
    let envs = [
        ("OXDOCK_CACHE_DIR", cache.as_path().display().to_string()),
        ("OXDOCK_RELEASE_BASE", record.addr.clone()),
    ];
    let cold_stderr = run_generated_sh_capturing_stderr(
        &root,
        &outer_sh,
        &envs,
        "OXDOCK_CACHE_DIR, OXDOCK_RELEASE_BASE",
    )
    .context("unpinned stub must hand off and install through the pinned copy")?;
    assert!(
        cold_stderr.contains("downloading oxdock v0.0.0-test"),
        "cold run must announce the pinned download: {cold_stderr}"
    );
    assert!(
        !cold_stderr.contains("downloading oxdock latest"),
        "cold run must not announce an outer latest download: {cold_stderr}"
    );

    assert!(
        !cache.join("latest")?.join(&asset)?.exists(),
        "payload must not be cached under latest"
    );
    assert!(
        cache.join("v0.0.0-test")?.join(&asset)?.exists(),
        "payload cached once under the pinned tag"
    );
    let asset_requests = record
        .recorded_paths()
        .iter()
        .filter(|path| path.ends_with(&asset))
        .count();
    assert_eq!(
        asset_requests,
        1,
        "payload must download once, requests: {:?}",
        record.recorded_paths()
    );
    let cold_paths = record.recorded_paths();

    let warm_stderr = run_generated_sh_capturing_stderr(
        &root,
        &outer_sh,
        &envs,
        "OXDOCK_CACHE_DIR, OXDOCK_RELEASE_BASE",
    )
    .context("warm unpinned stub must hand off from the cached stub")?;
    assert!(
        warm_stderr.contains("using cached oxdock v0.0.0-test"),
        "warm run must announce the pinned cache hit: {warm_stderr}"
    );
    assert!(
        !warm_stderr.contains("downloading"),
        "warm run must not announce a download: {warm_stderr}"
    );
    assert!(
        !cache.join("latest")?.join(&asset)?.exists(),
        "payload must still not be cached under latest after the warm run"
    );

    let warm_paths = record.recorded_paths();
    let new_paths = &warm_paths[cold_paths.len()..];
    let sums_requests = new_paths
        .iter()
        .filter(|path| path.ends_with("SHA256SUMS"))
        .count();
    assert!(
        sums_requests <= 1,
        "warm run may fetch checksums only for the freshness probe, requests: {new_paths:?}"
    );
    assert_eq!(
        new_paths
            .iter()
            .filter(|path| path.ends_with(&asset))
            .count(),
        0,
        "warm run must not re-download the payload, requests: {new_paths:?}"
    );
    assert_eq!(
        new_paths
            .iter()
            .filter(|path| path.ends_with("install.sh"))
            .count(),
        0,
        "warm run must not re-download the stub, requests: {new_paths:?}"
    );
    Ok(())
}

/// Step 7 action-leg behavior: the Unix leg downloads the stub to
/// a file (no pipe), after validating INSTALL_DOWNLOAD_TIMEOUT and
/// the URL scheme. Stalls and truncated bodies fail before anything
/// executes; a complete stub runs from the file.
#[test]
#[cfg(unix)]
#[cfg_attr(
    miri,
    ignore = "needs host processes (bash, curl), loopback listener, tempdir"
)]
fn outer_fetch_action_leg_is_bounded_and_file_delivered() -> Result<()> {
    let crate_dir = env!("CARGO_MANIFEST_DIR").replace('\\', "/");
    let workspace = crate_dir
        .strip_suffix("/crates/oxdock-installer")
        .expect("crate under workspace");
    let ws_root = GuardedPath::new_root_from_str(workspace).expect("workspace root");
    let ws_resolver = PathResolver::new_guarded(ws_root.clone(), ws_root.clone())?;
    let action = ws_resolver.read_to_string(&ws_root.join("action.yml")?)?;
    let start = action
        .find("t=\"${INSTALL_DOWNLOAD_TIMEOUT:-60}\"")
        .context("action leg validation")?;
    // Take whole lines from the validation start through the
    // subshell that delivers the stub file.
    let mut leg_lines: Vec<&str> = Vec::new();
    for line in action[start..].lines() {
        leg_lines.push(line.trim_start());
        if line.trim() == ")" {
            break;
        }
    }
    assert!(
        leg_lines.last().is_some_and(|l| l.trim() == ")")
            && leg_lines.iter().any(|l| l.contains("bash \"$stub_file\"")),
        "leg extraction must end at the subshell close: {leg_lines:?}"
    );

    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let marker = root.join("executed.marker")?;
    let runner_temp = root.join("runner-temp")?;
    resolver.create_dir_all(&runner_temp)?;
    let assert_stub_cleaned = |resolver: &PathResolver| -> Result<()> {
        let entries = resolver.read_dir_entries(&runner_temp)?;
        assert!(
            entries.is_empty(),
            "stub temp files must be cleaned up, found {} entries",
            entries.len()
        );
        Ok(())
    };

    let run_leg = |root: &GuardedPath,
                   resolver: &PathResolver,
                   tag: &str,
                   url: &str,
                   timeout: Option<&str>|
     -> Result<()> {
        let mut script = format!("STUB_URL=\"{url}\"\n");
        for line in &leg_lines {
            script.push_str(line);
            script.push('\n');
        }
        let script_path = root.join(&format!("leg-{tag}.sh"))?;
        resolver.write_file(&script_path, script.as_bytes())?;
        let mut envs: Vec<(&str, String)> =
            vec![("RUNNER_TEMP", runner_temp.as_path().display().to_string())];
        let mut inherit = "RUNNER_TEMP".to_string();
        if let Some(t) = timeout {
            envs.push(("INSTALL_DOWNLOAD_TIMEOUT", t.to_string()));
            inherit.push_str(", INSTALL_DOWNLOAD_TIMEOUT");
        }
        let run_script = format!(
            "INHERIT_ENV [{inherit}]\nWORKSPACE SYSTEM\nRUN [\"bash\", \"-eo\", \"pipefail\", \"__LEG__\"]\n"
        )
        .replace("__LEG__", &escape_dsl_string(&script_path.display()));
        parse_and_run(root, &run_script, &envs)
    };

    // Complete stub: delivered to a file, then executed.
    {
        let mut files = HashMap::new();
        files.insert(
            "install.sh".to_string(),
            format!("touch {}\n", marker.display()).into_bytes(),
        );
        let record = serve_loopback(LoopbackMode::Record(Arc::new(files)));
        let url = format!("{}/install.sh", record.addr);
        run_leg(&root, &resolver, "ok", &url, Some("5"))
            .context("complete stub must run from the downloaded file")?;
        assert!(marker.exists(), "complete stub must have executed");
        resolver.remove_file(&marker)?;
        assert_stub_cleaned(&resolver)?;
    }

    // Stall: bounded failure, nothing executes.
    let stall = serve_loopback(LoopbackMode::Stall);
    let started = Instant::now();
    let outcome = run_leg(&root, &resolver, "stall", &stall.addr, Some("2"));
    assert!(outcome.is_err(), "stalled outer fetch must fail bounded");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "outer stall must be bounded: {:?}",
        started.elapsed()
    );
    assert!(!marker.exists(), "nothing may execute from a stalled fetch");
    assert_stub_cleaned(&resolver)?;
    drop(stall);

    // Truncated body: curl fails, the partial file never runs.
    let truncated = serve_loopback(LoopbackMode::Truncated(
        format!("touch {}\n# partial stub\n", marker.display()).into_bytes(),
    ));
    let outcome = run_leg(
        &root,
        &resolver,
        "truncated",
        &format!("{}/install.sh", truncated.addr),
        Some("5"),
    );
    assert!(outcome.is_err(), "truncated outer fetch must fail");
    assert!(
        !marker.exists(),
        "nothing may execute from a truncated fetch"
    );
    assert_stub_cleaned(&resolver)?;
    drop(truncated);

    // Invalid timeouts: fail before any request is recorded.
    for bad in ["0", "abc"] {
        let mut files = HashMap::new();
        files.insert("install.sh".to_string(), b"exit 0\n".to_vec());
        let record = serve_loopback(LoopbackMode::Record(Arc::new(files)));
        let url = format!("{}/install.sh", record.addr);
        let outcome = run_leg(&root, &resolver, &format!("bad-{bad}"), &url, Some(bad));
        assert!(outcome.is_err(), "timeout {bad:?} must fail closed");
        assert!(
            record.recorded_paths().is_empty(),
            "timeout {bad:?} must fail before any request"
        );
        drop(record);
    }

    // Unsupported scheme: fail closed before any connection.
    let outcome = run_leg(
        &root,
        &resolver,
        "ftp",
        "ftp://127.0.0.1:21/install.sh",
        Some("2"),
    );
    assert!(outcome.is_err(), "ftp STUB_URL must fail closed");

    // Large stub: file delivery has no pipe to break, so an early
    // exit inside a >128 KB script still succeeds.
    let mut big = format!("exit 0\n# {}\n", "x".repeat(64));
    while big.len() < 140 * 1024 {
        big.push_str(&format!("# {}\n", "y".repeat(200)));
    }
    let mut files = HashMap::new();
    files.insert("big.sh".to_string(), big.into_bytes());
    let record = serve_loopback(LoopbackMode::Record(Arc::new(files)));
    run_leg(
        &root,
        &resolver,
        "big",
        &format!("{}/big.sh", record.addr),
        Some("5"),
    )
    .context("large stub must run from the file without a pipe")?;
    assert_stub_cleaned(&resolver)?;
    Ok(())
}

/// Step 7 pipe guarantee: the rendered sh body lives inside main(),
/// invoked on the last line, so a stream truncated mid-body parses
/// to EOF without running anything. A marker touch placed right
/// after the main() opening proves execution only happens at EOF.
#[test]
#[cfg(unix)]
#[cfg_attr(
    miri,
    ignore = "needs host processes (bash, curl), loopback listener, tempdir"
)]
fn piped_sh_truncated_stream_executes_nothing() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let scripts = root.join("scripts-pipe")?;
    write_assets(&generic_config(), &scripts).context("generate installers")?;
    let render = resolver.read_to_string(&scripts.join("install.sh")?)?;
    let marker = root.join("piped.marker")?;
    let probe = render.replacen(
        "main() {\nset -euo pipefail\n",
        &format!("main() {{\ntouch {}\nset -euo pipefail\n", marker.display()),
        1,
    );
    assert_ne!(probe, render, "probe insertion must land");

    let run_pipe = |addr: &str| -> Result<()> {
        let cmd = format!("curl -fsSL --connect-timeout 5 {addr}/install.sh | bash");
        let run_script = indoc::indoc! {r#"
            WORKSPACE SYSTEM
            RUN ["bash", "-c", "__CMD__"]
        "#}
        .replace("__CMD__", &escape_dsl_string(&cmd));
        parse_and_run(&root, &run_script, &[])
    };

    // Truncated mid-body: bash reaches EOF before main "$@", so the
    // marker line inside main() never runs.
    let cut = probe.len() / 2;
    let truncated = serve_loopback(LoopbackMode::Truncated(probe.as_bytes()[..cut].to_vec()));
    let outcome = run_pipe(&truncated.addr);
    assert!(outcome.is_err(), "truncated pipe must fail");
    assert!(!marker.exists(), "truncated pipe must execute nothing");
    drop(truncated);

    // Complete stream: main runs and the marker appears.
    let mut files = HashMap::new();
    files.insert("install.sh".to_string(), probe.into_bytes());
    let record = serve_loopback(LoopbackMode::Record(Arc::new(files)));
    // The probe script itself installs; point it at a dead base via
    // env so the run stops fast after the marker touch. The marker
    // is the assertion, pair/run failure afterwards is expected
    // noise from the missing bundle: require only the marker.
    let cmd = format!(
        "curl -fsSL --connect-timeout 5 {}/install.sh | bash",
        record.addr
    );
    let run_script = indoc::indoc! {r#"
        INHERIT_ENV [INSTALL_RELEASE_BASE, INSTALL_DIR]
        WORKSPACE SYSTEM
        RUN ["bash", "-c", "__CMD__"]
    "#}
    .replace("__CMD__", &escape_dsl_string(&cmd));
    let dest = root.join("dest-pipe")?;
    let envs = [
        (
            "INSTALL_RELEASE_BASE",
            "https://example.invalid/releases".to_string(),
        ),
        ("INSTALL_DIR", dest.as_path().display().to_string()),
    ];
    let _ = parse_and_run(&root, &run_script, &envs);
    assert!(marker.exists(), "complete pipe must execute main()");
    Ok(())
}

/// Step 7 rendered-text evidence across generated scripts and the
/// committed root surfaces.
#[test]
#[cfg_attr(miri, ignore = "reads committed workspace root files")]
fn rendered_outer_fetch_surfaces_match_contract() -> Result<()> {
    for (cfg, want_connect) in [(generic_config(), 1usize), (oxdock_config(), 3usize)] {
        let sh = cfg.render_sh().context("render sh")?;
        assert_eq!(
            sh.matches("--connect-timeout").count(),
            want_connect,
            "{} sh --connect-timeout occurrences (inner owners only; headers stay plain)",
            cfg.variant.as_str()
        );
        assert_eq!(
            sh.matches("--max-time").count(),
            0,
            "{} sh must never carry a total-time cap (inner downloads stay unbounded in total)",
            cfg.variant.as_str()
        );
        assert!(
            sh.contains("| bash") && sh.contains("curl -fsSL "),
            "{} sh headers must be the plain readable pipe form",
            cfg.variant.as_str()
        );
        assert!(
            !sh.contains("(trap '' PIPE;") && !sh.contains("s=\"$(curl"),
            "{} sh headers must not buffer through a subshell",
            cfg.variant.as_str()
        );
        assert!(
            sh.contains("\nmain() {\nset -euo pipefail")
                && sh.trim_end().ends_with("}\nmain \"$@\""),
            "{} sh body must run inside main() invoked on the last line",
            cfg.variant.as_str()
        );
        if cfg.variant.as_str() == "generic" {
            // Step 5 rendered order: sums download precedes the asset
            // download in both shells.
            let sums_at = sh
                .find("download_to_file \"$BASE/SHA256SUMS\"")
                .context("generic sh sums download")?;
            let asset_at = sh
                .find("download_to_file \"$BASE/$ASSET\"")
                .context("generic sh asset download")?;
            assert!(
                sums_at < asset_at,
                "generic sh must fetch SHA256SUMS before the asset"
            );
            let ps1_text = cfg.render_ps1().context("render generic ps1")?;
            let sums_at = ps1_text
                .find("Invoke-DownloadFile \"$Base/SHA256SUMS\"")
                .context("generic ps1 sums download")?;
            let asset_at = ps1_text
                .find("Invoke-DownloadFile \"$Base/$Asset\"")
                .context("generic ps1 asset download")?;
            assert!(
                sums_at < asset_at,
                "generic ps1 must fetch SHA256SUMS before the asset"
            );
        }
        let ps1 = cfg.render_ps1().context("render ps1")?;
        assert_eq!(
            ps1.matches("-TimeoutSec 60").count(),
            0,
            "{} ps1 headers must stay plain; the inner helper owns the bound",
            cfg.variant.as_str()
        );
        assert_eq!(
            ps1.lines()
                .filter(|l| { l.trim_start().starts_with('#') && l.contains("(irm ") })
                .count(),
            2,
            "{} ps1 headers must be the wrapped powershell -c form",
            cfg.variant.as_str()
        );
        assert_eq!(
            ps1.matches("& { $ErrorActionPreference = 'Stop';").count(),
            0,
            "{} ps1 headers must be the plain irm form",
            cfg.variant.as_str()
        );
        assert_eq!(
            ps1.matches("-notmatch '\\A[0-9]{1,6}\\z'").count(),
            1,
            "{} ps1 timeout regex lives only in the inner block",
            cfg.variant.as_str()
        );
        assert_eq!(
            ps1.matches("$env:VERSION").count(),
            0,
            "{} ps1 must never read VERSION from the environment",
            cfg.variant.as_str()
        );
        assert_eq!(
            ps1.matches("Env:VERSION").count(),
            0,
            "{} ps1 pinned header must be the plain tag-URL irm form",
            cfg.variant.as_str()
        );
        assert_eq!(
            ps1.lines()
                .filter(|l| l.contains("(irm ") && l.contains("/download/v"))
                .count(),
            1,
            "{} ps1 pinned header must fetch the script at its tag",
            cfg.variant.as_str()
        );
        // Exactly the outer quote pair per header line and no
        // inner quotes or `$`: inner quotes are stripped by
        // Windows PowerShell 5.1 forwarding, and `$` would
        // interpolate in Bash and PowerShell double quotes.
        // The bare payload is what lets one spelling run from
        // Command Prompt, Bash, and PowerShell unchanged.
        assert_eq!(
            ps1.lines()
                .filter(|l| {
                    l.trim_start().starts_with('#')
                        && l.contains("powershell -c \"")
                        && (l.matches('"').count() != 2 || l.contains('$'))
                })
                .count(),
            0,
            "{} ps1 headers must carry only the outer double quotes and no $",
            cfg.variant.as_str()
        );
        assert_eq!(
            ps1.matches("-bor [Net.SecurityProtocolType]::Tls12")
                .count(),
            2,
            "{} ps1 TLS 1.2 line (inner set + header footnote)",
            cfg.variant.as_str()
        );
        let progress_lines = ps1
            .lines()
            .filter(|l| {
                l.trim().starts_with("$ProgressPreference") && !l.trim_start().starts_with('#')
            })
            .count();
        assert_eq!(
            progress_lines,
            1,
            "{} ps1 must set ProgressPreference once in-script",
            cfg.variant.as_str()
        );
        assert!(
            ps1.contains("execution policy") && ps1.contains("running scripts is disabled"),
            "{} ps1 header must name the execution-policy failure",
            cfg.variant.as_str()
        );
    }

    let crate_dir = env!("CARGO_MANIFEST_DIR").replace('\\', "/");
    let workspace = crate_dir
        .strip_suffix("/crates/oxdock-installer")
        .expect("crate under workspace");
    let ws_root = GuardedPath::new_root_from_str(workspace).expect("workspace root");
    let resolver = PathResolver::new_guarded(ws_root.clone(), ws_root.clone())?;
    let readme = resolver.read_to_string(&ws_root.join("README.md")?)?;
    assert!(
        readme.contains("curl -fsSL ")
            && readme.contains("powershell -c \"(irm ")
            && !readme.contains("(trap '' PIPE;")
            && !readme.contains("(t=\"${INSTALL_DOWNLOAD_TIMEOUT"),
        "root README must carry the wrapped outer forms"
    );
    let action = resolver.read_to_string(&ws_root.join("action.yml")?)?;
    assert!(
        action.contains("-TimeoutSec")
            && action.contains("SecurityProtocol")
            && action.contains("-o \"$stub_file\"")
            && action.contains("bash \"$stub_file\"")
            && !action.contains("(trap '' PIPE;"),
        "root action.yml legs must be bounded and pipe-free on Unix"
    );
    let crate_readme =
        resolver.read_to_string(&ws_root.join("crates/oxdock-installer/README.md")?)?;
    assert!(
        crate_readme.contains("curl -fsSL")
            && crate_readme.contains("SecurityProtocol")
            && crate_readme.contains("INSTALL_DOWNLOAD_TIMEOUT"),
        "installer README must name the plain forms and the inner bound: {crate_readme}"
    );
    Ok(())
}

/// PowerShell behavioral legs (Step 1/4): gated on `pwsh` presence;
/// mandatory on Windows runners where pwsh ships.
#[test]
#[cfg_attr(miri, ignore = "needs host pwsh process and loopback listener")]
fn pwsh_generic_invalid_timeout_and_stall_fail_closed() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    if !pwsh_present(&root) {
        return Ok(());
    }
    let scripts = root.join("scripts-pwsh-stall")?;
    write_assets(&generic_config(), &scripts).context("generate installers")?;
    let install_ps1 = scripts.join("install.ps1")?;
    let dest = root.join("dest-pwsh-stall")?;
    let run_ps1 = |timeout: &str, base: &str| -> Result<()> {
        let script = indoc::indoc! {r#"
            INHERIT_ENV [INSTALL_DIR, INSTALL_RELEASE_BASE, INSTALL_DOWNLOAD_TIMEOUT]
            WORKSPACE SYSTEM
            RUN ["pwsh", "-NoProfile", "-NonInteractive", "-File", "__INSTALL__"]
        "#}
        .replace("__INSTALL__", &escape_dsl_string(&install_ps1.display()));
        let envs = [
            ("INSTALL_DIR", dest.as_path().display().to_string()),
            ("INSTALL_RELEASE_BASE", base.to_string()),
            ("INSTALL_DOWNLOAD_TIMEOUT", timeout.to_string()),
        ];
        parse_and_run(&root, &script, &envs)
    };
    for bad in ["abc", "0"] {
        assert!(
            run_ps1(bad, "https://example.invalid/releases").is_err(),
            "pwsh timeout {bad:?} must fail closed"
        );
    }
    let stall = serve_loopback(LoopbackMode::Stall);
    let started = Instant::now();
    let outcome = run_ps1("2", &stall.addr);
    assert!(outcome.is_err(), "pwsh stall must fail bounded");
    assert!(
        started.elapsed() < Duration::from_secs(25),
        "pwsh stall must be bounded: {:?}",
        started.elapsed()
    );
    assert!(
        !dest.join("demo.exe")?.exists() && !dest.join("demo")?.exists(),
        "pwsh stall must place nothing"
    );

    // Mid-body trickle: headers arrive, body stalls. Only
    // ReadWriteTimeout bounds this phase.
    let trickle = serve_loopback(LoopbackMode::Trickle);
    let started = Instant::now();
    let outcome = run_ps1("2", &trickle.addr);
    assert!(outcome.is_err(), "pwsh trickle must fail bounded");
    assert!(
        started.elapsed() < Duration::from_secs(25),
        "pwsh trickle (ReadWriteTimeout) must be bounded: {:?}",
        started.elapsed()
    );
    assert!(
        !dest.join("demo.exe")?.exists() && !dest.join("demo")?.exists(),
        "pwsh trickle must place nothing"
    );
    drop(trickle);

    // Engine variant cold stall through the same helper with auth
    // headers attached per hop.
    let engine_scripts = root.join("scripts-pwsh-engine-stall")?;
    write_assets(&oxdock_config(), &engine_scripts).context("generate engine installers")?;
    let engine_ps1 = engine_scripts.join("install.ps1")?;
    let stall2 = serve_loopback(LoopbackMode::Stall);
    let cache = root.join("cache-pwsh-stall")?;
    let script = indoc::indoc! {r#"
        INHERIT_ENV [OXDOCK_CACHE_DIR, OXDOCK_RELEASE_BASE, INSTALL_DOWNLOAD_TIMEOUT]
        WORKSPACE SYSTEM
        RUN ["pwsh", "-NoProfile", "-NonInteractive", "-File", "__INSTALL__"]
    "#}
    .replace("__INSTALL__", &escape_dsl_string(&engine_ps1.display()));
    let envs = [
        ("OXDOCK_CACHE_DIR", cache.as_path().display().to_string()),
        ("OXDOCK_RELEASE_BASE", stall2.addr.clone()),
        ("INSTALL_DOWNLOAD_TIMEOUT", "2".to_string()),
    ];
    let started = Instant::now();
    let outcome = parse_and_run(&root, &script, &envs);
    assert!(outcome.is_err(), "pwsh engine stall must fail bounded");
    assert!(
        started.elapsed() < Duration::from_secs(25),
        "pwsh engine stall must be bounded: {:?}",
        started.elapsed()
    );
    Ok(())
}

/// Extract one top-level PowerShell function definition (from its
/// `function Name {` line to the first column-0 closing brace).
fn extract_ps_function(text: &str, name: &str) -> Result<String> {
    let start = text
        .find(&format!("function {name} {{"))
        .with_context(|| format!("{name} definition"))?;
    let rest = &text[start..];
    let rel_end = rest.find("\n}\n").context("function end")?;
    Ok(rest[..rel_end + 3].to_string())
}

/// Native path for PowerShell-side URI construction: verbatim
/// prefixes stripped, single quotes doubled for the probe literal.
/// The probe computes `([Uri]$raw).AbsoluteUri` on drive paths so
/// spaces/reserved characters escape inside .NET instead of
/// breaking a hand-concatenated file URI.
fn ps_raw_path(path: &GuardedPath) -> String {
    path.as_path()
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\'', "''")
}

/// Step 4/6 helper behavior (pwsh-gated): the lifted
/// `Invoke-DownloadFile` file:// branch and `.part` cleanup, the
/// lifted `Get-AuthHeaders` origin filter, and redirect hops
/// (same-origin and cross-origin) through the real callback.
#[test]
#[cfg_attr(miri, ignore = "needs host pwsh process and loopback listener")]
fn pwsh_download_helper_file_scheme_auth_and_redirects() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    if !pwsh_present(&root) {
        return Ok(());
    }
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let scripts = root.join("scripts-pwsh-helper")?;
    write_assets(&oxdock_config(), &scripts).context("generate installers")?;
    let ps1 = resolver.read_to_string(&scripts.join("install.ps1")?)?;
    let helper = extract_ps_function(&ps1, "Invoke-DownloadFile")?;
    let auth_fn = extract_ps_function(&ps1, "Get-AuthHeaders")?;

    let src = root.join("payload-src.txt")?;
    resolver.write_file(&src, b"payload-bytes")?;
    let out_file = root.join("payload-out.txt")?;
    let missing_out = root.join("payload-missing.txt")?;
    let trickle_out = root.join("payload-trickle.txt")?;
    let same_out = root.join("payload-same.txt")?;
    let cross_out = root.join("payload-cross.txt")?;
    let plain_out = root.join("payload-plain.txt")?;
    let truncated_out = root.join("payload-truncated.txt")?;
    let results = root.join("helper-results.txt")?;

    let same_origin = serve_loopback(LoopbackMode::RedirectOnce {
        location: "/final".to_string(),
        body: b"same-origin-body".to_vec(),
    });
    let cross_target = {
        let mut files = HashMap::new();
        files.insert("final".to_string(), b"cross-body".to_vec());
        serve_loopback(LoopbackMode::Record(Arc::new(files)))
    };
    let cross_origin = serve_loopback(LoopbackMode::RedirectOnce {
        location: format!("{}/final", cross_target.addr),
        body: Vec::new(),
    });
    let trickle = serve_loopback(LoopbackMode::Trickle);
    let plain_origin = serve_loopback(LoopbackMode::RedirectOnce {
        location: "/final".to_string(),
        body: b"plain-body".to_vec(),
    });
    let truncated_server = serve_loopback(LoopbackMode::Truncated(b"partial-payload".to_vec()));

    let probe = indoc::indoc! {r#"
        $ErrorActionPreference = 'Stop'
        $DownloadTimeoutSec = 5
        $env:GITHUB_TOKEN = 'secret-token'
        $results = @()
        __HELPER__
        __AUTHFN__
        $cb = { param($u) Get-AuthHeaders $u }
        $script:evalLog = @()
        $redirectCb = { param($u) $script:evalLog += $u; if ($u.StartsWith('__SAME_BASE__/') -or $u.StartsWith('__CROSS_BASE__/')) { @{ Authorization = 'Bearer secret-token' } } else { @{} } }
        function AuthOf($u) {
          $h = Get-AuthHeaders $u
          if ($h.ContainsKey('Authorization')) { 'yes' } else { 'no' }
        }
        $env:GITHUB_SERVER_URL = 'https://git.example.com'
        $results += "auth:gh=$(AuthOf 'https://github.com/x'),server=$(AuthOf 'https://git.example.com/x'),evil=$(AuthOf 'https://evil.example/x'),http=$(AuthOf 'http://git.example.com/x')"
        $env:GITHUB_SERVER_URL = 'https://'
        $results += "auth-bare:evil=$(AuthOf 'https://evil.example/x'),gh=$(AuthOf 'https://github.com/x')"
        $srcRaw = '__SRC_RAW__'
        $srcUrl = if ($srcRaw -match '^[A-Za-z]:') { ([Uri]$srcRaw).AbsoluteUri } else { "file://$srcRaw" }
        Invoke-DownloadFile $srcUrl '__OUT__' $cb
        $results += "file:content=$([IO.File]::ReadAllText('__OUT__'))"
        $results += "file:part=$(Test-Path -LiteralPath '__OUT__.part')"
        try {
          $missingRaw = '__MISSING_RAW__'
          $missingUrl = if ($missingRaw -match '^[A-Za-z]:') { ([Uri]$missingRaw).AbsoluteUri } else { "file://$missingRaw" }
          Invoke-DownloadFile $missingUrl '__MISSING_OUT__' $cb
          $results += 'missing:no-error'
        } catch {
          $results += "missing:msg=$($_.Exception.Message)"
        }
        $results += "missing:part=$(Test-Path -LiteralPath '__MISSING_OUT__.part'),dest=$(Test-Path -LiteralPath '__MISSING_OUT__')"
        Invoke-DownloadFile '__PLAIN_URL__' '__PLAIN_OUT__' $cb
        $results += "plain:content=$([IO.File]::ReadAllText('__PLAIN_OUT__'))"
        Invoke-DownloadFile '__SAME_URL__' '__SAME_OUT__' $redirectCb
        $results += "same:content=$([IO.File]::ReadAllText('__SAME_OUT__'))"
        Invoke-DownloadFile '__CROSS_URL__' '__CROSS_OUT__' $redirectCb
        $results += "cross:content=$([IO.File]::ReadAllText('__CROSS_OUT__'))"
        $DownloadTimeoutSec = 2
        try {
          Invoke-DownloadFile '__TRICKLE_URL__' '__TRICKLE_OUT__' $cb
          $results += 'trickle:no-error'
        } catch {
          $results += "trickle:msg=$($_.Exception.Message)"
        }
        $results += "trickle:part=$(Test-Path -LiteralPath '__TRICKLE_OUT__.part'),dest=$(Test-Path -LiteralPath '__TRICKLE_OUT__')"
        try {
          Invoke-DownloadFile '__TRUNCATED_URL__' '__TRUNCATED_OUT__' $cb
          $results += 'truncated:no-error'
        } catch {
          $results += "truncated:msg=$($_.Exception.Message)"
        }
        $results += "truncated:part=$(Test-Path -LiteralPath '__TRUNCATED_OUT__.part'),dest=$(Test-Path -LiteralPath '__TRUNCATED_OUT__')"
        $results += "eval:$($script:evalLog -join ',')"
        [IO.File]::WriteAllLines('__RESULTS__', $results)
    "#}
    .replace("__HELPER__", &helper)
    .replace("__AUTHFN__", &auth_fn)
    .replace("__SRC_RAW__", &ps_raw_path(&src))
    .replace("__SAME_BASE__", &same_origin.addr)
    .replace("__CROSS_BASE__", &cross_origin.addr)
    .replace("__OUT__", &ps_raw_path(&out_file))
    .replace(
        "__MISSING_RAW__",
        &ps_raw_path(&root.join("does-not-exist.txt")?),
    )
    .replace("__MISSING_OUT__", &ps_raw_path(&missing_out))
    .replace("__TRICKLE_OUT__", &ps_raw_path(&trickle_out))
    .replace("__SAME_OUT__", &ps_raw_path(&same_out))
    .replace("__CROSS_OUT__", &ps_raw_path(&cross_out))
    .replace("__PLAIN_OUT__", &ps_raw_path(&plain_out))
    .replace("__TRUNCATED_OUT__", &ps_raw_path(&truncated_out))
    .replace("__RESULTS__", &ps_raw_path(&results))
    .replace("__SAME_URL__", &format!("{}/start", same_origin.addr))
    .replace("__CROSS_URL__", &format!("{}/start", cross_origin.addr))
    .replace("__PLAIN_URL__", &format!("{}/start", plain_origin.addr))
    .replace(
        "__TRUNCATED_URL__",
        &format!("{}/file.bin", truncated_server.addr),
    )
    .replace("__TRICKLE_URL__", &format!("{}/file.bin", trickle.addr));
    let probe_path = root.join("helper-probe.ps1")?;
    resolver.write_file(&probe_path, probe.as_bytes())?;
    let run_script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["pwsh", "-NoProfile", "-NonInteractive", "-File", "__PROBE__"]
    "#}
    .replace("__PROBE__", &escape_dsl_string(&probe_path.display()));
    let started = Instant::now();
    parse_and_run(&root, &run_script, &[]).context("pwsh helper probe")?;
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "helper probe must be bounded: {:?}",
        started.elapsed()
    );

    let text = resolver.read_to_string(&results)?;
    assert!(
        text.contains("auth:gh=yes,server=yes,evil=no,http=no"),
        "auth filter verdicts: {text}"
    );
    assert!(
        text.contains("auth-bare:evil=no,gh=yes"),
        "bare server verdicts: {text}"
    );
    assert!(
        text.contains("file:content=payload-bytes") && text.contains("file:part=False"),
        "file:// copy must land dest without .part residue: {text}"
    );
    assert!(
        text.contains("download failed:") && text.contains(": not found"),
        "missing file:// must fail with not found: {text}"
    );
    assert!(
        text.contains("missing:part=False,dest=False"),
        "missing file:// must leave neither dest nor .part: {text}"
    );
    assert!(
        text.contains("same:content=same-origin-body"),
        "same-origin redirect must land the body: {text}"
    );
    assert!(
        text.contains("cross:content=cross-body"),
        "cross-origin redirect must land the body: {text}"
    );
    assert!(
        text.contains("trickle:part=False,dest=False"),
        "trickle must fail bounded leaving no .part: {text}"
    );
    let trickle_msg = text
        .lines()
        .find(|line| line.starts_with("trickle:msg="))
        .unwrap_or("");
    assert!(
        trickle_msg.starts_with("trickle:msg=download failed:")
            && !trickle_msg.contains("truncated body"),
        "trickle timeout must surface as a download failure, not a truncation: {text}"
    );
    assert!(
        text.contains("plain:content=plain-body"),
        "plain-http call through Get-AuthHeaders must land the body: {text}"
    );
    assert!(
        text.contains("truncated body"),
        "truncated body must be rejected by the ContentLength check: {text}"
    );
    assert!(
        text.contains("truncated:part=False,dest=False"),
        "truncated body must leave neither dest nor .part: {text}"
    );
    assert!(
        text.contains(&format!("{}/final", cross_target.addr)),
        "redirect callback must be evaluated for the cross-origin hop too: {text}"
    );
    // Non-vacuous hop accounting: the real Get-AuthHeaders callback
    // withholds the token on plain http, while the origin-scoped
    // redirect callback attaches same-origin and withholds
    // cross-origin, per hop.
    assert_eq!(
        plain_origin.recorded_auth(),
        vec![
            ("/start".to_string(), String::new()),
            ("/final".to_string(), String::new()),
        ],
        "real Get-AuthHeaders callback must never attach on http: {:?}",
        plain_origin.recorded_auth()
    );
    assert_eq!(
        same_origin.recorded_auth(),
        vec![
            ("/start".to_string(), "Bearer secret-token".to_string()),
            ("/final".to_string(), "Bearer secret-token".to_string()),
        ],
        "same-origin hops must both carry the token: {:?}",
        same_origin.recorded_auth()
    );
    assert_eq!(
        cross_origin.recorded_auth(),
        vec![("/start".to_string(), "Bearer secret-token".to_string())],
        "cross-origin first hop must carry the token: {:?}",
        cross_origin.recorded_auth()
    );
    assert_eq!(
        cross_target.recorded_auth(),
        vec![("/final".to_string(), String::new())],
        "cross-origin target must receive no token: {:?}",
        cross_target.recorded_auth()
    );
    Ok(())
}

/// Transient 503s retry the whole transfer: a flaky origin that
/// answers 503 twice then recovers lands the body (CI smoke hit
/// exactly this on raw.githubusercontent.com: the branch oxfile
/// fetch 503'd and the install died). A permanently-503 origin
/// still fails with the HTTP 503 message after the bounded
/// attempts, leaving neither dest nor `.part`.
#[test]
#[cfg_attr(miri, ignore = "needs host pwsh process and loopback listener")]
fn pwsh_download_helper_retries_transient_503() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    if !pwsh_present(&root) {
        return Ok(());
    }
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let scripts = root.join("scripts-pwsh-retry")?;
    write_assets(&oxdock_config(), &scripts).context("generate installers")?;
    let ps1 = resolver.read_to_string(&scripts.join("install.ps1")?)?;
    let helper = extract_ps_function(&ps1, "Invoke-DownloadFile")?;

    let flaky_out = root.join("retry-flaky-out.txt")?;
    let busy_out = root.join("retry-busy-out.txt")?;
    let missing_out = root.join("retry-missing-out.txt")?;
    let results = root.join("retry-results.txt")?;
    let flaky = serve_loopback(LoopbackMode::Flaky {
        failures: 2,
        body: b"recovered".to_vec(),
    });
    let busy = serve_loopback(LoopbackMode::Flaky {
        failures: usize::MAX,
        body: Vec::new(),
    });
    let missing = serve_loopback(LoopbackMode::Record(Arc::new(HashMap::new())));

    let probe = indoc::indoc! {r#"
        $ErrorActionPreference = 'Stop'
        $DownloadTimeoutSec = 5
        __HELPER__
        $cb = { param($u) @{} }
        $results = @()
        try {
          Invoke-DownloadFile '__FLAKY_URL__' '__FLAKY_OUT__' $cb
          $results += "flaky:content=$([IO.File]::ReadAllText('__FLAKY_OUT__'))"
        } catch {
          $results += "flaky:msg=$($_.Exception.Message)"
        }
        $results += "flaky:part=$(Test-Path -LiteralPath '__FLAKY_OUT__.part')"
        try {
          Invoke-DownloadFile '__BUSY_URL__' '__BUSY_OUT__' $cb
          $results += 'busy:no-error'
        } catch {
          $results += "busy:msg=$($_.Exception.Message)"
        }
        $results += "busy:part=$(Test-Path -LiteralPath '__BUSY_OUT__.part'),dest=$(Test-Path -LiteralPath '__BUSY_OUT__')"
        try {
          Invoke-DownloadFile '__MISSING_URL__' '__MISSING_OUT__' $cb
          $results += 'missing:no-error'
        } catch {
          $results += "missing:msg=$($_.Exception.Message)"
        }
        $results += "missing:part=$(Test-Path -LiteralPath '__MISSING_OUT__.part'),dest=$(Test-Path -LiteralPath '__MISSING_OUT__')"
        [IO.File]::WriteAllLines('__RESULTS__', $results)
    "#}
    .replace("__HELPER__", &helper)
    .replace("__FLAKY_OUT__", &ps_raw_path(&flaky_out))
    .replace("__BUSY_OUT__", &ps_raw_path(&busy_out))
    .replace("__MISSING_OUT__", &ps_raw_path(&missing_out))
    .replace("__RESULTS__", &ps_raw_path(&results))
    .replace("__FLAKY_URL__", &format!("{}/file.bin", flaky.addr))
    .replace("__BUSY_URL__", &format!("{}/file.bin", busy.addr))
    .replace("__MISSING_URL__", &format!("{}/file.bin", missing.addr));
    let probe_path = root.join("retry-probe.ps1")?;
    resolver.write_file(&probe_path, probe.as_bytes())?;
    let run_script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["pwsh", "-NoProfile", "-NonInteractive", "-File", "__PROBE__"]
    "#}
    .replace("__PROBE__", &escape_dsl_string(&probe_path.display()));
    let started = Instant::now();
    parse_and_run(&root, &run_script, &[]).context("pwsh retry probe")?;
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "retry probe must be bounded: {:?}",
        started.elapsed()
    );

    let text = resolver.read_to_string(&results)?;
    assert!(
        text.contains("flaky:content=recovered") && text.contains("flaky:part=False"),
        "503,503,200 must land the recovered body without .part residue: {text}"
    );
    assert!(
        text.contains("busy:msg=download failed:")
            && text.contains("HTTP 503")
            && text.contains("busy:part=False,dest=False"),
        "permanent 503 must fail keyed on the status after bounded retries: {text}"
    );
    let flaky_hits: Vec<String> = flaky
        .recorded_paths()
        .into_iter()
        .filter(|p| p == "/file.bin")
        .collect();
    assert_eq!(
        flaky_hits.len(),
        3,
        "flaky origin must see two 503s then the successful third request: {:?}",
        flaky.recorded_paths()
    );
    let busy_hits: Vec<String> = busy
        .recorded_paths()
        .into_iter()
        .filter(|p| p == "/file.bin")
        .collect();
    assert_eq!(
        busy_hits.len(),
        4,
        "permanent 503 must stop after the bounded four attempts: {:?}",
        busy.recorded_paths()
    );
    assert!(
        text.contains("missing:msg=download failed:")
            && text.contains("HTTP 404")
            && text.contains("missing:part=False,dest=False"),
        "404 must fail keyed on the status with no residue: {text}"
    );
    let missing_hits: Vec<String> = missing
        .recorded_paths()
        .into_iter()
        .filter(|p| p == "/file.bin")
        .collect();
    assert_eq!(
        missing_hits.len(),
        1,
        "404 is not transient and must fail on the first attempt: {:?}",
        missing.recorded_paths()
    );
    Ok(())
}

/// The shell twin of the pwsh retry: `download_to_file` owns the
/// bounded four-attempt transient-status retry loop, so a flaky
/// 503 origin recovers and a permanent 503 fails bounded, while a
/// 404 fails on first sight. Both shell variants (engine and
/// plain) run the same probe; exit codes and stderr ride in a
/// results file the assertions below read back.
#[test]
#[cfg(unix)]
#[cfg_attr(
    miri,
    ignore = "needs host processes (bash, curl) and a loopback listener"
)]
fn sh_download_to_file_retries_transient_503() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    for (label, config) in [("oxdock", oxdock_config()), ("generic", generic_config())] {
        let scripts = root.join(&format!("scripts-sh-retry-{label}"))?;
        write_assets(&config, &scripts).context("generate installers")?;
        let sh = resolver.read_to_string(&scripts.join("install.sh")?)?;
        let mut fns = String::new();
        let sigs: &[&str] = if label == "oxdock" {
            &["gh_curl() {", "download_to_file() {"]
        } else {
            &["download_to_file() {"]
        };
        for &sig in sigs {
            let start = sh.find(sig).context("sh helper definition")?;
            let rest = &sh[start..];
            let rel_end = rest.find("\n}\n").context("sh helper definition end")?;
            fns.push_str(&rest[..rel_end + 3]);
            fns.push('\n');
        }

        let flaky = serve_loopback(LoopbackMode::Flaky {
            failures: 2,
            body: b"recovered".to_vec(),
        });
        let busy = serve_loopback(LoopbackMode::Flaky {
            failures: usize::MAX,
            body: Vec::new(),
        });
        let missing = serve_loopback(LoopbackMode::Record(Arc::new(HashMap::new())));
        let stalled = serve_loopback(LoopbackMode::StallAfter503);
        let plain_ok = serve_loopback(LoopbackMode::Record(Arc::new(HashMap::from([(
            "file.bin".to_string(),
            b"recovered".to_vec(),
        )]))));
        let out_dir = root.join(&format!("retry-out-{label}"))?;

        let probe = indoc::indoc! {r#"
            set -uo pipefail
            DOWNLOAD_TIMEOUT=5
            mkdir -p "$PROBE_OUT_DIR"
            : > "$PROBE_OUT_DIR/results.txt"
            __FNS__
            download_to_file "__FLAKY_URL__" "$PROBE_OUT_DIR/flaky.out" 2>"$PROBE_OUT_DIR/flaky.err"; rc=$?
            printf 'flaky:rc=%s\n' "$rc" >> "$PROBE_OUT_DIR/results.txt"
            printf 'flaky:err=%s\n' "$(cat "$PROBE_OUT_DIR/flaky.err")" >> "$PROBE_OUT_DIR/results.txt"
            download_to_file "__BUSY_URL__" "$PROBE_OUT_DIR/busy.out" 2>"$PROBE_OUT_DIR/busy.err"; rc=$?
            printf 'busy:rc=%s\n' "$rc" >> "$PROBE_OUT_DIR/results.txt"
            printf 'busy:err=%s\n' "$(cat "$PROBE_OUT_DIR/busy.err")" >> "$PROBE_OUT_DIR/results.txt"
            download_to_file "__MISSING_URL__" "$PROBE_OUT_DIR/missing.out" 2>"$PROBE_OUT_DIR/missing.err"; rc=$?
            printf 'missing:rc=%s\n' "$rc" >> "$PROBE_OUT_DIR/results.txt"
            printf 'missing:err=%s\n' "$(cat "$PROBE_OUT_DIR/missing.err")" >> "$PROBE_OUT_DIR/results.txt"
            download_to_file "__STALLED_URL__" "$PROBE_OUT_DIR/stalled.out" 2>"$PROBE_OUT_DIR/stalled.err"; rc=$?
            printf 'stalled:rc=%s\n' "$rc" >> "$PROBE_OUT_DIR/results.txt"
            mkdir -p "$PROBE_OUT_DIR/mvreal/mvout.part"
            printf 'keep\n' > "$PROBE_OUT_DIR/mvreal/mvout.part/keep"
            ln -s "$PROBE_OUT_DIR/mvreal" "$PROBE_OUT_DIR/mvout"
            download_to_file "__OK_URL__" "$PROBE_OUT_DIR/mvout" 2>"$PROBE_OUT_DIR/mv.err"; rc=$?
            printf 'mv:rc=%s\n' "$rc" >> "$PROBE_OUT_DIR/results.txt"
        "#}
        .replace("__FNS__", &fns)
        .replace("__FLAKY_URL__", &format!("{}/file.bin", flaky.addr))
        .replace("__BUSY_URL__", &format!("{}/file.bin", busy.addr))
        .replace("__MISSING_URL__", &format!("{}/file.bin", missing.addr))
        .replace("__STALLED_URL__", &format!("{}/file.bin", stalled.addr))
        .replace("__OK_URL__", &format!("{}/file.bin", plain_ok.addr));
        let probe_path = root.join(&format!("retry-probe-{label}.sh"))?;
        resolver.write_file(&probe_path, probe.as_bytes())?;
        let run_script = indoc::indoc! {r#"
        INHERIT_ENV [PROBE_OUT_DIR]
        WORKSPACE SYSTEM
        RUN ["bash", "__PROBE__"]
    "#}
        .replace("__PROBE__", &escape_dsl_string(&probe_path.display()));
        let envs = [("PROBE_OUT_DIR", out_dir.as_path().display().to_string())];
        let started = Instant::now();
        parse_and_run(&root, &run_script, &envs)
            .with_context(|| format!("sh retry probe ({label})"))?;
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "retry probe must be bounded: {:?}",
            started.elapsed()
        );

        // Verdicts ride on the captured exit codes and stderr in the
        // results file, the recorded request counts, and a direct
        // re-check of the landed files.
        let text = resolver.read_to_string(&out_dir.join("results.txt")?)?;
        assert!(
            text.contains("flaky:rc=0\n") && text.contains("flaky:err=\n"),
            "{label}: 503,503,200 must recover with exit 0 and empty stderr: {text}"
        );
        assert_eq!(
            resolver.read_to_string(&out_dir.join("flaky.out")?)?,
            "recovered",
            "{label}: 503,503,200 must land the recovered body"
        );
        assert!(
            !out_dir.join("flaky.out.part")?.exists(),
            "{label}: recovered download must leave no .part residue"
        );
        let flaky_hits: Vec<String> = flaky
            .recorded_paths()
            .into_iter()
            .filter(|p| p == "/file.bin")
            .collect();
        assert_eq!(
            flaky_hits.len(),
            3,
            "{label}: flaky origin must see two 503s then the successful third request: {:?}",
            flaky.recorded_paths()
        );
        assert!(
            text.contains("busy:rc=22\n")
                && text.contains("busy:err=download failed:")
                && text.contains("HTTP 503")
                && !text.contains("curl: (22)"),
            "{label}: permanent 503 must exit 22 keyed on the status without curl -f noise: {text}"
        );
        let busy_hits: Vec<String> = busy
            .recorded_paths()
            .into_iter()
            .filter(|p| p == "/file.bin")
            .collect();
        assert_eq!(
            busy_hits.len(),
            4,
            "{label}: permanent 503 must stop after the bounded four attempts: {:?}",
            busy.recorded_paths()
        );
        assert!(
            !out_dir.join("busy.out")?.exists() && !out_dir.join("busy.out.part")?.exists(),
            "{label}: permanent 503 must leave neither dest nor .part"
        );
        assert!(
            text.contains("missing:rc=22\n")
                && text.contains("missing:err=download failed:")
                && text.contains("HTTP 404")
                && !text.contains("curl: (22)"),
            "{label}: 404 must exit 22 keyed on the status without curl -f noise: {text}"
        );
        let missing_hits: Vec<String> = missing
            .recorded_paths()
            .into_iter()
            .filter(|p| p == "/file.bin")
            .collect();
        assert_eq!(
            missing_hits.len(),
            1,
            "{label}: 404 is not transient and must fail on first sight: {:?}",
            missing.recorded_paths()
        );
        assert!(
            !out_dir.join("missing.out")?.exists() && !out_dir.join("missing.out.part")?.exists(),
            "{label}: 404 must leave neither dest nor .part"
        );
        assert!(
            text.contains("stalled:rc=28\n"),
            "{label}: a stall mid-503-body must fail on first sight with curl's timeout code, not retry by status: {text}"
        );
        let stalled_hits: Vec<String> = stalled
            .recorded_paths()
            .into_iter()
            .filter(|p| p == "/file.bin")
            .collect();
        assert_eq!(
            stalled_hits.len(),
            1,
            "{label}: stalled 503 transport must be attempted exactly once: {:?}",
            stalled.recorded_paths()
        );
        assert!(
            !out_dir.join("stalled.out")?.exists() && !out_dir.join("stalled.out.part")?.exists(),
            "{label}: stalled download must leave neither dest nor .part"
        );
        assert!(
            text.contains("mv:rc=1\n"),
            "{label}: an mv failure after a clean 200 must propagate, never report success: {text}"
        );
        assert_eq!(
            plain_ok
                .recorded_paths()
                .into_iter()
                .filter(|p| p == "/file.bin")
                .count(),
            1,
            "{label}: mv probe origin must see exactly the one successful request"
        );
        assert!(
            !out_dir.join("mvout.part")?.exists()
                && out_dir.join("mvreal/mvout.part/keep")?.exists(),
            "{label}: failed mv must clean .part and leave the blocked target untouched"
        );
    }
    Ok(())
}

/// Step 5 request order for PowerShell (pwsh-gated, Windows):
/// SHA256SUMS first; missing/duplicate entries never request the
/// tarball; CRLF sums install.
#[test]
#[cfg(windows)]
#[cfg_attr(miri, ignore = "needs host pwsh process and loopback listener")]
fn pwsh_generic_sums_first_missing_duplicate_and_crlf() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    if !pwsh_present(&root) {
        return Ok(());
    }
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let scripts = root.join("scripts-pwsh-sums")?;
    write_assets(&generic_config(), &scripts).context("generate installers")?;
    let install_ps1 = scripts.join("install.ps1")?;
    let asset = match std::env::consts::ARCH {
        "aarch64" => "demo-aarch64-pc-windows-msvc.tar.gz",
        _ => "demo-x86_64-pc-windows-msvc.tar.gz",
    };

    // Stage a real tarball carrying demo.exe for the CRLF happy path.
    let bundle = root.join("bundle-pwsh-sums")?;
    let stage = bundle.join("stage")?;
    resolver.create_dir_all(&stage)?;
    resolver.write_file(&stage.join("demo.exe")?, b"fake-exe-bytes")?;
    let tar_path = bundle.join(asset)?;
    let tar_script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["tar", "-czf", "__TAR__", "-C", "__STAGE__", "demo.exe"]
    "#}
    .replace("__TAR__", &escape_dsl_string(&tar_path.display()))
    .replace("__STAGE__", &escape_dsl_string(&stage.display()));
    parse_and_run(&root, &tar_script, &[]).context("tar the pwsh fixture bundle")?;
    let tar_bytes = resolver.read_file(&tar_path)?;
    let digest = hex(&Sha256::digest(&tar_bytes));

    let serve_and_run =
        |tag: &str, sums: String| -> Result<(Result<()>, Vec<String>, GuardedPath)> {
            let mut files = HashMap::new();
            files.insert("SHA256SUMS".to_string(), sums.into_bytes());
            files.insert(asset.to_string(), tar_bytes.clone());
            let record = serve_loopback(LoopbackMode::Record(Arc::new(files)));
            let dest = root.join(&format!("dest-pwsh-{tag}"))?;
            let envs = [
                ("INSTALL_DIR", dest.as_path().display().to_string()),
                ("INSTALL_RELEASE_BASE", record.addr.clone()),
                ("INSTALL_DOWNLOAD_TIMEOUT", "5".to_string()),
            ];
            let script = indoc::indoc! {r#"
            INHERIT_ENV [INSTALL_DIR, INSTALL_RELEASE_BASE, INSTALL_DOWNLOAD_TIMEOUT]
            WORKSPACE SYSTEM
            RUN ["pwsh", "-NoProfile", "-NonInteractive", "-File", "__INSTALL__"]
        "#}
            .replace("__INSTALL__", &escape_dsl_string(&install_ps1.display()));
            let outcome = parse_and_run(&root, &script, &envs);
            let paths = record.recorded_paths();
            drop(record);
            Ok((outcome, paths, dest))
        };
    let asset_path = format!("/{asset}");

    let (outcome, paths, _) = serve_and_run(
        "missing",
        format!("{}  demo-other.tar.gz\n", "0".repeat(64)),
    )?;
    assert!(outcome.is_err(), "pwsh missing sums entry must fail closed");
    assert!(
        paths.iter().any(|p| p.ends_with("/SHA256SUMS")) && !paths.iter().any(|p| p == &asset_path),
        "pwsh missing entry: sums first, tarball never requested: {paths:?}"
    );

    let dup = format!("{digest}  {asset}\n{digest}  {asset}\n");
    let (outcome, paths, _) = serve_and_run("duplicate", dup)?;
    assert!(
        outcome.is_err(),
        "pwsh duplicate sums entry must fail closed"
    );
    assert!(
        !paths.iter().any(|p| p == &asset_path),
        "pwsh duplicate entry: tarball never requested: {paths:?}"
    );

    let crlf = format!("{digest}  {asset}\r\n");
    let (outcome, paths, dest) = serve_and_run("crlf", crlf)?;
    outcome.context("pwsh CRLF SHA256SUMS must install")?;
    assert!(
        paths.first().is_some_and(|p| p.ends_with("/SHA256SUMS"))
            && paths.iter().any(|p| p == &asset_path),
        "pwsh happy path must be sums-first then asset: {paths:?}"
    );
    assert!(
        dest.join("demo.exe")?.exists(),
        "pwsh CRLF install must place demo.exe"
    );
    Ok(())
}

/// Step 4 warm-cache probe for PowerShell (pwsh-gated, Windows):
/// a stalled latest-sums probe fails bounded and leaves the seeded
/// warm cache byte-identical.
#[test]
#[cfg(windows)]
#[cfg_attr(miri, ignore = "needs host pwsh process and loopback listener")]
fn pwsh_engine_warm_cache_stalled_probe_fails_bounded_and_keeps_cache() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    if !pwsh_present(&root) {
        return Ok(());
    }
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let scripts = root.join("scripts-pwsh-warm")?;
    // Unpinned generation: the probe semantics under test are
    // latest-mode only (a pinned copy skips the probe entirely).
    let mut cfg = oxdock_config();
    cfg.pinned_version = None;
    write_assets(&cfg, &scripts).context("generate installers")?;
    let install_ps1 = scripts.join("install.ps1")?;
    let asset = match std::env::consts::ARCH {
        "aarch64" => "oxdock-aarch64-pc-windows-msvc.tar.gz",
        _ => "oxdock-x86_64-pc-windows-msvc.tar.gz",
    };

    let cache = root.join("cache-pwsh-warm")?;
    let vdir = cache.join("latest")?;
    resolver.create_dir_all(&vdir)?;
    let mut seeded: Vec<u8> = Vec::new();
    for (name, bytes) in [
        (asset.to_string(), b"fake-asset".to_vec()),
        ("install.ps1".to_string(), b"fake-ps1".to_vec()),
        ("install.sh".to_string(), b"fake-sh".to_vec()),
        ("install.oxfile".to_string(), b"fake-ox".to_vec()),
    ] {
        resolver.write_file(&vdir.join(&name)?, &bytes)?;
        seeded
            .extend_from_slice(format!("{}  {}\n", hex(&Sha256::digest(&bytes)), name).as_bytes());
    }
    resolver.write_file(&vdir.join("SHA256SUMS")?, &seeded)?;

    let stall = serve_loopback(LoopbackMode::Stall);
    let script = indoc::indoc! {r#"
        INHERIT_ENV [OXDOCK_CACHE_DIR, OXDOCK_RELEASE_BASE, INSTALL_DOWNLOAD_TIMEOUT]
        WORKSPACE SYSTEM
        RUN ["pwsh", "-NoProfile", "-NonInteractive", "-File", "__INSTALL__"]
    "#}
    .replace("__INSTALL__", &escape_dsl_string(&install_ps1.display()));
    let envs = [
        ("OXDOCK_CACHE_DIR", cache.as_path().display().to_string()),
        ("OXDOCK_RELEASE_BASE", stall.addr.clone()),
        ("INSTALL_DOWNLOAD_TIMEOUT", "2".to_string()),
    ];
    let started = Instant::now();
    let outcome = parse_and_run(&root, &script, &envs);
    assert!(
        outcome.is_err(),
        "pwsh stalled warm probe must fail bounded"
    );
    assert!(
        started.elapsed() < Duration::from_secs(25),
        "pwsh warm probe stall must be bounded: {:?}",
        started.elapsed()
    );
    assert_eq!(
        resolver.read_file(&vdir.join(asset)?)?,
        b"fake-asset",
        "stalled probe must not touch the warm asset"
    );
    assert_eq!(
        resolver.read_file(&vdir.join("SHA256SUMS")?)?,
        seeded,
        "stalled probe must not touch the warm sums"
    );
    assert_eq!(
        stall.recorded_paths(),
        vec!["/SHA256SUMS".to_string()],
        "the stalled request must be the warm-cache sums probe, not a cold download"
    );
    Ok(())
}

/// pwsh twin of `run_generated_sh_capturing_stderr`: captures the
/// child's stderr so announcements can be asserted exactly.
#[cfg(windows)]
fn run_generated_pwsh_capturing_stderr(
    root: &GuardedPath,
    install_ps1: &GuardedPath,
    envs: &[(&str, String)],
    inherit: &str,
) -> Result<String> {
    let run_script = format!(
        "INHERIT_ENV [{inherit}]\nWORKSPACE SYSTEM\nRUN [\"pwsh\", \"-NoProfile\", \"-NonInteractive\", \"-File\", \"__INSTALL__\"]\n"
    )
    .replace("__INSTALL__", &escape_dsl_string(&install_ps1.display()));
    let steps = oxdock_core::parse_script(&run_script)
        .map_err(|err| anyhow::anyhow!("generated fixture script failed to parse: {err}"))?;
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let mut io = oxdock_core::ExecIo::new();
    io.set_stderr(Some(buffer.clone()));
    for (key, value) in envs {
        io.insert_inherit_env(key.to_string(), value.clone());
    }
    let outcome = oxdock_core::run_steps_with_context_result_with_io(root, root, &steps, io);
    let stderr = String::from_utf8_lossy(&buffer.lock().expect("stderr buffer lock")).into_owned();
    outcome.map_err(|err| anyhow::anyhow!("{err:#}\n--- captured pwsh stderr ---\n{stderr}"))?;
    Ok(stderr)
}

/// Unpinned-to-pinned handoff (pwsh twin of
/// `engine_sh_unpinned_stub_hands_off_before_downloading_the_payload`):
/// an unpinned engine stub facing a bundle with a bundled pinned stub
/// downloads only the stub first and hands off, so the payload lands
/// once under the pinned tag key and never under `latest`. The warm
/// re-run hands off from the cached stub with no download
/// announcement and no payload or stub requests.
#[test]
#[cfg(windows)]
#[cfg_attr(miri, ignore = "needs host pwsh process and loopback listener")]
fn pwsh_engine_unpinned_stub_hands_off_before_downloading_the_payload() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    if !pwsh_present(&root) {
        return Ok(());
    }
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;

    // Pinned generation: the bundle shapes the outer stub faces.
    let pinned_dir = root.join("scripts-pwsh-pinned")?;
    write_assets(&oxdock_config(), &pinned_dir).context("generate pinned installers")?;
    // Unpinned generation: the outer stub under test.
    let mut outer_cfg = oxdock_config();
    outer_cfg.pinned_version = None;
    let outer_dir = root.join("scripts-pwsh-outer")?;
    write_assets(&outer_cfg, &outer_dir).context("generate unpinned installers")?;
    let outer_ps1 = outer_dir.join("install.ps1")?;

    // Stage a fake engine bundle: the tarball's `oxdock.exe` is never
    // executed (OXDOCK_ENGINE below swaps execution to attrib.exe,
    // which accepts the oxfile path argument, prints its attributes,
    // and exits 0), so its bytes need not be a real binary.
    let bundle = root.join("bundle-pwsh-handoff")?;
    let stage = bundle.join("stage")?;
    resolver.create_dir_all(&stage)?;
    resolver.write_file(&stage.join("oxdock.exe")?, b"fake-exe-bytes")?;
    let asset = match std::env::consts::ARCH {
        "aarch64" => "oxdock-aarch64-pc-windows-msvc.tar.gz",
        _ => "oxdock-x86_64-pc-windows-msvc.tar.gz",
    };
    let tar_path = bundle.join(asset)?;
    let tar_script = indoc::indoc! {r#"
        WORKSPACE SYSTEM
        RUN ["tar", "-czf", "__TAR__", "-C", "__STAGE__", "oxdock.exe"]
    "#}
    .replace("__TAR__", &escape_dsl_string(&tar_path.display()))
    .replace("__STAGE__", &escape_dsl_string(&stage.display()));
    parse_and_run(&root, &tar_script, &[]).context("tar the pwsh fixture bundle")?;

    // A real PE that ignores extra arguments successfully: pwsh 7
    // (via .NET CreateProcess) cannot start a .bat file directly.
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let engine_exe = format!(r"{system_root}\System32\attrib.exe");
    let engine_path =
        GuardedPath::new_root_from_str(&engine_exe).context("resolve fake engine path")?;
    assert!(
        engine_path.exists(),
        "fake engine {engine_exe} must exist on Windows"
    );

    let mut files: HashMap<String, Vec<u8>> = HashMap::new();
    files.insert(asset.to_string(), resolver.read_file(&tar_path)?);
    for name in ["install.sh", "install.ps1"] {
        files.insert(
            name.to_string(),
            resolver.read_file(&pinned_dir.join(name)?)?,
        );
    }
    files.insert(
        "install.oxfile".to_string(),
        b"# dummy installer logic\n".to_vec(),
    );
    let mut sums = String::new();
    for name in [asset, "install.sh", "install.ps1", "install.oxfile"] {
        let digest = Sha256::digest(&files[name]);
        sums.push_str(&format!("{}  {}\n", hex(&digest), name));
    }
    files.insert("SHA256SUMS".to_string(), sums.into_bytes());
    let record = serve_loopback(LoopbackMode::Record(Arc::new(files)));

    let cache = root.join("cache-pwsh-handoff")?;
    let envs = [
        ("OXDOCK_CACHE_DIR", cache.as_path().display().to_string()),
        ("OXDOCK_RELEASE_BASE", record.addr.clone()),
        ("OXDOCK_ENGINE", engine_exe),
    ];
    let inherit = "OXDOCK_CACHE_DIR, OXDOCK_RELEASE_BASE, OXDOCK_ENGINE";
    let cold_stderr = run_generated_pwsh_capturing_stderr(&root, &outer_ps1, &envs, inherit)
        .context("unpinned stub must hand off and install through the pinned copy")?;
    assert!(
        cold_stderr.contains("downloading oxdock v0.0.0-test"),
        "cold run must announce the pinned download: {cold_stderr}"
    );
    assert!(
        !cold_stderr.contains("downloading oxdock latest"),
        "cold run must not announce an outer latest download: {cold_stderr}"
    );
    assert!(
        !cache.join("latest")?.join(asset)?.exists(),
        "payload must not be cached under latest"
    );
    assert!(
        cache.join("v0.0.0-test")?.join(asset)?.exists(),
        "payload cached once under the pinned tag"
    );
    let asset_requests = record
        .recorded_paths()
        .iter()
        .filter(|path| path.ends_with(asset))
        .count();
    assert_eq!(
        asset_requests,
        1,
        "payload must download once, requests: {:?}",
        record.recorded_paths()
    );
    let cold_paths = record.recorded_paths();

    let warm_stderr = run_generated_pwsh_capturing_stderr(&root, &outer_ps1, &envs, inherit)
        .context("warm unpinned stub must hand off from the cached stub")?;
    assert!(
        warm_stderr.contains("using cached oxdock v0.0.0-test"),
        "warm run must announce the pinned cache hit: {warm_stderr}"
    );
    assert!(
        !warm_stderr.contains("downloading"),
        "warm run must not announce a download: {warm_stderr}"
    );
    assert!(
        !cache.join("latest")?.join(asset)?.exists(),
        "payload must still not be cached under latest after the warm run"
    );

    let warm_paths = record.recorded_paths();
    let new_paths = &warm_paths[cold_paths.len()..];
    let sums_requests = new_paths
        .iter()
        .filter(|path| path.ends_with("SHA256SUMS"))
        .count();
    assert!(
        sums_requests <= 1,
        "warm run may fetch checksums only for the freshness probe, requests: {new_paths:?}"
    );
    assert_eq!(
        new_paths
            .iter()
            .filter(|path| path.ends_with(asset))
            .count(),
        0,
        "warm run must not re-download the payload, requests: {new_paths:?}"
    );
    assert_eq!(
        new_paths
            .iter()
            .filter(|path| path.ends_with("install.ps1"))
            .count(),
        0,
        "warm run must not re-download the stub, requests: {new_paths:?}"
    );
    Ok(())
}

/// Step 7 Windows action leg (pwsh-gated): the extracted leg
/// validates INSTALL_DOWNLOAD_TIMEOUT before any request, fails
/// bounded against a stall server, and runs a complete stub.
#[test]
#[cfg_attr(miri, ignore = "needs host pwsh process and loopback listener")]
fn pwsh_action_windows_leg_is_bounded_and_validated() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let root = temp.as_guarded_path().clone();
    if !pwsh_present(&root) {
        return Ok(());
    }
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let crate_dir = env!("CARGO_MANIFEST_DIR").replace('\\', "/");
    let workspace = crate_dir
        .strip_suffix("/crates/oxdock-installer")
        .expect("crate under workspace");
    let ws_root = GuardedPath::new_root_from_str(workspace).expect("workspace root");
    let ws_resolver = PathResolver::new_guarded(ws_root.clone(), ws_root.clone())?;
    let action = ws_resolver.read_to_string(&ws_root.join("action.yml")?)?;
    let start = action
        .find("$ErrorActionPreference = 'Stop'; if ($PSVersionTable.PSVersion.Major -lt 6)")
        .context("windows leg validation")?;
    let mut leg_lines: Vec<String> = Vec::new();
    for line in action[start..].lines() {
        leg_lines.push(line.trim_start().to_string());
        if line.contains("| iex") {
            break;
        }
    }
    assert!(
        leg_lines.last().is_some_and(|l| l.contains("| iex")),
        "leg extraction must end at the iex line: {leg_lines:?}"
    );

    let marker = root.join("windows-leg.marker")?;
    let run_leg = |tag: &str, url: &str, timeout: &str| -> Result<()> {
        let mut script = String::new();
        for line in &leg_lines {
            if line.starts_with("$stubUrl = '") {
                script.push_str(&format!("$stubUrl = '{url}'\n"));
            } else {
                script.push_str(line);
                script.push('\n');
            }
        }
        let script_path = root.join(&format!("win-leg-{tag}.ps1"))?;
        resolver.write_file(&script_path, script.as_bytes())?;
        let run_script = indoc::indoc! {r#"
            INHERIT_ENV [INSTALL_DOWNLOAD_TIMEOUT]
            WORKSPACE SYSTEM
            RUN ["pwsh", "-NoProfile", "-NonInteractive", "-File", "__LEG__"]
        "#}
        .replace("__LEG__", &escape_dsl_string(&script_path.display()));
        parse_and_run(
            &root,
            &run_script,
            &[("INSTALL_DOWNLOAD_TIMEOUT", timeout.to_string())],
        )
    };

    // Complete stub executes.
    {
        let body = format!(
            "[IO.File]::WriteAllText('{}', 'ran')\n",
            ps_raw_path(&marker)
        );
        let mut files = HashMap::new();
        files.insert("install.ps1".to_string(), body.into_bytes());
        let record = serve_loopback(LoopbackMode::Record(Arc::new(files)));
        run_leg("ok", &format!("{}/install.ps1", record.addr), "5")
            .context("complete windows-leg stub must run")?;
        assert!(marker.exists(), "windows leg stub must have executed");
        resolver.remove_file(&marker)?;
    }

    // Stall: bounded failure.
    let stall = serve_loopback(LoopbackMode::Stall);
    let started = Instant::now();
    let outcome = run_leg("stall", &stall.addr, "2");
    assert!(outcome.is_err(), "stalled windows leg must fail bounded");
    assert!(
        started.elapsed() < Duration::from_secs(25),
        "windows leg stall must be bounded: {:?}",
        started.elapsed()
    );
    drop(stall);

    // Invalid timeouts fail before any request.
    for bad in ["0", "abc"] {
        let mut files = HashMap::new();
        files.insert("install.ps1".to_string(), b"exit 0\n".to_vec());
        let record = serve_loopback(LoopbackMode::Record(Arc::new(files)));
        let outcome = run_leg(
            &format!("bad-{bad}"),
            &format!("{}/install.ps1", record.addr),
            bad,
        );
        assert!(
            outcome.is_err(),
            "windows leg timeout {bad:?} must fail closed"
        );
        assert!(
            record.recorded_paths().is_empty(),
            "windows leg timeout {bad:?} must fail before any request"
        );
        drop(record);
    }
    Ok(())
}
