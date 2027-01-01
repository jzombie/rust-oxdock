//! Run-start static type pass for scripts: top-level steps and every
//! script `FUNC` body.
//!
//! Host signatures are enforced at the boundary by macro-generated
//! extractors; this pass is the script-side counterpart. It runs once
//! per run from `finish_run`, before the first step executes, and
//! fails fast on what execution would otherwise discover late:
//! missing returns, disjoint branch types, undeclared variables, and
//! values flowing into typed parameters without a coercion gate.
//!
//! Top-level steps are checked with an empty environment: undeclared
//! variables, bad arities, and mistyped arguments fail at run start
//! whether they sit at the top level or inside a function. A top-level
//! `RETURN` fails here with the same boundary message execution would
//! produce.
//!
//! The rules, in full:
//!
//! - Every terminal `RETURN` checks against the declared return
//!   type under the `TextNormalizing` policy
//!   (`typing::can_coerce_static`, the single admission owner):
//!   zero-conversion structural identity, plus `STRING`/`PATH`
//!   normalization, which the runtime return exit applies with
//!   the same planned ops. Other scalar conversions never run at
//!   `RETURN`. There is no bottom-up unification on the
//!   script-function path. `EXIT` ends a path without a type.
//! - A body with a `RETURN` on some live path but reachable
//!   fallthrough fails with `MissingReturn` unless the declared
//!   type is `VOID`. A body with no live `RETURN` is `VOID` only
//!   when declared `VOID`; `VOID` never defaults to `STRING`.
//! - Bare `RETURN` is the void exit: legal only in `VOID` bodies,
//!   a `MissingReturn`-family error everywhere else.
//! - `VOID` is position-locked: legal only as a bare function
//!   return or as the direct payload of `HANDLE`. Every other
//!   declaration position rejects it naming the site.
//! - Guards classify statically: absent or `[bool:true]` is
//!   unconditional; `[bool:false]` is statically unreachable and
//!   excluded from classification, unification, completeness, and
//!   checking entirely; every other guard is conditional. Loops never
//!   satisfy completeness (zero-trip); a `RETURN` solely inside a loop
//!   needs an unconditional fallback after it.
//! - Environments are flow-sensitive and sequential: `LET` declares,
//!   `$var = <expr>` reassignment keeps the declared type (runtime coerces),
//!   branches fork
//!   and discard (arm declarations are scope-local at runtime, so no
//!   merge is needed — discarding is exact, not conservative).
//! - `ANY` widens unidirectionally only. An `ANY`-typed argument into
//!   a concrete parameter fails naming the `LET $x: T` gate; an
//!   `ANY`-returning call assigned to `LET $x: T` is allowed because
//!   `declare_var` coercion is the gate.
//! - Every statement argument participates: `Arg::Expr` operands and
//!   `{{ }}` fragments inside `Arg::Parts` read through inference,
//!   literal text (`Arg::String`, `ArgPart::Text`) scans for embedded
//!   `{{ env:KEY }}` / `{{ script_env:KEY }}` reads through the env
//!   declaration gate, and task-handle (`AWAIT`, `CANCEL`,
//!   `AWAIT`-capture), pipe (`WITH_IO` bindings), and list
//!   (`LIST_APPEND`) names read through site-aware liveness with
//!   their runtime type rules (`PIPE`/`LIST` exactly).
//! - Environments are declared, except where the contract admits:
//!   `ENV` and `INHERIT_ENV` declare names into the current scope
//!   (scoped like variables, scrubbed by `ISOLATED`), and every other
//!   `env:` read — `env:KEY` expressions, `{{ env:KEY }}` templates,
//!   `LoadEnv` math operands, and `[env:KEY]` guards — must be
//!   declared in the same file first. The `ENV_CONTRACTS.md` baseline
//!   (host-mirrored seed rows plus engine-owned names) needs no
//!   declaration, exactly as the contract documents. Each file stands
//!   alone: module functions seed from their own file's top-level
//!   declarations, never the importer's.
//!
//! Performance: single traversal, no fixpoint, no I/O, no registry
//! writes. Branch forks clone a map of live vars; the merge walk
//! would cost O(vars) regardless, so overlays would save nothing
//! measurable. `MAX_STATIC_DEPTH` caps nesting with a static error.

use std::collections::{HashMap, HashSet};

/// Home-scope function index: (defining file, base) to all guarded
/// overloads. Single alias so the complex type appears once.
type HomeFuncs = HashMap<(String, String), Vec<(Option<GuardExpr>, FuncInfo)>>;

/// Function definition site: base name plus definition site.
/// A struct (not a `(name, DefSite)` tuple) so call sites cannot
/// swap the fields: the bundle carries the name with its site.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct FuncSite {
    name: String,
    site: super::type_binder::DefSite,
}

impl FuncSite {
    fn new(name: String, site: super::type_binder::DefSite) -> Self {
        Self { name, site }
    }

    /// Lift this site into its owning unit.
    fn in_unit(&self, unit: String) -> UnitFuncSite {
        UnitFuncSite {
            unit,
            name: self.name.clone(),
            site: self.site,
        }
    }
}

/// Unit-scoped function definition site: owning unit plus definition
/// site. A struct (not a `(unit, name, DefSite)` tuple) so the two
/// `String` fields (`unit`, `name`) cannot be swapped silently.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct UnitFuncSite {
    unit: String,
    name: String,
    site: super::type_binder::DefSite,
}

impl UnitFuncSite {
    fn new(unit: String, name: String, site: super::type_binder::DefSite) -> Self {
        Self { unit, name, site }
    }
}

use oxdock_diagnostics::{Diagnostic, DiagnosticResult};
use oxdock_fs::GuardedPath;
use oxdock_parser::constants::{
    KEYWORD_BREAK, KEYWORD_CONST, KEYWORD_CONTINUE, KEYWORD_IMPORT, KEYWORD_LET, MODULE_SEPARATOR,
};
use oxdock_parser::template::{
    PlaceholderKey, TemplateSegment, TemplateSegments, classify_placeholder_key,
};
use oxdock_parser::{
    CompareOp, ExportKind, Expr, GuardExpr, IoBinding, MathOp, PipeTarget, Step, StepKind, TypeTag,
    Value, base_name, qualify, sigil_var, split_qualified, strip_sigil,
};
use oxdock_process::ProcessManager;
use oxdock_types::{DomainVerdict, OperandDomain, TruthinessContext};

use super::{
    ExecState, FuncMeta, FuncParam, diagnostics as check_diag,
    import::{ClosureFile, ClosureSite},
    required_arity,
    type_binder::{DefSite, def_site_from_step},
    typing::{CoercionPolicy, can_coerce_static},
};

/// Maximum expression nesting and nested-body descent. Parser-bounded
/// scripts never approach it; hand-built ASTs cannot wedge the pass.
/// Exceeding it is a static error, never silent truncation.
pub const MAX_STATIC_DEPTH: usize = 64;

/// Static guard classification. Only unconditional steps terminate
/// paths; only dead steps are skipped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GuardClass {
    Unconditional,
    Conditional,
    Dead,
}

/// Inferred static type: a tag, `ANY` (as `TypeTag::Any`), or `VOID`
/// for bodies with no `RETURN`. `VOID` is pass-level only, never a
/// value tag.
#[derive(Clone, Debug)]
enum StaticTy {
    Ty(TypeTag),
    Void,
}

/// Declared return as the static type a call site observes: a `VOID`
/// declaration maps to pass-level `Void`, every other declaration
/// (concrete, union, or `ANY`) is the tag itself. Single owner for
/// the `FuncInfo.declared` to `StaticTy` mapping: completed bodies
/// return it from `check_function_body_probed`, and inference-cycle
/// breaks return it while a body is still being checked, so call
/// sites see the declared signature in every expression position.
fn declared_return_ty(declared: &TypeTag) -> StaticTy {
    if matches!(declared, TypeTag::Void) {
        StaticTy::Void
    } else {
        StaticTy::Ty(declared.clone())
    }
}

/// Per-unit `FUNC` visibility for the sealed definition jail:
/// unit key to base name to whether the unit holds any live
/// top-level definition of that name. A name present with `false`
/// is known only from sealed positions (block-nested, inside a
/// `FUNC` body, or on a dead guard), so no body may call it and
/// no out-of-block call may resolve it. Recorded guard-blind over
/// every definition in the unit, including dead blocks collection
/// skips. Single owner behind `is_known_block_local` and the
/// walk-time jail snapshot.
type FuncVisibilityMap = HashMap<String, HashMap<String, bool>>;

/// Record one lowered tree's `FUNC` definitions into `out` (base
/// name to has-live-top-level). `sealed_ctx` marks positions below
/// the file top level; dead guards seal their subtree the same
/// way. Structured interiors ride the shared `child_bodies`
/// owner, so every body shape records exactly like collection.
fn record_func_visibility_lowered(
    lowered: &[super::closure::LoweredStep],
    sealed_ctx: bool,
    out: &mut HashMap<String, bool>,
) {
    for node in lowered {
        match node {
            // Block children are sealed whether the block guard is
            // live or dead; only the file top level is live-top.
            super::closure::LoweredStep::Block { body, .. } => {
                record_func_visibility_lowered(body, true, out);
            }
            super::closure::LoweredStep::Leaf(step) => {
                record_func_visibility_step(step, sealed_ctx, out);
            }
        }
    }
}

/// One leaf behind [`record_func_visibility_lowered`]: a `FuncDef`
/// records its name and seals its body; every other kind seals
/// its structured interiors.
fn record_func_visibility_step(step: &Step, sealed_ctx: bool, out: &mut HashMap<String, bool>) {
    let sealed_ctx = sealed_ctx || matches!(classify_guard(step.guard.as_ref()), GuardClass::Dead);
    match &step.kind {
        StepKind::FuncDef { name, body, .. } => {
            let live_top = out.entry(name.clone()).or_insert(false);
            if !sealed_ctx {
                *live_top = true;
            }
            record_func_visibility_lowered(&super::closure::lower_blocks(body), true, out);
        }
        kind => {
            for child in super::import::child_bodies(kind) {
                record_func_visibility_lowered(&super::closure::lower_blocks(child), true, out);
            }
        }
    }
}

/// Record one unit's whole lowered tree into `map` under its unit
/// key. Entry and file units record identically.
fn collect_func_visibility(
    unit: &str,
    lowered: &[super::closure::LoweredStep],
    map: &mut FuncVisibilityMap,
) {
    record_func_visibility_lowered(lowered, false, map.entry(unit.to_string()).or_default());
}

/// One probed `FUNC` definition as collected: owned spellings plus
/// return spelling, async flag, body, and definition site. Single owner
/// for the probe shape, so the module-touch walk never indexes tuple
/// positions.
struct CollectedProbe {
    params: Vec<oxdock_parser::SpelledParam>,
    return_type: String,
    is_async: bool,
    body: Vec<Step>,
    site: super::type_binder::DefSite,
}

/// One collected script function: resolved params, body, and owning
/// file module (#115, `None` for entry/REPL functions). The owner
/// decides whose shared store the body resolves against.
#[derive(Clone, Debug)]
struct FuncInfo {
    params: Vec<(String, TypeTag, bool)>,
    declared: TypeTag,
    is_async: bool,
    body: Vec<Step>,
    module: Option<String>,
    /// Base name for per-function import overlays (see
    /// `body_alias_scopes`): the call-site spellings vary, the
    /// (owner, name, definition site) triple does not.
    name: String,
    /// Definition site: distinguishes same-named block-local
    /// functions in different blocks of one unit.
    site: super::type_binder::DefSite,
    /// Defined below its file's top level (inside a block or
    /// another function body). Runtime seals every body in its
    /// definition jail, which excludes these names, so static
    /// resolution excludes them from frame and home hits alike;
    /// only same-block walk frames see them.
    block_local: bool,
}

/// One top-level binding with its guard and constness. Guards ride along
/// so platform-specific `LET`s/`CONST`s enforce coverage instead of
/// reading as unconditional. `is_const` distinguishes the binding
/// family: `$var = <expr>` reassignment, `LIST_APPEND`, and redeclaration
/// diagnostics consult it, and only `is_const` bindings satisfy `EXPORT CONST`.
#[derive(Clone, Debug)]
struct GuardedLet {
    name: String,
    tag: TypeTag,
    guard: Option<GuardExpr>,
    is_const: bool,
}
/// Module-owned bindings by module key.
type ModuleLets = HashMap<String, Vec<GuardedLet>>;

/// Fold top-level bindings into a static scope map: one entry list
/// per name so disjoint guards coexist exactly like the runtime
/// same-frame walk. Single owner behind module-store seeding and
/// entry `CONST` seeding; callers filter first (modules seed every
/// family, entry seeds `CONST` only).
fn seed_map(bindings: &[GuardedLet]) -> HashMap<String, Vec<Binding>> {
    let mut map: HashMap<String, Vec<Binding>> = HashMap::new();
    for entry in bindings {
        map.entry(entry.name.clone()).or_default().push(Binding {
            declared_tag: entry.tag.clone(),
            tag: entry.tag.clone(),
            guard: entry.guard.clone(),
            is_const: entry.is_const,
        });
    }
    map
}

/// Lexical environment: a stack of frames mirroring the runtime
/// `var_scopes`. Frames push on folded `Block` levels, branch and
/// loop bodies, and function entries; they pop on block exit or are
/// discarded with a fork. `LET` declares in the top frame only (a
/// duplicate there mirrors the runtime redeclaration error);
/// shadowing an outer frame is legal exactly where the runtime
/// pushes a scope. `$var = <expr>` reassignment and reads walk outward; types
/// never change on mutation (runtime coerces).
/// One live declaration: its readable tag (possibly null-narrowed
/// on this path), its declared tag (the `LET` type governing
/// writes, never narrowed), the guard it was declared under, and
/// whether it is a `CONST`. Same-scope duplicates with disjoint
/// guards coexist (only one path ever binds); reads unify across
/// entries since the path is unknowable statically.
#[derive(Clone, Debug)]
struct Binding {
    tag: TypeTag,
    declared_tag: TypeTag,
    guard: Option<GuardExpr>,
    is_const: bool,
}

#[derive(Clone, Default, Debug)]
struct Env {
    frames: Vec<HashMap<String, Vec<Binding>>>,
    /// Module-shared bindings visible to module-owned code (#115):
    /// the owning file's top-level `LET`s with a touch flag shared
    /// across forks (reads on any path mark the body state-dependent,
    /// which is what the harvest gate probes). Reads consult these
    /// after lexical frames miss; entry code never carries one.
    module: Option<ModuleScope>,
    /// Declared environment names, one set per lexical frame: `ENV`
    /// and `INHERIT_ENV` declare into the top frame, reads resolve
    /// outward. The stack mirrors `frames` push for push, so braced
    /// blocks, branch arms, and loop bodies scope declarations
    /// exactly like the runtime `push_scope` discards them. Contract
    /// names need no declaration (see the checker's admitted set);
    /// every other `env:` read must be preceded by an explicit
    /// declaration in the same file.
    env_frames: Vec<HashSet<String>>,
    /// Body-local nested `FUNC` definitions, one map per lexical
    /// frame (#322): mirrors the runtime registry save/restore
    /// frames, so a nested def shadows the home top-level and
    /// globals for the rest of its block in both layers. Pushed and
    /// popped with every other frame below, never separately.
    func_frames: Vec<HashMap<String, FuncInfo>>,
    /// Block-scoped `IMPORT` targets, one table per lexical frame:
    /// an `IMPORT` inside a block resolves within that block only,
    /// mirroring the runtime scope-frame unwind. Guards ride along
    /// so platform branches resolve exactly like unit-top entries.
    /// Pushed and popped with every other frame below, never
    /// separately; reads merge outer-to-inner over the checker's
    /// unit-top table.
    import_frames: Vec<super::native::AliasTargets>,
    /// Block-scoped bare-harvest shapes, one map per lexical frame:
    /// an `IMPORT [TYPE T FROM ...]` inside a block opens `T` for
    /// the rest of that block only, mirroring the runtime harvest
    /// scope-frame unwind. Each entry carries the defining-namespace
    /// shape when known (`None` for builtins and single-file unknowns,
    /// which resolve through the frozen table and builtin branches),
    /// so disjoint sibling scopes (`IF`/`ELSE`, sibling `FUNC`s)
    /// reuse one bare name with distinct shapes and resolve per
    /// scope exactly like the runtime leaf bindings. The frozen
    /// registry holds the first shape unit-wide (tags never depend
    /// on position for error listings); these frames select which
    /// shape each position sees, so a use before its `IMPORT`
    /// fails closed exactly like runtime execution order. Pushed and
    /// popped with every other frame, never separately; reads merge
    /// outer-to-inner with innermost winning, over the (empty) walk
    /// base.
    harvest_frames: Vec<HashMap<String, Option<TypeTag>>>,
}

/// Module-shared bindings plus a fork-shared touch flag. `Rc` (not
/// `Arc`): the checker is single-threaded; forks clone the `Rc` so a
/// touch on any conditional path is still observed after the fork is
/// discarded. Bindings keep per-declaration guards, so platform-guarded
/// top-level `LET`s enforce the same coverage as lexical frames.
#[derive(Clone, Debug)]
struct ModuleScope {
    /// Owning module key, so nested checks re-seed from the checker's
    /// module table instead of inheriting possibly-stale bindings.
    key: String,
    lets: HashMap<String, Vec<Binding>>,
    touched: std::rc::Rc<std::cell::Cell<bool>>,
}

/// Where a `RETURN`/`BREAK`/`CONTINUE` may legally land, mirroring
/// the runtime boundary errors one for one.
#[derive(Clone, Debug)]
enum RetCtx {
    Top,
    Func(String),
    Block,
    AsyncValue,
    AsyncStmt,
}

/// Walk context: message label, return boundary, loop depth,
/// plus the current step's guard for site-aware reads.
/// `BREAK` is legal with `loops > 0` or `switches > 0` (a `SWITCH`
/// consumes it, so an enclosing loop never sees it); `CONTINUE`
/// needs `loops > 0` (a `SWITCH` never captures it). Blocks,
/// functions, and tasks reset both (control never crosses those
/// boundaries at runtime).
#[derive(Clone)]
struct Scope<'x> {
    label: &'x str,
    ret: RetCtx,
    loops: usize,
    switches: usize,
    site: Option<GuardExpr>,
    /// Position of the current step for error attribution: the
    /// definition site plus the walk index. Set per step by the body
    /// walk; nested walks overwrite it for their steps. Rendered only
    /// at the error site via [`step_pos`], exactly like the runtime
    /// `step_error` context.
    pos: super::type_binder::DefSite,
    idx: usize,
}

/// Bundled `{{ MODULE::FUNC(args) }}` check input: callee
/// spelling, caller-split args, walk scope/depth, and the
/// shell-list gate flag. Threaded as one struct (never positional)
/// so the gate flag cannot transpose with depth at call sites.
struct TemplateCallInput<'a, 'x> {
    module: &'a str,
    name: &'a str,
    args: &'a [String],
    scope: &'a Scope<'x>,
    depth: usize,
    reject_list: bool,
}

/// Template argument context (`step N in label: QUAL() argument
/// `$param``). Single owner for the shape, so the static gate and
/// any future caller render it identically.
fn template_arg_ctx(scope: &Scope, qualified: &str, param: &str) -> String {
    format!(
        "{} in {}: {}() argument `${param}`",
        step_pos(scope.pos, scope.idx),
        scope.label,
        qualified,
    )
}

/// Bare step prefix (`step N: `). Single owner for the shape, so
/// binding reads pass a value, never a `format!`.
fn step_prefix(idx: usize) -> String {
    format!("step {}: ", idx + 1)
}

/// Bare step context (`step N`). Single owner for the shape, so
/// `check_arg`/`check_exact` call sites pass a value, never a
/// `format!`.
fn step_ctx(idx: usize) -> String {
    format!("step {}", idx + 1)
}

/// Position context for one step, mirroring the runtime `step_error`
/// rendering one for one: `step N` plus `line L` / `col C` when the
/// step carries coordinates (parsed scripts do; hand-built steps keep
/// the historical bare rendering).
fn step_pos(site: super::type_binder::DefSite, idx: usize) -> String {
    let mut loc = format!("step {}", idx + 1);
    if site.line > 0 {
        loc.push_str(&format!(", line {}", site.line));
        if site.col > 0 {
            loc.push_str(&format!(", col {}", site.col));
        }
    }
    loc
}

/// The pass state: collected functions, host metas, inference
/// memoization, recursion guard, and the linearity counter.
struct Checker<'a, P: ProcessManager> {
    exec: &'a ExecState<P>,
    funcs: HashMap<String, FuncInfo>,
    /// Module-owned top-level `LET`s by module key (#115): seeded into
    /// the environment when checking module-owned function bodies, so
    /// static resolution sees the same store the runtime drains into.
    /// Each entry carries its declaration guard, so platform-guarded
    /// bindings enforce path coverage instead of reading unconditionally.
    module_lets: ModuleLets,
    /// Entry top-level `LET`s: the full union, fallback for uncalled
    /// functions and single-file probes. Reachable entry bodies seed
    /// from `entry_let_scopes` instead: only bindings declared before
    /// the function's earliest reachable call site, mirroring the
    /// runtime outer scope the call actually observes. Guards preserved
    /// per binding so disjoint platform declarations accumulate instead
    /// of overwriting.
    entry_lets: Vec<GuardedLet>,
    /// Per-entry-function top-level `LET` view: bindings declared
    /// before the function's earliest reachable call site, keyed by
    /// [`FuncSite`] like `body_scopes`. Missing entries (uncalled
    /// dead code, single-file probes) fall back to the full
    /// `entry_lets` union.
    entry_let_scopes: HashMap<FuncSite, Vec<GuardedLet>>,
    /// Per-entry-function top-level harvest view: unit-top harvest
    /// origins executed before the function's earliest reachable call
    /// site, keyed by [`FuncSite`] like `body_scopes`. Missing
    /// entries (uncalled, single-file probes) fall back to the full
    /// `top_harvests` union.
    entry_harvest_scopes: HashMap<FuncSite, HashMap<String, super::state::TypeHarvestOrigin>>,
    /// Per-file-function top-level harvest view for calls during the
    /// file's own init: keyed by [`UnitFuncSite`]. Calls from
    /// outside observe the whole file (init already ran), so missing
    /// entries fall back to the full union like entry functions do.
    file_harvest_scopes: HashMap<UnitFuncSite, HashMap<String, super::state::TypeHarvestOrigin>>,
    /// The entry's top-level `ENV` / `INHERIT_ENV` union, plus one per
    /// module key. Function bodies seed from the union covering their
    /// file: a module function sees its own file's prelude
    /// declarations, never the importer's. Each file textually
    /// declares what it reads; module calls additionally execute in
    /// an isolated context (seed plus init contributions), so a
    /// module that reads without declaring fails here, before the
    /// first step.
    module_env_unions: HashMap<String, HashSet<String>>,
    entry_env_union: HashSet<String>,
    /// Contract-admitted env names: the `ENV_CONTRACTS.md` baseline
    /// plus engine-owned rows ([`seeded_env_names`](oxdock_process::seeded_env_names)).
    /// Uses of these need no declaration, exactly as the contract
    /// documents. Everything else must be declared in the same file.
    /// Harness/CLI-injected names are never admitted here: they route
    /// explicitly through `INHERIT_ENV`.
    seeded_env: HashSet<String>,
    hosts: HashMap<String, FuncMeta>,
    /// Template-capable host metadata only (`Pure` plus `Both` template
    /// arms). Runtime `{{ MODULE::FUNC }}` resolves through
    /// `pure_function_table`, never `Ctx` or `Script`, so the template
    /// gate reads this instead of `hosts`.
    pure_hosts: HashMap<String, FuncMeta>,
    inferred: HashMap<(String, DefSite), StaticTy>,
    inferring: Vec<(String, DefSite)>,
    visits: u64,
    /// Fail closed on qualified calls no table can resolve: set for
    /// the closure pass (which sees every unit's imports) so sibling
    /// aliases and typos bail instead of reading `ANY`. Bare
    /// `Checker::new` uses (single-file validation, collect-phase
    /// touch probes) stay lenient: without the closure they cannot
    /// tell an unimported alias from a not-yet-collected one.
    strict_qualified: bool,
    /// Home-scope function index (#319): every top-level `FUNC` per
    /// closure file, exported or private, keyed by (defining file,
    /// base name) to all guarded overloads. Disjoint guarded defs
    /// coexist like runtime `top_funcs`; resolution filters by the
    /// active site guard instead of last-wins. Entry top-level
    /// `FUNC`s index under (`"entry"`, base) the same way, so entry
    /// bodies resolve their own file frame (#322).
    home_funcs: HomeFuncs,
    /// First textual top-level `FUNC` per file, keyed like
    /// `home_funcs` (#322): harvests bind the first matching
    /// definition (mirroring `import_funcs`' first-match lookup),
    /// while the file frame serves the last live one. Separate
    /// index so neither lookup can drift into the other's rule.
    harvest_first: HashMap<(String, String), FuncInfo>,
    /// Bare-harvest visibility (#322): (importing unit, base) to
    /// defining file. An explicit harvest names its file, served in
    /// the importing unit like the runtime harvest map. Entry imports
    /// key under `"entry"`.
    harvested: HashMap<(String, String), String>,
    /// Top-level bare-harvest origins per unit: the subset of harvested
    /// names imported at the unit's top level (outside any `FUNC`
    /// body or block), each with its defining file or owning host.
    /// Function bodies seed their walk from exactly these (call-time
    /// leniency), so one function's local harvest never leaks into a
    /// sibling body, mirroring the per-function import overlays. The
    /// top-level walk itself starts empty and accumulates in execution
    /// order instead of reading this map.
    top_harvests: HashMap<String, HashMap<String, super::state::TypeHarvestOrigin>>,
    /// Precomputed leaf bindings per unit from `top_harvests`, built
    /// once per closure after the unit tables exist. Collection reads
    /// the active unit's map instead of rebuilding origins on every
    /// type lookup and function definition.
    harvest_bindings: HashMap<String, super::state::HarvestBindings>,
    /// Outbound alias targets for the checked unit: `ALIAS` to
    /// (defining file, import guard) pairs. `resolve_call` requires a
    /// unique resolvable target, so same-alias different-file imports
    /// cannot cross-resolve. Holds the unit top-level only: block
    /// imports merge in from the walk's lexical frames (see
    /// `effective_alias_targets`), unwinding with their block.
    alias_targets: super::native::AliasTargets,
    /// Walk-time import resolution: the closure tables plus the unit
    /// under check, so an `IMPORT` step records its defining file into
    /// the walk's lexical frame as the walk visits it (mirroring
    /// runtime execution order). `None` keeps single-file validation
    /// lenient: imports record nothing and reads fall back to the
    /// unit-top table.
    import_ctx: Option<ImportResolveCtx<'a>>,
    /// `EXPORT CONST` names per module key, populated alongside
    /// `module_lets` for the closure pass. Qualified `$ALIAS::NAME`
    /// reads gate against these: only listed names resolve, and only
    /// to `CONST` bindings.
    module_const_exports: HashMap<String, Vec<String>>,
    /// Outbound alias targets per closure file, keyed by module key:
    /// the unit scope each file's own qualified reads resolve under.
    /// [`resolve_const_ref`](Checker::resolve_const_ref) chases
    /// qualified `EXPORT CONST` forwards through these, so a hop
    /// always resolves in its exporting file's namespace, never the
    /// reader's.
    file_targets: HashMap<String, super::native::AliasTargets>,
    /// `EXPORT FUNC` names per module key, built from the closure
    /// files alongside `module_const_exports`. `resolve_call` reads
    /// these for the #319 missing-import hint: only listed
    /// (exported, never private) names can be suggested.
    module_func_exports: HashMap<String, Vec<String>>,
    /// Per-function import overlays: the unit top-level, keyed by
    /// (owner module key, `"entry"` for entry functions, function
    /// name). Swapped in while checking that body; the walk appends
    /// the body's own imports to its frame, so function-local imports
    /// resolve without leaking into sibling functions or the top level.
    body_scopes: BodyScopes,
    /// `EXPORT TYPE` names per module key for qualified type
    /// verification: `ALIAS::FOO` resolves only when the target file
    /// exports `FOO`. Populated from the closure alongside const and
    /// func exports; single owner with those maps.
    module_type_exports: HashMap<String, Vec<String>>,
    /// Nesting depth inside `ISOLATED` bodies: the isolated allowlist node
    /// is legal only below an `ISOLATED` head, at any depth including
    /// through nested blocks and nested `ISOLATED` itself.
    isolated_depth: usize,
    /// Unit whose type tables scope this walk: the owning file's key
    /// (`entry` for entry bodies). Set per body/file so unimported
    /// `ALIAS::NAME` fails closed per unit instead of leaking via the
    /// shared `ExecState`.
    active_unit: String,
    /// Enclosing-function harvest seeds: the unit-top shapes each active
    /// `check_function_body` seeded, innermost last. Nested `FUNC`
    /// definitions inherit the enclosing truncation instead of resetting
    /// to the full union, so calling the outer before an `IMPORT`
    /// gates the inner exactly like the runtime call floor does.
    /// Uncalled tops keep the full union (lenient); the stack only
    /// narrows, never widens.
    func_harvest_stack: Vec<HashMap<String, Option<TypeTag>>>,
    /// Sealed block-local names for the body currently being
    /// checked, innermost last: pushed by the walk for bodies of
    /// block-local definitions, which cannot call themselves or
    /// block-local siblings at runtime. Resolution fails those
    /// names closed with `unknown function` instead of widening.
    func_jail: Vec<HashSet<String>>,
    /// Shell-form `RUN` argument inference in progress: while set,
    /// string literals (and RPN constants) check their embedded
    /// templates with the list gate on, mirroring the runtime
    /// `in_run_shell_arg` flag. Set by `check_step_args` for
    /// `StepKind::Run`, inherited by inline blocks, cleared across
    /// function-body checks (`check_function_body_probed`).
    in_run_shell_arg: bool,
    /// Per-unit `FUNC` visibility (see [`FuncVisibilityMap`]):
    /// seeded once per closure so sealed-name resolution is scoped
    /// to the owning unit, never the merged cross-unit function
    /// map. Empty in lenient single-file checkers, where the home
    /// index clause of `is_known_block_local` still applies.
    func_visibility: FuncVisibilityMap,
}

/// Closure tables plus the unit under check, so an `IMPORT` step
/// resolves its defining file while the walk visits it. Single owner
/// for walk-time resolution; the collection phase (`unit_imports`)
/// shares the same `resolve_static_top_level` rule.
#[derive(Clone, Copy)]
struct ImportResolveCtx<'a> {
    files: &'a [super::import::ClosureFile],
    parent: Option<&'a GuardedPath>,
    dir: &'a GuardedPath,
    is_entry: bool,
}

/// Read-only [`ModuleGraphView`](super::native::ModuleGraphView) over
/// borrowed closure tables. One struct serves the static twin and the
/// eager closure check, so both read the same tables through the same
/// code.
struct CheckerConstView<'a> {
    exports: &'a HashMap<String, Vec<String>>,
    targets: &'a HashMap<String, super::native::AliasTargets>,
    lets: &'a ModuleLets,
}

impl super::native::ModuleGraphView for CheckerConstView<'_> {
    fn const_exports(&self, file: &str) -> Option<&[String]> {
        self.exports.get(file).map(Vec::as_slice)
    }

    fn alias_targets(&self, file: &str) -> super::native::AliasTargets {
        self.targets.get(file).cloned().unwrap_or_default()
    }

    fn binding(&self, file: &str, name: &str) -> super::native::BindingPresence {
        use super::native::BindingPresence;
        match self
            .lets
            .get(file)
            .and_then(|lets| lets.iter().find(|entry| entry.name == name))
        {
            Some(entry) if entry.is_const => BindingPresence::Const,
            Some(_) => BindingPresence::Let,
            None => BindingPresence::Absent,
        }
    }
}

/// Probe whether harvesting `names` from a module body would observe
/// module state (#115): returns the first state-touching name, if any.
/// The file body never executes on harvest, so a stateful harvest has
/// no initialized store to read; it must fail and direct the author to
/// a full import. Pure helpers probe clean.
pub(crate) fn harvest_touches_module<P: ProcessManager>(
    exec: &ExecState<P>,
    module: &str,
    steps: &[Step],
    names: &[String],
) -> DiagnosticResult<Option<String>> {
    let mut checker = Checker::new(exec);
    checker.active_unit = super::import::unit_key(Some(module)).to_string();
    checker.module_lets.insert(
        module.to_string(),
        module_lets_for_unit(steps, exec, super::import::unit_key(Some(module)))?
            .into_iter()
            .collect(),
    );
    checker
        .module_env_unions
        .insert(module.to_string(), file_env_union(steps));
    for name in names {
        let Some(probe) = steps.iter().find_map(|step| match &step.kind {
            StepKind::FuncDef {
                name: def_name,
                params,
                return_type,
                is_async,
                body,
                ..
            } if def_name == name => Some(CollectedProbe {
                params: params.clone(),
                return_type: return_type.clone(),
                is_async: *is_async,
                body: body.clone(),
                site: def_site_from_step(step),
            }),
            _ => None,
        }) else {
            continue;
        };
        let probe_key = format!("__probe__{MODULE_SEPARATOR}{name}");
        checker.define_collected(
            &probe_key,
            vec![probe_key.clone()],
            &probe.params,
            &probe.return_type,
            probe.is_async,
            &probe.body,
            Some(module),
            probe.site,
            false,
        )?;
        if checker.func_touches_module(&probe_key)? {
            return Ok(Some(name.clone()));
        }
    }
    Ok(None)
}

/// Defining-namespace shape for one harvest origin: file harvests
/// resolve in the defining file's unit table, host harvests through
/// the shared host-ownership rule, builtins and unresolvable names
/// yield `None`. Snapshot-pure (no live execution state), so static
/// validation never observes a prior run's retained closure. Single
/// owner for the origin leaf so body seeding, collection, and the
/// walk-time shape cannot disagree.
fn harvest_origin_shape(
    snapshot: &super::state::TypeSnapshot,
    name: &str,
    origin: &super::state::TypeHarvestOrigin,
) -> Option<TypeTag> {
    if TypeTag::builtin(name).is_some() {
        return None;
    }
    match origin {
        super::state::TypeHarvestOrigin::File { file } => snapshot
            .type_registry
            .units
            .get(file)
            .and_then(|m| m.get(name))
            .cloned(),
        super::state::TypeHarvestOrigin::Host { host } => snapshot.host_owned_tag_free(host, name),
    }
}

/// Live leaf bindings from walk shapes: the runtime
/// `HarvestBindings` single owner shared here so static leaf
/// resolution cannot drift from execution. `from_host` stays
/// false (tag resolution needs shapes only; host reporting
/// reads `is_host_harvest_for_unit` at runtime).
fn harvest_entries_from_shapes(shapes: &HashMap<String, TypeTag>) -> super::state::HarvestBindings {
    let mut out = super::state::HarvestBindings::new();
    for (name, tag) in shapes {
        out.insert(
            name.clone(),
            super::state::HarvestEntry {
                raw: super::state::RawTarget(String::new()),
                shape: Some(tag.clone()),
                from_host: false,
            },
        );
    }
    out
}

/// Live harvest bindings for a top-level origin set: resolvable
/// shapes become leaf entries, builtins and unresolvable names stay
/// absent and fall through to the builtin/unknown branches. Single
/// owner for the origin-to-binding projection so collection and body
/// seeding serve identical shapes.
fn harvest_entries_for_origins(
    snapshot: &super::state::TypeSnapshot,
    origins: &HashMap<String, super::state::TypeHarvestOrigin>,
) -> super::state::HarvestBindings {
    let mut shapes: HashMap<String, TypeTag> = HashMap::new();
    for (name, origin) in origins {
        if let Some(tag) = harvest_origin_shape(snapshot, name, origin) {
            shapes.insert(name.clone(), tag);
        }
    }
    harvest_entries_from_shapes(&shapes)
}

/// Precomputed leaf bindings for every unit's top-level origins:
/// built once per closure after the unit tables exist, so collection
/// never rebuilds origins per lookup. Single owner for the per-unit
/// projection; checkers clone the map instead of restating the loop.
fn build_harvest_bindings(
    snapshot: &super::state::TypeSnapshot,
    top_harvests: &HashMap<String, HashMap<String, super::state::TypeHarvestOrigin>>,
) -> HashMap<String, super::state::HarvestBindings> {
    let mut out = HashMap::new();
    for (unit, origins) in top_harvests {
        out.insert(unit.clone(), harvest_entries_for_origins(snapshot, origins));
    }
    out
}

/// Input bundle for indexed top-level `LET` collection: the folded
/// blocks to scan plus the namespace they resolve against.
/// `harvest_bindings` carries the unit's precomputed top-level leaf
/// bindings (`None` on single-file probes, which fail closed for
/// harvests); when present, they serve harvested shapes exactly like
/// execution does.
struct ModuleLetsInput<'a, P: ProcessManager> {
    exec: &'a ExecState<P>,
    lowered: &'a [super::closure::LoweredStep],
    unit: &'a str,
    alias_targets: &'a super::native::AliasTargets,
    type_exports: &'a HashMap<String, Vec<String>>,
    harvest_bindings: Option<&'a super::state::HarvestBindings>,
}

/// Top-level `LET` bindings of one file body: the declarations that
/// execution makes visible to that file's functions (drained into the
/// shared store for modules, held in the outer scope for the entry).
/// Names resolve through the same tags execution uses; dead-guarded
/// steps are skipped exactly like collection skips them. Each binding
/// Unit-scoped top-level `LET`s: `decl_type` resolves in `unit`'s
/// tables so a file's own `CONFIG` never leaks or hijacks.
fn module_lets_for_unit<P: ProcessManager>(
    steps: &[Step],
    exec: &ExecState<P>,
    unit: &str,
) -> DiagnosticResult<Vec<GuardedLet>> {
    // Single-file / runtime path: live `AliasTargets` for the unit.
    // Harvests fail closed on probes (no origins), so unimported and
    // unexecuted names fail per file exactly like closure validation.
    // Fold once here so the core below only ever walks lowered blocks.
    let lowered = super::closure::lower_blocks(steps);
    let alias_targets = super::import::unit_alias_targets(exec, unit);
    let exports = super::typing::module_type_exports_map(exec);
    module_lets_for_unit_with_input(ModuleLetsInput {
        exec,
        lowered: &lowered,
        unit,
        alias_targets: &alias_targets,
        type_exports: &exports,
        harvest_bindings: None,
    })
}

fn module_lets_for_unit_with_input<P: ProcessManager>(
    input: ModuleLetsInput<'_, P>,
) -> DiagnosticResult<Vec<GuardedLet>> {
    Ok(module_lets_indexed_for_unit_with_input(input)?
        .into_iter()
        .map(|(binding, _)| binding)
        .collect())
}

fn module_lets_indexed_for_unit_with_input<P: ProcessManager>(
    input: ModuleLetsInput<'_, P>,
) -> DiagnosticResult<Vec<(GuardedLet, usize)>> {
    let mut out = Vec::new();
    let mut idx = 0usize;
    collect_module_lets_lowered(&input, input.lowered, &mut idx, &mut out)?;
    Ok(out)
}

/// Single owner for snapshot-pure static unit tag resolution:
/// the owning unit's tables plus top-level harvest origins with the
/// walk's unit-top alias targets (never caller globals), so
/// unimported `ALIAS::NAME` fails closed per body. Harvests stay
/// snapshot-pure (`None` bindings fail closed like unresolvable
/// names), so single-file probes never observe live runtime state.
fn resolve_static_unit_tag<P: ProcessManager>(
    exec: &ExecState<P>,
    unit: &str,
    alias_targets: &super::native::AliasTargets,
    type_exports: &HashMap<String, Vec<String>>,
    harvest_bindings: Option<&super::state::HarvestBindings>,
    decl_type: &str,
) -> DiagnosticResult<TypeTag> {
    exec.type_env.resolve_tag_with_targets_visible(
        unit,
        alias_targets,
        type_exports,
        decl_type,
        super::typing::ResolveVisibility {
            harvest_visible: None,
            harvest_entries: harvest_bindings,
            // Static collection stays snapshot-pure.
            local_aliases: None,
            defining_aliases: None,
        },
    )
}

/// One lowered walk behind `module_lets_indexed_for_unit_with_input`:
/// block recursion plus per-leaf binding collection. Flat positions
/// advance past every leaf (definitions included, dead guards
/// skipped) via the shared `lowered_leaf_count` owner, so the
/// indices stay aligned with the `step_idx` values the import and
/// call lowerers record for the same unit. Dead blocks contribute
/// nothing, like the unit walks.
fn collect_module_lets_lowered<P: ProcessManager>(
    input: &ModuleLetsInput<'_, P>,
    lowered: &[super::closure::LoweredStep],
    idx: &mut usize,
    out: &mut Vec<(GuardedLet, usize)>,
) -> DiagnosticResult<()> {
    for node in lowered {
        match node {
            super::closure::LoweredStep::Block { body, guard, .. } => {
                if guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    // Dead blocks never execute, but their leaves still
                    // occupy flat `steps` positions: advance past them
                    // so later indices stay aligned. `lower_blocks`
                    // never emits guarded blocks today, so this fires
                    // only for synthetic trees.
                    *idx += super::closure::lowered_leaf_count(body);
                    continue;
                }
                collect_module_lets_lowered(input, body, idx, out)?;
            }
            super::closure::LoweredStep::Leaf(step) => {
                let pos = *idx;
                *idx += 1;
                if matches!(classify_guard(step.guard.as_ref()), GuardClass::Dead) {
                    continue;
                }
                // Every top-level binding counts, whatever its
                // right-hand side, so capture/async/readline
                // initializers resolve exactly like plain `LET`/`CONST`.
                match &step.kind {
                    StepKind::Bind {
                        var,
                        decl_type,
                        is_const,
                        ..
                    } => {
                        // Snapshot-pure on both paths: `None` bindings
                        // fail closed for harvests exactly like
                        // unresolvable names, so single-file probes
                        // never observe live runtime state.
                        let tag = resolve_static_unit_tag(
                            input.exec,
                            input.unit,
                            input.alias_targets,
                            input.type_exports,
                            input.harvest_bindings,
                            decl_type,
                        )
                        .map_err(|err| check_diag::check_var_tag(var, err))?;
                        out.push((
                            GuardedLet {
                                name: clean_var(var),
                                tag,
                                guard: step.guard.clone(),
                                is_const: *is_const,
                            },
                            pos,
                        ));
                    }
                    StepKind::ReadLine { var } | StepKind::Prompt { var, .. } => {
                        out.push((
                            GuardedLet {
                                name: clean_var(var),
                                tag: TypeTag::String,
                                guard: step.guard.clone(),
                                is_const: false,
                            },
                            pos,
                        ));
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

/// Validate one `IMPORT [TYPE ...]` harvest: resolve the path against
/// the importing file's directory through the closure (no filesystem;
/// expansion already loaded everything) and EXPORT-gate each name.
/// Collision checking lives in `build_unit_tables` (top-level only);
/// persistence belongs to execution, so this records nothing and
/// leaves no runtime harvest state behind.
/// Validate one `FileHarvest` site's type names against the defining
/// file's exports. Strict file resolution: the builder already
/// classified this site as a file harvest and resolved its defining
/// key, so a missing key fails closed instead of falling back to
/// host.
fn merge_file_harvest(
    files: &[ClosureFile],
    raw_bare: &HashMap<String, HashMap<String, super::typing::SpelledTypeAlias>>,
    path: &str,
    defining: Option<&str>,
    type_names: &[String],
) -> DiagnosticResult<()> {
    // Entry-first resolution ran once in the builder (`finish` probes
    // the entry dir before the unit dir for entry-unit imports, so an
    // outside-workspace entry finds its sibling lib instead of
    // aborting with "not in the import closure"). Nested file units
    // resolve purely against their own directory. Validation reuses
    // the recorded key, never re-probes.
    let Some(key) = defining else {
        return Err(check_diag::import_not_in_closure(path));
    };
    let Some(file) = files.iter().find(|f| f.key == key) else {
        return Err(check_diag::import_not_in_closure(path));
    };
    let Some(aliases) = raw_bare.get(&file.key) else {
        return Err(check_diag::import_not_in_closure(path));
    };
    for name in type_names {
        // Harvest validity lives in `super::import::gate_harvested_name`
        // (single owner, shared with the runtime): export gate first,
        // then the defined check, so static and runtime fail
        // identically. Defined-ness reads the precomputed lowered set
        // (same guard-blind coverage as the runtime raw scan).
        // Persistence belongs to execution (`insert_imported_type_*`)
        // and the unit-table build (`build_unit_tables` collision
        // check), so validation never pre-populates runtime harvest
        // state that would leak unexecuted or function-local names
        // into `TYPES()` or sibling scopes.
        super::import::gate_harvested_name(&super::import::HarvestGateInput {
            kind: ExportKind::Type,
            exports: &file.exports,
            name,
            path,
            defined: aliases.contains_key(name),
        })?;
        // No second presence check: the gate already failed closed
        // above on the same predicate, so reaching here proves the
        // alias present.
    }
    Ok(())
}

/// Validate one `HostTypes` site's type names against the host
/// module. Strict host check: the walk already classified this site
/// as a host harvest, so resolution never probes the filesystem.
/// Delegates to the closure-owned host check, so build-time and
/// validation-time failures share one key.
fn merge_host_harvest<P: ProcessManager>(
    exec: &ExecState<P>,
    path: &str,
    type_names: &[String],
) -> DiagnosticResult<()> {
    if exec.module_table.modules.contains_key(path) {
        return super::closure::check_host_harvest_types(&exec.type_env, path, type_names);
    }
    Err(check_diag::import_not_in_closure(path))
}

/// Bare-harvest edges (#322): (importing unit, base) to defining
/// file, read off the builder's conservative recording (entry keyed
/// `"entry"`). Host paths are skipped: host funcs resolve through
/// the host map. Single conservative owner with `merge_harvests_in`:
/// nested and dead-guard bodies validate like expansion, so
/// unexecuted conditional harvests fail loud at runtime.
fn collect_func_harvest_edges<P: ProcessManager>(
    exec: &ExecState<P>,
    site: &super::closure::ConservativeSite,
    unit: &str,
    out: &mut HashMap<(String, String), String>,
) -> DiagnosticResult<()> {
    let Some(harvest) = site.directive.bare_func_harvest() else {
        return Ok(());
    };
    if exec.module_table.modules.contains_key(harvest.path) {
        return Ok(());
    }
    let Some(key) = site.defining.as_deref() else {
        return Err(check_diag::import_not_in_closure(harvest.path));
    };
    for name in harvest.funcs {
        out.insert((unit.to_string(), name.clone()), key.to_string());
    }
    Ok(())
}

/// Validate every `IMPORT [TYPE ...]` harvest in the conservative
/// recording (live, dead, and nested bodies alike: validation is
/// conservative, like expansion). Each arm consumes the compiled
/// classification without re-arbitrating: file sites resolve strictly
/// as files, host sites check strictly as hosts.
fn merge_harvests_from_conservative<P: ProcessManager>(
    exec: &ExecState<P>,
    files: &[ClosureFile],
    raw_bare: &HashMap<String, HashMap<String, super::typing::SpelledTypeAlias>>,
    conservative: &HashMap<super::closure::UnitId, Vec<super::closure::ConservativeSite>>,
) -> DiagnosticResult<()> {
    // Sorted for deterministic diagnostics across units.
    let mut units: Vec<super::closure::UnitId> = conservative.keys().copied().collect();
    units.sort_by_key(|unit| unit.0);
    for unit in units {
        for site in &conservative[&unit] {
            match site.directive.type_harvest() {
                Some(super::closure::TypeHarvestSite::File { path, types, .. }) => {
                    merge_file_harvest(files, raw_bare, path, site.defining.as_deref(), types)?;
                }
                Some(super::closure::TypeHarvestSite::Host { host, types, .. }) => {
                    merge_host_harvest(exec, host, types)?;
                }
                None => {}
            }
        }
    }
    Ok(())
}
/// Run the static pass over the entry script plus the entire import
/// closure (#115). Every transitively imported file is collected and
/// checked before the first step executes: cross-file calls resolve
/// against the collected signatures (arity and argument types enforced
/// at the call site), and nested files cannot smuggle type errors past
/// the entry gate. Cycles, depth overflow, and parse failures surface
/// during expansion, also before any step runs.
///
/// Scoping is per-file: every check runs with exactly its own file's
/// aliases plus the shared harvests visible, never another file's
/// defs, so same-named types in different files coexist. Harvests are
/// explicit global requests (collision-checked loud); a bare `IMPORT`
/// of a file exposes its exports only as `ALIAS::NAME`.
///
pub struct ClosureTargets {
    pub targets_all: HashMap<String, super::native::AliasTargets>,
    pub type_exports: HashMap<String, Vec<String>>,
    pub type_aliases: HashMap<String, Vec<super::type_binder::BoundTypeAlias>>,
}

pub fn validate_script_closure<P: ProcessManager>(
    files: &[super::import::ClosureFile],
    blocks: &HashMap<super::closure::UnitId, Vec<super::closure::LoweredStep>>,
    directives: &HashMap<super::closure::UnitId, Vec<super::closure::SitedDirective>>,
    conservative: &HashMap<super::closure::UnitId, Vec<super::closure::ConservativeSite>>,
    exec: &mut ExecState<P>,
) -> DiagnosticResult<ClosureTargets> {
    // Single-pass per-unit defined harvest: every unit's spelled
    // aliases collected once from its pre-folded blocks (entry under
    // `UnitId::ENTRY`, files under their index units), plus
    // guard-blind func names for file units only (only file sites
    // pass through `collect_site_lowered`), serving the export
    // check, harvest gating, and every scope below. Block bodies
    // count guard-blind (raw steps hold them as flat scope-marked
    // siblings); structured interiors stay excluded.
    let mut raw_bare: HashMap<String, HashMap<String, super::typing::SpelledTypeAlias>> =
        HashMap::new();
    let mut func_defined: HashMap<String, HashSet<String>> = HashMap::new();
    let entry_defined = super::typing::collect_unit_defined_lowered(
        blocks
            .get(&super::closure::UnitId::ENTRY)
            .map_or(&[][..], Vec::as_slice),
        &exec.type_env,
    )?;
    raw_bare.insert(super::import::ENTRY_UNIT.to_string(), entry_defined.aliases);
    for (idx, file) in files.iter().enumerate() {
        let unit = super::closure::UnitId((idx as u32).saturating_add(1));
        let file_defined = super::typing::collect_unit_defined_lowered(
            blocks.get(&unit).map_or(&[][..], Vec::as_slice),
            &exec.type_env,
        )?;
        raw_bare.insert(file.key.clone(), file_defined.aliases);
        func_defined.insert(file.key.clone(), file_defined.funcs);
    }
    for file in files {
        let local = raw_bare.get(&file.key);
        for name in &file.exports.types {
            if local.is_none_or(|map| !map.contains_key(name)) {
                return Err(check_diag::import_export_type_mismatch(&file.path, name));
            }
        }
    }
    // Per-unit scope defs projected once from the precomputed spelled
    // maps, serving every alias scope below without re-walking blocks
    // per function.
    let unit_defs: HashMap<String, Vec<(String, String)>> = raw_bare
        .iter()
        .map(|(unit, map)| {
            (
                unit.clone(),
                map.iter()
                    .map(|(name, spelled)| (name.clone(), spelled.target.clone()))
                    .collect(),
            )
        })
        .collect();
    // Per-unit harvests first: every `IMPORT [TYPE ...]` across entry
    // and files resolves through the closure, EXPORT-gated,
    // collision-checked loud. Harvests land under their importer unit;
    // file-local defs stay per-file, so same-named types coexist.
    let entry_base = super::import::import_base(exec);
    let entry_parent = exec.entry_file.as_ref().and_then(|entry| entry.parent());
    let outcome: DiagnosticResult<ClosureTargets> = (|| {
        merge_harvests_from_conservative(exec, files, &raw_bare, conservative)?;
        // Collect funcs per unit so params resolve in the defining
        // file's scope. Harvested funcs land under their import alias
        // (bare harvests stay bare); bodies check below.
        let mut all_funcs = HashMap::new();
        let mut all_lets: ModuleLets = HashMap::new();
        let mut all_const_exports: HashMap<String, Vec<String>> = HashMap::new();
        // Home-scope index (#319): every top-level `FUNC` per file,
        // exported or private, for sibling validation. Built
        // alongside `all_funcs` so both see identical definitions.
        let mut home_funcs: HomeFuncs = HashMap::new();
        // First textual def per file for harvest binding (#322):
        // mirrors `import_funcs` first-match. Extended alongside
        // `home_funcs` so both indexes see identical definitions.
        let mut harvest_first: HashMap<(String, String), FuncInfo> = HashMap::new();
        // Bare-harvest visibility (#322): base name to defining file
        // for every bare harvest in the closure. Global like the
        // runtime harvest map: an explicit harvest names its file.
        let mut harvested: HashMap<(String, String), String> = HashMap::new();
        // Per-unit file-import aliases: the entry's own top-level
        // imports plus each file's own top-level imports. Block-nested
        // imports scope to their block (resolved from the walk's
        // lexical frames), never to the unit table.
        // Zero-function modules contribute no `ALIAS::` func keys, so
        // the alias set (not a func-key prefix scan) proves the
        // namespace known. Scoped per unit so sibling modules cannot
        // cross-resolve each other's `AS` aliases.
        let mut entry_targets: super::native::AliasTargets = HashMap::new();
        unit_imports_from_directives(
            directives
                .get(&super::closure::UnitId::ENTRY)
                .map_or(&[][..], Vec::as_slice),
            &exec.module_table,
            &mut entry_targets,
            None,
        );
        let mut file_targets: HashMap<String, super::native::AliasTargets> = HashMap::new();
        for (idx, file) in files.iter().enumerate() {
            let unit = super::closure::UnitId((idx as u32).saturating_add(1));
            let unit_directives = directives.get(&unit).map_or(&[][..], Vec::as_slice);
            let mut targets = HashMap::new();
            unit_imports_from_directives(unit_directives, &exec.module_table, &mut targets, None);
            file_targets.insert(file.key.clone(), targets);
        }
        // Top-level bare-harvest origins per unit, filled alongside
        // the table build below: function bodies seed their walk from
        // exactly these (call-time leniency), while nested harvests
        // stay scoped to their own walk.
        let mut top_harvests: HashMap<String, HashMap<String, super::state::TypeHarvestOrigin>> =
            HashMap::new();
        // Per-unit canonical type tables: each importer's qualified
        // `ALIAS::NAME` resolves in the defining file's own namespace
        // (never the importer's), storing `TypeTag` directly so
        // defaults and aliases survive. Scoped lookup keeps unimported
        // names unknown per unit (dry-run fails closed) and lets
        // independent files reuse the same alias without colliding.
        let bound_type_aliases: HashMap<String, Vec<super::type_binder::BoundTypeAlias>>;
        {
            let mut targets_all: HashMap<String, super::native::AliasTargets> = HashMap::new();
            targets_all.insert(super::import::ENTRY_UNIT.to_string(), entry_targets.clone());
            for (k, v) in &file_targets {
                targets_all.insert(k.clone(), v.clone());
            }
            let mut exports_map: HashMap<String, Vec<String>> = HashMap::new();
            for file in files {
                exports_map.insert(file.key.clone(), file.exports.types.clone());
            }
            // Per-unit harvested bare imports: explicit bare `TYPE T`
            // harvests resolve in their defining file's namespace on
            // demand inside the single unit-table build below, then stay
            // visible to their importer unit. No second pass: the request
            // list is scanned first and handed to the builder, so locals
            // referencing harvests resolve in the same pass that
            // defines them. Every failure propagates: a broken harvest
            // fails the closure even when unused.
            let mut to_harvest: Vec<super::typing::HarvestRequest> = Vec::new();
            {
                // Bare-harvest universe read off the compiled live
                // directives: every unit-top and nested bare site with
                // its recorded defining key, never re-lowering blocks
                // or re-resolving paths. Unresolved file paths fall
                // back to host names exactly like the previous step
                // scan, failing closed later when no host owns the
                // name. `is_unit_top` marks top-level harvests.
                let mut units: Vec<super::closure::UnitId> = directives.keys().copied().collect();
                units.sort_by_key(|unit| unit.0);
                for unit in units {
                    let importer: &str = if unit == super::closure::UnitId::ENTRY {
                        super::import::ENTRY_UNIT
                    } else {
                        let Some(file) = files.get(unit.0 as usize - 1) else {
                            continue;
                        };
                        file.key.as_str()
                    };
                    for sited in &directives[&unit] {
                        // Single projection owner: the file arm reuses
                        // the recorded defining key (falling back to
                        // host), the host arm names its owner directly.
                        match sited.directive.bare_type_harvest() {
                            Some(super::closure::BareHarvestSite::File { path, types }) => {
                                let origin = match sited.defining.as_deref() {
                                    Some(file) => super::state::TypeHarvestOrigin::File {
                                        file: file.to_string(),
                                    },
                                    None => super::state::TypeHarvestOrigin::Host {
                                        host: path.to_string(),
                                    },
                                };
                                for name in types {
                                    to_harvest.push(super::typing::HarvestRequest {
                                        importer: importer.to_string(),
                                        origin: origin.clone(),
                                        name: name.clone(),
                                        top_level: sited.is_unit_top,
                                    });
                                }
                            }
                            Some(super::closure::BareHarvestSite::Host { host, types }) => {
                                for name in types {
                                    to_harvest.push(super::typing::HarvestRequest {
                                        importer: importer.to_string(),
                                        origin: super::state::TypeHarvestOrigin::Host {
                                            host: host.to_string(),
                                        },
                                        name: name.clone(),
                                        top_level: sited.is_unit_top,
                                    });
                                }
                            }
                            None => {}
                        }
                    }
                }
            }
            // Top-level harvest origins per unit for body seeding:
            // function bodies resolve harvests call-time leniently,
            // but only top-level harvests are visible there; nested
            // (function- or block-local) harvests stay scoped to
            // their own walk, mirroring the per-function overlays.
            for req in &to_harvest {
                if req.top_level {
                    top_harvests
                        .entry(req.importer.clone())
                        .or_default()
                        .insert(req.name.clone(), req.origin.clone());
                }
            }
            bound_type_aliases = super::typing::build_unit_tables(
                &mut exec.type_env,
                &super::typing::BuildUnitTablesInput {
                    raw_bare: &raw_bare,
                    targets: &targets_all,
                    exports: &exports_map,
                    harvests: &to_harvest,
                },
            )?;
            // Persist per-unit raws for introspection (`TYPE_DESCRIBE`):
            // resolved tables drive resolution, raws drive target text.
            // Project spelled values to target strings; coordinates stay
            // on the bound vectors, never in the raw directory.
            for (unit, map) in raw_bare {
                exec.set_raw_aliases_for_unit(
                    &unit,
                    map.into_iter()
                        .map(|(name, spelled)| (name, spelled.target))
                        .collect(),
                );
            }
            // Direct host harvests (`IMPORT [HOST AS HM]` type-only) still
            // need `HM::HOST_TYPE` entries for the importing unit: the
            // table builder already binds host-owned types per alias, so
            // no global insertion here (which previously leaked across
            // units and collided on same-alias reuse).
        }
        // Leaf bindings once per closure: built here after the unit
        // tables exist, then cloned into every checker instead of
        // rebuilding origins per file (`O(N)`, never `O(N^2)`).
        let harvest_bindings = build_harvest_bindings(&exec.type_env, &top_harvests);
        // Per-function overlays: file-top imports plus each body
        // subtree, so function-local imports resolve inside their
        // function without leaking into sibling functions or the
        // top level (mirroring the runtime dynamic scope).
        let mut body_scopes: BodyScopes = HashMap::new();
        collect_body_scopes_lowered(
            blocks
                .get(&super::closure::UnitId::ENTRY)
                .map_or(&[][..], Vec::as_slice),
            super::import::ENTRY_UNIT,
            &entry_targets,
            &mut body_scopes,
        );
        for (idx, file) in files.iter().enumerate() {
            let unit = super::closure::UnitId((idx as u32).saturating_add(1));
            collect_body_scopes_lowered(
                blocks.get(&unit).map_or(&[][..], Vec::as_slice),
                &file.key,
                &file_targets.get(&file.key).cloned().unwrap_or_default(),
                &mut body_scopes,
            );
        }
        let entry_lets: Vec<GuardedLet>;
        {
            let mut checker = Checker::new(exec);
            checker.active_unit = super::import::ENTRY_UNIT.to_string();
            checker.alias_targets = entry_targets.clone();
            checker.file_targets = file_targets.clone();
            checker.top_harvests = top_harvests.clone();
            checker.harvest_bindings = harvest_bindings.clone();
            checker.module_type_exports = files
                .iter()
                .map(|f| (f.key.clone(), f.exports.types.clone()))
                .collect();
            checker.collect_lowered(
                blocks
                    .get(&super::closure::UnitId::ENTRY)
                    .map_or(&[][..], Vec::as_slice),
            )?;
            // Entry file frame (#322): index the entry top-level
            // `FUNC`s under the entry unit key, mirroring
            // `collect_home` for files (dead-guarded defs skipped).
            checker.collect_home_entry_lowered(
                blocks
                    .get(&super::closure::UnitId::ENTRY)
                    .map_or(&[][..], Vec::as_slice),
                false,
            )?;
            extend_funcs_checked(&mut all_funcs, checker.funcs, "entry")?;
            home_funcs.extend(checker.home_funcs);
            entry_lets = module_lets_for_unit_with_input(ModuleLetsInput {
                exec,
                lowered: blocks
                    .get(&super::closure::UnitId::ENTRY)
                    .map_or(&[][..], Vec::as_slice),
                unit: super::import::ENTRY_UNIT,
                alias_targets: &entry_targets,
                type_exports: &checker.module_type_exports,
                harvest_bindings: harvest_bindings.get(super::import::ENTRY_UNIT),
            })?;
        }
        for (idx, file) in files.iter().enumerate() {
            let unit = super::closure::UnitId((idx as u32).saturating_add(1));
            let defs = unit_defs.get(&file.key).map_or(&[][..], Vec::as_slice);
            {
                let mut checker = Checker::new(exec);
                checker.active_unit = file.key.clone();
                checker.alias_targets = file_targets.get(&file.key).cloned().unwrap_or_default();
                checker.file_targets = file_targets.clone();
                checker.top_harvests = top_harvests.clone();
                checker.harvest_bindings = harvest_bindings.clone();
                checker.module_type_exports = files
                    .iter()
                    .map(|f| (f.key.clone(), f.exports.types.clone()))
                    .collect();
                let file_lets = module_lets_for_unit_with_input(ModuleLetsInput {
                    exec,
                    lowered: blocks.get(&unit).map_or(&[][..], Vec::as_slice),
                    unit: &file.key,
                    alias_targets: &checker.alias_targets,
                    type_exports: &checker.module_type_exports,
                    harvest_bindings: harvest_bindings.get(&file.key),
                })?;
                checker.module_lets.insert(file.key.clone(), file_lets);
                // Site-invariant gate inputs resolve once per file:
                // neither the defined sets nor the defs slice moves
                // across sites.
                let Some(gate_funcs) = func_defined.get(&file.key) else {
                    return Err(check_diag::import_not_in_closure(&file.path));
                };
                let gates = SiteGateSets {
                    funcs: gate_funcs,
                    aliases: defs,
                };
                for site in &file.sites {
                    checker.collect_site_lowered(
                        site,
                        file,
                        blocks.get(&unit).map_or(&[][..], Vec::as_slice),
                        &gates,
                    )?;
                }
                checker.collect_home_lowered(
                    file,
                    blocks.get(&unit).map_or(&[][..], Vec::as_slice),
                    false,
                )?;
                extend_funcs_checked(&mut all_funcs, checker.funcs, &file.path)?;
                home_funcs.extend(checker.home_funcs);
                harvest_first.extend(checker.harvest_first);
                all_lets.insert(
                    file.key.clone(),
                    checker.module_lets.remove(&file.key).unwrap_or_default(),
                );
                all_const_exports.insert(file.key.clone(), file.exports.consts.clone());
            }
        }
        // Eager forward check: every qualified `EXPORT CONST
        // ALIAS::NAME` must resolve through the shared walk now, even
        // when no expression reads it yet. An unread dangling
        // re-export is still a broken export list, so it fails here
        // instead of waiting for a first read that never comes.
        {
            let view = CheckerConstView {
                exports: &all_const_exports,
                targets: &file_targets,
                lets: &all_lets,
            };
            for file in files {
                for entry in &file.exports.consts {
                    if let Some((_, base)) = split_qualified(entry) {
                        super::native::chase_const_forward(&view, &file.key, base, entry)
                            .map_err(|diag| check_diag::check_ctx_wrap(&file.key, &diag))?;
                    }
                }
            }
        }
        // Bare-harvest edges (#322): every conservative site for the
        // entry and every file, attributed to the importing unit.
        // Entry imports key under the entry unit.
        {
            let entry_sites: &[super::closure::ConservativeSite] = conservative
                .get(&super::closure::UnitId::ENTRY)
                .map_or(&[][..], Vec::as_slice);
            for site in entry_sites {
                collect_func_harvest_edges(exec, site, super::import::ENTRY_UNIT, &mut harvested)?;
            }
            for (idx, file) in files.iter().enumerate() {
                let unit = super::closure::UnitId((idx as u32).saturating_add(1));
                let unit_sites: &[super::closure::ConservativeSite] =
                    conservative.get(&unit).map_or(&[][..], Vec::as_slice);
                for site in unit_sites {
                    collect_func_harvest_edges(exec, site, &file.key, &mut harvested)?;
                }
            }
        }
        // Earliest-call LET views for entry functions (entry runs
        // top level sequentially, so calls only observe earlier
        // bindings; module bodies keep their whole-file union).
        let type_exports_for_scopes: HashMap<String, Vec<String>> = files
            .iter()
            .map(|f| (f.key.clone(), f.exports.types.clone()))
            .collect();
        let entry_let_scopes = entry_let_scopes(EntryLetScopesInput {
            all_funcs: &all_funcs,
            lets: ModuleLetsInput {
                exec,
                lowered: blocks
                    .get(&super::closure::UnitId::ENTRY)
                    .map_or(&[][..], Vec::as_slice),
                unit: super::import::ENTRY_UNIT,
                alias_targets: &entry_targets,
                type_exports: &type_exports_for_scopes,
                harvest_bindings: harvest_bindings.get(super::import::ENTRY_UNIT),
            },
        })?;
        let entry_harvest_scopes = entry_harvest_scopes(
            directives
                .get(&super::closure::UnitId::ENTRY)
                .map_or(&[][..], Vec::as_slice),
            blocks
                .get(&super::closure::UnitId::ENTRY)
                .map_or(&[][..], Vec::as_slice),
            &all_funcs,
            &top_harvests,
        );
        // Per-file harvest views for module functions called during
        // their own file's init: lexical like the entry. Calls from
        // outside observe the whole file (init already ran), so
        // missing entries fall back to the full union.
        let mut file_harvest_scopes: HashMap<
            UnitFuncSite,
            HashMap<String, super::state::TypeHarvestOrigin>,
        > = HashMap::new();
        for (idx, file) in files.iter().enumerate() {
            let unit = super::closure::UnitId((idx as u32).saturating_add(1));
            for (key, scoped) in unit_harvest_scopes(
                directives.get(&unit).map_or(&[][..], Vec::as_slice),
                blocks.get(&unit).map_or(&[][..], Vec::as_slice),
                &all_funcs,
                &top_harvests,
                &file.key,
            ) {
                file_harvest_scopes.insert(key.in_unit(file.key.clone()), scoped);
            }
        }
        // Earliest-call alias gating: a top-level call before an
        // import fails at runtime, so called bodies observe only
        // earlier imports instead of the full unit table.
        patch_body_scopes_earliest_calls(
            blocks,
            files,
            directives,
            &all_funcs,
            &exec.module_table,
            &mut body_scopes,
        );
        // Per-unit sealed-name visibility for every checker below:
        // recorded guard-blind over every definition in each unit
        // (dead blocks included), so resolution never consults the
        // merged cross-unit function map for block-local knowledge.
        let mut func_visibility: FuncVisibilityMap = HashMap::new();
        collect_func_visibility(
            super::import::ENTRY_UNIT,
            blocks
                .get(&super::closure::UnitId::ENTRY)
                .map_or(&[][..], Vec::as_slice),
            &mut func_visibility,
        );
        for (idx, file) in files.iter().enumerate() {
            let unit = super::closure::UnitId((idx as u32).saturating_add(1));
            collect_func_visibility(
                &file.key,
                blocks.get(&unit).map_or(&[][..], Vec::as_slice),
                &mut func_visibility,
            );
        }
        // Infer every collected function under its owner's scope
        // FIRST, into one shared memo, so call sites reuse
        // owner-checked signatures instead of inferring in whatever
        // scope happens to be current. Sorted for determinism.
        let mut inferred: HashMap<(String, DefSite), StaticTy> = HashMap::new();
        let mut keys: Vec<String> = all_funcs.keys().cloned().collect();

        keys.sort();
        for key in keys {
            let owner = all_funcs.get(&key).and_then(|info| info.module.clone());
            let site = all_funcs
                .get(&key)
                .map_or(DefSite::unknown(), |info| info.site);
            // Inference runs under the owner's own alias scope, so a
            // sibling module's alias never makes an unknown callee look
            // known while inferring.
            let owner_targets: super::native::AliasTargets = match &owner {
                None => entry_targets.clone(),
                Some(module) => file_targets.get(module).cloned().unwrap_or_default(),
            };
            {
                let import_ctx = match &owner {
                    None => Some(ImportResolveCtx {
                        files,
                        parent: entry_parent.as_ref(),
                        dir: &entry_base,
                        is_entry: true,
                    }),
                    Some(module) => {
                        files
                            .iter()
                            .find(|f| f.key == *module)
                            .map(|file| ImportResolveCtx {
                                files,
                                parent: None,
                                dir: &file.dir,
                                is_entry: false,
                            })
                    }
                };
                let mut checker = seeded_checker(
                    exec,
                    &all_funcs,
                    &home_funcs,
                    &harvest_first,
                    &harvested,
                    &all_lets,
                    &all_const_exports,
                    &entry_lets,
                    &inferred,
                    files,
                    &owner_targets,
                    &body_scopes,
                    &entry_let_scopes,
                    &entry_harvest_scopes,
                    &file_harvest_scopes,
                    &file_targets,
                    import_ctx,
                    &top_harvests,
                    &harvest_bindings,
                    blocks,
                    &func_visibility,
                );
                checker.active_unit = super::import::unit_key(owner.as_deref()).to_string();
                let ty = checker.func_return(&key, 0)?;
                inferred.insert((key.clone(), site), ty);
            }
        }
        // Infer private home entries under the same owner scope, so a
        // broken unexported helper fails here like any collected
        // function instead of surfacing only when a sibling calls it.
        // Entries already inferred under a collected key are skipped.
        // Sorted for determinism.
        let mut home_keys: Vec<(String, String)> = home_funcs.keys().cloned().collect();
        home_keys.sort();
        for (module, base) in home_keys {
            let canonical = super::native::file_func_key(&module, &base);
            let Some(overloads) = home_funcs.get(&(module.clone(), base.clone())) else {
                continue;
            };
            let Some((_, info)) = overloads.last().cloned() else {
                continue;
            };
            if inferred.contains_key(&(canonical.clone(), info.site)) {
                continue;
            }
            let owner_targets: super::native::AliasTargets =
                file_targets.get(&module).cloned().unwrap_or_default();
            {
                let import_ctx = if module == super::import::ENTRY_UNIT {
                    Some(ImportResolveCtx {
                        files,
                        parent: entry_parent.as_ref(),
                        dir: &entry_base,
                        is_entry: true,
                    })
                } else {
                    files
                        .iter()
                        .find(|f| f.key == module)
                        .map(|file| ImportResolveCtx {
                            files,
                            parent: None,
                            dir: &file.dir,
                            is_entry: false,
                        })
                };
                let mut checker = seeded_checker(
                    exec,
                    &all_funcs,
                    &home_funcs,
                    &harvest_first,
                    &harvested,
                    &all_lets,
                    &all_const_exports,
                    &entry_lets,
                    &inferred,
                    files,
                    &owner_targets,
                    &body_scopes,
                    &entry_let_scopes,
                    &entry_harvest_scopes,
                    &file_harvest_scopes,
                    &file_targets,
                    import_ctx,
                    &top_harvests,
                    &harvest_bindings,
                    blocks,
                    &func_visibility,
                );
                checker.active_unit = module.clone();
                let ty = checker.func_return_owned(&info, &canonical, 0)?;
                inferred.insert((canonical.clone(), info.site), ty);
            }
        }
        // Check every body with exactly its own scope visible: entry
        // defs for the entry, file defs for each file. Calls resolve
        // against the pre-inferred signatures; bodies never see
        // another file's defs.
        /// Fresh checker seeded with the collected functions, module lets,
        /// entry lets, and environment unions. Built per scope so every
        /// check runs with exactly its own file's aliases plus the shared
        /// harvests visible.
        #[allow(clippy::too_many_arguments)]
        fn seeded_checker<'a, P: ProcessManager>(
            exec: &'a mut ExecState<P>,
            funcs: &HashMap<String, FuncInfo>,
            home_funcs: &HomeFuncs,
            harvest_first: &HashMap<(String, String), FuncInfo>,
            harvested: &HashMap<(String, String), String>,
            lets: &ModuleLets,
            const_exports: &HashMap<String, Vec<String>>,
            entry_lets: &[GuardedLet],
            inferred: &HashMap<(String, DefSite), StaticTy>,
            files: &'a [ClosureFile],
            alias_targets: &super::native::AliasTargets,
            body_scopes: &BodyScopes,
            entry_let_scopes: &HashMap<FuncSite, Vec<GuardedLet>>,
            entry_harvest_scopes: &HashMap<
                FuncSite,
                HashMap<String, super::state::TypeHarvestOrigin>,
            >,
            file_harvest_scopes: &HashMap<
                UnitFuncSite,
                HashMap<String, super::state::TypeHarvestOrigin>,
            >,
            file_targets: &HashMap<String, super::native::AliasTargets>,
            import_ctx: Option<ImportResolveCtx<'a>>,
            top_harvests: &HashMap<String, HashMap<String, super::state::TypeHarvestOrigin>>,
            harvest_bindings: &HashMap<String, super::state::HarvestBindings>,
            blocks: &HashMap<super::closure::UnitId, Vec<super::closure::LoweredStep>>,
            func_visibility: &FuncVisibilityMap,
        ) -> Checker<'a, P> {
            let mut checker = Checker::new(exec);
            checker.func_visibility = func_visibility.clone();
            checker.funcs = funcs.clone();
            checker.home_funcs = home_funcs.clone();
            checker.harvest_first = harvest_first.clone();
            checker.harvested = harvested.clone();
            checker.module_lets = lets.clone();
            checker.module_const_exports = const_exports.clone();
            checker.module_func_exports = files
                .iter()
                .map(|file| (file.key.clone(), file.exports.funcs.clone()))
                .collect();
            checker.module_type_exports = files
                .iter()
                .map(|file| (file.key.clone(), file.exports.types.clone()))
                .collect();
            checker.entry_lets = entry_lets.to_vec();
            checker.entry_let_scopes = entry_let_scopes.clone();
            checker.entry_harvest_scopes = entry_harvest_scopes.clone();
            checker.file_harvest_scopes = file_harvest_scopes.clone();
            checker.inferred = inferred.clone();
            checker.strict_qualified = true;
            checker.alias_targets = alias_targets.clone();
            checker.import_ctx = import_ctx;
            checker.file_targets = file_targets.clone();
            checker.body_scopes = body_scopes.clone();
            checker.top_harvests = top_harvests.clone();
            checker.harvest_bindings = harvest_bindings.clone();
            checker.build_env_unions(files, blocks);
            checker
        }
        {
            // Lexical order: top-level walks start from an empty base
            // and accumulate imports in walk order (`record_walk_import`
            // appends as steps are visited), so a use before its
            // `IMPORT` fails closed exactly like runtime (which records
            // on execution). Function bodies stay lenient via the
            // full `body_scopes` overlays swapped in per body.
            let empty_targets: super::native::AliasTargets = HashMap::new();
            seeded_checker(
                exec,
                &all_funcs,
                &home_funcs,
                &harvest_first,
                &harvested,
                &all_lets,
                &all_const_exports,
                &entry_lets,
                &inferred,
                files,
                &empty_targets,
                &body_scopes,
                &entry_let_scopes,
                &entry_harvest_scopes,
                &file_harvest_scopes,
                &file_targets,
                Some(ImportResolveCtx {
                    files,
                    parent: entry_parent.as_ref(),
                    dir: &entry_base,
                    is_entry: true,
                }),
                &top_harvests,
                &harvest_bindings,
                blocks,
                &func_visibility,
            )
            .check_top_level_lowered(
                blocks
                    .get(&super::closure::UnitId::ENTRY)
                    .map_or(&[][..], Vec::as_slice),
            )?;
        }
        for (idx, file) in files.iter().enumerate() {
            let unit = super::closure::UnitId((idx as u32).saturating_add(1));
            {
                let empty_targets: super::native::AliasTargets = HashMap::new();
                seeded_checker(
                    exec,
                    &all_funcs,
                    &home_funcs,
                    &harvest_first,
                    &harvested,
                    &all_lets,
                    &all_const_exports,
                    &entry_lets,
                    &inferred,
                    files,
                    &empty_targets,
                    &body_scopes,
                    &entry_let_scopes,
                    &entry_harvest_scopes,
                    &file_harvest_scopes,
                    &file_targets,
                    Some(ImportResolveCtx {
                        files,
                        parent: None,
                        dir: &file.dir,
                        is_entry: false,
                    }),
                    &top_harvests,
                    &harvest_bindings,
                    blocks,
                    &func_visibility,
                )
                .check_import_body_lowered(
                    &file.key,
                    blocks.get(&unit).map_or(&[][..], Vec::as_slice),
                    Some(&file.key),
                )?;
            }
        }
        let mut targets_all = file_targets;
        targets_all.insert(super::import::ENTRY_UNIT.to_string(), entry_targets);
        let type_exports: HashMap<String, Vec<String>> = files
            .iter()
            .map(|f| (f.key.clone(), f.exports.types.clone()))
            .collect();
        Ok(ClosureTargets {
            targets_all,
            type_exports,
            type_aliases: bound_type_aliases,
        })
    })();
    outcome
}

/// Same pass returning the visit count, for the linearity test: the
/// count must stay proportional to input size on adversarial input.
/// Test-only: production calls `validate_script_closure`.
#[cfg(test)]
pub fn validate_script_types_counted<P: ProcessManager>(
    steps: &[Step],
    exec: &ExecState<P>,
) -> DiagnosticResult<u64> {
    let mut checker = Checker::new(exec);
    checker.entry_env_union = file_env_union(steps);
    checker.entry_lets = module_lets_for_unit(steps, exec, super::import::ENTRY_UNIT)?;
    let lowered = super::closure::lower_blocks(steps);
    collect_func_visibility(
        super::import::ENTRY_UNIT,
        &lowered,
        &mut checker.func_visibility,
    );
    checker.collect_lowered(&lowered)?;
    checker.check_top_level_lowered(&lowered)?;
    for key in checker.func_keys() {
        checker.func_return(&key, 0)?;
    }
    Ok(checker.visits)
}

/// Test-only lowered top-level walk over a caller-built tree: synthetic
/// `Block` guards (which the parser never emits) pin the folded walk
/// directly. Production calls `validate_script_closure`.
#[cfg(test)]
pub(crate) fn check_top_level_lowered_for_test<P: ProcessManager>(
    exec: &ExecState<P>,
    lowered: &[super::closure::LoweredStep],
) -> DiagnosticResult<()> {
    let mut checker = Checker::new(exec);
    checker.check_top_level_lowered(lowered)
}

/// Test-only file home walk over a caller-built tree: synthetic
/// `Block` guards (which the parser never emits) pin harvest
/// recording directly. Reports whether the named def landed in
/// `harvest_first` and in `home_funcs` (owned bools, no retention).
/// Production calls `validate_script_closure`.
#[cfg(test)]
pub(crate) fn collect_home_lowered_for_test<P: ProcessManager>(
    exec: &ExecState<P>,
    file: &super::import::ClosureFile,
    lowered: &[super::closure::LoweredStep],
    name: &str,
) -> DiagnosticResult<(bool, bool)> {
    let mut checker = Checker::new(exec);
    checker.collect_home_lowered(file, lowered, false)?;
    let key = (file.key.clone(), name.to_string());
    Ok((
        checker.harvest_first.contains_key(&key),
        checker.home_funcs.contains_key(&key),
    ))
}

/// Pointer-identity-aware tag equality. `TypeTag` carries no
/// `PartialEq` (descriptors are unsized vtables), and structural
/// comparison would equate distinct registrations; descriptors are
/// `'static` singletons, so pointer equality is the sound rule.
/// Shared with the union resolve path for member deduplication.
pub(super) fn tags_equal(left: &TypeTag, right: &TypeTag) -> bool {
    super::typing::tags_equal(left, right)
}

/// Single mismatch constructor for exact shape checks: names both
/// sides structurally. The three call sites below reported
/// byte-identical text before; they share this now so a wording fix
/// lands once.
fn exact_mismatch(ctx: &str, expected: &TypeTag, actual: &TypeTag) -> Diagnostic {
    check_diag::check_exact_mismatch(ctx, expected, actual)
}

/// Map-kind tags: bare words, fixed shapes, and value shapes alike.
/// Literals whose every element is maplike join as a union over
/// deduplicated shapes instead of collapsing to a bare list.
fn is_maplike(tag: &TypeTag) -> bool {
    matches!(tag, TypeTag::Map | TypeTag::Record(..) | TypeTag::MapOf(_))
}

/// List-kind tags, mirroring [`is_maplike`] for nested lists.
fn is_listlike(tag: &TypeTag) -> bool {
    matches!(tag, TypeTag::List | TypeTag::ListOf(_))
}

/// Recursive order-free structural equivalence: `Record` fields
/// match order-free (open flag included) with recursion into field
/// types, `ListOf` / `MapOf` / `HandleOf` recurse into payloads,
/// `Union` members match
/// order-free with recursion, and primitives / customs delegate to
/// `tags_equal`. Single owner for list-literal deduplication, so
/// key-reordered `[{a: 1, b: 2}, {b: 2, a: 1}]` collapses to one shape
/// at any nesting depth.
fn structural_tags_equal(left: &TypeTag, right: &TypeTag) -> bool {
    if std::mem::discriminant(left) != std::mem::discriminant(right) {
        return false;
    }
    match (left, right) {
        (
            TypeTag::String
            | TypeTag::Int
            | TypeTag::Float
            | TypeTag::Bool
            | TypeTag::Null
            | TypeTag::List
            | TypeTag::Map
            | TypeTag::Pipe
            | TypeTag::Handle
            | TypeTag::Void
            | TypeTag::Duration
            | TypeTag::Path
            | TypeTag::Semaphore
            | TypeTag::Permit
            | TypeTag::Any,
            _,
        ) => tags_equal(left, right),
        (TypeTag::Custom(_), TypeTag::Custom(_)) => tags_equal(left, right),
        (TypeTag::ListOf(a), TypeTag::ListOf(b))
        | (TypeTag::MapOf(a), TypeTag::MapOf(b))
        | (TypeTag::HandleOf(a), TypeTag::HandleOf(b)) => structural_tags_equal(a, b),
        (TypeTag::Record(a_fields, a_open), TypeTag::Record(b_fields, b_open)) => {
            if a_open != b_open || a_fields.len() != b_fields.len() {
                return false;
            }
            a_fields.iter().all(|field| {
                b_fields.iter().any(|other| {
                    other.name == field.name
                        && other.optional == field.optional
                        && other.default.is_some() == field.default.is_some()
                        && structural_tags_equal(&other.ty, &field.ty)
                })
            })
        }
        (TypeTag::Union(_, a_members), TypeTag::Union(_, b_members)) => {
            a_members.len() == b_members.len()
                && a_members.iter().all(|member| {
                    b_members
                        .iter()
                        .any(|other| structural_tags_equal(member, other))
                })
        }
        (TypeTag::LiteralUnion(_, a_members), TypeTag::LiteralUnion(_, b_members)) => {
            a_members.len() == b_members.len()
                && a_members.iter().all(|member| b_members.contains(member))
                && b_members.iter().all(|member| a_members.contains(member))
        }
        _ => false,
    }
}

/// Whether `other` fits inside a union's member set: a concrete
/// type fits when some member admits it exactly; a union fits when
/// every one of its members fits some member here. Coverage rides
/// [`check_exact_tags`], the single exact-shape owner, so compounds
/// carrying literal sets (`LIST<"a" | "b">` under `LIST<STRING>`,
/// `MAP<k: "a">` under `MAP<k: STRING>`) fit structurally instead
/// of needing a special case per nesting shape. Single owner for
/// the subset half of [`unify`], so joins cannot drift from
/// membership.
fn union_covers(members: &[TypeTag], other: &TypeTag) -> bool {
    match other {
        // An empty union covers vacuously without the guard,
        // minting a bottom type `check_exact_tags` refuses.
        TypeTag::Union(_, om) => {
            !om.is_empty()
                && om
                    .iter()
                    .all(|m| members.iter().any(|s| check_exact_tags(s, m, "").is_ok()))
        }
        _ => members
            .iter()
            .any(|s| check_exact_tags(s, other, "").is_ok()),
    }
}

/// Pure shape compatibility over a closure snapshot: exact shape
/// compatibility for same-constructor tags, element by element, field
/// by field, with `ANY` deferring to the runtime walk. No scalar
/// coercion inside collections. Single owner for every nested
/// position, shared by static checking and LSP hover and completion.
/// No `Checker` state: recursion threads only tags and context.
pub fn check_exact_tags(expected: &TypeTag, actual: &TypeTag, ctx: &str) -> DiagnosticResult<()> {
    if tags_equal(expected, actual) {
        return Ok(());
    }
    if matches!(expected, TypeTag::Any) || matches!(actual, TypeTag::Any) {
        return Ok(());
    }
    // Closed literal sets admit only subsets: a singleton literal
    // fits the set naming it, a wider set never fits a narrower
    // one, and any literal set widens to `STRING`. A plain `STRING`
    // actual never satisfies a set here: membership is a value
    // question the runtime walk decides, so exact positions fail
    // it loudly instead of guessing.
    if let (TypeTag::LiteralUnion(_, subset), TypeTag::LiteralUnion(_, superset)) =
        (actual, expected)
    {
        // An empty actual set admits vacuously without this guard,
        // minting a bottom type no other tag has (the `Union` arm
        // below refuses empty the same way).
        if subset.is_empty() {
            return Err(exact_mismatch(ctx, expected, actual));
        }
        return if subset.iter().all(|member| superset.contains(member)) {
            Ok(())
        } else {
            Err(exact_mismatch(ctx, expected, actual))
        };
    }
    if matches!(expected, TypeTag::String) && matches!(actual, TypeTag::LiteralUnion(..)) {
        return Ok(());
    }
    if let TypeTag::Union(_, a_members) = actual {
        if a_members.is_empty() {
            return Err(exact_mismatch(ctx, expected, actual));
        }
        for member in a_members.iter() {
            check_exact_tags(expected, member, ctx)?;
        }
        return Ok(());
    }
    if let TypeTag::Union(_, e_members) = expected {
        for member in e_members.iter() {
            if check_exact_tags(member, actual, ctx).is_ok() {
                return Ok(());
            }
        }
        return Err(exact_mismatch(ctx, expected, actual));
    }
    match (actual, expected) {
        (TypeTag::ListOf(a), TypeTag::ListOf(e)) => {
            check_exact_tags(e, a.as_ref(), &format!("{ctx}[0]"))
        }
        (TypeTag::MapOf(a), TypeTag::MapOf(e)) => check_exact_tags(e, a.as_ref(), ctx),
        (TypeTag::HandleOf(a), TypeTag::HandleOf(e)) => check_exact_tags(e, a, ctx),
        (TypeTag::HandleOf(a), TypeTag::Handle) => {
            if matches!(a.as_ref(), TypeTag::Void) {
                return Err(exact_mismatch(ctx, expected, actual));
            }
            Ok(())
        }
        (TypeTag::Handle, TypeTag::HandleOf(e)) => {
            if matches!(e.as_ref(), TypeTag::Any) {
                Ok(())
            } else {
                Err(exact_mismatch(ctx, expected, actual))
            }
        }
        (TypeTag::Record(a_fields, a_open), TypeTag::Record(e_fields, e_open)) => {
            // An open actual may carry extra keys at runtime, so it
            // can never satisfy a closed expected exactly, even when
            // every pinned field matches.
            if *a_open && !*e_open {
                return Err(exact_mismatch(ctx, expected, actual));
            }
            for field in e_fields.iter() {
                match a_fields.iter().find(|found| found.name == field.name) {
                    Some(found) => {
                        if !field.optional
                            && field.default.is_none()
                            && found.optional
                            && found.default.is_none()
                        {
                            return Err(check_diag::check_missing_field(ctx, &field.name));
                        }
                        check_exact_tags(&field.ty, &found.ty, &format!("{ctx}.{}", field.name))?;
                    }
                    None if field.optional || field.default.is_some() => {}
                    None => {
                        return Err(check_diag::check_missing_field(ctx, &field.name));
                    }
                }
            }
            // Extra actual fields fail only against a closed expected:
            // an open expected permits them unchecked, like the
            // runtime walk.
            if !*e_open {
                for field in a_fields.iter() {
                    if e_fields.iter().any(|known| known.name == field.name) {
                        continue;
                    }
                    return Err(check_diag::check_record_unknown_field(ctx, &field.name));
                }
            }
            Ok(())
        }
        (TypeTag::Record(a_fields, _), TypeTag::MapOf(inner)) => {
            // Pinned fields check exactly; extra keys of an open
            // actual defer to the runtime walk against `inner`.
            for field in a_fields.iter() {
                check_exact_tags(inner, &field.ty, &format!("{ctx}.{}", field.name))?;
            }
            Ok(())
        }
        (TypeTag::Map, TypeTag::Record(..))
        | (TypeTag::Map, TypeTag::MapOf(_))
        | (TypeTag::List, TypeTag::ListOf(_)) => Ok(()),
        (TypeTag::ListOf(_), TypeTag::List)
        | (TypeTag::Record(..), TypeTag::Map)
        | (TypeTag::MapOf(_), TypeTag::Map) => Ok(()),
        (TypeTag::MapOf(v_ty), TypeTag::Record(e_fields, _)) => {
            for field in e_fields.iter() {
                if field.optional || field.default.is_some() {
                    continue;
                }
                let field_ctx = format!("{ctx}.{}", field.name);
                if let TypeTag::Union(_, arms) = v_ty.as_ref() {
                    let mut admitted = false;
                    for arm in arms.iter() {
                        if check_exact_tags(&field.ty, arm, &field_ctx).is_ok() {
                            admitted = true;
                            break;
                        }
                    }
                    if !admitted {
                        return Err(exact_mismatch(&field_ctx, &field.ty, v_ty));
                    }
                } else {
                    check_exact_tags(&field.ty, v_ty, &field_ctx)?;
                }
            }
            Ok(())
        }
        _ => Err(exact_mismatch(ctx, expected, actual)),
    }
}

/// Unify two terminal types: equal stays, any `ANY` widens to `ANY`
/// (unidirectional — `ANY` never narrows to concrete), subset-union
/// joins yield the enclosing union, same-constructor containers join
/// payload-wise, same-kind containment widens to the bare word,
/// everything else fails naming both. `VOID` joins only `VOID`.
fn unify(left: TypeTag, right: TypeTag, ctx: &str) -> DiagnosticResult<TypeTag> {
    if tags_equal(&left, &right) {
        return Ok(left);
    }
    if matches!(left, TypeTag::Void) || matches!(right, TypeTag::Void) {
        return Err(check_diag::check_cannot_unify(ctx, &left, &right));
    }
    if matches!(left, TypeTag::Any) || matches!(right, TypeTag::Any) {
        return Ok(TypeTag::Any);
    }
    // Literal-set joins merge members (branch literals widen to the
    // set naming both), and any literal set widens to `STRING`.
    if let (Some(a_members), Some(b_members)) = (left.literal_members(), right.literal_members()) {
        let mut merged: Vec<String> = a_members.to_vec();
        for member in b_members {
            if !merged.contains(member) {
                merged.push(member.clone());
            }
        }
        return Ok(TypeTag::literal_union(merged));
    }
    if matches!(left, TypeTag::String) && matches!(right, TypeTag::LiteralUnion(..))
        || matches!(right, TypeTag::String) && matches!(left, TypeTag::LiteralUnion(..))
    {
        return Ok(TypeTag::String);
    }
    // Subset-union joins: a member (or sub-union) joining its own
    // union yields the enclosing union. Partially overlapping or
    // disjoint unions fall through and fail loudly below: no `Any`
    // degradation, so joins never silently widen.
    if let TypeTag::Union(_, ref members) = left
        && union_covers(members, &right)
    {
        return Ok(left);
    }
    if let TypeTag::Union(_, ref members) = right
        && union_covers(members, &left)
    {
        return Ok(right);
    }
    // Same-constructor containers join payload-wise (see
    // `unify_structural_containers`): branch lists
    // `LIST<STRING>` (literals mixed with a templated string) and
    // `LIST<"ssh" | ...>` (all literals) unify element-wise instead
    // of failing at the container head.
    if let Some(joined) = unify_structural_containers(&left, &right, ctx) {
        return joined;
    }
    // Same-kind containment: a shaped value IS its bare word, so mixed
    // branches widen to the general tag instead of failing. Narrowing
    // never happens here: unknown shapes never unify INTO fixed ones.
    if matches!(
        (&left, &right),
        (TypeTag::ListOf(_), TypeTag::List) | (TypeTag::List, TypeTag::ListOf(_))
    ) {
        return Ok(TypeTag::List);
    }
    if matches!(
        (&left, &right),
        (TypeTag::Record(..), TypeTag::Map)
            | (TypeTag::Map, TypeTag::Record(..))
            | (TypeTag::Record(..), TypeTag::MapOf(_))
            | (TypeTag::MapOf(_), TypeTag::Record(..))
            | (TypeTag::MapOf(_), TypeTag::Map)
            | (TypeTag::Map, TypeTag::MapOf(_))
    ) {
        return Ok(TypeTag::Map);
    }
    Err(check_diag::check_cannot_unify(ctx, &left, &right))
}

/// Payload-wise join for same-constructor containers: lists, maps,
/// and handles recurse into their payload, and records with the
/// same field names, optionality, defaults, aliases, and openness
/// join field by field, so `LIST<STRING>` meets
/// `LIST<"a" | "b">` element-wise (the leaf literal rules in
/// [`unify`] decide each payload) instead of failing at the
/// container head. A payload failure names the enclosing pair,
/// never the inner leaf alone. `None` when the pair shares no
/// container shape, leaving mixed-kind widening and the loud
/// failure to [`unify`]. Single owner for container joins,
/// mirroring [`join_container_elements`] element inference.
fn unify_structural_containers(
    left: &TypeTag,
    right: &TypeTag,
    ctx: &str,
) -> Option<DiagnosticResult<TypeTag>> {
    match (left, right) {
        (TypeTag::ListOf(a), TypeTag::ListOf(b)) => {
            match unify(a.as_ref().clone(), b.as_ref().clone(), ctx) {
                Ok(joined) => Some(Ok(TypeTag::ListOf(std::sync::Arc::new(joined)))),
                Err(_) => Some(Err(check_diag::check_cannot_unify(ctx, left, right))),
            }
        }
        (TypeTag::MapOf(a), TypeTag::MapOf(b)) => {
            match unify(a.as_ref().clone(), b.as_ref().clone(), ctx) {
                Ok(joined) => Some(Ok(TypeTag::MapOf(std::sync::Arc::new(joined)))),
                Err(_) => Some(Err(check_diag::check_cannot_unify(ctx, left, right))),
            }
        }
        (TypeTag::HandleOf(a), TypeTag::HandleOf(b)) => {
            match unify(a.as_ref().clone(), b.as_ref().clone(), ctx) {
                Ok(joined) => Some(Ok(TypeTag::HandleOf(std::sync::Arc::new(joined)))),
                Err(_) => Some(Err(check_diag::check_cannot_unify(ctx, left, right))),
            }
        }
        (TypeTag::Record(a_fields, a_open), TypeTag::Record(b_fields, b_open))
            if a_open == b_open && a_fields.len() == b_fields.len() =>
        {
            let mut fields: Vec<oxdock_parser::Field> = Vec::with_capacity(a_fields.len());
            for field in a_fields.iter() {
                let other = b_fields
                    .iter()
                    .find(|candidate| candidate.name == field.name)?;
                if other.optional != field.optional
                    || other.alias != field.alias
                    || other.default != field.default
                {
                    return None;
                }
                match unify(field.ty.clone(), other.ty.clone(), ctx) {
                    Ok(joined) => {
                        let mut merged = field.clone();
                        merged.ty = joined;
                        fields.push(merged);
                    }
                    Err(_) => {
                        return Some(Err(check_diag::check_cannot_unify(ctx, left, right)));
                    }
                }
            }
            Some(Ok(TypeTag::Record(fields.into(), *a_open)))
        }
        _ => None,
    }
}

fn classify_guard(guard: Option<&GuardExpr>) -> GuardClass {
    match guard {
        None => GuardClass::Unconditional,
        Some(expr) => {
            if !oxdock_parser::guard_satisfiable(expr) {
                // Unsatisfiable (e.g. `[os:macos]` + `[os:windows]` on one
                // step): never executes, excluded everywhere.
                GuardClass::Dead
            } else if oxdock_parser::guard_valid(expr) {
                GuardClass::Unconditional
            } else {
                GuardClass::Conditional
            }
        }
    }
}

/// Strip the `$` sigil the way execution does (`assign`/`set_var_value`
/// trim it before registry calls), so lookups match declarations
/// regardless of spelling.
fn clean_var(name: &str) -> String {
    strip_sigil(name).to_string()
}

/// Single owner for binding reads in static checking: every `Var`,
/// `KeyPath` base, and `Inspect` read gates here, so AST and RPN
/// agree by construction. `$` reads whichever family the name was
/// declared in; `prefix` carries the step attribution (`""` in RPN
/// contexts whose runtime errors carry no step number).
fn check_var_binding_access(
    env: &Env,
    key: &str,
    site: Option<&GuardExpr>,
    prefix: &str,
) -> DiagnosticResult<TypeTag> {
    if !env.is_declared(key) {
        return Err(check_diag::check_undefined_var(prefix, key));
    }
    env.read_guarded(key, site)
}

/// Single owner for static key-path traversal: every `KeyPath` and
/// `LoadKeyPath` (AST and RPN) walks here, so shape errors agree by
/// construction. `prefix` carries step attribution (`"at: "` in AST,
/// `""` in RPN); the empty-prefix RPN wording matches the historical
/// runtime errors. `Map`/`List`/`Any` and traversable unions defer to
/// `Any`, mirroring the evaluator's value-resolved misses.
fn traverse_static_keypath(
    mut current: TypeTag,
    keys: &[String],
    prefix: &str,
) -> DiagnosticResult<TypeTag> {
    for part in keys {
        match current {
            TypeTag::Record(fields, _) => {
                // Unpinned keys fail here even on open records: extras
                // pass the bind unchecked but are never readable
                // through the shape (no declaration, no read).
                let Some(field) = fields.iter().find(|field| field.name == *part) else {
                    return Err(check_diag::check_unknown_field(prefix, part, &fields));
                };
                current = field.ty.clone();
            }
            TypeTag::ListOf(element) => {
                if part.parse::<usize>().is_err() {
                    return Err(check_diag::check_invalid_array_index(prefix, part));
                }
                current = element.as_ref().clone();
            }
            TypeTag::MapOf(values) => {
                current = values.as_ref().clone();
            }
            TypeTag::Map | TypeTag::List | TypeTag::Any => {
                return Ok(TypeTag::Any);
            }
            TypeTag::Union(_, members) => {
                let traversable = |member: &TypeTag| {
                    matches!(
                        member,
                        TypeTag::Record(..)
                            | TypeTag::ListOf(_)
                            | TypeTag::MapOf(_)
                            | TypeTag::Map
                            | TypeTag::List
                            | TypeTag::Any
                    )
                };
                if members.iter().all(|member| !traversable(member)) {
                    return Err(check_diag::check_cannot_traverse(prefix, part));
                }
                return Ok(TypeTag::Any);
            }
            _ => {
                return Err(check_diag::check_cannot_traverse(prefix, part));
            }
        }
    }
    Ok(current)
}

/// Checked-call argument context (`{loc}{display}() argument
/// `$param``). Single owner for the shape, shared by the AST and RPN
/// checked-call paths.
fn call_arg_ctx(at: Option<&str>, display: &str, param: &str) -> String {
    format!("{}{display}() argument `${param}`", loc(at))
}

/// Step prefix, or empty for RPN contexts whose runtime errors carry
/// no step number.
fn loc(at: Option<&str>) -> String {
    at.map(|s| format!("{s}: ")).unwrap_or_default()
}

/// Resolved callee for one call: parameter shapes (absent when the
/// entry declares none), return type, and host closed-set metadata.
struct Callee {
    params: Option<Vec<(String, TypeTag, bool)>>,
    ret: StaticTy,
    host_params: Option<Vec<FuncParam>>,
}

/// One yielded value `RETURN`: its tag plus the definition site of
/// the yielding step. A struct (never a bare `(TypeTag, usize,
/// usize)` tuple) so the tag cannot transpose with the coordinates.
#[derive(Clone, Debug)]
struct YieldedTy {
    tag: TypeTag,
    site: super::type_binder::DefSite,
}

/// Outcome of walking one body: whether fallthrough is reachable,
/// whether a live `RETURN` exists on some path, and the collected
/// terminal types.
struct WalkOut {
    falls_through: bool,
    has_return: bool,
    bare_return: bool,
    types: Vec<YieldedTy>,
}

/// Union of env names declared by direct top-level leaves (never
/// descending into bodies): `FUNC` bodies are function-local,
/// branch/loop/block/`ISOLATED` interiors are scope-local at
/// runtime, so only linear top-level `ENV` / `INHERIT_ENV` names
/// seed the file's functions. Order-free by design: a function
/// may run after any top-level step, so the union over-approximates
/// visibility instead of tracking call sites. Consumes pre-folded
/// blocks: `Block` bodies are scope-local (pushed/popped like
/// execution), so their `ENV`s never seed; dead leaves never
/// execute, so they contribute nothing either.
fn file_env_union_lowered(lowered: &[super::closure::LoweredStep]) -> HashSet<String> {
    let mut union = HashSet::new();
    for node in lowered {
        match node {
            super::closure::LoweredStep::Block { .. } => {
                // Scope-local interior: runtime pushes a scope for
                // the block and pops it after, so declarations
                // inside never reach later functions.
                continue;
            }
            super::closure::LoweredStep::Leaf(step) => {
                if matches!(classify_guard(step.guard.as_ref()), GuardClass::Dead) {
                    continue;
                }
                match &step.kind {
                    StepKind::Env { key, .. } => {
                        union.insert(key.clone());
                    }
                    StepKind::InheritEnv { keys } | StepKind::IsolatedInheritEnv { keys } => {
                        union.extend(keys.iter().cloned());
                    }
                    _ => {}
                }
            }
        }
    }
    union
}

fn file_env_union(steps: &[Step]) -> HashSet<String> {
    // Single-file / runtime seam: fold once here so the core below
    // only ever walks lowered blocks.
    let lowered = super::closure::lower_blocks(steps);
    file_env_union_lowered(&lowered)
}

/// Outbound imports of one unit's top-level steps: each visible
/// `AS` alias mapped to its defining file keys. Block-nested imports
/// never land here: `StepKind` bodies scope lexically and bare guard
/// blocks scope through folded `Block` levels, so both
/// resolve from the walk's lexical frames instead — a read past the
/// block fails closed instead of seeing a binding whose step may
/// never execute. `FUNC` bodies never land here either (their
/// overlays in `collect_body_scopes_lowered` start from this same table).
/// Consumes compiled `SitedDirective`s: file targets ride `defining`,
/// host fallback when `defining` is absent. Single owner for the
/// closure's per-unit import view; dead steps register nowhere. The
/// target map's key set is the alias set: no parallel `HashSet` is kept.
fn unit_imports_from_directives(
    directives: &[super::closure::SitedDirective],
    table: &oxdock_parser::ModuleTable,
    targets: &mut super::native::AliasTargets,
    cutoff: Option<usize>,
) {
    // Single consumer of the compiled graph: live unit-top sites seed
    // the table with their compiled defining keys, never re-resolving
    // paths or re-lowering blocks. Truncation callers pass the
    // earliest-call flat index so only imports before the call seed
    // the overlay; full tables pass `None`.
    for sited in directives {
        if !sited.is_unit_top {
            continue;
        }
        if cutoff.is_some_and(|at| sited.step_idx >= at) {
            continue;
        }
        match &sited.directive {
            super::closure::ImportDirective::HostModule { host, .. } => {
                // Opaque (unknown-host) markers are no-ops, never file loads.
                if !table.modules.contains_key(host) {
                    continue;
                }
                let unit = targets.entry(host.clone()).or_default();
                unit.push(super::native::AliasTarget {
                    file: None,
                    host: Some(host.clone()),
                    guard: sited.guard.clone(),
                    allowed: None,
                });
            }
            super::closure::ImportDirective::FileFull { path, alias, .. } => {
                let file = sited.defining.clone();
                let host = if file.is_none() {
                    Some(path.clone())
                } else {
                    None
                };
                let unit = targets.entry(alias.clone()).or_default();
                unit.push(super::native::AliasTarget {
                    file,
                    host,
                    guard: sited.guard.clone(),
                    allowed: None,
                });
            }
            super::closure::ImportDirective::FileHarvest {
                path, alias, types, ..
            } => {
                // Bare harvests (no alias) seed the harvest map, never the
                // alias table.
                let Some(alias) = alias else { continue };
                let file = sited.defining.clone();
                let host = if file.is_none() {
                    Some(path.clone())
                } else {
                    None
                };
                let allowed = if host.is_some() && !types.is_empty() {
                    Some(types.clone())
                } else {
                    None
                };
                let unit = targets.entry(alias.clone()).or_default();
                unit.push(super::native::AliasTarget {
                    file,
                    host,
                    guard: sited.guard.clone(),
                    allowed,
                });
            }
            super::closure::ImportDirective::HostTypes {
                host, alias, types, ..
            } => {
                let Some(alias) = alias else { continue };
                let allowed = if types.is_empty() {
                    None
                } else {
                    Some(types.clone())
                };
                let unit = targets.entry(alias.clone()).or_default();
                unit.push(super::native::AliasTarget {
                    file: None,
                    host: Some(host.clone()),
                    guard: sited.guard.clone(),
                    allowed,
                });
            }
        }
    }
}

/// Bare/`SCRIPT::` call names mentioned in one step's subtree:
/// statement calls, expression calls (including compiled-math calls
/// and `{{ }}` string templates), and template call heads. `FUNC`
/// bodies contribute only when `enter_funcdefs` (edge collection is
/// conservatively inclusive; the top-level scan excludes definitions,
/// whose bodies run at call time, not at their step). Single owner
/// for the entry call graph behind earliest-call seeding: a new call
/// position arrives here, not in a second walker.
pub(crate) fn step_call_names(kind: &StepKind, enter_funcdefs: bool, out: &mut Vec<String>) {
    if !enter_funcdefs && matches!(kind, StepKind::FuncDef { .. }) {
        return;
    }
    // Immediate expressions only, recursed manually below: nested
    // bodies arrive through the explicit `walk_child_kinds` recursion
    // and `Block` delegation, so the `FuncDef` exclusion holds at
    // every level (unlike `walk_step_exprs`, which descends into
    // nested definitions unconditionally and would leak uncalled
    // block-local callees into the top-level graph).
    kind.walk_exprs(&mut |expr| expr_call_names(expr, enter_funcdefs, out));
    // Immediate raw strings only (`walk_raw_strings` never descends),
    // so `If` / `For` / `While` / `WithIo` / `Isolated` bodies arrive
    // through the recursion below instead of being missed.
    kind.walk_raw_strings(&mut |text| template_call_names(text, out));
    kind.walk_child_kinds(&mut |sub| step_call_names(sub, enter_funcdefs, out));
}

/// Call names in one immediate expression. `Block` steps recurse
/// through [`step_call_names`] (not `Expr::walk`, which descends into
/// nested `FuncDef` bodies unconditionally), so excluded definitions
/// stay excluded inside inline blocks too. Mirrors `Expr::walk` arm
/// for arm; a new expression variant fails compilation here.
fn expr_call_names(expr: &Expr, enter_funcdefs: bool, out: &mut Vec<String>) {
    match expr {
        Expr::Call { name, args } => {
            push_entry_call_name(name, out);
            for arg in args {
                expr_call_names(arg, enter_funcdefs, out);
            }
        }
        Expr::CompiledMath(ops) => {
            for op in ops {
                match op {
                    MathOp::Call { name, .. } => push_entry_call_name(name, out),
                    MathOp::PushConst(value) => {
                        if let Some(text) = value.as_str() {
                            template_call_names(text, out);
                        }
                    }
                    _ => {}
                }
            }
        }
        Expr::Literal(value) => {
            if let Some(text) = value.as_str() {
                template_call_names(text, out);
            }
        }
        Expr::Block(steps) => {
            for step in steps {
                step_call_names(&step.kind, enter_funcdefs, out);
            }
        }
        Expr::List(items) => {
            for item in items {
                expr_call_names(item, enter_funcdefs, out);
            }
        }
        Expr::Map(entries) => {
            for (_, value) in entries {
                expr_call_names(value, enter_funcdefs, out);
            }
        }
        Expr::Compare { left, right, .. }
        | Expr::Arithmetic { left, right, .. }
        | Expr::Logical { left, right, .. } => {
            expr_call_names(left, enter_funcdefs, out);
            expr_call_names(right, enter_funcdefs, out);
        }
        Expr::Not(inner) => expr_call_names(inner, enter_funcdefs, out),
        Expr::Var { .. }
        | Expr::ConstRef { .. }
        | Expr::Env(_)
        | Expr::KeyPath { .. }
        | Expr::Inspect { .. }
        | Expr::FreshPipe
        | Expr::UnsignedIntBoundary(_) => {}
    }
}

/// One call spelling snapped to entry-namespace names: bare heads and
/// `SCRIPT::` heads; file aliases and hosts belong to other units.
pub(crate) fn push_entry_call_name(name: &str, out: &mut Vec<String>) {
    if let Some((module, base)) = split_qualified(name) {
        if module == oxdock_parser::SCRIPT_MODULE_NAME {
            out.push(base.to_string());
        }
    } else {
        out.push(name.to_string());
    }
}

/// Bare/`SCRIPT::` template call heads in one text.
fn template_call_names(text: &str, out: &mut Vec<String>) {
    for segment in TemplateSegments::new(text) {
        if let TemplateSegment::Placeholder { key, .. } = segment
            && let PlaceholderKey::Call(call) = classify_placeholder_key(key)
        {
            match call.module {
                None => out.push(call.name.to_string()),
                Some(module) if module == oxdock_parser::SCRIPT_MODULE_NAME => {
                    out.push(call.name.to_string());
                }
                _ => {}
            }
        }
    }
}

/// Per-entry-function top-level `LET` view: bindings declared before
/// the function's earliest reachable call site. Entry scripts run top
/// level sequentially (unlike module files, whose whole body executes
/// before any call can land), so a call before a `LET` executes reads
/// uninitialized memory at runtime; the static gate must fail it
/// instead of seeding the full union. Uncalled functions keep the
/// full union: dead code observes nothing, so it stays lenient like
/// the single-file probes.
struct EntryLetScopesInput<'a, P: ProcessManager> {
    all_funcs: &'a HashMap<String, FuncInfo>,
    lets: ModuleLetsInput<'a, P>,
}

fn entry_let_scopes<P: ProcessManager>(
    input: EntryLetScopesInput<'_, P>,
) -> DiagnosticResult<HashMap<FuncSite, Vec<GuardedLet>>> {
    let EntryLetScopesInput { all_funcs, lets } = input;
    // Earliest reachable call per entry function shares the single
    // fixpoint owner with harvest scoping and alias truncation
    // (`unit_earliest_calls` over the same folded blocks), so
    // dead-guarded calls pin neither view and the indices stay
    // aligned with the lets below by construction.
    let earliest = unit_earliest_calls(lets.lowered, all_funcs, super::import::ENTRY_UNIT);
    let indexed = module_lets_indexed_for_unit_with_input(lets)?;
    // Seed each reachable function with the bindings declared before
    // its earliest call; the `LET $v = F()` step's own `$v` is
    // excluded (it binds after the call returns), matching execution.
    let mut out = HashMap::new();
    for (key, &at) in &earliest {
        if at == usize::MAX {
            continue;
        }
        let scoped: Vec<GuardedLet> = indexed
            .iter()
            .filter(|(_, idx)| *idx < at)
            .map(|(binding, _)| binding.clone())
            .collect();
        out.insert(key.clone(), scoped);
    }
    Ok(out)
}
/// Earliest top-level call position per function defined in
/// `unit`: direct top-level mentions plus caller-to-callee
/// propagation to a least fixpoint. Entry scripts run top level
/// sequentially and each file's init runs lexically, so a call
/// before an import reads uninitialized state at runtime; the
/// static gate truncates what the body observes to the call
/// position. Uncalled functions keep `usize::MAX` (callers fall
/// back to the full union): dead code stays lenient like the
/// single-file probes. Single owner for the call graph; harvest
/// and alias gating share it so neither can drift.
/// Direct top-level call mentions of one unit's steps: (name, step
/// idx) in textual order. Definitions never count as call sites;
/// dead leaves never execute. Both still occupy their flat positions,
/// and pruned dead blocks advance past their bodies via the shared
/// `lowered_leaf_count` owner, so the indices stay aligned with the
/// `step_idx` values the import lowerer records for the same unit
/// (compared directly in `unit_harvest_scopes`).
fn collect_unit_top_calls(
    lowered: &[super::closure::LoweredStep],
    idx: &mut usize,
    out: &mut HashMap<String, usize>,
) {
    for node in lowered {
        match node {
            super::closure::LoweredStep::Block { body, guard, .. } => {
                if guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    // Dead blocks never execute, but their leaves still
                    // occupy flat `steps` positions: advance past them so
                    // later call indices stay aligned with import order.
                    // `lower_blocks` never emits guarded blocks today, so
                    // this fires only for synthetic trees.
                    *idx += super::closure::lowered_leaf_count(body);
                    continue;
                }
                collect_unit_top_calls(body, idx, out);
            }
            super::closure::LoweredStep::Leaf(step) => {
                let pos = *idx;
                *idx += 1;
                if matches!(step.kind, StepKind::FuncDef { .. }) {
                    continue;
                }
                if matches!(classify_guard(step.guard.as_ref()), GuardClass::Dead) {
                    continue;
                }
                let mut names = Vec::new();
                step_call_names(&step.kind, false, &mut names);
                for name in names {
                    out.entry(name)
                        .and_modify(|at| *at = (*at).min(pos))
                        .or_insert(pos);
                }
            }
        }
    }
}

fn unit_earliest_calls(
    lowered: &[super::closure::LoweredStep],
    all_funcs: &HashMap<String, FuncInfo>,
    unit: &str,
) -> HashMap<FuncSite, usize> {
    // Single enumeration owner: the caller passes pre-folded blocks,
    // then `step_call_names` runs per live leaf (definitions
    // excluded, dead guards skipped, flat positions preserved
    // across pruned sites exactly like the import lowerer).
    // Dead-guarded steps never execute, so their calls must not pin
    // `earliest` before a later import.
    let mut top_direct: HashMap<String, usize> = HashMap::new();
    let mut idx = 0usize;
    collect_unit_top_calls(lowered, &mut idx, &mut top_direct);
    let mut funcs: Vec<FuncSite> = Vec::new();
    let mut callees: HashMap<FuncSite, Vec<String>> = HashMap::new();
    for info in all_funcs.values() {
        if super::import::unit_key(info.module.as_deref()) != unit {
            continue;
        }
        let key = FuncSite::new(info.name.clone(), info.site);
        if callees.contains_key(&key) {
            continue;
        }
        let mut names = Vec::new();
        for step in &info.body {
            step_call_names(&step.kind, true, &mut names);
        }
        funcs.push(key.clone());
        callees.insert(key, names);
    }
    let mut earliest: HashMap<FuncSite, usize> = HashMap::new();
    for key in &funcs {
        earliest.insert(
            key.clone(),
            top_direct.get(&key.name).copied().unwrap_or(usize::MAX),
        );
    }
    for _ in 0..funcs.len() {
        let mut changed = false;
        for caller in &funcs {
            let at = earliest[caller];
            if at == usize::MAX {
                continue;
            }
            for callee_name in callees[caller].clone() {
                for callee in funcs.iter().filter(|key| key.name == callee_name) {
                    if earliest[callee] > at {
                        earliest.insert(callee.clone(), at);
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    earliest
}

/// Ordered top-level bare-harvest imports of one unit's compiled
/// directives: (name, step idx) in walk order. Block-local harvests
/// never land here: only depth-zero top-level harvests seed
/// functions, so a block-defined `FUNC` can never observe an
/// enclosing `IF` block harvest that its runtime call floor would
/// hide. Reads the compiled `SitedDirective`s directly (live-only,
/// walk-ordered like `lower_imports`), so the file-vs-host decision
/// never re-runs through a table or probe.
fn unit_ordered_harvests(directives: &[super::closure::SitedDirective]) -> Vec<(String, usize)> {
    let mut ordered: Vec<(String, usize)> = Vec::new();
    for sited in directives {
        if !sited.is_unit_top {
            continue;
        }
        // Single projection owner: file and host bare sites feed the
        // same name order, so positions stay probe-independent.
        let Some(site) = sited.directive.bare_type_harvest() else {
            continue;
        };
        for t in site.types() {
            if !ordered.iter().any(|(n, _)| n == t) {
                ordered.push((t.clone(), sited.step_idx));
            }
        }
    }
    ordered
}

/// Per-function top-level harvest view for one unit: unit-top
/// harvest origins executed before the function's earliest reachable
/// call site, keyed by [`FuncSite`]. Missing entries
/// (uncalled, single-file probes) fall back to the full union:
/// dead code stays lenient like the single-file probes.
fn unit_harvest_scopes(
    directives: &[super::closure::SitedDirective],
    lowered: &[super::closure::LoweredStep],
    all_funcs: &HashMap<String, FuncInfo>,
    top_harvests: &HashMap<String, HashMap<String, super::state::TypeHarvestOrigin>>,
    unit: &str,
) -> HashMap<FuncSite, HashMap<String, super::state::TypeHarvestOrigin>> {
    let ordered = unit_ordered_harvests(directives);
    if ordered.is_empty() {
        return HashMap::new();
    }
    let earliest = unit_earliest_calls(lowered, all_funcs, unit);
    let unit_top: HashMap<String, super::state::TypeHarvestOrigin> =
        top_harvests.get(unit).cloned().unwrap_or_default();
    let mut out = HashMap::new();
    for (key, at) in &earliest {
        if *at == usize::MAX {
            continue;
        }
        let mut scoped: HashMap<String, super::state::TypeHarvestOrigin> = HashMap::new();
        for (name, _) in ordered.iter().filter(|(_, hidx)| *hidx < *at) {
            if let Some(origin) = unit_top.get(name) {
                scoped.insert(name.clone(), origin.clone());
            }
        }
        out.insert(key.clone(), scoped);
    }
    out
}

/// Per-entry-function top-level harvest view: the entry-unit case
/// of [`unit_harvest_scopes`]. Single owner for the entry path so
/// the closure build and the checkers cannot drift.
fn entry_harvest_scopes(
    directives: &[super::closure::SitedDirective],
    lowered: &[super::closure::LoweredStep],
    all_funcs: &HashMap<String, FuncInfo>,
    top_harvests: &HashMap<String, HashMap<String, super::state::TypeHarvestOrigin>>,
) -> HashMap<FuncSite, HashMap<String, super::state::TypeHarvestOrigin>> {
    unit_harvest_scopes(
        directives,
        lowered,
        all_funcs,
        top_harvests,
        super::import::ENTRY_UNIT,
    )
}

/// The walk appends the body's own imports to its lexical frame when
/// the body is checked (block-nested imports land in deeper frames),
/// so function-local imports resolve inside their function without
/// leaking into sibling functions or the top level. Nested function
/// definitions get their own overlays isolated to the unit top-level
/// (never the lexically enclosing function's locals), matching the
/// runtime call frames where each invocation pushes a fresh frame.
/// Keyed by [`UnitFuncSite`] so same-named block-local functions in
/// distinct blocks never overwrite each other's overlays. Single owner
/// for function-local alias visibility; `check_function_body_probed`
/// swaps it in while checking that body.
type BodyScopes = HashMap<UnitFuncSite, super::native::AliasTargets>;

/// Collect one overlay per `FUNC` definition over pre-folded blocks:
/// block recursion plus per-leaf definition collection. `FUNC` bodies
/// and structured arms lower through the shared
/// [`super::closure::lowered_children`] owner, so marker folding never
/// drifts between levels. Dead leaves and dead blocks contribute nothing.
fn collect_body_scopes_lowered(
    lowered: &[super::closure::LoweredStep],
    module_key: &str,
    unit_top: &super::native::AliasTargets,
    out: &mut BodyScopes,
) {
    for node in lowered {
        match node {
            super::closure::LoweredStep::Block { body, guard, .. } => {
                if guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    continue;
                }
                collect_body_scopes_lowered(body, module_key, unit_top, out);
            }
            super::closure::LoweredStep::Leaf(step) => {
                if matches!(classify_guard(step.guard.as_ref()), GuardClass::Dead) {
                    continue;
                }
                if let StepKind::FuncDef { name, .. } = &step.kind {
                    out.insert(
                        UnitFuncSite::new(
                            module_key.to_string(),
                            name.clone(),
                            def_site_from_step(step),
                        ),
                        unit_top.clone(),
                    );
                }
                // Nested definitions isolate to the unit top-level too:
                // at runtime the nested body runs under its own fresh
                // frame, never the enclosing function's frame.
                for nested_lowered in super::closure::lowered_children(&step.kind) {
                    collect_body_scopes_lowered(&nested_lowered, module_key, unit_top, out);
                }
            }
        }
    }
}

/// Patch per-function alias overlays by earliest reachable call:
/// a call before an import reads uninitialized state at runtime,
/// so the body must observe only imports executed before the call.
/// Runs per unit over the unit's own top-level order (entry order
/// for the entry, init order for each file). Uncalled functions
/// keep the full union (lenient dead code). Nested and
/// block-local defs inherit their outermost caller's earliest
/// truncation (their runtime frame isolates to the unit top
/// level, never the enclosing function locals), so called nested
/// bodies observe the same pre-call imports as their caller.
/// Truncation filters the compiled directives by `step_idx`, so the
/// gated view cannot drift from the full table's rule.
fn patch_body_scopes_earliest_calls(
    blocks: &HashMap<super::closure::UnitId, Vec<super::closure::LoweredStep>>,
    files: &[super::import::ClosureFile],
    directives: &HashMap<super::closure::UnitId, Vec<super::closure::SitedDirective>>,
    all_funcs: &HashMap<String, FuncInfo>,
    table: &oxdock_parser::ModuleTable,
    body_scopes: &mut BodyScopes,
) {
    // All defined identities for one unit (top-level plus nested /
    // block-local), deduplicated. Nested defs isolate to the unit
    // top level at runtime, so their call-site truncation is the
    // same top-level prefix up to the earliest reachable call that
    // `unit_earliest_calls` propagated through caller edges. Single
    // owner for the identity set: top-level and nested share one
    // loop, so truncation cannot drift between them.
    fn all_identities(all_funcs: &HashMap<String, FuncInfo>, unit: &str) -> Vec<FuncSite> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for info in all_funcs.values() {
            if super::import::unit_key(info.module.as_deref()) != unit {
                continue;
            }
            let key = FuncSite::new(info.name.clone(), info.site);
            if seen.insert(key.clone()) {
                out.push(key);
            }
        }
        out
    }
    let entry_earliest = unit_earliest_calls(
        blocks
            .get(&super::closure::UnitId::ENTRY)
            .map_or(&[][..], Vec::as_slice),
        all_funcs,
        super::import::ENTRY_UNIT,
    );
    let entry_directives = directives
        .get(&super::closure::UnitId::ENTRY)
        .map_or(&[][..], Vec::as_slice);
    for (idx, file) in files.iter().enumerate() {
        let unit = super::closure::UnitId((idx as u32).saturating_add(1));
        let unit_directives = directives.get(&unit).map_or(&[][..], Vec::as_slice);
        let earliest = unit_earliest_calls(
            blocks.get(&unit).map_or(&[][..], Vec::as_slice),
            all_funcs,
            &file.key,
        );
        // Nested / block-local defs inherit the caller's earliest
        // truncation (same top-level prefix). Uncalled stay full
        // (lenient).
        for key in all_identities(all_funcs, &file.key) {
            if earliest.get(&key).copied().unwrap_or(usize::MAX) == usize::MAX {
                continue;
            }
            let at = earliest[&key];
            let mut truncated: super::native::AliasTargets = HashMap::new();
            unit_imports_from_directives(unit_directives, table, &mut truncated, Some(at));
            body_scopes.insert(key.in_unit(file.key.clone()), truncated);
        }
    }
    // Entry nested defs inherit the same way.
    for key in all_identities(all_funcs, super::import::ENTRY_UNIT) {
        if entry_earliest.get(&key).copied().unwrap_or(usize::MAX) == usize::MAX {
            continue;
        }
        // Top-level already patched above; re-inserting is idempotent.
        let at = entry_earliest[&key];
        let mut truncated: super::native::AliasTargets = HashMap::new();
        unit_imports_from_directives(entry_directives, table, &mut truncated, Some(at));
        body_scopes.insert(
            key.in_unit(super::import::ENTRY_UNIT.to_string()),
            truncated,
        );
    }
}
/// Merge one collected map into `all_funcs`, failing loud on same-name
/// different-owner collisions instead of last-wins overwrite. Only
/// global-namespace keys (bare, `SCRIPT::`) can collide now: aliased
/// file functions register under canonical defining-file keys, so
/// independent units reuse local aliases freely and the same file
/// re-imported under any alias merges identically. Same file
/// re-imported under the same alias re-registers identically and stays
/// silent; two global names claiming one key is a programmer error.
fn extend_funcs_checked(
    all_funcs: &mut HashMap<String, FuncInfo>,
    incoming: HashMap<String, FuncInfo>,
    display: &str,
) -> DiagnosticResult<()> {
    for (key, info) in incoming {
        if let Some(existing) = all_funcs.get(&key)
            && existing.module != info.module
        {
            return Err(check_diag::check_duplicate_func(&key, display));
        }
        all_funcs.insert(key, info);
    }
    Ok(())
}

/// Whether two guards admit exactly the same paths (mutual
/// implication), for deduping shadowing entries by guard.
fn guard_equivalent(left: &GuardExpr, right: &GuardExpr) -> bool {
    guard_implied_by(Some(left), right) && guard_implied_by(Some(right), left)
}

/// Whether `site` implies `guard` (every path satisfying the
/// site satisfies the guard), by satisfiability of their split.
fn guard_implied_by(site: Option<&GuardExpr>, guard: &GuardExpr) -> bool {
    let mut atoms = vec![GuardExpr::Not(Box::new(guard.clone()))];
    if let Some(site_expr) = site {
        atoms.push(site_expr.clone());
    }
    !oxdock_parser::guard_satisfiable(&GuardExpr::All(atoms))
}

/// Select the entries a read at `site` unifies over: entries whose
/// guard the site implies (narrowing shadows) win; otherwise the
/// last bare entry wins (live-env narrowing shadows); otherwise
/// every live entry unifies (platform siblings at an unguarded
/// site).
fn live_pool<'b>(live: &[&'b Binding], site: Option<&GuardExpr>) -> Vec<&'b Binding> {
    let specific: Vec<&Binding> = live
        .iter()
        .filter(|entry| {
            entry
                .guard
                .as_ref()
                .is_some_and(|guard| guard_implied_by(site, guard))
        })
        .copied()
        .collect();
    if !specific.is_empty() {
        // Every specific entry applies unconditionally at `site`,
        // and shadows append after their declarations: a later
        // entry whose guard implies an earlier entry's guard
        // shadows it (sub-guard narrowing included, where the
        // shadow's stricter guard implies the declaration's
        // broader one). Unifying a shadow with its own
        // unnarrowed declaration would widen the narrowing away.
        let mut pool: Vec<&Binding> = Vec::new();
        for entry in specific.iter().rev() {
            let shadowed = pool.iter().any(|kept| {
                matches!(
                    (&kept.guard, &entry.guard),
                    (Some(kept_guard), Some(guard))
                        if guard_implied_by(Some(kept_guard), guard)
                )
            });
            if !shadowed {
                pool.push(entry);
            }
        }
        pool.reverse();
        return pool;
    }
    if let Some(last_bare) = live.iter().rposition(|entry| entry.guard.is_none()) {
        return vec![live[last_bare]];
    }
    // Unguarded fallback: latest entry per distinct guard, so a
    // platform sibling contributes only its latest shadow, never
    // both the declaration and its own narrowed shadow.
    let mut seen: Vec<&GuardExpr> = Vec::new();
    let mut pool: Vec<&Binding> = Vec::new();
    for entry in live.iter().rev() {
        if let Some(guard) = &entry.guard {
            if seen
                .iter()
                .any(|seen_guard| guard_equivalent(seen_guard, guard))
            {
                continue;
            }
            seen.push(guard);
        }
        pool.push(entry);
    }
    pool.reverse();
    pool
}

/// How a null narrowing lands in an environment: `Scoped`
/// replaces the entries live at the site (branch forks, discarded
/// after the arm); `Live` appends a shadow entry and keeps every
/// sibling (the live env after an early-exit guard, where other
/// platforms still read the unnarrowed binding).
#[derive(Clone, Copy, PartialEq, Eq)]
enum NarrowMode {
    Scoped,
    Live,
}

impl Env {
    fn one_frame(bindings: Vec<(String, TypeTag, bool)>) -> Self {
        let mut top = HashMap::new();
        for (name, tag, _) in bindings {
            top.insert(
                name,
                vec![Binding {
                    declared_tag: tag.clone(),
                    tag,
                    guard: None,
                    is_const: false,
                }],
            );
        }
        Self {
            frames: vec![top],
            module: None,
            env_frames: vec![HashSet::new()],
            func_frames: vec![HashMap::new()],
            import_frames: vec![HashMap::new()],
            harvest_frames: vec![HashMap::new()],
        }
    }

    /// Push one lexical frame across every stack (bindings, env
    /// names, nested functions, block imports, bare harvests):
    /// single owner mirroring runtime `push_scope`, so none of them
    /// can ever desync.
    fn push_frame(&mut self) {
        self.frames.push(HashMap::new());
        self.env_frames.push(HashSet::new());
        self.func_frames.push(HashMap::new());
        self.import_frames.push(HashMap::new());
        self.harvest_frames.push(HashMap::new());
    }

    /// Fork for a scoped body: clone the stack and push a fresh frame,
    /// mirroring `push_scope`. Discarding the fork is exact — arm and
    /// loop declarations never leak at runtime.
    fn fork(&self) -> Self {
        let mut fork = self.clone();
        fork.push_frame();
        fork
    }

    /// Declare an environment name in the top frame. Re-declaration is
    /// always allowed: `ENV` overwrites and `INHERIT_ENV` refreshes at
    /// runtime, so there is no shadowing error to mirror.
    fn declare_env(&mut self, name: String) {
        if let Some(frame) = self.env_frames.last_mut() {
            frame.insert(name);
        }
    }

    /// Append one executed `IMPORT` to the innermost lexical frame:
    /// block imports resolve for the rest of their block (the frame
    /// discards on exit), top-level imports for the rest of the unit.
    /// Same alias from several files overlaps (ambiguous) unless the
    /// guards are disjoint, exactly like the unit-top table.
    fn append_import_target(
        &mut self,
        alias: String,
        defining: Option<String>,
        host: Option<String>,
        guard: Option<GuardExpr>,
        allowed: Option<Vec<String>>,
    ) {
        if let Some(frame) = self.import_frames.last_mut() {
            frame
                .entry(alias)
                .or_default()
                .push(super::native::AliasTarget {
                    file: defining,
                    host,
                    guard,
                    allowed,
                });
        }
    }

    /// Append one executed bare `TYPE` harvest to the innermost
    /// lexical frame with its defining-namespace shape (`None` for
    /// builtins and single-file unknowns, which fall back to the
    /// frozen table and builtin branches). Single owner for
    /// walk-order harvest visibility, mirroring `append_import_target`
    /// for qualified imports. Same-frame distinct shapes fail closed
    /// (like the runtime scope-frame collision); same-shape or
    /// shape-unknown stays idempotent; disjoint sibling frames reuse
    /// one bare name freely with per-scope shapes.
    fn append_harvest(
        &mut self,
        name: String,
        tag: Option<TypeTag>,
        new_source: &str,
    ) -> DiagnosticResult<()> {
        if let Some(frame) = self.harvest_frames.last_mut() {
            if let Some(existing) = frame.get(&name) {
                match (existing, &tag) {
                    (Some(prev), Some(next)) if !super::typing::tags_equal(prev, next) => {
                        return Err(super::diagnostics::typing_harvest_collision(
                            &name,
                            "previous import in same block",
                            new_source,
                        ));
                    }
                    _ => return Ok(()),
                }
            }
            frame.insert(name, tag);
        }
        Ok(())
    }

    /// Bare-harvest names visible in this scope: every live frame
    /// outer-to-inner. The top-level walk starts empty and
    /// accumulates in execution order, so a use before its `IMPORT`
    /// finds nothing here and fails closed; function bodies seed the
    /// base frame with the unit's full set (call-time leniency).
    fn visible_harvests(&self) -> HashSet<String> {
        let mut out = HashSet::new();
        for frame in &self.harvest_frames {
            out.extend(frame.keys().cloned());
        }
        out
    }

    /// Per-scope harvest shapes visible here: outer-to-inner with
    /// innermost winning, mirroring the runtime newest-first
    /// first-wins merge. Entries without shapes (builtins, unknowns)
    /// contribute gating only and no shape here. Disjoint sibling
    /// scopes never coexist (forks discard), so one bare name carries
    /// each branch's own shape exactly like
    /// `visible_harvest_entries_for_unit`.
    fn visible_harvest_shapes(&self) -> HashMap<String, TypeTag> {
        let mut out = HashMap::new();
        for frame in &self.harvest_frames {
            for (name, tag) in frame {
                if let Some(tag) = tag {
                    out.insert(name.clone(), tag.clone());
                }
            }
        }
        out
    }

    /// Seed the base frame from the unit's top-level harvested set:
    /// function bodies resolve harvests call-time leniently, but one
    /// function's local harvest never leaks into a sibling body.
    /// Single owner for the leniency with `visible_harvests` (which
    /// the top-level walk leaves empty and accumulates itself).
    /// Shapes ride alongside names so `LIST<T>` and siblings resolve
    /// per scope instead of always reading the frozen first shape.
    /// `None` shapes (builtins) seed gating only.
    fn seed_full_harvests(&mut self, shapes: &HashMap<String, Option<TypeTag>>) {
        if let Some(frame) = self.harvest_frames.first_mut() {
            for (name, tag) in shapes {
                frame.entry(name.clone()).or_insert_with(|| tag.clone());
            }
        }
    }

    /// Block imports outer-to-inner, merged in walk order. The checker
    /// layers these over its unit-top table, so reads see every live
    /// scope exactly once.
    fn visible_imports(&self) -> super::native::AliasTargets {
        let mut out = super::native::AliasTargets::new();
        for frame in &self.import_frames {
            for (alias, targets) in frame {
                out.entry(alias.clone())
                    .or_default()
                    .extend(targets.iter().cloned());
            }
        }
        out
    }

    /// Whether `name` was declared in any live frame.
    fn is_env_declared(&self, name: &str) -> bool {
        self.env_frames.iter().any(|frame| frame.contains(name))
    }

    /// Read a binding under a read-site guard: first frame outward
    /// holding the name wins (shadowing); only entries overlapping
    /// the site are live on that path, and they unify. No overlap
    /// means the name is never bound where the read executes — the
    /// same undeclared error runtime would produce there.
    fn read_guarded(&self, key: &str, site: Option<&GuardExpr>) -> DiagnosticResult<TypeTag> {
        Ok(self.read_entry_guarded(key, site)?.0)
    }

    /// Same as `read_guarded`, plus the precise liveness guard for
    /// re-seeding (REMOTE headers): the union of surviving entry
    /// guards conjoined with the site. A value crossing scopes is
    /// live exactly where both hold.
    fn read_entry_guarded(
        &self,
        key: &str,
        site: Option<&GuardExpr>,
    ) -> DiagnosticResult<(TypeTag, Option<GuardExpr>)> {
        let (tag, _declared, guard) = self.read_entry_core(key, site)?;
        Ok((tag, guard))
    }

    /// The declared (never narrowed) tag for assignment checks:
    /// narrowing steers reads, writes keep the `LET` type.
    fn read_declared_guarded(
        &self,
        key: &str,
        site: Option<&GuardExpr>,
    ) -> DiagnosticResult<TypeTag> {
        Ok(self.read_entry_core(key, site)?.1)
    }

    fn read_entry_core(
        &self,
        key: &str,
        site: Option<&GuardExpr>,
    ) -> DiagnosticResult<(TypeTag, TypeTag, Option<GuardExpr>)> {
        for frame in self.frames.iter().rev() {
            if let Some(entries) = frame.get(key) {
                let live_all: Vec<&Binding> = entries
                    .iter()
                    .filter(|entry| oxdock_parser::guards_overlap(entry.guard.as_ref(), site))
                    .collect();
                if live_all.is_empty() {
                    return Err(check_diag::check_undefined_var("", key));
                }
                let live = live_pool(&live_all, site);
                // Coverage: an unguarded live entry fires everywhere,
                // otherwise the site must imply the disjunction of
                // live binding guards. That is, site AND NOT(each
                // live guard) must be unsatisfiable — else some
                // reachable path reads unbound.
                let any_bare = live.iter().any(|entry| entry.guard.is_none());
                if !any_bare {
                    let mut atoms: Vec<GuardExpr> = Vec::new();
                    if let Some(site_expr) = site {
                        atoms.push(site_expr.clone());
                    }
                    for entry in &live {
                        if let Some(guard) = entry.guard.as_ref() {
                            atoms.push(GuardExpr::Not(Box::new(guard.clone())));
                        }
                    }
                    if oxdock_parser::guard_satisfiable(&GuardExpr::All(atoms)) {
                        return Err(check_diag::check_var_not_guaranteed(key));
                    }
                }
                let mut unified: Option<TypeTag> = None;
                let mut declared: Option<TypeTag> = None;
                let mut union: Option<GuardExpr> = None;
                for entry in &live {
                    unified = Some(match unified {
                        None => entry.tag.clone(),
                        Some(acc) => unify(
                            acc,
                            entry.tag.clone(),
                            &format!("{} across platform guards", sigil_var(key)),
                        )?,
                    });
                    declared = Some(match declared {
                        None => entry.declared_tag.clone(),
                        Some(acc) => unify(
                            acc,
                            entry.declared_tag.clone(),
                            &format!("{} across platform guards", sigil_var(key)),
                        )?,
                    });
                    union = match (union, entry.guard.clone()) {
                        (None, None) => None,
                        (Some(g), None) | (None, Some(g)) => Some(g),
                        (Some(g1), Some(g2)) => Some(GuardExpr::Or(vec![g1, g2])),
                    };
                }
                let guard = match (site.cloned(), union) {
                    (None, union) => union,
                    (Some(site), None) => Some(site),
                    (Some(site), Some(union)) => Some(GuardExpr::All(vec![site, union])),
                };
                return Ok((
                    unified.expect("live never empty"),
                    declared.expect("live never empty"),
                    guard,
                ));
            }
        }
        // Module-shared bindings sit beneath every lexical frame (#115):
        // a hit marks the body as state-dependent for the harvest gate.
        // Guards apply exactly like lexical frames: only overlapping
        // entries are live, and guarded-only sets enforce coverage.
        if let Some(scope) = &self.module
            && let Some(entries) = scope.lets.get(key)
        {
            let live_all: Vec<&Binding> = entries
                .iter()
                .filter(|entry| oxdock_parser::guards_overlap(entry.guard.as_ref(), site))
                .collect();
            if !live_all.is_empty() {
                let live = live_pool(&live_all, site);
                let any_bare = live.iter().any(|entry| entry.guard.is_none());
                if !any_bare {
                    let mut atoms: Vec<GuardExpr> = Vec::new();
                    if let Some(site_expr) = site {
                        atoms.push(site_expr.clone());
                    }
                    for entry in &live {
                        if let Some(guard) = entry.guard.as_ref() {
                            atoms.push(GuardExpr::Not(Box::new(guard.clone())));
                        }
                    }
                    if oxdock_parser::guard_satisfiable(&GuardExpr::All(atoms)) {
                        return Err(check_diag::check_var_not_guaranteed(key));
                    }
                }
                let mut unified: Option<TypeTag> = None;
                let mut declared: Option<TypeTag> = None;
                for entry in &live {
                    unified = Some(match unified {
                        None => entry.tag.clone(),
                        Some(acc) => unify(
                            acc,
                            entry.tag.clone(),
                            &format!("{} across platform guards", sigil_var(key)),
                        )?,
                    });
                    declared = Some(match declared {
                        None => entry.declared_tag.clone(),
                        Some(acc) => unify(
                            acc,
                            entry.declared_tag.clone(),
                            &format!("{} across platform guards", sigil_var(key)),
                        )?,
                    });
                }
                scope.touched.set(true);
                return Ok((
                    unified.expect("live never empty"),
                    declared.expect("live never empty"),
                    None,
                ));
            }
        }
        Err(check_diag::check_undefined_var("", key))
    }

    fn is_declared(&self, key: &str) -> bool {
        self.frames
            .iter()
            .rev()
            .any(|frame| frame.contains_key(key))
            || self
                .module
                .as_ref()
                .is_some_and(|scope| scope.lets.contains_key(key))
    }

    /// Whether `key` names a `CONST` binding visible here: the innermost
    /// frame holding the name decides (shadowing an outer `CONST`
    /// with an inner `LET` stays mutable); module-shared bindings
    /// consult their entries the same way. Only entries whose guard
    /// overlaps the active step's site count, mirroring
    /// [`declare_inner`](Self::declare_inner): a platform-conditional
    /// `LET` never reads as `CONST` through a disjoint `CONST` entry.
    /// Single owner for the static const gate behind `$var = <expr>`
    /// reassignment and `LIST_APPEND` rejection.
    fn is_const(&self, key: &str, site: Option<&GuardExpr>) -> bool {
        for frame in self.frames.iter().rev() {
            if let Some(entries) = frame.get(key) {
                return entries.iter().any(|entry| {
                    entry.is_const && oxdock_parser::guards_overlap(entry.guard.as_ref(), site)
                });
            }
        }
        if let Some(scope) = &self.module
            && let Some(entries) = scope.lets.get(key)
        {
            return entries.iter().any(|entry| {
                entry.is_const && oxdock_parser::guards_overlap(entry.guard.as_ref(), site)
            });
        }
        false
    }

    /// Declare in the top frame. A duplicate whose guard overlaps any
    /// live entry mirrors the runtime redeclaration error; a disjoint
    /// one (e.g. `[os:windows]` after `[os:macos]`) shadows across exclusive
    /// paths and is allowed. `LET` and `CONST` share one namespace, so
    /// redeclaring across families fails here exactly like the runtime
    /// same-scope check; the message names the blocking family instead
    /// of suggesting a mutation that would fail.
    fn declare(
        &mut self,
        key: String,
        tag: TypeTag,
        guard: Option<&GuardExpr>,
        idx: usize,
    ) -> DiagnosticResult<()> {
        self.declare_inner(key, tag, guard, idx, false)
    }

    /// `CONST` twin of [`declare`](Self::declare): same overlap rule,
    /// marks the new entry immutable.
    fn declare_const(
        &mut self,
        key: String,
        tag: TypeTag,
        guard: Option<&GuardExpr>,
        idx: usize,
    ) -> DiagnosticResult<()> {
        self.declare_inner(key, tag, guard, idx, true)
    }

    fn declare_inner(
        &mut self,
        key: String,
        tag: TypeTag,
        guard: Option<&GuardExpr>,
        idx: usize,
        is_const: bool,
    ) -> DiagnosticResult<()> {
        if let Some(frame) = self.frames.last()
            && let Some(entries) = frame.get(&key)
        {
            for entry in entries {
                if oxdock_parser::guards_overlap(entry.guard.as_ref(), guard) {
                    if entry.is_const || is_const {
                        return Err(check_diag::check_redeclare_const(idx + 1, &key));
                    }
                    return Err(check_diag::check_redeclare_let(idx + 1, &key));
                }
            }
        }
        if let Some(frame) = self.frames.last_mut() {
            frame.entry(key).or_default().push(Binding {
                declared_tag: tag.clone(),
                tag,
                guard: guard.cloned(),
                is_const,
            });
        }
        Ok(())
    }

    fn insert_top(&mut self, key: String, tag: TypeTag, guard: Option<&GuardExpr>) {
        if let Some(frame) = self.frames.last_mut() {
            frame.insert(
                key,
                vec![Binding {
                    declared_tag: tag.clone(),
                    tag,
                    guard: guard.cloned(),
                    is_const: false,
                }],
            );
        }
    }

    /// Shadow `key` in the top frame with its null-narrowed tag
    /// after a `$key == null` / `$key != null` branch or guard.
    /// No-op when the current tag carries no null shape to narrow.
    fn narrow_null_var(
        &mut self,
        key: &str,
        known_null: bool,
        site: Option<&GuardExpr>,
        mode: NarrowMode,
    ) {
        let Ok((tag, declared_tag, guard)) = self.read_entry_core(key, site) else {
            return;
        };
        let Some(narrowed) = narrow_tag_for_null(&tag, known_null) else {
            return;
        };
        if tags_equal(&narrowed, &tag) {
            return;
        }
        let is_const = self.is_const(key, site);
        if let Some(frame) = self.frames.last_mut() {
            let entries = frame.entry(key.to_string()).or_default();
            if mode == NarrowMode::Scoped {
                entries.retain(|entry| !oxdock_parser::guards_overlap(entry.guard.as_ref(), site));
            }
            entries.push(Binding {
                declared_tag,
                tag: narrowed,
                guard,
                is_const,
            });
        }
    }

    /// Field-level twin of [`Env::narrow_null_var`]: rebuilds the
    /// base binding's record with the named field narrowed, so
    /// `$r.val` reads cast after the branch. Homogeneous `MAP<..>`
    /// bindings never narrow here: one checked key says nothing
    /// about its siblings.
    fn narrow_null_keypath(
        &mut self,
        base: &str,
        field: &str,
        known_null: bool,
        site: Option<&GuardExpr>,
        mode: NarrowMode,
    ) {
        let Ok((tag, declared_tag, guard)) = self.read_entry_core(base, site) else {
            return;
        };
        let narrowed_base = match &tag {
            TypeTag::Record(fields, allow_extra) => {
                let mut changed = false;
                let new_fields: Vec<oxdock_parser::Field> = fields
                    .iter()
                    .map(|f| {
                        if f.name == field
                            && let Some(nt) = narrow_tag_for_null(&f.ty, known_null)
                        {
                            changed = true;
                            oxdock_parser::Field {
                                ty: nt,
                                ..f.clone()
                            }
                        } else {
                            f.clone()
                        }
                    })
                    .collect();
                if !changed {
                    return;
                }
                TypeTag::Record(new_fields.into(), *allow_extra)
            }
            _ => return,
        };
        let is_const = self.is_const(base, site);
        if let Some(frame) = self.frames.last_mut() {
            let entries = frame.entry(base.to_string()).or_default();
            if mode == NarrowMode::Scoped {
                entries.retain(|entry| !oxdock_parser::guards_overlap(entry.guard.as_ref(), site));
            }
            entries.push(Binding {
                declared_tag,
                tag: narrowed_base,
                guard,
                is_const,
            });
        }
    }

    /// Undo null narrowing for `key` after a reassignment: every
    /// entry live at the site in the innermost frame holding the
    /// name (or the module scope beneath it) reads at its declared
    /// tag again.
    fn invalidate_narrowing(&mut self, key: &str, site: Option<&GuardExpr>) {
        for frame in self.frames.iter_mut().rev() {
            if let Some(entries) = frame.get_mut(key) {
                for entry in entries.iter_mut() {
                    if oxdock_parser::guards_overlap(entry.guard.as_ref(), site) {
                        entry.tag = entry.declared_tag.clone();
                    }
                }
                return;
            }
        }
        if let Some(scope) = &mut self.module
            && let Some(entries) = scope.lets.get_mut(key)
        {
            for entry in entries.iter_mut() {
                if oxdock_parser::guards_overlap(entry.guard.as_ref(), site) {
                    entry.tag = entry.declared_tag.clone();
                }
            }
        }
    }
}

/// Null-shape narrowing for one tag: known-null collapses a
/// null-carrying union to `Null`; known-non-null strips `Null`
/// from it (single remainder unwraps). Tags without a null shape
/// return `None` so callers leave bindings untouched.
fn narrow_tag_for_null(tag: &TypeTag, known_null: bool) -> Option<TypeTag> {
    match tag {
        TypeTag::Null => {
            if known_null {
                Some(TypeTag::Null)
            } else {
                None
            }
        }
        TypeTag::Union(_, members) => {
            if !members.iter().any(|m| matches!(m, TypeTag::Null)) {
                return None;
            }
            if known_null {
                return Some(TypeTag::Null);
            }
            let rest: Vec<TypeTag> = members
                .iter()
                .filter(|m| !matches!(m, TypeTag::Null))
                .cloned()
                .collect();
            match rest.len() {
                0 => None,
                1 => rest.into_iter().next(),
                _ => Some(TypeTag::union(rest)),
            }
        }
        _ => None,
    }
}

/// Whether a call head names builtin `TYPE_OF`: qualified
/// `STD::TYPE_OF` always does; the bare spelling does only when
/// no script function shadows it at the site (`bare_ok`, resolved
/// through the checker's function tables). Foreign qualified
/// heads (host-registered contexts, forwarded module exports)
/// never narrow.
fn is_builtin_typeof(name: &str, bare_ok: bool) -> bool {
    match split_qualified(name) {
        None => bare_ok && name == super::native::TYPE_OF_NAME,
        Some((module, base)) => {
            module == oxdock_parser::STD_MODULE_NAME && base == super::native::TYPE_OF_NAME
        }
    }
}

/// What a null comparison can narrow: a plain variable, or one
/// record field (`$r.val`).
enum NullTarget {
    Var(String),
    KeyPath { base: String, field: String },
}

/// Extract the narrowable side of `$x == null`, `null != $r.val`,
/// and their `TYPE_OF($x) == "NULL"` spellings. The bool reports
/// whether the comparison asserts equality with null.
fn null_compare_target(cond: &Expr, bare_typeof_is_builtin: bool) -> Option<(NullTarget, bool)> {
    fn target_of(expr: &Expr) -> Option<NullTarget> {
        match expr {
            Expr::Var { name } => Some(NullTarget::Var(clean_var(name))),
            Expr::KeyPath { base, keys } if keys.len() == 1 => Some(NullTarget::KeyPath {
                base: clean_var(base),
                field: keys[0].clone(),
            }),
            _ => None,
        }
    }
    fn is_null_literal(expr: &Expr) -> bool {
        matches!(expr, Expr::Literal(v) if v.is_null())
    }
    let is_null_typeof = |expr: &Expr| -> Option<NullTarget> {
        let Expr::Call { name, args } = expr else {
            return None;
        };
        if is_builtin_typeof(name, bare_typeof_is_builtin) && args.len() == 1 {
            target_of(&args[0])
        } else {
            None
        }
    };
    match cond {
        Expr::Compare { op, left, right } => {
            let is_eq = match op {
                CompareOp::Eq => true,
                CompareOp::Ne => false,
                _ => return None,
            };
            if is_null_literal(right) {
                target_of(left).map(|target| (target, is_eq))
            } else if is_null_literal(left) {
                target_of(right).map(|target| (target, is_eq))
            } else if matches!(right.as_ref(), Expr::Literal(v) if v.as_str() == Some("NULL")) {
                is_null_typeof(left).map(|target| (target, is_eq))
            } else if matches!(left.as_ref(), Expr::Literal(v) if v.as_str() == Some("NULL")) {
                is_null_typeof(right).map(|target| (target, is_eq))
            } else {
                None
            }
        }
        // Comparisons between loads and constants compile to RPN:
        // `[Load, PushConst(null), Ne]` in either operand order.
        // `TYPE_OF($x)` comparisons carry one more op for the call:
        // `[Load, Call{TYPE_OF}, PushConst("NULL"), Ne]`.
        Expr::CompiledMath(ops) => {
            let is_eq = match ops.last() {
                Some(MathOp::Eq) => true,
                Some(MathOp::Ne) => false,
                _ => return None,
            };
            let operand_target = |op: &MathOp| match op {
                MathOp::Load { name } => Some(NullTarget::Var(clean_var(name))),
                MathOp::LoadKeyPath { base, keys } if keys.len() == 1 => {
                    Some(NullTarget::KeyPath {
                        base: clean_var(base),
                        field: keys[0].clone(),
                    })
                }
                _ => None,
            };
            let is_null_const = |op: &MathOp| matches!(op, MathOp::PushConst(v) if v.is_null());
            let is_null_word_const =
                |op: &MathOp| matches!(op, MathOp::PushConst(v) if v.as_str() == Some("NULL"));
            let is_typeof_call = |op: &MathOp| matches!(op, MathOp::Call { name, .. } if is_builtin_typeof(name, bare_typeof_is_builtin));
            if ops.len() == 3 {
                if is_null_const(&ops[1]) {
                    operand_target(&ops[0]).map(|target| (target, is_eq))
                } else if is_null_const(&ops[0]) {
                    operand_target(&ops[1]).map(|target| (target, is_eq))
                } else {
                    None
                }
            } else if ops.len() == 4 {
                if is_null_word_const(&ops[2]) && is_typeof_call(&ops[1]) {
                    operand_target(&ops[0]).map(|target| (target, is_eq))
                } else if is_null_word_const(&ops[0]) && is_typeof_call(&ops[2]) {
                    operand_target(&ops[1]).map(|target| (target, is_eq))
                } else {
                    None
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Bundled inputs for [`apply_null_narrowing`]: one struct so the
/// condition, its polarity on this path, and the placement rules
/// cannot transpose at a call site.
struct NullNarrowingInput<'a> {
    /// Environment to shadow the narrowed binding into: a branch
    /// fork under `Scoped`, the live env under `Live`.
    env: &'a mut Env,
    /// The `IF` / `ELSE IF` condition proved on this path: a
    /// `$x == null` / `$x != null` comparison or a `TYPE_OF($x)`
    /// spelling of one.
    condition: &'a Expr,
    /// Whether `condition` holds on this path: `true` for the arm
    /// the condition selects, `false` for arms reached because it
    /// failed. With the comparison's equality it decides known-null
    /// versus known-non-null.
    condition_is_true: bool,
    /// Current step's platform guard (`scope.site`): only bindings
    /// live at this guard are shadowed or replaced.
    site: Option<&'a GuardExpr>,
    /// Placement (see [`NarrowMode`]): `Scoped` replaces the entries
    /// live at `site` in a discarded fork; `Live` appends a shadow
    /// and keeps every sibling in the env past the `IF`.
    mode: NarrowMode,
    /// Bare `TYPE_OF` resolves to the builtin at this site (no
    /// script function shadows it): gates the bare `TYPE_OF($x)`
    /// spelling. Qualified `STD::TYPE_OF` always counts.
    bare_typeof_is_builtin: bool,
}

/// Apply `== null` / `!= null` narrowing to the input env for the
/// path where its condition evaluates as `condition_is_true`.
fn apply_null_narrowing(input: NullNarrowingInput<'_>) {
    let NullNarrowingInput {
        env,
        condition,
        condition_is_true,
        site,
        mode,
        bare_typeof_is_builtin,
    } = input;
    let Some((target, is_eq)) = null_compare_target(condition, bare_typeof_is_builtin) else {
        return;
    };

    let known_null = is_eq == condition_is_true;
    match target {
        NullTarget::Var(key) => env.narrow_null_var(&key, known_null, site, mode),
        NullTarget::KeyPath { base, field } => {
            env.narrow_null_keypath(&base, &field, known_null, site, mode)
        }
    }
}

/// Every variable assigned anywhere under `steps`, descending
/// through nested bodies but not into nested `FUNC` definitions
/// (their bodies check under their own env) or isolated/remote
/// bodies (their writes never reach this env). Single owner for
/// branch/loop invalidation scans.
fn collect_assigned_keys(steps: &[Step]) -> HashSet<String> {
    fn visit(kind: &StepKind, out: &mut HashSet<String>) {
        match kind {
            StepKind::Set { var, .. } => {
                out.insert(clean_var(var));
            }
            StepKind::FuncDef { .. } | StepKind::Isolated { .. } | StepKind::RemoteBlock { .. } => {
                return;
            }
            _ => {}
        }
        kind.walk_child_kinds(&mut |child| visit(child, out));
    }
    let mut out = HashSet::new();
    for step in steps {
        visit(&step.kind, &mut out);
    }
    out
}

/// Per-file precomputed harvest-gate inputs: guard-blind defined
/// func and alias names, borrowed per site so the static gates never
/// re-walk raw steps or lowered blocks. `aliases` borrows the
/// `unit_defs` projection (names only); `merge_file_harvest` reads
/// the same precompute via the map directly.
struct SiteGateSets<'a> {
    funcs: &'a HashSet<String>,
    aliases: &'a [(String, String)],
}

impl<'a, P: ProcessManager> Checker<'a, P> {
    fn new(exec: &'a ExecState<P>) -> Self {
        let mut hosts = HashMap::new();
        for meta in exec.functions.all_metas() {
            hosts.insert(meta.name.clone(), meta);
        }
        let mut pure_hosts = HashMap::new();
        for meta in exec.functions.pure_metas() {
            pure_hosts.insert(meta.name.clone(), meta);
        }
        Self {
            exec,
            funcs: HashMap::new(),
            module_lets: HashMap::new(),
            entry_lets: Vec::new(),
            module_env_unions: HashMap::new(),
            entry_env_union: HashSet::new(),
            seeded_env: oxdock_process::seeded_env_names()
                .into_iter()
                .map(|name| name.to_string())
                .collect(),
            hosts,
            pure_hosts,
            inferred: HashMap::new(),
            inferring: Vec::new(),
            visits: 0,
            strict_qualified: false,
            home_funcs: HashMap::new(),
            harvest_first: HashMap::new(),
            harvested: HashMap::new(),
            top_harvests: HashMap::new(),
            harvest_bindings: HashMap::new(),
            entry_let_scopes: HashMap::new(),
            entry_harvest_scopes: HashMap::new(),
            file_harvest_scopes: HashMap::new(),
            alias_targets: HashMap::new(),
            import_ctx: None,
            module_const_exports: HashMap::new(),
            file_targets: HashMap::new(),
            module_func_exports: HashMap::new(),
            body_scopes: HashMap::new(),
            module_type_exports: HashMap::new(),
            isolated_depth: 0,
            active_unit: super::import::ENTRY_UNIT.to_string(),
            func_harvest_stack: Vec::new(),
            func_jail: Vec::new(),
            in_run_shell_arg: false,
            func_visibility: HashMap::new(),
        }
    }

    #[cfg(test)]
    fn func_keys(&self) -> Vec<String> {
        self.funcs.keys().cloned().collect()
    }

    /// Unit-scoped type resolution for this walk: the owning unit's
    /// local tables plus top-level harvest origins plus this walk's
    /// unit-top alias targets (never caller globals), so unimported
    /// `ALIAS::NAME` fails closed per body. Function-local and
    /// block-local `IMPORT`s resolve via `effective_alias_targets`
    /// at walk sites; this top-level entry covers collection and
    /// other unit-top-only paths.
    fn resolve_static_tag(&self, name: &str) -> DiagnosticResult<TypeTag> {
        resolve_static_unit_tag(
            self.exec,
            &self.active_unit,
            &self.alias_targets,
            &self.module_type_exports,
            self.harvest_bindings.get(&self.active_unit),
            name,
        )
    }

    /// Walk-site resolution with block imports layered: what every
    /// qualified read in a body scope resolves against. Single owner
    /// with `effective_alias_targets` so calls, consts, and types
    /// agree on the namespace. Bare harvests gate on walk order: only
    /// names whose `IMPORT` the walk has already visited resolve, so
    /// a use before its import fails closed exactly like runtime
    /// execution order. Function bodies seed the full unit set (see
    /// `seed_full_harvests`), keeping call-time leniency. Per-scope
    /// shapes ride as leaf bindings (like the runtime
    /// `visible_harvest_entries_for_unit`), so `LIST<T>`, unions,
    /// and sibling branches resolve each scope's own shape instead
    /// of the frozen first shape.
    fn resolve_static_tag_in_env(&self, env: &Env, name: &str) -> DiagnosticResult<TypeTag> {
        let visible = env.visible_harvests();
        let entries = harvest_entries_from_shapes(&env.visible_harvest_shapes());
        self.exec.type_env.resolve_tag_with_targets_visible(
            &self.active_unit,
            &self.effective_alias_targets(env),
            &self.module_type_exports,
            name,
            super::typing::ResolveVisibility {
                harvest_visible: Some(&visible),
                harvest_entries: Some(&entries),
                // Static walk stays snapshot-pure: tables stay.
                local_aliases: None,
                defining_aliases: None,
            },
        )
    }

    /// Defining-namespace shapes for an origin set: each top-level
    /// harvest resolves in its defining file's unit (or owning host)
    /// for body seeding (call-time leniency). Missing entries
    /// (builtins, which bypass host tables, and unresolvable names)
    /// seed `None` gating only and resolve through the builtin
    /// branch exactly like unharvested names. Single owner for the
    /// seed lookup so body seeding cannot drift from walk-time
    /// shapes.
    fn harvest_shapes_for_names(
        &self,
        harvests: &HashMap<String, super::state::TypeHarvestOrigin>,
    ) -> HashMap<String, Option<TypeTag>> {
        let mut out = HashMap::new();
        for (name, origin) in harvests {
            out.insert(
                name.clone(),
                harvest_origin_shape(&self.exec.type_env, name, origin),
            );
        }
        out
    }

    /// Defining-namespace shape for one bare harvest seen at walk
    /// time: file harvests resolve in the defining file's unit table,
    /// host harvests through the shared host-ownership rule. Single
    /// owner for walk-time shapes so `IF`/`ELSE` siblings resolve
    /// each branch's own shape instead of a shared first shape.
    /// Builtins bypass host tables everywhere (a bare `PIPE` is the
    /// builtin tag, never STD's `Custom` descriptor), so builtin
    /// harvests return `None` here and resolve through the builtin
    /// branch exactly like unharvested names. Returns `None`
    /// when unresolvable here: callers gate the name and fall back
    /// to the builtin branch, failing closed like unimported names.
    fn static_harvest_shape(&self, path: &str, name: &str) -> Option<TypeTag> {
        // Builtins never shadow: `TYPE FOO = LIST<PIPE>` with a `PIPE`
        // harvest resolves the element to the builtin tag, never the
        // host `Custom` descriptor.
        if super::typing::TypeTag::builtin(name).is_some() {
            return None;
        }
        if let Some(ctx) = self.import_ctx.as_ref() {
            let defining = super::import::resolve_static_top_level(
                ctx.parent,
                ctx.dir,
                ctx.files,
                path,
                ctx.is_entry,
            );
            let origin = match defining {
                Some(file) => super::state::TypeHarvestOrigin::File { file },
                None => super::state::TypeHarvestOrigin::Host {
                    host: path.to_string(),
                },
            };
            harvest_origin_shape(&self.exec.type_env, name, &origin)
        } else {
            self.exec.type_env.host_owned_tag_free(path, name)
        }
    }

    /// Phase A: collect every `FuncDef` in the tree, resolving param
    /// type words now (the same unit-scoped tag reader execution uses, so an
    /// unknown word fails here with the identical message). Dead
    /// steps are skipped: unregistered code is never checked.
    /// Each function is keyed by bare and `SCRIPT::`-qualified name
    /// so calls resolve regardless of parser qualification.
    fn collect_owned(
        &mut self,
        steps: &[Step],
        module: Option<&str>,
        block_local: bool,
    ) -> DiagnosticResult<()> {
        for step in steps {
            if matches!(classify_guard(step.guard.as_ref()), GuardClass::Dead) {
                continue;
            }
            self.collect_step(step, module, block_local)?;
        }
        Ok(())
    }

    /// Lowered collection owner: walks pre-folded blocks and collects
    /// each live leaf through the shared `collect_step`, so block-nested
    /// `FUNC` defs register exactly like top-level leaves (blocks scope
    /// execution frames, never definition visibility). Dead blocks
    /// contribute nothing, like the unit walks.
    fn collect_owned_lowered(
        &mut self,
        lowered: &[super::closure::LoweredStep],
        module: Option<&str>,
        block_local: bool,
    ) -> DiagnosticResult<()> {
        for node in lowered {
            match node {
                super::closure::LoweredStep::Block { body, guard, .. } => {
                    if guard
                        .as_ref()
                        .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                    {
                        continue;
                    }
                    self.collect_owned_lowered(body, module, true)?;
                }
                super::closure::LoweredStep::Leaf(step) => {
                    if matches!(classify_guard(step.guard.as_ref()), GuardClass::Dead) {
                        continue;
                    }
                    self.collect_step(step, module, block_local)?;
                }
            }
        }
        Ok(())
    }

    /// Entry shorthand over pre-folded blocks.
    fn collect_lowered(&mut self, lowered: &[super::closure::LoweredStep]) -> DiagnosticResult<()> {
        self.collect_owned_lowered(lowered, None, false)
    }

    /// Seed env unions for function-body seeding: the entry's union
    /// plus one per closure file. Module unions gate module functions
    /// on their own file's prelude declarations (textual, per-file);
    /// at runtime those calls execute isolated (seed plus init
    /// contributions), so declarations are load-bearing, not advisory.
    /// Consumes pre-folded blocks so block-nested declarations stay
    /// scope-local exactly like execution.
    fn build_env_unions(
        &mut self,
        files: &[super::import::ClosureFile],
        blocks: &HashMap<super::closure::UnitId, Vec<super::closure::LoweredStep>>,
    ) {
        self.entry_env_union = file_env_union_lowered(
            blocks
                .get(&super::closure::UnitId::ENTRY)
                .map_or(&[][..], Vec::as_slice),
        );
        for (idx, file) in files.iter().enumerate() {
            let unit = super::closure::UnitId((idx as u32).saturating_add(1));
            self.module_env_unions.insert(
                file.key.clone(),
                file_env_union_lowered(blocks.get(&unit).map_or(&[][..], Vec::as_slice)),
            );
        }
    }

    /// Whether `name` may be read here: declared in a live frame, in
    /// the seeding file union (function bodies start from their
    /// file's declarations), or admitted by the env contract (baseline
    /// seed rows and `CARGO_FEATURE_*`/`CARGO_CFG_*` patterns need no
    /// declaration). Nothing else admits: no host fallbacks, no
    /// cross-file leakage.
    fn env_declared(&self, env: &Env, name: &str) -> bool {
        env.is_env_declared(name)
            || self.seeded_env.contains(name)
            || oxdock_process::is_sanctioned_seed(name)
    }

    /// Reject an undeclared environment read at its use site, naming
    /// the declarations that would allow it. `prefix` is the source
    /// spelling (`env:` / `script_env:`) so the message quotes what
    /// the author wrote. Position renders like the runtime
    /// `step_error` context (`step N, line L, col C`).
    fn check_env_name(
        &self,
        env: &Env,
        name: &str,
        prefix: &str,
        scope: &Scope,
    ) -> DiagnosticResult<()> {
        if !self.env_declared(env, name) {
            return Err(check_diag::check_undeclared_env(
                &step_pos(scope.pos, scope.idx),
                scope.label,
                prefix,
                name,
            ));
        }
        Ok(())
    }

    /// Scan raw string text for `{{ ... }}` reads: `env:` names through
    /// the declaration gate, `$var` and bare keys through expression
    /// inference. Runs on the shared [`TemplateSegments`]
    /// splitter, so what counts as a placeholder here is exactly what
    /// expands at runtime. Call shapes use the shared
    /// `template::parse_placeholder_call` grammar (also behind
    /// parse-time qualification and runtime dispatch); each call
    /// splits once via `split_placeholder_args` and every pre-split
    /// arg rides the shared `template::call_arg_vars` owner, so var
    /// detection can never disagree with call detection on what
    /// counts as one call, one arg, or one variable. `reject_list`
    /// marks shell-form `RUN` text: a placeholder statically typed
    /// `LIST` would space-join into the shell string, so it fails
    /// closed here (`check_run_list_in_shell`), mirroring the
    /// runtime guard for `ANY`-typed reads.
    fn check_template_env(
        &mut self,
        text: &str,
        env: &mut Env,
        scope: &Scope,
        depth: usize,
        reject_list: bool,
    ) -> DiagnosticResult<()> {
        use oxdock_parser::template::{
            PlaceholderKey, TemplateSegment, TemplateSegments, TemplateVar, call_arg_vars,
            classify_placeholder_key, parse_var_path, split_placeholder_args,
        };
        for segment in TemplateSegments::new(text) {
            let TemplateSegment::Placeholder { key, .. } = segment else {
                continue;
            };
            match classify_placeholder_key(key) {
                // Empty keys never declare: runtime owns that error.
                PlaceholderKey::Empty => {}
                PlaceholderKey::Env(name) => {
                    let name = name.trim();
                    // Empty names bail like any undeclared read: `""`
                    // is never declared, so the shared gate reports it
                    // instead of silently skipping (runtime layers
                    // reject it too, never interpolating empty).
                    self.check_env_name(env, name, "env:", scope)?;
                }
                PlaceholderKey::ScriptEnv(name) => {
                    let name = name.trim();
                    self.check_env_name(env, name, "script_env:", scope)?;
                }
                // `$` and template reads flow through the single var
                // extractor plus expression inference, so templates and
                // code agree on every error. Malformed `$` paths (empty
                // segments like `{{ $ }}`) fail here like they do in
                // template call arguments, instead of passing silently
                // when the extractor yields no variables. Call shapes
                // additionally resolve the callee: bare heads fail like
                // runtime (undefined script variable), qualified heads
                // resolve like expression calls (unknown `ALIAS::TYPO`
                // fails here, never at runtime).
                PlaceholderKey::DollarQualified { alias, name, keys } => {
                    let expr = Expr::ConstRef {
                        alias: alias.to_string(),
                        name: name.to_string(),
                        keys: keys.clone(),
                    };
                    let idx = scope.idx;
                    let ty = self.infer_expr(&expr, env, scope, idx, depth + 1)?;
                    if reject_list
                        && let StaticTy::Ty(tag) = &ty
                        && is_listlike(tag)
                    {
                        return Err(check_diag::check_run_list_in_shell());
                    }
                }
                PlaceholderKey::Dollar(rest) => {
                    // One classification plus one path parse per `$`
                    // key: the bound `rest` parses directly (no second
                    // whole-key scan, no singleton-vector sentinel).
                    // Malformed paths (empty segments like `{{ $ }}`)
                    // fail here like they do in template call
                    // arguments; valid paths check through the single
                    // template-var owner exactly like the `Bare` arm.
                    let Some(path) = parse_var_path(rest) else {
                        return Err(check_diag::check_empty_placeholder_var());
                    };
                    self.check_template_var(
                        &TemplateVar::Path(path),
                        true,
                        reject_list,
                        env,
                        scope,
                        depth,
                    )?;
                }
                PlaceholderKey::Invalid(rest) => {
                    return Err(check_diag::check_invalid_placeholder_key(rest));
                }
                PlaceholderKey::ConstRef { .. }
                | PlaceholderKey::KeyPath { .. }
                | PlaceholderKey::Var(_) => {
                    return Err(check_diag::check_bare_sigil(key.trim()));
                }
                PlaceholderKey::Bare(bare) => {
                    // The bound `bare` checks directly (no second
                    // whole-key scan, no singleton-vector sentinel):
                    // the top match already classified this key, so
                    // re-running the whole-key extractor could only
                    // restate the same single `Bare` var.
                    self.check_template_var(
                        &TemplateVar::Bare(bare.to_string()),
                        true,
                        reject_list,
                        env,
                        scope,
                        depth,
                    )?;
                }
                PlaceholderKey::Call(call) => {
                    // One split serves var detection and callee
                    // checking: every pre-split arg rides the shared
                    // per-arg var owner (the whole-key extractor
                    // delegates there, so boundaries agree by
                    // construction). Vars still gate before the
                    // callee: bare nested args fail before
                    // unknown-callee wording.
                    let args = split_placeholder_args(call.args_raw);
                    for arg in &args {
                        for var in call_arg_vars(arg) {
                            // Call arguments are inputs, not rendered
                            // output: no render gate here. Null args
                            // are legal wherever the callee admits
                            // them (`TO_JSON($x)`, `TYPE_OF($x)`), and
                            // list args stay legal shell inputs
                            // (`TEXT_JOIN($list, " ")`).
                            self.check_template_var(&var, false, false, env, scope, depth)?;
                        }
                    }
                    let Some(module) = call.module else {
                        return Err(check_diag::check_undefined_script_var(key));
                    };
                    self.check_template_call(
                        env,
                        TemplateCallInput {
                            module,
                            name: call.name,
                            args: &args,
                            scope,
                            depth,
                            reject_list,
                        },
                    )?;
                }
            }
        }
        Ok(())
    }

    /// One template variable read through expression inference, so
    /// templates and code agree on every error. `$a.b` traverses like
    /// `KeyPath`. Bare shapes (`ConstRef`, `KeyPath`, `Var`) never
    /// resolve: only call-arg nesting reaches them here (top-level
    /// bare keys fail in `check_template_env`), and they fail with
    /// the same `$` hint as everywhere else. Non-identifier keys
    /// (`Bare`) read as plain undeclared variable reads. `rendered`
    /// marks top-level output positions, where a statically null
    /// read fails closed; call arguments pass `false` because they
    /// are inputs to the callee, never rendered text. `reject_list`
    /// marks shell-form `RUN` text, where a statically list-typed
    /// read fails closed instead of space-joining into the shell.
    fn check_template_var(
        &mut self,
        var: &oxdock_parser::template::TemplateVar,
        rendered: bool,
        reject_list: bool,
        env: &mut Env,
        scope: &Scope,
        depth: usize,
    ) -> DiagnosticResult<()> {
        use oxdock_parser::template::TemplateVar;
        let expr = match var {
            TemplateVar::Path(parts) => {
                let (base, rest) = parts
                    .split_first()
                    .expect("template var paths are never empty");
                if rest.is_empty() {
                    Expr::Var { name: base.clone() }
                } else {
                    Expr::KeyPath {
                        base: base.clone(),
                        keys: rest.to_vec(),
                    }
                }
            }
            TemplateVar::ConstRef { alias, name } => {
                return Err(check_diag::check_bare_sigil(&qualify(alias, name)));
            }
            TemplateVar::KeyPath { base, keys } => {
                return Err(check_diag::check_bare_sigil(&format!(
                    "{base}{}{}",
                    oxdock_parser::KEY_PATH_SEPARATOR,
                    keys.join(oxdock_parser::KEY_PATH_SEPARATOR)
                )));
            }
            TemplateVar::Var(name) => {
                return Err(check_diag::check_bare_sigil(name));
            }
            TemplateVar::Bare(name) => Expr::Var { name: name.clone() },
        };
        let idx = scope.idx;
        let ty = self.infer_expr(&expr, env, scope, idx, depth + 1)?;
        if reject_list
            && let StaticTy::Ty(tag) = &ty
            && is_listlike(tag)
        {
            return Err(check_diag::check_run_list_in_shell());
        }
        if rendered && matches!(ty, StaticTy::Ty(TypeTag::Null)) {
            let name = match var {
                TemplateVar::Path(parts) => parts.first().map_or("", String::as_str),
                TemplateVar::Bare(name) => name,
                _ => "",
            };
            return Err(check_diag::check_render_null(name));
        }
        Ok(())
    }

    /// Validate one `{{ MODULE::FUNC(args) }}` against the pure host
    /// table, the same registry runtime placeholder expansion reads.
    /// Script, file-aliased, and stateful (`Ctx`) callees never resolve
    /// in templates; each names the culprit plus the supported path
    /// (only genuinely unknown names keep the runtime `unknown
    /// placeholder function` diagnostic), and arity plus argument types
    /// enforce through `check_arg`. Takes the caller-split arg slice
    /// (one `split_placeholder_args` per call site, shared with var
    /// detection), so the callee never re-splits what the caller
    /// already split.
    fn check_template_call(
        &mut self,
        env: &mut Env,
        input: TemplateCallInput<'_, '_>,
    ) -> DiagnosticResult<()> {
        let TemplateCallInput {
            module,
            name,
            args,
            scope,
            depth,
            reject_list,
        } = input;
        let qualified = qualify(module, name);
        let Some(meta) = self.pure_hosts.get(&qualified).cloned() else {
            // Sibling-leakage gate through the shared alias-target
            // matcher, mirroring `resolve_call`. Anything reaching the
            // miss wording below is a script, stateful, or known-alias
            // callee that can never run in `{{ }}`.
            let mut is_script_visible = false;
            let effective = self.effective_alias_targets(env);
            match super::native::classify_alias_call(&effective, &qualified, &|key| {
                self.funcs.contains_key(key)
            }) {
                // Global spellings resolve as written; only `SCRIPT::`
                // names can hit a script entry this way. Visibility
                // walks the same frames as call resolution (#322):
                // nested defs, then the owning file (entry included),
                // then bare harvests.
                super::native::AliasResolution::Global => {
                    is_script_visible = self.funcs.contains_key(&qualified);
                    if module == oxdock_parser::SCRIPT_MODULE_NAME {
                        let unit =
                            super::import::unit_key(env.module.as_ref().map(|m| m.key.as_str()));
                        if self
                            .find_frame_hit(unit, name, &env.func_frames, scope.site.as_ref())
                            .is_some()
                        {
                            is_script_visible = true;
                        }
                    }
                }
                super::native::AliasResolution::Canonical(canonical) => {
                    is_script_visible = self.funcs.contains_key(&canonical);
                }
                super::native::AliasResolution::Ambiguous { files, .. } => {
                    return Err(check_diag::func_ambiguous_alias(module, name, &files));
                }
                // Platform-conditional aliases: the active branch is
                // unknowable statically. The single miss helper decides
                // with `resolve_call` semantics (universal, host-aware),
                // so the gate renders word for word what the lazy
                // runtime path and the EXPAND snapshot report.
                super::native::AliasResolution::Any {
                    base,
                    files,
                    has_host,
                } => {
                    return Err(check_diag::check_disjoint_alias_miss(
                        module,
                        name,
                        &base,
                        &files,
                        has_host,
                        &|key| self.funcs.contains_key(key),
                    ));
                }
                super::native::AliasResolution::Unknown => {}
            }
            if let Some(diag) = check_diag::check_placeholder_miss(
                module,
                name,
                is_script_visible,
                self.hosts.contains_key(&qualified),
                effective.contains_key(module),
            ) {
                return Err(diag);
            }
            return Err(check_diag::check_placeholder_unknown(&qualified));
        };
        // The call result is rendered output: a statically null
        // return can never render as text.
        if matches!(meta.returns, Some(TypeTag::Null)) {
            return Err(check_diag::check_render_null(name));
        }
        // Shell-form `RUN` text: a statically `LIST` return would
        // space-join into the shell string, so it fails closed
        // here like a list-typed variable placeholder. Untyped
        // (`Any`) returns defer to the runtime guard.
        if reject_list && meta.returns.as_ref().is_some_and(is_listlike) {
            return Err(check_diag::check_run_list_in_shell());
        }
        if let Some(host_params) = meta.params.as_deref() {
            let required = super::required_arity(host_params);
            let total = host_params.len();
            if args.len() < required || args.len() > total {
                if required == total {
                    return Err(check_diag::check_template_arity_exact(
                        &step_pos(scope.pos, scope.idx),
                        scope.label,
                        &qualified,
                        total,
                        args.len(),
                    ));
                }
                return Err(check_diag::check_template_arity_range(
                    &step_pos(scope.pos, scope.idx),
                    scope.label,
                    &qualified,
                    required,
                    total,
                    args.len(),
                ));
            }
            for (position, src) in args.iter().enumerate() {
                let trimmed = src.trim();
                let actual = self.infer_template_arg(trimmed, env, scope, depth)?;
                if let Some(param) = host_params.get(position) {
                    if let Some(expected) = param.param_type.clone() {
                        self.check_arg(
                            &expected,
                            actual,
                            &template_arg_ctx(scope, &qualified, &param.name),
                        )?;
                    }
                    // Literal-union param tags already checked the
                    // literal above through `check_arg`; the sidecar
                    // re-check covers bare tags carrying `allowed`.
                    if let Some(allowed) = param.allowed
                        && !param
                            .param_type
                            .as_ref()
                            .is_some_and(TypeTag::has_literal_union)
                        && let Some(s) = self.template_arg_literal(trimmed)
                        && !allowed.contains(&s.as_str())
                    {
                        return Err(check_diag::check_template_arg_allowed(
                            &step_pos(scope.pos, scope.idx),
                            scope.label,
                            &qualified,
                            &param.name,
                            allowed,
                            &s,
                        ));
                    }
                }
            }
            return Ok(());
        }
        for src in args.iter() {
            let _ = self.infer_template_arg(src.trim(), env, scope, depth)?;
        }
        Ok(())
    }

    /// Infer one template call argument type through the shared
    /// parser call-arg walker: recursion, depth budget, entry
    /// splitting, key parsing, and duplicate-key detection live in
    /// `oxdock-parser::template`, while this folder supplies only the
    /// static leaf policies (expression inference plus tag combining)
    /// and the `dsl.check.*` keys. Runtime resolution rides the same
    /// walker with value policies, so the two agree on every shape.
    fn infer_template_arg(
        &mut self,
        src: &str,
        env: &mut Env,
        scope: &Scope,
        depth: usize,
    ) -> DiagnosticResult<StaticTy> {
        use oxdock_parser::template::{CallArgFolder, ScalarLit, walk_call_arg};
        struct TemplateArgInfer<'a, 'b, 'c, 'x, 'q, P: ProcessManager> {
            checker: &'a mut Checker<'q, P>,
            env: &'b mut Env,
            scope: &'c Scope<'x>,
            depth: usize,
        }
        impl<P: ProcessManager> CallArgFolder for TemplateArgInfer<'_, '_, '_, '_, '_, P> {
            type Output = StaticTy;
            fn depth_overflow(&self) -> Diagnostic {
                check_diag::check_template_arg_depth()
            }
            fn empty_var(&self) -> Diagnostic {
                check_diag::check_empty_placeholder_arg()
            }
            fn invalid(&self, src: &str) -> Diagnostic {
                check_diag::check_invalid_placeholder_arg(src)
            }
            fn bare(&self, src: &str) -> Diagnostic {
                check_diag::check_bare_sigil(src.trim())
            }
            fn map_entry_invalid(&self, entry: &str) -> Diagnostic {
                check_diag::check_invalid_map_entry(entry)
            }
            fn map_duplicate(&self, key: &str) -> Diagnostic {
                check_diag::check_duplicate_map_key(key)
            }
            fn dollar(&mut self, path: Vec<String>) -> DiagnosticResult<StaticTy> {
                let (base, segs) = path.split_first().expect("walker yields a non-empty path");
                let expr = if segs.is_empty() {
                    Expr::Var { name: base.clone() }
                } else {
                    Expr::KeyPath {
                        base: base.clone(),
                        keys: segs.to_vec(),
                    }
                };
                // Call arguments are inputs, not rendered output: a
                // null argument is legal wherever the callee admits
                // it. The render gate lives on bare variables
                // (`check_template_var`) and on call results below.
                let ty = self.checker.infer_expr(
                    &expr,
                    self.env,
                    self.scope,
                    self.scope.idx,
                    self.depth + 1,
                )?;
                Ok(ty)
            }
            fn dollar_qualified(
                &mut self,
                src: &str,
                alias: &str,
                name: &str,
                keys: &[String],
            ) -> DiagnosticResult<StaticTy> {
                let _ = src;
                let expr = Expr::ConstRef {
                    alias: alias.to_string(),
                    name: name.to_string(),
                    keys: keys.to_vec(),
                };
                let ty = self.checker.infer_expr(
                    &expr,
                    self.env,
                    self.scope,
                    self.scope.idx,
                    self.depth + 1,
                )?;
                Ok(ty)
            }
            fn string(&mut self, value: String) -> StaticTy {
                // Call-arg string literals are terminal values (the
                // shared parser already decoded them), so they infer
                // the same singleton set as statement literals.
                StaticTy::Ty(TypeTag::literal_union(vec![value]))
            }
            fn scalar(&mut self, lit: ScalarLit) -> StaticTy {
                StaticTy::Ty(match lit {
                    ScalarLit::Bool(_) => TypeTag::Bool,
                    ScalarLit::Int(_) => TypeTag::Int,
                    ScalarLit::Float(_) => TypeTag::Float,
                    ScalarLit::Null => TypeTag::Null,
                })
            }
            fn map(&mut self, entries: Vec<(String, StaticTy)>) -> DiagnosticResult<StaticTy> {
                let mut value_tags: Vec<TypeTag> = Vec::new();
                for (_, value_ty) in entries {
                    let StaticTy::Ty(tag) = value_ty else {
                        return Err(check_diag::check_void_no_value());
                    };
                    value_tags.push(tag);
                }
                if value_tags.is_empty() {
                    return Ok(StaticTy::Ty(TypeTag::Map));
                }
                // Structural join, not flat equality: values like
                // `["a"]` and `["b"]` (or record fields carrying
                // distinct literals) join payload-wise into one
                // `LIST<"a" | "b">`, so nested literals keep their
                // precise shape instead of degrading to bare `MAP`.
                if let Some(joined) = join_container_elements(&value_tags) {
                    return Ok(StaticTy::Ty(TypeTag::MapOf(std::sync::Arc::new(joined))));
                }
                Ok(StaticTy::Ty(TypeTag::Map))
            }
            fn list(&mut self, items: Vec<StaticTy>) -> DiagnosticResult<StaticTy> {
                let mut element_tags: Vec<TypeTag> = Vec::new();
                for element_ty in items {
                    let StaticTy::Ty(tag) = element_ty else {
                        return Err(check_diag::check_void_no_value());
                    };
                    element_tags.push(tag);
                }
                if element_tags.is_empty() {
                    return Ok(StaticTy::Ty(TypeTag::List));
                }
                // Structural join, not flat equality: elements like
                // `{k: "a"}` and `{k: "b"}` join field-wise into one
                // record, and `["a"]` / `["b"]` join payload-wise,
                // so nested literals keep their precise shape
                // instead of degrading to bare `LIST`.
                if let Some(joined) = join_container_elements(&element_tags) {
                    return Ok(StaticTy::Ty(TypeTag::ListOf(std::sync::Arc::new(joined))));
                }
                Ok(StaticTy::Ty(TypeTag::List))
            }
        }
        let mut folder = TemplateArgInfer {
            checker: self,
            env,
            scope,
            depth,
        };
        walk_call_arg(src, &mut folder)
    }

    /// Best-effort literal string for `allowed` closed-set checks:
    /// quoted strings only, mirroring runtime literal resolution.
    fn template_arg_literal(&self, src: &str) -> Option<String> {
        use oxdock_parser::template::parse_string_literal;
        parse_string_literal(src)?.ok()
    }

    /// Define one collected function under explicit keys: resolve the
    /// param tags now (the same error execution reports), store the
    /// body for return inference, and collect nested definitions.
    /// `FuncInfo` construction is shared with [`Self::index_home_leaf`]:
    /// one owner for resolved params, declared returns, and owner
    /// tagging, so home entries check exactly like collected ones.
    #[allow(clippy::too_many_arguments)]
    fn make_func_info(
        &self,
        name: &str,
        params: &[oxdock_parser::SpelledParam],
        return_type: &str,
        is_async: bool,
        body: &[Step],
        module: Option<&str>,
        site: super::type_binder::DefSite,
        block_local: bool,
    ) -> DiagnosticResult<FuncInfo> {
        let resolved = Self::resolve_params_with_targets(
            self.exec,
            &self.active_unit,
            &self.alias_targets,
            &self.module_type_exports,
            name,
            params,
            None,
            self.harvest_bindings.get(&self.active_unit),
        )?;
        let declared = self
            .resolve_static_tag(return_type)
            .map_err(|err| check_diag::check_func_tag(name, err))?;
        self.exec
            .check_return_tag(&format!("function `{name}` returns"), &declared)
            .map_err(|err| check_diag::check_func_tag(name, err))?;
        Ok(FuncInfo {
            params: resolved,
            declared,
            is_async,
            body: body.to_vec(),
            module: module.map(|m| m.to_string()),
            name: name.to_string(),
            site,
            block_local,
        })
    }

    /// Param resolution through explicit targets (unit-top for
    /// collection, effective for walk sites): `ptype` resolves in the
    /// defining file's namespace, so unimported qualified param types
    /// fail per file. Bare harvests gate on `harvest_visible` (`None`
    /// keeps collection whole-file; the walk passes its accumulated
    /// set so a signature before its import fails closed). Delegates
    /// to the visible param entry so static and runtime agree on
    /// arity and zero-value gates.
    #[allow(clippy::too_many_arguments)]
    fn resolve_params_with_targets(
        exec: &ExecState<P>,
        unit: &str,
        alias_targets: &super::native::AliasTargets,
        type_exports: &HashMap<String, Vec<String>>,
        func_name: &str,
        params: &[oxdock_parser::SpelledParam],
        harvest_visible: Option<&HashSet<String>>,
        harvest_entries: Option<&super::state::HarvestBindings>,
    ) -> DiagnosticResult<Vec<(String, TypeTag, bool)>> {
        // Collection (`None` entries) reuses the runtime wrapper so
        // static and runtime build identical empty bindings; walk
        // (`Some`) threads per-scope shapes directly for
        // branch-precise `LIST<T>` and siblings.
        if let Some(entries) = harvest_entries {
            exec.type_env.resolve_script_params_visible(
                unit,
                alias_targets,
                type_exports,
                func_name,
                params,
                super::typing::ResolveVisibility {
                    harvest_visible,
                    harvest_entries: Some(entries),
                    // Static collection stays snapshot-pure.
                    local_aliases: None,
                    defining_aliases: None,
                },
            )
        } else {
            super::native::resolve_script_params_with_targets_visible(
                exec,
                unit,
                alias_targets,
                type_exports,
                func_name,
                params,
                harvest_visible,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn define_collected(
        &mut self,
        name: &str,
        keys: Vec<String>,
        params: &[oxdock_parser::SpelledParam],
        return_type: &str,
        is_async: bool,
        body: &[Step],
        module: Option<&str>,
        site: super::type_binder::DefSite,
        block_local: bool,
    ) -> DiagnosticResult<()> {
        let info = self.make_func_info(
            name,
            params,
            return_type,
            is_async,
            body,
            module,
            site,
            block_local,
        )?;
        // Block-local definitions never enter the merged function
        // map: they would clobber same-named top-level entries and
        // collide in memoized returns. The walk checks their bodies
        // under their sealed jail, and same-block calls resolve
        // through the walk's nested frames instead.
        if !block_local {
            for key in keys {
                self.funcs.insert(key, info.clone());
            }
        }
        let nested = body.to_vec();
        self.collect_owned(&nested, module, true)?;
        Ok(())
    }

    /// Guard-blind first-def record for harvest binding: mirrors
    /// `import_funcs` first match, so dead targets fail loud.
    fn record_harvest_first(
        &mut self,
        file: &super::import::ClosureFile,
        step: &Step,
        block_local: bool,
    ) -> DiagnosticResult<()> {
        if let StepKind::FuncDef {
            name,
            params,
            return_type,
            is_async,
            body,
            ..
        } = &step.kind
        {
            let key = (file.key.clone(), name.clone());
            if !self.harvest_first.contains_key(&key) {
                let info = self.make_func_info(
                    name,
                    params,
                    return_type,
                    *is_async,
                    body,
                    Some(file.key.as_str()),
                    def_site_from_step(step),
                    block_local,
                )?;
                self.harvest_first.insert(key, info);
            }
        }
        Ok(())
    }

    /// Live home-scope index for one leaf under its owner key.
    fn index_home_leaf(
        &mut self,
        owner: &str,
        module: Option<&str>,
        step: &Step,
        block_local: bool,
    ) -> DiagnosticResult<()> {
        if let StepKind::FuncDef {
            name,
            params,
            return_type,
            is_async,
            body,
            ..
        } = &step.kind
        {
            let info = self.make_func_info(
                name,
                params,
                return_type,
                *is_async,
                body,
                module,
                def_site_from_step(step),
                block_local,
            )?;
            self.home_funcs
                .entry((owner.to_string(), name.clone()))
                .or_default()
                .push((step.guard.clone(), info));
        }
        Ok(())
    }

    /// Harvest-only subtree walk: records first defs through dead
    /// blocks without indexing live homes.
    fn record_harvest_first_tree(
        &mut self,
        file: &super::import::ClosureFile,
        lowered: &[super::closure::LoweredStep],
        block_local: bool,
    ) -> DiagnosticResult<()> {
        for node in lowered {
            match node {
                super::closure::LoweredStep::Block { body, .. } => {
                    self.record_harvest_first_tree(file, body, true)?;
                }
                super::closure::LoweredStep::Leaf(step) => {
                    self.record_harvest_first(file, step, block_local)?;
                }
            }
        }
        Ok(())
    }

    /// File home-frame index over pre-folded blocks: every live leaf
    /// (including block-nested defs) indexes under the file key.
    /// Harvest first-defs record guard-blind before the dead skip,
    /// so dead targets fail loud like the runtime first match.
    fn collect_home_lowered(
        &mut self,
        file: &super::import::ClosureFile,
        lowered: &[super::closure::LoweredStep],
        block_local: bool,
    ) -> DiagnosticResult<()> {
        for node in lowered {
            match node {
                super::closure::LoweredStep::Block { body, guard, .. } => {
                    if guard
                        .as_ref()
                        .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                    {
                        self.record_harvest_first_tree(file, body, true)?;
                        continue;
                    }
                    self.collect_home_lowered(file, body, true)?;
                }
                super::closure::LoweredStep::Leaf(step) => {
                    self.record_harvest_first(file, step, block_local)?;
                    if matches!(classify_guard(step.guard.as_ref()), GuardClass::Dead) {
                        continue;
                    }
                    self.index_home_leaf(
                        file.key.as_str(),
                        Some(file.key.as_str()),
                        step,
                        block_local,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Entry home-frame index over pre-folded blocks: every live
    /// top-level `FUNC` (including block-nested defs, which the
    /// lowered walk surfaces as leaves) indexes under the entry unit
    /// key. Dead guards skip.
    fn collect_home_entry_lowered(
        &mut self,
        lowered: &[super::closure::LoweredStep],
        block_local: bool,
    ) -> DiagnosticResult<()> {
        for node in lowered {
            match node {
                super::closure::LoweredStep::Block { body, guard, .. } => {
                    if guard
                        .as_ref()
                        .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                    {
                        continue;
                    }
                    self.collect_home_entry_lowered(body, true)?;
                }
                super::closure::LoweredStep::Leaf(step) => {
                    if matches!(classify_guard(step.guard.as_ref()), GuardClass::Dead) {
                        continue;
                    }
                    self.index_home_leaf(super::import::ENTRY_UNIT, None, step, block_local)?;
                }
            }
        }
        Ok(())
    }

    fn collect_step(
        &mut self,
        step: &Step,
        module: Option<&str>,
        block_local: bool,
    ) -> DiagnosticResult<()> {
        if let StepKind::FuncDef {
            name,
            params,
            return_type,
            is_async,
            body,
            ..
        } = &step.kind
        {
            self.define_collected(
                name,
                vec![
                    name.clone(),
                    oxdock_parser::qualify(oxdock_parser::SCRIPT_MODULE_NAME, name),
                ],
                params,
                return_type,
                *is_async,
                body,
                module,
                def_site_from_step(step),
                block_local,
            )?;
            return Ok(());
        }
        // Single traversal owner: every nested body (conditional arms,
        // loops, `WithIo`, `Bind` captures, `Timeout` / `Fail` /
        // `Isolated` / `Remote` blocks, inline `Expr` blocks) routes
        // through `child_bodies`, so collection cannot drift from
        // expansion and import walks. `FuncDef` bodies stay above:
        // `define_collected` already walks them.
        for nested in super::import::child_bodies(&step.kind) {
            self.collect_owned(nested, module, true)?;
        }
        Ok(())
    }

    /// Collect one import site over pre-folded blocks (#115): every
    /// wanted *exported* live leaf registers under the site namespace.
    /// Block-nested defs surface as leaves through the lowered walk.
    /// Defined-ness rides the precomputed `gates` (same guard-blind
    /// coverage as the runtime raw scan); messages stay on the
    /// shared runtime-owned gate. Dead blocks and leaves skip like
    /// collection.
    fn collect_site_lowered(
        &mut self,
        site: &ClosureSite,
        file: &super::import::ClosureFile,
        lowered: &[super::closure::LoweredStep],
        gates: &SiteGateSets<'_>,
    ) -> DiagnosticResult<()> {
        let module = file.key.as_str();
        let alias = site.alias.as_deref();
        let func_names = site.func_names.as_deref();
        let type_names = site.type_names.as_deref();
        let func_exports = &file.exports.funcs;
        let file_path = file.path.as_str();
        if let Some(names) = func_names {
            // Harvest validity lives in `super::import::gate_harvested_name`
            // (single owner, shared with the runtime): export gate first,
            // then the defined check, so static and runtime fail
            // identically. This also fixes the old order here
            // (defined-first) to match every other site.
            for name in names {
                super::import::gate_harvested_name(&super::import::HarvestGateInput {
                    kind: ExportKind::Func,
                    exports: &file.exports,
                    name,
                    path: file_path,
                    defined: gates.funcs.contains(name),
                })?;
            }
        }
        if let Some(type_names) = type_names {
            for name in type_names {
                super::import::gate_harvested_name(&super::import::HarvestGateInput {
                    kind: ExportKind::Type,
                    exports: &file.exports,
                    name,
                    path: file_path,
                    defined: gates.aliases.iter().any(|(alias, _)| alias == name),
                })?;
            }
        }
        let func_exported: std::collections::HashSet<&str> =
            func_exports.iter().map(|e| e.as_str()).collect();
        self.collect_site_leaves_lowered(site, file, lowered, &func_exported, false)?;
        // Harvests never execute the file body: any wanted function
        // that observes module state has nothing to read, so fail the
        // site with the fix attached. Keys are canonical (defining
        // file, never importer alias).
        if let Some(names) = func_names {
            for name in names {
                let key = match alias {
                    Some(_) => super::native::file_func_key(module, name),
                    None => name.clone(),
                };
                if self.func_touches_module(&key)? {
                    return Err(check_diag::import_stateful_harvest(file_path, name));
                }
            }
        }
        Ok(())
    }

    /// Leaf walk behind `collect_site_lowered`: block recursion plus
    /// per-leaf exported/wanted registration. Single owner so live
    /// and nested defs cannot drift.
    fn collect_site_leaves_lowered(
        &mut self,
        site: &ClosureSite,
        file: &super::import::ClosureFile,
        lowered: &[super::closure::LoweredStep],
        func_exported: &std::collections::HashSet<&str>,
        block_local: bool,
    ) -> DiagnosticResult<()> {
        let module = file.key.as_str();
        let alias = site.alias.as_deref();
        let func_names = site.func_names.as_deref();
        for node in lowered {
            match node {
                super::closure::LoweredStep::Block { body, guard, .. } => {
                    if guard
                        .as_ref()
                        .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                    {
                        continue;
                    }
                    self.collect_site_leaves_lowered(site, file, body, func_exported, true)?;
                }
                super::closure::LoweredStep::Leaf(step) => {
                    if matches!(classify_guard(step.guard.as_ref()), GuardClass::Dead) {
                        continue;
                    }
                    if let StepKind::FuncDef {
                        name,
                        params,
                        return_type,
                        is_async,
                        body,
                        ..
                    } = &step.kind
                    {
                        if !func_exported.contains(name.as_str()) {
                            continue;
                        }
                        if let Some(names) = func_names
                            && !names.iter().any(|n| n == name)
                        {
                            continue;
                        }
                        match alias {
                            Some(_) => {
                                // Canonical file key, never the importer alias:
                                // independent units reuse local aliases without
                                // colliding; resolution maps each unit's alias to
                                // this key through its own targets.
                                self.define_collected(
                                    name,
                                    vec![super::native::file_func_key(module, name)],
                                    params,
                                    return_type,
                                    *is_async,
                                    body,
                                    Some(module),
                                    def_site_from_step(step),
                                    block_local,
                                )?;
                            }
                            None => {
                                self.define_collected(
                                    name,
                                    vec![
                                        name.clone(),
                                        oxdock_parser::qualify(
                                            oxdock_parser::SCRIPT_MODULE_NAME,
                                            name,
                                        ),
                                    ],
                                    params,
                                    return_type,
                                    *is_async,
                                    body,
                                    Some(module),
                                    def_site_from_step(step),
                                    block_local,
                                )?;
                            }
                        }
                    } else {
                        // Control-flow bodies can nest definitions; collect
                        // those under the same module owner.
                        self.collect_step(step, Some(module), block_local)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Check an imported file over pre-folded blocks (#115):
    /// function-like, so `RETURN` is the value channel back and
    /// falling off the end yields `""`. Block frames push and pop
    /// like execution, so block-local bindings never leak.
    fn check_import_body_lowered(
        &mut self,
        label: &str,
        lowered: &[super::closure::LoweredStep],
        module: Option<&str>,
    ) -> DiagnosticResult<()> {
        let unit = super::import::unit_key(module).to_string();
        let saved_unit = std::mem::replace(&mut self.active_unit, unit);
        let outcome: DiagnosticResult<()> = (|| {
            let mut env = Env::one_frame(Vec::new());
            if let Some(module) = module {
                let mut lets: HashMap<String, Vec<Binding>> = HashMap::new();
                for entry in self.module_lets.get(module).cloned().unwrap_or_default() {
                    lets.entry(entry.name).or_default().push(Binding {
                        declared_tag: entry.tag.clone(),
                        tag: entry.tag,
                        guard: entry.guard,
                        is_const: entry.is_const,
                    });
                }
                env.module = Some(ModuleScope {
                    key: module.to_string(),
                    lets,
                    touched: std::rc::Rc::new(std::cell::Cell::new(false)),
                });
            }
            let scope = Scope {
                label,
                ret: RetCtx::Func(KEYWORD_IMPORT.to_string()),
                loops: 0,
                switches: 0,
                site: None,
                pos: DefSite::unknown(),
                idx: 0,
            };
            let mut visible = 0usize;
            let out = self.walk_body_lowered(lowered, &mut env, &scope, 0, &mut visible)?;
            let _ = out;
            Ok(())
        })();
        self.active_unit = saved_unit;
        outcome
    }

    /// Lowered top-level check: walks pre-folded blocks through
    /// `walk_body_lowered`, so block-scoped frames push and pop
    /// exactly like execution. Bare markers never shift numbering.
    fn check_top_level_lowered(
        &mut self,
        lowered: &[super::closure::LoweredStep],
    ) -> DiagnosticResult<()> {
        let mut env = Env::one_frame(Vec::new());
        let scope = Scope {
            label: "top level",
            ret: RetCtx::Top,
            loops: 0,
            switches: 0,
            site: None,
            pos: DefSite::unknown(),
            idx: 0,
        };
        let mut visible = 0usize;
        let out = self.walk_body_lowered(lowered, &mut env, &scope, 0, &mut visible)?;
        let _ = out;
        Ok(())
    }

    /// Phase B: inferred return type of one script function,
    /// memoized. Delegates to [`Self::func_return_owned`], the single
    /// owner of inference, after resolving the collected definition.
    /// A key absent from the collected functions (single-file probes
    /// with no closure view) stays `ANY`: the parse-time gate owns
    /// unknown-name errors there, not this pass.
    fn func_return(&mut self, key: &str, depth: usize) -> DiagnosticResult<StaticTy> {
        let info = self.funcs.get(key).cloned();
        let Some(info) = info else {
            return Ok(StaticTy::Ty(TypeTag::Any));
        };
        if let Some(known) = self.inferred.get(&(key.to_string(), info.site)) {
            return Ok(known.clone());
        }
        self.func_return_owned(&info, key, depth)
    }

    /// Check one function body: terminal unification, MissingReturn,
    /// `VOID` classification. Module-owned bodies resolve against the
    /// owning file's top-level `LET`s beneath the params, mirroring
    /// the runtime shared store.
    fn check_function_body(
        &mut self,
        key: &str,
        info: &FuncInfo,
        depth: usize,
    ) -> DiagnosticResult<StaticTy> {
        self.check_function_body_probed(key, info, depth, None, true)
    }

    /// Same, with an optional touch probe: when present, any read of a
    /// module-shared binding sets it, so harvest callers can reject
    /// state-dependent functions. The probe `Rc` is shared across env
    /// forks, so touches on discarded conditional paths still count.
    /// Touch probes (harvest statefulness gates) walk only for
    /// reads: return-type enforcement belongs to the dedicated
    /// passes (the static pre-pass with full nested-import
    /// knowledge; the runtime single-file validation for direct API
    /// use), so a probe with a nested-unknown callee must not
    /// false-positive here. Pass `enforce_types: false` from the
    /// touch probes, `true` everywhere else.
    fn check_function_body_probed(
        &mut self,
        key: &str,
        info: &FuncInfo,
        depth: usize,
        probe: Option<std::rc::Rc<std::cell::Cell<bool>>>,
        enforce_types: bool,
    ) -> DiagnosticResult<StaticTy> {
        if depth > MAX_STATIC_DEPTH {
            return Err(check_diag::check_depth_function(key));
        }
        let mut env = Env::one_frame(info.params.clone());
        if let Some(module) = info.module.as_deref() {
            let touched = probe.unwrap_or_default();
            env.module = Some(ModuleScope {
                key: module.to_string(),
                lets: seed_map(
                    self.module_lets
                        .get(module)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]),
                ),
                touched,
            });
            // The file's prelude union seeds the body: a module
            // function sees its own file's top-level declarations,
            // never the importer's. Execution matches: module calls
            // run isolated (seed plus init contributions), so the gate
            // here approves exactly what the runtime will provide.
            if let Some(union) = self.module_env_unions.get(module) {
                for name in union {
                    env.declare_env(name.clone());
                }
            }
        } else {
            // Entry functions observe params plus the file's top-level
            // `CONST`s declared before their earliest reachable call
            // (#318): immutable file state is visible by scope, while
            // mutable state crosses only as explicit arguments. Seeds
            // sit beneath the params frame, so param shadowing and the
            // const gate ride the existing frame walk with no special
            // cases. Uncalled bodies keep the full union (dead code
            // stays lenient). The runtime seeds the same view from the
            // caller bottom const frame; keep the two in lockstep.
            let scoped = self
                .entry_let_scopes
                .get(&FuncSite::new(info.name.clone(), info.site));
            let source: &[GuardedLet] = match scoped {
                Some(scope) => scope,
                None => &self.entry_lets,
            };
            let seeds: Vec<GuardedLet> = source.iter().filter(|b| b.is_const).cloned().collect();
            if !seeds.is_empty() {
                env.frames.insert(0, seed_map(&seeds));
                env.env_frames.insert(0, HashSet::new());
                env.func_frames.insert(0, HashMap::new());
                env.import_frames.insert(0, HashMap::new());
            }
            for name in &self.entry_env_union {
                env.declare_env(name.clone());
            }
        }
        let scope = Scope {
            label: key,
            ret: RetCtx::Func(key.to_string()),
            loops: 0,
            switches: 0,
            site: None,
            pos: DefSite::unknown(),
            idx: 0,
        };
        // Function-local imports scope to this body (mirroring the
        // runtime dynamic extent): swap in the body's overlay,
        // restoring the unit sets afterward on every path. Type
        // resolution also scopes to the owning unit so unimported
        // qualified names fail per body, never via caller globals.
        // Bare harvests seed from call-site visibility: entry
        // functions observe only unit-top harvests executed before
        // their earliest reachable call (mirroring runtime execution
        // order, like `entry_let_scopes`); uncalled bodies and
        // single-file probes keep the full union (dead code stays
        // lenient). Calls from outside observe the whole file (init
        // already ran), so missing entries fall back to the full
        // union. No per-definition seed: collection and walk agree
        // by construction, precision lives only in the earliest-call
        // scopes above. The body's
        // own harvests accumulate in walk order on top of this seed.
        // Sibling-local harvests never leak (mirroring the runtime
        // call floor), and block-local harvests never seed functions.
        // Nested definitions inherit the enclosing truncation: the stack
        // top holds the outer's seeded unit-top set, so a nested body
        // called via its outer before an `IMPORT` observes only
        // pre-call harvests instead of resetting to the full union.
        let unit = super::import::unit_key(info.module.as_deref());
        let mut own_shapes: Option<HashMap<String, Option<TypeTag>>> = None;
        if info.module.is_none() {
            if let Some(scoped) = self
                .entry_harvest_scopes
                .get(&FuncSite::new(info.name.clone(), info.site))
            {
                own_shapes = Some(self.harvest_shapes_for_names(scoped));
            } else if let Some(top) = self.top_harvests.get(unit) {
                own_shapes = Some(self.harvest_shapes_for_names(top));
            }
        } else if let Some(scoped) = self.file_harvest_scopes.get(&UnitFuncSite::new(
            unit.to_string(),
            info.name.clone(),
            info.site,
        )) {
            // Called during the file's own init: observe only
            // harvests executed before the earliest in-file call.
            own_shapes = Some(self.harvest_shapes_for_names(scoped));
        } else if let Some(top) = self.top_harvests.get(unit) {
            own_shapes = Some(self.harvest_shapes_for_names(top));
        }
        let mut pushed_harvest = false;
        if let Some(mut shapes) = own_shapes {
            // Narrow by the enclosing function when nested: never widen
            // beyond what the outer observes at its call site.
            if let Some(parent) = self.func_harvest_stack.last() {
                shapes.retain(|k, _| parent.contains_key(k));
                // Preserve parent shapes for retained names so the nested
                // view matches the outer exactly (same origin source).
                for (k, v) in parent.iter() {
                    if shapes.contains_key(k) {
                        shapes.insert(k.clone(), v.clone());
                    }
                }
            }
            let pushed = shapes.clone();
            env.seed_full_harvests(&shapes);
            self.func_harvest_stack.push(pushed);
            pushed_harvest = true;
        }
        let saved_unit = std::mem::replace(&mut self.active_unit, unit.to_string());
        let overlay = self
            .body_scopes
            .get(&UnitFuncSite::new(
                unit.to_string(),
                info.name.clone(),
                info.site,
            ))
            .cloned();
        let saved = overlay.map(|targets| std::mem::replace(&mut self.alias_targets, targets));
        // A callee body never inherits a caller's shell gate:
        // bodies check under ordinary expansion (their own `RUN`
        // steps set the gate again), mirroring the runtime reset
        // in `execute_call_entry`.
        let saved_run_arg = self.in_run_shell_arg;
        self.in_run_shell_arg = false;
        let out = self.walk_body_steps(&info.body, &mut env, &scope, depth + 1);
        self.in_run_shell_arg = saved_run_arg;
        if pushed_harvest {
            let _ = self.func_harvest_stack.pop();
        }
        if let Some(targets) = saved {
            self.alias_targets = targets;
        }
        self.active_unit = saved_unit;
        let out = out?;
        if !enforce_types {
            // Touch probe: reads are recorded in the module scope
            // above; return-type enforcement lives in the dedicated
            // passes, which have the nested knowledge this walk lacks.
            return Ok(StaticTy::Ty(TypeTag::Any));
        }
        let declared = &info.declared;
        let is_void = matches!(declared, TypeTag::Void);
        if info.is_async && !matches!(declared, TypeTag::Handle | TypeTag::HandleOf(_)) {
            return Err(check_diag::check_async_decl_not_handle(key, declared));
        }
        if out.has_return && out.falls_through && !is_void {
            return Err(check_diag::check_func_fallthrough(key, declared));
        }
        if !out.has_return {
            if is_void {
                return Ok(declared_return_ty(declared));
            }
            return Err(check_diag::check_func_no_return(key, declared));
        }
        if out.bare_return && !is_void {
            return Err(check_diag::check_func_bare_return(key, declared));
        }
        if is_void {
            if let Some(yielded) = out.types.first() {
                return Err(check_diag::check_func_void_yield(
                    key,
                    yielded.site,
                    &yielded.tag,
                ));
            }
            return Ok(declared_return_ty(declared));
        }
        if out.types.is_empty() {
            return Err(check_diag::check_func_no_value_return(key, declared));
        }
        // RETURN admission is the shared owner under the
        // TextNormalizing policy: structural identity plus the
        // STRING/PATH ops the runtime return exit applies. Other
        // scalar conversions stay at binds and arguments.
        for yielded in &out.types {
            if !can_coerce_static(&yielded.tag, declared, CoercionPolicy::TextNormalizing) {
                return Err(check_diag::check_func_return_mismatch(
                    key,
                    declared,
                    yielded.site,
                    &yielded.tag,
                ));
            }
        }
        Ok(declared_return_ty(declared))
    }

    /// Walk one body sequentially. A conditionally-guarded step keeps
    /// its returns and types but never terminates the walk: the path
    /// passes through it. Branches and loops fork the environment and
    /// discard it (arm and loop declarations are scope-local at
    /// runtime); `$var = <expr>` reassignment cannot change types (runtime
    /// coerces), so no merge is needed — discarding is exact.
    /// Single leaf owner behind every body walk:
    /// site conjunction, guard-env gating, classification, and the
    /// `walk_step` dispatch live here, so nested and top-level walks
    /// cannot drift. Returns true when the walk terminates here.
    #[allow(clippy::too_many_arguments)]
    fn walk_checked_leaf(
        &mut self,
        step: &Step,
        env: &mut Env,
        scope: &Scope,
        depth: usize,
        visible_idx: usize,
        out: &mut WalkOut,
    ) -> DiagnosticResult<bool> {
        let site = match (&scope.site, &step.guard) {
            (None, None) => None,
            (Some(rule), None) | (None, Some(rule)) => Some(rule.clone()),
            (Some(outer), Some(own)) => Some(GuardExpr::all(vec![outer.clone(), own.clone()])),
        };
        let scoped = Scope {
            label: scope.label,
            ret: scope.ret.clone(),
            loops: scope.loops,
            switches: scope.switches,
            site,
            pos: def_site_from_step(step),
            idx: visible_idx,
        };
        let scope = &scoped;
        if let Some(guard) = step.guard.as_ref()
            && !matches!(classify_guard(Some(guard)), GuardClass::Dead)
        {
            let mut names = Vec::new();
            oxdock_parser::guard_env_names(guard, &mut names);
            for name in names {
                self.check_env_name(env, name, "env:", scope)?;
            }
        }
        match classify_guard(step.guard.as_ref()) {
            GuardClass::Dead => Ok(false),
            GuardClass::Conditional => {
                let inner = self.walk_step(step, env, scope, visible_idx, depth)?;
                out.has_return |= inner.has_return;
                out.bare_return |= inner.bare_return;
                out.types.extend(inner.types);
                Ok(false)
            }
            GuardClass::Unconditional => {
                let inner = self.walk_step(step, env, scope, visible_idx, depth)?;
                out.has_return |= inner.has_return;
                out.bare_return |= inner.bare_return;
                out.types.extend(inner.types);
                if !inner.falls_through {
                    out.falls_through = false;
                    return Ok(true);
                }
                Ok(false)
            }
        }
    }

    /// Count visible top-level leaves under folded blocks: bare module
    /// markers never count, so dead-block skips advance numbering
    /// exactly like the live walk.
    fn visible_leaves_in_lowered(lowered: &[super::closure::LoweredStep]) -> usize {
        let mut count = 0usize;
        for node in lowered {
            match node {
                super::closure::LoweredStep::Block { body, .. } => {
                    count += Self::visible_leaves_in_lowered(body);
                }
                super::closure::LoweredStep::Leaf(step) => {
                    if step.kind.bare_module_marker().is_none() {
                        count += 1;
                    }
                }
            }
        }
        count
    }

    /// Folded body walk: one `push_frame` per `Block`, which is the
    /// same count execution pushes (`lower_blocks` nests one `Block`
    /// per scope level; the bound walker pushes once per level).
    /// Frame mechanics stay owned by `Env::push_frame`, leaves by the
    /// shared `walk_checked_leaf`, so neither is restated here. Dead
    /// blocks advance visible numbering and contribute nothing; dead
    /// leaves skip dispatch exactly like live-walk dead guards.
    fn walk_body_lowered(
        &mut self,
        lowered: &[super::closure::LoweredStep],
        env: &mut Env,
        scope: &Scope,
        depth: usize,
        visible: &mut usize,
    ) -> DiagnosticResult<WalkOut> {
        if depth > MAX_STATIC_DEPTH {
            return Err(check_diag::check_depth_scope(scope.label));
        }
        let base_frames = env.frames.len();
        let base_env_frames = env.env_frames.len();
        let base_func_frames = env.func_frames.len();
        let base_import_frames = env.import_frames.len();
        let base_harvest_frames = env.harvest_frames.len();
        let mut out = WalkOut {
            falls_through: true,
            has_return: false,
            bare_return: false,
            types: Vec::new(),
        };
        for node in lowered {
            match node {
                super::closure::LoweredStep::Block {
                    body,
                    guard,
                    site: block_site,
                } => {
                    if guard
                        .as_ref()
                        .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                    {
                        *visible += Self::visible_leaves_in_lowered(body);
                        continue;
                    }
                    let site = match (&scope.site, guard) {
                        (None, None) => None,
                        (Some(rule), None) | (None, Some(rule)) => Some(rule.clone()),
                        (Some(outer), Some(own)) => {
                            Some(GuardExpr::all(vec![outer.clone(), own.clone()]))
                        }
                    };
                    if let Some(block_guard) = guard.as_ref()
                        && oxdock_parser::guard_satisfiable(block_guard)
                    {
                        let mut names = Vec::new();
                        oxdock_parser::guard_env_names(block_guard, &mut names);
                        let probe = Scope {
                            label: scope.label,
                            ret: scope.ret.clone(),
                            loops: scope.loops,
                            switches: scope.switches,
                            site: site.clone(),
                            pos: *block_site,
                            idx: scope.idx,
                        };
                        for name in names {
                            self.check_env_name(env, name, "env:", &probe)?;
                        }
                    }
                    env.push_frame();
                    let inner_scope = Scope {
                        label: scope.label,
                        ret: scope.ret.clone(),
                        loops: scope.loops,
                        switches: scope.switches,
                        site,
                        pos: scope.pos,
                        idx: scope.idx,
                    };
                    let inner =
                        self.walk_body_lowered(body, env, &inner_scope, depth + 1, visible)?;
                    out.has_return |= inner.has_return;
                    out.bare_return |= inner.bare_return;
                    out.types.extend(inner.types);
                    // The pushed frame always pops, even on terminal
                    // blocks, or the bindings leak onto the caller.
                    if env.frames.len() > base_frames {
                        env.frames.pop();
                    }
                    if env.env_frames.len() > base_env_frames {
                        env.env_frames.pop();
                    }
                    if env.func_frames.len() > base_func_frames {
                        env.func_frames.pop();
                    }
                    if env.import_frames.len() > base_import_frames {
                        env.import_frames.pop();
                    }
                    if env.harvest_frames.len() > base_harvest_frames {
                        env.harvest_frames.pop();
                    }
                    // A conditional block never terminates the enclosing
                    // walk: some path passes through it. Only an
                    // unconditional terminal block ends the walk, exactly
                    // like leaf guard semantics.
                    if !inner.falls_through
                        && matches!(classify_guard(guard.as_ref()), GuardClass::Unconditional)
                    {
                        out.falls_through = false;
                        return Ok(out);
                    }
                }
                super::closure::LoweredStep::Leaf(step) => {
                    self.visits += 1;
                    let bare = step.kind.bare_module_marker().is_some();
                    let visible_idx = if bare {
                        visible.saturating_sub(1)
                    } else {
                        *visible
                    };
                    if self.walk_checked_leaf(step, env, scope, depth, visible_idx, &mut out)? {
                        return Ok(out);
                    }
                    if !bare {
                        *visible += 1;
                    }
                }
            }
        }
        Ok(out)
    }
    /// Raw-slice entry behind every nested-body walk: fold once via
    /// `lower_blocks`, then walk the folded tree with a fresh visible
    /// counter (step numbering restarts per body, exactly like
    /// top-level numbering). Single owner so no caller re-reads
    /// `scope_enter` / `scope_exit`.
    fn walk_body_steps(
        &mut self,
        steps: &[Step],
        env: &mut Env,
        scope: &Scope,
        depth: usize,
    ) -> DiagnosticResult<WalkOut> {
        let lowered = super::closure::lower_blocks(steps);
        let mut visible = 0usize;
        self.walk_body_lowered(&lowered, env, scope, depth, &mut visible)
    }

    /// Walk a single live step. The returned `falls_through` is
    /// relative to the step alone; the caller applies guard semantics.
    /// Shared `LET`/`CONST $var: TYPE = <expr>` check: infer, reject
    /// `VOID`, resolve and validate the tag, then declare (`CONST`
    /// via `declare_const`). Everything but the declaration is
    /// family-independent, so the two arms cannot drift.
    #[allow(clippy::too_many_arguments)]
    fn check_plain_rhs(
        &mut self,
        expr: &Expr,
        env: &mut Env,
        scope: &Scope,
        idx: usize,
        depth: usize,
        var: &str,
        tag: &TypeTag,
    ) -> DiagnosticResult<()> {
        let rhs = self.infer_expr(expr, env, scope, idx, depth + 1)?;
        if matches!(rhs, StaticTy::Void) {
            return Err(check_diag::check_void_block_bind(idx + 1, var));
        }
        // Static counterpart of runtime `coerce_value`: fail where
        // coercion provably fails (wrong member, missing required
        // field, extra key). `ANY` defers to the runtime walk, and
        // `ANY` declarations accept everything. Actual unions check
        // inside `check_arg` (every member must coerce, diagnostics
        // naming the full union); only the narrow mirror-stream
        // `STRING|PIPE` pair admits existentially here, matching the
        // runtime stream coercion.
        self.check_value_against(tag, rhs, &step_ctx(scope.idx))?;
        Ok(())
    }

    /// Check an inferred value against a declared tag: the single
    /// owner behind `LET`/`CONST` bindings and `$var = <expr>`
    /// reassignment, so the two can never drift. `ANY` on either
    /// side defers; the exact `STRING|PIPE` mirror-stream pair
    /// admits existentially; everything else routes through
    /// `check_arg` (unions included, naming the full union).
    fn check_value_against(
        &mut self,
        tag: &TypeTag,
        rhs: StaticTy,
        ctx: &str,
    ) -> DiagnosticResult<()> {
        if let StaticTy::Ty(actual) = &rhs {
            if matches!(actual, TypeTag::Any) || matches!(tag, TypeTag::Any) {
                return Ok(());
            }
            if let TypeTag::Union(_, members) = actual {
                let is_stream_pair = matches!(tag, TypeTag::String | TypeTag::Pipe)
                    && members.len() == 2
                    && members.iter().any(|m| matches!(m, TypeTag::String))
                    && members.iter().any(|m| matches!(m, TypeTag::Pipe));
                if is_stream_pair {
                    return Ok(());
                }
            }
            self.check_arg(tag, rhs, ctx)?;
        }
        Ok(())
    }

    /// Shared capture check (`LET`/`CONST $var: TYPE = <command>`):
    /// the captured command checks first, the yield must coerce to
    /// the pre-resolved tag. The caller owns tag resolution and the
    /// final declaration. `is_const` selects the diagnostic word.
    #[allow(clippy::too_many_arguments)]
    fn check_capture_rhs(
        &mut self,
        var: &str,
        tag: &TypeTag,
        cmd: &StepKind,
        env: &mut Env,
        scope: &Scope,
        step: &Step,
        idx: usize,
        depth: usize,
        is_const: bool,
    ) -> DiagnosticResult<()> {
        // The captured command runs first at runtime, so its
        // expressions check before the declaration lands.
        self.walk_wrapped(step, cmd, env, scope, idx, depth + 1)?;
        // Yield check mirroring runtime assign_capture (see
        // capture_yield): without it a TIMEOUT-wrapped (or any
        // non-call) command sails through with an incompatible
        // declaration and fails only at runtime coercion.
        if let Some(yield_tag) = self.capture_yield(cmd, env, scope.site.as_ref(), depth)?
            && self
                .check_arg(tag, StaticTy::Ty(yield_tag.clone()), &step_ctx(scope.idx))
                .is_err()
        {
            let kw = if is_const { KEYWORD_CONST } else { KEYWORD_LET };
            return Err(check_diag::check_capture_mismatch(
                idx + 1,
                kw,
                &clean_var(var),
                &yield_tag,
                tag,
            ));
        }
        Ok(())
    }

    /// Shared `AWAIT` capture check: the handle resolves before the
    /// output declares and the payload must fit the pre-resolved tag.
    /// The caller owns tag resolution and the final declaration.
    #[allow(clippy::too_many_arguments)]
    fn check_await_rhs(
        &mut self,
        out_var: &str,
        tag: &TypeTag,
        task_var: &str,
        env: &mut Env,
        scope: &Scope,
        idx: usize,
    ) -> DiagnosticResult<()> {
        // The handle resolves before the output declares.
        let key = clean_var(task_var);
        let handle_tag =
            check_var_binding_access(env, &key, scope.site.as_ref(), &step_prefix(scope.idx))?;
        let payload = match handle_tag {
            TypeTag::Handle => TypeTag::Any,
            TypeTag::HandleOf(inner) => (*inner).clone(),
            other => {
                return Err(check_diag::check_await_not_handle(
                    idx + 1,
                    &clean_var(task_var),
                    &other,
                ));
            }
        };
        if matches!(payload, TypeTag::Void) {
            return Err(check_diag::check_await_void_payload(
                idx + 1,
                &clean_var(task_var),
                &clean_var(out_var),
            ));
        }
        // AWAIT binds like `LET` (`check_value_against` is the single
        // bind owner): the declared tag must accept the task
        // payload top-down, coercible pairs included, `ANY`
        // deferring to the runtime bind coercion.
        if self
            .check_value_against(tag, StaticTy::Ty(payload.clone()), &step_ctx(scope.idx))
            .is_err()
        {
            return Err(check_diag::check_await_yield_mismatch(
                idx + 1,
                &clean_var(task_var),
                &payload,
                &clean_var(out_var),
                tag,
            ));
        }
        Ok(())
    }

    /// Shared `ASYNC` binding check: the body walks in a forked task
    /// scope and the pre-resolved tag must be `HANDLE`-headed and fit
    /// the task's returns. The caller owns tag resolution and the
    /// final declaration.
    #[allow(clippy::too_many_arguments)]
    fn check_async_rhs(
        &mut self,
        var: &str,
        tag: &TypeTag,
        body: &[Step],
        env: &mut Env,
        scope: &Scope,
        idx: usize,
        depth: usize,
    ) -> DiagnosticResult<()> {
        // Bodies publish through `AWAIT`; returns belong to the task,
        // never the enclosing function. Every ASYNC position is HANDLE-headed.
        let mut fork = env.fork();
        let task = Scope {
            label: scope.label,
            ret: RetCtx::AsyncValue,
            loops: 0,
            switches: 0,
            site: scope.site.clone(),
            pos: scope.pos,
            idx: scope.idx,
        };
        let inner = self.walk_body_steps(body, &mut fork, &task, depth + 1)?;
        // HANDLE-headed first (the async rule owns that
        // message), then the shared position rule for nested
        // VOID (HANDLE<LIST<VOID>> and friends).
        let payload = match &tag {
            TypeTag::Handle => TypeTag::Any,
            TypeTag::HandleOf(inner_tag) => (**inner_tag).clone(),
            _ => {
                return Err(check_diag::check_async_not_handle(
                    idx + 1,
                    &clean_var(var),
                    tag,
                ));
            }
        };
        if inner.bare_return && !matches!(payload, TypeTag::Void) {
            return Err(check_diag::check_async_bare_return(
                idx + 1,
                &clean_var(var),
                tag,
            ));
        }
        if matches!(payload, TypeTag::Void) {
            if let Some(yielded) = inner.types.first() {
                return Err(check_diag::check_async_void_yield(
                    idx + 1,
                    yielded.site,
                    &yielded.tag,
                ));
            }
        } else if inner.types.is_empty() {
            if !matches!(payload, TypeTag::Any) {
                return Err(check_diag::check_async_no_return(
                    idx + 1,
                    &clean_var(var),
                    tag,
                ));
            }
        } else {
            for yielded in &inner.types {
                // Task `RETURN` admits exactly like `FUNC` `RETURN`:
                // identity plus `STRING`/`PATH` normalization, which
                // the worker applies at the task exit before storing
                // the value (see `assign_async_with`).
                if !can_coerce_static(&yielded.tag, &payload, CoercionPolicy::TextNormalizing) {
                    return Err(check_diag::check_async_return_mismatch(
                        idx + 1,
                        &clean_var(var),
                        tag,
                        yielded.site,
                        &yielded.tag,
                    ));
                }
            }
        }
        Ok(())
    }

    /// Unit-top targets layered with the walk's block imports
    /// (outer-to-inner): what every qualified read in this scope
    /// resolves against. Single owner for the merge, so call
    /// resolution, const reads, and template gates cannot disagree.
    /// Exact duplicate pairs collapse (a top-level import also
    /// appends when the walk visits it); overlapping guards stay
    /// distinct so ambiguity still fires across files.
    fn effective_alias_targets(&self, env: &Env) -> super::native::AliasTargets {
        let mut out = self.alias_targets.clone();
        for (alias, targets) in env.visible_imports() {
            let entry = out.entry(alias).or_default();
            for target in targets {
                if !entry.contains(&target) {
                    entry.push(target);
                }
            }
        }
        out
    }

    /// Record one `IMPORT` step into the walk's innermost lexical
    /// frame: block imports resolve for the rest of their block, then
    /// unwind with it. Top-level imports land in the unit frame and
    /// persist for the unit. Resolution shares the collection phase's
    /// `resolve_static_top_level` rule, so both agree file for file.
    /// Without a resolution context (single-file validation) records
    /// nothing: reads stay lenient instead of failing resolution.
    fn record_walk_import(
        &mut self,
        alias: &str,
        path: &str,
        guard: Option<&GuardExpr>,
        env: &mut Env,
        allowed: Option<Vec<String>>,
    ) {
        let Some(rctx) = &self.import_ctx else {
            return;
        };
        let defining = super::import::resolve_static_top_level(
            rctx.parent,
            rctx.dir,
            rctx.files,
            path,
            rctx.is_entry,
        );
        let host = if defining.is_none() {
            Some(path.to_string())
        } else {
            None
        };
        let allowed = if host.is_some() { allowed } else { None };
        env.append_import_target(alias.to_string(), defining, host, guard.cloned(), allowed);
    }

    fn walk_step(
        &mut self,
        step: &Step,
        env: &mut Env,
        scope: &Scope,
        idx: usize,
        depth: usize,
    ) -> DiagnosticResult<WalkOut> {
        let live = WalkOut {
            falls_through: true,
            has_return: false,
            bare_return: false,
            types: Vec::new(),
        };
        // Single payload owner (`StepKind::as_import`, shared with
        // the pre-pass record path and dispatch): the `ImportFile` /
        // `ImportFuncs` match lives once in the parser, so the static
        // walk never restates the discriminant to read payloads.
        // `Full` scopes like a file import; `Harvest` scopes an
        // aliased harvest, self-records a bare module marker, and
        // accumulates bare `TYPE` harvests. Exhaustive with no
        // wildcard and zero `unreachable!()`: a future import shape
        // fails compilation at this match.
        if let Some(import) = step.kind.as_import() {
            self.check_step_args(&step.kind, env, scope, idx, depth)?;
            match import {
                oxdock_parser::StepImport::Full { path, alias } => {
                    // Block-scoped linkage: the import resolves here
                    // (in execution order) and unwinds with the
                    // enclosing frame, instead of leaking into the
                    // unit table.
                    self.record_walk_import(alias, path, step.guard.as_ref(), env, None);
                }
                oxdock_parser::StepImport::Harvest {
                    path,
                    alias,
                    type_names,
                    ..
                } => {
                    // Aliased harvests scope like file imports; bare
                    // module markers (`IMPORT [TEST]`) self-record
                    // `TEST -> host TEST` so host-type gating sees them.
                    // Bare `TYPE` harvests accumulate into the walk's
                    // harvest frames in execution order (file and host
                    // alike), so a use before its `IMPORT` finds nothing
                    // visible and fails closed; the frozen table behind
                    // the gate still validates every name unit-wide.
                    if let Some(alias) = alias {
                        let allowed = if type_names.is_empty() {
                            None
                        } else {
                            Some(type_names.to_vec())
                        };
                        self.record_walk_import(alias, path, step.guard.as_ref(), env, allowed);
                    } else if super::closure::ImportDirective::host_module(&step.kind).is_some()
                        && self.exec.module_table.modules.contains_key(path)
                    {
                        // Bare marker binds host-directly without file
                        // resolution: a sibling file named like the host
                        // must never hijack `IMPORT [TEST]` here, mirroring
                        // runtime and `unit_imports`. Single shape owner:
                        // `host_module` (via parser `bare_module_marker`)
                        // decides the marker shape, so the walk cannot
                        // disagree with lowering on what counts.
                        env.append_import_target(
                            path.to_string(),
                            None,
                            Some(path.to_string()),
                            step.guard.clone(),
                            None,
                        );
                    }
                    if oxdock_parser::is_bare_type_harvest_parts(alias, type_names) {
                        for name in type_names {
                            // Per-scope shape: defining-namespace tag for
                            // this branch, so `IF`/`ELSE` siblings reuse
                            // one bare name with distinct shapes. Same-block
                            // distinct shapes fail closed in `append_harvest`
                            // (like the runtime scope-frame collision);
                            // disjoint siblings never meet (forks discard).
                            // `None` (builtins, single-file unknowns) gates
                            // the name and falls back to the frozen table
                            // and builtin branches.
                            let tag = self.static_harvest_shape(path, name);
                            env.append_harvest(name.clone(), tag, path)?;
                        }
                    }
                }
            }
            return Ok(live);
        }
        match &step.kind {
            StepKind::Return { expr, is_bare } => {
                match &scope.ret {
                    RetCtx::Func(_) | RetCtx::Block | RetCtx::AsyncValue => {}
                    RetCtx::Top => {
                        return Err(check_diag::check_return_outside(idx + 1));
                    }
                    RetCtx::AsyncStmt => {
                        return Err(check_diag::check_return_crosses_async(idx + 1));
                    }
                }
                // Bare RETURN is the void exit, never a value. It marks the
                // path as returning without contributing a value type.
                if *is_bare {
                    let mut out = live;
                    out.has_return = true;
                    out.falls_through = false;
                    out.bare_return = true;
                    return Ok(out);
                }
                let ty = self.infer_expr(expr, env, scope, idx, depth + 1)?;
                let mut out = live;
                out.has_return = true;
                out.falls_through = false;
                if let StaticTy::Ty(tag) = ty {
                    out.types.push(YieldedTy {
                        tag,
                        site: scope.pos,
                    });
                }
                Ok(out)
            }
            StepKind::Break => self.walk_break(KEYWORD_BREAK, scope, idx),
            StepKind::Continue => self.walk_break(KEYWORD_CONTINUE, scope, idx),
            StepKind::Exit(_) => {
                self.check_step_args(&step.kind, env, scope, idx, depth)?;
                Ok(WalkOut {
                    falls_through: false,
                    has_return: false,
                    bare_return: false,
                    types: Vec::new(),
                })
            }
            StepKind::If {
                cond,
                then_body,
                else_ifs,
                else_body,
            } => {
                let cond_ty = self.infer_expr(cond, env, scope, idx, depth + 1)?;
                truthy_rule(
                    cond_ty,
                    Some(&format!("step {}", idx + 1)),
                    TruthinessContext::Condition,
                )?;
                let mut arms_terminal = true;
                let mut out = live;
                let bare_typeof_is_builtin = self.bare_typeof_is_builtin(env, scope);
                let mut arms = vec![then_body];
                let mut conds: Vec<&Expr> = vec![cond];
                for (else_cond, arm) in else_ifs {
                    // Each else-if condition reads under prior
                    // conditions negated, exactly like its arm body:
                    // `$x` is known non-null in `ELSE IF` after a
                    // null first branch.
                    let mut cond_env = env.fork();
                    for prev in &conds {
                        apply_null_narrowing(NullNarrowingInput {
                            env: &mut cond_env,
                            condition: prev,
                            condition_is_true: false,
                            site: scope.site.as_ref(),
                            mode: NarrowMode::Scoped,
                            bare_typeof_is_builtin,
                        });
                    }
                    let else_cond_ty =
                        self.infer_expr(else_cond, &mut cond_env, scope, idx, depth + 1)?;
                    truthy_rule(
                        else_cond_ty,
                        Some(&format!("step {}", idx + 1)),
                        TruthinessContext::Condition,
                    )?;
                    conds.push(else_cond);
                    arms.push(arm);
                }
                let arm_assigned: Vec<HashSet<String>> =
                    arms.iter().map(|arm| collect_assigned_keys(arm)).collect();
                let else_assigned = else_body.as_ref().map(|arm| collect_assigned_keys(arm));
                let site = scope.site.as_ref();
                let mut arm_falls_through: Vec<bool> = Vec::new();
                for (arm_idx, arm) in arms.into_iter().enumerate() {
                    let mut fork = env.fork();
                    for prev in &conds[..arm_idx] {
                        apply_null_narrowing(NullNarrowingInput {
                            env: &mut fork,
                            condition: prev,
                            condition_is_true: false,
                            site,
                            mode: NarrowMode::Scoped,
                            bare_typeof_is_builtin,
                        });
                    }
                    if let Some(own) = conds.get(arm_idx) {
                        apply_null_narrowing(NullNarrowingInput {
                            env: &mut fork,
                            condition: own,
                            condition_is_true: true,
                            site,
                            mode: NarrowMode::Scoped,
                            bare_typeof_is_builtin,
                        });
                    }
                    let arm_out = self.walk_body_steps(arm, &mut fork, scope, depth + 1)?;
                    arm_falls_through.push(arm_out.falls_through);
                    out.has_return |= arm_out.has_return;
                    out.bare_return |= arm_out.bare_return;
                    out.types.extend(arm_out.types);
                    arms_terminal &= !arm_out.falls_through;
                }
                match else_body {
                    Some(arm) => {
                        let mut fork = env.fork();
                        for prev in &conds {
                            apply_null_narrowing(NullNarrowingInput {
                                env: &mut fork,
                                condition: prev,
                                condition_is_true: false,
                                site,
                                mode: NarrowMode::Scoped,
                                bare_typeof_is_builtin,
                            });
                        }
                        let arm_out = self.walk_body_steps(arm, &mut fork, scope, depth + 1)?;
                        arm_falls_through.push(arm_out.falls_through);
                        out.has_return |= arm_out.has_return;
                        out.bare_return |= arm_out.bare_return;
                        out.types.extend(arm_out.types);
                        arms_terminal &= !arm_out.falls_through;
                    }
                    None => {
                        arms_terminal = false;
                        // Past the IF every condition was false: when
                        // all present arms terminate, narrow the live
                        // env for the steps that follow.
                        if arm_falls_through.iter().all(|falls| !falls) {
                            for prev in &conds {
                                apply_null_narrowing(NullNarrowingInput {
                                    env,
                                    condition: prev,
                                    condition_is_true: false,
                                    site,
                                    mode: NarrowMode::Live,
                                    bare_typeof_is_builtin,
                                });
                            }
                        }
                    }
                }
                // Assignments inside a fallthrough arm reach the
                // steps after the IF: their narrowing (including
                // live shadows) is void from here on.
                for (arm_idx, falls) in arm_falls_through.iter().enumerate() {
                    if !*falls {
                        continue;
                    }
                    let assigned = if arm_idx < arm_assigned.len() {
                        &arm_assigned[arm_idx]
                    } else if let Some(assigned) = &else_assigned {
                        assigned
                    } else {
                        continue;
                    };
                    for key in assigned {
                        env.invalidate_narrowing(key, site);
                    }
                }
                out.falls_through = !arms_terminal;
                Ok(out)
            }
            StepKind::Switch {
                discriminant,
                cases,
                default_body,
            } => {
                if let Some(disc) = discriminant {
                    self.infer_expr(disc, env, scope, idx, depth + 1)?;
                }
                let mut arms_terminal = true;
                let mut out = live;
                let case_assigned: Vec<HashSet<String>> = cases
                    .iter()
                    .map(|(_, arm)| collect_assigned_keys(arm))
                    .collect();
                let default_assigned = default_body.as_ref().map(|arm| collect_assigned_keys(arm));
                let mut case_falls: Vec<bool> = Vec::new();
                let mut default_falls = false;
                for (values, arm) in cases {
                    for value in values {
                        let value_ty = self.infer_expr(value, env, scope, idx, depth + 1)?;
                        // Bare case values are conditions; with a
                        // discriminant they are equality operands.
                        if discriminant.is_none() {
                            truthy_rule(
                                value_ty,
                                Some(&format!("step {}", idx + 1)),
                                TruthinessContext::Condition,
                            )?;
                        }
                    }
                    let mut fork = env.fork();
                    let mut inner_scope = scope.clone();
                    inner_scope.switches += 1;
                    let arm_out = self.walk_body_steps(arm, &mut fork, &inner_scope, depth + 1)?;
                    out.has_return |= arm_out.has_return;
                    out.bare_return |= arm_out.bare_return;
                    out.types.extend(arm_out.types);
                    case_falls.push(arm_out.falls_through);
                    arms_terminal &= !arm_out.falls_through;
                }
                match default_body {
                    Some(arm) => {
                        let mut fork = env.fork();
                        let mut inner_scope = scope.clone();
                        inner_scope.switches += 1;
                        let arm_out =
                            self.walk_body_steps(arm, &mut fork, &inner_scope, depth + 1)?;
                        out.has_return |= arm_out.has_return;
                        out.bare_return |= arm_out.bare_return;
                        out.types.extend(arm_out.types);
                        default_falls = arm_out.falls_through;
                        arms_terminal &= !arm_out.falls_through;
                    }
                    None => arms_terminal = false,
                }
                // Same fallthrough propagation as `If`: assignments
                // in arms that can reach past the switch void any
                // outer narrowing of their targets.
                for (falls, assigned) in case_falls.iter().zip(&case_assigned) {
                    if *falls {
                        for key in assigned {
                            env.invalidate_narrowing(key, scope.site.as_ref());
                        }
                    }
                }
                if default_falls && let Some(assigned) = &default_assigned {
                    for key in assigned {
                        env.invalidate_narrowing(key, scope.site.as_ref());
                    }
                }
                out.falls_through = !arms_terminal;
                Ok(out)
            }
            StepKind::For {
                key_var,
                key_type,
                var,
                var_type,
                in_expr,
                body,
            } => {
                self.infer_expr(in_expr, env, scope, idx, depth + 1)?;
                let val_tag = self
                    .resolve_static_tag_in_env(env, var_type)
                    .map_err(|err| check_diag::check_step_wrap(idx + 1, err))?;
                let mut fork = env.fork();
                fork.insert_top(clean_var(var), val_tag, step.guard.as_ref());
                if let Some(key) = key_var {
                    let key_tag = match key_type {
                        Some(name) => self
                            .resolve_static_tag_in_env(env, name)
                            .map_err(|err| check_diag::check_step_wrap(idx + 1, err))?,
                        None => TypeTag::Int,
                    };
                    fork.insert_top(clean_var(key), key_tag, step.guard.as_ref());
                }
                // Iteration two reads what iteration one assigned:
                // body-assigned variables read at their declared
                // type from the first iteration on, and again
                // after the loop.
                let assigned = collect_assigned_keys(body);
                for key in &assigned {
                    fork.invalidate_narrowing(key, scope.site.as_ref());
                }
                let mut inner_scope = scope.clone();
                inner_scope.loops += 1;
                let body_out = self.walk_body_steps(body, &mut fork, &inner_scope, depth + 1)?;
                for key in &assigned {
                    env.invalidate_narrowing(key, scope.site.as_ref());
                }
                let mut out = live;
                out.has_return = body_out.has_return;
                out.bare_return = body_out.bare_return;
                out.types = body_out.types;
                Ok(out)
            }
            StepKind::While { cond, body } => {
                // The condition re-reads variables every iteration:
                // anything the body assigns reads at its declared
                // type from the first check on (and after the loop).
                let assigned = collect_assigned_keys(body);
                for key in &assigned {
                    env.invalidate_narrowing(key, scope.site.as_ref());
                }
                let cond_ty = self.infer_expr(cond, env, scope, idx, depth + 1)?;
                truthy_rule(
                    cond_ty,
                    Some(&format!("step {}", idx + 1)),
                    TruthinessContext::Condition,
                )?;
                let mut fork = env.fork();
                let mut inner_scope = scope.clone();
                inner_scope.loops += 1;
                let body_out = self.walk_body_steps(body, &mut fork, &inner_scope, depth + 1)?;
                let mut out = live;
                out.has_return = body_out.has_return;
                out.bare_return = body_out.bare_return;
                out.types = body_out.types;
                Ok(out)
            }
            StepKind::FuncDef {
                name,
                params,
                return_type,
                is_async,
                body,
                ..
            } => {
                let effective = self.effective_alias_targets(env);
                let visible = env.visible_harvests();
                let entries = harvest_entries_from_shapes(&env.visible_harvest_shapes());
                let resolved = Self::resolve_params_with_targets(
                    self.exec,
                    &self.active_unit,
                    &effective,
                    &self.module_type_exports,
                    name,
                    params,
                    Some(&visible),
                    Some(&entries),
                )?;
                let declared = self
                    .resolve_static_tag_in_env(env, return_type)
                    .map_err(|err| check_diag::check_func_tag(name, err))?;
                self.exec
                    .check_return_tag(&format!("function `{name}` returns"), &declared)
                    .map_err(|err| check_diag::check_func_tag(name, err))?;
                // No per-definition harvest seed: collection (`None`)
                // and walk agree by construction. Precision for called
                // bodies lives in `entry_harvest_scopes` /
                // `file_harvest_scopes`; uncalled and single-file
                // probes keep the full unit-top union (dead code stays
                // lenient). Nested bodies isolate to the unit top
                // level like the runtime call frames.
                // Block-local means below the file top level: any
                // non-top return boundary, or a pushed block frame
                // at the top level. Collection marks the same way.
                let block_local = !matches!(scope.ret, RetCtx::Top) || env.func_frames.len() > 1;
                let info = FuncInfo {
                    params: resolved,
                    declared,
                    is_async: *is_async,
                    body: body.clone(),
                    module: env.module.as_ref().map(|scope| scope.key.clone()),
                    name: name.clone(),
                    site: def_site_from_step(step),
                    block_local,
                };
                // Register before validating the body: later steps in
                // this walk resolve the nested def (mirroring runtime
                // definition order). Block forks discard it on exit,
                // exactly like runtime scope pops. The body itself
                // checks under the sealed jail below: block-local
                // names are invisible inside their own bodies.
                if let Some(frame) = env.func_frames.last_mut() {
                    frame.insert(name.clone(), info.clone());
                }
                if block_local {
                    // Only block-local frame entries seal: top-level
                    // definitions recorded in the outermost frame stay
                    // callable from block-local bodies, exactly like
                    // the runtime frame floor allows.
                    let mut sealed: HashSet<String> = env
                        .func_frames
                        .iter()
                        .flat_map(|frame| {
                            frame
                                .iter()
                                .filter(|(_, info)| info.block_local)
                                .map(|(name, _)| name.clone())
                        })
                        .collect();
                    // Every sealed-only name in this unit joins the
                    // jail, including forward siblings defined
                    // after this step and definitions inside dead
                    // blocks the walk never reaches: the runtime
                    // frame floor hides all of them from this body.
                    if let Some(names) = self.func_visibility.get(&self.active_unit) {
                        sealed.extend(
                            names
                                .iter()
                                .filter(|(_, live_top)| !**live_top)
                                .map(|(base, _)| base.clone()),
                        );
                    }
                    sealed.insert(name.clone());
                    self.func_jail.push(sealed);
                    let checked = self.check_function_body(name, &info, depth + 1);
                    let _ = self.func_jail.pop();
                    checked?;
                } else {
                    self.check_function_body(name, &info, depth + 1)?;
                }
                Ok(live)
            }
            StepKind::Call { name, args } => {
                self.check_call(name, args, env, scope, idx, depth + 1)?;
                Ok(live)
            }
            StepKind::Bind {
                var,
                decl_type,
                is_const,
                rhs,
            } => {
                // Single declaration owner: resolve the declared tag
                // once, validate the right-hand side per `BindRhs`
                // variant, then validate the position rule and declare
                // once. Plain expressions check the position rule first
                // so a misplaced `VOID` names the tag even when the
                // value also mismatches (`MAP<f: VOID> = {}` reports
                // `VOID`, not a missing field). Other forms keep the
                // historical order (RHS before position) so `ASYNC`
                // reports HANDLE-headed before VOID position. No
                // per-form restatement of the tag gate or const branch.
                let tag = self
                    .resolve_static_tag_in_env(env, decl_type)
                    .map_err(|err| check_diag::check_step_wrap(idx + 1, err))?;
                match rhs {
                    oxdock_parser::BindRhs::Expr(expr) => {
                        self.exec
                            .check_declaration_tag(&format!("step {}", idx + 1), &tag)
                            .map_err(|err| check_diag::check_step_wrap(idx + 1, err))?;
                        self.check_plain_rhs(expr, env, scope, idx, depth, var, &tag)?;
                    }
                    oxdock_parser::BindRhs::Capture(cmd) => {
                        self.check_capture_rhs(
                            var, &tag, cmd, env, scope, step, idx, depth, *is_const,
                        )?;
                    }
                    oxdock_parser::BindRhs::Async(body) => {
                        self.check_async_rhs(var, &tag, body, env, scope, idx, depth)?;
                    }
                    oxdock_parser::BindRhs::Await { task_var } => {
                        self.check_await_rhs(var, &tag, task_var, env, scope, idx)?;
                    }
                }
                self.exec
                    .check_declaration_tag(&format!("step {}", idx + 1), &tag)
                    .map_err(|err| check_diag::check_step_wrap(idx + 1, err))?;
                let key = clean_var(var);
                if *is_const {
                    env.declare_const(key, tag, step.guard.as_ref(), idx)?;
                } else {
                    env.declare(key, tag, step.guard.as_ref(), idx)?;
                }
                Ok(live)
            }
            StepKind::Set { var, expr } => {
                let key = clean_var(var);
                if !env.is_declared(&key) {
                    return Err(check_diag::check_undeclared_set(idx + 1, &key));
                }
                if env.is_const(&key, scope.site.as_ref()) {
                    return Err(check_diag::check_mutate_const(idx + 1, &key));
                }
                // Site-aware liveness: the binding must hold on this
                // step's path, not merely somewhere in scope. A bare
                // existence check would accept a mutation on a path
                // where the variable never binds.
                let declared = env.read_declared_guarded(&key, scope.site.as_ref())?;
                let rhs = self.infer_expr(expr, env, scope, idx, depth + 1)?;
                // Reassignment keeps the declared type: the runtime
                // coerces through `mutate_var`, so the static gate
                // shares `check_value_against` with `LET` exactly
                // instead of inferring without checking. Narrowing
                // steers reads only, so a write also invalidates it.
                self.check_value_against(&declared, rhs, &step_ctx(scope.idx))?;
                env.invalidate_narrowing(&key, scope.site.as_ref());
                Ok(live)
            }
            StepKind::AsyncBlock { body } => {
                // Bare tasks never publish a value: control never
                // crosses the thread boundary at runtime.
                let mut fork = env.fork();
                let task = Scope {
                    label: scope.label,
                    ret: RetCtx::AsyncStmt,
                    loops: 0,
                    switches: 0,
                    site: scope.site.clone(),
                    pos: scope.pos,
                    idx: scope.idx,
                };
                self.walk_body_steps(body, &mut fork, &task, depth + 1)?;
                Ok(live)
            }
            StepKind::Timeout { body, .. } => {
                // A dynamic duration evaluates before the body runs.
                self.check_step_args(&step.kind, env, scope, idx, depth)?;
                // Scoped body: the runtime runs it under a pushed
                // scope, so imports (and bindings and harvests) unwind
                // on exit exactly like a braced block. Frames pop
                // before `?` propagates, matching the restore
                // discipline below.
                env.frames.push(HashMap::new());
                env.func_frames.push(HashMap::new());
                env.import_frames.push(HashMap::new());
                env.harvest_frames.push(HashMap::new());
                let inner = self.walk_body_steps(body, env, scope, depth + 1);
                env.frames.pop();
                env.func_frames.pop();
                env.import_frames.pop();
                env.harvest_frames.pop();
                let inner = inner?;
                let mut out = live;
                // TIMEOUT bounds execution in place: a `RETURN`
                // inside still returns from the enclosing function.
                out.has_return = inner.has_return;
                out.bare_return = inner.bare_return;
                out.types = inner.types;
                out.falls_through = inner.falls_through;
                if !inner.falls_through {
                    return Ok(out);
                }
                Ok(out)
            }
            StepKind::Fail { body, .. } => {
                self.check_step_args(&step.kind, env, scope, idx, depth)?;
                // Scoped body like `TIMEOUT`: the runtime runs it
                // under a pushed scope, so imports (and bindings and
                // harvests) unwind on exit. Frames pop before `?`
                // propagates.
                env.frames.push(HashMap::new());
                env.func_frames.push(HashMap::new());
                env.import_frames.push(HashMap::new());
                env.harvest_frames.push(HashMap::new());
                let inner = self.walk_body_steps(body, env, scope, depth + 1);
                env.frames.pop();
                env.func_frames.pop();
                env.import_frames.pop();
                env.harvest_frames.pop();
                let inner = inner?;
                let mut out = live;
                // FAIL never yields a value (it exits or propagates
                // control flow): unlike TIMEOUT, body types do not
                // flow through.
                out.has_return = inner.has_return;
                out.bare_return = inner.bare_return;
                out.falls_through = false;
                Ok(out)
            }
            StepKind::Isolated { body } => {
                // Same in-place scoping as TIMEOUT: `RETURN` inside
                // still returns from the enclosing function; only the
                // child env is scrubbed, never the type flow. Depth
                // tracks nesting so the allowlist node stays legal at
                // any depth below this head, including nested blocks
                // and nested `ISOLATED`.
                self.isolated_depth += 1;
                // Scrub outer declarations for the walk: the runtime
                // resets the live map, so outer names are unreadable
                // inside unless the allowlist (or an in-block `ENV`)
                // re-adds them. Saved and restored around the body so
                // declarations inside never leak outward, exactly like
                // the runtime scope pop. Types keep flowing in place.
                // The body is scope-pushed like a braced block (the
                // runtime runs it under `push_scope`), so bindings and
                // imports unwind on exit too; only the scrubbed env
                // declarations ride the save/restore above.
                let saved = std::mem::replace(&mut env.env_frames, vec![HashSet::new()]);
                env.frames.push(HashMap::new());
                env.func_frames.push(HashMap::new());
                env.import_frames.push(HashMap::new());
                env.harvest_frames.push(HashMap::new());
                let inner = self.walk_body_steps(body, env, scope, depth + 1);
                env.frames.pop();
                env.func_frames.pop();
                env.import_frames.pop();
                env.harvest_frames.pop();
                env.env_frames = saved;
                let inner = inner?;
                self.isolated_depth -= 1;
                let mut out = live;
                out.has_return = inner.has_return;
                out.bare_return = inner.bare_return;
                out.types = inner.types;
                out.falls_through = inner.falls_through;
                if !inner.falls_through {
                    return Ok(out);
                }
                Ok(out)
            }
            StepKind::InheritEnv { keys } => {
                // Declaration, not a read: each key becomes readable
                // from here on in this scope. Absent host names read as
                // empty at runtime, but the name is declared either way,
                // so later uses pass here and resolve empty when missing.
                for key in keys {
                    env.declare_env(key.clone());
                }
                Ok(live)
            }
            StepKind::IsolatedInheritEnv { keys } => {
                // Only the parser produces this node, strictly inside
                // `ISOLATED` bodies; anywhere else it is a bug, never a
                // user spelling (the grammar has no other production).
                // Re-adds scrubbed snapshot names for the rest of the
                // block, mirroring `isolated_inherit_env` one for one.
                if self.isolated_depth == 0 {
                    return Err(check_diag::check_isolated_allowlist(idx + 1));
                }
                for key in keys {
                    env.declare_env(key.clone());
                }
                Ok(live)
            }
            StepKind::RemoteBlock {
                target,
                vars,
                env: header_env,
                body,
            } => {
                // Sealed scope: the guest starts empty and only
                // header-listed names cross, seeded from the outer
                // environment. A body `LET` over an injected name
                // shadows within the seal, exactly like a braced
                // block. Returns never propagate: the shipped scope
                // runs as ordinary top-level steps.
                let mut sealed = Env::one_frame(Vec::new());
                for name in vars {
                    let key = clean_var(name);
                    let (tag, guard) = env
                        .read_entry_guarded(&key, step.guard.as_ref())
                        .map_err(|_| check_diag::check_remote_unknown_var(target, &key))?;
                    sealed.insert_top(key, tag, guard.as_ref());
                }
                // Header `env:` names read the outer environment at
                // ship time, so each must be declared outside; inside
                // the seal they arrive declared.
                for name in header_env {
                    self.check_env_name(env, name, "env:", scope).map_err(|_| {
                        check_diag::check_remote_undeclared_env(
                            &step_pos(scope.pos, scope.idx),
                            scope.label,
                            target,
                            name,
                        )
                    })?;
                    sealed.declare_env(name.clone());
                }
                // Body declarations shadow injected names: the seal
                // pushes a scope exactly like a braced block.
                sealed.push_frame();
                let remote = Scope {
                    label: scope.label,
                    ret: RetCtx::Top,
                    loops: 0,
                    switches: 0,
                    site: None,
                    pos: scope.pos,
                    idx: scope.idx,
                };
                self.walk_body_steps(body, &mut sealed, &remote, depth + 1)?;
                Ok(live)
            }
            StepKind::WithIo { bindings, cmd } => {
                // Bindings resolve before the wrapped command runs.
                Self::check_pipe_bindings(env, bindings, scope, idx)?;
                self.walk_wrapped(step, cmd, env, scope, idx, depth + 1)
            }
            StepKind::ReadLine { var } => {
                // Declares `STRING` when absent, mutates (type kept)
                // when present — mirroring `read_line` exactly, which
                // rejects `CONST` through `mutate_var`.
                let key = clean_var(var);
                if env.is_const(&key, scope.site.as_ref()) {
                    return Err(check_diag::check_mutate_const(idx + 1, &key));
                }
                if !env.is_declared(&key) {
                    env.insert_top(key, TypeTag::String, step.guard.as_ref());
                }
                Ok(live)
            }
            StepKind::Prompt { var, .. } => {
                // Same declare-or-mutate contract as `read_line`:
                // the answer binds as `STRING`, mutating when present.
                let key = clean_var(var);
                if env.is_const(&key, scope.site.as_ref()) {
                    return Err(check_diag::check_mutate_const(idx + 1, &key));
                }
                if !env.is_declared(&key) {
                    env.insert_top(key, TypeTag::String, step.guard.as_ref());
                }
                Ok(live)
            }
            StepKind::Env { key, .. } => {
                // `ENV KEY=value`: the value may read live bindings
                // (checked first, so self-reads fail), then the key
                // becomes readable from here on in this scope.
                self.check_step_args(&step.kind, env, scope, idx, depth)?;
                env.declare_env(key.clone());
                Ok(live)
            }
            _ => {
                // Every remaining variant is a simple command: all its
                // argument expressions (including `{{ }}` template
                // fragments) read through inference, and handle/pipe/list
                // names read through site-aware liveness. Control-flow,
                // declaration, and wrapped forms return through their own
                // arms above, so nothing here double-checks.
                self.check_step_args(&step.kind, env, scope, idx, depth)?;
                match &step.kind {
                    StepKind::Await { var } | StepKind::Cancel { var } => {
                        let key = clean_var(var);
                        check_var_binding_access(
                            env,
                            &key,
                            scope.site.as_ref(),
                            &step_prefix(scope.idx),
                        )?;
                    }
                    StepKind::WithIoBlock { bindings } => {
                        Self::check_pipe_bindings(env, bindings, scope, idx)?;
                    }
                    StepKind::ListAppend { list, item } => {
                        let key = clean_var(list);
                        if env.is_const(&key, scope.site.as_ref()) {
                            return Err(check_diag::check_mutate_const(idx + 1, &key));
                        }
                        let tag = Self::check_name_read(env, list, scope, idx)?;
                        let element = match tag {
                            TypeTag::List => None,
                            TypeTag::ListOf(element) => Some(element.as_ref().clone()),
                            // Every non-list variant is listed: a new
                            // tag fails here until its push rule is
                            // explicit, so appends can never silently
                            // enter an unexamined shape.
                            TypeTag::String
                            | TypeTag::Int
                            | TypeTag::Float
                            | TypeTag::Bool
                            | TypeTag::Null
                            | TypeTag::Map
                            | TypeTag::Pipe
                            | TypeTag::Handle
                            | TypeTag::HandleOf(_)
                            | TypeTag::Void
                            | TypeTag::Duration
                            | TypeTag::Path
                            | TypeTag::Semaphore
                            | TypeTag::Permit
                            | TypeTag::Any
                            | TypeTag::Custom(_)
                            | TypeTag::MapOf(_)
                            | TypeTag::Record(..)
                            | TypeTag::LiteralUnion(..)
                            | TypeTag::Union(..) => {
                                return Err(check_diag::check_list_not_list(
                                    idx + 1,
                                    &clean_var(list),
                                    &tag,
                                ));
                            }
                        };
                        // Shaped lists check the item exactly (no coercion
                        // applies on push, so unlike call arguments there
                        // is no gate: unknown items defer to the runtime
                        // walk, which validates every push).
                        if let Some(expected) = element {
                            let actual = match item {
                                oxdock_parser::Arg::Expr(expr) => {
                                    self.infer_expr(expr, env, scope, idx, depth + 1)?
                                }
                                _ => StaticTy::Ty(TypeTag::String),
                            };
                            let StaticTy::Ty(actual) = actual else {
                                return Err(check_diag::check_list_void_push(
                                    idx + 1,
                                    &clean_var(list),
                                ));
                            };
                            self.check_exact(&expected, &actual, &step_ctx(scope.idx))?;
                        }
                    }
                    _ => {}
                }
                Ok(live)
            }
        }
    }

    /// Check every argument expression of one simple command through
    /// `infer_expr`: `Arg::Expr` operands and `{{ }}` template
    /// fragments (`Arg::Parts`) read live bindings; literal text
    /// (`Arg::String`, `ArgPart::Text`) scans for embedded
    /// `{{ env:KEY }}` reads through the declaration gate. Built on the
    /// exhaustive `walk_exprs` / `walk_raw_strings` visitors, so a new
    /// expression- or string-carrying variant fails compilation in the
    /// parser instead of slipping past this pass.
    fn check_step_args(
        &mut self,
        kind: &StepKind,
        env: &mut Env,
        scope: &Scope,
        idx: usize,
        depth: usize,
    ) -> DiagnosticResult<()> {
        // Shell-form `RUN` inference runs under the list gate:
        // string literals anywhere inside the argument (including
        // inline-block bodies reached through expression inference)
        // check their templates fail-closed, mirroring the runtime
        // flag. The outer value restores afterward on every path,
        // so sibling steps and enclosing `RUN` arguments keep
        // their own context.
        let saved_run_arg = self.in_run_shell_arg;
        if matches!(kind, StepKind::Run(_)) {
            self.in_run_shell_arg = true;
        }
        let result = self.check_step_args_scoped(kind, env, scope, idx, depth);
        self.in_run_shell_arg = saved_run_arg;
        result
    }

    fn check_step_args_scoped(
        &mut self,
        kind: &StepKind,
        env: &mut Env,
        scope: &Scope,
        idx: usize,
        depth: usize,
    ) -> DiagnosticResult<()> {
        // The shell-form `RUN` list gate runs first: a list parts
        // slot must name the list failure even when a later token on
        // the same line would fail inference for its own reasons.
        if let StepKind::Run(arg) = kind {
            self.check_run_shell_lists(arg, env, scope, idx, depth)?;
        }
        let mut failed: Option<Diagnostic> = None;
        kind.walk_exprs(&mut |expr| {
            if failed.is_none()
                && let Err(err) = self.infer_expr(expr, env, scope, idx, depth + 1)
            {
                failed = Some(err);
            }
        });
        if let Some(err) = failed {
            return Err(err);
        }
        // Embedded `{{ ... }}` placeholders in literal text expand
        // at runtime through the same `expand_string` as whole-arg
        // expressions, so they read through the same declaration gate.
        // `Arg::String` and `ArgPart::Text` carry nothing else. For
        // shell-form `RUN`, statically list-typed placeholders fail
        // closed here instead of space-joining into the shell.
        let run_shell = matches!(kind, StepKind::Run(_));
        let mut failed: Option<Diagnostic> = None;
        kind.walk_raw_strings(&mut |text| {
            if failed.is_none() {
                if let Err(err) = self.check_template_env(text, env, scope, depth, run_shell) {
                    failed = Some(err);
                } else if run_shell && let Err(err) = self.check_run_bare_sigils(text, env, scope) {
                    failed = Some(err);
                }
            }
        });
        if let Some(err) = failed {
            return Err(err);
        }
        Ok(())
    }

    /// Shell-form `RUN` parts gate: an `ArgPart::Expr` slot inferred
    /// list-shaped (`LIST` / `LIST<T>`) would space-join into the
    /// shell string at runtime, so it fails here with
    /// `check_run_list_in_shell`. Whole-expression lists never
    /// reach here (direct argv dispatch owns them), and `ANY` reads
    /// defer to the runtime guard, which owns the same rule.
    fn check_run_shell_lists(
        &mut self,
        arg: &oxdock_parser::Arg,
        env: &mut Env,
        scope: &Scope,
        idx: usize,
        depth: usize,
    ) -> DiagnosticResult<()> {
        let oxdock_parser::Arg::Parts(parts) = arg else {
            return Ok(());
        };
        for part in parts {
            if let oxdock_parser::ArgPart::Expr(expr) = part {
                let ty = self.infer_expr(expr, env, scope, idx, depth + 1)?;
                if let StaticTy::Ty(tag) = &ty
                    && is_listlike(tag)
                {
                    return Err(check_diag::check_run_list_in_shell());
                }
            }
        }
        Ok(())
    }

    /// Bare-sigil gate for shell-form `RUN` text: an unescaped
    /// `$ident` whose live binding is statically `LIST`-typed
    /// would space-join at runtime (`expand_dsl_vars_for_run`), so
    /// it fails here with `check_run_list_in_shell`. Reference
    /// boundaries ride the shared `bare_dsl_var_idents` scanner
    /// (the runtime post-pass owner); undeclared or non-live
    /// names stay shell text exactly as runtime leaves them, and
    /// `ANY`-typed holdings defer to the runtime guard.
    fn check_run_bare_sigils(&self, text: &str, env: &Env, scope: &Scope) -> DiagnosticResult<()> {
        for ident in super::args::bare_dsl_var_idents(text) {
            let key = clean_var(&ident);
            if let Ok(tag) = check_var_binding_access(env, &key, scope.site.as_ref(), "")
                && is_listlike(&tag)
            {
                return Err(check_diag::check_run_list_in_shell());
            }
        }
        Ok(())
    }

    /// Static counterpart of a runtime name lookup (`get_var` and
    /// friends): the binding must be declared and live on this
    /// step's path, mirroring the `undefined variable` failure one
    /// for one.
    fn check_name_read(
        env: &Env,
        name: &str,
        scope: &Scope,
        idx: usize,
    ) -> DiagnosticResult<TypeTag> {
        let _ = idx;
        let key = clean_var(name);
        check_var_binding_access(env, &key, scope.site.as_ref(), &step_prefix(scope.idx))
    }

    /// Static counterpart of `resolve_pipe_handle`: a pipe endpoint
    /// must be a live `PIPE` binding, mirroring the runtime
    /// `TypeMismatch` one for one.
    fn check_pipe_bindings(
        env: &Env,
        bindings: &[IoBinding],
        scope: &Scope,
        _idx: usize,
    ) -> DiagnosticResult<()> {
        for binding in bindings {
            if let Some(PipeTarget::Var { name }) = &binding.pipe {
                let key = clean_var(name);
                let tag = check_var_binding_access(
                    env,
                    &key,
                    scope.site.as_ref(),
                    &step_prefix(scope.idx),
                )?;
                if !tags_equal(&tag, &TypeTag::Pipe) {
                    return Err(check_diag::check_pipe_mismatch(scope.idx + 1, tag.name()));
                }
            }
        }
        Ok(())
    }

    /// `BREAK`/`CONTINUE`: legal only inside a loop body, except
    /// `BREAK` which is also legal directly in a `SWITCH` arm (the
    /// switch consumes it). Anywhere else the boundary error mirrors
    /// execution one for one.
    fn walk_break(&mut self, word: &str, scope: &Scope, idx: usize) -> DiagnosticResult<WalkOut> {
        let legal = if word == KEYWORD_BREAK {
            scope.loops > 0 || scope.switches > 0
        } else {
            scope.loops > 0
        };
        if legal {
            return Ok(WalkOut {
                falls_through: true,
                has_return: false,
                bare_return: false,
                types: Vec::new(),
            });
        }
        match &scope.ret {
            RetCtx::Top => {
                if word == KEYWORD_BREAK {
                    Err(check_diag::check_break_outside_switch(idx + 1))
                } else {
                    Err(check_diag::check_flow_outside_loop(idx + 1, word))
                }
            }
            RetCtx::Func(name) => Err(check_diag::check_flow_crosses_func(idx + 1, word, name)),
            RetCtx::Block => Err(check_diag::check_flow_crosses_block(idx + 1, word)),
            RetCtx::AsyncValue | RetCtx::AsyncStmt => {
                Err(check_diag::check_flow_crosses_async(idx + 1, word))
            }
        }
    }

    /// Walk a single boxed `StepKind` (the `WithIo` payload) as if it
    /// were a step: the enclosing guard was already classified by the
    /// caller, so this inherits the live context directly. Coordinates
    /// come from the outer step, so errors inside the box name the
    /// source line that produced them instead of going coordinate-less.
    fn walk_wrapped(
        &mut self,
        outer: &Step,
        cmd: &StepKind,
        env: &mut Env,
        scope: &Scope,
        idx: usize,
        depth: usize,
    ) -> DiagnosticResult<WalkOut> {
        let step = Step {
            guard: None,
            kind: cmd.clone(),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: outer.line,
            col: outer.col,
        };
        self.walk_step(&step, env, scope, idx, depth)
    }

    /// Yield type of a `LET $x: T = <command>` capture, mirroring
    /// runtime `assign_capture`: a `Call` (under `WithIo`/`TIMEOUT`
    /// layers, single-command bodies only) binds the callee's
    /// `RETURN` type; a whole-file import binds a pipeline value the
    /// checker cannot spell, so it defers (`None`); anything else
    /// (harvests included) binds captured stdout `TEXT`. `TIMEOUT`
    /// peels exactly where the runtime peels, so a deadline never
    /// changes the checked type — only whether the binding happens
    /// before it fires.
    fn capture_yield(
        &mut self,
        cmd: &StepKind,
        env: &Env,
        site: Option<&GuardExpr>,
        depth: usize,
    ) -> DiagnosticResult<Option<TypeTag>> {
        let mut current = cmd;
        loop {
            match current {
                StepKind::WithIo { cmd, .. } => current = cmd,
                StepKind::Timeout { body, .. } if body.len() == 1 => {
                    current = &body[0].kind;
                }
                StepKind::Call { name, .. } => {
                    let callee = self.resolve_call(name, env, site, depth)?;
                    return Ok(match callee.ret {
                        StaticTy::Ty(tag) => Some(tag),
                        // A VOID callee still binds something at
                        // runtime (coerced on declaration); defer.
                        StaticTy::Void => None,
                    });
                }
                _ => {
                    // Only whole-file imports defer (the pipeline value
                    // the checker cannot spell); harvests check as
                    // captured stdout `TEXT` like any other command.
                    // Single payload owner (`StepKind::as_import`,
                    // shared with dispatch, the static walk, and the
                    // runtime peel): the `ImportFile` / `ImportFuncs`
                    // match lives once in the parser. Exhaustive with
                    // no wildcard, so a future import shape fails
                    // compilation here instead of silently checking
                    // as `TEXT`.
                    match current.as_import() {
                        Some(oxdock_parser::StepImport::Full { .. }) => return Ok(None),
                        Some(oxdock_parser::StepImport::Harvest { .. }) | None => {
                            return Ok(Some(TypeTag::String));
                        }
                    }
                }
            }
        }
    }

    /// Static counterpart of `coerce_value` for argument positions.
    /// `Ok` where runtime coercion provably succeeds or decides by
    /// value; `Err` where it provably fails — plus the `ANY` gate:
    /// an untyped value into a concrete parameter names the
    /// `LET $x: T` binding that would coerce it.
    fn check_arg(
        &mut self,
        expected: &TypeTag,
        actual: StaticTy,
        ctx: &str,
    ) -> DiagnosticResult<()> {
        let StaticTy::Ty(actual) = actual else {
            return Err(check_diag::check_arg_void(ctx));
        };
        if matches!(expected, TypeTag::Any) {
            return Ok(());
        }
        if matches!(actual, TypeTag::Any) {
            return Err(check_diag::check_any_into_concrete(ctx, expected));
        }
        if tags_equal(expected, &actual) {
            return Ok(());
        }
        // Union admission is subset-based and order-free, combining
        // with the pairs below (a `STRING` actual still reaches the
        // `INT` pair through the `STRING` member, never around it).
        // Actual-union goes first: every member must be admitted
        // (any member may flow), which reduces unions to members
        // before the expected-union rule sees them. Mismatches name
        // the full union, never the single failing member. Expected-union
        // then admits where some member admits (the value holds one
        // runtime shape). Recursion bottoms out immediately:
        // construction flattens, so members never nest unions.
        if let TypeTag::Union(_, members) = &actual {
            if members.is_empty() {
                return Err(exact_mismatch(ctx, expected, &actual));
            }
            for member in members.iter() {
                if self
                    .check_arg(expected, StaticTy::Ty(member.clone()), ctx)
                    .is_err()
                {
                    return Err(exact_mismatch(ctx, expected, &actual));
                }
            }
            return Ok(());
        }
        if let TypeTag::Union(_, members) = expected {
            for member in members.iter() {
                if self
                    .check_arg(member, StaticTy::Ty(actual.clone()), ctx)
                    .is_ok()
                {
                    return Ok(());
                }
            }
            return Err(exact_mismatch(ctx, expected, &actual));
        }
        // Planned coercions admit pairs the runtime decides by value;
        // rejected pairs always bail. `STRING` never coerces into
        // `INT` or `FLOAT`, and `FLOAT` never narrows into `INT`:
        // those need the explicit `INT()` or `FLOAT()` converter at
        // the call site. Shaped values satisfy bare words (a record
        // IS a map); bare words never satisfy fixed shapes, except
        // the unknown list shape: an empty or heterogeneous literal
        // infers bare `LIST`, which enters `LIST<...>` vacuously
        // (mirroring the bare `MAP` into `MAP<...>` arm). Literals
        // infer their own shapes, so dynamic values still gate
        // through `LET` instead of slipping into shaped positions.
        // Same-constructor shapes compare exactly below; the runtime
        // walk re-validates every element, so a mixed literal still
        // fails loudly at execution.
        if can_coerce_static(&actual, expected, CoercionPolicy::BindOrArg) {
            return Ok(());
        }
        // Handles are covered by the planned check above: the
        // owner encodes shaped-satisfies-bare (VOID payload never
        // flows) and bare-satisfies-ANY-payload, so no second
        // handle relation lives here.
        if matches!(
            (&actual, expected),
            (TypeTag::ListOf(_), TypeTag::ListOf(_))
                | (TypeTag::MapOf(_), TypeTag::MapOf(_))
                | (TypeTag::Record(..), TypeTag::Record(..))
                | (TypeTag::Record(..), TypeTag::MapOf(_))
                | (TypeTag::Map, TypeTag::Record(..))
                | (TypeTag::Map, TypeTag::MapOf(_))
                | (TypeTag::List, TypeTag::ListOf(_))
        ) {
            return self.check_exact(expected, &actual, ctx);
        }
        Err(exact_mismatch(ctx, expected, &actual))
    }

    /// Exact shape compatibility for same-constructor tags: element by
    /// element, field by field, with `ANY` deferring to the runtime
    /// walk. No scalar coercion applies inside collections, so mismatches
    /// fail here naming the position. Record comparison is order-free.
    /// Single owner for every nested position: top-level and collection
    /// elements run this walker, so positions cannot drift. Union members
    /// never nest (construction flattens), so member iteration stays flat.
    /// Handles use the shared payload rule in `plan_coercion`.
    fn check_exact(
        &mut self,
        expected: &TypeTag,
        actual: &TypeTag,
        ctx: &str,
    ) -> DiagnosticResult<()> {
        check_exact_tags(expected, actual, ctx)
    }

    /// #319 missing-import suffix for an unknown function: empty
    /// when no closure file exports the base name. Single owner for
    /// the static exporter view; every `resolve_call` unknown
    /// failure appends this instead of restating the search.
    fn missing_import_hint(&self, targets: &super::native::AliasTargets, name: &str) -> String {
        super::native::missing_import_hint(
            self.module_func_exports
                .iter()
                .map(|(file, exports)| (file.as_str(), exports.as_slice())),
            targets,
            name,
        )
        .unwrap_or_default()
    }

    /// Whether a bare `TYPE_OF` call at this site resolves to the
    /// builtin: no nested, home, or harvested script function
    /// named `TYPE_OF` may shadow it (the parser's reserved-name
    /// guard covers DSL text; lowered/host-built trees route
    /// through the same visibility walk as call resolution).
    /// Read-only visibility question: this registers nothing, so
    /// a script-defined `TYPE_OF` keeps its own meaning and
    /// simply never narrows as a null test.
    fn bare_typeof_is_builtin(&self, env: &Env, scope: &Scope) -> bool {
        let unit = super::import::unit_key(env.module.as_ref().map(|m| m.key.as_str()));
        if self
            .find_frame_hit(
                unit,
                super::native::TYPE_OF_NAME,
                &env.func_frames,
                scope.site.as_ref(),
            )
            .is_some()
        {
            return false;
        }
        let targets = self.effective_alias_targets(env);
        if !targets.contains_key(oxdock_parser::STD_MODULE_NAME) {
            return false;
        }
        // Another imported alias owning TYPE_OF makes the bare
        // spelling foreign-owned: fail closed.
        !targets.keys().any(|alias| {
            alias != oxdock_parser::STD_MODULE_NAME && {
                let qualified =
                    format!("{alias}{}{}", MODULE_SEPARATOR, super::native::TYPE_OF_NAME);
                self.hosts.contains_key(&qualified) || self.funcs.contains_key(&qualified)
            }
        })
    }

    /// Frame walk shared by call resolution and the template gate
    /// (#322): precedence lives in [`super::native::FuncFrameView::walk`], shared
    /// with the runtime walk; this is the static store adapter.
    /// Returns the defining info plus the memoization key; hosts and
    /// canonical file views stay with their existing checks.
    fn find_frame_hit(
        &self,
        unit: &str,
        base: &str,
        nested: &[HashMap<String, FuncInfo>],
        site: Option<&GuardExpr>,
    ) -> Option<(FuncInfo, String)> {
        use super::native::FuncFrameView;
        struct StaticView<'a> {
            unit: &'a str,
            nested: &'a [HashMap<String, FuncInfo>],
            home: &'a HomeFuncs,
            harvested: &'a HashMap<(String, String), String>,
            first: &'a HashMap<(String, String), FuncInfo>,
            site: Option<&'a GuardExpr>,
        }
        impl FuncFrameView for StaticView<'_> {
            type Hit = (FuncInfo, String);
            fn find_nested(&self, base: &str) -> Option<Self::Hit> {
                for frame in self.nested.iter().rev() {
                    if let Some(info) = frame.get(base) {
                        let info = info.clone();
                        let key = format!(
                            "nested:{}:{base}:{}:{}",
                            self.unit, info.site.line, info.site.col
                        );
                        return Some((info, key));
                    }
                }
                None
            }
            fn find_home(&self, unit: &str, base: &str) -> Option<Self::Hit> {
                let overloads = self.home.get(&(unit.to_string(), base.to_string()))?;
                // Site-aware pick among disjoint guarded overloads,
                // mirroring runtime live-guard filtering; last live
                // wins to preserve the unguarded last-wins rule.
                let mut pick: Option<FuncInfo> = None;
                for (guard, info) in overloads {
                    // Block-local defs never resolve through the
                    // home frame: runtime seals bodies against
                    // them, and same-block calls find them through
                    // the nested walk frames instead.
                    if info.block_local {
                        continue;
                    }
                    if oxdock_parser::guards_overlap(guard.as_ref(), self.site) {
                        pick = Some(info.clone());
                    }
                }
                let info = pick?;
                let key = super::native::file_func_key(unit, base);
                Some((info, key))
            }
            fn find_harvest(&self, unit: &str, base: &str) -> Option<Self::Hit> {
                let defining = self.harvested.get(&(unit.to_string(), base.to_string()))?;
                let info = self
                    .first
                    .get(&(defining.clone(), base.to_string()))?
                    .clone();
                let key = super::native::file_func_key(defining, base);
                Some((info, key))
            }
        }
        StaticView {
            unit,
            nested,
            home: &self.home_funcs,
            harvested: &self.harvested,
            first: &self.harvest_first,
            site,
        }
        .walk(unit, base)
    }

    /// Bare/`SCRIPT::` base name for a call spelling; `None` for
    /// other qualified spellings. Single owner for the strip rule
    /// frame resolution and the sealed-jail gate share.
    fn script_base_name(name: &str) -> Option<&str> {
        match name.split_once(MODULE_SEPARATOR) {
            Some((head, tail)) if head == oxdock_parser::SCRIPT_MODULE_NAME => Some(tail),
            Some(_) => None,
            None => Some(name),
        }
    }

    /// Whether this call names a function sealed out of the body
    /// currently being checked (see `func_jail`).
    fn in_sealed_jail(&self, name: &str) -> bool {
        let Some(base) = Self::script_base_name(name) else {
            return false;
        };
        self.func_jail
            .last()
            .is_some_and(|sealed| sealed.contains(base))
    }

    /// Whether this unit knows `base` only from sealed positions
    /// (no live top-level definition): the unit-scoped visibility
    /// map recorded guard-blind over every definition, dead blocks
    /// included. The merged cross-unit `funcs` map is never
    /// consulted here, so a sibling unit's block-local definition
    /// cannot seal this unit's live top-level overload.
    fn unit_sealed_only(&self, unit: &str, base: &str) -> bool {
        self.func_visibility
            .get(unit)
            .and_then(|names| names.get(base))
            .is_some_and(|live_top| !live_top)
    }

    /// Whether the closure knows this name only as sealed
    /// definitions in this unit: recorded guard-blind in the
    /// unit-scoped visibility map (dead blocks included, so a
    /// forward sibling defined after the caller in the same block
    /// is sealed here even though the walk has not reached it),
    /// or only as block-local home overloads in checkers without
    /// a seeded visibility map.
    fn is_known_block_local(&self, unit: &str, name: &str) -> bool {
        let Some(base) = Self::script_base_name(name) else {
            return false;
        };
        let home_only_local = self
            .home_funcs
            .get(&(unit.to_string(), base.to_string()))
            .is_some_and(|overloads| {
                !overloads.is_empty() && overloads.iter().all(|(_, info)| info.block_local)
            });
        home_only_local || self.unit_sealed_only(unit, base)
    }

    /// Resolve a callee through the shared alias-target matcher;
    /// script functions (bare or `SCRIPT::`) win over host metas.
    /// Unknown names yield `ANY`: the parse-time unknown-function gate
    /// owns that error, not this pass. `env_module` is the owning file
    /// of the body under check (from `env.module`): `SCRIPT::BASE` and
    /// bare `BASE` calls resolve through the frame walk (nested, then
    /// that file, then harvests), so canonically-keyed imports infer
    /// declared returns instead of `ANY`. `nested` carries the live
    /// body-local definitions from the walk environment.
    fn resolve_call(
        &mut self,
        name: &str,
        env: &Env,
        site: Option<&GuardExpr>,
        depth: usize,
    ) -> DiagnosticResult<Callee> {
        let env_module = env.module.as_ref().map(|m| m.key.as_str());
        let nested: &[_] = &env.func_frames;
        // Canonical lookup key through the single alias-target
        // matcher: file-aliased spellings map to the defining file,
        // everything else resolves as spelled. Block imports layer
        // over the unit table, unwinding with their block.
        let effective = self.effective_alias_targets(env);
        let mut lookup = name.to_string();
        {
            match super::native::classify_alias_call(&effective, name, &|key| {
                self.funcs.contains_key(key)
            }) {
                super::native::AliasResolution::Global => {}
                super::native::AliasResolution::Canonical(key) => lookup = key,
                super::native::AliasResolution::Unknown => {
                    return Err(check_diag::check_unknown_function(
                        name,
                        &self.missing_import_hint(&effective, name),
                    ));
                }
                super::native::AliasResolution::Ambiguous { alias, base, files } => {
                    return Err(check_diag::func_ambiguous_alias(&alias, &base, &files));
                }
                // Disjoint platform-conditional targets: the active
                // branch is unknowable statically. Every file must
                // export the name (a missing branch fails the call on
                // its platform); identical signatures check precisely,
                // differing ones fall back to `ANY`.
                super::native::AliasResolution::Any {
                    base,
                    files,
                    has_host,
                } => {
                    // A host-harvest branch holds no file functions, so
                    // any file-backed call misses there.
                    if has_host {
                        return Err(check_diag::check_unknown_function(
                            name,
                            &self.missing_import_hint(&effective, name),
                        ));
                    }
                    // Every disjoint target must export the name: a
                    // missing branch fails the call on its platform.
                    let mut canonicals = Vec::new();
                    for file in files {
                        let canonical = super::native::file_func_key(file.as_str(), base.as_str());
                        let Some(info) = self.funcs.get(&canonical) else {
                            return Err(check_diag::check_unknown_function(
                                name,
                                &self.missing_import_hint(&effective, name),
                            ));
                        };
                        canonicals.push((canonical, info.clone()));
                    }
                    // Deterministic order: `files` is a `HashSet` with
                    // per-process randomized iteration.
                    canonicals.sort_by(|a, b| a.0.cmp(&b.0));
                    // Identical signatures check precisely against the
                    // shared shape; differing ones fall back to `ANY`
                    // since the active branch is unknowable. Calls are
                    // positional, so parameter names never participate.
                    let (_, first) = canonicals.first().expect("Any is never empty");
                    let unified = canonicals.iter().all(|(_, info)| {
                        info.params.len() == first.params.len()
                            && info.params.iter().zip(first.params.iter()).all(
                                |((_, param_tag, optional), (_, first_tag, first_optional))| {
                                    optional == first_optional && tags_equal(param_tag, first_tag)
                                },
                            )
                            && tags_equal(&info.declared, &first.declared)
                    });
                    if !unified {
                        return Ok(Callee {
                            params: None,
                            ret: StaticTy::Ty(TypeTag::Any),
                            host_params: None,
                        });
                    }
                    // Infer every branch and unify: differing inferred
                    // returns (including a bare `ANY` on any branch)
                    // widen to `ANY` instead of picking one `HashSet`
                    // slot at random.
                    let mut inferred = Vec::new();
                    for (key, info) in &canonicals {
                        inferred.push(self.func_return_owned(info, key, depth)?);
                    }
                    let (_, first) = canonicals.first().expect("Any is never empty");
                    let first_ret = inferred.first().expect("Any is never empty");
                    let returns_unified = inferred.iter().all(|ty| match (ty, first_ret) {
                        (StaticTy::Void, StaticTy::Void) => true,
                        (StaticTy::Ty(left), StaticTy::Ty(right)) => tags_equal(left, right),
                        _ => false,
                    });
                    let any_branch = inferred.iter().any(|ty| match ty {
                        StaticTy::Ty(tag) => tags_equal(tag, &TypeTag::Any),
                        StaticTy::Void => false,
                    });
                    if !returns_unified || any_branch {
                        return Ok(Callee {
                            params: None,
                            ret: StaticTy::Ty(TypeTag::Any),
                            host_params: None,
                        });
                    }
                    return Ok(Callee {
                        params: Some(first.params.clone()),
                        ret: first_ret.clone(),
                        host_params: None,
                    });
                }
            }
        }
        if lookup != name {
            // Canonical qualified spelling: the file's own index.
            if let Some(info) = self.funcs.get(&lookup) {
                let info = info.clone();
                let ret = self.func_return_owned(&info, &lookup, depth)?;
                let params = info.params;
                return Ok(Callee {
                    params: Some(params),
                    ret,
                    host_params: None,
                });
            }
        } else if let Some(base) = Self::script_base_name(name) {
            // Bare and `SCRIPT::` spellings walk the frame stack
            // (#322): innermost nested frame outward, then the
            // owning file frame (entry included), then bare
            // harvests. Entry bodies resolve their own file; module
            // bodies resolve theirs. No flat cross-file reads.
            let unit = super::import::unit_key(env_module);
            if let Some((info, key)) = self.find_frame_hit(unit, base, nested, site) {
                let ret = self.func_return_owned(&info, &key, depth)?;
                let params = info.params;
                return Ok(Callee {
                    params: Some(params),
                    ret,
                    host_params: None,
                });
            }
        }
        if let Some(meta) = self.hosts.get(name) {
            let meta = meta.clone();
            let ret = meta
                .returns
                .map(StaticTy::Ty)
                .unwrap_or(StaticTy::Ty(TypeTag::Any));
            // A missing param list (virtual entries like INSPECT)
            // means no static arity or argument checks: the dedicated
            // AST path owns that call shape.
            let params = meta.params.as_deref().map(|list| {
                list.iter()
                    .map(|param| {
                        (
                            param.name.clone(),
                            param.param_type.clone().unwrap_or(TypeTag::Any),
                            param.optional,
                        )
                    })
                    .collect()
            });
            // NOTE: host `allowed` sets are checked from the meta
            // below; the triple here carries shape plus the optional
            // flag for the arity range.
            return Ok(Callee {
                params,
                ret,
                host_params: meta.params.clone(),
            });
        }
        // Sealed jail: block-local bodies cannot call themselves
        // or block-local siblings, and static analysis agrees
        // with the runtime frame floor. This fires before any
        // lenient widening below.
        if self.in_sealed_jail(name)
            || self.is_known_block_local(super::import::unit_key(env_module), name)
        {
            return Err(check_diag::check_unknown_function(
                name,
                &self.missing_import_hint(&effective, name),
            ));
        }
        // Unimported qualified calls fail closed on the closure pass:
        // a known-alias miss already bailed above, so anything reaching
        // here with an `ALIAS::FUNC` shape the matcher reads as global
        // (a sibling unit's alias, a typo'd host) is unknown. Bare
        // names stay lenient: the parse-time unknown-function gate owns
        // those. `SCRIPT::` keeps its leniency for the same reason.
        // Single-file and probe checkers stay lenient: without the
        // closure they cannot tell unimported from uncollected.
        if self.strict_qualified
            && let Some((alias, _)) = name.split_once(MODULE_SEPARATOR)
            && alias != oxdock_parser::SCRIPT_MODULE_NAME
            && !self.hosts.contains_key(name)
        {
            return Err(check_diag::check_unknown_function(
                name,
                &self.missing_import_hint(&effective, name),
            ));
        }
        Ok(Callee {
            params: None,
            ret: StaticTy::Ty(TypeTag::Any),
            host_params: None,
        })
    }

    /// Resolve one `$ALIAS::NAME` read to its `CONST` tag. Holder
    /// classification and forward chasing live once in
    /// [`native`](super::native) (`const_holder_files`,
    /// `chase_const_forward`, `missing_const_hint`) over the shared
    /// `ModuleGraphView`, so static and runtime cannot drift; this is
    /// the static tag-read over that shared walk (runtime reads values
    /// in `import::resolve_const_ref`). Only `EXPORT`ed `CONST`
    /// bindings resolve. Unknown aliases stay lenient without the
    /// closure (single-file probes) and fail closed on it; a `LET`
    /// spelling with the same name names the real error (never
    /// exportable) instead of an unknown-name miss.
    fn resolve_const_ref(
        &self,
        alias: &str,
        name: &str,
        env: &Env,
        scope: &Scope,
    ) -> DiagnosticResult<TypeTag> {
        use super::native::{
            ConstWalkError, const_terminal_files, missing_const_hint, unified_const_tag,
        };
        let at = || step_pos(scope.pos, scope.idx);
        let qualified = oxdock_parser::qualify(alias, name);
        let view = CheckerConstView {
            exports: &self.module_const_exports,
            targets: &self.file_targets,
            lets: &self.module_lets,
        };
        // One shared walk (classify + chase live in `native`): block
        // imports layer over the unit table here too, unwinding with
        // their block.
        let effective = self.effective_alias_targets(env);
        let walk = match const_terminal_files(&view, &effective, alias, name, &qualified) {
            Ok(walk) => walk,
            Err(ConstWalkError::NoAlias) => {
                return Err(check_diag::check_const_no_alias_at(
                    &at(),
                    &qualified,
                    alias,
                ));
            }
            Err(ConstWalkError::HolderAmbiguous { alias, base, files }) => {
                return Err(check_diag::check_const_ambiguous_at(
                    &at(),
                    &alias,
                    &base,
                    &files,
                ));
            }
            Err(ConstWalkError::Forward(diag)) => {
                return Err(check_diag::check_ctx_wrap(&at(), &diag));
            }
        };
        // Tag read over the shared terminals: terminal bindings, never
        // forwards. Same tags read; differing tags fail ambiguous
        // through the shared rule, so platform branches must agree.
        let mut tags: Vec<TypeTag> = Vec::new();
        for terminal in &walk.terminals {
            let Some(binding) = self
                .module_lets
                .get(terminal)
                .and_then(|lets| lets.iter().find(|entry| entry.name == name))
            else {
                continue;
            };
            if !binding.is_const {
                return Err(check_diag::check_const_is_let_at(&at(), &qualified));
            }
            tags.push(binding.tag.clone());
        }
        if tags.is_empty() {
            let hint = missing_const_hint(&view, &effective, alias, name);
            match hint {
                Some(hint) => {
                    return Err(check_diag::check_const_hinted_at(&at(), &qualified, &hint));
                }
                None => {
                    return Err(check_diag::check_const_no_alias_at(
                        &at(),
                        &qualified,
                        alias,
                    ));
                }
            }
        }
        match unified_const_tag(tags, walk.holders) {
            Ok(tag) => Ok(tag),
            Err(files) => Err(check_diag::check_const_ambiguous_at(
                &at(),
                alias,
                name,
                &files,
            )),
        }
    }

    /// Whether checking this function observes module-shared state
    /// (#115): runs the body check with an armed probe and reports the
    /// flag. Used by the harvest gate, statically and at load time.
    fn func_touches_module(&mut self, key: &str) -> DiagnosticResult<bool> {
        let info = self.funcs.get(key).cloned();
        let Some(info) = info else {
            return Ok(false);
        };
        if info.module.is_none() {
            return Ok(false);
        }
        let probe = std::rc::Rc::new(std::cell::Cell::new(false));
        let _ = self.check_function_body_probed(key, &info, 0, Some(probe.clone()), false)?;
        Ok(probe.get())
    }

    /// Memoized script return with recursion guard, keyed by the
    /// registry key the call resolved through plus the definition
    /// site. A hit on the
    /// `inferring` stack (a direct, mutual, or longer recursive
    /// cycle, or a forward edge into a body still being checked)
    /// breaks the cycle with the callee's declared return through
    /// [`declared_return_ty`], never a widened `ANY` unless the
    /// declaration itself is `ANY`: every RETURN in the cycle then
    /// checks against the declarations it actually returns, so
    /// agreeing cycles pass and disagreeing ones still fail with
    /// `dsl.check.func_return_mismatch` instead of being masked.
    fn func_return_owned(
        &mut self,
        info: &FuncInfo,
        key: &str,
        depth: usize,
    ) -> DiagnosticResult<StaticTy> {
        // Memoization and the recursion guard key by (registry key,
        // definition site): same-named definitions at distinct sites
        // (a top-level `FUNC` and a block-local shadow, sibling
        // blocks reusing one name) never alias one inferred return.
        let memo = (key.to_string(), info.site);
        if let Some(known) = self.inferred.get(&memo) {
            return Ok(known.clone());
        }
        if self.inferring.iter().any(|name| name == &memo) {
            return Ok(declared_return_ty(&info.declared));
        }
        self.inferring.push(memo.clone());
        let result = self.check_function_body(key, info, depth);
        self.inferring.pop();
        let ty = result?;
        self.inferred.insert(memo, ty.clone());
        Ok(ty)
    }

    /// Check one call: arity, then each argument against its parameter
    /// (host `allowed` sets enforced on string literals from the same
    /// tokens that render the signature). Returns the callee return
    /// type with `VOID` mapped to `STRING`, mirroring
    /// `Flow::Done => Ok("")`.
    fn check_call(
        &mut self,
        name: &str,
        args: &[Expr],
        env: &mut Env,
        scope: &Scope,
        idx: usize,
        depth: usize,
    ) -> DiagnosticResult<StaticTy> {
        let _ = idx;
        // Order mirrors execution: the arity gate fires before any
        // argument evaluates, so undeclared names in extra arguments
        // never surface. (`native_arity_failure_...` pins this.)
        let callee = self.resolve_call(name, env, scope.site.as_ref(), depth)?;
        // Arity range comes from the full host metadata (which carries
        // the optional flags); script FUNCs and bare shape lists are
        // always exact. Missing lists (INSPECT-like) skip the check:
        // the dedicated AST path owns that call shape.
        let (required, total) = match callee.host_params.as_deref() {
            Some(host) => (required_arity(host), host.len()),
            None => match callee.params.as_deref() {
                Some(shape) => (Self::script_required(shape), shape.len()),
                None => (0, usize::MAX),
            },
        };
        if args.len() < required || args.len() > total {
            if required == total {
                return Err(check_diag::check_call_arity_exact(
                    scope.idx + 1,
                    base_name(name),
                    total,
                    args.len(),
                ));
            }
            return Err(check_diag::check_call_arity_range(
                scope.idx + 1,
                base_name(name),
                required,
                total,
                args.len(),
            ));
        }
        let mut tys = Vec::with_capacity(args.len());
        let mut literals: Vec<Option<&str>> = Vec::with_capacity(args.len());
        for arg in args.iter() {
            let actual = self.infer_expr(arg, env, scope, scope.idx, depth + 1)?;
            let literal = match arg {
                Expr::Literal(value) => value.as_str(),
                _ => None,
            };
            tys.push(actual);
            literals.push(literal);
        }
        self.apply_checked(
            name,
            &callee,
            &tys,
            &literals,
            Some(&format!("step {}", scope.idx + 1)),
        )
    }

    /// Apply already-inferred argument types to a resolved callee:
    /// per-parameter shape plus closed-set membership for string
    /// literals. Shared by AST calls (literals available) and RPN
    /// calls (shapes only).
    fn apply_checked(
        &mut self,
        name: &str,
        callee: &Callee,
        arg_tys: &[StaticTy],
        literals: &[Option<&str>],
        at: Option<&str>,
    ) -> DiagnosticResult<StaticTy> {
        let display = base_name(name);
        let Callee {
            params,
            ret,
            host_params,
        } = callee;
        let (required, total) = match host_params.as_deref() {
            Some(host) => (required_arity(host), host.len()),
            None => match params.as_deref() {
                Some(shape) => (Self::script_required(shape), shape.len()),
                // INSPECT-like entries skip arity: the dedicated AST
                // path owns that call shape.
                None => (0, usize::MAX),
            },
        };
        if arg_tys.len() < required || arg_tys.len() > total {
            if required == total {
                return Err(check_diag::check_apply_arity_exact(
                    &loc(at),
                    display,
                    total,
                    arg_tys.len(),
                ));
            }
            return Err(check_diag::check_apply_arity_range(
                &loc(at),
                display,
                required,
                total,
                arg_tys.len(),
            ));
        }
        for (position, actual) in arg_tys.iter().enumerate() {
            let Some(expected) = params.as_deref().and_then(|list| list.get(position)) else {
                continue;
            };
            let (pname, ptype, _) = expected;
            let pat = call_arg_ctx(at, display, pname);
            self.check_arg(ptype, (*actual).clone(), &pat)?;
            // Literal-union param tags already checked the literal
            // above through `check_arg`; the sidecar re-check covers
            // bare tags carrying `allowed`.
            if let Some(host_list) = host_params.as_deref()
                && let Some(param) = host_list.get(position)
                && let Some(allowed) = param.allowed
                && !ptype.has_literal_union()
                && let Some(Some(text)) = literals.get(position)
                && !allowed.contains(text)
            {
                return Err(check_diag::check_call_arg_allowed(&pat, allowed, text));
            }
        }
        Ok(ret.clone())
    }
}

/// Map a literal word to its tag via the script vocabulary; custom
/// words (opaque handles) widen to `ANY`. Plain string literals
/// infer their singleton literal set, so closed-set positions
/// (`"full"` into `ROLE`, record fields, call arguments) check by
/// membership statically; templated strings expand at runtime and
/// keep the plain `STRING` tag.
fn literal_tag(value: &Value) -> TypeTag {
    // The shared template scanner decides placeholder-ness: `\{{` is
    // escaped literal text (no placeholder), while `\\{{` keeps the
    // opener live. A raw substring test would misread the escaped
    // form as templated and lose the singleton set.
    let has_placeholder = value.as_str().is_some_and(|text| {
        oxdock_parser::template::TemplateSegments::new(text).any(|segment| {
            matches!(
                segment,
                oxdock_parser::template::TemplateSegment::Placeholder { .. }
            )
        })
    });
    if let Some(text) = value.as_str()
        && !has_placeholder
    {
        // Literal values arrive raw; the runtime value decodes the
        // DSL escapes once, so the singleton names that value.
        let mut decoded = String::with_capacity(text.len());
        oxdock_parser::template::push_unescaped_template_text(&mut decoded, text);
        return TypeTag::literal_union(vec![decoded]);
    }
    TypeTag::builtin(value.type_name()).unwrap_or(TypeTag::Any)
}

/// Distinct literal members past which a joined set widens to
/// `STRING`: 500 distinct values in one field stay $O(N)$ with a
/// `HashSet` scan, but the joined spelling would name all of them,
/// so only that field's own cardinality (never the enclosing
/// list's length) widens. A 500-element list whose field draws
/// from two values keeps the exact two-member set.
const LITERAL_JOIN_CAP: usize = 64;

/// Join string-shaped element tags: all literal sets merge into one
/// closed set, and any mix of literal sets with plain `STRING`
/// widens to `STRING`. `None` when some element is neither, or the
/// slice is empty. Single owner for literal-element joins, shared
/// by statement list inference and placeholder call-arg inference,
/// so a mixed list like `["--bin", $bin]` shapes as `LIST<STRING>`
/// instead of degrading to bare `LIST`. Past
/// [`LITERAL_JOIN_CAP`] distinct members the join widens to
/// `STRING` instead of building an ever-growing set spelling.
fn string_literal_join(tags: &[TypeTag]) -> Option<TypeTag> {
    if tags.is_empty() {
        return None;
    }
    if tags.iter().all(|tag| tag.literal_members().is_some()) {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut merged: Vec<String> = Vec::new();
        for tag in tags {
            for member in tag.literal_members().expect("checked above") {
                if seen.insert(member.as_str()) {
                    if merged.len() >= LITERAL_JOIN_CAP {
                        return Some(TypeTag::String);
                    }
                    merged.push(member.clone());
                }
            }
        }
        if merged.is_empty() {
            // Hand-built empty sets only: joining them names
            // nothing, so the caller falls back instead of
            // minting a bottom type through the constructor.
            return None;
        }
        return Some(TypeTag::literal_union(merged));
    }
    if tags
        .iter()
        .all(|tag| matches!(tag, TypeTag::String) || tag.literal_members().is_some())
    {
        return Some(TypeTag::String);
    }
    None
}

/// Recursively join element tags into one shape: equal tags stay,
/// string-shaped tags join through [`string_literal_join`], and
/// same-kind containers join payload-wise (`ListOf`, `MapOf`,
/// `HandleOf`, and homogeneous-key `Record`s field by field).
/// `None` when the tags share no single shape (mixed kinds,
/// records with differing keys, optionality, openness, defaults,
/// or aliases), so callers keep their union-of-shapes or bare-word
/// fallback. Single owner for container-element joins, shared by
/// statement list inference and placeholder call-arg inference:
/// a 500-element list of records whose field draws from two
/// literals collapses to one record in $O(N)$, while 500 distinct
/// literals in one field widen that field per
/// [`LITERAL_JOIN_CAP`]. Precision never depends on how many
/// elements the enclosing list holds.
fn join_container_elements(tags: &[TypeTag]) -> Option<TypeTag> {
    let first = tags.first()?;
    if tags.iter().all(|tag| tags_equal(tag, first)) {
        return Some(first.clone());
    }
    if let Some(joined) = string_literal_join(tags) {
        return Some(joined);
    }
    if tags.iter().all(|tag| matches!(tag, TypeTag::ListOf(_))) {
        let inners: Vec<TypeTag> = tags
            .iter()
            .map(|tag| match tag {
                TypeTag::ListOf(inner) => inner.as_ref().clone(),
                _ => unreachable!("checked above"),
            })
            .collect();
        return join_container_elements(&inners)
            .map(|joined| TypeTag::ListOf(std::sync::Arc::new(joined)));
    }
    if tags.iter().all(|tag| matches!(tag, TypeTag::MapOf(_))) {
        let inners: Vec<TypeTag> = tags
            .iter()
            .map(|tag| match tag {
                TypeTag::MapOf(inner) => inner.as_ref().clone(),
                _ => unreachable!("checked above"),
            })
            .collect();
        return join_container_elements(&inners)
            .map(|joined| TypeTag::MapOf(std::sync::Arc::new(joined)));
    }
    if tags.iter().all(|tag| matches!(tag, TypeTag::HandleOf(_))) {
        let inners: Vec<TypeTag> = tags
            .iter()
            .map(|tag| match tag {
                TypeTag::HandleOf(inner) => inner.as_ref().clone(),
                _ => unreachable!("checked above"),
            })
            .collect();
        return join_container_elements(&inners)
            .map(|joined| TypeTag::HandleOf(std::sync::Arc::new(joined)));
    }
    let (first_fields, first_open) = match first {
        TypeTag::Record(fields, open) => (fields, *open),
        _ => return None,
    };
    if !tags
        .iter()
        .all(|tag| matches!(tag, TypeTag::Record(_, open) if *open == first_open))
    {
        return None;
    }
    // One pass per field of the first record: every element must
    // carry the same field names, optionality, defaults, and
    // aliases, and each field's tags join recursively.
    let mut joined_fields: Vec<oxdock_parser::Field> = Vec::with_capacity(first_fields.len());
    for field in first_fields.iter() {
        let mut field_tags: Vec<TypeTag> = Vec::with_capacity(tags.len());
        for tag in tags {
            let TypeTag::Record(fields, _) = tag else {
                return None;
            };
            let found = fields
                .iter()
                .find(|candidate| candidate.name == field.name)?;
            if found.optional != field.optional
                || found.alias != field.alias
                || found.default != field.default
            {
                return None;
            }
            field_tags.push(found.ty.clone());
        }
        let mut joined = field.clone();
        joined.ty = join_container_elements(&field_tags)?;
        joined_fields.push(joined);
    }
    // Referenced fields must be exactly the first record's: an
    // element carrying extra or reordered-only fields would join
    // silently past them. Length equality against the first plus
    // the per-field lookups above pins the key set.
    if tags.iter().any(|tag| match tag {
        TypeTag::Record(fields, _) => fields.len() != first_fields.len(),
        _ => unreachable!("checked above"),
    }) {
        return None;
    }
    Some(TypeTag::Record(joined_fields.into(), first_open))
}

/// Shared binary-operand verdict: the single owner of the
/// `VOID`/reject/defer/accept dispatch every pair rule applies.
/// Reject precedes Defer: a concrete operand outside the domain
/// can never enter it, whatever an `ANY` sibling turns out to
/// hold.
enum PairVerdict {
    Void,
    Reject,
    Defer,
    Accept(TypeTag, TypeTag),
}

fn pair_verdict(left: StaticTy, right: StaticTy, domain: OperandDomain) -> PairVerdict {
    let (StaticTy::Ty(left), StaticTy::Ty(right)) = (left, right) else {
        return PairVerdict::Void;
    };
    let verdicts = (
        domain.verdict_for_tag(&left),
        domain.verdict_for_tag(&right),
    );
    if matches!(
        verdicts,
        (DomainVerdict::Reject, _) | (_, DomainVerdict::Reject)
    ) {
        PairVerdict::Reject
    } else if matches!(
        verdicts,
        (DomainVerdict::Defer, _) | (_, DomainVerdict::Defer)
    ) {
        PairVerdict::Defer
    } else {
        PairVerdict::Accept(left, right)
    }
}

/// Binary arithmetic rule. Operand admissibility is the shared
/// `OperandDomain::Numeric` verdict: `INT op INT` is `INT`, any
/// `FLOAT` among numerics promotes, `ANY` defers to the binder's
/// runtime guard, and concrete non-numerics are a static Type
/// Error here (the sole static owner; runtime computation trusts
/// the guard and never re-decides membership).
fn numeric_pair(left: StaticTy, right: StaticTy, at: Option<&str>) -> DiagnosticResult<StaticTy> {
    match pair_verdict(left, right, OperandDomain::Numeric) {
        PairVerdict::Void => Err(check_diag::check_void_in_arithmetic(&loc(at))),
        PairVerdict::Reject => Err(check_diag::check_arithmetic_type(&loc(at))),
        PairVerdict::Defer => Ok(StaticTy::Ty(TypeTag::Any)),
        PairVerdict::Accept(left, right) => Ok(StaticTy::Ty(
            if matches!(left, TypeTag::Int) && matches!(right, TypeTag::Int) {
                TypeTag::Int
            } else {
                TypeTag::Float
            },
        )),
    }
}

/// Modulo rule: the shared `OperandDomain::Integer` verdict.
/// `INT % INT` is `INT`, `ANY` defers to the binder's integer
/// guard, and every concrete non-`INT` operand (`FLOAT` included)
/// is a static Type Error here.
fn int_pair(left: StaticTy, right: StaticTy, at: Option<&str>) -> DiagnosticResult<StaticTy> {
    match pair_verdict(left, right, OperandDomain::Integer) {
        PairVerdict::Void => Err(check_diag::check_void_in_arithmetic(&loc(at))),
        PairVerdict::Reject => Err(check_diag::check_mod_type(&loc(at))),
        PairVerdict::Defer => Ok(StaticTy::Ty(TypeTag::Any)),
        PairVerdict::Accept(..) => Ok(StaticTy::Ty(TypeTag::Int)),
    }
}

/// Unary negation rule, querying the shared numeric domain.
fn neg_rule(top: StaticTy, at: Option<&str>) -> DiagnosticResult<StaticTy> {
    match top {
        StaticTy::Void => Err(check_diag::check_void_to_negate(&loc(at))),
        StaticTy::Ty(tag) => match (OperandDomain::Numeric.verdict_for_tag(&tag), &tag) {
            (DomainVerdict::Accept, TypeTag::Int) => Ok(StaticTy::Ty(TypeTag::Int)),
            (DomainVerdict::Accept, TypeTag::Float) => Ok(StaticTy::Ty(TypeTag::Float)),
            (DomainVerdict::Defer, _) => Ok(StaticTy::Ty(TypeTag::Any)),
            _ => Err(check_diag::check_negate_type(&loc(at), tag.name())),
        },
    }
}

/// Truthiness-operand rule for every truthiness context (`!`,
/// conditions, both `&&`/`||` operands): the shared
/// `OperandDomain::Truthy` verdict, with rejection wording
/// dispatched by `ctx` exactly as the runtime guard dispatches.
/// `ANY` defers to that guard.
fn truthy_rule(
    top: StaticTy,
    at: Option<&str>,
    ctx: TruthinessContext,
) -> DiagnosticResult<StaticTy> {
    match top {
        StaticTy::Void => Err(match ctx {
            TruthinessContext::UnaryNot => check_diag::check_void_to_not(&loc(at)),
            TruthinessContext::Condition => check_diag::check_void_to_condition(&loc(at)),
        }),
        StaticTy::Ty(tag) => match OperandDomain::Truthy.verdict_for_tag(&tag) {
            DomainVerdict::Accept | DomainVerdict::Defer => Ok(StaticTy::Ty(TypeTag::Bool)),
            DomainVerdict::Reject => Err(match ctx {
                TruthinessContext::UnaryNot => check_diag::check_not_truthy(&loc(at), tag.name()),
                TruthinessContext::Condition => {
                    check_diag::check_condition_truthy(&loc(at), tag.name())
                }
            }),
        },
    }
}

/// Ordering comparison rule, querying the shared numeric domain
/// through the one pair verdict.
fn ordering_pair(left: StaticTy, right: StaticTy, at: Option<&str>) -> DiagnosticResult<()> {
    match pair_verdict(left, right, OperandDomain::Numeric) {
        PairVerdict::Void => Err(check_diag::check_void_to_compare(&loc(at))),
        PairVerdict::Reject => Err(check_diag::check_ordering_type(&loc(at))),
        PairVerdict::Defer | PairVerdict::Accept(..) => Ok(()),
    }
}

impl<'a, P: ProcessManager> Checker<'a, P> {
    /// Infer a list literal's shape directly as tags, never via a
    /// spelling round-trip. Homogeneous lists lock their element tag;
    /// heterogeneous maplike or listlike elements first join
    /// structurally ([`join_container_elements`]: homogeneous records
    /// merge field by field, nested lists and maps payload by
    /// payload, in one $O(N)$ pass at any list length), and shapes
    /// sharing no single join fall back to a union over deduplicated
    /// shapes (order-free structural deduplication), so every element
    /// keeps its shape for the shape walker; lists containing `Any`
    /// defer (`ListOf(Map)`, `ListOf(ListOf(Any))`); anything else
    /// stays bare `LIST`. Direct construction preserves
    /// empty records (`{}`) that have no parsable spelling, so `[{}]`
    /// never degrades to bare `LIST`.
    fn infer_list_literal(
        &mut self,
        items: &[Expr],
        env: &mut Env,
        scope: &Scope,
        idx: usize,
        depth: usize,
    ) -> DiagnosticResult<StaticTy> {
        let mut tags = Vec::with_capacity(items.len());
        for item in items {
            match self.infer_expr(item, env, scope, idx, depth + 1)? {
                StaticTy::Ty(tag) => tags.push(tag),
                StaticTy::Void => return Ok(StaticTy::Ty(TypeTag::List)),
            }
        }
        let Some(first) = tags.first() else {
            return Ok(StaticTy::Ty(TypeTag::List));
        };
        // String-shaped elements join through the shared owner:
        // all-literal lists merge into one literal set, so
        // `["a", "b"]` shapes as `LIST<"a" | "b">` and set-typed
        // slots check every element statically; a mix of literals
        // with plain `STRING` values (`["--bin", $bin]`, templated
        // strings) widens to `LIST<STRING>` instead of degrading
        // to bare `LIST` and failing exact positions.
        if let Some(joined) = string_literal_join(&tags) {
            return Ok(StaticTy::Ty(TypeTag::ListOf(std::sync::Arc::new(joined))));
        }
        if matches!(first, TypeTag::Any) || !tags.iter().all(|tag| tags_equal(first, tag)) {
            if tags.iter().all(is_maplike) || tags.iter().all(is_listlike) {
                // Preserve every element shape: deduplicate order-free
                // (nested reordered records collapse to one), then join
                // distinct shapes as a union. The walker admits each arm
                // in turn, so bad elements still fail while good unions
                // pass. `Any` elements erase to the deferring shape so
                // unknown values keep runtime checking.
                if tags.iter().any(|tag| matches!(tag, TypeTag::Any)) {
                    if tags.iter().all(is_maplike) {
                        return Ok(StaticTy::Ty(TypeTag::ListOf(std::sync::Arc::new(
                            TypeTag::Map,
                        ))));
                    }
                    return Ok(StaticTy::Ty(TypeTag::ListOf(std::sync::Arc::new(
                        TypeTag::ListOf(std::sync::Arc::new(TypeTag::Any)),
                    ))));
                }
                // Structural join first: homogeneous records merge
                // field by field and nested containers payload by
                // payload, so closed sets stay exact at any length
                // (a non-member in a 50-element list still fails
                // statically) and 500 distinct values in one field
                // widen only that field (`LITERAL_JOIN_CAP`).
                if let Some(joined) = join_container_elements(&tags) {
                    return Ok(StaticTy::Ty(TypeTag::ListOf(std::sync::Arc::new(joined))));
                }
                // No single shape joins them: preserve every
                // distinct element shape as a union instead.
                let mut distinct: Vec<TypeTag> = Vec::new();
                for tag in tags.iter() {
                    let candidate = tag.clone();
                    if !distinct
                        .iter()
                        .any(|kept| structural_tags_equal(kept, &candidate))
                    {
                        distinct.push(candidate);
                    }
                }
                let joined = if distinct.len() == 1 {
                    distinct.into_iter().next().expect("nonempty checked")
                } else {
                    TypeTag::union(distinct)
                };
                return Ok(StaticTy::Ty(TypeTag::ListOf(std::sync::Arc::new(joined))));
            }
            return Ok(StaticTy::Ty(TypeTag::List));
        }
        Ok(StaticTy::Ty(TypeTag::ListOf(std::sync::Arc::new(
            first.clone(),
        ))))
    }

    /// Infer a map literal's shape directly as a record tag, never
    /// via a spelling round-trip. Direct construction preserves
    /// nested empty records (`{a: {}}`) that have no parsable
    /// spelling, so outer containers never degrade to bare `MAP`.
    /// Duplicate keys mirror runtime `BTreeMap` insert (last-wins):
    /// every value evaluates in order, the last type wins.
    fn infer_map_literal(
        &mut self,
        entries: &[(String, Expr)],
        env: &mut Env,
        scope: &Scope,
        idx: usize,
        depth: usize,
    ) -> DiagnosticResult<StaticTy> {
        if entries.is_empty() {
            // Empty literal is a known-empty shape, not an unknown
            // map: an empty record satisfies optional-only records and
            // map payloads vacuously, while required fields still fail
            // missing. Bare `MAP` would reject every record (#340).
            return Ok(StaticTy::Ty(TypeTag::Record(Vec::new().into(), false)));
        }
        let mut fields: Vec<oxdock_parser::Field> = Vec::with_capacity(entries.len());
        for (key, value) in entries {
            let tag = match self.infer_expr(value, env, scope, idx, depth + 1)? {
                StaticTy::Ty(tag) => tag,
                StaticTy::Void => return Ok(StaticTy::Ty(TypeTag::Map)),
            };
            if let Some(pos) = fields.iter().position(|f| f.name == *key) {
                fields[pos].ty = tag;
            } else {
                fields.push(oxdock_parser::Field {
                    name: key.clone(),
                    ty: tag,
                    docs: "",
                    optional: false,
                    default: None,
                    alias: None,
                });
            }
        }
        Ok(StaticTy::Ty(TypeTag::Record(fields.into(), false)))
    }

    /// Infer an expression's static type, running nested checks
    /// (undeclared variables, nested calls) along the way.
    fn infer_expr(
        &mut self,
        expr: &Expr,
        env: &mut Env,
        scope: &Scope,
        idx: usize,
        depth: usize,
    ) -> DiagnosticResult<StaticTy> {
        if depth > MAX_STATIC_DEPTH {
            return Err(check_diag::check_depth_scope(scope.label));
        }
        self.visits += 1;
        let at = || format!("step {}", idx + 1);
        match expr {
            Expr::Literal(value) => {
                // String literals expand `{{ ... }}` at runtime
                // through `expand_string`, so embedded reads gate here
                // exactly like whole-arg expressions. Inside a
                // shell-form `RUN` argument the list gate rides
                // along, and bare `$ident` references gate the same
                // way the shell post-pass joins them.
                if let Some(text) = value.as_str() {
                    self.check_template_env(text, env, scope, depth, self.in_run_shell_arg)?;
                    if self.in_run_shell_arg {
                        self.check_run_bare_sigils(text, env, scope)?;
                    }
                }
                Ok(StaticTy::Ty(literal_tag(value)))
            }
            Expr::Var { name } => {
                let key = clean_var(name);
                let prefix = loc(Some(&at()));
                Ok(StaticTy::Ty(check_var_binding_access(
                    env,
                    &key,
                    scope.site.as_ref(),
                    &prefix,
                )?))
            }
            Expr::ConstRef { alias, name, keys } => {
                let tag = self.resolve_const_ref(alias, name, env, scope)?;
                let prefix = loc(Some(&at()));
                let traversed = traverse_static_keypath(tag, keys, &prefix)?;
                Ok(StaticTy::Ty(traversed))
            }
            Expr::Env(name) => {
                self.check_env_name(env, name, "env:", scope)?;
                Ok(StaticTy::Ty(TypeTag::String))
            }
            Expr::KeyPath { base, keys } => {
                let key = clean_var(base);
                let prefix = loc(Some(&at()));
                let current = check_var_binding_access(env, &key, scope.site.as_ref(), &prefix)?;
                let traversed = traverse_static_keypath(current, keys, &prefix)?;
                Ok(StaticTy::Ty(traversed))
            }
            Expr::List(items) => self.infer_list_literal(items, env, scope, idx, depth),
            Expr::Map(entries) => self.infer_map_literal(entries, env, scope, idx, depth),
            Expr::Block(steps) => {
                // Blocks run in a fresh scope but read enclosing
                // bindings: fork, check, discard. Same terminal rules
                // as function bodies, with block-worded errors.
                let mut fork = env.fork();
                let out = self.walk_body_steps(
                    steps,
                    &mut fork,
                    &Scope {
                        label: scope.label,
                        ret: RetCtx::Block,
                        loops: 0,
                        switches: 0,
                        site: scope.site.clone(),
                        pos: scope.pos,
                        idx: scope.idx,
                    },
                    depth + 1,
                )?;
                if out.has_return && out.falls_through {
                    return Err(check_diag::check_block_fallthrough(&at()));
                }
                if !out.has_return {
                    return Ok(StaticTy::Void);
                }
                if out.types.is_empty() {
                    return Ok(StaticTy::Void);
                }
                let mut unified: Option<TypeTag> = None;
                for yielded in out.types {
                    unified = Some(match unified {
                        None => yielded.tag,
                        Some(acc) => unify(acc, yielded.tag, &at())?,
                    });
                }
                Ok(StaticTy::Ty(unified.expect("has_return implies a type")))
            }
            Expr::Call { name, args } => self.check_call(name, args, env, scope, idx, depth),
            Expr::Inspect { name } => {
                let key = clean_var(name);
                let prefix = loc(Some(&at()));
                check_var_binding_access(env, &key, scope.site.as_ref(), &prefix)?;
                Ok(StaticTy::Ty(TypeTag::Any))
            }
            Expr::Compare { op, left, right } => {
                let left_ty = self.infer_expr(left, env, scope, idx, depth + 1)?;
                let right_ty = self.infer_expr(right, env, scope, idx, depth + 1)?;
                match op {
                    // Equality is strict but always BOOL.
                    CompareOp::Eq | CompareOp::Ne => {}
                    // Ordering needs numerics (mirror apply_compare).
                    CompareOp::Lt | CompareOp::Le | CompareOp::Gt | CompareOp::Ge => {
                        ordering_pair(left_ty, right_ty, Some(&at()))?;
                    }
                }
                Ok(StaticTy::Ty(TypeTag::Bool))
            }
            Expr::Arithmetic { op, left, right } => {
                let left_ty = self.infer_expr(left, env, scope, idx, depth + 1)?;
                let right_ty = self.infer_expr(right, env, scope, idx, depth + 1)?;
                // `+`, `-`, `*`, `/` share the numeric pair rule in
                // `apply_arith`; modulo takes the INT pair rule.
                if matches!(op, oxdock_types::ArithOp::Mod) {
                    int_pair(left_ty, right_ty, Some(&at()))
                } else {
                    numeric_pair(left_ty, right_ty, Some(&at()))
                }
            }
            Expr::CompiledMath(ops) => self.infer_rpn(ops, env, scope, depth),
            Expr::FreshPipe => Ok(StaticTy::Ty(TypeTag::Pipe)),
            Expr::UnsignedIntBoundary(_) => Ok(StaticTy::Ty(TypeTag::Int)),
            Expr::Not(inner) => {
                let operand_ty = self.infer_expr(inner, env, scope, idx, depth + 1)?;
                truthy_rule(operand_ty, Some(&at()), TruthinessContext::UnaryNot)
            }
            Expr::Logical { left, right, .. } => {
                // Both operands take the truthiness rule here:
                // short-circuiting is a runtime evaluation rule,
                // never a checking rule, so an undefined name or a
                // handle on the right fails statically exactly as
                // it would on the left.
                let left_ty = self.infer_expr(left, env, scope, idx, depth + 1)?;
                truthy_rule(left_ty, Some(&at()), TruthinessContext::Condition)?;
                let right_ty = self.infer_expr(right, env, scope, idx, depth + 1)?;
                truthy_rule(right_ty, Some(&at()), TruthinessContext::Condition)?;
                Ok(StaticTy::Ty(TypeTag::Bool))
            }
        }
    }

    /// Required script params: total minus trailing `?` (the parser
    /// enforces trailing-only, so a suffix count is exact). Mirrors
    /// [`required_arity`] for host metadata.
    fn script_required(params: &[(String, TypeTag, bool)]) -> usize {
        params.len() - params.iter().rev().take_while(|entry| entry.2).count()
    }

    /// RPN stack simulation over inferred operand tags. Operators
    /// apply the same domain rules as their AST twins; stack
    /// underflow or a trailing stack depth other than one is an
    /// internal error (the lowering never emits those shapes).
    fn infer_rpn(
        &mut self,
        ops: &[MathOp],
        env: &mut Env,
        scope: &Scope,
        depth: usize,
    ) -> DiagnosticResult<StaticTy> {
        if depth > MAX_STATIC_DEPTH {
            return Err(check_diag::check_depth_scope(scope.label));
        }
        let mut stack: Vec<StaticTy> = Vec::new();
        for op in ops {
            match op {
                MathOp::PushConst(value) => {
                    if let Some(text) = value.as_str() {
                        self.check_template_env(text, env, scope, depth, self.in_run_shell_arg)?;
                        if self.in_run_shell_arg {
                            self.check_run_bare_sigils(text, env, scope)?;
                        }
                    }
                    stack.push(StaticTy::Ty(literal_tag(value)))
                }
                MathOp::Load { name } => {
                    let key = clean_var(name);
                    let tag = check_var_binding_access(env, &key, scope.site.as_ref(), "")?;
                    stack.push(StaticTy::Ty(tag));
                }
                MathOp::LoadConstRef { alias, name, keys } => {
                    let tag = self.resolve_const_ref(alias, name, env, scope)?;
                    let traversed = traverse_static_keypath(tag, keys, "")?;
                    stack.push(StaticTy::Ty(traversed));
                }
                MathOp::LoadEnv(name) => {
                    self.check_env_name(env, name, "env:", scope)?;
                    stack.push(StaticTy::Ty(TypeTag::String))
                }
                MathOp::LoadKeyPath { base, keys } => {
                    let key = clean_var(base);
                    let current = check_var_binding_access(env, &key, scope.site.as_ref(), "")?;
                    let traversed = traverse_static_keypath(current, keys, "")?;
                    stack.push(StaticTy::Ty(traversed));
                }
                MathOp::Call { name, arity } => {
                    let before = stack.len();
                    if before < *arity {
                        return Err(check_diag::check_rpn_underflow());
                    }
                    // `split_off` keeps left-to-right order already,
                    // matching the runtime's pop-then-reverse: no
                    // second reversal here, or multi-arg calls check
                    // positionally swapped.
                    let taken: Vec<StaticTy> = stack.split_off(before - arity);
                    // RPN operands carry no literal forms, so closed
                    // `#[values]` sets cannot be checked here; shape and
                    // arity still are. (Math-position calls are
                    // numeric builtins in practice.)
                    let blanks = vec![None; taken.len()];
                    let callee = self.resolve_call(name, env, scope.site.as_ref(), depth)?;
                    let ret = self.apply_checked(name, &callee, &taken, &blanks, None)?;
                    stack.push(ret);
                }
                MathOp::Inspect { name } => {
                    let key = clean_var(name);
                    check_var_binding_access(env, &key, scope.site.as_ref(), "")?;
                    stack.push(StaticTy::Ty(TypeTag::Any));
                }
                // Binder-inserted guards peek without consuming:
                // inference passes the operand types through and
                // the consuming op applies the domain verdict.
                MathOp::ExpectNumeric { .. } => {
                    if stack.is_empty() {
                        return Err(check_diag::check_rpn_underflow());
                    }
                }
                MathOp::ExpectNumericPair { .. } => {
                    if stack.len() < 2 {
                        return Err(check_diag::check_rpn_underflow());
                    }
                }
                MathOp::Neg => {
                    let Some(top) = stack.pop() else {
                        return Err(check_diag::check_rpn_underflow());
                    };
                    stack.push(neg_rule(top, None)?);
                }
                MathOp::Add | MathOp::Sub | MathOp::Mul | MathOp::Div => {
                    let (Some(right), Some(left)) = (stack.pop(), stack.pop()) else {
                        return Err(check_diag::check_rpn_underflow());
                    };
                    stack.push(numeric_pair(left, right, None)?);
                }
                MathOp::Mod => {
                    let (Some(right), Some(left)) = (stack.pop(), stack.pop()) else {
                        return Err(check_diag::check_rpn_underflow());
                    };
                    stack.push(int_pair(left, right, None)?);
                }
                MathOp::Lt | MathOp::Le | MathOp::Gt | MathOp::Ge => {
                    let (Some(right), Some(left)) = (stack.pop(), stack.pop()) else {
                        return Err(check_diag::check_rpn_underflow());
                    };
                    ordering_pair(left, right, None)?;
                    stack.push(StaticTy::Ty(TypeTag::Bool));
                }
                MathOp::Eq | MathOp::Ne => {
                    if stack.pop().is_none() || stack.pop().is_none() {
                        return Err(check_diag::check_rpn_underflow());
                    }
                    stack.push(StaticTy::Ty(TypeTag::Bool));
                }
            }
        }
        if stack.len() != 1 {
            return Err(check_diag::check_rpn_leftover(stack.len()));
        }
        Ok(stack.pop().expect("length checked"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxdock_parser::Guard;
    use oxdock_parser::render_structural;
    use oxdock_process::MockProcessManager;

    fn static_bool(value: &str) -> GuardExpr {
        GuardExpr::Predicate(Guard::Attr {
            ns: oxdock_parser::Ns::Bool,
            key: None,
            val: Some(value.to_string()),
        })
    }

    /// Zero-conversion admission under the shared owner: the
    /// identity preorder the deleted parallel relation used to
    /// restate, now exercised through `can_coerce_static`.
    fn identity_admits(actual: &TypeTag, expected: &TypeTag) -> bool {
        can_coerce_static(actual, expected, CoercionPolicy::IdentityOnly)
    }

    #[test]
    fn guard_trichotomy_classifies_statically() {
        assert_eq!(classify_guard(None), GuardClass::Unconditional);
        assert_eq!(
            classify_guard(Some(&static_bool("true"))),
            GuardClass::Unconditional
        );
        assert_eq!(
            classify_guard(Some(&static_bool("false"))),
            GuardClass::Dead
        );
        assert_eq!(
            classify_guard(Some(&GuardExpr::All(vec![static_bool("true")]))),
            GuardClass::Unconditional
        );
        assert_eq!(
            classify_guard(Some(&GuardExpr::All(vec![static_bool("false")]))),
            GuardClass::Dead
        );
        assert_eq!(
            classify_guard(Some(&GuardExpr::Not(Box::new(static_bool("false"))))),
            GuardClass::Unconditional
        );
    }

    #[test]
    fn pruned_dead_block_advances_top_call_index() {
        // Pruned dead-guarded blocks still occupy flat positions:
        // `collect_unit_top_calls` advances past their leaves so later
        // call indices stay aligned with the `step_idx` values the
        // import lowerer records for the same unit. `lower_blocks`
        // never emits guarded blocks today, so the tree is synthetic;
        // without the advance the trailing call stamps 0 instead of 2.
        // (`step_call_names` never records a bare `Call` head, so the
        // trailing leaf binds the call like production scripts do.)
        let dead = static_bool("false");
        assert!(!oxdock_parser::guard_satisfiable(&dead));
        fn break_leaf() -> super::super::closure::LoweredStep {
            super::super::closure::LoweredStep::Leaf(Box::new(Step {
                guard: None,
                kind: StepKind::Break,
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            }))
        }
        let lowered = vec![
            super::super::closure::LoweredStep::Block {
                body: vec![break_leaf(), break_leaf()],
                guard: Some(dead),
                site: super::super::type_binder::DefSite::unknown(),
            },
            super::super::closure::LoweredStep::Leaf(Box::new(Step {
                guard: None,
                kind: StepKind::Bind {
                    var: "$got".to_string(),
                    decl_type: "STRING".to_string(),
                    is_const: false,
                    rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Call {
                        name: "F".to_string(),
                        args: Vec::new(),
                    }),
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            })),
        ];
        let mut out = HashMap::new();
        let mut idx = 0usize;
        collect_unit_top_calls(&lowered, &mut idx, &mut out);
        assert_eq!(
            out.get("F"),
            Some(&2),
            "trailing call must keep its flat index"
        );
    }

    #[test]
    fn body_scopes_find_block_and_conditional_nested_defs() {
        // `collect_body_scopes_lowered` walks pre-folded blocks,
        // conditional arms, and nested function bodies: a `FUNC` inside
        // a braced block, one inside an `IF` arm, and one nested in
        // another `FUNC` body all keep overlays, while a dead-guarded
        // `FUNC` contributes nothing like the unit walk. Dropping the block recursion
        // misses the block-nested def; dropping the dead filter leaks
        // the dead def; dropping the child-bodies walk misses the
        // conditional def; dropping the `FuncDef`-body recursion
        // misses the nested def.
        fn func_step(name: &str, line: usize) -> Step {
            Step {
                guard: None,
                kind: StepKind::FuncDef {
                    name: name.to_string(),
                    params: Vec::new(),
                    return_type: "STRING".to_string(),
                    is_async: false,
                    body: Vec::new(),
                    docs: None,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line,
                col: 0,
            }
        }
        fn marker_pair() -> Vec<Step> {
            // Block delimiters come from the parser (the only marker
            // owner): a two-step guard block folds to open and close.
            crate::parse_script("[env:A] {\nBREAK\nBREAK\n}").expect("delimiters parse")
        }
        let dead = static_bool("false");
        assert!(!oxdock_parser::guard_satisfiable(&dead));
        let mut delim = marker_pair().into_iter();
        let (open, close) = (delim.next().expect("open"), delim.next().expect("close"));
        let top = Step {
            guard: None,
            kind: StepKind::FuncDef {
                name: "TOP".to_string(),
                params: Vec::new(),
                return_type: "STRING".to_string(),
                is_async: false,
                body: vec![func_step("NESTED", 2)],
                docs: None,
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 1,
            col: 0,
        };
        let steps = vec![
            top,
            open,
            func_step("INNER", 3),
            close,
            Step {
                guard: None,
                kind: StepKind::If {
                    cond: Box::new(oxdock_parser::Expr::Var {
                        name: "$flag".to_string(),
                    }),
                    then_body: vec![func_step("COND", 5)],
                    else_ifs: Vec::new(),
                    else_body: None,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            },
            Step {
                guard: Some(dead.clone()),
                kind: StepKind::FuncDef {
                    name: "DEAD".to_string(),
                    params: Vec::new(),
                    return_type: "STRING".to_string(),
                    is_async: false,
                    body: Vec::new(),
                    docs: None,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 7,
                col: 0,
            },
        ];
        let mut out: BodyScopes = HashMap::new();
        collect_body_scopes_lowered(
            &super::super::closure::lower_blocks(&steps),
            "entry",
            &HashMap::new(),
            &mut out,
        );
        assert_eq!(
            out.len(),
            4,
            "top, nested, block-nested, and conditional defs only"
        );
        for want in ["TOP", "NESTED", "INNER", "COND"] {
            assert!(
                out.keys().any(|site| site.name == want),
                "missing overlay for {want}"
            );
        }
        assert!(
            out.keys().all(|site| site.name != "DEAD"),
            "dead-guarded def must not seed an overlay"
        );
        // Synthetic dead block: `lower_blocks` never emits guarded
        // blocks today, so this covers the prune branch directly;
        // without it the block-nested def would leak an overlay.
        let dead_block = vec![super::super::closure::LoweredStep::Block {
            body: vec![super::super::closure::LoweredStep::Leaf(Box::new(
                func_step("BLOCK_DEAD", 9),
            ))],
            guard: Some(dead),
            site: super::super::type_binder::DefSite::unknown(),
        }];
        let mut dead_out: BodyScopes = HashMap::new();
        collect_body_scopes_lowered(&dead_block, "entry", &HashMap::new(), &mut dead_out);
        assert!(
            dead_out.is_empty(),
            "dead-guarded block must seed no overlays"
        );
    }

    #[test]
    fn module_lets_lowered_dead_block_advances_index() {
        // Pruned dead-guarded blocks still occupy flat positions:
        // `collect_module_lets_lowered` advances past their leaves
        // via the shared `lowered_leaf_count` owner, so a trailing
        // let's index stays aligned with the call indices
        // `collect_unit_top_calls` records for the same unit.
        // `lower_blocks` never emits guarded blocks today, so the
        // tree is synthetic; without the advance the trailing let
        // stamps 0 instead of 2, collapsing the `idx < at`
        // truncation window against the call order.
        use oxdock_fs::MockFs;
        fn bind_leaf(var: &str) -> super::super::closure::LoweredStep {
            super::super::closure::LoweredStep::Leaf(Box::new(Step {
                guard: None,
                kind: StepKind::Bind {
                    var: var.to_string(),
                    decl_type: "STRING".to_string(),
                    is_const: false,
                    rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                        name: "$other".to_string(),
                    }),
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            }))
        }
        let fs = MockFs::new();
        let state: ExecState<MockProcessManager> =
            crate::exec::new_state(Box::new(fs), crate::exec::ExecIo::new()).expect("state");
        let dead = static_bool("false");
        let lowered = vec![
            super::super::closure::LoweredStep::Block {
                body: vec![bind_leaf("$a"), bind_leaf("$b")],
                guard: Some(dead),
                site: super::super::type_binder::DefSite::unknown(),
            },
            bind_leaf("$c"),
        ];
        let targets: super::super::native::AliasTargets = Default::default();
        let exports: HashMap<String, Vec<String>> = HashMap::new();
        let input = ModuleLetsInput {
            exec: &state,
            lowered: &lowered,
            unit: super::super::import::ENTRY_UNIT,
            alias_targets: &targets,
            type_exports: &exports,
            harvest_bindings: None,
        };
        let indexed = module_lets_indexed_for_unit_with_input(input).expect("lets collect");
        assert_eq!(
            indexed.len(),
            1,
            "dead-block lets stay invisible, trailing let only"
        );
        assert_eq!(indexed[0].0.name, "c");
        assert_eq!(indexed[0].1, 2, "trailing let keeps its flat index");
    }

    #[test]
    fn collect_step_finds_timeout_nested_func() {
        // `collect_step` routes every nested body through the shared
        // `child_bodies` owner instead of restating `If` / `Switch` /
        // loop arms: a `FUNC` inside a `Timeout` body (no manual arm
        // ever covered it) collects like the conditional-arm defs.
        // Block-local defs stay out of the merged `funcs` map (the
        // walk checks them under their sealed jail); only the
        // top-level def registers there.
        use oxdock_fs::MockFs;
        use oxdock_process::MockProcessManager;
        fn func_step(name: &str, line: usize) -> Step {
            Step {
                guard: None,
                kind: StepKind::FuncDef {
                    name: name.to_string(),
                    params: Vec::new(),
                    return_type: "STRING".to_string(),
                    is_async: false,
                    body: Vec::new(),
                    docs: None,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line,
                col: 0,
            }
        }
        let fs = MockFs::new();
        let state: ExecState<MockProcessManager> =
            crate::exec::new_state(Box::new(fs), crate::exec::ExecIo::new()).expect("state");
        let mut checker = Checker::new(&state);
        let steps = vec![
            func_step("TOP", 1),
            Step {
                guard: None,
                kind: StepKind::If {
                    cond: Box::new(oxdock_parser::Expr::Var {
                        name: "$flag".to_string(),
                    }),
                    then_body: vec![func_step("COND", 3)],
                    else_ifs: Vec::new(),
                    else_body: None,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            },
            Step {
                guard: None,
                kind: StepKind::Timeout {
                    duration: oxdock_parser::Arg::String("1s".to_string(), false),
                    body: vec![func_step("TIMEOUT_NESTED", 5)],
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            },
        ];
        checker.collect_owned(&steps, None, false).expect("collect");
        assert!(
            checker.funcs.contains_key("TOP"),
            "top-level func registers"
        );
        for sealed in ["COND", "TIMEOUT_NESTED"] {
            assert!(
                !checker.funcs.contains_key(sealed),
                "block-local func {sealed} must stay out of the merged map"
            );
        }
    }

    #[test]
    fn infer_template_arg_nested_map_duplicate_keeps_check_key() {
        // Static inference rides the shared parser call-arg walker:
        // nested `{...}` values recurse there (no local
        // `infer_template_map` twin), while the duplicate-key error
        // keeps the `dsl.check` key (runtime reports its own
        // `proc.expand` key for the same shape).
        use oxdock_fs::MockFs;
        let fs = MockFs::new();
        let state: ExecState<MockProcessManager> =
            crate::exec::new_state(Box::new(fs), crate::exec::ExecIo::new()).expect("state");
        let mut checker = Checker::new(&state);
        let mut env = Env {
            frames: vec![HashMap::new()],
            module: None,
            env_frames: vec![HashSet::new()],
            func_frames: vec![HashMap::new()],
            import_frames: vec![HashMap::new()],
            harvest_frames: vec![HashMap::new()],
        };
        let scope = Scope {
            label: "test",
            ret: RetCtx::Top,
            loops: 0,
            switches: 0,
            site: None,
            pos: super::super::type_binder::DefSite::unknown(),
            idx: 0,
        };
        let err = checker
            .infer_template_arg("{k: {a: 1, a: 2}}", &mut env, &scope, 0)
            .expect_err("nested dup must fail");
        assert_eq!(err.key(), check_diag::KEY_DSL_CHECK_DUPLICATE_MAP_KEY);
    }

    #[test]
    fn template_call_checks_nested_vars_before_unknown_callee() {
        // One split serves var detection and callee checking: every
        // pre-split arg rides the shared per-arg var owner, and vars
        // gate before the callee. A bare nested arg fails with the
        // bare-sigil key even when the callee is unknown (which
        // would otherwise report placeholder-unknown), proving the
        // pre-split var pass executes on the new path.
        use oxdock_fs::MockFs;
        let fs = MockFs::new();
        let state: ExecState<MockProcessManager> =
            crate::exec::new_state(Box::new(fs), crate::exec::ExecIo::new()).expect("state");
        let mut checker = Checker::new(&state);
        let mut env = Env {
            frames: vec![HashMap::new()],
            module: None,
            env_frames: vec![HashSet::new()],
            func_frames: vec![HashMap::new()],
            import_frames: vec![HashMap::new()],
            harvest_frames: vec![HashMap::new()],
        };
        let scope = Scope {
            label: "test",
            ret: RetCtx::Top,
            loops: 0,
            switches: 0,
            site: None,
            pos: super::super::type_binder::DefSite::unknown(),
            idx: 0,
        };
        let err = checker
            .check_template_env("{{ NOPE::F(bare) }}", &mut env, &scope, 0, false)
            .expect_err("bare nested arg must fail before callee check");
        assert_eq!(err.key(), check_diag::KEY_DSL_CHECK_BARE_SIGIL);
    }

    #[test]
    fn nested_block_walk_isolates_let_bindings() {
        // R5-d pin: every nested body folds through `lower_blocks`
        // before walking, so a braced-block `LET` never leaks past
        // the block. The trailing read fails closed as undefined; a
        // walk without `Block` framing would declare into the outer
        // frame and let it pass. The in-block read proves the walk
        // still declares and resolves (never vacuously fails).
        use indoc::indoc;
        use oxdock_fs::MockFs;
        let fs = MockFs::new();
        let state: ExecState<MockProcessManager> =
            crate::exec::new_state(Box::new(fs), crate::exec::ExecIo::new()).expect("state");
        let scope_of = || Scope {
            label: "test",
            ret: RetCtx::Top,
            loops: 0,
            switches: 0,
            site: None,
            pos: super::super::type_binder::DefSite::unknown(),
            idx: 0,
        };
        let env_of = || Env {
            frames: vec![HashMap::new()],
            module: None,
            env_frames: vec![HashSet::new()],
            func_frames: vec![HashMap::new()],
            import_frames: vec![HashMap::new()],
            harvest_frames: vec![HashMap::new()],
        };
        let leaking = crate::parse_script(indoc! {r#"
            [bool:true] {
                LET $inner: INT = 1
            }
            LET $outer: INT = $inner
        "#})
        .expect("parse ok");
        let mut checker = Checker::new(&state);
        let err = match checker.walk_body_steps(&leaking, &mut env_of(), &scope_of(), 0) {
            Ok(_) => panic!("block-local read past the block must fail"),
            Err(err) => err,
        };
        assert_eq!(err.key(), check_diag::KEY_DSL_CHECK_UNDEFINED_VAR);
        let contained = crate::parse_script(indoc! {r#"
            [bool:true] {
                LET $inner: INT = 1
                LET $use: INT = $inner
            }
        "#})
        .expect("parse ok");
        if checker
            .walk_body_steps(&contained, &mut env_of(), &scope_of(), 0)
            .is_err()
        {
            panic!("in-block read resolves");
        }
    }

    #[test]
    fn template_dollar_malformed_fails_closed_without_reparse() {
        // The Dollar arm consumes the bound `rest` directly: one
        // classification plus one path parse per `$` key (no second
        // whole-key scan, no singleton-vector sentinel). Both
        // branches pinned: malformed shapes fail with the empty-var
        // key, and a valid-syntax undefined path delegates to the
        // template-var owner (undefined-var key, never empty-var).
        // No declarations needed: all shapes fail before any host
        // lookup.
        use oxdock_fs::MockFs;
        let fs = MockFs::new();
        let state: ExecState<MockProcessManager> =
            crate::exec::new_state(Box::new(fs), crate::exec::ExecIo::new()).expect("state");
        let mut checker = Checker::new(&state);
        let mut env = Env {
            frames: vec![HashMap::new()],
            module: None,
            env_frames: vec![HashSet::new()],
            func_frames: vec![HashMap::new()],
            import_frames: vec![HashMap::new()],
            harvest_frames: vec![HashMap::new()],
        };
        let scope = Scope {
            label: "test",
            ret: RetCtx::Top,
            loops: 0,
            switches: 0,
            site: None,
            pos: super::super::type_binder::DefSite::unknown(),
            idx: 0,
        };
        for text in ["{{ $ }}", "{{ $a. }}", "{{ $.a }}"] {
            let err = checker
                .check_template_env(text, &mut env, &scope, 0, false)
                .expect_err("malformed dollar must fail closed");
            assert_eq!(err.key(), check_diag::KEY_DSL_CHECK_EMPTY_PLACEHOLDER_VAR);
        }
        let err = checker
            .check_template_env("{{ $missing }}", &mut env, &scope, 0, false)
            .expect_err("undefined dollar path must fail through the var owner");
        assert_eq!(err.key(), check_diag::KEY_DSL_CHECK_UNDEFINED_VAR);
    }

    #[test]
    fn template_bare_uses_bound_key_without_rescan() {
        // The Bare arm consumes the bound `bare` directly: one
        // classification per key (no second whole-key scan, no
        // singleton-vector sentinel). A bare-identifier key
        // (`{{ mykey }}`) never resolves (bare-sigil key); a
        // non-identifier Bare shape (`{{ my-key }}`) fails through
        // the template-var owner with the undefined-var key, never
        // silently.
        use oxdock_fs::MockFs;
        let fs = MockFs::new();
        let state: ExecState<MockProcessManager> =
            crate::exec::new_state(Box::new(fs), crate::exec::ExecIo::new()).expect("state");
        let mut checker = Checker::new(&state);
        let mut env = Env {
            frames: vec![HashMap::new()],
            module: None,
            env_frames: vec![HashSet::new()],
            func_frames: vec![HashMap::new()],
            import_frames: vec![HashMap::new()],
            harvest_frames: vec![HashMap::new()],
        };
        let scope = Scope {
            label: "test",
            ret: RetCtx::Top,
            loops: 0,
            switches: 0,
            site: None,
            pos: super::super::type_binder::DefSite::unknown(),
            idx: 0,
        };
        let err = checker
            .check_template_env("{{ mykey }}", &mut env, &scope, 0, false)
            .expect_err("bare identifier must fail with the bare-sigil key");
        assert_eq!(err.key(), check_diag::KEY_DSL_CHECK_BARE_SIGIL);
        let err = checker
            .check_template_env("{{ my-key }}", &mut env, &scope, 0, false)
            .expect_err("undefined bare key must fail through the var owner");
        assert_eq!(err.key(), check_diag::KEY_DSL_CHECK_UNDEFINED_VAR);
    }

    #[test]
    fn unify_widens_any_unidirectionally() {
        assert!(tags_equal(
            &unify(TypeTag::Int, TypeTag::Int, "t").expect("same"),
            &TypeTag::Int
        ));
        assert!(tags_equal(
            &unify(TypeTag::Int, TypeTag::Any, "t").expect("widen"),
            &TypeTag::Any
        ));
        assert!(tags_equal(
            &unify(TypeTag::Any, TypeTag::Map, "t").expect("widen"),
            &TypeTag::Any
        ));
        assert!(unify(TypeTag::Int, TypeTag::String, "t").is_err());
    }

    #[test]
    fn unify_keeps_enclosing_union_for_subsets() {
        // SEV-2: a member (or sub-union) joining its own union yields
        // the enclosing union instead of failing or degrading to Any.
        let union = TypeTag::union(vec![TypeTag::Int, TypeTag::String]);
        assert!(tags_equal(
            &unify(union.clone(), TypeTag::Int, "t").expect("member into union"),
            &union
        ));
        assert!(tags_equal(
            &unify(TypeTag::String, union.clone(), "t").expect("member into union"),
            &union
        ));
        let wider = TypeTag::union(vec![TypeTag::Int, TypeTag::Float, TypeTag::String]);
        let narrower = TypeTag::union(vec![TypeTag::Int, TypeTag::String]);
        assert!(tags_equal(
            &unify(wider.clone(), narrower.clone(), "t").expect("sub-union"),
            &wider
        ));
        assert!(tags_equal(
            &unify(narrower.clone(), wider.clone(), "t").expect("sub-union"),
            &wider
        ));
        // Identical unions unify exactly.
        assert!(tags_equal(
            &unify(union.clone(), union.clone(), "t").expect("same union"),
            &union
        ));
        // Disjoint and partially overlapping joins still fail loudly:
        // no silent widening, no Any degradation.
        assert!(unify(union.clone(), TypeTag::Bool, "t").is_err());
        assert!(unify(TypeTag::Bool, union.clone(), "t").is_err());
        let partial = TypeTag::union(vec![TypeTag::String, TypeTag::Bool]);
        assert!(unify(union.clone(), partial.clone(), "t").is_err());
        assert!(unify(TypeTag::Int, TypeTag::String, "t").is_err());
        // A literal set joining a union carrying `STRING` yields the
        // union: the string member covers the whole set.
        let literal = TypeTag::literal_union(vec!["a".to_string(), "b".to_string()]);
        assert!(tags_equal(
            &unify(union.clone(), literal.clone(), "t").expect("literal into string union"),
            &union
        ));
        assert!(tags_equal(
            &unify(literal.clone(), union.clone(), "t").expect("literal into string union"),
            &union
        ));
        // Without a `STRING` member the same join still fails loudly.
        let int_union = TypeTag::union(vec![TypeTag::Int, TypeTag::Bool]);
        assert!(unify(int_union.clone(), literal.clone(), "t").is_err());
        assert!(unify(literal.clone(), int_union, "t").is_err());
        // Compounds carrying literal sets join their nullable unions
        // structurally: `LIST<"a" | "b">` under `LIST<STRING> | NULL`
        // and `MAP<k: "a">` under `MAP<k: STRING> | NULL` fit through
        // the shared exact-shape owner, not a top-level special case.
        let list_union = TypeTag::union(vec![
            TypeTag::ListOf(std::sync::Arc::new(TypeTag::String)),
            TypeTag::Null,
        ]);
        let list_literal = TypeTag::ListOf(std::sync::Arc::new(literal.clone()));
        assert!(tags_equal(
            &unify(list_union.clone(), list_literal.clone(), "t")
                .expect("literal list into nullable string-list union"),
            &list_union
        ));
        assert!(tags_equal(
            &unify(list_literal, list_union.clone(), "t")
                .expect("literal list into nullable string-list union"),
            &list_union
        ));
        let record_field = |ty: TypeTag| {
            TypeTag::Record(
                vec![oxdock_parser::Field {
                    name: "k".to_string(),
                    ty,
                    docs: "",
                    optional: false,
                    default: None,
                    alias: None,
                }]
                .into(),
                false,
            )
        };
        let record_union = TypeTag::union(vec![record_field(TypeTag::String), TypeTag::Null]);
        let record_literal = record_field(TypeTag::literal_union(vec!["a".to_string()]));
        assert!(tags_equal(
            &unify(record_union.clone(), record_literal.clone(), "t")
                .expect("literal record into nullable string-record union"),
            &record_union
        ));
        assert!(tags_equal(
            &unify(record_literal, record_union.clone(), "t")
                .expect("literal record into nullable string-record union"),
            &record_union
        ));
    }

    #[test]
    fn unify_joins_containers_payload_wise() {
        // Branch joins recurse into containers: a mixed
        // literal/templated list (`LIST<STRING>`) meets an
        // all-literal list (`LIST<"ssh" | ...>`) element-wise and
        // widens to `LIST<STRING>`, literal payloads merge, record
        // fields join by name, and payload mismatches still fail
        // naming the enclosing pair.
        let lit = |members: &[&str]| {
            TypeTag::literal_union(members.iter().map(|m| m.to_string()).collect())
        };
        let list_of = |inner: TypeTag| TypeTag::ListOf(std::sync::Arc::new(inner));
        let ssh_args = list_of(lit(&["ssh", "-o", "BatchMode=yes", "orb"]));
        assert!(tags_equal(
            &unify(list_of(TypeTag::String), ssh_args.clone(), "t").expect("mixed meets literal"),
            &list_of(TypeTag::String)
        ));
        assert!(tags_equal(
            &unify(ssh_args.clone(), list_of(TypeTag::String), "t").expect("literal meets mixed"),
            &list_of(TypeTag::String)
        ));
        assert!(tags_equal(
            &unify(list_of(lit(&["a"])), list_of(lit(&["b"])), "t")
                .expect("literal payloads merge"),
            &list_of(lit(&["a", "b"]))
        ));
        let map_of = |inner: TypeTag| TypeTag::MapOf(std::sync::Arc::new(inner));
        assert!(tags_equal(
            &unify(map_of(TypeTag::String), map_of(lit(&["a"])), "t").expect("map payload widens"),
            &map_of(TypeTag::String)
        ));
        let record_k = |ty: TypeTag| {
            TypeTag::Record(
                vec![oxdock_parser::Field {
                    name: "k".to_string(),
                    ty,
                    docs: "",
                    optional: false,
                    default: None,
                    alias: None,
                }]
                .into(),
                false,
            )
        };
        assert!(tags_equal(
            &unify(record_k(lit(&["a"])), record_k(lit(&["b"])), "t").expect("record fields merge"),
            &record_k(lit(&["a", "b"]))
        ));
        assert!(tags_equal(
            &unify(record_k(TypeTag::String), record_k(lit(&["a"])), "t")
                .expect("record field widens"),
            &record_k(TypeTag::String)
        ));
        // Payload mismatches and differing record keys fail loudly.
        let err = unify(list_of(TypeTag::Int), list_of(TypeTag::String), "t")
            .expect_err("int payload must not unify with string payload");
        assert!(
            format!("{err:#}").contains("LIST<INT>"),
            "failure names the enclosing pair: {err:#}"
        );
        let record_j = |ty: TypeTag| {
            TypeTag::Record(
                vec![oxdock_parser::Field {
                    name: "j".to_string(),
                    ty,
                    docs: "",
                    optional: false,
                    default: None,
                    alias: None,
                }]
                .into(),
                false,
            )
        };
        assert!(unify(record_k(TypeTag::Int), record_j(TypeTag::Int), "t").is_err());
        // `HANDLE<VOID>` (join-only task) must not widen into
        // `HANDLE<ANY>`: the `VOID` guard in `unify` runs before the
        // `ANY` arm, so neither order unifies, and the failure names
        // the enclosing handle pair. `VOID` with itself and a
        // widening string payload still join.
        let handle_of = |inner: TypeTag| TypeTag::HandleOf(std::sync::Arc::new(inner));
        let err = unify(handle_of(TypeTag::Void), handle_of(TypeTag::Any), "t")
            .expect_err("void handle must not widen into any handle");
        assert!(
            format!("{err:#}").contains("HANDLE<VOID>"),
            "failure names the enclosing pair: {err:#}"
        );
        let err = unify(handle_of(TypeTag::Any), handle_of(TypeTag::Void), "t")
            .expect_err("any handle must not absorb a void handle");
        assert!(
            format!("{err:#}").contains("HANDLE<VOID>"),
            "failure names the enclosing pair: {err:#}"
        );
        assert!(unify(TypeTag::Void, TypeTag::Any, "t").is_err());
        assert!(unify(TypeTag::Any, TypeTag::Void, "t").is_err());
        assert!(tags_equal(
            &unify(handle_of(TypeTag::Void), handle_of(TypeTag::Void), "t")
                .expect("void handles join"),
            &handle_of(TypeTag::Void)
        ));
        assert!(tags_equal(
            &unify(handle_of(TypeTag::String), handle_of(lit(&["a"])), "t")
                .expect("handle payload widens to string"),
            &handle_of(TypeTag::String)
        ));
    }

    #[test]
    fn exact_rejects_empty_literal_set() {
        // Audit directive 4: a hand-built empty set must not admit
        // vacuously into the set naming it (the subset arm refuses
        // empty actuals, mirroring the empty-union guard).
        let empty_members: std::sync::Arc<[String]> = std::sync::Arc::from([]);
        let empty = TypeTag::LiteralUnion(std::sync::Arc::from(""), empty_members);
        let set = TypeTag::literal_union(vec!["a".to_string()]);
        assert!(
            check_exact_tags(&set, &empty, "t").is_err(),
            "empty actual must not fit a named set vacuously"
        );
        assert!(
            check_exact_tags(&set, &set, "t").is_ok(),
            "the named set itself still fits"
        );
    }

    #[test]
    fn union_covers_rejects_empty_union() {
        // An empty hand-built union covers vacuously under a bare
        // `all`, minting a bottom type the exact gate refuses, so
        // coverage fails closed and joins through it fail loudly.
        let empty = TypeTag::Union(
            std::sync::Arc::from(""),
            std::sync::Arc::from([] as [TypeTag; 0]),
        );
        assert!(!union_covers(&[TypeTag::String], &empty));
        assert!(unify(TypeTag::String, empty.clone(), "t").is_err());
        assert!(unify(empty, TypeTag::String, "t").is_err());
        // The admitted twin still covers: a member union fits the
        // union naming it.
        let string_union = TypeTag::union(vec![TypeTag::String]);
        assert!(union_covers(&[TypeTag::String], &string_union));
    }

    #[test]
    fn infer_template_arg_joins_nested_containers_structurally() {
        // Nested call args join payload-wise, not by flat equality:
        // distinct literals inside maps and lists merge into one
        // precise set instead of degrading the whole arg to bare
        // `LIST`/`MAP` (which would admit anything statically).
        use oxdock_fs::MockFs;
        let fs = MockFs::new();
        let state: ExecState<MockProcessManager> =
            crate::exec::new_state(Box::new(fs), crate::exec::ExecIo::new()).expect("state");
        let mut checker = Checker::new(&state);
        let mut env = Env {
            frames: vec![HashMap::new()],
            module: None,
            env_frames: vec![HashSet::new()],
            func_frames: vec![HashMap::new()],
            import_frames: vec![HashMap::new()],
            harvest_frames: vec![HashMap::new()],
        };
        let scope = Scope {
            label: "test",
            ret: RetCtx::Top,
            loops: 0,
            switches: 0,
            site: None,
            pos: super::super::type_binder::DefSite::unknown(),
            idx: 0,
        };
        for (src, expected) in [
            ("[{k: \"a\"}, {k: \"b\"}]", "LIST<MAP<\"a\" | \"b\">>"),
            ("[[\"a\"], [\"b\"]]", "LIST<LIST<\"a\" | \"b\">>"),
            ("{x: [\"a\"], y: [\"b\"]}", "MAP<LIST<\"a\" | \"b\">>"),
        ] {
            let StaticTy::Ty(tag) = checker
                .infer_template_arg(src, &mut env, &scope, 0)
                .expect("nested arg infers")
            else {
                panic!("{src} must infer a concrete tag");
            };
            assert_eq!(oxdock_parser::render_structural(&tag), expected, "{src}");
        }
        // The bogus twin joins to the set naming the bogus value,
        // so the exact owner rejects it against the declared set
        // while the member twin fits: precision is observable at
        // the shape itself, never laundered through bare `LIST`.
        let expected = TypeTag::ListOf(std::sync::Arc::new(TypeTag::ListOf(std::sync::Arc::new(
            TypeTag::literal_union(vec!["a".to_string(), "b".to_string()]),
        ))));
        for (src, fits) in [
            ("[[\"a\"], [\"b\"]]", true),
            ("[[\"a\"], [\"bogus\"]]", false),
        ] {
            let StaticTy::Ty(tag) = checker
                .infer_template_arg(src, &mut env, &scope, 0)
                .expect("nested arg infers")
            else {
                panic!("{src} must infer a concrete tag");
            };
            assert_eq!(
                check_exact_tags(&expected, &tag, "t").is_ok(),
                fits,
                "{src}"
            );
        }
    }

    /// Single source of truth for test coverage of every TypeTag
    /// constructor. The grammar is deliberately ident-only: `_` is
    /// not an ident, so a wildcard arm is SYNTACTICALLY
    /// inexpressible here -- the bypass an LLM would otherwise reach
    /// for (the compiler even suggests it for E0004) cannot be
    /// written. Representatives are DERIVED from the names, not
    /// authored, so a bogus representative is equally inexpressible.
    /// Each line expands to BOTH an inventory entry and an anchor
    /// match arm, atomically:
    /// - `units`: bare constructors; pattern and representative are
    ///   the constructor itself.
    /// - `shaped`: single-payload constructors with one representative
    ///   payload each; pattern ignores the payload, representative
    ///   wraps it.
    /// - `special`: multi-field constructors with hand-fixed shapes
    ///   (Custom carries a descriptor, Record a field table, Union two
    ///   slots); patterns and representatives are hardcoded in the
    ///   macro body. A new multi-field constructor forces a visible
    ///   macro-body edit.
    ///
    /// Adding any constructor without extending this list breaks
    /// compilation at the invocation below (non-exhaustive anchor),
    /// so coverage can never silently lag the enum. Deleting or
    /// hollowing the anchor is review-visible sabotage, not drift:
    /// it shows up as test deletion in the diff.
    macro_rules! tag_coverage {
        (
            units: [ $($unit:ident),* $(,)? ],
            shaped: [ $($shaped:ident ( $($payload:ident),* )),* $(,)? ],
            special: [ $($special:ident),* $(,)? ]
        ) => {
            fn variant_inventory() -> Vec<TypeTag> {
                vec![
                    $( TypeTag::$unit, )*
                    $( $( TypeTag::$shaped(std::sync::Arc::new(TypeTag::$payload)), )* )*
                    $( special_representative(stringify!($special)), )*
                ]
            }
            // One arm per constructor: payloads nest under their
            // variant, so no arm is shadowed and no constructor is
            // listed twice. Adding a constructor without extending
            // this list breaks compilation here.
            fn anchor_exhaustive(tag: &TypeTag) {
                match tag {
                    $( TypeTag::$unit => {} ),*,
                    $( TypeTag::$shaped(_) => {} ),*,
                    TypeTag::Custom(_) => {},
                    TypeTag::Record(..) => {},
                    TypeTag::Union(..) => {},
                    TypeTag::LiteralUnion(..) => {},
                }
            }
        };
    }
    fn special_representative(which: &str) -> TypeTag {
        match which {
            "Custom" => TypeTag::Custom(oxdock_parser::startup_descriptors()[0].1),
            "Record" => TypeTag::Record(
                vec![oxdock_parser::Field {
                    name: "name".to_string(),
                    ty: TypeTag::String,
                    docs: "",
                    optional: false,
                    default: None,

                    alias: None,
                }]
                .into(),
                false,
            ),
            "Union" => TypeTag::union(vec![TypeTag::Int, TypeTag::String]),
            "LiteralUnion" => TypeTag::literal_union(vec!["x".to_string()]),
            _ => unreachable!(
                "tag_coverage special must name Custom, Record, Union, or LiteralUnion"
            ),
        }
    }
    tag_coverage! {
        units: [String, Int, Float, Bool, Null, List, Map, Pipe, Handle, Void, Duration, Path, Semaphore, Permit, Any],
        shaped: [HandleOf(String, Int, Void, Any), ListOf(Int), MapOf(String)],
        special: [Custom, Record, Union, LiteralUnion]
    }

    /// Tag universe for the subtyping laws: the full constructor
    /// inventory (macro-generated above) plus representative
    /// compounds (`VOID` payloads, nested containers, wider unions).
    fn law_universe() -> Vec<TypeTag> {
        use std::sync::Arc;
        let mut universe = variant_inventory();
        universe.extend([
            TypeTag::HandleOf(Arc::new(TypeTag::Void)),
            TypeTag::HandleOf(Arc::new(TypeTag::Any)),
            TypeTag::HandleOf(Arc::new(TypeTag::Int)),
            TypeTag::HandleOf(Arc::new(TypeTag::ListOf(Arc::new(TypeTag::Int)))),
            TypeTag::HandleOf(Arc::new(TypeTag::Union(
                "INT|STRING".into(),
                vec![TypeTag::Int, TypeTag::String].into(),
            ))),
            TypeTag::HandleOf(Arc::new(TypeTag::Union(
                "INT|STRING|BOOL".into(),
                vec![TypeTag::Int, TypeTag::String, TypeTag::Bool].into(),
            ))),
            TypeTag::ListOf(Arc::new(TypeTag::Union(
                "INT|STRING".into(),
                vec![TypeTag::Int, TypeTag::String].into(),
            ))),
            TypeTag::ListOf(Arc::new(TypeTag::Union(
                "INT|STRING|BOOL".into(),
                vec![TypeTag::Int, TypeTag::String, TypeTag::Bool].into(),
            ))),
            TypeTag::ListOf(Arc::new(TypeTag::ListOf(Arc::new(TypeTag::Int)))),
            TypeTag::MapOf(Arc::new(TypeTag::Union(
                "INT|STRING".into(),
                vec![TypeTag::Int, TypeTag::String].into(),
            ))),
            TypeTag::MapOf(Arc::new(TypeTag::Union(
                "INT|STRING|BOOL".into(),
                vec![TypeTag::Int, TypeTag::String, TypeTag::Bool].into(),
            ))),
            TypeTag::Record(
                vec![
                    oxdock_parser::Field {
                        name: "req".to_string(),
                        ty: TypeTag::ListOf(Arc::new(TypeTag::String)),
                        docs: "",
                        optional: false,
                        default: None,

                        alias: None,
                    },
                    oxdock_parser::Field {
                        name: "opt".to_string(),
                        ty: TypeTag::Int,
                        docs: "",
                        optional: true,
                        default: None,

                        alias: None,
                    },
                ]
                .into(),
                false,
            ),
            // Record presence ladder for transitivity: empty admits
            // into optional-only, optional admits into nothing
            // required, and a defaulted required field admits only
            // from itself or a required actual. No chain may skip
            // the middle rung.
            TypeTag::Record(vec![].into(), false),
            TypeTag::Record(
                vec![oxdock_parser::Field {
                    name: "x".to_string(),
                    ty: TypeTag::Int,
                    docs: "",
                    optional: true,
                    default: None,
                    alias: None,
                }]
                .into(),
                false,
            ),
            TypeTag::Record(
                vec![oxdock_parser::Field {
                    name: "x".to_string(),
                    ty: TypeTag::Int,
                    docs: "",
                    optional: false,
                    default: Some(oxdock_parser::Value::int(5)),
                    alias: None,
                }]
                .into(),
                false,
            ),
            // Open records for transitivity: closed admits into the
            // open twin, open admits into neither its closed twin nor
            // any shape requiring pinned fields it does not declare.
            // No chain may cross the open boundary into a closed shape.
            TypeTag::Record(
                vec![
                    oxdock_parser::Field {
                        name: "req".to_string(),
                        ty: TypeTag::ListOf(Arc::new(TypeTag::String)),
                        docs: "",
                        optional: false,
                        default: None,
                        alias: None,
                    },
                    oxdock_parser::Field {
                        name: "opt".to_string(),
                        ty: TypeTag::Int,
                        docs: "",
                        optional: true,
                        default: None,
                        alias: None,
                    },
                ]
                .into(),
                true,
            ),
            TypeTag::Record(
                vec![oxdock_parser::Field {
                    name: "x".to_string(),
                    ty: TypeTag::Int,
                    docs: "",
                    optional: false,
                    default: None,
                    alias: None,
                }]
                .into(),
                true,
            ),
            // Open-actual optional transitivity counterexample: the
            // closed record admits into the open `{x}` record, but
            // that open record must not admit into a shape pinning
            // `y` optional at a concrete type (an extra `y` key may
            // carry any type at runtime). Pinning `y?: ANY` admits.
            // No chain may skip the conflicting field.
            TypeTag::Record(
                vec![
                    oxdock_parser::Field {
                        name: "x".to_string(),
                        ty: TypeTag::Int,
                        docs: "",
                        optional: false,
                        default: None,
                        alias: None,
                    },
                    oxdock_parser::Field {
                        name: "y".to_string(),
                        ty: TypeTag::String,
                        docs: "",
                        optional: false,
                        default: None,
                        alias: None,
                    },
                ]
                .into(),
                false,
            ),
            TypeTag::Record(
                vec![oxdock_parser::Field {
                    name: "x".to_string(),
                    ty: TypeTag::Int,
                    docs: "",
                    optional: false,
                    default: None,
                    alias: None,
                }]
                .into(),
                true,
            ),
            TypeTag::Record(
                vec![
                    oxdock_parser::Field {
                        name: "x".to_string(),
                        ty: TypeTag::Int,
                        docs: "",
                        optional: false,
                        default: None,
                        alias: None,
                    },
                    oxdock_parser::Field {
                        name: "y".to_string(),
                        ty: TypeTag::Int,
                        docs: "",
                        optional: true,
                        default: None,
                        alias: None,
                    },
                ]
                .into(),
                true,
            ),
            TypeTag::Record(
                vec![
                    oxdock_parser::Field {
                        name: "x".to_string(),
                        ty: TypeTag::Int,
                        docs: "",
                        optional: false,
                        default: None,
                        alias: None,
                    },
                    oxdock_parser::Field {
                        name: "y".to_string(),
                        ty: TypeTag::Any,
                        docs: "",
                        optional: true,
                        default: None,
                        alias: None,
                    },
                ]
                .into(),
                true,
            ),
            TypeTag::Union(
                "INT|STRING|BOOL".into(),
                vec![TypeTag::Int, TypeTag::String, TypeTag::Bool].into(),
            ),
            TypeTag::Union(
                "LIST<INT>|MAP<STRING>".into(),
                vec![
                    TypeTag::ListOf(Arc::new(TypeTag::Int)),
                    TypeTag::MapOf(Arc::new(TypeTag::String)),
                ]
                .into(),
            ),
            // Literal sets for the subtyping laws: singleton and pair
            // sets widen to `STRING`, narrow inside wider sets, and
            // nest inside containers like any sibling shape.
            TypeTag::literal_union(vec!["a".to_string()]),
            TypeTag::literal_union(vec!["a".to_string(), "b".to_string()]),
            TypeTag::ListOf(Arc::new(TypeTag::literal_union(vec!["a".to_string()]))),
        ]);
        universe
    }

    // NOTE: no duplicates test here on purpose. The macro above makes
    // omission impossible (anchor fails compilation) and duplication
    // harmless (laws are universal quantifications; running one twice
    // changes nothing). Payload variety inside `shaped` (VOID/ANY
    // payloads) is intentional and pinned by the dedicated handle
    // laws below, which hardcode their tags rather than relying on
    // inventory membership -- so eroding the list cannot silently
    // weaken them. What remains is review-visible diff, not drift.
    #[test]
    fn anchor_covers_inventory() {
        // Ties the two macro outputs together at runtime: every
        // inventoried tag passes through the exhaustive anchor.
        // (Compile-time exhaustiveness is what forces future arms;
        // this asserts the pairing stays live.)
        for tag in variant_inventory() {
            anchor_exhaustive(&tag);
        }
    }

    #[test]
    fn subtyping_is_reflexive() {
        for tag in law_universe() {
            assert!(
                identity_admits(&tag, &tag),
                "must admit itself: {}",
                render_structural(&tag)
            );
        }
    }

    #[test]
    fn void_is_bottom() {
        // VOID unifies only with VOID: it never flows into a value
        // slot, not even ANY.
        for tag in law_universe() {
            let is_void = matches!(tag, TypeTag::Void);
            assert_eq!(
                identity_admits(&TypeTag::Void, &tag),
                is_void,
                "VOID actual vs {}",
                render_structural(&tag)
            );
            assert_eq!(
                identity_admits(&tag, &TypeTag::Void),
                is_void,
                "{} actual vs VOID",
                render_structural(&tag)
            );
        }
    }

    #[test]
    fn any_declared_is_top_for_values() {
        for tag in law_universe() {
            if matches!(tag, TypeTag::Void) {
                continue;
            }
            assert!(
                identity_admits(&tag, &TypeTag::Any),
                "{} must flow into ANY",
                render_structural(&tag)
            );
        }
    }

    #[test]
    fn any_actual_admits_nothing_concrete() {
        // An untyped value never satisfies a concrete contract (the
        // LET-gate rule); only ANY itself admits it.
        for tag in law_universe() {
            assert_eq!(
                identity_admits(&TypeTag::Any, &tag),
                matches!(tag, TypeTag::Any),
                "ANY actual vs {}",
                render_structural(&tag)
            );
        }
    }

    #[test]
    fn handle_bare_is_any_payload() {
        // The isomorphism both ways, VOID exclusion included: bare
        // HANDLE behaves exactly as HANDLE<ANY>.
        use std::sync::Arc;
        for payload in [TypeTag::String, TypeTag::Int, TypeTag::Void, TypeTag::Any] {
            let shaped = TypeTag::HandleOf(Arc::new(payload));
            assert_eq!(
                identity_admits(&shaped, &TypeTag::Handle),
                identity_admits(&shaped, &TypeTag::HandleOf(Arc::new(TypeTag::Any))),
                "shaped->bare must equal shaped->HANDLE<ANY>: {}",
                render_structural(&shaped)
            );
            assert!(
                !identity_admits(
                    &TypeTag::HandleOf(Arc::new(TypeTag::Void)),
                    &TypeTag::Handle
                ),
                "HANDLE<VOID> must never erase to HANDLE"
            );
        }
        assert!(identity_admits(
            &TypeTag::Handle,
            &TypeTag::HandleOf(Arc::new(TypeTag::Any))
        ));
        assert!(!identity_admits(
            &TypeTag::Handle,
            &TypeTag::HandleOf(Arc::new(TypeTag::String))
        ));
    }

    #[test]
    fn subtyping_is_transitive() {
        // Fuzz the preorder law over the whole universe: if a admits
        // into b and b into c, a must admit into c. A blind `=> true`
        // arm or a misplaced ANY check breaks this combinatorically,
        // so inconsistent admission rules cannot hide behind a few
        // hand-picked cases. VOID is excluded only as an endpoint the
        // bottom law already pins (VOID admits nothing, nothing
        // admits VOID except VOID).
        let universe = law_universe();
        for a in &universe {
            for b in &universe {
                if !identity_admits(a, b) {
                    continue;
                }
                for c in &universe {
                    if !identity_admits(b, c) {
                        continue;
                    }
                    assert!(
                        identity_admits(a, c),
                        "transitivity violated: {} <: {} <: {} but {} !<: {}",
                        render_structural(a),
                        render_structural(b),
                        render_structural(c),
                        render_structural(a),
                        render_structural(c)
                    );
                }
            }
        }
    }

    #[test]
    fn union_subtyping_is_covariant() {
        let narrow = TypeTag::Union(
            "INT|STRING".into(),
            vec![TypeTag::Int, TypeTag::String].into(),
        );
        let wide = TypeTag::Union(
            "INT|STRING|BOOL".into(),
            vec![TypeTag::Int, TypeTag::String, TypeTag::Bool].into(),
        );
        assert!(identity_admits(&TypeTag::Int, &narrow));
        assert!(identity_admits(&TypeTag::String, &narrow));
        assert!(!identity_admits(&TypeTag::Bool, &narrow));
        assert!(identity_admits(&narrow, &wide));
        assert!(!identity_admits(&wide, &narrow));
        assert!(!identity_admits(&narrow, &TypeTag::Int));
    }

    #[test]
    fn structural_tags_equal_is_recursively_order_free() {
        use std::sync::Arc;
        let rec = |fields: Vec<(&str, TypeTag)>| {
            TypeTag::Record(
                fields
                    .into_iter()
                    .map(|(name, ty)| oxdock_parser::Field {
                        name: name.to_string(),
                        ty,
                        docs: "",
                        optional: false,
                        default: None,
                        alias: None,
                    })
                    .collect::<Vec<_>>()
                    .into(),
                false,
            )
        };
        let inner_ab = rec(vec![("a", TypeTag::Int), ("b", TypeTag::Int)]);
        let inner_ba = rec(vec![("b", TypeTag::Int), ("a", TypeTag::Int)]);
        assert!(!tags_equal(&inner_ab, &inner_ba));
        assert!(structural_tags_equal(&inner_ab, &inner_ba));
        let outer_ab = rec(vec![("nested", inner_ab.clone())]);
        let outer_ba = rec(vec![("nested", inner_ba.clone())]);
        assert!(structural_tags_equal(&outer_ab, &outer_ba));
        let list_ab = TypeTag::ListOf(Arc::new(inner_ab.clone()));
        let list_ba = TypeTag::ListOf(Arc::new(inner_ba.clone()));
        assert!(structural_tags_equal(&list_ab, &list_ba));
        let map_ab = TypeTag::MapOf(Arc::new(inner_ab.clone()));
        let map_ba = TypeTag::MapOf(Arc::new(inner_ba.clone()));
        assert!(structural_tags_equal(&map_ab, &map_ba));
        let union_ab = TypeTag::union(vec![TypeTag::Int, TypeTag::String]);
        let union_ba = TypeTag::union(vec![TypeTag::String, TypeTag::Int]);
        assert!(structural_tags_equal(&union_ab, &union_ba));
        assert!(!structural_tags_equal(
            &inner_ab,
            &rec(vec![("a", TypeTag::Int)])
        ));
        // The open flag is part of the shape: identical fields with
        // different flags never compare equal, twins compare equal.
        let open_ab = TypeTag::Record(
            vec![
                oxdock_parser::Field {
                    name: "a".to_string(),
                    ty: TypeTag::Int,
                    docs: "",
                    optional: false,
                    default: None,
                    alias: None,
                },
                oxdock_parser::Field {
                    name: "b".to_string(),
                    ty: TypeTag::Int,
                    docs: "",
                    optional: false,
                    default: None,
                    alias: None,
                },
            ]
            .into(),
            true,
        );
        assert!(!structural_tags_equal(&inner_ab, &open_ab));
        assert!(!tags_equal(&inner_ab, &open_ab));
        assert!(structural_tags_equal(&open_ab, &open_ab.clone()));
        assert!(identity_admits(&inner_ab, &open_ab));
        assert!(!identity_admits(&open_ab, &inner_ab));
    }

    #[test]
    fn bare_map_union_preserves_bad_record() {
        // (Record, Map) union preservation directly: bare MAP cannot be
        // declared (the declaration gate rejects it), so no script-level
        // FUNC param can carry it; exercise check_exact with synthetic
        // tags. A bad record sibling is never erased by the deferring
        // Map arm, while a good record sibling still defers cleanly.
        use oxdock_fs::MockFs;
        use oxdock_process::MockProcessManager;
        let fs = MockFs::new();
        let state: ExecState<MockProcessManager> =
            crate::exec::new_state(Box::new(fs), crate::exec::ExecIo::new()).expect("state");
        let mut checker = Checker::new(&state);
        let field = |name: &str, ty: TypeTag| oxdock_parser::Field {
            name: name.to_string(),
            ty,
            docs: "",
            optional: false,
            default: None,
            alias: None,
        };
        let target = TypeTag::Record(vec![field("req", TypeTag::Int)].into(), false);
        let bad = TypeTag::Record(vec![field("req", TypeTag::String)].into(), false);
        let good = TypeTag::Record(vec![field("req", TypeTag::Int)].into(), false);
        assert!(checker.check_exact(&target, &TypeTag::Map, "ctx").is_ok());
        assert!(
            checker
                .check_exact(&target, &TypeTag::union(vec![bad, TypeTag::Map]), "ctx")
                .is_err()
        );
        assert!(
            checker
                .check_exact(&target, &TypeTag::union(vec![good, TypeTag::Map]), "ctx")
                .is_ok()
        );
    }

    #[test]
    fn check_exact_handles_mirror_compatible() {
        // The element gate agrees with the canonical relation:
        // shaped satisfies bare unless VOID; bare satisfies only
        // bare or ANY-payload. One documented divergence: ANY
        // payloads defer to the runtime walk (expected ANY or actual
        // ANY passes), exactly like LIST<ANY> vs LIST<STRING> — the
        // strict identity admission (can_coerce_static under
        // IdentityOnly) has no such deferral by design.
        use oxdock_fs::MockFs;
        let fs = MockFs::new();
        let state: ExecState<MockProcessManager> =
            crate::exec::new_state(Box::new(fs), crate::exec::ExecIo::new()).expect("state");
        let mut checker = Checker::new(&state);
        use std::sync::Arc;
        let string_handle = || TypeTag::HandleOf(Arc::new(TypeTag::String));
        let void_handle = || TypeTag::HandleOf(Arc::new(TypeTag::Void));
        let any_handle = || TypeTag::HandleOf(Arc::new(TypeTag::Any));
        assert!(
            checker
                .check_exact(&TypeTag::Handle, &string_handle(), "ctx")
                .is_ok()
        );
        assert!(
            checker
                .check_exact(&TypeTag::Handle, &void_handle(), "ctx")
                .is_err()
        );
        assert!(
            checker
                .check_exact(&string_handle(), &string_handle(), "ctx")
                .is_ok()
        );
        assert!(
            checker
                .check_exact(&string_handle(), &any_handle(), "ctx")
                .is_ok()
        );
        assert!(
            checker
                .check_exact(&any_handle(), &TypeTag::Handle, "ctx")
                .is_ok()
        );
        assert!(
            checker
                .check_exact(&string_handle(), &TypeTag::Handle, "ctx")
                .is_err()
        );
        assert!(
            checker
                .check_exact(&void_handle(), &TypeTag::Handle, "ctx")
                .is_err()
        );
    }

    #[test]
    fn unit_imports_from_directives_reads_compiled_defining() {
        // Single consumer of the compiled graph: targets ride the
        // compiled `defining` keys, never re-resolve; non-unit-top
        // sites never seed; truncation filters by `step_idx`.
        use super::super::closure::{ImportDirective, ImportSiteId, SitedDirective, UnitId};
        let table = oxdock_parser::ModuleTable::default();
        let directives = vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                defining: Some("lib.oxfile".to_string()),
                directive: ImportDirective::FileFull {
                    path: "lib.oxfile".to_string(),
                    alias: "L".to_string(),
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 1,
                is_unit_top: false,
                guard: None,
                defining: Some("lib.oxfile".to_string()),
                directive: ImportDirective::FileFull {
                    path: "lib.oxfile".to_string(),
                    alias: "NEST".to_string(),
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
                directive: ImportDirective::FileFull {
                    path: "missing.oxfile".to_string(),
                    alias: "M".to_string(),
                    span: oxdock_diagnostics::Span::default(),
                },
            },
        ];
        let mut targets = HashMap::new();
        unit_imports_from_directives(&directives, &table, &mut targets, None);
        assert_eq!(
            targets["L"][0].file.as_deref(),
            Some("lib.oxfile"),
            "compiled defining serves the target"
        );
        assert!(
            targets["L"][0].host.is_none(),
            "resolved file leaves no host fallback"
        );
        assert!(
            !targets.contains_key("NEST"),
            "non-unit-top sites never seed the table"
        );
        assert_eq!(
            targets["M"][0].file, None,
            "unresolvable defining falls back, never resolves"
        );
        assert_eq!(
            targets["M"][0].host.as_deref(),
            Some("missing.oxfile"),
            "missing file falls back to host"
        );
        let mut cut = HashMap::new();
        unit_imports_from_directives(&directives, &table, &mut cut, Some(2));
        assert!(
            cut.contains_key("L"),
            "pre-call import stays in the truncated overlay"
        );
        assert!(
            !cut.contains_key("M"),
            "post-call import stays out of the truncated overlay"
        );
    }

    #[test]
    fn null_compare_target_rejects_ordering_and_reads_typeof_rpn() {
        let var_x = || Expr::Var {
            name: "$x".to_string(),
        };
        // AST ordering comparisons never narrow: only Eq/Ne assert
        // or deny equality with null.
        for op in [CompareOp::Lt, CompareOp::Le, CompareOp::Gt, CompareOp::Ge] {
            let cond = Expr::Compare {
                op,
                left: Box::new(var_x()),
                right: Box::new(Expr::Literal(Value::null())),
            };
            assert!(
                null_compare_target(&cond, true).is_none(),
                "{op:?} must not narrow"
            );
        }
        let cond = Expr::Compare {
            op: CompareOp::Eq,
            left: Box::new(var_x()),
            right: Box::new(Expr::Literal(Value::null())),
        };
        assert!(matches!(
            null_compare_target(&cond, true),
            Some((NullTarget::Var(_), true))
        ));
        // `TYPE_OF($x)` comparisons compile to four-op RPN with a
        // qualified call head.
        let typeof_rpn = |op: MathOp| {
            Expr::CompiledMath(vec![
                MathOp::Load {
                    name: "$x".to_string(),
                },
                MathOp::Call {
                    name: "STD::TYPE_OF".to_string(),
                    arity: 1,
                },
                MathOp::PushConst(Value::string("NULL".to_string())),
                op,
            ])
        };
        assert!(matches!(
            null_compare_target(&typeof_rpn(MathOp::Ne), true),
            Some((NullTarget::Var(_), false))
        ));
        assert!(null_compare_target(&typeof_rpn(MathOp::Lt), true).is_none());
        // Foreign qualified TYPE_OF heads never narrow: only the
        // bare builtin and `STD::TYPE_OF` do.
        let foreign_rpn = Expr::CompiledMath(vec![
            MathOp::Load {
                name: "$x".to_string(),
            },
            MathOp::Call {
                name: "MOD::TYPE_OF".to_string(),
                arity: 1,
            },
            MathOp::PushConst(Value::string("NULL".to_string())),
            MathOp::Ne,
        ]);
        assert!(
            null_compare_target(&foreign_rpn, true).is_none(),
            "MOD::TYPE_OF must not narrow"
        );
        let foreign_call = Expr::Compare {
            op: CompareOp::Ne,
            left: Box::new(Expr::Call {
                name: "OTHER::TYPE_OF".to_string(),
                args: vec![var_x()],
            }),
            right: Box::new(Expr::Literal(Value::string("NULL".to_string()))),
        };
        assert!(
            null_compare_target(&foreign_call, true).is_none(),
            "OTHER::TYPE_OF must not narrow"
        );
        let bare_call = Expr::Compare {
            op: CompareOp::Ne,
            left: Box::new(Expr::Call {
                name: "TYPE_OF".to_string(),
                args: vec![var_x()],
            }),
            right: Box::new(Expr::Literal(Value::string("NULL".to_string()))),
        };
        assert!(matches!(
            null_compare_target(&bare_call, true),
            Some((NullTarget::Var(_), false))
        ));
        // A bare TYPE_OF shadowed by a script function (resolution
        // through the checker tables) must not narrow.
        assert!(
            null_compare_target(&bare_call, false).is_none(),
            "shadowed bare TYPE_OF must not narrow"
        );
    }
}
