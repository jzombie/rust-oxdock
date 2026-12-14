//! Capture-sink construction over the shared spill buffer.
//!
//! The buffer implementation lives in `oxdock-pipe` (pipe backlogs and
//! capture sinks share it); this module keeps the spill/backlog
//! thresholds small under the `test-harness` feature or `cfg(test)`
//! so tests exercise the spill path without multi-megabyte payloads,
//! and the threshold-aware constructor production and tests share.
//! `cfg(test)` alone cannot cover downstream test suites: Cargo sets
//! it only for the crate under test, never for its dependencies, so
//! `oxdock-core` tests enable the small thresholds through the
//! `test-harness` feature instead.

/// Memory threshold before spilling to disk.
#[cfg(not(any(test, feature = "test-harness")))]
#[cfg_attr(miri, allow(dead_code))]
pub const SPILL_THRESHOLD: usize = 8 * 1024 * 1024; // 8 MiB
#[cfg(any(test, feature = "test-harness"))]
#[cfg_attr(miri, allow(dead_code))]
pub const SPILL_THRESHOLD: usize = 1024 * 1024; // 1 MiB for tests

/// Maximum active backlog before returning an error.
#[cfg(not(any(test, feature = "test-harness")))]
#[cfg_attr(miri, allow(dead_code))]
pub const MAX_BACKLOG: u64 = 100 * 1024 * 1024; // 100 MiB
#[cfg(any(test, feature = "test-harness"))]
#[cfg_attr(miri, allow(dead_code))]
pub const MAX_BACKLOG: u64 = 2 * 1024 * 1024; // 2 MiB for tests

pub use oxdock_pipe::SpillBuffer;

/// Spill buffer with this crate's thresholds (see above). Production and
/// tests construct through here so both honor the same cfg-selected
/// values; the pipe backend constructs through `oxdock-pipe` directly.
pub fn new_spill_buffer() -> SpillBuffer {
    SpillBuffer::with_thresholds(SPILL_THRESHOLD, MAX_BACKLOG)
}
