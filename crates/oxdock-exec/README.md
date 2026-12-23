# oxdock-exec

Bound-only executor for OxDock: runs sealed binder programs with zero parser dep.

> Part of the [OxDock](https://github.com/jzombie/rust-oxdock) workspace.

Bound-only executor for OxDock: the step that runs sealed
binder programs with no parser in scope. Its manifest lists no
`oxdock-parser` dep, so a raw step loop fails to compile. Sealed
constructors stay private to the binder, so fabricated programs
fail on privacy.

See [rustdoc](https://docs.rs/oxdock-exec/0.56.0-debug/) for the item-level API.

```oxdock
# Executor input is always bound: plain values run unchanged.
LET $n: INT = 21 * 2
ASSERT_EQ $n 42

# No raw spelling reaches dispatch: tags resolve before this crate runs.
LET $s: STRING = "bound"
ASSERT_EQ $s "bound"
```


## Design notes

Bound-only executor for OxDock.

This crate runs sealed binder programs minted by `oxdock-binder`
and never names the parser crate, so only bound programs can
reach dispatch.

## License

`oxdock-exec` is distributed under the terms of the [Apache License (Version 2.0)](https://github.com/jzombie/rust-oxdock/blob/main/LICENSE).
