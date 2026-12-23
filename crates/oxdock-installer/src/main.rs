use anyhow::{Context, Result, bail};
use oxdock_installer::{InstallerConfig, Variant, write_assets, write_install_instructions};

const USAGE: &str = "usage: oxdock-installer --product SLUG \
    [--variant generic|oxdock] --latest-base URL --tag-base URL \
    [--pinned-version VERSION] [--cargo-installs PKG@VERSION,...] \
    --out-dir DIR [--instructions-out-dir DIR --targets TRIPLE,...]";

const HELP: &str = "Generate generic install.sh and install.ps1 scripts for a repository's releases.\n\
    \n\
    Example (generic, any host or mirror):\n\
    \n\
    \x20 oxdock-installer --product demo --variant generic \\\n\
    \x20   --latest-base https://example.com/demo/releases/latest/download \\\n\
    \x20   --tag-base https://example.com/demo/releases/download \\\n\
    \x20   --out-dir .\n\
    \n\
    The latest base serves the newest release directly. Per-tag\n\
    releases live at <tag-base>/<tag>/. The oxdock variant renders\n\
    OxDock's installer trio instead. Both variants take\n\
    --pinned-version for the header pin example; without it the\n\
    generic example falls back to a placeholder version.\n\
    \n\
    With --instructions-out-dir DIR and --targets TRIPLE,... the run also\n\
    writes the Markdown install instructions\n\
    (INSTALL.md) into DIR, gated to the named\n\
    target triples. The release pipeline copies that file onto\n\
    the release notes and attaches it as a release asset. With\n\
    --cargo-installs PKG@VERSION,... (comma-joined pairs)\n\
    the instructions gain one exact-version\n\
    `cargo install <pkg>@<version>` line per package: pass\n\
    only publishable packages, together with\n\
    --instructions-out-dir.\n\
    \n\
    usage: oxdock-installer --product SLUG [--variant generic|oxdock] \\\n\
    \x20 --latest-base URL --tag-base URL [--pinned-version VERSION] \\\n\
    \x20 [--cargo-installs PKG@VERSION,...] \\\n\
    \x20 --out-dir DIR [--instructions-out-dir DIR --targets TRIPLE,...]";

#[derive(Default)]
struct Options {
    product: Option<String>,
    variant: Option<String>,
    latest_base: Option<String>,
    tag_base: Option<String>,
    pinned_version: Option<String>,
    cargo_installs: Option<String>,
    out_dir: Option<String>,
    instructions_out_dir: Option<String>,
    targets: Option<String>,
    help: bool,
}

fn parse_options(args: &[String]) -> Result<Options> {
    let mut options = Options::default();
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        let slot = match arg {
            "--help" | "-h" => {
                options.help = true;
                idx += 1;
                continue;
            }
            "--product" => &mut options.product,
            "--variant" => &mut options.variant,
            "--latest-base" => &mut options.latest_base,
            "--tag-base" => &mut options.tag_base,
            "--pinned-version" => &mut options.pinned_version,
            "--cargo-installs" => &mut options.cargo_installs,
            "--out-dir" => &mut options.out_dir,
            "--instructions-out-dir" => &mut options.instructions_out_dir,
            "--targets" => &mut options.targets,
            other => bail!("unknown argument '{other}' ({USAGE})"),
        };
        let value = args
            .get(idx + 1)
            .with_context(|| format!("{arg} needs a value ({USAGE})"))?;
        if slot.is_some() {
            bail!("duplicate {arg}: pass it once ({USAGE})");
        }
        *slot = Some(value.clone());
        idx += 2;
    }
    Ok(options)
}

fn required(value: Option<String>, flag: &str) -> Result<String> {
    value.with_context(|| format!("missing required {flag} ({USAGE})"))
}

/// Resolve the gated triple list: `--targets` is meaningless
/// without `--instructions-out-dir`, and an instructions dir
/// with no named triple would render empty instructions, so
/// both shapes fail closed instead of writing nothing.
fn resolve_triples(options: &Options) -> Result<Vec<String>> {
    match (&options.instructions_out_dir, &options.targets) {
        (Some(_), Some(targets)) => {
            let triples: Vec<String> = targets
                .split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect();
            if triples.is_empty() {
                bail!("--targets must name at least one target triple ({USAGE})");
            }
            Ok(triples)
        }
        (Some(_), None) => {
            bail!("missing required --targets with --instructions-out-dir ({USAGE})")
        }
        (None, Some(_)) => bail!("--targets requires --instructions-out-dir ({USAGE})"),
        (None, None) => Ok(Vec::new()),
    }
}

/// Resolve the Cargo installs: comma-joined `PKG@VERSION`
/// pairs under `--cargo-installs`, and only beside
/// `--instructions-out-dir` (no instructions are rendered
/// without it, so Cargo installs there would be silently
/// discarded, the same fail-closed rule as `--targets`). The
/// release pipeline always passes the flag, using an empty
/// string when no shipped package is publishable (resolving
/// to no Cargo block); any entry without a non-empty
/// `PKG@VERSION` pair fails closed.
fn resolve_cargo_installs(options: &Options) -> Result<Vec<(String, String)>> {
    let Some(raw) = &options.cargo_installs else {
        return Ok(Vec::new());
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    if options.instructions_out_dir.is_none() {
        bail!("--cargo-installs requires --instructions-out-dir ({USAGE})");
    }
    let mut installs = Vec::new();
    for entry in raw.split(',') {
        let entry = entry.trim();
        let Some((package, version)) = entry.split_once('@') else {
            bail!(
                "invalid --cargo-installs entry '{entry}' (want PKG@VERSION pairs, comma-joined: --cargo-installs PKG@VERSION,...) ({USAGE})"
            );
        };
        let package = package.trim();
        let version = version.trim();
        if package.is_empty() || version.is_empty() || version.contains('@') {
            bail!(
                "invalid --cargo-installs entry '{entry}' (want PKG@VERSION pairs, comma-joined: --cargo-installs PKG@VERSION,...) ({USAGE})"
            );
        }
        installs.push((package.to_string(), version.to_string()));
    }
    Ok(installs)
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = parse_options(&args)?;
    if options.help {
        println!("{HELP}");
        return Ok(());
    }
    // Resolve the gated triples while options is still whole:
    // the flag pairing fails closed before anything writes.
    let triples = resolve_triples(&options)?;
    let cargo_installs = resolve_cargo_installs(&options)?;
    let product = required(options.product, "--product")?;
    let latest_base = required(options.latest_base, "--latest-base")?;
    let tag_base = required(options.tag_base, "--tag-base")?;
    let out_dir = required(options.out_dir, "--out-dir")?;
    let variant = match options.variant {
        Some(value) => Variant::parse(&value).with_context(|| format!("--variant ({USAGE})"))?,
        None => Variant::Generic,
    };
    let cfg = InstallerConfig {
        latest_base,
        tag_base,
        product,
        variant,
        pinned_version: options.pinned_version,
        cargo_installs,
    };
    cfg.validate()?;
    // Validate the instructions gate before anything writes,
    // so an unsupported target never leaves a partial script set.
    if options.instructions_out_dir.is_some() {
        let refs: Vec<&str> = triples.iter().map(String::as_str).collect();
        cfg.render_install_instructions(&refs)?;
    }
    let root = oxdock_fs::GuardedPath::new_root_from_str(&out_dir).context("resolve --out-dir")?;
    for path in write_assets(&cfg, &root)? {
        println!("wrote {}", path.display());
    }
    if let Some(instructions_dir) = &options.instructions_out_dir {
        let instructions_root = oxdock_fs::GuardedPath::new_root_from_str(instructions_dir)
            .context("resolve --instructions-out-dir")?;
        let refs: Vec<&str> = triples.iter().map(String::as_str).collect();
        let written = write_install_instructions(&cfg, &refs, &instructions_root)?;
        println!("wrote {}", written.display());
    }
    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("{err:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_flags_parse_with_targets() {
        let args: Vec<String> = [
            "--product",
            "demo",
            "--latest-base",
            "https://example.com/demo/releases/latest/download",
            "--tag-base",
            "https://example.com/demo/releases/download",
            "--out-dir",
            ".",
            "--instructions-out-dir",
            "out",
            "--targets",
            "x86_64-unknown-linux-musl,x86_64-pc-windows-msvc",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let options = parse_options(&args).expect("instructions flags parse");
        assert_eq!(options.instructions_out_dir.as_deref(), Some("out"));
        assert_eq!(
            options.targets.as_deref(),
            Some("x86_64-unknown-linux-musl,x86_64-pc-windows-msvc")
        );
    }

    #[test]
    fn targets_without_instructions_dir_fails_closed() {
        let options = Options {
            targets: Some("x86_64-unknown-linux-musl".to_string()),
            ..Options::default()
        };
        let err = resolve_triples(&options).expect_err("mispaired --targets must fail");
        assert!(
            format!("{err:#}").contains("--targets requires --instructions-out-dir"),
            "{err:#}"
        );
    }

    #[test]
    fn empty_targets_with_instructions_dir_fails_closed() {
        for targets in ["", " , ,"] {
            let options = Options {
                instructions_out_dir: Some("out".to_string()),
                targets: Some(targets.to_string()),
                ..Options::default()
            };
            let err = resolve_triples(&options).expect_err("empty --targets must fail");
            assert!(
                format!("{err:#}").contains("--targets must name at least one target triple"),
                "{targets:?}: {err:#}"
            );
        }
    }

    #[test]
    fn paired_flags_resolve_to_trimmed_triples() {
        let options = Options {
            instructions_out_dir: Some("out".to_string()),
            targets: Some("x86_64-unknown-linux-musl, x86_64-pc-windows-msvc".to_string()),
            ..Options::default()
        };
        assert_eq!(
            resolve_triples(&options).expect("paired flags resolve"),
            ["x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"]
        );
        assert_eq!(
            resolve_triples(&Options::default()).expect("no flags resolve empty"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn cargo_installs_resolve_as_pkg_at_version_pairs() {
        let paired = Options {
            instructions_out_dir: Some("out".to_string()),
            cargo_installs: Some("demo@1.2.3, demo-render@2.0.0".to_string()),
            ..Options::default()
        };
        assert_eq!(
            resolve_cargo_installs(&paired).expect("pkg@version pairs resolve"),
            vec![
                ("demo".to_string(), "1.2.3".to_string()),
                ("demo-render".to_string(), "2.0.0".to_string()),
            ]
        );
        // The pipeline sentinel when no shipped package is
        // publishable: the flag present but empty resolves to
        // no Cargo block.
        let sentinel = Options {
            cargo_installs: Some(String::new()),
            ..Options::default()
        };
        assert_eq!(
            resolve_cargo_installs(&sentinel).expect("empty flag resolves none"),
            Vec::<(String, String)>::new()
        );
        assert_eq!(
            resolve_cargo_installs(&Options::default()).expect("no flag resolves none"),
            Vec::<(String, String)>::new()
        );
        // Non-empty pairs without --instructions-out-dir would
        // be silently discarded (no instructions render), so
        // they fail closed like a mispaired --targets.
        let orphan = Options {
            cargo_installs: Some("demo@1.2.3".to_string()),
            ..Options::default()
        };
        let err =
            resolve_cargo_installs(&orphan).expect_err("cargo installs without dir must fail");
        assert!(
            format!("{err:#}").contains("--cargo-installs requires --instructions-out-dir"),
            "{err:#}"
        );
        for raw in [
            "demo",
            "demo@",
            "@1.2.3",
            "demo@1.2.3,",
            "demo@1.2.3,,demo-render@2.0.0",
            "demo@1.2.3@extra",
        ] {
            let bad = Options {
                instructions_out_dir: Some("out".to_string()),
                cargo_installs: Some(raw.to_string()),
                ..Options::default()
            };
            let err = resolve_cargo_installs(&bad).expect_err("malformed cargo installs must fail");
            assert!(
                format!("{err:#}").contains("invalid --cargo-installs entry"),
                "{raw}: {err:#}"
            );
        }
        // Duplicate packages split across entries fail closed
        // at config validation, the single owner of that rule.
        let dup = resolve_cargo_installs(&Options {
            instructions_out_dir: Some("out".to_string()),
            cargo_installs: Some("demo@1.2.3,demo@2.0.0".to_string()),
            ..Options::default()
        })
        .expect("duplicate entries parse");
        assert_eq!(dup.len(), 2);
    }
}
