//! DSL spelling diagnostics, owned by `oxdock-parser`.
//!
//! One constructor per diagnostic at the owning function. Each carries
//! a stable `dsl.*` key, structured fields, and a whole-sentence
//! template. Call sites pass decoded values, never `format!` strings
//! and never raw mid-parse text containing `WS_SENTINEL`; the
//! transport sanitizes any residual marker so untrusted input cannot
//! crash release.

use oxdock_diagnostics::Diagnostic;

use crate::constants::{
    KEYWORD_APPEND, KEYWORD_APPEND_LINE, KEYWORD_ARCHIVE, KEYWORD_ASSERT_CONTAINS, KEYWORD_ASYNC,
    KEYWORD_AWAIT, KEYWORD_CANCEL, KEYWORD_CONST, KEYWORD_COPY, KEYWORD_COPY_GIT, KEYWORD_ENV,
    KEYWORD_EXIT, KEYWORD_EXPAND, KEYWORD_EXPORT, KEYWORD_FUNC, KEYWORD_INHERIT_ENV,
    KEYWORD_INSTALL, KEYWORD_LET, KEYWORD_LIST_APPEND, KEYWORD_MKDIR, KEYWORD_PROMPT,
    KEYWORD_READ_LINE, KEYWORD_REMOTE, KEYWORD_REMOVE, KEYWORD_RUN, KEYWORD_SET_EXECUTABLE,
    KEYWORD_SLEEP, KEYWORD_SYMLINK, KEYWORD_TIMEOUT, KEYWORD_TYPE, KEYWORD_UNARCHIVE,
    KEYWORD_WITH_IO, KEYWORD_WORKDIR, KEYWORD_WORKSPACE, KEYWORD_WRITE, SCRIPT_MODULE_NAME,
};
use crate::tag::{
    BOOL_TYPE_NAME, FLOAT_TYPE_NAME, HANDLE_TYPE_NAME, INT_TYPE_NAME, LIST_TYPE_NAME,
    STRING_TYPE_NAME,
};

/// Structured field keys. Single spelling for the whole module:
/// constructors reference these, never literals, so a key rename is
/// one edit. Keys used once or twice stay inline at their single use.
const FIELD_COMMAND: &str = "command";
const FIELD_RULE: &str = "rule";
const FIELD_GOT: &str = "got";
const FIELD_FOUND: &str = "found";
const FIELD_REASON: &str = "reason";
const FIELD_ALIAS: &str = "alias";
const FIELD_ARGUMENT: &str = "argument";
const FIELD_FIELD: &str = "field";
const FIELD_FIRST: &str = "first";
const FIELD_FLAG: &str = "flag";
const FIELD_MAX: &str = "max";
const FIELD_SECOND: &str = "second";
const FIELD_SPELLING: &str = "spelling";
const FIELD_LINE: &str = "line";
const FIELD_KEY: &str = "key";
const FIELD_PATH: &str = "path";
const FIELD_EXPECTED: &str = "expected";

/// Decode a mid-parse fragment for user output: the transient
/// `WS_SENTINEL` boundary becomes a space. Single owner for the decode
/// rule in this crate.
pub fn decode_spelling_fragment(raw: &str) -> String {
    raw.replace(crate::tag::WS_SENTINEL, " ")
}

pub const KEY_DSL_ALIAS_DUPLICATE_ON_FIELD: &str = "dsl.alias.duplicate_on_field";

/// Second `ALIAS` on the same field.
pub fn alias_duplicate_on_field(field: &str, first: &str, second: &str) -> Diagnostic {
    let message = format!(
        "field `{field}` already has alias `{first}`, found second alias `{second}`: only one `ALIAS` per field"
    );
    Diagnostic::new(
        KEY_DSL_ALIAS_DUPLICATE_ON_FIELD,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FIELD, field),
            (FIELD_FIRST, first),
            (FIELD_SECOND, second),
        ]),
    )
}

pub const KEY_DSL_ALIAS_NEEDS_FIELD: &str = "dsl.alias.needs_field";

/// `ALIAS` without a named field.
pub fn alias_needs_field(got: &str) -> Diagnostic {
    let message = format!("`ALIAS` needs a named field, found bare {got:?}");
    Diagnostic::new(
        KEY_DSL_ALIAS_NEEDS_FIELD,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_ALIAS_NEEDS_NAME: &str = "dsl.alias.needs_name";

/// `ALIAS` without a lowercase alias name.
pub fn alias_needs_name() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_ALIAS_NEEDS_NAME,
        "`ALIAS` needs a lowercase alias name".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_ALIAS_NAME_LOWERCASE: &str = "dsl.alias.name_lowercase";

/// `ALIAS` name must start lowercase. Takes the decoded offending
/// character and the decoded spelling; the template owns quoting.
pub fn alias_name_lowercase(found: &str, spelling: &str) -> Diagnostic {
    let message = format!("`ALIAS` name must start lowercase, found {found:?} in {spelling:?}");
    Diagnostic::new(
        KEY_DSL_ALIAS_NAME_LOWERCASE,
        message,
        Diagnostic::make_fields(&[(FIELD_FOUND, found), (FIELD_SPELLING, spelling)]),
    )
}

pub const KEY_DSL_SPELLING_TRAILING_TEXT: &str = "dsl.spelling.trailing_text";

/// Unexpected trailing text after a complete spelling.
pub fn spelling_trailing_text(got: &str) -> Diagnostic {
    let message = format!("unexpected trailing text in type spelling: {got:?}");
    Diagnostic::new(
        KEY_DSL_SPELLING_TRAILING_TEXT,
        message,
        Diagnostic::make_fields(&[(FIELD_FOUND, got)]),
    )
}

pub const KEY_DSL_SPELLING_MAX_DEPTH: &str = "dsl.spelling.max_depth";

/// Generic nesting deeper than the cap. Takes the numeric cap so no
/// `format!` leaks to the call site.
pub fn spelling_max_depth(max: usize, got: &str) -> Diagnostic {
    let message = format!("type spelling exceeds maximum generic depth of {max}: {got:?}");
    Diagnostic::new(
        KEY_DSL_SPELLING_MAX_DEPTH,
        message,
        Diagnostic::make_fields(&[(FIELD_MAX, &max.to_string()), (FIELD_FOUND, got)]),
    )
}

pub const KEY_DSL_SPELLING_EXPECTED_TYPE_NAME: &str = "dsl.spelling.expected_type_name";

/// Expected a type name but found end of input.
pub fn spelling_expected_type_name() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_SPELLING_EXPECTED_TYPE_NAME,
        "expected type name, found end of spelling".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_SPELLING_EXPECTED_UPPERCASE: &str = "dsl.spelling.expected_uppercase";

/// Expected an uppercase type name. Takes the decoded character.
pub fn spelling_expected_uppercase(found: &str) -> Diagnostic {
    let message = format!("expected uppercase type name, found {found:?}");
    Diagnostic::new(
        KEY_DSL_SPELLING_EXPECTED_UPPERCASE,
        message,
        Diagnostic::make_fields(&[(FIELD_FOUND, found)]),
    )
}

pub const KEY_DSL_SPELLING_EXPECTED_DELIMITER: &str = "dsl.spelling.expected_delimiter";

/// Expected `,` or `>` to continue a generic spelling.
pub fn spelling_expected_delimiter(got: &str) -> Diagnostic {
    let message = format!("expected ',' or '>' in type spelling, found {got:?}");
    Diagnostic::new(
        KEY_DSL_SPELLING_EXPECTED_DELIMITER,
        message,
        Diagnostic::make_fields(&[(FIELD_FOUND, got)]),
    )
}

pub const KEY_DSL_SPELLING_UNTERMINATED_STRING: &str = "dsl.spelling.unterminated_string";

/// Unterminated quoted string default.
pub fn spelling_unterminated_string(got: &str) -> Diagnostic {
    let message = format!("unterminated string default in type spelling: {got:?}");
    Diagnostic::new(
        KEY_DSL_SPELLING_UNTERMINATED_STRING,
        message,
        Diagnostic::make_fields(&[(FIELD_FOUND, got)]),
    )
}

pub const KEY_DSL_SPELLING_EXPECTED_LITERAL: &str = "dsl.spelling.expected_literal";

/// Expected a default literal.
pub fn spelling_expected_literal(got: &str) -> Diagnostic {
    let message = format!(
        "expected default literal ({INT_TYPE_NAME}, {FLOAT_TYPE_NAME}, {BOOL_TYPE_NAME}, or quoted {STRING_TYPE_NAME}) in type spelling, found {got:?}"
    );
    Diagnostic::new(
        KEY_DSL_SPELLING_EXPECTED_LITERAL,
        message,
        Diagnostic::make_fields(&[(FIELD_FOUND, got)]),
    )
}

pub const KEY_DSL_SPELLING_INVALID_FLOAT: &str = "dsl.spelling.invalid_float";

/// Float default that does not parse as finite.
pub fn spelling_invalid_float(got: &str) -> Diagnostic {
    let message = format!("bad float default in type spelling: {got:?}");
    Diagnostic::new(
        KEY_DSL_SPELLING_INVALID_FLOAT,
        message,
        Diagnostic::make_fields(&[(FIELD_FOUND, got)]),
    )
}

pub const KEY_DSL_SPELLING_INVALID_INT: &str = "dsl.spelling.invalid_int";

/// Integer default that does not parse.
pub fn spelling_invalid_int(got: &str) -> Diagnostic {
    let message = format!("bad integer default in type spelling: {got:?}");
    Diagnostic::new(
        KEY_DSL_SPELLING_INVALID_INT,
        message,
        Diagnostic::make_fields(&[(FIELD_FOUND, got)]),
    )
}

pub const KEY_DSL_SPELLING_BRACKET_LIST_COMMENT: &str = "dsl.spelling.bracket_list_comment";

/// Comment inside an `IMPORT`/`EXPORT` bracket name list. Takes the
/// invoking command; one key for both lists since the rule is
/// shared. Call sites pass the `KEYWORD_*` constant, never a
/// literal.
pub fn spelling_bracket_list_comment(command: &str) -> Diagnostic {
    let message = format!(
        "{command} lists do not allow comments inside the brackets: move the comment above the statement"
    );
    Diagnostic::new(
        KEY_DSL_SPELLING_BRACKET_LIST_COMMENT,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command)]),
    )
}

pub const KEY_DSL_VALIDATION_FLAG_MISSING_VALUE: &str = "dsl.validation.flag_missing_value";

/// Flag that requires a value but got none. `COMMAND`-lead per the
/// unified contract; the flag is a DSL token in backticks.
pub fn flag_missing_value(command: &str, flag: &str) -> Diagnostic {
    let message = format!("{command} `{flag}` requires a value");
    Diagnostic::new(
        KEY_DSL_VALIDATION_FLAG_MISSING_VALUE,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command), (FIELD_FLAG, flag)]),
    )
}

pub const KEY_DSL_VALIDATION_UNKNOWN_FLAG: &str = "dsl.validation.unknown_flag";

/// Unknown flag for a known command.
pub fn unknown_flag(command: &str, flag: &str) -> Diagnostic {
    let message = format!("{command} unknown flag `{flag}`");
    Diagnostic::new(
        KEY_DSL_VALIDATION_UNKNOWN_FLAG,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command), (FIELD_FLAG, flag)]),
    )
}

pub const KEY_DSL_VALIDATION_TOO_MANY_POSITIONALS: &str = "dsl.validation.too_many_positionals";

/// More positionals than the command spec allows.
pub fn too_many_positionals(command: &str, max: usize, got: usize) -> Diagnostic {
    let message = format!("{command} expects at most {max} positional arguments, got {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_TOO_MANY_POSITIONALS,
        message,
        Diagnostic::make_fields(&[
            (FIELD_COMMAND, command),
            (FIELD_MAX, &max.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_VALIDATION_MISSING_ARGUMENT: &str = "dsl.validation.missing_argument";

/// Missing required positional argument.
pub fn missing_argument(command: &str, name: &str) -> Diagnostic {
    let message = format!("{command} requires argument `{name}`");
    Diagnostic::new(
        KEY_DSL_VALIDATION_MISSING_ARGUMENT,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command), (FIELD_ARGUMENT, name)]),
    )
}

pub const KEY_DSL_VALIDATION_ARG_TYPE_MISMATCH: &str = "dsl.validation.arg_type_mismatch";

/// Statically-known type violation for one positional. Takes the
/// underlying diagnostic by value and inlines its message: parse
/// errors render only the outer message, so the reason rides inline
/// (never as a chained source) and stays visible in snapshots.
pub fn arg_type_mismatch(command: &str, name: &str, got: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("{command} argument `{name}` got {got:?}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_ARG_TYPE_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_COMMAND, command),
            (FIELD_ARGUMENT, name),
            (FIELD_GOT, got),
            (FIELD_REASON, &reason_text),
        ]),
    )
}

pub const KEY_DSL_VALIDATION_NEEDS_VALUE: &str = "dsl.validation.needs_value";

/// Command invoked with no value to join. Shared helper, so the
/// command rides as a field and every caller shares one key.
pub fn needs_value(command: &str) -> Diagnostic {
    let message = format!("{command} requires at least one argument");
    Diagnostic::new(
        KEY_DSL_VALIDATION_NEEDS_VALUE,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command)]),
    )
}

pub const KEY_DSL_VALIDATION_ENV_REQUIRES_ASSIGNMENT: &str =
    "dsl.validation.env_requires_assignment";

/// `ENV` without any `KEY=value` assignment.
pub fn env_requires_assignment() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_ENV_REQUIRES_ASSIGNMENT,
        format!("{KEYWORD_ENV} requires KEY=value"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_ENV)]),
    )
}

pub const KEY_DSL_VALIDATION_ENV_BAD_FORMAT: &str = "dsl.validation.env_bad_format";

/// `ENV` assignment that is not `KEY=value` shaped.
pub fn env_bad_format() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_ENV_BAD_FORMAT,
        format!("{KEYWORD_ENV} requires KEY=value format"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_ENV)]),
    )
}

pub const KEY_DSL_VALIDATION_ENV_ASSIGNMENT_ERROR: &str = "dsl.validation.env_assignment_error";

/// `ENV` split failure passthrough. Takes the underlying diagnostic
/// by value; its message renders verbatim, so the key carries the
/// context while the text stays byte-identical. No source rides
/// along: passthroughs never attach `with_source`.
pub fn env_assignment_error(reason: Diagnostic) -> Diagnostic {
    let reason_text = reason.to_string();
    Diagnostic::new(
        KEY_DSL_VALIDATION_ENV_ASSIGNMENT_ERROR,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_ENV), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_VALIDATION_EXPAND_BAD_OVERRIDE: &str = "dsl.validation.expand_bad_override";

/// `EXPAND` override that is not `KEY=value` shaped.
pub fn expand_bad_override() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPAND_BAD_OVERRIDE,
        format!("{KEYWORD_EXPAND} requires KEY=value format for overrides"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_EXPAND)]),
    )
}

pub const KEY_DSL_VALIDATION_EXPAND_ASSIGNMENT_ERROR: &str =
    "dsl.validation.expand_assignment_error";

/// `EXPAND` split failure passthrough. Takes the underlying
/// diagnostic by value; its message renders verbatim. No source
/// rides along: passthroughs never attach `with_source`.
pub fn expand_assignment_error(reason: Diagnostic) -> Diagnostic {
    let reason_text = reason.to_string();
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPAND_ASSIGNMENT_ERROR,
        reason_text.clone(),
        Diagnostic::make_fields(&[
            (FIELD_COMMAND, KEYWORD_EXPAND),
            (FIELD_REASON, &reason_text),
        ]),
    )
}

pub const KEY_DSL_VALIDATION_EXPAND_PATH_ERROR: &str = "dsl.validation.expand_path_error";

/// `EXPAND` path validation failure passthrough. Takes the
/// underlying diagnostic by value; its message renders verbatim.
/// No source rides along.
pub fn expand_path_error(reason: Diagnostic) -> Diagnostic {
    let reason_text = reason.to_string();
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPAND_PATH_ERROR,
        reason_text.clone(),
        Diagnostic::make_fields(&[
            (FIELD_COMMAND, KEYWORD_EXPAND),
            (FIELD_REASON, &reason_text),
        ]),
    )
}

pub const KEY_DSL_VALIDATION_EXPAND_EXTRA_PATH: &str = "dsl.validation.expand_extra_path";

/// `EXPAND` with more than one path positional.
pub fn expand_extra_path() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPAND_EXTRA_PATH,
        format!("{KEYWORD_EXPAND} accepts at most one path"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_EXPAND)]),
    )
}

pub const KEY_DSL_VALIDATION_WORKDIR_REQUIRES_PATH: &str = "dsl.validation.workdir_requires_path";

/// `WORKDIR` without a path.
pub fn workdir_requires_path() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_WORKDIR_REQUIRES_PATH,
        format!("{KEYWORD_WORKDIR} requires a path"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_WORKDIR)]),
    )
}

pub const KEY_DSL_VALIDATION_WORKSPACE_REQUIRES_TARGET: &str =
    "dsl.validation.workspace_requires_target";

/// `WORKSPACE` without a target.
pub fn workspace_requires_target() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_WORKSPACE_REQUIRES_TARGET,
        format!("{KEYWORD_WORKSPACE} requires a target"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_WORKSPACE)]),
    )
}

pub const KEY_DSL_VALIDATION_WORKSPACE_LOCAL_NEEDS_CACHE: &str =
    "dsl.validation.workspace_local_needs_cache";

/// `WORKSPACE --local` without `CACHE`.
pub fn workspace_local_needs_cache() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_WORKSPACE_LOCAL_NEEDS_CACHE,
        format!("{KEYWORD_WORKSPACE} --local requires CACHE"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_WORKSPACE)]),
    )
}

pub const KEY_DSL_VALIDATION_WORKSPACE_UNKNOWN_TARGET: &str =
    "dsl.validation.workspace_unknown_target";

/// Unknown `WORKSPACE` target. Takes the offending value; quoting
/// lives here.
pub fn workspace_unknown_target(other: &str) -> Diagnostic {
    let message = format!("unknown workspace target {other:?}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_WORKSPACE_UNKNOWN_TARGET,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_WORKSPACE), (FIELD_GOT, other)]),
    )
}

pub const KEY_DSL_VALIDATION_UNKNOWN_WORKSPACE_SOURCE: &str =
    "dsl.validation.unknown_workspace_source";

/// Unknown `--from-workspace` source. Shared by `COPY` and `SYMLINK`:
/// same failure mode, one key. Takes the invoking command for the
/// structured `command` field; the message is command-free.
pub fn unknown_workspace_source(command: &str, other: &str) -> Diagnostic {
    let message = format!("unknown workspace source {other:?}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_UNKNOWN_WORKSPACE_SOURCE,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command), (FIELD_GOT, other)]),
    )
}

pub const KEY_DSL_VALIDATION_COPY_REQUIRES_SOURCE: &str = "dsl.validation.copy_requires_source";

/// `COPY` without a source positional.
pub fn copy_requires_source() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_COPY_REQUIRES_SOURCE,
        format!("{KEYWORD_COPY} requires a source"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_COPY)]),
    )
}

pub const KEY_DSL_VALIDATION_COPY_REQUIRES_DESTINATION: &str =
    "dsl.validation.copy_requires_destination";

/// `COPY` without a destination positional.
pub fn copy_requires_destination() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_COPY_REQUIRES_DESTINATION,
        format!("{KEYWORD_COPY} requires a destination"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_COPY)]),
    )
}

pub const KEY_DSL_VALIDATION_COPY_HOST_EXCLUSION: &str = "dsl.validation.copy_host_exclusion";

/// `COPY` with both host-transfer flags.
pub fn copy_host_exclusion() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_COPY_HOST_EXCLUSION,
        format!("{KEYWORD_COPY} --from-host and --to-host are mutually exclusive"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_COPY)]),
    )
}

pub const KEY_DSL_VALIDATION_COPY_GIT_REQUIRES_REVISION: &str =
    "dsl.validation.copy_git_requires_revision";

/// `COPY_GIT` without a revision positional.
pub fn copy_git_requires_revision() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_COPY_GIT_REQUIRES_REVISION,
        format!("{KEYWORD_COPY_GIT} requires a revision"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_COPY_GIT)]),
    )
}

pub const KEY_DSL_VALIDATION_COPY_GIT_REQUIRES_SOURCE: &str =
    "dsl.validation.copy_git_requires_source";

/// `COPY_GIT` without a source positional.
pub fn copy_git_requires_source() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_COPY_GIT_REQUIRES_SOURCE,
        format!("{KEYWORD_COPY_GIT} requires a source"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_COPY_GIT)]),
    )
}

pub const KEY_DSL_VALIDATION_COPY_GIT_REQUIRES_DESTINATION: &str =
    "dsl.validation.copy_git_requires_destination";

/// `COPY_GIT` without a destination positional.
pub fn copy_git_requires_destination() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_COPY_GIT_REQUIRES_DESTINATION,
        format!("{KEYWORD_COPY_GIT} requires a destination"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_COPY_GIT)]),
    )
}

pub const KEY_DSL_VALIDATION_SYMLINK_REQUIRES_SOURCE: &str =
    "dsl.validation.symlink_requires_source";

/// `SYMLINK` without a source positional.
pub fn symlink_requires_source() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_SYMLINK_REQUIRES_SOURCE,
        format!("{KEYWORD_SYMLINK} requires a source"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_SYMLINK)]),
    )
}

pub const KEY_DSL_VALIDATION_SYMLINK_REQUIRES_TARGET: &str =
    "dsl.validation.symlink_requires_target";

/// `SYMLINK` without a target positional.
pub fn symlink_requires_target() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_SYMLINK_REQUIRES_TARGET,
        format!("{KEYWORD_SYMLINK} requires a target"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_SYMLINK)]),
    )
}

pub const KEY_DSL_VALIDATION_MKDIR_REQUIRES_PATH: &str = "dsl.validation.mkdir_requires_path";

/// `MKDIR` without a path.
pub fn mkdir_requires_path() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_MKDIR_REQUIRES_PATH,
        format!("{KEYWORD_MKDIR} requires a path"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_MKDIR)]),
    )
}

pub const KEY_DSL_VALIDATION_INSTALL_REQUIRES_SOURCE: &str =
    "dsl.validation.install_requires_source";

/// `INSTALL` without a source positional.
pub fn install_requires_source() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_INSTALL_REQUIRES_SOURCE,
        format!("{KEYWORD_INSTALL} requires a source"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_INSTALL)]),
    )
}

pub const KEY_DSL_VALIDATION_INSTALL_REQUIRES_DESTINATION: &str =
    "dsl.validation.install_requires_destination";

/// `INSTALL` without a destination positional.
pub fn install_requires_destination() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_INSTALL_REQUIRES_DESTINATION,
        format!("{KEYWORD_INSTALL} requires a destination"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_INSTALL)]),
    )
}

pub const KEY_DSL_VALIDATION_SET_EXECUTABLE_REQUIRES_PATH: &str =
    "dsl.validation.set_executable_requires_path";

/// `SET_EXECUTABLE` without a path.
pub fn set_executable_requires_path() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_SET_EXECUTABLE_REQUIRES_PATH,
        format!("{KEYWORD_SET_EXECUTABLE} requires a path"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_SET_EXECUTABLE)]),
    )
}

pub const KEY_DSL_VALIDATION_ARCHIVE_REQUIRES_SOURCE: &str =
    "dsl.validation.archive_requires_source";

/// `ARCHIVE` without a source positional.
pub fn archive_requires_source() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_ARCHIVE_REQUIRES_SOURCE,
        format!("{KEYWORD_ARCHIVE} requires a source"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_ARCHIVE)]),
    )
}

pub const KEY_DSL_VALIDATION_ARCHIVE_REQUIRES_DESTINATION: &str =
    "dsl.validation.archive_requires_destination";

/// `ARCHIVE` without a destination positional.
pub fn archive_requires_destination() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_ARCHIVE_REQUIRES_DESTINATION,
        format!("{KEYWORD_ARCHIVE} requires a destination"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_ARCHIVE)]),
    )
}

pub const KEY_DSL_VALIDATION_UNARCHIVE_REQUIRES_ARCHIVE: &str =
    "dsl.validation.unarchive_requires_archive";

/// `UNARCHIVE` without an archive positional.
pub fn unarchive_requires_archive() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_UNARCHIVE_REQUIRES_ARCHIVE,
        format!("{KEYWORD_UNARCHIVE} requires an archive"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_UNARCHIVE)]),
    )
}

pub const KEY_DSL_VALIDATION_UNARCHIVE_REQUIRES_DESTINATION: &str =
    "dsl.validation.unarchive_requires_destination";

/// `UNARCHIVE` without a destination positional.
pub fn unarchive_requires_destination() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_UNARCHIVE_REQUIRES_DESTINATION,
        format!("{KEYWORD_UNARCHIVE} requires a destination"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_UNARCHIVE)]),
    )
}

pub const KEY_DSL_VALIDATION_UNARCHIVE_BAD_MAX_BYTES: &str =
    "dsl.validation.unarchive_bad_max_bytes";

/// `UNARCHIVE` whose static `--max-bytes` token does not parse.
/// Takes the underlying diagnostic by value; bare outer context
/// plus the chained source, so the message never embeds the
/// inner text twice. `{err:#}` renders the legacy shape.
pub fn unarchive_bad_max_bytes(reason: Diagnostic) -> Diagnostic {
    let reason_text = reason.to_string();
    Diagnostic::new(
        KEY_DSL_VALIDATION_UNARCHIVE_BAD_MAX_BYTES,
        format!("{KEYWORD_UNARCHIVE} --max-bytes"),
        Diagnostic::make_fields(&[
            (FIELD_COMMAND, KEYWORD_UNARCHIVE),
            (FIELD_REASON, &reason_text),
        ]),
    )
    .with_source(std::sync::Arc::new(reason))
}

pub const KEY_DSL_VALIDATION_EXPORT_UNKNOWN_FUNC: &str = "dsl.validation.export_unknown_func";

/// `EXPORT` naming a function with no top-level `FUNC` or known module
/// member. Takes the exported name; quoting lives here.
pub fn export_unknown_func(name: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_EXPORT} `{name}` does not match any top-level {KEYWORD_FUNC} or known module member"
    );
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPORT_UNKNOWN_FUNC,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_EXPORT), (FIELD_GOT, name)]),
    )
}

pub const KEY_DSL_VALIDATION_EXPORT_TYPE_QUALIFIED: &str = "dsl.validation.export_type_qualified";

/// `EXPORT TYPE` with a qualified `ALIAS::TYPE` name, which no
/// downstream path serves. Takes the exported name.
pub fn export_type_qualified(name: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_EXPORT} {KEYWORD_TYPE} `{name}` must be bare: qualified ALIAS::{KEYWORD_TYPE} re-exports are not served; import the file and re-export the bare name"
    );
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPORT_TYPE_QUALIFIED,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_EXPORT), (FIELD_GOT, name)]),
    )
}

pub const KEY_DSL_VALIDATION_EXPORT_UNKNOWN_TYPE: &str = "dsl.validation.export_unknown_type";

/// `EXPORT TYPE` naming no top-level `TYPE` (and no imports to defer
/// to). Takes the exported name.
pub fn export_unknown_type(name: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_EXPORT} {KEYWORD_TYPE} `{name}` does not match any top-level {KEYWORD_TYPE}"
    );
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPORT_UNKNOWN_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_EXPORT), (FIELD_GOT, name)]),
    )
}

pub const KEY_DSL_VALIDATION_EXPORT_CONST_SCRIPT_NAMESPACE: &str =
    "dsl.validation.export_const_script_namespace";

/// `EXPORT CONST` through the `SCRIPT::` namespace, which never names
/// a `CONST`. Takes the exported name.
pub fn export_const_script_namespace(name: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_EXPORT} {KEYWORD_CONST} `{name}` must name a top-level {KEYWORD_CONST} (`$NAME`) or `$ALIAS::NAME` for a visible import: `{SCRIPT_MODULE_NAME}::` is not a {KEYWORD_CONST} namespace"
    );
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPORT_CONST_SCRIPT_NAMESPACE,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_EXPORT), (FIELD_GOT, name)]),
    )
}

pub const KEY_DSL_VALIDATION_EXPORT_CONST_UNKNOWN_ALIAS: &str =
    "dsl.validation.export_const_unknown_alias";

/// `EXPORT CONST` forwarding through an alias with no visible import.
/// Takes the exported name and the unknown alias.
pub fn export_const_unknown_alias(name: &str, module: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_EXPORT} {KEYWORD_CONST} `{name}` names unknown import alias `{module}`: import a file as `{module}` to re-export its CONSTs"
    );
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPORT_CONST_UNKNOWN_ALIAS,
        message,
        Diagnostic::make_fields(&[
            (FIELD_COMMAND, KEYWORD_EXPORT),
            (FIELD_GOT, name),
            (FIELD_ALIAS, module),
        ]),
    )
}

pub const KEY_DSL_VALIDATION_EXPORT_CONST_UNKNOWN: &str = "dsl.validation.export_const_unknown";

/// `EXPORT CONST` naming no top-level `CONST`. Takes the exported name.
pub fn export_const_unknown(name: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_EXPORT} {KEYWORD_CONST} `{name}` does not match any top-level {KEYWORD_CONST} ({KEYWORD_LET} bindings are never exportable)"
    );
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPORT_CONST_UNKNOWN,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_EXPORT), (FIELD_GOT, name)]),
    )
}

pub const KEY_DSL_INVALID_SYNTAX_MALFORMED: &str = "dsl.invalid_syntax.malformed";

/// Known command with malformed arguments (the lowering fallback).
/// Takes the invoking command, the rendered args (`nothing` when
/// empty), and an optional structural hint. One key: hinted and bare
/// are the same failure mode, the hint is ancillary. Canonical form
/// is `COMMAND`-lead with no legacy prefix and no trailing period;
/// a hinted message is the hint itself (which already leads with the
/// command), a bare one names what arrived.
pub fn invalid_syntax(command: &str, got: &str, hint: Option<&str>) -> Diagnostic {
    let message = match hint {
        Some(hint) => hint.trim_end_matches('.').to_string(),
        None => format!("{command} got {got}"),
    };
    Diagnostic::new(
        KEY_DSL_INVALID_SYNTAX_MALFORMED,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command), (FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_UNKNOWN_COMMAND_UNKNOWN: &str = "dsl.unknown_command.unknown";

/// Truly unknown command name. Takes the attempted name and an
/// optional hint (structural or case hint). Canonical form quotes the
/// found name with `{name:?}` and keeps the hint on its own line with
/// no trailing period.
pub fn unknown_command(name: &str, hint: Option<&str>) -> Diagnostic {
    let message = match hint {
        Some(hint) => format!("unknown command {name:?}\n{}", hint.trim_end_matches('.')),
        None => format!("unknown command {name:?}"),
    };
    Diagnostic::new(
        KEY_DSL_UNKNOWN_COMMAND_UNKNOWN,
        message,
        Diagnostic::make_fields(&[(FIELD_FOUND, name)]),
    )
}

pub const KEY_DSL_STRUCTURAL_LET_CAPTURE_ASYNC: &str = "dsl.structural.let_capture_async";

/// `LET` capture running `ASYNC`/`AWAIT`/`CANCEL` inline. The capture
/// sink cannot stage tasks; hoist first, then await.
pub fn let_capture_async() -> Diagnostic {
    let rule = KEYWORD_LET.to_lowercase();
    Diagnostic::new(
        KEY_DSL_STRUCTURAL_LET_CAPTURE_ASYNC,
        format!(
            "{KEYWORD_LET} capture cannot run {KEYWORD_ASYNC}/{KEYWORD_AWAIT}/{KEYWORD_CANCEL} inline; use {KEYWORD_LET} $t: {HANDLE_TYPE_NAME}<T> = {KEYWORD_ASYNC} ... then {KEYWORD_LET} $o: {STRING_TYPE_NAME} = {KEYWORD_AWAIT} $t"
        ),
        Diagnostic::make_fields(&[(FIELD_RULE, rule.as_str())]),
    )
}

pub const KEY_DSL_STRUCTURAL_LET_CAPTURE_PIPE_STDOUT: &str =
    "dsl.structural.let_capture_pipe_stdout";

/// `LET` capture using `WITH_IO [stdout=$var]`. The capture sink owns
/// stdout.
pub fn let_capture_pipe_stdout() -> Diagnostic {
    let rule = KEYWORD_LET.to_lowercase();
    Diagnostic::new(
        KEY_DSL_STRUCTURAL_LET_CAPTURE_PIPE_STDOUT,
        format!(
            "{KEYWORD_LET} capture cannot use {KEYWORD_WITH_IO} [stdout=$var]; the capture sink owns stdout"
        ),
        Diagnostic::make_fields(&[(FIELD_RULE, rule.as_str())]),
    )
}

pub const KEY_DSL_STRUCTURAL_NESTED_INHERIT_ENV: &str = "dsl.structural.nested_inherit_env";

/// `INHERIT_ENV` nested inside another command. The prelude directive
/// only reads at statement level.
pub fn nested_inherit_env() -> Diagnostic {
    let rule = KEYWORD_INHERIT_ENV.to_lowercase();
    Diagnostic::new(
        KEY_DSL_STRUCTURAL_NESTED_INHERIT_ENV,
        format!("{KEYWORD_INHERIT_ENV} cannot be nested inside other commands"),
        Diagnostic::make_fields(&[(FIELD_RULE, rule.as_str())]),
    )
}

pub const KEY_DSL_STRUCTURAL_TTY_GEOMETRY_WITHOUT_TTY: &str =
    "dsl.structural.tty_geometry_without_tty";

/// `WITH_IO [rows]`/`[cols]` without `[tty]`. Geometry without a
/// terminal has nothing to size.
pub fn tty_geometry_without_tty() -> Diagnostic {
    let rule = KEYWORD_WITH_IO.to_lowercase();
    Diagnostic::new(
        KEY_DSL_STRUCTURAL_TTY_GEOMETRY_WITHOUT_TTY,
        format!(
            "{KEYWORD_WITH_IO} [rows]/[cols] need [tty] on the same step: geometry without a terminal has nothing to size"
        ),
        Diagnostic::make_fields(&[(FIELD_RULE, rule.as_str())]),
    )
}

pub const KEY_DSL_STRUCTURAL_TTY_WITH_STDERR: &str = "dsl.structural.tty_with_stderr";

/// `WITH_IO [tty]` binding stderr. The pty master interleaves both
/// streams, so they cannot demultiplex.
pub fn tty_with_stderr() -> Diagnostic {
    let rule = KEYWORD_WITH_IO.to_lowercase();
    Diagnostic::new(
        KEY_DSL_STRUCTURAL_TTY_WITH_STDERR,
        format!(
            "{KEYWORD_WITH_IO} [tty] cannot bind stderr: the pty master carries stdout and stderr interleaved, so the two streams cannot demultiplex"
        ),
        Diagnostic::make_fields(&[(FIELD_RULE, rule.as_str())]),
    )
}

pub const KEY_DSL_STRUCTURAL_TTY_WRAPS_NON_RUN: &str = "dsl.structural.tty_wraps_non_run";

/// `WITH_IO [tty]` wrapping a non-`RUN` step. Terminal-unaware
/// commands cannot run under the pty master.
pub fn tty_wraps_non_run() -> Diagnostic {
    let rule = KEYWORD_WITH_IO.to_lowercase();
    Diagnostic::new(
        KEY_DSL_STRUCTURAL_TTY_WRAPS_NON_RUN,
        format!(
            "{KEYWORD_WITH_IO} [tty] only wraps a {KEYWORD_RUN} step: the pty master is one interleaved child stream, so terminal-unaware commands cannot run under it"
        ),
        Diagnostic::make_fields(&[(FIELD_RULE, rule.as_str())]),
    )
}

pub const KEY_DSL_STRUCTURAL_WITH_IO_IN_ASYNC: &str = "dsl.structural.with_io_in_async";

/// `WITH_IO` placed inside an `ASYNC` body. Pipe wiring belongs
/// outside the task.
pub fn with_io_in_async() -> Diagnostic {
    let rule = KEYWORD_ASYNC.to_lowercase();
    Diagnostic::new(
        KEY_DSL_STRUCTURAL_WITH_IO_IN_ASYNC,
        format!(
            "{KEYWORD_WITH_IO} cannot be placed inside {KEYWORD_ASYNC}. Place {KEYWORD_WITH_IO} outside {KEYWORD_ASYNC} instead (e.g. {KEYWORD_WITH_IO} [...] {KEYWORD_ASYNC} {KEYWORD_RUN} ...)"
        ),
        Diagnostic::make_fields(&[(FIELD_RULE, rule.as_str())]),
    )
}

pub const KEY_DSL_STRUCTURAL_COPY_HOST_OUTSIDE_REMOTE: &str =
    "dsl.structural.copy_host_outside_remote";

/// `COPY --from-host` / `--to-host` outside a `REMOTE` block. Transfer
/// declarations only mean something where a session hoists them.
pub fn copy_host_outside_remote() -> Diagnostic {
    let rule = KEYWORD_COPY.to_lowercase();
    Diagnostic::new(
        KEY_DSL_STRUCTURAL_COPY_HOST_OUTSIDE_REMOTE,
        format!(
            "{KEYWORD_COPY} --from-host and --to-host are only valid inside a {KEYWORD_REMOTE} block"
        ),
        Diagnostic::make_fields(&[(FIELD_RULE, rule.as_str())]),
    )
}

pub const KEY_DSL_STRUCTURAL_INT_BOUNDARY_OVERFLOW: &str = "dsl.structural.int_boundary_overflow";

/// Staged `UnsignedIntBoundary` for `2^63` where unary `-` cannot
/// consume it. Fixed value, parameterless. The `expr` rule is a
/// parser-phase name, not a DSL command, so no `KEYWORD_*` applies.
pub fn int_boundary_overflow() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STRUCTURAL_INT_BOUNDARY_OVERFLOW,
        "integer overflow: 9223372036854775808 exceeds i64::MAX".to_string(),
        Diagnostic::make_fields(&[(FIELD_RULE, "expr")]),
    )
}

pub const KEY_DSL_STRUCTURAL_INT_OVERFLOW: &str = "dsl.structural.int_overflow";

/// Integer literal exceeding `i64::MAX` under unary `-`. Takes the
/// offending value; quoting lives here.
pub fn int_overflow(n: u64) -> Diagnostic {
    let message = format!("integer overflow: {n} exceeds i64::MAX");
    Diagnostic::new(
        KEY_DSL_STRUCTURAL_INT_OVERFLOW,
        message,
        Diagnostic::make_fields(&[(FIELD_RULE, "expr"), (FIELD_GOT, &n.to_string())]),
    )
}

pub const KEY_DSL_VALIDATION_WRITE_REQUIRES_PATH: &str = "dsl.validation.write_requires_path";

/// `WRITE` without a path.
pub fn write_requires_path() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_WRITE_REQUIRES_PATH,
        format!("{KEYWORD_WRITE} requires a path"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_WRITE)]),
    )
}

pub const KEY_DSL_VALIDATION_APPEND_REQUIRES_PATH: &str = "dsl.validation.append_requires_path";

/// `APPEND` without a path.
pub fn append_requires_path() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_APPEND_REQUIRES_PATH,
        format!("{KEYWORD_APPEND} requires a path"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_APPEND)]),
    )
}

pub const KEY_DSL_VALIDATION_APPEND_LINE_REQUIRES_PATH: &str =
    "dsl.validation.append_line_requires_path";

/// `APPEND_LINE` without a path.
pub fn append_line_requires_path() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_APPEND_LINE_REQUIRES_PATH,
        format!("{KEYWORD_APPEND_LINE} requires a path"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_APPEND_LINE)]),
    )
}

pub const KEY_DSL_VALIDATION_REMOVE_REQUIRES_PATH: &str = "dsl.validation.remove_requires_path";

/// `REMOVE` without a path.
pub fn remove_requires_path() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_REMOVE_REQUIRES_PATH,
        format!("{KEYWORD_REMOVE} requires a path"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_REMOVE)]),
    )
}

pub const KEY_DSL_VALIDATION_READ_LINE_REQUIRES_VARIABLE: &str =
    "dsl.validation.read_line_requires_variable";

/// `READ_LINE` without a variable.
pub fn read_line_requires_variable() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_READ_LINE_REQUIRES_VARIABLE,
        format!("{KEYWORD_READ_LINE} requires a variable"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_READ_LINE)]),
    )
}

pub const KEY_DSL_VALIDATION_READ_LINE_REQUIRES_SIGIL: &str =
    "dsl.validation.read_line_requires_sigil";

/// `READ_LINE` target without a `$` sigil. Takes the rendered
/// argument; quoting lives here. (Renders the value, never the
/// internal `Arg` debug shape.)
pub fn read_line_requires_sigil(got: &str) -> Diagnostic {
    let message = format!("{KEYWORD_READ_LINE} requires a $variable, found {got:?}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_READ_LINE_REQUIRES_SIGIL,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_READ_LINE), (FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_PROMPT_REQUIRES_VARIABLE: &str =
    "dsl.validation.prompt_requires_variable";

/// `PROMPT` without a variable.
pub fn prompt_requires_variable() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_PROMPT_REQUIRES_VARIABLE,
        format!("{KEYWORD_PROMPT} requires a variable"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_PROMPT)]),
    )
}

pub const KEY_DSL_VALIDATION_PROMPT_REQUIRES_SIGIL: &str = "dsl.validation.prompt_requires_sigil";

/// `PROMPT` target without a `$` sigil. Takes the rendered argument.
pub fn prompt_requires_sigil(got: &str) -> Diagnostic {
    let message = format!("{KEYWORD_PROMPT} requires a $variable, found {got:?}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_PROMPT_REQUIRES_SIGIL,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_PROMPT), (FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_PROMPT_REQUIRES_MESSAGE: &str =
    "dsl.validation.prompt_requires_message";

/// `PROMPT` without a message.
pub fn prompt_requires_message() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_PROMPT_REQUIRES_MESSAGE,
        format!("{KEYWORD_PROMPT} requires a message"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_PROMPT)]),
    )
}

pub const KEY_DSL_VALIDATION_ASSERT_CONTAINS_REQUIRES_VALUE: &str =
    "dsl.validation.assert_contains_requires_value";

/// `ASSERT_CONTAINS` without a value.
pub fn assert_contains_requires_value() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_ASSERT_CONTAINS_REQUIRES_VALUE,
        format!("{KEYWORD_ASSERT_CONTAINS} requires a value"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_ASSERT_CONTAINS)]),
    )
}

pub const KEY_DSL_VALIDATION_ASSERT_CONTAINS_REQUIRES_NEEDLE: &str =
    "dsl.validation.assert_contains_requires_needle";

/// `ASSERT_CONTAINS` without a needle.
pub fn assert_contains_requires_needle() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_ASSERT_CONTAINS_REQUIRES_NEEDLE,
        format!("{KEYWORD_ASSERT_CONTAINS} requires a needle"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_ASSERT_CONTAINS)]),
    )
}

pub const KEY_DSL_VALIDATION_EXIT_REQUIRES_CODE: &str = "dsl.validation.exit_requires_code";

/// `EXIT` without a code.
pub fn exit_requires_code() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXIT_REQUIRES_CODE,
        format!("{KEYWORD_EXIT} requires a code"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_EXIT)]),
    )
}

pub const KEY_DSL_VALIDATION_SLEEP_REQUIRES_DURATION: &str =
    "dsl.validation.sleep_requires_duration";

/// `SLEEP` without a duration.
pub fn sleep_requires_duration() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_SLEEP_REQUIRES_DURATION,
        format!("{KEYWORD_SLEEP} requires a duration (e.g. {KEYWORD_SLEEP} 500ms)"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_SLEEP)]),
    )
}

pub const KEY_DSL_VALIDATION_SLEEP_TAKES_ONE: &str = "dsl.validation.sleep_takes_one";

/// `SLEEP` with more than one argument.
pub fn sleep_takes_one() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_SLEEP_TAKES_ONE,
        format!("{KEYWORD_SLEEP} takes exactly one duration argument"),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_SLEEP)]),
    )
}

pub const KEY_DSL_VALIDATION_INVALID_NUMERIC_TOKEN: &str = "dsl.validation.invalid_numeric_token";

/// Numeric token with more than one whitespace-separated part or a
/// non-numeric shape. Takes the raw token; quoting lives nowhere
/// (bytes stay identical to the legacy bail). One key covers the
/// too-many-parts and bad-shape arms: the failure mode is identical.
pub fn invalid_numeric_token(got: &str) -> Diagnostic {
    let message = format!("invalid numeric token: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_INVALID_NUMERIC_TOKEN,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_INVALID_TIMEOUT_DURATION: &str =
    "dsl.validation.invalid_timeout_duration";

/// `TIMEOUT` duration whose digits do not parse. Takes the compacted
/// token; bytes stay identical to the legacy bail.
pub fn invalid_timeout_duration(got: &str) -> Diagnostic {
    let message = format!("invalid {KEYWORD_TIMEOUT} duration: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_INVALID_TIMEOUT_DURATION,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_TIMEOUT), (FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_TIMEOUT_DURATION_OUT_OF_RANGE: &str =
    "dsl.validation.timeout_duration_out_of_range";

/// `TIMEOUT` duration overflowing `u64` milliseconds. Takes the
/// compacted token.
pub fn timeout_duration_out_of_range(got: &str) -> Diagnostic {
    let message = format!("{KEYWORD_TIMEOUT} duration out of range: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_TIMEOUT_DURATION_OUT_OF_RANGE,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_TIMEOUT), (FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_TIMEOUT_DURATION_NOT_POSITIVE: &str =
    "dsl.validation.timeout_duration_not_positive";

/// `TIMEOUT` duration of zero. Takes the compacted token.
pub fn timeout_duration_not_positive(got: &str) -> Diagnostic {
    let message = format!("{KEYWORD_TIMEOUT} duration must be positive, got: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_TIMEOUT_DURATION_NOT_POSITIVE,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_TIMEOUT), (FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_INVALID_BYTE_COUNT: &str = "dsl.validation.invalid_byte_count";

/// Byte-count token whose digits do not parse. Takes the compacted
/// token; bytes stay identical to the legacy bail.
pub fn invalid_byte_count(got: &str) -> Diagnostic {
    let message = format!("invalid byte count: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_INVALID_BYTE_COUNT,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_BYTE_COUNT_OUT_OF_RANGE: &str =
    "dsl.validation.byte_count_out_of_range";

/// Byte-count token overflowing `u64` bytes. Takes the compacted token.
pub fn byte_count_out_of_range(got: &str) -> Diagnostic {
    let message = format!("byte count out of range: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_BYTE_COUNT_OUT_OF_RANGE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_BYTE_COUNT_NOT_POSITIVE: &str =
    "dsl.validation.byte_count_not_positive";

/// Byte-count token of zero. Takes the compacted token.
pub fn byte_count_not_positive(got: &str) -> Diagnostic {
    let message = format!("byte count must be positive, got: {got}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_BYTE_COUNT_NOT_POSITIVE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_EXPECTED_INT: &str = "dsl.validation.expected_int";

/// Static literal that is not an integer. Takes the raw literal;
/// `Debug` rendering lives here. Bytes stay identical to the
/// legacy bail.
pub fn expected_int(got: &str) -> Diagnostic {
    let message = format!("expected int, got {got:?}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPECTED_INT,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_EXPECTED_VAR: &str = "dsl.validation.expected_var";

/// Static literal where a `$var` is required. Takes the raw
/// literal; `Debug` rendering lives here.
pub fn expected_var(got: &str) -> Diagnostic {
    let message = format!("expected $var, got {got:?}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPECTED_VAR,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_EXPECTED_ONE_OF: &str = "dsl.validation.expected_one_of";

/// Static literal outside a closed option set. Takes the allowed
/// spellings plus the raw literal; the `|` join lives here so call
/// sites stay `format!`-free.
pub fn expected_one_of(options: &[&str], got: &str) -> Diagnostic {
    let joined = options.join("|");
    let message = format!("expected one of {joined}, got {got:?}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPECTED_ONE_OF,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got), ("options", &joined)]),
    )
}

pub const KEY_DSL_VALIDATION_EXPECTED_VAR_EXPRESSION: &str =
    "dsl.validation.expected_var_expression";

/// Non-variable expression where a `$var` is required. Takes the
/// rendered expression, never the `format!` string.
pub fn expected_var_expression(rendered: &str) -> Diagnostic {
    let message = format!("expected $var, got expression {rendered}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_EXPECTED_VAR_EXPRESSION,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, rendered)]),
    )
}

pub const KEY_DSL_VALIDATION_ASSIGNMENT_REQUIRES_KEY_VALUE: &str =
    "dsl.validation.assignment_requires_key_value";

/// Split text without `KEY=value` shape. Parameterless: the wording
/// is static.
pub fn assignment_requires_key_value() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_ASSIGNMENT_REQUIRES_KEY_VALUE,
        "assignment requires KEY=value format".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_RENDER_NO_LITERAL_FORM: &str = "dsl.render.no_literal_form";

/// Value whose type has no DSL literal form. Takes the runtime type
/// name; wording lives here. Bytes stay identical to the legacy
/// bail.
pub fn render_no_literal_form(actual: &str) -> Diagnostic {
    let message = format!("value of type {actual} has no DSL literal form");
    Diagnostic::new(
        KEY_DSL_RENDER_NO_LITERAL_FORM,
        message,
        Diagnostic::make_fields(&[("actual", actual)]),
    )
}

pub const KEY_DSL_RENDER_NON_FINITE_FLOAT: &str = "dsl.render.non_finite_float";

/// Non-finite float, which cannot round-trip through the parser.
/// Parameterless: the type name is a shared constant.
pub fn render_non_finite_float() -> Diagnostic {
    let message = format!("non-finite {FLOAT_TYPE_NAME} has no DSL literal form");
    Diagnostic::new(
        KEY_DSL_RENDER_NON_FINITE_FLOAT,
        message,
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_VALIDATION_LIST_APPEND_REQUIRES_LIST: &str =
    "dsl.validation.list_append_requires_list";

/// `LIST_APPEND` without a LIST variable.
pub fn list_append_requires_list() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_LIST_APPEND_REQUIRES_LIST,
        format!(
            "{KEYWORD_LIST_APPEND} requires a {LIST_TYPE_NAME} variable (e.g. {KEYWORD_LIST_APPEND} $items $x)"
        ),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_LIST_APPEND)]),
    )
}

pub const KEY_DSL_VALIDATION_LIST_APPEND_REQUIRES_SIGIL: &str =
    "dsl.validation.list_append_requires_sigil";

/// `LIST_APPEND` target without a `$` sigil. Takes the rendered
/// argument; quoting lives here.
pub fn list_append_requires_sigil(got: &str) -> Diagnostic {
    let message = format!("{KEYWORD_LIST_APPEND} requires a $variable, found {got:?}");
    Diagnostic::new(
        KEY_DSL_VALIDATION_LIST_APPEND_REQUIRES_SIGIL,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_LIST_APPEND), (FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_VALIDATION_LIST_APPEND_REQUIRES_ITEM: &str =
    "dsl.validation.list_append_requires_item";

/// `LIST_APPEND` without an item.
pub fn list_append_requires_item() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_LIST_APPEND_REQUIRES_ITEM,
        format!(
            "{KEYWORD_LIST_APPEND} requires an item to append (e.g. {KEYWORD_LIST_APPEND} $items $x)"
        ),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_LIST_APPEND)]),
    )
}

pub const KEY_DSL_VALIDATION_LIST_APPEND_TAKES_TWO: &str = "dsl.validation.list_append_takes_two";

/// `LIST_APPEND` with other than two arguments.
pub fn list_append_takes_two() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_VALIDATION_LIST_APPEND_TAKES_TWO,
        format!(
            "{KEYWORD_LIST_APPEND} takes exactly two arguments: {KEYWORD_LIST_APPEND} $list <item>"
        ),
        Diagnostic::make_fields(&[(FIELD_COMMAND, KEYWORD_LIST_APPEND)]),
    )
}

pub const KEY_DSL_VALIDATION_ASSERT_EQUALITY_REQUIRES_VALUE: &str =
    "dsl.validation.assert_equality_requires_value";

/// `ASSERT_EQ` / `ASSERT_NE` without an actual value. Shared by both
/// commands: same failure mode, one key; the invoking command rides in
/// the structured `command` field and leads the message.
pub fn assert_equality_requires_value(command: &str) -> Diagnostic {
    let message = format!("{command} requires a value");
    Diagnostic::new(
        KEY_DSL_VALIDATION_ASSERT_EQUALITY_REQUIRES_VALUE,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command)]),
    )
}

pub const KEY_DSL_VALIDATION_ASSERT_EQUALITY_REQUIRES_EXPECTED: &str =
    "dsl.validation.assert_equality_requires_expected";

/// `ASSERT_EQ` / `ASSERT_NE` without an expected value (and no `--hash`).
/// Shared key; invoking command in the field.
pub fn assert_equality_requires_expected(command: &str) -> Diagnostic {
    let message = format!("{command} requires an expected value");
    Diagnostic::new(
        KEY_DSL_VALIDATION_ASSERT_EQUALITY_REQUIRES_EXPECTED,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command)]),
    )
}

pub const KEY_DSL_VALIDATION_ASSERT_EQUALITY_HASH_WITH_EXPECTED: &str =
    "dsl.validation.assert_equality_hash_with_expected";

/// `ASSERT_EQ` / `ASSERT_NE` combining `--hash` with a positional
/// expected value. Shared key; invoking command in the field.
pub fn assert_equality_hash_with_expected(command: &str) -> Diagnostic {
    let message = format!("{command} --hash cannot be combined with an expected value");
    Diagnostic::new(
        KEY_DSL_VALIDATION_ASSERT_EQUALITY_HASH_WITH_EXPECTED,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command)]),
    )
}

pub const KEY_DSL_MARKDOWN_UNCLOSED_FENCE: &str = "dsl.markdown.unclosed_fence";

/// Markdown code fence that never closes. Takes the 1-based line
/// number where the fence opens; the `markdown:{line}` prefix lives
/// here so call sites pass the line only.
pub fn markdown_unclosed_fence(line: usize) -> Diagnostic {
    let message = format!("markdown:{line}: code fence is never closed");
    Diagnostic::new(
        KEY_DSL_MARKDOWN_UNCLOSED_FENCE,
        message,
        Diagnostic::make_fields(&[(FIELD_LINE, &line.to_string())]),
    )
}

pub const KEY_DSL_MARKDOWN_METADATA_UNEXPECTED_CHAR: &str = "dsl.markdown.metadata_unexpected_char";

/// Unexpected character in fence metadata. Takes the 1-based line
/// number and the character; quoting lives here.
pub fn markdown_metadata_unexpected_char(line: usize, ch: char) -> Diagnostic {
    let message = format!("markdown:{line}: unexpected character `{ch}` in fence metadata");
    Diagnostic::new(
        KEY_DSL_MARKDOWN_METADATA_UNEXPECTED_CHAR,
        message,
        Diagnostic::make_fields(&[
            (FIELD_LINE, &line.to_string()),
            (FIELD_GOT, &ch.to_string()),
        ]),
    )
}

pub const KEY_DSL_MARKDOWN_METADATA_MISSING_COLON: &str = "dsl.markdown.metadata_missing_colon";

/// Fence metadata item missing `:` after its key. Takes the 1-based
/// line number and the key; quoting lives here.
pub fn markdown_metadata_missing_colon(line: usize, key: &str) -> Diagnostic {
    let message =
        format!("markdown:{line}: fence metadata item `{key}` is missing ':' after its key");
    Diagnostic::new(
        KEY_DSL_MARKDOWN_METADATA_MISSING_COLON,
        message,
        Diagnostic::make_fields(&[(FIELD_LINE, &line.to_string()), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_MARKDOWN_METADATA_EQUALS_SYNTAX: &str = "dsl.markdown.metadata_equals_syntax";

/// Fence metadata item using `=` instead of `:`. Takes the 1-based
/// line number and the key; quoting lives here.
pub fn markdown_metadata_equals_syntax(line: usize, key: &str) -> Diagnostic {
    let message =
        format!("markdown:{line}: fence metadata item `{key}` must use `key:value` syntax");
    Diagnostic::new(
        KEY_DSL_MARKDOWN_METADATA_EQUALS_SYNTAX,
        message,
        Diagnostic::make_fields(&[(FIELD_LINE, &line.to_string()), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_MARKDOWN_METADATA_UNTERMINATED_QUOTE: &str =
    "dsl.markdown.metadata_unterminated_quote";

/// Unterminated double quote in fence metadata. Takes the 1-based
/// line number.
pub fn markdown_metadata_unterminated_quote(line: usize) -> Diagnostic {
    let message = format!("markdown:{line}: unterminated double quote in fence metadata");
    Diagnostic::new(
        KEY_DSL_MARKDOWN_METADATA_UNTERMINATED_QUOTE,
        message,
        Diagnostic::make_fields(&[(FIELD_LINE, &line.to_string())]),
    )
}

pub const KEY_DSL_MARKDOWN_METADATA_ENV_SHAPE: &str = "dsl.markdown.metadata_env_shape";

/// `env` metadata without `KEY=VALUE` shape. Takes the 1-based line
/// number.
pub fn markdown_metadata_env_shape(line: usize) -> Diagnostic {
    let message = format!("markdown:{line}: env metadata must be `env:KEY=VALUE`");
    Diagnostic::new(
        KEY_DSL_MARKDOWN_METADATA_ENV_SHAPE,
        message,
        Diagnostic::make_fields(&[(FIELD_LINE, &line.to_string())]),
    )
}

pub const KEY_DSL_MARKDOWN_METADATA_ROOTS_UNSUPPORTED: &str =
    "dsl.markdown.metadata_roots_unsupported";

/// Unsupported `roots` metadata value. Takes the 1-based line number
/// and the value; quoting lives here.
pub fn markdown_metadata_roots_unsupported(line: usize, value: &str) -> Diagnostic {
    let message = format!(
        "markdown:{line}: unsupported roots metadata `{value}` (only `unified` is defined)"
    );
    Diagnostic::new(
        KEY_DSL_MARKDOWN_METADATA_ROOTS_UNSUPPORTED,
        message,
        Diagnostic::make_fields(&[(FIELD_LINE, &line.to_string()), (FIELD_GOT, value)]),
    )
}

pub const KEY_DSL_MARKDOWN_METADATA_ROOTS_DUPLICATE: &str = "dsl.markdown.metadata_roots_duplicate";

/// Duplicate `roots` metadata. Takes the 1-based line number.
pub fn markdown_metadata_roots_duplicate(line: usize) -> Diagnostic {
    let message = format!("markdown:{line}: roots metadata specified more than once");
    Diagnostic::new(
        KEY_DSL_MARKDOWN_METADATA_ROOTS_DUPLICATE,
        message,
        Diagnostic::make_fields(&[(FIELD_LINE, &line.to_string())]),
    )
}

pub const KEY_DSL_MARKDOWN_METADATA_EXPECT_ERROR_DUPLICATE: &str =
    "dsl.markdown.metadata_expect_error_duplicate";

/// Duplicate `expect_error` metadata. Takes the 1-based line number.
pub fn markdown_metadata_expect_error_duplicate(line: usize) -> Diagnostic {
    let message = format!("markdown:{line}: expect_error metadata specified more than once");
    Diagnostic::new(
        KEY_DSL_MARKDOWN_METADATA_EXPECT_ERROR_DUPLICATE,
        message,
        Diagnostic::make_fields(&[(FIELD_LINE, &line.to_string())]),
    )
}

pub const KEY_DSL_MARKDOWN_METADATA_UNKNOWN_KEY: &str = "dsl.markdown.metadata_unknown_key";

/// Unknown fence metadata key. Takes the 1-based line number and the
/// key; the supported-key list lives here.
pub fn markdown_metadata_unknown_key(line: usize, key: &str) -> Diagnostic {
    let message = format!(
        "markdown:{line}: unknown fence metadata key `{key}` (supported: env, roots, expect_error, mock_remote)"
    );
    Diagnostic::new(
        KEY_DSL_MARKDOWN_METADATA_UNKNOWN_KEY,
        message,
        Diagnostic::make_fields(&[(FIELD_LINE, &line.to_string()), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_TEMPLATE_STRING_TRAILING_TEXT: &str = "dsl.template.string_trailing_text";

/// Text after a quoted string literal's closer. Takes the source;
/// `Debug` rendering lives here.
pub fn template_string_trailing_text(src: &str) -> Diagnostic {
    let message = format!("unexpected text after string literal: {src:?}");
    Diagnostic::new(
        KEY_DSL_TEMPLATE_STRING_TRAILING_TEXT,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, src)]),
    )
}

pub const KEY_DSL_TEMPLATE_STRING_UNTERMINATED: &str = "dsl.template.string_unterminated";

/// Quoted string literal with no closer. Takes the source; `Debug`
/// rendering lives here.
pub fn template_string_unterminated(src: &str) -> Diagnostic {
    let message = format!("unterminated string literal: {src:?}");
    Diagnostic::new(
        KEY_DSL_TEMPLATE_STRING_UNTERMINATED,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, src)]),
    )
}

pub const KEY_DSL_TEMPLATE_BLOCK_TRAILING_TEXT: &str = "dsl.template.block_trailing_text";

/// Text after a block string literal's closer. Takes the source;
/// `Debug` rendering lives here.
pub fn template_block_trailing_text(src: &str) -> Diagnostic {
    let message = format!("unexpected text after block string literal: {src:?}");
    Diagnostic::new(
        KEY_DSL_TEMPLATE_BLOCK_TRAILING_TEXT,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, src)]),
    )
}

pub const KEY_DSL_TEMPLATE_BLOCK_UNTERMINATED: &str = "dsl.template.block_unterminated";

/// Block string literal with no closer triple. Takes the source;
/// `Debug` rendering lives here.
pub fn template_block_unterminated(src: &str) -> Diagnostic {
    let message = format!("unterminated block string literal: {src:?}");
    Diagnostic::new(
        KEY_DSL_TEMPLATE_BLOCK_UNTERMINATED,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, src)]),
    )
}

pub const KEY_DSL_TEMPLATE_STRING_UNTERMINATED_ESCAPE: &str =
    "dsl.template.string_unterminated_escape";

/// Placeholder string literal ending in a backslash. Parameterless:
/// the wording is fixed.
pub fn template_string_unterminated_escape() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_TEMPLATE_STRING_UNTERMINATED_ESCAPE,
        "unterminated escape in placeholder string literal".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_TEMPLATE_MAP_KEY_INVALID: &str = "dsl.template.map_key_invalid";

/// Map literal key that is neither a bare name nor a string spelling.
/// Takes the source; quoting lives here.
pub fn template_map_key_invalid(src: &str) -> Diagnostic {
    let message =
        format!("invalid map literal key `{src}`: use a bare name or any string spelling");
    Diagnostic::new(
        KEY_DSL_TEMPLATE_MAP_KEY_INVALID,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, src)]),
    )
}

pub const KEY_DSL_MACRO_INPUT_MODULES_PREFIX_OTHER: &str = "dsl.macro_input.modules_prefix_other";

/// `modules:` prefix holding a non-module token. Takes the rendered
/// token; quoting lives here.
pub fn macro_input_modules_prefix_other(other: &str) -> Diagnostic {
    let message = format!("modules: prefix holds module names, found `{other}`");
    Diagnostic::new(
        KEY_DSL_MACRO_INPUT_MODULES_PREFIX_OTHER,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, other)]),
    )
}

pub const KEY_DSL_MACRO_INPUT_PARSE_FAILED: &str = "dsl.macro_input.parse_failed";

/// Braced token-stream parse failure at the proc-macro boundary.
/// Takes the pre-rendered `ParseError` text (message plus its
/// caret/location block) verbatim: the proc-macro signature forces
/// the `syn::Error` string channel, so no key survives past this
/// point and the full text is the lossless payload. Single owner
/// for the `parse_braced_tokens_with_*` mapping.
pub fn macro_input_parse_failed(rendered: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_MACRO_INPUT_PARSE_FAILED,
        rendered.to_string(),
        Diagnostic::make_fields(&[(FIELD_REASON, rendered)]),
    )
}

pub const KEY_DSL_TYPE_MISMATCH: &str = "dsl.type.mismatch";

/// Value failing its shape check at a caller-chosen path. Takes the
/// path prefix, the expected shape rendering, and the actual type
/// name; the `{path}: expected {expected}, got {got}` template lives
/// here so `check_value_at` call sites stay `format!`-free. Single
/// owner for every scalar, list, map, union, and custom mismatch:
/// the message matches the retired `bail!` bytes exactly.
pub fn type_mismatch_at(path: &str, expected: &str, got: &str) -> Diagnostic {
    let message = format!("{path}: expected {expected}, got {got}");
    Diagnostic::new(
        KEY_DSL_TYPE_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PATH, path),
            (FIELD_EXPECTED, expected),
            (FIELD_GOT, got),
        ]),
    )
}

pub const KEY_DSL_TYPE_RECORD_MISSING_FIELD: &str = "dsl.type.record_missing_field";

/// Record missing a required field. Takes the path prefix, the
/// missing field name, and the pre-rendered expected-fields list;
/// quoting lives here. Message matches the retired `bail!` bytes.
pub fn record_missing_field(path: &str, field: &str, expected_fields: &str) -> Diagnostic {
    let message = format!("{path}: missing field '{field}'; expected fields: {expected_fields}");
    Diagnostic::new(
        KEY_DSL_TYPE_RECORD_MISSING_FIELD,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PATH, path),
            (FIELD_FIELD, field),
            (FIELD_EXPECTED, expected_fields),
        ]),
    )
}

pub const KEY_DSL_TYPE_RECORD_UNKNOWN_FIELD: &str = "dsl.type.record_unknown_field";

/// Record holding an undeclared field. Takes the path prefix, the
/// unknown key, and the pre-rendered expected-fields list; quoting
/// lives here. Message matches the retired `bail!` bytes.
pub fn record_unknown_field(path: &str, field: &str, expected_fields: &str) -> Diagnostic {
    let message = format!("{path}: unknown field '{field}'; expected fields: {expected_fields}");
    Diagnostic::new(
        KEY_DSL_TYPE_RECORD_UNKNOWN_FIELD,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PATH, path),
            (FIELD_FIELD, field),
            (FIELD_EXPECTED, expected_fields),
        ]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_names_both_spellings() {
        let d = alias_duplicate_on_field("h", "help", "h2");
        assert_eq!(d.key(), super::KEY_DSL_ALIAS_DUPLICATE_ON_FIELD);
        assert!(d.message().contains("`h`"));
        assert!(d.message().contains("`help`"));
        assert!(d.message().contains("`h2`"));
    }

    #[test]
    fn trailing_text_is_unexpected_not_expected() {
        let d = spelling_trailing_text("foo");
        assert_eq!(d.key(), super::KEY_DSL_SPELLING_TRAILING_TEXT);
        assert!(d.message().starts_with("unexpected trailing text"));
    }

    #[test]
    fn bracket_list_comment_shares_one_key_across_invokers() {
        let export = spelling_bracket_list_comment("EXPORT");
        let import = spelling_bracket_list_comment("IMPORT");
        assert_eq!(export.key(), super::KEY_DSL_SPELLING_BRACKET_LIST_COMMENT);
        assert_eq!(import.key(), export.key());
        assert_eq!(
            export.message(),
            "EXPORT lists do not allow comments inside the brackets: move the comment above the statement"
        );
        assert_eq!(
            import.message(),
            "IMPORT lists do not allow comments inside the brackets: move the comment above the statement"
        );
    }

    #[test]
    fn each_failure_has_a_distinct_key() {
        let keys = [
            spelling_trailing_text("x").key(),
            spelling_max_depth(8, "x").key(),
            spelling_expected_type_name().key(),
            spelling_expected_uppercase("a").key(),
            spelling_expected_delimiter("x").key(),
            spelling_unterminated_string("x").key(),
            spelling_expected_literal("x").key(),
            spelling_invalid_float("x").key(),
            spelling_invalid_int("x").key(),
            spelling_bracket_list_comment("EXPORT").key(),
            alias_needs_field("x").key(),
            alias_needs_name().key(),
            alias_name_lowercase("B", "B").key(),
            alias_duplicate_on_field("h", "a", "b").key(),
            flag_missing_value("CMD", "--flag").key(),
            unknown_flag("CMD", "--nope").key(),
            too_many_positionals("CMD", 1, 2).key(),
            missing_argument("CMD", "path").key(),
            arg_type_mismatch("CMD", "path", "3", expected_int("x")).key(),
            expected_int("3").key(),
            expected_var("3").key(),
            expected_one_of(&["A", "B"], "x").key(),
            expected_var_expression("f()").key(),
            assignment_requires_key_value().key(),
            render_no_literal_form("HANDLE").key(),
            render_non_finite_float().key(),
            needs_value("ECHO").key(),
            env_requires_assignment().key(),
            env_bad_format().key(),
            env_assignment_error(assignment_requires_key_value()).key(),
            expand_bad_override().key(),
            expand_assignment_error(assignment_requires_key_value()).key(),
            expand_path_error(expected_int("x")).key(),
            expand_extra_path().key(),
            workdir_requires_path().key(),
            workspace_requires_target().key(),
            workspace_local_needs_cache().key(),
            workspace_unknown_target("NOPE").key(),
            unknown_workspace_source("COPY", "NOPE").key(),
            copy_requires_source().key(),
            copy_requires_destination().key(),
            copy_host_exclusion().key(),
            copy_git_requires_revision().key(),
            copy_git_requires_source().key(),
            copy_git_requires_destination().key(),
            symlink_requires_source().key(),
            symlink_requires_target().key(),
            mkdir_requires_path().key(),
            install_requires_source().key(),
            install_requires_destination().key(),
            set_executable_requires_path().key(),
            archive_requires_source().key(),
            archive_requires_destination().key(),
            unarchive_requires_archive().key(),
            unarchive_requires_destination().key(),
            unarchive_bad_max_bytes(invalid_byte_count("abc")).key(),
            export_unknown_func("NOPE").key(),
            export_type_qualified("LIB::T").key(),
            export_unknown_type("NOPE").key(),
            export_const_script_namespace("SCRIPT::N").key(),
            export_const_unknown_alias("$LIB::N", "LIB").key(),
            export_const_unknown("$N").key(),
            invalid_syntax("WRITE", "nothing", None).key(),
            unknown_command("NOPE", None).key(),
            let_capture_async().key(),
            let_capture_pipe_stdout().key(),
            nested_inherit_env().key(),
            tty_geometry_without_tty().key(),
            tty_with_stderr().key(),
            tty_wraps_non_run().key(),
            with_io_in_async().key(),
            copy_host_outside_remote().key(),
            int_boundary_overflow().key(),
            int_overflow(42).key(),
            write_requires_path().key(),
            append_requires_path().key(),
            append_line_requires_path().key(),
            remove_requires_path().key(),
            read_line_requires_variable().key(),
            read_line_requires_sigil("reply").key(),
            prompt_requires_variable().key(),
            prompt_requires_sigil("reply").key(),
            prompt_requires_message().key(),
            assert_contains_requires_value().key(),
            assert_contains_requires_needle().key(),
            exit_requires_code().key(),
            sleep_requires_duration().key(),
            sleep_takes_one().key(),
            invalid_numeric_token("x").key(),
            invalid_timeout_duration("x").key(),
            timeout_duration_out_of_range("x").key(),
            timeout_duration_not_positive("x").key(),
            invalid_byte_count("x").key(),
            byte_count_out_of_range("x").key(),
            byte_count_not_positive("x").key(),
            list_append_requires_list().key(),
            list_append_requires_sigil("x").key(),
            list_append_requires_item().key(),
            list_append_takes_two().key(),
            assert_equality_requires_value("ASSERT_EQ").key(),
            assert_equality_requires_expected("ASSERT_EQ").key(),
            assert_equality_hash_with_expected("ASSERT_EQ").key(),
            markdown_unclosed_fence(3).key(),
            markdown_metadata_unexpected_char(3, '%').key(),
            markdown_metadata_missing_colon(3, "k").key(),
            markdown_metadata_equals_syntax(3, "k").key(),
            markdown_metadata_unterminated_quote(3).key(),
            markdown_metadata_env_shape(3).key(),
            markdown_metadata_roots_unsupported(3, "v").key(),
            markdown_metadata_roots_duplicate(3).key(),
            markdown_metadata_expect_error_duplicate(3).key(),
            markdown_metadata_unknown_key(3, "k").key(),
            template_string_trailing_text("x").key(),
            template_string_unterminated("x").key(),
            template_block_trailing_text("x").key(),
            template_block_unterminated("x").key(),
            template_string_unterminated_escape().key(),
            template_map_key_invalid("x").key(),
            macro_input_modules_prefix_other("x").key(),
            macro_input_parse_failed("boom").key(),
            type_mismatch_at("$x", "INT", "STRING").key(),
            record_missing_field("$x", "b", "a, b").key(),
            record_unknown_field("$x", "c", "a, b").key(),
        ];
        let mut seen = std::collections::HashSet::new();
        for k in keys {
            assert!(seen.insert(k), "duplicate key {k}");
        }
    }

    #[test]
    fn markdown_template_macro_messages_match_canonical_wording() {
        assert_eq!(
            markdown_unclosed_fence(3).message(),
            "markdown:3: code fence is never closed"
        );
        assert_eq!(
            markdown_unclosed_fence(3).key(),
            super::KEY_DSL_MARKDOWN_UNCLOSED_FENCE
        );
        assert_eq!(
            markdown_metadata_unknown_key(3, "bogus").message(),
            "markdown:3: unknown fence metadata key `bogus` (supported: env, roots, expect_error, mock_remote)"
        );
        assert_eq!(
            markdown_metadata_roots_unsupported(3, "squashed").message(),
            "markdown:3: unsupported roots metadata `squashed` (only `unified` is defined)"
        );
        assert_eq!(
            markdown_metadata_env_shape(3).message(),
            "markdown:3: env metadata must be `env:KEY=VALUE`"
        );
        assert_eq!(
            template_string_unterminated("abc").message(),
            "unterminated string literal: \"abc\""
        );
        assert_eq!(
            template_string_trailing_text("abc").message(),
            "unexpected text after string literal: \"abc\""
        );
        assert_eq!(
            template_map_key_invalid("a b").message(),
            "invalid map literal key `a b`: use a bare name or any string spelling"
        );
        assert_eq!(
            template_string_unterminated_escape().message(),
            "unterminated escape in placeholder string literal"
        );
        assert_eq!(
            macro_input_modules_prefix_other("foo").message(),
            "modules: prefix holds module names, found `foo`"
        );
        assert_eq!(macro_input_parse_failed("boom").message(), "boom");
        assert_eq!(
            macro_input_parse_failed("boom").key(),
            super::KEY_DSL_MACRO_INPUT_PARSE_FAILED
        );
        assert_eq!(
            type_mismatch_at("$x", "INT", "STRING").message(),
            "$x: expected INT, got STRING"
        );
        assert_eq!(
            type_mismatch_at("$x", "INT", "STRING").key(),
            super::KEY_DSL_TYPE_MISMATCH
        );
        assert_eq!(
            record_missing_field("$x", "b", "a, b").message(),
            "$x: missing field 'b'; expected fields: a, b"
        );
        assert_eq!(
            record_unknown_field("$x", "c", "a, b").message(),
            "$x: unknown field 'c'; expected fields: a, b"
        );
    }

    #[test]
    fn validation_messages_are_command_lead() {
        let d = unknown_flag("WRITE", "--nope");
        assert_eq!(d.key(), super::KEY_DSL_VALIDATION_UNKNOWN_FLAG);
        assert_eq!(d.message(), "WRITE unknown flag `--nope`");
        let d = flag_missing_value("WRITE", "--path");
        assert_eq!(d.message(), "WRITE `--path` requires a value");
        let d = missing_argument("WRITE", "path");
        assert!(d.message().contains("requires argument `path`"));
        assert!(d.message().starts_with("WRITE"));
        let d = too_many_positionals("CMD", 1, 3);
        assert_eq!(
            d.message(),
            "CMD expects at most 1 positional arguments, got 3"
        );
        let d = arg_type_mismatch("CMD", "path", "3", expected_int("PATH"));
        assert_eq!(
            d.message(),
            "CMD argument `path` got \"3\": expected int, got \"PATH\""
        );
        assert_eq!(expected_int("3").message(), "expected int, got \"3\"");
        assert_eq!(expected_var("3").message(), "expected $var, got \"3\"");
        assert_eq!(
            expected_one_of(&["A", "B"], "x").message(),
            "expected one of A|B, got \"x\""
        );
        assert_eq!(
            expected_var_expression("f()").message(),
            "expected $var, got expression f()"
        );
        assert_eq!(
            assignment_requires_key_value().message(),
            "assignment requires KEY=value format"
        );
        assert_eq!(
            render_no_literal_form("HANDLE").message(),
            "value of type HANDLE has no DSL literal form"
        );
        assert_eq!(
            render_non_finite_float().message(),
            "non-finite FLOAT has no DSL literal form"
        );
    }

    #[test]
    fn env_expand_messages_keep_legacy_wording() {
        assert_eq!(
            env_requires_assignment().message(),
            "ENV requires KEY=value"
        );
        assert_eq!(env_bad_format().message(), "ENV requires KEY=value format");
        assert_eq!(
            expand_bad_override().message(),
            "EXPAND requires KEY=value format for overrides"
        );
        assert_eq!(
            expand_extra_path().message(),
            "EXPAND accepts at most one path"
        );
        assert_eq!(
            needs_value("ECHO").message(),
            "ECHO requires at least one argument"
        );
        assert_eq!(
            env_assignment_error(assignment_requires_key_value()).message(),
            "assignment requires KEY=value format"
        );
    }

    #[test]
    fn workspace_copy_messages_keep_legacy_wording() {
        assert_eq!(workdir_requires_path().message(), "WORKDIR requires a path");
        assert_eq!(
            workspace_requires_target().message(),
            "WORKSPACE requires a target"
        );
        assert_eq!(
            workspace_local_needs_cache().message(),
            "WORKSPACE --local requires CACHE"
        );
        assert_eq!(
            workspace_unknown_target("NOPE").message(),
            "unknown workspace target \"NOPE\""
        );
        assert_eq!(
            unknown_workspace_source("COPY", "NOPE").message(),
            "unknown workspace source \"NOPE\""
        );
        assert_eq!(copy_requires_source().message(), "COPY requires a source");
        assert_eq!(
            copy_requires_destination().message(),
            "COPY requires a destination"
        );
        assert_eq!(
            copy_host_exclusion().message(),
            "COPY --from-host and --to-host are mutually exclusive"
        );
        assert_eq!(
            copy_git_requires_revision().message(),
            "COPY_GIT requires a revision"
        );
        assert_eq!(
            copy_git_requires_source().message(),
            "COPY_GIT requires a source"
        );
        assert_eq!(
            copy_git_requires_destination().message(),
            "COPY_GIT requires a destination"
        );
        assert_eq!(
            symlink_requires_source().message(),
            "SYMLINK requires a source"
        );
        assert_eq!(
            symlink_requires_target().message(),
            "SYMLINK requires a target"
        );
    }

    #[test]
    fn fs_path_messages_keep_legacy_wording() {
        assert_eq!(mkdir_requires_path().message(), "MKDIR requires a path");
        assert_eq!(
            install_requires_source().message(),
            "INSTALL requires a source"
        );
        assert_eq!(
            install_requires_destination().message(),
            "INSTALL requires a destination"
        );
        assert_eq!(
            set_executable_requires_path().message(),
            "SET_EXECUTABLE requires a path"
        );
        assert_eq!(
            archive_requires_source().message(),
            "ARCHIVE requires a source"
        );
        assert_eq!(
            archive_requires_destination().message(),
            "ARCHIVE requires a destination"
        );
        assert_eq!(
            unarchive_requires_archive().message(),
            "UNARCHIVE requires an archive"
        );
        assert_eq!(
            unarchive_requires_destination().message(),
            "UNARCHIVE requires a destination"
        );
        assert_eq!(
            unarchive_bad_max_bytes(invalid_byte_count("abc")).message(),
            "UNARCHIVE --max-bytes"
        );
        assert_eq!(
            format!(
                "{:#}",
                anyhow::Error::new(unarchive_bad_max_bytes(invalid_byte_count("abc")))
            ),
            "UNARCHIVE --max-bytes: invalid byte count: abc"
        );
        assert_eq!(write_requires_path().message(), "WRITE requires a path");
        assert_eq!(append_requires_path().message(), "APPEND requires a path");
        assert_eq!(
            append_line_requires_path().message(),
            "APPEND_LINE requires a path"
        );
        assert_eq!(remove_requires_path().message(), "REMOVE requires a path");
    }

    #[test]
    fn export_messages() {
        assert_eq!(
            export_unknown_func("NOPE").message(),
            "EXPORT `NOPE` does not match any top-level FUNC or known module member"
        );
        assert_eq!(
            export_type_qualified("LIB::T").message(),
            "EXPORT TYPE `LIB::T` must be bare: qualified ALIAS::TYPE re-exports are not served; import the file and re-export the bare name"
        );
        assert_eq!(
            export_unknown_type("NOPE").message(),
            "EXPORT TYPE `NOPE` does not match any top-level TYPE"
        );
        assert_eq!(
            export_const_script_namespace("SCRIPT::N").message(),
            "EXPORT CONST `SCRIPT::N` must name a top-level CONST (`$NAME`) or `$ALIAS::NAME` for a visible import: `SCRIPT::` is not a CONST namespace"
        );
        assert_eq!(
            export_const_unknown_alias("$LIB::N", "LIB").message(),
            "EXPORT CONST `$LIB::N` names unknown import alias `LIB`: import a file as `LIB` to re-export its CONSTs"
        );
        assert_eq!(
            export_const_unknown("$N").message(),
            "EXPORT CONST `$N` does not match any top-level CONST (LET bindings are never exportable)"
        );
    }

    #[test]
    fn invalid_syntax_and_unknown_command_messages() {
        assert_eq!(
            invalid_syntax("WRITE", "nothing", None).message(),
            "WRITE got nothing"
        );
        assert_eq!(
            invalid_syntax("WRITE", "`x`", Some("use WRITE <path>.")).message(),
            "use WRITE <path>"
        );
        assert_eq!(
            unknown_command("NOPE", None).message(),
            "unknown command \"NOPE\""
        );
        assert_eq!(
            unknown_command("WRIT", Some("did you mean WRITE?.")).message(),
            "unknown command \"WRIT\"\ndid you mean WRITE?"
        );
    }

    #[test]
    fn structural_messages() {
        assert_eq!(
            let_capture_async().message(),
            "LET capture cannot run ASYNC/AWAIT/CANCEL inline; use LET $t: HANDLE<T> = ASYNC ... then LET $o: STRING = AWAIT $t"
        );
        assert_eq!(
            let_capture_pipe_stdout().message(),
            "LET capture cannot use WITH_IO [stdout=$var]; the capture sink owns stdout"
        );
        assert_eq!(
            nested_inherit_env().message(),
            "INHERIT_ENV cannot be nested inside other commands"
        );
        assert_eq!(
            tty_geometry_without_tty().message(),
            "WITH_IO [rows]/[cols] need [tty] on the same step: geometry without a terminal has nothing to size"
        );
        assert_eq!(
            tty_with_stderr().message(),
            "WITH_IO [tty] cannot bind stderr: the pty master carries stdout and stderr interleaved, so the two streams cannot demultiplex"
        );
        assert_eq!(
            tty_wraps_non_run().message(),
            "WITH_IO [tty] only wraps a RUN step: the pty master is one interleaved child stream, so terminal-unaware commands cannot run under it"
        );
        assert_eq!(
            with_io_in_async().message(),
            "WITH_IO cannot be placed inside ASYNC. Place WITH_IO outside ASYNC instead (e.g. WITH_IO [...] ASYNC RUN ...)"
        );
        assert_eq!(
            copy_host_outside_remote().message(),
            "COPY --from-host and --to-host are only valid inside a REMOTE block"
        );
        assert_eq!(
            int_boundary_overflow().message(),
            "integer overflow: 9223372036854775808 exceeds i64::MAX"
        );
        assert_eq!(
            int_overflow(42).message(),
            "integer overflow: 42 exceeds i64::MAX"
        );
    }

    #[test]
    fn read_line_prompt_messages_keep_legacy_shape() {
        assert_eq!(
            read_line_requires_variable().message(),
            "READ_LINE requires a variable"
        );
        assert_eq!(
            read_line_requires_sigil("reply").message(),
            "READ_LINE requires a $variable, found \"reply\""
        );
        assert_eq!(
            prompt_requires_variable().message(),
            "PROMPT requires a variable"
        );
        assert_eq!(
            prompt_requires_sigil("reply").message(),
            "PROMPT requires a $variable, found \"reply\""
        );
        assert_eq!(
            prompt_requires_message().message(),
            "PROMPT requires a message"
        );
    }

    #[test]
    fn assert_exit_sleep_list_append_messages() {
        assert_eq!(
            assert_contains_requires_value().message(),
            "ASSERT_CONTAINS requires a value"
        );
        assert_eq!(
            assert_contains_requires_needle().message(),
            "ASSERT_CONTAINS requires a needle"
        );
        assert_eq!(exit_requires_code().message(), "EXIT requires a code");
        assert_eq!(
            sleep_requires_duration().message(),
            "SLEEP requires a duration (e.g. SLEEP 500ms)"
        );
        assert_eq!(
            sleep_takes_one().message(),
            "SLEEP takes exactly one duration argument"
        );
        assert_eq!(
            invalid_numeric_token("1 2 3").message(),
            "invalid numeric token: 1 2 3"
        );
        assert_eq!(
            invalid_timeout_duration("abc").message(),
            "invalid TIMEOUT duration: abc"
        );
        assert_eq!(
            timeout_duration_out_of_range("99999999999999999999h").message(),
            "TIMEOUT duration out of range: 99999999999999999999h"
        );
        assert_eq!(
            timeout_duration_not_positive("0s").message(),
            "TIMEOUT duration must be positive, got: 0s"
        );
        assert_eq!(
            invalid_byte_count("abc").message(),
            "invalid byte count: abc"
        );
        assert_eq!(
            byte_count_out_of_range("99999999999999999999GB").message(),
            "byte count out of range: 99999999999999999999GB"
        );
        assert_eq!(
            byte_count_not_positive("0").message(),
            "byte count must be positive, got: 0"
        );
        assert_eq!(
            list_append_requires_list().message(),
            "LIST_APPEND requires a LIST variable (e.g. LIST_APPEND $items $x)"
        );
        assert_eq!(
            list_append_requires_sigil("x").message(),
            "LIST_APPEND requires a $variable, found \"x\""
        );
        assert_eq!(
            list_append_requires_item().message(),
            "LIST_APPEND requires an item to append (e.g. LIST_APPEND $items $x)"
        );
        assert_eq!(
            list_append_takes_two().message(),
            "LIST_APPEND takes exactly two arguments: LIST_APPEND $list <item>"
        );
    }

    #[test]
    fn assert_equality_messages() {
        assert_eq!(
            assert_equality_requires_value("ASSERT_EQ").message(),
            "ASSERT_EQ requires a value"
        );
        assert_eq!(
            assert_equality_requires_value("ASSERT_NE").message(),
            "ASSERT_NE requires a value"
        );
        assert_eq!(
            assert_equality_requires_expected("ASSERT_EQ").message(),
            "ASSERT_EQ requires an expected value"
        );
        assert_eq!(
            assert_equality_hash_with_expected("ASSERT_NE").message(),
            "ASSERT_NE --hash cannot be combined with an expected value"
        );
    }

    #[test]
    fn arg_mismatch_inlines_reason_verbatim() {
        // Parse errors render only the outer message, so the reason
        // rides inline (never as a chained source): the actionable
        // text stays visible in `parse_err` snapshots.
        let d = arg_type_mismatch("CMD", "path", "3", expected_int("PATH"));
        assert_eq!(
            d.message(),
            "CMD argument `path` got \"3\": expected int, got \"PATH\""
        );
        assert_eq!(
            d.fields().get("reason").map(String::as_str),
            Some("expected int, got \"PATH\"")
        );
    }
}
