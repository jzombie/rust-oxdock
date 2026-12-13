//! Bound-only executor for OxDock.
//!
//! This crate runs sealed binder programs and never names
//! `oxdock-parser`. Its `Cargo.toml` lists no parser dep, so a fresh
//! raw `Step` loop or a `parse_spelling` call fails with E0433.
//! Sealed constructors in `oxdock-binder` stay private there, so
//! fabricated programs fail on privacy. That geometry is the Cargo
//! DAG lock from issue 373.

extern crate self as oxdock_exec;

use oxdock_binder::BoundProgramView;
use oxdock_process::ProcessManager;

/// Capture-sink construction over the shared spill buffer.
///
/// Moved here from `oxdock-core` as the first §8 migration cut:
/// the spill thresholds plus constructor live with the executor,
/// and core re-exports the module so existing paths keep working.
/// Hidden until the driver migrates: this is cross-crate facade
/// plumbing, not a stable public surface.
#[doc(hidden)]
pub mod capture;

/// Canonical DSL names of the compiled-in STD functions.
///
/// Moved here from `oxdock-core` as the first §8 migration cut:
/// the single source of truth for registry names lives with the
/// executor, and core re-exports the module so existing paths
/// keep working. Hidden until the driver migrates: this is
/// cross-crate facade plumbing, not a stable public surface.
#[doc(hidden)]
pub mod function_names;

/// Typed pipeline exit request plus exit-code walkers.
///
/// Moved here from `oxdock-core` as the §8.23 migration cut:
/// the request type, the keyed exit-requested diagnostic, and the
/// wait-status render helpers live with the executor, and core
/// re-exports the module so existing paths keep working.
/// Hidden until the driver migrates: this is cross-crate facade
/// plumbing, not a stable public surface.
#[doc(hidden)]
pub mod exit;

/// Execute a sealed bound program view.
///
/// Placeholder for the bound driver that moves here from
/// `oxdock-core`. The signature demands a binder sealed handle,
/// so no raw step slice can reach dispatch.
pub fn execute_bound_view(view: BoundProgramView<'_>) -> usize {
    view.unit_count()
}

/// Process manager bound placeholder: proves the executor links
/// the process abstraction while the driver still lives in core.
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
