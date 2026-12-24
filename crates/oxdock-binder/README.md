# oxdock-binder

Compile-time binder for OxDock: consumes parser steps and mints sealed bound programs with zero runtime deps.

> Part of the [OxDock](https://github.com/jzombie/rust-oxdock) workspace.

Compile-time binder for OxDock: the step in the pipeline that
turns parsed steps into sealed bound programs. Constructors stay
inside this crate, so only the binder can mint programs. The
executor receives sealed handles plus read-only views, never raw
steps.

See [rustdoc](https://docs.rs/oxdock-binder/0.57.0-alpha/) for the item-level API.

```oxdock
# Binder input stays parser shaped: plain steps bind cleanly.
LET $n: INT = 2
ASSERT_EQ $n 2

# Sealed output stays executor shaped: bound views run to the same value.
LET $m: INT = 40 + 2
ASSERT_EQ $m 42
```


## Design notes

Compile-time binder for OxDock.

This crate consumes parser steps and mints sealed bound programs.
Constructors stay `pub(crate)` to this crate, so only the binder
can create bound handles. Read-only views are public for the
executor. It owns `CompileEnv` and bind inputs instead of
`ExecState`. It never depends on `oxdock-process` or `oxdock-pty`:
that direction is load bearing for the Cargo DAG lock in issue 373.

## License

`oxdock-binder` is distributed under the terms of the [Apache License (Version 2.0)](https://github.com/jzombie/rust-oxdock/blob/main/LICENSE).
