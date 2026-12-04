//! Type-system integration for the executor.
//!
//! Host types live per owning module (`host_modules`: `STD` plus every
//! `HostModule`, one `RegisteredType` per `(module, name)`), never in a
//! flat global map. Words carry their own vtable, so lifecycle never
//! consults any table; only name resolution (declaration checking,
//! `TYPES()`, `TYPE_DESCRIBE`) reads the per-module tables plus the
//! per-unit frozen tables built for the closure.

pub use oxdock_parser::{
    Field, HANDLE_TYPE_NAME, LIST_TAG, LIST_TYPE_NAME, MAP_TAG, MAP_TYPE_NAME, OxDockType,
    TypeDescriptor, TypeTag, Value, ValuePayload, check_value, check_value_at, clone_boxed,
    clone_copy, clone_shared, drop_boxed, drop_noop, drop_shared, eq_boxed, eq_inline, eq_shared,
    fmt_boxed, fmt_inline, fmt_shared, load_inline, startup_descriptors, store_inline, type_anchor,
    unshare_boxed, unshare_inline, unshare_shared,
};

use std::collections::{HashMap, HashSet};

use oxdock_diagnostics::DiagnosticResult;
use oxdock_parser::{
    MAX_GENERIC_DEPTH, MODULE_SEPARATOR, Spelled, SpelledField, Step, StepKind,
    canonicalize_spelling, parse_spelling, qualify, render_structural,
};
use oxdock_process::ProcessManager;

use super::diagnostics as typing_diag;
use super::native::AliasTargets;
use super::state::ExecState;
use super::state::TypeSnapshot;

/// Single owner for resolved-tag nesting: maximum container
/// depth inside a built `TypeTag` (scalars and customs are 0,
/// every `LIST`/`MAP`/`HANDLE`/`RECORD` level adds one).
/// Unions add nothing: `resolve_spelled_shared` resolves union
/// members at the same depth, so a cached `INT | STRING` costs
/// exactly like its inline expansion. Cached and prebuilt hits
/// enforce `depth + nesting > MAX` so depth limits never depend
/// on cache state or evaluation order.
fn tag_nesting_depth(tag: &TypeTag) -> usize {
    match tag {
        TypeTag::ListOf(inner) | TypeTag::MapOf(inner) | TypeTag::HandleOf(inner) => {
            1 + tag_nesting_depth(inner)
        }
        TypeTag::Record(fields) => {
            fields
                .iter()
                .map(|f| tag_nesting_depth(&f.ty))
                .max()
                .unwrap_or(0)
                + 1
        }
        TypeTag::Union(_, members) => members.iter().map(tag_nesting_depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// Site label for declaration-position tag validation. Single owner
/// so resolve paths never restate the string.
const DECLARATION_SITE: &str = "declaration";

/// Single owner for bare `LIST`/`MAP`/`HANDLE` rejection. Every bare
/// and qualified-base lookup routes here, so a new bare container
/// spells its error once. Returns `Err` for bare containers, `Ok`
/// otherwise.
fn check_bare_payload(name: &str) -> DiagnosticResult<()> {
    if name == MAP_TYPE_NAME {
        return Err(typing_diag::typing_bare_map());
    }
    if name == LIST_TYPE_NAME {
        return Err(typing_diag::typing_bare_list());
    }
    if name == HANDLE_TYPE_NAME {
        return Err(typing_diag::typing_bare_handle());
    }
    Ok(())
}

/// Check an options map against its declared keys: unknown keys fail
/// listing the known ones, so script typos fail fast instead of
/// silently ignored. Shared by generated extractors and hand-built
/// entries alike: both validate against the same `ParamOption`
/// statics the metadata renders, so the documented keys and the
/// enforced keys cannot drift apart. Present values check against
/// the declared `ParamOption.value` through the single shape path,
/// so a wrong-typed option fails here naming func, key, expected,
/// and actual instead of deeper in the body. Absent keys pass here:
/// defaults, coercion, and cross-key rules stay function logic.
pub fn check_options(
    map: &std::collections::BTreeMap<String, Value>,
    options: &[crate::ParamOption],
    func: &str,
) -> DiagnosticResult<()> {
    for key in map.keys() {
        if !options.iter().any(|known| known.name == key) {
            let known: Vec<&str> = options.iter().map(|known| known.name).collect();
            return Err(typing_diag::check_unknown_option(func, key, &known));
        }
    }
    for (key, value) in map.iter() {
        let option = options
            .iter()
            .find(|known| known.name == *key)
            .expect("unknown keys rejected above");
        crate::check_value_at(&option.value, value, &format!("{func}() option '{key}'"))
            .map_err(|err| typing_diag::check_option_value(&err))?;
    }
    Ok(())
}

/// Single owner for tag identity: `Custom` compares descriptor
/// identity (pointer), never the erased bare `desc.name` string, so
/// `TEST::TAG` and `OTHER::TAG` with distinct descriptors never
/// collapse. Records compare via [`record_fields_equal`]; all other
/// tags compare structurally. Every same-shape collapse across
/// imports runs here instead of restating `render_structural`.
pub(crate) fn tags_equal(a: &TypeTag, b: &TypeTag) -> bool {
    if std::mem::discriminant(a) != std::mem::discriminant(b) {
        return false;
    }
    match (a, b) {
        (TypeTag::Custom(x), TypeTag::Custom(y)) => std::ptr::eq(*x, *y),
        (TypeTag::Record(f1), TypeTag::Record(f2)) => record_fields_equal(f1, f2),
        (TypeTag::ListOf(x), TypeTag::ListOf(y))
        | (TypeTag::MapOf(x), TypeTag::MapOf(y))
        | (TypeTag::HandleOf(x), TypeTag::HandleOf(y)) => tags_equal(x, y),
        (TypeTag::Union(_, xs), TypeTag::Union(_, ys)) => {
            xs.len() == ys.len()
                && xs.iter().all(|x| ys.iter().any(|y| tags_equal(x, y)))
                && ys.iter().all(|y| xs.iter().any(|x| tags_equal(x, y)))
        }
        (TypeTag::String, TypeTag::String)
        | (TypeTag::Int, TypeTag::Int)
        | (TypeTag::Float, TypeTag::Float)
        | (TypeTag::Bool, TypeTag::Bool)
        | (TypeTag::List, TypeTag::List)
        | (TypeTag::Map, TypeTag::Map)
        | (TypeTag::Pipe, TypeTag::Pipe)
        | (TypeTag::Handle, TypeTag::Handle)
        | (TypeTag::Void, TypeTag::Void)
        | (TypeTag::Duration, TypeTag::Duration)
        | (TypeTag::Path, TypeTag::Path)
        | (TypeTag::Semaphore, TypeTag::Semaphore)
        | (TypeTag::Permit, TypeTag::Permit)
        | (TypeTag::Any, TypeTag::Any) => true,
        // Discriminant guard makes cross-variant unreachable; fail closed.
        _ => false,
    }
}

/// Single owner for qualified-match collapse: 0 matches unknown, 1 shape
/// returns it, distinct shapes ambiguous. Both frozen and clean resolvers
/// run here so the bodies cannot drift.
fn collapse_qualified_matches(
    matches: Vec<(TypeTag, Option<oxdock_parser::GuardExpr>)>,
    alias: &str,
    base: &str,
    unknown: impl FnOnce() -> oxdock_diagnostics::Diagnostic,
) -> DiagnosticResult<TypeTag> {
    if matches.is_empty() {
        return Err(unknown());
    }
    if matches.iter().all(|(t, _)| tags_equal(t, &matches[0].0)) {
        return Ok(matches.into_iter().next().expect("nonempty checked").0);
    }
    Err(typing_diag::typing_ambiguous(alias, base))
}

/// Single owner for record-schema shape equality: exact field
/// identity (name, type, optionality, default, alias). Field types
/// compare via [`tags_equal`] so nested customs keep descriptor
/// identity instead of collapsing on bare names. Every
/// registration path runs here instead of restating field scans,
/// so same-module conflicting shapes can never silently merge.
pub(crate) fn record_fields_equal(
    live: &std::sync::Arc<[Field]>,
    next: &std::sync::Arc<[Field]>,
) -> bool {
    live.len() == next.len()
        && live.iter().zip(next.iter()).all(|(a, b)| {
            a.name == b.name
                && tags_equal(&a.ty, &b.ty)
                && a.optional == b.optional
                && a.default == b.default
                && a.alias == b.alias
        })
}

/// Validate one host type or schema name at registration: non-empty,
/// no `::`, not a builtin primitive or container keyword. Single
/// owner so staging and runtime reject the same spellings.
pub(crate) fn check_host_type_name(module: &str, name: &str, kind: &str) -> Result<(), String> {
    if module.is_empty() {
        return Err(format!("{kind} module name must be non-empty"));
    }
    if module.contains(MODULE_SEPARATOR) {
        return Err(format!(
            "{kind} module name `{module}` must not contain `{MODULE_SEPARATOR}`"
        ));
    }
    if name.is_empty() {
        return Err(format!("{kind} name must be non-empty"));
    }
    if name.contains(MODULE_SEPARATOR) {
        return Err(format!(
            "{kind} name `{name}` must not contain `{MODULE_SEPARATOR}`"
        ));
    }
    if TypeTag::builtin(name).is_some() {
        return Err(format!("{kind} name `{name}` shadows a builtin type"));
    }
    Ok(())
}

/// Fresh startup descriptors for the `STD` module seed.
/// Single owner so `TypeSnapshot::new` cannot drift.
pub(super) fn startup_type_map() -> Vec<(&'static str, &'static TypeDescriptor)> {
    startup_descriptors().into_iter().collect()
}

/// Type exports per file key from live modules: shared helper so
/// both the associated method and static-check single-file paths
/// read the same table without restating the loop.
pub(crate) fn module_type_exports_map<P: ProcessManager>(
    state: &ExecState<P>,
) -> HashMap<String, Vec<String>> {
    let mut out = HashMap::new();
    for (key, record) in &state.modules {
        out.insert(key.clone(), record.exports.types.clone());
    }
    out
}

/// Shared immutable scope for target-explicit type resolution: the
/// resolving unit, its live alias targets, and the per-file
/// type-export table. One param for the whole `*_with_targets`
/// family instead of three restated at every hop, so the recursion
/// stays under the argument-count lint without an `allow`.
/// `harvest_visible` gates bare file-harvest names: `None` leaves
/// every harvested name visible (build phase, body checking, LSP,
/// import-time validation), while `Some` restricts to the names
/// harvested so far in execution/walk order, so a use before its
/// `IMPORT` fails closed exactly like an unimported name.
/// `harvest_entries` carries the live scoped bindings (unit-top
/// plus live scope frames): when present, the frozen leaf serves
/// their defining-namespace shapes directly, so `LIST<T>`,
/// `MAP<k: T>`, unions, and `FUNC` params resolve on direct
/// execution and lazy-rebuild paths exactly like bare uses do.
struct TargetScope<'a> {
    snapshot: &'a TypeSnapshot,
    unit: &'a str,
    alias_targets: &'a AliasTargets,
    exports: &'a HashMap<String, Vec<String>>,
    harvest_visible: Option<&'a HashSet<String>>,
    harvest_entries: Option<&'a super::state::HarvestBindings>,
}

impl SpelledLookup for TargetScope<'_> {
    fn resolve_bare_leaf(
        &mut self,
        unit: &str,
        name: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        let _ = unit;
        self.snapshot.resolve_bare_frozen(self, name, depth)
    }

    fn resolve_qualified_leaf(
        &mut self,
        importer_unit: &str,
        alias: &str,
        base: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        let _ = importer_unit;
        if depth > MAX_GENERIC_DEPTH {
            return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, base));
        }
        let tag = self.snapshot.resolve_qualified_frozen(self, alias, base)?;
        if depth.saturating_add(tag_nesting_depth(&tag)) > MAX_GENERIC_DEPTH {
            return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, base));
        }
        Ok(tag)
    }

    fn unknown(&self, unit: &str, spelling: &str) -> DiagnosticResult<TypeTag> {
        let _ = unit;
        Err(self.snapshot.unknown_type_diag(
            self.unit,
            spelling,
            Some(self.alias_targets),
            self.harvest_visible,
        ))
    }
}

impl TypeSnapshot {
    /// Single gatekeeper for host type/schema registration.
    /// `(module, name)` keys one `RegisteredType`; a live entry with a
    /// non-identical tag panics, identical re-registration is idempotent.
    /// Identifier invariants (`check_host_type_name`) run here, so
    /// staging and runtime cannot disagree.
    pub(crate) fn insert_host_type(&mut self, module: &str, name: &str, tag: TypeTag) {
        if let Err(msg) = check_host_type_name(module, name, "type") {
            panic!("{msg}");
        }
        let owned = self.host_modules.entry(module.to_string()).or_default();
        if let Some(live) = owned.types.get(name) {
            if !tags_equal(&live.tag, &tag) {
                panic!("type name `{module}::{name}` already registered with different shape");
            }
            return;
        }
        owned
            .types
            .insert(name.to_string(), super::state::RegisteredType { tag });
    }

    /// Every registered schema name: STD record shapes only, so
    /// unknown-type errors never teach a `MODULE::` prefix. Scoped
    /// listings (`TYPES()`) show bare for imports.
    pub fn schema_names(&self) -> Vec<String> {
        let mut bare: Vec<String> = self
            .host_modules
            .get(crate::STD_MODULE_NAME)
            .map(|owned| {
                owned
                    .types
                    .iter()
                    .filter_map(|(name, entry)| match &entry.tag {
                        TypeTag::Record(_) => Some(name.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        bare.sort();
        bare
    }

    /// Unit-scoped alias names: only local aliases defined in `unit`.
    /// Harvested bare names are position-sensitive and live in scope
    /// frames, so they never appear here; callers union this with
    /// `harvest_visible_for_unit` for the live view. Qualified
    /// `ALIAS::TYPE` keys are excluded: `TYPES()` lists bare names.
    pub fn alias_names_for_unit(&self, unit: &str) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        if let Some(map) = self.raw_aliases.get(unit) {
            names.extend(
                map.keys()
                    .filter(|k| !k.contains(MODULE_SEPARATOR))
                    .cloned(),
            );
        }
        if let Some(map) = self.type_registry.units.get(unit) {
            for name in map.keys() {
                if name.contains(MODULE_SEPARATOR) || names.contains(name) {
                    continue;
                }
                names.push(name.clone());
            }
        }
        names.sort();
        names
    }

    /// Imported host-module type names for error listings: every type
    /// owned by an imported host module that resolves unambiguously
    /// as a bare name, so `unknown type` hints match what `TYPES()`
    /// lists (conflicting cross-module names stay qualified-only).
    /// Single owner so frozen and clean paths cannot drift.
    pub fn imported_host_type_names(&self, alias_targets: &AliasTargets) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for module in Self::imported_host_modules(alias_targets) {
            if let Some(owned) = self.host_modules.get(&module) {
                for name in owned.types.keys() {
                    if !names.contains(name)
                        && matches!(self.bare_across_imports(alias_targets, name), Some(Ok(_)))
                    {
                        names.push(name.clone());
                    }
                }
            }
        }
        names.sort();
        names
    }

    /// Visible harvested bare names for error listings: frozen
    /// `harvested` keys for `unit` plus the position's visible set
    /// itself, gated by `harvest_visible` when present. Unioning the
    /// visible set keeps listings honest on direct-execution paths
    /// where the frozen table lags the live bindings. Single owner
    /// so diagnostics match `TYPES()`.
    pub fn visible_harvest_names(
        &self,
        unit: &str,
        harvest_visible: Option<&HashSet<String>>,
    ) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        if let Some(map) = self.type_registry.harvested.get(unit) {
            for name in map.keys() {
                if name.contains(MODULE_SEPARATOR) || names.contains(name) {
                    continue;
                }
                if let Some(visible) = harvest_visible
                    && !visible.contains(name)
                {
                    continue;
                }
                names.push(name.clone());
            }
        }
        if let Some(visible) = harvest_visible {
            for name in visible {
                if name.contains(MODULE_SEPARATOR) || names.contains(name) {
                    continue;
                }
                names.push(name.clone());
            }
        }
        names.sort();
        names
    }

    /// Single owner for `unknown type` diagnostics: known types are
    /// startup plus local aliases plus unambiguous bare host imports;
    /// known aliases add visible harvests. Every frozen and clean
    /// call site routes here, so `TYPE X = NOPE` and `LET $x: NOPE`
    /// on consecutive lines list identical hints.
    pub fn unknown_type_diag(
        &self,
        unit: &str,
        spelling: &str,
        alias_targets: Option<&AliasTargets>,
        harvest_visible: Option<&HashSet<String>>,
    ) -> oxdock_diagnostics::Diagnostic {
        let mut known_types = self.type_names_for_unit(unit);
        if let Some(targets) = alias_targets {
            for imported in self.imported_host_type_names(targets) {
                if !known_types.contains(&imported) {
                    known_types.push(imported);
                }
            }
        }
        known_types.sort();
        let mut known_aliases = self.alias_names_for_unit(unit);
        for harvested in self.visible_harvest_names(unit, harvest_visible) {
            if !known_aliases.contains(&harvested) {
                known_aliases.push(harvested);
            }
        }
        known_aliases.sort();
        typing_diag::typing_unknown(spelling, &known_types, &self.schema_names(), &known_aliases)
    }

    /// Raw alias target for one unit. Private: discovery runs through
    /// `alias_names_for_unit`; introspection through
    /// `ExecState::alias_target_for_unit` which gates visibility first.
    pub(crate) fn raw_alias_target_for_unit(&self, unit: &str, name: &str) -> Option<String> {
        self.raw_aliases.get(unit)?.get(name).cloned()
    }

    /// Resolve a source-level type name to its tag: builtins by closed
    /// match, customs through the type directory, named schemas through
    /// the schema directory, script aliases through the alias directory,
    /// generic spellings (`LIST<MAP>`, `MAP<name: STRING>`) rendered
    /// structurally, and unions (`STRING|PIPE`, including inside
    /// generics) rendered structurally per call.
    /// Anything else bails listing every known type, schema, and alias.
    /// Single choke for every `LET`/`FUNC` declaration. Signature is
    /// stable: alias cycles and shared depth accounting thread
    /// internally, so all call sites gain generics with zero edits.
    /// Explicit-target resolution shared by runtime and static check:
    /// runtime passes `unit_alias_targets`, static passes
    /// `effective_alias_targets` (unit-top plus walk frames). Single
    /// owner for the bare/qualified split so the twins cannot drift.
    /// Pure query over a closure snapshot for LSP hover and completion.
    /// Bare file harvests stay unrestricted here (build phase, LSP,
    /// import-time validation); order-sensitive paths run through
    /// [`TypeSnapshot::resolve_tag_with_targets_visible`] instead.
    pub fn resolve_tag_with_targets(
        &self,
        unit: &str,
        alias_targets: &AliasTargets,
        exports: &HashMap<String, Vec<String>>,
        name: &str,
    ) -> DiagnosticResult<TypeTag> {
        self.resolve_tag_with_targets_visible(unit, alias_targets, exports, name, None, None)
    }

    /// Order-sensitive resolution: `harvest_visible` names the bare
    /// file-harvest names visible at this execution/walk position
    /// (`None` keeps every harvest visible), and `harvest_entries`
    /// carries the live scoped bindings whose defining-namespace
    /// shapes the frozen leaf serves directly. The visibility rule
    /// itself lives in `resolve_bare_frozen`, so both layers share
    /// one owner; this entry point only threads the position.
    pub fn resolve_tag_with_targets_visible(
        &self,
        unit: &str,
        alias_targets: &AliasTargets,
        exports: &HashMap<String, Vec<String>>,
        name: &str,
        harvest_visible: Option<&HashSet<String>>,
        harvest_entries: Option<&super::state::HarvestBindings>,
    ) -> DiagnosticResult<TypeTag> {
        let canonical = canonicalize_spelling(name);
        let mut scope = TargetScope {
            snapshot: self,
            unit,
            alias_targets,
            exports,
            harvest_visible,
            harvest_entries,
        };
        if canonical.contains('<') || canonical.contains('|') {
            let spelled = parse_spelling(&canonical)?;
            return resolve_spelled_shared(&mut scope, unit, &spelled, 0);
        }
        resolve_leaf_shared(&mut scope, unit, &canonical, 0)
    }

    /// Partitioned module-owned tag for `HOST` + bare `NAME`:
    /// reads `host_modules[HOST]` only. Builtins answer here too so
    /// harvest roots share one owner. Single owner for
    /// module-partition reads.
    pub(super) fn host_module_tag(&self, host: &str, name: &str) -> Option<TypeTag> {
        let owned = self.host_modules.get(host)?;
        owned.types.get(name).map(|entry| entry.tag.clone())
    }

    /// Host-owned tag for `HM::T`: one owner, no global fallback.
    /// Builtins plus the partitioned `host_modules[HM]` entry only.
    /// Single owner for host-module attribution.
    pub(super) fn host_owned_tag_free(&self, host: &str, name: &str) -> Option<TypeTag> {
        self.host_module_tag(host, name)
    }

    /// Imported host modules for one unit: every `host` branch in its
    /// live `AliasTargets` (self-imports `TEST -> host TEST` from
    /// `IMPORT [TEST]` plus `IMPORT [TYPE X FROM "TEST"]` harvest
    /// aliases). Sorted, deduped. Single owner so frozen and clean
    /// resolvers collect the same set.
    pub(super) fn imported_host_modules(alias_targets: &AliasTargets) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (alias, targets) in alias_targets {
            for target in targets {
                if let Some(host) = &target.host
                    && alias == host
                    && target.file.is_none()
                    && target.allowed.is_none()
                    && !out.iter().any(|m| m == host)
                {
                    out.push(host.clone());
                }
            }
        }
        out.sort();
        out
    }

    /// Bare `NAME` across one unit's imported host modules: 0 matches
    /// unknown, 1 returns, same-shape collapses, distinct shapes are
    /// ambiguous naming every `MOD::NAME` holder. Never first-winner:
    /// registration order must not pick the answer. Globals (builtins
    /// plus `entry.module.is_empty()`) answer underneath imports.
    fn bare_across_imports(
        &self,
        alias_targets: &AliasTargets,
        name: &str,
    ) -> Option<DiagnosticResult<TypeTag>> {
        // Builtins are global, never per-module: skip host tables so STD's
        // startup Custom descriptors never shadow the builtin tags.
        if TypeTag::builtin(name).is_some() {
            return None;
        }
        let modules = Self::imported_host_modules(alias_targets);
        if modules.is_empty() {
            return None;
        }
        let mut matches: Vec<(String, TypeTag)> = Vec::new();
        for module in &modules {
            if let Some(tag) = self.host_module_tag(module, name) {
                matches.push((module.clone(), tag));
            }
        }
        if matches.is_empty() {
            return None;
        }
        if matches.iter().all(|(_, t)| tags_equal(t, &matches[0].1)) {
            return Some(Ok(matches.into_iter().next().expect("nonempty checked").1));
        }
        let mut holders: Vec<String> = matches.iter().map(|(m, _)| qualify(m, name)).collect();
        holders.sort();
        let existing = holders.first().cloned().unwrap_or_default();
        let target = holders[1..].join(", ");
        Some(Err(typing_diag::typing_harvest_collision(
            name, &existing, &target,
        )))
    }

    /// Bare builtin lookup: builtins only. No global fallback:
    /// every non-builtin needs an import. Single owner so the scoped
    /// frozen path and the clean resolver never restate it.
    fn bare_builtin_host_schema(&self, name: &str) -> Option<TypeTag> {
        TypeTag::builtin(name)
    }

    /// Qualified `ALIAS::BASE` through the active `AliasTargets`:
    /// file targets bind first, so an unimported host module can never
    /// hijack an explicit file alias. Host branches resolve only when
    /// `ALIAS` names an imported host module; unimported hosts stay
    /// invisible under both bare and qualified spellings. 0 matches
    /// unknown, 1 returns, same-shape collapses, distinct shapes are
    /// ambiguous regardless of guards: types never degrade to `Any`.
    fn resolve_qualified_frozen(
        &self,
        scope: &TargetScope<'_>,
        alias: &str,
        base: &str,
    ) -> DiagnosticResult<TypeTag> {
        let unknown = || {
            self.unknown_type_diag(
                scope.unit,
                &format!(
                    "{}{MODULE_SEPARATOR}{alias}{MODULE_SEPARATOR}{base}",
                    scope.unit
                ),
                Some(scope.alias_targets),
                scope.harvest_visible,
            )
        };
        // Leaf fetch only: split, bare-payload, builtin, and
        // multi-separator checks live in `resolve_leaf_shared`.
        // Qualified builtins never reach here; bare builtins stay
        // global via `bare_builtin_host_schema`.
        let Some(entries) = scope.alias_targets.get(alias) else {
            // No alias binding: unimported hosts stay invisible. Fail
            // closed instead of falling back to a global host map.
            return Err(unknown());
        };
        {
            // File and host targets bound across conditional branches
            // all feed the match set: file-before-host precedence
            // applies at single-site target binding, never by silently
            // discarding a branch here. Distinct shapes fail closed as
            // ambiguous.
            let mut matches: Vec<(TypeTag, Option<oxdock_parser::GuardExpr>)> = Vec::new();
            for target in entries {
                if let Some(fkey) = &target.file {
                    let is_exported = scope
                        .exports
                        .get(fkey)
                        .is_some_and(|v| v.iter().any(|e| e == base));
                    if !is_exported {
                        continue;
                    }
                    if let Some(tag) = self
                        .type_registry
                        .units
                        .get(fkey)
                        .and_then(|m| m.get(base))
                        .cloned()
                    {
                        matches.push((tag, target.guard.clone()));
                        continue;
                    }
                    // Exported but absent from the unit table: a broken
                    // export with no local definition. Fail closed.
                    return Err(unknown());
                } else if let Some(host) = &target.host {
                    if let Some(allow) = &target.allowed
                        && !allow.iter().any(|a| a == base)
                    {
                        continue;
                    }
                    if let Some(tag) = self.host_owned_tag_free(host, base) {
                        matches.push((tag, target.guard.clone()));
                    }
                }
            }
            collapse_qualified_matches(matches, alias, base, unknown)
        }
    }

    /// Resolve one bare name through the frozen registry: unit table,
    /// that unit's harvested imports, imported host modules (never
    /// first-winner: distinct shapes across imports are ambiguous),
    /// then builtins. One rule for every unit, table or not: host
    /// shapes need an import and file aliases live per unit, so a
    /// unit without a table fails closed exactly like one with it.
    /// Direct-API callers build tables like every other path.
    /// Harvested names additionally gate on `harvest_visible`: when
    /// the scope restricts visibility, a harvest not yet imported at
    /// this position falls through to unknown instead of resolving
    /// from the whole-file table. Single owner for the gate, so
    /// static walk order and runtime execution order cannot disagree.
    fn resolve_bare_frozen(
        &self,
        scope: &TargetScope<'_>,
        name: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        if depth > MAX_GENERIC_DEPTH {
            return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
        }
        check_bare_payload(name)?;
        if let Some(tag) = self
            .type_registry
            .units
            .get(scope.unit)
            .and_then(|m| m.get(name))
            .cloned()
        {
            if depth.saturating_add(tag_nesting_depth(&tag)) > MAX_GENERIC_DEPTH {
                return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
            }
            return Ok(tag);
        }
        // Live scoped bindings: unit-top plus live scope frames.
        // Gated by `harvest_visible` like the frozen table below, so a
        // use before its `IMPORT` falls through to unknown instead of
        // resolving from the whole-file table. Served here at the leaf
        // level so `LIST<T>`, `MAP<k: T>`, unions, and `FUNC` params
        // resolve on direct execution and lazy-rebuild paths exactly
        // like bare uses do. Entries without a shape (builtins,
        // lazy unknowns) fall through to the branches below. Local
        // `TYPE` aliases above still win: the unit table answered
        // first.
        if let Some(entries) = scope.harvest_entries
            && let Some(entry) = entries.get(name)
            && scope.harvest_visible.is_none_or(|v| v.contains(name))
            && let Some(tag) = entry.shape.clone()
        {
            if depth.saturating_add(tag_nesting_depth(&tag)) > MAX_GENERIC_DEPTH {
                return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
            }
            return Ok(tag);
        }
        // Lexical harvests: locals above resolve position-free (forward
        // references are unit-wide, like `TYPE` aliases), but a bare
        // harvest only answers once its `IMPORT` has been seen. A
        // restricted scope missing the name skips the hit and falls
        // through: host-marker and builtin branches below still
        // apply, and anything else reaches the same unknown error as
        // an unimported name.
        let harvest_hit = self
            .type_registry
            .harvested
            .get(scope.unit)
            .and_then(|m| m.get(name))
            .cloned();
        let harvest_hit = match (harvest_hit, scope.harvest_visible) {
            (Some(_), Some(visible)) if !visible.contains(name) => None,
            (hit, _) => hit,
        };
        if let Some(tag) = harvest_hit {
            if depth.saturating_add(tag_nesting_depth(&tag)) > MAX_GENERIC_DEPTH {
                return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
            }
            return Ok(tag);
        }
        if let Some(outcome) = self.bare_across_imports(scope.alias_targets, name) {
            let tag = outcome?;
            if depth.saturating_add(tag_nesting_depth(&tag)) > MAX_GENERIC_DEPTH {
                return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
            }
            if matches!(tag, TypeTag::Record(_)) {
                self.check_tag_known(DECLARATION_SITE, &tag, false)?;
            }
            return Ok(tag);
        }
        // Builtins stay global; everything else needed a table, a
        // harvest, or an import above. Bare misses fail closed here
        // for table-less units exactly as for table-covered ones.
        // Qualified spellings are handled by the caller, never here.
        if let Some(tag) = self.bare_builtin_host_schema(name) {
            if matches!(tag, TypeTag::Record(_)) {
                self.check_tag_known(DECLARATION_SITE, &tag, false)?;
            }
            return Ok(tag);
        }
        Err(self.unknown_type_diag(
            scope.unit,
            name,
            Some(scope.alias_targets),
            scope.harvest_visible,
        ))
    }

    /// Replace a unit's local alias definitions. Locals only:
    /// harvested bare imports live in `ExecState::unit_top_harvests`,
    /// never here, so a blind replace cannot erase harvests.
    pub(super) fn set_raw_aliases_for_unit(&mut self, unit: &str, next: HashMap<String, String>) {
        self.raw_aliases.insert(unit.to_string(), next);
    }
}

/// Single `Spelled` walker behind a leaf-lookup trait: one owner
/// for the bare/qualified split, qualified builtin rejection,
/// multi-separator rejection, generic heads (`LIST`/`MAP`/`HANDLE`
/// build, anything else names then fails `no_args`), unions, and
/// depth gating. `CleanResolver` (build-time, raw spellings plus
/// on-demand harvests) and `TargetScope` (run-time, prebuilt tags)
/// differ only in leaf fetches, never in shape logic.
pub(crate) trait SpelledLookup {
    /// Bare `NAME` leaf (no `::`, no `<...>`): table, harvest, host,
    /// or builtin. Alias targets may recurse into the shared walker.
    fn resolve_bare_leaf(
        &mut self,
        unit: &str,
        name: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag>;
    /// Qualified `ALIAS::BASE` leaf: `BASE` is already checked (bare
    /// payload rejected, builtins rejected, single separator). File
    /// targets bind first, host branches only without files.
    fn resolve_qualified_leaf(
        &mut self,
        importer_unit: &str,
        alias: &str,
        base: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag>;
    /// Unknown-spelling error with per-unit listings. Always `Err`.
    fn unknown(&self, unit: &str, spelling: &str) -> DiagnosticResult<TypeTag>;
}

/// One leaf split for every resolver: `ALIAS::BASE` checks bare
/// payload, rejects builtins, rejects multi-separator, then
/// delegates; bare delegates directly. Depth gate lives here so
/// both walkers share one budget check.
fn resolve_leaf_shared<L: SpelledLookup>(
    lookup: &mut L,
    unit: &str,
    name: &str,
    depth: usize,
) -> DiagnosticResult<TypeTag> {
    if depth > MAX_GENERIC_DEPTH {
        return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
    }
    if let Some((alias, base)) = name.split_once(MODULE_SEPARATOR) {
        // Builtins never qualify: `S::PIPE` and `TEST::LIST` fail as
        // unknown before payload or generic-head checks, so the error
        // names the qualified spelling instead of claiming a bare
        // payload is missing.
        if TypeTag::builtin(base).is_some() {
            return lookup.unknown(unit, name);
        }
        check_bare_payload(base)?;
        if base.contains(MODULE_SEPARATOR) {
            return lookup.unknown(unit, name);
        }
        return lookup.resolve_qualified_leaf(unit, alias, base, depth);
    }
    lookup.resolve_bare_leaf(unit, name, depth)
}

/// One spelling walker for every resolver: named leaves via the
/// trait, generics via the shared builder, unions flattened via
/// `finish_union`. Depth threads through alias hops and nesting.
fn resolve_spelled_shared<L: SpelledLookup>(
    lookup: &mut L,
    unit: &str,
    spelled: &Spelled,
    depth: usize,
) -> DiagnosticResult<TypeTag> {
    if depth > MAX_GENERIC_DEPTH {
        return Err(typing_diag::typing_max_depth_spelled(
            MAX_GENERIC_DEPTH,
            spelled,
        ));
    }
    match spelled {
        Spelled::Named(name) => resolve_leaf_shared(lookup, unit, name, depth),
        Spelled::Generic { name, args } => build_generic_shared(lookup, unit, name, args, depth),
        Spelled::Union(members) => {
            let mut out = Vec::with_capacity(members.len());
            for member in members {
                out.push(resolve_spelled_shared(lookup, unit, member, depth)?);
            }
            finish_union(out)
        }
    }
}

/// One generic builder for every resolver: qualified heads never
/// build builtins and never strip `ALIAS` blindly; non-container
/// heads resolve to name the real problem then fail `no_args`;
/// `LIST`/`HANDLE`/homogeneous-`MAP` build directly, record forms
/// build field-wise with shared duplicate/alias checks.
fn build_generic_shared<L: SpelledLookup>(
    lookup: &mut L,
    unit: &str,
    name: &str,
    args: &[SpelledField],
    depth: usize,
) -> DiagnosticResult<TypeTag> {
    if let Some((_alias, base)) = name.split_once(MODULE_SEPARATOR) {
        if base.contains(MODULE_SEPARATOR) {
            return lookup.unknown(unit, name);
        }
        // Qualified generic heads (`TEST::LIST<INT>`) never build:
        // fail as unknown qualified constructors instead of claiming
        // a bare payload is missing. Single owner with the builtin
        // rejection in `resolve_leaf_shared`.
        if base == LIST_TYPE_NAME || base == MAP_TYPE_NAME || base == HANDLE_TYPE_NAME {
            return lookup.unknown(unit, name);
        }
        resolve_leaf_shared(lookup, unit, name, depth)?;
        return Err(typing_diag::typing_no_args(name));
    }
    if name != LIST_TYPE_NAME && name != MAP_TYPE_NAME && name != HANDLE_TYPE_NAME {
        resolve_leaf_shared(lookup, unit, name, depth)?;
        return Err(typing_diag::typing_no_args(name));
    }
    if name == HANDLE_TYPE_NAME {
        let [
            SpelledField {
                name: None,
                ty: payload,
                ..
            },
        ] = args
        else {
            return Err(typing_diag::typing_handle_arity());
        };
        let payload = resolve_spelled_shared(lookup, unit, payload, depth + 1)?;
        return Ok(TypeTag::HandleOf(std::sync::Arc::new(payload)));
    }
    if name == LIST_TYPE_NAME {
        let [
            SpelledField {
                name: None,
                ty: element,
                ..
            },
        ] = args
        else {
            return Err(typing_diag::typing_list_arity());
        };
        let element = resolve_spelled_shared(lookup, unit, element, depth + 1)?;
        return Ok(TypeTag::ListOf(std::sync::Arc::new(element)));
    }
    if let [
        SpelledField {
            name: None,
            ty: inner,
            ..
        },
    ] = args
    {
        let value_tag = resolve_spelled_shared(lookup, unit, inner, depth + 1)?;
        return Ok(TypeTag::MapOf(std::sync::Arc::new(value_tag)));
    }
    let mut fields = Vec::with_capacity(args.len());
    for arg in args {
        let Some(field_name) = arg.name.as_ref() else {
            return Err(typing_diag::typing_map_bare(name));
        };
        let ty = resolve_spelled_shared(lookup, unit, &arg.ty, depth + 1)?;
        let default = match &arg.default {
            None => None,
            Some(lit) => {
                let value = lit.to_value();
                check_value(&ty, &value).map_err(|_| {
                    typing_diag::typing_default_mismatch(field_name, &render_structural(&ty))
                })?;
                Some(value)
            }
        };
        fields.push(Field {
            name: field_name.clone(),
            ty,
            docs: "",
            optional: arg.optional,
            default,
            alias: arg.alias.clone(),
        });
    }
    {
        use std::collections::HashMap;
        let mut seen: HashMap<&str, &str> = HashMap::new();
        for field in &fields {
            if let Some(prev) = seen.insert(field.name.as_str(), field.name.as_str()) {
                let _ = prev;
                return Err(typing_diag::map_duplicate_field(&field.name));
            }
            if let Some(alias) = field.alias.as_ref() {
                if alias == &field.name {
                    return Err(typing_diag::alias_self(&field.name, alias));
                }
                if let Some(owner) = seen.insert(alias.as_str(), field.name.as_str()) {
                    return Err(typing_diag::alias_clash(alias, &field.name, owner));
                }
            }
        }
    }
    Ok(TypeTag::Record(std::sync::Arc::from(fields)))
}

/// `TargetScope` is the frozen leaf adapter: `TypeSnapshot` plus
/// one unit's live targets and exports behind the shared walker.
/// Normalize resolved union members into one tag: flatten nested
/// unions, absorb on `ANY`, deduplicate, collapse lone survivors.
/// Members keep written order while every comparison stays
/// order-free, so all spellings behave identically. The tag owns
/// everything through `Arc`: shared on clone, freed with the last
/// owner, never leaked.
fn finish_union(members: Vec<TypeTag>) -> DiagnosticResult<TypeTag> {
    let mut flat: Vec<TypeTag> = Vec::with_capacity(members.len());
    for member in members {
        // Nested unions splice flat: members never nest, so every
        // comparison stays one level deep by construction.
        if let TypeTag::Union(_, nested) = member {
            flat.extend(nested.iter().cloned());
        } else {
            flat.push(member);
        }
    }
    if flat.is_empty() {
        return Err(typing_diag::typing_empty_union());
    }
    // `ANY` absorbs the set: admitting everything is `ANY`.
    if flat.iter().any(|member| matches!(member, TypeTag::Any)) {
        return Ok(TypeTag::Any);
    }
    // Full (not just consecutive) deduplication: order-free
    // comparisons make every permutation behave identically.
    let mut unique: Vec<TypeTag> = Vec::with_capacity(flat.len());
    for member in flat {
        if !unique
            .iter()
            .any(|seen| super::static_check::tags_equal(seen, &member))
        {
            unique.push(member);
        }
    }
    if unique.len() == 1 {
        return Ok(unique.pop().expect("single survivor checked above"));
    }
    Ok(TypeTag::union(unique))
}

/// One top-level `TYPE` alias spelling: name plus its raw target
/// spelling and source coordinates. Single enumeration owner for
/// every `TypeAlias` step scan: flat top-level only (dead-guarded
/// included, nested bodies excluded), matching the flat per-unit
/// table. Both `collect_type_aliases` and the bound projector
/// consume this, so coverage can never drift between them.
#[derive(Debug, Clone, Copy)]
pub struct TypeAliasSpelling<'a> {
    pub name: &'a str,
    pub target: &'a str,
    pub line: usize,
    pub col: usize,
}

/// Enumerate top-level `TYPE` alias steps in order.
pub fn type_alias_spellings(steps: &[Step]) -> impl Iterator<Item = TypeAliasSpelling<'_>> {
    steps.iter().filter_map(|step| match &step.kind {
        StepKind::TypeAlias { name, target } => Some(TypeAliasSpelling {
            name: name.as_str(),
            target: target.as_str(),
            line: step.line,
            col: step.col,
        }),
        _ => None,
    })
}

/// One top-level `TYPE` alias value: canonical target spelling plus
/// source coordinates. Single value type for the `(unit, name)`
/// domain, so raw maps and bound vectors share one owner instead of
/// parallel `target` / `(line, col)` maps that can skew.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpelledTypeAlias {
    pub target: String,
    pub line: usize,
    pub col: usize,
}

/// Collect top-level `TYPE` alias definitions into the run's
/// alias directory: name to spelled value (canonical target plus
/// coordinates). Runs before the static pass so forward references
/// resolve run-wide. Duplicates and collisions with builtin, host,
/// schema, and top-level `FUNC` names are static errors
/// naming the offender. Nested `TYPE` steps cannot occur
/// (the parser rejects them); hand-built ones never resolve.
/// Takes only the snapshot so LSP builds aliases without an
/// `ExecState`. Single enumeration over `type_alias_spellings`,
/// so coverage can never drift between targets and coordinates.
pub fn collect_spelled_type_aliases(
    steps: &[Step],
    type_env: &TypeSnapshot,
) -> DiagnosticResult<HashMap<String, SpelledTypeAlias>> {
    let mut func_names = HashSet::new();
    for step in steps {
        if let StepKind::FuncDef { name, .. } = &step.kind {
            func_names.insert(name.clone());
        }
    }
    let mut aliases = HashMap::new();
    for spelling in type_alias_spellings(steps) {
        if aliases.contains_key(spelling.name) {
            return Err(typing_diag::alias_already_defined(spelling.name));
        }
        if TypeTag::builtin(spelling.name).is_some() {
            return Err(typing_diag::alias_builtin_collision(spelling.name));
        }
        // Script aliases collide with STD host types only: module-owned
        // types need an import and never block a bare alias.
        if let Some(std_types) = type_env.host_modules.get(crate::STD_MODULE_NAME)
            && std_types.types.contains_key(spelling.name)
        {
            return Err(typing_diag::alias_host_collision(spelling.name));
        }
        if func_names.contains(spelling.name) {
            return Err(typing_diag::alias_func_collision(spelling.name));
        }
        aliases.insert(
            spelling.name.to_string(),
            SpelledTypeAlias {
                target: canonicalize_spelling(spelling.target),
                line: spelling.line,
                col: spelling.col,
            },
        );
    }
    Ok(aliases)
}

/// Collect top-level `TYPE` alias definitions into the run's
/// alias directory: name to canonical target spelling. Thin
/// projection over `collect_spelled_type_aliases` for callers that
/// need target text only (harvest gating, raw introspection);
/// validation and enumeration live in the spelled owner.
pub fn collect_type_aliases(
    steps: &[Step],
    type_env: &TypeSnapshot,
) -> DiagnosticResult<HashMap<String, String>> {
    Ok(collect_spelled_type_aliases(steps, type_env)?
        .into_iter()
        .map(|(name, spelled)| (name, spelled.target))
        .collect())
}

/// One bare `IMPORT [TYPE T FROM "file"]` harvest request: the
/// importing unit, the defining file key and the host module name
/// (`None` for file harvests, `Some` for host harvests; exactly one
/// is set). Bare names collide per importing unit at top level
/// (mirroring the runtime per-unit check) while resolution stays per
/// importing unit.
/// `top_level` marks harvests at the unit's top level (outside any
/// `FUNC` body or block): function bodies seed leniently from exactly
/// these, so one function's local harvest never leaks into a sibling
/// body, mirroring the per-function import overlays.
#[derive(Debug, Clone)]
pub struct HarvestRequest {
    pub importer: String,
    pub defining: Option<String>,
    pub host: Option<String>,
    pub name: String,
    pub top_level: bool,
}

/// Clean per-unit resolver: resolves a bare name in its defining
/// unit's namespace (locals plus that unit's own qualified imports
/// plus harvested globals plus host/builtins), never caller entries.
/// Stores `TypeTag` directly so defaults and field aliases survive.
/// Every failure propagates: broken exports fail the closure even
/// when unused, so no dead code hides a bad shape.
type HarvestOrigin = (Option<String>, Option<String>, bool);
struct CleanResolver<'a> {
    state: &'a TypeSnapshot,
    raw_bare: &'a HashMap<String, HashMap<String, SpelledTypeAlias>>,
    targets: &'a HashMap<String, super::native::AliasTargets>,
    exports: &'a HashMap<String, Vec<String>>,
    harvests: HashMap<(String, String), HarvestOrigin>,
    bare_cache: HashMap<(String, String), (TypeTag, usize)>,
    stack: Vec<(String, String)>,
    hop_stack: Vec<usize>,
    harvested: HashMap<(String, String), TypeTag>,
    harvest_hops: HashMap<(String, String), usize>,
}

impl SpelledLookup for CleanResolver<'_> {
    fn resolve_bare_leaf(
        &mut self,
        unit: &str,
        name: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        self.resolve_bare(unit, name, depth)
    }

    fn resolve_qualified_leaf(
        &mut self,
        importer_unit: &str,
        alias: &str,
        base: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        self.resolve_qualified(importer_unit, alias, base, depth)
    }

    fn unknown(&self, unit: &str, spelling: &str) -> DiagnosticResult<TypeTag> {
        Err(self
            .state
            .unknown_type_diag(unit, spelling, self.targets.get(unit), None))
    }
}

impl<'a> CleanResolver<'a> {
    /// Bare globals only (builtins plus `entry.module.is_empty()`
    /// registrations): module-owned entries are qualified-only and
    /// never answer here.
    fn builtin_or_host(&self, name: &str) -> Option<TypeTag> {
        // Bare LIST/MAP/HANDLE never resolve here: they need payloads.
        // Returning them would let `TYPE H = HANDLE` slip through the
        // per-unit tables and pass the declaration gate later.
        if check_bare_payload(name).is_err() {
            return None;
        }
        self.state.bare_builtin_host_schema(name)
    }

    /// Host-owned tag for the resolver: the shared
    /// [`TypeSnapshot::host_owned_tag_free`] rule, minus bare
    /// `LIST`/`MAP`/`HANDLE`, which need payloads and fail with their
    /// declaration errors instead of resolving here.
    fn host_owned_tag(&self, host: &str, name: &str) -> Option<TypeTag> {
        // Bare LIST/MAP/HANDLE need payloads: fail with the
        // declaration error downstream instead of resolving here.
        if check_bare_payload(name).is_err() {
            return None;
        }
        self.state.host_owned_tag_free(host, name)
    }

    /// Resolve one bare harvest request in its home namespace:
    /// file harvests resolve in the defining file (recursing through
    /// further harvests with cycle detection). Host harvests resolve
    /// through the shared host-ownership rule, so `HOST_A` can never
    /// lift a type owned by `HOST_B`. Single owner for harvest roots:
    /// the build pre-pass and the on-demand use-site path both run
    /// here, so eager and lazy harvests cannot drift. Anything
    /// unresolvable fails closed.
    fn harvest_tag(
        &mut self,
        importer: &str,
        defining: &Option<String>,
        host: &Option<String>,
        name: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        if let Some(fkey) = defining {
            // Export gate: a bare harvest only serves exported types,
            // mirroring the runtime import gate. Unexported names fail
            // closed here instead of leaking file-private aliases.
            let exported = self
                .exports
                .get(fkey)
                .is_some_and(|v| v.iter().any(|e| e == name));
            if !exported {
                return Err(self.state.unknown_type_diag(
                    importer,
                    name,
                    self.targets.get(importer),
                    None,
                ));
            }
            return self.resolve_bare(fkey, name, depth);
        }
        if let Some(host_name) = host
            && let Some(tag) = self.host_owned_tag(host_name, name)
        {
            return Ok(tag);
        }
        // No defining file and no owning host answers: fail closed.
        // (Unresolvable bare harvest lines with no referencing
        // definition never reach here; the runtime import gate reports
        // those naming the host.)
        Err(self
            .state
            .unknown_type_diag(importer, name, self.targets.get(importer), None))
    }

    fn resolve_bare(&mut self, unit: &str, name: &str, depth: usize) -> DiagnosticResult<TypeTag> {
        if depth > MAX_GENERIC_DEPTH {
            return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
        }
        let key = (unit.to_string(), name.to_string());
        if let Some((hit, hit_hops)) = self.bare_cache.get(&key).cloned() {
            if let Some(top) = self.hop_stack.last_mut() {
                *top = (*top).max(hit_hops);
            }
            if self.stack.len().saturating_add(hit_hops) > MAX_GENERIC_DEPTH {
                return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
            }
            if depth.saturating_add(tag_nesting_depth(&hit)) > MAX_GENERIC_DEPTH {
                return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
            }
            return Ok(hit);
        }
        if self.stack.iter().any(|(u, n)| u == unit && n == name) {
            let mut chain: Vec<String> = self
                .stack
                .iter()
                .map(|(u, n)| format!("{u}{MODULE_SEPARATOR}{n}"))
                .collect();
            chain.push(format!("{unit}{MODULE_SEPARATOR}{name}"));
            return Err(typing_diag::alias_cycle(&chain));
        }
        if self.stack.len() > MAX_GENERIC_DEPTH {
            return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
        }
        if let Some(spelled) = self.raw_bare.get(unit).and_then(|m| m.get(name)) {
            self.stack.push((unit.to_string(), name.to_string()));
            self.hop_stack.push(0);
            let parsed = parse_spelling(&spelled.target)?;
            // Own right-hand side starts at the incoming depth: `TYPE
            // T = LIST<...>` budgets exactly like `LET $x:
            // LIST<...>`. Only traversing into another alias inside
            // the spelling costs +1 (via nested generic levels and
            // recursive `resolve_bare` calls).
            let out = resolve_spelled_shared(self, unit, &parsed, depth);
            let child_max = self.hop_stack.pop().unwrap_or(0);
            self.stack.pop();
            let tag = out?;
            if depth.saturating_add(tag_nesting_depth(&tag)) > MAX_GENERIC_DEPTH {
                return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
            }
            let my_hops = 1usize.saturating_add(child_max);
            if self.stack.len().saturating_add(my_hops) > MAX_GENERIC_DEPTH {
                return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
            }
            self.bare_cache.insert(key.clone(), (tag.clone(), my_hops));
            if let Some(parent) = self.hop_stack.last_mut() {
                *parent = (*parent).max(my_hops);
            }
            return Ok(tag);
        }
        if let Some(tag) = self.harvested.get(&key).cloned() {
            // Alias building resolves only through top-level harvests:
            // a cached local (function/block) harvest must not let a
            // unit-wide `TYPE SNEAKY = BAR` leak it. Direct local uses
            // resolve later via the frozen table gated by
            // `harvest_visible`, never through this builder.
            if self.harvests.contains_key(&key) {
                let hops = self.harvest_hops.get(&key).copied().unwrap_or(1);
                if let Some(top) = self.hop_stack.last_mut() {
                    *top = (*top).max(hops);
                }
                if self.stack.len().saturating_add(hops) > MAX_GENERIC_DEPTH {
                    return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
                }
                if depth.saturating_add(tag_nesting_depth(&tag)) > MAX_GENERIC_DEPTH {
                    return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
                }
                return Ok(tag);
            }
        }
        // Bare harvests resolve on demand in the importing unit's
        // namespace (single pass: no build-then-lift-then-rebuild).
        // Cycles thread through `self.stack` like every other alias
        // hop; genuinely unknown names fail closed below with zero
        // suppression. Harvests stay per-unit, so one file's bare
        // import never leaks into a sibling. Builtins bypass here
        // exactly like the frozen table: an explicitly harvested
        // `PIPE` still resolves to the builtin tag (never STD's
        // `Custom` descriptor), so `LIST<PIPE>` inside an alias and
        // a bare `PIPE` use agree. The write-time skips (build
        // seeding, runtime recording) keep builtin names out of the
        // stores; this guard covers the on-demand path they cannot
        // reach. All three query the one predicate owner.
        if TypeTag::builtin(name).is_none()
            && let Some((defining, host, true)) = self.harvests.get(&key).cloned()
        {
            self.stack.push((unit.to_string(), name.to_string()));
            self.hop_stack.push(0);
            let out = self.harvest_tag(unit, &defining, &host, name, depth);
            let child_max = self.hop_stack.pop().unwrap_or(0);
            self.stack.pop();
            let tag = out?;
            if depth.saturating_add(tag_nesting_depth(&tag)) > MAX_GENERIC_DEPTH {
                return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
            }
            let my_hops = 1usize.saturating_add(child_max);
            if self.stack.len().saturating_add(my_hops) > MAX_GENERIC_DEPTH {
                return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
            }
            self.harvested.insert(key.clone(), tag.clone());
            self.harvest_hops.insert(key.clone(), my_hops);
            self.bare_cache.insert(key, (tag.clone(), my_hops));
            if let Some(parent) = self.hop_stack.last_mut() {
                *parent = (*parent).max(my_hops);
            }
            return Ok(tag);
        }
        // Bare LIST/MAP/HANDLE need payloads: fail here with the
        // declaration error so `TYPE H = HANDLE` names the rule
        // instead of falling through to `unknown type`.
        check_bare_payload(name)?;
        // Imported host modules first (never first-winner: distinct
        // shapes across imports are ambiguous), then builtins.
        if let Some(targets) = self.targets.get(unit)
            && let Some(outcome) = self.state.bare_across_imports(targets, name)
        {
            let tag = outcome?;
            self.state.check_tag_known(DECLARATION_SITE, &tag, false)?;
            return Ok(tag);
        }
        if let Some(tag) = self.builtin_or_host(name) {
            // Bare host/builtins are global; collapsing across units is
            // intended (they are not file-private). Every composite
            // tag validates like the frozen path, so unknown nested
            // customs fail here instead of slipping through.
            self.state.check_tag_known(DECLARATION_SITE, &tag, false)?;
            return Ok(tag);
        }
        // Missing bare name fails closed here; the closure propagates
        // it even when unused, so no broken export hides. Cycles use
        // `alias_cycle` above and propagate the same way.
        Err(self.state.unknown_type_diag(
            unit,
            &format!("{unit}{MODULE_SEPARATOR}{name}"),
            self.targets.get(unit),
            None,
        ))
    }

    fn resolve_qualified(
        &mut self,
        importer_unit: &str,
        alias: &str,
        base: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        if depth > MAX_GENERIC_DEPTH {
            return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, base));
        }
        let unknown = || {
            self.state.unknown_type_diag(
                importer_unit,
                &format!("{importer_unit}{MODULE_SEPARATOR}{alias}{MODULE_SEPARATOR}{base}"),
                self.targets.get(importer_unit),
                None,
            )
        };
        // Leaf fetch only: builtin, bare-payload, and multi-separator
        // checks live in `resolve_leaf_shared`.
        let targets = self.targets.get(importer_unit);
        let Some(entries) = targets.and_then(|m| m.get(alias)) else {
            // No alias binding: unimported hosts stay invisible.
            return Err(unknown());
        };
        // File and host targets bound across conditional branches all
        // feed the match set: file-before-host precedence applies at
        // single-site target binding, never by silently discarding a
        // branch here. Distinct shapes fail closed as ambiguous.
        let mut matches: Vec<(TypeTag, Option<oxdock_parser::GuardExpr>)> = Vec::new();
        for target in entries {
            if let Some(fkey) = &target.file {
                let exported = self.exports.get(fkey);
                let is_exported = exported.is_some_and(|v| v.iter().any(|e| e == base));
                if !is_exported {
                    continue;
                }
                let tag = self.resolve_bare(fkey, base, depth)?;
                matches.push((tag, target.guard.clone()));
            } else if let Some(host) = &target.host {
                if let Some(allow) = &target.allowed
                    && !allow.iter().any(|a| a == base)
                {
                    continue;
                }
                if let Some(tag) = self.host_owned_tag(host, base) {
                    matches.push((tag, target.guard.clone()));
                }
            }
        }
        // Same shape everywhere: one tag regardless of guards.
        // Distinct shapes never degrade to `Any`: no escape hatch for
        // types. Guards decide which branch runs, never what the name
        // means, so disjoint distinct shapes fail exactly like
        // overlapping ones.
        collapse_qualified_matches(matches, alias, base, unknown)
    }
}

/// Frozen per-unit type registry: each unit's bare names resolve to
/// `TypeTag` directly in the defining file's namespace (never the
/// importer's), preserving defaults and field aliases without string
/// round-tripping. Built once per closure in a single pass:
/// `harvests` lets bare `IMPORT [TYPE T FROM "f"]` names resolve on
/// demand in their defining file's namespace, so no
/// build-then-lift-then-rebuild race. Qualified `ALIAS::NAME`
/// resolves on demand through live `AliasTargets`, never from a
/// precomputed table. Every failure propagates: broken exports fail
/// the closure even when unused, so no dead code hides a bad shape.
fn describe_harvest_source(defining: &Option<String>, host: &Option<String>) -> String {
    if let Some(defining) = defining {
        defining.clone()
    } else if let Some(host) = host {
        host.clone()
    } else {
        String::new()
    }
}

/// Input bundle for `build_unit_tables`: spelled alias values plus
/// the import graph they resolve against. One struct so future
/// call sites (directives) never grow positional args.
#[derive(Debug, Clone, Copy)]
pub struct BuildUnitTablesInput<'a> {
    pub raw_bare: &'a HashMap<String, HashMap<String, SpelledTypeAlias>>,
    pub targets: &'a HashMap<String, super::native::AliasTargets>,
    pub exports: &'a HashMap<String, Vec<String>>,
    pub harvests: &'a [HarvestRequest],
}

/// Build per-unit bare tables directly on a snapshot so LSP can
/// construct type environments without an `ExecState`. Resolves each
/// alias once, pairs it with its coordinates into `BoundTypeAlias`,
/// then projects the unit maps through the single bound-alias owner
/// so tables and bound vectors can never drift. Returns the bound
/// vectors per unit key for `ClosureGraph` retention without a second
/// table lookup.
pub fn build_unit_tables(
    type_env: &mut TypeSnapshot,
    input: &BuildUnitTablesInput<'_>,
) -> DiagnosticResult<HashMap<String, Vec<super::type_binder::BoundTypeAlias>>> {
    let BuildUnitTablesInput {
        raw_bare,
        targets,
        exports,
        harvests,
    } = *input;
    // Bare harvests collide per importing unit when shapes differ,
    // mirroring the runtime unit-top shape check. Different units
    // isolate by construction, and function/block-local harvests
    // (top_level=false) never collide here: runtime scopes those to
    // live frames, so disjoint sibling scopes reuse bare names
    // freely. Same-shape different-source harvests stay idempotent
    // via the single shape owner (`tags_equal`).
    let mut harvest_sources: HashMap<(String, String), (Option<String>, Option<String>)> =
        HashMap::new();
    let mut harvest_map: HashMap<(String, String), HarvestOrigin> = HashMap::new();
    for req in harvests {
        // On-demand map keeps top-level harvests only, so unit-wide
        // `TYPE` aliases can never resolve through function- or
        // block-local bare harvests. Walk-order `visible_harvests`
        // gating resolves local names in their defining namespace
        // at use sites instead.
        if !req.top_level {
            continue;
        }
        harvest_map.insert(
            (req.importer.clone(), req.name.clone()),
            (req.defining.clone(), req.host.clone(), req.top_level),
        );
    }
    let mut resolver = CleanResolver {
        state: &*type_env,
        raw_bare,
        targets,
        exports,
        harvests: harvest_map,
        bare_cache: HashMap::new(),
        stack: Vec::new(),
        hop_stack: Vec::new(),
        harvested: type_env
            .type_registry
            .harvested
            .iter()
            .flat_map(|(unit, map)| {
                map.iter()
                    .map(|(name, tag)| ((unit.clone(), name.clone()), tag.clone()))
            })
            .collect(),
        harvest_hops: HashMap::new(),
    };
    // Eager file-harvest roots first: every file harvest resolves up
    // front through the same `harvest_tag` owner the on-demand path
    // uses, so both `TYPE` definitions referencing harvests and later
    // use sites (`LET`, params) see them in this single pass. Nested
    // harvests recurse with cycle detection; anything unresolvable
    // fails the closure here even when unused. Host harvests seed
    // here too when the host owns the name, so a marker-less
    // `IMPORT [TYPE T FROM "MOD"]` opens `T` like a file harvest
    // does; unknown names skip this pass (the runtime import gate
    // owns their "no such TYPE" report), and use sites resolve the
    // seeded ones per-unit on demand.
    for req in harvests {
        // Local harvests never seed the unit table: disjoint sibling
        // scopes reuse bare names freely through live frames. Validate
        // file harvests (broken exports fail the closure even when
        // unused) then continue before reading or mutating
        // `harvested`, `harvest_hops`, or `harvest_sources`, so a
        // function-local harvest can never poison the frozen table or
        // falsely collide with a later top-level harvest.
        if !req.top_level {
            if req.defining.is_some() {
                resolver.harvest_tag(&req.importer, &req.defining, &req.host, &req.name, 0)?;
            }
            continue;
        }
        // Fail closed on same-name different-shape top-level harvests
        // in one unit: first-wins would silently hijack the second
        // import's type, so distinct shapes collide loudly instead.
        // Same-shape different-source stays idempotent.
        // Function/block-local harvests (top_level=false) never
        // reach here: disjoint sibling scopes reuse bare names
        // freely, resolving through live scope frames at use sites
        // (runtime) and walk/scope frames (static). The unit table
        // holds the first shape for frozen lookups gated by
        // `harvest_visible`; live bindings served at the leaf level
        // carry each scope's own shape.
        if req.defining.is_none() {
            // Builtins bypass host tables everywhere (a bare `PIPE`
            // is the builtin tag, never STD's `Custom` descriptor),
            // so builtin harvests seed nothing here and resolve
            // through the builtin branch exactly as unharvested
            // names do. Other host-owned names seed when owned.
            if let Some(host) = &req.host
                && TypeTag::builtin(&req.name).is_none()
                && let Some(tag) = resolver.host_owned_tag(host, &req.name)
            {
                let key = (req.importer.clone(), req.name.clone());
                if let Some(existing) = resolver.harvested.get(&key).cloned() {
                    // Same shape stays idempotent; distinct top-level
                    // shapes collide.
                    if !tags_equal(&existing, &tag) {
                        let (defining, host_prev) =
                            harvest_sources.get(&key).cloned().unwrap_or((None, None));
                        return Err(typing_diag::typing_harvest_collision(
                            &req.name,
                            &describe_harvest_source(&defining, &host_prev),
                            &describe_harvest_source(&req.defining, &req.host),
                        ));
                    }
                    continue;
                }
                harvest_sources.insert(key.clone(), (req.defining.clone(), req.host.clone()));
                resolver.harvested.insert(key.clone(), tag);
                resolver.harvest_hops.insert(key, 1);
            }
            continue;
        }
        let key = (req.importer.clone(), req.name.clone());
        // Resolve the candidate first so same-spelling/different-shape
        // private types compare by shape, never by raw string.
        let tag = resolver.harvest_tag(&req.importer, &req.defining, &req.host, &req.name, 0)?;
        // Harvest hop cost mirrors the on-demand path: defining-side
        // hops plus one for the harvest itself. Host leaves cost one.
        let hops = match &req.defining {
            Some(fkey) => resolver
                .bare_cache
                .get(&(fkey.clone(), req.name.clone()))
                .map(|(_, h)| 1usize.saturating_add(*h))
                .unwrap_or(1),
            None => 1,
        };
        if let Some(existing) = resolver.harvested.get(&key).cloned() {
            if !tags_equal(&existing, &tag) {
                let (defining, host_prev) =
                    harvest_sources.get(&key).cloned().unwrap_or((None, None));
                return Err(typing_diag::typing_harvest_collision(
                    &req.name,
                    &describe_harvest_source(&defining, &host_prev),
                    &describe_harvest_source(&req.defining, &req.host),
                ));
            }
            // Same shape: idempotent, first wins.
            continue;
        }
        harvest_sources.insert(key.clone(), (req.defining.clone(), req.host.clone()));
        resolver.harvest_hops.insert(key.clone(), hops);
        resolver.harvested.insert(key, tag);
    }
    let mut units: Vec<&String> = raw_bare.keys().collect();
    units.sort();
    let mut bound_by_unit: HashMap<String, Vec<super::type_binder::BoundTypeAlias>> =
        HashMap::new();
    for unit in units {
        let names = &raw_bare[unit];
        // Sorted for deterministic resolution: HashMap order is random
        // per process and the first failure wins, so chain heads
        // (`A0`) resolve before their tails and depth budgets trip
        // instead of being masked by leaf errors. The bound vector is
        // re-sorted into source `(line, col)` order below so retention
        // matches declaration order like `func_sigs` and `binds`.
        let mut ordered: Vec<&String> = names.keys().collect();
        ordered.sort();
        let mut bound: Vec<super::type_binder::BoundTypeAlias> = Vec::with_capacity(ordered.len());
        for name in ordered {
            // Every failure propagates: broken exports fail the closure
            // even when unused. No poison, no silent skips. Coordinates
            // ride the spelled value, so no parallel map can skew.
            let spelled = &names[name];
            let tag = resolver.resolve_bare(unit, name, 0)?;
            bound.push(super::type_binder::BoundTypeAlias {
                name: (*name).clone(),
                tag,
                line: spelled.line,
                col: spelled.col,
            });
        }
        bound.sort_by_key(|alias| (alias.line, alias.col));
        // Exact-coverage gate lives with the single enumeration owner:
        // `raw_bare` keys and bound entries match by construction here,
        // so a later table/bound skew fails closed at the consumer.
        bound_by_unit.insert((*unit).clone(), bound);
    }
    let mut bare_tags: HashMap<String, HashMap<String, TypeTag>> = HashMap::new();
    for (unit, bound) in &bound_by_unit {
        // Every validated unit seeds an entry even with zero local
        // `TYPE` declarations: the lazy `execute_call_entry` rebuild
        // keys off `units` presence, and a missing entry would wipe
        // `harvested` on first call.
        bare_tags.insert(
            unit.clone(),
            super::type_binder::unit_map_from_bound_aliases(bound),
        );
    }
    let harvested = std::mem::take(&mut resolver.harvested);
    // Ensure every unit has an entry (even empty) so scoped lookup
    // fails closed instead of falling back to global aliases.
    for unit in raw_bare.keys() {
        bare_tags.entry(unit.clone()).or_default();
    }
    for importer in targets.keys() {
        bare_tags.entry(importer.clone()).or_default();
    }
    // Entry unit always present for the `None` path.
    bare_tags
        .entry(super::import::ENTRY_UNIT.to_string())
        .or_default();
    drop(resolver);
    type_env.type_registry.units = bare_tags;
    // Merge per-unit harvested imports back into the registry.
    for ((unit, name), tag) in harvested {
        type_env
            .type_registry
            .harvested
            .entry(unit)
            .or_default()
            .insert(name, tag);
    }
    Ok(bound_by_unit)
}

impl TypeSnapshot {
    /// Check one tag against the directories: customs must name a
    /// registered descriptor, shaped tags recurse into fields and
    /// elements, builtins are variants and cannot be misspelled.
    /// Unknown names bail naming the use site and every known type.
    /// Single choke for declaration validity: known customs plus
    /// the VOID position rule. VOID is legal only as a bare function
    /// return (`top_void` covers exactly that call) or as the direct
    /// payload of HANDLE (`HANDLE<VOID>`). Every other position is a
    /// static error naming the site: variable, parameter, record
    /// field, union member, container element, or anything nested
    /// deeper. One recursion serves all declaration sites, so the
    /// rule cannot drift between LET, params, returns, schemas, and
    /// aliases: resolve first, then validate here.
    fn check_tag_known(&self, what: &str, tag: &TypeTag, top_void: bool) -> DiagnosticResult<()> {
        match tag {
            TypeTag::Custom(descriptor) => {
                // Identity against the unified table: a descriptor is
                // known when any module holds its pointer. Never
                // round-trips through bare `desc.name`.
                let mut known = false;
                for owned in self.host_modules.values() {
                    if owned.types.values().any(|entry| match &entry.tag {
                        TypeTag::Custom(live) => std::ptr::eq(*live, *descriptor),
                        _ => false,
                    }) {
                        known = true;
                        break;
                    }
                }
                if !known {
                    // Registration check lists startup descriptors only:
                    // file aliases never belong in the global registry view.
                    let startup: Vec<String> = startup_descriptors()
                        .into_iter()
                        .map(|(name, _)| name.to_string())
                        .collect();
                    return Err(typing_diag::typing_unregistered(
                        what,
                        descriptor.name,
                        &startup,
                    ));
                }
            }
            TypeTag::Void if !top_void => {
                return Err(typing_diag::typing_void_position(what));
            }
            TypeTag::Void => {}
            TypeTag::ListOf(element) => self.check_tag_known(what, element, false)?,
            TypeTag::HandleOf(payload) => self.check_tag_known(what, payload, true)?,
            TypeTag::MapOf(values) => self.check_tag_known(what, values, false)?,
            TypeTag::Record(fields) => {
                for field in fields.iter() {
                    self.check_tag_known(what, &field.ty, false)?;
                }
            }
            // Union members recurse like shaped tags: every member
            // must name a known type, so no unknown hides in a set.
            // A VOID member is never admitted: unions of handles stay
            // inside the payload (HANDLE<INT|STRING>), never at the
            // root or beside a value type.
            TypeTag::Union(_, members) => {
                for member in members.iter() {
                    self.check_tag_known(what, member, false)?;
                }
            }
            // Bare words are variants and cannot be misspelled: every
            // builtin is listed so a new word kind fails here until
            // its directory rule is explicit.
            TypeTag::String
            | TypeTag::Int
            | TypeTag::Float
            | TypeTag::Bool
            | TypeTag::List
            | TypeTag::Map
            | TypeTag::Pipe
            | TypeTag::Handle
            | TypeTag::Duration
            | TypeTag::Path
            | TypeTag::Semaphore
            | TypeTag::Permit
            | TypeTag::Any => {}
        }
        Ok(())
    }

    /// Declaration-site gate for everything that is not a function
    /// return: LET bindings, parameters, schemas, aliases at use.
    /// Single choke so the VOID position rule cannot drift between
    /// the static checker and runtime definition paths.
    pub fn check_declaration_tag(&self, what: &str, tag: &TypeTag) -> DiagnosticResult<()> {
        self.check_tag_known(what, tag, false)
    }

    /// Return-position gate: bare VOID is legal here (and only
    /// here, besides HANDLE payloads). Same single recursion as
    /// every other declaration site.
    pub fn check_return_tag(&self, what: &str, tag: &TypeTag) -> DiagnosticResult<()> {
        self.check_tag_known(what, tag, true)
    }

    /// Resolve a descriptor by qualified `MODULE::NAME`, or `None`.
    /// Bare names never resolve here, except builtins: callers resolve
    /// bare via imports first, then confirm identity via
    /// `check_tag_known`. Builtins describe through the gated `STD`
    /// entries so `TYPE_DESCRIBE("STRING")` keeps working.
    pub fn describe_type(&self, name: &str) -> Option<&'static TypeDescriptor> {
        if let Some((module, base)) = name.split_once(MODULE_SEPARATOR) {
            if base.contains(MODULE_SEPARATOR) {
                return None;
            }
            let owned = self.host_modules.get(module)?;
            return match owned.types.get(base).map(|entry| entry.tag.clone())? {
                TypeTag::Custom(descriptor) => Some(descriptor),
                _ => None,
            };
        }
        TypeTag::builtin(name)?;
        match self
            .host_modules
            .get(crate::STD_MODULE_NAME)?
            .types
            .get(name)
            .map(|entry| entry.tag.clone())?
        {
            TypeTag::Custom(descriptor) => Some(descriptor),
            _ => None,
        }
    }

    /// Every registered type name: startup descriptors plus script
    /// aliases. Module-owned types never list here. Scoped listings
    /// (`TYPES()`) show bare for imports.
    /// Unit-scoped type names for error listings: startup descriptors
    /// plus only that unit's aliases. Prevents cross-file leakage in
    /// `unknown type` diagnostics.
    pub fn type_names_for_unit(&self, unit: &str) -> Vec<String> {
        let mut names: Vec<String> = startup_descriptors()
            .into_iter()
            .map(|(name, _)| name.to_string())
            .collect();
        for name in self.alias_names_for_unit(unit) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }

    /// Direct qualified host tag for `MODULE::NAME` from the unified
    /// per-module table. Single owner for the direct qualified read.
    pub(crate) fn qualified_host_tag(&self, qualified: &str) -> Option<TypeTag> {
        let (module, base) = qualified.split_once(MODULE_SEPARATOR)?;
        if base.contains(MODULE_SEPARATOR) {
            return None;
        }
        let owned = self.host_modules.get(module)?;
        owned.types.get(base).map(|entry| entry.tag.clone())
    }

    /// Single owner for host-type harvest validation: ownership only,
    /// never caller-scope `resolve_tag`. Returns the owned tag when
    /// `module` owns `name`, `None` otherwise. STD seeds builtin
    /// descriptors, so bare `PIPE` harvests validate and then resolve
    /// to the builtin tag (never the `Custom` descriptor) via the
    /// bypass guards; qualified `S::PIPE` still fails at use.
    pub(super) fn host_harvest_tag(&self, module: &str, name: &str) -> Option<TypeTag> {
        self.qualified_host_tag(&qualify(module, name))
    }

    /// Single owner for host-harvest validation over a name list:
    /// returns the first name `module` does not own, `None` when all
    /// are owned. Ownership-only, never caller-scope `resolve_tag`,
    /// so `STRING` or caller-visible aliases cannot validate a
    /// foreign harvest and no `expect_err` can panic.
    pub(super) fn missing_host_harvest(&self, module: &str, names: &[String]) -> Option<String> {
        names
            .iter()
            .find(|name| self.host_harvest_tag(module, name).is_none())
            .cloned()
    }
}

impl<P: ProcessManager> ExecState<P> {
    /// Resolve a source-level type name via live alias targets.
    /// Impure wrapper around the pure snapshot query: derives
    /// targets from import state, then delegates to
    /// `TypeSnapshot::resolve_tag_with_targets` so LSP and runtime
    /// share one owner. Bare file harvests gate on execution order:
    /// only harvests whose `IMPORT` has run (unit-top raws plus live
    /// scope frames) resolve, so a use before its import fails closed
    /// exactly like the static walk's lexical base.
    pub fn resolve_tag(&self, name: &str) -> DiagnosticResult<TypeTag> {
        let unit = super::import::active_unit_key(self);
        let alias_targets = super::import::unit_alias_targets(self, &unit);
        let exports = Self::module_type_exports(self);
        let visible = super::import::harvest_visible_for_unit(self, &unit);
        let entries = self.visible_harvest_entries_for_unit(&unit);
        // Live scoped bindings resolve at the leaf level inside the
        // snapshot query, so composite spellings (`LIST<T>`,
        // `MAP<k: T>`, unions) and `FUNC` params serve harvested
        // shapes on every path with no verbatim-only fallback.
        self.type_env.resolve_tag_with_targets_visible(
            &unit,
            &alias_targets,
            &exports,
            name,
            Some(&visible),
            Some(&entries),
        )
    }

    /// Unit-scoped resolution for checkers holding only `&ExecState`.
    /// Derives live targets for `unit`, then delegates to the snapshot.
    /// Compile-once fast paths run first: verified unit-top aliases
    /// and executed sited type harvests read retained bound vectors
    /// directly, so post-compile callers serve bound tags without
    /// re-resolving spellings. Misses fall back to the snapshot
    /// query and fail closed there, keeping uncompiled unit tests
    /// and pre-retention compile paths green.
    pub fn resolve_tag_for_unit(&self, unit: &str, name: &str) -> DiagnosticResult<TypeTag> {
        // Bare-name fast path only: the parser owns the spelling
        // shapes (`Spelled::Named` vs generic/union), so qualified
        // and composite spellings fall through to the shared walker
        // instead of restating its `<...>` / `|` syntax here.
        // `MODULE_SEPARATOR` stays the single owner for `::`.
        if let Ok(Spelled::Named(bare)) = parse_spelling(name)
            && !bare.contains(MODULE_SEPARATOR)
        {
            // Builtins never touch harvest state: they resolve
            // globally without heap allocation, so skip both the
            // verified alias probe and the executed-site build.
            if let Some(tag) = TypeTag::builtin(&bare) {
                return Ok(tag);
            }
            if let Some(tag) =
                self.closure
                    .verified_unit_top_alias_tag(unit, &self.executed_import_sites, &bare)
            {
                return Ok(tag.clone());
            }
            // Non-harvesting units skip the executed-site build
            // entirely: no edges, no heap set, straight to the
            // snapshot query below.
            if self
                .closure
                .type_harvests
                .get(unit)
                .is_some_and(|edges| !edges.is_empty())
            {
                let executed = super::import::executed_import_sites_for_unit(self, unit);
                if let Some(tag) =
                    self.closure
                        .executed_type_harvest_tag(&self.type_env, unit, &executed, &bare)
                {
                    return Ok(tag);
                }
            }
        }
        let alias_targets = super::import::unit_alias_targets(self, unit);
        let exports = Self::module_type_exports(self);
        let entries = self.visible_harvest_entries_for_unit(unit);
        self.type_env.resolve_tag_with_targets_visible(
            unit,
            &alias_targets,
            &exports,
            name,
            None,
            Some(&entries),
        )
    }

    /// Type exports per file key from live modules.
    pub(crate) fn module_type_exports(state: &ExecState<P>) -> HashMap<String, Vec<String>> {
        module_type_exports_map(state)
    }

    pub fn schema_names(&self) -> Vec<String> {
        self.type_env.schema_names()
    }

    pub fn alias_names_for_unit(&self, unit: &str) -> Vec<String> {
        self.type_env.alias_names_for_unit(unit)
    }

    /// Single owner for visible harvest-entry lookup: live scope frames
    /// (newest first, at/above the call floor), then unit-top harvests.
    /// Every reader projects from the returned entry instead of
    /// restating the walk, so frame order cannot drift between them.
    pub(super) fn harvest_entry_for_unit(
        &self,
        unit: &str,
        name: &str,
    ) -> Option<&super::state::HarvestEntry> {
        let lookup = super::state::HarvestKey(name.to_string());
        let live_floor = super::import::call_frame_targets_and_floor(self, unit).1;
        for frame in self.scope_harvest_frames.iter().rev() {
            if frame.unit == unit
                && frame.depth >= live_floor
                && let Some(entry) = frame.entries.get(&lookup)
            {
                return Some(entry);
            }
        }
        self.unit_top_harvests
            .get(unit)
            .and_then(|m| m.get(&lookup))
    }

    /// Visible live harvest bindings for `unit`: unit-top harvests
    /// plus live scope frames (newest first, at/above the call
    /// floor), first-wins. Pre-gated, so snapshot leaf resolution
    /// serves shapes without re-checking visibility. Single owner
    /// for the merge; snapshot queries project from here instead of
    /// restating the frame walk.
    pub(crate) fn visible_harvest_entries_for_unit(
        &self,
        unit: &str,
    ) -> super::state::HarvestBindings {
        let mut out: super::state::HarvestBindings = HashMap::new();
        let live_floor = super::import::call_frame_targets_and_floor(self, unit).1;
        for frame in self.scope_harvest_frames.iter().rev() {
            if frame.unit != unit || frame.depth < live_floor {
                continue;
            }
            for (key, entry) in &frame.entries {
                out.entry(key.0.clone()).or_insert_with(|| entry.clone());
            }
        }
        if let Some(top) = self.unit_top_harvests.get(unit) {
            for (key, entry) in top {
                out.entry(key.0.clone()).or_insert_with(|| entry.clone());
            }
        }
        out
    }

    pub fn alias_target_for_unit(&self, unit: &str, name: &str) -> Option<String> {
        // Qualified `ALIAS::TYPE` reads resolve from the unit-top map
        // directly (never listed in TYPES(), but introspectable where
        // `LET` succeeds): check live scope frames first, then
        // unit-top harvests, then locals.
        if name.contains(MODULE_SEPARATOR) {
            if let Some(entry) = self.harvest_entry_for_unit(unit, name) {
                return Some(entry.raw.0.clone());
            }
            return self.type_env.raw_alias_target_for_unit(unit, name);
        }
        // Bare names introspect when visible: local aliases plus live
        // harvests (unit-top or scope at/above the call floor).
        // Unimported, unwound, or hidden caller frames stay invisible.
        if self
            .type_env
            .alias_names_for_unit(unit)
            .iter()
            .any(|n| n == name)
            && let Some(target) = self.type_env.raw_alias_target_for_unit(unit, name)
        {
            return Some(target);
        }
        // Entry existence is visibility: the owner already unions live
        // frames with unit-top harvests, so no separate visible-set
        // check is needed here.
        if let Some(entry) = self.harvest_entry_for_unit(unit, name) {
            return Some(entry.raw.0.clone());
        }
        None
    }

    /// Whether the visible harvest entry for `(unit, name)` came from
    /// a host module. Checks live scope frames (at/above the call
    /// floor) first, then unit-top harvests: a bare-harvested host
    /// `RecordSchema` reports as record schema in `TYPE_DESCRIBE`,
    /// while file harvests and local aliases report as script
    /// aliases even when raw spellings coincide.
    pub fn is_host_harvest_for_unit(&self, unit: &str, name: &str) -> bool {
        self.harvest_entry_for_unit(unit, name)
            .is_some_and(|entry| entry.from_host)
    }

    pub fn resolve_tag_with_targets(
        &self,
        unit: &str,
        alias_targets: &AliasTargets,
        exports: &HashMap<String, Vec<String>>,
        name: &str,
    ) -> DiagnosticResult<TypeTag> {
        self.type_env
            .resolve_tag_with_targets(unit, alias_targets, exports, name)
    }

    /// Order-sensitive target-explicit resolution: `harvest_visible`
    /// names the bare file-harvest names visible at this position
    /// (`None` keeps every harvest visible), plus the live scoped
    /// bindings for leaf-level shapes. The static top-level
    /// walk passes its accumulated walk-order set; every other path
    /// keeps the unrestricted query above.
    pub fn resolve_tag_with_targets_visible(
        &self,
        unit: &str,
        alias_targets: &AliasTargets,
        exports: &HashMap<String, Vec<String>>,
        name: &str,
        harvest_visible: Option<&HashSet<String>>,
    ) -> DiagnosticResult<TypeTag> {
        let entries = self.visible_harvest_entries_for_unit(unit);
        self.type_env.resolve_tag_with_targets_visible(
            unit,
            alias_targets,
            exports,
            name,
            harvest_visible,
            Some(&entries),
        )
    }

    pub(super) fn set_raw_aliases_for_unit(&mut self, unit: &str, next: HashMap<String, String>) {
        self.type_env.set_raw_aliases_for_unit(unit, next);
    }

    pub fn check_declaration_tag(&self, what: &str, tag: &TypeTag) -> DiagnosticResult<()> {
        self.type_env.check_declaration_tag(what, tag)
    }

    pub fn check_return_tag(&self, what: &str, tag: &TypeTag) -> DiagnosticResult<()> {
        self.type_env.check_return_tag(what, tag)
    }

    pub fn describe_type(&self, name: &str) -> Option<&'static TypeDescriptor> {
        self.type_env.describe_type(name)
    }

    pub fn type_names_for_unit(&self, unit: &str) -> Vec<String> {
        self.type_env.type_names_for_unit(unit)
    }

    /// Fail fast when any registered function declares param or return
    /// type names outside the type directory. Runs once per run before
    /// the first step executes: param arity and `LET` coercion already
    /// check values at use time, but a typo'd `returns` label otherwise
    /// lives forever as a lie in `DESCRIBE` output and generated
    /// references. Unknown names bail listing every known type. A
    /// closed `allowed` set without a type is rejected too: the set
    /// only means something alongside the `STRING` check that enforces
    /// it, so hand-built entries cannot render a set they never check.
    pub fn validate_function_type_tags(&self) -> DiagnosticResult<()> {
        for meta in self.functions.all_metas() {
            if let Some(params) = meta.params.as_deref() {
                for (position, param) in params.iter().enumerate() {
                    if let Some(expected) = param.param_type.as_ref() {
                        let what = format!("param '{}' of '{}'", param.name, meta.name);
                        self.type_env.check_tag_known(&what, expected, false)?;
                    }
                    if param.param_type.is_none() && param.allowed.is_some() {
                        return Err(typing_diag::func_param_values_without_type(
                            &param.name,
                            &meta.name,
                        ));
                    }
                    if param.optional {
                        // Omission fills an empty MAP, so only trailing
                        // MAP params qualify: anything else would fill a
                        // value the caller never chose.
                        let trails = params[position..].iter().all(|later| later.optional);
                        if !trails {
                            return Err(typing_diag::func_optional_before_required(
                                &param.name,
                                &meta.name,
                            ));
                        }
                        // Omission fills an empty MAP, so the param type
                        // must admit one: checked semantically (empty MAP
                        // against the type) instead of naming admissible
                        // constructors, so defaulted shapes and unions
                        // qualify exactly when the fill verifies.
                        let fills = param.param_type.as_ref().is_some_and(|expected| {
                            check_value(expected, &Value::map(std::collections::BTreeMap::new()))
                                .is_ok()
                        });
                        if !fills {
                            return Err(typing_diag::func_optional_without_map(
                                &param.name,
                                &meta.name,
                            ));
                        }
                    }
                }
            }
            if let Some(returns) = meta.returns.as_ref() {
                let what = format!("return of '{}'", meta.name);
                self.type_env.check_tag_known(&what, returns, true)?;
            }
        }
        Ok(())
    }
}
