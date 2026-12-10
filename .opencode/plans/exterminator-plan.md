# Exterminator Plan — compile-once BoundProgram (single architecture)

Goal: `static_check` becomes a mandatory lowering compiler.
`Raw &[Step] -> ClosureGraph -> BoundProgram`. Runtime executes only `BoundProgram`.
No parallel implementations. No compat shims. Fail closed with keyed diagnostics.

## 0. Non-goals

No new syntax. No transitional fallbacks.

## 1. Seam audit (why the current code is dual-language)

| Subsystem | Static representation | Runtime representation |
|---|---|---|
| Lexical scope and call floors | `Env` frames + `BodyScopes` + harvest scope maps + `func_harvest_stack` in `oxdock_core::exec::static_check` | `ExecState` `var_scopes` / `const_scopes` / `scope_stack` / alias and harvest frames / `func_floors` / `executed_alias_targets` / `unit_top_harvests` in `oxdock_core::exec::state` and `oxdock_core::exec::import` |
| Import graph and file walking | `expand_import_closure` / `expand_walk` + `unit_imports` + `scan_harvest_steps` + `merge_harvests_in` | `dry_run_walk` + `import_file` + `import_funcs` + `resolve_own_type_harvests` |
| Type resolution | `CleanResolver` + `TypeRegistry::harvested` in `oxdock_core::exec::typing` | `FrozenLookup` + `TargetScope` + `HarvestBindings` + lazy `execute_call_entry` rebuild in `oxdock_core::exec::handlers` |
| Callable and constant resolution | `Checker::funcs`, `home_funcs`, `Env::func_frames`, `module_const_exports` | `FunctionRegistry`, `ModuleRecord::top_funcs`, `ExecState::harvest_map`, `const_scopes` |
| Expression and template typing vs eval | `Checker::infer_expr`, RPN checker, placeholder checker | `oxdock_core::exec::args` evaluator + `oxdock_process::expand::StreamingExpand` |

## 2. Target: BoundProgram IR

```text
Raw Source / &[Step]
        |
        v
Phase 1: Module and Import Loader — ClosureBuilder
- Resolves all file/host paths once, single file-before-host rule
- Evaluates static platform guards, prunes dead branches
- Folds flat scope markers into Block trees + ImportDirective nodes
- Produces immutable ClosureGraph
        |
        v
Phase 2: Symbol, Scope and Type Binder — type_binder
- Single ScopeArena, resolves every spelling once
- Every Var/Const -> SlotId, Func -> SymId, Type -> TypeTag
- Emits BoundProgram (zero unresolved names)
        |
        +--> Dry-Run Printer (walks BoundProgram)
        +--> MCP Tool Schema Builder (reads BoundProgram exports)
        v
Phase 3: Pure Operational Executor
- Indexes by SlotId / SymId / UnitId
- Zero string type resolution, zero lazy rebuilds
```

`execute_steps` over raw `&[Step]` (internal `steps::execute_steps`) is
deleted. All entry points go through `compile_closure` before the
internal `execute_bound_program(&BoundProgram)` executor. Public Rust
entry points that accept `&[Step]` (`Engine::run_steps`,
`run_steps_with_manager*`, `run_steps_with_lazy_snapshot*`,
`oxdock-embed`) are kept as wrappers: they run `compile_closure` first,
then call the bound executor. `McpSession::init` compiles once; tool
calls use `execute_bound_func(&BoundProgram, FuncSymId, &[Value])`
directly — no synthetic `StepKind::Call` AST nodes and no
`execute_single_step_with_generation` over raw steps. `REMOTE`
`BoundStep::RemoteBlock` retains both the bound local body (bound
transfer `VarAddr` values) and the serializable `Arc<[Step]>` transport
payload required by `RemoteRunner`.

## 3. Phase 1: closure builder (`closure.rs`)

Replace `expand_walk`, `expand_walk_top`, `dry_run_walk`,
`dry_run_walk_top_imports`, `unit_imports`, `scan_harvest_steps` with one
`ClosureBuilder`.

- Assign dense `UnitId` (`ENTRY = 0`) and `HostModId`.
- Lower `IMPORT` once into:
  - `ImportDirective::HostModule`
  - `ImportDirective::HostTypes`
  - `ImportDirective::FileFull`
  - `ImportDirective::FileHarvest`
- Single file-before-host check here. Downstream never probes filesystem or
  `module_table` to guess file-vs-host.
- Fold parser flat `scope_enter` / `scope_exit` markers into
  `LoweredStep::Block { guard, body }` here. After this point zero files
  outside `closure.rs` read scope markers. This fixes dry-run
  `HostModule` scope-balancing by construction.
- Delete `validate_import_body_types` and `ExecState::validated_modules`.
  Every file compiles in the full graph before step 0. No isolated
  single-file validation.
- Delete lazy `build_unit_tables` rebuild in `execute_call_entry`.
  Unit tables are immutable Phase 2 products.
- Delete `dry_run_walk` and `dry_run_walk_top_imports`. Dry-run walks
  `BoundProgram`.

## 4. Phase 2: scope graph and type binder (`type_binder.rs`)

Delete `FrozenLookup`, `TypeRegistry::harvested`,
`ExecState::unit_top_harvests`, `ScopeHarvestFrame`, `BodyScopes`,
harvest scope maps, and alias frame twins.

- One `ScopeGraph` per unit. Every block (`{ ... }`, `IF` arm, `FOR`,
  `WHILE`, `TIMEOUT`, `FAIL`, `REMOTE`, `ASYNC`, `FUNC` body) gets `ScopeId`
  with a parent pointer. `FUNC` bodies parent to `unit_root_scope`:
  call-floor isolation is structural, not `live_floor` arithmetic.
- Bind every `LET` / param / return / `TYPE` spelling once against
  `(UnitId, ScopeId, StepPos)` into canonical `TypeTag`. `BoundBind` and
  `BoundFuncDef` store the tag. Runtime never parses type strings;
  `resolve_script_params` reads bound params.
- Single structural equality: `oxdock_core::exec::typing::tags_equal`.
  Delete `structural_tags_equal` and `unified_const_tag` twins.
- Single host-type owner: `TypeSnapshot::host_owned_tag_free` and
  `TypeSnapshot::bare_across_imports`. Delete wrapper copies.
- Single alias matcher: `oxdock_core::exec::native::classify_alias_call`
  runs once at compile time. Runtime never formats `SCRIPT::` / `ALIAS::`
  strings for lookup.
- Platform guards prune in Phase 1. Environment guards assign `GuardBit`
  in `BoundUnit`. Runtime keeps only `BitSet<ImportSiteId>` per unit.
  `STD::TYPES()` / `STD::TYPE_DESCRIBE()` and `STD::FUNCS()` /
  `STD::DESCRIBE()` query the same `ScopeGraph` filtered by executed
  imports: visible type symbols plus visible function symbols
  (`HostFuncId` / `FuncSymId`, `ALIAS::FUNC` and harvested bindings gated
  by `BitSet<ImportSiteId>`). No runtime alias/harvest map mutation, no
  string `FunctionRegistry` view cloning for introspection.

### Dominance and call-graph rule (normative)

`FUNC` body parent is `unit_root_scope`. Visibility is call-site
dominance, never definition-site walk order:

- Called during own unit top-level init: compute the unit `CallGraph`
  earliest top-level call index. The body observes only unit-top
  `ImportSiteId` values and `Const` / `Let` slots dominating that call.
- Not called during own unit init (exported `.oxfile` library funcs,
  `EXPORT`ed MCP tools, helpers reachable only from those exports):
  the body observes the post-init unit-top scope, because external and
  MCP callers run only after unit init completes.
- Single-file validation is deleted, so no probe leniency exists.

### Return-path verification

`FuncDef` signatures declare param and return `TypeTag` values resolved
once during signature binding. `type_binder` checks each body once for
exhaustive return coverage (`!falls_through` for non-`VOID`) and
synthesizes `HandleOf<T>` payload tags on `BoundStep::Async` so `Await`
checks against the bound tag. This replaces `Checker::inferred` with an
explicit `BoundFuncSig` + return proof, preserving `VOID` / `ANY` /
union narrowing and missing-return detection across untaken arms.

## 5. Phase 3: callables, slots, coercion, templates

- `BoundCall` carries `CallTarget::Host`, `CallTarget::Script(FuncSymId)`,
  or `CallTarget::GuardedOverloads`. Delete string `FunctionRegistry`
  view cloning and `harvest_map`. `STD::FUNCS()` / `STD::DESCRIBE()` read
  the same `ScopeGraph` + `BitSet<ImportSiteId>` function visibility.
- Variable addressing splits in two. `VarAddr::Unit { unit: UnitId, slot: SlotId }`
  addresses unit-top `LET` / `CONST` slots (fixed per unit). `VarAddr::Local
  { frame_offset: u16, slot: SlotId }` addresses call-frame locals relative
  to the active frame base pointer `fp`; `ASYNC` `fork()` clones live frames
  above `fp`. Each `BoundUnit` stores `slot_names: Vec<String>` to materialize
  `EngineOutput.bindings: BTreeMap<String, Value>` (and `EXPAND` variable maps)
  at boundaries with zero string lookups during step execution.
- One coercion kernel in `oxdock_core::exec::typing::coercion`:
  `can_coerce` at compile time emits `BoundExpr::Coerce(CoercionOp)`,
  runtime runs `apply_coercion`. Runtime never guesses coercion.
- Compile inline `{{ ... }}` into
  `BoundTemplatePart::{Lit, Env, Expr(BoundExpr)}` during binding.
  `oxdock-process` inline expansion becomes a byte writer fed pre-evaluated
  values.
- `EXPAND <src> <dst>` (external `.tmpl` files read from `WorkspaceFs` at
  runtime, including files written by earlier steps) is not pre-compiled.
  `BoundStep::Expand` carries the call-site `ScopeViewId` (plus override map).
  At runtime `StreamingExpand` calls back into `oxdock-core` with each
  `TemplateSegment::Placeholder`: parse via `oxdock-parser`, bind with the
  same Phase 2 expression binder against `ScopeViewId`, evaluate the resulting
  `BoundExpr`. One binder, one evaluator; external-file expansion keeps working.
- Guard fixes: delete `oxdock_core::exec::remote::statically_false_guard`,
  call `oxdock_parser::guard_satisfiable`. Add a parser-owned `GuardExpr`
  visitor for env-name collection instead of hand-matching in static.

## 5b. ExecState consolidation (frozen retention vs live tracking)

- Compile-once maps keyed by unit (`directives`, `scopes`, `binds`,
  `func_sigs`, `return_proofs`) collapse into one immutable struct
  (`RetainedClosure`) with one init, one `Arc` `fork` clone, and one
  atomic `compile_closure` publish. This is the pattern for frozen
  retention only.
- Live execution tracking stays separate with its own owners:
  executed sites (`executed_import_sites` + `scope_site_frames`),
  alias targets (`executed_alias_targets` + `scope_alias_frames` +
  `call_alias_frames`), harvests (`harvest_map` + `unit_top_harvests`
  + `scope_harvest_frames`), and call floors (`func_floors`,
  `call_depth`). These mutate per step, reaped on `pop_scope` and
  flattened on `fork` with call-floor rules. Never merge `Arc`-shared
  immutable retention with per-step mutable tracking in one struct.

## 6. Execution sequence (subtractive PRs)

- [x] PR 1 (gateway + lazy-path deletions) — `closure.rs` with `UnitId` /
  `HostModId` / `ImportDirective` IR + `LoweredStep::Block` trees +
  `compile_closure` wired through `validate_closure_for_run`; deleted
  `validate_import_body_types`, `validated_modules`, lazy
  `build_unit_tables` rebuild in `execute_call_entry` (fail-closed
  `dsl.eval.closure_missing`); nested units probe with `is_entry = false`;
  shared test helpers and affected tests run through `compile_closure`.
  Dry-run host-vs-file classification routes through
  `ImportDirective::lower` (single owner).
- [ ] PR 1 (deferred to BoundProgram) — dry-run walks the
  compiled graph: twin file loader, scope
  arithmetic, and import recursion deleted from `closure.rs`; the
  preview lists from `blocks`/`files`/`directives`, with host
  fallback read from the compiled decision. The CLI compiles once
  and lists from that graph (no separate validation pass);
  `target` fails closed on a `defining` key the closure lacks;
  the walker borrows unit slices, never clones. Remaining: none.
  `expand_walk*` deleted (Slice 46), `unit_imports` consumes compiled
  directives (Slice 47), harvest and func-edge collection consume the
  conservative recording (Slice 48); validation threads `blocks`,
  `directives`, and `conservative` through every consumer (Slices
  52–61), so no raw-step re-lowering or re-resolution pass remains on
  the closure path. Slice 1 landed: the expand_walk and expand_walk_top twins collapsed into one mode-parameterized walker (ExpandMode Full and TopOnly, expand_walk_top deleted); the file-vs-host-vs-bare classification lives once and conditional bodies join only on the Full path. Pin: expansion_full_walks_conditional_bodies_harvest_stays_top_level (production path via expand_import_closure, verified to fail with modes conflated). Slice 1 committed as ca8522dc. Slice 2 landed: unit_imports scope-marker arithmetic and duplicated file-vs-host-vs-bare classification deleted; it now folds markers once with lower_blocks and classifies once through ImportDirective lower via lower_imports (dead guards prune identically, only unit-top sites seed targets, opaque markers skipped, bare harvests skip alias targets, missing files fall back to host). Pin: block_nested_import_does_not_seed_unit_table (production paths via compile_closure directive flags plus validate_script_closure targets, verified to fail with the unit-top filter removed). Slice 2 committed as 3433ec77. Slice 3 committed as 47e2afe5: merge_harvests_in manual ImportFuncs match plus child_bodies recursion deleted; it folds markers once with lower_blocks and classifies once through ImportDirective lower via the new conservative walk (lower_imports_conservative shares collect_imports with a prune_dead flag, so dead-guard and nested-body harvests still validate like expansion while unit_imports keeps the pruned walk); file and host type sites consume the classification without re-arbitrating (AMEND of the as-landed slice): merge_file_harvest resolves strictly as a file, merge_host_harvest checks strictly as a host, and ImporterCtx bundles the caller-passed unit dir so no expect and no resolve-per-import probe waste remains. Pin: nested_dead_guarded_broken_host_harvest_still_fails_validation (production path via validate_closure_for_run, verified to fail with the conservative walk pruned). Slice 4 committed as 91caedd0: collect_func_harvest_edges manual ImportFuncs match plus child_bodies recursion deleted; it folds markers once with lower_blocks and classifies once through ImportDirective lower via lower_imports_conservative (dead-guard and nested-body func harvests validate like expansion); only unaliased FileHarvest sites with non-empty funcs resolve strictly as files through the caller-passed ImporterCtx (AMEND: FileHarvest carries both file and host func harvests since there is no HostFuncs variant, so host paths stay filtered via module_table.modules.contains_key). Pins: nested_dead_guarded_broken_func_harvest_still_fails_validation (production path via validate_closure_for_run, verified to fail with the walk pruned) plus host_func_harvest_skips_bare_edges (nested host func harvest in a harvested file passes validation, verified to fail with dsl.import.not_in_closure when the host filter is removed). Slice 5 committed as 0b4fcb9a plus constructors as ee17f898: ImporterCtx is the single entry-vs-file rule owner across all four harvest/table consumers: unit_imports drops its entry_parent.is_some() inference for an explicit caller-passed ctx (4 call sites: entry/file tables plus both earliest-call truncations in patch_body_scopes_earliest_calls), and the to_harvest collect_unit scan bundles the same ctx instead of restating dir/is_entry/entry_parent. Probes unchanged (resolve_static for tables/edges, fs existence for harvest requests and graph directives). No behavior change by construction (top only takes effect through entry_parent, which the inference already tracked); verification is the full workspace suite plus the slice 2/3/4 pins that exercise these paths. Slice 6 landed: unit_ordered_harvests scope_enter/scope_exit depth arithmetic deleted; it folds markers once with lower_blocks and classifies once through ImportDirective lower via lower_imports (dead guards prune identically, only unit-top FileHarvest/HostTypes bare sites seed the order; the closed |_| false probe only selects the File vs Host variant, so names and positions are probe-independent and no filesystem context is needed); unit_harvest_scopes/entry_harvest_scopes thread the module table through. Pin: func_body_block_local_bare_harvest_stays_invisible (direct validate_script_closure path, isolating the legacy harvest-scope gate from the bound binder dominance gate which would fail the same script on its own; verified to pass validation with the unit-top filter removed; extended with a dead-guarded bare block proving pruned leaves keep flat positions). AMEND: pruned dead-guarded LoweredStep::Block nodes now advance the leaf index past their bodies via lowered_leaf_count, so later step_idx values stay aligned with flat steps indices; synthetic pin pruned_dead_block_advances_leaf_index (guarded block is unreachable via lower_blocks, which never emits block guards, so the branch is covered synthetically; verified to stamp 0 instead of 2 with the advance removed) plus directives_step_idx_skips_dead_block_leaves (compile_closure records the flat index). Slice 7 landed (committed as f53b96db): collect_top_direct dead-guarded LoweredStep::Block nodes now advance the leaf index past their bodies via the shared lowered_leaf_count owner (promoted to pub(crate) in closure.rs, reused from type_binder.rs, never restated), so later call indices stay aligned with the step_idx values collect_imports records for the same units (compared directly in visible_imports_for_func); synthetic pin pruned_dead_block_advances_call_index (guarded block is unreachable via lower_blocks, which never emits block guards, so the branch is covered synthetically; verified to stamp 0 instead of 2 with the advance removed). Slice 8 committed as f26ea631: unit_earliest_calls manual steps.enumerate plus classify_guard top-direct scan deleted; it folds markers once with lower_blocks and reuses step_call_names per live leaf through the new collect_unit_top_calls helper (FuncDef leaves excluded, dead leaves skipped, flat positions preserved via the shared lowered_leaf_count owner on pruned dead blocks, exactly like the import and call lowerers); the FuncSite callee fixpoint over info.body is untouched (raw body slices carry no markers). Pins: pre_call_harvest_after_dead_block_stays_visible (production path via validate_script_closure: dead block, pre-call harvest at 2, call at 4; passes either way on parser input since folded blocks never carry guards, guarding the reachable dead-leaf advance) plus pruned_dead_block_advances_top_call_index (synthetic guarded block in static_check tests, mirroring the binder pin; verified to stamp 0 instead of 2 with the advance removed). Slice 9 committed as ddd1b36d: bare-harvest classification collapsed into one ImportDirective projection (bare_type_harvest plus BareHarvestSite File/Host enum with a variant-independent types reader, beside lower in closure.rs); unit_ordered_harvests and the validate_script_closure collect_unit request scan consume it instead of restating the two-arm is_bare match (File arm still resolves its defining key with host fallback, Host arm names its owner). Pin: bare_type_harvest_projection_reads_both_variants (direct unit test via lower_imports: file probe selects FileHarvest, host module plus closed probe selects HostTypes, aliased harvests and full imports project to None; verified to fail with the FileHarvest bare guard dropped). Slice 10 committed as 56cedc10 (with review AMENDs: TOP carries nested NESTED proving FuncDef-body recursion, synthetic dead Block proves the prune branch): collect_body_scopes manual steps loop plus classify_guard and child_bodies recursion deleted; it folds scope markers once with lower_blocks and walks the lowered tree through the new collect_body_scopes_lowered helper (dead leaves and dead blocks contribute nothing, FUNC bodies and structured arms lower through the entry so folding never drifts, nested defs still isolate to the unit top-level). Pin: body_scopes_find_block_and_conditional_nested_defs (direct unit test in static_check: top-level plus scope-marker-block-nested plus IF-arm FUNCs keep overlays, dead-guarded FUNC stays absent; verified to fail with block recursion, the dead filter, or the child-bodies walk dropped; AMENDs verified to fail with the FuncDef-body recursion or the dead-block prune dropped). Slice 11 committed as a301bdf3: Checker::collect_step manual If/Switch/For/While/AsyncBlock arms deleted; every nested body routes through the shared child_bodies owner (conditional arms, loops, WithIo, Bind captures, Timeout/Fail/Isolated/Remote blocks, inline Expr blocks), with FuncDef bodies staying in define_collected which already walks them. Pins: collect_step_finds_timeout_nested_func (direct unit test via Checker::collect_owned: top-level plus IF-arm plus Timeout-body FUNCs collect; verified to fail with the manual arms restored, missing the timeout def) plus timeout_nested_func_body_validates_end_to_end (review AMEND: TIMEOUT-nested broken FUNC body fails validate_closure_for_run end to end). Slice 12 committed as 39d72a16 (with review AMENDs: FileHarvest moves payloads instead of cloning, explicit FileFull-or-None fallback keeps the match exhaustive): expand_walk_mode ImportFuncs manual is_bare_module_parts plus is_host_type_harvest_site checks deleted; it classifies once through ImportDirective::lower (bare HostModule and host HostTypes record no file with the same missing-type fail-closed, only FileHarvest loads and recurses TopOnly). No behavior change by construction; verification is the full lib suite plus the existing expansion_full_walks_conditional_bodies_harvest_stays_top_level pin (bare records no file, entry Full walks conditional bodies, harvest TopOnly skips them). Slice 13 committed as e19317a5 (AMEND of the as-landed slice): DryRunWalker bare-module skip routes through the new borrowed ImportDirective::host_module classifier via the is_dry_run_skipped helper (zero-clone, probe-free; lower delegates its HostModule arm to host_module so the two cannot drift); both walk_top_imports and walk_node drop their bare_module_marker restatements and the listing test asserts host_module returns Some("STD"). Pin: dry_run_listing_inlines_full_and_nests_harvest (compiled-graph path via dry_run_listing; verified to fail with the skip disabled, leaking ("entry", 1)). Slice 14 committed as dac92e14: ImportDirective::host_module delegates to the parser-owned StepKind::bare_module_marker instead of restating its StepKind match arms (the emptiness rule stays once in is_bare_module_parts); lower keeps routing its HostModule arm through host_module, and is_dry_run_skipped is unchanged. Audit of the remaining bare_module_marker callers: the three parser-internal filters (commands::visible_step_number, parser shape-test helpers, parser test strip_self_import_markers) cannot migrate to host_module without inverting the parser-depends-on-core layering, and the two import.rs call sites hold components rather than StepKind so is_bare_module_parts is already their correct owner. Full deletion is therefore rejected: the chain is is_bare_module_parts (rule) to bare_module_marker (StepKind match, parser) to host_module (borrowed core view) to lower (owned directive), each stated once. Slice 15 committed as dea6ea32 (AMEND of the as-landed slice): file-vs-host variant match collapses into the borrowed ImportDirective::as_file projection (DirectiveFile{path, kind} struct with explicit FileImportKind::Full|Harvest, never a bool or tuple; FileFull yields Full, FileHarvest yields Harvest, hosts None, zero-clone); the compile_closure defining loop passes file.path borrowed instead of restating FileFull|FileHarvest or allocating, and DryRunWalker::target reads the compiled decision through as_file (kind shape selects the expected FileImportKind so ImportFile never matches a harvest site and vice versa; DryRunTarget.full derives from matches!(file.kind, Full)). Pins: dry_run_target_reads_compiled_file_classification (host yields None, harvest resolves nested-only, full resolves inlining, missing path yields None) plus dry_run_listing_inlines_full_and_nests_harvest (verified to fail with the FileHarvest arm disabled, dropping inner/deep nested imports). Slice 16 committed as ab7cdc81: path projection collapses into the borrowed ImportDirective::import_path owner (host name for HostModule/HostTypes, file path for FileFull/FileHarvest, zero-clone); the three type_binder bind-frame source sites plus the closure probe_import_paths map read through it instead of restating the four-arm match. Pin: import_directive_shapes_lower_once extended with direct import_path asserts for all four variants (verified to fail with the FileHarvest arm returning WRONG, left WRONG vs right lib.oxfile). Slice 17 committed as 4de67b69: any-types harvest match collapses into the borrowed ImportDirective::type_harvest projection (TypeHarvestSite::File|Host with alias plus types, never a tuple; FileHarvest/HostTypes with non-empty types yield Some, else None); bare_type_harvest delegates through type_harvest plus alias-free filtering so the file-vs-host match lives once, and merge_harvests_in routes through type_harvest instead of restating the two-arm non-empty-types match. Pin: bare_type_harvest_projection_reads_both_variants extended with direct type_harvest asserts (aliased File harvests project File types but never bare, aliased Host harvests project Host types but never bare, func-only harvests project neither, full imports project neither; verified to fail with the FileHarvest guard restricted to alias-free). Slice 18 committed as 892a05d4: bare-func harvest match collapses into the borrowed ImportDirective::bare_func_harvest projection (BareFuncHarvest{path, funcs} struct with pub fields, never a tuple; FileHarvest with alias-free non-empty funcs yields Some via the new parser-owned is_bare_func_harvest_parts rule, every other directive yields None through explicit exhaustive arms); collect_func_harvest_edges and the retained-closure func recording route through it instead of restating the alias-None plus non-empty-funcs match (host filter and defining-key resolution stay at the call sites; the retained FileHarvest arm reads types through bare_type_harvest alongside funcs through bare_func_harvest, so neither predicate is restated). Pin: bare_func_harvest_projection_reads_file_sites (direct unit test via lower_imports: bare file harvests project path plus funcs, aliased harvests and empty-func markers and full imports and file type-only harvests project None, plus a HostTypes site (closed probe plus known host, asserted via matches!) that never projects funcs; verified to fail with the projection guard disabled). Slice 19 committed as a067ada9: retained-closure host-type recording routes through the borrowed ImportDirective::bare_type_harvest projection (HostTypes arm destructures nothing and reads the Host site's borrowed host plus types, so the alias-None plus non-empty-types shape lives once with the order and request scans). Pin: sited_host_type_harvest_resolves_when_executed (production path via compile_closure: bare host harvest retains its Host-origin sited edge and serves tags only through executed sites; verified to fail with the projection call disabled, missing its sited edge). Slice 20 committed as ebbd30a7: binder host-type visibility routes through the borrowed ImportDirective::bare_type_harvest projection (HostTypes arm destructures nothing and reads the Host site's borrowed host plus types, so the alias-None plus non-empty-types shape lives once with retention and the order and request scans). Pin: bare_host_harvest_opens_bare_name_only_when_executed (direct unit test via visible_host_types_through_sites: harvest site alone opens the bare name, unexecuted harvest opens nothing, executed aliased harvest opens nothing; verified to fail with the projection call disabled, and the aliased assert fails with type_harvest swapped in). Slice 21 committed as 67c72def: spelling-gate bare-harvest check routes through the borrowed ImportDirective::bare_type_harvest projection (native.rs bare_harvest_executed_through_sites reads the site's variant-independent types() instead of restating the two-arm alias-None plus types-contains match, so the gate cannot disagree with retention, binder visibility, or the order and request scans). Pin: bare_harvest_gate_opens_bare_name_only_when_executed (direct unit test in native.rs: executed bare file harvest opens its name, unexecuted host harvest opens nothing, executed aliased harvest opens nothing, nothing executed opens nothing; verified to fail with the projection disabled, and the aliased assert fails with type_harvest swapped in). Slice 22 committed as a65b679c: spelling-gate qualified-harvest check routes through the borrowed ImportDirective::type_harvest projection (native.rs alias_executed_through_sites collapses the FileHarvest plus HostTypes arms into one projection read via the new variant-independent TypeHarvestSite::alias plus types readers beside the enum, so the alias plus listed-types rule lives once with the merge scans; full and module imports keep their own arms, bare harvests expose no qualifier). Pin: qualified_harvest_gate_opens_qualified_name_only_when_executed (direct unit test in native.rs: executed aliased file and host harvests open their qualified names, unexecuted and unlisted and bare harvests open nothing; verified to fail with the projection disabled, and the host assert fails with the HostTypes arm dropped). Slice 23 committed as 163127d0: record-path collision collection routes through the borrowed ImportDirective::bare_type_harvest projection (import.rs check_site_harvest_collision HostTypes arm destructures nothing and reads the Host site's borrowed host plus types, so the alias-None plus non-empty-types shape lives once with retention, binder visibility, the spelling gates, and the order and request scans; aliased harvests contribute no bindings by early return, like the old paths). Pin: distinct_bare_host_harvests_collide_on_record (production path via record_executed_import_site on a manually retained closure with Host-origin edges: first bare host harvest records, second same-name distinct-shape harvest fails with collides; verified to fail with the projection disabled, and the aliased-record assert fails with type_harvest swapped in). Slice 24 committed as e2d2deec (AMEND: single type_harvest projection, zero-clone defining): record-path collision collection routes the adjacent FileHarvest arm through one type_harvest projection plus a single alias match (import.rs check_site_harvest_collision FileHarvest destructures nothing and projects once, branching on the projected alias; bare names bind bare keys with file-or-host-fallback mirroring retention origins, qualified names bind qualified keys with an unresolvable-defining early return; defining borrows via as_deref with no owned clone, so the alias plus non-empty-types shape lives once with the merge scans). Pin: distinct_bare_file_harvests_collide_on_record (production path via record_executed_import_site on a manually retained closure with File-origin edges: bare lib/a records, aliased lib/b records clean, bare lib/b distinct-shape fails with collides, qualified lib/c same-alias distinct-shape fails with collides; verified to fail with the projection disabled (bare and qualified asserts), and binding the aliased site as a bare key fails at the aliased-record assert). Slice 25 committed as 9fb76f34: single-name qualified reads route through the shared type_harvest projection (state.rs qualified_harvest_entry_for_name FileHarvest arm destructures nothing and projects once via TypeHarvestSite::File, continuing on empty-types plus alias-None, so the alias plus listed-types rule lives once with the spelling gates and the merge scans; FileFull arm unchanged). Pin: qualified_harvest_entry_serves_executed_aliased_site (production path via harvest_entry_for_unit on a manually retained closure with an executed aliased harvest: unexecuted serves nothing, executed serves A::T with the defining raw, unlisted and bare names stay absent; verified to fail with the projection disabled). Slice 26 committed as 26ad1e08: names-only qualified reads route through the shared type_harvest projection (state.rs harvest_names_for_executed FileHarvest arm destructures nothing and projects once via TypeHarvestSite::File with alias-Some, skipping empty-types plus alias-None plus unresolvable sites, so the alias plus listed-types rule lives once with the single-name read and the spelling gates; FileFull arm unchanged). Pin: harvest_visible_names_serve_executed_qualified_harvests (production path via harvest_visible_for_unit on a manually retained closure: unexecuted publishes nothing, executed aliased publishes A::T, unresolvable aliased and bare harvests publish nothing leaving exactly A::T visible; verified to fail with the projection disabled). Slice 27 committed as 7049348a: full bindings qualified reads route through the shared type_harvest projection (state.rs harvest_bindings_for_executed FileHarvest arm destructures nothing and projects once via TypeHarvestSite::File with alias-Some, skipping empty-types plus alias-None plus unresolvable sites, so the alias plus listed-types rule lives once with the single-name and names-only reads; FileFull arm unchanged with alias.as_str). Pin: harvest_bindings_serve_executed_qualified_harvest (production path via visible_harvest_entries_for_unit on a manually retained closure: unexecuted binds nothing, executed aliased binds A::T with the defining raw file-owned, unresolvable and bare harvests bind nothing; verified to fail with the projection disabled). Slice 28 committed as c3fdb746: bind-walk import recording consumes compiled `SitedDirective`s instead of re-lowering steps (type_binder.rs record_walk_import takes the next non-unit-top site from BindState.dir_cursor in walk order, skipping unit-top sites that live in the unit targets; a shape-plus-path tripwire fails closed with the scope-diverged diagnostic on any walk/compile skew (same-path ImportFile/ImportFuncs shape swaps rejected alongside path skew), plus an end-of-walk cursor-exhaustion check so unconsumed trailing non-unit-top sites fail instead of binding nothing silently, and classification/span/guards ride the compiled site; BindState carries the monotonic cursor, BindImportCtx sheds its now-unread table plus file_exists probe map, and compile_closure drops probe_import_paths with them. The three binder unit tests with block imports now compile their directives through lower_imports plus with_sites like production. Pins: existing block_import_serves_repeated_binds_through_merged_views, block_import_does_not_leak_to_sibling_after_pop, block_bare_harvest_shadows_outer_and_restores_after_pop, closure_binds_disjoint_sibling_harvests_per_scope (all verified to fail with consumption disabled via no-op), plus new walk_diverges_on_skewed_compiled_directives (skewed path fails with the divergence key; verified to fail with the tripwire disabled), walk_diverges_on_same_path_shape_skew (same-path FileHarvest-for-ImportFile skew fails; verified to fail with the shape check disabled), and walk_diverges_on_unconsumed_trailing_directive (trailing orphan site fails at the exhaustion check; verified to fail with the check disabled). Zero-clone: the frame source reuses the step path instead of cloning the compiled import path. Slice 29 plus Slice 30 committed as 3cfbdd03 (squashed): `frame_entry_for_directive` consumes the compiled `SitedDirective` (directive plus `defining` plus guard) instead of re-resolving the path, so file-vs-host and the defining file key ride the single `compile_closure` decision on every path (unit-top harvest view, func-dominance seed, walk-time recording), and the retention bare-harvest loop consumes the compiled `SitedDirective.defining` the same way, so retained `File` type edges and func edges ride that decision alongside the binder; `BindImportCtx` sheds its now-unread `files`/`dir`/`entry_parent`/`is_entry` resolution inputs (dead-code lint enforced) plus the `table`/`file_exists` probe map already gone, and both loops drop their own `entry_parent` plus per-unit `dir`/`is_entry` derivations with it, leaving exactly one `resolve_static_top_level` call site in `closure.rs` (the defining loop). Pins: new `frame_entry_serves_compiled_defining_without_re_resolution` (a `FileFull` site plus an aliased `FileHarvest` site, each with `defining: Some`, bind their targets with no filesystem at all while `defining: None` binds nothing; verified to fail with the defining read disabled) plus new `retained_bare_file_harvest_records_compiled_defining` (a bare `FUNC F, TYPE T` harvest retains a `File` type origin plus func defining equal to the retained site's own defining, no hardcoded keys; verified to fail with the defining read neutered; the loop reads `sited.defining.as_deref()` and clones only at the owned edge-construction sites, never on empty or host-fallback paths). Slice 31 committed as d156d221 (squashed with Slice 32): `StepKind` import-shape extraction lives once in the parser (`StepKind::import_parts` beside `bare_module_marker` in `commands.rs`: `ImportFile` projects path plus `StepImportKind::Full`, every `ImportFuncs` shape projects path plus `Harvest`, all other variants `None`; `import_path` is a thin projection over it, so the variant rule lives once; probe-free, zero-clone). Three core restatements route through it in one check each: `collect_imports` probe derivation (single `let-else` path binding, uniform `probe_file` plus `modules_contains` reads; `ImportFile` ignores the host probe by construction in `lower`, so classification cannot change), `record_walk_import` tripwire source, and `DryRunWalker::target` path read. Pin: `import_directive_shapes_lower_once` extended with direct `StepKind::import_path` plus `import_parts` asserts (`ImportFile` projects path plus `Full`, aliased harvest plus bare marker project path plus `Harvest`, `Break` projects neither; verified to fail with the `ImportFile` arm dropped). Slice 32 committed as d156d221 (squashed with Slice 31): the `StepImportKind`/`FileImportKind` isomorphism collapsed. `FileImportKind` deleted; `DirectiveFile.kind` is the parser-owned `StepImportKind` directly, so `as_file` plus `DryRunWalker::target` never translate between twin enums (target compares `parts.kind` against `file.kind` with no mapping, and `DryRunTarget.full` reads an exhaustive `StepImportKind` match). `record_walk_import` consumes one `step.kind.import_parts()` call: path plus an exhaustive `StepImportKind`-vs-directive shape match, so no `StepKind` discriminant arm remains on the bind walk. Pin: existing divergence plus block-import pins cover the tripwire end to end (`block_nested_import_does_not_seed_unit_table`, `block_scoped_import_resolves_inside_block`, and others fail with the `Full`-to-`FileFull` arm pointed at `FileHarvest`). AMEND: both kind consumers are wildcard-free `match`es, so exhaustiveness is compiler-enforced, not `matches!` folklore (`DryRunWalker::target` derives `full` from an exhaustive `StepImportKind` match; `record_walk_import` matches all eight `(StepImportKind, ImportDirective)` combinations with zero wildcards; verified with a throwaway third variant failing at exactly those two sites). The test-body comment states plainly that compile-time exhaustiveness lives at those consumers, not in the test. Slice 33 committed as 0e9ab57a: the dry-run listing consumes the same owner end to end. `walk_top_imports` gates leaves through `step.kind.import_parts()` instead of restating the `ImportFile`/`ImportFuncs` discriminant, the derived parts ride into `target` (signature now takes `StepImportParts`, never re-deriving), and `walk_node` gates the same way through a let-chain; the `dry_run_target_reads_compiled_file_classification` call sites pass `import_parts()` directly. Static proof: production code in `closure.rs` now names the import variants only inside `ImportDirective::lower` plus tests (grep). Pin: gate presence observed by `dry_run_listing_inlines_full_and_nests_harvest` (emitting every leaf fails it); implementation pinned by the `import_parts` projection asserts plus the full suite. Slice 34 committed as a5f6b309: static-check walk-step bare-marker restatement deleted. The `ImportFuncs` arm drops its `func_names.is_empty() && type_names.is_empty()` restatement (and the now-unused `func_names` binding via `..`) and gates through `ImportDirective::host_module(&step.kind).is_some()` plus the host-table probe, so the marker shape lives once in parser `is_bare_module_parts` via `bare_module_marker`/`host_module` alongside `lower` and the dry-run skip. Pin: `dry_run_listing_inlines_full_and_nests_harvest` extended with `host_module` `None` asserts for aliased, func-carrying, type-carrying, file-import, and non-import shapes (verified to fail with `host_module` forced to `Some`); no behavior change by construction (alias-`None` already enforced by the `else if` chain), full lib suite green. Slice 35 committed as d00d6e81: flow-dispatch import restatement deleted. The ImportFile/ImportFuncs arms of dispatch_flow_step (steps.rs) no longer destructure and call import::import_file/import_funcs directly; they match on the shape only and delegate to the existing handlers::dispatch_import_file / dispatch_import_funcs owners (the same entry points the pipeline dispatch table uses; both deleted in Slice 41 when dispatch_import became the single owner), so the import-execution call lives once per shape. Pin: file_import_harvest_and_full_of_same_file_share_no_stack exercises both arms end to end through run_steps_with_manager (verified to fail with the ImportFuncs arm misrouted); full suite green. Slice 36 committed as 12c6b529: single import-dispatch owner. handlers gains dispatch_import (routes ImportFile to dispatch_import_file, ImportFuncs to dispatch_import_funcs, no-op otherwise; the per-shape callees are deleted in Slice 41); dispatch_flow_step (steps.rs) collapses its two import arms into one shape-only match on dispatch_import, and the import_funcs nested pre-pass loop (import.rs) replaces its restated file-vs-harvest match plus direct import_file/import_funcs calls with the same owner, so the which-fn-for-which-shape rule lives once across flow execution and the pre-pass (pipeline table keeps its per-variant entries; no mod.rs re-export: no caller outside handlers/steps/import). Pins: file_import_harvest_and_full_of_same_file_share_no_stack (flow path, both shapes), file_import_from_nested_import_resolves_against_harvested_dir (pre-pass file arm; swap mutant panics via unreachable), and new harvest_through_nested_harvest_resolves_dependency (pre-pass funcs arm: mid.oxdock top-level harvest must run for M to resolve T; funcs-arm misroute fails it). Note: file_import_from_cycle_fails_instead_of_recursing does not pin the pre-pass funcs arm (cycle trips statically before dispatch); depth-gate arithmetic stays duplicated in the two pre-pass loops for a later slice. AMEND (review): dispatch_import routes through parser-owned StepKind::import_parts with an exhaustive wildcard-free StepImportKind match (Full to dispatch_import_file, Harvest to dispatch_import_funcs, None to no-op), so a future import shape fails compilation here instead of silently no-op-ing in the pre-pass; same three pins re-verified. Slice 37 committed as 7e3c6c71: pre-pass depth arithmetic unified. New walk_live_top_level owner in import.rs holds the scope_enter/scope_exit depth counter plus the pre_pass_live gate and invokes visit once per live depth-0 step; the import_funcs nested-import loop (now a dispatch_import call) and resolve_own_type_harvests_inner (now a record_own_harvest_import call) both consume it, so the walk mechanics live once. No behavior change by construction (gates moved verbatim; nested_cause accumulation collapses to pass_outcome plus the existing restore). Pins: file_import_from_nested_import_resolves_against_harvested_dir, file_import_from_runs_nested_imports, harvest_through_nested_harvest_resolves_dependency (all loop-1 production paths via run_steps; helper visit-neutered mutant fails exactly these three, restored to green). Finding: the depth/liveness gates are statically shadowed. Validation fails nested file imports in harvested files first (not_in_closure for out-of-closure targets, stateful_harvest probe at static_check.rs:4544 for stateful ones, conservative walks descent into guard-block flat steps), and valid nested imports execute harmlessly, so no e2e pin can isolate the depth gate; neutering loop 2 alone breaks zero tests (init re-records own harvests on the full-import path). Loop-2 coverage stays a known gap, not a helper defect. AMEND (review): walk_live_top_level is pub(crate) with the new walk_live_top_level_skips_nested_and_dead_steps unit test as caller (production-parser steps: bool:true block body skipped via depth, bool:false step skipped via liveness, live top-level steps visited in order; each gate dropped independently fails the test); pre_pass_live doc reflowed to column width. The e2e-shadowing note stands: the unit test isolates the gates the e2e boundary cannot. Slice 38 committed as 2f200fab: expansion import-shape routing unified. expand_walk_mode gates through parser-owned StepKind::import_parts (probes ride parts.kind plus parts.path: Full needs none since lower maps ImportFile to FileFull unconditionally, Harvest probes file existence plus the module table) and dispatches every import shape through the single classification owner ImportDirective::lower with zero StepKind destructures and zero unreachable branches (FileFull is the single full-load handler moving owned path/alias into record_site; HostModule/HostTypes continue; FileHarvest keeps the TopOnly walk). AMEND (review): dropped the as-landed let-else unreachable payload reads (a future import shape would have compiled yet panicked at runtime); probes plus lower now consume parts directly. Pins: file_import_from_nested_import_resolves_against_harvested_dir plus file_import_from_runs_nested_imports (FileFull arm neutered fails these two plus the conditional-bodies guard, harvest pin passes) and harvest_through_nested_harvest_resolves_dependency plus expansion_full_walks_conditional_bodies_harvest_stays_top_level (FileHarvest arm neutered fails all four, every fixture carries a harvest edge); restored to green. Slice 39 committed as cc7849cd: pre-pass record-path import-shape routing unified. AMEND (review): parser owns a zero-clone borrowed StepImport payload view (Full carries path plus alias, Harvest carries path plus alias plus name lists) with StepKind::as_import as the single ImportFile/ImportFuncs destructuring owner and import_parts delegating through StepImport::parts; the resolve_own_type_harvests_inner visitor matches step.kind.as_import() exhaustively with zero StepKind destructures and zero unreachable branches (Full records nothing, Harvest persists via record_own_harvest_import straight from the payload). Pins: import_directive_shapes_lower_once extended with as_import asserts (ImportFile, aliased harvest, bare marker, Break); each as_import arm dropped independently fails it, restored. Throwaway StepImport::Bogus variant fails compilation at the new match (import.rs:628), reverted. No semantic failure isolates the Harvest recording itself (loop-2 neutering breaks zero tests). Slice 40 committed as f47847c8: static-check walk import arms unified. walk_step handles imports before the StepKind match through parser-owned StepKind::as_import with an exhaustive wildcard-free StepImport match (Full scopes via record_walk_import with no allowed list; Harvest scopes an aliased harvest, self-records a bare module marker via host_module plus the module table, and accumulates bare TYPE harvests), so both direct ImportFile/ImportFuncs destructures are gone and check_step_args runs once for both shapes. Pins: block_scoped_import_resolves_inside_block fails with the Full record neutered; Harvest neuter fails harvest scoping end to end (aliased_harvest_subset_introspection_gates_unharvested, file_import_from_aliased_harvest, sited type-harvest pins and others), restored. Throwaway StepImport::Bogus fails compilation at the new match (static_check.rs:5296) alongside the pre-pass site (import.rs:628), reverted. capture_yield keeps its single ImportFile probe (capture semantics, later slice). Slice 41 committed as 7fc6ae31 (squashed with Slice 42): import dispatch collapsed onto the payload. dispatch_import matches step.as_import() exhaustively and calls import_file/import_funcs straight from the borrowed payload, so the probe-then-redestructure (import_parts kind match plus two let-else unreachable payload reads) is gone with zero StepKind destructures and zero unreachable branches; dispatch_import_file/funcs deleted, the pipeline table maps both ImportFile and ImportFuncs to dispatch_import, and mod.rs exports dispatch_import instead. Pins: Full neuter fails file_import_from_nested_import_resolves_against_harvested_dir plus file_import_from_runs_nested_imports (harvest guard pin passes); Harvest neuter fails file_import_from_aliased_harvest plus harvest_through_nested_harvest_resolves_dependency, restored. Throwaway StepImport::Bogus fails compilation at the new match (handlers.rs:4838) alongside import.rs:628 and static_check.rs:5296, reverted. Misrouting can no longer panic: the payload flows directly instead of re-matching. Slice 42 committed as 7fc6ae31 (squashed with Slice 41): capture peels unified onto the payload. Runtime peel_capture_command and static capture_yield both replace their ImportFile-vs-rest split with an exhaustive as_import match (Full captures/defers, Harvest|None sinks/checks TEXT), deleting the last two core ImportFile destructures outside lower. Caught live: the static side initially kept its old ImportFile arm above the new code, shadowing it (the neuter passed vacuously); deleting the shadow made the neuter fail. Pins: runtime Full-to-Sink neuter fails file_import_let_capture_binds_top_level_return plus file_import_no_exports_body_still_runs (deferral test still runtime); static Full-to-TEXT neuter fails new file_import_let_capture_defers_non_string_decl_to_runtime (INT decl surfaces a static mismatch instead of the runtime COERCE key; STRING test unaffected), restored. Throwaway StepImport::Bogus fails at both new matches (handlers.rs:2504, static_check.rs:6149) alongside dispatch/pre-pass/walk, reverted. AMEND (review): the alias-type barrier (Full alias &str vs Harvest alias Option<&str>) only blocks Harvest-to-Import misroute in the runtime peel, where PeeledCapture::Import consumes alias; capture_yield ignores payload fields, so its Harvest arm is pinned behaviorally instead by new file_import_harvest_capture_checks_text_statically (hand-built Bind Capture over ImportFuncs, since the parser holds harvests at statement level via parse_single_file_import; INT decl fails with KEY_DSL_CHECK_CAPTURE_MISMATCH, and merging Harvest into the defer arm drifts to runtime KEY_DSL_COERCE_TYPE_MISMATCH, verified). Slice 43 committed as b303a411: flow-dispatch import arm collapsed onto the payload. dispatch_flow_step gates imports once via cmd.as_import().is_some() before the compound match and delegates to the single dispatch_import owner, deleting the last ImportFile|ImportFuncs arm in the flow table; lib.rs pipeline collapses its two per-variant entries into one OR arm to the same owner. Pins: flow-arm neuter (is_some gate returns Done without dispatch) fails file_import_harvest_and_full_of_same_file_share_no_stack, restored. Throwaway StepImport::Bogus still fails at the five exhaustive payload matches (handlers.rs:2504 peel, handlers.rs:4849 dispatch, import.rs:628 pre-pass, static_check.rs:5296 walk, static_check.rs:6149 yield), reverted; the flow gate rides dispatch exhaustiveness via is_some by construction. Remaining StepKind import mentions in steps.rs are the three compound-routing lists, next slice. AMEND (review): payload-accepting handlers::run_import split from the &StepKind adapter dispatch_import, so dispatch_flow_step passes the gated StepImport straight through and as_import evaluates once per import (probe-free zero-clone either way); same harvest-plus-full pin re-verified. Slice 44 committed as f8141c98: three compound-routing StepKind import lists unified onto one router. Pins: routing_tests::both_import_shapes_route_to_flow plus harvest-plus-full file_import_harvest_and_full_of_same_file_share_no_stack and file_import_let_capture* re-verified through production dispatch. AMEND (review): wildcard-free exhaustiveness restored via macro_rules! compound_step_pat (single structural pattern owner, ImportFile|ImportFuncs pair included, mirroring the pipeline OR arm); step_routes_to_flow consumes the macro via if-let with early return (no matches!, no new allow, clippy clean); execute_single_step_with_generation drops its pre-match gate and trailing other guard for a direct compound_step_pat!() => return dispatch_flow_step arm, leaving the leaf match wildcard-free with zero unreachable!() (dispatch_flow_step keeps its own compound wildcard); execute_steps_inner keeps branching on step_routes_to_flow. Pins: routing_tests extended with the Bind Capture-vs-Expr split (Capture routes Flow, Expr stays leaf); E0004 probe verified (Break dropped from the macro fails compilation at the single-step match, steps.rs:906), reverted; BindRhs::Bogus probe fails the build in parser-owned exhaustive matches first, reverted. Struct bundling (user): execute_single_step_with_generation takes SingleStepArgs (named struct, removes too_many_arguments allow); with_io, capture setup, and the inner loop construct it from named fields. Same harvest-plus-full and routing pins re-verified. Slice 45 committed as 80260fbe: execute_steps_inner collapses its router branch into one unconditional single-step call, deleting the duplicated StepCtx literal; the trailing macro arm runs the Flow path with an identical context and compounds never match the Env needle sync, so behavior is unchanged by construction. step_routes_to_flow is now test-only pinning the macro for routing_tests; production needs no router. Same routing plus harvest-plus-full pins re-verified. Slice 46 committed as f2b9beaf: `ClosureBuilder` owns closure construction in one build: flat load walk (same traversal, probes, Full/TopOnly recursion, and record_site diamonds as the deleted `expand_walk_mode`), then per-unit `lower_blocks` folding plus `collect_sites` lowering, then the host-harvest sweep, then defining resolution. `expand_walk_mode`/`expand_walk`/`expand_walk_kind`/`ExpandMode` deleted; `expand_import_closure` is a test-only seam over the builder; `record_site`/`expand_load`/`ExpandedImport` are pub(crate). Liveness guard up front: `collect_imports` records every site with `live` on `CollectedSite` (dead blocks entered, leaves flagged) instead of pruning, `lower_imports` filters live (output identical), `lower_imports_conservative` keeps all; `SitedDirective` stays live-only by construction with no `live` field, so `ImportSiteId` numbering stays dense and `graph.directives` is byte-identical to the old pruned walk: `DryRunWalker`, binder, and retention readers untouched; `unit_imports`/`merge_harvests_in`/`collect_func_harvest_edges` keep their own walks for Slices 47-48. Host validation runs twice through one `check_host_harvest_types` owner: inline in `load_unit` for top-down fail-fast precedence plus the post-lowering `check_host_harvests` sweep over dead and nested sites. `lower_all` borrows disjoint fields with no `dir` or `Arc` clones; `finish(mut self)` is infallible and moves live entries out via `remove` plus `into_iter` with no directive or guard clones. Pins: `collected_sites_mark_dead_guarded_harvest_not_live` (record-all with flags across flat leaves, dead blocks with flat index alignment, dead `FUNC` bodies, and dead `IF` branches; live filter reproduces the prune, conservative keeps all; fails with block threading neutered, restored), `host_harvest_sweep_fails_closed_on_missing_type` (direct sweep pin with `KEY_DSL_IMPORT_UNKNOWN_TYPE`), and `builder_host_harvest_check_precedes_missing_file` (broken `HostTypes` before a missing file reports the unknown-type key, not the file key; fails with the inline arm neutered, restored). Known gap (Slice-37 precedent): the sweep wiring is e2e-shadowed, validation's `merge_host_harvest` fires the same key on every sweep site, so neutering the build-time call keeps all suites green; the direct pins plus construction cover it until Slices 47-48 delete the validation twin. Same five expansion pins plus full suite re-verified. Slice 47 committed as 6faec9f3: `unit_imports` migrates onto live unit-top `ClosureGraph.directives`. New `unit_imports_from_directives` consumes compiled `SitedDirective`s with their `defining` keys, never re-lowering blocks or re-resolving paths; `validate_script_closure` takes `directives` and seeds entry and file tables from `UnitId::ENTRY` and file units; truncation overlays filter by `step_idx < at` since flat leaf positions align between `collect_imports` and `unit_earliest_calls`; `patch_body_scopes_earliest_calls` drops `entry_dir`, `entry_parent`, and `ImporterCtx`; the old `unit_imports` lower-plus-resolve walk is deleted. Site-ID mapping resolved: the builder filters live before `with_sites` so numbering stays dense like the old pruned walk, and `ImportSiteSet` bitsets stay keyed by live numbering. Test callers build via `ClosureBuilder::build` to pass files plus directives. Pins: new `unit_imports_from_directives_reads_compiled_defining` (compiled defining serves the file, missing defining falls back to host, non-unit-top skipped, cutoff filters; fails with the unit-top filter neutered) plus existing `block_nested_import_does_not_seed_unit_table` (fails with the filter neutered). Full suite re-verified (69 ok). Slice 48 committed as 74ee5fa7: `merge_harvests_in` plus `collect_func_harvest_edges` plus the `to_harvest` bare universe migrate onto the compiled graph. `ClosureBuilder::finish` resolves every recorded site once in a single pass: live sites feed dense `SitedDirective` numbering inline (`ImportSiteId(sited.len())`, `with_sites` now `#[cfg(test)]` for tests) with reused defining keys, while every site (live and dead) feeds the new validation-only `ConservativeSite{directive, defining}` recording (no `ImportSiteId`, never feeds bitsets). `validate_script_closure` takes `conservative`: `merge_harvests_from_conservative` iterates units sorted with no steps and no `ImporterCtx` (file arms reuse `defining` fail-closed, host arms check strictly); `collect_func_harvest_edges` takes one conservative site plus the importer key (host-map skip and missing-defining fail-closed preserved); the `to_harvest` bare universe reads live `directives` with recorded defining keys and `is_unit_top` top-level flags, never re-lowering or re-probing. `ImporterCtx` deleted; per-unit `lower_blocks` plus `lower_imports_conservative` duplicate walks deleted; `lower_imports_conservative` itself deleted (its unit-test assertions fold into `collect_sites` plus `lower_imports`). Pins: new `conservative_recording_drives_harvest_validation` (ghost harvest present only in the recording fails with `KEY_DSL_IMPORT_NOT_IN_CLOSURE`, clean closure validates; fails with the merge File arm neutered) plus existing `nested_dead_guarded_broken_func_harvest_still_fails_validation` (fails with the func-edge read neutered) and `nested_dead_guarded_broken_host_harvest_still_fails_validation` (HostTypes arm e2e-shadowed by the builder sweep per the Slice-37 precedent). Full suite re-verified (69 ok). Slice 49 committed as 076b1ab4: `DryRunWalker::target` fail-closed tightening. Two silent `Ok(None)` arms become keyed errors: a walked unit with no directive entry fails with `eval_closure_missing` (graph inconsistency; compiled graphs always pair blocks with directives), and a matched file site with no defining key fails with `import_not_in_closure` (the same key validation uses in `merge_file_harvest`, so dry-run agrees with the static gate instead of listing the leaf). Host directives keep their leaf-only `None`, and unmatched paths keep `None` (both pinned by the existing classification test). `UnitId::closure_missing_name` is the single owner for the missing-unit fragment, shared by retention keying and `target`. Pins: new `dry_run_target_fails_closed_on_unknown_unit` (empty graph, `KEY_EVAL_CLOSURE_MISSING`; fails with the arm neutered to `Ok(None)`) plus new `dry_run_target_fails_closed_on_unresolvable_defining` (matched `FileFull` and `FileHarvest` sites with `defining: None`, `KEY_DSL_IMPORT_NOT_IN_CLOSURE`; fails with the arm neutered to `continue`). Full suite re-verified (69 ok). Slices 50+51 committed as e1ae3b81 (squashed): Slice 50: nested-interior lowering lives once in `lowered_children`. `collect_imports` and `DryRunWalker::walk_node` fold structured leaf interiors (`IF` arms, loops, `FUNC` bodies) through this owner instead of restating `child_bodies` plus `lower_blocks` per call site; the `FuncDef` special-case in collection deletes (its lone body rides the same helper, and `FuncDef` carries no import path so the skipped push was vacuous). Pins: existing `nested_dead_guarded_broken_func_harvest_still_fails_validation` (collection path; fails with the helper neutered to empty) and `collected_sites_mark_dead_guarded_harvest_not_live` (covers the deleted `FuncDef` branch via dead `FUNC` bodies) plus new `dry_run_listing_descends_into_structured_interiors` (hand-built graph with an `Isolated` leaf holding an `ImportFile`; listing emits outer, inner, and inlined target; fails neutered to one leaf). Full workspace suite re-verified green (zero failures; oxdock-core lib 616 ok). Slice 51 (in e1ae3b81): body-scope collection rides the shared interior lowering. `lowered_children` promotes to `pub(crate)` and `collect_body_scopes_lowered` routes its `FuncDef` plus structured-arm recursion through it, deleting the per-child `collect_body_scopes` re-dispatch and the `FuncDef`/else split (one insert-if-`FuncDef` plus a single shared loop; same `module_key`/`unit_top` flow through, so nested definitions still isolate to the unit top level). Pins: new `nested_funcdef_own_import_resolves_in_own_frame` (production path via `validate_closure_for_run`; import inside a nested `FUNC` body resolves in its own frame; fails with the helper neutered to empty) plus existing `body_scopes_find_block_and_conditional_nested_defs` and `timeout_nested_func_body_validates_end_to_end`. Full workspace suite re-verified green (2926 passed, 0 failed). Slice 52 committed as 0c5e8f7f: validation consumes compiled blocks for scopes and call order. `validate_script_closure` takes `blocks` and feeds pre-folded slices to body-scope collection, harvest-scope views, and the earliest-call patch; `unit_earliest_calls`, `unit_ordered_harvests`, `unit_harvest_scopes`, `entry_harvest_scopes`, and `patch_body_scopes_earliest_calls` drop their internal `lower_blocks` re-folds, and the raw `collect_body_scopes` adapter deletes (one in-file test folds inline). Production caller plus all six test sites pass `&built.blocks`. Pins: file-unit body-scope lookup neutered fails 15 file-scope tests (e.g. `file_import_from_runs_nested_imports`); entry harvest-scope lookup neutered fails `func_body_block_local_bare_harvest_stays_invisible`. Note: entry body-scope and entry earliest-call lookups show no in-suite delta neutered (harvest scoping plus the patch cover the observable gates); same lookup shape as the pinned paths, possible coverage follow-up. Full workspace suite re-verified green (EXIT=0, zero failures; oxdock-core lib 617 ok). Slice 53 committed as f2bb0746: harvest order reads compiled directives. `unit_ordered_harvests` scans `&[SitedDirective]` (`is_unit_top` plus `bare_type_harvest().types()`, walk order) instead of re-running `lower_imports` with a closed probe; `table` drops from it, `unit_harvest_scopes`, and `entry_harvest_scopes` (call positions still ride pre-folded blocks). `lower_imports` gates to `#[cfg(test)]` (remaining users are single-file probes and unit tests only). Pins: file-order neuters from Slice 52 stay green; new `entry_alias_imported_after_call_stays_invisible_in_callee` (forward call parses via hoisted func names, alias registers at its later import line, truncation drops it; fails with `entry_earliest` neutered to empty). Full workspace suite re-verified green (EXIT=0, zero failures; oxdock-core lib 618 ok). Cleanup committed as 427df89e: `lower_imports` narrows to `pub(crate)` under `#[cfg(test)]`; entry-alias pin asserts `KEY_DSL_CHECK_UNKNOWN_FUNCTION` alongside the message. Full workspace suite re-verified green after cleanup (EXIT=0, zero failures; oxdock-core lib 618 ok). Slice 54 committed as 8466b74e: binder interior walks ride the shared lowering owner. The scope-walk tail plus both bind-walk generic loops drop their `child_bodies` plus empty-skip plus `lower_blocks` restatements for one `for lowered_body in lowered_children(&step.kind)` each; single-body `FuncDef`/`For` sites keep direct `lower_blocks` (single slice, never a `child_bodies` fan-out). Pin: existing `if_else_arms_bind_distinct_scopes` (IF arms bind `$a`/`$b` in distinct scopes/slots through both walks; neutering the scope loop fails it, neutering the bind trailing loop fails it, restored green). Full workspace suite re-verified green (EXIT=0, zero failures, 2927 passed; oxdock-core lib 618 ok). Slice 55 committed as 5959c373 (squashed with Slice 56): lets collection consumes compiled blocks. `ModuleLetsInput.steps` becomes `lowered`; new `collect_module_lets_lowered` walker (block recursion plus dead-block advance via the shared `lowered_leaf_count` owner plus per-leaf flat positions) replaces the raw `enumerate` loop; raw `module_lets_indexed_for_unit` deleted (no callers) and raw `module_lets_for_unit` folds once at the single-file seam. `entry_let_scopes` drops its `entry` param and reuses `collect_unit_top_calls(lets.lowered)` for top-direct, deleting the hand-rolled raw scan that counted dead-guarded calls; dead calls now pin neither the lets nor the alias view, matching execution (previously the lets view over-truncated). Pin: new `dead_guarded_call_does_not_truncate_entry_lets` (dead `F()` before `CONST $X`, live call after, `F` reads `$X`; fails on pre-change code via stash, passes after; `CONST` because only consts seed callee bodies per #318 while mutable lets stay isolated per #322). Full workspace suite re-verified green (EXIT=0, zero failures, 2928 passed; oxdock-core lib 619 ok). Slice 56 committed as 5959c373 (squashed with Slice 55): earliest-call fixpoint has one owner. `entry_let_scopes` deletes its verbatim `collect_unit_top_calls` plus caller-edge fixpoint copy (arm-for-arm identical to `unit_earliest_calls` for `ENTRY_UNIT`, since `unit_key(None)` is the entry sentinel) and calls `unit_earliest_calls(lets.lowered, all_funcs, ENTRY_UNIT)` directly, iterating the returned map for truncation. Pin: new synthetic `module_lets_lowered_dead_block_advances_index` (dead-guarded block holding `$a`/`$b` plus live `$c` asserts one let named `c` at flat index 2; neutering the `lowered_leaf_count` advance fails it). Full workspace suite re-verified green (EXIT=0, zero failures, 2929 passed; oxdock-core lib 620 ok). Slice 57 committed as 2f226e48: env unions consume compiled blocks. New `file_env_union_lowered` walks pre-folded top-level leaves only (`Block` bodies skipped wholesale as scope-local, dead leaves skipped like every other walk), replacing the raw flat scan that counted block-nested and dead `ENV`/`INHERIT_ENV` names; raw `file_env_union` folds once at the single-file and harvest-probe seams. `build_env_unions` takes `files` plus `blocks` (entry from `UnitId::ENTRY`, files from `UnitId(idx+1)`) and `seeded_checker` drops its now-unused raw `entry` param, threading `blocks` through all four call sites. Pin: new `block_nested_env_does_not_seed_entry_func` (braced-block `ENV` plus `FUNC F` reading it plus a live call; fails on pre-change code via stash, passes after; neutering the `Block` skip fails it). Full workspace suite re-verified green (EXIT=0, zero failures, 2931 passed; oxdock-core lib 622 ok). Review follow-up: `block_nested_env` pin rewritten onto `validate_closure_for_run` (keyed `Diagnostic`, asserting `KEY_DSL_CHECK_UNDECLARED_ENV` alongside the message) plus new `dead_guarded_env_does_not_seed_entry_func` pinning the `Dead`-leaf filter with a top-level dead-guarded `ENV` (no enclosing block, so only that filter excludes it); each pin fails with its own filter neutered and passes restored, and both fail on pre-change code via stash. Slice 58 committed as 9df9bd95: entry collection and top-level check consume compiled blocks. New `collect_owned_lowered` / `collect_lowered` / `collect_home_entry_lowered` walk pre-folded blocks and collect each live leaf through the shared `collect_step` (dead blocks contribute nothing); `validate_script_closure` entry sites ride them, and the raw `collect` shorthand is deleted (nested `FUNC` bodies still own raw `collect_owned`). New `walk_body_lowered` / `check_top_level_lowered` plus shared `walk_checked_leaf` (flat `walk_body` refactored onto it, bare-marker numbering and `visits` preserved); raw `check_top_level` deleted and test-only `validate_script_types_counted` folds once and rides the lowered path. Review amendments: `depth + 1` on `Block` recursion (80-deep nesting trips `KEY_DSL_CHECK_DEPTH_SCOPE`), pops before the `falls_through` check with outer termination gated on `Unconditional` guards, probe stamped with the `Block` line/col. Pins: `dead_guarded_func_body_skipped_through_lowered_collect` (dead broken `FUNC` uncalled, asserts empty exports; collecting it fails), `block_scoped_let_does_not_leak_through_lowered_walk` (parser parity), `deeply_nested_blocks_trip_static_depth_through_lowered_walk` and synthetic `conditional_terminal_block_continues_and_pops_lowered_walk` plus `block_guard_env_diagnostic_points_at_block` via `#[cfg(test)] pub(crate) check_top_level_lowered_for_test` (parser never emits guarded blocks); each fails with its own fix neutered and passes restored. Full workspace suite re-verified green (EXIT=0, zero failures, 2936 passed; oxdock-core lib 627 ok). Slice 59 committed as 46148aa6: file home collection and import-body check consume compiled blocks. New `collect_site_lowered` / `collect_home_lowered` (entry walker refactored onto shared `index_home_leaf`) plus `record_harvest_first` / `record_harvest_first_tree` walk pre-folded blocks; raw `collect_home` / `collect_site` deleted. New `check_import_body_lowered` plus `collect_site_leaves_lowered` replace the raw body walk; raw `check_import_body` deleted. Single-pass `file_lets` precompute serves both probe and `all_lets`. Pins: `file_dead_guarded_func_skipped_through_lowered_home`, `file_dead_guarded_func_skipped_through_lowered_site`, `file_block_scoped_env_does_not_leak_through_lowered_check`, plus synthetic `file_dead_block_records_harvest_first_without_home_index` via `#[cfg(test)] collect_home_lowered_for_test` (parser never emits guarded blocks); each fails neutered and passes restored. Full workspace suite re-verified green (EXIT=0, zero failures, 2940 passed; oxdock-core lib 631 ok). Slice 60 committed as 2fccfbfb: file alias collection consumes compiled blocks. New `collect_spelled_type_aliases_lowered` walks pre-folded top-level leaves guard-blind (`Block` bodies recurse like the flat scope-marked scan, structured interiors excluded, dead leaves counted) and shares the extracted `check_spelled_aliases` validation core with the raw collector, so both fail closed with the same keys. `validate_script_closure` precomputes per-unit spelled maps once (`raw_bare`) plus scope projections (`unit_defs`), serving the export-mismatch check, `merge_file_harvest` (which drops its per-harvest `collect_type_aliases` walk and unused `exec`), the unit-table build, and every alias scope (borrowed slices, never re-walked or re-cloned per function); raw `collect_type_aliases` / `collect_spelled_type_aliases` leave the static path (runtime, binder, and LSP keep them), and the `entry: &[Step]` param is deleted (entry rides `blocks[ENTRY]`). Pins: `lowered_alias_collect_reports_dead_guarded_duplicate`, `lowered_alias_collect_sees_block_nested_spelling` (both synthetic: the parser rejects guarded and block-nested `TYPE`), and `file_alias_resolves_in_defining_unit_through_lowered_precompute` (production path via `validate_closure_for_run`, per-unit isolation); each fails neutered and passes restored. Full workspace suite re-verified green (EXIT=0, zero failures, 2943 passed; oxdock-core lib 634 ok). Slice 61 landed (uncommitted): static harvest gates consume precomputed lowered sets. New `collect_unit_defined_lowered` returns `LoweredUnitDefined { aliases, funcs }` from one shared walk (`walk_defined_lowered`, hoisted to module level), replacing `collect_spelled_type_aliases_lowered` (all call sites migrated); `import::gate_harvested_name` takes a `HarvestGateInput` struct (kind/exports/name/path/defined) with the raw scan owned once by `harvest_defined_in_steps` for the runtime call sites, so messages, keys, and export-first order stay single-owned. `validate_script_closure` precomputes per-unit `func_defined` in the same loop as `raw_bare`; `merge_file_harvest` gates Type names via the map (subsumed trailing presence check deleted), `collect_site_lowered` gates via borrowed `SiteGateSets` (aliases reuse the live `unit_defs` slice past `raw_bare` consumption), and raw `file.steps` leaves the static path entirely. Pins: `lowered_func_gate_counts_dead_guarded_harvest` (production path via `validate_closure_for_run`), `lowered_func_gate_sees_block_nested_def` (synthetic: the parser rejects exports of block-nested `FUNC`s), and `lowered_func_gate_reports_missing_export_first` (production path, `KEY_DSL_IMPORT_MISSING_EXPORT` const); each fails neutered and passes restored. Full workspace suite re-verified green (EXIT=0, zero failures, 2946 passed; oxdock-core lib 637 ok).
- [ ] PR 2 — `ScopeGraph` + compile-time `TypeTag` lowering + dominance
  rule + return proof. Replace `CleanResolver` + `FrozenLookup` +
  alias/harvest maps with `ScopeGraph` + `BitSet<ImportSiteId>`.
  Foundation landed: `type_binder.rs` with `ScopeId` / `ScopeGraph`
  (`UnitRoot` / `Block` / `FuncBody`, `FUNC` parents to unit root via
  `lower_blocks` + `child_bodies`) and `CallGraph` earliest-call map
  reusing `step_call_names` / `push_entry_call_name` (bare `Call` heads
  included, dead guards skipped, transitive fixpoint); `ClosureGraph`
  carries per-unit `scopes` + `calls`.
  Dominance landed: `ImportDirective` lowering walks `LoweredStep` DFS
  with per-leaf `step_idx` (dead guards pruned, `FUNC` bodies excluded
  from unit-top imports); `SitedDirective` carries
  `(unit, site, step_idx, is_unit_top)`; `visible_imports_for_func`
  grants only unit-top pre-call imports to init-called funcs and only
  unit-top post-init imports to uncalled/exported funcs (braced-block
  imports never leak into `FUNC` bodies); `ClosureGraph.directives` is
  per-unit (`HashMap<UnitId, Vec<SitedDirective>>`, `ImportSiteId`
  indexes its own unit); `collect_top_direct` / `collect_defined_funcs`
  traverse `child_bodies` for nested `FUNC` definitions and skip dead
  `Block` guards in lockstep with import lowering.
  Callee collection is one liveness-gated owner (`step_live`,
  `record_funcdef_callees` + `collect_body_calls` /
  `collect_nested_funcdefs` over `&[Step]`,
  no throwaway `lower_blocks` clones); dead-guarded body calls never
  propagate into `CallGraph.earliest`.
  Slots landed: `SlotId` / `SlotTable` on `ScopeGraph`, assigned during
  the scope walk (`LET` / `CONST` / `READLINE` / `PROMPT` in the
  enclosing scope, `FUNC` params in the func scope, `FOR` vars in the
  body scope, dead leaves declare nothing, names sigil-stripped).
  Signatures landed: `FuncSymId` / `BoundFuncSig` bound per unit-top
  `FUNC` in `ClosureGraph.func_sigs`, resolved through the same
  closure-derived `unit_imports` targets + file type exports the
  static collection uses (never runtime-executed imports); return
  tags pass the same `check_return_tag` gate. Nested and block-local
  `FUNC`s skip binding (walk-time effective resolution owns them);
  `ScopeKind::FuncBody` keys `(name, line, col)` with exact lookup
  (no root fallback); units iterate sorted with borrowed scopes and
  targets; `custom_types` pins the unit-top control plus all three
  nested shapes end to end.
  Binds landed: `BoundBind` bound per unit-top `LET` / `CONST` /
  `READLINE` / `PROMPT` in `ClosureGraph.binds`, resolved through the
  same closure-derived targets + file type exports (readline/prompt
  bind `STRING`, `VOID` positions fail via the same
  `check_declaration_tag` gate the walk uses); each bind links its
  lockstep root `SlotId` with sigil-stripped names, failing closed
  (`dsl.eval.closure_missing`) on scope/slot misalignment. Targets collapsed: validate returns ClosureTargets; compile reuses them, no recompute. Return proofs landed: FuncReturnProof in return_proofs with effective_return payload unwrap, proof_kind dispatch (no clone), WithIoBlock arm, diverging EXIT/FAIL accepted.
     `ImportSiteSet` landed: dense bit set over `ImportSiteId`; `visible` maps per func to bit sets; `ExecState::closure_directives` carries per-unit directives plus `executed_import_sites` / `scope_site_frames` recorded at every import execution (unit-top, call-frame, and block routes share one routing owner); `TYPES()` filters directives through the merged executed set (aliased `HostTypes` never leak bare names, same-shape duplicates collapse, distinct shapes stay qualified-only). `FrozenLookup` deleted: `TargetScope` owns the snapshot and impls `SpelledLookup`. Single-pass binder landed: `bind_program` builds `BoundBind`s + `BoundVarRef`s in one lexical walk (lockstep scope cursor propagates via `?`, env resolves reads against already-walked declarations, RHS and `ASYNC` bodies before LHS inserts, `FUNC` bodies see dominance-filtered unit roots, params inserted into the func env, `For` key/value types bound to loop scopes, `VOID`/syntax/unknown fail closed on both paths with no `Any` fallback); expression coverage rides the parser-owned `walk_exprs` walker plus boxed `WithIo`/`Capture` sub-commands (with their string-carried names), `Await` payloads, `Expr::Block` nests, and string-carried step names; nested `LET`s resolve against per-scope lexical import frames seeded from dominance-filtered unit-top imports (sibling scopes never merge, aliased file harvests carry `allowed`). `binds` is single; `bind_unit_binds` / `bind_all_binds` / `bind_expr_refs` / `last_child` / `resolve_var` / `ScopedImports` / `nested_harvest_shapes` / `find_bare_harvest_site` deleted. Binder dominance hardened: inside FUNC bodies the frame seed is the whole unit-top view (no unfiltered unit_targets clone, harvests gated to seed names, no unit-top fallback masking block ambiguity); SitedDirective carries guard onto every emitted alias target and same-frame distinct bare harvests fail closed like the static and runtime owners; empty FOR bodies still bind loop scopes/vars/tags; record_executed_import_site and compile_closure borrow instead of cloning per step/unit.
   Known gaps (deferred): same-named block-local `FUNC` definitions share one name-keyed entry; nested-position tag over-approximation (static walk gates precision); untyped `FOR` keys bind `Any`.
- [x] PR 3 — `FuncSymId`, `VarSlotId`, explicit `CoercionOp`. Delete
  string registry cloning and `harvest_map`.
  Slice 1 landed (uncommitted): script FUNC bodies reference-shared.
  `RawFuncDef.body` / `CollectedFuncDef.body` / `FuncDefData.body` are
  `Arc<[Step]>` (allocated once in `collect_top_funcs` / at the
  registration site, `Arc::clone` across the top_funcs-to-registry
  boundary and in `build_script_entry`); `FuncBody::Script` holds a
  `SharedFuncDef(Arc<FuncDefData>)` wrapper with `Deref` reads and a
  single `seal_jail` mutation path via `Arc::make_mut` before
  alias/harvest fan-out. Per-call dispatch (`get` / `get_scoped`) and
  `fork` bump the `Arc` instead of deep-cloning `Vec<Step>`.
  Slice 2 landed (uncommitted): per-dispatch `FuncMeta` shares too.
  `FuncEntry.meta` is `Arc<FuncMeta>`; `get` / `get_scoped` / `fork`
  bump the pointer instead of cloning name/module strings plus the
  param vector. Cold listing paths (`all_metas`, `pure_metas`,
  `native_metas`, `entries_metas`, `exported_metas`) still mint owned
  `FuncMeta` from the `Arc`. Pointer-identity tests extended:
  `registry_get_shares_script_def_by_pointer` and
  `aliased_file_imports_share_top_funcs_body_arc` assert
  `Arc::ptr_eq` on `meta` across `get` and `fork`.
  Deferred to later PR 3 slices: per-func `top_funcs` bodies
  stay separate smaller `Arc`s cut at load (duplicate storage until
  `BoundProgram` owns steps).
  Slice 3 landed: module file bodies reference-share too.
  `ModuleRecord.steps`, `LoadedFile.steps`, `ExpandedImport.body`,
  and `ClosureFile.steps` are `Arc<[Step]>` (allocated once in
  `load_file`, `Arc::clone` on cache hits, into the closure walk, and
  across `record_site` diamonds); `entry_record.steps` wraps the
  entry slice once. All `&[Step]` readers borrow through deref or
  `.as_ref()`; only `for`-loops and one `as_slice` needed mechanical
  touch-ups. `load_import` / `LoadedFile.steps` are `pub(super)` so
  the test suite drives the production loader. Pointer-identity test:
  `cached_imports_share_module_steps_arc` (miss vs hit vs record).
  Slice 1b (AMEND): the `top_funcs`-to-registry boundary shares for
  real. `import_funcs` sources `CollectedFuncDef.body` from the
  defining module's `top_funcs` (steps-scan fallback); `import_file`
  and `define_func` match the exact `(line, col)` definition site and
  `Arc::clone` its body (fresh-`Arc` fallback for nested defs and
  absent frames). Pointer-identity tests pin it:
  `aliased_file_imports_share_top_funcs_body_arc` (top_funcs vs
  canonical entry vs `get` vs `fork`),
  `registry_get_shares_script_def_by_pointer`,
  `seal_jail_mutates_in_place_when_uniquely_owned`,
  `seal_jail_copies_on_write_when_shared` (with body-Arc preservation).
  Slice 4 landed: the registry entry map shares too.
  `FunctionRegistry.entries` is `Arc<HashMap<..>>`; `fork` (every
  `ASYNC` spawn) clones the pointer instead of the map keys, while
  all five write paths (native insert, both script definitions, jail
  seals, scope pops) route through the single `entries_mut`
  copy-on-write gate (`Arc::make_mut`: in-place when uniquely owned,
  detaching clone when a fork shares). Reads ride deref, plus one
  `&map` to `.iter()` touch-up. `seal_canonical_jail` pre-checks
  immutably so no-op seals (missing keys, already-sealed entries)
  never detach a fork-shared map. `#[cfg(test)] shares_entries_with`
  seam pins it: `fork_shares_entries_and_mutation_detaches`
  (share, no-op seals preserve sharing, detach on fork-local define,
  parent isolation) and the engine
  `aliased_file_imports_share_top_funcs_body_arc` fork assert.
  Slice 5 landed: per-lookup harvest rebuilds deleted. `BindState`
  carries precomputed `merged_targets` / `merged_entries` (unit base
  cloned once at `bind_program` start; `FUNC` seed installed once per
  func), maintained incrementally on scope push/pop (`push_paired` /
  `pop_paired` with rebuild-on-pop only) and `IMPORT` records
  (`apply_frame_entry` writes the live frame collision-checked and
  shadows into the cache). `resolve_nested` collapses three clone
  branches into one borrow (`&merged_*`, `None` visible; the func
  `visible` set was redundant with the entries keys), drops the
  `scoped` param, and never clones `ctx.unit_targets` per bind.
  Production-path pins: `block_import_serves_repeated_binds...`
  (same-block record + repeated borrows),
  `block_import_does_not_leak_to_sibling_after_pop` (pop rebuild
  isolation, `KEY_DSL_CHECK_VAR_TAG`), and
  `block_bare_harvest_shadows_outer_and_restores_after_pop`
  (`merged_entries` shadow + restore). AMEND: `pop_paired` skips the
  rebuild on import-free pops (no unit-base clone); `apply_frame_entry`
  writes both maps in one pass with disjoint borrows (no temp `Vec`s).
  Slice 6 landed: borrowed dispatch. `live_top_func`
  returns `Option<&RawFuncDef>` (last guard-live overload, no
  params/guard clone per call); `ScriptSite::File` borrows the
  defining file's `top_funcs` overload (`raw: &RawFuncDef`, body
  `Arc`-cloned only at `build_script_entry`); harvest path serves
  `defs.first()` by reference (same first-pick rule, no clone).
  `build_script_entry` narrows to `&ExecState` (read-only: verified
  sig, spelling resolve, tag gates), so the borrowed site coexists
  with entry construction. Existing pointer-identity pins
  (`aliased_file_imports_share_top_funcs_body_arc`,
  `registry_get_shares_script_def_by_pointer`) cover it.
  Slice 7 landed: borrowed harvest collection.
  `CollectedFuncDef` (owned params/return per harvested func) is now
  `HarvestedFuncView<'a>` (borrowed `params`/`return_spelling` from
  the `top_funcs` frame or the loaded steps; only the body `Arc` is
  cloned, fresh-`Arc` in the steps-scan fallback). `import_funcs`
  resolves params/tags and defines entries directly off the view,
  so per-func harvests no longer clone spelling strings.
  Slice 8 landed: single-name and keys-only harvest projections. `RetainedClosure::harvest_entry_for_name`
  (`HarvestQuery` bundle: snapshot/unit/executed) serves one bare
  name via `find_executed_type_harvest` or one `ALIAS::TYPE` name
  via an exact-pair directive scan with the same
  block-shadows-unit-top, last-wins rules, cloning only the hit's
  raw/shape; `harvest_names_for_executed` (`HarvestSiteScope`
  bundle) serves visible keys with no raw/shape clones.
  `harvest_entry_for_unit` (typing.rs) and
  `harvest_visible_for_unit` (import.rs) route through them, so
  per-name type resolution and visibility checks no longer rebuild
  the full `HarvestBindings` map per lookup. Collision paths keep
  the full map (bounded per import-site record). AMEND: the
  keys-only read inserts directly into the `HashSet` (membership
  is invariant under shadowing, so no winner-tracking maps) and
  gates aliased `FileHarvest` on `defining.is_some()` exactly
  like the full and single-name projections, so host-fallback
  harvests stay absent on every path. Pins:
  `scoped_bare_harvest_unwinds_on_pop` asserts single-name vs
  full-map agreement (raw/origin/shape, hit and miss);
  `qualified_harvest_projections_agree_with_full_bindings`
  asserts three-way parity (single-name, keys-only, full map)
  for `FileFull` plus a shadowing aliased `FileHarvest`
  (block-local wins, raw proves it), host-fallback absence
  (`defining: None`), and multi-separator rejection.
   Slice 9 landed: collision-path full-map rebuilds deleted.
   The collision gate takes the bundled HarvestQuery
   instead of a HarvestBindings reference and reads each new
   harvest key through harvest_entry_for_name (pre-insert set, one
   raw/shape clone per new key). Both record paths build the query
   instead of the full map, so per-import collision checks no
   longer clone every sibling harvest. Full-map construction
   survives only in visible_harvest_entries_for_unit (snapshot leaf
   resolution). Fail-closed pin: the zero-bare-harvest qualified
   collision test exercises the new lookup end to end.
   Cleanup landed: check_site_harvest_collision drops the
   redundant unit parameter (fallback reads query.unit) and borrows
   the owned entry (no raw/shape clones on collision hits).
   Slice 10 landed: jail seal keys on the executing
   definition site. define_func seals raw.jail by exact line and col
   (plus jail.is_none) instead of rescanning params equality plus a
   live-env guard re-evaluation per definition execution, sharing
   the site identity the body lookup and the bound signature
   already use; the bucket lookup reuses the computed owner_unit
   key. Parser rejects same-scope duplicate FUNCs, so the frame
   holds the executing def alone and the predicates agree on every
   reachable input; the seal path stays pinned by the existing
   callee-jail engine tests through run_steps_with_manager.
   Slice 11 landed (uncommitted): module init envs share by Arc.
   ModuleInit.envs is Arc<HashMap> and inherit_names Arc<[String]>,
   so per-script-call callee_file_ctx bumps two pointers instead of
   cloning the map plus the names vector; reset_module_env takes
   the Arc directly (ExecState.envs already Arc, so no map clone
   on either side). Entry prelude mutations run through
   Arc::make_mut (in place when unshared, copy-on-write to isolate
   any live ASYNC fork sharing modules) gated on a non-empty delta
   so no-op INHERIT_ENV steps never detach a fork-shared map;
   inherit pushes rebuild the slice; the frozen post-init Arc
   is shared immutably afterwards. Pin:
   module_init_envs_share_arc_across_calls (production path via
   execute_steps with caller ENV shadowing plus Arc::ptr_eq on
   init envs and inherit-names across repeated callee_file_ctx reads).
   Slice 12 landed: coercion kernel split. `CoercionOp` plus
   `plan_coercion` live once in `typing.rs` (scalar pairs, identity
   for exact, `ANY`, and zero-cost upcasts, `VerifyShape` for
   bare-into-shaped narrowing, `VOID` refused on either side);
   `apply_coercion` in `args.rs` runs the op with the same
   value-dependent refusals and the same keyed diagnostics
   (`coerce_type_mismatch`, `coerce_string_to_pipe`,
   `coerce_pipe_to_string`, `coerce_check_failed`). `coerce_value` and `coerce_scalar` route
   admission through the plan, and static `check_arg` replaces its
   `coercible_pair` twin with the same plan, so both layers agree
   by construction. Strictness preserved both ways: strings still
   never parse into `INT`/`FLOAT`, floats never narrow into `INT`.
   The static table gains the `INT` into `BOOL` pair the runtime
   always admitted (`1`/`0` by value); the one test pinning the old
   drift now refuses the `.a: INT` leaf into `DURATION` instead. Pins:
   `planned_coercions_agree_with_runtime` (plan versus apply versus
   `coerce_value`, keys via `KEY_DSL_COERCE_*` consts) and
   `planned_coercions_run_end_to_end` (production path via
   `run_steps_with_manager`, static refusal via
   `KEY_DSL_CHECK_EXACT_MISMATCH`). Deferred: threading `CoercionOp`
   into `BoundBind` and call-arg slots waits until expression typing
   lives in one pass. Every runtime coercion site (`declare_var`,
   `declare_const`, loop vars, script args, `assign`) carries a
   dynamic actual value, so `coerce_value` already plans and applies
   per value through the single table and no drift remains; pushing
   ops into `BoundBind` now would duplicate `static_check`
   expression inference in the binder or build a throwaway side
   table between the passes.
   Slice 13 landed (uncommitted): capture-bind tag shares the bound
   owner. New AssignCapture struct threads flow coordinates into
   assign_capture; new bound_bind_tag_or_resolve helper owns the
   verified-unit-top-bind-tag plus spelling-fallback rule once for
   assign and all three assign_capture arms, so capture binds serve
   bound tags exactly like expression binds. Pin:
   capture_bind_serves_bound_tag_without_spelling (hand-seeded
   retained bind plus unresolvable spelling through the flow path:
   exact coordinates bind stdout, mismatched coordinates fail with
   KEY_DSL_TYPING_UNKNOWN; verified to fail with the sink arm
   reverted to resolve_tag and with line/col forced to 0/0). Full
   workspace suite re-verified green (EXIT=0, zero failures, 2947
   passed; oxdock-core lib 638 ok).
   Slice 14 landed (uncommitted): async/await binds share the bound
   owner. New AssignAsync and AwaitBind structs thread flow
   coordinates into dispatch_assign_async and dispatch_await_capture;
   both arms resolve through bound_bind_tag_or_resolve, so every Bind
   right-hand side serves bound tags. Flow passes real line/col;
   pipeline passes 0/0 (miss, fallback, still correct). Pins:
   async_bind_serves_bound_tag_without_spelling and
   await_bind_serves_bound_tag_without_spelling (hand-seeded retained
   binds plus unresolvable spelling through the flow path; exact
   coordinates bind, mismatched fail with KEY_DSL_TYPING_UNKNOWN;
   each verified to fail with its arm reverted to resolve_tag and
   with line/col forced to 0/0). Full workspace suite re-verified
   green (EXIT=0, zero failures, 2949 passed; oxdock-core lib 640
   ok). Cleanup: dispatch_await_capture collapses the return-value
   and zero-value arms into one strip plus bound-tag plus bind tail,
   so the zero-value pin covers the return-value branch by
   construction (verified to fail with the shared tail reverted to
   resolve_tag). Full workspace suite re-verified green after the
   collapse (EXIT=0, zero failures, 2949 passed; oxdock-core lib 640
   ok).
   Slice 15 landed (uncommitted): for-loop headers share the bound
   owner under the unit-top gate. New ForLoop struct (borrowed
   key_type/val_type, no clones) threads flow coordinates into for_loop
   (pipeline wrapper passes 0/0: miss, fallback, still correct);
   value plus both key arms resolve through bound_bind_tag_or_resolve,
   the key arms via one shared resolve_for_key_tag owner. BoundBind
   carries is_unit_top (statement scope == root, not the loop home
   scope); unit_top_bind_tag / verified_unit_top_bind_tag gate on it,
   so block, branch, loop-body, and FUNC declarations always miss and
   fall back to spelling resolve: the gate stays sound because
   unit_top_cache_ready only covers unit-top imports. Review AMEND:
   the as-landed any-scope lookup was unsound (served child-scope
   binds for skipped non-unit-top imports); the flag restores the
   boundary. Pins: for_loop_serves_bound_tags_without_spelling
   (hand-seeded unit-top-header child-scope INT/STRING binds plus
   unresolvable spellings; list half and map half each run to Done on
   exact coordinates and fail with KEY_DSL_TYPING_UNKNOWN on
   mismatched; verified to fail with the value arm reverted, the map
   arm reverted, and line/col forced to 0/0); block_let /
   block_for skipped-import ENV-flip regressions (unit-top gate true,
   block import skipped, runtime UNKNOWN; each verified to go green
   with the flag check lifted); block_let_disjoint_harvest_flip
   (unit-top INT executes, block STRING shadow skipped, runtime
   COERCE_TYPE_MISMATCH; verified to go green with the flag lifted);
   sibling-block shadowing asserts block binds miss the gate even at
   exact coordinates. Same-frame distinct harvests collide statically
   (ambiguous), so the disjoint pin uses cross-level shadowing, the
   only shape that reaches runtime. Full workspace suite re-verified
   green after the amend (EXIT=0, zero failures, 2953 passed;
   oxdock-core lib 644 ok).
   Slice 16 landed (uncommitted): func-signature bound-or-resolve owner.
   New `FuncSigResolve` input plus `ResolvedFuncSig` output structs in
   `native.rs` own the `verified_func_sig`-then-`for_unit`-triple rule
   once (`resolve_script_params_for_unit` plus `resolve_tag_for_unit`
   plus `check_return_tag`); `define_func`, func-harvest registration
   (`import_funcs`), and file-full registration (`import_file`) all
   route through it. `HarvestedFuncView` gains `line`/`col` so harvest
   registration selects the exact definition-site signature (top_funcs
   `raw` coords, steps-scan `step` coords). `build_script_entry` keeps
   its active-unit fallback deliberately: at call time the active unit
   is the caller, not the defining file, so its namespace differs by
   construction. Pin: `define_func_serves_bound_sig_without_spelling`
   (hand-seeded retained sig plus proof plus unresolvable spellings
   through the flow path; exact coordinates define with the bound
   `INT` param and `STRING` return, mismatched fail with
   `KEY_DSL_FUNC_PARAM_TYPE`; verified to fail with the arm reverted
   to the spelling triple).
   Slice 16 amended (uncommitted): review AMEND adjudicated.
   SEV-1 does not fire: `collect_sigs_top` visits unit-root leaves
   only (block, branch, loop-body, and nested-`FUNC` definitions skip
   binding by construction), so no stale bound signature for a
   skipped non-unit-top import can ever reach `verified_func_sig`;
   proven by `nested_func_shadow_fails_closed_statically` (the
   review's exact scenario fails at compile with
   `KEY_DSL_CHECK_EXACT_MISMATCH`: the static layer owns the shape,
   runtime divergence is impossible). Defense in depth landed
   anyway: `BoundFuncSig.is_unit_top` (always true at the only
   emission site) plus an `is_unit_top` gate in `func_sig`, so a
   future collector that descends into blocks cannot serve
   non-unit-top spellings through the unit-top cache gate. Pins:
   `non_unit_top_func_sig_misses_gate` (non-unit-top seed misses at
   exact coordinates with the gate ready; verified to hit with the
   flag check lifted); `nested_func_skipped_import_falls_back_to_runtime`
   (symmetric INT-outer/str-shadow program compiles, then fails at
   runtime with `KEY_DSL_COERCE_TYPE_MISMATCH`, proving block `FUNC`
   definitions resolve the live runtime imports); `define` pin now
   also asserts the bound `INT` param metadata.
   SEV-2 closed: `import_funcs` and `import_file` pins landed.
   `import_funcs` statically validates the harvest before resolving,
   so its pin uses resolvable `INT`/`INT` spellings with a divergent
   `STRING`/`STRING` seed: exact coordinates register the bound tags
   (precedence), wrong coordinates fall back to the spelled tags;
   unit key and definition coordinates come from the production
   loader (a probe run records `top_funcs`), never hardcoded.
   `import_file` pin keeps unresolvable spellings (file init defines
   through the bound path first) and asserts the canonical
   file-owned registration. Neuters verified: either `import.rs`
   site reverted to its spelling triple fails its pin; flag check
   lifted turns the gate pin green. Full workspace suite re-verified
   green after the amend (EXIT=0, zero failures, 2959 passed;
   oxdock-core lib 650 ok).
   Slice 17 landed (uncommitted): frame-walk materialization joins
   the bound owner. `build_script_entry` routes through
   `bound_func_sig_or_resolve_for_unit` with the defining-unit key
   instead of restating `verified_func_sig` plus the caller-ambient
   spelling triple (`resolve_script_params` plus `resolve_tag` plus
   `eval_call_return_tag_failed` wrapper), so all four defining-unit
   sites share one owner. The now-dead active-unit
   `resolve_script_params` free function is deleted (plus its
   `mod.rs` re-export and the stale `import.rs` comment reference).
   The orphaned `eval_call_return_tag_failed` constructor plus its
   key and two bulk-list assertions are deleted (last production
   caller gone; no other workspace users).
   Pin: `frame_walk_serves_bound_sig_without_spelling` (cross-unit:
   ENTRY bare-calls `F` harvested from `"lib.oxfile"`, so the frame
   walk serves the lib raw frame with `module = Some(..)` while the
   caller stays in `ENTRY`; raw `$x`/`return` spellings
   unresolvable, lib-seeded bound `INT`/`STRING`; `F(42)` binds
   `$out == "ok"`, `F("bad")` fails with
   `KEY_DSL_COERCE_TYPE_MISMATCH`, offset coordinates fail with
   `KEY_DSL_FUNC_PARAM_TYPE`; verified to fail with `unit` mutated
   to `active_unit_key`). Second pin:
   `frame_walk_falls_back_to_defining_unit_namespace` (no bound
   seed; lib `LIB_T = INT` vs entry `CALLER_ONLY = INT`: `LIB_T`
   spelling succeeds from ENTRY, `CALLER_ONLY` fails with
   `KEY_DSL_FUNC_PARAM_TYPE`; verified to flip both ways with
   caller-ambient routing). Full workspace suite re-verified green
   after the amend (EXIT=0, zero failures, 2961 passed; oxdock-core
   lib 652 ok; `cargo clippy --workspace --all-targets
   --all-features -- -D warnings` green). Committed as `db865c75`.
   Slice 18 landed (uncommitted): `TYPES()` drops its no-closure
   fallback. `compile_closure` always retains the ENTRY directives
   entry (empty when import-free), and every execution path funnels
   through `validate_closure_inner`, so the `else` live-target view
   (`unit_alias_targets` plus `imported_host_modules` plus the
   `resolve_tag` ambiguity probe) was unreachable in production;
   only direct-`ExecState` unit tests without a closure could hit
   it, and none do. Host bare names now list solely through the
   executed `ImportSiteSet` over `SitedDirective`s. Existing
   coverage pins it: `custom_types` integration (65 pass) plus the
   `types` doc example list bare host names through the closure
   path. Full workspace suite re-verified green after the slice
   (EXIT=0, zero failures, 2961 passed; oxdock-core lib 652 ok;
   `cargo clippy --workspace --all-targets --all-features --
   -D warnings` green; `cargo fmt --check` clean). Committed as
   `19e759f1`.
   Slice 19 landed (uncommitted): parser-owned guard traversal.
   `visit_guard_attrs` plus `guard_env_names` live once in
   `oxdock-parser/src/ast.rs` beside `guard_satisfiable`, so the
   `All`/`Or`/`Not` walk has one owner. `static_check` deletes its
   hand-matching `guard_env_names` (both call sites route through
   the parser owner) and `oxdock-build/track.rs` `walk_guard` rides
   the visitor while keeping its deliberate `KEY=VAL` pair rule.
   Pin: `guard_env_names_collects_through_every_branch`
   (`All`/`Or`/`Not` yield names, other namespaces and keyless
   attrs yield nothing; verified to fail with the `Not` arm
   dropped). Amend applied: both visitors are
   lifetime-parameterized and borrow-only (`Vec<&str>`, no
   per-step clone), the predicate filter is an exhaustive `match`
   on `Guard` in both `ast.rs` and `track.rs`, the doc states
   keyless (not valueless) attributes name nothing, the
   `resolve_script_params_visible` docs sit on the method, and
   both `static_check` call sites pass the borrow directly.
   Full workspace suite re-verified green after the amend
   (EXIT=0, zero failures, 2962 passed; oxdock-core lib 652 ok;
   `cargo clippy --workspace --all-targets --all-features --
   -D warnings` green; `cargo fmt --check` clean).
   Slice 20 landed (uncommitted): collapse `None`-only
   param-resolution wrappers. `TypeSnapshot::resolve_script_params`
   and free `resolve_script_params_with_targets` only forwarded
   `harvest_visible = None` into the `visible` variants, so both
   are deleted: the bound-signature fallback
   (`resolve_script_params_for_unit`) calls
   `resolve_script_params_with_targets_visible` with `None`
   directly, and the `mod.rs` re-export goes with it. No behavior
   change (identical arguments); the `visible` variants are the
   single owners. Existing bound-sig pins cover the fallback
   (`define_func`, `frame_walk` pair). No cross-crate callers:
   workspace-wide grep shows only `oxdock-core` references (no
   `oxdock-lsp` crate exists in the workspace); the stale `LSP`
   doc line moved onto the surviving `visible` method, which
   keeps the documented hover/completion entry shape. Full
   workspace suite re-verified green after the slice (EXIT=0,
   zero failures, 2962 passed; oxdock-core lib 652 ok;
   `cargo clippy --workspace --all-targets --all-features --
   -D warnings` green; `cargo fmt --check` clean).
   Slice 21 landed (uncommitted): binder owns its signature
   resolvers. `SigResolveSeed` bundles the shared `BindImportCtx`
   plus the precomputed unit-top harvest view; `resolve_sig_params`
   and `resolve_sig_return` live once in `type_binder.rs`, and
   `bind_unit_func_sigs_for_seed` serves them to
   `bind_unit_func_sigs`. `closure.rs` builds the seed and calls
   the wrapper, so it holds no `resolve_tag` /
   `resolve_script_params` / `check_*_tag` calls (verified by
   grep). No behavior change (identical arguments down the same
   owners). Private `resolve_sig_params` / `resolve_sig_return`
   keep `bind_unit_func_sigs_for_seed` as the single crate-internal
   entry point. Production-path pins execute the seed through
   `compile_closure` (`retained_closure_unconditional_imports_serve_exact_tags`
   defines and calls `FUNC F($x: L::T): L::T` end to end;
   `closure_proves_func_returns_and_reuses_validated_targets`
   binds `FUNC GREET($who: STRING): STRING` plus the missing-return
   fail-closed arm). Full workspace suite re-verified green after
   the slice (EXIT=0, zero failures, 2962 passed; oxdock-core lib
   652 ok; `cargo clippy --workspace --all-targets --all-features
   -- -D warnings` green; `cargo fmt --check` clean). Committed as
   `18cd405d`.
   Slice 22 landed (uncommitted): harvest-collision spelling
   fallback moves to the resolution owner. `ExecState::
   harvest_fallback_shapes_equal` lives once in `typing.rs`
   beside `resolve_tag_for_unit` (resolve both raws in the unit,
   compare with `tags_equal`); `check_site_harvest_collision` in
   `import.rs` delegates inline, deleting its restated closure.
   `import.rs` is now grep-clean for `resolve_tag|parse_spelling`.
   No behavior change (identical arguments down the same owners).
   Pins: `zero_bare_harvest_qualified_collision_fails_closed`
   (distinct shapes fail closed) plus
   `disjoint_imported_same_shape_coexists` (same shapes coexist),
   both through `run_steps_with_manager`. Neuter notes: forcing
   the delegate true leaves the fail-closed pin green (its
   `Some(INT)` vs `Some(STRING)` shapes decide before the
   fallback); forcing the owner false keeps all 652 lib tests
   green, so the fallback-true arm (a shape `None` with equal
   resolutions) rides the moved-identical logic with no dedicated
   true-path pin in the suite. Amend: narrowed to `pub(crate) fn`
   (single crate-internal caller; no public API expansion).
   Full workspace suite re-verified green after the slice (EXIT=0,
   zero failures, 2962 passed; oxdock-core lib 652 ok; `cargo clippy
   --workspace --all-targets --all-features -- -D warnings` green;
   `cargo fmt --check` clean). Committed as `3ae003c0`.
   Slice 23 landed (uncommitted): bind-gate owner moves in full.
   `ExecState::bound_bind_tag_or_resolve` lives once in `typing.rs`
   (verified unit-top gate plus `self.resolve_tag` fallback,
   verbatim, so execution-position bare-harvest gating is
   unchanged); `handlers.rs` deletes its local copy and routes
   all seven call sites plus the `FOR`-key helper through the
   method. The `execute_call_entry` comment keeps its accurate
   `resolve_tag` wording; no grep-gaming renames. Pins:
   `capture_bind_serves_bound_tag_without_spelling`,
   `for_loop_serves_bound_tags_without_spelling`,
   `block_let_skipped_import_fails_closed_after_env_flip`,
   `block_let_disjoint_harvest_flip_fails_closed` (bound and
   fallback arms of the moved gate). Neuter verified: forcing
   the moved fallback to `Ok(Bool)` fails the capture and
   for-loop pins, so the fallback executes through the moved
   owner. Full workspace suite re-verified green after the slice (EXIT=0, zero failures, 2962 passed; oxdock-core lib 652 ok; `cargo clippy --workspace --all-targets --all-features -- -D warnings` green; `cargo fmt --check` clean).
    PR 3 closeout (tree `e317991c`): every element is landed.
    `FuncSymId`/`BoundFuncSig` bound per unit-top `FUNC`; per-var
    slot identity bound at compile time via `SlotId`/`SlotTable`
    plus `BoundBind`/`BoundVarRef` (the `VarSlotId` concept under
    the landed names); explicit `CoercionOp` with single
    `plan_coercion` (`typing`) plus `apply_coercion` (`args`) owners
    (Slice 12); string registry cloning deleted (registry entries
    `Arc`-shared, Slices 1-4); registry-level `harvest_map`
    deleted (`920f9e9d`; the surviving `harvest_map` is a
    `bind_type_aliases` local threading harvest requests, not a
    registry). Remaining `type_registry.units` readers are pinned
    boundaries, not leftovers: runtime serves retention first and
    falls back to tables only for unseeded units
    (`unseeded_unit_falls_back_to_registry_tables`) and
    bind/static/test-table phases (`defining_aliases: None`,
    `local_aliases: None` phase isolation, e.g. the poisoned-table
    asserts in `qualified_file_targets_prefer_retention_over_registry_tables`,
    `script_params_prefer_retention_over_registry_tables`,
    `diagnostics_prefer_retention_over_registry_tables`).
    No further subtractive registry slice exists without behavior
    change (see BitSet-13 verdict); dynamic tracking already rides
    `BitSet<ImportSiteId>` over the `ScopeGraph`.
- [ ] PR 4 — `BoundTemplate` unification. Lower placeholders in
  `oxdock-core`; shrink `oxdock-process` to a pure writer.
    Slice PR4-1 landed (committed as df46f064): rename process
    `PlaceholderCall` to `TemplateCallResolver` across
    `expand.rs`, `lib.rs`, `native.rs`, `handlers.rs` (plus
    `expand.rs` tests); parser `PlaceholderCall` call-syntax struct
    untouched. Pure rename, zero behavior change; eliminates the
    cross-crate name collision before seam surgery. Pin:
    compilation plus full workspace suite green. Gates:
    `cargo test --workspace --tests --no-fail-fast` 2980/0 across
    69 suites, `cargo clippy --workspace --all-targets
    --all-features -- -D warnings` clean, `cargo fmt --check`
    clean, fuzz seed untouched.
    Dep hygiene (committed as 8926382c, separate from PR4-1):
    `serde_json 1.0.154 -> 1.0.157` (clears `RUSTSEC-2026-0649` /
    `0650`), `pin-project-lite 0.2.17 -> 0.2.19` (clears yanked
    warning); removed stale `RUSTSEC-2026-0543` ignore from
    `deny.toml` after `cargo deny check` reported
    `advisory-not-detected`. Post-cleanup `cargo deny check` is
    fully green (`advisories ok, bans ok, licenses ok, sources ok`).
    Slice PR4-2 verdict (no prod edits): SKIP unifying
    `exec::handlers::flatten_exec_value` onto process
    `format_value_for_string`. Preserves `eval_run_exec_*` keys per
    review constraint, and semantics differ load-bearingly: lists
    flatten to multiple argv entries vs `" "`-join to one string,
    maps error (`eval_run_exec_element_needs_string("map")`) vs
    render `"k": v`, handles error
    (`eval_run_exec_element_needs_string("task handle ...")`) vs
    `Ok("task#id")`. Unification without behavior change is not
    possible; a shared core would still need per-caller branches
    that restate the difference. No slice here.
    Render boundary decision (required before PR4-3): both
    expansion callers already depend on `oxdock-core` —
    `oxdock_render::engine` builds `StreamingExpand` plus
    `oxdock_core::placeholder_resolver`, same as the
    `exec::handlers` EXPAND path. `oxdock-core` becomes the single
    owner of placeholder resolution (key classification, `env:` /
    `var:` / overrides / `TemplateCallResolver` dispatch, and
    `BoundTemplate` lowering) consumed by both `oxdock-core` and
    `oxdock-render`. `StreamingExpand` in `oxdock-process` shrinks
    to a pure delimiter/escape scanner plus buffered writer taking
    a raw placeholder resolver (`&str -> DiagnosticResult<String>`);
    `TemplateCallResolver` stays inside `oxdock-core` where call
    dispatch executes and cannot drive the pure writer. No prod
    edits in this slice; PR4-3 is the seam inversion itself (not
    `lookup` policy parameterization, which is rejected as
    throwaway API inside a function slated for eviction).
    PR4-3 scope (locked direction, no prod edits yet): add a
    pure-writer constructor/resolver hook on `StreamingExpand`
    taking a raw placeholder callback with no `overrides` / `env` /
    `vars` / `TemplateCallResolver` knowledge, migrate the
    `exec::handlers` EXPAND path and `oxdock_render::engine` onto
    the single `oxdock-core`-owned placeholder resolver backed by
    that hook, then delete `oxdock_process::expand::lookup` plus the
    legacy `overrides` / `env` / `vars` / `call_resolver` fields in
    PR4-4.
    Slice PR4-3 landed (committed as 4bfac1b2): seam inversion. New
    `oxdock_process::RawPlaceholderResolver` plus
    `StreamingExpand::writer` as the sole pure-writer entry point
    (dead `with_delimiters` / `with_raw_resolver` builders
    deleted); `TemplateDelimiters` enforces fixed two-byte sides
    (`[u8; 2]`, default `*b"{{"` / `*b"}}"`) with both flush sites
    borrowing the array. New single owner
    `oxdock_core::streaming_placeholder_resolver` (re-exported via
    `exec`) replicates the streaming `proc.expand.*` contract
    (overrides-first, `env:` / `$var` / call / bare-key shapes,
    `TemplateCallResolver` dispatch) so both
    `exec::handlers::replace` and
    `oxdock_render::engine::render_fragment` construct
    `StreamingExpand::writer` against it with zero behavior or
    diagnostic-key regressions; legacy `lookup` plus legacy fields
    stay until PR4-4 deletes them. Pins:
    `expand::raw_writer_resolves_through_callback_only` and
    `expand::raw_writer_honors_custom_delimiters`. Gates:
    `cargo test --workspace --tests --no-fail-fast` 2982/0 across
    69 suites, `cargo clippy --workspace --all-targets
    --all-features -- -D warnings` clean, `cargo fmt --check`
    clean, fuzz seed untouched.
    Slice PR4-4 landed (committed as 0981b485): legacy cutover. Deleted
    `oxdock_process::expand::lookup`, `resolve_key_path_strict`,
    `StreamingExpand::new`, `with_vars`, `with_call_resolver`,
    plus the legacy `overrides` / `env` / `vars` /
    `call_resolver` fields; `raw_resolver` is now required and
    `StreamingExpand::writer` is the sole constructor.
    `TemplateCallResolver` moved to
    `oxdock_core::exec::native` (re-exported via `exec`);
    `exec::handlers::replace` uses the core-owned resolver type.
    `oxdock_process::diagnostics::call_without_registry` hint
    updated off the deleted builder name (key unchanged).
    Policy pins migrated to `exec::native` via
    `streaming_placeholder_resolver` plus writer
    (`expand_streaming`, `shout_resolver`, 24 `streaming_*`
    tests); `resolve_placeholder_arg` edge coverage restored
    in-process (10 pins) and `expand::nested_braces` restored;
    dead `fn_writer` helper deleted. Follow-up (uncommitted):
    `cargo +nightly clippy` clean via test-only
    `exec::tests` `contains(&..to_string())` to `iter().any`
    rewrite (6 sites, zero behavior change). Gates:
    `cargo test --workspace --tests --no-fail-fast` 2982/0 across
    69 suites, `cargo clippy --workspace --all-targets
    --all-features -- -D warnings` clean (stable and nightly),
    `cargo fmt --check` clean, fuzz seed untouched.
    Escape-lowering owner (locked Option 1, core-only canonical):
    `oxdock-parser::template::push_unescaped_template_text` owns DSL
    string-literal escapes (`\n`, `\t`, `\r`, `\"`, `\\`, `\{{`); `exec::args` keeps a thin
    reader only. `oxdock-process::StreamingExpand` intentionally
    diverges: its chunked byte machine over configurable `[u8; 2]`
    delimiters only unescapes delimiters (`\\`, `\{{`) and keeps
    control escapes literal, pinned by
    `expand::file_template_control_escapes_stay_literal`, so file
    content (JSON, shell, regex) survives byte-identical. No second
    file-template primitive in the parser crate: the streaming
    state machine (`pending_escape`, `pending_escape_brace`) stays
    with its single caller. Slice landed (uncommitted): reviewer
    PASS with no SEV-1/2; callerless `unescape_template_text`
    wrapper dropped so `push_unescaped_template_text` is the sole
    public entry. Pins:
    `template::tests::unescape_template_text_covers_dsl_escapes`
    and `expand::tests::file_template_control_escapes_stay_literal`;
    neuter verified (breaking `\n` in the owner fails the parser
    pin; byte-clean restore green). Gates:
    `cargo test --workspace --tests --no-fail-fast` 2984/0 across
    69 suites, `cargo clippy --workspace --all-targets
    --all-features -- -D warnings` clean, `cargo fmt --check`
    clean.
    Slice PR4-5 landed (committed as cf272aad, locked Option 3 type-plus-reader):
    `type_binder::BoundTemplate` plus `BoundTemplatePart::{Lit, Placeholder}`
    with `lower_inline_template(text: &str)` single owner (segments via
    shared `TemplateSegments`, literals via parser
    `push_unescaped_template_text` once; placeholders keep only the
    trimmed `key`, no `raw`/`site` until a reader consumes them);
    `args::ExpandBoundTemplate` bundle plus `expand_bound_template`
    snapshot-pure reader (verbatim classify/resolve arms, no source
    re-scan, output pre-sized from `Lit` spans); `expand_string`
    rewired as thin lower-then-expand wrapper so all nine callers ride
    the bound path; deleted `args::push_escaped_text` thin reader. No
    `Env`/`Expr` split yet: placeholders stay raw keys for the
    follow-up lowering slice. Pins:
    `type_binder::tests::bound_template_lowering_splits_and_unescapes`
    and `args::tests::expand_bound_template_rides_lowered_parts`
    (`Ok` literal-unescape plus live `env:KEY` resolve, plus
    empty-placeholder key directly); neuter verified (raw-text
    lowering fails the split pin; byte-clean restore green). Gates:
    `cargo test --workspace --tests --no-fail-fast` 2986/0 across
    69 suites, `cargo clippy --workspace --all-targets --all-features
    -- -D warnings` clean, `cargo fmt --check` clean.
    Amend: review stripped speculative `raw`/`site` plus
    `LowerTemplateInput` (single `text: &str` cannot transpose);
    `DefSite` returns in the slice that supplies real coordinates.
    Output pre-sized from `Lit` spans; reader pin asserts the `Ok`
    path directly with no wrapper self-comparison. One
    `fuzz_parity` ENV-parity seed surfaced mid-gates (string accepts
    `LS-`, token rejects; parser-only, zero shared code with this
    diff), seed side-effect reverted, green on the clean re-run.
    Slice PR4-6 landed (committed as 50efff15, locked Option 1 Env-only split):
    `BoundTemplatePart::{Lit, Env, Expr}` replaces `Placeholder`;
    `lower_inline_template` classifies once via the shared parser
    `classify_placeholder_key` owner, routing `Env`/`ScriptEnv` to
    `Env { key, script_only }` with the key trimmed once at lowering
    and every remaining shape to `Expr { key }`. `expand_bound_template`
    reads `Env` directly (empty names bail with the legacy empty-env
    key; `script_only` reads the script map only, never the state
    fallback) and classifies only `Expr`; `Env`/`ScriptEnv` reaching
    `Expr` fails closed with the existing closure-missing key (a
    hand-built template bypassed lowering). Pins:
    `type_binder::tests::bound_template_lowering_splits_and_unescapes`
    (pre-split `Env`/`script_env:` with trim-once plus script-only
    flag, `Expr` remainder, empty `{{ }}` stays `Expr`, escaped and
    unclosed spans stay text) and
    `args::tests::expand_bound_template_rides_lowered_parts`
    (trimmed `env:` `Ok`, `env:` state-fallback vs `script_env:`
    isolation on a seeded key, empty-placeholder plus three empty-env
    key parities); neuter verified (untrimmed lowering fails the
    split pin; byte-clean restore green). Gates:
    `cargo test --workspace --tests --no-fail-fast` 2986/0 across
    69 suites, `cargo clippy --workspace --all-targets --all-features
    -- -D warnings` clean, `cargo fmt --check` clean. One
    `oxdock-fs` resolver flake surfaced mid-gates (bare-snapshot
    pending-anchor assertion under parallel load; zero shared code
    with this diff), green on the isolated re-run and the clean
    full re-run.
    Slice PR4-7 landed (committed as a298eb60, locked Option 1 precompute per-unit):
    `type_binder::SitedTemplate { site, source, template }` collected
    by a syntactic pass over the lowered tree (no liveness filter;
    infallible lowering keeps dead steps byte-identical) through the
    shared parser `walk_raw_strings` visitor; `BoundProgramData.templates`
    retained per unit into `RetainedClosure.templates` via the closure
    retention loop; `ExecState::bound_template` is the single retention
    reader. `StepCtx.site` stamps each dispatch (re-dispatches forward
    the parent site; synthetic contexts stamp unknown); `resolve_arg`
    plus `resolve_arg_state` funnel through the single
    `resolve_static_template` policy owner: unknown sites and
    uncompiled units re-lower via `expand_string`, compiled units
    read retention and fail closed with the new
    `dsl.eval.template_unbound_site` key on a miss. Parser-owned
    exhaustive `walk_boxed_kinds` (unsited payloads: `WithIo`,
    `BindRhs::Capture`) plus `walk_child_steps` (sited bodies) route
    collection and remote transfer collection with no wildcard, so a
    future wrapper or block shape fails compilation instead of
    mis-stamping sites; boxed payloads inherit the enclosing site
    while child steps keep theirs. Remote transfer declarations
    resolve body-step args under their declaring step's site
    (`TransferDecl.site` threaded through collection; new
    `resolve_arg_at` owner beside `resolve_arg` so the two share one
    match). Repeated `(site, source)` fragments dedupe to one entry.
    Expression-internal literals (`evaluate_expr`,
    `resolve_run_exec_argv`) stay on `expand_string` for the future
    `BoundExpr` slice. Pins:
    `tests::bound_templates_prefer_retention_over_relowering`
    (tampered retained literal serves end-to-end through `WRITE`),
    `tests::bound_template_miss_fails_closed_without_silent_fallback`
    (cleared table fails with the unbound key; unknown site falls
    back with the legacy empty-placeholder key),
    `tests::dead_assertion_needle_expands_without_retention_miss`
    (guarded assert needle pre-registers cleanly),
    `remote::remote_transfer_in_compound_body_resolves_declaring_site`
    (TIMEOUT-nested plus `[bool:false]`-guarded transfers resolve),
    `type_binder::collect_unit_templates_dedupes_repeated_source`;
    neuters verified (forced fallback fails the first two pins;
    wrapper-site stamping fails the remote pin; guarded skip fails
    the needle pin; byte-clean restores green).
    Amend (review, SEV-1/2): collection left the scope walk for a
    liveness-blind syntactic pass (dead needles and guarded transfers
    resolve without `step_live` filtering); `walk_child_kinds`
    misuse replaced by the two exhaustive visitors; repeats dedupe.
    `walk_wrapped` left untouched (out of reach: it threads check
    context, not just enumeration).
    Amend 2 (review, SEV-1/2): `walk_child_steps` recursion moved
    inside `collect_kind_templates` so `Box<StepKind> -> &[Step]`
    composes (`WithIo`/`Capture` over block kinds no longer drop
    nested bodies); `collect_step_templates` is now a one-line
    site-stamping wrapper. `walk_child_kinds` collapsed onto the two
    partition visitors (delegation, order-identical, table deleted).
    `BoundProgramData` doc fixed (binds/refs lexical, templates
    syntactic). New pin
    `type_binder::collect_unit_templates_descends_boxed_into_child_steps`
    (`WithIo` over `Timeout`: body under child site, duration under
    enclosing site); neuter verified (dropped child recursion fails
    it; byte-clean restore green). Also covered: expression-inline
    `Expr::Block` bodies (`LET $a = { ... }` runs via `block_value`
    under body sites) collected through `walk_step_exprs`.
    Gates: `cargo test --workspace --tests --no-fail-fast`
    2992/0 across 69 suites, `cargo clippy --workspace
    --all-targets --all-features -- -D warnings` clean,
    `cargo fmt --check` clean.
    Slice PR4-8 landed (committed as f610fcfb, locked Option 1 `BoundExpr` for
    inline `Expr`): `type_binder::BoundExpr` owns the live inline
    expression shapes (`Empty`, `Dollar { base, keys }`,
    `DollarQualified`, `Invalid { rest }`, `BareSigil { key }`,
    `Bare { key }`, `Call { module, name, args }`) bound once by the
    single `lower_placeholder(key) -> BoundTemplatePart` owner
    through one shared parser `classify_placeholder_key` call per
    key (`Env` / `ScriptEnv` map to `BoundTemplatePart::Env` at the
    same match, so `Env`-in-`Expr` is unrepresentable and no second
    scan exists; `$` paths split to base plus tail with malformed
    tails landing as `Invalid`; call args arrive pre-split;
    bare-sigil spellings keep their trimmed source; module-less
    `FUNC(...)` heads land as `Bare` with no arg split and no dead
    fields). `BoundTemplatePart::Expr { expr }` replaces `{ key }`.
    `args::expand_bound_template` matches `BoundExpr` directly: zero
    `classify_placeholder_key` / `parse_var_path` /
    `split_placeholder_args` remain in the static reader, with no
    `split_first` fallback and no string reconstruction (base plus
    keys read directly, one bare-sigil wording owner), while
    diagnostics stay byte-identical (empty-placeholder, invalid-key,
    bare-sigil, missing-key with env hint, module-less call sharing
    the missing-key single diagnostic). Scope/unit identity threads
    as one bundle: new `type_binder::ScopeViewId` `{ unit, site }`
    (the pair already addresses scope: same site plus same text
    means the same static scope, so a future slot slice resolves
    through this view with no new fields);
    `ExecState::bound_template` plus `eval_template_unbound_site`
    take `&ScopeViewId`. Pins:
    `type_binder::lower_placeholder_covers_every_shape` (direct
    `BoundTemplatePart` asserts across `Env`, `ScriptEnv`,
    `Dollar`, `DollarQualified`, `Invalid`, `BareSigil` x3,
    `Bare`, `Empty`, pre-split `STD::PING($x, "hi")`, and bare
    `MISSING()`) and
    `tests::bound_expr_serves_retention_over_reclassification`
    (tampered `Dollar` to `Bare` fails with the missing-key
    diagnostic; re-classification would render "hi world"); neuters
    verified (wrong-base forcing fails the shape pin,
    silent-`Bare` rendering fails the retention pin; byte-clean
    restores green). Call-arg `TemplateArg` classification
    (`resolve_template_call_arg`) stays for the future external-file
    slice. Amend (review, SEV-2): double classification collapsed
    onto the single `lower_placeholder` owner (`MisroutedEnv`
    deleted); `Call` / `ConstRef` / `KeyPath` / `Var` dead fields
    and reconstruction deleted (`Bare` / `BareSigil` carry the
    source once); `Dollar` split to base plus keys at bind time.
    Gates: `cargo test --workspace --tests --no-fail-fast`
    2994/0 across 69 suites, `cargo clippy --workspace
    --all-targets --all-features -- -D warnings` clean,
    `cargo fmt --check` clean (re-verified after the amend and the
    zero-clone `into_iter` cleanup).
    Slice PR4-9 landed (committed as a0c5a54e, locked Option 1 binder-share
    preserve-keys): `native::streaming_placeholder_resolver` now
    matches once on `type_binder::lower_placeholder(key)` (single
    binder; zero `classify_placeholder_key` / `parse_var_path` /
    `split_placeholder_args` / `split_var_path` remain in the
    streaming path by grep, doc mentions only). Call args arrive
    pre-split from the binder; the reader never re-splits.
    `proc.expand.*` parity byte-identical by construction:
    `Env { script_only: true }` rejects (`script_env:` stays
    invalid, empty stays `undefined_env_var`); `Env`
    miss errors (never reads empty on this path);
    `Dollar { base, keys }` reuses the binder split with the
    streaming traverse plus `ScriptSuggest` hints;
    `DollarQualified` / `Invalid` stay `invalid_placeholder_format`;
    `BareSigil` / `Bare` keep the identifier gate
    (`missing_step_override` vs `invalid_placeholder_format`), so
    module-less `FUNC()` heads (binder `Bare`, no arg split) fail as
    invalid; the unreachable `Lit` arm fails closed. Positional
    bundle collapsed: new `native::StreamingResolveInput`
    `{ overrides, env, vars, calls }` (all fields live-read),
    re-exported via `exec` with public callers on both sides
    (`handlers::replace`, `oxdock-render::engine`). Pin:
    `native::streaming_resolver_rides_lower_placeholder` (env-miss
    key, `script_env:` rejection plus empty bail, pre-split
    `T::SHOUT($who)`, `BareSigil` / `Invalid` / bare-head parity);
    neuter verified (reading env on `script_only` fails the pin;
    byte-clean restore green). Known narrow convergence:
    malformed bare-`$` tails with empty segments (e.g. `{{ $a. }}`)
    now fail as `invalid_placeholder_format` via the binder's
    `Invalid` instead of the old traverse `key_path_*` error (still
    fail-closed `proc.expand.*`, no prior pin covered it).
    `ScopeViewId` threading deferred to the evaluator /
    `BoundStep::Expand` slice where a live reader consumes both
    fields. Gates: `cargo test --workspace --tests --no-fail-fast`
    2995/0 across 69 suites, `cargo clippy --workspace
    --all-targets --all-features -- -D warnings` clean,
    `cargo fmt --check` clean, `cargo deny check` green
    (advisories ok, bans ok, licenses ok, sources ok).
    Slice PR4-10 landed (committed as b1329f60): single streaming traversal
    owner. New `oxdock_process::TraverseTemplateInput`
    `{ root, base, keys }` bundle plus `traverse_template_path`
    in `expand.rs` (exported via `lib.rs`): the parser
    `Value::traverse_key_path` walk plus the four-shape
    `proc.expand.*` key-path mapping live once. Both streaming
    call sites ride it: `resolve_value_path` (call-arg `$var.path`
    tails, guards stay local) and
    `native::streaming_placeholder_resolver` `Dollar { base, keys }`
    tails (miss/suggest gating stays local). No behavior change
    (identical keys and messages; `format_value_for_string` was
    already shared). Pins: the existing traverse pins execute the
    moved owner end to end
    (`streaming_missing_key_in_map_errors`,
    `streaming_out_of_bounds_index_errors`,
    `streaming_type_mismatch_navigation_errors` for the
    placeholder tail, `streaming_call_with_var_arg` plus the
    `expand` suite for the call-arg tail); neuter verified
    (forced early error in the owner fails all three traverse
    pins; byte-clean restore green). Amend (review): the owner
    borrows (`DiagnosticResult<&Value>`, zero copy) instead of
    cloning: `resolve_value_path` clones at its owned boundary
    while the placeholder tail formats the borrow directly.
    Gates: `cargo test --workspace
    --tests --no-fail-fast` 2995/0 across 69 suites, `cargo clippy
    --workspace --all-targets --all-features -- -D warnings` clean,
    `cargo fmt --check` clean, `cargo deny check` green
    (advisories ok, bans ok, licenses ok, sources ok).
    Slice PR4-11 landed (committed as 0709e34d): guard-twin deletion in
    `remote.rs`. The `statically_false_guard` disjunct in `visit_step`
    was subsumed by `step.guard.is_some()` (a `Some` guard already
    marks the subtree conditional; `None` guards made the call
    false), so the call is deleted and the now-callerless local
    `statically_false_guard` owner plus its inner `Guard` /
    `GuardExpr` import go with it. `oxdock_parser::guard_satisfiable`
    is the single remaining guard-liveness owner (used in
    `closure.rs`, `import.rs`, `static_check.rs`, `type_binder.rs`).
    No behavior change by propositional subsumption. Pins: the
    edited walk executes end to end through the existing remote
    transfer pins
    (`remote_transfer_in_compound_body_resolves_declaring_site`
    plus the full `remote` integration suite, 20 green); full
    workspace suite green proves no other reader depended on the
    twin. Neuter note: re-adding the disjunct is green by
    construction (subsumed), so safety rests on the implication
    plus the suite, not on a failing pin. Gates: `cargo test
    --workspace --tests --no-fail-fast` 2995/0 across 69 suites,
    `cargo clippy --workspace --all-targets --all-features
    -- -D warnings` clean, `cargo fmt --check` clean, `cargo deny
    check` green (advisories ok, bans ok, licenses ok, sources ok).
    Slice PR4-12 landed (committed as 158b0119): single call-arg walker owner.
    New `oxdock_process::CallArgResolveInput`
    `{ src, vars, const_resolver, on_bare }` bundle (plus
    `ConstArgResolver` / `BareArgError` policy aliases) with
    `resolve_placeholder_arg` as the single grammar, depth-budget,
    and map/list recursion owner for both expansion paths. The
    inline wrapper in `args.rs` supplies only its two policies
    (live-`CONST` resolution plus the shared descend owner, and the
    `dsl.eval.const_arg_bare_sigil` bare-leaf error), deleting the
    restated map/list/DollarQualified/bare arms; the streaming arm
    in `native.rs` supplies `None` plus the
    `proc.expand.call_arg_invalid` bare-leaf error. No behavior
    change: traversal, depth limit, and map/list shapes are byte
    identical; only the policy callbacks differ, preserving each
    path's keys. Pins: existing nested-`CONST` integration pins
    execute the inline policies end to end
    (`const_qualified_keypath_nested_template_args_resolve` plus the
    `const.rs` suite); new
    `expand_bound_template_bare_call_arg_fails_with_dsl_key` pins
    the inline bare key and new
    `streaming_call_arg_nested_const_and_bare_stay_invalid` pins
    both streaming rejections. Neuters verified (forcing `None` in
    the inline wrapper fails the nested-const integration pin;
    forcing the streaming bare error in the wrapper fails the new
    dsl-key pin; byte-clean restores green). Amend (review):
    `BareArgError` returns the bare `Diagnostic` instead of a
    `Result`, so an error-only policy cannot typecheck an `Ok`
    value through; call sites drop the `Err` wrap and the walker
    applies it. Neuter re-verified under the narrowed signature.
    Gates: `cargo test
    --workspace --tests --no-fail-fast` 2997/0 across 69 suites,
    `cargo clippy --workspace --all-targets --all-features
    -- -D warnings` clean, `cargo fmt --check` clean, `cargo deny
    check` green (advisories ok, bans ok, licenses ok, sources ok).
    Slice PR4-13 landed (committed as 6cb79f46, locked Option 1 static+runtime
    walker): parser-owned `oxdock_parser::template::CallArgFolder`
    trait plus `walk_call_arg` as the single grammar, depth-budget,
    and map/list recursion owner for all three call-arg readers.
    The trait carries leaf policies (`dollar`, `dollar_qualified`,
    `string`, `scalar`, `map`, `list`) plus per-caller error
    factories (`depth_overflow`, `empty_var`, `invalid`, `bare`,
    `map_entry_invalid`, `map_duplicate`); string-literal and
    map-key parse failures propagate their parser diagnostics
    directly (identical keys). Deleted both local recursion twins:
    `resolve_call_map` / `resolve_call_list` in `oxdock-process`
    and `infer_template_map` / `infer_template_list` in
    `oxdock-core`; the runtime folder preserves `$var.path`
    check order (root lookup, then nested-call tail scan, then the
    shared traverse owner) and the static folder preserves tag
    combining (`MapOf` / `ListOf` vs bare, `Void` rejection).
    Pins: parser `walk_call_arg_delegates_nested_failures_to_folder`
    (nested dup delegates, nested `$` folds with full path),
    process
    `placeholder_arg_nested_map_duplicate_keeps_proc_key`, core
    static `infer_template_arg_nested_map_duplicate_keeps_check_key`
    (same nested shape, `proc.expand` vs `dsl.check` keys). Neuter
    verified (dropping the walker duplicate check fails all three
    pins; byte-clean restore green). Amend (review): deleted the
    dead `literal_depth` parameter from `infer_template_arg` (the
    walker owns literal depth internally; both call sites plus the
    new pin updated); `walk_call_arg_at` trims on entry at every
    level so nested `invalid` / `bare` / `dollar_qualified`
    payloads carry canonical spellings, pinned by padded
    top-level and nested invalid assertions in the parser pin.
    Neuters re-verified under the narrowed tree (trim removal fails
    the parser pin; duplicate-check removal fails all three pins;
    byte-clean restores green). Gates: `cargo test
    --workspace --tests --no-fail-fast` 3000/0 across 69 suites,
    `cargo clippy --workspace --all-targets --all-features
    -- -D warnings` clean, `cargo fmt --check` clean, `cargo deny
    check` green (advisories ok, bans ok, licenses ok, sources ok).
    Slice PR4-14 landed (committed as ec5a51ec, single call-arg vector owner):
    new `oxdock_process::CallArgVecInput` bundle
    (`arg_srcs`, `vars`, `const_resolver`, `on_bare`) plus
    `resolve_call_arg_vec` as the single pre-split call-arg vector
    owner for both expansion paths. The inline `BoundExpr::Call`
    arm in `args.rs` and the streaming `BoundExpr::Call` arm in
    `native.rs` ride it with their existing policies (live-`CONST`
    plus the `dsl.eval` bare key vs `None` plus the `proc.expand`
    bare key), so arity, order, and per-element errors agree by
    construction while each path keeps its keys. Deleted the
    single-use `args::resolve_template_call_arg` wrapper (its two
    policies move to the vector call site). Amend (review):
    collapsed the single-element surface into the vector owner:
    `CallArgResolveInput` plus `resolve_placeholder_arg` deleted
    (both re-exports removed from `oxdock-process::lib`), one
    `RuntimeCallArg` folder instance serves the whole slice via
    `walk_call_arg` per source, and the `expand::tests::arg`
    probe rides the vector owner with a one-element slice; the pin
    now asserts `resolved[2]` (`{k: 1}`), quotes element 0 so the
    error case reaches element 1, and uses a distinct
    `test.on_bare` key plus `bare:bare_nope` message proving
    `on_bare` dispatch. Neuters verified (skipping the first
    source fails the new pin plus the existing streaming nested
    pin; bypassing `on_bare` fails the new pin; byte-clean
    restores green). Gates: `cargo test --workspace --tests
    --no-fail-fast` 3001/0 across 69 suites, `cargo clippy
    --workspace --all-targets --all-features -- -D warnings` clean,
    `cargo fmt --check` clean, `cargo deny check` green
    (advisories ok, bans ok, licenses ok, sources ok).
    Slice PR4-15 landed (committed as 94e817e0, single split per
    static call check): new `oxdock_parser::template::call_arg_vars`
    per-arg var owner (single-arg `collect_call_arg_vars` wrapper);
    `placeholder_vars` whole-key call loop delegates to it, so the
    two can never diverge on arg boundaries. Static
    `check_template_env` call arm splits `call.args_raw` once and
    checks vars per pre-split arg via the new owner, then
    `check_template_call` takes the `&[String]` slice (its internal
    `split_placeholder_args` twin deleted). Vars still gate before
    the callee; arity, inference, and allowed-values read the same
    slice; Dollar/Bare arms untouched (no `BoundExpr::Invalid`
    merge, keys preserved). Pins: parser
    `placeholder_vars_cover_keys_calls_and_bad_paths` gains per-arg
    shapes plus whole-equals-per-arg-concat agreement; new static
    `template_call_checks_nested_vars_before_unknown_callee`
    (`{{ NOPE::F(bare) }}` fails with `dsl.check.bare_sigil`,
    not placeholder-unknown). Neuters verified (var-loop deletion
    fails the precedence pin; breaking parser delegation fails the
    parser pin while the static pin still rides the per-arg owner;
    empty args slice fails `returns_gate_covers_std_builtins`;
    byte-clean restores green). Gates: `cargo test --workspace
    --tests --no-fail-fast` 3002/0 across 69 suites, `cargo clippy
    --workspace --all-targets --all-features -- -D warnings` clean,
    `cargo fmt --check` clean, `cargo deny check` green
    (advisories ok, bans ok, licenses ok, sources ok).
    Slice PR4-16 landed (committed as 78991c53, single Dollar parse): the static
    `Dollar` arm consumes the bound `rest` directly through one
    `parse_var_path` pass (`None` fails with the empty-var key,
    `Some(path)` checks once through the shared template-var owner
    as `TemplateVar::Path`). No second whole-key
    `classify_placeholder_key` scan on `$` placeholders (the
    pre-amend `placeholder_vars(key)` call re-classified from
    scratch), no singleton-vector sentinel, no whitespace-equivalence
    lemma. `placeholder_vars(key)` survives only in the `Bare` arm;
    keys preserved (`dsl.check` empty-var for malformed, `Invalid`
    arm untouched). Amend (review, SEV-2): the as-landed shape kept
    the wrong half (discarded `rest`, re-scanned the whole key);
    the amended shape keeps `rest` and matches it directly,
    aligning with `type_binder::lower_placeholder` and
    `walk_call_arg_at`. Pin: static
    `template_dollar_malformed_fails_closed_without_reparse` covers
    both branches (`{{ $ }}`, `{{ $a. }}`, `{{ $.a }}` fail with the
    empty-var key; valid-syntax `{{ $missing }}` delegates to the
    var owner with the undefined-var key). Neuter verified
    (short-circuiting the `Some` branch past the var owner fails the
    `$missing` assert; gate deletion fails the malformed asserts;
    byte-clean restores green). Gates: `cargo test --workspace
    --tests --no-fail-fast` 3003/0 across 69 suites, `cargo clippy
    --workspace --all-targets --all-features -- -D warnings` clean,
    `cargo fmt --check` clean, `cargo deny check` green (advisories
    ok, bans ok, licenses ok, sources ok).
    Slice PR4-17 landed (committed as 55a2ea2f, single classification per Bare
    key): the static `Bare` arm consumes the bound `bare` directly
    through one `check_template_var(&TemplateVar::Bare(..))` call
    (no second whole-key `classify_placeholder_key` scan via
    `placeholder_vars(key)`, no singleton-vector loop). The top
    match already classified the key, so the re-scan could only
    restate the same single `Bare` var. `placeholder_vars` import
    dropped from `static_check` (its only production caller gone;
    the parser owner plus its pins survive); the stale
    `check_template_var` expect now names template-var paths, not
    the extractor. Keys preserved (bare-identifier still
    bare-sigil, non-identifier `{{ my-key }}` still undefined-var
    through the var owner). Pin: new static
    `template_bare_uses_bound_key_without_rescan` covers both
    (`{{ mykey }}` fails with the bare-sigil key,
    `{{ my-key }}` fails with the undefined-var key). Neuter
    verified (skipping the Bare check lets `my-key` pass silently
    and fails the pin; byte-clean restore green). Gates:
    `cargo test --workspace --tests --no-fail-fast` 3004/0 across
    69 suites, `cargo clippy --workspace --all-targets
    --all-features -- -D warnings` clean, `cargo fmt --check`
    clean, `cargo deny check` green (advisories ok, bans ok,
    licenses ok, sources ok).
    Slice PR4-18 landed (committed as 469260b3, dead whole-key extractor
    deleted): `oxdock_parser::template::placeholder_vars` deleted
    (zero production callers after PR4-16/17; its whole-key
    `classify` plus `split_placeholder_args` call loop survived
    only in tests). `call_arg_vars` docs no longer name the
    deleted delegator. Pins migrated onto the surviving owners,
    no coverage lost: `call_arg_vars_cover_args_and_bad_paths`
    (renamed) asserts `parse_var_path` directly (`Some` for `x`
    and `a.b.c`, `None` for empty/`a.`/`.a`, the owner both the
    static `Dollar` arm and binder lowering ride),
    `classify_placeholder_key("key")` as `Var` (the arm
    `lower_placeholder` rides for `BareSigil` rejection), and the
    per-arg owner (`$a`, `$a.b.c` multi-segment, nested-map
    `$b`, bare `bare` as `Var`, empty string/qualified/invalid).
    Dropped only the deleted contract (env/empty whole-key
    emptiness, whole-call concat agreement that pinned the
    deleted delegation). Neuter verified (lifting the
    `parse_var_path` emptiness gate fails the migrated pin;
    byte-clean restore green). Gates: `cargo test --workspace
    --tests --no-fail-fast` 3004/0 across 69 suites, `cargo clippy
    --workspace --all-targets --all-features -- -D warnings` clean,
    `cargo fmt --check` clean, `cargo deny check` green
    (advisories ok, bans ok, licenses ok, sources ok).

## 6b. BoundStep executor spine (Slice B1: Echo first)

Direction lock (Option 1, executor spine first; design confirmed
before coding):

* Rejected Option 2 (static rides binder with key change):
  PR4-15..PR4-18 already eliminated every double classification,
  double arg split, and dead extractor in `check_template_env`;
  churning a pinned `dsl.check.*` key buys marginal dedup at the
  cost of a breaking diagnostic-contract change.
* Rejected Option 3 (`BoundStep::Expand` external binding): building
  external `.tmpl` binding against `ScopeViewId` before the
  `BoundProgram` / `BoundStep` execution spine exists puts the
  feature ahead of its host container. Land the executor spine
  first; `BoundStep::Expand` slots into it cleanly afterward.
* Rejected Option 4 (`resolve_arg_state` twin collapse): low-leverage
  local cleanup; unblocks nothing in the `BoundStep` cutover and
  rides as a filler slice later if still live after `BoundStep`
  lands.

Confirmed lock points:

1. Per-unit `steps: Vec<BoundStep>` on `BoundProgramData`. No
   multi-unit `BoundProgram` wrapper before cross-unit bound
   dispatch exists.
2. Flipping `run_steps_with_manager` in B1-b, with a hard invariant:
   no silent fallback to raw `execute_steps` on the compiled path.
   Either consume the retained entry-unit `BoundProgramData.steps`
   with a fail-closed error if missing, or thread the bound steps
   directly from compilation.
3. Two-sub-slice split (B1-a / B1-b): extract the per-step driver in
   B1-a behind a named step-view bundle (zero positional bool/usize
   soup, zero behavior change); land `BoundStep` plus Echo plus
   `execute_bound_program` plus the `dsl.eval.bound_legacy_echo`
   fail-closed guard plus the `run_steps_with_manager` cutover in
   B1-b.

Mandatory adjustments (locked before B1-a coding):

1. `LoweredStep::Block` parity verified before flattening:
   `lower_blocks` (`closure.rs`) emits `Block { guard: None, .. }`
   always (guard lives only on synthetic trees); leaves carry
   zeroed `scope_enter`/`scope_exit` with nesting in `Block` nodes,
   while the raw `execute_steps_inner` (`steps.rs`) dispatches scope
   purely through `step.scope_enter`/`scope_exit` markers plus
   `guard_option_allows`. `BoundProgramData.steps` must stay 1:1
   with the exact top-level `Step` slice the raw loop executes. If
   `Block` is a purely compile-time wrapper around already-flat
   steps, recursing inline is sound; if `Block` ever carries its own
   guard or runtime control-flow boundary the raw loop dispatches
   as a compound `Step`, it stays `BoundStep::Legacy(Step)` until
   compound steps migrate.
2. Arg carrier named `BoundArg` / `BoundArgPart` (not
   `BoundEchoArg` / `BoundEchoPart`): the three variants
   (`Template(BoundTemplate)`, `Parts(Vec<BoundArgPart>)`,
   `Expr(Expr)`) mirror `oxdock_parser::Arg` / `ArgPart` with zero
   speculative fields, so B2 (`Env`, `Set`, `Run`, ...) reuses the
   carrier without churning `type_binder.rs`.

Remaining B1-a / B1-b invariants:

* `BoundEcho` carries only fields actually read by the
  driver/dispatch (`site`, `guard`, `scope_enter`, `scope_exit`,
  `arg`).
* `BoundArg` evaluation rides `expand_bound_template`,
  `evaluate_expr`, and `format_value_for_string` directly (no
  retention lookup, no re-lowering fallback, byte-identical
  diagnostic keys and formatting to `resolve_arg_at`).
* `BoundStep::Legacy(step)` holding `StepKind::Echo` fails closed
  with `dsl.eval.bound_legacy_echo` at top-level bound dispatch
  (nested compound bodies stay raw until compound `BoundStep`
  migration).
* Both sub-slices land with pins, neuters, and completed
  full-workspace gates (`cargo test --workspace --tests
  --no-fail-fast`, `cargo clippy --workspace --all-targets
  --all-features -- -D warnings`, `cargo fmt --check`,
  `cargo deny check`) before audit.

Slice B1-a landed (committed as 50cb3605, per-step driver extraction, zero
behavior change, amended per review to a step-agnostic dispatch
boundary): the `execute_steps_inner` loop body moves into the
`drive_step` owner behind private `StepView` (site plus guard plus
scope-enter plus scope-exit plus idx plus generation plus
`sync_env_needles` flag plus raw slice) and `DriveStep`
(state plus process plus view plus `dispatch` plus `wrap_err`
policies) bundles. The raw loop supplies
`execute_single_step_with_generation` as `dispatch` and
`step_error` as `wrap_err` over the shared slice, so keeper
expiry and needle sync keep slice identity; the bound loop
supplies its own policies over the same 1:1 slice with no driver
rewrite (amend: the `Option` is gone, both loops pass the plain
slice). Suite green is the pin (no new
behavior to pin; every existing execution path rides the moved
owner). Neuter note: the move is verbatim, so inversion is
structural (restore/expiry reordered past the `?` diverges
observably on failing steps with pending scope exits). Gates:
`cargo test --workspace --tests --no-fail-fast` 3004/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok).

Slice B1-b landed (committed as bdcae61e, Echo bound end to end): new
`type_binder::BoundStep::{Echo(BoundEcho), Legacy(Step)}`,
`BoundEcho{ site, guard, scope_enter, scope_exit, arg }`,
`BoundArg::{Template(BoundTemplate), Parts(Vec<BoundArgPart>),
Expr(Expr)}` mirroring `oxdock_parser::Arg` / `ArgPart` with zero
speculative fields, plus `lower_bound_arg` /
`lower_bound_steps` single lowering owners.
`BindProgramInput` gains `top_steps: &[Step]` and
`BoundProgramData` gains `steps: Vec<BoundStep>` (one entry per
input step in order). Deviation from the draft (recurse `Block`
bodies inline): the walk binds from the raw top-level slice
directly, so the bound sequence is 1:1 with the executed slice by
construction with byte-identical scope markers; the folded `Block`
tree stays the scope walk's input alone and no marker
reconstruction exists to drift. `Block` parity verified
(`lower_blocks` emits `guard: None` always). `compile_closure`
passes entry steps for `ENTRY` and loaded file steps per file unit;
`RetainedClosure` gains per-unit `steps` with the same
`retention_key` loop. `args::resolve_bound_arg` mirrors
`resolve_arg_at` over the embed (no retention lookup, no
re-lower; `expand_bound_template`, `evaluate_expr`,
`format_value_for_string` directly, byte-identical keys).
`steps.rs` gains `BoundProgramArgs`, `execute_bound_program`
(outer alloc plus teardown plus cleanup mirroring `execute_steps`),
and `execute_bound_inner` driving each bound step through the
shared `drive_step` (`Echo` skips needle sync via
`sync_env_needles: false` but keeps keeper expiry parity through
the shared 1:1 slice; `Legacy` reuses the raw needle rule and
embedded-clone dispatch; `Legacy(Echo)` fails
closed with the new `dsl.eval.bound_legacy_echo` key inside
dispatch so positions wrap). Amend (review): the as-landed
`steps: None` on `Echo` silently disabled keeper expiry, so the
`Option` is gone: `StepView.steps` is the plain slice again and
both arms pass the shared slice. The end-of-pipeline reap tail moves
verbatim into the shared `reap_pipeline_end` owner ridden by both
inners. `finish_run` flips to the bound loop, reading retained
entry-unit steps through an `Arc` clone and failing closed with
`dsl.eval.closure_missing` when absent; no raw fallback on the
compiled path. Raw `Echo` arm retained for raw-loop callers;
direct `execute_steps` callers (tests, MCP synthetics, nested
bodies, imports) keep the raw path. Pins:
`bound_echo_serves_embedded_template` (tampered retained literal
serves end to end through `execute_bound_program`; neuter:
empty-message dispatch fails it) and
`bound_legacy_echo_fails_closed` (hand-built `Legacy(Echo)`
asserts the new key; neuter: routing to raw dispatch fails the
pin); byte-clean restores verified. Gates:
`cargo test --workspace --tests --no-fail-fast` 3006/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok).

Slice B2 landed (committed as 7686fffb, Env bound end to end): new
`type_binder::BoundEnv{ site, guard, scope_enter, scope_exit, key,
value: BoundArg }` reusing the `BoundArg` carrier with zero new
speculative fields, plus `BoundStep::Env(BoundEnv)` beside `Echo`.
`lower_bound_steps` lowers `StepKind::Env` (key verbatim, value via
`lower_bound_arg`); every other unmigrated kind still clones into
`Legacy`. `steps.rs` gains the `BoundStep::Env` arm through the
shared `drive_step` over the same 1:1 slice (`sync_env_needles:
true`, matching the raw Env/InheritEnv/IsolatedInheritEnv rule, so
needle sync plus keeper expiry both ride the shared slice;
dispatch resolves the embedded value via `resolve_bound_arg` and
calls `handlers::env` directly, byte-identical keys). `Legacy(Env)`
fails closed with the new `dsl.eval.bound_legacy_env` key inside
dispatch beside the existing `Legacy(Echo)` gate, so positions wrap.
Raw `Env` arm retained for raw-loop callers; nested bodies, MCP
synthetics, and imports keep the raw path. Pins:
`bound_env_serves_embedded_template` (tampered retained literal
serves end to end through `execute_bound_program` with the key
carried verbatim; neuter: empty-value dispatch fails it) and
`bound_legacy_env_fails_closed` (hand-built `Legacy(Env)` asserts
the new key; neuter: deleting the gate fails the pin); byte-clean
restores verified (md5 match). Gates:
`cargo test --workspace --tests --no-fail-fast` 3008/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok).
Reshaped by B3 before any commit: the per-variant `BoundEnv`
struct and `BoundStep::Env(BoundEnv)` type above are deleted
in-tree by the B3 header lift (`BoundStepKind::Env { key, value }`
payload under the lifted header). The behavior, pins, and neuters
above survive verbatim under the new shape; B3 below documents
the final tree. B2 and B3 share one commit (7686fffb), stamped here on closeout.

Legacy burn-down (locked direction): `BoundStepKind::Legacy` is
temporary migration scaffolding, not a permanent kind. It exists so
`finish_run` runs through `execute_bound_program` today while leaf
families migrate one slice at a time, instead of one big-bang PR
rewriting every `StepKind` family at once. The rule is deletion,
not parity: once the last `StepKind` family migrates, the `Legacy`
arm, every `eval_bound_legacy_*` guard plus its key, and the
`Legacy(StepKind)` wrap are deleted completely, leaving zero raw
fallback inside the bound program and zero duplicate dispatch
paths. No new permanent feature may ride `Legacy`; every leaf slice
moves one family out of it with its pins and neuters. Remaining
leaf families migrate in small grouped slices (most are 5-15 lines
each under the header-lifted shape); compound bodies (`IF`/`FOR`/
`Block`/`FUNC`/imports) migrate last.

Slice B3 landed (committed as 7686fffb, header lift plus Run bound end to
end): `BoundStep` is now the lifted-header struct
(`site`/`guard`/`scope_enter`/`scope_exit` plain fields, populated
once in `lower_bound_steps`) plus the `BoundStepKind` payload enum
(`Echo(BoundArg)`, `Env { key, value }`, `Run(BoundArg)`,
`Legacy(StepKind)`). The per-variant `BoundEcho`/`BoundEnv`/`BoundRun`
structs and the four `site()`/`guard()`/`scope_*()` accessors are
deleted: no header repetition on any future slice. `Legacy` wraps
`StepKind`, not a whole cloned `Step` (the header already carries
the coordinates). `sync_env_needles()` stays as the single
needle-rule owner on `BoundStep`; the bound loop makes one
`drive_step` call per iteration over one header-built `StepView`
and one `StepCtx`, with the kind match holding only handler
sequences inside `dispatch` (plus a `StepCtx` destructure for the
`Legacy` raw re-dispatch), so new leaves add 3-5 lines and never
another `drive_step`, `wrap_err`, view, or context assembly.
Amend (review): the as-landed four `drive_step` plus three
`StepCtx` copies are collapsed to one of each; the three 20-line
`eval_bound_legacy_*` bodies are collapsed onto the single
`eval_bound_legacy_kind(key, kind, step)` owner with one-line
delegators (messages byte-identical); the dead `StepKind::Env`
match is dropped from the `Legacy` needle arm (it fails closed in
dispatch before sync is reachable). The three
`eval_bound_legacy_*` constructors take
`&BoundStep` for the header site instead of `&Step`. `Run`
dispatch rides `resolve_bound_arg` plus the existing
`expand_dsl_vars` post-pass, byte-identical to raw dispatch
(`sync_env_needles: false`); `Legacy(Run)` fails closed with the
new `dsl.eval.bound_legacy_run` key. `args::resolve_bound_arg`
doc drops the Echo-only wording (every `Arg`-carrying leaf rides
it). Pins: `bound_run_serves_embedded_template` (tampered retained
literal records end to end through the mock manager; neuter:
empty-command dispatch fails it) and `bound_legacy_run_fails_closed`
(hand-built `Legacy(Run)` asserts the new key; neuter: deleting the
gate fails the pin); byte-clean restores verified. All six bound
pins (Echo/Env/Run plus three fail-closed gates) re-verified green
under the reshaped tree. Gates:
`cargo test --workspace --tests --no-fail-fast` 3010/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok).

Slice B4 landed (committed as 360ad9c2, Workdir plus Mkdir bound end to end):
first grouped-leaf slice under the header-lifted shape, two
single-`Arg` path leaves needing only the existing `resolve_bound_arg`
(no new arg resolvers). `BoundStepKind` gains `Workdir(BoundArg)` and
`Mkdir(BoundArg)`; `lower_bound_steps` lowers both; `sync_env_needles`
lists both under `false` beside Echo/Run; dispatch resolves the embed
and calls `handlers::workdir` / `handlers::mkdir` byte-identical to the
raw arms (no `expand_dsl_vars` post-pass on either raw path);
`Legacy(Workdir)` / `Legacy(Mkdir)` fail closed with the new
`dsl.eval.bound_legacy_workdir` / `dsl.eval.bound_legacy_mkdir` keys via
one-line `eval_bound_legacy_kind` delegators. Each arm holds only its
3-line handler sequence inside the single `dispatch`; the three
pre-existing pin `find_map` arms widen their `None` unions with the new
variants (exhaustiveness, no wildcards). Pins:
`bound_workdir_serves_embedded_template` (whole-embed replacement with
a single-lit `BoundTemplate`, literal `MKDIR` pre-creates the tampered
dir, post-assert on `state.cwd`; neuter: empty-path dispatch fails it)
and `bound_mkdir_serves_embedded_template` (whole-embed replacement,
trailing raw-`Legacy` `REMOVE --recursive` against the literal tampered
path is the check: it errors unless the bound `MKDIR` created that
directory; neuter: wrong-dir dispatch fails it). Mid-slice correction
disclosed: the first mkdir pin observed via `WRITE` (then via trailing
`WORKDIR`) and both neuters stayed green because MockFs `resolve_*`
never checks existence (`write_file` auto-creates, workdir is pure path
math); the pin was not load-bearing and was redesigned around
`REMOVE --recursive`, which errors on a missing directory
(`mock_remove_no_dir`). Fail-closed pins `bound_legacy_workdir` /
`bound_legacy_mkdir` assert the new keys (single-step scripts: a
two-step script trips the length-divergence gate before the legacy
gate; neuters: swapped keys fail the pins); byte-clean restores
verified (md5 match, `cp` restore, never `git checkout`). Ten bound pins
green. Gates:
`cargo test --workspace --tests --no-fail-fast` 3014/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok).

Review follow-ups (same uncommitted tree, no behavior change): test
`find_map` probes use `if let` instead of exhaustive `None` unions (no
more O(N) test edits per grouped slice; production matches stay
exhaustive without wildcards); the workdir pin tampers
`template.parts[0]` in place Echo-style (verifying the lowered
`[Lit, Expr]` shape) with the comment corrected (MockFs workdir is pure
path math; load-bearingness rides the `state.cwd` post-assert, literal
`MKDIR` kept for real-filesystem parity); the `BoundStepKind` doc
comment speaks generically about migrated shapes. Workdir neuter
re-verified fail-then-byte-clean-restore after the rewrite.

Slice B5 landed (committed as 360ad9c2, Exit plus Sleep bound end to end):
scalar-converting leaf pair sharing one theme (new bound resolvers
instead of restated sequences at dispatch). `args.rs` gains
`resolve_bound_arg_as_int` (same `eval_int_arg_resolve` /
`eval_expected_int` owners as the raw twin) and
`resolve_bound_arg_as_duration` (same parser `parse_duration` owner);
raw twins untouched for raw-loop callers. `BoundStepKind` gains
`Exit(BoundArg)` and `Sleep { duration: BoundArg }` (mirroring the
`StepKind` shapes: tuple versus struct); `lower_bound_steps` lowers
both; `sync_env_needles` lists both under `false`; dispatch resolves
via the new twins and calls `handlers::exit` / `handlers::sleep`
byte-identical to raw (error keys and messages unchanged);
`Legacy(Exit)` / `Legacy(Sleep)` fail closed with the new
`dsl.eval.bound_legacy_exit` / `dsl.eval.bound_legacy_sleep` keys via
one-line delegators. New arms needed the `?; Ok(Flow::Done)` tail
(bound dispatch returns `Flow`; raw single-step maps to `Done` at its
caller). Pins: `bound_exit_serves_embedded_template` (tampers lit `"4"`
to `"9"` beside the live `$code` expr, served embed exits 97 while
re-lowering would exit 47; asserts `KEY_EVAL_EXIT_REQUESTED` plus
`eval_exit_requested_code == Some(97)`);
`bound_sleep_serves_embedded_template` (error-direction by design:
sleep has no success-observable output and timing assertions flake, so
the tamper renders `"bogusms"` and the pin asserts the parser
`KEY_DSL_VALIDATION_INVALID_TIMEOUT_DURATION` key a re-lowered `"1ms"`
would never produce). Neuters: wrong-code dispatch fails the exit code
assert; valid-duration dispatch makes the sleep run succeed (first
attempt kept the resolve call and stayed green, proving the error fires
in the resolver; full bypass fails the pin); swapped keys fail both
fail-closed pins; byte-clean restores verified (md5, `cp` restore, never
`git checkout`). Fourteen bound pins green. Gates:
`cargo test --workspace --tests --no-fail-fast` 3018/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok).

Slice B6 landed (committed as b95681e1, Write plus Append bound end to end):
optional-contents file-write pair sharing one new opt resolver.
`args.rs` gains `resolve_bound_arg_opt` (bound twin of
`resolve_arg_opt`, same `None`-passthrough, byte-identical
diagnostics); raw twin untouched for raw-loop callers. `BoundStepKind`
gains `Write { path: BoundArg, contents: Option<BoundArg> }` and
`Append { path: BoundArg, contents: Option<BoundArg> }` (mirroring the
`StepKind` shapes); lowering applies `lower_bound_arg` to paths and
`Option::map(lower_bound_arg)` to contents; `sync_env_needles` lists
both under `false`; dispatch resolves path-then-contents and calls
`handlers::write` / `handlers::append` byte-identical to raw (stdin
`None` passthrough preserved); `Legacy(Write)` / `Legacy(Append)` fail
closed with the new `dsl.eval.bound_legacy_write` /
`dsl.eval.bound_legacy_append` keys via one-line delegators. Pins:
`bound_write_serves_embedded_template` (tampers both path and contents
lits in place, asserts snapshot `served-world.txt == "yo world"` plus
`out-world.txt` unwritten); `bound_append_serves_embedded_template`
(hardened per review: a bound `WRITE` seeds `served-world.txt` with
`"a;"`, both path and contents lits tampered in place, asserts merged
`"a;yo-world"` plus `log-world.txt` absent, proving path-embed,
contents-embed, and merge-not-overwrite at once). Amend (review): the
as-landed append pin templated only the path over a static `"b;"`
(which a `write` call would also produce) and its comment falsely
called the bound setup `WRITE` a raw-`Legacy` step; both fixed.
Neuters: wrong-path dispatch fails both serve pins; `append`->`write`
swap fails the merged-body assert; fixed-contents dispatch fails the
interpolation assert; swapped keys fail both fail-closed pins;
byte-clean restores verified (md5, `cp` restore, never `git checkout`).
Eighteen bound pins green. Gates:
`cargo test --workspace --tests --no-fail-fast` 3022/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok).

Slice B7 landed (committed as 01ae7c78, SetExecutable plus AppendLine plus
Remove bound end to end): filesystem-mutation leaf trio with no new
resolver. `BoundStepKind` gains `SetExecutable(BoundArg)`,
`AppendLine { path: BoundArg, contents: BoundArg }` (both required,
unlike the optional-contents `Write`/`Append` pair), and
`Remove { path: BoundArg, recursive: bool }` (the static `recursive`
flag passes through verbatim, no resolver of its own); lowering
applies `lower_bound_arg` to every `Arg` field and copies the bool;
`sync_env_needles` lists all three under `false`; dispatch resolves
path-then-contents and calls `handlers::set_executable` /
`handlers::append_line` / `handlers::remove` byte-identical to raw;
`Legacy(SetExecutable)` / `Legacy(AppendLine)` / `Legacy(Remove)` fail
closed with the new `dsl.eval.bound_legacy_set_executable` /
`dsl.eval.bound_legacy_append_line` / `dsl.eval.bound_legacy_remove`
keys via one-line delegators. Pins:
`bound_set_executable_serves_embedded_template` (error-direction by
design: MockFs rejects all permission changes, so the pin tampers the
path lit in place and asserts the failure message names
`served-world.txt`, which a re-lowered run would render as
`out-world.txt`; the `path` field constant stays private to
`diagnostics`, hence the message read);
`bound_append_line_serves_embedded_template` (a bound `WRITE` seeds
`served-world.txt` with `"a;"`, both path and contents lits tampered
in place, asserts merged `"a;yo-world\n"` plus `log-world.txt`
absent, proving path-embed, contents-embed, merge semantics, and the
trailing-newline behavior that distinguishes `append_line` from
`append`); `bound_remove_serves_embedded_template` (both
`served-world.txt` and `log-world.txt` exist up front, the remove-path
lit tampered in place, asserts the served file gone and the source
file untouched with `"drop"`); three fail-closed pins with the new
keys. Neuters: wrong-path dispatch fails the set-executable message
assert; `append_line`->`write` swap fails the merged-body assert
(overwrites to `"yo-world"` without the newline merge);
fixed-contents dispatch fails the interpolation assert; wrong-path
remove fails both absence and untouched asserts; swapped keys fail all
three fail-closed pins; byte-clean restores verified (md5, `cp`
restore, never `git checkout`). Twenty-four bound pins green. Gates:
`cargo test --workspace --tests --no-fail-fast` 3028/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok).

Slice B8 landed (committed as 744d22e8, Install plus Symlink bound end to end):
from/to pair leaves with static passthroughs and no new resolver.
`BoundStepKind` gains `Install { from: BoundArg, to: BoundArg }` and
`Symlink { from_workspace: Option<WorkspaceTarget>, from: BoundArg,
to: BoundArg }` (the static `WorkspaceTarget` clones verbatim, like
`Remove`'s `recursive` bool); lowering applies `lower_bound_arg` to
both ends; `sync_env_needles` lists both under `false`; dispatch
resolves from-then-to and calls `handlers::install` /
`handlers::symlink` byte-identical to raw; `Legacy(Install)` /
`Legacy(Symlink)` fail closed with the new
`dsl.eval.bound_legacy_install` / `dsl.eval.bound_legacy_symlink` keys
via one-line delegators. Deferred (documented): `Copy`/`CopyGit` stay
on `Legacy` until the REMOTE-transfer migration, because the host
branch (`remote::copy_transfer`) takes raw `&Arg`s for manifest
resolution and has no `BoundArg` twin; inventing one here would drag
the guest static machinery (`TransferDecl` retention) into a leaf
slice. Pins: `bound_install_serves_embedded_templates` (both source
spellings seeded with disjoint bodies, both lits tampered via
`str::replace` in a loop, asserts served copy `"A"` plus source-path
destination absent); `bound_symlink_serves_embedded_templates`
(error-direction by design: MockFs rejects all link creation, so the
pin asserts the failure message names both served paths, which a
re-lowered run would render as the `log` spellings); two fail-closed
pins with the new keys. Hygiene (carried forward from review):
the twelve-arm `if matches!(kind, ...)` chain in the `Legacy` gate
collapses into a single `match kind` table with a fall-through `_`
arm (new leaves add one arm, never another `if`); the
`bound_mkdir_serves_embedded_template` comment no longer calls its
trailing `REMOVE` a raw-`Legacy` re-dispatch (bound since B7).
Neuters: fixed-path install fails the served-body assert; fixed-path
symlink fails the served-message assert; swapped keys fail both
fail-closed pins; byte-clean restores verified (md5, `cp` restore,
never `git checkout`). Twenty-eight bound pins green. Gates:
`cargo test --workspace --tests --no-fail-fast` 3032/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok).

Slice B9 landed (committed as f24aeb34, Ls plus Read plus Archive plus
Unarchive bound end to end): read/list and archive-transfer leaves
with static passthroughs and no new resolver. `BoundStepKind` gains
`Ls(Option<BoundArg>)`, `Read(Option<BoundArg>)`, `Archive { src:
BoundArg, dst: BoundArg, raw: bool }`, and `Unarchive { src:
BoundArg, dst: BoundArg, max_bytes: Option<BoundArg> }` (the `raw`
bool copies verbatim, like `Remove`'s `recursive`; the `Option`
args ride the existing `resolve_bound_arg_opt`, like
`Write`/`Append` contents); lowering applies `lower_bound_arg` per
end with `.as_ref().map` over the options; `sync_env_needles` lists
all four under `false`; dispatch resolves in raw order
(src-then-dst-then-cap on Unarchive) and calls `handlers::ls` /
`handlers::read` / `handlers::archive` / `handlers::unarchive`
byte-identical to raw; `Legacy(Ls)` / `Legacy(Read)` /
`Legacy(Archive)` / `Legacy(Unarchive)` fail closed with the new
`dsl.eval.bound_legacy_ls` / `dsl.eval.bound_legacy_read` /
`dsl.eval.bound_legacy_archive` /
`dsl.eval.bound_legacy_unarchive` keys via one-line delegators, each
adding one arm to the B8 `match kind` gate table. Pins:
`bound_ls_serves_embedded_template` (error-direction by design:
MockFs rejects all directory listings, so the pin asserts the
failure message names the served path); `bound_read_serves_embedded_template`
(success-direction: both spellings seeded with disjoint bodies, lit
tampered via `str::replace`, stdout sink asserts the served `"A"`,
with a fn-local `VecSink` mirroring the Echo pin since the sink
type is test-local, not shared);
`bound_archive_serves_embedded_templates` (error-direction by
design: MockFs rejects the parent listing, so the pin asserts the
failure message names both served paths, plus a static `raw == true`
assert proving the `--raw` flag copies verbatim);
`bound_unarchive_serves_embedded_templates` (invalid-cap direction
by design: all three embeds tampered, cap `"1MB"` to `"bogus"`, so
the pin asserts the bad-max-bytes key naming both served paths,
which a re-lowered run would render as the valid cap plus the `log`
spellings under the unarchive key instead); four fail-closed pins
with the new keys. Neuters: fixed-path ls/read/archive fail the
served asserts; fixed-path unarchive plus fixed-valid-cap unarchive
fail the message and key asserts respectively (proving src/dst and
cap binds each serve); swapped keys fail all four fail-closed pins;
byte-clean restores verified (md5, `cp` restore, never `git
checkout`). Thirty-six bound pins green. Gates:
`cargo test --workspace --tests --no-fail-fast` 3040/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok).

Slice B10 landed (committed as f24aeb34, CopyGit bound end to end plus
test-hygiene fold-in): rev/from/to triple leaf with a static
passthrough and no new resolver. `BoundStepKind` gains `CopyGit {
rev: BoundArg, from: BoundArg, to: BoundArg, include_dirty: bool }`
(the flag copies verbatim, like `Archive`'s `raw`); lowering
applies `lower_bound_arg` to all three ends;
`sync_env_needles` lists it under `false`; dispatch resolves
rev-then-from-then-to and calls `handlers::copy_git` byte-identical
to raw (the host `Copy` branch stays on `Legacy`: `Copy` still
rides `remote::copy_transfer` with raw `&Arg`s); `Legacy(CopyGit)`
fails closed with the new `dsl.eval.bound_legacy_copy_git` key via
a one-line delegator plus one gate-table arm. Pins:
`bound_copy_git_serves_embedded_templates` (error-direction by
design: MockFs rejects all git copies, so the pin asserts the
failure message names the served rev plus both served paths, plus a
static `include_dirty == true` assert proving the
`--include-dirty` flag copies verbatim); `bound_legacy_copy_git_fails_closed`
rides the new shared harness. Hygiene (carried forward from
review): all eighteen `bound_legacy_*_fails_closed` pins collapse
onto one test-local `assert_bound_legacy_fails_closed(script,
kind_name, expected_key)` harness (per-pin comments stay
kind-specific; the `expect_err` context standardizes since the test
name already carries the kind); the two verbatim `VecSink` copies
(Echo pin, Read pin) lift into one test-module owner with a
single-ownership doc comment. Neuters: fixed-path copy_git fails
the served-message assert; swapped copy_git key fails the new
fail-closed pin; swapped ls key spot-checks the refactored harness
(a shared-harness regression would green all eighteen pins
falsely); byte-clean restores verified (md5, `cp` restore, never
`git checkout`). Thirty-eight bound pins green. Gates:
`cargo test --workspace --tests --no-fail-fast` 3042/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok).
Slice B11 landed (committed as 8c89a674, Workspace plus InheritEnv plus
IsolatedInheritEnv bound end to end): static-payload env group with
no new resolver. `BoundStepKind` gains `Workspace(WorkspaceTarget)`
plus `InheritEnv { keys: Vec<String> }` plus `IsolatedInheritEnv {
keys: Vec<String> }` (both key vectors clone verbatim, mirroring
the raw shapes 1:1; the workspace target clones verbatim like
`Remove`'s `recursive`); lowering adds three arms; `sync_env_needles`
lists `Workspace` under `false` and both inherit shapes under `true`
(the last env-mutating `Legacy` forms now fail closed before the
post-dispatch sync is reachable); dispatch calls
`handlers::workspace` / `handlers::inherit_env` /
`handlers::isolated_inherit_env` byte-identical to raw; the raw
`InheritEnv` arm and the bound arm share one new
`sync_inherit_env_inner_needles` owner (synthetic single step with
the consumed keys; today a no-op besides the poisoned-lock error,
kept shared so both call sites stay byte-identical); `Legacy`
gains three gate-table arms with three one-line delegators and three
new `dsl.eval.bound_legacy_*` keys. `Legacy` in `sync_env_needles`
collapses to `false`: all three env-mutating shapes are migrated, so
no `Legacy` form syncs (their fail-closed arms run before any
post-dispatch sync is reachable). Pins:
`bound_workspace_serves_static_target` (static target asserts
`Cache { local: false }` verbatim plus `sync_env_needles == false`;
cwd is seeded off root before dispatch and `CACHE` resets it to the
filesystem root, so the post-dispatch cwd pins `handlers::workspace`
ran; a trailing `WRITE` proves the switched filesystem stays usable
via the shared mock snapshot);
`bound_inherit_env_serves_io_override` (keys assert verbatim plus
`sync_env_needles == true`, stages `ExecIo::insert_inherit_env`,
proves bound dispatch serves the override into `state.envs`);
`bound_isolated_inherit_env_serves_snapshot` (hand-built raw
`IsolatedInheritEnv` with allowlist `[KEEP]` lowers 1:1 since the
parser only emits the shape inside `ISOLATED` bodies; the staged
snapshot holds both `KEEP` and `DROP`, proving dispatch enforces the
allowlist instead of copying the whole snapshot);
three fail-closed pins (workspace and inherit ride the shared
harness; isolated hand-holds `Legacy(IsolatedInheritEnv)` over a
compiling `INHERIT_ENV` script since the static check rejects
top-level isolated allowlists). Neuters: forced-System lowering
fails the workspace target assert; workspace dispatch no-op leaves
the seeded cwd off root and fails the cwd assert; key-ignoring bound
inherit dispatch fails the env assert; allowlist-ignoring bound
isolated dispatch leaks `DROP` and fails the absent assert; swapped
workspace, inherit, and isolated keys fail all three fail-closed pins;
byte-clean restores verified (md5, `cp` restore, never
`git checkout`). Forty-four bound pins green. Gates:
`cargo test --workspace --tests --no-fail-fast` 3048/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok).
Slice B12 landed (committed as 86b62088, ReadLine plus Prompt bound end to
end): interactive-input leaf pair with no new resolver. `BoundStepKind`
gains `ReadLine { var: String }` plus `Prompt { var: String, message:
BoundArg, default: Option<BoundArg> }` (var and keys clone verbatim,
mirroring the raw shapes; message rides the existing
`resolve_bound_arg`, default the existing `resolve_bound_arg_opt`,
like `Write`/`Append` contents); lowering adds two arms;
`sync_env_needles` lists both under `false`; dispatch calls
`handlers::read_line` / `handlers::prompt` byte-identical to raw;
`Legacy(ReadLine)` / `Legacy(Prompt)` fail closed with the new
`dsl.eval.bound_legacy_read_line` / `dsl.eval.bound_legacy_prompt`
keys via one-line delegators plus two gate-table arms. Pins:
`bound_read_line_serves_stdin` (var asserts verbatim plus
`sync_env_needles == false`; served `Stream(Cursor("served-line\n"))`
stdin feeds the bound dispatch while `Null` would fail with the
needs-stdin key, and the trailing bound `WRITE` proves the binding
lands under the verbatim name);
`bound_prompt_serves_embedded_default` (success-direction: the mock
host is never a TTY, so the default binds on the non-interactive
path; message and default lits tamper in place, file asserts
`default-served-world`; the message embed rides the same resolve
call but is unobservable here since it only names the stderr note);
`bound_prompt_message_names_served_path` (error-direction by design:
no default fails with the no-answer key naming the served
`msg-served-world`, which a re-lowered run would render as
`msg-log-world`); two fail-closed pins with the new keys (prompt
rides the shared harness over a compiling `PROMPT $answer "msg"`
script). Neuters: fixed-var read_line dispatch leaves `$line`
unbound and fails the file assert; fixed-default prompt dispatch
binds the log default and fails the served assert; empty-template
message dispatch fails the served-message assert; swapped
read_line/prompt keys fail both fail-closed pins; byte-clean
restores verified (md5, `cp` restore, never `git checkout`).
Forty-nine bound pins green. Gates:
`cargo test --workspace --tests --no-fail-fast` 3053/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok), `cargo doc
--workspace --no-deps --document-private-items` clean.

Slice B13 landed (committed as cd20bb2f, Set plus Await plus Cancel plus
TypeAlias bound end to end): var-passthrough leaf quartet with no
new resolver. `BoundStepKind` gains `Set { var: String, expr: Expr }`
(var clones verbatim, `Expr` rides through unlowered like
`BoundArg::Expr`, no expression binding smuggled in) plus `Await {
var }` plus `Cancel { var }` plus unit `TypeAlias` (zero payload:
the static marker's `name`/`target` are collected before the run, so
cloning them into the bound kind would violate the
zero-speculative-fields invariant); lowering adds four arms;
`sync_env_needles` lists all four under `false` (only Env/Inherit
shapes sync); dispatch calls `handlers::set_var_value` /
`dispatch_await` / `dispatch_cancel` byte-identical to raw while
`TypeAlias` stays the static no-op its raw arm already is;
`Legacy(Set/Await/Cancel/TypeAlias)` fail closed with four new keys
via one-line delegators plus four gate-table arms. Pins:
`bound_set_serves_var` (var asserts `x` plus
`sync_env_needles == false`; trailing bound `WRITE` proves the
rebind lands under the verbatim name);
`bound_await_joins_task` (miri-ignored thread spawn like all ASYNC
tests; the task sleeps 2s before writing, and the in-script `READ`
right after `AWAIT` observes the join, so a no-op `Await` dispatch
reads before the write and fails red fast, which end-of-program
reaping cannot rescue); `bound_cancel_cancels_task`
(miri-ignored; 5s sleep task torn down, and the trailing `AWAIT`
observes the kill via the await-cancelled key, while a no-op
`Cancel` dispatch leaves the sleep running for the `AWAIT` to join
cleanly, failing the expected error after 5s);
`bound_type_alias_is_static_noop` (asserts the unit marker by
position, `LET $x: T` plus `WRITE` prove the run stays green past
it); one shared-harness pin (`TYPE T = STRING` compiles alone as
steps[0], unlike lone `$x` mutation or task-less `AWAIT`/`CANCEL`
which cannot) plus new shared `assert_bound_legacy_kind_fails_closed`
owner collapsing all four hand-held harnesses (including B11's
isolated pin) onto one-line callers. Neuters: fixed-var set / await
/ cancel dispatches fail their asserts; no-op await dispatch fails
the in-script read in 0.03s; no-op cancel dispatch fails the
await-cancelled expectation after the 5s join; swapped set/await
keys fail the fail-closed pins; byte-clean restores verified (md5,
`cp` restore, never `git checkout`). Fifty-seven bound pins green.
Gates: `cargo test --workspace --tests --no-fail-fast` 3061/0 across
69 suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok), `cargo doc
--workspace --no-deps --document-private-items` clean.

Slice B14 landed (committed as d7e4c01b, Copy bound end to end): from/to pair
leaf with transfer branch, no new resolver. `BoundStepKind` gains
`Copy { from_workspace: Option<WorkspaceTarget>, from_host: bool,
to_host: bool, from: BoundArg, to: BoundArg }` (workspace target
clones verbatim, flags copy verbatim, paths ride existing
`resolve_bound_arg` like `Install`/`Symlink`); lowering adds one arm;
`sync_env_needles` lists it under `false`; bound dispatch branches
before resolving, byte-identical to raw: flagged copies route directly
to `copy_transfer_bound` (never `handlers::copy`), unflagged resolve
from-then-to for `handlers::copy`. `remote.rs` owns the transfer
through `copy_transfer_with(cx, from_host, to_host, resolve)`: the
guest guard runs first (outside-guest never evaluates paths) and
resolution runs lazily inside `if to_host` (a `--from-host`
acknowledgement stays a zero-resolution no-op); raw `copy_transfer`
and new `copy_transfer_bound` are thin one-expression delegators
passing `resolve_arg` / `resolve_bound_arg` closures, so guard
precedence and the lazy boundary live once and cannot drift.
`Legacy(Copy)` fails closed with the
new `dsl.eval.bound_legacy_copy` key via one-line delegator plus
gate-table arm. Pins: `bound_copy_serves_embedded_templates`
(error-direction by design since MockFs rejects all copies: tampered
served embeds name the `copy_failed`; re-lowered `log` spellings never
reach the handler); `bound_copy_to_host_records_manifest` (parser only
accepts flagged copies inside `REMOTE` bodies, so the pin lowers a
hand-built raw step, tampers the retained embeds, and reuses the same
lowered kind as the executed bound step over an `ECHO` placeholder in
guest mode: the served pair lands on `push_manifest` with an empty
snapshot; plus lazy-guard pins: outside guest mode the same shape with
unresolvable paths fails with the remote-guest key before resolution,
and `--from-host` in guest mode with unresolvable paths succeeds with
an empty manifest);
`bound_legacy_copy_fails_closed` via the shared compiling harness
(`COPY src.txt dst.txt`). Neuters: no-op copy dispatch fails both
behavior pins; forced-local (`if false`) transfer dispatch fails the
manifest pin with the copy key; eager bound resolve (resolve before
branch) fails the from-host zero-resolution pin; eager transfer
resolve (`resolve(cx)?` before the guard) fails the outside-guest pin
with the arg key instead of the guest key; swapped copy key fails the
fail-closed pin; byte-clean restores verified (md5, `cp` restore,
never `git checkout`). Sixty bound pins green. Gates: `cargo test
--workspace --tests --no-fail-fast` 3064/0 across 69 suites, `cargo
clippy --workspace --all-targets --all-features -- -D warnings` clean,
`cargo fmt --check` clean, `cargo deny check` green (advisories ok,
bans ok, licenses ok, sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Slice B15 landed (committed as 5d8b7252, RunExec bound end to end): vector
argv leaf with bound twin resolver, no new flatten owner.
`BoundStepKind` gains `RunExec { argv: Vec<BoundArg> }` (one bound arg
per element via the existing `lower_bound_arg`; the parser emits every
exec element as `Arg::Expr`, so string elements lower to
`BoundArg::Expr` literals); lowering adds one arm; `sync_env_needles`
lists it under `false`; bound dispatch mirrors raw byte-identical:
`handlers::resolve_bound_run_exec_argv` then `handlers::run_argv`
(never shell-join, never `expand_dsl_vars`). `handlers.rs` owns the
bound twin next to the raw `resolve_run_exec_argv`: templates and
parts ride `resolve_bound_arg`, string literals expand once via
`expand_string`, other expressions evaluate plus flatten through the
shared `flatten_exec_value` owner (map/task-handle rejections and the
empty-argv key agree by construction). `Legacy(RunExec)` fails closed
with the new `dsl.eval.bound_legacy_run_exec` key via one-line
delegator plus gate-table arm. Pins:
`bound_run_exec_serves_embedded_templates` (entry unit lowers
`RUN ["echo", $flags, "hi-{{ $who }}-log"]` once; the test tampers the
retained `Expr::Literal` embed in place to `-served` and executes
through the bound program: the mock records
`["echo", "-v", "--all", "hi-world-served"]` with empty shell runs, so
dispatch serves the embed and flattens the list element; a re-lowered
run would record the `log` spelling);
`bound_legacy_run_exec_fails_closed` via the shared compiling harness
(`RUN ["echo", "hi"]`). Neuters: no-op dispatch (drop `run_argv`)
fails the behavior pin with zero recorded runs; debug-format flatten
instead of `flatten_exec_value` fails the argv assertion; swapped
run-exec key fails the fail-closed pin; byte-clean restores verified
(md5, `cp` restore, never `git checkout`). Sixty-two bound pins
green. Gates: `cargo test --workspace --tests --no-fail-fast` 3066/0
across 69 suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok), `cargo doc
--workspace --no-deps --document-private-items` clean.

Slice B16 landed (committed as 5d8b7252, ListAppend bound end to end plus B15
review hygiene): operand leaf with first bound assert-operand
evaluator, no new flatten owner. `BoundStepKind` gains `ListAppend {
list: String, item: BoundArg }` (list name clones verbatim, item rides
the new `evaluate_bound_assert_operand` in `args.rs`: `Expr`
evaluates typed via `evaluate_expr`, templates render to `String`
via `resolve_bound_arg`, byte-identical to raw
`evaluate_assert_operand`); lowering adds one arm; `sync_env_needles`
lists it under `false`; dispatch evaluates the operand then calls
`handlers::push_into`, byte-identical to raw. Hygiene fold-in per B15
review: `handlers.rs` extracts shared `push_exec_expr` (single owner
for exec string-literal `expand_string` plus evaluate-plus-flatten,
direct `&str` borrow with no intermediate allocation) and
`ensure_exec_argv_nonempty` (single empty-argv guard owner), so raw
`resolve_run_exec_argv` and `resolve_bound_run_exec_argv` share both
until `execute_steps` retires. `Legacy(ListAppend)` fails closed with
the new `dsl.eval.bound_legacy_list_append` key via one-line
delegator plus gate-table arm. Pins:
`bound_list_append_serves_embedded_template` (entry unit lowers two
appends once; the test tampers the retained `Template` embed of the
`items` append in place to `-served` and executes through the bound
program: the trailing in-script strict `ASSERT_EQ`s (`$items` vs
`["first-world-served"]`, `$nums` vs `[41]`) run green, proving the
embed serves and the `$n` `Expr` item keeps its typed `INT`, which a
stringified `"41"` would fail; a re-lowered run would append the `log`
spelling); `bound_legacy_list_append_fails_closed` via the shared
hand-held kind harness (a lone `LIST_APPEND` never compiles:
undefined `$items`, so `ECHO`-placeholder hand-hold like B11).
Neuters: no-op dispatch (drop `push_into`) fails the trailing
assertion; stringify-expr operand (wrap evaluated value in
`format_value_for_string`) fails the strict int assertion; shared-owner
neuter (skip `expand_string` in `push_exec_expr`) breaks the bound
run-exec pin and the raw literal-expansion pin together, proving one
owner; swapped list-append key fails the fail-closed pin; byte-clean
restores verified (md5, `cp` restore, never `git checkout`).
Sixty-four bound pins green. Gates: `cargo test --workspace --tests
--no-fail-fast` 3068/0 across 69 suites, `cargo clippy --workspace
--all-targets --all-features -- -D warnings` clean, `cargo fmt --check`
clean, `cargo deny check` green (advisories ok, bans ok, licenses ok,
sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Slice B17 landed (committed as d75a3536, AssertEq/AssertNe/AssertContains bound
end to end): strict-assert trio with bound target resolver, no new
handler body. `BoundStepKind` gains `AssertEq`/`AssertNe` (`hash:
Option<String>` clones verbatim, `actual: BoundAssertTarget`,
`expected: Option<BoundArg>`) plus `AssertContains { haystack:
BoundAssertTarget, needle: BoundArg }`; new `BoundAssertTarget`
(`Value(BoundArg)` via `lower_bound_arg`, `Stdout`/`Stderr` markers
verbatim) with `lower_bound_assert_target` owner; lowering adds three
arms; `sync_env_needles` lists all three under `false` (needle
pre-registration and env-mutation re-sync keep walking the raw steps,
which stay 1:1 with bound by construction). `steps.rs` owns
`resolve_bound_assert_target` next to raw `resolve_assert_target`
(same pipe-peek plus marker rule, value branch rides the B16
`evaluate_bound_assert_operand`); bound dispatch mirrors raw
byte-identical: Eq/Ne resolve target plus optional expected then call
`handlers::assert_equality` with the arm's verb/polarity and
`step_idx`/`step_generation` (two `Copy` scalars copied out of `view`
before it moves into the driver, since `dispatch` takes only state
plus process), Contains resolves bound target plus bound needle then
calls `handlers::assert_contains`. Needle now resolves at dispatch:
`assert_contains` takes `needle: &str` (raw arm resolves via
`resolve_arg`, wrapper `dispatch_assert_contains` resolves first),
so the bound arm resolves via `resolve_bound_arg` with zero body
duplication (no unconditional `to_string`: the `&str` borrows
directly at every use). `Legacy` gains three gate arms with new
`dsl.eval.bound_legacy_assert_eq/ne/contains` keys via one-line
delegators. Shared pipe-peek owner: `finalize_assert_target_value`
(value in, `Pipe`-peek or typed value out) rides both raw and bound
target resolvers, so the semantics cannot drift until
`execute_steps` retires. Pins (two-phase plus dual-slot tampers:
phase 1 runs the untampered bound and asserts the rejection key,
phase 2 tampers both retained embeds and runs the tampered bound on
a fresh state; re-lowered sources fail at least one phase):
`bound_assert_eq_serves_embedded_template` (phase 1 rejects `A-`
vs `B-` with the value-mismatch key; phase 2 converges both
prefixes to `C-` and runs green; serving either slot stale keeps the
mismatch);
`bound_assert_ne_serves_embedded_template` (three phases pin each
slot individually, since polarity makes a two-phase proof impossible:
from equal renders any single stale slot still differs and passes, so
convergence and divergence are observed in separate steps. Phase 1
rejects the untampered equal pair with the unexpected-equal key;
phase 2 tampers `actual` alone to `C-` and runs green on a fresh
state, pinning `actual` serve; phase 3 converges `expected` onto the
tampered `actual` (`C-`) and rejects again with the unexpected-equal
key, pinning `expected` serve);
`bound_assert_contains_serves_embedded_needle` (phase 1 rejects the
absent `world-B-log` needle with the str-mismatch key; phase 2
converges haystack `A-log` and needle `B-log` markers to `C` and
runs green; serving either slot stale keeps the needle absent);
three fail-closed pins via the shared compiling harness; shared
`tamper_bound_template` plus `tamper_bound_value_template` owners so
each slot proves embed-serve through one helper (a miswired slot
never lowers to a template and fails the tamper assert). Neuters:
no-op dispatch on each arm fails its pin at phase 1 (a dropped arm
returns `Ok` and breaks the `expect_err`); stale-`actual` neuter
(raw-step `actual` resolution in the Ne arm) fails the Ne pin at phase
2; stale-`expected` neuter (raw-step `expected` resolution in the Ne
arm) fails the Ne pin at phase 3; flipped Eq polarity fails
the Eq pin; flipped Ne polarity fails the Ne pin; fixed wrong needle
fails the Contains pin; each swapped key fails its fail-closed pin;
byte-clean restores verified (md5, `cp` restore, never `git
checkout`). Seventy bound pins green. Gates: `cargo test --workspace
--tests --no-fail-fast` 3074/0 across 69 suites, `cargo clippy
--workspace --all-targets --all-features -- -D warnings` clean,
`cargo fmt --check` clean, `cargo deny check` green (advisories ok,
bans ok, licenses ok, sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Slice B18 landed (committed as dc5b4ff0, Expand bound end to end): template-file
leaf with bound overrides resolver, no new handler body.
`BoundStepKind` gains `Expand { path: Option<BoundArg>, overrides:
Vec<(String, BoundArg)> }` (path rides the existing
`resolve_bound_arg_opt` like `Ls`/`Read`, values ride the new
`resolve_bound_overrides` twin of `resolve_overrides` in `args.rs`:
same order plus key clone, byte-identical diagnostics); lowering
applies `lower_bound_arg` to the path plus each override value with
verbatim key clones; `sync_env_needles` lists it under `false`;
dispatch resolves path-then-overrides and calls `handlers::replace`
byte-identical to raw; `Legacy(Expand)` fails closed with the new
`dsl.eval.bound_legacy_expand` key via one-line delegator plus
gate-table arm. Pins: `bound_expand_serves_embedded_templates`
(entry unit writes `tmpl-log-world.txt`/`tmpl-served-world.txt`
with escaped placeholders, then `EXPAND "tmpl-log-{{ $who }}.txt"
NAME="hi-{{ $who }}-log"`; both retained embeds tampered from
`-log` to `-served` via the shared `tamper_bound_template` owner;
a fresh state runs the tampered bound with stdout captured through
the shared `VecSink`, asserting `hi-world-served` plus `[served]`
and no `log`, so serving either slot stale fails: stale path
expands the `[log]` file, stale override renders the `log` value);
`bound_legacy_expand_fails_closed` via the shared compiling harness
(`EXPAND tmpl.txt`). Neuters: no-op dispatch fails the serve pin
with empty output; stale-path neuter (raw-step path resolution)
fails the `[served]` assert; stale-override neuter (raw-step
override resolution) fails the `hi-world-served` assert; swapped
expand key fails the fail-closed pin; byte-clean restores verified
(md5, `cp` restore, never `git checkout`). Seventy-two bound pins
green. Gates: `cargo test --workspace --tests --no-fail-fast`
3076/0 across 69 suites, `cargo clippy --workspace --all-targets
--all-features -- -D warnings` clean, `cargo fmt --check` clean,
`cargo deny check` green (advisories ok, bans ok, licenses ok,
sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Slice B19 landed (committed as 9f07a93c, Bind expr plus await-capture bound end
to end): first `Bind` family slice, zero speculative fields.
`BoundStepKind` gains `Bind { var, decl_type, is_const, expr }` (var,
type, and const flag copy verbatim, `Expr` rides through unlowered
like `Set`) plus `BindAwait { var, decl_type, is_const, task_var }`
(out var, type, const flag, and task var copy verbatim like
`Await`); `Async` and `Capture` bodies stay `Legacy` (compound bodies
blocked on the compound migration). Lowering matches
`StepKind::Bind` on its rhs and clones the whole step only for the
two compound shapes; `sync_env_needles` lists both under `false`;
dispatch calls `handlers::assign` (with `cx.site`) plus
`handlers::dispatch_await_capture` (via `AwaitBind`) byte-identical
to raw; `Legacy(Bind)` fails closed per rhs with the new
`dsl.eval.bound_legacy_bind` (`Expr`) plus
`dsl.eval.bound_legacy_bind_await` (`Await`) keys via one-line
delegators plus two gate-table arms. Pins:
`bound_bind_serves_expr` (`LET $x` plus `CONST $K` then
`WRITE "{{ $x }}-{{ $K }}"`, asserting both verbatim triples and
`log-served`); `bound_bind_await_joins_task` (`ASYNC` returning
`served`, `LET $got = AWAIT $t`, `WRITE "{{ $got }}"`, asserting the
verbatim quad and `served`); two fail-closed pins via the shared
hand-held harness. Neuters: no-op dispatch on each arm fails its
serve pin; each swapped bind key fails its fail-closed pin;
byte-clean restores verified (md5, `cp` restore, never `git
checkout`). Seventy-six bound pins green. Gates: `cargo test
--workspace --tests --no-fail-fast` 3080/0 across 69 suites, `cargo
clippy --workspace --all-targets --all-features -- -D warnings`
clean, `cargo fmt --check` clean, `cargo deny check` green
(advisories ok, bans ok, licenses ok, sources ok), `cargo doc
--workspace --no-deps --document-private-items` clean.

External review of this delta: PASS, no SEV-1 or SEV-2. Two
non-blocking items deferred: (a) replace the inner `match rhs`
wildcard with explicit `BindRhs::Async | BindRhs::Capture` arms the
next time `Bind` is touched, so a future `BindRhs` variant surfaces
at compile time instead of silently falling into `Legacy`; (b) stamp
the pending SHAs when committing. Neither changes the reviewed
delta, so neither lands in this slice.

Slice B20 landed (committed as 2c7280d1, flow-signal leaves bound end to end):
first compound-adjacent family, zero bodies carried.
`BoundStepKind` gains unit markers `Break` plus `Continue` (zero
payload, like `TypeAlias`) and `Return { expr: Expr }` (the `Expr`
rides through unlowered like `Set`; `is_bare` stays raw-only: bare
`RETURN` synthesizes the empty-string expr at parse and raw dispatch
ignores the flag too, so the bound shape carries only the evaluated
payload, never a dead flag); lowering maps each `StepKind` 1:1;
`sync_env_needles` lists all three under `false`; dispatch returns
`Flow::Break` / `Flow::Continue` with the bound index and calls
`handlers::handle_return` byte-identical to raw, so top-level flow
reaches the pipeline-top boundary errors unchanged;
`Legacy(Break|Continue|Return)` fails closed with the new
`dsl.eval.bound_legacy_break` / `_continue` / `_return` keys via
one-line delegators plus three gate-table arms. Pins:
`bound_break_propagates_flow` plus `bound_continue_propagates_flow`
(lower the arm on a parsed `WHILE` body slice, then run hand-built
over a same-length `ECHO` placeholder via the shared
`run_handbuilt_bound` owner and assert `Flow::{Break,Continue}`
with index 0); `bound_return_serves_expr` (lower the arm on a parsed
`FUNC PICK($who: STRING)` body returning `$who`, then execute the
*lowered* kind hand-placed after a bound `Bind` declaring `$who` as
`world`, asserting `Flow::Return` with index 1 and value `world`,
so lowering and dispatch stay wired in one pin); three fail-closed
pins via the shared hand-held harness. Stray signals never compile
at top level (the static walk rejects them where execution would),
so serve pins bypass the binder by construction. Neuters: no-op
Break/Continue dispatch runs green instead of propagating and fails
its pin; hardcoded `int(0)` return value fails the value assert;
lowering neuter (dummy `int(0)` literal in place of
`expr.as_ref().clone()`) fails the wired pin; each swapped key
fails its fail-closed pin; byte-clean restores verified (md5, `cp`
restore, never `git checkout`). Eighty-two bound pins green. Gates: `cargo
test --workspace --tests --no-fail-fast` 3086/0 across 69 suites,
`cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok), `cargo doc
--workspace --no-deps --document-private-items` clean.

Slice B21 landed (committed as ff82ef09, Isolated bound end to end): the first
recursive body carrier, zero extra payload beyond the bound body.
`BoundStepKind` gains `Isolated { body: Vec<BoundStep> }`; lowering
recurses through the same `lower_bound_steps` owner, so bound and raw
stay 1:1 at every depth with no second walk; `sync_env_needles`
lists it under `false`; dispatch resolves the raw inner body from
the carried 1:1 raw slice (a non-`Isolated` raw step there is a
binder bug, failed closed on the existing
`dsl.eval.closure_missing_scope_diverged` key) and calls the new
`handlers::isolated_bound`, which rides the single-owner
`handlers::isolated_with` (seeded-environment guard entry, the one
reborrow, guard drop, and the `inside ISOLATED` error boundary live
once; raw `isolated` and bound `isolated_bound` are thin delegators
passing only their inner run) over the new
`steps::execute_bound_scoped_steps`; that runner takes
the existing `BoundProgramArgs` bundle (no new positional soup, no
new lint override) and pairs the shared scope-framing owner with
`execute_bound_program`. The framing itself is extracted once as
`with_body_scope` (arm-open entry plus restoring pop) and the raw
`execute_scoped_steps` rides it too, so the arm-open rule lives in
exactly one place; the raw path is a verbatim mechanical ride
(proven by the untouched isolated suite going green over the new
owner). `Legacy(Isolated)` fails closed with the new
`dsl.eval.bound_legacy_isolated` key via the one-line delegator
plus one gate-table arm. Unmigrated inner compounds (loops,
imports) keep working inside bound `Isolated` through the carried
raw slice's `Legacy` raw re-dispatch. Pins:
`bound_isolated_serves_inner_embed` (parse `ISOLATED {
ECHO "hi world" }`, tamper the retained inner embed to
`tampered world`, execute the retained bound program over the raw
slice through a capture sink and assert the tampered text, so
lowering and inner dispatch stay wired in one pin; also asserts
`sync_env_needles: false`); `bound_isolated_propagates_flow`
(compile `ISOLATED { ECHO "hi" }`, assert lowering produced the
inner `Echo`, swap the inner kind for `Break`, and assert
`Flow::Break { idx: 0 }` propagates out of the bound `Isolated`
unexamined; a top-level `BREAK` never compiles and loop bodies stay
raw, so the inner signal is placed by hand while lowering of
`Break` rides the B20 pin); `bound_legacy_isolated_fails_closed`
via the shared script harness. All pre-existing isolated
semantics pins (scrub, allowlist, nesting, restore) now execute
the bound inner path through the production entry with no changes.
Neuters: lowering neuter (emit `Legacy(Isolated)`)
fails the serve pin at the fail-closed gate; skip-body dispatch
neuter (`Ok(Flow::Done)` without running the body) emits empty
output and fails the tampered-text assert; swallow-flow neuter
(run the body, then `Ok(Flow::Done)`) leaves the serve pin green
and fails only the flow pin's `matches!`; swapped key fails the
fail-closed pin; byte-clean restores verified (md5, `cp` restore,
never `git checkout`). Eighty-five bound pins green. Gates: `cargo test
--workspace --tests --no-fail-fast` 3089/0 across 69 suites,
`cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok), `cargo doc
--workspace --no-deps --document-private-items` clean.

Slice B22 landed (committed as 87e4e781, While bound end to end): the second
recursive body carrier and first loop. `BoundStepKind` gains
`While { cond: Expr, body: Vec<BoundStep> }`; the condition clones
once (evaluation stays in the shared arg reader, byte-identical to
raw) and the body recurses through the same `lower_bound_steps`
owner, so bound and raw stay 1:1 at every depth with no second walk;
`sync_env_needles` lists it under `false` (per-iteration frames pop,
so no persistent env mutation escapes); dispatch resolves the raw
inner body from the carried 1:1 raw slice (a non-`While` raw step
there is a binder bug, failed closed on the existing
`dsl.eval.closure_missing_scope_diverged` key) and calls the new
`handlers::while_loop_bound`, which rides the single-owner
`handlers::while_with` (cancel check, condition evaluation,
per-iteration body run, and the `Break`-consumes / `Return`-propagates
mapping live once; raw `while_loop` and bound `while_loop_bound` are
thin delegators passing only their inner run) over the new bound
scoped runner per turn. The raw path is a verbatim mechanical ride
(the manual arm-marking plus `execute_steps` pair becomes
`execute_scoped_steps`, which is the same `with_body_scope` rule, so
the duplicated arm logic leaves `handlers.rs` entirely; proven by the
untouched while suite going green over the new owner).
`Legacy(While)` fails closed with the new
`dsl.eval.bound_legacy_while` key via the one-line delegator plus one
gate-table arm. Unmigrated inner compounds keep working inside bound
`While` through the carried raw slice's `Legacy` raw re-dispatch.
Pins: `bound_while_serves_inner_embed` (parse `LET $n` plus
`WHILE $n < 1 { ECHO "hi world"; $n = $n + 1 }`, tamper the retained
inner embed to `tampered world`, execute the retained bound program
over the raw slice through a capture sink and assert exactly one
tampered line, so lowering, the loop lifecycle, and inner dispatch
stay wired in one pin; also asserts `sync_env_needles: false`);
`bound_while_consumes_break` (parse `WHILE $n < 3 { BREAK }`,
assert lowering produced the inner `Break`, execute and assert `Done`,
so the consume mapping stays wired with no hand placement);
`bound_while_propagates_return` (compile `WHILE $n < 3 { ECHO "hi" }`,
assert lowering produced the inner `Echo`, swap the inner kind for
`Return(42)`, and assert `Flow::Return { idx: 0, value: 42 }`
escapes the bound `While`; a top-level `RETURN` never compiles, so
the signal is placed by hand while lowering of `Return` rides the B20
pin); `bound_legacy_while_fails_closed` via the shared script harness
(a lone `WHILE true { BREAK }` compiles at top level). Neuters:
lowering neuter (emit `Legacy(While)`) fails the serve and break pins
at the fail-closed gate; skip-body dispatch neuter emits empty output
and fails the tampered-text assert (the break pin stays green, as
documented complementary); break-propagate neuter leaves the serve pin
green and fails only the break pin's `matches!`; return-swallow neuter
leaves the serve pin green and fails only the return pin; swapped key
fails the fail-closed pin; byte-clean restores verified (md5, `cp`
restore, never `git checkout`). Eighty-nine bound pins green. Gates:
`cargo test --workspace --tests --no-fail-fast` 3093/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features
-- -D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok), `cargo doc
--workspace --no-deps --document-private-items` clean.

Slice B23 landed (committed as 9b0308da, If bound end to end): the third
recursive body carrier and first branch. `BoundStepKind` gains
`If { cond: Expr, then_body: Vec<BoundStep>, else_ifs:
Vec<BoundElseIf>, else_body: Option<Vec<BoundStep>> }` with the new
named `BoundElseIf { cond, body }` (never a bare tuple, so guards and
bodies cannot transpose); the head guard clones once and every branch
lowers through the same `lower_bound_steps` owner, so bound and raw
stay 1:1 at every depth; `sync_env_needles` lists it under `false`;
dispatch resolves every raw branch from the carried 1:1 raw `If`
(a non-`If` raw step there is a binder bug, failed closed on the
existing `dsl.eval.closure_missing_scope_diverged` key) and calls the
new `handlers::if_then_bound` with the bundled `handlers::IfBound`
(head guard plus bound and raw branch bodies in one struct parameter,
never positional soup), which rides the single-owner
`handlers::select_if_branch` (head guard, then each `ELSE IF` guard
in order, first truthy wins as 0 = `THEN` / 1-based `ELSE IF` index /
`None`; evaluation order and short-circuiting live once, raw
`if_then` and bound `if_then_bound` are thin mappers over their own
scoped runners) with per-branch `execute_bound_scoped_steps`.
Guard-count or `ELSE`-shape mismatch against the raw mirror is a
binder bug, failed closed on the scope divergence key inside the
handler owner (the per-branch length check rides the scoped runner's
own 1:1 gate). The raw path is a verbatim mechanical ride (the
inline guard chain becomes `select_if_branch` plus the same scoped
calls, so the evaluation rule leaves `handlers.rs` duplicated nowhere;
proven by the untouched if suite going green over the new owner).
`Legacy(If)` fails closed with the new `dsl.eval.bound_legacy_if` key
via the one-line delegator plus one gate-table arm. Unmigrated inner
compounds keep working inside bound `If` through the carried raw
slices' `Legacy` raw re-dispatch. Pins:
`bound_if_serves_winning_branch_embed` (parse `IF false / ELSE IF
true / ELSE`, tamper the retained middle-branch embed to `tampered
world`, execute the retained bound program over the raw slice through
a capture sink and assert the tampered line, so head-guard,
else-if-guard, selection, lowering, and inner dispatch stay wired in
one pin; also asserts `sync_env_needles: false`);
`bound_if_serves_else_fallback` (every guard false; tamper the
retained `ELSE` embed to `tampered world` and assert it, proving the
`None` arm serves the bound body rather than the raw body); `bound_if_no_branch_fires_done` (no `ELSE`, assert
`Done` plus empty output); `bound_legacy_if_fails_closed` via the
shared script harness (a lone literal-guard `IF/ELSE` compiles at top
level). Neuters: lowering neuter (emit `Legacy(If)`) fails all three
serve pins at the fail-closed gate; skip-body dispatch neuter emits
empty output and fails the embed and fallback asserts (the no-branch
pin stays green, as documented complementary); selection neuter
(`THEN` unconditional) serves the wrong text on all three serve pins;
swapped key fails the fail-closed pin; byte-clean restores verified
(md5, `cp` restore, never `git checkout`). Post-neuter clippy fix:
tail-position `return` removed in the new dispatch arm
(`needless_return`, semantically identical, re-gated after).
Ninety-three bound pins green. Gates: `cargo test --workspace
--tests --no-fail-fast` 3097/0 across 69 suites, `cargo clippy
--workspace --all-targets --all-features -- -D warnings` clean,
`cargo fmt --check` clean, `cargo deny check` green (advisories ok,
bans ok, licenses ok, sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Post-B23 hygiene (landed with B24, uncommitted): the `ELSE`-shape
mismatch check moves next to the guard-count check at the top of
`if_then_bound`, so all raw/bound shape mismatches fail closed before
guard evaluation (the `None`-arm twin is now an unreachable comment);
`bound_if_serves_else_fallback` tampers the `ELSE` embed, closing the
raw-runner copy-paste gap in the `None` arm.

Slice B24 landed (committed as 9b0308da, For bound end to end): the fourth
recursive body carrier and second loop, the most complex compound so
far. `BoundStepKind` gains `For { key_var, key_type, var, var_type,
in_expr, body }`, cloning the head expression once (evaluation stays
in the shared arg reader, byte-identical to raw), the loop-variable
spellings once, and the body through the same `lower_bound_steps`
owner, so bound and raw stay 1:1 at every depth with no second walk;
`sync_env_needles` lists it under `false` (per-iteration frames pop,
so no persistent env mutation escapes); dispatch resolves the raw
body from the carried 1:1 raw `For` (a non-`For` raw step there is a
binder bug, failed closed on the existing
`dsl.eval.closure_missing_scope_diverged` key), stamps the bound
header site (the `declare` plus tag-resolution rule), and calls the
new `handlers::for_loop_bound` with the bundled
`handlers::ForLoopBound` (bound head plus body alongside its 1:1 raw
mirror plus borrowed spellings in one struct parameter, never
positional soup). Both raw `for_loop` and bound `for_loop_bound` ride
the single-owner `handlers::for_with` (head-expression evaluation,
list/map arm selection, per-iteration scope entry plus loop-variable
declarations, body run, scope restore, and the `Break`-consumes /
`Return`-propagates mapping live once; each caller passes only its
inner run over its own executor), with the restore-plus-mapping rule
extracted once more as `handlers::run_for_iteration` (both list and
map arms share it, so the rule lives once, not twice per executor).
Declare failures return before the restore, exactly like the raw
owner they replace (the error aborts the run, so no iteration
outlives it). The raw path is a verbatim mechanical ride (proven by
the untouched for suite, list indices plus map keys plus declaration
freshness, going green over the new owner). `Legacy(For)` fails
closed with the new `dsl.eval.bound_legacy_for` key via the one-line
delegator plus one gate-table arm. Unmigrated inner compounds keep
working inside bound `For` through the carried raw slice's `Legacy`
raw re-dispatch. Pins: `bound_for_serves_inner_embed` (parse `LET
$items` plus `FOR $x ... { ECHO "hi world" }`, tamper the retained
inner embed to `tampered world`, assert two tampered lines, so
lowering, enumeration, and per-item inner dispatch stay wired in one
pin; also asserts `sync_env_needles: false`);
`bound_for_binds_loop_var` (body reads `$x`, assert `a`/`b` lines,
pinning per-iteration declarations against live state);
`bound_for_iterates_map` (two-entry `MAP<STRING>`, assert sorted
`a=one`/`b=two` lines, pinning the map arm); `bound_for_consumes_break`
(parse `FOR` with a natural `BREAK` body, assert lowering produced the
inner `Break`, execute and assert `Done`); `bound_for_propagates_return`
(compile `FOR ... { ECHO "hi" }`, assert lowering produced the inner
`Echo`, swap the inner kind for `Return(7)`, assert `Flow::Return {
idx: 0, value: 7 }` escapes the bound `For`; a top-level `RETURN`
never compiles, so the signal is placed by hand while lowering of
`Return` rides the B20 pin); `bound_legacy_for_fails_closed` via the
shared script harness (a lone `FOR` over a list literal compiles at
top level). Neuters: lowering neuter (emit `Legacy(For)`) fails all
five serve pins at the fail-closed gate; skip-body dispatch neuter
emits empty output and fails the four serve asserts (the break pin
stays green, as documented complementary); break-propagate neuter
leaves the serve pins green and fails only the break pin;
return-swallow neuter leaves the serve pins green and fails only the
return pin; swapped key fails the fail-closed pin; byte-clean restores
verified (md5, `cp` restore, never `git checkout`). Ninety-nine bound
pins green. Gates: `cargo test --workspace --tests --no-fail-fast`
3103/0 across 69 suites, `cargo clippy --workspace --all-targets
--all-features -- -D warnings` clean, `cargo fmt --check` clean,
`cargo deny check` green (advisories ok, bans ok, licenses ok,
sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Slice B25 landed (committed as 8235fdad, Timeout bound end to end): the fifth
recursive body carrier and first deadline guard. `BoundStepKind` gains
`Timeout { duration: BoundArg, body: Vec<BoundStep> }`, pre-lowering
the duration once (resolution stays in the shared arg reader via the
existing `resolve_bound_arg_as_duration` owner, byte-identical to raw)
and the body through the same `lower_bound_steps` owner, so bound and
raw stay 1:1 at every depth with no second walk; `sync_env_needles`
lists it under `false` (the scoped body frame pops, so no persistent
env mutation escapes); dispatch resolves the duration through the
bound reader before touching the raw mirror, then resolves the raw
body from the carried 1:1 raw `Timeout` (a non-`Timeout` raw step there
is a binder bug, failed closed on the existing
`dsl.eval.closure_missing_scope_diverged` key), and calls the new
`handlers::timeout_bound` with the bound body plus its raw mirror
(positional, mirroring `isolated_bound`/`while_loop_bound` — no new
struct parameter, the deadline shape is only duration plus body).
Both raw `timeout` and bound `timeout_bound` ride the single-owner
`handlers::timeout_with` (watchdog arm, body run, disarm-plus-deadline
mapping live once; each caller passes only its inner run over its own
executor). The raw path is a verbatim mechanical ride (proven by the
untouched timeout suite — within-deadline completion, fast-error
pass-through, nested-func validation — going green over the new
owner). `Legacy(Timeout)` fails closed with the new
`dsl.eval.bound_legacy_timeout` key via the one-line delegator plus
one gate-table arm. Unmigrated inner compounds keep working inside
bound `Timeout` through the carried raw slice's `Legacy` raw
re-dispatch. Pins: `bound_timeout_serves_inner_embed` (two-phase:
parse `IMPORT [STD]` plus `LET $u: STRING = "s"` plus `TIMEOUT "bad{{
$u }}" { ECHO "hi world" }`; Phase 1 executes the untampered bound
and asserts rejection with the parser's invalid-duration key
`dsl.validation.invalid_timeout_duration`, proving the run reaches
duration resolution through the bound reader; then tamper both
retained embeds in place via the shared `tamper_bound_template` owner
(`"bad"` -> `"30"`, `"hi world"` -> `"tampered world"`) and Phase 2
runs the tampered bound green on a fresh `ExecState`, asserting
`"tampered world\n"`, so lowering, duration pre-lowering, and inner
dispatch stay wired in one pin; also asserts `sync_env_needles:
false`); `bound_timeout_propagates_flow` (compile `TIMEOUT 30s { ECHO
"hi" }`, assert lowering produced the inner `Echo`, swap the inner
kind for `Break`, assert `Flow::Break { idx: 0 }` escapes the bound
`Timeout` with the inner index; a top-level `BREAK` never compiles, so
the signal is placed by hand while lowering of `Break` rides the B20
pin); `bound_timeout_body_error_passes_through` (compile `TIMEOUT 30s
{ EXIT 3 }` naturally, assert `err.key()` is `dsl.eval.exit_requested`
plus the `EXIT` message plus the absence of the `TIMEOUT` deadline
prefix, pinning the shared disarm pass-through on the bound executor);
`bound_legacy_timeout_fails_closed` via the shared script harness (a
lone `TIMEOUT` with a literal duration compiles at top level).
Neuters: lowering neuter (emit `Legacy(Timeout)`) fails all three
serve pins at the fail-closed gate; constant-duration lowering neuter
(fixed `"30s"` template) keeps Phase 1 green and fails the
`expect_err`; stale-duration dispatch neuter (resolving the raw step's
`Arg` instead of the bound `duration`) keeps Phase 1 rejecting and
fails the Phase 2 green run with the invalid-duration key on `"bads"`;
skip-body dispatch neuter emits empty output and fails all three (the
flow pin gets `Done` instead of `Break`, the error pin goes green-run
instead of erring — documented complementary); swallow neuter
(`map(|_| Flow::Done)` in `timeout_with`) leaves the serve pin green
and fails only the flow pin; swapped key fails the fail-closed pin;
byte-clean restores verified (md5, `cp` restore, never `git checkout`).
One hundred three bound pins green. Gates: `cargo test --workspace --tests --no-fail-fast`
3107/0 across 69 suites, `cargo clippy --workspace --all-targets
--all-features -- -D warnings` clean, `cargo fmt --check` clean,
`cargo deny check` green (advisories ok, bans ok, licenses ok,
sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Slice B26 landed (committed as 398bec08, Fail bound end to end): the sixth
recursive body carrier and first post-body arg resolution. `BoundStepKind`
gains `Fail { code: Option<BoundArg>, message: Option<BoundArg>, body:
Vec<BoundStep> }`, pre-lowering the optional code plus message once
(resolution stays in the shared arg readers via the existing
`resolve_bound_arg_as_int` / `resolve_bound_arg` owners,
byte-identical to raw) and the body through the same
`lower_bound_steps` owner, so bound and raw stay 1:1 at every depth
with no second walk; `sync_env_needles` lists it under `false` (the
scoped body frame pops, so no persistent env mutation escapes);
dispatch resolves the raw body from the carried 1:1 raw `Fail` (a
non-`Fail` raw step there is a binder bug, failed closed on the
existing `dsl.eval.closure_missing_scope_diverged` key) and calls the
new `handlers::fail_bound` with the bundled `handlers::FailBound`
(optional bound code plus message alongside the bound body and its 1:1
raw mirror in one struct parameter, never positional soup). Both raw
`fail` and bound `fail_bound` ride the single-owner
`handlers::fail_with` (body run with stdout rerouted to the error
stream, non-`Done` body flow early-return, post-body code plus message
resolution, message print, exit through the shared `exit` path — the
reroute-plus-ordering rule lives once; each caller passes only its
inner run over its own executor and its arg resolution over its own
reader). The raw path is a verbatim mechanical ride (the reroute
comment block moves untouched into the owner; no dedicated raw FAIL
suite exists to regress, but the full workspace suite going green over
the new owner proves it). `Legacy(Fail)` fails closed with the new
`dsl.eval.bound_legacy_fail` key via the one-line delegator plus one
gate-table arm. Unmigrated inner compounds keep working inside bound
`Fail` through the carried raw slice's `Legacy` raw re-dispatch. Pins:
`bound_fail_serves_inner_embed` (parse `FAIL "boom" { ECHO "hi world"
}`, tamper the retained inner embed to `tampered world`, assert the
captured `err` sink reads `"tampered world\nboom\n"` with
`dsl.eval.exit_requested` code 1, so lowering, reroute, message, and
default-code exit stay wired in one pin; also asserts
`sync_env_needles: false`); `bound_fail_serves_code_embed` (two-phase:
parse `FAIL 7 { ECHO "cleanup" }`, Phase 1 asserts exit code 7,
tamper the retained code embed `"7"` -> `"9"` via the shared
`tamper_bound_template` owner, Phase 2 on a fresh state asserts exit
code 9); `bound_fail_serves_message_embed` (parse `LET $u: STRING =
"world"` plus `FAIL 1 "hello {{ $u }}"`, tamper the retained message
`"hello"` -> `"tampered"`, assert the `err` sink reads `"tampered
world\n"` with exit code 1); `bound_fail_propagates_flow` (compile
`FAIL "boom" { ECHO "hi" }`, assert lowering produced the inner
`Echo`, swap the inner kind for `Break`, assert `Flow::Break { idx: 0
}` escapes with no exit error); `bound_fail_body_mutation_reaches_code`
(compile `LET $c: INT = 1` plus `FAIL $c "boom" { $c = 7 }` naturally
— the two-arg form puts `$c` in code position, a lone `$c` would
parse as the message — and assert exit code 7, pinning the shared
body-first ordering on the bound executor);
`bound_legacy_fail_fails_closed` via the shared script harness (a lone
`FAIL` with a body compiles at top level). Neuters: lowering neuter
(emit `Legacy(Fail)`) fails all five serve pins at the fail-closed
gate; stale-code dispatch neuter (re-lowering the raw step's args at
dispatch) keeps Phase 1 green and fails the Phase 2 green run with
exit code 7 instead of 9; skip-body dispatch neuter fails all five
(flow pin gets exit instead of `Break`, the rest go green-run instead
of erring — documented complementary); swallow neuter (`map(|_|
Flow::Done)` in `fail_with`) leaves the serve pins green and fails
only the flow pin; reorder neuter (resolving args before the body)
leaves the serve pins green and fails only the ordering pin with exit
code 1 instead of 7; swapped key fails the fail-closed pin;
byte-clean restores verified (md5, `cp` restore, never `git
checkout`). One `cargo fmt` pass over the new dispatch arm (whitespace
only). One hundred nine bound pins green. Gates: `cargo test
--workspace --tests --no-fail-fast` 3113/0 across 69 suites, `cargo
clippy --workspace --all-targets --all-features -- -D warnings` clean,
`cargo fmt --check` clean, `cargo deny check` green (advisories ok,
bans ok, licenses ok, sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Slice B27 landed (committed as 51e2d6c8, Switch bound end to end): the seventh
recursive body carrier and second multi-branch selector. `BoundStepKind`
gains `Switch { discriminant: Option<Expr>, cases:
Vec<BoundSwitchCase>, default_body: Option<Vec<BoundStep>> }` with the
named `BoundSwitchCase { values: Vec<Expr>, body: Vec<BoundStep> }`
(never a bare tuple, so values and bodies cannot transpose), pre-lowering
the discriminant (when present) once by clone and every arm through the
same `lower_bound_steps` owner, so bound and raw stay 1:1 at every depth
with no second walk; `sync_env_needles` lists it under `false` (the
scoped arm frame pops, so no persistent env mutation escapes); dispatch
resolves every raw arm from the carried 1:1 raw `Switch` (a non-`Switch`
raw step there is a binder bug, failed closed on the existing
`dsl.eval.closure_missing_scope_diverged` key) and calls the new
`handlers::switch_run_bound` with the bundled `handlers::SwitchBound`
(bound discriminant plus arms alongside their 1:1 raw mirrors in one
struct parameter, never positional soup). Raw `switch_run` and bound
`switch_run_bound` share two single-owners: `select_switch_branch`
(guard order plus short-circuiting for both the discriminant and bare
modes, returning the winning arm index or `None`) and
`switch_body_flow` (the `Break`-consumes-into-`Done` mapping with
`Continue` plus `Return` propagating unexamined); each caller passes
only its guard view plus its inner run over its own executor. The raw
path is a verbatim mechanical ride (same evaluation calls in the same
order, same scoped runner args, same consume mapping) with no dedicated
raw SWITCH suite to regress, but the full workspace suite going green
over the new owners proves it. `Legacy(Switch)` fails closed with the
new `dsl.eval.bound_legacy_switch` key via the one-line delegator plus
one gate-table arm. Unmigrated inner compounds keep working inside bound
`Switch` through the carried raw slices' `Legacy` raw re-dispatch. Pins:
`bound_switch_serves_winning_arm_embed` (discriminant `"b"` matches the
second `CASE` of three plus `DEFAULT`, tamper the retained winning-arm
embed, assert `"tampered world\n"`, plus `sync_env_needles: false`);
`bound_switch_serves_bare_conditions` (no discriminant, second `CASE`
guard `$n > 1` truthy, tamper its embed, assert it — pinning the bare
mode on the bound executor); `bound_switch_serves_default_fallback`
(no value matches, tamper the retained `DEFAULT` embed, assert it —
pinning the `None` arm on the bound executor rather than a raw-runner
copy-paste); `bound_switch_no_arm_fires_done` (no match, no `DEFAULT`,
assert `Done` plus empty output); `bound_switch_consumes_break`
(natural `BREAK` in the winning arm, assert lowering produced the inner
`Break`, assert `Done` — no hand placement since `BREAK` parses inside
`SWITCH`, lowering of `Break` rides B20; plus `sync_env_needles:
false`); `bound_switch_propagates_return` (compile `SWITCH "a" { CASE
"a" { ECHO "hi" } }`, assert lowering produced the inner `Echo`, swap
the inner kind for `Return`, assert `Flow::Return` escapes with index 0
and value 42 — hand placement since top-level `RETURN` never compiles,
lowering of `Return` rides B20);
`bound_legacy_switch_fails_closed` via the shared script harness (a lone
discriminant `SWITCH` compiles at top level). Neuters: lowering neuter
(emit `Legacy(Switch)`) fails all six serve pins at the fail-closed
gate; skip-body dispatch neuter fails the four embed/return pins and
leaves the break plus no-arm pins green (both yield `Done` either way —
documented complementary); selection neuter (force `Some(0)`) fails the
winning, bare, default, and no-arm pins and leaves break plus return
green (both ride arm 0 — documented complementary); swallow neuter
(discard the body flow into `Done` in `switch_body_flow`) leaves the
serve pins green and fails only the return pin; swapped key fails the
fail-closed pin; byte-clean restores verified (md5, `cp` restore, never
`git checkout`). One `cargo fmt` pass over the new pins (whitespace
only). One hundred sixteen bound pins green. Gates: `cargo test
--workspace --tests --no-fail-fast` 3120/0 across 69 suites, `cargo
clippy --workspace --all-targets --all-features -- -D warnings` clean,
`cargo fmt --check` clean, `cargo deny check` green (advisories ok,
bans ok, licenses ok, sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Slice B28 landed (committed as a0aa8806, WithIo bound end to end): the eighth
single-command wrapper and first non-body compound. `BoundStepKind`
gains `WithIo { bindings: Vec<IoBinding>, cmd: Box<BoundStepKind> }`:
bindings clone verbatim (pipe endpoints are runtime `$var` lookups
against live state, never lowered) and the wrapped command lowers
through the same kind owner, so bound and raw stay 1:1 with no second
walk; `sync_env_needles` lists it under `false` (raw never syncs the
outer step either: the verbatim `matches!` names only `Env` /
`InheritEnv` / `IsolatedInheritEnv`, never the wrapper). Two
single-owner extractions carry the slice. First, `lower_bound_steps`
splits into the per-step header lifter plus the new `lower_bound_kind`
kind-structure owner (one `StepKind` in, one `BoundStepKind` out);
top-level steps and the wrapped command ride the same owner, and the
`WithIo` arm rides it recursively. Second, the bound dispatch match
moves out of the `execute_bound_inner` closure into the new
`steps::dispatch_bound_kind` (bundled `steps::BoundDispatch`: bound
kind plus 1:1 raw mirror plus enclosing step for fail-closed
coordinates plus assertion generation plus index); the top-level loop
rides it per step and the wrapper rides it for the wrapped command,
so inner dispatch never duplicates the match. The move is mechanical
(`steps[step_idx]` to the carried `raw`, `step_idx` / `step_generation`
to `idx` / `generation`, plus a clippy-driven `{ idx }` shorthand on
the two flow arms) and the full lib suite stays green on the moved
match before any new arm lands. Dispatch resolves the raw command from
the carried 1:1 raw `WithIo` (a non-`WithIo` raw step there is a binder
bug, failed closed on the existing
`dsl.eval.closure_missing_scope_diverged` key) and calls the new
`handlers::with_io_bound` with the bundled `handlers::WithIoBound`
(bound bindings plus command alongside the raw mirror command and the
enclosing step plus parent identity in one struct parameter, never
positional soup). Raw `with_io` is untouched; bound `with_io_bound`
shares the same `resolve_io_streams` plus `tty_request` owners with the
raw mirror command as the shape probe (single owner stays on
`StepKind`: bound and raw are 1:1 by construction, so the
`run_terminated` judgment is byte-identical), builds the inner `StepCtx`
with the resolved streams plus the outer site, and dispatches the inner
bound kind with the raw mirror through `dispatch_bound_kind` (an
unmigrated inner rides its `Legacy` raw re-dispatch). Assertion
generation plus index ride the parent's, so wrapped asserts key the
same windows as raw; `Flow` propagates unexamined, exactly like raw.
`Legacy(WithIo)` fails closed with the new
`dsl.eval.bound_legacy_with_io` key via the one-line delegator plus one
gate-table arm. Pins: `bound_with_io_serves_inner_embed` (pipe
round-trip `ECHO` / `READ_LINE` / trailing `ECHO` to the captured sink,
tamper the retained inner embed, assert `"tampered world\n"`, plus
`sync_env_needles: false`); `bound_with_io_threads_stdin_to_assert` (a
wrapped `ASSERT_CONTAINS stdout` with piped stdin consumes the pipe
through Mode 1 and forwards `"hello\n"` to the sink, assert it —
pinning stdin resolution plus bound assert dispatch; stream-content
windows cannot serve pins in this harness because explicit sinks bypass
the tee that feeds them, so Mode 1 is the load-bearing shape);
`bound_with_io_compound_inner_dispatches_bound` (wrapped `WHILE` with
a tampered loop embed, assert the pipe round-trips it — pinning the
nested bound-plus-raw pairing through the wrapper);
`bound_with_io_legacy_inner_rides_raw` (wrapped `Call` of a `VOID`
func stays `Legacy`, assert the pipe round-trips `"hi world\n"` —
pinning the raw re-dispatch with resolved streams);
`bound_with_io_propagates_return` (hand-swapped inner `Return`, assert
`Flow::Return` escapes with the outer index 1 and value 42 — the parser
never nests `RETURN` under `WITH_IO`, so hand placement mirrors B27
while proving parent-identity threading);
`bound_legacy_with_io_fails_closed` via the hand-held harness (a
`WITH_IO` step needs a pipe declaration, so no one-line script form
serves the shared harness). Neuters: lowering neuter (emit
`Legacy(WithIo)`) fails all five serve pins at the fail-closed gate;
skip-inner neuter fails all five (the return pin gets `Done`);
stale-inner neuter (raw single-step dispatch of the raw command) fails
the two embed pins plus return and leaves the legacy-inner plus
stdin-assert pins green (raw is the legacy path, the raw assert rides
identical streams — documented complementary); wrong-index neuter
(`idx + 1`) fails only the return pin (idx 2 vs 1) and leaves the rest
green (no other pin observes the index — documented complementary);
swapped key fails the fail-closed pin; byte-clean restores verified
(md5, `cp` restore, never `git checkout`). One mid-slice repair: the
mechanical match move first landed with stale splice indices (two
edits above the splice point shifted positions); the damage was
localized to the call site, repaired to the intended text, and verified
by the green suite plus diff review. Two `cargo fmt` passes (match
reindent, pin whitespace). One hundred twenty-two bound pins green.
Gates: `cargo test --workspace --tests --no-fail-fast` 3126/0 across 69
suites, `cargo clippy --workspace --all-targets --all-features -- -D
warnings` clean, `cargo fmt --check` clean, `cargo deny check` green
(advisories ok, bans ok, licenses ok, sources ok), `cargo doc
--workspace --no-deps --document-private-items` clean..

Slice B29 landed (committed as f76f9f29, Call bound end to end): the ninth
statement leaf. `BoundStepKind` gains `Call { name: String, args:
Vec<Expr> }`: the name plus argument expressions clone once
(evaluation stays in the shared `call_func_value` owner,
byte-identical to raw); the callee body stays raw until `FUNC`
migrates, so bound dispatch reuses the existing raw body path with no
second walk. `sync_env_needles` lists it under `false` (a statement
call mutates no env). Dispatch needs no raw mirror (no body, no spans
to carry): the arm calls `handlers::call_func_value` and discards the
return value, exactly like the raw statement arm. `Legacy(Call)` fails
closed with the new `dsl.eval.bound_legacy_call` key via the one-line
delegator plus one gate-table arm. Pins: `bound_call_serves_bound_args`
(`FUNC GREET($who: STRING)` echoing its param, tamper the retained
bound arg to `"tampered world"`, assert the sink serves it — proving
bound args dispatch, plus `sync_env_needles: false`; the retained name
asserts `ends_with("GREET")` since the closure qualifies the spelling
to `SCRIPT::GREET`); `bound_call_zero_arg_dispatches` (no-arg `HELPER`
echoing `"called"`, assert lowering plus sink — proving the empty-arity
path through the shared owner; the `Legacy(FuncDef)` definition arm
runs first so registration precedes the bound call); `bound_legacy_call_fails_closed`
via the hand-held harness (a bare `CALL` needs its `FUNC` first, so no
single-step script form serves the shared harness). Neuters: lowering
neuter (emit `Legacy(Call)`) fails both serve pins at the fail-closed
gate; skip-call neuter fails both (empty output); swapped key fails the
fail-closed pin; byte-clean restores verified (md5, `cp` restore, never
`git checkout`). One mid-slice churn disclosed: B28's
`bound_with_io_legacy_inner_rides_raw` asserted the wrapped `Call`
stayed `Legacy`; with `Call` migrated the inner lowers to bound, so the
pin is retired in place as `bound_with_io_bound_call_inner_rides_bound`
(asserting the `Call` inner plus the same pipe round-trip — the
legacy-inner coverage for `Call` is superseded, remaining legacy-inner
coverage rides future `AsyncBlock`/`RemoteBlock`/import slices). One
hundred twenty-five bound pins green (122 + 3 new; the retired pin
renames in place, count neutral). Gates: `cargo test --workspace
--tests --no-fail-fast` 3129/0 across 69 suites, `cargo clippy
--workspace --all-targets --all-features -- -D warnings` clean,
`cargo fmt --check` clean, `cargo deny check` green (advisories ok,
bans ok, licenses ok, sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Slice B30 landed (committed as 9577c01f, ImportFile plus ImportFuncs bound end
to end): the tenth plus eleventh import leaves, grouped in one slice
(they share the `run_import` owner, like B19 grouped `Bind` plus
`BindAwait`). `BoundStepKind` gains `ImportFile { path: String, alias:
String }` plus `ImportFuncs { path: String, alias: Option<String>,
func_names: Vec<String>, type_names: Vec<String> }`: every field clones
once (resolution plus loading stay in the shared import owner,
byte-identical to raw); the loaded body stays raw until `FUNC`
migrates, so bound dispatch reuses the existing raw body path with no
second walk, exactly like `Call`. `sync_env_needles` lists both under
`false` (imports mutate no env). Dispatch needs no raw mirror (no
body, no spans to carry): each arm borrows its owned strings straight
into `handlers::run_import` (`StepImport::Full` plus `Harvest`) and
returns `Done`, exactly like the raw flow-table pre-pass.
`Legacy(ImportFile)` plus `Legacy(ImportFuncs)` fail closed with the
new `dsl.eval.bound_legacy_import_file` plus
`dsl.eval.bound_legacy_import_funcs` keys via one-line delegators plus
two gate-table arms. Pins: `bound_import_file_serves_bound_path`
(single `IMPORT ["lib.oxfile" AS L]` plus `LET $got = L::GREET()`
plus `ECHO`, assert lowered path plus alias verbatim plus
`sync_env_needles: false`, execute and assert `"original"`, proving
the bound arm reaches the shared owner); `bound_import_funcs_serves_bound_path`
(single aliased harvest `IMPORT [GREET FROM "lib.oxfile" AS L]`,
assert lowered path plus alias plus `["GREET"]` plus empty types plus
`sync_env_needles: false`, execute and assert `"original"`);
`bound_legacy_import_file_fails_closed` plus
`bound_legacy_import_funcs_fails_closed` via the hand-held harness
(the shared harness would need the lib file at closure-compile time).
No tamper surface, disclosed: the unit key is precomputed once at
closure time (harvest-bindings-once rule), so a retargeted path would
bypass the retained type tables (`closure_missing`) or alias
registration (`call_unknown`) instead of proving bound service; the
pins ride the no-tamper serve shape (like `bound_call_zero_arg`)
while lowering-plus-skip neuters prove both stages load-bearing.
Neuters: per-kind lowering neuters (emit `Legacy`) each fail their own
serve pin at the fail-closed gate and leave the sibling green
(documented complementary); per-kind skip neuters fail their serve
pin (unknown-function); swapped file key fails its fail-closed pin;
byte-clean restores verified (md5, `cp` restore, never `git
checkout`). One hundred twenty-nine bound pins green (125 + 4 new).
Gates: `cargo test --workspace --tests --no-fail-fast` 3133/0 across
69 suites, `cargo clippy --workspace --all-targets --all-features -- -D
warnings` clean, `cargo fmt --check` clean, `cargo deny check` green
(advisories ok, bans ok, licenses ok, sources ok), `cargo doc
--workspace --no-deps --document-private-items` clean.

Slice B31 landed (committed as 16ca6b14, WithIoBlock bound end to end): the
twelfth error-only leaf. `BoundStepKind` gains `WithIoBlock {
bindings: Vec<IoBinding> }`: bindings clone verbatim (pipe endpoints
resolve against live state at dispatch, never lowered) and dispatch
fails closed through the shared `handlers::with_io_block` owner,
byte-identical to raw (always `dsl.eval.with_io_unexpanded`).
`sync_env_needles` lists it under `false` (raw never syncs the outer
step either: the verbatim `matches!` names only `Env` /
`InheritEnv` / `IsolatedInheritEnv`). Dispatch needs no raw mirror
(no body, no spans to carry): the arm borrows its owned bindings
straight into `with_io_block` with the carried generation plus index
and returns `Done` on the unreachable success path, exactly like the
raw error arm. `Legacy(WithIoBlock)` fails closed with the new
`dsl.eval.bound_legacy_with_io_block` key via one-line delegator plus
one gate-table arm. Pins: `bound_with_io_block_serves_unexpanded_error`
(hand-built raw `WithIoBlock` with empty bindings, assert lowered
bindings length plus `sync_env_needles: false`, execute and assert the
`with_io_unexpanded` key, proving the bound arm reaches the shared
owner); `bound_legacy_with_io_block_fails_closed` via the hand-held
harness (the parser never emits a valid top-level block marker).
Neuters: lowering neuter (emit `Legacy`) fails the serve pin at the
fail-closed gate; skip-block neuter (`Ok(Done)`) fails the serve pin
(success instead of the unexpanded error); swapped `WithIo` key fails
the fail-closed pin; byte-clean restores verified (md5, `cp` restore,
never `git checkout`). Review follow-up (uncommitted): seed one
`IoBinding` (`stdout=$p`) in the serve pin and assert equality
against the lowered slice, so `"block bindings copy verbatim"`
distinguishes `clone()` from `vec![]`. One hundred thirty-one bound
pins green (129 + 2 new). Gates: `cargo test --workspace --tests
--no-fail-fast` 3135/0 across 69 suites, `cargo clippy --workspace
--all-targets --all-features -- -D warnings` clean, `cargo fmt
--check` clean, `cargo deny check` green (advisories ok, bans ok,
licenses ok, sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Slice B32 landed (committed as 16ca6b14, BindCapture bound end to end): the
thirteenth capture leaf and first `Bind` rhs split beyond B19.
`BoundStepKind` gains `BindCapture { var: String, decl_type: String,
is_const: bool, cmd: Box<BoundStepKind> }`: the header clones once
and the single command lowers through the same kind owner, so bound
and raw stay 1:1 with no second walk; `sync_env_needles` lists it
under `false` (a capture declaration mutates no env needles, exactly
like `Bind`/`BindAwait`). Dispatch resolves the raw capture command
from the carried 1:1 raw `Bind` (a non-`Capture` raw step there is a
binder bug, failed closed on the existing
`dsl.eval.closure_missing_scope_diverged` key) and calls the new
`handlers::assign_capture_bound` with the bundled
`handlers::AssignCaptureBound` (bound plus raw commands alongside the
header, generation, index, site, plus the enclosing step for
fail-closed coordinates in one struct parameter, never positional
soup). Raw `assign_capture` and bound `assign_capture_bound` share
one single-owner driver plus four shared helpers: `assign_capture_with`
(the `RETURN`-payload shortcut for `CALL` plus whole-file `IMPORT`
with stdout-pipe guard, deadline arm/disarm, stream resolution, spill
buffer, flow mapping, strict UTF-8 drain, and binding declaration in
one place); `merge_io_layers`, `resolve_io_streams` plus the terminal
rule (raw mirror as the shape probe, so `run_terminated` stays on
`StepKind`), `arm_deadline`/`disarm_deadline` (tightest-deadline
wins), and `call_func_value`/`import_file` live inside that driver,
never restated per executor. Each caller passes only three things:
its peel over its own kind (`peel_capture_command` over `StepKind`
with `resolve_arg_as_duration`, `peel_capture_bound` over
`BoundStepKind` with `resolve_bound_arg_as_duration`) returning the
shared `PeeledCapture` (no `PeeledCaptureBound` twin: neither enum
carries a kind, both carry identical `&str`/`&[Expr]`/`Vec<IoBinding>`
slices, so one enum serves both peels), the raw command for the shape
probe, and its inner run over its own executor (`execute_single_step`
for raw, `dispatch_bound_kind` for bound) as a `run_sink` closure.
The sink path runs the bound inner through `dispatch_bound_kind` with
the capture sink (an unmigrated inner rides its `Legacy` raw
re-dispatch); `Flow` maps exactly like raw (`Break`/`Continue`/`Return`
outside their context fail with the same capture-flow keys). Amend
(uncommitted): deleted the `PeeledCaptureBound` twin and the 180-line
`assign_capture_bound` copy-paste; factored `CaptureHeader` plus
`assign_capture_with`; reduced raw to peel plus driver plus
single-step run, bound to peel plus driver plus bound-kind run
(`run_sink` takes `StepCtx` by value: bound forwards it directly,
raw moves its fields into `SingleStepArgs`, no clones);
re-verified lowering neuter plus all five workspace gates.
`Legacy(Bind Capture)` fails
closed with the new `dsl.eval.bound_legacy_bind_capture` key via
one-line delegator plus one gate-table arm; the remaining `Async` rhs
is now an explicit `Legacy` arm (no wildcard), documenting the last
`Bind` shape. Pins: `bound_bind_capture_serves_sink_embed`
(`LET $got = ECHO "hi world"` plus `WRITE`, tamper the retained
inner embed to `"tampered world"`, assert the file reads
`"tampered world\n"` with `sync_env_needles: false`);
`bound_bind_capture_serves_call_return` (`FUNC GREET` returning its
arg plus `LET $got = TIMEOUT 10s GREET("hi world")`, the only direct
shape parsing a call as a capture command, tamper the retained call
arg inside the timeout body, assert `"tampered world"`, pinning the
`RETURN`-payload fast path plus the bound deadline peel);
`bound_legacy_bind_capture_fails_closed` via the hand-held harness.
Neuters: lowering neuter (emit `Legacy`) fails both serve pins at the
fail-closed gate; skip neuter (`Ok(Done)`) fails both (unbound
`$got` fails the trailing write); swapped `BindAwait` key fails the
fail-closed pin; byte-clean restores verified (md5, `cp` restore,
never `git checkout`). One clippy repair (collapse nested `if let`
in the call pin to a let-chain, no `allow`). One hundred thirty-four
bound pins green (131 + 3 new). Gates: `cargo test --workspace
--tests --no-fail-fast` 3138/0 across 69 suites (lib 843/0),
`cargo clippy --workspace --all-targets --all-features -- -D
warnings` clean, `cargo fmt --check` clean, `cargo deny check` green
(advisories ok, bans ok, licenses ok, sources ok), `cargo doc
--workspace --no-deps --document-private-items` clean.

Slice B33 landed (committed as c0e04c47, BindAsync bound end to end): the
fourteenth `Bind` leaf and the last `Bind` rhs beyond B19/B32, so the
`Bind` rhs match is now exhaustive over all four shapes
(`Expr`/`Await`/`Capture`/`Async`) with no wildcard. `BoundStepKind`
gains `BindAsync { var: String, decl_type: String, is_const: bool,
body: Vec<BoundStep> }`: the header clones once and the task body
lowers through the same steps owner, so bound and raw stay 1:1 at
every depth; `sync_env_needles` lists it under `false` (a
task-spawn declaration mutates no env needles, exactly like
`Bind`/`BindAwait`/`BindCapture`). Dispatch resolves the raw async
body from the carried 1:1 raw `Bind` (a non-`Async` raw step there is
a binder bug, failed closed on the existing
`dsl.eval.closure_missing_scope_diverged` key) and calls the new
`handlers::assign_async_bound` with the bundled
`handlers::AssignAsyncBound` (bound plus raw bodies alongside the
header plus site in one struct parameter, never positional soup).
Raw `dispatch_assign_async` and bound `assign_async_bound` share one
single-owner driver plus three shared pieces: `assign_async_with`
(task-id allocation, keeper pre-allocation, state fork plus
pipe-escape marking, shared-writer tee wiring, slot guard plus
keepalive, entry channel, thread spawn, `Flow`-to-result mapping,
registry insert, and handle declaration in one place);
`AsyncHeader` (header bundle) plus `AsyncWorker` (owned worker
bundle crossing the thread boundary); `pin_async_keepers` plus
`body_returns_value` over the raw mirror. Each caller passes only
three things: its header, the owned raw body, and its body runner
over its own executor (`execute_steps` for raw,
`execute_bound_program` for bound) as a `run_body` closure. The
owner pins keepers over the owned raw body before the spawn and
moves that same allocation into the thread, loaning it to the
runner: keeper discharge is pointer-gated on the raw slice, so
pinning one allocation and running over a copy would never match
and the consumer would hang on EOF (this exact shape hung
`async_self_referential_write_then_read_sees_eof` for 39 minutes in
review; the owned-body fix clears it in 0.08s). The bound runner
owns only its bound body vec; no caller clones across the boundary
twice. `assign_async_bound` checks `body.len() != raw_body.len()`
before any spawn side effect and fails closed synchronously on the
scope-divergence key (a deferred worker error would be lost if the
handle is cancelled or never awaited); the same 1:1 contract as the
branch carriers. `Legacy(Bind Async)` fails closed with the new
`dsl.eval.bound_legacy_bind_async` key via one-line delegator plus
one gate-table arm. Pins:
`bound_bind_async_serves_return_value` (`HANDLE<STRING>` task
returning `"served"`, `AWAIT` plus trailing `WRITE`, tamper the
retained bound `RETURN` literal to `"tampered"`, assert the file
reads `"tampered"`); `bound_bind_async_serves_body_leaf`
(`HANDLE<VOID>` task writing a file, tamper the retained bound
`WRITE` contents embed, assert the file reads the tampered bytes,
pinning a non-`RETURN` bound leaf plus the `Done` tail in the
worker); `bound_legacy_bind_async_fails_closed` via the shared
hand-held harness;
`bound_bind_async_diverged_mirror_fails_closed` (two raw steps,
truncated bound body, assert the divergence key plus `$t` stays
undeclared, pinning the synchronous gate: without it the worker's
late length check still errors at `AWAIT` time after spawning, so
the pin observes no-spawn). Neuters: lowering neuter (emit `Legacy`)
fails all three dispatch pins at the fail-closed gate; skip neuter
(no-op dispatch) fails all three (`$t` unbound, `AWAIT` fails, no
file); swapped-key neuter (capture key on the async gate arm) fails
the fail-closed pin; length-gate neuter fails the divergence pin on
the handle-declared assert; byte-clean restores verified (forward
re-application plus `md5`, never `git checkout`). One hundred
thirty-eight bound pins green (134 + 4 new). Gates: `cargo test
--workspace --tests --no-fail-fast` 3142/0 across 69 suites (lib
847/0), `cargo clippy --workspace --all-targets --all-features --
-D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok), `cargo doc
--workspace --no-deps --document-private-items` clean.

Slice B34 landed (committed as e09d1ea8, AsyncBlock bound end to end): the
fifteenth statement leaf, leaving `FuncDef` plus `RemoteBlock` as the
last `Legacy` residents. `BoundStepKind` gains `AsyncBlock { body:
Vec<BoundStep> }`: the body lowers through the same steps owner, so
bound and raw stay 1:1 at every depth; `sync_env_needles` lists it
under `false` (a fire-and-forget spawn mutates no env needles: the
worker runs forked with subshell isolation, exactly like
`BindAsync`). Dispatch resolves the raw body from the carried 1:1
raw `AsyncBlock` (a non-`AsyncBlock` raw step there is a binder bug,
failed closed on the existing
`dsl.eval.closure_missing_scope_diverged` key) and calls the new
`handlers::async_block_bound` with the bundled
`handlers::AsyncBlockBound` (bound plus raw bodies in one struct
parameter, never positional soup). Raw `dispatch_async_block` and
bound `async_block_bound` share one single-owner driver:
`async_block_with` (task-id allocation for the keeper-walk
perspective only, keeper pre-allocation, state fork plus
pipe-escape marking, stream wiring, slot guard plus keepalive,
thread spawn, the flow-crosses-async mapping, `bg_children`
registration in one place); each caller passes only the owned raw
body and its body runner over its own executor (`execute_steps` for
raw, `execute_bound_program` for bound) as a `run_body` closure.
The owner pins keepers over the owned raw body before the spawn and
moves that same allocation into the thread, loaning it to the
runner: keeper discharge is pointer-gated on the raw slice, so
pinning one allocation and running over a copy would never match
and the consumer would hang on EOF (the B33-owned-body fix, reused
here; the raw path keeps its single clone at the call site,
byte-identical). The bound runner owns only its bound body vec; no
caller clones across the boundary twice. `async_block_bound`
checks `body.len() != raw_body.len()` before any spawn side effect
and fails closed synchronously on the scope-divergence key (a
deferred worker error would surface only when the background join
reaps it, after later steps already ran); the same 1:1 contract as
the branch carriers. `Legacy(AsyncBlock)` fails closed with the new
`dsl.eval.bound_legacy_async_block` key via one-line delegator plus
one gate-table arm. Pins:
`bound_async_block_serves_body_leaf` (`ASYNC` block writing a file,
tamper the retained bound `WRITE` contents embed, reap at program
end via `wait_at_end`, assert the file reads the tampered bytes,
pinning a bound leaf plus the `Done` tail in the worker);
`bound_legacy_async_block_fails_closed` via the shared hand-held
harness;
`bound_async_block_diverged_mirror_fails_closed` (two raw steps,
truncated bound body, trailing `WRITE marker.txt`, assert the
divergence key plus the marker absent, pinning the synchronous
gate: without it the worker's late length check still errors the
same key at reap time but only after the marker lands, so the pin
observes no-spawn). Neuters: lowering neuter (emit `Legacy`) fails
serve plus diverged at the fail-closed gate; skip neuter (no-op
dispatch) fails serve (no file) plus diverged (`expect_err` sees
`Ok`); swapped-key neuter (bind-async key on the async-block gate
arm) fails the fail-closed pin; length-gate neuter fails the
divergence pin on the marker-absent assert; byte-clean restores
verified (forward re-application plus `md5`, never `git checkout`).
One rustfmt reflow of the new raw caller (no hand formatting, no
`allow`). One hundred forty-one bound pins green (138 + 3 new).
Gates: `cargo test --workspace --tests --no-fail-fast` 3145/0 across
69 suites (lib 850/0), `cargo clippy --workspace --all-targets
--all-features -- -D warnings` clean, `cargo fmt --check` clean,
`cargo deny check` green (advisories ok, bans ok, licenses ok,
sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Slice B35 landed (committed as 39d4a34c, RemoteBlock bound end to end): the
sixteenth statement leaf, leaving `FuncDef` as the last `Legacy`
resident. `BoundStepKind` gains `RemoteBlock { target: String,
vars: Vec<String>, env: Vec<String>, body: Vec<BoundStep> }`: the
header clones verbatim (target plus declared names are runtime
lookups against live state, never lowered) and the body lowers
through the same steps owner, so bound and raw stay 1:1 at every
depth; `sync_env_needles` lists it under `false` (guest sealing
unwinds through the normal scope machinery, exactly like raw).
Dispatch resolves the raw body from the carried 1:1 raw
`RemoteBlock` (a non-`RemoteBlock` raw step there is a binder bug,
failed closed on the existing
`dsl.eval.closure_missing_scope_diverged` key) and calls the new
`handlers::remote_bound` with the bundled
`handlers::RemoteBound` (header borrows plus bound plus raw bodies
in one struct parameter, never positional soup). `remote_bound`
checks `body.len() != raw_body.len()` before any remote side
effect (session lookup, header resolution, transfer staging,
transport) and fails closed synchronously on the scope-divergence
key: host mode would otherwise ship raw text the bound body no
longer matches; the same 1:1 contract as the branch carriers.
Guest mode dispatches the bound body locally through the new
`steps::execute_bound_scoped_remote_body` (same scoped machinery
plus the remote-crosses flow mapping as the raw
`execute_scoped_remote_body`, over the existing `BoundProgramArgs`
bundle, so no new positional soup and no new lint override); host
mode delegates to the shared `remote::run_remote_block` with the
raw mirror (script render plus transfer declarations plus transport
read raw, byte-identical). `Legacy(RemoteBlock)` fails closed with
the new `dsl.eval.bound_legacy_remote_block` key via one-line
delegator plus one gate-table arm. Pins:
`bound_remote_block_serves_body_leaf` (guest mode `REMOTE` with a
declared var, tamper the retained bound `WRITE` contents embed plus
verbatim header asserts, assert the file reads the tampered bytes,
pinning a bound leaf under the guest scope frame);
`bound_legacy_remote_block_fails_closed` via the shared hand-held
harness;
`bound_remote_block_diverged_mirror_fails_closed` (two raw steps,
truncated bound body, host mode with no session, assert the
divergence key: without the gate the lookup falls through to the
`remote_no_session` bail, so the key itself observes synchronicity).
Neuters: lowering neuter (emit `Legacy`) fails serve plus diverged
at the fail-closed gate; skip neuter (no-op dispatch) fails serve
(no file) plus diverged (`Ok` vs `expect_err`); swapped-key neuter
(async-block key on the remote gate arm) fails the fail-closed pin;
length-gate neuter fails the divergence pin on the key
(`remote_no_session` leaks through); byte-clean restores verified
(forward re-application plus `md5`, never `git checkout`). One
rustfmt reflow of the new guest branch (no hand formatting, no
`allow`). One hundred forty-four bound pins green (141 + 3 new).
Gates: `cargo test --workspace --tests --no-fail-fast` 3148/0 across
69 suites (lib 853/0), `cargo clippy --workspace --all-targets
--all-features -- -D warnings` clean, `cargo fmt --check` clean,
`cargo deny check` green (advisories ok, bans ok, licenses ok,
sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Slice B36 landed (committed as 9825b606, FuncDef bound end to end): the
fifteenth and final definition leaf, leaving zero unmigrated
`StepKind` families. `BoundStepKind` gains `FuncDef { name: String,
params: Vec<SpelledParam>, return_type: String, is_async: bool,
body: Vec<BoundStep> }`: the header clones verbatim (name plus param
spellings plus return spelling plus async flag resolve at definition
time through the shared signature owner, never lowered; docs ride
parser-only and never lower) and the body lowers through the same
steps owner, so bound and raw stay 1:1 at every depth;
`sync_env_needles` lists it under `false` (definitions bind names,
never assertion windows). Dispatch resolves the raw body from the
carried 1:1 raw `FuncDef` (a non-`FuncDef` raw step there is a binder
bug, failed closed on the existing
`dsl.eval.closure_missing_scope_diverged` key) and calls the new
`handlers::func_def_bound` with the bundled
`handlers::FuncDefBound` (header borrows plus bound plus raw bodies
plus site in one struct parameter, never positional soup).
`func_def_bound` checks `body.len() != raw_body.len()` before any
registry side effect (signature resolution, jail sealing, entry
insert) and fails closed synchronously on the scope-divergence key:
registering raw text the bound body no longer matches would split
definition from execution; the same 1:1 contract as the branch
carriers. Definition stores both mirrors: `FuncDefData` gains
`bound_body: Option<Arc<[BoundStep]>>` (`Some` for bound
definitions, `None` for never-bound paths which run raw), threaded
through `define_script`/`define_file_func` plus the `DefineFunc`
bundle (raw dispatch passes `None`). File harvests, whole-file
imports, and frame-walk materializations resolve the bound mirror
through the new `RetainedClosure::bound_func_body` single owner
(exact site-plus-name match over the retained bound steps, `Arc`
shared, `None` on miss), so every registration path shares one
lookup and can never disagree. Call-time execution dispatches bound
when present (`execute_bound_program` over the carried raw body for
length plus needle bookkeeping, else the raw body), sharing the
`Flow`-to-value mapping with raw through the new `map_call_body_flow`
single owner (`Done` yields `""`, `Return` yields its value, stray
`Break`/`Continue` become step-numbered call-crosses errors naming
the callee). `Legacy(FuncDef)` fails closed with the new
`dsl.eval.bound_legacy_func_def` key via one-line delegator plus one
gate-table arm. The lowering match and the `Legacy` gate table are
now exhaustive with no wildcards (the compiler proved zero
unmigrated families: both `_` arms were unreachable): the dead
fallbacks delete, the 57 gate arms collapse to tail expressions (one
`cargo fmt` reflow for two overlong lines, no hand formatting, no
`allow`), and the `Legacy` variant plus its table plus their pins
delete in the raw-retirement slice. `Call`/`Import` comments updated
(the callee body dispatches bound when the definition stored one;
imported bodies resolve bound through retention). Pins:
`bound_func_def_serves_body_leaf` (define plus call `GREET`, tamper
the retained bound `WRITE` contents embed plus verbatim header
asserts, assert the file reads the tampered bytes, pinning a bound
leaf under the callee scope frame);
`bound_legacy_func_def_fails_closed` via the shared hand-held
harness;
`bound_func_def_diverged_mirror_fails_closed` (two raw steps,
truncated bound body, assert the divergence key plus the trailing
marker absent: the gate fires before any registry side effect).
Neuters: lowering neuter (emit `Legacy`) fails serve plus diverged
at the fail-closed gate; skip neuter (no-op dispatch) fails serve
(call-unknown, no registration) plus diverged (`Ok` vs
`expect_err`); swapped-key neuter (remote-block key on the funcdef
gate arm) fails the fail-closed pin; length-gate neuter fails the
divergence pin (registers, marker written); byte-clean restores
verified (`md5`, never `git checkout`). One hundred forty-seven
bound pins green (144 + 3 new). Gates: `cargo test --workspace
--tests --no-fail-fast` 3151/0 across 69 suites (lib 856/0),
`cargo clippy --workspace --all-targets --all-features -- -D
warnings` clean, `cargo fmt --check` clean, `cargo deny check` green
(advisories ok, bans ok, licenses ok, sources ok), `cargo doc
--workspace --no-deps --document-private-items` clean.

B36 amend (committed as 9825b606): the review found `bound_func_body`
unpinned (all prior pins rode entry-unit definitions through
`func_def_bound`, which builds `Some` directly and never calls the
lookup, while `execute_call_entry` silently falls back to raw when
`bound_body` is `None`). New pin
`bound_imported_func_serves_retained_bound_body`: seeds a lib
exporting `GREET`, whole-file imports it, tampers the retained bound
`RETURN` embed inside the *library* unit's `FuncDef` body (raw still
renders "original"), calls `L::GREET()`, and asserts the tampered
value plus a `Some` bound body on the canonical entry. Neuter (lookup
returns `None` unconditionally) fails the pin serving raw "original",
proving the import and frame-walk paths share the retained lookup
instead of silently running raw; byte-clean restore verified (`md5`,
never `git checkout`). `is_async` audit: no separate async-func
spawn path exists (`is_async` is definition metadata only, read at
execution solely in a `let _`; the static check gates `HANDLE`
returns), so every script call funnels through `execute_call_entry`
and the bound-body branch covers `is_async: true` functions with no
extra threading. One `cargo fmt` reflow (long `find_map`
condition), no hand formatting, no `allow`. One hundred forty-eight
bound pins green (147 + 1 new). Gates re-run on the amended tree:
`cargo test --workspace --tests --no-fail-fast` 3152/0 across 69
suites (lib 857/0), `cargo clippy --workspace --all-targets
--all-features -- -D warnings` clean, `cargo fmt --check` clean,
`cargo deny check` green (advisories ok, bans ok, licenses ok,
sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Closeout ledger (docs-only stamp, tree otherwise at 9825b606):
B1-a 50cb3605, B1-b bdcae61e, B2 7686fffb, B3 7686fffb
(shared Env-plus-Run commit), B4 360ad9c2, B5 360ad9c2
(shared Workdir/Mkdir-plus-Exit/Sleep commit), B6 b95681e1,
B7 01ae7c78, B8 744d22e8, B9 f24aeb34, B10 f24aeb34
(shared Ls/Read/Archive/Unarchive-plus-CopyGit commit), B11 8c89a674,
B12 86b62088, B13 cd20bb2f, B14 d7e4c01b, B15 5d8b7252,
B16 5d8b7252 (shared RunExec-plus-ListAppend commit), B17 d75a3536,
B18 dc5b4ff0, B19 9f07a93c, B20 2c7280d1, B21 ff82ef09,
B22 87e4e781, B23 9b0308da, B24 9b0308da (shared If-plus-For
commit), B25 8235fdad, B26 398bec08, B27 51e2d6c8, B28 a0aa8806,
B29 f76f9f29, B30 9577c01f, B31 16ca6b14, B32 16ca6b14
(shared WithIoBlock-plus-BindCapture commit), B33 c0e04c47,
B34 e09d1ea8, B35 39d4a34c, B36 9825b606 (includes the
`bound_func_body` amend pin).

Raw-retirement slice R1 landed (uncommitted, `Legacy` gate retired):
the migration scaffolding is dead surface (the lowering match and
the gate table were exhaustive with no wildcards, so the binder
never constructed `Legacy` and no raw re-dispatch ever fired).
`type_binder.rs` drops the `Legacy(StepKind)` variant, its
`sync_env_needles` arm (the `FuncDef` arm is now the tail), and the
two doc paragraphs naming the variant plus its gate table.
`steps.rs` drops the 57-arm `Legacy` gate table from
`dispatch_bound_kind` (the `FuncDef` mirror-match arm is now the
tail) and shortens the dispatch doc. `diagnostics.rs` drops
`eval_bound_legacy_kind` plus all 57 `KEY_DSL_EVAL_BOUND_LEGACY_*`
keys and constructors (654 lines). `tests.rs` drops the two
shared fail-closed harnesses (`assert_bound_legacy_fails_closed`,
`assert_bound_legacy_kind_fails_closed`) plus all 57 fail-closed
pins (1031 lines); every serve pin stays untouched. Amend (same
uncommitted slice, review-driven): the `Legacy` arm was the sole
reader of the enclosing-step threading, so `BoundDispatch::bstep`
plus `WithIoBound::bstep` plus `AssignCaptureBound::bstep` delete
with all four pass-throughs (two construction sites in
`dispatch_bound_kind`, one re-forward each in `with_io_bound` and
`assign_capture_bound`) and their doc lines; the remaining `bstep`
names are live loop-local reads in `execute_bound_inner`. The amend
also fixes a duplicated ``Run` command resolves` clause the R1 doc
edit introduced. Net across R1 plus amend versus the stamp commit:
1809 deletions against 46 insertions (36 ledger, 10 code). Verification
is arithmetic plus gates, no neuter (there is nothing to neuter: the
deleted code was unreachable by construction, and the compiler proves
every match stayed exhaustive after the cut): lib suite drops exactly
857 to 800, workspace drops exactly 3152 to 3095 across the same 69
suites. `cargo check` clean before testing; no new `#[allow(...)]`.
Deferred to R2 (raw-caller migration, which touches the same owners): the `unmigrated inner rides the Legacy
raw re-dispatch` adjectives surviving in `type_binder.rs` variant
docs plus `handlers.rs` owner docs now name a mechanism that no
longer exists (inner dispatch still rides `dispatch_bound_kind`
with the carried raw slice; only the `Legacy` noun is stale), and
the serve-pin comments narrating historical `Legacy`-emitting
neuters stay verbatim as history. Gates on the landed tree
(`R1` plus amend, verified after the last code edit): `cargo test
--workspace --tests --no-fail-fast` 3095/0 across 69 suites
(`EXIT=0`, lib 800/0), `cargo clippy --workspace --all-targets
--all-features -- -D warnings` clean (0), `cargo fmt --check` clean,
`cargo deny check` green (advisories ok, bans ok, licenses ok,
sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean (0). Flake note: two interim
workspace runs on the identical tree reported 3094/1 (same totals
both times); the two runs bracketing them, including the final
`EXIT=0` verification, report 3095/0 with zero failure lines. No
code changed between any of these runs, so the single failure is
environmental (parallel-load flake in an integration suite), not
the cut; its name was not captured from the failing runs'
totals-only logs.

Raw-retirement slice R2-first (uncommitted, `block_value` dispatches
retained bound blocks): the first of the three live raw entry
points migrates (`ensure_module_init`, `mcp` follow; the four
raw-only mirrors delete outright once no live caller remains).
`type_binder.rs` gains `SitedBoundBlock { site, body }`
(site-addressed by the block's first inner step; empty blocks never
retain; `body` is `Arc<[BoundStep]>` built once at bind time) plus
the `collect_bound_blocks` single owner (same parser-owned
enumeration as the template collector: boxed kinds, child steps,
step exprs; nested blocks need no explicit recursion because
`Expr::walk` already descends into `Block` interiors, verified by a
no-recurse neuter that changed nothing) and `BoundProgramData.blocks`,
computed in `bind_program` from the raw top slice beside `steps`.
`closure.rs` carries a per-unit map and publishes it to retention
(`Arc` clone per entry, no deep copy).
`state.rs` gains `bound_blocks` plus the `bound_block` single-owner
reader (exact first-step-site match under the active unit; O(1)
`Arc::clone`, zero AST cloning per evaluation; misses return
`None`). `diagnostics.rs` gains `eval_closure_missing_block`
on the shared closure-missing key (no new key: same family as the
scope-truncated/diverged constructors). `handlers::block_value`
resolves the bound body before scope push (empty bodies short-circuit
to `""` with the scope push/pop preserved, byte-identical to
raw-over-empty), fails closed on miss or length divergence, then
dispatches `execute_bound_program` over the raw body mirror with
the identical `Flow` mapping and `wait_at_end: false`. No raw
fallback anywhere on this path. The `AssignCaptureBound` stale-doc
line from the R1 review folds into this slice. Pins:
`bound_block_value_serves_retained_body` (tamper the retained bound
`RETURN` embed, assert `"tampered\n"`);
`bound_block_value_missing_fails_closed` (cleared table asserts the
closure-missing key);
`bound_block_value_diverged_mirror_fails_closed` (truncated body
asserts the divergence key plus marker absence);
`bound_block_value_serves_nested_lib_body` (doubly nested block in
an imported `FUNC`, tamper the inner `RETURN`, assert `"tampered\n"`,
proving nested collection plus callee-module-unit lookup).
Neuters: a raw re-dispatch on miss fails the miss pin (proving no
silent raw fallback); disabling the entry length gate still fails
closed via the shared inner 1:1 check (same key), so the entry
gate stays as pre-scope-push defense-in-depth parity with
`execute_call_entry` / `func_def_bound` / `remote_bound`; a
no-recurse neuter (deleting the collector's self-recursion) changes
nothing, proving nested coverage rides the parser-owned
`Expr::walk` descent; a unit-mismatch neuter (entry-unit lookup)
fails exactly the nested pin while the entry serve pin passes,
proving cross-unit alignment is load-bearing. Pin tamper sites
mutate through `Arc::get_mut`, proving unique ownership of the
retained body. Byte-clean restores verified (`cp` from backup plus
`md5`, never `git checkout`). `validate` and scope-probe paths need
no migration: `validate_closure_for_run` funnels through
`compile_closure`, so retention is populated and
`active_scopes_leave_dark_subtree_unmarked` passes unchanged,
proving marking parity through bound dispatch. Amend (review-driven,
same uncommitted slice): `SitedBoundBlock::body` moved from
`Vec<BoundStep>` plus per-call `Arc::from` deep clone to
bind-time `Arc<[BoundStep]>` with O(1) clone per read; the
redundant self-recursion deleted after the no-recurse neuter;
nested lib pin plus unit-mismatch neuter added. Net slice diff
+372/−12 across 6 files plus this entry. Gates re-run after the
amend: `cargo test --workspace --tests --no-fail-fast` 3099/0
across 69 suites (lib 804/0 = 800 + 4 block pins), `cargo clippy
--workspace --all-targets --all-features -- -D warnings` clean (0),
`cargo fmt --check` clean, `cargo deny check` green (advisories ok,
bans ok, licenses ok, sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean (0).

Raw-retirement slice R2-second (uncommitted, `ensure_module_init`
plus `mcp` dispatch retained bound steps): the remaining two live
raw entry points migrate; the four raw-only mirrors
(`for_loop`, `dispatch_async_block`, `dispatch_assign_async`,
`execute_scoped_steps`) still delete outright in the next slice
once no live caller remains. `import.rs::ensure_module_init`
resolves the retained per-unit steps under the module key (miss
fails closed on `eval_closure_missing(key)`, length divergence on
the shared diverged key), then dispatches `execute_bound_program`
over the raw init slice with the identical `Flow` mapping and
`wait_at_end: false`. No raw fallback anywhere on this path; the
lookup plus dispatch sit inside the existing outcome closure so
miss/divergence errors funnel through the shared unwind (module
stack pop, inherit drain, call-depth restore) instead of an early
`return` that would leak init state. `mcp.rs` extracts the entry
top-level run into the `run_entry_top_level` single owner
(associated function; `init` calls it), with the same miss and
divergence gates under `ENTRY_UNIT` and the MCP flow-to-boundary
mapping preserved. Pins (6): `bound_module_init_serves_retained_body`
(tamper the lib retained `ECHO` template, assert
`"tampered\nentry-done\n"`), `bound_module_init_missing_fails_closed`
(cleared table asserts the closure-missing key),
`bound_module_init_diverged_mirror_fails_closed` (popped body
asserts the divergence key plus empty capture),
`bound_mcp_entry_serves_retained_body`,
`bound_mcp_entry_missing_fails_closed`,
`bound_mcp_entry_diverged_mirror_fails_closed` (same shapes through
the extracted owner). Neuters: raw re-dispatch on either site
fails its serve pin (`"original"` vs `"tampered"`); disabling
either entry gate still fails closed via the shared inner 1:1
check (same key), so both gates stay as pre-dispatch
defense-in-depth parity with `block_value` /
`execute_call_entry`. Byte-clean restores verified (`cp` from
backup plus `md5`, never `git checkout`).
Discovery (load-bearing, fixed in-slice): capture-position
whole-file imports (`LET $r = IMPORT [...]`, i.e.
`Bind{Capture(ImportFile)}`) bypassed closure expansion entirely
(`files: []` in the debug probe), so retention missed the file and
the new init gate would have regressed working scripts (three
capture-import tests failed with the gate before the fix). Fix:
`ClosureBuilder::load_unit` also projects `Bind{Capture(inner)}`
through a new `load_import_parts` single owner (extracted from the
inline handling, same `ImportDirective::lower` classification, no
new shape logic), so capture and top-level leaves record, load,
and lower identically; `lower_all` picks newly recorded files up
with no further change. The three capture-import tests pass
unmodified; static `collect_sites` deliberately untouched (no
validation-scope change in this slice). Test migrations
(behavior-preserving, R2-direction): three direct-raw-driver
tests (`file_import_isolates_bindings_and_env`,
`file_import_pipe_names_do_not_cross_talk`,
`file_import_reverts_workdir`) compile first via
`validate_closure_for_run` (raw driver kept, assertions
unchanged); `import_file_serves_bound_sig_without_spelling`'s
hand-built retention gains a lowered `steps` entry, and its
unseeded probe now asserts the closure-missing key (fail-closed
supersedes spelling fallback; the wrong-coordinates phase still
pins the spelling fallback). Amend (review-driven, same
uncommitted slice): the 1-level `Bind::Capture` patch is replaced
by a recursive `load_kind` owner (`load_unit` just calls it per
step). `load_kind` runs the leaf check (caller-side
`import_parts().is_some()` pre-checks removed since
`load_import_parts` early-returns), recurses through the
parser-owned `walk_boxed_kinds` descent (WithIo commands, capture
payloads, and their stackings; recursed inside the walker with a
first-error stash because the walker takes `FnMut` without
`Result`), then walks `child_bodies` under `LoadMode::Full`
exactly like the old walk (`Timeout` bodies ride this leg since
the boxed owner never visits them; harvest-loaded files keep the
`TopOnly` boundary). `Expr::Block` interiors verified covered by
`child_bodies` by reading (Bind-Expr, Set, Return, Call-arg
positions) rather than assumed. Empirical shape audit via
throwaway probes (reverted): statement-level
`WITH_IO [stdout=$p] IMPORT`, block-nested `WITH_IO` imports, and
`LET $r = WITH_IO [stdin=$p] IMPORT` all parse but were NOT
retained pre-fix; `TIMEOUT`-wrapped and plain captures were (via
`child_bodies`); `WITH_IO [stdout=...]` in capture is a parse
error (capture sink owns stdout); brace conditions do not parse.
Post-fix all six shapes retain. New pin
`bound_module_init_serves_wrapped_capture_body` uses the
stdin-capture shape (no step-body indirection, so only the boxed
leg reaches it), tampers the retained lib `RETURN`, asserts
`"tampered\n"`; a no-boxed-walk neuter fails it at the retention
expect (miss → closure-missing at runtime), restored byte-clean.
Net slice diff to be stamped at commit. Gates re-run after the
amend: `cargo test --workspace --tests --no-fail-fast` 3106/0
across 69 suites (lib 811/0 = 804 + 7 init/mcp pins), `cargo
clippy --workspace --all-targets --all-features -- -D warnings`
clean (0), `cargo fmt --check` clean, `cargo deny check` green
(advisories ok, bans ok, licenses ok, sources ok), `cargo doc
--workspace --no-deps --document-private-items` clean (0).

Raw-retirement slice R2-docs (uncommitted, stale `Legacy`
adjectives deleted): the docs-only deferred item from R1. Every
`Legacy` plus `unmigrated inner` adjective in `type_binder.rs`
variant docs (12 sites: `BindCapture`, `BindAsync`, `Isolated`,
`While`, `If`, `For`, `Timeout`, `Fail`, `Switch`, `WithIo`,
`AsyncBlock`, `RemoteBlock`) plus `handlers.rs` owner docs (12
sites: `with_io_bound`, `for_loop_bound`, `while_loop_bound`,
`if_then_bound`, `switch_run_bound`, `async_block_bound`,
`remote_bound`, `fail_bound`, `func_def_bound`,
`assign_async_bound`, `timeout_bound`, `isolated_bound`) now names
the live mechanism (inner leaves dispatch bound through
`dispatch_bound_kind` with the carried raw slice) instead of a
variant deleted in R1. No behavior change (comments only, no
prose em dashes, serve-pin history comments untouched verbatim).
Pin: arithmetic plus gates (nothing to neuter: no code changed).
Grep proves the cut: zero `Legacy` plus `unmigrated inner` hits in
both files, except the one accurate completion statement
(`func_def_bound`: "no unmigrated family remains"). Amend (review,
same uncommitted slice): fixed a duplicated
"returns-value walk read the raw" line the as-landed
`assign_async_bound` reflow introduced; swept the remaining stale
`migrated` qualifiers now that every family is bound
(`BoundStep` header doc, `FuncDef` variant doc, `sync_env_needles`
doc in `type_binder.rs`; `dispatch_bound_kind` plus
`execute_bound_inner` docs in `steps.rs`). The queued
`collect_bound_blocks` stale clause ("then recursion into each
found block body") does not exist in-tree: the collector doc plus
the inline comment already state the `Expr::walk` descent rule, so
no edit there. Gates re-run after the amend (docs/format only): `cargo test --workspace --tests --no-fail-fast`
3106/0 across 69 suites (lib 811/0), `cargo clippy --workspace
--all-targets --all-features -- -D warnings` clean, `cargo
fmt --check` clean, `cargo deny check` green (advisories ok, bans
ok, licenses ok, sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Raw-retirement slice R3-tests (uncommitted, `tests.rs` only):
migrated 40 of 43 `execute_steps(ExecuteSteps` call sites in
`crates/oxdock-core/src/exec/tests.rs` to
`execute_bound_program(BoundProgramArgs)` with the entry-unit bound
clone (2 helpers `run_with_mock_fs` and `run_mock_steps`, 15
already-compiled `compile_closure` sites, 18 genuinely raw-only sites
gaining `compile_closure`, 5 `validate_closure_for_run` sites gaining
only the bound fetch: 3 file-import tests plus 2 in
`introspection_exact_parity_for_lists_and_describes`); deleted the
now-unused `ExecuteSteps` import. Three retention pins stay raw
deliberately (`bound_templates_prefer_retention_over_relowering`,
`bound_expr_serves_retention_over_reclassification`,
`bound_template_miss_fails_closed_without_silent_fallback`): they
tamper entries in the retained templates table (the second tampers
the embedded expression inside a template entry), which only the raw
reader serves; the bound path serves the embedded `BoundStep`
payload, so swapping the executor flips them red. They convert to
embed-tampering (or retire) in the raw-deletion slice. Amend
(review, same uncommitted slice): removed three duplicate
`compile_closure` calls the bulk migration inserted after
`ScopeId` extraction in `active_scopes_mark_call_arm_and_clear_on_
return`, `active_scopes_keep_outer_call_marked_across_recursion`,
and `active_scopes_track_cross_unit_markers` (each already compiled
via `validate_closure_for_run` before minting scope handles);
rewrote three stale file-import comments that still claimed a raw
top-level driver above the migrated bound calls. Gates re-run after
the amend (all five): `cargo test --workspace --tests --no-fail-fast`
3106/0 across 69 suites (lib 811/0), `cargo clippy --workspace
--all-targets --all-features -- -D warnings` clean, `cargo
fmt --check` clean, `cargo deny check` green (advisories ok, bans
ok, licenses ok, sources ok), `cargo doc --workspace --no-deps
--document-private-items` clean.

Raw-retirement slice R4 (uncommitted, raw execution deleted):
`execute_steps` over raw `&[Step]` is gone, with it every raw-only
mirror and every raw-only dispatch owner. `FuncDefData::bound_body`,
`DefineFunc::bound_body`, and both registry `define_*` params retire
from `Option<Arc<[BoundStep]>>` to bare `Arc<[BoundStep]>`: every
definition path stores its bound mirror and every call dispatches
it. `execute_call_entry` runs the bound program directly (length
divergence still fails closed first); the `None` fallback arm is
deleted. `build_script_entry` plus both import registration paths
fail closed on a retained-body miss (`eval_closure_missing`) instead
of registering raw-only. The lookup keys the bare defining-unit
name: the frame walk passes the qualified spelling
(`SCRIPT::NAME`), and retention keys the bare `BoundStepKind::FuncDef`
name with the exact site selecting the overload (found live: the
old `None` fallback had masked the mismatch by silently running
raw; the existing `bound_imported_func_serves_retained_bound_body`
pin plus the forward-reference suite going green over the stripped
lookup covers it). Deletions (`steps.rs` ~770 lines,
`handlers.rs` ~1220 lines): `ExecuteSteps`, `execute_steps`,
`InnerArgs`, `execute_steps_inner`, `execute_scoped_steps`, the raw
`execute_scoped_remote_body` (guest mode rides
`execute_bound_scoped_remote_body` through `remote_with`; the
leftover guest branch in `run_remote_block` deletes with it),
`SingleStepArgs`, `execute_single_step_with_generation` (the whole
raw leaf match), `dispatch_flow_step`, `compound_step_pat!`,
`step_routes_to_flow` plus its `routing_tests`, the raw
`resolve_assert_target` (the shared `finalize_assert_target_value`
stays), the raw twins `for_loop`, `while_loop`, `if_then`,
`switch_run`, `fail`, `timeout`, `isolated`, `with_io`,
`assign_capture` plus `peel_capture_command`, `dispatch_async_block`,
`dispatch_assign_async`, `dispatch_for_loop`, `dispatch_func_def`,
all 50-odd `dispatch_*` pipeline wrappers (cores stay: every bound
arm already calls the core directly), the `define_pipeline!` macro
plus its `lib.rs` table invocation (generated `execute_command`
had zero in-repo callers) plus the now-empty `pipeline.rs` module
and the `mod.rs` re-export block, and the `top_level_flow` helper
(its only callers were the deleted wrappers). Shared owners stay:
`drive_step`/`StepView`, `with_body_scope`, `reap_pipeline_end`,
`restore_scopes`, `pre_register_assertions` plus needle sync (they
walk the carried raw slice, which still rides alongside bound
dispatch for spans and needle bookkeeping), `run_import`,
`assign_capture_with` plus `CaptureHeader` plus `PeeledCapture`,
`assign_async_with` plus `AsyncHeader`/`AsyncWorker`,
`async_block_with`, `fail_with`, `timeout_with`, `isolated_with`,
`with_io` stream owners, all `*_bound` arms, and
`copy_transfer_with` (raw `copy_transfer` deletes; the lazy
guest-guard plus zero-resolution boundary live once in the owner).
Raw `Arg` resolvers retire with their only readers
(`resolve_arg`, `resolve_arg_opt`, `evaluate_assert_operand`,
`resolve_overrides`, `resolve_arg_as_int`,
`resolve_arg_as_duration`); the retention-backed
`resolve_static_template` plus `resolve_arg_at` plus
`resolve_arg_state` stay (remote transfer declarations and needle
pre-registration still read raw args). The pre-pass rides
`run_import` through an inline `as_import` gate. `bind_prompt_var`
restores as a shared helper (the deleted wrapper had owned it).
Tests: the 3 R3 retention pins resolve (`prefer_retention` retires,
superseded by the bound `WRITE` embed pin; `reclassification`
tampers the retained bound embed and runs bound; `miss` trims to
the unknown-site dynamic-fallback pin, renamed
`resolve_static_template_unknown_site_falls_back_dynamically`).
All 18 `execute_single_step` pins migrate to `lower_bound_kind`
(raised to `pub(crate)`) plus `dispatch_bound_kind` (the
frame-walk and import harvest/whole-file pins additionally seed
retained `steps` for the lib unit, mirroring production). The
direct `handlers::timeout` pin retargets to `timeout_bound`.
Net slice diff: 586 insertions against 2822 deletions across 14
files. Verification is arithmetic plus gates (nothing to neuter:
the deleted code has no live callers left, and the compiler proves
every match stayed exhaustive): lib suite drops 811 to 808 (one
retired pin plus two retired router pins), workspace drops 3106 to
3103 across the same 69 suites. Gates: `cargo test --workspace
--tests --no-fail-fast` 3103/0 across 69 suites (lib 808/0),
`cargo clippy --workspace --all-targets --all-features --
-D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok), `cargo
doc --workspace --no-deps --document-private-items` clean.

R4-amend (uncommitted, review findings): twelve dangling
intra-doc links to deleted raw fns rewritten to plain bound-runner
docs (`resolve_arg` site-override owner reworded; `for_loop`,
`while_loop`, `assign_capture`, `if_then`, `switch_run`,
`dispatch_remote`, `dispatch_bind_step`, `fail`, `timeout`,
`isolated`, `with_io`, `copy_transfer`,
`execute_scoped_remote_body` links dropped), plus the remaining
`Raw and bound` / `both peels` / `exactly like raw` dual-executor
comments in `handlers.rs`, `remote.rs`, `steps.rs` reworded to the
bound-only owners (grep for `Raw and bound|raw and bound|both
peels|Bound mirror of [|Bound twin of [` clean across `exec/`).
Doc gate hardened to `RUSTDOCFLAGS="-D warnings" cargo doc
--workspace --no-deps --document-private-items`, zero warnings.
Live-reader pins restored directly against
`super::args::resolve_static_template` (which stays live for
needle pre-registration and host `REMOTE` transfers):
`resolve_static_template_prefers_retention_over_relowering`
(tampered literal served, never re-lowered) and
`resolve_static_template_compiled_unit_miss_fails_closed`
(cleared `ENTRY_UNIT` templates fail on
`KEY_DSL_EVAL_TEMPLATE_UNBOUND_SITE`), beside the kept
unknown-site dynamic-fallback pin. Frame-walk qualified lookup
pinned end to end (`frame_walk_qualified_lookup_serves_retained_bound_body`
tampers the retained callee `RETURN` through the
`SCRIPT::`-qualified nested call; `..._miss_fails_closed`
renames the retained entry and fails on `KEY_EVAL_CLOSURE_MISSING`;
neuter check removing `base_name` fails the serve pin):
registered script entries never serve the registry path, so every
nested call frame-walks with the qualified spelling while
retention keys the bare name; pins run the engine path
(`validate_closure_for_run`, which indexes the entry `top_funcs`
frame; direct `compile_closure` leaves it empty). Harvest path
pinned the same way (`import_funcs_harvest_serves_retained_bound_body`
plus `import_funcs_missing_retained_body_fails_closed`, whose
`step 1` context proves the registration gate fires at the
`IMPORT` step, before any call). `native.rs` test constructors
keep the 1:1 invariant via
`lower_bound_steps(&body)` instead of `Arc::from([])`.
Suite moves 808 to 814 lib (6 new pins), workspace 3103 to 3109
across the same 69 suites. Gates: `cargo test --workspace
--tests --no-fail-fast` 3109/0 across 69 suites (lib 814/0),
`cargo clippy --workspace --all-targets --all-features --
-D warnings` clean, `cargo fmt --check` clean, `cargo deny check`
green (advisories ok, bans ok, licenses ok, sources ok),
`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
--document-private-items` clean.

R5-a tag-resolution retirement (uncommitted): `ExecState::resolve_tag`
deleted outright (`typing.rs`); every production caller now runs
the unit-scoped owner. `native.rs` live paths (`resolve_flags_specs`,
`TYPES()`, `TYPE_DESCRIBE()`) route via
`ExecState::resolve_tag_for_unit` with the explicit calling unit
(the verified-alias plus executed-harvest fast path, falling back
to the shared snapshot query); the shadowed `active_unit_key`
rebind inside `type_describe` deletes with it. One
`parse_spelling` remains in `type_describe` for the import
visibility gate (`check_spelled_visible` walks the parsed
`Spelled` tree): spelling shape work the tag owner cannot see,
kept deliberately. `typing.rs` `bound_bind_tag_or_resolve`
falls back to `resolve_tag_for_unit(&unit, ...)` instead of the
deleted global. `static_check.rs` gains one static owner
(`resolve_static_unit_tag`, snapshot-pure): the free
`collect_module_lets_lowered` query and `Checker::resolve_tag`
both delegate, so the visibility tuple lives once
(`Checker::resolve_tag_in_env` and its walk-site callers
unchanged: walk-order gating is a distinct static contract, not
a duplicate). `tests.rs` migrates all 42 `state.resolve_tag`
calls to `resolve_tag_for_unit(ENTRY_UNIT, ...)` and renames the
8 `resolve_tag_*` spelling tests to `resolve_tag_for_unit_*`;
stale `resolve_tag` prose in `handlers.rs`, `static_check.rs`,
`typing.rs`, `diagnostics.rs`, and two test comments reworded to
the unit-scoped reader (the new pin's `retired resolve_tag`
history notes stay verbatim).
Behavior fix found by the migrated suite: the builtin fast path
accepted bare `MAP`/`LIST`, which the snapshot rejects as
non-declaration types (the renamed bare-collections test failed).
`resolve_tag_for_unit` now skips the shortcut for
`TypeTag::List | TypeTag::Map`, falling through to fail closed.
Pin: `resolve_tag_for_unit_prefers_verified_retention_over_tables`
(compiled lib import executed, tables poisoned to `INT`, both
units unseeded) serves retained `STRING` via the verified fast
path on entry `U` and lib `T`, while the isolated snapshot-only
query reads poisoned `INT`; neuter nulling
`verified_unit_top_alias_tag` fails the pin, restoring passes.
Grep `resolve_tag|parse_spelling` over `exec/`: zero hits in
`handlers.rs`, `steps.rs`, `import.rs`, `args.rs`. Remaining hits
are owner or deliberate: `type_binder.rs` (owner reads plus one
test name), `typing.rs` (owner impl plus two owner comments),
`native.rs` (three `resolve_tag_for_unit` delegations plus the
one deliberate `parse_spelling` visibility gate),
`static_check.rs` (`Checker::resolve_tag` static owner, its five
walk-site callers, one `resolve_static_unit_tag` delegate),
`state.rs` (`verified_unit_top_alias_tag` /
`executed_type_harvest_tag` fast-path owners), `diagnostics.rs`
key consts, `tests.rs` (`for_unit` calls plus history notes).
Gates: `cargo test --workspace --tests --no-fail-fast` 3110/0
across 69 suites (lib 815/0, +1 pin over R4-amend), `cargo clippy
--workspace --all-targets --all-features -- -D warnings` clean,
`cargo fmt --check` clean, `RUSTDOCFLAGS="-D warnings" cargo doc
--workspace --no-deps --document-private-items` clean,
`cargo deny check` green (advisories ok, bans ok, licenses ok,
sources ok) after the minimal advisory-prescribed bump
`ecdsa 0.17.0->0.17.1`, `elliptic-curve 0.14.1->0.14.3`,
`p521 0.14.0->0.14.1` for `RUSTSEC-2026-0662` (`Cargo.lock`
only, no code impact; key-rotation guidance does not apply:
the crate never signs with P-521, the dep arrives transitively
via SSH/TLS stacks).

R5-b flat-marker ownership (uncommitted): `closure.rs` owns
the import pre-pass depth arithmetic via zero-allocation
`flat_top_level_steps` (`&[Step] -> impl Iterator<Item = &Step>`:
add-enter, test zero, then sub-exit, lazy with no `Vec`
allocation). `import.rs::walk_live_top_level` iterates the owner
directly and keeps only its guard gate (`pre_pass_live`),
deleting its direct `.scope_enter`/`.scope_exit` reads. No
`StepCtx` cycle: the iterator is pure, guard gating stays in
`import.rs`. `lower_blocks` folding is a separate owner in the
same file (full stack push/pop plus leaf zeroing), not a caller
of the pre-pass iterator: audited, no flat `depth == 0` scan in
`closure.rs` outside the new owner. `import.rs` now carries zero
`scope_enter|scope_exit` hits (reads and total); `handlers.rs`,
`steps.rs`, `import.rs`, `args.rs` still carry zero
`resolve_tag|parse_spelling` hits. Pins: existing
`walk_live_top_level_skips_nested_and_dead_steps` covers the
delegated path (nested bodies plus dead guards skipped, live
top-level in order), plus new direct boundary pin
`flat_top_level_steps_skips_single_and_unclosed_blocks`
(single-step `enter:1/exit:1` nested with sibling restored,
multi-step open-through-close skipped, unclosed opener tail kept
non-top-level); neuter nulling the enter-add fails both pins,
restoring passes. Doc states the true invariant: single-step
blocks classify nested while restoring zero for the sibling,
unclosed `scope_enter` tails stay non-top-level; excess
`scope_exit` clamps at zero and reads top-level, so callers feed
only balanced parser output. Full confinement remains
outstanding by design: reads still live in `closure.rs` (folding
plus pre-pass owner plus zeroing/test asserts), `static_check.rs`
(checker push/pop), `steps.rs` (bound driver `BoundStep` header
plus `drive_step`), `type_binder.rs` (`lower_bound_steps` header
copy), and `tests.rs` (Step constructions plus closure zeroing
asserts). Closing sequence: R5-c deletes the `BoundStep`
flat header for a `Block` variant and walks `LoweredStep` in the
bound driver; R5-d walks `LoweredStep` in the static checker;
R5-e retires the remaining raw pre-pass scans. Only then do both
Section 7 grep bullets flip to SATISFIED.
Grep `scope_enter|scope_exit` over `exec/`: 293 total hits in 6
files (`closure.rs` 21, `state.rs` 1 comment, `static_check.rs`
30, `steps.rs` 13, `tests.rs` 180 constructions, `type_binder.rs`
48); reads (`\.scope_enter|\.scope_exit`) in 5 files
(`closure.rs` 8, `static_check.rs` 2, `steps.rs` 3,
`type_binder.rs` 2, `tests.rs` 10) with `import.rs` at zero.
Grep `resolve_tag|parse_spelling` over `exec/`: 112 total hits
in 5 files (`native.rs` 8, `static_check.rs` 9, `tests.rs` 71,
`type_binder.rs` 5, `typing.rs` 19); zero hits in
`handlers.rs`, `steps.rs`, `import.rs`, `args.rs`. Remaining
hits are owner or deliberate per R5-a (live `for_unit`
delegations plus one visibility-gate `parse_spelling`,
`Checker::resolve_tag` static owner plus callers,
core owners, test pins plus history notes). Section 7 bullets
for both greps stay UNSATISFIED with this itemized outstanding
list and the R5-c/d/e closing sequence above.
Gates: `cargo test --workspace --tests --no-fail-fast` 3111/0
across 69 suites (lib 816/0, +1 boundary pin over the mask
slice), `cargo clippy --workspace --all-targets
--all-features -- -D warnings` clean, `cargo fmt --check` clean,
`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
--document-private-items` clean, `cargo deny check` green.

R5-c1 single-step Block execution (uncommitted): `BoundStepKind`
gains `Block { body }` for lone markers (`scope_enter == 1 and
scope_exit == 1` on one raw step). `lower_bound_steps` folds
those to one outer `Block` (zeroed counts both levels; outer site
is the opener, outer guard `None`, inner leaf keeps step guard and
payload) and keeps every other shape flat with counts intact.
`dispatch_bound_kind` gains the `Block` arm: fail closed unless
`body.len() == 1`, push one mapped scope via `enter_block_scope`
with the opener site, guard-check and dispatch the inner leaf
with the shared raw mirror and outer index (keeper expiry,
needle sync, and error spans stay on the outer `drive_step`),
pop on all paths including `Break`/`Continue`/`Return`.
`peel_capture_bound` sees through one-deep `Block` so wrapped
`Call`/`ImportFile` keeps its fast path; `bound_func_body` sees
through one-deep `Block` so a lone `FuncDef` in a one-step block
still resolves by its site. Multi-step boundaries stay flat with
counts (transitional): deleting the `BoundStep` header fields
needs raw-index mapping for keeper and needle keys across folded
multi-step bodies, deferred to R5-c2. Transitional read cost:
`type_binder.rs` dot-read lines rise until R5-c2 deletes the
header; `import.rs` stays zero, all other files unchanged. The
three single-level unwraps (`Block` arm, `peel_capture_bound`,
`bound_func_body`) cross-reference each other; R5-c2 replaces all
three with unified block traversal. Pins:
`single_step_markers_fold_to_block` (one marker folds to `Block`
with zeroed counts; three-step open/interior/close stays flat);
neuter disabling the fold fails the pin. Runtime
`block_dispatch_balances_scope_and_propagates_flow` (false inner
guard skips to `Done` with stacks balanced; live inner `Break`
propagates with stacks balanced, proving pop on the
control-flow path); neuter always-running the guard fails the
`Done` case, neuter dropping the pop fails the balance asserts;
restoring passes. Neuter forcing the `Block` arm to fail closed
fails the lib suite (existing one-step guarded blocks now ride
the arm); restoring passes.
Supersedes the R5-b roadmap: R5-c splits into c1 (this slice,
single-step) and c2 (multi-step fold plus header deletion);
R5-d walks `LoweredStep` in the checker, R5-e retires the raw
pre-pass scans. Both Section 7 grep bullets stay UNSATISFIED.
Gates: `cargo test --workspace --tests --no-fail-fast` 3113/0
across 69 suites (lib 818/0, +1 shape pin and +1 runtime pin),
`cargo clippy
--workspace --all-targets --all-features -- -D warnings` clean,
`cargo fmt --check` clean, `RUSTDOCFLAGS="-D warnings" cargo doc
--workspace --no-deps --document-private-items` clean,
`cargo deny check` green.

R5-c2 multi-step fold plus header deletion (uncommitted):
`BoundStep` drops `scope_enter` / `scope_exit`; scopes ride `Block`
nesting only. `lower_bound_steps` folds every marker level through
one stack owner (single and multi-step share the path): outer
carries the opener site with no guard, inner leaves keep their own
site and guard; depth-first leaf order matches raw order, so the
driver maps keeper, needles, and error spans by raw cursor with no
stored index. New `bound_leaf_count` owns the fail-closed
tripwire (leaf count vs raw length) shared by the walker, func
calls, block values, async/remote/bind wrappers, init bodies, and
the MCP entry. `drive_bound_slice` is the single walker owner:
`Block` frames push one mapped scope, recurse, and pop on all
paths including `Break` / `Continue` / `Return` (error path pops
before propagating, never masking the inner error); leaves drive
through the shared `drive_step` with the cursor as index, so inner
`Env` leaves sync needles via their own flag (closing the R5-c1
gap where the single-step arm bypassed sync). `dispatch_bound_kind`
`Block` arm is now fail-closed (walker owns frames; direct
dispatch is a bug). `peel_capture_bound` sees through single-leaf
frames and sinks multi-step frames; `find_func_body` does unified
depth-first definition lookup through folded blocks. `StepView`
drops site and scope counts; `restore_scopes` deleted. Pins:
`single_step_markers_fold_to_block` updated (one marker folds to
one `Block` with one leaf; open-interior-close folds to one
`Block` with three leaves in raw order; leaf counts 1 and 3);
neuter nulling the enter fold fails the pin. Runtime
`block_dispatch_balances_scope_and_propagates_flow` rewritten
end-to-end (false-guarded block skips with stacks balanced,
true multi-step block runs all three files with stacks balanced,
`BREAK` inside a `WHILE` block exits the loop with stacks
balanced, nested true/true blocks run all four files in raw order
with both scopes popped); neuter skipping block bodies fails the
multi-step files case; neuter dropping the walker pop fails the
balance asserts; restoring passes. Shape pin extended with nested
folding (outer opener line 1, inner opener line 2: one outer
`Block` with site line 1 holding outer-open leaf, inner `Block`
with site line 2 holding two leaves, outer-close leaf; leaf count
4); neuter forcing all `Block` sites to unknown fails the site
asserts. Fixed six flat-length tripwires to
leaf counts (`def.bound_body`, block values, async/remote/funcdef/
bind-async bodies, init bodies, MCP entry). Both Section 7 grep
bullets stay UNSATISFIED (raw `scope_enter` reads remain in the
parser-fed lowering plus checker pre-passes for R5-d/e).
Gates: `cargo test --workspace --tests --no-fail-fast` 3113/0
across 69 suites (lib 818/0), `cargo clippy --workspace
--all-targets --all-features -- -D warnings` clean, `cargo
fmt --check` clean, `RUSTDOCFLAGS="-D warnings" cargo doc
--workspace --no-deps --document-private-items` clean, `cargo deny
check` green.
R5-d checker walks `LoweredStep` (uncommitted): the raw
`walk_body` (flat slice plus `scope_enter` / `scope_exit`
push/pop) is deleted; all 14 nested-body call sites (`FUNC`
bodies, `ASYNC` / `TIMEOUT` / `FAIL` / `ISOLATED` / `REMOTE`
bodies, `IF` / `SWITCH` arms, `FOR` / `WHILE` bodies, `Expr::Block`)
route through the new `walk_body_steps` owner (fold once via
`lower_blocks`, then `walk_body_lowered` with a fresh visible
counter, so per-body step numbering restarts exactly like the
flat walk). `walk_checked_leaf` is the untouched shared leaf
owner, so dead-guard and terminal semantics agree by
construction. Stale flat-walk prose reworded (`Env` frames,
import visibility, collection, leaf and block-walk docs). Pin:
`nested_block_walk_isolates_let_bindings` (braced-block `LET`
leaks fail closed as `KEY_DSL_CHECK_UNDEFINED_VAR` past the
block, in-block reads resolve); neuter dropping the `Block`
`push_frame` fails the pin, restoring passes.
R5-e single folding owner (uncommitted):
`lower_bound_steps` delegates to `closure::lower_blocks` plus
the new `lower_bound_from_lowered` map (one leaf per `Leaf`,
one `Block` frame per `Block` carrying the folded site plus
guard verbatim), deleting the `type_binder.rs` marker stack;
test helpers `block_openers` / lib init-opener walk the folded
tree (pre-order `Block` sites) instead of scanning markers;
`state.rs` scope-entry comment reworded to the bound walker.
Marker-dot reads now live only in `closure.rs`
(`flat_top_level_steps`, `lower_blocks` folding plus zeroing,
zeroing asserts). Pin: `bound_lowering_rides_closure_fold`
(double opener on one step nests two `Block`s with the opener
site, leaf count 2); neuter emptying the fold input fails the
pin, restoring passes. Gates: `cargo test --workspace --tests
--no-fail-fast` 3115/0 across 69 suites (lib 820/0, +1 R5-d pin
and +1 R5-e pin), `cargo clippy --workspace --all-targets
--all-features -- -D warnings` clean, `cargo fmt --check` clean,
`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
--document-private-items` clean, `cargo deny check` green.
Section 7 grep-bullet flip (docs-only, tree `79d178d0`, no code
change): both R5-b bullets flip to SATISFIED with the criterion
restated as reads, not literal field names. Marker dot-reads
(`\.scope_enter|\.scope_exit`) hit only `closure.rs` (6 code
lines plus 2 zeroing asserts); every other broad-grep hit is a
non-interpreting field initializer, an owner-fed folding pin, a
single-owner doc line, or a test name. `resolve_tag|parse_spelling`
carries zero hits in `handlers.rs`, `steps.rs`, `import.rs`,
`args.rs`, `state.rs`, and `diagnostics.rs`; the global
`resolve_tag` stays deleted since R5-a and every production path
resolves through the unit-scoped owners. Acceptance evidence is
the two greps re-run on the clean tree; code gates carried from
`79d178d0` (workspace 3115/0 across 69 suites, lib 820/0,
clippy `-D warnings` clean, `fmt --check` clean, `doc` clean,
`deny` green). Outstanding toward BoundProgram closeout: the
`ExecState` bullet (harvest/alias tracking now rides
`executed_import_sites` plus `scope_site_frames`; `HarvestEntry` /
`HarvestBindings` types plus `func_floors` remain) and the final
clippy/fmt/test green on the closeout tree.
ExecState-bullet verification (docs-only, tree `79d178d0`, no code
change): the field half flips to SATISFIED (full `ExecState`
definition audit plus repo-wide zero-hit greps for
`validated_modules`, `executed_alias_targets`, and alias-frame
names; surviving `harvest_frames` are the checker's `Env`, and
`HarvestEntry` / `HarvestBindings` survive only as projection
types). The tracking half splits: `TYPES()` / `TYPE_DESCRIBE`
ride `ImportSiteSet` over `SitedDirective`s plus `ScopeSet` over
the retained `ScopeGraph` (owners cited in the bullet);
`FUNCTIONS()` / `DESCRIBE()` still project registry views with no
`ScopeGraph` / `BitSet` filtering, blocked per the recorded
BitSet-3a decision (registration-order visibility; unblocked by
nested-func binding, not by gating). No behavior change; code
gates carried from `79d178d0`.
N1 nested-func retention (uncommitted, first binding-program
slice): the binder emits signatures for every live nested
definition, and retention finds every bound body through one
shared traversal. `collect_sigs_top` becomes recursive
`collect_sigs` (Block interiors skipping unsatisfiable guards,
`FuncDef` bodies lowered once, structured kind interiors via the
single `lowered_children` owner), mirroring the scope walk's
`FuncDef` visitation set exactly; nested rows bind
`is_unit_top: false` with the enclosing `FuncBody` scope identity,
so the unit-top cache gate keeps missing them and every existing
consumer falls back exactly like before. `find_func_body`
descends the same frames over bound steps (`Block`, `FuncDef`
bodies, all structured kind bodies via an exhaustive no-wildcard
kind match that fails compile on new variants, single-command
wrappers into the wrapped kind) plus the value-block table for
`Expr::Block` interiors, which lower outside the step tree.
Return proofs skip non-unit-top rows (proofs land with the N2
consumer gate; proven output is byte-identical). Visibility and
shadowing are unchanged runtime behavior (innermost registry
frame wins; retention holds all rows keyed by unit plus
`(name, site)` plus scope; misses fail closed through the
existing `eval_closure_missing` paths). Pins:
`nested_func_sigs_bind_with_scope_identity` (block, func-in-func,
and top-level rows with scope identity, dense walk-order syms,
no proof rows for nested syms),
`retained_closure_nested_block_and_arm_sigs_match_bodies`
(end-to-end: sig-to-body agreement, gate misses, no proofs),
extended `retained_closure_nested_func_shadow_falls_back`
(nested shadowing row plus body lookup), reworked
`func_sigs_skip_dead_but_bind_live_nested` (dead skipped,
live nested bound). Neuters verified: dropping `Block` descent
fails both binder pins; dropping kind-children descent fails the
reworked skip test; dropping `FuncDef`-body descent fails the
shadow test at the inner body lookup while block/arm lookups
still pass (proving the routes independently load-bearing);
byte-clean restores. Review remediation (uncommitted): the binder
no longer applies unit-top-only resolution to nested rows.
`collect_sigs` takes the unit's `SitedDirective`s; a nested row
whose param/return spellings touch any name a non-unit-top
`IMPORT` provides (`non_unit_top_names` single owner for the
alias/host plus harvested-bare projection; word-overlap check,
conservative and order-blind) skips outright, and a nested row
the unit-top resolvers fail skips instead of aborting (`?` stays
only for unit-top rows). Skipped rows still descend into their
bodies, so deeper definitions bind; N2's scope-aware consumer
gate then has nothing poisoned to read. Retention lookup drops
the mid-search `Vec` clone: `find_func_body` / `find_in_step` /
`find_in_kind` borrow (`Option<&[BoundStep]>`), and the single
copy happens once in `bound_func_body` sharing into a new `Arc`.
New pins: `nested_func_sig_unresolvable_at_unit_top_skips`
(nested failure skips never aborts, subtree still binds),
`nested_func_sig_shadowed_by_block_import_skips` (shadowed row
skips even when unit-top resolution would succeed; unrelated
nested spelling in the same unit still binds),
`retained_closure_nested_unrelated_block_import_still_binds`
(e2e no-over-skip: unrelated block alias never withholds the
nested row, `INT` tag bound, body found, run ok),
`retained_closure_nested_live_shadow_stays_statically_rejected`
(boundary: live alias overlap fail-closes in the static layer
before the binder, so the binder skip is load-bearing; widening
static acceptance without scope-aware binding must update this
pin), `retained_closure_nested_value_block_sig_matches_body`
(e2e: `FUNC` in an `Expr::Block` value binds a sig and resolves
its body through the `bound_blocks` loop, run ok). Expressibility
notes (verified by experiment, pre-existing behavior unchanged
by N1): `TYPE` aliases only parse at unit top; the parser admits
duplicate `IMPORT` aliases only when every visible same-alias
entry is guarded and the static layer fail-closes overlapping
distinct shapes — so a compiling script's nested spelling always
resolves identically at unit top and at any live scope (or the
definition fails closed at runtime before any row is consumed).
A nested spelling only a block-local import provides is
statically rejected (fail-closed, unchanged pre/post N1);
changing that acceptance is walk-order-sensitive collection,
beyond N1's retention-only contract — the binder unit tests pin
the skip contract at the layer N1 owns. Neuters: shadow check
forced false fails the shadow unit test; nested resolvers back
to `?` fails the unresolvable unit test; `bound_blocks` loop
dropped fails the value-block pin while block/arm parity still
passes; byte-clean restores. Gates: `cargo test --workspace
--tests --no-fail-fast` 3122/0 across 69 suites (lib 827/0, +5 pins),
`cargo clippy --workspace --all-targets --all-features --
-D warnings` clean (one `collapsible_if` fixed by collapsing to a
let-chain), `cargo fmt --check` clean, `RUSTDOCFLAGS="-D warnings"
cargo doc --workspace --no-deps --document-private-items` clean,
`cargo deny check` green. Flake note: one interim workspace run
reported 3116/1 with zero code changes between runs; two
surrounding runs plus the final verification report 3117/0 with
zero failure lines, same parallel-load signature as the R1
ledger flake (failing test name not captured from the
totals-only log). Remediation verification reports 3122/0 with
zero failure lines. Next: N2 wires the nested consumer gate
(proofs plus `verified`-style executed-set gating) and the
`FUNCTIONS()` / `DESCRIBE()` sourcing migration onto the bound
retention table.
N2 nested consumer gate plus retention-sourced introspection
(uncommitted): every bound row proves (binder unit test
`nested_func_sig_unresolvable_at_unit_top_skips` and friends
unchanged; `nested_func_sigs_bind_with_scope_identity` fixtures
now carry `RETURN` bodies and assert 4 proofs, one per sig, with
no unit-top-only filter). `prove_unit_func_returns` collects
bodies through new `collect_proof_bodies_lowered` /
`collect_proof_bodies_raw` owners (folded `Block` frames skipping
unsatisfiable guards, `FUNC` bodies, every structured kind and
value-block interior via the single `child_bodies` owner: the
same definition set `collect_sigs` binds; raw slices borrow from
the walked inputs, never lowered temporaries, so no allocation
and no dangling borrows). The N1 shadow-set hygiene lands too:
`non_unit_top_names` borrows (`Option<&str>`, `Vec<&str>`),
`provided_names` builds the `HashSet<&str>` once in
`bind_unit_func_sigs`, and `collect_sigs` threads the reference
instead of rebuilding per nested `FuncDef`. `state.rs` gains
`func_sig_any` (pure identity read, no `is_unit_top` filter) and
`verified_any_func_sig` (same executed-set gate
`unit_top_cache_ready` plus proof check as `verified_func_sig`,
any level); `bound_func_sig_or_resolve_for_unit` calls only
`verified_any_func_sig` (strict superset of the unit-top gate:
same `(unit, name, site)` identity, so one cache-gate plus linear
scan serves both; `verified_func_sig` deleted as dead),
then spelling fallback (skipped rows still miss the gate and
fall back exactly like before N1). `native.rs` gains single-owner
`script_func_params` (replaces both `define_script` /
`define_file_func` inline projections), `script_def_info`
(registry executed-set identity: bare base, owning module,
definition site), and `retention_script_sig` (registry presence
plus `verified_any_func_sig` join; returns only the
`(params, returns)` payload, never a `FuncMeta`, so
`list_functions` mutates each entry in place with zero extra
clones and `describe_function` clones at most once; misses keep
the registry meta byte-identical).
`list_functions` / `describe_function` project retention through
that payload, so the two surfaces cannot disagree and
registration-order visibility is unchanged (registry stays the
executed set: never not-yet-defined, never scope-exited).
Proof-body traversal deduplicated: `collect_proof_bodies_step`
owns the single leaf body (`FUNC` record plus recurse, else
`child_bodies` loop); the lowered and raw walkers delegate to it.
Pins: `define_nested_func_serves_bound_sig_without_spelling`
(bound-only nested define plus listing/describe parity),
`retention_sources_script_describe_over_registry`
(sourcing-direction: divergent retention tags win over the
registry copy in both `list_functions` and `describe_function`;
describe-only neuter fails it), `nested_return_proofs_cover_two_levels_and_reject_fallthrough`
(binder unit pin: `FUNC`-in-`FUNC`-in-`FUNC` proves 3/3, nested
non-`VOID` fallthrough without `RETURN` fails closed),
`retained_nested_func_introspection_lists_live_and_describes_bound`
(e2e: nested `FUNCTIONS()` membership plus `DESCRIBE()` shapes
while live, absence after block exit). N1 pins updated for N2
proofs (`nested_func_sigs_bind_with_scope_identity` asserts 4/4
proofs; block/arm, shadow, and value-block pins assert
`has_return_proof`).
Neuters: shared-step `FUNC`-body descent removed fails the
two-level pin, the scope-identity pin, and the nested shadow pin
(retention e2e unaffected: it exercises live execution, not
binder discovery); describe-only swap neuter fails only the
direction pin (listing parity byte-identical by design);
byte-clean restores. `func_sig` is now `#[cfg(test)]` (its only
readers are the gate-contract pins; precedent: existing test
helpers in `native.rs`). Gates: `cargo test --workspace --tests
--no-fail-fast` 3126/0 across 69 suites (lib 831/0, +4 pins),
`cargo clippy --workspace --all-targets --all-features --
-D warnings` clean, `cargo fmt --check` clean,
`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
--document-private-items` clean, `cargo deny check` green.
Next: commit N1+N2 only on explicit user request; leftover
toward BoundProgram closeout is the stale `FUNCS()` spelling in
the ExecState bullet and any follow-up slices the user orders.

## 7. Acceptance

- `execute_steps` over raw `&[Step]` (internal `steps::execute_steps`) is
  deleted; public `&[Step]` Rust wrappers compile via `compile_closure`
  before calling `execute_bound_program`. `McpSession` tool calls go through
  `execute_bound_func`; `BoundStep::RemoteBlock` keeps its transport payload.
  [SATISFIED by R4 (uncommitted working tree): `execute_steps`,
  `execute_steps_inner`, `execute_scoped_steps`, raw
  `execute_scoped_remote_body`, `SingleStepArgs` /
  `execute_single_step_with_generation`, `dispatch_flow_step`,
  all raw twins and all `dispatch_*` wrappers deleted; grep for
  `execute_steps|execute_single_step|SingleStepArgs|dispatch_import|define_pipeline!|execute_command`
  hits only stale comments (fixed) plus history text; `bound_body`
  is bare `Arc` on every definition path with fail-closed
  `eval_closure_missing` gates; gates 3109/0 workspace, lib 814/0.]
- Marker reads are confined to `closure.rs`: `grep -rn
  "\.scope_enter\|\.scope_exit" crates/oxdock-core/src/exec` hits only
  `closure.rs`. [SATISFIED post R5-e (tree `79d178d0`): 6 code lines
  (pre-pass depth arithmetic, fold push/pop, leaf zeroing) plus 2
  zeroing asserts. The broad `scope_enter|scope_exit` grep still
  names the fields outside `closure.rs`, all non-interpreting by
  construction: parser-field initializers (every `Step` literal must
  set both fields, including one production synthetic `Step` in
  `steps.rs` needle sync and test `step_at` helpers), folding pins
  that feed markers through the single owner (`type_binder`
  Block-fold pins, the `static_check` nested-walk helper, folded-tree
  `block_openers`), two doc lines stating the single-owner
  invariant, and one test name. Hiding parser-owned field names
  behind constructors would be grep-gaming renames, which this plan
  forbids; the seam criterion is reads, and reads are confined.]
- Production type resolution runs through the unit-scoped owners:
  `grep -rn "resolve_tag\|parse_spelling" crates/oxdock-core/src/exec`
  carries zero hits in `handlers.rs`, `steps.rs`, `import.rs`,
  `args.rs`, `state.rs`, and `diagnostics.rs`. [SATISFIED post R5-a
  through R5-e (tree `79d178d0`): `typing.rs` 19 (snapshot owner
  plus `resolve_tag_for_unit`), `type_binder.rs` 5 (spelling owner
  plus delegation), `static_check.rs` 9 (compile-time
  `Checker::resolve_tag` static owner, its walk-site callers, the
  `resolve_static_unit_tag` delegate), `native.rs` 8 (unit-scoped
  delegations, two owner-naming docs, the one deliberate
  `parse_spelling` import-visibility gate in `type_describe`),
  `tests.rs` 71 (`for_unit` calls plus history notes). The global
  `resolve_tag` is deleted; no production path resolves without a
  unit.]
- `ExecState` carries no `AliasTargets`-, `HarvestEntry`-,
  alias/harvest-frame, or `validated_modules` fields; dynamic
  `[env:...]` tracking rides `BitSet<ImportSiteId>` over the
  `ScopeGraph` for types, with function listing outstanding-blocked.
  [PARTIALLY SATISFIED (tree `79d178d0`, docs-only verification):
  field audit over the `ExecState` definition (`state.rs` 71-292)
  shows none of the four: the remaining `HarvestEntry` /
  `HarvestBindings` names in `state.rs` are projection return and
  local types, `AliasTargets` a doc mention, and the surviving
  `harvest_frames` live on the checker's compile-time `Env` (the
  static side of the seam table), never on `ExecState`;
  `validated_modules`, `executed_alias_targets`, and every
  alias-frame name are zero hits repo-wide in `exec`. `TYPES()`
  filters retained `SitedDirective`s through the merged executed
  `ImportSiteSet` (`visible_host_types_through_sites`), unit-local
  aliases through the execution `ScopeSet`
  (`live_type_alias_names`), and harvests through the executed-site
  projection (`harvest_visible_for_unit`); `TYPE_DESCRIBE` resolves
  through the same owners. `FUNCTIONS()` (the bullet's `FUNCS()`
  spelling is stale; the builtin is `FUNCTIONS()`) and `DESCRIBE()`
  source script metadata from the bound retention table through the
  registry executed set (N2, uncommitted working tree):
  `retention_script_sig` joins registry presence (only
  defined-and-live entries list: never not-yet-defined, never
  scope-exited) with `verified_any_func_sig` (executed imports plus
  return proof, any level) and returns only the override payload,
  rebuilt through the single `script_func_params` owner; misses keep
  the registry meta byte-identical. Func visibility follows registration order by
  recorded decision (defining-scope gating stays abandoned per the
  BitSet-3a parity-e2e proof); the sourcing half is satisfied,
  with the stale `FUNCS()` spelling above left verbatim.]
- `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo fmt --check`, `cargo test --workspace --tests` green.

  Verification (tree `e317991c`, post BitSet-14 + 7d):
  `resolve_tag|parse_spelling` hits only the two owner files
  (`type_binder.rs` 5: `parse_spelling` spelling owner,
  `resolve_tag_with_targets*` delegation, one test name;
  `typing.rs` 24) with zero code hits in `handlers.rs`,
  `steps.rs`, `import.rs`, `args.rs` — the single `handlers.rs`
  hit is the deliberate `execute_call_entry` comment naming the
  fallback (kept verbatim per Slice 23, no grep-gaming renames).
  `ExecState` carries no `AliasTargets`, `HarvestEntry`,
  alias/harvest frames, or `validated_modules` fields
  (value scopes, `TypeSnapshot`, and the parser-owned
  `module_table` remain). Outstanding, BoundProgram-scoped:
  `steps::execute_steps` over raw `&[Step]` still executes (no
  bound executor yet), and `scope_enter`/`scope_exit` markers are
  still read outside `closure.rs` (`steps`, `state`, `import`,
  `static_check`, `type_binder`, plus tests) — the single
  lowering path lands with the bound executor, not here.

## 7b. Diagnostic magic-string cleanup (deferred)
Audit found 619 unique `dsl.*` keys with 90 raw `Diagnostic::new`
call sites outside `diagnostics.rs`, plus literal `err.key()`
assertions. `type_binder.rs` builds 9 distinct messages under one
`dsl.eval.closure_missing` key instead of routing through
`diagnostics.rs`; `exit.rs` tests hand-roll `dsl.eval.async_cancelled`.
Rule: every key lives once as a `KEY_*` const beside its
`diagnostics.rs` constructor; production code calls the constructor,
never `Diagnostic::new` with a literal; tests assert via the const
or the constructor. Land after PR 2 cuts, before PR 3 registry
deletion, so the binder error paths have stable owners.
   Slice 7b-1 landed (uncommitted): parser keys live once.
   `oxdock-parser/src/diagnostics.rs` gains 123 `KEY_*` consts
   (one per distinct `dsl.*` key, directly above its owning
   constructor); every constructor body routes through its const
   and every literal key assertion (`diagnostics.rs` tests plus
   three `tag.rs` sites) cites the const via `super::` /
   `dsl_diag::`. Zero `"dsl.` literals remain outside const
   definitions in the parser crate (verified by grep). No behavior
   change (identical key strings; constructor signatures untouched).
   Pin: the existing key assertions now execute the const path on
   both sides (parser suite 270 plus 303 green). Neuter verified:
   reverting `spelling_max_depth` to a typo literal fails
   `tag::tests::spellings_reject_malformed_input`. Full workspace
   suite re-verified green after the slice (EXIT=0, zero failures,
   2962 passed; oxdock-core lib 652 ok; `cargo clippy --workspace
   --all-targets --all-features -- -D warnings` green; `cargo fmt
   --check` clean).
   Slice 7b-2 landed (uncommitted): CLI keys live once.
   `oxdock-cli/src/errors.rs` gains 58 `KEY_CLI_*` consts
   (one per distinct `cli.*` key, directly above its owning
   constructor, carrying the constructor `#[cfg]` so lean/net/mcp/
   windows builds keep the const and its owner in sync);
   every constructor body routes through its const; the two
   production `err.key() == "cli..."` guards in `lib.rs` cite
   `errors::KEY_*`; every literal key assertion cites the const
   (`errors.rs` tests bare via `super::*`, `endpoints.rs` and
   `lib.rs` tests via `crate::errors::`). Zero `"cli.` literals
   remain outside const definitions in the CLI crate (verified by
   grep). No behavior change (identical key strings; constructor
   signatures untouched). Pin: the key tables in `errors.rs` tests
   plus the `endpoints.rs`/`lib.rs` assertions execute the const
   path on both sides (cli suite 50 plus 12 green, lean
   `cargo check --no-default-features` plus both-cfg clippy clean).
   Neuter verified: reverting `listen_port_zero` to a typo literal
   fails `endpoints::tests::listen_forms` and
   `errors::tests::net_shape_errors_carry_stable_keys`. Full workspace
   suite re-verified green after the slice (EXIT=0, zero failures,
   2962 passed; oxdock-core lib 652 ok; `cargo clippy --workspace
   --all-targets --all-features -- -D warnings` green; `cargo fmt
   --check` clean).
   Slice 7b-3 landed (uncommitted): build keys live once.
   `oxdock-build/src/diagnostics.rs` gains 20 `KEY_BUILD_*` consts
   (one per distinct `build.*` key, directly above its owning
   constructor; `build.operation.failed` lives above
   `operation_failed_fallback`, the actual `Diagnostic::new` site);
   every constructor body routes through its const and the two
   literal key assertions cite `super::KEY_BUILD_*`. Zero `"build.`
   literals remain outside const definitions (verified by grep;
   remaining `"build.rs"` hits are filename strings, not keys).
   No behavior change (identical key strings; signatures untouched).
   The pre-existing tests only pinned distinctness and messages, so
   a new `each_failure_key_matches_its_const` test asserts all 20
   constructor keys against their consts (build suite 28 green).
   Neuter verified: reverting `stage_copy_failed` to a typo literal
   fails the new pin test (the old distinctness/message tests stay
   green, proving the pin carries the slice). Full workspace
   suite re-verified green after the slice (EXIT=0, zero failures,
   2963 passed; oxdock-core lib 652 ok; `cargo clippy --workspace
   --all-targets --all-features -- -D warnings` green; `cargo fmt
   --check` clean).
   Slice BitSet-1 landed (uncommitted): execution `ScopeSet`
   state plus marking, registries intact. `ScopeNode` gains
   `open_line`/`open_col` (opening step coordinates recorded at
   every walk push: lowered blocks, `FuncBody` definition sites,
   `For` headers, lowered arms by first step); `ScopeGraph::
   find_child_scope(parent, line, col)` resolves runtime frames
   (reusing the existing exact `func_scope_id` for calls);
   `ExecState` gains a cursor stack mirroring `scope_stack` 1:1
   plus per-unit live `ScopeSet`s, wired through `push_scope`/
   `pop_scope` (set on entry after the guard passes, cleared on
   exit), `fork` (cloned), and all five `ExecState` constructors.
   Marking hooks: step-loop markers (guard-gated), scoped arms
   and `while` bodies (first-step coords, no signature changes),
   `for` headers (header coords), calls (def-site `line`/`col`
   threaded into `FuncDefData` via a bundled `DefSite`), and
   module init (cursor parked, module root marked, restored after
   pop); `block_value` and host shapes stay bare (the binder
   ignores `Block` expressions, so no scope exists to mark).
   Pins: a `ScopeSet` unit test plus six `active_scopes`
   parity tests driving production paths end to end (taken
   `[env:]` blocks mark, untaken stay dark with no foreign aliasing,
   live block with a guarded first step marks via the block guard,
   `FuncBody` plus arm mark with clearing on early `RETURN`,
   recursion keeps the outer call marked across inner unwind,
   unmapped expression-block parents resolve nothing while executing,
   cross-unit init/call marking with permanent roots) via a
   test-only mid-run probe (explicit frames pop even on errors,
   so post-run state cannot observe entry-marking). Call isolation:
   `execute_call_entry` parks the cursor and the callee unit's set
   alongside the var/const/isolated swaps, so the callee runs with
   strictly `{root, func}` and the leaf recursion probe pins
   `{root, func}` (no caller-arm leak) while the outer probe keeps
   `{root, func, arm}`. Unit-root lifetime: entry root seeds at
   closure install, module roots at init; roots never clear, so
   straight-line runs project unit-top declarations. `ScopeNode` carries its static block guard;
   marker entry evaluates the block guard, not the opening step's
   combined guard. `pop_scope` skips root bits only (calls park
   the cursor and their unit's set, and the scope graph is acyclic,
   so the same `(unit, scope)` never appears twice on the cursor).
   Neutors: bare-push markers fails the marker pins (including the
   guarded-first-step pin); bare-push calls fails the call pins;
   bare-push arms fails the arm pin only; dropping
   `park_unit_scopes`/`restore_unit_scopes` fails the leaf
   recursion probe (caller arm leaks into the callee);
   root-clearing fails the cross-unit pin. Gates: `cargo test
   --workspace --tests` 2970/0 across 69 suites (lib 659),
   `cargo clippy --workspace --all-targets --all-features
   -- -D warnings` clean, `cargo fmt --check` clean.
   Slice BitSet-2 landed (uncommitted): scope-gated alias
   cutover, registries intact. `ScopeSet` gains the read API
   (`contains`/`len`/`is_empty`/`iter`, mirroring `ImportSiteSet`;
   `is_empty` is `O(1)` on the trimmed bit vector) plus its unit
   test. `ScopeGraph` records `type_decl_scopes` (declaration
   coordinates to owning scope) during the scope walk;
   `BoundTypeAlias` gains `scope: Option<ScopeId>`, `is_unit_top`,
   and retained canonical `target`, backfilled at the retention seam
   from both maps (`alias_decl_scope` returns `None` with no root
   fallback, so unwalked/dead declarations fail closed).
   `RetainedClosure` gains `live_type_alias_names` (projection
   outward from the live set, keeping every `ScopeSet` read
   primitive live) and `live_type_alias_target` (single-name gate
   returning the retained canonical spelling, so chained/custom
   spellings stay byte-identical): `TYPES()` lists aliases from
   the retained bound vectors through the execution `ScopeSet`
   instead of the runtime tables, and `TYPE_DESCRIBE` resolves
   through the single owner `ExecState::alias_target_for_unit`
   (bare locals via the retained live gate first, qualified
   `ALIAS::TYPE` and harvested bare names via the one retained
   harvest projection, never the runtime raw tables), so listing
   and describing agree. No second qualified walk: the harvest
   projection already owns executed-site shadowing, call floors,
   and subset gating, so a duplicate scan would leak shadowed
   unit-top targets. No `SCRIPT::` intercept: `SCRIPT` namespaces
   funcs, never `TYPE` aliases (and `AS SCRIPT` file aliases must
   keep resolving to the file's exports). The parser only accepts `TYPE` at
   unit top level (nested and guarded steps fail to parse), so
   every live alias declares the permanently live unit root and
   listings match the legacy unit-wide view exactly: the read path
   migrates with zero output change. Pin:
   `introspection_exact_parity_for_lists_and_describes` drives
   `FUNCTIONS()` (qualified `SCRIPT::F`, never bare `F`) and
   `DESCRIBE` inside a callee, `TYPES()`/`TYPE_DESCRIBE` at top
   level and inside a taken block (harvest `WIDGET` present only
   while the block is live), qualified `TYPE_DESCRIBE("LIB::WIDGET")`
   through an aliased file import, plus unknown-name failures on
   both describe paths, end to end; plus unit pin
   `retained_live_alias_projection_filters_by_scope` (`Some(0)` /
   `Some(1)` / `None` filtering). Neutors: emptying the
   live-alias projection fails the `TAKEN` listing assert; forcing
   `live_type_alias_target` to `None` fails the `TAKEN` describe
   assert; forcing `harvest_entry_for_unit` to `None` inside
   `alias_target_for_unit` fails the `LIB::WIDGET` describe assert,
   pinning the single-owner qualified path.
   Remaining for slice 3: `AliasTargets`, runtime harvest frames,
   and `validated_modules` deletion; `FUNCTIONS()`/`DESCRIBE`
   script-func gating (nested funcs are unbound today).
   Gates: `cargo test --workspace --tests` 2972/0 across 69 suites,
   `cargo clippy --workspace --all-targets --all-features
   -- -D warnings` clean, `cargo fmt --check` clean. (One
   `fuzz_multistep_parity` ENV-parity failure surfaced mid-slice on a
   newly generated random input; parser-only path with zero shared
   code with this diff, green on the clean re-run, seed
   side-effect reverted.)

    Slice BitSet-3a landed (uncommitted): `INSPECT` virtual entry,
    single owner. `native.rs` gains a free `inspect_virtual_meta()`
    constructor (stateless, so one definition serves every
    `P: ProcessManager`); `FUNCTIONS()` and `DESCRIBE()` project
    from it instead of restating the `FuncMeta` literal, resolving
    both `TODO: Make a "virtual function"` sites with byte-identical
    output. Pin: the parity e2e asserts `FUNCTIONS()` contains
    `INSPECT` and `DESCRIBE("INSPECT")` names it with its summary.
    Neuter: rewriting the constructor summary fails the e2e.
    Attempted and abandoned in the same slice: scope-gated
    script-func introspection. `BoundFuncSig.scope` is the func
    *body* scope, which pops on return while the func stays
    registered and callable, so a defining-scope liveness gate
    wrongly suppresses `SCRIPT::F` from top-level `FUNCTIONS()`
    after `F()` returns (caught by the parity e2e, reverted).
    Func visibility follows registration order, not defining-scope
    liveness (unlike aliases, which declare the permanently live
    unit root); retention-sourcing the listing would additionally
    newly list not-yet-defined funcs. Sourcing waits on nested-func
    binding, not on gating. Gates re-verified after the hoist:
    `cargo test --workspace --tests` 2972/0 across 69 suites,
    `cargo clippy --workspace --all-targets --all-features
    -- -D warnings` clean, `cargo fmt --check` clean, fuzz seed file
    untouched.
    Slice BitSet-4 landed (uncommitted): `native.rs`
    introspection off the raw alias tables. `ExecState::
    is_live_local_alias` (`typing.rs`, beside
    `alias_target_for_unit`) owns the local-alias existence read:
    retained bound vectors through the execution `ScopeSet`, never
    the runtime tables (missing unit short-circuits false, matching
    the old empty-set miss). Seven sites project from it: `TYPES()`
    harvest dedup, `SpelledGate` qualified-`SCRIPT` and bare
    branches, `render_resolve_target` named and generic-head
    `SCRIPT::` stripping, `type_describe` `SCRIPT::` normalization
    and `is_script_alias`. `TypeSnapshot::
    raw_alias_target_for_unit` deleted (zero production readers
    left); `native.rs` is grep-clean for `raw_aliases` and
    `alias_names_for_unit`. Unit-top aliases declare the permanently
    live root, so the live gate answers exactly like the old
    unit-wide table read. Pins: parity e2e gains
    `TYPE_DESCRIBE("SCRIPT::TAKEN")` (name plus summary) and
    `TYPE_DESCRIBE("LIST<TAKEN>")` (compound spelled gate plus
    generic-head strip); the raw-map isolation test is rewritten as
    `retained_alias_projection_isolates_units` with distinct
    per-unit targets (`STRING` in `unit_a`, `INT` in `unit_b`).
    Neuters: owner forced `false` fails the e2e; hardcoding the
    retained unit key to `unit_b` fails the isolation pin (unit-key
    conflation caught). Remaining raw-table readers are the
    resolution core and diagnostics (`resolve_bare_frozen`,
    `alias_names_for_unit`, `type_names_for_unit`), which migrate
    on a later slice. Gates: `cargo test --workspace --tests`
    2972/0 across 69 suites, `cargo clippy --workspace
    --all-targets --all-features -- -D warnings` clean, `cargo fmt
    --check` clean, fuzz seed file untouched.
    Slice BitSet-5 landed (uncommitted): runtime declaration
    resolution prefers retention, tables as fallback. New
    `LiveLocalAliases<'a>` borrowed view (`typing.rs`: retained
    bound slice plus execution live set, `Clone`+`Copy`,
    zero-allocation with clone-on-hit) replaces the per-call
    `HashMap` projection; single owner
    `ExecState::live_local_aliases` yields `Some` exactly when the
    unit has retained vectors *and* a seeded `active_scopes` entry,
    so uninitialized harvested libraries (retained but unseeded)
    fall back to the tables instead of serving an authoritative
    empty map. New `ResolveVisibility` bundle threads
    `harvest_visible` + `harvest_entries` + `local_aliases`
    (one param, no new `allow`; `#[derive(Default)]`); the
    outer `resolve_tag_with_targets` keeps its original shape,
    forwarding `default()`. `resolve_bare_frozen`: `Some` view
    served first (misses fall through to harvests/hosts/builtins,
    never back to tables), `None` keeps the table read. Runtime
    `Some`: `resolve_tag` + `resolve_tag_for_unit`; `None`: binder
    (3), static walk (3), param resolution (1), callerless
    target-explicit wrappers. Pins:
    `retained_local_aliases_shadow_registry_tables` (tables `INT`,
    retention `STRING` on a live scope: `STRING` wins bare and
    inside `LIST<T>`), `unseeded_unit_falls_back_to_registry_tables`
    (unseeded serves tables, seeded shadows, seeded-without-scope
    fails closed), plus parity-e2e `LET $w: TAKEN` /
    `LET $wl: LIST<TAKEN>` integration coverage (identical
    table/retention data there, so the load-bearing neuter lives
    on the disagreement pins). Neuters: helper forced `None`
    fails both precedence pins; caller-owned empty-set view
    (original SEV-1 shape) fails the unseeded arm; restores
    byte-clean (the empty-set fallback cannot live in the helper:
    the borrow checker rejects the local borrow). Gates:
    `cargo test --workspace --tests --no-fail-fast` 2974/0 across
    69 suites, `cargo clippy --workspace --all-targets
    --all-features -- -D warnings` clean, `cargo fmt --check`
    clean, fuzz seed file untouched. (One `fuzz_multistep_parity`
    ENV-parity failure surfaced mid-slice on a newly generated
    random input; parser-only path with zero shared code, seed
    side-effect reverted, green on the clean re-run.)
    Slice BitSet-6 landed (uncommitted): runtime harvest bindings
    retention-sourced. New single owner
    `RetainedClosure::defining_alias_entry` returning the named
    `DefiningAlias { target, tag }` (never a bare tuple), gated on
    `alias.is_unit_top` so dead (`scope: None`) and block-nested
    rows fail closed cross-unit exactly like the unit-local live
    gate; `defining_harvest_shape` is the single clone-or-default
    projection all seven `state.rs` / `import.rs` call sites use in
    one call. `harvest_bindings_for_executed` (bare plus qualified
    loops), `harvest_entry_for_name` (bare), and
    `qualified_harvest_entry_for_name` project from it, never
    `raw_aliases` / `type_registry.units` (`snapshot` stays only
    for host-owned tags). Import-time collision collection
    (`FileFull`, bare and aliased `FileHarvest`) and the callee
    owner-unit gate (`handlers.rs`: `closure.type_aliases`
    instead of `type_registry.units`) read the same owner. Pins:
    `harvest_bindings_prefer_retention_over_registry_tables`
    (manual retention, two same-shape libs `T = STRING`, lib2
    tables poisoned `INT`: all six sites recorded through
    `record_executed_import_site`, so every file arm stays
    idempotent on retention; bare `T` plus `L::T` plus `M::T`
    plus both single-name reads serve `STRING`; dead-row absent
    plus live-row present asserted); seven manual-retention
    fixtures carry live unit-top rows; `seeded_cross_unit_frame`
    seeds empty bound vectors for both units (production shape).
    Neuters: gate forced false fails the retention assert; bare
    import arm reverted to tables fails at record with
    `import.type_collision` (`INT` vs `STRING`); restores
    byte-clean. Gates: `cargo test --workspace --tests
    --no-fail-fast` 2975/0 across 69 suites, `cargo clippy
    --workspace --all-targets --all-features -- -D warnings` clean,
    `cargo fmt --check` clean, fuzz seed file untouched.
    (First full run caught two `frame_walk` failures from the
    unseeded manual helper; fixed before stamping. AMEND round:
    unit-top gate, named structs, record-path pin.)
    Slice BitSet-7 landed (uncommitted): qualified file-target
    branch retention-sourced. New single owner
    `type_binder::unit_top_alias_entry` for the `name &&
    is_unit_top` gate; `RetainedClosure::defining_alias_entry`
    projects from it, so the harvest cutover and the qualified
    branch share one fail-closed rule. `ResolveVisibility` plus
    `TargetScope` gain `defining_aliases:
    Option<&HashMap<String, Vec<BoundTypeAlias>>>`: `resolve_tag`
    and `resolve_tag_for_unit` pass `Some(&closure.type_aliases)`;
    both target-explicit `ExecState::resolve_tag_with_targets*`
    methods plus bind/static/param/test phases pass `None` and keep
    the legacy table read (phase isolation: a reused `ExecState`
    never leaks a prior run's retention into caller-supplied
    targets). The frozen file branch serves the defining file's
    live unit-top tag when retention owns the file, `continue`s
    past non-live rows so later targets under the same qualifier
    still bind (empty match set fails closed below), and falls back
    to the table only for files with no retained vectors. Pins:
    `qualified_file_targets_prefer_retention_over_registry_tables`
    (execute the import, poison tables `INT`: both execution entry
    points serve `STRING`; isolated snapshot block with
    `harvest_entries: None` proves `defining_aliases` alone reads
    retention while `None` reads poisoned `INT`; dead-first plus
    live-second targets under one qualifier bind `STRING`;
    single dead target fails closed) plus
    `unit_top_alias_entry_fails_closed_on_dead_rows` (live serves;
    dead, block-nested, and missing all miss). Neuters: defining
    gate `&& false` fails the retention assert; restoring the
    early `return Err(unknown())` fails exactly the multi-target
    assert; owner gate `&& false` fails both pins; restores
    byte-clean. (First pin draft resolved pre-execution with no
    sites/exports and post-compile poisoning missed the bound fast
    path; reworked to resolve-after-execution. AMEND round:
    continue semantics, table-pure target-explicit visible method,
    isolated plus multi-target pin.) Gates: `cargo test
    --workspace --tests --no-fail-fast` 2977/0 across 69 suites,
    `cargo clippy --workspace --all-targets --all-features
    -- -D warnings` clean, `cargo fmt --check` clean, fuzz seed
    file untouched.
    Slice BitSet-8 landed (uncommitted): script param resolution
    retention-sourced. `TypeSnapshot::resolve_script_params_visible`
    takes the `ResolveVisibility` bundle instead of separate
    `harvest_visible` / `harvest_entries` params (dropping the
    `too_many_arguments` allow; `ResolveVisibility` derives
    `Clone, Copy` so the per-param forward is a direct pass).
    Retention wiring lives in the state-owned
    `resolve_script_params_for_unit` (symmetric with
    `ExecState::resolve_tag_for_unit`); the target-explicit
    `resolve_script_params_with_targets_visible` stays table-pure
    (`None` / `None`, symmetric with
    `ExecState::resolve_tag_with_targets_visible`), so both
    `static_check` branches keep the tables and a reused `ExecState`
    never leaks a prior run's retention into caller-supplied
    targets. `live_local_aliases` is `pub(crate)` for the native
    free fn. Pin:
    `script_params_prefer_retention_over_registry_tables` (execute
    the import, poison entry `U` and lib `T` tables `INT`:
    synthetic `$a: U` serves retention via locals, `$b: L::T`
    via defining, through `resolve_script_params_for_unit`; the
    same spellings through the target-explicit entry point read
    the poisoned `INT`, pinning phase isolation). Neuters:
    `for_unit` delegated to table-pure fails the local retention
    assert; retention re-injected into `with_targets` fails exactly
    the table-pure assert; restores byte-clean. (AMEND round: wiring
    moved from `with_targets` to `for_unit`, `Copy` bundle,
    isolation assert.) Gates: `cargo test --workspace --tests
    --no-fail-fast` 2978/0 across 69 suites, `cargo clippy
    --workspace --all-targets --all-features -- -D warnings` clean,
    `cargo fmt --check` clean, fuzz seed file untouched.
    Structural follow-up (uncommitted, user-requested):
    `execute_steps` takes the `ExecuteSteps` bundle instead of ten
    positionals (mirroring the existing `InnerArgs` /
    `SingleStepArgs` pattern; `too_many_arguments` allow dropped).
    All fifty call sites (`steps`, `mod`, `import`, `mcp`,
    `handlers` x7, `tests` x39) construct the struct; no behavior
    change. Gates: `cargo test --workspace --tests --no-fail-fast`
    2978/0 across 69 suites, `cargo clippy --workspace
    --all-targets --all-features -- -D warnings` clean, `cargo fmt
    --check` clean, fuzz seed file untouched.
    Slice BitSet-9 landed (uncommitted): runtime diagnostics
    retention-sourced. New single owner `LiveLocalAliases::names`
    for the retention name projection; `RetainedClosure::
    live_type_alias_names` delegates to it, so listings never
    restate the loop. New `TypeSnapshot::
    unknown_type_diag_with_alias_names` owns the host-import merge
    and constructor call; the table `unknown_type_diag` delegates
    with its table names. Single owner `type_names_from_aliases`
    assembles startup-plus-aliases for all three type-name readers.
    New `TargetScope::unknown_diag` owns every frozen miss (bare,
    qualified, spelled): `Some` locals list the live retention
    names, `None` (bind, static walk, hand-built tables, unseeded
    units) keeps the table read. `ExecState::alias_names_for_unit`
    returns `locals.names()` directly when execution-ready, else
    tables; `ExecState::type_names_for_unit` is the shared assembly
    over the retention-aware aliases, so diagnostics match `TYPES()`.
    `TypeSnapshot` name methods stay table-pure for bind/static.
    Pin: `diagnostics_prefer_retention_over_registry_tables`
    (execute the import, poison both tables to `BOGUS`: runtime
    aliases/types list `U`, not `BOGUS`; `resolve_tag("NOPE")`,
    `"L::NOPE"`, `"A::B::C"`, `"L::INT"`, `"LIST<L::INT>"` all hint
    `U`, not `BOGUS`; unseeded `ghost` unit falls back to tables;
    snapshot still lists `BOGUS`, pinning phase isolation).
    Neuters: each of the three `unknown_diag` call sites reverted
    individually fails exactly its assert (bare, qualified,
    spelled); aliases forced table-only fails the listing assert;
    restores byte-clean. (AMEND round: per-site pins,
    `type_names_from_aliases` dedup, `locals.names()` direct,
    docstring fix.) Gates: `cargo test --workspace --tests
    --no-fail-fast` 2979/0 across 69 suites, `cargo clippy
    --workspace --all-targets --all-features -- -D warnings` clean,
    `cargo fmt --check` clean, fuzz seed file untouched.
    Slice BitSet-10 landed (uncommitted): closure retention moves
    by exact key-set drain. `compile_closure` no longer reads
    `type_registry.units`: the entry/file length-equality gate is
    gone, replaced by fail-closed `eval_closure_missing` checks on
    missing units plus a stray-key drain (`resolved_aliases` must
    be empty after the loop, so the move is a bijection, not a
    subset). Justified by construction: `bind_type_aliases`
    projects tables through the single owner
    `unit_map_from_bound_aliases` (one map entry per bound alias,
    names unique per unit since duplicates fail closed at bind),
    so lengths agree exactly and a second table lookup could only
    drift. `closure.rs` now has zero `type_registry` reads
    (acceptance grep progress); the remaining table readers are
    the bind/static core (`resolve_bare_frozen` `None` path,
    `resolve_qualified_frozen` file branch,
    `TypeSnapshot::alias_names_for_unit`) plus the
    `bind_type_aliases` writer itself, which migrate on later
    slices. Pin: full suite green with every `compile_closure`
    path executing the edited move (all retention pins pass
    through it, and the stray drain never misfires on real
    closures); no new test (both fail-closed arms could only fire
    on a binder bug, and no test constructs that state).
    Gates: `cargo test --workspace --tests --no-fail-fast`
    2979/0 across 69 suites, `cargo clippy --workspace
    --all-targets --all-features -- -D warnings` clean, `cargo fmt
    --check` clean, fuzz seed file untouched.
    Slice BitSet-11 landed (uncommitted): `with_scope_aliases`
    deleted with all six call sites. The persist loop after
    `build_unit_tables` is now the single bind-time writer of
    `raw_aliases` during validation: every deleted call rewrote
    one unit's map with byte-identical content (`unit_defs` is
    projected 1:1 from `raw_bare`, same keys and targets the
    persist loop wrote, and the persist loop strictly precedes
    all six sites inside `validate_script_closure`), so the
    overwrites were pure redundancy. Each site is now a plain
    block over the outer `exec` directly (standard auto-reborrow
    at `&mut`/`&` call sites, so no shadowing is needed and the
    outer binding stays live for later sites); the four
    unit-returning blocks end as bare `}` with no trailing
    `Ok(())`, and the two call-returning blocks carry `?` on the
    inner call expressions. `unit_defs` survives as the
    `SiteGateSets.aliases` borrow source (file site); the
    wrapper-only `defs`/`entry_defs` bindings are gone and
    `entry_lets` is declaration-only (`Vec::new()` never read).
    No behavior change: resolution still reads the same maps.
    Pin: full suite (every checker path executes the spliced
    blocks); no new test (deleted code wrote identical bytes).
    (AMEND round: shadow-lets removed, `Ok(()) }?;` residue
    stripped, `?` moved onto the inner calls.) Gates: `cargo
    test --workspace --tests --no-fail-fast` 2979/0 across 69
    suites, `cargo clippy --workspace --all-targets --all-features
    -- -D warnings` clean, `cargo fmt --check` clean, fuzz seed
    file untouched.
    Slice BitSet-12 landed (uncommitted):
    `TypeSnapshot::alias_names_for_unit` is raw-only. The deleted
    table union restated the same key set: the persist loop after
    `build_unit_tables` writes `raw_bare` keys while
    `bind_type_aliases` projects the same `raw_bare` names through
    `unit_map_from_bound_aliases`, so listings agree by
    construction and the second loop could only duplicate. No
    behavior change: bind/static diagnostics list the same names.
    Pin: full suite (every `unknown_type_diag` path executes the
    edited listing); no new test (deleted loop wrote identical
    bytes on populated units, empty on empty ones). (AMEND round:
    full workspace gates executed; green proves no table-only
    seeder remains: every `type_registry.units` writer in tests
    pairs with `set_raw_aliases_for_unit`, and the poison pin still
    passes since both were poisoned to `BOGUS`.) Gates: `cargo
    test --workspace --tests --no-fail-fast` 2979/0 across 69
    suites, `cargo clippy --workspace --all-targets --all-features
    -- -D warnings` clean, `cargo fmt --check` clean, fuzz seed
    file untouched.
    Slice BitSet-13 REVERTED under FAIL verdict: the bare
    `defining_aliases` middle path was unsound and is fully backed
    out (working tree matches HEAD `c81884c6`). Two load-bearing
    findings, both verified in-tree: (a) runtime `resolve_tag`,
    `resolve_tag_for_unit`, and `resolve_script_params_for_unit`
    pass `defining_aliases: Some` unconditionally, so the new
    branch would hijack unseeded-unit bare lookups away from
    tables, breaking `unseeded_unit_falls_back_to_registry_tables`;
    (b) `bind_type_aliases` emits every row with `is_unit_top:
    false` (backfill lives in `compile_closure`, never in
    `validate_script_closure`), so `unit_top_alias_entry` matches
    nothing on the threaded binder output, and nested/dead rows in
    tables have no bound unit-top counterpart anyway. Sound rule
    restated: `defining_aliases` holds backfilled retention only,
    never raw binder output. Next registry step must not filter
    unbackfilled vectors through `unit_top_alias_entry`.
    Slice BitSet-14 landed (committed as cde9eebd): `unit_top_alias_tag`
    projects through the single `unit_top_alias_entry` owner
    instead of a restated name-only `find`, so block-nested
    same-name rows never shadow the unit-top declaration and dead
    rows miss exactly like `defining_alias_entry`. Backfilled
    retention only: both readers (`verified_unit_top_alias_tag`
    fast path, `executed_type_harvest_tag` defining-file arm) serve
    `RetainedClosure::type_aliases`, which `compile_closure`
    backfills; no raw binder output flows here. No behavior change
    on production vectors (backfill sets `is_unit_top` exactly on
    root-scoped rows). Pin:
    `unit_top_alias_tag_skips_non_unit_top_rows` (nested-first
    same-name vector serves the unit-top `STRING`; dead-only vector
    misses). Neuter: restoring the name-only `find` fails the pin;
    restore byte-clean. Gates: `cargo test --workspace --tests
    --no-fail-fast` 2980/0 across 69 suites, `cargo clippy
    --workspace --all-targets --all-features -- -D warnings` clean,
    `cargo fmt --check` clean, fuzz seed file untouched.

## 7c. RetainedTypeHarvest origin enum (done)

`RetainedTypeHarvest` in `crates/oxdock-core/src/exec/state.rs` now
stores a single `TypeHarvestOrigin` enum (`File { file }` |
`Host { host }`), so the unrepresentable `(None, None)` and
`(Some, Some)` states are gone. Writers in `closure.rs` build the
enum, `executed_type_harvest_tag` matches on it, tests assert the
`Host` variant.

## 7d. DefSite unification (done: 7d-1 76e0e7f8, 7d-2 90f78eb3, 7d-3 02461983)

Slice 7d-1 defines the canonical `DefSite` in
`crates/oxdock-core/src/exec/type_binder.rs` (`new`, `unknown`,
`from_step`; ordered derives, no `Default`, no speculative
`to_span`) and migrates the binder plus typing owners:
`ScopeKind::FuncBody`, `ScopeNode::open_site`, `ScopeGraph`
scope-key maps and resolvers (`find_child_scope`,
`func_scope_id`, `alias_decl_scope`, `push_scope`,
`lowered_open_coords`), `BoundFuncSig`, `BoundBind`,
`BoundTypeAlias`, `TypeAliasSpelling`, `SpelledTypeAlias`.
`native::DefSite` is deleted in favor of a temporary
`TODO(7d-2)` re-export; `closure`, `state`, and `handlers`
bridge to the new signatures (`alias_decl_scope`,
`unit_top_bind_tag`, `func_sig`, `find_child_scope`,
`func_scope_id`, retention backfill) with no behavior change.
Synthetic origins spell `DefSite::unknown()` (`try_build_test_tables`,
`seeded_cross_unit_frame`). Pin: scope-key, retention, and
ordering tests cover the keys; `bound.sort_by_key` orders on the
site. Gates: `cargo test --workspace --tests --no-fail-fast`
2979 passed, 0 failed across 69 suites, `cargo clippy --workspace
--all-targets --all-features -- -D warnings` clean, `cargo
fmt --check` clean, fuzz seed file untouched.

Slice 7d-2 deletes the `native::DefSite` re-export and migrates
the runtime retention plus lowering owners: `FuncDefData.site`,
`FuncSigResolve.site`, `RawFuncDef.site`, retention lookups
(`unit_top_bind_tag`, `func_sig`, `verified_func_sig`,
`verified_unit_top_bind_tag`), scope entry
(`resolve_child_scope`, `enter_scope`, `enter_block_scope`),
`LoweredStep::Block.site` with the named `BlockMeta` bundle
(replacing the bare `block_meta` tuple), handler bundles
(`ForLoop`, `DefineFunc`, `AssignCapture`, `AssignAsync`,
`AwaitBind`, `resolve_for_key_tag`, `assign`), `SingleStepArgs`,
`dispatch_flow_step`, `first_step_coords`,
`bound_bind_tag_or_resolve`, `HarvestedFuncView`, and all test
seeds (`probe_lib`, `seeded_state`, `CrossUnitFrameSeed`,
`run_join`, `block_openers` consumers). `RawFuncDef` drops its
now-unsatisfiable `Default` derive (no production or test
`Default` construction exists). Pin: scope-marking, retention,
and cross-unit frame tests cover the keys; error attribution
renders unchanged. Gates: `cargo test --workspace --tests
--no-fail-fast` 2979 passed, 0 failed across 69 suites, `cargo
clippy --workspace --all-targets --all-features -- -D warnings`
clean, `cargo fmt --check` clean, fuzz seed file untouched.
Remaining `line: usize` hits in `crates/oxdock-core/src/exec/`
are the `DefSite` definition itself, the `static_check` owners
(Slice 7d-3), and test helpers constructing parser `Step`s.

Slice 7d-3 migrates the `static_check` owners plus the yielding
diagnostics: `FuncSite.site`, `UnitFuncSite.site`,
`FuncInfo.site`, `Scope.pos` (named `pos` beside the existing
guard `site`), `step_pos(site, idx)`, the named `YieldedTy { tag,
site }` bundle replacing the bare `(TypeTag, usize, usize)` tuple
in `WalkOut.types`, the `nested:` key rendering
`info.site.line`/`info.site.col`, `CollectedProbe.site`,
`make_func_info`/`define_collected` taking `site: DefSite` with
callers passing `DefSite::from_step(step)`, and the four
yield-line diagnostics (`check_async_void_yield`,
`check_async_return_mismatch`, `check_func_void_yield`,
`check_func_return_mismatch`) taking `site: DefSite` and rendering
`site.line`. Parser `Step` construction (`walk_wrapped`, test
`func_step`/`step_at`/`lined`/`alias_step`/`funcdef_at` helpers)
keeps its `line`/`col` fields. Pin: return-mismatch, void-yield,
and async-yield tests cover the renamed paths with byte-identical
messages. Gates: `cargo test --workspace --tests --no-fail-fast`
2979 passed, 0 failed across 69 suites, `cargo clippy --workspace
--all-targets --all-features -- -D warnings` clean, `cargo
fmt --check` clean, fuzz seed file untouched. Acceptance grep
`line: usize` in `crates/oxdock-core/src/exec/` hits only the
`DefSite` definition and parser-`Step` test constructors.

Replace every `line: usize, col: usize` field pair (about 41 sites
in `oxdock-core`, including `FuncDefData` and call-site bundles)
with the single `DefSite { line, col }` owner now canonical in
`crates/oxdock-core/src/exec/type_binder.rs`. One struct so coordinate
pairs can never transpose at a call site and the key rule
(`func_scope_id`, `alias_decl_scope`, registration lookups) lives
once. Land as a subtractive slice after the BitSet registry
deletion: mechanical field replacement plus constructor updates,
no behavior change. Pin: existing scope and retention tests cover
the keys; acceptance grep `line: usize` hits only the `DefSite`
definition itself.

## 8. Review rule

Sign-off certifies this diff: single lowering path, symbol-path
references (no line numbers), acceptance greps run, differential
static/runtime resolution tests green.
