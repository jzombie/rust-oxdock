#![allow(rustdoc::invalid_codeblock_attributes)]
#![doc = include_str!("../docs/crate_docs.md")]

// Re-exported unconditionally so `oxdock!` expansions (which emit absolute
// `oxdock_parser::...` paths) resolve for consumers that depend only on `oxdock`,
// including `--no-default-features` (macros-only) builds.
pub use oxdock_build;
pub use oxdock_core;
pub use oxdock_fs::{GuardedPath, PathResolver};
pub use oxdock_parser;

// Core runner surface flattened for embedders: the lazy snapshot default
// plus its IO handle, without reaching into `oxdock_core`.
pub use oxdock_core::{ExecIo, run_steps_with_lazy_snapshot};

pub use oxdock_macros::{oxdock, oxdock_embed, oxdock_prepare};

pub use oxdock_func_macro::{oxdock_enum, oxdock_func, oxdock_type};

// Core diagnostic types flattened for embedders (unconditional so
// `--no-default-features` library builds resolve `oxdock::Diagnostic`).
pub use oxdock_core::{Diagnostic, DiagnosticResult};

// CLI runner logic stays in `oxdock-cli`; this re-export is the identical entry point.
#[cfg(feature = "cli")]
pub use oxdock_cli::{
    EndpointFlags, Engine, EngineOutput, ExecState, ExecutionResult, FuncKind, FuncMeta, FuncParam,
    Guard, HostModule, HostRegistration, NativeFn, Options, OxDockFn, OxDockType, PureFn,
    ScriptSource, Step, StepCtx, StepKind, TypeDescriptor, Value, execute, execute_with_result,
    flatten_chain, parse_script, parse_script_with_modules, process_exit_code, run, run_script,
    run_steps, run_steps_with_context, run_steps_with_context_result,
    run_steps_with_manager_with_modules, run_steps_without_snapshot, shell_program, usage,
};
// `build_registry` only exists when the `net` feature is on (`cli` implies
// `net`, so this is present in every facade build with `cli`).
#[cfg(all(feature = "cli", feature = "net"))]
pub use oxdock_cli::build_registry;
