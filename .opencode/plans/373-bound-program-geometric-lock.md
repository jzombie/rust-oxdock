# Issue #373: Geometrically lock the bound program: type-level seams plus an architectural fitness test

Source: https://github.com/jzombie/rust-oxdock/issues/373
State: open
Labels: enhancement
Status: In progress (started)
Scope amendment: Issue text says no new crate. That constraint is
superseded. The adopted lock uses Cargo DAG isolation with three new
crates (oxdock-types, oxdock-binder, oxdock-exec) plus the oxdock-core
facade. See Section 8. Scanner Section 7 is deleted.
Author: @jzombie
Created: 2026-12-10T21:28:08Z
Updated: 2026-12-11T00:04:20Z
Comments: 1

---

## Issue body

### Title
Geometrically lock the bound program: type-level seams plus an architectural fitness test

### Body (verbatim)

## Background

PR #368 completes the bound-program arc: execution runs entirely from the compile-once bound program. Raw `&[Step]` execution is deleted, resolution is unit-scoped, and the end state is defined by four structural audits over `crates/oxdock-core/src/exec/`. These four are normative. When this issue closes, none of them rests on reviewer knowledge:

- no `execute_steps` / `execute_single_step` / `SingleStepArgs` / `define_pipeline!` / `execute_command` anywhere in `exec/`
- every `.scope_enter` / `.scope_exit` read confined to `closure.rs`
- no `resolve_tag` / `parse_spelling` in `handlers.rs`, `steps.rs`, `import.rs`, `args.rs`, `state.rs`, `diagnostics.rs`
- `ExecState` free of `AliasTargets`, `HarvestEntry`, harvest frames, and `validated_modules`

Nothing in `cargo test` enforces them today, so they start rotting the day the PR merges.

## Problem

The regression mode that matters is not deletion, it is parallel bypass. A future session leaves `ScopeGraph` and `BoundFuncSig` untouched (so all existing tests stay green) and adds a fresh raw `&[Step]` loop or a one-off `parse_spelling` call inside `handlers.rs` or `import.rs`, because that is faster than wiring through the binder. Reviewer knowledge does not catch that. Neither would an LSP built as a lock: an extra consumer only resists deletion or signature breakage, which is the wrong failure mode, and it costs wider `pub` visibility plus protocol-maintenance friction on every legitimate refactor.

## Approach

The geometry is locked inside the workspace with two mechanisms, no new crate. Both land in this issue; neither is a follow-up.

**1. Make the wrong path unrepresentable.** Every audit above becomes a type boundary where one is expressible:

- Fold markers: `scope_enter` / `scope_exit` become unreadable and unconstructible outside the fold owner. Parser constructors keep setting them (every `Step` literal must), but no code outside `closure.rs` can read them or do marker arithmetic. A re-invented flat counter fails to compile.
- Resolution: the single-owner functions (`resolve_tag_for_unit`, `collect_proof_bodies_step`, `script_func_params`) remain the only `pub` paths to their facts, so the convenient thing and the correct thing are the same function. No second public spelling of the same lookup may be introduced.

**2. Lock the remainder with an architectural fitness test.** Whatever the type system cannot express is asserted by a single test module in `oxdock-core` that reads its own source files and checks all four audits, every assertion carrying a comment naming the invariant it encodes. It runs on every `cargo test --workspace`, with zero protocol overhead and nothing to bit-rot when no geometry changes.

## Acceptance criteria

- [ ] Every audit in Background is enforced either by a type boundary or by the fitness test. None remains convention-only. Partial coverage does not close this issue.
- [ ] The fitness test fails when a bypass is introduced (prove by adding a temporary violation, watching it fail, reverting).
- [ ] Full gates green: `cargo test --workspace --tests --no-fail-fast`, clippy with `-D warnings`, `cargo fmt --check`, rustdoc with `-D warnings`.

## Non-goals

- No LSP in this issue. Build the LSP when there is an editor to serve; as an anti-regression lock it underperforms the fitness test on every axis (surface area, bypass detection, maintenance cost).
- No behavior change. Scripts and the Host Rust API are unaffected; this issue only constrains where the existing behavior may live.

---

## Comments (verbatim, 1 total)

### Comment 1 by @jzombie on 2026-12-10T21:30:57Z
Link: https://github.com/jzombie/rust-oxdock/issues/373#issuecomment-7601131054

## What this lock covers, and where its edge sits

Locking the four audits converts silent drift into loud failure for every bypass shape seen so far. This note records what the mechanism guarantees, what it cannot, and how the implementation should narrow the remainder. Future readers: treat this as part of the issue's intent.

## What is fully locked

- **Bypass via old names and places.** A new raw `&[Step]` loop, a `parse_spelling` call inside `handlers.rs` or `import.rs`, a harvest frame on `ExecState` all fail visibly on the next `cargo test --workspace` run. This covers most practical risk, because bypasses reach for the familiar path (the old helper, the adjacent module), not an invented one.
- **New variants without handling.** Exhaustive matches on `BoundStepKind` mean a new step kind or branch shape fails to compile until every consumer handles it. That half is genuine unrepresentability, not convention.

## The gap the test cannot close by itself

- **Duplication under novel names.** Nothing mechanical stops a session from adding a fresh-named function (for example, a new lookup helper in `handlers.rs`) that restates single-owner logic under identifiers the banned list has never seen. A source-scanning test bans names and places, never semantics. Detecting "this is the same rule restated" remains a reviewer judgment backed by the single-owner rule.
- **New files.** If the test asserts over a fixed file list, a new module sidesteps every audit by not being on the list.

## How the implementation narrows the gap

- **Scan the directory, not a fixed file list.** The test enumerates every file in `crates/oxdock-core/src/exec/` and requires each one to either pass the audits or carry an explicit exemption with a reason. A new file containing a bypass is then covered by default instead of invisible by default.
- **Treat the banned-name list as living.** When review catches a novel-name duplicate, its name joins the banned list in the same change that removes the duplicate. The test gets stronger with each catch instead of staying frozen at the four founding audits.
- **Force cheats into the open.** Total mechanical prevention of duplication is not achievable. The goal is that any future bypass must invent novel names in novel files, which is exactly the shape that looks conspicuous in review.

## What done means

All four audits enforced by type boundary or fitness test, the test built as a directory scan with an allowlist, and the prove-it-fails-then-revert demonstration run against at least one audit from each list above.

---

## Design response to review (SEV-1 and SEV-2 fixes)

This section turns the verbatim issue into an implementable plan. It records verified
codebase facts, then specifies the type seams and the scanner so no audit stays
convention-only. Prose in this file avoids em dashes and en dashes per AGENTS.md.

### 0. Verified baseline (checked 2026-12-11)

- `Step` is defined in `crates/oxdock-parser/src/ast.rs:780` with `pub scope_enter: usize`
  and `pub scope_exit: usize` (verified: `ast.rs:564` is `impl PartialEq<str> for Arg`,
  not `Step`). `closure.rs` is in `oxdock-core`. Rust has no cross-crate
  `pub(in ...)` visibility, so a plain field getter cannot confine reads to `closure.rs`.
- `crates/oxdock-macros/src/lib.rs:1721-1733` (`emit_step`) reads `step.scope_enter` and
  `step.scope_exit` at macro expansion time and emits
  `oxdock_parser::Step { scope_enter: ..., scope_exit: ..., .. }` literals into
  downstream crates (`xtask`, `oxdock`, `oxdock-cli`, `oxdock-doc-tests`,
  `oxdock-render`, snapshot fixtures) that depend on `oxdock-parser` with
  default features. A constructor gated behind `proc-macro-api` would fail those
  expansions, so only the compile-time getter may be gated.
- Production `Step` literals with markers exist in `exec/steps.rs:457`,
  `exec/static_check.rs:6255`, `oxdock-build/src/track.rs:535`, plus test fixtures in
  `exec/closure.rs`, `exec/type_binder.rs`, and `fuzz_parity.rs:991,993,1253`.
  Additional migration sites: `oxdock-parser/src/lib.rs:531-536,648-653` (unit tests
  reading markers), `oxdock-parser/tests/integration/platform_display.rs:19,46`
  (external integration crate constructing `Step` with markers), and
  `oxdock-macros/src/lib.rs:2084,2155,2178` (macro unit tests).
- `collect_proof_bodies_step` (`exec/type_binder.rs:3646`) and `script_func_params`
  (`exec/native.rs:2179`) are currently private `fn` items. They must stay private.
- Wide-open public bypasses exist now: `ExecState::resolve_tag_with_targets`
  (`typing.rs:1906`), `ExecState::resolve_tag_with_targets_visible` (`typing.rs:1930`),
  `TypeSnapshot::resolve_tag_with_targets` (`typing.rs:648`),
  `TypeSnapshot::resolve_tag_with_targets_visible` (`typing.rs:670`),
  `resolve_script_params_with_targets_visible` (`native.rs:1245`),
  `TypeSnapshot::resolve_script_params_visible` (`native.rs:1172`).
- `exec/mod.rs:47,55` publicly re-exports `AliasTargets` and `HarvestEntry` (plus
  `HarvestBindings`, `TypeHarvestOrigin`, `TypeRegistry`, `TypeSnapshot`) to the crate
  root via `oxdock-core/src/lib.rs:4` (`pub use exec::*`), with zero external users.
- `ExecState<P>` lives in `exec/state.rs:71` with `pub type_env: TypeSnapshot` at
  `state.rs:135`. The same file defines
  `pub type HarvestBindings` (`state.rs:1337`), `pub struct HarvestEntry`
  (`state.rs:1350`), and `TypeSnapshot` harvest methods (`state.rs:976-1201`).
  A flat file scan of `state.rs` cannot distinguish struct fields from neighbors.
  `ExecState { ... }` literals exist in `exec/mod.rs:401`,
  `exec/conformance.rs:346` (test and `test-harness` builds), and
  `exec/tests.rs:1303,24316`. The struct header carries generics
  (`pub struct ExecState<P: ProcessManager>`), so the scanner must skip `<...>`
  and `where` clauses before matching the body.
- Public surface chain: `exec/mod.rs:61-68` re-exports `BuildUnitTablesInput`
  (holding `pub targets: &HashMap<String, AliasTargets>` and
  `pub harvests: &[HarvestRequest]`), `HarvestRequest`
  (holding `pub origin: TypeHarvestOrigin`), `SpelledTypeAlias`,
  `build_unit_tables`, `collect_spelled_type_aliases`, `collect_type_aliases`,
  and `BoundTypeAlias`, none of which has callers outside `exec/`. Narrowing
  `TypeSnapshot` or `AliasTargets` alone would trigger `private_interfaces`
  and rustdoc `-D warnings` failures.
- `canonicalize_spelling` call sites today are only `typing.rs` (import at line 23,
  calls at 678 and 1385) and `native.rs:4594`. Do not pre-seed `type_binder.rs`,
  `state.rs`, or `closure.rs` in the allowlist without a live call site.
- `Cargo.toml:38` sets `edition = "2024"`, so the lexer must handle byte strings
  (`b"..."`), raw byte strings (`br#"..."#`), C strings (`c"..."`), raw C strings
  (`cr#"..."#`), and lifetime tokens (`'a`, `'static`) distinct from char literals.
- `Checker::resolve_tag` lives in `static_check.rs:3464`. Doc comments containing
  banned substrings exist in `static_check.rs:5121`, `type_binder.rs:771`,
  `typing.rs:1887,1928`, `state.rs:1394`. Inline `#[cfg(test)]` modules exist in
  `steps.rs`, `static_check.rs`, `type_binder.rs`, `closure.rs`, `native.rs`.
- `BoundProgramArgs` (`exec/steps.rs:1185`) and `BoundInnerArgs` still carry
  `steps: &[Step]` for positions, needles, and leaf-count bookkeeping.

### 1. File inventory (22 files in `crates/oxdock-core/src/exec/`)

`args.rs`, `capture.rs`, `closure.rs`, `conformance.rs`, `diagnostics.rs`, `engine.rs`,
`exit.rs`, `fs_ops.rs`, `function_names.rs`, `handlers.rs`, `import.rs`, `io.rs`,
`mcp.rs`, `mod.rs`, `native.rs`, `remote.rs`, `state.rs`, `static_check.rs`,
`steps.rs`, `tests.rs`, `type_binder.rs`, `typing.rs`.

The scanner must walk this directory recursively, not a fixed 6-file list, so
`engine.rs`, `mcp.rs`, `remote.rs`, `mod.rs`, `io.rs`, `capture.rs`, and any future
subdirectory cannot sidestep the audits.

### 2. Parser seam: remove raw markers from the public AST surface

Goal: `usize` scope counters are never exposed via any public getter to `oxdock-core`
at all. `closure.rs` wraps a parser-owned fold entrypoint. Arithmetic on markers
outside `oxdock-parser` fails to compile; calling `__from_macro` or the parser fold
entrypoint outside `closure.rs` fails the fitness test.

- In `crates/oxdock-parser/src/ast.rs`, define
  `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct ScopeMarkers`
  with private `enter: usize` and `exit: usize` fields and
  `pub const NONE: Self`. Replace the two `pub usize` fields on `Step` with a
  `pub scope: ScopeMarkers` field. `Step::eq` must compare
  `self.scope == other.scope` identically to today, preserving exact `PartialEq`
  marker equality semantics with zero behavior change (required by the Non-goal).
- Gate only the proc-macro inspection accessor behind the feature, for example
  `#[cfg(feature = "proc-macro-api")] #[doc(hidden)] pub const fn __macro_counts(self) -> (usize, usize)`.
  Expose the macro-emission constructor unconditionally with no feature gate, for
  example `#[doc(hidden)] pub const fn __from_macro(enter: usize, exit: usize) -> Self`,
  so `oxdock!` expansions compile in every downstream crate regardless of feature flags.
- Expose clean unmarked constructors on `Step`, for example
  `Step::unmarked(guard, kind)` and `Step::unmarked_at(guard, kind, line, col)`.
  Migrate synthetic construction in `steps.rs:457`, `static_check.rs:6255`,
  `oxdock-build/src/track.rs`, `oxdock-cli`, `oxdock-net-plugin`, core tests,
  `fuzz_parity.rs`, `oxdock-parser/src/lib.rs:531-536,648-653`,
  `oxdock-parser/tests/integration/platform_display.rs:19,46`, and
  `oxdock-macros/src/lib.rs:2084,2155,2178`, plus the integration suites that
  construct `Step` literals directly: 46 sites in
  `crates/oxdock-core/tests/integration/commands.rs`, 3 sites in
  `crates/oxdock-core/tests/integration/incremental.rs`, and 1 site in
  `crates/oxdock-logic-tests/tests/oxdock_macro_corpus.rs` (around line 1242).
  Add `Step::clear_scope_markers(&mut self)` for
  `fuzz_parity.rs:991` parity mutation paths.
- Move the raw flat-marker arithmetic kernel (`flat_top_level_steps` and the raw
  scope-stack fold) into `oxdock-parser` so no `oxdock-core` module performs marker
  arithmetic. `exec/closure.rs` (`flat_top_level_steps`, `lower_blocks`) calls the
  parser fold entrypoint and builds `LoweredStep` with `DefSite`.
- For `oxdock-macros/src/lib.rs:1721-1733`, read markers via the gated
  `__macro_counts` accessor at expansion time and emit the unconditional
  `ScopeMarkers::__from_macro(enter, exit)` or `Step::__from_macro(...)`
  constructor into the caller token stream.
  The fitness test bans `__from_macro` in both spans of every `exec/`
  file except `closure.rs` test spans (the fold owner's own unit tests),
  bans `__macro_counts` in both spans of every `exec/` file including
  `closure.rs` (workspace feature unification compiles the gated
  accessor in for workspace-wide runs, so an unchecked read would
  build), and bans the raw parser fold entrypoint everywhere in
  `oxdock-core` outside `closure.rs`.
- Convert synthetic non-zero marker unit tests in `static_check.rs:7550` and
  `type_binder.rs:4190,4222,4263,6487` to parse real DSL strings via
  `oxdock_parser::parse_script` or to construct `LoweredStep::Block` directly.

Result: parser constructors keep setting markers, but no code outside `closure.rs`
  (via the parser fold wrapper) can read them or do marker arithmetic.

### 3. Visibility lockdown in `oxdock-core`

- Keep `collect_proof_bodies_step` private to `type_binder.rs` and `script_func_params`
  private to `native.rs`. The fitness test asserts no parallel `FuncParam` synthesis
  for `FuncKind::Script` and no duplicate proof-body step walker exists in `exec/`.
- Remove `AliasTargets`, `HarvestEntry`, `HarvestBindings`, `TypeHarvestOrigin`,
  `TypeRegistry`, `TypeSnapshot`, `RegisteredType`, `BuildUnitTablesInput`,
  `HarvestRequest`, `SpelledTypeAlias`, `BoundTypeAlias`, `AliasTarget`,
  `build_unit_tables`, `collect_spelled_type_aliases`, and `collect_type_aliases`
  from `pub use` in `exec/mod.rs` (and therefore from the crate root). Narrow
  their definitions alongside `AliasTargets` and `HarvestEntry` to `pub(crate)`
  within `exec` (uniform `pub(crate)`, not `pub(super)`: `mod.rs:3,21` declares
  `pub(crate) mod closure;` and `pub(crate) mod type_binder;`, and
  `BindImportCtx` at `type_binder.rs:2367` is `pub` inside a `pub(crate)` module
  holding `&AliasTargets` and `&TypeSnapshot`, so `pub(super)` types would trip
  intra-crate `private_interfaces` against that `pub(crate)` reachability).
  Narrow `ExecState::type_env`
  (`state.rs:135`) from `pub` to `pub(crate)`. Change all sibling internal fields
  on `ClosureGraph` (`closure.rs:838-850`: `files`, `exports`, `directives`,
  `host_mods`, `blocks`, `scopes`, `calls`, `visible`, `func_sigs`, `binds`,
  `type_aliases`, `bound_exprs`, `return_proofs`, none of which are read outside
  `exec/`) from `pub` to `pub(crate)`, so narrowing `BoundTypeAlias` does not
  trigger `private_interfaces` on the still-exported `ClosureGraph::type_aliases`
  returned by `compile_graph_with_fs_modules_and_entry` (`mod.rs:480`).
  Implementation note: only `type_aliases` is narrowed, and then removed
  outright (see below). Narrowing all 13 fields exposes the write-only
  production tables to dead-code analysis (they are read only by tests),
  and `pub(crate)` fields cannot carry exemptions in `oxdock-core`. The
  other twelve fields stay `pub`, so their types remain reachable from
  the exported `ClosureGraph` and the existing test-inspection reads
  keep compiling with no behavior change.
  Remove `FunctionRegistry` from `pub use` in `mod.rs:47` and narrow both
  `FunctionRegistry` (`native.rs:1729`) and
  `FunctionRegistry::exported_metas` (`native.rs:2503`, called exclusively in
  `exec/mcp.rs`) to `pub(crate)`, so narrowing `AliasTargets`
  does not trigger `private_interfaces` on `exported_metas`. Verify with
  `cargo doc --workspace --no-deps` under `RUSTDOCFLAGS="-D warnings"` that no
  private or crate-internal type leaks into a `pub` signature.
- Narrow `ExecState::resolve_tag_with_targets`,
  `ExecState::resolve_tag_with_targets_visible`,
  `TypeSnapshot::resolve_tag_with_targets`,
  `TypeSnapshot::resolve_tag_with_targets_visible`,
  `TypeSnapshot::resolve_script_params_visible`, and
  `resolve_script_params_with_targets_visible` from `pub` to `pub(crate)` or
  narrower. Leave `ExecState::resolve_tag_for_unit` and
  `resolve_script_params_for_unit` as the sole runtime resolution entry points.
  Implementation note: `ExecState::resolve_tag_with_targets` and its
  `_visible` twin had zero callers (all production paths go through
  `resolve_tag_for_unit` or `TypeSnapshot` directly), so both are deleted
  rather than narrowed; the Audit 3 allowlist stays live through the
  `TypeSnapshot` definitions. `TypeSnapshot::type_names_for_unit` was
  likewise uncalled and is deleted (`ExecState::type_names_for_unit` stays
  for diagnostics). `ScopeSet::len` and `iter` are test-only helpers and
  move to a `#[cfg(test)]` impl. `ClosureGraph::type_aliases` was
  write-only in production and read only by one test, so the field is
  removed and that test asserts the retained copy in `state.closure`
  instead; no other `ClosureGraph` tables change.
- Audit `BoundProgramArgs` (`exec/mod.rs:568`, `exec/steps.rs:1185`): verify whether
  raw `steps: &[Step]` can be eliminated, or confine it strictly to diagnostic span
  lookup if still required, so handlers and `StepCtx` have zero access to raw
  `&[Step]` for dispatch.
- Rename `Checker::resolve_tag` in `static_check.rs:3464` to
  `Checker::resolve_static_tag` so the bare identifier `resolve_tag` has zero
  exemptions across the `exec/` production tree.

### 4. Fitness test architecture (recursive, token-aware directory scanner)

Location: the fitness test lives at
  `crates/oxdock-core/tests/architectural_fitness.rs`, outside `src/exec/`, so
  the walked directory keeps 22 files and the test needs no self-scan exemption.
  It runs on every `cargo test --workspace --tests`.

Compliance:

- Zero `#[allow(...)]` attributes in `oxdock-core` per AGENTS.md. Resolve
  `clippy.toml` `disallowed_methods` and `disallowed_types` by using `oxdock-fs`
  abstractions (`GuardedPath`, `PathResolver`) for traversal, never raw `std::fs`.
  Never call `DirEntry::path()`: it materializes a `std::path::PathBuf` and trips
  `clippy::disallowed_types` under `-D warnings`.
- Annotate filesystem-reading tests with
  `#[cfg_attr(miri, ignore = "scans workspace source tree on host filesystem")]`
  with that concrete reason, per the Miri isolation rule.
- No em dashes or en dashes in added comments or docstrings.

Discovery:

- Anchor at `env!("CARGO_MANIFEST_DIR")` and recursively walk
  `crates/oxdock-core/src/exec/` via `PathResolver::read_dir_entries`. For each
  entry, extract the name with `entry.file_name().into_string()` (failing closed
  on non-UTF-8 filenames), join onto the parent `GuardedPath` with
  `parent.join(&name)`, and branch on
  `resolver.entry_kind_no_follow(&child)`: recurse on `EntryKind::Dir`, scan
  `.rs` files on `EntryKind::File`, and fail immediately on `EntryKind::Symlink`
  or any non-`.rs` file, so an out-of-tree file cannot be linked in or skipped
  silently. Fail immediately on any unregistered subdirectory or file that does
  not pass all default audits.
- Sort directory entries lexicographically by relative path before running the
  four audits, so violation output order is deterministic across Linux, macOS,
  and Windows filesystems.
- Assert a minimum discovered `.rs` file count of 22
  so an empty or misrouted path fails loudly.
- Parse `#[cfg(test)] mod <ident>;` declarations in `exec/mod.rs` (and any
  subdirectory `mod.rs`) so whole test files such as `exec/tests.rs`
  (declared at `mod.rs:20` under `#[cfg(test)]`) are classified as test-scoped.
  In-file `#[cfg(test)]` module boundaries are still tracked by brace depth,
  so inline test code never forces a production-code exemption in the same file.

Lexing (token-aware, not substring):

- Implement a dedicated Rust lexical stripper over each file's bytes before
  scanning: strip `//` line comments, nested `/* ... */` block comments, all
  Edition 2024 string forms (`"..."`, `r#"..."#`, `b"..."`, `br#"..."#`,
  `c"..."`, `cr#"..."#`) with escape handling, byte-char literals (`b'c'`),
  and char literals versus lifetime tokens. Lifetimes (`'a`, `'b`, `'static`,
  `'_`) must never trigger char-literal scanning, so generic signatures such as
  `BoundProgramArgs<'a, 'b, P>` never swallow code. Preserve 1-based line numbers
  for failure reports.
- Add a dedicated lexer unit test feeding real generic signatures with multiple
  lifetimes, raw C and byte strings containing `//` and `"`, and nested block
  comments hiding `step.scope_enter`, proving zero token loss or false triggers.
- Operate on tokenized Rust identifiers and punctuation sequences, ignoring
  whitespace and newlines between `.`, `::`, and identifiers. When
  disambiguating raw string literals (`r#"..."#`) from `r` prefixes during
  lexing, normalize Rust raw identifiers by stripping the leading `r#`
  (`r#parse_spelling` matches as `parse_spelling`,
  `r#execute_steps` matches as `execute_steps`), so `oxdock_parser::r#parse_spelling`
  cannot evade identifier matching. This catches
  multi-line `step` newline `.` `scope_enter`, whitespace-padded
  `parse_spelling (...)`, `canonicalize_spelling` and `resolve_tag_with_targets`
  variants, while comments mentioning `scope_enter`, `resolve_tag`, or
  `AliasTargets` pass cleanly.
- Ban `pub use`, `pub(crate) use`, and `pub(super) use` re-exports of any
  allowlisted symbol inside allowlisted files, and ban wildcard `use ...::*`
  imports strictly in non-test production spans (which today contain zero
  wildcard imports across all 21 production `exec/*.rs` files). Test-scoped
  spans stay free to import `proptest::prelude::*` (`tests.rs:4624`),
  `super::function_names::*` (`tests.rs:16053`), and table-explicit test helpers,
  so banned functions cannot be pulled into production scope unnamed or
  re-exported under a clean alias such as `parse_spelling as parse_sp`.

Audits (each assertion carries a comment naming the invariant it encodes):

- Audit 1 (zero legacy raw execution): across every `.rs` file in `exec/` in
  both production and test spans, with zero exemptions permitted, ban identifiers
  `execute_steps`, `execute_single_step`,
  `SingleStepArgs`, `define_pipeline`, `execute_command`, and the `include!`
  code-inclusion macro (an out-of-directory file would otherwise ride into
  `exec/` unscanned). `include_str!` and `include_bytes!` load data, never
  code: banned in production spans, permitted in test spans for fixture text
  (as `tests.rs` does to audit handler sources). The `StepCtx` handler
  context carries no `Step`, `StepKind`, or `steps` tokens in its struct
  span, so handlers cannot regain raw dispatch access through the context;
  raw slices stay confined to `steps.rs` plumbing (positions, needles, leaf
  alignment, and the documented capture and async payload passthrough).
- Audit 2 (fold-marker confinement): across every `.rs` file in `exec/` except
  `closure.rs`, in both production and test spans with zero other exemptions,
  ban tokens `scope_enter`,
  `scope_exit`, `__from_macro`, and any raw fold helper imported from
  `oxdock_parser`. Migrate all 83 `scope_enter` and `scope_exit` sites in
  `exec/tests.rs` to `Step::unmarked` constructors as part of this issue.
- Audit 3 (resolution and spelling confinement): invert the 6-file denylist into a
  directory-wide ban across all of `exec/`, enforced strictly on non-test
  production spans, on `parse_spelling`,
  `canonicalize_spelling`, `resolve_tag`, `resolve_tag_with_targets`,
  `resolve_tag_with_targets_visible`, `resolve_script_params_visible`, and
  `resolve_script_params_with_targets_visible`, paired with an explicit
  per-symbol `(rel_path, symbol, invariant_reason)` allowlist:
  `parse_spelling` only in `typing.rs`, `type_binder.rs`, `native.rs` (DESCRIBE
  introspection); `canonicalize_spelling` only in files with live call sites
  today (`typing.rs`, `native.rs`; add `type_binder.rs`, `state.rs`, or
  `closure.rs` only with a verified call site, otherwise fail);
  `resolve_tag` has zero exemptions (the `Checker` method is renamed to
  `resolve_static_tag`); `resolve_tag_with_targets` only in `typing.rs` and
  `type_binder.rs` (verified live: `native.rs` and `static_check.rs` carry
  zero production occurrences, so the liveness rule excludes them);
  `resolve_tag_with_targets_visible` only in
  `typing.rs`, `type_binder.rs`, `static_check.rs`, `native.rs`.
  Every allowlist entry must be asserted live: if an allowlisted
  `(file, symbol)` pair has zero actual occurrences in that file, fail the
  fitness test so stale exemptions cannot linger as future backdoors.
- Audit 4 (ExecState structural purity): parse the exact token span of
  `pub struct ExecState` in `state.rs` by skipping generic parameter lists
  (`<P: ProcessManager>`) and optional `where` clauses before matching the
  struct body `{ ... }`, and scan every `ExecState { ... }` literal in `exec/`
  in both production and test spans
  (covering `mod.rs:401`, `conformance.rs:346`, and test literals at
  `tests.rs:1303,24316`).
  Assert neither block contains `AliasTargets`,
  `HarvestEntry`, `HarvestBindings`, `TypeHarvestOrigin`, `validated_modules`, or
  any field identifier containing `harvest` or `alias_target`. Require every field
  name on `ExecState` to belong to an explicit documented field allowlist, so any
  new mutable state addition justifies itself in review. This avoids the
  self-exemption trap where exempting `state.rs` leaves `ExecState` unguarded.

Negative proofs (permanent unit tests, not ad hoc):

- Factor the scanner into pure functions such as
  `audit_exec_file(rel_path, source)` and `audit_exec_state_struct(state_source)`.
- Ship synthetic bypass inputs for all four audits: a novel unexempted file
  `exec/bypass_helper.rs` calling `parse_spelling` or `execute_steps`; multi-line
  `step` newline `.` `scope_enter` access in `handlers.rs`; `resolve_tag` or
  `parse_spelling` in `import.rs` and `mcp.rs`; a
  `harvest_frames: Vec<HarvestBindings>` field injected into
  `pub struct ExecState<P>`; a raw-identifier bypass
  `oxdock_parser::r#parse_spelling` that must fail Audit 3 identically to
  `oxdock_parser::parse_spelling`; plus a positive control proving comments mentioning
  `scope_enter`, `resolve_tag`, and `AliasTargets` pass cleanly.

### 5. Acceptance proof

- Every audit in Background is enforced either by a type boundary or by the
  fitness test. None remains convention-only.
- Prove the test fails when a bypass is introduced by adding a temporary
  violation, watching it fail, and reverting. Cover at least one audit from the
  type-boundary list and one from the scanner list.
- Full gates green: `cargo test --workspace --tests --no-fail-fast`, clippy with
  `-D warnings`, `cargo fmt --check`, rustdoc with `-D warnings`.

### 6. Work items (implementation record)

- [x] Parser seam: privatized markers behind `ScopeMarkers`, added `Step::unmarked`
  constructors and `clear_scope_markers`, moved fold kernel to parser (`fold_scope`,
  `flat_top_level_steps`, `ScopeFold`), split gated `__macro_counts` from
  unconditional `__from_macro`. `emit_step` reads via `__macro_counts` and emits
  `__from_macro`. Follow-up fix: `Step::unmarked` and `unmarked_at` had zero
  callers and zero tests, so both were deleted; all sites use
  `ScopeMarkers::NONE` or `clear_scope_markers` directly.
- [x] Migrated macro codegen (`oxdock-macros`), production literals (`steps.rs`,
  `static_check.rs`, `track.rs`), parser tests (`lib.rs`, `platform_display.rs`),
  integration suites (`commands.rs`, `incremental.rs`, `oxdock_macro_corpus.rs`,
  `oxdock-cli` script tests, net-plugin inventory, fuzz parity), and synthetic
  tests to the new constructors, including all `scope_enter`
  and `scope_exit` sites in `exec/tests.rs`. Non-zero marker tests now parse
  real DSL or build pre-folded trees; `clear_scope_markers` covers parity mutation.
- [x] Visibility lockdown: pruned `exec/mod.rs` re-exports, narrowed
  `FunctionRegistry`, `exported_metas`, `ExecState::type_env`,
  `ClosureGraph::type_aliases` (then removed as write-only), and `resolve_*`
  methods to `pub(crate)`, renamed `Checker::resolve_tag`, audited
  `BoundProgramArgs.steps`. Dead-code fallout from the narrowed reachability
  resolved without `#[allow]`: deleted uncalled `ExecState::resolve_tag_with_targets*`
  and `TypeSnapshot::type_names_for_unit`, moved test-only `ScopeSet::len` and
  `iter` to `#[cfg(test)]`, removed the write-only `ClosureGraph::type_aliases`
  field with its one test rewritten against the retained copy.
- [x] Fitness test at `crates/oxdock-core/tests/architectural_fitness.rs`:
  out-of-file `#[cfg(test)]` classification,
  partitioned audit scope (Audits 1 (with the `include!` versus data-macro
  split), 2, 4 both spans; Audit 3 and wildcard ban
  production spans only), Edition 2024 lexer with raw-identifier normalization,
  recursive walk with symlink rejection and deterministic order, live
  allowlists, pure-function unit tests with negative proofs.
- [x] Prove-it-fails-then-revert: temporary `resolve_tag` bypass in
  `handlers.rs` failed Audit 3 as specified, then reverted. Audit 4 shape
  violations break compilation first (struct and literal shape), with the
  scanner logic covered by permanent negative proofs. Full gates green on
  the final tree: `cargo test --workspace --tests --no-fail-fast`
  (70 suites ok, 0 failures), `cargo clippy --workspace --all-targets
  --all-features -- -D warnings`, `cargo fmt --check`, `cargo doc
  --workspace --no-deps --document-private-items` under `RUSTDOCFLAGS="-D
  warnings"`, plus `oxdock-core --all-features` tests green.
- [x] Scanner hardening round: rewrote the fitness-test string lexer around
  an explicit opener parser (`string_open` returning raw flag, hash count,
  and quote position) so `r#`, `br#`, `cr#` forms close only on the exact
  hash count and raw byte/C strings never honor backslash escapes; fixed
  char and byte-char lexing for `\xNN` escapes (escape-aware scan, no
  hardcoded width) and multibyte UTF-8 scalars via `plain_char_body_len`.
  Tightened Audit 2 to ban `__macro_counts` in both spans of every `exec/`
  file and to confine `__from_macro` to `closure.rs` test spans. Closed
  the `literal_spans` turbofish gap (`ExecState::<P> { ... }`). Implemented
  the Section 3 single-owner audit (`audit_single_owners`: `FuncParam`
  construction confined to `native.rs` production, `collect_proof_bodies_step`
  confined to `type_binder.rs`) and unified the `handlers.rs` frame-walk
  materialization onto the single `script_func_params` owner (widened to
  `pub(super)`), removing the fourth parallel synthesis. Added negative
  proofs for each new rule and raw-string/char edge-case lexer tests. Full
  gates re-verified: `oxdock-core` tests (831 + 19 + 683 + 12), `oxdock-parser`
  tests (272 + 303), clippy `--all-targets --all-features -D warnings`,
  `fmt --check`, rustdoc `--document-private-items -D warnings` all green.
- [x] Multi-segment path hardening: `audit_fold_markers` no longer matches a
  fixed 4-token `oxdock_parser :: helper` path (evadable via the public
  `oxdock_parser::ast` module). Outside `closure.rs`, `fold_scope` is banned
  outright by identifier and every `flat_top_level_steps` must read
  `closure :: flat_top_level_steps` positionally, so `use` imports, aliased
  modules, and `oxdock_parser::[ast::]flat_top_level_steps` all fail alike
  while `super::closure::flat_top_level_steps` (`import.rs`) keeps passing.
  Added `audit_rejects_multisegment_parser_path_bypass` (including the
  leading-`::` and direct-path variants) plus the sanctioned-wrapper positive
  control. Clamped the cooked-string `\\` advance to `bytes.len()` so a
  trailing backslash at EOF ends the literal instead of panicking the slice,
  with a regression test.

### 8. Adopted direction: Cargo DAG isolation plus sealed constructors

Finding: intra crate sealing is insufficient. Inside one crate every
module can name `oxdock_parser` via the crate wide extern, so sealing
by module privacy still needs a lint to forbid `use oxdock_parser` in
runtime files. Verified survivors: `BoundProgramArgs.steps` plus
`DriveBoundSlice.steps` in steps.rs, `BoundDispatch.raw: &StepKind`,
`raw_body` threading for If Switch For While Timeout Fail WithIo
BindCapture BindAsync AsyncBlock RemoteBlock FuncDef, `BoundStepKind`
carrying `oxdock_parser::Expr` including `Expr::Block(Vec<Step>)`,
`decl_type: String` plus `var_type: String` plus `Vec<SpelledParam>`
into runtime, and `Value` plus `TypeTag` plus `GuardExpr` defined in
oxdock-parser so any runtime Value use keeps Step in scope. As long as
these values flow, a fresh name bypass compiles.

Lock rule: rustc plus Cargo reject the bypass regardless of names.
Omit `oxdock_parser` from the executor crate Cargo.toml and keep
`BoundProgram` constructors private to the binder crate. Cargo passes
extern flags only for direct deps, so oxdock-exec cannot name Step,
parse_spelling, or fold helpers (E0433). No scanner needed after this.

Layers (cycle free):

1. oxdock-types: leaf types with zero parser and zero runtime deps.
See Cut 1 for the closed list.
2. oxdock-parser: Step, StepKind, ScopeMarkers with private fields,
fold_scope, parse_script, parse_spelling. Depends on oxdock-types.
Re-exports `pub use oxdock_types::*` so existing `oxdock!` expansions
and downstream `oxdock_parser::*` imports keep compiling.
3. oxdock-binder: closure, static_check, type_binder, typing core,
plus compile halves of native (metadata), import (file loading), and
diagnostics (check and import diags). Consumes Step slices, mints
sealed BoundProgram and BoundUnit. Constructors are pub(crate) to
binder. Read only views are public. Owns CompileEnv and BindInputs
instead of ExecState. Has no dep on oxdock-process or oxdock-pty.
4. oxdock-exec: ExecState, HostModule single sourced, steps, handlers,
args, io, fs_ops, remote, exit, capture, runtime halves of native
(dispatch), import (init), diagnostics (eval diags). Depends only on
oxdock-types plus oxdock-binder plus fs and process. No oxdock-parser
dep. Exposes states_of_type generic accessor, never PreRunCheck type.
Exposes pub bound execution entrypoints
(execute_bound_program, call_func_value, ExecState accessors) for core,
omitted from core pub use surface. Pub is required across crates.
Signatures demand binder sealed handles, so no bypass surface opens.
5. oxdock-core: thin facade plus orchestration. Owns PreRunCheck type
plus pub run_pre_run_checks helper plus McpSession and McpCallOutput
plus Engine and EngineOutput plus conformance. Keeps McpSession init
and Engine run_steps signatures verbatim with ParsedScript and Example
types where the parser is linked, passing only sealed BoundClosure and
Exports into exec entrypoints.

Cycle breaks (binder never names exec state):

1. Replace `&ExecState` and `&mut ExecState` in compile_closure,
static_check Checker, module_lets_for_unit,
merge_harvests_from_conservative, and typing impl blocks with
CompileEnv and BindInputs owned by binder: mutable TypeSnapshot,
seeded FuncSigCatalog of FuncMeta, ModuleTable, reserved names set,
entry_file GuardedPath, seed envs, and WorkspaceFs for import
discovery. Core constructs CompileEnv from exec metadata at the
facade boundary, so binder never calls into exec.
2. Split native.rs on the compile and runtime line. Binder gets pure
types and rules: FuncKind, FuncMeta, FuncParam, ParamOption,
RecordSchema, AliasTarget, AliasTargets, ModuleGraphView,
chase_const_forward, classify_alias_call, missing_import_hint,
check_options. Exec keeps HostModule, NativeFn, OxDockFn, HostRegistration,
FunctionRegistry dispatch, stdlib impls, builtin_function_metas,
builtin_function_names, and std_module_table single sourced from
oxdock_func annotations, so metadata never duplicates. Core seeds
CompileEnv FuncSigCatalog, ModuleTable, and reserved names from those
exec getters (reserved set feeds load_module_file). Parser linked
PreRunCheck stays in oxdock-core only: exec exposes generic
states_of_type::<T> on HostModule by downcasting ModuleState, with zero
knowledge of Step. Core defines pub run_pre_run_checks helper that
iterates states_of_type::<PreRunCheck> at the two runner call sites
(run_steps_with_manager_with_modules_and_entry and McpSession init)
plus the five service_enforcement test call sites (lines 254, 304,
315, 325, 336) migrated to oxdock_core run_pre_run_checks.
Plugins keep calling with_state with Arc PreRunCheck unchanged.
3. Split import.rs and diagnostics.rs the same way. Binder keeps
compile time file loading, harvest gating, check and import diags.
Exec keeps ensure_module_init, scope site projection, eval and std
diags.
4. Keep McpSession, Engine, and conformance together in oxdock-core
where the parser is linked. McpSession init with parsed ParsedScript
plus check_pre_run, Engine run_steps with Step slices, and conformance
with Example types keep verbatim signatures. Exec exposes bound
execution entrypoints consumed by core. No inherent impl in core for
an exec defined struct, so no orphan violation.

Six cuts to sever oxdock-exec from oxdock-parser:

1. Extract oxdock-types from oxdock-parser. Closed list, all moved
verbatim without parse_spelling: Value, TypeDescriptor, HandleValue,
TypeTag, Field, check_value, check_value_at,
const_mutation_error, render_structural, render_dsl_literal,
render_quoted, GuardExpr, Guard, Ns, EnvLookup, guard_option_allows,
guard_expr_allows, guard_valid, WorkspaceTarget, IoBinding, IoStream,
PipeTarget, ArithOp, CompareOp, LogicalOp, MathOp, ModuleTable,
ModuleFuncs, DefSite, Exports, ExportKind, Example, duration and byte
count parsers and formatters, strip_digit_separators, qualify,
split_qualified, base_name, MODULE_SEPARATOR, SCRIPT_MODULE_NAME,
STD_MODULE_NAME, KEYWORD constants, TraverseError with Value
traverse_key_path, and macro_rules union_tag with TypeTag paths rooted
in oxdock-types. Example covers FuncMeta examples and oxdock_func
example expansions. MathOp covers CompiledMath evaluation in args.
ModuleTable and ModuleFuncs cover ExecState module_table,
std_module_table, and Engine module_table. TraverseError covers args
traverse matching. union_tag covers args and native tag dispatch.
Update `oxdock-func-macro` to emit `#crate_path::HandleValue` and
update `value.rs` oxdock_type attributes to
`crate_path = "::oxdock_types"`. Keep
`pub use oxdock_types::*` in oxdock-parser. Commit to `extern crate
self as oxdock_core` in oxdock-exec lib root and re-export the
complete macro root set at exec root: DiagnosticResult, Example,
Field, FuncKind, FuncMeta, FuncParam, HandleValue, HostRegistration,
NativeFn, OxDockFn, OxDockType, ParamOption, ProcessManager, PureFn,
StepCtx, TypeTag, Value, check_value_at,
const_mutation_error, plus check_options and ParamOption re-exported
from binder. Expose `pub mod exec { pub mod diagnostics }`
in exec re-exporting func_arg_arity_exact, func_arg_arity_range,
func_arg_expects_custom, func_arg_must_be_bool,
func_arg_must_be_bool_or_string, func_arg_must_be_finite,
func_arg_must_be_handle, func_arg_must_be_one_of, func_arg_must_be_pipe,
func_arg_must_be_semaphore, func_arg_must_be_string from the exec half
of diagnostics. check_options stays in binder with ParamOption taking
slice of ParamOption, so no split across crates. All 65
stdlib oxdock_func items then compile in exec unmodified.
2. Lower Expr to BoundExpr. Replace parser Expr inside BoundStepKind
and BoundArg with BoundExpr. Turn Expr Block Vec Step into BoundExpr
Block Vec BoundStep so bound expressions carry zero raw steps.
3. Stamp spans and needles onto BoundStep. Precompute
visible_step_number and error labels at bind time. Run
pre_register_assertions and sync_iteration_assert_needles over bound
slices. Delete steps from BoundProgramArgs and DriveBoundSlice and
raw from BoundDispatch. Keep step_error over spans, not raw slices.
4. Move IO plus Async keepers plus Remote off raw bodies, with
transfer decls preserved. Rewrite resolve_io_streams, tty_request,
is_single_run over BoundStepKind. Rewrite pin_async_keepers and
body_returns_value over bound slices keyed by bound node id. For
RemoteBlock, lower at bind time both the prerendered guest
wrapped_body_text String and Vec BoundTransferDecl with from_host,
unconditional, from BoundArg, to BoundArg, from_workspace, site.
Runtime remote evaluates headers with oxdock_types render helpers
and decl from and to with resolve_bound_arg_at. No Step or Arg types
in exec remote.
5. Move import parsing and Describe into binder. Keep
load_module_file with parse_script_with_modules_and_exports in binder
and store Arc of BoundStep on ModuleRecord. Route STD Describe
dynamic lookup through BoundClosure describe_type_in_unit instead of
native parse_spelling call.
6. Prebind declaration tags. Replace decl_type String, var_type String,
Vec SpelledParam on BoundStepKind with binder minted handles such as
BoundBindId and BoundFuncId or sealed ResolvedTag looked up from
BoundClosure.

Crate and doc deliverables (per AGENTS.md):

1. Register oxdock-types, oxdock-binder, oxdock-exec in root
Cargo.toml workspace members plus workspace dependencies.
2. Create `<crate>/.oxdock/template/` trees for all three crates:
target.json, values.json, master README template, fragments overview
with at least one runnable oxdock fence proving the primary use.
Each target.json maps the shared group to
`.oxdock/template/shared/header.md.tmpl` and
`.oxdock/template/shared/footer.md.tmpl` and the master template uses
`$files.shared.header` and `$files.shared.footer`. No per crate
header or footer files.
3. Run `cargo run -p oxdock-render` and commit regenerated READMEs.
Wire each README and module into the standard std environment fence
list in docs_conformance, verifying fences parse and execute cleanly.
Do not wire into the HostModule plugin table (SSH, NET, MARKDOWN).

Done state: oxdock-exec Cargo.toml lists no oxdock-parser. Delete
architectural_fitness.rs in the same change, or keep a five line
Cargo.toml assertion that exec never readds the parser dep. Prove with
attempted raw loop and parse_spelling call in handlers, both rejected
with E0433, plus sealed constructor fabrication rejected by privacy,
plus full gates green: workspace tests, clippy all targets all
features, miri cfg clippy, fmt check, rustdoc warnings deny.

### 8.1 Cut 1 execution record (in progress)

Moved to `oxdock-types` so far, all verbatim plus path updates:

- `constants.rs` (whole file, doc link fixed), `value.rs` (whole file
  plus tests, `crate_path` retargeted to `::oxdock_types`),
  `literal.rs` (whole file plus tests), tag leaf (`TypeTag`, `Field`,
  consts, `union_tag!`, `render_structural`, `render_default_value`,
  `check_value`, `check_value_at`), command leaf (`Example`,
  `parse_duration`, `format_duration`, `parse_byte_count`,
  `format_byte_count`, `strip_digit_separators`, private
  `join_single_space`), `diagnostics.rs` (12 numeric, render, and
  shape-check constructors plus keys), `modules.rs` (`ModuleTable`,
  `ModuleFuncs`, `ExportKind`, `Exports`), `guards.rs` (`Guard`, `Ns`,
  `ARCH_VALUES`, `GuardExpr`, `WorkspaceTarget`, `EnvLookup`, all guard
  evaluation and validation plus displays), `ops.rs` (`IoStream`,
  `IoBinding`, `PipeTarget`, `CompareOp`, `ArithOp`, `MathOp`,
  `LogicalOp`, displays, `format_compiled_math` now pub), `sites.rs`
  (`DefSite` plus `new` and `unknown`).
- `oxdock-parser` keeps spelling machinery (`Spelled`,
  `parse_spelling`, `canonicalize_spelling`), `Step`, commands, and
  all parse diagnostics; moved items are `pub use` shims so every
  existing path keeps compiling.
- `DefSite::from_step` became the free function
  `type_binder::def_site_from_step` (inherent impl would violate the
  orphan rule from the binder side); all call sites migrated.
- `oxdock-types` registered in workspace members plus
  `workspace.dependencies`; `oxdock-parser` and `oxdock-core` depend
  on it. Template tree, rendered README, and `CRATE_FENCE_DOCUMENTS`
  wiring in `docs_conformance.rs` done; the fence executes green.
- Landed in Cut 1 (no longer deferred): the one
  `::oxdock_parser::value::HandleValue` path emitted by
  `oxdock-func-macro` (line 883) now emits
  `::oxdock_core::HandleValue`, backed by `pub use
  oxdock_types::HandleValue;` in `crates/oxdock-core/src/lib.rs`.
  This severs `oxdock-func-macro` from `::oxdock_parser` now; the
  exec cut no longer needs to move it.
- `const_mutation_error` stays in exec with the eval diagnostics and
  is re-exported at the exec root per the shim surface; it is not
  moving to types despite its Cut 1 list mention.
- Verified: `cargo check --workspace`, `cargo test -p oxdock-types`
  (21 ok, including `guard_analysis_tests` and
  `guard_algebra_tests` moved from `oxdock-parser/src/ast.rs`),
  `cargo test -p oxdock-parser` (lib 251 ok), parser
  integration (303 ok), `cargo test
  -p oxdock-logic-tests --test docs_conformance crate_readme` ok,
  full `cargo test --workspace --tests --no-fail-fast` green (every
  suite 0 failed), `cargo fmt --check` clean, `cargo clippy
  -p oxdock-types -p oxdock-parser --all-targets --all-features
  -D warnings` clean, `cargo doc -p oxdock-types -p oxdock-parser`
  under `-D warnings` clean.

### 8.2 Cut 2 execution record (done)

Lowered `Expr` to `BoundExpr`, so bound expressions carry zero raw
steps:

- Renamed the placeholder `BoundExpr` (template `{{ ... }}` keys)
  to `BoundTemplateExpr` across `type_binder.rs`, `args.rs`,
  `native.rs`, and `tests.rs`, freeing the `BoundExpr` name for the
  full value mirror.
- Added `BoundExpr` in `type_binder.rs` mirroring every
  `oxdock_parser::Expr` variant verbatim, except `Block` which
  carries `Vec<BoundStep>` lowered through `lower_bound_steps`.
  Added the total owner `lower_bound_expr` (one `Expr` in, one
  `BoundExpr` out).
- `BoundArg::Expr`, `BoundArgPart::Expr`, `BoundStepKind::Set`,
  `Bind`, `Return`, `While`, `If`, `For`, `Switch`, `Call`,
  `BoundElseIf`, and `BoundSwitchCase` now hold `BoundExpr`.
  `lower_bound_arg` and `lower_bound_kind` route every position
  through `lower_bound_expr`.
- `evaluate_expr`, `push_exec_expr`, `call_func_value`,
  `handle_return`, `while_with`, and the `IF`/`SWITCH`/`FOR`
  selection owners now take `&BoundExpr` or `&[BoundExpr]`.
  `BoundExpr::Block` dispatches through `block_value` with the
  inline bound body.
- `block_value` keeps serving the retained bound body (all four
  tamper and miss pins pass untouched): the site comes from the
  inline bound body's first step, the bound body from the existing
  retention, and the raw mirror from a new `raw` field on
  `SitedBoundBlock` populated by the existing collector. The raw
  mirror serves only the raw-dependent driver bits (spans, needles,
  keeper expiry, compound-arm raw bodies) until Cut 3 stamps spans
  onto `BoundStep`. `IfBound` and `SwitchBound` raw mirrors stay on
  parser `Expr` by construction.
- `mcp.rs` builds `Vec<BoundExpr::Literal>` for tool calls.
  `resolve_arg_at` (raw remote decl path, Cut 4 scope) lowers
  inline through `lower_bound_expr`, behavior identical.
- Verified: `cargo check --workspace` clean, `cargo test
  -p oxdock-core --lib` (831 ok), full `cargo test --workspace
  --tests --no-fail-fast` green (one flaky net-plugin sandbox
  test failed in the full run but passes in isolation and on
  re-run of its suite), `cargo fmt --check` clean, `cargo clippy
  -p oxdock-core --all-targets --all-features` under `-D warnings`
  clean, `cargo doc -p oxdock-core` under `-D warnings` clean.
- Review follow-up (applied): `BoundExpr` field types now spell
  `oxdock_types::{Value, CompareOp, ArithOp, MathOp, LogicalOp}`
  directly instead of the `oxdock_parser` re-export shim, so no
  shim path leaks into the binder-to-exec contract.
- Cut 3 must eliminate the transitional debt: delete
  `SitedBoundBlock.raw` plus `RetainedClosure::value_block_raw`
  once `steps: &[Step]` leaves the driver, and collapse the dual
  block lowering (inline `BoundExpr::Block` body plus retained
  `SitedBoundBlock.body`) into a single owner.

### 8.3 Cut 3 execution record (done)

Stamped spans and needles onto `BoundStep` and drove the
executor bound-only, deleting every raw slice from the driver:

- Added bound owners in `type_binder.rs`: `bound_bare_module_marker`,
  `bound_visible_step_number` (flat leaf order, bare markers
  filtered), `bound_flat_steps` plus `BoundFlatIter`,
  `bound_body_returns_value`, and `BoundTransferDecl` with
  `collect_bound_transfer_decls` (raw walk at bind time, `BoundArg`
  lowered once). `BoundStepKind::RemoteBlock` now carries
  `wrapped_text` plus `transfers`; `SitedBoundBlock`,
  `collect_bound_blocks`, and `BoundProgramData.blocks` are deleted.
  Inline `BoundExpr::Block` bodies execute directly: `block_value`
  dispatches its own payload with no retention lookup, no raw
  mirror, and no length tripwire.
- Added `resolve_bound_arg_state` plus `resolve_bound_arg_at`
  (site-override for transfers) and
  `eval_bound_arg_expr_needs_step_ctx` in `args.rs`/`diagnostics.rs`;
  deleted the raw `ResolveStaticTemplate`, `resolve_static_template`,
  `resolve_arg_state`, and `resolve_arg_at` owners plus their three
  retention tests. Deleted `bound_template` in `typing.rs` (retention
  now write-only for templates; the embedded `BoundTemplate` is the
  single source).
- Re-keyed `KeeperExpiry` to bound slices, rewrote
  `pre_register_assertions` plus `sync_iteration_assert_needles` over
  flat bound leaves via `resolve_bound_arg_state`, and rewrote
  `step_error` over `DefSite` plus `bound_visible_step_number`.
  Deleted `StepView.steps`, `DriveBoundSlice.steps`,
  `BoundProgramArgs.steps`, `BoundInnerArgs.steps`, and
  `BoundDispatch.raw`; `drive_bound_slice` walks the folded tree with
  a bound cursor (no tripwire, no overflow guard: the cursor is
  derived from the bound tree itself).
- Rewrote `resolve_io_streams`, `tty_request`, `is_single_run`,
  `collect_body_bindings`, and `pin_async_keepers` over
  `BoundStepKind` plus flat bound leaves; `async_block_with` plus
  `assign_async_with` pin and discharge over the owned bound body.
  Rewrote `remote.rs` to ship `wrapped_text` plus bound transfers
  resolved via `resolve_bound_arg_at` (deleted the raw
  `TransferDecl` collector). Converted the function registry
  (`FuncDefData`, `define_script`, `define_file_func`, `DefineFunc`,
  `build_script_entry`, call path, `import.rs` harvests,
  `RawFuncDef`, `collect_top_funcs`) to bound-only; deleted the raw
  `body_returns_value` walk.
- Deleted `RetainedClosure::bound_blocks` plus `bound_block` and
  `value_block_raw` readers and their closure retention; extended
  `bound_func_body` search through inline `BoundExpr::Block` bodies
  so nested value-block `FUNC`s resolve without a separate table.
  Rewrote the four `bound_block_*` tests into one inline-body pin;
  deleted the six length-divergence pins (no mirror left to
  diverge), the three `resolve_static_template` pins, and the raw
  body-sharing asserts.
- Verified: `cargo test -p oxdock-core --lib` (819 ok),
  `architectural_fitness` (21 ok), full `cargo test --workspace
  --tests --no-fail-fast` green, `cargo fmt --check` clean,
  `cargo clippy --workspace --all-targets --all-features` under
  `-D warnings` clean, `cargo doc -p oxdock-core` under
  `-D warnings` clean.

### 8.4 Cut 3 review remediation (done, verdict FAIL -> PASS)

Addressed every finding in the Cut 3 review (`ee2c3172` audit),
proving each fail-closed with a temporary violation where noted:

- SEV-1 slice aliasing (`steps.rs`): `DriveBoundSlice` now threads
  `root: &'b [BoundStep]` alongside the per-frame `bound` slice,
  initialized to `bound` in `execute_bound_inner` and forwarded
  unchanged across every `Block` recursion. `StepView.bound` and
  the `step_error` wrap both take `root`, so keeper discharge,
  needle sync, and visible numbers key by root position exactly
  like the retired raw slice did. While verifying, found and
  fixed a latent cursor bug of the same family: the recursive
  walker compared the global cursor against the local slice
  length, which misfires on any nested block; the check is
  deleted (the cursor is derived from the bound tree itself, so no
  tripwire can disagree with it).
- SEV-1 `Block` returns (`type_binder.rs`): `bound_step_returns_value`
  recurses into `BoundStepKind::Block { body }` and the trailing
  `_ => false` became an exhaustive 49-variant deny list, so the
  next body-carrying variant fails compile until classified.
- SEV-2 `find_in_kind` reachability (`state.rs`): every compound
  arm now chains `find_in_kind_exprs` as an `.or_else` fallback
  after its child-body search (never only in `_ =>`), and both
  wildcards are gone. `find_in_expr` enumerates all 17 `BoundExpr`
  variants; `find_in_kind_exprs` enumerates all 58 `BoundStepKind`
  variants including `Prompt`, `Remove`, `Install`, `Symlink`,
  `Archive`, `Unarchive`, `CopyGit`, `RunExec`,
  `Timeout.duration`, and `Fail.{code, message}`.
- Directive 4 cleanup: `resolve_bound_arg_state` lost its unused
  `site` parameter (two `steps.rs` call sites updated);
  `McpSession::run_entry_top_level` lost its unused `parsed`
  parameter (one `mcp.rs` plus two `tests.rs` call sites updated);
  the uncalled raw `eval_arg_expr_needs_step_ctx` and its two
  diagnostics assertions are deleted; `BoundTransferDecl.from_workspace`
  now spells `oxdock_types::WorkspaceTarget`.
- New regression pins in `exec/tests.rs` (each fails pre-fix,
  passes post-fix): keeper discharge for a leaf inside a brace
  block against a root-keyed map; `ENV` mutation inside a brace
  block updating an outer `ASSERT_CONTAINS stdout` window;
  error text inside a brace block preceded by `IMPORT [STD]`
  reporting the exact root visible step number; `Block`-nested
  `RETURN` counting in `bound_body_returns_value` plus the
  loud-fallthrough `AWAIT` consequence.
- Verified: `cargo test -p oxdock-core --lib` (823 ok: 819 plus
  the 4 new pins), `architectural_fitness` (21 ok), full
  `cargo test --workspace --tests --no-fail-fast` green (70
  suites), `cargo fmt --check` clean, `cargo clippy --workspace
  --all-targets --all-features` under `-D warnings` clean,
  `cargo doc --workspace --no-deps` under `-D warnings` clean.

### 8.5 Audit hygiene remediation (done, verdict PASS)

Addressed the three non-blocking SEV-3 items from the
`0740710a` / `67f640dc` / `2cee62b5` / `f4bc576f` audit, which
confirmed zero SEV-1 and SEV-2 defects:

- Deleted the orphaned `/// One pre-lowered expression-inline
  block body: the bound mirror of` doc line above `BoundArg`
  left behind when `SitedBoundBlock` was removed.
- Folded the redundant one-line aliases `bound_len_flat` and
  `bound_flat_iter` onto `bound_leaf_count` and
  `bound_flat_steps`: `bound_visible_step_number` now calls the
  canonical owners directly, and the two wrappers are deleted.
- Restored diagnostics unit coverage for
  `KEY_DSL_EVAL_ARG_EXPR_NEEDS_STEP_CTX`: re-added the key and
  message assertions for `eval_bound_arg_expr_needs_step_ctx`
  over `BoundExpr::Env`, so the shared bound key stays covered
  after the raw owner deletion.
- Verified: `cargo fmt --check` clean, `cargo clippy --workspace
  --all-targets --all-features` under `-D warnings` clean,
  `cargo test --workspace --tests --no-fail-fast` green (71
  suites), `cargo doc --workspace --no-deps` under `-D warnings`
  clean.

### 8.6 Cut 6a execution record (done, uncommitted)

Prebound the `Bind` family declaration tags and gated runtime
trust on consulted import execution:

- Replaced `decl_type: String` with `tag: TypeTag` plus
  `deps: Vec<ImportSiteId>` on `BoundStepKind::Bind`,
  `BindAwait`, `BindCapture`, and `BindAsync`. Runtime trusts
  tags only via `check_prebound_tag_gate` (deps subset of
  executed), else `dsl.eval.bind_unexecuted_import` fail closed.
- Threaded `binds` plus `dead` through all lowering
  (`lower_bound_steps`, `lower_bound_kind`, `lower_bound_expr`,
  `lower_bound_arg`, `lower_bound_assert_target`,
  `collect_bound_transfer_decls`). Added `bind_tag_for_site`
  with fail closed panic for live misses. Dead leaves lower to
  `TypeTag::Any` with empty deps and never dispatch (driver
  checks guards first).
- Added `ImportFrame.sites` recording for non unit top imports
  in walk order. Added per word consulted provider snapshots
  (`spelling_words`, `directive_provides_word`,
  `word_provider_sites`, `bind_dep_sites`) with frame shadowing
  unit top per word. Platform dead imports are excluded via
  `guard_platform_dead` in `oxdock-types`; lone dead type
  imports still fail closed.
- Fixed `step_decl_binding` to peel single command `WithIo`
  wrappers so scope slots and bind rows stay aligned for
  wrapped binds.
- Rewrote capture, async, and await fallback tests as site
  independence pins (mismatched step site still binds through
  the prebound tag). Repointed the 4 skipped import tests to
  the gate key. Added `guard_platform_dead` host aware unit
  coverage in `oxdock-types` plus key and message coverage for
  `eval_bind_unexecuted_import`.
- Verified: `cargo test -p oxdock-core --lib` (823 ok),
  `oxdock-core --test integration` (683 ok),
  `architectural_fitness` (21 ok), `cargo test -p oxdock-types`
  (22 ok), `cargo fmt --check` clean, `cargo clippy --workspace
  --all-targets --all-features -D warnings` clean, `cargo doc
  --workspace --no-deps -D warnings` clean.

### 8.7 Cut 6a audit remediation (done, uncommitted)

Addressed the Cut 6a review (collision, transitive alias,
disjunction, dead transfer, WithIo descent):

- Fixed `(DefSite, name)` collision with a per unit cursor in
  lowering (`HashMap<(DefSite, String), usize>` threaded through
  `lower_bound_expr`, `lower_bound_arg`,
  `lower_bound_assert_target`, `lower_bound_kind`,
  `lower_bound_from_lowered`, plus `lower_bound_steps_with_cursor`
  sharing across depths). `bind_tag_for_site` consumes the next
  unconsumed `is_bind` row in walk order (inner bodies before the
  outer header, matching the walk), so repeated `(0, 0)` binds
  resolve distinctly. Added `is_bind` to `BoundBind` to keep `For`
  headers and untyped reads out of the Bind lookup. Stamped
  enclosing statement coordinates onto inner steps in
  `parse_timeout_single`, `parse_isolated_single`,
  `parse_async_single`, `parse_let_async_rhs`, and
  `parse_with_io_element`.
- Replaced flat `Vec<ImportSiteId>` deps with CNF
  `Vec<PreboundTagDep>` (`ImportAny(Vec<ImportSiteId>)` plus
  `LocalAlias(String)`). `bind_dep_sites` parses the spelling and
  collects clauses recursively: bare names expand local aliases
  transitively with cycle protection, qualified `ALIAS::BASE`
  gates the alias namespace only, generics and unions recurse.
  Bare providers are shape filtered against the resolved word
  tag (unknown shapes kept); alias providers form OR groups
  across frames else unit top, with platform dead exclusion and
  dead fallback for fail closed. `check_prebound_tag_gate`
  requires every clause (any site per `ImportAny`, liveness per
  `LocalAlias` via `live_local_aliases`).
- Fixed `collect_bound_transfer_decls` to return early on
  `dead || !step_live(step)`, so statically dead `[bool:false]`
  steps inside `REMOTE` never lower and never hit the fail closed
  lookup.
- Verified `WithIo` peeling: `step_decl_binding` plus
  `child_bodies` delegation already peel `WithIo` in both scope
  and bind walks, and `collect_kind_refs` peels explicitly, so
  wrapped binds declare outer plus inner rows. Added hand-built
  coverage proving it.
- Added regression tests: distinct isolated blocks, synthetic
  `(0, 0)` sibling blocks, transitive `LOCAL = EXT` skipped
  import fail closed, disjoint `[not(env:PROD)]` plus
  `[env:PROD]` same shape success under both branches, nested
  shape filtered shadow skip, dead remote transfer lowering
  without panic, hand-built `WithIo` wrapped async bind with
  inner let. Parser rejects guarded `TYPE`, so the guarded alias
  case is covered by parse rejection rather than the gate.
- Verified: `cargo test -p oxdock-core --lib` (830 ok),
  `oxdock-core --test integration` (683 ok),
  `architectural_fitness` (21 ok), `cargo test -p oxdock-types`
  (22 ok), `cargo test --workspace --tests --no-fail-fast`
  green, `cargo fmt --check` clean, `cargo clippy --workspace
  --all-targets --all-features -D warnings` clean, `cargo doc
  --workspace --no-deps -D warnings` clean.

### 8.8 Cut 6a second audit remediation (done, uncommitted)

Closed the conjunction collapse, per-site shape, shadowing,
cursor, and fail-open gaps:

- Preserved CNF conjunction in `push_import_any`: removed the
  trailing merge, deduping only identical clauses, so
  `MAP<a: A, b: B>` and `A | B` keep separate `ImportAny`
  requirements. Added a conjunctive multi-import gate test.
- Recorded per-site directive outputs in
  `BindState::site_frames` (unit-top precomputed, walked imports
  recorded). `shape_for_site` and alias resolution read the
  site's own entry, never the overwritten scope map. `bare` and
  alias providers use innermost frame shadowing (rev walk, stop
  at first provider), with per-site shape filtering for both
  bare and `ALIAS::BASE` (base membership checked, qualified
  shape resolved per site). `collect_spelling_deps` checks frame
  harvests before unit-top locals, so block imports shadow
  same-named `TYPE` aliases. Added same-scope, alias, and
  shadowed-local fail-closed pins plus `IF` branch cursor pin.
- Rewrote transfers from the lowered bound body
  (`collect_bound_transfer_decls_from_bound` cloning `from`/`to`,
  skipping unsatisfiable guards and literal-false `IF`
  branches), eliminating the raw re-lowering pass and cursor
  reset. `RemoteBlock` lowers once and collects from the bound
  body.
- Closed the fail-open `LocalAlias` branch by reusing the
  existing `is_live_local_alias` (which fails closed on missing
  retention). Fixed the shadow test to use an unguarded LET
  asserting the gate key; block-guarded `TYPE` and duplicate
  alias cases are pinned at parse rejection (fail-closed before
  binding).
- Verified: `cargo test -p oxdock-core --lib` (836 ok),
  `oxdock-core --test integration` (683 ok),
  `architectural_fitness` (21 ok), `cargo test -p oxdock-types`
  (22 ok), `cargo test --workspace --tests --no-fail-fast`
  green, `cargo fmt --check` clean, `cargo clippy --workspace
  --all-targets --all-features -D warnings` clean, `cargo doc
  --workspace --no-deps -D warnings` clean.

### 8.9 Cut 6a third audit remediation (done, uncommitted)

Closed the cursor-order, transfer-guard, shape-isolation, and
namespace-shadow gaps plus the missing regression pins:

- Ordered `(0, 0)` cursor consumption to match the walk:
  `If` lowers its head cond plus every `ELSE IF` cond before any
  arm body, and `Switch` lowers its discriminant plus every case
  value list before any arm body. `child_bodies` lists
  expression-inline block bodies (top-level only, in immediate
  expression order) before arm bodies, so the scope walk and the
  bind walk visit cond and case-value blocks before arms exactly
  like the lowering consumes them. `Bind` value-block and `ASYNC`
  bodies were already inner-first on both sides and stay so.
- Forwarded `guarded` through `BoundStepKind::Block` in the
  transfer collector: an unguarded brace block wrapping
  `--from-host` `COPY` records `unconditional == true`
  (fail-fast), a guarded one records `false` (best-effort skip).
  Every other nesting shape still forces conditional.
- Isolated `shape_for_site` from the importing unit's locals by
  resolving through the site's own targets under an empty unit
  key, and dropped the dead builtin fallback. A same-named
  unit-top `TYPE` alias can never shadow the site's own harvest
  shape.
- Shadowed alias providers by namespace alone: the winning frame
  is the innermost frame providing the alias regardless of base,
  with base and shape filtering applied only within the winning
  level. Unit-top mirrors the same namespace rule.
- Added five regression pins in `exec::tests`: disjoint
  conflicting same-scope harvests fail closed (static ambiguous
  preempts the gate, never leaking a shape); skipped host
  harvest `TYPE DEMO_TYPE FROM "DEMO"` fails at the gate key;
  platform-dead inner harvest shadowing a unit-top local fails at
  the gate key with an `INT` value (static passes, gate fails);
  `(0, 0)` same-name binds for value blocks, `ASYNC` bodies, and
  `IF` cond blocks plus arm bodies bind distinctly with exact
  values; guarded versus unguarded brace-block transfers record
  the correct `unconditional` flag.
- Verified: `cargo test -p oxdock-core --lib` 841 ok (836 prior
  plus 5 new), `cargo test --workspace --tests` 71 suites ok 0
  failed, `cargo clippy --workspace --all-targets -D warnings`
  clean, `cargo fmt --check` clean. Rustdoc `-D warnings` clean,
  `docs_conformance` 10 passed (9 prior plus the new
  `example_fence_meta_contains_no_backticks` pin).

### 8.10 Fence-info backtick corruption fix (done, uncommitted)

Corrected the §8.9 rustdoc diagnosis: the
`invalid_rust_codeblocks` failure was not pre-existing. It was
introduced with the `undeclared env guard fails` example whose
`fence_meta` embedded backticks around the env name, which is
illegal in a CommonMark backtick-fence info string. The broken
opener parsed as paragraph text, its closer opened an unlabeled
Rust block swallowing `**Expected error:**` through the
`INHERIT_ENV` example, failing rustdoc and blinding
`extract_fenced_blocks` for both examples.

- `commands.rs`: `undeclared env guard fails` `fence_meta` is now
  `expect_error:"env:OXDOCK_DOC_NO_SUCH_GUARD"`, matching the
  backtick-free convention of the `ECHO` and `ISOLATED`
  env-diagnostic examples. Regenerated
  `generated/command-body.md.tmpl`, `README.md`,
  `command_reference.md`, and `crate_docs.md`; zero backticks
  remain in any `oxdock` fence info string.
- `docs_conformance.rs`: new `example_fence_meta_contains_no_backticks`
  test asserts over `all_metadata()`, `all_structural_metadata()`
  (via `all_metadata`), and `builtin_function_metas()` that no
  `Example.fence_meta` contains a backtick, so no future example
  can rebreak the fence.
- Minor hygiene: dropped the dead `base: &str` parameter from
  `frame_has_alias_provider` and `unit_top_has_alias_provider`
  (namespace-only shadowing), and tied
  `StepKind::walk_exprs<'a>(&'a self, ... FnMut(&'a Expr))` so
  `child_bodies` collects expression blocks directly with no
  `unsafe` pointer vector.
- Verified: `RUSTDOCFLAGS="-D warnings" cargo doc --workspace
  --no-deps` clean, `cargo test -p oxdock-logic-tests --test
  docs_conformance` 10 passed, `cargo test --workspace --tests`
  71 suites ok 0 failed, `cargo clippy --workspace --all-targets
  -D warnings` clean, `cargo fmt --check` clean.

### 8.11 Cut 6 For-header prebinding (done, uncommitted)

Prebound `FOR` loop headers, completing the `Bind` family pattern
for iteration declarations:

- `BoundStepKind::For` now carries `key_tag: Option<TypeTag>`
  plus `key_deps`, `var_tag: TypeTag` plus `var_deps` instead
  of `key_type: Option<String>` and `var_type: String`. Runtime
  trusts the tags via `check_prebound_tag_gate` with no spelling
  re-resolve. Untyped keys lower as `None` with empty deps and
  iterate positionally (`INT` for lists, `STRING` for maps).
- `BoundBind` gains `is_for: bool` (true for loop headers,
  false otherwise). The lowering cursor key becomes
  `(DefSite, String, bool)` where the flag separates `Bind`
  and `For` rows, so same `(site, name)` declarations consume
  independently. `bind_tag_for_site` uses `false`,
  new `for_tag_for_site` uses `true` with the same walk-order
  consumption rule. Untyped keys still consume their walk row
  to keep the cursor aligned.
- `ForDrive` and `ForLoopBound` carry tag references plus deps
  instead of spelling strings. `for_with` checks both gates
  before declaring iteration vars. Deleted the now-unused
  `resolve_for_key_tag` owner plus `bound_bind_tag_or_resolve`
  and `verified_unit_top_bind_tag`; narrowed
  `unit_top_bind_tag` to `#[cfg(test)]` as a retention oracle.
- Tests: rewrote `for_loop_serves_bound_tags_without_spelling`
  to construct `BoundStepKind::For` directly with prebound tags
  (mismatched site still binds since the tag rides the kind,
  like `Bind`; unexecuted `ImportAny` fails with
  `dsl.eval.bind_unexecuted_import`). Retargeted
  `block_for_skipped_import_fails_closed_after_env_flip` from
  `dsl.typing.unknown` to the gate key.
- Verified: `cargo test -p oxdock-core --lib` 841 ok,
  `cargo test --workspace --tests` green (0 failed),
  `cargo clippy --workspace --all-targets -D warnings` clean,
  `cargo fmt --check` clean, `RUSTDOCFLAGS="-D warnings"
  cargo doc --workspace --no-deps` clean.

### 8.12 Cut 6 audit remediation (done, uncommitted)

- Exposed `collect_top_block_bodies` as `pub(crate)` in
  `import.rs` and walked `For.in_expr` inline blocks first in
  both `walk_leaf` and `walk_program_leaf`, in `current` scope
  before the header child scope and rows. `lower_bound_kind`
  for `For` now lowers `in_expr` before `for_tag_for_site`
  and body after, so walk and lowering share
  `in_expr` then header then body order.
- Gated list `key_deps` once upfront in `for_with` alongside
  `val_deps`, resolving the list key tag once before the loop
  and the map key tag once before the map loop. Empty lists
  now fail closed with `dsl.eval.bind_unexecuted_import`.
- Routed `for_loop_serves_bound_tags_without_spelling`
  through `lower_bound_kind` with `MISSING` spellings, covering
  typed list and map headers, untyped-key cursor alignment,
  and same `(0, 0)` `LET` plus `FOR` cursor independence.
  Added `for_in_expr_block_bodies_bind_before_header`
  covering parsed plus zeroed `(0, 0)` nested `FOR` in
  `in_expr` with `in_expr` before header consumption.
- Verified: `cargo test -p oxdock-core --lib` 842 ok,
  `cargo test --workspace --tests` green (0 failed),
  `cargo clippy --workspace --all-targets -D warnings` clean,
  `cargo fmt --check` clean, `RUSTDOCFLAGS="-D warnings"
  cargo doc --workspace --no-deps` clean.

### 8.13 Cut 6 wrapped `FOR` remediation (done, uncommitted)

- Added `peeled_for_kind` plus `PeeledFor` alias in
  `type_binder.rs` stripping outer `WithIo` and
  `Bind(Capture)` layers. `walk_leaf` and
  `walk_program_leaf` match the peeled header, read
  `in_expr` blocks directly from the peeled `in_expr`,
  push the loop child scope and `is_for` rows, then bind
  the outer capture handle after the loop rows without
  re-walking bodies, matching `lower_bound_kind`
  (`WithIo` recursion plus `Capture` before outer tag).
- Added `wrapped_for_with_io_and_capture_bind` (hand-built
  `WithIo(For)` simple plus `WithIo(For(Block))` via
  parsed wrap, plus `Bind(Capture(For))` capturing
  `hi` twice) and `zeroed_for_in_expr_runs_end_to_end`
  (parsed then zeroed sites end to end).
- Verified: `cargo test -p oxdock-core --lib` 844 ok,
  `cargo test --workspace --tests` green (0 failed),
  `cargo clippy --workspace --all-targets -D warnings` clean,
  `cargo fmt --check` clean, `RUSTDOCFLAGS="-D warnings"
  cargo doc --workspace --no-deps` clean.

### 8.14 Site-zeroing helper dedup (done, uncommitted)

- Deleted nested `zero_sites` plus `zero_kind` plus `zero_expr`
  inside `zero_zero_nested_and_branched_binds_consume_in_walk_order`
  and reused module-level `zero_step_sites` (plus `zero_kind_sites`
  plus `zero_expr_sites`) for all three call sites.
- Verified: `cargo test -p oxdock-core --lib` 844 ok,
  `cargo test --workspace --tests` 71 suites ok 0 failed,
  `cargo clippy --workspace --all-targets -D warnings` clean,
  `cargo fmt --check` clean.

### 8.15 Cut 6 FuncDef prebinding (done, uncommitted)

- Added `BoundFuncParam` (`name` plus `tag` plus `deps` plus
  `optional`) and changed `BoundStepKind::FuncDef` to carry
  `params: Vec<BoundFuncParam>` plus `return_tag: TypeTag` plus
  `return_deps`, with no spelling strings for runtime to re-resolve.
- Extended `BoundBind` with `is_func` and the lowering cursor to
  `(DefSite, String, u8)` (`0` bind, `1` for, `2` func param,
  `3` func return). Added `func_param_tag_for_site`,
  `func_return_tag_for_site`, plus `func_return_row_name`
  (`{func}::\\0return` synthetic, dummy `SlotId(u32::MAX)` since
  returns declare no variable).
- `walk_program_leaf` for `FuncDef` resolves each param via
  `resolve_func_param_tag` (merged views plus declaration gate
  plus optional zero-value proof) and the return via
  `resolve_func_return_tag` (return gate allowing `VOID`), pushing
  `is_func` rows in walk order. `lower_bound_kind` consumes them
  in order, dead leaves lower as `Any`.
- `handlers::define_func` gates every param plus the return via
  `check_prebound_func_param_gate` plus
  `check_prebound_func_return_gate` (distinct keys
  `dsl.eval.bind_unexecuted_func_param` plus
  `dsl.eval.bind_unexecuted_func_return`, messages name the
  `FUNC` header, never `LET`), builds `resolved` from the prebound
  tags, validates `check_script_param_tags`, and renders the
  canonical return spelling from the tag for retention. The
  `owner_unit` binding stays live (used by the jail-seal bucket
  lookup). No `bound_func_sig_or_resolve_for_unit` fallback on the
  direct definition path. Harvest and frame-walk paths keep the
  retained sig fallback until Cut 5 moves import parsing into the
  binder.
- `walk_program_leaf` zips `params.iter()` with the linked
  `param_frame` (slot order matches param order by construction),
  collects `resolved_params`, and calls
  `check_script_param_tags` at bind time.
- Tests: rewrote `define_func_serves` plus `define_nested` to
  prebound binds with `MISSING` spellings (site independence plus
  `ImportAny(999)` gate fail-closed with `FUNC` subject pins),
  restored `define_nested` registry plus `list_functions` plus
  `describe_function` assertions, added
  `define_func_return_gate_fails_closed_without_param_deps`
  (params clean, return gated, proves the return gate alone fails
  closed with no `LET $` in the message), fixed
  `retention_sources` to lower with `STRING` binds, fixed lib
  lowerings in `import_file` plus `import_funcs` seeded states
  with `INT` plus `STRING` func binds, retargeted
  `retained_closure_skipped_import_func` plus
  `nested_func_skipped_import` to the func-param gate key with
  `FUNC` subject pins, bumped
  `all_binds_cover_nested_scopes_with_slots` from 3 to 5 rows.
- Verified: `cargo test -p oxdock-core --lib` 845 ok,
  `cargo test --workspace --tests --no-fail-fast` green 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings` clean,
  `cargo fmt --check` clean, `RUSTDOCFLAGS="-D warnings"
  cargo doc --workspace --no-deps` clean.

### 8.16 Cut 5a import Describe plus module bound mirrors (done, uncommitted)

- Added `bound_steps: Arc<[BoundStep]>` to `ModuleRecord`
  (`state.rs`) plus `ClosureFile` (`import.rs`), empty at load.
  `compile_closure` backfills both from the per-unit bound program
  after retention installs (file units by `UnitId` index, entry unit
  under the entry sentinel) by moving owned vectors out of the
  `bound_steps` map (`remove`, zero re-clone), and the registry and
  file table share one `Arc` (`ptr_eq`-pinned). `LoadedFile` stays
  raw-only since binding happens after load.
- Moved the full `TYPE_DESCRIBE` spelling preamble into the binder
  seam: `ExecState::describe_type_in_unit` in `typing.rs` does
  canonicalize, `parse_spelling`, `SCRIPT`-aware resolve-target
  rendering, the executed-site spelling gate, and resolution,
  returning `DiagnosticResult<Option<TypeTag>>` with zero
  `oxdock_parser` spelling types in signature or return.
  `SpelledGate`, `check_spelled_visible`,
  `render_resolve_target`, `alias_executed_through_sites`, and
  `bare_harvest_executed_through_sites` moved from `native.rs` to
  `typing.rs` (native callers and tests re-pathed). `native.rs`
  keeps only string and tag logic and has zero `Spelled`,
  `parse_spelling`, or `canonicalize_spelling` references
  (`SpelledParam` harvest signatures excepted as recorded debt).
  Deleted the interim `RetainedClosure::describe_spelling_for_unit`.
- `architectural_fitness.rs` allowlist shrunk to binder files:
  `parse_spelling` in `typing.rs` plus `type_binder.rs`,
  `canonicalize_spelling` in `typing.rs` only.
- `module_records_carry_bound_steps_after_compile` pins the shared
  `Arc`, a builtin resolve through the binder owner, and an
  unexecuted `L::T` failing closed with `dsl.std.unknown_type`.
- Verified: `cargo test -p oxdock-core --lib` 846 ok,
  `architectural_fitness` 21 ok,
  `cargo test --workspace --tests --no-fail-fast` green 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `cargo fmt --check` clean,
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.17 Cut 5b harvest plus file-full bound-only registration (done, uncommitted)

- Added `native::bound_func_sig_for_unit` (bound-only, no
  `SpelledParam`): exact `(unit, name, site)` proof-checked
  retained signature plus the prebound header's per-parameter and
  per-return CNF clauses from `bound_func_header`, gated
  unit-scoped against the defining unit. Missing signature, proof,
  or header fails closed with `dsl.eval.closure_missing`; a
  consulted-but-unexecuted clause fails closed with the
  func-param or func-return gate key. No spelling fallback and no
  unit-wide `unit_top_cache_ready` gate, so unrelated skipped
  imports and disjoint dynamic alternatives never fail a `FUNC`
  that consults nothing. Frame-walk keeps
  `bound_func_sig_or_resolve_for_unit` because block-nested
  definitions with skipped non-unit-top imports intentionally have
  no bound row and resolve against live runtime imports.
- Added unit-scoped gate helpers in `typing.rs`
  (`prebound_gate_violated_for_unit`,
  `check_prebound_func_param_gate_for_unit`,
  `check_prebound_func_return_gate_for_unit`); the active-unit
  gates delegate with the active unit key while cross-unit
  registration passes the defining unit directly. Added
  `RetainedClosure::bound_func_header` (plus `find_func_header`
  and `find_header_in_kind` mirroring the body search over child
  step bodies) projecting header clauses from retained bound
  steps.
- Harvest (`import_funcs`) pre-pass now runs before statefulness
  validation and per-func validation runs after the bound gate:
  the defining file's own `TYPE` harvests persist under its
  defining key before the probe resolves them, and a
  skipped-consulted import fails at the gate (correct key) before
  validation can preempt it with a probe-resolution failure.
- Harvest (`import_funcs`) and file-full (`import_file`) no longer
  pass raw spellings to resolution: the site comes from the parsed
  step or `top_funcs`, tags come from the bound signature, and the
  canonical return spelling renders from the bound tag via
  `render_structural`. Shrunk `HarvestedFuncView` to `is_async`
  plus `site`, deleting its `SpelledParam` borrow.
- Added binder-owned `type_binder::parse_import_module` wrapping
  `parse_script_with_modules_and_exports` with production
  `lower_command`; `load_module_file` routes through it. Locked
  with `parse_script_with_modules_and_exports` in the
  `architectural_fitness` allowlist (binder file only). Removed
  the stray `;` in `import.rs`.
- Retargeted `import_funcs_serves_bound_sig_without_spelling` and
  `import_file_serves_bound_sig_without_spelling` wrong-coordinate
  arms from spelling fallback to bound-only fail-closed
  (`dsl.eval.closure_missing`).
- Added five regression pins: unrelated skipped import in lib
  (full plus harvest succeed), disjoint guarded imports (both
  `PROD` values succeed), unconditional defining-unit `TYPE`
  harvest (harvest succeeds), skipped defining import consulted
  by param (param gate, never closure-missing), return-only
  variant (return gate, never closure-missing).
- Verified: `cargo test -p oxdock-core --lib` 851 ok,
  `architectural_fitness` 21 ok,
  `cargo test --workspace --tests --no-fail-fast` green 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `cargo fmt --check` clean,
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.18 Cut 5b remediation: defining-unit root seeding plus live-overload selection (done, uncommitted)

- `import_funcs` seeds the defining unit's root
  (`cx.state.seed_unit_root(&key)`) right after admitting the
  harvest, so unit-top `TYPE` aliases report live under
  `is_live_local_alias(&key, ...)` during `bound_func_sig_for_unit`
  and later calls into harvested bodies. Whole-file imports
  already seed via `ensure_module_init`; selective harvests never
  init, so the pre-pass seeds idempotently here.
- Live-overload selection in both registration paths, sharing the
  single `live_top_func` owner with dispatch: `import_funcs`
  picks the last `top_funcs` overload whose guard passes against
  the defining file's isolated seed envs (same seed the pre-pass
  evaluates nested-import guards against, so selection can never
  disagree with the recorded sites); `import_file` prefers the
  executed definition (sealed `raw.jail` from `ensure_module_init`)
  and otherwise picks the last guard-passing overload against the
  module's initialized envs. Step-scan fallbacks mirror the same
  last-live rule; an all-dead row falls back to the first def so
  the gate still fails closed instead of silently dropping.
  The canonical jail copy now prefers the selected overload's own
  jail. Same-scope duplicate `FUNC`s are rejected by the parser,
  so multi-def rows are hardening only; behavior is unchanged
  when exactly one def exists.
- Added two regression pins: `harvest_serves_local_type_alias_signature_and_body`
  (`TYPE LOCAL` consulted by param, return, and body `LET`;
  harvest plus file-full serve `F("hi")` as `"hi"`) and
  `live_top_func_selects_live_overload` (dead-first rows never
  shadow the live overload; all-dead rows select nothing).
- Verified: `cargo test -p oxdock-core --lib` 853 ok,
  `architectural_fitness` 21 ok, `cargo fmt --check` clean,
  `cargo clippy -p oxdock-core --all-targets --all-features
  -D warnings` clean, superseded by the §8.19 workspace gate run
  below (3175 passed, 0 failed).

### 8.19 Cut 5b remediation: atomic multi-function harvest registration (done, uncommitted)

- Split `import_funcs` into three phases: Phase 1 validates every
  requested name (export gate, live-overload selection, bound
  gate, bound body) into a `StagedHarvest` vec with zero
  `functions` mutation; Phase 2 runs one single-pass
  `harvest_touches_module` over the full `func_names` slice;
  Phase 3 commits the staged vec to `define_file_func` /
  `define_script`. Phase 1 already gates every name, so
  skipped-import gate keys still precede probe errors without
  per-function AST re-walks. A later name failing leaves no
  partial registration behind (all-or-nothing).
- Added two atomicity pins: `failed_multi_harvest_leaves_no_partial_gate_registration`
  (aliased `OK` plus param-gate-failing `BAD`: gate key fires,
  no canonical or bare `OK`/`BAD` entries survive) and
  `failed_multi_harvest_leaves_no_partial_stateful_registration`
  (static validation currently preempts stateful harvests at
  compile time; the pin accepts the same key from either layer
  and asserts no `OK`/`BAD` entries survive).
- Verified: `cargo test -p oxdock-core --lib` 855 ok,
  `architectural_fitness` 21 ok, `cargo fmt --check` clean,
  `cargo clippy -p oxdock-core --all-targets --all-features
  -D warnings` clean, `cargo test --workspace --tests
  --no-fail-fast` green 3175 passed 0 failed (the two
  `--invalid-oxdock-flag-xyz` stderr lines are expected CLI
  negative-test output, not failures),
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `cargo fmt --check` clean,
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.20 Binder plus exec crate scaffold (done, uncommitted)

- Registered `oxdock-binder` and `oxdock-exec` in workspace
  members plus workspace dependencies. Binder depends on
  `oxdock-diagnostics`, `oxdock-fs`, `oxdock-parser`, and
  `oxdock-types`; exec depends on `oxdock-binder`,
  `oxdock-diagnostics`, `oxdock-fs`, `oxdock-process`, and
  `oxdock-types` with no parser dep, so the DAG direction is
  locked at the manifest level.
- Binder exposes a sealed `BoundProgram` (private fields,
  `pub(crate)` construction via `from_step_count`, no `Copy`)
  plus a read-only `BoundProgramView<'a>` borrowing the program
  and a `bind_steps(&[Step])` sole public constructor recording
  step presence, proving binder sees the parser. Exec exposes
  `execute_bound_view(BoundProgramView<'_>)` plus a
  `ProcessManager` bound placeholder, proving exec links process
  without naming the parser. Core links all three in a
  `#[cfg(test)]` end-to-end pin with zero placeholder symbols in
  its public root API.
- Created `.oxdock/template` trees for both crates (target,
  values, master template, overview fragment with runnable
  `oxdock` fences using `#` comments, blank lines, and
  assertions that fail without the featured behavior). Ran
  `cargo run -p oxdock-render` and committed regenerated
  READMEs. Wired both READMEs into `CRATE_FENCE_DOCUMENTS` in
  `docs_conformance.rs`, so fences execute under the standard
  set. No code moved yet; the full binder and exec migration
  follows in later cuts.
- Locked the DAG in `architectural_fitness.rs`: new `cargo_dag_locked`
  test asserts exec has no `oxdock-parser` direct dep and binder has
  no `oxdock-process`, `oxdock-pty`, `oxdock-exec`, or
  `oxdock-core` direct dep across all tables, plus a `Cargo.lock`
  transitive walk (exec forbids parser paths outside the
  sanctioned `binder` and pre-existing `process` hops; binder
  forbids all paths to runtime and sibling crates).
  `bound_program_geometry_locked` now collects
  `crates/oxdock-core/src`, `crates/oxdock-binder/src`, and
  `crates/oxdock-exec/src` into one shared walk so every
  source-hygiene, resolution, and fold-marker audit covers
  migrated files (basename allowlist matching keeps exemptions
  consistent across moves), and keeps a crate-ident DAG check
  (exec bans `oxdock_parser`, binder bans runtime and sibling
  crates). `repo_resolver` strips `oxdock-core` then `crates`
  trimming both separators, so Windows and Unix manifests
  resolve alike. Sorted root `Cargo.toml` so `oxdock-binder`
  precedes `oxdock-build` in members and dependencies.
- Verified: `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test -p oxdock-core --test architectural_fitness`
  22 passed, `cargo test --workspace --tests --no-fail-fast` green
  3179 passed 0 failed (the two `--invalid-oxdock-flag-xyz` stderr
  lines are expected CLI negative-test output, not failures),
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `cargo fmt --check` clean,
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.21 First migration cut: capture plus function_names into oxdock-exec (done, uncommitted)

- Moved the two zero-coupling leaves verbatim from
  `crates/oxdock-core/src/exec/` into `crates/oxdock-exec/src/`:
  `capture.rs` (spill thresholds plus `new_spill_buffer`,
  `oxdock-pipe` only) and `function_names.rs` (canonical STD
  registry-name constants, zero imports). Visibility widened
  from `pub(super)` to `pub` on the capture items so the facade
  can reach them; the constants were already `pub`. Fixed two
  doc-only drifts in transit: the stale `:` colons in the
  capture header and the `super::HostRegistration` doc link in
  `function_names.rs` (now plain ticks, since the executor owns
  no `HostRegistration` yet and rustdoc denies broken links).
- Core keeps every consumer path stable through facade
  re-exports in `crates/oxdock-core/src/exec/mod.rs`
  (`pub(crate) use oxdock_exec::capture;` plus
  `pub(crate) use oxdock_exec::function_names;`), so
  `handlers.rs`, `native.rs`, `diagnostics.rs`, and `tests.rs`
  compile unchanged. Originals deleted from core.
- Added `oxdock-pipe` to `oxdock-exec` deps (pipe needs only
  diagnostics plus fs, so the transitive DAG lock stays green:
  no new parser path). Marked both modules `#[doc(hidden)]`
  while they serve as cross-crate facade plumbing.
- Kept the 1 MiB test thresholds across the crate boundary: Rust
  sets `cfg(test)` only for the crate under test, never for its
  dependencies, so `capture.rs` gates on
  `any(test, feature = "test-harness")` with a new `test-harness`
  feature on `oxdock-exec`. `oxdock-core` forwards it from its own
  `test-harness` feature plus its dev-dependencies, so core tests
  (and Miri) keep 1 MiB spill plus 2 MiB backlog while production
  keeps 8 MiB plus 100 MiB. New pin
  `capture_thresholds_stay_small_under_test_harness` fails loudly
  on any forwarding drift.
- Replaced `base_name(rel)` allowlist matching with crate-aware
  `allowlisted(rel, file)` plus an `is_binder_owned` table:
  binder-owned exemptions (`closure`, `typing`, `type_binder`,
  `static_check`) match the core path or the `binder/` path only,
  executor-owned ones (`native`, `state`, `steps`) the core path
  or the `exec/` path only, so a same-basename file in the wrong
  crate inherits nothing. Out-of-file test discovery now scans
  `mod.rs` plus crate-root `lib.rs` with directory-prefix
  preservation. The core-only file floor is now a non-empty
  assertion plus a combined three-root floor (`>= 24` at §8.21),
  so future cuts need no arithmetic edits.
- Verified: `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test -p oxdock-core --test architectural_fitness`
  22 passed, `cargo test --workspace --tests --no-fail-fast` green
  3180 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `cargo fmt --check` clean,
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.22 Publish dry-run hygiene: stale fingerprints plus yanked serde (done, uncommitted)

- `cargo publish --workspace --dry-run` failed verifying
  `oxdock-core` with `E0425 guard_platform_dead not in
  oxdock_parser` plus an `E0521` variance error in `import.rs`,
  although the workspace builds green. Root cause is stale
  build cache, not source: the failing units were `oxdock-types`
  plus `oxdock-parser` rlibs built Dec 10 from the mutable
  publish overlay snapshot, before `guard_platform_dead`
  existed, and cargo reused them because registry sources are
  trusted immutable (no mtime freshness). Proven by `strings`
  on the linked rmetas (zero hits) against identical current
  sources, plus `.d` files pointing at the overlay snapshot.
  Fix: `cargo clean -p` on the five oxdock crates, then the full
  dry-run passes with exit 0.
- Yanked deps: `serde`, `serde_core`, `serde_derive` were pinned
  at yanked 1.0.229 (exact-pin probes fail resolution on each).
  Fixed with `cargo update -p serde -p serde_core -p serde_derive`
  to 1.0.230; `serde_json` 1.0.157 plus `serde_spanned` 1.1.1
  resolve fine and stay. Zero yanked warnings remain in the
  publish log.
- Note for real releases: every version in this workspace
  already exists on crates.io, so a non-dry-run publish of the
  same numbers fails on upload. A version bump precedes any real
  release; dry-run health is what this cut locks.
- Verified: `cargo publish --workspace --dry-run` exit 0 with
  zero yanked warnings and zero errors,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test -p oxdock-core --test architectural_fitness`
  22 passed, `cargo test --workspace --tests --no-fail-fast` green
  3180 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `cargo fmt --check` clean,
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.23 Second migration cut: exit into oxdock-exec (done, uncommitted)

- Moved `exec/exit.rs` verbatim into `crates/oxdock-exec/src/exit.rs`
  as `#[doc(hidden)]` plumbing with a facade re-export in core
  (`pub(crate) use oxdock_exec::exit;`), so every `super::exit`
  path in `state.rs`, `steps.rs`, `remote.rs`, `diagnostics.rs`,
  and `tests.rs` resolves unchanged. The parser import became
  `oxdock_types::KEYWORD_EXIT`; no new exec dependency was needed.
- The keyed exit-requested diagnostic moved with the type:
  `KEY_EVAL_EXIT_REQUESTED`, `eval_exit_requested`, and
  `eval_exit_requested_code` now live in the executor, with core
  `diagnostics.rs` re-exporting the key plus ctor. The accessor
  widened from `pub(super)` to `pub` for the facade; the module
  stays hidden. Core `tests.rs` reads the accessor at its owner
  path (`super::exit::...`); no `pub(crate)` re-export lingers to
  trip doc builds. The walker keeps its exact let-chain shape, so
  non-diagnostic sources never reach the keyed check.
- `FIELD_CODE` stays single-spelled per module: core diagnostics
  keeps its own for the exit-status ctors that remain there, exec
  spells the same `"code"` literal for the moved ctor. No
  cross-crate invariant exists because core builds keyed exit
  diagnostics only through the re-exported ctor.
- Exec gained a `[dev-dependencies]` edge on
  `oxdock-sys-test-utils` (zero-dep sys crate) for the numeric
  status pin; the `cargo_dag_locked` walk stays green. Combined
  audited floor unchanged, with no per-crate split named anywhere.
- Verified: `cargo test -p oxdock-exec --lib` 7 passed,
  `cargo test -p oxdock-core --test architectural_fitness`
  22 passed, `cargo test -p oxdock-logic-tests --test
  docs_conformance` 10 passed, `cargo test --workspace --tests
  --no-fail-fast` green 3180 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `cargo fmt --check` clean,
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.24 Third migration cut: fs_ops plus buffer policy into oxdock-exec (done, uncommitted)

- Moved `exec/fs_ops.rs` verbatim into
  `crates/oxdock-exec/src/fs_ops.rs` as `#[doc(hidden)]` plumbing
  with a facade re-export in core (`pub(crate) use
  oxdock_exec::fs_ops;`), so `super::fs_ops::copy_entry`,
  `hash_path`, `canonical_cwd`, and the `self::fs_ops::describe_dir`
  path in `mod.rs` resolve unchanged. The four helpers widened
  from `pub(super)` to `pub`; the module stays hidden.
- The chunk-read failure diagnostic moved with its sole
  production caller: `KEY_DSL_EVAL_READ_FILE_FAILED` plus
  `eval_read_file_failed` live in the executor, with core
  `diagnostics.rs` re-exporting both. `FIELD_REASON` stays
  single-spelled per module with a local mirror in exec, matching
  the §8.23 `FIELD_CODE` precedent. No cross-crate invariant
  exists because core builds read-file failure diagnostics only
  through the re-exported ctor.
- Moved the `CHUNK_SIZE` buffer policy ahead of the stream
  handles into a small `oxdock-exec/src/io.rs` owner stub: the
  size is executor plumbing shared by pipe, file, and hash
  streaming reads, so the single spelling lives in the executor
  and core `io` re-exports it. Handles follow with `ExecState`
  in a later cut. Exec gained a `sha2` workspace dependency for
  the streaming hasher; the `cargo_dag_locked` walk stays green
  with no new parser path.
- The `ast_handlers_route_snapshot_demand_through_resolve_choke_points`
  test keeps auditing the moved file: its `include_str!` entry now
  points across the crate boundary at the executor source, so the
  audit follows the code instead of going blind at the move.
- Remediation: the first move dropped `*left -= 1;` from the
  `describe_dir` entry loop, disabling the entry cap. Restored and
  verified with a line-by-line diff against the original: no other
  behavioral drift outside visibility widening and the diagnostic
  co-location. The budget pin is
  `describe_dir_stops_at_entry_budget`, an integration test in
  `crates/oxdock-exec/tests/` (a tempdir-seeded pin cannot live in
  `src/fs_ops.rs` without tripping the choke-point scanner, whose
  scope is handler sources). It seeds five files, asserts a full
  budget lists five, a budget of two lists exactly the first two in
  sorted order, and a zero budget lists nothing; it fails with the
  decrement removed and passes with it. `MockFs` cannot serve this
  test since its `read_dir_entries` is unsupported, so the pin uses
  a real tempdir with seeds under a `data/` subdir (the tempdir
  root carries lock plus marker files). A redundant inline copy of
  the pin briefly lived in `src/fs_ops.rs` and was removed; the
  integration test is the single copy.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 7 passed, integration 1
  passed), `cargo test -p oxdock-core --lib` 851 passed 0 failed,
  `cargo test -p oxdock-core --test architectural_fitness`
  22 passed, `cargo test -p oxdock-logic-tests --test
  docs_conformance` 10 passed, `cargo test --workspace --tests
  --no-fail-fast` green 3181 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.25 Fourth migration cut: func_arg diagnostics plus executor diagnostic consolidation (done, uncommitted)

- Moved the eleven contiguous `func_arg_*` key plus constructor
  pairs (arity exact and range, string, one-of, finite, bool,
  bool-or-string, pipe, semaphore, handle, expects-custom) verbatim
  from `crates/oxdock-core/src/exec/diagnostics.rs` into a new
  `crates/oxdock-exec/src/diagnostics.rs` owner as `#[doc(hidden)]`
  plumbing with a facade re-export in core, so every
  `super::diagnostics::func_arg_*` path (including the
  macro-generated `::oxdock_core::exec::diagnostics::` paths in
  `oxdock-func-macro`) resolves unchanged. The block is the exact
  plan-named exec diagnostics surface from Cut 1 and moves as one
  contiguous range with byte-identical bodies apart from one
  retarget: `&super::Value` becomes `&oxdock_types::Value`
  (`Value` moved to types in Cut 1).
- Consolidated the two earlier executor diagnostics into the new
  owner: `KEY_EVAL_EXIT_REQUESTED` plus `eval_exit_requested`
  plus `eval_exit_requested_code` from `exit.rs`, and
  `KEY_DSL_EVAL_READ_FILE_FAILED` plus `eval_read_file_failed`
  from `fs_ops.rs`, each moved byte-identical. `exit.rs` and
  `fs_ops.rs` re-export their items from `super::diagnostics`,
  and their internal callers (`exit_code_of_diag`, the `hash_path`
  chunk-read mapping) resolve through the new owner, so every
  established path (`oxdock_exec::exit::*`,
  `oxdock_exec::fs_ops::*`, core `super::diagnostics::*`,
  `super::exit::eval_exit_requested_code`) keeps working with
  zero core edits. The executor now has one diagnostics owner
  with one `FIELD_*` table covering all thirteen keys.
- The ten structured field keys the consolidated owner uses live
  as local mirrors in the executor, matching the earlier
  `FIELD_CODE` and `FIELD_REASON` precedent. Core keeps its own
  spellings for the remaining constructors and drops orphaned
  `FIELD_VALUE` (its sole user moved with the block). No
  cross-crate invariant exists because core builds these
  diagnostics only through the re-exported constructors.
- Tests in the executor: `func_arg_keys_are_stable` pins all
  eleven wire strings, `executor_diagnostic_keys_are_distinct`
  asserts all thirteen owned keys are listed and pairwise
  distinct, and `func_arg_messages_render_at_owner` asserts the
  exact message plus structured fields for every one of the
  eleven constructors (including the `Value` debug rendering and
  the non-finite float). Core keeps its key plus message
  coverage, which now resolves through the facade.
- The choke-point audit needs no new entry: its scope is handler
  sources, and diagnostics is outside that scope. The fitness test
  needs no edit: it names no diagnostics allowlist entries, and the
  new executor file inherits coverage through the combined walk.
- Remediation: the first pass spliced the §8.25 record between
  the §8.24 header and its body and miscounted the surface as
  ten pairs instead of eleven. Restored §8.24 intact, moved the
  §8.25 record to the file end, and corrected the count to
  thirteen after consolidation. The first pass also left a stray
  `#[doc(hidden)]` inside the new file plus unformatted test
  lines; both fixed.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 12 passed, integration 1
  passed), `cargo test -p oxdock-core --lib` 851 passed 0 failed,
  `cargo test -p oxdock-core --test architectural_fitness`
  22 passed, `cargo test -p oxdock-logic-tests --test
  docs_conformance` 10 passed, `cargo test --workspace --tests
  --no-fail-fast` green 3186 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean. The single `oxdock-fs` anchor failure seen in the
  superseded mid-edit run passes on the final tree, confirming a
  filesystem-isolation flake unrelated to this cut.

### 8.26 Fifth migration cut: eval_call diagnostics into oxdock-exec (done, uncommitted)

- Moved the nine contiguous `eval_call_*` key plus constructor
  pairs (unknown, unknown RPN, failed, recursion limit, arity
  exact and range, missing param, zero-value failed,
  flow-crosses-func) verbatim from
  `crates/oxdock-core/src/exec/diagnostics.rs` into the
  `crates/oxdock-exec/src/diagnostics.rs` owner, so every
  `super::diagnostics::eval_call_*` path resolves unchanged
  through the core re-export. The block moves as one contiguous
  range with byte-identical bodies. The only import retarget is
  `KEYWORD_FUNC`, which now resolves through `oxdock_types`
  (`Value` already did since Cut 1). The executor now owns
  twenty-two keys with fourteen field keys.
- Added four structured field key mirrors in the executor to
  cover the moved block (`flow`, `hint`, `name`, `step`),
  matching the core spellings. Core keeps its own spellings
  for the remaining constructors. No cross-crate invariant
  exists because core builds these diagnostics only through
  the re-exported constructors.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all twenty-two owned keys are listed and pairwise
  distinct, and `eval_call_messages_render_at_owner` asserts
  the exact message plus structured fields for every one of
  the nine constructors (including the `reason` field and the
  chained `Diagnostic` source for the failed and zero-value
  ctors, the `FUNC` keyword rendering for the recursion limit,
  and the step plus flow fields for the cross-function flow).
  The choke-point audit needs no new entry and the fitness
  test needs no edit, per the §8.25 precedent.
- Remediation: the first pass asserted function and param but
  not the `reason` field on `eval_call_zero_value_failed`.
  The test now captures the inner diagnostic text before the
  move and asserts the `reason` field equals it.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 13 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3187 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.27 Sixth migration cut: eval_bind diagnostics into oxdock-exec (done, uncommitted)

- Moved the three contiguous `eval_bind_unexecuted_*` key plus
  constructor pairs (import, func param, func return) verbatim
  from `crates/oxdock-core/src/exec/diagnostics.rs` into the
  `crates/oxdock-exec/src/diagnostics.rs` owner, so every
  `super::diagnostics::eval_bind_*` path resolves unchanged
  through the core re-export. The block moves as one contiguous
  range with byte-identical bodies. No import retarget was
  needed: the messages spell `LET` and `FUNC` literally and the
  constructors take only string slices. The executor now owns
  twenty-five keys with fifteen field keys.
- Added one structured field key mirror in the executor to
  cover the moved block (`var`), matching the core spelling.
  `FIELD_FUNCTION` already existed. Core keeps its own
  spellings for the remaining constructors. No cross-crate
  invariant exists because core builds these diagnostics only
  through the re-exported constructors.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all twenty-five owned keys are listed and pairwise
  distinct, and the new `eval_bind_messages_render_at_owner`
  asserts the exact message plus structured fields for every
  one of the three constructors (the `var` field for the import
  guard, function plus `var` for the param guard, function for
  the return guard). The choke-point audit needs no new entry
  and the fitness test needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 14 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3188 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.28 Seventh migration cut: task plus isolation diagnostics into oxdock-exec (done, uncommitted)

- Moved the six contiguous task plus isolation key plus
  constructor pairs (`cancel_gone`, `cancel_already`,
  `timeout_deadline`, `inside_isolated`,
  `isolated_outside_allowlist`, `placeholder_miss_text`)
  verbatim from `crates/oxdock-core/src/exec/diagnostics.rs`
  into the `crates/oxdock-exec/src/diagnostics.rs` owner, so
  every `super::diagnostics::eval_*` path for this block
  resolves unchanged through the core re-export. The block
  moves as one contiguous range with byte-identical bodies.
  The only import retargets are `KEYWORD_CANCEL`,
  `KEYWORD_TIMEOUT`, and `KEYWORD_ISOLATED`, which now resolve
  through `oxdock_types`. The executor now owns thirty-one
  keys with sixteen field keys.
- Added one structured field key mirror in the executor to
  cover the moved block (`budget`), matching the core
  spelling. `FIELD_VAR` and `FIELD_REASON` already existed.
  Core keeps its own spellings for the remaining constructors.
  No cross-crate invariant exists because core builds these
  diagnostics only through the re-exported constructors.
  The move orphans `FIELD_BUDGET` and `KEYWORD_CANCEL` in
  core (zero remaining uses), so both are removed from the
  core module.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all thirty-one owned keys are listed and pairwise
  distinct, and the new
  `eval_task_isolation_messages_render_at_owner` asserts the
  exact message plus structured fields for every one of the
  six constructors (the `var` field for both cancel guards,
  `budget` for the timeout guard, empty field maps for both
  parameterless isolation guards, `reason` for the
  placeholder guard). The choke-point audit needs no new entry
  and the fitness test needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 15 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3189 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.29 Eighth migration cut: remote staging diagnostics into oxdock-exec (done, uncommitted)

- Moved the six contiguous remote staging key plus
  constructor pairs (`copy_outside_guest`,
  `rewind_failed`, `push_file_read_failed`,
  `push_file_write_failed`, `unknown_var`,
  `unrenderable_var`) verbatim from
  `crates/oxdock-core/src/exec/diagnostics.rs` into the
  `crates/oxdock-exec/src/diagnostics.rs` owner, so every
  `super::diagnostics::eval_remote_*` path for this block
  resolves unchanged through the core re-export. The block
  moves as one contiguous range with byte-identical bodies.
  The only import retargets are `KEYWORD_COPY`,
  `KEYWORD_REMOTE`, and `KEYWORD_WITH_IO`, which now resolve
  through `oxdock_types`. The executor now owns thirty-seven
  keys with eighteen field keys.
- Added two structured field key mirrors in the executor to
  cover the moved block (`actual`, `target`), matching the
  core spellings. `FIELD_VAR` and `FIELD_REASON` already
  existed. Core keeps its own spellings for the remaining
  constructors. No cross-crate invariant exists because core
  builds these diagnostics only through the re-exported
  constructors. The move orphans nothing in core (every
  keyword and field still has remaining uses), so no core
  import or constant is removed.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all thirty-seven owned keys are listed and pairwise
  distinct, and the new `eval_remote_messages_render_at_owner`
  asserts the exact message plus structured fields for every
  one of the six constructors (empty field map for the
  parameterless copy guard, `reason` for the three I/O
  failure guards, `target` plus `var` for the unknown-var
  guard, `var` plus `actual` plus `target` for the
  unrenderable-var guard). The choke-point audit needs no new
  entry and the fitness test needs no edit, per the §8.25
  precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 16 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3190 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.30 Ninth migration cut: remote fetch plus session diagnostics into oxdock-exec (done, uncommitted)

- Moved the six contiguous remote fetch plus session key
  plus constructor pairs (`unknown_env`, `fetch_missing`,
  `fetch_entry_cap`, `fetch_no_file_name`, `no_session`,
  `exit_status`) verbatim from
  `crates/oxdock-core/src/exec/diagnostics.rs` into the
  `crates/oxdock-exec/src/diagnostics.rs` owner, so every
  `super::diagnostics::eval_remote_*` path for this block
  resolves unchanged through the core re-export. The block
  moves as one contiguous range with byte-identical bodies.
  No keyword retarget was needed: `KEYWORD_REMOTE` already
  resolves through `oxdock_types`. The executor now owns
  forty-three keys with twenty-one field keys.
- Added three structured field key mirrors in the executor
  to cover the moved block (`cap`, `env`, `rel`), matching
  the core spellings. `FIELD_TARGET`, `FIELD_CODE`, and
  `FIELD_REASON` already existed. Core keeps its own
  spellings for the remaining constructors. No cross-crate
  invariant exists because core builds these diagnostics
  only through the re-exported constructors. The move
  orphans `FIELD_ENV` in core (zero remaining uses), so it
  is removed from the core module. `flatten_chain` needs no
  move: both crates resolve it from `oxdock_diagnostics`.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all forty-three owned keys are listed and pairwise
  distinct, and the new `eval_remote_fetch_messages_render_at_owner`
  asserts the exact message plus structured fields for every
  one of the six constructors (both `fetch_missing` arms to
  pin the optional reason text, `rel` plus `cap` for the
  entry-cap guard, `rel` alone for the no-file-name guard,
  `target` plus `code` for the exit-status guard). The
  choke-point audit needs no new entry and the fitness test
  needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 17 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3191 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.31 Tenth migration cut: remote push diagnostics into oxdock-exec (done, uncommitted)

- Moved the four remaining remote key plus constructor
  pairs (`transport_failed`, `push_destination_escapes`,
  `push_target_outside`, `push_symlink_over_dir`) verbatim
  from `crates/oxdock-core/src/exec/diagnostics.rs` into the
  `crates/oxdock-exec/src/diagnostics.rs` owner, so every
  `super::diagnostics::eval_remote_*` path resolves unchanged
  through the core re-export. The block moves as one
  contiguous range with byte-identical bodies. No keyword or
  field retarget was needed: `KEYWORD_REMOTE`,
  `FIELD_TARGET`, `FIELD_REL`, and `FIELD_REASON` already
  resolve in the executor. The executor now owns forty-seven
  keys with twenty-one field keys.
- Added no structured field key mirrors: the moved block
  uses only existing executor spellings. Core keeps its own
  spellings for the remaining constructors. No cross-crate
  invariant exists because core builds these diagnostics
  only through the re-exported constructors. The move
  orphans `FIELD_REL` in core (zero remaining uses), so it
  is removed from the core module.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Applied the §8.30 review follow-ups in the same cut.
  Broadened the executor module, crate, and core facade
  summaries from `remote staging guards` to `remote guards`
  so fetch, session, and push blocks share one label. Pinned
  the fast-fail arm of `eval_remote_fetch_missing` with
  `assert!(!diag.fields().contains_key("reason"))` so the
  absence of the optional key is explicit alongside the
  populated-field assertion on the `Some` arm.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all forty-seven owned keys are listed and pairwise
  distinct, and the new `eval_remote_push_messages_render_at_owner`
  asserts the exact message plus structured fields for every
  one of the four constructors (`target` alone for the
  transport guard, `rel` plus chained `reason` for both
  push-symlink guards, `rel` alone for the over-dir guard).
  The choke-point audit needs no new entry and the fitness
  test needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 18 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3192 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.32 Eleventh migration cut: run guards into oxdock-exec (done, uncommitted)

- Moved the nine contiguous `RUN` key plus constructor
  pairs (`cancelled`, `argv_cancelled`, `unexpected_capture`,
  `argv_unexpected_capture`, `exit_status`,
  `argv_exit_status`, `needs_program`, `pty_exit_status`,
  `exec_requires_arg`) verbatim from
  `crates/oxdock-core/src/exec/diagnostics.rs` into the
  `crates/oxdock-exec/src/diagnostics.rs` owner, so every
  `super::diagnostics::eval_run_*` path for this block
  resolves unchanged through the core re-export. The block
  moves as one contiguous range with byte-identical bodies
  apart from one sanctioned retarget: the two exit-status
  constructors call `crate::exit::describe_exit_status` and
  `crate::exit::exit_status_code` in the executor instead of
  `super::exit::*`, because the shared exit helper already
  lives in `oxdock_exec::exit` and core reaches it only
  through the `pub(crate) use oxdock_exec::exit` facade.
  `KEYWORD_RUN` already resolves through `oxdock_types`.
  The executor now owns fifty-six keys with twenty-four
  field keys.
- Added three structured field key mirrors in the executor
  to cover the moved block (`argv`, `command`, `status`),
  matching the core spellings. `FIELD_CODE` and
  `FIELD_REASON` already existed. Core keeps its own
  spellings for the remaining constructors; all three stay
  in use there (`command` plus `got`, `status` in the
  remaining async and await exit paths, `argv` in the
  remaining spawn path), so no orphan removal applies.
  No cross-crate invariant exists because core builds these
  diagnostics only through the re-exported constructors.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `remote guards` to `remote guards, run
  guards` so the new block shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all fifty-six owned keys are listed and pairwise
  distinct, and the new `eval_run_messages_render_at_owner`
  asserts the exact message plus structured fields for every
  one of the nine constructors (numeric `code` arm with an
  explicit `status` absence pin for both exit-status forms,
  `command` alone for the shell guards, `Debug` argv text
  for the argv guards, empty fields for the parameterless
  exec guard). The Unix-only
  `eval_run_exit_status_signal_carries_status_field_at_owner`
  pins the signal shape (`status` present, `code` absent)
  for both exit-status forms, mirroring the core field
  contract. The choke-point audit needs no new entry and
  the fitness test needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 20 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3194 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.33 Twelfth migration cut: spawn plus pipe plus sleep guards into oxdock-exec (done, uncommitted)

- Moved the eight contiguous key plus constructor pairs
  (`pipe_not_utf8`, `run_spawn_failed`,
  `run_argv_spawn_failed`, `run_exec_pipe_arg`,
  `run_exec_semaphore_arg`, `run_exec_permit_arg`,
  `run_exec_element_needs_string`, `sleep_cancelled`)
  verbatim from `crates/oxdock-core/src/exec/diagnostics.rs`
  into the `crates/oxdock-exec/src/diagnostics.rs` owner, so
  every `super::diagnostics::eval_*` path for this block
  resolves unchanged through the core re-export. The block
  moves as one contiguous range with byte-identical bodies.
  No retarget was needed: `flatten_chain` already resolves
  in the executor, `KEYWORD_RUN` was already imported, and
  the new keywords plus type names resolve through
  `oxdock_types` with zero parser dependency. The executor
  now owns sixty-four keys with twenty-five field keys.
- Added one structured field key mirror plus two keyword
  plus four type-name imports in the executor to cover the
  moved block: `verb` for the pipe guard, `LET` plus
  `SLEEP` for the capture recipe and the sleep guard, and
  `PIPE`, `SEMAPHORE`, `PERMIT`, plus `STRING` for the
  exec-argv guards. `FIELD_ARGV`, `FIELD_COMMAND`,
  `FIELD_GOT`, `FIELD_REASON`, and `KEYWORD_RUN` already
  existed. Core keeps its own spellings for the remaining
  constructors. No cross-crate invariant exists because core
  builds these diagnostics only through the re-exported
  constructors. The move orphans `FIELD_ARGV` in core (zero
  remaining uses), so it is removed, and it orphans the
  `KEYWORD_SLEEP`, `PERMIT_TYPE_NAME`, plus
  `SEMAPHORE_TYPE_NAME` imports (zero remaining uses in the
  diagnostics module), so they are removed from the
  `oxdock_parser` import list. `PIPE_TYPE_NAME`,
  `STRING_TYPE_NAME`, `KEYWORD_LET`, `FIELD_VERB`, and
  `FIELD_COMMAND` stay in core for the remaining
  constructors.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `remote, run` guards to `remote, run,
  pipe, and sleep` guards so the new block shares one
  label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all sixty-four owned keys are listed and pairwise
  distinct, and the new `eval_spawn_pipe_sleep_messages_render_at_owner`
  asserts the exact message plus structured fields for every
  one of the eight constructors (verb plus inlined reason
  prefix for the pipe guard via a real `FromUtf8Error`
  sample, chained `reason` text via an owned inner
  diagnostic for both spawn guards, `Debug` argv text for
  the argv spawn guard, empty fields for all three
  parameterless exec-argv guards plus the sleep guard, `got`
  for the element guard). The choke-point audit needs no
  new entry and the fitness test needs no edit, per the
  §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 21 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3195 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.34 Thirteenth migration cut: copy plus symlink guards into oxdock-exec (done, uncommitted)

- Applied the §8.33 review follow-up in the same cut.
  Tightened the `eval_pipe_not_utf8` owner pin from a
  message prefix assertion to exact message equality plus
  an explicit `reason` field assertion against the real
  `FromUtf8Error` sample text, so both structured fields
  and the suffix interpolation are pinned at the owner.
- Moved the six contiguous key plus constructor pairs
  (`copy_failed`, `copy_git_failed`, `copy_no_file_name`,
  `copy_destination_escapes`, `symlink_failed`,
  `symlink_no_file_name`) verbatim from
  `crates/oxdock-core/src/exec/diagnostics.rs` into the
  `crates/oxdock-exec/src/diagnostics.rs` owner, so every
  `super::diagnostics::eval_copy_*` plus
  `super::diagnostics::eval_symlink_*` path for this block
  resolves unchanged through the core re-export. The block
  moves as one contiguous range with byte-identical bodies,
  including the chained-source `.with_source` on
  `eval_symlink_failed` and the `{reason:#}` inline text on
  the passthrough ctors. No retarget was needed:
  `flatten_chain` already resolves in the executor and the
  new keywords resolve through `oxdock_types` with zero
  parser dependency. The executor now owns seventy keys
  with twenty-nine field keys.
- Added two keyword imports plus four structured field key
  mirrors in the executor to cover the moved block
  (`COPY_GIT` plus `SYMLINK`, `from` plus `to` plus `rev`
  plus `path`), matching the core spellings. `KEYWORD_COPY`
  and `FIELD_REASON` already existed. Core keeps its own
  spellings for the remaining constructors. No cross-crate
  invariant exists because core builds these diagnostics
  only through the re-exported constructors. The move
  orphans `FIELD_REV` in core (zero remaining uses), so it
  is removed, and it orphans the `KEYWORD_COPY`,
  `KEYWORD_COPY_GIT`, plus `KEYWORD_SYMLINK` imports (zero
  remaining uses in the diagnostics module), so they are
  removed from the `oxdock_parser` import list.
  `FIELD_FROM`, `FIELD_TO`, and `FIELD_PATH` stay in core
  for the remaining constructors.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `remote, run, pipe, and sleep` guards to
  `remote, run, pipe, sleep, copy, and symlink` guards so
  the new block shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all seventy owned keys are listed and pairwise
  distinct, and the new `eval_copy_symlink_messages_render_at_owner`
  asserts the exact message plus structured fields for every
  one of the six constructors (chained `reason` text via an
  owned inner diagnostic for both transport guards plus the
  escapes guard, `rev` plus `from` plus `to` for the git
  guard, bare outer message plus an explicit `source().is_some()`
  pin for the symlink transport guard per the chain
  contract, `from` alone for the symlink no-file-name
  guard). The choke-point audit needs no new entry and the
  fitness test needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 22 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3196 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.35 Fourteenth migration cut: archive plus unarchive guards into oxdock-exec (done, uncommitted)

- Applied the two §8.34 review follow-ups in the same
  cut. Tightened the `eval_symlink_failed` owner pin from
  a bare `source().is_some()` assertion to a typed
  downcast: `diag.source().expect("chained inner
  diagnostic").downcast_ref::<Diagnostic>().expect("source
  keeps its diagnostic type")` with
  `source.key() == KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG`,
  matching the `eval_call_failed` source-preservation pin.
  Corrected the §8.34 plan prose to state that
  `KEYWORD_COPY` and `FIELD_REASON` already existed,
  dropping the erroneous `FIELD_FROM` claim (`from` was
  newly added in §8.34).
- Moved the twelve contiguous key plus constructor pairs
  (`archive_failed`, `archive_no_file_name`,
  `archive_refuses_symlink_source`,
  `archive_refuses_symlink`, `archive_destination_is_source`,
  `archive_destination_inside_tree`, `unarchive_failed`,
  `unarchive_member_failed`, `unarchive_bad_max_bytes`,
  `unarchive_expansion_cap`, `unarchive_refuses_symlink`,
  `unarchive_restore_mode_failed`) verbatim from
  `crates/oxdock-core/src/exec/diagnostics.rs` into the
  `crates/oxdock-exec/src/diagnostics.rs` owner, so every
  `super::diagnostics::eval_archive_*` plus
  `super::diagnostics::eval_unarchive_*` path for this block
  resolves unchanged through the core re-export. The block
  moves as one contiguous range with byte-identical bodies,
  including the chained-source `.with_source` on the five
  chained-source ctors (`archive_failed`,
  `unarchive_failed`, `unarchive_member_failed`,
  `unarchive_bad_max_bytes`, and
  `unarchive_restore_mode_failed`) plus the owned-`Diagnostic`
  `unarchive_bad_max_bytes` shape. No retarget was needed:
  the new keywords resolve through `oxdock_types` with zero
  parser dependency. The executor now owns eighty-two keys
  with thirty-four field keys.
- Added two keyword imports plus five structured field key
  mirrors in the executor to cover the moved block
  (`ARCHIVE` plus `UNARCHIVE`, `child` plus `display` plus
  `dst` plus `raw` plus `src`), matching the core
  spellings. `FIELD_CAP`, `FIELD_PATH`, `FIELD_REASON`,
  and `FIELD_TARGET` already existed in the executor. Core keeps its own spellings for the remaining
  constructors. No cross-crate invariant exists because core
  builds these diagnostics only through the re-exported
  constructors. The move orphans `FIELD_CAP`,
  `FIELD_CHILD`, `FIELD_DST`, and `FIELD_RAW` in core (zero
  remaining uses), so they are removed, and it orphans the
  `KEYWORD_ARCHIVE` plus `KEYWORD_UNARCHIVE` imports (zero
  remaining uses in the diagnostics module), so they are
  removed from the `oxdock_parser` import list.
  `FIELD_DISPLAY` and `FIELD_SRC` stay in core for the
  remaining constructors.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `remote, run, pipe, sleep, copy, and
  symlink` guards to `remote, run, pipe, sleep, copy,
  symlink, archive, and unarchive` guards so the new block
  shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all eighty-two owned keys are listed and pairwise
  distinct, and the new `eval_archive_unarchive_messages_render_at_owner`
  asserts the exact message plus structured fields for every
  one of the twelve constructors (typed downcast pins on
  all five chained-source ctors, `Debug` quoting pins for
  the symlink-source, child, destination, raw, path, and
  target shapes, `cap` plus `path` for the expansion-cap
  guard, owned-`Diagnostic` consumption for the max-bytes
  guard). The choke-point audit needs no new entry and the
  fitness test needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 23 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3197 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.36 Fifteenth migration cut: workdir plus dir plus listing plus read guards into oxdock-exec (done, uncommitted)

- Applied the two §8.35 review follow-ups in the same
  cut. Added the missing `reason` field assertion
  (`assert_eq!(field(&diag, "reason"), "RUN exec form
  requires at least one argument")`) to all four UNARCHIVE
  chained-source cases (`unarchive_failed`,
  `unarchive_member_failed`, `unarchive_bad_max_bytes`, and
  `unarchive_restore_mode_failed`) so every structured field
  those constructors populate is pinned alongside
  `archive_failed`. Corrected the §8.35 plan prose from
  four to five chained-source ctors in both places,
  naming `archive_failed`, `unarchive_failed`,
  `unarchive_member_failed`, `unarchive_bad_max_bytes`, and
  `unarchive_restore_mode_failed` as the five `.with_source`
  attachers with typed downcast assertions.
- Moved the twelve contiguous key plus constructor pairs
  (`workdir_failed`, `mkdir_resolve_failed`,
  `mkdir_create_failed`, `set_executable_failed`,
  `ls_resolve_failed`, `ls_read_failed`,
  `read_resolve_failed`, `read_open_failed`,
  `read_write_failed`, `read_needs_stdin`,
  `read_line_needs_stdin`, `read_line_not_utf8`) verbatim
  from `crates/oxdock-core/src/exec/diagnostics.rs` into the
  `crates/oxdock-exec/src/diagnostics.rs` owner, so every
  `super::diagnostics::eval_workdir_*`,
  `super::diagnostics::eval_mkdir_*`,
  `super::diagnostics::eval_set_executable_*`,
  `super::diagnostics::eval_ls_*`, and
  `super::diagnostics::eval_read*` path for this block
  resolves unchanged through the core re-export. The block
  moves as one contiguous range with byte-identical bodies,
  including the optional-path `ls_resolve_failed` shape,
  the io-error `read_write_failed` shape, and the chained
  sources throughout. No retarget was needed: the new
  keywords resolve through `oxdock_types` with zero parser
  dependency. The executor now owns ninety-four keys with
  thirty-four field keys.
- Added six keyword imports in the executor to cover the
  moved block (`WORKDIR` plus `MKDIR` plus `SET_EXECUTABLE`
  plus `LS` plus `READ` plus `READ_LINE`), matching the
  core spellings. `KEYWORD_WITH_IO`, `FIELD_PATH`, and
  `FIELD_REASON` already existed. Core keeps its own
  spellings for the remaining constructors. No cross-crate
  invariant exists because core builds these diagnostics
  only through the re-exported constructors. The move
  orphans the `KEYWORD_WORKDIR`, `KEYWORD_MKDIR`,
  `KEYWORD_SET_EXECUTABLE`, `KEYWORD_LS`, `KEYWORD_READ`,
  plus `KEYWORD_READ_LINE` imports (zero remaining uses in
  the diagnostics module), so they are removed from the
  `oxdock_parser` import list. No field const is orphaned:
  `FIELD_PATH` and `FIELD_REASON` stay in core for the
  remaining constructors.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `remote, run, pipe, sleep, copy, symlink,
  archive, and unarchive` guards to `remote, run, pipe,
  sleep, copy, symlink, archive, unarchive, workdir, dir,
  listing, and read` guards so the new block shares one
  label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all ninety-four owned keys are listed and pairwise
  distinct, and the new `eval_workdir_read_messages_render_at_owner`
  asserts the exact message plus structured fields for every
  one of the twelve constructors (typed downcast pins on
  all eight chained-`Diagnostic` sources, io-error downcast
  pin on `read_write_failed` mirroring the
  `read_file_failed` precedent, both `ls_resolve_failed`
  arms to pin the optional `path` key presence plus absence,
  empty fields for both stdin guards, exact message plus
  `reason` field plus chained `FromUtf8Error` source pin for
  the `read_line_not_utf8` guard via a real `FromUtf8Error`
  sample). The choke-point audit needs
  no new entry and the fitness test needs no edit, per the
  §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 24 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3198 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.37 Sixteenth migration cut: write plus append plus remove guards into oxdock-exec (done, uncommitted)

- Moved the sixteen contiguous key plus constructor pairs
  (`write_resolve_failed`, `ensure_parent_failed`,
  `write_file_failed`, `write_needs_stdin`,
  `write_open_failed`, `write_stream_failed`,
  `append_resolve_failed`, `append_failed`,
  `append_needs_stdin`, `append_open_failed`,
  `append_line_resolve_failed`, `remove_failed`,
  `remove_protected`, `remove_missing`,
  `remove_link_changed`, `remove_not_empty_failed`)
  verbatim from `crates/oxdock-core/src/exec/diagnostics.rs`
  into the `crates/oxdock-exec/src/diagnostics.rs` owner, so
  every `super::diagnostics::eval_write_*`,
  `super::diagnostics::eval_ensure_parent_*`,
  `super::diagnostics::eval_append*`, and
  `super::diagnostics::eval_remove*` path for this block
  resolves unchanged through the core re-export. The block
  moves as one contiguous range with byte-identical bodies,
  including the parent-creation `ensure_parent_failed` shape
  shared by three invokers, the keyword-free outer texts, and
  the chained sources throughout. No retarget was needed: the
  new keywords resolve through `oxdock_types` with zero
  parser dependency. The executor now owns one hundred ten
  keys with thirty-four field keys.
- Added four keyword imports in the executor to cover the
  moved block (`WRITE` plus `APPEND` plus `APPEND_LINE` plus
  `REMOVE`), matching the core spellings. `KEYWORD_WITH_IO`,
  `FIELD_PATH`, and `FIELD_REASON` already existed. Core
  keeps its own spellings for the remaining constructors. No
  cross-crate invariant exists because core builds these
  diagnostics only through the re-exported constructors. The
  move orphans the `KEYWORD_WRITE`, `KEYWORD_APPEND`,
  `KEYWORD_APPEND_LINE`, plus `KEYWORD_REMOVE` imports (zero
  remaining uses in the diagnostics module), so they are
  removed from the `oxdock_parser` import list. No field const
  is orphaned: `FIELD_PATH` and `FIELD_REASON` stay in core
  for the remaining constructors.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `remote, run, pipe, sleep, copy, symlink,
  archive, unarchive, workdir, dir, listing, and read` guards
  to `remote, run, pipe, sleep, copy, symlink, archive,
  unarchive, workdir, dir, listing, read, write, append, and
  remove` guards so the new block shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all one hundred ten owned keys are listed and
  pairwise distinct, and the new
  `eval_write_append_remove_messages_render_at_owner` asserts
  the exact message plus structured fields for every one of
  the sixteen constructors (typed downcast pins on all eleven
  chained-`Diagnostic` sources, `reason` field pins on each,
  `source().is_none()` pins on the two stdin guards plus the
  three path-only remove guards, exact message plus `path`
  field on every path-only ctor). The choke-point audit needs
  no new entry and the fitness test needs no edit, per the
  §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 25 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3199 passed 0 failed (one rerun: the
  `oxdock-net-plugin` numeric-service probe flaked once with
  `number stayed free`, then passed alone and in the full
  rerun),
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.38 Seventeenth migration cut: expand plus install plus prompt plus list guards into oxdock-exec (done, uncommitted)

- Moved the twelve contiguous key plus constructor pairs
  (`expand_resolve_failed`, `expand_read_failed`,
  `expand_write_failed`, `expand_needs_stdin`,
  `install_failed`, `prompt_no_answer`,
  `prompt_write_failed`, `prompt_flush_failed`,
  `prompt_read_failed`, `prompt_eof`, `prompt_bind_failed`,
  `list_append_failed`) verbatim from
  `crates/oxdock-core/src/exec/diagnostics.rs` into the
  `crates/oxdock-exec/src/diagnostics.rs` owner, so every
  `super::diagnostics::eval_expand_*`,
  `super::diagnostics::eval_install_*`,
  `super::diagnostics::eval_prompt*`, and
  `super::diagnostics::eval_list_append_*` path for this block
  resolves unchanged through the core re-export. The block
  moves as one contiguous range with byte-identical bodies,
  including the io-error `expand_write_failed` shape, the
  parameterless `expand_needs_stdin` shape, and the owned
  `Diagnostic` `prompt_bind_failed` plus `list_append_failed`
  shapes with chained sources. No retarget was needed: the
  new keywords resolve through `oxdock_types` with zero
  parser dependency. The executor now owns one hundred
  twenty-two keys with thirty-five field keys.
- Added four keyword imports plus one structured field key
  mirror in the executor to cover the moved block (`EXPAND`
  plus `INSTALL` plus `PROMPT` plus `LIST_APPEND`,
  `message`), matching the core spellings. `KEYWORD_WITH_IO`,
  `FIELD_PATH`, `FIELD_REASON`, `FIELD_FROM`, `FIELD_TO`,
  and `FIELD_VAR` already existed. Core keeps its own
  spellings for the remaining constructors. No cross-crate
  invariant exists because core builds these diagnostics
  only through the re-exported constructors. The move orphans
  the `KEYWORD_EXPAND`, `KEYWORD_INSTALL`, plus
  `KEYWORD_PROMPT` imports (zero remaining uses in the
  diagnostics module) and the `FIELD_MESSAGE` const (zero
  remaining uses), so they are removed from the core module.
  `KEYWORD_LIST_APPEND` stays in core for the remaining
  check plus eval constructors.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `remote, run, pipe, sleep, copy, symlink,
  archive, unarchive, workdir, dir, listing, read, write,
  append, and remove` guards to `remote, run, pipe, sleep,
  copy, symlink, archive, unarchive, workdir, dir, listing,
  read, write, append, remove, expand, install, prompt, and
  list` guards so the new block shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all one hundred twenty-two owned keys are listed
  and pairwise distinct, and the new
  `eval_expand_install_prompt_list_messages_render_at_owner`
  asserts the exact message plus structured fields for every
  one of the twelve constructors (typed downcast pins on all
  five chained-`Diagnostic` sources, io-error downcast pins
  on all four io sources mirroring the `read_write_failed`
  precedent, both owned-`Diagnostic` by-value ctors pinned
  with `inner.clone()`, `source().is_none()` pins on the
  parameterless expand guard plus both message-only prompt
  guards, empty fields on the parameterless guard). The
  choke-point audit needs no new entry and the fitness test
  needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 26 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3200 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.39 Eighteenth migration cut: arg plus coercion plus scope plus declaration guards into oxdock-exec (done, uncommitted)

- Moved fourteen key plus constructor pairs in two insertions
  from `crates/oxdock-core/src/exec/diagnostics.rs` into the
  `crates/oxdock-exec/src/diagnostics.rs` owner: the single
  pair island `int_arg_resolve`, plus the thirteen pair
  contiguous block `arg_expand_failed`,
  `coerce_type_mismatch`, `coerce_string_to_pipe`,
  `coerce_pipe_to_string`, `coerce_check_failed`,
  `host_return_failed`, `scope_underflow`, `redeclare_var`,
  `redeclare_const`, `no_var_scope`, `const_mutation`,
  `undeclared_declare`, and `undeclared`. Every
  `super::diagnostics::eval_int_arg_*`,
  `super::diagnostics::eval_arg_expand_*`,
  `super::diagnostics::coerce_*`,
  `super::diagnostics::eval_host_return_*`,
  `super::diagnostics::eval_scope_*`,
  `super::diagnostics::eval_redeclare_*`,
  `super::diagnostics::eval_no_var_*`,
  `super::diagnostics::eval_const_mutation`, and
  `super::diagnostics::eval_undeclared*` path for this block
  resolves unchanged through the core re-export. Both moves
  are byte-identical apart from two sanctioned retargets:
  `&super::Value` to `&Value` in `coerce_type_mismatch` and
  three `oxdock_parser::constants::KEYWORD_CONST` spellings to
  `KEYWORD_CONST` in `redeclare_const` plus `const_mutation`,
  matching the §8.26 `KEYWORD_FUNC` retarget precedent. The
  executor now owns one hundred thirty-six keys with
  thirty-eight field keys. The `eval_bound_arg_expr` pair
  between the two insertions stays in core: it names
  `super::type_binder::BoundExpr`, which the executor cannot
  name without a core dependency, so it moves with the
  binder migration that carries `BoundExpr` into
  `oxdock-binder`, at which point the executor retargets to
  `oxdock_binder::BoundExpr`.
- Added one keyword import plus two type imports plus three
  structured field key mirrors in the executor to cover the
  moved block (`CONST`, `TypeTag`, `render_structural`,
  `ctx` plus `key` plus `what`), matching the core
  spellings. `KEYWORD_LET`, `FIELD_EXPECTED`,
  `FIELD_ACTUAL`, `FIELD_GOT`, and `FIELD_REASON` already
  existed. Core keeps its own spellings for the remaining
  constructors. No cross-crate invariant exists because core
  builds these diagnostics only through the re-exported
  constructors. The move orphans the `FIELD_WHAT` const
  (zero remaining uses), so it is removed from the core
  module. `FIELD_CTX` plus `FIELD_KEY` stay in core for the
  remaining constructors, and `KEYWORD_CONST` stays imported
  in core for its remaining uses.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `remote, run, pipe, sleep, copy, symlink,
  archive, unarchive, workdir, dir, listing, read, write,
  append, remove, expand, install, prompt, and list` guards
  to `remote, run, pipe, sleep, copy, symlink, archive,
  unarchive, workdir, dir, listing, read, write, append,
  remove, expand, install, prompt, list, arg, coercion,
  scope, and declaration` guards so the new block shares one
  label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all one hundred thirty-six owned keys are listed
  and pairwise distinct, and the new
  `eval_arg_coerce_scope_declare_messages_render_at_owner`
  asserts the exact message plus structured fields for every
  one of the fourteen constructors (flattened-chain message
  plus `reason` field pins on the three `flatten_chain`
  by-ref passthrough ctors (`int_arg_resolve`,
  `coerce_check_failed`, `host_return_failed`) alongside the
  by-value leaf passthrough ctor (`arg_expand_failed`),
  `source().is_none()` pins on all fourteen, empty fields on
  the three parameterless ctors, exact `ctx` plus `expected`
  plus `actual` fields on `coerce_type_mismatch` via
  `TypeTag::String` plus `Value::int(0)`). The choke-point
  audit needs no new entry and the fitness test needs no
  edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 27 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3201 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.40 Nineteenth migration cut: list plus template guards into oxdock-exec (done, uncommitted)

- Moved seven key plus constructor pairs from four core
  slices into one contiguous executor block, taking
  `crates/oxdock-core/src/exec/diagnostics.rs` into the
  `crates/oxdock-exec/src/diagnostics.rs` owner: the three
  pair list block (`list_not_list`, `list_value_not_list`,
  `list_element_failed`) plus four single template singles
  (`template_missing_key`, `template_empty_placeholder`,
  `template_empty_env`, `template_placeholder_miss`). Every
  `super::diagnostics::eval_list_*` (except the already owned
  `eval_list_append_failed`) and the four moved
  `super::diagnostics::eval_template_*` paths resolve
  unchanged through the core re-export. All four slices are
  byte-identical with zero retargets: the new names resolve
  through `oxdock_types` (`LIST_TYPE_NAME`) with zero parser
  dependency. The executor now owns one hundred forty-three
  keys with thirty-nine field keys. Four template-adjacent
  pairs stay in core across three blocker categories, each
  with a documented reason:
  `const_arg_bare_sigil` plus `template_bare_sigil` name
  `oxdock_parser::template::bare_sigil_error`, which the
  parser itself uses, so moving it is a parser-internals
  decision out of scope for diagnostics cuts;
  `template_invalid_key` shares the private
  `invalid_placeholder_key_message` helper with the static
  `check_invalid_placeholder_key` twin, so it moves jointly
  with the check diagnostics to the binder (moving the
  helper to the executor now would strand the future binder
  move, since the binder cannot depend on the executor);
  `template_unbound_site` names
  `super::type_binder::ScopeViewId`, so it moves with the
  binder migration that carries scope views into
  `oxdock-binder`, at which point the executor retargets to
  `oxdock_binder::ScopeViewId`. The four clean template
  singles move now around those blockers rather than
  stranding movable diagnostics behind them.
- Added one type-name import plus one structured field key
  mirror in the executor to cover the moved block
  (`LIST_TYPE_NAME`, `suggestion`), matching the core
  spellings. `KEYWORD_LIST_APPEND`, `FIELD_KEY`,
  `FIELD_ACTUAL`, and `FIELD_REASON` already existed. Core
  keeps its own spellings for the remaining constructors. No
  cross-crate invariant exists because core builds these
  diagnostics only through the re-exported constructors. The
  move orphans the `FIELD_SUGGESTION` const (zero remaining
  uses), so it is removed from the core module.
  `LIST_TYPE_NAME` stays imported in core for its remaining
  uses.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `prompt, list, arg, coercion, scope, and
  declaration` guards to `prompt, list, template, arg,
  coercion, scope, and declaration` guards so the new block
  shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all one hundred forty-three owned keys are listed
  and pairwise distinct, and the new
  `eval_list_template_messages_render_at_owner` asserts the
  exact message plus structured fields for every one of the
  seven constructors (both `template_missing_key` arms to pin
  the `suggestion` field plus `env:` hint wording each way,
  flattened-chain message plus `reason` field pin on
  `list_element_failed`, verbatim message plus `reason` field
  pin on `template_placeholder_miss`, `source().is_none()`
  pins on all seven, empty fields on both parameterless
  ctors). The choke-point audit needs no new entry and the
  fitness test needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 28 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3202 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.41 Twentieth migration cut: pipe plus pump guards into oxdock-exec (done, uncommitted)

- Moved nineteen key plus constructor pairs from two core
  slices in `crates/oxdock-core/src/exec/diagnostics.rs` into
  one contiguous block in the
  `crates/oxdock-exec/src/diagnostics.rs` owner: the nineteen
  constructor contiguous block (eighteen inline
  key-constructor pairs plus `pump_downstream_closed`)
  `pipe_read_failed`,
  `pipe_create_failed`, `pipe_spawn_failed`,
  `pipe_reader_lock_poisoned`, `pipe_writer_lock_poisoned`,
  `pump_not_utf8`, `pump_writer_lock_poisoned`,
  `pump_write_failed`, `pump_downstream_closed`,
  `pump_spill_drain_failed`, `pump_spill_failed`,
  `pipe_handle_spent`, `pipe_needs_pipe`,
  `pipe_close_needs_script`, `assert_lock_poisoned`,
  `pipe_chunk_read_failed`, `pipe_input_not_utf8`,
  `pipe_spill_failed`, and `pipe_write_failed`, alongside the
  remotely declared `KEY_STD_PUMP_DOWNSTREAM_CLOSED` const
  that `pump_downstream_closed` names. Every
  `super::diagnostics::std_pipe_*`,
  `super::diagnostics::std_pump_*`, and
  `super::diagnostics::std_assert_*` path for this block
  resolves unchanged through the core re-export, including
  the two `args.rs` pump-loop guards that reference the key
  through `args_diag::KEY_STD_PUMP_DOWNSTREAM_CLOSED`. The
  moves are byte-identical with zero retargets: the new
  names resolve through `oxdock_types` (`PIPE_TYPE_NAME`)
  with zero parser dependency. The executor now owns one
  hundred sixty-two keys with forty-one field keys.
- Added two structured field key mirrors in the executor to
  cover the moved block (`func` plus `lock`), matching the
  core spellings. `PIPE_TYPE_NAME`, `KEYWORD_LET`,
  `FIELD_ACTUAL`, and `FIELD_REASON` already existed. Core
  keeps its own spellings for the remaining constructors. No
  cross-crate invariant exists because core builds these
  diagnostics only through the re-exported constructors. The
  move orphans the `FIELD_LOCK` const (zero remaining uses),
  so it is removed from the core module. `FIELD_FUNC` stays
  in core for the remaining constructors.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `prompt, list, template, arg, coercion,
  scope, and declaration` guards to `prompt, list, template,
  arg, coercion, scope, declaration, std pipe, and pump` guards
  so the new block shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all one hundred sixty-two owned keys are listed
  and pairwise distinct, and the new
  `std_pipe_pump_messages_render_at_owner` asserts the exact
  message plus structured fields for every one of the
  nineteen constructors (flattened-chain message plus
  `reason` field pins on the two `flatten_chain` by-ref
  ctors, `source().is_none()` pins on all nineteen since
  every input rides inlined as text with no chained source,
  empty fields on the five parameterless ctors). The
  choke-point audit needs no new entry and the fitness test
  needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 29 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3203 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.42 Twenty-first migration cut: compare plus lookup plus path plus task-cap guards into oxdock-exec (done, uncommitted)

- Moved eighteen key plus constructor pairs from one
  contiguous core slice in
  `crates/oxdock-core/src/exec/diagnostics.rs` into one
  contiguous block in the
  `crates/oxdock-exec/src/diagnostics.rs` owner:
  `compare_equality_shape`, `ordering_needs_numeric`,
  `unstaged_int_boundary`, `undefined_var`, `key_not_found`,
  `invalid_array_index`, `index_out_of_bounds`,
  `traverse_scalar`, `path_type_needs_arg`,
  `path_type_needs_string`, `is_exec_needs_arg`,
  `is_exec_needs_string`, `path_writable_needs_arg`,
  `path_writable_needs_string`, `path_resolve_failed`,
  `workdir_resolve_failed`, `scratch_materialize_failed`,
  and `task_cap_exceeded`. Every
  `super::diagnostics::eval_compare_*`,
  `super::diagnostics::eval_ordering_*`,
  `super::diagnostics::eval_unstaged_*`,
  `super::diagnostics::eval_undefined_*`,
  `super::diagnostics::eval_key_*`,
  `super::diagnostics::eval_invalid_*`,
  `super::diagnostics::eval_index_*`,
  `super::diagnostics::eval_traverse_*`,
  `super::diagnostics::eval_path_*`,
  `super::diagnostics::eval_is_exec_*`,
  `super::diagnostics::eval_workdir_resolve_*`,
  `super::diagnostics::eval_scratch_*`, and
  `super::diagnostics::eval_task_*` path for this block
  resolves unchanged through the core re-export. The moves
  are byte-identical except one sanctioned retarget:
  `ordering_needs_numeric` takes `&Value` from
  `oxdock_types` instead of `&super::Value`, per the §8.39
  `coerce_type_mismatch` precedent, with zero parser
  dependency. The executor now owns one hundred eighty keys
  with forty-four field keys.
- Added one intra-crate import plus three structured field
  key mirrors in the executor to cover the moved block
  (`FUNC_IS_EXEC`, `FUNC_PATH_TYPE`, `FUNC_PATH_WRITABLE`
  from `super::function_names`; `left`, `right`, `index`),
  matching the core spellings. `FIELD_GOT`, `FIELD_NAME`,
  `FIELD_KEY`, `FIELD_PATH`, `FIELD_REASON`, and
  `FIELD_MAX` already existed. Core keeps its own
  spellings for the remaining constructors. No
  cross-crate invariant exists because core builds these
  diagnostics only through the re-exported constructors.
  The move orphans three `FUNC_*` names in the core
  `super::function_names` import (zero remaining uses), so
  `FUNC_IS_EXEC`, `FUNC_PATH_TYPE`, and
  `FUNC_PATH_WRITABLE` are removed from that import while
  the remaining names stay for their constructors. No
  field const orphans: `FIELD_LEFT`, `FIELD_RIGHT`, and
  `FIELD_INDEX` each keep remaining core uses.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `declaration, std pipe, and pump` guards
  to `declaration, std pipe, and pump, compare, lookup,
  path, and task-cap` guards so the new block
  shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all one hundred eighty owned keys are listed and
  pairwise distinct, and the new
  `eval_compare_lookup_path_taskcap_messages_render_at_owner`
  asserts the exact message plus structured fields for
  every one of the eighteen constructors (flattened-chain
  message plus `reason` field pins on the three
  `flatten_chain` by-ref ctors, verbatim message plus
  `reason` field pin on `scratch_materialize_failed`,
  `source().is_none()` pins on all eighteen since every
  input rides inlined as text with no chained source,
  empty fields on the six parameterless ctors, exact
  `left` plus `right` `Debug` fields on
  `ordering_needs_numeric` via `Value::int(0)` plus
  `Value::int(1)`). The choke-point audit needs no new
  entry and the fitness test needs no edit, per the §8.25
  precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 30 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3204 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.43 Twenty-second migration cut: live-pipe plus async plus task plus await guards into oxdock-exec (done, uncommitted)

- Moved eleven key plus constructor pairs from one
  contiguous core slice in
  `crates/oxdock-core/src/exec/diagnostics.rs` into one
  contiguous block in the
  `crates/oxdock-exec/src/diagnostics.rs` owner:
  `with_io_tty_live_pipe`, `write_live_pipe`,
  `async_entry_unavailable`, `task_var_undefined`,
  `task_not_handle`, `task_not_found`, `await_cancelled`,
  `await_member_not_handle`, `await_timeout`,
  `await_exit_status`, and `await_fell_off`. Every
  `super::diagnostics::eval_with_io_tty_live_pipe`,
  `super::diagnostics::eval_write_live_pipe`,
  `super::diagnostics::eval_async_*`,
  `super::diagnostics::eval_task_*`, and
  `super::diagnostics::eval_await_*` path for this block
  resolves unchanged through the core re-export. The moves
  are byte-identical except one sanctioned path
  normalization: `await_exit_status` names
  `crate::exit::exit_status_code` plus
  `crate::exit::describe_exit_status`, matching the §8.32
  `eval_run_*_exit_status` spelling through the local
  `crate::exit` module in the executor that core reaches
  through its `pub(crate) use oxdock_exec::exit` re-export,
  per the §8.23 exit migration; the new names otherwise
  resolve through `oxdock_types` with zero parser
  dependency. The executor now owns one hundred ninety-one
  keys with
  forty-nine field keys.
- Added three keyword imports plus five structured field
  key mirrors in the executor to cover the moved block
  (`KEYWORD_ASYNC`, `KEYWORD_AWAIT`, `KEYWORD_RETURN`;
  `keyword`, `label`, `out`, `stream`, `task`), matching
  the core spellings. `KEYWORD_TIMEOUT`,
  `KEYWORD_WITH_IO`, `FIELD_VAR`, `FIELD_GOT`,
  `FIELD_CODE`, and `FIELD_STATUS` already existed. Core
  keeps its own spellings for the remaining constructors.
  No cross-crate invariant exists because core builds these
  diagnostics only through the re-exported constructors.
  The move orphans two field consts in core (zero remaining
  uses), so `FIELD_LABEL` and `FIELD_OUT` are removed from
  the core module, while `FIELD_STREAM`, `FIELD_KEYWORD`,
  and `FIELD_TASK` stay for their remaining constructors.
  The move also orphans `KEYWORD_TIMEOUT` in the core
  `oxdock_parser` keyword import (zero remaining uses), so
  it is removed from that import while the remaining names
  stay for their constructors. `KEYWORD_ASYNC`,
  `KEYWORD_AWAIT`, and `KEYWORD_RETURN` stay imported in
  core for their remaining uses.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `task-cap` guards to `task-cap guards,
  live-pipe, async, task, and await` guards so the new
  block shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all one hundred ninety-one owned keys are listed
  and pairwise distinct, and the new
  `eval_live_pipe_async_task_await_messages_render_at_owner`
  asserts the exact message plus structured fields for
  every one of the eleven constructors (exact
  `keyword` plus `out` plus `task` fields on
  `await_fell_off`, `code` field pin on `await_exit_status`
  via `oxdock_sys_test_utils::exit_status_from_code(1)`,
  `source().is_none()` pins on all eleven since every
  input rides inlined as text with no chained source,
  empty fields on the single parameterless ctor), plus a
  Unix-only
  `eval_await_exit_status_signal_rides_status_field_at_owner`
  pinning the `status` field branch via
  `ExitStatusExt::from_raw(9)` with no `code` field. The
  choke-point audit needs no new entry and the fitness test
  needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 32 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3206 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.44 Twenty-third migration cut: assertion guards into oxdock-exec (done, uncommitted)

- Moved twenty-two key plus constructor pairs from one
  contiguous core slice in
  `crates/oxdock-core/src/exec/diagnostics.rs` into one
  contiguous block in the
  `crates/oxdock-exec/src/diagnostics.rs` owner: the full
  `ASSERT` family from `assert_stdin_overflow` through
  `assert_contains_pipe_mismatch` (stdin and stdout buffer
  overflow, missing exact capture, hash mismatch and match,
  hash needs string, stream mismatch and unexpected equal,
  stderr unsupported, missing expected value, value
  mismatch and unexpected equal, pipe mismatch and
  unexpected equal, and the six `ASSERT_CONTAINS` shapes).
  Every `super::diagnostics::eval_assert_*` path for this
  block resolves unchanged through the core re-export. The
  moves are byte-identical except nine sanctioned
  retargets: the seven `&super::Value` parameters (plus two
  `Option<&super::Value>` parameters) become `&Value` and
  `Option<&Value>` from `oxdock_types`, per the §8.39
  `coerce_type_mismatch` precedent, with zero parser
  dependency. The executor now owns two hundred thirteen
  keys with fifty-four field keys.
- Added one keyword import plus five structured field key
  mirrors in the executor to cover the moved block
  (`KEYWORD_ASSERT_CONTAINS`; `computed`, `emitted`,
  `hay`, `needle`, `sha`), matching the core spellings.
  `FIELD_VERB`, `FIELD_EXPECTED`, and `FIELD_ACTUAL`
  already existed. Core keeps its own spellings for the
  remaining constructors. No cross-crate invariant exists
  because core builds these diagnostics only through the
  re-exported constructors. The move orphans five field
  consts in core (zero remaining uses), so `FIELD_COMPUTED`,
  `FIELD_EMITTED`, `FIELD_HAY`, `FIELD_NEEDLE`, and
  `FIELD_SHA` are removed from the core module. The move
  also orphans `KEYWORD_ASSERT_CONTAINS` in the core
  `oxdock_parser` keyword import (zero remaining uses) and
  `FIELD_VERB` in the core field table (this block was its
  sole user), so both are removed. No other orphans.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `await guards, the keyed` to `await guards,
  assertion guards, the keyed` so the new block shares one
  label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all two hundred thirteen owned keys are listed
  and pairwise distinct, and the new
  `eval_assert_messages_render_at_owner` asserts the exact
  message plus structured fields for every one of the
  twenty-two constructors (exact `Debug` field pins via
  `Value::int(0)` plus `Value::int(1)` on the seven
  `Value`-carrying ctors, raw-text field pins beside
  `Debug` message pins on the mixed-shape ctors,
  `trim_end` pin on `contains_emitted_mismatch` via a
  padded input, `ASSERT_CONTAINS` keyword pin on
  `stderr_unsupported`, `source().is_none()` pins on all
  twenty-two since every input rides inlined as text with
  no chained source). The choke-point audit needs no new
  entry and the fitness test needs no edit, per the §8.25
  precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 33 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3207 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean. Two unrelated environment flakes appeared during
  gating (`oxdock-net-plugin` numeric-service port probe
  `number stayed free`, `oxdock-fs` snapshot anchor race)
  and both passed alone plus on the full rerun, per the
  established flake precedent.

### 8.45 Twenty-fourth migration cut: math plus with-io plus stdin plus flow plus capture guards into oxdock-exec (done, uncommitted)

- Moved thirty-four keys and thirty-five constructors
  from two core slices into one contiguous block in the
  `crates/oxdock-exec/src/diagnostics.rs` owner: the
  thirty-two pair contiguous block from
  `math_stack_underflow` through `capture_not_utf8` (math
  stack and arithmetic errors, dispatch fallback, stream
  and pipe-assertion read failures, the five `WITH_IO`
  geometry shapes, pipe handle mismatch, snapshot context,
  async exit status, flow across remote, stdin lock and
  read failures, break and continue outside loops, capture
  flow and return escapes, block and async boundary
  crossings, capture over stdout pipes, and the chained
  non-UTF-8 capture failure) alongside the two remotely
  declared key consts `KEY_EVAL_ASYNC_CANCELLED` and
  `KEY_EVAL_ASYNC_THREAD_PANICKED` that
  `async_cancelled` and `async_thread_panicked` name.
  `dispatch_failed` carries no key of its own: it
  delegates to `dispatch_fallback`, so both ctors share
  `KEY_DSL_EVAL_DISPATCH_FAILED`. Every
  `super::diagnostics::eval_math_*`,
  `super::diagnostics::eval_arith_*`,
  `super::diagnostics::eval_float_*`,
  `super::diagnostics::eval_non_finite_*`,
  `super::diagnostics::eval_neg_*`,
  `super::diagnostics::eval_condition_*`,
  `super::diagnostics::eval_expected_*`,
  `super::diagnostics::eval_dispatch_*`,
  `super::diagnostics::eval_stream_*`,
  `super::diagnostics::eval_pipe_assertion_*`,
  `super::diagnostics::eval_with_io_*`,
  `super::diagnostics::eval_pipe_handle_*`,
  `super::diagnostics::eval_run_snapshot_*`,
  `super::diagnostics::eval_async_*`,
  `super::diagnostics::eval_flow_*`,
  `super::diagnostics::eval_stdin_*`,
  `super::diagnostics::eval_break_*`,
  `super::diagnostics::eval_continue_*`,
  `super::diagnostics::eval_capture_*`, and
  `super::diagnostics::eval_block_*` path for this block
  resolves unchanged through the core re-export. The moves
  are byte-identical except seven sanctioned retargets:
  five `&super::Value` parameters become `&Value` from
  `oxdock_types`, per the §8.39 `coerce_type_mismatch`
  precedent, and two `super::exit::` paths become
  `crate::exit::`, matching the §8.43 normalization, with
  zero parser dependency. The executor now owns two
  hundred forty-seven keys with fifty-seven field keys. The
  remotely declared `KEY_EVAL_CLOSURE_MISSING` and
  `KEY_EVAL_TEMPLATE_INVALID_KEY` consts stay in core:
  their ctors live outside this block.
- Added two keyword imports plus three structured field
  key mirrors in the executor to cover the moved block
  (`KEYWORD_BREAK`, `KEYWORD_CONTINUE`; `count`, `detail`,
  `snapshot`), matching the core spellings. `FIELD_FLOW`
  already existed. Core keeps its own spellings for the
  remaining constructors. No cross-crate invariant exists
  because core builds these diagnostics only through the
  re-exported constructors. The move orphans two field
  consts in core (zero remaining non-test uses), so
  `FIELD_DETAIL` and `FIELD_SNAPSHOT` are removed from the
  core module, while `FIELD_FLOW` stays for its remaining
  constructors. The wider block also orphans
  `KEYWORD_RUN` and `KEYWORD_WITH_IO` in the core
  `oxdock_parser` keyword import plus `FIELD_CODE`,
  `FIELD_KEYWORD`, `FIELD_STATUS`, and `FIELD_STREAM` in
  the core field table (zero remaining non-test uses), so
  all six are removed. Core message and step tests that
  pinned those field spellings now use the string
  literals directly. No other orphans.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `assertion guards, the keyed` to
  `assertion guards, math, with-io, stdin, flow, and
  capture guards, the keyed` so the new block shares one
  label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all two hundred forty-seven owned keys are
  listed and pairwise distinct, and the new
  `eval_math_flow_capture_messages_render_at_owner`
  asserts the exact message plus structured fields for
  every one of the thirty-five constructors (flattened-chain
  message plus `reason` field pins on the two
  `flatten_chain` by-ref ctors, verbatim message plus
  `reason` field pins on `dispatch_fallback`,
  `stream_write_failed`, and `async_thread_panicked`, typed
  source downcast pin on `capture_not_utf8` to the inner
  diagnostic key with the `reason` field carrying the same
  text,
  `source().is_none()` pins on the other thirty-four,
  empty fields on the ten parameterless ctors, both
  `async_exit_status` task arms plus the `status`-absence
  pin on the numeric arm, both `stdin_read_failed` verb
  arms with the `func`-absence pin on the bare arm, exact
  `Debug` field pins via `Value::int(0)` plus
  `Value::int(1)`), plus a Unix-only
  `eval_async_exit_status_signal_rides_status_field_at_owner`
  pinning the `status` field branch with no `code` field.
  The choke-point audit needs no new entry and the fitness
  test needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 35 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3209 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.46 Twenty-fifth migration cut: for-loop plus std type guards into oxdock-exec (done, uncommitted)

- Moved forty-four key plus constructor pairs from one
  contiguous core slice in
  `crates/oxdock-core/src/exec/diagnostics.rs` into one
  contiguous block in the
  `crates/oxdock-exec/src/diagnostics.rs` owner: the three
  `FOR` guards (`for_needs_key_value`,
  `for_map_key_type`, `for_needs_list_or_map`) plus the
  forty-one pair std run from `unknown_type` through
  `float_bad_type` (unknown types, `CONTAINS` and `LEN`
  shapes, `IS_TERMINAL`, semaphore bounds, `BOOL`
  coercion, `PATH_BASE` and `PATH_REL` failures,
  `SHELL_SPLIT_ARGS` failures, the `PARSE_ARGS` family,
  `PARSE_FLAGS` and `PARSE_POSITIONALS` arities,
  `PARSE_BYTE_COUNT` shapes, and the `INT` and `FLOAT`
  conversion failures). Every `super::diagnostics::eval_for_*`
  and `super::diagnostics::std_*` path for this block
  resolves unchanged through the core re-export. The moves
  are byte-identical except five sanctioned retargets:
  five `&super::Value` parameters become `&Value` from
  `oxdock_types`, per the §8.39 `coerce_type_mismatch`
  precedent, with zero parser dependency. The executor now
  owns two hundred ninety-one keys with sixty field keys.
- Added two leaf-crate dependencies to the executor
  (`shell-words` plus `lexopt`, both pre-existing
  workspace dependencies) because two moved constructors
  name third-party error types in their signatures:
  `std_shell_split_failed` takes
  `&shell_words::ParseError` and `std_parse_args_lex_error`
  takes `&lexopt::Error`, each rendered via `Display` with
  no parser involvement. Added fourteen function-name
  imports, two keyword imports, four type-name imports,
  and three structured field key mirrors in the executor
  to cover the moved block (`FUNC_BOOL`,
  `FUNC_CONTAINS`, `FUNC_FLOAT`, `FUNC_INT`,
  `FUNC_IS_TERMINAL`, `FUNC_LEN`, `FUNC_PARSE_ARGS`,
  `FUNC_PARSE_BYTE_COUNT`, `FUNC_PARSE_FLAGS`,
  `FUNC_PARSE_POSITIONALS`, `FUNC_PATH_BASE`,
  `FUNC_PATH_REL`, `FUNC_SEMAPHORE_NEW`,
  `FUNC_SHELL_SPLIT_ARGS`; `KEYWORD_FOR`, `KEYWORD_TYPE`;
  `BOOL_TYPE_NAME`, `FLOAT_TYPE_NAME`, `INT_TYPE_NAME`,
  `MAP_TYPE_NAME`; `field`, `flag`, `found`), matching
  the core spellings. `FIELD_ACTUAL`, `FIELD_GOT`, and
  the remaining names already existed. A fourth field
  mirror (`FIELD_TYPE`) proved unnecessary: the only two
  mentions in the block are doc prose, so it was added
  then removed before the cut landed. Core keeps its own
  spellings for the remaining constructors. No
  cross-crate invariant exists because core builds these
  diagnostics only through the re-exported constructors.
  The move orphans two field consts in core (zero
  remaining uses), so `FIELD_FLAG` and `FIELD_FOUND` are
  removed from the core module, while `FIELD_FIELD`,
  `FIELD_TYPE`, `KEYWORD_TYPE`, and `MAP_TYPE_NAME` stay
  for their remaining constructors. The move also orphans
  `KEYWORD_FOR` in the core `oxdock_parser` keyword
  import plus fourteen names in the core
  `super::function_names` import (zero remaining uses), so
  all fifteen are removed; an over-broad first trim also
  dropped `FUNC_PARSE_DURATION`, which a remaining core
  constructor still names, so it was restored after the
  compiler pointed at the exact line. No other orphans.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `capture guards, the keyed` to
  `capture guards, for-loop and std type guards, the
  keyed` so the new block shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all two hundred ninety-one owned keys are
  listed and pairwise distinct, and the new
  `eval_for_std_type_messages_render_at_owner` asserts the
  exact message plus structured fields for every one of
  the forty-four constructors (flattened-chain message
  plus `reason` field pins on the four `flatten_chain`
  by-ref ctors, live third-party error values in both
  lexer-failure ctors via `shell_words::split` on an
  unclosed quote and `lexopt::Error::UnexpectedOption`,
  exact `Debug` field pins via `Value::int(0)`,
  `f64::INFINITY` rendering as `inf`, both
  `duplicate_flag` and both `missing_flag` alias arms,
  `source().is_none()` pins on all forty-four since every
  input rides inlined as text with no chained source,
  empty fields on the three parameterless ctors). The
  choke-point audit needs no new entry and the fitness
  test needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 36 passed, integration
  1 passed), `cargo test -p oxdock-core --lib` 851 passed 0
  failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3210 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features -D warnings`
  clean, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
  clean.

### 8.47 Flake fix: patient port retake in `numeric_service_names_never_touch_the_host` (done, uncommitted)

- `crates/plugins/oxdock-net-plugin/tests/integration/net.rs`:
  after `drop(held)` the test retried the port retake fifty
  times with no sleep. Under full-workspace parallel load
  the OS can re-deal the just-freed number to another
  test's ephemeral bind, so every microsecond retry loses
  to a holder that keeps the number for its whole test
  body, failing the run with `number stayed free` (seen
  twice in a row on workspace runs, never alone). The
  retake now retries for up to ten seconds with twenty
  millisecond sleeps. A genuine plugin theft still fails
  every attempt, and the earlier asserts (pre-run mapping
  failure, zero inbound connections) already prove the
  isolation property; the patient retake only proves the
  run left no trace. No production code touched.
- Verified: the probe passes alone three times in a row,
  then `cargo test --workspace --tests --no-fail-fast`
  green 3210 passed 0 failed on two consecutive full runs,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.

### 8.48 Twenty-sixth migration cut: std codec, load, and text guards into oxdock-exec (done, uncommitted)

- Moved forty key plus constructor pairs from one
  contiguous core slice in
  `crates/oxdock-core/src/exec/diagnostics.rs` into one
  contiguous block in the
  `crates/oxdock-exec/src/diagnostics.rs` owner: the forty
  pair std run from `format_byte_count_negative` through
  `pipe_needs_step_io` (byte and duration formatting,
  `PARSE_DURATION` range, `TO_JSON` encoding, `BASE64`
  encode and decode, `LOAD_TOML` plus `PARSE_TOML` plus
  `TOML` parse errors, `LOAD_JSON` plus `PARSE_JSON` plus
  `JSON` parse errors, `GLOB` guards, `HAS_KEY`,
  `MAP_SET` and `MERGE_MAPS` guards, the `TEXT_*` family,
  and `pipe_needs_step_io`). The five template-adjacent
  ctors immediately ahead of the block stay in core around
  their documented blockers: `bound_arg_expr` names
  `BoundExpr`, `const_arg_bare_sigil` plus
  `template_bare_sigil` name the parser-owned
  `bare_sigil_error`, `template_invalid_key` shares its
  helper with the static check twin, and
  `template_unbound_site` names `ScopeViewId`. Every
  `super::diagnostics::std_*` path for this block resolves
  unchanged through the core re-export. The move is
  byte-identical with zero retargets: the block names no
  `super::` item and no parser item. The executor now owns
  three hundred thirty-one keys with sixty-two field keys.
- Added four leaf-crate dependencies to the executor
  (`base64`, `regex`, `serde_json`, plus `toml`, all
  pre-existing workspace dependencies) because moved
  constructors name third-party error types in their
  signatures: `std_to_json_encode_failed` and
  `std_json_parse_failed` take `&serde_json::Error`,
  `std_base64_decode_failed` takes
  `&base64::DecodeError`, `std_toml_parse_failed` takes
  `&toml::de::Error`, and `std_text_invalid_pattern`
  takes `&regex::Error`, each rendered via `Display`
  with no parser involvement. Three more moved signatures
  name only standard-library error types
  (`std::str::Utf8Error`, `std::io::Error`), so no new
  dependency. Added fourteen function-name imports and
  two structured field key mirrors in the executor to
  cover the moved block (`FUNC_BASE64_DECODE`,
  `FUNC_BASE64_ENCODE`, `FUNC_FORMAT_BYTE_COUNT`,
  `FUNC_FORMAT_DURATION`, `FUNC_GLOB`, `FUNC_HAS_KEY`,
  `FUNC_LOAD_JSON`, `FUNC_LOAD_TOML`, `FUNC_MAP_SET`,
  `FUNC_MERGE_MAPS`, `FUNC_PARSE_DURATION`,
  `FUNC_PARSE_JSON`, `FUNC_PARSE_TOML`, `FUNC_TO_JSON`;
  `input`, `pattern`), matching the core spellings. A
  mid-cut draft also added `col`, `expr`, `line`, and
  `unit` mirrors for the deferred ctors ahead of the
  block, then removed them: they belong to the deferred
  islands, not this cut. Core keeps its own spellings for
  the remaining constructors. No cross-crate invariant
  exists because core builds these diagnostics only
  through the re-exported constructors. The move orphans
  the whole core `super::function_names` import (all
  fourteen names, zero remaining uses), so the import is
  removed entirely, plus six field consts (`from`,
  `func`, `index`, `input`, `pattern`, `to`) and four
  type-name imports (`BOOL`, `FLOAT`, `INT`, `STRING`)
  with zero remaining uses. `FIELD_LINE`, `FIELD_UNIT`,
  `FIELD_COL`, `FIELD_EXPR`, and the parser keyword
  imports stay for the deferred ctors and remaining
  constructors. No other orphans.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `for-loop and std type guards, the keyed`
  to `for-loop, std type, serialization, load, and text
  guards, the keyed` so the new block shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all three hundred thirty-one owned keys are
  listed and pairwise distinct, and the new
  `eval_std_codec_load_text_messages_render_at_owner`
  asserts the exact message plus structured fields for
  every one of the forty constructors (flattened-chain
  message plus `reason` field pins on the five
  `flatten_chain` by-ref ctors, live error values across
  all eight non-`Diagnostic` error ctors (six distinct
  third-party and stdlib error types) via
  `serde_json::from_str` on bad JSON, direct
  `base64::DecodeError::InvalidByte`, `toml::from_str`
  on a truncated document, `String::from_utf8` on an
  invalid byte for both UTF-8 ctors, `std::io::Error::other`,
  and a runtime-built `regex::Regex` failure on an open
  class (pattern through a `String` so no literal trips
  the invalid-regex lint), verbatim-message pins on the
  two bare-propagation ctors (`glob_resolve_failed`,
  `glob_list_failed`), `source().is_none()` pins on all
  forty since every input rides inlined as text with no
  chained source, empty fields on the seven parameterless
  ctors). The choke-point audit needs no new entry and
  the fitness test needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 37 passed,
  integration 1 passed), `cargo test -p oxdock-core --lib`
  851 passed 0 failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3211 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.

### 8.49 Twenty-seventh migration cut: json handle guards into oxdock-exec (done, uncommitted)

- Moved four key plus constructor pairs from one
  contiguous core slice in
  `crates/oxdock-core/src/exec/diagnostics.rs` into one
  contiguous block in the
  `crates/oxdock-exec/src/diagnostics.rs` owner: the four
  pair json run from `handle_needs_object` through
  `handle_encode_needs_handle` (`HANDLE` typed JSON
  decode shape guards plus the typed encode refusal).
  Every `super::diagnostics::json_handle_*` path for this
  block resolves unchanged through the core re-export.
  The move is byte-identical with zero retargets: the
  block names no `super::` item and no parser item. The
  executor now owns three hundred thirty-five keys with
  sixty-two field keys. No new dependency: `serde_json`
  is already an executor dependency, and the only other
  operand types are `&str` plus unit. Added one type-name
  import in the executor to cover the moved block
  (`HANDLE_TYPE_NAME`), matching the core spelling.
  `FIELD_GOT` and `FIELD_ACTUAL` already existed. Core
  keeps its own spellings for the remaining constructors.
  No cross-crate invariant exists because core builds
  these diagnostics only through the re-exported
  constructors. No orphans: `HANDLE_TYPE_NAME`,
  `FIELD_GOT`, and `FIELD_ACTUAL` all keep remaining
  uses in core. Call sites confirm ownership: all four
  ctors are built only from `args.rs` runtime arg
  decoding, while the two import ctors immediately after
  the block (`not_in_closure`, `export_type_mismatch`)
  are built only from the binder-owned `static_check.rs`
  and `closure.rs`, so they stay in core and move with
  the binder migration (the binder cannot depend on the
  executor), alongside the deferred template islands and
  the eighty-eight pair static `check` run that follows.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `serialization, load, and text guards,
  the keyed` to `serialization, load, text, and json
  handle guards, the keyed` so the new block shares one
  label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all three hundred thirty-five owned keys are
  listed and pairwise distinct, and the new
  `eval_json_handle_messages_render_at_owner` asserts the
  exact message plus structured fields for every one of
  the four constructors (live `serde_json::Value` built
  via `from_str` on `42` with `Display` rendering in both
  the message and the `got` field, `source().is_none()`
  pins on all four since every input rides inlined as
  text with no chained source, empty fields on the two
  parameterless ctors). The choke-point audit needs no
  new entry and the fitness test needs no edit, per the
  §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 38 passed,
  integration 1 passed), `cargo test -p oxdock-core --lib`
  851 passed 0 failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3212 passed 0 failed on two consecutive full runs
  (a first workspace run failed the timing-sensitive
  `background_killed_when_unrelated_step_fails` with
  `late.txt` present while the suite wall time ran 34.96s
  against 7.94s unloaded: the 30s background sleeper
  outlived Drop teardown under parallel-load stall, a
  process-timing artifact outside this byte-identical
  ctor move, green alone and on both full reruns),
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.

### 8.50 Twenty-eighth migration cut: func registry guards into oxdock-exec (done, uncommitted)

- Moved nine key plus constructor pairs from three core
  slices in `crates/oxdock-core/src/exec/diagnostics.rs`
  into one contiguous block in the
  `crates/oxdock-exec/src/diagnostics.rs` owner: the two
  import-region singles (`const_forward_failed`, a
  verbatim `ForwardError` rendering with no wrapper, plus
  `flow_crosses_boundary`, raised during import init
  execution under `execute_bound_program`) and the seven
  native-only func singles (`zero_value_missing`,
  `shadow_reserved`, `duplicate_in_scope`,
  `export_unknown`, `placeholder_unknown`,
  `describe_unqualified`, `unknown`). Every
  `super::diagnostics::import_const_forward_failed`,
  `super::diagnostics::import_flow_crosses_boundary`, and
  `super::diagnostics::func_*` path for this block resolves
  unchanged through the core re-export. All nine moves
  are byte-identical with zero retargets: the block names
  no `super::` item and no parser item. The executor now
  owns three hundred forty-four keys with sixty-five
  field keys. Added two keyword imports, one separator
  constant import, and three structured field key mirrors in the
  executor to cover the moved block (`KEYWORD_EXPORT`,
  `KEYWORD_IMPORT`, `MODULE_SEPARATOR`, `known`,
  `module`, `spelling`), matching the core spellings.
  `FIELD_REASON`, `FIELD_FLOW`, `FIELD_STEP`,
  `FIELD_PATH`, and `FIELD_NAME` already existed. Core keeps its own
  spellings for the remaining constructors. No
  cross-crate invariant exists because core builds these
  diagnostics only through the re-exported constructors.
  The move orphans `MODULE_SEPARATOR` in the core
  `oxdock_parser` import plus the `FIELD_KNOWN` and
  `FIELD_MODULE` consts (zero remaining uses), so all
  three are removed. `KEYWORD_EXPORT`, `KEYWORD_IMPORT`,
  `FIELD_SPELLING`, and every other covered name stay for
  their remaining constructors. Static blockers stay in
  core with documented reasons: `param_type` plus
  `optional_param` are built from the binder-owned
  `type_binder.rs` (and chain their `Diagnostic` by value
  via `with_source`, a shape the binder side never asks
  the executor to name), the three declaration-shape
  singles (`param_values_without_type`,
  `optional_before_required`, `optional_without_map`) are
  built only from the binder-owned `typing.rs`, and
  `ambiguous_alias` is built from `static_check.rs` and
  renders through `super::native::ambiguous_alias_message`,
  so it moves only with the native module or the binder
  migration, never alone.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `text, and json handle guards, the
  keyed` to `text, json handle, and func registry guards,
  the keyed` so the new block shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all three hundred forty-four owned keys are
  listed and pairwise distinct, and the new
  `eval_func_registry_messages_render_at_owner` asserts
  the exact message plus structured fields for every one
  of the nine constructors (verbatim-message plus
  `reason` field pin on the wrapper-free
  `const_forward_failed`, sorted-join `known` field pin
  on `placeholder_unknown` proving the in-ctor sort,
  `source().is_none()` pins on all nine since every
  input rides inlined as text with no chained source, no
  parameterless ctors in this block). The choke-point
  audit needs no new entry and the fitness test needs no
  edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 39 passed,
  integration 1 passed), `cargo test -p oxdock-core --lib`
  851 passed 0 failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3213 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.
- Applied the §8.50 review follow-ups: plan now reads
  `three core slices` plus `one separator constant import`
  with `FIELD_FUNCTION` and `FIELD_PARAM` dropped from the
  pre-existing list, and the executor module summary reads
  `text, json handle, and func registry guards` to match
  the crate and facade summaries.

### 8.51 Twenty-ninth migration cut: mcp guards into oxdock-exec (done, uncommitted)

- Moved six key plus constructor pairs from one core
  slice in `crates/oxdock-core/src/exec/diagnostics.rs`
  into one contiguous block in the
  `crates/oxdock-exec/src/diagnostics.rs` owner: the mcp
  guards (`export_type_unknown`, raised during MCP session
  init when an `EXPORT TYPE` names neither a local `TYPE`
  nor an imported export; the three linear-run boundary
  guards `break_outside_loop`, `continue_outside_loop`,
  and `return_outside_function`; `unknown_tool`; plus
  `call_failed`, which renders the flattened reason chain
  with drained 4096-char stdout/stderr tails). Every
  `super::diagnostics::mcp_*` path for this block resolves
  unchanged through the core re-export. All six moves are
  byte-identical with zero retargets: the block names no
  `super::` item and no parser item. The executor now owns
  three hundred fifty keys with sixty-six field keys. Added
  one structured field key mirror in the executor to cover
  the moved block (`tool`), matching the core spelling.
  `FIELD_NAME`, `FIELD_STEP`, and `FIELD_REASON` already
  existed, as do `KEYWORD_ASYNC`, `KEYWORD_BREAK`,
  `KEYWORD_CONTINUE`, `KEYWORD_EXPORT`, `KEYWORD_LET`,
  `KEYWORD_RETURN`, and `KEYWORD_TYPE`. Core keeps its own
  spellings for the remaining constructors. No cross-crate
  invariant exists because core builds these diagnostics
  only through the re-exported constructors. The block's
  sole helper `tail_chars` (last `n` chars on a char
  boundary, used only by `mcp_call_failed`) moves with it
  under the single-ownership rule and is re-exported from
  core alongside the ctors; no other caller exists. The
  move orphans `KEYWORD_CONTINUE` in the core
  `oxdock_parser` import plus the `FIELD_TOOL` const (zero
  remaining uses), so both are removed. Everything else
  covered stays for its remaining constructors.
- Core re-exports every moved key and constructor plus the
  `tail_chars` helper directly from
  `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `json handle, and func registry guards,
  the keyed` to `json handle, func registry, and mcp
  guards, the keyed` so the new block shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all three hundred fifty owned keys are listed and
  pairwise distinct, and the new
  `eval_mcp_messages_render_at_owner` asserts the exact
  message plus structured fields for every one of the six
  constructors (tail-section pins on `call_failed` proving
  the empty-tail collapse and the populated-tail headers,
  `source().is_none()` pins on all six since the reason
  rides flattened into the message with no chained source,
  plus direct `tail_chars` boundary pins). No parameterless
  ctors in this block. The choke-point audit needs no new
  entry and the fitness test needs no edit, per the §8.25
  precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 40 passed,
  integration 1 passed), `cargo test -p oxdock-core --lib`
  851 passed 0 failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3214 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.
- Applied the §8.51 review follow-ups: the populated-tail
  `mcp_call_failed` pins now assert exact message equality
  (reason plus both tail sections with the live `out` and
  `err` bodies), and `tail_chars` carries a multi-byte
  UTF-8 pin (`tail_chars("aé中🦀", 2)` equals `"中🦀"`)
  proving the char-boundary contract.

### 8.52 Thirtieth migration cut: import load guards into oxdock-exec (done, uncommitted)

- Moved six key plus constructor pairs from one core
  slice in `crates/oxdock-core/src/exec/diagnostics.rs`
  into one contiguous block in the
  `crates/oxdock-exec/src/diagnostics.rs` owner: the
  import load guards (`cycle`, joining the resolution
  chain with ` -> `; `depth_limit`; `not_found`, failing
  closed on files that must exist when the run starts;
  `cannot_resolve` plus `cannot_read`, each flattening an
  inner `Diagnostic` reason into the message and the
  `reason` field; plus `bad_utf8`, rendering a
  `std::str::Utf8Error` leaf inline). Every
  `super::diagnostics::import_*` path for this block
  resolves unchanged through the core re-export. All six
  moves are byte-identical with zero retargets: the block
  names no `super::` item and no parser item. The executor
  now owns three hundred fifty-six keys with sixty-seven
  field keys. Added one structured field key mirror in
  the executor to cover the moved block (`chain`),
  matching the core spelling. `FIELD_MAX`, `FIELD_PATH`,
  `FIELD_REASON`, and `KEYWORD_IMPORT` already existed.
  Core keeps its own spellings for the remaining
  constructors, including `FIELD_CHAIN` for the
  binder-owned `alias_cycle`, so the move orphans nothing.
  No cross-crate invariant exists because core builds
  these diagnostics only through the re-exported
  constructors. `import_parse_failed` stays in core with
  a documented reason: it takes `&ParseError`, and the
  executor never names the parser crate.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `mcp guards, the keyed` to `mcp, and
  import load guards, the keyed` so the new block shares
  one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all three hundred fifty-six owned keys are
  listed and pairwise distinct, and the new
  `eval_import_load_messages_render_at_owner` asserts the
  exact message plus structured fields for every one of
  the six constructors (live-`Utf8Error` pin built from a
  runtime `[b'a', 0xFF, b'b']` vector so clippy's
  `invalid_from_utf8` literal lint stays silent, with exact
  message equality against the rendered `err` text plus
  the `reason`-field pin; `reason`-field pins on both
  flattening ctors proving the inner chain rides the
  field, `source().is_none()` pins on all six, no
  parameterless ctors in this block).
  The choke-point audit needs no new entry and the
  fitness test needs no edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 41 passed,
  integration 1 passed), `cargo test -p oxdock-core --lib`
  851 passed 0 failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3215 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.
- Applied the §8.52 review follow-ups (AMEND): the
  `import_bad_utf8` pins now assert exact message equality
  against the rendered `err` text plus the `reason`-field
  pin, and `FIELD_CHAIN` sits above `FIELD_CHILD` in the
  executor field table.

### 8.53 Thirty-first migration cut: import member guards into oxdock-exec (done, uncommitted)

- Moved twelve key plus constructor pairs from two core
  slices in `crates/oxdock-core/src/exec/diagnostics.rs`
  into one contiguous block in the
  `crates/oxdock-exec/src/diagnostics.rs` owner: the
  import member guards (`missing_export`, spelling the
  kind word bare for `FUNC` and prefixed otherwise;
  `unknown_member`, `unknown_function`, `type_collision`,
  `stateful_harvest`; `unknown_type` with its optional
  by-value tag-resolution failure rendering the same mode
  chained and bare; `failed_validation` taking its
  underlying failure verbatim by value with no wrapper;
  plus five `CONST` resolution singles, `const_no_alias`,
  `const_hinted`, `const_unknown`, `const_uninitialized`,
  and `const_is_let`). Every
  `super::diagnostics::import_*` path for this block
  resolves unchanged through the core re-export. All
  twelve moves are byte-identical with zero retargets:
  the block names no `super::` item and no parser item.
  The executor now owns three hundred sixty-eight keys
  with seventy-two field keys. Added five structured
  field key mirrors in the executor to cover the moved
  block (`alias`, `existing`, `kind`, `noun`,
  `offender`), matching the core spellings.
  `FIELD_PATH`, `FIELD_NAME`, `FIELD_HINT`,
  `FIELD_TARGET`, `FIELD_REASON`, and every covered
  keyword (`CONST`, `FUNC`, `IMPORT`, `LET`, `TYPE`)
  already existed. Core keeps its own spellings for the
  remaining constructors. No cross-crate invariant exists
  because core builds these diagnostics only through the
  re-exported constructors. The move orphans
  `FIELD_KIND`, `FIELD_NOUN`, and `FIELD_OFFENDER` in core
  (zero remaining uses), so all three are removed.
  `import_const_ambiguous` stays in core with a documented
  reason: it renders through
  `super::native::const_ambiguous_message`, a helper the
  executor does not own and which the binder-owned
  `check_const_ambiguous_at` also shares, so it moves
  only with the native module or the binder migration,
  never alone, per the §8.50 `ambiguous_alias` precedent.
- Core re-exports every moved key and constructor directly
  from `oxdock_exec::diagnostics`, alongside the existing
  re-exports. The moved definitions are deleted from core.
  Core message coverage now resolves through the re-export.
- Broadened the executor module, crate, and core facade
  summaries from `import load guards, the keyed` to
  `import load, and import member guards, the keyed` so
  the new block shares one label.
- Tests in the executor: `executor_diagnostic_keys_are_distinct`
  asserts all three hundred sixty-eight owned keys are
  listed and pairwise distinct, and the new
  `eval_import_member_messages_render_at_owner` asserts
  the exact message plus structured fields for every one
  of the twelve constructors (bare-versus-prefixed kind
  pins on `missing_export` proving the in-ctor branch,
  `Some` and `None` pins on `unknown_type` proving both
  render modes, `reason`-field pins on `unknown_type`
  (chained) and `failed_validation` (verbatim by value)
  proving the whole failure rides the field,
  `source().is_none()` pins on all twelve, no
  parameterless ctors in this block). The choke-point
  audit needs no new entry and the fitness test needs no
  edit, per the §8.25 precedent.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-exec` green (lib 42 passed,
  integration 1 passed), `cargo test -p oxdock-core --lib`
  851 passed 0 failed, `cargo test -p oxdock-core --test
  architectural_fitness` 22 passed,
  `cargo test -p oxdock-logic-tests --test docs_conformance`
  10 passed, `cargo test --workspace --tests --no-fail-fast`
  green 3216 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.

### 8.54 Thirty-second migration cut: first binder cut, static map plus alias plus typing diagnostics into oxdock-binder (done, uncommitted)

- The executor migration is complete: every remaining core
  diagnostic is binder-owned static, a documented deferred
  island, or one of the two permanently core `ParseError`
  wrappers. The three dual-caller check ctors
  (`invalid_placeholder_key`, `return_outside`,
  `flow_outside_loop`) stay with the check family on
  purpose: `static_check.rs` calls them, and the binder
  cannot depend on the executor, so executor ownership
  would strand the future binder cut. `check_*` therefore
  moves only into the binder, never the executor.
- Moved twenty-five key plus twenty-seven constructor pairs
  from one core slice in
  `crates/oxdock-core/src/exec/diagnostics.rs` into the new
  `crates/oxdock-binder/src/diagnostics.rs` owner: the map
  duplicate-field guard, all eight alias guards (`self`,
  `clash`, `cycle`, `already_defined`, `builtin_collision`,
  `host_collision`, `schema_collision`, `func_collision`),
  and the typing plus static-option guards (`max_depth`
  with its spelled twin sharing the key, `bare_map`,
  `bare_list`, `bare_handle`, `unknown`, `unregistered`,
  `void_position`, `unknown_option`, `option_value`,
  `no_args`, `handle_arity`, `list_arity`, `map_bare`,
  `default_mismatch`, `empty_union`, `ambiguous` with its
  harvest-collision twin sharing the key). Every
  `super::diagnostics::typing_*`, `alias_*`, `map_*`, and
  `check_unknown_option`/`check_option_value` path for this
  block resolves unchanged through the core re-export. All
  moves are byte-identical with zero retargets: the block
  names no `super::` item and no core item. The binder now
  owns twenty-five keys with its own twenty-field table.
  Imports added to the binder cover the block with zero new
  crate edges (`Diagnostic` plus `flatten_chain` from the
  existing diagnostics dep, `Spelled` plus the type-name and
  keyword spellings from the existing parser and types
  deps). No cross-crate invariant exists because core builds
  these diagnostics only through the re-exported
  constructors. The move orphans `ANY_TYPE_NAME` and
  `Spelled` in the core `oxdock_parser` import plus nine
  `FIELD_*` consts (`ALIASES`, `CHAIN`, `EXISTING`,
  `HEAD`, `OWNER`, `SCHEMAS`, `SPELLING`, `TYPE`, `TYPES`,
  zero remaining uses), so all are removed. Everything
  else covered stays for its remaining constructors.
  `parse_failed` plus the two import-region singles stay in
  core with documented reasons: the binder cut takes only
  the contiguous static head, and the head stops before the
  parser-named and closure-owned singles.
- Core re-exports every moved key and constructor directly
  from `oxdock_binder::diagnostics` in a second flattened
  `pub use` block beside the executor one, alongside the
  existing re-exports. The moved definitions are deleted
  from core. Core message coverage now resolves through the
  re-export.
- Binder `lib.rs` declares the new module with the same
  `#[doc(hidden)]` internal-detail marker the executor
  uses; the binder README needs no edit since its overview
  names no modules.
- Tests in the binder: `binder_diagnostic_keys_are_distinct`
  asserts all twenty-five owned keys are listed and
  pairwise distinct, and the new
  `binder_static_messages_render_at_owner` asserts the
  exact message plus structured fields for every one of
  the twenty-seven constructors (live `Spelled::Named`
  pin proving the in-ctor `Debug` render with the
  `spelling`-field pin, multi-element join pins on
  `unknown`/`unregistered`/`unknown_option` proving the
  in-ctor joins, verbatim-reason pin on the flattening
  `option_value`, shared-key pins on both `max_depth` and
  both `ambiguous` twins, empty-field-map pin on the one
  empty-field parameterless ctor (`typing_empty_union`)
  plus fixed-`type`-field pins on the other five
  parameterless ctors, `source().is_none()` pins on all
  twenty-seven). The choke-point audit needs no new entry and the
  fitness test needs no edit: the new file joins the
  already-enrolled binder root the audit walks, and the
  combined floor counts it.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-binder` green (3 passed),
  `cargo test -p oxdock-core --lib` 851 passed 0 failed,
  `cargo test -p oxdock-core --test architectural_fitness`
  22 passed, `cargo test -p oxdock-logic-tests --test
  docs_conformance` 10 passed,
  `cargo test --workspace --tests --no-fail-fast` green
  3218 passed 0 failed on rerun (a first full run stopped
  at 3217 passed 1 failed on the unrelated
  `oxdock-fs` `lazy_resolver_bare_snapshot_selection_creates_nothing`
  timing assertion, green alone and green twice as
  `cargo test -p oxdock-fs --lib` 72 passed 0 failed:
  loaded-runner parallel timing outside this
  byte-identical ctor move, same flake class as the §8.49
  background-timing rerun),
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.

### 8.55 Thirty-third migration cut: second binder cut, first check run into oxdock-binder (done, uncommitted)

- The check family is the only movable block left in
  core: 88 of the 105 remaining core keys are `check_*`,
  and all but four name only `oxdock-types` plus parser
  items the binder already depends on. The four that stay
  put are `check_disjoint_alias_miss` plus
  `check_placeholder_miss` plus `check_const_ambiguous_at`
  (each calls a `super::native` message helper that the
  binder cannot name without depending on the executor
  direction) and the shared-helper twin
  `check_invalid_placeholder_key` (its message helper is
  co-owned with the deferred runtime
  `eval_template_invalid_key`, so both twins stay in core
  until the helper finds a principled home). `check_*`
  still moves only into the binder, never the executor,
  per the §8.54 direction.
- Moved sixteen key plus sixteen constructor pairs from
  one core slice in
  `crates/oxdock-core/src/exec/diagnostics.rs` (from
  `KEY_DSL_CHECK_VAR_TAG` up to but excluding
  `KEY_DSL_CHECK_INVALID_PLACEHOLDER_KEY`) into
  `crates/oxdock-binder/src/diagnostics.rs`: the four
  reason-wrapping passthroughs (`var_tag`, `func_tag`,
  `step_wrap`, `ctx_wrap`), the two structural guards
  (`exact_mismatch`, `cannot_unify`), and ten
  declaration plus traversal guards (`undefined_var`,
  `var_not_guaranteed`, `unknown_field`,
  `invalid_array_index`, `cannot_traverse`,
  `duplicate_func`, `redeclare_const`, `redeclare_let`,
  `undeclared_env`, `empty_placeholder_var`). Every
  `super::diagnostics::check_*` path for this block
  resolves unchanged through the core re-export. All
  moves are byte-identical with zero retargets: the block
  names no `super::` item and no core item
  (`render_structural` plus `TypeTag` plus `Field` come
  from the existing `oxdock-types` dep, `Spelled` stays
  from the existing parser dep). The binder now owns
  forty-one keys with its own thirty-field table. The
  move orphans the `Field` import plus four `FIELD_*`
  consts (`DISPLAY`, `LEFT`, `PART`, `RIGHT`, zero
  remaining uses), so all are removed. Everything else
  covered stays for its remaining constructors.
- Core re-exports every moved key and constructor in the
  existing `pub use oxdock_binder::diagnostics` block,
  keeping keys then constructors sorted. The moved
  definitions are deleted from core. The facade comment
  now names the first check run alongside the map, alias,
  typing, and static option guards.
- Tests in the binder: `binder_diagnostic_keys_are_distinct`
  now asserts all forty-one owned keys are listed and
  pairwise distinct, and the new
  `binder_check_head_messages_render_at_owner` asserts the
  exact message plus structured fields for every one of
  the sixteen constructors (live `typing_empty_union` as
  the inner reason proving the `{:#}` inline on all four
  passthroughs with `source().is_none()` proving the
  sourceless-leaf guarantee, structural pins on
  `exact_mismatch`/`cannot_unify` proving the in-ctor
  render, multi-element join pin on `unknown_field`
  proving the in-ctor field-name join, empty-field-map pin
  on the parameterless `empty_placeholder_var`,
  `source().is_none()` pins on all sixteen). The
  choke-point audit needs no new entry and the fitness
  test needs no edit: the binder root is already enrolled
  and the combined floor counts the moved keys.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-binder` green (4 passed),
  `cargo test -p oxdock-core --lib` 851 passed 0 failed,
  `cargo test -p oxdock-core --test architectural_fitness`
  22 passed, `cargo test -p oxdock-logic-tests --test
  docs_conformance` 10 passed,
  `cargo test --workspace --tests --no-fail-fast` green
  3219 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.

### 8.56 Thirty-fourth migration cut: third binder cut, sigil check run into oxdock-binder (done, uncommitted)

- Applied the two non-blocking §8.55 review follow-ups:
  the binder module doc (`diagnostics.rs`) and the
  crate-level `pub mod diagnostics` doc (`lib.rs`) now
  name the migrated static `check_*` guards alongside
  the map, alias, typing, and static option guards, and
  the redundant second `#[cfg(test)] mod check_tests`
  (with its duplicated `fn field` helper) is folded into
  the existing `mod tests`: `reason_leaf` plus the
  check-head render test move over, one `fn field`
  remains.
- Moved three key plus three constructor pairs from one
  core slice in
  `crates/oxdock-core/src/exec/diagnostics.rs` (from
  `KEY_DSL_CHECK_BARE_SIGIL` up to but excluding the
  deferred `KEY_DSL_CHECK_DISJOINT_ALIAS_MISS`) into
  `crates/oxdock-binder/src/diagnostics.rs`: the
  parser-delegating `check_bare_sigil` plus
  `check_undefined_script_var` plus
  `check_placeholder_unknown`. Every
  `super::diagnostics::check_*` path for this block
  resolves unchanged through the core re-export. All
  moves are byte-identical with zero retargets: the block
  names no `super::` item and no core item (the
  `bare_sigil_error` call rides the existing parser dep
  through its full path, so the binder needs zero new
  imports; `FIELD_KEY` plus `FIELD_NAME` were already in
  the binder table). The one new field is `FIELD_SRC`.
  The binder now owns forty-four keys with its own
  thirty-one-field table. Nothing is orphaned in core:
  the `bare_sigil_error` import stays for the deferred
  runtime twins, and every covered `FIELD_*` stays for
  remaining constructors.
- Core re-exports every moved key and constructor in the
  existing `pub use oxdock_binder::diagnostics` block,
  keeping keys then constructors sorted. The moved
  definitions are deleted from core.
- Tests in the binder: `binder_diagnostic_keys_are_distinct`
  now asserts all forty-four owned keys are listed and
  pairwise distinct, and the new
  `binder_check_sigil_messages_render_at_owner` asserts the
  exact message plus structured fields for every one of
  the three constructors (literal-bytes pin on the
  parser-delegated `bare_sigil` message proving the
  in-ctor delegation target, `source().is_none()` pins on
  all three). The choke-point audit needs no new entry
  and the fitness test needs no edit: the binder root is
  already enrolled and the combined floor counts the
  moved keys.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-binder` green (5 passed),
  `cargo test -p oxdock-core --lib` 851 passed 0 failed,
  `cargo test -p oxdock-core --test architectural_fitness`
  22 passed, `cargo test -p oxdock-logic-tests --test
  docs_conformance` 10 passed,
  `cargo test --workspace --tests --no-fail-fast` green
  3220 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.

### 8.57 Thirty-fifth migration cut: fourth binder cut, template plus async plus flow check run into oxdock-binder (done, uncommitted)

- Applied the non-blocking §8.55 plus §8.56 review
  follow-up: the core facade comment now reads
  `static option, and check guards`, generalizing past
  the per-cut wording so it stays aligned with the
  binder module and crate docs across subsequent
  `check_*` cuts.
- Moved thirty-four key plus thirty-four constructor
  pairs from one core slice in
  `crates/oxdock-core/src/exec/diagnostics.rs` (from
  `KEY_DSL_CHECK_TEMPLATE_ARITY_EXACT` up to but
  excluding `KEY_DSL_CHECK_FLOW_CROSSES_ASYNC`, minus the
  two `DefSite` carriers below) into
  `crates/oxdock-binder/src/diagnostics.rs`: the template
  arity plus arg guards, the depth guards, the
  placeholder plus map-literal guards, the void-block and
  capture guards, the await guards, the movable async
  guards (`not_handle`, `bare_return`, `no_return`), the
  return guards, the undeclared-set plus mutate-const
  plus isolated-allowlist guards, the remote guards, the
  list guards, the pipe-mismatch guard, the missing plus
  unknown field guards, and the break plus flow guards.
  Every `super::diagnostics::check_*` path for this block
  resolves unchanged through the core re-export. All
  moves are byte-identical with zero retargets: the block
  names no `super::` item and no core item
  (`render_structural` plus `TypeTag` come from the
  existing `oxdock-types` dep, `MAX_TEMPLATE_ARG_DEPTH`
  plus `PIPE_TYPE_NAME` from the existing parser dep).
  The binder now owns seventy-eight keys with its own
  forty-two-field table. Two apparent members of the
  slice stay in core as deferred islands with documented
  reasons: `check_async_void_yield` plus
  `check_async_return_mismatch` each take a
  `super::type_binder::DefSite` (a core execution
  position the binder cannot name without depending on
  the core direction), alongside the earlier
  `native`-helper and shared-helper deferrals.
- Core re-exports every moved key and constructor in the
  existing `pub use oxdock_binder::diagnostics` block,
  keeping keys then constructors sorted. The moved
  definitions are deleted from core. The move orphans one
  `FIELD_*` const in the binder (`FIELD_LINE`, only used
  by the two reverted ctors) plus seven `FIELD_*` consts
  (`COMMAND`, `ENTRY`, `FIELD`, `LIST`, `SCOPE`,
  `TARGET`, `TASK`, zero remaining uses) and ten imports
  (`KEYWORD_AWAIT`, `KEYWORD_BREAK`, `KEYWORD_ENV`,
  `KEYWORD_INHERIT_ENV`, `KEYWORD_ISOLATED`,
  `KEYWORD_LIST_APPEND`, `KEYWORD_REMOTE`,
  `KEYWORD_SWITCH`, `LIST_TYPE_NAME`,
  `PIPE_TYPE_NAME`, zero remaining uses) in core, so all
  are removed. Everything else covered stays for its
  remaining constructors.
- Tests in the binder: `binder_diagnostic_keys_are_distinct`
  now asserts all seventy-eight owned keys are listed and
  pairwise distinct, and the new
  `binder_check_template_flow_messages_render_at_owner`
  asserts the exact message plus structured fields for
  every one of the thirty-four constructors
  (multi-element join pin on `template_arg_allowed`
  proving the in-ctor join, shared-const pin on
  `template_arg_depth` proving the `MAX_TEMPLATE_ARG_DEPTH`
  render as `16`, structural pins on every `TypeTag`
  carrier, empty-field-map pin on the parameterless
  `empty_placeholder_arg`, `source().is_none()` pins on
  all thirty-four). The choke-point audit needs no new
  entry and the fitness test needs no edit: the binder
  root is already enrolled and the combined floor counts
  the moved keys.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-binder` green (6 passed),
  `cargo test -p oxdock-core --lib` 851 passed 0 failed,
  `cargo test -p oxdock-core --test architectural_fitness`
  22 passed, `cargo test -p oxdock-logic-tests --test
  docs_conformance` 10 passed,
  `cargo test --workspace --tests --no-fail-fast` green
  3221 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.

### 8.58 Thirty-sixth migration cut: fifth binder cut, final check run into oxdock-binder (done, uncommitted)

- Applied the non-blocking §8.57 review follow-up:
  `PIPE_TYPE_NAME` moves from the `oxdock_parser` import
  into the `oxdock_types` import in the binder
  diagnostics, so every `*_TYPE_NAME` constant resolves
  from its canonical owner uniformly.
- Moved twenty-seven key plus twenty-seven constructor
  pairs from the final core check slice in
  `crates/oxdock-core/src/exec/diagnostics.rs` (from
  `KEY_DSL_CHECK_FLOW_CROSSES_ASYNC` through
  `KEY_DSL_CHECK_VOID_NO_VALUE`, minus the three
  deferred islands below) into
  `crates/oxdock-binder/src/diagnostics.rs`: the async
  crossing plus arg-void guards, the `ANY`-into-concrete
  guard, the async-decl guard, the four movable func
  guards, the unknown-function guard, the three movable
  const guards, the five call plus apply guards, the
  arithmetic plus negate plus compare guards, and the RPN
  plus block-fallthrough plus void-no-value guards. Like
  §8.57 the moved set leaves documented holes where the
  deferred singles sit. Every
  `super::diagnostics::check_*` path for this block
  resolves unchanged through the core re-export. All
  moves are byte-identical with zero retargets: the block
  names no `super::` item and no core item
  (`render_structural` plus `TypeTag` from the existing
  types dep, zero parser items). The binder now owns one
  hundred five keys with its own forty-four-field table.
  Three members of the range stay in core as deferred
  islands with documented reasons: `check_func_void_yield`
  plus `check_func_return_mismatch` take a
  `super::type_binder::DefSite` (a core execution
  position the binder cannot name without depending on
  the core direction), and `check_const_ambiguous_at`
  calls the `super::native` message helper.
- Core re-exports every moved key and constructor in the
  existing `pub use oxdock_binder::diagnostics` block,
  keeping keys then constructors sorted. The moved
  definitions are deleted from core. The move orphans
  three imports (`KEYWORD_CONST`, `KEYWORD_FUNC`,
  `KEYWORD_LET`, zero remaining uses) plus eleven
  `FIELD_*` consts (`ACTUAL`, `ALLOWED`, `COUNT`, `CTX`,
  `EXPECTED`, `FLOW`, `GOT`, `HINT`, `MAX`, `MIN`,
  `PREFIX`, zero remaining uses) in core, so all are
  removed. Everything else covered stays for its
  remaining constructors.
- Tests in the binder: `binder_diagnostic_keys_are_distinct`
  now asserts all one hundred five owned keys are listed
  and pairwise distinct, and the new
  `binder_check_func_call_messages_render_at_owner`
  asserts the exact message plus structured fields for
  every one of the twenty-seven constructors
  (multi-element join pin on `call_arg_allowed` proving
  the in-ctor join, structural pins on every `TypeTag`
  carrier, empty-field-map pins on the two parameterless
  ctors (`rpn_underflow`, `void_no_value`),
  `source().is_none()` pins on all twenty-seven). The
  choke-point audit needs no new entry and the fitness
  test needs no edit: the binder root is already enrolled
  and the combined floor counts the moved keys.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-binder` green (7 passed),
  `cargo test -p oxdock-core --lib` 851 passed 0 failed,
  `cargo test -p oxdock-core --test architectural_fitness`
  22 passed, `cargo test -p oxdock-logic-tests --test
  docs_conformance` 10 passed,
  `cargo test --workspace --tests --no-fail-fast` green
  3222 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.

### 8.59 Thirty-seventh migration cut: sixth binder cut, func plus import statics into oxdock-binder (done, uncommitted)

- Applied the non-blocking §8.58 review follow-up:
  plan §8.58 now counts four movable func guards and
  five call plus apply guards, matching the twenty-seven
  moved pairs.
- Moved five key plus five constructor pairs from two
  core slices in
  `crates/oxdock-core/src/exec/diagnostics.rs` (the
  `func_param_values_without_type` through
  `func_optional_without_map` run and the
  `import_not_in_closure` plus `import_export_type_mismatch`
  run) into `crates/oxdock-binder/src/diagnostics.rs`.
  Every `super::diagnostics::*` path for this block
  resolves unchanged through the core re-export. All
  moves are byte-identical with zero retargets: the block
  names no `super::` item and no core item
  (`KEYWORD_EXPORT`, `KEYWORD_IMPORT`, `MAP_TYPE_NAME`
  from the existing types dep). The binder now owns one
  hundred ten keys with its own forty-five-field table
  (the one new field is `FIELD_PATH`, missed in the
  first pass and caught by the compiler). Nothing else
  in this block needs a new import: `FIELD_FUNCTION`,
  `FIELD_PARAM`, `FIELD_NAME`, and `KEYWORD_TYPE` were
  already tabled.
- Core re-exports every moved key and constructor in the
  existing `pub use oxdock_binder::diagnostics` block,
  keeping keys then constructors sorted. The moved
  definitions are deleted from core. The move orphans
  three imports (`KEYWORD_EXPORT`, `KEYWORD_TYPE`,
  `MAP_TYPE_NAME`, zero remaining uses) in core, so all
  are removed. Every covered `FIELD_*` stays for its
  remaining constructors.
- Tests in the binder: `binder_diagnostic_keys_are_distinct`
  now asserts all one hundred ten owned keys are listed
  and pairwise distinct, and the new
  `binder_check_func_import_messages_render_at_owner`
  asserts the exact message plus structured fields for
  every one of the five constructors, with
  `source().is_none()` pins on all five. The choke-point
  audit needs no new entry and the fitness test needs no
  edit: the binder root is already enrolled and the
  combined floor counts the moved keys.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-binder` green (8 passed),
  `cargo test -p oxdock-core --lib` 851 passed 0 failed,
  `cargo test -p oxdock-core --test architectural_fitness`
  22 passed, `cargo test -p oxdock-logic-tests --test
  docs_conformance` 10 passed,
  `cargo test --workspace --tests --no-fail-fast` green
  3223 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.

### 8.60 Migration closeout: final accounting of the eighteen core stayers (done, uncommitted)

- Applied the non-blocking §8.59 review follow-up:
  the module, crate, and facade summaries now name the
  migrated static `func` and `import` guards alongside
  the map, alias, typing, static option, and check
  guards.
- Amendment to the first closeout draft (one hundred
  ten binder keys, twenty core stayers): review caught
  that `func_param_type` plus `func_optional_param`
  carry no crate-geometry blocker (both take plain
  strings plus a `Diagnostic` and chain it with
  `.with_source`, all available in the binder), so
  both move here byte-identically with zero retargets:
  every `super::diagnostics::*` path resolves
  unchanged through the core re-export, and the move
  orphans `FIELD_PARAM` in core (zero remaining uses),
  so it is removed. Owner pins: the distinct-keys
  test now asserts one hundred twelve, and the new
  `binder_func_source_chains_render_at_owner` pins
  key, message, `function` plus `param` plus `reason`
  fields, and the typed `.source()` downcast on both.
- The diagnostics migration is complete. Final
  ownership: `oxdock-binder` owns one hundred twelve keys
  with a forty-five-field table, `oxdock-exec` owns
  three hundred sixty-eight keys, and `oxdock-core`
  keeps eighteen key definitions, every one of which is
  immovable by crate geometry with its reason recorded
  in code docs and below. No movable key remains.
- The eighteen stayers, each with its owner:
  eight deferred check guards: `invalid_placeholder_key`
  (message helper co-owned with the runtime
  `eval_template_invalid_key` twin),
  `disjoint_alias_miss`, `placeholder_miss`, and
  `const_ambiguous_at` (wording owned by
  `super::native` message helpers the binder cannot
  name), plus `async_void_yield`,
  `async_return_mismatch`, `func_void_yield`, and
  `func_return_mismatch` (each taking a
  `super::type_binder::DefSite` execution position the
  binder cannot name without depending on the core
  direction).
  Six runtime eval guards: the `closure_missing` key
  plus its six ctors (including `DefSite` carriers;
  the family mirrors in the executor), the
  `const_arg_bare_sigil` plus `template_bare_sigil`
  twins (wording parser-owned through
  `bare_sigil_error`), `template_invalid_key`
  (message helper co-owned with the deferred static
  twin above), `template_unbound_site`
  (`&ScopeViewId`), and `arg_expr_needs_step_ctx`
  (`&BoundExpr`).
  Two ambiguity wrappers sharing the native helper
  (`import_const_ambiguous` and `func_ambiguous_alias`
  via `const_ambiguous_message` and
  `ambiguous_alias_message`; the latter takes no
  `DefSite`, only the helper plus a file set).
  Two permanent parser-failure wrappers taking
  `&ParseError` directly (`import_parse_failed`,
  `engine_parse_failed`).
  Sixteen stayers are blocked by crate-DAG type or
  module ownership (`DefSite`, `ScopeViewId`,
  `BoundExpr`, `super::native`, `&ParseError`, and
  `oxdock_parser` in `oxdock-exec`); the two
  `invalid_placeholder_key` plus
  `eval_template_invalid_key` twins stay co-located
  with their shared private helper
  `invalid_placeholder_key_message` pending helper
  extraction to a lower shared crate.
- The `DefSite` lesson from §8.57 stands as the
  migration's screening rule: bare-imported core types
  hide from path scans, so every future cut must treat
  a clean path scan as necessary but not sufficient and
  let the compiler confirm. The three doc summaries
  (binder module, binder crate, core facade) now
  enumerate the full binder-owned set so the next
  reader meets no stale scope line.
- Verified: `cargo fmt --check` clean,
  `cargo test -p oxdock-binder` green (9 passed),
  `cargo test -p oxdock-core --lib` 851 passed 0 failed,
  `cargo test -p oxdock-core --test architectural_fitness`
  22 passed, `cargo test -p oxdock-logic-tests --test
  docs_conformance` 10 passed,
  `cargo test --workspace --tests --no-fail-fast` green
  3224 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.

### 8.61 Done-state rejection proofs: bypass fails in rustc, fabrication fails in privacy (done, uncommitted)

- Ran the two demonstrations the §8 done state requires,
  both reverted after the proof so the tree stays clean.
  Proof A: a temporary `__e0433_probe` module in
  `oxdock-exec` naming `&[oxdock_parser::Step]` plus
  `oxdock_parser::parse_spelling` fails `cargo check -p
  oxdock-exec` with two E0433 errors (`use of
  unresolved module or unlinked crate oxdock_parser`,
  one per shape). Proof B: a temporary
  `oxdock-core/tests/__sealed_probe.rs` target calling
  `BoundProgram::from_step_count` fails with E0624
  (`private associated function`), and the struct
  literal arm fails with E0451 (`field sealed of struct
  BoundProgram is private`) plus the private `Sealed`
  type error. The legitimate path (`bind_steps` plus
  `view`) keeps compiling, covered by the binder unit
  test. No scanner wording is involved on either path:
  rejection comes from Cargo extern flags plus
  `pub(crate)` privacy regardless of names.
- Verified: `cargo check -p oxdock-exec` clean after
  the revert, `git status --porcelain` empty after
  both reverts, `cargo fmt --check` clean,
  `cargo test --workspace --tests --no-fail-fast` green
  3224 passed 0 failed,
  `cargo clippy --workspace --all-targets --all-features
  -D warnings` clean, `RUSTDOCFLAGS="-D warnings" cargo
  doc --workspace --no-deps` clean.
