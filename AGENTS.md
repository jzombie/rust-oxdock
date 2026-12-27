# OxDock Workspace Guardrails

## Linting

Do not override linter rules in any crate. The only permitted narrow, crate-local `#[allow(...)]` exceptions are the system crates located under `crates/sys/*` (for example, `oxdock-fs`, `oxdock-process`, `oxdock-sys-test-utils`). Never add workspace-wide or blanket overrides.

- **Naming**: Do not prefix parameter names with `_` to silence unused warnings. Prefer using the value (e.g., `let _ = param;`) or a localized `#[allow(unused_variables)]` if absolutely necessary.

- **Strategy**: When addressing clippy warnings, prefer localized `#[allow(...)]` on specific items (functions/impls/structs) instead of crate-level `#![allow(...)]`.
    - Avoid blanket overrides on traits or impl blocks if the lint only applies to a subset of methods; apply the suppression to the individual methods instead.
    - For imports, split the `use` statement so that `#[allow(...)]` only applies to the specific disallowed item.
    - For enums/structs, apply `#[allow(...)]` to the specific variant or field that uses the disallowed type, not the whole type definition.
- **Scope**: Do not perform repository-wide or file-wide blanket changes to satisfy lints; limit edits to the minimal, justified scope.
- **Enforcement**:
    - `clippy.toml` is used to `deny` `disallowed_macros` (like `std::cfg`), `disallowed_methods`, and `disallowed_types`.
    - `[workspace.lints.clippy]` in `Cargo.toml` enforces these rules workspace-wide.
    - Crates should not override these defaults unless absolutely necessary (rare).

## Miri & Isolation

Prefer explicit, test-only skips over runtime detection.

- **Principle**: Avoid runtime Miri detection in implementation code. Tests *can* be skipped under Miri only when necessary, and they *MUST* include the reason.
- **Implementation**:
    - Do not use `cfg!(miri)` or `#[cfg(miri)]` outside of `crates/oxdock-fs` and `crates/oxdock-process`, except for test-only `#[cfg_attr(miri, ignore = "...")]` skips that include a reason.
- **Exceptions**:
    - Implementation crates (`oxdock-fs`, `oxdock-process`) may legitimately use `cfg!(...)` or `#[cfg(...)]` internally.
    - Use narrow, localized `#[allow(clippy::disallowed_macros)]` or `#[allow(clippy::disallowed_methods, clippy::disallowed_types)]` on specific functions/items to keep the rest of the crate provably conformant.

## Filesystem & Process

- **Filesystem**: Use the `oxdock-fs` abstractions (`GuardedPath`/`UnguardedPath`, `PathResolver`, `GuardedPath::tempdir`) instead of raw `std::fs` for guarded paths; keep paths under their guards.
    - Do not use `tempfile` directly in any crate other than `oxdock-fs`.
    - Normalize paths via the shared helpers (`to_forward_slashes`, `normalized_path`, `PathResolver::parse_env_path`) instead of ad-hoc `.replace` chains or string comparisons.
- **Process Execution**: Use `oxdock-process` abstractions instead of raw `std::process::Command`.
    - Logic handling process execution differences (e.g. Miri vs Native) belongs in `oxdock-process`.

## Network Isolation

Scripts declare logical topology, the runner owns physical infrastructure. This is absolute and load bearing for sandboxing, portability, and CI stability: a script that names a number must behave identically on every machine, so numbers in scripts are never ports.

- **Scripts name services**: every string passed to `NET_LISTEN`, `NET_CONNECT`, `SSH_SERVE`, `SSH_CONNECT`, `NET_PORT`, and `NET_ADDR` is a symbolic service name. Bare numbers stay parseable as port keys so CLI-mapped slots remain claimable, but an unmapped number never binds or dials from a script. `host:port` shapes are rejected in-script.
- **Only the runner binds**: physical ports come exclusively from CLI `--listen`/`-p` mappings (via `bind_all`), or from test harnesses via `EndpointRegistry::add_cli_mapping` plus `bind_all`. Memory rendezvous needs an explicit runner mapping too: an unmapped key is a hard error everywhere, never a silent fallback.
- **Bound before execution**: every service a script names must be fully bound (mapped socket or explicitly-mapped memory) before the first step runs. Modules stage a `PreRunCheck` in their states; the runner executes all staged checks against the parsed steps up front, so an unmapped key fails fast with zero side effects. Service names must be string literals so the check can see them.
- **One resolution path**: serve and dial resolution for both plugins flows through `acquire_listener` and `resolve_service_target` in `crates/plugins/oxdock-net-plugin/src/endpoints.rs`, parameterized by `SocketRequirement`. Do not fork per-plugin match arms or restate the bail texts anywhere else.
- **Tests**: socket tests pre-map services through the harness and assert on resolved addresses, never on fixed ports. Hardcoded port numbers appear only in anti-binding proofs that assert those numbers never touch the host network.

## Cross-Platform Compatibility

- **Consistency**: All features and DSL commands must behave identically across platforms (Linux, macOS, Windows) as much as possible.
- **Exceptions**: Only `RUN` and `ASYNC` commands are expected to differ, as they execute arbitrary shell commands specific to the host OS.
- **Testing**: Tests must ensure parity. If platform-specific setup is required (e.g. creating symlinks in test fixtures), ensure both Unix and Windows paths are covered.

## Testing & Layout

- **Testing**: Prefer `cargo test --workspace --tests` to cover all crates; fixtures for the macros live under `crates/oxdock-logic-tests/fixtures/integration/buildtime_macros`.
- **Workspace layout**: Internal crates live under `crates`; the CLI & build-time macros sit at the workspace root.

## Architectural Single-Ownership

This is mandatory, no exceptions. Every rule lives in exactly one function: grammar shapes, resolution logic, AST walkers, diagnostic constructors, path containment.

- **One owner per rule**: string literals, placeholder args, map and list literals, separators, delimiters, alias-target matching (singleton, empty, ambiguous, unknown), per-unit import walks, canonical key construction, miss wording, containment checks.
- **Reuse, never restate**: a new call site calls the owning function. It never restates the branches inline (`starts_with` quote checks, delimiter matching, split loops, `len() == 1` target checks, match arms on the same enum). A second copy of a rule branch is piecemealing, whether the copy parses text or matches state.
- **Extend the owner**: a new spelling or a new case (another quote style, another delimiter, another target shape) lands inside the owning function so all spellings stay one implementation. Callers gain it without changing.
- **Helpers replace siblings**: introducing a helper (such as a resolver or classifier) must replace all sibling lookups in the same commit. A helper alongside surviving duplicates is drift, not ownership.
- **Enforcement**: duplicated logic is duplicate work. Review rejects it, and it is not accepted as delivered work: it is removed or consolidated before the change lands.

## No Hidden Rules (Escape Hatches)

This is mandatory, no exceptions. A program that is broken is broken on every path: static validation, dry-run, execution, and probes agree, loudly.

- **Fail closed, never degrade**: unknown names, ambiguous names, mismatched shapes, and broken exports fail with keyed diagnostics. Never fall back to `Any`, never skip-and-continue, never rebuild-and-retry to mask a first failure, never leave a broken entry absent so use sites guess. `Any` is an explicit dynamic type the script wrote, never a silent default the engine chose.
- **One owner for static and runtime**: static analysis and execution share every rule through one function (holder classification and forward chasing, candidate order, tag and const unification, coercion admission). A static twin and a runtime twin that "agree today" is drift tomorrow: the second copy is removed and both call sites run the shared walk.
- **Regression tests prove strictness**: every fix lands with tests that fail without it. Each test states the rule, asserts the keyed diagnostic (never a bare pass), and covers the boundary both ways: the rejected shape fails loudly and the adjacent legal shape still passes (same-shape collapse, member-into-union join, same-tag consts).
- **No lenient modes**: single-file probes and direct-API paths fail exactly like the closure build. A context that "cannot know" must say unknown, never `Any`. Platform-conditional branches must agree on shape; guards decide which branch runs, never what a name means.

## Code Style

- **Punctuation**: do not use em dashes or en dashes as punctuation in code comments, doc comments, or any other prose. Use periods or colons instead. Hyphens inside code, identifiers, crate names, CLI flags, and versions remain allowed. This extends the README prose-style rule below to all written text in the repo.
- **Proper nouns**: platform and product names stay capitalized in prose (Unix, Windows, macOS, Linux, PowerShell, GitHub, Miri). Lowercase spellings remain correct only where code demands them: `cfg` flags, guard values (`family:unix`, `os:macos`), target triples, command invocations (`cargo miri`), filenames, and identifiers. DSL keywords referenced in prose take backticks instead of capitals.
- **Brevity**: inline comments state the one non-obvious fact and stop. No rationale essays, no design narratives, no restating what the code says. A comment that takes a paragraph belongs in a doc fragment or a decision record, not inline. Doc-fence narration below is user-facing prose with an execution guarantee and keeps its own rules.
- **Comment structure**: comments are scannable lists, never prose paragraphs.
    - Doc comments on multi-fact items use headed sections (`## Path layout`, `## Rules`, `## Arguments`): each fact sits under its heading as one short bullet.
    - Inline comments needing more than one fact take one short lead line, then one fact per `-` bullet.
    - One fact per line. Venue, ordering, and failure behavior each get their own bullet.
    - Structure replaces rambling, it does not license length: Brevity above still caps total size, and a comment needing more than about eight bullets belongs in a decision record instead.

## Host Signatures

- **Signatures promise only what the boundary enforces**: a host function parameter the body narrows further than its extractor is a contract violation, not a documentation issue. `Value` parameters render `ANY` and must be genuinely unconstrained. Resource handles declare their handle type (`PipeHandle` renders `PIPE`, `OxDockType` payloads render their registered name); option maps declare `BTreeMap<String, Value>` and string vectors `Vec<String>`, so the macro metadata, the extractor, and the static pass reject mismatches before execution.

## Documentation (generated READMEs)

- **Crate docs are the README, imported. Never hand-write `//!` crate prose.** Every crate's `src/lib.rs` starts with `#![doc = include_str!("../README.md")]` (binary-only crates that ship a README do the same in `src/main.rs`). Hand-written `//!` blocks duplicate the rendered README and diverge from it, so they are prohibited: crate-specific design and architecture content lives in the README templates, where rustdoc and GitHub render one text. Generated-reference crates import their generated doc file the same way (`oxdock-parser` command reference, `oxdock` crate docs). The doctest-collection crate (`oxdock-doc-tests`) keeps its `cfg_attr(doctest, doc = include_str!(...))` form, which exists to collect README fences under unified features. Review rejects a crate whose lib.rs restates its README in `//!` comments.
- **Do not edit `README.md` files by hand.** All READMEs are rendered by the native OxDock pipeline in `oxdock-render/src/main.rs` (`cargo run -p oxdock-render` uses the workspace version; `CRATE_VERSION=<version>` overrides it); any manual additions will be overwritten on the next run. Each `target.json` declares its `out` path, `values` file, master `template`, and grouped `fragments` discovery patterns (discovered via the `scopes` in `.oxdock-render.json`); order lives in the master template as `{{ $files.group.stem }}` placeholders. See `oxdock-render/README.md` for the pipeline.
- **Edit the templates instead**: per-crate sources live under `<crate>/.oxdock/template/` (a master `<out-basename>.md.tmpl` plus `header.md.tmpl`, `fragments/`, `footer.md.tmpl`); the workspace and `oxdock` READMEs combine shared and generated sections through the same placeholders. Placeholder keys are file stems (the name up to the first dot). This repo standardizes on `*.md.tmpl` for markdown so the output type is visible. Shared strings stay single-sourced in `.oxdock/template/_global/values.json` and are referenced as `{{ $global.* }}`. Per-target `values.json` files are auto-synced from member manifests on every run: `description` always flows from the manifest, while a committed `name` wins as a display override. Shared lead copy lives once in `.oxdock/template/shared/intro.md.tmpl` and is staged by both README targets. Re-run `oxdock-render` after changing templates and commit the regenerated outputs.
- **Prose style**: do not use em dashes, en dashes, or hyphens as punctuation in README prose and templates. Use periods or colons instead. Hyphens inside code, crate names, CLI flags, and versions remain allowed. Fragments documenting DSL `{{ ... }}` examples escape them natively (`\{{ ... }}`) so they pass through strict expansion byte-identical.
- **Doc examples narrate**: every multi-stanza `oxdock` fence in templates and READMEs carries `#` comment lines stating what each stanza demonstrates. Whole-line hash comments read cleaner than `//` in DSL scripts. Comment lines are sentences: capital first word, terminal period, no em dashes (comments starting with a code token keep the token verbatim). Prefer one continuous fence per narrative over many small fragments: fragments hide the cross-stanza context (setup, scope entry and exit) that makes the behavior legible. A bare run of repeated WRITE/READ/ASSERT lines with no explanation is an unscannable blob: one comment line per stanza, naming the behavior shown. Separate the stanzas with blank lines so each comment, action, and assertion reads as one visual unit. `IMPORT` lines go at the top of the fence or scope, never mid-script. Every assertion must prove its adjacent claim: an assert that passes with the featured behavior deleted is a lie, not a test. Comments are ordinary DSL comments, so annotated fences keep executing unchanged under `docs_conformance`.
- **No manual inventories**: README fragments must not manually list every function, method, or dependency, especially for supportive libraries not intended for direct use. Such lists go out of date fast. Describe modules and responsibilities at a high level and point to rustdoc or source for the details.
- **Shared crate header**: all per-crate READMEs use `.oxdock/template/shared/header.md.tmpl` through the `shared` fragment group (`{{ $files.shared.header }}`). Do not add per-crate `header.md.tmpl` files. The workspace root README keeps its own badges header under `.oxdock/template/readme/fragments/`. Every file under `.oxdock/template/shared/` expands under every target context, so shared fragments may only use `$ctx` keys present in all values files (the workspace values carry `name` and `description` for this reason).
- **Every crate ships a pipeline README, no exceptions.** A new crate is not done until `cargo run -p oxdock-render` renders its `README.md` from a `<crate>/.oxdock/template/` tree (`target.json`, `values.json`, master template, `fragments/overview.md.tmpl`) and the output is committed. The overview carries at least one runnable `oxdock` fence proving the crate's primary use; fences execute under `docs_conformance`, so wire the README and its modules into the plugin fence list and module table there. The one exception is `xtask`: its chore rewrites READMEs in place, so an executed fence would mutate the tree conformance reads in parallel; its overview carries the shell form instead. Host modules additionally register for introspection in `plugin_docs()` with a `*_function_reference` generated key (plus `*_type_reference` when the module mints handle types) wired through `.oxdock-render.json`, so their entries render from live metadata instead of prose. Review rejects docs-less crates and hand-written function lists with equal force: a crate without a rendered README is unfinished work, not a smaller diff.

## Process-Manager Boundary (decision record)

`oxdock-process` and term-wm's PTY stack stay **independent**: batch script-to-completion orchestration vs. interactive PTY/vt100 streaming are disjoint mechanics with conflicting constraints (sync/std/Miri-clean vs. thread+channel event loops). The only genuine overlap — `shell_program()` shell resolution and `is_pid_alive()` liveness probing in `oxdock-fs` (backing the tempdir PID-lock GC) — is behavior-pinned by tests, so if duplication ever hurts, extraction into a small shared micro-crate is a mechanical follow-up. Do not introduce cross-dependencies between these projects without revisiting that assessment.

## Workflow

- **Autonomy**: When test failures are reported or observed, proceed to investigate and fix them without asking for confirmation unless there are multiple viable options or the change is risky/behavior-altering.
- **Probe, don't assert inability**: when asked to try something believed impossible, try it first and argue after. One failed call ends the debate faster than argument; one successful call ends it best.
- **Re-list after resync**: after any MCP server restart or resync, re-list tools before claiming a tool is unavailable. Bindings update under the session; memory of the old list does not.
- **Formatting**: Test and fixture scripts are always `indoc` raw blocks (`indoc::indoc! {r#"..."#}`), never `\n`-joined string continuations. Single-line scripts stay plain string literals. `\n` joins are unreadable in review and hide the script's shape; there is no exception for tests.
- **Doc examples execute**: every Rust fence anywhere in the repo (doc templates, rustdoc comments, READMEs) must compile and run as a doctest. Never mark a fence `ignore`/`text` to dodge a non-compiling sketch. Illustrative output fences (a `text` fence showing rendered output) prove their bytes the same way: a doctest or unit test must assert the exact shown content, so hand-written output can never drift from what the code emits. Multi-line expected output in examples uses `indoc` raw blocks, never `\n`-joined continuations: escaped newlines are hard to parse visually and hide the output's shape. If an example cannot stand alone, inline what it needs or delete it. If an example cannot compile in its own crate (e.g. a proc-macro crate demonstrating downstream types), relocate it to a crate where it compiles and reference it; never keep an uncompiled duplicate alongside the runnable original. Duplicated examples diverge; there is exactly one runnable copy.
- **DSL scripts read as DSL**: runnable doc examples build scripts with the `oxdock!` macro (compile-time DSL tokens), never `\n`-joined string continuations. Exceptions, each with a reason: `oxdock-core`'s own doctests cannot use `oxdock!` (dependency cycle: the macro crate depends on core), and parse-error demos must feed strings to the parser (a compile-time macro cannot produce a runtime parse failure). Everywhere else, multi-line strings go in `indoc` raw blocks (`indoc::indoc! {r#"..."#}`).
