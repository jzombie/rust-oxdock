// Single integration test binary for oxdock-core: every former
// `tests/<name>.rs` target now lives here as a submodule so the crate
// links its test dependencies once instead of once per file. No test was
// added, removed, or altered in the move : each module is byte-identical
// to its original file.
#[path = "integration/arithmetic.rs"]
mod arithmetic;
#[path = "integration/cargo_workspace.rs"]
mod cargo_workspace;
#[path = "integration/commands.rs"]
mod commands;
#[path = "integration/const.rs"]
mod const_;
#[path = "integration/custom_types.rs"]
mod custom_types;
#[path = "integration/func_isolation.rs"]
mod func_isolation;
#[path = "integration/glob_sandbox.rs"]
mod glob_sandbox;
#[path = "integration/guard_isolation.rs"]
mod guard_isolation;
#[path = "integration/home_scope.rs"]
mod home_scope;
#[path = "integration/incremental.rs"]
mod incremental;
#[path = "integration/key_path.rs"]
mod key_path;
#[path = "integration/let_capture.rs"]
mod let_capture;
#[path = "integration/normalize_dir.rs"]
mod normalize_dir;
#[path = "integration/null_narrowing.rs"]
mod null_narrowing;
#[path = "integration/parse_args.rs"]
mod parse_args;
#[path = "integration/phase_boundary.rs"]
mod phase_boundary;
#[path = "integration/reference_examples.rs"]
mod reference_examples;
#[path = "integration/remote.rs"]
mod remote;
#[path = "integration/sealed_schemas.rs"]
mod sealed_schemas;
#[path = "integration/switch.rs"]
mod switch;
#[path = "integration/text_pumps.rs"]
mod text_pumps;
#[path = "integration/unified_values.rs"]
mod unified_values;
#[path = "integration/unquoted_syntax.rs"]
mod unquoted_syntax;
#[path = "integration/with_io_tty.rs"]
mod with_io_tty;
#[path = "integration/workspaces.rs"]
mod workspaces;
