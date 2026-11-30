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
- **G1 — Body migration (~120 `#[oxdock_func]` functions, file-by-file):**
  - Flip decorated function signatures and bodies (`native.rs` ~80, `oxdock-ssh-plugin` 13, `oxdock-net-plugin` 9, `oxdock-markdown-plugin` 4, core misc + tests) to `DiagnosticResult<Value>`, consuming existing keyed constructors and lifts. Generated closure signatures remain `-> ::anyhow::Result<Value>`.
- **G2 — Signature & dispatch flip:**
  - Add `pub use oxdock_diagnostics::DiagnosticResult;` at `crates/oxdock-core/src/lib.rs` so `::oxdock_core::DiagnosticResult` resolves in all downstream/plugin crates.
  - Flip the 3 generated `#[oxdock_func]` closure signatures to `-> ::oxdock_core::DiagnosticResult<Value>` with plain `#ident(...)` tails.
  - Flip `PureFn` / `NativeFn` (`native.rs`) and `PlaceholderCall` (`oxdock-process/src/expand.rs`) to `DiagnosticResult`.
  - Flip dispatch callers (`args.rs`, `handlers.rs`) to native `?`, dropping `lift_dispatch_error`.
  - Migrate remaining `exit_code_of` call sites to `exit_code_of_diag(&Diagnostic)`.
- **G3 — Deletions & dependency drops:**
  - Delete `lift_dispatch_error`, `exit_code_of(&anyhow::Error)`, and any orphaned `from_anyhow` owners.
  - Drop `anyhow` from crates whose `anyhow::` paths hit zero (specifically `oxdock-process` once `PlaceholderCall` flips; crates with sanctioned foreign trait/callback boundaries retain `anyhow` solely as a transparent transport type).

### 2. Section C / D closures
- Close `oxdock-process` (`[x]`) once `PlaceholderCall` flips in G2 and `anyhow` is removed from `crates/sys/oxdock-process/Cargo.toml` in G3.
- Close the Section C `Interim carriers, NOT permanent` meta-item once G3 completes and all remaining crates hold zero `anyhow::` construction sites outside sanctioned foreign/callback boundaries.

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
