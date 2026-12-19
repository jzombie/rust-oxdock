#![doc = include_str!("../README.md")]
mod builder;
pub mod builtin_env;
mod child;
pub mod clock;
mod contract;
pub mod diagnostics;
pub mod env_policy;
mod expand;
#[cfg(feature = "mock-process")]
mod mock;
pub mod pump;
pub mod serial_cargo_env;
mod shell;
mod shell_manager;
#[cfg(miri)]
mod synthetic;

pub use builder::{CommandBuilder, CommandOutput, CommandSnapshot, PipedChild};
pub use builtin_env::BuiltinEnv;
pub use child::ChildHandle;
pub use clock::unix_now;
pub use contract::{
    BackgroundHandle, CommandContext, CommandMode, CommandOptions, CommandResult, CommandStderr,
    CommandStdin, CommandStdout, INHERIT_STDOUT_ENV_VAR, PROCESS_DEBUG_ENV_VAR, ProcessManager,
    SharedInput, SharedOutput,
};
#[cfg(not(miri))]
pub use contract::{OsPipeReader, OsPipeWriter, create_os_pipe};
pub use env_policy::{
    check_spawn_anchors, has_var, is_sanctioned_seed, names_eq, needs_path_lookup, seed_defaults,
    seed_differs, seed_transport, seeded_env_names,
};
pub use expand::{
    BareArgError, CallArgVecInput, ConstArgResolver, RawPlaceholderResolver, StreamingExpand,
    TemplateDelimiters, TraverseTemplateInput, format_value_for_string, resolve_call_arg_vec,
    traverse_template_path,
};
pub use oxdock_sys_test_utils::TestEnvGuard;
pub use pump::{CancelGuard, CancelHub, PUMP_CHUNK, read_pump_chunk, run_guarded};
pub use shell::{
    ShellLauncher, batch_shell, interpreter_exe, shell_program, spawn_interactive_shell,
};
pub use shell_manager::ShellProcessManager;

#[cfg(feature = "mock-process")]
pub use mock::{
    MockHandle, MockProcessManager, MockRunArgvCall, MockRunCall, MockSpawnArgvCall, MockSpawnCall,
    MockStreamMode,
};

#[cfg(miri)]
pub use synthetic::{SyntheticBgHandle, SyntheticProcessManager};

#[cfg(not(miri))]
pub type DefaultProcessManager = ShellProcessManager;

#[cfg(miri)]
pub type DefaultProcessManager = SyntheticProcessManager;

pub fn default_process_manager() -> DefaultProcessManager {
    DefaultProcessManager::default()
}
