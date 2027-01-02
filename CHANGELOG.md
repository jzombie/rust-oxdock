# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/) and this project adheres to
 (or is loosely based on) Semantic Versioning.

## [Unreleased]

### Added

- Trailing commas in comma-separated bracket and parenthesized lists (#461): `INHERIT_ENV`, `IMPORT`, `EXPORT`, `WITH_IO`, `REMOTE` bindings, `RUN [...]` exec form, list and map literals, and call arguments now accept a trailing comma, same-line or multi-line, and parse exactly like the comma-free spelling. Leading, doubled, and comma-only lists (`[,]`, `(,)`) still fail instead of swallowing an empty item, and each position keeps its existing comment policy. `FUNC` parameter lists keep their existing explicit trailing-comma rejection.

### Changed

- CI and release pipeline scripts build filesystem paths with `STD::PATH_JOIN` and `STD::PATH_DIR` (#436) instead of manual string interpolation and regex parent stripping, binding results as `PATH` and demoting to `STRING` only at string boundaries such as argv elements, shell strings, and `ENV` values. URL joins, glob patterns, and shell-pattern strings stay string-built. Behavior is unchanged: credit text reading, composed release notes, and the pinned `release-notes.sha256` digest are byte-identical.

## [0.63.0-alpha] - 2027-01-01

### Added

- `STD::MAP_GET($map, $key, $default)` accepts a `LIST<STRING>` key (#480): a `STRING` key reads one level (a dot inside it stays one key), while a `LIST<STRING>` key walks one `MAP` level per segment, returning `$default` when a segment is absent at any depth, so a deeply nested optional read costs one line instead of a `HAS_KEY` cascade per level. A present-but-non-`MAP` intermediate fails naming the consumed path prefix instead of silently returning the default, and an empty list returns the input map itself. The found value returns verbatim, so typed bindings still runtime-check it. Maps only: a found list binds first, then ordinary index syntax does the indexing.
- `STD::TO_JSON($value, {pretty: true})` (#339): the trailing options MAP opts into two-space indented JSON with sorted keys, so DSL pipelines write canonical human-readable artifacts directly. Omitted options and `pretty: false` keep the compact one-line form, and unknown options plus non-BOOL `pretty` values fail closed naming the option.
- Record field spellings in type position accept mixed-case names: `MAP<schemaVersion: INT>` now parses (the field prefix still starts lowercase and still requires `:` or `?:`), so externally camelCase JSON keys such as the shields badge `schemaVersion` keep precise record types instead of forcing `MAP<ANY>`. Previously such a spelling failed to parse naming the lowercase start.
- `oxdock_core::value_to_json_string(&Value, pretty)`: Rust-facing JSON text encoder shared with `STD::TO_JSON`. It borrows the value, returns `DiagnosticResult<String>` with no trailing newline, and selects the compact or two-space indented sorted-key form via `pretty`.
- `FUNC_DESCRIBE_INFO`: seeded `STD` record schema for `STD::FUNC_DESCRIBE` results, so scripts bind the bundle by name (`LET $info: FUNC_DESCRIBE_INFO = FUNC_DESCRIBE("STD::INT")`) instead of restating its closed shape inline. The schema shares its field table with the declared return tag and resolves through `TYPE_DESCRIBE("FUNC_DESCRIBE_INFO")`.
- `TYPE_DESCRIBE_INFO`: seeded `STD` record schema for `STD::TYPE_DESCRIBE` results, so scripts bind the result by name (`LET $info: TYPE_DESCRIBE_INFO = TYPE_DESCRIBE("STRING")`) instead of restating its shape inline. The schema shares its field table with the declared return tag.
- `SSH_EXEC_INFO`: `SSH` record schema for `SSH::SSH_EXEC` results, so scripts bind the exec result by name (`LET $res: SSH_EXEC_INFO = SSH_EXEC(...)`) instead of restating its closed shape inline. The schema shares its field table with the declared return tag.

### Changed

- [breaking] `STD::GET` is renamed to `STD::MAP_GET` (#480), so the map accessor family reads `HAS_KEY`, `MAP_GET`, `MAP_SET` with no short-name outlier, and one name covers every lookup depth. There is no alias: `GET(...)` now fails closed as an unknown function. Migrate call sites to `MAP_GET` (a `STRING` key for one level, a `LIST<STRING>` key for a nested path).
- [breaking] `STD::DESCRIBE` is renamed to `STD::FUNC_DESCRIBE`, mirroring `STD::TYPE_DESCRIBE`: the pair now reads describe-function vs describe-type instead of one name for two registries (the same string, such as `STD::INT`, names both a function and a type). There is no alias: `DESCRIBE(...)` now fails closed as an unknown function. Migrate call sites to `FUNC_DESCRIBE(...)`.
- [breaking] `STD::TO_JSON` no longer appends a trailing newline: the output is exactly the compact or pretty JSON text. Scripts that wrote `TO_JSON` output to files and relied on the final newline must append `\n` at the write site, for example `WRITE "file.json" "{{ STD::TO_JSON($v, {pretty: true}) }}\n"`. The `oxdock-render` staging files and per-member values files keep their trailing newline at their write boundaries.
- `oxdock-render` output is now pretty-printed JSON: `RUST::PACKAGE_VALUES_JSON` writes two-space indented, sorted-key (`description` before `name`) values files instead of the previous single-line form, and the staging files `_globals.json`, `_workspace.json`, and `<target>.source.json` switch to `TO_JSON(..., {pretty: true})`. The next render rewrites committed `.oxdock/template/values.json` files in downstream repositories to the new layout; field values are unchanged.
- [breaking] `RUN $list` now runs the program directly, with no shell in between (#481). Each list element is passed as exactly one argument. If your script relied on shell features inside a list (pipes, redirects), it will break: keep that text in a `STRING` variable instead, which still runs through the shell. A list inside a larger command, such as `RUN echo $list`, now fails with an error instead of joining elements with spaces. Use `LIST_APPEND` to grow the list, pass it in an exec-form list, or join it into shell text with `STD::SHELL_JOIN_ARGS($list)`. Empty lists and non-text elements also fail before anything runs. `CARGO_BUILD` and the `PUBLISH_WORKSPACE` dry-run probe now use direct argv too.
- `MAP<ANY>` narrows into declared records at `LET`/`CONST` bindings and call arguments: `LET $m: MAP<version: STRING, ...> = LOAD_TOML("Cargo.toml")` binds directly, the runtime shape check decides field by field, and a mistyped pinned field fails naming its path (for example `$.version: expected STRING, got INT`). Only the explicit unknown element defers to the runtime walk: a homogeneous map such as `MAP<STRING>` into a record, a `LIST<MAP<STRING>>` into `LIST<MAP<version: INT>>`, or either shape inside an untaken branch fails statically naming both shapes. `LIST<MAP<ANY>>` and `MAP<MAP<ANY>>` narrow into list and map elements the same way, while `RETURN` keeps its zero-conversion rejection of unproven shapes.
- `STD::FUNC_DESCRIBE` and `SSH::SSH_EXEC` declare precise record return shapes. `FUNC_DESCRIBE` parameter entries are now records (`name`, `param_type`, `allowed`, `docs`, `optional`, `options`, with each option an entry record) and `SSH_EXEC` returns its closed result record (`exit`, `stdout`, `stderr`, `truncated`, `timed_out`). Runtime values are unchanged; scripts that bound these results through loose map shapes now bind against the declared records and get static field checking.

## [0.62.0-alpha] - 2026-12-29

### Added

- `CARGO_WORKSPACE_MEMBERS()`, `CARGO_WORKSPACE_EXCLUDED()`, and `CARGO_PACKAGE_DIR($name)` STD builtins (#477): resolve Cargo workspace membership from the root manifest. Root-anchored, glob-expanded, excludes applied, implicit root package included. Malformed manifests fail closed.
- `oxdock_fs::GlobPattern`: syntactic glob matching sharing one configuration with `GuardedPath::glob_paths` (`GLOB` enumeration).
- `STD::PATH_ABS($path)`: absolute host path for a workspace path: relative inputs resolve against the working directory, already-absolute workspace paths pass through unchanged.

### Changed

- [ci-installer] Generated install instructions (#486): the heading names the main product and notes other binaries as also available instead of listing every name, and secondary product blocks sit in an "Also available" dropdown when a release ships 3 or more binaries. Product names in the heading carry backticks, including single-binary headings.

### Removed

- [breaking] `RUST::WORKSPACE_MEMBERS` (oxdock-render): use `STD::CARGO_WORKSPACE_MEMBERS()` instead.

## [0.61.0-alpha] - 2026-12-28

### Added

- Optional caller pre-build hook in the generic release pipeline: a leg shipping `.oxdock/hooks/pre-build.oxfile` runs it after engine bootstrap and before the build script. The new `pre_build_artifact` input (on `generic-release.yml` and `generic-prepare-release.yml`) names a caller-produced artifact staged for the hook as `OXDOCK_PRE_BUILD_ARTIFACT_DIR` (workspace-relative, removed after the hook, unset when the input is empty). Setting the input without shipping the hook, a malformed artifact name, a symlinked hook path, a non-regular hook entry, or a git-tracked `.oxdock-pre-build-artifact` path under any casing fails the leg closed.
- Cargo publish verify skip (#467): `[workspace.metadata.release.cargo] skip_verify = true` appends `--no-verify` to the `cargo publish` dry-run probe and to every live publish convergence round, so a pipeline dry run proves the same packaging the live publish will run. Unset or false preserves the verify-by-default behavior exactly. Custom release scripts calling `RUST::PUBLISH_WORKSPACE` pass the resolved boolean as its new second argument.
- `VALIDATE_OXDOCK_ENGINE_SCHEMA` STD builtin: `VALIDATE_OXDOCK_ENGINE_SCHEMA($schema_id, $value, $prefix)` validates a script value closed-world against an OxDock engine schema from the registry shipped with the engine, for tools and CI pipelines built on engine componentry rather than caller-supplied schemas (a `schema-seal` spec in Rust code plus a committed rolling lock) and returns every problem found, rooted at `$prefix`, as a `LIST<STRING>` (empty when the value conforms), so callers render one diagnostic naming them all, multiple problems inside one subtable or list element included. Every call re-verifies the embedded lock fingerprint before validating, so a spec edit that skips lock regeneration fails closed. Unknown schema ids, lock drift, and values with no JSON form (non-finite floats, handles) are hard diagnostic errors, never problem-list entries. The first shipped schema is `oxdock.release`, which `ASSERT_RELEASE_SCHEMA` delegates to (see Changed). Locks regenerate with `cargo run -p oxdock-core --example dump_sealed_schemas`.
- `NORMALIZE_DIR` STD builtin: `NORMALIZE_DIR($path)` normalizes a directory spelling for comparison as pure lexical string surgery with no filesystem access. Backslashes become slashes first, then empty and `.` segments drop, so Windows spellings compare like POSIX ones and trailing or repeated slashes, a leading `./`, and interior `a/./b` collapse. Empty, all-slash, and all-dot spellings bind `""`, and `..` segments stay verbatim. Leading roots drop with the empty segments (`/a/b` binds `a/b`, `//server/share/a` binds `server/share/a`), while a drive segment stays ordinary text (`C:/foo` binds `C:/foo`, bare `C:/` binds `C:`). The segment rule is shared with `oxdock_fs::normalized_path` through one core in `oxdock-fs`.

### Changed

- [breaking] Release manifest config grouped by concern (#467): `[workspace.metadata.release]` keys moved under `cargo` (`build_args`, `publish_crates_io`, `skip_verify`: the keys passed to the cargo CLI) and `github` (`release`, `bins`, `targets`, `artifacts`, `first_leg_assets`, `installer_variant`, `installer_latest_base`, `installer_tag_base`, `installer_product`: the build matrix and assets the GitHub release ships) subtables, with `release_branch`, `release_notes_addendum`, and `release_usage_commands` staying flat. The schema is closed: unknown keys (outdated flat keys included, simply as unknowns) fail at resolve with one diagnostic listing every unknown key, before any staging or build work. There is no alias path; migrate manifests to the grouped keys. Custom release scripts importing `rust-helpers.oxfile` must call `RUST::ASSERT_RELEASE_SCHEMA($manifest)` in their resolve, build, and publish entrypoints so unmigrated manifests fail closed instead of defaulting to empty notes-only behavior. Enforcement is owned by the OxDock engine `oxdock.release` schema (rolling lock in `crates/oxdock-core/schemas/oxdock.release.schema.json`) that `ASSERT_RELEASE_SCHEMA` delegates to, so wrong-typed values (for example string spellings of the boolean toggles, or a bare string where `github.bins` expects a list) now fail at the same resolve gate naming the offending path.

## [0.60.0-alpha] - 2026-12-27

### Added

- `oxdock_exec!` and `oxdock_spawn!` (#465): run OxDock DSL steps from Rust without runner boilerplate. Both take a guarded workspace root and optional explicit script `args:` (host argv is never staged implicitly) before the DSL block, and return `DiagnosticResult<ExecOutput>` / `DiagnosticResult<SpawnedExec>`. `ExecOutput` (in `oxdock-core`, re-exported as `oxdock::ExecOutput`) carries temp-file backed `stdout`/`stderr` handles, `exit_code`, and `stdout_string`/`stderr_string`/`stdout_bytes`/`stderr_bytes` accessors; nonzero exits return `Ok` with the diagnostic appended to stderr. `SpawnedExec` handles long-lived scripts with `try_wait`, `wait`, and `kill`, joining its worker thread on completion, kill, and drop. Expansions are self-contained: they need the `oxdock` facade crate in the caller's extern prelude (for `::oxdock::` paths) but no `oxdock_parser`/`oxdock_core` imports.
- Embed `root:` field (#465): `oxdock_embed!` accepts `root: "<path>"`, `root: env!("CARGO_MANIFEST_DIR")`, or `root: guarded_root_from_cargo!()` (new in `oxdock-fs`, alongside `guarded_root_from_path`). Fingerprints resolve inputs through the execution root, so the same inputs hash identically regardless of where the workspace root sits relative to the manifest.
- `oxdock_fs::lock_user_temp_key(prefix, key)` returns a per-user temp lock file path (`<temp>/<prefix>-<euid>/<key>.lock` on Unix), creating and hardening the lock directory owner-only inside `oxdock-fs`.
- Supervised spawned process trees die with their owner (#472): background `RUN` and `CommandBuilder` spawns arm parent-death enforcement (Unix pipe supervisor, Windows kill-on-close job), so owner death without unwinding kills the tree instead of orphaning it. Foreground spawns are unchanged; enforcement stands down at reap/kill/drop, and a failed arm fails the spawn with the child reaped.

### Changed

- Materialize locks (#465) live in host temp storage under a per-user directory instead of inside `<out_dir>`: cache hits create nothing in the target tree (packaged/read-only trees stay byte-for-byte untouched), lock acquisition is strictly ordered before preflight, and on Unix the lock directory must be a real, euid-owned directory with no group/other bits (symlink or other-owned directories fail loudly) and lock files open with `O_NOFOLLOW`. Staging happens in a managed temp child directory outside the source tree. The legacy in-tree `.oxdock-staging.lock` name is still excluded from gathering and sync.
- Build-script prepare alignment (#465): `try_prepare_assets` is a pure delegation to `run_spec` and no longer writes a `.oxdock_hash` into `$OUT_DIR/<subdir>`; tracked-input `cargo:rerun-if-changed=` directives now resolve against the execution workspace root (normalized), matching fingerprinting.
- Parser: guarded generic `LET`/`CONST` declarations (`LIST<STRING>`, stacked guards, quoted brackets inside guard strings) split `> =` correctly instead of fusing into `>=`, while a written `>=` in values and maps stays intact.

### Fixed

- Captured runs (#465): capture tempdirs are deleted with the last owner in any drop order; worker panics surface as a stderr message plus reserved exit code 101; `active_process` registrations are cleared on every exit path from `RUN`/`RUN_ARGV` (including panics), so finished handles never linger into later steps.
- `UNARCHIVE` materializes in-tree symlink and hardlink members instead of refusing all links (#468): relative symlink targets that resolve inside the destination are created verbatim (extracted trees stay relocatable), hardlink members link to the already-extracted target file, and `ARCHIVE` packs symlink members as links so round-trips preserve them. Absolute or escaping symlink targets, hardlinks to missing or non-file targets, and writes through extracted symlink ancestors still fail closed naming the member. Rust note: `StreamedEntry` gains a `Hardlink` variant distinct from `Symlink`; exhaustive matches must add an arm. The `WorkspaceFs` trait gains `symlink_with_target`, `hard_link`, `read_link`, and `file_link_id` (with the `FileLinkId` and `SymlinkTargetKind` types).

## [0.59.0-alpha] - 2026-12-25

### Added

- Closed string-set types (#342): `TYPE ROLE = "full" | "prose"` declares a literal union that `LET` bindings, `FUNC` parameters, record fields, and returns enforce by membership, live and under `--dry-run` alike, and MCP tool schemas render the set as a string enum. Rust enums export the same set as a host-module type with `#[oxdock_enum]` and type host parameters with `#[literal_enum]` (`STD::MERGE_POLICY` and `STD::STREAM_NAME` ship as the first exported sets). Rust note: `TypeTag` gains a `LiteralUnion` variant; exhaustive matches on `TypeTag` must add an arm.

### Changed

- [breaking] `HostModule` gains a public `literal_types` field for exported closed sets: downstream struct literals that omit the field fail to compile. Build modules with the new `HostModule::new(name)` constructor (empty collections, then assign fields or chain `with_state` / `with_literal_type`), or add `literal_types: vec![]` to existing literals.

## [0.58.0-alpha] - 2026-12-25

### Added

- Automatically generated `## Usage` section in release notes (#453): during resolve, the pipeline executes each `release_usage_commands` entry (`{title, command}` in `[workspace.metadata.release]`) and embeds its output in the notes (`### <title>` per entry, below the install section). No key means no section; invalid entries or failed captures fail resolve.
- Preview-only release dispatch (#453): `preview_release_notes` generates the exact release notes in a resolve-only run and shows them in the run summary, publishing nothing regardless of `dry_run`.
- Record shapes can end with `...` to allow extra fields (#254). Example: `MAP<name: STRING, ...>`. The listed fields still must be present and correctly typed, and `?` fields stay optional. Extra fields are accepted but cannot be read through the shape. Without `...`, extra fields are rejected, as before. MCP schemas report the open form as `additionalProperties: true`. Rust note: `TypeTag::Record` now takes a second `bool` for this rule. Use `false` for a closed record.

### Changed

- [breaking] Downstream release scripts: `REL::PREPEND_RELEASE_NOTES_ADDENDUM($addendum, $body)` is removed and `REL::CREATE_RELEASE_NOTES($notes_body, $install_section)` now takes `REL::CREATE_RELEASE_NOTES($sections: LIST<STRING>)`: build the section list in final top-to-bottom order (install, usage, addendum, changelog last), appending blanks freely (they are skipped), and let the one composition owner join, credit, write, and digest. The last section is the changelog body and must be non-blank. `REL::CAPTURE_RELEASE_USAGE_SECTION` takes a second `$path_override` argument (blank inherits the module `PATH`; Rust scripts should call `RUST::CAPTURE_RELEASE_USAGE_SECTION($entries)`, which bootstraps the toolchain and passes the cargo-augmented `PATH`), and pipeline directory parameters (`DO_BUILD` `$out_dir`, `DO_PUBLISH` `$artifact_dir`, and the `RUST::*` staging helpers) are typed `PATH` instead of `STRING`: workflow callers pass the same strings and the engine binds them, but custom scripts must declare the `PATH` types. Update custom release scripts when updating the pinned pipeline.
- [breaking] The `oxdock-render` pipeline config default is renamed from `render.json` to `.oxdock-render.json` (#391): rename the file at the workspace root (and in copied examples), or pass the old path explicitly with `--config render.json` or `RENDER_CONFIG=render.json`. `oxdock-render --init` now scaffolds `.oxdock-render.json`, and a tree carrying only the old name fails closed naming the new default.

### Fixed

- Recursive script `FUNC` calls take the callee's declared return type in every position instead of widening to `ANY` (#440): direct, mutual, longer-cycle, and imported recursion in `RETURN` position need no `LET` bridge, concrete-to-union arguments pass directly for all callee origins, and `STD::PATH_JOIN` typing is position-independent. Mismatched returns that `ANY` used to mask now fail with `dsl.check.func_return_mismatch`.

## [0.57.0-alpha] - 2026-12-23

### Added

- Releases shipping installer scripts now emit `INSTALL.md` (also prepended to release notes and shown in the workflow summary) and `installers.json` (versioned index of absolute pinned/latest URLs and per-product install commands) beside `install.sh` and `install.ps1` (#433). Instructions are scoped to built targets, fail before building on unsupported targets, label commands per product, and include exact-version `cargo install --locked` commands for publishable crates.
- `[workspace.metadata.release].release_notes_addendum` composes optional project Markdown between the install section and changelog body; a present-but-blank value fails at resolve.
- `STD::PATH_DIR(...) -> PATH` returns a path's parent directory as a typed `PATH` (#406).

### Changed

- Documented Windows install commands now use a wrapped `powershell -c "..."` form that runs unchanged in Command Prompt, Bash, and PowerShell (#432).
- [breaking] Downstream release scripts: `REL::WRITE_RELEASE_NOTES($notes)` is replaced by `REL::CREATE_RELEASE_NOTES($notes_body, $install_section)` (pass `""` when no install section is generated). The helper now writes `release-notes.sha256` beside the notes (remove separate digest steps) and appends the OxDock credit footer from the pinned pipeline checkout (`release-notes-credit.txt`), failing closed if the checkout or snippet is missing or empty.
- [breaking] `STD::PATH_JOIN`, `STD::PATH_REL`, and `STD::CWD` now return `PATH` instead of `STRING`, and `TO_JSON` encodes `PATH` values as text including inside maps and lists (#406). Bind results as `PATH` or demote to `STRING` where scripts compare against strings or return `STRING`.
- [breaking] Generated `install.sh` and `install.ps1` scripts bake their release base (tag directory when pinned, latest directory otherwise) and never read `VERSION` from the environment, preventing ambient exports from skewing or breaking installs. Pin a release by downloading its tag's script (pinned commands drop the `VERSION` assignment); a script saved from `latest` stays pinned to the release it was fetched with. The setup action still passes `VERSION` for `inputs.version` so pre-0.56 stubs keep pinning while newer baked stubs ignore it.

## [0.56.0-alpha] - 2026-12-22

### Added

- Modulo operator `%` for INT arithmetic (#381): same precedence and left associativity as `*` and `/`, INT only (a `FLOAT` operand fails statically with `dsl.check.mod_type`, an `ANY` holding a `FLOAT` fails at the runtime guard with `dsl.eval.mod_operand_needs_int`), remainder keeps the dividend sign, and remainder by zero fails closed with `dsl.eval.arith_overflow_div_zero`. The release-notes leap-year helper now uses `% 4`, `% 100`, and `% 400` directly.
- Leading-dot float literals (#351): `.5` parses as `FLOAT` `0.5` in expression positions including `LET`, assignment, math, `RETURN`, and call arguments, and `-.5` negates through the unary minus prefix. Grouped fraction separators ride along (`.5_0` is `0.5`), and type-spelled defaults accept the spelling and canonicalize it (`MAP<ratio: FLOAT = .5>` renders `MAP<ratio: FLOAT = 0.5>`). Gapless followers that cannot be part of a number (`.5s`, `.5.5`) fail with `invalid float literal` naming the attempted spelling instead of the generic missing-operand error. Bare words that merely start with digits (`30s`, `1.0.0`, `123/456`) keep their string reading.

### Fixed

- [breaking] Scripts are affected: conditions use one truthiness rule instead of requiring `BOOL` (#408). Nonzero numbers are truthy; zero, `NaN`, empty lists/maps, zero durations/paths, and `null` are falsy. `"false"` is falsy; unspellable text fails at runtime. Handles and `VOID` still fail statically.
- [breaking] Scripts are affected: both operands of `&&` and `||` are checked statically, undefined names included. Short-circuiting remains runtime-only, so `$x != 0 && 10 / $x > 2` still never divides by zero.
- Operator operand admissibility stays unified behind `OperandDomain`: static rejection for concrete types, binder-inserted guards at operand sites. Numeric rules unchanged (`$a + "s"` still fails with `dsl.check.arithmetic_type`).
- `oxdock!`: triple-quoted blocks (`"""..."""`) no longer corrupt plain values inside them (#285). Limitation: `//` inside inner quotes is stripped by rustc; use a file or CLI script, or escape the quotes.
- `oxdock!`: `#` comments containing URLs or punctuation no longer leak tokens as commands (#326). Glued `#` (`a#b`, `--color=#fff`) stays payload. Limitation: `//` in a comment URL is stripped by rustc before the macro runs.
- `COMMENT::BANNER` bodies can now contain `${{ ... }}` expressions (#392). Placeholders over 64 KiB with no closer fail with `proc.expand.placeholder_too_large` instead of flushing as literal text.

## [0.55.1-alpha] - 2026-12-21

### Added

- `STD::COMPILE_INFO`: reports how the running binary was built: OxDock engine version, target and host triples, Cargo profile, optimization level, debug info, enabled features, `RUSTFLAGS`, and whether the C runtime is linked statically. The result is a typed `COMPILE_INFO` record.
- `STD::WINDOWS_PE_IMPORTS`: lists the DLLs a Windows Portable Executable (PE) image (`.exe` or `.dll`) imports, by reading the file without running it. Files that are not valid PE images fail with a clear error instead of silently reporting no imports. Windows release builds now fail instead of shipping binaries that depend on dynamic MSVC CRT DLLs.

### Fixed

- Installers (`install.sh`/`install.ps1`) no longer hang forever when a connection stalls or a download stops mid-transfer: the transfer times out and fails with a clear error instead. Set `INSTALL_DOWNLOAD_TIMEOUT` (seconds, 1 to 86400, default 60) to tune it; an invalid value fails immediately instead of downloading. The copy-paste install commands are unchanged.
- Installer downloads are checked before anything is installed: the checksum file is fetched first, incomplete or truncated downloads are rejected, downloads only follow http/https, and your token is never forwarded to a different server across a redirect.
- Release pipeline (#412): Windows builds no longer lose `-C target-feature=+crt-static` before cargo runs, which had shipped binaries depending on the dynamic MSVC CRT and failing on machines without the VC++ Redistributable. Musl `CC_*` wrappers were staged the same broken way and are fixed alongside.

## [0.55.0-alpha] - 2026-12-19

### Added

- Pipeline-templated installers (#383): new `oxdock-installer` crate generates `install.sh`/`install.ps1` (plus `install.oxfile` for OxDock's variant) per product from manifest config (`release_installer_variant`; bases derived from `[workspace.package] repository` unless `release_installer_*_base` overrides declare them). Downstream repos maintain no installer copies.
- One-call release wrapper (`.github/workflows/generic-release.yml`): downstream repos dispatch one reusable workflow covering prepare and both finalize shapes, with optional crates.io OIDC trusted publishing when the plan declares `publish_crates_io`.

### Changed

- [breaking] Installer stubs default to the configured latest base instead of resolving via the GitHub API; pinned runs unchanged.
- [breaking] Pipeline types `LEG`/`PLAN` renamed `RELEASE_LEG`/`RELEASE_PLAN`; dead duplicate pipeline script copies deleted.
- The `release` environment drops required reviewers for a protected-branches deployment policy; `CARGO_REGISTRY_TOKEN` is now an environment-scoped secret.
- Crate docs are single-sourced from rendered READMEs (`#![doc = include_str!("../README.md")]` everywhere).

### Fixed

- Static null narrowing now agrees with runtime.
- Promotion gate refuses incomplete staging tips.
- PowerShell installer: TLS 1.2 + 60s timeouts on PS 5.1.
- Unix installer: no abort when `HOME` is unset off-PATH.
- Root installers auto-regenerate via render post-hook.

## [0.54.0-alpha] - 2026-12-17

### Added

- Reusable promotion gate (`.github/workflows/generic-promotion-gate.yml`): downstream repos certify a merge to `main` by proving the PR merge tree is bit-identical to the staging branch tip and that the tip already carries successful push runs for every check declared in `[workspace.metadata.promotion_gate]` (`staging_branch`, `target_branch`, `required_checks`; single-crate repos declare the same keys under `[package.metadata.promotion_gate]`). Policy is read from the base commit object, never the checkout tree, and every guard fails closed.
- `null` literal and `NULL` type across the DSL: `null` is a first-class value in expressions (`LET`, `RETURN`, call arguments, list and map literals, comparisons) and in type declarations (records, `T|NULL` unions), equal only to itself. Typed records can declare `NULL` fields (or `T|NULL` unions), and binding null to any concrete non-null type, or interpolating it into text or paths, fails closed instead of rendering as empty text. Bareword `null` in command-argument position stays the word `null`, exactly like `true`/`false`.

### Changed

- [breaking] `PARSE_JSON` and `LOAD_JSON` preserve JSON `null` as the `NULL` word instead of coercing it to `""`, so `TO_JSON(PARSE_JSON(s))` round-trips `null` exactly. Scripts that relied on null fields reading as empty strings must now compare against `null` explicitly.
- [breaking] Release configuration now lives in `[workspace.metadata.release]` in the root `Cargo.toml` (previously `[workspace.metadata.oxdock]`): keys are unchanged, so downstream repos rename only the table header. The promotion gate table `[workspace.metadata.promotion_gate]` is new; there is no predecessor table to migrate from.
- [breaking] Downstream reusable surfaces moved: `.github/workflows/prepare-release.yml` is now `.github/workflows/generic-prepare-release.yml`, `.github/workflows/docs.yml` is now `.github/workflows/generic-docs.yml`, `.github/actions/finalize-release` is now `.github/actions/generic-finalize-release`, and `.github/scripts/release/release-custom-template.oxfile` is now `.github/scripts/release/generic-release-template.oxfile`. Update `uses:` pins and copied template paths; pipeline-internal scripts moved under `.github/scripts/internal/` and no caller invokes them directly.
- [breaking] `pipeline_ref` is now optional in `generic-prepare-release.yml`: on GitHub.com prepare derives its pin from the called workflow's own `job.workflow_ref`/`job.workflow_sha` as invoked, so the `uses:` ref is the single source of truth and callers can delete any `pipeline_ref:` line (a supplied value must agree with the derived pin). Runners without called-workflow identity (GitHub Enterprise Server, old self-hosted runners) still pass `pipeline_ref` matching the `uses:` pin, and the pin step fails closed when both identity and input are empty.

## [0.53.0-alpha] - 2026-12-16

### Added

- `ECHO_STDERR <message>` command: prints its message (words joined, `$var` and `{{ }}` interpolation like `ECHO`) to stderr, so diagnostics ride the error stream while stdout stays machine-readable for pipes and captures. Stderr assertions scan the stream tree without capture sinks, including inside nested `FUNC` bodies.
- `oxdock --call <FUNC> <script> [-- <args>...]` CLI mode: runs the script's top-level setup once, then invokes one `EXPORT`ed `FUNC` instead of running the script linearly, sharing the core `call_once` export gate with MCP dispatch (unknown or unexported names fail closed). Non-`VOID` return values print as single-line JSON on stdout for pipeline capture (`VOID` prints nothing, so file-writing entry points stay byte-identical); string arguments targeting compound parameters are JSON-decoded automatically, and every argument binds verbatim (see Fixed).
- Caller-ready reusable release pipeline (#379): `.github/workflows/prepare-release.yml` is now the reusable half (resolve, validate, build, stage) with zero registry secrets, and `.github/actions/finalize-release` is the caller-owned finalize half (download the verified bundle, run `DO_PUBLISH`, tag, create the GitHub release) running in the caller's own job, environment, and permissions, so downstream repos supply their own secrets and registry logic with no pipeline changes. Engine provenance (`pipeline_ref`, `pipeline_sha`, `commit_sha`) threads from prepare outputs into finalize. `bootstrap-engine.sh` verifies the peeled tag SHA against `pipeline_sha` before downloading a prebuilt release binary, falling back to a source build from the pinned `pipeline_sha` checkout when a tag has moved or resolves to a branch. Downstream ecosystems implement three typed entries in their own `release_oxfile`: `DO_RESOLVE()` returns `{version, staging_branch, legs}` and stages non-empty release notes via `REL::WRITE_RELEASE_NOTES($notes)` (`release-helpers.oxfile`, writing `$RUNNER_TEMP/oxdock-release/release-notes.md`), optionally composed with `CHANGELOG::GET_CHANGELOG_VERSION_NOTES($version)` (`changelog-helpers.oxfile`) or `REL::GET_GIT_COMMIT_NOTES()`; `resolve` fails closed when the notes file is missing or blank. `DO_BUILD($leg, $out_dir)` packs one matrix leg, and `DO_PUBLISH($version, $artifact_dir, $dry_run: BOOL)` runs only inside finalize. Notes-only runs (`has_artifacts: false`) attach no release assets and publish only the staged release-notes body (`gh release create --notes-file`). Rust downstream repos configure the whole surface from `[workspace.metadata.oxdock]` with no script edits: `release_artifacts` (`tarball` and/or `raw`, default tarball), `release_build_args`, `release_first_leg_assets` (extra files staged on the first leg only), `release_publish_crates_io` (default off), and `release_github_release` (default on; off skips tagging and GitHub Release creation while registry publish still runs). The whole surface validates at resolve: setting both toggles false fails instead of publishing nothing green, and first-leg assets require non-empty `release_bins` plus regular files on disk.
- Cross-repo `pipeline_ref` contract for `prepare-release.yml` (#379): callers outside `jzombie/rust-oxdock` must pass `pipeline_ref` matching their `uses:` pin (a plain tag, branch, or SHA, validated at resolve before any checkout). An empty input fails closed cross-repo instead of deriving the pipeline checkout from the caller workflow ref, which names the caller dispatch branch (`main` or `pre-release` would silently unpin to this repository's moving branch tips). `finalize-release` likewise rejects `refs/tags/` or `refs/heads/` prefixed refs and checks its own `github.action_ref` against prepare's pinned ref and SHA, so Dependabot or Renovate pin bumps cannot drift from `pipeline_ref`.
- Release finalize gates in OxDock (`gha-finalize.oxfile`): `VERIFY_BUNDLE` validates the staged bundle natively (notes digest pinned by `release-notes.sha256`, swept list non-empty with no blanks or duplicates, exact two-way parity between `swept-assets.txt`, `SHA256SUMS`, and the on-disk artifact set, hashed bytes matching on disk, no extra files) with no shell interpolation of bundle bytes. Tag identity is pinned separately: `CHECK_TAG_IDENTITY` and `CONFIRM_TAG_IDENTITY` pin `v<version>` to `HEAD`, and `TAG_RELEASE` force-points the tag at `HEAD` and pushes it, without touching asset lists. Only `CREATE_RELEASE` re-validates `swept-assets.txt` name by name (non-empty, no duplicates, every file present on disk) before `gh release delete` and `gh release create`, attaching `SHA256SUMS` first.
- Release sweep (`gha-release-sweep.oxfile`): flattens per-leg build outputs into the attach set in matrix order, failing closed on missing or empty legs, unexpected entries under `by-leg`, non-regular files, reserved or flag-like asset names, and cross-leg filename collisions. `REL::ASSERT_ASSET_NAME` requires bare filenames starting with an ASCII alphanumeric (`^[A-Za-z0-9][A-Za-z0-9._+~-]*$`), permitting interior `~` (Debian pre-release naming) while rejecting `SHA256SUMS`, `..`, path separators anywhere, and non-alphanumeric leading characters (`-`, `.`, `_`, `+`, `~`).
- Release configuration in the manifest: this repo's release bins, targets, artifact formats, build args, first-leg assets, and publish toggles now live in `[workspace.metadata.oxdock]` (`release_bins`, `release_targets`, `release_artifacts`, `release_build_args`, `release_first_leg_assets`, `release_publish_crates_io`, `release_github_release`) in the root `Cargo.toml` and load dynamically through the shared `RESOLVE_*` readers, alongside the existing `release_branch` pick. Cargo workspace readers (lockfile hash, compiler hash, metadata, manifest version) moved to a shared `.github/scripts/helpers/cargo-helpers.oxfile` so `rust-checks` and Miri sharding import them without release-secret or release-helper paths, and the release script picker migrated from Bash to `pick-release-script.oxfile` running through the pinned engine.

### Changed

- [breaking] Pipeline callers are affected: the monolithic `rust-release.yml` reusable workflow and its `gha-rust-*.oxfile` scripts are replaced by the `prepare-release.yml` + `finalize-release` split above. Update callers to dispatch `prepare-release.yml`, thread its outputs (`version`, `staging_branch`, `has_artifacts`, `pipeline_ref`, `pipeline_sha`, `commit_sha`) into a caller-owned finalize job using the composite action, and implement `DO_RESOLVE` / `DO_BUILD` / `DO_PUBLISH` in the downstream `release_oxfile` instead of the old preset entry points. `gha-release-notes.oxfile` is removed: downstream `DO_RESOLVE` implementations must stage release notes themselves via `REL::WRITE_RELEASE_NOTES(...)` so `resolve` can hash and upload `release-notes.md`; the changelog helper is optional, and arbitrary caller strings or `REL::GET_GIT_COMMIT_NOTES()` compose the body. Cross-repo callers must also pass `pipeline_ref` matching their `uses:` pin to `prepare-release.yml` (see Added).
- [breaking] Scripts are affected: malformed single-quoted assignment values in `ENV` and `EXPAND` now fail closed with a parse diagnostic instead of binding raw quote text. Unclosed quotes, joint tails (`K='a'_'b'`), group-trapped quotes (`K='{a' B='}'`), broken interiors (`K='a 'b' c'`), and `--`-led keys in `ENV` all reject; well-formed quoted values, trailing quoted segments (`K=a 'b c'`), and mid-word apostrophes (`K=don't`) keep their exact previous meanings.
- CI workflows no longer cache `target/` or `~/.cargo/bin/` (stale rlibs poisoned incremental builds); non-Miri jobs share one commit-independent registry cache key, pinned by a `workflow_cache_conformance` test.

### Fixed

- `EXPAND` `--key=value` overrides no longer glue into the previous override's value (proptest-found): `EXPAND 0=a --=0` now yields two overrides instead of silently corrupting the first, `--k='v'` keeps its RHS literal flag exactly like `k='v'`, and quoted `--` values (`--='b c'`) stay atomic across spaces. The `--` assign synthesis is scoped to `EXPAND`; every other command keeps `--flag=value` positional. `EXPAND` `Display` rendering is parse-verified for the same shapes: `{{ }}`-holding literals render single-quoted only when the exact spelling reparses identically, and `//`-containing or `env:`-led values always quote so they never reparse as comments or typed reads.
- Host, `--call`, and MCP arguments bind verbatim: external string and compound-JSON arguments bypass template expansion, so Windows paths with backslashes and payloads containing `{{ }}` survive round-trips untouched instead of being unescaped or interpolated by the engine. Script-source literals keep template expansion exactly as before.
- Release sweep and bundle verification handle Windows and dot-named directories: the dot-glob self-entry filter compares by `PATH_BASE` (anchor- and separator-agnostic) instead of stripping leading slashes from absolute paths, and dot-led directory basenames get an explicit same-name child probe so a stray sharing the directory's basename fails closed instead of being masked by the self-entry filter.
- CLI entry scripts outside the workspace now load their whole git tree for `IMPORT`s: `oxdock /abs/path/to/pipeline/scripts/release/entry.oxfile` roots the import guard at the containing git tree (`GuardedPath::join_script`) instead of the entry's parent directory, so parent-relative imports (`../helpers/...`, `../../helpers/...`) resolve when a pipeline checkout lives outside `$GITHUB_WORKSPACE` (the cross-repo release calls above invoke pipeline scripts from a `$RUNNER_TEMP` checkout whose helpers sit beside the entry). The widening is import-read only: general file operations stay workspace-rooted, in-workspace and relative entries are unchanged, non-git entries keep the parent-scoped root, and the root is computed from the canonical parent so symlinked or `..`-spelled entries root at their real location (missing parents still fail without creating directories).

## [0.52.1-alpha] - 2026-12-15

### Added

- Staging-branch release flow (#214): version bumps and `CHANGELOG.md` finalization land on a persistent staging branch (default `pre-release`) instead of `main`. Real publishes dispatch only from `refs/heads/<branch>` (full-ref comparison, so tags cannot pass); dry runs skip the gate so PRs prove the pipeline from anywhere. Branch pick is `staging_branch:` input, else `workspace.metadata.oxdock.release_branch` in the root `Cargo.toml`, else `pre-release`. The `resolve` job exposes the pick as its `staging_branch` output, and the `release` job enforces it in a workflow-level `Enforce staging branch for real publishes` step before the release script runs. Green releases merge back to `main` by hand; failed publishes leave `main` untouched.
- Single-owner staging-branch gate (`CI_HELPERS::ENFORCE_STAGING_BRANCH`) enforced in the validate job (pre-matrix, seconds-fast), surfaced through the `resolve` job's `staging_branch` output, re-checked by the `release` job's workflow-level `Enforce staging branch for real publishes` step, and enforced again inside the release script itself (standalone runs stay gated).

### Changed

- [breaking] Strict `RELEASE_DRY_RUN` parsing shared by the validate job and the release script (`CI_HELPERS::PARSE_DRY_RUN`): only `true`/`false` pass; unset or unrecognized values now fail closed rather than defaulting to `true`.
- `rust-checks` and `install-smoke` trigger on pushes to `main` and `pre-release` (PRs already covered every target), so post-merge CI certifies the branch head being released as well as the merge-back. `install-smoke` gains the same per-ref `concurrency` cancel block `rust-checks` already had.

## [0.52.0-alpha] - 2026-12-14

### Added

- Cargo dependency lock for the bound-program geometry (#373): new `oxdock-binder` and `oxdock-exec` crates complete a five-layer build graph, listed bottom-up (`oxdock-types` -> `oxdock-parser` -> `oxdock-binder` -> `oxdock-exec` -> `oxdock-core`), with `oxdock-exec` isolated from `oxdock-parser`. Executor code that names a raw `Step`, `parse_spelling`, or fold helper fails to compile (`E0433`) regardless of names, and sealed `BoundProgram` handles can only be minted inside the binder crate (`bind_steps` is the sole public constructor; `BoundProgramView` borrows read-only). A manifest DAG test (`cargo_dag_locked`) plus the directory-scan fitness audits keep the layering pinned on every `cargo test --workspace` run, with rejection proofs run against both bypass shapes.
- `HostModule::states_of_type::<T>()` generic accessor plus `PreRunCheck` runner verification in `oxdock-core`: service bindings are checked before the first step runs, with zero executor knowledge of parser types.

### Changed

- Host Rust API only, scripts are unaffected: compile-time diagnostics live in `oxdock-binder` (map, alias, typing, static option, check, func, and import guards) and runtime diagnostics live in `oxdock-exec`. Both owners are internal (`#[doc(hidden)]`), and every `oxdock_core::exec::diagnostics::*` path keeps resolving through core re-exports, so no public import changes. `oxdock-core` keeps only the constructors bound to it by crate layering: `&ParseError` failure wrappers, `native`-helper wording, core AST and site carriers (`DefSite`, `ScopeViewId`, `BoundExpr`), runtime `oxdock_parser` template-sigil callers, and the shared placeholder-key helper pair still co-located pending extraction to a lower crate.
- Host Rust API only, scripts are unaffected: minting a bound program goes through `oxdock_binder::bind_steps`, and reads go through the borrowing `BoundProgramView`. In `0.51.0-alpha` the bound-program tables (`BoundProgramData`) lived in a crate-private module with no reachable public import path, so the sealed cross-crate handle replaces an in-crate record without removing any public construction surface.

## [0.51.0-alpha] - 2026-12-10

### Changed

- [breaking] Host Rust API only, scripts are unaffected: execution runs entirely from the compile-once bound program. Raw `&[Step]` execution is deleted. The public `run_steps_*` wrappers keep their signatures and compile through the static gate before the first step runs, so valid scripts behave exactly as before and invalid scripts fail at the same gate.
- [breaking] Host Rust API only, scripts are unaffected: the `pipeline` module, the `define_pipeline!` macro, the generated `execute_command`, and `ExecState::resolve_tag` are removed. Register host functions through `#[oxdock_func]` and `HostModule`, and resolve declaration types with `ExecState::resolve_tag_for_unit`, which scopes the lookup to the defining unit instead of live import state.
- Script introspection reads the bound retention table: `FUNCTIONS()` and `DESCRIBE()` list exactly the defined-and-live script functions with identical output.

### Dependencies

- Routine dependency refresh with no script-visible changes.

## [0.50.1-alpha] - 2026-12-09

### Dependencies

- Routine dependency refresh with no script-visible changes.

## [0.50.0-alpha] - 2026-12-09

### Fixed

- Host-module types and record schemas are strictly import-scoped: `HostModule` entries no longer register globally visible bare `NAME` entries. Unimported modules leave both bare `NAME` and `MODULE::TYPE` unknown.
- After `IMPORT [MOD]`, `MODULE::TYPE` resolves directly and bare `NAME` resolves when unambiguous across the importing unit's own imported host modules: two importers holding distinct shapes for one name fail as ambiguous, while identical shapes collapse to one tag.
- File alias targets always bind before host modules, so an unimported host module can never hijack a file alias.
- `TYPES()` lists only startup builtins plus the calling unit's imported modules. `TYPE_DESCRIBE` resolves through the same gated resolver, so unimported modules stay invisible to introspection.
- Registration-time validation rejects empty module names, `::` in names, and builtin-shadowing names. Record-schema shape equality is exact (field name, type, optionality, default, alias).
- Static step errors report the visible step number: bare module markers (`IMPORT [MOD]` directives) never count, so diagnostics name the script position the reader sees on both the static and runtime paths.

### Removed

- [breaking] Host Rust API only, scripts are unaffected: the standalone `Engine::register_type` escape hatch is deleted. Register shared types through `HostModule.types`.
- [breaking] Host Rust API only: `Engine::set_remote_runner` and `ExecIo::set_remote_runner` are removed (no remote-runner registration method remains; construct `ExecIo` directly). `HostTypeEntry`, `RecordSchemaEntry`, six `ExecState`/`TypeSnapshot` helpers, `oxdock_parser::{intern_rendered, lookup_rendered}`, `oxdock_process::{expand_command_env, expand_script_env, parse_placeholder_call}`, `McpServerConfig::types`, `WatchConfig::types`, the `types` parameter on `McpSession::init`, and the `types` parameter on five `oxdock_core::run_steps_*` / `validate_steps_*` functions are removed. See rustdoc for the current signatures.

### Changed

- [breaking] Scripts are affected: unimported bare `NAME` and unimported `MOD::TYPE` spellings now fail closed as unknown types. Qualify under an explicit `IMPORT [MOD]`.

## [0.49.0-alpha] - 2026-12-01

### Added

- Key-path projections on `$ALIAS::NAME` reads (#328): `$LIB::MAP.key`, `$LIB::LIST.0`, and chained paths work everywhere bare key paths do (LET values, call args, math, `FOR ... IN` sources, and `{{ }}` templates including placeholder call args). Reads traverse the resolved `CONST` through the shared descend/traverse owners, so static and runtime agree on missing keys with exact diagnostics; projections stay frozen like the copy-first path. Dangling dots fail closed at parse time naming the valid prefix, and malformed template tails fail in the static gate. A file's own named `TYPE` serves its own top-level `CONST` through the defining unit's tables, and nested qualified refs inside template call-arg map/list literals resolve through the `CONST` store on both sides (map entries split on a single `:` so `::` values stay whole).

### Fixed

- File-own named types failed as unknown in the defining file: import-site collection seeded module lets under `entry` instead of the owning unit (#328 follow-up). Unit attribution now uses the owning file key, so `TYPE LIMITS` + `CONST $C: LIMITS` in one lib validates and runs.
- Nested `$ALIAS::NAME.key` inside `{{ FUNC(...) }}` map/list literals diverged: static inferred through the `CONST`-aware template-arg owner while runtime delegated to the override crate with no `CONST` store (`call_arg_invalid`), and `split_map_entry` split `::` (`map_entry_invalid`). Runtime recurses `CONST`-aware in `core` mirroring `infer_template_map`/`infer_template_list`, sharing one depth budget; the map-entry split is the single owner both phases share.

### Changed

- Scripts are affected: `$ALIAS::NAME.key` no longer fails with the copy-to-a-local hint (#328). The `dsl.check.placeholder_keypath`, `dsl.eval.const_arg_keypath`, and `dsl.eval.template_keypath` diagnostics are removed; `Expr::ConstRef` and `MathOp::LoadConstRef` carry the trailing `keys`. Malformed `$ALIAS::NAME` shapes (dangling dots, empty segments, stray `::`) fail deterministically as `dsl.check.invalid_placeholder_key` / `dsl.eval.template_invalid_key` in templates and `dsl.check.invalid_placeholder_arg` in call args, never as bare `$` paths; `KEY_PATH_SEPARATOR` is the single owner for the dot spelling.

## [0.48.0-alpha] - 2026-12-01

### Added

- Qualified `ALIAS::NAME` type spellings in `TYPE`, `LET`, `FOR`, and `FUNC` signatures (#341, #340, #338, #334): the parser accepts a single `::` qualified tail on an uppercase base and stores the joined spelling so per-unit resolution can split it without re-parsing. Imports of distinct types under one alias fail with the new `dsl.typing.ambiguous` diagnostic regardless of guards (no `Any` escape hatch for types; disjoint same-shape branches still collapse), distinct from `dsl.alias.cycle`.
- Per-unit type resolution APIs (Host Rust API only, scripts are unaffected): `resolve_tag_for_unit`, `resolve_script_params_for_unit`, and `module_type_exports_map`. Function parameter types resolve in the defining unit's tables, so unimported qualified param types fail per defining file.
- Single-pass harvest roots: bare `IMPORT [TYPE T FROM "f"]` names resolve on demand in their defining file's namespace through one shared `harvest_tag` owner, so locals referencing harvests build in the same pass that defines them. No build-then-lift-then-rebuild race.
- Subset-union joins: `unify` returns the enclosing union when joining a member or sub-union with its own union, instead of failing or degrading to `Any`. Disjoint and partially overlapping joins still fail loudly.
- Regression coverage for colliding `BASE::ID` shapes, dry-run leakage without a call, exported defaults, homogeneous `MAP<INT>` cases (including nested `LIST<MAP<INT>>` positions), unused broken exports failing the closure, qualified broken targets failing closed, disjoint `CONST` tag agreement, and cross-unit generic isolation (`scoped_generic_inner_never_shares_across_units`).

### Changed

- [breaking] Scripts are affected: type resolution is per defining unit (#341, #340, #338, #334). Qualified types resolve against the defining file's imports rather than the entry's aliases; file-private aliases stay per unit and never leak globally; exports canonicalize in the defining module's namespace so private names cannot be hijacked through an importer. Callee execution strips caller bare and qualified aliases the callee does not define or import. Scripts that relied on entry-alias leakage or cross-unit private names now fail closed as unknown or ambiguous.
- [breaking] Scripts are affected: plain `LET` bindings on maps and records validate statically. Unknown fields and value mismatches fail at dry-run through one shared record-field helper instead of passing validation and failing only at runtime coercion. Blanket empty-record leniency is removed for union, record, map, and list expectations.
- [breaking] Host Rust API only, scripts are unaffected: host type and record-schema ownership lives on the entry (`HostTypeEntry`/`RecordSchemaEntry` with `module`), never a side map. Harvest registration filters by defining module path so cross-module types cannot leak; duplicate registration with a different descriptor or shape still panics.
- [breaking] Host Rust API only, scripts are unaffected: the `*_with_targets` resolution family takes one `TargetScope` (`unit`, `alias_targets`, `exports`) instead of three restated params. `build_generic_with_targets` drops from 8 to 6 params with no `#[allow(clippy::too_many_arguments)]`; behavior is unchanged.
- `PARSE_ARGS` doc shapes declare the optional slot explicitly: `TYPE PARSED = MAP<flags: FLAGS, positionals?: POSITIONS>` since empty positionals are omitted. All native examples and generated references (`README.md`, command references, crate docs, function-reference fragment) regenerate with the optional slot.
- `oxdock-render` `EXPAND_TEMPLATE` `env` stays open as `MAP<ANY>` instead of narrowing to `MAP<STRING>`: pipeline-built maps come from `MAP_SET` (which returns `MAP<ANY>`), so the narrowed shape rejected every pipeline caller at static time. Runtime enforcement is unchanged (non-`STRING` env values fail naming the key). Pipeline `$gvmaps` is typed `LIST<MAP<ANY>>` to match `MERGE_MAPS`.

### Fixed

- `McpSession::init` populates `state.module_table` so nested module imports resolve under MCP like they do in script mode.
- Type alias collection errors propagate during execution setup instead of being ignored.
- `dsl.typing.ambiguous` is fail-closed on every path: distinct-type and distinct-`CONST`-tag imports fail regardless of guards, unused broken exports fail the closure (no poison suppression), and subset-union joins keep the enclosing union instead of degrading to `Any`. Bare host harvests resolve through the shared host-ownership rule, so a harvest naming one host can never lift a type owned by another (empty-module global registrations stay visible everywhere). Bare harvest collisions from distinct sources fail loudly instead of first-wins, unexported harvests fail closed, and mixed `FUNC`+`TYPE` harvests resolve the type side.
- Literal inference builds tags directly, never via spelling round-trips: nested empty records (`[{}]`, `{a: {}}`) preserve shape instead of degrading to bare `LIST`/`MAP`, so `LIST<INT>`, `LIST<MAP<req: INT>>`, and `MAP<a: MAP<req: INT>>` reject them. Collection element checks are strictly exact (linear, never strict-then-lenient retry), so scalar coercions (`INT` into `FLOAT`) fail inside `LIST`/`MAP`/`RECORD` exactly like the runtime walk, and `CONST` unknown aliases fail closed on every path (no `Any` fallback).
- `MODULE_SEPARATOR` is the single owner for `::` rendering in placeholder diagnostics and registry listings; no hardcoded `"::"` remains on those paths.
- Static and runtime `CONST` reads run one shared classify-then-chase walk (`const_terminal_files` with a shared tag-unification rule), and import candidate order lives once (`top_level_candidates`) for filesystem and closure-keyed resolution alike; no static twin restates the runtime branches.

## [0.47.0-alpha] - 2026-11-30

### Changed

- [breaking] Host Rust API only, scripts are unaffected: Complete the #350 diagnostics unification (#356), implementing the functional-macro migration designed in 0.46.0-alpha: every `#[oxdock_func]` body and the func-macro codegen now return `DiagnosticResult` (`PureFn`/`NativeFn`, `PlaceholderCall`, `define_pipeline!` handlers, and exec dispatch included), and `const_mutation_error` returns `Diagnostic`. The macro emits keyed `dsl.func.arg_*` constructors with byte-identical messages and zero `::anyhow::bail!`; `oxdock-render` gains 45 keyed `render.*` `Diagnostic` constructors with `DiagnosticResult` returns; `anyhow` survives only as a transparent transport type at foreign boundaries (russh `Handler` assoc types, tar unpack driver callbacks, `from_anyhow` reclaim owners) and in test harnesses. No script-visible behavior change: all diagnostic messages are byte-identical.
- `Diagnostic` and `DiagnosticResult` are re-exported unconditionally from `oxdock-core` and the `oxdock` facade (no longer feature-gated).

### Removed

- [breaking] Host Rust API only, scripts are unaffected: `exit_code_of(&anyhow::Error)` (use `exit_code_of_diag(&Diagnostic)`), `lift_dispatch_error`, and the `oxdock-process` `from_anyhow` / `synthetic_failed` / `synthetic_failed_fallback` owners are deleted.
- `anyhow` dropped from the `[dependencies]` of `oxdock-process` (dev-only now), `oxdock-markdown-plugin`, `oxdock-macros`, and `oxdock-remote-proto`.

## [0.46.0-alpha] - 2026-11-30

### Added

- `oxdock-diagnostics::flatten_chain` promoted to the diagnostics leaf crate as the sanctioned primitive for rendering full error cause chains (the `{anyhow:#}`-equivalent that walks `Error::source` regardless of snapshot). `Diagnostic` gains snapshot provenance and native frame storage, and `ExitRequest` carries exit-code source chaining so exit codes survive `ASYNC` thread boundaries and the snapshot error builder.
- Functional-macro migration design for emitting keyed `Diagnostic` construction and `DiagnosticResult` signatures from `#[oxdock_func]` codegen, with a body-first migration order so existing keyed constructors are consumed rather than replaced (design only; implementation pending).

### Changed

- Continue the #350 follow-up to #168: migrate core, parser, CLI, build, MCP, net/ssh/markdown plugins, pty, utils, fs, process, and embed error paths to keyed `Diagnostic` constructors and `DiagnosticResult` returns; `anyhow` survives only as a transparent transport type at foreign boundaries. `ForwardError` is redesigned to return `DiagnosticResult` directly. `#[oxdock_func]` bodies and the func-macro codegen still return `anyhow::Result` pending the macro migration, and `oxdock-process` remains in progress.
- Exec handlers, ASYNC thread handles, remote execution, MCP session init/reload, the serve pipeline, and CLI startup/flag/shape/run/serve paths all flipped to `DiagnosticResult`.
- Literal labels, keywords, module names, and workspace-root labels centralized as single-owner constants across crates; magic strings in `oxdock-core` (e.g. `IoStream::name`) purged.
- Error rendering preserves full cause chains via native source chaining and `flatten_chain` instead of relying on `{:#}` formatting, which no longer flattens on `Diagnostic`.

### Fixed

- Windows absolute-path rejection test in `oxdock-core` now flattens the cause chain with `flatten_chain` instead of `format!("{err:#}")`, so the inner guard reason stays visible.
- `oxdock-fs` Miri cfg gates on `lift_io_err`/`lift_io_ctx` and their imports.

### Dependencies

- Bump `curve25519-dalek` 5.0.0 -> 5.1.0 (RUSTSEC-2026-0620).

## [0.45.0-alpha] - 2026-11-26

### Added

- `oxdock-diagnostics` crate (#168): one keyed constructor per user-facing DSL/CLI failure (stable dotted key, structured fields, whole-sentence template). New `Diagnostic` / `DiagnosticResult` types with staged `anyhow` interop (`anyhow` stays only as the carrier where a boundary forces it).

### Changed

- Engine, parser, CLI, build, MCP, and plugin error sites construct their messages through the keyed constructors (#168). Passthrough chains stay byte-identical; direct diagnostic messages use normalized wording (keyword/type constants, backtick-quoted names, no trailing punctuation). Signature migration to `DiagnosticResult` is tracked as a follow-up via #350; `oxdock-fs` keeps its literals.

### Dependencies

- Bump `regex` 1.13.1 → 1.13.2 (#346).
- Bump `anyhow` 1.0.104 → 1.0.105 (#347).
- Bump `bytes` 1.12.1 → 1.12.2 (#348).
- Bump `russh` 0.65.2 → 0.65.4 (#349).

## [0.44.1-alpha] - 2026-11-23

### Changed

- Replace `ECHO ...` + `EXIT 1` error sequences with `FAIL` across installer, `gha-*` scripts, `oxdock-render` lifecycle, prototypes, and doc/test fences (#311). Messages now go to stderr; no exit-code change.

## [0.44.0-alpha] - 2026-11-23

### Changed

- [breaking] `FUNC` callee isolation (#322): the only thing crossing a function boundary is explicit arguments. Same module or across modules, no distinction: no ambient `WORKSPACE`, `WORKDIR`, `ENV`, or outer-variable leakage. Module init runs isolated in the snapshot jail, and the selection plus cwd its top-level leaves behind become the default every `FUNC` of that file restores on entry (unless the body overrides them); a lib declaring `WORKSPACE LOCAL` at the top serves its functions from there no matter which workspace the caller sits in. Entry `FUNC`s restore the workspace and cwd sealed at their definition site (defaulting to the snapshot jail when none was set before definition). Module top-level `LET` bindings stay visible to that module's functions through the shared store; entry top-level `LET` bindings never enter a callee. Update call sites to pass paths, env values, and variables as arguments and to declare `WORKSPACE`/`WORKDIR`/`ENV` inside each body that needs them.
- [breaking] `FUNC` resolution is a single frame walk per call, innermost scope outward (#322, supersedes the #319 home-scope fallback mechanism with identical behavior plus nested shadowing):
  - Walk order: body-local nested `FUNC`s first, then the defining file's top-level index (entry included), then bare harvests (explicit global imports via `IMPORT [FUNC ... FROM "..."]`), then hosts; bare calls and `SCRIPT::FUNC` follow this same walk, while `ALIAS::FUNC` spellings resolve through the calling unit's imports (the unit containing the call site). Bare calls never address another unit: an entry call to a lib-only name and a module call into its caller's nested scope both fail closed with `unknown function`.
  - Harvest globals: bare harvests resolve from the defining file (first textual definition) and survive init scope pops, so harvested functions serve identically whether the caller sits at top level or inside another call. Harvesting `STAGE` alone still runs its unharvested and private siblings; `LIB::PRIVATE` stays unknown.
  - Forward references: entry forward references now execute because the static pass already validated them and the runtime file frame serves them regardless of definition order (retiring the 0.40.0 limitation that calls must run after both definitions).
- `FUNC` call diagnostics and inference (#319): static inference sees the same scope as resolution, so declared `-> STRING` returns flow into union-typed params. Unknown `ALIAS::FUNC` failures name the fix when another loaded file exports the name (`did you mean` for alias-imported files, a harvest spelling otherwise).
- [breaking] Scripts are affected: `IMPORT` inside a block scopes to that block. A file or harvest `IMPORT` in an `IF`/`FOR`/`WHILE`/`SWITCH`/`ISOLATED`/`WITH_IO`/inline-block body or a bare guarded block (`[bool:true] { ... }`) resolves only within that body and unwinds on exit like `LET`/`ENV`; reads past the closing brace fail closed as unknown instead of seeing a binding whose step may never execute. This holds inside function bodies too, and a caller block's import never leaks into a same-unit callee (the callee resolves against the unit top level plus its own imports, exactly like the static gate). Top-level imports persist for the unit unchanged, and function-local imports keep their existing call-frame isolation. Same-frame duplicate aliases still reject at parse, except when every entry is guard-gated: all-guarded duplicates resolve per platform when their guards are disjoint and fail ambiguous on overlap, so top-level `[os:macos] IMPORT ["b.oxdock" AS B]` plus `[os:linux] IMPORT ["c.oxdock" AS B]` replaces the old sequential-`IF` platform pattern. Move block-nested imports to the top level (guarded where conditional) or move their reads inside the block.
- [breaking] `oxdock-render` is a single binary: it interprets its own pipeline stages via `--interpret` (script on stdin, same full engine) instead of spawning a separate `oxdock-render-child` sidecar, which is deleted. Driver and stages always share one build, so a stale sidecar silently rendering old metadata is impossible; `cargo run -p oxdock-render` regenerates everything. Release tarballs and installs carry the single binary; the `OXDOCK_RENDER_CHILD` override still selects a custom interpreter.

### Added

- `CONST $NAME: TYPE = <expr>` bindings (#318): deeply immutable values in every shape `LET` accepts, with `$`-sigiled `UPPERCASE` names (bare `CONST NAME` is a parse error; `LET` keeps `$`). Reads require `$NAME` (or `$ALIAS::NAME` across modules); bare words stay literal text in command arguments and fail elsewhere naming the `$` form. Reassignment, `LIST_APPEND`, and `MAP_SET`/`MERGE_MAPS` on a `CONST` fail; nested containers freeze with the binding. `CONST` and `LET` share one stripped namespace. Only `CONST` among variable bindings is `EXPORT`able from modules (`FUNC`/`TYPE` exports unchanged), read as `EXPORT CONST $NAME` and `$ALIAS::NAME`. Entry top-level `CONST`s read inside entry `FUNC`s called after the `CONST` is declared (entry files evaluate top to bottom, so a call before the declaration cannot observe it); module top-level `CONST`s read inside every `FUNC` of that module after init regardless of declaration order (modules run eager init before any export call); `LET`s still cross only as explicit arguments.
- `STD::UNIQUE($items: LIST<ANY>): LIST` pure builtin (#319): first-occurrence dedup with strict `values_equal` membership (numerics compare across `INT`/`FLOAT`, every other cross-type pair is unequal, matching `CONTAINS`/`==`). Collapses projection-plus-flag dedup loops to one call.

### Fixed

- Script `FUNC` calls resolve inside RPN arithmetic: `LET $t: INT = DOUBLE() * 2` and `RETURN DOUBLE() * 2` route through the same resolution and execution as statement calls instead of failing with `unknown function SCRIPT::DOUBLE`. Resolution, the recursion depth budget, and the arity gate are single-sourced behind the statement-call path, so math calls guard identically; AST-only natives keep their existing rejection.
- Key-path mutation targets fail at parse time: `$M.a = 2` no longer drops `.a` and silently rebinds the whole `$M` (succeeding with the wrong value when the type happened to line up, else failing later with a confusing coercion error). It now fails naming the target (`cannot assign to $M.a`) with the rebind-the-variable fix (`$M = MAP_SET($M, "a", 2)`). Key paths keep reading in expressions exactly as before; only mutation targets are rejected. `CONST` maps get the same parse-time diagnostic instead of the runtime `cannot mutate CONST`.

## [0.43.0-alpha] - 2026-11-19

### Added

- `STD::IS_FILE($path)`, `STD::IS_DIR($path)`, and `STD::EXISTS($path)` predicates (#310): no-follow workspace probes sharing `PATH_TYPE`'s rule, so a symlink is neither file nor directory (false for `IS_FILE`/`IS_DIR`, true for `EXISTS`). Missing or unresolvable paths read false, never error. AST-only like `PATH_TYPE`: there is no RPN arm for filesystem IO.
- `STD::PATH_BASE($path)` and `STD::PATH_REL($base, $path)` lexical path builtins (pure, #310): no filesystem access, so both run in templates like every pure builtin. `PATH_BASE` binds the final segment (backslashes normalize to slashes, trailing slashes trim with root staying `/`); empty input fails. `PATH_REL` binds the remainder of `$path` below `$base` on a segment boundary, with equal paths binding `.`; non-prefix inputs, mixed absolute/relative shapes, and `..` segments fail closed naming both sides.
- Entry-tree import reads for explicitly named scripts (#310): when the script file lives outside the workspace root, top-level `IMPORT`s probe the entry directory first and read through a narrow import-only exemption — each resolved path stays guard-checked under its own root while general file ops keep workspace containment. Sibling imports next to a staged entry load; without one, resolution falls back to the workspace root as before. The fallback only fires on host-backed filesystems, so synthetic backends (mocks, embedded content) fail closed with the original error instead of probing the host disk.
- `ALIAS` alternate spellings for `TYPE FLAGS` fields (#310): `MAP<h: BOOL ALIAS help>` accepts `--h` and `--help` (short `-h` included) on the command line and binds one canonical key (`h`) in the parsed map. Canonical and alias together fail as duplicate naming both spellings; a missing required flag with an alias names both (`--h/--help`). The rule is shared by `PARSE_ARGS`, `PARSE_FLAGS`, and `PARSE_POSITIONALS`; unknown flags still fail, `= default` fills when neither spelling is present, and aliases compose with `?` optionals. Aliases ride named `MAP` fields only and render in canonical spellings.
- `WorkspaceFs::is_host_backed()` (Host Rust API only, scripts are unaffected): reports whether a filesystem backend reads from the host OS disk. Defaults to false so synthetic backends stay hermetic; `PathResolver` opts in, gating the entry-tree import fallback above.
- `FAIL [<code>] [<message>] [{ <commands> }]` engine command (#311): the `ECHO` plus `EXIT` idiom as one step, rerouted to the error stream. With no code the exit code is 1; with a code it clamps to 0..=255 like `EXIT` and reuses the `EXIT` path (`ExitRequest`), so it aborts at any nesting depth including inside callee frames. The optional block runs first with its stdout rerouted to stderr, so usage text, cleanup, and nested callee output all land on the error stream while stdout stays empty; the block is the only form a `FUNC` cannot express, since functions take values, never blocks. A lone bare int is a silent code (`FAIL 2` exits 2 with no output) while quoted text is always the message (`FAIL "2"` prints `2`); non-int literal codes fail at parse time like `EXIT`, and an empty `FAIL {}` block is accepted; at least one of message or block is required.

### Changed

- [breaking] Scripts are affected: `STD::TEXT_CONTAINS` is removed in favor of polymorphic `STD::CONTAINS`, which dispatches on the haystack like `LEN`: `STRING` does a literal substring search while `LIST<ANY>` compares members with strict `values_equal` (numerics compare across `INT`/`FLOAT`, every other cross-type pair is unequal, matching `==` and `SWITCH`). Update string call sites from `TEXT_CONTAINS($text, $needle)` to `CONTAINS($text, $needle)`; list call sites replace hand-rolled `FOR` plus flag loops with `CONTAINS($list, $needle)`.

### Fixed

- Entry guard rooting for absolute in-workspace script paths: `oxdock /work/mcp/tools.oxfile` now keeps `/work` as the guard root exactly like the relative spelling, so parent-relative `IMPORT`s (`../shared.oxfile`) resolve instead of failing closed as root escapes. Genuinely outside-workspace paths still re-root at their own parent.
- `SWITCH CASE` with a missing value fails at parse time naming the miss (`SWITCH CASE requires a value or condition before '{'`) instead of consuming the arm body as a block expression and failing later at runtime.

### Dependencies

- Bump `russh` 0.65.1 → 0.65.2 (#314).
- Bump `rand` 0.10.3 → 0.10.4 (#315).
- Bump `rmcp` / `rmcp-macros` 3.9.0 → 3.11.0 (#316).

## [0.42.0-alpha] - 2026-11-18

### Added

- `STD::GET($map, $key, $default)` function (pure) (#307): reads one map entry with a default for missing keys, so optional flags cost one line instead of a `HAS_KEY` plus index plus rebind triple. Present keys return their value verbatim with no coercion; absent keys return `default`.
- Typed `STD::PARSE_ARGS($args)` schemas (#307): a single argv argument coerces through the fixed `TYPE FLAGS` shape, so there is no schema parameter and no stringly form. New `STD::PARSE_FLAGS($args)` returns the flags `MAP` directly, failing on any positional arguments, and new `STD::PARSE_POSITIONALS($args)` returns positionals in argv order with no schema. `PARSE_ARGS` returns `MAP<flags: FLAGS, positionals?: POSITIONS>` with `positionals` omitted when empty, so a flags only `MAP<flags: FLAGS>` binds clean. Each schema entry is a scalar field (`STRING`, `BOOL`, `INT`, `FLOAT`) with `?` or `= default` support. Present flags coerce to their target (`BOOL` accepts `true`/`false` spellings, `INT`/`FLOAT` parse their strings); a bare `--key` for a non-`BOOL` target fails naming the flag. Missing flags fill their default, missing required flags fail, unknown flags fail, and absent optional flags without a default stay absent (read them with a typed `GET` default).
- `SWITCH` multi-way branch: `SWITCH [<expr>] { CASE <expr>[, <expr> ...] { <commands> } ... [DEFAULT { <commands> }] }` runs one arm with no fallthrough. With a discriminant, the first `CASE` value strictly equal to it wins (same rule as `==`: numerics compare across `INT`/`FLOAT`, every other cross-type pair is unequal); values evaluate in order and stop at the hit, so later calls never run. With no discriminant, each `CASE` carries its own `BOOL` condition (calls count) and the first true arm wins. A trailing `DEFAULT` runs when nothing matches; with no match and no `DEFAULT`, the switch is a no-op. `BREAK` exits the switch early (an enclosing loop is unaffected); `CONTINUE` continues an enclosing loop; `RETURN` and `EXIT` propagate as usual.
- `WorkspaceFs::file_len($path)` function (Host Rust API only, scripts are unaffected): byte length for size fast-paths, `Some(len)` where the backend can stat and `None` where it cannot (synthetic and mock filesystems), so callers read bytes instead. Missing files error like `metadata`, and the default implementation stats the path, preserving exact native behavior.

### Changed

- [breaking] Scripts are affected: `==`/`!=` are strict (#307): cross-type words compare unequal (`"true" == true` is false) instead of comparing rendered strings, matching `ASSERT_EQ` value equality. Numerics still compare cross-type (`1 == 1.0` is true); ordering on non-numerics still fails.
- [breaking] Scripts are affected: `STD::PARSE_ARGS` is single-arg against `TYPE FLAGS` only: the quoted schema name, MAP and descriptor schemas, and the untyped `BOOL|STRING` return are gone. `TYPE` and `LET` spellings accept one `= literal` default tail per field, so CLI defaults live in the shape.

### Fixed

- Interned type tags key on spelling plus the run's type environment, so one run's alias-dependent shapes (e.g. `MAP<flags: FLAGS>`) never leak into another run that spells them differently. Long-lived hosts (MCP reloads, embedders) resolving the same spelling under different aliases now rebuild instead of reusing the first run's tag.

## [0.41.0-alpha] - 2026-11-17

### Added

- Verbatim script arguments with `STD::ARGV()` (#226): everything after `SCRIPT` is a script arg, never an interpreter flag, so `oxdock [OPTIONS] [--] [SCRIPT] [-- script-args...]` stages the tail per run and `LET $args: LIST<STRING> = ARGV()` reads it script-side. One leading `--` after the script is a separator and dropped, so `--dry-run` after the script stays data instead of enabling dry-run. Dash-leading positionals (`oxdock -- --foo`) read as a stdin script with args (pass dash-named files via `--script`), and `--remote-serve` / `--mcp` keep running alone, failing on any staged script args.
- `STD::PARSE_ARGS($args)` function (pure): tokenizes an argv tail (usually `STD::ARGV()`) with the workspace `lexopt` tokenizer into a fixed `{flags, positionals}` record, so scripts stop hand-rolling prefix, split, and map loops. Long `--key=value` binds the string value and bare long `--key` binds `true`; short `-a` binds `true`, clusters `-abc` bind each letter, and attached short values bind only through `=` (`-k=value`). One `--` entry ends flag parsing and the rest (including a second `--`) lands in `positionals`. Duplicate keys overwrite in order, so the last occurrence wins, and values stay strings for explicit script-side casts.

## [0.40.0-alpha] - 2026-11-17

### Added

- MCP sessions resolve relative `IMPORT`s against the script's directory (#305): the entry file threads through session init and every reload, with or without file watching, so `--mcp` agrees with script mode. Outside-workspace entries probe the entry directory first and keep the workspace-root fallback for staged scripts with no sibling lib.
- Function forward references resolve regardless of definition order: top-level `FUNC` names pre-declare before lowering, so a caller defined before its callee parses like a later one (runtime still executes sequentially, so calls must run after both definitions). Malformed headers and reserved names never hoist, keeping their tailored diagnostics, and nested block scopes hoist per block without leaking outward.

### Changed

- Placeholder key classification is single-sourced: `$` paths, `env:` / `script_env:` names, bare keys, and `MODULE::FUNC(args)` calls classify once in the template owner, and script-engine expansion, override-map expansion, the static gate, and input fingerprinting all route through it. Runtime output is byte-identical; the shared splitter is the only place `.`-separated `$` paths divide.
- `INHERIT_ENV` may follow harvest `IMPORT`s (#305): harvest imports stay prelude (they bind functions and types without executing module bodies, so they neither read nor disturb the inherited environment) instead of tripping the must-appear-first gate the way only host-only `IMPORT`s, which emit no step, used to avoid. Whole-file imports still end the prelude like any other side-effecting command.
- [breaking] Scripts are affected: bare calls in command-argument position evaluate (#305): `LIST_APPEND $segs OUT_SEGMENT()` appends the return value instead of silently appending the source text, matching assignment values, `RUN`-exec items, and statement calls, which already evaluated. Unknown callees fail loud with the unknown-function error; malformed command headers keep their tailored syntax errors (argument resolution defers past lowering), and parenthesized runs still reject embedded line breaks exactly like before. On malformed headers, statement-header keywords (`FUNC`, `LET`, `IF`, `FOR`, `WHILE`, `TYPE`, `IMPORT`, `EXPORT`, `REMOTE`, `WITH_IO`) keep their tailored header diagnostics, while the deferred unknown-callee diagnostic keeps precedence on plain command heads.
- `FUNC` header grammar is single-sourced: one header owner (name, parameter list, return type, body block, trailing gap-trivia) serves the real parse path and forward pre-declaration, so the hoist set validates parameter lists and return types exactly like the main pass and never admits what it rejects.
- [breaking] Scripts are affected: imported functions resolve per importing unit, not per global alias: entries are keyed by defining file plus base name, and every `ALIAS::FUNC` call site (expression calls, template placeholders, `EXPAND`, MCP dispatch and re-export serving) resolves through the calling unit's own alias targets. Independent modules reuse short local aliases without colliding; the old global `duplicate function` rejection for cross-unit reuse is gone. One unit importing one alias from several files stays a programmer error and now fails loud on use with an ambiguity diagnostic instead of silently running first-wins.
- Alias-target matching is single-sourced: one classifier maps every `ALIAS::FUNC` spelling through its unit's targets (global, canonical, unknown, ambiguous), serving static calls, the template gate, runtime dispatch, inline and `EXPAND` placeholder misses, and re-export serving, instead of restating the singleton and ambiguity branches per path.
- Per-unit import walks are single-sourced: one traversal collects both the visible alias set and each alias's defining file keys, replacing the twin `import_aliases` and `outbound_alias_targets` walks.
- Template call-argument grammar is single-sourced in the parser: one classifier (`$` path, string, map, list, scalar, invalid) plus shared var-path, map-key, map-entry, scalar, and depth-limit owners serve var extraction, static inference, and runtime resolution, so a new spelling lands once.
- Top-level import resolution is single-sourced: one resolver with an entry-dir probe and an optional workspace fallback serves runtime expansion, validation, and dry-run previews, replacing the preview-only twin.
- Ambiguity diagnostics agree on every path: a one-unit multi-file alias fails ambiguous only when the name exists in files whose import guards overlap, identically in static calls, inline and file-backed template gates, runtime dispatch, and re-export serving; misses everywhere read unknown.
- Disjoint platform-conditional imports resolve leniently: one-unit aliases over disjoint guards (e.g. `[os:macos]` vs `[not(os:macos)]`) require every target file to export the name and check precisely when signatures unify, falling back to `ANY` otherwise, instead of failing loud. Candidates sort by canonical key and every branch's return infers and unifies (any `ANY` or any divergence widens to `ANY`); signature unification is positional (parameter names never participate), matching call semantics. Template placeholder misses classify through the same `resolve_call` semantics, so `{{ LIB::FOO() }}` with a host-harvest branch or a missing export reports the miss instead of suggesting a `LET` call the expression checker rejects; the static gate, lazy runtime path, and `EXPAND` snapshot render word for word. A file import paired with a disjoint host harvest under one alias resolves leniently and fails unknown on the host platform instead of collapsing to `Canonical` on the file branch.
- Inline-block imports belong to the enclosing scope: `child_bodies` yields direct block bodies alongside child steps, so closure expansion, dry-run previews, harvest merging, and per-unit import walks all see them without a second traversal.
- Function-local imports scope to the invocation, not the unit: executing a function body resolves its own direct imports plus the unit's top-level imports, so a callee never inherits its caller's locals and sibling calls through one alias no longer collide into ambiguity at runtime; the invocation frame pops on return, mirroring the static per-function overlays, and nested function bodies isolate to the unit top-level. A top-level use of a function-local alias now fails unknown in both layers.
- Entry function bodies seed only earlier top-level `LET`s: each entry function observes the bindings declared before its earliest reachable call site (transitively through callers), so calling before a declaration fails statically instead of crashing at runtime with undefined variable; uncalled functions and single-file probes keep the full union.
- [breaking] Scripts are affected: empty `env:` / `script_env:` names bail everywhere: the static gate reports the undeclared-env diagnostic, and both runtime expansions reject with undefined-variable instead of interpolating empty.

### Fixed

- Script-scope `LET` bindings are visible inside entry `FUNC` bodies in every position (#303): `RUN ["docker", "build", "-t", $container_image, "."]` inside `FUNC BUILD(): VOID` no longer fails the pre-pass with `undefined variable`, matching the `ECHO "{{ $var }}"` template form, which already resolved. Entry function bodies now seed the entry's top-level `LET`s beneath their parameters (module functions already seeded their file's), and `{{ }}` variable reads (`$var`, bare keys, nested call-arg refs) check through the same gate as expression reads, so undeclared names fail identically in both forms. Reachable call sites include calls inside top-level `IF`, `FOR`, `WHILE`, `WITH_IO`, and `ISOLATED` blocks, while uncalled nested `FUNC` definitions stay out of the top-level graph.
- The static closure rejects unknown qualified calls into known file aliases (#305): `ALIAS::TYPO` fails validation with `unknown function` instead of passing dry-run and failing only at runtime. The alias set is explicit, so zero-function modules (types-only files) prove their namespace known too.
- Template placeholder misses name the known callee instead of reporting unknown: script functions, stateful hosts, and known file aliases fail with the supported `LET`-binding path, while genuinely unknown names keep the known-functions listing. The wording is shared by the static gate and both runtime paths, so file-backed `EXPAND` templates (invisible to static checking) diagnose identically to inline strings. One `FuncBody` classifier serves both the global and canonical probes (classification runs first, matching re-export serving).
- Template placeholder calls enforce per-unit alias visibility: a known `ALIAS::FUNC` from a sibling unit the importer never imported fails unknown instead of naming the sibling's function with a `LET` hint, and a same-alias collision reports no function under the alias. Runtime tracks executed imports per unit, so zero-function (types-only) imports stay known aliases and module bodies resolve against their own file's imports.
- Dry-run previews resolve like execution for subdirectory scripts: an in-workspace subdirectory importing a root-only file fails the preview instead of silently inheriting the root lib, matching validation and runtime.
- The sibling-leakage gate requires positive membership on every path: every aliased import records its target set (an explicit host branch for host-module harvests that resolve to no file), and resolution requires positive membership, so a unit holding a host-harvest alias can no longer statically reach a sibling unit's same-spelled file function.
- Dead (unsatisfiable-guard) imports no longer pollute the static alias tables: they are skipped like collection and `module_lets` already skip them, so dead aliases read unknown everywhere instead of suggesting a known alias with no function under it.
- Malformed `$` placeholders (`{{ $ }}`, `{{ $a. }}`) fail in the static template gate with an empty-reference diagnostic, matching template call arguments, instead of passing silently when the extractor yields no variables.
- Static inference labels for imported functions name the canonical defining-file key rather than the call-site alias, matching the registry.
- Function-scoped whole-file imports keep their transitive entries: file functions register in the global registry frame instead of the importing scope, so a nested dependency still resolves after the importing function returns and a later top-level re-import under a different alias reaches it without re-executing the cached init.
- Same-named block-local functions keep their own overlays: per-function scopes key by (owner, name, definition line, column), so two blocks defining `HELPER` in one unit never overwrite each other's imports.
- Streaming `env:` lookups trim up front like the static gate and the script-engine expansion, so `{{ env: FOO }}` resolves `FOO` on every layer instead of missing on the padded spelling.
- Unimported qualified calls fail closed on the closure pass: any `ALIAS::FUNC` spelling the matcher reads as global (a sibling unit's alias, a typo'd host) bails unknown instead of passing through `ANY`; bare names, `SCRIPT::`, known hosts, and single-file/probe checkers keep their leniency. The parallel imported-alias set is gone: the target map's key set is the alias set.

## [0.39.0-alpha] - 2026-11-14

### Added

- Unified root setup action: a single `action.yml` at the repo root with a `product` input (`oxdock`, default, or `oxdock-render`). One call installs one product; use two steps to install both. Callers pin `uses: jzombie/rust-oxdock@<tag>` with `with: product: ...` instead of a sub-path.
- Live `release-path` smoke leg: default `release` source against the real network with `version: latest` for both products on the full five-runner matrix, the first in-repo execution of the outer stub fetch. Every other leg pins `source: local` and skips those lines by design.
- `COMMENT` render plugin: `COMMENT::RULE`, `COMMENT::SECTION`, and `COMMENT::BANNER` emit ruled comment blocks at 71 columns counted in Unicode scalars. Title and body are strings; multi-line bodies ride `"""` blocks. `SECTION` aligns body lines with a caller-passed whitespace indent, and `BANNER` appends the `GENERATED by oxdock-render` footer from `$template_dir` (`RENDER_ENGINE::TEMPLATE_DIR`) unless empty. Titles stay single-line; carriage returns and overlong shapes fail.

### Changed

- [pipelines] Stub URLs live once as `stub_url_sh` / `stub_url_ps1` template globals replacing the `installer_cmd_*` globals. Docs, stub headers, and the action render byte-identical output from the single definitions (template sources changed; rendered outputs unchanged).

### Removed

- [breaking] `.github/actions/setup-oxdock` and `.github/actions/setup-oxdock-render`: point `uses:` at the repo root (`./` in-repo, `jzombie/rust-oxdock@<tag>` externally) and select the product with `product: oxdock` (default) or `product: oxdock-render`. `binary-name` now names the selected product's binary (empty means the product default) instead of defaulting to `oxdock`.

### Fixed

- Authenticated stub fetch (#301): the root action's release legs send `Authorization: Bearer $GITHUB_TOKEN` on the stub download (shared-runner IPs burn the anonymous `raw.githubusercontent.com` quota and 403), falling back to anonymous when `GITHUB_TOKEN` is empty (`${GITHUB_TOKEN:+-H ...}` on bash, an empty headers hashtable on pwsh), matching the existing `install.sh` / `install.ps1` guards. External callers set nothing: `github.token` bridges through step `env:` and the piped stub inherits it, whose API and asset downloads already keyed off the same variable.

## [0.38.0-alpha] - 2026-11-14

### Added

- `setup-oxdock-render` composite GitHub action: installs the `oxdock-render` binary so later steps can render docs. Takes `version` (full release tag or `latest`), `binary-name` (default `oxdock-render`), and `source` (`release` downloads the installer for `version`; `local` builds the caller's checkout with cargo so unreleased renderer behavior is testable before any tag exists). Generated from `.oxdock/template/github-actions/`, so CI runs exactly the documented installer commands.
- `oxdock-render` `pre` and `post` hooks: `render.json` accepts a `hooks` object with `pre` and `post` string lists. Pre hooks run before the entry script assembles the child; post hooks run after every target verifies. Either side failing halts the pipeline naming the hook. Each hook executes as its own script file through the pipeline engine, so hooks read the same modules and resolve the same workspace as the entry.
- `oxdock-render --init`: writes a template `render.json` (workspace root scope, empty hooks) into `--root` (else the current directory) and stops. Refuses to overwrite an existing file, naming the file to delete first. The template validates clean under strict config validation.
- JSON with comments across the render pipeline: every JSON file the pipeline reads (`render.json`, `target.json`, values files) accepts `//` line and `/* */` block comments through one shared stripper (`oxdock_core::strip_json_comments`) running before both Rust-side config parsing and DSL `LOAD_JSON`/`PARSE_JSON`, so a commented config renders end to end instead of failing in the lifecycle after passing validation. `//` inside a `"quoted string"` stays data. The `--init` template leads with `hooks` and documents each key inline; `init_template_validates_clean` plus the end-to-end `init_scaffold_renders` pin that the suggested template parses and renders.
- Strict `render.json` validation: unknown top level, `vars`, `lifecycle`, `generated`, and `hooks` keys fail naming the known set; mistyped values name the expected shape. Presence is required only for `scopes` and `global_values`; everything else is optional but type checked when present, so custom lifecycles that skip `vars` or `generated` keep working.
- `oxdock-render` `--help`/`-h` and `--version`/`-V`/`-v`: new `oxdock-render/src/cli.rs` parser with `Options`, `usage()`, `version()`, and `parse_options()`. `--root`, `--config`, `--print-child`, and `--init` keep their shapes; a lone `--` separator is skipped.
- Lowercase `-v` version alias: `oxdock --version`/`-V`/`-v` and `oxdock-render --version`/`-V`/`-v` all print the version and exit. Usage texts name all three spellings.
- `Engine::run_script_file_on` (Host Rust API only, scripts are unaffected): parse and run a script file on a caller built filesystem with the entry file set, so nested `IMPORT` paths resolve against the file's directory like the CLI running a script file. Backs hook execution; the text only `run_script_on` entry point is unchanged.
- `oxdock_fs::env::render` constants: `CONFIG` (`RENDER_CONFIG`), `PRINT_CHILD` (`RENDER_PRINT_CHILD`), and `CHILD` (`OXDOCK_RENDER_CHILD`) replace hardcoded renderer env name literals at every call site. Covered by the `ENV_CONTRACTS.md` plumbing inventory like every other engine owned name.
- `STD::LEN($value)` function (pure): counts elements as an `INT` across `STRING` (Unicode scalars, so `"héllo"` binds 5), `LIST` (elements), and `MAP` (entries); empty values bind 0. The single size builtin: when the proposed `RANGE` value type (#279) lands, it joins this union instead of growing its own length accessor.
- Script `FUNC` optional params: a trailing `$name?: TYPE` may be omitted at call sites and fills with a zero value (`false`, `""`, `0`, `0.0`, `[]`, `{}`) before the body binds, so `IF $flag` works on an omitted `BOOL`. A required param after an optional one fails at definition, and an optional param with no zero value (records with required fields, unions, handles, custom types) fails at definition naming the fix. Arity errors name the range (`expects 1 to 2 argument(s)`); malformed params name the expected `$name: TYPE` shape instead of dumping the whole body.

### Changed

- [breaking] Pipelines are affected: template scope keys are `$global` and `$ctx` (`$docs_global` and `$docs_ctx` are gone; update every `{{ }}` placeholder). `render.json` no longer needs a `vars` map: `global` and `ctx` default, so only `workspace_pkg` (when staging is present) needs declaring. Custom names still work through `vars`, and `oxdock-render --init` writes the minimal config with no `vars` block.
- Removed the `docs-gen` compatibility crate; `oxdock-render` is the only pipeline binary (`cargo run -p docs-gen` becomes `cargo run -p oxdock-render`, and the `docs-gen` publish guard is gone from CI). Generated markers read `GENERATED by oxdock-render`, and the completion line reads `render complete`.
- String words share their buffer: cloning a `STRING` bumps a refcount in `O(1)` like `LIST` and `MAP` instead of copying the bytes. No script-visible change; variable reads and read-only builtins no longer pay a per-read allocation.
- [breaking] Pipelines are affected: the render pipeline fails closed on dead configuration instead of silently ignoring it. A fragment pattern matching no files and a scope holding no `target.json` each fail the run naming the culprit (`scan: ... matched no files`, `render: scope ... holds no target.json`). A `{{ $files.* }}`, `{{ $global.* }}`, or `{{ $ctx.* }}` placeholder with no backing value was already a hard error and stays one. Removed one dead declaration the new glob check surfaced: the `fixture-ast-commands-readme` target's `local` fragments group (its directory never existed).
- [breaking] Scripts are affected: `STD::TEXT_LENGTH` is removed with no alias; use `STD::LEN`, which keeps the exact string semantics (Unicode scalar count) and additionally accepts `LIST` and `MAP`. Callers pass the value straight through (`LEN($pass)`); no other change is needed.
- [breaking] Scripts are affected: relative paths resolve against the ambient working directory in main scripts and imported modules. Module directory anchoring (`effective_cwd`) and cwd reset on module entry are removed; scope save and restore round trip `WorkspaceSelection` instead, and `IMPORT` still resolves against the importing file. Scripts that relied on module relative resolution landing under the module directory now resolve under the ambient cwd. The `IMPORT` reference documents the ambient semantics.
- `oxdock-render` CLI fails closed on unknown input: unknown `--` flags, unknown short clusters, and positional arguments fail with the usage text instead of silently rendering with defaults, so a typo like `--confg` never means run anyway. Missing `--root`/`--config` values (trailing flag or flag followed by another flag) fail naming the missing value instead of swallowing the next flag as the path; `--` terminates option parsing so `-- --init` fails as a positional instead of executing `--init`; `--init` combined with `--config`/`--print-child` fails instead of silently ignoring them.
- CLI runner consolidation (Host Rust API only, scripts are unaffected): `execute_with_result` and `execute_with_shell_runner` funnel through one `run_cli_steps` helper where the CLI module set, types, and entry file meet the lazy snapshot runner. Callers differ only in IO setup and what they do with the output; the net and non net module wiring lives in one place. No behavior change.
- Render pipeline served from memory: the embedded lifecycle files ride in the binary through `EmbeddedFiles` (renamed from `overlay`), and on disk copies shadowing the embedded paths warn naming the stale files instead of silently shadowing. Embedded comparison avoids redundant allocation.

### Fixed

- Static checking of compiled comparisons no longer swaps multi-argument call parameters: `IF HAS_KEY($m, "b") == false` (and any `CALL(...) == ...` shape with mixed member types) used to fail claiming the key for the map parameter, because the RPN type simulation reversed an already ordered argument list. Single-argument calls and same-type arguments passed by luck and masked it.
- Block header conditions name unknown callees: an unresolvable function in an `IF`/`ELSE IF`/`FOR IN`/`WHILE` condition used to miss to the generic `invalid syntax for command IF: IF needs a condition and a block` hint instead of naming the culprit. Classified resolution failures (unknown/ambiguous function or module) now propagate from all four speculative headers, so `IF TEXT_LENGTH($t) == 0` fails naming `TEXT_LENGTH` as the unknown function at the condition. Unclassified shape misses keep the generic hint. Pinned by a parser regression test over all four headers.
- Hook nested relative imports: a hook at `scripts/X.oxfile` doing `IMPORT ["./lanes.oxfile" AS ...]` resolves to `scripts/lanes.oxfile`, not the workspace root. Hooks run via the new file aware entry with a regression test pinning the shape.
- Missing-comma diagnostics in bracket interiors: a forgotten comma between list items, call arguments, or map entries names the missing comma and points at the offending item's line instead of the statement head (previously `unexpected text in list` at the statement start, or `unknown command` naming a map key). Genuine trailing garbage keeps its message but still points at the garbage. A missing comma in a map no longer falls through to block parsing.
- Templates honor `IMPORT` scope for bare calls: `{{ LEN($x) }}` now resolves exactly like a statement-position call, so `IMPORT [STD]` covers both positions. Unimported names fail at parse naming the `IMPORT` fix, ambiguity fails closed, and qualified, variable, env, and escaped keys pass through byte-identical. Previously every bare placeholder call failed at runtime as `undefined script variable`.
- Template qualification covers expression positions: `LET`/`SET`/assignment initializers, `RETURN`, call arguments, list/map literals, and parenthesized args qualify bare placeholder calls exactly like `ECHO` strings, so `LET $s: STRING = 'n: {{ LEN($x) }}'` binds `n: 2` instead of failing at runtime as `undefined script variable 'LEN($x)'`. Inline `Block` bodies keep their own scope frames and are not re-qualified from the outer statement. Pinned by `placeholder_bare_calls_qualify_in_expr_positions`.
- Compound placeholders no longer partially rewrite: `{{ LEN($a) + LEN($b) }}` is not a single call, so the qualifier leaves it untouched instead of rewriting only the first head to `{{ STD::LEN($a) + LEN($b) }}`. The runtime then fails closed on the whole key. Paren scanning tracks both double- and single-quoted strings, so `{{ LEN("a(b") }}` and `{{ LEN('a(b') }}` still qualify.
- Stale dist detection treats unreadable shadowing entries as drift: a directory, unreadable file, or broken symlink shadowing an embedded pipeline path now lists as drifted instead of being silently ignored. A broken symlink has no target for following `metadata` but the link itself shadows the path, so the no-follow probe reports it. `EmbeddedFiles` documents its intentional split (reads/entry kinds serve embedded bytes; metadata/canonicalize delegate to disk because drift detection runs on the raw resolver).
- Pipe-child shadow warnings emit once: the duplicate `warn_on_shadowed_dist` call in the pipe-child path is removed, so each drifted path warns once from the parent pipeline instead of twice across parent and child processes.
- `WithIo`/`AssignCapture` template qualification: boxed inner commands sharing the outer scope frame now qualify bare placeholder calls, so `WITH_IO [stdout=$p] ECHO 'v: {{ LEN($x) }}'` binds `v: 2` instead of failing at runtime as `undefined script variable 'LEN($x)'`. Single-command synthetic bodies (`TIMEOUT 5s <cmd>`, `ISOLATED <cmd>`, `ASYNC <cmd>`, `AssignAsync` wrappers) qualify with the same outer frame via an explicit match; brace-delimited bodies are never re-walked (they already lowered with their own frames and indices, mirroring `Expr::walk_mut` skipping `Expr::Block`). `Step.guards` carry no template text (`Guard::Attr` triples evaluated via `guard_allows`, never expanded), so there is nothing to qualify there. (`WithIoBlock` owns bindings only, no body vector, so there is nothing to visit.)
- `setup-oxdock-render` (and `setup-oxdock`) `source: local` no longer assumes `${{ github.workspace }}/install.oxfile`: local builds install binaries directly into the runner temp dir and append to `GITHUB_PATH` (no oxfile needed; the Unix copy loop skips non-regular files so macOS `.dSYM` directories cannot abort the step), split into Unix (`bash`) and Windows (`pwsh`) legs, resolve the target dir via `${CARGO_TARGET_DIR:-target}`, validate `source` first (before any release download), and fail closed on invalid `source` values.
- `oxdock-render` library no longer forces process-global mutation: new `RunOptions { config, print_child, child_bin }` plus `run_with_options`/`run_with_plugins_and_options` carry options by value with environment fallback. `main.rs` and `render.rs` tests pass options explicitly; all `unsafe { env::set_var }` calls are removed.
- Script parameter resolution is single-sourced: `resolve_script_params` (spellings to tags plus declaration and zero-value checks) and `check_script_param_tags` (tags-only zero check for registry insertion) back `handlers`, `static_check` (both sites), `import` (both sites, now failing fast on zero-less optionals instead of deferring to registry insertion), and `native` (both registry sites).

### Dependencies

- Bump `russh` 0.65.0 → 0.65.1 (#293).
- Bump `ureq` 3.5.0 → 3.5.1 (#294).
- Bump `syn` 3.0.9 → 3.0.10 (#295).
- Bump `flate2` 1.1.10 → 1.1.11 (#296).

## [0.37.0-alpha] - 2026-11-12

### Added

- Multi-line `FUNC` parameter lists: params may span lines with one entry per line, including generics and `|` unions. Newlines ride the shared `gap_nl` helper already used for call args, and a three-way string/token/backend parity proptest pins the agreement. A trailing newline before `)` is allowed; newlines between `)` and `:` are not.

### Fixed

- `--dry-run` runs the shared static validation before printing the closure, so it fails exactly where execution and `--mcp` would instead of reporting a passing preview for a statically invalid script. `finish_run`, `McpSession::init`, and both dry-run paths funnel through one `validate_closure_for_run` helper.

### Changed

- [breaking] Scripts are affected: `FUNC` requires an explicit return type (`FUNC NAME(...): RET`, `ASYNC FUNC NAME(...): HANDLE<T>`). Missing `: TYPE` is a parse error; every `RETURN` checks top-down against the declaration with no inference. Fallthrough and bare `RETURN` are `VOID`-only; non-`VOID` functions must `RETURN` a matching value on every path (#287).
- [breaking] Scripts are affected: bare `HANDLE` is not a declaration type. Every `LET`, parameter, and `FUNC` return names a payload (`HANDLE<T>`) or explicit unknown (`HANDLE<ANY>`, required even where the old bare spelling used to pass); a bare `HANDLE` spelling fails at resolution naming the fix, mirroring the existing bare-`LIST`/`MAP` rejection. `HANDLE<VOID>` marks join-only tasks, and awaiting a `VOID` task for a value is a static error. Host-registered functions keep bare `HANDLE` as the word-kind gate; only script declarations are affected.
- [breaking] Scripts are affected: `ASYNC` tasks publish a value only through an explicit `RETURN`. The single-call/single-import fast path is removed: a body that is one call with no `RETURN` is now a void task yielding `INT` 0 on success (like any other `RETURN`-less body) instead of publishing the call's value. Bodies that relied on the implicit yield must add `RETURN <expr>`; the static checker already required this for typed handles and is unchanged.
- [breaking] Scripts are affected: `TIMEOUT` is transparent in `LET` capture. A `TIMEOUT`-wrapped single command binds exactly what the bare command binds (call `RETURN` value or pipeline value), with the tightest deadline enforced around it; previously it bound captured stdout text. The static checker mirrors this: `capture_yield` peels `TIMEOUT` exactly where the runtime does, so a deadline never changes the checked type.
- [breaking] Scripts are affected: `LET $x: T = <command>` capture now checks the command's yield against `T` (call `RETURN` type, stdout `TEXT` otherwise), mirroring the `AWAIT`-capture rule. Mismatches fail static instead of at runtime coercion.
- [breaking] Scripts are affected: new `VOID` return type for procedures (fallthrough or bare `RETURN` only, unusable as a value) and typed `HANDLE<T>` payloads. Void tasks are `HANDLE<VOID>`, joined by bare `AWAIT` (#287).

## [0.36.0-alpha] - 2026-11-09

### Added

- `oxdock-render`: general-purpose artifact renderer replacing `docs-gen`. Renders any set of targets from templates, fragments, and generated content driven by a render config, with pluggable lifecycle stages and support for custom source plugins and external host modules.
- `SET_EXECUTABLE <path>` command: marks an existing file executable in place (owner `rwx` on Unix via shared `EXECUTABLE_MODE`, bit no-op elsewhere; a missing path fails on every platform). `INSTALL` shares the mode but keeps its atomic stage-and-rename path.
- Single-bracket multi-name `IMPORT` harvests: `IMPORT [TYPE A, TYPE B FROM "f"]`, `IMPORT [FUNC FOO, FUNC BAR FROM "f"]`, and mixed `IMPORT [TYPE PERSON, FUNC FOO FROM "f"]` combine in one bracket, file or host alike. A bare multi-name (`IMPORT [FOO, BAR FROM "f"]`) fails fast naming the explicit-kinds fix, since bare words in single brackets always read as modules.
- Namespaced file-import types: whole-file `IMPORT ["f" AS C]` exposes types qualified-only (`C::TYPE`, nothing bare leaks), bare `IMPORT [TYPE T FROM "f"]` harvests stay global collision-checked, and same-named types in different files coexist via per-file closure validation plus call-time owner merge. Files are self-sufficient: a file's own `TYPE` harvests resolve before its bodies validate and run, so importers never repeat entry imports.
- `APPEND_LINE <path> <contents>`: appends contents plus exactly one trailing LF newline, so scripts stop hand-placing `"\n"` terminators (workflow `GITHUB_OUTPUT` appends, installer PATH publishes). Contents are required: unlike `APPEND` there is no stdin form, a line is a complete value, not a stream.
- Multi-binary releases: `workspace.metadata.oxdock release_bins` in the root `Cargo.toml` names the release products (currently `oxdock` and `oxdock-render`); the workflow resolves them in-DSL from the manifest (`bins:` overrides for one-offs) and builds, archives, and attaches one `<product>-<target>.tar.gz` per product per platform, each holding all of that package's binaries so sidecars like `oxdock-render-child` ride with their primary. Empty product lists with binaries on fail naming the fix instead of guessing. Installers follow the product (`OXDOCK_PRODUCT` selects the asset and default stem) and place any tarball subset by name (`OXDOCK_BINS`, default all; unknown names fail listing members); only the `oxdock` product runs the `--version` CI gate, other products place and publish `PATH` with no version check.
- Multi-line generic type shapes: a `<...>` shape in a type-carrying statement (`TYPE`/`LET`/`FOR`) may span lines; a newline inside an unclosed bracket rides into the statement instead of ending it, and the shape canonicalizes exactly like its single-line spelling. Only a joint `<` after an uppercase word opens (never `<=`, never `$VAR<`), so spaced comparisons keep ending the statement as before.
- Multi-line `EXPORT` name lists: `EXPORT [...]`, `EXPORT TYPE [...]`, `EXPORT FUNC [...]`, and mixed `EXPORT [TYPE A, FUNC B, ...]` may all span lines; entries trim surrounding newlines exactly like single-line lists, and a trailing comma leaves an empty final entry that carries no name instead of failing.
- Render per-target `base`: a target in `target.json` may declare `"base"` (a wsroot-relative directory); relative template, values, fragment patterns, and out then resolve under it instead of repeating the shared prefix, and no `base` keeps the old wsroot-relative behavior exactly. Wsroot-anchored paths (`.oxdock/...`, `/...`) stay as-is so shared fragments keep working. A `base` that is not a directory fails the render naming the target, the base, and what was found there.
- Installer runs non-interpreter products through an ephemeral `oxdock` engine: installing e.g. `oxdock-render` downloads and verifies the interpreter tarball beside the product tarball, unpacks it to scratch, and executes the installer with it. The interpreter is never placed; only the product members land, and the CI tail proof binary follows the product (fresh install for `oxdock`, ephemeral engine otherwise). A smoke leg now installs `oxdock-render` end to end asserting both binaries land, the interpreter does not, and the directory reaches `GITHUB_PATH`.
- Module-call variable isolation for file imports (#115): a module-owned function sees only its own bindings plus its module's store, never the importer's `LET`s. Same-named mutations land in the module store, caller intact; `LIST_APPEND` from a function targets the module-global list. Eight regression tests pin every channel (arguments in, `RETURN` out, nested imports keep working).

### Changed

- `IMPORT` reference teaches single brackets only (one import per file preferred).
- [breaking] Release pipeline callers name products with `bins:` (or the workspace metadata list): the single-product `binary:` input is gone, with no fallback. Update one-line callers from `binary: mytool` to `bins: mytool`.
- File writes document the line-ending contract: `WRITE`/`APPEND`/`APPEND_LINE` state that bytes land exactly as given with no line-ending translation on any platform (LF stays LF, even on Windows; `APPEND` adds no terminator, `APPEND_LINE` adds exactly one LF). `APPEND`'s no-terminator behavior is pinned by an explicit test, and existing manual-`"\n"` append sites migrate to `APPEND_LINE`.
- [breaking] The session seed no longer synthesizes `CARGO_TARGET_DIR`: unset hosts leave it absent and `cargo` defaults to `./target` under the child cwd. Route it explicitly per run (`ENV`/`INHERIT_ENV`); every CI leg already does. `ENV_CONTRACTS.md` regenerates without the row.

### Dependencies

- Bump `rmcp` / `rmcp-macros` 3.8.0 → 3.9.0 (RUSTSEC-2026-0462).

## [0.35.0-alpha] - 2026-11-05

### Fixed

- Miri isolation abort in archive packing: `ARCHIVE` no longer stats the host for header lengths and modes. A new `archive_member_stat` query answers from synthetic filesystem state under Miri (exact lengths, conventional default modes), so the full archive suite interprets cleanly instead of aborting on `open`.

### Added

- `ASSERT_NE <actual> <expected>` and `ASSERT_NE --hash <sha256> <actual>`: strict-inequality assertion, the mirror of `ASSERT_EQ` including its digest form (typed comparison, no coercion; differing values or digests pass, equality aborts showing expected vs actual). Values, `stdout`, and `PIPE` targets behave like the equality form; `stderr` stays unsupported.

### Changed

- `run_steps` is now lazy: `oxdock_core::run_steps(build_context, steps, io)` executes with the CLI default (a lazily-created snapshot; reads of existing workspace files fall through to the build context while directory listings stay snapshot-scoped). Running directly against a given root with no snapshot is `run_steps_without_snapshot`, as a free function and as `Engine::run_steps_without_snapshot` (the previous `Engine::run_steps` name); the lazy engine entry point is `Engine::run_steps`. The `oxdock` facade re-exports both names. Existing callers pinning on-disk state keep exact behavior under the explicit name.
- Template `{{ }}` expansion is now strict: missing `$var`, bare keys, empty placeholders, and unknown `MODULE::FUNC` calls are hard errors naming what was missing, never silent empties. The one exception is absent environment reads: an `env:` miss reads empty, with declaration enforced by the static gate before any step runs (undeclared `env:` names fail statically, so a runtime miss is always a declared name the host did not bridge). Namespaced calls (`STD::F(...)`) work directly in `IF` conditions and `{{ }}` placeholders resolve through the same registry.

### Dependencies

- Bump `syn` 3.0.6 → 3.0.9 (#280).
- Bump `signal-hook` 0.3.18 → 0.4.6 (#281; workspace requirement `0.3` → `0.4`, no code changes).

## [0.34.0-alpha] - 2026-11-03

### Added

- External script imports: files load as modules via `IMPORT ["lib.oxdock" AS LIB]` (whole-file namespace) or selective harvests (`IMPORT [FOO FROM "lib.oxdock"]`, `IMPORT [TYPE T, FUNC F FROM "lib.oxdock"]`, grouped `IMPORT [[A FROM "x"], [B FROM "y"]]`). Only `EXPORT`ed `FUNC`s and `EXPORT TYPE`d aliases cross the boundary; host library types harvest with a bare module (`IMPORT [TYPE T FROM STD]`).
- `STD::IS_MAIN() -> BOOL`: true at entry top level and inside entry-owned functions, false inside module-owned functions and module init bodies. Lets a library double as a runnable demo (`IF IS_MAIN()`).
- `STD::INTERPRETER() -> STRING`: path of the running interpreter binary, so one script can reinvoke the engine on another script (`RUN [$exe, "other.oxdock"]`). Unsupported under Miri isolation.

### Changed

- Explicit absent-defaults for `BOOL` flags: the strict `BOOL(text)` converter joins the `INT`/`FLOAT` family (case-insensitive spellings, `Bool` passthrough, empty and garbage fail — coercion itself never changed, empty always failed), and `BOOL_OR(text, default)` substitutes a stated default for blank input so each flag site declares its own absent polarity (`BOOL_OR("{{ env:RELEASE_DRY_RUN }}", true)` stays dry-run when unbridged). The branch briefly coerced empty to `false` for totality and reverted it: an implicit `false` fails open on negative-polarity gates. `gha-rust-release.oxfile` branches on `IF !$dry` / `IF !$bins` with fail-closed defaults, and the `IF $x == "false"` string-compare shape is retired.

### Dependencies

- Bump `pulldown-cmark` 0.13.5 → 0.13.6 (RUSTSEC-2026-0433).

## [0.33.0-alpha] - 2026-11-01

### Added

- `SSH_GENERATE_PASSWORD()` (SSH plugin): mint a random server password (256-bit OS-RNG key material, 64 hex chars) for scripts that serve. Committed scripts carry no usable credential: mint at runtime, hand the value to both sides, drop it after. Pure, so it runs anywhere a STRING binds, including `SSH_SERVE` option maps. The same mint backs the new `oxdock_ssh_plugin::generate_password()` Rust helper used by the integration suite.
- Unified token layer (`oxdock-parser::tok`): two context-free lexers emit one `Tok` stream.
  `lex_str` serves string sources, `lex_tokens` serves braced-macro `TokenStream`.
  Both record gap adjacency and literal newlines but never decide statement boundaries;
  those stay parser grammar state. String semantics are single-sourced (the macro
  frontend fuses span-adjacent shredded literals back to source spelling, then runs
  the same scanner; degenerate `quote!` spans take the spaced reading). The punct set
  mirrors `rustc` splitting so both frontends emit identical streams, proven by
  `assert_both` tests. The pest grammar, its pair-walking backend, and the
  `LANGUAGE_SPEC` export are retired: this backend is now the single parser behind
  every entry point.
- Unified parser backend (`oxdock-parser::parser`): `Tok` → `Step` for generic commands.
  Grammar-state statement splitting, full guard parsing, `LET`/`SET`/`RETURN` with the
  complete expression tiers, static calls (`INSPECT`, resolved `MOD::NAME`, statement
  calls), RUN-exec form, and instruction exactness (gap-spanning `KEY=value` assignments
  with boundary splitting, `$`/`env:` expression extension, quote-accurate group splices,
  templates). Single-command wrappers (`WITH_IO` bindings with tty checks, `TIMEOUT`
  static/dynamic durations, `ISOLATED` with inherit rewrite, `ASYNC` with `WITH_IO`
  scan), io-blocks with scope markers and guard folding, `AWAIT`/`CANCEL` statements,
  and multi-element statements (structural pairs end mid-line, trailing elements loop
  on). Block statements with directives (`IF`/`ELSE` chains with cross-newline holds,
  `FOR`/`WHILE`/`FUNC` with pushed scopes, `REMOTE` with target/binding/containment
  checks, `TYPE` aliases, `IMPORT`/`EXPORT` frame directives, guard blocks with
  top-level scope marking and the nested quirk, whole-script post-pass). Comments ride
  as markers with statement/gap/arg-position rules; the splitter holds `WITH_IO`/`ELSE`
  waits with `/*` depth tracking. Lowering runs through promoted shared constructors;
  call resolution (`resolve.rs`), instruction tokens (`InsToken`, ENV/EXPAND cores),
  wrapper validators, and REMOTE/export validators are extracted and shared verbatim
  (`LowerCtx` delegates, behavior unchanged). Differential tests prove string- and
  token-frontend agreement per script under one module table (the backend oracle replays
  through the string lexer, so it proves rebuild-stability rather than lexer
  independence). Pinned string-only exclusions: raw-`"` blocks, unquoted backslash
  escapes (args keep them; expressions reject them), lifetime-like quotes.
- Multi-line `"""` string literals (#155): triple-quoted blocks span source lines for prompts, configs, and templates. A newline after the opening delimiter strips once, shared indentation dedents to the closing delimiter baseline, and the newline before a lone closing delimiter strips once. Single and double quotes need no escaping, `\"\"\"` embeds a delimiter, and escapes plus `{{ }}` resolve at runtime like double-quoted strings. CRLF normalizes to LF during lowering, unterminated blocks fail at the opening line, and multi-line values render back as blocks so `Display` reparses exactly. Usable everywhere single-line strings are: arguments, `LET` expressions, list/map literals, comparisons, `RUN` exec args, assignments, and guard values.
- Braced macro scripts (`oxdock!`, `oxdock_embed!`) support blocks: contiguous string literals fuse back to their source spelling (span-proven, so the string grammar reads one block), wrapper continuations (`ASYNC`, `TIMEOUT` durations) stay glued, and guard brackets rebuild without invented spacing (the atomic grammar context skips none). Real-macro corpus suite (`oxdock_macro_corpus`) covers the language through actual `oxdock!` expansion with macro→string round-trip assertions on every case, including `REMOTE` on the mock transport.
- String/macro parity fuzzing: the generator emits quoting, blocks,
  scalar/list/map/inspect/call expressions, math/logic shapes over
  `Add`/`Eq`/`And`, inline blocks, recursive bodies to depth 2, and
  multi-step scripts, asserting string/token-frontend agreement under
  one module table on every case.
  - Scope, stated plainly: this proves rebuild-stability plus frontend
    agreement, not lexer independence (the backend oracle replays
    through the string lexer) and not fold-value proof (a math source
    shape matches its lowering image by shape, with no value check).
  - Inventory gates stay exhaustive: new `StepKind`/`Expr` variants fail
    until classified; every `true` must be hit by its generator,
    generators must emit only claimed shapes, every `false` needs a
    witness proving it unroundtrippable. Deterministic per-variant
    samples included. Blocks holding raw `"` stay string-pathway-only
    (no token stream can carry them) with the divergence pinned by test.

### Fixed

- Runtime failures name the failing statement's source position (`step N, line L, col C`) instead of an index alone: every parsed step carries its statement's start coordinates (stamped at lower time on all paths, preserved through macro expansion), and the dispatch loop wraps each step's error once, so nested bodies chain outer and inner positions. Coordinates are provenance (never rendered by `Display`, never compared by content equality), and `Tok` carries the underlying token positions with the same rules.
- Braced `TokenStream` parsing returns full `ParsedScript` metadata: new `parse_braced_tokens_with_exports` and `parse_braced_tokens_with_modules_and_exports` carry `EXPORT` names and `#` doc blocks for top-level `FUNC`s (`func_docs`), mirroring the string entry points for future MCP hosts reading braced input. The plain `parse_braced_tokens*` variants keep their signatures and delegate. The rebuild also starts a fresh line at each `#` opening on a later source line, so contiguous doc blocks stay one-comment-per-line instead of gluing into a single summary.
- Macro text rebuild keeps guard and shell text glued: guard idents (even command-named values like `LS`, and keys after `env:`) never split across lines inside brackets, and glued dashes in `RUN` shell text (`W-XYZ`) keep no invented space (the flag-spacing heuristic now applies only when spans carry no adjacency signal). Both shapes previously rebuilt into text the parser rejects or reads differently.
- Chained comparisons fail loudly (`$a < $b < $c` names the chaining with parenthesization help) instead of stranding text for a confusing downstream error; `$a < $b == $c` still parses as equality over ordering.

- Macro emitter preserves argument quoting flags (dropping them changed runtime typing: unquoted `200` in `ASSERT_EQ` position converts to `INT`).
- Display rendering adds no escape layers: recognized escapes pass through verbatim, so render cycles stay parse-stable on both pathways.
- Single-command `TIMEOUT`/`ISOLATED` Display uses block form for guarded bodies instead of silently dropping inner guards (the single form has no guard slot).
- `Compare` Display parenthesizes like `Arithmetic`/`Logical`, so nested comparisons round-trip (`(a == b) == c` parses; `a == b == c` does not).
- Token rebuild splits a new statement keyword, `$`-led mutate statement, or leading guard opening on a later source line (bare commands no longer swallow the next step's guard; complete single-form wrappers no longer glue to the next step), with degenerate-span fallback preserving `quote!` behavior.
- Assignment keys admit `:` (`ENV a:b=c` round-trips).

### Changed

- `HASH_SHA256` and `CWD` are STD builtins returning `STRING`, no longer
  statement commands: `LET $digest: STRING = HASH_SHA256("payload.txt")`
  and `LET $c: STRING = CWD()` replace the bare forms. The builtins
  return bare values with no trailing newline (the command forms printed
  `<hex>\n` / `<path>\n`, polluting every capture), combine in
  expressions and RPN, and read through the same workspace guards;
  `CWD()` keeps the snapshot-pending sentinel rule. Removed:
  `Command::Cwd`, `Command::HashSha256`, `StepKind::Cwd`,
  `StepKind::HashSha256`, and their dispatch arms. `ASSERT_EQ --hash`
  is unaffected (it hashes the actual's bytes itself).
- Parser cutover: `parse_script` and friends lower through the token backend. Error kinds are preserved verbatim (`UnknownCommand`/`InvalidSyntax`/`Validation` flow through from lowering); syntax errors report statement granularity (whole first line with source text and caret, lexer-exact positions for unbalanced groups) instead of sub-statement columns. Removed: `src/dsl.pest`, the pest lexer/backend, `LANGUAGE_SPEC`, and the `pest`/`pest_derive`/`pest_meta` dependencies.
- Installer success report is one summary block naming the configured stem (`installed <name> <version> to <dir>`, with indented `binary:` and PATH lines) instead of two flat `ECHO` lines.
- Gapped `#` in macro input is a comment, never interpolation: `#var`
  still interpolates, but `# comment` now reads as a DSL comment
  (mirroring string scripts), where it previously interpolated. Real
  compiler spans only; synthetic `quote!` streams keep the greedy
  reading.

### Security

- MCP tool descriptions come verbatim from script `#` docs (`func_docs` preferred over `FuncMeta`). Only serve scripts you trust over `--mcp`: a script author controls the descriptions an MCP client shows its model. Descriptions are served with no sanitization (filtering cannot make untrusted provider text safe to show a model), so the trust boundary is which scripts you serve.

## [0.32.3-alpha] - 2026-10-29

### Fixed

- Unix version pinning actually pins: the documented `VERSION=vX curl ... | bash` silently dropped the pin (POSIX binds the assignment prefix to `curl`, never crossing the pipe to the receiving `bash`), so pinned installs fetched newest-always. The README and the `install.sh` header now show the subshell form `(export VERSION=vX; curl ... | bash)`, verified to deliver the variable across the pipe.

### Changed

- Installer one-liners are single-sourced (#255): the full Unix and Windows commands live once as `installer_cmd_sh` / `installer_cmd_ps1` globals, rendered into the README stanzas (restored, behind collapsible sections), the stub headers, and the `setup-oxdock` action. `action.yml` itself is now generated by `docs-gen` from `.oxdock/template/github-actions/`, so CI runs exactly the documented commands and `docs-fresh` fails any drift between them.
- `EXPAND` reference documents the placeholder call contract: arguments check against the registered signature (wrong arity or mistyped values fail at the call) and unknown names fail listing the known functions, matching the engine's strict expansion behavior.

## [0.32.2-alpha] - 2026-10-29

### Fixed

- `install.ps1` handoff runs fully in memory: the verified cached stub compiles to a scriptblock instead of executing as a script file, so the stock one-liner installs on vanilla Windows (Restricted execution policy) with no bypass step and no session mutation. Native binary and `tar.exe` invocations were never subject to script policy.
- Install smoke proves the no-bypass path: the Windows pipe leg narrows its own process to Restricted before running the loopback `irm|iex` stub, so the vanilla-client failure class runs green in CI before any release ships it.

## [0.32.1-alpha] - 2026-10-29

### Changed

- CI engine pins unify on `v0.32.0-alpha` (`rust-checks`, `install-smoke`, `miri-nightly`, `settings`): pinned engines now provide the 0.32.0-alpha vocabulary, so no leg depends on a predating fallback. `source: local` stays where legs prove branch behavior.

### Dependencies

- Bump transitive `crypto-bigint` 0.7.8 → 0.7.10 (0.7.8 yanked; pulls `ctutils` 0.4.5 → 0.4.7).

## [0.32.0-alpha] - 2026-10-29

### Added

- `WITH_IO [tty]` terminal binding for `RUN` steps: the bare `tty` flag spawns the child under a pseudo-terminal on the shared `oxdock-pty` pump (no new top-level keyword), sized from the host terminal when it names none (24x80 fallback off-terminal) with `rows = <int>` / `cols = <int>` per-side overrides. Unnamed sides track the host window live while the step runs (SIGWINCH on Unix, polled on Windows); explicit sides stay pinned. The master carries interleaved stdout and stderr as one stream routed exclusively to `stdout` (step capture or `stdout = $p`); `stderr` bindings alongside `tty` and `tty` outside `RUN` are lowering errors, `tty = $x` and unknown tty-adjacent keys fail at parse, and geometry without `tty` is rejected. `stdin = $p` feeds the master while bare `[tty]` without a terminal stdin leaves stdin closed; on Windows the pump expands lone-`LF` input to `CRLF` for console line submission, so portable scripts need no per-platform line endings; input EOF ends with a newline-led EOT nudge only when a partial line is still pending, so no phantom empty line ever reaches the output. Expect pty translation in assertions (`\n` arrives as `\r\n`, prompts echo input); pty-backed descriptors never promote to OS kernel pipes.
- `STD::PATH_JOIN($dir, $name)` function: join a directory and a file name with the host-native separator (`\` on Windows, `/` elsewhere). Both inputs admit `STRING` or `PATH`; the result is a `STRING` with no filesystem access. `install.oxfile` places through it, replacing the hand-rolled `[family:windows]` filename override.
- New `oxdock-pty` crate: shared pseudo-terminal pump (spawn under a pty, pump pipes through the master, apply resizes, drain to quiescence) with no run-model dependencies. The SSH plugin's terminal bridge is now a thin adapter over it; behavior is unchanged.
- Bare `WITH_IO [tty]` steps hear host keys when stdin is a real terminal: the pump feeds console bytes into the master under host raw mode (no echo, cooking, signals, or flow control; restored on step end), with a cancellable reader per platform (Unix poll tick, Windows `CancelIoEx`) so teardown never strands on a parked read. Bytes cross unmodified and the child pty owns signal generation, matching Docker/SSH conduit behavior; bind a step `TIMEOUT` for a guaranteed exit since host Ctrl-C now reaches the child instead of cancelling the step. Piped, redirected, and Miri stdin keep the closed behavior; script-pipe input (`stdin = $p`) is unchanged.
- Single `BOOL` spelling for the whole runtime: case-insensitive `true`/`false`/`yes`/`no`/`on`/`off` plus `1`/`0` (surrounding whitespace trimmed). `STRING` → `BOOL` coercion and the `INHERIT_STDOUT` flag checks share one parser, replacing the piecemeal per-site rules. `INT` `1`/`0` coerce to `BOOL` as well; anything else stays a `TypeMismatch`.

### Changed

- Default features now enable every CLI module (`net`, `ssh`, `markdown`, `mcp`): `cargo install oxdock` and the release downloads carry the same 1:1 module surface, so no `--features` flags are needed for `SSH_*`, `MARKDOWN_*`, or `--mcp`. The feature names are unchanged and still gate the minimal builds: `--no-default-features` drops all four modules (still covered by the CI matrix legs).
- `setup-oxdock` collapses into the installer stubs (#245): the release path is one piped stub call per OS with inputs crossing on `env:`, no version math, renames, or `GITHUB_ENV` writes in the action (`post-install.oxfile` is deleted). The stubs resolve `latest` themselves (including the literal string) and pass names through untouched; `install.oxfile` owns the install name (`OXDOCK_BINARY_NAME`, `.exe` appended on Windows), the `OXDOCK_SKIP_DOWNLOAD=1` local-build tail, and the nested CI gate (a `v`-tagged bridge trims to the expectation, otherwise derived from the placed binary; assert plus `GITHUB_PATH`/`GITHUB_ENV` appends fire together or not at all). The fresh binary re-runs the same file for smoke before its directory lands on `PATH`. New `isolated` leg (blanked CI routing proves the installer stays silent off-runner, plus a `WITH_IO [tty]` prompt stanza answering the destination prompt on every runner, ConPTY included) and `prebuilt` leg (unpack the staged tarball, install an override binary with a tagged expectation) cover the tail limbs on all five runners; every leg now routes `GITHUB_PATH`/`GITHUB_ENV`.
- `source: local` is the CI bootstrap until `v0.32.0-alpha` ships the new bundle (currently pinned `v0.29.0-alpha` bundles predate the tail and publish no `PATH`).
- `install.ps1` exports `OXDOCK_INTERACTIVE=1` on interactive consoles (`UserInteractive` without input redirection), matching the shell stub's `[ -t 0 ]` probe: Windows installs under ConPTY now confirm the destination through the `PROMPT` branch instead of silently taking the default.
- Session seed mirrors host `LANG`/`LC_ALL` (unix): terminal children inherit the host locale with no declaration, so full-screen apps measure glyphs correctly.

### Fixed

- `TIMEOUT` scopes join only the background tasks their own body spawns: a worker the body leaves running gets up to the deadline, then the scope stops it; pre-existing tasks keep running past the scope instead of holding it open to its deadline (which hung the install-smoke prompt stanza for the full 300s after the install had already succeeded).
- Concurrent `ECHO` lines no longer interleave mid-line: the message and its newline emit in one write instead of two formatting writes that re-locked the shared parent separately, so parallel tasks keep atomic lines.
- Misplaced `INHERIT_ENV` now fails at the offending line instead of end of file.
- Guard blocks cover nested bodies: a variable declared under a guard reads cleanly inside loop, branch, and inline-block bodies instead of failing with `not guaranteed to be defined`.

### Dependencies

- Bump `line-ending` 1.5.1 → 1.6.0.
- Bump `pulldown-cmark` 0.13.4 → 0.13.5 (RUSTSEC-2026-0414).
- Add `signal-hook` 0.3.18 (Unix `SIGWINCH` tracking for the `oxdock-pty` resize watcher; pulls transitive `signal-hook-registry` 1.4.8).
- `windows-sys` gains the `Win32_System_Console` feature (console sizing for `oxdock-pty` on Windows).
- Bump `russh` 0.64.1 → 0.65.0 (#257).
- Bump `rmcp` / `rmcp-macros` 3.6.0 → 3.8.0 (lockfile only; supersedes the 3.7.0 bump in #259).
- Bump `pest` / `pest_meta` 2.9.4 → 2.9.5 (#258; new transitive `pest_stack_guard` 1.0.0; `pest_derive` / `pest_generator` stay 2.9.4).
- Bump `ureq` 3.4.2 → 3.5.0 (`ureq-proto` 0.6.4 → 0.6.5) (#256).
- Bump `sha2` 0.11.0 → 0.11.1 (#260).
- Migrate remaining dependents to transitive `windows-sys` 0.61.2 (via the `pest`, `russh`, and `ureq` updates; `ring` still pins 0.52.0).

## [0.31.0-alpha] - 2026-10-25

### Added

- MCP server hosting for exported script functions (#153): `oxdock --mcp script.oxdock` serves top-level `EXPORT`ed `FUNC`s as MCP tools over stdio (rmcp, JSON-RPC). The new `oxdock-mcp` crate owns the reactor and tool table; `--mcp` is behind a `mcp` cargo feature (off by default, on with `--all-features`). Full module `EXPORT` stays deferred to #115: only single-file top-level `EXPORT FOO` / `EXPORT [FOO, BAR]` with unknown-name and duplicate validation.
- JSON projection for exported signatures: `STRING/INT/FLOAT/BOOL/LIST/MAP` plus shaped containers project to tool schemas; opaque handles (`PIPE/HANDLE/DURATION/PATH/SEMAPHORE/PERMIT`, custom types) fail fast before serving. Bare primitives are wrapped as `{"result": value}` with a matching `outputSchema`.
- Hot reload for the MCP server: the script file is re-read on change and swapped atomically, so edits take effect on the next call with no restart. Broken edits keep serving the previous generation and record the failure instead of swapping. Successful reloads emit `notifications/tools/list_changed` (advertised via the tools `listChanged` capability) so clients re-fetch instead of showing a frozen list.
- Synthesized `MCP_STATUS` tool on every MCP server: reports load generation (starts at 1, +1 per successful reload), tool list, script SHA-256, load time, and the last reload outcome. `EXPORT MCP_STATUS` is reserved and rejected.
- Live-streamed tool output: default-routed stdout/stderr flow to the MCP client while the call runs. Clients sending a progress token get progress notifications (chunk text in `message`, byte count as progress); without a token, chunks arrive as `notifications/message` log records. Streams stay attributed and ordered; the final result carries the return value.
- Script-driven background tasks for MCP tools: wrap slow steps in an `ASYNC` block and `RETURN` the task `HANDLE`, which crosses the wire as `{"task_id": N}`; the call returns immediately while the worker keeps running. The new `STD::TASK_POLL($task)` builtin reports a typed record: always-present `state` (`"running"`/`"finished"`), `ok`, `stdout_tail`, `stderr_tail`, `truncated_bytes`, plus `exit_code` once finished, `result` on clean finish, and `error` on failed finish. `TASK_POLL` never consumes, so repeated polls and a later `AWAIT` all work; polling after `AWAIT` fails like double-await, and unknown ids fail loudly. Per-task tails are capped at 64 KiB per stream with head-drop counting, retained finished tasks are capped at 128 per session with oldest-first eviction, and spawning past 64 live tasks fails loudly with the cap named. `CANCEL`/`AWAIT` keep working on in-script handles unchanged.
- Qualified `EXPORT` of host functions (#153): `EXPORT [STD::TEXT_JOIN]` serves registry functions with no script wrapper; registry summaries and docs carry over as tool descriptions. Bare names still resolve to script `FUNC`s; unknown members and modules fail at parse, opaque signatures fail fast at serve.
- `STD::VERSION()` reports the running engine version as a `STRING` (workspace version baked in at compile time), so scripts and agents can read the build they run on; servable to MCP clients through qualified `EXPORT [STD::VERSION]`.

### Dependencies

- Bump `ctutils` 0.4.2 → 0.4.5 (RUSTSEC-2026-0385).
- Bump `tokio` 1.53.2 → 1.54.1 (RUSTSEC-2026-0386).
- Bump `libc` 0.2.190 → 0.2.191 (#237).
- Bump `pest` / `pest_derive` / `pest_generator` / `pest_meta` 2.9.3 → 2.9.4 (#238, #240, #241).
- Bump `proptest` 1.11.0 → 1.12.0 (#239).
- Update transitive `getrandom` 0.3.4 → 0.4.3 (`tempfile` dep; drops the 0.3 series from the lockfile).
- Bump transitive `crypto-bigint` 0.7.5 → 0.7.8 (RUSTSEC-2026-0387).

## [0.30.0-alpha] - 2026-10-21

### Added

- Binary-safe `SSH_RUN` for non-interactive remote execution: no init handshake, no output translation, split stderr, exit code reporting, plus `SSH_SEND_EXIT_STATUS` and per-session `exit_status` on `SSH_CONNECT` (#223).
- `SSH_SERVE idle_timeout` option: inactivity deadline for sessions (default 300s, zero disables) (#223).
- Instance-scoped pump-worker telemetry: `CancelHub` counts its own guarded workers, staged per run through `ExecIo` and inherited across task forks, so leak assertions stay hermetic under parallel harnesses with no process-global gauge.

### Changed

- Event-driven pump core shared by SSH and NET: `CancelHub` (sequence-guarded condvar) replaces tick/backstop polling; supervisors drain queues before every wait, workers send-then-poke, pipe cancellation arrives as EOF. `ChildCtl` and the readiness tick machinery are removed.
- Detached pump workers: supervisors never join pump threads, so a worker parked in an uninterruptible read (an orphaned grandchild holding stdio past every kill) cannot strand cancellation; the parked worker drains when its pipes sever, bounding the leak by the orphan's life instead of the session's.
- `PROMPT` interactivity is context-aware: a `WITH_IO [stdin=...]` redirect takes the non-interactive path (default binds, else bail) even when the host owns a TTY, and the terminal check is injectable through `ProcessManager::stdin_is_terminal` so tests stay hermetic.

### Fixed

- ConPTY DSR handshake (`ESC[6n`) is consumed locally and answered in-process, never forwarded to the client.
- SSH sessions open cleared (`ESC[2J ESC[H`).
- Auth rejection padded (100ms) against user enumeration.
- `cmd /c` argv forwarding for exec sessions: single-element forwarding with no interpolation mangling.
- Doc and fixture `PROMPT` fences no longer block on an ambient terminal: the `ast_commands` prompt case and the `command_reference` prompt example redirect stdin through a pipe.
- Background (`ASYNC`) teardown no longer stalls: killing a background step now takes its whole process tree with it, so orphaned grandchildren holding the output pipes open can no longer delay `AWAIT`/`CANCEL`/step completion (the intermittent ~30s `background_killed_when_unrelated_step_fails` stall on macOS CI).
- On Unix, the process group is swept once after the leader is reaped, catching any straggler forked during the kill.
- On Windows, spawn trees are assigned to a Job Object at spawn time and killed by terminating the job, replacing the `taskkill /T` + `OpenProcess` fallback and its own enumeration race.
- Dropping an abandoned `ASYNC` handle kills the tree the same way.

### Dependencies

- Bump `cache-manager` 0.5.0 → 0.6.0 (#228).
- Bump `indoc` 2.0.7 → 2.0.8 (#227).
- Bump `pest_derive` 2.9.2 → 2.9.3 (#230).
- Bump `pest_meta` 2.9.2 → 2.9.3 (#229).
- Bump `serde_json` 1.0.151 → 1.0.154 (#231).
- Bump `rustls-webpki` 0.103.15 → 0.103.16 (RUSTSEC-2026-0382).
- Bump `webpki-roots` 1.0.9 → 1.0.10 (RUSTSEC-2026-0381).

## [0.29.0-alpha] - 2026-10-15

### Added

- `ISOLATED { ... }` block (#220): runs steps with a scrubbed script environment. Children see only names the block re-adds through its leading `INHERIT_ENV`, resolved against the outer scope, never the host; absent names stay absent silently. Blocks nest (each level snapshots the already-scrubbed parent, so narrowing is monotonic), combine with `ASYNC` and `FUNC`, and restore on exit. New `StepKind::IsolatedInheritEnv` node keeps the nested allowlist distinct from the prelude bridge.

### Changed

- [breaking] Scripts are affected: spawned children now inherit exactly the script environment (`INHERIT_ENV` plus `ENV` steps) with no host passthrough (#221). `apply_ctx` clears the child env and overlays only staged names, keeping the `CARGO_TARGET_DIR` inject; missing `PATH` (bare names and all shell form) and missing `SystemRoot` on Windows fail naming the `INHERIT_ENV` fix instead of surfacing bare `ENOENT` or loader crashes. `REMOTE` transports and SSH PTY children follow the same closed rule. Every workflow leg, oxfile, test script, and doc fence now declares what the seed lacks (tool config, tokens, CI-provided paths); loader essentials seed automatically. The `OXDOCK_WORKSPACE_ROOT` leak that broke manifest-relative tests under CI is structurally impossible.
- CI converges `rust-lint` and `rust-tests` into one OxDock-driven `rust-checks` pipeline (#202): every `run:` body is an inline leg on the pinned `v0.28.0-alpha` engine, with lockfile and toolchain hashing plus coverage parsing in native DSL (`HASH_SHA256`, `TEXT_EXTRACT`, `TEXT_GREP`, `TEXT_FIELDS`). The Miri badge script counts listings with `TEXT_COUNT_MATCHES` instead of `grep -c`. The `setup-oxdock` minimum moves to `0.28.0-alpha` for the string surgery vocabulary.
- Seeded script environment (#224): scripts start with host-mirrored values for a declared name list covering lookup path, profile locations, temp dirs, loader anchors, and install roots, so ordinary scripts run with no prelude. Declared names seed wherever the host defines them, including unix-family names on Windows, so unix-based Windows terminals (git-bash, MSYS2) keep `HOME`/`TERM` with no declaration; anything the host lacks stays absent. Missing `PATH` (bare names and all shell form) and missing `SystemRoot` on Windows surface at spawn time through the anchor errors, which name the exact `INHERIT_ENV` declaration to add. The single engine-owned exception is `CARGO_TARGET_DIR`, which binds the session cargo scratch. `REMOTE` transport spawns stage a mirrored subset (lookup path, loader anchors, profile locations), never session scratch. Seed, docs, and tests derive from one `define_env_contract!` declaration, and `ENV_CONTRACTS.md` shows owning platforms per variable with code-search links.
- [breaking] On Windows, an unset `PATHEXT` probes no extensions (bare names still resolve, and so does `IS_EXEC`); extension guessing needs the host list. Previously the engine substituted the default extension list.

## [0.28.0-alpha] - 2026-10-13

### Added

- `STD::TEXT_*` string surgery vocabulary (#203): `TEXT_TRIM`, `TEXT_TRIM_PREFIX`, `TEXT_TRIM_SUFFIX`, `TEXT_TO_UPPER`, `TEXT_TO_LOWER`, `TEXT_REPLACE`, `TEXT_REPLACE_REGEX`, `TEXT_SPLIT`, `TEXT_JOIN`, `TEXT_LINES`, `TEXT_FIELDS`, `TEXT_MATCH`, `TEXT_EXTRACT`, `TEXT_STARTS_WITH`, `TEXT_ENDS_WITH`, `TEXT_CONTAINS`, `TEXT_LENGTH`, `TEXT_COUNT`, `TEXT_COUNT_MATCHES`, `TEXT_GREP`, `TEXT_LINES_RANGE`.

### Dependencies

- Add `regex` 1.13.1 (`TEXT_*` pattern trio).

## [0.27.1-alpha] - 2026-10-13

### Fixed

- Parser diagnostics for unbalanced blocks inside `IF`/`WHILE`/`FOR` (and other block statements): a break inside a body no longer misreports the head line as invalid syntax. When a keyword-led line falls back to generic lowering but the head's structural rule fails deeper on a later line, the parser reports the unterminated block in plain language (naming the construct and its opener line) at the failure position past the head, keeping the full expected set as structured data (#215). Heads without a following `{` token and single-line failures keep their exact head spans.

## [0.27.0-alpha] - 2026-10-12

### Added

- Returns-slot conformance gate (`assert_module_returns_conformance`): every host function with a declared `returns` executes against its slot, through deterministic sampled arguments plus executable `Example` scripts; a lying slot fails `cargo test` instead of rotting generated docs. Decentralized per crate boundary (STD in core, each plugin in its own suite) behind the `test-harness` feature; watchdog threads bound every invocation so blocking samples report inconclusive instead of hanging the suite.
- `#[example(name, code)]` function examples: structured executable snippets on `FuncMeta` reusing the command `Example` shape, rendered as fences into the generated function reference and executed by docs_conformance, with strict parity coverage tests requiring every registered function in an executed fence.
- `HostModule::with_state` plus `StepCtx::module_state`: module-shared state (endpoint registries) reachable from `#[oxdock_func]` bodies, so no entry needs a hand-built closure to capture state.
- Macro options expressiveness: value unions (`DURATION|STRING`), one-level collections (`MAP<STRING>`), empty `#[options()]` for reserved-but-keyless MAPs, and omittable trailing options MAPs via `#[optional]` (range arity with `{}` fill, same messages as the hand-built entries).
- New `BindingSpec::DialOnly` slot: resolvable for dials against harness-held listeners and runner-owned upstreams, never bound by `bind_all`, never claimable for `LISTEN`.

### Changed

- All hand-built host registrations converted to `#[oxdock_func]` with identical DSL contracts (NET `LISTEN`/`CONNECT`/`PORT`/`ADDR`/`FETCH`, SSH `SERVE`/`CONNECT`, STD `RAND`); options params declare bare `MAP` like every hand-built entry did, and existing suites verify parity.
- Inline docs fences moved to structured examples; the function reference renders an Examples section per function, and fence bodies strip one leading newline like `indoc!` so no blank line follows the opener.
- Docs prose illustrates logical ports with service names instead of bare numbers, which read like physical ports.
- Network isolation mandate: scripts declare service names, only the runner binds ports. The inline loopback fallback is removed, so no script string ever binds or dials a physical port: `NET_LISTEN`/`SSH_SERVE`/`NET_CONNECT`/`SSH_CONNECT` on an unmapped key fail before execution with the CLI mapping hint, and physical `host:port` dials are rejected in-script. Explicitly-mapped memory slots still rendezvous in-process (SSH rejects them, which needs a TCP socket). Serve and dial resolution for both plugins flows through one shared implementation (`acquire_listener`/`resolve_service_target`, parameterized by `SocketRequirement`); the CLI mapping hint lives in one function. `NET_PORT`/`NET_ADDR` on socketless services bail instead of reporting sentinels. Test harnesses pre-map services via `EndpointRegistry::add_cli_mapping` plus `bind_all`; hardcoded ports appear only in anti-binding proofs.
- Unmapped services are a hard error before execution: modules stage a `PreRunCheck` in their states and the runner verifies every named service is fully bound (mapped socket or explicitly-mapped memory) up front, aborting with zero side effects on failure. Statement-position calls are inspected too, not just expression calls, at every nesting level (loops, function bodies, async blocks, branches). Memory rendezvous needs an explicit runner mapping; service names must be string literals. Closed-world tests pin the inspected function set and every constructor's wiring.

### Fixed

- Listener sockets set `SO_REUSEADDR` so close-and-reclaim loops survive a still-closing previous socket instead of flaking `EADDRINUSE`.
- `SSH_PTY_RUN` drains before teardown: the supervisor waits for output quiescence after child exit instead of releasing the console immediately, so a slow ConPTY flush no longer truncates the tail bytes (the promised drain-before-return now holds on Windows).
- PTY spawn hands the child the native CWD (`command_path`, verbatim prefix stripped) like process spawn already does: a `\\?\` startup directory trips console apps into UNC handling, with `cmd` warning and silently defaulting elsewhere, so terminal children now actually run in the script directory. The doc fence asserts on the whole output pipe instead of line-reading, since ConPTY setup noise ahead of child output is version-dependent.

## [0.26.0-alpha] - 2026-10-12

### Added

- `setup-oxdock` grows `source: local`: build the engine from the caller's checkout with cargo instead of downloading a release installer, so unreleased DSL is testable before any tag exists. The release workflow packs with its own source, so a broken `ARCHIVE` fails the pack before anything publishes.
- Union types (`STRING|PIPE`, `LIST<STRING|PIPE>`): declarations, aliases, and function signatures admit member sets with subset-based static checks. Members keep written order and render `|`-joined; bare `LIST` and `MAP` still require shapes as members.
- `#[union(...)]` signatures on boundary adapters: `INT()`/`FLOAT()`/`PARSE_BYTE_COUNT()` admit `INT|FLOAT|STRING`, path functions admit `STRING|PATH`, `TO_JSON()` admits `STRING|INT|FLOAT|BOOL|LIST|MAP`, and `MAP_TO_MD_TABLE()` admits `MAP<ANY>|LIST<MAP<ANY>>`. Consumers (`FORMAT_BYTE_COUNT()`, `FORMAT_DURATION()`, `SEMAPHORE_NEW()`) stay strict `INT`: strings parse only through the explicit converter.
- `INT()` admits `BOOL` as 1/0: converters widen explicitly at the boundary while consumer slots stay strict.
- `#[record(...)]` closed record parameters: `PACKAGE_VALUES_JSON()` takes `MAP<name: STRING, description: STRING>` with missing and extra fields failing at the boundary; `CARGO_PACKAGE()` and `WORKSPACE_PACKAGE()` return fixed records. Option values enforce their declared tags in `check_options`, and the nine hand-rolled option readers are replaced by the structural rule (declare the tag, one `check_value_at` pass, direct reads): NET `timeout` options admit `DURATION|STRING`, `headers` enforces `MAP<STRING>`.

### Changed

- Integer slots are strict: strings and floats no longer coerce into `INT` params, `LET`/`SET` bindings, or union members. Callers convert explicitly (`FORMAT_BYTE_COUNT(INT($raw))`); the static pair table and the runtime coercion agree, so neither promises what the other rejects.
- Host functions validate their declared returns: a body handing back a word outside its `returns` slot fails at the call boundary naming the function, with no coercion applied. Script functions keep inferred unification with fallthrough and loop-soundness checks.

## [0.25.1-alpha] - 2026-10-11

### Changed

- Pipelines pack release artifacts with `ARCHIVE` through the setup-oxdock engine instead of host `tar` (0.25.0-alpha minimum). Bootstrap unpacks stay shell `tar`: no engine exists yet when the first tarball opens.

### Dependencies

- Bump `base64` 0.22.1 → 0.23.1 (#190).
- Bump `libc` 0.2.189 → 0.2.190 (#191).
- Bump `russh` 0.63.3 → 0.64.1 (#192).
- Bump `tokio` 1.53.1 → 1.53.2 (#193).

## [0.25.0-alpha] - 2026-10-11

### Added

- `ARCHIVE [--raw] <src> <dst>` and `UNARCHIVE <src> <dst> [--max-bytes <bytes>]` commands (#182): pack a file or directory into a tarball and unpack one under a destination, with no host `tar` dependency. Archives are gzip-compressed by default and raw tar with `--raw`; `UNARCHIVE` sniffs the magic bytes so no flag is needed. Packing streams one file at a time (O(chunk) memory, O(1) open files) and records Unix source modes in the headers, restoring them on unpack.
- `UNARCHIVE` meters member bytes against a 1 GiB default expansion cap across the whole archive (a decompression bomb trips it instead of filling the disk); `--max-bytes` moves the ceiling, taking bare digits as bytes plus `B`/`KB`/`MB`/`GB`/`TB` decimal and `KIB`/`MIB`/`GIB`/`TIB` binary suffixes in any case, with one optional space before the unit.
- Both commands fail closed on hostile input: symlink sources refuse through a listing probe (canonical resolution would otherwise hide the final link), and unpacking refuses symlink and special members, absolute or escaping paths, and empty or truncated input. Pre-planted links cannot redirect bytes around the destination, in any workspace mode. Hashing stays with `HASH_SHA256`, which reads the finished archive like any other file.
- `STD::FORMAT_BYTE_COUNT` / `STD::PARSE_BYTE_COUNT` and `STD::FORMAT_DURATION` / `STD::PARSE_DURATION` functions: canonical rendering and parsing for byte counts (`500B`, `10KB`, `2MB`, `1GB` decimal, `KIB`/`MIB`/`GIB`/`TIB` binary, any case, bare digits are bytes) and durations (`500ms`, `10s`, `2m`, `1h`, bare digits are seconds) as `STRING`/`INT` values, so scripts can compute `--max-bytes` caps and timeouts instead of spelling literals. One optional space may separate number from unit (`1 GB`, `30 s`). Digit runs group Rust-literal style (`1_000_000`). Each pair round-trips; garbage, zero, negatives, and out-of-range magnitudes fail loudly.
- Grouped numeric literals: integer and float literals accept Rust-style `_` separators (`1_000_000`, `1_024.768`), and every string-to-number coercion (`INT()` conversion, `ASSERT_EQ` operands, `EXIT` codes, byte counts) reads them through one shared rule, so `-1_000` means negative one thousand in every position. Leading, trailing, and doubled separators never become numbers.
- `STD::IS_EXEC` function (#100, #55): reports whether a name resolves to an executable file on the current platform. Bare command names search `env:PATH` (plus the `.exe`, `.bat`, `.cmd`, and `.com` spellings on Windows); separator spellings check that file directly. True means a real file with an executable bit on Unix or an executable extension on Windows; anything unresolvable reads false, never errors. On Windows the extension set comes from the script's `env:PATHEXT` (default `.COM;.EXE;.BAT;.CMD`, an explicitly empty value probes nothing), so the predicate resolves what the shell would. Gating stays the script's call: `RUN` strings are shell-mediated (builtins, `&&` chains, pipes), so no pre-flight second-guesses them; `IF IS_EXEC(...)` is the opt-in check.

### Changed

- The `docs-gen` showcase pipelines (`resume`, `generic-readme`) move from top-level `examples/` to `crates/docs-gen/examples/`: they demonstrate the docs pipeline, not OxDock scripts, so they live with their generator. The `crates` discovery scope covers the new location (the `examples` scope is gone); all rendered outputs are byte-identical, and the reusable docs workflow's starter-shape pointer follows the move.

## [0.24.5-alpha] - 2026-10-11

### Changed

- Installers fetch `install.oxfile` and the executing stub from the release bundle unconditionally and always hand off to the bundled copy: the tag and main fallbacks are gone, so installing a release predating bundled installers (`< v0.24.4-alpha`) now fails closed at verification instead of running version-skewed logic. An explicit `OXDOCK_OXFILE_URL` still wins for pre-merge testing.
- The installer stubs detect ARM64 Windows under x64 emulation instead of installing the wrong target: an emulated shell reports `x86_64` with `PROCESSOR_ARCHITECTURE=AMD64` and no `W6432`, so detection now keys off `W6432`, the `MINGW64_NT-*-ARM64` kernel suffix, and the `SysArm32` directory, and prints a `platform:` forensics line naming the evidence behind the choice.

### Fixed

- Installer cache reuse no longer passes warmth on the sibling stub's files: each stub fetches both scripts when populating the cache and requires its own script when reusing it, so a cache warmed by `install.sh` cannot satisfy `install.ps1` into a missing-file handoff failure (and vice versa).
- Installer handoff no longer races the delivery stream: the shell stub hands off inside the installer body after the stdin drain runs (with the handoff marker inherited and the scratch dir removed before `exec`), and the PowerShell stub drains the remaining script into a temp dir before a file-based handoff cleans it up. Piped runs previously exited without installing when the drain swallowed unread script, and ephemeral runs failed on scripts nobody drained.

## [0.24.4-alpha] - 2026-10-11

### Added

- `INSTALL <source> <dest>` command (#205): atomically places an already-verified binary with executable modes. The `oxdock-fs` helper (`install_file_atomic`) ensures the parent dir first, stages as a temp file inside the dest dir, sets `0755` on Unix, then renames, so the final path never carries the wrong mode and interrupted transfers leave no truncated binary. Unix renames atomically (running images swap inode); Windows renames an existing dest aside first, since overwrite-copy fails on a running image. `install.oxfile` now places through `INSTALL` instead of `MKDIR` + `COPY`.
- `PROMPT $var <message> [<default>]` command (#205): prints `{message} [{default}]: ` to stderr and reads one line from the terminal, binding `$var` with declare-or-mutate semantics. Empty input yields the default (or `""`); EOF aborts loudly; non-TTY stdin is never read (a default binds with a stderr note, no default bails). The installer stubs export `OXDOCK_INTERACTIVE=1` only with a console behind stdin (`[ -t 0 ]` on shell, `UserInteractive` without input redirection on PowerShell), and `install.oxfile` confirms the destination in that branch, looping until the path is a writable dir or a creatable absence.
- `STD::PATH_WRITABLE($path)` function (#205): reports whether an ordinary file can be created at a path without creating anything. Empty strings are false; otherwise it walks to the nearest existing ancestor, requires a directory, and probes with a randomized file behind an RAII drop-guard, so installer retry loops cannot litter. The installer validity loop combines it with `PATH_TYPE`.
- `REMOVE [--recursive] <path>` command (#205): removes a file, symlink, or empty dir; directory trees require spelling out `--recursive`. Missing paths and non-empty dirs without the flag bail naming the path. Symlink removal unlinks the reference itself, never the target (guard canonicalization routes through the final link, so the lexical path is probed first). Removing the working directory (or any of its ancestors), the workspace root, or the effective root (`/` under `WORKSPACE SYSTEM`) fails closed with `cannot remove working directory or workspace root`; both sides compare canonicalized so symlinked prefixes cannot defeat the check.
- Release-bundled installers (#205): releases attach `install.sh`, `install.ps1`, and `install.oxfile` beside the archives, covered by the same `SHA256SUMS`. Stubs verify and hand off to the bundled copy when the checksums list it, so the executed logic always matches the engine version; releases predating bundled installers run the vendored logic unchanged.

## [0.24.3-alpha] - 2026-10-10

### Added

- Quick start documents standalone installs with the same template-rendered commands CI executes, organized by intent: try without installing, install the CLI, add the library.

### Changed

- Windows installer announcements print as plain stderr lines instead of yellow `WARNING:` records: PowerShell routes warnings to stdout when stdout is redirected, so anything capturing stderr missed them. The shell stub already wrote bare lines, so both stubs now emit identical bytes.
- `install.sh` installs identically piped or from file: the tail runs as a function so piped delivery is fully read before the stdin drain runs. Piped runs previously exited 0 with nothing installed when the drain swallowed unread script.
- The Windows default install destination is `%LOCALAPPDATA%\Microsoft\WindowsApps` from either installer, already on PATH: installs work immediately with no shell restart or path editing. The shell stub previously defaulted to `$HOME/.local/bin` under Git Bash, where the msys HOME shadows the real profile. Set `INSTALL_DIR` to choose another destination.

### Fixed

- The `oxdock_embed!` README example stages assets under manifest-relative `prebuilt/` instead of `target/prebuilt`: `target/` is gitignored and excluded from `cargo package`, so published crates must vendor their staging tree and hash for downstream builds to reuse it without re-execution.
- `oxdock_embed!` and `oxdock_prepare!` accept `name`, `script`, and `out_dir` in any order, each exactly once with duplicates and unknown labels rejected: the README leads with `out_dir` ahead of the script block, which the previous fixed-order parser rejected.
- `LET $var: TYPE = RUN [...]` exec form lowers through the run_exec grammar arm instead of degrading to shell text: LET-capture previously accepted only shell form.

## [0.24.2-alpha] - 2026-10-09

### Added

- Piped stdin runs instead of installing: the stubs save piped bytes and bridge them to `install.oxfile`, which reinvokes the fetched interpreter on that script and places nothing. The run-vs-install decision lives in the oxfile; the stubs only capture and bridge.

### Changed

- Linux release archives are musl-static (asset names are now `*-unknown-linux-musl.tar.gz`): they run in scratch containers with no libc. Windows binaries link the CRT statically, so downloaders need no VCRedist.
- The installer derives the default destination from `HOME`/`USERPROFILE` again: neither was bridged into the script environment, so stock installs failed creating `/.local/bin` instead of defaulting to `~/.local/bin`.

### Fixed

- A host with no home variable and no `INSTALL_DIR` fails loudly at the gate naming `INSTALL_DIR` with the exact syntax for its shell, instead of failing obscurely inside directory creation.
- Release-tag resolution no longer pipes curl through `grep -m1`: the early pipe close made curl fail under `pipefail` (exit 23), flaking the smoke matrix and the unpinned installer path. Every stage now consumes the body to EOF.

## [0.24.1-alpha] - 2026-10-09

### Added

- New `--version`, `-V` flag printing `oxdock <version>` and exiting 0, matching `--help` behavior.
- The `--script` file and positional script argument accept absolute paths outside the OxDock workspace root; relative paths still resolve under it, so generated step files (GitHub Actions shells) load like stdin text.
- `oxdock_embed!` and `oxdock_prepare!` fingerprints are location-independent: validation compares script, inputs, and environment against the user-relative staging name instead of an absolute path, so a staging tree copied to another machine still validates. Existing caches rebuild once.
- CLI `--help` text now ships as compile-time embedded assets, and the `oxdock-cli` README carries a Command-line reference rendered from the same body.

### Changed

- Prebuilt release binaries now ship with all features enabled (every module, including `MARKDOWN`), instead of default features. Registry installs via `cargo install` still resolve default features; the download path gives downloaders the most capable binary.
- Release binaries now cover five platforms: Linux x86_64 and ARM64, macOS ARM64, and Windows x86_64 and ARM64. The test matrix runs the full suite on ARM64 Linux as well.
- Release version gate reads unified workspaces and single-crate repos alike (`workspace.package` with a bare `package` fallback), so fleet repos need no workspace layout to onboard.
- The release executes on the shipped binary itself: the workflow extracts the built Linux archive and runs the release script with it instead of rebuilding from source, so the artifact being released performs the release.
- Auto-installers (`install.sh`, `install.ps1`): one-line binary installs from GitHub releases with platform detection, both generated by `docs-gen` from shared values so repo identity and example versions never drift. The stubs only fetch; all install logic lives in `install.oxfile` (checksum verification via `HASH_SHA256`, extraction, placement), executed with the fetched binary and covered by the recording harness.
- Supply-chain checksums: releases attach a `SHA256SUMS` file alongside the archives, and both installers verify before extracting (fail closed: releases predating checksums refuse to install).
- Release profile optimizes for binary size (`lto`, single codegen unit, `strip`, `opt-level = "z"`).
- The `oxdock` binary's `cli` feature no longer implies `net`: `--no-default-features --features cli` builds a lean binary without endpoint mapping, while default builds are unchanged.

### Fixed

- CLI script paths containing a URL scheme fail fast with the input intact instead of letting path normalization mangle it (`https://` no longer comes out as `https:/`).
- `WORKSPACE SYSTEM` resolves absolute paths on every drive and share instead of confining them under the build-context drive, so installs and file operations reach drives other than the build drive on Windows.
- docs-gen re-applies the executable bit to targets declaring `"executable": true` (`install.sh`), so regenerating the installer cannot silently drop the mode the smoke workflow needs to execute it.

## [0.24.0-alpha] - 2026-10-08

### Added

- Self-hosted releases: `scripts/gha/gha-rust-release.oxfile` cuts this project's own releases (version gate, workspace publish, tag, GitHub release with prebuilt Linux, macOS, and Windows binaries) run from a thin `release` workflow, so the release pipeline dogfoods the DSL it ships. Dispatch is manual only, with a typed version confirmation plus a default-dry-run flag and a required-reviewer environment guarding against accidental publishes. The workflow is also callable from other repos (`workflow_call`) with their own binary name and pipeline pin, so the fleet reuses one pipeline source.
- `MARKDOWN::SECTION($md, $needle)` (pure): extract the section under the first heading whose text starts with `needle`, through the real markdown parser (fenced code never matches). The release script uses it to slice CHANGELOG notes with no shell text processing.
- Opt-in `markdown` feature for the CLI runner (`--features markdown`), registering the `MARKDOWN` helpers without changing default or minimal builds.
- Reusable `docs` workflow (`workflow_call`): other repos render and drift-check their docs against a pinned docs-gen source with a ten-line caller, the same shape as the release pipeline. This repo dogfoods it for its own freshness check.

## [0.23.0-alpha] - 2026-10-08

### Added

- Linkable evaluation contexts (#184): function reference `**Contexts:**` lines now link to a generated `## Contexts` section (`#context-ast`, `#context-rpn`), rendered once per document from function metadata, so every builtin and plugin function documents where it runs.
- New `Machine model` docs section covering words, the two evaluators, and the stack program, with live lowering demos: `OXDOCK::LOWER_MATH($src)` lowers an expression through the real parser at docs render time and bakes the true op program into the page, so the shown bytecode cannot drift from the implementation. The op renderer matches exhaustively over `MathOp` and exact-output unit tests pin the shown bytes.
- `oxdock_parser::parse_expression_str`: parse one expression from source text with an empty module scope, for tooling that shows lowering without running.
- CI `docs-fresh` job regenerates docs with `cargo run -p docs-gen` and fails on any diff, so stale generated docs break the build.

### Fixed

- `CITATION.cff` was three releases stale (`0.20.0-alpha` while the workspace moved on); it is now rendered by `docs-gen` from the workspace manifest like every other generated artifact, so its version tracks releases automatically.

## [0.22.0-alpha] - 2026-10-07

### Added

- Deferred second-pass placeholders for docs-gen: `DOCS::DEFER($target, $args)` wraps a domain call during pass 1 expansion, minting a sentinel that `DOCS::EXPAND_DEFERRED($full_text)` replaces in pass 2 by dispatching `target($full_text, ...args)` through the live pure registry. Pass 1 checks only the envelope (the target names a `MODULE::FUNC` entry, args hold plain data) and never invokes the target; option maps ride as ordinary trailing arguments, so targets without an options map work unchanged. Sentinels frame a base64url JSON envelope in control characters around one compile-time random nonce (new `deferred_sentinel!` proc macro, invoked once per namespace), so typing the human-readable shape in a file can never trigger replacement. Unknown targets fail listing the known functions. Only `docs-gen run()` registers the new `DOCS` module; the core language never sees it.
- `MARKDOWN::TOC($md, $options)` (pure, immediate, pass-agnostic): renders a table of contents for markdown text in one call with zero sentinel knowledge, usable in any single-pass script (`LET $toc: STRING = MARKDOWN::TOC($md, {min_level: 2})`) or deferred through `DOCS::DEFER("MARKDOWN::TOC", [{...}])`. Headings parse via `pulldown-cmark` (fenced code never surfaces), anchors slug GitHub-style byte-for-byte matching the `docs_conformance` anchor check (lowercase, punctuation dropped except `-`/`_`, spaces to hyphens with runs left uncollapsed, `-1` dedup), and layouts render `tree` nested bullets or a flat `inline` bar. Options (`min_level` default 2 skipping `#` titles, `max_level`, `format`, `delimiter`) validate fail-fast at the call boundary, including the inline single-layer rule and the bare `{format: "inline"}` collapse to `min_level`.
- `MARKDOWN::PARSE($md)` (pure): immediate heading inventory returning one MAP per heading (`level`, `text`, `anchor`) for assembly and tests.
- Workspace README section index: the master template carries `{{ DOCS::DEFER("MARKDOWN::TOC", [{min_level: 2, max_level: 2, format: "inline"}]) }}`, rendering a level-2 inline navigation bar from the final document on every docs-gen run.
- Placeholder call arguments accept `{key: value}` map and `[item]` list literals (brace-aware splitting, recursive values of `$var.path` refs and string/int/float/bool literals, depth cap 16, strict errors for malformed shapes). Previously only `$var.path` and scalar literals were expressible, which made options-carrying placeholder calls impossible.
- `STD::BASE64_ENCODE($text)` / `STD::BASE64_DECODE($text)` (pure): standard padded RFC 4648 alphabet both ways, so encoded output pastes into any standard decoder. Decoding fails naming the input on bad alphabet characters or non-UTF-8 payloads instead of rendering a silent empty.
- `STD::RAND({seed?})` (AST-only, never a `{{ }}` placeholder call): draws a FLOAT uniformly from `[0, 1)`. Unseeded draws come from the thread RNG; a `seed` draws the first value of a seeded stream, so the same seed draws the same value on every run.

### Changed

- docs-gen renders every master template twice: pass 1 (`RENDER_TARGET`) is byte-identical to before, then a separate `POST_TARGET` step reads the output back, expands deferred sentinels against the full document, and rewrites it. Outputs without sentinels round-trip unchanged.
- README narrative order: the reference block (Command Reference, Value types, Functions) now follows Guards directly, ahead of Deadlines and Templates. Value types split out of the command body into its own `value_types` generated artifact so templates place it independently; all four consuming docs keep their sections.
- Guide sections folded into the command reference: Deadlines/Cancel/Templates no longer stand as top-level narrative. TIMEOUT gains an AWAIT-join example plus ASYNC nesting-order prose, ASYNC documents the WITH_IO-outside constraint, ECHO gains an interpolation example (`env:`/bare-name/empty semantics), and CANCEL's entry already covered its section. The workspace TOC bar no longer advertises individual features.

### Dependencies

- Add `base64` 0.22.1 (sentinel payloads, `BASE64_*` builtins).
- Add `pulldown-cmark` 0.13.4 (`MARKDOWN::TOC`/`PARSE` heading extraction).

## [0.21.0-alpha] - 2026-10-06

### Added

- `TypeTag` value shapes (`oxdock-parser::tag`): function signatures now carry real types instead of strings. `TypeTag::Custom` names handle types, `TypeTag::ListOf` shapes lists, and `TypeTag::Record` pins required fields, rejecting missing and extra keys with path-aware errors. `FuncParam` and `FuncMeta.returns` use them, and run-start validation enforces the same rule for every run.
- New `STD` builtins: `HAS_KEY($map, $key)` reports key presence without tripping the strict missing-key error, `MAP_SET($map, $key, $value)` inserts failing on duplicates, `TO_JSON($value)` encodes template-safe shapes with one trailing newline, and `TYPE_OF($value)` names the word a value holds (`STRING`, `LIST`, `MAP`, ...) so scripts can branch on config shapes.
- Placeholder function calls inside `{{ }}`: any template or fragment can invoke a pure value-returning function as `{{ MODULE::FUNC($var, ...) }}`, with `$var.path` refs or string/int/bool literals as args. Arity and types check against the registered signature, output is terminal text (never re-expanded), and unknown modules or functions fail listing the known names.
- New `oxdock-markdown-plugin` crate (#170): `MARKDOWN::MAP_TO_MD_TABLE($map)` renders a MAP as a Markdown table (one row per entry, union columns for lists of MAPs, padded pipes, strict errors), usable both as a DSL statement and as a `{{ MARKDOWN::MAP_TO_MD_TABLE($var) }}` placeholder. Its pure `markdown` module is the single source for table rendering and cell escaping, shared with the docs-gen reference renderers.
- docs-gen engine overhaul: the pipeline script stays DSL-first while domain content splits into in-crate plugins registered only by `run()`: `DOCS_GEN_ENGINE` builtins (`FILE_STEM`, generic `EXPAND_TEMPLATE(raw, vars, env)`), `OXDOCK` registry introspection with config-driven `GENERATED(key)` dispatch, and `RUST` Cargo workspace content. New library surface: `run_with_plugins(root, extras)` registers external modules (template placeholders resolve them with no header change) and `pipeline_engine()` returns an engine with exactly the `DOCS_GEN_ENGINE` default for custom scripts. Covered by 9 render integration tests over tempdir fixtures.
- docs-gen.json evolution (all optional, defaults preserve behavior): `generated` is now a list of `{key, out}` entries rendered through one `FOR` loop; `global_values` accepts one path or a path list merged in order under `merge_policy` (`fail_on_duplicate` names the repeated key, `overwrite` lets later files win); plus `staging_dir`, `version_key`, and `vars` mappings for scope key conventions.
- Non-Rust pipeline examples, rendered live: `examples/resume/` (resume data renders `resume.md` with Markdown tables plus a parseable `resume.jsonld` from a plain template) and `examples/generic-readme/` (one values file renders human `README.md`, slim agent `llms.txt`, and full carrier `llms-full.txt` from shared fragments; the full output carries every shared section the slim has plus its own, pinned by a split-invariant render test).
- `STD::PARSE_JSON($text)` / `STD::PARSE_TOML($text)` (pure): parse in-memory text with the same conversion as file loading, so fetch bodies, file contents, and captured text share one value shape. `PARSE_JSON` and `LOAD_JSON` return `ANY` by design (a top-level array parses to `LIST`); `PARSE_TOML` and `LOAD_TOML` return `MAP` (a document root is always a table). `LET` coercion still checks the actual value at assignment.
- `STD::MERGE_MAPS($maps, $policy)` (pure): merge a LIST of MAPs in order under one duplicate policy (`$policy: STRING = "fail_on_duplicate" | "overwrite"`). `fail_on_duplicate` fails naming the repeated key; `overwrite` lets later files win.
- Optional trailing options params: host functions may mark trailing `MAP` params omittable, rendered with a `?` suffix (`$options?: MAP<...>`) in signatures, bullets, and `DESCRIBE` output. Omission fills `{}`; run-start validation rejects optional non-trailing and non-`MAP` params. `NET_FETCH` is the first consumer.
- `NET::NET_FETCH($url, $options)` (net plugin, `Stateful`): fetch an `https` URL to text, the network source combining with the pure `STD::PARSE_JSON`/`STD::PARSE_TOML` string parsers (`LET $doc: MAP<ANY> = PARSE_JSON(NET_FETCH($url))`). `$options` is omittable (trailing options MAPs default to `{}`); when present it carries `headers`, `timeout`, `max_body_bytes`, and `max_redirects`. Cleartext `http` reaches loopback hosts only (tests serve fixtures without TLS); redirects follow by hand (at most 5 hops, absolute URLs only, every hop re-validated so a `Location` can never smuggle cleartext), custom headers send on every hop, one 30-second deadline, at most 10 MiB of body, strict UTF-8, non-2xx statuses bail with the URL and reason. Every limit above is a default: the options MAP overrides each one. Never in the pure table behind `{{ }}` placeholders, and unknown without the `net` CLI feature like every other `NET_*` name.
- Citation support: a `CITATION.cff` at the root plus a `## Citation` section in the workspace README with a BibTeX entry. Author, repository, and license render from the root manifest through the new `RUST::WORKSPACE_PACKAGE()` step (no copies in templates or values files); title comes from the target values and version from `CRATE_VERSION`.
- Fail-fast pipeline contract in the shared error-handling docs: a pipeline runs to completion and the first failed step ends the run immediately with step context. No retry, resume, or continue-on-error mode exists. Guards and branches select work, timeouts bound it, and `EXIT <code>` is the intentional immediate stop; files written before the stop persist.
- Honest macro-generated signatures: no `#[oxdock_func]` parameter renders bare anymore. Unconstrained `Value` parameters carry the new `TypeTag::Any` (accepted and coerced everywhere, so the tag never lies); `BTreeMap<String, Value>` spells `MAP<ANY>`, `Vec<Value>` spells `LIST<ANY>`, and nesting combines (`Vec<BTreeMap<String, Value>>` is `LIST<MAP<ANY>>`), all enforced at the boundary through the single `check_value_at` shape implementation with indexed errors. Resource handles declare their handle type: `PipeHandle` parameters render `PIPE`, `Arc<SemaphoreState>` renders `SEMAPHORE`, and `OxDockType` payload parameters render their registered name (`NET_LISTENER`, `SSH_SERVER`, `SSH_SESSION`), each read back through the same descriptor that renders the signature, so mismatches fail the static pre-pass with `TypeMismatch` and repeat at the boundary extractor instead of inside function bodies. Option maps declare `BTreeMap<String, Value>` with `#[options(...)]` keys (`MAP<timeout?: DURATION>`); the same token list feeds the wrapper's `check_options` rejection and the signature, and hand-built entries share one params vector (plus shared options statics) between metadata and their arity/key checks, so neither can disagree. Closed string sets declare once via `#[values(...)]` (see `MERGE_MAPS` policy above): extractor, rejection message, and signature render from the same tokens. Shaped tags render structurally (`LIST<MAP<ANY>>`, `MAP<name: TYPE, ...>`), code spans are never cell-escaped, and `DESCRIBE` reports the new `allowed` key plus per-parameter `docs` and `options` entries, so generated references cannot drift from enforcement. Per-parameter prose rides `///` docs on the parameter itself (position is identity, no section to parse); record returns name every field, and plugin type origins (`Minted by`/`used by`) derive from signatures. Hand-built entries keep explicit tags beside the checks that enforce them.
- Script static type pre-pass: every run validates top-level steps plus all `FUNC` bodies before the first step executes. Terminal `RETURN` paths unify (`T`+`T`, anything+`ANY`=`ANY`, disjoint fails naming both); `RETURN`-on-some-path with reachable fallthrough fails (`MissingReturn`); no-`RETURN` bodies are `VOID` (never defaulting to `STRING`); `ANY` widens unidirectionally with a `LET $x: T` gate rule at argument positions; arithmetic/ordering on concrete non-numerics fail statically mirroring the evaluator; RPN math simulates the operand stack with step-less errors matching runtime. Guard-aware scoping: same-scope declarations under provably disjoint guards shadow instead of erroring, reads unify across entries, `SET` mutations check site-aware liveness (bound on the step's path, not merely in scope), and unsatisfiable guards are dead everywhere. Satisfiability is exact DNF over the guard combinators with closed-domain exhaustion for the parser's closed namespaces (`os:macos`/`os:linux`/`os:windows`, `arch:<target>`, `bool:true`/`bool:false`); open `env:` domains never exhaust. Every statement argument participates (`Arg::Expr` operands and `{{ }}` fragments inside `Arg::Parts` infer through liveness; task/pipe/list handle names check liveness plus their exact runtime types); plain-string `{{ }}` templates stay unchecked because missing names expand to empty at runtime. Linearity enforced structurally (visit counter ≤ input size on adversarial input).
- Shaped script annotations with `TYPE` aliases: `LET`/`FUNC`/`FOR`/capture declarations accept generic spellings (`LIST<MAP<ANY>>`, `LIST<STRING>`, `MAP<name: STRING, age: INT>`, arbitrary nesting), resolved through the single `resolve_tag` choke and enforced by the existing shape walk with indexed paths. Bare `LIST` and `MAP` are runtime words, never declarations: unknown collections declare `LIST<ANY>` and value-shaped maps declare `MAP<ANY>` (a real `MapOf` tag, not an alias), and fields take a `?` optional marker (`MAP<held: BOOL, permit?: PERMIT>`). Spacing is insignificant (`LIST< MAP >` is `LIST<MAP>`); every form renders in the one structural representation. Literals infer their shape (homogeneous collections lock through the shared interned spelling, heterogeneous map lists join to the unknown shape), so conforming literals check exactly while dynamic values gate through `LET`; argument position compares same-constructor shapes exactly with indexed paths, and `LIST_APPEND` validates each push against the element tag at both layers. `TYPE PERSON = MAP<name: STRING>` binds one immutable name per run (top-level only, unguarded, forward refs allowed); duplicates and collisions with builtin, host, schema, and `FUNC` names fail naming the offender, and cycles (`TYPE A = LIST<A>`) bail naming the loop. Aliases expand fully at resolution, so unification, boundary checks, and `$team.0.name`-style keypaths see concrete shapes; written spellings survive only in declaration strings and diagnostics (`DESCRIBE` renders structurally; generated references match). `TYPES()` lists alias names and `TYPE_DESCRIBE("PERSON")` reports the canonical target spelling, so aliases introspect like named types.

### Changed

- [breaking] Host Rust API only, scripts are unaffected: `#[oxdock_func(returns = ...)]` now takes a `TypeTag::...` expression and string labels (`returns = "MAP"`) are rejected at compile time. All first-party modules migrated.
- [breaking] docs-gen config only, workspace config updated: `docs-gen.json` `generated` changed from a key to out map to a list of `{key, out}` entries. `global_values` keeps accepting a single path string.
- docs-gen `vars` gains an optional `workspace_pkg` scope-key alias (default `workspace_pkg`), matching the existing `global`/`ctx`/`version_key` conventions; the citation metadata rides the expansion scope under that key.
- [breaking] Guards are namespaced `key:value` pairs: `[unix]` becomes `[family:unix]`, `[windows]` → `[family:windows]`, `[macos]`/`[mac]` → `[os:macos]`, `[linux]` → `[os:linux]` (`os:windows` also works). Bare words no longer parse. Every guard is one `Attr` shape with a single disjointness rule (same namespace, subject, and differing values); `family:unix`/`family:windows` are accepted aliases lowered at parse to `any(os:macos, os:linux)` and `os:windows`, so every platform check executes uniformly under `os:`. `arch:<target>` gates on the host target architecture, closed to the documented value list. Static scope sharing follows the same rule, and unknown namespaces fail at parse listing the known five (`family`, `os`, `arch`, `env`, `bool`).
- [breaking] Host Rust API only, scripts are unaffected: `FuncParam` gains an `allowed` closed-set field, `TypeTag` gains `Any`, and `#[oxdock_func]` accepts `Vec<...>`/`BTreeMap<String, Value>` parameter spellings plus `#[values(...)]` sets. Signatures render more precisely (`: ANY`, `: MAP`, `: LIST`, `LIST<MAP>`); calls that relied on passing wrong shapes now fail at the boundary instead of inside function bodies.
- [breaking] Scripts are affected: `SEMAPHORE_TRY_ACQUIRE` answers `held` as `BOOL` (`true`/`false`) instead of `INT` (`1`/`0`); branch on `$m.held` directly. Declarations use `MAP<held: BOOL, permit?: PERMIT>`.
- [breaking] Scripts are affected: bare `MAP` and `LIST` are no longer declaration types. Unknown collections declare `MAP<ANY>` and `LIST<ANY>`; fixed shapes keep working unchanged.
- [breaking] CLI behavior, scripts are unaffected: bare `-p outer:inner` now binds loopback (`127.0.0.1`) instead of all interfaces (`0.0.0.0`). This diverges from Docker on purpose, since Docker binds the bare form publicly. A previously public mapping now listens on loopback only. Prefix an explicit host for all interfaces (`-p 0.0.0.0:2222:2251`).
- `EXIT <code>` reaches the process exit status: the CLI used to print the code but always exit with 1. It now exits with the requested code clamped to the portable 0..=255 range; every other failure still exits 1.
- Guest `EXIT` relays through `REMOTE`: the host step fails as its own `EXIT` with the guest's code, so the host process exits with what the guest asked for. Carried as a new `exit_code` on the `ExecResult` wire frame plus a typed `ExitRequest` error that survives `ASYNC` thread boundaries and the snapshot error builder; never parsed out of message text.

### Fixed

- Added README for `oxdock-remote-proto` (omission from an earlier release): the sealed remote execution contract now ships generated docs like every other workspace crate.
- `oxdock!` braced guard blocks (`[bool:true] { ... }`) no longer split the guard bracket across lines, which used to fail the whole enclosing `FUNC` with the span misreported at its opener.
- `NET::NET_FETCH` redirect hardening: authority parsing truncates at query and fragment delimiters (so `http://evil.com?@127.0.0.1` no longer reads as loopback), and redirects follow by hand with every `Location` re-validated against the scheme gate (absolute URLs only), so a redirect can never smuggle cleartext to a non-loopback host.

### Dependencies

- Bump `cache-manager` 0.4.1 → 0.5.0.
- Add `ureq` at 3.4.2.

## [0.20.0-alpha] - 2026-09-27

### Added

- Sealed `REMOTE` execution blocks (#158): `REMOTE <target> [[$var, ...] [env:NAME, ...]] { <commands> }` ships a closed script scope to a guest OxDockk over stdio transports (system `ssh`, local binary, `docker exec -i`, `kubectl exec -i`, `wsl`) and runs it there. The block is sealed: no outer variables or functions cross except header-listed `$var` (outer `LET`, same name) and `env:NAME` (outer env key) entries, which render to `LET`/`ENV` source lines prepended to the shipped text, so the guest parses ordinary steps and no value protocol exists. The guest starts empty and only declared entries cross in either direction; there is no bulk workspace sync in any form. Targets bind via `--remote <target>="<command>"` (the plugin appends `--remote-serve`); guests serve with `--remote-serve` after a handshake gating protocol digest plus module-surface equality. `REMOTE` runs synchronously by default and combines with `ASYNC` (background handles plus `AWAIT`/`CANCEL`), `TIMEOUT`, and `WITH_IO` (live stdin/stdout/stderr streaming).
- `COPY --from-host` / `COPY --to-host` (valid only inside `REMOTE` bodies): explicit file transfer declarations, mutually exclusive per step. Push sources resolve against the host root and fetch into the guest staging dir; guest results tar back only declared paths and the host unpacks them under guard. Missing push sources fail loudly; statically dead declarations (`IF false`, `[bool:false]` guards) are pruned; symlinks materialize only inside the root. Guest deletions never propagate.
- `EOF($pipe)` (`STD`): true when a pipe sits at end of stream (closed with nothing buffered), so `WHILE !EOF($cap)` drains a capture without sentinel lines or baked-in counts. Live writers, keeper pins, and buffered bytes answer false; the call never blocks.
- DSL literal rendering (`oxdock-parser::literal`): values render back to source that reparses to the identical type and value (`3.0` keeps its point so it stays `FLOAT`, non-finite bails, strings gain quoting plus `{{`-triple escaping that exactly inverts runtime expansion, durations keep their `30s` shape). Powers header injection; covered by a render, parse, expand round-trip proptest.
- Live backend propagation into `ASYNC` workers: a `REMOTE` step inside any task keeps its streaming backend (plus a keeper hold for the worker's lifetime) instead of buffering to task end, and completion no longer force-closes a backend other tasks still share. End of stream comes from writer and keeper detach.

### Fixed

- Miri coverage badge now reports the runnable test ratio with counts (e.g. `81.8% (1003/1226)`) instead of a baseline-multiplied product that barely moved. The `miri` job no longer waits on the LLVM coverage job.

## [0.19.0-alpha] - 2026-09-25

### Added

- `NET_PORT(target)` / `NET_ADDR(target)` (#167): report a virtual service endpoint's bound port (`INT`) or dial string (`ip:port` STRING) without claiming it, so `-p`-mapped outer ports (including ephemeral `-p 0:<inner>` resolutions) route into inner `RUN` commands through `LET`/`ENV` expansion. Targets accept optional protocol qualifiers (`tcp/web`, `udp/dns`, `-p`-style `dns/udp`); bare text resolves TCP with single-protocol fallback, text bound under both protocols bails as ambiguous, and unbound targets bail instead of returning sentinels.
- Protocol-aware endpoint registry: slots are keyed by `(protocol, endpoint)` so `5353:dns/tcp` and `5353:dns/udp` never collide or misroute; `-p` maps TCP by default and UDP when the inner is qualified (`-p 5353:dns/udp`).

### Changed

- `net` is now an optional `oxdock-cli` Cargo feature like `ssh` (on by default; `ssh` implies `net`) (#171): `--no-default-features` builds drop `NET_*`/`SSH_*` from the DSL (parse error if used), reject `--listen`/`-p` with a feature message, and accept `--offline` as trivially satisfied. Default builds behave identically. The `oxdock` facade's `cli` feature implies `net`, so minimal builds go through `oxdock-cli --no-default-features`.
- CLI internals: the `cfg`-duplicated host-module builders collapse into single `Vec` plus `push` functions; `EndpointFlags::publishes` stores raw inner text (validated at registry build).

### Dependencies

- Bump `pest` 2.9.1 → 2.9.2 (#173).
- Bump `pest_meta` 2.9.1 → 2.9.2 (#174).
- Bump `pest_derive` 2.9.1 → 2.9.2 (#175).
- Bump `rand` 0.10.2 → 0.10.3 (#172).
- Bump `syn` 3.0.5 → 3.0.6 (#176).

## [0.18.1-alpha] - 2026-09-24

## Changed

- Improve docs.

## [0.18.0-alpha] - 2026-09-23

### Added

- `WORKSPACE CACHE` and `WORKSPACE SYSTEM` roots (#163): `CACHE` is a persistent per-project directory shared across runs, resolved through the `cache-manager` crate with OS-native per-user roots and created on first use with no eviction by default; `SYSTEM` grants full filesystem access with per-path filesystem anchors so every drive and UNC share resolves. Both participate in `WORKSPACE` switch, scope-revert, and fork semantics like the other roots. Cache identity resolves with no disk reads as explicit builder argument, `OXDOCK_CACHE_APP`, runtime `CARGO_PKG_NAME`, running binary name, then `"oxdock"`; `OXDOCK_CACHE_DIR` pins an exact directory (also honored by the doc-fence harness).
- `COPY --from-workspace SNAPSHOT|LOCAL|CACHE|SYSTEM`: selects the copy source root explicitly. `SNAPSHOT` requires a materialized snapshot, `LOCAL` keeps the former workspace-root semantics, `CACHE` ensures the persistent directory first, and `SYSTEM` resolves absolute sources without confinement.
- `SYMLINK --from-workspace SNAPSHOT|LOCAL|CACHE|SYSTEM`: selects the symlink source root explicitly, mirroring `COPY --from-workspace`. Absent the flag, the build-context default applies as before.
- `WORKSPACE CACHE --local`: keeps the persistent cache in `<project>/.cache/workspace` instead of the OS per-user cache. `OXDOCK_CACHE_DIR` stays scoped to the OS flavor; the local flavor lives and dies with the project tree and is never evicted.
- Docker destination semantics for `COPY` and `SYMLINK`: a file copied onto a directory (an existing one, or a trailing-slash spell like `out/`) is duplicated inside it under its own basename (the source is never moved); a directory source duplicates its contents; any other destination path is created holding the copied bytes. `SYMLINK` onto a directory places the link under the source basename instead of failing as "already exists".
- Shared `oxdock_fs::env` module: every `OXDOCK_`/`CARGO_` runtime environment name the workspace reads or writes lives there as a `pub const`, replacing hardcoded duplicates (`env!` compile-time macros keep their literals).

### Changed

- [breaking] Scripts are affected: `COPY --from-current-workspace` is replaced by `COPY --from-workspace LOCAL` with no alias.
- [breaking] Scripts are affected: `WORKSPACE` targets are uppercase-only. Lowercase spellings are rejected, the undocumented `A`/`B` aliases are removed, and `ArgType::OneOf` validation is exact match.
- COPY sources re-validate against the root they resolved under, so cross-root copies (a `CACHE`, `SYSTEM`, or `SNAPSHOT` source under a different selection) no longer fail at copy time; `SYSTEM` sources re-wrap lexically with no confinement.

### Fixed

- DSL `--flag=value` single-token form: flags like `COPY --from-workspace=CACHE` and `ASSERT_EQ --hash=<digest>` now parse. Tokens starting with `--` no longer match `KEY=value` assignment, so the value arrives inline instead of traveling as the next whitespace-separated token.
- `copy_from_workspace_outside_escape` fixtures remove their system-temp probe files after asserting instead of littering them.
- `COPY`/`SYMLINK` onto a directory destination (e.g. `COPY file .`) no longer fails with a false workspace-escape error: parent directories defer to the creation check instead of a confining read check. `SYMLINK` sources also re-validate against the root they resolved under, matching `COPY`.

### Dependencies

- Add `cache-manager` 0.4.1 with `os-cache-dir` (persistent project cache roots; pulls `directories` 6).

## [0.17.0-alpha] - 2026-09-21

### Added

- `NET` host plugin (new `oxdock-net-plugin` crate, registered by the CLI in every build): scripts `IMPORT [NET]` and pump TCP through explicit pipes. `NET_LISTEN(endpoint)` binds a logical endpoint and returns a MAP with `listener` (`NET_LISTENER`), `addr`, and `virtual` echo; `NET_ACCEPT` accepts one connection into pipes under `ASYNC`; `NET_CONNECT(endpoint, ...)` dials one connection through pipes under `ASYNC`; `NET_CLOSE` shuts down. Pumps are always full duplex over caller provided pipes.
- `SSH` host plugin (new `oxdock-ssh-plugin` crate, CLI `--features ssh`): scripts `IMPORT [SSH]` for an ephemeral user space server and client. `SSH_SERVE(endpoint, {username, password, key_path?})` returns a MAP with `server` (`SSH_SERVER`), `addr`, credentials, and `virtual` echo; `SSH_DEQUEUE($server)` under `ASYNC` returns `{session (SSH_SESSION), command, username, addr}`; `SSH_PUMP_CHANNEL($session, $in, $out)`, `SSH_CONNECT` / `SSH_PUMP`, and `SSH_CLOSE` bridge bytes through pipes; `SSH_PTY_RUN($session, argv, rows, cols, in, out)` runs under `ASYNC` with per session terminal sizes and the script environment layered over the host environment (relay per session identity with `ENV SSH_USER/SSH_CLIENT/SSH_SERVER/SSH_COMMAND` from the dequeue map; `scripts/proto.echo-listen.oxdock` demonstrates the semaphore reservation pattern). `key_path` loads or creates a host key with `0600` (a leading `/` anchors to the workspace root, blank keeps the ephemeral key). Memory services bail since SSH needs a TCP socket. Hosts gain `StepCtx::env_snapshot` for the same layering.
- Virtual service endpoints for `NET` / `SSH`: scripts declare logical endpoints (`NET_LISTEN("2251")`, `SSH_SERVE("demo-proxy")`) while the host runner maps them to physical interfaces. New CLI flags `--listen <addr>` (expose a logical port, the only place wildcards may appear), `-p <outer:inner>` (map an outer port to an inner port or name, outer `0` takes an ephemeral port), and `--offline` (open no sockets at all; every dial bails before DNS). Unmapped bare ports bind loopback, unmapped names open in-process memory rendezvous with zero sockets (`NET_CONNECT` joins them from either side, client-before-server included), and pre-bound sockets are claimed (shared backlog) rather than taken so close-and-rebind loops keep working. Memory session queues cap at 64 pending per service. Both result MAPs gain a `virtual` echo key; `addr` reports the physical bind, or the virtual echo when socketless.
- New `oxdock-pipe` crate (#159): anonymous pipe backends (spillable script buffers, take-once OS kernel pairs, lazily-materializing owned handle slots), relocated out of `oxdock-core` so `PIPE` values can own handles without a dependency cycle. `SharedInput` / `SharedOutput` and the take-once OS halves move there too, re-exported from `oxdock-process` with no API change.
- New `LIST_APPEND $list <item>` command: appends to a `LIST` binding in place through the copy-on-write gate (sole owners mutate with no copy, shared buffers detach so aliases keep their contents). Multi-word command names now group by domain prefix (`CATEGORY_ACTION`); new categories register in `COMMAND_CATEGORIES`.
- `SEMAPHORE` admission control: `SEMAPHORE_NEW(max)` builds a counting semaphore, `SEMAPHORE_TRY_ACQUIRE($sem)` answers `{held, permit?}` without ever waiting (misses carry no `permit` key, so branch on `$m.held`), and `SEMAPHORE_AVAILABLE($sem)` reads free permits for observability only (audit lines, `active = max - free`). `PERMIT` words release exactly once on last drop, so permits bound in an iteration scope (or held by an `ASYNC` worker) return through ordinary frame teardown on every exit path with no DSL cleanup code. No blocking acquire exists, so the primitive adds no new wait surface.
- `STD::IS_TERMINAL(stream)`: reports whether `stdin`, `stdout`, or `stderr` is a terminal for the step as currently bound. Anything diverted reports false without touching host handles: `WITH_IO` pipe bindings, `LET` capture sinks, staged runner sinks, and materialized stdin streams. Only a directly inherited fd falls back to the process check. The name matches exactly with no case folding; anything else bails.
- Inline `LET` blocks: `LET $x: TYPE = { ... }` evaluates a block as an expression. `RETURN` ends the nearest function, `ASYNC` task, or inline block (bare `RETURN` yields `""`; falling off the end yields `""`); blocks nest.
- Multiline bracket interiors in scripts: call arguments, list literals, map literals, and parenthesized expressions may span lines with one entry per line, with `//`, `/* */`, and trailing `#` comments between entries. Statement structure and operators stay single line.

### Changed

- CLI argument parsing moves to `lexopt`: `--flag=value` equals forms, attached short values (`-p2222:2251`), and the `--` positional separator now parse; every flag, error message, and the usage text keep their existing shapes.
- [breaking] Pipes are anonymous handles (#159): `LET $p: PIPE` mints a fresh backend owned through the variable (no initializers, no shared names), `WITH_IO [stdin=$p]` / `[stdout=$p]` bind it, `LET $q: PIPE = $p` shares it, and a `$var` holding a `PIPE` in assertion position peeks its backend bytes. The backend materializes lazily on first binding: script pipes by default, zero-copy OS kernel pairs for pure single-`RUN` background pipelines. Mismatched later bindings adapt instead of failing. A second take on one OS end is a step-numbered error. `INSPECT($p)` reports `unbound` before first binding. Host functions gain pipe byte access on the step context (`pipe_reader` / `pipe_writer` / `new_pipe` / `close_pipe`) plus `PipeStream` slice-based `Read`/`Write` adapters.
- [breaking] Host Rust API only, scripts are unaffected (#159): pipe plumbing is handle-keyed instead of name-keyed. `Value::pipe(name)` / `Value::pipe_anonymous` are `Value::pipe_fresh()` / `Value::pipe_handle(handle)`; `as_pipe_name()` is `as_pipe_handle()`; `ExecIo::insert_*_pipe`, `input_pipe`, `stdin_pipe_inner`, and `pipe_backend` are gone and `ensure_pipe_for` is `ensure_handle`, with `resolve_stdin` / `resolve_stdout` / `resolve_stderr`, `peek_pipe_content`, `inspect_pipe`, and `pin_keeper` all taking `&PipeHandle`; `StepCtx::out_pipe_name` is `out_pipe` / `stdin_pipe` backends; `StreamHandle::Inherit`, `AssertTarget::Pipe`, and `PipeTarget::Name` are deleted.
- [breaking] `ASYNC` / `AWAIT` value semantics: a task publishes a value with an explicit `RETURN`, and `LET $out: TYPE = AWAIT $t` binds that value (or `INT` 0 when the task succeeded without one). Task output streams are live during the run; joining binds nothing by itself and no longer captures stdout. Add `RETURN <expr>` to the task body to yield a value.
- `FUNC` reference documents the statement-call form (`GREET("bex")` discards the value); the internal `bare_call_statement` grammar rule is renamed to `call_statement` with no syntax change.
- READMEs compare Rust host embedding against embedding Rust in Python.

### Fixed

- `ASYNC` task failures preserve the full causal chain across the task boundary instead of dropping every `Caused by` layer.

### Dependencies

- Add `bytes` 1 (SSH byte buffers; lock 1.12.1).
- Add `lexopt` 0.3.2 (CLI argument parsing).
- Add `portable-pty` 0.9.0 (local PTY runner for `SSH_PTY_RUN`).
- Add `rand` 0.10 (ephemeral SSH host keys; lock 0.10.2 alongside the pre-existing transitive 0.9.5).
- Add `russh` 0.63.3 with `aws-lc-rs` (ephemeral user space SSH server and client).
- Add `tokio` 1 with `rt`, `net`, `sync`, `time`, `io-util` (SSH runtime; lock 1.53.1).

## [0.16.0-alpha] - 2026-09-17

### Added

- Unified function registry with `#[oxdock_func]` host export macros (#146): all functions (DSL `FUNC`, natives, host-registered) invoke as `MODULE::NAME(...)` as statement and expression through `FunctionRegistry` lookups with depth and arity gates before any argument evaluates; `IMPORT [MODULE]` brings a module's names into bare-call scope for the rest of the enclosing block. New `oxdock-func-macro` crate derives a registration marker (`UpperCamelCase` of the function name) implementing `OxDockFn` from Rust signatures and doc comments (`#[oxdock_func]` / `#[oxdock_func(pure)]`); every builtin dogfoods it. `FUNCTIONS()` lists qualified names and `DESCRIBE("MODULE::NAME")` introspects the registry from the DSL (bare names fail closed, except `INSPECT`), and `FuncKind` distinguishes `Script` / `HostCtx` / `HostPure` (both host kinds render as `host`). `FuncMeta` records the owning `module` for every entry.
- Engine facade for host extensions (#146): `Engine::new()` plus `register_type::<T>()`, `register_module(HostModule { name, funcs, types })`, and `run_script` / `run_steps` encapsulate filesystem, process, and IO plumbing. `Extending OxDock from Rust` in the READMEs builds one complete `TAG` extension and runs a script against it, with every example executing as a doctest.
- Extensible type system on pointer vtables (#146): every DSL value is a 128-bit word (a `&'static TypeDescriptor` plus 64-bit payload) with zero-allocation inline storage for `Copy` scalars and thin-pointer boxes for heap types, and no registry of any kind on the lifecycle path. New `#[oxdock_type]` macro (plus `inline` mode) implements `OxDockType` on the payload struct with a canonical descriptor singleton; hosts mint with `Value::mint_heap` / `mint_inline` and read back with id-checked `read_heap` / `read_inline`. Per-state name directories back declarations, `TYPES()`, and `TYPE_DESCRIBE()`.
- Static function reference in generated docs (#146): docs-gen renders every `#[oxdock_func]` entry (qualified name, signature, evaluation contexts, summary, docs) into a `Functions` section staged in the workspace README, the `oxdock` reference, and the docs.rs crate docs, alongside the existing command and value-type references. Pure functions and `rpn`-opted-in stateful functions (`GLOB`, `LOAD_TOML`, `LOAD_JSON`) run on the compiled math path; everything else is AST-only, and `DESCRIBE()` reports the same flag per function.
- `modules:` prefix for the `oxdock!` macro: scripts calling host functions declare their modules up front (`modules: [DEMO],`), which the macro treats as opaque (membership checked at runtime); `STD`/`SCRIPT`-only scripts omit it.
- Shared container heaps with copy-on-write (#152): `LIST` and `MAP` words now co-own a reference-counted buffer instead of an exclusive box, so cloning is an O(1) strong-count bump with no allocation and no 128-bit word layout change. New `#[oxdock_type(shared)]` mode derives the shared vtable for host container types; hosts mint with `Value::mint_heap_shared` and read back with the existing `read_heap`. Every descriptor gains an `unshare` copy-on-write gate, and `Value::read_heap_mut` (plus `as_list_mut` / `as_map_mut`) is the only sound mutable path: exclusive heaps hand out their box, shared heaps detach (clone the buffer) when clones exist and mutate in place otherwise, and inline descriptors panic. The lifecycle stays Miri-verified, including detach-on-write, in-place-when-unique, and sibling isolation.

### Changed

- [breaking] `CALL` removed with no alias (#146): qualified `MODULE::NAME(...)` statements replace `CALL NAME(...)` (bare `NAME(...)` needs `IMPORT [MODULE]` or an in-script `FUNC`); `LET $x: T = FOO(...)` stays an expression assignment under the same rules. The call head and `(` must be contiguous (`ECHO (1 + 2)` stays an instruction). Same-scope `FUNC` redefinition and shadowing a reserved (native/host) name fail at parse time at the definition line, with a runtime guard for dynamic redefinitions. `FUNC` names resolve from their definition line (recursion works, mutual recursion does not). `INSPECT($var)` lowers to a dedicated AST node carrying the variable unevaluated (`MODULE::INSPECT` is rejected). `PATH_TYPE` is AST-only by design. `EXPORT` is reserved for future script-module support.
- [breaking] Host Rust API only, scripts are unaffected (#146): `Engine` is generic over the process manager (`Engine<P: ProcessManager = DefaultProcessManager>`) and covers the former power-path-only surface: `with_io` stages custom IO, `register_module` stages host libraries, `run_script_on` / `run_steps_on` run on caller-built filesystems with any manager, and every run returns the final cwd, filesystem handle, and top-level variable bindings. `run_script` / `run_steps` keep their default-plumbing shapes but return the run output instead of `()`. `run_script` / `run_script_on` parse with the engine's module table (`STD` plus staged modules). First-party hosts (docs-gen) run through the facade.
- [breaking] Host Rust API only, scripts are unaffected (#146): `Value` and `ValuePayload` fields are private, so safe code can no longer forge words with struct literals. Read the descriptor via `Value::descriptor()` / `Value::type_name()` and peek at payload bits via `Value::inline_bits()` / `Value::heap_ptr()`; construction still flows through `Value::mint_heap` / `mint_inline` and the typed constructors.
- [breaking] Host Rust API only, scripts are unaffected (#146): the value-word model carries vtables instead of integer ids, so `TypeId`, the `TYPE_*` constants, the descriptor table functions, `make_custom_value` / `make_inline_value`, and the `ExecState::register_type` id return are gone; mint through `Value::mint_heap` / `mint_inline` with `T::descriptor()`, read back with `read_heap` / `read_inline` against a descriptor, and pass `&'static TypeDescriptor` to `register_type` / `run_steps_with_manager_with_modules`. `TYPES()` and `TYPE_DESCRIBE()` read the run's name directory on the AST path. The legacy untyped `host_funcs` map and `HostFn` are deleted: every callable registers through a `HostModule` into the single registry. `register_fn` / `register_host(s)` are gone with no alias; `parse_script_with_hosts` is `parse_script_with_modules`.
- [breaking] Scripts are affected: unknown modules, unknown functions, unimported bare calls, and ambiguous bare names (two imported modules exporting one name) fail at parse time with span-accurate errors instead of runtime `unknown function` failures. Runtime step errors name the base callable (`INT() expects ...`, `FUNC BOOM`) while listings and `DESCRIBE` stay qualified. Registering a duplicate qualified name panics, including host collisions with `STD` builtins.
- [breaking] Host Rust API only, scripts are unaffected (#152): `TypeDescriptor` has a new `unshare` field, so host code constructing descriptors by literal (instead of `#[oxdock_type]`) must add it; macro-derived types recompile unchanged.

### Fixed

- `ArgType::Int` lower-time validation is 64-bit: literals like `EXIT 3000000000` lower instead of failing while `INT` itself always accepted them.
- Build fingerprinting sees every environment read: `collect_env_references` now walks `env:KEY` in `LET`/`SET`/`CALL`/`RETURN` expressions, `IF`/`WHILE` conditions, `FOR` iterables, `INHERIT_ENV` keys, and mixed `Arg::Parts` fragments, instead of only command template fields and guards. Previously-missed reads could leave stale cached assets in place.
- Command reference corrections: `INHERIT_ENV [<key>, ...]` syntax, `ASSERT_EQ --hash` taking no positional expected value, repeated `ELSE IF`, optional `FUNC` params and bare `RETURN`, case-insensitive `WORKSPACE` target, `INT(42)` type-name casing, `UpperCamelCase` registration markers, accurate `--hash`/`TIMEOUT` prose, and no-hoisting semantics in `LET`. Failing reference examples now print their `**Expected error:**` needle instead of hiding it in the fence.

### Dependencies

- Bump `toml_edit` 0.25.13+spec-1.1.0 → 0.25.15+spec-1.1.0 (#150).
- Bump `pest_derive` / `pest_generator` 2.9.0 → 2.9.1 (#149).
- Bump `toml` 1.1.5+spec-1.1.0 → 1.1.6+spec-1.1.0 (#148).

### Removed

- [breaking] `TypeKind` / `Value` enums and the descriptor table: type references in scripts are plain names resolved against the run's name directory at coercion time (unknown names fail there, not at parse); values are constructed via `Value::int/float/string/...` and read via `as_*` accessors. `TypeKind::Custom` / `Value::Custom` enum variants are gone.
- [breaking] `NativeRegistry` is now `FunctionRegistry`, unifying DSL `FUNC` definitions (scoped, shadowing restores on scope exit) with native and host entries. `RUN` exec-form elements reject task handles with a type error instead of stringifying them.

## [0.15.0-alpha] - 2026-09-16

### Added

- Typed parse errors (#143): `oxdock-parser` now returns `ParseError` / `ParseErrorKind` (`PestParse`, `InvalidSyntax`, `UnknownCommand`, `Structural`, `Validation`) instead of untyped strings, with a 1-based line number, column span, source line, caret block, expected syntax, and hint on every string path error. Sub-expression spans are refined to the offending token (for example the `BOOL` in a bad `FOR` key type), and multi-line bodies resolve source lines from the shared script text.
- Error handling documentation with executing examples (#143): the workspace README gains a "When a script fails to parse" section whose `rust` doctests run the real parser and pin the exact output, plus a parser README section describing the error model. Exact outputs are also pinned in `error_kinds.rs` integration tests.

### Fixed

- Syntax errors no longer surface as `unknown command` (#143): any line starting with a known command or structural keyword (`WITH_IO`, `LET`, `FOR`, `IF`, and the rest) always fails as `invalid syntax for command X` with the expected syntax and a concrete example; only truly unknown names report `unknown command`, with a `did you mean` hint when only the case is wrong. Malformed `WITH_IO` bindings explain the binding rules, and lowercase commands keep the uppercase correction note with a caret.
- CLI renders parse errors with `Display` (`{err:#}`) instead of `Debug`, preserving the multi-line caret block.

### Changed

- [breaking] Host Rust API only, scripts are unaffected: `oxdock-parser` entrypoints (`parse_script`, `lower_command`, and the structural lowerers) return `Result<T, ParseError>` instead of `anyhow::Result<T>`. Downstream crates convert into their own error types at the outer boundary; message text is unchanged so substring assertions keep passing.

## [0.14.1-alpha] - 2026-09-15

### Fixed

- Lazy snapshot materialized by assertion-needle pre-registration (#131): `resolve_arg_state` built a full command context just to read environment bindings, and constructing the context resolved the working directory through the snapshot choke point, creating the `oxdock-XXXX` temp directory before the first step ran. Needle expansion now reads `state.envs` directly without touching the filesystem, so `ECHO` / `ASSERT_CONTAINS`-only scripts leave the snapshot pending under both `WORKSPACE LOCAL` and the default snapshot root, and their failures report `never materialized` instead of dumping a marker-only tree.
- Bare statement keywords as arg values broke `Display` round-trips (#144): `WRITE a IF` rendered the `IF` contents unquoted because the quoting guard only recognized `Command` registry entries, while the token-stream walker splits lines on structural keywords too, so re-parsing failed with `invalid syntax for command IF`. Quoting now consults the shared `STRUCTURAL_KEYWORDS` registry alongside `Command::parse`, and the token walker uses the same predicate, so every registered keyword round-trips as a value in both parse pathways. A grammar-conformance test parses `dsl.pest` with `pest_meta` (new `oxdock-parser` dev-dependency) and locks the registry against the grammar in both directions, following rule references transitively from the top-level instruction rules instead of relying on line formatting or rule-name conventions.

## [0.14.0-alpha] - 2026-09-14

### Added

- Lazily-created snapshot workspace (#131): the snapshot temp directory is no longer created up front. Scripts that only use `WORKSPACE LOCAL` (or run empty) never create a snapshot directory at all; everything else materializes it exactly once, on first snapshot use. `WORKSPACE SNAPSHOT` alone only selects without creating, and `RUN` under `WORKSPACE LOCAL` executes against the live tree without materializing.
- `CARGO_TARGET_DIR` isolation (#131): `RUN` steps now point `CARGO_TARGET_DIR` at a reserved scratch location instead of `<snapshot>/.cargo-target`, so nested `cargo` invocations can no longer write into the snapshot workdir or the live workspace tree. The scratch name is reserved but never created by the host; `cargo` creates it on demand.
- Host-side variable bindings export (#140): `LazyRunOutput` now carries `bindings: BTreeMap<String, Value>` with the top-level script variables captured at completion (function, loop, and background scopes are excluded; nothing is exported on failure). `ExecutionResult` forwards the same map, and `run_steps_with_manager` is public for hosts that run against their own filesystem handle and need the bindings alongside the final cwd.

### Changed

- Test suite audit from file-backed to memory-resident assertions (#140): pipe-drain `WRITE` steps in `ast_commands` fixtures now assert exact `[pipes.*] expect` values or `expect.stdout`, and pure value-expression integration tests assert run bindings or captured output instead of writing files and re-reading them. No DSL or engine behavior changed.
- [breaking] Host Rust API only, scripts are unaffected: `ExecutionResult::tempdir: GuardedTempDir` is now `ExecutionResult::snapshot: Arc<LazyGuardedTempDir>` with `has_snapshot()` / `snapshot_path()` helpers, and `final_cwd` points under the workspace root when no snapshot was created. `oxdock-build` / `oxdock-macros` emit an empty output dir for `WORKSPACE LOCAL`-only scripts instead of syncing from a snapshot.
- [breaking] Renamed the guard predicate `neq(...)` to `ne(...)` (#140) for a single spelling consistent with the `Ne` comparison family; the old spelling no longer parses.

### Removed

- [breaking] `ASSERT_FILE`, `ASSERT_STDOUT`, `ASSERT_DIR`, and `ASSERT_ABSENT` are removed in favor of `ASSERT_EQ`, `ASSERT_CONTAINS`, and the `PATH_TYPE("path")` query expression. Assertions now operate purely on evaluated values with no implicit I/O: `ASSERT_EQ $status 200` compares typed values with no coercion, `ASSERT_CONTAINS stdout "error"` checks stream buffers, and file content enters through explicit reads (`LET $content: STRING = READ "config.txt"` plus `ASSERT_EQ $content ...`). Metadata checks become queries (`ASSERT_EQ PATH_TYPE("src") "dir"`, `ASSERT_EQ PATH_TYPE("tmp") "absent"`). Bare `stdout` / `stderr` / `pipe:NAME` in first-argument position observe stream and pipe buffers; quoting stays interchangeable everywhere. `EntryKind` gains a `Symlink` variant reported only by the new no-follow inspection. See the command reference for the full syntax matrix.

## [0.13.0-alpha] - 2026-09-11

### Added

- DSL arithmetic with full numeric support (#112): `LET $x: INT = 2 + 3 * 4` binds `14`, with `*`/`/` binding tighter than `+`/`-`, unary minus (`-5`, `2 * -3`), and parentheses nesting arbitrarily (`2 * (2 * (2 + 3)) * 4`). `42` is an `INT` literal and `3.14` a `FLOAT` literal; bare words that merely start with digits keep their literal reading (`30s`, `100ms`, `123/456`, `1.0.0`, `-f` stay strings).
- Numeric semantics (#112): `Int x Int` stays `INT` (checked math, truncating integer division, so `7 / 2` is `3`); any `Float` operand promotes the result to `FLOAT` (`1 + 2.5` is `3.5`). Division by zero, overflow, and non-finite results are runtime errors rather than stored values.
- Ordering comparisons (#112): `< <= > >=` alongside the existing `== !=`, with numeric semantics when both sides are numbers (`1 == 1.0` is true). `==`/`!=` on anything else keep comparing rendered strings, and ordering non-numerics is a Type Error. Chained comparisons are a parse error (`$a < $b < $c` is rejected); write the conjunction explicitly (`$a < $b && $b < $c`).
- `INT()` / `FLOAT()` conversions (#112): the explicit bridge from captured command output (which is always a string) to numbers, so `LET $total: INT = $total + INT($size_str)` accumulates. `INT` trims ASCII whitespace and rejects non-integers; `FLOAT` accepts int strings and rejects non-finite input. Plain string operands never convert implicitly: `"100" + 1` is a Type Error.
- Float equality documented with runnable examples (#112): equality is exact with no epsilon, so binary fractions compare cleanly (`0.5 + 0.25 == 0.75` is true) while decimal fractions may not (`0.1 + 0.2 == 0.3` is false, the sum is `0.30000000000000004`). The reference explains why (power-of-2 denominators) and shows bounding instead (`IF $sum > 0.299999 && $sum < 0.300001`).
- Logical operators documented with examples: `&&` binds tighter than `||`, both short-circuit (`IF true || $missing` never touches the right side), and only `Bool` conditions are accepted.
- Bash comparison table in the `LET` reference: capture looks like `output=$(...)` but keeps exact bytes (Bash strips all trailing newlines), stays explicitly typed, converts only via `INT()`/`FLOAT()`, and fails the step immediately when the captured command fails.
- Scope semantics documented and pinned: mutating an outer variable inside a block persists after exit for every type (`LET $x` outside, `$x = ...` inside), while `LET` inside a block declares a shadow that reverts. Binding and mutation convert to the declared type (`$n = "42"` binds `42` for an `INT`).

### Fixed

- Spaced `&&` / `||` chains failed to parse (`a && b && c`): whitespace is now accepted around every chained operator, not just the first. (The flaw predates arithmetic; the new arithmetic tiers ship with the corrected shape, so `100 / 10 / 2` chains too).
- Reference pages no longer leak internal identifiers (`coerce_value`, `ExecState`, `declare_var`); user docs say "convert to the declared type".

### Changed

- Bare `1/0`-style words now parse as arithmetic: previously `LET $x: STRING = 1/0` bound the string `"1/0"` because no `/` operator existed; now that `/` is division, `LET $x: INT = 1/0` is a division-by-zero error. Quoted strings are unaffected.

## [0.12.0-alpha] - 2026-09-11

### Added

- Variables now declare their type up front (#130): `LET $count: INT = 0`, with types `STRING, INT, FLOAT, BOOL, PIPE, LIST, MAP, HANDLE, DURATION, PATH` (`INT` is 64-bit, `FLOAT` is 64-bit). Declaring the same name twice in one scope is an error; change it later with bare `$count = 2`.
- Reading environment variables is explicit (#130): `LET $e: STRING = env:FOO` reads `FOO` into a plain string, while a bare `$var` never touches the environment (templates still use `{{ env:KEY }}`). There is no `ENV` type.
- Loop variables carry types too (#130): `FOR $item: STRING IN ...`, with `INT` or `STRING` keys (`INT` gives the 0-based list index; maps need `STRING` keys).
- User-defined functions (#114): `FUNC GREET($name: STRING) { ... }` defines a reusable block (names are UPPERCASE, parameters carry types like `LET`). Run it with `CALL GREET("ada")`, or capture what it returns with `LET $r: STRING = CALL GREET("ada")`. A function without `RETURN` gives back an empty string, and anything it prints still shows up normally.
- `WHILE` loops (#114): `WHILE !$done { ... }` repeats while the condition holds (must be true/false, like `IF`). Each round gets a fresh scope, so change an outer variable (`$done = true`) to exit.
- `BREAK` and `CONTINUE` (#114): work in both `FOR` and `WHILE`, always affecting the innermost loop. Using them outside a loop, or across a function or background-task boundary, is an error.
- Background function calls (#114): `LET $t: HANDLE = ASYNC CALL WORK("job")` runs a function in the background; `LET $o: STRING = AWAIT $t` waits and gives back its return value. Calls nest at most 64 deep, and going deeper fails with an error naming the function.
- Rust embedders (#114): host-side functions can be registered under the same UPPERCASE `CALL` names that script functions use; user-facing help output for them comes later.
- Explicit pipe handles (#114): `pipe:NAME` names a pipe without touching a stream (`LET $p: PIPE = pipe:log`), mirroring `env:KEY`. A fresh name registers on first use, so pipes can be declared before any `WITH_IO` mentions them.
- Variable pipe bindings (#114): `WITH_IO [stdout=$p]` / `[stdin=$p]` resolve a PIPE-typed variable against the live pipe registry when the step runs; undeclared, mistyped, or missing names are step-numbered errors. Pipes created, bound, or passed by variable inside functions are always script pipes: OS promotion never crosses a `CALL` boundary.
- `INSPECT($var)` (#114): snapshots a variable into a MAP with its declared type plus live details — pipe backend stats (`is_os_pipe`, `buffer_bytes`, `readers`, `writers`), task phase for handles — so scripts and fixtures can assert engine state directly.

### Fixed

- `$var = ...` reassignment inside `{ ... }` blocks (loop and function bodies) was silently ignored, so loop counters and `WHILE` exit flags never updated. Only top-level reassignment used to work.

### Changed

- [breaking] `LET` requires an explicit type, so `LET $x = ...` is now a parse error; reassignment is bare `$x = ...` and there is no `SET` keyword (a `SET ...` line fails with a hint); `FOR` variables require type tags; there is no `ENV` type; bare `$var` never reads the environment (use `env:KEY` or `{{ env:KEY }}`); command-reference Type cells show real types only (`$var` / `KEY=value` shapes display as the `STRING` they bind or resolve to).
- [breaking] plain strings no longer become pipes: `LET $p: PIPE = "log"` is now a TypeMismatch error even when a pipe of that name exists; use `pipe:log`.

### Dependencies

- Bump `cargo_metadata` 0.19.2 → 0.23.1.
- Bump `pest` 2.9.0 → 2.9.1.
- Bump `syn` 3.0.4 → 3.0.5.
- Bump `toml` 1.1.4+spec-1.1.0 → 1.1.5+spec-1.1.0.

## [0.11.0-alpha] - 2026-09-09

### Added

- Unified `LET` output capture: `LET $x = <sync command>` runs the command to completion and binds its exact stdout bytes into `$x` (no newline stripping; commands with no stdout bind `""`; non-UTF8 stdout is an error), spilling to a guarded temp file past 8 MiB instead of buffering unboundedly in memory.
- `LET $o = AWAIT $t` captures a background task's stdout into `$o`; bare `AWAIT $t` keeps its status semantics and now forwards the task's stdout to the parent stdout.
- Pipe backlog and capture share one spillable sink backed by `GuardedPath::tempdir` (PID-lock GC) instead of `std::env::temp_dir`, with the same 8 MiB spill / 100 MiB backlog-cap behavior; spills stay memory-only under Miri.
- `RUN ["exe", "arg", ...]` exec form: spawns the executable directly with no shell, so there is no shell expansion, globbing, redirection, or pipes; use it for portable commands. Elements accept quoted strings, bare words, `$var` / `$a.b`, and `CALL()`; quoted `{{ ... }}` templates interpolate per element while `\$` / `\{{` escapes pass through literally, and `;` / `//` inside elements stay literal. Guards and wrappers (`ASYNC`, `TIMEOUT`, `WITH_IO`) apply to both forms; `RUN []` is an error and shell `RUN <command...>` behavior is unchanged.
- `ProcessManager::run_argv` / `spawn_argv` for direct executable spawning across the `Shell`, `Mock`, and Miri `Synthetic` backends, plus documented `INHERIT_STDOUT_ENV_VAR` / `PROCESS_DEBUG_ENV_VAR` constants replacing hardcoded environment variable names.
- `WITH_IO` wrapping an `ASYNC` block whose body is a single `RUN`, guarded or not, now promotes the pipe to a zero copy OS kernel pipe: the producer child writes straight into the kernel and a concurrent `RUN` consumer reads straight out, with no copies through memory buffers. DSL consumers (`WRITE`, `READ`, ...) on a live name keep working through a bridged reader. All other shapes keep the in memory script pipe, so sequential fan in, keepers, DSL bodies, and host injected pipes behave exactly as before. Promotion is single producer single consumer by construction: a second producer or consumer on a live name fails deterministically instead of interleaving bytes. The consumer must run while the producer is alive, since output past the 64 KiB kernel buffer stalls until drained. Under Miri everything stays on script pipes with identical results for small payloads.

### Changed

- `LET $x = WITH_IO [stdin=pipe:p] <sync command>` now captures instead of failing; combining capture with an explicit `WITH_IO [stdout=pipe:...]` is a parse error since the capture sink owns stdout.
- Named `ASYNC` tasks no longer share the parent stdout writer: output is buffered per task and surfaces via `AWAIT` (forward), `LET $o = AWAIT $t` (bind), or end-of-pipeline reaping for tasks that are never awaited.
- Host Rust API only, scripts are unaffected: `CommandOptions.stdin` is now a `CommandStdin` enum instead of `Option<SharedInput>`. Rust embedders replace `stdin: Some(x)` with `stdin: CommandStdin::Stream(x)` and `stdin: None` with `stdin: CommandStdin::Null`. `CommandStdout` and `CommandStderr` gain matching host only `OsPipe` variants for direct kernel pipe handoff.

### Fixed

- `WITH_IO` docs describe both pipe modes: `ASYNC` single `RUN` pipelines use zero copy OS kernel pipes, sequential steps use script pipes (memory plus 8 MiB spill). The old "named pipes" and "without temp files" wording is removed.

## [0.10.0-alpha] - 2026-09-08

### Added

- Command reference examples demonstrating variable scoping: `ENV` and `LET` assignments inside a braced block revert when the block exits, and `EXPAND` `KEY=val` overrides shadow the environment for that call only.
- `WORKDIR` description now documents relative-to-current-directory resolution, `/` reset to the workspace root, and the sandbox guarantee.
- `ASSERT_*` descriptions now document abort-on-mismatch failure semantics, plus a new `ASSERT_FILE --hash` example.
- Declared argument types are mechanically enforced: static literals type-check at lower time and variables/templates validate on their resolved values at runtime. `SLEEP`/`TIMEOUT` accept dynamic durations (`SLEEP $d`, `TIMEOUT $d`) instead of freezing literals at parse.
- `COPY --from-current-workspace` reference example.
- docs-gen exits non-zero when any target fails to render, with a regression test pinning the behavior.

### Changed

- [docs-gen] READMEs are now assembled from a master template per document: the section order you see in the template file is the order you get in the README. Sections shared between documents live in one file and are pulled in by name, and a misspelled section name fails the build instead of silently rendering wrong docs. Two doc-only renames came along with it: every fragment now ends in `.md.tmpl`, and the `oxdock-build` fragment with parens in its name became `usage-build-rs.md`.

### Fixed

- `EXIT` with a non-integer code is now an error instead of silently exiting 0.
- Trailing positionals beyond a command's declared arity fail lowering instead of being silently discarded; tail-joining commands (`ECHO`, `WRITE`/`APPEND` contents, `ASSERT_FILE` expected text, `ASSERT_STDOUT`, `EXPAND` overrides, `INHERIT_ENV` keys) declare variadic `Rest` args so legitimate multi-word use keeps working.
- Command reference argument/flag tables escape `|` in type strings (e.g. `SNAPSHOT|LOCAL`), which previously split the WORKSPACE row into extra columns on strict Markdown renderers.
- `SLEEP` summary reworded from "Sleep without spawning a shell" to "Pause execution for a duration".

## [0.9.0-alpha] - 2026-09-07

### Added

- `docs-gen` rebuilt as a general-purpose doc engine: ordered `template` / `read` / `glob` / `text` stages executed as pure OxDock DSL (`$var` bindings only, no hand-built AST), config-driven targets discovered from each crate's `.oxdock/template` directory, and plugin data providers (`command-ref`, `cargo-metadata`) with per-target value overrides.
- Sparse `target.json` files (just `name`/`out`) synthesize stages from the target directory layout (`header.tmpl`, verbatim `fragments/*.md`, expanded `fragments/*.tmpl`, `footer.tmpl`); bespoke targets declare full stages.
- Generated command reference shared three ways from one provider: root README, `oxdock` README, and rustdoc includes (`oxdock/docs/command_reference.md`, `crates/oxdock-parser/docs/command_reference.md`).
- Shared embed example consumed by both the root and `oxdock` READMEs from a single canonical file.
- Master-template targets: order comes from `{{ $files.group.stem }}` include positions in an `output.tmpl` document instead of a managed JSON stage list (verbatim unless `.tmpl`, which expands); literal document prose expands with the values context.

### Fixed

- Quoted values with spaces parse identically in every command: `ENV SET_FORTH="outer scope"` stores `outer scope` instead of truncating, and `EXPAND tmpl KEY="a b"` no longer fails with "accepts at most one path".
- `KEY=$var` env values and `EXPAND` overrides evaluate the variable (parity with `ECHO $var`); `KEY="{{ $var }} tail"` interpolates with the literal tail kept.
- Multi-assignment lines split uniformly (`EXPAND K1=$x K2=$y` yields two overrides); `ENV` with more than one assignment is a precise error instead of silently merging or dropping values.
- `$var` mixed into `ECHO` / `RUN` / `WRITE` tails is preserved instead of silently dropped (`ECHO $x hello` keeps the value).
- Both `"` and `'` quotes strip in `ENV` values (previously `"` only), and values split on the first `=` (`KEY=a=b` stores `a=b`).
- `GLOB()` patterns containing `..` match nothing instead of traversing outside the sandbox root; every glob result is validated against the workspace boundary.
- `GLOB()` lists sandbox contents on Windows (verbatim `\\?\`-prefixed roots no longer yield empty results).
- Windows PID liveness probe treats `ERROR_ACCESS_DENIED` as alive (parity with Unix `EPERM`), so tempdir cleanup never reaps another live process's directories.

### Changed

- `ENV` / `EXPAND` reference docs rewritten: what a template is, placeholder namespaces and precedence, override value rules, and runnable proof examples for every value form.
- `FOR` / `LET` / `ECHO` reference docs enriched (`GLOB("*")` quoting rule and end-to-end example, expression-only `LET` right-hand side, variable `ECHO` forms, piped-stdin `EXPAND`).

## [0.8.0-alpha] - 2026-09-05

### Added

- `EXPAND` command for template expansion of a file or stdin to stdout, with `KEY=val` overrides alongside `{{ env:KEY }}` interpolation.
- `ASYNC` / `AWAIT` / `CANCEL` for background tasks, including block form and `LET $t = ASYNC { ... }` handles.
- `TIMEOUT <duration> <command|block>` and `SLEEP <duration>` for deadline control and delays.
- `READ_LINE $var` for line-oriented reads into a variable.
- `FOR` (value and key-value forms), `IF` / `ELSE IF` / `ELSE`, and `LET` / `ASSIGN` with expression support (`==` / `!=`, `!` negation, `&&` / `||`, `GLOB(...)`).
- Guard expressions: `!` / `not(...)`, `any(...)` / `all(...)`, `eq(...)` / `neq(...)`, `bool:<val>`; `[guard]` prefixes on `LET` / `ENV` / `WORKDIR` / `WORKSPACE` blocks.
- Unified block scoping for braced blocks (`IF`, `FOR`, `TIMEOUT`, `ASYNC`, `WITH_IO`) with scope unwind on nested `EXIT`.
- `oxdock` facade crate as the canonical entry point; bare `cargo run` launches the CLI.
- CLI `--help` / `-h` usage output, positional script paths, and `-` / `--script -` stdin handling.
- `oxdock!` proc-macro for inline DSL with `#var` host interpolation, including `FOR` / `LET` blocks and `GLOB(#var)`.
- `WorkspaceFs::open_read` / `open_write` / `open_append` streaming file I/O across Host, Miri, and Mock backends.

### Changed

- Data pipeline handlers (`WRITE` / `APPEND`, `EXPAND`, `HASH_SHA256`, `ASSERT_STDOUT`) stream in fixed-size chunks instead of buffering whole inputs.
- `ASSERT_STDOUT` uses bounded per-step matching instead of an unbounded stdout log; windows are re-expanded on `ENV` / `INHERIT_ENV` mutations.
- `RUN_BG` semantics superseded by `ASYNC` task handles with `AWAIT` / `CANCEL`; `RAW_WRITE` superseded by `{{ env:KEY }}` interpolation.
- Per-arg quoting tracked via `Arg::String` / `Arg::Expr` (quoted `--flags` stay positional).
- `Guard` inversion replaced by combinable `not()` / `!` and `eq` / `neq` / `bool` guards.
- Single-site command registry generating step kinds, lowering, and metadata; unknown-command errors include structural and casing hints.
- Crate renames: `oxdock-buildtime-helpers` to `oxdock-build`, `oxdock-buildtime-macros` to `oxdock-macros`; `embed!` / `prepare!` to `oxdock_embed!` / `oxdock_prepare!`.
- Docs generated from the command registry; `pulldown-cmark` replaces the custom markdown parser.
- `spawn_interactive_shell` moved to `oxdock-process`; CLI runner is a thin delegate.
- Test layout collapsed to single integration binaries per crate with a `slow-integration` feature gate.
- `oxdock-fs` path handling normalized for Windows CI parity.
- Bump `syn` 2.0.119 → 3.0.4.

### Removed

- `RUN_BG` command (use `ASYNC`); `RAW_WRITE` command (use interpolation).
- Old `oxdock-buildtime-helpers` / `oxdock-buildtime-macros` crate names and bare `embed!` / `prepare!` macro names.
- Unbounded `ExecState::stdout_log`; legacy `expand_with_lookup`; custom markdown parser; `DocSpec` in `docs-gen`; orphaned `oxdock-process` `test_utils` module.

### Fixed

- Template `}}` split across chunk boundaries is detected; empty input preserves pending expansion state.
- `open_append` on the Miri backend appends instead of overwriting from position 0.
- `ASSERT_STDOUT` falls through to step-scope matching only on empty stdin; error output includes buffered content for debugging.
- Long-needle assertions no longer truncate history prematurely.
- Unknown-command diagnostics suggest structural statements and correct casing.
- Nested `EXIT` unwinds `LET` / `ENV` / `WORKDIR` / `WORKSPACE` scopes without leaking.
- `CANCEL` on completed tasks and double-`CANCEL` succeed without affecting unrelated tasks; `TIMEOUT` kills only the timed-out task.

## [0.7.0-alpha] - 2026-08-27

### Refactoring

- **oxdock-core**: Split `exec.rs` into focused modules: `handlers`, `fs_ops`, `io`, `pipe`, `state`, `steps`, and `tests` for better maintainability.
- **oxdock-process**: Split `lib.rs` into `builder`, `shell`, `child`, `contract`, `expand`, `shell_manager`, `synthetic`, and `builtin_env` modules.

### Added

- `APPEND` command for cross-platform append-only file writes (ideal for GitHub Actions `$GITHUB_OUTPUT`, `$GITHUB_ENV`, `$GITHUB_STEP_SUMMARY`).
- GitHub Actions Integration section in README documenting `ECHO`, `RUN`, and `APPEND` patterns for workflow commands.
- Markdown DSL parsing support (`oxdock-parser/src/markdown.rs`).
- `OXDOCK_EMBED_FINGERPRINT_SALT` environment variable for cache busting.
- `ASSERT_STDOUT` and `ASSERT_ABSENT` command prototypes.
- Docs conformance tests and packaging invariant tests.
- Expanded README with comprehensive documentation.

### Fixed

- Fuzz parity test failure: filter out strings that fail `proc_macro2` lexing instead of panicking.

### Dependencies

- Bump `anyhow` 1.0.100 → 1.0.104.
- Bump `libc` 0.2.178 → 0.2.189.
- Bump `libtest-mimic` 0.8.1 → 0.8.2.
- Bump `line-ending` 1.5 → 1.5.1.
- Bump `pest`/`pest_derive` 2.8.4 → 2.9.0.
- Bump `proc-macro2` 1.0.103 → 1.0.107.
- Bump `proptest` 1.9.0 → 1.11.0.
- Bump `quote` 1.0.42 → 1.0.47.
- Bump `sha2` 0.10.9 → 0.11.0 (with API migration).
- Bump `syn` 2.0 → 2.0.119.
- Bump `tempfile` 3.24.0 → 3.27.0.
- Bump `toml_edit` 0.24.0 → 0.25.13.
- Update all transitive dependencies via `cargo update`.
