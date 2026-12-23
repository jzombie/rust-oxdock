#![doc = include_str!("../README.md")]

use anyhow::{Context, Result, bail};
use oxdock_fs::{GuardedPath, PathResolver};

/// Template token replaced with the configured latest-release
/// base URL.
const TOKEN_LATEST_BASE: &str = "__OXDOCK_LATEST_BASE__";
/// Template token replaced with the configured tag base URL.
const TOKEN_TAG_BASE: &str = "__OXDOCK_TAG_BASE__";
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
/// Filename of the Markdown install instructions generated
/// beside the scripts (see [`write_install_instructions`]):
/// shipped as a release asset and copied onto the release
/// notes by the pipeline, where the heading and fenced command
/// blocks render with GitHub's copy buttons.
pub const INSTALL_MD: &str = "INSTALL.md";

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
    /// Bare version for the header pin example (for example
    /// `0.54.0-alpha`). Required by the `Oxdock` variant.
    /// `Generic` accepts it the same way (the pipeline passes
    /// the release version): when absent, the header example
    /// falls back to the placeholder `1.2.3`.
    pub pinned_version: Option<String>,
    /// Publishable Cargo installs for the instructions block:
    /// `(package, exact version)` pairs, one per shipped
    /// binary package. Empty renders no Cargo block.
    pub cargo_installs: Vec<(String, String)>,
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
        if self.variant == Variant::Oxdock && self.pinned_version.is_none() {
            bail!(
                "the oxdock installer variant needs a pinned version for its header example (pass --pinned-version)"
            );
        }
        Ok(())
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

    /// The Markdown install instructions shipped as
    /// [`INSTALL_MD`], built from the same
    /// `cmd_*` lines the script headers carry and gated to
    /// `triples`: Unix commands ride only with a non-Windows
    /// triple, Windows commands only with a Windows triple.
    /// One `## Install` section whose latest, pinned, and Cargo
    /// parts are `###` subheadings, with platform variants as
    /// `####` subheadings when both families are selected (so a
    /// Windows block never reads as a peer of the pinned
    /// section), and a fenced block per command family, so the
    /// file reads as-is in any editor and the
    /// pipeline can copy it verbatim onto the Markdown release
    /// notes (and the run summary), where GitHub renders the
    /// heading hierarchy and per-block copy buttons and never
    /// autolinks the URLs inside commands. An unsupported
    /// triple fails naming the supported set; no triples
    /// renders "".
    pub fn render_install_instructions(&self, triples: &[&str]) -> Result<String> {
        let selection = self.platform_selection(triples)?;
        if selection.labels.is_empty() {
            return Ok(String::new());
        }
        let mut out = format!(
            "## Install\n\nInstall {} with the shell script installer. Supported platforms: {}.\n\n### Latest release\n",
            self.product,
            selection.labels.join(", ")
        );
        // Platform variants are `####` subheadings only when
        // both families are selected: a lone family's blocks
        // sit directly under their `###` section heading, while
        // a mixed selection labels each variant so the Windows
        // blocks read as variants of Latest/Pin, never as peers
        // of Pin itself.
        let both_families = selection.has_unix && selection.has_windows;
        let unix_heading = both_families.then(|| family_heading(&selection.unix_families));
        if selection.has_unix {
            if let Some(heading) = &unix_heading {
                out.push_str(&format!("\n#### {heading}\n"));
            }
            out.push_str(&format!("\n```sh\n{}\n```\n", cmd_sh_latest(self)));
        }
        if selection.has_windows {
            if both_families {
                out.push_str(&format!(
                    "\n#### Windows\n\n```sh\n{}\n```\n",
                    cmd_ps_latest(self)
                ));
            } else {
                out.push_str(&format!("\n```sh\n{}\n```\n", cmd_ps_latest(self)));
            }
        }
        out.push_str(&format!(
            "\n### Pin this release (v{})\n",
            version_example(self)
        ));
        if selection.has_unix {
            if let Some(heading) = &unix_heading {
                out.push_str(&format!("\n#### {heading}\n"));
            }
            out.push_str(&format!("\n```sh\n{}\n```\n", cmd_sh_pinned(self)));
        }
        if selection.has_windows {
            if both_families {
                out.push_str(&format!(
                    "\n#### Windows\n\n```sh\n{}\n```\n",
                    cmd_ps_pinned(self)
                ));
            } else {
                out.push_str(&format!("\n```sh\n{}\n```\n", cmd_ps_pinned(self)));
            }
        }
        if !self.cargo_installs.is_empty() {
            out.push_str(&format!(
                "\n### Install with Cargo\n\n```sh\n{}\n```\n",
                cmd_cargo_installs(self)
            ));
        }
        Ok(out)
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
                     align release_targets with the installer or drop release_installer_variant",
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

/// The non-Windows variant subheading text for a selection:
/// the families in first-seen order (`Linux`, `macOS`, or
/// `Linux and macOS`).
fn family_heading(unix_families: &[&str]) -> String {
    match unix_families {
        [] => String::new(),
        [only] => (*only).to_string(),
        [first, second] => format!("{first} and {second}"),
        many => many.join(", "),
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
        "(export VERSION=v{version}; curl -fsSL {}/v{version}/install.sh | bash)",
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
        "powershell -c \"Set-Item Env:VERSION v{version}; (irm {}/v{version}/install.ps1) | iex\"",
        cfg.tag_base.trim_end_matches('/')
    )
}

/// The exact-version `cargo install` lines, one per configured
/// package, in the `@` shorthand the README install block
/// already uses. Empty renders nothing (the caller gates on
/// non-emptiness, validation proves every pair well-shaped).
fn cmd_cargo_installs(cfg: &InstallerConfig) -> String {
    cfg.cargo_installs
        .iter()
        .map(|(package, version)| format!("cargo install {package}@{version}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn substitute(template: &str, cfg: &InstallerConfig) -> Result<String> {
    let substituted = template
        .replace(TOKEN_CMD_SH_LATEST, &cmd_sh_latest(cfg))
        .replace(TOKEN_CMD_SH_PINNED, &cmd_sh_pinned(cfg))
        .replace(TOKEN_CMD_PS_LATEST, &cmd_ps_latest(cfg))
        .replace(TOKEN_CMD_PS_PINNED, &cmd_ps_pinned(cfg))
        .replace(TOKEN_LATEST_BASE, cfg.latest_base.trim_end_matches('/'))
        .replace(TOKEN_TAG_BASE, cfg.tag_base.trim_end_matches('/'))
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

/// Write [`INSTALL_MD`] for `cfg` into
/// `out_dir`, creating it when absent. Refuses to overwrite an
/// existing file: the name is generated beside the scripts, so
/// a colliding staged asset must fail the leg instead of being
/// silently replaced. Returns the path.
pub fn write_install_instructions(
    cfg: &InstallerConfig,
    triples: &[&str],
    out_dir: &GuardedPath,
) -> Result<GuardedPath> {
    let instructions = cfg.render_install_instructions(triples)?;
    let resolver = PathResolver::new_guarded(out_dir.clone(), out_dir.clone())
        .context("installer instructions resolver")?;
    resolver
        .create_dir_all(out_dir)
        .with_context(|| format!("create installer instructions dir {}", out_dir.display()))?;
    let path = out_dir
        .join(INSTALL_MD)
        .with_context(|| format!("resolve installer instructions file {INSTALL_MD}"))?;
    if path.exists() {
        bail!(
            "refusing to overwrite existing installer instructions {}: \
             remove the colliding staged file first",
            path.display()
        );
    }
    resolver
        .write_file(&path, instructions.as_bytes())
        .with_context(|| format!("write installer instructions {}", path.display()))?;
    Ok(path)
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
    fn oxdock_variant_requires_the_oxdock_product_and_a_pinned_version() {
        let mut cfg = oxdock();
        cfg.product = "demo".to_string();
        let err = cfg.validate().expect_err("non-oxdock product");
        assert!(format!("{err:#}").contains("only ships product 'oxdock'"));

        let mut cfg = oxdock();
        cfg.pinned_version = None;
        let err = cfg.validate().expect_err("missing pinned version");
        assert!(format!("{err:#}").contains("needs a pinned version"));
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
        // header example shows it instead of the placeholder.
        let mut cfg = generic();
        cfg.pinned_version = Some("2.0.0".to_string());
        cfg.validate().expect("generic pinned version validates");
        let sh = cfg.render_sh().expect("generic renders");
        assert!(sh.contains("VERSION=v2.0.0"), "{sh}");
        assert!(sh.contains("/v2.0.0/install.sh"), "{sh}");
        let ps1 = cfg.render_ps1().expect("generic ps1 renders");
        assert!(
            ps1.contains("powershell -c \"Set-Item Env:VERSION v2.0.0;"),
            "{ps1}"
        );
    }

    #[test]
    fn generic_render_bakes_bases_and_product_without_leftovers() {
        let cfg = generic();
        let sh = cfg.render_sh().expect("sh renders");
        assert!(
            sh.contains("LATEST_BASE='https://example.com/demo/releases/latest/download'"),
            "{sh}"
        );
        assert!(
            sh.contains("TAG_BASE='https://example.com/demo/releases/download'"),
            "{sh}"
        );
        assert!(sh.contains("PRODUCT='demo'"), "{sh}");
        assert!(sh.contains("$TAG_BASE/$VERSION"), "{sh}");
        assert!(!sh.contains("github.com"), "no host may be assumed: {sh}");
        assert!(!sh.contains(TOKEN_PREFIX), "leftover token in sh");

        let ps1 = cfg.render_ps1().expect("ps1 renders");
        assert!(
            ps1.contains("$LatestBase = 'https://example.com/demo/releases/latest/download'"),
            "{ps1}"
        );
        assert!(ps1.contains("$Product = 'demo'"), "{ps1}");
        assert!(
            ps1.contains(
                "powershell -c \"(irm https://example.com/demo/releases/latest/download/install.ps1) | iex\""
            ),
            "{ps1}"
        );
        assert!(
            ps1.contains(
                "powershell -c \"Set-Item Env:VERSION v1.2.3; (irm https://example.com/demo/releases/download/v1.2.3/install.ps1) | iex\""
            ),
            "{ps1}"
        );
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
                "LATEST_BASE='https://github.com/jzombie/rust-oxdock/releases/latest/download'"
            ),
            "{sh}"
        );
        assert!(sh.contains("VERSION=v9.9.9-test"), "{sh}");
        assert!(!sh.contains(TOKEN_PREFIX), "leftover token in sh");

        let ps1 = cfg.render_ps1().expect("ps1 renders");
        assert!(ps1.contains("v9.9.9-test"), "{ps1}");
        assert!(
            ps1.contains("powershell -c \"Set-Item Env:VERSION v9.9.9-test;"),
            "{ps1}"
        );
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
            pinned_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            cargo_installs: Vec::new(),
        };
        for (name, rendered, _) in cfg.assets().expect("assets") {
            let committed = resolver
                .read_to_string(&root.join(name).expect("root asset path"))
                .unwrap_or_else(|err| panic!("read committed {name}: {err:#}"));
            assert_eq!(
                rendered,
                committed,
                "{name} drifted from the crate templates: regenerate with \
                 `cargo run -p oxdock-render` (rewrites the roots from the \
                 workspace manifest), or by hand with \
                 `cargo run -p oxdock-installer -- --product oxdock --variant oxdock \
                 --latest-base https://github.com/jzombie/rust-oxdock/releases/latest/download \
                 --tag-base https://github.com/jzombie/rust-oxdock/releases/download \
                 --pinned-version {} --out-dir <root>`",
                env!("CARGO_PKG_VERSION")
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
                "x86_64-pc-windows-msvc",
                "aarch64-pc-windows-msvc",
            ])
            .expect("mixed instructions render");
        let want = indoc::indoc! {r#"
            ## Install

            Install demo with the shell script installer. Supported platforms: Linux (x86_64), Linux (ARM64), macOS (ARM64), Windows (x86_64), Windows (ARM64).

            ### Latest release

            #### Linux and macOS

            ```sh
            curl -fsSL https://example.com/demo/releases/latest/download/install.sh | bash
            ```

            #### Windows

            ```sh
            powershell -c "(irm https://example.com/demo/releases/latest/download/install.ps1) | iex"
            ```

            ### Pin this release (v1.2.3)

            #### Linux and macOS

            ```sh
            (export VERSION=v1.2.3; curl -fsSL https://example.com/demo/releases/download/v1.2.3/install.sh | bash)
            ```

            #### Windows

            ```sh
            powershell -c "Set-Item Env:VERSION v1.2.3; (irm https://example.com/demo/releases/download/v1.2.3/install.ps1) | iex"
            ```
        "#};
        assert_eq!(instructions, want);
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
        assert_eq!(unix.matches("curl -fsSL ").count(), 2, "{unix}");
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
            windows.contains("Supported platforms: Windows (x86_64), Windows (ARM64)."),
            "duplicate triple labels once: {windows}"
        );
        assert_eq!(windows.matches("powershell -c \"").count(), 2, "{windows}");
        assert!(
            !windows.contains("curl") && !windows.contains("install.sh"),
            "windows-only instructions must not advertise Unix: {windows}"
        );
        // Single-family selections carry no platform
        // subheadings; a mixed selection labels every variant
        // under its section subheading, Windows included.
        assert!(!unix.contains("####"), "unix-only has no variants: {unix}");
        assert!(
            !windows.contains("####"),
            "windows-only has no variants: {windows}"
        );
        let both = generic()
            .render_install_instructions(&["x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"])
            .expect("mixed instructions render");
        assert_eq!(both.matches("#### ").count(), 4, "{both}");
        assert!(
            both.contains("### Pin this release (v1.2.3)\n\n#### Linux\n\n```sh\n(export VERSION="),
            "pinned Windows must nest under Pin, not peer it: {both}"
        );
        assert!(
            both.contains("### Latest release\n\n#### Linux\n\n```sh\ncurl"),
            "latest variants carry family subheadings: {both}"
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

        // Configured: one exact-version `@` line per package
        // in a single block after the pinned script blocks.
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
                "### Install with Cargo\n\n```sh\ncargo install demo@1.2.3\ncargo install demo-render@1.2.3\n```\n"
            ),
            "{with_cargo}"
        );
        assert!(
            with_cargo.find("cargo install demo").expect("cargo block")
                > with_cargo
                    .find("Set-Item Env:VERSION")
                    .expect("pinned ps block"),
            "cargo block follows the pinned blocks: {with_cargo}"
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
