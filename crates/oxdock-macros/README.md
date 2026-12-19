# oxdock-macros

Proc macros for OxDock: compile-time embedding, runtime AST construction, and DSL processing.

> Part of the [OxDock](https://github.com/jzombie/rust-oxdock) workspace.

Three macros cover the three ways to use the DSL: `oxdock_embed!` runs a script at compile time and ships the artifacts inside the binary, `oxdock_prepare!` runs the same script without emitting a runtime module, and `oxdock!` builds an inline script into a `Vec<Step>` for runners like `run_steps_with_context_result`. Use `#var` in `oxdock!` to inject Rust values. DSL variables keep their `$var` form.

See the parent repository for the DSL reference and examples: the macros run the same OxDock DSL used by the `oxdock` CLI.


## Design notes

[OxDock](https://github.com/jzombie/rust-oxdock)'s primary user-facing contract: declarative build scripts written
inline, directly alongside Rust code.

```rust
use oxdock_macros::oxdock_embed;

// Side effect, visible on every test run: expanding this
// materializes assets plus `.oxdock_hash` into `prebuilt/`.
// `out_dir` resolves under the package manifest directory
// (`CARGO_MANIFEST_DIR`) and must stay there: absolute paths
// and parent escapes fail containment. Set `OXDOCK_EMBED_DEBUG=1`
// to log the materialization directory.
oxdock_embed! {
    name: DemoAssets,
    script: {
        WORKDIR /
        WRITE hello.txt hi
    },
    out_dir: "prebuilt",
}

fn main() {
    let file = DemoAssets::get("hello.txt").expect("hello.txt must be embedded");
    assert_eq!(file.data.as_ref(), b"hi");
}
```

The DSL executes through the hardened guarded engine (`oxdock-core` +
`oxdock-fs`): every path stays sandboxed, subprocess lifecycle is tracked,
and panics are isolated into `compile_error!` streams.

Caching treats the script as a pure function of its declared inputs:
a content fingerprint of the script, its statically discoverable
inputs, and every referenced environment variable is stored in
`<out_dir>/.oxdock_hash`. Matching fingerprints skip re-execution entirely;
any drift rebuilds. The fingerprint key is the user-relative staging
name rather than an absolute path, so a staging tree copied to
another machine still validates. Tracked inputs are the script text,
files named by read-like steps, and referenced env values: external
toolchains behind `RUN` (an `npm run build`, a compiler) are opaque,
so their sources never invalidate the cache. Scripts must be
byte-deterministic for validation to hold. `OXDOCK_EMBED_FORCE_REBUILD=1`
bypasses a valid cache; `OXDOCK_EMBED_FINGERPRINT_SALT=<salt>` shifts
the digest and forces exactly one rebuild. `oxdock_prepare!` shares this
contract and emits no runtime module.

## License

`oxdock-macros` is distributed under the terms of the [Apache License (Version 2.0)](https://github.com/jzombie/rust-oxdock/blob/main/LICENSE).
