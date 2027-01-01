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
    MAX_GENERIC_DEPTH, MODULE_SEPARATOR, REST_MARKER, SCRIPT_MODULE_NAME, Spelled, SpelledField,
    Step, StepKind, canonicalize_spelling, parse_spelling, qualify, render_literal_member,
    render_structural, split_qualified,
};
use oxdock_process::ProcessManager;

use super::closure::{ImportDirective, ImportSiteSet, LoweredStep, SitedDirective};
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
pub(super) fn tag_nesting_depth(tag: &TypeTag) -> usize {
    match tag {
        TypeTag::ListOf(inner) | TypeTag::MapOf(inner) | TypeTag::HandleOf(inner) => {
            1 + tag_nesting_depth(inner)
        }
        TypeTag::Record(fields, _) => {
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
pub(super) const DECLARATION_SITE: &str = "declaration";

/// Single owner for bare `LIST`/`MAP`/`HANDLE` rejection. Every bare
/// and qualified-base lookup routes here, so a new bare container
/// spells its error once. Returns `Err` for bare containers, `Ok`
/// otherwise.
pub(super) fn check_bare_payload(name: &str) -> DiagnosticResult<()> {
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
        (TypeTag::Record(f1, open1), TypeTag::Record(f2, open2)) => {
            open1 == open2 && record_fields_equal(f1, f2)
        }
        (TypeTag::ListOf(x), TypeTag::ListOf(y))
        | (TypeTag::MapOf(x), TypeTag::MapOf(y))
        | (TypeTag::HandleOf(x), TypeTag::HandleOf(y)) => tags_equal(x, y),
        (TypeTag::Union(_, xs), TypeTag::Union(_, ys)) => {
            xs.len() == ys.len()
                && xs.iter().all(|x| ys.iter().any(|y| tags_equal(x, y)))
                && ys.iter().all(|y| xs.iter().any(|x| tags_equal(x, y)))
        }
        (TypeTag::LiteralUnion(_, xs), TypeTag::LiteralUnion(_, ys)) => {
            xs.len() == ys.len()
                && xs.iter().all(|x| ys.contains(x))
                && ys.iter().all(|y| xs.contains(y))
        }
        (TypeTag::String, TypeTag::String)
        | (TypeTag::Int, TypeTag::Int)
        | (TypeTag::Float, TypeTag::Float)
        | (TypeTag::Bool, TypeTag::Bool)
        | (TypeTag::Null, TypeTag::Null)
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

/// Explicit runtime value conversion. Single enum so the static
/// admission table and the runtime executor cannot drift: every
/// scalar pair the binder admits names the op applied at execution.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CoercionOp {
    Identity,
    VerifyShape,
    StringToBool,
    StringToDuration,
    StringToPath,
    IntToString,
    IntToFloat,
    IntToBool,
    FloatToString,
    BoolToString,
    DurationToString,
    PathToString,
}

/// Which runtime conversions a position may perform. Static
/// admission and the runtime boundary share one policy value, so
/// a position never accepts a pair its runtime does not execute.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CoercionPolicy {
    /// Zero-conversion structural match only (container interiors).
    IdentityOnly,
    /// Identity plus `STRING`/`PATH` normalization (`RETURN` in
    /// `FUNC` bodies and `ASYNC` tasks, whose runtime exits apply
    /// exactly those ops).
    TextNormalizing,
    /// Full bind/argument coercion (`LET`, call arguments, `AWAIT`).
    BindOrArg,
}

impl CoercionOp {
    pub(crate) fn allowed_in(self, policy: CoercionPolicy) -> bool {
        match policy {
            CoercionPolicy::IdentityOnly => matches!(self, Self::Identity),
            CoercionPolicy::TextNormalizing => {
                matches!(
                    self,
                    Self::Identity | Self::StringToPath | Self::PathToString
                )
            }
            CoercionPolicy::BindOrArg => true,
        }
    }
}

/// Bundled inputs for [`plan_coercion`]: the flowing tag and the
/// declared slot. One struct so call sites never restate the pair.
pub(crate) struct CoercionPlanInput<'a> {
    pub(crate) actual: &'a TypeTag,
    pub(crate) expected: &'a TypeTag,
}

/// Whether the pair plans as zero-conversion identity. Container
/// interiors recurse through here, so an element conversion (for
/// example `PATH` into `LIST<STRING>`) never plans as identity.
fn plan_identity(actual: &TypeTag, expected: &TypeTag) -> bool {
    can_coerce_static(actual, expected, CoercionPolicy::IdentityOnly)
}

/// Record-to-record identity: every expected field is present with
/// an identity-planned type (or is optional), and no extra fields
/// unless the expected record is open (trailing `...`). An open
/// actual never satisfies a closed expected: its runtime value may
/// carry extra keys the closed shape would reject. Presence is
/// zero-conversion: an optional actual field satisfies only an
/// optional expected field, and a missing actual field satisfies
/// only an optional expected field. A missing field against an open
/// actual is not guaranteed absent at runtime (an extra key may
/// carry it with any type), so it satisfies only an optional field
/// whose type admits `ANY`. Defaults never materialize under
/// an identity plan (the runtime `RETURN` exit applies no record
/// fill), so a defaulted expected field admits neither an absent nor
/// an optional actual field here; `LET` and argument positions admit
/// defaulted fields through `check_exact` plus the bind-time default
/// fill instead.
fn record_identity(
    actual: &[oxdock_parser::Field],
    actual_open: bool,
    expected: &[oxdock_parser::Field],
    expected_open: bool,
) -> bool {
    expected
        .iter()
        .all(|ef| match actual.iter().find(|af| af.name == ef.name) {
            Some(af) => plan_identity(&af.ty, &ef.ty) && (ef.optional || !af.optional),
            None => ef.optional && (!actual_open || plan_identity(&TypeTag::Any, &ef.ty)),
        })
        && (expected_open
            || (!actual_open
                && actual
                    .iter()
                    .all(|af| expected.iter().any(|ef| ef.name == af.name))))
}

/// Single owner for coercion admission, static and runtime. Returns
/// the op the runtime executor applies for the pair, `None` when no
/// conversion exists. Covers zero-conversion structural identity
/// (exact tags, `ANY` target, same-constructor containers whose
/// interiors plan as identity, shaped-into-bare widening, and the
/// handle payload rules), the scalar pairs the executor applies,
/// bare-into-shaped narrowing through `VerifyShape` (including
/// `MAP<ANY>` into records), and expected
/// unions (an identity arm wins over a converting arm, so a value
/// keeps its active variant inside `STRING|PATH`). `VOID` plans
/// only against `VOID`. An actual-side union never reaches here at
/// runtime (a runtime word carries one tag); static callers
/// distribute through [`can_coerce_static`]. Every op admits under
/// the full bind/argument policy: position-restricted callers go
/// through [`plan_coercion_for`].
pub(crate) fn plan_coercion(input: &CoercionPlanInput<'_>) -> Option<CoercionOp> {
    plan_coercion_for(input, CoercionPolicy::BindOrArg)
}

/// [`plan_coercion`] under a position policy: expected-union arm
/// selection ignores arms whose op the policy disallows, so arm
/// order never changes admission (`STRING` into `BOOL|PATH` plans
/// `StringToPath` under `TextNormalizing`, never the disallowed
/// `StringToBool`). Non-union pairs plan exactly like
/// [`plan_coercion`]; callers still gate the result with
/// [`CoercionOp::allowed_in`].
pub(crate) fn plan_coercion_for(
    input: &CoercionPlanInput<'_>,
    policy: CoercionPolicy,
) -> Option<CoercionOp> {
    let actual = input.actual;
    let expected = input.expected;
    if matches!(actual, TypeTag::Void) || matches!(expected, TypeTag::Void) {
        return if matches!(actual, TypeTag::Void) && matches!(expected, TypeTag::Void) {
            Some(CoercionOp::Identity)
        } else {
            None
        };
    }
    if matches!(expected, TypeTag::Any) {
        return Some(CoercionOp::Identity);
    }
    if tags_equal(actual, expected) {
        return Some(CoercionOp::Identity);
    }
    if let TypeTag::Union(_, arms) = expected {
        let mut converting: Option<CoercionOp> = None;
        for arm in arms.iter() {
            match plan_coercion_for(
                &CoercionPlanInput {
                    actual,
                    expected: arm,
                },
                policy,
            ) {
                // `Identity` is allowed in every policy, so an
                // identity arm still wins outright; a converting
                // arm latches only when this position may run it.
                Some(CoercionOp::Identity) => return Some(CoercionOp::Identity),
                Some(op) if op.allowed_in(policy) => {
                    converting.get_or_insert(op);
                }
                _ => {}
            }
        }
        return converting;
    }
    match (actual, expected) {
        (TypeTag::String, TypeTag::Bool) => Some(CoercionOp::StringToBool),
        (TypeTag::String, TypeTag::Duration) => Some(CoercionOp::StringToDuration),
        (TypeTag::String, TypeTag::Path) => Some(CoercionOp::StringToPath),
        // Literal sets are strings at runtime: the same scalar
        // conversions decide by value, exactly like `STRING`.
        (TypeTag::LiteralUnion(..), TypeTag::Bool) => Some(CoercionOp::StringToBool),
        (TypeTag::LiteralUnion(..), TypeTag::Duration) => Some(CoercionOp::StringToDuration),
        (TypeTag::LiteralUnion(..), TypeTag::Path) => Some(CoercionOp::StringToPath),
        (TypeTag::Int, TypeTag::String) => Some(CoercionOp::IntToString),
        (TypeTag::Int, TypeTag::Float) => Some(CoercionOp::IntToFloat),
        (TypeTag::Int, TypeTag::Bool) => Some(CoercionOp::IntToBool),
        (TypeTag::Float, TypeTag::String) => Some(CoercionOp::FloatToString),
        (TypeTag::Bool, TypeTag::String) => Some(CoercionOp::BoolToString),
        (TypeTag::Duration, TypeTag::String) => Some(CoercionOp::DurationToString),
        (TypeTag::Path, TypeTag::String) => Some(CoercionOp::PathToString),
        // Closed string sets: a `STRING` word decides by value at
        // runtime (`VerifyShape` re-checks membership), a literal
        // set widens to `STRING` by identity, and a subset set
        // widens to a superset set by identity. Narrowing a set
        // to a non-empty proper subset also plans `VerifyShape`
        // (membership decides by value at runtime, like `STRING`
        // into a set), so a narrower set is never rejected where
        // `STRING` is accepted; disjoint or non-subset sets never
        // plan.
        (TypeTag::String, TypeTag::LiteralUnion(..)) => Some(CoercionOp::VerifyShape),
        (TypeTag::LiteralUnion(..), TypeTag::String) => Some(CoercionOp::Identity),
        (TypeTag::LiteralUnion(_, subset), TypeTag::LiteralUnion(_, superset))
            if subset.iter().all(|member| superset.contains(member)) =>
        {
            Some(CoercionOp::Identity)
        }
        (TypeTag::LiteralUnion(_, superset), TypeTag::LiteralUnion(_, subset))
            if !subset.is_empty()
                && subset.iter().all(|member| superset.contains(member))
                && superset.iter().any(|member| !subset.contains(member)) =>
        {
            Some(CoercionOp::VerifyShape)
        }
        (TypeTag::ListOf(_), TypeTag::List)
        | (TypeTag::Record(..), TypeTag::Map)
        | (TypeTag::MapOf(_), TypeTag::Map) => Some(CoercionOp::Identity),
        (TypeTag::List, TypeTag::ListOf(_)) | (TypeTag::Map, TypeTag::MapOf(_)) => {
            Some(CoercionOp::VerifyShape)
        }
        // `MAP<ANY>`-typed values narrow into records the same way:
        // the runtime shape check decides field by field, so a
        // `LOAD_TOML` result binds straight into its declared
        // record shape with no `ANY` intermediate. Only the
        // explicit unknown element (`ANY`, or `MAP<ANY>` for a map
        // of maps) defers to the runtime walk: a homogeneous
        // element (`STRING`, `INT`, ...) proves its members at
        // every site, taken branch or not, so it never plans here
        // and the exact-shape walk rejects it statically.
        // `VerifyShape` plans only under the bind/argument policy,
        // so `RETURN` and container interiors keep their
        // zero-conversion rejection of unproven shapes.
        (TypeTag::MapOf(a), TypeTag::Record(..)) if matches!(a.as_ref(), TypeTag::Any) => {
            Some(CoercionOp::VerifyShape)
        }
        (TypeTag::MapOf(a), TypeTag::MapOf(e))
            if (matches!(a.as_ref(), TypeTag::Any)
                || matches!(a.as_ref(), TypeTag::MapOf(inner) if matches!(inner.as_ref(), TypeTag::Any)))
                && matches!(e.as_ref(), TypeTag::Record(..)) =>
        {
            Some(CoercionOp::VerifyShape)
        }
        (TypeTag::ListOf(a), TypeTag::ListOf(e))
            if matches!(a.as_ref(), TypeTag::MapOf(inner) if matches!(inner.as_ref(), TypeTag::Any))
                && matches!(e.as_ref(), TypeTag::Record(..)) =>
        {
            Some(CoercionOp::VerifyShape)
        }
        (TypeTag::ListOf(a), TypeTag::ListOf(e)) if plan_identity(a, e) => {
            Some(CoercionOp::Identity)
        }
        (TypeTag::MapOf(a), TypeTag::MapOf(e)) if plan_identity(a, e) => Some(CoercionOp::Identity),
        (TypeTag::HandleOf(a), TypeTag::HandleOf(e)) if plan_identity(a, e) => {
            Some(CoercionOp::Identity)
        }
        (TypeTag::HandleOf(a), TypeTag::Handle) if plan_identity(a, &TypeTag::Any) => {
            Some(CoercionOp::Identity)
        }
        (TypeTag::Handle, TypeTag::HandleOf(e)) if plan_identity(&TypeTag::Any, e) => {
            Some(CoercionOp::Identity)
        }
        (TypeTag::Record(a_fields, a_open), TypeTag::MapOf(e)) => {
            if !a_fields.iter().all(|field| plan_identity(&field.ty, e)) {
                None
            } else if *a_open && !plan_identity(&TypeTag::Any, e) {
                // Extra keys are unchecked by the open shape, so only
                // the runtime walk can verify them against `e`. An
                // `ANY` element admits every unchecked key, so the
                // widening is zero-conversion identity.
                Some(CoercionOp::VerifyShape)
            } else {
                Some(CoercionOp::Identity)
            }
        }
        (TypeTag::Record(a_fields, a_open), TypeTag::Record(e_fields, e_open)) => {
            record_identity(a_fields, *a_open, e_fields, *e_open).then_some(CoercionOp::Identity)
        }
        _ => None,
    }
}

/// Static admission over [`plan_coercion_for`] under a position
/// policy. Static expressions can carry a union actual where a
/// runtime word never does, so union actuals distribute here:
/// every member must admit under the policy. Expected unions
/// resolve inside `plan_coercion_for` under the same policy
/// (identity arm first, disallowed converting arms ignored), so
/// static admission and the runtime boundary plan identically.
pub(crate) fn can_coerce_static(
    actual: &TypeTag,
    expected: &TypeTag,
    policy: CoercionPolicy,
) -> bool {
    if let TypeTag::Union(_, members) = actual {
        return members
            .iter()
            .all(|member| can_coerce_static(member, expected, policy));
    }
    plan_coercion_for(&CoercionPlanInput { actual, expected }, policy)
        .is_some_and(|op| op.allowed_in(policy))
}

/// Single owner for qualified-match collapse: 0 matches unknown, 1 shape
/// returns it, distinct shapes ambiguous. Both frozen and clean resolvers
/// run here so the bodies cannot drift.
pub(super) fn collapse_qualified_matches(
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
/// `local_aliases` carries the live unit-local alias view
/// (`LiveLocalAliases` in `typing.rs`): when present
/// (post-compile execution), the frozen leaf serves bound tags
/// instead of the projected registry table; when absent (bind,
/// static walk, hand-built test tables, unseeded units), the
/// legacy table read stays.
/// `defining_aliases` carries the retained bound vectors for every
/// unit (`RetainedClosure::type_aliases`): when present
/// (post-compile execution), the qualified file-target branch
/// serves the defining file's live unit-top tag instead of the
/// projected registry table; when absent (bind, static walk,
/// hand-built test tables), the legacy table read stays.
struct TargetScope<'a> {
    snapshot: &'a TypeSnapshot,
    unit: &'a str,
    alias_targets: &'a AliasTargets,
    exports: &'a HashMap<String, Vec<String>>,
    harvest_visible: Option<&'a HashSet<String>>,
    harvest_entries: Option<&'a super::state::HarvestBindings>,
    local_aliases: Option<LiveLocalAliases<'a>>,
    defining_aliases: Option<&'a HashMap<String, Vec<super::type_binder::BoundTypeAlias>>>,
}

impl TargetScope<'_> {
    /// Retention-aware `unknown type` diagnostic for this scope:
    /// runtime scopes (`Some` locals) list the live retention
    /// names so hints match `TYPES()`; bind/static scopes (`None`)
    /// keep the legacy table read. Single owner for every frozen
    /// miss, so bare, qualified, and spelled paths cannot drift.
    fn unknown_diag(&self, spelling: &str) -> oxdock_diagnostics::Diagnostic {
        if let Some(locals) = self.local_aliases {
            let names = locals.names();
            self.snapshot.unknown_type_diag_with_alias_names(
                spelling,
                &names,
                Some(self.alias_targets),
                self.harvest_visible,
            )
        } else {
            self.snapshot.unknown_type_diag(
                self.unit,
                spelling,
                Some(self.alias_targets),
                self.harvest_visible,
            )
        }
    }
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
        Err(self.unknown_diag(spelling))
    }
}

/// Borrowed view of a unit's live unit-local aliases: the retained
/// bound vector plus the execution live set. Zero-allocation: the
/// frozen leaf scans for its one name and clones only on a hit, so
/// builtins and qualified spellings never pay for the projection.
#[derive(Clone, Copy)]
pub struct LiveLocalAliases<'a> {
    pub bound: &'a [super::type_binder::BoundTypeAlias],
    pub live: &'a super::type_binder::ScopeSet,
}

impl LiveLocalAliases<'_> {
    /// Sorted bare alias names whose declaring scope is live.
    /// Single owner for the retention name projection: every
    /// listing and diagnostic projects from here, never a restated
    /// loop, so `TYPES()` and `unknown type` hints cannot drift.
    pub(super) fn names(&self) -> Vec<String> {
        if self.live.is_empty() || self.bound.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for alias in self.bound.iter() {
            if alias.scope.is_some_and(|s| self.live.contains(s)) {
                out.push(alias.name.clone());
            }
        }
        out.sort();
        out
    }
}

/// Single owner for startup-plus-aliases type-name assembly:
/// startup descriptors plus the caller-supplied alias names, deduped
/// unsorted (callers sort). Every listing and diagnostic projects
/// from here, so `TYPES()` and `unknown type` hints cannot drift.
fn type_names_from_aliases(alias_names: &[String]) -> Vec<String> {
    let mut names: Vec<String> = startup_descriptors()
        .into_iter()
        .map(|(name, _)| name.to_string())
        .collect();
    for name in alias_names {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    names
}

/// Visibility inputs for target-explicit type resolution: which
/// names the frozen leaf may serve. One bundle for the whole
/// `*_with_targets` family instead of three restated `Option`
/// params at every hop, so the signatures stay under the
/// argument-count lint without an `allow`.
/// `harvest_visible` gates bare file-harvest names (`None` keeps
/// every harvest visible; build phase, body checking, LSP,
/// import-time validation); `harvest_entries` carries the live
/// scoped bindings whose defining-namespace shapes the frozen leaf
/// serves directly; `local_aliases` carries the live unit-local
/// alias view (`LiveLocalAliases` above): `Some` (post-compile
/// execution) serves bound tags instead of the projected registry
/// table, `None` (bind, static walk, hand-built test tables,
/// unseeded units) keeps the legacy table read; `defining_aliases`
/// carries the retained bound vectors for every unit: `Some`
/// (post-compile execution) serves the defining file's live
/// unit-top tag on the qualified file-target branch, `None`
/// (bind, static walk, hand-built test tables) keeps the legacy
/// table read.
#[derive(Clone, Copy, Default)]
pub struct ResolveVisibility<'a> {
    pub harvest_visible: Option<&'a HashSet<String>>,
    pub harvest_entries: Option<&'a super::state::HarvestBindings>,
    pub local_aliases: Option<LiveLocalAliases<'a>>,
    pub defining_aliases: Option<&'a HashMap<String, Vec<super::type_binder::BoundTypeAlias>>>,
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
                        TypeTag::Record(..) => Some(name.clone()),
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
    /// Single source is the raw directory: the persist loop writes
    /// the same `raw_bare` keys the table builder projects, so the
    /// table union could only restate it.
    pub fn alias_names_for_unit(&self, unit: &str) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        if let Some(map) = self.raw_aliases.get(unit) {
            names.extend(
                map.keys()
                    .filter(|k| !k.contains(MODULE_SEPARATOR))
                    .cloned(),
            );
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

    /// Visible harvested bare names for error listings: the live
    /// visible set itself, gated by `harvest_visible` when present.
    /// `None` lists nothing (no live view on build/LSP paths), so
    /// listings match `TYPES()` which projects the same live set.
    /// Single owner so diagnostics match `TYPES()`.
    pub fn visible_harvest_names(&self, harvest_visible: Option<&HashSet<String>>) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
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
        self.unknown_type_diag_with_alias_names(
            spelling,
            &self.alias_names_for_unit(unit),
            alias_targets,
            harvest_visible,
        )
    }

    /// Retention-aware `unknown type` diagnostic: known types and
    /// aliases project from the caller-supplied alias names instead
    /// of the projected registry table, so runtime failures list
    /// what `TYPES()` lists. Single owner for the host-import merge
    /// and constructor call; the table path above delegates here.
    pub fn unknown_type_diag_with_alias_names(
        &self,
        spelling: &str,
        alias_names: &[String],
        alias_targets: Option<&AliasTargets>,
        harvest_visible: Option<&HashSet<String>>,
    ) -> oxdock_diagnostics::Diagnostic {
        let mut known_types = type_names_from_aliases(alias_names);
        if let Some(targets) = alias_targets {
            for imported in self.imported_host_type_names(targets) {
                if !known_types.contains(&imported) {
                    known_types.push(imported);
                }
            }
        }
        known_types.sort();
        let mut known_aliases: Vec<String> = alias_names.to_vec();
        for harvested in self.visible_harvest_names(harvest_visible) {
            if !known_aliases.contains(&harvested) {
                known_aliases.push(harvested);
            }
        }
        known_aliases.sort();
        typing_diag::typing_unknown(spelling, &known_types, &self.schema_names(), &known_aliases)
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
    pub(crate) fn resolve_tag_with_targets(
        &self,
        unit: &str,
        alias_targets: &AliasTargets,
        exports: &HashMap<String, Vec<String>>,
        name: &str,
    ) -> DiagnosticResult<TypeTag> {
        self.resolve_tag_with_targets_visible(
            unit,
            alias_targets,
            exports,
            name,
            ResolveVisibility::default(),
        )
    }

    /// Order-sensitive resolution: the visibility bundle names the
    /// bare file-harvest set visible at this execution/walk position
    /// plus the live scoped bindings and (on post-compile paths)
    /// the live unit-local alias tags. The visibility rule itself
    /// lives in `resolve_bare_frozen`, so both layers share one
    /// owner; this entry point only threads the position.
    pub(crate) fn resolve_tag_with_targets_visible(
        &self,
        unit: &str,
        alias_targets: &AliasTargets,
        exports: &HashMap<String, Vec<String>>,
        name: &str,
        visibility: ResolveVisibility<'_>,
    ) -> DiagnosticResult<TypeTag> {
        let canonical = canonicalize_spelling(name);
        let ResolveVisibility {
            harvest_visible,
            harvest_entries,
            local_aliases,
            defining_aliases,
        } = visibility;
        let mut scope = TargetScope {
            snapshot: self,
            unit,
            alias_targets,
            exports,
            harvest_visible,
            harvest_entries,
            local_aliases,
            defining_aliases,
        };
        if canonical.contains('<') || canonical.contains('|') || canonical.starts_with('"') {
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
    pub(super) fn bare_across_imports(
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
    pub(super) fn bare_builtin_host_schema(&self, name: &str) -> Option<TypeTag> {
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
            scope.unknown_diag(&format!(
                "{}{MODULE_SEPARATOR}{alias}{MODULE_SEPARATOR}{base}",
                scope.unit
            ))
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
                    // Retained bound vectors first when the caller
                    // proves retention authoritative: the defining
                    // file's live unit-top tag, so a poisoned table
                    // cannot change the answer. Projects from the
                    // single `unit_top_alias_entry` owner, so dead and
                    // block-nested rows never match. `continue` keeps
                    // multi-target scanning: a non-live row in one
                    // target simply contributes no match while later
                    // targets still bind; an empty match set fails
                    // closed below. No retained vectors for this file
                    // (bind, static walk, hand-built tables) keeps the
                    // legacy table read.
                    if let Some(defining) = scope.defining_aliases
                        && let Some(bound) = defining.get(fkey)
                    {
                        if let Some(alias) =
                            super::type_binder::unit_top_alias_entry(bound.as_slice(), base)
                        {
                            matches.push((alias.tag.clone(), target.guard.clone()));
                        }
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

    /// Resolve one bare name through the frozen registry: retained
    /// live unit-top aliases (when the caller proves retention
    /// authoritative), live harvest entries, imported host modules
    /// (never first-winner: distinct shapes across imports are
    /// ambiguous), then builtins. One rule for every unit, table or
    /// not: host shapes need an import and file aliases live per
    /// unit, so a unit without a table fails closed exactly like one
    /// with it. Direct-API callers build tables like every other
    /// path. Harvested names additionally gate on `harvest_visible`:
    /// when the scope restricts visibility, a harvest not yet
    /// imported at this position falls through to unknown instead of
    /// resolving from live bindings. Single owner for the gate, so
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
        // Retained live unit-top aliases first when authoritative:
        // post-compile execution serves bound tags without
        // re-resolving spellings. The borrowed view scans for the
        // one name and clones only on a hit. Misses fall through to
        // harvests, hosts, and builtins exactly like a table miss,
        // never back to the projected table, so retention and
        // registry cannot disagree silently. `None` (bind, static
        // walk, hand-built test tables, unseeded units) keeps the
        // legacy projected-table read.
        if let Some(locals) = scope.local_aliases {
            if let Some(tag) = locals
                .bound
                .iter()
                .find(|alias| {
                    alias.name == name && alias.scope.is_some_and(|s| locals.live.contains(s))
                })
                .map(|alias| alias.tag.clone())
            {
                if depth.saturating_add(tag_nesting_depth(&tag)) > MAX_GENERIC_DEPTH {
                    return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
                }
                return Ok(tag);
            }
        } else if let Some(tag) = self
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
        // Gated by `harvest_visible` so a use before its `IMPORT`
        // falls through to unknown instead of resolving. Served here
        // at the leaf level so `LIST<T>`, `MAP<k: T>`, unions, and
        // `FUNC` params resolve on direct execution paths exactly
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
        if let Some(outcome) = self.bare_across_imports(scope.alias_targets, name) {
            let tag = outcome?;
            if depth.saturating_add(tag_nesting_depth(&tag)) > MAX_GENERIC_DEPTH {
                return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
            }
            if matches!(tag, TypeTag::Record(..)) {
                self.check_tag_known(DECLARATION_SITE, &tag, false)?;
            }
            return Ok(tag);
        }
        // Builtins stay global; everything else needed a table, a
        // harvest, or an import above. Bare misses fail closed here
        // for table-less units exactly as for table-covered ones.
        // Qualified spellings are handled by the caller, never here.
        if let Some(tag) = self.bare_builtin_host_schema(name) {
            if matches!(tag, TypeTag::Record(..)) {
                self.check_tag_known(DECLARATION_SITE, &tag, false)?;
            }
            return Ok(tag);
        }
        Err(scope.unknown_diag(name))
    }

    /// Replace a unit's local alias definitions. Locals only:
    /// harvested bare imports project from retained edges plus
    /// executed sites, never here, so a blind replace cannot erase
    /// harvests.
    pub(super) fn set_raw_aliases_for_unit(&mut self, unit: &str, next: HashMap<String, String>) {
        self.raw_aliases.insert(unit.to_string(), next);
    }
}

/// Single `Spelled` walker behind a leaf-lookup trait: one owner
/// for the bare/qualified split, qualified builtin rejection,
/// multi-separator rejection, generic heads (`LIST`/`MAP`/`HANDLE`
/// build, anything else names then fails `no_args`), unions, and
/// depth gating. `TypeAliasResolver` in `super::type_binder`
/// (build-time, raw spellings plus on-demand harvests) and
/// `TargetScope` (run-time, prebuilt tags) differ only in leaf
/// fetches, never in shape logic.
pub(super) trait SpelledLookup {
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
pub(super) fn resolve_spelled_shared<L: SpelledLookup>(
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
        Spelled::Literal(member) => Ok(TypeTag::literal_union(vec![member.clone()])),
        Spelled::Generic {
            name,
            args,
            allow_extra,
        } => build_generic_shared(lookup, unit, name, args, *allow_extra, depth),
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
/// build field-wise with shared duplicate/alias checks. The trailing
/// `...` marker (`allow_extra`) rides only named `MAP` records with
/// at least one pinned field; every other head fails naming the rule.
fn build_generic_shared<L: SpelledLookup>(
    lookup: &mut L,
    unit: &str,
    name: &str,
    args: &[SpelledField],
    allow_extra: bool,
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
        if allow_extra {
            return Err(typing_diag::typing_rest_head(name));
        }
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
        if allow_extra {
            return Err(typing_diag::typing_rest_head(name));
        }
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
        if allow_extra {
            return Err(typing_diag::typing_rest_head(name));
        }
        let value_tag = resolve_spelled_shared(lookup, unit, inner, depth + 1)?;
        return Ok(TypeTag::MapOf(std::sync::Arc::new(value_tag)));
    }
    if allow_extra && args.is_empty() {
        return Err(typing_diag::typing_rest_no_fields());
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
    Ok(TypeTag::Record(std::sync::Arc::from(fields), allow_extra))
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
    // Literal unions splice their members into one closed set:
    // literals beside only literals merge into a single set,
    // literals beside `STRING` are absorbed by it, and literals
    // beside `NULL` (alone or with `STRING`) merge into one set
    // inside a union, so closed sets stay nullable like every
    // other type. Literals beside anything else fail naming the
    // whole union.
    if flat
        .iter()
        .any(|member| matches!(member, TypeTag::LiteralUnion(..)))
    {
        let others: Vec<TypeTag> = flat
            .iter()
            .filter(|member| !matches!(member, TypeTag::LiteralUnion(..)))
            .cloned()
            .collect();
        if others
            .iter()
            .all(|member| matches!(member, TypeTag::String | TypeTag::Null))
        {
            if others
                .iter()
                .any(|member| matches!(member, TypeTag::String))
            {
                // `STRING` absorbs the literals; `NULL` rides along.
                flat = others;
            } else if others.is_empty() {
                let mut literals: Vec<String> = Vec::new();
                for member in flat.iter() {
                    if let TypeTag::LiteralUnion(_, members) = member {
                        for literal in members.iter() {
                            if !literals.contains(literal) {
                                literals.push(literal.clone());
                            }
                        }
                    }
                }
                return Ok(TypeTag::literal_union(literals));
            } else {
                // Only `NULL` beside the literals: merge the set,
                // then union it with the single null member. The
                // shared constructor owns the spelling.
                let mut literals: Vec<String> = Vec::new();
                for member in flat.iter() {
                    if let TypeTag::LiteralUnion(_, members) = member {
                        for literal in members.iter() {
                            if !literals.contains(literal) {
                                literals.push(literal.clone());
                            }
                        }
                    }
                }
                return Ok(TypeTag::union(vec![
                    TypeTag::literal_union(literals),
                    TypeTag::Null,
                ]));
            }
        } else {
            // This branch runs only when a literal set is present, so
            // the mixed spelling always spaces the pipe.
            let spelling = flat
                .iter()
                .map(render_structural)
                .collect::<Vec<_>>()
                .join(" | ");
            return Err(typing_diag::typing_mixed_literal_union(&spelling));
        }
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
/// spelling and definition site. Single enumeration owner for
/// every `TypeAlias` step scan: flat top-level only (dead-guarded
/// included, nested bodies excluded), matching the flat per-unit
/// table. Both `collect_type_aliases` and the bound projector
/// consume this, so coverage can never drift between them.
#[derive(Debug, Clone, Copy)]
pub struct TypeAliasSpelling<'a> {
    pub name: &'a str,
    pub target: &'a str,
    pub site: super::type_binder::DefSite,
}

/// Enumerate top-level `TYPE` alias steps in order.
pub fn type_alias_spellings(steps: &[Step]) -> impl Iterator<Item = TypeAliasSpelling<'_>> {
    steps.iter().filter_map(|step| match &step.kind {
        StepKind::TypeAlias { name, target } => Some(TypeAliasSpelling {
            name: name.as_str(),
            target: target.as_str(),
            site: super::type_binder::def_site_from_step(step),
        }),
        _ => None,
    })
}

/// One top-level `TYPE` alias value: canonical target spelling plus
/// definition site. Single value type for the `(unit, name)`
/// domain, so raw maps and bound vectors share one owner instead of
/// parallel `target` / site maps that can skew.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpelledTypeAlias {
    pub target: String,
    pub site: super::type_binder::DefSite,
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
pub(crate) fn collect_spelled_type_aliases(
    steps: &[Step],
    type_env: &TypeSnapshot,
) -> DiagnosticResult<HashMap<String, SpelledTypeAlias>> {
    let mut func_names = HashSet::new();
    for step in steps {
        if let StepKind::FuncDef { name, .. } = &step.kind {
            func_names.insert(name.clone());
        }
    }
    check_spelled_aliases(type_alias_spellings(steps), &func_names, type_env)
}

/// One unit's harvest-gate inputs over pre-folded blocks: the
/// validated spelled alias table plus every guard-blind top-level
/// `FUNC` name. One walk serves both projections, so the alias
/// table and the func gate can never disagree on coverage.
#[derive(Debug, Clone)]
pub struct LoweredUnitDefined {
    pub aliases: HashMap<String, SpelledTypeAlias>,
    pub funcs: HashSet<String>,
}

/// Lowered twin of `collect_spelled_type_aliases`: same table from
/// pre-folded blocks, plus the func-name projection the static
/// harvest gates consume instead of re-walking raw steps.
/// `Block` bodies recurse guard-blind (raw steps hold them as flat
/// scope-marked siblings, so the flat scan sees them); structured
/// interiors stay excluded (the flat scan never descends into
/// `step.kind`). Dead leaves count exactly like the raw walk, so
/// dead-guarded duplicates still fail closed and dead-guarded defs
/// still satisfy harvest gates.
pub fn collect_unit_defined_lowered(
    lowered: &[LoweredStep],
    type_env: &TypeSnapshot,
) -> DiagnosticResult<LoweredUnitDefined> {
    let mut spellings = Vec::new();
    let mut func_names = HashSet::new();
    walk_defined_lowered(lowered, &mut spellings, &mut func_names);
    Ok(LoweredUnitDefined {
        aliases: check_spelled_aliases(spellings, &func_names, type_env)?,
        funcs: func_names,
    })
}

/// Shared lowered enumeration for the alias table and the func
/// gate: top-level leaves plus guard-blind `Block` bodies.
fn walk_defined_lowered<'a>(
    nodes: &'a [LoweredStep],
    spellings: &mut Vec<TypeAliasSpelling<'a>>,
    func_names: &mut HashSet<String>,
) {
    for node in nodes {
        match node {
            LoweredStep::Leaf(step) => match &step.kind {
                StepKind::FuncDef { name, .. } => {
                    func_names.insert(name.clone());
                }
                StepKind::TypeAlias { name, target } => {
                    spellings.push(TypeAliasSpelling {
                        name: name.as_str(),
                        target: target.as_str(),
                        site: super::type_binder::def_site_from_step(step),
                    });
                }
                _ => {}
            },
            LoweredStep::Block { body, .. } => walk_defined_lowered(body, spellings, func_names),
        }
    }
}

/// Shared alias-table validation for the raw and lowered
/// collectors: duplicates and builtin, host, and `FUNC`
/// collisions fail closed with the same keys whichever walk
/// found the spellings.
fn check_spelled_aliases<'a>(
    spellings: impl IntoIterator<Item = TypeAliasSpelling<'a>>,
    func_names: &HashSet<String>,
    type_env: &TypeSnapshot,
) -> DiagnosticResult<HashMap<String, SpelledTypeAlias>> {
    let mut aliases = HashMap::new();
    for spelling in spellings {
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
                site: spelling.site,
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
pub(crate) fn collect_type_aliases(
    steps: &[Step],
    type_env: &TypeSnapshot,
) -> DiagnosticResult<HashMap<String, String>> {
    Ok(collect_spelled_type_aliases(steps, type_env)?
        .into_iter()
        .map(|(name, spelled)| (name, spelled.target))
        .collect())
}

/// One bare `IMPORT [TYPE T FROM "file"]` harvest request: the
/// importing unit plus the harvest origin (defining file key or
/// owning host module) and the harvested name. Bare names collide
/// per importing unit at top level (mirroring the runtime per-unit
/// check) while resolution stays per importing unit.
/// `top_level` marks harvests at the unit's top level (outside any
/// `FUNC` body or block): function bodies seed leniently from exactly
/// these, so one function's local harvest never leaks into a sibling
/// body, mirroring the per-function import overlays.
#[derive(Debug, Clone)]
pub(crate) struct HarvestRequest {
    pub importer: String,
    pub origin: super::state::TypeHarvestOrigin,
    pub name: String,
    pub top_level: bool,
}

/// `TYPE` alias resolution lives in `super::type_binder`
/// (`TypeAliasResolver` backing `bind_type_aliases` / `bind_program`):
/// this module keeps only the spelled collectors and the thin
/// `build_unit_tables` wrapper so tables and bound vectors never drift.
/// Input bundle for `build_unit_tables`: spelled alias values plus
/// the import graph they resolve against. One struct so future
/// call sites (directives) never grow positional args.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BuildUnitTablesInput<'a> {
    pub raw_bare: &'a HashMap<String, HashMap<String, SpelledTypeAlias>>,
    pub targets: &'a HashMap<String, super::native::AliasTargets>,
    pub exports: &'a HashMap<String, Vec<String>>,
    pub harvests: &'a [HarvestRequest],
}

/// Build per-unit bare tables directly on a snapshot so LSP can
/// construct type environments without an `ExecState`. Thin wrapper
/// over the single alias owner in `super::type_binder`
/// (`bind_type_aliases` backing `bind_program`) so tables and bound
/// vectors never drift. Returns the bound vectors per unit key for
/// `ClosureGraph` retention without a second table lookup.
pub(crate) fn build_unit_tables(
    type_env: &mut TypeSnapshot,
    input: &BuildUnitTablesInput<'_>,
) -> DiagnosticResult<HashMap<String, Vec<super::type_binder::BoundTypeAlias>>> {
    super::type_binder::bind_type_aliases(type_env, input)
}

impl TypeSnapshot {
    /// Check one tag against the directories: customs must name a
    /// registered descriptor, shaped tags recurse into fields and
    /// elements, builtins are variants and cannot be misspelled.
    /// Unknown names bail naming the use site and every known type.
    /// Single choke for declaration validity: known customs plus
    /// the `VOID` position rule. `VOID` is legal only as a bare function
    /// return (`top_void` covers exactly that call) or as the direct
    /// payload of `HANDLE` (`HANDLE<VOID>`). Every other position is a
    /// static error naming the site: variable, parameter, record
    /// field, union member, container element, or anything nested
    /// deeper. One recursion serves all declaration sites, so the
    /// rule cannot drift between LET, params, returns, schemas, and
    /// aliases: resolve first, then validate here.
    pub(super) fn check_tag_known(
        &self,
        what: &str,
        tag: &TypeTag,
        top_void: bool,
    ) -> DiagnosticResult<()> {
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
            TypeTag::Record(fields, _) => {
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
                // The literal-set law, applied to host-built tags too:
                // a closed set inside a union may sit only beside
                // `STRING` (which absorbs it at resolution) or `NULL`
                // (the nullable form), never beside any other member.
                // Hosts build unions through `TypeTag::union`, which
                // does not normalize, so registration validates here.
                if members
                    .iter()
                    .any(|member| matches!(member, TypeTag::LiteralUnion(..)))
                    && members.iter().any(|member| {
                        !matches!(
                            member,
                            TypeTag::LiteralUnion(..) | TypeTag::String | TypeTag::Null
                        )
                    })
                {
                    return Err(typing_diag::typing_mixed_literal_union(tag.name()));
                }
                for member in members.iter() {
                    self.check_tag_known(what, member, false)?;
                }
            }
            // Closed literal sets carry no nested tags to validate,
            // but an empty set is never a known type: it names
            // nothing and would admit vacuously.
            TypeTag::LiteralUnion(_, members) => {
                if members.is_empty() {
                    return Err(typing_diag::typing_empty_union());
                }
            }
            // Bare words are variants and cannot be misspelled: every
            // builtin is listed so a new word kind fails here until
            // its directory rule is explicit.
            TypeTag::String
            | TypeTag::Int
            | TypeTag::Float
            | TypeTag::Bool
            | TypeTag::Null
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
    /// Single choke so the `VOID` position rule cannot drift between
    /// the static checker and runtime definition paths.
    pub fn check_declaration_tag(&self, what: &str, tag: &TypeTag) -> DiagnosticResult<()> {
        self.check_tag_known(what, tag, false)
    }

    /// Return-position gate: bare `VOID` is legal here (and only
    /// here, besides `HANDLE` payloads). Same single recursion as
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
    /// never caller-scope tag resolution. Returns the owned tag when
    /// `module` owns `name`, `None` otherwise. STD seeds builtin
    /// descriptors, so bare `PIPE` harvests validate and then resolve
    /// to the builtin tag (never the `Custom` descriptor) via the
    /// bypass guards; qualified `S::PIPE` still fails at use.
    pub(super) fn host_harvest_tag(&self, module: &str, name: &str) -> Option<TypeTag> {
        self.qualified_host_tag(&qualify(module, name))
    }

    /// Single owner for host-harvest validation over a name list:
    /// returns the first name `module` does not own, `None` when all
    /// are owned. Ownership-only, never caller-scope tag resolution,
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
            // Bare `LIST` / `MAP` stay out: they are runtime words,
            // never declaration types, so they fall through to the
            // shared snapshot query and fail closed there exactly
            // like every other spelling position.
            if let Some(tag) = TypeTag::builtin(&bare)
                && !matches!(tag, TypeTag::List | TypeTag::Map)
            {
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
        let locals = self.live_local_aliases(unit);
        self.type_env.resolve_tag_with_targets_visible(
            unit,
            &alias_targets,
            &exports,
            name,
            ResolveVisibility {
                harvest_visible: None,
                harvest_entries: Some(&entries),
                local_aliases: locals,
                defining_aliases: Some(&self.closure.type_aliases),
            },
        )
    }

    /// Harvest-collision spelling fallback: distinct raw spellings
    /// that resolve to equal tags in `unit` stay idempotent. Single
    /// owner so the site-record collision gate never restates the
    /// resolve-plus-compare pair; unresolvable spellings compare
    /// unequal and fail closed at the gate.
    pub(crate) fn harvest_fallback_shapes_equal(&self, unit: &str, a: &str, b: &str) -> bool {
        self.resolve_tag_for_unit(unit, a)
            .ok()
            .zip(self.resolve_tag_for_unit(unit, b).ok())
            .is_some_and(|(x, y)| tags_equal(&x, &y))
    }

    /// Bound-closure `FUNC_DESCRIBE` preamble (Cut 5 binder seam):
    /// canonicalize, parse, render the resolve target, gate every
    /// spelling leaf against executed import sites, and resolve.
    /// Returns the resolved tag when the unit resolves it (`None`
    /// falls through to the script-alias path in the caller). Fails
    /// closed when the spelling cannot parse or names an unexecuted
    /// import. Signature and return use zero `oxdock_parser`
    /// spelling types, so the runtime dispatch caller never names
    /// `Spelled`.
    pub(crate) fn describe_type_in_unit(
        &self,
        unit: &str,
        name: &str,
    ) -> DiagnosticResult<Option<TypeTag>> {
        let canonical = canonicalize_spelling(name);
        let spelled =
            parse_spelling(&canonical).map_err(|_| typing_diag::std_unknown_type(name))?;
        let resolve_target = render_resolve_target(self, unit, &spelled);
        if let Some(directives) = self.closure.directives.get(unit) {
            let executed = super::import::executed_import_sites_for_unit(self, unit);
            check_spelled_visible(self, unit, directives, &executed, &spelled, name)?;
        }
        Ok(self.resolve_tag_for_unit(unit, &resolve_target).ok())
    }

    /// Prebound tag gate in CNF: every clause must hold. Each
    /// `ImportAny` clause passes when at least one named site
    /// executed on this path (disjoint dynamic alternatives share
    /// one clause); each `LocalAlias` clause passes when that alias
    /// is live in the executing unit. A skipped import or dead alias
    /// fails closed with the gate key instead of leaking its static
    /// shape, while unrelated skipped imports elsewhere never fail
    /// an independent bind. Single owner for the prebound trust
    /// rule, so expression, capture, async, and await binds can never
    /// disagree on when a tag is live.
    pub(crate) fn check_prebound_tag_gate(
        &self,
        clean_var: &str,
        deps: &[super::type_binder::PreboundTagDep],
    ) -> DiagnosticResult<()> {
        if self.prebound_gate_violated(deps) {
            return Err(super::diagnostics::eval_bind_unexecuted_import(clean_var));
        }
        Ok(())
    }

    /// Bound `FUNC` param gate: same live-import rule as
    /// [`check_prebound_tag_gate`](Self::check_prebound_tag_gate),
    /// but the failure names the function plus parameter.
    pub(crate) fn check_prebound_func_param_gate(
        &self,
        func: &str,
        param: &str,
        deps: &[super::type_binder::PreboundTagDep],
    ) -> DiagnosticResult<()> {
        if self.prebound_gate_violated(deps) {
            return Err(super::diagnostics::eval_bind_unexecuted_func_param(
                func, param,
            ));
        }
        Ok(())
    }

    /// Bound `FUNC` return gate: same live-import rule, failure
    /// names the function return type.
    pub(crate) fn check_prebound_func_return_gate(
        &self,
        func: &str,
        deps: &[super::type_binder::PreboundTagDep],
    ) -> DiagnosticResult<()> {
        if self.prebound_gate_violated(deps) {
            return Err(super::diagnostics::eval_bind_unexecuted_func_return(func));
        }
        Ok(())
    }

    /// Unit-scoped bound `FUNC` param gate for cross-unit
    /// registration: same rule as the active-unit gate but checked
    /// against the defining `unit`, never the caller's ambient.
    /// Harvest and file-full registration gate `F`'s own clauses
    /// here, so unrelated skipped imports elsewhere never fail it.
    pub(crate) fn check_prebound_func_param_gate_for_unit(
        &self,
        unit: &str,
        func: &str,
        param: &str,
        deps: &[super::type_binder::PreboundTagDep],
    ) -> DiagnosticResult<()> {
        if self.prebound_gate_violated_for_unit(unit, deps) {
            return Err(super::diagnostics::eval_bind_unexecuted_func_param(
                func, param,
            ));
        }
        Ok(())
    }

    /// Unit-scoped bound `FUNC` return gate for cross-unit
    /// registration: mirrors the param gate for `return_deps`.
    pub(crate) fn check_prebound_func_return_gate_for_unit(
        &self,
        unit: &str,
        func: &str,
        deps: &[super::type_binder::PreboundTagDep],
    ) -> DiagnosticResult<()> {
        if self.prebound_gate_violated_for_unit(unit, deps) {
            return Err(super::diagnostics::eval_bind_unexecuted_func_return(func));
        }
        Ok(())
    }

    /// Single owner for the prebound live-import rule: true when a
    /// consulted clause names a skipped import or dead alias.
    /// All gate subjects share this predicate and differ only in
    /// the diagnostic they emit.
    fn prebound_gate_violated(&self, deps: &[super::type_binder::PreboundTagDep]) -> bool {
        let unit = super::import::active_unit_key(self);
        self.prebound_gate_violated_for_unit(&unit, deps)
    }

    /// Unit-scoped prebound live-import rule: true when a consulted
    /// clause names an import site unexecuted in `unit` or a dead
    /// alias there. Active-unit gates delegate here; cross-unit
    /// registration passes the defining unit directly.
    fn prebound_gate_violated_for_unit(
        &self,
        unit: &str,
        deps: &[super::type_binder::PreboundTagDep],
    ) -> bool {
        if deps.is_empty() {
            return false;
        }
        let executed = super::import::executed_import_sites_for_unit(self, unit);
        for dep in deps {
            match dep {
                super::type_binder::PreboundTagDep::ImportAny(sites) => {
                    if sites.is_empty() {
                        return true;
                    }
                    if !sites.iter().any(|site| executed.contains(site)) {
                        return true;
                    }
                }
                super::type_binder::PreboundTagDep::LocalAlias(name) => {
                    if !self.is_live_local_alias(unit, name) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Type exports per file key from live modules.
    pub(crate) fn module_type_exports(state: &ExecState<P>) -> HashMap<String, Vec<String>> {
        module_type_exports_map(state)
    }

    pub fn schema_names(&self) -> Vec<String> {
        self.type_env.schema_names()
    }

    pub fn alias_names_for_unit(&self, unit: &str) -> Vec<String> {
        // Runtime listings serve retention when the unit is
        // execution-ready (retained vectors plus a seeded live set),
        // so a poisoned table cannot change `TYPES()` hints.
        // Unseeded units (bind, hand-built test tables) keep the
        // legacy table read.
        if let Some(locals) = self.live_local_aliases(unit) {
            return locals.names();
        }
        self.type_env.alias_names_for_unit(unit)
    }

    /// Single owner for visible harvest-entry lookup: projected
    /// retained edges filtered by executed sites (block-local shadows
    /// unit-top, last wins). Every reader projects from the returned
    /// entry instead of restating the walk, so frame order cannot
    /// drift between them. Single-name projection: clones only the
    /// hit's raw/shape, never the whole sibling map.
    pub(super) fn harvest_entry_for_unit(
        &self,
        unit: &str,
        name: &str,
    ) -> Option<super::state::HarvestEntry> {
        let executed = super::import::executed_import_sites_for_unit(self, unit);
        let query = super::state::HarvestQuery {
            snapshot: &self.type_env,
            unit,
            executed: &executed,
        };
        self.closure.harvest_entry_for_name(&query, name)
    }

    /// Visible live harvest bindings for `unit`: retained edges
    /// filtered by executed sites, plus qualified `ALIAS::TYPE` entries
    /// for executed aliased file harvests. Pre-gated, so snapshot leaf
    /// resolution serves shapes without re-checking visibility. Single
    /// owner for the merge; snapshot queries project from here instead
    /// of restating the frame walk.
    pub(crate) fn visible_harvest_entries_for_unit(
        &self,
        unit: &str,
    ) -> super::state::HarvestBindings {
        let executed = super::import::executed_import_sites_for_unit(self, unit);
        self.closure
            .harvest_bindings_for_executed(&self.type_env, unit, &executed)
    }

    pub fn alias_target_for_unit(&self, unit: &str, name: &str) -> Option<String> {
        // Single owner for every `TYPE_DESCRIBE` spelling: qualified
        // `ALIAS::TYPE` reads resolve through the retained harvest
        // projection (executed `FileFull` exports and aliased
        // `FileHarvest` subsets share that one owner, so shadowing,
        // call floors, and subset gating agree with collision
        // checks); bare names check the unit-local retained live gate
        // first and fall back to the same harvest projection. Never
        // the runtime raw tables: `native.rs` introspection projects
        // retention only; the remaining raw-table readers are the
        // resolution core and diagnostics (`resolve_bare_frozen`,
        // `alias_names_for_unit`), which migrate on a later slice.
        if let Some((_alias, base)) = name.split_once(MODULE_SEPARATOR) {
            if base.contains(MODULE_SEPARATOR) {
                return None;
            }
            if let Some(entry) = self.harvest_entry_for_unit(unit, name)
                && !entry.raw.0.is_empty()
            {
                return Some(entry.raw.0.clone());
            }
            return None;
        }
        // Bare names introspect when visible: live unit-local aliases
        // first (scope-gated, so describing and `TYPES()` agree), then
        // live harvests. Unimported, unwound, or hidden caller frames
        // stay invisible.
        {
            let empty = super::type_binder::ScopeSet::new();
            let live = self.active_scopes.get(unit).unwrap_or(&empty);
            if let Some(target) = self.closure.live_type_alias_target(unit, live, name) {
                return Some(target.to_string());
            }
        }
        // Entry existence is visibility: the owner already unions live
        // frames with unit-top harvests, so no separate visible-set
        // check is needed here. Empty raws never describe: they mark
        // harvested names with no spelling behind them.
        if let Some(entry) = self.harvest_entry_for_unit(unit, name)
            && !entry.raw.0.is_empty()
        {
            return Some(entry.raw.0.clone());
        }
        None
    }

    /// Whether `base` names a live unit-local `TYPE` alias in `unit`:
    /// single owner for every local-alias existence read in
    /// introspection (`TYPES()` dedup, `TYPE_DESCRIBE` `SCRIPT::`
    /// normalization and alias branching, spelled visibility gates).
    /// Projects the retained bound vectors through the execution
    /// `ScopeSet`, never the runtime raw tables. Unit-top aliases
    /// declare the permanently live root, so this answers exactly
    /// like the old unit-wide table read.
    pub(crate) fn is_live_local_alias(&self, unit: &str, base: &str) -> bool {
        self.active_scopes.get(unit).is_some_and(|live| {
            self.closure
                .live_type_alias_target(unit, live, base)
                .is_some()
        })
    }

    /// Borrowed view of `unit`'s live unit-local aliases for the
    /// resolution query: retained bound vectors plus the execution
    /// live set, with no heap allocation. `None` when the unit has
    /// no retained vectors (bind, hand-built test tables) or no
    /// seeded `active_scopes` entry (uninitialized harvested
    /// libraries): an unseeded module is not a module with zero
    /// live scopes, so the frozen leaf falls back to the tables
    /// instead of serving an authoritative empty map. Single owner
    /// for the authoritative-projection probe; all three runtime
    /// entry points (`resolve_tag`, `resolve_tag_for_unit`,
    /// `resolve_script_params_for_unit`) project from here.
    pub(crate) fn live_local_aliases(&self, unit: &str) -> Option<LiveLocalAliases<'_>> {
        let bound = self.closure.type_aliases.get(unit)?.as_slice();
        let live = self.active_scopes.get(unit)?;
        Some(LiveLocalAliases { bound, live })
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
        // Retention-aware (see `alias_names_for_unit` above): startup
        // plus the live retention names, so diagnostics match `TYPES()`.
        type_names_from_aliases(&self.alias_names_for_unit(unit))
    }

    /// Fail fast when any registered function declares param or return
    /// type names outside the type directory. Runs once per run before
    /// the first step executes: param arity and `LET` coercion already
    /// check values at use time, but a typo'd `returns` label otherwise
    /// lives forever as a lie in `FUNC_DESCRIBE` output and generated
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
                        // Only trailing optional params qualify:
                        // omission fills from the end, so a required
                        // param after an optional one could never
                        // receive its value.
                        let trails = params[position..].iter().all(|later| later.optional);
                        if !trails {
                            return Err(typing_diag::func_optional_before_required(
                                &param.name,
                                &meta.name,
                            ));
                        }
                        // Omission fills a neutral value (empty MAP
                        // or `NULL`, see `optional_neutral_value` in
                        // the native registry), so the param type
                        // must admit one: checked semantically
                        // against the type instead of naming
                        // admissible constructors, so defaulted
                        // shapes and unions qualify exactly when a
                        // fill verifies.
                        let fills = param.param_type.as_ref().is_some_and(|expected| {
                            check_value(expected, &Value::map(std::collections::BTreeMap::new()))
                                .is_ok()
                                || check_value(expected, &Value::null()).is_ok()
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

/// Whether an alias plus base has an executed site. Moved from
/// `native.rs` with the `FUNC_DESCRIBE` spelling gate: the alias plus
/// non-empty-`types` shape lives once in `type_harvest`, so this
/// gate cannot disagree with the merge scans. Bare harvests expose
/// no qualifier; empty harvests expose no name.
pub(super) fn alias_executed_through_sites(
    directives: &[SitedDirective],
    executed: &ImportSiteSet,
    alias: &str,
    base: &str,
) -> bool {
    for sited in directives {
        if !executed.contains(&sited.site) {
            continue;
        }
        let provides = match &sited.directive {
            ImportDirective::HostModule { host, .. } => host == alias,
            ImportDirective::FileFull { alias: bind, .. } => bind == alias,
            ImportDirective::FileHarvest { .. } | ImportDirective::HostTypes { .. } => {
                matches!(sited.directive.type_harvest(), Some(site)
                    if site.alias() == Some(alias)
                        && site.types().iter().any(|t| t == base))
            }
        };
        if provides {
            return true;
        }
    }
    false
}

/// Whether a bare harvested name has an executed site: aliased
/// harvests expose no bare name. Moved from `native.rs` with the
/// `FUNC_DESCRIBE` spelling gate.
pub(super) fn bare_harvest_executed_through_sites(
    directives: &[SitedDirective],
    executed: &ImportSiteSet,
    base: &str,
) -> bool {
    for sited in directives {
        if !executed.contains(&sited.site) {
            continue;
        }
        if let Some(site) = sited.directive.bare_type_harvest()
            && site.types().iter().any(|t| t == base)
        {
            return true;
        }
    }
    false
}

/// One-pass visibility check over a spelling: every qualified
/// and bare leaf gates against executed sites, so compounds and
/// unions fail closed when any leaf was skipped. Moved from
/// `native.rs` into the binder seam.
struct SpelledGate<'a, P: ProcessManager> {
    state: &'a ExecState<P>,
    unit: &'a str,
    directives: &'a [SitedDirective],
    executed: &'a ImportSiteSet,
    cached: Option<Vec<String>>,
    name: &'a str,
}

impl<P: ProcessManager> SpelledGate<'_, P> {
    fn visible(&mut self) -> &[String] {
        self.cached
            .get_or_insert_with(|| {
                super::type_binder::visible_host_types_through_sites(
                    self.directives,
                    self.executed,
                    &self.state.type_env,
                )
            })
            .as_slice()
    }

    fn check_qualified(&self, alias: &str, base: &str) -> DiagnosticResult<()> {
        if alias == SCRIPT_MODULE_NAME {
            if !self.state.is_live_local_alias(self.unit, base) {
                return Err(typing_diag::std_unknown_type(self.name));
            }
            return Ok(());
        }
        if !alias_executed_through_sites(self.directives, self.executed, alias, base) {
            return Err(typing_diag::std_unknown_type(self.name));
        }
        Ok(())
    }

    fn check_bare(&mut self, base: &str) -> DiagnosticResult<()> {
        if TypeTag::builtin(base).is_some() {
            return Ok(());
        }
        if startup_descriptors()
            .iter()
            .any(|(known, _)| *known == base)
        {
            return Ok(());
        }
        if self.state.is_live_local_alias(self.unit, base) {
            return Ok(());
        }
        if self.visible().iter().any(|known| known == base) {
            return Ok(());
        }
        if bare_harvest_executed_through_sites(self.directives, self.executed, base) {
            return Ok(());
        }
        Err(typing_diag::std_unknown_type(self.name))
    }

    fn walk(&mut self, spelled: &Spelled) -> DiagnosticResult<()> {
        match spelled {
            Spelled::Named(leaf) => {
                if let Some((alias, base)) = split_qualified(leaf) {
                    self.check_qualified(alias, base)
                } else {
                    self.check_bare(leaf)
                }
            }
            Spelled::Generic {
                name: head,
                args,
                allow_extra: _,
            } => {
                if let Some((alias, base)) = split_qualified(head) {
                    self.check_qualified(alias, base)?;
                } else if head != LIST_TYPE_NAME
                    && head != MAP_TYPE_NAME
                    && head != HANDLE_TYPE_NAME
                {
                    self.check_bare(head)?;
                }
                for arg in args {
                    self.walk(&arg.ty)?;
                }
                Ok(())
            }
            Spelled::Union(members) => {
                for member in members {
                    self.walk(member)?;
                }
                Ok(())
            }
            // Literal members name no leaf: nothing harvests.
            Spelled::Literal(_) => Ok(()),
        }
    }
}

fn check_spelled_visible<P: ProcessManager>(
    state: &ExecState<P>,
    unit: &str,
    directives: &[SitedDirective],
    executed: &ImportSiteSet,
    spelled: &Spelled,
    name: &str,
) -> DiagnosticResult<()> {
    SpelledGate {
        state,
        unit,
        directives,
        executed,
        cached: None,
        name,
    }
    .walk(spelled)
}

/// Resolve spelling with `SCRIPT::BASE` qualifiers stripped on
/// the parsed tree: only a qualifier that splits to exactly
/// `SCRIPT` and names a unit-local alias is removed, so
/// `MYSCRIPT::T` never corrupts and `SCRIPT::STRING` never leaks.
/// Moved from `native.rs` into the binder seam.
fn render_resolve_target<P: ProcessManager>(
    state: &ExecState<P>,
    unit: &str,
    spelled: &Spelled,
) -> String {
    match spelled {
        Spelled::Named(leaf) => match split_qualified(leaf) {
            Some((alias, base))
                if alias == SCRIPT_MODULE_NAME && state.is_live_local_alias(unit, base) =>
            {
                base.to_string()
            }
            _ => leaf.clone(),
        },
        Spelled::Generic {
            name: head,
            args,
            allow_extra,
        } => {
            let head = match split_qualified(head) {
                Some((alias, base))
                    if alias == SCRIPT_MODULE_NAME && state.is_live_local_alias(unit, base) =>
                {
                    base.to_string()
                }
                _ => head.clone(),
            };
            let mut rendered: Vec<String> = args
                .iter()
                .map(|field| match &field.name {
                    Some(field_name) => format!(
                        "{}{}: {}{}{}",
                        field_name,
                        if field.optional { "?" } else { "" },
                        render_resolve_target(state, unit, &field.ty),
                        field
                            .alias
                            .as_ref()
                            .map(|a| format!(" {} {a}", oxdock_parser::tag::ALIAS_KEYWORD))
                            .unwrap_or_default(),
                        field
                            .default
                            .as_ref()
                            .map(|d| format!(" = {}", d.render()))
                            .unwrap_or_default(),
                    ),
                    None => render_resolve_target(state, unit, &field.ty),
                })
                .collect();
            if *allow_extra {
                rendered.push(REST_MARKER.to_string());
            }
            format!("{head}<{}>", rendered.join(", "))
        }
        Spelled::Union(members) => {
            // Adjacent literal alternatives space the pipe; every
            // other join stays compact (`STRING|PIPE`, and the pipe
            // beside `NULL` in a nullable set). Matches
            // `render_spelled` in the parser, the single canonical
            // spelling owner, so resolver targets and canonical
            // spellings agree.
            let mut rendered = String::new();
            for (index, member) in members.iter().enumerate() {
                let spaced = index > 0
                    && matches!(member, Spelled::Literal(_))
                    && matches!(members[index - 1], Spelled::Literal(_));
                if index > 0 {
                    rendered.push_str(if spaced { " | " } else { "|" });
                }
                rendered.push_str(&render_resolve_target(state, unit, member));
            }
            rendered
        }
        Spelled::Literal(literal) => render_literal_member(literal),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::ExecIo;
    use oxdock_fs::MockFs;
    use oxdock_process::MockProcessManager;

    #[test]
    fn render_resolve_target_spaces_adjacent_literals_only() {
        // The resolver target must spell exactly what the parser's
        // canonical form spells: spaced pipes between adjacent
        // literals, compact pipes beside `NULL` and type words.
        // A drifted target keys resolution differently from the
        // canonical spelling the same input produced.
        let state: ExecState<MockProcessManager> =
            crate::exec::new_state(Box::new(MockFs::new()), ExecIo::new()).expect("state");
        for (spelling, expected) in [
            ("\"a\" | \"b\" | NULL", "\"a\" | \"b\"|NULL"),
            ("\"a\"|\"b\"", "\"a\" | \"b\""),
            ("STRING|PIPE", "STRING|PIPE"),
            ("NULL|\"a\" | \"b\"", "NULL|\"a\" | \"b\""),
        ] {
            let spelled = parse_spelling(spelling).expect("spelling parses");
            assert_eq!(
                render_resolve_target(&state, "ENTRY", &spelled),
                expected,
                "{spelling}"
            );
            assert_eq!(canonicalize_spelling(spelling), expected, "{spelling}");
        }
    }
}
