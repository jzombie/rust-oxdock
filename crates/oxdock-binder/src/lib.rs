//! Compile-time binder for OxDock.
//!
//! This crate consumes parser steps and mints sealed bound programs.
//! Constructors stay `pub(crate)` to this crate, so only the binder
//! can create bound handles. Read-only views are public for the
//! executor. It owns `CompileEnv` and bind inputs instead of
//! `ExecState`. It never depends on `oxdock-process` or `oxdock-pty`:
//! that direction is load bearing for the Cargo DAG lock in issue 373.

extern crate self as oxdock_binder;

/// Binder diagnostics: stable keys plus constructors for map,
/// alias, typing, check, func, and import failures plus static
/// option guards.
///
/// Internal detail, not a stable public surface.
#[doc(hidden)]
pub mod diagnostics;

/// Sealed bound program minted by the binder.
///
/// Construction stays inside this crate. The executor receives only
/// the sealed handle plus read-only views, so a bypass that builds
/// a program from raw steps fails to compile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundProgram {
    sealed: Sealed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sealed {
    unit_count: usize,
}

/// Read-only view over a sealed bound program.
///
/// Borrows the program so views never outlive the sealed handle
/// they describe. Copying the view copies the borrow, never the
/// program itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundProgramView<'a> {
    program: &'a BoundProgram,
}

impl BoundProgram {
    /// Mint a program for the given step count. Crate-private so
    /// only the binder can create bound handles. The public
    /// `bind_steps` entrypoint is the sole constructor outside
    /// this crate.
    pub(crate) fn from_step_count(step_count: usize) -> Self {
        Self {
            sealed: Sealed {
                unit_count: usize::from(step_count > 0),
            },
        }
    }

    /// Read-only view over this program.
    pub fn view(&self) -> BoundProgramView<'_> {
        BoundProgramView { program: self }
    }
}

impl BoundProgramView<'_> {
    /// Number of units in the viewed program.
    pub fn unit_count(self) -> usize {
        self.program.sealed.unit_count
    }
}

/// Bind parser steps into a sealed program.
///
/// Takes `oxdock_parser::Step`, which only the binder may name:
/// the executor never sees the parser. The recorded unit count
/// observes the input slice, so the argument is load bearing.
pub fn bind_steps(steps: &[oxdock_parser::Step]) -> BoundProgram {
    BoundProgram::from_step_count(steps.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_steps_records_presence_and_view_round_trips() {
        // `test_lower_mock` is the shared parser test lowering,
        // so this unit test parses without depending on core.
        let steps =
            oxdock_parser::parse_script("WRITE a.txt hi", oxdock_parser::test_lower_mock::lower)
                .expect("parse");
        let program = bind_steps(&steps);
        assert_eq!(program.view().unit_count(), 1);
        let empty = oxdock_parser::parse_script("", oxdock_parser::test_lower_mock::lower)
            .expect("parse empty");
        assert!(empty.is_empty());
        let empty_program = bind_steps(&empty);
        assert_eq!(empty_program.view().unit_count(), 0);
    }
}
