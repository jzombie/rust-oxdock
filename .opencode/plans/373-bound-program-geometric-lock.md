# Issue #373: Geometrically lock the bound program: type-level seams plus an architectural fitness test

Source: https://github.com/jzombie/rust-oxdock/issues/373
State: open
Labels: enhancement
Status: In progress (started)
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

### Comment 1 — @jzombie — 2026-12-10T21:30:57Z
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

## Review / planning notes (empty — for next step)

- [ ] Review issue intent and comment addendum
- [ ] Figure out how to tackle it
