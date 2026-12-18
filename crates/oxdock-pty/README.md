# oxdock-pty

Shared pseudo-terminal pump for OxDock: spawn under a pty, pump pipes through the master, apply resizes, drain to quiescence.

> Part of the [OxDock](https://github.com/jzombie/rust-oxdock) workspace.

Shared pseudo-terminal pump. One blocking call spawns a child under a
pty sized from a shared cell, pumps caller bytes through the master,
follows window changes, drains the console to quiescence, and reports
the exit code. Local `WITH_IO [tty]` runs and the SSH plugin's remote
terminal sessions share this pump instead of reimplementing it.

The crate owns threads and OS handles but no run model: callers pass
plain byte sources and sinks plus a size source and get a blocking
call back. It never touches `oxdock-core`, `oxdock-process`, or any
pipe backend, keeping the sync core and its Miri story untouched.
Miri cannot allocate a real pty, so tests that spawn one live with
the callers under `ignore`; everything here is either pure or
constructor-only.


## Design notes

Shared pseudo-terminal pump for OxDock.

Spawns a child under a pty, pumps caller bytes through the master,
applies resizes, drains to quiescence, and reports the exit code.
Used by local `WITH_IO [tty]` runs and the SSH plugin's remote
terminal sessions alike, so both share one pump, one drain policy,
and one ConPTY handshake.

The crate owns threads and OS handles but no run model: callers
supply plain byte sources and sinks plus a size source, and get a
blocking call back. It never touches `oxdock-core`, `oxdock-process`,
or any pipe backend, keeping the sync core and its Miri story
untouched. Miri cannot allocate a real pty, so tests that spawn one
live with the callers under `ignore`; everything here is either
pure or constructor-only.

## License

`oxdock-pty` is distributed under the terms of the [Apache License (Version 2.0)](https://github.com/jzombie/rust-oxdock/blob/main/LICENSE).
