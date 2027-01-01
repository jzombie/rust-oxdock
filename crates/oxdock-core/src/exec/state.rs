use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use super::diagnostics as state_diag;
use oxdock_diagnostics::{Diagnostic, DiagnosticResult};
use oxdock_fs::{CargoScratch, GuardedPath, WorkspaceFs, WorkspaceSelection};
use oxdock_parser::{
    GuardExpr, KEYWORD_TYPE, LIST_TYPE_NAME, MODULE_SEPARATOR, Step, TypeTag, Value, sigil_var,
};
use oxdock_process::{BackgroundHandle, CancelHub, CommandContext, ProcessManager};

use super::exit::exit_code_of_diag;
use super::io::{ExactCapture, ExecIo, SlidingWindow, TeeStream};
use super::native::FunctionRegistry;
use oxdock_pipe::KeeperGuard;

/// Maximum nested function-call depth. Guards the host thread stack against
/// runaway recursion; the error names the function that overflowed.
pub(super) const MAX_CALL_DEPTH: usize = 64;

/// Retained finished-task cap. Bounds `named_tasks` tombstones plus
/// their tail buffers in long-lived sessions: spawning past the cap
/// evicts the oldest finished entry. Running entries are never evicted.
pub(super) const MAX_RETAINED_FINISHED: usize = 128;

/// Live-task concurrency cap. Enforced globally through the shared
/// counter below: any ASYNC spawn, in any nested worker, sees the
/// same count. Refusal is backpressure, not silent kills and not an
/// unbounded queue.
pub const MAX_RUNNING_TASKS: usize = 64;

/// RAII slot for the global live-task count. Created first inside
/// every ASYNC worker thread; dropping on return or unwind releases
/// the slot. The count therefore tracks threads actually alive, never
/// table entries, so un-awaited finished tasks cannot squat slots and
/// nested workers cannot bypass the cap.
pub(super) struct TaskSlotGuard {
    counter: Arc<AtomicU64>,
}

impl TaskSlotGuard {
    pub(super) fn new(counter: Arc<AtomicU64>) -> Self {
        Self { counter }
    }
}

impl Drop for TaskSlotGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Per-stream live tail cap for background tasks. Matches the
/// foreground capture scale: the same never-grows guarantee.
const TASK_TAIL_CAP: usize = 64 * 1024;

/// Single message shape for every refused `CONST` write: `$var = <expr>`
/// reassignment, `LIST_APPEND`, `MAP_SET`/`MERGE_MAPS`, and frozen-buffer
/// render this prefix, so tests and diagnostics match one string.
/// Free function (not a method) so host-function extractors and
/// macro-generated wrappers share it without a state handle.
pub fn const_mutation_error(what: &str) -> Diagnostic {
    state_diag::eval_const_mutation(what)
}

/// Execution state for one script run. Public so hosts can register
/// functions and introspect listings; all fields stay crate-private so the
/// scope, recursion-budget, and task invariants cannot be broken from outside.
pub struct ExecState<P: ProcessManager> {
    pub(super) fs: Box<dyn WorkspaceFs>,
    /// Pre-reserved guarded scratch dir (session temp for child
    /// writes). Opaque [`CargoScratch`]: renderable for the child
    /// environment but not nameable as a `&GuardedPath`, so host code
    /// cannot `ensure()` or `create_dir_all` it. The child `cargo` creates it on demand.
    pub(super) cargo_scratch: CargoScratch,
    /// Pure session seed from [`oxdock_process::seed_defaults`], stored at
    /// init alongside the layered `envs`. `ISOLATED` resets clone this
    /// (not the layered map), and transport sanitize diffs against it.
    /// Built once: re-seeding would re-read host fallbacks and break
    /// state stability.
    pub(super) seed: Arc<HashMap<String, String>>,
    pub(super) cwd: GuardedPath,
    pub(super) envs: Arc<HashMap<String, String>>,
    /// Each entry is the script env as it stood at that block's entry, so
    /// the block allowlist resolves against the enclosing scope even as
    /// the live envs are scrubbed underneath. Nesting snapshots the
    /// already-scrubbed parent, so narrowing is monotonic by
    /// construction. Cloned (not reset) by `fork()` so tasks spawned
    /// inside a block inherit its scrub.
    pub(super) isolated_stack: Vec<Arc<HashMap<String, String>>>,
    pub(super) bg_children: Vec<BgChild>,
    pub(super) scope_stack: Vec<ScopeSnapshot>,
    /// Lexical scope cursor mirroring `scope_stack` 1:1 (pushed/popped
    /// together, so nesting can never drift; `fork` retains the
    /// spawner's prefix while resetting `scope_stack`, so forked
    /// tasks may hold `scope_marks.len() >= scope_stack.len()`).
    /// The unit root is the implicit base (never pushed, see
    /// `seed_unit_root`); every entry is a pushed frame. Unmapped
    /// frames carry `None` so deeper lookups from them miss instead
    /// of aliasing a foreign scope.
    pub(super) scope_marks: Vec<ScopeFrameMark>,
    /// Per-unit live scopes: unit key to the `ScopeId` bits of frames
    /// currently executing in that unit. Set on scope entry (after the
    /// guard passes), cleared on scope exit; cross-unit calls mark
    /// only the callee's set, so ambient isolation matches the
    /// existing frame parking. Cloned (not reset) by `fork()` so an
    /// async child starts from its spawner's live scopes.
    pub(super) active_scopes: HashMap<String, super::type_binder::ScopeSet>,
    pub(super) io: ExecIo,
    /// Pre-registered SlidingWindow observers for stream assertion steps.
    /// Keyed by (generation, step index). TeeWriter pushes every chunk to all windows.
    pub(super) assert_windows: Arc<Mutex<HashMap<(usize, usize), SlidingWindow>>>,
    /// Same observer map fed by the stderr tee for `ASSERT_CONTAINS stderr`.
    pub(super) assert_windows_stderr: Arc<Mutex<HashMap<(usize, usize), SlidingWindow>>>,
    /// Exact-match stdout accumulators for `ASSERT_EQ`/`ASSERT_NE stdout`, keyed by
    /// generation and fed by the same tee. Entries allocated during
    /// pre-registration observe bytes from scope entry; the common
    /// top-level case therefore sees trial-cumulative output.
    pub(super) exact_stdout: Arc<Mutex<HashMap<usize, ExactCapture>>>,
    /// Variable scopes for $variable bindings (FOR loops, LET assignments).
    /// Innermost scope is last. Variables are looked up from innermost to outermost.
    /// Each entry carries its declared type name alongside the value.
    pub(super) var_scopes: Vec<HashMap<String, (TypeTag, Value)>>,
    /// `CONST` names per variable scope frame, pushed and popped in
    /// lockstep with `var_scopes`. A name present here refuses `$var = <expr>`
    /// reassignment, `LIST_APPEND`, and rebinding; the value-level frozen flag
    /// additionally refuses writes through `LET`-bound aliases.
    pub(super) const_scopes: Vec<HashSet<String>>,
    /// Name directory for type resolution: startup descriptors plus the
    /// run's host descriptors. Embedded snapshot so LSP queries types
    /// without instantiating `ExecState<P>`. Each entry carries its
    /// owning module (`""` for startup globals).
    pub(crate) type_env: TypeSnapshot,
    /// Module-shared state stashed at registration, keyed by owning
    /// module name plus value type. Bodies fetch it through
    /// `StepCtx::module_state` instead of hand-built closures, so
    /// every entry can stay `#[oxdock_func]`.
    pub(super) module_states:
        HashMap<(String, std::any::TypeId), Arc<dyn std::any::Any + Send + Sync>>,
    /// Cancellation token for background thread teardown.
    #[allow(dead_code)]
    pub(super) cancel_token: Arc<AtomicBool>,
    /// Event hub fanning the same cancellation to pump supervisors.
    /// Marked everywhere the token is stored, so blocking pumps wake
    /// without polling. Forks get a fresh hub with their fresh token.
    #[allow(dead_code)]
    pub(super) cancel_hub: Arc<CancelHub>,
    /// Handle to the currently executing foreground OS process, so
    /// ThreadJoinHandle::kill() can interrupt a blocking wait().
    #[allow(dead_code)]
    pub(super) active_process: Arc<Mutex<Option<Box<dyn BackgroundHandle>>>>,
    /// Named task registry for AWAIT/CANCEL support. Shared across subscopes
    /// via Arc. Each entry is a synchronized state machine (`TaskEntry`):
    /// the handle lives inside the entry so `CANCEL` can synchronously tear
    /// down a task even while a concurrent `AWAIT` is waiting on it.
    /// Entries are retained as `Cancelled`/`Completed` tombstones so later
    /// `AWAIT`/`CANCEL` report precise errors instead of `TaskNotFound`.
    #[allow(dead_code)]
    pub(super) named_tasks: Arc<Mutex<HashMap<u64, Arc<TaskEntry>>>>,
    /// Counter for generating unique task IDs. Shared across subscopes via Arc.
    #[allow(dead_code)]
    pub(super) next_task_id: Arc<AtomicU64>,
    /// Shared live-task count across every forked worker. Forks clone
    /// the `Arc`, so nested spawns see the same total: the cap is
    /// global, not per scope. Incremented atomically at allocation,
    /// released by the worker thread's slot guard on exit.
    pub(super) live_tasks: Arc<AtomicU64>,
    /// Whether we're inside an ASYNC block thread. When true, `handlers::run()`
    /// spawns in background mode so the handle can be registered for cancellation.
    pub(super) inside_async: bool,
    /// Step-indexed keeper expiry for one `ASYNC` worker. Each guard pins a
    /// pipe the worker produces to, bridging the spawn-to-first-attach
    /// window and every transient gap between producer steps. Guards keyed
    /// to step `k` drop when the worker completes its top-level step `k`
    /// (matched by slice identity, so nested bodies never discharge them);
    /// leftovers drop with the worker thread. Always `None` outside
    /// workers; `fork` never inherits it.
    pub(super) keeper_expiry: Option<KeeperExpiry>,
    /// Whether `handlers::run()` must spawn in background mode so the handle
    /// registers in `active_process` for cancellation. Set while a `TIMEOUT`
    /// body executes on the current thread so the deadline watcher can kill
    /// a blocking foreground process. Unlike `inside_async`, this does not
    /// affect end-of-pipeline named-task reaping.
    pub(super) cancellable: bool,
    /// Shell-form `RUN` argument resolution in progress: while set,
    /// string-literal template expansion (`expand_string`) fails
    /// closed on `LIST` placeholders instead of space-joining into
    /// shell text. Set only by the `RUN` resolve owners, inherited
    /// by inline blocks (same state), cleared across script `FUNC`
    /// boundaries and in `fork` (async children start clean; their
    /// own `RUN` steps set it again).
    pub(super) in_run_shell_arg: bool,
    /// Scope floor for the end-of-body reaper: task ids at or above this
    /// joined at scope end, older ones ignored. Set only by `TIMEOUT`
    /// (snapshot of the task-id counter at scope entry), so a worker the
    /// body leaves running gets up to the deadline while pre-existing
    /// tasks keep running past the scope. `None` joins everything: the
    /// pipeline top and every other scope.
    pub(super) reap_floor: Option<u64>,
    /// The single function registry: DSL `FUNC` definitions, builtins, and
    /// host extensions. Script entries scope lexically through the
    /// registry's own frames (managed by `push_scope`/`pop_scope`);
    /// native entries persist. Shared across `fork()` via clone.
    pub(super) functions: FunctionRegistry<P>,
    /// Entry script file (#115), when the run started from a file: base
    /// for top-level relative `IMPORT` paths. `None` for stdin and inline
    /// runs (imports resolve against the workspace root).
    pub(super) entry_file: Option<GuardedPath>,
    /// Active file-import chain (#115), innermost last: cycle detection
    /// names the full chain, and the importer dir is the top's parent.
    pub(super) import_stack: Vec<GuardedPath>,
    /// One file module per resolved import path (#115): parse once,
    /// validate once, initialize once. Every alias is a view onto the
    /// same record and the same shared state.
    pub(super) modules: HashMap<String, ModuleRecord>,
    /// Active module context (#115), innermost last: `Some(key)` while
    /// module-owned code runs (init body or module-owned `FUNC`),
    /// `None` past an entry-function boundary (entry `FUNC`s stay
    /// params-only and never see module state). Reads and mutations
    /// consult the topmost `Some` store after lexical frames miss.
    pub(super) module_stack: Vec<Option<String>>,
    /// Executed unit-top import sites per unit: the `ImportSiteId`
    /// bits for imports that actually ran at unit top level.
    /// Function-local imports land on the innermost
    /// [`ExecState::call_site_frames`] entry instead, and block
    /// imports on [`ExecState::scope_site_frames`], so neither leaks
    /// past its boundary. Alias targets and harvest bindings project
    /// from these sites plus the retained directives, never from
    /// stored maps.
    pub(super) executed_import_sites: HashMap<String, super::closure::ImportSiteSet>,
    /// Live block-level executed import sites, innermost last: one
    /// entry per live lexical scope that executed an `IMPORT`, tagged
    /// with the scope-stack depth and importing unit. `pop_scope`
    /// reaps deeper frames; `fork` flattens live frames into the
    /// child's unit-top set. Single owner for block site tracking;
    /// alias and harvest reads project from these bits.
    pub(super) scope_site_frames: Vec<ScopeSiteFrame>,
    /// Compile-once bound program per unit key (`"entry"` for the
    /// entry script, file keys for modules): directives for
    /// `ScopeGraph` filtering plus bound declarations, signatures,
    /// return proofs, and scope graphs retained from `ClosureGraph`
    /// instead of dropped, so runtime reads bound tags without
    /// re-parsing. One struct (never parallel maps) so retention
    /// cannot drift between introspection and execution.
    /// Immutable after `compile_closure`: shared via `Arc` so
    /// `fork()` clones cheaply.
    pub(super) closure: Arc<RetainedClosure>,
    /// Active function-call import frames: one entry per live
    /// [`call_func_value`](super::handlers::call_func_value) invocation,
    /// holding that invocation's executed import sites. The innermost
    /// frame for the active unit shadows unit-top sites exactly like
    /// the static per-function overlays shadow the unit imports;
    /// popping on return restores the caller's view. Each frame
    /// records the scope-stack depth at call entry: imports execute
    /// into the call frame only at that depth (the body's own top
    /// level), while deeper block scopes record into
    /// [`ExecState::scope_site_frames`] so they unwind on block exit.
    pub(super) call_site_frames: Vec<CallSiteFrame>,
    /// Frame-2..N floor (#322): `functions.scopes` index at which the
    /// current module call (or init) body starts. Nested-frame lookup
    /// walks down to this floor and no further, so caller frames from
    /// other units are unreachable by construction. Pushed alongside
    /// `call_site_frames` (and init scopes) on every path. Entry
    /// calls walk all live frames: with inits popped, every live
    /// frame is entry-owned by construction.
    pub(super) func_floors: Vec<usize>,
    /// Parse-time module table (#115): imported files parse with the same
    /// table as the entry script.
    pub(super) module_table: oxdock_parser::ModuleTable,
    /// Current nested function-call depth on this thread. Enforced against
    /// `MAX_CALL_DEPTH`; cloned (not reset) by `fork()` so async children
    /// inherit the caller's depth budget.
    pub(super) call_depth: usize,
    /// Executed `INHERIT_ENV` keys per live module init, innermost last.
    /// Pushed empty before the init body runs and popped after, so
    /// `inherit_env` records keys as they actually execute under their
    /// guards instead of re-scanning steps against final envs.
    pub(super) init_inherit_stack: Vec<Vec<String>>,
    /// Scope-stack depths that are module-init top levels, innermost
    /// last: `ensure_module_init` (`super::import`) pushes its isolation
    /// scope here so `record_executed_alias` can tell a module's own
    /// top level (unit-top, like the entry's) from a lexical block
    /// (scope frame, unwinds on exit). Nested inits nest strictly,
    /// so depths never repeat while live; `fork` clears it (the
    /// child's scopes restart empty).
    pub(super) init_scope_depths: Vec<usize>,
    /// Identity of the task this state executes (`0` = root flow).
    /// Stamped onto pipe handles minted here and compared by the promotion
    /// check: only the declaring task may promote its own pipes.
    pub(super) task_id: u64,
    /// Declared `--to-host` transfers recorded strictly at execution time:
    /// each executed flagged `COPY` appends its evaluated
    /// `(guest_src, host_dst)` pair. The guest serve loop packs exactly
    /// these entries, so dead branches contribute nothing and dynamic
    /// paths (`$var`, `{{ ... }}`) resolve normally. Shared with the sink
    /// in [`ExecIo`] when staged.
    pub(super) push_manifest: Vec<(String, String)>,
    pub(super) _marker: PhantomData<P>,
}

/// Compile-once bound program retained per unit key for runtime
/// reads: directives plus bound declarations, signatures, return
/// proofs, and scope graphs. Single owner for retention so `fork`,
/// init, and `compile_closure` cannot drift between parallel maps.
/// One bare func-harvest edge retained per import site: the site
/// that harvests `name` plus the resolved defining file key. Sited
/// so mutually exclusive `[env:...]` guards and sibling scopes
/// never collapse into one `(unit, name)` entry.
#[derive(Clone, Debug)]
pub(super) struct RetainedFuncHarvest {
    pub(super) site: super::closure::ImportSiteId,
    pub(super) is_unit_top: bool,
    pub(super) name: String,
    pub(super) defining: String,
}

/// Origin of one retained bare type harvest: the defining file key
/// for file harvests or the owning host module for host harvests.
/// Single enum so the empty and double origins are unrepresentable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TypeHarvestOrigin {
    File { file: String },
    Host { host: String },
}

/// One bare type-harvest edge retained per import site: the site
/// that harvests `name` plus its origin (defining file or owning
/// host module). Sited like func harvests so mutually
/// exclusive guards and sibling scopes never collapse. Builtin
/// names are never retained: they resolve through the builtin
/// branch exactly like unharvested names.
#[derive(Clone, Debug)]
pub(super) struct RetainedTypeHarvest {
    pub(super) site: super::closure::ImportSiteId,
    pub(super) is_unit_top: bool,
    pub(super) name: String,
    pub(super) origin: TypeHarvestOrigin,
}

#[derive(Clone, Default)]
pub(super) struct RetainedClosure {
    pub(super) directives: HashMap<String, Vec<super::closure::SitedDirective>>,
    pub(super) scopes: HashMap<String, super::type_binder::ScopeGraph>,
    pub(super) binds: HashMap<String, Vec<super::type_binder::BoundBind>>,
    pub(super) func_sigs: HashMap<String, Vec<super::type_binder::BoundFuncSig>>,
    pub(super) return_proofs: HashMap<String, Vec<super::type_binder::FuncReturnProof>>,
    /// Retained bare func-harvest edges per importer unit in source
    /// site order. Runtime filters by executed sites, so skipped
    /// guards and out-of-scope harvests never resolve.
    pub(super) func_harvests: HashMap<String, Vec<RetainedFuncHarvest>>,
    /// Retained bound `TYPE` aliases per unit key, cloned from the
    /// `ClosureGraph` vectors so runtime reads bound tags without
    /// re-parsing or re-resolving spellings.
    pub(super) type_aliases: HashMap<String, Vec<super::type_binder::BoundTypeAlias>>,
    /// Retained pre-lowered inline templates per unit key, cloned
    /// from the bound program so runtime expands retained parts
    /// without re-scanning source text. Site-addressed entries (see
    /// [`super::type_binder::SitedTemplate`]); the reader matches
    /// the executing step's site plus the verbatim source text.
    pub(super) templates: HashMap<String, Vec<super::type_binder::SitedTemplate>>,
    /// Retained bound top-level steps per unit key, cloned from the
    /// bound program so the executor dispatches pre-lowered `Echo`
    /// payloads without re-lowering. One entry per bound top-level
    /// step in order (see [`super::type_binder::BoundStep`]).
    pub(super) steps: HashMap<String, Vec<super::type_binder::BoundStep>>,
    /// Retained bare type-harvest edges per importer unit in source
    /// site order. Runtime filters by executed sites, mirroring
    /// `func_harvests`, so skipped guards never resolve.
    pub(super) type_harvests: HashMap<String, Vec<RetainedTypeHarvest>>,
    /// Per-file exported TYPE names (file key to names in source
    /// order), retained so whole-file imports (`IMPORT ["f" AS A]`)
    /// project qualified `A::T` harvest entries without filesystem or
    /// module-table access. Single owner for the export list; bindings
    /// and collision checks share it.
    pub(super) file_exports: HashMap<String, Vec<String>>,
}

/// Borrowed defining-file alias entry: the live unit-top
/// declaration's canonical target plus resolved tag. Named struct so
/// defining-namespace call sites never restate tuple positions.
pub(super) struct DefiningAlias<'a> {
    pub target: &'a str,
    pub tag: &'a TypeTag,
}

/// Owned defining-file harvest payload: canonical raw plus resolved
/// shape, cloned once per hit. Single owner for the
/// entry-to-payload projection so the seven `state.rs` / `import.rs`
/// call sites never restate the clone-or-default pair.
pub(super) struct DefiningHarvestShape {
    pub raw: String,
    pub shape: Option<TypeTag>,
}

impl RetainedClosure {
    /// Unit-top cache gate: every unit-top directive must be
    /// unconditional and executed with the same target. Skipped
    /// `[env:...]` imports, runtime guard narrowing, and pre-import
    /// definitions all miss, so callers fall back to runtime
    /// resolution and fail closed there.
    pub(super) fn unit_top_cache_ready(
        &self,
        unit: &str,
        executed_sites: &HashMap<String, super::closure::ImportSiteSet>,
    ) -> bool {
        let Some(directives) = self.directives.get(unit) else {
            return false;
        };
        let executed = executed_sites.get(unit);
        directives
            .iter()
            .filter(|sited| sited.is_unit_top)
            .all(|sited| {
                sited.guard.as_ref().is_none_or(oxdock_parser::guard_valid)
                    && directives.iter().any(|done| {
                        done.is_unit_top
                            && executed.is_some_and(|set| set.contains(&done.site))
                            && done.directive.same_target(&sited.directive)
                    })
            })
    }

    /// Unit-top `LET`/`CONST`/`FOR`-header tag by exact definition
    /// site. Test-only oracle for retention (production `Bind` and
    /// `For` dispatch trust prebound tags via the gate, never this
    /// cache); `#[cfg(test)]` instead of a lint override, matching
    /// the existing test helpers.
    #[cfg(test)]
    pub(super) fn unit_top_bind_tag(
        &self,
        unit: &str,
        name: &str,
        site: super::type_binder::DefSite,
    ) -> Option<&TypeTag> {
        self.binds
            .get(unit)?
            .iter()
            .find(|b| b.is_unit_top && b.name == name && b.site == site)
            .map(|b| &b.tag)
    }

    /// Unit-top function signature by exact definition site.
    /// Same-name overloads and shadowed nested `L::T` functions
    /// never alias; misses fall back to walk-time resolution. The
    /// `is_unit_top` flag must match too, so block, branch, loop,
    /// and nested-`FUNC` definitions (bound with the flag false
    /// since the collector descends) never hit the unit-top cache
    /// gate: their spellings can observe non-unit-top imports the
    /// gate never checks. Test-only oracle for the gate contract
    /// (production reads through the verified gates below);
    /// `#[cfg(test)]` instead of a lint override, matching the
    /// existing test helpers in `native.rs`.
    #[cfg(test)]
    pub(super) fn func_sig(
        &self,
        unit: &str,
        name: &str,
        site: super::type_binder::DefSite,
    ) -> Option<&super::type_binder::BoundFuncSig> {
        self.func_sigs
            .get(unit)?
            .iter()
            .find(|s| s.is_unit_top && s.name == name && s.site == site)
    }

    /// Any-level function signature by exact definition site: the
    /// N2 consumer gate's lookup. Same `(name, site)` identity as
    /// `func_sig` but without the `is_unit_top` filter, so proven
    /// nested rows serve bound definitions; skipped rows (no bound
    /// row) still miss and fall back to spelling resolution. Proof
    /// and executed-import checks stay with the caller (`verified`
    /// gates), so this stays a pure identity read.
    pub(super) fn func_sig_any(
        &self,
        unit: &str,
        name: &str,
        site: super::type_binder::DefSite,
    ) -> Option<&super::type_binder::BoundFuncSig> {
        self.func_sigs
            .get(unit)?
            .iter()
            .find(|s| s.name == name && s.site == site)
    }

    /// Presence of the return proof for a bound signature.
    pub(super) fn has_return_proof(&self, unit: &str, sym: super::type_binder::FuncSymId) -> bool {
        self.return_proofs
            .get(unit)
            .is_some_and(|proofs| proofs.iter().any(|p| p.sym == sym))
    }

    /// Retained bound body for one `FUNC` definition by exact
    /// definition site and name: the single owner for the raw-to-bound
    /// body projection, so file imports, harvest registrations, and
    /// frame-walk materializations share one lookup and can never
    /// disagree. Scans the retained bound top steps, then the
    /// value-block bodies (a `FUNC` nested in an `Expr::Block` value
    /// binds its signature but lowers its body into
    /// `BoundProgramData.blocks`, never the step tree). Misses return
    /// `None` and callers fail closed (no call ever runs raw). The
    /// lookup borrows (no `Vec` clone mid-search); the single copy
    /// happens once here sharing the slice into a new `Arc`.
    pub(super) fn bound_func_body(
        &self,
        unit: &str,
        name: &str,
        site: super::type_binder::DefSite,
    ) -> Option<std::sync::Arc<[super::type_binder::BoundStep]>> {
        if let Some(steps) = self.steps.get(unit)
            && let Some(body) = Self::find_func_body(steps, name, site)
        {
            return Some(std::sync::Arc::from(body));
        }
        None
    }

    /// Prebound `FUNC` header for bound-only registration: the
    /// parameter clauses plus return tag plus return clauses plus
    /// async flag at the exact `(name, site)` in the retained bound
    /// steps. Single owner for the header read, so harvest and
    /// file-full gating can never disagree with dispatch on which
    /// clauses a definition consulted. Top-level plus structured-body
    /// descent mirrors the retention body search over child step
    /// bodies; expression-interior `FUNC`s are never harvested
    /// (`collect_top_funcs` only scans top-level steps), so they
    /// need no header here and keep the frame-walk fallback.
    /// Returns `None` when no bound header exists; callers fail
    /// closed, never falling back to spellings.
    pub(super) fn bound_func_header(
        &self,
        unit: &str,
        name: &str,
        site: super::type_binder::DefSite,
    ) -> Option<(
        &[super::type_binder::BoundFuncParam],
        &TypeTag,
        &[super::type_binder::PreboundTagDep],
        bool,
    )> {
        Self::find_func_header(self.steps.get(unit)?.as_slice(), name, site)
    }

    /// One slice's `FuncDef` header search: exact `(name, site)`
    /// match on the step site, else descent through child step
    /// bodies. Mirrors the body search's structured-body arms
    /// without expression interiors, which harvest never needs.
    fn find_func_header<'a>(
        steps: &'a [super::type_binder::BoundStep],
        name: &str,
        site: super::type_binder::DefSite,
    ) -> Option<(
        &'a [super::type_binder::BoundFuncParam],
        &'a TypeTag,
        &'a [super::type_binder::PreboundTagDep],
        bool,
    )> {
        use super::type_binder::BoundStepKind;
        for step in steps {
            if let BoundStepKind::FuncDef {
                name: bound_name,
                params,
                return_tag,
                return_deps,
                is_async,
                ..
            } = &step.kind
                && *bound_name == name
                && step.site == site
            {
                return Some((
                    params.as_slice(),
                    return_tag,
                    return_deps.as_slice(),
                    *is_async,
                ));
            }
            if let Some(found) = Self::find_header_in_kind(&step.kind, name, site) {
                return Some(found);
            }
        }
        None
    }

    /// One bound kind's child-body header descent: `Block`, every
    /// structured body carrier, and nested `FuncDef` bodies recurse;
    /// single-command wrappers recurse into the wrapped kind. No
    /// expression interiors: harvested definitions are never
    /// expression-nested. Exhaustive without wildcard so a new
    /// body-carrying variant fails compile instead of silently
    /// skipping the header lookup.
    fn find_header_in_kind<'a>(
        kind: &'a super::type_binder::BoundStepKind,
        name: &str,
        site: super::type_binder::DefSite,
    ) -> Option<(
        &'a [super::type_binder::BoundFuncParam],
        &'a TypeTag,
        &'a [super::type_binder::PreboundTagDep],
        bool,
    )> {
        use super::type_binder::BoundStepKind;
        match kind {
            BoundStepKind::Block { body }
            | BoundStepKind::FuncDef { body, .. }
            | BoundStepKind::BindAsync { body, .. }
            | BoundStepKind::Isolated { body, .. }
            | BoundStepKind::While { body, .. }
            | BoundStepKind::For { body, .. }
            | BoundStepKind::Timeout { body, .. }
            | BoundStepKind::Fail { body, .. }
            | BoundStepKind::AsyncBlock { body, .. }
            | BoundStepKind::RemoteBlock { body, .. } => Self::find_func_header(body, name, site),
            BoundStepKind::If {
                then_body,
                else_ifs,
                else_body,
                ..
            } => {
                if let Some(found) = Self::find_func_header(then_body, name, site) {
                    return Some(found);
                }
                for arm in else_ifs {
                    if let Some(found) = Self::find_func_header(&arm.body, name, site) {
                        return Some(found);
                    }
                }
                if let Some(arm) = else_body
                    && let Some(found) = Self::find_func_header(arm, name, site)
                {
                    return Some(found);
                }
                None
            }
            BoundStepKind::Switch {
                cases,
                default_body,
                ..
            } => {
                for case in cases {
                    if let Some(found) = Self::find_func_header(&case.body, name, site) {
                        return Some(found);
                    }
                }
                if let Some(arm) = default_body
                    && let Some(found) = Self::find_func_header(arm, name, site)
                {
                    return Some(found);
                }
                None
            }
            BoundStepKind::WithIo { cmd, .. } | BoundStepKind::BindCapture { cmd, .. } => {
                Self::find_header_in_kind(cmd, name, site)
            }
            BoundStepKind::Echo(_)
            | BoundStepKind::EchoStderr(_)
            | BoundStepKind::Env { .. }
            | BoundStepKind::Run(_)
            | BoundStepKind::Workdir(_)
            | BoundStepKind::Mkdir(_)
            | BoundStepKind::Exit(_)
            | BoundStepKind::Sleep { .. }
            | BoundStepKind::Write { .. }
            | BoundStepKind::Append { .. }
            | BoundStepKind::SetExecutable(_)
            | BoundStepKind::AppendLine { .. }
            | BoundStepKind::Remove { .. }
            | BoundStepKind::Install { .. }
            | BoundStepKind::Symlink { .. }
            | BoundStepKind::Ls(_)
            | BoundStepKind::Read(_)
            | BoundStepKind::Archive { .. }
            | BoundStepKind::Unarchive { .. }
            | BoundStepKind::CopyGit { .. }
            | BoundStepKind::Workspace(_)
            | BoundStepKind::InheritEnv { .. }
            | BoundStepKind::IsolatedInheritEnv { .. }
            | BoundStepKind::ReadLine { .. }
            | BoundStepKind::Prompt { .. }
            | BoundStepKind::Set { .. }
            | BoundStepKind::Await { .. }
            | BoundStepKind::Cancel { .. }
            | BoundStepKind::TypeAlias
            | BoundStepKind::Copy { .. }
            | BoundStepKind::RunExec { .. }
            | BoundStepKind::ListAppend { .. }
            | BoundStepKind::AssertEq { .. }
            | BoundStepKind::AssertNe { .. }
            | BoundStepKind::AssertContains { .. }
            | BoundStepKind::Expand { .. }
            | BoundStepKind::Bind { .. }
            | BoundStepKind::BindAwait { .. }
            | BoundStepKind::Break
            | BoundStepKind::Continue
            | BoundStepKind::Return { .. }
            | BoundStepKind::Call { .. }
            | BoundStepKind::ImportFile { .. }
            | BoundStepKind::ImportFuncs { .. }
            | BoundStepKind::WithIoBlock { .. } => None,
        }
    }

    /// Single owner for `FuncDef` lookup through folded `Block`
    /// frames, structured kind bodies, value-block bodies, and nested
    /// `FuncDef` bodies: depth-first search, so definitions nested
    /// anywhere the binder's sig collector walks (its `collect_sigs`
    /// descends the same frames over `LoweredStep`) resolve by their
    /// own site exactly like top-level ones. Shared with the walker
    /// (which owns scope frames) and `peel_capture_bound` (which owns
    /// capture unwrapping); no call site restates the traversal. The
    /// kind match is exhaustive (no wildcard) so a new
    /// body-carrying variant fails compile instead of silently
    /// skipping retention lookup. Borrows the matched body (no clone):
    /// the single allocation happens once in `bound_func_body` when
    /// it shares the slice through a new `Arc`.
    fn find_func_body<'a>(
        steps: &'a [super::type_binder::BoundStep],
        name: &str,
        site: super::type_binder::DefSite,
    ) -> Option<&'a [super::type_binder::BoundStep]> {
        for step in steps {
            if let Some(found) = Self::find_in_step(step, name, site) {
                return Some(found);
            }
        }
        None
    }

    /// One bound step's `FuncDef` check plus descent: a `FuncDef`
    /// matches on its own step site (kinds carry no site, so a bare
    /// wrapped kind can never match, only contribute its bodies);
    /// everything else descends through `find_in_kind`.
    fn find_in_step<'a>(
        step: &'a super::type_binder::BoundStep,
        name: &str,
        site: super::type_binder::DefSite,
    ) -> Option<&'a [super::type_binder::BoundStep]> {
        if let super::type_binder::BoundStepKind::FuncDef {
            name: bound_name,
            body,
            ..
        } = &step.kind
            && *bound_name == name
            && step.site == site
        {
            return Some(body.as_slice());
        }
        Self::find_in_kind(&step.kind, name, site)
    }

    /// One bound kind's body descent: the retention-side mirror of
    /// the binder's `lowered_children` walk. `Block`, every
    /// structured body carrier, and nested `FuncDef` bodies recurse;
    /// single-command wrappers (`WithIo`, `BindCapture`) recurse into
    /// the wrapped kind (which carries no site, so it only
    /// contributes deeper bodies). Every arm chains the embedded
    /// expression search as an `.or_else` fallback, so a `FUNC`
    /// nested inside an inline value block in a condition, iterable,
    /// duration, or message is found exactly where the binder walks
    /// it. The kind match is exhaustive (no wildcard) so a new
    /// body-carrying variant fails compile instead of silently
    /// skipping retention lookup. Borrows the matched body (no clone):
    /// the single allocation happens once in `bound_func_body` when
    /// it shares the slice through a new `Arc`.
    fn find_in_kind<'a>(
        kind: &'a super::type_binder::BoundStepKind,
        name: &str,
        site: super::type_binder::DefSite,
    ) -> Option<&'a [super::type_binder::BoundStep]> {
        use super::type_binder::BoundStepKind;
        match kind {
            BoundStepKind::Block { body }
            | BoundStepKind::FuncDef { body, .. }
            | BoundStepKind::BindAsync { body, .. }
            | BoundStepKind::Isolated { body, .. }
            | BoundStepKind::While { body, .. }
            | BoundStepKind::For { body, .. }
            | BoundStepKind::Timeout { body, .. }
            | BoundStepKind::Fail { body, .. }
            | BoundStepKind::AsyncBlock { body, .. }
            | BoundStepKind::RemoteBlock { body, .. } => Self::find_func_body(body, name, site)
                .or_else(|| Self::find_in_kind_exprs(kind, name, site)),
            BoundStepKind::If {
                then_body,
                else_ifs,
                else_body,
                ..
            } => {
                if let Some(found) = Self::find_func_body(then_body, name, site) {
                    return Some(found);
                }
                for arm in else_ifs {
                    if let Some(found) = Self::find_func_body(&arm.body, name, site) {
                        return Some(found);
                    }
                }
                if let Some(arm) = else_body
                    && let Some(found) = Self::find_func_body(arm, name, site)
                {
                    return Some(found);
                }
                Self::find_in_kind_exprs(kind, name, site)
            }
            BoundStepKind::Switch {
                cases,
                default_body,
                ..
            } => {
                for case in cases {
                    if let Some(found) = Self::find_func_body(&case.body, name, site) {
                        return Some(found);
                    }
                }
                if let Some(arm) = default_body
                    && let Some(found) = Self::find_func_body(arm, name, site)
                {
                    return Some(found);
                }
                Self::find_in_kind_exprs(kind, name, site)
            }
            BoundStepKind::WithIo { cmd, .. } | BoundStepKind::BindCapture { cmd, .. } => {
                Self::find_in_kind(cmd, name, site)
                    .or_else(|| Self::find_in_kind_exprs(kind, name, site))
            }
            BoundStepKind::Echo(_)
            | BoundStepKind::EchoStderr(_)
            | BoundStepKind::Env { .. }
            | BoundStepKind::Run(_)
            | BoundStepKind::Workdir(_)
            | BoundStepKind::Mkdir(_)
            | BoundStepKind::Exit(_)
            | BoundStepKind::Sleep { .. }
            | BoundStepKind::Write { .. }
            | BoundStepKind::Append { .. }
            | BoundStepKind::SetExecutable(_)
            | BoundStepKind::AppendLine { .. }
            | BoundStepKind::Remove { .. }
            | BoundStepKind::Install { .. }
            | BoundStepKind::Symlink { .. }
            | BoundStepKind::Ls(_)
            | BoundStepKind::Read(_)
            | BoundStepKind::Archive { .. }
            | BoundStepKind::Unarchive { .. }
            | BoundStepKind::CopyGit { .. }
            | BoundStepKind::Workspace(_)
            | BoundStepKind::InheritEnv { .. }
            | BoundStepKind::IsolatedInheritEnv { .. }
            | BoundStepKind::ReadLine { .. }
            | BoundStepKind::Prompt { .. }
            | BoundStepKind::Set { .. }
            | BoundStepKind::Await { .. }
            | BoundStepKind::Cancel { .. }
            | BoundStepKind::TypeAlias
            | BoundStepKind::Copy { .. }
            | BoundStepKind::RunExec { .. }
            | BoundStepKind::ListAppend { .. }
            | BoundStepKind::AssertEq { .. }
            | BoundStepKind::AssertNe { .. }
            | BoundStepKind::AssertContains { .. }
            | BoundStepKind::Expand { .. }
            | BoundStepKind::Bind { .. }
            | BoundStepKind::BindAwait { .. }
            | BoundStepKind::Break
            | BoundStepKind::Continue
            | BoundStepKind::Return { .. }
            | BoundStepKind::Call { .. }
            | BoundStepKind::ImportFile { .. }
            | BoundStepKind::ImportFuncs { .. }
            | BoundStepKind::WithIoBlock { .. } => Self::find_in_kind_exprs(kind, name, site),
        }
    }

    /// Search embedded value expressions for a nested `FUNC` body:
    /// inline `Expr::Block` value bodies can declare `FUNC`s (the
    /// binder walks them for sigs), so retention search descends
    /// through every `BoundExpr`/`BoundArg` payload, not just child
    /// step bodies. Returns the first hit depth-first, mirroring the
    /// binder's walk order.
    fn find_in_kind_exprs<'a>(
        kind: &'a super::type_binder::BoundStepKind,
        name: &str,
        site: super::type_binder::DefSite,
    ) -> Option<&'a [super::type_binder::BoundStep]> {
        use super::type_binder::{BoundArg, BoundAssertTarget, BoundExpr, BoundStepKind};
        fn find_in_expr<'a>(
            expr: &'a BoundExpr,
            name: &str,
            site: super::type_binder::DefSite,
        ) -> Option<&'a [super::type_binder::BoundStep]> {
            match expr {
                BoundExpr::Block(body) => {
                    if let Some(found) = RetainedClosure::find_func_body(body, name, site) {
                        return Some(found);
                    }
                    for step in body {
                        if let Some(found) = RetainedClosure::find_in_step(step, name, site) {
                            return Some(found);
                        }
                    }
                    None
                }
                BoundExpr::List(items) => {
                    for item in items {
                        if let Some(found) = find_in_expr(item, name, site) {
                            return Some(found);
                        }
                    }
                    None
                }
                BoundExpr::Map(entries) => {
                    for (_, value) in entries {
                        if let Some(found) = find_in_expr(value, name, site) {
                            return Some(found);
                        }
                    }
                    None
                }
                BoundExpr::Call { args, .. } => {
                    for arg in args {
                        if let Some(found) = find_in_expr(arg, name, site) {
                            return Some(found);
                        }
                    }
                    None
                }
                BoundExpr::Compare { left, right, .. }
                | BoundExpr::Arithmetic { left, right, .. }
                | BoundExpr::Logical { left, right, .. } => {
                    find_in_expr(left, name, site).or_else(|| find_in_expr(right, name, site))
                }
                BoundExpr::Not(inner)
                | BoundExpr::ExpectTruthy { inner, .. }
                | BoundExpr::ExpectNumeric { inner, .. } => find_in_expr(inner, name, site),
                BoundExpr::Literal(_)
                | BoundExpr::Var { .. }
                | BoundExpr::ConstRef { .. }
                | BoundExpr::Env(_)
                | BoundExpr::KeyPath { .. }
                | BoundExpr::Inspect { .. }
                | BoundExpr::CompiledMath(_)
                | BoundExpr::FreshPipe
                | BoundExpr::UnsignedIntBoundary(_) => None,
            }
        }
        fn find_in_arg<'a>(
            arg: &'a BoundArg,
            name: &str,
            site: super::type_binder::DefSite,
        ) -> Option<&'a [super::type_binder::BoundStep]> {
            match arg {
                BoundArg::Template(_) => None,
                BoundArg::Expr(expr) => find_in_expr(expr, name, site),
                BoundArg::Parts(parts) => {
                    for part in parts {
                        if let super::type_binder::BoundArgPart::Expr(expr) = part
                            && let Some(found) = find_in_expr(expr, name, site)
                        {
                            return Some(found);
                        }
                    }
                    None
                }
            }
        }
        fn find_in_target<'a>(
            target: &'a BoundAssertTarget,
            name: &str,
            site: super::type_binder::DefSite,
        ) -> Option<&'a [super::type_binder::BoundStep]> {
            match target {
                BoundAssertTarget::Value(arg) => find_in_arg(arg, name, site),
                _ => None,
            }
        }
        match kind {
            BoundStepKind::Echo(arg)
            | BoundStepKind::EchoStderr(arg)
            | BoundStepKind::Run(arg)
            | BoundStepKind::Workdir(arg)
            | BoundStepKind::Mkdir(arg)
            | BoundStepKind::Exit(arg)
            | BoundStepKind::SetExecutable(arg) => find_in_arg(arg, name, site),
            BoundStepKind::Ls(arg) | BoundStepKind::Read(arg) => arg
                .as_ref()
                .and_then(|inner| find_in_arg(inner, name, site)),
            BoundStepKind::Env { value, .. } | BoundStepKind::Sleep { duration: value } => {
                find_in_arg(value, name, site)
            }
            BoundStepKind::Write { path, contents } | BoundStepKind::Append { path, contents } => {
                find_in_arg(path, name, site)
                    .or_else(|| contents.as_ref().and_then(|c| find_in_arg(c, name, site)))
            }
            BoundStepKind::AppendLine { path, contents } => {
                find_in_arg(path, name, site).or_else(|| find_in_arg(contents, name, site))
            }
            BoundStepKind::Remove { path, .. } => find_in_arg(path, name, site),
            BoundStepKind::Install { from, to } => {
                find_in_arg(from, name, site).or_else(|| find_in_arg(to, name, site))
            }
            BoundStepKind::Symlink { from, to, .. } => {
                find_in_arg(from, name, site).or_else(|| find_in_arg(to, name, site))
            }
            BoundStepKind::Archive { src, dst, .. } => {
                find_in_arg(src, name, site).or_else(|| find_in_arg(dst, name, site))
            }
            BoundStepKind::Unarchive {
                src,
                dst,
                max_bytes,
                ..
            } => find_in_arg(src, name, site)
                .or_else(|| find_in_arg(dst, name, site))
                .or_else(|| {
                    max_bytes
                        .as_ref()
                        .and_then(|cap| find_in_arg(cap, name, site))
                }),
            BoundStepKind::CopyGit { rev, from, to, .. } => find_in_arg(rev, name, site)
                .or_else(|| find_in_arg(from, name, site))
                .or_else(|| find_in_arg(to, name, site)),
            BoundStepKind::Copy { from, to, .. } => {
                find_in_arg(from, name, site).or_else(|| find_in_arg(to, name, site))
            }
            BoundStepKind::RunExec { argv } => {
                for arg in argv {
                    if let Some(found) = find_in_arg(arg, name, site) {
                        return Some(found);
                    }
                }
                None
            }
            BoundStepKind::Prompt {
                message, default, ..
            } => find_in_arg(message, name, site).or_else(|| {
                default
                    .as_ref()
                    .and_then(|fallback| find_in_arg(fallback, name, site))
            }),
            BoundStepKind::Set { expr, .. } => find_in_expr(expr, name, site),
            BoundStepKind::Bind { expr, .. } => find_in_expr(expr, name, site),
            BoundStepKind::Return { expr } => find_in_expr(expr, name, site),
            BoundStepKind::While { cond, .. } => find_in_expr(cond, name, site),
            BoundStepKind::If { cond, else_ifs, .. } => {
                if let Some(found) = find_in_expr(cond, name, site) {
                    return Some(found);
                }
                for branch in else_ifs {
                    if let Some(found) = find_in_expr(&branch.cond, name, site) {
                        return Some(found);
                    }
                }
                None
            }
            BoundStepKind::For { in_expr, .. } => find_in_expr(in_expr, name, site),
            BoundStepKind::Timeout { duration, .. } => find_in_arg(duration, name, site),
            BoundStepKind::Fail { code, message, .. } => code
                .as_ref()
                .and_then(|c| find_in_arg(c, name, site))
                .or_else(|| message.as_ref().and_then(|m| find_in_arg(m, name, site))),
            BoundStepKind::Switch {
                discriminant,
                cases,
                ..
            } => {
                if let Some(disc) = discriminant
                    && let Some(found) = find_in_expr(disc, name, site)
                {
                    return Some(found);
                }
                for case in cases {
                    for value in &case.values {
                        if let Some(found) = find_in_expr(value, name, site) {
                            return Some(found);
                        }
                    }
                }
                None
            }
            BoundStepKind::Call { args, .. } => {
                for arg in args {
                    if let Some(found) = find_in_expr(arg, name, site) {
                        return Some(found);
                    }
                }
                None
            }
            BoundStepKind::AssertEq {
                actual, expected, ..
            }
            | BoundStepKind::AssertNe {
                actual, expected, ..
            } => {
                if let Some(found) = find_in_target(actual, name, site) {
                    return Some(found);
                }
                if let Some(expected) = expected {
                    return find_in_arg(expected, name, site);
                }
                None
            }
            BoundStepKind::AssertContains { haystack, needle } => {
                find_in_target(haystack, name, site).or_else(|| find_in_arg(needle, name, site))
            }
            BoundStepKind::ListAppend { item, .. } => find_in_arg(item, name, site),
            BoundStepKind::Expand { path, overrides } => {
                if let Some(path) = path
                    && let Some(found) = find_in_arg(path, name, site)
                {
                    return Some(found);
                }
                for (_, value) in overrides {
                    if let Some(found) = find_in_arg(value, name, site) {
                        return Some(found);
                    }
                }
                None
            }
            BoundStepKind::Block { .. }
            | BoundStepKind::FuncDef { .. }
            | BoundStepKind::BindAsync { .. }
            | BoundStepKind::Isolated { .. }
            | BoundStepKind::AsyncBlock { .. }
            | BoundStepKind::RemoteBlock { .. }
            | BoundStepKind::WithIo { .. }
            | BoundStepKind::BindCapture { .. }
            | BoundStepKind::BindAwait { .. }
            | BoundStepKind::Workspace(_)
            | BoundStepKind::InheritEnv { .. }
            | BoundStepKind::IsolatedInheritEnv { .. }
            | BoundStepKind::ReadLine { .. }
            | BoundStepKind::Await { .. }
            | BoundStepKind::Cancel { .. }
            | BoundStepKind::TypeAlias
            | BoundStepKind::Break
            | BoundStepKind::Continue
            | BoundStepKind::ImportFile { .. }
            | BoundStepKind::ImportFuncs { .. }
            | BoundStepKind::WithIoBlock { .. } => None,
        }
    }

    /// Retained defining file key for one bare-harvested func
    /// among the executed sites: block-local edges shadow unit-top
    /// edges, last wins within the same level. Single owner for the
    /// retained read; execution gating stays with the caller-supplied
    /// executed set.
    pub(super) fn find_executed_harvest(
        &self,
        unit: &str,
        executed: &super::closure::ImportSiteSet,
        name: &str,
    ) -> Option<&str> {
        let mut best: Option<&RetainedFuncHarvest> = None;
        for edge in self.func_harvests.get(unit)?.iter() {
            if edge.name != name || !executed.contains(&edge.site) {
                continue;
            }
            match best {
                None => best = Some(edge),
                Some(current) => {
                    // Block-local shadows unit-top; last wins inside
                    // one level so duplicate executed harvests match
                    // the runtime last-wins order.
                    if !edge.is_unit_top || current.is_unit_top {
                        best = Some(edge);
                    }
                }
            }
        }
        best.map(|edge| edge.defining.as_str())
    }

    /// Verified function signature in one lookup: the N2 consumer
    /// gate. Combines the executed-set gate
    /// (`unit_top_cache_ready` over the caller's executed sites),
    /// the exact-coordinate `func_sig_any` scan, and the
    /// return-proof check. Single owner for the cache-hit rule
    /// shared by `define_func` and `build_script_entry`, so the two
    /// can never disagree on what counts as a hit. Proven nested
    /// rows hit; skipped nested rows (no bound row: shadowed or
    /// unit-top-unresolvable spellings) still miss and fall back to
    /// spelling resolution exactly like before N1. Registry
    /// presence stays with the caller (define-time definitions are
    /// executing now; introspection iterates the registry, which is
    /// the executed set), so this stays a pure retention read.
    /// Returns `None` on any miss; callers fall back to spelling
    /// resolve and fail closed there.
    pub(super) fn verified_any_func_sig(
        &self,
        unit: &str,
        executed_sites: &HashMap<String, super::closure::ImportSiteSet>,
        name: &str,
        site: super::type_binder::DefSite,
    ) -> Option<&super::type_binder::BoundFuncSig> {
        if !self.unit_top_cache_ready(unit, executed_sites) {
            return None;
        }
        let sig = self.func_sig_any(unit, name, site)?;
        if !self.has_return_proof(unit, sig.sym) {
            return None;
        }
        Some(sig)
    }

    /// Unit-top `TYPE` alias tag by bare name. Direct projection
    /// over the retained bound vectors through the single
    /// `unit_top_alias_entry` owner (never a restated name-only
    /// `find`), so block-nested same-name rows never shadow the
    /// unit-top declaration and dead rows miss exactly like the
    /// defining-namespace reader. Tables and retention cannot
    /// drift: the same vectors `build_unit_tables` projected into
    /// the registry.
    pub(super) fn unit_top_alias_tag(&self, unit: &str, name: &str) -> Option<&TypeTag> {
        super::type_binder::unit_top_alias_entry(self.type_aliases.get(unit)?.as_slice(), name)
            .map(|alias| &alias.tag)
    }

    /// Defining-file alias entry by bare name: the live unit-top
    /// declaration, projected from the retained bound vectors. Single
    /// owner for every defining-namespace read (bare harvest bindings,
    /// single-name harvest reads, qualified harvest reads, import-time
    /// collision collection), so retention and the registry cannot
    /// disagree: callers never touch `raw_aliases` or
    /// `type_registry.units` for defining-file shapes. Projects from
    /// `type_binder::unit_top_alias_entry`, so dead (`scope: None`)
    /// and block-nested rows fail closed here exactly like the
    /// unit-local live gate. `None` when the unit has no retained
    /// vectors or no live unit-top row; callers fall back to empty
    /// raw / absent shape and fail closed downstream, exactly like
    /// the old table miss.
    pub(super) fn defining_alias_entry(&self, unit: &str, name: &str) -> Option<DefiningAlias<'_>> {
        super::type_binder::unit_top_alias_entry(self.type_aliases.get(unit)?.as_slice(), name).map(
            |alias| DefiningAlias {
                target: alias.target.as_str(),
                tag: &alias.tag,
            },
        )
    }

    pub(super) fn defining_harvest_shape(&self, unit: &str, name: &str) -> DefiningHarvestShape {
        self.defining_alias_entry(unit, name)
            .map(|entry| DefiningHarvestShape {
                raw: entry.target.to_string(),
                shape: Some(entry.tag.clone()),
            })
            .unwrap_or(DefiningHarvestShape {
                raw: String::new(),
                shape: None,
            })
    }

    /// Bare `TYPE` alias names whose declaring scope is live in the
    /// executing unit: direct projection over the retained bound
    /// vectors through the execution `ScopeSet`, never the runtime
    /// tables. Delegates to `LiveLocalAliases::names`, so listings
    /// and `unknown type` hints share one projection and cannot
    /// drift. Dead declarations carry no scope and never equal a
    /// live one, so they fail closed. Unit-top aliases declare the
    /// unit root, which seeds at closure install and never clears,
    /// so they list exactly as before. Names are unique per unit
    /// (duplicates fail closed at bind), so no dedup pass is
    /// needed. Single owner for the listing-side liveness read;
    /// `live_type_alias_target` owns the single-name gate so
    /// describing and listing agree.
    pub(super) fn live_type_alias_names(
        &self,
        unit: &str,
        live: &super::type_binder::ScopeSet,
    ) -> Vec<String> {
        let Some(bound) = self.type_aliases.get(unit) else {
            return Vec::new();
        };
        super::typing::LiveLocalAliases {
            bound: bound.as_slice(),
            live,
        }
        .names()
    }

    /// Canonical target spelling of a bare `TYPE` alias that is live
    /// in the executing unit: the single-name gate backing
    /// `TYPE_DESCRIBE`'s unit-local branch, so describing and listing
    /// agree. The retained canonical spelling keeps the summary text
    /// byte-identical to the raw-table read (rendering from the tag
    /// would corrupt chained and custom spellings, per the alias
    /// pins). Out-of-scope, dead, and unknown names miss here and
    /// fall through to harvested aliases exactly like unlisted names.
    pub(super) fn live_type_alias_target(
        &self,
        unit: &str,
        live: &super::type_binder::ScopeSet,
        name: &str,
    ) -> Option<&str> {
        if live.is_empty() {
            return None;
        }
        self.type_aliases
            .get(unit)?
            .iter()
            .find(|alias| alias.name == name && alias.scope.is_some_and(|s| live.contains(s)))
            .map(|alias| alias.target.as_str())
    }

    /// Retained sited type-harvest edge among the executed sites:
    /// block-local edges shadow unit-top edges, last wins within
    /// one level. Mirrors `find_executed_harvest` so func and type
    /// harvests share one shadowing rule and cannot disagree.
    pub(super) fn find_executed_type_harvest(
        &self,
        unit: &str,
        executed: &super::closure::ImportSiteSet,
        name: &str,
    ) -> Option<&RetainedTypeHarvest> {
        let mut best: Option<&RetainedTypeHarvest> = None;
        for edge in self.type_harvests.get(unit)?.iter() {
            if edge.name != name || !executed.contains(&edge.site) {
                continue;
            }
            match best {
                None => best = Some(edge),
                Some(current) => {
                    if !edge.is_unit_top || current.is_unit_top {
                        best = Some(edge);
                    }
                }
            }
        }
        best
    }

    /// Defining-namespace tag for one executed bare type harvest:
    /// file harvests read the defining unit's retained alias tag,
    /// host harvests read the host table. Builtins have no edge
    /// (never retained) and miss here, falling back to the builtin
    /// branch exactly like unharvested names.
    pub(super) fn executed_type_harvest_tag(
        &self,
        snapshot: &TypeSnapshot,
        unit: &str,
        executed: &super::closure::ImportSiteSet,
        name: &str,
    ) -> Option<TypeTag> {
        let edge = self.find_executed_type_harvest(unit, executed, name)?;
        match &edge.origin {
            TypeHarvestOrigin::File { file } => self.unit_top_alias_tag(file, name).cloned(),
            TypeHarvestOrigin::Host { host } => snapshot.host_owned_tag_free(host, name),
        }
    }

    /// Snapshot-pure harvest bindings for one unit's executed sites:
    /// every retained edge whose site executed contributes, with
    /// block-local shadowing unit-top and last-wins within a level
    /// (same rule as `find_executed_type_harvest`, applied per name).
    /// Shapes resolve from the snapshot (defining unit tables or host
    /// tables); raws come from the defining unit's raw aliases or the
    /// qualified host spelling; `from_host` marks host origins. Single
    /// owner for the retained-to-binding projection so resolution and
    /// introspection share one map.
    pub(super) fn harvest_bindings_for_executed(
        &self,
        snapshot: &TypeSnapshot,
        unit: &str,
        executed: &super::closure::ImportSiteSet,
    ) -> HarvestBindings {
        let mut out = HarvestBindings::new();
        if let Some(edges) = self.type_harvests.get(unit) {
            let mut best: HashMap<String, &RetainedTypeHarvest> = HashMap::new();
            for edge in edges {
                if !executed.contains(&edge.site) {
                    continue;
                }
                match best.get(&edge.name) {
                    None => {
                        best.insert(edge.name.clone(), edge);
                    }
                    Some(current) => {
                        if !edge.is_unit_top || current.is_unit_top {
                            best.insert(edge.name.clone(), edge);
                        }
                    }
                }
            }
            for (name, edge) in best {
                let (raw, shape, from_host) = match &edge.origin {
                    TypeHarvestOrigin::File { file } => {
                        let harvest = self.defining_harvest_shape(file, &name);
                        (harvest.raw, harvest.shape, false)
                    }
                    TypeHarvestOrigin::Host { host } => {
                        let raw = oxdock_parser::qualify(host, &name);
                        let shape = snapshot.host_owned_tag_free(host, &name);
                        (raw, shape, true)
                    }
                };
                out.insert(
                    name,
                    HarvestEntry {
                        raw: RawTarget(raw),
                        shape,
                        from_host,
                    },
                );
            }
        }
        // Qualified `ALIAS::TYPE` entries for aliased file harvests and
        // whole-file imports: kept for collision checks and qualified
        // introspection through this single projection owner.
        // Host-aliased harvests stay absent, matching the old paths
        // that never persisted them.
        if let Some(directives) = self.directives.get(unit) {
            let mut qualified_best: HashMap<String, (bool, String, Option<TypeTag>)> =
                HashMap::new();
            for sited in directives {
                if !executed.contains(&sited.site) {
                    continue;
                }
                let (alias, types, defining): (&str, &[String], Option<String>) =
                    match &sited.directive {
                        super::closure::ImportDirective::FileHarvest { .. } => {
                            // Single harvest-shape owner like the
                            // single-name and names-only reads: the
                            // alias plus listed-types rule lives once
                            // in `type_harvest`, so the bindings map
                            // cannot disagree with them. Bare harvests
                            // and empty-types sites contribute nothing.
                            let Some(super::closure::TypeHarvestSite::File {
                                alias: Some(alias),
                                types,
                                ..
                            }) = sited.directive.type_harvest()
                            else {
                                continue;
                            };
                            if sited.defining.is_none() {
                                continue;
                            }
                            (alias, types, sited.defining.clone())
                        }
                        super::closure::ImportDirective::FileFull { alias, .. } => {
                            let Some(defining) = sited.defining.clone() else {
                                continue;
                            };
                            let Some(exported) = self.file_exports.get(&defining) else {
                                continue;
                            };
                            (alias.as_str(), exported.as_slice(), Some(defining))
                        }
                        _ => continue,
                    };
                let Some(defining) = defining else {
                    continue;
                };
                for ty in types {
                    if TypeTag::builtin(ty).is_some() {
                        continue;
                    }
                    let key = oxdock_parser::qualify(alias, ty);
                    let harvest = self.defining_harvest_shape(&defining, ty);
                    match qualified_best.get(&key) {
                        None => {
                            qualified_best
                                .insert(key, (sited.is_unit_top, harvest.raw, harvest.shape));
                        }
                        Some((current_top, _, _)) => {
                            if !sited.is_unit_top || *current_top {
                                qualified_best
                                    .insert(key, (sited.is_unit_top, harvest.raw, harvest.shape));
                            }
                        }
                    }
                }
            }
            for (key, (_, raw, shape)) in qualified_best {
                out.insert(
                    key,
                    HarvestEntry {
                        raw: RawTarget(raw),
                        shape,
                        from_host: false,
                    },
                );
            }
        }
        out
    }

    /// Verified unit-top `TYPE` alias tag in one lookup: combines
    /// the unit-top cache gate with the retained alias scan.
    /// Returns `None` on any miss; callers fall back to spelling
    /// resolve and fail closed there.
    pub(super) fn verified_unit_top_alias_tag(
        &self,
        unit: &str,
        executed_sites: &HashMap<String, super::closure::ImportSiteSet>,
        name: &str,
    ) -> Option<&TypeTag> {
        if !self.unit_top_cache_ready(unit, executed_sites) {
            return None;
        }
        self.unit_top_alias_tag(unit, name)
    }

    /// Single-name harvest projection: the visible [`HarvestEntry`]
    /// for one bare or `ALIAS::TYPE` name without building the full
    /// [`HarvestBindings`] map. Bare names reuse
    /// `find_executed_type_harvest` (single shadowing owner); qualified
    /// names scan executed directives for the exact `alias`/`base`
    /// pair with the same block-shadows-unit-top, last-wins rule the
    /// full projection uses. Only the hit clones its raw/shape, so
    /// per-name type resolution never clones every sibling harvest.
    pub(super) fn harvest_entry_for_name(
        &self,
        query: &HarvestQuery<'_>,
        name: &str,
    ) -> Option<HarvestEntry> {
        if let Some((alias, base)) = name.split_once(MODULE_SEPARATOR)
            && !base.contains(MODULE_SEPARATOR)
        {
            return self.qualified_harvest_entry_for_name(query, alias, base);
        }
        if name.contains(MODULE_SEPARATOR) {
            return None;
        }
        let edge = self.find_executed_type_harvest(query.unit, query.executed, name)?;
        let (raw, shape, from_host) = match &edge.origin {
            TypeHarvestOrigin::File { file } => {
                let harvest = self.defining_harvest_shape(file, name);
                (harvest.raw, harvest.shape, false)
            }
            TypeHarvestOrigin::Host { host } => {
                let raw = oxdock_parser::qualify(host, name);
                let shape = query.snapshot.host_owned_tag_free(host, name);
                (raw, shape, true)
            }
        };
        Some(HarvestEntry {
            raw: RawTarget(raw),
            shape,
            from_host,
        })
    }

    /// Qualified `ALIAS::TYPE` single-name projection behind
    /// `harvest_entry_for_name`: exact `alias`/`base` matches among
    /// executed directives, block-local shadows unit-top, last wins
    /// within a level. Whole-file imports read their export list;
    /// builtins never project; host-aliased harvests stay absent.
    /// Single owner for the qualified match so the full projection
    /// and the single-name read cannot disagree.
    fn qualified_harvest_entry_for_name(
        &self,
        query: &HarvestQuery<'_>,
        alias: &str,
        base: &str,
    ) -> Option<HarvestEntry> {
        if TypeTag::builtin(base).is_some() {
            return None;
        }
        let mut best: Option<(bool, &str)> = None;
        let directives = self.directives.get(query.unit)?;
        for sited in directives {
            if !query.executed.contains(&sited.site) {
                continue;
            }
            let (matches, defining): (bool, Option<&str>) = match &sited.directive {
                super::closure::ImportDirective::FileHarvest { .. } => {
                    // Single harvest-shape owner like the spelling
                    // gates: the alias plus listed-types rule lives
                    // once in `type_harvest`, so this read cannot
                    // disagree with them. Bare harvests expose no
                    // qualifier.
                    let Some(super::closure::TypeHarvestSite::File {
                        alias: Some(directive_alias),
                        types,
                        ..
                    }) = sited.directive.type_harvest()
                    else {
                        continue;
                    };
                    (
                        directive_alias == alias && types.iter().any(|ty| ty == base),
                        sited.defining.as_deref(),
                    )
                }
                super::closure::ImportDirective::FileFull {
                    alias: directive_alias,
                    ..
                } => {
                    if directive_alias != alias {
                        continue;
                    }
                    let Some(defining) = sited.defining.as_deref() else {
                        continue;
                    };
                    let Some(exported) = self.file_exports.get(defining) else {
                        continue;
                    };
                    (exported.iter().any(|ty| ty == base), Some(defining))
                }
                _ => continue,
            };
            let Some(defining) = defining else {
                continue;
            };
            if !matches {
                continue;
            }
            match best {
                None => best = Some((sited.is_unit_top, defining)),
                Some((current_top, _)) => {
                    if !sited.is_unit_top || current_top {
                        best = Some((sited.is_unit_top, defining));
                    }
                }
            }
        }
        let (_, defining) = best?;
        let harvest = self.defining_harvest_shape(defining, base);
        Some(HarvestEntry {
            raw: RawTarget(harvest.raw),
            shape: harvest.shape,
            from_host: false,
        })
    }

    /// Names-only harvest projection: every visible bare plus
    /// `ALIAS::TYPE` key without resolving raw spellings or shapes.
    /// Key membership is invariant under shadowing, so visible names
    /// insert directly with no winner tracking; entry contents (and
    /// their shadowing) stay owned by the full projection and the
    /// single-name read. Visibility checks never clone sibling raws
    /// or deep `TypeTag` shapes.
    pub(super) fn harvest_names_for_executed(
        &self,
        scope: &HarvestSiteScope<'_>,
    ) -> HashSet<String> {
        let mut names: HashSet<String> = HashSet::new();
        if let Some(edges) = self.type_harvests.get(scope.unit) {
            for edge in edges {
                if !scope.executed.contains(&edge.site) {
                    continue;
                }
                names.insert(edge.name.clone());
            }
        }
        if let Some(directives) = self.directives.get(scope.unit) {
            for sited in directives {
                if !scope.executed.contains(&sited.site) {
                    continue;
                }
                let (alias, types): (&str, &[String]) = match &sited.directive {
                    super::closure::ImportDirective::FileHarvest { .. } => {
                        // Single harvest-shape owner like the
                        // single-name read: the alias plus
                        // listed-types rule lives once in
                        // `type_harvest`, so the names projection
                        // cannot disagree with it. Bare harvests and
                        // unresolvable sites contribute no qualifier.
                        let Some(super::closure::TypeHarvestSite::File {
                            alias: Some(alias),
                            types,
                            ..
                        }) = sited.directive.type_harvest()
                        else {
                            continue;
                        };
                        if sited.defining.is_none() {
                            continue;
                        }
                        (alias, types)
                    }
                    super::closure::ImportDirective::FileFull { alias, .. } => {
                        let Some(defining) = sited.defining.as_deref() else {
                            continue;
                        };
                        let Some(exported) = self.file_exports.get(defining) else {
                            continue;
                        };
                        (alias.as_str(), exported.as_slice())
                    }
                    _ => continue,
                };
                for ty in types {
                    if TypeTag::builtin(ty).is_some() {
                        continue;
                    }
                    names.insert(oxdock_parser::qualify(alias, ty));
                }
            }
        }
        names
    }
}

/// Bundled snapshot/unit/sites for single-name harvest reads: one
/// named struct instead of a bare argument list, so the snapshot,
/// the importer unit, and its executed sites travel together and a
/// new call site cannot reorder or drop one.
pub(super) struct HarvestQuery<'a> {
    pub(super) snapshot: &'a TypeSnapshot,
    pub(super) unit: &'a str,
    pub(super) executed: &'a super::closure::ImportSiteSet,
}

/// Bundled unit/sites for keys-only harvest reads: the names
/// projection needs no snapshot, so it takes this narrower scope
/// instead of the full query and cannot accidentally resolve shapes.
pub(super) struct HarvestSiteScope<'a> {
    pub(super) unit: &'a str,
    pub(super) executed: &'a super::closure::ImportSiteSet,
}

pub(super) struct ScopeSnapshot {
    pub(super) cwd: GuardedPath,
    pub(super) selection: WorkspaceSelection,
    pub(super) envs: Arc<HashMap<String, String>>,
}

/// One live block's executed imports: the scope-stack depth at
/// creation plus the importing unit's executed `ImportSiteId` set.
/// Written by the site record path, merged by site visibility,
/// reaped by `pop_scope`, flattened into the child's unit-top set
/// by `fork`. Introspection filters `ScopeGraph` directives through
/// these, never alias maps.
#[derive(Clone, Default)]
pub(super) struct ScopeSiteFrame {
    pub(super) depth: usize,
    pub(super) unit: String,
    pub(super) sites: super::closure::ImportSiteSet,
}

/// One lexical frame's compile-time scope mark: the owning unit key
/// plus the resolved `ScopeId` when the frame maps into the retained
/// `ScopeGraph`. `None` marks unmapped frames (guard-failed markers,
/// expression blocks, host calls): the cursor still advances so
/// nesting stays aligned with `scope_stack`, but no bit is set and
/// deeper lookups from an unmapped frame miss. The cursor stack
/// mirrors `scope_stack` 1:1 (pushed/popped together in
/// `push_scope`/`pop_scope`).
#[derive(Clone)]
pub(super) struct ScopeFrameMark {
    pub(super) unit: Option<String>,
    pub(super) scope: Option<super::type_binder::ScopeId>,
}

/// Unresolved harvest target spelling: the canonical source text
/// (`LIST<INNER>`, `MOD::T`) as collected from the defining file.
/// Never resolved: resolution lives in `HarvestEntry::shape` and
/// `TypeRegistry`, so same-spelling/different-shape private types
/// still collide.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RawTarget(pub(crate) String);

/// Scoped bare-harvest bindings: importer-local bare name to live
/// entry (raw spelling plus defining-namespace shape). Snapshot
/// leaf resolution and runtime visibility builders share this one
/// alias, so a second copy of the map shape cannot drift.
pub(crate) type HarvestBindings = HashMap<String, HarvestEntry>;

/// One executed bare harvest: its source spelling plus the shape
/// resolved in the defining file's namespace (`None` for builtins
/// and lazy-path unknowns, which fall back to raw comparison).
/// Single entry keeps spelling and shape in lockstep, so forks and
/// collision checks cannot skew them. `from_host` records whether
/// the harvest came from a host module (`IMPORT [TYPE T FROM "MOD"]`
/// with no defining file): `TYPE_DESCRIBE` uses it to tell a
/// bare-harvested host `RecordSchema` (record schema) from a file
/// harvest or local alias (script alias), even when the raw target
/// text coincides (`TEST::EMP` as a file re-export spelling).
#[derive(Clone, Debug)]
pub(crate) struct HarvestEntry {
    pub(crate) raw: RawTarget,
    pub(crate) shape: Option<TypeTag>,
    pub(crate) from_host: bool,
}

/// One live function call's imports: the importing unit, the
/// scope-stack depth at call entry (right after the call scope
/// pushes), and the call's executed import sites. The depth tells the
/// site record path apart the body's own top level (records here)
/// from nested blocks (record into [`ScopeSiteFrame`]), and tells
/// site visibility which scope frames belong to this invocation
/// (deeper ones) versus caller context. A forked child restarts its
/// scope stack at zero, so a cloned frame whose depth exceeds the
/// child's stack is stale: the child still merges its sites
/// (inherited visibility) but applies no depth floor from it.
/// Single owner for the call-frame shape.
#[derive(Clone, Default)]
pub(super) struct CallSiteFrame {
    pub(super) unit: String,
    pub(super) depth: usize,
    pub(super) sites: super::closure::ImportSiteSet,
}

/// Unified host type entry: custom descriptor or record shape as one
/// `TypeTag`. Single owner for module-owned types: `(module, name)`
/// keys, never flat `MODULE::NAME` strings, never `module.is_empty()`
/// sentinels. A module cannot hold both a descriptor and a schema
/// under one bare name: one entry per `(module, name)`.
#[derive(Clone)]
pub(crate) struct RegisteredType {
    pub tag: TypeTag,
}

/// Host-owned types for one module, keyed by bare `NAME`.
/// One map for descriptors and schemas together, so cross-kind
/// collisions under one name fail instead of shadowing.
#[derive(Clone, Default)]
pub struct HostModuleTypes {
    pub types: HashMap<String, RegisteredType>,
}
/// Frozen per-unit type registry: bare `NAME` to `TypeTag` per
/// defining unit plus harvested globals visible everywhere.
/// Qualified `ALIAS::NAME` resolves on demand through the active
/// `AliasTargets` plus `guards_overlap`, never from a precomputed
/// table, so function-local and block-local `IMPORT`s work for
/// types exactly like they do for `FUNC` calls.
#[derive(Clone, Default)]
pub(crate) struct TypeRegistry {
    /// Defining unit key to bare `NAME` to resolved tag.
    pub units: HashMap<String, HashMap<String, TypeTag>>,
}

/// ProcessManager-free type environment snapshot for LSP and other
/// downstream crates. Embedded in `ExecState<P>` so runtime and
/// static paths share one owner, while external consumers query
/// types without instantiating `ExecState<P>`. `new` seeds startup
/// descriptors; `Default` does the same so `default()` never yields
/// an empty directory that misses builtins.
#[derive(Clone)]
pub(crate) struct TypeSnapshot {
    pub host_modules: HashMap<String, HostModuleTypes>,
    /// Per-unit raw alias spellings: defining unit to bare `NAME`
    /// to canonical target. Single owner for raw spellings; resolved
    /// tags live in `type_registry`. No global merge, so file-private
    /// `TYPE`s never leak across units by construction.
    pub raw_aliases: HashMap<String, HashMap<String, String>>,
    pub type_registry: TypeRegistry,
}

impl TypeSnapshot {
    /// Fresh snapshot seeded with startup descriptors under `STD`.
    /// Single owner for the seed so `new_state`, test constructors,
    /// and external LSP callers cannot drift or forget builtins.
    pub fn new() -> Self {
        let mut host_modules: HashMap<String, HostModuleTypes> = HashMap::new();
        let mut std_types = HostModuleTypes::default();
        for (_, descriptor) in super::typing::startup_type_map() {
            std_types.types.insert(
                descriptor.name.to_string(),
                RegisteredType {
                    tag: TypeTag::Custom(descriptor),
                },
            );
        }
        for schema in super::native::std_record_schemas() {
            std_types.types.insert(
                schema.name.to_string(),
                RegisteredType {
                    tag: TypeTag::Record(schema.fields, false),
                },
            );
        }
        for (name, variants) in super::native::std_literal_types() {
            std_types.types.insert(
                name.to_string(),
                RegisteredType {
                    tag: TypeTag::literal_union(
                        variants
                            .iter()
                            .map(|variant| (*variant).to_string())
                            .collect(),
                    ),
                },
            );
        }
        host_modules.insert(crate::STD_MODULE_NAME.to_string(), std_types);
        Self {
            host_modules,
            raw_aliases: HashMap::new(),
            type_registry: TypeRegistry::default(),
        }
    }
}

impl Default for TypeSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

/// One parsed file module (#115), keyed by resolved display path: parse
/// once, validate once, initialize once. `init` is `None` until the
/// first import executes the body; every alias is a view onto the
/// same record and the same shared state.
#[derive(Clone, Default)]
pub(super) struct ModuleRecord {
    /// Shared file body: allocated once at load, then shared by `Arc`
    /// into cache-hit loaders instead of cloning `Vec<Step>` per
    /// import. Per-func bodies in `top_funcs` are separate smaller
    /// Arcs cut from these steps at load.
    pub(super) steps: Arc<[Step]>,
    /// Bound mirror of `steps`, backfilled once `compile_closure`
    /// binds every file unit. Empty until the closure installs, so
    /// loaders never observe a half-bound record. Cut 5 seam: callers
    /// migrate from `steps` to this without re-lowering.
    pub(super) bound_steps: Arc<[super::type_binder::BoundStep]>,
    /// Single-file `EXPORT` metadata: `EXPORT` func names, `EXPORT TYPE`
    /// names, and `EXPORT CONST` names, each in source order. One struct
    /// (never three parallel lists) so the MCP server never confuses a
    /// type for a tool, and only `CONST` names are readable through
    /// `$ALIAS::NAME`.
    pub(super) exports: oxdock_parser::Exports,
    pub(super) init: Option<ModuleInit>,
    /// Frame-1 file scope (#322): every top-level `FUNC` of the file
    /// (exported, harvested, and private alike), indexed once at load
    /// so calls resolve without scanning steps on every invocation.
    /// Single owner for the defining-file view; the runtime walk and
    /// the static home index read the same shape.
    pub(super) top_funcs: HashMap<String, Vec<RawFuncDef>>,
}

impl ModuleInit {
    /// Fresh entry-unit init store (#4): the session seed plus the
    /// entry top-level's own `ENV` contributions, tracked as they
    /// execute. Entry `FUNC` calls reset to this map (never caller
    /// env), mirroring how module calls reset to `ModuleInit::envs`.
    /// `vars`/`const_vars` hold the entry prelude `CONST`s seeded
    /// into every entry call; `inherit_names` re-reads from the
    /// engine per call. Single owner for the entry record shape, so
    /// `new_state` and the test constructors can never drift.
    pub(super) fn entry_seed(envs: HashMap<String, String>, cwd: GuardedPath) -> Self {
        Self {
            vars: HashMap::new(),
            const_vars: HashSet::new(),
            return_value: Value::string(String::new()),
            envs: Arc::new(envs),
            inherit_names: Arc::from([]),
            selection: WorkspaceSelection::Snapshot,
            cwd,
        }
    }
}

impl ModuleRecord {
    /// Fresh entry-unit record (#4): empty steps/top-funcs plus the
    /// seeded init store above. Single owner for the entry shape, so
    /// every constructor seeds the same fields.
    pub(super) fn entry_record(envs: HashMap<String, String>, cwd: GuardedPath) -> Self {
        Self {
            steps: Arc::from([]),
            bound_steps: Arc::from([]),
            exports: oxdock_parser::Exports::default(),
            init: Some(ModuleInit::entry_seed(envs, cwd)),
            top_funcs: HashMap::new(),
        }
    }
}

/// One top-level `FUNC` definition as parsed: the file frame of the
/// unit scope stack (#322). Params and return stay in source spelling
/// until a call resolves tags. Guards ride along and are evaluated
/// with the live env at use time, mirroring the previous per-call
/// step scan exactly (init-gated defs behave as before). `jail` is
/// sealed at execution: the first top-level execution of this
/// definition pins the live workspace selection and cwd, so later
/// calls restore the definition site, never caller ambient. `None`
/// for never-executed defs (forward refs, skipped harvests), which
/// fall back to the defining file default at call time.
#[derive(Clone, Debug)]
pub(super) struct RawFuncDef {
    pub(super) params: Vec<oxdock_parser::SpelledParam>,
    pub(super) return_spelling: String,
    pub(super) is_async: bool,
    pub(super) guard: Option<GuardExpr>,
    pub(super) jail: Option<(WorkspaceSelection, GuardedPath)>,
    pub(super) site: super::type_binder::DefSite,
}

/// Initialized module state (#115): the shared globals every alias of
/// one file observes. `vars` holds the module body's top-level `LET`
/// bindings, drained from the init frame when the first import runs;
/// module-owned `FUNC`s resolve names against `vars` after lexical
/// frames miss, so one file's functions share one global state instead
/// of each alias getting a private copy. `return_value` caches the
/// init body's `RETURN`, so repeated imports bind the same value.
#[derive(Clone)]
pub(super) struct ModuleInit {
    pub(super) vars: HashMap<String, (TypeTag, Value)>,
    /// Top-level `CONST` names drained with `vars`: rebinding,
    /// `$var = <expr>` reassignment, and `LIST_APPEND` against these fail;
    /// rebuilds fail on the value-level frozen flag.
    pub(super) const_vars: HashSet<String>,
    pub(super) return_value: Value,
    /// Script env the module's functions execute with (#115): the
    /// session seed plus the init body's own `ENV` contributions
    /// (captured as a delta against the pre-init map, so
    /// caller-established values stay out). `INHERIT_ENV` names are
    /// re-read from the host at each call (see `inherit_names`),
    /// since a re-inherit of an already-present value leaves no delta
    /// yet must still admit the name. `Arc`-shared: per-call
    /// `callee_file_ctx` bumps the pointer instead of cloning the
    /// map, while prelude mutations detach through `Arc::make_mut`.
    pub(super) envs: Arc<HashMap<String, String>>,
    /// Top-level `INHERIT_ENV` names of the module file, re-established
    /// from the host on every module-owned call. A module never
    /// inherits its caller's environment; each file declares what it
    /// reads, and the values flow from the host (or literals) at
    /// init/call time. `Arc`-shared like `envs`; prelude pushes
    /// rebuild the slice, per-call reads bump the pointer.
    pub(super) inherit_names: Arc<[String]>,
    /// The module top-level jail (#322): the workspace selection and
    /// cwd as the init body left them. Module-owned `FUNC`s restore
    /// this on entry (unless the body overrides it), so a callee
    /// executes in its defining file context no matter which
    /// workspace the caller sits in. Captured before the init scope
    /// pops; the pop restores the importer afterwards.
    pub(super) selection: WorkspaceSelection,
    pub(super) cwd: GuardedPath,
}

/// One anonymous background worker: the thread-join handle plus the
/// task id drawn for the worker at spawn. Only `ThreadJoinHandle`s are
/// ever pushed (a worker's own `RUN` steps wait inline); the id lets a
/// `TIMEOUT` scope-end reaper join only the workers its own body
/// spawned, leaving pre-existing ones alone.
pub(super) struct BgChild {
    pub(super) handle: Box<dyn BackgroundHandle>,
    pub(super) task_id: u64,
}

/// Task completion record, written once by the first observer of a
/// finished task and read by later polls. Never consumed: polls and a
/// subsequent `AWAIT` all read the same record.
#[derive(Clone)]
pub(super) struct TaskCompletion {
    pub(super) ok: bool,
    pub(super) exit_code: i64,
    pub(super) result: Option<Value>,
    pub(super) error: String,
}

/// Point-in-time task view for `TASK_POLL`. Owned strings, bounded by
/// the tail caps.
pub(super) struct TaskObservation {
    pub(super) running: bool,
    pub(super) ok: bool,
    pub(super) exit_code: i64,
    pub(super) result: Option<Value>,
    pub(super) error: String,
}

/// Bounded per-stream accumulator for one background task. Same
/// drop-the-head discipline as the foreground tail rings.
pub(super) struct TaskTails {
    out: Vec<u8>,
    err: Vec<u8>,
    total_out: u64,
    total_err: u64,
}

impl TaskTails {
    pub(super) fn new() -> Self {
        Self {
            out: Vec::new(),
            err: Vec::new(),
            total_out: 0,
            total_err: 0,
        }
    }

    pub(super) fn push(&mut self, stream: TeeStream, bytes: &[u8]) {
        let (buf, total) = match stream {
            TeeStream::Stdout => (&mut self.out, &mut self.total_out),
            TeeStream::Stderr => (&mut self.err, &mut self.total_err),
        };
        *total += bytes.len() as u64;
        buf.extend_from_slice(bytes);
        let excess = buf.len().saturating_sub(TASK_TAIL_CAP);
        if excess > 0 {
            buf.drain(..excess);
        }
    }

    pub(super) fn snapshot(&self) -> (String, String, u64) {
        let dropped = self.total_out.saturating_sub(self.out.len() as u64)
            + self.total_err.saturating_sub(self.err.len() as u64);
        (
            String::from_utf8_lossy(&self.out).into_owned(),
            String::from_utf8_lossy(&self.err).into_owned(),
            dropped,
        )
    }
}

/// Lifecycle phase of a named background task (`LET $var: HANDLE<T> = ASYNC ...`).
/// `Running` and `Awaiting` both hold the live handle inside the entry;
/// `Cancelled` and `Completed` are terminal tombstones with no handle.
pub(super) enum TaskPhase {
    Running,
    Awaiting,
    Cancelled,
    Completed,
}

pub(super) struct TaskEntryState {
    pub(super) phase: TaskPhase,
    pub(super) handle: Option<Box<dyn BackgroundHandle>>,
    /// True once the handle has been consumed and its thread joined
    /// (`kill()` for cancellations, `try_wait`-reap for natural completion).
    /// Threads observing `Cancelled` must wait on `done` until `reaped`
    /// before resuming, so no caller outruns OS process teardown.
    pub(super) reaped: bool,
    /// Explicit result of a background task, published by `RETURN` (block
    /// bodies) or the function call itself (single-`CALL` bodies). Set
    /// under the entry lock before `done.notify_all()`; read by
    /// `LET $o: TYPE = AWAIT $t`. `None` for tasks that have not finished
    /// or have fallen off the end. Task stdout is never captured: it
    /// streams live to the shared parent writer.
    pub(super) return_value: Option<Value>,
    /// Completion record written once by the first observer of a
    /// finished task (`TASK_POLL` or the teardown path). Read by later
    /// polls and post-mortem rendering; never consumed.
    pub(super) completion: Option<TaskCompletion>,
    /// Whether this task's body can publish a value: single-`CALL` bodies
    /// always can; block bodies can iff they contain a `RETURN` in their
    /// own scope. A task that can return but falls off the end fails its
    /// capture loudly; a task that cannot return yields `INT` 0.
    pub(super) returns_value: bool,
}

/// Synchronized named-task entry shared by every scope that can observe the
/// task (`AWAIT`, `CANCEL`, `TASK_POLL`, end-poll reaping). Exactly one
/// thread ever takes the handle and performs teardown; all other
/// observers rendezvous on `done`/`reaped`.
pub(super) struct TaskEntry {
    pub(super) state: Mutex<TaskEntryState>,
    pub(super) done: Condvar,
    /// Bounded live output. Fed by the worker tee, drained by
    /// `TASK_POLL` without consuming, dropped with the entry.
    pub(super) tails: Arc<Mutex<TaskTails>>,
}

impl TaskEntry {
    /// Whether this entry occupies a live slot: awaiting a join, or
    /// running with an unfinished thread. Terminal phases and reaped
    /// joins are done. Un-awaited finished tasks report done via
    /// `try_wait`, so ghosts never hold a slot. Never blocks: a
    /// still-running thread reports `Ok(None)` without joining.
    pub(super) fn is_live(&self) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match guard.phase {
            TaskPhase::Running => match guard.handle.as_mut() {
                Some(handle) => matches!(handle.try_wait(), Ok(None)),
                None => false,
            },
            TaskPhase::Awaiting => true,
            TaskPhase::Completed | TaskPhase::Cancelled => false,
        }
    }

    pub(super) fn new(
        handle: Box<dyn BackgroundHandle>,
        returns_value: bool,
        tails: Arc<Mutex<TaskTails>>,
    ) -> Self {
        Self {
            state: Mutex::new(TaskEntryState {
                phase: TaskPhase::Running,
                handle: Some(handle),
                reaped: false,
                return_value: None,
                completion: None,
                returns_value,
            }),
            done: Condvar::new(),
            tails,
        }
    }

    /// Non-destructive snapshot of live tails plus dropped head count.
    /// Never blocks execution: a poisoned lock reads through.
    pub(super) fn snapshot_tails(&self) -> (String, String, u64) {
        self.tails
            .lock()
            .map(|tails| tails.snapshot())
            .unwrap_or_else(|e| e.into_inner().snapshot())
    }

    /// Observe completion without consuming the task. Never transitions
    /// phase, never takes the handle, never notifies: a later `AWAIT`
    /// still joins normally. First observation of a finished task
    /// records the completion for later polls; the `try_wait` reap it
    /// performs is the same one `AWAIT` would do, and the cached status
    /// keeps that path consistent.
    pub(super) fn observe_completion(&self) -> TaskObservation {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(done) = guard.completion.clone() {
            return TaskObservation {
                running: false,
                ok: done.ok,
                exit_code: done.exit_code,
                result: done.result,
                error: done.error,
            };
        }
        if !matches!(guard.phase, TaskPhase::Running) {
            return TaskObservation {
                running: false,
                ok: false,
                exit_code: -1,
                result: None,
                error: "task handle was not found or has already been awaited".to_string(),
            };
        }
        match guard.handle.as_mut() {
            None => TaskObservation {
                running: true,
                ok: true,
                exit_code: -1,
                result: None,
                error: String::new(),
            },
            Some(handle) => match handle.try_wait() {
                Ok(Some(status)) => {
                    let completion = TaskCompletion {
                        ok: status.success(),
                        exit_code: status.code().map(i64::from).unwrap_or(-1),
                        result: guard.return_value.clone(),
                        error: if status.success() {
                            String::new()
                        } else {
                            format!("task exited with status {status}")
                        },
                    };
                    guard.completion = Some(TaskCompletion {
                        ok: completion.ok,
                        exit_code: completion.exit_code,
                        result: completion.result.clone(),
                        error: completion.error.clone(),
                    });
                    TaskObservation {
                        running: false,
                        ok: completion.ok,
                        exit_code: completion.exit_code,
                        result: completion.result,
                        error: completion.error,
                    }
                }
                Ok(None) => TaskObservation {
                    running: true,
                    ok: true,
                    exit_code: -1,
                    result: None,
                    error: String::new(),
                },
                Err(err) => {
                    // Diagnostic-native completion: `try_wait` already
                    // returns the keyed payload, so no anyhow echo is
                    // needed. `exit_code_of_diag` walks the `Diagnostic`
                    // source chain for the code, and `flatten_chain`
                    // renders exactly what `{err:#}` printed for the
                    // single-wrap chain, keeping the stored text
                    // byte-identical.
                    let completion = TaskCompletion {
                        ok: false,
                        exit_code: exit_code_of_diag(&err).unwrap_or(1),
                        result: None,
                        error: state_diag::flatten_chain(&err),
                    };
                    guard.completion = Some(TaskCompletion {
                        ok: completion.ok,
                        exit_code: completion.exit_code,
                        result: completion.result.clone(),
                        error: completion.error.clone(),
                    });
                    TaskObservation {
                        running: false,
                        ok: completion.ok,
                        exit_code: completion.exit_code,
                        result: completion.result,
                        error: completion.error,
                    }
                }
            },
        }
    }

    /// Block until the teardown owner has consumed the handle and joined
    /// the task thread. Lock-free for callers except the wait itself.
    pub(super) fn wait_reaped(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !guard.reaped {
            guard = self.done.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Mark teardown complete and wake every rendezvous waiter.
    pub(super) fn finish_teardown(&self) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.handle = None;
            guard.reaped = true;
        }
        self.done.notify_all();
    }
}

/// Step-indexed keeper expiry for one `ASYNC` worker thread. Guards are
/// keyed by the top-level body index of the final producer step for each
/// pipe: dropping the guards for step `k` once it completes keeps the
/// pipe open across every transient gap between producers, then releases
/// it so later consumer steps in the same task observe EOF.
///
/// Slice identity (`body_addr`/`body_len`) gates discharge: nested bodies
/// (`FOR`/`IF`/`TIMEOUT`/inner `ASYNC`) execute through the same stepping
/// code with different slices and must never consume the worker's
/// top-level map.
pub(super) struct KeeperExpiry {
    body_addr: usize,
    body_len: usize,
    map: HashMap<usize, Vec<KeeperGuard>>,
}

impl KeeperExpiry {
    pub(super) fn new(
        bound: &[super::type_binder::BoundStep],
        map: HashMap<usize, Vec<KeeperGuard>>,
    ) -> Self {
        Self {
            body_addr: bound.as_ptr() as usize,
            body_len: bound.len(),
            map,
        }
    }

    pub(super) fn matches(&self, bound: &[super::type_binder::BoundStep]) -> bool {
        self.body_addr == bound.as_ptr() as usize && self.body_len == bound.len()
    }

    /// Drop the guards expiring at top-level step `idx`. Returns true when
    /// the map is drained and the expiry itself can be cleared.
    pub(super) fn expire_step(
        &mut self,
        bound: &[super::type_binder::BoundStep],
        idx: usize,
    ) -> bool {
        if self.matches(bound) {
            drop(self.map.remove(&idx));
        }
        self.map.is_empty()
    }
}

/// Defining-file call context (#322): (envs, inherit names,
/// selection, cwd). One alias shared by the resolver and every call
/// site, never a restated tuple.
pub(super) type FileCallCtx = (
    Arc<HashMap<String, String>>,
    Arc<[String]>,
    WorkspaceSelection,
    GuardedPath,
);

impl<P: ProcessManager> ExecState<P> {
    /// Script-map environment lookup for DSL evaluation (`is_exec_name`,
    /// `Expr::Env`, expansions): exact hit first, case-insensitive
    /// fallback on Windows so `{{ env:Path }}` resolves the seeded
    /// `PATH`. The map is seeded at init, so no fallback layer exists.
    pub(super) fn get_env(&self, key: &str) -> Option<&str> {
        if let Some(v) = self.envs.get(key) {
            return Some(v.as_str());
        }
        #[allow(clippy::disallowed_macros)]
        if cfg!(windows) {
            return self
                .envs
                .iter()
                .find(|(k, _)| oxdock_process::names_eq(k, key))
                .map(|(_, v)| v.as_str());
        }
        None
    }

    pub(super) fn command_ctx(&self) -> DiagnosticResult<CommandContext> {
        // Resolve the working directory through the snapshot choke point: a
        // snapshot-rooted cwd materializes here (so `RUN` executes against a
        // real directory) while a local cwd resolves purely lexically with
        // zero I/O. The seeded scratch materializes alongside: `HOME` and
        // `TMPDIR` point at it, so children writing temp or profile data
        // must observe real directories, never lexical candidates.
        let cwd = self
            .fs
            .resolve_write(&self.cwd, ".")
            .map_err(|err| state_diag::eval_workdir_resolve_failed(&err))?;
        self.cargo_scratch
            .ensure_materialized()
            .map_err(|err| state_diag::eval_scratch_materialize_failed(&err))?;
        Ok(CommandContext::new(
            &cwd.into(),
            Arc::clone(&self.envs),
            &self.cargo_scratch,
            self.fs.root(),
            self.fs.build_context(),
        ))
    }

    /// Draw the next task id, enforcing the global live-task cap and
    /// sweeping retained finished entries. Every ASYNC allocation path
    /// calls this, so named and anonymous tasks share one choke point.
    /// The live count is atomic and shared across all forked workers,
    /// so nested spawns cannot bypass the cap that a per-state scan
    /// would miss. Refusal is backpressure: a full host fails the spawn
    /// loudly instead of wedging.
    pub(super) fn alloc_task_id(&mut self) -> DiagnosticResult<u64> {
        // Purge cleanly-finished anonymous children first: their threads
        // are gone and a zero exit has no reporter, so retaining them
        // only grows the vec. Failed handles stay for the end-pipeline
        // reaper, which owns their error reporting.
        self.bg_children
            .retain_mut(|child| match child.handle.try_wait() {
                Ok(None) => true,
                Ok(Some(status)) => !status.success(),
                Err(_) => true,
            });
        self.live_tasks
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < MAX_RUNNING_TASKS as u64).then_some(n + 1)
            })
            .map_err(|_| state_diag::eval_task_cap_exceeded(MAX_RUNNING_TASKS as u64))?;
        let id = self.next_task_id.fetch_add(1, Ordering::SeqCst);
        self.sweep_finished_tasks();
        Ok(id)
    }

    /// Drop finished entries past `MAX_RETAINED_FINISHED`, oldest
    /// first. Finished means a terminal phase or a completed join;
    /// `Awaiting` entries always survive (a waiter is rendezvousing)
    /// and running entries are never touched. Evicted ids read as
    /// unknown/already-awaited afterwards, like an awaited task.
    fn sweep_finished_tasks(&self) {
        let mut finished: Vec<u64> = Vec::new();
        {
            let named = self.named_tasks.lock().unwrap_or_else(|e| e.into_inner());
            for (id, entry) in named.iter() {
                // `is_live` already exempts awaiting entries: a waiter
                // is rendezvousing on them.
                if !entry.is_live() {
                    finished.push(*id);
                }
            }
        }
        if finished.len() <= MAX_RETAINED_FINISHED {
            return;
        }
        finished.sort_unstable();
        let mut named = self.named_tasks.lock().unwrap_or_else(|e| e.into_inner());
        for id in finished.iter().take(finished.len() - MAX_RETAINED_FINISHED) {
            named.remove(id);
        }
    }

    /// Fork the execution state for a child thread. The child gets:
    /// - A cloned filesystem handle (shared snapshot backing, independent root selection)
    /// - Cloned envs, cwd, cargo scratch name, var_scopes, const_scopes
    /// - Fresh bg_children, scope_stack (empty -- child manages its own)
    /// - The spawner's lexical prefix (`scope_marks` cloned while
    ///   `scope_stack` resets, so `scope_marks.len() >=
    ///   scope_stack.len()` in forked tasks; `pop_scope` is bounded
    ///   by `scope_stack`, so the retained prefix never pops)
    /// - Block import sites flattened into the cloned unit-top site set
    ///   with the callee floor, so hidden caller block-local imports
    ///   never leak into async children spawned inside callees.
    /// - Shared assert_windows, assert_windows_stderr, exact_stdout (Arc clones)
    /// - Cloned io configuration
    /// - Independent cancel_token, active_process (child manages its own)
    /// - Shared named_tasks and next_task_id (via Arc clone)
    #[allow(dead_code)]
    pub(super) fn fork(&self) -> Self {
        // Block import sites flatten with the callee floor: only frames
        // at or above the live call floor for their unit survive, so
        // hidden caller block-local imports never leak into async
        // children spawned inside callees.
        let mut executed_import_sites = self.executed_import_sites.clone();
        for frame in &self.scope_site_frames {
            let mut live_floor = 0;
            for call in self.call_site_frames.iter().rev() {
                if call.unit == frame.unit && call.depth <= self.scope_stack.len() {
                    live_floor = call.depth;
                    break;
                }
            }
            if frame.depth < live_floor {
                continue;
            }
            let set = executed_import_sites.entry(frame.unit.clone()).or_default();
            for site in frame.sites.iter() {
                set.insert(site);
            }
        }
        Self {
            fs: self.fs.clone_box(),
            cargo_scratch: self.cargo_scratch.clone(),
            seed: Arc::clone(&self.seed),
            cwd: self.cwd.clone(),
            envs: Arc::clone(&self.envs),
            bg_children: Vec::new(),
            scope_stack: Vec::new(),
            scope_marks: self.scope_marks.clone(),
            active_scopes: self.active_scopes.clone(),
            isolated_stack: self.isolated_stack.clone(),
            io: self.io.clone(),
            assert_windows: Arc::clone(&self.assert_windows),
            assert_windows_stderr: Arc::clone(&self.assert_windows_stderr),
            exact_stdout: Arc::clone(&self.exact_stdout),
            var_scopes: self.var_scopes.clone(),
            const_scopes: self.const_scopes.clone(),
            cancel_token: Arc::new(AtomicBool::new(false)),
            // Fresh cancellation, inherited telemetry: the fork's
            // workers still attribute to the originating run.
            cancel_hub: Arc::new(CancelHub::with_counter(self.cancel_hub.worker_counter())),
            active_process: Arc::new(Mutex::new(None)),
            named_tasks: Arc::clone(&self.named_tasks),
            next_task_id: Arc::clone(&self.next_task_id),
            // Shared live count, never reset: nested workers report into
            // the same cap their spawner was admitted under.
            live_tasks: Arc::clone(&self.live_tasks),
            inside_async: true,
            in_run_shell_arg: false,
            keeper_expiry: None,
            cancellable: self.cancellable,
            reap_floor: self.reap_floor,
            functions: self.functions.clone(),
            entry_file: self.entry_file.clone(),
            import_stack: self.import_stack.clone(),
            modules: self.modules.clone(),
            module_stack: self.module_stack.clone(),
            executed_import_sites,
            closure: Arc::clone(&self.closure),
            call_site_frames: self.call_site_frames.clone(),
            scope_site_frames: Vec::new(),
            init_scope_depths: Vec::new(),
            func_floors: self.func_floors.clone(),
            module_table: self.module_table.clone(),
            type_env: self.type_env.clone(),
            module_states: self.module_states.clone(),
            call_depth: self.call_depth,
            init_inherit_stack: self.init_inherit_stack.clone(),
            task_id: self.task_id,
            // Forks start with an empty manifest: async children record
            // their own executions; the guest packs the root manifest.
            push_manifest: Vec::new(),
            _marker: PhantomData,
        }
    }

    /// Whether `pipe` may promote to an OS kernel pair on behalf of
    /// `task_id`: only when it was declared by that same task and no
    /// spawned child can observe it. Anything else stays script-backed, so
    /// concurrent tasks can never disagree about EOF propagation.
    /// Spawning tasks pass their worker id (not the spawner's): promotion
    /// is judged from the worker's perspective, since it is the worker's
    /// bindings that will hold raw descriptors.
    pub(super) fn can_promote_in_task(pipe: &oxdock_pipe::PipeHandle, task_id: u64) -> bool {
        pipe.declaring_task() == task_id && !pipe.has_escaped()
    }

    /// Whether `pipe` may promote on the current thread (main flow and
    /// inline resolves).
    pub(super) fn can_promote_to_os(&self, pipe: &oxdock_pipe::PipeHandle) -> bool {
        Self::can_promote_in_task(pipe, self.task_id)
    }

    /// Mark every pipe visible in scope as shared-with-a-child. Called
    /// synchronously on the spawner before a worker thread starts: forking
    /// copies the whole environment, so every visible pipe is capturable
    /// whether or not the child body names it. Over-marking only costs
    /// zero-copy opportunities, never correctness.
    pub(super) fn mark_captured_pipes_escaped(&self) {
        for scope in self.var_scopes.iter() {
            for (_, value) in scope.values() {
                mark_value_pipes_escaped(value);
            }
        }
        for record in self.modules.values() {
            if let Some(init) = record.init.as_ref() {
                for entry in init.vars.values() {
                    mark_value_pipes_escaped(&entry.1);
                }
            }
        }
    }

    pub(super) fn push_var_scope(&mut self) {
        self.var_scopes.push(HashMap::new());
        self.const_scopes.push(HashSet::new());
    }

    pub(super) fn pop_var_scope(&mut self) {
        self.var_scopes.pop();
        self.const_scopes.pop();
    }

    /// Reset module-owned env (#115, #322): env to the module init
    /// stored map. Workspace and cwd are reset separately by the
    /// caller to the snapshot jail, so a module never observes the
    /// importer workspace. The surrounding `push_scope` restores the
    /// caller afterwards.
    pub(super) fn reset_module_env(&mut self, envs: Arc<HashMap<String, String>>) {
        self.envs = envs;
    }

    /// Entry top-level tracking (#322 follow-up): true only for the
    /// entry prelude itself, never inside any call, module, or
    /// lexical block. Blocks (`ISOLATED`, `IF`, `FOR`, `WHILE`,
    /// `SWITCH`, `WITH_IO`) push `scope_stack` so their env unwinds
    /// on exit; capturing those writes would leak block-scoped and
    /// isolated secrets into every later entry call. Guard-gated
    /// top-level statements execute without pushing a scope, so
    /// conditional configuration still seeds the prelude. Caller
    /// env must never flow into the entry prelude store: `INHERIT_ENV`
    /// inherits from the engine, never another script, ever.
    pub(super) fn is_entry_top_level(&self) -> bool {
        self.call_depth == 0 && self.module_stack.is_empty() && self.scope_stack.is_empty()
    }

    /// Defining-file call context (#322): the single owner resolving
    /// what a `FUNC` body restores. The definition-site jail wins
    /// when the definition sealed one; otherwise the defining file
    /// fallback applies (module init jail, entry snapshot default).
    /// Env always resolves file-level (module init delta, entry
    /// prelude) with `INHERIT_ENV` re-read from the engine, never
    /// caller ambient. One lookup for every file, entry included:
    /// the entry record lives under the sentinel, so callers never
    /// restate a `Some`/`None` branch. Spelled once as [`FileCallCtx`].
    pub(super) fn callee_file_ctx(
        &self,
        module_key: Option<&str>,
        def_jail: Option<(WorkspaceSelection, GuardedPath)>,
    ) -> Option<FileCallCtx> {
        let unit = super::import::unit_key(module_key);
        if let Some((selection, cwd)) = def_jail {
            let (envs, inherit_names) = self.modules.get(unit).and_then(|record| {
                record
                    .init
                    .as_ref()
                    .map(|init| (init.envs.clone(), init.inherit_names.clone()))
            })?;
            return Some((envs, inherit_names, selection, cwd));
        }
        self.modules.get(unit).and_then(|record| {
            record.init.as_ref().map(|init| {
                (
                    init.envs.clone(),
                    init.inherit_names.clone(),
                    init.selection,
                    init.cwd.clone(),
                )
            })
        })
    }

    /// Enter a lexical scope: snapshot cwd/root/envs and open a fresh
    /// variable scope. Blocks scope everything (LET/ENV/WORKDIR/WORKSPACE);
    /// only pipes (ExecIo) and filesystem effects cross scope boundaries.
    /// Function definitions scope through the registry's own frames.
    /// Pushes an unmapped cursor mark: frames with compile-time
    /// coordinates enter through `enter_scope` instead.
    pub(super) fn push_scope(&mut self) {
        self.scope_stack.push(ScopeSnapshot {
            cwd: self.cwd.clone(),
            selection: self.fs.selection(),
            envs: Arc::clone(&self.envs),
        });
        self.functions.push_scope();
        self.push_var_scope();
        self.scope_marks.push(ScopeFrameMark {
            unit: None,
            scope: None,
        });
    }

    /// Exit a lexical scope, restoring everything `push_scope` saved
    /// plus dropping block import site frames deeper than the surviving
    /// stack, so block imports unwind with their block. Clears the
    /// frame's scope bit when mapped, so only live frames stay marked.
    /// Unit roots never clear (a unit stays live for the run once
    /// seeded). Recursive and repeated entries share one bit per
    /// scope, so the innermost exit clears while no outer frame can
    /// still reference it: calls park the cursor and their unit's set
    /// across the boundary (see `park_unit_scopes`), and the scope
    /// graph is acyclic, so the same `(unit, scope)` never appears
    /// twice on the cursor.
    pub(super) fn pop_scope(&mut self) -> DiagnosticResult<()> {
        let snapshot = self
            .scope_stack
            .pop()
            .ok_or_else(state_diag::eval_scope_underflow)?;
        self.fs.restore_selection(snapshot.selection);
        self.cwd = snapshot.cwd;
        self.envs = snapshot.envs;
        self.functions.pop_scope();
        self.pop_var_scope();
        let depth = self.scope_stack.len();
        self.scope_site_frames.retain(|frame| frame.depth <= depth);
        if let Some(mark) = self.scope_marks.pop()
            && let (Some(unit), Some(scope)) = (mark.unit, mark.scope)
            && let Some(set) = self.active_scopes.get_mut(&unit)
        {
            let is_root = self
                .closure
                .scopes
                .get(&unit)
                .is_some_and(|graph| graph.root == scope);
            if !is_root {
                set.remove(scope);
            }
        }
        Ok(())
    }

    /// Resolve the child scope opened by the step at `site` in
    /// `unit` under the current cursor. An empty cursor resolves
    /// against the unit root (run start); an unmapped cursor top
    /// resolves nothing, so frames under expression blocks and host
    /// calls stay dark. A cursor top from another unit never matches
    /// (calls resolve exactly, never through the caller): returns
    /// `None` instead of aliasing a foreign scope.
    fn resolve_child_scope(
        &self,
        unit: &str,
        site: super::type_binder::DefSite,
    ) -> Option<super::type_binder::ScopeId> {
        let graph = self.closure.scopes.get(unit)?;
        let parent = match self.scope_marks.last() {
            None => graph.root,
            Some(mark) => {
                if mark.unit.as_deref() != Some(unit) {
                    return None;
                }
                mark.scope?
            }
        };
        graph.find_child_scope(parent, site)
    }

    /// Seed a unit's root scope as live (idempotent): unit init and
    /// first-marking route here, so the root bit needs no cursor
    /// entry of its own. No graph yet (pre-closure) seeds nothing.
    pub(super) fn seed_unit_root(&mut self, unit: &str) {
        let Some(graph) = self.closure.scopes.get(unit) else {
            return;
        };
        let root = graph.root;
        self.active_scopes
            .entry(unit.to_string())
            .or_default()
            .insert(root);
    }

    /// Park one unit's live set for call isolation: remove the
    /// unit's current `ScopeSet`, re-seed its root when the unit has
    /// a retained graph, and return the prior set. The callee then
    /// executes with strictly `{root, func}`; the caller restores
    /// the prior set after the call frame pops, on every exit path.
    /// Only the callee's unit is touched, so roots seeded for other
    /// modules during the call survive.
    pub(super) fn park_unit_scopes(&mut self, unit: &str) -> Option<super::type_binder::ScopeSet> {
        let saved = self.active_scopes.remove(unit);
        self.seed_unit_root(unit);
        saved
    }

    /// Restore a unit set parked by `park_unit_scopes`: the exact
    /// prior set returns (absent stays absent), discarding whatever
    /// the callee marked.
    pub(super) fn restore_unit_scopes(
        &mut self,
        unit: &str,
        saved: Option<super::type_binder::ScopeSet>,
    ) {
        match saved {
            Some(set) => {
                self.active_scopes.insert(unit.to_string(), set);
            }
            None => {
                self.active_scopes.remove(unit);
            }
        }
    }

    /// Push a mapped lexical frame: the caller resolved `id` in
    /// `unit`'s retained graph (coordinate child, exact `FuncBody`
    /// key, or unit root). Marks the bit and records the cursor.
    /// Single owner for the push-mark rule; every resolved frame
    /// boundary routes here.
    pub(super) fn push_mapped_scope(&mut self, unit: &str, id: super::type_binder::ScopeId) {
        if !self.active_scopes.contains_key(unit) {
            self.seed_unit_root(unit);
        }
        self.push_scope();
        if let Some(set) = self.active_scopes.get_mut(unit) {
            set.insert(id);
        }
        if let Some(mark) = self.scope_marks.last_mut() {
            mark.unit = Some(unit.to_string());
            mark.scope = Some(id);
        }
    }

    /// Enter a lexical scope with its compile-time site: resolve
    /// the child under the cursor, then push it mapped. Unresolvable
    /// sites (and units with no retained graph) push a bare
    /// frame, exactly like `push_scope`. Call only after the frame's
    /// guard passes: guard-failed markers push bare so skipped blocks
    /// never mark.
    pub(super) fn enter_scope(&mut self, unit: &str, site: super::type_binder::DefSite) {
        match self.resolve_child_scope(unit, site) {
            Some(id) => self.push_mapped_scope(unit, id),
            None => self.push_scope(),
        }
    }

    /// Enter a bare-block scope opened by the step at `site`:
    /// the block's own static guard decides, not the opening step's
    /// combined guard. A live block whose first inner step carries
    /// its own failing guard still marks (the step skips but the
    /// block runs); a guard-failed block pushes bare so skipped
    /// blocks never mark. Unresolvable sites push bare, exactly
    /// like `push_scope`. Single owner for the marker resolve-guard
    /// rule; the bound walker routes every `Block` frame here.
    pub(super) fn enter_block_scope(&mut self, unit: &str, site: super::type_binder::DefSite) {
        let resolved = self.resolve_child_scope(unit, site);
        match resolved {
            Some(id) => {
                let passes = self
                    .closure
                    .scopes
                    .get(unit)
                    .and_then(|graph| graph.scopes.get(id.0 as usize))
                    .and_then(|node| node.guard.as_ref())
                    .is_none_or(|guard| {
                        oxdock_parser::guard_option_allows(Some(guard), &self.envs)
                    });
                if passes {
                    self.push_mapped_scope(unit, id);
                } else {
                    self.push_scope();
                }
            }
            None => self.push_scope(),
        }
    }

    /// Park the lexical cursor for module-init isolation: the init
    /// body runs in the module's own lexical context, not nested
    /// under the importer's frames. Restore with
    /// `restore_scope_cursor` after the init frame pops; error paths
    /// abort the run, so a leaked park cannot observe stale scopes.
    pub(super) fn park_scope_cursor(&mut self) -> Vec<ScopeFrameMark> {
        std::mem::take(&mut self.scope_marks)
    }

    /// Restore a cursor parked by `park_scope_cursor`.
    pub(super) fn restore_scope_cursor(&mut self, parked: Vec<ScopeFrameMark>) {
        self.scope_marks = parked;
    }
    pub(super) fn declare_var(
        &mut self,
        key: String,
        kind: TypeTag,
        value: Value,
    ) -> DiagnosticResult<()> {
        if self
            .var_scopes
            .last()
            .map(|s| s.contains_key(&key))
            .unwrap_or(false)
        {
            return Err(state_diag::eval_redeclare_var(&key));
        }
        let coerced = super::args::coerce_value(value, &kind)?;
        let scope = self
            .var_scopes
            .last_mut()
            .ok_or_else(state_diag::eval_no_var_scope)?;
        scope.insert(key, (kind, coerced));
        Ok(())
    }

    /// Declare a `CONST` binding: same namespace as
    /// [`declare_var`](Self::declare_var)
    /// (a `LET` and a `CONST` cannot share a name in one frame), then
    /// mark the frame const and deep-freeze the value, so nested
    /// containers freeze with the binding instead of aliasing a
    /// mutable buffer.
    pub(super) fn declare_const(
        &mut self,
        key: String,
        kind: TypeTag,
        value: Value,
    ) -> DiagnosticResult<()> {
        let at_entry_top = self.is_entry_top_level();
        if self
            .var_scopes
            .last()
            .map(|s| s.contains_key(&key))
            .unwrap_or(false)
        {
            return Err(state_diag::eval_redeclare_const(&key));
        }
        let coerced = super::args::coerce_value(value, &kind)?;
        let frozen = Value::deep_freeze(&coerced);
        let scope = self
            .var_scopes
            .last_mut()
            .ok_or_else(state_diag::eval_no_var_scope)?;
        scope.insert(key.clone(), (kind.clone(), frozen.clone()));
        if let Some(frame) = self.const_scopes.last_mut() {
            frame.insert(key.clone());
        }
        if at_entry_top {
            // Entry prelude capture: the entry record's init store
            // holds the top-level `CONST`s seeded into every entry
            // call, mirroring how module inits drain theirs.
            if let Some(init) = self
                .modules
                .get_mut(super::import::ENTRY_UNIT)
                .and_then(|record| record.init.as_mut())
            {
                init.vars.insert(key.clone(), (kind, frozen));
                init.const_vars.insert(key);
            }
        }
        Ok(())
    }

    /// Whether the entry-`CONST` fallback applies here: entry context
    /// (no owning module) whose caller is also entry (or top level).
    /// Entry callees called from module code stay params-only, so a
    /// module caller never observes entry file state. Single owner
    /// for the caller check every entry fallback reads.
    fn entry_fallback_allowed(&self) -> bool {
        if self.current_module().is_some() {
            return false;
        }
        match self.module_stack.len() {
            0 => true,
            1 => true,
            _ => matches!(
                self.module_stack.get(self.module_stack.len() - 2),
                None | Some(None)
            ),
        }
    }

    /// Entry-`CONST` fallback init: the entry record's init when the
    /// fallback is allowed (entry context whose caller is also entry).
    /// Single owner for the caller check plus the init borrow, so
    /// every entry fallback reads hashes `ENTRY_UNIT` and checks the
    /// caller once. Call sites filter to `const_vars`, so `LET`s never
    /// cross.
    fn entry_const_init(&self) -> Option<&ModuleInit> {
        if !self.entry_fallback_allowed() {
            return None;
        }
        self.modules.get(super::import::ENTRY_UNIT)?.init.as_ref()
    }

    /// Whether `key` names a `CONST` binding visible here: the
    /// innermost lexical frame holding the name decides (a local
    /// `LET` shadowing a module-level `CONST` stays mutable), exactly
    /// mirroring [`mutate_var`](Self::mutate_var)'s resolution; only
    /// when no lexical frame declares the name does the owning
    /// module's shared store answer. Single owner for the const check
    /// behind `$var = <expr>` reassignment and `LIST_APPEND`.
    pub(super) fn is_const_var(&self, key: &str) -> bool {
        for idx in (0..self.var_scopes.len()).rev() {
            if self.var_scopes[idx].contains_key(key) {
                return self
                    .const_scopes
                    .get(idx)
                    .is_some_and(|frame| frame.contains(key));
            }
        }
        if let Some(module) = self.current_module()
            && let Some(record) = self.modules.get(&module)
            && let Some(init) = record.init.as_ref()
            && init.vars.contains_key(key)
        {
            return init.const_vars.contains(key);
        }
        // Entry `CONST`s are visible by fallback (#318): no synthetic
        // seed frame, just the init store filtered to consts.
        self.entry_const_init()
            .is_some_and(|init| init.vars.contains_key(key) && init.const_vars.contains(key))
    }

    /// Shared declaration switch behind `LET` and `CONST` capture,
    /// async, and await paths: one call site per declare, so a new
    /// binding form cannot forget the const branch.
    pub(super) fn declare_binding(
        &mut self,
        key: String,
        kind: TypeTag,
        value: Value,
        is_const: bool,
    ) -> DiagnosticResult<()> {
        if is_const {
            self.declare_const(key, kind, value)
        } else {
            self.declare_var(key, kind, value)
        }
    }

    pub(super) fn mutate_var(&mut self, key: &str, value: Value) -> DiagnosticResult<()> {
        if self.is_const_var(key) {
            return Err(state_diag::eval_const_mutation(key));
        }
        let kind = self
            .var_scopes
            .iter()
            .rev()
            .find_map(|s| s.get(key).map(|(k, _)| k.clone()))
            .or_else(|| self.module_var(key).map(|(k, _)| k.clone()))
            .ok_or_else(|| state_diag::eval_undeclared_declare(key, KEYWORD_TYPE))?;
        let coerced = super::args::coerce_value(value, &kind)?;
        for scope in self.var_scopes.iter_mut().rev() {
            if let Some(slot) = scope.get_mut(key) {
                slot.1 = coerced;
                return Ok(());
            }
        }
        // Not a lexical binding: update the owning module's shared
        // store in place, so every alias observes the mutation.
        if let Some((_, stored)) = self.module_var_mut(key) {
            *stored = coerced;
            return Ok(());
        }
        Err(state_diag::eval_undeclared(key))
    }

    /// Append `item` to the `LIST` binding `key` in place. Copy-on-write:
    /// the buffer detaches only when shared, so aliases keep their
    /// contents; the sole owner mutates with no copy. Bails for
    /// undeclared names and non-list bindings. Shaped lists validate
    /// the item against the element tag, so a push can never silently
    /// corrupt the shape the declaration promises.
    pub(super) fn push_into_list(&mut self, key: &str, item: Value) -> DiagnosticResult<()> {
        if self.is_const_var(key) {
            return Err(state_diag::eval_const_mutation(key));
        }
        let kind = self
            .var_scopes
            .iter()
            .rev()
            .find_map(|s| s.get(key).map(|(k, _)| k.clone()))
            .or_else(|| self.module_var(key).map(|(k, _)| k.clone()))
            .ok_or_else(|| {
                state_diag::eval_undeclared_declare(key, &format!("{LIST_TYPE_NAME}<...>"))
            })?;
        let element = match kind {
            TypeTag::List => None,
            TypeTag::ListOf(element) => Some(element.as_ref().clone()),
            _ => {
                return Err(state_diag::eval_list_not_list(key, kind.name()));
            }
        };
        for scope in self.var_scopes.iter_mut().rev() {
            if let Some(slot) = scope.get_mut(key) {
                if slot.1.is_frozen() {
                    return Err(state_diag::eval_const_mutation(key));
                }
                let list = slot
                    .1
                    .as_list_mut()
                    .ok_or_else(|| state_diag::eval_list_value_not_list(key))?;
                if let Some(expected) = element {
                    oxdock_parser::check_value_at(
                        &expected,
                        &item,
                        &format!("{}[{}]", sigil_var(key), list.len()),
                    )
                    .map_err(|err| state_diag::eval_list_element_failed(&err))?;
                }
                list.push(item);
                return Ok(());
            }
        }
        // Not a lexical binding: append to the owning module's shared
        // store in place, so module-global lists stay appendable from
        // module-owned functions with no importer visibility.
        if let Some((_, value)) = self.module_var_mut(key) {
            if value.is_frozen() {
                return Err(state_diag::eval_const_mutation(key));
            }
            let list = value
                .as_list_mut()
                .ok_or_else(|| state_diag::eval_list_value_not_list(key))?;
            if let Some(expected) = element {
                oxdock_parser::check_value_at(
                    &expected,
                    &item,
                    &format!("{}[{}]", sigil_var(key), list.len()),
                )
                .map_err(|err| state_diag::eval_list_element_failed(&err))?;
            }
            list.push(item);
            return Ok(());
        }
        Err(state_diag::eval_undeclared(key))
    }

    pub(super) fn get_var(&self, key: &str) -> Option<Value> {
        // Walk scopes from innermost to outermost
        for scope in self.var_scopes.iter().rev() {
            if let Some((_, value)) = scope.get(key) {
                return Some(value.clone());
            }
        }
        // Module-owned code falls back to the owning module's shared
        // store (#115): one file's functions share one global state.
        if let Some((_, value)) = self.module_var(key) {
            return Some(value.clone());
        }
        // Entry `CONST` fallback (#318): same init-store read the seed
        // frame copied, filtered to consts so `LET`s never cross.
        if let Some(init) = self.entry_const_init()
            && let Some((_, value)) = init.vars.get(key)
            && init.const_vars.contains(key)
        {
            return Some(value.clone());
        }
        None
    }

    pub(super) fn get_var_typed(&self, key: &str) -> Option<(TypeTag, Value)> {
        for scope in self.var_scopes.iter().rev() {
            if let Some(entry) = scope.get(key) {
                return Some(entry.clone());
            }
        }
        if let Some(entry) = self.module_var(key) {
            return Some(entry.clone());
        }
        if let Some(init) = self.entry_const_init()
            && let Some(entry) = init.vars.get(key)
            && init.const_vars.contains(key)
        {
            return Some(entry.clone());
        }
        None
    }

    /// Owning module of the executing code (#115): the top of the
    /// module stack when it names a module, `None` past an entry
    /// boundary or outside any module. Lookups stop at the first
    /// entry from the top, so entry functions called from module
    /// code stay params-only.
    pub(super) fn current_module(&self) -> Option<String> {
        match self.module_stack.last() {
            Some(Some(key)) => Some(key.clone()),
            _ => None,
        }
    }

    /// Frame-1 file scope for one unit: entry and modules share this
    /// one lookup, so the runtime walk reads the same shape for both.
    /// `None` only when the unit record is absent (never after
    /// validation, which registers the entry record).
    pub(super) fn unit_top_funcs(&self, unit: &str) -> Option<&HashMap<String, Vec<RawFuncDef>>> {
        self.modules.get(unit).map(|record| &record.top_funcs)
    }

    /// One lookup for the owning module's shared store (#115): the
    /// single fallback every variable accessor uses after its lexical
    /// walk misses, so module-global visibility lives in exactly one
    /// place. Entry code never reaches here (its boundary pushes
    /// `None`, and `current_module` yields nothing then).
    fn module_var(&self, key: &str) -> Option<&(TypeTag, Value)> {
        self.module_store()?.get(key)
    }

    /// Mutable twin of [`ExecState::module_var`], for the two
    /// accessors that write through to the store in place.
    fn module_var_mut(&mut self, key: &str) -> Option<&mut (TypeTag, Value)> {
        self.module_store_mut()?.get_mut(key)
    }

    /// Get a flattened view of all variables across all scopes.
    /// Inner scopes take precedence over outer scopes. Module-owned
    /// code additionally sees the owning module's shared store beneath
    /// every lexical frame; entry code sees the entry `CONST` fallback
    /// (filtered to consts) instead of a seed frame.
    pub(super) fn all_vars(&self) -> HashMap<String, Value> {
        let mut result = HashMap::new();
        for scope in self.var_scopes.iter().rev() {
            for (k, (_, v)) in scope {
                result.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        if let Some(store) = self.module_store() {
            for (k, (_, v)) in store {
                result.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        if let Some(init) = self.entry_const_init() {
            for (k, (_, v)) in &init.vars {
                if init.const_vars.contains(k) {
                    result.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
        result
    }

    /// Borrow the owning module's shared store, if any. The single
    /// map behind [`ExecState::module_var`], exposed whole for the
    /// one accessor that flattens every binding.
    fn module_store(&self) -> Option<&HashMap<String, (TypeTag, Value)>> {
        let module = self.current_module()?;
        self.modules
            .get(&module)?
            .init
            .as_ref()
            .map(|init| &init.vars)
    }

    /// Mutable twin of [`ExecState::module_store`], for the accessors
    /// that write through to the store in place.
    fn module_store_mut(&mut self) -> Option<&mut HashMap<String, (TypeTag, Value)>> {
        let module = self.current_module()?;
        self.modules
            .get_mut(&module)?
            .init
            .as_mut()
            .map(|init| &mut init.vars)
    }
}

/// Mark every pipe handle reachable from `value` as shared-with-a-child.
/// Pipes travel inside lists and maps (`LET $bag: LIST = [$p]`), so a
/// shallow top-level check would miss them and let a later promotion
/// corrupt the shared EOF contract. Values form a tree, so recursion
/// terminates; host-opaque payloads cannot carry handles.
fn mark_value_pipes_escaped(value: &Value) {
    if let Some(handle) = value.as_pipe_handle() {
        handle.mark_escaped();
        return;
    }
    if let Some(items) = value.as_list() {
        for item in items {
            mark_value_pipes_escaped(item);
        }
    }
    if let Some(entries) = value.as_map() {
        for item in entries.values() {
            mark_value_pipes_escaped(item);
        }
    }
}
