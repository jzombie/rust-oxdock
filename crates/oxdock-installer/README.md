# oxdock-installer

Generates generic install.sh and install.ps1 scripts for any repository's releases from explicit download bases, plus OxDock's engine-coupled installer trio from the same bases.

> Part of the [OxDock](https://github.com/jzombie/rust-oxdock) workspace.

`oxdock-installer` generates generic `install.sh` and
`install.ps1` scripts for any repository's releases. Users run
one of them to install the newest release (or a pinned tag)
with a single command. Give the generator a product name and
the two download bases below, and it writes both scripts with
those values baked in. No host is assumed anywhere: the bases
are plain directory URLs, so any forge or mirror serves the
same shapes.

- Latest base: a directory that serves the newest release.
- Tag base: a directory holding one subdirectory per release
  tag, named by the tag.

Two variants cover the two kinds of product:

- `generic`: a standalone downloader for downstream products.
  It detects the host platform, downloads the matching
  `<product>-<target>.tar.gz` and `SHA256SUMS` from the latest
  base, verifies the checksum, and places every binary in the
  tarball into `INSTALL_DIR` or the default install directory.
  Taking the script from a release tag takes the same
  assets from `<tag base>/<tag>` instead: each release's
  script installs its own baked release, and the
  environment `VERSION` is never read. A script fetched from
  the latest directory is the newest release's own copy, so
  a saved script installs the release it was fetched with
  rather than a future latest. The generic scripts cover musl
  Linux, macOS (ARM64, Intel, and Rosetta shells), and Windows
  MSVC targets. Generation fails for any other release
  target when either variant is selected.
  A latest base derived the usual way serves the newest
  non-prerelease release, matching `releases/latest/download`
  semantics on GitHub-like hosts.
- `oxdock`: OxDock's own installer trio, generated through the
  same bases. The shell and PowerShell stubs download the
  release, then run `install.oxfile` with the downloaded
  binary. The OxDock script handles placement, member
  selection, and piped scripts.

Generation fails before writing anything when a base, the
product, or the variant is invalid, or when a template token
survives substitution. A bad config never produces a partial
script set.

Downstream Rust repos maintain no installer copies at all.
Declare the variant in `[workspace.metadata.release]`:

`release_installer_variant = "generic"`

The shared release pipeline generates the scripts on its
first build leg and attaches them to the release like any
other asset. Nothing else is needed in the downstream repo.
The product defaults to the first `release_bins` entry. The
bases default to the two directories under the
`[workspace.package] repository` URL. For example, a repository
at `https://github.com/owner/repo` yields a latest base of
`https://github.com/owner/repo/releases/latest/download` and a
tag base of `https://github.com/owner/repo/releases/download`.
The same derivation applies to any host the repository URL
names. Declare `release_installer_latest_base` and
`release_installer_tag_base` for any other host or mirror
layout, and `release_installer_product` for a product other
than the first release bin. The scripts ride the release
bundle, so users install with one line against the latest
base: `curl -fsSL <latest-base>/install.sh | bash` on Unix,
or `powershell -c "(irm <latest-base>/install.ps1) | iex"`
on Windows (the wrapped form runs unchanged from Command Prompt, Bash, and PowerShell).
The copy-paste stub fetch is interactive (Ctrl+C stops a
stalled download); the asset downloads inside the scripts
honor `INSTALL_DOWNLOAD_TIMEOUT` (seconds, default 60), and
the setup action validates and bounds its own fetch. On Windows
PowerShell 5.1 without TLS 1.2 enabled, put a
`[Net.ServicePointManager]::SecurityProtocol` assignment
adding `Tls12` (`-bor`) inside the `-c` payload, before the
`irm` call. See the script headers for the exact lines. The
generator also emits `INSTALL.md` beside the
scripts from the same command formatting, gated to the
target triples it is handed: Unix and Windows commands ride
in separate blocks only for built platforms, and an
unselectable triple fails generation. It also emits
`installers.json` beside the scripts: absolute `url` and
`latest_url` links per installer plus the exact per-product
install commands, so a website or another app can link the
scripts directly without sending readers to the release page
first. In a release that
publishes to crates.io, each publishable binary package also
gets an exact-version `cargo install --locked <pkg>@<version>` line
(pass --cargo-installs PKG@VERSION,... with --instructions-out-dir or --print-instructions, or populate cargo_installs on InstallerConfig); other
packages get none. The release pipeline
prints that section at resolve to compose the release notes above the changelog body (the
resolve job summary previews the final notes), ships the file beside the scripts from the first build leg, verifies
the shipped file matches the preview at staging, and the release sweep
attaches it like any other asset, so downloaders get the
exact install lines as a shipped file and in the release
body.

The generator binary also runs stand-alone for repos outside
the pipeline, and as a library for custom generators:

```sh
cargo run -p oxdock-installer -- --product demo --variant generic --latest-base https://example.com/demo/releases/latest/download --tag-base https://example.com/demo/releases/download --out-dir .
```

Point `--out-dir` at any directory to write the scripts there,
for committed entry copies or other pipelines. Run with
`--help` for the full flag list. In Rust, build an
`InstallerConfig` with the same values and call
`write_assets`, or call `render_sh` and `render_ps1` to get
the script text directly:

```rust
use oxdock_installer::{InstallerConfig, Variant};

let cfg = InstallerConfig {
    latest_base: "https://example.com/demo/releases/latest/download".to_string(),
    tag_base: "https://example.com/demo/releases/download".to_string(),
    product: "demo".to_string(),
    variant: Variant::Generic,
    pinned_version: None,
    cargo_installs: Vec::new(),
    bins: Vec::new(),
};
let sh = cfg.render_sh().expect("generic config renders");
assert!(sh.contains("PRODUCT=\"${OXDOCK_PRODUCT:-demo}\""));
assert!(sh.contains("https://example.com/demo/releases/latest/download"));
```

Generate the plain downstream pair for a demo product.

```oxdock
IMPORT [STD]

INHERIT_ENV [CARGO_MANIFEST_DIR]

# Locate the workspace manifest from the crate layout.
LET $manifest_dir: STRING = TEXT_REPLACE("{{ env:CARGO_MANIFEST_DIR }}", "\\", "/")
LET $root: STRING = TEXT_TRIM_SUFFIX($manifest_dir, "/crates/oxdock-logic-tests")

# Generate the generic installers into out.
RUN ["cargo", "run", "--quiet", "--locked", "--manifest-path", "{{ $root }}/Cargo.toml", "-p", "oxdock-installer", "--", "--product", "demo", "--variant", "generic", "--latest-base", "https://example.com/demo/releases/latest/download", "--tag-base", "https://example.com/demo/releases/download", "--out-dir", "out"]

# The Unix script carries the baked base and product.
LET $sh: STRING = READ out/install.sh
ASSERT_CONTAINS $sh "RELEASE_BASE='https://example.com/demo/releases/latest/download'"
ASSERT_CONTAINS $sh "PRODUCT=\"${OXDOCK_PRODUCT:-demo}\""

# The generic variant ships no OxDock logic file.
LET $kind: STRING = PATH_TYPE("out/install.oxfile")
ASSERT_EQ $kind "absent"
```

## License

`oxdock-installer` is distributed under the terms of the [Apache License (Version 2.0)](https://github.com/jzombie/rust-oxdock/blob/main/LICENSE).
