#![doc = include_str!("../README.md")]

pub mod diagnostics;
mod funcs;
pub mod markdown;

pub use funcs::module_with;
use oxdock_core::HostModule;
pub use oxdock_process::DefaultProcessManager;

/// The `MARKDOWN` host module with the default process manager.
pub fn module() -> HostModule<DefaultProcessManager> {
    module_with()
}
