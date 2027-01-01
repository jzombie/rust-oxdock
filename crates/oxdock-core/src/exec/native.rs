use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use oxdock_diagnostics::{Diagnostic, DiagnosticResult};
use oxdock_fs::to_forward_slashes;
use oxdock_fs::{GuardedPath, WorkspaceSelection};
use oxdock_func_macro::{oxdock_enum, oxdock_func};
use oxdock_parser::value::HandleValue;
use oxdock_parser::{
    Field, GuardExpr, KEYWORD_CONST, KEYWORD_EXPORT, KEYWORD_FROM, KEYWORD_FUNC, KEYWORD_IMPORT,
    KEYWORD_INSPECT, KEYWORD_LET, KEYWORD_TYPE, MODULE_SEPARATOR, OxDockLiteralEnum,
    SCRIPT_MODULE_NAME, STD_MODULE_NAME, SemaphoreState, Step, TypeTag, Value, base_name,
    guards_overlap, qualify, render_structural, split_qualified, strip_sigil,
};
use oxdock_pipe::PipeHandle;
use oxdock_process::{CommandStdin, DefaultProcessManager, ProcessManager};

use super::diagnostics as std_diag;
use super::function_names::{
    FUNC_BOOL, FUNC_BOOL_OR, FUNC_PARSE_ARGS, FUNC_PARSE_FLAGS, FUNC_PARSE_POSITIONALS,
    FUNC_TEXT_COUNT, FUNC_TEXT_COUNT_MATCHES, FUNC_TEXT_EXTRACT, FUNC_TEXT_GREP,
    FUNC_TEXT_LINES_RANGE, FUNC_TEXT_MATCH, FUNC_TEXT_REPLACE, FUNC_TEXT_REPLACE_REGEX,
};
use super::io::StreamHandle;
use super::state::{ExecState, TypeSnapshot};
use super::steps::StepCtx;
use super::type_binder::DefSite;
use super::typing::TypeDescriptor;

/// Identifier-only schema names (`NAME` or `ALIAS::NAME`): inline
/// structural spellings (`MAP<x: INT>`, unions, generics) never
/// describe as schemas.
fn is_schema_identifier(name: &str) -> bool {
    fn is_ident(s: &str) -> bool {
        !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    }
    match name.split_once(MODULE_SEPARATOR) {
        Some((alias, base)) => {
            !alias.contains(MODULE_SEPARATOR)
                && !base.contains(MODULE_SEPARATOR)
                && is_ident(alias)
                && is_ident(base)
        }
        None => is_ident(name),
    }
}

/// Origin of a callable in the unified function registry. `Script` is an
/// interpreted `FUNC` body; `HostCtx` and `HostPure` are compiled Rust
/// functions (the `#[oxdock_func]` host export macro). Builtins and
/// runtime-registered hosts share the host kinds; only `FUNC_DESCRIBE` output
/// shows the label, and both host kinds keep rendering as `host`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FuncKind {
    Script,
    HostCtx,
    HostPure,
}

/// Canonical registry key for a file-imported script function:
/// defining file plus base name, through the shared [`qualify`]
/// owner. Importer aliases never appear here.
pub(super) fn file_func_key(defining_file: &str, name: &str) -> String {
    qualify(defining_file, name)
}

/// Loud ambiguity error for one unit importing the same alias from
/// several files. `files` sorts for deterministic rendering.
pub(super) fn ambiguous_alias_message(alias: &str, name: &str, files: &HashSet<String>) -> String {
    let mut files: Vec<&str> = files.iter().map(|file| file.as_str()).collect();
    files.sort();
    format!(
        "function `{alias}::{name}` is ambiguous: alias `{alias}` is imported from multiple files ({})",
        files.join(", ")
    )
}

/// Single owner for the `function` to `CONST` wording shift.
/// All const-ambiguity sites route here, never restating `replacen`.
pub(super) fn const_ambiguous_message(alias: &str, name: &str, files: &HashSet<String>) -> String {
    ambiguous_alias_message(alias, name, files).replacen("function", KEYWORD_CONST, 1)
}

/// One `ALIAS::FUNC` spelling's fate under a unit's alias targets.
/// Single owner for alias-target matching: every resolution path
/// (static calls, template gates, runtime dispatch, placeholder
/// misses, snapshots, re-exports) classifies here and acts on the
/// result, never restating the singleton/ambiguity branches.
pub(super) enum AliasResolution {
    /// Resolve as spelled (bare, `SCRIPT::`, hosts, unknown-to-unit).
    Global,
    /// Canonical defining-file key.
    Canonical(String),
    /// Known alias with no usable target: the caller reports unknown.
    Unknown,
    /// One alias, several files with the name in overlapping guards:
    /// fail loud, naming the colliding spelling.
    Ambiguous {
        alias: String,
        base: String,
        files: HashSet<String>,
    },
    /// Several files hold the name under disjoint guards: the caller
    /// validates every target instead of failing outright
    /// (platform-conditional imports). `has_host` marks a disjoint
    /// host-harvest branch (a `(None, guard)` target) alongside the
    /// files: that branch holds no file functions, so any file-backed
    /// call misses there.
    Any {
        base: String,
        files: HashSet<String>,
        has_host: bool,
    },
}

/// One unit's alias targets: defining file, host module name for
/// host-only imports, plus the import's guard. Single owner for the
/// target-set shape; static and runtime tables share it. Guards decide
/// ambiguity (overlapping guards importing different files under one
/// alias are ambiguous); unguarded imports overlap everything. Runtime
/// records `None` file with `Some(host)` for host imports (its imports
/// execute once taken).
/// One alias target: defining file, host module, and import guard.
/// Named fields so external callers cannot transpose the two
/// `Option<String>` positions. `file` is `Some` for file imports,
/// `host` is `Some` for host harvests, `guard` carries the import
/// guard when present.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AliasTarget {
    pub file: Option<String>,
    pub host: Option<String>,
    pub guard: Option<GuardExpr>,
    /// Harvest allowlist for `AS T` host harvests: when `Some`, qualified
    /// `T::X` resolves only when `X` is listed. `None` means unrestricted
    /// (self-imports, file targets).
    pub allowed: Option<Vec<String>>,
}

pub(crate) type AliasTargets = HashMap<String, Vec<AliasTarget>>;

/// Shared frame-walk precedence for script resolution (#322):
/// innermost nested frames, then the owning file top-level, then
/// per-unit harvests. Static checking and runtime dispatch implement
/// this trait over their own stores and share [`FuncFrameView::walk`],
/// so precedence lives once and the twins cannot drift.
pub(super) trait FuncFrameView {
    /// Resolution hit for this layer (entry, info+key, etc.).
    type Hit;
    /// Innermost nested frames outward.
    fn find_nested(&self, base: &str) -> Option<Self::Hit>;
    /// Owning file top-level (entry included via its unit key).
    fn find_home(&self, unit: &str, base: &str) -> Option<Self::Hit>;
    /// Per-unit bare harvests.
    fn find_harvest(&self, unit: &str, base: &str) -> Option<Self::Hit>;
    /// Precedence owner: nested, home, harvest.
    fn walk(&self, unit: &str, base: &str) -> Option<Self::Hit> {
        self.find_nested(base)
            .or_else(|| self.find_home(unit, base))
            .or_else(|| self.find_harvest(unit, base))
    }
}

/// Classify one call spelling under a unit's alias targets. Single
/// entry point for alias-target matching: splits the spelling,
/// resolves `SCRIPT::` and bare names globally, and maps file aliases
/// through the unit's recorded targets. `exists` probes the caller's
/// function map for a canonical key.
pub(super) fn classify_alias_call(
    unit_targets: &AliasTargets,
    name: &str,
    exists: &dyn Fn(&str) -> bool,
) -> AliasResolution {
    let Some((alias, base)) = split_qualified(name) else {
        return AliasResolution::Global;
    };
    if alias == SCRIPT_MODULE_NAME {
        return AliasResolution::Global;
    }
    let Some(entries) = unit_targets.get(alias) else {
        return AliasResolution::Global;
    };
    if entries.is_empty() {
        return AliasResolution::Unknown;
    }
    // Distinct defining files in first-seen order; `(None, Some(host),
    // guard)` entries are host-harvest branches holding no file functions.
    let mut files: Vec<(&str, Vec<Option<&GuardExpr>>)> = Vec::new();
    let mut host_guards: Vec<Option<&GuardExpr>> = Vec::new();
    for target in entries {
        match &target.file {
            Some(path) => match files.iter_mut().find(|(known, _)| *known == path) {
                Some((_, guards)) => guards.push(target.guard.as_ref()),
                None => files.push((path, vec![target.guard.as_ref()])),
            },
            None => host_guards.push(target.guard.as_ref()),
        }
    }
    if files.is_empty() {
        // Host-only branches (bare `IMPORT [MOD]` markers, host
        // harvest aliases) hold no file functions: qualified host
        // calls resolve globally like before, never unknown here.
        // Type gating lives in the type resolvers, not the call
        // classifier, so markers stay invisible to functions.
        return AliasResolution::Global;
    }
    let overlaps = |left: &[Option<&GuardExpr>], right: &[Option<&GuardExpr>]| {
        left.iter()
            .any(|a| right.iter().any(|b| guards_overlap(*a, *b)))
    };
    if files.len() == 1 {
        // A lone file target stays canonical unless a host-harvest
        // branch is disjoint from it: on that platform the alias
        // holds no file function, so the call misses there.
        let disjoint_host = host_guards
            .iter()
            .any(|host| !overlaps(&files[0].1, &[*host]));
        if !disjoint_host {
            return AliasResolution::Canonical(file_func_key(files[0].0, base));
        }
        let mut all = HashSet::new();
        all.insert(files[0].0.to_string());
        return AliasResolution::Any {
            base: base.to_string(),
            files: all,
            has_host: true,
        };
    }
    let mut ambiguous = HashSet::new();
    for (i, (file, guards)) in files.iter().enumerate() {
        for (other, other_guards) in files.iter().skip(i + 1) {
            if overlaps(guards, other_guards)
                && (exists(&file_func_key(file, base)) || exists(&file_func_key(other, base)))
            {
                ambiguous.insert((*file).to_string());
                ambiguous.insert((*other).to_string());
            }
        }
    }
    if !ambiguous.is_empty() {
        return AliasResolution::Ambiguous {
            alias: alias.to_string(),
            base: base.to_string(),
            files: ambiguous,
        };
    }
    let all: HashSet<String> = files.iter().map(|(file, _)| (*file).to_string()).collect();
    if all.iter().any(|file| exists(&file_func_key(file, base))) {
        return AliasResolution::Any {
            base: base.to_string(),
            files: all,
            has_host: !host_guards.is_empty(),
        };
    }
    AliasResolution::Unknown
}

/// Missing-import hint for an unknown function (#319): when `base`
/// is `EXPORT`ed by already-loaded files, name them so the error
/// directs the author to the fix instead of dead-ending. `files`
/// pairs each loaded file's key with its exported func names (only
/// exported names suggest: privates would fail the `EXPORT` gate);
/// `unit_targets` is the failing unit's alias map for `did you mean
/// ALIAS::BASE` suggestions. Bare and `SCRIPT::` spellings search
/// the same way. Labels sort for determinism. Only unknown-function
/// errors append this; nothing else restates the exporter search.
pub(super) fn missing_import_hint<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a [String])>,
    unit_targets: &AliasTargets,
    name: &str,
) -> Option<String> {
    let base = match split_qualified(name) {
        Some((_, base)) => base,
        None => name,
    };
    if base.is_empty() {
        return None;
    }
    let mut exporters: Vec<&str> = files
        .into_iter()
        .filter(|(_, exports)| exports.iter().any(|exported| exported == base))
        .map(|(file, _)| file)
        .collect();
    exporters.sort();
    exporters.dedup();
    if exporters.is_empty() {
        return None;
    }
    // Aliases the failing unit already imports each exporter under.
    let imported_as = |file: &str| {
        let mut aliases: Vec<&str> = unit_targets
            .iter()
            .filter(|(_, targets)| targets.iter().any(|t| t.file.as_deref() == Some(file)))
            .map(|(alias, _)| alias.as_str())
            .collect();
        aliases.sort();
        aliases
    };
    if exporters.len() == 1 {
        let file = exporters[0];
        let aliases = imported_as(file);
        // Prefer a working spelling: when the file is imported under
        // several aliases, an alias spelling the failed call
        // differently resolves, so suggest it before falling back to
        // the self-view diagnostic.
        let import_alias = aliases
            .iter()
            .find(|alias| qualify(alias, base) != name)
            .or(aliases.first())
            .copied();
        let suggestion = match import_alias {
            Some(import_alias) => {
                let spelling = qualify(import_alias, base);
                if spelling == name {
                    // Disjoint-guard view: the file exports the name
                    // but this alias resolves it elsewhere here.
                    format!(
                        "file \"{file}\" exports `{base}` but the `{import_alias}` view does not resolve it here"
                    )
                } else {
                    format!("did you mean `{spelling}`? (file \"{file}\" exports `{base}`)")
                }
            }
            None => {
                // Forward slashes: a raw Windows path would emit
                // invalid escapes inside the quoted suggestion.
                let path = to_forward_slashes(file);
                format!(
                    "file \"{file}\" exports `{base}`: add `[{KEYWORD_FUNC} {base} {KEYWORD_FROM} \"{path}\"]` to an {KEYWORD_IMPORT}"
                )
            }
        };
        return Some(format!("; {suggestion}"));
    }
    let mut files = exporters.join("\", \"");
    files.insert(0, '"');
    files.push('"');
    Some(format!(
        "; files {files} export `{base}`: qualify the call with the importing alias"
    ))
}

/// Whether one `EXPORT CONST` entry serves reads of stored `name`
/// (the sigil-stripped binding key): the entry itself, or a
/// qualified `ALIAS::NAME` forward of the same base. Single owner
/// for the cover rule every qualified-`CONST` path matches on.
pub(super) fn const_export_covers(entry: &str, name: &str) -> bool {
    base_name(entry) == name
}

/// How a module holds a top-level binding, for broken-forward
/// diagnostics: a `CONST`, a never-exportable `LET`, or nothing.
pub(super) enum BindingPresence {
    Const,
    Let,
    Absent,
}

/// Missing-`CONST` hint from the queried alias's own files: an
/// unexported `CONST` or a private `LET` with the same base names the
/// real fault instead of a bare unknown-name miss. Single owner for
/// the hint every qualified-`CONST` miss renders, so static and
/// runtime agree word for word. Reads only `view.binding`, never a
/// twin-local store scan.
pub(super) fn missing_const_hint<S: ModuleGraphView>(
    view: &S,
    targets: &AliasTargets,
    alias: &str,
    name: &str,
) -> Option<String> {
    targets
        .get(alias)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|t| t.file.as_ref())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
        .iter()
        .find_map(|file| match view.binding(file, name) {
            BindingPresence::Const => Some(format!(
                "module holds `{name}` as {KEYWORD_CONST} but does not export it: add `{KEYWORD_EXPORT} {KEYWORD_CONST} ${name}`"
            )),
            BindingPresence::Let => Some(format!(
                "`{name}` is a {KEYWORD_LET} binding and cannot be exported: only {KEYWORD_CONST} bindings cross the module boundary"
            )),
            BindingPresence::Absent => None,
        })
}

/// Read-only view of the module graph one qualified-`CONST`
/// resolution needs. Implemented once for live runtime stores and
/// once for static closure tables, so the walk below runs
/// identically on both and the twins cannot drift: static
/// validation, eager closure checks, and serving all chase through
/// this one owner.
pub(super) trait ModuleGraphView {
    /// Raw `EXPORT CONST` entries (stored bare names and qualified forwards).
    fn const_exports(&self, file: &str) -> Option<&[String]>;
    /// Outbound alias targets for `file`'s own unit: the namespace
    /// each forward hop resolves in.
    fn alias_targets(&self, file: &str) -> AliasTargets;
    /// How `file` holds top-level `name`, for broken-link detail.
    fn binding(&self, file: &str, name: &str) -> BindingPresence;
}

/// One `ALIAS::NAME` read's holder files: the unit's alias targets
/// classified through the shared matcher, kept only when the file
/// covers the base. Single owner for the holder half of
/// qualified-`CONST` resolution; the chase half is
/// [`chase_const_forward`].
#[derive(Debug)]
pub(super) enum ConstHolders {
    /// Covering files, sorted, possibly empty (callers run their
    /// own missing-name hints then).
    Found(Vec<String>),
    /// The alias is unknown to this unit.
    NoAlias,
    /// Several overlapping files hold the base: fail loud.
    Ambiguous {
        alias: String,
        base: String,
        files: HashSet<String>,
    },
}

/// Suffix probe for the matcher's canonical keys (`file::base`):
/// the base is ours, so stripping it recovers the file exactly,
/// and only a covering file counts as a holder. Single owner for
/// the suffix shape, so call sites never restate the separator.
fn const_canonical_suffix(name: &str) -> String {
    format!("{MODULE_SEPARATOR}{name}")
}

/// Classify one qualified-`CONST` read to its holder files.
pub(super) fn const_holder_files<S: ModuleGraphView>(
    view: &S,
    unit_targets: &AliasTargets,
    alias: &str,
    name: &str,
) -> ConstHolders {
    let qualified = qualify(alias, name);
    let suffix = const_canonical_suffix(name);
    // Suffix probe for the matcher's canonical keys
    // (`file::base`): the base is ours, so stripping it recovers the
    // file exactly, and only a covering file counts as a holder.
    let exports = |canonical: &str| {
        canonical
            .strip_suffix(suffix.as_str())
            .and_then(|file| view.const_exports(file))
            .is_some_and(|names| names.iter().any(|entry| const_export_covers(entry, name)))
    };
    let mut holders = match classify_alias_call(unit_targets, &qualified, &exports) {
        AliasResolution::Global | AliasResolution::Unknown => return ConstHolders::NoAlias,
        AliasResolution::Ambiguous { alias, base, files } => {
            return ConstHolders::Ambiguous { alias, base, files };
        }
        AliasResolution::Canonical(canonical) => {
            let Some(file) = canonical.strip_suffix(suffix.as_str()) else {
                return ConstHolders::NoAlias;
            };
            vec![file.to_string()]
        }
        AliasResolution::Any { mut files, .. } => {
            let mut files: Vec<String> = files.drain().collect();
            files.sort();
            files
        }
    };
    holders.retain(|file| {
        view.const_exports(file)
            .is_some_and(|names| names.iter().any(|entry| const_export_covers(entry, name)))
    });
    ConstHolders::Found(holders)
}

/// Failure modes of [`chase_const_forward`], rendered by each caller
/// with its own position context (static line/col, runtime none,
/// eager file attribution). Wording lives here once, on [`std::fmt::Display`],
/// so diagnostics cannot drift between the twins. The walk
/// returns the keyed diagnostic directly ([`DiagnosticResult`]);
/// [`forward_failed`] is the single conversion from wording to
/// key, so no `anyhow` carrier sits between the walk and its
/// callers.
#[derive(Debug)]
pub(super) enum ForwardError {
    /// The holder file itself is gone from the view.
    Unknown { original: String },
    /// A forward hop lands where the base is missing.
    Broken {
        original: String,
        hop: String,
        detail: BrokenDetail,
    },
    /// One file forwards the same base from several aliases.
    Split { original: String, hops: Vec<String> },
    /// Hops revisit a spelling. Import cycles are rejected before
    /// resolution, so this is defense in depth.
    Cycle { chain: Vec<String> },
    /// One hop resolves to several overlapping files.
    HopAmbiguous {
        alias: String,
        base: String,
        files: HashSet<String>,
    },
}

/// Why a forward hop lands nowhere.
#[derive(Debug)]
pub(super) enum BrokenDetail {
    /// The terminal file holds the base as an unexported `CONST`.
    UnexportedConst,
    /// The terminal file holds the base as a `LET`.
    Let,
    /// Nothing there answers to the base.
    Absent,
}

impl std::fmt::Display for ForwardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ForwardError::Unknown { original } => write!(f, "unknown {KEYWORD_CONST} `{original}`"),
            ForwardError::Broken {
                original,
                hop,
                detail,
            } => {
                let base = base_name(hop);
                let detail = match detail {
                    BrokenDetail::UnexportedConst => format!(
                        "module holds `{base}` as {KEYWORD_CONST} but does not export it: add `{KEYWORD_EXPORT} {KEYWORD_CONST} ${base}`"
                    ),
                    BrokenDetail::Let => format!(
                        "`{base}` is a {KEYWORD_LET} binding and cannot be exported: only {KEYWORD_CONST} bindings cross the module boundary"
                    ),
                    BrokenDetail::Absent => {
                        let (forward, _) = split_qualified(hop).unwrap_or(("", base));
                        format!("no import alias `{forward}` exports `{base}`")
                    }
                };
                write!(
                    f,
                    "unknown {KEYWORD_CONST} `{original}`: re-export `{hop}` does not resolve: {detail}"
                )
            }
            ForwardError::Split { original, hops } => write!(
                f,
                "ambiguous {KEYWORD_CONST} `{original}`: re-exported from {}; export exactly one source",
                hops.join(" and ")
            ),
            ForwardError::Cycle { chain } => {
                write!(
                    f,
                    "{KEYWORD_CONST} re-export cycle detected: {}",
                    chain.join(" -> ")
                )
            }
            ForwardError::HopAmbiguous { alias, base, files } => {
                write!(f, "{}", const_ambiguous_message(alias, base, files))
            }
        }
    }
}

/// Single conversion from `ForwardError` wording to key: the walk
/// builds the `dsl.import.const_forward_failed` diagnostic at
/// each failure site, so callers receive [`DiagnosticResult`]
/// with no `anyhow` carrier in between.
fn forward_failed(err: ForwardError) -> Diagnostic {
    std_diag::import_const_forward_failed(&err.to_string())
}

/// Follow qualified `EXPORT CONST $ALIAS::NAME` forwards from `file`
/// to the files holding the stored bare binding, resolving each hop
/// in the exporting file's own unit. A local bare definition shadows
/// forwards; disjoint-guard branches each chase to their own
/// terminal, so all terminals return (callers apply their own
/// multi-holder policy). Each hop preserves the base name.
pub(super) fn chase_const_forward<S: ModuleGraphView>(
    view: &S,
    file: &str,
    name: &str,
    original: &str,
) -> DiagnosticResult<Vec<String>> {
    let mut terminals: Vec<String> = Vec::new();
    chase_from(view, file, name, original, &mut Vec::new(), &mut terminals)?;
    terminals.sort();
    terminals.dedup();
    Ok(terminals)
}

/// Neutral failure of the shared qualified-`CONST` walk. Holders stay
/// neutral so each side maps them with its own position context
/// (static line/col, runtime none); chase failures already carry
/// their keyed diagnostic. Single owner for the classify-then-chase
/// flow: static tag reads and runtime value reads both run this one
/// walk instead of restating it.
pub(super) enum ConstWalkError {
    /// The alias is unknown to the resolving unit.
    NoAlias,
    /// Several overlapping files hold the base.
    HolderAmbiguous {
        alias: String,
        base: String,
        files: HashSet<String>,
    },
    /// Forward chasing failed with its keyed diagnostic.
    Forward(Diagnostic),
}

/// Terminal and holder files of one `ALIAS::NAME` read through the
/// shared walk. Terminals are the defining files after forwarding;
/// holders are the alias-target files for ambiguity reports.
pub(super) struct ConstTerminals {
    pub holders: Vec<String>,
    pub terminals: Vec<String>,
}

/// Shared classify-then-chase flow for one qualified-`CONST` read:
/// holder classification through [`const_holder_files`], then
/// [`chase_const_forward`] per holder with terminals sorted and
/// deduped. Both the static tag read and the runtime value read run
/// this instead of restating the branches.
pub(super) fn const_terminal_files<S: ModuleGraphView>(
    view: &S,
    unit_targets: &AliasTargets,
    alias: &str,
    name: &str,
    qualified: &str,
) -> Result<ConstTerminals, ConstWalkError> {
    let holders = match const_holder_files(view, unit_targets, alias, name) {
        ConstHolders::Found(holders) => holders,
        ConstHolders::NoAlias => return Err(ConstWalkError::NoAlias),
        ConstHolders::Ambiguous { alias, base, files } => {
            return Err(ConstWalkError::HolderAmbiguous { alias, base, files });
        }
    };
    let mut terminals: Vec<String> = Vec::new();
    for file in &holders {
        match chase_const_forward(view, file, name, qualified) {
            Ok(mut found) => terminals.append(&mut found),
            Err(diag) => return Err(ConstWalkError::Forward(diag)),
        }
    }
    terminals.sort();
    terminals.dedup();
    Ok(ConstTerminals { holders, terminals })
}

/// Shared tag rule for platform branches: same tags read, differing
/// tags name the holder files for the caller's ambiguity diagnostic.
/// Single owner for the "branches must agree on shape" rule so no
/// reader degrades to `Any`.
pub(super) fn unified_const_tag(
    tags: Vec<TypeTag>,
    holders: Vec<String>,
) -> Result<TypeTag, HashSet<String>> {
    let Some(first) = tags.first().cloned() else {
        return Err(holders.into_iter().collect());
    };
    let first_render = render_structural(&first);
    if tags
        .iter()
        .all(|tag| render_structural(tag) == first_render)
    {
        Ok(first)
    } else {
        Err(holders.into_iter().collect())
    }
}

fn chase_from<S: ModuleGraphView>(
    view: &S,
    current: &str,
    name: &str,
    original: &str,
    chain: &mut Vec<String>,
    terminals: &mut Vec<String>,
) -> DiagnosticResult<()> {
    let suffix = const_canonical_suffix(name);
    let covering = |canonical: &str| {
        canonical
            .strip_suffix(suffix.as_str())
            .and_then(|file| view.const_exports(file))
            .is_some_and(|names| names.iter().any(|entry| const_export_covers(entry, name)))
    };
    let mut current = current.to_string();
    loop {
        let Some(names) = view.const_exports(current.as_str()) else {
            return Err(forward_failed(ForwardError::Unknown {
                original: original.to_string(),
            }));
        };
        if names.iter().any(|entry| entry == name) {
            terminals.push(current);
            return Ok(());
        }
        let mut aliases: Vec<&str> = Vec::new();
        for entry in names {
            if let Some((alias, base)) = split_qualified(entry)
                && base == name
                && !aliases.contains(&alias)
            {
                aliases.push(alias);
            }
        }
        if aliases.is_empty() {
            if chain.is_empty() {
                return Err(forward_failed(ForwardError::Unknown {
                    original: original.to_string(),
                }));
            }
            let hop = chain.last().expect("chain never empty").clone();
            let detail = match view.binding(current.as_str(), name) {
                BindingPresence::Const => BrokenDetail::UnexportedConst,
                BindingPresence::Let => BrokenDetail::Let,
                BindingPresence::Absent => BrokenDetail::Absent,
            };
            return Err(forward_failed(ForwardError::Broken {
                original: original.to_string(),
                hop,
                detail,
            }));
        }
        if aliases.len() > 1 {
            let mut hops: Vec<String> = aliases.iter().map(|alias| qualify(alias, name)).collect();
            hops.sort();
            return Err(forward_failed(ForwardError::Split {
                original: original.to_string(),
                hops,
            }));
        }
        let forward = aliases[0];
        let hop = qualify(forward, name);
        if chain.contains(&hop) {
            chain.push(hop);
            return Err(forward_failed(ForwardError::Cycle {
                chain: chain.clone(),
            }));
        }
        chain.push(hop.clone());
        let targets = view.alias_targets(current.as_str());
        match classify_alias_call(&targets, &hop, &covering) {
            AliasResolution::Global | AliasResolution::Unknown => {
                return Err(forward_failed(ForwardError::Broken {
                    original: original.to_string(),
                    hop,
                    detail: BrokenDetail::Absent,
                }));
            }
            AliasResolution::Ambiguous { alias, base, files } => {
                return Err(forward_failed(ForwardError::HopAmbiguous {
                    alias,
                    base,
                    files,
                }));
            }
            AliasResolution::Canonical(canonical) => {
                let Some(next) = canonical.strip_suffix(suffix.as_str()) else {
                    return Err(forward_failed(ForwardError::Unknown {
                        original: original.to_string(),
                    }));
                };
                current = next.to_string();
            }
            AliasResolution::Any { mut files, .. } => {
                let mut covering: Vec<String> = files
                    .drain()
                    .filter(|file| {
                        view.const_exports(file).is_some_and(|names| {
                            names.iter().any(|entry| const_export_covers(entry, name))
                        })
                    })
                    .collect();
                covering.sort();
                match covering.len() {
                    0 => {
                        return Err(forward_failed(ForwardError::Broken {
                            original: original.to_string(),
                            hop,
                            detail: BrokenDetail::Absent,
                        }));
                    }
                    1 => {
                        current = covering.into_iter().next().expect("len checked");
                    }
                    _ => {
                        for branch in covering {
                            let mut branch_chain = chain.clone();
                            chase_from(
                                view,
                                branch.as_str(),
                                name,
                                original,
                                &mut branch_chain,
                                terminals,
                            )?;
                        }
                        return Ok(());
                    }
                }
            }
        }
    }
}
/// Whether a disjoint-alias template call names a script function,
/// owned here so every placeholder path agrees with `resolve_call`:
/// visible only when no host-harvest branch competes (`!has_host`)
/// and **every** candidate file defines `base` (universal, not
/// existential: a missing branch fails the `LET` path, so the
/// template must not suggest it). `exists` probes canonical
/// file-function keys for script definitions.
pub(super) fn disjoint_template_script_visible(
    base: &str,
    files: &HashSet<String>,
    has_host: bool,
    exists: &dyn Fn(&str) -> bool,
) -> bool {
    !has_host && !files.is_empty() && files.iter().all(|file| exists(&file_func_key(file, base)))
}

/// Miss wording for a disjoint-alias placeholder call, shared by the
/// static gate, the lazy runtime path, and (via the script set) the
/// EXPAND snapshot. Script-visible branches read as script misses
/// (the `LET` path); otherwise the alias is known but holds no
/// callable function here. Always renders: `Any` only arises for a
/// known alias, so the generic unknown wording never applies.
pub(super) fn disjoint_alias_placeholder_miss(
    module: &str,
    name: &str,
    base: &str,
    files: &HashSet<String>,
    has_host: bool,
    is_script: &dyn Fn(&str) -> bool,
) -> String {
    let script = disjoint_template_script_visible(base, files, has_host, is_script);
    describe_placeholder_miss(module, name, script, false, !script)
        .expect("disjoint miss always renders")
}

/// Every local spelling of one defining file's function in a unit.
/// Inverted direction of [`classify_alias_call`]; shares its matcher.
/// `is_script` probes the caller's registry for script bodies, so
/// disjoint platform aliases covering every branch with a script
/// definition read as direct spellings (matching the static gate and
/// the lazy path through [`disjoint_alias_placeholder_miss`]).
pub(super) fn spellings_for_defining_file(
    unit_targets: &AliasTargets,
    defining: &str,
    base: &str,
    is_script: &dyn Fn(&str) -> bool,
) -> (Vec<String>, Vec<(String, HashSet<String>)>) {
    let mut direct = Vec::new();
    let mut ambiguous = Vec::new();
    for (alias, files) in unit_targets {
        if !files.iter().any(|t| t.file.as_deref() == Some(defining)) {
            continue;
        }
        let spelling = qualify(alias, base);
        match classify_alias_call(unit_targets, &spelling, &|key| {
            key == file_func_key(defining, base)
        }) {
            AliasResolution::Canonical(_) => direct.push(spelling),
            AliasResolution::Ambiguous { files, .. } => {
                ambiguous.push((spelling, files));
            }
            AliasResolution::Any {
                base,
                files,
                has_host,
            } => {
                if disjoint_template_script_visible(&base, &files, has_host, is_script) {
                    direct.push(spelling);
                }
            }
            AliasResolution::Global | AliasResolution::Unknown => {}
        }
    }
    (direct, ambiguous)
}

impl FuncKind {
    pub fn label(&self) -> &'static str {
        match self {
            FuncKind::Script => "script",
            FuncKind::HostCtx | FuncKind::HostPure => "host",
        }
    }
}

/// One declared parameter of a registered function. `param_type` is `None`
/// for unconstrained `Value` parameters (the macro accepts any value).
/// `allowed` names the closed value set for constrained `STRING`
/// parameters, declared once via `#[values(...)]`: the generated
/// extractor enforces membership and the reference renders the set,
/// so the list cannot rot apart from the check. `docs` carries the
/// parameter's description (parsed from the `# Arguments` doc section
/// for macro functions, written inline for hand-built entries) and
/// renders into every reference surface. `options` declares the known
/// keys of a `MAP` options parameter: same single-source rule as
/// `allowed`, with per-key types, required flags, defaults, and docs.
/// `optional` marks a trailing `MAP` parameter callers may omit: the
/// runtime fills an empty `MAP`, and signatures render `= {}`. Only
/// trailing `MAP` params may be optional (run-start validation
/// rejects anything else), so omission always means "no options".
/// The macro never emits optional params: only hand-built entries
/// use them, and only for options `MAP`s.
#[derive(Debug, Clone)]
pub struct FuncParam {
    pub name: String,
    pub param_type: Option<TypeTag>,
    pub allowed: Option<&'static [&'static str]>,
    pub docs: &'static str,
    pub options: Option<&'static [ParamOption]>,
    pub optional: bool,
}

/// Required argument count: total params minus trailing optionals.
/// Callers may pass any count in `required..=total`; omitted trailing
/// params fill with their neutral value (see
/// `optional_neutral_value`). Shared by the static arity gate and
/// the runtime gate so the two can never disagree.
pub fn required_arity(params: &[FuncParam]) -> usize {
    params
        .iter()
        .rev()
        .take_while(|param| param.optional)
        .fold(params.len(), |count, _| count - 1)
}

/// Neutral value for one omitted trailing optional param: an empty
/// `MAP` when the declared type admits one (options `MAP`s), else `NULL`
/// when only null verifies (optional literal enums). Single owner
/// for the omission fill, shared by `fill_optional_args` here and
/// mirrored by the macro-generated arity fill, so the two fills
/// cannot drift.
fn optional_neutral_value(param: &FuncParam) -> Value {
    let admits = |value: &Value| {
        param
            .param_type
            .as_ref()
            .is_some_and(|tag| crate::check_value_at(tag, value, "optional fill").is_ok())
    };
    let empty_map = Value::map(BTreeMap::new());
    if admits(&empty_map) || !admits(&Value::null()) {
        empty_map
    } else {
        Value::null()
    }
}

/// Fill omitted trailing optional params with their neutral values
/// (see `optional_neutral_value`). The caller guarantees
/// `values.len()` is within
/// `required_arity(params)..=params.len()`; anything else is a bug,
/// not a user error, so over- and under-counts panic loudly.
pub fn fill_optional_args(params: &[FuncParam], mut values: Vec<Value>) -> Vec<Value> {
    assert!(
        values.len() <= params.len(),
        "arity gate must run before fill_optional_args"
    );
    assert!(
        values.len() >= required_arity(params),
        "arity gate must run before fill_optional_args"
    );
    while values.len() < params.len() {
        let position = values.len();
        values.push(optional_neutral_value(&params[position]));
    }
    values
}

/// One known key of a `MAP` options parameter: name, value type,
/// whether callers must pass it, the rendered default for optional
/// keys, and what it controls. Declared once per options parameter
/// (macro `#[options(...)]` plus the `# Options` doc section, or
/// inline for hand-built entries) and rendered into signatures,
/// `FUNC_DESCRIBE` output, and generated references alike.
#[derive(Debug, Clone)]
pub struct ParamOption {
    pub name: &'static str,
    pub value: TypeTag,
    pub required: bool,
    pub default: Option<&'static str>,
}

/// Introspectable metadata for one function. Single source for
/// `FUNC_DESCRIBE(name)` output and the static function reference. `rpn` names
/// whether the function also runs on the compiled math path (`true` for
/// pure functions and opted-in stateful ones); everything runs on the AST
/// path.
#[derive(Debug, Clone)]
pub struct FuncMeta {
    pub name: String,
    /// Owning module (`STD` for builtins, `SCRIPT` for DSL definitions,
    /// the host module name otherwise). `name` is always the qualified
    /// `MODULE::BASE` form, so listings and `FUNC_DESCRIBE` never lose origin.
    pub module: String,
    pub kind: FuncKind,
    pub params: Option<Vec<FuncParam>>,
    pub returns: Option<TypeTag>,
    pub rpn: bool,
    pub summary: &'static str,
    pub docs: &'static str,
    /// Executable examples, rendered as ```oxdock fences into the
    /// generated reference and executed by docs_conformance like
    /// command examples. The single precondition mechanism: the
    /// returns gate executes these blocks to cover functions blind
    /// sampling cannot reach.
    pub examples: &'static [crate::Example],
}

/// Pure scalar function: no filesystem, no scope, no process access.
/// Usable from both AST evaluation and compiled RPN math.
pub type PureFn = Arc<dyn Fn(Vec<Value>) -> DiagnosticResult<Value> + Send + Sync>;

/// Stateful/IO function with full step context (fs, cwd, envs, vars, pipes).
pub type NativeFn<P> =
    Arc<dyn Fn(&mut StepCtx<P>, Vec<Value>) -> DiagnosticResult<Value> + Send + Sync>;

/// Export hook for a DSL function, implemented by `#[oxdock_func]` on a
/// registration marker. The engine calls `registration()` and never names
/// a generated symbol.
pub trait OxDockFn<P: ProcessManager> {
    /// The registry entry deriving from the Rust signature plus doc
    /// comments: name, metadata, and entry point, rendered.
    fn registration() -> HostRegistration<P>;
}

/// One host-registered function, grouped into a [`HostModule`] and passed
/// to `Engine::register_module`. Build the entry with the `#[oxdock_func]`-
/// generated registration marker, or by hand. `Pure` entries run
/// on both the AST and the compiled RPN math paths; `Stateful` entries run
/// on the AST path with full step context. `Both` entries carry a stateful
/// body plus a pure string projection: every context with step IO runs
/// the body, while `{{ }}` placeholder expansion (which has no step
/// context) runs the projection.
pub enum HostRegistration<P: ProcessManager> {
    Stateful {
        name: String,
        meta: FuncMeta,
        func: NativeFn<P>,
    },
    Pure {
        name: String,
        meta: FuncMeta,
        func: PureFn,
    },
    Both {
        name: String,
        meta: FuncMeta,
        func: NativeFn<P>,
        template: PureFn,
    },
}

// Manual `Clone` (a derive would demand `P: Clone`): entries share their
// function pointers through the `Arc`s and deep-copy the metadata.
impl<P: ProcessManager> Clone for HostRegistration<P> {
    fn clone(&self) -> Self {
        match self {
            HostRegistration::Stateful { name, meta, func } => HostRegistration::Stateful {
                name: name.clone(),
                meta: meta.clone(),
                func: Arc::clone(func),
            },
            HostRegistration::Pure { name, meta, func } => HostRegistration::Pure {
                name: name.clone(),
                meta: meta.clone(),
                func: Arc::clone(func),
            },
            HostRegistration::Both {
                name,
                meta,
                func,
                template,
            } => HostRegistration::Both {
                name: name.clone(),
                meta: meta.clone(),
                func: Arc::clone(func),
                template: Arc::clone(template),
            },
        }
    }
}

impl<P: ProcessManager> HostRegistration<P> {
    /// Registry name this entry answers to. The lock test in `tests.rs`
    /// (`function_names_match_registry`) asserts every
    /// `function_names::FUNC_*` constant against this, so a rename of
    /// the Rust function (which moves the macro-derived name) fails
    /// loudly instead of leaving diagnostics text behind.
    pub fn name(&self) -> &str {
        match self {
            HostRegistration::Stateful { name, .. } => name,
            HostRegistration::Pure { name, .. } => name,
            HostRegistration::Both { name, .. } => name,
        }
    }

    /// Introspectable metadata for this entry, for documentation tooling
    /// that reads modules without registering them.
    pub fn meta(&self) -> &FuncMeta {
        match self {
            HostRegistration::Stateful { meta, .. } => meta,
            HostRegistration::Pure { meta, .. } => meta,
            HostRegistration::Both { meta, .. } => meta,
        }
    }
}

/// One user-defined function body (`FUNC NAME($p: TYPE, ...): RET { ... }`).
/// Param and return types resolve to tags at definition time, where the type
/// directory is in scope; the registry never holds raw type strings.
/// The flag marks trailing `?` params the caller may omit (filled with
/// [`optional_zero_value`] at call time).
#[derive(Debug, Clone)]
pub(super) struct FuncDefData {
    pub(super) params: Vec<(String, TypeTag, bool)>,
    pub(super) return_type: TypeTag,
    pub(super) return_spelling: String,
    pub(super) is_async: bool,
    /// Shared bound body: one allocation per registration, cloned by
    /// `Arc` on dispatch, fork, and frame-walk materialization. Always
    /// present: every definition path resolves through the retained
    /// bound steps and fails closed on a miss, so no call ever runs
    /// raw. The geometric lock holds because `oxdock-exec` never names
    /// `Step`.
    pub(super) bound_body: Arc<[super::type_binder::BoundStep]>,
    /// Definition site in the defining unit: the `FUNC` step's site.
    /// Runtime resolves the bound `FuncBody` scope through the exact
    /// `(name, site)` key, so calls mark the callee's compile-time
    /// scope instead of the caller's.
    pub(super) site: DefSite,
    /// Owning file module (#115, resolved display path): module-owned
    /// `FUNC`s resolve names against the module's shared store after
    /// lexical frames miss. `None` for entry/REPL definitions, which
    /// stay params-only.
    pub(super) module: Option<String>,
    /// Definition-site jail (#322): the workspace selection and cwd
    /// as they stood when this `FUNC` was defined. `Some` for
    /// definitions executed at file top level (entry or module init);
    /// `None` for call-time materializations and bodies, which must
    /// never capture caller ambient (the file fallback applies).
    pub(super) def_jail: Option<(WorkspaceSelection, GuardedPath)>,
}

/// Zero value for an omitted trailing optional script param, by
/// resolved tag. Scalars take falsy empties and collections empty
/// shapes (mirroring the host optional-`MAP` fill); records qualify
/// when every field is optional or defaulted (binding fills the
/// defaults). Handles, pipes, custom types, unions, and the
/// remaining words have no zero: omitting those fails at definition,
/// so the caller passes explicitly.
pub fn optional_zero_value(tag: &TypeTag) -> DiagnosticResult<Value> {
    match tag {
        TypeTag::Bool => Ok(Value::bool(false)),
        TypeTag::String | TypeTag::Any => Ok(Value::string(String::new())),
        TypeTag::Int => Ok(Value::int(0)),
        TypeTag::Float => Ok(Value::float(0.0)),
        TypeTag::List | TypeTag::ListOf(_) => Ok(Value::list(Vec::new())),
        TypeTag::Map | TypeTag::MapOf(_) => Ok(Value::map(BTreeMap::new())),
        TypeTag::Record(fields, _)
            if fields
                .iter()
                .all(|field| field.optional || field.default.is_some()) =>
        {
            Ok(Value::map(BTreeMap::new()))
        }
        other => Err(std_diag::func_zero_value_missing(
            &oxdock_parser::render_structural(other),
        )),
    }
}

impl TypeSnapshot {
    /// Unit-scoped param resolution: `ptype` resolves in `unit`'s
    /// tables, so unimported qualified param types fail per defining
    /// file. Single owner for param loops: static and runtime funnel
    /// here with explicit targets, so arity and zero-value gates
    /// cannot drift. LSP calls this directly with effective targets
    /// for hover/completion. `harvest_visible` names the
    /// order-sensitive bare file-harvest set (`None` keeps every
    /// harvest visible); `harvest_entries` carries the live scoped
    /// bindings for leaf-level shapes; `local_aliases` carries the
    /// live unit-local alias view and `defining_aliases` the
    /// retained bound vectors for every unit. Post-compile execution
    /// serves bound tags instead of the projected registry table;
    /// bind and static paths pass `None` and keep the tables. The
    /// gate itself lives in `resolve_bare_frozen` (bare) and the
    /// qualified file-target branch; this entry point only threads
    /// the bundle.
    pub(crate) fn resolve_script_params_visible(
        &self,
        unit: &str,
        alias_targets: &AliasTargets,
        type_exports: &HashMap<String, Vec<String>>,
        func_name: &str,
        params: &[oxdock_parser::SpelledParam],
        visibility: super::typing::ResolveVisibility<'_>,
    ) -> DiagnosticResult<Vec<(String, TypeTag, bool)>> {
        let mut resolved = Vec::with_capacity(params.len());
        for param in params {
            let clean = strip_sigil(&param.name).to_string();
            let tag = self
                .resolve_tag_with_targets_visible(
                    unit,
                    alias_targets,
                    type_exports,
                    &param.type_spelling,
                    visibility,
                )
                .map_err(|err| std_diag::func_param_type(func_name, err))?;
            self.check_declaration_tag(&format!("function `{func_name}` param `${clean}`"), &tag)?;
            if param.optional {
                optional_zero_value(&tag)
                    .map(|_| ())
                    .map_err(|err| std_diag::func_optional_param(func_name, &clean, err))?;
            }
            resolved.push((clean, tag, param.optional));
        }
        Ok(resolved)
    }
}

/// Unit-scoped param resolution: `ptype` resolves against the
/// unit's retained bound vectors, so unimported qualified param
/// types fail per defining file. State-owned runtime entry point
/// (symmetric with `ExecState::resolve_tag_for_unit`): threads
/// `live_local_aliases` plus `defining_aliases` from state; the
/// target-explicit `resolve_script_params_with_targets_visible`
/// below stays table-pure for bind/static/test-table callers.
pub fn resolve_script_params_for_unit<P: ProcessManager>(
    state: &ExecState<P>,
    unit: &str,
    func_name: &str,
    params: &[oxdock_parser::SpelledParam],
) -> DiagnosticResult<Vec<(String, TypeTag, bool)>> {
    let alias_targets = super::import::unit_alias_targets(state, unit);
    let type_exports = ExecState::<P>::module_type_exports(state);
    let entries = state.visible_harvest_entries_for_unit(unit);
    let locals = state.live_local_aliases(unit);
    state.type_env.resolve_script_params_visible(
        unit,
        &alias_targets,
        &type_exports,
        func_name,
        params,
        super::typing::ResolveVisibility {
            harvest_visible: None,
            harvest_entries: Some(&entries),
            local_aliases: locals,
            defining_aliases: Some(&state.closure.type_aliases),
        },
    )
}

/// Order-sensitive target-explicit param resolution for walk-time
/// signatures: the static top-level walk passes its accumulated
/// walk-order set, so a `FUNC` declared before its harvest import
/// fails closed. Table-pure (symmetric with
/// `TypeSnapshot::resolve_tag_with_targets_visible`): `None` /
/// `None`, so caller-supplied targets never collide with a prior
/// run's retention on a reused `ExecState`. Runtime callers use
/// `resolve_script_params_for_unit` above.
pub(crate) fn resolve_script_params_with_targets_visible<P: ProcessManager>(
    state: &ExecState<P>,
    unit: &str,
    alias_targets: &AliasTargets,
    type_exports: &HashMap<String, Vec<String>>,
    func_name: &str,
    params: &[oxdock_parser::SpelledParam],
    harvest_visible: Option<&HashSet<String>>,
) -> DiagnosticResult<Vec<(String, TypeTag, bool)>> {
    let entries = state.visible_harvest_entries_for_unit(unit);
    state.type_env.resolve_script_params_visible(
        unit,
        alias_targets,
        type_exports,
        func_name,
        params,
        super::typing::ResolveVisibility {
            harvest_visible,
            harvest_entries: Some(&entries),
            local_aliases: None,
            defining_aliases: None,
        },
    )
}

/// Bound `FUNC` signature or spelling fallback: exact
/// `(line, col)` coordinates select the bound signature through the
/// single verified gate (executed-set gate plus return-proof check,
/// any level); misses fall back to the `for_unit` spelling triple
/// and fail closed there.
/// Single owner for every defining-unit signature
/// (`define_func`, func-harvest registration, file-full registration,
/// frame-walk materialization) so the paths can never disagree.
pub struct FuncSigResolve<'a> {
    pub unit: &'a str,
    pub name: &'a str,
    pub params: &'a [oxdock_parser::SpelledParam],
    pub return_spelling: &'a str,
    pub site: DefSite,
}

/// One resolved `FUNC` signature: bound or spelling-resolved params
/// plus the return tag. Named fields so call sites never restate the
/// pair positions.
pub struct ResolvedFuncSig {
    pub params: Vec<(String, TypeTag, bool)>,
    pub return_tag: TypeTag,
}

pub fn bound_func_sig_or_resolve_for_unit<P: ProcessManager>(
    state: &ExecState<P>,
    input: &FuncSigResolve<'_>,
) -> DiagnosticResult<ResolvedFuncSig> {
    // Single gate: `verified_any_func_sig` is a strict superset of
    // the unit-top gate (same executed-set gate plus proof, any
    // level: `(unit, name, site)` is unique per declaration), so one
    // call serves unit-top and proven nested rows. Skipped rows (no
    // bound row) miss here and fall back to spelling below. Frame-walk
    // only: harvest and file-full registration use the bound-only
    // `bound_func_sig_for_unit` below and fail closed on a miss.
    if let Some(sig) = state.closure.verified_any_func_sig(
        input.unit,
        &state.executed_import_sites,
        input.name,
        input.site,
    ) {
        return Ok(ResolvedFuncSig {
            params: sig.params.clone(),
            return_tag: sig.return_tag.clone(),
        });
    }
    let params = resolve_script_params_for_unit(state, input.unit, input.name, input.params)?;
    let return_tag = state.resolve_tag_for_unit(input.unit, input.return_spelling)?;
    state.check_return_tag(&format!("function `{}` returns", input.name), &return_tag)?;
    Ok(ResolvedFuncSig { params, return_tag })
}

/// Bound-only `FUNC` signature for unit-top import registration:
/// the proof-checked retained signature plus the prebound header's
/// per-parameter and per-return CNF clauses, gated unit-scoped
/// against the defining `unit`. Exact `(unit, name, site)` identity;
/// a missing signature, proof, or header fails closed with the
/// closure-missing key (binder bug), and a consulted-but-unexecuted
/// clause fails closed with the func-param or func-return gate key.
/// No spelling fallback and no unit-wide cache gate: unrelated
/// skipped imports and disjoint dynamic alternatives never fail a
/// `FUNC` that consults nothing. Frame-walk materialization keeps
/// the fallback above because block-nested definitions with skipped
/// non-unit-top imports intentionally have no bound row.
pub fn bound_func_sig_for_unit<P: ProcessManager>(
    state: &ExecState<P>,
    unit: &str,
    name: &str,
    site: DefSite,
) -> DiagnosticResult<ResolvedFuncSig> {
    let Some(sig) = state.closure.func_sig_any(unit, name, site) else {
        return Err(super::diagnostics::eval_closure_missing(unit));
    };
    if !state.closure.has_return_proof(unit, sig.sym) {
        return Err(super::diagnostics::eval_closure_missing(unit));
    }
    let Some((header_params, _header_return, header_return_deps, _)) =
        state.closure.bound_func_header(unit, name, site)
    else {
        return Err(super::diagnostics::eval_closure_missing(unit));
    };
    for param in header_params {
        state.check_prebound_func_param_gate_for_unit(unit, name, &param.name, &param.deps)?;
    }
    state.check_prebound_func_return_gate_for_unit(unit, name, header_return_deps)?;
    let resolved: Vec<(String, TypeTag, bool)> = sig.params.clone();
    check_script_param_tags(name, &resolved)?;
    Ok(ResolvedFuncSig {
        params: resolved,
        return_tag: sig.return_tag.clone(),
    })
}

/// Validate already-resolved script param tags: the zero-value gate
/// for registry insertion paths that never see spellings.
pub fn check_script_param_tags(
    func_name: &str,
    params: &[(String, TypeTag, bool)],
) -> DiagnosticResult<()> {
    for (pname, tag, optional) in params {
        if *optional {
            optional_zero_value(tag)
                .map(|_| ())
                .map_err(|err| std_diag::func_optional_param(func_name, pname, err))?;
        }
    }
    Ok(())
}

/// Executable body behind one registry entry: an interpreted script, a
/// pure scalar function, a stateful function with step context, or a
/// dual entry whose pure arm serves `{{ }}` placeholders while the ctx
/// arm serves every context that carries step IO.
/// Reference-shared script definition payload: the `Arc` allocates
/// once at registration and clones in O(1) on every call dispatch
/// (`get` / `get_scoped`), `fork`, and frame-walk materialization,
/// instead of deep-cloning `Vec<Step>` bodies per call. Reads deref
/// to `FuncDefData` with no boilerplate; the only post-construction
/// mutation (definition-site jail sealing) goes through `seal_jail`,
/// which runs before alias/harvest fan-out so `make_mut` mutates in
/// place instead of cloning.
#[derive(Debug, Clone)]
pub(super) struct SharedFuncDef(Arc<FuncDefData>);

impl SharedFuncDef {
    pub(super) fn new(data: FuncDefData) -> Self {
        Self(Arc::new(data))
    }

    /// Seal the definition-site jail exactly once. Runs before
    /// alias/harvest fan-out, so the strong count is one and
    /// `make_mut` mutates in place.
    fn seal_jail(&mut self, jail: (WorkspaceSelection, GuardedPath)) {
        if self.def_jail.is_none() {
            Arc::make_mut(&mut self.0).def_jail = Some(jail);
        }
    }

    /// Pointer identity of the shared payload: two handles name the
    /// same `FuncDefData` allocation. Test seam proving dispatch,
    /// fork, and frame-walk materialization clone the `Arc`, never
    /// the definition.
    #[cfg(test)]
    pub(super) fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::ops::Deref for SharedFuncDef {
    type Target = FuncDefData;

    fn deref(&self) -> &FuncDefData {
        &self.0
    }
}

pub(super) enum FuncBody<P: ProcessManager> {
    Script(SharedFuncDef),
    Pure(PureFn),
    Ctx(NativeFn<P>),
    Both { pure: PureFn, ctx: NativeFn<P> },
}

// Manual `Clone` (a derive would demand `P: Clone`).
impl<P: ProcessManager> Clone for FuncBody<P> {
    fn clone(&self) -> Self {
        match self {
            FuncBody::Script(def) => FuncBody::Script(def.clone()),
            FuncBody::Pure(func) => FuncBody::Pure(Arc::clone(func)),
            FuncBody::Ctx(func) => FuncBody::Ctx(Arc::clone(func)),
            FuncBody::Both { pure, ctx } => FuncBody::Both {
                pure: Arc::clone(pure),
                ctx: Arc::clone(ctx),
            },
        }
    }
}

/// One entry in the unified function registry: introspectable metadata
/// (mandatory for every entry, backing the pre-evaluation arity gate)
/// plus the executable body. `meta` is `Arc`-shared: per-dispatch `get`
/// bumps the pointer instead of cloning name/module strings plus the
/// param vector.
pub(super) struct FuncEntry<P: ProcessManager> {
    pub(super) meta: Arc<FuncMeta>,
    pub(super) body: FuncBody<P>,
}

// Manual `Clone` (a derive would demand `P: Clone`): entries share
// their metadata and bodies through the `Arc`s.
impl<P: ProcessManager> Clone for FuncEntry<P> {
    fn clone(&self) -> Self {
        Self {
            meta: Arc::clone(&self.meta),
            body: self.body.clone(),
        }
    }
}

/// Names defined in one lexical scope frame: `defined` rejects duplicates
/// in the same scope, `shadowed` restores outer definitions on exit.
struct ScopeFrame<P: ProcessManager> {
    defined: HashSet<String>,
    shadowed: Vec<(String, FuncEntry<P>)>,
}

// Manual `Clone` (a derive would demand `P: Clone`).
impl<P: ProcessManager> Clone for ScopeFrame<P> {
    fn clone(&self) -> Self {
        Self {
            defined: self.defined.clone(),
            shadowed: self.shadowed.clone(),
        }
    }
}

/// The single function registry: DSL `FUNC` definitions, builtins, and
/// host extensions share one lookup table, one metadata path, and one
/// dispatch order. Script entries scope lexically (defined names revert on
/// scope exit, shadowing an outer definition restores it); native entries
/// persist for the run. Shared across `fork()` via clone; the entry maps
/// clone while scope frames stay per state.
/// Module to function-name table of pure entries, shared by reference.
/// Nested so placeholder dispatch looks up `table[module][func]` with
/// zero allocation; rebuilt only when native entries register.
pub type PureTable = HashMap<String, HashMap<String, PureFn>>;

/// Resolver for `{{ MODULE::FUNC(args) }}` placeholder calls.
///
/// Receives the module name, function name, and already resolved
/// argument values, and returns the call result. Only pure value
/// returning host functions may back this: no handles, no pipes, no
/// I/O. Carries dispatch only; formatting stays with the callee.
pub type TemplateCallResolver =
    Arc<dyn Fn(&str, &str, Vec<Value>) -> DiagnosticResult<Value> + Send + Sync>;

/// Shared `{{ MODULE::FUNC(args) }}` dispatch over a pure-function table.
///
/// Single implementation for every expansion path (script `EXPAND`,
/// string interpolation, host-driven fragment expansion): nested
/// module then function lookup with zero allocation, unknown names
/// failing with the sorted known-functions listing. Callers keep
/// their own arg resolution and output handling; only dispatch and
/// its error shape live here.
pub fn placeholder_resolver(table: Arc<PureTable>) -> TemplateCallResolver {
    Arc::new(move |module, func, args| {
        let callee = table
            .get(module)
            .and_then(|entries| entries.get(func))
            .ok_or_else(|| {
                let mut known: Vec<String> = table
                    .iter()
                    .flat_map(|(m, entries)| {
                        entries
                            .keys()
                            .map(move |f| format!("{m}{MODULE_SEPARATOR}{f}"))
                    })
                    .collect();
                known.sort();
                std_diag::func_placeholder_unknown(module, func, &known)
            })?;
        callee(args)
    })
}

/// Named bundle for streaming placeholder resolution: every snapshot
/// the `'static` writer callback needs, threaded as one struct (never
/// positional) so override, environment, variable, and dispatch sites
/// cannot transpose. All fields have live readers in the resolver
/// below; the writer only scans delimiters.
pub struct StreamingResolveInput {
    pub overrides: HashMap<String, String>,
    pub env: HashMap<String, String>,
    pub vars: HashMap<String, Value>,
    pub calls: Option<TemplateCallResolver>,
}

/// Single streaming placeholder resolver for every `StreamingExpand`
/// writer path (script `EXPAND`, host-driven fragment expansion).
/// Replicates the `oxdock-process` streaming lookup contract exactly
/// (same order, same `proc.expand.*` diagnostics) so migrating
/// callers onto the pure-writer hook is behavior-identical. Key
/// classification runs once through the shared
/// `type_binder::lower_placeholder` binder (no second
/// `classify_placeholder_key`, `parse_var_path`, or
/// `split_placeholder_args` pass here); call args arrive pre-split
/// from the binder. `env:` / `var:` / override sourcing and
/// `TemplateCallResolver` dispatch keep their streaming semantics
/// (`env:` miss errors, `script_env:` rejects, bare sigils gate
/// through the override check); the writer only scans delimiters.
pub fn streaming_placeholder_resolver(
    input: StreamingResolveInput,
) -> oxdock_process::RawPlaceholderResolver {
    let StreamingResolveInput {
        overrides,
        env,
        vars,
        calls,
    } = input;
    Arc::new(move |raw_key: &str| {
        let key = raw_key.trim();
        if let Some(val) = overrides.get(key) {
            return Ok(val.clone());
        }
        // Single binder: one `classify_placeholder_key` call per key
        // inside `lower_placeholder`; this match never re-scans the
        // source string and never re-splits call args.
        match super::type_binder::lower_placeholder(key) {
            // `lower_placeholder` never emits `Lit` (literals only
            // come from `lower_inline_template` text spans); reaching
            // this arm means a hand-built part bypassed lowering.
            // Fail closed with the streaming invalid key.
            super::type_binder::BoundTemplatePart::Lit { .. } => {
                Err(oxdock_process::diagnostics::invalid_placeholder_format(key))
            }
            super::type_binder::BoundTemplatePart::Env {
                key: env_key,
                script_only,
            } => {
                if script_only {
                    if env_key.is_empty() {
                        return Err(oxdock_process::diagnostics::undefined_env_var("", false));
                    }
                    return Err(oxdock_process::diagnostics::invalid_placeholder_format(key));
                }
                if env_key.is_empty() {
                    return Err(oxdock_process::diagnostics::undefined_env_var("", false));
                }
                if let Some(val) = overrides
                    .get(env_key.as_str())
                    .or_else(|| env.get(env_key.as_str()))
                {
                    return Ok(val.clone());
                }
                let suggest_script_var = vars.contains_key(env_key.as_str());
                Err(oxdock_process::diagnostics::undefined_env_var(
                    env_key.as_str(),
                    suggest_script_var,
                ))
            }
            super::type_binder::BoundTemplatePart::Expr { expr } => match expr {
                super::type_binder::BoundTemplateExpr::Empty => {
                    Err(oxdock_process::diagnostics::invalid_placeholder_format(key))
                }
                super::type_binder::BoundTemplateExpr::Dollar { base, keys } => {
                    if keys.is_empty() {
                        if let Some(val) = vars.get(base.as_str()) {
                            return oxdock_process::format_value_for_string(val);
                        }
                        let suggest = if env.contains_key(base.as_str()) {
                            Some(oxdock_process::diagnostics::ScriptSuggest::Env)
                        } else if overrides.contains_key(base.as_str()) {
                            Some(oxdock_process::diagnostics::ScriptSuggest::StepOverride)
                        } else {
                            None
                        };
                        return Err(oxdock_process::diagnostics::undefined_script_var(
                            base.as_str(),
                            suggest,
                        ));
                    }
                    let root = vars.get(base.as_str()).ok_or_else(|| {
                        oxdock_process::diagnostics::undefined_script_var(base.as_str(), None)
                    })?;
                    // Single streaming traversal owner: the process
                    // crate walks plus maps every key-path shape, so
                    // placeholder and call-arg tails agree by
                    // construction.
                    let reached = oxdock_process::traverse_template_path(
                        oxdock_process::TraverseTemplateInput {
                            root,
                            base: base.as_str(),
                            keys: &keys,
                        },
                    )?;
                    oxdock_process::format_value_for_string(reached)
                }
                super::type_binder::BoundTemplateExpr::DollarQualified { .. } => {
                    Err(oxdock_process::diagnostics::invalid_placeholder_format(key))
                }
                // Malformed `$` tails land here from the binder (the
                // binder owns `$` validity); the streaming contract
                // rejects every invalid shape with the same key.
                super::type_binder::BoundTemplateExpr::Invalid { .. } => {
                    Err(oxdock_process::diagnostics::invalid_placeholder_format(key))
                }
                // Bare-sigil spellings (`NAME`, `a.b`, `LIB::X`) and
                // anything else verbatim (including module-less
                // `FUNC(...)` heads, which the binder lands as `Bare`
                // with no arg split) share one override gate:
                // identifier-only names miss through the override
                // check, everything else is an invalid placeholder.
                super::type_binder::BoundTemplateExpr::BareSigil { key: sigil }
                | super::type_binder::BoundTemplateExpr::Bare { key: sigil } => {
                    if !sigil.is_empty()
                        && sigil
                            .chars()
                            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
                    {
                        let suggest = if vars.contains_key(sigil.as_str()) {
                            Some(oxdock_process::diagnostics::OverrideSuggest::ScriptVar)
                        } else if env.contains_key(sigil.as_str()) {
                            Some(oxdock_process::diagnostics::OverrideSuggest::EnvVar)
                        } else {
                            None
                        };
                        return Err(oxdock_process::diagnostics::missing_step_override(
                            sigil.as_str(),
                            suggest,
                        ));
                    }
                    Err(oxdock_process::diagnostics::invalid_placeholder_format(key))
                }
                super::type_binder::BoundTemplateExpr::Call { module, name, args } => {
                    let Some(resolver) = calls.as_ref() else {
                        return Err(oxdock_process::diagnostics::call_without_registry(
                            module.as_str(),
                            name.as_str(),
                        ));
                    };
                    // Args arrive pre-split from the binder; the
                    // shared call-arg vector owner resolves each one
                    // with no `CONST` store (stays invalid, like
                    // before) and the streaming bare-leaf key.
                    let resolved =
                        oxdock_process::resolve_call_arg_vec(oxdock_process::CallArgVecInput {
                            arg_srcs: &args,
                            vars: &vars,
                            const_resolver: None,
                            on_bare: &|bare| oxdock_process::diagnostics::call_arg_invalid(bare),
                        })?;
                    let result = resolver(module.as_str(), name.as_str(), resolved)?;
                    oxdock_process::format_value_for_string(&result)
                }
            },
        }
    })
}

/// Descriptive `{{ MODULE::FUNC }}` miss wording, shared by the static
/// gate and the runtime fallbacks: known callees are never called
/// "unknown". Returns `None` when the callee is genuinely unknown
/// everywhere (callers keep the unknown-function diagnostic with its
/// known-functions listing). `{{ }}` runs without step context, so
/// the fix always routes through a prior `LET` binding.
pub(super) fn describe_placeholder_miss(
    module: &str,
    name: &str,
    is_script: bool,
    is_stateful: bool,
    alias_known: bool,
) -> Option<String> {
    let qualified = qualify(module, name);
    if is_script {
        let call = if module == SCRIPT_MODULE_NAME {
            format!("{name}(...)")
        } else {
            format!("{qualified}(...)")
        };
        return Some(format!(
            "placeholder function '{qualified}' is a script function and cannot run in {{{{ }}}}; bind the result first with {KEYWORD_LET} $v = {call} then interpolate {{{{ $v }}}}"
        ));
    }
    if is_stateful {
        return Some(format!(
            "placeholder function '{qualified}' is stateful and cannot run in {{{{ }}}}; capture it first with {KEYWORD_LET} then interpolate {{{{ $v }}}}"
        ));
    }
    if alias_known {
        return Some(format!(
            "placeholder function '{qualified}': no function '{name}' under file alias '{module}'; check the file's {KEYWORD_EXPORT} list and the {KEYWORD_IMPORT} harvest, or bind a known function first with {KEYWORD_LET} then interpolate {{{{ $v }}}}"
        ));
    }
    None
}

/// Owned placeholder classes for `'static` closures (notably
/// `EXPAND` streaming), which cannot borrow the registry.
pub(super) struct PlaceholderClasses {
    pub script: HashSet<String>,
    pub stateful: HashSet<String>,
    pub aliases: HashSet<String>,
    /// Ambiguous spellings: alias resolves to several files.
    pub ambiguous: HashMap<String, HashSet<String>>,
}

impl PlaceholderClasses {
    pub(super) fn describe(&self, module: &str, name: &str) -> Option<String> {
        let qualified = qualify(module, name);
        if let Some(files) = self.ambiguous.get(&qualified) {
            return Some(ambiguous_alias_message(module, name, files));
        }
        describe_placeholder_miss(
            module,
            name,
            self.script.contains(&qualified),
            self.stateful.contains(&qualified),
            self.aliases.contains(module),
        )
    }
}

pub(crate) struct FunctionRegistry<P: ProcessManager> {
    /// Shared entry map: `fork` (every `ASYNC` spawn) clones the `Arc`
    /// instead of the map keys, while definitions detach through
    /// `entries_mut` copy-on-write. Sealed before fan-out, so the
    /// strong count is one on the write path and `make_mut` mutates
    /// in place.
    entries: Arc<HashMap<String, FuncEntry<P>>>,
    scopes: Vec<ScopeFrame<P>>,
    pure_shared: Arc<PureTable>,
    /// Script `#` doc comments keyed by qualified `SCRIPT::NAME`.
    /// Populated by the MCP host after linear execution; the tool
    /// table reads these with fallback to `FuncMeta` summary.
    script_docs: HashMap<String, (String, String)>,
}

impl<P: ProcessManager> FunctionRegistry<P> {
    pub(super) fn with_builtins() -> Self {
        let mut reg = Self {
            entries: Arc::new(HashMap::new()),
            pure_shared: Arc::new(HashMap::new()),
            script_docs: HashMap::new(),
            scopes: vec![ScopeFrame {
                defined: HashSet::new(),
                shadowed: Vec::new(),
            }],
        };
        // Every builtin registers through the same `HostRegistration`
        // entries hosts use: no separate authoring path for engine natives.
        // Builtins land in the `STD` module, exactly like a host module.
        for host in Self::builtin_registrations() {
            match host {
                HostRegistration::Stateful { name, meta, func } => {
                    reg.insert_qualified(STD_MODULE_NAME, name, meta, FuncBody::Ctx(func));
                }
                HostRegistration::Pure { name, meta, func } => {
                    reg.insert_qualified(STD_MODULE_NAME, name, meta, FuncBody::Pure(func));
                }
                HostRegistration::Both {
                    name,
                    meta,
                    func,
                    template,
                } => {
                    reg.insert_qualified(
                        STD_MODULE_NAME,
                        name,
                        meta,
                        FuncBody::Both {
                            pure: template,
                            ctx: func,
                        },
                    );
                }
            }
        }
        reg
    }

    /// All builtins as host-style registrations, built from the same
    /// `#[oxdock_func]`-generated markers hosts use. `with_builtins`
    /// consumes this list, so builtins and hosts share one registration
    /// pathway instead of two authoring models.
    pub(super) fn builtin_registrations() -> Vec<HostRegistration<P>> {
        vec![
            Int::registration(),
            Float::registration(),
            BoolConvert::registration(),
            BoolOr::registration(),
            FormatByteCount::registration(),
            ParseByteCount::registration(),
            FormatDuration::registration(),
            ParseDuration::registration(),
            Types::registration(),
            TypeDescribe::registration(),
            Glob::registration(),
            LoadToml::registration(),
            LoadJson::registration(),
            CargoWorkspaceMembers::registration(),
            CargoWorkspaceExcluded::registration(),
            CargoPackageDir::registration(),
            WindowsPeImports::registration(),
            HashSha256::registration(),
            Cwd::registration(),
            ParseToml::registration(),
            ParseJson::registration(),
            PathType::registration(),
            PathWritable::registration(),
            IsExec::registration(),
            IsFile::registration(),
            IsDir::registration(),
            Exists::registration(),
            HasKey::registration(),
            MapGet::registration(),
            MapSet::registration(),
            MergeMaps::registration(),
            Base64Encode::registration(),
            Base64Decode::registration(),
            Rand::registration(),
            ToJson::registration(),
            TypeOf::registration(),
            ValidateOxdockEngineSchema::registration(),
            Functions::registration(),
            FuncDescribe::registration(),
            IsMain::registration(),
            IsTerminal::registration(),
            Eof::registration(),
            TaskPoll::registration(),
            Version::registration(),
            CompileInfo::registration(),
            Interpreter::registration(),
            Argv::registration(),
            ParseArgs::registration(),
            ParseFlags::registration(),
            ParsePositionals::registration(),
            TextTrim::registration(),
            TextTrimPrefix::registration(),
            TextTrimSuffix::registration(),
            PathJoin::registration(),
            PathBase::registration(),
            PathDir::registration(),
            NormalizeDir::registration(),
            PathRel::registration(),
            PathAbs::registration(),
            TextToUpper::registration(),
            TextToLower::registration(),
            TextReplace::registration(),
            TextReplaceRegex::registration(),
            TextSplit::registration(),
            TextJoin::registration(),
            TextLines::registration(),
            TextFields::registration(),
            TextMatch::registration(),
            TextExtract::registration(),
            TextStartsWith::registration(),
            TextEndsWith::registration(),
            Contains::registration(),
            Unique::registration(),
            Len::registration(),
            TextCount::registration(),
            TextCountMatches::registration(),
            TextGrep::registration(),
            TextLinesRange::registration(),
            SemaphoreNew::registration(),
            SemaphoreTryAcquire::registration(),
            SemaphoreAvailable::registration(),
            ShellSplitArgs::registration(),
            ShellJoinArgs::registration(),
        ]
    }

    /// Every name the registry answers to. Backs parse-time shadow
    /// validation through `builtin_function_names`.
    pub(super) fn keys(&self) -> HashSet<String> {
        self.entries.keys().cloned().collect()
    }

    /// Single lookup for every callable: script, pure, or stateful.
    pub(super) fn get(&self, name: &str) -> Option<FuncEntry<P>> {
        self.entries.get(name).cloned()
    }

    /// Retention identity for one script entry: bare base name,
    /// owning module, and definition site. The registry is the
    /// executed set (only defined-and-live entries appear), while
    /// retention is the bound source of truth; introspection joins
    /// the two through this key. `None` for native/host entries,
    /// which never have bound rows.
    pub(super) fn script_def_info(&self, name: &str) -> Option<(String, Option<String>, DefSite)> {
        let entry = self.entries.get(name)?;
        match &entry.body {
            FuncBody::Script(def) => {
                Some((base_name(name).to_string(), def.module.clone(), def.site))
            }
            _ => None,
        }
    }

    /// Number of live function scope frames. Callers record this as
    /// their frame floor so nested lookup stays within the current
    /// call (or init), never reaching caller frames.
    pub(super) fn scope_depth(&self) -> usize {
        self.scopes.len()
    }

    /// Frame-2..N lookup (#322): innermost scope frame at or above
    /// `floor` defining `SCRIPT::BASE`, innermost first. The live
    /// slot always holds the innermost defining frame's value
    /// (save/restore discipline), so a hit here is definitionally
    /// lexical: nested defs shadow everything below them with no
    /// owner tags consulted. Cross-unit exclusion comes from the
    /// caller choosing `floor` (call/init boundary), never from
    /// inspecting whose definition was found.
    pub(super) fn get_scoped(&self, base: &str, floor: usize) -> Option<FuncEntry<P>> {
        let qualified = qualify(SCRIPT_MODULE_NAME, base);
        let len = self.scopes.len();
        let start = floor.min(len);
        for frame in self.scopes[start..].iter().rev() {
            if frame.defined.contains(&qualified) {
                return self.entries.get(&qualified).cloned();
            }
        }
        None
    }

    /// Single lazy miss classifier for runtime placeholder paths with
    /// registry access: one borrow, no `FuncEntry` clones, invoked only
    /// on resolver failure. Classification runs first (matching
    /// `exported_metas`); the shared body helper below owns the
    /// `Script`/`Ctx` wording, so the match appears once.
    pub(super) fn describe_unit_placeholder_miss(
        &self,
        unit_targets: &AliasTargets,
        module: &str,
        name: &str,
    ) -> Option<String> {
        let qualified = qualify(module, name);
        // File-aliased spellings classify through the shared matcher.
        // A canonical miss means the alias is known but holds no such
        // function; disjoint aliases share the static owner's verdict
        // (script-visible branches read as script misses).
        match classify_alias_call(unit_targets, &qualified, &|key| {
            self.entries.contains_key(key)
        }) {
            AliasResolution::Canonical(canonical) => {
                if let Some(entry) = self.entries.get(&canonical) {
                    if let Some(miss) = Self::placeholder_miss_for_body(module, name, &entry.body) {
                        return Some(miss);
                    }
                    None
                } else {
                    describe_placeholder_miss(module, name, false, false, true)
                }
            }
            AliasResolution::Global => {
                if let Some(entry) = self.entries.get(&qualified) {
                    // `SCRIPT` and host spellings resolve globally;
                    // canonical file keys never match a call-site
                    // spelling.
                    if let Some(miss) = Self::placeholder_miss_for_body(module, name, &entry.body) {
                        return Some(miss);
                    }
                }
                None
            }
            AliasResolution::Ambiguous { files, .. } => {
                Some(ambiguous_alias_message(module, name, &files))
            }
            AliasResolution::Unknown => describe_placeholder_miss(module, name, false, false, true),
            // Disjoint aliases share the static owner's verdict through
            // the single miss helper, so lazy inline expansion agrees
            // with the static gate word for word (script-visible
            // branches read as script misses, the rest as known-alias
            // misses, never the generic unknown wording).
            AliasResolution::Any {
                base,
                files,
                has_host,
            } => Some(disjoint_alias_placeholder_miss(
                module,
                name,
                &base,
                &files,
                has_host,
                &|key| matches!(self.entries.get(key), Some(entry) if matches!(entry.body, FuncBody::Script(_))),
            )),
        }
    }

    /// Single owner for the `FuncBody` miss wording: script and
    /// stateful bodies report their kind, template-capable bodies
    /// (`Pure`/`Both`) report no miss.
    fn placeholder_miss_for_body(module: &str, name: &str, body: &FuncBody<P>) -> Option<String> {
        match body {
            FuncBody::Script(_) => describe_placeholder_miss(module, name, true, false, false),
            FuncBody::Ctx(_) => describe_placeholder_miss(module, name, false, true, false),
            FuncBody::Pure(_) | FuncBody::Both { .. } => None,
        }
    }

    /// Owned snapshot for `'static` placeholder closures (notably
    /// `EXPAND` streaming): the resolver closure cannot borrow the
    /// registry, so these name sets are the minimal owned form.
    pub(super) fn placeholder_snapshot(&self, unit_targets: &AliasTargets) -> PlaceholderClasses {
        let mut script = HashSet::new();
        let mut stateful = HashSet::new();
        let mut ambiguous: HashMap<String, HashSet<String>> = HashMap::new();
        for (key, entry) in self.entries.iter() {
            let Some((module, base)) = split_qualified(key) else {
                continue;
            };
            match &entry.body {
                FuncBody::Script(def) => {
                    if module == SCRIPT_MODULE_NAME {
                        // `SCRIPT` and bare-harvest spellings stay global.
                        script.insert(key.clone());
                        continue;
                    }
                    // Canonical file key: every local spelling in this
                    // unit, singletons (plus disjoint platform branches
                    // covered everywhere by script definitions) into
                    // the script set and several files into the
                    // ambiguity map, through the shared matcher so
                    // `describe` matches call sites exactly like the
                    // static gate and lazy path.
                    let defining = def.module.as_deref().unwrap_or(module);
                    let (direct, ambiguous_here) = spellings_for_defining_file(
                        unit_targets,
                        defining,
                        base,
                        &|key| matches!(self.entries.get(key), Some(entry) if matches!(entry.body, FuncBody::Script(_))),
                    );
                    script.extend(direct);
                    for (spelling, files) in ambiguous_here {
                        ambiguous.entry(spelling).or_default().extend(files);
                    }
                }
                FuncBody::Ctx(_) => {
                    stateful.insert(key.clone());
                }
                FuncBody::Pure(_) | FuncBody::Both { .. } => {}
            }
        }
        let aliases = unit_targets.keys().cloned().collect();
        PlaceholderClasses {
            script,
            stateful,
            aliases,
            ambiguous,
        }
    }

    fn insert_native(&mut self, name: String, meta: FuncMeta, body: FuncBody<P>) {
        self.entries_mut().insert(
            name,
            FuncEntry {
                meta: Arc::new(meta),
                body,
            },
        );
        self.rebuild_pure_shared();
    }

    /// Copy-on-write mutation gate for the shared entry map. Single
    /// owner: every write path (native insert, script definitions,
    /// jail seals, scope pops) routes here, so a shared fork detaches
    /// with a full map clone instead of disturbing the parent, while
    /// uniquely-owned registries mutate in place.
    fn entries_mut(&mut self) -> &mut HashMap<String, FuncEntry<P>> {
        Arc::make_mut(&mut self.entries)
    }

    /// Pointer identity of the shared entry map. Test seam proving
    /// `fork` shares the allocation and mutation detaches.
    #[cfg(test)]
    pub(super) fn shares_entries_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.entries, &other.entries)
    }

    /// Rebuild the shared pure table. Runs only on native insertion:
    /// script definitions insert `Script` bodies directly and never
    /// affect the pure set, so this stays correct between rebuilds.
    /// Dual entries contribute their template arm, which is what
    /// `{{ }}` placeholder expansion resolves.
    fn rebuild_pure_shared(&mut self) {
        let mut table: PureTable = HashMap::new();
        for (name, entry) in self.entries.iter() {
            let func = match &entry.body {
                FuncBody::Pure(func) => func,
                FuncBody::Both { pure, .. } => pure,
                FuncBody::Script(_) | FuncBody::Ctx(_) => continue,
            };
            if let Some((module, base)) = split_qualified(name) {
                table
                    .entry(module.to_string())
                    .or_default()
                    .insert(base.to_string(), Arc::clone(func));
            }
        }
        self.pure_shared = Arc::new(table);
    }

    /// Insert under `MODULE::BASE`, stamping provenance on the metadata.
    /// The single choke point for every registry entry: builtins pass
    /// `STD`, hosts pass their module, scripts pass `SCRIPT`.
    fn insert_qualified(
        &mut self,
        module: &str,
        base: String,
        mut meta: FuncMeta,
        body: FuncBody<P>,
    ) {
        meta.name = qualify(module, &base);
        meta.module = module.to_string();
        // Last-write-wins would silently reroute calls, so a repeated
        // qualified name is a programmer error, never a shadow: panic like
        // conflicting type registrations do. `SCRIPT` definitions bypass
        // this path (`define_script` owns their scoped shadowing).
        if self.entries.contains_key(&meta.name) {
            panic!("duplicate function registration `{}`", meta.name);
        }
        self.insert_native(meta.name.clone(), meta, body);
    }

    pub(super) fn register_host(
        &mut self,
        module: &str,
        name: String,
        mut meta: FuncMeta,
        func: NativeFn<P>,
    ) {
        meta.kind = FuncKind::HostCtx;
        self.insert_qualified(module, name, meta, FuncBody::Ctx(func));
    }

    pub(super) fn register_pure_host(
        &mut self,
        module: &str,
        name: String,
        mut meta: FuncMeta,
        func: PureFn,
    ) {
        meta.kind = FuncKind::HostPure;
        self.insert_qualified(module, name, meta, FuncBody::Pure(func));
    }

    pub(super) fn register_both_host(
        &mut self,
        module: &str,
        name: String,
        mut meta: FuncMeta,
        func: NativeFn<P>,
        template: PureFn,
    ) {
        meta.kind = FuncKind::HostCtx;
        self.insert_qualified(
            module,
            name,
            meta,
            FuncBody::Both {
                pure: template,
                ctx: func,
            },
        );
    }

    /// Define a DSL `FUNC`: names colliding with any known base name cannot
    /// shadow, same-scope duplicates cannot redefine, and nested shadowing
    /// of an outer script definition restores on scope exit. Stored as
    /// `SCRIPT::NAME`, exactly like every other qualified entry.
    /// Definition-site coordinates ride the `DefSite` bundle (never
    /// bare tuples), so the registry can resolve the bound `FuncBody`
    /// scope for call-time marking.
    /// Script `FUNC` param entries from resolved tags: the single
    /// owner for the registry `FuncMeta.params` projection, shared
    /// by both definition paths below, the retention-sourced
    /// introspection swap, and the frame-walk materialization in
    /// `handlers.rs`, so the four can never disagree. Script
    /// params carry no prose: declarations have no doc syntax.
    /// Infallible: tags are already resolved and zero-value-gated
    /// by the caller, so no `?` and no `DiagnosticResult` wrapper.
    pub(super) fn script_func_params(params: &[(String, TypeTag, bool)]) -> Vec<FuncParam> {
        params
            .iter()
            .map(|(pname, param_type, optional)| FuncParam {
                name: pname.clone(),
                param_type: Some(param_type.clone()),
                allowed: None,
                docs: "",
                options: None,
                optional: *optional,
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn define_script(
        &mut self,
        name: &str,
        params: &[(String, TypeTag, bool)],
        return_type: TypeTag,
        return_spelling: &str,
        is_async: bool,
        bound_body: Arc<[super::type_binder::BoundStep]>,
        module: Option<&str>,
        def_jail: Option<(WorkspaceSelection, GuardedPath)>,
        site: DefSite,
    ) -> DiagnosticResult<()> {
        let qualified = qualify(SCRIPT_MODULE_NAME, name);
        let shadowable = matches!(
            self.entries.get(&qualified).map(|entry| &entry.body),
            Some(FuncBody::Script(_))
        );
        // Reserved spans every module: compare base names so the message
        // keeps naming the bare script identifier. Script-defined entries
        // (including `ALIAS::NAME` file imports, #115) never reserve: only
        // native/host bodies are unshadowable.
        let reserved = self.entries.iter().any(|(key, entry)| {
            split_qualified(key).is_some_and(|(_, base)| base == name)
                && !matches!(entry.body, FuncBody::Script(_))
        });
        if reserved && !shadowable {
            return Err(std_diag::func_shadow_reserved(name));
        }
        if self
            .scopes
            .last()
            .is_some_and(|frame| frame.defined.contains(&qualified))
        {
            return Err(std_diag::func_duplicate_in_scope(name));
        }
        check_script_param_tags(name, params)?;
        let old = self.entries_mut().insert(
            qualified.clone(),
            FuncEntry {
                meta: Arc::new(FuncMeta {
                    name: qualified.clone(),
                    module: SCRIPT_MODULE_NAME.to_string(),
                    kind: FuncKind::Script,
                    params: Some(Self::script_func_params(params)),
                    returns: Some(return_type.clone()),
                    rpn: false,
                    summary: "DSL-defined function.",
                    docs: "Defined via FUNC in script.",
                    examples: &[],
                }),
                body: FuncBody::Script(SharedFuncDef::new(FuncDefData {
                    params: params.to_vec(),
                    return_type,
                    return_spelling: return_spelling.to_string(),
                    is_async,
                    bound_body,
                    site,
                    module: module.map(|m| m.to_string()),
                    def_jail,
                })),
            },
        );
        if let Some(frame) = self.scopes.last_mut() {
            frame.defined.insert(qualified.clone());
            if let Some(old) = old {
                frame.shadowed.push((qualified, old));
            }
        }
        Ok(())
    }

    /// Define a file-imported DSL `FUNC` under its canonical key
    /// ([`file_func_key`]: defining file plus base name, never the
    /// importer alias) in the global registry frame (index 0, never
    /// popped): eviction on scope exit would strand the module cache
    /// and alias targets that still reference it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn define_file_func(
        &mut self,
        name: &str,
        params: &[(String, TypeTag, bool)],
        return_type: TypeTag,
        return_spelling: &str,
        is_async: bool,
        bound_body: Arc<[super::type_binder::BoundStep]>,
        defining: &str,
        site: DefSite,
    ) -> DiagnosticResult<()> {
        // The importer alias selects the defining file at dispatch;
        // the key itself names the defining file so units never share
        // entries.
        let qualified = file_func_key(defining, name);
        let shadowable = matches!(
            self.entries.get(&qualified).map(|entry| &entry.body),
            Some(FuncBody::Script(_))
        );
        // Reserved spans every module: compare base names so the message
        // keeps naming the bare script identifier. Script-defined entries
        // never reserve: only native/host bodies are unshadowable.
        let reserved = self.entries.iter().any(|(key, entry)| {
            split_qualified(key).is_some_and(|(_, base)| base == name)
                && !matches!(entry.body, FuncBody::Script(_))
        });
        if reserved && !shadowable {
            return Err(std_diag::func_shadow_reserved(name));
        }
        // File entries live in the global frame (index 0, never
        // popped): eviction on scope exit would strand the module
        // cache and alias targets that still reference them.
        let frame_idx = 0;
        if self
            .scopes
            .get(frame_idx)
            .is_some_and(|frame| frame.defined.contains(&qualified))
        {
            return Err(std_diag::func_duplicate_in_scope(name));
        }
        check_script_param_tags(name, params)?;
        let old = self.entries_mut().insert(
            qualified.clone(),
            FuncEntry {
                meta: Arc::new(FuncMeta {
                    name: qualified.clone(),
                    module: defining.to_string(),
                    kind: FuncKind::Script,
                    params: Some(Self::script_func_params(params)),
                    returns: Some(return_type.clone()),
                    rpn: false,
                    summary: "DSL-defined function.",
                    docs: "Defined via FUNC in an imported script.",
                    examples: &[],
                }),
                body: FuncBody::Script(SharedFuncDef::new(FuncDefData {
                    params: params.to_vec(),
                    return_type,
                    return_spelling: return_spelling.to_string(),
                    is_async,
                    bound_body,
                    site,
                    module: Some(defining.to_string()),
                    // Harvest registration never captures a jail: it
                    // runs in the importer context, so capturing here
                    // would leak caller ambient into the defining
                    // file. The file fallback applies at call time.
                    def_jail: None,
                })),
            },
        );
        if let Some(frame) = self.scopes.get_mut(frame_idx) {
            frame.defined.insert(qualified.clone());
            if let Some(old) = old {
                frame.shadowed.push((qualified, old));
            }
        }
        Ok(())
    }

    /// Backfill a definition-site jail onto an import-registered
    /// canonical entry (#322). Imports register canonical slots
    /// before init runs, so they start jail-less; the first
    /// top-level definition seals them exactly once, mirroring the
    /// file frame. Later definitions never overwrite. Harvest-only
    /// registrations stay `None`: without init there is no
    /// definition site to seal.
    pub(super) fn seal_canonical_jail(
        &mut self,
        canonical: &str,
        jail: (WorkspaceSelection, GuardedPath),
    ) {
        // Read-only pre-check first: sealing an already-sealed entry
        // (cached re-imports repeat this call) or a missing/non-script
        // key is a no-op that must never detach a fork-shared map via
        // `entries_mut`. Only a present, unsealed script entry pays
        // for copy-on-write.
        let needs_seal = matches!(
            self.entries.get(canonical),
            Some(FuncEntry {
                body: FuncBody::Script(def),
                ..
            }) if def.def_jail.is_none()
        );
        if !needs_seal {
            return;
        }
        if let Some(entry) = self.entries_mut().get_mut(canonical)
            && let FuncBody::Script(def) = &mut entry.body
        {
            def.seal_jail(jail);
        }
    }

    /// Open a lexical scope frame for script definitions. Native entries
    /// persist; only script names track here.
    pub(super) fn push_scope(&mut self) {
        self.scopes.push(ScopeFrame {
            defined: HashSet::new(),
            shadowed: Vec::new(),
        });
    }

    /// Close a lexical scope frame: names defined inside revert, and any
    /// outer definition they shadowed is restored.
    pub(super) fn pop_scope(&mut self) {
        let Some(frame) = self.scopes.pop() else {
            return;
        };
        for name in frame.defined {
            self.entries_mut().remove(&name);
        }
        for (name, old) in frame.shadowed {
            self.entries_mut().insert(name, old);
        }
    }

    /// Registry lookup key for a runtime call-site spelling, through
    /// the shared alias-target matcher.
    pub(super) fn resolve_file_call_key(
        &self,
        unit_targets: &AliasTargets,
        name: &str,
    ) -> DiagnosticResult<Option<String>> {
        match classify_alias_call(unit_targets, name, &|key| self.entries.contains_key(key)) {
            AliasResolution::Global | AliasResolution::Unknown | AliasResolution::Any { .. } => {
                Ok(None)
            }
            AliasResolution::Canonical(key) => Ok(Some(key)),
            AliasResolution::Ambiguous { alias, base, files } => {
                Err(std_diag::func_ambiguous_alias(&alias, &base, &files))
            }
        }
    }

    /// Shared snapshot of every pure entry, nested by module and base
    /// name. Cloning the `Arc` is refcount-only: placeholder dispatch
    /// borrows this per expansion with no map copies.
    pub(super) fn pure_shared(&self) -> Arc<PureTable> {
        Arc::clone(&self.pure_shared)
    }

    /// Every entry's metadata, scripts included, sorted by name. Backs
    /// run-start type tag validation.
    pub(super) fn all_metas(&self) -> Vec<FuncMeta> {
        self.entries_metas()
    }

    fn meta(&self, name: &str) -> Option<Arc<FuncMeta>> {
        self.entries.get(name).map(|entry| Arc::clone(&entry.meta))
    }

    fn native_metas(&self) -> Vec<FuncMeta> {
        let mut out: Vec<FuncMeta> = Vec::new();
        for entry in self.entries.values() {
            if !matches!(entry.body, FuncBody::Script(_)) {
                out.push((*entry.meta).clone());
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Metadata for template-capable entries only: `Pure` plus `Both`
    /// (dual entries contribute their template arm to `{{ }}`).
    /// `Ctx` and `Script` never resolve in placeholder expansion, so
    /// the static template gate reads this instead of `all_metas`.
    pub(super) fn pure_metas(&self) -> Vec<FuncMeta> {
        let mut out: Vec<FuncMeta> = Vec::new();
        for entry in self.entries.values() {
            if matches!(entry.body, FuncBody::Pure(_) | FuncBody::Both { .. }) {
                out.push((*entry.meta).clone());
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Every entry's metadata, scripts included, sorted by name. Backs
    /// runtime `FUNCTIONS()` listings.
    fn entries_metas(&self) -> Vec<FuncMeta> {
        let mut out: Vec<FuncMeta> = self
            .entries
            .values()
            .map(|entry| (*entry.meta).clone())
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Install script `#` docs keyed by bare base name. Stored under
    /// qualified `SCRIPT::NAME` keys.
    pub fn set_script_docs(&mut self, docs: &HashMap<String, (String, String)>) {
        for (base, pair) in docs {
            self.script_docs
                .insert(qualify(SCRIPT_MODULE_NAME, base), pair.clone());
        }
    }

    /// Script doc pair for a qualified name, if the parser collected one.
    pub fn script_doc_for(&self, qualified: &str) -> Option<(String, String)> {
        self.script_docs.get(qualified).cloned()
    }

    /// Metadata for single-file `EXPORT` names in source order. Errors
    /// name the first missing export; callers fail fast before serving.
    /// Qualified names resolve through `resolve_file_call_key`, so
    /// re-exported file functions serve under the export spelling.
    pub(crate) fn exported_metas(
        &self,
        func_exports: &[String],
        unit_targets: &AliasTargets,
    ) -> DiagnosticResult<Vec<FuncMeta>> {
        let mut out = Vec::with_capacity(func_exports.len());
        for name in func_exports {
            // Bare names are script FUNCs; qualified names resolve
            // through the unit's alias targets first, falling back to
            // the global spelling for hosts and entry-owned scripts.
            let qualified = match split_qualified(name) {
                None => qualify(SCRIPT_MODULE_NAME, name),
                Some(_) => name.clone(),
            };
            let lookup = self
                .resolve_file_call_key(unit_targets, &qualified)?
                .unwrap_or_else(|| qualified.clone());
            if let Some(entry) = self.entries.get(&lookup) {
                let mut meta = (*entry.meta).clone();
                if lookup != qualified {
                    meta.name = name.clone();
                }
                out.push(meta);
                continue;
            }
            return Err(std_diag::func_export_unknown(name));
        }
        Ok(out)
    }
}

impl<P: ProcessManager> Clone for FunctionRegistry<P> {
    fn clone(&self) -> Self {
        Self {
            entries: Arc::clone(&self.entries),
            scopes: self.scopes.clone(),
            pure_shared: Arc::clone(&self.pure_shared),
            script_docs: self.script_docs.clone(),
        }
    }
}

/// Names of all compiled-in builtins plus `INSPECT` (a dedicated AST/RPN
/// node, not a registry entry). Read straight off a stock registry, so the
/// `#[oxdock_func]` annotations stay the single source of truth: adding a
/// builtin extends this set with no parallel list to update. Seeds
/// parse-time shadow validation, so the parser crate keeps zero
/// compile-time knowledge of builtin names.
pub fn builtin_function_names() -> HashSet<String> {
    let mut names = FunctionRegistry::<DefaultProcessManager>::with_builtins().keys();
    names.insert(KEYWORD_INSPECT.to_string());
    names
}

/// Metadata of every builtin function, sorted by name, for static
/// rendering (oxdock-render). Same single source as `builtin_function_names`:
/// the `#[oxdock_func]` annotations, never a parallel list.
pub fn builtin_function_metas() -> Vec<FuncMeta> {
    FunctionRegistry::<DefaultProcessManager>::with_builtins().native_metas()
}

/// Stock `STD` module table derived from the `#[oxdock_func]` builtins:
/// the single source of truth for builtin membership and RPN eligibility.
/// Seeds parse-time module resolution, so the parser crate keeps zero
/// compile-time knowledge of builtin names.
pub fn std_module_table() -> oxdock_parser::ModuleTable {
    // Registry names are qualified (`STD::GLOB`); the table holds bases.
    let func_names: HashSet<String> = builtin_function_metas()
        .into_iter()
        .map(|meta| base_name(&meta.name).to_string())
        .collect();
    oxdock_parser::ModuleTable {
        modules: HashMap::from([(
            STD_MODULE_NAME.to_string(),
            Some(oxdock_parser::ModuleFuncs { func_names }),
        )]),
    }
}

// Builtins below use the `#[oxdock_func]` host export macro, the exact same authoring
// model as host-registered functions: metadata, arity checks, and argument
// unpacking derive from the signature plus doc comments, so adding a native
// means writing one small typed function plus one line each in
// `builtin_registrations` (consumed by `with_builtins`) and the
// `FUNCTIONS`/`FUNC_DESCRIBE`/`TYPES` surface, which all read the same symbols.

/// Convert a value to `INT`.
///
/// Trims ASCII whitespace and parses i64. Passes Int through; Float only
/// when integral and finite; Bool as 1/0.
///
#[oxdock_func(pure, returns = TypeTag::Int)]
#[example(
    name = "convert",
    code = r###"
    IMPORT [STD]
    LET $n: INT = INT("42")
    ASSERT_EQ $n 42
    LET $flag: INT = INT(true)
    ASSERT_EQ $flag 1
    "###
)]
fn int(
    /// Value to convert to `INT`.
    #[union(Int, Float, String, Bool)]
    val: Value,
) -> DiagnosticResult<Value> {
    super::args::int_from_value(val)
}

/// Convert a value to `FLOAT`.
///
/// Parses f64 (accepts int strings), bails on non-finite or non-numeric.
///
#[oxdock_func(pure, returns = TypeTag::Float)]
#[example(
    name = "convert",
    code = r###"
    IMPORT [STD]
    LET $f: FLOAT = FLOAT("1.5")
    ASSERT_EQ $f 1.5
    LET $whole: FLOAT = FLOAT(2)
    ASSERT_EQ $whole 2.0
    "###
)]
fn float(
    /// Value to convert to `FLOAT`.
    #[union(Float, Int, String)]
    val: Value,
) -> DiagnosticResult<Value> {
    super::args::float_from_value(val)
}

/// Format a byte count canonically (`500B`, `10KB`, `2MB`, `1GB`,
/// binary `10KIB` and friends): the inverse of `PARSE_BYTE_COUNT`, so
/// formatted values reparse exactly. Negative inputs fail.
///
#[oxdock_func(pure, returns = TypeTag::String)]
#[example(
    name = "format and round-trip",
    code = r###"
    # Byte counts render in the largest exact unit.
    IMPORT [STD]
    LET $pretty: STRING = FORMAT_BYTE_COUNT(1_048_576)
    ASSERT_EQ $pretty "1MiB"

    # The pair round-trips through the parser.
    LET $back: INT = PARSE_BYTE_COUNT($pretty)
    ASSERT_EQ $back 1_048_576
    "###
)]
fn format_byte_count(
    /// Byte count to format; negatives fail.
    bytes: i64,
) -> DiagnosticResult<Value> {
    if bytes < 0 {
        return Err(std_diag::std_format_byte_count_negative(bytes));
    }
    Ok(Value::string(oxdock_parser::command::format_byte_count(
        bytes as u64,
    )))
}

/// Parse a byte-count token to `INT` bytes.
///
/// Bare digits are bytes; suffixes `B`/`KB`/`MB`/`GB`/`TB` scale
/// decimal and `KIB`/`MIB`/`GIB`/`TIB` binary, in any case. Plain
/// `INT` values pass through (already bytes); integral finite `FLOAT`
/// values convert. Pairs with `FORMAT_BYTE_COUNT` for the round trip.
///
/// ```oxdock
/// # Units parse case-insensitively; bare digits are bytes.
/// IMPORT [STD]
/// LET $bytes: INT = PARSE_BYTE_COUNT("1Gb")
/// ASSERT_EQ $bytes 1_000_000_000
///
/// # Binary suffixes scale by powers of two.
/// LET $mebi: INT = PARSE_BYTE_COUNT("2mib")
/// ASSERT_EQ $mebi 2_097_152
///
/// # Digit runs group Rust-literal style.
/// LET $grouped: INT = PARSE_BYTE_COUNT("1_000_000")
/// ASSERT_EQ $grouped 1_000_000
///
/// # Plain numbers pass through as bytes already.
/// LET $plain: INT = PARSE_BYTE_COUNT(1_048_576)
/// ASSERT_EQ $plain 1_048_576
///
/// # Bare literals group too.
/// LET $bare: INT = PARSE_BYTE_COUNT(1_000_000)
/// ASSERT_EQ $bare 1_000_000
///
/// # One optional space separates number from unit.
/// LET $spaced: INT = PARSE_BYTE_COUNT("1 GB")
/// ASSERT_EQ $spaced 1_000_000_000
/// ```
///
#[oxdock_func(pure, returns = TypeTag::Int)]
#[example(
    name = "parse",
    code = r###"
    IMPORT [STD]
    LET $n: INT = PARSE_BYTE_COUNT("10KB")
    ASSERT_EQ $n 10_000
    LET $identity: INT = PARSE_BYTE_COUNT(512)
    ASSERT_EQ $identity 512
    "###
)]
fn parse_byte_count(
    /// Byte-count token to parse, or bytes already.
    #[union(Int, Float, String)]
    text: Value,
) -> DiagnosticResult<Value> {
    if let Some(n) = text.as_i64() {
        if n < 0 {
            return Err(std_diag::std_parse_byte_count_negative(n));
        }
        return Ok(Value::int(n));
    }
    if let Some(f) = text.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && f >= 0.0 && f <= i64::MAX as f64 {
            return Ok(Value::int(f as i64));
        }
        return Err(std_diag::std_parse_byte_count_integral(f));
    }
    let Some(s) = text.as_str() else {
        return Err(std_diag::std_parse_byte_count_shape(&text));
    };
    let n = oxdock_parser::command::parse_byte_count(s)?;
    let n = i64::try_from(n).map_err(|_| std_diag::std_parse_byte_count_range(s))?;
    Ok(Value::int(n))
}

/// Format millisecond durations canonically (`500ms`, `10s`, `2m`,
/// `1h`): the inverse of `PARSE_DURATION`, so formatted values
/// reparse exactly. Negative inputs fail.
///
#[oxdock_func(pure, returns = TypeTag::String)]
#[example(
    name = "format and round-trip",
    code = r###"
    # Durations render in the largest exact unit.
    IMPORT [STD]
    LET $pretty: STRING = FORMAT_DURATION(90_000)
    ASSERT_EQ $pretty "90s"

    # The pair round-trips through the parser.
    LET $back: INT = PARSE_DURATION($pretty)
    ASSERT_EQ $back 90_000
    "###
)]
fn format_duration(
    /// Milliseconds to format; negatives fail.
    millis: i64,
) -> DiagnosticResult<Value> {
    if millis < 0 {
        return Err(std_diag::std_format_duration_negative(millis));
    }
    Ok(Value::string(oxdock_parser::command::format_duration(
        &std::time::Duration::from_millis(millis as u64),
    )))
}

/// Parse a duration token to `INT` milliseconds.
///
/// Suffixes `ms`/`s`/`m`/`h`; a bare number means seconds. Pairs with
/// `FORMAT_DURATION` for the round trip.
///
#[oxdock_func(pure, returns = TypeTag::Int)]
#[example(
    name = "parse",
    code = r###"
    # A bare number means seconds, like TIMEOUT.
    IMPORT [STD]
    LET $ms: INT = PARSE_DURATION("2m")
    ASSERT_EQ $ms 120_000

    # Milliseconds stay exact.
    LET $exact: INT = PARSE_DURATION("1500ms")
    ASSERT_EQ $exact 1_500

    # One optional space separates number from unit.
    LET $spaced: INT = PARSE_DURATION("1 h")
    ASSERT_EQ $spaced 3_600_000
    "###
)]
fn parse_duration(
    /// Duration token to parse.
    text: String,
) -> DiagnosticResult<Value> {
    let duration = oxdock_parser::command::parse_duration(&text)?;
    let millis = i64::try_from(duration.as_millis())
        .map_err(|_| std_diag::std_parse_duration_range(&text))?;
    Ok(Value::int(millis))
}

/// List workspace paths matching a glob pattern.
///
/// Sorted, root-relative `LIST`; empty on no match or `..` escape.
///
#[oxdock_func(rpn, returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "match",
    code = r###"
    IMPORT [STD]
    WRITE "notes-a.md" "a"
    WRITE "notes-b.md" "b"
    WRITE "other.txt" "c"
    LET $found: LIST<STRING> = GLOB("notes-*.md")
    ASSERT_EQ $found.0 "notes-a.md"
    ASSERT_EQ $found.1 "notes-b.md"
    "###
)]
fn glob<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Glob pattern matched against workspace paths.
    #[union(String, Path)]
    pattern: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&pattern)?;
    super::args::glob_from_value(&[Value::string(text)], cx)
}

/// Load and parse a TOML file.
///
/// Reads a workspace file and parses TOML into a DSL value.
///
#[oxdock_func(rpn, returns = TypeTag::MapOf(std::sync::Arc::new(TypeTag::Any)))]
#[example(
    name = "load",
    code = r###"
    IMPORT [STD]
    WRITE "cfg.toml" "title = \"demo\""
    LET $cfg: MAP<title: STRING, ...> = LOAD_TOML("cfg.toml")
    ASSERT_EQ $cfg.title "demo"
    "###
)]
fn load_toml<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Workspace file path to load and parse as TOML.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&path)?;
    super::args::load_toml_from_value(&[Value::string(text)], cx)
}

/// Load and parse a JSON file.
///
/// Reads a workspace file and parses JSON into a DSL value. Returns
/// `ANY` by design: a top-level array or scalar parses to `LIST` or a
/// scalar word. `LET` coercion still checks the actual value at
/// assignment.
///
#[oxdock_func(rpn, returns = TypeTag::Any)]
#[example(
    name = "load",
    code = r###"
    IMPORT [STD]
    WRITE "data.json" "{\"a\": 1}"
    LET $doc: MAP<a: INT, ...> = LOAD_JSON("data.json")
    ASSERT_EQ $doc.a 1
    "###
)]
fn load_json<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Workspace file path to load and parse as JSON.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&path)?;
    super::args::load_json_from_value(&[Value::string(text)], cx)
}

/// List effective Cargo workspace member directories.
///
/// Reads `Cargo.toml` at the current workspace root.
/// The script working directory does not matter.
///
/// Glob entries keep only directories holding a `Cargo.toml`.
/// Plain entries are normalized.
/// Every surviving plain entry must hold a `Cargo.toml`.
/// The result is sorted and deduplicated. `.` names the root package.
///
/// The root package counts whenever the manifest has both
/// `[package]` and `[workspace]`, even if `members` omits `.`.
/// A virtual root never contributes `.`.
///
/// Excluded directories are omitted. See `CARGO_WORKSPACE_EXCLUDED`.
/// `default-members` is ignored.
/// A manifest without `[workspace]` fails closed.
///
#[oxdock_func(rpn, returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "members",
    code = r###"
    # Seed a virtual workspace with a glob member list and one excluded crate.
    IMPORT [STD]
    LET $root_manifest: STRING = """
        [workspace]
        members = ["crates/*"]
        exclude = ["crates/skip"]
        """
    WRITE "Cargo.toml" $root_manifest
    LET $alpha_manifest: STRING = """
        [package]
        name = "alpha"
        """
    WRITE "crates/alpha/Cargo.toml" $alpha_manifest
    LET $skip_manifest: STRING = """
        [package]
        name = "skip"
        """
    WRITE "crates/skip/Cargo.toml" $skip_manifest
    WRITE "crates/notes/readme.txt" "not a crate"

    # Glob expansion keeps manifest dirs only, and the exclude drops crates/skip.
    LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
    ASSERT_EQ LEN($members) 1
    ASSERT_EQ $members.0 "crates/alpha"
    "###
)]
fn cargo_workspace_members<P: ProcessManager>(cx: &mut StepCtx<P>) -> DiagnosticResult<Value> {
    super::cargo_workspace::cargo_workspace_members(cx)
}

/// List expanded Cargo workspace excluded directories.
///
/// Reads `Cargo.toml` at the current workspace root.
/// Uses the same resolution walk as `CARGO_WORKSPACE_MEMBERS`.
///
/// Glob entries expand to the directories they match.
/// Plain entries stay literal, after normalization.
///
/// The result is sorted and deduplicated.
/// A manifest without `[workspace]` fails closed.
///
#[oxdock_func(rpn, returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "excluded",
    code = r###"
    # Seed a workspace whose excludes mix one glob entry and one literal entry.
    IMPORT [STD]
    LET $root_manifest: STRING = """
        [workspace]
        members = ["crates/*"]
        exclude = ["crates/e*", "crates/manual"]
        """
    WRITE "Cargo.toml" $root_manifest
    LET $alpha_manifest: STRING = """
        [package]
        name = "alpha"
        """
    WRITE "crates/alpha/Cargo.toml" $alpha_manifest
    LET $exp_one_manifest: STRING = """
        [package]
        name = "exp-one"
        """
    WRITE "crates/exp-one/Cargo.toml" $exp_one_manifest
    LET $manual_manifest: STRING = """
        [package]
        name = "manual"
        """
    WRITE "crates/manual/Cargo.toml" $manual_manifest

    # The glob expands to exp-one; the literal prefix stays verbatim.
    LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
    ASSERT_EQ LEN($excluded) 2
    ASSERT_EQ $excluded.0 "crates/exp-one"
    ASSERT_EQ $excluded.1 "crates/manual"

    # Both excludes bite: only alpha survives as an effective member.
    LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
    ASSERT_EQ LEN($members) 1
    ASSERT_EQ $members.0 "crates/alpha"
    "###
)]
fn cargo_workspace_excluded<P: ProcessManager>(cx: &mut StepCtx<P>) -> DiagnosticResult<Value> {
    super::cargo_workspace::cargo_workspace_excluded(cx)
}

/// Directory of the Cargo workspace member package with this name.
///
/// Reads `Cargo.toml` at the current workspace root.
/// Uses the same resolution walk as `CARGO_WORKSPACE_MEMBERS`.
/// Then reads each effective member manifest.
///
/// Only effective members are consulted.
/// A non-member package with the same name never wins.
///
/// Returns `.` for the root package.
/// Fails on a miss or a duplicate name.
/// An unparseable member manifest fails closed.
///
#[oxdock_func(rpn, returns = TypeTag::String)]
#[example(
    name = "package dir",
    code = r###"
    # Seed a root package workspace: the root package is implicit, members omit it.
    IMPORT [STD]
    LET $root_manifest: STRING = """
        [package]
        name = "root-pkg"

        [workspace]
        members = ["crates/*"]
        """
    WRITE "Cargo.toml" $root_manifest
    LET $alpha_manifest: STRING = """
        [package]
        name = "alpha"
        """
    WRITE "crates/alpha/Cargo.toml" $alpha_manifest

    # Lookup resolves the implicit root package to "." and a glob member by name.
    LET $root: STRING = CARGO_PACKAGE_DIR("root-pkg")
    ASSERT_EQ $root "."
    LET $alpha: STRING = CARGO_PACKAGE_DIR("alpha")
    ASSERT_EQ $alpha "crates/alpha"
    "###
)]
fn cargo_package_dir<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Package name to locate among the effective members.
    name: String,
) -> DiagnosticResult<Value> {
    super::cargo_workspace::cargo_package_dir(cx, &name)
}

/// List the DLLs a Windows Portable Executable (PE) image imports.
///
/// PE is the executable file format used for Windows `.exe` and
/// `.dll` files. See the [PE format specification](https://learn.microsoft.com/en-us/windows/win32/debug/pe-format).
/// Reads the file passively and parses its import directory:
/// the image never executes, so an ARM64 PE parses on an x64
/// host exactly like a native one. Only imported DLL names
/// are returned, in import order. A file that is not a
/// well-formed PE image fails instead of reporting no
/// imports. Compose with `INTERPRETER()` to inspect the
/// running binary itself: `WINDOWS_PE_IMPORTS(INTERPRETER())`.
///
#[oxdock_func(rpn, returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "imports",
    code = r###"
    # The running binary lists its own imported DLLs.
    IMPORT [STD]
    [os:windows] {
      WORKSPACE SYSTEM
      LET $imports: LIST<STRING> = WINDOWS_PE_IMPORTS(INTERPRETER())
      LET $json: STRING = TO_JSON($imports)
      LET $has_kernel32: BOOL = TEXT_MATCH($json, "(?i)\"kernel32[.]dll\"")
      ASSERT_EQ $has_kernel32 true
    }
    "###
)]
fn windows_pe_imports<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Windows PE image path to list the imports of.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&path)?;
    super::args::windows_pe_imports_at_path(&text, cx)
}

/// Hash a workspace file or directory with SHA-256.
///
/// The argument is always a path: reads through the workspace guard
/// like the file-loading builtins, so relative paths resolve against
/// the script cwd. To hash a literal string's bytes instead, use
/// `ASSERT_EQ --hash <digest> <string>`, which hashes the actual
/// directly. Returns the 64 lowercase hex chars with no trailing
/// newline.
///
#[oxdock_func(rpn, returns = TypeTag::String)]
#[example(
    name = "hash",
    code = r###"
    IMPORT [STD]
    WRITE payload.txt hello
    LET $digest: STRING = HASH_SHA256("payload.txt")
    ASSERT_EQ $digest "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    "###
)]
fn hash_sha256<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Workspace file or directory path to hash.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    use sha2::Digest;

    let text = super::args::string_or_path_text(&path)?;
    let target = cx.state.fs.resolve_read(&cx.state.cwd, &text)?;
    let mut hasher = sha2::Sha256::new();
    super::fs_ops::hash_path(cx.state.fs.as_ref(), &target, "", &mut hasher)?;
    let digest = hasher.finalize();
    let bytes: &[u8] = digest.as_ref();
    Ok(Value::string(oxdock_utils::hex_encode(bytes)))
}

/// Current working directory as an absolute `PATH`.
///
/// The directory is already resolved and concrete, so the word is
/// ready to consume: guard checks still run at the consuming step,
/// and `STRING` demotion renders the stored text verbatim. Under a
/// pending snapshot the word carries the snapshot-pending sentinel
/// text, so snapshot scripts keep working unchanged.
///
#[oxdock_func(rpn, returns = TypeTag::Path)]
#[example(
    name = "cwd",
    code = r###"
    # CWD binds PATH; demoting to STRING renders the resolved text.
    IMPORT [STD]
    WORKDIR sub
    LET $c: PATH = CWD()
    LET $text: STRING = $c
    ASSERT_CONTAINS $text "sub"
    "###
)]
fn cwd<P: ProcessManager>(cx: &mut StepCtx<P>) -> DiagnosticResult<Value> {
    if cx.state.fs.is_snapshot_pending() {
        return Ok(super::args::path_value(super::SNAPSHOT_PENDING_DISPLAY));
    }
    let concrete = cx.state.fs.concretize_cwd(&cx.state.cwd);
    let real = super::fs_ops::canonical_cwd(cx.state.fs.as_ref(), &concrete)?;
    Ok(super::args::path_value(&real))
}

/// Parse TOML text already held in memory.
///
/// Uses the same conversion as file loading, so fetch bodies, file
/// contents, and captured text share one JSON/TOML shape.
///
#[oxdock_func(pure, returns = TypeTag::MapOf(std::sync::Arc::new(TypeTag::Any)))]
#[example(
    name = "parse",
    code = r###"
    IMPORT [STD]
    LET $doc: MAP<title: STRING, ...> = PARSE_TOML("title = \"demo\"")
    ASSERT_EQ $doc.title "demo"
    "###
)]
fn parse_toml(
    /// TOML text already held in memory.
    text: String,
) -> DiagnosticResult<Value> {
    super::args::parse_toml_from_value(Value::string(text))
}

/// Parse JSON text already held in memory.
///
/// Uses the same conversion as file loading, so fetch bodies, file
/// contents, and captured text share one JSON value shape. Returns
/// `ANY` by design, matching `LOAD_JSON`: a top-level array or scalar
/// parses to `LIST` or a scalar word. `LET` coercion still checks the
/// actual value at assignment.
///
#[oxdock_func(pure, returns = TypeTag::Any)]
#[example(
    name = "parse",
    code = r###"
    # Parse in-memory JSON text with the same conversion as file loading.
    IMPORT [STD]
    LET $body: STRING = "{\"a\": 1}"
    LET $doc: ANY = PARSE_JSON($body)
    ASSERT_EQ $doc.a 1

    # Top-level arrays parse to LIST, which is why the return is ANY.
    LET $items: LIST<ANY> = PARSE_JSON("[1, 2]")
    ASSERT_EQ $items.0 1
    ASSERT_EQ $items.1 2
    "###
)]
fn parse_json(
    /// JSON text already held in memory.
    text: String,
) -> DiagnosticResult<Value> {
    super::args::parse_json_from_value(Value::string(text))
}

/// Describe a filesystem entry.
///
/// Reports file, dir, symlink (no-follow), or absent. AST-only by design;
/// there is no RPN arm for filesystem IO.
///
#[oxdock_func(returns = TypeTag::String)]
#[example(
    name = "describe",
    code = r###"
    IMPORT [STD]
    WRITE "entry.txt" "words"
    LET $kind: STRING = PATH_TYPE("entry.txt")
    ASSERT_EQ $kind "file"
    LET $missing: STRING = PATH_TYPE("no-such-entry.txt")
    ASSERT_EQ $missing "absent"
    "###
)]
fn path_type<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Workspace path of the entry to describe.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&path)?;
    super::args::path_type_from_value(&[Value::string(text)], cx)
}

/// Report whether an ordinary file can be created at a path.
///
/// Walks up to the nearest existing ancestor, requires it be a
/// directory, and probes writability by creating and deleting a probe
/// file, so retry loops never litter. The empty string is false.
/// AST-only by design, like `PATH_TYPE`: there is no RPN arm for
/// filesystem IO.
///
#[oxdock_func(returns = TypeTag::Bool)]
#[example(
    name = "probe",
    code = r###"
    # An absent nested path is writable when its ancestor is.
    IMPORT [STD]
    LET $fresh: BOOL = PATH_WRITABLE("probe-check/nested/file.txt")
    ASSERT_EQ $fresh true

    # The empty string never aliases the working directory.
    LET $empty: BOOL = PATH_WRITABLE("")
    ASSERT_EQ $empty false
    "###
)]
fn path_writable<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Workspace path to probe for file creation.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&path)?;
    super::args::path_writable_from_value(&[Value::string(text)], cx)
}

/// Report whether a name resolves to an executable file (#100).
///
/// Bare command names search `env:PATH` (`IS_EXEC("tar")` finds the
/// first executable `tar`, plus `tar.exe`, on `PATH`); spellings
/// containing a separator check that file directly. True means a real
/// file with an executable bit on Unix, or a `PATHEXT` extension on
/// Windows: each `env:PATHEXT` entry is probed in order (unset or empty
/// probes nothing). Absolute `PATH` entries resolve through the workspace as
/// usual, so host probing wants `WORKSPACE SYSTEM` and an inherited
/// `PATH`; anything unresolvable reads false, never errors. AST-only
/// by design, like `PATH_TYPE`: there is no RPN arm for filesystem IO.
///
#[oxdock_func(returns = TypeTag::Bool)]
#[example(
    name = "probe",
    code = r###"
    # Missing tools read false instead of failing the run.
    IMPORT [STD]
    LET $missing: BOOL = IS_EXEC("no-such-tool-xyz")
    ASSERT_EQ $missing false

    # Plain files are not executable on any platform.
    WRITE tool.txt payload
    LET $plain: BOOL = IS_EXEC("tool.txt")
    ASSERT_EQ $plain false
    "###
)]
fn is_exec<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Command name or file path to probe.
    #[union(String, Path)]
    name: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&name)?;
    super::args::is_exec_from_value(&[Value::string(text)], cx)
}

/// Report whether a workspace path names an ordinary file.
///
/// No-follow by design like `PATH_TYPE`: a symlink is neither a file
/// nor a directory, so it reads false here. Missing or unresolvable
/// paths read false, never error. AST-only by design, like `PATH_TYPE`:
/// there is no RPN arm for filesystem IO.
///
#[oxdock_func(returns = TypeTag::Bool)]
#[example(
    name = "probe",
    code = r###"
    # Ordinary files read true; missing paths read false.
    IMPORT [STD]
    WRITE "entry.txt" "words"
    LET $hit: BOOL = IS_FILE("entry.txt")
    ASSERT_EQ $hit true
    LET $miss: BOOL = IS_FILE("no-such-entry.txt")
    ASSERT_EQ $miss false
    "###
)]
fn is_file<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Workspace path to probe.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&path)?;
    Ok(Value::bool(super::args::path_is_file(cx, &text)))
}

/// Report whether a workspace path names a directory.
///
/// No-follow by design like `PATH_TYPE`: a symlink is neither a file
/// nor a directory, so it reads false here. Missing or unresolvable
/// paths read false, never error. AST-only by design, like `PATH_TYPE`:
/// there is no RPN arm for filesystem IO.
///
#[oxdock_func(returns = TypeTag::Bool)]
#[example(
    name = "probe",
    code = r###"
    # Directories read true; files read false.
    IMPORT [STD]
    LET $hit: BOOL = IS_DIR(".")
    ASSERT_EQ $hit true
    WRITE "entry.txt" "words"
    LET $miss: BOOL = IS_DIR("entry.txt")
    ASSERT_EQ $miss false
    "###
)]
fn is_dir<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Workspace path to probe.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&path)?;
    Ok(Value::bool(super::args::path_is_dir(cx, &text)))
}

/// Report whether a workspace path exists in any form.
///
/// True for files, directories, and symlinks; false for absent or
/// unresolvable paths, never an error. AST-only by design, like
/// `PATH_TYPE`: there is no RPN arm for filesystem IO.
///
#[oxdock_func(returns = TypeTag::Bool)]
#[example(
    name = "probe",
    code = r###"
    # Present entries read true; absent paths read false.
    IMPORT [STD]
    WRITE "entry.txt" "words"
    LET $hit: BOOL = EXISTS("entry.txt")
    ASSERT_EQ $hit true
    LET $miss: BOOL = EXISTS("no-such-entry.txt")
    ASSERT_EQ $miss false
    "###
)]
fn exists<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Workspace path to probe.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&path)?;
    Ok(Value::bool(super::args::path_exists(cx, &text)))
}

/// Report whether a map holds a key.
///
/// Pure `MAP` probe so scripts can branch on optional fields without
/// tripping the strict missing-key error.
///
#[oxdock_func(pure, returns = TypeTag::Bool)]
#[example(
    name = "probe",
    code = r###"
    IMPORT [STD]
    LET $m: MAP<a: INT, ...> = PARSE_JSON("{\"a\": 1}")
    LET $hit: BOOL = HAS_KEY($m, "a")
    ASSERT_EQ $hit true
    LET $miss: BOOL = HAS_KEY($m, "b")
    ASSERT_EQ $miss false
    "###
)]
fn has_key(
    /// Map to probe.
    map: BTreeMap<String, Value>,
    /// Key to look up.
    key: String,
) -> DiagnosticResult<Value> {
    super::args::has_key_from_value(Value::map(map), &key)
}

/// Read one map entry, or a nested entry by key path, with a
/// default for absent keys or segments.
///
/// Pure `MAP` getter so optional flags cost one line instead of a
/// `HAS_KEY` + index + rebind triple: present keys return their
/// value verbatim (no coercion), absent keys return `default`.
/// A `STRING` key reads one level (a dot inside it stays one key);
/// a `LIST<STRING>` key walks one `MAP` level per segment, an absent
/// segment at any depth returns `default`, and a
/// present-but-non-`MAP` intermediate fails naming the consumed
/// path prefix instead of silently returning the default. An
/// empty `LIST` returns the input map itself. The found value
/// returns verbatim: typed bindings runtime-check it.
#[oxdock_func(pure, returns = TypeTag::Any)]
#[example(
    name = "present and absent",
    code = r###"
    # Present keys return verbatim; absent keys return the default.
    IMPORT [STD]
    LET $m: MAP<a: INT, ...> = PARSE_JSON("{\"a\": 1}")
    LET $hit: INT = MAP_GET($m, "a", 0)
    ASSERT_EQ $hit 1
    LET $miss: INT = MAP_GET($m, "b", 0)
    ASSERT_EQ $miss 0
    "###
)]
#[example(
    name = "nested path present and absent at depth",
    code = r###"
    # A LIST<STRING> key walks nested maps; an absent segment returns the default.
    IMPORT [STD]
    LET $m: MAP<
      workspace: MAP<
        metadata: MAP<
          release: MAP<
            github: MAP<
              installer_variant: STRING,
              ...
            >,
            ...
          >,
          ...
        >,
        ...
      >,
      ...
    > = {workspace: {metadata: {release: {github: {installer_variant: "oxdock"}}}}}
    LET $variant: STRING = MAP_GET($m, ["workspace", "metadata", "release", "github", "installer_variant"], "")
    ASSERT_EQ $variant "oxdock"
    LET $missing: STRING = MAP_GET($m, ["workspace", "metadata", "release", "github", "installer_product"], "")
    ASSERT_EQ $missing ""
    "###
)]
#[example(
    name = "empty list returns the input",
    code = r###"
    # An empty LIST key returns the input map itself.
    IMPORT [STD]
    LET $m: MAP<a: INT> = {a: 1}
    LET $same: MAP<a: INT> = MAP_GET($m, [], {})
    ASSERT_EQ $same.a 1
    "###
)]
#[example(
    name = "non-map intermediate fails",
    fence_meta = "expect_error:\"MAP_GET path 'workspace' is STRING, not MAP\"",
    code = r###"
    # A present non-MAP segment fails instead of returning the default.
    IMPORT [STD]
    LET $m: MAP<workspace: STRING> = {workspace: "nope"}
    LET $v: STRING = MAP_GET($m, ["workspace", "metadata"], "")
    "###
)]
fn map_get(
    /// Map to read.
    map: BTreeMap<String, Value>,
    /// Key to look up: one `STRING` key, or a `LIST<STRING>` path.
    #[union(String, List<String>)]
    key: Value,
    /// Default for absent keys or segments.
    default: Value,
) -> DiagnosticResult<Value> {
    super::args::map_get_from_value(&map, &key, default)
}

/// Insert one key into a map, returning the extended map.
///
/// Fails on duplicates so two entries sharing a key fail the run
/// instead of silently shadowing each other.
///
/// A frozen (`CONST`-derived) map fails instead of deriving: `CONST`
/// bindings never produce a mutable map, so snapshot explicitly
/// through a `LET` copy of unfrozen data if derivation is intended.
///
#[oxdock_func(pure, returns = TypeTag::MapOf(std::sync::Arc::new(TypeTag::Any)))]
#[example(
    name = "insert",
    code = r###"
    IMPORT [STD]
    LET $m: MAP<seed: INT, a: INT> = MAP_SET({seed: 0}, "a", 1)
    ASSERT_EQ $m.a 1
    "###
)]
fn map_set(
    /// Map to insert into.
    #[reject_frozen]
    map: BTreeMap<String, Value>,
    /// Key to insert; duplicates fail.
    key: String,
    /// Value to store.
    value: Value,
) -> DiagnosticResult<Value> {
    super::args::map_set_from_value(Value::map(map), key, value)
}

/// Draw a random `FLOAT` uniformly from [0, 1), optionally seeded.
///
/// Impure by design: unseeded calls return different values, so this
/// runs on the AST script path only, never as a `{{ }}` placeholder
/// call. A seed draws the same value on every run, for deterministic
/// fixtures. Scale and shift the draw for wider ranges.
///
#[oxdock_func(returns = TypeTag::Float, summary = "Draw a random `FLOAT` uniformly from [0, 1), optionally seeded.")]
#[example(
    name = "seeded draw",
    code = r###"
    # A seed draws the same value on every run.
    IMPORT [STD]
    LET $one: FLOAT = RAND({seed: 7})
    LET $two: FLOAT = RAND({seed: 7})
    ASSERT_EQ $one $two
    "###
)]
#[example(
    name = "unseeded draw",
    code = r###"
    # Scale a unit draw into a backoff delay between 1 and 11 seconds.
    IMPORT [STD]
    LET $draw: FLOAT = RAND()
    LET $delay: FLOAT = 1.0 + $draw * 10.0
    IF $delay < 1.0 {
        FAIL "trap: RAND draw below range"
    }
    IF $delay >= 11.0 {
        FAIL "trap: RAND draw above range"
    }
    ECHO "retrying in {{ $delay }}s"
    "###
)]
fn rand<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Draw settings: `seed`. Omittable: a missing options `MAP` fills `{}`.
    #[options("seed?: INT")]
    #[optional]
    options: BTreeMap<String, Value>,
) -> DiagnosticResult<Value> {
    let _ = cx;
    // `check_options` in the wrapper verified the shape above; the
    // read below narrows infallibly after.
    let seed = options
        .get("seed")
        .map(|value| value.as_i64().expect("check_options verified INT"));
    super::args::rand_float_from_value(seed)
}

/// Encode a `STRING` as standard base64.
///
/// Padded RFC 4648 alphabet, so encoded output pastes into any
/// standard decoder. Pairs with `BASE64_DECODE` for the round trip.
///
#[oxdock_func(pure, returns = TypeTag::String)]
#[example(
    name = "encode",
    code = r###"
    # Encode text to standard base64.
    IMPORT [STD]
    LET $encoded: STRING = BASE64_ENCODE("hello")
    ASSERT_EQ $encoded "aGVsbG8="
    "###
)]
fn base64_encode(
    /// Text to encode.
    text: String,
) -> DiagnosticResult<Value> {
    super::args::base64_encode_from_value(Value::string(text))
}

/// Decode standard base64 to a `STRING`.
///
/// Fails naming the input on invalid alphabet characters or
/// non-UTF-8 payloads instead of rendering a silent empty. Pairs
/// with `BASE64_ENCODE` for the round trip.
///
#[oxdock_func(pure, returns = TypeTag::String)]
#[example(
    name = "decode",
    code = r###"
    # Decode standard base64 back to text.
    IMPORT [STD]
    LET $decoded: STRING = BASE64_DECODE("aGVsbG8=")
    ASSERT_EQ $decoded "hello"
    "###
)]
fn base64_decode(
    /// Base64 text to decode.
    text: String,
) -> DiagnosticResult<Value> {
    super::args::base64_decode_from_value(Value::string(text))
}

/// Encode a script value as JSON text.
///
/// Maps stay sorted; only template-safe shapes (`STRING`, `INT`, `FLOAT`,
/// `BOOL`, `NULL`, `PATH`, `LIST`, `MAP`) survive, anything else fails here
/// instead of rendering as a silent empty. `PATH` values encode as
/// their stored text, including paths nested inside maps and lists.
/// No trailing newline is added: file writers append `\n` at the
/// write site when they want POSIX line termination.
///
/// A trailing options `MAP` carries `pretty`:
/// `TO_JSON($value, {pretty: true})` indents with two spaces for
/// canonical human-readable artifacts, still sorted. The `MAP` omits
/// freely in every context (AST, compiled math, and `{{ }}`
/// placeholders alike), and a missing `MAP` or `pretty: false` keeps
/// the compact single-line form. Unknown options and non-`BOOL`
/// `pretty` values fail naming the option.
///
#[oxdock_func(pure, returns = TypeTag::String)]
#[example(
    name = "encode",
    code = r###"
    IMPORT [STD]
    LET $json: STRING = TO_JSON({a: 1})
    ASSERT_EQ $json "{\"a\":1}"

    # PATH values encode as their stored text.
    LET $path_json: STRING = TO_JSON(PATH_DIR("some-dir/sub/some-file"))
    ASSERT_EQ $path_json "\"some-dir/sub\""

    # The pretty option indents with two spaces and keeps sorted keys.
    LET $pretty_json: STRING = TO_JSON({b: 1, a: [true]}, {pretty: true})
    LET $expected_pretty: STRING = """
        {
          "a": [
            true
          ],
          "b": 1
        }
        """
    ASSERT_EQ $pretty_json $expected_pretty

    # Omitting the options MAP, or setting pretty to false, stays compact.
    LET $compact_json: STRING = TO_JSON({b: 1, a: [true]}, {pretty: false})
    ASSERT_EQ $compact_json "{\"a\":[true],\"b\":1}"
    "###
)]
fn to_json(
    /// Value to encode as JSON.
    #[union(String, Int, Float, Bool, Null, Path, List, Map)]
    value: Value,
    /// Encoding settings: `pretty`. Omittable: a missing options `MAP` fills `{}`.
    #[options("pretty?: BOOL")]
    #[optional]
    options: BTreeMap<String, Value>,
) -> DiagnosticResult<Value> {
    let pretty = super::args::to_json_pretty_flag(&options)?;
    super::args::to_json_from_value(value, pretty)
}

/// Registered spelling of [`type_of`] below: static narrowing
/// matches on this owner, never a literal.
pub(crate) const TYPE_OF_NAME: &str = "TYPE_OF";

/// Name the word a value holds, for data-driven branching.
///
/// Returns the registered type word (`STRING`, `INT`, `FLOAT`, `BOOL`,
/// `LIST`, `MAP`, plus handle words like `PIPE`): the same name the
/// value prints in arity and coercion errors, so scripts can branch
/// on config shapes (a path string or a path list) without failing.
///
#[oxdock_func(pure, returns = TypeTag::String)]
#[example(
    name = "name the word",
    code = r###"
    IMPORT [STD]
    LET $word: STRING = TYPE_OF(42)
    ASSERT_EQ $word "INT"
    "###
)]
fn type_of(
    /// Value whose word to name.
    value: Value,
) -> DiagnosticResult<Value> {
    super::args::type_of_from_value(value)
}

/// Validate a value against an OxDock engine schema: a closed
/// schema from the registry shipped with the engine, backed by a
/// [schema-seal](https://docs.rs/schema-seal/latest/schema_seal/)
/// spec in Rust code plus a committed rolling lock.
///
/// Intended for tool and CI pipeline authors building on OxDock
/// engine componentry (for example, a custom release pipeline
/// enforcing the shipped release manifest schema before any build
/// or publish step runs). It is not a general-purpose validator
/// for caller-supplied schemas: `$schema_id` must name a schema
/// compiled into the engine registry.
///
/// Every call re-verifies the embedded lock fingerprint before
/// strict validation, so a spec edit that skips lock regeneration
/// fails closed here instead of silently widening the accepted
/// shape. Returns every problem found, rooted at `$prefix`, as
/// a `LIST<STRING>` (empty when the value conforms) so callers
/// render one diagnostic naming them all.
///
#[oxdock_func(pure, returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "validate against the OxDock engine release schema",
    code = r###"
    # A CI pipeline validates its release manifest against the
    # engine schema before any build or publish step runs.
    IMPORT [STD]
    LET $problems: LIST<STRING> = VALIDATE_OXDOCK_ENGINE_SCHEMA("oxdock.release", {release_branch: "pre-release", cargo: {skip_verify: true}}, "workspace.metadata.release")
    ASSERT_EQ LEN($problems) 0
    "###
)]
#[example(
    name = "every problem is listed",
    code = r###"
    # Every problem returns as one string, rooted at the prefix.
    IMPORT [STD]
    LET $problems: LIST<STRING> = VALIDATE_OXDOCK_ENGINE_SCHEMA("oxdock.release", {release_bins: ["demo"], cargo: {bogus: true, skip_verify: "maybe"}, github: false}, "workspace.metadata.release")
    ASSERT_EQ LEN($problems) 4
    ASSERT_EQ $problems.0 "workspace.metadata.release.cargo.skip_verify: expected boolean"
    ASSERT_EQ $problems.1 "workspace.metadata.release.cargo.bogus: undeclared field (add it to the schema and bump the version)"
    ASSERT_EQ $problems.2 "workspace.metadata.release.github: expected JSON object (table)"
    ASSERT_EQ $problems.3 "workspace.metadata.release.release_bins: undeclared field (add it to the schema and bump the version)"
    "###
)]
fn validate_oxdock_engine_schema(
    /// OxDock engine schema id, for example `oxdock.release`.
    schema_id: String,
    /// Value to validate closed-world against the OxDock engine schema.
    value: Value,
    /// Diagnostic prefix rooted ahead of failure paths, for example `workspace.metadata.release`.
    prefix: String,
) -> DiagnosticResult<Value> {
    super::sealed_schemas::validate_from_value(&schema_id, value, &prefix)
}

/// Duplicate policy for `MERGE_MAPS`, shared with scripts as the
/// `STD::MERGE_POLICY` literal-union type.
#[oxdock_enum]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MergePolicy {
    FailOnDuplicate,
    Overwrite,
}

/// Merge a `LIST` of `MAP`s in order under one duplicate policy.
///
/// `fail_on_duplicate` fails naming the repeated key, so two files
/// claiming one placeholder fail the run instead of shadowing each
/// other. `overwrite` lets later files win, for environment overlays.
/// Non `MAP` elements fail naming their position. The policy argument
/// is typed by the exported `STD::MERGE_POLICY` closed set
/// (`"fail_on_duplicate" | "overwrite"`), so scripts bind it as
/// `LET $p: MERGE_POLICY = "overwrite"` and pass `$p` typed.
///
/// A frozen (`CONST`-derived) list or element fails instead of
/// deriving, mirroring `MAP_SET`: `CONST` bindings never produce a
/// mutable map.
///
#[oxdock_func(pure, returns = TypeTag::MapOf(std::sync::Arc::new(TypeTag::Any)))]
#[example(
    name = "merge",
    code = r###"
    IMPORT [STD]
    LET $m: MAP<a: INT, b: INT> = MERGE_MAPS([{a: 1}, {b: 2}], "overwrite")
    ASSERT_EQ $m.a 1
    ASSERT_EQ $m.b 2
    "###
)]
fn merge_maps(
    /// `LIST` of `MAP`s to merge in order.
    #[reject_frozen]
    maps: Vec<BTreeMap<String, Value>>,
    /// Duplicate policy (`STD::MERGE_POLICY`).
    #[literal_enum]
    policy: MergePolicy,
) -> DiagnosticResult<Value> {
    super::args::merge_maps_from_value(
        Value::list(maps.into_iter().map(Value::map).collect()),
        policy.to_literal().to_string(),
    )
}

/// Report the running engine version.
///
/// Returns the workspace version baked in at compile time, so scripts
/// and agents can branch on engine behavior instead of probing it.
#[oxdock_func(pure, returns = TypeTag::String)]
#[example(
    name = "report",
    code = r###"
    # The engine reports its own build version as a dotted string.
    IMPORT [STD]
    LET $v: STRING = VERSION()
    ASSERT_CONTAINS $v "."
    "###
)]
fn version() -> DiagnosticResult<Value> {
    Ok(Value::string(env!("CARGO_PKG_VERSION").to_string()))
}

/// The target feature that links the C runtime statically.
/// Matched against the captured target features by
/// `compile_info` below: cargo's `CARGO_CFG_TARGET_FEATURE`
/// reflects rustc's resolved target configuration, so this
/// holds on targets that link statically by default (musl)
/// exactly as on targets whose build passed the flag.
const CRT_STATIC_FEATURE: &str = "crt-static";

/// Map keys returned by `compile_info` below. Single owner for
/// the key spellings: the constructor and its tests name keys
/// through these constants, never raw strings.
const COMPILE_INFO_VERSION_KEY: &str = "version";
const COMPILE_INFO_TARGET_KEY: &str = "target";
const COMPILE_INFO_HOST_KEY: &str = "host";
const COMPILE_INFO_PROFILE_KEY: &str = "profile";
const COMPILE_INFO_OPT_LEVEL_KEY: &str = "opt_level";
const COMPILE_INFO_DEBUG_KEY: &str = "debug";
const COMPILE_INFO_RUSTFLAGS_KEY: &str = "rustflags";
const COMPILE_INFO_FEATURES_KEY: &str = "features";
const COMPILE_INFO_TARGET_FEATURES_KEY: &str = "target_features";
const COMPILE_INFO_CRT_STATIC_KEY: &str = "crt_static";

/// Name of the exported `STD` record type carrying
/// `COMPILE_INFO` results: scripts bind it by name
/// (`LET $info: COMPILE_INFO = COMPILE_INFO()`), the same
/// `RecordSchema` export plugin modules use (for example
/// `SSH_SERVE_INFO`). Seeded into every run's type directory
/// by `std_record_schemas` below.
pub(super) const COMPILE_INFO_TYPE_NAME: &str = "COMPILE_INFO";

/// Name of the exported `STD` record type carrying `FUNC_DESCRIBE`
/// results: scripts bind it by name
/// (`LET $info: FUNC_DESCRIBE_INFO = FUNC_DESCRIBE("STD::INT")`) instead of
/// restating the bundle shape inline. Seeded into every run's type
/// directory by `std_record_schemas` below, beside the field table
/// it projects.
pub(super) const FUNC_DESCRIBE_INFO_TYPE_NAME: &str = "FUNC_DESCRIBE_INFO";

/// Name of the exported `STD` record type carrying `TYPE_DESCRIBE`
/// results: scripts bind it by name
/// (`LET $info: TYPE_DESCRIBE_INFO = TYPE_DESCRIBE("STRING")`)
/// instead of restating the shape inline. Seeded into every run's
/// type directory by `std_record_schemas` below, beside the field
/// table it projects.
pub(super) const TYPE_DESCRIBE_INFO_TYPE_NAME: &str = "TYPE_DESCRIBE_INFO";

/// `STD` record schemas seeded into every run's type directory
/// (`TypeSnapshot::new`). Single owner beside the field tables
/// they project: a schema travels with its producer builtin.
pub(super) fn std_record_schemas() -> Vec<RecordSchema> {
    vec![
        RecordSchema {
            name: COMPILE_INFO_TYPE_NAME,
            fields: compile_info_fields(),
        },
        RecordSchema {
            name: FUNC_DESCRIBE_INFO_TYPE_NAME,
            fields: func_describe_result_fields(),
        },
        RecordSchema {
            name: TYPE_DESCRIBE_INFO_TYPE_NAME,
            fields: type_describe_result_fields(),
        },
    ]
}

/// `STD` literal-union types seeded into every run's type directory
/// (`TypeSnapshot::new`), beside the record schemas above: scripts
/// bind them by name (`LET $p: MERGE_POLICY = "overwrite"`), and the
/// enums behind them type the matching builtin parameters.
pub(super) fn std_literal_types() -> [(&'static str, &'static [&'static str]); 2] {
    [
        ("MERGE_POLICY", MergePolicy::LITERALS),
        ("STREAM_NAME", StreamName::LITERALS),
    ]
}

/// Field table for the `COMPILE_INFO` result record. Shared by
/// the declared return tag and the generated reference docs, so
/// the shape scripts bind against is the shape the builtin
/// builds. Field names come from the `COMPILE_INFO_*_KEY`
/// constants above: one spelling owner for constructor, schema,
/// and tests.
fn compile_info_fields() -> Arc<[Field]> {
    Arc::from(vec![
        Field {
            name: COMPILE_INFO_VERSION_KEY.to_string(),
            ty: TypeTag::String,
            docs: "OxDock engine version.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: COMPILE_INFO_TARGET_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Target triple this binary was built for.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: COMPILE_INFO_HOST_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Host triple the build ran on.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: COMPILE_INFO_PROFILE_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Cargo profile this binary was built under.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: COMPILE_INFO_OPT_LEVEL_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Optimization level of the build profile.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: COMPILE_INFO_DEBUG_KEY.to_string(),
            ty: TypeTag::Bool,
            docs: "True when the build profile carries debug info.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: COMPILE_INFO_RUSTFLAGS_KEY.to_string(),
            ty: TypeTag::ListOf(Arc::new(TypeTag::String)),
            docs: "Exact RUSTFLAGS elements passed to this build.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: COMPILE_INFO_FEATURES_KEY.to_string(),
            ty: TypeTag::ListOf(Arc::new(TypeTag::String)),
            docs: "Enabled oxdock-core Cargo features (lowercase, underscore-normalized).",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: COMPILE_INFO_TARGET_FEATURES_KEY.to_string(),
            ty: TypeTag::ListOf(Arc::new(TypeTag::String)),
            docs: "Target features enabled for this build target.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: COMPILE_INFO_CRT_STATIC_KEY.to_string(),
            ty: TypeTag::Bool,
            docs: "True when the target links the C runtime statically (crt-static target feature).",
            optional: false,
            default: None,
            alias: None,
        },
    ])
}

/// Report the compilation info this binary was built with.
///
/// Captured at build time as typed consts: target and host
/// triples, profile, opt level, debug flag, the exact RUSTFLAGS
/// elements, enabled features, target features, and whether
/// the target links the C runtime statically. Scripts assert
/// compilation flags on the running binary itself instead of
/// probing the artifact from outside.
#[oxdock_func(pure, returns = TypeTag::Record(compile_info_fields(), false))]
#[example(
    name = "compile-info",
    code = r###"
    # Compilation info reports the flags this binary was built
    # with, so a script can assert linkage properties of the
    # binary running it. The target triple names the platform
    # the binary was built for.
    IMPORT [STD]
    LET $info: COMPILE_INFO = COMPILE_INFO()
    [os:windows] ASSERT_CONTAINS $info.target "windows"
    [os:macos] ASSERT_CONTAINS $info.target "apple-darwin"
    [os:linux] ASSERT_CONTAINS $info.target "linux"

    # Typed binds pin the shapes scripts bind against. Profile
    # and debug level are reported as captured: neither implies
    # the other (a debug-profile build can strip debug info and
    # a release build can carry it), so scripts assert the
    # property they need directly.
    LET $profile: STRING = $info.profile
    LET $debug: BOOL = $info.debug
    LET $rustflags: LIST<STRING> = $info.rustflags
    LET $features: LIST<STRING> = $info.features
    LET $target_features: LIST<STRING> = $info.target_features

    # crt_static follows the resolved target features cargo
    # captured for this build, not the raw rustflags tokens: a
    # pipeline windows build (which passes the static CRT flag)
    # reads true here, a plain local build reads false, and a
    # musl build reads true with no flag at all.
    ASSERT_EQ $info.crt_static CONTAINS($target_features, "crt-static")
    "###
)]
fn compile_info() -> DiagnosticResult<Value> {
    use crate::compile_info_capture as captured;
    let crt_static = captured::TARGET_FEATURES.contains(&CRT_STATIC_FEATURE);
    let strings = |entries: &[&str]| -> Value {
        Value::list(
            entries
                .iter()
                .map(|entry| Value::string(entry.to_string()))
                .collect(),
        )
    };
    let mut info = BTreeMap::new();
    info.insert(
        COMPILE_INFO_VERSION_KEY.to_string(),
        Value::string(env!("CARGO_PKG_VERSION").to_string()),
    );
    info.insert(
        COMPILE_INFO_TARGET_KEY.to_string(),
        Value::string(captured::TARGET.to_string()),
    );
    info.insert(
        COMPILE_INFO_HOST_KEY.to_string(),
        Value::string(captured::HOST.to_string()),
    );
    info.insert(
        COMPILE_INFO_PROFILE_KEY.to_string(),
        Value::string(captured::PROFILE.to_string()),
    );
    info.insert(
        COMPILE_INFO_OPT_LEVEL_KEY.to_string(),
        Value::string(captured::OPT_LEVEL.to_string()),
    );
    info.insert(
        COMPILE_INFO_DEBUG_KEY.to_string(),
        Value::bool(captured::DEBUG),
    );
    info.insert(
        COMPILE_INFO_RUSTFLAGS_KEY.to_string(),
        strings(captured::RUSTFLAGS),
    );
    info.insert(
        COMPILE_INFO_FEATURES_KEY.to_string(),
        strings(captured::FEATURES),
    );
    info.insert(
        COMPILE_INFO_TARGET_FEATURES_KEY.to_string(),
        strings(captured::TARGET_FEATURES),
    );
    info.insert(
        COMPILE_INFO_CRT_STATIC_KEY.to_string(),
        Value::bool(crt_static),
    );
    Ok(Value::map(info))
}

/// List all visible function names.
///
/// Sorted `LIST` of qualified `MODULE::NAME` entries: DSL-defined plus native
/// plus host-registered names.
#[oxdock_func(returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "list",
    code = r###"
    IMPORT [STD]
    LET $names: LIST<STRING> = FUNCTIONS()
    ASSERT_CONTAINS $names "STD::INT"
    "###
)]
fn functions<P: ProcessManager>(cx: &mut StepCtx<P>) -> DiagnosticResult<Value> {
    let mut names: Vec<String> = cx
        .state
        .list_functions()
        .into_iter()
        .map(|meta| meta.name)
        .collect();
    names.sort();
    names.dedup();
    Ok(Value::list(names.into_iter().map(Value::string).collect()))
}

/// Report the verbatim CLI tail after the script position.
///
/// Staged per run from `Options.script_args` (#226): everything after
/// the script file (or `--script <file>`), with one leading `--`
/// stripped. Never merged with interpreter flags, so `--dry-run`
/// after the script arrives here instead of enabling dry-run.
#[oxdock_func(returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "empty",
    code = r###"
    # With no staged args the list is empty.
    IMPORT [STD]
    LET $args: LIST<STRING> = ARGV()
    LET $n: INT = LEN($args)
    ASSERT_EQ $n 0
    "###
)]
fn argv<P: ProcessManager>(cx: &mut StepCtx<P>) -> DiagnosticResult<Value> {
    Ok(Value::list(
        cx.state
            .io
            .script_args()
            .iter()
            .cloned()
            .map(Value::string)
            .collect(),
    ))
}

/// Parse an argv tail against `TYPE FLAGS`, returning flags and positionals.
///
/// Consumes a `LIST<STRING>` (usually `STD::ARGV()`) with the `lexopt`
/// tokenizer. Long `--key=value` binds the string value. Bare long
/// `--key` binds `true`. Short `-a` binds `true`. One `--` entry ends
/// option parsing, so the rest lands in `positionals`. Duplicate keys
/// overwrite in order, so the last occurrence wins.
///
/// The schema is always `TYPE FLAGS`: a `MAP` shape with scalar
/// fields. Present flags coerce to their target (`BOOL` accepts
/// `true`/`false` spellings, `INT`/`FLOAT` parse their strings); bare
/// `--key` for a non-`BOOL` target fails naming the flag. Missing
/// flags fill their `= default`, missing required flags fail, and
/// unknown flags fail. Defaults are literals only: `INT`, `FLOAT`,
/// `BOOL`, and double-quoted `STRING`. A variable or expression in
/// place of a literal fails the `TYPE` statement, so defaults stay
/// plain data in the shape. Absent optional flags without a default stay
/// absent (read them with a typed `MAP_GET` default). `positionals` is
/// omitted when empty, so a flags only `MAP<flags: FLAGS>` binds clean.
pub struct ParseArgs;

impl<P: ProcessManager> OxDockFn<P> for ParseArgs {
    fn registration() -> HostRegistration<P> {
        let func: NativeFn<P> = Arc::new(|cx: &mut StepCtx<P>, values: Vec<Value>| {
            if values.len() != 1 {
                return Err(std_diag::std_parse_args_arity(values.len()));
            }
            let mut iter = values.into_iter();
            let args_val = iter.next().expect("arity checked above");
            let args =
                string_list_arg(&args_val, &format!("{FUNC_PARSE_ARGS}() argument `$args`"))?;
            let specs = resolve_flags_specs(cx)?;
            let (raw, positionals) = tokenize_raw_args(args)?;
            let coerced = coerce_flags(&specs, &raw)?;
            let mut out = BTreeMap::new();
            out.insert("flags".to_string(), Value::map(coerced));
            if !positionals.is_empty() {
                out.insert("positionals".to_string(), Value::list(positionals));
            }
            Ok(Value::map(out))
        });
        HostRegistration::Stateful {
            name: FUNC_PARSE_ARGS.to_string(),
            meta: FuncMeta {
                name: FUNC_PARSE_ARGS.to_string(),
                module: String::new(),
                kind: FuncKind::HostPure,
                params: Some(vec![FuncParam {
                    name: "args".to_string(),
                    param_type: Some(TypeTag::ListOf(Arc::new(TypeTag::String))),
                    allowed: None,
                    docs: "Argv tail to parse, usually from `STD::ARGV()`.",
                    options: None,
                    optional: false,
                }]),
                returns: Some(TypeTag::Record(
                    Arc::from([
                        Field {
                            name: "flags".to_string(),
                            ty: TypeTag::Map,
                            docs: "Flags coerced to `TYPE FLAGS`.",
                            optional: false,
                            default: None,

                            alias: None,
                        },
                        Field {
                            name: "positionals".to_string(),
                            ty: TypeTag::ListOf(Arc::new(TypeTag::String)),
                            docs: "Trailing values and entries after the first double dash. Omitted when empty.",
                            optional: true,
                            default: None,

                            alias: None,
                        },
                    ]),
                    false,
                )),
                rpn: true,
                summary: "Parse an argv tail against TYPE FLAGS.",
                docs: "Consumes a `LIST<STRING>` with the `lexopt` tokenizer and coerces flags through `TYPE FLAGS`. See the function reference for the coercion and omission rules.",
                examples: &[
                    crate::Example {
                        name: "flags and positionals",
                        fence_meta: None,
                        code: indoc::indoc! {r#"
                            IMPORT [STD]
                            # One schema TYPE drives coercion; the pair binds both slots.
                            TYPE FLAGS = MAP<model: STRING, verbose?: BOOL>
                            TYPE POSITIONS = LIST<STRING>
                            TYPE PARSED = MAP<flags: FLAGS, positionals?: POSITIONS>
                            LET $parsed: PARSED = PARSE_ARGS(["--model=gpt-4", "--verbose", "serve"])
                            LET $flags: FLAGS = $parsed.flags
                            ASSERT_EQ $flags.model "gpt-4"
                            ASSERT_EQ $flags.verbose true
                            ASSERT_EQ $parsed.positionals.0 "serve"
                        "#},
                    },
                    crate::Example {
                        name: "optional stays absent",
                        fence_meta: None,
                        code: indoc::indoc! {r#"
                            IMPORT [STD]
                            # Absent optionals stay absent; read them with a typed MAP_GET default.
                            TYPE FLAGS = MAP<model: STRING, propose?: BOOL>
                            TYPE POSITIONS = LIST<STRING>
                            TYPE PARSED = MAP<flags: FLAGS, positionals?: POSITIONS>
                            LET $parsed: PARSED = PARSE_ARGS(["--model=x"])
                            LET $flags: FLAGS = $parsed.flags
                            LET $propose: BOOL = MAP_GET($flags, "propose", false)
                            ASSERT_EQ $propose false
                        "#},
                    },
                    crate::Example {
                        name: "flags only omits positionals",
                        fence_meta: None,
                        code: indoc::indoc! {r#"
                            IMPORT [STD]
                            # Empty positionals are omitted, so declare the slot
                            # optional to bind a flags-only run clean.
                            TYPE FLAGS = MAP<model: STRING>
                            TYPE POSITIONS = LIST<STRING>
                            TYPE PARSED = MAP<flags: FLAGS, positionals?: POSITIONS>
                            LET $parsed: PARSED = PARSE_ARGS(["--model=x"])
                            LET $flags: FLAGS = $parsed.flags
                            ASSERT_EQ $flags.model "x"
                        "#},
                    },
                    crate::Example {
                        name: "literal defaults",
                        fence_meta: None,
                        code: indoc::indoc! {r#"
                            IMPORT [STD]
                            # Defaults are literals only: INT, FLOAT, BOOL,
                            # and double-quoted STRING fill absent flags.
                            TYPE FLAGS = MAP<retries: INT = 2, ratio: FLOAT = 2.5, verbose: BOOL = true, model: STRING = "gpt-4">
                            TYPE POSITIONS = LIST<STRING>
                            TYPE PARSED = MAP<flags: FLAGS, positionals?: POSITIONS>
                            LET $parsed: PARSED = PARSE_ARGS([])
                            LET $flags: FLAGS = $parsed.flags
                            ASSERT_EQ $flags.retries 2
                            ASSERT_EQ $flags.verbose true
                            ASSERT_EQ $flags.model "gpt-4"
                            LET $ratio_ok: BOOL = $flags.ratio == 2.5
                            ASSERT_EQ $ratio_ok true
                        "#},
                    },
                    crate::Example {
                        name: "variable default fails",
                        fence_meta: Some("expect_error:\"expected default literal\""),
                        code: indoc::indoc! {r#"
                            IMPORT [STD]
                            # Defaults are literals: a variable in place
                            # of a literal fails instead of evaluating.
                            TYPE FLAGS = MAP<n: INT = $x>
                            TYPE POSITIONS = LIST<STRING>
                            TYPE PARSED = MAP<flags: FLAGS, positionals?: POSITIONS>
                            LET $p: PARSED = PARSE_ARGS([])
                        "#},
                    },
                    crate::Example {
                        name: "missing required",
                        fence_meta: Some("expect_error:\"missing required flag\""),
                        code: indoc::indoc! {r#"
                            IMPORT [STD]
                            # Absent required flags fail naming the flag.
                            TYPE FLAGS = MAP<model: STRING>
                            TYPE POSITIONS = LIST<STRING>
                            TYPE PARSED = MAP<flags: FLAGS, positionals?: POSITIONS>
                            LET $parsed: PARSED = PARSE_ARGS([])
                        "#},
                    },
                    crate::Example {
                        name: "unknown flag",
                        fence_meta: Some("expect_error:\"unknown flag\""),
                        code: indoc::indoc! {r#"
                            IMPORT [STD]
                            # Undeclared flags fail instead of passing through.
                            TYPE FLAGS = MAP<model: STRING>
                            TYPE POSITIONS = LIST<STRING>
                            TYPE PARSED = MAP<flags: FLAGS, positionals?: POSITIONS>
                            LET $parsed: PARSED = PARSE_ARGS(["--model=x", "--nope=1"])
                        "#},
                    },
                    crate::Example {
                        name: "alias accepted",
                        fence_meta: None,
                        code: indoc::indoc! {r#"
                            IMPORT [STD]
                            # One canonical key binds both spellings; the
                            # alias never appears as a separate key.
                            TYPE FLAGS = MAP<h: BOOL ALIAS help>
                            TYPE POSITIONS = LIST<STRING>
                            TYPE PARSED = MAP<flags: FLAGS, positionals?: POSITIONS>
                            LET $a: PARSED = PARSE_ARGS(["--help"])
                            ASSERT_EQ $a.flags.h true
                            LET $b: PARSED = PARSE_ARGS(["--h"])
                            ASSERT_EQ $b.flags.h true
                        "#},
                    },
                    crate::Example {
                        name: "alias duplicate fails",
                        fence_meta: Some("expect_error:\"duplicate flag\""),
                        code: indoc::indoc! {r#"
                            IMPORT [STD]
                            # Canonical and alias together fail naming both.
                            TYPE FLAGS = MAP<h: BOOL ALIAS help>
                            TYPE POSITIONS = LIST<STRING>
                            TYPE PARSED = MAP<flags: FLAGS, positionals?: POSITIONS>
                            LET $p: PARSED = PARSE_ARGS(["--h", "--help"])
                        "#},
                    },
                    crate::Example {
                        name: "alias missing names both",
                        fence_meta: Some("expect_error:\"--h/--help\""),
                        code: indoc::indoc! {r#"
                            IMPORT [STD]
                            # Missing required flags name both spellings.
                            TYPE FLAGS = MAP<h: BOOL ALIAS help>
                            TYPE POSITIONS = LIST<STRING>
                            TYPE PARSED = MAP<flags: FLAGS, positionals?: POSITIONS>
                            LET $p: PARSED = PARSE_ARGS([])
                        "#},
                    },
                ],
            },
            func,
        }
    }
}

/// CLI target types for `PARSE_ARGS` schemas: the four scalar words
/// raw flags can coerce into. No new types without extending the
/// coercion below together with the schema resolution below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliType {
    String,
    Bool,
    Int,
    Float,
}

/// Coerce one raw flag value to its schema target. Raw values are only
/// ever `BOOL true` (bare) or `STRING` (equals form); anything else is
/// a caller bug. Bare flags for non-`BOOL` targets fail naming the
/// flag instead of smuggling `true` into the slot.
fn coerce_cli_flag(target: CliType, flag: &str, raw: Value) -> DiagnosticResult<Value> {
    match target {
        CliType::Bool => {
            if let Some(b) = raw.as_bool() {
                return Ok(Value::bool(b));
            }
            if let Some(s) = raw.as_str() {
                match oxdock_types::parse_bool_str(s) {
                    Some(b) => return Ok(Value::bool(b)),
                    None => {
                        return Err(std_diag::std_parse_args_bool_flag(flag, s));
                    }
                }
            }
            Err(std_diag::std_parse_args_bool_type(flag, raw.type_name()))
        }
        CliType::String => {
            if let Some(s) = raw.as_str() {
                return Ok(Value::string(s.to_string()));
            }
            Err(std_diag::std_parse_args_needs_value(flag))
        }
        CliType::Int => {
            if raw.as_bool().is_some() {
                return Err(std_diag::std_parse_args_needs_value(flag));
            }
            super::args::int_from_value(raw).map_err(|_| std_diag::std_parse_args_expects_int(flag))
        }
        CliType::Float => {
            if raw.as_bool().is_some() {
                return Err(std_diag::std_parse_args_needs_value(flag));
            }
            super::args::float_from_value(raw)
                .map_err(|_| std_diag::std_parse_args_expects_float(flag))
        }
    }
}

/// One CLI flag spec: target type, required bit, filled default, and
/// optional alternate spelling. Single owner so the tokenizer,
/// coercion, and both entry points share one signature.
#[derive(Debug, Clone)]
struct CliSpec {
    target: CliType,
    required: bool,
    default: Option<Value>,
    alias: Option<String>,
}

/// Canonical specs keyed by canonical flag name.
type CliSpecs = BTreeMap<String, CliSpec>;

/// Checked `LIST<STRING>` extraction for the CLI trio. Single owner
/// so all three functions admit exactly the same argv shape.
fn string_list_arg(val: &Value, what: &str) -> DiagnosticResult<Vec<String>> {
    crate::check_value_at(&TypeTag::ListOf(Arc::new(TypeTag::String)), val, what)
        .map_err(|err| std_diag::std_parse_args_arg_shape(&err))?;
    Ok(val
        .as_list()
        .expect("check_value_at enforces LIST")
        .iter()
        .map(|v| {
            v.as_str()
                .expect("check_value_at enforces STRING")
                .to_string()
        })
        .collect())
}

/// Shared argv tokenizer. Single owner so flags versus positionals
/// split identically for all three entry points. Raw values are only
/// `BOOL true` (bare) or `STRING` (equals form).
fn tokenize_raw_args(args: Vec<String>) -> DiagnosticResult<(BTreeMap<String, Value>, Vec<Value>)> {
    use lexopt::Arg::{Long, Short, Value as ArgValue};
    let mut parser = lexopt::Parser::from_args(args);
    let mut flags: BTreeMap<String, Value> = BTreeMap::new();
    let mut positionals: Vec<Value> = Vec::new();
    let utf8 = |value: std::ffi::OsString| -> DiagnosticResult<String> {
        value
            .into_string()
            .map_err(|_| std_diag::std_parse_args_not_utf8())
    };
    loop {
        match parser.next() {
            Ok(None) => break,
            Ok(Some(Long(name))) => {
                let key = name.to_owned();
                if let Some(raw) = parser.optional_value() {
                    flags.insert(key, Value::string(utf8(raw)?));
                } else {
                    flags.insert(key, Value::bool(true));
                }
            }
            Ok(Some(Short(ch))) => {
                flags.insert(ch.to_string(), Value::bool(true));
            }
            Ok(Some(ArgValue(raw))) => {
                positionals.push(Value::string(utf8(raw)?));
            }
            Err(lexopt::Error::UnexpectedValue { option, value }) => {
                let key = option
                    .strip_prefix("--")
                    .or_else(|| option.strip_prefix('-'))
                    .unwrap_or(option.as_str());
                flags.insert(key.to_string(), Value::string(utf8(value)?));
            }
            Err(err) => return Err(std_diag::std_parse_args_lex_error(&err)),
        }
    }
    Ok((flags, positionals))
}

/// Shared flag coercion. Single owner so `PARSE_ARGS` and
/// `PARSE_FLAGS` fill, require, and reject identically: present flags
/// (canonical or alias) coerce, missing defaulted flags fill, missing
/// required flags fail, missing optionals stay absent, unknown flags
/// fail. One canonical key lands in the parsed map; alias spellings
/// ride the command line only. Missing and duplicate errors name both
/// spellings when an alias exists.
fn coerce_flags(
    specs: &CliSpecs,
    raw: &BTreeMap<String, Value>,
) -> DiagnosticResult<BTreeMap<String, Value>> {
    // Alias reverse map: alias spelling to canonical key. Validated
    // unique at type resolution, so a duplicate insert is unreachable.
    let mut alias_to_canonical: BTreeMap<&str, &str> = BTreeMap::new();
    for (canonical, spec) in specs.iter() {
        if let Some(alias) = spec.alias.as_ref() {
            alias_to_canonical.insert(alias.as_str(), canonical.as_str());
        }
    }
    let mut coerced: BTreeMap<String, Value> = BTreeMap::new();
    for (flag, spec) in specs.iter() {
        if flag.is_empty() {
            return Err(std_diag::std_parse_args_schema_flag_empty());
        }
        let canonical_raw = raw.get(flag);
        let alias_raw = spec.alias.as_ref().and_then(|alias| raw.get(alias));
        if canonical_raw.is_some() && alias_raw.is_some() {
            return Err(std_diag::std_parse_args_duplicate_flag(
                flag,
                spec.alias.as_deref(),
            ));
        }
        if let Some(raw_val) = canonical_raw.or(alias_raw) {
            coerced.insert(
                flag.clone(),
                coerce_cli_flag(spec.target, flag, raw_val.clone())?,
            );
        } else if let Some(d) = spec.default.as_ref() {
            coerced.insert(flag.clone(), d.clone());
        } else if spec.required {
            return Err(std_diag::std_parse_args_missing_flag(
                flag,
                spec.alias.as_deref(),
            ));
        }
    }
    for flag in raw.keys() {
        if !specs.contains_key(flag) && !alias_to_canonical.contains_key(flag.as_str()) {
            return Err(std_diag::std_parse_args_unknown_flag(flag));
        }
    }
    Ok(coerced)
}

/// Resolve the fixed `TYPE FLAGS` schema into coercion specs: one entry
/// per record field, targets from scalar field types, required unless
/// optional or defaulted, defaults filled from the shape, aliases
/// carried for command-line acceptance. Single owner so both pair and
/// flags only entry points admit exactly the same set. Non-record
/// types and non-scalar fields fail naming the flag.
fn resolve_flags_specs<P: ProcessManager>(cx: &mut StepCtx<P>) -> DiagnosticResult<CliSpecs> {
    let name = "FLAGS";
    let unit = super::import::active_unit_key(cx.state);
    let tag = cx
        .state
        .resolve_tag_for_unit(&unit, name)
        .map_err(|err| std_diag::std_parse_args_schema_type(name, &err))?;
    let TypeTag::Record(fields, allow_extra) = tag else {
        return Err(std_diag::std_parse_args_schema_shape(name));
    };
    // An open FLAGS schema would promise tolerance for undeclared
    // flags this consumer cannot honor: fail closed naming the shape.
    if allow_extra {
        return Err(std_diag::std_parse_args_schema_shape(name));
    }
    let mut specs = BTreeMap::new();
    for field in fields.iter() {
        let target = match field.ty {
            TypeTag::String => CliType::String,
            TypeTag::Bool => CliType::Bool,
            TypeTag::Int => CliType::Int,
            TypeTag::Float => CliType::Float,
            _ => {
                return Err(std_diag::std_parse_args_schema_field_type(
                    &field.name,
                    field.ty.name(),
                ));
            }
        };
        specs.insert(
            field.name.clone(),
            CliSpec {
                target,
                required: !field.optional && field.default.is_none(),
                default: field.default.clone(),
                alias: field.alias.clone(),
            },
        );
    }
    Ok(specs)
}

/// Parse flags only against `TYPE FLAGS`.
///
/// Returns the flags `MAP` directly: no pair wrapper. Positional
/// arguments fail instead of dropping silently, so a space-separated
/// value (`--model gpt-4`) names the mistake instead of binding
/// `--model` to `true` and losing `gpt-4`.
/// Same tokenizer, coercion, defaults, and errors as `PARSE_ARGS`.
pub struct ParseFlags;

impl<P: ProcessManager> OxDockFn<P> for ParseFlags {
    fn registration() -> HostRegistration<P> {
        let func: NativeFn<P> = Arc::new(|cx: &mut StepCtx<P>, values: Vec<Value>| {
            if values.len() != 1 {
                return Err(std_diag::std_parse_flags_arity(values.len()));
            }
            let mut iter = values.into_iter();
            let args_val = iter.next().expect("arity checked above");
            let args = string_list_arg(&args_val, "{FUNC_PARSE_FLAGS}() argument `$args`")?;
            let specs = resolve_flags_specs(cx)?;
            let (raw, positionals) = tokenize_raw_args(args)?;
            if !positionals.is_empty() {
                return Err(std_diag::std_parse_flags_positional(
                    &positionals
                        .iter()
                        .map(|pos| pos.to_string())
                        .collect::<Vec<_>>(),
                ));
            }
            Ok(Value::map(coerce_flags(&specs, &raw)?))
        });
        HostRegistration::Stateful {
            name: FUNC_PARSE_FLAGS.to_string(),
            meta: FuncMeta {
                name: FUNC_PARSE_FLAGS.to_string(),
                module: String::new(),
                kind: FuncKind::HostPure,
                params: Some(vec![FuncParam {
                    name: "args".to_string(),
                    param_type: Some(TypeTag::ListOf(Arc::new(TypeTag::String))),
                    allowed: None,
                    docs: "Argv tail to parse, usually from `STD::ARGV()`.",
                    options: None,
                    optional: false,
                }]),
                returns: Some(TypeTag::Map),
                rpn: true,
                summary: "Parse flags against TYPE FLAGS.",
                docs: "Consumes a `LIST<STRING>` and coerces flags through `TYPE FLAGS`. Returns the flags `MAP` directly; positional arguments fail.",
                examples: &[crate::Example {
                    name: "flags only",
                    fence_meta: None,
                    code: indoc::indoc! {r#"
                        IMPORT [STD]
                        # Flags only returns the flags MAP directly.
                        TYPE FLAGS = MAP<model: STRING, retries: INT = 2>
                        LET $flags: FLAGS = PARSE_FLAGS(["--model=x"])
                        ASSERT_EQ $flags.model "x"
                        ASSERT_EQ $flags.retries 2
                    "#},
                }],
            },
            func,
        }
    }
}

/// Parse positionals only: no schema, no `TYPE FLAGS` needed.
///
/// Returns trailing values and entries after the first double dash in
/// argv order. Tokenizer matches `PARSE_ARGS` exactly.
pub struct ParsePositionals;

impl<P: ProcessManager> OxDockFn<P> for ParsePositionals {
    fn registration() -> HostRegistration<P> {
        let func: NativeFn<P> = Arc::new(|_: &mut StepCtx<P>, values: Vec<Value>| {
            if values.len() != 1 {
                return Err(std_diag::std_parse_positionals_arity(values.len()));
            }
            let mut iter = values.into_iter();
            let args_val = iter.next().expect("arity checked above");
            let args = string_list_arg(
                &args_val,
                &format!("{FUNC_PARSE_POSITIONALS}() argument `$args`"),
            )?;
            let (_raw, positionals) = tokenize_raw_args(args)?;
            Ok(Value::list(positionals))
        });
        HostRegistration::Stateful {
            name: FUNC_PARSE_POSITIONALS.to_string(),
            meta: FuncMeta {
                name: FUNC_PARSE_POSITIONALS.to_string(),
                module: String::new(),
                kind: FuncKind::HostPure,
                params: Some(vec![FuncParam {
                    name: "args".to_string(),
                    param_type: Some(TypeTag::ListOf(Arc::new(TypeTag::String))),
                    allowed: None,
                    docs: "Argv tail to parse, usually from `STD::ARGV()`.",
                    options: None,
                    optional: false,
                }]),
                returns: Some(TypeTag::ListOf(Arc::new(TypeTag::String))),
                rpn: true,
                summary: "Parse positionals in argv order.",
                docs: "Consumes a `LIST<STRING>` and returns positionals in argv order with no schema.",
                examples: &[crate::Example {
                    name: "positionals only",
                    fence_meta: None,
                    code: indoc::indoc! {r#"
                        IMPORT [STD]
                        # No schema needed: positionals are always strings in order.
                        TYPE POSITIONS = LIST<STRING>
                        LET $pos: POSITIONS = PARSE_POSITIONALS(["serve", "--", "--not-a-flag"])
                        ASSERT_EQ $pos.0 "serve"
                        ASSERT_EQ $pos.1 "--not-a-flag"
                    "#},
                }],
            },
            func,
        }
    }
}

/// Single owners for the `FUNC_DESCRIBE` result-bundle keys: the field
/// tables below and the minting loop further down read every key
/// from here, never as inline literals, so the declared shape and
/// the built maps cannot drift apart. Param-entry and option-entry
/// keys stay separate constants even where the strings agree
/// (`name`): the two shapes may diverge independently.
const FUNC_DESCRIBE_RESULT_NAME_KEY: &str = "name";
const FUNC_DESCRIBE_RESULT_MODULE_KEY: &str = "module";
const FUNC_DESCRIBE_RESULT_KIND_KEY: &str = "kind";
const FUNC_DESCRIBE_RESULT_PARAMS_KEY: &str = "params";
const FUNC_DESCRIBE_RESULT_RETURNS_KEY: &str = "returns";
const FUNC_DESCRIBE_RESULT_RPN_KEY: &str = "rpn";
const FUNC_DESCRIBE_RESULT_SUMMARY_KEY: &str = "summary";
const FUNC_DESCRIBE_PARAM_NAME_KEY: &str = "name";
const FUNC_DESCRIBE_PARAM_PARAM_TYPE_KEY: &str = "param_type";
const FUNC_DESCRIBE_PARAM_ALLOWED_KEY: &str = "allowed";
const FUNC_DESCRIBE_PARAM_DOCS_KEY: &str = "docs";
const FUNC_DESCRIBE_PARAM_OPTIONAL_KEY: &str = "optional";
const FUNC_DESCRIBE_PARAM_OPTIONS_KEY: &str = "options";
const FUNC_DESCRIBE_OPTION_NAME_KEY: &str = "name";
const FUNC_DESCRIBE_OPTION_VALUE_TYPE_KEY: &str = "value_type";
const FUNC_DESCRIBE_OPTION_REQUIRED_KEY: &str = "required";
const FUNC_DESCRIBE_OPTION_DEFAULT_KEY: &str = "default";

/// Field table for one `FUNC_DESCRIBE` option entry. Shared by the
/// declared return tag and the generated reference docs, so the
/// shape scripts bind against is the shape the builtin builds.
fn func_describe_param_option_fields() -> Arc<[Field]> {
    Arc::from(vec![
        Field {
            name: FUNC_DESCRIBE_OPTION_NAME_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Option key name.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_OPTION_VALUE_TYPE_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Option value shape.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_OPTION_REQUIRED_KEY.to_string(),
            ty: TypeTag::Bool,
            docs: "True when the option must be supplied.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_OPTION_DEFAULT_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Default spelling, empty when none.",
            optional: false,
            default: None,
            alias: None,
        },
    ])
}

/// Field table for one `FUNC_DESCRIBE` param entry. Beside
/// [`func_describe_param_option_fields`]: one source for the param
/// shape the host mints, so introspection, enforcement, and
/// documentation cannot drift apart.
fn func_describe_param_fields() -> Arc<[Field]> {
    Arc::from(vec![
        Field {
            name: FUNC_DESCRIBE_PARAM_NAME_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Parameter name.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_PARAM_PARAM_TYPE_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Declared parameter shape.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_PARAM_ALLOWED_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Admitted literal values, comma-joined.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_PARAM_DOCS_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Parameter documentation text.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_PARAM_OPTIONAL_KEY.to_string(),
            ty: TypeTag::Bool,
            docs: "True when the parameter may be omitted.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_PARAM_OPTIONS_KEY.to_string(),
            ty: TypeTag::union(vec![
                TypeTag::ListOf(std::sync::Arc::new(TypeTag::Record(
                    func_describe_param_option_fields(),
                    false,
                ))),
                TypeTag::String,
            ]),
            docs: "Option entries, or empty text when none apply.",
            optional: false,
            default: None,
            alias: None,
        },
    ])
}

/// Field table for the `FUNC_DESCRIBE` result bundle. Shared by the
/// declared return tag, the `FUNC_DESCRIBE_INFO` schema, and the
/// generated reference docs: one source for the shape the host
/// mints, so introspection, enforcement, and documentation cannot
/// drift apart.
fn func_describe_result_fields() -> Arc<[Field]> {
    Arc::from(vec![
        Field {
            name: FUNC_DESCRIBE_RESULT_NAME_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Qualified function name.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_RESULT_MODULE_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Owning module.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_RESULT_KIND_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Origin label (`host` or `script`).",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_RESULT_PARAMS_KEY.to_string(),
            ty: TypeTag::ListOf(std::sync::Arc::new(TypeTag::Record(
                func_describe_param_fields(),
                false,
            ))),
            docs: "Parameter entries (empty for parameterless functions).",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_RESULT_RETURNS_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Structural return shape (empty when untagged).",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_RESULT_RPN_KEY.to_string(),
            ty: TypeTag::Bool,
            docs: "True when callable in RPN position.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: FUNC_DESCRIBE_RESULT_SUMMARY_KEY.to_string(),
            ty: TypeTag::String,
            docs: "One-line description.",
            optional: false,
            default: None,
            alias: None,
        },
    ])
}

/// Describe one function by qualified name.
///
/// Returns a `MAP` with name, module, kind, params, returns, rpn, and
/// summary. `params` is always a `LIST` (empty for parameterless
/// functions) of entries carrying name, param_type, allowed, docs,
/// options, and optional flags, so the shape holds for every entry. Bare names
/// fail closed: `FUNC_DESCRIBE` requires the qualified form (except
/// `INSPECT`, which is syntax rather than a registry entry). Errors
/// on unknown function.
#[oxdock_func(
    returns = TypeTag::Record(func_describe_result_fields(), false),
    summary = "Describe one function by qualified name."
)]
#[example(
    name = "describe",
    code = r###"
    IMPORT [STD]
    LET $info: FUNC_DESCRIBE_INFO = FUNC_DESCRIBE("STD::INT")
    ASSERT_EQ $info.name "STD::INT"
    ASSERT_EQ $info.returns "INT"
    "###
)]
fn func_describe<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Qualified function name (`MODULE::NAME`).
    name: String,
) -> DiagnosticResult<Value> {
    if split_qualified(&name).is_none() && name != KEYWORD_INSPECT {
        return Err(std_diag::func_describe_unqualified(&name));
    }
    cx.state
        .describe_function(&name)
        .ok_or_else(|| std_diag::func_unknown(&name))
}

/// List all known type names.
///
/// Sorted `LIST` of startup plus host-registered type descriptors. Reads the
/// run's name directory, so it runs on the AST path like the other
/// introspection functions.
#[oxdock_func(returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "list",
    code = r###"
    IMPORT [STD]
    LET $names: LIST<STRING> = TYPES()
    ASSERT_CONTAINS $names "STRING"
    "###
)]
fn types<P: ProcessManager>(cx: &mut StepCtx<P>) -> DiagnosticResult<Value> {
    // Scoped to the calling unit: startup plus unambiguous bare host
    // names plus local aliases plus currently visible bare harvests.
    // Ambiguous cross-module names are suppressed (bare use would
    // fail), and `ALIAS::TYPE` keys never list. Host names resolve
    // through the unit's executed `ImportSiteSet` over its
    // `SitedDirective`s; listed names resolve by construction.
    use oxdock_parser::startup_descriptors;
    let unit = super::import::active_unit_key(cx.state);
    let mut names: Vec<String> = startup_descriptors()
        .into_iter()
        .map(|(name, _)| name.to_string())
        .collect();
    if let Some(directives) = cx.state.closure.directives.get(&unit) {
        let executed = super::import::executed_import_sites_for_unit(cx.state, &unit);
        for name in super::type_binder::visible_host_types_through_sites(
            directives,
            &executed,
            &cx.state.type_env,
        ) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    // Unit-local aliases: only those whose declaring scope is live
    // (unit-top aliases declare the permanently live unit root and
    // list exactly as before; block-local aliases list while their
    // block executes). Projected from the retained bound vectors
    // through the execution `ScopeSet`, never the runtime tables;
    // the root seeds at closure install, so the set is live here.
    let empty_scopes = super::type_binder::ScopeSet::new();
    let live = cx.state.active_scopes.get(&unit).unwrap_or(&empty_scopes);
    for name in cx.state.closure.live_type_alias_names(&unit, live) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let mut harvested: Vec<String> = super::import::harvest_visible_for_unit(cx.state, &unit)
        .into_iter()
        .collect();
    harvested.sort();
    for name in harvested {
        if name.contains("::") || names.contains(&name) {
            continue;
        }
        // Visible harvests list only when they resolve (unit-top or
        // live scope) and are not live unit-local aliases (already
        // listed above); hidden caller frames never leak via TYPES().
        if cx.state.resolve_tag_for_unit(&unit, &name).is_ok()
            && !cx.state.is_live_local_alias(&unit, &name)
        {
            names.push(name);
        }
    }
    Ok(Value::list(names.into_iter().map(Value::string).collect()))
}

/// Single owner for `TYPE_DESCRIBE` result keys: canonical map keys
/// live here, never as inline literals at use sites.
const TYPE_DESCRIBE_NAME_KEY: &str = "name";
const TYPE_DESCRIBE_SUMMARY_KEY: &str = "summary";
const TYPE_DESCRIBE_DOCS_KEY: &str = "docs";

/// Single owner for `TYPE_DESCRIBE` result maps: the `name`,
/// `summary`, `docs` keys live here, never restated per branch.
/// Named fields enforce ordering: three bare `String` params would
/// let a caller swap `summary` and `docs` without a type error.
struct TypeDescribeParts {
    name: String,
    summary: String,
    docs: String,
}

fn type_describe_map(parts: TypeDescribeParts) -> Value {
    let mut map = BTreeMap::new();
    map.insert(
        TYPE_DESCRIBE_NAME_KEY.to_string(),
        Value::string(parts.name),
    );
    map.insert(
        TYPE_DESCRIBE_SUMMARY_KEY.to_string(),
        Value::string(parts.summary),
    );
    map.insert(
        TYPE_DESCRIBE_DOCS_KEY.to_string(),
        Value::string(parts.docs),
    );
    Value::map(map)
}

/// Single owner for record-schema summaries: `record schema <shape>`.
fn record_schema_summary(tag: &TypeTag) -> String {
    format!("record schema {}", render_structural(tag))
}

/// Single owner for script-alias summaries and docs.
fn script_alias_summary(target: &str) -> String {
    format!("Script type alias for {target}.")
}

/// Single owner for script-alias docs text.
fn script_alias_docs(name: &str, target: &str) -> String {
    format!(
        "Declared with {KEYWORD_TYPE} {name} = {target}. The alias expands structurally at every declaration."
    )
}

/// Field table for the `TYPE_DESCRIBE` result record. Shared by
/// the declared return tag, the `TYPE_DESCRIBE_INFO` schema, and
/// the generated reference docs: one source for the shape the host
/// mints, so introspection, enforcement, and documentation cannot
/// drift apart.
fn type_describe_result_fields() -> Arc<[Field]> {
    Arc::from(vec![
        Field {
            name: TYPE_DESCRIBE_NAME_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Queried type name.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: TYPE_DESCRIBE_SUMMARY_KEY.to_string(),
            ty: TypeTag::String,
            docs: "One-line description.",
            optional: false,
            default: None,
            alias: None,
        },
        Field {
            name: TYPE_DESCRIBE_DOCS_KEY.to_string(),
            ty: TypeTag::String,
            docs: "Full documentation text.",
            optional: false,
            default: None,
            alias: None,
        },
    ])
}

/// Describe one type by name.
///
/// Returns a `MAP` with name, summary, and docs. Errors on unknown type.
/// Reads the run's name directory, so it runs on the AST path.
///
#[oxdock_func(returns = TypeTag::Record(type_describe_result_fields(), false))]
#[example(
    name = "describe",
    code = r###"
    IMPORT [STD]
    LET $info: TYPE_DESCRIBE_INFO = TYPE_DESCRIBE("STRING")
    ASSERT_EQ $info.name "STRING"
    "###
)]
fn type_describe<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Type name to describe.
    name: String,
) -> DiagnosticResult<Value> {
    // Descriptor reads gate through the calling unit's imports, so
    // unimported host modules stay invisible here. Resolved customs
    // describe from their own descriptor, so bare `TAG` after
    // `IMPORT [TEST]` works with no `TEST::` prefix; builtins fall
    // back to the gated startup entries. Aliases are checked after
    // (they introspect under their own name). `SCRIPT::BASE`
    // normalizes to the unit-local alias: script types never need a
    // qualifier to resolve.
    let unit = super::import::active_unit_key(cx.state);
    let trimmed = name.trim().to_string();
    let name = match split_qualified(trimmed.as_str()) {
        Some((alias, base))
            if alias == SCRIPT_MODULE_NAME
                && is_schema_identifier(trimmed.as_str())
                && cx.state.is_live_local_alias(&unit, base) =>
        {
            base.to_string()
        }
        _ => trimmed,
    };
    // Cut 5 seam: the spelling preamble (canonicalize, parse,
    // resolve-target render, executed-site gate, resolve) runs in
    // the binder-owned `describe_type_in_unit`, so dispatch never
    // names a spelling type.
    let tag = cx.state.describe_type_in_unit(&unit, &name)?;
    if let Some(tag) = tag {
        // Record schemas have no static descriptor: describe from the
        // resolved shape so every name TYPES() lists also describes.
        // Only identifier spellings (`NAME` or `ALIAS::NAME`) qualify:
        // inline structural spellings (`MAP<x: INT>`) never describe
        // as schemas. Script aliases resolving to a record or custom
        // shape still introspect as aliases (canonical target
        // spelling), so skip both descriptor branches when the name is
        // a script alias and let the alias path below own it.
        // Bare-harvested host `RecordSchema`s
        // (`IMPORT [TYPE EMP FROM "TEST"]` storing `TEST::EMP`) report
        // `record schema` exactly like `IMPORT [TEST]` does: only a
        // local alias or a file-harvest target counts as an alias.
        // Display uses the bare schema name, so a qualified
        // `TEST::EMP` reports `EMP`.
        let is_script_alias = is_schema_identifier(&name)
            && (cx.state.is_live_local_alias(&unit, &name)
                || (cx.state.alias_target_for_unit(&unit, &name).is_some()
                    && !cx.state.is_host_harvest_for_unit(&unit, &name)));
        if let TypeTag::Record(..) = &tag
            && is_schema_identifier(&name)
            && !is_script_alias
        {
            let bare = name.rsplit("::").next().unwrap_or(&name).to_string();
            return Ok(type_describe_map(TypeDescribeParts {
                name: bare,
                summary: record_schema_summary(&tag),
                docs: String::new(),
            }));
        }
        // Script aliases to custom host types (`TYPE MY_TAG =
        // `TEST::TAG`) introspect under the alias name; the host
        // descriptor branch must not hijack them.
        if !is_script_alias {
            let descriptor = match tag {
                TypeTag::Custom(descriptor) => Some(descriptor),
                _ => cx.state.describe_type(&name),
            };
            if let Some(descriptor) = descriptor {
                return Ok(type_describe_map(TypeDescribeParts {
                    name: descriptor.name.to_string(),
                    summary: descriptor.summary.to_string(),
                    docs: descriptor.docs.to_string(),
                }));
            }
        }
        // Compound spellings describe structurally once the site
        // gate allows them: the resolved tag renders canonically.
        if !is_schema_identifier(&name) {
            return Ok(type_describe_map(TypeDescribeParts {
                name: name.clone(),
                summary: render_structural(&tag),
                docs: String::new(),
            }));
        }
    }
    // Script aliases have no descriptor but introspect the same way:
    // the entry names the alias and its canonical target spelling.
    // Unit-scoped: private aliases from other files stay invisible.
    // Single owner (`ExecState::alias_target_for_unit`): bare
    // unit-local aliases resolve from the retained bound vectors
    // gated by the live set (so describing and `TYPES()` agree),
    // qualified `ALIAS::TYPE` spellings through executed import
    // sites to the defining file's retained table, and anything else
    // falls through to the harvested spellings exactly like an
    // unlisted name. The retained canonical spelling keeps the
    // summary text byte-identical: rendering from the tag would
    // corrupt chained and custom spellings (see the `MY_TAG` pin).
    let unit = super::import::active_unit_key(cx.state);
    if let Some(target) = cx.state.alias_target_for_unit(&unit, &name) {
        return Ok(type_describe_map(TypeDescribeParts {
            name: name.clone(),
            summary: script_alias_summary(&target),
            docs: script_alias_docs(&name, &target),
        }));
    }
    Err(std_diag::std_unknown_type(&name))
}

/// Path of the running interpreter binary.
///
/// Returns the executing binary as a `STRING`, so one script can
/// reinvoke the interpreter on another script without bridging an env
/// var. The child re-parses from bytes in a separate process: no
/// bindings cross back (only stdout and files), and each run pays
/// a spawn. Prefer modules for reuse (statically gated, in-process);
/// reach for reinvocation when the child must run isolated, or under
/// a different binary than the parent.
///
/// Unsupported under Miri isolation: the lookup itself fails there
/// instead of returning a path.
///
#[oxdock_func(returns = TypeTag::String)]
#[example(
    name = "self",
    code = r###"
    # The running interpreter resolves to a non-empty path.
    IMPORT [STD]
    LET $exe: STRING = INTERPRETER()
    LET $nonempty: BOOL = $exe != ""
    ASSERT_EQ $nonempty true
    "###
)]
#[example(
    name = "dynamic assembly",
    code = r###"
    # Assemble the child script dynamically: the parent interpolates
    # its own bindings into the pipe, then runs the interpreter on it.
    # Unescaped {{ }} bakes in at render time; \{{ }} stays literal
    # so the child expands it with its own bindings.
    # The pipe delivers EOF when the producer step ends, so the child
    # reads exactly one script.
    IMPORT [STD]
    LET $exe: STRING = INTERPRETER()
    LET $who: STRING = "Ada"
    LET $child: PIPE
    WITH_IO [stdout=$child] ECHO """
        ECHO "hello {{ $who }}!"
        LET $who: STRING = "Grace"
        ECHO "child sees \{{ $who }}!"
        """
    LET $out: STRING = WITH_IO [stdin=$child] RUN [$exe]
    ASSERT_CONTAINS $out "hello Ada!"
    ASSERT_CONTAINS $out "child sees Grace!"
    "###
)]
fn interpreter<P: ProcessManager>(cx: &mut StepCtx<P>) -> DiagnosticResult<Value> {
    if let Some(staged) = cx.state.io.interpreter_override() {
        return Ok(Value::string(staged));
    }
    Ok(Value::string(oxdock_process::interpreter_exe()?))
}

/// Report whether the current context is the entry script.
///
/// True at entry top level and inside entry-owned functions; false
/// inside module-owned functions and module init bodies. Lets a
/// library file double as a runnable demo: guard the demo with
/// `IF IS_MAIN()` so importing it stays side-effect free.
///
#[oxdock_func(returns = TypeTag::Bool)]
#[example(
    name = "main",
    code = r###"
    # Entry top level runs as main.
    IMPORT [STD]
    LET $m: BOOL = IS_MAIN()
    ASSERT_EQ $m true
    "###
)]
#[example(
    name = "library doubles as demo",
    fence_meta = "roots:unified",
    code = r###"
    # A library doubles as a runnable demo: guard the demo with
    # IF IS_MAIN() so importing it stays side effect free. The
    # parent writes both files, then runs each in a fresh
    # interpreter: direct execution prints the demo, importing
    # it does not. Unified roots: the child inherits one
    # workspace, so parent and child see the same files. The
    # exact stdout match proves the demo line stays out of the
    # importing run.
    IMPORT [STD]

    # The library under test: demo guarded by IS_MAIN.
    WRITE lib.oxfile """
        IMPORT [STD]
        FUNC GREET($x: STRING): STRING { RETURN "hi \{{ $x }}" }
        EXPORT GREET
        IF IS_MAIN() {
            ECHO "demo: hi Ada"
        }
        """

    # The importer: calls the library, prints only its own line.
    WRITE main.oxfile """
        IMPORT ["lib.oxfile" AS LIB]
        LET $g: STRING = LIB::GREET("Bo")
        ECHO "imported: \{{ $g }}"
        """

    # Direct run executes the demo.
    LET $exe: STRING = INTERPRETER()
    LET $direct: STRING = RUN [$exe, "lib.oxfile"]
    ASSERT_CONTAINS $direct "demo: hi Ada"

    # Importing run stays silent apart from its own line.
    LET $via: STRING = RUN [$exe, "main.oxfile"]
    ASSERT_EQ $via "imported: hi Bo\n"
    "###
)]
fn is_main<P: ProcessManager>(cx: &mut StepCtx<P>) -> DiagnosticResult<Value> {
    let main = match cx.state.module_stack.last() {
        None | Some(None) => true,
        Some(Some(_)) => false,
    };
    Ok(Value::bool(main))
}

/// Stream queried by `IS_TERMINAL`, shared with scripts as the
/// `STD::STREAM_NAME` literal-union type.
#[oxdock_enum]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamName {
    Stdin,
    Stdout,
    Stderr,
}

/// Report whether a standard stream is a terminal.
///
/// `IS_TERMINAL("stdin")`, `IS_TERMINAL("stdout")`, or `IS_TERMINAL("stderr")`
/// answers for the step's stream as currently bound, so scripts can adapt
/// prompts, colors, and progress output. Anything diverted from the
/// terminal reports false without touching host handles: `WITH_IO` pipe
/// bindings (script backends and OS pairs), `LET`-capture sinks, staged
/// runner sinks, and any materialized stdin stream (only a directly
/// inherited fd falls back to the process check). A transparent root tee
/// still answers the session question via the process check. The name
/// matches exactly (no case folding): anything else bails. The argument
/// is typed by the exported `STD::STREAM_NAME` closed set
/// (`"stdin" | "stdout" | "stderr"`), so scripts bind it as
/// `LET $s: STREAM_NAME = "stdout"` and pass `$s` typed. AST-only:
/// reads the step context like the other introspection functions.
///
#[oxdock_func(returns = TypeTag::Bool)]
#[example(
    name = "null stdin",
    code = r###"
    # A null stdin is never a terminal, in every harness.
    IMPORT [STD]
    LET $term: BOOL = IS_TERMINAL("stdin")
    ASSERT_EQ $term false
    "###
)]
fn is_terminal<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Stream name (`STD::STREAM_NAME`, exact match).
    #[literal_enum]
    stream_name: StreamName,
) -> DiagnosticResult<Value> {
    use std::io::IsTerminal;
    let terminal = match stream_name {
        StreamName::Stdin => {
            // A script-pipe backend is definitive; Null is /dev/null.
            // Only a directly inherited fd answers the process check: a
            // materialized Stream is always a binding (staged input,
            // WITH_IO pipe, or OS half), never the raw fd.
            if cx.stdin_pipe.is_some() {
                false
            } else {
                match &cx.stdin {
                    CommandStdin::Null => false,
                    #[cfg(not(miri))]
                    CommandStdin::OsPipe(_) => false,
                    CommandStdin::Stream(_) => false,
                    CommandStdin::Inherit => std::io::stdin().is_terminal(),
                }
            }
        }
        StreamName::Stdout => {
            if cx.out_pipe.is_some() {
                // WITH_IO script-pipe binding: never a terminal.
                false
            } else if cx.state.io.stdout().is_some() {
                // Staged runner sink: the root tee diverts bytes to the
                // sink only, never to real stdout.
                false
            } else {
                match &cx.out {
                    // Unbound: inherited straight through.
                    None => std::io::stdout().is_terminal(),
                    // OS kernel pipe: never a terminal.
                    #[cfg(not(miri))]
                    Some(StreamHandle::Os(_)) => false,
                    // Root tee (transparent: forwards to real stdout when
                    // unstaged, so terminal-ness survives) versus a genuine
                    // diversion. WITH_IO bindings never reach here (script
                    // pipes trip out_pipe, OS pipes trip Os, staged sinks
                    // trip above). LET-capture cannot reach here either:
                    // assign_capture installs no sink for a bare NAME(...)
                    // call, so a direct query always observes the ambient
                    // routing. The process check answers the session
                    // question.
                    Some(StreamHandle::Stream(_)) => std::io::stdout().is_terminal(),
                }
            }
        }
        StreamName::Stderr => {
            if cx.state.io.stderr().is_some() {
                // Staged runner sink: diverted, never a terminal.
                false
            } else {
                match &cx.err {
                    // Unbound: inherited straight through.
                    None => std::io::stderr().is_terminal(),
                    // OS kernel pipe: never a terminal.
                    #[cfg(not(miri))]
                    Some(StreamHandle::Os(_)) => false,
                    // Root never tees stderr and LET never captures it,
                    // so a bound handle here is always a WITH_IO binding.
                    Some(StreamHandle::Stream(_)) => false,
                }
            }
        }
    };
    Ok(Value::bool(terminal))
}

/// Create a counting semaphore admitting at most `max` concurrent holders.
///
/// Non-positive maxima bail. The word names a shared backend: every clone
/// observes the same count, and admission runs through
/// `SEMAPHORE_TRY_ACQUIRE`, never through the `SEMAPHORE_AVAILABLE`
/// readout.
///
#[oxdock_func(returns = TypeTag::Semaphore)]
#[example(
    name = "mint",
    code = r###"
    # Mint a semaphore admitting at most two holders.
    IMPORT [STD]
    LET $sem: SEMAPHORE = SEMAPHORE_NEW(2)

    # A fresh semaphore reports its full cap as available.
    LET $free: INT = SEMAPHORE_AVAILABLE($sem)
    ASSERT_EQ $free 2
    "###
)]
fn semaphore_new<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Maximum concurrent holders; must be positive.
    max: i64,
) -> DiagnosticResult<Value> {
    let _ = cx;
    if max <= 0 {
        return Err(std_diag::std_semaphore_needs_positive(max));
    }
    Ok(Value::semaphore(max as usize))
}

/// Attempt one non-blocking acquire, always answering a `MAP`.
///
/// `held` is `true` with the permit under the `permit` key, or `false`
/// with no `permit` key: branch on `$m.held` directly. The DSL has no
/// null, so the absent key is the miss shape. Do not read `$m.permit`
/// unless `held`: missing-key access bails strictly.
/// Never waits, so no wait can wedge.
///
#[oxdock_func(returns = TypeTag::Record(std::sync::Arc::from([Field {
    name: "held".to_string(),
    ty: TypeTag::Bool,
    docs: "`true` with the permit under `permit`, `false` with no `permit` key.",
    optional: false,
    default: None,

    alias: None,}, Field {
    name: "permit".to_string(),
    ty: TypeTag::Permit,
    docs: "Permit handle; read only when `held`.",
    optional: true,
    default: None,

    alias: None,}]), false))]
#[example(
    name = "acquire",
    code = r###"
    # First acquire holds with a permit to bind.
    IMPORT [STD]
    LET $sem: SEMAPHORE = SEMAPHORE_NEW(1)
    LET $first: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
    ASSERT_EQ $first.held true
    LET $permit: PERMIT = $first.permit

    # A capped semaphore answers held false with no permit key.
    LET $second: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
    ASSERT_EQ $second.held false
    LET $has_permit: BOOL = HAS_KEY($second, "permit")
    ASSERT_EQ $has_permit false
    "###
)]
fn semaphore_try_acquire<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Semaphore handle from `SEMAPHORE_NEW`.
    sem: Arc<SemaphoreState>,
) -> DiagnosticResult<Value> {
    let _ = cx;
    let mut map = BTreeMap::new();
    if sem.try_acquire() {
        map.insert("held".to_string(), Value::bool(true));
        map.insert("permit".to_string(), Value::permit(&sem));
    } else {
        map.insert("held".to_string(), Value::bool(false));
    }
    Ok(Value::map(map))
}

/// Read free permits under the lock, with no mutation.
///
/// Observability only (audit lines, healthchecks: `active = max - free`).
/// Exact at read time and stale the instant the caller acts on it, so it
/// must never drive admission: that is `SEMAPHORE_TRY_ACQUIRE`'s job.
///
#[oxdock_func(pure, returns = TypeTag::Int)]
#[example(
    name = "readout",
    code = r###"
    # Hold one permit on a cap of two.
    IMPORT [STD]
    LET $sem: SEMAPHORE = SEMAPHORE_NEW(2)
    LET $acq: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
    ASSERT_EQ $acq.held true

    # One held permit leaves exactly one free.
    LET $free: INT = SEMAPHORE_AVAILABLE($sem)
    ASSERT_EQ $free 1
    "###
)]
fn semaphore_available(
    /// Semaphore handle from `SEMAPHORE_NEW`.
    sem: Arc<SemaphoreState>,
) -> DiagnosticResult<Value> {
    Ok(Value::int(sem.available() as i64))
}

/// Trim Unicode whitespace from both ends of text.
///
/// Accepts `STRING` or `PIPE`; the return mirrors the input kind.
/// Pipes stream on a pump thread with O(chunk) memory: leading
/// whitespace falls at the stream head while trailing whitespace
/// holds in the spill substrate until the next segment proves it
/// interior, so unbounded streams never buffer unbounded memory.
///
#[oxdock_func(
    rpn,
    returns = TypeTag::union(vec![TypeTag::String, TypeTag::Pipe]),
    template = text_trim_string
)]
#[example(
    name = "trim",
    code = r###"
    # Leading and trailing whitespace falls away.
    IMPORT [STD]
    LET $clean: STRING = TEXT_TRIM("  hello  ")
    ASSERT_EQ $clean "hello"
    "###
)]
#[example(
    name = "trim pipe mirrors",
    code = r###"
    # Pipe input mints pipe output with the same transform.
    IMPORT [STD]
    LET $cap: PIPE
    WITH_IO [stdout=$cap] {
        ECHO "  hello  "
    }
    LET $out: PIPE = TEXT_TRIM($cap)
    WITH_IO [stdin=$out] READ_LINE $line
    ASSERT_EQ $line "hello"
    "###
)]
#[example(
    name = "trim template",
    code = r###"
    # String inputs run inside placeholders too.
    IMPORT [STD]
    LET $msg: STRING = 'clean:{{ STD::TEXT_TRIM("  hello  ") }}'
    ASSERT_EQ $msg "clean:hello"
    "###
)]
#[example(
    name = "trim file template",
    code = r###"
    # EXPAND templates resolve the same registry.
    IMPORT [STD]
    WRITE "tpl.txt" "clean:\{{ STD::TEXT_TRIM(\"  hello  \") }}"
    LET $out: STRING = EXPAND "tpl.txt"
    ASSERT_EQ $out "clean:hello"
    "###
)]
fn text_trim<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Text to trim.
    #[union(String, Pipe)]
    text: Value,
) -> DiagnosticResult<Value> {
    super::args::mirror_stream(cx, "TEXT_TRIM", &text, super::args::TextPump::Trim)
}

/// Template projection of `TEXT_TRIM`: the same trim for `{{ }}`
/// placeholders, which carry no step IO for pipes.
fn text_trim_string(text: Value) -> DiagnosticResult<Value> {
    super::args::mirror_string("TEXT_TRIM", &text, super::args::TextPump::Trim)
}

/// Strip one leading prefix, returning the input unchanged when absent.
///
/// Accepts `STRING` or `PIPE`; the return mirrors the input kind.
/// Pipes decide on the first `prefix.len()` bytes and stream the rest
/// untouched. Matching is case-sensitive; there is no
/// case-insensitive mode.
/// Used for tag prefix strips such as `v1.2.3` to `1.2.3`.
///
#[oxdock_func(
    rpn,
    returns = TypeTag::union(vec![TypeTag::String, TypeTag::Pipe]),
    template = text_trim_prefix_string
)]
#[example(
    name = "strip prefix",
    code = r###"
    # A present prefix falls away; absence returns the input unchanged.
    IMPORT [STD]
    LET $bare: STRING = TEXT_TRIM_PREFIX("v1.2.3", "v")
    ASSERT_EQ $bare "1.2.3"

    # Missing prefixes pass through untouched.
    LET $same: STRING = TEXT_TRIM_PREFIX("1.2.3", "v")
    ASSERT_EQ $same "1.2.3"
    "###
)]
#[example(
    name = "strip prefix pipe mirrors",
    code = r###"
    # Pipe input mints pipe output with the same strip.
    IMPORT [STD]
    LET $cap: PIPE
    WITH_IO [stdout=$cap] {
        ECHO "v1.2.3"
    }
    LET $trimmed: PIPE = TEXT_TRIM($cap)
    LET $out: PIPE = TEXT_TRIM_PREFIX($trimmed, "v")
    WITH_IO [stdin=$out] READ_LINE $line
    ASSERT_EQ $line "1.2.3"
    "###
)]
#[example(
    name = "strip prefix template",
    code = r###"
    # String inputs run inside placeholders too.
    IMPORT [STD]
    LET $msg: STRING = 'bare:{{ STD::TEXT_TRIM_PREFIX("v1.2.3", "v") }}'
    ASSERT_EQ $msg "bare:1.2.3"
    "###
)]
fn text_trim_prefix<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Text to strip.
    #[union(String, Pipe)]
    text: Value,
    /// Leading prefix to remove once.
    prefix: String,
) -> DiagnosticResult<Value> {
    super::args::mirror_stream(
        cx,
        "TEXT_TRIM_PREFIX",
        &text,
        super::args::TextPump::TrimPrefix(prefix),
    )
}

/// Template projection of `TEXT_TRIM_PREFIX`: the same strip for
/// `{{ }}` placeholders, which carry no step IO for pipes.
fn text_trim_prefix_string(text: Value, prefix: String) -> DiagnosticResult<Value> {
    super::args::mirror_string(
        "TEXT_TRIM_PREFIX",
        &text,
        super::args::TextPump::TrimPrefix(prefix),
    )
}

/// Strip one trailing suffix, returning the input unchanged when absent.
///
/// Accepts `STRING` or `PIPE`; the return mirrors the input kind.
/// Pipes hold a `suffix.len()` trailing window and stream the rest.
/// Matching is case-sensitive; there is no case-insensitive mode.
///
#[oxdock_func(
    rpn,
    returns = TypeTag::union(vec![TypeTag::String, TypeTag::Pipe]),
    template = text_trim_suffix_string
)]
#[example(
    name = "strip suffix",
    code = r###"
    # A present suffix falls away; absence returns the input unchanged.
    IMPORT [STD]
    LET $bare: STRING = TEXT_TRIM_SUFFIX("archive.tar.gz", ".gz")
    ASSERT_EQ $bare "archive.tar"

    # Missing suffixes pass through untouched.
    LET $same: STRING = TEXT_TRIM_SUFFIX("archive.tar", ".gz")
    ASSERT_EQ $same "archive.tar"
    "###
)]
#[example(
    name = "strip suffix pipe mirrors",
    code = r###"
    # Pipe input mints pipe output with the same strip.
    IMPORT [STD]
    LET $cap: PIPE
    WITH_IO [stdout=$cap] {
        ECHO "archive.tar.gz"
    }
    LET $trimmed: PIPE = TEXT_TRIM($cap)
    LET $out: PIPE = TEXT_TRIM_SUFFIX($trimmed, ".gz")
    WITH_IO [stdin=$out] READ_LINE $line
    ASSERT_EQ $line "archive.tar"
    "###
)]
#[example(
    name = "strip suffix template",
    code = r###"
    # String inputs run inside placeholders too.
    IMPORT [STD]
    LET $msg: STRING = 'bare:{{ STD::TEXT_TRIM_SUFFIX("archive.tar.gz", ".gz") }}'
    ASSERT_EQ $msg "bare:archive.tar"
    "###
)]
fn text_trim_suffix<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Text to strip.
    #[union(String, Pipe)]
    text: Value,
    /// Trailing suffix to remove once.
    suffix: String,
) -> DiagnosticResult<Value> {
    super::args::mirror_stream(
        cx,
        "TEXT_TRIM_SUFFIX",
        &text,
        super::args::TextPump::TrimSuffix(suffix),
    )
}

/// Template projection of `TEXT_TRIM_SUFFIX`: the same strip for
/// `{{ }}` placeholders, which carry no step IO for pipes.
fn text_trim_suffix_string(text: Value, suffix: String) -> DiagnosticResult<Value> {
    super::args::mirror_string(
        "TEXT_TRIM_SUFFIX",
        &text,
        super::args::TextPump::TrimSuffix(suffix),
    )
}

/// Join a directory and a file name with the host-native separator.
///
/// Both inputs accept `STRING` or `PATH` words; the result is a
/// `PATH` word carrying the native join, so typed paths stay typed
/// through composition and installers never hand-roll separators.
/// No filesystem access: missing parents fail later at the
/// consumer. The word renders its stored text verbatim at every
/// boundary (templates, `RUN` args, `ENV`): `PATH` words never
/// re-canonicalize on expansion.
#[oxdock_func(pure, returns = TypeTag::Path)]
#[example(
    name = "join path",
    code = r###"
    # Directory and file stem join with the native separator.
    # Source `\\` is one backslash at runtime; `/` works on Windows
    # too, native just reads better there.
    IMPORT [STD]
    LET $p: PATH = PATH_JOIN("some-dir", "some-file")
    LET $text: STRING = $p
    [family:unix] ASSERT_EQ $text "some-dir/some-file"
    [family:windows] ASSERT_EQ $text "some-dir\\some-file"

    # Pure joins run inside placeholders and render native text.
    LET $msg: STRING = 'path:{{ PATH_JOIN("some-dir", "some-file") }}'
    [family:unix] ASSERT_EQ $msg "path:some-dir/some-file"
    [family:windows] ASSERT_EQ $msg "path:some-dir\\some-file"
    "###
)]
fn path_join(
    /// Directory half of the destination.
    #[union(String, Path)]
    dir: Value,
    /// File half of the destination.
    #[union(String, Path)]
    name: Value,
) -> DiagnosticResult<Value> {
    let d = super::args::string_or_path_text(&dir)?;
    let n = super::args::string_or_path_text(&name)?;
    Ok(super::args::path_value(&oxdock_fs::join_native(&d, &n)))
}

/// Final segment of a path.
///
/// Pure lexical surgery with no filesystem access: backslashes normalize
/// to slashes, trailing slashes trim (root stays `/`), then the text
/// after the last slash binds. Empty input fails closed. Binds
/// `STRING`: a final segment is a name compared as text, not a path
/// to consume. Runs in templates like every pure builtin.
///
#[oxdock_func(pure, returns = TypeTag::String)]
#[example(
    name = "base",
    code = r###"
    # Final segments bind without filesystem access.
    IMPORT [STD]
    LET $b: STRING = PATH_BASE("some-dir/some-file")
    ASSERT_EQ $b "some-file"

    # Trailing slashes trim before the split.
    LET $d: STRING = PATH_BASE("some-dir/")
    ASSERT_EQ $d "some-dir"
    "###
)]
fn path_base(
    /// Path whose final segment to bind.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&path)?;
    let base = oxdock_fs::path_base(&text).map_err(|e| std_diag::std_path_base_failed(&e))?;
    Ok(Value::string(base))
}

/// Parent directory of a path.
///
/// Pure lexical surgery with no filesystem access: backslashes normalize
/// to slashes, trailing slashes trim (root stays `/`, or `C:/` on
/// drive-prefixed paths), then the text before the last slash binds. A
/// single segment binds `.`; the root binds itself. Empty input fails
/// closed. Binds `PATH` (segments joined with forward slashes), so a
/// parent stays typed for the next join, relativize, or consume step.
/// Runs in templates like every pure builtin.
///
#[oxdock_func(pure, returns = TypeTag::Path)]
#[example(
    name = "parent directory",
    code = r###"
    # Parent directories bind as PATH without filesystem access.
    IMPORT [STD]
    LET $d: PATH = PATH_DIR("some-dir/sub/some-file")
    LET $expect: PATH = "some-dir/sub"
    ASSERT_EQ $d $expect

    # Trailing slashes trim first; a single segment binds dot.
    LET $dot: PATH = PATH_DIR("some-dir/")
    LET $dot_expect: PATH = "."
    ASSERT_EQ $dot $dot_expect

    # Parents compose: joining back rebuilds the deep path as a PATH.
    LET $rejoined: PATH = PATH_JOIN($d, "some-file")
    LET $deep: PATH = "some-dir/sub/some-file"
    ASSERT_EQ $rejoined $deep

    # Stored text renders verbatim: forward-slash parent, native join separator.
    LET $rejoined_text: STRING = $rejoined
    [family:unix] ASSERT_EQ $rejoined_text "some-dir/sub/some-file"
    [family:windows] ASSERT_EQ $rejoined_text "some-dir/sub\\some-file"
    "###
)]
fn path_dir(
    /// Path whose parent directory to bind.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&path)?;
    let dir = oxdock_fs::path_dir(&text).map_err(|e| std_diag::std_path_dir_failed(&e))?;
    Ok(super::args::path_value(&dir))
}

/// Normalize a directory spelling for comparison.
///
/// Pure lexical surgery with no filesystem access: backslashes
/// become slashes first, so Windows spellings compare like POSIX
/// ones, then empty and `.` segments drop, collapsing trailing or
/// repeated slashes, a leading `./`, and interior `a/./b`. An
/// empty, all-slash, or all-dot spelling binds `""`. `..` segments
/// stay verbatim. Leading roots drop with the empty segments:
/// `/a/b` binds `a/b` and `//server/share/a` binds
/// `server/share/a`, while a drive segment stays ordinary text
/// (`C:/foo` binds `C:/foo`, bare `C:/` binds `C:`). Binds `STRING`
/// because the result is a comparison key, not a path to consume.
/// Runs in templates like every pure builtin.
///
#[oxdock_func(pure, returns = TypeTag::String)]
#[example(
    name = "normalize directory spelling",
    code = r###"
    # Windows spellings compare like POSIX ones.
    IMPORT [STD]
    LET $win: STRING = NORMALIZE_DIR("some-dir\\sub")
    ASSERT_EQ $win "some-dir/sub"

    # Empty and dot segments drop around the kept segments.
    LET $messy: STRING = NORMALIZE_DIR("./some-dir//sub/./")
    ASSERT_EQ $messy "some-dir/sub"

    # Empty, all-slash, and all-dot spellings normalize to empty.
    LET $root: STRING = NORMALIZE_DIR("/./")
    ASSERT_EQ $root ""
    "###
)]
fn normalize_dir(
    /// Directory spelling to normalize for comparison.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&path)?;
    Ok(Value::string(oxdock_fs::normalize_dir_spelling(&text)))
}

/// Lexical relativization: remainder of a path below a base.
///
/// Pure string surgery with no filesystem access: both sides normalize
/// backslashes to slashes and trim trailing slashes, then `base`
/// segments must prefix `path` segments on a segment boundary. Equal
/// paths bind `.`; non-prefix inputs fail closed naming both sides.
/// Absolute and relative shapes never mix. The remainder binds as
/// `PATH` (segments joined with forward slashes), so relativized
/// paths stay typed for the next join or consume step. Runs in
/// templates like every pure builtin.
///
#[oxdock_func(pure, returns = TypeTag::Path)]
#[example(
    name = "relativize",
    code = r###"
    # Prefix bases strip to their remainder.
    IMPORT [STD]
    LET $r: PATH = PATH_REL("some-dir", "some-dir/some-file")
    LET $expect: PATH = "some-file"
    ASSERT_EQ $r $expect

    # Equal paths bind dot.
    LET $dot: PATH = PATH_REL("some-dir", "some-dir")
    LET $dot_expect: PATH = "."
    ASSERT_EQ $dot $dot_expect
    "###
)]
fn path_rel(
    /// Base prefix segments must match.
    #[union(String, Path)]
    base: Value,
    /// Path below the base to relativize.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    let b = super::args::string_or_path_text(&base)?;
    let p = super::args::string_or_path_text(&path)?;
    let rel = oxdock_fs::path_rel(&b, &p).map_err(|e| std_diag::std_path_rel_failed(&e))?;
    Ok(super::args::path_value(&rel))
}

/// Absolute host path of a workspace path.
///
/// Relative paths resolve against the working directory. The
/// result is an absolute host path inside the workspace, like
/// `/home/you/ws/sub/file`. The target does not need to exist.
/// Binds `PATH`. Paths escaping the workspace root fail.
///
#[oxdock_func(rpn, returns = TypeTag::Path)]
#[example(
    name = "absolute",
    code = r###"
    # Relative paths absolutize against the working directory.
    IMPORT [STD]
    WORKDIR sub
    LET $abs: PATH = PATH_ABS("some-file")
    LET $here: PATH = PATH_ABS(".")
    LET $rel: PATH = PATH_REL($here, $abs)
    LET $expect: PATH = "some-file"
    ASSERT_EQ $rel $expect

    # Absolutizing again is a no-op.
    LET $again: PATH = PATH_ABS($abs)
    ASSERT_EQ $again $abs
    "###
)]
fn path_abs<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Workspace path to absolutize.
    #[union(String, Path)]
    path: Value,
) -> DiagnosticResult<Value> {
    let text = super::args::string_or_path_text(&path)?;
    super::args::path_abs(cx, &text)
}

/// Uppercase text with full Unicode mapping.
///
/// Accepts `STRING` or `PIPE`; the return mirrors the input kind.
/// Pipes map chunk by chunk across a char-boundary carry, so
/// multibyte characters split across reads still fold correctly.
///
#[oxdock_func(
    rpn,
    returns = TypeTag::union(vec![TypeTag::String, TypeTag::Pipe]),
    template = text_to_upper_string
)]
#[example(
    name = "uppercase",
    code = r###"
    # Text folds to uppercase.
    IMPORT [STD]
    LET $loud: STRING = TEXT_TO_UPPER("hello")
    ASSERT_EQ $loud "HELLO"
    "###
)]
#[example(
    name = "uppercase pipe mirrors",
    code = r###"
    # Pipe input mints pipe output with the same fold.
    IMPORT [STD]
    LET $cap: PIPE
    WITH_IO [stdout=$cap] {
        ECHO "hello"
    }
    LET $out: PIPE = TEXT_TO_UPPER($cap)
    WITH_IO [stdin=$out] READ_LINE $line
    ASSERT_EQ $line "HELLO"
    "###
)]
#[example(
    name = "uppercase template",
    code = r###"
    # String inputs run inside placeholders too.
    IMPORT [STD]
    LET $msg: STRING = 'loud:{{ STD::TEXT_TO_UPPER("hello") }}'
    ASSERT_EQ $msg "loud:HELLO"
    "###
)]
fn text_to_upper<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Text to uppercase.
    #[union(String, Pipe)]
    text: Value,
) -> DiagnosticResult<Value> {
    super::args::mirror_stream(cx, "TEXT_TO_UPPER", &text, super::args::TextPump::ToUpper)
}

/// Template projection of `TEXT_TO_UPPER`: the same fold for `{{ }}`
/// placeholders, which carry no step IO for pipes.
fn text_to_upper_string(text: Value) -> DiagnosticResult<Value> {
    super::args::mirror_string("TEXT_TO_UPPER", &text, super::args::TextPump::ToUpper)
}

/// Lowercase text with full Unicode mapping.
///
/// Accepts `STRING` or `PIPE`; the return mirrors the input kind.
/// Pipes map chunk by chunk across a char-boundary carry, like
/// `TEXT_TO_UPPER`.
///
#[oxdock_func(
    rpn,
    returns = TypeTag::union(vec![TypeTag::String, TypeTag::Pipe]),
    template = text_to_lower_string
)]
#[example(
    name = "lowercase",
    code = r###"
    # Text folds to lowercase.
    IMPORT [STD]
    LET $quiet: STRING = TEXT_TO_LOWER("HELLO")
    ASSERT_EQ $quiet "hello"
    "###
)]
#[example(
    name = "lowercase pipe mirrors",
    code = r###"
    # Pipe input mints pipe output with the same fold.
    IMPORT [STD]
    LET $cap: PIPE
    WITH_IO [stdout=$cap] {
        ECHO "HELLO"
    }
    LET $out: PIPE = TEXT_TO_LOWER($cap)
    WITH_IO [stdin=$out] READ_LINE $line
    ASSERT_EQ $line "hello"
    "###
)]
#[example(
    name = "lowercase template",
    code = r###"
    # String inputs run inside placeholders too.
    IMPORT [STD]
    LET $msg: STRING = 'quiet:{{ STD::TEXT_TO_LOWER("HELLO") }}'
    ASSERT_EQ $msg "quiet:hello"
    "###
)]
fn text_to_lower<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Text to lowercase.
    #[union(String, Pipe)]
    text: Value,
) -> DiagnosticResult<Value> {
    super::args::mirror_stream(cx, "TEXT_TO_LOWER", &text, super::args::TextPump::ToLower)
}

/// Template projection of `TEXT_TO_LOWER`: the same fold for `{{ }}`
/// placeholders, which carry no step IO for pipes.
fn text_to_lower_string(text: Value) -> DiagnosticResult<Value> {
    super::args::mirror_string("TEXT_TO_LOWER", &text, super::args::TextPump::ToLower)
}

/// Replace every literal occurrence of `from` with `to`.
///
/// Accepts `STRING` or `PIPE`; the return mirrors the input kind.
/// Pipes scan through a `from.len()` sliding window, so needles split
/// across chunk reads still rewrite.
/// Literal sliding search, not a pattern: an empty `from` fails
/// closed, and regex work with captures belongs to
/// `TEXT_REPLACE_REGEX`. Matching is case-sensitive; there is no
/// case-insensitive mode.
///
#[oxdock_func(
    rpn,
    returns = TypeTag::union(vec![TypeTag::String, TypeTag::Pipe]),
    template = text_replace_string
)]
#[example(
    name = "replace",
    code = r###"
    # Every literal occurrence rewrites in place.
    IMPORT [STD]
    LET $fixed: STRING = TEXT_REPLACE("hello world", "world", "there")
    ASSERT_EQ $fixed "hello there"
    "###
)]
#[example(
    name = "replace pipe mirrors",
    code = r###"
    # Pipe input mints pipe output with the same rewrite.
    IMPORT [STD]
    LET $cap: PIPE
    WITH_IO [stdout=$cap] {
        ECHO "hello world"
    }
    LET $trimmed: PIPE = TEXT_TRIM($cap)
    LET $out: PIPE = TEXT_REPLACE($trimmed, "world", "there")
    WITH_IO [stdin=$out] READ_LINE $line
    ASSERT_EQ $line "hello there"
    "###
)]
#[example(
    name = "replace template",
    code = r###"
    # String inputs run inside placeholders too.
    IMPORT [STD]
    LET $msg: STRING = 'fixed:{{ STD::TEXT_REPLACE("hello world", "world", "there") }}'
    ASSERT_EQ $msg "fixed:hello there"
    "###
)]
fn text_replace<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Text to rewrite.
    #[union(String, Pipe)]
    text: Value,
    /// Literal text to search for; empty fails closed.
    from: String,
    /// Literal replacement text.
    to: String,
) -> DiagnosticResult<Value> {
    super::args::mirror_stream(
        cx,
        FUNC_TEXT_REPLACE,
        &text,
        super::args::TextPump::ReplaceLiteral { from, to },
    )
}

/// Template projection of `TEXT_REPLACE`: the same rewrite for `{{ }}`
/// placeholders, which carry no step IO for pipes.
fn text_replace_string(text: Value, from: String, to: String) -> DiagnosticResult<Value> {
    super::args::mirror_string(
        FUNC_TEXT_REPLACE,
        &text,
        super::args::TextPump::ReplaceLiteral { from, to },
    )
}

/// Replace every regex match, expanding `$1` and `$name` captures.
///
/// Accepts `STRING` or `PIPE`; the return mirrors the input kind.
/// Eager-only framing: matches span chunks, so pipe inputs stage
/// through the spill substrate instead of streaming.
/// Bad patterns fail closed naming the pattern and its position.
/// Matching is case-sensitive unless the pattern carries an inline
/// `(?i)` flag, which makes uppercase and lowercase letters match
/// each other.
/// The literal counterpart is `TEXT_REPLACE`.
///
#[oxdock_func(
    rpn,
    returns = TypeTag::union(vec![TypeTag::String, TypeTag::Pipe]),
    template = text_replace_regex_string
)]
#[example(
    name = "replace with captures",
    code = r###"
    # Capture groups expand in the replacement.
    IMPORT [STD]
    LET $swapped: STRING = TEXT_REPLACE_REGEX("2026-10-13", "(\\d+)-(\\d+)-(\\d+)", "$3/$2/$1")
    ASSERT_EQ $swapped "13/10/2026"
    "###
)]
#[example(
    name = "replace regex pipe mirrors",
    code = r###"
    # Pipe input mints pipe output with the same rewrite.
    IMPORT [STD]
    LET $cap: PIPE
    WITH_IO [stdout=$cap] {
        ECHO "2026-10-13"
    }
    LET $trimmed: PIPE = TEXT_TRIM($cap)
    LET $out: PIPE = TEXT_REPLACE_REGEX($trimmed, "(\\d+)-(\\d+)-(\\d+)", "$3/$2/$1")
    WITH_IO [stdin=$out] READ_LINE $line
    ASSERT_EQ $line "13/10/2026"
    "###
)]
#[example(
    name = "replace regex template",
    code = r###"
    # String inputs run inside placeholders too.
    IMPORT [STD]
    LET $msg: STRING = 'swapped:{{ STD::TEXT_REPLACE_REGEX("2026-10-13", "(\\d+)-(\\d+)-(\\d+)", "$3/$2/$1") }}'
    ASSERT_EQ $msg "swapped:13/10/2026"
    "###
)]
fn text_replace_regex<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Text to rewrite.
    #[union(String, Pipe)]
    text: Value,
    /// Regex pattern to match.
    pattern: String,
    /// Replacement with `$1` and `$name` capture expansion.
    replacement: String,
) -> DiagnosticResult<Value> {
    if let Some(s) = text.as_str() {
        let out = super::args::text_replace_regex_str(
            s,
            &pattern,
            &replacement,
            FUNC_TEXT_REPLACE_REGEX,
        )?;
        return Ok(Value::string(out));
    }
    let content = super::args::read_pipe_eager(cx, FUNC_TEXT_REPLACE_REGEX, &text)?;
    let out = super::args::text_replace_regex_str(
        &content,
        &pattern,
        &replacement,
        FUNC_TEXT_REPLACE_REGEX,
    )?;
    super::args::write_completed_pipe(cx, FUNC_TEXT_REPLACE_REGEX, out)
}

/// Template projection of `TEXT_REPLACE_REGEX`: the same rewrite for
/// `{{ }}` placeholders, which carry no step IO for pipes.
fn text_replace_regex_string(
    text: Value,
    pattern: String,
    replacement: String,
) -> DiagnosticResult<Value> {
    let Some(s) = text.as_str() else {
        return Err(std_diag::std_pipe_needs_step_io(FUNC_TEXT_REPLACE_REGEX));
    };
    let out =
        super::args::text_replace_regex_str(s, &pattern, &replacement, FUNC_TEXT_REPLACE_REGEX)?;
    Ok(Value::string(out))
}

/// Split text on a literal delimiter into a `LIST<STRING>`.
///
/// An empty delimiter splits into single characters. Eager-only by
/// design: splitting into a list has no line framing to stream.
/// Delimiters match case-sensitively; there is no
/// case-insensitive mode.
///
#[oxdock_func(pure, returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "split",
    code = r###"
    # Delimiters split into list items.
    IMPORT [STD]
    LET $parts: LIST<STRING> = TEXT_SPLIT("a,b,c", ",")
    ASSERT_EQ $parts.0 "a"
    ASSERT_EQ $parts.1 "b"
    ASSERT_EQ $parts.2 "c"
    "###
)]
fn text_split(
    /// Text to split.
    text: String,
    /// Literal delimiter; empty splits into characters.
    delimiter: String,
) -> DiagnosticResult<Value> {
    Ok(super::args::text_list_value(super::args::text_split_str(
        &text, &delimiter,
    )))
}

/// Join a `LIST<STRING>` with a literal separator into a `STRING`.
///
#[oxdock_func(pure, returns = TypeTag::String)]
#[example(
    name = "join",
    code = r###"
    # List items join with the separator between them.
    IMPORT [STD]
    LET $joined: STRING = TEXT_JOIN(["a", "b", "c"], ",")
    ASSERT_EQ $joined "a,b,c"
    "###
)]
fn text_join(
    /// List elements to join.
    elements: Vec<String>,
    /// Literal delimiter placed between elements.
    delimiter: String,
) -> DiagnosticResult<Value> {
    Ok(Value::string(elements.join(delimiter.as_str())))
}

/// Split a shell command string into argv words.
///
/// Parses POSIX shell word syntax (single and double quotes, backslash
/// escapes) with the `shell-words` crate, the same splitter the remote
/// plugins use. Returns a `LIST<STRING>`. Unbalanced quotes fail.
/// Inverse of `SHELL_JOIN_ARGS`: joining the result re-splits
/// to the same words.
///
/// Shell syntax only: plain prose with no quoting splits on
/// whitespace like any shell would, which is rarely what prose wants.
///
#[oxdock_func(pure, returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "split args",
    code = r###"
    # Quoted segments stay one word.
    IMPORT [STD]
    LET $argv: LIST<STRING> = SHELL_SPLIT_ARGS("gh issue comment 153 --body-file notes.md")
    ASSERT_EQ $argv.0 "gh"
    ASSERT_EQ $argv.3 "153"
    ASSERT_EQ $argv.5 "notes.md"

    # Quotes and escapes parse the shell way.
    LET $quoted: LIST<STRING> = SHELL_SPLIT_ARGS("say \"hi there\" 'a b'")
    ASSERT_EQ $quoted.0 "say"
    ASSERT_EQ $quoted.1 "hi there"
    ASSERT_EQ $quoted.2 "a b"
    "###
)]
fn shell_split_args(
    /// Shell command string to split into words.
    command: String,
) -> DiagnosticResult<Value> {
    match shell_words::split(&command) {
        Ok(words) => Ok(super::args::text_list_value(words)),
        Err(err) => Err(std_diag::std_shell_split_failed(&err)),
    }
}

/// Join argv words into one shell-parseable string.
///
/// Quotes each word with POSIX single-quote escaping through the
/// `shell-words` crate, so the result re-splits to the same words.
/// Inverse of `SHELL_SPLIT_ARGS` on the word side: splitting the
/// result returns the input list unchanged.
///
#[oxdock_func(pure, returns = TypeTag::String)]
#[example(
    name = "join args",
    code = r###"
    # Plain words join with spaces and no quoting.
    IMPORT [STD]
    LET $plain: STRING = SHELL_JOIN_ARGS(["gh", "issue", "list"])
    ASSERT_EQ $plain "gh issue list"

    # Words with spaces quote, and the round trip is exact.
    LET $words: LIST<STRING> = ["say", "hi there", "a'b"]
    LET $joined: STRING = SHELL_JOIN_ARGS($words)
    LET $back: LIST<STRING> = SHELL_SPLIT_ARGS($joined)
    ASSERT_EQ $back.0 "say"
    ASSERT_EQ $back.1 "hi there"
    ASSERT_EQ $back.2 "a'b"
    "###
)]
fn shell_join_args(
    /// Words to join into a shell command string.
    words: Vec<String>,
) -> DiagnosticResult<Value> {
    Ok(Value::string(shell_words::join(&words)))
}

/// Split text into lines with universal newline handling.
///
/// Normalizes through the line-ending crate first so LF, CRLF, CR,
/// and mixed endings all split, then delegates the split itself to
/// `LineEnding::split` instead of hand-rolled scanning.
/// Returns a `LIST<STRING>`; eager-only like `TEXT_SPLIT`.
///
#[oxdock_func(pure, returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "lines",
    code = r###"
    # Newlines split into line items.
    IMPORT [STD]
    LET $lines: LIST<STRING> = TEXT_LINES("one\ntwo\nthree")
    ASSERT_EQ $lines.0 "one"
    ASSERT_EQ $lines.1 "two"
    ASSERT_EQ $lines.2 "three"

    # Windows endings split the same way after normalization.
    LET $crlf: LIST<STRING> = TEXT_LINES("one\r\ntwo\r\nthree")
    ASSERT_EQ $crlf.0 "one"
    ASSERT_EQ $crlf.1 "two"
    ASSERT_EQ $crlf.2 "three"

    # Old Mac endings split too, and mixed endings split together because the input normalizes to LF before splitting.
    LET $mixed: LIST<STRING> = TEXT_LINES("a\r\nb\nc\rd")
    ASSERT_EQ $mixed.0 "a"
    ASSERT_EQ $mixed.1 "b"
    ASSERT_EQ $mixed.2 "c"
    ASSERT_EQ $mixed.3 "d"
    "###
)]
fn text_lines(
    /// Text to split into lines.
    text: String,
) -> DiagnosticResult<Value> {
    Ok(super::args::text_list_value(super::args::text_lines_str(
        &text,
    )))
}

/// Split text into whitespace-separated fields, ignoring empties.
///
/// Returns a `LIST<STRING>`; the checksum-line parser that replaces
/// `cut -d' ' -f1` in CI legs.
///
#[oxdock_func(pure, returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "fields",
    code = r###"
    # Runs of whitespace separate fields; empties never appear.
    IMPORT [STD]
    LET $fields: LIST<STRING> = TEXT_FIELDS("  abc  def ")
    ASSERT_EQ $fields.0 "abc"
    ASSERT_EQ $fields.1 "def"
    "###
)]
fn text_fields(
    /// Text to split into fields.
    text: String,
) -> DiagnosticResult<Value> {
    Ok(super::args::text_list_value(super::args::text_fields_str(
        &text,
    )))
}

/// Read lines `from` through `to` as a `LIST<STRING>`: the `sed -n
/// 'A,Bp'` window over universal newlines, for reading one file
/// section without holding the surrounding text.
///
/// Lines are 1-based and inclusive on both ends. Ranges past the end
/// clamp like sed instead of failing; a start before line 1 or past
/// `to` fails closed, since no line reading satisfies it.
///
#[oxdock_func(pure, returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "line range",
    code = r###"
    # Lines 2 through 3 come back as a list, 1-based inclusive.
    IMPORT [STD]
    LET $window: LIST<STRING> = TEXT_LINES_RANGE("one\ntwo\nthree\nfour", 2, 3)
    ASSERT_EQ $window.0 "two"
    ASSERT_EQ $window.1 "three"

    # Ranges past the end clamp instead of failing.
    LET $tail: LIST<STRING> = TEXT_LINES_RANGE("one\ntwo", 2, 9)
    ASSERT_EQ $tail.0 "two"
    "###
)]
fn text_lines_range(
    /// Text whose lines to window.
    text: String,
    /// First line, 1-based inclusive.
    from: i64,
    /// Last line, inclusive; past the end clamps.
    to: i64,
) -> DiagnosticResult<Value> {
    Ok(super::args::text_list_value(
        super::args::text_lines_range_str(&text, from, to, FUNC_TEXT_LINES_RANGE)?,
    ))
}

/// Report whether text matches a regex pattern.
///
/// Returns `BOOL`. Bad patterns fail closed naming the pattern and
/// its position. Matching is case-sensitive unless the pattern
/// carries an inline `(?i)` flag, which makes uppercase and lowercase
/// letters match each other.
///
#[oxdock_func(pure, returns = TypeTag::Bool)]
#[example(
    name = "match",
    code = r###"
    # Regex matches report true; misses report false.
    IMPORT [STD]
    LET $hit: BOOL = TEXT_MATCH("abc123", "\\d+")
    ASSERT_EQ $hit true

    # A miss is false, not a failure.
    LET $miss: BOOL = TEXT_MATCH("abc", "^\\d+$")
    ASSERT_EQ $miss false
    "###
)]
fn text_match(
    /// Text to test.
    text: String,
    /// Regex pattern to match.
    pattern: String,
) -> DiagnosticResult<Value> {
    let re = super::args::text_compile_pattern(FUNC_TEXT_MATCH, &pattern)?;
    Ok(Value::bool(re.is_match(&text)))
}

/// Convert a value to `BOOL`.
///
/// Trims ASCII whitespace; accepts `true`/`false`, `1`/`0`,
/// `yes`/`no`, `on`/`off` in any case. Passes Bool through. Empty
/// and anything else fail: an empty string is not a boolean, so
/// absent env names (which read empty) must go through `BOOL_OR`
/// with a stated default instead of converting here.
///
#[oxdock_func(pure, name = "BOOL", returns = TypeTag::Bool)]
#[example(
    name = "convert",
    code = r###"
    IMPORT [STD]
    LET $n: BOOL = BOOL("yes")
    ASSERT_EQ $n true
    LET $f: BOOL = BOOL("0")
    ASSERT_EQ $f false
    "###
)]
fn bool_convert(
    /// Value to convert to `BOOL`.
    #[union(Bool, String)]
    val: Value,
) -> DiagnosticResult<Value> {
    if let Some(b) = val.as_bool() {
        return Ok(Value::bool(b));
    }
    let Some(s) = val.as_str() else {
        return Err(std_diag::std_bool_needs_bool_or_string(&val));
    };
    match oxdock_types::parse_bool_str(s) {
        Some(b) => Ok(Value::bool(b)),
        None => Err(std_diag::std_bool_cannot_coerce(FUNC_BOOL, s)),
    }
}

/// Coerce text to `BOOL`, substituting a default for empty.
///
/// Returns `BOOL`. Blank input (a declared-but-absent env name, which
/// reads empty) resolves to `default` instead of failing, so each flag
/// site states its own absent polarity explicitly: negative-polarity
/// flags (`dry_run`) default true, positive ones default false. No
/// implicit polarity lives in the coercion. Non-blank garbage still
/// fails naming the input, exactly like `LET $x: BOOL` coercion.
///
#[oxdock_func(pure, returns = TypeTag::Bool)]
#[example(
    name = "absent-default",
    code = r###"
    # Absent names read empty; the default settles the polarity.
    IMPORT [STD]
    INHERIT_ENV [OXDOCK_TEST_ABSENT_FLAG]
    LET $dry: BOOL = BOOL_OR("{{ env:OXDOCK_TEST_ABSENT_FLAG }}", true)
    ASSERT_EQ $dry true

    # Present values coerce strictly, ignoring the default.
    LET $off: BOOL = BOOL_OR("false", true)
    ASSERT_EQ $off false
    "###
)]
fn bool_or(
    /// Text to coerce (`true`/`false`, `1`/`0`, `yes`/`no`/`on`/`off`, any case).
    text: String,
    /// Absent-value default, used when the text is blank.
    default: bool,
) -> DiagnosticResult<Value> {
    if text.trim().is_empty() {
        return Ok(Value::bool(default));
    }
    match oxdock_types::parse_bool_str(&text) {
        Some(b) => Ok(Value::bool(b)),
        None => Err(std_diag::std_bool_cannot_coerce(FUNC_BOOL_OR, &text)),
    }
}

/// Extract capture groups for the first regex match.
///
/// Returns a `LIST<STRING>` where index 0 is the full match and the
/// rest are groups in order; non-participating groups bind empty so
/// indexes stay stable. No match binds an empty list. Matching is
/// case-sensitive unless the pattern carries an inline `(?i)` flag,
/// which makes uppercase and lowercase letters match each other.
///
#[oxdock_func(pure, returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "extract",
    code = r###"
    # Index zero is the full match; groups follow in order.
    IMPORT [STD]
    LET $caps: LIST<STRING> = TEXT_EXTRACT("abc123", "([a-z]+)(\\d+)")
    ASSERT_EQ $caps.0 "abc123"
    ASSERT_EQ $caps.1 "abc"
    ASSERT_EQ $caps.2 "123"
    "###
)]
fn text_extract(
    /// Text to search.
    text: String,
    /// Regex pattern with capture groups.
    pattern: String,
) -> DiagnosticResult<Value> {
    let groups = super::args::text_extract_str(&text, &pattern, FUNC_TEXT_EXTRACT)?;
    Ok(super::args::text_list_value(groups))
}

/// Report whether text starts with a literal prefix.
///
/// Returns `BOOL`; the literal check behind tag and target branching
/// such as `matrix.target` suffix and prefix tests. Matching is
/// case-sensitive; there is no case-insensitive mode.
///
#[oxdock_func(pure, returns = TypeTag::Bool)]
#[example(
    name = "starts with",
    code = r###"
    # Present prefixes report true; misses report false.
    IMPORT [STD]
    LET $hit: BOOL = TEXT_STARTS_WITH("linux-musl-x64", "linux")
    ASSERT_EQ $hit true

    # A miss is false, not a failure.
    LET $miss: BOOL = TEXT_STARTS_WITH("macos-arm", "linux")
    ASSERT_EQ $miss false
    "###
)]
fn text_starts_with(
    /// Text to test.
    text: String,
    /// Literal prefix to look for.
    prefix: String,
) -> DiagnosticResult<Value> {
    Ok(Value::bool(text.starts_with(prefix.as_str())))
}

/// Report whether text ends with a literal suffix.
///
/// Returns `BOOL`; the `endsWith(matrix.target, 'linux-musl')`
/// check in CI legs. Matching is case-sensitive; there is no
/// case-insensitive mode.
///
#[oxdock_func(pure, returns = TypeTag::Bool)]
#[example(
    name = "ends with",
    code = r###"
    # Present suffixes report true; misses report false.
    IMPORT [STD]
    LET $hit: BOOL = TEXT_ENDS_WITH("x86_64-linux-musl", "linux-musl")
    ASSERT_EQ $hit true

    # A miss is false, not a failure.
    LET $miss: BOOL = TEXT_ENDS_WITH("x86_64-linux-gnu", "linux-musl")
    ASSERT_EQ $miss false
    "###
)]
fn text_ends_with(
    /// Text to test.
    text: String,
    /// Literal suffix to look for.
    suffix: String,
) -> DiagnosticResult<Value> {
    Ok(Value::bool(text.ends_with(suffix.as_str())))
}

/// Report whether a `STRING` holds a substring or a `LIST` holds a member.
///
/// Dispatches on the haystack like `LEN`: `STRING` does a literal
/// substring search (case-sensitive, no case-insensitive mode);
/// `LIST<ANY>` compares members with strict `values_equal` (numeric
/// `INT` and `FLOAT` compare across types, every other cross-type pair
/// is unequal, matching `SWITCH`). Returns `BOOL`; misses are false,
/// never failures.
///
#[oxdock_func(pure, returns = TypeTag::Bool)]
#[example(
    name = "contains",
    code = r###"
    # Present needles report true; misses report false.
    IMPORT [STD]
    LET $hit: BOOL = CONTAINS("x86_64-linux-musl", "musl")
    ASSERT_EQ $hit true

    # A miss is false, not a failure.
    LET $miss: BOOL = CONTAINS("x86_64-linux-gnu", "musl")
    ASSERT_EQ $miss false
    "###
)]
#[example(
    name = "contains list",
    code = r###"
    # List membership uses strict equality across any element type.
    IMPORT [STD]
    LET $hit: BOOL = CONTAINS(["a", "b", "c"], "b")
    ASSERT_EQ $hit true
    LET $miss: BOOL = CONTAINS(["a", "b", "c"], "z")
    ASSERT_EQ $miss false
    LET $num: BOOL = CONTAINS([1, 2, 3], 2.0)
    ASSERT_EQ $num true

    # Stringified numbers never coerce to integers.
    LET $strnum: BOOL = CONTAINS(["1", "2", "3"], 2)
    ASSERT_EQ $strnum false

    # Boolean lists match true and miss false with no coercion.
    LET $bools: LIST<BOOL> = [true]
    LET $bhit: BOOL = CONTAINS($bools, true)
    ASSERT_EQ $bhit true
    LET $bmiss: BOOL = CONTAINS($bools, false)
    ASSERT_EQ $bmiss false
    LET $nocoerce: BOOL = CONTAINS($bools, 1)
    ASSERT_EQ $nocoerce false
    "###
)]
fn contains(
    /// Text to search or list to probe.
    #[union(String, List)]
    haystack: Value,
    /// Literal substring or member to look for.
    needle: Value,
) -> DiagnosticResult<Value> {
    if let Some(text) = haystack.as_str() {
        let Some(n) = needle.as_str() else {
            return Err(std_diag::std_contains_needle_type(needle.type_name()));
        };
        return Ok(Value::bool(text.contains(n)));
    }
    if let Some(items) = haystack.as_list() {
        for item in items {
            if super::args::values_equal(item, &needle) {
                return Ok(Value::bool(true));
            }
        }
        return Ok(Value::bool(false));
    }
    Err(std_diag::std_contains_haystack_type(haystack.type_name()))
}

/// Deduplicate a `LIST`, keeping the first occurrence of each member.
///
/// Membership uses strict `values_equal` (numeric `INT` and `FLOAT`
/// compare across types, every other cross-type pair is unequal,
/// matching `CONTAINS` and `==`), so `[1, 1.0]` collapses to one
/// element while `["1", 1]` keeps both. Order is first occurrence;
/// the empty list binds empty, never failing.
#[oxdock_func(pure, returns = TypeTag::List)]
#[example(
    name = "deduplicate",
    code = r###"
    # First occurrences win, later repeats drop.
    IMPORT [STD]
    LET $seen: LIST<STRING> = UNIQUE(["a", "b", "a", "c", "b"])
    ASSERT_EQ $seen.0 "a"
    ASSERT_EQ $seen.1 "b"
    ASSERT_EQ $seen.2 "c"
    ASSERT_EQ LEN($seen) 3

    # The empty list stays empty.
    LET $empty: LIST<STRING> = UNIQUE([])
    ASSERT_EQ LEN($empty) 0
    "###
)]
#[example(
    name = "strict membership",
    code = r###"
    # Numerics collapse across INT and FLOAT like CONTAINS.
    IMPORT [STD]
    LET $nums: LIST<ANY> = UNIQUE([1, 2.0, 1, 3])
    ASSERT_EQ $nums.0 1
    ASSERT_EQ $nums.1 2.0
    ASSERT_EQ $nums.2 3
    ASSERT_EQ LEN($nums) 3

    # Stringified numbers never coerce to integers.
    LET $mixed: LIST<ANY> = UNIQUE(["1", 1])
    ASSERT_EQ $mixed.0 "1"
    ASSERT_EQ $mixed.1 1
    ASSERT_EQ LEN($mixed) 2
    "###
)]
fn unique(
    /// List to deduplicate.
    items: Vec<Value>,
) -> DiagnosticResult<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(items.len());
    for item in items {
        if !out
            .iter()
            .any(|seen| super::args::values_equal(seen, &item))
        {
            out.push(item);
        }
    }
    Ok(Value::list(out))
}

/// Count the elements of a text, list, or map as an `INT`.
///
/// Strings count Unicode scalars: multibyte characters count once
/// each, so this is not the byte length (`"héllo"` binds 5, not 6).
/// Lists count elements, maps count entries; empty values bind 0.
/// The `${#var}` and `wc -m` counterpart for scripts that size tags,
/// digests, and table rows.
///
#[oxdock_func(pure, returns = TypeTag::Int)]
#[example(
    name = "length",
    code = r###"
    # Plain text counts one per character.
    IMPORT [STD]
    LET $n: INT = LEN("hello")
    ASSERT_EQ $n 5

    # Multibyte characters count once each, not per byte.
    LET $wide: INT = LEN("héllo")
    ASSERT_EQ $wide 5

    # Lists count elements, maps count entries.
    LET $items: LIST<STRING> = ["a", "b", "c"]
    LET $nitems: INT = LEN($items)
    ASSERT_EQ $nitems 3
    LET $row: MAP<name: STRING> = {name: "ada"}
    LET $nkeys: INT = LEN($row)
    ASSERT_EQ $nkeys 1
    LET $empty: INT = LEN([])
    ASSERT_EQ $empty 0
    "###
)]
fn len(
    /// Value to measure.
    #[union(String, List, Map)]
    value: Value,
) -> DiagnosticResult<Value> {
    if let Some(text) = value.as_str() {
        return Ok(Value::int(text.chars().count() as i64));
    }
    if let Some(items) = value.as_list() {
        return Ok(Value::int(items.len() as i64));
    }
    if let Some(entries) = value.as_map() {
        return Ok(Value::int(entries.len() as i64));
    }
    Err(std_diag::std_len_unexpected_type(value.type_name()))
}

/// Count non-overlapping literal occurrences of a needle.
///
/// Matches never share bytes, so `"aaa"` holds one `"aa"`, matching
/// `grep -o 'aa' | wc -l`. An empty needle fails closed instead of
/// binding every character boundary. Matching is case-sensitive;
/// there is no case-insensitive mode.
///
#[oxdock_func(pure, returns = TypeTag::Int)]
#[example(
    name = "count",
    code = r###"
    # Every non-overlapping occurrence counts once.
    IMPORT [STD]
    LET $n: INT = TEXT_COUNT("hello world", "o")
    ASSERT_EQ $n 2

    # Overlapping candidates never double count.
    LET $once: INT = TEXT_COUNT("aaa", "aa")
    ASSERT_EQ $once 1
    "###
)]
fn text_count(
    /// Text to search.
    text: String,
    /// Literal needle to count; empty fails closed.
    needle: String,
) -> DiagnosticResult<Value> {
    let n = super::args::text_count_str(&text, &needle, FUNC_TEXT_COUNT)?;
    Ok(Value::int(n))
}

/// Count lines matching a regex pattern.
///
/// Lines split with universal newline handling, like `TEXT_LINES`,
/// and each line reports independently: this is `grep -c`, so a line
/// with two matches still counts once. Bad patterns fail closed
/// naming the pattern and its position. Matching is case-sensitive
/// unless the pattern carries an inline `(?i)` flag, which makes
/// uppercase and lowercase letters match each other.
///
#[oxdock_func(pure, returns = TypeTag::Int)]
#[example(
    name = "count matches",
    code = r###"
    # One line matches once no matter how many times it hits.
    IMPORT [STD]
    LET $n: INT = TEXT_COUNT_MATCHES("test a: test\ntest b: nope\ntest c: test", ": test")
    ASSERT_EQ $n 2

    # A miss binds zero, never an error.
    LET $none: INT = TEXT_COUNT_MATCHES("test b: nope", ": test$")
    ASSERT_EQ $none 0
    "###
)]
fn text_count_matches(
    /// Text whose lines to test.
    text: String,
    /// Regex pattern tested per line.
    pattern: String,
) -> DiagnosticResult<Value> {
    let n = super::args::text_count_matches_str(&text, &pattern, FUNC_TEXT_COUNT_MATCHES)?;
    Ok(Value::int(n))
}

/// Keep the lines matching a regex pattern.
///
/// Splits with universal newline handling, like `TEXT_LINES`, and
/// returns every matching line in order: plain `grep`, so a miss
/// binds an empty list instead of failing. A trailing options `MAP`
/// carries `invert`: `TEXT_GREP($text, $pattern, {invert: true})`
/// keeps every non-matching line instead, the `grep -v` shape. The
/// `MAP` omits freely; a missing `MAP` keeps matches. Matching is
/// case-sensitive unless the pattern carries an inline `(?i)` flag,
/// which makes uppercase and lowercase letters match each other. Bad
/// patterns fail closed naming the pattern and its position.
///
#[oxdock_func(pure, returns = TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)))]
#[example(
    name = "grep",
    code = r###"
    # Matching lines come back as a list, in order.
    IMPORT [STD]
    LET $hits: LIST<STRING> = TEXT_GREP("one\ntwo\none more", "^one")
    ASSERT_EQ $hits.0 "one"
    ASSERT_EQ $hits.1 "one more"

    # A miss binds an empty list, never an error.
    LET $miss: LIST<STRING> = TEXT_GREP("one\ntwo", "^z")
    LET $joined: STRING = TEXT_JOIN($miss, ",")
    ASSERT_EQ $joined ""

    # The (?i) flag ignores case, so uppercase lines match too.
    LET $folded: LIST<STRING> = TEXT_GREP("One\ntwo\nONE more", "(?i)^one")
    ASSERT_EQ $folded.0 "One"
    ASSERT_EQ $folded.1 "ONE more"
    "###
)]
#[example(
    name = "grep invert",
    code = r###"
    # The invert option keeps every non-matching line instead.
    IMPORT [STD]
    LET $kept: LIST<STRING> = TEXT_GREP("one\ntwo\none more", "^one", {invert: true})
    ASSERT_EQ $kept.0 "two"

    # A pattern matching every line binds an empty list, never an error.
    LET $none: LIST<STRING> = TEXT_GREP("one\ntwo", "^", {invert: true})
    LET $joined: STRING = TEXT_JOIN($none, ",")
    ASSERT_EQ $joined ""

    # Options ride into placeholders as MAP literals. Placeholder
    # strings unescape only backslash and quote, so multiline text
    # arrives through a variable.
    LET $two_lines: STRING = "one\ntwo"
    LET $msg: STRING = 'kept:{{ STD::TEXT_GREP($two_lines, "^one", {invert: true}) }}'
    ASSERT_EQ $msg "kept:two"
    "###
)]
fn text_grep(
    /// Text whose lines to filter.
    text: String,
    /// Regex pattern keeping a line.
    pattern: String,
    /// Filter settings: `invert`. Omittable: a missing options `MAP` fills `{}`.
    #[options("invert?: BOOL")]
    #[optional]
    options: BTreeMap<String, Value>,
) -> DiagnosticResult<Value> {
    // `check_options` in the wrapper verified the shape above (keys
    // and value types); the read below narrows infallibly after.
    let invert = super::args::text_invert_flag(&options);
    Ok(super::args::text_list_value(super::args::text_grep_str(
        &text,
        &pattern,
        invert,
        FUNC_TEXT_GREP,
    )?))
}

/// True when a pipe sits at end of stream: closed with nothing buffered,
/// so the next `READ_LINE` would bind `""` via EOF rather than a line.
/// Live writers, pinned keepers, and buffered bytes all answer false.
/// Never blocks: a reader already blocked stays blocked, so branch on
/// `EOF` before reading, not after. OS pairs and unbound handles answer
/// best-effort (kernel bytes are invisible there; see `INSPECT`).
/// Non-pipe arguments bail at the boundary: the parameter declares
/// `PIPE`, so the extractor and the static pass reject them before
/// the body runs.
///
#[oxdock_func(returns = TypeTag::Bool)]
#[example(
    name = "drain to end",
    code = r###"
    # Capture two lines, then drain to end of stream with no sentinel line.
    IMPORT [STD]
    LET $cap: PIPE
    WITH_IO [stdout=$cap] {
        ECHO "one"
        ECHO "two"
    }

    # The loop exits on close, and the count proves both lines drained.
    LET $n: INT = 0
    WHILE !EOF($cap) {
        WITH_IO [stdin=$cap] READ_LINE $line
        $n = $n + 1
    }
    ASSERT_EQ $n 2
    "###
)]
fn eof<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Pipe handle to query for end of stream.
    pipe: PipeHandle,
) -> DiagnosticResult<Value> {
    let info = cx.state.io.inspect_pipe(&pipe);
    Ok(Value::bool(info.closed && info.buffered == 0))
}

/// Field table for the `TASK_POLL` result map. Shared by the declared
/// return tag and the generated schema and reference docs, so the
/// shape agents see is the shape the builtin builds.
fn task_poll_result_fields() -> Arc<[Field]> {
    Arc::from(vec![
        Field {
            name: "state".to_string(),
            ty: TypeTag::String,
            docs: "Task phase: `running` or `finished`.",
            optional: false,
            default: None,

            alias: None,
        },
        Field {
            name: "ok".to_string(),
            ty: TypeTag::Bool,
            docs: "True unless the task failed.",
            optional: false,
            default: None,

            alias: None,
        },
        Field {
            name: "stdout_tail".to_string(),
            ty: TypeTag::String,
            docs: "Bounded stdout tail, live while running.",
            optional: false,
            default: None,

            alias: None,
        },
        Field {
            name: "stderr_tail".to_string(),
            ty: TypeTag::String,
            docs: "Bounded stderr tail, live while running.",
            optional: false,
            default: None,

            alias: None,
        },
        Field {
            name: "truncated_bytes".to_string(),
            ty: TypeTag::Int,
            docs: "Dropped head bytes past the per-stream cap.",
            optional: false,
            default: None,

            alias: None,
        },
        Field {
            name: "exit_code".to_string(),
            ty: TypeTag::Int,
            docs: "Process exit code, present once finished.",
            optional: true,
            default: None,

            alias: None,
        },
        Field {
            name: "result".to_string(),
            ty: TypeTag::Any,
            docs: "Task `RETURN` value, present on clean finish.",
            optional: true,
            default: None,

            alias: None,
        },
        Field {
            name: "error".to_string(),
            ty: TypeTag::String,
            docs: "Failure text, present on failed finish.",
            optional: true,
            default: None,

            alias: None,
        },
    ])
}

/// Poll a background task without consuming it.
///
/// Reports the running state, the output tails accumulated so far,
/// and the final outcome once finished. Repeated polls are safe, and
/// a later `AWAIT` still joins normally. Polling after `AWAIT` fails
/// like double-await: the handle is spent.
///
/// Map keys: `state` always names the phase (`"running"` or
/// `"finished"`); `ok` is true unless the task failed; `stdout_tail`
/// and `stderr_tail` carry bounded output with `truncated_bytes`
/// counting dropped head bytes. Finished tasks add `exit_code`;
/// clean finishes add `result`, failed ones add `error` instead.
#[oxdock_func(returns = TypeTag::Record(task_poll_result_fields(), false))]
#[example(
    name = "running poll",
    code = r###"
    # A sleeping task is still running on the first poll.
    IMPORT [STD]
    LET $t: HANDLE<STRING> = ASYNC { SLEEP 30s; RETURN "done" }
    LET $m: MAP<
      state: STRING,
      ok: BOOL,
      stdout_tail: STRING,
      stderr_tail: STRING,
      truncated_bytes: INT,
      exit_code?: INT,
      result?: ANY,
      error?: STRING
    > = TASK_POLL($t)
    ASSERT_EQ $m.state "running"
    ASSERT_EQ $m.ok true
    # Clean up the sleeper so the run ends promptly.
    CANCEL $t
    "###
)]
#[example(
    name = "finished poll",
    code = r###"
    # A finished task reports its value and final tails, then still awaits.
    IMPORT [STD]
    LET $t: HANDLE<STRING> = ASYNC { ECHO "hi"; SLEEP 1s; RETURN "done" }
    # Do other work while the task runs; poll once it should be done.
    SLEEP 2s
    LET $m: MAP<
      state: STRING,
      ok: BOOL,
      stdout_tail: STRING,
      stderr_tail: STRING,
      truncated_bytes: INT,
      exit_code?: INT,
      result?: ANY,
      error?: STRING
    > = TASK_POLL($t)
    ASSERT_EQ $m.state "finished"
    ASSERT_EQ $m.result "done"
    LET $o: STRING = AWAIT $t
    ASSERT_EQ $o "done"
    "###
)]
fn task_poll<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    /// Task handle from ASYNC.
    task: HandleValue,
) -> DiagnosticResult<Value> {
    let entry =
        super::handlers::resolve_task_entry_by_id(task.0, &format!("TASK_POLL({})", task.0), cx)?;
    let obs = entry.observe_completion();
    let (stdout_tail, stderr_tail, dropped) = entry.snapshot_tails();
    let mut out = BTreeMap::new();
    out.insert(
        "state".to_string(),
        Value::string(if obs.running { "running" } else { "finished" }.to_string()),
    );
    out.insert("ok".to_string(), Value::bool(obs.ok));
    if !obs.running {
        out.insert("exit_code".to_string(), Value::int(obs.exit_code));
    }
    if let Some(result) = obs.result {
        out.insert("result".to_string(), result);
    }
    if !obs.error.is_empty() {
        out.insert("error".to_string(), Value::string(obs.error));
    }
    out.insert("stdout_tail".to_string(), Value::string(stdout_tail));
    out.insert("stderr_tail".to_string(), Value::string(stderr_tail));
    out.insert(
        "truncated_bytes".to_string(),
        Value::int(dropped.min(i64::MAX as u64) as i64),
    );
    Ok(Value::map(out))
}

fn meta_to_value(meta: &FuncMeta) -> Value {
    let mut map = BTreeMap::new();
    map.insert(
        FUNC_DESCRIBE_RESULT_NAME_KEY.to_string(),
        Value::string(meta.name.clone()),
    );
    map.insert(
        FUNC_DESCRIBE_RESULT_MODULE_KEY.to_string(),
        Value::string(meta.module.clone()),
    );
    map.insert(
        FUNC_DESCRIBE_RESULT_KIND_KEY.to_string(),
        Value::string(meta.kind.label().to_string()),
    );
    let params = match &meta.params {
        Some(params) => Value::list(
            params
                .iter()
                .map(|p| {
                    let mut entry = BTreeMap::new();
                    entry.insert(
                        FUNC_DESCRIBE_PARAM_NAME_KEY.to_string(),
                        Value::string(p.name.clone()),
                    );
                    entry.insert(
                        FUNC_DESCRIBE_PARAM_PARAM_TYPE_KEY.to_string(),
                        Value::string(
                            p.param_type
                                .as_ref()
                                .map(render_structural)
                                .unwrap_or_default(),
                        ),
                    );
                    entry.insert(
                        FUNC_DESCRIBE_PARAM_ALLOWED_KEY.to_string(),
                        Value::string(
                            p.allowed
                                .map(|values| values.join(", "))
                                .unwrap_or_default(),
                        ),
                    );
                    entry.insert(
                        FUNC_DESCRIBE_PARAM_DOCS_KEY.to_string(),
                        Value::string(String::new()),
                    );
                    entry.insert(
                        FUNC_DESCRIBE_PARAM_OPTIONAL_KEY.to_string(),
                        Value::bool(p.optional),
                    );
                    entry.insert(
                        FUNC_DESCRIBE_PARAM_OPTIONS_KEY.to_string(),
                        match p.options {
                            Some(keys) => Value::list(
                                keys.iter()
                                    .map(|key| {
                                        let mut option = BTreeMap::new();
                                        option.insert(
                                            FUNC_DESCRIBE_OPTION_NAME_KEY.to_string(),
                                            Value::string(key.name.to_string()),
                                        );
                                        option.insert(
                                            FUNC_DESCRIBE_OPTION_VALUE_TYPE_KEY.to_string(),
                                            Value::string(render_structural(&key.value)),
                                        );
                                        option.insert(
                                            FUNC_DESCRIBE_OPTION_REQUIRED_KEY.to_string(),
                                            Value::bool(key.required),
                                        );
                                        option.insert(
                                            FUNC_DESCRIBE_OPTION_DEFAULT_KEY.to_string(),
                                            Value::string(
                                                key.default.unwrap_or_default().to_string(),
                                            ),
                                        );
                                        Value::map(option)
                                    })
                                    .collect(),
                            ),
                            None => Value::string(String::new()),
                        },
                    );
                    Value::map(entry)
                })
                .collect(),
        ),
        // Parameterless functions mint an empty LIST, never an empty
        // STRING: the `FUNC_DESCRIBE` return tag promises the param
        // entry record for every entry, and the boundary enforces it.
        None => Value::list(Vec::new()),
    };
    map.insert(FUNC_DESCRIBE_RESULT_PARAMS_KEY.to_string(), params);
    map.insert(
        FUNC_DESCRIBE_RESULT_RETURNS_KEY.to_string(),
        Value::string(
            meta.returns
                .as_ref()
                .map(render_structural)
                .unwrap_or_default(),
        ),
    );
    map.insert(
        FUNC_DESCRIBE_RESULT_RPN_KEY.to_string(),
        Value::bool(meta.rpn),
    );
    map.insert(
        FUNC_DESCRIBE_RESULT_SUMMARY_KEY.to_string(),
        Value::string(meta.summary.to_string()),
    );
    Value::map(map)
}

/// One named record schema: a shape host functions produce and scripts
/// bind by name (`LET $s: SSH_SESSION_INFO`). Travels with its module
/// so schemas register exactly when their producer does.
#[derive(Debug, Clone)]
pub struct RecordSchema {
    pub name: &'static str,
    pub fields: std::sync::Arc<[Field]>,
}

/// One closed string set exported as a script-visible type: the
/// module name plus this entry name resolve to the literal union
/// over `variants` (typically an `OxDockLiteralEnum` enum's
/// `VARIANTS`, registered through `HostModule::with_literal_type`).
#[derive(Clone)]
pub struct LiteralTypeEntry {
    pub name: &'static str,
    pub variants: &'static [&'static str],
}

/// One host library: functions and types registered under a single module
/// name. `Engine::register_module` stages these; runs expose them as
/// `MODULE::NAME` calls with `MODULE` provenance on every entry.
#[derive(Clone)]
pub struct HostModule<P: ProcessManager> {
    pub name: String,
    pub funcs: Vec<HostRegistration<P>>,
    pub types: Vec<&'static TypeDescriptor>,
    pub record_schemas: Vec<RecordSchema>,
    pub literal_types: Vec<LiteralTypeEntry>,
    /// Shared module state (endpoint registries and the like), stashed
    /// at registration and reachable from bodies through
    /// `StepCtx::module_state`. Lets every entry stay `#[oxdock_func]`:
    /// the macro only generates closers-over-nothing, so state that
    /// cannot ride in a value travels here instead of a hand-built
    /// closure. Prefer `.with_state(...)` over spelling this field.
    pub states: Vec<ModuleState>,
}

/// One shared state object traveling with its module. Keyed by the
/// owning module name plus the value type at registration, so two
/// modules sharing one state type never collide.
#[derive(Clone)]
pub struct ModuleState {
    id: std::any::TypeId,
    state: std::sync::Arc<dyn std::any::Any + Send + Sync>,
}

/// A pre-run steps inspection: pure function of the parsed steps,
///
/// shared so the struct field stays under the complexity lint.
pub type PreRunInspector = dyn Fn(&[Step]) -> DiagnosticResult<()> + Send + Sync;

/// A pre-run check riding in a module's `states`: the runner executes
/// every staged check against the parsed steps before the first step
/// runs, so unmapped services fail fast with zero side effects. Modules
/// attach one with `.with_state(Arc::new(check))`; the runner discovers
/// them by type, so no struct field or plugin knowledge is needed here.
#[derive(Clone)]
pub struct PreRunCheck {
    check: Arc<PreRunInspector>,
}

impl PreRunCheck {
    /// Wrap a steps inspector as a pre-run check.
    pub fn new(check: impl Fn(&[Step]) -> DiagnosticResult<()> + Send + Sync + 'static) -> Self {
        Self {
            check: Arc::new(check),
        }
    }

    /// Run the inspection: `Ok` lets execution start.
    pub fn run(&self, steps: &[Step]) -> DiagnosticResult<()> {
        (self.check)(steps)
    }
}

impl<P: ProcessManager> HostModule<P> {
    /// Attach shared state for bodies to fetch with
    /// `cx.module_state::<T>("MODULE")`. Chainable, like registration.
    pub fn with_state<T: Send + Sync + 'static>(mut self, state: std::sync::Arc<T>) -> Self {
        self.states.push(ModuleState {
            id: std::any::TypeId::of::<T>(),
            state,
        });
        self
    }

    /// Start a module with empty collections: name first, then the
    /// `funcs`/`types` fields or the chainable `with_state` /
    /// `with_literal_type` builders. Prefer this over spelling every
    /// collection in a struct literal.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            funcs: Vec::new(),
            types: Vec::new(),
            record_schemas: Vec::new(),
            literal_types: Vec::new(),
            states: Vec::new(),
        }
    }

    /// Export a Rust enum's closed literal set as a script-visible
    /// type under `name` (`MODULE::name` qualified, or bare after
    /// importing the module). Chainable, like registration. An enum
    /// with no variants is a programmer error and panics, like
    /// duplicate host type registration.
    pub fn with_literal_type<E: OxDockLiteralEnum>(mut self, name: &'static str) -> Self {
        assert!(
            !E::VARIANTS.is_empty(),
            "literal type `{name}` needs at least one variant"
        );
        self.literal_types.push(LiteralTypeEntry {
            name,
            variants: E::VARIANTS,
        });
        self
    }

    /// Run every staged [`PreRunCheck`] against already-parsed steps.
    /// The runner calls this before the first step executes; the first
    /// failing check aborts the run with no side effects.
    pub fn check_pre_run(&self, steps: &[Step]) -> DiagnosticResult<()> {
        for state in &self.states {
            if let Some(check) = state.state.downcast_ref::<PreRunCheck>() {
                check.run(steps)?;
            }
        }
        Ok(())
    }
}

/// Single owner for host-module name gating: non-empty, no `::`.
/// Both staging (`Engine`) and live (`ExecState`) registration run here,
/// so function-only modules cannot bypass the check.
pub(crate) fn check_module_name(name: &str) {
    if name.is_empty() {
        panic!("module name must be non-empty");
    }
    if name.contains(MODULE_SEPARATOR) {
        panic!("module name `{name}` must not contain `{MODULE_SEPARATOR}`");
    }
}

/// Single owner for one host module's parse-table entry: the set of
/// base function names the parser accepts for `MODULE::FUNC`. Kept here
/// so `Engine::module_table` and `ExecState::register_module` cannot
/// drift; type-only modules yield an empty set but still register
/// their name.
pub(crate) fn module_table_funcs<P: ProcessManager>(
    module: &HostModule<P>,
) -> oxdock_parser::ModuleFuncs {
    let mut func_names = HashSet::new();
    for registration in &module.funcs {
        let name = match registration {
            HostRegistration::Stateful { name, .. } => name,
            HostRegistration::Pure { name, .. } => name,
            HostRegistration::Both { name, .. } => name,
        };
        func_names.insert(name.clone());
    }
    oxdock_parser::ModuleFuncs { func_names }
}

/// Single owner for applying one [`HostModule`] to live registries:
/// functions, host types/schemas, and shared states. Staging validation
/// replays every staged module through here into throwaway registries;
/// live registration runs the new module through here once.
pub(crate) fn apply_host_module<P: ProcessManager>(
    functions: &mut FunctionRegistry<P>,
    type_env: &mut super::state::TypeSnapshot,
    states: &mut std::collections::HashMap<
        (String, std::any::TypeId),
        std::sync::Arc<dyn std::any::Any + Send + Sync>,
    >,
    module: &HostModule<P>,
) {
    for registration in &module.funcs {
        match registration {
            HostRegistration::Stateful { name, meta, func } => {
                functions.register_host(
                    &module.name,
                    name.clone(),
                    meta.clone(),
                    std::sync::Arc::clone(func),
                );
            }
            HostRegistration::Pure { name, meta, func } => {
                functions.register_pure_host(
                    &module.name,
                    name.clone(),
                    meta.clone(),
                    std::sync::Arc::clone(func),
                );
            }
            HostRegistration::Both {
                name,
                meta,
                func,
                template,
            } => {
                functions.register_both_host(
                    &module.name,
                    name.clone(),
                    meta.clone(),
                    std::sync::Arc::clone(func),
                    std::sync::Arc::clone(template),
                );
            }
        }
    }
    for descriptor in &module.types {
        type_env.insert_host_type(&module.name, descriptor.name, TypeTag::Custom(descriptor));
    }
    for schema in &module.record_schemas {
        type_env.insert_host_type(
            &module.name,
            schema.name,
            TypeTag::Record(schema.fields.clone(), false),
        );
    }
    for entry in &module.literal_types {
        // Hand-built entries bypass `with_literal_type`, so the
        // closed set stays non-empty on this path too.
        assert!(
            !entry.variants.is_empty(),
            "literal type `{}` in module `{}` needs at least one variant",
            entry.name,
            module.name
        );
        type_env.insert_host_type(
            &module.name,
            entry.name,
            TypeTag::literal_union(
                entry
                    .variants
                    .iter()
                    .map(|variant| (*variant).to_string())
                    .collect(),
            ),
        );
    }
    for state in &module.states {
        states.insert(
            (module.name.clone(), state.id),
            std::sync::Arc::clone(&state.state),
        );
    }
}

/// Synthetic metadata for `INSPECT`: a dedicated AST/RPN node
/// taking a variable, never a registry entry, so introspection
/// cannot read it from the registry like every other function.
/// Single owner for the virtual entry: `FUNCTIONS()` and
/// `FUNC_DESCRIBE()` project from here instead of restating the
/// literal, so the two surfaces cannot drift. A free function
/// (not an `ExecState` method): the entry depends on no run state,
/// so one definition serves every `P: ProcessManager`.
fn inspect_virtual_meta() -> FuncMeta {
    FuncMeta {
        name: KEYWORD_INSPECT.to_string(),
        module: STD_MODULE_NAME.to_string(),
        kind: FuncKind::HostCtx,
        params: None,
        returns: Some(TypeTag::Map),
        rpn: false,
        summary: "Inspect a variable binding.",
        docs: "INSPECT($var): dedicated AST node taking a variable, not a value.",
        examples: &[],
    }
}

impl<P: ProcessManager> ExecState<P> {
    /// Register one [`HostModule`]: every function becomes callable as
    /// `MODULE::NAME`, every type joins the run's name directory.
    pub fn register_module(&mut self, module: HostModule<P>) {
        check_module_name(&module.name);
        let entry = module_table_funcs(&module);
        self.module_table
            .modules
            .insert(module.name.clone(), Some(entry));
        apply_host_module(
            &mut self.functions,
            &mut self.type_env,
            &mut self.module_states,
            &module,
        );
    }

    /// All visible functions: natives plus hosts plus current DSL definitions.
    /// N2 retention sourcing: script entries keep their registry
    /// slot (the registry is the executed set: only defined-and-live
    /// entries list, never not-yet-defined or scope-exited ones),
    /// but their params/returns project from the verified bound row
    /// (`verified_any_func_sig`: executed imports plus return proof,
    /// any level). Misses keep the registry meta, so output is
    /// byte-identical wherever retention has nothing bound to say.
    pub fn list_functions(&self) -> Vec<FuncMeta> {
        let mut out: Vec<FuncMeta> = self.functions.entries_metas().into_iter().collect();
        for meta in out.iter_mut() {
            if let Some((params, returns)) = self.retention_script_sig(&meta.name) {
                meta.params = Some(params);
                meta.returns = Some(returns);
            }
        }
        if !out.iter().any(|m| m.name == KEYWORD_INSPECT) {
            out.push(inspect_virtual_meta());
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Retention-sourced bound payload for one live script entry:
    /// joins the registry's executed set (presence plus definition
    /// site) with the bound retention table through the N2 verified
    /// gate, and projects params/returns through the single
    /// `script_func_params` owner. Returns only the override payload
    /// (never a `FuncMeta`), so `list_functions` mutates each entry
    /// in place and `describe_function` clones at most once. `None`
    /// for native/host entries, skipped nested rows, and unready
    /// caches: callers keep the registry meta there.
    fn retention_script_sig(&self, qualified: &str) -> Option<(Vec<FuncParam>, TypeTag)> {
        let (bare, module, site) = self.functions.script_def_info(qualified)?;
        let unit = super::import::unit_key(module.as_deref());
        let sig =
            self.closure
                .verified_any_func_sig(unit, &self.executed_import_sites, &bare, site)?;
        Some((
            FunctionRegistry::<P>::script_func_params(&sig.params),
            sig.return_tag.clone(),
        ))
    }

    /// Describe one function by name, or `None` when unknown.
    /// Script entries describe from the same retention payload as
    /// `list_functions`, so the two surfaces can never disagree;
    /// registry presence stays the executed-set gate.
    pub fn describe_function(&self, name: &str) -> Option<Value> {
        if let Some(meta) = self.functions.meta(name) {
            if let Some((params, returns)) = self.retention_script_sig(name) {
                let mut owned = (*meta).clone();
                owned.params = Some(params);
                owned.returns = Some(returns);
                return Some(meta_to_value(&owned));
            }
            return Some(meta_to_value(&meta));
        }
        // Virtual entry (`inspect_virtual_meta` above): `INSPECT`
        // is a dedicated AST node, never a registry entry.
        if name == KEYWORD_INSPECT {
            return Some(meta_to_value(&inspect_virtual_meta()));
        }
        None
    }

    /// Shared snapshot of every registered pure function for
    /// placeholder and host driven expansion. Public so host crates
    /// resolve calls through the live registry instead of hardcoding
    /// module or function names. Cloning the `Arc` never copies the map.
    pub fn pure_function_table(&self) -> Arc<PureTable> {
        self.functions.pure_shared()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_resolver_dispatches_table_entries() {
        // Single dispatch implementation for every expansion path:
        // known names route to the entry, unknown names fail with
        // the sorted known-functions listing.
        let echo: PureFn = Arc::new(|args| {
            args.into_iter().next().ok_or_else(|| {
                Diagnostic::new(
                    "test.echo.arity",
                    "ECHO needs 1 arg".to_string(),
                    Diagnostic::make_fields(&[]),
                )
            })
        });
        let mut entries = HashMap::new();
        entries.insert("ECHO".to_string(), echo);
        let mut table = PureTable::new();
        table.insert("T".to_string(), entries);
        let resolve = placeholder_resolver(Arc::new(table));
        let out = resolve("T", "ECHO", vec![Value::string("hi".to_string())]).expect("dispatch");
        assert_eq!(out.as_str().expect("string"), "hi");
        let err = format!(
            "{:#}",
            resolve("T", "NOPE", vec![]).expect_err("unknown must fail")
        );
        assert!(
            err.contains("unknown placeholder function `T::NOPE`"),
            "names the call: {err}"
        );
        assert!(
            err.contains("known functions: T::ECHO"),
            "lists known names: {err}"
        );
    }

    #[test]
    fn compile_info_reports_captured_build_map() {
        let info = compile_info().expect("compile info builds");
        let entries = info.as_map().expect("compile info is a map");
        for key in [
            COMPILE_INFO_VERSION_KEY,
            COMPILE_INFO_TARGET_KEY,
            COMPILE_INFO_HOST_KEY,
            COMPILE_INFO_PROFILE_KEY,
            COMPILE_INFO_OPT_LEVEL_KEY,
            COMPILE_INFO_DEBUG_KEY,
            COMPILE_INFO_RUSTFLAGS_KEY,
            COMPILE_INFO_FEATURES_KEY,
            COMPILE_INFO_TARGET_FEATURES_KEY,
            COMPILE_INFO_CRT_STATIC_KEY,
        ] {
            assert!(
                entries.contains_key(key),
                "compile info must carry {key}: {entries:?}"
            );
        }
        let target = entries[COMPILE_INFO_TARGET_KEY]
            .as_str()
            .expect("target is a string");
        assert!(
            target.contains('-'),
            "target triple captured at build time: {target}"
        );
        assert_eq!(
            entries[COMPILE_INFO_VERSION_KEY].as_str(),
            Some(env!("CARGO_PKG_VERSION")),
            "version is the package version"
        );
        assert!(
            entries[COMPILE_INFO_RUSTFLAGS_KEY].as_list().is_some(),
            "rustflags is a list"
        );
        assert!(
            entries[COMPILE_INFO_FEATURES_KEY].as_list().is_some(),
            "features is a list"
        );
        assert!(
            entries[COMPILE_INFO_TARGET_FEATURES_KEY]
                .as_list()
                .is_some(),
            "target_features is a list"
        );
        assert!(
            entries[COMPILE_INFO_CRT_STATIC_KEY].as_bool().is_some(),
            "crt_static is a bool"
        );
        assert!(
            entries[COMPILE_INFO_DEBUG_KEY].as_bool().is_some(),
            "debug is a bool"
        );
        // The declared Record schema names every key the map
        // carries, in build order, with the types the map holds:
        // scripts bind against this shape, never a bare MAP<ANY>.
        let fields = compile_info_fields();
        assert_eq!(fields.len(), entries.len(), "schema covers every key");
        for field in fields.iter() {
            assert!(
                entries.contains_key(&field.name),
                "schema field {} must be built: {entries:?}",
                field.name
            );
        }
        assert_eq!(fields[0].name, COMPILE_INFO_VERSION_KEY);
        assert!(matches!(fields[0].ty, TypeTag::String));
        assert!(matches!(&fields[5].ty, TypeTag::Bool));
        assert!(matches!(&fields[6].ty, TypeTag::ListOf(_)));
        assert!(matches!(&fields[9].ty, TypeTag::Bool));
        // The same schema is exported as the named STD record
        // type scripts bind (`LET $info: COMPILE_INFO = ...`):
        // the seeded snapshot carries it under STD.
        let snapshot = TypeSnapshot::new();
        let registered = snapshot
            .host_modules
            .get(STD_MODULE_NAME)
            .and_then(|module| module.types.get(COMPILE_INFO_TYPE_NAME))
            .expect("STD seeds the COMPILE_INFO record type");
        assert!(
            matches!(&registered.tag, TypeTag::Record(seeded, false) if seeded.len() == fields.len()),
            "seeded COMPILE_INFO type must carry the builtin schema: {:?}",
            registered.tag
        );
    }

    /// Expand `input` through the single streaming placeholder
    /// resolver backed by a pure-writer scanner: the migrated
    /// contract for every `StreamingExpand` policy pin.
    fn expand_streaming(
        overrides: &[(&str, &str)],
        env: &[(&str, &str)],
        vars: &[(&str, Value)],
        calls: Option<TemplateCallResolver>,
        input: &str,
    ) -> DiagnosticResult<String> {
        let overrides: HashMap<String, String> = overrides
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let env: HashMap<String, String> = env
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let vars: HashMap<String, Value> = vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect();
        let raw = streaming_placeholder_resolver(StreamingResolveInput {
            overrides,
            env,
            vars,
            calls,
        });
        let expander = oxdock_process::StreamingExpand::writer(
            oxdock_process::TemplateDelimiters::default(),
            raw,
        );
        expander.expand_string(input)
    }

    /// Uppercase `T::SHOUT` resolver for placeholder call tests.
    fn shout_resolver() -> TemplateCallResolver {
        Arc::new(|module, func, args| {
            if module == "T" && func == "SHOUT" && args.len() == 1 {
                let s = args[0].as_str().ok_or_else(|| {
                    Diagnostic::new(
                        "test.expand.shout_type",
                        "SHOUT expects a string".to_string(),
                        Diagnostic::make_fields(&[]),
                    )
                })?;
                return Ok(Value::string(s.to_uppercase()));
            }
            Err(Diagnostic::new(
                "test.expand.unknown_function",
                format!("unknown placeholder function '{module}::{func}'"),
                Diagnostic::make_fields(&[]),
            ))
        })
    }

    #[test]
    fn streaming_override_precedence() {
        let out = expand_streaming(
            &[("KEY", "override")],
            &[("KEY", "envval")],
            &[],
            None,
            "{{ env:KEY }}",
        )
        .unwrap();
        assert_eq!(out, "override");
    }

    #[test]
    fn streaming_override_with_namespace() {
        let out = expand_streaming(
            &[("CRATE", "override")],
            &[("CRATE", "envval")],
            &[],
            None,
            "{{ env:CRATE }}",
        )
        .unwrap();
        assert_eq!(out, "override");
    }

    #[test]
    fn streaming_override_raw_key_match() {
        let out = expand_streaming(
            &[("env:CRATE", "override")],
            &[("CRATE", "envval")],
            &[],
            None,
            "{{ env:CRATE }}",
        )
        .unwrap();
        assert_eq!(out, "override");
    }

    #[test]
    fn streaming_spaced_env_name_resolves_trimmed() {
        let out = expand_streaming(&[], &[("FOO", "bar")], &[], None, "{{ env: FOO }}").unwrap();
        assert_eq!(out, "bar");
    }

    #[test]
    fn streaming_empty_env_names_bail() {
        for text in ["{{ env: }}", "{{ script_env: }}", "{{ script_env:   }}"] {
            let result = expand_streaming(&[], &[], &[], None, text);
            assert!(result.is_err(), "{text:?} must fail");
        }
    }

    #[test]
    fn streaming_missing_env_var_errors() {
        let err =
            expand_streaming(&[], &[], &[], None, "{{ env:MISSING }}").expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.undefined_env_var");
        assert!(err.to_string().contains("UNDEFINED") || err.to_string().contains("MISSING"));
    }

    #[test]
    fn streaming_missing_script_var_errors() {
        let err =
            expand_streaming(&[], &[], &[], None, "{{ $undefined_var }}").expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.undefined_script_var");
        assert!(err.to_string().contains("$undefined_var"));
    }

    #[test]
    fn streaming_missing_key_in_map_errors() {
        let cfg = Value::map(std::collections::BTreeMap::from([(
            "server".to_string(),
            Value::map(std::collections::BTreeMap::from([(
                "port".to_string(),
                Value::int(8080),
            )])),
        )]));
        let err = expand_streaming(&[], &[], &[("cfg", cfg)], None, "{{ $cfg.missing_key }}")
            .expect_err("must fail");
        assert!(err.to_string().contains("missing_key"));
    }

    #[test]
    fn streaming_out_of_bounds_index_errors() {
        let arr = Value::list(vec![Value::string("a".to_string())]);
        let err = expand_streaming(&[], &[], &[("arr", arr)], None, "{{ $arr.5 }}")
            .expect_err("must fail");
        assert!(err.to_string().contains("index 5 out of bounds"));
    }

    #[test]
    fn streaming_type_mismatch_navigation_errors() {
        let name = Value::string("alice".to_string());
        let err = expand_streaming(&[], &[], &[("name", name)], None, "{{ $name.sub_field }}")
            .expect_err("must fail");
        assert!(
            err.to_string()
                .contains("cannot access property 'sub_field' on primitive")
        );
    }

    #[test]
    fn streaming_unprefixed_identifier_errors() {
        let err = expand_streaming(&[], &[], &[], None, "{{ bare_word }}").expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.missing_step_override");
    }

    #[test]
    fn streaming_script_var_does_not_fall_back_to_env() {
        let err = expand_streaming(&[], &[("WHO", "from-env")], &[], None, "{{ $WHO }}")
            .expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.undefined_script_var");
        assert!(err.to_string().contains("did you mean 'env:WHO'"));
    }

    #[test]
    fn streaming_env_var_does_not_fall_back_to_vars() {
        let host = Value::string("from-var".to_string());
        let err = expand_streaming(&[], &[], &[("HOST", host)], None, "{{ env:HOST }}")
            .expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.undefined_env_var");
        assert!(err.to_string().contains("did you mean '$HOST'"));
    }

    #[test]
    fn streaming_step_override_does_not_fall_back_to_vars() {
        let port = Value::int(8080);
        let err = expand_streaming(&[], &[], &[("PORT", port)], None, "{{ PORT }}")
            .expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.missing_step_override");
        assert!(err.to_string().contains("did you mean '$PORT'"));
    }

    #[test]
    fn streaming_env_prefix_isolated_from_script_vars() {
        let mode = Value::string("dev".to_string());
        let err = expand_streaming(&[], &[], &[("MODE", mode)], None, "{{ env:MODE }}")
            .expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.undefined_env_var");
        assert!(err.to_string().contains("did you mean '$MODE'"));
    }

    #[test]
    fn streaming_dollar_prefix_isolated_from_env() {
        let err = expand_streaming(&[], &[("PORT", "3000")], &[], None, "{{ $PORT }}")
            .expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.undefined_script_var");
        assert!(err.to_string().contains("did you mean 'env:PORT'"));
    }

    #[test]
    fn streaming_empty_placeholder_errors() {
        let err = expand_streaming(&[], &[], &[], None, "{{ }}").expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.invalid_placeholder_format");
    }

    #[test]
    fn streaming_malformed_symbol_placeholder_errors() {
        let err = expand_streaming(&[], &[], &[], None, "{{ @invalid! }}").expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.invalid_placeholder_format");
    }

    #[test]
    fn streaming_bare_call_head_fails_as_invalid_placeholder() {
        let err = expand_streaming(&[], &[], &[], None, "{{ FOO() }}").expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.invalid_placeholder_format");
    }

    #[test]
    fn streaming_malformed_qualified_placeholders_fail_closed() {
        for bad in ["{{ $LIB::M. }}", "{{ $LIB::M.bad-seg }}", "{{ $LIB:: }}"] {
            let err = expand_streaming(&[], &[], &[], None, bad).expect_err("must fail");
            assert_eq!(err.key(), "proc.expand.invalid_placeholder_format", "{bad}");
        }
    }

    #[test]
    fn streaming_resolver_rides_lower_placeholder() {
        // Single-binder pin: the streaming resolver classifies once
        // through `lower_placeholder`, so every bound shape preserves
        // the streaming `proc.expand.*` contract with no second
        // scan and no re-split of call args.
        // `env:` miss errors (never reads empty on this path).
        let err =
            expand_streaming(&[], &[], &[], None, "{{ env:MISSING }}").expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.undefined_env_var");
        // `script_env:` rejects on this path (inline reads it; streaming stays invalid).
        let err = expand_streaming(&[], &[("ONLY", "x")], &[], None, "{{ script_env:ONLY }}")
            .expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.invalid_placeholder_format");
        // Empty `script_env:` names bail like empty `env:` names.
        let err =
            expand_streaming(&[], &[], &[], None, "{{ script_env: }}").expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.undefined_env_var");
        // Call args arrive pre-split from the binder: one `$who`
        // source string resolves through the vars snapshot.
        let who = Value::string("bob".to_string());
        let out = expand_streaming(
            &[],
            &[],
            &[("who", who)],
            Some(shout_resolver()),
            "{{ T::SHOUT($who) }}",
        )
        .unwrap();
        assert_eq!(out, "BOB");
        // Bare-sigil parity: identifier-only misses through the
        // override gate, dotted shapes are invalid.
        let err = expand_streaming(&[], &[], &[], None, "{{ bare_word }}").expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.missing_step_override");
        let err = expand_streaming(&[], &[], &[], None, "{{ a.b }}").expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.invalid_placeholder_format");
        // Generic invalid shapes stay invalid.
        let err = expand_streaming(&[], &[], &[], None, "{{ @invalid! }}").expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.invalid_placeholder_format");
        // Module-less call heads land as `Bare` with no arg split and
        // fail as invalid placeholders (parens fail the gate check).
        let err = expand_streaming(&[], &[], &[], None, "{{ MISSING() }}").expect_err("must fail");
        assert_eq!(err.key(), "proc.expand.invalid_placeholder_format");
    }

    #[test]
    fn streaming_call_with_var_arg() {
        let who = Value::string("bob".to_string());
        let out = expand_streaming(
            &[],
            &[],
            &[("who", who)],
            Some(shout_resolver()),
            "hi {{ T::SHOUT($who) }}!",
        )
        .unwrap();
        assert_eq!(out, "hi BOB!");
    }

    #[test]
    fn streaming_call_arg_nested_const_and_bare_stay_invalid() {
        // No `CONST` store on the streaming path: a nested
        // `$ALIAS::NAME` stays an invalid argument (the inline path
        // resolves it through the live store). Bare leaves keep the
        // streaming key while the inline path reports its own
        // `dsl.eval` key for the same shape.
        let err = expand_streaming(
            &[],
            &[],
            &[],
            Some(shout_resolver()),
            "{{ T::SHOUT({k: $A::C}) }}",
        )
        .expect_err("nested const must fail without a store");
        assert_eq!(err.key(), "proc.expand.call_arg_invalid");
        let err = expand_streaming(
            &[],
            &[],
            &[],
            Some(shout_resolver()),
            "{{ T::SHOUT(bareword) }}",
        )
        .expect_err("bare leaf must fail");
        assert_eq!(err.key(), "proc.expand.call_arg_invalid");
    }

    #[test]
    fn streaming_call_with_literal_args() {
        let out = expand_streaming(
            &[],
            &[],
            &[],
            Some(shout_resolver()),
            "{{ T::SHOUT(\"bob\") }} {{ T::SHOUT( \"ann\" ) }}",
        )
        .unwrap();
        assert_eq!(out, "BOB ANN");
    }

    #[test]
    fn streaming_call_unknown_function_fails() {
        let err = expand_streaming(
            &[],
            &[],
            &[],
            Some(shout_resolver()),
            "{{ T::NOPE(\"x\") }}",
        )
        .expect_err("must fail");
        assert_eq!(err.key(), "test.expand.unknown_function");
    }

    #[test]
    fn streaming_call_without_resolver_fails() {
        let result = expand_streaming(&[], &[], &[], None, "{{ T::SHOUT($x) }}");
        assert!(result.is_err());
        assert_eq!(
            result.expect_err("must fail").key(),
            "proc.expand.call_without_registry"
        );
    }

    #[test]
    fn bare_harvest_gate_opens_bare_name_only_when_executed() {
        // Single-owner check: bare `TYPE` harvests gate bare names
        // through `bare_type_harvest`, gated on executed sites.
        // Each bare variant opens only its own name when executed.
        use super::super::closure::{
            ImportDirective, ImportSiteId, ImportSiteSet, SitedDirective, UnitId,
        };
        let directives = vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::FileHarvest {
                    path: "lib.oxfile".to_string(),
                    alias: None,
                    funcs: Vec::new(),
                    types: vec!["TAG".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 1,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::HostTypes {
                    host: "MOD_A".to_string(),
                    alias: None,
                    types: vec!["HTAG".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(2),
                step_idx: 2,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::FileHarvest {
                    path: "lib.oxfile".to_string(),
                    alias: Some("A".to_string()),
                    funcs: Vec::new(),
                    types: vec!["TAG".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
        ];
        let mut executed = ImportSiteSet::new();
        executed.insert(ImportSiteId(0));
        assert!(
            super::super::typing::bare_harvest_executed_through_sites(
                &directives,
                &executed,
                "TAG"
            ),
            "executed bare file harvest opens its bare name"
        );
        assert!(
            !super::super::typing::bare_harvest_executed_through_sites(
                &directives,
                &executed,
                "HTAG"
            ),
            "unexecuted bare host harvest opens no bare name"
        );
        // The host variant opens its own name when executed.
        let mut executed = ImportSiteSet::new();
        executed.insert(ImportSiteId(1));
        assert!(
            super::super::typing::bare_harvest_executed_through_sites(
                &directives,
                &executed,
                "HTAG"
            ),
            "executed bare host harvest opens its bare name"
        );
        // An executed aliased harvest opens no bare name: this pins
        // `bare_type_harvest` against `type_harvest`, which would
        // project the aliased site too.
        let mut executed = ImportSiteSet::new();
        executed.insert(ImportSiteId(2));
        assert!(
            !super::super::typing::bare_harvest_executed_through_sites(
                &directives,
                &executed,
                "TAG"
            ),
            "executed aliased harvest opens no bare name"
        );
        assert!(
            !super::super::typing::bare_harvest_executed_through_sites(
                &directives,
                &ImportSiteSet::new(),
                "TAG"
            ),
            "unexecuted harvest opens no bare name"
        );
    }

    #[test]
    fn qualified_harvest_gate_opens_qualified_name_only_when_executed() {
        // Single-owner check: qualified `ALIAS::T` names gate through
        // `type_harvest`, gated on executed sites. Harvest arms share
        // one projection read, so file and host sites agree by
        // construction; full and module imports keep their own arms.
        use super::super::closure::{
            ImportDirective, ImportSiteId, ImportSiteSet, SitedDirective, UnitId,
        };
        let directives = vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::FileHarvest {
                    path: "lib.oxfile".to_string(),
                    alias: Some("A".to_string()),
                    funcs: Vec::new(),
                    types: vec!["TAG".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 1,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::HostTypes {
                    host: "MOD_A".to_string(),
                    alias: Some("H".to_string()),
                    types: vec!["HTAG".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(2),
                step_idx: 2,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::FileHarvest {
                    path: "lib.oxfile".to_string(),
                    alias: None,
                    funcs: Vec::new(),
                    types: vec!["TAG".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
        ];
        let mut executed = ImportSiteSet::new();
        executed.insert(ImportSiteId(0));
        assert!(
            super::super::typing::alias_executed_through_sites(&directives, &executed, "A", "TAG"),
            "executed aliased file harvest opens its qualified name"
        );
        assert!(
            !super::super::typing::alias_executed_through_sites(
                &directives,
                &executed,
                "H",
                "HTAG"
            ),
            "unexecuted aliased host harvest opens no qualified name"
        );
        // The host variant opens its own qualified name when executed.
        let mut executed = ImportSiteSet::new();
        executed.insert(ImportSiteId(1));
        assert!(
            super::super::typing::alias_executed_through_sites(&directives, &executed, "H", "HTAG"),
            "executed aliased host harvest opens its qualified name"
        );
        assert!(
            !super::super::typing::alias_executed_through_sites(
                &directives,
                &executed,
                "H",
                "MISSING"
            ),
            "unlisted type opens no qualified name"
        );
        // An executed bare harvest opens no qualified name: it binds
        // no alias. The aliased asserts above pin `type_harvest`
        // against `bare_type_harvest`, which projects no aliased site.
        let mut executed = ImportSiteSet::new();
        executed.insert(ImportSiteId(2));
        assert!(
            !super::super::typing::alias_executed_through_sites(&directives, &executed, "A", "TAG"),
            "executed bare harvest opens no qualified name"
        );
    }

    #[test]
    fn describe_entry_renders_union_spellings() {
        // Union params and returns render through the same structural
        // renderer every other tag uses: `FUNC_DESCRIBE` (and the generated
        // reference built on it) names the admission set, never a
        // bare word or an empty string. Built by macro, so the
        // spelling cannot drift from the members.
        let union = oxdock_parser::union_tag!(String, Pipe);
        let meta = FuncMeta {
            name: "T::F".to_string(),
            module: "T".to_string(),
            kind: FuncKind::HostPure,
            params: Some(vec![FuncParam {
                name: "text".to_string(),
                param_type: Some(union.clone()),
                allowed: None,
                docs: "",
                options: None,
                optional: false,
            }]),
            returns: Some(union),
            rpn: false,
            summary: "test-only",
            docs: "test-only",
            examples: &[],
        };
        let value = meta_to_value(&meta);
        let map = value.as_map().expect("describe value is a map");
        let params = map
            .get("params")
            .expect("params key")
            .as_list()
            .expect("params is a list");
        let first = params[0].as_map().expect("entry is a map");
        assert_eq!(
            first
                .get(FUNC_DESCRIBE_PARAM_PARAM_TYPE_KEY)
                .and_then(Value::as_str),
            Some("STRING|PIPE"),
            "param renders the set"
        );
        assert_eq!(
            map.get("returns").and_then(Value::as_str),
            Some("STRING|PIPE"),
            "returns render the set"
        );
    }

    #[test]
    fn describe_entry_renders_handle_payload() {
        // Shaped handles render structurally (HANDLE<STRING>, not
        // bare HANDLE): script ASYNC FUNC declarations surface their
        // payload through FUNC_DESCRIBE exactly as declared.
        let meta = FuncMeta {
            name: "SCRIPT::FETCH".to_string(),
            module: "SCRIPT".to_string(),
            kind: FuncKind::Script,
            params: Some(vec![]),
            returns: Some(TypeTag::HandleOf(std::sync::Arc::new(TypeTag::String))),
            rpn: false,
            summary: "test-only",
            docs: "test-only",
            examples: &[],
        };
        let value = meta_to_value(&meta);
        let map = value.as_map().expect("describe value is a map");
        assert_eq!(
            map.get("returns").and_then(Value::as_str),
            Some("HANDLE<STRING>"),
            "returns render the payload"
        );
    }

    #[test]
    fn describe_entry_carries_optional_flag() {
        // The `optional` key on params entries is the machine-readable
        // half of the `?` rendering: pin both values through the same
        // builder the runtime serves, not through prose.
        let meta = FuncMeta {
            name: "T::F".to_string(),
            module: "T".to_string(),
            kind: FuncKind::HostPure,
            params: Some(vec![
                FuncParam {
                    name: "url".to_string(),
                    param_type: Some(TypeTag::String),
                    allowed: None,
                    docs: "",
                    options: None,
                    optional: false,
                },
                FuncParam {
                    name: "options".to_string(),
                    param_type: Some(TypeTag::Map),
                    allowed: None,
                    docs: "",
                    options: None,
                    optional: true,
                },
            ]),
            returns: Some(TypeTag::String),
            rpn: false,
            summary: "test-only",
            docs: "test-only",
            examples: &[],
        };
        let value = meta_to_value(&meta);
        let map = value.as_map().expect("describe value is a map");
        let params = map
            .get("params")
            .expect("params key")
            .as_list()
            .expect("params is a list");
        assert_eq!(params.len(), 2);
        let first = params[0].as_map().expect("entry is a map");
        let second = params[1].as_map().expect("entry is a map");
        assert_eq!(
            first
                .get(FUNC_DESCRIBE_PARAM_OPTIONAL_KEY)
                .and_then(Value::as_bool),
            Some(false),
            "required param must read false"
        );
        assert_eq!(
            second
                .get(FUNC_DESCRIBE_PARAM_OPTIONAL_KEY)
                .and_then(Value::as_bool),
            Some(true),
            "omittable param must read true"
        );
    }

    #[test]
    fn template_twins_mirror_string_paths_and_refuse_pipes() {
        // Every template twin answers strings through the shared pump
        // semantics and refuses pipes naming the step IO they need:
        // placeholder evaluation carries no step context to pump
        // through. Table-driven so a twinless mirror op fails here
        // naming it.
        let pipe = Value::pipe_fresh();
        type TwinCase = (&'static str, Box<dyn Fn() -> DiagnosticResult<Value>>);
        let cases: Vec<TwinCase> = vec![
            (
                "TEXT_TRIM",
                Box::new(|| text_trim_string(Value::string("  hello  ".to_string()))),
            ),
            (
                "TEXT_TRIM_PREFIX",
                Box::new(|| {
                    text_trim_prefix_string(Value::string("v1".to_string()), "v".to_string())
                }),
            ),
            (
                "TEXT_TRIM_SUFFIX",
                Box::new(|| {
                    text_trim_suffix_string(Value::string("a.gz".to_string()), "x".to_string())
                }),
            ),
            (
                "TEXT_TO_UPPER",
                Box::new(|| text_to_upper_string(Value::string("hi".to_string()))),
            ),
            (
                "TEXT_TO_LOWER",
                Box::new(|| text_to_lower_string(Value::string("HI".to_string()))),
            ),
            (
                "TEXT_REPLACE",
                Box::new(|| {
                    text_replace_string(
                        Value::string("ab".to_string()),
                        "b".to_string(),
                        "c".to_string(),
                    )
                }),
            ),
            (
                "TEXT_REPLACE_REGEX",
                Box::new(|| {
                    text_replace_regex_string(
                        Value::string("ab".to_string()),
                        "b".to_string(),
                        "c".to_string(),
                    )
                }),
            ),
        ];
        assert_eq!(cases.len(), 7, "every mirror op needs a twin row");
        for (name, run) in &cases {
            let value = run().unwrap_or_else(|e| panic!("{name} twin must answer strings: {e:#}"));
            assert!(
                value.as_str().is_some(),
                "{name} twin must answer STRING, got {}",
                value.type_name()
            );
        }
        assert_eq!(
            text_trim_string(Value::string("  hello  ".to_string()))
                .expect("trim twin")
                .as_str(),
            Some("hello")
        );
        // Pipes refuse through the shared message on every twin.
        let pipe_cases: Vec<(&str, DiagnosticResult<Value>)> = vec![
            ("TEXT_TRIM", text_trim_string(pipe.clone())),
            (
                "TEXT_TRIM_PREFIX",
                text_trim_prefix_string(pipe.clone(), "v".to_string()),
            ),
            (
                "TEXT_TRIM_SUFFIX",
                text_trim_suffix_string(pipe.clone(), ".gz".to_string()),
            ),
            ("TEXT_TO_UPPER", text_to_upper_string(pipe.clone())),
            ("TEXT_TO_LOWER", text_to_lower_string(pipe.clone())),
            (
                "TEXT_REPLACE",
                text_replace_string(pipe.clone(), "a".to_string(), "b".to_string()),
            ),
            (
                "TEXT_REPLACE_REGEX",
                text_replace_regex_string(pipe.clone(), "a".to_string(), "b".to_string()),
            ),
        ];
        for (name, result) in pipe_cases {
            let err = result.expect_err(&format!("{name} twin must refuse PIPE"));
            assert!(
                format!("{err:#}").contains("step IO"),
                "{name} refusal names the missing context: {err:#}"
            );
        }
    }

    #[test]
    fn shell_words_join_split_round_trip() {
        // Join and split are absolute inverses on the word side: the
        // joiner quotes through `shell-words`, the splitter parses the
        // same syntax, so every adversarial word survives the round trip.
        let words = vec![
            "gh".to_string(),
            "issue".to_string(),
            "comment".to_string(),
            "with spaces".to_string(),
            "it's".to_string(),
            "say \"hi\"".to_string(),
            "$HOME".to_string(),
            "$(whoami)".to_string(),
            "C:\\path\\to".to_string(),
            "naïve café".to_string(),
            "".to_string(),
        ];
        let joined = shell_words::join(&words);
        let back = shell_words::split(&joined).expect("join output must parse");
        assert_eq!(back, words);
        assert!(shell_words::split("unbalanced \"quote").is_err());
    }

    /// Fake module graph for the shared forward walk: export lists,
    /// per-file alias targets, and per-file bindings set directly,
    /// so every chase branch pins without files or execution.
    struct FakeView {
        exports: HashMap<String, Vec<String>>,
        targets: HashMap<String, AliasTargets>,
        bindings: HashMap<String, HashMap<String, bool>>,
    }

    impl ModuleGraphView for FakeView {
        fn const_exports(&self, file: &str) -> Option<&[String]> {
            self.exports.get(file).map(Vec::as_slice)
        }

        fn alias_targets(&self, file: &str) -> AliasTargets {
            self.targets.get(file).cloned().unwrap_or_default()
        }

        fn binding(&self, file: &str, name: &str) -> BindingPresence {
            match self.bindings.get(file).and_then(|names| names.get(name)) {
                Some(true) => BindingPresence::Const,
                Some(false) => BindingPresence::Let,
                None => BindingPresence::Absent,
            }
        }
    }

    fn fake_targets(pairs: &[(&str, &str)]) -> AliasTargets {
        let mut targets = AliasTargets::new();
        for (alias, file) in pairs {
            targets
                .entry((*alias).to_string())
                .or_default()
                .push(AliasTarget {
                    file: Some((*file).to_string()),
                    host: None,
                    guard: None,
                    allowed: None,
                });
        }
        targets
    }

    fn os_guard(os: &str) -> GuardExpr {
        GuardExpr::Predicate(oxdock_parser::Guard::Attr {
            ns: oxdock_parser::Ns::Os,
            key: None,
            val: Some(os.to_string()),
        })
    }

    #[test]
    fn chase_resolves_bare_and_single_forward() {
        // Bare entries terminate in place; one forward hop lands on
        // the defining file; chains compose hop by hop.
        let mut view = FakeView {
            exports: HashMap::from([
                ("a".to_string(), vec!["N".to_string()]),
                ("b".to_string(), vec!["A::N".to_string()]),
                ("c".to_string(), vec!["B::N".to_string()]),
            ]),
            targets: HashMap::from([
                ("u".to_string(), fake_targets(&[("B", "b")])),
                ("b".to_string(), fake_targets(&[("A", "a")])),
                ("c".to_string(), fake_targets(&[("B", "b")])),
            ]),
            bindings: HashMap::new(),
        };
        assert_eq!(
            chase_const_forward(&view, "a", "N", "U::N").expect("bare"),
            vec!["a".to_string()]
        );
        assert_eq!(
            chase_const_forward(&view, "b", "N", "U::N").expect("forward"),
            vec!["a".to_string()]
        );
        view.targets
            .insert("u".to_string(), fake_targets(&[("C", "c")]));
        assert_eq!(
            chase_const_forward(&view, "c", "N", "U::N").expect("chain"),
            vec!["a".to_string()]
        );
    }

    #[test]
    fn chase_prefers_bare_over_forwards() {
        // A local bare definition shadows forwards of the same base:
        // the file answers for its own binding.
        let view = FakeView {
            exports: HashMap::from([("b".to_string(), vec!["N".to_string(), "A::N".to_string()])]),
            targets: HashMap::from([("b".to_string(), fake_targets(&[("A", "a")]))]),
            bindings: HashMap::new(),
        };
        assert_eq!(
            chase_const_forward(&view, "b", "N", "U::N").expect("bare wins"),
            vec!["b".to_string()]
        );
    }

    #[test]
    fn chase_rejects_split_forwards() {
        // Two forwards of one base in one file fail instead of
        // picking one.
        let view = FakeView {
            exports: HashMap::from([(
                "b".to_string(),
                vec!["A::N".to_string(), "C::N".to_string()],
            )]),
            targets: HashMap::new(),
            bindings: HashMap::new(),
        };
        let err = format!(
            "{}",
            chase_const_forward(&view, "b", "N", "U::N").expect_err("split must fail")
        );
        assert!(err.contains("ambiguous CONST `U::N`"), "{err}");
        assert!(err.contains("A::N") && err.contains("C::N"), "{err}");
    }

    #[test]
    fn chase_names_broken_link_detail() {
        // A hop landing nowhere names the break: missing binding,
        // unexported CONST, or LET terminal each render distinctly.
        let view = FakeView {
            exports: HashMap::from([
                ("b".to_string(), vec!["A::M".to_string()]),
                ("c".to_string(), vec!["A::P".to_string()]),
                ("d".to_string(), vec!["A::Q".to_string()]),
                ("a".to_string(), Vec::new()),
            ]),
            targets: HashMap::from([
                ("b".to_string(), fake_targets(&[("A", "a")])),
                ("c".to_string(), fake_targets(&[("A", "a")])),
                ("d".to_string(), fake_targets(&[("A", "a")])),
            ]),
            bindings: HashMap::from([(
                "a".to_string(),
                HashMap::from([("P".to_string(), true), ("Q".to_string(), false)]),
            )]),
        };
        let err = format!(
            "{}",
            chase_const_forward(&view, "b", "M", "U::M").expect_err("missing must fail")
        );
        assert!(err.contains("does not resolve"), "{err}");
        assert!(err.contains("no import alias `A` exports `M`"), "{err}");
        let err = format!(
            "{}",
            chase_const_forward(&view, "c", "P", "U::P").expect_err("unexported must fail")
        );
        assert!(
            err.contains("holds `P` as CONST but does not export it"),
            "{err}"
        );
        let err = format!(
            "{}",
            chase_const_forward(&view, "d", "Q", "U::Q").expect_err("LET must fail")
        );
        assert!(
            err.contains("is a LET binding and cannot be exported"),
            "{err}"
        );
    }

    #[test]
    fn chase_rejects_cycles() {
        // Mutual forwards never resolve: the walk names the chain
        // instead of recursing forever.
        let view = FakeView {
            exports: HashMap::from([
                ("a".to_string(), vec!["B::N".to_string()]),
                ("b".to_string(), vec!["A::N".to_string()]),
            ]),
            targets: HashMap::from([
                ("a".to_string(), fake_targets(&[("B", "b")])),
                ("b".to_string(), fake_targets(&[("A", "a")])),
            ]),
            bindings: HashMap::new(),
        };
        let err = format!(
            "{}",
            chase_const_forward(&view, "a", "N", "U::N").expect_err("cycle must fail")
        );
        assert!(err.contains("re-export cycle"), "{err}");
    }

    #[test]
    fn chase_unions_disjoint_guard_branches() {
        // One forward over disjoint platform imports chases each live
        // branch to its own terminal instead of failing ambiguous.
        let mut guarded = AliasTargets::new();
        guarded.insert(
            "A".to_string(),
            vec![
                AliasTarget {
                    file: Some("lin".to_string()),
                    host: None,
                    guard: Some(os_guard("linux")),
                    allowed: None,
                },
                AliasTarget {
                    file: Some("mac".to_string()),
                    host: None,
                    guard: Some(os_guard("macos")),
                    allowed: None,
                },
            ],
        );
        let view = FakeView {
            exports: HashMap::from([
                ("b".to_string(), vec!["A::N".to_string()]),
                ("lin".to_string(), vec!["N".to_string()]),
                ("mac".to_string(), vec!["N".to_string()]),
            ]),
            targets: HashMap::from([("b".to_string(), guarded)]),
            bindings: HashMap::new(),
        };
        assert_eq!(
            chase_const_forward(&view, "b", "N", "U::N").expect("disjoint branches"),
            vec!["lin".to_string(), "mac".to_string()]
        );
    }

    #[test]
    fn holder_classification_sorts_and_rejects() {
        // Holders come back sorted; unknown aliases and overlapping
        // files report through their own variants.
        let view = FakeView {
            exports: HashMap::from([
                ("b".to_string(), vec!["N".to_string()]),
                ("c".to_string(), vec!["N".to_string()]),
            ]),
            targets: HashMap::new(),
            bindings: HashMap::new(),
        };
        let unit = fake_targets(&[("B", "b"), ("B", "c")]);
        match const_holder_files(&view, &unit, "B", "N") {
            ConstHolders::Ambiguous { .. } => {}
            other => panic!("overlapping holders must be ambiguous, got {other:?}"),
        }
        match const_holder_files(&view, &unit, "Z", "N") {
            ConstHolders::NoAlias => {}
            other => panic!("unknown alias must report NoAlias, got {other:?}"),
        }
        let unit = fake_targets(&[("B", "b")]);
        match const_holder_files(&view, &unit, "B", "N") {
            ConstHolders::Found(files) => assert_eq!(files, vec!["b".to_string()]),
            other => panic!("single holder must be found, got {other:?}"),
        }
    }

    fn test_script_body() -> Arc<[super::super::type_binder::BoundStep]> {
        let raw = crate::parse_script("RETURN 1").expect("test body parses");
        Arc::from(super::super::type_binder::lower_bound_steps(
            &raw,
            &[],
            false,
        ))
    }

    fn test_shared_def(bound_body: Arc<[super::super::type_binder::BoundStep]>) -> SharedFuncDef {
        SharedFuncDef::new(FuncDefData {
            params: Vec::new(),
            return_type: TypeTag::Void,
            return_spelling: "VOID".to_string(),
            is_async: false,
            bound_body,
            site: DefSite::unknown(),
            module: None,
            def_jail: None,
        })
    }

    #[test]
    fn registry_get_shares_script_def_by_pointer() {
        // Per-call dispatch clones the `Arc` handle, never the step
        // vector: two lookups of one entry name the same payload.
        let body = test_script_body();
        let mut reg = FunctionRegistry::<DefaultProcessManager>::with_builtins();
        reg.define_script(
            "F",
            &[],
            TypeTag::Void,
            "VOID",
            false,
            Arc::clone(&body),
            None,
            None,
            DefSite::unknown(),
        )
        .expect("define test func");
        let first = reg.get("SCRIPT::F").expect("registered");
        let second = reg.get("SCRIPT::F").expect("registered");
        let (FuncBody::Script(a), FuncBody::Script(b)) = (&first.body, &second.body) else {
            panic!("script body expected");
        };
        assert!(a.ptr_eq(b), "get() must share the FuncDefData Arc");
        assert!(
            Arc::ptr_eq(&a.bound_body, &body),
            "registry must keep the registered body Arc"
        );
        assert!(
            Arc::ptr_eq(&first.meta, &second.meta),
            "get() must share the FuncMeta Arc"
        );
    }

    #[test]
    fn seal_jail_mutates_in_place_when_uniquely_owned() {
        // Unique owners seal without allocating: the payload pointer
        // is unchanged and a second seal keeps the first value.
        let mut def = test_shared_def(test_script_body());
        let before: *const FuncDefData = &*def;
        let first = (
            WorkspaceSelection::Snapshot,
            GuardedPath::new_root_from_str(".").expect("test root"),
        );
        def.seal_jail(first.clone());
        assert_eq!(def.def_jail, Some(first.clone()), "seal stores the jail");
        let after: *const FuncDefData = &*def;
        assert_eq!(before, after, "unique seal must not reallocate");
        def.seal_jail((
            WorkspaceSelection::Local,
            GuardedPath::new_root_from_str(".").expect("test root"),
        ));
        assert_eq!(def.def_jail, Some(first), "second seal is a no-op");
    }

    #[test]
    fn fork_shares_entries_and_mutation_detaches() {
        // `fork` (every `ASYNC` spawn) shares the entry map
        // allocation instead of cloning keys; a definition inside the
        // fork detaches copy-on-write, leaving the parent intact.
        let body = test_script_body();
        let mut reg = FunctionRegistry::<DefaultProcessManager>::with_builtins();
        reg.define_script(
            "A",
            &[],
            TypeTag::Void,
            "VOID",
            false,
            Arc::clone(&body),
            None,
            None,
            DefSite::unknown(),
        )
        .expect("define test func");
        reg.define_script(
            "SEALED",
            &[],
            TypeTag::Void,
            "VOID",
            false,
            Arc::clone(&body),
            None,
            Some((
                WorkspaceSelection::Snapshot,
                GuardedPath::new_root_from_str(".").expect("test root"),
            )),
            DefSite::unknown(),
        )
        .expect("define sealed test func");
        let mut forked = reg.clone();
        assert!(
            reg.shares_entries_with(&forked),
            "fork must share the entries map Arc"
        );
        // No-op seals while shared must not detach: missing keys and
        // already-sealed entries pay no copy-on-write.
        let jail = (
            WorkspaceSelection::Snapshot,
            GuardedPath::new_root_from_str(".").expect("test root"),
        );
        forked.seal_canonical_jail("NOPE::MISSING", jail.clone());
        assert!(
            reg.shares_entries_with(&forked),
            "missing-key seal must not detach the shared map"
        );
        forked.seal_canonical_jail("SCRIPT::SEALED", jail);
        assert!(
            reg.shares_entries_with(&forked),
            "already-sealed entry must not detach the shared map"
        );
        let bound_b = Arc::clone(&body);
        forked
            .define_script(
                "B",
                &[],
                TypeTag::Void,
                "VOID",
                false,
                bound_b,
                None,
                None,
                DefSite::unknown(),
            )
            .expect("define fork func");
        assert!(
            !reg.shares_entries_with(&forked),
            "fork mutation must detach copy-on-write"
        );
        assert!(
            reg.get("SCRIPT::B").is_none(),
            "parent must not observe the fork's definition"
        );
        assert!(
            forked.get("SCRIPT::B").is_some(),
            "fork keeps its own definition"
        );
        assert!(
            forked.get("SCRIPT::A").is_some(),
            "fork keeps the shared definitions"
        );
    }

    #[test]
    fn seal_jail_copies_on_write_when_shared() {
        // Shared handles detach on seal: the original keeps no jail
        // while the sealed handle gains one, and the step vector
        // stays one allocation across the copy.
        let mut def = test_shared_def(test_script_body());
        let snapshot = def.clone();
        def.seal_jail((
            WorkspaceSelection::Snapshot,
            GuardedPath::new_root_from_str(".").expect("test root"),
        ));
        assert!(snapshot.def_jail.is_none(), "original keeps no jail");
        assert!(def.def_jail.is_some(), "sealed handle gains the jail");
        assert!(!def.ptr_eq(&snapshot), "seal must detach the payload");
        assert!(
            Arc::ptr_eq(&def.bound_body, &snapshot.bound_body),
            "body steps stay shared across the copy"
        );
    }
}
