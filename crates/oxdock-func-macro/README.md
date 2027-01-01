# oxdock-func-macro

Host export attribute macros for OxDock DSL native and host functions and types.

> Part of the [OxDock](https://github.com/jzombie/rust-oxdock) workspace.

Three attribute macros cover the host extension points, and each derives from the annotated item plus its doc comments with no registration boilerplate.

`#[oxdock_func]` turns a Rust function into a DSL callable. The macro derives a registration marker (the UpperCamelCase of the function name) implementing `OxDockFn`; group markers into a `HostModule` for `Engine::register_module`. `#[oxdock_func(pure)]` selects context free functions, which run on both the AST and the compiled RPN math paths. Plain `#[oxdock_func]` selects stateful functions taking `cx: &mut StepCtx<P>` first. The DSL name defaults to the uppercased Rust name and the declared return type comes from `returns = TypeTag::...`. Every builtin dogfoods the same derivation.

`#[oxdock_type]` turns a Rust struct into a DSL payload type with one canonical descriptor singleton. The default heap mode stores the value behind an exclusively owned thin pointer. `shared` stores it in a reference counted buffer, so cloning bumps a count instead of copying and mutation detaches first. `inline` stores `Copy` scalars fitting in 64 bits directly in the word with zero allocation. Hosts mint words with `Value::mint_heap`, `Value::mint_heap_shared`, or `Value::mint_inline`, and read them back with `Value::read_heap`, `Value::read_heap_mut`, or `Value::read_inline`.

`#[oxdock_enum]` turns a unit-only Rust enum into a closed OxDock string set. The macro derives `OxDockLiteralEnum` from the variant list (snake_case spellings by default, `rename_all` picks `lowercase`, `kebab-case`, or `exact`, and `#[oxdock_enum(name = "...")]` on one variant overrides its spelling). Register the set on a host module with `.with_literal_type::<TheEnum>("THE_ENUM")` for scripts to bind by name, and type parameters with `#[literal_enum]` so the generated extractor parses the word back into the enum.

The three spellings of one variant, each decided at its own site:

- Rust variant `FastPath`: the macro converts the ident to the literal `"fast_path"` at compile time (snake_case by default, or the configured `rename_all` / per-variant spelling). Nothing infers it at runtime.
- Registration name `MODE`: supplied verbatim to `.with_literal_type::<Mode>("MODE")`, never derived from the enum name. Scripts reference it as the type word `MODE`, which the DSL grammar requires to be ALL_UPPERCASE.
- Script value `"fast_path"`: matched exactly against the baked-in literals, with no case folding.

See the [runnable example](https://github.com/jzombie/rust-oxdock/blob/main/crates/oxdock-core/src/exec/engine.rs) in `oxdock-core`: it defines a closed enum set, registers it under an ALL_UPPERCASE name, and binds it from a script.


## Design notes

Host export macros for DSL native and host functions (`#[oxdock_func]`),
host-defined types (`#[oxdock_type]`), and closed enum sets
(`#[oxdock_enum]`).

Writing a registry entry by hand means a `FuncMeta` literal, an arity
check, and `Vec<Value>` unpacking per function. The attribute macro
derives all of that from the Rust signature plus doc comments; the
runnable example lives in the `oxdock-core` `Engine` docs. It is not
duplicated here: a proc-macro crate cannot depend on its own downstream
consumers, and an uncompiled duplicate would rot.

Storage modes for `#[oxdock_type]` (the annotated struct IS the payload):

- Default (heap): the word holds a thin pointer to an owned `Box<T>`,
  one allocation per word. Requires `Clone + PartialEq + Display +
  Debug + Send + Sync + 'static`.
- `inline`: the word holds `T`'s bytes directly in the 64-bit payload,
  zero allocation. Requires `Copy` plus the heap bounds, and
  `size_of::<T>() <= 8` (checked at mint time).

The startup-registered types use the identical macro: integers, floats,
booleans, and handles are `inline` payloads; text, lists, maps, paths,
durations, and pipes are heap payloads.

Contract for the annotated function:

- `#[oxdock_func(pure)]`: no context parameter. The function runs on both
  the AST and the compiled RPN math paths. Usable parameter types are
  `Value`, `String`, `i64`, `f64`, and `bool`.
- `#[oxdock_func]`: first parameter must be `cx: &mut StepCtx<P>` (any
  generic name). The function runs on the AST path with full step context.
  Add `rpn` to also run on the compiled math path (`GLOB`, `LOAD_TOML`,
  and `LOAD_JSON` opt in; everything else stays AST-only).
- Return type must be `DiagnosticResult<Value>` (spelled `::oxdock_core::DiagnosticResult<Value>`).
- The DSL name defaults to the uppercased Rust name (`load_toml` becomes
  `LOAD_TOML`); override with `name = "..."`. The declared return type
  comes from `returns = TypeTag::...` (a `TypeTag` expression) and
  defaults to none.
- `template = path::to::twin` links a pure string projection for
  `{{ }}` placeholder calls: the twin takes the same parameters
  minus `cx` and answers strings, bailing on words that need step
  IO. Valid only on stateful functions; pure functions already run
  in templates.
- The first doc-comment line becomes `FuncMeta.summary`; the full doc
  text becomes `FuncMeta.docs`. Override the summary with `summary = "..."`.
- Repeatable `#[example(name = "...", code = "...")]` attributes become
  `FuncMeta.examples`: executable `oxdock` snippets rendered into the
  generated reference and executed by docs_conformance. Optional
  `fence_meta = "..."` carries the fence info string
  (`expect_error:"..."`, `roots:unified`, ...). Bodies are raw
  strings, so `code = r#"..."#` keeps multi-line scripts legible;
  raise the hash count (`r###"..."###`) when the script itself
  contains a `"#` run (markdown headings like `"## Title"`).

The macro keeps the original function untouched (still directly callable
and unit testable) and emits one sibling next to it: a registration
marker struct named after the function in `UpperCamelCase` (`make_tag`
becomes `MakeTag`) implementing `::oxdock_core::OxDockFn`. Pass the
marker into a `HostModule` for `Engine::register_module`. Generated code names `::oxdock_core::`
paths, so using crates need it as a direct dependency.

Types map to DSL parameters as follows: `String` accepts `STRING` only;
`i64` accepts `Int` only (convert explicitly with `INT()`); `f64`
accepts finite `Float` and `Int`; `bool` accepts `Bool` and
`"true"`/`"false"` strings; `Value` accepts anything; an
`OxDockLiteralEnum` parameter marked `#[literal_enum]` accepts the
enum's literal set and arrives in the body as the enum. Converters
(`INT()`, `FLOAT()`) widen their own inputs through `#[union]`;
consumers stay strict. Arity failures report
`{NAME}() expects {n} argument(s), got {m}`.

## License

`oxdock-func-macro` is distributed under the terms of the [Apache License (Version 2.0)](https://github.com/jzombie/rust-oxdock/blob/main/LICENSE).
