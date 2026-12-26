//! CLI user-facing errors behind single constructors with stable keys.
//!
//! This module owns every CLI template and key (`cli.*`). It builds on
//! the generic [`oxdock_diagnostics::Diagnostic`] transport but owns its
//! wording: changing CLI text happens here, never in the leaf crate.
//! DSL diagnostics stay owned by the DSL crates.

pub use oxdock_diagnostics::Diagnostic;
use oxdock_diagnostics::flatten_chain;
use oxdock_macros::oxdock_embed;

// CLI usage bodies, one file per Cargo feature variant: statically
// compiled assets cannot branch on Cargo features, so the script
// renders both variants (version line included, through inherited
// Cargo metadata) and Rust `#[cfg]` picks the live one.
oxdock_embed! {
    name: UsageAssets,
    script: {
        INHERIT_ENV [CARGO_PKG_VERSION, CARGO_PKG_DESCRIPTION]
        FUNC EMIT_BODY($is_net: BOOL): VOID {
            LET $net_flags: STRING = """
              --offline          open no sockets (endpoint flags require the `net` feature)
            """

            LET $tail: STRING = """
            Endpoint flags (--listen/-p) require the `net` feature (rebuild with --features net).
            """

            IF $is_net {
                $net_flags = """
                  --listen <addr>    expose a logical service port ([host:]port, repeatable)
                  -p <[host:]outer:inner>  map outer port to an inner service port or name (repeatable; outer 0 is ephemeral; bare outer binds loopback, prefix 0.0.0.0: for all interfaces)
                  --offline          open no sockets (conflicts with --listen/-p)
                  --remote TARGET=CMD    bind a REMOTE target to a stdio transport command (repeatable)
                """
                $tail = "Scripts declare logical endpoints (a port like 2251); the flags above map them to interfaces."
            }

            ECHO """
            oxdock {{ env:CARGO_PKG_VERSION }} — {{ env:CARGO_PKG_DESCRIPTION }}

            Usage: oxdock [OPTIONS] [--] [SCRIPT] [-- script-args...]
              SCRIPT             script file path (same as `--script <file>`); `-` reads stdin
              --script <file|->  script file (relative resolves under the OxDock workspace root), or `-` for stdin
              --shell            run the script, then drop into an interactive shell (requires a TTY)
              --dry-run          print the transitive import closure (file:line CMD) instead of running
              --call <FUNC>      run top-level setup once, then invoke one EXPORTed FUNC (fails when missing or not EXPORTed)
              --mcp              serve EXPORTed FUNCs as MCP tools over stdio (requires the `mcp` feature)
            {{ $net_flags }}
              --help, -h         print this help and exit
              --version, -V, -v   print the version and exit

            With no script given, reads the script from stdin (must be piped unless `--shell`).
            Everything after SCRIPT is a verbatim script arg (read via `STD::ARGV()`); one leading `--` there is a separator and dropped, so `--dry-run` after the script stays data.
            {{ $tail }}
            """
        }

        LET $p: PIPE
        WITH_IO [stdout=$p] {
            EMIT_BODY(true)
        }
        WITH_IO [stdin=$p] WRITE dist/usage-net.txt
        WITH_IO [stdout=$p] {
            EMIT_BODY(false)
        }
        WITH_IO [stdin=$p] WRITE dist/usage-lean.txt
    },
    out_dir: "usage-prebuilt",
}

/// Human-readable CLI usage, printed for `--help`/`-h`. The full
/// text, version line included, is rendered once at compile time by
/// the `UsageAssets` script above. Feature selection stays in Rust
/// `#[cfg]`: the DSL has no feature namespace, so each variant lives
/// in its own asset file.
pub fn usage() -> String {
    #[cfg(feature = "net")]
    let asset = "dist/usage-net.txt";
    #[cfg(not(feature = "net"))]
    let asset = "dist/usage-lean.txt";
    let file = UsageAssets::get(asset).expect("usage must be embedded");
    str::from_utf8(file.data.as_ref())
        .expect("usage is UTF-8")
        .to_string()
}

pub const KEY_CLI_HELP_REQUESTED: &str = "cli.help_requested";

/// `--help`/`-h`: not a failure, but surfaces through the parse
/// result so `run()` can print usage and exit 0 without the parser
/// exiting the process itself (public library API). Message is the
/// full usage text byte for byte.
pub fn help_requested() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_HELP_REQUESTED,
        usage(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_CLI_VERSION_REQUESTED: &str = "cli.version_requested";

/// `--version`/`-V`/`-v`: same contract as `--help`. Message is the
/// version line byte for byte.
pub fn version_requested() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_VERSION_REQUESTED,
        super::version(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_CLI_FEATURE_REQUIRED: &str = "cli.feature_required";

/// A flag needing a Cargo feature this build lacks. Takes the flag and
/// the feature that would provide it; both ride as structured fields.
pub fn feature_required(flag: &str, feature: &str) -> Diagnostic {
    let message =
        format!("{flag} requires the `{feature}` feature (rebuild with --features {feature})");
    Diagnostic::new(
        KEY_CLI_FEATURE_REQUIRED,
        message,
        Diagnostic::make_fields(&[("flag", flag), ("feature", feature)]),
    )
}

pub const KEY_CLI_OFFLINE_CONFLICT: &str = "cli.offline_conflict";

/// `--offline` combined with socket flags.
pub fn offline_conflict() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_OFFLINE_CONFLICT,
        "--offline conflicts with --listen/-p (offline runs open no sockets)".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_CLI_ENDPOINT_DUPLICATE_INNER: &str = "cli.endpoint_duplicate_inner";

/// Same virtual endpoint mapped twice.
pub fn endpoint_duplicate_inner(endpoint: &str) -> Diagnostic {
    let message = format!("virtual endpoint '{endpoint}' is mapped twice");
    Diagnostic::new(
        KEY_CLI_ENDPOINT_DUPLICATE_INNER,
        message,
        Diagnostic::make_fields(&[("endpoint", endpoint)]),
    )
}

pub const KEY_CLI_ENDPOINT_DUPLICATE_OUTER: &str = "cli.endpoint_duplicate_outer";

/// Same outer socket address mapped twice.
pub fn endpoint_duplicate_outer(addr: &str) -> Diagnostic {
    let message = format!("outer socket address {addr} is mapped twice");
    Diagnostic::new(
        KEY_CLI_ENDPOINT_DUPLICATE_OUTER,
        message,
        Diagnostic::make_fields(&[("address", addr)]),
    )
}

pub const KEY_CLI_LISTEN_REQUIRES_ADDRESS: &str = "cli.listen_requires_address";

/// `--listen` without a value: an address is required.
pub fn listen_requires_address() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_LISTEN_REQUIRES_ADDRESS,
        "--listen requires an address ([host:]port)".to_string(),
        Diagnostic::make_fields(&[("flag", "--listen")]),
    )
}

pub const KEY_CLI_LISTEN_PORT_NUMERIC: &str = "cli.listen_port_numeric";

/// `--listen` with a non-numeric bare port.
pub fn listen_port_numeric(raw: &str) -> Diagnostic {
    let message = format!("--listen port must be numeric 1-65535, got {raw:?}");
    Diagnostic::new(
        KEY_CLI_LISTEN_PORT_NUMERIC,
        message,
        Diagnostic::make_fields(&[("flag", "--listen"), ("got", raw)]),
    )
}

pub const KEY_CLI_LISTEN_PORT_ZERO: &str = "cli.listen_port_zero";

/// `--listen` port `0`: an exposed ephemeral port has no stable
/// service key (that shape belongs to `-p 0:<endpoint>`).
pub fn listen_port_zero() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_LISTEN_PORT_ZERO,
        "--listen port 0 has no stable service key (use -p 0:<endpoint> for an ephemeral outer port)"
            .to_string(),
        Diagnostic::make_fields(&[("flag", "--listen")]),
    )
}

pub const KEY_CLI_LISTEN_ADDRESS_INVALID: &str = "cli.listen_address_invalid";

/// `--listen` with an unparsable socket address.
pub fn listen_address_invalid(raw: &str) -> Diagnostic {
    let message = format!("--listen address must be [host:]port (try 0.0.0.0:2251), got {raw:?}");
    Diagnostic::new(
        KEY_CLI_LISTEN_ADDRESS_INVALID,
        message,
        Diagnostic::make_fields(&[("flag", "--listen"), ("got", raw)]),
    )
}

pub const KEY_CLI_PUBLISH_REQUIRES_SHAPE: &str = "cli.publish_requires_shape";

/// `-p` without the `outer:inner` shape, or with an empty inner.
pub fn publish_requires_shape(raw: &str) -> Diagnostic {
    let message = format!(
        "-p requires [host:]outer:inner (try -p 2222:2251 or -p 127.0.0.1:1234:ssh-server), got {raw:?}"
    );
    Diagnostic::new(
        KEY_CLI_PUBLISH_REQUIRES_SHAPE,
        message,
        Diagnostic::make_fields(&[("flag", "-p"), ("got", raw)]),
    )
}

pub const KEY_CLI_PUBLISH_OUTER_INVALID: &str = "cli.publish_outer_invalid";

/// `-p` with an unparsable outer address.
pub fn publish_outer_invalid(raw: &str) -> Diagnostic {
    let message = format!(
        "-p outer address invalid in {raw:?} (expected a port 0-65535 or a [host:]port address)"
    );
    Diagnostic::new(
        KEY_CLI_PUBLISH_OUTER_INVALID,
        message,
        Diagnostic::make_fields(&[("flag", "-p"), ("got", raw)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_PUBLISH_INNER_INVALID: &str = "cli.publish_inner_invalid";

/// `-p` inner endpoint rejected by the endpoint grammar. Takes the
/// underlying `Diagnostic` and inlines its `flatten_chain` text so
/// call sites stay `format!`-free. The inner is a leaf parse-surface
/// failure (sourceless inline), so rendering the bare `Diagnostic`
/// matches the retired anyhow-chain bytes exactly. Net-only: lean
/// builds store the raw inner text and reject later with the feature
/// error.
#[cfg(feature = "net")]
pub fn publish_inner_invalid(raw: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(&reason);
    let message = format!("-p inner endpoint invalid in {raw:?}: {reason_text}");
    Diagnostic::new(
        KEY_CLI_PUBLISH_INNER_INVALID,
        message,
        Diagnostic::make_fields(&[("flag", "-p"), ("got", raw), ("reason", &reason_text)]),
    )
}

pub const KEY_CLI_MODULE_UNLINKED: &str = "cli.module_unlinked";

/// Script imports a module the CLI knows but this build did not link.
/// Takes the module name and the Cargo feature that would link it.
pub fn module_unlinked(module: &str, feature: &str) -> Diagnostic {
    let message =
        format!("module `{module}` is known but not linked (rebuild with --features {feature})");
    Diagnostic::new(
        KEY_CLI_MODULE_UNLINKED,
        message,
        Diagnostic::make_fields(&[("module", module), ("feature", feature)]),
    )
}

pub const KEY_CLI_UNEXPECTED_FLAG: &str = "cli.unexpected_flag";

/// Unknown `--long` / `-s` flag. Takes the bare name plus whether it
/// was long (`--name`) or short (`-n`); the template owns the dashes.
pub fn unexpected_flag(name: &str, long: bool) -> Diagnostic {
    let prefix = if long { "--" } else { "-" };
    let message = format!("unexpected flag: {prefix}{name}");
    Diagnostic::new(
        KEY_CLI_UNEXPECTED_FLAG,
        message,
        Diagnostic::make_fields(&[("flag", name)]),
    )
}

pub const KEY_CLI_SCRIPT_FLAG_NEEDS_PATH: &str = "cli.script_flag_needs_path";

/// `--script` without a value.
pub fn script_flag_needs_path() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_SCRIPT_FLAG_NEEDS_PATH,
        "--script requires a path".to_string(),
        Diagnostic::make_fields(&[("flag", "--script")]),
    )
}

pub const KEY_CLI_SCRIPT_NOT_LOCAL: &str = "cli.script_not_local";

/// SCRIPT positional that is a URL, not a workspace path.
pub fn script_not_local(text: &str) -> Diagnostic {
    let message = format!("not a local path: {text:?} (pass a workspace path or `-` for stdin)");
    Diagnostic::new(
        KEY_CLI_SCRIPT_NOT_LOCAL,
        message,
        Diagnostic::make_fields(&[("got", text)]),
    )
}

pub const KEY_CLI_ARG_NOT_UTF8: &str = "cli.arg_not_utf8";

/// OS argument that is not valid UTF-8.
pub fn arg_not_utf8() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_ARG_NOT_UTF8,
        "argument must be UTF-8".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_CLI_ARG_LEX_ERROR: &str = "cli.arg_lex_error";

/// lexopt plumbing failure. Takes the underlying failure;
/// `{reason:#}` formatting lives here so call sites stay
/// `format!`-free.
pub fn arg_lex_error(reason: &lexopt::Error) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    Diagnostic::new(
        KEY_CLI_ARG_LEX_ERROR,
        reason_text.clone(),
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

pub const KEY_CLI_CALL_REQUIRES_FUNC: &str = "cli.call_requires_func";

/// `--call` without a function name.
pub fn call_requires_func() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_CALL_REQUIRES_FUNC,
        "--call requires a function name".to_string(),
        Diagnostic::make_fields(&[("flag", "--call")]),
    )
}

pub const KEY_CLI_CALL_UNKNOWN_FUNC: &str = "cli.call_unknown_func";

/// `--call` naming a function the script does not `EXPORT`.
pub fn call_unknown_func(name: &str) -> Diagnostic {
    let message = format!("unknown function `{name}` (not EXPORTed by the script)");
    Diagnostic::new(
        KEY_CLI_CALL_UNKNOWN_FUNC,
        message,
        Diagnostic::make_fields(&[("func", name)]),
    )
}

pub const KEY_CLI_CALL_RUNS_ALONE: &str = "cli.call_runs_alone";

/// `--call` combined with an incompatible run mode.
pub fn call_runs_alone(conflicts: &[&str]) -> Diagnostic {
    let joined = conflicts.join(", ");
    let message = format!("--call runs alone (no {joined})");
    Diagnostic::new(
        KEY_CLI_CALL_RUNS_ALONE,
        message,
        Diagnostic::make_fields(&[("flag", "--call"), ("conflicts", &joined)]),
    )
}

pub const KEY_CLI_REMOTE_REQUIRES_VALUE: &str = "cli.remote_requires_value";

/// `--remote` without a value.
pub fn remote_requires_value() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_REMOTE_REQUIRES_VALUE,
        "--remote requires <target>=\"<command>\"".to_string(),
        Diagnostic::make_fields(&[("flag", "--remote")]),
    )
}

#[cfg(not(feature = "net"))]
pub const KEY_CLI_REMOTE_REQUIRES_SHAPE: &str = "cli.remote_requires_shape";

/// `--remote` without the `<target>="<command>"` shape (lean pure
/// validator, kept live so the flag stays diagnosed without `net`).
#[cfg(not(feature = "net"))]
pub fn remote_requires_shape(raw: &str) -> Diagnostic {
    let message = format!("invalid --remote {raw:?}: expected <target>=\"<command>\"");
    Diagnostic::new(
        KEY_CLI_REMOTE_REQUIRES_SHAPE,
        message,
        Diagnostic::make_fields(&[("flag", "--remote"), ("got", raw)]),
    )
}

pub const KEY_CLI_SCRIPT_STDIN_MISSING: &str = "cli.script_stdin_missing";

/// No piped script on stdin and no `--shell` to justify emptiness.
pub fn script_stdin_missing() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_SCRIPT_STDIN_MISSING,
        "no stdin detected; pass --script <file> or pipe a script into stdin (use --script - if explicit)"
            .to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_CLI_GUARD_WORKSPACE_ROOT: &str = "cli.guard_workspace_root";

/// Workspace root discovery failed. Takes the underlying failure;
/// the outer text matches the retired bare context byte for byte.
pub fn guard_workspace_root(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("guard workspace root: {reason_text}");
    Diagnostic::new(
        KEY_CLI_GUARD_WORKSPACE_ROOT,
        message,
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

pub const KEY_CLI_GUARD_SCRIPT_PATH: &str = "cli.guard_script_path";

/// Script path rejected by the workspace guard. Takes the path and
/// the underlying failure; shared by both parse sites (one key).
pub fn guard_script_path(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("guard script path {path}: {reason_text}");
    Diagnostic::new(
        KEY_CLI_GUARD_SCRIPT_PATH,
        message,
        Diagnostic::make_fields(&[("path", path), ("reason", &reason_text)]),
    )
}

pub const KEY_CLI_READ_SCRIPT_AT: &str = "cli.read_script_at";

/// Script file unreadable. Takes the display path and the underlying
/// failure; the outer text matches the retired bare context byte
/// for byte.
pub fn read_script_at(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to read script at {path}: {reason_text}");
    Diagnostic::new(
        KEY_CLI_READ_SCRIPT_AT,
        message,
        Diagnostic::make_fields(&[("path", path), ("reason", &reason_text)]),
    )
}

pub const KEY_CLI_READ_SCRIPT_STDIN: &str = "cli.read_script_stdin";

/// Piped script unreadable from stdin. Takes the underlying I/O
/// failure; the text is inlined, so no source rides along. Shared
/// by both read sites (one key).
pub fn read_script_stdin(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("failed to read script from stdin: {reason_text}");
    Diagnostic::new(
        KEY_CLI_READ_SCRIPT_STDIN,
        message,
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

pub const KEY_CLI_CREATE_SHELL_TEMP_DIR: &str = "cli.create_shell_temp_dir";

/// Shell snapshot directory failed to materialize. Takes the
/// underlying failure; shared by both snapshot arms (one key).
pub fn create_shell_temp_dir(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to create shell temp dir: {reason_text}");
    Diagnostic::new(
        KEY_CLI_CREATE_SHELL_TEMP_DIR,
        message,
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

pub const KEY_CLI_SHELL_NEEDS_TTY: &str = "cli.shell_needs_tty";

/// `--shell` without a controlling terminal.
pub fn shell_needs_tty() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_SHELL_NEEDS_TTY,
        "--shell requires a tty (no controlling tty available)".to_string(),
        Diagnostic::make_fields(&[("flag", "--shell")]),
    )
}

pub const KEY_CLI_SHELL_UNSUPPORTED_IN_RESULT: &str = "cli.shell_unsupported_in_result";

/// `--shell` through `execute_with_result`, which never supports it
/// (embedder API misuse, not user input).
pub fn shell_unsupported_in_result() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_SHELL_UNSUPPORTED_IN_RESULT,
        "execute_with_result does not support --shell".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

#[cfg(windows)]
pub const KEY_CLI_SHELL_TEMP_MISSING_PARENT: &str = "cli.shell_temp_missing_parent";

/// Windows shell re-exec staging hit a temp path without a parent
/// (internal invariant, not user input).
#[cfg(windows)]
pub fn shell_temp_missing_parent() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_SHELL_TEMP_MISSING_PARENT,
        "temp path unexpectedly missing parent".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

#[cfg(windows)]
pub const KEY_CLI_DETERMINE_CURRENT_EXE: &str = "cli.determine_current_exe";

/// Windows shell re-exec could not locate the running executable.
/// Takes the underlying I/O failure; the text is inlined, so no
/// source rides along.
#[cfg(windows)]
pub fn determine_current_exe(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("determine current executable: {reason_text}");
    Diagnostic::new(
        KEY_CLI_DETERMINE_CURRENT_EXE,
        message,
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

#[cfg(windows)]
pub const KEY_CLI_GUARD_SYSTEM_TEMP_DIR: &str = "cli.guard_system_temp_dir";

/// Windows shell re-exec could not guard the system temp dir.
/// Takes the underlying failure.
#[cfg(windows)]
pub fn guard_system_temp_dir(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("guard system temp dir: {reason_text}");
    Diagnostic::new(
        KEY_CLI_GUARD_SYSTEM_TEMP_DIR,
        message,
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

#[cfg(windows)]
pub const KEY_CLI_CONSTRUCT_TEMP_SHELL_PATH: &str = "cli.construct_temp_shell_path";

/// Windows shell re-exec could not build the temp shell path.
/// Takes the underlying failure.
#[cfg(windows)]
pub fn construct_temp_shell_path(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("construct temp shell path: {reason_text}");
    Diagnostic::new(
        KEY_CLI_CONSTRUCT_TEMP_SHELL_PATH,
        message,
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

#[cfg(windows)]
pub const KEY_CLI_COPY_SHELL_RUNNER: &str = "cli.copy_shell_runner";

/// Windows shell re-exec could not copy the runner binary. Takes
/// the destination display path and the underlying failure.
#[cfg(windows)]
pub fn copy_shell_runner(dest: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to copy shell runner to {dest}: {reason_text}");
    Diagnostic::new(
        KEY_CLI_COPY_SHELL_RUNNER,
        message,
        Diagnostic::make_fields(&[("dest", dest), ("reason", &reason_text)]),
    )
}

#[cfg(windows)]
pub const KEY_CLI_SPAWN_SHELL_FROM: &str = "cli.spawn_shell_from";

/// Windows shell re-exec could not spawn the staged runner. Takes
/// the destination display path and the spawn failure, which rides
/// `Diagnostic` natively (spawn is `DiagnosticResult`).
#[cfg(windows)]
pub fn spawn_shell_from(dest: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to spawn shell from {dest}: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SPAWN_SHELL_FROM,
        message,
        Diagnostic::make_fields(&[("dest", dest), ("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_REMOTE_SERVE_RUNS_ALONE: &str = "cli.remote_serve_runs_alone";

/// `--remote-serve` combined with script/shell/remote inputs.
#[cfg(feature = "net")]
pub fn remote_serve_runs_alone() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_REMOTE_SERVE_RUNS_ALONE,
        "--remote-serve runs alone (no --script, --shell, --remote, or script args)".to_string(),
        Diagnostic::make_fields(&[("flag", "--remote-serve")]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_REMOTE_SERVE_NEEDS_STDIO: &str = "cli.remote_serve_needs_stdio";

/// `--remote-serve` without piped stdio.
#[cfg(feature = "net")]
pub fn remote_serve_needs_stdio() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_REMOTE_SERVE_NEEDS_STDIO,
        "--remote-serve requires piped stdio (no TTY)".to_string(),
        Diagnostic::make_fields(&[("flag", "--remote-serve")]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_FETCH_TAR_NO_STAGE: &str = "cli.serve_fetch_tar_no_stage";

/// Fetch tar arrived with no staging section (guest protocol
/// invariant, not user input).
#[cfg(feature = "net")]
pub fn fetch_tar_no_stage() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_SERVE_FETCH_TAR_NO_STAGE,
        "serve fetch tar arrived with no stage".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_FETCH_DIR_ESCAPES: &str = "cli.serve_fetch_dir_escapes";

/// Fetch tar dir member escapes staging. Takes the member path and the
/// underlying failure; `flatten_chain` rendering lives here so call
/// sites stay `format!`-free.
#[cfg(feature = "net")]
pub fn fetch_dir_escapes(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("fetch dir {path:?} escapes staging: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_FETCH_DIR_ESCAPES,
        message,
        Diagnostic::make_fields(&[("path", path), ("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_FETCH_FILE_ESCAPES: &str = "cli.serve_fetch_file_escapes";

/// Fetch tar file member escapes staging.
#[cfg(feature = "net")]
pub fn fetch_file_escapes(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("fetch file {path:?} escapes staging: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_FETCH_FILE_ESCAPES,
        message,
        Diagnostic::make_fields(&[("path", path), ("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_FETCH_PARENT_ESCAPES: &str = "cli.serve_fetch_parent_escapes";

/// Fetch tar parent directory escapes staging.
#[cfg(feature = "net")]
pub fn fetch_parent_escapes(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("fetch parent {path:?} escapes staging: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_FETCH_PARENT_ESCAPES,
        message,
        Diagnostic::make_fields(&[("path", path), ("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_FETCH_SYMLINK_REFUSED: &str = "cli.serve_fetch_symlink_refused";

/// Fetch tar symlink member refused (content arrives resolved
/// host-side; symlinks are never served).
#[cfg(feature = "net")]
pub fn fetch_symlink_refused(path: &str, target: &str) -> Diagnostic {
    let message = format!("fetch symlink {path:?} -> {target:?} refused: fetch entries are files");
    Diagnostic::new(
        KEY_CLI_SERVE_FETCH_SYMLINK_REFUSED,
        message,
        Diagnostic::make_fields(&[("path", path), ("target", target)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_FETCH_HARDLINK_REFUSED: &str = "cli.serve_fetch_hardlink_refused";

/// Fetch tar hardlink member refused (content arrives resolved
/// host-side; hardlinks are never served).
#[cfg(feature = "net")]
pub fn fetch_hardlink_refused(path: &str, target: &str) -> Diagnostic {
    let message =
        format!("fetch hard link {path:?} -> {target:?} refused: fetch entries are files");
    Diagnostic::new(
        KEY_CLI_SERVE_FETCH_HARDLINK_REFUSED,
        message,
        Diagnostic::make_fields(&[("path", path), ("target", target)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_FETCH_SPILL_WRITE_FAILED: &str = "cli.serve_fetch_spill_write_failed";

/// Fetch spill write failure. Takes the underlying I/O failure; the
/// text is inlined, so no source rides along. Sibling of
/// `eval_remote_rewind_failed` for the serve feed loop (fetch tarball
/// bytes into the spill stage).
#[cfg(feature = "net")]
pub fn serve_fetch_spill_write_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("serve fetch spill write failed: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_FETCH_SPILL_WRITE_FAILED,
        message,
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_FETCH_MEMBER_FAILED: &str = "cli.serve_fetch_member_failed";

/// Fetch member streaming I/O failure. Takes the member path and the
/// underlying I/O failure; the text is inlined, so no source rides
/// along. Shared by the prepare-staging member read/write sites (one
/// key, one mode), mirroring `eval_unarchive_member_failed`.
#[cfg(feature = "net")]
pub fn serve_fetch_member_failed(path: &str, reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("fetch member {path:?} failed: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_FETCH_MEMBER_FAILED,
        message,
        Diagnostic::make_fields(&[("path", path), ("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_ENGINE_PANICKED: &str = "cli.serve_engine_panicked";

/// Serve engine worker thread panicked (internal invariant).
#[cfg(feature = "net")]
pub fn serve_engine_panicked() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_SERVE_ENGINE_PANICKED,
        "serve engine thread panicked".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_HANDLER_REGISTER_FAILED: &str = "cli.serve_handler_register_failed";

/// Serve stream-handler registration failed. Takes the method name and
/// the foreign endpoint failure; the text is inlined, so no source
/// rides along. Sibling of the other serve I/O ctors (net module
/// convention: cause text inlined without `with_source`).
#[cfg(feature = "net")]
pub fn serve_handler_register_failed(
    method: &str,
    reason: &muxio_rpc_service_endpoint::error::RpcServiceEndpointError,
) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("serve handler registration for {method} failed: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_HANDLER_REGISTER_FAILED,
        message,
        Diagnostic::make_fields(&[("method", method), ("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_TRANSFER_TEMPDIR_FAILED: &str = "cli.serve_transfer_tempdir_failed";

/// Transfer staging tempdir failed. Takes the wrapped failure;
/// `flatten_chain` rendering lives here.
#[cfg(feature = "net")]
pub fn serve_transfer_tempdir_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("serve transfer tempdir failed: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_TRANSFER_TEMPDIR_FAILED,
        message,
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_FETCH_DESCRIPTOR_DECODE_FAILED: &str =
    "cli.serve_fetch_descriptor_decode_failed";

/// Fetch descriptor decode failed. Takes the concrete serialization
/// failure; rendering lives here.
#[cfg(feature = "net")]
pub fn serve_fetch_descriptor_decode_failed(reason: &serde_json::Error) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("serve fetch descriptor decode failed: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_FETCH_DESCRIPTOR_DECODE_FAILED,
        message,
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_STAGING_TEMPDIR_FAILED: &str = "cli.serve_staging_tempdir_failed";

/// Unpack staging tempdir failed. Takes the wrapped failure;
/// `flatten_chain` rendering lives here.
#[cfg(feature = "net")]
pub fn serve_staging_tempdir_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("serve staging tempdir failed: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_STAGING_TEMPDIR_FAILED,
        message,
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_PUSH_TEMPDIR_FAILED: &str = "cli.serve_push_tempdir_failed";

/// Push staging tempdir failed. Takes the wrapped failure;
/// `flatten_chain` rendering lives here.
#[cfg(feature = "net")]
pub fn serve_push_tempdir_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("serve push tempdir failed: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_PUSH_TEMPDIR_FAILED,
        message,
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_PUSH_SPILL_FLUSH_FAILED: &str = "cli.serve_push_spill_flush_failed";

/// Push spill flush failure. Takes the underlying I/O failure; the
/// text is inlined, so no source rides along. Covers the packed-tar
/// flush into the push spill before the hash pass.
#[cfg(feature = "net")]
pub fn serve_push_spill_flush_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("serve push spill flush failed: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_PUSH_SPILL_FLUSH_FAILED,
        message,
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_PUSH_SPILL_HASH_FAILED: &str = "cli.serve_push_spill_hash_failed";

/// Push spill hash failure. Takes the underlying I/O failure; the
/// text is inlined, so no source rides along. Covers the re-read
/// hash pass over the push spill.
#[cfg(feature = "net")]
pub fn serve_push_spill_hash_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("serve push spill hash failed: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_PUSH_SPILL_HASH_FAILED,
        message,
        Diagnostic::make_fields(&[("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_PUSH_SOURCE_ESCAPES: &str = "cli.serve_push_source_escapes";

/// Guest push source escapes staging. Takes the underlying failure;
/// `flatten_chain` rendering lives here.
#[cfg(feature = "net")]
pub fn push_source_escapes(guest_src: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("guest push source {guest_src:?} escapes staging: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_PUSH_SOURCE_ESCAPES,
        message,
        Diagnostic::make_fields(&[("source", guest_src), ("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_PUSH_SOURCE_UNREADABLE: &str = "cli.serve_push_source_unreadable";

/// Guest push source unreadable. Takes the underlying failure;
/// `flatten_chain` rendering lives here.
#[cfg(feature = "net")]
pub fn push_source_unreadable(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("guest push source {path:?} unreadable: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_PUSH_SOURCE_UNREADABLE,
        message,
        Diagnostic::make_fields(&[("source", path), ("reason", &reason_text)]),
    )
}

#[cfg(feature = "net")]
pub const KEY_CLI_SERVE_PUSH_SOURCE_MISSING: &str = "cli.serve_push_source_missing";

/// Guest push source missing from staging.
#[cfg(feature = "net")]
pub fn push_source_missing(guest_src: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("guest push source {guest_src:?} missing: {reason_text}");
    Diagnostic::new(
        KEY_CLI_SERVE_PUSH_SOURCE_MISSING,
        message,
        Diagnostic::make_fields(&[("source", guest_src), ("reason", &reason_text)]),
    )
}

#[cfg(feature = "mcp")]
pub const KEY_CLI_MCP_NEEDS_STDIO: &str = "cli.mcp_needs_stdio";

/// `--mcp` without piped stdio.
#[cfg(feature = "mcp")]
pub fn mcp_needs_stdio() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_MCP_NEEDS_STDIO,
        "--mcp requires piped stdio transport".to_string(),
        Diagnostic::make_fields(&[("flag", "--mcp")]),
    )
}

#[cfg(feature = "mcp")]
pub const KEY_CLI_MCP_NEEDS_SCRIPT_FILE: &str = "cli.mcp_needs_script_file";

/// `--mcp` reading the script from stdin (stdin carries JSON-RPC).
#[cfg(feature = "mcp")]
pub fn mcp_needs_script_file() -> Diagnostic {
    Diagnostic::new(
        KEY_CLI_MCP_NEEDS_SCRIPT_FILE,
        "--mcp requires a script file (stdin carries the JSON-RPC stream)".to_string(),
        Diagnostic::make_fields(&[("flag", "--mcp")]),
    )
}

#[cfg(feature = "mcp")]
pub const KEY_CLI_MCP_RUNS_ALONE: &str = "cli.mcp_runs_alone";

/// `--mcp` combined with other run inputs. Takes the conflicting
/// inputs as structured items; joining lives here.
#[cfg(feature = "mcp")]
pub fn mcp_runs_alone(conflicts: &[&str]) -> Diagnostic {
    let joined = conflicts.join(", ");
    let message = format!("--mcp runs alone (no {joined})");
    Diagnostic::new(
        KEY_CLI_MCP_RUNS_ALONE,
        message,
        Diagnostic::make_fields(&[("flag", "--mcp"), ("conflicts", &joined)]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "net")]
    fn serde_err() -> serde_json::Error {
        serde_json::from_slice::<serde_json::Value>(b"{bad}").unwrap_err()
    }

    /// Sample keyed reason for serve-ctor tests: the ctors take
    /// `&Diagnostic` and inline its `flatten_chain` text, so a keyed
    /// sample pins the same bytes the old `anyhow!("...")` literals did.
    fn sample_reason(text: &str) -> Diagnostic {
        Diagnostic::new("t.reason", text.to_string(), Diagnostic::make_fields(&[]))
    }

    /// Sample I/O failure for the spill/hash/member/stdin ctors:
    /// test-only `std::io::Error` construction (never `anyhow!`), so
    /// the `{reason:#}` inline text pins to `"boom"`.
    fn io_err() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::BrokenPipe, "boom")
    }

    #[test]
    fn feature_message_shared_across_sites() {
        for (flag, feature) in [
            ("--listen", "net"),
            ("-p", "net"),
            ("script module", "net"),
            ("--remote-serve", "net"),
            ("--mcp", "mcp"),
        ] {
            let diag = feature_required(flag, feature);
            assert_eq!(diag.key(), KEY_CLI_FEATURE_REQUIRED);
            assert!(diag.message().contains(flag), "{diag}");
            assert!(diag.message().contains(feature), "{diag}");
        }
    }

    #[test]
    fn mcp_feature_gate_names_mcp_not_net() {
        let diag = feature_required("--mcp", "mcp");
        let text = diag.message();
        assert!(text.contains("`mcp`"), "{diag}");
        assert!(text.contains("--features mcp"), "{diag}");
        assert!(!text.contains("net"), "{diag}");
    }

    #[test]
    fn endpoint_duplicates_name_the_key() {
        let inner = endpoint_duplicate_inner("2251");
        assert_eq!(inner.key(), KEY_CLI_ENDPOINT_DUPLICATE_INNER);

        let outer = endpoint_duplicate_outer("127.0.0.1:2222");
        assert_eq!(outer.key(), KEY_CLI_ENDPOINT_DUPLICATE_OUTER);
    }

    #[test]
    fn untrusted_input_cannot_crash_cli_errors() {
        let evil = "bad\u{1f}flag".to_string();
        let diag = feature_required(&evil, "net");
        assert!(!diag.message().contains('\u{1f}'));
    }

    #[test]
    fn net_shape_errors_carry_stable_keys() {
        let cases: &[(&str, anyhow::Error)] = &[
            (
                KEY_CLI_LISTEN_REQUIRES_ADDRESS,
                anyhow::Error::from(listen_requires_address()),
            ),
            (
                KEY_CLI_LISTEN_PORT_NUMERIC,
                anyhow::Error::from(listen_port_numeric("abc")),
            ),
            (
                KEY_CLI_LISTEN_PORT_ZERO,
                anyhow::Error::from(listen_port_zero()),
            ),
            (
                KEY_CLI_LISTEN_ADDRESS_INVALID,
                anyhow::Error::from(listen_address_invalid("0.0.0.0:99999")),
            ),
            (
                KEY_CLI_PUBLISH_REQUIRES_SHAPE,
                anyhow::Error::from(publish_requires_shape("2251")),
            ),
            (
                KEY_CLI_PUBLISH_OUTER_INVALID,
                anyhow::Error::from(publish_outer_invalid("abc:2251")),
            ),
            // Net-only: lean builds store the raw inner and reject with
            // the feature error instead.
            #[cfg(feature = "net")]
            (
                KEY_CLI_PUBLISH_INNER_INVALID,
                anyhow::Error::from(publish_inner_invalid(
                    "2222:0",
                    Diagnostic::new(
                        "t.reason",
                        "bad endpoint".to_string(),
                        Diagnostic::make_fields(&[]),
                    ),
                )),
            ),
            (
                KEY_CLI_MODULE_UNLINKED,
                anyhow::Error::from(module_unlinked("NET", "net")),
            ),
            (
                KEY_CLI_UNEXPECTED_FLAG,
                anyhow::Error::from(unexpected_flag("frobnicate", true)),
            ),
            (
                KEY_CLI_SCRIPT_FLAG_NEEDS_PATH,
                anyhow::Error::from(script_flag_needs_path()),
            ),
            (
                KEY_CLI_SCRIPT_NOT_LOCAL,
                anyhow::Error::from(script_not_local("https://x")),
            ),
            (KEY_CLI_ARG_NOT_UTF8, anyhow::Error::from(arg_not_utf8())),
            (
                KEY_CLI_ARG_LEX_ERROR,
                anyhow::Error::from(arg_lex_error(&lexopt::Error::UnexpectedOption(
                    "--nope".to_string(),
                ))),
            ),
            (
                KEY_CLI_REMOTE_REQUIRES_VALUE,
                anyhow::Error::from(remote_requires_value()),
            ),
            #[cfg(not(feature = "net"))]
            (
                KEY_CLI_REMOTE_REQUIRES_SHAPE,
                anyhow::Error::from(remote_requires_shape("prod")),
            ),
            (
                KEY_CLI_SCRIPT_STDIN_MISSING,
                anyhow::Error::from(script_stdin_missing()),
            ),
            (
                KEY_CLI_SHELL_NEEDS_TTY,
                anyhow::Error::from(shell_needs_tty()),
            ),
            (
                KEY_CLI_SHELL_UNSUPPORTED_IN_RESULT,
                anyhow::Error::from(shell_unsupported_in_result()),
            ),
            #[cfg(windows)]
            (
                KEY_CLI_SHELL_TEMP_MISSING_PARENT,
                anyhow::Error::from(shell_temp_missing_parent()),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_REMOTE_SERVE_RUNS_ALONE,
                anyhow::Error::from(remote_serve_runs_alone()),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_REMOTE_SERVE_NEEDS_STDIO,
                anyhow::Error::from(remote_serve_needs_stdio()),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_FETCH_TAR_NO_STAGE,
                anyhow::Error::from(fetch_tar_no_stage()),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_FETCH_DIR_ESCAPES,
                anyhow::Error::from(fetch_dir_escapes("a", &sample_reason("root"))),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_FETCH_FILE_ESCAPES,
                anyhow::Error::from(fetch_file_escapes("a", &sample_reason("root"))),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_FETCH_PARENT_ESCAPES,
                anyhow::Error::from(fetch_parent_escapes("a", &sample_reason("root"))),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_FETCH_SYMLINK_REFUSED,
                anyhow::Error::from(fetch_symlink_refused("a", "b")),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_FETCH_HARDLINK_REFUSED,
                anyhow::Error::from(fetch_hardlink_refused("a", "b")),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_FETCH_SPILL_WRITE_FAILED,
                anyhow::Error::from(serve_fetch_spill_write_failed(&io_err())),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_FETCH_MEMBER_FAILED,
                anyhow::Error::from(serve_fetch_member_failed("a", &io_err())),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_ENGINE_PANICKED,
                anyhow::Error::from(serve_engine_panicked()),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_HANDLER_REGISTER_FAILED,
                anyhow::Error::from(serve_handler_register_failed(
                    "exec",
                    &muxio_rpc_service_endpoint::error::RpcServiceEndpointError::Handler(Box::new(
                        io_err(),
                    )),
                )),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_TRANSFER_TEMPDIR_FAILED,
                anyhow::Error::from(serve_transfer_tempdir_failed(&sample_reason("boom"))),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_FETCH_DESCRIPTOR_DECODE_FAILED,
                anyhow::Error::from(serve_fetch_descriptor_decode_failed(&serde_err())),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_STAGING_TEMPDIR_FAILED,
                anyhow::Error::from(serve_staging_tempdir_failed(&sample_reason("boom"))),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_PUSH_TEMPDIR_FAILED,
                anyhow::Error::from(serve_push_tempdir_failed(&sample_reason("boom"))),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_PUSH_SPILL_FLUSH_FAILED,
                anyhow::Error::from(serve_push_spill_flush_failed(&io_err())),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_PUSH_SPILL_HASH_FAILED,
                anyhow::Error::from(serve_push_spill_hash_failed(&io_err())),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_PUSH_SOURCE_ESCAPES,
                anyhow::Error::from(push_source_escapes("a", &sample_reason("root"))),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_PUSH_SOURCE_UNREADABLE,
                anyhow::Error::from(push_source_unreadable("a", &sample_reason("root"))),
            ),
            #[cfg(feature = "net")]
            (
                KEY_CLI_SERVE_PUSH_SOURCE_MISSING,
                anyhow::Error::from(push_source_missing("a", &sample_reason("root"))),
            ),
            #[cfg(feature = "mcp")]
            (
                KEY_CLI_MCP_NEEDS_STDIO,
                anyhow::Error::from(mcp_needs_stdio()),
            ),
            #[cfg(feature = "mcp")]
            (
                KEY_CLI_MCP_NEEDS_SCRIPT_FILE,
                anyhow::Error::from(mcp_needs_script_file()),
            ),
            #[cfg(feature = "mcp")]
            (
                KEY_CLI_MCP_RUNS_ALONE,
                anyhow::Error::from(mcp_runs_alone(&["--shell"])),
            ),
            (
                KEY_CLI_GUARD_WORKSPACE_ROOT,
                anyhow::Error::from(guard_workspace_root(&sample_reason("boom"))),
            ),
            (
                KEY_CLI_GUARD_SCRIPT_PATH,
                anyhow::Error::from(guard_script_path("s.ox", &sample_reason("boom"))),
            ),
            (
                KEY_CLI_READ_SCRIPT_AT,
                anyhow::Error::from(read_script_at("s.ox", &sample_reason("boom"))),
            ),
            (
                KEY_CLI_READ_SCRIPT_STDIN,
                anyhow::Error::from(read_script_stdin(&io_err())),
            ),
            (
                KEY_CLI_CREATE_SHELL_TEMP_DIR,
                anyhow::Error::from(create_shell_temp_dir(&sample_reason("boom"))),
            ),
            #[cfg(windows)]
            (
                KEY_CLI_DETERMINE_CURRENT_EXE,
                anyhow::Error::from(determine_current_exe(&io_err())),
            ),
            #[cfg(windows)]
            (
                KEY_CLI_GUARD_SYSTEM_TEMP_DIR,
                anyhow::Error::from(guard_system_temp_dir(&sample_reason("boom"))),
            ),
            #[cfg(windows)]
            (
                KEY_CLI_CONSTRUCT_TEMP_SHELL_PATH,
                anyhow::Error::from(construct_temp_shell_path(&sample_reason("boom"))),
            ),
            #[cfg(windows)]
            (
                KEY_CLI_COPY_SHELL_RUNNER,
                anyhow::Error::from(copy_shell_runner("d.exe", &sample_reason("boom"))),
            ),
            #[cfg(windows)]
            (
                KEY_CLI_SPAWN_SHELL_FROM,
                anyhow::Error::from(spawn_shell_from("d.exe", &sample_reason("boom"))),
            ),
            (
                KEY_CLI_HELP_REQUESTED,
                anyhow::Error::from(help_requested()),
            ),
            (
                KEY_CLI_VERSION_REQUESTED,
                anyhow::Error::from(version_requested()),
            ),
        ];
        let mut seen = std::collections::HashSet::new();
        for (key, err) in cases {
            let diag = err
                .downcast_ref::<Diagnostic>()
                .expect("CLI errors stay typed");
            assert_eq!(&diag.key(), key, "{diag}");
            assert!(seen.insert(*key), "duplicate key {key}");
        }
    }

    #[test]
    fn flag_shape_messages_name_the_flag() {
        assert_eq!(
            unexpected_flag("frobnicate", true).message(),
            "unexpected flag: --frobnicate"
        );
        assert_eq!(unexpected_flag("z", false).message(), "unexpected flag: -z");
        assert_eq!(
            script_flag_needs_path().message(),
            "--script requires a path"
        );
        assert!(
            script_not_local("https://x/y")
                .to_string()
                .contains("\"https://x/y\"")
        );
        assert!(
            arg_lex_error(&lexopt::Error::UnexpectedOption("--nope".to_string()))
                .to_string()
                .contains("--nope")
        );
        assert_eq!(
            remote_requires_value().message(),
            "--remote requires <target>=\"<command>\""
        );
        #[cfg(feature = "mcp")]
        assert_eq!(
            mcp_runs_alone(&["--shell", "--remote"]).message(),
            "--mcp runs alone (no --shell, --remote)"
        );
    }

    #[test]
    fn startup_context_messages_carry_outer_text() {
        assert_eq!(
            guard_workspace_root(&sample_reason("boom")).message(),
            "guard workspace root: boom"
        );
        assert_eq!(
            guard_script_path("s.ox", &sample_reason("boom")).message(),
            "guard script path s.ox: boom"
        );
        assert_eq!(
            read_script_at("s.ox", &sample_reason("denied")).message(),
            "failed to read script at s.ox: denied"
        );
        assert_eq!(
            read_script_stdin(&io_err()).message(),
            "failed to read script from stdin: boom"
        );
        assert_eq!(
            create_shell_temp_dir(&sample_reason("boom")).message(),
            "failed to create shell temp dir: boom"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_reexec_messages_carry_outer_text() {
        assert_eq!(
            determine_current_exe(&io_err()).message(),
            "determine current executable: boom"
        );
        assert_eq!(
            guard_system_temp_dir(&sample_reason("boom")).message(),
            "guard system temp dir: boom"
        );
        assert_eq!(
            construct_temp_shell_path(&sample_reason("boom")).message(),
            "construct temp shell path: boom"
        );
        assert_eq!(
            copy_shell_runner("d.exe", &sample_reason("boom")).message(),
            "failed to copy shell runner to d.exe: boom"
        );
        assert_eq!(
            spawn_shell_from("d.exe", &sample_reason("boom")).message(),
            "failed to spawn shell from d.exe: boom"
        );
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn mcp_gate_messages() {
        assert_eq!(
            mcp_needs_stdio().message(),
            "--mcp requires piped stdio transport"
        );
        assert_eq!(
            mcp_needs_script_file().message(),
            "--mcp requires a script file (stdin carries the JSON-RPC stream)"
        );
    }

    #[cfg(feature = "net")]
    #[test]
    fn serve_staging_messages_name_the_member() {
        let err = fetch_dir_escapes("a", &sample_reason("root"));
        assert!(err.to_string().contains("\"a\""), "{err}");
        assert!(err.to_string().contains("root"), "{err}");
        let err = fetch_symlink_refused("a", "b");
        assert_eq!(
            err.message(),
            "fetch symlink \"a\" -> \"b\" refused: fetch entries are files"
        );
        let err = push_source_unreadable("a", &sample_reason("denied"));
        assert!(err.to_string().contains("denied"), "{err}");
        assert_eq!(
            serve_transfer_tempdir_failed(&sample_reason("boom")).message(),
            "serve transfer tempdir failed: boom"
        );
        assert_eq!(
            serve_fetch_descriptor_decode_failed(&serde_err()).message(),
            "serve fetch descriptor decode failed: key must be a string at line 1 column 2"
        );
        assert_eq!(
            serve_staging_tempdir_failed(&sample_reason("boom")).message(),
            "serve staging tempdir failed: boom"
        );
        assert_eq!(
            serve_push_tempdir_failed(&sample_reason("boom")).message(),
            "serve push tempdir failed: boom"
        );
        assert_eq!(
            serve_fetch_spill_write_failed(&io_err()).message(),
            "serve fetch spill write failed: boom"
        );
        assert_eq!(
            serve_fetch_member_failed("a", &io_err()).message(),
            "fetch member \"a\" failed: boom"
        );
        assert_eq!(
            serve_push_spill_flush_failed(&io_err()).message(),
            "serve push spill flush failed: boom"
        );
        assert_eq!(
            serve_push_spill_hash_failed(&io_err()).message(),
            "serve push spill hash failed: boom"
        );
    }

    #[test]
    fn net_shape_messages_name_the_flag_and_value() {
        assert_eq!(
            listen_requires_address().message(),
            "--listen requires an address ([host:]port)"
        );
        assert!(
            publish_requires_shape("2251")
                .to_string()
                .contains("\"2251\"")
        );
        #[cfg(feature = "net")]
        {
            let err = publish_inner_invalid(
                "2222:0",
                Diagnostic::new(
                    "t.reason",
                    "bad endpoint".to_string(),
                    Diagnostic::make_fields(&[]),
                ),
            );
            let text = err.to_string();
            assert!(text.contains("\"2222:0\""), "{text}");
            assert!(text.contains("bad endpoint"), "{text}");
        }
        assert_eq!(
            module_unlinked("NET", "net").message(),
            "module `NET` is known but not linked (rebuild with --features net)"
        );
    }
}
