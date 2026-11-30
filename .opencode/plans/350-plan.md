# Remaining work: diagnostics unification (#168)

Goal: every user-facing DSL/CLI error behind one keyed constructor;
`anyhow` only as transparent transport where a foreign/macro/thread
boundary forces it, never as a construction site. No permanent
stays for `anyhow`-constructed errors. Changes stay uncommitted for
review until the user explicitly asks for a commit.

Compliance rule (enforced, no bypass): production code MUST NOT
construct user-facing errors via `anyhow::Error::new`, `anyhow::bail!`,
`::anyhow::bail!`, `.context`/`.with_context`, or bare literals.
Every failure site builds its keyed `Diagnostic` through a single
conversion owner (ctor taking a typed source, or a `from_anyhow` /
`lift_dispatch_error`-style lossless lift that reclaims the first
keyed `Diagnostic` in the chain and replays outer frames via native
`with_contexts`). `anyhow` survives ONLY as the transport type at a
named foreign/macro/thread boundary (`From<Diagnostic>`,
`anyhow::Error::from(diag)`, `Ok(f(...)?)` bridges), with a keyed
owner on at least one side. `&anyhow::Error` ctor params are NOT
compliant: replace with typed-source ctors or `from_anyhow`-style
lifts. Magic strings are never acceptable.

Legend: `- [ ]` open, `- [x]` done, `- [!]` stay (closed as permanent).
Stays are BANNED for `anyhow`-constructed user-facing errors under
the compliance rule above: no new `- [!]` may be added for a
construction site, and all prior `- [!]` construction closes are
revoked to `- [ ]` until converted.
Gates per bulk: `cargo test` green, `cargo clippy` no new warnings,
`rustfmt --edition 2024` clean on touched files. Batches stay
file-sized; one plan-log entry per bulk in
`.opencode/plans/diagnostics-unification.md`.

## A. Mechanical bulks

### A1. `core/exec/handlers.rs` leaf-to-root flips (~284 sites, 61 fns)
All sites already use keyed ctors; flip signatures to
`DiagnosticResult`, anyhow parents hold via blanket `From`
(`Ok(f(...)?)` at boundaries). Blocked only at the top by B1.

- [x] H1 archive cluster (58): `collect_archive_tree`,
      `append_archive_tree`, `archive`, `resolve_archive_src`,
      `unarchive`
- [x] H2a read/write cluster (30): `write`, `append`, `read`,
      `read_line`
- [x] H2b fs-ops cluster (35): `symlink`, `remove`, `mkdir`,
      `set_executable`, `ls`, `install`, `append_line`,
      `push_into`, `copy`, `copy_git`, `place_file_in_dir`,
      `link_base_name`
- [x] H3 run cluster (41): `run`, `run_argv`, `run_pty`,
      `resolve_run_exec_argv`, `flatten_exec_value`,
      `resolve_io_streams`, `top_level_flow`,
      `drain_stdin_bounded`, `exact_stdout_bytes`,
      `tty_request`, `resolve_pipe_handle`
- [x] H4 call/dispatch cluster (29): `execute_call_entry`,
      `resolve_call_entry`, `gate_call`, `block_value`,
      `build_script_entry`, `for_loop`, `while_loop`,
      `dispatch_break`, `dispatch_continue`, `with_io_block`,
      `exit`, `workdir`, `sleep`
- [x] H5 async cluster (29): `assign_capture`,
      `dispatch_async_block`, `dispatch_assign_async`,
      `resolve_task_entry`, `resolve_task_entry_by_id`,
      `dispatch_await`, `dispatch_await_capture`,
      `await_task_entry`, `dispatch_cancel`, `disarm_deadline`,
      `isolated_inherit_env`
- [x] H6a assert cluster (35): `assert_equality`,
      `assert_contains`
- [x] H6b replace/prompt cluster (18): `replace`, `prompt`,
      `bind_prompt_var`

### A2. `core/exec/import.rs` boundary returns (9 sites)
- [x] Flip with B1: `import_unknown_function`,
      `import_stateful_harvest`, `import_type_collision`,
      `import_flow_crosses_boundary` x2, `import_unknown_type`
      host-module probe, `nested_cause`
- [x] `pop_scope` `anyhow::Error::from` shim (standard interop;
      drops when B1 flips)
- [x] `import_const_forward_failed` (needs B5, not B1;
      done in B5: `resolve_const_ref` propagates natively)

### A3. `core/exec/mcp.rs` (4 sites)
- [x] Flip with B1: `mcp_export_type_unknown`,
      break/continue/return-outside

### A4. `core/exec/mod.rs` public runner API
- [x] BREAK/CONTINUE/RETURN-outside returns (`finish_run`
      flips to `DiagnosticResult`; 3 outer
      `anyhow::Error::new(...)` wrappers dropped).
- [x] `run_steps_with_context*` family. B1 decision applied
      (public API flips to `DiagnosticResult`; CLI/mcp/doc-tests
      callers hold via `From`, `finish_run` native `?` with no
      caller changes; `error_with_snapshot`/
      `enrich_lazy_error` Diagnostic-outer), then mechanical.

### A5. `oxdock-build` fn flips (dep stays; see below)
- [x] Flip remaining fns to `DiagnosticResult`, dropping the
      `anyhow::Error::new(ctor(...))` construction sites
      (`assets.rs` 18 sites already use foreign-error ctors;
      `lib.rs` already anyhow-free)
- Note: the `anyhow` dep CANNOT yet be dropped: the
  `build.*` ctors take `reason: &anyhow::Error`
  (`diagnostics.rs:26-241`), and that non-compliant surface
  converts per Section C/D (typed sources or `from_anyhow`
  lifts once `oxdock-embed` converts). Any `&anyhow::Error`
  in a signature requires `anyhow` in `[dependencies]`;
  removal would fail `cargo check` with unresolved crate.
  `oxdock-build` therefore stays in Section C's interim
  carrier list, open until zero construction sites remain.

### A6. `oxdock-mcp/server.rs` (5 sites)
- [x] Flip with B1: `session_lock_poisoned_reload`,
      guard-workspace/script-root, `export_no_entries`,
      status-name-reserved

## B. Decisions (record outcome on the Decision line)

- [x] B1 `execute_steps` keystone. Settle together: `step_error`
      Diagnostic-native (position via `with_span` sync),
      `error_with_snapshot` renderer (`core/exec/mod.rs:168`),
      `ThreadJoinHandle::reemit_error` + panic capture
      (`steps.rs:84,135`), `BackgroundHandle`/`ThreadHandle`
      over `Diagnostic`, `ExitStatus`-over-`Diagnostic`
      (Display is platform-specific, never hardcode).
      Unlocks A1-A4, A6, all of A2 except const-forward.
      Decision: Approved incremental. `step_error` attaches
      `Span` via `with_span` on reclaimed `Diagnostic` and keeps
      the `step N` message prefix byte-identical during migration.
      Keyed failures keep their own diagnostic as the head error
      with the snapshot section attached via native
      `Diagnostic::with_snapshot` provenance (frames replayed via
      `with_contexts`, exit code attached only when the chain
      lacks one); `dsl.eval.snapshot_context` is reserved for
      unkeyed fallbacks. `ThreadJoinHandle`
      stores `Diagnostic` (`Clone` removes flatten re-emit) with panic
      payloads behind `dsl.eval.async_thread_panicked`.
      `BackgroundHandle` flips to `DiagnosticResult` now (process crate
      already depends on diagnostics, no cycle); `ProcessManager`
      run/spawn surface stays anyhow until B2. `ExitStatus` ctors
      migrate to numeric code fields via one `describe_exit_status`
      helper, never hardcoded `Display`.
       (B1i amendment: the `BackgroundHandle` flip additionally
       requires Diagnostic-native storage for the multi-frame
       `step N` call path. `step_error` still chains outer frames
       as anyhow `.context` layers and
       `ThreadJoinHandle::reemit_error` replays `thread_context`
       the same way, which cannot cross a `DiagnosticResult`
       boundary. The flip bulk must add frame storage on
       `Diagnostic` itself and route `thread_context` plus the
       step wraps through it; the "waiting only on the span sync"
       premise in B1f/B1g is corrected accordingly.)
- [x] B2 `ProcessManager` trait (`contract.rs`,
      `shell_manager.rs`, `mock.rs`, `synthetic.rs`,
      `child.rs`). Flip trait to `DiagnosticResult` (the
      anyhow-at-the-sys-boundary permanent option is revoked
      under the compliance rule).
      Decision: Flip approved. Every failure mode on the run/spawn
      surface is already keyed (`run_command_failed`,
      `run_bg_capture_unsupported`, miri `*_unsupported_miri`,
      `run_exec_requires_argv`, lock-poison pair); the generic
      lifts already exist (`from_anyhow` reclaims keyed payloads
      and names the rest `synthetic_failed`, used by `builder.rs`
      the same way); the rest of the surface already returned
      `DiagnosticResult` (`BackgroundHandle` per B1k,
      `CommandBuilder`, `apply_ctx`, `direct_cmd`,
      `spawn_child_with_streams`); only 2 core call sites
      (`handlers.rs` spawn arms) bridge via `anyhow::Error::from`.
      `child.rs` converts per reopened B9 (no accept-as-is)
      and `expand.rs` `PlaceholderCall` gains a keyed owner or
      lossless lift at the external-crate boundary per the
      compliance rule, so the `anyhow` dep drops when zero
      `anyhow::` construction sites remain: Section C tracks
      `oxdock-process` open until then.
- [x] B3 `RemoteRunner` trait + `TransferStage`
      (`net session.rs` 36 sites, `core/remote.rs`
      `run_remote_block`). Redesign REQUIRED under the
      compliance rule: close-as-permanent is revoked.
      Concrete-error params that flatten chained
      `RpcServiceError`/`FrameEncodeError` io are NOT an
      excuse to keep `anyhow` construction: introduce the
      typed-error redesign (keyed ctors with typed sources +
      lossless `from_anyhow`-style lift, same shape as H1/H5/H6b
      and A5/B6) so every site builds a keyed `Diagnostic`.
      Decision: REOPENED. No permanent stay; redesign then
      convert, with reclaim + frame-preservation pins.
- [x] B4 `oxdock-fs` conversion (~200 sites: `io.rs` 68,
      `backend.rs` 37, `copy.rs` 27, `git/` 27, `install.rs`
      12, `path.rs` 10, ...). Permanent exclusion is REVOKED
      under the compliance rule (affirms-#345 close is
      rescinded for this plan). Required path: (b) move shared
      keyword constants to a leaf crate to break the parser
      cycle, then standard bulk conversion to keyed ctors +
      `DiagnosticResult`, file-sized bulks with the A1 pattern.
      No literals ship; no `anyhow` construction remains.
      Decision: REOPENED. Convert; exclusion is not an option.
      Outcome (2026-11-28): COMPLETE via B4a-B4l; every fs
      production file returns `DiagnosticResult`.
- [x] B5 `ForwardError` redesign (small, self-contained, no
      input needed): `chase_const_forward` ->
      `DiagnosticResult`; unblocks `import_const_forward_failed`
      + `check_ctx_wrap` sites (`import.rs`, `static_check.rs`
      :1022,:5166).
      Decision: Approved. Small bulk, runs after B1 with no
      further input.
- [x] B6 `oxdock-utils/tar.rs` pack/unpack (3 sites): needs io
      ctors + `apply`-callback migration design first.
      Decision: Deferred design → executed. Two io owners
      (`tar.pack.failed`, `tar.unpack.failed`, verbatim like
      `build.operation.failed`) plus lossless `from_anyhow`
      (mirroring `lift_dispatch_error`); the `apply` callback
      stays `anyhow::Result` (callers span interim-carrier
      crates `cli` + net-plugin), lifted via `from_anyhow`, the
      sanctioned external-boundary shape (H1/H5/H6b).
- [x] B7 Closure cascade: `write_stdout`/`write_stderr`
      (`core/io.rs:368,392`) + 10+ inline closures in
      `handlers.rs`/`remote.rs`. Flip as one cascade with
      callers, inside B1's blast radius.
      Decision: Approved as a B1 cascade. Flips together with
      callers inside B1, not as a separate bulk.

## C. Per-crate closure (grep `anyhow::` paths -> keyed owner or
lossless lift -> remove dep -> gates; `&anyhow::Error` ctor params
do NOT count as closure)

- [x] `oxdock-diagnostics` (anyhow dev-only already)
- [x] `oxdock-pty` (CLOSED 2026-11-29: verified lift-only;
      zero `&anyhow::Error` ctor params in src; production is
      4 `from_anyhow` lifts in `run.rs` (the requested
      lossless-lift shape) plus the `from_anyhow` owner;
      remaining `anyhow::` paths are the lift signature
      itself plus test-only `anyhow!`/`Error::new` fallback
      pins; dep retained for the portable-pty foreign
      boundary, same basis as the prior retention note)
- [ ] `oxdock-process` (REOPENED: B2 flipped the trait but
      `from_anyhow` owners stay while the external
      `expand.rs` `PlaceholderCall` boundary remains
      (entangled with the `PureFn`/func-macro redesign,
      own D bullet); dep drops only at zero `anyhow::`
      paths. DONE since reopen: B9 `cfg(windows)`
      `child.rs` (typed `job_assign_io_failed`, shell
      passthrough), Miri `synthetic.rs` backend (all 11
      helpers native: 5 fallible to `DiagnosticResult`,
      6 infallible to plain values, 8 boundary lifts
      deleted); `&anyhow::Error` ctor params zero
      workspace-wide)
- [x] `oxdock-pipe` (zero `anyhow` paths in src, no dep;
      trivially clean)
- [x] `oxdock-build` (CLOSED 2026-11-29: 2 concrete-type
      `from_anyhow` lifts replaced with typed-source ctors;
      zero `anyhow::` paths in src; production dep dropped,
      `anyhow` retained dev-only for the integration-test
      `Result` convenience, same basis as `oxdock-diagnostics`.
      `emit_module_failed(&syn::Error)` (`build.assets.emit_failed`,
      syn text verbatim) owns `assets.rs:237` (`syn::Result`
      from `oxdock_embed::emit_embed_module`);
      `dir_entry_type_failed(&std::io::Error)`
      (`build.assets.dir_entry_type_failed`, io text verbatim)
      owns `assets.rs:659` (`io::Result` from
      `DirEntry::file_type`); `from_anyhow` deleted with its
      reclaim tests; 6 `assets.rs` unit-test fns to
      `DiagnosticResult`; see log)
- [x] `oxdock-utils` (CLOSED 2026-11-29: verified lift-only;
      `pack_failed`/`unpack_failed` take `&Diagnostic`;
      zero `anyhow::Error::new`/`bail!` in `tar.rs`
      production; production is `pack_from_anyhow`/
      `from_anyhow` lifts plus the `apply`
      `anyhow::Result` callback boundary (sanctioned B6);
      remaining `anyhow::` paths are the lift signatures
      plus test-only `anyhow!` fallback pins)
- [ ] Interim carriers, NOT permanent (anyhow survives ONLY as
      the transport type with a keyed owner on at least one
      side; every crate below must reach zero `anyhow::`
      construction sites, then drop the dep): `core`, `parser`,
      `cli`, `mcp`, all three plugins, `oxdock-build` (per
      bullet above), `oxdock-utils` (per bullet above),
      `oxdock-pty`, `oxdock-process`, `fs` (per reopened B4),
      `embed` (per reopened D item below)

## D. Reopened conversions (no permanent stays)

Compliance note: NO user-facing `anyhow` construction site may
be recorded here as final. Every item below is either (a) a
pure-transport read with a keyed `Diagnostic` owner on at least
one side, or (b) REOPENED as required conversion work. The
prior "permanent / accept-as-is / won't-fix" closes are revoked.

- [ ] `exit_code_of(&anyhow::Error)` (REOPENED: migrate every
      call site to `exit_code_of_diag(&Diagnostic)`; the anyhow
      carrier read survives ONLY until the last transport is
      keyed, then the `&anyhow::Error` walker is deleted)
- [x] `check_value_at` / `tag.rs` generated extractors
      (CLOSED 2026-11-29: `check_value`/`check_value_at` to
      `DiagnosticResult` with 3 new `dsl.type.*` ctors
      (`type_mismatch_at`, `record_missing_field`,
      `record_unknown_field`, messages byte-identical to the
      retired `bail!` bytes); 4 markdown
      `toc_option_check_failed` sites are keyed passthroughs
      (`from_anyhow` deleted with its reclaim tests);
      core `typing`/`args`/`native`/`state` sites drop
      `lift_dispatch_error`; func-macro generated `?` arms
      unchanged (blanket `From`, owned by the func-macro
      bullet); the `diagnostics-unification.md:2957`
      FOLLOW-UP file does not exist in this repo, so no
      second close can land; see log)
- [ ] `#[oxdock_func]` fns everywhere + func-macro
      `::anyhow::bail!` codegen (REOPENED: macro must emit
      keyed `Diagnostic` construction + `DiagnosticResult`
      signatures; the 11 codegen sites in `oxdock-func-macro`
      convert, no `bail!` remains. Design: Section G;
      bodies migrate BEFORE the macro flips, so no leaf
      rework: existing keyed ctors and `DiagnosticResult`
      flips are consumed, not replaced)
- [x] `russh Handler::Error = anyhow::Error`
      (CLOSED 2026-11-30: assoc types stay ONLY because the
      foreign trait names them (`auth.rs:93` server `Handler`,
      `runtime.rs:257` client `Handler`); all 27 production
      `anyhow::Error::new(keyed_ctor(...))` sites (5 in
      `auth.rs`, 22 in `funcs.rs`) converted to the
      sanctioned transparent transport
      `anyhow::Error::from(...)` (byte-identical: same
      outermost payload, no new frame); zero
      `anyhow::Error::new`/`bail!` in plugin production
      (verified by scan); `runtime.rs` dial/auth/channel
      paths already lift via `from_anyhow` reclaim +
      keyed ctors; `keys.rs` `is_io_kind(&anyhow::Error)`
      chain-walker stays (not a ctor, transport read);
      `anyhow::Result` fn signatures stay under the
      func-macro bullet; see log)
- [x] `macro_input.rs` proc-macro boundary (CLOSED 2026-11-29:
      `walk` infallible (`-> ()`, 9 call sites), 
      `script_from_braced_tokens` infallible (`-> String`),
      `split_modules_prefix` + 4 `parse_braced_tokens*` to
      `DiagnosticResult` via new `dsl.macro_input.parse_failed`
      fallback (pre-rendered `ParseError` text verbatim, the
      only lossless payload through the `syn::Error` string
      channel); `anyhow` moved to `[dev-dependencies]`
      (zero `anyhow::` paths in production `src`); callers:
      `oxdock-macros` 2 sites drop dead `map_err`
      (format strings unchanged, byte-identical),
      `fuzz_parity` helper holds via `From`, `parity_harness`
      `.and_then` to `.map`, 14 unit + 11 integration
      `.expect` removals; see log)
- [x] `oxdock-embed` gather fns (CLOSED 2026-11-29: flipped to
      `DiagnosticResult` with keyed `embed.gather.*` ctors, zero
      `anyhow` paths, dep dropped; build caller verbatim, see
      log)
- [x] `PumpDownstreamClosed` sentinel + pump thread fns
      (CLOSED 2026-11-29: keyed `std_pump_downstream_closed`
      ctor + `KEY_STD_PUMP_DOWNSTREAM_CLOSED` const; 9
      `TextPumpState` fns to `DiagnosticResult`; sentinel
      struct + `Display`/`Error` impls deleted; zero
      `anyhow::Error::new` sentinel, guards are key
      comparisons; see log)
- [x] `eval_int_arg_resolve` + `std_pipe_{read,create}_failed`
      (CLOSED 2026-11-29 as D2: ctors already typed-source
      `&Diagnostic`, call sites verbatim, zero adapters, see
      log; inners keep sourced `os_pipe_creation_failed`)
- [x] CLI help/version `bail!` (CLOSED 2026-11-30 as
      verify-and-close, zero code changes:
      `Options::parse` `--help`/`-h` returns
      `errors::help_requested()` (`cli.help_requested`,
      full usage text byte for byte) and
      `--version`/`-V`/`-v` returns
      `errors::version_requested()` (`cli.version_requested`,
      version line byte for byte); `run()` matches on
      `err.key()`, never string comparison, printing the
      message and exiting 0; production scan finds zero
      `anyhow::anyhow!`/`bail!`/`Error::new`/`.context()`
      across all CLI `src` files; tests pin both keys;
      see log)
- [x] Out of scope, transport-only: test-only crates
      (CLOSED 2026-11-30 as verify-and-close, zero code
      changes: audit proves every `anyhow` construction
      site is harness-internal, never DSL user-facing;
      `logic-tests` `lib.rs` 25 + `ast_runner.rs` 50 sites
      are spec-loading/fixture-setup/expectation-mismatch
      failures surfaced to repo developers via
      libtest-mimic, `mock_remote.rs` 8 sites stay anyhow
      internally per the B3b test-mock rule (single
      trait-boundary conversion via `mock_failed` +
      `ExitRequest` chaining), `ast_runner.rs:157` wraps
      recorded text only to feed the `&dyn Display`
      `assert_error_matches` comparison,
      `fixture`/`recording.rs`/`doc-tests`/`xtask` hold
      zero construction sites (`fixture` `anyhow` hits
      are `Result`/`Context`/`ensure` imports plus version
      pins inside generated manifest text, i.e. fixture
      data); zero `Error::new`/`::bail!` in any test
      crate; keyed pins byte-identical by construction
      (text comparison) and green; see log).
      Dev tooling (`xtask`, render tooling) is exempt
      from the production `DiagnosticResult` conversion
      and dep-removal rule, but MUST NOT introduce new
      user-facing `anyhow` construction sites.
- [x] B9 Windows-only code (CLOSED 2026-11-30, REVISED
      same day per review: the close stands, but on a
      corrected basis. `assign_job` returns
      `DiagnosticResult<OwnedHandle>`; `maybe_reexec_shell_to_temp`
      returns `DiagnosticResult<()>` with 6 keyed ctors
      (`determine_current_exe` typed `&std::io::Error`,
      `guard_system_temp_dir`/`construct_temp_shell_path`/
      `copy_shell_runner`/`spawn_shell_from` typed
      `&Diagnostic`, plus parameterless
      `shell_temp_missing_parent`), all `#[cfg(windows)]`
      matching the gated call site; `job_assign_failed`
      is used and natively pinned, and the reexec keys ride
      `cfg(windows)`-gated uniqueness entries. The review
      correctly rejected the prior "sanctioned transport,
      same basis as B6/C4" claim for the
      `from_anyhow(io_err.into())` round-trips: concrete
      `std::io::Error` erasure with no `anyhow`-returning
      boundary behind it is the exact pattern rejected in
      `oxdock-build`, not a B6/C4 lift. Eliminated: new
      typed `job_assign_io_failed(op, &std::io::Error)`
      owns both `assign_job` sites (byte-identical:
      native test pins full equality against the retired
      chain), and the windows shell spawn is a direct
      keyed passthrough (`CommandBuilder::spawn` already
      returns `DiagnosticResult`, so the old code was a
      transport echo). `cargo check --target
      x86_64-pc-windows-{msvc,gnu} --all-targets` clean;
      OS paths verify on Windows CI; see log)
      (B3/B4 tracked solely in Section B above, not duplicated
      here.)

## E. Suggested order

1. Decide B1 -> unlocks A1-A4, A6, A2. (done)
2. B4 conversion: keyword-constant leaf move, then file-sized
   fs bulks to keyed ctors (no exclusion).
3. B2/B3/B9 end-state: process + net session + windows code to
   `DiagnosticResult` with lossless lifts (no accept-as-is).
4. Run bulks (H1-H6b file-sized), B5/B6 designs, B7 inside B1.
   (done)
5. Section C per-crate closure: zero `anyhow::` construction
   sites per crate, then drop the dep. `&anyhow::Error` ctor
   params do not count.
   (Amended 2026-11-30: the func-macro design in Section G
   should have preceded the leaf bulks. It did not
   invalidate them — G0-G3 consume the keyed ctors and
   `DiagnosticResult` flips as prerequisites — but the
   macro-first order would have skipped the interim
   bridges (`lift_dispatch_error` + adapters) that G3 now
   deletes. No leaf rework required.)
6. Section D converted, not recorded: every item above becomes
   `[x]` by conversion; future audit reads zero `anyhow::`
   construction sites in src, zero open items.
7. Section F literal centralization per-crate bulks (after
   C-bulks land, so renames don't collide with ctor flips).

## G. func-macro migration design (linchpin; added 2026-11-30)

End state: generated `#[oxdock_func]` closures return
`::oxdock_core::DiagnosticResult<Value>` and construct only
keyed `Diagnostic`s; `PureFn`/`NativeFn` are
`DiagnosticResult`-typed; ~120 decorated bodies return
`DiagnosticResult`; dispatch callers (`args.rs:565,1959`,
`handlers.rs` loop/call bodies) drop `lift_dispatch_error`;
`exit_code_of(&anyhow::Error)` + `lift_dispatch_error`
deleted; `PlaceholderCall` flips; `oxdock-process` dep
drops. No leaf rework: existing keyed ctors and
`DiagnosticResult` flips are consumed, not replaced
(see phases).

Blast radius (measured): 11 codegen `::anyhow::bail!`
sites (`lib.rs:671,688,726,744,751,846,860,874,890`
extractor mismatches + `1788,1799` arity checks; all share
the `{FUNC}()` prefix shape); 3 generated closure
signatures (`invoke` stateful/pure/template-twin, all
`-> ::anyhow::Result<Value>`); `const_mutation_error`
(`state.rs:64`, `anyhow::Error` return, used by the
generated frozen-guard); ~120 decorated bodies
(`native.rs` 80, ssh `funcs.rs` 13, net `funcs.rs` 9,
markdown `funcs.rs` 4, core misc + tests); 2 `Fn` type
aliases (`native.rs:874,877`); dispatch bridges on top.

Key insight (migration direction): `Diagnostic` -> `anyhow`
is a lossless blanket `From` (transparent box,
reclaimable), while `anyhow` -> `Diagnostic` needs a
reclaim lift. So bodies flip FIRST with zero bridges
(native `?` into still-`anyhow` closures via `From`),
and the macro flips LAST. This order is what makes the
leaf bulks prerequisite work rather than rework.

Phases (each with standard per-bulk gates):

- G0 codegen construction sites, zero body changes.
  New keyed family for the 11 extractor/arity sites,
  byte-identical messages (one family, `{FUNC}()`
  prefix shape; exact keys per implementing bulk, e.g.
  `dsl.func.arg_*`; pins on every message). Macro emits
  `return Err(::anyhow::Error::from(ctor(...)))`
  (transparent transport, russh-bulk pattern, no new
  frame) instead of `::anyhow::bail!`. `tail` becomes
  `Ok(#ident(...)?)` (behavioral no-op for both body
  types; enables Phase 1). `const_mutation_error`
  returns `Diagnostic` directly (`eval_const_mutation`
  verbatim). Frozen-guard emission shape is pinned:
  the macro emits
  `return Err(::oxdock_core::const_mutation_error(...))`
  with NO `::anyhow::Error::from` wrapper (current
  `lib.rs:644` shape, unchanged by G0); it compiles in
  G0-G1 via `From<Diagnostic> for anyhow::Error` and in
  G2 natively, so the frozen-guard needs no second touch.
  Macro's own proc-macro internals (`anyhow::Result`,
  `syn::Error` paths) stay: build-time tooling, not
  DSL errors.
- G1 bodies file-by-file to `DiagnosticResult`
  (native.rs in file-sized bulks like B4a-B4l; plugins
  per crate; core misc; tests with their files).
  Interiors convert like the H-bulks; `?` on native
  callees rides without bridges; `?` on
  still-`anyhow` callees holds via existing keyed
  owners/lifts. Closure signatures untouched.
- G2 signature flip. Prerequisite: `pub use
  oxdock_diagnostics::DiagnosticResult;` at the
  `oxdock-core` crate root (`lib.rs`, alongside the
  other cross-crate `pub use`s) — verified 2026-11-30
  that `::oxdock_core::DiagnosticResult` resolves
  nowhere today (root only re-exports `exec::*`,
  `oxdock_parser`, `ProcessManager`), so without this
  the generated `-> ::oxdock_core::DiagnosticResult<Value>`
  fails to compile in every plugin and macro-consumer
  crate. Then: macro emits the `DiagnosticResult`
  closure return + plain `#ident(...)` tails;
  `PureFn`/`NativeFn` flip; dispatch callers drop
  `lift_dispatch_error` to native `?`;
  `placeholder_resolver` rides native
  (`PlaceholderCall` flips with it); `exit_code_of`
  call sites migrate to `exit_code_of_diag`.
- G3 deletion. `lift_dispatch_error`,
  `exit_code_of(&anyhow::Error)`, orphaned
  `from_anyhow` owners, and the `anyhow` deps whose
  `anyhow::` paths hit zero (process; core keeps
  transport only while foreign boundaries remain).

Pins: every G0 message byte-identical (conformance
suites hold them); G1/G2 behavior-preserving (full
`cargo test --workspace` per bulk); G3 zero
`anyhow::Error::new`/`bail!`/`.context` in production
`src` outside sanctioned foreign/callback boundaries.

## F. Literal centralization (func labels / key prefixes)

Scope: every shared, compared, or renamed string behind a
named constant, per module (same shape as the established
`FIELD_*` / `OPT_*` pattern). `FIELD_*` and `OPT_*` are
done; this section covers what is still inline: DSL func
labels (`"SSH_EXEC"`, `"RUN"`, ...), diagnostic key
prefixes, and any other literal compared or renamed as a
unit. Explicitly out of scope (never constants):
`format!` message templates (owned rendering inside
ctors), DSL fixture scripts and doc-tests (inline text is
the artifact under test), and single-use literals (a
constant used once is indirection, not ownership).
Batches stay file-sized with the standard per-bulk gates.

- [x] `oxdock-ssh-plugin` func labels (`FUNC_EXEC`,
      `FUNC_CONNECT`, `FUNC_SERVE`, `MODULE_SSH`; F1,
      2026-11-29; single-use labels, message templates, type
      names, and doc examples stay inline per exemptions)
- [x] `oxdock-markdown-plugin` func labels (F2,
      2026-11-29: `TOC_FORMAT_TREE`; everything else assessed
      out per exemptions, see log)
- [x] `oxdock-net-plugin` func labels + key prefixes (F3,
      2026-11-29: `MOD_*`/`FUNC_*` in `endpoints.rs`; short
      bases, single-use labels, messages, type names, doc
      examples, and test pins stay inline per exemptions)
- [x] `oxdock-core` exec func labels + key prefixes (F4,
      2026-11-29: `import.rs` normalized to `KEYWORD_*`; rest
      already centralized, see log)
- [x] `oxdock-parser` remaining literals (past `KEYWORD_*`;
      F5, 2026-11-29: `WORKSPACE_*` root labels, see log)
- [x] `oxdock-process` / `oxdock-pty` / `oxdock-build` /
      `oxdock-utils` / `oxdock-fs` / `oxdock-mcp` /
      `oxdock-pipe` / `cli` / `embed` labels + prefixes (F6,
      2026-11-29: full audit, zero code changes, see log)

## Log

- B1a (2026-11-26): keystone helpers without signature flips.
  Added `exit_code_of_diag`, `exit_status_code`,
  `describe_exit_status` (`core/exec/exit.rs`); new ctors
  `eval_async_thread_panicked`, `eval_run_snapshot_context`;
  normalized 4 `ExitStatus` ctors to the shared helper;
  flipped `ThreadJoinHandle` to store `Diagnostic` (clone re-emit,
  panic via new ctor, `ExitRequest` re-attached only when the
  chain lacks one); updated `async_failure_bubbles_status`
  assertion for numeric status. Gates: `cargo test -p oxdock-core
  --lib` 413 passed, `cargo clippy -p oxdock-core --all-targets`
  clean, `rustfmt --edition 2024` clean on touched files.
  Remaining B1: `step_error` span sync, `error_with_snapshot`
  Diagnostic outer, `BackgroundHandle` trait flip.

- B1a follow-up (2026-11-26): field-key constants for the B1
  family. Added `FIELD_ARGV`, `FIELD_CODE`, `FIELD_COMMAND`,
  `FIELD_DETAIL`, `FIELD_SNAPSHOT`, `FIELD_STATUS` at the top of
  `core/exec/diagnostics.rs` and replaced all 20 literal sites, so
  no new hardcoded keys ship with B1a. Mirrors the `FIELD_*`
  pattern in `oxdock-process`, `oxdock-fs`, and the net plugin.
  Full key-constant migration (reason 99x, path 49x, etc.) stays a
  later bulk. Gates: `cargo test -p oxdock-core --lib` 413 passed,
  clippy clean, rustfmt clean.

- B1b (2026-11-26): review amendments. `ThreadJoinHandle::reap`
  reclaims wrapped diagnostics via `e.chain().find_map` clone
  instead of outermost-only `downcast`, so `.context(...)`
  wrappers no longer strip key/span/fields; genuinely unkeyed
  errors keep the `eval_dispatch_failed` fallback. Exit-status
  schema split: the 4 exit ctors emit `code` when
  `exit_status_code` returns `Some`, `status` (platform
  rendering) only on signal termination; `async_failure_bubbles_status`
  asserts the exact `"exited with status 7"` contract. Field
  constants completed in every touched constructor
  (`FIELD_DECLARES`, `FIELD_GOT`, `FIELD_REASON`, `FIELD_STEP`,
  `FIELD_TARGET`, `FIELD_TASK`, `FIELD_VAR`, `FIELD_YIELD`;
  `FIELD_` constructors verified literal-free). Plan hygiene:
  duplicate B2 line removed, B2/B3/B4/B5/B6/B7 decisions
  recorded, log dates corrected. Gates: `cargo test -p oxdock-core`
  413 + 629 + 12 + 2 passed, clippy clean, rustfmt clean.

- B1c (2026-11-26): second review amendments. `reap` also
  captures outer context text above the reclaimed diagnostic
  (`thread_context`, `": "`-joined, re-applied as one anyhow
  layer) so `step N` location survives until the `step_error`
  span sync; fallback uses new `eval_dispatch_failed_owned`
  (owned chain rides as `with_source` via
  `into_boxed_dyn_error`). `reemit_error` attaches `ExitRequest`
  via `with_source` only when sourceless, else relays at the
  anyhow carrier layer (pre-B1 shape), never clobbering an
  existing source. Plan: B3/B4 marked `- [!]` with Section D
  stay entries. Tests: 4 `thread_handle_tests` (panic key,
  wrapped key + outer text, sourceless key + exit, sourced
  text + exit) and 2 exit-field schema tests (numeric `code`,
  Unix signal `status`). Gates: `cargo test -p oxdock-core`
  419 + 629 + 12 + 2 passed, clippy clean, rustfmt clean.

- B1d (2026-11-26): third review amendments, lossless chaining.
  `ExitRequest` gains an optional chained source
  (`new`/`with_source`/`code()`; equality ignores the source,
  mirroring `Diagnostic`) so an exit code attaches behind a
  diagnostic without dropping its cause: chain is
  `Diagnostic` -> `ExitRequest` -> prior cause, and both
  `exit_code_of` walkers match the request node directly.
  `Diagnostic::shared_source` exposes the `Arc` cause for
  re-chaining. `reemit_error` has no destructive branch left:
  key, span, fields, exit code, and original source all survive
  as typed nodes, which also keeps it working once
  `BackgroundHandle` flips to `DiagnosticResult`. `reap` skips
  `ExitRequest` nodes when capturing outer frames (no text
  duplication) and `thread_context` is now `Vec<String>`
  replayed innermost-first, preserving individual frames.
  `eval_dispatch_failed_owned` keeps the chain through a
  source-forwarding adapter (`into_boxed_dyn_error` was proven
  to erase downcasting per anyhow's own docs). Tests replaced
  the false-positive with `sourced_diagnostic_keeps_key_source
  _and_exit_code` (truly sourced fixture, all three asserts
  structural) plus an unkeyed-fallback test; wrapped-context
  test now pins ordered frames. Section C permanent carrier
  marked `- [!]`. Gates: core 421 + 629 + 12 + 2, diagnostics
  8, cli `process_exit_code`, net-plugin 38, clippy clean,
  rustfmt clean.

- B1e (2026-11-27): fourth review amendments, no-duplication
  relay. Removed `OwnedAnyhow` / `eval_dispatch_failed_owned`:
  the adapter violated the `Error` display/source contract
  (message already holds `{reason:#}` while the source
  re-rendered `{:#}` and re-yielded the chain head, tripling
  `{err:#}`). Unkeyed threads now use `eval_dispatch_failed(&e)`
  (sourceless, like every other foreign boundary). Bare
  `ExitRequest` threads relay cleanly: `reap` stores outer
  frames with `thread_error = None`, `reemit_error` branches on
  `(error, exit)` with a direct `ExitRequest::new(code)` arm,
  and `try_wait`/`wait` trigger on either slot. Tests pin
  `{err:#}` exactly (sourced `cancelled: EXIT 7: gone`,
  unkeyed `step 3: denied`, bare `step 2: EXIT 7`) plus a
  no-`Diagnostic` assert on the bare path. Gates: core
  422 + 629 + 12 + 2, diagnostics 8, cli `process_exit_code`,
  net-plugin 38, clippy clean, rustfmt clean.

- B1f (2026-11-27): keyed exit diagnostic (H4 share). Added
  `eval_exit_requested(code)` (`dsl.eval.exit_requested`,
  message byte-identical to the historic carrier, `code` field,
  no source so `{err:#}` renders once). Both exit-code walkers
  recognize it (field read) alongside `ExitRequest`, so
  `handlers::exit` and the `ThreadJoinHandle` bare-exit arm now
  relay the keyed diagnostic instead of the bare request.
  Bare-exit test now asserts the key + `code` field + single
  `{err:#}`; new walker test pins sourceless carry and context
  passthrough. `BackgroundHandle` trait flip sequenced after
  `step_error` span sync within B1: outer `thread_context`
  frames have no Diagnostic-native slot until the span sync
  lands (folding them into the message would reintroduce
  flattening). Gates: core
  423 + 629 + 12 + 2, diagnostics 8, cli `process_exit_code`,
  net-plugin 38, clippy clean, rustfmt clean.

- B1g (2026-11-27): review hardening of the B1f carrier
  change. Single-owned the exit-requested predicate:
  `KEY_EVAL_EXIT_REQUESTED` sits beside `FIELD_CODE` in
  `diagnostics.rs`, and `eval_exit_requested_code` owns the
  key-plus-field read; both walkers in `exit.rs` delegate, so
  no literals remain in production code. CLI regression test
  now covers the keyed carrier (`eval_exit_requested(3)` bare
  and under context), proving `process_exit_code` without
  manual `ExitRequest` construction. Full gates: core
  423 + 629 + 12 + 2, diagnostics 8, cli 50 + integration 12,
  mcp 11 + 26 + 13, net-plugin 38, logic-tests all green
  (5 + 2 + 8 + 17 + 15 + 19 + 1 + 4 + 4 + 31 + 6 + 12 + 2 +
  19 + 11), clippy clean, rustfmt clean.

- B1h (2026-11-27): `cargo test --workspace` green, exit 0,
  zero `FAILED`, zero failed counts across every target. The
  two `error: unexpected argument
  '--invalid-oxdock-flag-xyz'` lines in filtered output are
  expected fixture stderr (`run_failure_reporting`
  buildtime-macro fixture plus `oxdock-core` commands
  `run_failure_reporting_*` tests), not failures.

- B1i (2026-11-27): `step_error` span sync. The position wrap
  now attaches `Span` natively via `with_span` on the reclaimed
  diagnostic (innermost wins: span-less only, `line_col` when
  `col > 0`, else `line_only`), while the `step N[,
  line L[, col C]]` text prefix stays byte-identical. Two paths:
  in-place `downcast_mut` fast path when the diagnostic is the
  outermost head, plus a wrapped-chain reclamation slow path
  (chain walk, outer non-request frames replayed as text, exit
  code re-attached typed, sources surviving the clone) for
  synthetic-inner/parsed-outer nesting, AWAIT re-emit frames,
  and helper-added contexts. Outer dispatch levels keep
  text-only chaining. Stale "until flips" comments updated;
  B1 Decision block amended (B1i amendment: the
  `BackgroundHandle` flip additionally requires
  Diagnostic-native frame storage; the "waiting only on the
  span sync" premise is corrected). New `step_error_tests`
  (6 tests) pin native attach, innermost-wins nesting, the bare
  prefix at zero coordinates, prespanned-head preservation,
  synthetic-inner/parsed-outer reclaim, and line-only spans.
  Gates on the actual diff: core 429 + 629 + 12 + 2,
  diagnostics 8, cli 50 + integration 12, mcp 11 + 26 + 13,
  net-plugin 38 + 38, logic-tests all green
  (5 + 2 + 8 + 17 + 15 + 19 + 1 + 4 + 4 + 31 + 6 + 12 + 2 +
  19 + 11 + 4 + 1 + 5 + 3 + 15),
  `clippy --workspace --all-targets` clean,
  `rustfmt --edition 2024 --check` clean.

- B1j (2026-11-27): snapshot provenance + Diagnostic-native
  frame storage. `Diagnostic` gains `contexts: Vec<String>`
  (outermost first; unwinding prepends later outer frames) and
  `snapshot: Option<String>`; `message()` stays pure. `Display`
  renders a `: `-joined prefix without a snapshot, and the
  failure-then-section chain rule with one (1-node plain,
  2-node `first (second)`, 3+-node `first (second)` plus a
  `causes:` block), matching `error_with_snapshot`. Keyed
  failures keep their own diagnostic as the head error with
  `with_snapshot` provenance; `dsl.eval.snapshot_context`
  (`eval_run_snapshot_context(failure, snapshot)`) is reserved
  for unkeyed fallbacks. `error_with_snapshot` formats
  `primary`/`rest`/`failure` only in the unkeyed branch. Gates
  (post-PASS execution): `cargo test --workspace` green (core
  432 + 629 + 12 + 2, diagnostics 12, cli 50 + 12, mcp
  11 + 26 + 13, net-plugin 38 + 38, logic-tests
  5 + 2 + 8 + 17 + 15 + 19 + 1 + 4 + 4 + 31 + 6 + 12 + 2 +
  19 + 11 + 4 + 1 + 5 + 3 + 15), `cargo clippy --workspace
  --all-targets` clean, `rustfmt --edition 2024 --check` clean
  on touched files.

- B1k (2026-11-27): `BackgroundHandle` -> `DiagnosticResult`
  flip. Trait methods (`try_wait`, `kill`, `wait` in
  `contract.rs`) plus all implementors (`ChildHandle`,
  `MockHandle`, miri `SyntheticBgHandle`, core
  `ThreadJoinHandle`, test `BlockingHandle`, logic-tests
  `RecordingHandle` with a new `oxdock-diagnostics` dep) return
  keyed diagnostics. `ThreadJoinHandle::reemit_error` returns
  `Diagnostic` directly with `thread_context` replayed via
  native `with_contexts` (no anyhow layers);
  `step_error`'s slow path replays outer frames the same way
  (`reclaimed.with_contexts(outer)`), keeping the `step N`
  text prefix byte-identical. Core poll sites bridge back with
  `.into()` / `anyhow::Error::new(diag)` at the unflipped
  `anyhow` boundaries; `shell_manager` wraps the wait failure
  for `run_wait_failed`. Child wait failures return
  `wait_failed` directly. Thread tests assert
  `exit_code_of_diag(&diag)` alongside `exit_code_of(&err)`.
  Gates (post-PASS execution): `cargo test --workspace` green
  (core 432 + 629 + 12 + 2, diagnostics 12, process 121, cli
  50 + 12, mcp 11 + 26 + 13, net-plugin 38 + 38, logic-tests
  5 + 2 + 8 + 17 + 15 + 19 + 1 + 4 + 4 + 31 + 6 + 12 + 2 +
  19 + 11 + 4 + 1 + 5 + 3 + 15), `cargo clippy --workspace
  --all-targets` clean, `rustfmt --edition 2024 --check` clean
  on touched files.

- B7 (2026-11-27): closure cascade (`write_stdout`/`write_stderr`
  in `core/exec/io.rs` plus all 10 inline closures in
  `handlers.rs`/`remote.rs`). Both helpers return
  `DiagnosticResult`; the `Os` arms return keyed
  `eval_write_live_pipe` directly, and closures propagate
  natively. Already-mapped sites (`read`, `expand`) drop the
  `anyhow::Error::new` wrapper around identical ctors. Bare
  writer ops (`echo`, `fail_message`, assert echo-backs, `ls`
  header, remote replay + flushes) map io failures through
  the new io-native `eval_stream_write_failed`
  (`dsl.eval.stream_write_failed`, `FIELD_REASON`, message is
  the failure verbatim), keeping the `step N: <reason>`
  rendering byte-identical with zero new `anyhow::Error::new`
  sites. No new keys beyond the one ctor. Gates (post-PASS
  execution): `cargo test --workspace` green (core
  432 + 629 + 12 + 2, diagnostics 12, process 121, cli
  50 + 12, mcp 11 + 26 + 13, net-plugin 38 + 38, logic-tests
  5 + 2 + 8 + 17 + 15 + 19 + 1 + 4 + 4 + 31 + 6 + 12 + 2 +
  19 + 11 + 4 + 1 + 5 + 3 + 15), `cargo clippy --workspace
  --all-targets` clean, `rustfmt --edition 2024 --check` clean
  on touched files.

- B5 (2026-11-27): `ForwardError` redesign.
  `chase_const_forward`/`chase_from` (`core/exec/native.rs`)
  return `DiagnosticResult`; all 9 failure sites build the
  `dsl.import.const_forward_failed` diagnostic through the
  single `forward_failed` conversion owner, with `ForwardError`
  `Display` kept as the sole wording owner (byte-identical
  messages by construction). The `impl std::error::Error`
  (which existed only to feed `anyhow::Error::new` at callers)
  is removed. `import_const_forward_failed` takes `&str`
  (pre-rendered text) and `check_ctx_wrap` takes `&Diagnostic`
  (joins via `{reason:#}`, same flattening as before), so all
  3 call sites (`import.rs` `resolve_const_ref`, two
  `static_check.rs` sites, all already `DiagnosticResult`)
  propagate with no `anyhow` wrap: three
  `anyhow::Error::new` sites eliminated. 4 pin tests updated
  to the new signatures; keys/messages unchanged. Gates:
  `cargo test --workspace` green (core 432 + 629 + 12 + 2,
  diagnostics 12, process 121, cli 50 + 12, mcp
  11 + 26 + 13, net-plugin 38 + 38, logic-tests
  5 + 2 + 8 + 17 + 15 + 19 + 1 + 4 + 4 + 31 + 6 + 12 + 2 +
  19 + 11 + 4 + 1 + 5 + 3 + 15), `cargo clippy --workspace
  --all-targets` clean, `rustfmt --edition 2024 --check` clean
  on touched files.

- H1 (2026-11-27): archive cluster. `resolve_archive_src`,
  `collect_archive_tree`, `append_archive_tree`, `archive`,
  `unarchive` (`core/exec/handlers.rs`) return
  `DiagnosticResult`; 34 outer `anyhow::Error::new(diag::...)`
  wrappers dropped (16 `eval_archive_failed`, 5
  `eval_unarchive_failed`, plus `no_file_name`,
  `refuses_symlink(_source)`, `destination_is_source/inside_tree`,
  tar `into_inner`/`flush`/`try_finish`/`append_data`,
  `bad_max_bytes`, `restore_mode_failed`). Ctors keep their
  `&anyhow::Error` params as the conversion owners (fs/io/sanitize
  errors bridge in; messages byte-identical). 4 anyhow-parent
  boundaries use `Ok(f(...)?)` via blanket `From<Diagnostic>`
  (`dispatch_archive`, `dispatch_unarchive`, two `steps.rs`
  match arms); dispatch signatures and the `define_pipeline!`
  table untouched. The 15 `member_failed`/`expansion_cap`/
  `refuses_symlink` sites inside the `unpack_auto_from` closure
  stay anyhow: the closure must return anyhow `Result` per the
  `oxdock-utils` signature (external-crate boundary). No new keys;
  no test changes (existing archive pins cover). Gates:
  `cargo test --workspace` green (core 432 + 629 + 12 + 2,
  diagnostics 12, process 121, cli 50 + 12, mcp
  11 + 26 + 13, net-plugin 38 + 38, logic-tests
  5 + 2 + 8 + 17 + 15 + 19 + 1 + 4 + 4 + 31 + 6 + 12 + 2 +
  19 + 11 + 4 + 1 + 5 + 3 + 15), `cargo clippy --workspace
  --all-targets` clean, `rustfmt --edition 2024 --check` clean
  on touched files.

- H2a (2026-11-27): read/write cluster. `read`, `read_line`,
  `write`, `append` (`core/exec/handlers.rs`) return
  `DiagnosticResult`; 25 outer `anyhow::Error::new(diag::...)`
  wrappers dropped. Ctors keep their `&anyhow::Error` /
  `&std::io::Error` params as conversion owners (byte-identical
  messages). Already-native sites pass through untouched
  (`write_stdout` closures, `mutate_var`/`declare_var`,
  io-native stdin/read ctors). The 2 bare `writer.flush()?`
  sites map through the neighboring chunk-failure owners
  (`eval_write_stream_failed`, `eval_append_failed`); the two
  `&anyhow::Error::new(e)` bridges there mirror the adjacent
  `write_all` lines (ctor `&anyhow::Error` params), so no new
  outer wrapper sites. 8 anyhow-parent
  boundaries use `Ok(f(...)?)` (`dispatch_read`,
  `dispatch_read_line`, `dispatch_write`, `dispatch_append`,
  four `steps.rs` arms); pipeline table untouched.
  `append_line` (H2b) out of scope. No test changes. Gates:
  `cargo test --workspace` green (core 432 + 629 + 12 + 2,
  diagnostics 12, process 121, fs 71, cli 50 + 12, mcp
  11 + 26 + 13, net-plugin 38 + 38, logic-tests
  5 + 2 + 8 + 17 + 15 + 19 + 1 + 4 + 4 + 31 + 6 + 12 + 2 +
  19 + 11 + 4 + 1 + 5 + 3 + 15), `cargo clippy --workspace
  --all-targets` clean, `rustfmt --edition 2024 --check` clean
  on touched files. Note: one `cargo test --workspace` run
  during this bulk hit the pre-existing environmental
  `oxdock-fs` pid-reuse flake
  (`lazy_resolver_bare_snapshot_selection_creates_nothing`,
  8205 leaked `oxdock-pending-*` dirs in `$TMPDIR`); unrelated
  crate, passes on retry (71/71), re-run green.

- H2b (2026-11-27): fs-ops cluster. `copy`, `place_file_in_dir`,
  `copy_git`, `symlink`, `link_base_name`, `mkdir`,
  `set_executable`, `ls`, `install`, `push_into`, `append_line`,
  `remove` (`core/exec/handlers.rs`) return `DiagnosticResult`;
  35 outer `anyhow::Error::new(diag::...)` wrappers dropped.
  Ctors keep `&anyhow::Error` params as conversion owners
  (byte-identical messages); `eval_list_append_failed` keeps its
  `Diagnostic` param (`push_into_list` already native). Inner
  `link_base_name` propagates natively via `?`; `place_file_in_dir`
  re-wraps through `eval_copy_failed` with one
  `&anyhow::Error::new(e)` bridge (Diagnostic-to-ctor adapter, same
  as H2a flush pattern). Already-native `write_stdout` closure in
  `ls` passes through untouched. 10 `dispatch_*` anyhow-parent
  boundaries plus 10 `steps.rs` arms use `Ok(f(...)?)`; pipeline
  table untouched. No test changes. Gates:
  `cargo test --workspace` green (core 432 + 629 + 12 + 2,
  diagnostics 12, process 121, fs 71, cli 50 + 12, mcp
  11 + 26 + 13, net-plugin 38 + 38, logic-tests
  5 + 2 + 8 + 17 + 15 + 19 + 1 + 4 + 4 + 31 + 6 + 12 + 2 +
  19 + 11 + 4 + 1 + 5 + 3 + 15), `cargo clippy --workspace
  --all-targets` clean, `rustfmt --edition 2024 --check` clean
  on touched files.

- H3 (2026-11-27): run cluster. `run`, `run_argv`, `run_pty`,
  `resolve_run_exec_argv`, `flatten_exec_value`,
  `drain_stdin_bounded`, `exact_stdout_bytes`, `tty_request`,
  `resolve_io_streams`, `resolve_pipe_handle`, `top_level_flow`
  (`core/exec/handlers.rs`) return `DiagnosticResult`; 41 outer
  `anyhow::Error::new(diag::...)` wrappers dropped. Ctors keep
  `&anyhow::Error` params as conversion owners (byte-identical
  messages). One inner `&anyhow::Error::new(e)` bridge kept in
  `run_pty` (`eval_run_spawn_failed` over the pty-session error,
  same adapter pattern as H2a/H2b). Already-native callees pass
  through untouched (`command_ctx`, `check_spawn_anchors`,
  `BackgroundHandle::wait`/`kill`, `load_var_binding`,
  args/io helpers, `write_stdout` closures). 10 anyhow-parent
  `top_level_flow(...)` call sites (H4/H5 owners: `fail`,
  `for_loop`, `if_then`, `switch_run`, `with_io`,
  `handle_return`, `while_loop`, `assign_capture`, `timeout`,
  `isolated`) plus 2 `dispatch_*` fns and 2 `steps.rs` arms
  (`Run`, `RunExec`) bridge via `Ok(f(...)?)`; pipeline table
  untouched. `with_io` itself stays anyhow and holds the flipped
  helpers via `From`. No test changes. Gates:
  `cargo test --workspace` green (core 432 + 629 + 12 + 2,
  parser 267 + 303, diagnostics 12, process 121, fs 71 + 8 + 4 + 1,
  cli 50 + 12, mcp 11 + 26 + 13, net-plugin 38 + 38, logic-tests
  5 + 2 + 8 + 17 + 15 + 19 + 1 + 4 + 4 + 31 + 6 + 12 + 2 +
  19 + 11 + 4 + 1 + 5 + 3 + 15), `cargo clippy --workspace
  --all-targets` clean, `rustfmt --edition 2024 --check` clean
  on touched files.

  H3 follow-up (2026-11-27, post-PASS review note): magic-string
  purge. New single owner `IoStream::name()` (`parser/ast.rs`)
  for the bare `WITH_IO` vocabulary; 6 `duplicate_stream` sites
  use `binding.stream.name()`, 2 `tty_live_pipe` sites use
  `IoStream::Stdin/Stdout.name()`, `fmt_io` renders through
  `name()` (geometry arms interpolate `name()` plus `=value`). `flatten_exec_value`
  derives `map` from `val.type_name().to_lowercase()` (byte
  identical, `KEYWORD_*` lowercase convention); pin tests
  untouched. Parse-direction arms (`&str` to variant) and prose
  messages quoting source spellings stay: defining occurrences,
  not restatements. `task handle task#N` shape in the handle arm
  stays as-is per review (ctor-documented prose with dynamic id,
  no named owner). Follow-up gates: same `cargo test --workspace`
  run green, `cargo clippy --workspace --all-targets` clean,
  `rustfmt --edition 2024 --check` clean on `ast.rs`,
  `commands.rs`, `handlers.rs`, `steps.rs`.

- H4 (2026-11-27): call/dispatch cluster. `workdir`, `sleep`,
  `with_io_block`, `exit`, `for_loop`, `build_script_entry`,
  `resolve_call_entry`, `gate_call`, `execute_call_entry`,
  `block_value`, `while_loop` (`core/exec/handlers.rs`) return
  `DiagnosticResult`; 22 outer `anyhow::Error::new(diag::...)`
  wrappers dropped (6 in `execute_call_entry` alone). `dispatch_break`/`dispatch_continue` stay
  anyhow: the `define_pipeline!` table requires
  `anyhow::Result` signatures (2 wrappers remain as the
  pipeline-boundary share, like H3 `with_io`). Ctors keep
  `&anyhow::Error`/`Diagnostic` params as conversion owners
  (byte-identical messages). Anyhow interiors hold via the single
  owners: `execute_steps`/`inherit_env` failures lift through the
  existing `args::lift_dispatch_error` (now `pub(crate)`,
  upgraded to lossless chain reclamation mirroring
  `step_error`/`reap`: outer non-request frames replay natively
  via `with_contexts`, the exit code rides typed via
  `ExitRequest::with_source` preserving the prior source only when
  the reclaimed chain lacks one, bare `ExitRequest` codes return
  the keyed `eval_exit_requested` carrier with frames instead of
  flattening into `eval_dispatch_failed`; new test pins frame
  preservation on a keyed diagnostic and code-plus-frame
  preservation on a bare request), `Pure`/`Ctx`/`Both` match arms
  convert through
  `eval_call_failed`, `fail` bridges via `anyhow::Error::from`.
  `for_loop`/`while_loop`/`block_value` drop the
  `.map_err(anyhow::Error::from)` round-trip on `pop_scope`.
  Already-native callees pass through untouched (`resolve_tag`,
  `declare_var`, `check_return_tag`, `optional_zero_value`,
  `check_host_return_value`, `coerce_value`, `evaluate_expr`,
  `is_truthy`). 4 `dispatch_*` anyhow-parent bridges plus 3
  `steps.rs` arms (`Workdir`, `Exit`, `Sleep`) and 2
  `dispatch_flow_step` arms (`For`, `While`) use `Ok(f(...)?)`;
  `dispatch_for_loop`/`dispatch_while_loop` need no change
  (already `Ok(top_level_flow(...)?)`). `args.rs` goes native at
  4 sites: `Expr::Block` and 3 RPN call sites drop
  `lift_dispatch_error` (types align; `Expr::Call` keeps it via
  still-anyhow `call_func_value`). `call_func_value` itself stays
  anyhow and holds the flipped `execute_call_entry` via `From`.
  New test `lift_dispatch_error_preserves_frames_and_exit_codes`
  pins frame and exit-code preservation. Gates (post-PASS):
  `cargo test -p oxdock-core` green (433 + 629 + 12 + 2; the two
  `error: unexpected argument '--invalid-oxdock-flag-xyz'` lines are
  expected fixture stderr, not failures), full
  `cargo test --workspace` green with zero failures across all
  suites, `cargo clippy --workspace --all-targets` clean,
  `rustfmt --edition 2024 --check` clean on `handlers.rs`,
  `steps.rs`, `args.rs`.

- H5 (2026-11-27): async cluster. `assign_capture`,
  `dispatch_assign_async`, `resolve_task_entry`,
  `resolve_task_entry_by_id`, `await_task_entry`, `dispatch_await`,
  `dispatch_await_capture`, `dispatch_cancel`, `disarm_deadline`,
  `isolated_inherit_env` (`core/exec/handlers.rs`) plus helpers
  `peel_capture_command`, `pin_async_keepers` return
  `DiagnosticResult`; 23 outer `anyhow::Error::new(diag::...)`
  wrappers dropped (5 more in `await_task_entry` alone).
  `dispatch_async_block` stays anyhow: the `define_pipeline!`
  table requires `anyhow::Result` signatures (its 3 thread-closure
  wrappers remain as the pipeline-boundary share, like H4
  `dispatch_break`/`dispatch_continue`). Both
  `std::thread::spawn` closures stay anyhow: `ThreadJoinHandle::new`
  takes `JoinHandle<anyhow::Result<()>>` (external signature
  boundary, like H1 `unpack_auto_from`; 4 wrappers remain inside
  `dispatch_assign_async`'s closure). Ctors keep their params as
  conversion owners (byte-identical). Anyhow interiors lift through
  the single owner `args::lift_dispatch_error` (lossless per H4
  AMEND): `import_file` (x2), `call_func_value` (x2),
  `execute_single_step_with_generation` in `assign_capture`;
  `timeout` (stays anyhow) lifts `execute_scoped_steps` then holds
  flipped `disarm_deadline` via `anyhow::Error::from`.
  `disarm_deadline`'s `with_context(timeout)` arm goes native:
  fired+ok returns the bare keyed `eval_timeout_deadline`, fired+err
  chains the body via `with_source(Arc::new(err))` so the timeout key
  still wins reclamation with the body preserved. `await_task_entry`
  drops `.into()` on the `try_wait` error (`BackgroundHandle` is
  already `DiagnosticResult`-native); `handle.kill()` passes through.
  `native.rs` `task_poll` (stays anyhow) holds flipped
  `resolve_task_entry_by_id` via `From`, no change needed.
  10 anyhow-parent boundaries via `Ok(f(...)?)`: 5 in
  `handlers.rs` (`dispatch_bind_step` `Async`/`Await` arms,
  `dispatch_await_step`, `dispatch_cancel_step`,
  `dispatch_isolated_inherit_env`), 4 in
  `execute_single_step_with_generation` (`Bind Async`, `Bind Await`,
  `Await`, `Cancel`), 1 in `dispatch_flow_step` (`Bind Capture`).
  `dispatch_async_block` needs no bridge (stays anyhow for the
  `define_pipeline!` table, so the `AsyncBlock` leaf arm passes it
  through untouched); the `IsolatedInheritEnv` leaf arm needs none
  either (already `?; Ok(())`). No test changes. Gates (post-PASS):
  `cargo test -p oxdock-core` green (433 + 629 + 12 + 2; the two
  `error: unexpected argument '--invalid-oxdock-flag-xyz'` lines are
  expected fixture stderr, not failures), full
  `cargo test --workspace` green with zero failures across all
  suites, `cargo clippy --workspace --all-targets` clean,
  `rustfmt --edition 2024 --check` clean on `handlers.rs`,
  `steps.rs`.

- H6a (2026-11-27): assert cluster. `assert_equality`,
  `assert_contains` (`core/exec/handlers.rs`) plus
  `dispatch_assert_equality` return `DiagnosticResult`; 35 outer
  `anyhow::Error::new(diag::...)` wrappers dropped (20 + 15).
  Ctors keep their params as conversion owners (byte-identical).
  `dispatch_assert_eq`/`dispatch_assert_ne`/`dispatch_assert_contains`
  stay anyhow: the `define_pipeline!` table requires `anyhow::Result`
  signatures (same as H4 `dispatch_break`/`dispatch_continue`, H5
  `dispatch_async_block`). Already-native callees pass through
  untouched (`drain_stdin_bounded`, `exact_stdout_bytes`,
  `write_stdout`, `resolve_arg`, `evaluate_assert_operand`,
  `resolve_assert_target`). 5 anyhow-parent boundaries via
  `Ok(f(...)?)`: 3 in `handlers.rs` (`dispatch_assert_eq`,
  `dispatch_assert_ne` holding flipped `dispatch_assert_equality`,
  `dispatch_assert_contains` holding flipped `assert_contains`), 2 in
  `execute_single_step_with_generation` (`AssertEq`/`AssertNe` arm,
  `AssertContains` arm). No test changes. Gates (post-PASS):
  `cargo test -p oxdock-core` green (433 + 629 + 12 + 2; the two
  `error: unexpected argument '--invalid-oxdock-flag-xyz'` lines are
  expected fixture stderr, not failures), full
  `cargo test --workspace` green with zero failures across all
  suites, `cargo clippy --workspace --all-targets` clean,
  `rustfmt --edition 2024 --check` clean on `handlers.rs`,
  `steps.rs`.

- H6b (2026-11-27): replace/prompt cluster. `replace`, `prompt`,
  `bind_prompt_var` (`core/exec/handlers.rs`) return
  `DiagnosticResult`; 7 outer `anyhow::Error::new(diag::...)`
  wrappers dropped (5 in `prompt`, 2 in `bind_prompt_var`).
  `replace` internals were already native (no outer wrappers to
  drop); its `{{ MODULE::FUNC }}` closure stays anyhow: the
  `PlaceholderCall` alias in `oxdock-process` (`expand.rs`) is an
  external-crate `anyhow::Result` boundary (same as H1
  `unpack_auto_from`, H5 thread closures). The single
  `&anyhow::Error::new(e)` bridge for `eval_expand_read_failed`
  stays as a ctor-argument adapter (the ctor takes
  `&anyhow::Error`; same pattern as H2a/H2b/H3). Already-native
  callees pass through untouched (`command_ctx`, `resolve_read`,
  `open_read`, `expand`/`read`/`stdin` ctors,
  `StreamingExpand::process_bytes`/`flush`, `write_stdout`,
  `mutate_var`/`declare_var` via `eval_prompt_bind_failed`
  taking `Diagnostic` by value). `dispatch_expand`/
  `dispatch_prompt` stay anyhow: the `define_pipeline!` table
  requires `anyhow::Result` signatures (same as H6a
  `dispatch_assert_*`, H5 `dispatch_async_block`, H4
  `dispatch_break`/`dispatch_continue`). 4 anyhow-parent
  boundaries via `Ok(f(...)?)`: 2 in `handlers.rs`
  (`dispatch_prompt`, `dispatch_expand`), 2 in
  `execute_single_step_with_generation` (`Prompt`, `Expand` arms).
  No test changes. Gates: `cargo test -p oxdock-core` green
  (433 + 629 + 12 + 2; the two
  `error: unexpected argument '--invalid-oxdock-flag-xyz'` lines are
  expected fixture stderr, not failures), full
  `cargo test --workspace` green with zero failures across all
  suites, `cargo clippy --workspace --all-targets` clean,
  `rustfmt --edition 2024 --check` clean on `handlers.rs`,
  `steps.rs`.

- A2 (2026-11-27): import boundary. `import_funcs`,
  `ensure_module_init`, `import_file` (`core/exec/import.rs`)
  return `DiagnosticResult`; 7 outer
  `anyhow::Error::new(import_diag::...)` wrappers dropped (host
  `import_unknown_type` probe, `import_stateful_harvest`,
  `import_unknown_function`, `import_unknown_type` None,
  `import_type_collision`, plus `import_flow_crosses_boundary`
  BREAK/CONTINUE). `nested_cause` becomes
  `Option<oxdock_diagnostics::Diagnostic>` (recursive calls now
  native, no `anyhow` carrier). `pop_scope` shim dropped
  (`pop_scope` already `DiagnosticResult`; the
  `.map_err(anyhow::Error::from)` round-trip removed, match arms
  native). `execute_steps` interior (still anyhow, B1 keystone)
  lifts via the single owner `args::lift_dispatch_error`
  (lossless per H4 AMEND, same as `execute_steps`/`inherit_env`
  in handlers). Already-native callees pass through untouched
  (`load_import`, `gate_harvested_name`,
  `insert_imported_type`, `resolve_own_type_harvests`,
  `collect_type_aliases`, `validate_import_body_types` via
  `import_failed_validation` taking `Diagnostic` by value,
  `resolve_script_params`, `resolve_tag`, `check_return_tag`,
  `import_cannot_read`/`import_bad_utf8`/`import_parse_failed`
  via `&anyhow::Error`/`&io` ctor params).
  `read_import_bytes` stays anyhow (fs boundary, B4 permanent).
  Anyhow parents hold via `From`: `dispatch_import_file`/
  `dispatch_import_funcs` stay anyhow (`define_pipeline!` table)
  via `Ok(f(...)?)`; `steps.rs` ImportFile/ImportFuncs arms need
  no change (Diagnostic converts via `From` into the anyhow
  `?`); `assign_capture` Import arms (already
  `DiagnosticResult`) drop the `.map_err(lift_dispatch_error)`
  round-trip. No test changes. Gates (post-PASS):
  `cargo test -p oxdock-core` green (433 + 629 + 12 + 2; the two
  `error: unexpected argument '--invalid-oxdock-flag-xyz'` lines are
  expected fixture stderr, not failures), full
  `cargo test --workspace` green with zero failures across all
  suites, `cargo clippy --workspace --all-targets` clean,
  `rustfmt --edition 2024 --check` clean on `import.rs`,
  `handlers.rs`.

- A3 (2026-11-27): mcp session init. `McpSession::init`
  (`core/exec/mcp.rs`) returns `DiagnosticResult`; 4 outer
  `anyhow::Error::new(mcp_diag::...)` wrappers dropped
  (`mcp_export_type_unknown`, `mcp_break_outside_loop`,
  `mcp_continue_outside_loop`, `mcp_return_outside_function`).
  `execute_steps` interior (still anyhow, B1 keystone) lifts via
  the single owner `args::lift_dispatch_error`. Already-native
  callees pass through untouched (`new_state`,
  `check_pre_run`, `validate_closure_for_run`,
  `exported_metas`); `use anyhow::Result` removed (no remaining
  `anyhow` site in the file; `std::io::Result` stays fully
  qualified). Anyhow parents hold via `From`: `oxdock-mcp`
  `build_inner` (still anyhow) needs no change; test callers
  unchanged. No test changes. Gates (post-PASS):
  `cargo test -p oxdock-core` green (433 + 629 + 12 + 2; the two
  `error: unexpected argument '--invalid-oxdock-flag-xyz'` lines are
  expected fixture stderr, not failures), full
  `cargo test --workspace` green with zero failures across all
  suites, `cargo clippy --workspace --all-targets` clean,
  `rustfmt --edition 2024 --check` clean on `mcp.rs`.

- A4a (2026-11-27): runner flow boundary. `finish_run`
  (`core/exec/mod.rs`) returns `DiagnosticResult`; 3 outer
  `anyhow::Error::new(...)` wrappers dropped
  (`check_flow_outside_loop` BREAK/CONTINUE,
  `check_return_outside`). `execute_steps` interior (still
  anyhow, B1 keystone) lifts via the single owner
  `args::lift_dispatch_error` (same as A2 `ensure_module_init`,
  A3 `McpSession::init`). Already-native callees pass through
  untouched (`new_state`, `check_pre_run`,
  `validate_closure_for_run`). Anyhow parent holds via `From`:
  `run_steps_with_manager_with_modules_and_entry` (still anyhow,
  public API decision open) bridges via `Ok(finish_run(...)?)`;
  no caller changes needed. The public `run_steps_*` family
  plus `error_with_snapshot`/`enrich_lazy_error` Diagnostic-outer
  shape stays open pending the B1 decision. No test changes.
  Gates (post-PASS):
  `cargo test -p oxdock-core` green (433 + 629 + 12 + 2; the two
  `error: unexpected argument '--invalid-oxdock-flag-xyz'` lines are
  expected fixture stderr, not failures), full
  `cargo test --workspace` green with zero failures across all
  suites, `cargo clippy --workspace --all-targets` clean,
  `rustfmt --edition 2024 --check` clean on `mod.rs`.

- B1l (2026-11-27): `execute_steps` keystone flip.
  `execute_steps`, `execute_steps_inner`,
  `execute_single_step_with_generation`, `execute_scoped_steps`,
  `execute_scoped_remote_body`, `dispatch_flow_step`
  (`core/exec/steps.rs`) return `DiagnosticResult`; `step_error`
  takes/returns `Diagnostic` natively (`mut err`, `with_span`
  innermost-wins plus `with_contexts` prepend, byte-identical
  `step N` prefix, no anyhow chain walk). Reaper/poll goes
  native (`failed_status: Option<Diagnostic>`,
  `Poll::CompletedErr(Diagnostic)`, no `.into()`).
  `dispatch_flow_step` lifts anyhow callees (`define_func`,
  `call_func_value`, `handle_return`, `if_then`, `switch_run`,
  `timeout`, `fail`, `isolated`, `with_io`) via the single owner
  `args::lift_dispatch_error`; native callees pass through.
  `execute_single_step` lifts anyhow leaves (`echo`,
  `dispatch_async_block`, `workspace`, `run_remote_block`, `env`,
  `inherit_env`, `copy_transfer`, `assign`, `set_var_value`).
  Callers drop obsolete lifts (`for_loop` x2, `while_loop`,
  `execute_call_entry`, `block_value`, `assign_capture`,
  `import.rs`, `mcp.rs`, `mod.rs` `finish_run` now native `?`).
  Anyhow parents hold via `From` (`with_io`, `if_then` x3 via
  `Ok(...?)`, `run_remote_block`, `timeout`, `isolated` via native
  `with_contexts`). Redundant `Ok(handler(...)?)` bridges stripped
  across `steps.rs` so each arm returns the `DiagnosticResult`
  directly. `step_error_tests` rewritten Diagnostic-native. No new
  keys. Gates:
  `cargo test -p oxdock-core` green (433 + 629 + 12 + 2; the two
  `error: unexpected argument '--invalid-oxdock-flag-xyz'` lines are
  expected fixture stderr, not failures), full
  `cargo test --workspace` green with zero failures across all
  suites, `cargo clippy --workspace --all-targets` clean,
  `rustfmt --edition 2024 --check` clean on touched files
  (`steps.rs`, `handlers.rs`, `mod.rs`, `import.rs`, `mcp.rs`,
  `remote.rs`).

- A6 (2026-11-27): mcp server boundary. `reload`, `session_fs`,
  `read_guarded`, `build_inner` (`oxdock-mcp/server.rs`) return
  `DiagnosticResult`; 5 outer `anyhow::Error::new(...)` wrappers
  dropped (`session_lock_poisoned_reload`,
  `session_guard_workspace_root`, `session_guard_script_root`,
  `export_no_entries`, `export_status_name_reserved`). Two
  previously-bare anyhow leaves gain keyed owners (no magic
  strings, no info loss: reason chain renders inline):
  `session_script_parse_failed`
  (`mcp.session.script_parse_failed`) for
  `parse_script_with_modules_and_exports`,
  `session_script_read_failed`
  (`mcp.session.script_read_failed`) for `read_to_string`.
  Already-native callees pass through untouched
  (`McpSession::init`, `tool_metas`, `reject_reserved_metas`,
  `build_tool_table`). Anyhow parents hold via `From` with no
  caller changes (`init_handler`, `from_built`, `new`,
  `from_parts`, `spawn_reloader` match arms, tests). Pin tests
  extended (distinct keys + canonical messages for both new
  ctors). Reload-failure `message.contains("BROKEN")` contract
  preserved via inline reason rendering. Gates:
  `cargo test -p oxdock-mcp` green (11 + 13 + 26 + 0), full
  `cargo test --workspace` green with zero failures across all
  suites (the two
  `error: unexpected argument '--invalid-oxdock-flag-xyz'` lines are
  expected fixture stderr, not failures),
  `cargo clippy --workspace --all-targets` clean (zero warnings),
  `rustfmt --edition 2024 --check` clean on touched files
  (`server.rs`, `diagnostics.rs`).

- B2 (2026-11-27): `ProcessManager` trait flip.
  `run_command`/`spawn_command`/`run_argv`/`spawn_argv`
  (`contract.rs`) return
  `DiagnosticResult<CommandResult<Handle>>`; the `run_argv`
  default body drops its wrapper (`run_argv_unimplemented`
  directly). Implementors flip with it: `ShellProcessManager`
  (`run_command`, `run_argv`, plus `run_prepared`; wait arm
  bridges the keyed `Diagnostic` via `anyhow::Error::from`
  into `run_wait_failed`, byte-identical rendering),
  `MockProcessManager` (`run_command`, `run_argv`, plus
  `capture_stdin`), `SyntheticProcessManager` (miri-only;
  helpers `execute_sync`/`plan_background`/`execute_argv_sync`/
  `plan_argv_background`/`resolve_write` stay anyhow, mapped at
  the two trait fns via the single owner
  `proc_diag::from_anyhow`, the same lift `builder.rs` uses).
  One new keyed ctor for the single bare site on the flipped
  path: `run_stdin_read_failed` (`proc.run.stdin_read_failed`,
  typed `std::io::Error` source like pty `master_read_failed`;
  distinct from lock-poison `run_stdin_lock_failed`), with
  distinct-key + message pins. Core holds via the A6 bridge
  shape: both `handlers.rs` spawn arms map with
  `&anyhow::Error::from(e)` into the `&anyhow::Error` eval
  ctors (unchanged, byte-identical `{reason:#}` inline).
  Test doubles flip with no assertion changes:
  `RecordingManager`, `TtyManager` (delegation stays direct),
  `BlockingRunner` (pure `Ok`), `FailingRunner`
  (`bail!("simulated failure")` becomes keyed
  `eval_dispatch_failed`, message verbatim; unused
  `use anyhow::bail` dropped). `child.rs` untouched (B9),
  `expand.rs` alias untouched (external boundary). anyhow
  parents need no change (test `.expect(...)` call sites hold
  via `Debug`). Gates: `cargo test -p oxdock-process` green
  (121 + 0), `cargo test -p oxdock-core` green
  (433 + 629 + 12 + 2; the two
  `error: unexpected argument '--invalid-oxdock-flag-xyz'` lines are
  expected fixture stderr, not failures), full
  `cargo test --workspace`: first run green everywhere except
  the known pre-existing environmental `oxdock-fs` pid-reuse
  flake (`lazy_resolver_bare_snapshot_selection_creates_nothing`;
  zero B2 files touch `oxdock-fs`, suite passes 71/71 on
  retry per the H2a precedent); clean re-run green with zero
  failures across all suites.
  `cargo clippy --workspace --all-targets` clean (zero
  warnings), `rustfmt --edition 2024 --check` clean on all 9
  touched files.

- A4 (2026-11-27): public runner family. All 13 public fns
  (`core/exec/mod.rs`: `run_steps`,
  `run_steps_without_snapshot`, `run_steps_with_context`,
  `run_steps_with_context_result`,
  `run_steps_with_context_result_with_io`,
  `run_steps_with_lazy_snapshot`(+`_and_modules`,
  +`_and_modules_and_entry`), `run_steps_with_fs`,
  `run_steps_with_fs_with_io`, `run_steps_with_manager`
  (+`_with_modules`, +`_with_modules_and_entry`)) return
  `DiagnosticResult`; `run_steps_inner`,
  `error_with_snapshot`, `enrich_lazy_error` Diagnostic-native.
  `PathResolver::{new,new_guarded,new_lazy}` fs-boundary
  failures lift via the single owner
  `args::lift_dispatch_error` (B4 permanent; keyed or
  `dispatch_failed` fallback, messages byte-identical).
  `error_with_snapshot` collapses to `diag.with_snapshot`
  (inputs are always keyed post-B1l; exit codes and call-path
  frames already ride natively). Redundant `Ok(finish_run(...)?)`
  unwrapped. Anyhow parents hold via `From` with no logic
  changes: `Engine::run_steps`, CLI `run_cli_steps`/
  `run_script` (`Ok(...?)`), build `assets.rs` (`&anyhow::from`
  bridge for the `&anyhow::Error` ctor param, permanent per A5
  note), 9 core integration `run_script` helpers plus
  `commands.rs` x3 / `remote.rs` x2 (`.map_err(anyhow::from)`
  so `exit_code_of`/downcast pins ride the same node),
  logic-tests `text_surgery`/`multiline`/`perf` helpers plus
  `release run_validate`, `recording`/`ast_runner` untouched
  (`expect`/`?`/`.map_err(enrich_lazy_error)` align),
  `conformance.rs`/`docs_conformance` (`format!("{err:#}")`
  identical: `Display` ignores alternate), macros `map_err`
  (`{e:#}` identical, no edit). Test-harness helpers widen to
  `&dyn Display` (`format_fixture_stderr`,
  `assert_error_matches`); `run_expect_err` keeps its anyhow
  return via `.map_err(anyhow::from)` so all downstream pins
  hold. Three `snapshot_outer_*` tests rewritten
  Diagnostic-native (keyed exit + frames + snapshot pin,
  bare-request carrier pin, sourceless pin);
  `eval_run_snapshot_context` stays reserved (B1j, `pub` API).
  `FailingRunner` mock qualifies `anyhow::Result` (glob no
  longer re-exports it). Follow-up within the bulk:
  `conformance.rs run_example` formats via
  `anyhow::Error::from(err)` (`{:#}`): the bare `Diagnostic`
  Display holds message plus span only while doc needles
  (`PARSE_ARGS` reasons) live in the source chain, so the
  carrier wrap restores the exact pre-flip chain text
  (`returns_gate_covers_std_builtins` caught it, passes
  unmodified). Second follow-up in the same shape:
  `install_conformance missing_asset_fails_naming_the_file`
  probes a bare-manager error whose file-name needle lives in
  the source chain, so it bridges with
  `.map_err(anyhow::Error::from)` before `expect_err`
  (negative assertions like `release` TBD-gate stay unwrapped).
  Third follow-up, same shape: `release_script_conformance
  missing_section_fails_naming_the_needle` probes a bare-manager
  error whose `[9.9.9-t]` needle lives in the source chain, so it
  bridges the same way.
  Gates: `cargo test -p oxdock-core` green
  (433 + 629 + 12 + 2; the two
  `error: unexpected argument '--invalid-oxdock-flag-xyz'` lines are
  expected fixture stderr, not failures), full
  `cargo test --workspace` green with zero failures across all
  suites, `cargo clippy --workspace --all-targets` clean (zero
  warnings), `rustfmt --edition 2024 --check` clean on all 23
  touched files.

- A5 (2026-11-27): build fn flips. All 15 fns (`assets.rs`:
  `embed_assets`, `try_embed_assets`, `prepare_assets`,
  `try_prepare_assets`, `out_dir_root`, `module_guarded_path`,
  `script_text`, `run_spec`, `build_and_materialize`,
  `clear_materialize_dir`, `ensure_materialize_dir`,
  `asset_input_fingerprint`, `hash_input_path`,
  `stage_materialize`, `sync_tree`) return `DiagnosticResult`;
  18 outer `anyhow::Error::new(ctor(...))` wrappers dropped
  (ctors keep `&anyhow::Error` params as conversion owners,
  byte-identical). One new keyed ctor for the single bare path:
  `operation_failed` (`build.operation.failed`, verbatim reason
  like `proc.run.synthetic_failed`), plus the single owner
  `from_anyhow` (lossless: first keyed `Diagnostic` in the chain
  reclaimed, outer `.context(...)` frames replayed via native
  `with_contexts`, mirroring `lift_dispatch_error`; unkeyed
  fallout wraps verbatim). All direct fs `?`s
  (`PathResolver::from_manifest_env`, `GuardedPath::join`,
  `read_dir_entries`, `read_file`, `entry_kind`,
  `create_dir_all`, `remove_*`, `copy_file`,
  `copy_dir_from_unguarded`, `DirEntry::file_type`) map via
  `from_anyhow`, preserving keyed `fs.*` payloads with frames.
  `gather_assets`/`emit_embed_module`/`write_file` map the same
  way (`syn::Error` via `anyhow::Error::new` then `from_anyhow`,
  verbatim). `script_execution_failed` keeps the A4 bridge
  (`Diagnostic` via `anyhow::Error::from` into the
  `&anyhow::Error` ctor, permanent). Test fns widen to
  `anyhow::Result` (hold flipped callees via `From`,
  `Diagnostic` into `anyhow`). Pin tests extended (distinct key
  + verbatim message + reclaim + frame preservation). anyhow
  parents hold via `From` with no caller changes
  (`oxdock-macros` `compute_fingerprint`/`clear`/`stage`
  `{e:#}` identical: `Display` ignores alternate). anyhow dep
  stays (ctor `&anyhow::Error` params permanent while
  `oxdock-embed` stays anyhow). Gates: `cargo test -p
  oxdock-build` green (27 + 4 + 0), `cargo test -p oxdock-macros`
  green (19 + 1), `cargo check --workspace --all-targets` clean,
  `cargo clippy -p oxdock-build --all-targets` clean,
  `rustfmt --edition 2024 --check` clean on both touched files.
  AMEND follow-up: frame-preservation pin added
  (`from_anyhow(anyhow::Error::new(framed).context("outer
  frame"))` asserts key + `contexts() == ["outer frame"]`,
  mirroring `lift_dispatch_error_preserves_frames_and_exit_codes`).
  Deferred gates executed post-AMEND: full
  `cargo test --workspace` green with zero failures across all
  suites (the two
  `error: unexpected argument '--invalid-oxdock-flag-xyz'` lines are
  expected fixture stderr, not failures),
  `cargo clippy --workspace --all-targets` clean (zero warnings),
  `rustfmt --edition 2024 --check` clean on all 3 touched files
  (`assets.rs`, `diagnostics.rs`, `350-plan.md`).

- B6 (2026-11-27): tar driver flip. All 5 fns (`tar.rs`:
  `pack_to`, `unpack_from`, `unpack_auto_from`,
  `unpack_raw_checked`, `drain_entries`) return
  `DiagnosticResult`; 3 outer `anyhow::Error::new(ctor(...))`
  wrappers dropped (`archive_empty`, `archive_truncated`,
  `unsupported_type`). Two new keyed ctors for the bare io
  paths: `pack_failed` (`tar.pack.failed`) and `unpack_failed`
  (`tar.unpack.failed`), both verbatim reason like
  `build.operation.failed`, plus the single owner `from_anyhow`
  (lossless: first keyed `Diagnostic` in the chain reclaimed,
  outer `.context(...)` frames replayed via native
  `with_contexts`, mirroring `lift_dispatch_error`; unkeyed
  fallout wraps verbatim via `unpack_failed`). Tar/flate2/io
  `?`s map via the new owners (`anyhow::Error::new(e)`
  ctor-arg adapters, H2a/H3 pattern); `sanitize_rel` already
  native passes through. The `apply` callback stays
  `anyhow::Result` (external boundary: callers span
  permanent-carrier crates `cli` + net-plugin), lifted at the
  three call sites via `from_anyhow`. Core `unarchive` outer
  bridges via `&anyhow::Error::from(e)` (A4/B2 pattern,
  byte-identical `{reason:#}`); `cli` pack/unpack and
  net-plugin `pack_to` sites hold via `From` with zero changes.
  Gate-caught fix within the bulk: net-plugin `apply_push_tar`
  is a tail-expression return (no `?`), so it bridges
  explicitly with `.map_err(anyhow::Error::from)` (A4
  precedent; downcast/exit pins ride the same node). Pin tests
  extended (distinct keys + verbatim messages + reclaim +
  frame preservation, SEV-2 lesson applied up front). anyhow
  dep stays (callback signature + ctor adapters permanent).
  Gates: `cargo test -p oxdock-utils` green (9 + 0),
  `cargo check --workspace --all-targets` clean, full
  `cargo test --workspace` green with zero failures across all
  suites (the two
  `error: unexpected argument '--invalid-oxdock-flag-xyz'` lines are
  expected fixture stderr, not failures),
  `cargo clippy --workspace --all-targets` clean (zero warnings),
  `rustfmt --edition 2024 --check` clean on all 5 touched files
  (`tar.rs`, `diagnostics.rs`, `handlers.rs`, `session.rs`,
  `350-plan.md`).

- C1 (2026-11-27): per-crate closure audit, no code changes.
  `oxdock-pipe` trivially clean (zero `anyhow` paths in src,
  no dep; only template/README prose mentions). `oxdock-pty`
  closed as permanent carrier: sole production anyhow paths
  are the 4 `&anyhow::Error` ctor params
  (`pty_alloc_failed`, `pty_master_reader_failed`,
  `pty_master_writer_failed`, `pty_spawn_failed`) over
  portable-pty third-party failures, plus test-only carrier
  checks; dep stays, same shape as the `oxdock-build`
  foreign-ctor note. `oxdock-process` stays open: B2 flipped
  the trait, and every remaining anyhow path is
  permanent-shape (`from_anyhow` owners, `&anyhow::Error`
  ctor params/bridges, external `expand.rs`
  `PlaceholderCall` boundary); dep removal waits on B9
  (windows-only `child.rs` `assign_job` + unused
  `job_assign_failed` ctor). Permanent-carrier list extended
  with `oxdock-pty`. Gates: `cargo test -p oxdock-pipe -p
  oxdock-pty` green (zero failures), no code touched so
  workspace state inherits the B6 green run.

- D1 (2026-11-27): final stays recorded, plan-only, no code
  changes. All 11 open items verified against the tree and
  marked `- [!]`: `exit_code_of(&anyhow::Error)` carriers
  (`cli` + core + integration), `check_value_at`/tag.rs
  passthroughs (`toc_option_check_failed` won't-fix),
  func-macro `::anyhow::bail!` codegen, russh `Error`
  assoc types, `macro_input.rs` syn boundary, embed gather
  `Context` chains, `PumpDownstreamClosed` thread design,
  `eval_int_arg_resolve`/`std_pipe_*` adapters over sourced
  `os_pipe_creation_failed`, CLI help/version `bail!`, the
  out-of-scope list, and B9 (accept-as-is, `cfg(windows)`
  gated). Note: `diagnostics-unification.md` is absent from
  this repo, so its :2957 FOLLOW-UP has no target to close;
  the won't-fix lives here as final. D1 closes the last
  open checklist item in Plan 350 (`oxdock-process`, shut
  alongside B9 accept-as-is): every A/B/C/D checkbox now
  reads `- [x]`/`- [!]`, zero open items remain.
  AMEND follow-up: `oxdock-process` shut as permanent
  carrier (dep stays for `from_anyhow`, `&anyhow::Error`
  ctors, external `PlaceholderCall`, `cfg(windows)`
  `child.rs`); permanent-carrier list extended accordingly.
  Gates: no code touched; `cargo test -p oxdock-pipe -p
  oxdock-pty` re-run green (zero failures), workspace state
  inherits the B6 green run.

- Compliance enforcement (2026-11-27): plan-only, no code
  changes. All prior `- [!]` permanent / accept-as-is /
  won't-fix closes REVOKED under the compliance rule (no
  `anyhow`-constructed user-facing errors may stay; `anyhow`
  survives only as transparent transport with a keyed owner on
  at least one side; `&anyhow::Error` ctor params are
  non-compliant; magic strings never acceptable). Reopened as
  `- [ ]` required work: B3 typed-error redesign, B4 fs
  conversion via the keyword-constant leaf move, C `pty` +
  `process` + `build` + `utils` + interim-carrier crates to
  zero construction sites then dep removal, D `exit_code_of`
  migration to `exit_code_of_diag`, `check_value_at`/tag
  normalization, func-macro `bail!` codegen, russh assoc-type
  lift, `macro_input.rs` syn lift, embed gather conversion,
  `PumpDownstreamClosed` keyed sentinel, `std_pipe_*`
  typed-source conversion, CLI help/version keyed owners,
  test-only transport-only + dev-tooling (`xtask`, render)
  exempt-but-no-new-construction, B9 windows conversion with
  Windows CI verification (B3/B4 tracked solely in Section B,
  D heading renamed, no duplicates). Zero `- [!]` remain;
  18 `- [ ]` open (B: 2, C: 5, D: 11). Gates: no code touched;
  workspace state inherits the B6 green run.

- B4a (2026-11-27): fs install cluster (first B4 conversion
  bulk). `install_file_atomic`, `install_file_atomic_host`,
  `stage_bytes_in_dir`, `rename_staged_into_place`
  (`sys/oxdock-fs/.../install.rs`) plus the `WorkspaceFs`
  trait method (`lib.rs`), the mock impl (`mock.rs`), and the
  render `EmbeddedFiles` delegation (`embedded.rs`) return
  `DiagnosticResult`; `oxdock-diagnostics` added to
  `oxdock-render` deps. New single owner `from_anyhow`
  (lossless: first keyed `Diagnostic` reclaimed, outer frames
  replayed via native `with_contexts`; unkeyed fallout wraps
  verbatim via new `install_failed(&str)`, no `&anyhow::Error`
  param) plus 4 typed-source install ctors
  (`fs.install.stage_failed/set_mode_failed/place_failed/no_parent`,
  `std::io::Error` sources like `cache_ensure_failed`, no
  `&anyhow::Error` params). Anyhow interiors lift via
  `from_anyhow` (`ensure_parent_dir`, `check_access`,
  `recheck_resolved_source`, backend read/write); bare io
  sites map via the new typed ctors. Core `install` holds via
  the B2 bridge shape (`.map_err(anyhow::Error::from)` into the
  `&anyhow::Error` eval ctor). Pin tests extended (distinct
  keys + verbatim messages + reclaim + frame preservation).
  Gates: `cargo test -p oxdock-fs` green (72 + 8 + 4 + 1),
  `cargo test -p oxdock-core --lib` green (433), full
  `cargo test --workspace` green (93 targets, 2715 passed, 0
  failed; the two `error: unexpected argument
  '--invalid-oxdock-flag-xyz'` lines are expected fixture
  stderr, not failures), `cargo clippy --workspace
  --all-targets` clean (zero warnings), `rustfmt --edition
  2024 --check` clean on all 6 touched files.

- B4b (2026-11-27): fs io cluster (second B4 conversion
  bulk). All `PathResolver` io helpers (`io.rs`: `create_dir_all`,
  `read_dir_entries`, `read_file`, `open_read/write/append`,
  `open_read/write_nofollow`, `refuse_link_ancestors`,
  `read_to_string` x2, `write_file`, `append_file`,
  `ensure_parent_dir`, `canonicalize`, `metadata`,
  `archive_member_stat`, `entry_kind`, `entry_kind_no_follow`,
  `metadata_unguarded`, `set_permissions_mode_unix` x2,
  `open_file_unguarded`, `remove_file`, `remove_dir_all`,
  `remove_empty_dir`, `remove_link_if_symlink` x2, spill
  `create/open/truncate` x2, `write_private_file` x2,
  `SpillFile::set_len`, `symlink` x2) return
  `DiagnosticResult`. Transitional lift throughout, no new
  typed ctors: still-anyhow interiors (`check_access`,
  `check_access_with_root`, `recheck_resolved_source`,
  `resolve_write`, backend) lift via the single owner
  `from_anyhow` with native `with_contexts` frames preserving
  every historic context string byte-identical;
  already-keyed `anyhow::Error::new(fs_diag::...)` sites
  return the diagnostic directly; bare `std::io` sites lift
  via `anyhow::Error::from` transport into `from_anyhow` plus
  frames (no `.with_context`, no `Error::new`, no `Context`
  import). `from_anyhow` fallback generalized from
  install-specific to the new generic
  `operation_failed(&str)` (`fs.operation.failed`, mirroring
  `build.operation.failed`); `install_failed` kept for
  install-specific fallout. `WorkspaceFs` trait surface
  stays anyhow: `PathResolver` impls bridge via `Ok(...?)`
  (A1 pattern), as does render `EmbeddedFiles`
  (`install_file_atomic` already native passes through).
  Cascade callers updated minimally: core `handlers.rs`
  direct `refuse_link_ancestors` sites bridge via the
  `&anyhow::Error::new(e)` ctor-arg adapter (H2b precedent);
  build `assets.rs` flipped-method sites drop the now-useless
  `.map_err(from_anyhow)` to native `?` (same keyed payload)
  and adapter-bridge the three `&anyhow::Error` ctors;
  mcp/cli/ssh-plugin ctor sites take the same adapter;
  `is_io_kind` guard clones into `anyhow::Error::from`;
  anyhow test helpers take `Ok(...?)`. Pin tests extended
  (new `operation_failed` key + message, fallback key
  updated to `fs.operation.failed`). Gates: `cargo test -p
  oxdock-fs` green (72 + 8 + 4 + 1), `cargo test -p
  oxdock-core --lib` green (433), full `cargo test
  --workspace` green (93 targets, 2715 passed, 0 failed),
  `cargo clippy --workspace --all-targets` clean (zero
  warnings), `rustfmt --edition 2024 --check` clean on all
  touched files.

- B4c (2026-11-27): fs backend cluster (third B4 conversion
  bulk). `BackendImpl` trait plus `HostBackend`, `MiriBackend`,
  the `Backend` delegator, `fd_path` (linux/macos/windows),
  `verify_fd_within` x2, `synthetic_metadata`, and every
  `SyntheticRootState` helper (`backend.rs`) return
  `DiagnosticResult`. Transitional lift throughout, no new
  typed ctors: bare `std::io` sites lift through two private
  helpers (`lift_io_err`/`lift_io_ctx`: `anyhow::Error::from`
  transport into the single owner `from_anyhow`, historic
  context string replayed natively via `with_contexts`), so the
  eventual typed-ctor migration touches one place, not 20+
  call sites. Every historic context string stays
  byte-identical with one deliberate exception: Linux `fd_path`
  now emits keyed `fs_diag::fd_path_failed(&e)` (matching the
  macOS/Windows arms) instead of the old untyped
  `"failed to resolve open file path"` context frame.
  Already-keyed `anyhow::Error::new(fs_diag::...)` sites
  (`fd_path_failed`, `opened_outside_tree`,
  `unsupported_file_type`, `workdir_not_dir`,
  `copy_source_missing`, `copy_source_unsupported_kind`,
  all `synthetic_*`) return the diagnostic directly (no
  `Error::new`, no `.with_context`, no `Context` import;
  `MiriBackend::remove_empty_dir` attaches its frame straight
  onto the already-keyed `Diagnostic`, never round-tripping
  through `anyhow`).
  `install.rs`/`io.rs` drop all obsolete
  `.map_err(fs_diag::from_anyhow)` wrappers on `self.backend.*`
  calls (now native `DiagnosticResult` passthrough);
  still-anyhow `resolve.rs` bridges via the A1 pattern
  (`Ok(self.backend...?)`, keyed owner on the backend side).
  Gates: `cargo test -p oxdock-fs` green (72 + 8 + 4 + 1),
  `cargo test -p oxdock-core --lib` green (433), full `cargo
  test --workspace` green (93 targets, 2715 passed, 0 failed),
  `cargo clippy --workspace --all-targets` clean (zero warnings),
  `rustfmt --edition 2024 --check` clean on all 4 touched
  files (`backend.rs`, `io.rs`, `install.rs`, `resolve.rs`).

- B4d (2026-11-27): fs copy cluster (fourth B4 conversion
  bulk). `entry_kind_follow_symlink`, `recheck_resolved_source`,
  `copy_file` x2, `copy_dir_recursive` x2,
  `copy_dir_from_unguarded`, `copy_file_from_unguarded`
  (`copy.rs`) return `DiagnosticResult`. Transitional lift
  throughout, no new typed ctors: still-anyhow interiors
  (`check_access`, `check_access_with_root`,
  `GuardedPath::new`) lift via the single owner `from_anyhow`
  with native `with_contexts` frames preserving every historic
  context string byte-identical; already-keyed
  `anyhow::Error::new(fs_diag::unsupported_file_type)` returns
  the diagnostic directly; bare `std::io` sites
  (`fs::metadata`, `fs::read_dir`, entry/`file_type`,
  `fs::create_dir_all`, `fs::copy`) lift through two private
  helpers (`lift_io_err`/`lift_io_ctx`: `anyhow::Error::from`
  transport into `from_anyhow`, historic string replayed
  natively), mirroring `backend.rs`, so the eventual typed-ctor
  migration touches one place per file. Already-native callees
  (`recheck_resolved_source`, `create_dir_all`,
  `entry_kind_follow_symlink`, `copy_*` recursion, backend
  read/write/listing) attach frames straight onto the returned
  `Diagnostic`, never round-tripping through `anyhow` (B4c
  lesson). `WorkspaceFs` trait surface stays anyhow: `lib.rs`
  impls bridge via `Ok(...?)` (A1 pattern); render
  `EmbeddedFiles` delegation bridges the same way (4 sites).
  Cascade callers updated minimally: `io.rs` `symlink` x2 and
  `install.rs` drop the obsolete `.map_err(from_anyhow)` on
  `recheck_resolved_source` (now native passthrough); build
  `assets.rs` `sync_tree` drops the now-useless
  `.map_err(from_anyhow)` on `copy_file` to native `?`, and
  `stage_materialize` bridges the `&anyhow::Error`
  `stage_copy_failed` ctor via `&anyhow::Error::from(e)` (A4/B2
  shape, byte-identical `{reason:#}`).
  Gates: `cargo test -p oxdock-fs` green (72 + 8 + 4 + 1),
  `cargo test -p oxdock-core --lib` green (433), `cargo test
  -p oxdock-build` green (27 + 4 + 0), full `cargo test
  --workspace` green (93 targets, 2715 passed, 0 failed),
  `cargo clippy --workspace --all-targets` clean (zero warnings),
  `rustfmt --edition 2024 --check` clean on all 6 touched
  files (`copy.rs`, `lib.rs`, `io.rs`, `install.rs`,
  `assets.rs`, `embedded.rs`).

- B4e (2026-11-28): fs guard + cache cluster (fifth B4
  conversion bulk). `guard_path`, `normalize_candidate`,
  `guard_path_miri`, `check_access_with_root`, `check_access`
  (`access.rs`) and `ensure_cache_dir` (`cache.rs`) return
  `DiagnosticResult`. Transitional lift throughout, one typed
  ctor: bare `std::io` sites (`create_dir_all` root,
  `canonicalize` root/ancestor) lift through two new private
  helpers (`lift_io_err`/`lift_io_ctx`: `anyhow::Error::from`
  transport into the single owner `from_anyhow`, historic
  string replayed natively via `with_contexts`), mirroring
  `backend.rs`/`copy.rs`; already-keyed
  `guard_access_escapes`/`guard_snapshot_not_materialized`
  sites return the diagnostic directly; `ensure_cache_dir`
  uses the typed-source `cache_ensure_failed(dir, &e)` ctor, no
  lift. Every historic context string stays byte-identical.
  Cascade callers updated minimally: `io.rs` (28 sites),
  `copy.rs` (10), `install.rs` drop the now-obsolete
  `.map_err(from_anyhow)` on native guard callees (native `?`
  passthrough); bare-io lifts
  (`.map_err(anyhow::Error::from).map_err(from_anyhow)`) and
  still-anyhow bridges (`GuardedPath::new`,
  `resolve_write` match arms in `remove_link_if_symlink`)
  kept. Still-anyhow `resolve.rs` `resolve` bridges via
  `Ok(...?)` (A1 pattern). One script over-removal caught by
  `cargo check` and repaired: the `remove_link_if_symlink`
  `None` arm and `copy_dir_from_unguarded`
  `GuardedPath::new` bridge restored.
  Gates: `cargo test -p oxdock-fs` green (72 + 8 + 4 + 1),
  full `cargo test --workspace` green (93 targets, 2715
  passed, 0 failed), `cargo clippy --workspace --all-targets`
  clean (zero warnings), `rustfmt --edition 2024 --check`
  clean on all 6 touched files (`access.rs`, `cache.rs`,
  `io.rs`, `copy.rs`, `install.rs`, `resolve.rs`).

- B4f (2026-11-28): fs resolve cluster (sixth B4 conversion
  bulk). All 11 `PathResolver` resolution methods
  (`resolve_workdir`, `resolve_workdir_system`,
  `resolve_system`, `resolve_read`, `resolve_write`,
  `resolve_copy_source`,
  `resolve_copy_source_from_workspace`,
  `resolve_copy_source_from_target`,
  `resolve_copy_source_from_root`, `resolve`,
  `parse_env_path`) return `DiagnosticResult`. Transitional
  lift for the two still-anyhow callees (`ensure_cache`,
  `rebased_cwd`) via the single owner `from_anyhow`;
  already-keyed `copy_no_workspace_root` /
  `copy_snapshot_not_materialized` return the diagnostic
  directly via `ok_or_else` ctor; all 7 historic
  `.with_context` strings (`WORKDIR {} escapes root` x2,
  `failed to resolve COPY source {}` x5) replayed
  byte-identical via native `with_contexts`; already-native
  guard/backend callees pass through directly (no `Ok(...?)`
  wrapping, per clippy `needless_question_mark`). Zero
  `anyhow::Error::new`, `.with_context`, `use anyhow` remain
  in `resolve.rs`. Cascade callers updated minimally: `io.rs`
  drops 2 obsolete `.map_err(from_anyhow)` on
  `resolve_write` (native passthrough); `lib.rs` `WorkspaceFs`
  impls bridge via `Ok(...?)` (6 sites, A1 pattern); render
  `embedded.rs` delegation bridges the same way (6 sites);
  still-anyhow `git/mod.rs` `copy_from_git` bridges 9 native
  call sites via `.map_err(anyhow::Error::from)` ahead of the
  existing `with_context` frames. One regex over-strip caught
  by `cargo check` and repaired: `resolve.rs` reverted and
  redone with surgical replacements. Gates: `cargo test -p
  oxdock-fs` green (72 + 8 + 4 + 1), full `cargo test
  --workspace` green (93 targets, 2715 passed, 0 failed),
  `cargo clippy --workspace --all-targets` clean (zero
  warnings), `rustfmt --edition 2024 --check` clean on all 5
  touched files (`resolve.rs`, `lib.rs`, `io.rs`,
  `git/mod.rs`, `embedded.rs`).

- FRAME-DEBT (2026-11-28, recorded not fixed per user
  decision): the B4d-B4f transitional `with_contexts`
  frames hardcode wording at call sites (~38 `format!`
  sites across `io.rs`, `copy.rs`, `install.rs`,
  `access.rs`, `resolve.rs`), violating the diagnostics
  module contract (wording owned by `diagnostics.rs`, call
  sites pass structured data only, never `format!`) and
  duplicating wordings (`creating dir` x8, `denied for`
  variants, `WORKDIR escapes root` x2, `COPY source` x5).
  Direct replacement for each site is a typed frame ctor in
  `diagnostics.rs` taking only structured data (e.g. the
  path), with the call site passing the value through.
  Remaining B4 flips (`path.rs`, `git/`, `mod.rs`,
  `mock.rs`, `policy.rs`, `lib.rs` top-level) continue with
  the transitional pattern; the centralization pass stays
  scheduled debt, not a silent accept.

- B4g (2026-11-28): fs path cluster (seventh B4 conversion
  bulk). `GuardedPath::new`, `new_from_str`, `new_root`,
  `new_root_from_str`, `tempdir`, `tempdir_with` (both cfg),
  `cleanup_stale_tempdirs` (both cfg), `join`,
  `join_script`, `try_candidate`, `ensure`, `materialize`,
  `path_base`, `path_rel`, `write_temp_marker` (both cfg),
  `write_temp_lock` (both cfg), `cleanup_marked_tempdirs`,
  `cleanup_marked_tempdirs_in` (both cfg) return
  `DiagnosticResult`. Already-keyed ctors
  (`script_not_found`, `scratch_collided`,
  `path_base_empty`, `path_rel_*`, `temp_lock_miri`) return
  the diagnostic directly, no `anyhow::Error::new` wrapper;
  bare `std::io` sites (`Builder::tempdir`, `create_dir`
  other-errors, `OpenOptions::open`, `writeln`, `sync_all`,
  `read_dir`, entry) lift through one private `lift_io_err`
  helper (`anyhow::Error::from` transport into the single
  owner `from_anyhow`); still-anyhow
  `PathResolver::new_guarded` bridges via `from_anyhow`.
  Zero `anyhow::Error::new`, `.with_context`, `use anyhow`
  remain in `path.rs`. One new typed ctor (not debt):
  `script_no_parent` (`fs.path.script_no_parent`, takes the
  raw text) replaces the lone unkeyed
  `.with_context(|| format!("script has no parent..."))`
  frame, so this bulk adds zero new `with_contexts`
  `format!` sites. `PathLike` trait stays anyhow (A1
  pattern): `GuardedPath` impls bridge via `Ok(...?)`,
  `UnguardedPath` impls qualify `anyhow::Result`
  (infallible). Cascade: `mod.rs` (`target`,
  `rebased_cwd`) and `copy.rs` (unguarded-child guard)
  drop obsolete `.map_err(from_anyhow)` / wrap tail calls
  in `Ok(...?)`; still-anyhow `mock.rs` (`guard_from_rel`
  adapter via `&anyhow::Error::from(e)`, 4 resolve tail
  `Ok(...?)` bridges), `oxdock-build` `assets.rs` (8
  obsolete `from_anyhow` on `join` dropped, 4
  `&anyhow::Error::from` adapters, 2 restored
  `from_manifest_env` lifts), `oxdock-core`
  (`handlers`/`import`/`native`/`remote`: 13
  `&anyhow::Error::from` adapters on join/tempdir/base/rel
  sites; 2 over-eager `resolve_read` adapters reverted,
  `cx.state.fs` is the still-anyhow `WorkspaceFs` trait
  object), `oxdock-fixture`, `oxdock-logic-tests`,
  `net-plugin`, `ssh-plugin` (2 each), `oxdock-cli`
  (`lib.rs` 4, `serve.rs` 7). Gates: `cargo test -p
  oxdock-fs` green (72 + 8 + 4 + 1), full `cargo test
  --workspace` green (93 targets, 2715 passed, 0 failed),
  `cargo clippy --workspace --all-targets` clean (zero
  warnings, incl. revert of 2 `useless_conversion`
  adapters), `rustfmt --edition 2024 --check` clean on all
  16 touched files.

- ZERO-BRIDGE END STATE (2026-11-28, per user order): when
  B4 (and #350) is done, nothing bridged remains. No
  `Ok(f(...)?)` trait bridges, no
  `.map_err(anyhow::Error::from)` adapters, no
  `.map_err(from_anyhow)` lifts on native callees.
  `anyhow` survives only as transport *inside* still-migrating
  files (`anyhow::Error::from` into a keyed owner). Every
  bulk from here on removes bridges it touches; the final
  bulk deletes the last one.

- B4h (2026-11-28): `PathLike` trait flipped to
  `DiagnosticResult` (`join`, `new_from_str`, `new_root`,
  `new_root_from_str` default follows). Contained: 2
  implementors (`GuardedPath`, `UnguardedPath`), zero
  external users (only referenced in `lib.rs` def +
  `path.rs` impls). `GuardedPath` impls are native
  passthrough (bridges deleted); `UnguardedPath` impls
  retyped (infallible `Ok(...)` bodies unchanged).
  `lib.rs` gains the `DiagnosticResult` import; the
  `WorkspaceFs` trait there stays anyhow (its own bulk
  later). `path.rs` keeps exactly 2 transport mentions
  (`anyhow::Error::from` inside `lift_io_err`,
  `from_anyhow` for still-anyhow `new_guarded`): no
  bridges, no `use anyhow`. Gates: `cargo test -p
  oxdock-fs` green (72 + 8 + 4 + 1), full `cargo test
  --workspace` green (93 targets, 2715 passed, 0 failed),
  `cargo clippy --workspace --all-targets` clean (zero
  warnings), `rustfmt --edition 2024 --check` clean on both
  touched files (`lib.rs`, `path.rs`).

- B4i (2026-11-28): fs resolver-core cluster (eighth B4
  conversion bulk). `PathResolver::new`,
  `new_guarded`, `from_eager_roots`, `new_lazy`,
  `from_manifest_env`, `snapshot_concrete`,
  `rebased_cwd`, `ensure_cache` plus
  `CargoScratch::target/tmp/ensure_materialized` return
  `DiagnosticResult`. `Backend::new` was already native
  (passthrough); `virtual_snapshot_anchor` infallible.
  Already-keyed `cwd_outside_snapshot_root` returns the
  diagnostic directly; bare `create_dir_all` in `tmp`
  lifts through a new private `lift_io_err` in `mod.rs`;
  `ensure()`/`join()` chains pass through (clippy
  `needless_question_mark` cleanup on `target`). Two new
  typed ctors (not debt): `manifest_dir_missing`
  (`fs.path.manifest_missing`, takes `&VarError`,
  message names the `MANIFEST_DIR` constant) and
  `cache_guard_no_parent` (`fs.cache.guard_no_parent`,
  takes the guard, mirrors `install_no_parent`). Zero
  `anyhow::Error::new`, `.with_context`, `use anyhow`
  remain in `mod.rs`. Zero-bridge deletions this bulk
  turns up: 5 `from_anyhow` bridges dropped in
  `resolve.rs` (`ensure_cache`/`rebased_cwd` now native),
  `new_guarded` bridge dropped in `path.rs`,
  `from_manifest_env` lifts dropped in `assets.rs` (2)
  and `mod.rs` (3 `lift_dispatch_error`); `target` loses
  its `Ok(...?)`. Adapters where still-anyhow ctors take
  `&anyhow::Error`: `assets.rs` (2:
  `manifest_dir_missing`, `manifest_dir_missing_for_dsl_
  resolution`), `oxdock-core` (`state.rs`/`steps.rs`
  scratch, `mcp` 2 session guards), `ssh` `keys.rs`
  (host_key_resolver). `oxdock-mcp` `read_guarded` already
  carried the `&anyhow::Error::new(err)` adapter, now
  correct. Gates: `cargo test -p oxdock-fs` green
  (72 + 8 + 4 + 1), full `cargo test --workspace` green
  (93 targets, 2715 passed, 0 failed), `cargo clippy
  --workspace --all-targets` clean (zero warnings),
  `rustfmt --edition 2024 --check` clean on all 10
  touched files.

- B4j (2026-11-28): fs git cluster (ninth B4
  conversion bulk). `ensure_git_identity`,
  `read_config`/`write_config` (`config.rs`: 4
  sigs), `current_head_commit`, `has_git_dir`,
  `copy_from_git`, `GitCommand::output`
  (`mod.rs`: 4 sigs) return `DiagnosticResult`.
  Already-keyed `git_identity_miri`,
  `git_config_get/set_failed`,
  `git_copy_outside_build_context`,
  `git_ls_tree_failed`, `git_path_not_in_rev`,
  `git_show_failed`, `git_submodule_unsupported`
  return directly. Two new typed ctors (not
  debt): `git_config_query_failed`
  (`fs.git.config_query_failed`, takes key +
  `&io::Error`) and `git_config_write_failed`
  (`fs.git.config_write_failed`) for the two
  bare spawn sites. Bare `strip_prefix` maps to
  the keyed `git_copy_outside_build_context`
  owner with its historic frame replayed
  natively; bare unix `symlink` lifts through a
  new private `lift_spawn_err` in `mod.rs`;
  `GitCommand::output` keeps its inner
  `failed to run {desc}` frame natively. All
  8 obsolete `map_err(anyhow::Error::from)`
  bridges deleted (every callee was already
  native); all 15 anyhow `.with_context`
  contexts replayed byte-identical via native
  `.with_contexts` (17 frame sites incl. the 2
  `GitCommand`/symlink lifts, recorded as
  FRAME-DEBT). Cascade: `lib.rs` trait impl and
  `oxdock-render` `EmbeddedFiles` gain the
  required `Ok(...?)` transport bridge (trait
  still anyhow); `handlers.rs` `copy_from_git`
  untouched (trait-object call, still anyhow).
  `use anyhow` gone from both git files. Gates:
  `cargo test -p oxdock-fs` green
  (72 + 8 + 4 + 1), full `cargo test --workspace`
  green (93 targets, 2715 passed, 0 failed),
  `cargo clippy --workspace --all-targets` clean
  (zero warnings), `rustfmt --edition 2024
  --check` clean on all 5 touched files.

- B4k (2026-11-28): fs trait + impls cluster (tenth B4
  conversion bulk, largest so far). `discover_workspace_root`,
  the 100-sig `WorkspaceFs` trait (decl + defaulted bodies),
  the `PathResolver` trait impl, the 50-sig `MockFs` impl,
  and the 47-sig `EmbeddedFiles` impl return
  `DiagnosticResult`. `use anyhow` gone from `lib.rs`,
  `mock.rs`, `embedded.rs`; `fs_diag` import in `lib.rs`
  unconditional. `discover_workspace_root` gains one new
  typed ctor `cwd_determine_failed`
  (`fs.cwd.determine_failed`, takes `&io::Error`) and
  replays 4 historic frames natively (FRAME-DEBT).
  `mock_join_failed` now takes `&Diagnostic` (compliance:
  last `&anyhow::Error` ctor param on the fs surface
  eliminated); dead `anyhow_err` test helper removed.
  Bare-std unguarded bodies lift through a new private
  `lift_io_err` in `lib.rs` (no historic contexts existed,
  bytes identical). New `oxdock-render/src/diagnostics.rs`
  with `embedded_not_utf8`
  (`render.embedded.not_utf8`, byte-identical message)
  for the one banned `.context` inside the trait impl
  (`engine.rs` host-fn `.context` sites stay: D-scope
  func-macro item, not fs cascade). Zero-bridge order
  applied: 48 `Ok(...?)` stripped in the `PathResolver`
  impl, 4 in `MockFs`, 35 in `EmbeddedFiles` (direct
  delegation; `install_file_atomic` normalized to the
  imported `DiagnosticResult`). Cascade adapters
  (`&anyhow::Error::from(...)`) at 72 trait-object call
  sites across `handlers.rs` (59), `args.rs` (8),
  `import.rs` (4 `Err(first)` transports), `remote.rs`,
  `state.rs`, `assets.rs`, `cli`, `net-plugin`
  (still-anyhow ctors). `import.rs` `Err(first) =>` match
  arm untouched. Gates: `cargo test -p oxdock-fs` green
  (72 + 8 + 4 + 1), full `cargo test --workspace` green
  (93 targets, 2717 passed, 0 failed; +2 new render
  diagnostics tests), `cargo clippy --workspace
  --all-targets` clean (zero warnings), `rustfmt
  --edition 2024 --check` clean on all 16 touched files.

- B4l (2026-11-28): fs io cluster (eleventh and final B4
  bulk). `io.rs` carried the last fs-surface bridges: 19
  bare-std `.map_err(anyhow::Error::from)
  .map_err(from_anyhow)` pairs now route through new confined
  `lift_io_err`/`lift_io_ctx` helpers (mirroring
  `access.rs`/`copy.rs`); the one non-io pair
  (`String::from_utf8` in the miri `read_to_string`)
  collapses to a single-map transport; 3 inline
  `from_anyhow(...).with_contexts(...)` transports route
  through `lift_io_ctx` (single ownership). Zero banned
  constructs remain in `io.rs`. `policy.rs` verified
  clean (0 anyhow mentions, no conversion needed). B4
  COMPLETE: every fs production file returns
  `DiagnosticResult`; remaining fs `anyhow` mentions are
  the `from_anyhow` owner, lift-helper transports, doc
  comments, and test-only `anyhow::Result` scaffolding.
  Gates: `cargo test -p oxdock-fs` green
  (72 + 8 + 4 + 1), full `cargo test --workspace` green
  (93 targets, 2717 passed, 0 failed), `cargo clippy
  --workspace --all-targets` clean (zero warnings),
  `rustfmt --edition 2024 --check` clean.

- C2 (2026-11-28): exec core ctor flip (first ctor-flip bulk).
  All 60 `exec/diagnostics.rs` ctors `reason: &anyhow::Error`
  to `&Diagnostic` (incl. the `Option` variant); new verbatim
  `eval_dispatch_fallback(&str)` owner for the lift fallback;
  `reason_sample` test helper; 90 B4k cascade adapters unwrapped;
  51 genuine lifts via `lift_dispatch_error` (`.into()` for io
  sources, direct passthrough for native). Rendering regression
  surfaced by `task_poll_unknown_id_fails`: the old
  `{anyhow:#}` flattened the whole chain into each layer's
  text, the new `{Diagnostic}` rendered one layer, so the
  `not found` cause dropped out of `to_string()`. Drawing-board
  fix (no test-only shape pins): single-owner chain joining.
  Production renders via `anyhow` `{:#}` (`oxdock/src/main.rs`);
  that join owns the chain, so `Diagnostic` `Display` stays
  one layer (a walk here prints every cause twice, proven by
  4 pin failures plus the production render path). Bare-message
  wrappers keep the child object as source (chain join renders
  the depth; 6 `&std::io::Error` sites rebuild via
  `Error::new(kind, to_string())` since this toolchain's
  `io::Error` has no `Clone`). Inlining wrappers (message
  embeds the cause, sourceless since HEAD) regain full-chain
  text through the new `flatten_chain` owner (`": "`-join over
  one-layer node texts, byte-identical to the old
  `{anyhow:#}` flattening); `eval_dispatch_failed` and
  `eval_remote_fetch_missing` revert to sourceless (the
  `snapshot_outer_without_exit_has_no_source` pin demands
  sourceless fallback). A `Display`-walk attempt was
  implemented, verified duplicating, and reverted. Gates:
  full `cargo test --workspace` green (93 targets, 2717
  passed, 0 failed), `cargo clippy --workspace
  --all-targets` clean (zero warnings), `rustfmt --edition
  2024 --check` clean on all 15 touched files. Tally update:
  B4 checked above leaves B: 1 open (B3); the §E AMEND-entry
  count (B: 2) is that entry's point-in-time record and stays
  untouched.

- C3 (2026-11-28): build ctor flip (second ctor-flip bulk).
  All 14 `oxdock-build/src/diagnostics.rs` ctors
  `reason: &anyhow::Error` to `&Diagnostic`; new verbatim
  `operation_failed_fallback(&str)` owner for the lift fallback
  (`operation_failed(&Diagnostic)` delegates via `flatten_chain`,
  same shape as `eval_dispatch_failed`/`eval_dispatch_fallback`);
  `reason_sample` test helper; `flatten_chain` reused from
  `oxdock_core::exec::diagnostics` (single ownership, never
  restated). All 14 inlining wrappers stay sourceless with
  `flatten_chain` text (byte-identical to the old `{anyhow:#}`
  flattening); `from_anyhow` gains the transport-echo skip
  (`cause.to_string() != found.message()`) so
  `anyhow::Error::from(diag)` round-trips do not duplicate
  frames. Adapters: 9 native `Diagnostic` sites unwrapped to
  `&e` (invalid_out_dir, module_path_rejected,
  manifest_for_dsl_resolution, dsl_escapes, dsl_read,
  manifest_missing, workspace_root, final_workdir_missing,
  out_dir_create, stage_copy, script_execution direct);
  3 anyhow sites lift-then-wrap via `from_anyhow` +
  outer ctor (collect_assets over `gather_assets`,
  script_parse x2 over `parse_script`; inner fallback text
  is verbatim so the outer `parse error:`/`failed to collect:`
  bytes match); `emit_embed_module` (`syn::Error`) and
  `sync_tree` (`io::Error`) go direct via `e.into()` transport
  into `from_anyhow`. Zero banned constructs remain in build
  prod code (no `Error::new`, no `bail!`, no `.context` /
  `.with_context`, no `&anyhow::Error` params; only
  `from_anyhow` owner, `e.into()` transports, and test-only
  `anyhow::Result` scaffolding). Gates: `cargo test -p
  oxdock-build` green (27 passed), full `cargo test
  --workspace` green (93 targets, all `test result: ok`,
  zero failures; the two `error: unexpected argument
  '--invalid-oxdock-flag-xyz'` lines are expected fixture
  stderr), `cargo clippy --workspace --all-targets` clean
  (zero warnings), `rustfmt --edition 2024 --check` clean on
  both touched files.

- C4a (2026-11-28): utils ctor flip + `flatten_chain` move
  (first C4 bulk). `flatten_chain` moved to the
  `oxdock-diagnostics` leaf as the single owner (utils cannot
  depend on core without a cycle: core depends on utils);
  `exec::diagnostics` keeps a `pub use` re-export so all ~40
  in-module call sites work unchanged, build keeps importing
  via exec with no logic restated. Both `oxdock-utils`
  ctors `reason: &anyhow::Error` to `&Diagnostic` via
  `flatten_chain` (leaf import, no new dep); new verbatim
  `pack_failed_fallback`/`unpack_failed_fallback` owners
  (`pack_failed`/`unpack_failed` delegate, same shape as C2
  `eval_dispatch_failed`/`fallback` and C3
  `operation_failed`/`fallback`); new `pack_from_anyhow`
  pack-direction lift sibling to the existing `from_anyhow`
  (unpack direction) so pack io (`tar.pack.failed`) and
  unpack io (`tar.unpack.failed`) never cross keys; both
  lifts gain the transport-echo skip. `tar.rs`: 4 pack io
  sites to `pack_from_anyhow(e.into())`, 5 unpack io sites
  to `from_anyhow(e.into())`, each a single layer (pack/unpack
  io IS the failure, no outer wrap unlike C3 collect_assets);
  3 `apply` callback sites unchanged (lossless lift,
  sanctioned boundary). Zero banned constructs in utils prod
  (no `Error::new`, no `bail!`, no `.context`/`.with_context`,
  no `&anyhow::Error` params). Gates: `cargo test -p
  oxdock-utils` 9 passed, `-p oxdock-diagnostics` 12 passed,
  full `cargo test --workspace` green (93 targets, all
  `test result: ok`, zero failures), `cargo clippy
  --workspace --all-targets` clean, `rustfmt --edition 2024
  --check` clean on all 4 touched files.

- C4b (2026-11-28): pty ctor flip (second C4 bulk). All 4
  `oxdock-pty/src/diagnostics.rs` ctors (`pty_alloc_failed`,
  `pty_master_reader_failed`, `pty_master_writer_failed`,
  `pty_spawn_failed`) `reason: &anyhow::Error` to
  `&Diagnostic` via leaf `flatten_chain` (pty already depends
  only on `oxdock-diagnostics`, no new dep, no cycle); all 4
  inlining wrappers stay sourceless with `flatten_chain` text
  (byte-identical to the old `{reason:#}` flattening). New
  verbatim `operation_failed_fallback` owner
  (`pty.operation.failed`) plus `from_anyhow` reclaim lift
  with transport-echo skip (same shape as C3 build and C4a
  utils); `operation_failed(&Diagnostic)` delegates via
  `flatten_chain`. `run.rs`: all 4 portable-pty sites
  (`openpty`, `try_clone_reader`, `take_writer`,
  `spawn_command`, each `anyhow::Error`) lift-then-wrap
  (`let inner = from_anyhow(e); pty_*_failed(func, &inner)`,
  same shape as C3 `collect_assets_failed`) so the
  func-prefixed outer keeps its distinct key while call sites
  stay `format!`-free. Zero banned constructs in pty prod
  (no `Error::new`, no `bail!`, no `.context`/`.with_context`,
  no `&anyhow::Error` params; remaining `Error::new` hits are
  inside `mod tests`). Gates: `cargo test -p oxdock-pty`
  green (19 passed plus integration target), full `cargo test
  --workspace` green (93 targets, all `test result: ok`,
  zero failures), `cargo clippy --workspace --all-targets`
  clean (zero warnings), `rustfmt --edition 2024 --check`
  clean on both touched files.

- C4c (2026-11-28): mcp ctor flip (third C4 bulk). All 7
  `oxdock-mcp/src/diagnostics.rs` ctors
  (`session_guard_workspace_root`,
  `session_guard_script_root`, `session_script_parse_failed`,
  `session_script_read_failed`, `stdio_serve_failed`,
  `stdio_service_failed`, `serve_runtime_build_failed`)
  `reason: &anyhow::Error` to `&Diagnostic` via leaf
  `flatten_chain` (mcp already depends on
  `oxdock-diagnostics`, no new dep); all 7 inlining wrappers
  stay sourceless with `flatten_chain` text (byte-identical
  to the old `{reason:#}` flattening). New verbatim
  `operation_failed_fallback` owner
  (`mcp.operation.failed`) plus `from_anyhow` reclaim lift
  with transport-echo skip (same shape as C3/C4a/C4b);
  `operation_failed(&Diagnostic)` delegates via
  `flatten_chain`. `server.rs`: 3 fs sites to native `&err`
  unwraps (double-transport `anyhow::Error::from`/`new`
  around already-keyed `Diagnostic`s removed); 1 parser site
  (`anyhow::Result` carrier, likely keyed `dsl.*` inside) to
  lift-then-wrap. `lib.rs`: 3 third-party sites (rmcp
  `ServerInitializeError`/`JoinError`, tokio `io::Error`) to
  lift-then-wrap via `from_anyhow(err.into())`. Zero banned
  constructs in mcp prod (no `Error::new`, no `bail!`, no
  `.context`/`.with_context`, no `&anyhow::Error` params;
  remaining hits inside `mod tests`). Gates: `cargo test -p
  oxdock-mcp` green (11 + 26 + 13 passed), full `cargo test
  --workspace` green (93 targets, all `test result: ok`,
  zero failures), `cargo clippy --workspace --all-targets`
  clean (zero warnings), `rustfmt --edition 2024 --check`
  clean on all 3 touched files.

- C4d (2026-11-28): process ctor flip (fourth C4 bulk). All
  4 `sys/oxdock-process/src/diagnostics.rs` ctors
  (`run_wait_failed`, `job_assign_failed`,
  `synthetic_failed`, `spawn_interactive_window_failed`)
  `reason: &anyhow::Error` to `&Diagnostic` via leaf
  `flatten_chain`; all 4 inlining wrappers stay sourceless
  with `flatten_chain` text (byte-identical to the old
  `{reason:#}` flattening). New verbatim
  `synthetic_failed_fallback` owner
  (`proc.run.synthetic_failed`); `synthetic_failed`
  delegates via `flatten_chain`. `from_anyhow` upgraded
  from top-level `downcast` to the chain-walk reclaim with
  transport-echo skip (same shape as C4a/C4b/C4c), so
  `.context(...)` frames above a keyed payload survive the
  Miri-arm mapping. `shell_manager.rs`: `run_wait_failed`
  site to native `&err` unwrap (the wait chain is already
  keyed; drops the `anyhow::Error::from`
  double-transport). `shell.rs`:
  `spawn_interactive_window_failed` site to lift-then-wrap
  via `from_anyhow(e.into())`. `child.rs` (cfg(windows),
  not compilable on this host): `assign_job` converted
  `anyhow::Result` to `DiagnosticResult`, io errors lift
  via `from_anyhow(e.into())` and wrap in the previously
  dead `job_assign_failed` ctor with the Win32 API name as
  a native `with_contexts` frame (replaces banned
  `Error::new(...).context(...)`); caller drops its
  `from_anyhow` bridge to native `Err(err)` per the
  zero-bridge order. Message byte-identical
  ("<ApiName> failed: <io>"); key becomes the precise
  `proc.run.job_assign_failed` (was generic
  `synthetic_failed`). Needs a Windows check pass.
  `synthetic.rs` (cfg(miri)): `resolve_write` flipped
  `anyhow::Result` to `DiagnosticResult` (fixes a latent
  miri-only type error: the `Guarded` arm already returned
  `DiagnosticResult` since B4f); the `Unguarded` arm holds
  the keyed `run_unguarded_writes_unsupported_miri`
  directly with no transport, and both `parse_command`
  callers ride the blanket `From` transport through their
  existing `?`. Verified with `RUSTFLAGS="--cfg miri"
  cargo check -p oxdock-process` (zero errors); the
  remaining miri `anyhow::Result` internals and their
  boundary lifts stay for a dedicated Miri bulk. Zero banned constructs
  in process prod (no `Error::new`, no `bail!`, no
  `.context`/`.with_context`, no `&anyhow::Error` params;
  remaining hits inside `mod tests`). Gates: `cargo test
  -p oxdock-process` green (121 passed), full `cargo test
  --workspace` green (93 targets, all `test result: ok`,
  zero failures), `cargo clippy --workspace --all-targets`
  clean (zero warnings), `rustfmt --edition 2024 --check`
  clean on all 5 touched files.

- C4e (2026-11-29): markdown ctor flip (fifth C4 bulk). The
  single `oxdock-markdown-plugin/src/diagnostics.rs` ctor
  (`toc_option_check_failed`) `reason: &anyhow::Error` to
  `&Diagnostic` via leaf `flatten_chain`; the inlining
  wrapper stays sourceless with `flatten_chain` text
  (byte-identical to the old `{reason:#}` flattening). New
  verbatim `toc_option_check_failed_fallback` owner
  (`md.toc.option_check_failed`); `toc_option_check_failed`
  delegates via `flatten_chain`. New `from_anyhow`
  chain-walk reclaim lift with transport-echo skip (same
  shape as C4a-C4d), so genuinely keyed payloads wrapped
  in anyhow (e.g. future keyed `check_value_at`) survive
  the flip boundary. `markdown.rs`: all 4 per-key
  `check_value_at` sites (anyhow carrier, parser-side
  `bail!` conversion tracked under Section D tag.rs) to
  direct `.map_err(md_diag::from_anyhow)?`: the wrapper is
  a verbatim passthrough (no outer prefix), so a
  lift-then-wrap would overwrite any reclaimed key;
  `from_anyhow` already falls back to
  `md.toc.option_check_failed` verbatim for unkeyed
  errors.
  Zero banned constructs in markdown prod (no
  `Error::new`, no `bail!`, no `.context`/`.with_context`,
  no `&anyhow::Error` params; remaining hits inside `mod
  tests`). Gates: `cargo test -p oxdock-markdown-plugin`
  green (26 + 1 + 1 passed), full `cargo test --workspace`
  green (93 targets, all `test result: ok`, zero
  failures), `cargo clippy --workspace --all-targets`
  clean (zero warnings), `rustfmt --edition 2024 --check`
  clean on both touched files (C4e markdown).

- C4f (2026-11-29): ssh ctor flip (sixth C4 bulk). All 7
  `oxdock-ssh-plugin/src/diagnostics.rs` ctors
  (`host_key_resolver_failed`, `key_guard_failed`,
  `host_key_stat_failed`, `host_key_read_failed`,
  `host_key_write_failed`, `key_path_join_failed`,
  `dial_failed`) `reason: &anyhow::Error` to `&Diagnostic`
  via leaf `flatten_chain`; all 7 stay sourceless-or-io-
  sourced with `flatten_chain` text (byte-identical to the
  old `{reason:#}` flattening). New verbatim
  `host_key_write_failed_fallback` owner
  (`ssh.key.write_failed`); `host_key_write_failed`
  delegates via `flatten_chain`. New `from_anyhow`
  chain-walk reclaim lift with transport-echo skip (same
  shape as C4a-C4e). `keys.rs`: all 7 already-keyed
  `oxdock-fs` `DiagnosticResult` sites to native `&e`
  unwraps (drops the `anyhow::Error::from`/`new`
  double-transport); the first-start-race write arm to
  direct `return Err(err)` (verbatim passthrough per the
  C4e lesson: wrapping would overwrite the reclaimed
  key). `runtime.rs`: 2 `russh::client::connect`
  foreign-boundary sites to lift-then-wrap
  (`dial_failed` keeps its bare outer + func prefix, so
  the outer key is correct). Out of scope: `funcs.rs`
  `anyhow::Error::new(keyed)` (oxdock-func boundary
  transport, D-scope) and the `is_io_kind(&anyhow::Error)`
  predicate (transport read of a keyed owner, not a ctor).
  Zero banned constructs in ssh prod (no `Error::new`, no
  `bail!`, no `.context`/`.with_context`, no
  `&anyhow::Error` params; remaining hits inside `mod
  tests`). Gates: `cargo test -p oxdock-ssh-plugin` green
  (13 + 68 passed), full `cargo test --workspace` green
  (93 targets, all `test result: ok`, zero failures),
  `cargo clippy --workspace --all-targets` clean (zero
  warnings), `rustfmt --edition 2024 --check` clean on
  all 3 touched files (C4f ssh).

- C4g (2026-11-29): net ctor flip (seventh C4 bulk). All
  12 `oxdock-net-plugin/src/diagnostics.rs` ctors
  (`fetch_request_failed`,
  `fetch_redirect_location_not_ascii`,
  `remote_transport_spawn_failed_outer`,
  `remote_streaming_call_failed`, `remote_end_stream_failed`,
  `remote_response_item_failed`, `remote_stdin_end_failed`,
  `remote_response_failed`,
  `remote_fetch_source_unreadable`,
  `remote_transfer_scratch_tempdir_failed`,
  `remote_stream_write_failed`, `remote_stream_flush_failed`)
  `reason: &anyhow::Error` to `&Diagnostic` via leaf
  `flatten_chain`; all 12 prefixed inlining wrappers stay
  sourceless with `flatten_chain` text (byte-identical to
  the old `{reason:#}` flattening). New
  `operation_failed`/`operation_failed_fallback` owners
  (`net.operation.failed`, mirroring build/mcp/pty) plus
  `from_anyhow` chain-walk reclaim lift with
  transport-echo skip (same shape as C4a-C4f).
  `fetch.rs`: 3 foreign (ureq/header-decode) sites to
  lift-then-wrap. `remote/session.rs`: 9 foreign
  (muxio/spawn-transport) sites to lift-then-wrap
  (including the double-prefix
  `remote_transport_spawn_failed_outer`, whose inner is
  the reclaimed keyed `remote_transport_spawn_failed`);
  2 already-keyed `oxdock-fs` sites (`fs.metadata`,
  `GuardedPath::tempdir`) to native `&e` unwraps (drops
  the `anyhow::Error::from` double-transport). No
  signature changes: the B3 TransferStage redesign stays
  untouched, so `remote/session.rs` retains its 11
  `anyhow::Error::new(...)` transport wrappers around the
  flipped ctors (lifting already-keyed payloads is
  chain-transparent, so no key or text is lost); they
  convert when B3 flips the session surface to
  `DiagnosticResult`. Zero `&anyhow::Error` params across
  net prod (no new `bail!`, no new `.context`/`.with_context`;
  `Error::new` remains only as the B3-pending session
  transport plus `mod tests` fixtures). Gates: `cargo test -p oxdock-net-plugin` green
  (38 + 38 passed), full `cargo test --workspace` green
  (93 targets, all `test result: ok`, zero failures),
  `cargo clippy --workspace --all-targets` clean (zero
  warnings), `rustfmt --edition 2024 --check` clean on
  all 3 touched files.

- F1 (2026-11-29): ssh func-label centralization (first
  Section F bulk). New single-owner `pub(crate)` consts in
  `oxdock-ssh-plugin/src/funcs.rs` (same shape as the
  `FIELD_*`/`OPT_*` pattern): `FUNC_EXEC` (`SSH_EXEC`, 8
  prod sites), `FUNC_CONNECT` (`SSH_CONNECT`, 7 prod
  sites), `FUNC_SERVE` (`SSH_SERVE`, 5 prod sites), plus
  `MODULE_SSH` (`SSH`, 5 registry-lookup/registration
  sites). `runtime.rs` (8 dial/auth/channel caller labels)
  and `validate.rs` (`parse_serve_endpoint` caller label)
  import from `funcs.rs`; no new dep, no cycle (same-crate
  module imports). Explicitly left inline per the Section F
  exemptions: single-use `SSH_ACCEPT`/`SSH_DEQUEUE`/
  `SSH_CLOSE`, `SSH_*` message templates owned inside
  ctors, `SSH_*_INFO`/`SSH_SERVER`/`SSH_SESSION` type
  registrations, doc-example DSL scripts, and test pins.
  Zero behavior change (const values byte-identical to the
  retired literals). Gates: `cargo test -p oxdock-ssh-plugin`
  green (13 + 68 passed), full `cargo test --workspace`
  green (93 targets, all `test result: ok`, zero failures),
  `cargo clippy --workspace --all-targets` clean (zero
  warnings), `rustfmt --edition 2024 --check` clean on all
  3 touched files (`funcs.rs`, `runtime.rs`,
  `validate.rs`).

- F2 (2026-11-29): markdown centralization audit (second
  Section F bulk). The plugin was already centralized
  (`FIELD_*` in `diagnostics.rs`, `OPT_*` in `markdown.rs`
  from earlier bulks); audit found one qualifying shared
  literal: the tree-layout wire value, now
  `TOC_FORMAT_TREE` in `markdown.rs` (default arm + match
  arm, so a rename is one edit). Explicitly assessed out
  per the Section F exemptions: single-use `MARKDOWN`
  registration, `inline` (one prod match arm), ` | `
  default (one prod site), `level`/`text`/`anchor` output
  keys (one prod site each), the four
  `TOC option '{OPT_*}'` caller labels (each unique; one
  const each would be indirection, `format!` is banned at
  call sites), message templates owned inside ctors,
  `#[options]` macro-input defaults (cannot reference
  consts; third spelling of the `tree` default, pinned by
  the options static), doc examples, and test pins (tests
  keep raw option keys as behavior pins). Observed but
  untouched (bytes pinned, not this bulk's scope): the
  `TOC option '{OPT_*}'` labels carry literal braces (no
  interpolation). Zero behavior change. Gates:
  `cargo test -p oxdock-markdown-plugin` green (26 + 1 + 1
  passed), full `cargo test --workspace` green (93 targets,
  all `test result: ok`, zero failures),
  `cargo clippy --workspace --all-targets` clean (zero
  warnings), `rustfmt --edition 2024 --check` clean on the
  touched file (`markdown.rs`).

- F3 (2026-11-29): net func-label centralization (third
  Section F bulk). Ten single-owner `pub(crate)` consts in
  `oxdock-net-plugin/src/endpoints.rs` (same shape as the
  `FIELD_*`/`OPT_*` pattern): `MOD_NET`/`MOD_SSH` plus
  `FUNC_NET_LISTEN`/`FUNC_NET_CONNECT`/`FUNC_NET_PORT`/
  `FUNC_NET_ADDR`/`FUNC_NET_ACCEPT`/`FUNC_SSH_SERVE`/
  `FUNC_SSH_CONNECT`/`FUNC_SSH_EXEC`. The
  `classify_service_call` canonicalization table (the
  compared-as-a-unit core: bare and `MOD::BASE` spellings
  left, canonical right) now references consts in patterns
  and returns; `check_service_bound` compares against
  consts. `funcs.rs` imports them for all multi-use caller
  tags (`NET` module slot/registration/pre-run ×6,
  `NET_LISTEN` ×2, `NET_ACCEPT` ×2, `NET_CONNECT` ×5) and
  reuses the table consts at its single-use `NET_PORT`/
  `NET_ADDR` resolver sites (no new consts). The ssh-side
  `FUNC_*` (F1) stays untouched: crate-local ownership,
  net receives labels as `&str` params. Explicitly
  assessed out per exemptions: short bases (`LISTEN`,
  `SERVE`, ...) single-use in the table, single-use
  `NET_FETCH` caller tag, `NET_LISTEN_INFO`/`NET_LISTENER`
  type registrations, `NET_*` message templates owned
  inside ctors, doc examples, and test pins (validate +
  endpoints tests keep raw labels as behavior pins,
  including the closed-world `classify_service_call`
  enforcement test). `validate.rs`, `fetch.rs`,
  `remote/session.rs` verified zero prod sites, untouched.
  Zero behavior change (const values byte-identical; match
  semantics unchanged). Gates:
  `cargo test -p oxdock-net-plugin` green (38 + 38 passed),
  full `cargo test --workspace` green (93 targets, all
  `test result: ok`; one run hit the known pre-existing
  environmental `oxdock-fs` pid-reuse flake
  `lazy_resolver_bare_snapshot_selection_creates_nothing`,
  green on retry per the H2a/B2 precedent, zero F3 files
  touch `oxdock-fs`), `cargo clippy --workspace
  --all-targets` clean (zero warnings),
  `rustfmt --edition 2024 --check` clean on both touched
  files (`endpoints.rs`, `funcs.rs`).

- F4 (2026-11-29): core centralization audit (fourth
  Section F bulk). Core was already centralized:
  `function_names.rs` owns STD func labels (registry-lock
  test pins every const against `builtin_registrations`),
  the `KEYWORD_*` leaf owns flow keywords (B4 move), and
  `FIELD_*` owns diagnostic keys. The audit found one
  drift: `exec/import.rs` passed raw `"BREAK"`/
  `"CONTINUE"` literals to `import_flow_crosses_boundary`
  while every other call site (`handlers.rs`, `static_check.rs`,
  `diagnostics.rs`) uses `KEYWORD_BREAK`/
  `KEYWORD_CONTINUE`; normalized to the consts (zero new
  consts, zero remaining raw flow-label literals in prod).
  Explicitly assessed out per the Section F exemptions:
  full diagnostic keys (each unique; prefix consts would
  force a runtime concat at every construction site),
  message templates owned inside ctors, macro inputs, doc
  examples, and test pins. Zero behavior change. Gates:
  `cargo test -p oxdock-core` green (433 + 629 + 12 + 2),
  full `cargo test --workspace` green (93 targets, all
  `test result: ok`, zero failures),
  `cargo clippy --workspace --all-targets` clean (zero
  warnings), `rustfmt --edition 2024 --check` clean on the
  touched file (`exec/import.rs`).

- F5 (2026-11-29): parser centralization (fifth Section F
  bulk). The parser was already centralized for command
  spellings (`KEYWORD_*` in `constants.rs`, consumed by the
  `declare_commands!` table) and type names (`*_TYPE_NAME`
  in `tag.rs`); the one cross-command shared set still
  inline was the workspace root labels. New single-owner
  consts in `constants.rs` (glob-re-exported like
  `KEYWORD_*`): `WORKSPACE_SNAPSHOT` / `WORKSPACE_LOCAL` /
  `WORKSPACE_CACHE` / `WORKSPACE_SYSTEM`. `commands.rs`
  consumes them at all 5 prod sites:
  `REMOTE_RESERVED_WORDS`, the `WORKSPACE` `OneOf`
  metadata, the `WORKSPACE` lowering match (guard + 4
  arms), and the `COPY` / `SYMLINK` `--from-workspace`
  matches. Match semantics unchanged (const patterns).
  Explicitly assessed out per the Section F exemptions:
  `syntax:` / description / example-fence spellings
  (message templates + doc examples), test pins (post-7168
  pins plus the `command.rs` unit tests and the `lib.rs`
  `test_lower_mock` test helper), the `WorkspaceTarget`
  `Display` arms in `ast.rs` (per-arm single-use rendering,
  owned by the impl like ctor-owned templates), and flag
  short-names (`local`, `from_workspace`, ...) — each pair
  lives inside one `declare_commands!` block (spec + lower
  ~20 lines apart), so the block itself is the single
  owner; unlike the root labels they never span commands.
  Zero behavior change. Gates:
  `cargo test -p oxdock-parser` green (267 + 303 passed),
  full `cargo test --workspace` green (exit 0, 93 targets,
  all `test result: ok`, zero failures),
  `cargo clippy --workspace --all-targets` clean (exit 0,
  zero warnings), `rustfmt --edition 2024 --check` clean
  on both touched files (`constants.rs`, `commands.rs`).

- F6 (2026-11-29): remaining-crates audit (sixth and last
  Section F bulk; zero code changes). Swept prod sections
  (pre-`#[cfg(test)]`, plus the `#[cfg(all(test,
  not(miri)))]` gate in `oxdock-fs` git config that a naive
  `cfg(test)` scan miscounts) of all nine remaining crates
  for shared/compared/renamed uppercase literals:
  `oxdock-pty` prod has zero uppercase literals (the
  `FUNC`/`SSH_PTY_RUN` hits are all `diagnostics.rs` test
  pins; prod label ownership lives in the ssh plugin via
  F1); `oxdock-build` prod has only single-use env reads
  plus the already-centralized `FINGERPRINT_SALT_ENV` /
  `FORCE_REBUILD_ENV` salts (the `COPY`/`WRITE`/`ECHO`
  literals are `track.rs`/`assets.rs` test pins);
  `oxdock-mcp` prod already consumes `STATUS_TOOL_NAME`
  at all 6 `server.rs` sites (raw `MCP_STATUS` only in
  tests); `oxdock-process` prod has only single-use env /
  flag / rev literals (`NAME`/`PORT` hits are all
  `expand.rs` test pins); `oxdock-fs` `PATH` is already
  `pub const` (`env.rs:122`), git identity env names
  (`GIT_AUTHOR_NAME`, ...) appear once each in prod
  fallback lists, `HEAD` is a single-use git rev literal;
  `oxdock-utils`, `oxdock-pipe` (`crates/sys/oxdock-pipe`),
  `cli` (`oxdock/`), and `oxdock-embed` prod have zero
  qualifying literals. Explicitly assessed out per the
  exemptions: all test pins, single-use literals, and
  ctor-owned message templates. Zero behavior change (no
  code touched). Gates: tree identical to F5-gated HEAD
  (`a5c47aaf`), so F5's runs stand — `cargo test
  --workspace` green (exit 0, 93 targets, zero failures),
  `cargo clippy --workspace --all-targets` clean (exit 0,
  zero warnings); `rustfmt` vacuous (no touched files).

- D1 (2026-11-29): `exit_code_of` first migration
  (`core/exec/state.rs` task completion; D `exit_code_of`
  item stays OPEN). The `Err(err)` arm of the background
  `try_wait` observer wrapped the keyed payload in
  `anyhow::Error::new` only to read it back: `try_wait`
  already returns `DiagnosticResult` (B1k
  `BackgroundHandle`), so the wrap was a pure transport
  echo. Replaced with `exit_code_of_diag(&err)` (mirrors
  `exit_code_of` over the same source walk: `ExitRequest`
  or keyed `dsl.eval.exit_requested` first-found) and
  `state_diag::flatten_chain(&err)` (documented
  `{anyhow:#}`-equivalent; the wrap carried no extra
  frames, so the stored text is byte-identical). Import
  narrowed to `exit_code_of_diag` (no other
  `exit_code_of` use in the file; `anyhow` still used by
  `const_mutation_error`, untouched). Remaining
  `exit_code_of(&anyhow)` sites explicitly NOT migrated
  (blocked, not stays): `remote.rs:731` (err from
  `RemoteRunner::run_remote`, needs B3 typed-error
  redesign), `steps.rs:147` (thread-join anyhow, needs
  the D thread-`DiagnosticResult` redesign),
  `args.rs:372` (inside `lift_dispatch_error(err:
  anyhow::Error)` — the signature itself is the
  transport), `serve.rs:532` (engine-thread-join anyhow,
  same thread-boundary family). The `&anyhow::Error`
  walker is deleted only when the last transport is
  keyed. Zero behavior change. Gates:
  `cargo test -p oxdock-core` green (433 + 629 + 12 + 2),
  full `cargo test --workspace` green (exit 0, 93 targets,
  all `test result: ok`, zero failures; one run hit the
  known timing-flaky `background_killed_when_unrelated_
  step_fails` kill-timeliness bound, green on retry,
  unrelated path — the test never touches completion
  error rendering), `cargo clippy --workspace
  --all-targets` clean (exit 0, zero warnings),
  `rustfmt --edition 2024 --check` clean on the touched
  file (`exec/state.rs`).

- D2 (2026-11-29): `eval_int_arg_resolve` +
  `std_pipe_{read,create}_failed` verify-and-close (D item
  ticked `[x]`; zero code changes — the conversion the
  REOPENED text demanded already landed: all three ctors
  take typed `&Diagnostic` sources, `eval_int_arg_resolve`
  and both `std_pipe_*` ctors inline the inner verbatim
  via `flatten_chain` with no wrapper, and the five
  `args.rs` call sites (`resolve_arg` 488,
  `pipe_reader`/`pipe_writer` 2310/2314/2750/2792) pass
  the native `Diagnostic` straight through since those
  producers all return `DiagnosticResult`). Verified zero
  `anyhow::Error::new(&err)` / `Error::new(err)`
  ctor-arg adapters remain anywhere in `core` prod, and
  the inners keep the sourced typed owner
  `os_pipe_creation_failed(&std::io::Error)` in
  `pipe/slot.rs:257` (message + `FIELD_ERR`, chain
  intact). D item closed. Gates: code tree identical to
  the D1-gated tree (only the plan file changed since),
  so D1's runs stand — `cargo test -p oxdock-core`
  (433 + 629 + 12 + 2), full `cargo test --workspace`
  (exit 0, 93 targets, zero failures), `cargo clippy
  --workspace --all-targets` (exit 0, zero warnings).

- D3 (2026-11-29): `oxdock-embed` gather fns conversion (D
  item ticked `[x]`). New `crates/oxdock-embed/src/
  diagnostics.rs` owns seven keyed `embed.gather.*` ctors:
  `read_assets_failed`, `guard_entry_failed`,
  `read_file_failed`, `read_metadata_failed` take typed
  `&Diagnostic` and inline via `flatten_chain`, sourceless
  (same shape as `build.assets.collect_failed`); `file_
  type_failed(&std::io::Error)` and `entry_not_under_root
  (StripPrefixError)` keep bare messages with the typed
  error as `.with_source` (never inlined: `flatten_chain`
  and `Display` already join the source once, so inlining
  would print the cause twice — caught in review, fixed
  before gating); `entry_path_not_utf8` is parameterless
  beyond the path. `gather_assets` /
  `collect_assets_recursive` (`lib.rs`) flipped to
  `DiagnosticResult`; all six `.with_context(|| format!
  (...))` sites replaced with keyed ctors, call sites pass
  structured data only. The `anyhow` dep is dropped from
  `oxdock-embed/Cargo.toml` (`oxdock-diagnostics` added):
  zero `anyhow::` paths remain in embed src. Callers:
  `oxdock-build/src/assets.rs:233` passes the native
  `Diagnostic` straight into `collect_assets_failed`
  (verbatim, `from_anyhow` lift deleted on this path);
  `oxdock-macros` `syn::Error::new(span, e.to_string())`
  sites need no change (`Display` carries the inlined
  chain). Tests pin all 7 keys plus `flatten_chain`
  single-print output and the io source link (one
  `#[allow(clippy::disallowed_methods,
  disallowed_types)]` on the `StripPrefixError` sample
  helper only, per repo precedent; `Error::other` per
  `io_other_error`). D item closed. Gates on the final
  tree: `cargo test -p oxdock-embed` (10 passed),
  `cargo test -p oxdock-build` (27 + 4 passed),
  `cargo test --workspace` (exit 0, 93 targets, all
  `test result: ok`, zero failures), `cargo clippy
  --workspace --all-targets` (exit 0, zero warnings),
  `rustfmt --edition 2024 --check` clean on all three
  touched files (`embed/lib.rs`, `embed/diagnostics.rs`,
  `build/assets.rs`).

- B3a (2026-11-29): net `remote/session.rs` Diagnostic-native
  (B3 stays OPEN for B3b: core `remote.rs` + trait + mocks).
  All 17 session fns flipped to `DiagnosticResult`; every
  `anyhow::Error::new` wrapper stripped, leaving keyed
  payloads intact. Muxio/foreign errors still lift via the
  existing `from_anyhow` (reclaim-or-fallback, unchanged);
  bare `?` now rides natively on `GuardedPath`, fs,
  serde_json, pipe-guard, and `tar` (all already keyed).
  Five new keyed `net.remote.*` I/O ctors
  (`stdout_route_failed`, `stderr_route_failed`,
  `result_stage_write_failed`, `fetch_stage_read_failed`,
  `stage_hash_failed`) follow the owning module's inline
  convention (no `with_source`, matching
  `remote_transport_spawn_failed`); all 5 pinned in the
  distinct-key test. Guest-EXIT relay carries
  `ExitRequest` as `.with_source` under the
  `remote_target_exit_status` head, so `exit_code_of_diag`
  finds the code and `{err:#}` renders the target line
  plus the typed request exactly once (doc updated for
  the inverted layering). Interim bridges, all commented
  for B3b removal: one `Ok(run_remote_inner(...)?)` at
  the trait impl (blanket `From<Diagnostic>`), two
  `rewind` + one `new_spill` `from_anyhow` lift (core
  still anyhow). The `tar::unpack_from` apply closure
  stays `anyhow::Result` per the B6 boundary (closure
  bodies untouched). Also fixed a pre-existing
  `needless_question_mark` in `hash_and_len`. Gates:
  `cargo test -p oxdock-net-plugin` (38 + 38 passed),
  full `cargo test --workspace` (exit 0, 93 targets, all
  `test result: ok`, zero failures), `cargo clippy
  --workspace --all-targets` (exit 0, zero warnings),
  `rustfmt --edition 2024 --check` clean on both touched
  files (`remote/session.rs`, net `diagnostics.rs`).

- B3b (2026-11-29): core `remote.rs` Diagnostic-native +
  `RemoteRunner` trait flip + mock/test implementors. B3 CLOSED.
  All 12 core fns to `DiagnosticResult`; zero `anyhow::`
  sites remain in `core/exec/remote.rs`. `render_dsl_literal`
  failure maps via `.with_source` under
  `eval_remote_unrenderable_var` (chain preserved, outer
  stays head). Runner errors wrap via
  `eval_remote_exit_status` / `eval_remote_transport_failed`
  with the runner `Diagnostic` as source, keyed off
  `exit_code_of_diag` (migrates the D `remote.rs:731`
  `exit_code_of` site). Two new keyed ctors
  (`eval_remote_push_file_read_failed`,
  `eval_remote_push_file_write_failed`) follow the
  `rewind_failed` inline style for the `apply_push_file`
  stream loop; both pinned in key + wording tests.
  `route_stdio` backend writes reuse
  `eval_stream_write_failed` (its doc already covers
  REMOTE replay). `steps.rs` drops the now-mistyped
  `lift_dispatch_error` on both remote arms;
  `handlers.rs` `dispatch_remote` / `dispatch_copy`
  bridge via `Ok(...?)` (blanket `From`, H-pattern).
  Net `session.rs`: B3a interim bridges removed (trait
  implemented directly, `rewind` / `new_spill` bare `?`);
  `apply_push_*` inside the `tar::unpack_from` `anyhow`
  closure bridged via `.map_err(anyhow::Error::from)`
  (sanctioned B6 boundary). Muxio `from_anyhow` lifts
  untouched (foreign boundary). Test-only mocks convert
  at a single boundary: `mock_failed`
  (`test.remote.mock_failed` + `{err:#}` inline,
  `ExitRequest` chained as source so guest EXIT codes
  survive exactly like the production relay);
  `DyingRunner` returns a keyed `Diagnostic` directly and
  renders via `anyhow::Error::from` to match the
  production CLI `{:#}` chain-join path (`Diagnostic`
  Display is intentionally one layer). Also simplified
  the guest-mode early return (`needless_question_mark`
  left over by the flip). Gates: all 19 remote
  integration tests pass (incl. EXIT-relay value pin and
  death-mid-stream cause pin), full `cargo test
  --workspace` (exit 0, 93 targets, all `test result:
  ok`, zero failures), `cargo clippy --workspace
  --all-targets` (exit 0, zero warnings), `rustfmt
  --edition 2024 --check` clean on all 7 touched files.

- D-thread (2026-11-29): core ASYNC/task worker threads to
  `DiagnosticResult` (D `exit_code_of` item stays OPEN with
  two sites named below). `ThreadJoinHandle` join type
  flipped to `JoinHandle<DiagnosticResult<()>>`; `reap()`
  `Ok(Err)` arm is now direct (`exit_code_of_diag(&diag)`
  + store, no chain walk, no `exit_code_of`, no
  `lift_dispatch_error` fallback — a bare exit without a
  diagnostic is impossible by type, so the unkeyed-fallback
  branch is deleted). Both worker bodies (`handlers.rs`
  ASYNC spawn + task spawn, 6 `anyhow::Error::new`
  wrappers) return keyed `Diagnostic`s directly;
  `execute_steps(...)?` rides natively. `thread_context`
  stays (read by `reemit_error`; now only populated by
  directly-constructed handles). `steps.rs` `use
  anyhow::Result` removed: the file is fully
  `DiagnosticResult` (dispatch sites still pass anyhow
  errors INTO `lift_dispatch_error`, interim-carrier
  shape, untouched). Tests rewritten Diagnostic-native
  (panic, wrapped-context via `with_contexts`, bare-exit
  via keyed `eval_exit_requested` + contexts); the
  unkeyed-fallback test deleted with its branch
  (unreachable: `Err` is always keyed); new direct pin
  keeps the `(None, Some)` re-emit relay covered.
  Render-identical: worker frames were always native
  inside the payload (`outer` split only replayed
  migration-era parent `.context` layers, empty in prod).
  Explicitly NOT migrated (blocked, not stays):
  `serve.rs:532` (cli `errors.rs` serve_* owners are still
  `anyhow::Error`, `Engine::run_script` public API flip is
  its own bulk) and `args.rs:372` (inside
  `lift_dispatch_error`, 60+ anyhow callers remain); the
  `&anyhow::Error` walker deletes only with the last
  transport. Gates: `cargo test -p oxdock-core` green
  (433 + 629 + 12 + 2), full `cargo test --workspace`
  green (exit 0, 93 targets, all `test result: ok`, zero
  failures), `cargo clippy --workspace --all-targets`
  clean (exit 0, zero warnings), `rustfmt --edition 2024
  --check` clean on both touched files (`exec/steps.rs`,
  `exec/handlers.rs`).

- Engine `run_script` family (2026-11-29): `Engine`
  `run_script` / `run_steps` / `run_script_on` /
  `run_steps_on` / `run_script_file_on` /
  `run_steps_without_snapshot` plus `parse_script` /
  `parse_script_with_modules` /
  `parse_script_with_modules_and_exports` flipped to
  `DiagnosticResult` (the `D-thread` entry's
  "`Engine::run_script` public API flip is its own bulk"
  is now done; `serve.rs:532` stays open on the serve
  error-owner conversion only). New
  `engine_parse_failed(&ParseError)` lift in core
  `exec/diagnostics.rs` (typed-source shape, same as
  `import_parse_failed`): reclaims the parser's keyed
  `Diagnostic` verbatim when `ParseError::diagnostic()`
  is present, else owns the full parser text under
  `dsl.engine.parse_failed`; key pinned in the
  distinct-key test (fallback sample, since the
  keyed sample reclaims `dsl.typing.max_depth`), both
  directions pinned in wording tests (fallback key +
  text, reclaim key + message). `run_steps` drops the
  `Ok(...?)` bridge (direct native return). Callers:
  `oxdock-mcp` `session_script_parse_failed` and
  `oxdock-build` `script_parse_failed` take
  `&Diagnostic` directly (`from_anyhow` bridges
  removed); CLI `parse_cli_script` stays anyhow via
  `anyhow::Error::from(e)`; serve engine thread holds
  via interim `.map_err(anyhow::Error::from)` (commented
  for the serve bulk to remove, B3a pattern). Test-only
  bridges (`Ok(...?)` in `custom_types.rs`, net/ssh
  `run_script` helpers, `parse_string_with_std_modules`,
  parity-harness `.and_then` adapter, mock
  `mock_failed(anyhow::Error::from(diag))` closures)
  keep harness code anyhow-internal at the boundary.
  Render note: `Diagnostic` Display stays one layer, so
  the 7 runtime `const.rs` inner-cause pins across 6 tests
  (`cannot mutate CONST` under the step frame) now
  chain-join via `flatten_chain` (the documented
  `{anyhow:#}`-equivalent); parse-time head pins
  untouched. Gates: `cargo test -p oxdock-core` green
  (433 + 629 + 12 + 2), full `cargo test --workspace`
  green (exit 0, 93 targets, all `test result: ok`, zero
  failures), `cargo clippy --workspace --all-targets`
  clean (exit 0, zero warnings), `rustfmt --edition 2024
  --check` clean on all 15 touched files.

- Serve error-owner conversion (2026-11-29): the 15
  net-gated CLI serve-path ctors in `errors.rs`
  (`remote_serve_*`, `fetch_*`, `serve_*`,
  `push_source_*`) flipped to `Diagnostic`; reason
  params `&anyhow::Error` -> `&Diagnostic`, chain text
  `format!("{reason:#}")` -> `flatten_chain` (byte-identical:
  `{anyhow:#}` over a reclaimed `Diagnostic` equals its
  `flatten_chain`, B3a net inline-text convention, no
  `with_source`), `anyhow::Error::new(diag)` wrappers
  dropped (direct tail return, no `let_and_return`).
  `serve.rs` call sites drop all 10
  `&anyhow::Error::from` / `&anyhow::Error::new`
  adapters (`&err` / `&e` verbatim); the 4 bare-return
  sites hold via explicit `anyhow::Error::from`
  (sanctioned `From` transport, serve fns stay
  `anyhow::Result` interim carriers with keyed owners;
  the apply-callback `Err` rides the B6 boundary shape).
  Engine thread interim bridge removed (direct
  `DiagnosticResult` join); outcome renders via
  `flatten_chain` + new `crate::exit_code_of_diag`
  re-export (`core exec/mod.rs`, `cli lib.rs`), so guest
  EXIT codes still relay and multi-frame chains still
  join without the anyhow carrier. `fetch`/`pack`
  spill-path `{err:#}` renders untouched (still anyhow
  values). Tests: new `sample_reason` keyed helper
  replaces the 14 `anyhow!("...")` reason literals;
  key pins hold via `anyhow::Error::from` wrap at the
  test boundary, message pins read `.message()`
  directly. Explicitly NOT migrated (follow-up bulks):
  serve fns to `DiagnosticResult` (needs keyed owners
  for the `io::Result` spill/hash sites) and the
  remaining CLI `errors.rs` owners. Gates: `cargo test
  -p oxdock-cli` green (50 + 12), `cargo test -p
  oxdock-core --lib` green (433), full `cargo test
  --workspace` green (2721 passed, 0 failed),
  `cargo clippy --workspace --all-targets` zero
  warnings, `rustfmt --edition 2024 --check` clean on
  all 4 touched files.

- Serve fn flip (2026-11-29): `FetchStage::new`,
  `feed_exec`, `prepare_staging`, `pack_manifest` to
  `DiagnosticResult`; 4 new keyed io owners in
  `errors.rs` (`serve_fetch_spill_write_failed`,
  `serve_fetch_member_failed`,
  `serve_push_spill_flush_failed`,
  `serve_push_spill_hash_failed`, all `&std::io::Error`
  typed-source with inlined `{reason:#}` text, net
  convention, no `with_source`). Spill write
  (`feed_exec`), member read/write/flush (prepare
  callback, one key mirroring
  `eval_unarchive_member_failed`), push flush + hash
  re-read (`pack_manifest`) now keyed; every other `?`
  was already `DiagnosticResult` (fs resolver fns,
  `TransferStage::new_spill`/`rewind`, `tar::pack_to` /
  `unpack_from`). Callback stays `anyhow::Result` (B6
  boundary): member wraps ride `?` auto-`From`
  (transparent, reclaimed by `from_anyhow`), the
  symlink arm holds via explicit
  `anyhow::Error::from` (sanctioned transport; bare
  `Err(ctor)` does not auto-convert). Call-site
  renders: `feed_exec`/`pack_manifest` via
  `flatten_chain`, `prepare_staging` keeps the
  `"fetch unpack: "` wire prefix over
  `flatten_chain`. `serve()` stays `anyhow::Result`
  (documented interim carrier: only foreign muxio
  registration errors + the keyed stdio gate; a keyed
  `RpcServiceEndpointError` owner is its own bulk).
  `use anyhow::Result` dropped from `serve.rs` (only
  three qualified `anyhow::` paths remain). Tests: new
  `io_err()` sample helper (`BrokenPipe`/`"boom"`,
  never `anyhow!`); 4 key pins + 4 exact message pins.
  Gates: `cargo test -p oxdock-cli` green (50 + 12),
  `cargo test -p oxdock-core --lib` green (433), full
  `cargo test --workspace` green (93 targets ok, zero
  failures), `cargo clippy --workspace --all-targets`
  zero warnings, `rustfmt --edition 2024 --check`
  clean on both touched files.

- CLI startup error-owner conversion (2026-11-29): the 5
  startup-path ctors in `errors.rs` (`guard_workspace_root`,
  `guard_script_path`, `read_script_at`, `read_script_stdin`,
  `create_shell_temp_dir`) plus the 6 windows re-exec ctors
  (`shell_temp_missing_parent`, `determine_current_exe`,
  `guard_system_temp_dir`, `construct_temp_shell_path`,
  `copy_shell_runner`, `spawn_shell_from`) flipped to
  `Diagnostic`; reason params `&anyhow::Error` ->
  `&Diagnostic` with `flatten_chain` (byte-identical), except
  the two raw-io sites (`read_script_stdin`,
  `determine_current_exe`) which take `&std::io::Error`
  typed-source with inlined `{reason:#}` text (serve-spill
  convention, no `with_source`). `spawn_shell_from` doc
  updated (spawn is `DiagnosticResult`, no anyhow chain).
  `lib.rs` call sites drop all 10
  `&anyhow::Error::from` / `&anyhow::Error::new`
  adapters (`&e` / `&err` verbatim); anyhow-fn
  `return Err(...)` sites hold via explicit
  `anyhow::Error::from` (sanctioned `From` transport,
  lib fns stay `anyhow::Result` interim carriers), and
  the `ok_or_else` missing-parent site wraps the same way.
  Tests: `sample_reason` / `io_err` helpers ungated
  (shared by serve + startup pins); key pins hold via
  `anyhow::Error::from` wrap at the test boundary, message
  pins read `.message()` directly (no `anyhow!`, no
  downcast in the message tests). Explicitly NOT migrated
  (follow-up bulks): pure CLI flag/shape ctors
  (`feature_required`, `offline_conflict`, endpoints,
  `publish_*`, `module_unlinked`, `unexpected_flag`,
  script-flag, `arg_*`, `remote_*`, `script_stdin_missing`,
  shell/mcp gates) and the `bail!("{}", usage())` /
  `bail!("{}", version())` help/version sites. Gates:
  `cargo test -p oxdock-cli` green (50 + 12), full
  `cargo test --workspace` green (exit 0, all
  `test result: ok`, zero failures), `cargo clippy
  --workspace --all-targets` zero warnings,
  `rustfmt --edition 2024 --check` clean on both touched
  files (`errors.rs`, `lib.rs`).

- CLI flag/shape error-owner conversion (2026-11-29): the
  remaining 25 `errors.rs` ctors flipped to `Diagnostic`
  (`feature_required`, `offline_conflict`,
  `endpoint_duplicate_*`, `listen_*` x4, `publish_*` x3,
  `module_unlinked`, `unexpected_flag`,
  `script_flag_needs_path`, `script_not_local`,
  `arg_not_utf8`, `arg_lex_error` (`&lexopt::Error` stays,
  `{reason:#}` is the foreign Display, not a chain),
  `remote_requires_value`, `remote_requires_shape` (lean),
  `script_stdin_missing`, `shell_needs_tty`,
  `shell_unsupported_in_result`, `mcp_*` x3).
  `publish_inner_invalid` takes `Diagnostic` by value and
  inlines via `flatten_chain` (was `{reason:#}` over the
  `Diagnostic`); `arg_lex_error` keeps its foreign-type
  `{reason:#}` inline. All 25 bodies converted by the same
  three mechanical edits (`-> Diagnostic`, drop `let diag`,
  tail-position `Diagnostic::new`), so no message or key
  changed. Call sites: `endpoints.rs` (11 bare `return
  Err(...)` wrapped in `anyhow::Error::from`; `.map_err(...)?
  ` sites auto-convert via `?`, untouched), `lib.rs` (21
  bare returns/`Some`/`ok_or_else`/`map_err` value sites
  wrapped: 13 default-feature plus 8 lean-only
  `feature_required` / `remote_requires_shape` branches
  caught in review), `mcp.rs` (2 gates
  wrapped). Lib fns stay `anyhow::Result` interim carriers
  (foreign `RemoteInventory`/`registry.bind_all` anyhow
  sites remain). Tests: all 25 key-table entries wrapped
  in `anyhow::Error::from`; the 6 downcast-based message
  tests now read `.message()` directly (zero
  `downcast_ref` outside the key-pin loop, zero `anyhow!`
  in the module). The stray-`;` lesson: dropping
  `let diag =` leaves a tail `;` (found `()`), fixed by
  converting all 25 tails to tail position. Explicitly NOT
  migrated (own bulks): the `bail!("{}", usage())` /
  `bail!("{}", version())` help/version sites (D item:
  needs keyed owners + `run()` match rework) and the
  test-only `lib.rs` `.context` (allowed test
  scaffolding). Gates: `cargo test -p oxdock-cli` green
  (50 + 12), full `cargo test --workspace` green (93
  targets ok, zero failures; the two
  `--invalid-oxdock-flag-xyz` lines remain expected
  fixture stderr), `cargo clippy --workspace --all-targets`
  zero warnings, `rustfmt --edition 2024 --check` clean on
  all 4 touched files (`errors.rs`, `lib.rs`,
  `endpoints.rs`, `mcp.rs`), plus lean gates
  `cargo check -p oxdock-cli --no-default-features
  --all-targets` clean (one pre-existing manifest-only
  `unused dependency muxio-sync-rpc-server` warning, no
  `Cargo.toml` touched) and `cargo test -p oxdock-cli
  --no-default-features` green (44 + 12).

- CLI carrier flip part 1: endpoints + `read_script`
  (2026-11-29, answers the open challenge to migrate the
  carriers, not just the ctors). `parse_listen_arg`,
  `parse_publish_arg`, `build_registry` (`endpoints.rs`)
  and `read_script` (`lib.rs`) flipped to
  `DiagnosticResult`; all 13 `anyhow::Error::from`
  envelopes from the last two bulks deleted at these
  sites (direct tail returns / native `?`). No new
  owners needed: net-plugin boundaries (`add_mapping`,
  `bind_all`, `parse_endpoint_ref`, `parse_remote_arg`,
  `RemoteInventory::build`/`validate_script`) already
  return `DiagnosticResult`, fs resolver fns are native,
  and the io/lexopt sites already had keyed owners — the
  leaves-first staging pays off. Anyhow parents hold via
  blanket `From` with zero caller changes (`lib.rs`
  `build_registry`/`parse_*`/`read_script` sites,
  `mcp.rs` `read_script` site). `endpoints.rs` tests
  read `.key()` directly (3 stale `Diag` imports
  dropped). `serve_mcp` stays `anyhow::Result` for the
  lib bulk: `oxdock_mcp::init_handler` is still a foreign
  anyhow boundary needing a lift decision. Follow-up
  bulks: lib parse layer (`Options::parse`, `drain_tail`,
  `value_string`, lean validators), lib run layer
  (`run`, `execute*`, `maybe_reexec`, `run_shell`,
  `run_script`) + help/version keyed owners (D item) +
  `serve_mcp`, then public callers. Gates:
  `cargo test -p oxdock-cli` green (50 + 12),
  `cargo test -p oxdock-cli --no-default-features`
  green (44 + 12), `cargo clippy -p oxdock-cli
  --all-targets` zero warnings, `rustfmt --edition 2024
  --check` clean on both touched files (`endpoints.rs`,
  `lib.rs`).

- CLI carrier flip part 2: parse-leaf validators
  (2026-11-29, leaves before `Options::parse` so the
  `bail!(usage/version)` help/version sites and the
  `run()` string-match rework stay untouched for their
  own D-item bulk). `value_string`, `reject_url_script`,
  `oxdock_net_plugin_stub_parse_remote`,
  `check_no_net_remotes`, `check_no_net_endpoints`
  (`lib.rs`) plus the `drain_tail` closure inside
  `Options::parse` flipped to `DiagnosticResult`; all 5
  `anyhow::Error::from` envelopes at these sites
  deleted (direct tail returns / native `?`).
  `Options::parse` itself stays `anyhow::Result`
  interim carrier: its `parser.next()?` lexopt plumbing
  still rides blanket `From`, and the two `bail!`
  help/version sites need keyed owners first. Anyhow
  parents hold via blanket `From` with zero caller
  changes (`?` sites untouched, lean tests keep
  `downcast_ref` since the carrier is still anyhow).
  Follow-up: `Options::parse` flip + help/version keyed
  owners + `run()` match rework, then run layer
  (`run`, `execute*`, `maybe_reexec`, `run_shell`,
  `run_script`) + `serve_mcp` lift decision, then
  public callers. Gates: `cargo test -p oxdock-cli`
  green (50 + 12), `cargo test -p oxdock-cli
  --no-default-features` green (44 + 12),
  `cargo clippy -p oxdock-cli --all-targets` zero
  warnings, `rustfmt --edition 2024 --check` clean on
  `lib.rs`, `cargo check -p oxdock-cli
  --no-default-features --all-targets` clean.

- CLI carrier flip part 3: `Options::parse` + help/version
  owners + `run()` key-match rework (2026-11-29, closes
  the D item: `bail!(usage/version)` sites). Two new
  keyed owners in `errors.rs`: `help_requested`
  (`cli.help_requested`, message is the full usage text
  byte for byte) and `version_requested`
  (`cli.version_requested`, message is the version line
  byte for byte via `super::version()` so the text stays
  single-sourced). `Options::parse` flipped to
  `DiagnosticResult`: 6 `anyhow::Error::from` envelopes
  deleted (direct tail returns), both `bail!` sites
  replaced with the new ctors, and `parser.next()?`
  lexopt plumbing mapped explicitly via
  `errors::arg_lex_error` (blanket `From` no longer
  papers over it). `run()` matches on `err.key()` now
  instead of `err.to_string() == usage()/version()`;
  the fallthrough holds via `anyhow::Error::from(err)`
  since `run()` stays `anyhow::Result` interim carrier.
  Tests: lean `net_flags` site reads `.key()` directly
  (`downcast_ref` deleted), help/version tests pin both
  key and byte-identical message, and both keys are
  registered in the `net_shape_errors_carry_stable_keys`
  uniqueness table (review amend). Follow-up: run layer
  (`run`, `execute*`, `maybe_reexec`, `run_shell`,
  `run_script`) + `serve_mcp` lift decision, then
  public callers. Gates: `cargo test -p oxdock-cli`
  green (50 + 12), `cargo test -p oxdock-cli
  --no-default-features` green (44 + 12),
  `cargo clippy -p oxdock-cli --all-targets` zero
  warnings, `rustfmt --edition 2024 --check` clean on
  `lib.rs` + `errors.rs`, `cargo check -p oxdock-cli
  --no-default-features --all-targets` clean.

- CLI carrier flip part 4: private run layer + `run_script`
  (2026-11-29). `run_cli_steps`, `parse_cli_script`,
  `print_dry_run`, `execute_with_shell_runner` (+ its
  `shell_runner` bound), `execute_for_test`,
  `maybe_reexec_shell_to_temp` (windows-only),
  `run_shell`, and pub `run_script` flipped to
  `DiagnosticResult`; 7 `anyhow::Error::from` envelopes
  deleted (direct tail returns / native `?`, incl. the
  `parse_cli_script` reclaim-or-passthrough map and the
  stdin double-`map_err`). No new owners: core
  (`run_steps_*`, `parse_script_with_modules` via
  `engine_parse_failed`, `validate_steps_*`,
  `dry_run_closure`), fs (`PathResolver`,
  `materialize`, `copy_file_from_unguarded`), net-plugin,
  and `spawn_interactive_shell` are already native, and
  the io/lexopt sites kept their keyed owners — the
  leaves-first payoff again. `unlinked_module_error`
  returns `Option<Diagnostic>` now (direct ctor); its
  test reads `.key()`. `execute()` holds via one
  `Ok(...?)` A1 bridge; `run`, `execute_with_result`,
  `process_exit_code` stay anyhow interim carriers with
  zero changes. Tests: shell-runner closure drops its
  `.context` for native `?` (the exit-code `.context`s
  are inherent-method calls on anyhow values and stay
  as allowed test scaffolding; `use anyhow::Context`
  removed as unused). `maybe_reexec` is `#[cfg(windows)]`
  so its 3 changed lines ride inspection-only on macOS
  (mechanical envelope deletions, same pattern as the
  compiled sites). `run_script` callers are safe (only
  `tests/integration/script.rs`, `.unwrap()`-only).
  Follow-up: public `run`/`execute`/`execute_with_result`/
  `process_exit_code` + `serve_mcp` lift decision
  (`oxdock_mcp::init_handler` still foreign anyhow;
  `build_inner` underneath is already `DiagnosticResult`),
  then binary + integration callers. Gates:
  `cargo test -p oxdock-cli` green (50 + 12),
  `cargo test -p oxdock-cli --no-default-features`
  green (44 + 12), `cargo clippy -p oxdock-cli
  --all-targets` zero warnings (one `Ok(...?)`
  lint fixed by returning the native call directly),
  `rustfmt --edition 2024 --check` clean on `lib.rs`,
  `cargo check --workspace --all-targets` clean.

- CLI carrier flip part 5: public run layer + `serve_mcp` +
  `init_handler` + binary (2026-11-29, closes the public
  CLI surface). `run`, `execute`, `execute_with_result`
  to `DiagnosticResult` (9 `anyhow::Error::from`
  envelopes deleted: run fallthrough, remote/mcp gates,
  shell-unsupported, plus the `Ok(...?)` bridge in
  `execute` dropped for a direct tail return; `serve::serve()` rides the new
  `errors::from_anyhow` reclaim lift); `process_exit_code`
  takes `&Diagnostic` via `exit_code_of_diag`
  (last `&anyhow::Error` walker in CLI gone).
  `serve_mcp` (`mcp.rs`) to `DiagnosticResult` (2
  envelopes deleted, `Ok(...?)` tail simplified to a
  direct return; 11 envelopes combined with `lib.rs`). `init_handler` goes native instead of a
  boundary lift: `from_built` to `DiagnosticResult`,
  infallible `from_parts` to direct `Self` return
  (`new` keeps its anyhow signature, body simplified) —
  zero new owners in oxdock-mcp since `build_inner`,
  `reject_reserved_metas`, `build_tool_table` were
  already native. New CLI lift owner `errors::from_anyhow`
  (mirrors `mcp_diag::from_anyhow`: reclaim-or-fallback,
  outer frames via `with_contexts`, transport echoes
  skipped) + `operation_failed_fallback`
  (`cli.operation_failed`), both registered in the
  key-uniqueness table; `#[cfg_attr(not(net),
  allow(dead_code))]` since the only call site
  (`serve()`) is net-gated. Binary renders via
  `flatten_chain` (chain-preserving; `{err:#}` on
  `Diagnostic` would print one layer only) with
  `Diagnostic`/`DiagnosticResult`/`flatten_chain`
  re-exported through `oxdock-cli` and the `oxdock`
  facade (no manifest changes). Tests: exit-code test
  rebuilt on `with_source`-chained `ExitRequest` +
  `with_contexts` frames (inherent-method `.context`s
  on anyhow values were already import-free, so the
  `use anyhow::Context` removal stood); 2 lean
  `downcast_ref` sites read `.key()` directly; mcp
  `session.rs` untouched (only `.is_err()`/`.expect()`/
  message pins, all behavior-identical). Gates: full
  `cargo test --workspace` green (zero failures; the two
  `--invalid-oxdock-flag-xyz` lines remain expected
  fixture stderr), `cargo test -p oxdock-cli
  --no-default-features` green (44 + 12),
  `cargo clippy --workspace --all-targets` zero warnings,
  `rustfmt --edition 2024 --check` clean on all 7 touched
  files, `cargo check -p oxdock-cli --no-default-features
  --all-targets` + `cargo check -p oxdock --no-default-features`
  clean (one pre-existing manifest-only `muxio` warning,
  no `Cargo.toml` touched).

- CLI `serve()` flip to `DiagnosticResult` (2026-11-29,
  closes the last CLI interim-anyhow carrier). New keyed
  owner `serve_handler_register_failed`
  (`cli.serve_handler_register_failed`, method + inlined
  `{reason:#}` cause text, no `with_source`, net-module
  convention) for the foreign
  `muxio_rpc_service_endpoint::error::RpcServiceEndpointError`
  from the three `register_stream_handler` sites
  (handshake/exec/close method names inline, single-use
  per Section F). `serve()` to `Result<()>` (3 `?`
  bridges mapped, stdio-gate envelope deleted); `run()`
  calls it directly (`.map_err(from_anyhow)` deleted);
  `errors::from_anyhow` + `operation_failed_fallback`
  (`cli.operation_failed`) deleted with their
  uniqueness-table entry since the `serve()` site was
  the only caller. Only sanctioned anyhow remnants:
  `serve.rs` tar `apply`-callback envelope (B6 boundary,
  callback stays `anyhow::Result`) plus test-only
  `anyhow::Error::from` pins and the `#[cfg(test)]`
  `anyhow::anyhow!` port assertion. Gates: `cargo test
  -p oxdock-cli` green (50 + 12), lean green (44 + 12),
  `cargo clippy --workspace --all-targets` zero warnings,
  `rustfmt --edition 2024 --check` clean on all 3 touched
  files, full `cargo test --workspace` green (zero
  failures), lean `cargo check` clean (pre-existing
  manifest-only `muxio` warning).

- D `PumpDownstreamClosed` sentinel conversion (2026-11-29,
  closes the D pump-thread item). New keyed ctor
  `std_pump_downstream_closed`
  (`dsl.std.pump_downstream_closed`, parameterless like
  `std_pump_not_utf8`, message byte-identical to the old
  sentinel Display) + `KEY_STD_PUMP_DOWNSTREAM_CLOSED`
  single-spelling const (B1g pattern) with the ctor and
  both pump-loop guards referencing it, never literals.
  Nine `TextPumpState` fns (`push`, `flush`, `write`,
  `drain_into`, `push_case/trim/prefix/suffix/replace`)
  to `DiagnosticResult` (9 `anyhow::Error::new`
  envelopes deleted, guards become key comparisons);
  `BrokenPipe` arm returns the keyed stop signal
  directly. Sentinel struct + `Display`/`Error` impls
  deleted; `use anyhow::Result` import dropped (whole
  file was already `DiagnosticResult`). Docs: `write` and
  `std_pump_write_failed` comments now name the keyed signal. Tests: new key in
  the uniqueness table + message pin; thread-spawn and
  `.expect()` pump tests untouched (type-agnostic).
  Gates: `cargo test -p oxdock-core` green (433 + 629 +
  12 + 2; the two `--invalid-oxdock-flag-xyz` lines
  remain expected fixture stderr), workspace clippy zero
  warnings, `rustfmt --edition 2024 --check` clean on
  both files, full `cargo test --workspace` green (zero
  failures).

- C/D verify-and-close bulk (2026-11-29, no production
  code change): closed 3 stale bullets after grep
  verification. D pump-thread item boxed `[x]` (work
  landed in the prior bulk; zero `PumpDownstreamClosed`
  paths remain in `oxdock-core/src`). C `oxdock-pty`
  boxed `[x]` (zero `&anyhow` params; production is 4
  `from_anyhow` lifts in `run.rs` plus the owner; dep
  retained for the portable-pty foreign boundary). C
  `oxdock-build` kept OPEN (reopened 2026-11-29): the 2
  `from_anyhow` lifts in `assets.rs` erase concrete types
  (`assets.rs:237` `syn::Error` from
  `oxdock_embed::emit_embed_module`, `assets.rs:659`
  `std::io::Error` from `DirEntry::file_type`) with no
  `anyhow`-returning foreign boundary behind them, so
  the crate is not closable lift-only; remainder is 2
  typed-source ctors + `from_anyhow` deletion + `anyhow`
  dep drop, own bulk).
  C `oxdock-utils` boxed `[x]` (`pack_failed`/
  `unpack_failed` take `&Diagnostic`; zero
  `Error::new`/`bail!` in `tar.rs` production;
  `apply` callback stays `anyhow::Result` per
  sanctioned B6). Remaining `anyhow::` paths in the two
  closed crates are lift signatures plus test-only
  `anyhow!`/`Error::new`/`Result` fallback pins.
  Gates: `grep -rn &anyhow` zero hits in
  `oxdock-pty/src`, `oxdock-utils/src`,
  `oxdock-build/src`, `sys/oxdock-process/src`,
  `sys/oxdock-fs/src`; `grep Error::new/bail!` zero
  hits in `utils/tar.rs` production;
  `cargo test -p oxdock-pty -p oxdock-utils -p oxdock-build`
  green, `cargo test -p oxdock-core --lib` green (433).

- C `oxdock-build` conversion (2026-11-29, closes the
  reopened build remainder). 2 typed-source ctors:
  `emit_module_failed(&syn::Error)`
  (`build.assets.emit_failed`, syn text verbatim, same
  bytes the retired fallback produced) and
  `dir_entry_type_failed(&std::io::Error)`
  (`build.assets.dir_entry_type_failed`, io text
  verbatim). Call sites switched (`assets.rs:237` drops
  `.into()`, `:659` direct); `from_anyhow` deleted with
  its reclaim tests, replaced by key/message pins for
  both new ctors (plus uniqueness-table entries);
  6 `assets.rs` unit-test fns `anyhow::Result` to
  `DiagnosticResult` (all `?` arms already `Diagnostic`);
  `anyhow` moved to `[dev-dependencies]` for the
  integration-test `Result` convenience (production
  dep-free, `src` holds zero `anyhow::` paths).
  Gates: `cargo test -p oxdock-build` green (27 + 4),
  clippy zero warnings, `rustfmt --edition 2024 --check`
  clean on `diagnostics.rs` + `assets.rs`.

- D `check_value_at` conversion (2026-11-29, closes the D
  `check_value_at` item). `check_value`/`check_value_at`
  (`parser/tag.rs`) to `DiagnosticResult` (11 `bail!`
  envelopes deleted); 3 new `dsl.type.*` ctors in
  `parser/diagnostics.rs` (`type_mismatch_at` with
  `path`/`expected`/`got` fields, `record_missing_field`
  and `record_unknown_field` with `path`/`field`/
  `expected` fields; messages byte-identical to the
  retired `bail!` bytes) plus key/message pins and
  uniqueness-table entries. Call sites switched:
  core `typing.rs` (`check_option_value`), `args.rs`
  (`eval_host_return_failed`, `coerce_check_failed`),
  `native.rs` (`std_parse_args_arg_shape`),
  `state.rs` x2 (`eval_list_element_failed`) all drop
  `lift_dispatch_error` (each takes `&err` directly);
  markdown `markdown.rs` x4 to
  `toc_option_check_failed(&err)` passthroughs;
  markdown `from_anyhow` deleted with its reclaim tests;
  func-macro generated `?` arms untouched (Diagnostic
  rides `anyhow::Result` via blanket `From`, owned by
  the func-macro bullet). `tag.rs` holds zero
  `anyhow::` paths in production.
  Gates: `cargo test -p oxdock-parser` green (267 + 303),
  `-p oxdock-markdown-plugin` green (26 + 1 + 1),
  `-p oxdock-core` green (433 + 629 + 12 + 2),
  `-p oxdock-func-macro` green (9), full
  `cargo test --workspace` green (zero failures;
  `--invalid-oxdock-flag-xyz` lines remain expected
  fixture stderr), `cargo clippy -p oxdock-parser
  -p oxdock-markdown-plugin -p oxdock-core --all-targets`
  zero warnings, `rustfmt --edition 2024 --check` clean
  on all 8 touched files.

- D `macro_input.rs` proc-macro boundary conversion
  (2026-11-29, closes the D `macro_input.rs` item). `walk`
  is provably infallible (one site already discarded via
  `.ok()`, no `Err` arm exists), so `walk` returns `()`
  (9 call sites drop `?`/`.ok()`) and
  `script_from_braced_tokens` returns `String` directly.
  `split_modules_prefix` (already-keyed
  `macro_input_modules_prefix_other` returned directly,
  no `anyhow::Error::new` envelope) plus all four
  `parse_braced_tokens*` fns to `DiagnosticResult`; the
  `ParseError` mapping wraps the full pre-rendered
  `Display` text (message plus caret/location block)
  verbatim under the new `dsl.macro_input.parse_failed`
  fallback, since the proc-macro `syn::Error::new(span,
  string)` channel cannot carry a key and the full text
  is the only lossless payload. New ctor plus key/message
  pins and uniqueness-table entry; `use anyhow::Result`
  gone, `anyhow` moved to `[dev-dependencies]` for the
  single unit-test transport pin (zero `anyhow::` paths
  in production `src`; only doc comments mention it).
  Callers: `oxdock-macros` 2 `script_from_braced_tokens`
  sites drop dead `map_err` (format strings unchanged:
  `Diagnostic` `{:#}` is the message, which already is
  the full retired text, so bytes identical);
  `split_modules_prefix` site's `format!("{e:#}")`
  likewise unchanged; `fuzz_parity` helper holds the
  flipped callee via `From` (test-allowed transport);
  `parity_harness` `.and_then` to `.map`;
  14 unit-test + 11 integration-test `.expect` removals
  on the now-infallible rebuild.
  Gates: `cargo test -p oxdock-parser` green both with
  (307 + 317) and without (267 + 303) `proc-macro-api`,
  `-p oxdock-macros` green (19 + 1),
  `-p oxdock-logic-tests --test parity_harness` green
  (12), `--test oxdock_macro_corpus` green (31),
  `cargo clippy -p oxdock-parser -p oxdock-macros
  -p oxdock-logic-tests --all-targets` zero warnings,
  `rustfmt --edition 2024 --check` clean on all 7
  touched files, full `cargo test --workspace` green
  (zero failures; `--invalid-oxdock-flag-xyz` lines
  remain expected fixture stderr).

- D `russh Handler` interior conversion (2026-11-30, closes
  the D `russh Handler::Error` item). The two `type Error =
  anyhow::Error` assoc types stay ONLY because the foreign
  `russh` traits name them (`Handler for EphemeralHandler`
  at `auth.rs:93`, client `Handler for AcceptAnyHostKey` at
  `runtime.rs:257`); no keyed assoc type can cross that
  boundary. All 27 production
  `anyhow::Error::new(keyed_ctor(...))` sites (5 in
  `auth.rs` channel/data/announce paths, 22 in `funcs.rs`
  dequeue/serve/accept/pump/exit-status/connect/pty/run/exec
  paths) converted mechanically to `anyhow::Error::from(...)`,
  the sanctioned transparent transport: same outermost
  payload, no new frame, byte-identical rendering, and
  `From` (not `new`) is the compliant lift form per the
  zero-`new` rule. Production scan after the edit finds
  zero `bail!`/`Error::new`/`anyhow::anyhow`/`context()`
  sites across all plugin `src` files (remaining
  `with_contexts` hit is the native `Diagnostic` method,
  plus doc comments). Untouched by design: `runtime.rs`
  dial/auth/channel paths (already `from_anyhow` reclaim +
  keyed ctors), `keys.rs` `is_io_kind(&anyhow::Error)`
  (chain-walker, not a ctor; transport read of the
  already-keyed write error), `use anyhow::Result` /
  `anyhow::Result` fn signatures (foreign-trait forced in
  handlers, func-macro owned in `#[oxdock_func]` fns).
  Gates: `cargo check -p oxdock-ssh-plugin --all-targets`
  clean, `cargo test -p oxdock-ssh-plugin` green
  (13 + 68), `cargo clippy -p oxdock-ssh-plugin
  --all-targets` zero warnings, `rustfmt --edition 2024
  --check` clean on both touched files.

- D CLI help/version verify-and-close (2026-11-30, closes
  the D CLI help/version item with zero code changes).
  Production was already keyed by the earlier CLI carrier
  bulks: `Options::parse` maps `--help`/`-h` to
  `Err(errors::help_requested())` (`lib.rs:555`) and
  `--version`/`-V`/`-v` to `Err(errors::version_requested())`
  (`lib.rs:558`); the ctors (`errors.rs:91,97`) build
  keyed `Diagnostic`s (`cli.help_requested` carrying the
  full usage text byte for byte, `cli.version_requested`
  carrying `super::version()` byte for byte); `run()`
  (`lib.rs:311,315`) matches on `err.key()`, prints the
  message, and returns `Ok(())` (exit 0), never string
  comparison and never exiting inside the parser (public
  library API contract). Fresh production scan finds zero
  `anyhow::anyhow!`/`bail!`/`Error::new`/`.context()` sites
  across all five CLI `src` files; the lone `Error::new`
  hit is `std::io::Error::new` inside `#[cfg(test)]`
  (`errors.rs:792`, sanctioned test-only typed-source
  fixture). Unit tests pin both keys (`lib.rs:1716,1734`).
  Gates: `cargo test -p oxdock-cli` green (50 + 12) and
  `--no-default-features` lean green (44 + 12);
  `cargo clippy -p oxdock-cli --all-targets` zero warnings
  default; lean reports one pre-existing
  `unused dependency muxio-sync-rpc-server` warning
  (unrelated to #350, no code touched this bulk, so no
  new warnings); no touched source files so rustfmt has
  nothing to check.

- D/B9 Windows-only code verify-and-close (2026-11-30,
  closes the B9 item with zero code changes; prior
  conversion bulks already satisfied every demand).
  `process/child.rs` is wholly `#[cfg(windows)]`;
  `assign_job` returns `DiagnosticResult<OwnedHandle>`
  with the keyed `job_assign_failed` owner at both
  failure sites (CreateJobObjectW/AssignProcessToJobObject).
  CLI re-exec: `maybe_reexec_shell_to_temp`
  (`lib.rs:1054`, `#[cfg(windows)]`, called under
  `#[cfg(windows)]` at `lib.rs:888`) returns
  `DiagnosticResult<()>`; its 6 failure sites use keyed
  ctors (`determine_current_exe` takes typed
  `&std::io::Error` and inlines `{reason:#}` without a
  source; `guard_system_temp_dir`,
  `construct_temp_shell_path`, `copy_shell_runner`,
  `spawn_shell_from` take `&Diagnostic` via
  `flatten_chain`; plus parameterless
  `shell_temp_missing_parent`), all `#[cfg(windows)]`
  in `errors.rs:406-471` matching their sole caller.
  `job_assign_failed` is used (not unused) and natively
  pinned (uniqueness-table key entry +
  `message() == "boom"` passthrough); the reexec keys
  ride `#[cfg(windows)]`-gated uniqueness-table entries
  (`errors.rs:921,1066-1076`). Remaining `anyhow` in B9
  scope is only the `from_anyhow(io_err.into())`
  round-trips in `assign_job` and the windows shell
  spawn: lossless lifts (fallback wraps the io text
  verbatim) with keyed owners on the output side, the
  sanctioned transport shape per B6/C4, so no
  byte-changing rewrite without Windows CI. The OS
  paths themselves verify on Windows CI (unstrippable
  here: the whole file drops out under macOS `cargo`).
  Gates: `cargo test -p oxdock-process` green (121),
  `cargo clippy -p oxdock-process --all-targets` zero
  warnings (CLI default/lean gates re-verified in the
  prior bulk); no touched source files so rustfmt has
  nothing to check.

- B9 review amendment (2026-11-30, AMEND verdict adopted).
  Code review correctly rejected two defects in the
  verify-and-close: (1) SEV-2, the `from_anyhow(io_err.into())`
  round-trips in `assign_job` and the Windows shell spawn were
  misclassified as "sanctioned transport, same basis as
  B6/C4". B6 (`oxdock-utils` `apply`) and `oxdock-pty`
  wrap genuine `anyhow::Result` boundaries; here a concrete
  `std::io::Error` was erased into `anyhow` with no
  `anyhow`-returning boundary behind it, the exact
  concrete-type erasure rejected in `oxdock-build`. A
  platform exemption would also have violated B9's
  no-exemption rule and blocked `oxdock-process` dep
  closure. (2) Minor, the reexec count: 6 keyed ctors,
  not 5 (both occurrences fixed). Fix, all verified this
  bulk: new typed `job_assign_io_failed(op: &str, err:
  &std::io::Error)` (`proc.run.job_assign_failed`)
  owns both `assign_job` sites, inlining `{op} failed:
  {io_text}` verbatim with the reason field, sourceless
  like the retired shape; the Windows shell spawn is now
  a direct keyed passthrough
  (`.map_err(|e| spawn_interactive_window_failed(&e))`),
  after the Windows-target check proved `CommandBuilder::spawn`
  already returns `DiagnosticResult` (the old code was a
  transport echo, so no new leaf was needed and the
  first-draft `spawn_interactive_window_io_failed` was
  removed). Byte-identity is pinned natively: new test
  `io_leaf_ctors_match_retired_anyhow_round_trip`
  rebuilds the retired chain (`from_anyhow` + `with_contexts`
  + flatten owner) for both op names and asserts full
  `PartialEq` plus `Display` equality, plus key/message
  pins. Gates: `cargo test -p oxdock-process` green
  (122), `cargo clippy -p oxdock-process --all-targets`
  zero warnings, `rustfmt --edition 2024 --check` clean
  on all 3 touched files, `cargo check -p oxdock-process
  --target x86_64-pc-windows-{msvc,gnu} --all-targets`
  clean (both Windows toolchains installed locally, so
  the `cfg(windows)` code type-checks here; runtime OS
  paths still verify on Windows CI). `job_assign_failed`
  and `spawn_interactive_window_failed` remain as the
  flattening/passthrough owners, natively pinned.

- C-process-Miri (2026-11-30, dedicated Miri bulk sequenced
  by the B9 close: "remaining miri anyhow::Result
  internals and their boundary lifts stay for a dedicated
  Miri bulk"). All 11 `synthetic.rs` (cfg(miri)) helpers
  off `anyhow::Result`: 5 fallible to `DiagnosticResult`
  (`execute_sync`, `plan_background`, `parse_command`,
  `apply_actions`, plus earlier `resolve_write`; `?` on
  the `oxdock-fs` `DiagnosticResult` callees rides native
  now) and 6 infallible to plain values
  (`execute_argv_sync` to `(Vec<u8>, ExitStatus)`,
  `plan_argv_background` to `SyntheticBgHandle`,
  `synthetic_status`/`synthetic_output`/`simulate_git`/
  `simulate_cargo` to `ExitStatus`/`CommandOutput`
  directly, `Ok` wrappers removed). 8 boundary lifts
  deleted with zero behavior change (no new ctors: the
  helpers never constructed errors, they only
  transported `oxdock-fs` diagnostics through a
  lossy-to-lossless round trip): 6 in `synthetic.rs`
  (`try_wait`/`wait`/`run_command`/`run_argv` x2) now
  native `?`/plain calls, 2 in `builder.rs` Miri arms
  (`status`/`output`) now `Ok(...)` of plain values.
  `use anyhow::Result` removed from `synthetic.rs`;
  remaining production `anyhow` in the crate is the
  sanctioned boundary only (`expand.rs`
  `PlaceholderCall` alias + its `from_anyhow` lift,
  entangled with the `PureFn`/func-macro D bullet;
  `diagnostics.rs` `from_anyhow` owner + fallback).
  Test module untouched (`.expect` rides both `Result`
  types). Gates: `cargo test -p oxdock-process` green
  (122), `cargo clippy -p oxdock-process --all-targets`
  zero warnings, `rustfmt --edition 2024 --check` clean
  on both touched files, `RUSTFLAGS="--cfg miri" cargo
  check -p oxdock-process --all-targets` clean (the
  established Miri-arm type-check; first pass caught 2
  leftover `Ok` wrappers in the infallible bodies).
  Native `cargo test` cannot execute the Miri backend
  (no Miri runner on this host); runtime Miri paths
  verify on Windows CI / the `miri-nightly` job.

- D-test-crates (2026-11-30, verify-and-close, zero code
  changes). Full inventory: `logic-tests` `lib.rs` 25
  `anyhow!`/`bail!` sites (harness `Result` flows: trial
  build, fixture setup, `assert_error_matches`/`Equals`
  mismatch reports), `ast_runner.rs` 50 sites (case-spec
  parsing, coverage-table validation, run/LS/CWD/hash
  expectation failures, bridge bind-retry), `mock_remote.rs`
  8 sites (sealed-guest IO helpers, converted at the
  single `RemoteRunner` trait boundary via `mock_failed`
  + `ExitRequest` source chaining per the B3b test-mock
  rule, whose doc comment already states the out-of-scope
  basis). `recording.rs` zero; `oxdock-fixture` zero
  construction sites (`use anyhow::{Context, Result,
  ensure}` for builder validation; remaining `anyhow`
  hits are version pins inside generated fixture
  `Cargo.toml` text plus a TOML key lookup, i.e. fixture
  data). `oxdock-doc-tests` is an 11-line rustdoc shim;
  `xtask/src/main.rs` (19 lines, docs build script) holds
  zero `anyhow`. No `anyhow::Error::new`/`::bail!` in any
  test crate. None of these errors reach DSL users: they
  surface as libtest-mimic trial failures to repo
  developers, and `assert_error_matches` compares on
  `&dyn Display` text so keyed pins are carrier-agnostic
  and byte-identical. Gates: `cargo test -p oxdock-fixture`
  green (7), `cargo test -p oxdock-logic-tests --lib`
  green (5), `cargo test -p oxdock-logic-tests --test
  smoke_script_conformance` green (3),
  `docs_conformance` green (8, real script runs incl.
  error fences), `cargo clippy -p oxdock-logic-tests -p
  oxdock-fixture -p oxdock-doc-tests --all-targets` zero
  warnings. No files touched except the plan.

- G-design (2026-11-30, design only, zero code changes).
  Added Section G after measuring the linchpin: 11 codegen
  `bail!` sites with a shared `{FUNC}()` prefix shape, 3
  generated closure signatures, `const_mutation_error`'s
  `anyhow::Error` return, ~120 decorated bodies, 2 `Fn`
  aliases. Retrospective recorded in E.5: the macro-first
  order would have avoided the interim bridges, but every
  completed leaf bulk stands as G-phase prerequisite, so
  the cost is bounded to G3 deletions, not rework.
  G0 is the next implementation bulk when approved.

- G-design review amendment (2026-11-30, AMEND verdict
  adopted). Code review correctly flagged two compile
  blockers in Section G, both verified against the code
  before amending: (1) `::oxdock_core::DiagnosticResult`
  resolves nowhere today (root `lib.rs` re-exports only
  `exec::*`, `oxdock_parser`, `ProcessManager`), so G2
  now names the prerequisite root `pub use` explicitly;
  (2) G0/G2 left the frozen-guard emission shape
  ambiguous, so G0 now pins it: `return Err(
  ::oxdock_core::const_mutation_error(...))` with no
  wrapper (the current `lib.rs:644` shape), compiling
  via `From` in G0-G1 and natively in G2 with no second
  touch. Zero code changes; plan only.

- PR-354 CI repair (2026-11-30, 5 jobs red ->
  green-path). `oxdock-cli` windows-only
  `command_path_strips_verbatim_prefix` test used bare
  `Result<()>` with only `use super::*` (sibling
  `tests` module's `use anyhow::Result` does not
  propagate), resolving to `std::result::Result` on
  Windows only; flipped to `DiagnosticResult<()>` which
  is in scope via the crate-root `pub use` and matches
  `GuardedPath::tempdir`. `oxdock-fs` Miri-gated
  `lift_io_err`/`lift_io_ctx` plus their `Diagnostic`
  imports (and `install.rs` `fs_diag` import) with
  `#[cfg(not(miri))]`; second pass split the
  `Diagnostic`/`DiagnosticResult` imports after the
  first gate exposed 4 unused-import errors under
  `RUSTFLAGS="--cfg miri"`. `Cargo.lock`
  `curve25519-dalek 5.0.0 -> 5.1.0` via
  `cargo update -p` (advisory RUSTSEC-2026-0620 fix
  version; manifest untouched, lock-only bump is the
  sanctioned remediation). Gates: stable
  `cargo clippy --workspace --all-targets --all-features`
  clean, `RUSTFLAGS="--cfg miri" cargo clippy`
  zero errors, `cargo test -p oxdock-fs` (72) and
  `-p oxdock-cli --lib` green, `cargo deny check`
  all-ok, `cargo fmt --check` clean. Windows link
  (`aws-lc-sys` msvc cc) cannot run on macOS host;
  proof defers to CI.

- PR-354 CI repair #2 (2026-11-30). Windows-only
  `exec::tests::mock_fs_rejects_absolute_windows_paths`
  failed: `format!("{err:#}")` no longer flattened the
  cause chain after the `Diagnostic` migration
  (`{:#}` == `{}` on `Diagnostic`, and `Display` omits
  the source without a snapshot), so the inner
  "escapes allowed root" text from
  `guard_access_escapes` was invisible. Switched the
  assertion to `oxdock_diagnostics::flatten_chain(&err)`,
  the sanctioned chain-flattening primitive, so the
  cause chain (outer `eval_workdir_failed` + inner
  guard reason) is rendered and the pin holds.
  Gates: `cargo test -p oxdock-core --lib` green (433),
  `cargo check --target x86_64-pc-windows-gnu -p
  oxdock-core --all-targets` clean (compiles the
  `#[cfg(windows)]` test body), `cargo fmt --check`
  clean.
