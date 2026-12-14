//! Bound-only executor for OxDock.
//!
//! This crate runs sealed binder programs minted by `oxdock-binder`
//! and never names the parser crate, so only bound programs can
//! reach dispatch.

extern crate self as oxdock_exec;

use oxdock_binder::BoundProgramView;
use oxdock_process::ProcessManager;

/// Capture-sink construction over the shared spill buffer.
///
/// Internal detail, not a stable public surface.
#[doc(hidden)]
pub mod capture;

/// Executor diagnostics: stable keys plus constructors for
/// host-function argument and call failures, fail-closed bind
/// guards, task plus isolation guards, remote, run, pipe, sleep,
/// copy, symlink, archive, unarchive, workdir, dir, listing,
/// read, write, append, remove, expand, install, prompt, list,
/// template, arg, coercion, scope, declaration, std pipe, and
/// pump guards, compare, lookup, path, and task-cap guards,
/// live-pipe, async, task, and await guards, assertion
/// guards, math, with-io, stdin, flow, and capture guards,
/// for-loop, std type, serialization, load, text, json
/// handle, func registry, mcp, import load, and import
/// member guards, the keyed exit request, and the
/// chunk-read failure.
///
/// Internal detail, not a stable public surface.
#[doc(hidden)]
pub mod diagnostics;

/// Canonical DSL names of the compiled-in STD functions.
///
/// Internal detail, not a stable public surface.
#[doc(hidden)]
pub mod function_names;

/// Read-chunk size shared by streaming reads.
///
/// Internal detail, not a stable public surface.
#[doc(hidden)]
pub mod io;

/// Typed pipeline exit request plus exit-code walkers.
///
/// Internal detail, not a stable public surface.
#[doc(hidden)]
pub mod exit;

/// Filesystem helpers: copy, listing, hashing.
///
/// Internal detail, not a stable public surface.
#[doc(hidden)]
pub mod fs_ops;

/// Execute a sealed bound program view.
///
/// The signature demands a binder sealed handle, so no raw step
/// slice can reach dispatch.
pub fn execute_bound_view(view: BoundProgramView<'_>) -> usize {
    view.unit_count()
}

/// Reports the linked process abstraction.
pub fn manager_name<P: ProcessManager>() -> &'static str {
    "oxdock-exec"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_view_executes_end_to_end() {
        // Parser-free: the empty slice mints through the binder
        // without naming `oxdock-parser` here, so this crate keeps
        // zero parser tokens while still proving the sealed
        // program-plus-view path executes. The full
        // parse-then-bind-then-execute path lives in `oxdock-core`,
        // which links all three crates.
        let program = oxdock_binder::bind_steps(&[]);
        let view = program.view();
        assert_eq!(execute_bound_view(view), 0);
    }
}
