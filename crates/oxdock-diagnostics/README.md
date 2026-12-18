# oxdock-diagnostics

Unified keyed diagnostics for OxDock DSL, typing, and CLI: one constructor per user-facing error, stable keys, whole-sentence templates.

> Part of the [OxDock](https://github.com/jzombie/rust-oxdock) workspace.

Generic keyed diagnostic transport for OxDock: stable dotted `key`
(for example `dsl.alias.duplicate_on_field` or `cli.feature_required`),
structured fields, optional span and hint, and an optional chained
source. No translation framework.

The crate owns only the transport, never domain templates. Each
template lives once with its owner:

- DSL spelling diagnostics live in `oxdock-parser/src/diagnostics.rs`
  (`dsl.spelling.*`, `dsl.alias.*` arity).
- DSL typing diagnostics live in
  `oxdock-core/src/exec/diagnostics.rs` (`dsl.map.*`,
  `dsl.alias.*` uniqueness).
- CLI diagnostics live in `oxdock-cli/src/errors.rs` (`cli.*`).

Rules:

- Call sites pass structured fields, never `format!` strings. The
  template lives once inside its owning constructor.
- Constructors take decoded fields, never raw mid-parse text. The
  transport sanitizes the internal `WS_SENTINEL` (`\u{1f}`) to a space,
  so untrusted input can never crash a release build. Tests assert the
  absence of the marker via `assert_no_internal_encodings`.
- The crate stays dependency-light (std only, never workspace crates),
  so parser, core, and CLI can all depend on it without a cycle.
  Conversion into `anyhow::Error` happens at call sites via
  `anyhow::Error::new`, never here. `Error::source` preserves chains
  across I/O, filesystem, process, and network boundaries.

See rustdoc for the item-level API.


## Design notes

Generic keyed diagnostics for OxDock.

This crate owns only the transport: a stable dotted `key`, a rendered
message, structured fields, an optional span and hint, and an optional
chained source. It owns no domain templates.

Domain constructors live with their owners:

- DSL spelling diagnostics live in `oxdock-parser`
  (`dsl.spelling.*`, `dsl.alias.*` arity).
- DSL typing diagnostics live in `oxdock-core`
  (`dsl.map.*`, `dsl.alias.*` uniqueness).
- CLI diagnostics live in `oxdock-cli/src/errors.rs` (`cli.*`).

Rules:

- Call sites pass structured fields, never `format!` strings. Each
  template lives once inside its owning constructor.
- Constructors take decoded fields, never raw mid-parse text. The
  transport sanitizes the internal boundary marker (`\u{1f}`) to a
  space so untrusted input can never crash a release build through
  this path. Tests assert the absence of the marker via
  `assert_no_internal_encodings`.
- The crate stays dependency-light (std plus `Arc`, never workspace
  crates) so parser, core, and CLI can all depend on it without a
  cycle. Conversion into `anyhow::Error` needs no local impl:
  `anyhow`'s blanket `From<E: StdError + Send + Sync + 'static>`
  already covers `Diagnostic`, so `?` and `.into()` carry keyed
  diagnostics into not-yet-migrated `anyhow::Result` signatures
  with the message and chain intact. New fallible signatures
  should return `DiagnosticResult` instead.

## License

`oxdock-diagnostics` is distributed under the terms of the [Apache License (Version 2.0)](https://github.com/jzombie/rust-oxdock/blob/main/LICENSE).
