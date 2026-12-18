#![doc = include_str!("../README.md")]

pub mod backend;
pub mod diagnostics;
pub mod slot;
pub mod spill;

pub use backend::{
    KeeperGuard, PipeInfo, PipeInner, PipeKindDesc, ScriptPipe, ScriptPipeEndpoint, inspect, peek,
    script_backend,
};
pub use slot::{
    Materialized, PipeHandle, SharedInput, SharedOutput, Slot, materialize, new_handle_in_task,
};
#[cfg(not(miri))]
pub use slot::{OsPipeEntry, OsPipeReader, OsPipeWriter, create_os_pipe};
pub use spill::{DEFAULT_MAX_BACKLOG, DEFAULT_SPILL_THRESHOLD, SpillBuffer};
