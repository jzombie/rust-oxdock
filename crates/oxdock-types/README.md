# oxdock-types

Leaf DSL value and type vocabulary for OxDock: values, tags, guards, and naming constants with zero parser or runtime deps.

> Part of the [OxDock](https://github.com/jzombie/rust-oxdock) workspace.

Leaf DSL value and type vocabulary for OxDock: the words scripts
compute with, the tags that describe them, and the guards that gate
steps, plus the naming constants both sides spell identically.
Dependency-light by design, so the Cargo DAG lock from issue 373
holds: the executor cannot name the parser because it only ever sees
these leaf types.

See [rustdoc](https://docs.rs/oxdock-types/0.51.0-alpha/) for the item-level API.

```oxdock
# Grouped integers read like their plain spelling.
LET $n: INT = 1_000_000
ASSERT_EQ $n 1000000

# Durations parse from tokens and compare as durations.
LET $a: DURATION = 90s
LET $b: DURATION = 90000ms
ASSERT_EQ $a $b
```

## License

`oxdock-types` is distributed under the terms of the [Apache License (Version 2.0)](https://github.com/jzombie/rust-oxdock/blob/main/LICENSE).
