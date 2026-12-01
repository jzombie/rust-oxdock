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
struct TargetScope<'a> {
    unit: &'a str,
    alias_targets: &'a AliasTargets,
    exports: &'a HashMap<String, Vec<String>>,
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

    /// Unit-scoped alias names: only aliases defined in `unit` plus
    /// bare harvests visible to `unit`. Single owner for leak-free
    /// discovery so file-private `TYPE`s never leak across units.
    /// Unions raw spellings, resolved units, and harvested imports:
    /// raw covers pre-build introspection, resolved covers the
    /// frozen tables.
    pub fn alias_names_for_unit(&self, unit: &str) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        if let Some(map) = self.raw_aliases.get(unit) {
            names.extend(map.keys().cloned());
        }
        if let Some(map) = self.type_registry.units.get(unit) {
            for name in map.keys() {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
        }
        if let Some(map) = self.type_registry.harvested.get(unit) {
            for name in map.keys() {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
        }
        names.sort();
        names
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
    pub fn resolve_tag_with_targets(
        &self,
        unit: &str,
        alias_targets: &AliasTargets,
        exports: &HashMap<String, Vec<String>>,
        name: &str,
    ) -> DiagnosticResult<TypeTag> {
        let canonical = canonicalize_spelling(name);
        let scope = TargetScope {
            unit,
            alias_targets,
            exports,
        };
        if canonical.contains('<') || canonical.contains('|') {
            return self.resolve_spelling_with_targets(&scope, &canonical, 0);
        }
        self.resolve_named_with_targets(&scope, &canonical, 0)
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
            typing_diag::typing_unknown(
                &format!(
                    "{}{MODULE_SEPARATOR}{alias}{MODULE_SEPARATOR}{base}",
                    scope.unit
                ),
                &self.type_names_for_unit(scope.unit),
                &self.schema_names(),
                &self.alias_names_for_unit(scope.unit),
            )
        };
        // Qualified builtins never resolve: `MOD::STRING` fails closed
        // even when `MOD` is imported. Bare builtins stay global via
        // `bare_builtin_host_schema`; hosts cannot shadow them.
        if TypeTag::builtin(base).is_some() {
            return Err(unknown());
        }
        let Some(entries) = scope.alias_targets.get(alias) else {
            // No alias binding: unimported hosts stay invisible. Fail
            // closed instead of falling back to a global host map.
            return Err(unknown());
        };
        {
            // File-bound aliases resolve strictly through file targets:
            // when any file target exists, host branches never mix in.
            let has_file = entries.iter().any(|t| t.file.is_some());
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
                    if has_file {
                        continue;
                    }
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
            return Ok(tag);
        }
        if let Some(tag) = self
            .type_registry
            .harvested
            .get(scope.unit)
            .and_then(|m| m.get(name))
            .cloned()
        {
            return Ok(tag);
        }
        if let Some(outcome) = self.bare_across_imports(scope.alias_targets, name) {
            let tag = outcome?;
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
        Err(typing_diag::typing_unknown(
            name,
            &self.type_names_for_unit(scope.unit),
            &self.schema_names(),
            &self.alias_names_for_unit(scope.unit),
        ))
    }

    /// Resolve one bare or qualified leaf through the frozen tables.
    /// Alias targets loop back through the spelling path, so
    /// `LIST<PERSON>` combines; each alias hop costs 1 of the shared
    /// depth budget and repeats bail naming the cycle.
    fn resolve_named_with_targets(
        &self,
        scope: &TargetScope<'_>,
        name: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        if depth > MAX_GENERIC_DEPTH {
            return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
        }
        if let Some((alias, base)) = name.split_once(MODULE_SEPARATOR) {
            // Bare LIST/MAP/HANDLE never qualified: reject like bare.
            check_bare_payload(base)?;
            return self.resolve_qualified_frozen(scope, alias, base);
        }
        self.resolve_bare_frozen(scope, name, depth)
    }

    /// Resolve one canonical spelling that may carry `<...>` args.
    /// One scoped path for every unit: parse the spelling, then build
    /// a fresh tag per call. No process-global intern table: a cache
    /// keyed on spelling alone would let one unit's `LIST<INNER>`
    /// poison another unit (or another function-local `IMPORT` frame)
    /// sharing the spelling.
    fn resolve_spelling_with_targets(
        &self,
        scope: &TargetScope<'_>,
        canonical: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        let spelled = parse_spelling(canonical)?;
        self.build_rendered_with_targets(scope, &spelled, depth)
    }

    /// Record one alias binding under its defining unit.
    /// Per-unit only: imports never touch another unit's map, so
    /// no save/restore is needed for isolation.
    pub(super) fn register_alias_for_unit(&mut self, unit: &str, name: String, target: String) {
        self.raw_aliases
            .entry(unit.to_string())
            .or_default()
            .insert(name, target);
    }

    /// Replace a unit's whole raw alias map (closure build sets each
    /// unit once from `collect_type_aliases`).
    pub(super) fn set_raw_aliases_for_unit(
        &mut self,
        unit: &str,
        next: HashMap<String, String>,
    ) {
        self.raw_aliases.insert(unit.to_string(), next);
    }

    /// Target-explicit rendering shared by runtime and static check.
    fn build_rendered_with_targets(
        &self,
        scope: &TargetScope<'_>,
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
            Spelled::Named(name) => self.resolve_named_with_targets(scope, name, depth),
            Spelled::Generic { name, args } => {
                self.build_generic_with_targets(scope, name, args, depth)
            }
            Spelled::Union(members) => {
                let mut resolved = Vec::with_capacity(members.len());
                for member in members {
                    resolved.push(self.build_rendered_with_targets(scope, member, depth)?);
                }
                Ok(finish_union(resolved)?)
            }
        }
    }

    /// Target-explicit generic builder shared by runtime and static.
    #[allow(clippy::disallowed_methods)]
    fn build_generic_with_targets(
        &self,
        scope: &TargetScope<'_>,
        name: &str,
        args: &[SpelledField],
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        // Qualified `ALIAS::BASE` heads never build builtins and never
        // strip `ALIAS` blindly. Multi-separator names fail unknown;
        // `LIST`/`MAP`/`HANDLE` heads resolve to name the real problem
        // then fail `no_args`: file-owned `BASE` is a custom type taking
        // no args, and host aliases never own builtin constructors, so
        // the bare `LIST<...>` spelling is the only builder. Single
        // owner with `CleanResolver::resolve_spelled` below.
        if let Some((_alias, base)) = name.split_once(MODULE_SEPARATOR) {
            if base.contains(MODULE_SEPARATOR) {
                return Err(typing_diag::typing_unknown(
                    name,
                    &self.type_names_for_unit(scope.unit),
                    &self.schema_names(),
                    &self.alias_names_for_unit(scope.unit),
                ));
            }
            self.resolve_named_with_targets(scope, name, depth)?;
            return Err(typing_diag::typing_no_args(name));
        }
        if name != LIST_TYPE_NAME && name != MAP_TYPE_NAME && name != HANDLE_TYPE_NAME {
            self.resolve_named_with_targets(scope, name, depth)?;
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
            let payload = self.build_rendered_with_targets(scope, payload, depth + 1)?;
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
            let element = self.build_rendered_with_targets(scope, element, depth + 1)?;
            return Ok(TypeTag::ListOf(std::sync::Arc::new(element)));
        }
        if name == MAP_TYPE_NAME
            && let [
                SpelledField {
                    name: None,
                    ty: inner,
                    ..
                },
            ] = args
        {
            // Homogeneous map: a single bare value type (`MAP<INT>`,
            // `MAP<STRING>`, `MAP<ANY>`) is the unknown-key map with
            // that value type. Named `name: TYPE` fields still build
            // records below; plain `MAP` never resolves.
            let value_tag = self.build_rendered_with_targets(scope, inner, depth + 1)?;
            return Ok(TypeTag::MapOf(std::sync::Arc::new(value_tag)));
        }
        let mut fields = Vec::with_capacity(args.len());
        for arg in args {
            let Some(field_name) = arg.name.as_ref() else {
                return Err(typing_diag::typing_map_bare(name));
            };
            let ty = self.build_rendered_with_targets(scope, &arg.ty, depth + 1)?;
            let default = match &arg.default {
                None => None,
                Some(lit) => {
                    let value = lit.to_value();
                    check_value(&ty, &value).map_err(|_| {
                        typing_diag::typing_default_mismatch(
                            field_name,
                            &oxdock_parser::render_structural(&ty),
                        )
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
        // Alias uniqueness: one spelling maps to one field. Canonical
        // names and aliases share one namespace, so a clash fails here
        // naming both sides instead of shadowing at parse time.
        // Owner: typing. Single constructors, stable keys, no ad hoc
        // strings at call sites.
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
}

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

/// Collect top-level `TYPE` alias definitions into the run's
/// alias directory: name to canonical target spelling. Runs
/// before the static pass so forward references resolve
/// run-wide. Duplicates and collisions with builtin, host,
/// schema, and top-level `FUNC` names are static errors
/// naming the offender. Nested `TYPE` steps cannot occur
/// (the parser rejects them); hand-built ones never resolve.
/// Takes only the snapshot so LSP builds aliases without an
/// `ExecState`.
pub fn collect_type_aliases(
    steps: &[Step],
    type_env: &TypeSnapshot,
) -> DiagnosticResult<HashMap<String, String>> {
    let mut func_names = HashSet::new();
    for step in steps {
        if let StepKind::FuncDef { name, .. } = &step.kind {
            func_names.insert(name.clone());
        }
    }
    let mut aliases = HashMap::new();
    for step in steps {
        let StepKind::TypeAlias { name, target } = &step.kind else {
            continue;
        };
        if aliases.contains_key(name) {
            return Err(typing_diag::alias_already_defined(name));
        }
        if TypeTag::builtin(name).is_some() {
            return Err(typing_diag::alias_builtin_collision(name));
        }
        // Script aliases collide with STD host types only: module-owned
        // types need an import and never block a bare alias.
        if let Some(std_types) = type_env.host_modules.get(crate::STD_MODULE_NAME)
            && std_types.types.contains_key(name)
        {
            return Err(typing_diag::alias_host_collision(name));
        }
        if func_names.contains(name) {
            return Err(typing_diag::alias_func_collision(name));
        }
        aliases.insert(name.clone(), canonicalize_spelling(target));
    }
    Ok(aliases)
}

/// One bare `IMPORT [TYPE T FROM "file"]` harvest request: the
/// importing unit, the defining file key and the host module name
/// (`None` for file harvests, `Some` for host harvests; exactly one
/// is set). Bare names collide closure-wide across units (mirroring the
/// runtime bare-global merge) while resolution stays per importing unit.
pub struct HarvestRequest {
    pub importer: String,
    pub defining: Option<String>,
    pub host: Option<String>,
    pub name: String,
}

/// Clean per-unit resolver: resolves a bare name in its defining
/// unit's namespace (locals plus that unit's own qualified imports
/// plus harvested globals plus host/builtins), never caller entries.
/// Stores `TypeTag` directly so defaults and field aliases survive.
/// Every failure propagates: broken exports fail the closure even
/// when unused, so no dead code hides a bad shape.
struct CleanResolver<'a> {
    state: &'a TypeSnapshot,
    raw_bare: &'a HashMap<String, HashMap<String, String>>,
    targets: &'a HashMap<String, super::native::AliasTargets>,
    exports: &'a HashMap<String, Vec<String>>,
    harvests: HashMap<(String, String), (Option<String>, Option<String>)>,
    bare_cache: HashMap<(String, String), TypeTag>,
    stack: Vec<(String, String)>,
    harvested: HashMap<(String, String), TypeTag>,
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
                return Err(typing_diag::typing_unknown(
                    name,
                    &self.state.type_names_for_unit(importer),
                    &self.state.schema_names(),
                    &self.state.alias_names_for_unit(importer),
                ));
            }
            return self.resolve_bare(fkey, name);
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
        Err(typing_diag::typing_unknown(
            name,
            &self.state.type_names_for_unit(importer),
            &self.state.schema_names(),
            &self.state.alias_names_for_unit(importer),
        ))
    }

    fn resolve_bare(&mut self, unit: &str, name: &str) -> DiagnosticResult<TypeTag> {
        let key = (unit.to_string(), name.to_string());
        if let Some(hit) = self.bare_cache.get(&key) {
            return Ok(hit.clone());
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
        if let Some(target) = self.raw_bare.get(unit).and_then(|m| m.get(name)).cloned() {
            self.stack.push((unit.to_string(), name.to_string()));
            let spelled = parse_spelling(&target)?;
            let out = self.resolve_spelled(unit, &spelled, 0);
            self.stack.pop();
            let tag = out?;
            self.bare_cache.insert(key, tag.clone());
            return Ok(tag);
        }
        if let Some(tag) = self.harvested.get(&key).cloned() {
            return Ok(tag);
        }
        // Bare harvests resolve on demand in the importing unit's
        // namespace (single pass: no build-then-lift-then-rebuild).
        // Cycles thread through `self.stack` like every other alias
        // hop; genuinely unknown names fail closed below with zero
        // suppression. Harvests stay per-unit, so one file's bare
        // import never leaks into a sibling.
        if let Some((defining, host)) = self.harvests.get(&key).cloned() {
            self.stack.push((unit.to_string(), name.to_string()));
            let out = self.harvest_tag(unit, &defining, &host, name);
            self.stack.pop();
            let tag = out?;
            self.harvested.insert(key.clone(), tag.clone());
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
        Err(typing_diag::typing_unknown(
            &format!("{unit}{MODULE_SEPARATOR}{name}"),
            &self.state.type_names_for_unit(unit),
            &self.state.schema_names(),
            &self.state.alias_names_for_unit(unit),
        ))
    }

    fn resolve_spelled(
        &mut self,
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
            Spelled::Named(name) => {
                if let Some((alias, base)) = name.split_once(MODULE_SEPARATOR) {
                    self.resolve_qualified(unit, alias, base)
                } else {
                    self.resolve_bare(unit, name)
                }
            }
            Spelled::Generic { name, args } => {
                if name == LIST_TYPE_NAME {
                    let [field] = args.as_slice() else {
                        return Err(typing_diag::typing_list_arity());
                    };
                    if field.name.is_some() {
                        return Err(typing_diag::typing_list_arity());
                    }
                    let inner = self.resolve_spelled(unit, &field.ty, depth + 1)?;
                    return Ok(TypeTag::ListOf(std::sync::Arc::new(inner)));
                }
                if name == HANDLE_TYPE_NAME {
                    let [field] = args.as_slice() else {
                        return Err(typing_diag::typing_handle_arity());
                    };
                    if field.name.is_some() {
                        return Err(typing_diag::typing_handle_arity());
                    }
                    let inner = self.resolve_spelled(unit, &field.ty, depth + 1)?;
                    return Ok(TypeTag::HandleOf(std::sync::Arc::new(inner)));
                }
                if name == MAP_TYPE_NAME {
                    if let [field] = args.as_slice()
                        && field.name.is_none()
                    {
                        let inner = self.resolve_spelled(unit, &field.ty, depth + 1)?;
                        return Ok(TypeTag::MapOf(std::sync::Arc::new(inner)));
                    }
                    let mut fields = Vec::with_capacity(args.len());
                    for arg in args {
                        let Some(fname) = arg.name.as_ref() else {
                            return Err(typing_diag::typing_map_bare(name));
                        };
                        let ty = self.resolve_spelled(unit, &arg.ty, depth + 1)?;
                        let default = match &arg.default {
                            None => None,
                            Some(lit) => {
                                let v = lit.to_value();
                                check_value(&ty, &v).map_err(|_| {
                                    typing_diag::typing_default_mismatch(
                                        fname,
                                        &render_structural(&ty),
                                    )
                                })?;
                                Some(v)
                            }
                        };
                        fields.push(Field {
                            name: fname.clone(),
                            ty,
                            docs: "",
                            optional: arg.optional,
                            default,
                            alias: arg.alias.clone(),
                        });
                    }
                    // Alias uniqueness mirrors `build_rendered`.
                    {
                        use std::collections::HashSet;
                        let mut seen = HashSet::new();
                        for f in &fields {
                            if !seen.insert(f.name.clone()) {
                                return Err(typing_diag::alias_func_collision(&f.name));
                            }
                            if let Some(a) = &f.alias
                                && !seen.insert(a.clone())
                            {
                                return Err(typing_diag::alias_func_collision(a));
                            }
                        }
                    }
                    return Ok(TypeTag::Record(std::sync::Arc::from(fields)));
                }
                // Any other head resolves to name the real problem.
                // Qualified heads never strip `ALIAS` blindly and never
                // build builtins: multi-separator names fail unknown, and
                // `LIST`/`MAP`/`HANDLE` heads resolve to name the real
                // problem then fail `no_args`. Host aliases never own
                // builtin constructors, so bare `LIST<...>` is the only
                // builder. Single owner with
                // `ExecState::build_generic_with_targets` above.
                if let Some((alias, base)) = name.split_once(MODULE_SEPARATOR) {
                    if base.contains(MODULE_SEPARATOR) {
                        return Err(typing_diag::typing_unknown(
                            name,
                            &self.state.type_names_for_unit(unit),
                            &self.state.schema_names(),
                            &self.state.alias_names_for_unit(unit),
                        ));
                    }
                    let _ = self.resolve_qualified(unit, alias, base)?;
                    return Err(typing_diag::typing_no_args(name));
                }
                let _ = self.resolve_bare(unit, name)?;
                Err(typing_diag::typing_no_args(name))
            }
            Spelled::Union(members) => {
                let mut out = Vec::with_capacity(members.len());
                for m in members {
                    out.push(self.resolve_spelled(unit, m, depth)?);
                }
                finish_union(out)
            }
        }
    }

    fn resolve_qualified(
        &mut self,
        importer_unit: &str,
        alias: &str,
        base: &str,
    ) -> DiagnosticResult<TypeTag> {
        let unknown = || {
            typing_diag::typing_unknown(
                &format!("{importer_unit}{MODULE_SEPARATOR}{alias}{MODULE_SEPARATOR}{base}"),
                &self.state.type_names_for_unit(importer_unit),
                &self.state.schema_names(),
                &self.state.alias_names_for_unit(importer_unit),
            )
        };
        if TypeTag::builtin(base).is_some() {
            return Err(unknown());
        }
        let targets = self.targets.get(importer_unit);
        let Some(entries) = targets.and_then(|m| m.get(alias)) else {
            // No alias binding: unimported hosts stay invisible.
            return Err(unknown());
        };
        // File-bound aliases resolve strictly through file targets:
        // when any file target exists, host branches never mix in.
        let has_file = entries.iter().any(|t| t.file.is_some());
        let mut matches: Vec<(TypeTag, Option<oxdock_parser::GuardExpr>)> = Vec::new();
        for target in entries {
            if let Some(fkey) = &target.file {
                let exported = self.exports.get(fkey);
                let is_exported = exported.is_some_and(|v| v.iter().any(|e| e == base));
                if !is_exported {
                    continue;
                }
                let tag = self.resolve_bare(fkey, base)?;
                matches.push((tag, target.guard.clone()));
            } else if let Some(host) = &target.host {
                if has_file {
                    continue;
                }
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

/// Build per-unit bare tables directly on a snapshot so LSP can
/// construct type environments without an `ExecState`.
pub fn build_unit_tables(
    type_env: &mut TypeSnapshot,
    raw_bare: &HashMap<String, HashMap<String, String>>,
    targets: &HashMap<String, super::native::AliasTargets>,
    exports: &HashMap<String, Vec<String>>,
    harvests: &[HarvestRequest],
) -> DiagnosticResult<()> {
    let mut bare_tags: HashMap<String, HashMap<String, TypeTag>> = HashMap::new();
    // Bare harvests collide closure-wide (same name from distinct
    // sources fails), mirroring the per-unit collision check at
    // runtime. Resolution stays per-unit below so qualified reads
    // never leak through unrelated harvests.
    let mut harvest_sources: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    for req in harvests {
        match harvest_sources.get(&req.name) {
            None => {
                harvest_sources.insert(req.name.clone(), (req.defining.clone(), req.host.clone()));
            }
            Some((defining, host)) if defining == &req.defining && host == &req.host => {
                // Same source harvested twice: idempotent.
            }
            Some((defining, host)) => {
                return Err(typing_diag::typing_harvest_collision(
                    &req.name,
                    &describe_harvest_source(defining, host),
                    &describe_harvest_source(&req.defining, &req.host),
                ));
            }
        }
    }
    let mut harvest_map: HashMap<(String, String), (Option<String>, Option<String>)> =
        HashMap::new();
    for req in harvests {
        harvest_map.insert(
            (req.importer.clone(), req.name.clone()),
            (req.defining.clone(), req.host.clone()),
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
        harvested: type_env
            .type_registry
            .harvested
            .iter()
            .flat_map(|(unit, map)| {
                map.iter()
                    .map(|(name, tag)| ((unit.clone(), name.clone()), tag.clone()))
            })
            .collect(),
    };
    // Eager file-harvest roots first: every file harvest resolves up
    // front through the same `harvest_tag` owner the on-demand path
    // uses, so both `TYPE` definitions referencing harvests and later
    // use sites (`LET`, params) see them in this single pass. Nested
    // harvests recurse with cycle detection; anything unresolvable
    // fails the closure here even when unused. Host harvests skip
    // this pass: the runtime import gate owns their "no such TYPE"
    // report, and use sites resolve them per-unit on demand.
    for req in harvests {
        if req.defining.is_none() {
            continue;
        }
        let key = (req.importer.clone(), req.name.clone());
        if resolver.harvested.contains_key(&key) {
            continue;
        }
        let tag = resolver.harvest_tag(&req.importer, &req.defining, &req.host, &req.name)?;
        resolver.harvested.insert(key, tag);
    }
    for (unit, names) in raw_bare {
        // Sorted for deterministic builds: HashMap order is random
        // per process and the first failure wins, so chain heads
        // (`A0`) resolve before their tails and depth budgets trip
        // instead of being masked by leaf errors.
        let mut ordered: Vec<&String> = names.keys().collect();
        ordered.sort();
        for name in ordered {
            // Every failure propagates: broken exports fail the closure
            // even when unused. No poison, no silent skips.
            let tag = resolver.resolve_bare(unit, name)?;
            bare_tags
                .entry(unit.clone())
                .or_default()
                .insert(name.clone(), tag);
        }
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
    Ok(())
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
    /// `module` owns `name`, `None` otherwise (builtins included: they
    /// are global, not harvestable from arbitrary modules).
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
    /// share one owner.
    pub fn resolve_tag(&self, name: &str) -> DiagnosticResult<TypeTag> {
        let unit = super::import::active_unit_key(self);
        let alias_targets = super::import::unit_alias_targets(self, &unit);
        let exports = Self::module_type_exports(self);
        self.type_env
            .resolve_tag_with_targets(&unit, &alias_targets, &exports, name)
    }

    /// Unit-scoped resolution for checkers holding only `&ExecState`.
    /// Derives live targets for `unit`, then delegates to the snapshot.
    pub fn resolve_tag_for_unit(&self, unit: &str, name: &str) -> DiagnosticResult<TypeTag> {
        let alias_targets = super::import::unit_alias_targets(self, unit);
        let exports = Self::module_type_exports(self);
        self.type_env
            .resolve_tag_with_targets(unit, &alias_targets, &exports, name)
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

    pub fn alias_target_for_unit(&self, unit: &str, name: &str) -> Option<String> {
        // Only visible aliases introspect: file-private aliases from
        // other units stay invisible by construction.
        if !self
            .type_env
            .alias_names_for_unit(unit)
            .iter()
            .any(|n| n == name)
        {
            return None;
        }
        self.type_env.raw_alias_target_for_unit(unit, name)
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

    pub(super) fn register_alias_for_unit(&mut self, unit: &str, name: String, target: String) {
        self.type_env.register_alias_for_unit(unit, name, target);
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
