#![doc = include_str!("../README.md")]

use anyhow::{Context, Result, bail};
use oxdock_fs::{GuardedPath, PathResolver};

/// Template token replaced with the single baked release
/// base URL: the tag directory for a pinned generation, the
/// latest directory otherwise.
const TOKEN_RELEASE_BASE: &str = "__OXDOCK_RELEASE_BASE__";
/// Template token replaced with the baked version word: the
/// `v<version>` tag for a pinned generation, else `latest`.
const TOKEN_DEFAULT_VERSION: &str = "__OXDOCK_DEFAULT_VERSION__";
/// Template token replaced with the configured product slug.
const TOKEN_PRODUCT: &str = "__OXDOCK_PRODUCT__";
/// Template tokens replaced with the copy-paste installer
/// command lines (see the `cmd_*` functions below).
const TOKEN_CMD_SH_LATEST: &str = "__OXDOCK_CMD_SH_LATEST__";
const TOKEN_CMD_SH_PINNED: &str = "__OXDOCK_CMD_SH_PINNED__";
const TOKEN_CMD_PS_LATEST: &str = "__OXDOCK_CMD_PS_LATEST__";
const TOKEN_CMD_PS_PINNED: &str = "__OXDOCK_CMD_PS_PINNED__";
/// Every token shares this prefix: the leftover check is one scan
/// over the prefix, never a per-token restatement.
const TOKEN_PREFIX: &str = "__OXDOCK_";

/// The one Unix template: sections marked `#@section
/// always|engine|plain`, selected by the config's variant at
/// render time (see `assemble`).
const SH_TEMPLATE: &str = include_str!("../templates/install.sh.tmpl");
/// The one PowerShell template, sectioned the same way.
const PS1_TEMPLATE: &str = include_str!("../templates/install.ps1.tmpl");
/// The OxDock installer logic file: one shape only, emitted
/// by the engine-coupled variant.
const OXDOCK_OXFILE: &str = include_str!("../templates/oxdock.oxfile.tmpl");

/// Asset filenames, named once: renderers, writers, and callers
/// never restate them.
pub const INSTALL_SH: &str = "install.sh";
pub const INSTALL_PS1: &str = "install.ps1";
pub const INSTALL_OXFILE: &str = "install.oxfile";
/// Filename of the generated Markdown install instructions.
pub const INSTALL_MD: &str = "INSTALL.md";
/// Filename of the generated structured installer index:
/// absolute latest and pinned installer URLs for downstream
/// consumers (docs, sites, other tools) to link directly.
pub const INSTALLERS_JSON: &str = "installers.json";

/// Platforms the generated scripts can select, as `(triple,
/// instructions label)` rows: the single owner behind the
/// install instructions gating. Both variants select this same
/// set (PowerShell covers the Windows rows).
pub const SUPPORTED_PLATFORMS: [(&str, &str); 6] = [
    ("x86_64-unknown-linux-musl", "Linux (x86_64)"),
    ("aarch64-unknown-linux-musl", "Linux (ARM64)"),
    ("aarch64-apple-darwin", "macOS (ARM64)"),
    ("x86_64-apple-darwin", "macOS (Intel)"),
    ("x86_64-pc-windows-msvc", "Windows (x86_64)"),
    ("aarch64-pc-windows-msvc", "Windows (ARM64)"),
];

/// Which installer shape a config produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    /// Plain fetcher for downstream binary products, with no
    /// OxDock engine dependency.
    Generic,
    /// OxDock's engine-coupled trio: thin stubs that fetch and
    /// execute `install.oxfile` with the downloaded binary.
    Oxdock,
}

impl Variant {
    /// Every variant, in config-spelling order: the single list
    /// `parse` and its error message both read.
    pub const ALL: [Variant; 2] = [Variant::Generic, Variant::Oxdock];

    /// Parse the config spelling (`generic` or `oxdock`).
    pub fn parse(value: &str) -> Result<Self> {
        match Self::ALL.iter().copied().find(|v| v.as_str() == value) {
            Some(variant) => Ok(variant),
            None => bail!(
                "invalid installer variant '{value}' (want {})",
                Self::ALL
                    .iter()
                    .map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(" or ")
            ),
        }
    }

    /// The config spelling, for CLI and pipeline output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Oxdock => "oxdock",
        }
    }
}

/// One installer generation request: what ships to users.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallerConfig {
    /// Latest-release base URL: a directory serving the newest
    /// release's assets directly, on any host or mirror.
    pub latest_base: String,
    /// Tag base URL: per-tag asset directories live under it as
    /// `<tag_base>/<tag>/`, on the same terms.
    pub tag_base: String,
    /// Release product: the `<product>-<target>.tar.gz` stem.
    pub product: String,
    /// Which template family renders.
    pub variant: Variant,
    /// Bare version of the release being generated, when the
    /// generation targets one (for example `0.54.0-alpha`).
    /// Pinned generation bakes that release into the scripts
    /// and shows its pin commands; absent bakes the latest base
    /// and the placeholder header example `1.2.3`.
    pub pinned_version: Option<String>,
    /// Publishable Cargo installs for the instructions block:
    /// `(package, exact version)` pairs, one per shipped
    /// binary package. Empty renders no Cargo block.
    pub cargo_installs: Vec<(String, String)>,
    /// Release products shipped as separate tarballs, in
    /// order, each selected via `OXDOCK_PRODUCT`. Empty
    /// names only the product.
    pub bins: Vec<String>,
}

fn is_owner_slug(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .enumerate()
            .all(|(idx, ch)| ch.is_ascii_alphanumeric() || (idx > 0 && (ch == '-' || ch == '_')))
}

fn is_product_slug(value: &str) -> bool {
    is_owner_slug(value)
}

/// Cargo package name shape: a leading ASCII letter, then
/// letters, digits, `-`, or `_`.
fn is_cargo_package_name(value: &str) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(|ch| ch.is_ascii_alphabetic())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

/// Whether a version carries a leading `v` before a digit
/// (`v1.2.3`), the spelling bare versions must not use.
fn has_leading_v(value: &str) -> bool {
    value.len() > 1
        && value.starts_with('v')
        && value[1..]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_digit())
}

/// A base URL on any host or mirror, locked to one grammar:
/// `http(s)://host[:port][/segment...]` where host characters
/// are `[A-Za-z0-9.-]` and segment characters are
/// `[A-Za-z0-9._~:@+%=-]`. Everything with shell meaning is
/// excluded (`"`, `'`, `$`, backtick, `\`, `;`, `&`, `(`, `)`,
/// `|`, `?`, `#`, whitespace, template markers), because the
/// bases land inside quoted literals in generated scripts and
/// inside URLs the scripts concatenate. The DSL twin
/// (`ASSERT_INSTALLER_BASE`) enforces the identical grammar.
fn is_base_url(value: &str) -> bool {
    let rest = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"));
    let Some(rest) = rest else {
        return false;
    };
    if value.contains("{{") || value.contains("__OXDOCK_") {
        return false;
    }
    let (authority, path) = match rest.split_once('/') {
        Some((authority, tail)) => (authority, Some(tail)),
        None => (rest, None),
    };
    let host = match authority.split_once(':') {
        Some((host, port)) => {
            if port.is_empty() || !port.chars().all(|ch| ch.is_ascii_digit()) {
                return false;
            }
            host
        }
        None => authority,
    };
    if host.is_empty()
        || !host
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '.' || ch == '-')
    {
        return false;
    }
    match path {
        None => true,
        Some(tail) => tail.split('/').all(|segment| {
            segment.chars().all(|ch| {
                ch.is_ascii_alphanumeric()
                    || matches!(ch, '.' | '_' | '~' | ':' | '@' | '+' | '%' | '=' | '-')
            })
        }),
    }
}

fn is_version_example(value: &str) -> bool {
    !value.is_empty()
        && value.chars().enumerate().all(|(idx, ch)| {
            ch.is_ascii_alphanumeric()
                || (idx > 0 && (ch == '-' || ch == '_' || ch == '.' || ch == '+'))
        })
}

/// Structured form of `installers.json`: field order is
/// the emitted JSON order.
#[derive(serde::Serialize)]
struct InstallersIndex {
    schema: u32,
    product: String,
    variant: &'static str,
    version: Option<String>,
    tag: Option<String>,
    generator: GeneratorInfo,
    products: Vec<String>,
    installers: Vec<InstallerLink>,
    commands: Vec<InstallerCommand>,
    instructions: &'static str,
    checksums: &'static str,
}

#[derive(serde::Serialize)]
struct GeneratorInfo {
    name: &'static str,
    version: &'static str,
}

#[derive(serde::Serialize)]
struct InstallerLink {
    file: &'static str,
    platforms: Vec<&'static str>,
    url: String,
    latest_url: String,
}

/// Per-product command entries split by platform family,
/// so consumers never guess which platforms a command serves.
#[derive(serde::Serialize)]
#[serde(untagged)]
enum InstallerCommand {
    Unix {
        product: String,
        family: &'static str,
        platforms: Vec<&'static str>,
        shell: String,
        latest_shell: String,
    },
    Windows {
        product: String,
        family: &'static str,
        platforms: Vec<&'static str>,
        powershell: String,
        latest_powershell: String,
    },
}

impl InstallerConfig {
    /// Validate every field, naming the expected shape on failure.
    /// Rendering calls this first, so a bad config can never
    /// produce a partial asset set.
    pub fn validate(&self) -> Result<()> {
        if !is_base_url(&self.latest_base) {
            bail!(
                "invalid installer latest base '{}' (want an http(s) directory URL serving the newest release's assets, like 'https://example.com/demo/releases/latest/download')",
                self.latest_base
            );
        }
        if !is_base_url(&self.tag_base) {
            bail!(
                "invalid installer tag base '{}' (want an http(s) directory URL holding per-tag asset directories, like 'https://example.com/demo/releases/download')",
                self.tag_base
            );
        }
        if !is_product_slug(&self.product) {
            bail!(
                "invalid installer product '{}' (want a leading letter or digit, then letters, digits, '_' or '-'; no dots)",
                self.product
            );
        }
        if self.variant == Variant::Oxdock && self.product != "oxdock" {
            bail!(
                "the oxdock installer variant only ships product 'oxdock' (got '{}'): use the generic variant for other products",
                self.product
            );
        }
        if let Some(version) = &self.pinned_version
            && (!is_version_example(version) || has_leading_v(version))
        {
            bail!(
                "invalid pinned version '{version}' (want a bare version like '0.54.0-alpha', without a leading v)"
            );
        }
        let mut seen_packages: Vec<&str> = Vec::new();
        for (package, version) in &self.cargo_installs {
            if !is_cargo_package_name(package) {
                bail!(
                    "invalid cargo package '{package}' (want a leading letter, then letters, digits, '-' or '_')"
                );
            }
            if !is_version_example(version) || has_leading_v(version) {
                bail!(
                    "invalid cargo version '{version}' (want the exact bare publishable version like '0.54.0-alpha', without a leading v)"
                );
            }
            if seen_packages.contains(&package.as_str()) {
                bail!("duplicate cargo package '{package}' in cargo_installs");
            }
            seen_packages.push(package.as_str());
        }
        self.ordered_bins()?;
        Ok(())
    }

    /// Shipped binaries in display order: the main product
    /// first, then the remaining `bins` in declared order.
    /// The single owner of `bins` validation and ordering:
    /// every renderer reads its product list through here.
    /// Empty `bins` ships the product alone. Non-empty `bins`
    /// must hold slug-shaped entries, no duplicates, and the
    /// product itself. Anything else fails closed.
    fn ordered_bins(&self) -> Result<Vec<&str>> {
        if self.bins.is_empty() {
            if self.product.is_empty() {
                bail!("installer product is empty: name the product or list its binaries in bins");
            }
            if !is_product_slug(&self.product) {
                bail!(
                    "invalid installer product '{}' (want a leading letter or digit, then letters, digits, '_' or '-'; no dots)",
                    self.product
                );
            }
            return Ok(vec![self.product.as_str()]);
        }
        let mut seen: Vec<&str> = Vec::new();
        for bin in &self.bins {
            if !is_product_slug(bin) {
                bail!(
                    "invalid installed binary '{bin}' in bins (want a leading letter or digit, then letters, digits, '_' or '-')"
                );
            }
            if seen.contains(&bin.as_str()) {
                bail!("duplicate installed binary '{bin}' in bins");
            }
            seen.push(bin.as_str());
        }
        if !self.bins.iter().any(|bin| bin == &self.product) {
            bail!(
                "installer product '{}' is not one of the installed binaries in bins",
                self.product
            );
        }
        let mut ordered = vec![self.product.as_str()];
        ordered.extend(
            self.bins
                .iter()
                .map(String::as_str)
                .filter(|bin| *bin != self.product),
        );
        Ok(ordered)
    }

    /// The Unix installer script for this config.
    pub fn render_sh(&self) -> Result<String> {
        self.validate()?;
        let built = assemble(SH_TEMPLATE, self.variant)?;
        substitute(&built, self)
    }

    /// The PowerShell installer script for this config.
    pub fn render_ps1(&self) -> Result<String> {
        self.validate()?;
        let built = assemble(PS1_TEMPLATE, self.variant)?;
        substitute(&built, self)
    }

    /// The OxDock installer logic file, or `None` for the generic
    /// variant, which places binaries with no engine at all.
    pub fn render_oxfile(&self) -> Result<Option<String>> {
        self.validate()?;
        match self.variant {
            Variant::Generic => Ok(None),
            Variant::Oxdock => Ok(Some(substitute(OXDOCK_OXFILE, self)?)),
        }
    }

    /// Every asset this config produces, rendered before anything
    /// writes: `(filename, contents, executable)` triples in
    /// stable order. `install.sh` is the only executable asset.
    pub fn assets(&self) -> Result<Vec<(&'static str, String, bool)>> {
        let sh = self.render_sh()?;
        let ps1 = self.render_ps1()?;
        let mut assets = vec![(INSTALL_SH, sh, true), (INSTALL_PS1, ps1, false)];
        if let Some(oxfile) = self.render_oxfile()? {
            assets.push((INSTALL_OXFILE, oxfile, false));
        }
        Ok(assets)
    }

    /// Render `INSTALL.md` for `triples`.
    /// Uses pinned commands when `pinned_version` is set, latest otherwise; one labelled block per product in `bins`, main product first. At three or more products the non-main blocks collapse into an "Also available" dropdown per platform.
    /// Returns `""` for empty `triples`; errors on unsupported triples.
    pub fn render_install_instructions(&self, triples: &[&str]) -> Result<String> {
        let selection = self.platform_selection(triples)?;
        if selection.labels.is_empty() {
            return Ok(String::new());
        }
        let installed = self.ordered_bins()?;
        let heading = install_heading(
            self.product.as_str(),
            &installed[1..],
            self.pinned_version.as_deref(),
        );
        let mut out = format!(
            "{heading}\nSupported platforms: {}.\n",
            join_english(&selection.labels)
        );
        let pinned = self.pinned_version.is_some();
        if selection.has_unix {
            let entries: Vec<(&str, String)> = installed
                .iter()
                .map(|product| {
                    let command = if pinned {
                        cmd_sh_pinned_for(self, product)
                    } else {
                        cmd_sh_latest_for(self, product)
                    };
                    (*product, command)
                })
                .collect();
            push_platform_commands(&mut out, &join_english(&selection.unix_families), &entries);
        }
        if selection.has_windows {
            let entries: Vec<(&str, String)> = installed
                .iter()
                .map(|product| {
                    let command = if pinned {
                        cmd_ps_pinned_for(self, product)
                    } else {
                        cmd_ps_latest_for(self, product)
                    };
                    (*product, command)
                })
                .collect();
            push_platform_commands(&mut out, "Windows", &entries);
        }
        if !self.cargo_installs.is_empty() {
            out.push_str(&format!(
                "\n### Cargo\n\n```sh\n{}\n```\n",
                cmd_cargo_installs(self)
            ));
        }
        Ok(out)
    }

    /// Render `installers.json`: absolute installer links
    /// plus the exact per-product install commands (the
    /// same `cmd_*_for` lines the instructions carry),
    /// each naming its platform family and triples, for
    /// downstream consumers to link and copy directly.
    pub fn render_installers_json(&self, triples: &[&str]) -> Result<String> {
        let selection = self.platform_selection(triples)?;
        let variant = match self.variant {
            Variant::Generic => "generic",
            Variant::Oxdock => "oxdock",
        };
        let installed: Vec<String> = self
            .ordered_bins()?
            .iter()
            .map(|product| product.to_string())
            .collect();
        let base = release_base(self);
        let latest_base = self.latest_base.trim_end_matches('/');
        let selected: Vec<&'static str> = SUPPORTED_PLATFORMS
            .iter()
            .filter(|(known, _)| triples.contains(known))
            .map(|(known, _)| *known)
            .collect();
        let unix_platforms: Vec<&'static str> = selected
            .iter()
            .copied()
            .filter(|triple| !is_windows_triple(triple))
            .collect();
        let windows_platforms: Vec<&'static str> = selected
            .iter()
            .copied()
            .filter(|triple| is_windows_triple(triple))
            .collect();
        let mut files: Vec<(&str, Vec<&'static str>)> = Vec::new();
        if selection.has_unix {
            files.push((INSTALL_SH, unix_platforms.clone()));
        }
        if selection.has_windows {
            files.push((INSTALL_PS1, windows_platforms.clone()));
        }
        if self.variant == Variant::Oxdock && !selected.is_empty() {
            files.push((INSTALL_OXFILE, selected.clone()));
        }
        let installers = files
            .iter()
            .map(|(file, platforms)| InstallerLink {
                file,
                platforms: platforms.clone(),
                url: format!("{base}/{file}"),
                latest_url: format!("{latest_base}/{file}"),
            })
            .collect();
        let pinned = self.pinned_version.is_some();
        let mut commands: Vec<InstallerCommand> = Vec::new();
        for product in &installed {
            if selection.has_unix {
                let shell = if pinned {
                    cmd_sh_pinned_for(self, product)
                } else {
                    cmd_sh_latest_for(self, product)
                };
                commands.push(InstallerCommand::Unix {
                    product: product.clone(),
                    family: "unix",
                    platforms: unix_platforms.clone(),
                    shell,
                    latest_shell: cmd_sh_latest_for(self, product),
                });
            }
            if selection.has_windows {
                let powershell = if pinned {
                    cmd_ps_pinned_for(self, product)
                } else {
                    cmd_ps_latest_for(self, product)
                };
                commands.push(InstallerCommand::Windows {
                    product: product.clone(),
                    family: "windows",
                    platforms: windows_platforms.clone(),
                    powershell,
                    latest_powershell: cmd_ps_latest_for(self, product),
                });
            }
        }
        let index = InstallersIndex {
            schema: 1,
            product: self.product.clone(),
            variant,
            version: self.pinned_version.clone(),
            tag: self
                .pinned_version
                .as_ref()
                .map(|version| format!("v{version}")),
            generator: GeneratorInfo {
                name: "OxDock",
                version: env!("CARGO_PKG_VERSION"),
            },
            products: installed,
            installers,
            commands,
            instructions: INSTALL_MD,
            checksums: "SHA256SUMS",
        };
        let mut rendered =
            serde_json::to_string_pretty(&index).context("serialize installers.json")?;
        rendered.push('\n');
        Ok(rendered)
    }

    /// The one platform gate behind the install instructions:
    /// every triple must be selectable, labels dedupe in
    /// first-seen order, the non-Windows families dedupe the
    /// same way for their subheading, and the Unix/Windows
    /// flags record which command families the selection
    /// carries.
    fn platform_selection(&self, triples: &[&str]) -> Result<PlatformSelection> {
        self.validate()?;
        let mut labels: Vec<&'static str> = Vec::new();
        let mut unix_families: Vec<&'static str> = Vec::new();
        let mut has_unix = false;
        let mut has_windows = false;
        for triple in triples {
            let label = platform_label(triple).with_context(|| {
                format!(
                    "release target '{triple}' has no installer mapping (supported: {}): \
                     align github.targets with the installer or drop github.installer_variant",
                    SUPPORTED_PLATFORMS
                        .iter()
                        .map(|(known, _)| *known)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;
            if !labels.contains(&label) {
                labels.push(label);
            }
            if is_windows_triple(triple) {
                has_windows = true;
            } else {
                has_unix = true;
                // Labels are `Family (arch)`; the family half
                // names the variant subheading without the
                // per-arch detail the platforms sentence carries.
                let family = label.split(" (").next().unwrap_or(label);
                if !unix_families.contains(&family) {
                    unix_families.push(family);
                }
            }
        }
        Ok(PlatformSelection {
            labels,
            unix_families,
            has_unix,
            has_windows,
        })
    }
}

/// One gated platform selection (see
/// `InstallerConfig::platform_selection`).
struct PlatformSelection {
    labels: Vec<&'static str>,
    unix_families: Vec<&'static str>,
    has_unix: bool,
    has_windows: bool,
}

/// Other products past the main one at which secondary blocks
/// collapse behind a count: one other still names itself.
const COLLAPSED_OTHERS_MIN: usize = 2;

/// Append one platform section: a `###` heading, then one
/// labelled fenced block per product when several ship. The
/// first (main) product stays visible; at
/// [`COLLAPSED_OTHERS_MIN`] or more others the rest collapse
/// into an "Also available" dropdown.
fn push_platform_commands(out: &mut String, heading: &str, entries: &[(&str, String)]) {
    let Some(((main_product, main_command), others)) = entries.split_first() else {
        return;
    };
    out.push_str(&format!("\n### {heading}\n"));
    push_command_block(out, main_product, main_command, !others.is_empty());
    let collapse = others.len() >= COLLAPSED_OTHERS_MIN;
    if collapse {
        out.push_str(&format!(
            "\n<details>\n<summary>Also available ({})</summary>\n",
            others.len()
        ));
    }
    for (product, command) in others {
        push_command_block(out, product, command, true);
    }
    if collapse {
        out.push_str("\n</details>\n");
    }
}

/// One product's labelled fenced command block. Unlabelled
/// when it is the only product shipping.
fn push_command_block(out: &mut String, product: &str, command: &str, labelled: bool) {
    if labelled {
        out.push_str(&format!("\n`{product}`:\n"));
    }
    out.push_str(&format!("\n```sh\n{command}\n```\n"));
}

/// The `## Install` heading: the main product and its version,
/// with the other products named in a parenthetical as
/// independently available, never as accompaniments the main
/// install needs. One other names itself; at
/// [`COLLAPSED_OTHERS_MIN`] or more others the count stands in.
fn install_heading(main: &str, others: &[&str], pinned_version: Option<&str>) -> String {
    let version = match pinned_version {
        Some(version) => format!(" v{version}"),
        None => String::new(),
    };
    let parenthetical = if others.is_empty() {
        String::new()
    } else if others.len() < COLLAPSED_OTHERS_MIN {
        format!(" (`{}` also available)", others[0])
    } else {
        format!(" ({} other binaries also available)", others.len())
    };
    format!("## Install `{main}`{version}{parenthetical}\n")
}

/// Join items as an English list ("A", "A and B", "A, B, and C").
fn join_english(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [only] => (*only).to_string(),
        [first, second] => format!("{first} and {second}"),
        many => format!(
            "{}, and {}",
            many[..many.len() - 1].join(", "),
            many[many.len() - 1]
        ),
    }
}

/// Label for a selectable triple, `None` outside
/// [`SUPPORTED_PLATFORMS`].
fn platform_label(triple: &str) -> Option<&'static str> {
    SUPPORTED_PLATFORMS
        .iter()
        .find(|(known, _)| *known == triple)
        .map(|(_, label)| *label)
}

/// Whether a triple targets Windows (the `.exe` rows the
/// PowerShell script serves).
fn is_windows_triple(triple: &str) -> bool {
    triple.contains("-windows-")
}

/// Marker opening a template section: followed by one
/// [`Section`] spelling.
const SECTION_OPEN: &str = "#@section ";
/// Marker closing the current template section.
const SECTION_CLOSE: &str = "#@end";

/// One `#@section` condition in the installer templates. The
/// spelling is owned here: `parse` maps template text to the
/// variant, `includes` decides emission, and the unknown-
/// condition error reads the same list, so no spelling is ever
/// restated at a call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    /// Emit for every variant.
    Always,
    /// Emit only for the engine-coupled variant.
    Engine,
    /// Emit only for the plain variant.
    Plain,
}

impl Section {
    /// Every condition, in template-spelling order.
    const ALL: [Section; 3] = [Section::Always, Section::Engine, Section::Plain];

    fn parse(spelling: &str, line: &str) -> Result<Self> {
        match Self::ALL
            .iter()
            .copied()
            .find(|section| section.spelling() == spelling)
        {
            Some(section) => Ok(section),
            None => bail!(
                "unknown section condition '{spelling}' in line '{line}' (want {})",
                Self::ALL
                    .iter()
                    .map(|section| section.spelling())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    fn spelling(self) -> &'static str {
        match self {
            Section::Always => "always",
            Section::Engine => "engine",
            Section::Plain => "plain",
        }
    }

    fn includes(self, variant: Variant) -> bool {
        match self {
            Section::Always => true,
            Section::Engine => variant == Variant::Oxdock,
            Section::Plain => variant == Variant::Generic,
        }
    }
}

/// Assemble one variant's script from a sectioned template:
/// `#@section always|engine|plain` opens a section, `#@end`
/// closes it. `always` lines and the variant's own lines
/// survive; the other variant's lines and every marker line
/// drop. Lines outside any section always survive. Malformed
/// markers (nested, unterminated, stray end, unknown
/// condition) fail closed: a template typo must never ship a
/// half-assembled script.
fn assemble(template: &str, variant: Variant) -> Result<String> {
    let mut out = String::new();
    let mut cond: Option<Section> = None;
    for line in template.lines() {
        if let Some(rest) = line.strip_prefix(SECTION_OPEN) {
            if cond.is_some() {
                bail!("nested section marker '{line}': template sections do not nest");
            }
            cond = Some(Section::parse(rest.trim(), line)?);
            continue;
        }
        if line == SECTION_CLOSE {
            if cond.is_none() {
                bail!("section end without a section: '{line}'");
            }
            cond = None;
            continue;
        }
        let emit = cond.is_none_or(|section| section.includes(variant));
        if emit {
            out.push_str(line);
            out.push('\n');
        }
    }
    if cond.is_some() {
        bail!("unterminated section at end of template: missing {SECTION_CLOSE}");
    }
    Ok(out)
}

/// Substitute the baked tokens, normalize line endings, then
/// fail closed on any leftover token: a template typo must
/// never ship a literal `__OXDOCK_...` marker to users. Line
/// endings normalize here, at the single rendering owner, so a
/// checkout with `core.autocrlf=true` can never ship CRLF
/// scripts (a CRLF shebang breaks Unix hosts).
/// The pinned version example: the configured bare version,
/// or the placeholder when none is configured.
fn version_example(cfg: &InstallerConfig) -> &str {
    cfg.pinned_version.as_deref().unwrap_or("1.2.3")
}

/// The baked version word: the generation's own tag, or
/// `latest` for unpinned generation. Cache key and display
/// only; no environment input reaches it.
fn baked_version(cfg: &InstallerConfig) -> String {
    match &cfg.pinned_version {
        Some(version) => format!("v{version}"),
        None => "latest".to_string(),
    }
}

/// The single baked release base: the pinned tag directory,
/// or the latest directory when unpinned.
fn release_base(cfg: &InstallerConfig) -> String {
    match &cfg.pinned_version {
        Some(version) => format!("{}/v{version}", cfg.tag_base.trim_end_matches('/')),
        None => cfg.latest_base.trim_end_matches('/').to_string(),
    }
}

/// The copy-paste command lines, spelled once here; template
/// headers carry them as tokens. The PowerShell payloads wear
/// outer double quotes and carry no `$`, backtick, or inner
/// `"`: the pinned form sets the environment variable in
/// argument mode (`Set-Item`) and passes the validated bare
/// URL. With nothing for Command Prompt, Bash, or PowerShell
/// to expand, interpolate, or strip while forwarding to the
/// native `powershell.exe`, the one line runs unchanged in all
/// three. Validation restricts bases and versions to the same
/// bareword-safe characters.
fn cmd_sh_latest(cfg: &InstallerConfig) -> String {
    format!(
        "curl -fsSL {}/install.sh | bash",
        cfg.latest_base.trim_end_matches('/')
    )
}

fn cmd_sh_pinned(cfg: &InstallerConfig) -> String {
    let version = version_example(cfg);
    format!(
        "curl -fsSL {}/v{version}/install.sh | bash",
        cfg.tag_base.trim_end_matches('/')
    )
}

fn cmd_ps_latest(cfg: &InstallerConfig) -> String {
    format!(
        "powershell -c \"(irm {}/install.ps1) | iex\"",
        cfg.latest_base.trim_end_matches('/')
    )
}

fn cmd_ps_pinned(cfg: &InstallerConfig) -> String {
    let version = version_example(cfg);
    format!(
        "powershell -c \"(irm {}/v{version}/install.ps1) | iex\"",
        cfg.tag_base.trim_end_matches('/')
    )
}

/// Per-product forms: each product ships its own tarball, so
/// a non-default product selects it via `OXDOCK_PRODUCT`.
fn cmd_sh_latest_for(cfg: &InstallerConfig, product: &str) -> String {
    if product == cfg.product {
        cmd_sh_latest(cfg)
    } else {
        format!(
            "(export OXDOCK_PRODUCT={product}; curl -fsSL {}/install.sh | bash)",
            cfg.latest_base.trim_end_matches('/')
        )
    }
}

fn cmd_sh_pinned_for(cfg: &InstallerConfig, product: &str) -> String {
    if product == cfg.product {
        cmd_sh_pinned(cfg)
    } else {
        let version = version_example(cfg);
        format!(
            "(export OXDOCK_PRODUCT={product}; curl -fsSL {}/v{version}/install.sh | bash)",
            cfg.tag_base.trim_end_matches('/')
        )
    }
}

fn cmd_ps_latest_for(cfg: &InstallerConfig, product: &str) -> String {
    if product == cfg.product {
        cmd_ps_latest(cfg)
    } else {
        format!(
            "powershell -c \"Set-Item Env:OXDOCK_PRODUCT {product}; (irm {}/install.ps1) | iex\"",
            cfg.latest_base.trim_end_matches('/')
        )
    }
}

fn cmd_ps_pinned_for(cfg: &InstallerConfig, product: &str) -> String {
    if product == cfg.product {
        cmd_ps_pinned(cfg)
    } else {
        let version = version_example(cfg);
        format!(
            "powershell -c \"Set-Item Env:OXDOCK_PRODUCT {product}; (irm {}/v{version}/install.ps1) | iex\"",
            cfg.tag_base.trim_end_matches('/')
        )
    }
}

/// Format exact-version `cargo install --locked` lines.
fn cmd_cargo_installs(cfg: &InstallerConfig) -> String {
    cfg.cargo_installs
        .iter()
        .map(|(package, version)| format!("cargo install --locked {package}@{version}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn substitute(template: &str, cfg: &InstallerConfig) -> Result<String> {
    let substituted = template
        .replace(TOKEN_CMD_SH_LATEST, &cmd_sh_latest(cfg))
        .replace(TOKEN_CMD_SH_PINNED, &cmd_sh_pinned(cfg))
        .replace(TOKEN_CMD_PS_LATEST, &cmd_ps_latest(cfg))
        .replace(TOKEN_CMD_PS_PINNED, &cmd_ps_pinned(cfg))
        .replace(TOKEN_RELEASE_BASE, &release_base(cfg))
        .replace(TOKEN_DEFAULT_VERSION, &baked_version(cfg))
        .replace(TOKEN_PRODUCT, &cfg.product);
    let rendered = line_ending::LineEnding::normalize(&substituted);
    if let Some(rest) = rendered.split(TOKEN_PREFIX).nth(1) {
        let token: String = rest
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
            .collect();
        bail!(
            "installer template carries an unsubstituted token '{TOKEN_PREFIX}{token}': generation fails closed instead of shipping it"
        );
    }
    Ok(rendered)
}

/// Write every asset for `cfg` into `out_dir`, creating it when
/// absent. Existing files with the asset names are overwritten:
/// regenerating committed entry copies is the dev flow. The
/// release pipeline runs its own collision check before calling
/// the CLI so a same-leg artifact is never clobbered there.
/// Returns the written paths in asset order.
pub fn write_assets(cfg: &InstallerConfig, out_dir: &GuardedPath) -> Result<Vec<GuardedPath>> {
    let assets = cfg.assets()?;
    let resolver = PathResolver::new_guarded(out_dir.clone(), out_dir.clone())
        .context("installer output resolver")?;
    resolver
        .create_dir_all(out_dir)
        .with_context(|| format!("create installer output dir {}", out_dir.display()))?;
    let mut written = Vec::new();
    for (name, contents, executable) in &assets {
        let path = out_dir
            .join(name)
            .with_context(|| format!("resolve installer asset {name}"))?;
        resolver
            .write_file(&path, contents.as_bytes())
            .with_context(|| format!("write installer asset {}", path.display()))?;
        if *executable {
            resolver
                .set_permissions_mode_unix(&path, oxdock_fs::EXECUTABLE_MODE)
                .with_context(|| format!("mark installer asset executable {}", path.display()))?;
        }
        written.push(path);
    }
    Ok(written)
}

/// Write a generated text asset into `out_dir`, creating it
/// when absent. Refuses to overwrite an existing file: the
/// name is generated beside the scripts, so a colliding
/// staged asset must fail the leg instead of being silently
/// replaced. Returns the path.
fn write_generated_text_file(
    name: &str,
    contents: &str,
    out_dir: &GuardedPath,
    what: &str,
) -> Result<GuardedPath> {
    let resolver = PathResolver::new_guarded(out_dir.clone(), out_dir.clone())
        .with_context(|| format!("installer {what} resolver"))?;
    resolver
        .create_dir_all(out_dir)
        .with_context(|| format!("create installer {what} dir {}", out_dir.display()))?;
    let path = out_dir
        .join(name)
        .with_context(|| format!("resolve installer {what} file {name}"))?;
    if path.exists() {
        bail!(
            "refusing to overwrite existing installer {what} {}: \
             remove the colliding staged file first",
            path.display()
        );
    }
    resolver
        .write_file(&path, contents.as_bytes())
        .with_context(|| format!("write installer {what} {}", path.display()))?;
    Ok(path)
}

/// Write [`INSTALL_MD`] for `cfg` into `out_dir`. Returns the path.
pub fn write_install_instructions(
    cfg: &InstallerConfig,
    triples: &[&str],
    out_dir: &GuardedPath,
) -> Result<GuardedPath> {
    let instructions = cfg.render_install_instructions(triples)?;
    write_generated_text_file(INSTALL_MD, &instructions, out_dir, "instructions")
}

/// Write [`INSTALLERS_JSON`] for `cfg` into `out_dir`. Returns the path.
pub fn write_installers_json(
    cfg: &InstallerConfig,
    triples: &[&str],
    out_dir: &GuardedPath,
) -> Result<GuardedPath> {
    let index = cfg.render_installers_json(triples)?;
    write_generated_text_file(INSTALLERS_JSON, &index, out_dir, "index")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generic() -> InstallerConfig {
        InstallerConfig {
            latest_base: "https://example.com/demo/releases/latest/download".to_string(),
            tag_base: "https://example.com/demo/releases/download".to_string(),
            product: "demo".to_string(),
            variant: Variant::Generic,
            pinned_version: None,
            cargo_installs: Vec::new(),
            bins: vec!["demo".to_string()],
        }
    }

    fn oxdock() -> InstallerConfig {
        InstallerConfig {
            latest_base: "https://github.com/jzombie/rust-oxdock/releases/latest/download"
                .to_string(),
            tag_base: "https://github.com/jzombie/rust-oxdock/releases/download".to_string(),
            product: "oxdock".to_string(),
            variant: Variant::Oxdock,
            pinned_version: Some("9.9.9-test".to_string()),
            cargo_installs: Vec::new(),
            bins: vec!["oxdock".to_string()],
        }
    }

    #[test]
    fn variant_spellings_round_trip_and_reject_others() {
        assert_eq!(
            Variant::parse("generic").expect("generic"),
            Variant::Generic
        );
        assert_eq!(Variant::parse("oxdock").expect("oxdock"), Variant::Oxdock);
        assert_eq!(Variant::Generic.as_str(), "generic");
        assert_eq!(Variant::Oxdock.as_str(), "oxdock");
        let err = Variant::parse("plain").expect_err("unknown variant");
        assert!(format!("{err:#}").contains("invalid installer variant 'plain'"));
    }

    #[test]
    fn invalid_base_shapes_fail_naming_the_fix() {
        // Every shell-meaningful character is rejected: bases land
        // in quoted literals and concatenated URLs in generated
        // scripts, so breakout and expansion shapes (quote, dollar,
        // backtick, backslash, separators, query, fragment) and
        // template markers must never validate.
        for base in [
            "",
            "example.com/releases",
            "ftp://example.com/releases",
            "https://",
            "https://exa mple.com/releases",
            "https://example.com/releases/{{ x }}",
            "https://example.com/releases/__OXDOCK_LATEST_BASE__",
            "https://example.com/re\"leases",
            "https://example.com/re'leases",
            "https://example.com/$(releases)",
            "https://example.com/`releases`",
            "https://example.com/re\\leases",
            "https://example.com/re;leases",
            "https://example.com/re&leases",
            "https://example.com/re(leases)",
            "https://example.com/re|leases",
            "https://example.com/releases?x=1",
            "https://example.com/releases#frag",
            "https://example.com:abc/releases",
            "https://exa_mple.com/releases",
        ] {
            let mut cfg = generic();
            cfg.latest_base = base.to_string();
            let err = cfg.validate().expect_err("bad latest base must fail");
            assert!(
                format!("{err:#}").contains("invalid installer latest base"),
                "{base}: {err:#}"
            );
            let mut cfg = generic();
            cfg.tag_base = base.to_string();
            let err = cfg.validate().expect_err("bad tag base must fail");
            assert!(
                format!("{err:#}").contains("invalid installer tag base"),
                "{base}: {err:#}"
            );
        }
    }

    #[test]
    fn valid_base_shapes_pass() {
        for base in [
            "https://example.com/releases/latest/download",
            "http://mirror.local:8080/releases/download/",
            "https://example.com/a.b_c~d:e@f+g%20h=i/releases",
            "https://example.com",
        ] {
            let mut cfg = generic();
            cfg.latest_base = base.to_string();
            cfg.validate()
                .unwrap_or_else(|err| panic!("{base} must validate: {err:#}"));
        }
    }

    #[test]
    fn assemble_keeps_always_and_variant_sections_only() {
        let template = "#@section engine\nengine-line\n#@end\n\
                        #@section always\nalways-line\n#@end\n\
                        #@section plain\nplain-line\n#@end\noutside\n";
        assert_eq!(
            assemble(template, Variant::Oxdock).expect("oxdock assembles"),
            "engine-line\nalways-line\noutside\n"
        );
        assert_eq!(
            assemble(template, Variant::Generic).expect("generic assembles"),
            "always-line\nplain-line\noutside\n"
        );
    }

    #[test]
    fn assemble_fails_closed_on_broken_markers() {
        for (template, want) in [
            (
                "#@section engine\n#@section plain\n#@end\n",
                "nested section marker",
            ),
            ("#@section engine\nline\n", "unterminated section"),
            ("#@end\n", "section end without a section"),
            (
                "#@section sideways\nline\n#@end\n",
                "unknown section condition 'sideways'",
            ),
        ] {
            let err = assemble(template, Variant::Generic).expect_err("broken markers fail");
            assert!(
                format!("{err:#}").contains(want),
                "{template:?}: {err:#} must name {want}"
            );
        }
    }

    #[test]
    fn substitute_normalizes_crlf_before_leftover_check() {
        // A CRLF checkout (core.autocrlf on Windows) must never
        // ship: substitution normalizes every line ending to LF.
        let rendered =
            substitute("head\r\n__OXDOCK_PRODUCT__\r\n", &generic()).expect("substitutes");
        assert_eq!(rendered, "head\ndemo\n");
        assert!(!rendered.contains('\r'));
    }

    #[test]
    fn invalid_product_shapes_fail_naming_the_fix() {
        for product in ["", "-demo", "demo.bin", "demo/label"] {
            let mut cfg = generic();
            cfg.product = product.to_string();
            let err = cfg.validate().expect_err("bad product must fail");
            assert!(
                format!("{err:#}").contains("invalid installer product"),
                "{product}: {err:#}"
            );
        }
    }

    #[test]
    fn oxdock_variant_requires_the_oxdock_product() {
        let mut cfg = oxdock();
        cfg.product = "demo".to_string();
        let err = cfg.validate().expect_err("non-oxdock product");
        assert!(format!("{err:#}").contains("only ships product 'oxdock'"));

        // Unpinned generation is legal for the oxdock variant:
        // it bakes the latest base and the `latest` version word
        // (the committed root copies are generated this way).
        let mut cfg = oxdock();
        cfg.pinned_version = None;
        let sh = cfg.render_sh().expect("unpinned oxdock renders");
        assert!(sh.contains("VERSION=\"latest\""), "{sh}");
        assert!(
            sh.contains(
                "RELEASE_BASE='https://github.com/jzombie/rust-oxdock/releases/latest/download'"
            ),
            "{sh}"
        );
    }

    #[test]
    fn pinned_version_shape_is_bare() {
        // The header example already carries the v, so a
        // v-prefixed config would render a doubled prefix.
        let mut cfg = oxdock();
        cfg.pinned_version = Some("v1.2.3".to_string());
        let err = cfg.validate().expect_err("v-prefixed version");
        assert!(format!("{err:#}").contains("invalid pinned version"));

        let mut cfg = oxdock();
        cfg.pinned_version = Some("1.2/3".to_string());
        let err = cfg.validate().expect_err("slash version");
        assert!(format!("{err:#}").contains("invalid pinned version"));

        // Generic accepts a pinned version the same way: the
        // header example shows it instead of the placeholder,
        // and the script bakes that release.
        let mut cfg = generic();
        cfg.pinned_version = Some("2.0.0".to_string());
        cfg.validate().expect("generic pinned version validates");
        let sh = cfg.render_sh().expect("generic renders");
        assert!(sh.contains("VERSION=\"v2.0.0\""), "{sh}");
        assert!(
            sh.contains("RELEASE_BASE='https://example.com/demo/releases/download/v2.0.0'"),
            "{sh}"
        );
        assert!(sh.contains("/v2.0.0/install.sh"), "{sh}");
        let ps1 = cfg.render_ps1().expect("generic ps1 renders");
        assert!(ps1.contains("$Version = 'v2.0.0'"), "{ps1}");
        assert!(
            ps1.contains(
                "powershell -c \"(irm https://example.com/demo/releases/download/v2.0.0/install.ps1) | iex\""
            ),
            "{ps1}"
        );
        assert!(!ps1.contains("Env:VERSION"), "{ps1}");
    }

    #[test]
    fn generic_render_bakes_bases_and_product_without_leftovers() {
        let cfg = generic();
        let sh = cfg.render_sh().expect("sh renders");
        assert!(
            sh.contains("RELEASE_BASE='https://example.com/demo/releases/latest/download'"),
            "{sh}"
        );
        assert!(sh.contains("VERSION=\"latest\""), "{sh}");
        assert!(
            sh.contains("PRODUCT=\"${OXDOCK_PRODUCT:-demo}\""),
            "product override with baked default: {sh}"
        );
        assert!(
            !sh.contains("LATEST_BASE") && !sh.contains("TAG_BASE"),
            "one baked base only: {sh}"
        );
        assert!(!sh.contains("github.com"), "no host may be assumed: {sh}");
        assert!(!sh.contains(TOKEN_PREFIX), "leftover token in sh");
        assert!(
            !sh.contains("drain_stdin")
                && !sh.contains("OXDOCK_STUB_ACTIVE")
                && !sh.contains("OXDOCK_PIPED_SCRIPT"),
            "engine handoff plumbing must not leak into generic sh: {sh}"
        );

        let ps1 = cfg.render_ps1().expect("ps1 renders");
        assert!(
            ps1.contains("$ReleaseBase = 'https://example.com/demo/releases/latest/download'"),
            "{ps1}"
        );
        assert!(ps1.contains("$Version = 'latest'"), "{ps1}");
        assert!(
            ps1.contains(
                "$Product = if ($env:OXDOCK_PRODUCT) { $env:OXDOCK_PRODUCT } else { 'demo' }"
            ),
            "product override with baked default: {ps1}"
        );
        assert!(
            ps1.contains(
                "powershell -c \"(irm https://example.com/demo/releases/latest/download/install.ps1) | iex\""
            ),
            "{ps1}"
        );
        assert!(
            ps1.contains(
                "powershell -c \"(irm https://example.com/demo/releases/download/v1.2.3/install.ps1) | iex\""
            ),
            "{ps1}"
        );
        assert!(!ps1.contains("Env:VERSION"), "{ps1}");
        assert!(!ps1.contains("github.com"), "no host may be assumed: {ps1}");
        assert!(!ps1.contains(TOKEN_PREFIX), "leftover token in ps1");

        assert_eq!(cfg.render_oxfile().expect("oxfile"), None);
        let names: Vec<&str> = cfg
            .assets()
            .expect("assets")
            .iter()
            .map(|(name, _, _)| *name)
            .collect();
        assert_eq!(names, [INSTALL_SH, INSTALL_PS1]);
    }

    #[test]
    fn oxdock_render_bakes_bases_and_pinned_version() {
        let cfg = oxdock();
        let sh = cfg.render_sh().expect("sh renders");
        assert!(
            sh.contains(
                "RELEASE_BASE='https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-test'"
            ),
            "{sh}"
        );
        assert!(sh.contains("VERSION=\"v9.9.9-test\""), "{sh}");
        assert!(!sh.contains(TOKEN_PREFIX), "leftover token in sh");

        let ps1 = cfg.render_ps1().expect("ps1 renders");
        assert!(ps1.contains("v9.9.9-test"), "{ps1}");
        assert!(ps1.contains("$Version = 'v9.9.9-test'"), "{ps1}");
        assert!(
            ps1.contains(
                "powershell -c \"(irm https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-test/install.ps1) | iex\""
            ),
            "{ps1}"
        );
        assert!(!ps1.contains("Env:VERSION"), "{ps1}");
        assert!(!ps1.contains(TOKEN_PREFIX), "leftover token in ps1");

        let oxfile = cfg
            .render_oxfile()
            .expect("oxfile renders")
            .expect("oxdock variant ships an oxfile");
        assert!(oxfile.contains("PRODUCT_CHECKS_VERSION"));

        let assets = cfg.assets().expect("assets");
        let names: Vec<&str> = assets.iter().map(|(name, _, _)| *name).collect();
        assert_eq!(names, [INSTALL_SH, INSTALL_PS1, INSTALL_OXFILE]);
        assert!(assets[0].2, "install.sh is the executable asset");
        assert!(!assets[1].2 && !assets[2].2);
    }

    /// Step 0b lint rules over one rendered script: no trailing
    /// whitespace, no tabs, no blank immediately before a closing
    /// line or after an opening line, no consecutive blanks, and
    /// exactly one trailing newline at EOF. The fuzz harness's
    /// whitespace metamorphic re-evaluates the same five rules.
    fn whitespace_violations(script: &str) -> Vec<String> {
        let mut violations = Vec::new();
        if !script.ends_with('\n') || script.ends_with("\n\n") {
            violations.push("exactly one trailing newline at EOF".to_string());
        }
        let lines: Vec<&str> = script.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            if line.ends_with([' ', '\t']) {
                violations.push(format!("trailing whitespace at line {}", idx + 1));
            }
            if line.contains('\t') {
                violations.push(format!("tab at line {}", idx + 1));
            }
            if line.trim().is_empty() {
                let prev = idx.checked_sub(1).and_then(|i| lines.get(i));
                let next = lines.get(idx + 1);
                if prev.is_some_and(|p| p.trim().is_empty()) {
                    violations.push(format!("consecutive blank lines at line {}", idx + 1));
                }
                if next.is_some_and(|n| {
                    let t = n.trim();
                    t.starts_with('}') || matches!(t, "fi" | "done" | "esac")
                }) {
                    violations.push(format!("blank before closing line {}", idx + 2));
                }
                if prev.is_some_and(|p| p.trim_end().ends_with('{')) {
                    violations.push(format!("blank after opening line {}", idx));
                }
            }
        }
        violations
    }

    fn assert_clean_whitespace(script: &str, label: &str) {
        let violations = whitespace_violations(script);
        assert!(
            violations.is_empty(),
            "{label} whitespace lint: {}",
            violations.join("; ")
        );
    }

    #[test]
    fn rendered_scripts_have_clean_whitespace() {
        for cfg in [generic(), oxdock()] {
            let label = format!("{:?}", cfg.variant);
            assert_clean_whitespace(
                &cfg.render_sh().expect("sh renders"),
                &format!("{label} sh"),
            );
            assert_clean_whitespace(
                &cfg.render_ps1().expect("ps1 renders"),
                &format!("{label} ps1"),
            );
            if let Some(oxfile) = cfg.render_oxfile().expect("oxfile renders") {
                assert_clean_whitespace(&oxfile, &format!("{label} oxfile"));
            }
        }
    }

    #[test]
    fn assemble_never_panics_on_marker_soup() {
        use proptest::prelude::*;
        let soup = prop::collection::vec(
            prop::sample::select(vec![
                "#@section always",
                "#@section engine",
                "#@section plain",
                "#@end",
                "#@section sideways",
                "line-x",
                "",
                "}",
                "fi",
            ]),
            0..24usize,
        );
        let mut runner = proptest::test_runner::TestRunner::deterministic();
        runner
            .run(&soup, |lines| {
                let template = if lines.is_empty() {
                    String::new()
                } else {
                    lines.join("\n") + "\n"
                };
                for variant in [Variant::Generic, Variant::Oxdock] {
                    if let Ok(out) = assemble(&template, variant) {
                        prop_assert!(
                            !out.lines()
                                .any(|l| l.starts_with("#@section") || l == "#@end"),
                            "marker leaked into output: {out:?}"
                        );
                        for line in out.lines() {
                            prop_assert!(
                                lines.iter().any(|l| l == &line),
                                "output line not in input: {line:?}"
                            );
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn assemble_filters_well_formed_sections_exactly() {
        use proptest::prelude::*;
        let line_pool = prop::sample::select(vec!["a", "b", "}", "x y", "fi"]);
        let strat = (
            prop::collection::vec(line_pool.clone(), 0..6usize),
            prop::collection::vec(line_pool, 0..6usize),
        );
        let mut runner = proptest::test_runner::TestRunner::deterministic();
        runner
            .run(&strat, |(engine_lines, plain_lines)| {
                let template = format!(
                    "#@section engine\n{}\n#@end\n#@section always\nalways-line\n#@end\n#@section plain\n{}\n#@end\noutside\n",
                    engine_lines.join("\n"),
                    plain_lines.join("\n")
                );
                let want_oxdock =
                    format!("{}\nalways-line\noutside\n", engine_lines.join("\n"));
                let want_generic =
                    format!("always-line\n{}\noutside\n", plain_lines.join("\n"));
                prop_assert_eq!(
                    assemble(&template, Variant::Oxdock).expect("oxdock assembles"),
                    want_oxdock
                );
                prop_assert_eq!(
                    assemble(&template, Variant::Generic).expect("generic assembles"),
                    want_generic
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn substitute_normalizes_crlf_and_fails_closed_on_tokens() {
        use proptest::prelude::*;
        let strat = any::<String>()
            .prop_filter("bounded", |s| s.len() <= 120)
            .prop_map(|s| format!("{s}\r\n__OXDOCK_PRODUCT__\r\n"));
        let mut runner = proptest::test_runner::TestRunner::deterministic();
        runner
            .run(&strat, |template| {
                match substitute(&template, &generic()) {
                    Ok(out) => {
                        prop_assert!(!out.contains('\r'), "CR leaked: {out:?}");
                        prop_assert!(!out.contains(TOKEN_PREFIX), "token leaked: {out:?}");
                        prop_assert_eq!(
                            substitute(&out, &generic()).expect("fixpoint substitutes"),
                            out.clone()
                        );
                    }
                    Err(err) => {
                        prop_assert!(
                            format!("{err:#}").contains("unsubstituted token"),
                            "unexpected substitute failure: {err:#}"
                        );
                    }
                }
                Ok(())
            })
            .unwrap();
    }

    #[test]
    #[cfg_attr(miri, ignore = "reads committed installers from the host filesystem")]
    fn committed_root_installers_match_the_oxdock_render() {
        // The committed entry copies are this crate's output with
        // the workspace identity baked in: any drift between the
        // templates and the roots fails here instead of shipping
        // a stale curl target.
        let crate_dir = env!("CARGO_MANIFEST_DIR").replace('\\', "/");
        let workspace = crate_dir
            .strip_suffix("/crates/oxdock-installer")
            .expect("crate lives under the workspace crates dir");
        let root = GuardedPath::new_root_from_str(workspace).expect("workspace root resolves");
        let resolver = PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver");
        let cfg = InstallerConfig {
            latest_base: "https://github.com/jzombie/rust-oxdock/releases/latest/download"
                .to_string(),
            tag_base: "https://github.com/jzombie/rust-oxdock/releases/download".to_string(),
            product: "oxdock".to_string(),
            variant: Variant::Oxdock,
            // Unpinned: the committed copies are the floating
            // latest generation, so they bake the latest base.
            // A release's own copies are generated pinned.
            pinned_version: None,
            cargo_installs: Vec::new(),
            bins: Vec::new(),
        };
        for (name, rendered, _) in cfg.assets().expect("assets") {
            let committed = resolver
                .read_to_string(&root.join(name).expect("root asset path"))
                .unwrap_or_else(|err| panic!("read committed {name}: {err:#}"));
            assert_eq!(
                rendered, committed,
                "{name} drifted from the crate templates: regenerate with \
                 `cargo run -p oxdock-render` (rewrites the roots from the \
                 workspace manifest), or by hand with \
                 `cargo run -p oxdock-installer -- --product oxdock --variant oxdock \
                 --latest-base https://github.com/jzombie/rust-oxdock/releases/latest/download \
                 --tag-base https://github.com/jzombie/rust-oxdock/releases/download \
                 --out-dir <root>`"
            );
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "needs a host tempdir for the output dir")]
    fn write_assets_creates_the_dir_and_every_asset() {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let out = temp.as_guarded_path().join("out").expect("out path");
        let written = write_assets(&generic(), &out).expect("writes");
        let names: Vec<String> = written
            .iter()
            .map(|path| {
                path.as_path()
                    .file_name()
                    .expect("file name")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, [INSTALL_SH, INSTALL_PS1]);
        for path in &written {
            assert!(path.exists(), "{} must exist", path.display());
        }
    }

    #[test]
    fn install_instructions_commands_match_script_headers() {
        // Parity by construction: the instructions are built
        // from the same cmd_* lines the headers carry. Pin it
        // anyway, so a future formatting change to one surface
        // fails here instead of drifting the other.
        fn header_commands(script: &str, prefixes: &[&str]) -> Vec<String> {
            script
                .lines()
                .filter_map(|line| {
                    let trimmed = line.trim_start().strip_prefix('#')?.trim();
                    prefixes
                        .iter()
                        .any(|p| trimmed.starts_with(p))
                        .then(|| trimmed.to_string())
                })
                .collect()
        }
        let triples = [
            "x86_64-unknown-linux-musl",
            "aarch64-apple-darwin",
            "x86_64-pc-windows-msvc",
        ];
        for cfg in [generic(), oxdock()] {
            let mut want = header_commands(
                &cfg.render_sh().expect("sh renders"),
                &["curl ", "(export "],
            );
            want.extend(header_commands(
                &cfg.render_ps1().expect("ps1 renders"),
                &["powershell -c \""],
            ));
            // Parity covers the rendered form only.
            let pinned = cfg.pinned_version.is_some();
            want.retain(|line| line.contains("latest/download") != pinned);
            want.sort();
            let instructions = cfg
                .render_install_instructions(&triples)
                .expect("instructions render");
            let mut md_commands: Vec<String> = instructions
                .lines()
                .map(str::trim)
                .filter(|line| {
                    ["curl ", "(export ", "powershell -c \""]
                        .iter()
                        .any(|prefix| line.starts_with(prefix))
                })
                .map(str::to_string)
                .collect();
            md_commands.sort();
            assert_eq!(
                md_commands,
                want,
                "{} instructions commands must equal its header commands",
                cfg.variant.as_str()
            );
        }
    }

    #[test]
    fn install_instructions_mixed_matrix_renders_exactly() {
        let instructions = generic()
            .render_install_instructions(&[
                "x86_64-unknown-linux-musl",
                "aarch64-unknown-linux-musl",
                "aarch64-apple-darwin",
                "x86_64-apple-darwin",
                "x86_64-pc-windows-msvc",
                "aarch64-pc-windows-msvc",
            ])
            .expect("mixed instructions render");
        let want = indoc::indoc! {r#"
            ## Install `demo`

            Supported platforms: Linux (x86_64), Linux (ARM64), macOS (ARM64), macOS (Intel), Windows (x86_64), and Windows (ARM64).

            ### Linux and macOS

            ```sh
            curl -fsSL https://example.com/demo/releases/latest/download/install.sh | bash
            ```

            ### Windows

            ```sh
            powershell -c "(irm https://example.com/demo/releases/latest/download/install.ps1) | iex"
            ```
        "#};
        assert_eq!(instructions, want);
    }

    #[test]
    fn english_lists_join_with_and_before_the_last_item() {
        assert_eq!(join_english(&[]), "");
        assert_eq!(join_english(&["Linux (x86_64)"]), "Linux (x86_64)");
        assert_eq!(
            join_english(&["Linux (x86_64)", "macOS (ARM64)"]),
            "Linux (x86_64) and macOS (ARM64)"
        );
        assert_eq!(
            join_english(&["Linux (x86_64)", "macOS (ARM64)", "Windows (x86_64)"]),
            "Linux (x86_64), macOS (ARM64), and Windows (x86_64)"
        );
        assert_eq!(
            join_english(&["A", "B", "C", "D"]),
            "A, B, C, and D",
            "longer lists keep commas and close with and"
        );
    }

    #[test]
    fn install_headings_name_available_others_without_implying_they_are_needed() {
        assert_eq!(install_heading("demo", &[], None), "## Install `demo`\n");
        assert_eq!(
            install_heading("demo", &[], Some("1.2.3")),
            "## Install `demo` v1.2.3\n"
        );
        assert_eq!(
            install_heading("demo", &["demo-render"], None),
            "## Install `demo` (`demo-render` also available)\n"
        );
        assert_eq!(
            install_heading("demo", &["demo-render"], Some("1.2.3")),
            "## Install `demo` v1.2.3 (`demo-render` also available)\n"
        );
        assert_eq!(
            install_heading("demo", &["demo-render", "demo-lint"], None),
            "## Install `demo` (2 other binaries also available)\n"
        );
        assert_eq!(
            install_heading("demo", &["demo-render", "demo-lint"], Some("1.2.3")),
            "## Install `demo` v1.2.3 (2 other binaries also available)\n"
        );
    }

    #[test]
    fn install_instructions_gates_unix_and_windows_blocks() {
        let unix = generic()
            .render_install_instructions(&["x86_64-unknown-linux-musl"])
            .expect("unix instructions render");
        assert!(
            unix.contains("Supported platforms: Linux (x86_64)."),
            "{unix}"
        );
        assert_eq!(unix.matches("curl -fsSL ").count(), 1, "{unix}");
        assert!(
            unix.contains("### Linux\n\n```sh\ncurl"),
            "unix-only block carries its family subheading: {unix}"
        );
        assert!(
            !unix.contains("powershell") && !unix.contains("install.ps1"),
            "unix-only instructions must not advertise Windows: {unix}"
        );

        let windows = generic()
            .render_install_instructions(&[
                "x86_64-pc-windows-msvc",
                "aarch64-pc-windows-msvc",
                "aarch64-pc-windows-msvc",
            ])
            .expect("windows instructions render");
        assert!(
            windows.contains("Supported platforms: Windows (x86_64) and Windows (ARM64)."),
            "duplicate triple labels once: {windows}"
        );
        assert_eq!(windows.matches("powershell -c \"").count(), 1, "{windows}");
        assert!(
            windows.contains("### Windows\n\n```sh\npowershell"),
            "windows-only block carries its subheading: {windows}"
        );
        assert!(
            !windows.contains("curl") && !windows.contains("install.sh"),
            "windows-only instructions must not advertise Unix: {windows}"
        );
        // No `####` nesting; one matrix only.
        assert!(!unix.contains("####"), "unix-only has no variants: {unix}");
        assert!(
            !windows.contains("####"),
            "windows-only has no variants: {windows}"
        );
        let both = generic()
            .render_install_instructions(&["x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"])
            .expect("mixed instructions render");
        assert_eq!(both.matches("### ").count(), 2, "{both}");
        assert!(
            both.contains("### Linux\n\n```sh\ncurl")
                && both.contains("### Windows\n\n```sh\npowershell"),
            "mixed families carry sibling subheadings: {both}"
        );
        assert!(
            !both.contains("### Latest release") && !both.contains("Pin this release"),
            "one matrix only, no latest/pin sections: {both}"
        );
        // A configured pin puts the version in the heading
        // and renders only this release's pinned commands.
        let pinned = oxdock()
            .render_install_instructions(&["x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"])
            .expect("pinned instructions render");
        assert!(
            pinned.starts_with("## Install `oxdock` v9.9.9-test\n"),
            "pinned heading carries the version: {pinned}"
        );
        assert!(
            pinned.contains("curl -fsSL https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-test/install.sh | bash")
                && pinned.contains("powershell -c \"(irm https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-test/install.ps1) | iex\"")
                && !pinned.contains("Env:VERSION")
                && !pinned.contains("export VERSION")
                && !pinned.contains("latest/download"),
            "pinned instructions install only this release: {pinned}"
        );

        assert_eq!(
            generic()
                .render_install_instructions(&[])
                .expect("empty renders empty"),
            ""
        );
        for cfg in [generic(), oxdock()] {
            let err = cfg
                .render_install_instructions(&["x86_64-unknown-linux-gnu"])
                .expect_err("unsupported triple fails closed");
            assert!(
                format!("{err:#}")
                    .contains("release target 'x86_64-unknown-linux-gnu' has no installer mapping"),
                "{} variant: {err:#}",
                cfg.variant.as_str()
            );
        }
    }

    #[test]
    fn install_instructions_cargo_block_renders_only_when_configured() {
        let triples = ["x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"];
        // Unconfigured: no Cargo block anywhere.
        let plain = generic()
            .render_install_instructions(&triples)
            .expect("plain instructions render");
        assert!(!plain.contains("cargo install"), "{plain}");

        // Configured: one exact-version `--locked` `@` line
        // per package in a single block after the script blocks.
        let mut cfg = generic();
        cfg.cargo_installs = vec![
            ("demo".to_string(), "1.2.3".to_string()),
            ("demo-render".to_string(), "1.2.3".to_string()),
        ];
        let with_cargo = cfg
            .render_install_instructions(&triples)
            .expect("cargo instructions render");
        assert_eq!(
            with_cargo.matches("cargo install ").count(),
            2,
            "{with_cargo}"
        );
        assert!(
            with_cargo.contains(
                "### Cargo\n\n```sh\ncargo install --locked demo@1.2.3\ncargo install --locked demo-render@1.2.3\n```\n"
            ),
            "{with_cargo}"
        );
        assert!(
            with_cargo
                .find("cargo install --locked demo")
                .expect("cargo block")
                > with_cargo
                    .find("powershell -c")
                    .expect("windows script block"),
            "cargo block follows the script blocks: {with_cargo}"
        );

        // Shapes fail closed at validation, per entry.
        let mut bad = generic();
        bad.cargo_installs = vec![("1demo".to_string(), "1.2.3".to_string())];
        let err = bad.validate().expect_err("bad cargo name fails");
        assert!(
            format!("{err:#}").contains("invalid cargo package"),
            "{err:#}"
        );
        let mut bad = generic();
        bad.cargo_installs = vec![("demo".to_string(), "v1.2.3".to_string())];
        let err = bad.validate().expect_err("leading-v cargo version fails");
        assert!(
            format!("{err:#}").contains("invalid cargo version"),
            "{err:#}"
        );
        // Duplicate packages fail closed, whether the version
        // repeats or contradicts the first entry.
        for installs in [
            vec![
                ("demo".to_string(), "1.2.3".to_string()),
                ("demo".to_string(), "1.2.3".to_string()),
            ],
            vec![
                ("demo".to_string(), "1.2.3".to_string()),
                ("demo".to_string(), "2.0.0".to_string()),
            ],
        ] {
            let mut bad = generic();
            bad.cargo_installs = installs;
            let err = bad.validate().expect_err("duplicate cargo package fails");
            assert!(
                format!("{err:#}").contains("duplicate cargo package 'demo'"),
                "{err:#}"
            );
        }
    }

    #[test]
    fn bins_validate_against_the_product() {
        let mut cfg = oxdock();
        cfg.bins = vec!["oxdock".to_string(), "oxdock-render".to_string()];
        cfg.validate().expect("product among bins validates");
        cfg.bins = vec!["oxdock-render".to_string()];
        let err = cfg.validate().expect_err("product outside bins fails");
        assert!(
            format!("{err:#}").contains("is not one of the installed binaries"),
            "{err:#}"
        );
        cfg.bins = vec!["oxdock".to_string(), "oxdock".to_string()];
        let err = cfg.validate().expect_err("duplicate bins fail");
        assert!(
            format!("{err:#}").contains("duplicate installed binary 'oxdock'"),
            "{err:#}"
        );
        cfg.bins = vec!["oxdock".to_string(), "not a slug".to_string()];
        let err = cfg.validate().expect_err("malformed bin fails");
        assert!(
            format!("{err:#}").contains("invalid installed binary 'not a slug'"),
            "{err:#}"
        );
    }

    #[test]
    fn ordered_bins_fails_closed_on_invalid_bin_shapes() {
        // Empty bins ships the product alone.
        let mut cfg = generic();
        cfg.bins = vec![];
        assert_eq!(cfg.ordered_bins().expect("empty bins"), vec!["demo"]);

        // Empty product with empty bins names no binary at all.
        cfg.product = String::new();
        let err = cfg.ordered_bins().expect_err("empty product fails");
        assert!(
            format!("{err:#}").contains("installer product is empty"),
            "{err:#}"
        );

        // Non-slug product with empty bins fails closed on the
        // single-binary path too, never reaching rendered
        // shell text or installers.json.
        cfg.product = "demo/bad".to_string();
        let err = cfg
            .ordered_bins()
            .expect_err("non-slug product with empty bins fails");
        assert!(
            format!("{err:#}").contains("invalid installer product 'demo/bad'"),
            "{err:#}"
        );

        // Product absent from non-empty bins: no fabricated
        // primary block for an unshipped binary.
        let mut cfg = generic();
        cfg.bins = vec!["demo-render".to_string(), "demo-lint".to_string()];
        let err = cfg.ordered_bins().expect_err("product outside bins fails");
        assert!(
            format!("{err:#}").contains("is not one of the installed binaries"),
            "{err:#}"
        );

        // Duplicate secondary entries fail like duplicate
        // primaries instead of rendering twice.
        cfg.bins = vec![
            "demo".to_string(),
            "demo-lint".to_string(),
            "demo-lint".to_string(),
        ];
        let err = cfg
            .ordered_bins()
            .expect_err("duplicate secondary bin fails");
        assert!(
            format!("{err:#}").contains("duplicate installed binary 'demo-lint'"),
            "{err:#}"
        );

        // Empty entries fail closed.
        cfg.bins = vec!["demo".to_string(), String::new()];
        let err = cfg.ordered_bins().expect_err("empty bin entry fails");
        assert!(
            format!("{err:#}").contains("invalid installed binary ''"),
            "{err:#}"
        );

        // Ordering: main first, others in declared order.
        cfg.bins = vec![
            "demo-lint".to_string(),
            "demo".to_string(),
            "demo-render".to_string(),
        ];
        assert_eq!(
            cfg.ordered_bins().expect("ordered"),
            vec!["demo", "demo-lint", "demo-render"]
        );

        // installers.json reads the same order.
        let index = cfg
            .render_installers_json(&["x86_64-unknown-linux-musl"])
            .expect("index renders");
        assert!(
            index.contains(
                "  \"products\": [\n    \"demo\",\n    \"demo-lint\",\n    \"demo-render\"\n  ],"
            ),
            "{index}"
        );
    }

    #[test]
    fn install_instructions_reject_bins_without_the_product_or_with_duplicates() {
        let triples = ["x86_64-unknown-linux-musl"];
        let mut cfg = generic();
        cfg.bins = vec!["demo-render".to_string()];
        let err = cfg
            .render_install_instructions(&triples)
            .expect_err("bins without the product must fail closed, never fabricate it");
        assert!(
            format!("{err:#}").contains("is not one of the installed binaries"),
            "{err:#}"
        );
        cfg.bins = vec!["demo".to_string(), "demo".to_string()];
        let err = cfg
            .render_install_instructions(&triples)
            .expect_err("duplicate bins must fail closed");
        assert!(
            format!("{err:#}").contains("duplicate installed binary 'demo'"),
            "{err:#}"
        );
        cfg.bins = vec![];
        cfg.product = "demo/bad".to_string();
        let err = cfg
            .render_install_instructions(&triples)
            .expect_err("non-slug product with empty bins must fail closed");
        assert!(
            format!("{err:#}").contains("invalid installer product 'demo/bad'"),
            "{err:#}"
        );
    }

    #[test]
    fn install_instructions_pinned_three_products_collapse_with_pinned_commands() {
        let mut cfg = oxdock();
        cfg.bins = vec![
            "oxdock-render".to_string(),
            "oxdock".to_string(),
            "oxdock-lint".to_string(),
        ];
        let instructions = cfg
            .render_install_instructions(&["x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"])
            .expect("pinned three-product instructions render");
        assert!(
            instructions
                .starts_with("## Install `oxdock` v9.9.9-test (2 other binaries also available)\n"),
            "{instructions}"
        );
        assert_eq!(
            instructions
                .matches("<summary>Also available (2)</summary>")
                .count(),
            2,
            "{instructions}"
        );
        // Pinned secondary commands land inside the dropdowns.
        for needle in [
            "(export OXDOCK_PRODUCT=oxdock-render; curl -fsSL https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-test/install.sh | bash)",
            "(export OXDOCK_PRODUCT=oxdock-lint; curl -fsSL https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-test/install.sh | bash)",
            "powershell -c \"Set-Item Env:OXDOCK_PRODUCT oxdock-render; (irm https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-test/install.ps1) | iex\"",
            "powershell -c \"Set-Item Env:OXDOCK_PRODUCT oxdock-lint; (irm https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-test/install.ps1) | iex\"",
        ] {
            let at = instructions
                .find(needle)
                .unwrap_or_else(|| panic!("missing pinned command {needle} in: {instructions}"));
            let open = instructions[..at]
                .rfind("<details>")
                .expect("pinned secondary command sits inside a dropdown");
            let close = instructions[..at].rfind("</details>");
            assert!(
                close.is_none() || close < Some(open),
                "command {needle} must follow an unclosed <details>: {instructions}"
            );
        }
        // The main pinned block stays visible ahead of the
        // first dropdown.
        let main_at = instructions
            .find("curl -fsSL https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-test/install.sh | bash")
            .expect("main pinned command");
        let first_open = instructions.find("<details>").expect("dropdown opens");
        assert!(
            main_at < first_open,
            "main product stays visible: {instructions}"
        );
    }

    #[test]
    fn install_instructions_multi_package_renders_exactly() {
        let mut cfg = oxdock();
        cfg.pinned_version = Some("9.9.9-t".to_string());
        cfg.cargo_installs = vec![
            ("oxdock".to_string(), "9.9.9-t".to_string()),
            ("oxdock-render".to_string(), "9.9.9-t".to_string()),
        ];
        cfg.bins = vec!["oxdock".to_string(), "oxdock-render".to_string()];
        let instructions = cfg
            .render_install_instructions(&[
                "x86_64-unknown-linux-musl",
                "aarch64-unknown-linux-musl",
                "aarch64-apple-darwin",
                "x86_64-apple-darwin",
                "x86_64-pc-windows-msvc",
                "aarch64-pc-windows-msvc",
            ])
            .expect("multi-package instructions render");
        let want = indoc::indoc! {r#"
            ## Install `oxdock` v9.9.9-t (`oxdock-render` also available)

            Supported platforms: Linux (x86_64), Linux (ARM64), macOS (ARM64), macOS (Intel), Windows (x86_64), and Windows (ARM64).

            ### Linux and macOS

            `oxdock`:

            ```sh
            curl -fsSL https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-t/install.sh | bash
            ```

            `oxdock-render`:

            ```sh
            (export OXDOCK_PRODUCT=oxdock-render; curl -fsSL https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-t/install.sh | bash)
            ```

            ### Windows

            `oxdock`:

            ```sh
            powershell -c "(irm https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-t/install.ps1) | iex"
            ```

            `oxdock-render`:

            ```sh
            powershell -c "Set-Item Env:OXDOCK_PRODUCT oxdock-render; (irm https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-t/install.ps1) | iex"
            ```

            ### Cargo

            ```sh
            cargo install --locked oxdock@9.9.9-t
            cargo install --locked oxdock-render@9.9.9-t
            ```
        "#};
        assert_eq!(instructions, want);
    }

    #[test]
    fn install_instructions_three_products_collapse_others_into_a_dropdown() {
        let mut cfg = generic();
        // Declared out of order on purpose: the main product
        // leads regardless, the others keep declared order.
        cfg.bins = vec![
            "demo-render".to_string(),
            "demo".to_string(),
            "demo-lint".to_string(),
        ];
        let instructions = cfg
            .render_install_instructions(&["x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"])
            .expect("three-product instructions render");
        let want = indoc::indoc! {r#"
            ## Install `demo` (2 other binaries also available)

            Supported platforms: Linux (x86_64) and Windows (x86_64).

            ### Linux

            `demo`:

            ```sh
            curl -fsSL https://example.com/demo/releases/latest/download/install.sh | bash
            ```

            <details>
            <summary>Also available (2)</summary>

            `demo-render`:

            ```sh
            (export OXDOCK_PRODUCT=demo-render; curl -fsSL https://example.com/demo/releases/latest/download/install.sh | bash)
            ```

            `demo-lint`:

            ```sh
            (export OXDOCK_PRODUCT=demo-lint; curl -fsSL https://example.com/demo/releases/latest/download/install.sh | bash)
            ```

            </details>

            ### Windows

            `demo`:

            ```sh
            powershell -c "(irm https://example.com/demo/releases/latest/download/install.ps1) | iex"
            ```

            <details>
            <summary>Also available (2)</summary>

            `demo-render`:

            ```sh
            powershell -c "Set-Item Env:OXDOCK_PRODUCT demo-render; (irm https://example.com/demo/releases/latest/download/install.ps1) | iex"
            ```

            `demo-lint`:

            ```sh
            powershell -c "Set-Item Env:OXDOCK_PRODUCT demo-lint; (irm https://example.com/demo/releases/latest/download/install.ps1) | iex"
            ```

            </details>
        "#};
        assert_eq!(instructions, want);
    }

    #[test]
    fn installers_json_pinned_multi_package_renders_exactly() {
        let mut cfg = oxdock();
        cfg.pinned_version = Some("9.9.9-t".to_string());
        cfg.bins = vec!["oxdock".to_string(), "oxdock-render".to_string()];
        let index = cfg
            .render_installers_json(&[
                "x86_64-unknown-linux-musl",
                "aarch64-unknown-linux-musl",
                "aarch64-apple-darwin",
                "x86_64-apple-darwin",
                "x86_64-pc-windows-msvc",
                "aarch64-pc-windows-msvc",
            ])
            .expect("index renders");
        let want = indoc::indoc! {r#"
            {
              "schema": 1,
              "product": "oxdock",
              "variant": "oxdock",
              "version": "9.9.9-t",
              "tag": "v9.9.9-t",
              "generator": {
                "name": "OxDock",
                "version": "__OXDOCK_GENERATOR_VERSION__"
              },
              "products": [
                "oxdock",
                "oxdock-render"
              ],
              "installers": [
                {
                  "file": "install.sh",
                  "platforms": [
                    "x86_64-unknown-linux-musl",
                    "aarch64-unknown-linux-musl",
                    "aarch64-apple-darwin",
                    "x86_64-apple-darwin"
                  ],
                  "url": "https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-t/install.sh",
                  "latest_url": "https://github.com/jzombie/rust-oxdock/releases/latest/download/install.sh"
                },
                {
                  "file": "install.ps1",
                  "platforms": [
                    "x86_64-pc-windows-msvc",
                    "aarch64-pc-windows-msvc"
                  ],
                  "url": "https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-t/install.ps1",
                  "latest_url": "https://github.com/jzombie/rust-oxdock/releases/latest/download/install.ps1"
                },
                {
                  "file": "install.oxfile",
                  "platforms": [
                    "x86_64-unknown-linux-musl",
                    "aarch64-unknown-linux-musl",
                    "aarch64-apple-darwin",
                    "x86_64-apple-darwin",
                    "x86_64-pc-windows-msvc",
                    "aarch64-pc-windows-msvc"
                  ],
                  "url": "https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-t/install.oxfile",
                  "latest_url": "https://github.com/jzombie/rust-oxdock/releases/latest/download/install.oxfile"
                }
              ],
              "commands": [
                {
                  "product": "oxdock",
                  "family": "unix",
                  "platforms": [
                    "x86_64-unknown-linux-musl",
                    "aarch64-unknown-linux-musl",
                    "aarch64-apple-darwin",
                    "x86_64-apple-darwin"
                  ],
                  "shell": "curl -fsSL https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-t/install.sh | bash",
                  "latest_shell": "curl -fsSL https://github.com/jzombie/rust-oxdock/releases/latest/download/install.sh | bash"
                },
                {
                  "product": "oxdock",
                  "family": "windows",
                  "platforms": [
                    "x86_64-pc-windows-msvc",
                    "aarch64-pc-windows-msvc"
                  ],
                  "powershell": "powershell -c \"(irm https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-t/install.ps1) | iex\"",
                  "latest_powershell": "powershell -c \"(irm https://github.com/jzombie/rust-oxdock/releases/latest/download/install.ps1) | iex\""
                },
                {
                  "product": "oxdock-render",
                  "family": "unix",
                  "platforms": [
                    "x86_64-unknown-linux-musl",
                    "aarch64-unknown-linux-musl",
                    "aarch64-apple-darwin",
                    "x86_64-apple-darwin"
                  ],
                  "shell": "(export OXDOCK_PRODUCT=oxdock-render; curl -fsSL https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-t/install.sh | bash)",
                  "latest_shell": "(export OXDOCK_PRODUCT=oxdock-render; curl -fsSL https://github.com/jzombie/rust-oxdock/releases/latest/download/install.sh | bash)"
                },
                {
                  "product": "oxdock-render",
                  "family": "windows",
                  "platforms": [
                    "x86_64-pc-windows-msvc",
                    "aarch64-pc-windows-msvc"
                  ],
                  "powershell": "powershell -c \"Set-Item Env:OXDOCK_PRODUCT oxdock-render; (irm https://github.com/jzombie/rust-oxdock/releases/download/v9.9.9-t/install.ps1) | iex\"",
                  "latest_powershell": "powershell -c \"Set-Item Env:OXDOCK_PRODUCT oxdock-render; (irm https://github.com/jzombie/rust-oxdock/releases/latest/download/install.ps1) | iex\""
                }
              ],
              "instructions": "INSTALL.md",
              "checksums": "SHA256SUMS"
            }
        "#}
        .replace("__OXDOCK_GENERATOR_VERSION__", env!("CARGO_PKG_VERSION"));
        assert_eq!(index, want);
    }

    #[test]
    fn installers_json_unpinned_generic_renders_exactly() {
        let index = generic()
            .render_installers_json(&["x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"])
            .expect("index renders");
        let want = indoc::indoc! {r#"
            {
              "schema": 1,
              "product": "demo",
              "variant": "generic",
              "version": null,
              "tag": null,
              "generator": {
                "name": "OxDock",
                "version": "__OXDOCK_GENERATOR_VERSION__"
              },
              "products": [
                "demo"
              ],
              "installers": [
                {
                  "file": "install.sh",
                  "platforms": [
                    "x86_64-unknown-linux-musl"
                  ],
                  "url": "https://example.com/demo/releases/latest/download/install.sh",
                  "latest_url": "https://example.com/demo/releases/latest/download/install.sh"
                },
                {
                  "file": "install.ps1",
                  "platforms": [
                    "x86_64-pc-windows-msvc"
                  ],
                  "url": "https://example.com/demo/releases/latest/download/install.ps1",
                  "latest_url": "https://example.com/demo/releases/latest/download/install.ps1"
                }
              ],
              "commands": [
                {
                  "product": "demo",
                  "family": "unix",
                  "platforms": [
                    "x86_64-unknown-linux-musl"
                  ],
                  "shell": "curl -fsSL https://example.com/demo/releases/latest/download/install.sh | bash",
                  "latest_shell": "curl -fsSL https://example.com/demo/releases/latest/download/install.sh | bash"
                },
                {
                  "product": "demo",
                  "family": "windows",
                  "platforms": [
                    "x86_64-pc-windows-msvc"
                  ],
                  "powershell": "powershell -c \"(irm https://example.com/demo/releases/latest/download/install.ps1) | iex\"",
                  "latest_powershell": "powershell -c \"(irm https://example.com/demo/releases/latest/download/install.ps1) | iex\""
                }
              ],
              "instructions": "INSTALL.md",
              "checksums": "SHA256SUMS"
            }
        "#}
        .replace("__OXDOCK_GENERATOR_VERSION__", env!("CARGO_PKG_VERSION"));
        assert_eq!(index, want);
    }

    #[test]
    fn installers_json_gates_installers_to_built_platforms() {
        fn files_and_families(index: &str) -> (Vec<String>, Vec<String>) {
            let value: serde_json::Value =
                serde_json::from_str(index).expect("index parses as JSON");
            let files = value["installers"]
                .as_array()
                .expect("installers array")
                .iter()
                .map(|entry| entry["file"].as_str().expect("file name").to_string())
                .collect();
            let families = value["commands"]
                .as_array()
                .expect("commands array")
                .iter()
                .map(|entry| {
                    entry["family"]
                        .as_str()
                        .expect("command family")
                        .to_string()
                })
                .collect();
            (files, families)
        }
        let unix_only = oxdock()
            .render_installers_json(&["x86_64-unknown-linux-musl"])
            .expect("unix-only index renders");
        let (files, families) = files_and_families(&unix_only);
        assert_eq!(
            files,
            ["install.sh", "install.oxfile"],
            "unix-only release advertises no Windows installer: {unix_only}"
        );
        assert_eq!(
            families,
            ["unix"],
            "unix-only release carries no Windows command: {unix_only}"
        );
        let windows_only = generic()
            .render_installers_json(&["x86_64-pc-windows-msvc"])
            .expect("windows-only index renders");
        let (files, families) = files_and_families(&windows_only);
        assert_eq!(
            files,
            ["install.ps1"],
            "windows-only release advertises no Unix installer: {windows_only}"
        );
        assert_eq!(
            families,
            ["windows"],
            "windows-only release carries no Unix command: {windows_only}"
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "needs a host tempdir for the output dir")]
    fn write_installers_json_writes_once_and_refuses_overwrite() {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let out = temp.as_guarded_path().join("out").expect("out path");
        let triples = ["x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"];
        let written = write_installers_json(&generic(), &triples, &out).expect("writes index");
        assert_eq!(
            written
                .as_path()
                .file_name()
                .expect("file name")
                .to_string_lossy(),
            INSTALLERS_JSON
        );
        let resolver = PathResolver::new_guarded(out.clone(), out.clone()).expect("resolver");
        let body = resolver.read_to_string(&written).expect("reads index");
        assert_eq!(
            body,
            generic().render_installers_json(&triples).expect("renders")
        );
        let err = write_installers_json(&generic(), &triples, &out)
            .expect_err("second write must refuse");
        assert!(
            format!("{err:#}").contains("refusing to overwrite existing installer index"),
            "{err:#}"
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "needs a host tempdir for the output dir")]
    fn write_install_instructions_writes_once_and_refuses_overwrite() {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let out = temp.as_guarded_path().join("out").expect("out path");
        let triples = ["x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"];
        let written =
            write_install_instructions(&generic(), &triples, &out).expect("writes instructions");
        assert_eq!(
            written
                .as_path()
                .file_name()
                .expect("file name")
                .to_string_lossy(),
            INSTALL_MD
        );
        let resolver = PathResolver::new_guarded(out.clone(), out.clone()).expect("resolver");
        let body = resolver
            .read_to_string(&written)
            .expect("reads instructions");
        assert_eq!(
            body,
            generic()
                .render_install_instructions(&triples)
                .expect("renders")
        );
        let err = write_install_instructions(&generic(), &triples, &out)
            .expect_err("second write must refuse");
        assert!(
            format!("{err:#}").contains("refusing to overwrite existing installer instructions"),
            "{err:#}"
        );
    }
}
