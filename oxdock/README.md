# OxDock

**OxDock is a Dockerfile-inspired DSL for native builds, multi-node pipelines, and sealed remote execution.**

Bash gives you strings and exit codes. OxDock gives you [typed values](https://github.com/jzombie/rust-oxdock#value-types), [guarded paths](https://github.com/jzombie/rust-oxdock#workspaces--filesystem), [managed pipes](https://github.com/jzombie/rust-oxdock#transport-pipes), and identical behavior on Linux/macOS/Windows (the things you'd re-implement badly in every growing bash script). And with hot-loading [MCP tooling](https://github.com/jzombie/rust-oxdock#mcp-hosting), *English-to-OxDock* just skips the boilerplate of getting there. [Workspaces](https://github.com/jzombie/rust-oxdock#workspaces--filesystem) (`SNAPSHOT`, `LOCAL`, `CACHE`, `SYSTEM`) and [scoped blocks](https://github.com/jzombie/rust-oxdock#guards-and-scoped-blocks) with [selective environment inheritance](https://github.com/jzombie/rust-oxdock#selective-environment-inheritance) give every run an isolated root that reverts on scope exit. When plain shell is the right tool, [`RUN`](https://github.com/jzombie/rust-oxdock#run) still reaches it, and [platform guards](https://github.com/jzombie/rust-oxdock#platform-guards) keep the OS-specific bits fenced: the two combine instead of competing.

Unlike Docker's Linux-VM requirement on non-Linux hosts, OxDock runs directly on Linux, macOS, and Windows. Execute scripts on bare metal, inside containers, or dispatched across remote machines simultaneously. No daemons. No hypervisors. See [Containers as orchestrated steps](#containers-as-orchestrated-steps).

Platform gating selects OS-specific steps, and remote targets bind over any stdio transport. Only RUN touches the host shell.

The syntax is line-oriented with optional semicolon terminators and a static type system checking scripts before the first step runs. Plain Rust functions become script functions with one attribute: `#[oxdock_func]` exports them into namespaced modules scripts call as `DEMO::NAME(...)`. See [Extending OxDock from Rust](#extending-oxdock-from-rust).

[Documentation](https://docs.rs/oxdock/0.62.0-alpha/oxdock/)

Add it to your Rust build with `cargo add oxdock@0.62.0-alpha`, or install the standalone runner with `cargo install oxdock@0.62.0-alpha`.

### Run a script with the CLI

```sh
oxdock <PATH>
```

New here? [`hello.oxfile`](https://github.com/jzombie/rust-oxdock/blob/main/hello.oxfile) demonstrates guards, `ENV`, and native commands, and verifies itself with assertions: `oxdock hello.oxfile` from a checkout runs it green.

OxDock scripts automate build-time work: creating files, snapshotting
workspaces, verifying artifacts with native assertions. You run them
two ways off the same core: embedded in your build with macros, or as
standalone processes with the CLI.

This crate is the front door. It re-exports the CLI runner (enabled by
default) and the build macros (always available), so most users only
ever depend on `oxdock`. The default features carry every CLI module
(`NET`, `SSH`, `MARKDOWN`, plus `--mcp` hosting); minimal builds go
through `oxdock-cli` with `--no-default-features`.

# DSL Reference

> **Prototype status**: OxDock is still being prototyped. DSL syntax and Rust APIs may change without deprecation warnings until the first stable release.

Scripts are sequences of instructions, one per line (`;` separates two; quoted separators stay literal). Instructions may be prefixed with **guards** (`[...]`) that decide whether they run, and grouped into **scoped blocks** (`{ ... }`). The language is defined by the parser in [`crates/oxdock-parser/src/parser.rs`](https://github.com/jzombie/rust-oxdock/blob/main/crates/oxdock-parser/src/parser.rs), fed by the two context-free lexers in [`crates/oxdock-parser/src/tok.rs`](https://github.com/jzombie/rust-oxdock/blob/main/crates/oxdock-parser/src/tok.rs): one parser serves string scripts and braced-macro token streams alike.

## Lexical structure

- **Commands are uppercase** and case-sensitive: `WORKDIR`, not `workdir`. Lowercase or mixed-case spellings are parse errors with an uppercase hint.
- One instruction per line; a semicolon (`;`) splits multiple instructions on a single line.
- Paths and arguments use forward slashes (`/`) for portability (see [Path Separators](#path-separators)).
- Scripts start with host-mirrored essentials (`PATH`, `HOME`, temp bindings, loader anchors); anything beyond those needs `INHERIT_ENV` to opt specific keys in (see [Selective environment inheritance](#selective-environment-inheritance)).

### Declared variable types

Every variable binding declares its type at the binding site. `LET $name: TYPE = ...` creates the binding, `$name = ...` mutates it, and bodies use the bare `$name` reference. The leading `$` keeps mutation distinct from `KEY=value` command assignments. Repeating `LET` for the same name in the same scope is a redeclaration error. Loop variables are declared the same way: `FOR $item: STRING IN ...`. Valid types: scalars (`STRING`, `INT`, `FLOAT`, `BOOL`, `DURATION`, `PATH`), handles (`PIPE`, `HANDLE`, `SEMAPHORE`, `PERMIT`), `ANY`, and rendered shapes (`LIST<STRING>`, `MAP<name: STRING, age: INT>`, arbitrary nesting, spacing insignificant). Bare `LIST` and `MAP` are runtime words, never declarations: unknown collections declare `LIST<ANY>` and `MAP<ANY>`. A field with a `?` suffix is optional (`MAP<held: BOOL, permit?: PERMIT>`): missing optional keys pass, missing required keys fail. `TYPE NAME = <shape>` binds one immutable name per run that every declaration form accepts.

```oxdock
LET $count: INT = 1
$count = 2
LET $msg: STRING = hello

FOR $item: STRING IN ["a", "b"] {
    ECHO "{{ $item }}"
}

WRITE count.txt "{{ $count }}"
LET $c: STRING = READ count.txt
ASSERT_EQ $c "2"
```

Shapes enforce at the binding: a bad element fails naming its position.

```oxdock
# A list of shaped records and an inline record bind shaped values.
LET $ms: LIST<MAP<a: INT>> = [{a: 1}]
LET $p: MAP<name: STRING, age: INT> = {name: "x", age: 3}
ASSERT_EQ $p.name "x"

# TYPE binds one reusable name; uses enforce structurally.
TYPE PERSON = MAP<name: STRING, age: INT>
LET $q: PERSON = {name: "y", age: 4}
LET $team: LIST<PERSON> = [$q]
LET $n: STRING = $team.0.name
ASSERT_EQ $n "y"
```

The `env:KEY` expression reads the script environment into a plain value. A `$var` reference never reads the environment, even when the names match:

```oxdock
ENV FOO="bar"
LET $e: STRING = env:FOO
WRITE env.txt "{{ $e }}"
LET $v: STRING = READ env.txt
ASSERT_EQ $v "bar"
```

Three spellings read distinct stores. `$name` reads a binding, whether `LET` or `CONST`; `env:KEY` reads script env; bare words never read a binding. Bare words stay literal text in command arguments (and fail elsewhere, naming the `$` form to use). `RUN` shell words stay literal too, so only `{{ $name }}` templates read bindings there.

```oxdock
# LET bindings read through the dollar sigil.
LET $note: STRING = "let-hello"
ECHO $note
ASSERT_CONTAINS stdout "let-hello"

# Script env reads through the env prefix.
ENV DOC_MOOD="env-hello"
ECHO env:DOC_MOOD
ASSERT_CONTAINS stdout "env-hello"

# Bare words stay literal in command arguments.
CONST $BADGE: STRING = "const-hello"
ECHO BADGE
ASSERT_CONTAINS stdout "BADGE"

# CONST reads sigiled, like LET.
ECHO $BADGE
ASSERT_CONTAINS stdout "const-hello"

# CONST reads through templates.
ECHO "{{ $BADGE }}"
ASSERT_CONTAINS stdout "const-hello"

# CONST reads sigiled in expression positions.
LET $badge: STRING = $BADGE
ASSERT_EQ $badge "const-hello"

# RUN keeps shell words literal, so only templates read CONST.
LET $raw: STRING = RUN echo BADGE
ASSERT_CONTAINS $raw "BADGE"

# RUN reads CONST through templates.
LET $cooked: STRING = RUN echo "{{ $BADGE }}"
ASSERT_CONTAINS $cooked "const-hello"
```

### Functions and commands

Parentheses mark the boundary between computing a value and running a pipeline step. Builtin functions (`INSPECT`, `LOAD_TOML`, `LOAD_JSON`, `GLOB`, `INT`, `FLOAT`, `PATH_TYPE`) evaluate to an in-memory value and never write to standard output. They compute or query (`Value::Map`, `Value::String`, `Value::Int`, `Value::Float`, `Value::List`) with zero stream side effects, so they appear only where values are expected: on the right-hand side of `LET`, inside `IF` conditions, or nested in other calls. Commands (`READ`, `ECHO`, `RUN`, `WRITE`, `ASSERT_EQ`) are line-starting statements with space-separated arguments. They drive the I/O pipeline, streaming bytes to stdout or mutating state, which makes their output available to pipes and `LET` capture. When a function evaluates, process stdout stays completely untouched. When a command runs, streaming bytes is the payload:

```oxdock
// Functions compute values; stdout stays untouched.
IMPORT [STD]
LET $t: STRING = PATH_TYPE("missing.txt")
ASSERT_EQ $t "absent"

LET $n: INT = INT("41") + 1
ASSERT_EQ $n 42
ASSERT_EQ stdout ""
```

### Statements and semicolons

```oxdock
// One line, two instructions: the semicolon splits them.
ECHO one; ECHO two
ASSERT_CONTAINS stdout "one"
ASSERT_CONTAINS stdout "two"
```

### RUN shell and exec forms

Three forms, picked by the argument shape:

- Shell form (`RUN <command...>`): joins its arguments and runs the string in the system shell. A `STRING` argument, literal or variable, keeps this form.
- Exec form (`RUN ["exe", "arg", ...]`): spawns the executable directly with no shell. Exec form has no shell expansion, globbing, redirection, or pipes. Quoted `{{ ... }}` templates still interpolate per literal element.
- Variable form (`RUN $list`): any `LIST` value takes the same direct argv path, including `LIST<STRING>`, `LIST<PATH>`, and nested lists flattened like the exec form. Each element is one literal word: spaces and shell metacharacters inside an element are never split or interpreted, and element values pass verbatim as data without re-expanding `{{ ... }}` text.

A `LIST` inside a mixed shell line (`RUN $list --flag`, `RUN cmd $list`, `RUN "{{ $list }}"`) fails closed instead of space-joining. Extend the list with `LIST_APPEND`, pass it as one element of the exec form, or build shell text explicitly with `STD::SHELL_JOIN_ARGS($list)`.

Guards and wrappers (`ASYNC`, `TIMEOUT`, `WITH_IO`) apply to all forms.

```oxdock
RUN ["cargo", "--version"]
ASSERT_CONTAINS stdout "cargo"
```

### Comments

Three comment styles are supported: `//` line comments, nestable `/* ... */` block comments, and `#` comments. A `#` comment occupies a whole line (optionally indented) and may also trail values inside multi-line `()`, `[]`, and `{}` brackets; inside a command payload a `#` is ordinary text. Similarly, `//` ends a `RUN` argument list but survives inside quoted strings:

```oxdock
// Slash comment at end of line.
# Hash comment occupies the whole line.

/* block comments
   /* nest */
   like this */
ECHO visible-after-comments
ASSERT_CONTAINS stdout "visible-after-comments"
```

```oxdock
ECHO hash-mid-line # stays-in-payload
ASSERT_CONTAINS stdout "hash-mid-line # stays-in-payload"

RUN echo run-args-stop-at-slashes // removed-as-comment
ASSERT_CONTAINS stdout "run-args-stop-at-slashes"

RUN echo "quoted // kept"
ASSERT_CONTAINS stdout "quoted // kept"
```

Comment markers inside quoted strings are always preserved.

Two scope notes. Only `#` blocks count as `FUNC` documentation (collected into `func_docs` and served verbatim as MCP tool descriptions); `//` comments never feed docs. Script docs are provider content: only serve scripts you trust over MCP, since a script author controls the descriptions an MCP client shows its model, and served scripts must not print secrets, since tool stdout and stderr stream to the client as notifications. And inside braced `oxdock! { }` macros only `#` whole-line comments exist: `//` and `/* ... */` are stripped by Rust before the macro runs, so they neither parse, document, nor affect `ELSE` chains there.

### Command flags

Commands that take flags accept the value either after a space or joined with `=`: `--from-workspace LOCAL` and `--from-workspace=LOCAL` mean the same thing. Boolean flags take no value. Quoted arguments are never treated as flags, even when they start with `--`.

```oxdock roots:unified
WRITE flag-src.txt flag-content
COPY --from-workspace=LOCAL flag-src.txt flag-copy.txt
LET $body: STRING = READ flag-copy.txt
ASSERT_EQ $body "flag-content"
```

### Quoting and escaping

Arguments accept single- or double-quoted strings; the escape sequences `\"` and `\'` embed a quote, and any other backslash escape keeps the escaped character while dropping the backslash. Quoted fragments containing whitespace, `;`, newlines, `//`, or `/*` retain their quotes when `RUN` reconstructs the command string:

```oxdock
// Single and double quotes behave identically.
ECHO 'single quotes'
ASSERT_CONTAINS stdout "single quotes"
ECHO "double quotes"
ASSERT_CONTAINS stdout "double quotes"

// \" embeds a quote; the backslash itself is consumed.
ECHO "escaped \" quote"
ASSERT_CONTAINS stdout 'escaped " quote'

// Quoted separators stay literal: no instruction splits here.
ECHO 'semi;colon'
ASSERT_CONTAINS stdout "semi;colon"
```

Triple-quoted blocks span source lines for prompts, configs, and templates. A newline right after the opening delimiter strips once, shared indentation dedents to the closing delimiter baseline, and the newline before a lone closing delimiter strips once. Interpolation and backslash escapes resolve at runtime like double-quoted strings, while single and double quotes need no escaping and `\"\"\"` embeds a delimiter:

```oxdock
# Block literals hold multi-line text without joins.
LET $prompt: STRING = """
    SELECT *
    FROM users
    """
ASSERT_EQ $prompt "SELECT *\nFROM users"

# Blocks round-trip through files byte identical.
WRITE query.txt $prompt
LET $back: STRING = READ query.txt
ASSERT_EQ $back $prompt

# Placeholders interpolate inside blocks like quoted strings.
LET $table: STRING = "users"
LET $filtered: STRING = """
    SELECT * FROM {{ $table }}
    """
ASSERT_EQ $filtered "SELECT * FROM users"
```

## Guards and scoped blocks

A guard is a bracketed expression that gates the instruction or block that follows it. Inside the brackets:

- Guard predicates are namespaced `key:value` pairs: `os:macos` / `os:linux` / `os:windows`, `arch:x86_64` (any documented target-architecture value), `bool:true`, `env:KEY`, and comparisons like `eq(env:KEY, value)`. `family:unix` and `family:windows` are accepted aliases, lowered at parse to `any(os:macos, os:linux)` and `os:windows`, so every platform check runs under `os:`.
- Matching is case-sensitive throughout.
- Combine predicates with calls or commas: `any(expr, expr, ...)` takes at least two branches for disjunction (no infix operator), `all(expr, expr, ...)` spells out conjunction, and a comma-separated list means **AND**: `[env:A, os:linux]`.
- Negate any predicate with `not(...)`: `[not(env:SKIP)]`. Parentheses group expressions: `[any(env:A, os:linux), os:macos]`.

Guards attach to the next instruction. Several guard lines in a row chain onto the same target, and a guard immediately followed by `{` opens a guarded block whose guard applies to every enclosed instruction.

Guard evaluation checks the script environment only: `ENV` entries, `INHERIT_ENV` opt-ins, and builtin keys. Non-essential host variables stay invisible unless inherited, so guards interact naturally with `INHERIT_ENV` and `ENV`.

### Environment guards

```oxdock env:DEPLOY_TARGET=staging
// Copy the key from the host environment (the runner injects it).
INHERIT_ENV [DEPLOY_TARGET]

// Passes when the variable exists with any non-empty value.
[env:DEPLOY_TARGET] ECHO deploy-target-visible
ASSERT_CONTAINS stdout "deploy-target-visible"

// Equality against the inherited value.
[eq(env:DEPLOY_TARGET, staging)] ECHO deploying-to-staging
ASSERT_CONTAINS stdout "deploying-to-staging"

// Inequality: skipped below, because DEPLOY_TARGET IS staging.
[ne(env:DEPLOY_TARGET, staging)] ECHO deploying-elsewhere
```

### Platform guards

```oxdock
// Exactly one block runs depending on the host OS; every command
// inside a guarded block inherits the block's guard. A shared
// counter incremented in each block proves exactly one ran.
LET $ran: INT = 0

[family:windows] {
  WRITE os-report.txt windows
  ECHO windows-detected
  LET $rep: STRING = READ os-report.txt
  ASSERT_EQ $rep "windows"
  ASSERT_CONTAINS stdout "windows-detected"
  $ran = $ran + 1
}

[family:unix] {
  WRITE os-report.txt unix-family
  ECHO unix-detected
  LET $rep: STRING = READ os-report.txt
  ASSERT_EQ $rep "unix-family"
  ASSERT_CONTAINS stdout "unix-detected"
  $ran = $ran + 1
}

ASSERT_EQ $ran 1
```

### Architecture guards

```oxdock
# Gate blocks on the host target architecture. Exactly one block
# runs on any host, and each block proves its own execution.
[arch:x86_64] {
  WRITE arch-report.txt x86_64
  ECHO arch-detected
  LET $rep: STRING = READ arch-report.txt
  ASSERT_EQ $rep "x86_64"
  ASSERT_CONTAINS stdout "arch-detected"
}

[arch:aarch64] {
  WRITE arch-report.txt aarch64
  ECHO arch-detected
  LET $rep: STRING = READ arch-report.txt
  ASSERT_EQ $rep "aarch64"
  ASSERT_CONTAINS stdout "arch-detected"
}

[not(any(arch:x86_64, arch:aarch64))] {
  WRITE arch-report.txt other-arch
  ECHO arch-detected
  LET $rep: STRING = READ arch-report.txt
  ASSERT_EQ $rep "other-arch"
  ASSERT_CONTAINS stdout "arch-detected"
}

# One block always runs, so this holds on every host.
ASSERT_CONTAINS stdout "arch-detected"
```

### Negation, disjunction, and combination

```oxdock env:OXDOCK_DOC_FEATURE_A=enabled
// Bring the runner-injected value into the script environment.
INHERIT_ENV [OXDOCK_DOC_FEATURE_A]

// Absence is testable, but every guard reference must still be
// declared: inheriting a host-absent name stays absent, it only
// satisfies the static gate.
INHERIT_ENV [OXDOCK_DOC_UNDEFINED_VAR, OXDOCK_DOC_FEATURE_B]

// not(...) inverts the predicate: passes because the variable does NOT exist.
[not(env:OXDOCK_DOC_UNDEFINED_VAR)] ECHO negation-passes-for-undefined
ASSERT_CONTAINS stdout "negation-passes-for-undefined"

// any(...) passes when ANY branch holds; A exists, so this runs.
[any(env:OXDOCK_DOC_FEATURE_A, env:OXDOCK_DOC_FEATURE_B)] ECHO or-matched-a-branch
ASSERT_CONTAINS stdout "or-matched-a-branch"

// Comma combines with AND: (A or linux) AND A: true here on every OS.
[any(env:OXDOCK_DOC_FEATURE_A, os:linux), env:OXDOCK_DOC_FEATURE_A] ECHO rendered-and-or-guard
ASSERT_CONTAINS stdout "rendered-and-or-guard"
```

### Multi-line guards

Bracket expressions may span lines. Chained guard lines apply conjunctively to the next instruction; here both variables are declared but host-absent, so the gated instruction is skipped:

```oxdock
IMPORT [STD]

// Declare both names: inheriting host-absent names stays absent,
// satisfying the static gate while keeping the runtime skip.
INHERIT_ENV [OXDOCK_DOC_CHAIN_ONE, OXDOCK_DOC_CHAIN_TWO]

// Brackets may span lines; chained lines AND together and gate
// the next command.
[
  env:OXDOCK_DOC_CHAIN_ONE,
  env:OXDOCK_DOC_CHAIN_TWO
]

// Neither variable is defined, so this WRITE is skipped entirely.
WRITE chained.txt applied

// The artifact was never created.
LET $t: STRING = PATH_TYPE("chained.txt")
ASSERT_EQ $t "absent"
```

### Scoped blocks

Braced blocks scope everything: `LET` variables, `ENV` values, `WORKDIR`, and `WORKSPACE` all revert when the block exits. Files created inside a block persist on disk, and pipes registered with `WITH_IO` stay open. Those are the only things that cross a scope boundary. (A bare `{ ... }` needs an always-true guard: `[bool:true]`. Single commands, including single `WITH_IO` lines like `READ_LINE`, never open a scope.)

```oxdock
LET $a: STRING = "some_value"
ENV MODE="production"
MKDIR scoped_area
WORKDIR scoped_area

// Guarded block: LET, ENV, and WORKDIR below are scoped and revert
// when the block closes.
[bool:true] {
    LET $a: STRING = "inner_value"
    ENV MODE="staging"
    WRITE inner.txt "{{ $a }}-{{ env:MODE }}"
}

// $a is back to "some_value", MODE is back to "production",
// and cwd is back at scoped_area. Files persist.
LET $in_body: STRING = READ inner.txt
ASSERT_EQ $in_body "inner_value-staging"
WRITE outer.txt "{{ $a }}-{{ env:MODE }}"
LET $out_body: STRING = READ outer.txt
ASSERT_EQ $out_body "some_value-production"
```

A guard by itself does not open a scope. `[env:STAGE_IT] ENV MODE=staging` is a conditional assignment in the enclosing scope, so the new value persists. The same predicate in front of `{` does both jobs: it gates the block and scopes every assignment inside it, so those values revert when the block closes, even though the guarded single assignment before it stuck.

```oxdock
# A guarded single assignment persists in the enclosing scope.
ENV MODE=production
ENV STAGE_IT=yes
[env:STAGE_IT] ENV MODE=staging
LET $staged: STRING = "{{ env:MODE }}"
ASSERT_EQ $staged "staging"

# The same guard on a block opens a scope instead, so the
# assignment inside reverts when the block closes.
[env:STAGE_IT] {
    ENV MODE=temporary
    WRITE inner.txt "{{ env:MODE }}"
}

# MODE is staging again after the block, and the file written
# inside the block persists.
LET $in_block: STRING = READ inner.txt
ASSERT_EQ $in_block "temporary"
LET $back: STRING = "{{ env:MODE }}"
ASSERT_EQ $back "staging"

# A false guard skips the whole block, so its assignment
# never happens at all.
[not(env:STAGE_IT)] {
    ENV MODE=never
    WRITE never.txt "{{ env:MODE }}"
}
LET $still: STRING = "{{ env:MODE }}"
ASSERT_EQ $still "staging"
```

Pipes cross scope boundaries the same way files do: a handle bound
inside stays usable after the block exits.

```oxdock
LET $p: PIPE
[bool:true] {
    WITH_IO [stdout=$p] ECHO "piped-out"
}
WITH_IO [stdin=$p] READ_LINE $line
ASSERT_EQ $line "piped-out"
```

`IF`/`ELSE` branches, `FOR` loop bodies, `TIMEOUT` bodies, `ASYNC` bodies, and `WITH_IO [..] { ... }` blocks are all scopes under the same rule: only files and pipes leak out.

### EXIT in nested blocks

`EXIT <code>` stops the pipeline immediately with an `EXIT requested with code <code>` error. Steps after it never run, at any nesting depth. Files written before the `EXIT` persist, which the fence below asserts; state unwinding and task teardown follow the same scope rules as everywhere else.

```oxdock expect_error:"EXIT requested with code 3"
WRITE before.txt "persisted"
LET $b: STRING = READ before.txt
ASSERT_EQ $b "persisted"

[bool:true] {
    EXIT 3
    WRITE unreachable.txt "never"
}
```

## Command reference

The full command reference with runnable examples lives in the
[workspace README](https://github.com/jzombie/rust-oxdock#command-reference).
It is not bundled here because in-page links cannot resolve on all
renderers. Every example there is executed against the implementation,
so the documented behavior is guaranteed to match.

## Selective environment inheritance

Scripts no longer inherit the caller's environment wholesale. Except for the host-mirrored essentials documented in [ENV_CONTRACTS.md](https://github.com/jzombie/rust-oxdock/blob/main/ENV_CONTRACTS.md), host variables stay private unless you opt in explicitly.

- Add `INHERIT_ENV [FOO, BAR, BAZ]` at the very top of the script to copy those keys from the process environment before any other command runs.
- The directive must be top-level: no guards, no surrounding blocks, and no repeats. Trying to nest or guard it triggers a parser error so scripts stay deterministic.
- Subsequent `ENV` commands can override inherited values, similar to how Docker's `ENV` overrides `--env` flags.
- Test harnesses and embedders can supply values programmatically; the [environment-guards example](#environment-guards) injects `DEPLOY_TARGET` through the docs-conformance runner rather than the real process environment.

Keeping inheritance selective avoids leaking secrets by default while still allowing ergonomics for well-known keys (proxy settings, artifact caches, etc.).

Every variable the seed provides to spawned children is specified in [ENV_CONTRACTS.md](https://github.com/jzombie/rust-oxdock/blob/main/ENV_CONTRACTS.md).

## Path Separators

- **Cross-platform behavior:** Paths in OxDock scripts are treated as filesystem paths and are resolved using Rust's `Path`/`PathBuf` APIs. That means you can use either `/`-separated paths or `./`-prefixed relative paths in scripts and they will be interpreted correctly on Windows, macOS, and Linux.

- **Path separator preference / requirement:** For consistency and portability, OxDock scripts should use the forward slash (`/`) as the path separator in script source. While the runtime resolves paths using platform APIs and will accept platform-specific absolute paths, using `/` in scripts (even on Windows) avoids needing to escape backslashes (`\`) and matches Docker-style examples. If you must reference a native Windows absolute path, prefer the `C:/path/to` form or escape backslashes carefully.

- **Relative paths:** A leading `./` indicates a path relative to the current DSL working directory (the same semantics used by Docker). For example: `COPY ./src ./out` or `SYMLINK ./dir ./dir-link` will work on all platforms.

- **Absolute paths:** Use platform-appropriate absolute paths (e.g., `/usr/bin` on Unix-like systems, `C:\path\to` on Windows). OxDock will use the host OS path semantics when resolving absolute paths.

- **Symlinks and Windows:** Creating symlinks on Windows may require elevated permissions on some older OS versions; without permission the `SYMLINK` step fails with an error instead of falling back.

- **Globbing & shell expansion:** OxDock does not implicitly perform shell globbing or shell-side expansion for file arguments. When you need shell semantics use `RUN` with the platform shell, or add explicit DSL commands that accept wildcards if you want portable behavior.

## Workspaces & Filesystem

- **How workspaces are created:** OxDock materializes a clean workspace as an isolated temporary directory. It does not implicitly populate that directory from Git; scripts can pull files in via `COPY` (from the build context) or `COPY_GIT` (from a specific revision). Treat this workspace as a scratchpad surface for experimentation: you can run scripts inside it, create or modify files, and prepare assets for publishing without affecting your main source tree or requiring `--allow-dirty` workflows.

- **Typical usage pattern:** the temporary workspace is intended for short lived build and test iterations. Run scripts against it, inspect outputs, and discard when done. Because it is separate from the original repo it is safe to run multiple concurrent experiments without changing the original repo.

- **Four workspace roots:** `WORKSPACE SNAPSHOT` (the default ephemeral temp location), `WORKSPACE LOCAL` (the local directory), `WORKSPACE CACHE` (a persistent per-project cache directory shared across runs), and `WORKSPACE SYSTEM` (full filesystem access, not hermetic). `WORKSPACE` selection reverts at scope exit like `WORKDIR`.

- **Two roots: code versus work.** Where scripts are read from and where file operations land are derived separately. The import root comes from the entry file: naming an absolute entry outside the workspace roots its imports at the containing git tree when one exists (else at its own parent directory), so a checked-out pipeline living elsewhere still loads helpers beside the entry script. The workspace root comes from launch context (`$OXDOCK_WORKSPACE_ROOT` when set, else the git root of the manifest directory from the environment, else the current directory) and backs `WORKSPACE LOCAL`, while `WORKSPACE SNAPSHOT` operates on an ephemeral copy of it. The widening is import-read only: general file operations stay rooted in the workspace. Relative entries and stdin runs need no widening, because imports already resolve against the importing file inside the workspace root. The example below stages a small git tree beside the launch directory, then runs its entry script from the sibling directory: the parent-relative import resolves inside the tree, while the entry's `WORKSPACE LOCAL` write lands beside the launch.

```oxdock
IMPORT [STD]

# Stage a small git tree beside the launch directory. The entry
# script imports a helper one level up from its own directory.
WRITE "tree/.git/HEAD" "ref: refs/heads/main\n"
WRITE "tree/scripts/helpers/top.oxfile" """
    EXPORT [FUNC TOP]
    FUNC TOP(): STRING { RETURN "top" }
    """
WRITE "tree/scripts/release/entry.oxfile" """
    IMPORT ["../helpers/top.oxfile" AS TOP]
    ECHO TOP::TOP()
    WORKSPACE LOCAL
    WRITE out.txt "done"
    """
WRITE "elsewhere/.keep" ""

# Run the entry from the sibling directory. Imports resolve in
# the entry tree, while its local write lands beside the launch.
LET $exe: STRING = INTERPRETER()
LET $entry: PATH = PATH_JOIN(CWD(), "tree/scripts/release/entry.oxfile")
WORKDIR elsewhere
LET $out: STRING = RUN [$exe, $entry]
WORKDIR ..

# The import printed from the tree. The write landed in the
# launch directory and nowhere inside the tree.
ASSERT_EQ $out "top\n"
LET $body: STRING = READ elsewhere/out.txt
ASSERT_EQ $body "done"
LET $t: STRING = PATH_TYPE("tree/out.txt")
ASSERT_EQ $t "absent"
```

- **Persistent cache:** `WORKSPACE CACHE` stores artifacts under the OS per-user cache, namespaced by application identity `<app>`, with a `workspace` group segment underneath. Concretely: macOS `~/Library/Caches/com.oxdock.<app>/workspace`, Linux `$XDG_CACHE_HOME/<app>/workspace` (or `~/.cache/<app>/workspace`), Windows `%LOCALAPPDATA%\oxdock\<app>\cache\workspace`.
- **Cache identity and lifecycle:** identity resolves as explicit builder argument, `OXDOCK_CACHE_APP`, runtime `CARGO_PKG_NAME`, running binary name, then `"oxdock"`; `OXDOCK_CACHE_DIR` pins an exact directory instead (OS flavor only), and when no home directory is available the cache falls back to a temp dir (`oxdock-cache-<app>`). `WORKSPACE CACHE --local` keeps the cache in `<project>/.cache/workspace` instead, unconditionally. The directory is created on first use, survives restarts, and is never evicted by default.

- **Filesystem gating via `oxdock-fs`:** all filesystem operations in the runtime are routed through the crate internal `oxdock-fs` abstraction. That module centralizes path resolution, canonicalization and access checks so reads and writes can be validated against the allowed workspace root and build context. `WORKSPACE SYSTEM` intentionally bypasses these checks; scripts using it are not hermetic.

- **What `oxdock-fs` protects you from:** the guardrails are pragmatic. They prevent common mistakes such as accidentally writing outside the materialized workspace or reading files from arbitrary absolute paths. However, they are not a full sandbox. A determined process or script can still create destructive actions (for example, invoking native `RUN` commands that modify external state). If you require strict isolation, run OxDock inside a container or VM.

- **Performance:** routing via `oxdock-fs` adds negligible overhead for typical workloads. The module focuses on correctness and containment with minimal runtime cost so interactive iteration remains fast.

## Common usage

Install the binary from the registry:

```sh
cargo install oxdock@0.62.0-alpha
```

Run a script file:

```sh
oxdock ./build.oxfile
# same as: oxdock --script ./build.oxfile
```

Print help:

```sh
oxdock --help
```

## Runtime architecture

Four mechanisms keep script execution predictable: how values are stored, how bytes move between commands, how state stays isolated, and how the host stays sandboxed. Each one is shown running below.

### Values: words, not objects

Every script value is a fixed 128 bit word that lives on the stack: a static type descriptor pointer plus a 64 bit payload. Only payload contents may live on the heap, never the word itself.

Scalars that fit (`INT`, `FLOAT`, `BOOL`, handles) ride inline, copied into the payload byte for byte with zero allocation, so arithmetic and loop counters run at register speed and never touch the allocator. Strings and host types ride behind a thin pointer to a single owned box holding the concrete Rust type, while containers (`LIST`, `MAP`) ride behind a thin pointer to a shared reference counted buffer. The pointer stays thin because every payload type is sized, so there are no fat pointers and no trait objects anywhere in the path.

A naive tagged enum needs 32 bytes per value (a 24 byte payload plus tag and padding), so the word form holds four values per 64 byte cache line instead of two.

Type checks compare one descriptor address, and operations (`clone`, `drop`, equality, formatting) call the descriptor directly, with no registry lookup and no lock. Each type owns one compile time descriptor singleton, so identity is pointer equality that fails closed. Host types extend the same path: `#[oxdock_type]` derives a static descriptor for the payload struct, and `inline` selects the zero allocation form for small `Copy` scalars.

There is no garbage collector because values form trees, not graphs. Each exclusive heap word owns its box exactly once: cloning allocates a fresh box with a deep copy, dropping frees it. Each container word co-owns its buffer instead: cloning a `LIST` or `MAP` bumps a reference count in constant time with no allocation, dropping releases one count. A `LIST` owns its items and a `MAP` owns its entries. Mutating a shared container detaches first, so clones never observe each other's writes: assignment behaves as a copy.

Nothing is mutably borrowed from two places, so cycles cannot form and plain deterministic cleanup suffices. Pointer casts always round trip through the same concrete box or buffer type, and inline words never enter the pointer domain, which keeps provenance intact. The lifecycle is checked under Miri.

No pauses, no write barriers, no background collector. Python, JavaScript, and Lua permit aliasing and cycles and need tracing collectors to reclaim them; here there is nothing to trace.

| Design | Stack word | Scalar allocs | Cache density | Host extensibility |
| --- | --- | --- | --- | --- |
| Tagged Rust enum | 32 bytes | 0 | 2 values per line | Closed |
| Boxed trait objects | 16 byte fat pointer | 1 per scalar | Medium | Open |
| 16 byte word (this design) | 16 bytes | 0 | 4 values per line | Open, static descriptors |
| NaN boxing (LuaJIT, V8) | 8 bytes | 0 | 8 values per line | Constrained |

Two trade offs come with the form. Cloning a string still deep copies it, since only containers share buffers. And 16 bytes is roomier than 8 byte NaN boxing, which buys clean 64 bit integer and float storage plus safe abstraction boundaries without pointer masking.

### Transport: pipes

Pipes are runtime-managed streams, not file descriptors. There is exactly one interface: declare (`LET $p: PIPE`), wire (`WITH_IO [stdout=$p]` or `[stdin=$p]`), and pass or copy the handle across calls, tasks, and module boundaries. Scripts never allocate descriptors, never manage temp files, and never write platform plumbing: the runtime owns backend selection, lifetime, and EOF. Buffers stay in memory and spill to a guarded temp file past 8 MiB, background single command tasks can promote a pipe to a zero copy OS kernel pair instead, the last drop closes, and keepers pin background gaps. The same spelling runs identically on Linux, macOS, and Windows.

```oxdock
LET $log: PIPE
WITH_IO [stdout=$log] ECHO hello
WITH_IO [stdin=$log] READ_LINE $line
ASSERT_EQ $line "hello"
```

### Scope isolation

State mutations stay where the script puts them. Entering a braced block or a function call snapshots variables and settings, and exiting restores all of them, so nothing leaks outward. Background tasks fork the same way, so concurrent workers cannot observe each other's half finished mutations. Only pipes and filesystem effects cross these boundaries, by design.

```oxdock
# Calls snapshot caller state: the parameter shadows without clobbering.
LET $v: STRING = "outer"
FUNC SHADOW($v: STRING): STRING {
    LET $inner: STRING = "inner"
    RETURN $v
}

LET $out: STRING = SHADOW("param")
ASSERT_EQ $out "param"
ASSERT_EQ $v "outer"

# Background tasks fork the same way: worker mutations never escape.
LET $w: STRING = "outer"
LET $t: HANDLE<VOID> = ASYNC {
    $w = "inner"
    ECHO "task-ran"
}
AWAIT $t
ASSERT_EQ $w "outer"
ASSERT_CONTAINS stdout "task-ran"
```

### Sandboxing

Every path resolves inside a guarded workspace root, and escapes are rejected before any filesystem call. Scripts start with only builtin keys (Cargo feature/cfg entries, `WORKSPACE_GIT_COMMIT`) and opt into host variables explicitly.

```oxdock expect_error:"escapes allowed root"
WRITE ../escape.txt "nope"
```

OxDock sandboxes by plumbing, not virtualization: scrubbed child
environments, workspace-scoped paths, and typed verbs instead of raw
shell let scripts communicate across trust barriers with no hypervisor.
That same plumbing is what lets an agent talk to other environments in
a controlled fashion: pipes, guarded paths, scrubbed environments, and
the `REMOTE` and SSH transports are all declared channels, so every
crossing goes through the boundary, never around it.

That is a competence boundary, not a security boundary. It keeps a
clumsy agent from wandering; it does not contain a hostile payload.
For untrusted code, run OxDock itself inside a container or VM.

### Containers as orchestrated steps

Static orchestration checks in fixed Compose files and image artifacts.
Scripts can do it programmatically instead. One example pattern:
[docker-pipeline.oxfile](https://github.com/jzombie/rust-oxdock/blob/main/oxdock/examples/docker-pipeline.oxfile) holds the
Dockerfile in a variable, feeds it to `docker build` over stdin with
zero files written, fans out concurrent `docker run` containers over
pipes, and transforms between them in the DSL with assertions on every
hop. Other layouts work the same way.

[`REMOTE`](https://github.com/jzombie/rust-oxdock#remote) is another pattern for the other direction: a controller
script outside the container runs a sealed block inside it over a
stdio transport such as `docker exec -i` (bound with `--remote`), with
only header-listed values crossing and results returning through
declared transfers or pipes. The plumbing is symmetric, so the reverse
works the same way when the transport is set up: a guest inside
orchestrates outward through the same declared channels, all under
script control.

### Prepare during the build

`oxdock_embed!` ships artifacts inside the binary. `oxdock_prepare!` runs the same script but emits no runtime module. Use it when assets only need to exist during the build, for codegen or `include!` workflows.

```rust
use oxdock_macros::oxdock_prepare;

oxdock_prepare! {
    name: PreparedAssets,
    script: {
        MKDIR gen
        WRITE gen/out.txt generated
        LET $o: STRING = READ gen/out.txt
        ASSERT_EQ $o "generated"
    },
    out_dir: "target/prebuilt_prepare",
}

fn main() {}
```

### Stream bytes between steps

`WITH_IO` routes a step's stdout into a script pipe and back into another step's stdin. Run the producer under `ASYNC` so both ends stay live while bytes flow.

```oxdock
LET $msg: PIPE
WITH_IO [stdout=$msg] ASYNC ECHO piped-bytes
WITH_IO [stdin=$msg] WRITE piped.txt
READ piped.txt
ASSERT_CONTAINS stdout "piped-bytes"
```

### Scripts start in SNAPSHOT

Scripts start in the SNAPSHOT workspace, an ephemeral isolated temp dir that leaves the source tree untouched. It is the only ephemeral root. Pull inputs with `COPY` or `COPY_GIT`. Each root below is entered inside a scoped block, which reverts to the previous root on exit.

```oxdock
IMPORT [STD]

# SNAPSHOT is the starting root.
WRITE snap.txt from-snapshot
LET $s: STRING = READ snap.txt
ASSERT_EQ $s "from-snapshot"

# LOCAL is a separate directory: snapshot files are absent there.
[bool:true] {
    WORKSPACE LOCAL
    LET $t: STRING = PATH_TYPE("snap.txt")
    ASSERT_EQ $t "absent"
    WRITE local.txt from-local
}

# The block reverted to SNAPSHOT: the local file is absent here.
LET $u: STRING = PATH_TYPE("local.txt")
ASSERT_EQ $u "absent"

# CACHE persists outside the snapshot and reads back through its own root.
[bool:true] {
    WORKSPACE CACHE
    WRITE cached.txt from-cache
}
COPY --from-workspace CACHE cached.txt restored.txt
LET $w: STRING = READ restored.txt
ASSERT_EQ $w "from-cache"

# CACHE --local is a different directory from the OS cache.
[bool:true] {
    WORKSPACE CACHE --local
    LET $x: STRING = PATH_TYPE("cached.txt")
    ASSERT_EQ $x "absent"
}

# SYSTEM keeps the current directory: relative paths keep working.
# Scripts using it are not hermetic.
[bool:true] {
    WORKSPACE SYSTEM
    WRITE sys.txt from-system
}
LET $y: STRING = READ sys.txt
ASSERT_EQ $y "from-system"
```

One language for the whole build: farm steps out to npm, bundlers, or code generators and pull their artifacts back under cargo's control. Pipe bytes between steps (buffered in memory to 8 MiB, then spilled to a temp file), fan work out with `ASYNC`, or skip embedding entirely and run the same scripts as standalone CLI processes.

## Dynamically embed assets at compile time

Embed build-time dependencies from any language: scripts run inline during `rustc`, and their artifacts ship inside the binary with zero heap allocation, `no_std` included:

```rust
use oxdock_macros::oxdock_embed;

oxdock_embed! {
    // Generated struct for resource lookups via `SiteAssets::get(path)`.
    name: SiteAssets,

    // Manifest-relative staging directory. Run `cargo build` locally to generate
    // the files and `.oxdock_hash` fingerprint, then commit `prebuilt/` to git.
    // `cargo publish` vendors these files so downstream crates embed them
    // directly without re-running the script on read-only registry paths.
    // Set OXDOCK_EMBED_FORCE_REBUILD=1 to force re-execution.
    out_dir: "prebuilt",

    script: {
        // Executes in an isolated temporary workspace (`WORKSPACE SNAPSHOT`),
        // keeping the source tree clean unless `WORKSPACE LOCAL` is requested.
        ENV PROJECT=OxDock
        MKDIR dist

        // Exec form spawns cargo portably without a shell. Asserting the version string
        // in memory verifies the toolchain without baking volatile output into staged assets.
        LET $cargo: STRING = RUN ["cargo", "--version"]
        ASSERT_CONTAINS $cargo "cargo"

        // Assets stage under subdirectories relative to `out_dir` (e.g., prebuilt/dist/os.txt)
        WRITE dist/hello.txt "hello from {{ env:PROJECT }}"
        WRITE dist/project.txt "the-project"
        WRITE dist/manifest.txt "the-manifest"
    }
}

fn main() {
    // Verify we can read the resources we just created
    let hello = SiteAssets::get("dist/hello.txt").expect("hello must be embedded");
    assert_eq!(hello.data.as_ref(), b"hello from OxDock");

    let project = SiteAssets::get("dist/project.txt").expect("project must be embedded");
    assert_eq!(project.data.as_ref(), b"the-project");

    let manifest = SiteAssets::get("dist/manifest.txt").expect("manifest must be embedded");
    assert_eq!(manifest.data.as_ref(), b"the-manifest");
}
```

> You can find an example of this workspace dogfooding this very design in its own CLI binary by searching for: [usage-prebuilt](https://github.com/search?q=repo%3Ajzombie%2Frust-oxdock+usage-prebuilt&type=code).

For each artifact the macro emits a constant backed by `include_bytes!`, which bakes the file bytes into read-only binary data during compilation. At runtime `get()` scans a static table and returns a borrowed slice, so there are no file reads and no heap allocation. The support types only need `alloc::borrow::Cow` and core iterators, which is why it works in `no_std`.

Asset scripts resolve `STD` (via `IMPORT [STD]`) and `SCRIPT` functions only. There is no `modules:` prefix here, and that is structural, not missing: opaque modules defer membership to runtime, but asset scripts execute at compile time with no `Engine` to resolve against. Scripts needing host functions belong in `build.rs` through the `Engine` facade instead.

## Run scripts inline

The `oxdock!` macro builds the same DSL into a `Vec<Step>` at compile time, so tests and tools can run scripts without a file. Pass the steps to a `run_steps_*` runner with a guarded root. The root types are re-exported from `oxdock`, so one dependency covers macros, runners, and roots: `cargo add oxdock`. Only portable commands are used below, so the script behaves identically on every OS.

```rust
use oxdock::{GuardedPath, PathResolver, oxdock, oxdock_parser, run_steps_with_context};

// A version stamping pipeline: variables, a function, a loop over a list,
// a conditional call, templates, and native assertions. The version comes
// from Cargo at compile time, never a literal.
let crate_version = env!("CARGO_PKG_VERSION");
let steps: Vec<oxdock_parser::Step> = oxdock! {
    ENV PROJECT=OxDock
    LET $version: STRING = #crate_version
    MKDIR dist

    FUNC STAMP($name: STRING, $version: STRING): STRING {
        ENV PROJECT=OxDock
        WRITE dist/{{ $name }}.txt {{ $name }} {{ env:PROJECT }} {{ $version }}
        RETURN $name
    }
    FOR $name: STRING IN ["alpha", "beta"] {
        STAMP($name, $version)
    }

    FUNC PICK($flag: BOOL): STRING {
        IF $flag {
            RETURN "alpha"
        }
        RETURN "beta"
    }
    LET $picked: STRING = PICK(true)
    WRITE dist/picked.txt {{ $picked }}

    LET $a: STRING = READ dist/alpha.txt
    LET $b: STRING = READ dist/beta.txt
    LET $p: STRING = READ dist/picked.txt
    ASSERT_EQ $a "alpha OxDock 0.62.0-alpha"
    ASSERT_EQ $b "beta OxDock 0.62.0-alpha"
    ASSERT_EQ $p "alpha"
};

let temp = GuardedPath::tempdir().expect("tempdir");
let root = temp.as_guarded_path().clone();
run_steps_with_context(&root, &root, &steps).expect("run script");

let resolver = PathResolver::new(root.as_path(), root.as_path()).expect("resolver");
let out = root.join("dist/alpha.txt").expect("out path");
assert_eq!(
    resolver.read_to_string(&out).expect("read out"),
    "alpha OxDock 0.62.0-alpha"
);
```

Use `#var` to inject Rust values into the script (any value that implements `Display`). DSL variables keep their `$var` form and are unaffected. Guards accept injected values too, so Rust flags can gate steps. The script below wires a pipe between steps, reads one line back into a variable, and expands every generated file.

```rust
use oxdock::{GuardedPath, PathResolver, oxdock, oxdock_parser, run_steps_with_context};

let project = "OxDock";
let verbose = true;
let steps: Vec<oxdock_parser::Step> = oxdock! {
    ENV PROJECT=#project
    MKDIR dist
    [bool:#verbose] WRITE dist/verbose.log "verbose on"

    LET $log: PIPE
    WITH_IO [stdout=$log] ECHO "built {{ env:PROJECT }}"
    WITH_IO [stdin=$log] READ_LINE $line
    WRITE dist/build.txt "{{ $line }}"

    IMPORT [STD]
    FOR $f: STRING IN GLOB("dist/*.txt") {
        EXPAND $f
    }

    ASSERT_CONTAINS stdout "built OxDock"
    LET $build: STRING = READ dist/build.txt
    LET $verbose: STRING = READ dist/verbose.log
    ASSERT_EQ $build "built OxDock"
    ASSERT_EQ $verbose "verbose on"
};

let temp = GuardedPath::tempdir().expect("tempdir");
let root = temp.as_guarded_path().clone();
run_steps_with_context(&root, &root, &steps).expect("run script");

let resolver = PathResolver::new(root.as_path(), root.as_path()).expect("resolver");
let out = root.join("dist/build.txt").expect("out path");
assert_eq!(
    resolver.read_to_string(&out).expect("read out"),
    "built OxDock"
);
```

The top level runners need the default `cli` feature. With `--no-default-features`, run the same steps through `oxdock::oxdock_core::run_steps_*` instead.

Scripts that call host functions declare their modules up front: the macro parses at compile time with only `STD` known, so `modules: [DEMO],` as the first line makes `IMPORT [DEMO]` and `DEMO::...` calls resolve (membership is checked at runtime). Scripts using only `STD` and `SCRIPT` functions omit it. See [Extending OxDock from Rust](#extending-oxdock-from-rust) for the complete example.

## Extend the language

New types and functions take two attributes, a type registration, and a function module. Small
`Copy` scalars can ride inline on the stack with zero allocation
instead of heap boxing; both forms, with stateful functions, live under
[Extending OxDock from Rust](#extending-oxdock-from-rust) below.

```rust
use oxdock::{Diagnostic, DiagnosticResult, Engine, HostModule, OxDockFn, OxDockType, Value, oxdock_func, oxdock_type};
use oxdock::oxdock_core::TypeTag;
use std::fmt;

/// Word count summary: computed in Rust, carried as one script value.
#[oxdock_type(name = "STATS")]
#[derive(Debug, Clone, PartialEq)]
struct Stats {
    words: usize,
    chars: usize,
}

impl fmt::Display for Stats {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} words, {} chars", self.words, self.chars)
    }
}

/// Summarize a string: `STATS("hello brave world")` carries its counts.
#[oxdock_func(pure, name = "STATS")]
fn summarize(text: String) -> DiagnosticResult<Value> {
    let words = text.split_whitespace().count();
    let chars = text.chars().count();
    Ok(Value::mint_heap(
        Stats::descriptor(),
        Stats { words, chars },
    ))
}

/// Read the word count back out: `WORD_COUNT($s)` is an `INT`.
#[oxdock_func(pure, returns = TypeTag::Int)]
fn word_count(summary: Value) -> DiagnosticResult<Value> {
    let Some(stats) = summary.read_heap::<Stats>(Stats::descriptor()) else {
        return Err(Diagnostic::new(
            "test.docs.word_count",
            "WORD_COUNT() expects a STATS value".to_string(),
            Diagnostic::make_fields(&[]),
        ));
    };
    Ok(Value::int(stats.words as i64))
}

fn main() -> anyhow::Result<()> {
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "DEMO".to_string(),
        funcs: vec![Summarize::registration(), WordCount::registration()],
        // Opaque custom types (`#[oxdock_type]` descriptors) this module's
        // functions mint or accept.
        types: vec![Stats::descriptor()],
        // Named MAP shapes for functions returning structured bundles
        // (field tables like `NET_LISTEN_INFO`). These return scalars and
        // opaque tags only, so none.
        record_schemas: vec![],
        // Closed literal sets (`#[oxdock_enum]`) this module exports.
        // None in this example.
        literal_types: vec![],
        // Shared state for function bodies, read with
        // `cx.module_state::<T>("MODULE")` and attached with
        // `.with_state(...)`. These are stateless, so none.
        states: vec![],
    });
    let temp = oxdock::GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let steps: Vec<oxdock::oxdock_parser::Step> = oxdock::oxdock! {
        modules: [DEMO],
        IMPORT [DEMO]
        LET $s: STATS = STATS("hello brave world")
        LET $n: INT = WORD_COUNT($s)
        ASSERT_EQ $n 3
    };
    let run = engine.run_steps_without_snapshot(&root, &steps)?;
    assert_eq!(format!("{}", run.bindings["s"]), "3 words, 17 chars");
    Ok(())
}
```

## Extending OxDock from Rust

Scripts call host functions and custom types that Rust code registers
under a module. Registration is a type plus a module on one facade, and
scripts name the module: `IMPORT [DEMO]` lets the rest call
`MAKE_TAG()` bare, or qualify as `DEMO::MAKE_TAG()`. This example runs as
written: the shape first, the definitions it names right below it.

### Complete example: define a type, define functions, run a script

```rust
use oxdock::{Diagnostic, DiagnosticResult, Engine, HostModule, OxDockFn, OxDockType, oxdock_func, oxdock_type};
use oxdock::oxdock_core::TypeTag;
use std::fmt;

// The script below is the DSL itself, not a string: the `oxdock!` macro
// builds it into steps at compile time.

fn main() -> anyhow::Result<()> {
    let mut engine = Engine::new();
    engine.register_module(HostModule {
        name: "DEMO".to_string(),
        funcs: vec![MakeTag::registration(), ReadTag::registration()],
        // Opaque custom types (`#[oxdock_type]` descriptors) this module's
        // functions mint or accept.
        types: vec![Tag::descriptor()],
        // Named MAP shapes for functions returning structured bundles
        // (field tables like `NET_LISTEN_INFO`). These return scalars and
        // opaque tags only, so none.
        record_schemas: vec![],
        // Closed literal sets (`#[oxdock_enum]`) this module exports.
        // None in this example.
        literal_types: vec![],
        // Shared state for function bodies, read with
        // `cx.module_state::<T>("MODULE")` and attached with
        // `.with_state(...)`. These are stateless, so none.
        states: vec![],
    });

    let temp = oxdock::GuardedPath::tempdir().unwrap();
    let root_path = temp.as_guarded_path().clone();
    let steps: Vec<oxdock::oxdock_parser::Step> = oxdock::oxdock! {
        modules: [DEMO],
        IMPORT [DEMO]
        LET $t: TAG = MAKE_TAG()
        LET $s: STRING = READ_TAG($t)
        ASSERT_EQ $s "demo"
        WRITE tag.txt "{{ $s }}::{{ $t }}"
    };
    let run = engine.run_steps_without_snapshot(&root_path, &steps)?;
    assert!(run.bindings.contains_key("s"));

    let reader = oxdock::PathResolver::new(root_path.root(), root_path.root()).unwrap();
    let written = reader
        .read_to_string(&root_path.join("tag.txt").unwrap())
        .expect("script writes tag.txt");
    assert_eq!(written.trim(), "demo::tag:demo");
    Ok(())
}

// The type. `#[oxdock_type]` implements `OxDockType` on the payload struct
// itself. The default is the heap path: the word holds a thin pointer to
// an owned box. Heap payloads require `Clone + PartialEq + Display +
// Debug + Send + Sync`.

/// Opaque label type.
#[oxdock_type(name = "TAG")]
#[derive(Debug, Clone, PartialEq)]
struct Tag(String);

impl fmt::Display for Tag {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "tag:{}", self.0)
    }
}

// The functions. `#[oxdock_func(pure)]` implements `OxDockFn` on a
// registration marker named after the function (`make_tag` becomes
// `MakeTag`). The DSL name defaults to the uppercased Rust name.
// `Value::mint_heap` with the payload type's own descriptor mints a word
// of the registered type, and `read_heap` with that descriptor reads it
// back. No name lookup runs anywhere on this path.

/// Mint one opaque label.
#[oxdock_func(pure)]
fn make_tag() -> DiagnosticResult<oxdock::Value> {
    Ok(oxdock::Value::mint_heap(Tag::descriptor(), Tag("demo".into())))
}

/// Read the payload back out through a descriptor-checked typed read.
#[oxdock_func(pure, returns = TypeTag::String)]
fn read_tag(val: oxdock::Value) -> DiagnosticResult<oxdock::Value> {
    let Some(tag) = val.read_heap::<Tag>(Tag::descriptor()) else {
        return Err(Diagnostic::new(
            "test.docs.read_tag",
            "READ_TAG() expects a TAG value".to_string(),
            Diagnostic::make_fields(&[]),
        ));
    };
    Ok(oxdock::Value::string(tag.0.clone()))
}
```

The shape is always the same. `LET $t: TAG = MAKE_TAG()` calls a host
function like any native one: arity, depth budget, and the declared `TAG`
coercion apply uniformly. `READ_TAG($t)` reclaims the payload through an
id checked read. `{{ $t }}` renders the custom value through its
`Display`, so interpolation, `WRITE`, and equality treat host values like
native ones. `TYPES()` lists every registered name and
`TYPE_DESCRIBE("TAG")` returns its summary and docs, so scripts introspect
host surface exactly like native surface. Script `TYPE` aliases ride the
same listing: `TYPES()` includes alias names and `TYPE_DESCRIBE("PERSON")`
reports the canonical target spelling.

Host types stay opaque:
literal syntax, `$var.key` traversal, and `FOR` iteration remain `LIST`
and `MAP` only, so queryable containers expose host accessor functions
(`MATRIX_GET($m, $row, $col)`) instead of new syntax.

### Reference: closed string sets from a Rust enum

You can turn a Rust enum into a fixed set of allowed strings for
scripts. In the example below:

1. The Rust variant is `FastPath`.
2. The macro makes the script string `"fast_path"` from it.
3. You register the set under a name you pick: `"MODE"`.
4. A script writes `LET $m: MODE = "fast_path"`. Any other string fails.

That is the whole translation. Write `FastPath` in Rust, register
`MODE` yourself, and write `"fast_path"` in scripts. The example
runs as written:

```rust
use oxdock::{DiagnosticResult, Engine, HostModule, OxDockFn, Value, oxdock_enum, oxdock_func};
use oxdock::oxdock_core::OxDockLiteralEnum;
use oxdock::oxdock_core::TypeTag;

/// Closed string set of engine modes. The macro turns each
/// PascalCase variant into its snake_case literal at compile time:
/// `FastPath` becomes `"fast_path"`.
#[oxdock_enum]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    FastPath,
    SlowPath,
}

/// Describe one mode, or `none` when the argument is omitted.
#[oxdock_func(pure, returns = TypeTag::String)]
fn describe_mode(
    /// Optional mode. `#[literal_enum]` parses the script word
    /// back into the enum; omission extracts to `None`.
    #[optional]
    #[literal_enum]
    mode: Option<Mode>,
) -> DiagnosticResult<Value> {
    Ok(Value::string(match mode {
        Some(mode) => mode.to_literal().to_string(),
        None => "none".to_string(),
    }))
}

fn main() -> anyhow::Result<()> {
    let mut engine = Engine::new();
    let mut module = HostModule::new("DEMO");
    module.funcs = vec![DescribeMode::registration()];
    // Registered under this exact ALL_UPPERCASE name. The name is
    // supplied here, not derived from the enum name `Mode`.
    engine.register_module(module.with_literal_type::<Mode>("MODE"));

    let temp = oxdock::GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let steps: Vec<oxdock::oxdock_parser::Step> = oxdock::oxdock! {
        modules: [DEMO],
        IMPORT [DEMO]
        LET $m: MODE = "fast_path"
        LET $label: STRING = DESCRIBE_MODE($m)
        LET $none: STRING = DESCRIBE_MODE()
    };
    let run = engine.run_steps_without_snapshot(&root, &steps)?;
    assert_eq!(run.bindings["m"].as_str(), Some("fast_path"));
    assert_eq!(run.bindings["label"].as_str(), Some("fast_path"));
    assert_eq!(run.bindings["none"].as_str(), Some("none"));
    Ok(())
}
```

Scripts can declare a set like this without Rust too:
`TYPE ROLE = "full" | "prose"`. Only `"full"` and `"prose"` pass.
Any other string fails and names the set.

### Reference: stateful functions

Without `pure`, the first parameter must be `cx: &mut StepCtx<P>`, which
exposes variables, environment, pipes, and IO. Override the DSL name and
the declared return type explicitly when the defaults do not fit:

```rust
use oxdock::{DiagnosticResult, HostModule, OxDockFn, StepCtx, oxdock_func};
use oxdock::oxdock_core::TypeTag;
use oxdock::oxdock_core::ProcessManager;

/// Read an environment variable, defaulting to empty.
#[oxdock_func(name = "ENV_OR", returns = TypeTag::String)]
fn env_or<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    key: String,
) -> DiagnosticResult<oxdock::Value> {
    Ok(oxdock::Value::string(cx.get_env(&key).unwrap_or_default()))
}

fn main() {
    let mut engine = oxdock::Engine::new();
    engine.register_module(HostModule {
        name: "DEMO".to_string(),
        funcs: vec![EnvOr::registration()],
        // Opaque custom types (`#[oxdock_type]` descriptors) this module's
        // functions mint or accept. Empty: the examples register types on
        // the engine directly, or use none.
        types: vec![],
        // Named MAP shapes for functions returning structured bundles
        // (field tables like `NET_LISTEN_INFO`). These return scalars and
        // opaque tags only, so none.
        record_schemas: vec![],
        // Closed literal sets (`#[oxdock_enum]`) this module exports.
        // None in this example.
        literal_types: vec![],
        // Shared state for function bodies, read with
        // `cx.module_state::<T>("MODULE")` and attached with
        // `.with_state(...)`. These are stateless, so none.
        states: vec![],
    });
}
```

Parameters accept `Value`, `String`, `i64`, `f64`, and `bool`, in either
form. Stateful markers register exactly like pure ones. Pure functions run
on the compiled math path too; stateful ones stay on the AST path unless
they opt in with `#[oxdock_func(rpn)]` (as `GLOB` does).

### Reference: inline types

`#[oxdock_type(inline)]` selects the zero allocation path for `Copy`
scalars that fit in 64 bits: the word holds the value bytes directly. This
is the same derivation the startup integer, float, boolean, and handle
types use:

```rust
use oxdock::{HostModule, OxDockType, oxdock_type};
use std::fmt;

/// Entity handle.
#[oxdock_type(name = "ENTITY", inline)]
#[derive(Debug, Clone, Copy, PartialEq)]
struct EntityId(u64);

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "entity#{}", self.0)
    }
}

fn main() {
    let mut engine = oxdock::Engine::new();
    engine.register_module(HostModule {
        name: "DEMO".to_string(),
        funcs: vec![],
        // Inline payload registered on its owning module.
        types: vec![EntityId::descriptor()],
        record_schemas: vec![],
        // Closed literal sets (`#[oxdock_enum]`) this module exports.
        // None in this example.
        literal_types: vec![],
        states: vec![],
    });
    let val = oxdock::Value::mint_inline(EntityId::descriptor(), EntityId(7));
    assert_eq!(val.inline_bits(), 7);
    assert_eq!(format!("{val}"), "entity#7");
    assert_eq!(val.clone(), val);
}
```

Four limits decide what can ride inline:

1. **Fixed 64 bit slot.** Anything larger panics at mint time (a runtime
   check, not a compile time one).
2. **`Copy` payloads only.** Inline clones copy bits and drops do
   nothing, which resource owning types cannot satisfy.
3. **No variable length data.** `STRING`, `LIST`, and `MAP` can never fit
   a fixed slot and stay behind the pointer.
4. **Widening punishes everything.** A bigger slot means fewer words per
   cache line and costlier moves for the scalars that dominate scripts.

One boundary to keep straight: words stored inside a `LIST` or `MAP`
live in that container's heap buffer, so inline describes the payload
encoding, not a promise that every word sits on the stack.

### Reference: queryable containers

Opaque types can still answer queries: pair the payload with host
accessor functions and scripts read cells, lengths, and keys through
ordinary calls, with no new syntax. The example below mints a grid and
reads one cell through its accessor; from a script the same call spells
`LET $c: INT = MATRIX_GET($m, 0, 1)`. Key paths and `FOR` iteration stay
unavailable by the boundary above.

```rust
use oxdock::{Diagnostic, DiagnosticResult, HostModule, OxDockFn, OxDockType, Value, oxdock_func, oxdock_type};
use oxdock::oxdock_core::TypeTag;
use std::fmt;

/// Integer grid with no literal syntax: scripts query it through functions.
#[oxdock_type(name = "MATRIX")]
#[derive(Debug, Clone, PartialEq)]
struct Matrix(Vec<Vec<i64>>);

impl fmt::Display for Matrix {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "matrix[{}x{}]", self.0.len(), self.0.first().map_or(0, Vec::len))
    }
}

/// Mint a fixed 1x2 grid.
#[oxdock_func(pure)]
fn make_matrix() -> DiagnosticResult<Value> {
    Ok(Value::mint_heap(
        Matrix::descriptor(),
        Matrix(vec![vec![1, 2]]),
    ))
}

/// Read one cell by row and column.
#[oxdock_func(pure, returns = TypeTag::Int)]
fn matrix_get(board: Value, row: i64, col: i64) -> DiagnosticResult<Value> {
    let Some(grid) = board.read_heap::<Matrix>(Matrix::descriptor()) else {
        return Err(Diagnostic::new(
            "test.docs.matrix_get",
            "MATRIX_GET() expects a MATRIX value".to_string(),
            Diagnostic::make_fields(&[]),
        ));
    };
    let cell = usize::try_from(row)
        .ok()
        .and_then(|r| grid.0.get(r))
        .and_then(|r| usize::try_from(col).ok().and_then(|c| r.get(c)))
        .copied()
        .ok_or_else(|| {
            Diagnostic::new(
                "test.docs.matrix_out_of_bounds",
                "index out of bounds".to_string(),
                Diagnostic::make_fields(&[]),
            )
        })?;
    Ok(Value::int(cell))
}

fn main() -> anyhow::Result<()> {
    let word = Value::mint_heap(Matrix::descriptor(), Matrix(vec![vec![1, 2]]));
    let cell = matrix_get(word, 0, 1).unwrap();
    assert_eq!(cell.as_i64(), Some(2));

    let mut engine = oxdock::Engine::new();
    engine.register_module(HostModule {
        name: "DEMO".to_string(),
        funcs: vec![
            MakeMatrix::registration(),
            MatrixGet::registration(),
        ],
        // Opaque custom types (`#[oxdock_type]` descriptors) this module's
        // functions mint or accept.
        types: vec![Matrix::descriptor()],
        // Named MAP shapes for functions returning structured bundles
        // (field tables like `NET_LISTEN_INFO`). These return scalars and
        // opaque tags only, so none.
        record_schemas: vec![],
        // Closed literal sets (`#[oxdock_enum]`) this module exports.
        // None in this example.
        literal_types: vec![],
        // Shared state for function bodies, read with
        // `cx.module_state::<T>("MODULE")` and attached with
        // `.with_state(...)`. These are stateless, so none.
        states: vec![],
    });
    let temp = oxdock::GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let run = engine.run_script(
        &root,
        "IMPORT [DEMO]\nLET $m: MATRIX = MAKE_MATRIX()\nLET $c: INT = MATRIX_GET($m, 0, 1)\n",
    )?;
    assert_eq!(run.bindings["c"].as_i64(), Some(2));
    Ok(())
}
```

### Reference: evaluation paths and the `rpn` flag

Two evaluators run scripts, and the distinction decides where a host
function may run. The AST evaluator walks the parsed tree one step at a
time. Every step knows its line number, so failures name it (`step 1:
INT() expects 1 argument(s), got 2`). Scopes, pipes, declarations, and
every statement form live here. The RPN evaluator runs arithmetic and
comparison expressions compiled to a flat stack-machine program
(`PushConst`, `LoadVar`, `Call`, `Add`, ...). A stack program carries
values only: no statements, no scopes, no pipes, and no step numbers, so
a failing call inside math reports the bare error (`INT() expects 1
argument(s), got 2`).

The tradeoff is expressiveness against compactness, not speed. The tree
can say anything the language can say, with errors that point at the
script. The stack program can only compute values, which is exactly what
math needs and nothing more. That is why not everything runs on RPN:
statements, declarations, scoping, and IO orchestration have no stack
encoding, and step-numbered errors require the tree.

For host functions the rule follows from that split. Pure functions take
only values and touch nothing, so they run on both paths with no flag.
Stateful functions default to AST-only. Opt in with
`#[oxdock_func(rpn)]` only for read-only queries that stay meaningful
inside math (`GLOB`, `LOAD_TOML`, `LOAD_JSON` do this): the function
still receives full step context, but its failures lose their step
numbers. Side-effecting stateful functions stay out, since stack-order
execution with step-less errors is the worst place for an effect to go
wrong.

### Why embedding Rust here stays simple

Compared against embedding Rust in Python, there are three structural
reasons the host boundary stays small, and none of them are API polish.

#### No foreign runtime to host

Embedding Rust in Python means linking an interpreter, managing the
GIL, and marshaling across two object models with different lifetimes.
OxDock functions are plain Rust functions returning `Result<Value>`:
the VM is just the calling convention, and values are fixed size words
with deterministic lifetimes, so there is nothing to pin, nothing
reference counted, and nothing kept alive across the boundary.

#### No binding layer

The Python path needs module registration plus type conversions
negotiated with dynamic types. `#[oxdock_func]` derives the
registration marker, the arity gate, and the `String`, `i64`, `f64`,
`bool`, and `Value` extraction from the signature, and doc comments
become introspectable metadata for free.

#### No build system dance

No maturin, no ABI tags, and no wheels built per interpreter. The host
crate depends on `oxdock-core` and calls `Engine::register_module`.
The one thing Python still wins is its C ABI as a stable interop target
for other languages. The OxDock boundary is Rust only, which is exactly
what keeps it cheap.

Use the macros (macros-only build, no CLI):

```sh
cargo add oxdock --no-default-features
```

Or pin the version in `Cargo.toml`:

```toml
[dependencies]
oxdock = { version = "0.62.0-alpha", default-features = false }
```

## Glossary

- **AST**: The parsed tree of a script. Statements, declarations, and IO walk this tree one step at a time.
- **Descriptor**: One type's static singleton: its name, docs, and the vtable every value of that type carries.
- **Fat pointer**: A pointer that carries metadata alongside the address. Words avoid them: every payload type is sized, so payload pointers stay thin.
- **Heap**: Memory for data that outgrows the stack. Container contents and non-inline payloads live here, each owned by exactly one word.
- **Inline**: Payload bytes carried inside the word itself, with zero allocation. Available to `Copy` scalars that fit in 64 bits.
- **NaN boxing**: A technique that packs values into 64 bits by reusing NaN float patterns. Denser than 16 byte words at the cost of pointer masking and constrained host values.
- **Payload**: The 64 bit data half of a word: either inline bytes or a pointer to one owned box.
- **Plugin**: A host extension module ([NET](https://github.com/jzombie/rust-oxdock/blob/main/crates/plugins/oxdock-net-plugin/README.md), [SSH](https://github.com/jzombie/rust-oxdock/blob/main/crates/plugins/oxdock-ssh-plugin/README.md), [MARKDOWN](https://github.com/jzombie/rust-oxdock/blob/main/crates/plugins/oxdock-markdown-plugin/README.md)) loaded with IMPORT, bringing extra functions into script scope.
- **Provenance**: The recorded origin of a pointer, which Rust uses to judge whether a memory access is valid. Round tripping through the same box type preserves it.
- **RPN**: Reverse Polish Notation: arithmetic compiled to a flat stack program instead of tree walking.
- **Vtable**: The operations half of a descriptor: function pointers that clone, drop, compare, and render values of that type.
- **Word**: The fixed 128 bit unit of every script value: a descriptor pointer plus a payload.

## License

`OxDock` is distributed under the terms of the [Apache License (Version 2.0)](https://github.com/jzombie/rust-oxdock/blob/main/LICENSE).
