# oxdock-utils

Shared leaf utilities for OxDock: streaming tarball pack/unpack, SHA-256 hex digests, and other dependency-light helpers used across crates.

> Part of the [OxDock](https://github.com/jzombie/rust-oxdock) workspace.

Small shared leaf utilities for OxDock: dependency-light helpers used
by more than one crate, kept in one place so a single helper never
costs a new crate. New one-off utilities land here as modules; the
crate stays a leaf (third-party deps only, never workspace crates), so
anything can depend on it without a cycle.

- `tar`: streaming tarball pack/unpack over caller-held handles, with
  sanitized member paths and write-through integrity. Backs local
  `ARCHIVE` / `UNARCHIVE` and remote declared transfers from the same
  code, with no filesystem access of its own.
- Digests: canonical hex over raw bytes (`sha256_hex`), over
  already-finalized digests (`hex_encode`), and over re-read streams
  (`hash_stream`, yielding hex plus length), so the encoding cannot
  drift between one-shot hashes, streaming hashers, and tests.

See rustdoc for the item-level API.


## Design notes

Small shared leaf utilities for OxDock.

Dependency-light helpers used by more than one crate live here, so a
single helper never costs a new crate: new one-off utilities land as
modules. The crate stays a leaf (third-party deps plus the
dependency-free diagnostics transport only, never workspace crates
with their own dependencies), so anything can depend on it without a
cycle.

Current residents: streaming tarball pack/unpack (`tar`, shared by
local archive commands and remote declared transfers alike) and the
canonical SHA-256 hex digest (`sha256_hex`).

Handles, never bytes: the tar helpers take caller-held readers and
stage archives in spill files, so memory stays flat at chunk size
whether moving 1 MiB or 100 GiB. This crate never touches the
filesystem, so every consumer applies entries through its own
containment (core through `GuardedPath`, the remote ends through
their own roots).

Split out of `oxdock-remote-proto` so local jobs share one
implementation without depending on the remote wire contract: the
proto crate keeps only the muxio methods, handshake types, and
protocol digest.

The only workspace dependency is the dependency-free diagnostics
transport (`oxdock-diagnostics`), which cannot introduce a cycle.

## License

`oxdock-utils` is distributed under the terms of the [Apache License (Version 2.0)](https://github.com/jzombie/rust-oxdock/blob/main/LICENSE).
