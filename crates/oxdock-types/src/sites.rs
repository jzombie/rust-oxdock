//! Definition-site coordinates shared by binding and execution.
//!
//! One `(line, col)` pair per declaring step. Bundled (never a bare
//! tuple) so registration, scope-key, and retention call sites cannot
//! transpose the pair. Copy for cheap key threading; no `Default` so
//! synthetic `(0, 0)` origins stay explicit via `unknown()` at each
//! call site.

/// Definition-site coordinates for one declaring step: its `(line, col)`
/// in the defining unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DefSite {
    pub line: usize,
    pub col: usize,
}

impl DefSite {
    pub fn new(line: usize, col: usize) -> Self {
        Self { line, col }
    }

    /// Synthetic origin for unit roots and unbalanced drains:
    /// hand-built steps with no coordinates land here too.
    pub fn unknown() -> Self {
        Self { line: 0, col: 0 }
    }
}
