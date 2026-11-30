## Summary

Follow-up to #350 / #168. Bulk leaf migrations (Sections A, B, F, and the completed items in Sections C and D) are on branch `350-follow-up-to-168-remaining-diagnostics-unification-work` (PR #354). Remaining work is the `#[oxdock_func]` macro migration (Section G), retiring `lift_dispatch_error` / `exit_code_of(&anyhow::Error)`, closing `oxdock-process`, and closing the Section C interim-carriers meta-item.

Plan of record: `.opencode/plans/350-plan.md` (Sections C, D, G). Migration direction is load-bearing: `#[oxdock_func]` bodies flip first via the lossless `From<Diagnostic> for anyhow::Error` transport, and the macro closure signatures flip last.

## Remaining Work

### 1. Section G — `#[oxdock_func]` macro migration (G0 complete; G1–G3 pending)
- **G0 — Codegen construction sites & prerequisites (complete):**
  - Flip `crates/oxdock-core/src/exec/state.rs::const_mutation_error` from `anyhow::Error` to `Diagnostic` (via `eval_const_mutation` verbatim).
  - Pin frozen-guard emission in `oxdock-func-macro` to `return Err(::oxdock_core::const_mutation_error(...).into())`: `Into` resolves to `anyhow::Error` in G0–G1 via `From<Diagnostic>` and to `Diagnostic` in G2 via reflexive `From<T> for T`, so the site compiles without a second touch.
  - Replace all 11 `::anyhow::bail!` codegen sites in `crates/oxdock-func-macro/src/lib.rs` (9 extractor mismatches + 2 arity checks) with a new keyed `dsl.func.arg_*` family wrapped in `::anyhow::Error::from(...)` (byte-identical messages).
  - Change generated call tails to `Ok(#ident(...)?)` with `#[allow(clippy::needless_question_mark)]` so bodies can return either `anyhow::Result` or `DiagnosticResult` during G1.
  - G0 log: `cargo check -p oxdock-core -p oxdock-func-macro` clean; `cargo check --workspace --all-targets` clean; `cargo test -p oxdock-core --lib` 433 passed; `cargo test -p oxdock-func-macro` 9 passed; `cargo clippy -p oxdock-core -p oxdock-func-macro --all-targets --all-features` zero warnings; `rustfmt --edition 2024` clean on touched files; `oxdock-func-macro` emits zero `::anyhow::bail!`.
- **G1 — Body migration (complete for all workspace bodies; doc-test fences inventoried for G2):**
  - Flip decorated function signatures and bodies (`native.rs` ~80, `oxdock-ssh-plugin` 13, `oxdock-net-plugin` 7+3 helpers, `oxdock-markdown-plugin` 4, `oxdock-render` ~25, core misc + integration tests) to `DiagnosticResult<Value>`, consuming existing keyed constructors and lifts. Generated closure signatures remain `-> ::anyhow::Result<Value>`.
  - G1 log: `native.rs` production bodies flipped (type aliases `PureFn`/`NativeFn` and 3 hand-written `PARSE_*` registrations stay `anyhow` until G2); `fs_ops.rs` helpers flipped with `reader.read` mapped via `eval_read_file_failed`; `handlers.rs` `copy_entry` call site now passes `&e` directly; `markdown` (4), `net` (7+3 helpers), `ssh` (12+1 helper, `auth.rs` russh trait boundary untouched) flipped with `anyhow::Error::new/from` wrappers stripped; `native.rs` test twins module flipped to `DiagnosticResult`; 31 `Ok(...?)` redundancies removed via `clippy --fix`; `custom_types.rs` 5 integration-test funcs flipped with test-keyed `Diagnostic::new` preserving exact messages ("expects a MATRIX value", "out of bounds"); `oxdock-render` flipped (`engine.rs`, `plugins/comment.rs`, `plugins/rust/*`, `plugins/oxdock/*`, `defer.rs`, `dispatcher.rs::ping`, `tests/render.rs::ping`, 45 new `render.*` keyed constructors with distinct-key + wording pins); `crates/oxdock-func-macro` has no `tests/` dir (zero bodies, verified). Remaining for G2: runnable `#[oxdock_func]` doc-test fences in `README.md` (lines 8236, 8319, 8429, 8525), `oxdock/README.md` (874, 957, 1067, 1163), `oxdock/docs/crate_docs.md` (174, 363, 473, 569) — all still `anyhow::Result` via `oxdock::{...oxdock_func}` facade; facade re-exports `DiagnosticResult` under `cli` default feature (`oxdock/src/lib.rs`), so G2 flips each fence import + body with the closure-signature flip. Gates: `cargo check --workspace --all-targets` clean; `cargo clippy --workspace --all-targets --all-features` zero warnings; `rustfmt --edition 2024` clean on touched files; `cargo test --workspace`: 2723 passed, 0 failed (93 suites ok).
- **G2 — Signature & dispatch flip (complete):**
  - Add `pub use oxdock_diagnostics::DiagnosticResult;` at `crates/oxdock-core/src/lib.rs` so `::oxdock_core::DiagnosticResult` resolves in all downstream/plugin crates.
  - Flip the 3 generated `#[oxdock_func]` closure signatures to `-> ::oxdock_core::DiagnosticResult<Value>` with plain `#ident(...)` tails.
  - Flip `PureFn` / `NativeFn` (`native.rs`) and `PlaceholderCall` (`oxdock-process/src/expand.rs`) to `DiagnosticResult`.
  - Flip dispatch callers (`args.rs`, `handlers.rs`) to native `?`, dropping `lift_dispatch_error`.
  - Migrate remaining `exit_code_of` call sites to `exit_code_of_diag(&Diagnostic)`.
  - G2 AMEND fixes: `Diagnostic`+`DiagnosticResult` re-exported unconditionally on `oxdock-core` and the `oxdock` facade (out of the `cli` gate; `cargo check -p oxdock --no-default-features --lib` clean; `--no-default-features` doctests of `crate_docs.md` still need cli-gated `Engine`/`HostModule` as before — pre-existing, not a CI gate since CI runs workspace tests with `--lib --bins --tests --examples` and README doctests via `oxdock-doc-tests`: `cargo test -p oxdock-doc-tests --doc --no-default-features` 22 passed); `handlers.rs` 14 `anyhow::Error::new(diag::...)` converted to `from` (sanctioned `B6` transport); `defer_call_failed` now takes `&Diagnostic` (frame via `with_contexts`, zero `anyhow`; tests updated, `anyhow_err` helper deleted). Gates: `cargo check --workspace --all-targets` clean; `cargo clippy --workspace --all-targets --all-features` zero warnings; `rustfmt` clean; `cargo test --workspace`: 2721 passed, 0 failed (93 suites ok).
- **G3 — Deletions & dependency drops (complete, amended per review):**
  - `lift_dispatch_error` deleted in G2 (zero references workspace-wide, verified); `exit_code_of(&anyhow::Error)` deleted (production already `exit_code_of_diag`-native); orphaned `from_anyhow` owner in `oxdock-process` deleted.
  - `anyhow` dropped from `oxdock-process` `[dependencies]` to `[dev-dependencies]` (remaining hits test-only or historical doc notes).
  - G3 log: `exit.rs` fn + 2 anyhow-only tests deleted, 2 mixed tests trimmed to diag-native asserts, docs reworded; `mod.rs` + `oxdock-cli` re-exports dropped; `steps.rs` 2 asserts deleted (unused `let err` removed, rendering pins kept); `mock_failed` harnesses (core + logic-tests) reclaim in-chain `Diagnostic` and reuse `exit_code_of_diag`; `remote.rs` integration asserts same pattern; 4 stale `(mirroring lift_dispatch_error)` doc notes reworded to native propagation. Live `from_anyhow` owners in `oxdock-mcp`/`oxdock-pty`/`oxdock-fs`/`oxdock-utils`/net/ssh plugins retained (foreign-boundary callers, out of scope).
  - AMEND log (review closure): `anyhow` removed from `[dependencies]` of `oxdock-markdown-plugin`, `oxdock-macros` (zero `anyhow` paths crate-wide, no dev use), and `oxdock-remote-proto` (zero code use; doc dependency list fixed); `oxdock` facade already dev-only, `oxdock-doc-tests` already dev-only. `synthetic_failed` + `synthetic_failed_fallback` deleted from `oxdock-process` (zero production callers; uniqueness/message pins and retired-shape test rewritten to direct key/message/Display asserts); dangling `(like proc.run.synthetic_failed)` notes in `oxdock-build`/`oxdock-fs` reworded. `is_io_kind` in `oxdock-ssh-plugin/keys.rs` flipped native (`&Diagnostic` + `source()` walk, single caller passes `&err`, no clone/wrap); `session.rs` 3× `anyhow::Error::new(keyed)` → `from` (B6 `apply` transport convention, byte-identical). `steps.rs:149` comment punctuation fixed.
  - Plan-of-record note: `.opencode/plans/350-plan.md` was deleted upstream (commit `9f24ae3a`, not an ancestor of this branch) and exists on neither this branch nor `main`; its Section C/D/G closure state lives here in `356-plan.md` (Section 2 marked complete), not as resurrected checkboxes.
  - Gates: `cargo check --workspace --all-targets` clean; `RUSTFLAGS="--cfg miri" cargo check --workspace --all-targets` clean; `cargo clippy --workspace --all-targets --all-features` zero warnings; `cargo test -p oxdock-cli --no-default-features` 44+12 passed, 0 failed; `cargo clippy -p oxdock-cli --no-default-features --all-targets` one pre-existing manifest lint (`unused dependency muxio-sync-rpc-server`, untouched by this migration); `rustfmt --edition 2024 --check` clean on touched files; production audit (test-mods, `tests/`, fixtures, harness crates excluded): zero `anyhow::Error::new` (one remaining hit is a `thread_handle_tests` transport pin), zero `bail!`, zero `.context`/`.with_context`, zero `&anyhow::Error` in DSL runtime/plugins/sys (`oxdock-render` dev-tool binary retains pre-existing `anyhow` CLI plumbing, untouched since #298/#321, out of scope). `cargo test --workspace`: 2718 passed, 0 failed (93 suites ok; unchanged vs G3 since AMEND rewrote assertions in place without adding/removing test fns).

### 2. Section C / D closures (complete)
- `oxdock-process` closed: `PlaceholderCall` flipped in G2 and `anyhow` removed from `crates/sys/oxdock-process/Cargo.toml` `[dependencies]` in G3 (dev-deps only).
- Section C `Interim carriers, NOT permanent` meta-item closed: G3 complete; remaining `anyhow` holds only at sanctioned foreign/callback boundaries (B6 `apply` transport, russh `Handler` trait, mock harnesses) and live `from_anyhow` foreign-boundary owners.

### 3. CI-only runtime verification
- Verify B9 `#[cfg(windows)]` OS runtime paths (`process/child.rs` job objects, CLI re-exec) on Windows CI.
- Verify Miri runtime paths (`oxdock-fs`, `oxdock-process` synthetic backend) on `miri-nightly` CI.

## Acceptance Criteria
- `cargo test --workspace --tests` green (plus `--no-default-features` gates for `oxdock-cli`).
- `cargo clippy --workspace --all-targets --all-features` zero new warnings.
- `rustfmt --edition 2024 --check` clean on touched files.
- Zero `anyhow::Error::new`, `anyhow::bail!`, `.context`/`.with_context`, or bare error string literals in production code.
- Zero `&anyhow::Error` constructor parameters workspace-wide.
- `oxdock-func-macro` emits zero `::anyhow::bail!` and generates `::oxdock_core::DiagnosticResult<Value>` closures.
- `oxdock-process` removes `anyhow` from `[dependencies]`.

## References
- Parent: #350
- Origin: #168
- Plan: `.opencode/plans/350-plan.md` (Sections C, D, G)
- Current branch / PR: `350-follow-up-to-168-remaining-diagnostics-unification-work` / PR #354
