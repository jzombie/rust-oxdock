# xtask

Workspace task runner: small build and maintenance chores as compiled OxDock scripts, including rebuilding rendered documentation.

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

This README deliberately carries no executed `oxdock` fence:
the chore rewrites READMEs in place, so running it during
conformance would mutate the very tree the parallel docs
tests read. The shell form above is the runnable proof, run
by hand.

## License

`xtask` is distributed under the terms of the [Apache License (Version 2.0)](https://github.com/jzombie/rust-oxdock/blob/main/LICENSE).
