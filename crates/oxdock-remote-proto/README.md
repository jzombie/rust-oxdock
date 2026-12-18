# oxdock-remote-proto

Contract for OxDock sealed remote execution: stable muxio method names, content-derived protocol digest, and handshake types.

> Part of the [OxDock](https://github.com/jzombie/rust-oxdock) workspace.

Contract for OxDock sealed remote execution (`REMOTE` blocks). A small stable
method set carries the whole session at block granularity, with no per-command
RPC. A content-derived protocol digest gates the handshake, so contract edits
take effect without manual versioning. Control types cover session setup and
the result envelope. Tar helpers stream declared file transfers with
fail-closed path sanitation under the active root.

On the wire the session is framed sections: a JSON fetch descriptor,
the declared files as a guarded tarball, the script as UTF-8 source
text, then live stdin. The script leg carries rendered DSL source,
not a serialized AST: header values render to `LET` source lines
(non-renderable types bail before anything ships) and the guest
re-parses and re-validates before running. Stdout and stderr stream
live during the run while the closing result envelope carries content
hashes.

Dependency-light by design for use from the network plugin, the guest serve
loop, and test harnesses. Filesystem application stays with the caller under
guarded containment, and execution isolation stays with the operator and OS.


## Design notes

Contract for OxDock sealed remote execution (`REMOTE` blocks).

Three stable muxio methods (`methods`), a content-derived protocol
digest (no manual version), JSON control types (`types`), and the
chunk/exclusion constants both ends enforce. Dependency-light by design
(`serde`, `serde_json`, `sha2`, `muxio-rpc-service`, plus the
leaf `oxdock-utils` for digest hex):
usable from the NET plugin, the guest serve loop, and minimal test
harnesses. Never depends on `oxdock-core`, `oxdock-parser`, or
`oxdock-fs`, so filesystem application stays with the caller under
[GuardedPath](https://github.com/jzombie/rust-oxdock) containment.

Streaming tarball pack/unpack and byte digests live in
`oxdock-utils`, shared with local archive commands: the wire format
stays identical because both ends call the same code, without core
depending on this contract.

Security split, enforced by construction here and documented for both
ends: the filesystem boundary is OxDock's domain (every entry resolves
under the active root; `..`, absolute paths, and outward symlinks abort
extraction), while execution isolation is the operator/OS domain (run
`oxdock --remote-serve` under a restricted UID, container, or ephemeral
VM; OxDock never claims otherwise).

## License

`oxdock-remote-proto` is distributed under the terms of the [Apache License (Version 2.0)](https://github.com/jzombie/rust-oxdock/blob/main/LICENSE).
