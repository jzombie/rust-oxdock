//! CLI: render installer assets for one config into one directory.
//!
//! `oxdock-installer --product SLUG --variant generic|oxdock
//! --latest-base URL --tag-base URL [--pinned-version VERSION]
//! --out-dir DIR` writes `install.sh` and `install.ps1` (plus
//! `install.oxfile` for the oxdock variant), overwriting
//! same-named files. No host is assumed: the two bases are the
//! configuration. The release pipeline calls this binary from
//! its pinned checkout on the first build leg; the dev flow calls
//! it to regenerate this repo's committed entry copies.

use anyhow::{Context, Result, bail};
use oxdock_installer::{InstallerConfig, Variant, write_assets};

const USAGE: &str = "usage: oxdock-installer --product SLUG \
    [--variant generic|oxdock] --latest-base URL --tag-base URL \
    [--pinned-version VERSION] --out-dir DIR";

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
    usage: oxdock-installer --product SLUG [--variant generic|oxdock] \\\n\
    \x20 --latest-base URL --tag-base URL [--pinned-version VERSION] --out-dir DIR";

#[derive(Default)]
struct Options {
    product: Option<String>,
    variant: Option<String>,
    latest_base: Option<String>,
    tag_base: Option<String>,
    pinned_version: Option<String>,
    out_dir: Option<String>,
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
            "--out-dir" => &mut options.out_dir,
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

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = parse_options(&args)?;
    if options.help {
        println!("{HELP}");
        return Ok(());
    }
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
    };
    cfg.validate()?;
    let root = oxdock_fs::GuardedPath::new_root_from_str(&out_dir).context("resolve --out-dir")?;
    for path in write_assets(&cfg, &root)? {
        println!("wrote {}", path.display());
    }
    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("{err:#}");
        std::process::exit(1);
    }
}
