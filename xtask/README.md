# xtask

Workspace task runner: small build and maintenance chores as compiled OxDock scripts.

> Part of the [OxDock](https://github.com/jzombie/rust-oxdock) workspace.

Workspace task runner for build and maintenance chores. Each
chore is a compiled OxDock script embedded in the binary with
the `oxdock!` macro (see `src/main.rs`): the macro captures
the DSL steps at compile time, and the binary runs them
through the core runner from the workspace root it discovers
at startup.

The current chore rebuilds the rendered documentation:
running the binary executes the embedded script, which
announces itself and runs `oxdock-render` so every generated
README and reference matches its templates. New chores land
as additional compiled steps in `main.rs`, beside the script
they replace, so a chore never needs shell glue outside the
binary.

Run it from anywhere in the workspace:

```sh
cargo run -p xtask
```

Run the task runner and check its compiled chore starts.

```oxdock
IMPORT [STD]

INHERIT_ENV [CARGO_MANIFEST_DIR]

# Locate the workspace manifest from the crate layout.
LET $manifest_dir: STRING = TEXT_REPLACE("{{ env:CARGO_MANIFEST_DIR }}", "\\", "/")
LET $root: STRING = TEXT_TRIM_SUFFIX($manifest_dir, "/crates/oxdock-logic-tests")

# Run the task runner: its compiled chore rebuilds rendered docs.
LET $out: PIPE
WITH_IO [stdout=$out] RUN ["cargo", "run", "--quiet", "--locked", "--manifest-path", "{{ $root }}/Cargo.toml", "-p", "xtask"]

# The chore announces itself before rendering.
WITH_IO [stdin=$out] READ_LINE $line
ASSERT_CONTAINS $line "building docs"
```

## License

`xtask` is distributed under the terms of the [Apache License (Version 2.0)](https://github.com/jzombie/rust-oxdock/blob/main/LICENSE).
