use std::collections::HashMap;

use oxdock_diagnostics::{DiagnosticResult, Span};
use oxdock_parser::{
    GuardExpr, ModuleTable, ScopeFold, Step, StepImportKind, StepImportParts, StepKind, TypeTag,
};

use super::diagnostics as import_diag;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UnitId(pub u32);

impl UnitId {
    pub const ENTRY: UnitId = UnitId(0);

    /// Name of this unit in `eval_closure_missing` diagnostics.
    /// Single owner for the shape shared by retention keying and
    /// the dry-run target lookup.
    pub(crate) fn closure_missing_name(self) -> String {
        format!("unit {}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HostModId(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImportSiteId(pub u32);

/// Bit set over a unit's `ImportSiteId` values: one bit per site
/// index. Single owner for executed-import tracking (`TYPES()` /
/// `TYPE_DESCRIBE()` / `FUNCS()` / `FUNC_DESCRIBE()` filter the same
/// `ScopeGraph` through these bits). Dense, no hash lookups at
/// runtime.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportSiteSet {
    bits: Vec<u64>,
}

impl ImportSiteSet {
    pub fn new() -> Self {
        Self { bits: Vec::new() }
    }

    pub fn insert(&mut self, site: ImportSiteId) {
        let idx = site.0 as usize;
        let word = idx / 64;
        if self.bits.len() <= word {
            self.bits.resize(word + 1, 0);
        }
        self.bits[word] |= 1u64 << (idx % 64);
    }

    pub fn contains(&self, site: &ImportSiteId) -> bool {
        let idx = site.0 as usize;
        let word = idx / 64;
        self.bits
            .get(word)
            .is_some_and(|w| (w & (1u64 << (idx % 64))) != 0)
    }

    pub fn len(&self) -> usize {
        self.bits.iter().map(|w| w.count_ones() as usize).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = ImportSiteId> + '_ {
        self.bits.iter().enumerate().flat_map(|(word, bits)| {
            (0..64).filter_map(move |bit| {
                ((bits >> bit) & 1 == 1).then_some(ImportSiteId((word * 64 + bit) as u32))
            })
        })
    }
}

impl FromIterator<ImportSiteId> for ImportSiteSet {
    fn from_iter<I: IntoIterator<Item = ImportSiteId>>(iter: I) -> Self {
        let mut set = Self::new();
        for site in iter {
            set.insert(site);
        }
        set
    }
}

impl<'a> FromIterator<&'a ImportSiteId> for ImportSiteSet {
    fn from_iter<I: IntoIterator<Item = &'a ImportSiteId>>(iter: I) -> Self {
        let mut set = Self::new();
        for site in iter {
            set.insert(*site);
        }
        set
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportDirective {
    HostModule {
        host: String,
        span: Span,
    },
    HostTypes {
        host: String,
        alias: Option<String>,
        types: Vec<String>,
        span: Span,
    },
    FileFull {
        path: String,
        alias: String,
        span: Span,
    },
    FileHarvest {
        path: String,
        alias: Option<String>,
        funcs: Vec<String>,
        types: Vec<String>,
        span: Span,
    },
}

impl ImportDirective {
    /// Borrowed bare-module classifier: `IMPORT [MOD]` with no alias,
    /// funcs, or types. Thin core-level view over the parser-owned
    /// `StepKind::bare_module_marker` (the `StepKind` match arms live
    /// once there; the emptiness rule lives once in
    /// `is_bare_module_parts`), so walkers that only need the
    /// `HostModule` discriminant borrow here instead of building an
    /// owned directive through `lower` with dummy probes. Probe-free
    /// and zero-clone.
    pub fn host_module(kind: &StepKind) -> Option<&str> {
        kind.bare_module_marker()
    }

    pub fn lower(
        kind: &StepKind,
        span: Span,
        file_exists: bool,
        modules_contains: bool,
    ) -> Option<ImportDirective> {
        match kind {
            StepKind::ImportFile { path, alias } => Some(ImportDirective::FileFull {
                path: path.clone(),
                alias: alias.clone(),
                span,
            }),
            StepKind::ImportFuncs {
                path,
                alias,
                func_names,
                type_names,
            } => {
                if let Some(host) = Self::host_module(kind) {
                    return Some(ImportDirective::HostModule {
                        host: host.to_string(),
                        span,
                    });
                }
                if super::import::is_host_type_harvest_site(
                    file_exists,
                    modules_contains,
                    func_names,
                    type_names,
                ) {
                    return Some(ImportDirective::HostTypes {
                        host: path.clone(),
                        alias: alias.clone(),
                        types: type_names.clone(),
                        span,
                    });
                }
                Some(ImportDirective::FileHarvest {
                    path: path.clone(),
                    alias: alias.clone(),
                    funcs: func_names.clone(),
                    types: type_names.clone(),
                    span,
                })
            }
            _ => None,
        }
    }

    fn host(&self) -> Option<&str> {
        match self {
            ImportDirective::HostModule { host, .. } | ImportDirective::HostTypes { host, .. } => {
                Some(host)
            }
            ImportDirective::FileFull { .. } | ImportDirective::FileHarvest { .. } => None,
        }
    }

    /// Borrowed import path for every variant: host name for
    /// `HostModule` / `HostTypes`, file path for `FileFull` /
    /// `FileHarvest`. Single owner for the path projection, so bind
    /// frames and probe maps never restate the four-arm match.
    /// Probe-free and zero-clone.
    pub fn import_path(&self) -> &str {
        match self {
            ImportDirective::HostModule { host, .. } | ImportDirective::HostTypes { host, .. } => {
                host.as_str()
            }
            ImportDirective::FileFull { path, .. } | ImportDirective::FileHarvest { path, .. } => {
                path.as_str()
            }
        }
    }

    /// Borrowed file-import view: path plus whether the import inlines
    /// the whole body (`FileFull`) or nests harvest imports only
    /// (`FileHarvest`). Single owner for the file-vs-host split, so
    /// the compile-time defining loop and the dry-run target lookup
    /// never restate the variant match. Probe-free and zero-clone.
    pub fn as_file(&self) -> Option<DirectiveFile<'_>> {
        match self {
            ImportDirective::FileFull { path, .. } => Some(DirectiveFile {
                path,
                kind: StepImportKind::Full,
            }),
            ImportDirective::FileHarvest { path, .. } => Some(DirectiveFile {
                path,
                kind: StepImportKind::Harvest,
            }),
            ImportDirective::HostModule { .. } | ImportDirective::HostTypes { .. } => None,
        }
    }

    /// Span-ignoring structural equality: same variant with equal
    /// fields, so runtime executed directives match compile-time
    /// unit-top entries without span noise. Single owner for the
    /// comparison; `unit_top_cache_ready` is the only caller.
    pub(crate) fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (
                ImportDirective::HostModule { host, .. },
                ImportDirective::HostModule { host: h, .. },
            ) => host == h,
            (
                ImportDirective::HostTypes {
                    host, alias, types, ..
                },
                ImportDirective::HostTypes {
                    host: h,
                    alias: a,
                    types: t,
                    ..
                },
            ) => host == h && alias == a && types == t,
            (
                ImportDirective::FileFull { path, alias, .. },
                ImportDirective::FileFull {
                    path: p, alias: a, ..
                },
            ) => path == p && alias == a,
            (
                ImportDirective::FileHarvest {
                    path,
                    alias,
                    funcs,
                    types,
                    ..
                },
                ImportDirective::FileHarvest {
                    path: p,
                    alias: a,
                    funcs: f,
                    types: t,
                    ..
                },
            ) => path == p && alias == a && funcs == f && types == t,
            _ => false,
        }
    }

    /// Any `TYPE` harvest projection: the single owner for the
    /// non-empty-types rule, alias-agnostic, so merge scans read one
    /// spelling instead of restating the file-vs-host match. File and
    /// host variants stay distinct; every other directive projects
    /// to `None`.
    pub fn type_harvest(&self) -> Option<TypeHarvestSite<'_>> {
        match self {
            ImportDirective::FileHarvest {
                path, alias, types, ..
            } if !types.is_empty() => Some(TypeHarvestSite::File {
                path: path.as_str(),
                alias: alias.as_deref(),
                types: types.as_slice(),
            }),
            ImportDirective::HostTypes {
                host, alias, types, ..
            } if !types.is_empty() => Some(TypeHarvestSite::Host {
                host: host.as_str(),
                alias: alias.as_deref(),
                types: types.as_slice(),
            }),
            ImportDirective::FileFull { .. }
            | ImportDirective::HostModule { .. }
            | ImportDirective::FileHarvest { .. }
            | ImportDirective::HostTypes { .. } => None,
        }
    }

    /// Bare `TYPE` harvest projection: alias-free non-empty-types
    /// (`is_bare_type_harvest_parts`), delegating through
    /// [`ImportDirective::type_harvest`] so the file-vs-host match
    /// lives once. Harvest-order scans and harvest-request collection
    /// read this; merge scans read `type_harvest` directly.
    pub fn bare_type_harvest(&self) -> Option<BareHarvestSite<'_>> {
        match self.type_harvest() {
            Some(TypeHarvestSite::File { path, alias, types })
                if oxdock_parser::is_bare_type_harvest_parts(alias, types) =>
            {
                Some(BareHarvestSite::File { path, types })
            }
            Some(TypeHarvestSite::Host { host, alias, types })
                if oxdock_parser::is_bare_type_harvest_parts(alias, types) =>
            {
                Some(BareHarvestSite::Host { host, types })
            }
            _ => None,
        }
    }

    /// Bare `FUNC` harvest projection: alias-free non-empty-funcs
    /// (`is_bare_func_harvest_parts`), the single owner for the
    /// bare-func shape, so the static func-edge scan and the
    /// retained-closure func recording read one spelling instead of
    /// restating the `alias: None` plus non-empty-`funcs` match.
    /// Only `FileHarvest` carries funcs (host func harvests arrive
    /// as file-shaped sites filtered by the host map at each call
    /// site); every other directive projects to `None`.
    pub fn bare_func_harvest(&self) -> Option<BareFuncHarvest<'_>> {
        match self {
            ImportDirective::FileHarvest {
                path, alias, funcs, ..
            } if oxdock_parser::is_bare_func_harvest_parts(alias.as_deref(), funcs) => {
                Some(BareFuncHarvest {
                    path: path.as_str(),
                    funcs: funcs.as_slice(),
                })
            }
            ImportDirective::FileFull { .. }
            | ImportDirective::HostModule { .. }
            | ImportDirective::FileHarvest { .. }
            | ImportDirective::HostTypes { .. } => None,
        }
    }
}

/// One bare `FUNC` harvest site as projected by
/// [`ImportDirective::bare_func_harvest`]: borrowed path plus the
/// harvested func names. Named struct, never a positional tuple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BareFuncHarvest<'a> {
    pub path: &'a str,
    pub funcs: &'a [String],
}

/// One bare `TYPE` harvest site as projected by
/// [`ImportDirective::bare_type_harvest`]: struct variants only, never
/// positional tuples, mirroring `TypeHarvestOrigin`'s file-vs-host split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BareHarvestSite<'a> {
    File { path: &'a str, types: &'a [String] },
    Host { host: &'a str, types: &'a [String] },
}

impl BareHarvestSite<'_> {
    /// Harvested type names, variant-independent: order scans read
    /// through here instead of matching file-vs-host twice.
    pub fn types(&self) -> &[String] {
        match self {
            BareHarvestSite::File { types, .. } | BareHarvestSite::Host { types, .. } => types,
        }
    }
}

/// One `TYPE` harvest site as projected by
/// [`ImportDirective::type_harvest`]: alias-agnostic non-empty types,
/// struct variants only, never positional tuples. Merge scans read
/// this; [`BareHarvestSite`] is the alias-free view derived from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeHarvestSite<'a> {
    File {
        path: &'a str,
        alias: Option<&'a str>,
        types: &'a [String],
    },
    Host {
        host: &'a str,
        alias: Option<&'a str>,
        types: &'a [String],
    },
}

impl TypeHarvestSite<'_> {
    /// Harvest alias, variant-independent: qualifier gates read
    /// through here instead of matching file-vs-host twice.
    pub fn alias(&self) -> Option<&str> {
        match self {
            TypeHarvestSite::File { alias, .. } | TypeHarvestSite::Host { alias, .. } => *alias,
        }
    }

    /// Harvested type names, variant-independent: qualifier gates read
    /// through here instead of matching file-vs-host twice.
    pub fn types(&self) -> &[String] {
        match self {
            TypeHarvestSite::File { types, .. } | TypeHarvestSite::Host { types, .. } => types,
        }
    }
}

/// One file import as projected by [`ImportDirective::as_file`]:
/// borrowed path plus the parser-owned semantic import mode
/// (`Full` inlines the whole body, `Harvest` nests harvest imports
/// only). The mode enum lives once in the parser beside the
/// `StepKind` shape it classifies, so core never restates it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectiveFile<'a> {
    pub path: &'a str,
    pub kind: StepImportKind,
}

/// Structural key for one runtime import: mirrors
/// `ImportDirective::lower` field for field (spans excluded), so
/// execution maps an executed `IMPORT` step back to its
/// compile-time `ImportSiteId`. Call sites construct the variant
/// matching the branch taken, so no probe is restated at record
/// time. Single owner for the lowering mirror.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ImportSiteKey {
    HostModule {
        host: String,
    },
    HostTypes {
        host: String,
        alias: Option<String>,
        types: Vec<String>,
    },
    FileFull {
        path: String,
        alias: String,
    },
    FileHarvest {
        path: String,
        alias: Option<String>,
        funcs: Vec<String>,
        types: Vec<String>,
    },
}

fn site_key_matches(directive: &ImportDirective, key: &ImportSiteKey) -> bool {
    match (directive, key) {
        (ImportDirective::HostModule { host, .. }, ImportSiteKey::HostModule { host: h }) => {
            host == h
        }
        (
            ImportDirective::HostTypes {
                host, alias, types, ..
            },
            ImportSiteKey::HostTypes {
                host: h,
                alias: a,
                types: t,
            },
        ) => host == h && alias == a && types == t,
        (
            ImportDirective::FileFull { path, alias, .. },
            ImportSiteKey::FileFull { path: p, alias: a },
        ) => path == p && alias == a,
        (
            ImportDirective::FileHarvest {
                path,
                alias,
                funcs,
                types,
                ..
            },
            ImportSiteKey::FileHarvest {
                path: p,
                alias: a,
                funcs: f,
                types: t,
            },
        ) => path == p && alias == a && funcs == f && types == t,
        _ => false,
    }
}

/// First site in `directives` whose directive structurally matches
/// `key` and whose `is_unit_top` matches `unit_top`. First-wins is
/// observationally sufficient: duplicate imports expose identical
/// names, and the executed-set container (unit-top vs live frame)
/// carries the scoping, never the site identity.
pub(crate) fn find_import_site(
    directives: &[SitedDirective],
    key: &ImportSiteKey,
    unit_top: bool,
) -> Option<ImportSiteId> {
    directives
        .iter()
        .filter(|sited| sited.is_unit_top == unit_top)
        .find(|sited| site_key_matches(&sited.directive, key))
        .map(|sited| sited.site)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitedDirective {
    pub unit: UnitId,
    pub site: ImportSiteId,
    pub step_idx: usize,
    pub is_unit_top: bool,
    pub guard: Option<GuardExpr>,
    pub directive: ImportDirective,
    /// Resolved defining file key for file imports (`FileFull` /
    /// `FileHarvest`): `Some` when the path resolves to a closure
    /// file, `None` for host directives or unresolvable paths (host
    /// fallback). Computed once in `compile_closure` so runtime
    /// alias projection never re-resolves paths.
    pub defining: Option<String>,
}

/// One conservative import site: every `IMPORT` the builder recorded,
/// live or dead, unit-top or nested, with its compile-once defining
/// file key. Validation-only retention: `merge_harvests_in` and
/// `collect_func_harvest_edges` check dead and nested harvests like
/// expansion does, so they read this recording instead of re-walking
/// blocks. Carries no `ImportSiteId`: live numbering stays dense on
/// `SitedDirective`, and this vec never feeds bitsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConservativeSite {
    pub directive: ImportDirective,
    pub defining: Option<String>,
}

/// One lowered import site with explicit liveness: dead-guarded
/// sites record with `live: false` instead of being pruned during
/// collection, so live consumers filter and conservative consumers
/// read every site from one recording.
pub(crate) struct CollectedSite {
    pub directive: ImportDirective,
    pub step_idx: usize,
    pub is_unit_top: bool,
    pub guard: Option<GuardExpr>,
    pub live: bool,
}

/// Test-only import lowering: production harvest order reads the
/// compiled `SitedDirective`s through `unit_ordered_harvests`, so
/// only single-file probes and unit tests lower here.
#[cfg(test)]
pub(crate) fn lower_imports(
    lowered: &[LoweredStep],
    table: &ModuleTable,
    mut probe_file: impl FnMut(&str) -> bool,
) -> Vec<(
    ImportDirective,
    usize,
    bool,
    Option<oxdock_parser::GuardExpr>,
)> {
    let mut out = Vec::new();
    for site in collect_sites(lowered, table, &mut probe_file) {
        if site.live {
            out.push((site.directive, site.step_idx, site.is_unit_top, site.guard));
        }
    }
    out
}

pub(crate) fn lowered_leaf_count(nodes: &[LoweredStep]) -> usize {
    nodes
        .iter()
        .map(|node| match node {
            LoweredStep::Leaf(_) => 1,
            LoweredStep::Block { body, .. } => lowered_leaf_count(body),
        })
        .sum()
}

/// Single recording owner behind `lower_imports` and the builder's
/// conservative retention: every `IMPORT` site in walk order
/// with its liveness, never pruned. Dead blocks are entered and
/// their leaves record with `live: false`, so later `step_idx`
/// values stay aligned with the raw indices
/// `unit_earliest_calls` compares against. `lower_blocks` never
/// emits guarded blocks today, so dead-block nesting fires only
/// for synthetic trees (pinned below); without recording them a
/// future guarded emission would skew every later index fail-open.
pub(crate) fn collect_sites(
    lowered: &[LoweredStep],
    table: &ModuleTable,
    mut probe_file: impl FnMut(&str) -> bool,
) -> Vec<CollectedSite> {
    let mut out = Vec::new();
    let mut idx = 0usize;
    collect_imports(
        lowered,
        table,
        &mut probe_file,
        &mut idx,
        false,
        true,
        &mut out,
    );
    out
}

fn collect_imports(
    lowered: &[LoweredStep],
    table: &ModuleTable,
    probe_file: &mut impl FnMut(&str) -> bool,
    idx: &mut usize,
    in_block: bool,
    live_above: bool,
    out: &mut Vec<CollectedSite>,
) {
    for node in lowered {
        match node {
            LoweredStep::Block { body, guard, .. } => {
                let live_below =
                    live_above && guard.as_ref().is_none_or(oxdock_parser::guard_satisfiable);
                collect_imports(body, table, probe_file, idx, true, live_below, out);
            }
            LoweredStep::Leaf(step) => {
                let at = *idx;
                *idx += 1;
                let live_here = live_above
                    && step
                        .guard
                        .as_ref()
                        .is_none_or(oxdock_parser::guard_satisfiable);
                // Structured interiors (`IF` arms, loops, `FUNC`
                // bodies) hold live imports too: they execute when
                // the body runs, so the closure tracks them as
                // non-unit-top sites. A throwaway counter keeps the
                // unit-top leaf sequence aligned with the call graph;
                // non-unit-top sites never compare step indices.
                for nested_lowered in lowered_children(&step.kind) {
                    let mut nested = 0usize;
                    collect_imports(
                        &nested_lowered,
                        table,
                        probe_file,
                        &mut nested,
                        true,
                        live_here,
                        out,
                    );
                }
                // Single path owner: `StepKind::import_path` decides
                // which leaves carry a path, then `lower` decides
                // file-vs-host-vs-bare. `ImportFile` ignores the host
                // probe by construction, so reading it uniformly here
                // cannot change classification.
                let Some(path) = step.kind.import_path() else {
                    continue;
                };
                let file_exists = probe_file(path);
                let modules_contains = table.modules.contains_key(path);
                if let Some(directive) =
                    ImportDirective::lower(&step.kind, step.span(), file_exists, modules_contains)
                {
                    out.push(CollectedSite {
                        directive,
                        step_idx: at,
                        is_unit_top: !in_block,
                        guard: step.guard.clone(),
                        live: live_here,
                    });
                }
            }
        }
    }
}

/// Test-only numbering owner: tests compile directives through the
/// same `lower_imports` owner without a builder (no files exist, so
/// bare markers stay file-shaped). Production numbering lives
/// inline in `ClosureBuilder::finish`, which pairs each dense site
/// with its resolved defining key.
#[cfg(test)]
pub(crate) fn with_sites(
    unit: UnitId,
    directives: Vec<(
        ImportDirective,
        usize,
        bool,
        Option<oxdock_parser::GuardExpr>,
    )>,
) -> Vec<SitedDirective> {
    // Every input comes from the live-filtered `lower_imports` walk,
    // so every emitted site is live by construction.
    directives
        .into_iter()
        .enumerate()
        .map(
            |(idx, (directive, step_idx, is_unit_top, guard))| SitedDirective {
                unit,
                site: ImportSiteId(idx as u32),
                step_idx,
                is_unit_top,
                guard,
                directive,
                defining: None,
            },
        )
        .collect()
}

fn assign_host_mods(directives: &HashMap<UnitId, Vec<SitedDirective>>) -> Vec<(String, HostModId)> {
    let mut units: Vec<UnitId> = directives.keys().copied().collect();
    units.sort_by_key(|unit| unit.0);
    let mut hosts: Vec<(String, HostModId)> = Vec::new();
    for unit in units {
        for sited in &directives[&unit] {
            if let Some(name) = sited.directive.host()
                && !hosts.iter().any(|(h, _)| h == name)
            {
                hosts.push((name.to_string(), HostModId(hosts.len() as u16)));
            }
        }
    }
    hosts
}

#[derive(Debug, Clone)]
pub enum LoweredStep {
    Leaf(Box<Step>),
    Block {
        guard: Option<GuardExpr>,
        body: Vec<LoweredStep>,
        site: super::type_binder::DefSite,
    },
}

/// Folded block opener: the guard pushed with the scope-enter
/// marker plus the opening step's site. Named (never a bare tuple)
/// so guard and site cannot transpose at the lower time.
#[derive(Debug, Clone)]
struct BlockMeta {
    guard: Option<GuardExpr>,
    site: super::type_binder::DefSite,
}

/// Flat-marker top-level steps: thin wrapper over the parser-owned
/// fold (`oxdock_parser::flat_top_level_steps` is the single owner
/// for the import pre-pass depth arithmetic). Add-enter, test zero,
/// then sub-exit, so a single-step block reads nested while the
/// following sibling restores zero, and an unclosed tail stays
/// non-top-level. Excess closes clamp at zero.
pub(crate) fn flat_top_level_steps(steps: &[Step]) -> impl Iterator<Item = &Step> {
    oxdock_parser::flat_top_level_steps(steps)
}

pub fn lower_blocks(steps: &[Step]) -> Vec<LoweredStep> {
    use super::type_binder::DefSite;
    let mut stack: Vec<Vec<LoweredStep>> = vec![Vec::new()];
    let mut block_meta: Vec<BlockMeta> = Vec::new();
    for event in oxdock_parser::fold_scope(steps) {
        match event {
            ScopeFold::Enter { line, col } => {
                stack.push(Vec::new());
                block_meta.push(BlockMeta {
                    guard: None,
                    site: DefSite::new(line, col),
                });
            }
            ScopeFold::Leaf(step) => {
                let mut leaf = step.clone();
                leaf.clear_scope_markers();
                if let Some(top) = stack.last_mut() {
                    top.push(LoweredStep::Leaf(Box::new(leaf)));
                }
            }
            ScopeFold::Exit => {
                if stack.len() <= 1 {
                    continue;
                }
                let body = stack.pop().unwrap_or_default();
                let meta = block_meta.pop().unwrap_or(BlockMeta {
                    guard: None,
                    site: DefSite::unknown(),
                });
                let block = LoweredStep::Block {
                    guard: meta.guard,
                    body,
                    site: meta.site,
                };
                if let Some(top) = stack.last_mut() {
                    top.push(block);
                }
            }
        }
    }
    stack.pop().unwrap_or_default()
}

/// Folded nested bodies of one leaf: every structured interior
/// (`IF` arms, loops, `FUNC`) folds markers through `lower_blocks`
/// here, so collection, body scopes, and dry-run share one lowering.
/// Lazy with the empty-slice skip, so empty arms never allocate and
/// sibling arms past a failing `?` never lower.
pub(crate) fn lowered_children(kind: &StepKind) -> impl Iterator<Item = Vec<LoweredStep>> + '_ {
    super::import::child_bodies(kind)
        .into_iter()
        .filter(|body| !body.is_empty())
        .map(lower_blocks)
}

#[derive(Debug, Clone, Default)]
pub struct ClosureGraph {
    pub files: Vec<super::import::ClosureFile>,
    pub exports: Vec<String>,
    pub directives: HashMap<UnitId, Vec<SitedDirective>>,
    pub host_mods: Vec<(String, HostModId)>,
    pub blocks: HashMap<UnitId, Vec<LoweredStep>>,
    pub scopes: HashMap<UnitId, super::type_binder::ScopeGraph>,
    pub calls: HashMap<UnitId, super::type_binder::CallGraph>,
    pub visible: HashMap<UnitId, HashMap<String, ImportSiteSet>>,
    pub func_sigs: HashMap<UnitId, Vec<super::type_binder::BoundFuncSig>>,
    pub binds: HashMap<UnitId, Vec<super::type_binder::BoundBind>>,
    pub bound_exprs: HashMap<UnitId, Vec<super::type_binder::BoundVarRef>>,
    pub return_proofs: HashMap<UnitId, Vec<super::type_binder::FuncReturnProof>>,
}

impl ClosureGraph {
    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// What `ClosureBuilder::build` returns: the transitive file closure
/// plus the folded blocks, the live-filtered defining-resolved
/// directives every downstream table reads, and the conservative
/// recording (live and dead) validation checks.
pub(crate) struct BuiltClosure {
    pub files: Vec<super::import::ClosureFile>,
    pub blocks: HashMap<UnitId, Vec<LoweredStep>>,
    pub directives: HashMap<UnitId, Vec<SitedDirective>>,
    pub conservative: HashMap<UnitId, Vec<ConservativeSite>>,
}

/// How deep one loaded unit walks for further imports: full units
/// recurse into nested bodies, harvest-loaded units stay top-level.
/// Single owner for load reachability now that the expansion walk
/// lives in the builder.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LoadMode {
    Full,
    TopOnly,
}

/// Single owner for closure construction: unit loading, block
/// folding, directive lowering, host-harvest validation, and
/// defining resolution in one build. The load walk keeps the old
/// expansion traversal and probe discipline; then every loaded unit
/// lowers once through `collect_sites`, so live consumers filter
/// and conservative consumers read the same recording.
pub(crate) struct ClosureBuilder<'a, P: oxdock_process::ProcessManager> {
    state: &'a mut super::state::ExecState<P>,
    table: ModuleTable,
    base: oxdock_fs::GuardedPath,
    stack: Vec<oxdock_fs::GuardedPath>,
    files: Vec<super::import::ClosureFile>,
    blocks: HashMap<UnitId, Vec<LoweredStep>>,
    collected: HashMap<UnitId, Vec<CollectedSite>>,
}

impl<'a, P: oxdock_process::ProcessManager> ClosureBuilder<'a, P> {
    pub(crate) fn build(
        state: &'a mut super::state::ExecState<P>,
        steps: &[Step],
    ) -> DiagnosticResult<BuiltClosure> {
        let table = state.module_table.clone();
        let base = super::import::import_base(state);
        let mut builder = ClosureBuilder {
            state,
            table,
            base: base.clone(),
            stack: Vec::new(),
            files: Vec::new(),
            blocks: HashMap::new(),
            collected: HashMap::new(),
        };
        builder.load_unit(steps, &base, LoadMode::Full)?;
        builder.lower_all(steps);
        check_host_harvests(&builder.collected, &builder.state.type_env)?;
        Ok(builder.finish())
    }

    fn load_unit(
        &mut self,
        steps: &[Step],
        dir: &oxdock_fs::GuardedPath,
        mode: LoadMode,
    ) -> DiagnosticResult<()> {
        for step in steps {
            self.load_kind(&step.kind, step.span(), dir, mode)?;
        }
        Ok(())
    }

    /// One kind's expansion: the leaf check, then the boxed descent,
    /// then the Full-mode body walk. Single recursion owner for every
    /// import shape the runtime can execute, so no spelling bypasses
    /// retention: direct leaves record via `load_import_parts`;
    /// `WithIo` commands and capture payloads (plus their stackings,
    /// such as `WITH_IO [stdin=$p] IMPORT ...`) reach the same leaf
    /// check through the parser-owned `walk_boxed_kinds` descent; step
    /// bodies plus inline expression blocks (which the `child_bodies`
    /// owner already covers, including `Expr::Block` interiors) walk
    /// under `LoadMode::Full` exactly like the old walk. `Timeout`
    /// bodies ride the `child_bodies` leg (the boxed owner never
    /// visits them); harvest-loaded files keep the existing `TopOnly`
    /// boundary. Recursed inside the walker (which takes `FnMut`
    /// without `Result`), so the first expansion failure stashes and
    /// returns after the walk.
    fn load_kind(
        &mut self,
        kind: &StepKind,
        span: Span,
        dir: &oxdock_fs::GuardedPath,
        mode: LoadMode,
    ) -> DiagnosticResult<()> {
        self.load_import_parts(kind, span.clone(), dir)?;
        let mut boxed_err: Option<oxdock_diagnostics::Diagnostic> = None;
        kind.walk_boxed_kinds(&mut |inner| {
            if boxed_err.is_none()
                && let Err(e) = self.load_kind(inner, span.clone(), dir, mode)
            {
                boxed_err = Some(e);
            }
        });
        if let Some(e) = boxed_err {
            return Err(e);
        }
        if mode == LoadMode::Full {
            for body in super::import::child_bodies(kind) {
                self.load_unit(body, dir, LoadMode::Full)?;
            }
        }
        Ok(())
    }

    /// One import leaf's expansion: probe, classify through the
    /// single `ImportDirective::lower` owner, record the site, and
    /// recurse into the loaded body. Reached for every kind through
    /// `load_kind` (which early-returns here on non-import kinds),
    /// so direct, wrapped, and capture-position leaves expand
    /// identically.
    fn load_import_parts(
        &mut self,
        kind: &StepKind,
        span: Span,
        dir: &oxdock_fs::GuardedPath,
    ) -> DiagnosticResult<()> {
        let Some(parts) = kind.import_parts() else {
            return Ok(());
        };
        let (file_exists, modules_contains) = match parts.kind {
            StepImportKind::Full => (false, false),
            StepImportKind::Harvest => (
                super::import::top_level_file_exists(&*self.state, dir, &self.stack, parts.path),
                self.table.modules.contains_key(parts.path),
            ),
        };
        match ImportDirective::lower(kind, span, file_exists, modules_contains) {
            Some(ImportDirective::FileFull { path, alias, .. }) => {
                let target = super::import::expand_load(&mut *self.state, dir, &self.stack, &path)?;
                super::import::record_site(
                    &mut self.files,
                    &target,
                    path,
                    super::import::ClosureSite {
                        alias: Some(alias),
                        func_names: None,
                        type_names: None,
                    },
                );
                let body = std::sync::Arc::clone(&target.body);
                let nested = target.nested.clone();
                self.stack.push(target.resolved);
                self.load_unit(&body, &nested, LoadMode::Full)?;
                self.stack.pop();
            }
            Some(ImportDirective::HostModule { .. }) => {}
            Some(ImportDirective::HostTypes { host, types, .. }) => {
                check_host_harvest_types(&self.state.type_env, &host, &types)?;
            }
            Some(ImportDirective::FileHarvest {
                path,
                alias,
                funcs,
                types,
                ..
            }) => {
                let target = super::import::expand_load(&mut *self.state, dir, &self.stack, &path)?;
                super::import::record_site(
                    &mut self.files,
                    &target,
                    path,
                    super::import::ClosureSite {
                        alias,
                        func_names: Some(funcs),
                        type_names: Some(types),
                    },
                );
                let body = std::sync::Arc::clone(&target.body);
                let nested = target.nested.clone();
                self.stack.push(target.resolved);
                self.load_unit(&body, &nested, LoadMode::TopOnly)?;
                self.stack.pop();
            }
            None => {}
        }
        Ok(())
    }

    fn lower_all(&mut self, steps: &[Step]) {
        let state = &*self.state;
        let table = &self.table;
        let base = &self.base;
        let entry = lower_blocks(steps);
        let entry_collected = collect_sites(&entry, table, |path| {
            super::import::top_level_file_exists(state, base, &[], path)
        });
        self.blocks.insert(UnitId::ENTRY, entry);
        self.collected.insert(UnitId::ENTRY, entry_collected);
        for (idx, file) in self.files.iter().enumerate() {
            let unit = UnitId((idx as u32).saturating_add(1));
            let dir = &file.dir;
            let lowered = lower_blocks(&file.steps);
            let collected = collect_sites(&lowered, table, |path| {
                super::import::top_level_file_exists(state, dir, std::slice::from_ref(dir), path)
            });
            self.blocks.insert(unit, lowered);
            self.collected.insert(unit, collected);
        }
    }

    /// Compile-once file-key resolution for alias projection: every
    /// `FileFull` / `FileHarvest` site records its defining file
    /// key now, so runtime never re-resolves paths. Host directives
    /// and unresolvable paths keep `None` (host fallback at read
    /// time). Live sites feed dense `SitedDirective` numbering like
    /// the old pruned walk; every site (live and dead) feeds the
    /// conservative recording validation checks.
    fn finish(mut self) -> BuiltClosure {
        let entry_parent = self
            .state
            .entry_file
            .as_ref()
            .and_then(|entry| entry.parent());
        let mut directives: HashMap<UnitId, Vec<SitedDirective>> = HashMap::new();
        let mut conservative: HashMap<UnitId, Vec<ConservativeSite>> = HashMap::new();
        let mut units: Vec<UnitId> = self.collected.keys().copied().collect();
        units.sort_by_key(|unit| unit.0);
        for unit in units {
            let (dir, is_entry): (&oxdock_fs::GuardedPath, bool) = if unit == UnitId::ENTRY {
                (&self.base, true)
            } else {
                match self.files.get(unit.0 as usize - 1) {
                    Some(file) => (&file.dir, false),
                    None => continue,
                }
            };
            // Single resolve per site: the conservative recording keeps
            // every defining key; live sites reuse the same key in
            // their dense `SitedDirective` (numbered in walk order, no
            // second probe pass). Dead sites move without cloning.
            let mut sited: Vec<SitedDirective> = Vec::new();
            let mut all: Vec<ConservativeSite> = Vec::new();
            for site in self.collected.remove(&unit).unwrap_or_default() {
                let defining = site.directive.as_file().and_then(|file| {
                    super::import::resolve_static_top_level(
                        entry_parent.as_ref(),
                        dir,
                        &self.files,
                        file.path,
                        is_entry,
                    )
                });
                if site.live {
                    all.push(ConservativeSite {
                        directive: site.directive.clone(),
                        defining: defining.clone(),
                    });
                    sited.push(SitedDirective {
                        unit,
                        site: ImportSiteId(sited.len() as u32),
                        step_idx: site.step_idx,
                        is_unit_top: site.is_unit_top,
                        guard: site.guard,
                        directive: site.directive,
                        defining,
                    });
                } else {
                    all.push(ConservativeSite {
                        directive: site.directive,
                        defining,
                    });
                }
            }
            directives.insert(unit, sited);
            conservative.insert(unit, all);
        }
        BuiltClosure {
            files: self.files,
            blocks: self.blocks,
            directives,
            conservative,
        }
    }
}

/// Single check for one host harvest: the named types must all be
/// owned by the host module. Single owner behind the inline load
/// check, the post-lowering sweep, and static validation, so all
/// three fail with one key.
pub(super) fn check_host_harvest_types(
    type_env: &super::state::TypeSnapshot,
    host: &str,
    types: &[String],
) -> DiagnosticResult<()> {
    if let Some(missing) = type_env.missing_host_harvest(host, types) {
        return Err(import_diag::import_unknown_type(host, &missing, None));
    }
    Ok(())
}

/// Single owner for build-time host-harvest validation: every
/// `HostTypes` site names types its host module must own. Dead and
/// nested sites check too, like the old expansion walk, so the later
/// conservative validation can only agree.
fn check_host_harvests(
    collected: &HashMap<UnitId, Vec<CollectedSite>>,
    type_env: &super::state::TypeSnapshot,
) -> DiagnosticResult<()> {
    let mut units: Vec<UnitId> = collected.keys().copied().collect();
    units.sort_by_key(|unit| unit.0);
    for unit in units {
        for site in &collected[&unit] {
            let ImportDirective::HostTypes { host, types, .. } = &site.directive else {
                continue;
            };
            check_host_harvest_types(type_env, host, types)?;
        }
    }
    Ok(())
}

pub(crate) fn compile_closure<P: oxdock_process::ProcessManager>(
    state: &mut super::state::ExecState<P>,
    steps: &[Step],
) -> DiagnosticResult<ClosureGraph> {
    let built = ClosureBuilder::build(state, steps)?;
    let resolved = super::static_check::validate_script_closure(
        &built.files,
        &built.blocks,
        &built.directives,
        &built.conservative,
        state,
    )?;
    let BuiltClosure {
        mut files,
        blocks,
        directives,
        ..
    } = built;
    let mut exports = Vec::new();
    for file in &files {
        exports.extend(file.exports.types.iter().cloned());
    }
    let host_mods = assign_host_mods(&directives);
    /// Single owner for `UnitId` retention keys: entry maps to the
    /// entry sentinel, file units map to their file key. Fails closed
    /// with a keyed diagnostic on out-of-bounds units.
    fn retention_key(
        unit: &UnitId,
        files: &[super::import::ClosureFile],
    ) -> DiagnosticResult<String> {
        if *unit == UnitId::ENTRY {
            return Ok(super::import::ENTRY_UNIT.to_string());
        }
        files
            .get(unit.0 as usize - 1)
            .map(|f| f.key.clone())
            .ok_or_else(|| super::diagnostics::eval_closure_missing(&unit.closure_missing_name()))
    }
    let mut scopes = HashMap::new();
    let mut calls = HashMap::new();
    for (unit, lowered) in &blocks {
        scopes.insert(*unit, super::type_binder::build_scope_graph(*unit, lowered));
        calls.insert(*unit, super::type_binder::build_call_graph(lowered));
    }
    let mut visible = HashMap::new();
    for (unit, lowered) in &blocks {
        let empty_calls = super::type_binder::CallGraph::default();
        let unit_calls = calls.get(unit).unwrap_or(&empty_calls);
        let empty: Vec<SitedDirective> = Vec::new();
        let unit_directives = directives.get(unit).unwrap_or(&empty);
        visible.insert(
            *unit,
            super::type_binder::build_visible_imports(lowered, unit_calls, unit_directives),
        );
    }
    let mut func_sigs: HashMap<UnitId, Vec<super::type_binder::BoundFuncSig>> = HashMap::new();
    let mut binds = HashMap::new();
    let mut templates = HashMap::new();
    let mut bound_steps: HashMap<UnitId, Vec<super::type_binder::BoundStep>> = HashMap::new();
    let mut type_aliases: HashMap<UnitId, Vec<super::type_binder::BoundTypeAlias>> = HashMap::new();
    let mut bound_exprs = HashMap::new();
    let mut return_proofs = HashMap::new();
    let targets_all = resolved.targets_all;
    let type_exports = resolved.type_exports;
    let snapshot = &state.type_env;
    let mut ordered: Vec<UnitId> = blocks.keys().copied().collect();
    ordered.sort_by_key(|unit| unit.0);
    for unit in ordered {
        let lowered = &blocks[&unit];
        let key: &str = if unit == UnitId::ENTRY {
            super::import::ENTRY_UNIT
        } else {
            let file = files
                .get(unit.0 as usize - 1)
                .unwrap_or_else(|| panic!("closure unit without file"));
            file.key.as_str()
        };
        // Raw top-level steps for this unit: entry runs the passed
        // slice, file units run their loaded steps. Bound steps lower
        // from these directly (never from the folded blocks), so the
        // bound sequence stays 1:1 with the executed slice with
        // byte-identical scope markers.
        let top_steps: &[Step] = if unit == UnitId::ENTRY {
            steps
        } else {
            &files
                .get(unit.0 as usize - 1)
                .unwrap_or_else(|| panic!("closure unit without file"))
                .steps
        };
        let unit_scopes = &scopes[&unit];
        let empty_calls = super::type_binder::CallGraph::default();
        let unit_calls = calls.get(&unit).unwrap_or(&empty_calls);
        let empty_targets: super::native::AliasTargets = HashMap::new();
        let targets = targets_all.get(key).unwrap_or(&empty_targets);
        let empty_directives: Vec<SitedDirective> = Vec::new();
        let unit_directives = directives.get(&unit).unwrap_or(&empty_directives);
        let bind_ctx = super::type_binder::BindImportCtx {
            unit_key: key,
            unit_targets: targets,
            all_targets: &targets_all,
            type_exports: &type_exports,
            snapshot,
        };
        let unit_entries = super::type_binder::unit_top_harvest_view(unit_directives, &bind_ctx)?;
        // One lexical pass per unit: binds, refs, and import
        // frames share the scope cursor and env, so they can never
        // disagree.
        let program = super::type_binder::bind_program(super::type_binder::BindProgramInput {
            lowered,
            scopes: unit_scopes,
            calls: unit_calls,
            directives: unit_directives,
            ctx: &bind_ctx,
            unit_top_entries: &unit_entries,
            top_steps,
        })?;
        func_sigs.insert(
            unit,
            super::type_binder::bind_unit_func_sigs_for_seed(
                lowered,
                unit_scopes,
                &super::type_binder::SigResolveSeed {
                    ctx: &bind_ctx,
                    unit_top_entries: &unit_entries,
                },
                unit_directives,
            )?,
        );
        binds.insert(unit, program.binds);
        bound_exprs.insert(unit, program.refs);
        templates.insert(unit, program.templates);
        bound_steps.insert(unit, program.steps);
        return_proofs.insert(
            unit,
            super::type_binder::prove_unit_func_returns(lowered, &func_sigs[&unit], unit_scopes)?,
        );
    }
    // Bound `TYPE` aliases per unit: single owner is the table build
    // above (`build_unit_tables` returns the bound vectors it
    // projected the tables from). Moved here by exact key-set
    // drain: names are unique per unit (duplicates fail closed at
    // bind) and the projection inserts one map entry per bound
    // alias, so lengths agree by construction and no table lookup
    // can drift. Missing units fail closed below, never as empty
    // retention; stray units the closure loop never consumed fail
    // closed too, so the move is a bijection, not a subset.
    {
        let mut resolved_aliases = resolved.type_aliases;
        let entry_bound = resolved_aliases
            .remove(super::import::ENTRY_UNIT)
            .ok_or_else(|| super::diagnostics::eval_closure_missing(super::import::ENTRY_UNIT))?;
        type_aliases.insert(UnitId::ENTRY, entry_bound);
        for (idx, file) in files.iter().enumerate() {
            let unit = UnitId((idx as u32).saturating_add(1));
            let file_bound = resolved_aliases
                .remove(file.key.as_str())
                .ok_or_else(|| super::diagnostics::eval_closure_missing(file.key.as_str()))?;
            type_aliases.insert(unit, file_bound);
        }
        if let Some(stray) = resolved_aliases.keys().next() {
            return Err(super::diagnostics::eval_closure_missing(stray));
        }
    }
    // Declaring scopes backfill from the unit scope graphs
    // (`alias_decl_scope` owns the fail-closed rule): the binder has
    // coordinates but no graph, and this seam owns both maps.
    // Missing graphs fail closed like the bound presence checks above.
    // Unmapped declarations keep `scope: None`, which never matches
    // a live bit, so they stay unlisted and undescribable.
    for (unit, list) in type_aliases.iter_mut() {
        let graph = scopes
            .get(unit)
            .ok_or_else(|| super::diagnostics::eval_closure_missing(&format!("{unit:?}")))?;
        for alias in list.iter_mut() {
            alias.scope = super::type_binder::alias_decl_scope(graph, alias.site);
            alias.is_unit_top = alias.scope == Some(graph.root);
        }
    }
    // Atomic retention: all fallible passes succeeded, so publish
    // the bound program once. Failed compilations leave the prior
    // `Arc` untouched instead of tearing half-mutated maps.
    // `ClosureGraph` still owns the `UnitId`-keyed tables until the
    // bound executor retires it; retention clones the vectors once.
    {
        let mut retained = super::state::RetainedClosure::default();
        for (unit, list) in &directives {
            retained
                .directives
                .insert(retention_key(unit, &files)?, list.clone());
        }
        for (unit, graph) in &scopes {
            retained
                .scopes
                .insert(retention_key(unit, &files)?, graph.clone());
        }
        for (unit, list) in &binds {
            retained
                .binds
                .insert(retention_key(unit, &files)?, list.clone());
        }
        for (unit, list) in &templates {
            retained
                .templates
                .insert(retention_key(unit, &files)?, list.clone());
        }
        for (unit, list) in &bound_steps {
            retained
                .steps
                .insert(retention_key(unit, &files)?, list.clone());
        }
        for (unit, list) in &func_sigs {
            retained
                .func_sigs
                .insert(retention_key(unit, &files)?, list.clone());
        }
        for (unit, list) in &return_proofs {
            retained
                .return_proofs
                .insert(retention_key(unit, &files)?, list.clone());
        }
        for (unit, list) in &type_aliases {
            retained
                .type_aliases
                .insert(retention_key(unit, &files)?, list.clone());
        }
        for file in &files {
            retained
                .file_exports
                .insert(file.key.clone(), file.exports.types.clone());
        }
        // Sited bare harvest edges: one entry per `FileHarvest` or
        // `HostTypes` site per harvested name, resolved to the
        // defining file key (or owning host) now so runtime filters
        // by executed sites without re-resolving paths. Dead guards
        // never appear here (directive lowering pruned them), so
        // skipped imports cannot shadow executed ones. Builtin names
        // are never retained: they resolve through the builtin branch
        // exactly like unharvested names.
        for (unit, list) in &directives {
            let unit_key = retention_key(unit, &files)?;
            for sited in list {
                match &sited.directive {
                    ImportDirective::FileHarvest { path, .. } => {
                        // Single owners for both bare shapes: funcs via
                        // `bare_func_harvest`, types via
                        // `bare_type_harvest`, so retention cannot
                        // disagree with either scan. Aliased harvests
                        // bind through import execution, never through
                        // retained edges (both projections are
                        // bare-only).
                        let func_site = sited.directive.bare_func_harvest();
                        let type_site = sited.directive.bare_type_harvest();
                        if func_site.is_none() && type_site.is_none() {
                            continue;
                        }
                        // Compiled defining key only, like the binder:
                        // `compile_closure` resolved every file path
                        // once above, so retention never re-resolves
                        // and cannot disagree on file-vs-host.
                        // Borrowed: clones happen only at the owned
                        // edge-construction sites below, never on
                        // empty or host-fallback paths.
                        let defining = sited.defining.as_deref();
                        if let Some(site) = func_site
                            && let Some(defining_key) = defining
                        {
                            let edges = retained.func_harvests.entry(unit_key.clone()).or_default();
                            for name in site.funcs {
                                edges.push(super::state::RetainedFuncHarvest {
                                    site: sited.site,
                                    is_unit_top: sited.is_unit_top,
                                    name: name.clone(),
                                    defining: defining_key.to_string(),
                                });
                            }
                        }
                        if let Some(site) = type_site {
                            let edges = retained.type_harvests.entry(unit_key.clone()).or_default();
                            for name in site.types() {
                                if TypeTag::builtin(name).is_some() {
                                    continue;
                                }
                                let origin = match defining {
                                    Some(file) => super::state::TypeHarvestOrigin::File {
                                        file: file.to_string(),
                                    },
                                    None => {
                                        super::state::TypeHarvestOrigin::Host { host: path.clone() }
                                    }
                                };
                                edges.push(super::state::RetainedTypeHarvest {
                                    site: sited.site,
                                    is_unit_top: sited.is_unit_top,
                                    name: name.clone(),
                                    origin,
                                });
                            }
                        }
                    }
                    ImportDirective::HostTypes { .. } => {
                        // Single bare-type owner like the `FileHarvest`
                        // arm above: the host shape (`alias: None`
                        // plus non-empty `types`) lives once in
                        // `bare_type_harvest`, so retention cannot
                        // disagree with the order and request scans.
                        let Some(BareHarvestSite::Host { host, types }) =
                            sited.directive.bare_type_harvest()
                        else {
                            continue;
                        };
                        let edges = retained.type_harvests.entry(unit_key.clone()).or_default();
                        for name in types {
                            if TypeTag::builtin(name).is_some() {
                                continue;
                            }
                            edges.push(super::state::RetainedTypeHarvest {
                                site: sited.site,
                                is_unit_top: sited.is_unit_top,
                                name: name.clone(),
                                origin: super::state::TypeHarvestOrigin::Host {
                                    host: host.to_string(),
                                },
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        state.closure = std::sync::Arc::new(retained);
        // Unit-root lifetime: the entry root marks once the closure
        // installs and never clears (see `pop_scope`), so straight-line
        // runs project unit-top declarations from a live root.
        state.seed_unit_root(super::import::ENTRY_UNIT);
        // Cut 5 seam: backfill the bound mirrors onto the module
        // registry and the file table, so future callers read
        // `bound_steps` instead of re-lowering `steps`.
        for (idx, file) in files.iter_mut().enumerate() {
            let unit = UnitId((idx as u32).saturating_add(1));
            if let Some(bound) = bound_steps.remove(&unit) {
                let shared: std::sync::Arc<[super::type_binder::BoundStep]> =
                    std::sync::Arc::from(bound);
                file.bound_steps = std::sync::Arc::clone(&shared);
                if let Some(record) = state.modules.get_mut(&file.key) {
                    record.bound_steps = shared;
                }
            }
        }
        if let Some(entry_bound) = bound_steps.remove(&UnitId::ENTRY)
            && let Some(record) = state.modules.get_mut(super::import::ENTRY_UNIT)
        {
            record.bound_steps = std::sync::Arc::from(entry_bound);
        }
    }
    Ok(ClosureGraph {
        files,
        exports,
        directives,
        host_mods,
        blocks,
        scopes,
        calls,
        visible,
        func_sigs,
        binds,
        bound_exprs,
        return_proofs,
    })
}

#[derive(Debug, Clone)]
pub struct DryRunStep {
    pub file: String,
    pub step: Step,
}

/// Bundled inputs for [`dry_run_listing`]: the compiled closure and
/// the entry label shown for entry-unit steps. One struct so the
/// preview entry points never restate the pair.
pub struct DryRunInput<'a> {
    pub graph: &'a ClosureGraph,
    pub entry_label: &'a str,
}

/// Dry-run listing over the compiled closure: entry steps in order
/// with file bodies inlined at their import positions, harvest
/// imports contributing nested imports only. Reads the retained
/// `blocks`/`files`/`directives` (folded scope trees, parsed bodies,
/// compile-time file classification), so no step is re-parsed and no
/// scope arithmetic is restated. Fail-closed on graph inconsistency
/// (files the directives name but the closure lacks); cycles cannot
/// survive compilation, and a revisit still fails with the
/// import-cycle diagnostic instead of recursing forever.
pub fn dry_run_listing(input: &DryRunInput<'_>) -> DiagnosticResult<Vec<DryRunStep>> {
    let mut walker = DryRunWalker {
        graph: input.graph,
        entry_label: input.entry_label,
        stack: Vec::new(),
        out: Vec::new(),
    };
    walker.walk_unit(UnitId::ENTRY)?;
    Ok(walker.out)
}

/// One dry-run recursion target: the defining file unit plus whether
/// the import inlines the whole body (file import) or nested imports
/// only (harvest). Named struct, never a bare tuple, so a third
/// shape fails to compile until handled here.
struct DryRunTarget {
    unit: UnitId,
    full: bool,
}

/// Bare-marker skip for dry-run emission: a leaf `IMPORT [MOD]`
/// never lists. Single owner is `ImportDirective::host_module`, a
/// borrowed probe-free classifier, so the walker never clones import
/// payloads and never restates the parser emptiness check.
fn is_dry_run_skipped(step: &Step) -> bool {
    ImportDirective::host_module(&step.kind).is_some()
}

/// Single owner for dry-run recursion state: the compiled graph, the
/// output listing, and the active unit stack for cycle detection.
/// Every walker frame routes through here, so emission order (entry
/// steps with bodies inlined at import positions, harvests nested)
/// lives once instead of across parallel walkers.
struct DryRunWalker<'a> {
    graph: &'a ClosureGraph,
    entry_label: &'a str,
    stack: Vec<UnitId>,
    out: Vec<DryRunStep>,
}

impl DryRunWalker<'_> {
    /// Display label for one unit: the entry label for entry steps,
    /// the resolved file key otherwise, mirroring the raw walker.
    fn label(&self, unit: &UnitId) -> String {
        if *unit == UnitId::ENTRY {
            return self.entry_label.to_string();
        }
        self.graph
            .files
            .get(unit.0 as usize - 1)
            .map(|file| file.key.clone())
            .unwrap_or_else(|| self.entry_label.to_string())
    }

    /// File unit for one resolved key, or `None` when the closure
    /// holds no such file.
    fn unit_for_key(&self, key: &str) -> Option<UnitId> {
        self.graph
            .files
            .iter()
            .position(|file| file.key == key)
            .map(|idx| UnitId((idx as u32).saturating_add(1)))
    }

    /// Recursion target for one import leaf: the defining file unit
    /// the compile step recorded, with full nesting for file imports
    /// and nested-imports-only for harvests. Host directives yield
    /// `None` (leaf only), exactly like the host-type preview did,
    /// but read from the compiled decision instead of re-probing
    /// the filesystem. Two graph inconsistencies fail closed: a unit
    /// with no directive entry, and a matched file site with no
    /// defining key (validation rejects the latter; the preview
    /// agrees instead of listing the leaf).
    fn target(
        &self,
        unit: &UnitId,
        parts: StepImportParts<'_>,
    ) -> DiagnosticResult<Option<DryRunTarget>> {
        let path = parts.path;
        let expected = parts.kind;
        let Some(directives) = self.graph.directives.get(unit) else {
            return Err(import_diag::eval_closure_missing(
                &unit.closure_missing_name(),
            ));
        };
        for sited in directives {
            let Some(file) = sited.directive.as_file() else {
                continue;
            };
            if file.path != path || file.kind != expected {
                continue;
            }
            let Some(key) = sited.defining.as_deref() else {
                return Err(import_diag::import_not_in_closure(path));
            };
            let Some(target) = self.unit_for_key(key) else {
                return Err(import_diag::eval_closure_missing(key));
            };
            // Wildcard-free `StepImportKind` match, so a future
            // import variant fails to compile here instead of
            // silently previewing as a harvest.
            let full = match file.kind {
                StepImportKind::Full => true,
                StepImportKind::Harvest => false,
            };
            return Ok(Some(DryRunTarget { unit: target, full }));
        }
        Ok(None)
    }

    /// Cycle-guarded unit entry: compiled closures are acyclic, and
    /// a revisit still fails with the import-cycle diagnostic.
    fn enter(&mut self, unit: UnitId) -> DiagnosticResult<()> {
        if self.stack.contains(&unit) {
            let mut chain: Vec<String> = self.stack.iter().map(|past| self.label(past)).collect();
            chain.push(self.label(&unit));
            return Err(import_diag::import_cycle(&chain));
        }
        self.stack.push(unit);
        Ok(())
    }

    /// Full walk of one unit: every leaf in order, bodies inlined at
    /// import positions, nested bodies descended.
    fn walk_unit(&mut self, unit: UnitId) -> DiagnosticResult<()> {
        self.enter(unit)?;
        let label = self.label(&unit);
        let graph = self.graph;
        let nodes = graph.blocks.get(&unit).map(Vec::as_slice).unwrap_or(&[]);
        for node in nodes {
            self.walk_node(&unit, &label, node)?;
        }
        self.stack.pop();
        Ok(())
    }

    /// Nested-imports-only walk of one harvest target: only top-level
    /// import leaves emit (braced blocks stay folded, arm interiors
    /// stay with their steps), then targets recurse in order. Two
    /// phases so leaves precede inlined bodies exactly like the raw
    /// walker.
    fn walk_top_imports(&mut self, unit: UnitId) -> DiagnosticResult<()> {
        self.enter(unit)?;
        let label = self.label(&unit);
        let graph = self.graph;
        let nodes = graph.blocks.get(&unit).map(Vec::as_slice).unwrap_or(&[]);
        let mut targets = Vec::new();
        for node in nodes {
            let LoweredStep::Leaf(step) = node else {
                continue;
            };
            if is_dry_run_skipped(step) {
                continue;
            }
            // Single shape owner: `StepKind::import_parts` decides
            // which leaves are imports, so the listing cannot disagree
            // with collection or the target lookup on what counts.
            // The derived parts ride into `target`, never re-derived.
            let Some(parts) = step.kind.import_parts() else {
                continue;
            };
            self.out.push(DryRunStep {
                file: label.clone(),
                step: step.as_ref().clone(),
            });
            if let Some(target) = self.target(&unit, parts)? {
                targets.push(target);
            }
        }
        for target in targets {
            if target.full {
                self.walk_unit(target.unit)?;
            } else {
                self.walk_top_imports(target.unit)?;
            }
        }
        self.stack.pop();
        Ok(())
    }

    /// One lowered node: leaves emit (bare markers skipped, imports
    /// recursed, nested bodies descended), blocks descend.
    fn walk_node(
        &mut self,
        unit: &UnitId,
        label: &str,
        node: &LoweredStep,
    ) -> DiagnosticResult<()> {
        match node {
            LoweredStep::Leaf(step) => {
                if is_dry_run_skipped(step) {
                    return Ok(());
                }
                self.out.push(DryRunStep {
                    file: label.to_string(),
                    step: step.as_ref().clone(),
                });
                // Same single owner as the top-imports listing: the
                // derived parts ride into `target`, never re-derived.
                if let Some(parts) = step.kind.import_parts()
                    && let Some(target) = self.target(unit, parts)?
                {
                    if target.full {
                        self.walk_unit(target.unit)?;
                    } else {
                        self.walk_top_imports(target.unit)?;
                    }
                }
                for lowered in lowered_children(&step.kind) {
                    for nested in &lowered {
                        self.walk_node(unit, label, nested)?;
                    }
                }
                Ok(())
            }
            LoweredStep::Block { body, .. } => {
                for nested in body {
                    self.walk_node(unit, label, nested)?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxdock_parser::ScopeMarkers;
    use oxdock_parser::StepKind;

    fn leaf_step(kind: StepKind, enter: usize, exit: usize) -> Step {
        Step {
            guard: None,
            kind,
            scope: ScopeMarkers::__from_macro(enter, exit),
            line: 0,
            col: 0,
        }
    }

    #[test]
    fn site_set_tracks_bits_without_hash() {
        let mut set = ImportSiteSet::new();
        assert!(set.is_empty());
        set.insert(ImportSiteId(0));
        set.insert(ImportSiteId(65));
        assert!(set.contains(&ImportSiteId(0)));
        assert!(set.contains(&ImportSiteId(65)));
        assert!(!set.contains(&ImportSiteId(1)));
        assert_eq!(set.len(), 2);
        let round: Vec<ImportSiteId> = set.iter().collect();
        assert!(round.contains(&ImportSiteId(0)));
        assert!(round.contains(&ImportSiteId(65)));
    }

    #[test]
    fn block_fold_nests_flat_markers() {
        let steps = vec![
            leaf_step(StepKind::Break, 1, 0),
            leaf_step(StepKind::Break, 0, 1),
        ];
        let tree = lower_blocks(&steps);
        assert_eq!(tree.len(), 1);
        match &tree[0] {
            LoweredStep::Block { body, .. } => assert_eq!(body.len(), 2),
            LoweredStep::Leaf(_) => panic!("expected a block"),
        }
    }

    #[test]
    fn bare_markers_keep_block_boundaries() {
        let marker = Step {
            guard: None,
            kind: StepKind::ImportFuncs {
                path: "STD".to_string(),
                alias: None,
                func_names: Vec::new(),
                type_names: Vec::new(),
            },
            scope: ScopeMarkers::__from_macro(1, 1),
            line: 0,
            col: 0,
        };
        let tree = lower_blocks(&[marker]);
        assert_eq!(tree.len(), 1);
        match &tree[0] {
            LoweredStep::Block { body, .. } => {
                assert_eq!(body.len(), 1);
                match &body[0] {
                    LoweredStep::Leaf(step) => {
                        assert_eq!(step.scope, ScopeMarkers::NONE);
                    }
                    LoweredStep::Block { .. } => panic!("marker stays a leaf"),
                }
            }
            LoweredStep::Leaf(_) => panic!("block boundary lost"),
        }
    }

    #[test]
    fn flat_top_level_steps_skips_single_and_unclosed_blocks() {
        // Boundary pin for the pre-pass depth owner: a single-step
        // block reads nested while the next sibling restores top,
        // multi-step blocks skip open through close, and an unclosed
        // opener keeps its tail non-top-level.
        let step = |line: usize, enter: usize, exit: usize| Step {
            guard: None,
            kind: StepKind::Break,
            scope: ScopeMarkers::__from_macro(enter, exit),
            line,
            col: 0,
        };
        let steps = vec![
            step(0, 0, 0),
            step(1, 1, 1),
            step(2, 0, 0),
            step(3, 1, 0),
            step(4, 0, 0),
            step(5, 0, 1),
            step(6, 0, 0),
            step(7, 1, 0),
            step(8, 0, 0),
        ];
        let kept: Vec<usize> = flat_top_level_steps(&steps).map(|s| s.line).collect();
        assert_eq!(kept, vec![0, 2, 6]);
    }

    #[test]
    fn import_directive_shapes_lower_once() {
        let bare = StepKind::ImportFuncs {
            path: "STD".to_string(),
            alias: None,
            func_names: Vec::new(),
            type_names: Vec::new(),
        };
        assert!(matches!(
            ImportDirective::lower(&bare, Span::default(), false, true),
            Some(ImportDirective::HostModule { .. })
        ));
        let harvest = StepKind::ImportFuncs {
            path: "lib.oxfile".to_string(),
            alias: Some("L".to_string()),
            func_names: vec!["F".to_string()],
            type_names: Vec::new(),
        };
        assert!(matches!(
            ImportDirective::lower(&harvest, Span::default(), true, false),
            Some(ImportDirective::FileHarvest { .. })
        ));
        let full = StepKind::ImportFile {
            path: "lib.oxfile".to_string(),
            alias: "L".to_string(),
        };
        assert!(matches!(
            ImportDirective::lower(&full, Span::default(), true, false),
            Some(ImportDirective::FileFull { .. })
        ));
        let host_types = StepKind::ImportFuncs {
            path: "STD".to_string(),
            alias: None,
            func_names: Vec::new(),
            type_names: vec!["T".to_string()],
        };
        assert!(matches!(
            ImportDirective::lower(&host_types, Span::default(), false, true),
            Some(ImportDirective::HostTypes { .. })
        ));
        assert!(matches!(
            ImportDirective::lower(&host_types, Span::default(), true, true),
            Some(ImportDirective::FileHarvest { .. })
        ));
        assert_eq!(
            ImportDirective::HostModule {
                host: "STD".to_string(),
                span: Span::default(),
            }
            .import_path(),
            "STD"
        );
        assert_eq!(
            ImportDirective::FileFull {
                path: "lib.oxfile".to_string(),
                alias: "L".to_string(),
                span: Span::default(),
            }
            .import_path(),
            "lib.oxfile"
        );
        assert_eq!(
            ImportDirective::FileHarvest {
                path: "lib.oxfile".to_string(),
                alias: None,
                funcs: Vec::new(),
                types: vec!["T".to_string()],
                span: Span::default(),
            }
            .import_path(),
            "lib.oxfile"
        );
        assert_eq!(
            ImportDirective::HostTypes {
                host: "STD".to_string(),
                alias: None,
                types: vec!["T".to_string()],
                span: Span::default(),
            }
            .import_path(),
            "STD"
        );
        // `StepKind` path and kind projections read the same rule
        // from the source side: every import leaf carries its path
        // plus its full-vs-harvest shape, bare markers included,
        // while non-imports carry none. Fails with either
        // `import_parts` arm dropped. Compile-time exhaustiveness
        // over future shapes lives at the consumers (the wildcard-free
        // matches in `DryRunWalker::target` and `record_walk_import`),
        // not here.
        assert_eq!(
            StepKind::ImportFile {
                path: "lib.oxfile".to_string(),
                alias: "L".to_string(),
            }
            .import_path(),
            Some("lib.oxfile")
        );
        assert_eq!(
            StepKind::ImportFile {
                path: "lib.oxfile".to_string(),
                alias: "L".to_string(),
            }
            .import_parts(),
            Some(oxdock_parser::StepImportParts {
                path: "lib.oxfile",
                kind: oxdock_parser::StepImportKind::Full,
            })
        );
        assert_eq!(
            StepKind::ImportFuncs {
                path: "lib.oxfile".to_string(),
                alias: Some("L".to_string()),
                func_names: vec!["F".to_string()],
                type_names: Vec::new(),
            }
            .import_path(),
            Some("lib.oxfile")
        );
        assert_eq!(
            StepKind::ImportFuncs {
                path: "lib.oxfile".to_string(),
                alias: Some("L".to_string()),
                func_names: vec!["F".to_string()],
                type_names: Vec::new(),
            }
            .import_parts()
            .map(|parts| parts.kind),
            Some(oxdock_parser::StepImportKind::Harvest)
        );
        assert_eq!(bare.import_path(), Some("STD"));
        assert_eq!(
            bare.import_parts().map(|parts| parts.kind),
            Some(oxdock_parser::StepImportKind::Harvest)
        );
        assert_eq!(StepKind::Break.import_path(), None);
        assert_eq!(StepKind::Break.import_parts(), None);
        // `as_import` projects the borrowed payloads through the same
        // single owner: full carries path plus alias, every harvest
        // shape carries path plus alias plus name lists, non-imports
        // carry none. Fails with either `as_import` arm dropped.
        assert_eq!(
            StepKind::ImportFile {
                path: "lib.oxfile".to_string(),
                alias: "L".to_string(),
            }
            .as_import(),
            Some(oxdock_parser::StepImport::Full {
                path: "lib.oxfile",
                alias: "L",
            })
        );
        assert_eq!(
            StepKind::ImportFuncs {
                path: "lib.oxfile".to_string(),
                alias: Some("L".to_string()),
                func_names: vec!["F".to_string()],
                type_names: Vec::new(),
            }
            .as_import(),
            Some(oxdock_parser::StepImport::Harvest {
                path: "lib.oxfile",
                alias: Some("L"),
                func_names: &["F".to_string()],
                type_names: &[],
            })
        );
        assert_eq!(
            bare.as_import(),
            Some(oxdock_parser::StepImport::Harvest {
                path: "STD",
                alias: None,
                func_names: &[],
                type_names: &[],
            })
        );
        assert_eq!(StepKind::Break.as_import(), None);
    }

    #[test]
    fn site_and_host_ids_assign_in_order() {
        let table = oxdock_parser::ModuleTable::default();
        let steps = vec![
            leaf_step(
                StepKind::ImportFuncs {
                    path: "STD".to_string(),
                    alias: None,
                    func_names: Vec::new(),
                    type_names: Vec::new(),
                },
                0,
                0,
            ),
            leaf_step(
                StepKind::ImportFile {
                    path: "lib.oxfile".to_string(),
                    alias: "L".to_string(),
                },
                0,
                0,
            ),
        ];
        let lowered = lower_blocks(&steps);
        let sited = with_sites(UnitId::ENTRY, lower_imports(&lowered, &table, |_| false));
        assert_eq!(sited.len(), 2);
        assert_eq!(sited[0].site, ImportSiteId(0));
        assert_eq!(sited[1].site, ImportSiteId(1));
        assert_eq!(sited[0].step_idx, 0);
        assert_eq!(sited[1].step_idx, 1);
        assert!(sited[0].is_unit_top && sited[1].is_unit_top);
        let mut per_unit = HashMap::new();
        per_unit.insert(UnitId::ENTRY, sited);
        let hosts = assign_host_mods(&per_unit);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0], ("STD".to_string(), HostModId(0)));
    }

    #[test]
    fn bare_type_harvest_projection_reads_both_variants() {
        // Single owner for the bare-harvest rule: the projection serves
        // file and host bare sites (alias-free, non-empty types) and
        // rejects aliased harvests plus full imports. Production path
        // via `lower_imports`: the file probe selects the variant, the
        // projection reads it back without re-arbitrating.
        fn harvest_leaf(alias: Option<&str>) -> LoweredStep {
            LoweredStep::Leaf(Box::new(leaf_step(
                StepKind::ImportFuncs {
                    path: "b.oxfile".to_string(),
                    alias: alias.map(str::to_string),
                    func_names: Vec::new(),
                    type_names: vec!["T".to_string()],
                },
                0,
                0,
            )))
        }
        let table = oxdock_parser::ModuleTable::default();
        let file = lower_imports(&[harvest_leaf(None)], &table, |_| true);
        assert_eq!(file.len(), 1);
        let site = file[0]
            .0
            .bare_type_harvest()
            .expect("bare file harvest projects");
        assert!(matches!(site, BareHarvestSite::File { path, .. } if path == "b.oxfile"));
        assert_eq!(site.types(), &["T".to_string()]);
        // Host classification needs a known host module plus no file
        // route, exactly like `is_host_type_harvest_site` demands.
        let mut hosts = oxdock_parser::ModuleTable::default();
        hosts.modules.insert("b.oxfile".to_string(), None);
        let host = lower_imports(&[harvest_leaf(None)], &hosts, |_| false);
        assert_eq!(host.len(), 1);
        let site = host[0]
            .0
            .bare_type_harvest()
            .expect("bare host harvest projects");
        assert!(matches!(site, BareHarvestSite::Host { host, .. } if host == "b.oxfile"));
        assert_eq!(site.types(), &["T".to_string()]);
        for probe in [true, false] {
            let aliased = lower_imports(&[harvest_leaf(Some("A"))], &table, |_| probe);
            assert_eq!(aliased.len(), 1);
            assert!(
                aliased[0].0.bare_type_harvest().is_none(),
                "aliased harvests never project"
            );
        }
        let full = lower_imports(
            &[LoweredStep::Leaf(Box::new(leaf_step(
                StepKind::ImportFile {
                    path: "lib.oxfile".to_string(),
                    alias: "L".to_string(),
                },
                0,
                0,
            )))],
            &table,
            |_| true,
        );
        assert_eq!(full.len(), 1);
        assert!(
            full[0].0.bare_type_harvest().is_none(),
            "full imports never project"
        );
        assert!(
            full[0].0.type_harvest().is_none(),
            "full imports never project types"
        );
        // Distinct contract: aliased harvests project types but never
        // bare; func-only harvests (empty types) project neither.
        for probe in [true, false] {
            let aliased = lower_imports(&[harvest_leaf(Some("A"))], &table, |_| probe);
            assert_eq!(aliased.len(), 1);
            assert!(
                matches!(
                    aliased[0].0.type_harvest(),
                    Some(TypeHarvestSite::File { .. })
                ),
                "aliased file harvests still carry types"
            );
        }
        let aliased_host = lower_imports(&[harvest_leaf(Some("A"))], &hosts, |_| false);
        assert_eq!(aliased_host.len(), 1);
        assert!(
            matches!(
                aliased_host[0].0.type_harvest(),
                Some(TypeHarvestSite::Host { .. })
            ),
            "aliased host harvests still carry types"
        );
        assert!(
            aliased_host[0].0.bare_type_harvest().is_none(),
            "aliased host harvests never project bare"
        );
        let func_only = lower_imports(
            &[LoweredStep::Leaf(Box::new(leaf_step(
                StepKind::ImportFuncs {
                    path: "b.oxfile".to_string(),
                    alias: None,
                    func_names: vec!["F".to_string()],
                    type_names: Vec::new(),
                },
                0,
                0,
            )))],
            &table,
            |_| true,
        );
        assert_eq!(func_only.len(), 1);
        assert!(
            func_only[0].0.type_harvest().is_none(),
            "func-only harvests carry no types"
        );
        assert!(
            func_only[0].0.bare_type_harvest().is_none(),
            "func-only harvests never project bare"
        );
    }

    #[test]
    fn bare_func_harvest_projection_reads_file_sites() {
        // Single owner for the bare-func rule: the projection serves
        // alias-free non-empty-func `FileHarvest` sites and rejects
        // aliased harvests, empty-func harvests, full imports, and
        // host-type sites. Production path via `lower_imports`.
        fn func_leaf(alias: Option<&str>, funcs: Vec<&str>) -> LoweredStep {
            LoweredStep::Leaf(Box::new(leaf_step(
                StepKind::ImportFuncs {
                    path: "b.oxfile".to_string(),
                    alias: alias.map(str::to_string),
                    func_names: funcs.into_iter().map(str::to_string).collect(),
                    type_names: Vec::new(),
                },
                0,
                0,
            )))
        }
        let table = oxdock_parser::ModuleTable::default();
        let bare = lower_imports(&[func_leaf(None, vec!["F"])], &table, |_| true);
        assert_eq!(bare.len(), 1);
        let site = bare[0]
            .0
            .bare_func_harvest()
            .expect("bare func harvest projects");
        assert_eq!(site.path, "b.oxfile");
        assert_eq!(site.funcs, &["F".to_string()]);
        for probe in [true, false] {
            let aliased = lower_imports(&[func_leaf(Some("A"), vec!["F"])], &table, |_| probe);
            assert_eq!(aliased.len(), 1);
            assert!(
                aliased[0].0.bare_func_harvest().is_none(),
                "aliased func harvests never project"
            );
        }
        let empty = lower_imports(&[func_leaf(None, vec![])], &table, |_| true);
        // Empty funcs plus empty types lowers to a bare module marker,
        // never to a harvest site.
        assert_eq!(empty.len(), 1);
        assert!(
            empty[0].0.bare_func_harvest().is_none(),
            "empty func harvests never project"
        );
        let full = lower_imports(
            &[LoweredStep::Leaf(Box::new(leaf_step(
                StepKind::ImportFile {
                    path: "lib.oxfile".to_string(),
                    alias: "L".to_string(),
                },
                0,
                0,
            )))],
            &table,
            |_| true,
        );
        assert_eq!(full.len(), 1);
        assert!(
            full[0].0.bare_func_harvest().is_none(),
            "full imports never project funcs"
        );
        let type_only = lower_imports(
            &[LoweredStep::Leaf(Box::new(leaf_step(
                StepKind::ImportFuncs {
                    path: "b.oxfile".to_string(),
                    alias: None,
                    func_names: Vec::new(),
                    type_names: vec!["T".to_string()],
                },
                0,
                0,
            )))],
            &table,
            |_| true,
        );
        assert_eq!(type_only.len(), 1);
        assert!(
            type_only[0].0.bare_func_harvest().is_none(),
            "type-only harvests never project funcs"
        );
        // Host type sites lower to `HostTypes` (known host module,
        // no file route) and never project funcs: this exercises
        // the `HostTypes` arm the file-probe cases above skip.
        let mut hosts = oxdock_parser::ModuleTable::default();
        hosts.modules.insert("b.oxfile".to_string(), None);
        let host_types = lower_imports(
            &[LoweredStep::Leaf(Box::new(leaf_step(
                StepKind::ImportFuncs {
                    path: "b.oxfile".to_string(),
                    alias: None,
                    func_names: Vec::new(),
                    type_names: vec!["T".to_string()],
                },
                0,
                0,
            )))],
            &hosts,
            |_| false,
        );
        assert_eq!(host_types.len(), 1);
        assert!(
            matches!(host_types[0].0, ImportDirective::HostTypes { .. }),
            "closed probe plus known host lowers to HostTypes"
        );
        assert!(
            host_types[0].0.bare_func_harvest().is_none(),
            "host-type sites never project funcs"
        );
    }

    #[test]
    fn pruned_dead_block_advances_leaf_index() {
        // Pruned dead-guarded blocks still occupy flat positions:
        // `collect_imports` advances past their leaves so later
        // `step_idx` values stay aligned with `steps` indices (the
        // legacy harvest order compares them directly against
        // `unit_earliest_calls`). `lower_blocks` never emits guarded
        // blocks today, so the tree is synthetic; without the advance
        // the trailing import stamps 0 instead of 2 and any post-call
        // comparison against it fails open.
        use oxdock_parser::{Guard, Ns};
        let dead = GuardExpr::Predicate(Guard::Attr {
            ns: Ns::Bool,
            key: None,
            val: Some("false".to_string()),
        });
        assert!(!oxdock_parser::guard_satisfiable(&dead));
        fn file_leaf(path: &str, alias: &str) -> LoweredStep {
            LoweredStep::Leaf(Box::new(leaf_step(
                StepKind::ImportFile {
                    path: path.to_string(),
                    alias: alias.to_string(),
                },
                0,
                0,
            )))
        }
        let lowered = vec![
            LoweredStep::Block {
                body: vec![file_leaf("a.oxfile", "A"), file_leaf("b.oxfile", "B")],
                guard: Some(dead),
                site: super::super::type_binder::DefSite::unknown(),
            },
            file_leaf("c.oxfile", "C"),
        ];
        let table = oxdock_parser::ModuleTable::default();
        let out = lower_imports(&lowered, &table, |_| true);
        // Pruned sites never enter the output; the lone survivor
        // must keep its flat index.
        assert_eq!(out.len(), 1);
        assert!(out[0].2, "trailing import stays unit-top");
        assert_eq!(
            out[0].1, 2,
            "trailing import must keep its flat index, got: {}",
            out[0].1
        );
    }

    #[test]
    fn collected_sites_mark_dead_guarded_harvest_not_live() {
        // Single recording owner: dead-guarded sites record with
        // `live: false` instead of being pruned, so the live filter
        // reproduces the old pruned walk while the conservative
        // recording keeps every site. Production paths: `lower_imports`
        // (live-only) over `collect_sites` (all sites).
        use oxdock_parser::{Guard, Ns};
        let dead = GuardExpr::Predicate(Guard::Attr {
            ns: Ns::Bool,
            key: None,
            val: Some("false".to_string()),
        });
        assert!(!oxdock_parser::guard_satisfiable(&dead));
        let mut guarded = leaf_step(
            StepKind::ImportFuncs {
                path: "b.oxfile".to_string(),
                alias: None,
                func_names: Vec::new(),
                type_names: vec!["T".to_string()],
            },
            0,
            0,
        );
        guarded.guard = Some(dead.clone());
        let lowered = vec![
            LoweredStep::Leaf(Box::new(guarded)),
            LoweredStep::Leaf(Box::new(leaf_step(
                StepKind::ImportFile {
                    path: "a.oxfile".to_string(),
                    alias: "A".to_string(),
                },
                0,
                0,
            ))),
        ];
        let table = oxdock_parser::ModuleTable::default();
        let all = collect_sites(&lowered, &table, |_| true);
        assert_eq!(all.len(), 2);
        assert!(!all[0].live, "dead-guarded harvest records as not live");
        assert!(all[1].live, "unguarded import stays live");
        assert_eq!(all[0].step_idx, 0);
        assert_eq!(all[1].step_idx, 1);
        let live_only = lower_imports(&lowered, &table, |_| true);
        assert_eq!(live_only.len(), 1, "live filter reproduces the pruned walk");
        assert_eq!(live_only[0].1, 1);
        assert_eq!(all.len(), 2, "conservative recording keeps every site");
        // Dead-guarded block: entered with `live: false`, so the
        // trailing flat import keeps its raw index.
        let block_lowered = vec![
            LoweredStep::Block {
                body: vec![LoweredStep::Leaf(Box::new(leaf_step(
                    StepKind::ImportFile {
                        path: "dead.oxfile".to_string(),
                        alias: "D".to_string(),
                    },
                    0,
                    0,
                )))],
                guard: Some(dead.clone()),
                site: super::super::type_binder::DefSite::unknown(),
            },
            LoweredStep::Leaf(Box::new(leaf_step(
                StepKind::ImportFile {
                    path: "live.oxfile".to_string(),
                    alias: "L".to_string(),
                },
                0,
                0,
            ))),
        ];
        let block_all = collect_sites(&block_lowered, &table, |_| true);
        assert_eq!(block_all.len(), 2);
        assert!(!block_all[0].live, "dead-block import records as not live");
        assert!(block_all[1].live, "post-block import stays live");
        assert_eq!(block_all[1].step_idx, 1);
        // Dead-guarded `FUNC`: the outer guard flows into the body,
        // pinning the `live_here` threading.
        let func_outer = Step {
            guard: Some(dead.clone()),
            kind: StepKind::FuncDef {
                name: "F".to_string(),
                params: Vec::new(),
                return_type: "STRING".to_string(),
                is_async: false,
                body: vec![leaf_step(
                    StepKind::ImportFile {
                        path: "inner.oxfile".to_string(),
                        alias: "I".to_string(),
                    },
                    0,
                    0,
                )],
                docs: None,
            },
            scope: ScopeMarkers::NONE,
            line: 0,
            col: 0,
        };
        let func_all = collect_sites(&[LoweredStep::Leaf(Box::new(func_outer))], &table, |_| true);
        assert_eq!(func_all.len(), 1);
        assert!(
            !func_all[0].live,
            "dead-guarded func body records as not live"
        );
        // Dead-guarded `IF`: the outer guard flows into child bodies,
        // pinning the `child_bodies` threading.
        let if_outer = Step {
            guard: Some(dead.clone()),
            kind: StepKind::If {
                cond: Box::new(oxdock_parser::Expr::Var {
                    name: "$flag".to_string(),
                }),
                then_body: vec![leaf_step(
                    StepKind::ImportFile {
                        path: "branch.oxfile".to_string(),
                        alias: "B".to_string(),
                    },
                    0,
                    0,
                )],
                else_ifs: Vec::new(),
                else_body: None,
            },
            scope: ScopeMarkers::NONE,
            line: 0,
            col: 0,
        };
        let if_all = collect_sites(&[LoweredStep::Leaf(Box::new(if_outer))], &table, |_| true);
        assert_eq!(if_all.len(), 1);
        assert!(!if_all[0].live, "dead-guarded branch records as not live");
    }

    #[test]
    fn host_harvest_sweep_fails_closed_on_missing_type() {
        // Single owner for build-time host validation: `ClosureBuilder`
        // sweeps every collected `HostTypes` site, so a harvest naming
        // a type its host module does not own fails the build with the
        // same key the old expansion walk raised.
        use super::super::diagnostics::KEY_DSL_IMPORT_UNKNOWN_TYPE;
        use super::super::state::TypeSnapshot;
        let site = CollectedSite {
            directive: ImportDirective::HostTypes {
                host: "STD".to_string(),
                alias: None,
                types: vec!["MISSING".to_string()],
                span: oxdock_diagnostics::Span::default(),
            },
            step_idx: 0,
            is_unit_top: true,
            guard: None,
            live: true,
        };
        let mut collected = HashMap::new();
        collected.insert(UnitId::ENTRY, vec![site]);
        let err = check_host_harvests(&collected, &TypeSnapshot::default())
            .expect_err("missing host type fails closed");
        assert_eq!(err.key(), KEY_DSL_IMPORT_UNKNOWN_TYPE);
        assert!(check_host_harvests(&HashMap::new(), &TypeSnapshot::default()).is_ok());
    }

    #[test]
    fn dry_run_target_reads_compiled_file_classification() {
        use oxdock_diagnostics::Span;
        use oxdock_fs::GuardedPath;
        // Host directives have no defining file, so the preview
        // lists the leaf only; file imports resolve to their unit
        // with full nesting, harvests with nested-only.
        let dir = GuardedPath::new_root_from_str(".").expect("root");
        let steps: Vec<Step> = Vec::new();
        let file = super::super::import::ClosureFile {
            key: "lib.oxfile".to_string(),
            path: "lib.oxfile".to_string(),
            dir,
            steps: std::sync::Arc::from(steps),
            bound_steps: std::sync::Arc::from([]),
            exports: oxdock_parser::Exports {
                funcs: Vec::new(),
                types: Vec::new(),
                consts: Vec::new(),
            },
            sites: Vec::new(),
        };
        let host_leaf = StepKind::ImportFuncs {
            path: "STD".to_string(),
            alias: None,
            func_names: Vec::new(),
            type_names: vec!["T".to_string()],
        };
        let harvest_leaf = StepKind::ImportFuncs {
            path: "lib.oxfile".to_string(),
            alias: None,
            func_names: Vec::new(),
            type_names: vec!["T".to_string()],
        };
        let full_leaf = StepKind::ImportFile {
            path: "lib.oxfile".to_string(),
            alias: "L".to_string(),
        };
        let host_directive = SitedDirective {
            unit: UnitId::ENTRY,
            site: ImportSiteId(0),
            step_idx: 0,
            is_unit_top: true,
            guard: None,
            directive: ImportDirective::HostTypes {
                host: "STD".to_string(),
                alias: None,
                types: vec!["T".to_string()],
                span: Span::default(),
            },
            defining: None,
        };
        let harvest_directive = SitedDirective {
            unit: UnitId::ENTRY,
            site: ImportSiteId(1),
            step_idx: 1,
            is_unit_top: true,
            guard: None,
            directive: ImportDirective::FileHarvest {
                path: "lib.oxfile".to_string(),
                alias: None,
                funcs: Vec::new(),
                types: vec!["T".to_string()],
                span: Span::default(),
            },
            defining: Some("lib.oxfile".to_string()),
        };
        let full_directive = SitedDirective {
            unit: UnitId::ENTRY,
            site: ImportSiteId(2),
            step_idx: 2,
            is_unit_top: true,
            guard: None,
            directive: ImportDirective::FileFull {
                path: "lib.oxfile".to_string(),
                alias: "L".to_string(),
                span: Span::default(),
            },
            defining: Some("lib.oxfile".to_string()),
        };
        let mut directives = HashMap::new();
        directives.insert(
            UnitId::ENTRY,
            vec![host_directive, harvest_directive, full_directive],
        );
        let graph = ClosureGraph {
            files: vec![file],
            directives,
            ..Default::default()
        };
        let walker = DryRunWalker {
            graph: &graph,
            entry_label: "entry",
            stack: Vec::new(),
            out: Vec::new(),
        };
        assert!(
            walker
                .target(
                    &UnitId::ENTRY,
                    host_leaf.import_parts().expect("host leaf is import")
                )
                .expect("target ok")
                .is_none()
        );
        let harvest = walker
            .target(
                &UnitId::ENTRY,
                harvest_leaf.import_parts().expect("harvest leaf is import"),
            )
            .expect("target ok")
            .expect("harvest resolves");
        assert_eq!(harvest.unit, UnitId(1));
        assert!(!harvest.full);
        let full = walker
            .target(
                &UnitId::ENTRY,
                full_leaf.import_parts().expect("full leaf is import"),
            )
            .expect("target ok")
            .expect("full import resolves");
        assert_eq!(full.unit, UnitId(1));
        assert!(full.full);
        let missing = StepKind::ImportFile {
            path: "absent.oxfile".to_string(),
            alias: "A".to_string(),
        };
        assert!(
            walker
                .target(
                    &UnitId::ENTRY,
                    missing.import_parts().expect("missing leaf is import")
                )
                .expect("target ok")
                .is_none()
        );
    }

    #[test]
    fn dry_run_target_fails_closed_on_unknown_unit() {
        // No directive entry for the walked unit: the graph is
        // inconsistent, so the preview errors instead of listing
        // the leaf. Compiled graphs always pair blocks with
        // directives, so only a hand-built graph reaches this arm.
        let graph = ClosureGraph {
            ..Default::default()
        };
        let walker = DryRunWalker {
            graph: &graph,
            entry_label: "entry",
            stack: Vec::new(),
            out: Vec::new(),
        };
        let leaf = StepKind::ImportFile {
            path: "lib.oxfile".to_string(),
            alias: "L".to_string(),
        };
        let err = walker
            .target(&UnitId::ENTRY, leaf.import_parts().expect("leaf is import"))
            .err()
            .expect("unknown unit fails");
        assert_eq!(err.key(), import_diag::KEY_EVAL_CLOSURE_MISSING);
    }

    #[test]
    fn dry_run_target_fails_closed_on_unresolvable_defining() {
        // A matched file site with no defining key fails with the
        // same key validation uses: the import cannot resolve, so
        // the preview must not list the leaf. Both file shapes pin
        // here, so a future variant-specific branch cannot regress
        // one of them. Host directives keep their leaf-only `None`
        // (pinned in the classification test).
        use oxdock_diagnostics::Span;
        let mut directives = HashMap::new();
        directives.insert(
            UnitId::ENTRY,
            vec![
                SitedDirective {
                    unit: UnitId::ENTRY,
                    site: ImportSiteId(0),
                    step_idx: 0,
                    is_unit_top: true,
                    guard: None,
                    directive: ImportDirective::FileFull {
                        path: "ghost.oxfile".to_string(),
                        alias: "G".to_string(),
                        span: Span::default(),
                    },
                    defining: None,
                },
                SitedDirective {
                    unit: UnitId::ENTRY,
                    site: ImportSiteId(1),
                    step_idx: 1,
                    is_unit_top: true,
                    guard: None,
                    directive: ImportDirective::FileHarvest {
                        path: "shade.oxfile".to_string(),
                        alias: None,
                        funcs: Vec::new(),
                        types: vec!["T".to_string()],
                        span: Span::default(),
                    },
                    defining: None,
                },
            ],
        );
        let graph = ClosureGraph {
            directives,
            ..Default::default()
        };
        let walker = DryRunWalker {
            graph: &graph,
            entry_label: "entry",
            stack: Vec::new(),
            out: Vec::new(),
        };
        let full_leaf = StepKind::ImportFile {
            path: "ghost.oxfile".to_string(),
            alias: "G".to_string(),
        };
        let err = walker
            .target(
                &UnitId::ENTRY,
                full_leaf.import_parts().expect("leaf is import"),
            )
            .err()
            .expect("unresolvable full defining fails");
        assert_eq!(err.key(), import_diag::KEY_DSL_IMPORT_NOT_IN_CLOSURE);
        let harvest_leaf = StepKind::ImportFuncs {
            path: "shade.oxfile".to_string(),
            alias: None,
            func_names: Vec::new(),
            type_names: vec!["T".to_string()],
        };
        let err = walker
            .target(
                &UnitId::ENTRY,
                harvest_leaf.import_parts().expect("leaf is import"),
            )
            .err()
            .expect("unresolvable harvest defining fails");
        assert_eq!(err.key(), import_diag::KEY_DSL_IMPORT_NOT_IN_CLOSURE);
    }

    #[test]
    fn dry_run_listing_inlines_full_and_nests_harvest() {
        use oxdock_diagnostics::Span;
        use oxdock_fs::GuardedPath;
        // Emission order: entry full import inlines the whole lib
        // body; the lib harvest contributes nested imports only
        // (two phases: leaves first, bodies after); the bare
        // module marker never lists.
        fn file(key: &str) -> super::super::import::ClosureFile {
            super::super::import::ClosureFile {
                key: key.to_string(),
                path: key.to_string(),
                dir: GuardedPath::new_root_from_str(".").expect("root"),
                steps: std::sync::Arc::from(Vec::<Step>::new()),
                bound_steps: std::sync::Arc::from([]),
                exports: oxdock_parser::Exports {
                    funcs: Vec::new(),
                    types: Vec::new(),
                    consts: Vec::new(),
                },
                sites: Vec::new(),
            }
        }
        fn lined(kind: StepKind, line: usize) -> LoweredStep {
            let mut step = leaf_step(kind, 0, 0);
            step.line = line;
            LoweredStep::Leaf(Box::new(step))
        }
        fn full(path: &str, alias: &str, step_idx: usize, site: u32) -> SitedDirective {
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(site),
                step_idx,
                is_unit_top: true,
                guard: None,
                directive: ImportDirective::FileFull {
                    path: path.to_string(),
                    alias: alias.to_string(),
                    span: Span::default(),
                },
                defining: Some(path.to_string()),
            }
        }
        let bare = StepKind::ImportFuncs {
            path: "STD".to_string(),
            alias: None,
            func_names: Vec::new(),
            type_names: Vec::new(),
        };
        assert_eq!(ImportDirective::host_module(&bare), Some("STD"));
        // Single shape owner: only alias-free, name-free harvests read
        // as markers. Fails if the emptiness rule drifts to accept
        // aliased or name-carrying harvests, or file imports.
        assert_eq!(
            ImportDirective::host_module(&StepKind::ImportFuncs {
                path: "STD".to_string(),
                alias: Some("A".to_string()),
                func_names: Vec::new(),
                type_names: Vec::new(),
            }),
            None
        );
        assert_eq!(
            ImportDirective::host_module(&StepKind::ImportFuncs {
                path: "STD".to_string(),
                alias: None,
                func_names: vec!["F".to_string()],
                type_names: Vec::new(),
            }),
            None
        );
        assert_eq!(
            ImportDirective::host_module(&StepKind::ImportFuncs {
                path: "STD".to_string(),
                alias: None,
                func_names: Vec::new(),
                type_names: vec!["T".to_string()],
            }),
            None
        );
        assert_eq!(
            ImportDirective::host_module(&StepKind::ImportFile {
                path: "STD".to_string(),
                alias: "A".to_string(),
            }),
            None
        );
        assert_eq!(ImportDirective::host_module(&StepKind::Break), None);
        let mut blocks = HashMap::new();
        blocks.insert(
            UnitId::ENTRY,
            vec![
                lined(bare, 1),
                lined(
                    StepKind::ImportFile {
                        path: "lib.oxfile".to_string(),
                        alias: "L".to_string(),
                    },
                    2,
                ),
                lined(StepKind::Break, 3),
            ],
        );
        blocks.insert(
            UnitId(1),
            vec![
                lined(StepKind::Break, 10),
                lined(
                    StepKind::ImportFuncs {
                        path: "inner.oxfile".to_string(),
                        alias: None,
                        func_names: Vec::new(),
                        type_names: vec!["T".to_string()],
                    },
                    11,
                ),
            ],
        );
        blocks.insert(
            UnitId(2),
            vec![
                lined(StepKind::Break, 20),
                lined(
                    StepKind::ImportFile {
                        path: "deep.oxfile".to_string(),
                        alias: "D".to_string(),
                    },
                    21,
                ),
            ],
        );
        blocks.insert(UnitId(3), vec![lined(StepKind::Break, 30)]);
        let mut directives = HashMap::new();
        directives.insert(UnitId::ENTRY, vec![full("lib.oxfile", "L", 1, 0)]);
        directives.insert(
            UnitId(1),
            vec![SitedDirective {
                unit: UnitId(1),
                site: ImportSiteId(0),
                step_idx: 1,
                is_unit_top: true,
                guard: None,
                directive: ImportDirective::FileHarvest {
                    path: "inner.oxfile".to_string(),
                    alias: None,
                    funcs: Vec::new(),
                    types: vec!["T".to_string()],
                    span: Span::default(),
                },
                defining: Some("inner.oxfile".to_string()),
            }],
        );
        directives.insert(
            UnitId(2),
            vec![SitedDirective {
                unit: UnitId(2),
                site: ImportSiteId(0),
                step_idx: 1,
                is_unit_top: true,
                guard: None,
                directive: ImportDirective::FileFull {
                    path: "deep.oxfile".to_string(),
                    alias: "D".to_string(),
                    span: Span::default(),
                },
                defining: Some("deep.oxfile".to_string()),
            }],
        );
        let graph = ClosureGraph {
            files: vec![
                file("lib.oxfile"),
                file("inner.oxfile"),
                file("deep.oxfile"),
            ],
            blocks,
            directives,
            ..Default::default()
        };
        let listing = dry_run_listing(&DryRunInput {
            graph: &graph,
            entry_label: "entry",
        })
        .expect("listing walks");
        let got: Vec<(&str, usize)> = listing
            .iter()
            .map(|item| (item.file.as_str(), item.step.line))
            .collect();
        assert_eq!(
            got,
            vec![
                ("entry", 2),
                ("lib.oxfile", 10),
                ("lib.oxfile", 11),
                ("inner.oxfile", 21),
                ("deep.oxfile", 30),
                ("entry", 3),
            ]
        );
    }

    #[test]
    fn dry_run_listing_descends_into_structured_interiors() {
        use oxdock_diagnostics::Span;
        use oxdock_fs::GuardedPath;
        // Imports nested in a leaf body list through the shared
        // interior lowering, so collection and preview agree.
        fn file(key: &str) -> super::super::import::ClosureFile {
            super::super::import::ClosureFile {
                key: key.to_string(),
                path: key.to_string(),
                dir: GuardedPath::new_root_from_str(".").expect("root"),
                steps: std::sync::Arc::from(Vec::<Step>::new()),
                bound_steps: std::sync::Arc::from([]),
                exports: oxdock_parser::Exports {
                    funcs: Vec::new(),
                    types: Vec::new(),
                    consts: Vec::new(),
                },
                sites: Vec::new(),
            }
        }
        let mut inner = leaf_step(
            StepKind::ImportFile {
                path: "lib.oxfile".to_string(),
                alias: "L".to_string(),
            },
            0,
            0,
        );
        inner.line = 2;
        let mut outer = leaf_step(StepKind::Isolated { body: vec![inner] }, 0, 0);
        outer.line = 1;
        let mut target = leaf_step(StepKind::Break, 0, 0);
        target.line = 10;
        let mut blocks = HashMap::new();
        blocks.insert(UnitId::ENTRY, vec![LoweredStep::Leaf(Box::new(outer))]);
        blocks.insert(UnitId(1), vec![LoweredStep::Leaf(Box::new(target))]);
        let mut directives = HashMap::new();
        directives.insert(
            UnitId::ENTRY,
            vec![SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: false,
                guard: None,
                directive: ImportDirective::FileFull {
                    path: "lib.oxfile".to_string(),
                    alias: "L".to_string(),
                    span: Span::default(),
                },
                defining: Some("lib.oxfile".to_string()),
            }],
        );
        let graph = ClosureGraph {
            files: vec![file("lib.oxfile")],
            blocks,
            directives,
            ..Default::default()
        };
        let listing = dry_run_listing(&DryRunInput {
            graph: &graph,
            entry_label: "entry",
        })
        .expect("listing walks");
        let got: Vec<(&str, usize)> = listing
            .iter()
            .map(|item| (item.file.as_str(), item.step.line))
            .collect();
        assert_eq!(got, vec![("entry", 1), ("entry", 2), ("lib.oxfile", 10)]);
    }

    #[test]
    fn dry_run_listing_rejects_cycle() {
        use oxdock_diagnostics::Span;
        use oxdock_fs::GuardedPath;
        // Entry imports `a`, `a` imports `b`, `b` imports `a`:
        // the revisit fails with the import-cycle diagnostic.
        fn file(key: &str) -> super::super::import::ClosureFile {
            super::super::import::ClosureFile {
                key: key.to_string(),
                path: key.to_string(),
                dir: GuardedPath::new_root_from_str(".").expect("root"),
                steps: std::sync::Arc::from(Vec::<Step>::new()),
                bound_steps: std::sync::Arc::from([]),
                exports: oxdock_parser::Exports {
                    funcs: Vec::new(),
                    types: Vec::new(),
                    consts: Vec::new(),
                },
                sites: Vec::new(),
            }
        }
        fn import_leaf(path: &str, alias: &str) -> LoweredStep {
            let step = leaf_step(
                StepKind::ImportFile {
                    path: path.to_string(),
                    alias: alias.to_string(),
                },
                0,
                0,
            );
            LoweredStep::Leaf(Box::new(step))
        }
        fn full_site(unit: UnitId, path: &str, alias: &str) -> SitedDirective {
            SitedDirective {
                unit,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                directive: ImportDirective::FileFull {
                    path: path.to_string(),
                    alias: alias.to_string(),
                    span: Span::default(),
                },
                defining: Some(path.to_string()),
            }
        }
        let mut blocks = HashMap::new();
        blocks.insert(UnitId::ENTRY, vec![import_leaf("a.oxfile", "A")]);
        blocks.insert(UnitId(1), vec![import_leaf("b.oxfile", "B")]);
        blocks.insert(UnitId(2), vec![import_leaf("a.oxfile", "A")]);
        let mut directives = HashMap::new();
        directives.insert(
            UnitId::ENTRY,
            vec![full_site(UnitId::ENTRY, "a.oxfile", "A")],
        );
        directives.insert(UnitId(1), vec![full_site(UnitId(1), "b.oxfile", "B")]);
        directives.insert(UnitId(2), vec![full_site(UnitId(2), "a.oxfile", "A")]);
        let graph = ClosureGraph {
            files: vec![file("a.oxfile"), file("b.oxfile")],
            blocks,
            directives,
            ..Default::default()
        };
        let err = dry_run_listing(&DryRunInput {
            graph: &graph,
            entry_label: "entry",
        })
        .expect_err("cycle fails");
        assert_eq!(err.key(), import_diag::KEY_DSL_IMPORT_CYCLE);
    }

    #[test]
    fn dry_run_listing_fails_closed_on_missing_file() {
        use oxdock_diagnostics::Span;
        // The directive names a defining key the closure lacks:
        // the preview errors instead of listing the leaf only.
        let step = leaf_step(
            StepKind::ImportFile {
                path: "ghost.oxfile".to_string(),
                alias: "G".to_string(),
            },
            0,
            0,
        );
        let mut blocks = HashMap::new();
        blocks.insert(UnitId::ENTRY, vec![LoweredStep::Leaf(Box::new(step))]);
        let mut directives = HashMap::new();
        directives.insert(
            UnitId::ENTRY,
            vec![SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                directive: ImportDirective::FileFull {
                    path: "ghost.oxfile".to_string(),
                    alias: "G".to_string(),
                    span: Span::default(),
                },
                defining: Some("ghost.oxfile".to_string()),
            }],
        );
        let graph = ClosureGraph {
            directives,
            blocks,
            ..Default::default()
        };
        let err = dry_run_listing(&DryRunInput {
            graph: &graph,
            entry_label: "entry",
        })
        .expect_err("missing file fails");
        assert_eq!(err.key(), import_diag::KEY_EVAL_CLOSURE_MISSING);
    }
}
