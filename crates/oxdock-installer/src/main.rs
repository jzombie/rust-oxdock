use anyhow::{Context, Result, bail};
use oxdock_installer::{InstallerConfig, Variant, write_assets, write_install_instructions};

const USAGE: &str = "usage: oxdock-installer --product SLUG \
    [--variant generic|oxdock] --latest-base URL --tag-base URL \
    [--pinned-version VERSION] [--cargo-package PKG --cargo-version VERSION] \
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
    --cargo-package PKG and --cargo-version VERSION (both or\n\
    neither) the instructions gain a Cargo block pinned to that\n\
    exact version: pass them only for a publishable package,\n\
    together with --instructions-out-dir.\n\
    \n\
    usage: oxdock-installer --product SLUG [--variant generic|oxdock] \\\n\
    \x20 --latest-base URL --tag-base URL [--pinned-version VERSION] \\\n\
    \x20 [--cargo-package PKG --cargo-version VERSION] \\\n\
    \x20 --out-dir DIR [--instructions-out-dir DIR --targets TRIPLE,...]";

#[derive(Default)]
struct Options {
    product: Option<String>,
    variant: Option<String>,
    latest_base: Option<String>,
    tag_base: Option<String>,
    pinned_version: Option<String>,
    cargo_package: Option<String>,
    cargo_version: Option<String>,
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
            "--cargo-package" => &mut options.cargo_package,
            "--cargo-version" => &mut options.cargo_version,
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

/// Resolve the Cargo coordinates: both flags or neither, and
/// only beside `--instructions-out-dir` (no instructions are
/// rendered without it, so a Cargo pair there would be silently
/// discarded, the same fail-closed rule as `--targets`). The
/// release pipeline always passes the pair, using empty strings
/// for a package that is not publishable (validating an empty
/// pair into no Cargo block); any half-present or half-empty
/// pairing fails closed.
fn resolve_cargo_pair(options: &Options) -> Result<(Option<String>, Option<String>)> {
    match (&options.cargo_package, &options.cargo_version) {
        (None, None) => Ok((None, None)),
        (Some(package), Some(version)) if package.is_empty() && version.is_empty() => {
            Ok((None, None))
        }
        (Some(package), Some(version)) if !package.is_empty() && !version.is_empty() => {
            if options.instructions_out_dir.is_none() {
                bail!(
                    "--cargo-package and --cargo-version require --instructions-out-dir ({USAGE})"
                );
            }
            Ok((Some(package.clone()), Some(version.clone())))
        }
        _ => bail!(
            "--cargo-package and --cargo-version pass together (--cargo-package PKG --cargo-version VERSION, or neither) ({USAGE})"
        ),
    }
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
    let (cargo_package, cargo_version) = resolve_cargo_pair(&options)?;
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
        cargo_package,
        cargo_version,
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
    fn cargo_flags_pass_together_or_not_at_all() {
        let paired = Options {
            instructions_out_dir: Some("out".to_string()),
            cargo_package: Some("demo".to_string()),
            cargo_version: Some("1.2.3".to_string()),
            ..Options::default()
        };
        assert_eq!(
            resolve_cargo_pair(&paired).expect("paired cargo flags resolve"),
            (Some("demo".to_string()), Some("1.2.3".to_string()))
        );
        // The pipeline sentinel for a non-publishable package:
        // both flags present but empty resolves to no Cargo block.
        let sentinel = Options {
            cargo_package: Some(String::new()),
            cargo_version: Some(String::new()),
            ..Options::default()
        };
        assert_eq!(
            resolve_cargo_pair(&sentinel).expect("empty pair resolves none"),
            (None, None)
        );
        assert_eq!(
            resolve_cargo_pair(&Options::default()).expect("no flags resolve none"),
            (None, None)
        );
        // A non-empty pair without --instructions-out-dir would
        // be silently discarded (no instructions render), so it
        // fails closed like a mispaired --targets.
        let orphan = Options {
            cargo_package: Some("demo".to_string()),
            cargo_version: Some("1.2.3".to_string()),
            ..Options::default()
        };
        let err =
            resolve_cargo_pair(&orphan).expect_err("cargo pair without instructions dir must fail");
        assert!(
            format!("{err:#}")
                .contains("--cargo-package and --cargo-version require --instructions-out-dir"),
            "{err:#}"
        );
        for half in [
            Options {
                cargo_package: Some("demo".to_string()),
                ..Options::default()
            },
            Options {
                cargo_version: Some("1.2.3".to_string()),
                ..Options::default()
            },
            Options {
                cargo_package: Some("demo".to_string()),
                cargo_version: Some(String::new()),
                ..Options::default()
            },
            Options {
                cargo_package: Some(String::new()),
                cargo_version: Some("1.2.3".to_string()),
                ..Options::default()
            },
        ] {
            let err = resolve_cargo_pair(&half).expect_err("half cargo pairing must fail");
            assert!(
                format!("{err:#}").contains("--cargo-package and --cargo-version pass together"),
                "{err:#}"
            );
        }
    }
}
