//! DSL typing diagnostics, owned by `oxdock-core`.
//!
//! One constructor per diagnostic at the owning function (`typing.rs`
//! resolution and `collect_type_aliases`). Stable `dsl.*` keys,
//! structured fields, and whole-sentence templates. Call sites pass
//! decoded values, never `format!` strings; joining and quoting live
//! here.

use oxdock_diagnostics::Diagnostic;
use oxdock_parser::template::bare_sigil_error;
use oxdock_parser::{
    ANY_TYPE_NAME, BOOL_TYPE_NAME, Expr, FLOAT_TYPE_NAME, Field, HANDLE_TYPE_NAME, INT_TYPE_NAME,
    KEYWORD_APPEND, KEYWORD_APPEND_LINE, KEYWORD_ARCHIVE, KEYWORD_ASSERT_CONTAINS, KEYWORD_ASYNC,
    KEYWORD_AWAIT, KEYWORD_BREAK, KEYWORD_CANCEL, KEYWORD_CONST, KEYWORD_CONTINUE, KEYWORD_COPY,
    KEYWORD_COPY_GIT, KEYWORD_ENV, KEYWORD_EXIT, KEYWORD_EXPAND, KEYWORD_EXPORT, KEYWORD_FOR,
    KEYWORD_FUNC, KEYWORD_IMPORT, KEYWORD_INHERIT_ENV, KEYWORD_INSTALL, KEYWORD_ISOLATED,
    KEYWORD_LET, KEYWORD_LIST_APPEND, KEYWORD_LS, KEYWORD_MKDIR, KEYWORD_PROMPT, KEYWORD_READ,
    KEYWORD_READ_LINE, KEYWORD_REMOTE, KEYWORD_REMOVE, KEYWORD_RETURN, KEYWORD_RUN,
    KEYWORD_SET_EXECUTABLE, KEYWORD_SLEEP, KEYWORD_SWITCH, KEYWORD_SYMLINK, KEYWORD_TIMEOUT,
    KEYWORD_TYPE, KEYWORD_UNARCHIVE, KEYWORD_WITH_IO, KEYWORD_WORKDIR, KEYWORD_WRITE,
    LIST_TYPE_NAME, MAP_TYPE_NAME, MODULE_SEPARATOR, PERMIT_TYPE_NAME, PIPE_TYPE_NAME, ParseError,
    SEMAPHORE_TYPE_NAME, STRING_TYPE_NAME, Spelled, TypeTag, VOID_TYPE_NAME, render_structural,
};

use super::function_names::{
    FUNC_BASE64_DECODE, FUNC_BASE64_ENCODE, FUNC_BOOL, FUNC_CONTAINS, FUNC_FLOAT,
    FUNC_FORMAT_BYTE_COUNT, FUNC_FORMAT_DURATION, FUNC_GLOB, FUNC_HAS_KEY, FUNC_INT, FUNC_IS_EXEC,
    FUNC_IS_TERMINAL, FUNC_LEN, FUNC_LOAD_JSON, FUNC_LOAD_TOML, FUNC_MAP_SET, FUNC_MERGE_MAPS,
    FUNC_PARSE_ARGS, FUNC_PARSE_BYTE_COUNT, FUNC_PARSE_DURATION, FUNC_PARSE_FLAGS, FUNC_PARSE_JSON,
    FUNC_PARSE_POSITIONALS, FUNC_PARSE_TOML, FUNC_PATH_BASE, FUNC_PATH_REL, FUNC_PATH_TYPE,
    FUNC_PATH_WRITABLE, FUNC_SEMAPHORE_NEW, FUNC_SHELL_SPLIT_ARGS, FUNC_TO_JSON,
};
use super::type_binder::DefSite;

/// Structured field keys. Single spelling for the whole module:
/// constructors reference these, never literals, so a field rename is
/// one edit. Covers every field name in the constructors.
const FIELD_ACTUAL: &str = "actual";
const FIELD_ALIAS: &str = "alias";
const FIELD_ALIASES: &str = "aliases";
const FIELD_ALLOWED: &str = "allowed";
const FIELD_ARGV: &str = "argv";
const FIELD_BASE: &str = "base";
const FIELD_BINDING: &str = "binding";
const FIELD_BUDGET: &str = "budget";
const FIELD_CAP: &str = "cap";
const FIELD_CHAIN: &str = "chain";
const FIELD_CHILD: &str = "child";
pub(crate) const FIELD_CODE: &str = "code";
const FIELD_COL: &str = "col";
const FIELD_COMMAND: &str = "command";
const FIELD_COMPUTED: &str = "computed";
const FIELD_COUNT: &str = "count";
const FIELD_CTX: &str = "ctx";
const FIELD_DECLARES: &str = "declares";
const FIELD_DETAIL: &str = "detail";
const FIELD_DISPLAY: &str = "display";
const FIELD_DST: &str = "dst";
const FIELD_EMITTED: &str = "emitted";
const FIELD_ENTRY: &str = "entry";
const FIELD_ENV: &str = "env";
const FIELD_EXISTING: &str = "existing";
const FIELD_EXPECTED: &str = "expected";
const FIELD_EXPR: &str = "expr";
const FIELD_FIELD: &str = "field";
const FIELD_FLAG: &str = "flag";
const FIELD_FLOW: &str = "flow";
const FIELD_FOUND: &str = "found";
const FIELD_FROM: &str = "from";
const FIELD_FUNC: &str = "func";
const FIELD_FUNCTION: &str = "function";
const FIELD_GOT: &str = "got";
const FIELD_HAY: &str = "hay";
const FIELD_HEAD: &str = "head";
const FIELD_HINT: &str = "hint";
const FIELD_INDEX: &str = "index";
const FIELD_INPUT: &str = "input";
const FIELD_KEY: &str = "key";
const FIELD_KEYWORD: &str = "keyword";
const FIELD_KIND: &str = "kind";
const FIELD_KNOWN: &str = "known";
const FIELD_LABEL: &str = "label";
const FIELD_LEFT: &str = "left";
const FIELD_LINE: &str = "line";
const FIELD_LIST: &str = "list";
const FIELD_LOCK: &str = "lock";
const FIELD_MAX: &str = "max";
const FIELD_MESSAGE: &str = "message";
const FIELD_MIN: &str = "min";
const FIELD_MODULE: &str = "module";
const FIELD_NAME: &str = "name";
const FIELD_NEEDLE: &str = "needle";
const FIELD_NOUN: &str = "noun";
const FIELD_OFFENDER: &str = "offender";
const FIELD_OUT: &str = "out";
const FIELD_OWNER: &str = "owner";
const FIELD_PARAM: &str = "param";
const FIELD_PART: &str = "part";
const FIELD_PATH: &str = "path";
const FIELD_PATTERN: &str = "pattern";
const FIELD_POS: &str = "pos";
const FIELD_PREFIX: &str = "prefix";
const FIELD_RAW: &str = "raw";
const FIELD_REASON: &str = "reason";
const FIELD_REL: &str = "rel";
const FIELD_REV: &str = "rev";
const FIELD_RIGHT: &str = "right";
const FIELD_SCHEMAS: &str = "schemas";
const FIELD_SCOPE: &str = "scope";
const FIELD_SHA: &str = "sha";
const FIELD_SNAPSHOT: &str = "snapshot";
const FIELD_SPELLING: &str = "spelling";
const FIELD_SRC: &str = "src";
const FIELD_STATUS: &str = "status";
const FIELD_STEP: &str = "step";
const FIELD_STREAM: &str = "stream";
const FIELD_SUGGESTION: &str = "suggestion";
const FIELD_TARGET: &str = "target";
const FIELD_TASK: &str = "task";
const FIELD_TO: &str = "to";
const FIELD_TOOL: &str = "tool";
const FIELD_TYPE: &str = "type";
const FIELD_TYPES: &str = "types";
const FIELD_UNIT: &str = "unit";
const FIELD_VALUE: &str = "value";
const FIELD_VAR: &str = "var";
const FIELD_VERB: &str = "verb";
const FIELD_WHAT: &str = "what";
const FIELD_YIELD: &str = "yield";

/// Stable key for the pipeline `EXIT` request diagnostic. Single
/// spelling: the ctor and the code predicate reference this, never
/// literals, so a key rename is one edit.
pub const KEY_EVAL_EXIT_REQUESTED: &str = "dsl.eval.exit_requested";

/// Stable key for the text-pump downstream-closed stop signal.
/// Single spelling: the ctor and the pump-loop guards reference
/// this, never literals, so a key rename is one edit.
pub const KEY_STD_PUMP_DOWNSTREAM_CLOSED: &str = "dsl.std.pump_downstream_closed";

/// Stable key for closure-table divergence. Single spelling for
/// every `eval_closure_missing_*` ctor and test assertion.
pub const KEY_EVAL_CLOSURE_MISSING: &str = "dsl.eval.closure_missing";

/// Stable key for `ASYNC` cancellation. Single spelling for the
/// ctor and test assertions.
pub const KEY_EVAL_ASYNC_CANCELLED: &str = "dsl.eval.async_cancelled";

/// Stable key for `ASYNC` thread panic. Single spelling for the
/// ctor and test assertions.
pub const KEY_EVAL_ASYNC_THREAD_PANICKED: &str = "dsl.eval.async_thread_panicked";

/// Stable key for invalid template keys. Single spelling for the
/// ctor and test assertions.
pub const KEY_EVAL_TEMPLATE_INVALID_KEY: &str = "dsl.eval.template_invalid_key";

/// Full-chain text for inlining wrappers. Single owner for the
/// `{anyhow:#}`-equivalent flattening, single-owned in
/// `oxdock-diagnostics` (see `flatten_chain` there). Re-exported here
/// so the ~40 in-module call sites keep working without restating
/// the walk.
pub use oxdock_diagnostics::flatten_chain;

pub const KEY_DSL_MAP_DUPLICATE_FIELD: &str = "dsl.map.duplicate_field";

/// Duplicate field name inside one MAP spelling.
pub fn map_duplicate_field(field: &str) -> Diagnostic {
    let message = format!("duplicate field `{field}` in `{MAP_TYPE_NAME}` spelling");
    Diagnostic::new(
        KEY_DSL_MAP_DUPLICATE_FIELD,
        message,
        Diagnostic::make_fields(&[(FIELD_FIELD, field)]),
    )
}

pub const KEY_DSL_ALIAS_SELF: &str = "dsl.alias.self";

/// Alias duplicates its own field name.
pub fn alias_self(field: &str, alias: &str) -> Diagnostic {
    let message = format!("alias `{alias}` duplicates its own field `{field}`");
    Diagnostic::new(
        KEY_DSL_ALIAS_SELF,
        message,
        Diagnostic::make_fields(&[(FIELD_FIELD, field), (FIELD_ALIAS, alias)]),
    )
}

pub const KEY_DSL_ALIAS_CLASH: &str = "dsl.alias.clash";

/// Alias clashes with another field or alias. Takes the alias, the
/// field that declares it, and the owner it clashes with.
pub fn alias_clash(alias: &str, field: &str, owner: &str) -> Diagnostic {
    let message = format!("alias `{alias}` for field `{field}` clashes with `{owner}`");
    Diagnostic::new(
        KEY_DSL_ALIAS_CLASH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_ALIAS, alias),
            (FIELD_FIELD, field),
            (FIELD_OWNER, owner),
        ]),
    )
}

pub const KEY_DSL_TYPING_MAX_DEPTH: &str = "dsl.typing.max_depth";

/// Generic nesting deeper than the cap, resolving a bare name.
pub fn typing_max_depth(max: usize, name: &str) -> Diagnostic {
    let message = format!("type spelling exceeds maximum generic depth of {max}: `{name}`");
    Diagnostic::new(
        KEY_DSL_TYPING_MAX_DEPTH,
        message,
        Diagnostic::make_fields(&[(FIELD_MAX, &max.to_string()), (FIELD_SPELLING, name)]),
    )
}

/// Generic nesting deeper than the cap, building a parsed spelling.
/// Same key as [`typing_max_depth`]: one rule, two entry shapes. The
/// `Debug` rendering lives here so call sites pass the parsed value.
pub fn typing_max_depth_spelled(max: usize, spelled: &Spelled) -> Diagnostic {
    let rendered = format!("{spelled:?}");
    let message = format!("type spelling exceeds maximum generic depth of {max}: `{rendered}`");
    Diagnostic::new(
        KEY_DSL_TYPING_MAX_DEPTH,
        message,
        Diagnostic::make_fields(&[(FIELD_MAX, &max.to_string()), (FIELD_SPELLING, &rendered)]),
    )
}

pub const KEY_DSL_TYPING_BARE_MAP: &str = "dsl.typing.bare_map";

/// Bare `MAP` without arguments.
pub fn typing_bare_map() -> Diagnostic {
    let message = format!(
        "bare `{MAP_TYPE_NAME}` is not a declaration type: write a shape (`{MAP_TYPE_NAME}<name: {KEYWORD_TYPE}, ...>`) or `{MAP_TYPE_NAME}<{ANY_TYPE_NAME}>` for maps with unknown keys"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_BARE_MAP,
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, MAP_TYPE_NAME)]),
    )
}

pub const KEY_DSL_TYPING_BARE_LIST: &str = "dsl.typing.bare_list";

/// Bare `LIST` without arguments.
pub fn typing_bare_list() -> Diagnostic {
    let message = format!(
        "bare `{LIST_TYPE_NAME}` is not a declaration type: write a shape (`{LIST_TYPE_NAME}<{KEYWORD_TYPE}>`) or `{LIST_TYPE_NAME}<{ANY_TYPE_NAME}>` for lists with unknown elements"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_BARE_LIST,
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, LIST_TYPE_NAME)]),
    )
}

pub const KEY_DSL_TYPING_BARE_HANDLE: &str = "dsl.typing.bare_handle";

/// Bare `HANDLE` without arguments.
pub fn typing_bare_handle() -> Diagnostic {
    let message = format!(
        "bare `{HANDLE_TYPE_NAME}` is not a declaration type: write `{HANDLE_TYPE_NAME}<T>` for a known payload or `{HANDLE_TYPE_NAME}<{ANY_TYPE_NAME}>` for an unknown one"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_BARE_HANDLE,
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, HANDLE_TYPE_NAME)]),
    )
}

pub const KEY_DSL_ALIAS_CYCLE: &str = "dsl.alias.cycle";

/// Alias resolution cycle. Takes the resolution chain including the
/// repeated name; joining lives here.
pub fn alias_cycle(chain: &[String]) -> Diagnostic {
    let joined = chain.join(" -> ");
    let message = format!("type alias cycle: {joined}");
    Diagnostic::new(
        KEY_DSL_ALIAS_CYCLE,
        message,
        Diagnostic::make_fields(&[(FIELD_CHAIN, &joined)]),
    )
}

pub const KEY_DSL_TYPING_UNKNOWN: &str = "dsl.typing.unknown";

/// Unknown type name. Takes the name plus the directory listings;
/// joining lives here so call sites pass slices.
pub fn typing_unknown(
    name: &str,
    types: &[String],
    schemas: &[String],
    aliases: &[String],
) -> Diagnostic {
    let types = types.join(", ");
    let schemas = schemas.join(", ");
    let aliases = aliases.join(", ");
    let message = format!(
        "unknown type `{name}`; known types: {types} and schemas: {schemas} and aliases: {aliases}"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_UNKNOWN,
        message,
        Diagnostic::make_fields(&[
            (FIELD_NAME, name),
            (FIELD_TYPES, &types),
            (FIELD_SCHEMAS, &schemas),
            (FIELD_ALIASES, &aliases),
        ]),
    )
}

pub const KEY_DSL_TYPING_UNREGISTERED: &str = "dsl.typing.unregistered";

/// Declaration names a custom type nobody registered. Takes the
/// use site, the name, and the known-type directory; joining lives
/// here so call sites pass the slice.
pub fn typing_unregistered(what: &str, name: &str, types: &[String]) -> Diagnostic {
    let known = types.join(", ");
    let message = format!("{what} declares unregistered type '{name}'; known types: {known}");
    Diagnostic::new(
        KEY_DSL_TYPING_UNREGISTERED,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, what), (FIELD_NAME, name), (FIELD_TYPES, &known)]),
    )
}

pub const KEY_DSL_TYPING_VOID_POSITION: &str = "dsl.typing.void_position";

/// `VOID` outside a return annotation. Takes the use site; the rule
/// (bare `VOID` is a return type, or a `HANDLE` payload) is fixed
/// wording.
pub fn typing_void_position(what: &str) -> Diagnostic {
    let message = format!(
        "{what} declares {VOID_TYPE_NAME} outside a return annotation: {VOID_TYPE_NAME} is only a return type (or {HANDLE_TYPE_NAME}<{VOID_TYPE_NAME}> payload)"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_VOID_POSITION,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, what)]),
    )
}

pub const KEY_DSL_CHECK_UNKNOWN_OPTION: &str = "dsl.check.unknown_option";

/// Unknown options-map key. Takes the function name, the offending
/// key, and the declared option names; joining lives here so call
/// sites pass slices. Owned by `check_options` in `typing.rs`.
pub fn check_unknown_option(func: &str, key: &str, known: &[&str]) -> Diagnostic {
    let expected = known.join(", ");
    let message = format!("{func}() unknown option '{key}' (expected: {expected})");
    Diagnostic::new(
        KEY_DSL_CHECK_UNKNOWN_OPTION,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_KEY, key),
            (FIELD_EXPECTED, &expected),
        ]),
    )
}

pub const KEY_DSL_CHECK_OPTION_VALUE: &str = "dsl.check.option_value";

/// Options-map value failing its declared shape. Takes the
/// underlying shape failure verbatim: its path prefix already names
/// func, key, expected, and actual, so no wrapper is added.
/// Owned by `check_options` in `typing.rs`.
pub fn check_option_value(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    Diagnostic::new(
        KEY_DSL_CHECK_OPTION_VALUE,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_TYPING_NO_ARGS: &str = "dsl.typing.no_args";

/// Type arguments on a head that takes none.
pub fn typing_no_args(name: &str) -> Diagnostic {
    let message = format!("`{name}` takes no type arguments");
    Diagnostic::new(
        KEY_DSL_TYPING_NO_ARGS,
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, name)]),
    )
}

pub const KEY_DSL_TYPING_HANDLE_ARITY: &str = "dsl.typing.handle_arity";

/// `HANDLE` with anything but one bare argument.
pub fn typing_handle_arity() -> Diagnostic {
    let message = format!("`{HANDLE_TYPE_NAME}` takes exactly one bare type argument");
    Diagnostic::new(
        KEY_DSL_TYPING_HANDLE_ARITY,
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, HANDLE_TYPE_NAME)]),
    )
}

pub const KEY_DSL_TYPING_LIST_ARITY: &str = "dsl.typing.list_arity";

/// `LIST` with anything but one bare argument.
pub fn typing_list_arity() -> Diagnostic {
    let message = format!("`{LIST_TYPE_NAME}` takes exactly one bare type argument");
    Diagnostic::new(
        KEY_DSL_TYPING_LIST_ARITY,
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, LIST_TYPE_NAME)]),
    )
}

pub const KEY_DSL_TYPING_MAP_BARE: &str = "dsl.typing.map_bare";

/// Bare argument where `MAP` requires `name: TYPE`. Takes the head
/// name for the trailing clause.
pub fn typing_map_bare(head: &str) -> Diagnostic {
    let message = format!(
        "`{MAP_TYPE_NAME}` fields require `name: {KEYWORD_TYPE}`; `{head}` takes no bare arguments"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_MAP_BARE,
        message,
        Diagnostic::make_fields(&[(FIELD_HEAD, head)]),
    )
}

pub const KEY_DSL_TYPING_DEFAULT_MISMATCH: &str = "dsl.typing.default_mismatch";

/// Default literal that does not check against its field type. Takes
/// the field name and the rendered expected type.
pub fn typing_default_mismatch(field: &str, expected: &str) -> Diagnostic {
    let message = format!("default for field `{field}` does not match {expected}");
    Diagnostic::new(
        KEY_DSL_TYPING_DEFAULT_MISMATCH,
        message,
        Diagnostic::make_fields(&[(FIELD_FIELD, field), (FIELD_EXPECTED, expected)]),
    )
}

pub const KEY_DSL_TYPING_EMPTY_UNION: &str = "dsl.typing.empty_union";

/// Union with no member shapes.
pub fn typing_empty_union() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_TYPING_EMPTY_UNION,
        "empty union: no member shapes to admit".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_ALIAS_ALREADY_DEFINED: &str = "dsl.alias.already_defined";

/// Alias name already defined as an alias.
pub fn alias_already_defined(name: &str) -> Diagnostic {
    let message = format!("type alias `{name}` is already defined");
    Diagnostic::new(
        KEY_DSL_ALIAS_ALREADY_DEFINED,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_ALIAS_BUILTIN_COLLISION: &str = "dsl.alias.builtin_collision";

/// Alias name collides with a builtin type.
pub fn alias_builtin_collision(name: &str) -> Diagnostic {
    let message = format!("type alias `{name}` collides with a builtin type");
    Diagnostic::new(
        KEY_DSL_ALIAS_BUILTIN_COLLISION,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_ALIAS_HOST_COLLISION: &str = "dsl.alias.host_collision";

/// Alias name collides with a registered host type.
pub fn alias_host_collision(name: &str) -> Diagnostic {
    let message = format!("type alias `{name}` collides with registered host type `{name}`");
    Diagnostic::new(
        KEY_DSL_ALIAS_HOST_COLLISION,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_ALIAS_SCHEMA_COLLISION: &str = "dsl.alias.schema_collision";

/// Alias name collides with a registered record schema.
pub fn alias_schema_collision(name: &str) -> Diagnostic {
    let message = format!("type alias `{name}` collides with registered record schema `{name}`");
    Diagnostic::new(
        KEY_DSL_ALIAS_SCHEMA_COLLISION,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_ALIAS_FUNC_COLLISION: &str = "dsl.alias.func_collision";

/// Alias name collides with a top-level function.
pub fn alias_func_collision(name: &str) -> Diagnostic {
    let message = format!("type alias `{name}` collides with function `{name}`");
    Diagnostic::new(
        KEY_DSL_ALIAS_FUNC_COLLISION,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_TYPING_AMBIGUOUS: &str = "dsl.typing.ambiguous";

/// Ambiguous qualified type across overlapping imports: the same
/// `ALIAS::NAME` names distinct shapes from multiple files whose
/// guards overlap, so no single tag can be chosen. Distinct from
/// `alias_cycle`: this is an import ambiguity, never a recursion.
pub fn typing_ambiguous(alias: &str, base: &str) -> Diagnostic {
    let qualified = format!("{alias}::{base}");
    let message = format!(
        "type `{qualified}` is ambiguous: alias `{alias}` imports distinct types for `{base}` from multiple files with overlapping guards"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_AMBIGUOUS,
        message,
        Diagnostic::make_fields(&[
            (FIELD_NAME, &qualified),
            (FIELD_ALIAS, alias),
            (FIELD_BASE, base),
        ]),
    )
}

/// Colliding bare harvests across distinct sources: the same bare
/// `NAME` is harvested from different defining files or host modules,
/// so the closure-global bare namespace cannot pick one. Same source
/// harvested twice stays idempotent and never reaches here.
pub fn typing_harvest_collision(name: &str, existing: &str, target: &str) -> Diagnostic {
    let message = format!(
        "type `{name}` is ambiguous: bare harvest `{name}` collides: already defined from `{existing}`, new source `{target}`"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_AMBIGUOUS,
        message,
        Diagnostic::make_fields(&[
            (FIELD_NAME, name),
            (FIELD_EXISTING, existing),
            (FIELD_TARGET, target),
        ]),
    )
}

/// Last `n` chars of `s` on a char boundary. Error messages carry
/// tails, never whole buffers. Single owner: the MCP call-failure
/// template below is the only user.
pub fn tail_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    s.chars()
        .rev()
        .take(n)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

pub const KEY_DSL_MCP_EXPORT_TYPE_UNKNOWN: &str = "dsl.mcp.export_type_unknown";

/// MCP init `EXPORT TYPE` naming neither a local `TYPE` nor an
/// imported file's export. Takes the exported name; quoting lives
/// here.
pub fn mcp_export_type_unknown(name: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_EXPORT} {KEYWORD_TYPE} `{name}` matches no local {KEYWORD_TYPE} and no imported file exports it"
    );
    Diagnostic::new(
        KEY_DSL_MCP_EXPORT_TYPE_UNKNOWN,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_MCP_BREAK_OUTSIDE_LOOP: &str = "dsl.mcp.break_outside_loop";

/// MCP linear init hit `BREAK` outside any loop. Takes the 1-based
/// step number, matching the core runtime `step N` convention.
pub fn mcp_break_outside_loop(step: usize) -> Diagnostic {
    let message = format!("step {step}: {KEYWORD_BREAK} outside loop");
    Diagnostic::new(
        KEY_DSL_MCP_BREAK_OUTSIDE_LOOP,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string())]),
    )
}

pub const KEY_DSL_MCP_CONTINUE_OUTSIDE_LOOP: &str = "dsl.mcp.continue_outside_loop";

/// MCP linear init hit `CONTINUE` outside any loop.
pub fn mcp_continue_outside_loop(step: usize) -> Diagnostic {
    let message = format!("step {step}: {KEYWORD_CONTINUE} outside loop");
    Diagnostic::new(
        KEY_DSL_MCP_CONTINUE_OUTSIDE_LOOP,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string())]),
    )
}

pub const KEY_DSL_MCP_RETURN_OUTSIDE_FUNCTION: &str = "dsl.mcp.return_outside_function";

/// MCP linear init hit `RETURN` outside any function, task, or block.
pub fn mcp_return_outside_function(step: usize) -> Diagnostic {
    let message = format!(
        "step {step}: {KEYWORD_RETURN} outside function, {KEYWORD_ASYNC} task, or {KEYWORD_LET} block"
    );
    Diagnostic::new(
        KEY_DSL_MCP_RETURN_OUTSIDE_FUNCTION,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string())]),
    )
}

pub const KEY_DSL_MCP_UNKNOWN_TOOL: &str = "dsl.mcp.unknown_tool";

/// MCP dispatch naming no exported tool. Takes the base name.
pub fn mcp_unknown_tool(base: &str) -> Diagnostic {
    let message = format!("unknown MCP tool `{base}`");
    Diagnostic::new(
        KEY_DSL_MCP_UNKNOWN_TOOL,
        message,
        Diagnostic::make_fields(&[(FIELD_TOOL, base)]),
    )
}

pub const KEY_DSL_MCP_CALL_FAILED: &str = "dsl.mcp.call_failed";

/// MCP tool call failure with drained capture tails. Takes the
/// underlying failure plus the drained stdout/stderr tails; section
/// headers and the 4096-char tail bound live here so call sites pass
/// structured data only. The tails ride the message (human
/// diagnosis), the structured field carries the reason chain.
pub fn mcp_call_failed(reason: &Diagnostic, stdout: &str, stderr: &str) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let mut message = reason_text.clone();
    if !stdout.is_empty() {
        message.push_str("\n--- captured stdout ---\n");
        message.push_str(&tail_chars(stdout, 4096));
    }
    if !stderr.is_empty() {
        message.push_str("\n--- captured stderr ---\n");
        message.push_str(&tail_chars(stderr, 4096));
    }
    Diagnostic::new(
        KEY_DSL_MCP_CALL_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_IMPORT_CYCLE: &str = "dsl.import.cycle";

/// IMPORT cycle through already-loading files. Takes the resolution
/// chain including the repeated key; joining lives here.
pub fn import_cycle(chain: &[String]) -> Diagnostic {
    let joined = chain.join(" -> ");
    let message = format!("{KEYWORD_IMPORT} cycle detected: {joined}");
    Diagnostic::new(
        KEY_DSL_IMPORT_CYCLE,
        message,
        Diagnostic::make_fields(&[(FIELD_CHAIN, &joined)]),
    )
}

pub const KEY_DSL_IMPORT_DEPTH_LIMIT: &str = "dsl.import.depth_limit";

/// IMPORT nesting deeper than the cap. Takes the cap and the path
/// that exceeded it.
pub fn import_depth_limit(max: usize, path: &str) -> Diagnostic {
    let message = format!("{KEYWORD_IMPORT} depth limit exceeded ({max}): `{path}`");
    Diagnostic::new(
        KEY_DSL_IMPORT_DEPTH_LIMIT,
        message,
        Diagnostic::make_fields(&[(FIELD_MAX, &max.to_string()), (FIELD_PATH, path)]),
    )
}

pub const KEY_DSL_IMPORT_NOT_FOUND: &str = "dsl.import.not_found";

/// IMPORT naming a file that does not exist at run start.
pub fn import_not_found(path: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_IMPORT} `{path}` not found: the file must exist when the run starts (generated imports are not supported)"
    );
    Diagnostic::new(
        KEY_DSL_IMPORT_NOT_FOUND,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path)]),
    )
}

pub const KEY_DSL_IMPORT_CANNOT_RESOLVE: &str = "dsl.import.cannot_resolve";

/// IMPORT path that cannot be resolved. Takes the underlying
/// failure; `{reason:#}` formatting lives here so call sites stay
/// `format!`-free.
pub fn import_cannot_resolve(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{KEYWORD_IMPORT} `{path}` cannot be resolved: {reason_text}");
    Diagnostic::new(
        KEY_DSL_IMPORT_CANNOT_RESOLVE,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_IMPORT_CANNOT_READ: &str = "dsl.import.cannot_read";

/// IMPORT file that cannot be read.
pub fn import_cannot_read(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{KEYWORD_IMPORT} `{path}` cannot be read: {reason_text}");
    Diagnostic::new(
        KEY_DSL_IMPORT_CANNOT_READ,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_IMPORT_BAD_UTF8: &str = "dsl.import.bad_utf8";

/// IMPORT file that is not valid UTF-8. Takes the decoding failure
/// directly: `Utf8Error` is a leaf, so `{reason}` matches the retired
/// anyhow-chain bytes exactly.
pub fn import_bad_utf8(path: &str, reason: &std::str::Utf8Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("{KEYWORD_IMPORT} `{path}` is not valid UTF-8: {reason_text}");
    Diagnostic::new(
        KEY_DSL_IMPORT_BAD_UTF8,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_IMPORT_PARSE_FAILED: &str = "dsl.import.parse_failed";

/// IMPORT file that fails to parse. Takes the parser failure
/// directly: `ParseError` carries no `source` chain, so `{reason}`
/// matches the retired anyhow-chain bytes exactly.
pub fn import_parse_failed(path: &str, reason: &ParseError) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("{KEYWORD_IMPORT} `{path}` failed to parse: {reason_text}");
    Diagnostic::new(
        KEY_DSL_IMPORT_PARSE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_ENGINE_PARSE_FAILED: &str = "dsl.engine.parse_failed";

/// Engine entry-point parse failure. Takes the parser failure
/// directly (same typed-source shape as `import_parse_failed`):
/// a keyed diagnostic built by the parser
/// (`ParseError::from_diagnostic`) is reclaimed verbatim so its
/// key/span/fields survive; otherwise the full parser text rides
/// inline under `dsl.engine.parse_failed`.
pub fn engine_parse_failed(reason: &ParseError) -> Diagnostic {
    if let Some(inner) = reason.diagnostic() {
        return inner.clone();
    }
    let reason_text = format!("{reason}");
    Diagnostic::new(
        KEY_DSL_ENGINE_PARSE_FAILED,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_IMPORT_MISSING_EXPORT: &str = "dsl.import.missing_export";

/// IMPORT file not exporting a name. Takes the export kind
/// (`FUNC`/`TYPE`/`CONST`); the template owns the kind word (`FUNC`
/// exports read bare, others spell their kind).
pub fn import_missing_export(path: &str, kind: &str, name: &str) -> Diagnostic {
    let what = if kind == KEYWORD_FUNC {
        String::new()
    } else {
        format!("{kind} ")
    };
    let message = format!("{KEYWORD_IMPORT} `{path}` does not export {what}`{name}`");
    Diagnostic::new(
        KEY_DSL_IMPORT_MISSING_EXPORT,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_KIND, kind), (FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_IMPORT_UNKNOWN_MEMBER: &str = "dsl.import.unknown_member";

/// IMPORT file with no such member. Takes the noun as rendered
/// (`function`/`TYPE`/`CONST`).
pub fn import_unknown_member(path: &str, noun: &str, name: &str) -> Diagnostic {
    let message = format!("{KEYWORD_IMPORT} `{path}` has no such {noun} `{name}`");
    Diagnostic::new(
        KEY_DSL_IMPORT_UNKNOWN_MEMBER,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_NOUN, noun), (FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_IMPORT_UNKNOWN_TYPE: &str = "dsl.import.unknown_type";

/// IMPORT file with no such `TYPE`. Takes the optional resolution
/// failure; chained and bare are the same failure mode. By value:
/// every caller passes a `resolve_tag` failure, and the whole
/// typing_* family carries zero `with_source`, so the bare render
/// matches the retired anyhow-chain bytes exactly.
pub fn import_unknown_type(path: &str, name: &str, reason: Option<Diagnostic>) -> Diagnostic {
    let message = match reason {
        Some(reason) => {
            format!("{KEYWORD_IMPORT} `{path}` has no such {KEYWORD_TYPE} `{name}`: {reason:#}")
        }
        None => format!("{KEYWORD_IMPORT} `{path}` has no such {KEYWORD_TYPE} `{name}`"),
    };
    Diagnostic::new(
        KEY_DSL_IMPORT_UNKNOWN_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_IMPORT_FAILED_VALIDATION: &str = "dsl.import.failed_validation";

/// IMPORT body failing validation. Takes the underlying failure
/// verbatim: it already names the check and the cause, so no wrapper
/// is added.
pub fn import_failed_validation(path: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_IMPORT} `{path}` failed validation: {reason_text}");
    Diagnostic::new(
        KEY_DSL_IMPORT_FAILED_VALIDATION,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_IMPORT_STATEFUL_HARVEST: &str = "dsl.import.stateful_harvest";

/// IMPORT harvesting a stateful function (the file body never runs,
/// so there is no initialized state to observe).
pub fn import_stateful_harvest(path: &str, offender: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_IMPORT} `{path}` cannot harvest stateful function `{offender}`: import the file"
    );
    Diagnostic::new(
        KEY_DSL_IMPORT_STATEFUL_HARVEST,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_OFFENDER, offender)]),
    )
}

pub const KEY_DSL_IMPORT_UNKNOWN_FUNCTION: &str = "dsl.import.unknown_function";

/// IMPORT file with no such function.
pub fn import_unknown_function(path: &str, name: &str) -> Diagnostic {
    let message = format!("{KEYWORD_IMPORT} `{path}` has no such function `{name}`");
    Diagnostic::new(
        KEY_DSL_IMPORT_UNKNOWN_FUNCTION,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_IMPORT_TYPE_COLLISION: &str = "dsl.import.type_collision";

/// IMPORT type alias colliding with a different target. Takes the
/// previous and new targets; both ride the message so the two files
/// are named by their targets.
pub fn import_type_collision(path: &str, name: &str, existing: &str, target: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_IMPORT} `{path}` {KEYWORD_TYPE} `{name}` collides: already defined with target `{existing}`, new target `{target}`"
    );
    Diagnostic::new(
        KEY_DSL_IMPORT_TYPE_COLLISION,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PATH, path),
            (FIELD_NAME, name),
            (FIELD_EXISTING, existing),
            (FIELD_TARGET, target),
        ]),
    )
}

pub const KEY_DSL_IMPORT_CONST_NO_ALIAS: &str = "dsl.import.const_no_alias";

/// `unknown CONST` with no import alias exporting the name.
pub fn import_const_no_alias(qualified: &str, alias: &str) -> Diagnostic {
    let message = format!(
        "unknown {KEYWORD_CONST} `{qualified}`: no import alias `{alias}` exports that name"
    );
    Diagnostic::new(
        KEY_DSL_IMPORT_CONST_NO_ALIAS,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, qualified), (FIELD_ALIAS, alias)]),
    )
}

pub const KEY_DSL_IMPORT_CONST_AMBIGUOUS: &str = "dsl.import.const_ambiguous";

/// Ambiguous `CONST` alias across files. Takes the alias, the name,
/// and the holder files; joining and the `function`->`CONST` wording
/// live in the single owner in `native`.
pub fn import_const_ambiguous(
    alias: &str,
    name: &str,
    files: &std::collections::HashSet<String>,
) -> Diagnostic {
    let message = super::native::const_ambiguous_message(alias, name, files);
    Diagnostic::new(
        KEY_DSL_IMPORT_CONST_AMBIGUOUS,
        message,
        Diagnostic::make_fields(&[(FIELD_ALIAS, alias), (FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_IMPORT_CONST_HINTED: &str = "dsl.import.const_hinted";

/// `unknown CONST` with a resolution hint (unexported `CONST` or
/// private `LET` under the alias).
pub fn import_const_hinted(qualified: &str, hint: &str) -> Diagnostic {
    let message = format!("unknown {KEYWORD_CONST} `{qualified}`: {hint}");
    Diagnostic::new(
        KEY_DSL_IMPORT_CONST_HINTED,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, qualified), (FIELD_HINT, hint)]),
    )
}

pub const KEY_DSL_IMPORT_CONST_UNKNOWN: &str = "dsl.import.const_unknown";

/// Bare `unknown CONST` (no holder, no terminal, no record).
pub fn import_const_unknown(qualified: &str) -> Diagnostic {
    let message = format!("unknown {KEYWORD_CONST} `{qualified}`");
    Diagnostic::new(
        KEY_DSL_IMPORT_CONST_UNKNOWN,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, qualified)]),
    )
}

pub const KEY_DSL_IMPORT_CONST_UNINITIALIZED: &str = "dsl.import.const_uninitialized";

/// `CONST` harvested but never initialized (module read without
/// import).
pub fn import_const_uninitialized(qualified: &str) -> Diagnostic {
    let message = format!(
        "`{qualified}` cannot be read: the module was harvested but never initialized; import the file"
    );
    Diagnostic::new(
        KEY_DSL_IMPORT_CONST_UNINITIALIZED,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, qualified)]),
    )
}

pub const KEY_DSL_IMPORT_CONST_IS_LET: &str = "dsl.import.const_is_let";

/// `LET` binding read as `CONST` (only `CONST` crosses the module
/// boundary).
pub fn import_const_is_let(qualified: &str) -> Diagnostic {
    let message = format!(
        "`{qualified}` is a {KEYWORD_LET} binding and cannot be exported: only {KEYWORD_CONST} bindings cross the module boundary"
    );
    Diagnostic::new(
        KEY_DSL_IMPORT_CONST_IS_LET,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, qualified)]),
    )
}

pub const KEY_DSL_IMPORT_CONST_FORWARD_FAILED: &str = "dsl.import.const_forward_failed";

/// `CONST` forward-chain failure. Takes the pre-rendered chain
/// text verbatim: the `ForwardError` `Display` in `native` owns
/// the wording (unknown/broken/split/cycle/ambiguous hops), so
/// no wrapper is added and no source is attached. Callers pass
/// the `ForwardError` rendering directly; no `anyhow` carrier
/// sits between the walk and this key.
pub fn import_const_forward_failed(reason: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_IMPORT_CONST_FORWARD_FAILED,
        reason.to_string(),
        Diagnostic::make_fields(&[(FIELD_REASON, reason)]),
    )
}

pub const KEY_DSL_IMPORT_FLOW_CROSSES_BOUNDARY: &str = "dsl.import.flow_crosses_boundary";

/// Control flow escaping an import boundary during file init. Takes
/// the flow kind (`BREAK`/`CONTINUE`), the 1-based step number, and
/// the importing path.
pub fn import_flow_crosses_boundary(flow: &str, step: usize, path: &str) -> Diagnostic {
    let message =
        format!("step {step}: {flow} cannot cross import boundary (in {KEYWORD_IMPORT} `{path}`)");
    Diagnostic::new(
        KEY_DSL_IMPORT_FLOW_CROSSES_BOUNDARY,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FLOW, flow),
            (FIELD_STEP, &step.to_string()),
            (FIELD_PATH, path),
        ]),
    )
}

pub const KEY_DSL_FUNC_ZERO_VALUE_MISSING: &str = "dsl.func.zero_value_missing";

/// Function registration needing a zero value where none exists.
/// Takes the rendered structural spelling; quoting lives here.
pub fn func_zero_value_missing(rendered: &str) -> Diagnostic {
    let message =
        format!("no zero value for {rendered}; omit the `?` or pass the argument explicitly");
    Diagnostic::new(
        KEY_DSL_FUNC_ZERO_VALUE_MISSING,
        message,
        Diagnostic::make_fields(&[(FIELD_SPELLING, rendered)]),
    )
}

pub const KEY_DSL_FUNC_PARAM_TYPE: &str = "dsl.func.param_type";

/// Function parameter type resolution failure. Takes the function
/// name and the underlying diagnostic by value. Bare outer context
/// plus the concrete diagnostic as chained source (no flattening
/// through `anyhow`), so the snapshot renderer keeps every layer.
/// The `{err:#}` rendering is unchanged: the chain joins the bare
/// outer and the inner message with `": "` exactly where the old
/// inlined text put it.
pub fn func_param_type(func: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("function `{func}`");
    Diagnostic::new(
        KEY_DSL_FUNC_PARAM_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new(reason))
}

pub const KEY_DSL_FUNC_OPTIONAL_PARAM: &str = "dsl.func.optional_param";

/// Optional function parameter without a zero value. Takes the
/// function and parameter names plus the underlying diagnostic by
/// value. Bare outer context plus the concrete diagnostic as
/// chained source; `{err:#}` rendering is unchanged per
/// `func_param_type`.
pub fn func_optional_param(func: &str, param: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("function `{func}` optional param `${param}`");
    Diagnostic::new(
        KEY_DSL_FUNC_OPTIONAL_PARAM,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_PARAM, param),
            (FIELD_REASON, &reason_text),
        ]),
    )
    .with_source(std::sync::Arc::new(reason))
}

pub const KEY_DSL_FUNC_SHADOW_RESERVED: &str = "dsl.func.shadow_reserved";

/// Shadowing a reserved (native/host) function.
pub fn func_shadow_reserved(name: &str) -> Diagnostic {
    let message = format!("cannot shadow reserved function `{name}`");
    Diagnostic::new(
        KEY_DSL_FUNC_SHADOW_RESERVED,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_FUNC_DUPLICATE_IN_SCOPE: &str = "dsl.func.duplicate_in_scope";

/// Duplicate function definition in the same scope.
pub fn func_duplicate_in_scope(name: &str) -> Diagnostic {
    let message = format!("duplicate function `{name}` in same scope");
    Diagnostic::new(
        KEY_DSL_FUNC_DUPLICATE_IN_SCOPE,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_FUNC_PARAM_VALUES_WITHOUT_TYPE: &str = "dsl.func.param_values_without_type";

/// Host parameter declaring a closed value set without a type. The
/// set only means something alongside the type check that enforces
/// it, so the declaration fails naming the parameter and function.
pub fn func_param_values_without_type(param: &str, func: &str) -> Diagnostic {
    let message = format!("param '{param}' of '{func}' declares values without a type");
    Diagnostic::new(
        KEY_DSL_FUNC_PARAM_VALUES_WITHOUT_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func), (FIELD_PARAM, param)]),
    )
}

pub const KEY_DSL_FUNC_OPTIONAL_BEFORE_REQUIRED: &str = "dsl.func.optional_before_required";

/// Optional parameter before a required one. Omission fills trailing
/// position only, so the declaration fails naming the offender.
pub fn func_optional_before_required(param: &str, func: &str) -> Diagnostic {
    let message = format!("param '{param}' of '{func}' is optional before a required param");
    Diagnostic::new(
        KEY_DSL_FUNC_OPTIONAL_BEFORE_REQUIRED,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func), (FIELD_PARAM, param)]),
    )
}

pub const KEY_DSL_FUNC_OPTIONAL_WITHOUT_MAP: &str = "dsl.func.optional_without_map";

/// Optional parameter whose type does not admit an empty MAP.
/// Omission fills an empty MAP, so the declaration fails naming the
/// parameter and function.
pub fn func_optional_without_map(param: &str, func: &str) -> Diagnostic {
    let message = format!("param '{param}' of '{func}' is optional without a {MAP_TYPE_NAME} type");
    Diagnostic::new(
        KEY_DSL_FUNC_OPTIONAL_WITHOUT_MAP,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func), (FIELD_PARAM, param)]),
    )
}

pub const KEY_DSL_FUNC_AMBIGUOUS_ALIAS: &str = "dsl.func.ambiguous_alias";

/// Ambiguous `ALIAS::FUNC` resolution. Takes the alias, the base
/// name, and the holder files; joining lives here with the single
/// owner in `super::native`.
pub fn func_ambiguous_alias(
    alias: &str,
    base: &str,
    files: &std::collections::HashSet<String>,
) -> Diagnostic {
    let message = super::native::ambiguous_alias_message(alias, base, files);
    Diagnostic::new(
        KEY_DSL_FUNC_AMBIGUOUS_ALIAS,
        message,
        Diagnostic::make_fields(&[(FIELD_ALIAS, alias), (FIELD_NAME, base)]),
    )
}

pub const KEY_DSL_FUNC_EXPORT_UNKNOWN: &str = "dsl.func.export_unknown";

/// `EXPORT` naming no defined script function and no known host
/// function.
pub fn func_export_unknown(name: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_EXPORT} `{name}` matches no defined script function or known host function"
    );
    Diagnostic::new(
        KEY_DSL_FUNC_EXPORT_UNKNOWN,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_FUNC_PLACEHOLDER_UNKNOWN: &str = "dsl.func.placeholder_unknown";

/// Unknown placeholder function. Takes the module and function names
/// plus the known functions; sorting and joining live here.
pub fn func_placeholder_unknown(module: &str, func: &str, known: &[String]) -> Diagnostic {
    let mut known: Vec<&str> = known.iter().map(|s| s.as_str()).collect();
    known.sort();
    let joined = known.join(", ");
    let message = format!(
        "unknown placeholder function `{module}{MODULE_SEPARATOR}{func}`; known functions: {joined}"
    );
    Diagnostic::new(
        KEY_DSL_FUNC_PLACEHOLDER_UNKNOWN,
        message,
        Diagnostic::make_fields(&[
            (FIELD_MODULE, module),
            (FIELD_NAME, func),
            (FIELD_KNOWN, &joined),
        ]),
    )
}

pub const KEY_DSL_FUNC_DESCRIBE_UNQUALIFIED: &str = "dsl.func.describe_unqualified";

/// `DESCRIBE` with an unqualified name.
pub fn func_describe_unqualified(name: &str) -> Diagnostic {
    let message = format!(
        "unknown function `{name}`: DESCRIBE requires a qualified name (e.g. `STD::{name}`)"
    );
    Diagnostic::new(
        KEY_DSL_FUNC_DESCRIBE_UNQUALIFIED,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_FUNC_UNKNOWN: &str = "dsl.func.unknown";

/// Unknown function name.
pub fn func_unknown(name: &str) -> Diagnostic {
    let message = format!("unknown function `{name}`");
    Diagnostic::new(
        KEY_DSL_FUNC_UNKNOWN,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_FUNC_ARG_ARITY_EXACT: &str = "dsl.func.arg_arity_exact";

/// Exact arity mismatch at a host-function call site. Takes the
/// caller-rendered base name and the expected/got counts; joining
/// lives here. Single owner for the macro-generated arity check so
/// the message stays byte-identical to the retired `bail!`.
pub fn func_arg_arity_exact(func: &str, expected: usize, got: usize) -> Diagnostic {
    let message = format!("{func}() expects {expected} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_FUNC_ARG_ARITY_EXACT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_EXPECTED, &expected.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_FUNC_ARG_ARITY_RANGE: &str = "dsl.func.arg_arity_range";

/// Ranged arity mismatch (trailing optional MAP params). Takes the
/// caller-rendered base name and the required/max/got counts.
pub fn func_arg_arity_range(func: &str, min: usize, max: usize, got: usize) -> Diagnostic {
    let message = format!("{func}() expects {min} to {max} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_FUNC_ARG_ARITY_RANGE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_MIN, &min.to_string()),
            (FIELD_MAX, &max.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_FUNC_ARG_MUST_BE_STRING: &str = "dsl.func.arg_must_be_string";

/// String extractor mismatch. Takes the function and parameter names;
/// quoting lives here.
pub fn func_arg_must_be_string(func: &str, param: &str) -> Diagnostic {
    let message = format!("{func}() argument `${param}` must be a STRING");
    Diagnostic::new(
        KEY_DSL_FUNC_ARG_MUST_BE_STRING,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func), (FIELD_PARAM, param)]),
    )
}

pub const KEY_DSL_FUNC_ARG_MUST_BE_ONE_OF: &str = "dsl.func.arg_must_be_one_of";

/// Closed value-set mismatch. Takes the function and parameter names,
/// the admitted values, and the received string; joining and quoting
/// live here.
pub fn func_arg_must_be_one_of(func: &str, param: &str, allowed: &[&str], got: &str) -> Diagnostic {
    let joined = allowed.join(", ");
    let message = format!("{func}() argument `${param}` must be one of: {joined}, got {got:?}");
    Diagnostic::new(
        KEY_DSL_FUNC_ARG_MUST_BE_ONE_OF,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_PARAM, param),
            (FIELD_ALLOWED, &joined),
            (FIELD_GOT, got),
        ]),
    )
}

pub const KEY_DSL_FUNC_ARG_MUST_BE_FINITE: &str = "dsl.func.arg_must_be_finite";

/// Non-finite float. Takes the function and parameter names plus the
/// offending value; debug rendering lives here.
pub fn func_arg_must_be_finite(func: &str, param: &str, value: f64) -> Diagnostic {
    let message = format!("{func}() argument `${param}` must be finite, found FLOAT ({value:?})");
    Diagnostic::new(
        KEY_DSL_FUNC_ARG_MUST_BE_FINITE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_PARAM, param),
            (FIELD_VALUE, &format!("{value:?}")),
        ]),
    )
}

pub const KEY_DSL_FUNC_ARG_MUST_BE_BOOL: &str = "dsl.func.arg_must_be_bool";

/// Bool extractor mismatch on a string value. Takes the function and
/// parameter names plus the received string; quoting lives here.
pub fn func_arg_must_be_bool(func: &str, param: &str, got: &str) -> Diagnostic {
    let message = format!("{func}() argument `${param}` must be a Bool, found {got:?}");
    Diagnostic::new(
        KEY_DSL_FUNC_ARG_MUST_BE_BOOL,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_PARAM, param),
            (FIELD_GOT, got),
        ]),
    )
}

pub const KEY_DSL_FUNC_ARG_MUST_BE_BOOL_OR_STRING: &str = "dsl.func.arg_must_be_bool_or_string";

/// Bool extractor mismatch on a non-string word. Takes the function
/// and parameter names plus the offending word; debug rendering
/// lives here.
pub fn func_arg_must_be_bool_or_string(func: &str, param: &str, got: &super::Value) -> Diagnostic {
    let message = format!("{func}() argument `${param}` must be a Bool or String, found {got:?}");
    Diagnostic::new(
        KEY_DSL_FUNC_ARG_MUST_BE_BOOL_OR_STRING,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_PARAM, param),
            (FIELD_GOT, &format!("{got:?}")),
        ]),
    )
}

pub const KEY_DSL_FUNC_ARG_MUST_BE_PIPE: &str = "dsl.func.arg_must_be_pipe";

/// Pipe extractor mismatch. Takes the function and parameter names
/// plus the received type name.
pub fn func_arg_must_be_pipe(func: &str, param: &str, got: &str) -> Diagnostic {
    let message = format!("{func}() argument `${param}` must be a PIPE, got {got}");
    Diagnostic::new(
        KEY_DSL_FUNC_ARG_MUST_BE_PIPE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_PARAM, param),
            (FIELD_GOT, got),
        ]),
    )
}

pub const KEY_DSL_FUNC_ARG_MUST_BE_SEMAPHORE: &str = "dsl.func.arg_must_be_semaphore";

/// Semaphore extractor mismatch. Takes the function and parameter
/// names plus the received type name.
pub fn func_arg_must_be_semaphore(func: &str, param: &str, got: &str) -> Diagnostic {
    let message = format!("{func}() argument `${param}` must be a SEMAPHORE, got {got}");
    Diagnostic::new(
        KEY_DSL_FUNC_ARG_MUST_BE_SEMAPHORE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_PARAM, param),
            (FIELD_GOT, got),
        ]),
    )
}

pub const KEY_DSL_FUNC_ARG_MUST_BE_HANDLE: &str = "dsl.func.arg_must_be_handle";

/// Handle extractor mismatch. Takes the function and parameter names
/// plus the received type name.
pub fn func_arg_must_be_handle(func: &str, param: &str, got: &str) -> Diagnostic {
    let message = format!("{func}() argument `${param}` must be a HANDLE, got {got}");
    Diagnostic::new(
        KEY_DSL_FUNC_ARG_MUST_BE_HANDLE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_PARAM, param),
            (FIELD_GOT, got),
        ]),
    )
}

pub const KEY_DSL_FUNC_ARG_EXPECTS_CUSTOM: &str = "dsl.func.arg_expects_custom";

/// Custom payload extractor mismatch. Takes the function and
/// parameter names plus the expected descriptor name and the
/// received type name.
pub fn func_arg_expects_custom(func: &str, param: &str, expected: &str, got: &str) -> Diagnostic {
    let message = format!("{func}() argument `${param}` expects a {expected} value, got {got}");
    Diagnostic::new(
        KEY_DSL_FUNC_ARG_EXPECTS_CUSTOM,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_PARAM, param),
            (FIELD_EXPECTED, expected),
            (FIELD_GOT, got),
        ]),
    )
}

/// Call reached execution without closure type tables for its unit.
pub fn eval_closure_missing(unit: &str) -> Diagnostic {
    let message = format!("unit `{unit}` has no type tables; the run bypassed closure compilation");
    Diagnostic::new(
        KEY_EVAL_CLOSURE_MISSING,
        message,
        Diagnostic::make_fields(&[(FIELD_UNIT, unit)]),
    )
}

/// Scope table truncated during binding.
pub fn eval_closure_missing_scope_truncated() -> Diagnostic {
    Diagnostic::new(
        KEY_EVAL_CLOSURE_MISSING,
        "unit scope table truncated".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Scope order diverged during binding.
pub fn eval_closure_missing_scope_diverged() -> Diagnostic {
    Diagnostic::new(
        KEY_EVAL_CLOSURE_MISSING,
        "unit scope order diverged".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Binding has no slot in its scope.
pub fn eval_closure_missing_slot(name: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_EVAL_CLOSURE_MISSING,
        format!("unit has no slot for binding `${name}`"),
        Diagnostic::make_fields(&[(FIELD_BINDING, name)]),
    )
}

/// Unit has no scope for a function.
pub fn eval_closure_missing_func_scope(func: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_EVAL_CLOSURE_MISSING,
        format!("unit has no scope for function `{func}`"),
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func)]),
    )
}

/// Unit has no body for a function signature.
pub fn eval_closure_missing_func_body(func: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_EVAL_CLOSURE_MISSING,
        format!("unit has no body for function `{func}`"),
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func)]),
    )
}

pub const KEY_DSL_EVAL_CALL_UNKNOWN: &str = "dsl.eval.call_unknown";

/// Runtime unknown function with an import hint suffix. Takes the
/// name and the hint (empty when no file exports the base); joining
/// lives here. One key covers the registry, script-site, and RPN
/// spellings only when the backtick shape matches: the RPN spelling
/// reports the bare name, so it owns a separate key below.
pub fn eval_call_unknown(name: &str, hint: &str) -> Diagnostic {
    let message = format!("unknown function `{name}`{hint}");
    Diagnostic::new(
        KEY_DSL_EVAL_CALL_UNKNOWN,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name), (FIELD_HINT, hint)]),
    )
}

pub const KEY_DSL_EVAL_CALL_UNKNOWN_RPN: &str = "dsl.eval.call_unknown_rpn";

/// Runtime unknown function on the RPN path. Takes the name and the
/// hint; the RPN spelling reports the bare name without backticks,
/// so this owns a separate key from `eval_call_unknown`.
pub fn eval_call_unknown_rpn(name: &str, hint: &str) -> Diagnostic {
    let message = format!("unknown function {name}{hint}");
    Diagnostic::new(
        KEY_DSL_EVAL_CALL_UNKNOWN_RPN,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name), (FIELD_HINT, hint)]),
    )
}

pub const KEY_DSL_EVAL_CALL_FAILED: &str = "dsl.eval.call_failed";

/// Call failure wrapper for one invocation. Takes the function name
/// and the underlying (mixed-shape) failure; bare outer context
/// plus chained source, matching `eval_symlink_failed` and
/// `eval_install_failed` so the snapshot renderer keeps every
/// layer.
pub fn eval_call_failed(name: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    Diagnostic::new(
        KEY_DSL_EVAL_CALL_FAILED,
        format!("function `{name}` failed"),
        Diagnostic::make_fields(&[(FIELD_FUNCTION, name), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_CALL_RECURSION_LIMIT: &str = "dsl.eval.call_recursion_limit";

/// Recursion depth budget exhausted. Takes the caller-rendered base
/// name; quoting lives here.
pub fn eval_call_recursion_limit(func: &str) -> Diagnostic {
    let message = format!("recursion depth limit exceeded in {KEYWORD_FUNC} {func}");
    Diagnostic::new(
        KEY_DSL_EVAL_CALL_RECURSION_LIMIT,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func)]),
    )
}

pub const KEY_DSL_EVAL_CALL_ARITY_EXACT: &str = "dsl.eval.call_arity_exact";

/// Exact arity mismatch. Takes the caller-rendered base name and the
/// expected/got counts; joining lives here.
pub fn eval_call_arity_exact(func: &str, expected: usize, got: usize) -> Diagnostic {
    let message = format!("{func}() expects {expected} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_EVAL_CALL_ARITY_EXACT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_EXPECTED, &expected.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_EVAL_CALL_ARITY_RANGE: &str = "dsl.eval.call_arity_range";

/// Ranged arity mismatch (trailing optional MAP params). Takes the
/// caller-rendered base name and the required/max/got counts.
pub fn eval_call_arity_range(func: &str, min: usize, max: usize, got: usize) -> Diagnostic {
    let message = format!("{func}() expects {min} to {max} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_EVAL_CALL_ARITY_RANGE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_MIN, &min.to_string()),
            (FIELD_MAX, &max.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_EVAL_CALL_MISSING_PARAM: &str = "dsl.eval.call_missing_param";

/// Internal missing-parameter invariant. Takes the parameter name
/// and the caller-rendered base name; quoting lives here.
pub fn eval_call_missing_param(param: &str, func: &str) -> Diagnostic {
    let message = format!("internal error: missing non-optional param `${param}` in {func}()");
    Diagnostic::new(
        KEY_DSL_EVAL_CALL_MISSING_PARAM,
        message,
        Diagnostic::make_fields(&[(FIELD_PARAM, param), (FIELD_FUNCTION, func)]),
    )
}

pub const KEY_DSL_EVAL_CALL_ZERO_VALUE_FAILED: &str = "dsl.eval.call_zero_value_failed";

/// Optional parameter with no zero value. Takes the caller-rendered
/// base name, the parameter name, and the underlying diagnostic by
/// value: the original site wrapped a `DiagnosticResult` with
/// `with_context`, so the bare outer text rides with the concrete
/// diagnostic as chained source and the chain depth is unchanged.
pub fn eval_call_zero_value_failed(func: &str, param: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("function `{func}` optional param `${param}` has no zero value");
    Diagnostic::new(
        KEY_DSL_EVAL_CALL_ZERO_VALUE_FAILED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_PARAM, param),
            (FIELD_REASON, &reason_text),
        ]),
    )
    .with_source(std::sync::Arc::new(reason))
}

pub const KEY_DSL_EVAL_CALL_FLOW_CROSSES_FUNC: &str = "dsl.eval.call_flow_crosses_func";

/// Flow word crossing a function boundary at runtime. Takes the
/// 1-based step number, the word, and the function name; one key
/// covers `BREAK` and `CONTINUE`, mirroring
/// `check_flow_outside_loop`.
pub fn eval_call_flow_crosses_func(step: usize, word: &str, func: &str) -> Diagnostic {
    let message = format!("step {step}: {word} cannot cross function boundary (in {func}())");
    Diagnostic::new(
        KEY_DSL_EVAL_CALL_FLOW_CROSSES_FUNC,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_FLOW, word),
            (FIELD_FUNCTION, func),
        ]),
    )
}

pub const KEY_DSL_EVAL_FOR_NEEDS_KEY_VALUE: &str = "dsl.eval.for_needs_key_value";

/// `FOR` loop over a map without both key and value bindings.
/// Parameterless: the remediation names the shared keyword and type
/// constants.
pub fn eval_for_needs_key_value() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_FOR_NEEDS_KEY_VALUE,
        format!(
            "{KEYWORD_FOR} loop over Map requires key and value bindings: {KEYWORD_FOR} $k: {STRING_TYPE_NAME}, $v: {KEYWORD_TYPE} IN $map"
        ),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_FOR_MAP_KEY_TYPE: &str = "dsl.eval.for_map_key_type";

/// `FOR` loop over a map with a non-STRING key variable. Takes the
/// actual key type name.
pub fn eval_for_map_key_type(actual: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_FOR_MAP_KEY_TYPE,
        format!(
            "{KEYWORD_FOR} loop over {MAP_TYPE_NAME} requires a {STRING_TYPE_NAME} key variable, got {actual}"
        ),
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_EVAL_FOR_NEEDS_LIST_OR_MAP: &str = "dsl.eval.for_needs_list_or_map";

/// `FOR` loop over a non-list, non-map value. Takes the offending
/// value; `Debug` rendering lives here.
pub fn eval_for_needs_list_or_map(got: &super::Value) -> Diagnostic {
    let got_text = format!("{got:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_FOR_NEEDS_LIST_OR_MAP,
        format!("{KEYWORD_FOR} loop requires a List or Map iterable, found {got_text}"),
        Diagnostic::make_fields(&[(FIELD_GOT, &got_text)]),
    )
}

pub const KEY_DSL_STD_UNKNOWN_TYPE: &str = "dsl.std.unknown_type";

/// Unknown type name (bare builtin lookup).
pub fn std_unknown_type(name: &str) -> Diagnostic {
    let message = format!("unknown type `{name}`");
    Diagnostic::new(
        KEY_DSL_STD_UNKNOWN_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_STD_CONTAINS_NEEDLE_TYPE: &str = "dsl.std.contains_needle_type";

/// `CONTAINS` with a non-string needle for a string haystack. Takes
/// the actual needle type name.
pub fn std_contains_needle_type(actual: &str) -> Diagnostic {
    let message = format!(
        "{FUNC_CONTAINS} needs a {STRING_TYPE_NAME} needle for a {STRING_TYPE_NAME} haystack, found `{actual}`"
    );
    Diagnostic::new(
        KEY_DSL_STD_CONTAINS_NEEDLE_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_CONTAINS_HAYSTACK_TYPE: &str = "dsl.std.contains_haystack_type";

/// `CONTAINS` with a non-string, non-list haystack.
pub fn std_contains_haystack_type(actual: &str) -> Diagnostic {
    let message = format!(
        "{FUNC_CONTAINS} needs a {STRING_TYPE_NAME} or {LIST_TYPE_NAME} haystack, found `{actual}`"
    );
    Diagnostic::new(
        KEY_DSL_STD_CONTAINS_HAYSTACK_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_LEN_UNEXPECTED_TYPE: &str = "dsl.std.len_unexpected_type";

/// `LEN` with a non-string, non-list, non-map value.
pub fn std_len_unexpected_type(actual: &str) -> Diagnostic {
    let message = format!(
        "{FUNC_LEN} needs a {STRING_TYPE_NAME}, {LIST_TYPE_NAME}, or {MAP_TYPE_NAME} value, got `{actual}`"
    );
    Diagnostic::new(
        KEY_DSL_STD_LEN_UNEXPECTED_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_IS_TERMINAL_EXPECTED: &str = "dsl.std.is_terminal_expected";

/// `IS_TERMINAL` with an unexpected stream name.
pub fn std_is_terminal_expected(stream: &str) -> Diagnostic {
    let message =
        format!("{FUNC_IS_TERMINAL} expects \"stdin\", \"stdout\", or \"stderr\", got {stream:?}");
    Diagnostic::new(
        KEY_DSL_STD_IS_TERMINAL_EXPECTED,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, stream)]),
    )
}

pub const KEY_DSL_STD_SEMAPHORE_NEEDS_POSITIVE: &str = "dsl.std.semaphore_needs_positive";

/// `SEMAPHORE_NEW` with a non-positive max.
pub fn std_semaphore_needs_positive(max: i64) -> Diagnostic {
    let message = format!("{FUNC_SEMAPHORE_NEW}() requires a positive max, got {max}");
    Diagnostic::new(
        KEY_DSL_STD_SEMAPHORE_NEEDS_POSITIVE,
        message,
        Diagnostic::make_fields(&[(FIELD_MAX, &max.to_string())]),
    )
}

pub const KEY_DSL_STD_BOOL_NEEDS_BOOL_OR_STRING: &str = "dsl.std.bool_needs_bool_or_string";

/// `BOOL` with a non-bool, non-string value. Takes the value;
/// `Debug` rendering lives here.
pub fn std_bool_needs_bool_or_string(got: &super::Value) -> Diagnostic {
    let message = format!("{FUNC_BOOL} needs a Bool or String, found {got:?}");
    Diagnostic::new(
        KEY_DSL_STD_BOOL_NEEDS_BOOL_OR_STRING,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
    )
}

pub const KEY_DSL_STD_BOOL_CANNOT_COERCE: &str = "dsl.std.bool_cannot_coerce";

/// `BOOL`/`BOOL_OR` with an uncoercible string. Takes the invoking
/// command (same failure mode, one key).
pub fn std_bool_cannot_coerce(command: &str, got: &str) -> Diagnostic {
    let message = format!("{command} cannot coerce {got:?} to {BOOL_TYPE_NAME}");
    Diagnostic::new(
        KEY_DSL_STD_BOOL_CANNOT_COERCE,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command), (FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_STD_PATH_BASE_FAILED: &str = "dsl.std.path_base_failed";

/// `PATH_BASE` failure. Takes the underlying failure.
pub fn std_path_base_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{FUNC_PATH_BASE}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PATH_BASE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PATH_REL_FAILED: &str = "dsl.std.path_rel_failed";

/// `PATH_REL` failure. Takes the underlying failure.
pub fn std_path_rel_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{FUNC_PATH_REL}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PATH_REL_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_SHELL_SPLIT_FAILED: &str = "dsl.std.shell_split_failed";

/// `SHELL_SPLIT_ARGS` failure. Takes the underlying failure.
pub fn std_shell_split_failed(reason: &shell_words::ParseError) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("{FUNC_SHELL_SPLIT_ARGS}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_SHELL_SPLIT_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_ARITY: &str = "dsl.std.parse_args_arity";

/// `PARSE_ARGS` with other than one argument.
pub fn std_parse_args_arity(got: usize) -> Diagnostic {
    let message = format!("{FUNC_PARSE_ARGS}() expects 1 argument, got {got}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_ARITY,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &got.to_string())]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_BOOL_FLAG: &str = "dsl.std.parse_args_bool_flag";

/// `PARSE_ARGS` BOOL flag with an unparseable string. Takes the flag
/// and the rendered value; quoting lives here.
pub fn std_parse_args_bool_flag(flag: &str, got: &str) -> Diagnostic {
    let message = format!(
        "{FUNC_PARSE_ARGS} flag --{flag} expects {BOOL_TYPE_NAME} (true/false, 1/0, yes/no, on/off), got {got:?}"
    );
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_BOOL_FLAG,
        message,
        Diagnostic::make_fields(&[(FIELD_FLAG, flag), (FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_BOOL_TYPE: &str = "dsl.std.parse_args_bool_type";

/// `PARSE_ARGS` BOOL flag with a non-string value. Takes the flag and
/// the actual type name.
pub fn std_parse_args_bool_type(flag: &str, actual: &str) -> Diagnostic {
    let message =
        format!("{FUNC_PARSE_ARGS} flag --{flag} expects {BOOL_TYPE_NAME}, got `{actual}`");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_BOOL_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_FLAG, flag), (FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_NEEDS_VALUE: &str = "dsl.std.parse_args_needs_value";

/// `PARSE_ARGS` flag without a value.
pub fn std_parse_args_needs_value(flag: &str) -> Diagnostic {
    let message = format!("{FUNC_PARSE_ARGS} flag --{flag} needs a value: use --{flag}=<value>");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_NEEDS_VALUE,
        message,
        Diagnostic::make_fields(&[(FIELD_FLAG, flag)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_EXPECTS_INT: &str = "dsl.std.parse_args_expects_int";

/// `PARSE_ARGS` INT flag with an unparseable value.
pub fn std_parse_args_expects_int(flag: &str) -> Diagnostic {
    let message = format!("{FUNC_PARSE_ARGS} flag --{flag} expects {INT_TYPE_NAME}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_EXPECTS_INT,
        message,
        Diagnostic::make_fields(&[(FIELD_FLAG, flag)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_EXPECTS_FLOAT: &str = "dsl.std.parse_args_expects_float";

/// `PARSE_ARGS` FLOAT flag with an unparseable value.
pub fn std_parse_args_expects_float(flag: &str) -> Diagnostic {
    let message = format!("{FUNC_PARSE_ARGS} flag --{flag} expects {FLOAT_TYPE_NAME}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_EXPECTS_FLOAT,
        message,
        Diagnostic::make_fields(&[(FIELD_FLAG, flag)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_NOT_UTF8: &str = "dsl.std.parse_args_not_utf8";

/// `PARSE_ARGS` with a non-UTF-8 argument.
pub fn std_parse_args_not_utf8() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_NOT_UTF8,
        format!("{FUNC_PARSE_ARGS}: argument must be UTF-8"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_LEX_ERROR: &str = "dsl.std.parse_args_lex_error";

/// `PARSE_ARGS` lexing failure. Takes the underlying failure.
pub fn std_parse_args_lex_error(reason: &lexopt::Error) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{FUNC_PARSE_ARGS}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_LEX_ERROR,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_SCHEMA_FLAG_EMPTY: &str = "dsl.std.parse_args_schema_flag_empty";

/// `PARSE_ARGS` schema with an empty flag name.
pub fn std_parse_args_schema_flag_empty() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_SCHEMA_FLAG_EMPTY,
        format!("{FUNC_PARSE_ARGS} schema flag names must be non-empty"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_DUPLICATE_FLAG: &str = "dsl.std.parse_args_duplicate_flag";

/// `PARSE_ARGS` flag given twice (canonical or alias). Takes the flag
/// and its optional alias; the display name joins both spellings
/// here.
pub fn std_parse_args_duplicate_flag(flag: &str, alias: Option<&str>) -> Diagnostic {
    let display = match alias {
        Some(alias) => format!("--{flag}/--{alias}"),
        None => format!("--{flag}"),
    };
    let message = format!("{FUNC_PARSE_ARGS} duplicate flag {display}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_DUPLICATE_FLAG,
        message,
        Diagnostic::make_fields(&[(FIELD_FLAG, flag), (FIELD_DISPLAY, &display)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_MISSING_FLAG: &str = "dsl.std.parse_args_missing_flag";

/// `PARSE_ARGS` missing a required flag.
pub fn std_parse_args_missing_flag(flag: &str, alias: Option<&str>) -> Diagnostic {
    let display = match alias {
        Some(alias) => format!("--{flag}/--{alias}"),
        None => format!("--{flag}"),
    };
    let message = format!("{FUNC_PARSE_ARGS} missing required flag {display}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_MISSING_FLAG,
        message,
        Diagnostic::make_fields(&[(FIELD_FLAG, flag), (FIELD_DISPLAY, &display)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_UNKNOWN_FLAG: &str = "dsl.std.parse_args_unknown_flag";

/// `PARSE_ARGS` with an undeclared flag.
pub fn std_parse_args_unknown_flag(flag: &str) -> Diagnostic {
    let message = format!("{FUNC_PARSE_ARGS} unknown flag --{flag}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_UNKNOWN_FLAG,
        message,
        Diagnostic::make_fields(&[(FIELD_FLAG, flag)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_SCHEMA_TYPE: &str = "dsl.std.parse_args_schema_type";

/// `PARSE_ARGS` schema type resolution failure. Takes the schema name
/// and the underlying failure.
pub fn std_parse_args_schema_type(name: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{FUNC_PARSE_ARGS} schema type {name:?}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_SCHEMA_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_SCHEMA_SHAPE: &str = "dsl.std.parse_args_schema_shape";

/// `PARSE_ARGS` schema type that is not a MAP of scalars.
pub fn std_parse_args_schema_shape(name: &str) -> Diagnostic {
    let message = format!(
        "{FUNC_PARSE_ARGS} schema type {name:?} must be a {MAP_TYPE_NAME} shape with scalar fields"
    );
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_SCHEMA_SHAPE,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_SCHEMA_FIELD_TYPE: &str = "dsl.std.parse_args_schema_field_type";

/// `PARSE_ARGS` schema field with a non-scalar type. Takes the field
/// name and the actual type name.
pub fn std_parse_args_schema_field_type(field: &str, actual: &str) -> Diagnostic {
    let message = format!(
        "{FUNC_PARSE_ARGS} schema for --{field}: type must be one of {STRING_TYPE_NAME}, {BOOL_TYPE_NAME}, {INT_TYPE_NAME}, or {FLOAT_TYPE_NAME}, got {actual}"
    );
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_SCHEMA_FIELD_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_FIELD, field), (FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_ARG_SHAPE: &str = "dsl.std.parse_args_arg_shape";

/// `PARSE_ARGS` trio with a non-`LIST<STRING>` argv value. Takes the
/// underlying shape failure verbatim: its path prefix already names
/// the entry point and argument, so no wrapper is added.
pub fn std_parse_args_arg_shape(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_ARG_SHAPE,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PARSE_FLAGS_ARITY: &str = "dsl.std.parse_flags_arity";

/// `PARSE_FLAGS` with other than one argument.
pub fn std_parse_flags_arity(got: usize) -> Diagnostic {
    let message = format!("{FUNC_PARSE_FLAGS}() expects 1 argument, got {got}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_FLAGS_ARITY,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &got.to_string())]),
    )
}

pub const KEY_DSL_STD_PARSE_FLAGS_POSITIONAL: &str = "dsl.std.parse_flags_positional";

/// `PARSE_FLAGS` with positional arguments. Takes the positionals;
/// joining lives here.
pub fn std_parse_flags_positional(items: &[String]) -> Diagnostic {
    let joined = items.join(", ");
    let message =
        format!("{FUNC_PARSE_FLAGS}() does not accept positional arguments; found {joined}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_FLAGS_POSITIONAL,
        message,
        Diagnostic::make_fields(&[(FIELD_FOUND, &joined)]),
    )
}

pub const KEY_DSL_STD_PARSE_POSITIONALS_ARITY: &str = "dsl.std.parse_positionals_arity";

/// `PARSE_POSITIONALS` with other than one argument.
pub fn std_parse_positionals_arity(got: usize) -> Diagnostic {
    let message = format!("{FUNC_PARSE_POSITIONALS}() expects 1 argument, got {got}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_POSITIONALS_ARITY,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &got.to_string())]),
    )
}

pub const KEY_DSL_STD_PARSE_BYTE_COUNT_NEGATIVE: &str = "dsl.std.parse_byte_count_negative";

/// `PARSE_BYTE_COUNT` with a negative count.
pub fn std_parse_byte_count_negative(n: i64) -> Diagnostic {
    let message = format!("{FUNC_PARSE_BYTE_COUNT} needs a non-negative byte count, got {n}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_BYTE_COUNT_NEGATIVE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &n.to_string())]),
    )
}

pub const KEY_DSL_STD_PARSE_BYTE_COUNT_INTEGRAL: &str = "dsl.std.parse_byte_count_integral";

/// `PARSE_BYTE_COUNT` with a non-integral float.
pub fn std_parse_byte_count_integral(got: f64) -> Diagnostic {
    let message = format!("{FUNC_PARSE_BYTE_COUNT} needs an integral byte count, got {got:?}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_BYTE_COUNT_INTEGRAL,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
    )
}

pub const KEY_DSL_STD_PARSE_BYTE_COUNT_SHAPE: &str = "dsl.std.parse_byte_count_shape";

/// `PARSE_BYTE_COUNT` with neither a token nor a number. Takes
/// the value; `Debug` rendering lives here.
pub fn std_parse_byte_count_shape(got: &super::Value) -> Diagnostic {
    let message = format!("{FUNC_PARSE_BYTE_COUNT} needs a token or number, found {got:?}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_BYTE_COUNT_SHAPE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
    )
}

pub const KEY_DSL_STD_PARSE_BYTE_COUNT_RANGE: &str = "dsl.std.parse_byte_count_range";

/// `PARSE_BYTE_COUNT` out of `INT` range.
pub fn std_parse_byte_count_range(s: &str) -> Diagnostic {
    let message = format!("{FUNC_PARSE_BYTE_COUNT} out of {INT_TYPE_NAME} range: {s:?}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_BYTE_COUNT_RANGE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, s)]),
    )
}

pub const KEY_DSL_STD_INT_NON_INTEGER_FLOAT: &str = "dsl.std.int_non_integer_float";

/// `INT()` with a non-integral `FLOAT`. Takes the value; `Debug`
/// rendering lives here.
pub fn std_int_non_integer_float(got: f64) -> Diagnostic {
    let message =
        format!("{FUNC_INT}() requires an integer value, found {FLOAT_TYPE_NAME} ({got:?})");
    Diagnostic::new(
        KEY_DSL_STD_INT_NON_INTEGER_FLOAT,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
    )
}

pub const KEY_DSL_STD_INT_BAD_STRING: &str = "dsl.std.int_bad_string";

/// `INT()` with an unparsable string. Takes the raw spelling.
pub fn std_int_bad_string(s: &str) -> Diagnostic {
    let message = format!("{FUNC_INT}() requires an integer string, found {s:?}");
    Diagnostic::new(
        KEY_DSL_STD_INT_BAD_STRING,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, s)]),
    )
}

pub const KEY_DSL_STD_INT_BAD_TYPE: &str = "dsl.std.int_bad_type";

/// `INT()` with a non-numeric type. Takes the value; `Debug`
/// rendering lives here.
pub fn std_int_bad_type(got: &super::Value) -> Diagnostic {
    let message = format!("{FUNC_INT}() requires an Int, Float, Bool, or String, found {got:?}");
    Diagnostic::new(
        KEY_DSL_STD_INT_BAD_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
    )
}

pub const KEY_DSL_STD_FLOAT_NON_FINITE_FLOAT: &str = "dsl.std.float_non_finite_float";

/// `FLOAT()` with a non-finite `FLOAT`. Takes the value; `Debug`
/// rendering lives here.
pub fn std_float_non_finite_float(got: f64) -> Diagnostic {
    let message =
        format!("{FUNC_FLOAT}() requires a finite value, found {FLOAT_TYPE_NAME} ({got:?})");
    Diagnostic::new(
        KEY_DSL_STD_FLOAT_NON_FINITE_FLOAT,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
    )
}

pub const KEY_DSL_STD_FLOAT_BAD_STRING: &str = "dsl.std.float_bad_string";

/// `FLOAT()` with an unparsable string. Takes the raw spelling.
pub fn std_float_bad_string(s: &str) -> Diagnostic {
    let message = format!("{FUNC_FLOAT}() requires a numeric string, found {s:?}");
    Diagnostic::new(
        KEY_DSL_STD_FLOAT_BAD_STRING,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, s)]),
    )
}

pub const KEY_DSL_STD_FLOAT_NON_FINITE_STRING: &str = "dsl.std.float_non_finite_string";

/// `FLOAT()` with a string parsing to a non-finite value. Takes the
/// raw spelling.
pub fn std_float_non_finite_string(s: &str) -> Diagnostic {
    let message = format!("{FUNC_FLOAT}() requires a finite value, found {s:?}");
    Diagnostic::new(
        KEY_DSL_STD_FLOAT_NON_FINITE_STRING,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, s)]),
    )
}

pub const KEY_DSL_STD_FLOAT_BAD_TYPE: &str = "dsl.std.float_bad_type";

/// `FLOAT()` with a non-numeric type. Takes the value; `Debug`
/// rendering lives here.
pub fn std_float_bad_type(got: &super::Value) -> Diagnostic {
    let message = format!("{FUNC_FLOAT}() requires an Int, Float, or String, found {got:?}");
    Diagnostic::new(
        KEY_DSL_STD_FLOAT_BAD_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
    )
}

pub const KEY_DSL_EVAL_MATH_STACK_UNDERFLOW: &str = "dsl.eval.math_stack_underflow";

/// Compiled-math stack underflow at runtime. Parameterless: the RPN
/// shape already names the site, so no operand is attached.
pub fn eval_math_stack_underflow() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_MATH_STACK_UNDERFLOW,
        "compiled math stack underflow".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_MATH_STACK_LEN: &str = "dsl.eval.math_stack_len";

/// Compiled-math stack imbalance at finish: the RPN left other than
/// exactly one value. Takes the leftover count; rendering lives here.
pub fn eval_math_stack_len(len: usize) -> Diagnostic {
    let message = format!("compiled math left {len} values on the stack");
    Diagnostic::new(
        KEY_DSL_EVAL_MATH_STACK_LEN,
        message,
        Diagnostic::make_fields(&[(FIELD_COUNT, &len.to_string())]),
    )
}

pub const KEY_DSL_EVAL_ARITH_OVERFLOW_DIV_ZERO: &str = "dsl.eval.arith_overflow_div_zero";

/// Integer arithmetic overflow or division by zero. Parameterless:
/// the operands ride the enclosing expression, so no value is attached.
pub fn eval_arith_overflow_div_zero() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_ARITH_OVERFLOW_DIV_ZERO,
        "arithmetic error: integer overflow or division by zero".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_ARITH_NEEDS_NUMERIC: &str = "dsl.eval.arith_needs_numeric";

/// Non-numeric operands to a binary arithmetic operator. Takes both
/// operands; `Debug` rendering lives here.
pub fn eval_arith_needs_numeric(left: &super::Value, right: &super::Value) -> Diagnostic {
    let message =
        format!("Type Error: arithmetic requires Int or Float, found {left:?} and {right:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ARITH_NEEDS_NUMERIC,
        message,
        Diagnostic::make_fields(&[
            (FIELD_LEFT, &format!("{left:?}")),
            (FIELD_RIGHT, &format!("{right:?}")),
        ]),
    )
}

pub const KEY_DSL_EVAL_FLOAT_DIV_ZERO: &str = "dsl.eval.float_div_zero";

/// Float division by zero. Parameterless: the divisor rides the
/// enclosing expression.
pub fn eval_float_div_zero() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_FLOAT_DIV_ZERO,
        "arithmetic error: float division by zero".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_NON_FINITE_RESULT: &str = "dsl.eval.non_finite_result";

/// Non-finite float result from arithmetic or negation. Parameterless:
/// shared by both paths so one key owns the failure mode.
pub fn eval_non_finite_result() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_NON_FINITE_RESULT,
        "arithmetic error: non-finite float result".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_NEG_OVERFLOW: &str = "dsl.eval.neg_overflow";

/// Integer overflow on unary negation. Parameterless: the operand
/// rides the enclosing expression.
pub fn eval_neg_overflow() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_NEG_OVERFLOW,
        "arithmetic error: integer overflow".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_NEG_NEEDS_NUMERIC: &str = "dsl.eval.neg_needs_numeric";

/// Non-numeric operand to unary negation. Takes the value; `Debug`
/// rendering lives here.
pub fn eval_neg_needs_numeric(got: &super::Value) -> Diagnostic {
    let message = format!("Type Error: unary '-' requires Int or Float, found {got:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_NEG_NEEDS_NUMERIC,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
    )
}

pub const KEY_DSL_EVAL_CONDITION_NEEDS_BOOL: &str = "dsl.eval.condition_needs_bool";

/// Non-`BOOL` condition value. Takes the value; `Debug` rendering
/// lives here.
pub fn eval_condition_needs_bool(got: &super::Value) -> Diagnostic {
    let message = format!("Type Error: condition must be a Bool, found {got:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_CONDITION_NEEDS_BOOL,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
    )
}

pub const KEY_DSL_EVAL_EXPECTED_INT: &str = "dsl.eval.expected_int";

/// `int`-typed argument with a non-integer spelling. Takes the
/// resolved text; `Debug` rendering lives here.
pub fn eval_expected_int(got: &str) -> Diagnostic {
    let message = format!("expected int, got {got:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_EXPECTED_INT,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got)]),
    )
}

/// Dispatch into a not-yet-migrated `anyhow` layer (placeholder
/// calls, block bodies, statement/RPN call entries) that returned an
/// error carrying no keyed diagnostic. Takes the failure verbatim:
/// keyed diagnostics keep their keys through native `?` propagation
/// and never reach here, so this is the rare unkeyed tail.
pub fn eval_dispatch_failed(reason: &Diagnostic) -> Diagnostic {
    eval_dispatch_fallback(&flatten_chain(reason))
}

pub const KEY_DSL_EVAL_DISPATCH_FAILED: &str = "dsl.eval.dispatch_failed";

/// Unkeyed dispatch fallback. Takes the pre-rendered anyhow chain
/// text verbatim (like `operation_failed`); rendering lives here.
/// Single owner for the dispatch fallback so the
/// anyhow-to-Diagnostic direction keeps one keyed home.
pub fn eval_dispatch_fallback(reason_text: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_DISPATCH_FAILED,
        reason_text.to_string(),
        Diagnostic::make_fields(&[(FIELD_REASON, reason_text)]),
    )
}

pub const KEY_DSL_EVAL_STREAM_WRITE_FAILED: &str = "dsl.eval.stream_write_failed";

/// Output-stream write/flush failure. Takes the underlying I/O
/// failure directly (no `anyhow` carrier: the error is already a
/// concrete `std::io::Error` at every call site). One key covers
/// `ECHO`, `FAIL`, `LS`, assert echo-backs, and `REMOTE` replay
/// since the outer `step N` prefix already names the location and
/// the message carries the failure verbatim.
pub fn eval_stream_write_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    Diagnostic::new(
        KEY_DSL_EVAL_STREAM_WRITE_FAILED,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, reason_text.as_str())]),
    )
}

pub const KEY_DSL_EVAL_PIPE_ASSERTION_READ_FAILED: &str = "dsl.eval.pipe_assertion_read_failed";

/// Pipe content peek behind a pipe assertion. Takes the underlying
/// failure verbatim: it already names the handle and the cause, so
/// no wrapper is added.
pub fn eval_pipe_assertion_read_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("step pipe assertion cannot read pipe: {reason_text}");
    Diagnostic::new(
        KEY_DSL_EVAL_PIPE_ASSERTION_READ_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_WITH_IO_UNEXPANDED: &str = "dsl.eval.with_io_unexpanded";

/// `WITH_IO` block reaching the leaf pipeline. Parameterless: the
/// parser expands every block before execution, so arrival here is an
/// internal invariant, never a script spelling.
pub fn eval_with_io_unexpanded() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_WITH_IO_UNEXPANDED,
        format!("{KEYWORD_WITH_IO} block should have been expanded during parsing"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_WITH_IO_GEOMETRY_NEEDS_TTY: &str = "dsl.eval.with_io_geometry_needs_tty";

/// `WITH_IO` geometry without a terminal. Parameterless: the wording
/// names the shared keyword constant; no operand varies.
pub fn eval_with_io_geometry_needs_tty() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_WITH_IO_GEOMETRY_NEEDS_TTY,
        format!(
            "{KEYWORD_WITH_IO} [rows]/[cols] need [tty] on the same step: geometry without a terminal has nothing to size"
        ),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_WITH_IO_TTY_NO_STDERR: &str = "dsl.eval.with_io_tty_no_stderr";

/// `WITH_IO` tty binding stderr. Parameterless: the pty master
/// carries one interleaved stream, so the wording is fixed.
pub fn eval_with_io_tty_no_stderr() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_WITH_IO_TTY_NO_STDERR,
        format!(
            "{KEYWORD_WITH_IO} [tty] cannot bind stderr: the pty master carries stdout and stderr interleaved, so the two streams cannot demultiplex"
        ),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_WITH_IO_TTY_NEEDS_RUN: &str = "dsl.eval.with_io_tty_needs_run";

/// `WITH_IO` tty wrapping a non-RUN step. Parameterless: the required
/// step kind rides the shared keyword constant.
pub fn eval_with_io_tty_needs_run() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_WITH_IO_TTY_NEEDS_RUN,
        format!(
            "{KEYWORD_WITH_IO} [tty] only wraps a {KEYWORD_RUN} step: the pty master is one interleaved child stream, so terminal-unaware commands cannot run under it"
        ),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_WITH_IO_DUPLICATE_STREAM: &str = "dsl.eval.with_io_duplicate_stream";

/// `WITH_IO` duplicate stream binding. Takes the stream name
/// (`stdin`, `stdout`, `stderr`, `tty`, `rows`, `cols`); one key
/// covers all six sites since the outer text is identical.
pub fn eval_with_io_duplicate_stream(stream: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_WITH_IO_DUPLICATE_STREAM,
        format!("{KEYWORD_WITH_IO} declared {stream} more than once"),
        Diagnostic::make_fields(&[(FIELD_STREAM, stream)]),
    )
}

pub const KEY_DSL_EVAL_PIPE_HANDLE_MISMATCH: &str = "dsl.eval.pipe_handle_mismatch";

/// `WITH_IO` pipe endpoint holding a non-PIPE value. Takes the actual
/// type name and the offending value; `Debug` rendering lives here.
/// One key covers both match arms since the outer text is identical.
pub fn eval_pipe_handle_mismatch(actual: &str, value: &super::Value) -> Diagnostic {
    let message = format!("TypeMismatch: expected {PIPE_TYPE_NAME}, got {actual} ({value:?})");
    let got_text = format!("{value:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_PIPE_HANDLE_MISMATCH,
        message,
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual), (FIELD_GOT, &got_text)]),
    )
}

/// `ASYNC` scope observing cancellation. Parameterless: the wording
/// names the surface; no operand varies.
pub fn eval_async_cancelled() -> Diagnostic {
    Diagnostic::new(
        KEY_EVAL_ASYNC_CANCELLED,
        format!("{KEYWORD_ASYNC} task cancelled"),
        Diagnostic::make_fields(&[]),
    )
}

/// `ASYNC` background thread panicking. Takes the captured panic detail
/// (payload text or the historic fallback). The message carries the
/// detail verbatim so the re-emit text stays byte-identical; the key
/// makes the thread boundary machine readable. No source rides along.
pub fn eval_async_thread_panicked(detail: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_EVAL_ASYNC_THREAD_PANICKED,
        detail.to_string(),
        Diagnostic::make_fields(&[(FIELD_DETAIL, detail)]),
    )
}

/// Pipeline `EXIT` request. Takes the numeric code; the message matches
/// the historic carrier text byte-identically and the code rides as the
/// `code` field. No `ExitRequest` source rides along: the key plus field
/// carry the code (recognized by both exit-code walkers), so `{err:#}`
/// renders the message once instead of duplicating it behind an
/// identical source node. Shared by `handlers::exit` (H4) and the
/// `ThreadJoinHandle` bare-exit relay.
pub fn eval_exit_requested(code: i64) -> Diagnostic {
    let code_text = code.to_string();
    Diagnostic::new(
        KEY_EVAL_EXIT_REQUESTED,
        format!("{KEYWORD_EXIT} requested with code {code}"),
        Diagnostic::make_fields(&[(FIELD_CODE, &code_text)]),
    )
}

/// Code carried by the keyed exit-requested diagnostic, if this node
/// is one. Single owner for the key-plus-field predicate:
/// serialization (`eval_exit_requested`) and parsing live together,
/// so both exit-code walkers delegate here instead of restating
/// the strings. Reads the `code` field so the bare-exit relay needs
/// no identical `ExitRequest` source node (which would duplicate
/// `{err:#}`).
pub(super) fn eval_exit_requested_code(diag: &Diagnostic) -> Option<i64> {
    if diag.key() != KEY_EVAL_EXIT_REQUESTED {
        return None;
    }
    diag.fields().get(FIELD_CODE)?.parse::<i64>().ok()
}

pub const KEY_DSL_EVAL_SNAPSHOT_CONTEXT: &str = "dsl.eval.snapshot_context";

/// Outer snapshot context for a failed run. Takes the already
/// rendered failure text plus the snapshot section verbatim
/// (filesystem tree or pending notice); the message joins both
/// exactly as the historic flattened renderer did, so `Display`
/// stays byte-identical while the snapshot also rides as the
/// `snapshot` field. Callers attach the failing diagnostic (or a
/// bare `ExitRequest` when no keyed carrier exists) via
/// `with_source` so keys and codes survive without flattening
/// the chain. One owner for the snapshot wrapper.
pub fn eval_run_snapshot_context(failure: &str, snapshot: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_SNAPSHOT_CONTEXT,
        format!("{failure}\n{snapshot}"),
        Diagnostic::make_fields(&[(FIELD_SNAPSHOT, snapshot)]),
    )
}

pub const KEY_DSL_EVAL_ASYNC_EXIT_STATUS: &str = "dsl.eval.async_exit_status";

/// Background task exiting nonzero. Takes the named task id when the
/// task is named (`None` for anonymous pipeline handles) and the
/// platform exit status; the two surfaces share one key. The status
/// renders through the shared exit helper. Numeric codes ride as the
/// `code` field; signal terminations without a code ride as the
/// `status` field with the platform rendering.
pub fn eval_async_exit_status(task: Option<u64>, status: &std::process::ExitStatus) -> Diagnostic {
    let status_text = super::exit::describe_exit_status(status);
    let code_text = super::exit::exit_status_code(status).map(|code| code.to_string());
    let message = match task {
        Some(id) => format!("named {KEYWORD_ASYNC} task {id} exited with status {status_text}"),
        None => format!("{KEYWORD_ASYNC} process exited with status {status_text}"),
    };
    let task_text = task.map(|id| id.to_string());
    let mut fields: Vec<(&str, &str)> = Vec::with_capacity(2);
    if let Some(task) = task_text.as_deref() {
        fields.push((FIELD_TASK, task));
    }
    match code_text.as_deref() {
        Some(code) => fields.push((FIELD_CODE, code)),
        None => fields.push((FIELD_STATUS, &status_text)),
    }
    Diagnostic::new(
        KEY_DSL_EVAL_ASYNC_EXIT_STATUS,
        message,
        Diagnostic::make_fields(&fields),
    )
}

pub const KEY_DSL_EVAL_FLOW_CROSSES_REMOTE: &str = "dsl.eval.flow_crosses_remote";

/// Runtime flow word crossing a `REMOTE` boundary. Takes the 1-based
/// step number and the word; mirrors the static async/func/block
/// family, with the runtime article preserved verbatim.
pub fn eval_flow_crosses_remote(step: usize, word: &str) -> Diagnostic {
    let message = format!("step {step}: {word} cannot cross a {KEYWORD_REMOTE} boundary");
    Diagnostic::new(
        KEY_DSL_EVAL_FLOW_CROSSES_REMOTE,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_FLOW, word)]),
    )
}

pub const KEY_DSL_EVAL_STDIN_LOCK_FAILED: &str = "dsl.eval.stdin_lock_failed";

/// Stdin stream lock poisoned (a worker thread panicked while holding
/// it). Takes the invoking verb; every site reports the same shape,
/// so one key covers READ, READ_LINE, WRITE, APPEND, EXPAND, and the
/// assert drain paths. The poison flag carries no detail, so no
/// source rides along.
pub fn eval_stdin_lock_failed(func: &str) -> Diagnostic {
    let message = format!("failed to lock stdin for {func}");
    Diagnostic::new(
        KEY_DSL_EVAL_STDIN_LOCK_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func)]),
    )
}

pub const KEY_DSL_EVAL_STDIN_READ_FAILED: &str = "dsl.eval.stdin_read_failed";

/// Stdin chunk read failure. Takes the invoking verb when the message
/// names one (`None` for the bare READ/READ_LINE/EXPAND paths) and
/// the underlying I/O failure; the text is inlined, so no source
/// rides along. One key covers both shapes, mirroring
/// `eval_async_exit_status` and its optional task field.
pub fn eval_stdin_read_failed(func: Option<&str>, reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = match func {
        Some(verb) => format!("failed to read from stdin for {verb}: {reason_text}"),
        None => format!("failed to read from stdin: {reason_text}"),
    };
    let mut fields: Vec<(&str, &str)> = Vec::with_capacity(2);
    if let Some(verb) = func {
        fields.push((FIELD_FUNC, verb));
    }
    fields.push((FIELD_REASON, &reason_text));
    Diagnostic::new(
        KEY_DSL_EVAL_STDIN_READ_FAILED,
        message,
        Diagnostic::make_fields(&fields),
    )
}

pub const KEY_DSL_EVAL_ASSERT_STDIN_OVERFLOW: &str = "dsl.eval.assert_stdin_overflow";

/// Exact-match stdin drain exceeding the byte cap. Takes the invoking
/// verb; the cap and the remediation are fixed, so the verb is the
/// only field. No source rides along.
pub fn eval_assert_stdin_overflow(verb: &str) -> Diagnostic {
    let message = format!(
        "{verb} stdin exceeded the 8 MiB exact buffer; assert via pipe targets or harness expect.stdout"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_STDIN_OVERFLOW,
        message,
        Diagnostic::make_fields(&[(FIELD_VERB, verb)]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_STDOUT_OVERFLOW: &str = "dsl.eval.assert_stdout_overflow";

/// Trial-cumulative exact stdout already overflowed. Takes the invoking
/// verb; the cap and the remediation are fixed, so the verb is the
/// only field. No source rides along.
pub fn eval_assert_stdout_overflow(verb: &str) -> Diagnostic {
    let message = format!(
        "{verb} stdout overflowed the 8 MiB exact buffer; assert via pipe targets or harness expect.stdout"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_STDOUT_OVERFLOW,
        message,
        Diagnostic::make_fields(&[(FIELD_VERB, verb)]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_NO_EXACT_CAPTURE: &str = "dsl.eval.assert_no_exact_capture";

/// Exact stdout read with no capture registered for the generation.
/// Takes the invoking verb; no source rides along.
pub fn eval_assert_no_exact_capture(verb: &str) -> Diagnostic {
    let message = format!("{verb} stdout has no exact capture registered");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_NO_EXACT_CAPTURE,
        message,
        Diagnostic::make_fields(&[(FIELD_VERB, verb)]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_HASH_MISMATCH: &str = "dsl.eval.assert_hash_mismatch";

/// Assert `--hash` digest mismatch. Takes the invoking verb, the
/// expected hex digest, and the computed hex digest; `Debug`
/// rendering is not needed, both sides are hex text. No source
/// rides along.
pub fn eval_assert_hash_mismatch(verb: &str, expected: &str, computed: &str) -> Diagnostic {
    let message = format!("{verb} --hash mismatch: expected {expected}, computed {computed}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_HASH_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_VERB, verb),
            (FIELD_EXPECTED, expected),
            (FIELD_COMPUTED, computed),
        ]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_HASH_MATCH: &str = "dsl.eval.assert_hash_match";

/// Assert `--hash` unexpected match under `ASSERT_NE`. Takes the
/// invoking verb and the matching digest. No source rides along.
pub fn eval_assert_hash_match(verb: &str, sha: &str) -> Diagnostic {
    let message = format!("{verb} --hash match: content matches {sha}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_HASH_MATCH,
        message,
        Diagnostic::make_fields(&[(FIELD_VERB, verb), (FIELD_SHA, sha)]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_HASH_NEEDS_STRING: &str = "dsl.eval.assert_hash_needs_string";

/// Assert `--hash` with a non-string actual. Takes the invoking verb
/// and the offending value; `Debug` rendering lives here.
pub fn eval_assert_hash_needs_string(verb: &str, actual: &super::Value) -> Diagnostic {
    let message = format!("{verb} --hash needs a string actual, found {actual:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_HASH_NEEDS_STRING,
        message,
        Diagnostic::make_fields(&[(FIELD_VERB, verb), (FIELD_ACTUAL, &format!("{actual:?}"))]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_STREAM_MISMATCH: &str = "dsl.eval.assert_stream_mismatch";

/// Assert stream mismatch when the expected side is an optional
/// value (missing or non-string). Takes the invoking verb, the
/// optional expected value, and the actual text; `Debug` rendering
/// lives here for both sides.
pub fn eval_assert_stream_mismatch(
    verb: &str,
    expected: Option<&super::Value>,
    actual: &str,
) -> Diagnostic {
    let message = format!("{verb} stream mismatch\nexpected: {expected:?}\nactual:   {actual:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_STREAM_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_VERB, verb),
            (FIELD_EXPECTED, &format!("{expected:?}")),
            (FIELD_ACTUAL, actual),
        ]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_STREAM_MISMATCH_TEXT: &str = "dsl.eval.assert_stream_mismatch_text";

/// Assert stream mismatch when both sides are text. Takes the
/// invoking verb, the expected text, and the actual text; `Debug`
/// rendering lives here.
pub fn eval_assert_stream_mismatch_text(verb: &str, expected: &str, actual: &str) -> Diagnostic {
    let message = format!("{verb} stream mismatch\nexpected: {expected:?}\nactual:   {actual:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_STREAM_MISMATCH_TEXT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_VERB, verb),
            (FIELD_EXPECTED, expected),
            (FIELD_ACTUAL, actual),
        ]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_STREAM_UNEXPECTED_EQUAL: &str =
    "dsl.eval.assert_stream_unexpected_equal";

/// Assert stream unexpectedly equal under `ASSERT_NE`. Takes the
/// invoking verb and the duplicated text; `Debug` rendering lives
/// here.
pub fn eval_assert_stream_unexpected_equal(verb: &str, expected: &str) -> Diagnostic {
    let message = format!("{verb} stream unexpectedly equal: {expected:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_STREAM_UNEXPECTED_EQUAL,
        message,
        Diagnostic::make_fields(&[(FIELD_VERB, verb), (FIELD_EXPECTED, expected)]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_STDERR_UNSUPPORTED: &str = "dsl.eval.assert_stderr_unsupported";

/// Assert over `stderr`, which exact equality does not support.
/// Takes the invoking verb; the remediation names the shared
/// `ASSERT_CONTAINS` keyword constant so bytes stay identical.
pub fn eval_assert_stderr_unsupported(verb: &str) -> Diagnostic {
    let message =
        format!("{verb} over stderr is not supported; use {KEYWORD_ASSERT_CONTAINS} stderr ...");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_STDERR_UNSUPPORTED,
        message,
        Diagnostic::make_fields(&[(FIELD_VERB, verb)]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_REQUIRES_EXPECTED: &str = "dsl.eval.assert_requires_expected";

/// Assert without an expected value. Takes the invoking verb; no
/// source rides along.
pub fn eval_assert_requires_expected(verb: &str) -> Diagnostic {
    let message = format!("{verb} requires an expected value");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_REQUIRES_EXPECTED,
        message,
        Diagnostic::make_fields(&[(FIELD_VERB, verb)]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_VALUE_MISMATCH: &str = "dsl.eval.assert_value_mismatch";

/// Assert value mismatch. Takes the invoking verb and both values;
/// `Debug` rendering lives here.
pub fn eval_assert_value_mismatch(
    verb: &str,
    expected: &super::Value,
    actual: &super::Value,
) -> Diagnostic {
    let message = format!("{verb} mismatch\nexpected: {expected:?}\nactual:   {actual:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_VALUE_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_VERB, verb),
            (FIELD_EXPECTED, &format!("{expected:?}")),
            (FIELD_ACTUAL, &format!("{actual:?}")),
        ]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_VALUE_UNEXPECTED_EQUAL: &str =
    "dsl.eval.assert_value_unexpected_equal";

/// Assert values unexpectedly equal under `ASSERT_NE`. Takes the
/// invoking verb and both values; `Debug` rendering lives here.
pub fn eval_assert_value_unexpected_equal(
    verb: &str,
    expected: &super::Value,
    actual: &super::Value,
) -> Diagnostic {
    let message =
        format!("{verb} mismatch: values are equal\nexpected: {expected:?}\nactual:   {actual:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_VALUE_UNEXPECTED_EQUAL,
        message,
        Diagnostic::make_fields(&[
            (FIELD_VERB, verb),
            (FIELD_EXPECTED, &format!("{expected:?}")),
            (FIELD_ACTUAL, &format!("{actual:?}")),
        ]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_PIPE_MISMATCH: &str = "dsl.eval.assert_pipe_mismatch";

/// Assert pipe mismatch when the expected side is an optional
/// value (missing or non-string). Takes the invoking verb, the
/// optional expected value, and the actual text; `Debug` rendering
/// lives here for the expected side.
pub fn eval_assert_pipe_mismatch(
    verb: &str,
    expected: Option<&super::Value>,
    actual: &str,
) -> Diagnostic {
    let message = format!("{verb} pipe mismatch\nexpected: {expected:?}\nactual:   {actual:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_PIPE_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_VERB, verb),
            (FIELD_EXPECTED, &format!("{expected:?}")),
            (FIELD_ACTUAL, actual),
        ]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_PIPE_MISMATCH_TEXT: &str = "dsl.eval.assert_pipe_mismatch_text";

/// Assert pipe mismatch when both sides are text. Takes the invoking
/// verb, the expected text, and the actual text; `Debug` rendering
/// lives here.
pub fn eval_assert_pipe_mismatch_text(verb: &str, expected: &str, actual: &str) -> Diagnostic {
    let message = format!("{verb} pipe mismatch\nexpected: {expected:?}\nactual:   {actual:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_PIPE_MISMATCH_TEXT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_VERB, verb),
            (FIELD_EXPECTED, expected),
            (FIELD_ACTUAL, actual),
        ]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_PIPE_UNEXPECTED_EQUAL: &str = "dsl.eval.assert_pipe_unexpected_equal";

/// Assert pipe unexpectedly equal under `ASSERT_NE`. Takes the
/// invoking verb and the duplicated text; `Debug` rendering lives
/// here.
pub fn eval_assert_pipe_unexpected_equal(verb: &str, expected: &str) -> Diagnostic {
    let message = format!("{verb} pipe unexpectedly equal: {expected:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_PIPE_UNEXPECTED_EQUAL,
        message,
        Diagnostic::make_fields(&[(FIELD_VERB, verb), (FIELD_EXPECTED, expected)]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_CONTAINS_STR_MISMATCH: &str = "dsl.eval.assert_contains_str_mismatch";

/// Containment mismatch over a string haystack. Takes the invoking
/// verb, the needle, and the haystack text; `Debug` rendering of
/// the haystack lives here.
pub fn eval_assert_contains_str_mismatch(verb: &str, needle: &str, actual: &str) -> Diagnostic {
    let message = format!("{verb} did not contain '{needle}'; actual: {actual:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_CONTAINS_STR_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_VERB, verb),
            (FIELD_NEEDLE, needle),
            (FIELD_ACTUAL, actual),
        ]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_CONTAINS_VALUE_MISMATCH: &str =
    "dsl.eval.assert_contains_value_mismatch";

/// Containment mismatch over a non-string value (list or the
/// whole value). Takes the invoking verb, the needle, and the
/// offending value; `Debug` rendering of the value lives here.
pub fn eval_assert_contains_value_mismatch(
    verb: &str,
    needle: &str,
    actual: &super::Value,
) -> Diagnostic {
    let message = format!("{verb} did not contain '{needle}'; actual: {actual:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_CONTAINS_VALUE_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_VERB, verb),
            (FIELD_NEEDLE, needle),
            (FIELD_ACTUAL, &format!("{actual:?}")),
        ]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_CONTAINS_MISSING: &str = "dsl.eval.assert_contains_missing";

/// Containment miss with no emitted detail (map key miss, missing
/// window). Takes the invoking verb and the needle.
pub fn eval_assert_contains_missing(verb: &str, needle: &str) -> Diagnostic {
    let message = format!("{verb} did not contain '{needle}'");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_CONTAINS_MISSING,
        message,
        Diagnostic::make_fields(&[(FIELD_VERB, verb), (FIELD_NEEDLE, needle)]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_CONTAINS_NEEDS_HAYSTACK: &str =
    "dsl.eval.assert_contains_needs_haystack";

/// Containment over a non-string/list/map haystack. Takes the
/// invoking verb and the offending value; `Debug` rendering lives
/// here.
pub fn eval_assert_contains_needs_haystack(verb: &str, actual: &super::Value) -> Diagnostic {
    let message = format!("{verb} needs a string, list, or map haystack, found {actual:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_CONTAINS_NEEDS_HAYSTACK,
        message,
        Diagnostic::make_fields(&[(FIELD_VERB, verb), (FIELD_ACTUAL, &format!("{actual:?}"))]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_CONTAINS_EMITTED_MISMATCH: &str =
    "dsl.eval.assert_contains_emitted_mismatch";

/// Containment mismatch with emitted window detail. Takes the
/// invoking verb, the needle, and the emitted buffer; trimming
/// lives here so all three call sites share one wording.
pub fn eval_assert_contains_emitted_mismatch(
    verb: &str,
    needle: &str,
    emitted: &str,
) -> Diagnostic {
    let trimmed = emitted.trim_end();
    let message = format!("{verb} did not contain '{needle}'; emitted:\n{trimmed}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_CONTAINS_EMITTED_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_VERB, verb),
            (FIELD_NEEDLE, needle),
            (FIELD_EMITTED, trimmed),
        ]),
    )
}

pub const KEY_DSL_EVAL_ASSERT_CONTAINS_PIPE_MISMATCH: &str =
    "dsl.eval.assert_contains_pipe_mismatch";

/// Containment mismatch over a pipe buffer. Takes the invoking verb,
/// the needle, and the pipe text; `Debug` rendering of the pipe
/// text lives here.
pub fn eval_assert_contains_pipe_mismatch(verb: &str, needle: &str, hay: &str) -> Diagnostic {
    let message = format!("{verb} did not contain '{needle}'; pipe held {hay:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ASSERT_CONTAINS_PIPE_MISMATCH,
        message,
        Diagnostic::make_fields(&[(FIELD_VERB, verb), (FIELD_NEEDLE, needle), (FIELD_HAY, hay)]),
    )
}

pub const KEY_DSL_EVAL_BREAK_OUTSIDE_LOOP: &str = "dsl.eval.break_outside_loop";

/// Bare `BREAK` outside any loop. Parameterless: the keyword is
/// fixed, so no fields vary. No source rides along.
pub fn eval_break_outside_loop() -> Diagnostic {
    let message = format!("{KEYWORD_BREAK} outside loop");
    Diagnostic::new(
        KEY_DSL_EVAL_BREAK_OUTSIDE_LOOP,
        message,
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_CONTINUE_OUTSIDE_LOOP: &str = "dsl.eval.continue_outside_loop";

/// Bare `CONTINUE` outside any loop. Parameterless: the keyword is
/// fixed, so no fields vary. No source rides along.
pub fn eval_continue_outside_loop() -> Diagnostic {
    let message = format!("{KEYWORD_CONTINUE} outside loop");
    Diagnostic::new(
        KEY_DSL_EVAL_CONTINUE_OUTSIDE_LOOP,
        message,
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_CAPTURE_FLOW_OUTSIDE_LOOP: &str = "dsl.eval.capture_flow_outside_loop";

/// Flow word escaping a capture boundary. Takes the 1-based step
/// number and the word (`BREAK`/`CONTINUE`); quoting lives here.
/// One key covers both words, mirroring `check_flow_outside_loop`.
pub fn eval_capture_flow_outside_loop(step: usize, word: &str) -> Diagnostic {
    let message = format!("step {step}: {word} outside loop (cannot be captured)");
    Diagnostic::new(
        KEY_DSL_EVAL_CAPTURE_FLOW_OUTSIDE_LOOP,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_FLOW, word)]),
    )
}

pub const KEY_DSL_EVAL_CAPTURE_RETURN_OUTSIDE_FUNCTION: &str =
    "dsl.eval.capture_return_outside_function";

/// `RETURN` escaping a capture boundary. Takes the 1-based step
/// number. No source rides along.
pub fn eval_capture_return_outside_function(step: usize) -> Diagnostic {
    let message = format!("step {step}: {KEYWORD_RETURN} outside function (cannot be captured)");
    Diagnostic::new(
        KEY_DSL_EVAL_CAPTURE_RETURN_OUTSIDE_FUNCTION,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string())]),
    )
}

pub const KEY_DSL_EVAL_BLOCK_FLOW_CROSSES_BLOCK: &str = "dsl.eval.block_flow_crosses_block";

/// Flow word escaping an inline block value. Takes the 1-based step
/// number and the word; one key covers `BREAK` and `CONTINUE`,
/// mirroring `eval_call_flow_crosses_func`. No source rides along.
pub fn eval_block_flow_crosses_block(step: usize, word: &str) -> Diagnostic {
    let message = format!("step {step}: {word} cannot cross block boundary");
    Diagnostic::new(
        KEY_DSL_EVAL_BLOCK_FLOW_CROSSES_BLOCK,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_FLOW, word)]),
    )
}

pub const KEY_DSL_EVAL_ASYNC_FLOW_CROSSES_ASYNC: &str = "dsl.eval.async_flow_crosses_async";

/// Flow word escaping an `ASYNC` body. Takes the 1-based step number
/// and the word; one key covers `BREAK`, `CONTINUE`, and `RETURN`,
/// mirroring `eval_call_flow_crosses_func`. No source rides along.
pub fn eval_async_flow_crosses_async(step: usize, word: &str) -> Diagnostic {
    let message = format!("step {step}: {word} cannot cross {KEYWORD_ASYNC} boundary");
    Diagnostic::new(
        KEY_DSL_EVAL_ASYNC_FLOW_CROSSES_ASYNC,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_FLOW, word)]),
    )
}

pub const KEY_DSL_EVAL_CAPTURE_WITH_IO_STDOUT: &str = "dsl.eval.capture_with_io_stdout";

/// Capture over `IMPORT`/`CALL` with a `WITH_IO` stdout pipe sink.
/// Takes the invoking keyword (`LET`/`CONST`); the remediation names
/// the shared keyword and type constants. No source rides along: the
/// guard fails before any capture runs.
pub fn eval_capture_with_io_stdout(kw: &str) -> Diagnostic {
    let message = format!(
        "{kw} capture cannot use {KEYWORD_WITH_IO} [stdout=$var]; the capture binds the {KEYWORD_RETURN} value"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_CAPTURE_WITH_IO_STDOUT,
        message,
        Diagnostic::make_fields(&[(FIELD_KEYWORD, kw)]),
    )
}

pub const KEY_DSL_EVAL_CAPTURE_NOT_UTF8: &str = "dsl.eval.capture_not_utf8";

/// Capture sink that is not valid UTF-8. Takes the invoking keyword,
/// the variable spelling, and the underlying failure by value: the
/// original site built a flat `anyhow!` string over a `Diagnostic`,
/// so the bare outer text rides with the concrete diagnostic as
/// chained source and the chain depth is unchanged.
pub fn eval_capture_not_utf8(kw: &str, var: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("{kw} ${var} capture is not valid UTF-8");
    Diagnostic::new(
        KEY_DSL_EVAL_CAPTURE_NOT_UTF8,
        message,
        Diagnostic::make_fields(&[
            (FIELD_KEYWORD, kw),
            (FIELD_VAR, var),
            (FIELD_REASON, &reason_text),
        ]),
    )
    .with_source(std::sync::Arc::new(reason))
}

pub const KEY_DSL_EVAL_WITH_IO_TTY_LIVE_PIPE: &str = "dsl.eval.with_io_tty_live_pipe";

/// `WITH_IO` terminal stdio arriving on a live OS pipe. Takes the
/// stream name (`stdin`/`stdout`); one key covers both, mirroring
/// `eval_with_io_duplicate_stream`. No source rides along.
pub fn eval_with_io_tty_live_pipe(stream: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_WITH_IO} [tty] {stream} cannot arrive on a live OS pipe; bind a script pipe with {stream}=$var"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_WITH_IO_TTY_LIVE_PIPE,
        message,
        Diagnostic::make_fields(&[(FIELD_STREAM, stream)]),
    )
}

pub const KEY_DSL_EVAL_WRITE_LIVE_PIPE: &str = "dsl.eval.write_live_pipe";

/// DSL output arriving on a live OS pipe. Takes the stream name
/// (`stdout`/`stderr`); one key covers `write_stdout` and
/// `write_stderr`, mirroring `eval_with_io_tty_live_pipe`. The message
/// stays stream-free (identical bytes at both sites); the stream rides
/// as a structured field. No source rides along: the defensive arm
/// carries no underlying error.
pub fn eval_write_live_pipe(stream: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_WRITE_LIVE_PIPE,
        "cannot write DSL output to a live OS pipe".to_string(),
        Diagnostic::make_fields(&[(FIELD_STREAM, stream)]),
    )
}

pub const KEY_DSL_EVAL_ASYNC_ENTRY_UNAVAILABLE: &str = "dsl.eval.async_entry_unavailable";

/// `ASYNC` worker missing its spawned entry. Parameterless: the
/// original site discards the channel error, so the message stands
/// alone with no source.
pub fn eval_async_entry_unavailable() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_ASYNC_ENTRY_UNAVAILABLE,
        format!("{KEYWORD_ASYNC} task entry unavailable"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_TASK_VAR_UNDEFINED: &str = "dsl.eval.task_var_undefined";

/// Task-handle variable that is not defined. Takes the bare variable
/// name; quoting lives here. One key covers the single-handle
/// `AWAIT`, list-`AWAIT`, and `CANCEL` lookups: the failure mode is
/// identical and the message names no invoker. No source rides along.
pub fn eval_task_var_undefined(var: &str) -> Diagnostic {
    let message = format!("variable '${var}' is not defined");
    Diagnostic::new(
        KEY_DSL_EVAL_TASK_VAR_UNDEFINED,
        message,
        Diagnostic::make_fields(&[(FIELD_VAR, var)]),
    )
}

pub const KEY_DSL_EVAL_TASK_NOT_HANDLE: &str = "dsl.eval.task_not_handle";

/// Variable holding a non-handle in task position. Takes the bare
/// variable name; quoting lives here. One key covers the `AWAIT` and
/// `CANCEL` resolvers. No source rides along.
pub fn eval_task_not_handle(var: &str) -> Diagnostic {
    let message = format!("variable '${var}' is not a task handle");
    Diagnostic::new(
        KEY_DSL_EVAL_TASK_NOT_HANDLE,
        message,
        Diagnostic::make_fields(&[(FIELD_VAR, var)]),
    )
}

pub const KEY_DSL_EVAL_TASK_NOT_FOUND: &str = "dsl.eval.task_not_found";

/// Task id with no live registry entry. Takes the already-sigil'd
/// label (`$var` or `$var[idx]`); quoting lives here. One key covers
/// the id lookup and the double-await guard: both render the same
/// sentence. No source rides along.
pub fn eval_task_not_found(label: &str) -> Diagnostic {
    let message = format!("task handle for '{label}' was not found or has already been awaited");
    Diagnostic::new(
        KEY_DSL_EVAL_TASK_NOT_FOUND,
        message,
        Diagnostic::make_fields(&[(FIELD_LABEL, label)]),
    )
}

pub const KEY_DSL_EVAL_AWAIT_CANCELLED: &str = "dsl.eval.await_cancelled";

/// `AWAIT` observing external cancellation. Takes the bare variable
/// (or `var[idx]` member) name; the `$` lives here. One key covers
/// the claim-time and poll-loop observations. No source rides along:
/// cancellation carries no error payload.
pub fn eval_await_cancelled(var: &str) -> Diagnostic {
    let message = format!("{KEYWORD_AWAIT} task '${var}' was cancelled");
    Diagnostic::new(
        KEY_DSL_EVAL_AWAIT_CANCELLED,
        message,
        Diagnostic::make_fields(&[(FIELD_VAR, var)]),
    )
}

pub const KEY_DSL_EVAL_AWAIT_MEMBER_NOT_HANDLE: &str = "dsl.eval.await_member_not_handle";

/// List-`AWAIT` member holding a non-handle. Takes the already-sigil'd
/// member label and the member's type name; quoting lives here. No
/// source rides along.
pub fn eval_await_member_not_handle(label: &str, got: &str) -> Diagnostic {
    let message = format!("{KEYWORD_AWAIT} '{label}' is not a task handle, got {got}");
    Diagnostic::new(
        KEY_DSL_EVAL_AWAIT_MEMBER_NOT_HANDLE,
        message,
        Diagnostic::make_fields(&[(FIELD_LABEL, label), (FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_EVAL_AWAIT_TIMEOUT: &str = "dsl.eval.await_timeout";

/// `AWAIT` preempted by its `TIMEOUT` deadline. Takes the bare
/// variable name. No source rides along: the deadline owns the kill.
pub fn eval_await_timeout(var: &str) -> Diagnostic {
    let message = format!("{KEYWORD_AWAIT} task '${var}' interrupted by {KEYWORD_TIMEOUT}");
    Diagnostic::new(
        KEY_DSL_EVAL_AWAIT_TIMEOUT,
        message,
        Diagnostic::make_fields(&[(FIELD_VAR, var)]),
    )
}

pub const KEY_DSL_EVAL_AWAIT_EXIT_STATUS: &str = "dsl.eval.await_exit_status";

/// Awaited task exiting nonzero. Takes the bare variable name and the
/// platform exit status; the status renders through the shared exit
/// helper. Numeric codes ride as the `code` field; signal terminations
/// without a code ride as the `status` field. No source rides along.
pub fn eval_await_exit_status(var: &str, status: &std::process::ExitStatus) -> Diagnostic {
    let status_text = super::exit::describe_exit_status(status);
    let code_text = super::exit::exit_status_code(status).map(|code| code.to_string());
    let message = format!("{KEYWORD_AWAIT} task '${var}' failed with status {status_text}");
    let status_field: (&str, &str) = match code_text.as_deref() {
        Some(code) => (FIELD_CODE, code),
        None => (FIELD_STATUS, &status_text),
    };
    Diagnostic::new(
        KEY_DSL_EVAL_AWAIT_EXIT_STATUS,
        message,
        Diagnostic::make_fields(&[(FIELD_VAR, var), status_field]),
    )
}

pub const KEY_DSL_EVAL_AWAIT_FELL_OFF: &str = "dsl.eval.await_fell_off";

/// `AWAIT` capture whose task can return but produced no value. Takes
/// the invoking keyword (`LET`/`CONST`) and both variable spellings;
/// quoting lives here. No source rides along.
pub fn eval_await_fell_off(kw: &str, out_var: &str, task_var: &str) -> Diagnostic {
    let message = format!(
        "{kw} ${out_var} = {KEYWORD_AWAIT} ${task_var} fell off the end without {KEYWORD_RETURN}: the task body can return a value on some path but this run produced none"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_AWAIT_FELL_OFF,
        message,
        Diagnostic::make_fields(&[
            (FIELD_KEYWORD, kw),
            (FIELD_OUT, out_var),
            (FIELD_TASK, task_var),
        ]),
    )
}

pub const KEY_DSL_EVAL_CANCEL_GONE: &str = "dsl.eval.cancel_gone";

/// `CANCEL` on a reaped or unknown task. Takes the bare variable
/// name. One key covers the missing-entry and already-completed arms:
/// both render the same sentence. No source rides along.
pub fn eval_cancel_gone(var: &str) -> Diagnostic {
    let message =
        format!("{KEYWORD_CANCEL}: task '${var}' has already been awaited or does not exist");
    Diagnostic::new(
        KEY_DSL_EVAL_CANCEL_GONE,
        message,
        Diagnostic::make_fields(&[(FIELD_VAR, var)]),
    )
}

pub const KEY_DSL_EVAL_CANCEL_ALREADY: &str = "dsl.eval.cancel_already";

/// `CANCEL` on an already-cancelled task. Takes the bare variable
/// name. No source rides along.
pub fn eval_cancel_already(var: &str) -> Diagnostic {
    let message = format!("{KEYWORD_CANCEL}: task '${var}' was already cancelled");
    Diagnostic::new(
        KEY_DSL_EVAL_CANCEL_ALREADY,
        message,
        Diagnostic::make_fields(&[(FIELD_VAR, var)]),
    )
}

pub const KEY_DSL_EVAL_TIMEOUT_DEADLINE: &str = "dsl.eval.timeout_deadline";

/// `TIMEOUT` deadline firing. Takes the rendered budget; the typed
/// diagnostic is the chain head in both arms (a bare diagnostic on
/// the success path, a `with_context` layer over the body error on
/// the failure path, so the key, the fields, and the original chain
/// depth are all preserved). No source rides along on the
/// diagnostic itself.
pub fn eval_timeout_deadline(budget: &str) -> Diagnostic {
    let message = format!("{KEYWORD_TIMEOUT} after {budget} — deadline exceeded");
    Diagnostic::new(
        KEY_DSL_EVAL_TIMEOUT_DEADLINE,
        message,
        Diagnostic::make_fields(&[(FIELD_BUDGET, budget)]),
    )
}

pub const KEY_DSL_EVAL_INSIDE_ISOLATED: &str = "dsl.eval.inside_isolated";

/// Step error attributed inside an `ISOLATED` block. Parameterless:
/// the boundary name is the whole message and the typed diagnostic
/// rides the anyhow context chain as a `Diagnostic` layer (not a
/// stringified message), so the key survives chain traversal.
pub fn eval_inside_isolated() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_INSIDE_ISOLATED,
        format!("inside {KEYWORD_ISOLATED} block"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_ISOLATED_OUTSIDE_ALLOWLIST: &str = "dsl.eval.isolated_outside_allowlist";

/// `INHERIT_ENV` allowlist outside any `ISOLATED` block.
/// Parameterless: the runtime twin of `check_isolated_allowlist`
/// (which carries the static step prefix). Unreachable by
/// construction, so no source rides along.
pub fn eval_isolated_outside_allowlist() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_ISOLATED_OUTSIDE_ALLOWLIST,
        format!("isolated allowlist outside {KEYWORD_ISOLATED}"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_PLACEHOLDER_MISS_TEXT: &str = "dsl.eval.placeholder_miss_text";

/// Lazy placeholder miss with pre-rendered text. Takes the fully
/// formed message verbatim: quoting and remediation already live in
/// the `describe` renderer, so the constructor adds no wrapper and
/// attaches no source.
pub fn eval_placeholder_miss_text(text: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_PLACEHOLDER_MISS_TEXT,
        text.to_string(),
        Diagnostic::make_fields(&[(FIELD_REASON, text)]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_COPY_OUTSIDE_GUEST: &str = "dsl.eval.remote_copy_outside_guest";

/// Flagged `COPY --from-host` / `--to-host` outside a remote guest
/// session. Parameterless: unreachable by construction (the parser
/// only produces flagged copies inside `REMOTE` bodies), so no
/// source rides along.
pub fn eval_remote_copy_outside_guest() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_COPY_OUTSIDE_GUEST,
        format!(
            "{KEYWORD_COPY} --from-host and --to-host execute only inside a remote guest session"
        ),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_REWIND_FAILED: &str = "dsl.eval.remote_rewind_failed";

/// Transfer-stage rewind failure. Takes the underlying I/O failure;
/// the text is inlined, so no source rides along.
pub fn eval_remote_rewind_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("transfer stage rewind failed: {reason_text}");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_REWIND_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_PUSH_FILE_READ_FAILED: &str = "dsl.eval.remote_push_file_read_failed";

/// `REMOTE` push-file staging read failure. Takes the underlying I/O
/// failure; the text is inlined, so no source rides along. Sibling of
/// `eval_remote_rewind_failed` for the `apply_push_file` streaming
/// loop (guest tarball bytes into the host file).
pub fn eval_remote_push_file_read_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_REMOTE} push file read failed: {reason_text}");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_PUSH_FILE_READ_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_PUSH_FILE_WRITE_FAILED: &str =
    "dsl.eval.remote_push_file_write_failed";

/// `REMOTE` push-file staging write failure. Takes the underlying I/O
/// failure; the text is inlined, so no source rides along. Sibling of
/// `eval_remote_rewind_failed` for the `apply_push_file` streaming
/// loop (host file write and flush).
pub fn eval_remote_push_file_write_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_REMOTE} push file write failed: {reason_text}");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_PUSH_FILE_WRITE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_UNKNOWN_VAR: &str = "dsl.eval.remote_unknown_var";

/// `REMOTE` header naming an unknown variable. Takes the target and
/// the name; quoting lives here. The runtime twin of
/// `check_remote_unknown_var` (which renders backticks and a step
/// prefix); this path renders single quotes with no step. No source
/// rides along.
pub fn eval_remote_unknown_var(target: &str, name: &str) -> Diagnostic {
    let message = format!("{KEYWORD_REMOTE} '{target}' uses unknown variable ${name}");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_UNKNOWN_VAR,
        message,
        Diagnostic::make_fields(&[(FIELD_TARGET, target), (FIELD_VAR, name)]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_UNRENDERABLE_VAR: &str = "dsl.eval.remote_unrenderable_var";

/// `REMOTE` header variable with no literal rendering. Takes the name,
/// the value's type name, and the target; quoting lives here. The
/// remediation names the shared keyword constants. The typed diagnostic
/// rides the anyhow context chain over the renderer error (never
/// stringified); no source rides along on the diagnostic itself.
pub fn eval_remote_unrenderable_var(name: &str, actual: &str, target: &str) -> Diagnostic {
    let message = format!(
        "cannot pass ${name}: {actual} into {KEYWORD_REMOTE} '{target}' (pass bytes via {KEYWORD_WITH_IO}, files via the workspace)"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_UNRENDERABLE_VAR,
        message,
        Diagnostic::make_fields(&[
            (FIELD_VAR, name),
            (FIELD_ACTUAL, actual),
            (FIELD_TARGET, target),
        ]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_UNKNOWN_ENV: &str = "dsl.eval.remote_unknown_env";

/// `REMOTE` header naming an unknown env entry. Takes the target and
/// the name; quoting lives here. The runtime twin of
/// `check_remote_undeclared_env` (which carries the static position
/// and remediation); this path stands alone. No source rides along.
pub fn eval_remote_unknown_env(target: &str, name: &str) -> Diagnostic {
    let message = format!("{KEYWORD_REMOTE} '{target}' uses unknown env {name}");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_UNKNOWN_ENV,
        message,
        Diagnostic::make_fields(&[(FIELD_TARGET, target), (FIELD_ENV, name)]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_FETCH_MISSING: &str = "dsl.eval.remote_fetch_missing";

/// `REMOTE` fetch declaration with no host source. Takes the declared
/// host path and the optional underlying failure: `None` on the
/// fast-fail arm, `Some` where the entry-kind probe failed (rendered
/// `{reason:#}` inline with no `with_source`, per the passthrough
/// contract). One key covers both arms.
pub fn eval_remote_fetch_missing(rel: &str, reason: Option<&Diagnostic>) -> Diagnostic {
    let reason_text = reason.map(flatten_chain);
    let message = match &reason_text {
        Some(text) => format!("{KEYWORD_REMOTE} fetch source missing: {rel} ({text})"),
        None => format!("{KEYWORD_REMOTE} fetch source missing: {rel}"),
    };
    let fields = match &reason_text {
        Some(text) => Diagnostic::make_fields(&[(FIELD_REL, rel), (FIELD_REASON, text.as_str())]),
        None => Diagnostic::make_fields(&[(FIELD_REL, rel)]),
    };
    Diagnostic::new(KEY_DSL_EVAL_REMOTE_FETCH_MISSING, message, fields)
}

pub const KEY_DSL_EVAL_REMOTE_FETCH_ENTRY_CAP: &str = "dsl.eval.remote_fetch_entry_cap";

/// `REMOTE` fetch breaching the transfer entry cap. Takes the declared
/// host path and the cap; one key covers every walk site. No source
/// rides along: the cap is the whole verdict.
pub fn eval_remote_fetch_entry_cap(rel: &str, cap: usize) -> Diagnostic {
    let message =
        format!("{KEYWORD_REMOTE} fetch hit the {cap} entry cap: {rel} names too many paths");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_FETCH_ENTRY_CAP,
        message,
        Diagnostic::make_fields(&[(FIELD_REL, rel), (FIELD_CAP, &cap.to_string())]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_FETCH_NO_FILE_NAME: &str = "dsl.eval.remote_fetch_no_file_name";

/// `REMOTE` fetch source with no file name. Takes the declared host
/// path. No source rides along: the `None` filename carries nothing.
pub fn eval_remote_fetch_no_file_name(rel: &str) -> Diagnostic {
    let message = format!("{KEYWORD_REMOTE} fetch source has no file name: {rel}");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_FETCH_NO_FILE_NAME,
        message,
        Diagnostic::make_fields(&[(FIELD_REL, rel)]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_NO_SESSION: &str = "dsl.eval.remote_no_session";

/// `REMOTE` target with no registered session. Takes the target; the
/// remediation names the CLI flag spelling. No source rides along.
pub fn eval_remote_no_session(target: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_REMOTE} '{target}' has no registered session (bind it with --remote {target}=\"<command>\")"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_NO_SESSION,
        message,
        Diagnostic::make_fields(&[(FIELD_TARGET, target)]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_EXIT_STATUS: &str = "dsl.eval.remote_exit_status";

/// Guest `EXIT` relayed as a host failure. Takes the target and the
/// relayed code; the typed diagnostic rides the anyhow context chain
/// over the guest error (never stringified, per the `eval_inside_isolated`
/// precedent). No source rides along on the diagnostic itself.
pub fn eval_remote_exit_status(target: &str, code: i64) -> Diagnostic {
    let message = format!("{KEYWORD_REMOTE} '{target}' exited with code {code}");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_EXIT_STATUS,
        message,
        Diagnostic::make_fields(&[(FIELD_TARGET, target), (FIELD_CODE, &code.to_string())]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_TRANSPORT_FAILED: &str = "dsl.eval.remote_transport_failed";

/// `REMOTE` transport failure. Takes the target; the typed diagnostic
/// rides the anyhow context chain over the runner error (never
/// stringified). No source rides along on the diagnostic itself.
pub fn eval_remote_transport_failed(target: &str) -> Diagnostic {
    let message = format!("{KEYWORD_REMOTE} '{target}' transport failed");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_TRANSPORT_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_TARGET, target)]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_PUSH_DESTINATION_ESCAPES: &str =
    "dsl.eval.remote_push_destination_escapes";

/// Push-symlink destination escaping the workspace. Takes the link
/// path and the join failure; the text is inlined, so no source rides
/// along. `Debug` rendering of the path lives here.
pub fn eval_remote_push_destination_escapes(rel: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!(
        "{KEYWORD_REMOTE} push symlink destination {rel:?} escapes the workspace: {reason_text}"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_PUSH_DESTINATION_ESCAPES,
        message,
        Diagnostic::make_fields(&[(FIELD_REL, rel), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_PUSH_TARGET_OUTSIDE: &str = "dsl.eval.remote_push_target_outside";

/// Push-symlink target resolving outside the workspace. Takes the link
/// path and the join failure; one key covers the absolute, nested,
/// and bare shapings. The text is inlined, so no source rides along.
pub fn eval_remote_push_target_outside(rel: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!(
        "{KEYWORD_REMOTE} push symlink {rel:?} points outside the workspace: {reason_text}"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_PUSH_TARGET_OUTSIDE,
        message,
        Diagnostic::make_fields(&[(FIELD_REL, rel), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_REMOTE_PUSH_SYMLINK_OVER_DIR: &str = "dsl.eval.remote_push_symlink_over_dir";

/// Push-syncback refusing to replace a directory with a symlink.
/// Takes the link path; `Debug` rendering lives here. No source rides
/// along: the entry kind is the whole verdict.
pub fn eval_remote_push_symlink_over_dir(rel: &str) -> Diagnostic {
    let message =
        format!("{KEYWORD_REMOTE} sync-back cannot replace directory {rel:?} with a symlink");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOTE_PUSH_SYMLINK_OVER_DIR,
        message,
        Diagnostic::make_fields(&[(FIELD_REL, rel)]),
    )
}

pub const KEY_DSL_EVAL_RUN_CANCELLED: &str = "dsl.eval.run_cancelled";

/// `RUN` interrupted by cancellation. Takes the rendered command
/// (shell text or pty `what`); one key covers both, the template
/// is identical. No source rides along.
pub fn eval_run_cancelled(command: &str) -> Diagnostic {
    let message = format!("{KEYWORD_RUN} {command} interrupted by cancellation");
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_CANCELLED,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command)]),
    )
}

pub const KEY_DSL_EVAL_RUN_ARGV_CANCELLED: &str = "dsl.eval.run_argv_cancelled";

/// `RUN` argv form interrupted by cancellation. Takes the argv
/// slice; `Debug` rendering lives here. No source rides along.
pub fn eval_run_argv_cancelled(argv: &[String]) -> Diagnostic {
    let message = format!("{KEYWORD_RUN} {argv:?} interrupted by cancellation");
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_ARGV_CANCELLED,
        message,
        Diagnostic::make_fields(&[(FIELD_ARGV, &format!("{argv:?}"))]),
    )
}

pub const KEY_DSL_EVAL_RUN_UNEXPECTED_CAPTURE: &str = "dsl.eval.run_unexpected_capture";

/// `RUN` unexpectedly captured output (background contract
/// breach). Takes the rendered shell command. No source rides
/// along.
pub fn eval_run_unexpected_capture(command: &str) -> Diagnostic {
    let message = format!("{KEYWORD_RUN} {command} unexpectedly captured output");
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_UNEXPECTED_CAPTURE,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command)]),
    )
}

pub const KEY_DSL_EVAL_RUN_ARGV_UNEXPECTED_CAPTURE: &str = "dsl.eval.run_argv_unexpected_capture";

/// `RUN` argv form unexpectedly captured output. Takes the argv
/// slice; `Debug` rendering lives here. No source rides along.
pub fn eval_run_argv_unexpected_capture(argv: &[String]) -> Diagnostic {
    let message = format!("{KEYWORD_RUN} {argv:?} unexpectedly captured output");
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_ARGV_UNEXPECTED_CAPTURE,
        message,
        Diagnostic::make_fields(&[(FIELD_ARGV, &format!("{argv:?}"))]),
    )
}

pub const KEY_DSL_EVAL_RUN_EXIT_STATUS: &str = "dsl.eval.run_exit_status";

/// `RUN` shell form exited non-zero. Takes the rendered command and
/// the platform exit status; status rendering lives in the shared
/// exit helper. Numeric codes ride as the `code` field; signal
/// terminations without a code ride as the `status` field.
/// No source rides along.
pub fn eval_run_exit_status(command: &str, status: &std::process::ExitStatus) -> Diagnostic {
    let status_text = super::exit::describe_exit_status(status);
    let code_text = super::exit::exit_status_code(status).map(|code| code.to_string());
    let message = format!("{KEYWORD_RUN} {command} exited with status {status_text}");
    let status_field: (&str, &str) = match code_text.as_deref() {
        Some(code) => (FIELD_CODE, code),
        None => (FIELD_STATUS, &status_text),
    };
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_EXIT_STATUS,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command), status_field]),
    )
}

pub const KEY_DSL_EVAL_RUN_ARGV_EXIT_STATUS: &str = "dsl.eval.run_argv_exit_status";

/// `RUN` argv form exited non-zero. Takes the argv slice and the
/// platform exit status; status rendering lives in the shared exit
/// helper. Numeric codes ride as the `code` field; signal
/// terminations without a code ride as the `status` field.
/// No source rides along.
pub fn eval_run_argv_exit_status(argv: &[String], status: &std::process::ExitStatus) -> Diagnostic {
    let status_text = super::exit::describe_exit_status(status);
    let code_text = super::exit::exit_status_code(status).map(|code| code.to_string());
    let message = format!("{KEYWORD_RUN} {argv:?} exited with status {status_text}");
    let status_field: (&str, &str) = match code_text.as_deref() {
        Some(code) => (FIELD_CODE, code),
        None => (FIELD_STATUS, &status_text),
    };
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_ARGV_EXIT_STATUS,
        message,
        Diagnostic::make_fields(&[(FIELD_ARGV, &format!("{argv:?}")), status_field]),
    )
}

pub const KEY_DSL_EVAL_RUN_NEEDS_PROGRAM: &str = "dsl.eval.run_needs_program";

/// `RUN` pty form asked to spawn with no program. Takes the rendered
/// `what` (shell argv debug or shell text). No source rides along.
pub fn eval_run_needs_program(command: &str) -> Diagnostic {
    let message = format!("{KEYWORD_RUN} {command} needs at least a program");
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_NEEDS_PROGRAM,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command)]),
    )
}

pub const KEY_DSL_EVAL_RUN_PTY_EXIT_STATUS: &str = "dsl.eval.run_pty_exit_status";

/// `RUN` pty form exited non-zero. Takes the rendered `what` and
/// the numeric code. No source rides along.
pub fn eval_run_pty_exit_status(command: &str, code: i64) -> Diagnostic {
    let message = format!("{KEYWORD_RUN} {command} exited with status {code}");
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_PTY_EXIT_STATUS,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command), (FIELD_CODE, &code.to_string())]),
    )
}

pub const KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG: &str = "dsl.eval.run_exec_requires_arg";

/// `RUN` exec form with no arguments. Parameterless: the keyword
/// and the requirement are fixed. No source rides along.
pub fn eval_run_exec_requires_arg() -> Diagnostic {
    let message = format!("{KEYWORD_RUN} exec form requires at least one argument");
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG,
        message,
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_PIPE_NOT_UTF8: &str = "dsl.eval.pipe_not_utf8";

/// Pipe buffer that is not valid UTF-8. Takes the invoking verb and
/// the conversion failure; `Display` rendering of the failure lives
/// here. One key covers both `ASSERT` equality and `ASSERT_CONTAINS`,
/// mirroring `check_flow_outside_loop`: the verb rides as a
/// structured field. The text is inlined, so no source rides along.
pub fn eval_pipe_not_utf8(verb: &str, reason: &std::string::FromUtf8Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("{verb} pipe content is not UTF-8: {reason_text}");
    Diagnostic::new(
        KEY_DSL_EVAL_PIPE_NOT_UTF8,
        message,
        Diagnostic::make_fields(&[(FIELD_VERB, verb), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_RUN_SPAWN_FAILED: &str = "dsl.eval.run_spawn_failed";

/// `RUN` shell or pty spawn failure. Takes the rendered command
/// (shell text or pty `what`) and the underlying failure verbatim:
/// its message already names the cause, so the wrapper only adds the
/// `RUN` prefix. Renders `{reason:#}` inline with no `with_source`,
/// per the passthrough contract. One key covers both, mirroring
/// `eval_run_cancelled`.
pub fn eval_run_spawn_failed(command: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{KEYWORD_RUN} {command}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_SPAWN_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_COMMAND, command), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_RUN_ARGV_SPAWN_FAILED: &str = "dsl.eval.run_argv_spawn_failed";

/// `RUN` argv spawn failure. Takes the argv slice and the underlying
/// failure verbatim; `Debug` rendering of the argv lives here and
/// `{reason:#}` is inlined with no `with_source`.
pub fn eval_run_argv_spawn_failed(argv: &[String], reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{KEYWORD_RUN} {argv:?}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_ARGV_SPAWN_FAILED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_ARGV, &format!("{argv:?}")),
            (FIELD_REASON, &reason_text),
        ]),
    )
}

pub const KEY_DSL_EVAL_RUN_EXEC_PIPE_ARG: &str = "dsl.eval.run_exec_pipe_arg";

/// Pipe handle in `RUN` argv position. Parameterless: the type name,
/// the `LET` capture recipe, and the `STRING` target are fixed, so no
/// fields vary. No source rides along.
pub fn eval_run_exec_pipe_arg() -> Diagnostic {
    let message = format!(
        "cannot pass {PIPE_TYPE_NAME} as a command argument: pipes carry streams between steps, not text. Capture the producing step's output with {KEYWORD_LET} $var: {STRING_TYPE_NAME} = ... instead."
    );
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_EXEC_PIPE_ARG,
        message,
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_RUN_EXEC_SEMAPHORE_ARG: &str = "dsl.eval.run_exec_semaphore_arg";

/// Semaphore in `RUN` argv position. Parameterless: the wording is
/// fixed. No source rides along.
pub fn eval_run_exec_semaphore_arg() -> Diagnostic {
    let message = format!(
        "cannot pass {SEMAPHORE_TYPE_NAME} as a command argument: semaphores coordinate task access between steps, not text."
    );
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_EXEC_SEMAPHORE_ARG,
        message,
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_RUN_EXEC_PERMIT_ARG: &str = "dsl.eval.run_exec_permit_arg";

/// Permit in `RUN` argv position. Parameterless: the wording is
/// fixed. No source rides along.
pub fn eval_run_exec_permit_arg() -> Diagnostic {
    let message = format!(
        "cannot pass {PERMIT_TYPE_NAME} as a command argument: permits grant scoped task access, not text."
    );
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_EXEC_PERMIT_ARG,
        message,
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_RUN_EXEC_ELEMENT_NEEDS_STRING: &str =
    "dsl.eval.run_exec_element_needs_string";

/// `RUN` exec-form element that is not stringifiable. Takes the
/// rendered `got` (`map` or `task handle task#N`); one key covers
/// both shapes, mirroring `check_flow_outside_loop`. No source rides
/// along.
pub fn eval_run_exec_element_needs_string(got: &str) -> Diagnostic {
    let message = format!("{KEYWORD_RUN} exec form element must be a string, got {got}");
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_EXEC_ELEMENT_NEEDS_STRING,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got)]),
    )
}

pub const KEY_DSL_EVAL_SLEEP_CANCELLED: &str = "dsl.eval.sleep_cancelled";

/// `SLEEP` interrupted by cancellation. Parameterless: the keyword
/// is fixed, so no fields vary. No source rides along.
pub fn eval_sleep_cancelled() -> Diagnostic {
    let message = format!("{KEYWORD_SLEEP} interrupted by cancellation");
    Diagnostic::new(
        KEY_DSL_EVAL_SLEEP_CANCELLED,
        message,
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_COPY_FAILED: &str = "dsl.eval.copy_failed";

/// `COPY` transport failure (resolve, place, or copy). Takes the
/// source, destination, and the underlying failure verbatim; one key
/// covers all five call sites, the `from`/`to` pair rides as
/// structured fields. Renders `{reason:#}` inline with no
/// `with_source`, per the passthrough contract.
pub fn eval_copy_failed(from: &str, to: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{KEYWORD_COPY} {from} {to}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_EVAL_COPY_FAILED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FROM, from),
            (FIELD_TO, to),
            (FIELD_REASON, &reason_text),
        ]),
    )
}

pub const KEY_DSL_EVAL_COPY_GIT_FAILED: &str = "dsl.eval.copy_git_failed";

/// `COPY_GIT` transport failure (resolve or fetch). Takes the
/// revision, source, destination, and the underlying failure
/// verbatim; one key covers both call sites. Renders `{reason:#}`
/// inline with no `with_source`.
pub fn eval_copy_git_failed(rev: &str, from: &str, to: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{KEYWORD_COPY_GIT} {rev} {from} {to}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_EVAL_COPY_GIT_FAILED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_REV, rev),
            (FIELD_FROM, from),
            (FIELD_TO, to),
            (FIELD_REASON, &reason_text),
        ]),
    )
}

pub const KEY_DSL_EVAL_COPY_NO_FILE_NAME: &str = "dsl.eval.copy_no_file_name";

/// `COPY` source with no file name. Takes the display path; quoting
/// lives here. No source rides along.
pub fn eval_copy_no_file_name(display: &str) -> Diagnostic {
    let message = format!("{KEYWORD_COPY} source has no file name: {display}");
    Diagnostic::new(
        KEY_DSL_EVAL_COPY_NO_FILE_NAME,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, display)]),
    )
}

pub const KEY_DSL_EVAL_COPY_DESTINATION_ESCAPES: &str = "dsl.eval.copy_destination_escapes";

/// `COPY` destination escaping the root. Takes the display path
/// and the underlying join failure verbatim; one key covers the
/// single call site. Renders `{reason:#}` inline with no
/// `with_source`.
pub fn eval_copy_destination_escapes(display: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{KEYWORD_COPY} destination escapes root: {display}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_EVAL_COPY_DESTINATION_ESCAPES,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, display), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_SYMLINK_FAILED: &str = "dsl.eval.symlink_failed";

/// `SYMLINK` transport failure (resolve, place, or link). Takes the
/// source, destination, and the underlying failure; one key covers all
/// six call sites, mirroring `eval_copy_failed`. The message stays the
/// bare outer context and the failure rides as the chained source, so
/// `err.chain()` keeps its layers and the snapshot renderer keeps
/// printing `step N (SYMLINK from to)` with the cause under `causes:`
/// (inlining would flatten the chain and move the paren). `anyhow`
/// carries no `std::error::Error` impl, so the full-chain text rides an
/// `Other`-kind io error, collapsing deeper layers the same way the
/// process io ctors collapse to kind plus text. Per the chain contract:
/// no interpolation, source attached.
pub fn eval_symlink_failed(from: &str, to: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_SYMLINK} {from} {to}");
    Diagnostic::new(
        KEY_DSL_EVAL_SYMLINK_FAILED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FROM, from),
            (FIELD_TO, to),
            (FIELD_REASON, &reason_text),
        ]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_SYMLINK_NO_FILE_NAME: &str = "dsl.eval.symlink_no_file_name";

/// `SYMLINK` source with no file name. Takes the script spelling;
/// quoting lives here. No source rides along (`Option` context, no
/// underlying error).
pub fn eval_symlink_no_file_name(from: &str) -> Diagnostic {
    let message = format!("{KEYWORD_SYMLINK} source has no file name: {from}");
    Diagnostic::new(
        KEY_DSL_EVAL_SYMLINK_NO_FILE_NAME,
        message,
        Diagnostic::make_fields(&[(FIELD_FROM, from)]),
    )
}

pub const KEY_DSL_EVAL_ARCHIVE_FAILED: &str = "dsl.eval.archive_failed";

/// `ARCHIVE` step failure. Takes the script spellings and the
/// underlying failure. Bare outer context plus chained source,
/// matching `eval_symlink_failed`, so `err.chain()` keeps its layers
/// for the snapshot renderer. One key covers every fallible op under
/// the pack path (resolve, listing, join, stat, open, append,
/// flush); call sites pass decoded spellings, never `format!`.
pub fn eval_archive_failed(src: &str, dst: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_ARCHIVE} {src} {dst}");
    Diagnostic::new(
        KEY_DSL_EVAL_ARCHIVE_FAILED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_SRC, src),
            (FIELD_DST, dst),
            (FIELD_REASON, &reason_text),
        ]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_ARCHIVE_NO_FILE_NAME: &str = "dsl.eval.archive_no_file_name";

/// `ARCHIVE` source with no file name. Takes the script spellings
/// and the resolved display; quoting lives here. No source rides
/// along (`Option` context, no underlying error).
pub fn eval_archive_no_file_name(src: &str, dst: &str, display: &str) -> Diagnostic {
    let message = format!("{KEYWORD_ARCHIVE} {src} {dst}: source has no file name: {display}");
    Diagnostic::new(
        KEY_DSL_EVAL_ARCHIVE_NO_FILE_NAME,
        message,
        Diagnostic::make_fields(&[(FIELD_SRC, src), (FIELD_DST, dst), (FIELD_DISPLAY, display)]),
    )
}

pub const KEY_DSL_EVAL_ARCHIVE_REFUSES_SYMLINK_SOURCE: &str =
    "dsl.eval.archive_refuses_symlink_source";

/// `ARCHIVE` source that resolves to a symlink. Takes the script
/// spellings; `Debug` rendering of the spelling lives here. The probe
/// fails closed before any packing, so no source rides along.
pub fn eval_archive_refuses_symlink_source(src: &str, dst: &str) -> Diagnostic {
    let message = format!("{KEYWORD_ARCHIVE} {src} {dst}: refuses to pack symlink source {src:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ARCHIVE_REFUSES_SYMLINK_SOURCE,
        message,
        Diagnostic::make_fields(&[(FIELD_SRC, src), (FIELD_DST, dst)]),
    )
}

pub const KEY_DSL_EVAL_ARCHIVE_REFUSES_SYMLINK: &str = "dsl.eval.archive_refuses_symlink";

/// `ARCHIVE` tree member that is a symlink. Takes the script
/// spellings and the child rel; `Debug` rendering lives here. The
/// listing probe fails closed, so no source rides along.
pub fn eval_archive_refuses_symlink(src: &str, dst: &str, child: &str) -> Diagnostic {
    let message = format!("{KEYWORD_ARCHIVE} {src} {dst}: refuses to pack symlink {child:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ARCHIVE_REFUSES_SYMLINK,
        message,
        Diagnostic::make_fields(&[(FIELD_SRC, src), (FIELD_DST, dst), (FIELD_CHILD, child)]),
    )
}

pub const KEY_DSL_EVAL_ARCHIVE_DESTINATION_IS_SOURCE: &str =
    "dsl.eval.archive_destination_is_source";

/// `ARCHIVE` destination equal to the source. Takes the script
/// spellings; `Debug` rendering of the destination lives here. The
/// guard fails before truncation, so no source rides along.
pub fn eval_archive_destination_is_source(src: &str, dst: &str) -> Diagnostic {
    let message =
        format!("{KEYWORD_ARCHIVE} {src} {dst}: destination {dst:?} cannot be the source itself");
    Diagnostic::new(
        KEY_DSL_EVAL_ARCHIVE_DESTINATION_IS_SOURCE,
        message,
        Diagnostic::make_fields(&[(FIELD_SRC, src), (FIELD_DST, dst)]),
    )
}

pub const KEY_DSL_EVAL_ARCHIVE_DESTINATION_INSIDE_TREE: &str =
    "dsl.eval.archive_destination_inside_tree";

/// `ARCHIVE` destination inside the packed tree. Takes the script
/// spellings; `Debug` rendering of the destination lives here. The
/// guard fails before truncation, so no source rides along.
pub fn eval_archive_destination_inside_tree(src: &str, dst: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_ARCHIVE} {src} {dst}: destination {dst:?} cannot overwrite inside the packed tree"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_ARCHIVE_DESTINATION_INSIDE_TREE,
        message,
        Diagnostic::make_fields(&[(FIELD_SRC, src), (FIELD_DST, dst)]),
    )
}

pub const KEY_DSL_EVAL_UNARCHIVE_FAILED: &str = "dsl.eval.unarchive_failed";

/// `UNARCHIVE` step failure. Takes the script spellings and the
/// underlying failure. Bare outer context plus chained source,
/// matching `eval_symlink_failed`. One key covers every fallible op
/// on the unpack path outside per-member apply (resolve, mkdir,
/// open, driver, deferred mode restore call).
pub fn eval_unarchive_failed(src: &str, dst: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_UNARCHIVE} {src} {dst}");
    Diagnostic::new(
        KEY_DSL_EVAL_UNARCHIVE_FAILED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_SRC, src),
            (FIELD_DST, dst),
            (FIELD_REASON, &reason_text),
        ]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_UNARCHIVE_MEMBER_FAILED: &str = "dsl.eval.unarchive_member_failed";

/// `UNARCHIVE` per-member apply failure. Takes the script spellings
/// and the underlying failure. Bare `member` outer plus chained
/// source; one key covers every fallible op inside the apply
/// callback (sanitize via round-trip, link-ancestor refusal, join,
/// mkdir, open, flush, mode restore).
pub fn eval_unarchive_member_failed(src: &str, dst: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_UNARCHIVE} {src} {dst}: member");
    Diagnostic::new(
        KEY_DSL_EVAL_UNARCHIVE_MEMBER_FAILED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_SRC, src),
            (FIELD_DST, dst),
            (FIELD_REASON, &reason_text),
        ]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_UNARCHIVE_BAD_MAX_BYTES: &str = "dsl.eval.unarchive_bad_max_bytes";

/// `UNARCHIVE` `--max-bytes` parse failure. Takes the script
/// spellings, the raw flag spelling, and the underlying failure.
/// Bare outer plus chained source; `Debug` rendering of the raw
/// spelling lives here.
pub fn eval_unarchive_bad_max_bytes(
    src: &str,
    dst: &str,
    raw: &str,
    reason: Diagnostic,
) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("{KEYWORD_UNARCHIVE} {src} {dst}: --max-bytes {raw:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_UNARCHIVE_BAD_MAX_BYTES,
        message,
        Diagnostic::make_fields(&[
            (FIELD_SRC, src),
            (FIELD_DST, dst),
            (FIELD_RAW, raw),
            (FIELD_REASON, &reason_text),
        ]),
    )
    .with_source(std::sync::Arc::new(reason))
}

pub const KEY_DSL_EVAL_UNARCHIVE_EXPANSION_CAP: &str = "dsl.eval.unarchive_expansion_cap";

/// `UNARCHIVE` member tripping the expansion cap. Takes the script
/// spellings, the byte cap, and the member path; `Debug` rendering
/// of the path lives here. The meter fails the step with no
/// underlying error, so no source rides along.
pub fn eval_unarchive_expansion_cap(src: &str, dst: &str, cap: u64, path: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_UNARCHIVE} {src} {dst}: member: archive exceeds the {cap}-byte expansion cap at {path:?}"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_UNARCHIVE_EXPANSION_CAP,
        message,
        Diagnostic::make_fields(&[
            (FIELD_SRC, src),
            (FIELD_DST, dst),
            (FIELD_CAP, &cap.to_string()),
            (FIELD_PATH, path),
        ]),
    )
}

pub const KEY_DSL_EVAL_UNARCHIVE_REFUSES_SYMLINK: &str = "dsl.eval.unarchive_refuses_symlink";

/// `UNARCHIVE` member that is a symlink. Takes the script spellings
/// plus the member path and target; `Debug` rendering lives here.
/// The apply callback fails closed, so no source rides along.
pub fn eval_unarchive_refuses_symlink(
    src: &str,
    dst: &str,
    path: &str,
    target: &str,
) -> Diagnostic {
    let message = format!(
        "{KEYWORD_UNARCHIVE} {src} {dst}: member: refuses symlink member {path:?} -> {target:?}"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_UNARCHIVE_REFUSES_SYMLINK,
        message,
        Diagnostic::make_fields(&[
            (FIELD_SRC, src),
            (FIELD_DST, dst),
            (FIELD_PATH, path),
            (FIELD_TARGET, target),
        ]),
    )
}

pub const KEY_DSL_EVAL_UNARCHIVE_RESTORE_MODE_FAILED: &str =
    "dsl.eval.unarchive_restore_mode_failed";

/// `UNARCHIVE` deferred directory-mode restore failure. Takes the
/// script spellings and the underlying failure. Bare outer plus
/// chained source.
pub fn eval_unarchive_restore_mode_failed(src: &str, dst: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_UNARCHIVE} {src} {dst}: restoring mode");
    Diagnostic::new(
        KEY_DSL_EVAL_UNARCHIVE_RESTORE_MODE_FAILED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_SRC, src),
            (FIELD_DST, dst),
            (FIELD_REASON, &reason_text),
        ]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_WORKDIR_FAILED: &str = "dsl.eval.workdir_failed";

/// `WORKDIR` resolution failure. Takes the script spelling and the
/// underlying failure. The message stays the bare outer context and
/// the failure rides as the chained source, so `err.chain()` keeps
/// its layers for the snapshot renderer. Per the chain contract:
/// no interpolation, source attached.
pub fn eval_workdir_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_WORKDIR} {path}");
    Diagnostic::new(
        KEY_DSL_EVAL_WORKDIR_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_MKDIR_RESOLVE_FAILED: &str = "dsl.eval.mkdir_resolve_failed";

/// `MKDIR` destination-resolution failure. Takes the script spelling
/// and the underlying failure. Bare outer context plus chained
/// source, mirroring `eval_symlink_failed`.
pub fn eval_mkdir_resolve_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_MKDIR} {path}");
    Diagnostic::new(
        KEY_DSL_EVAL_MKDIR_RESOLVE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_MKDIR_CREATE_FAILED: &str = "dsl.eval.mkdir_create_failed";

/// `MKDIR` creation failure. Takes the resolved display and the
/// underlying failure. The `failed to create dir` wording is kept
/// byte-identical; only the key plus fields are new.
pub fn eval_mkdir_create_failed(display: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("failed to create dir {display}");
    Diagnostic::new(
        KEY_DSL_EVAL_MKDIR_CREATE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, display), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_SET_EXECUTABLE_FAILED: &str = "dsl.eval.set_executable_failed";

/// `SET_EXECUTABLE` transport failure (resolve or chmod). Takes the
/// script spelling and the underlying failure; one key covers both
/// sites since the outer text is identical.
pub fn eval_set_executable_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_SET_EXECUTABLE} {path}");
    Diagnostic::new(
        KEY_DSL_EVAL_SET_EXECUTABLE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_LS_RESOLVE_FAILED: &str = "dsl.eval.ls_resolve_failed";

/// `LS` resolution failure. Takes the optional script spelling (`None`
/// for the bare `LS` form) and the underlying failure. One key covers
/// both resolve sites; the bare form renders without a path.
pub fn eval_ls_resolve_failed(path: Option<&str>, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = match path {
        Some(p) => format!("{KEYWORD_LS} {p}"),
        None => KEYWORD_LS.to_string(),
    };
    let mut fields: Vec<(&str, &str)> = Vec::with_capacity(2);
    if let Some(p) = path {
        fields.push((FIELD_PATH, p));
    }
    fields.push((FIELD_REASON, &reason_text));
    Diagnostic::new(
        KEY_DSL_EVAL_LS_RESOLVE_FAILED,
        message,
        Diagnostic::make_fields(&fields),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_LS_READ_FAILED: &str = "dsl.eval.ls_read_failed";

/// `LS` directory-read failure. Takes the resolved display and the
/// underlying failure. Bare outer context plus chained source.
pub fn eval_ls_read_failed(display: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_LS} {display}");
    Diagnostic::new(
        KEY_DSL_EVAL_LS_READ_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, display), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_READ_RESOLVE_FAILED: &str = "dsl.eval.read_resolve_failed";

/// `READ` destination-resolution failure. Takes the script spelling
/// and the underlying failure. Bare outer context plus chained
/// source, mirroring `eval_symlink_failed`.
pub fn eval_read_resolve_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_READ} {path}");
    Diagnostic::new(
        KEY_DSL_EVAL_READ_RESOLVE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_READ_OPEN_FAILED: &str = "dsl.eval.read_open_failed";

/// `READ` file-open failure. Takes the resolved display and the
/// underlying failure. The `failed to open` wording is kept
/// byte-identical; the cause rides as the chained source so the
/// snapshot renderer keeps every layer (the missing-file chain
/// test pins the leaf under `causes:`).
pub fn eval_read_open_failed(display: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("failed to open {display}");
    Diagnostic::new(
        KEY_DSL_EVAL_READ_OPEN_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, display), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_READ_FILE_FAILED: &str = "dsl.eval.read_file_failed";

/// `READ` chunk-read failure. Takes the underlying I/O failure; the
/// static wording lives here so call sites pass no prose. Bare outer
/// context plus chained source.
pub fn eval_read_file_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    Diagnostic::new(
        KEY_DSL_EVAL_READ_FILE_FAILED,
        "failed to read from file".to_string(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new(std::io::Error::new(
        reason.kind(),
        reason.to_string(),
    )))
}

pub const KEY_DSL_EVAL_READ_WRITE_FAILED: &str = "dsl.eval.read_write_failed";

/// `READ` stdout-write failure. Takes the underlying I/O failure.
/// One key covers both the file and stdin branches since the outer
/// text is identical.
pub fn eval_read_write_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    Diagnostic::new(
        KEY_DSL_EVAL_READ_WRITE_FAILED,
        "failed to write to output".to_string(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new(std::io::Error::new(
        reason.kind(),
        reason.to_string(),
    )))
}

pub const KEY_DSL_EVAL_READ_NEEDS_STDIN: &str = "dsl.eval.read_needs_stdin";

/// `READ` without a stdin stream. Parameterless: the remediation
/// names the shared keyword constants, so no value is passed in.
pub fn eval_read_needs_stdin() -> Diagnostic {
    let message =
        format!("{KEYWORD_READ} requires stdin (use {KEYWORD_WITH_IO} [stdin=...] {KEYWORD_READ})");
    Diagnostic::new(
        KEY_DSL_EVAL_READ_NEEDS_STDIN,
        message,
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_READ_LINE_NEEDS_STDIN: &str = "dsl.eval.read_line_needs_stdin";

/// `READ_LINE` without a stdin stream. Parameterless; the `$var`
/// suffix is a literal usage hint, not the variable name.
pub fn eval_read_line_needs_stdin() -> Diagnostic {
    let message = format!(
        "{KEYWORD_READ_LINE} requires stdin (use {KEYWORD_WITH_IO} [stdin=...] {KEYWORD_READ_LINE} $var)"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_READ_LINE_NEEDS_STDIN,
        message,
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_READ_LINE_NOT_UTF8: &str = "dsl.eval.read_line_not_utf8";

/// `READ_LINE` decoding failure. Takes the UTF-8 error; the message
/// stays the bare outer context and the detail rides as the chained
/// source. No interpolation, source attached.
pub fn eval_read_line_not_utf8(reason: &std::string::FromUtf8Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("{KEYWORD_READ_LINE} received non-UTF8 bytes");
    Diagnostic::new(
        KEY_DSL_EVAL_READ_LINE_NOT_UTF8,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_WRITE_RESOLVE_FAILED: &str = "dsl.eval.write_resolve_failed";

/// `WRITE` destination-resolution failure. Takes the script spelling
/// and the underlying failure. Bare outer context plus chained
/// source.
pub fn eval_write_resolve_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_WRITE} {path}");
    Diagnostic::new(
        KEY_DSL_EVAL_WRITE_RESOLVE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_ENSURE_PARENT_FAILED: &str = "dsl.eval.ensure_parent_failed";

/// Parent-directory creation failure. Takes the resolved display and
/// the underlying failure. One key covers `WRITE`, `APPEND`, and
/// `APPEND_LINE`: the outer text names no keyword, so the invoker
/// needs no field.
pub fn eval_ensure_parent_failed(display: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("failed to create parent for {display}");
    Diagnostic::new(
        KEY_DSL_EVAL_ENSURE_PARENT_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, display), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_WRITE_FILE_FAILED: &str = "dsl.eval.write_file_failed";

/// `WRITE` whole-file failure. Takes the resolved display and the
/// underlying failure. Bare outer context plus chained source.
pub fn eval_write_file_failed(display: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("failed to write {display}");
    Diagnostic::new(
        KEY_DSL_EVAL_WRITE_FILE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, display), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_WRITE_NEEDS_STDIN: &str = "dsl.eval.write_needs_stdin";

/// `WRITE` without a stdin stream. Takes the script spelling; the
/// remediation lives here. No underlying error, so no source.
pub fn eval_write_needs_stdin(path: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_WRITE} {path} requires stdin (use {KEYWORD_WITH_IO} [stdin=...] {KEYWORD_WRITE})"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_WRITE_NEEDS_STDIN,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path)]),
    )
}

pub const KEY_DSL_EVAL_WRITE_OPEN_FAILED: &str = "dsl.eval.write_open_failed";

/// `WRITE` stream-open failure. Takes the resolved display and the
/// underlying failure. Bare outer context plus chained source.
pub fn eval_write_open_failed(display: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("failed to open {display} for writing");
    Diagnostic::new(
        KEY_DSL_EVAL_WRITE_OPEN_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, display), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_WRITE_STREAM_FAILED: &str = "dsl.eval.write_stream_failed";

/// `WRITE` streamed-chunk failure. Takes the resolved display and the
/// underlying failure. Bare outer context plus chained source.
pub fn eval_write_stream_failed(display: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("failed to write to {display}");
    Diagnostic::new(
        KEY_DSL_EVAL_WRITE_STREAM_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, display), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_APPEND_RESOLVE_FAILED: &str = "dsl.eval.append_resolve_failed";

/// `APPEND` destination-resolution failure. Takes the script spelling
/// and the underlying failure. Bare outer context plus chained
/// source.
pub fn eval_append_resolve_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_APPEND} {path}");
    Diagnostic::new(
        KEY_DSL_EVAL_APPEND_RESOLVE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_APPEND_FAILED: &str = "dsl.eval.append_failed";

/// `APPEND` write failure (whole-file or streamed chunk). Takes the
/// resolved display and the underlying failure; one key covers both
/// sites since the outer text is identical, mirroring
/// `eval_set_executable_failed`.
pub fn eval_append_failed(display: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("failed to append to {display}");
    Diagnostic::new(
        KEY_DSL_EVAL_APPEND_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, display), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_APPEND_NEEDS_STDIN: &str = "dsl.eval.append_needs_stdin";

/// `APPEND` without a stdin stream. Takes the script spelling; the
/// remediation lives here. No underlying error, so no source.
pub fn eval_append_needs_stdin(path: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_APPEND} {path} requires stdin (use {KEYWORD_WITH_IO} [stdin=...] {KEYWORD_APPEND})"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_APPEND_NEEDS_STDIN,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path)]),
    )
}

pub const KEY_DSL_EVAL_APPEND_OPEN_FAILED: &str = "dsl.eval.append_open_failed";

/// `APPEND` stream-open failure. Takes the resolved display and the
/// underlying failure. Bare outer context plus chained source.
pub fn eval_append_open_failed(display: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("failed to open {display} for appending");
    Diagnostic::new(
        KEY_DSL_EVAL_APPEND_OPEN_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, display), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_APPEND_LINE_RESOLVE_FAILED: &str = "dsl.eval.append_line_resolve_failed";

/// `APPEND_LINE` destination-resolution failure. Takes the script
/// spelling and the underlying failure. The write itself reuses
/// `eval_append_failed` and the parent step reuses
/// `eval_ensure_parent_failed`, so this is the only new wording.
pub fn eval_append_line_resolve_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_APPEND_LINE} {path}");
    Diagnostic::new(
        KEY_DSL_EVAL_APPEND_LINE_RESOLVE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_REMOVE_FAILED: &str = "dsl.eval.remove_failed";

/// `REMOVE` transport failure (resolve, link probe, file removal, or
/// recursive removal). Takes the script spelling and the underlying
/// failure; one key covers all four sites since the outer text is
/// identical.
pub fn eval_remove_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_REMOVE} {path}");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOVE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_REMOVE_PROTECTED: &str = "dsl.eval.remove_protected";

/// `REMOVE` against the working directory or a root. Takes the
/// script spelling; the guard fails closed before any driver runs,
/// so no source rides along.
pub fn eval_remove_protected(path: &str) -> Diagnostic {
    let message =
        format!("{KEYWORD_REMOVE} {path}: cannot remove working directory or workspace root");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOVE_PROTECTED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path)]),
    )
}

pub const KEY_DSL_EVAL_REMOVE_MISSING: &str = "dsl.eval.remove_missing";

/// `REMOVE` of a missing path. Takes the script spelling; the probe
/// error is discarded at the call site, so no source rides along.
pub fn eval_remove_missing(path: &str) -> Diagnostic {
    let message = format!("{KEYWORD_REMOVE} {path}: no such file or directory");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOVE_MISSING,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path)]),
    )
}

pub const KEY_DSL_EVAL_REMOVE_LINK_CHANGED: &str = "dsl.eval.remove_link_changed";

/// `REMOVE` where a link appeared between probe and resolve. Takes
/// the script spelling; fail-closed validation, so no source.
pub fn eval_remove_link_changed(path: &str) -> Diagnostic {
    let message = format!("{KEYWORD_REMOVE} {path}: link changed during removal");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOVE_LINK_CHANGED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path)]),
    )
}

pub const KEY_DSL_EVAL_REMOVE_NOT_EMPTY_FAILED: &str = "dsl.eval.remove_not_empty_failed";

/// `REMOVE` of a non-empty directory without `--recursive`. Takes the
/// script spelling and the underlying failure. Bare outer context
/// plus chained source.
pub fn eval_remove_not_empty_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_REMOVE} {path}: directory not empty (use --recursive)");
    Diagnostic::new(
        KEY_DSL_EVAL_REMOVE_NOT_EMPTY_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_EXPAND_RESOLVE_FAILED: &str = "dsl.eval.expand_resolve_failed";

/// `EXPAND` destination-resolution failure. Takes the script spelling
/// and the underlying failure. Bare outer context plus chained
/// source.
pub fn eval_expand_resolve_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_EXPAND} {path}");
    Diagnostic::new(
        KEY_DSL_EVAL_EXPAND_RESOLVE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_EXPAND_READ_FAILED: &str = "dsl.eval.expand_read_failed";

/// `EXPAND` chunk-read failure. Takes the resolved display and the
/// underlying failure. Bare outer context plus chained source. The
/// file-open site reuses `eval_read_open_failed`: one owner for the
/// shared `failed to open` wording.
pub fn eval_expand_read_failed(display: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("failed to read {display}");
    Diagnostic::new(
        KEY_DSL_EVAL_EXPAND_READ_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, display), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_EXPAND_WRITE_FAILED: &str = "dsl.eval.expand_write_failed";

/// `EXPAND` template-output write failure. Takes the underlying I/O
/// failure; the static wording lives here. One key covers all three
/// write sites (both streaming loops plus the final flush) since the
/// outer text is identical.
pub fn eval_expand_write_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    Diagnostic::new(
        KEY_DSL_EVAL_EXPAND_WRITE_FAILED,
        "failed to write output".to_string(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new(std::io::Error::new(
        reason.kind(),
        reason.to_string(),
    )))
}

pub const KEY_DSL_EVAL_EXPAND_NEEDS_STDIN: &str = "dsl.eval.expand_needs_stdin";

/// `EXPAND` without a stdin stream and no file path. Parameterless:
/// the remediation names the shared keyword constants.
pub fn eval_expand_needs_stdin() -> Diagnostic {
    let message = format!(
        "{KEYWORD_EXPAND} requires stdin when no file path is given (use {KEYWORD_WITH_IO} [stdin=...] {KEYWORD_EXPAND})"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_EXPAND_NEEDS_STDIN,
        message,
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_INSTALL_FAILED: &str = "dsl.eval.install_failed";

/// `INSTALL` transport failure (read-resolve, write-resolve, or
/// atomic install). Takes the source, destination, and the underlying
/// failure; one key covers all three sites since the outer text is
/// identical.
pub fn eval_install_failed(from: &str, to: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{KEYWORD_INSTALL} {from} {to}");
    Diagnostic::new(
        KEY_DSL_EVAL_INSTALL_FAILED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FROM, from),
            (FIELD_TO, to),
            (FIELD_REASON, &reason_text),
        ]),
    )
    .with_source(std::sync::Arc::new((*reason).clone()))
}

pub const KEY_DSL_EVAL_PROMPT_NO_ANSWER: &str = "dsl.eval.prompt_no_answer";

/// `PROMPT` with no TTY answer and no default. Takes the rendered
/// message; the guard fails before any I/O, so no source rides
/// along.
pub fn eval_prompt_no_answer(message: &str) -> Diagnostic {
    let rendered =
        format!("{KEYWORD_PROMPT} {message}: non-TTY stdin has no answer and no default");
    Diagnostic::new(
        KEY_DSL_EVAL_PROMPT_NO_ANSWER,
        rendered,
        Diagnostic::make_fields(&[(FIELD_MESSAGE, message)]),
    )
}

pub const KEY_DSL_EVAL_PROMPT_WRITE_FAILED: &str = "dsl.eval.prompt_write_failed";

/// `PROMPT` banner-write failure. Takes the rendered message and the
/// underlying I/O failure. Bare outer context plus chained source.
pub fn eval_prompt_write_failed(message: &str, reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let rendered = format!("{KEYWORD_PROMPT} {message}: failed to write prompt");
    Diagnostic::new(
        KEY_DSL_EVAL_PROMPT_WRITE_FAILED,
        rendered,
        Diagnostic::make_fields(&[(FIELD_MESSAGE, message), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new(std::io::Error::new(
        reason.kind(),
        reason.to_string(),
    )))
}

pub const KEY_DSL_EVAL_PROMPT_FLUSH_FAILED: &str = "dsl.eval.prompt_flush_failed";

/// `PROMPT` banner-flush failure. Takes the rendered message and the
/// underlying I/O failure. Bare outer context plus chained source.
pub fn eval_prompt_flush_failed(message: &str, reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let rendered = format!("{KEYWORD_PROMPT} {message}: failed to flush prompt");
    Diagnostic::new(
        KEY_DSL_EVAL_PROMPT_FLUSH_FAILED,
        rendered,
        Diagnostic::make_fields(&[(FIELD_MESSAGE, message), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new(std::io::Error::new(
        reason.kind(),
        reason.to_string(),
    )))
}

pub const KEY_DSL_EVAL_PROMPT_READ_FAILED: &str = "dsl.eval.prompt_read_failed";

/// `PROMPT` answer-read failure. Takes the rendered message and the
/// underlying I/O failure. Bare outer context plus chained source.
pub fn eval_prompt_read_failed(message: &str, reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let rendered = format!("{KEYWORD_PROMPT} {message}: failed reading stdin");
    Diagnostic::new(
        KEY_DSL_EVAL_PROMPT_READ_FAILED,
        rendered,
        Diagnostic::make_fields(&[(FIELD_MESSAGE, message), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new(std::io::Error::new(
        reason.kind(),
        reason.to_string(),
    )))
}

pub const KEY_DSL_EVAL_PROMPT_EOF: &str = "dsl.eval.prompt_eof";

/// `PROMPT` hitting EOF before any input. Takes the rendered
/// message; EOF is validation, so no source rides along.
pub fn eval_prompt_eof(message: &str) -> Diagnostic {
    let rendered = format!("{KEYWORD_PROMPT} {message}: EOF on stdin before any input");
    Diagnostic::new(
        KEY_DSL_EVAL_PROMPT_EOF,
        rendered,
        Diagnostic::make_fields(&[(FIELD_MESSAGE, message)]),
    )
}

pub const KEY_DSL_EVAL_PROMPT_BIND_FAILED: &str = "dsl.eval.prompt_bind_failed";

/// `PROMPT` variable binding failure (mutate or declare). Takes the
/// cleaned variable name and the underlying diagnostic by value; one
/// key covers both arms since the outer text is identical. The inner
/// diagnostic rides as the chained source with its key, fields, and
/// chain intact (no flattening through `anyhow`), so the snapshot
/// renderer keeps every layer.
pub fn eval_prompt_bind_failed(var: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("{KEYWORD_PROMPT} ${var}");
    Diagnostic::new(
        KEY_DSL_EVAL_PROMPT_BIND_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_VAR, var), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new(reason))
}

pub const KEY_DSL_EVAL_LIST_APPEND_FAILED: &str = "dsl.eval.list_append_failed";

/// `LIST_APPEND` binding failure. Takes the script spelling and the
/// underlying diagnostic by value. Bare outer context plus the
/// concrete diagnostic as chained source.
pub fn eval_list_append_failed(var: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("{KEYWORD_LIST_APPEND} ${var}");
    Diagnostic::new(
        KEY_DSL_EVAL_LIST_APPEND_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_VAR, var), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new(reason))
}

pub const KEY_DSL_EVAL_INT_ARG_RESOLVE: &str = "dsl.eval.int_arg_resolve";

/// `int`-typed argument whose resolution failed. Takes the underlying
/// failure verbatim: its message already names the argument and the
/// cause, so no wrapper is added.
pub fn eval_int_arg_resolve(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    Diagnostic::new(
        KEY_DSL_EVAL_INT_ARG_RESOLVE,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_ARG_EXPR_NEEDS_STEP_CTX: &str = "dsl.eval.arg_expr_needs_step_ctx";

/// `Arg::Expr` resolved without a `StepCtx`. Takes the expression;
/// `Debug` rendering lives here.
pub fn eval_arg_expr_needs_step_ctx(expr: &Expr) -> Diagnostic {
    let rendered = format!("{expr:?}");
    let message = format!("Arg::Expr cannot be resolved without StepCtx: {rendered}");
    Diagnostic::new(
        KEY_DSL_EVAL_ARG_EXPR_NEEDS_STEP_CTX,
        message,
        Diagnostic::make_fields(&[(FIELD_EXPR, &rendered)]),
    )
}

pub const KEY_DSL_EVAL_ARG_EXPAND_FAILED: &str = "dsl.eval.arg_expand_failed";

/// String expansion failure during `Arg` resolution. Takes the
/// underlying failure verbatim: it already names the variable and the
/// cause, so no wrapper is added. By value: every `expand_string`
/// failure is a sourceless leaf, so rendering the bare `Diagnostic`
/// matches the retired anyhow-chain bytes exactly.
pub fn eval_arg_expand_failed(reason: Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    Diagnostic::new(
        KEY_DSL_EVAL_ARG_EXPAND_FAILED,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_COERCE_TYPE_MISMATCH: &str = "dsl.coerce.type_mismatch";

/// Coercion mismatch: a value word refused at a declared slot. Takes
/// the call-site context, the expected tag, and the offending value;
/// structural rendering and the type word live here.
pub fn coerce_type_mismatch(ctx: &str, expected: &TypeTag, value: &super::Value) -> Diagnostic {
    let expected_text = render_structural(expected);
    let actual = value.type_name();
    let message = format!("{ctx}: TypeMismatch: expected {expected_text}, got {actual}");
    Diagnostic::new(
        KEY_DSL_COERCE_TYPE_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_CTX, ctx),
            (FIELD_EXPECTED, &expected_text),
            (FIELD_ACTUAL, actual),
        ]),
    )
}

pub const KEY_DSL_COERCE_STRING_TO_PIPE: &str = "dsl.coerce.string_to_pipe";

/// Plain string refused at a `PIPE` slot: handles are created
/// explicitly via `LET`, never coerced. Takes the offered string;
/// `Debug` rendering lives here.
pub fn coerce_string_to_pipe(s: &str) -> Diagnostic {
    let message = format!(
        "TypeMismatch: expected {PIPE_TYPE_NAME}, got {STRING_TYPE_NAME} ({s:?}); declare {KEYWORD_LET} $x: {PIPE_TYPE_NAME} and pass $x"
    );
    Diagnostic::new(
        KEY_DSL_COERCE_STRING_TO_PIPE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, s)]),
    )
}

pub const KEY_DSL_COERCE_PIPE_TO_STRING: &str = "dsl.coerce.pipe_to_string";

/// Pipe handle refused in a string slot: streams are captured via
/// `LET`, never rendered. Parameterless: the wording names the rule,
/// and the operands ride the enclosing call.
pub fn coerce_pipe_to_string() -> Diagnostic {
    let message = format!(
        "coercion: TypeMismatch: expected {STRING_TYPE_NAME}, got {PIPE_TYPE_NAME}: pipes carry streams between steps, not text. Capture the producing step's output with {KEYWORD_LET} $var: {STRING_TYPE_NAME} = ... instead."
    );
    Diagnostic::new(
        KEY_DSL_COERCE_PIPE_TO_STRING,
        message,
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_COERCE_CHECK_FAILED: &str = "dsl.coerce.check_failed";

/// Shaped-type shape failure inside coercion. Takes the underlying
/// parser failure verbatim: its indexed path already names the
/// expected tag and the offending position, so no wrapper is added.
pub fn coerce_check_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    Diagnostic::new(
        KEY_DSL_COERCE_CHECK_FAILED,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_HOST_RETURN_FAILED: &str = "dsl.eval.host_return_failed";

/// Host return value failing its declared shape. Takes the underlying
/// shape failure verbatim: the caller-supplied context already names
/// the function, so no wrapper is added.
pub fn eval_host_return_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    Diagnostic::new(
        KEY_DSL_EVAL_HOST_RETURN_FAILED,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_SCOPE_UNDERFLOW: &str = "dsl.eval.scope_underflow";

/// Scope stack empty on pop: an internal invariant, never a user
/// spelling. Parameterless: no operand varies.
pub fn eval_scope_underflow() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_SCOPE_UNDERFLOW,
        "scope stack underflow during pop".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_REDECLARE_VAR: &str = "dsl.eval.redeclare_var";

/// `LET` redeclaration in one scope. Takes the key; quoting lives
/// here.
pub fn eval_redeclare_var(key: &str) -> Diagnostic {
    let message = format!(
        "redeclaration error: ${key} already declared in this scope; use ${key} = ... to mutate"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_REDECLARE_VAR,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_EVAL_REDECLARE_CONST: &str = "dsl.eval.redeclare_const";

/// `CONST` redeclaration in one scope. Takes the key; the keyword
/// renders from the shared constant.
pub fn eval_redeclare_const(key: &str) -> Diagnostic {
    let message = format!(
        "redeclaration error: {key} already declared in this scope; {} bindings are immutable and cannot redeclare it",
        oxdock_parser::constants::KEYWORD_CONST,
    );
    Diagnostic::new(
        KEY_DSL_EVAL_REDECLARE_CONST,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_EVAL_NO_VAR_SCOPE: &str = "dsl.eval.no_var_scope";

/// Declaration with no variable scope on the stack: an internal
/// invariant, never a user spelling. Parameterless.
pub fn eval_no_var_scope() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_NO_VAR_SCOPE,
        "no variable scope for declaration".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_CONST_MUTATION: &str = "dsl.eval.const_mutation";

/// Refused `CONST` write. Takes the offending binding description;
/// the keyword renders from the shared constant. Single wording
/// owner for every runtime `CONST` refusal; the `anyhow` helper in
/// `state.rs` delegates here so macro-generated wrappers share it.
pub fn eval_const_mutation(what: &str) -> Diagnostic {
    let message = format!(
        "cannot mutate {} {what}: {} bindings are deeply immutable",
        oxdock_parser::constants::KEYWORD_CONST,
        oxdock_parser::constants::KEYWORD_CONST,
    );
    Diagnostic::new(
        KEY_DSL_EVAL_CONST_MUTATION,
        message,
        Diagnostic::make_fields(&[(FIELD_WHAT, what)]),
    )
}

pub const KEY_DSL_EVAL_UNDECLARED_DECLARE: &str = "dsl.eval.undeclared_declare";

/// Undeclared variable with a declare-first hint. Takes the key and
/// the expected declaration shape (`TYPE` for mutation,
/// `LIST<...>` for append); quoting lives here.
pub fn eval_undeclared_declare(key: &str, expected: &str) -> Diagnostic {
    let message = format!(
        "undeclared variable ${key}: declare it first with {KEYWORD_LET} ${key}: {expected} = ..."
    );
    Diagnostic::new(
        KEY_DSL_EVAL_UNDECLARED_DECLARE,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key), (FIELD_EXPECTED, expected)]),
    )
}

pub const KEY_DSL_EVAL_UNDECLARED: &str = "dsl.eval.undeclared";

/// Undeclared variable with no hint. Takes the key; quoting lives
/// here.
pub fn eval_undeclared(key: &str) -> Diagnostic {
    let message = format!("undeclared variable ${key}");
    Diagnostic::new(
        KEY_DSL_EVAL_UNDECLARED,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_EVAL_LIST_NOT_LIST: &str = "dsl.eval.list_not_list";

/// `LIST_APPEND` on a non-LIST binding. Takes the key and the actual
/// type name; quoting lives here.
pub fn eval_list_not_list(key: &str, actual: &str) -> Diagnostic {
    let message =
        format!("{KEYWORD_LIST_APPEND} ${key}: variable is {actual}, not {LIST_TYPE_NAME}");
    Diagnostic::new(
        KEY_DSL_EVAL_LIST_NOT_LIST,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key), (FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_EVAL_LIST_VALUE_NOT_LIST: &str = "dsl.eval.list_value_not_list";

/// `LIST_APPEND` on a binding whose value is not a list buffer.
/// Takes the key; quoting lives here.
pub fn eval_list_value_not_list(key: &str) -> Diagnostic {
    let message = format!("{KEYWORD_LIST_APPEND} ${key}: variable is not a {LIST_TYPE_NAME} value");
    Diagnostic::new(
        KEY_DSL_EVAL_LIST_VALUE_NOT_LIST,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_EVAL_LIST_ELEMENT_FAILED: &str = "dsl.eval.list_element_failed";

/// Shaped-list element failing its element tag. Takes the underlying
/// shape failure verbatim: its indexed path already names the
/// position, so no wrapper is added.
pub fn eval_list_element_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    Diagnostic::new(
        KEY_DSL_EVAL_LIST_ELEMENT_FAILED,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_CONST_ARG_BARE_SIGIL: &str = "dsl.eval.const_arg_bare_sigil";

/// Bare word in a placeholder call arg where only `$` reads a binding.
/// Takes the trimmed source; the parser owns the wording through its
/// template helper, so every phase agrees word for word.
pub fn eval_const_arg_bare_sigil(src: &str) -> Diagnostic {
    let message = bare_sigil_error(src);
    Diagnostic::new(
        KEY_DSL_EVAL_CONST_ARG_BARE_SIGIL,
        message,
        Diagnostic::make_fields(&[(FIELD_SRC, src)]),
    )
}

pub const KEY_DSL_EVAL_TEMPLATE_MISSING_KEY: &str = "dsl.eval.template_missing_key";

/// Unresolvable bare key in template expansion. Takes the key and
/// whether the name bridges from the host environment: the hint names
/// the `env:` form when bridged, else the `$` sigil form. Both call
/// sites (bare keys and bare call heads) share this key.
pub fn eval_template_missing_key(key: &str, env_hint: bool) -> Diagnostic {
    let suggestion = if env_hint {
        format!("env:{key}")
    } else {
        format!("${key}")
    };
    let message = if env_hint {
        format!(
            "undefined script variable: '{key}'; did you mean 'env:{key}' (environment variable)?"
        )
    } else {
        format!("undefined script variable: '{key}'; did you mean '${key}'?")
    };
    Diagnostic::new(
        KEY_DSL_EVAL_TEMPLATE_MISSING_KEY,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key), (FIELD_SUGGESTION, &suggestion)]),
    )
}

pub const KEY_DSL_EVAL_TEMPLATE_EMPTY_PLACEHOLDER: &str = "dsl.eval.template_empty_placeholder";

/// Empty `{{ }}` placeholder. Parameterless: the wording names the
/// rule.
pub fn eval_template_empty_placeholder() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_TEMPLATE_EMPTY_PLACEHOLDER,
        "empty template placeholder".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// One invalid-placeholder-key message: single owner for the static
/// [`check_invalid_placeholder_key`] and runtime
/// [`eval_template_invalid_key`] twins, so both phases name the same
/// shape byte-for-byte.
fn invalid_placeholder_key_message(rest: &str) -> String {
    format!("invalid placeholder key: '${rest}'")
}

/// Malformed `$` placeholder key. Takes the rest after `$`; `Debug`
/// rendering is unnecessary here since the key is already displayable.
pub fn eval_template_invalid_key(rest: &str) -> Diagnostic {
    let message = invalid_placeholder_key_message(rest);
    Diagnostic::new(
        KEY_EVAL_TEMPLATE_INVALID_KEY,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, rest)]),
    )
}

pub const KEY_DSL_EVAL_TEMPLATE_EMPTY_ENV: &str = "dsl.eval.template_empty_env";

/// Empty `env:` / `script_env:` name. Parameterless: both prefixes
/// share this key, and the wording names the empty spelling.
pub fn eval_template_empty_env() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_TEMPLATE_EMPTY_ENV,
        "undefined environment variable: ''".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_TEMPLATE_UNBOUND_SITE: &str = "dsl.eval.template_unbound_site";

/// Static template with no retained lowering: the unit compiled but
/// the executing scope view holds no such source text, so the run
/// bypassed template binding. Takes the scope view bundle. Fail-closed:
/// the caller never silently re-lowers.
pub fn eval_template_unbound_site(scope: &super::type_binder::ScopeViewId) -> Diagnostic {
    let message = format!(
        "static template at {}:{}:{} has no retained lowering; the run bypassed template binding",
        scope.unit, scope.site.line, scope.site.col
    );
    Diagnostic::new(
        KEY_DSL_EVAL_TEMPLATE_UNBOUND_SITE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_UNIT, &scope.unit),
            (FIELD_LINE, &scope.site.line.to_string()),
            (FIELD_COL, &scope.site.col.to_string()),
        ]),
    )
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_ECHO: &str = "dsl.eval.bound_legacy_echo";

/// Single owner for the temporary bound-legacy fail-closed
/// diagnostics: one message shape parameterized by key and kind
/// name. Every `eval_bound_legacy_*` constructor delegates here, so
/// grouped leaf slices add one-line delegators instead of
/// copy-pasted builders. Deleted with `BoundStepKind::Legacy`.
fn eval_bound_legacy_kind(
    key: &'static str,
    kind: &str,
    step: &super::type_binder::BoundStep,
) -> Diagnostic {
    let message = format!(
        "bound program holds a raw {kind} step at {}:{}; the binder never emits Legacy({kind})",
        step.site.line, step.site.col
    );
    Diagnostic::new(
        key,
        message,
        Diagnostic::make_fields(&[
            (FIELD_LINE, &step.site.line.to_string()),
            (FIELD_COL, &step.site.col.to_string()),
        ]),
    )
}

/// Bound program holds a raw `Echo` step: the binder never emits
/// `Legacy` around `StepKind::Echo`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_echo(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_ECHO, "Echo", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_ENV: &str = "dsl.eval.bound_legacy_env";

/// Bound program holds a raw `Env` step: the binder never emits
/// `Legacy` around `StepKind::Env`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_env(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_ENV, "Env", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_RUN: &str = "dsl.eval.bound_legacy_run";

/// Bound program holds a raw `Run` step: the binder never emits
/// `Legacy` around `StepKind::Run`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_run(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_RUN, "Run", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_WORKDIR: &str = "dsl.eval.bound_legacy_workdir";

/// Bound program holds a raw `Workdir` step: the binder never emits
/// `Legacy` around `StepKind::Workdir`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it
/// through the raw arm.
pub fn eval_bound_legacy_workdir(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_WORKDIR, "Workdir", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_MKDIR: &str = "dsl.eval.bound_legacy_mkdir";

/// Bound program holds a raw `Mkdir` step: the binder never emits
/// `Legacy` around `StepKind::Mkdir`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_mkdir(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_MKDIR, "Mkdir", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_EXIT: &str = "dsl.eval.bound_legacy_exit";

/// Bound program holds a raw `Exit` step: the binder never emits
/// `Legacy` around `StepKind::Exit`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_exit(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_EXIT, "Exit", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_SLEEP: &str = "dsl.eval.bound_legacy_sleep";

/// Bound program holds a raw `Sleep` step: the binder never emits
/// `Legacy` around `StepKind::Sleep`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_sleep(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_SLEEP, "Sleep", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_WRITE: &str = "dsl.eval.bound_legacy_write";

/// Bound program holds a raw `Write` step: the binder never emits
/// `Legacy` around `StepKind::Write`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_write(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_WRITE, "Write", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_APPEND: &str = "dsl.eval.bound_legacy_append";

/// Bound program holds a raw `Append` step: the binder never emits
/// `Legacy` around `StepKind::Append`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_append(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_APPEND, "Append", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_SET_EXECUTABLE: &str = "dsl.eval.bound_legacy_set_executable";

/// Bound program holds a raw `SetExecutable` step: the binder never
/// emits `Legacy` around `StepKind::SetExecutable`, so bound dispatch
/// reaching one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it through
/// the raw arm.
pub fn eval_bound_legacy_set_executable(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(
        KEY_DSL_EVAL_BOUND_LEGACY_SET_EXECUTABLE,
        "SetExecutable",
        step,
    )
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_APPEND_LINE: &str = "dsl.eval.bound_legacy_append_line";

/// Bound program holds a raw `AppendLine` step: the binder never emits
/// `Legacy` around `StepKind::AppendLine`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it through
/// the raw arm.
pub fn eval_bound_legacy_append_line(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_APPEND_LINE, "AppendLine", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_REMOVE: &str = "dsl.eval.bound_legacy_remove";

/// Bound program holds a raw `Remove` step: the binder never emits
/// `Legacy` around `StepKind::Remove`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_remove(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_REMOVE, "Remove", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_INSTALL: &str = "dsl.eval.bound_legacy_install";

/// Bound program holds a raw `Install` step: the binder never emits
/// `Legacy` around `StepKind::Install`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_install(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_INSTALL, "Install", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_SYMLINK: &str = "dsl.eval.bound_legacy_symlink";

/// Bound program holds a raw `Symlink` step: the binder never emits
/// `Legacy` around `StepKind::Symlink`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_symlink(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_SYMLINK, "Symlink", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_LS: &str = "dsl.eval.bound_legacy_ls";

/// Bound program holds a raw `Ls` step: the binder never emits
/// `Legacy` around `StepKind::Ls`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_ls(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_LS, "Ls", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_READ: &str = "dsl.eval.bound_legacy_read";

/// Bound program holds a raw `Read` step: the binder never emits
/// `Legacy` around `StepKind::Read`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_read(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_READ, "Read", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_ARCHIVE: &str = "dsl.eval.bound_legacy_archive";

/// Bound program holds a raw `Archive` step: the binder never emits
/// `Legacy` around `StepKind::Archive`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_archive(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_ARCHIVE, "Archive", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_UNARCHIVE: &str = "dsl.eval.bound_legacy_unarchive";

/// Bound program holds a raw `Unarchive` step: the binder never emits
/// `Legacy` around `StepKind::Unarchive`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_unarchive(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_UNARCHIVE, "Unarchive", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_COPY_GIT: &str = "dsl.eval.bound_legacy_copy_git";

/// Bound program holds a raw `CopyGit` step: the binder never emits
/// `Legacy` around `StepKind::CopyGit`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_copy_git(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_COPY_GIT, "CopyGit", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_WORKSPACE: &str = "dsl.eval.bound_legacy_workspace";

/// Bound program holds a raw `Workspace` step: the binder never emits
/// `Legacy` around `StepKind::Workspace`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_workspace(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_WORKSPACE, "Workspace", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_INHERIT_ENV: &str = "dsl.eval.bound_legacy_inherit_env";

/// Bound program holds a raw `InheritEnv` step: the binder never emits
/// `Legacy` around `StepKind::InheritEnv`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_inherit_env(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_INHERIT_ENV, "InheritEnv", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_ISOLATED_INHERIT_ENV: &str =
    "dsl.eval.bound_legacy_isolated_inherit_env";

/// Bound program holds a raw `IsolatedInheritEnv` step: the binder never
/// emits `Legacy` around `StepKind::IsolatedInheritEnv`, so bound dispatch
/// reaching one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it through
/// the raw arm.
pub fn eval_bound_legacy_isolated_inherit_env(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(
        KEY_DSL_EVAL_BOUND_LEGACY_ISOLATED_INHERIT_ENV,
        "IsolatedInheritEnv",
        step,
    )
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_READ_LINE: &str = "dsl.eval.bound_legacy_read_line";

/// Bound program holds a raw `ReadLine` step: the binder never emits
/// `Legacy` around `StepKind::ReadLine`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw arm.
pub fn eval_bound_legacy_read_line(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_READ_LINE, "ReadLine", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_PROMPT: &str = "dsl.eval.bound_legacy_prompt";

/// Bound program holds a raw `Prompt` step: the binder never emits
/// `Legacy` around `StepKind::Prompt`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw arm.
pub fn eval_bound_legacy_prompt(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_PROMPT, "Prompt", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_SET: &str = "dsl.eval.bound_legacy_set";

/// Bound program holds a raw `Set` step: the binder never emits
/// `Legacy` around `StepKind::Set`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw arm.
pub fn eval_bound_legacy_set(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_SET, "Set", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_AWAIT: &str = "dsl.eval.bound_legacy_await";

/// Bound program holds a raw `Await` step: the binder never emits
/// `Legacy` around `StepKind::Await`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw arm.
pub fn eval_bound_legacy_await(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_AWAIT, "Await", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_CANCEL: &str = "dsl.eval.bound_legacy_cancel";

/// Bound program holds a raw `Cancel` step: the binder never emits
/// `Legacy` around `StepKind::Cancel`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw arm.
pub fn eval_bound_legacy_cancel(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_CANCEL, "Cancel", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_TYPE_ALIAS: &str = "dsl.eval.bound_legacy_type_alias";

/// Bound program holds a raw `TypeAlias` step: the binder never emits
/// `Legacy` around `StepKind::TypeAlias`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw arm.
pub fn eval_bound_legacy_type_alias(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_TYPE_ALIAS, "TypeAlias", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_COPY: &str = "dsl.eval.bound_legacy_copy";

/// Bound program holds a raw `Copy` step: the binder never emits
/// `Legacy` around `StepKind::Copy`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw arm.
pub fn eval_bound_legacy_copy(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_COPY, "Copy", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_RUN_EXEC: &str = "dsl.eval.bound_legacy_run_exec";

/// Bound program holds a raw `RunExec` step: the binder never emits
/// `Legacy` around `StepKind::RunExec`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw arm.
pub fn eval_bound_legacy_run_exec(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_RUN_EXEC, "RunExec", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_LIST_APPEND: &str = "dsl.eval.bound_legacy_list_append";

/// Bound program holds a raw `ListAppend` step: the binder never emits
/// `Legacy` around `StepKind::ListAppend`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it through
/// the raw arm.
pub fn eval_bound_legacy_list_append(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_LIST_APPEND, "ListAppend", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_ASSERT_EQ: &str = "dsl.eval.bound_legacy_assert_eq";

/// Bound program holds a raw `AssertEq` step: the binder never emits
/// `Legacy` around `StepKind::AssertEq`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it through
/// the raw arm.
pub fn eval_bound_legacy_assert_eq(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_ASSERT_EQ, "AssertEq", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_ASSERT_NE: &str = "dsl.eval.bound_legacy_assert_ne";

/// Bound program holds a raw `AssertNe` step: the binder never emits
/// `Legacy` around `StepKind::AssertNe`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it through
/// the raw arm.
pub fn eval_bound_legacy_assert_ne(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_ASSERT_NE, "AssertNe", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_ASSERT_CONTAINS: &str = "dsl.eval.bound_legacy_assert_contains";

/// Bound program holds a raw `AssertContains` step: the binder never
/// emits `Legacy` around `StepKind::AssertContains`, so bound dispatch
/// reaching one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it through
/// the raw arm.
pub fn eval_bound_legacy_assert_contains(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(
        KEY_DSL_EVAL_BOUND_LEGACY_ASSERT_CONTAINS,
        "AssertContains",
        step,
    )
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_EXPAND: &str = "dsl.eval.bound_legacy_expand";

/// Bound program holds a raw `Expand` step: the binder never emits
/// `Legacy` around `StepKind::Expand`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it
/// through the raw arm.
pub fn eval_bound_legacy_expand(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_EXPAND, "Expand", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_BIND: &str = "dsl.eval.bound_legacy_bind";

/// Bound program holds a raw `Bind` expression step: the binder never
/// emits `Legacy` around `StepKind::Bind` with an expression rhs, so
/// bound dispatch reaching one is a binder bug. Takes the bound step
/// for its header coordinates. Fail-closed: the caller never silently
/// runs it through the raw arm.
pub fn eval_bound_legacy_bind(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_BIND, "Bind", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_BIND_AWAIT: &str = "dsl.eval.bound_legacy_bind_await";

/// Bound program holds a raw `BindAwait` step: the binder never emits
/// `Legacy` around `StepKind::Bind` with an await-capture rhs, so
/// bound dispatch reaching one is a binder bug. Takes the bound step
/// for its header coordinates. Fail-closed: the caller never silently
/// runs it through the raw arm.
pub fn eval_bound_legacy_bind_await(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_BIND_AWAIT, "BindAwait", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_BIND_CAPTURE: &str = "dsl.eval.bound_legacy_bind_capture";

/// Bound program holds a raw `BindCapture` step: the binder never emits
/// `Legacy` around `StepKind::Bind` with a capture rhs, so bound
/// dispatch reaching one is a binder bug. Takes the bound step for its
/// header coordinates. Fail-closed: the caller never silently runs it
/// through the raw arm.
pub fn eval_bound_legacy_bind_capture(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_BIND_CAPTURE, "BindCapture", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_BIND_ASYNC: &str = "dsl.eval.bound_legacy_bind_async";

/// Bound program holds a raw `BindAsync` step: the binder never emits
/// `Legacy` around `StepKind::Bind` with an async rhs, so bound
/// dispatch reaching one is a binder bug. Takes the bound step for its
/// header coordinates. Fail-closed: the caller never silently runs it
/// through the raw arm.
pub fn eval_bound_legacy_bind_async(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_BIND_ASYNC, "BindAsync", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_BREAK: &str = "dsl.eval.bound_legacy_break";

/// Bound program holds a raw `Break` step: the binder never emits
/// `Legacy` around `StepKind::Break`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw arm.
pub fn eval_bound_legacy_break(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_BREAK, "Break", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_CONTINUE: &str = "dsl.eval.bound_legacy_continue";

/// Bound program holds a raw `Continue` step: the binder never emits
/// `Legacy` around `StepKind::Continue`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it
/// through the raw arm.
pub fn eval_bound_legacy_continue(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_CONTINUE, "Continue", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_RETURN: &str = "dsl.eval.bound_legacy_return";

/// Bound program holds a raw `Return` step: the binder never emits
/// `Legacy` around `StepKind::Return`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw arm.
pub fn eval_bound_legacy_return(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_RETURN, "Return", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_ISOLATED: &str = "dsl.eval.bound_legacy_isolated";

/// Bound program holds a raw `Isolated` step: the binder never emits
/// `Legacy` around `StepKind::Isolated`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it
/// through the raw arm.
pub fn eval_bound_legacy_isolated(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_ISOLATED, "Isolated", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_WHILE: &str = "dsl.eval.bound_legacy_while";

/// Bound program holds a raw `While` step: the binder never emits
/// `Legacy` around `StepKind::While`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_while(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_WHILE, "While", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_IF: &str = "dsl.eval.bound_legacy_if";

/// Bound program holds a raw `If` step: the binder never emits
/// `Legacy` around `StepKind::If`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_if(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_IF, "If", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_FOR: &str = "dsl.eval.bound_legacy_for";

/// Bound program holds a raw `For` step: the binder never emits
/// `Legacy` around `StepKind::For`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_for(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_FOR, "For", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_TIMEOUT: &str = "dsl.eval.bound_legacy_timeout";

/// Bound program holds a raw `Timeout` step: the binder never emits
/// `Legacy` around `StepKind::Timeout`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_timeout(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_TIMEOUT, "Timeout", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_FAIL: &str = "dsl.eval.bound_legacy_fail";

/// Bound program holds a raw `Fail` step: the binder never emits
/// `Legacy` around `StepKind::Fail`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_fail(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_FAIL, "Fail", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_SWITCH: &str = "dsl.eval.bound_legacy_switch";

/// Bound program holds a raw `Switch` step: the binder never emits
/// `Legacy` around `StepKind::Switch`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_switch(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_SWITCH, "Switch", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_WITH_IO: &str = "dsl.eval.bound_legacy_with_io";

/// Bound program holds a raw `WithIo` step: the binder never emits
/// `Legacy` around `StepKind::WithIo`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_with_io(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_WITH_IO, "WithIo", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_CALL: &str = "dsl.eval.bound_legacy_call";

/// Bound program holds a raw `Call` step: the binder never emits
/// `Legacy` around `StepKind::Call`, so bound dispatch reaching one
/// is a binder bug. Takes the bound step for its header coordinates.
/// Fail-closed: the caller never silently runs it through the raw
/// arm.
pub fn eval_bound_legacy_call(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_CALL, "Call", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_IMPORT_FILE: &str = "dsl.eval.bound_legacy_import_file";

/// Bound program holds a raw `ImportFile` step: the binder never emits
/// `Legacy` around `StepKind::ImportFile`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it through
/// the raw arm.
pub fn eval_bound_legacy_import_file(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_IMPORT_FILE, "ImportFile", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_IMPORT_FUNCS: &str = "dsl.eval.bound_legacy_import_funcs";

/// Bound program holds a raw `ImportFuncs` step: the binder never emits
/// `Legacy` around `StepKind::ImportFuncs`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it through
/// the raw arm.
pub fn eval_bound_legacy_import_funcs(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_IMPORT_FUNCS, "ImportFuncs", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_WITH_IO_BLOCK: &str = "dsl.eval.bound_legacy_with_io_block";

/// Bound program holds a raw `WithIoBlock` step: the binder never emits
/// `Legacy` around `StepKind::WithIoBlock`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it through
/// the raw arm.
pub fn eval_bound_legacy_with_io_block(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_WITH_IO_BLOCK, "WithIoBlock", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_ASYNC_BLOCK: &str = "dsl.eval.bound_legacy_async_block";

/// Bound program holds a raw `AsyncBlock` step: the binder never emits
/// `Legacy` around `StepKind::AsyncBlock`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it through
/// the raw arm.
pub fn eval_bound_legacy_async_block(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_ASYNC_BLOCK, "AsyncBlock", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_REMOTE_BLOCK: &str = "dsl.eval.bound_legacy_remote_block";

/// Bound program holds a raw `RemoteBlock` step: the binder never emits
/// `Legacy` around `StepKind::RemoteBlock`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it through
/// the raw arm.
pub fn eval_bound_legacy_remote_block(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_REMOTE_BLOCK, "RemoteBlock", step)
}

pub const KEY_DSL_EVAL_BOUND_LEGACY_FUNC_DEF: &str = "dsl.eval.bound_legacy_func_def";

/// Bound program holds a raw `FuncDef` step: the binder never emits
/// `Legacy` around `StepKind::FuncDef`, so bound dispatch reaching
/// one is a binder bug. Takes the bound step for its header
/// coordinates. Fail-closed: the caller never silently runs it through
/// the raw arm.
pub fn eval_bound_legacy_func_def(step: &super::type_binder::BoundStep) -> Diagnostic {
    eval_bound_legacy_kind(KEY_DSL_EVAL_BOUND_LEGACY_FUNC_DEF, "FuncDef", step)
}

pub const KEY_DSL_EVAL_TEMPLATE_BARE_SIGIL: &str = "dsl.eval.template_bare_sigil";

/// Bare word in template expansion where only `$` reads a binding.
/// Takes the trimmed source; the parser owns the wording through its
/// template helper, so every phase agrees word for word.
pub fn eval_template_bare_sigil(src: &str) -> Diagnostic {
    let message = bare_sigil_error(src);
    Diagnostic::new(
        KEY_DSL_EVAL_TEMPLATE_BARE_SIGIL,
        message,
        Diagnostic::make_fields(&[(FIELD_SRC, src)]),
    )
}

pub const KEY_DSL_EVAL_TEMPLATE_PLACEHOLDER_MISS: &str = "dsl.eval.template_placeholder_miss";

/// Placeholder miss classified lazily at runtime. Takes the classified
/// text verbatim: it already names the module, name, and miss kind,
/// so no wrapper is added and no source is attached.
pub fn eval_template_placeholder_miss(text: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_TEMPLATE_PLACEHOLDER_MISS,
        text.to_string(),
        Diagnostic::make_fields(&[(FIELD_REASON, text)]),
    )
}

pub const KEY_DSL_STD_PIPE_READ_FAILED: &str = "dsl.std.pipe_read_failed";

/// Pipe input read failure. Takes the invoking function and the
/// underlying failure.
pub fn std_pipe_read_failed(func: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{func} cannot read {PIPE_TYPE_NAME} input: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PIPE_READ_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PIPE_CREATE_FAILED: &str = "dsl.std.pipe_create_failed";

/// Pipe output creation failure. Takes the invoking function and the
/// underlying failure.
pub fn std_pipe_create_failed(func: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{func} cannot create {PIPE_TYPE_NAME} output: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PIPE_CREATE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PIPE_SPAWN_FAILED: &str = "dsl.std.pipe_spawn_failed";

/// Pump thread spawn failure. Takes the invoking function and the
/// underlying I/O failure.
pub fn std_pipe_spawn_failed(func: &str, reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("{func} cannot spawn pump thread: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PIPE_SPAWN_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PIPE_READER_LOCK_POISONED: &str = "dsl.std.pipe_reader_lock_poisoned";

/// Pipe reader lock poisoned during an eager read. Takes the invoking
/// function; the poison flag carries no detail.
pub fn std_pipe_reader_lock_poisoned(func: &str) -> Diagnostic {
    let message = format!("{func} pipe reader lock poisoned");
    Diagnostic::new(
        KEY_DSL_STD_PIPE_READER_LOCK_POISONED,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func)]),
    )
}

pub const KEY_DSL_STD_PIPE_WRITER_LOCK_POISONED: &str = "dsl.std.pipe_writer_lock_poisoned";

/// Pipe writer lock poisoned during a completed-pipe write. Takes the
/// invoking function; the poison flag carries no detail.
pub fn std_pipe_writer_lock_poisoned(func: &str) -> Diagnostic {
    let message = format!("{func} pipe writer lock poisoned");
    Diagnostic::new(
        KEY_DSL_STD_PIPE_WRITER_LOCK_POISONED,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func)]),
    )
}

pub const KEY_DSL_STD_PUMP_NOT_UTF8: &str = "dsl.std.pump_not_utf8";

/// Text-pump input that is not valid UTF-8. Parameterless: the four
/// push/flush sites discard the `Utf8Error`, and the pump thread owns
/// no call-site channel (failures trip cancellation instead of
/// surfacing), so the wording stands alone with no source.
pub fn std_pump_not_utf8() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STD_PUMP_NOT_UTF8,
        "text pump input is not valid UTF-8".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_PUMP_WRITER_LOCK_POISONED: &str = "dsl.std.pump_writer_lock_poisoned";

/// Text-pump writer lock poisoned. Parameterless: the poison flag
/// carries no detail, and the pump thread trips cancellation rather
/// than surfacing the error.
pub fn std_pump_writer_lock_poisoned() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STD_PUMP_WRITER_LOCK_POISONED,
        "text pump writer lock poisoned".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_PUMP_WRITE_FAILED: &str = "dsl.std.pump_write_failed";

/// Text-pump write failure. Takes the underlying I/O failure; the
/// text is inlined, so no source rides along. The `BrokenPipe` arm
/// keeps its keyed `std_pump_downstream_closed` stop signal instead.
pub fn std_pump_write_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("text pump write failed: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PUMP_WRITE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

/// Text-pump downstream read end closed early (Unix short-circuit,
/// e.g. a consumer that took one line and left). Not a failure: the
/// pump exits cleanly without tripping cancellation, so a
/// disconnected consumer never aborts the run. Parameterless: the
/// disconnect carries no detail, so the wording stands alone with
/// no source.
pub fn std_pump_downstream_closed() -> Diagnostic {
    Diagnostic::new(
        KEY_STD_PUMP_DOWNSTREAM_CLOSED,
        "text pump downstream closed its read end".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_PUMP_SPILL_DRAIN_FAILED: &str = "dsl.std.pump_spill_drain_failed";

/// Text-pump spill-drain failure. Takes the underlying I/O failure;
/// the text is inlined, so no source rides along.
pub fn std_pump_spill_drain_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("text pump spill drain failed: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PUMP_SPILL_DRAIN_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PUMP_SPILL_FAILED: &str = "dsl.std.pump_spill_failed";

/// Text-pump spill failure. Takes the underlying I/O failure; the
/// text is inlined, so no source rides along.
pub fn std_pump_spill_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("text pump spill failed: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PUMP_SPILL_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PIPE_HANDLE_SPENT: &str = "dsl.std.pipe_handle_spent";

/// Take-twice on an OS pipe half: the descriptor already moved to a
/// previous binding. Parameterless: every site reports the identical
/// remedy, so the wording lives here once.
pub fn std_pipe_handle_spent() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STD_PIPE_HANDLE_SPENT,
        format!(
            "OS pipe handle has already been consumed by another binding; declare a fresh {KEYWORD_LET} $x: {PIPE_TYPE_NAME} for a new session"
        ),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_PIPE_NEEDS_PIPE: &str = "dsl.std.pipe_needs_pipe";

/// Host pipe accessor handed a non-PIPE word. Takes the invoking
/// function and the offending type; quoting lives here.
pub fn std_pipe_needs_pipe(func: &str, actual: &str) -> Diagnostic {
    let message = format!("host {func} needs a {PIPE_TYPE_NAME} value, got {actual}");
    Diagnostic::new(
        KEY_DSL_STD_PIPE_NEEDS_PIPE,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func), (FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_PIPE_CLOSE_NEEDS_SCRIPT: &str = "dsl.std.pipe_close_needs_script";

/// Force-close on a pipe without a script backend: unbound and OS
/// handles close by dropping their taken halves. Parameterless: the
/// single call site names the function in the fixed text.
pub fn std_pipe_close_needs_script() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STD_PIPE_CLOSE_NEEDS_SCRIPT,
        "host close_pipe needs a script-materialized pipe (unbound and OS handles cannot be force-closed)".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_ASSERT_LOCK_POISONED: &str = "dsl.std.assert_lock_poisoned";

/// Assertion-observer lock poisoned (a worker thread panicked while
/// holding it). Takes the lock name; every site reports the same
/// shape, so one key covers all three locks.
pub fn std_assert_lock_poisoned(lock: &str) -> Diagnostic {
    let message = format!("{lock} poisoned");
    Diagnostic::new(
        KEY_DSL_STD_ASSERT_LOCK_POISONED,
        message,
        Diagnostic::make_fields(&[(FIELD_LOCK, lock)]),
    )
}

pub const KEY_DSL_STD_PIPE_CHUNK_READ_FAILED: &str = "dsl.std.pipe_chunk_read_failed";

/// Chunk read failure inside the eager-read loop. Takes the invoking
/// function and the underlying I/O failure with `Display` rendering:
/// the loop reports `{e}`, while the outer open reports `{e:#}`, so
/// this stays a separate key to hold the wording byte-identical.
pub fn std_pipe_chunk_read_failed(func: &str, reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("{func} cannot read {PIPE_TYPE_NAME} input: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PIPE_CHUNK_READ_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PIPE_INPUT_NOT_UTF8: &str = "dsl.std.pipe_input_not_utf8";

/// Pipe input that is not valid UTF-8. Takes the invoking function;
/// the offending bytes carry no displayable detail, so no reason
/// field rides along.
pub fn std_pipe_input_not_utf8(func: &str) -> Diagnostic {
    let message = format!("{func} {PIPE_TYPE_NAME} input is not valid UTF-8");
    Diagnostic::new(
        KEY_DSL_STD_PIPE_INPUT_NOT_UTF8,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func)]),
    )
}

pub const KEY_DSL_STD_PIPE_SPILL_FAILED: &str = "dsl.std.pipe_spill_failed";

/// Spill backlog overflow while staging eager pipe input. Takes the
/// invoking function and the underlying I/O failure.
pub fn std_pipe_spill_failed(func: &str, reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("{func} {PIPE_TYPE_NAME} input exceeds the spill backlog: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PIPE_SPILL_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PIPE_WRITE_FAILED: &str = "dsl.std.pipe_write_failed";

/// Completed-pipe write failure. Takes the invoking function and the
/// underlying I/O failure; `write_all` and `flush` share this key.
pub fn std_pipe_write_failed(func: &str, reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("{func} cannot write {PIPE_TYPE_NAME} output: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PIPE_WRITE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_COMPARE_EQUALITY_SHAPE: &str = "dsl.eval.compare_equality_shape";

/// Unreachable `==`/`!=` shape in the strict-equality fallback.
/// Parameterless: the operands ride the enclosing expression.
pub fn eval_compare_equality_shape() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_COMPARE_EQUALITY_SHAPE,
        "internal error: equality shape".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_ORDERING_NEEDS_NUMERIC: &str = "dsl.eval.ordering_needs_numeric";

/// Ordering comparison on non-numeric operands. Takes both operands;
/// `Debug` rendering lives here.
pub fn eval_ordering_needs_numeric(left: &super::Value, right: &super::Value) -> Diagnostic {
    let message = format!(
        "Type Error: ordering comparison requires Int or Float, found {left:?} and {right:?}"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_ORDERING_NEEDS_NUMERIC,
        message,
        Diagnostic::make_fields(&[
            (FIELD_LEFT, &format!("{left:?}")),
            (FIELD_RIGHT, &format!("{right:?}")),
        ]),
    )
}

pub const KEY_DSL_EVAL_UNSTAGED_INT_BOUNDARY: &str = "dsl.eval.unstaged_int_boundary";

/// Unstaged `2^63` boundary literal reaching evaluation. Takes the raw
/// value; the parser stages negation, so arrival here is internal.
pub fn eval_unstaged_int_boundary(n: u64) -> Diagnostic {
    let message = format!("internal error: unstaged integer boundary {n}");
    Diagnostic::new(
        KEY_DSL_EVAL_UNSTAGED_INT_BOUNDARY,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &n.to_string())]),
    )
}

pub const KEY_DSL_EVAL_UNDEFINED_VAR: &str = "dsl.eval.undefined_var";

/// Unbound variable read at runtime. Takes the name; the `$` sigil is
/// part of the template, not the field.
pub fn eval_undefined_var(name: &str) -> Diagnostic {
    let message = format!("undefined variable ${name}");
    Diagnostic::new(
        KEY_DSL_EVAL_UNDEFINED_VAR,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_EVAL_KEY_NOT_FOUND: &str = "dsl.eval.key_not_found";

/// Missing key on a map read. Takes the key; quoting lives here.
pub fn eval_key_not_found(key: &str) -> Diagnostic {
    let message = format!("Key '{key}' not found in map");
    Diagnostic::new(
        KEY_DSL_EVAL_KEY_NOT_FOUND,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_EVAL_INVALID_ARRAY_INDEX: &str = "dsl.eval.invalid_array_index";

/// Non-numeric index on a list read. Takes the key; quoting lives here.
pub fn eval_invalid_array_index(key: &str) -> Diagnostic {
    let message = format!("Invalid array index '{key}'");
    Diagnostic::new(
        KEY_DSL_EVAL_INVALID_ARRAY_INDEX,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_EVAL_INDEX_OUT_OF_BOUNDS: &str = "dsl.eval.index_out_of_bounds";

/// Out-of-range index on a list read. Takes the parsed index.
pub fn eval_index_out_of_bounds(idx: usize) -> Diagnostic {
    let message = format!("Index {idx} out of bounds");
    Diagnostic::new(
        KEY_DSL_EVAL_INDEX_OUT_OF_BOUNDS,
        message,
        Diagnostic::make_fields(&[(FIELD_INDEX, &idx.to_string())]),
    )
}

pub const KEY_DSL_EVAL_TRAVERSE_SCALAR: &str = "dsl.eval.traverse_scalar";

/// Key-path step into a scalar. Takes the key; quoting lives here.
pub fn eval_traverse_scalar(key: &str) -> Diagnostic {
    let message = format!("Cannot traverse into scalar value at key '{key}'");
    Diagnostic::new(
        KEY_DSL_EVAL_TRAVERSE_SCALAR,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_EVAL_PATH_TYPE_NEEDS_ARG: &str = "dsl.eval.path_type_needs_arg";

/// `PATH_TYPE` without its path argument. Parameterless: the arity
/// shape already names the call, so no operand is attached.
pub fn eval_path_type_needs_arg() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_PATH_TYPE_NEEDS_ARG,
        format!("{FUNC_PATH_TYPE} requires a path argument"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_PATH_TYPE_NEEDS_STRING: &str = "dsl.eval.path_type_needs_string";

/// `PATH_TYPE` with a non-string path. Parameterless: the value rides
/// the enclosing call, so no operand is attached.
pub fn eval_path_type_needs_string() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_PATH_TYPE_NEEDS_STRING,
        format!("{FUNC_PATH_TYPE} path argument must evaluate to a string"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_IS_EXEC_NEEDS_ARG: &str = "dsl.eval.is_exec_needs_arg";

/// `IS_EXEC` without its name argument. Parameterless.
pub fn eval_is_exec_needs_arg() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_IS_EXEC_NEEDS_ARG,
        format!("{FUNC_IS_EXEC} requires a name argument"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_IS_EXEC_NEEDS_STRING: &str = "dsl.eval.is_exec_needs_string";

/// `IS_EXEC` with a non-string name. Parameterless.
pub fn eval_is_exec_needs_string() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_IS_EXEC_NEEDS_STRING,
        format!("{FUNC_IS_EXEC} name argument must evaluate to a string"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_PATH_WRITABLE_NEEDS_ARG: &str = "dsl.eval.path_writable_needs_arg";

/// `PATH_WRITABLE` without its path argument. Parameterless.
pub fn eval_path_writable_needs_arg() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_PATH_WRITABLE_NEEDS_ARG,
        format!("{FUNC_PATH_WRITABLE} requires a path argument"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_PATH_WRITABLE_NEEDS_STRING: &str = "dsl.eval.path_writable_needs_string";

/// `PATH_WRITABLE` with a non-string path. Parameterless.
pub fn eval_path_writable_needs_string() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_PATH_WRITABLE_NEEDS_STRING,
        format!("{FUNC_PATH_WRITABLE} path argument must evaluate to a string"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_PATH_RESOLVE_FAILED: &str = "dsl.eval.path_resolve_failed";

/// Path resolution failure behind the path predicates. Takes the
/// spelling and the underlying failure; shared by `PATH_TYPE` and
/// `PATH_WRITABLE`, whose texts are identical.
pub fn eval_path_resolve_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to resolve path '{path}': {reason_text}");
    Diagnostic::new(
        KEY_DSL_EVAL_PATH_RESOLVE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_WORKDIR_RESOLVE_FAILED: &str = "dsl.eval.workdir_resolve_failed";

/// Working-directory resolution failure behind `PATH_WRITABLE`'s
/// upward probe. Takes the underlying failure.
pub fn eval_workdir_resolve_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to resolve working directory: {reason_text}");
    Diagnostic::new(
        KEY_DSL_EVAL_WORKDIR_RESOLVE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_SCRATCH_MATERIALIZE_FAILED: &str = "dsl.eval.scratch_materialize_failed";

/// Session scratch hierarchy failing to materialize (root plus
/// `tmp` for seeded `HOME`/`TMPDIR`). Takes the underlying failure
/// verbatim; every spawn choke point shares this one key.
pub fn eval_scratch_materialize_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    Diagnostic::new(
        KEY_DSL_EVAL_SCRATCH_MATERIALIZE_FAILED,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_EVAL_TASK_CAP_EXCEEDED: &str = "dsl.eval.task_cap_exceeded";

/// Live-task cap refusing a spawn. Takes the configured maximum;
/// the call site passes the shared constant, so no number is
/// hardcoded here.
pub fn eval_task_cap_exceeded(max: u64) -> Diagnostic {
    let message =
        format!("concurrency limit exceeded: maximum of {max} running background tasks allowed");
    Diagnostic::new(
        KEY_DSL_EVAL_TASK_CAP_EXCEEDED,
        message,
        Diagnostic::make_fields(&[(FIELD_MAX, &max.to_string())]),
    )
}

pub const KEY_DSL_STD_FORMAT_BYTE_COUNT_NEGATIVE: &str = "dsl.std.format_byte_count_negative";

/// `FORMAT_BYTE_COUNT` with a negative count.
pub fn std_format_byte_count_negative(bytes: i64) -> Diagnostic {
    let message = format!("{FUNC_FORMAT_BYTE_COUNT} needs a non-negative byte count, got {bytes}");
    Diagnostic::new(
        KEY_DSL_STD_FORMAT_BYTE_COUNT_NEGATIVE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &bytes.to_string())]),
    )
}

pub const KEY_DSL_STD_FORMAT_DURATION_NEGATIVE: &str = "dsl.std.format_duration_negative";

/// `FORMAT_DURATION` with negative milliseconds.
pub fn std_format_duration_negative(millis: i64) -> Diagnostic {
    let message = format!("{FUNC_FORMAT_DURATION} needs non-negative milliseconds, got {millis}");
    Diagnostic::new(
        KEY_DSL_STD_FORMAT_DURATION_NEGATIVE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &millis.to_string())]),
    )
}

pub const KEY_DSL_STD_PARSE_DURATION_RANGE: &str = "dsl.std.parse_duration_range";

/// `PARSE_DURATION` out of `INT` range.
pub fn std_parse_duration_range(text: &str) -> Diagnostic {
    let message = format!("{FUNC_PARSE_DURATION} out of {INT_TYPE_NAME} range: {text:?}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_DURATION_RANGE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, text)]),
    )
}

pub const KEY_DSL_STD_TO_JSON_NON_FINITE_FLOAT: &str = "dsl.std.to_json_non_finite_float";

/// `TO_JSON` on a non-finite float. Takes the float; rendering lives
/// here.
pub fn std_to_json_non_finite_float(f: f64) -> Diagnostic {
    let message = format!("{FUNC_TO_JSON} cannot encode non-finite float {f}");
    Diagnostic::new(
        KEY_DSL_STD_TO_JSON_NON_FINITE_FLOAT,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &f.to_string())]),
    )
}

pub const KEY_DSL_STD_TO_JSON_UNENCODABLE: &str = "dsl.std.to_json_unencodable";

/// `TO_JSON` on a value outside the template-safe set. Takes the type
/// name; the admit list lives here.
pub fn std_to_json_unencodable(actual: &str) -> Diagnostic {
    let message = format!(
        "{FUNC_TO_JSON} cannot encode {actual} values; use {STRING_TYPE_NAME}, {INT_TYPE_NAME}, {FLOAT_TYPE_NAME}, {BOOL_TYPE_NAME}, {LIST_TYPE_NAME}, or {MAP_TYPE_NAME}"
    );
    Diagnostic::new(
        KEY_DSL_STD_TO_JSON_UNENCODABLE,
        message,
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_TO_JSON_ENCODE_FAILED: &str = "dsl.std.to_json_encode_failed";

/// `TO_JSON` serialization failure. Takes the underlying failure.
pub fn std_to_json_encode_failed(reason: &serde_json::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("encode JSON: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_TO_JSON_ENCODE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_BASE64_ENCODE_NEEDS_STRING: &str = "dsl.std.base64_encode_needs_string";

/// `BASE64_ENCODE` with a non-string value. Takes the actual type
/// name.
pub fn std_base64_encode_needs_string(actual: &str) -> Diagnostic {
    let message = format!("{FUNC_BASE64_ENCODE} expects a {STRING_TYPE_NAME}, got {actual}");
    Diagnostic::new(
        KEY_DSL_STD_BASE64_ENCODE_NEEDS_STRING,
        message,
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_BASE64_DECODE_NEEDS_STRING: &str = "dsl.std.base64_decode_needs_string";

/// `BASE64_DECODE` with a non-string value. Takes the actual type
/// name.
pub fn std_base64_decode_needs_string(actual: &str) -> Diagnostic {
    let message = format!("{FUNC_BASE64_DECODE} expects a {STRING_TYPE_NAME}, got {actual}");
    Diagnostic::new(
        KEY_DSL_STD_BASE64_DECODE_NEEDS_STRING,
        message,
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_BASE64_DECODE_FAILED: &str = "dsl.std.base64_decode_failed";

/// `BASE64_DECODE` with an undecodable token. Takes the raw input
/// (`Debug` rendering lives here) and the underlying failure.
pub fn std_base64_decode_failed(input: &str, reason: &base64::DecodeError) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("{FUNC_BASE64_DECODE} cannot decode {input:?}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_BASE64_DECODE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_INPUT, input), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_BASE64_DECODE_NOT_UTF8: &str = "dsl.std.base64_decode_not_utf8";

/// `BASE64_DECODE` with a payload that is not UTF-8. Parameterless:
/// the input rides the enclosing call.
pub fn std_base64_decode_not_utf8() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STD_BASE64_DECODE_NOT_UTF8,
        format!("{FUNC_BASE64_DECODE} decoded bytes are not UTF-8"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_LOAD_TOML_NEEDS_ARG: &str = "dsl.std.load_toml_needs_arg";

/// `LOAD_TOML` without its path argument. Parameterless: the arity
/// shape already names the call, so no operand is attached.
pub fn std_load_toml_needs_arg() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STD_LOAD_TOML_NEEDS_ARG,
        format!("{FUNC_LOAD_TOML} requires a path argument"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_LOAD_TOML_NEEDS_STRING: &str = "dsl.std.load_toml_needs_string";

/// `LOAD_TOML` with a non-string path. Parameterless: the value rides
/// the enclosing call, so no operand is attached.
pub fn std_load_toml_needs_string() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STD_LOAD_TOML_NEEDS_STRING,
        format!("{FUNC_LOAD_TOML} path argument must evaluate to a string"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_LOAD_TOML_RESOLVE_FAILED: &str = "dsl.std.load_toml_resolve_failed";

/// `LOAD_TOML` path resolution failure. Takes the spelling and the
/// underlying failure.
pub fn std_load_toml_resolve_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to resolve TOML path '{path}': {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_LOAD_TOML_RESOLVE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_LOAD_TOML_READ_FAILED: &str = "dsl.std.load_toml_read_failed";

/// `LOAD_TOML` file read failure. Takes the spelling and the
/// underlying failure.
pub fn std_load_toml_read_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to read TOML file '{path}': {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_LOAD_TOML_READ_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_LOAD_TOML_NOT_UTF8: &str = "dsl.std.load_toml_not_utf8";

/// `LOAD_TOML` file with invalid UTF-8. Takes the spelling and the
/// underlying failure.
pub fn std_load_toml_not_utf8(path: &str, reason: &std::str::Utf8Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("invalid UTF-8 in TOML file '{path}': {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_LOAD_TOML_NOT_UTF8,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_TOML_PARSE_FAILED: &str = "dsl.std.toml_parse_failed";

/// TOML content that fails to parse. Takes the underlying failure.
pub fn std_toml_parse_failed(reason: &toml::de::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("TOML parse error: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_TOML_PARSE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PARSE_TOML_NEEDS_STRING: &str = "dsl.std.parse_toml_needs_string";

/// `PARSE_TOML` with a non-string value. Takes the actual type name.
pub fn std_parse_toml_needs_string(actual: &str) -> Diagnostic {
    let message = format!("{FUNC_PARSE_TOML} expects a {STRING_TYPE_NAME}, got {actual}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_TOML_NEEDS_STRING,
        message,
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_LOAD_JSON_NEEDS_ARG: &str = "dsl.std.load_json_needs_arg";

/// `LOAD_JSON` without its path argument. Parameterless: the arity
/// shape already names the call, so no operand is attached.
pub fn std_load_json_needs_arg() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STD_LOAD_JSON_NEEDS_ARG,
        format!("{FUNC_LOAD_JSON} requires a path argument"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_LOAD_JSON_NEEDS_STRING: &str = "dsl.std.load_json_needs_string";

/// `LOAD_JSON` with a non-string path. Parameterless: the value rides
/// the enclosing call, so no operand is attached.
pub fn std_load_json_needs_string() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STD_LOAD_JSON_NEEDS_STRING,
        format!("{FUNC_LOAD_JSON} path argument must evaluate to a string"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_LOAD_JSON_RESOLVE_FAILED: &str = "dsl.std.load_json_resolve_failed";

/// `LOAD_JSON` path resolution failure. Takes the spelling and the
/// underlying failure.
pub fn std_load_json_resolve_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to resolve JSON path '{path}': {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_LOAD_JSON_RESOLVE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_LOAD_JSON_READ_FAILED: &str = "dsl.std.load_json_read_failed";

/// `LOAD_JSON` file read failure. Takes the spelling and the
/// underlying failure.
pub fn std_load_json_read_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to read JSON file '{path}': {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_LOAD_JSON_READ_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_LOAD_JSON_NOT_UTF8: &str = "dsl.std.load_json_not_utf8";

/// `LOAD_JSON` file with invalid UTF-8. Takes the spelling and the
/// underlying failure.
pub fn std_load_json_not_utf8(path: &str, reason: &std::str::Utf8Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("invalid UTF-8 in JSON file '{path}': {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_LOAD_JSON_NOT_UTF8,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_JSON_PARSE_FAILED: &str = "dsl.std.json_parse_failed";

/// JSON content that fails to parse. Takes the underlying failure.
pub fn std_json_parse_failed(reason: &serde_json::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("JSON parse error: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_JSON_PARSE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PARSE_JSON_NEEDS_STRING: &str = "dsl.std.parse_json_needs_string";

/// `PARSE_JSON` with a non-string value. Takes the actual type name.
pub fn std_parse_json_needs_string(actual: &str) -> Diagnostic {
    let message = format!("{FUNC_PARSE_JSON} expects a {STRING_TYPE_NAME}, got {actual}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_JSON_NEEDS_STRING,
        message,
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_GLOB_NEEDS_ARG: &str = "dsl.std.glob_needs_arg";

/// `GLOB` without its pattern argument. Parameterless: the arity
/// shape already names the call, so no operand is attached.
pub fn std_glob_needs_arg() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STD_GLOB_NEEDS_ARG,
        format!("{FUNC_GLOB} requires a pattern argument"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_GLOB_NEEDS_STRING: &str = "dsl.std.glob_needs_string";

/// `GLOB` with a non-string pattern. Parameterless: the value rides
/// the enclosing call, so no operand is attached.
pub fn std_glob_needs_string() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_STD_GLOB_NEEDS_STRING,
        format!("{FUNC_GLOB} pattern argument must evaluate to a string"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_STD_GLOB_RESOLVE_FAILED: &str = "dsl.std.glob_resolve_failed";

/// `GLOB` root-resolution failure. Takes the underlying failure
/// verbatim: it already names the root and the cause, so no wrapper
/// is added.
pub fn std_glob_resolve_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    Diagnostic::new(
        KEY_DSL_STD_GLOB_RESOLVE_FAILED,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_GLOB_LIST_FAILED: &str = "dsl.std.glob_list_failed";

/// `GLOB` listing failure. Takes the underlying I/O failure verbatim:
/// the bare propagation it replaces carried no `GLOB` prefix, so none
/// is added.
pub fn std_glob_list_failed(reason: &std::io::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    Diagnostic::new(
        KEY_DSL_STD_GLOB_LIST_FAILED,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_HAS_KEY_NEEDS_MAP: &str = "dsl.std.has_key_needs_map";

/// `HAS_KEY` with a non-map first argument. Takes the actual type name.
pub fn std_has_key_needs_map(actual: &str) -> Diagnostic {
    let message = format!(
        "{FUNC_HAS_KEY} expects a {} as its first argument, got {actual}",
        MAP_TYPE_NAME
    );
    Diagnostic::new(
        KEY_DSL_STD_HAS_KEY_NEEDS_MAP,
        message,
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_MAP_SET_NEEDS_MAP: &str = "dsl.std.map_set_needs_map";

/// `MAP_SET` with a non-map first argument. Takes the actual type name.
pub fn std_map_set_needs_map(actual: &str) -> Diagnostic {
    let message = format!(
        "{FUNC_MAP_SET} expects a {} as its first argument, got {actual}",
        MAP_TYPE_NAME
    );
    Diagnostic::new(
        KEY_DSL_STD_MAP_SET_NEEDS_MAP,
        message,
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_MAP_SET_DUPLICATE: &str = "dsl.std.map_set_duplicate";

/// `MAP_SET` on a duplicate key. Takes the rejected key.
pub fn std_map_set_duplicate(key: &str) -> Diagnostic {
    let message = format!("{FUNC_MAP_SET} duplicate key '{key}'");
    Diagnostic::new(
        KEY_DSL_STD_MAP_SET_DUPLICATE,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_STD_MERGE_MAPS_NEEDS_LIST: &str = "dsl.std.merge_maps_needs_list";

/// `MERGE_MAPS` with a non-list argument. Takes the actual type name.
pub fn std_merge_maps_needs_list(actual: &str) -> Diagnostic {
    let message = format!(
        "{FUNC_MERGE_MAPS} expects a {} of {}s, got {actual}",
        LIST_TYPE_NAME, MAP_TYPE_NAME
    );
    Diagnostic::new(
        KEY_DSL_STD_MERGE_MAPS_NEEDS_LIST,
        message,
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_MERGE_MAPS_NEEDS_MAP: &str = "dsl.std.merge_maps_needs_map";

/// `MERGE_MAPS` element that is not a map. Takes the position and the
/// actual type name.
pub fn std_merge_maps_needs_map(index: usize, actual: &str) -> Diagnostic {
    let message = format!("{FUNC_MERGE_MAPS} element {index} is {actual}, not {MAP_TYPE_NAME}");
    Diagnostic::new(
        KEY_DSL_STD_MERGE_MAPS_NEEDS_MAP,
        message,
        Diagnostic::make_fields(&[(FIELD_INDEX, &index.to_string()), (FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_STD_MERGE_MAPS_DUPLICATE: &str = "dsl.std.merge_maps_duplicate";

/// `MERGE_MAPS` duplicate under `fail_on_duplicate`. Takes the
/// repeated key.
pub fn std_merge_maps_duplicate(key: &str) -> Diagnostic {
    let message = format!(
        "duplicate values key '{key}'; later files must not repeat it under fail_on_duplicate"
    );
    Diagnostic::new(
        KEY_DSL_STD_MERGE_MAPS_DUPLICATE,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_STD_TEXT_INVALID_PATTERN: &str = "dsl.std.text_invalid_pattern";

/// Invalid regex pattern. Takes the invoking function, the pattern,
/// and the underlying failure; `Debug` rendering of the pattern and
/// `Display` rendering of the failure live here.
pub fn std_text_invalid_pattern(func: &str, pattern: &str, reason: &regex::Error) -> Diagnostic {
    let reason_text = format!("{reason}");
    let message = format!("{func} invalid pattern {pattern:?}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_TEXT_INVALID_PATTERN,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNC, func),
            (FIELD_PATTERN, pattern),
            (FIELD_REASON, &reason_text),
        ]),
    )
}

pub const KEY_DSL_STD_TEXT_NEEDS_SEARCH: &str = "dsl.std.text_needs_search";

/// Literal replacement with an empty search string. Takes the
/// invoking function.
pub fn std_text_needs_search(func: &str) -> Diagnostic {
    let message = format!("{func} needs a non-empty search string");
    Diagnostic::new(
        KEY_DSL_STD_TEXT_NEEDS_SEARCH,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func)]),
    )
}

pub const KEY_DSL_STD_TEXT_NEEDS_NEEDLE: &str = "dsl.std.text_needs_needle";

/// Literal counting with an empty needle. Takes the invoking function.
pub fn std_text_needs_needle(func: &str) -> Diagnostic {
    let message = format!("{func} needs a non-empty needle");
    Diagnostic::new(
        KEY_DSL_STD_TEXT_NEEDS_NEEDLE,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func)]),
    )
}

pub const KEY_DSL_STD_TEXT_NEEDS_ONE_BASED_START: &str = "dsl.std.text_needs_one_based_start";

/// Line slicing with a zero or negative start. Takes the invoking
/// function and the rejected start.
pub fn std_text_needs_one_based_start(func: &str, from: i64) -> Diagnostic {
    let message = format!("{func} needs a 1-based start line, got {from}");
    Diagnostic::new(
        KEY_DSL_STD_TEXT_NEEDS_ONE_BASED_START,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func), (FIELD_FROM, &from.to_string())]),
    )
}

pub const KEY_DSL_STD_TEXT_NEEDS_ORDERED_RANGE: &str = "dsl.std.text_needs_ordered_range";

/// Line slicing with the start past the end. Takes the invoking
/// function and the rejected range.
pub fn std_text_needs_ordered_range(func: &str, from: i64, to: i64) -> Diagnostic {
    let message = format!("{func} needs start <= end, got {from}..={to}");
    Diagnostic::new(
        KEY_DSL_STD_TEXT_NEEDS_ORDERED_RANGE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNC, func),
            (FIELD_FROM, &from.to_string()),
            (FIELD_TO, &to.to_string()),
        ]),
    )
}

pub const KEY_DSL_STD_PIPE_NEEDS_STEP_IO: &str = "dsl.std.pipe_needs_step_io";

/// Refusal for pipe words reaching a template projection: one message
/// for every mirror op, so the boundary cannot drift per function.
/// Takes the invoking function.
pub fn std_pipe_needs_step_io(func: &str) -> Diagnostic {
    let message = format!(
        "{func} on {PIPE_TYPE_NAME} input needs step IO, unavailable to placeholder calls; pass a {STRING_TYPE_NAME} there"
    );
    Diagnostic::new(
        KEY_DSL_STD_PIPE_NEEDS_STEP_IO,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNC, func)]),
    )
}

pub const KEY_DSL_JSON_HANDLE_NEEDS_OBJECT: &str = "dsl.json.handle_needs_object";

/// `HANDLE` typed JSON decode on a non-object. Takes the offending
/// JSON value; `Display` rendering lives here.
pub fn json_handle_needs_object(other: &serde_json::Value) -> Diagnostic {
    let message = format!(
        "{HANDLE_TYPE_NAME} argument must be an object like {{\"task_id\": 7}}, got {other}"
    );
    Diagnostic::new(
        KEY_DSL_JSON_HANDLE_NEEDS_OBJECT,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &other.to_string())]),
    )
}

pub const KEY_DSL_JSON_HANDLE_EXACT_SHAPE: &str = "dsl.json.handle_exact_shape";

/// `HANDLE` typed JSON decode on a wrong-shaped object. Parameterless:
/// the exact `{"task_id": N}` spelling lives here.
pub fn json_handle_exact_shape() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_JSON_HANDLE_EXACT_SHAPE,
        format!(
            "{HANDLE_TYPE_NAME} argument must be exactly {{\"task_id\": N}} with no other keys"
        ),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_JSON_HANDLE_TASK_ID_POSITIVE: &str = "dsl.json.handle_task_id_positive";

/// `HANDLE` typed JSON decode on a non-positive `task_id`.
/// Parameterless: the backticked spelling lives here.
pub fn json_handle_task_id_positive() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_JSON_HANDLE_TASK_ID_POSITIVE,
        format!("{HANDLE_TYPE_NAME} argument `task_id` must be a positive integer"),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_JSON_HANDLE_ENCODE_NEEDS_HANDLE: &str = "dsl.json.handle_encode_needs_handle";

/// Typed JSON encode of a non-handle as `HANDLE`. Takes the type name;
/// quoting lives here.
pub fn json_handle_encode_needs_handle(actual: &str) -> Diagnostic {
    let message = format!("cannot encode {actual} as {HANDLE_TYPE_NAME}; expected a task handle");
    Diagnostic::new(
        KEY_DSL_JSON_HANDLE_ENCODE_NEEDS_HANDLE,
        message,
        Diagnostic::make_fields(&[(FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_IMPORT_NOT_IN_CLOSURE: &str = "dsl.import.not_in_closure";

/// IMPORT naming a file outside the static import closure. Takes the
/// path; the closure wording lives here.
pub fn import_not_in_closure(path: &str) -> Diagnostic {
    let message = format!("{KEYWORD_IMPORT} `{path}` cannot be read: not in the import closure");
    Diagnostic::new(
        KEY_DSL_IMPORT_NOT_IN_CLOSURE,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path)]),
    )
}

pub const KEY_DSL_IMPORT_EXPORT_TYPE_MISMATCH: &str = "dsl.import.export_type_mismatch";

/// IMPORT `EXPORT TYPE` naming no top-level `TYPE` in that file.
pub fn import_export_type_mismatch(path: &str, name: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_IMPORT} `{path}` {KEYWORD_EXPORT} {KEYWORD_TYPE} `{name}` does not match any top-level {KEYWORD_TYPE} in that file"
    );
    Diagnostic::new(
        KEY_DSL_IMPORT_EXPORT_TYPE_MISMATCH,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_CHECK_VAR_TAG: &str = "dsl.check.var_tag";

/// Static variable declaration type resolution failure. Takes the
/// variable name and the underlying failure. By value: same
/// sourceless-leaf guarantee as [`check_func_tag`].
pub fn check_var_tag(var: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("variable `${var}`: {reason_text}");
    Diagnostic::new(
        KEY_DSL_CHECK_VAR_TAG,
        message,
        Diagnostic::make_fields(&[(FIELD_VAR, var), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_CHECK_FUNC_TAG: &str = "dsl.check.func_tag";

/// Static function tag resolution failure. Takes the function name
/// and the underlying failure. By value: tag failures are
/// sourceless typing leaves, so the bare render matches the
/// retired anyhow-chain bytes exactly.
pub fn check_func_tag(name: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("function `{name}`: {reason_text}");
    Diagnostic::new(
        KEY_DSL_CHECK_FUNC_TAG,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, name), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_CHECK_STEP_WRAP: &str = "dsl.check.step_wrap";

/// Static step-attributed passthrough. Takes the 1-based step number
/// and the underlying failure; the `step N` prefix lives here.
/// By value: same sourceless-leaf guarantee as [`check_func_tag`].
pub fn check_step_wrap(step: usize, reason: Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("step {step}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_CHECK_STEP_WRAP,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_REASON, &reason_text),
        ]),
    )
}

pub const KEY_DSL_CHECK_CTX_WRAP: &str = "dsl.check.ctx_wrap";

/// Static context-attributed passthrough. Takes the context prefix
/// (a file key, `at()`, `step N, line L, col C`) and the underlying
/// keyed diagnostic; joining lives here. The inner diagnostic
/// renders through `{:#}` (message text for a fresh diagnostic),
/// so the joined message stays byte-identical to the old
/// anyhow-chain flattening with no `anyhow` carrier.
pub fn check_ctx_wrap(ctx: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{ctx}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_CHECK_CTX_WRAP,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, ctx), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_CHECK_EXACT_MISMATCH: &str = "dsl.check.exact_mismatch";

/// Static exact-shape mismatch. Takes the context and both sides;
/// structural rendering and quoting live here.
pub fn check_exact_mismatch(ctx: &str, expected: &TypeTag, actual: &TypeTag) -> Diagnostic {
    let exp = render_structural(expected);
    let act = render_structural(actual);
    let message = format!("{ctx}: TypeMismatch: expected `{exp}`, got `{act}`");
    Diagnostic::new(
        KEY_DSL_CHECK_EXACT_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_CTX, ctx),
            (FIELD_EXPECTED, &exp),
            (FIELD_ACTUAL, &act),
        ]),
    )
}

pub const KEY_DSL_CHECK_CANNOT_UNIFY: &str = "dsl.check.cannot_unify";

/// Static unification failure. Takes the context and both sides;
/// structural rendering and quoting live here.
pub fn check_cannot_unify(ctx: &str, left: &TypeTag, right: &TypeTag) -> Diagnostic {
    let l = render_structural(left);
    let r = render_structural(right);
    let message = format!("{ctx}: cannot unify `{l}` and `{r}`");
    Diagnostic::new(
        KEY_DSL_CHECK_CANNOT_UNIFY,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, ctx), (FIELD_LEFT, &l), (FIELD_RIGHT, &r)]),
    )
}

pub const KEY_DSL_CHECK_UNDEFINED_VAR: &str = "dsl.check.undefined_var";

/// Static undeclared variable read. Takes the location prefix
/// (`step N: ` or empty in RPN contexts) and the key; the `$` sigil
/// and quoting live here.
pub fn check_undefined_var(prefix: &str, key: &str) -> Diagnostic {
    let message = format!("{prefix}undefined variable `${key}`");
    Diagnostic::new(
        KEY_DSL_CHECK_UNDEFINED_VAR,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_VAR_NOT_GUARANTEED: &str = "dsl.check.var_not_guaranteed";

/// Static definite-unbound read: the name binds on no reachable path.
/// Takes the key; quoting lives here.
pub fn check_var_not_guaranteed(key: &str) -> Diagnostic {
    let message = format!(
        "variable `${key}` is not guaranteed to be defined on all reachable paths for this step"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_VAR_NOT_GUARANTEED,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_UNKNOWN_FIELD: &str = "dsl.check.unknown_field";

/// Static key-path field miss. Takes the location prefix, the part,
/// and the record fields; the expected-names join lives here.
pub fn check_unknown_field(prefix: &str, part: &str, fields: &[Field]) -> Diagnostic {
    let expected = fields
        .iter()
        .map(|f| f.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let message = format!("{prefix}unknown field `{part}`; expected fields: {expected}");
    Diagnostic::new(
        KEY_DSL_CHECK_UNKNOWN_FIELD,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PREFIX, prefix),
            (FIELD_PART, part),
            (FIELD_EXPECTED, &expected),
        ]),
    )
}

pub const KEY_DSL_CHECK_INVALID_ARRAY_INDEX: &str = "dsl.check.invalid_array_index";

/// Static key-path index miss. Takes the location prefix and the
/// part; quoting lives here.
pub fn check_invalid_array_index(prefix: &str, part: &str) -> Diagnostic {
    let message = format!("{prefix}invalid array index `{part}`");
    Diagnostic::new(
        KEY_DSL_CHECK_INVALID_ARRAY_INDEX,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix), (FIELD_PART, part)]),
    )
}

pub const KEY_DSL_CHECK_CANNOT_TRAVERSE: &str = "dsl.check.cannot_traverse";

/// Static key-path traversal through a scalar. Takes the location
/// prefix and the part; quoting lives here.
pub fn check_cannot_traverse(prefix: &str, part: &str) -> Diagnostic {
    let message = format!("{prefix}cannot traverse into scalar value at key `{part}`");
    Diagnostic::new(
        KEY_DSL_CHECK_CANNOT_TRAVERSE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix), (FIELD_PART, part)]),
    )
}

pub const KEY_DSL_CHECK_DUPLICATE_FUNC: &str = "dsl.check.duplicate_func";

/// Static duplicate function across imports. Takes the key and the
/// display path; quoting lives here.
pub fn check_duplicate_func(key: &str, display: &str) -> Diagnostic {
    let message = format!("duplicate function `{key}` from `{display}` collides across imports");
    Diagnostic::new(
        KEY_DSL_CHECK_DUPLICATE_FUNC,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key), (FIELD_DISPLAY, display)]),
    )
}

pub const KEY_DSL_CHECK_REDECLARE_CONST: &str = "dsl.check.redeclare_const";

/// Static `CONST` redeclaration. Takes the 1-based step number and the
/// key; quoting lives here.
pub fn check_redeclare_const(step: usize, key: &str) -> Diagnostic {
    let message = format!(
        "step {step}: redeclaration error: `{key}` is a {KEYWORD_CONST} binding and cannot be redeclared; {KEYWORD_CONST} and {KEYWORD_LET} share one namespace"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_REDECLARE_CONST,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_REDECLARE_LET: &str = "dsl.check.redeclare_let";

/// Static `LET` redeclaration. Takes the 1-based step number and the
/// key; the `$` sigil and quoting live here.
pub fn check_redeclare_let(step: usize, key: &str) -> Diagnostic {
    let message = format!(
        "step {step}: redeclaration error: `${key}` already declared in this scope; use `${key}` = ... to mutate"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_REDECLARE_LET,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_UNDECLARED_ENV: &str = "dsl.check.undeclared_env";

/// Static undeclared environment read. Takes the step position, the
/// scope label, the source prefix (`env:`/`script_env:`), and the
/// name; quoting lives here.
pub fn check_undeclared_env(pos: &str, label: &str, prefix: &str, name: &str) -> Diagnostic {
    let message = format!(
        "{pos} in {label}: uses undeclared environment variable `{prefix}{name}`: declare it first with {KEYWORD_ENV} or {KEYWORD_INHERIT_ENV}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_UNDECLARED_ENV,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_SCOPE, label),
            (FIELD_PREFIX, prefix),
            (FIELD_NAME, name),
        ]),
    )
}

pub const KEY_DSL_CHECK_EMPTY_PLACEHOLDER_VAR: &str = "dsl.check.empty_placeholder_var";

/// Static empty placeholder variable. Parameterless: the wording is
/// fixed.
pub fn check_empty_placeholder_var() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_CHECK_EMPTY_PLACEHOLDER_VAR,
        "invalid placeholder variable: empty variable reference".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_CHECK_INVALID_PLACEHOLDER_KEY: &str = "dsl.check.invalid_placeholder_key";

/// Static malformed placeholder key. Takes the post-`$` rest; quoting
/// lives here. Single owner with the runtime twin
/// [`eval_template_invalid_key`], so both phases name the same shape.
pub fn check_invalid_placeholder_key(rest: &str) -> Diagnostic {
    let message = invalid_placeholder_key_message(rest);
    Diagnostic::new(
        KEY_DSL_CHECK_INVALID_PLACEHOLDER_KEY,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, rest)]),
    )
}

pub const KEY_DSL_CHECK_BARE_SIGIL: &str = "dsl.check.bare_sigil";

/// Static bare-sigil read. Takes the shaped source; the hint wording
/// lives with the template owner.
pub fn check_bare_sigil(src: &str) -> Diagnostic {
    let message = oxdock_parser::template::bare_sigil_error(src);
    Diagnostic::new(
        KEY_DSL_CHECK_BARE_SIGIL,
        message,
        Diagnostic::make_fields(&[(FIELD_SRC, src)]),
    )
}

pub const KEY_DSL_CHECK_UNDEFINED_SCRIPT_VAR: &str = "dsl.check.undefined_script_var";

/// Static bare template head. Takes the key; quoting lives here.
pub fn check_undefined_script_var(key: &str) -> Diagnostic {
    let message = format!("undefined script variable: `{key}`");
    Diagnostic::new(
        KEY_DSL_CHECK_UNDEFINED_SCRIPT_VAR,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_PLACEHOLDER_UNKNOWN: &str = "dsl.check.placeholder_unknown";

/// Static unknown placeholder call. Takes the qualified name; quoting
/// lives here. The runtime path lists known functions; the static
/// gate cannot, so this is a distinct key.
pub fn check_placeholder_unknown(qualified: &str) -> Diagnostic {
    let message = format!("unknown placeholder function `{qualified}`");
    Diagnostic::new(
        KEY_DSL_CHECK_PLACEHOLDER_UNKNOWN,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, qualified)]),
    )
}

pub const KEY_DSL_CHECK_DISJOINT_ALIAS_MISS: &str = "dsl.check.disjoint_alias_miss";

/// Static disjoint platform-alias miss. Takes the alias, base, holder
/// files, host flag, and script probe; the miss wording lives with
/// the single owner in `super::native`.
pub fn check_disjoint_alias_miss(
    module: &str,
    name: &str,
    base: &str,
    files: &std::collections::HashSet<String>,
    has_host: bool,
    is_script: &dyn Fn(&str) -> bool,
) -> Diagnostic {
    let message = super::native::disjoint_alias_placeholder_miss(
        module, name, base, files, has_host, is_script,
    );
    Diagnostic::new(
        KEY_DSL_CHECK_DISJOINT_ALIAS_MISS,
        message,
        Diagnostic::make_fields(&[
            (FIELD_ALIAS, module),
            (FIELD_NAME, name),
            (FIELD_BASE, base),
        ]),
    )
}

pub const KEY_DSL_CHECK_PLACEHOLDER_MISS: &str = "dsl.check.placeholder_miss";

/// Static described placeholder miss. Takes the module, name, and the
/// three visibility flags; the wording lives with the single owner
/// in `super::native`. Returns `None` when the miss is undescribed
/// (the caller falls through to [`check_placeholder_unknown`]).
pub fn check_placeholder_miss(
    module: &str,
    name: &str,
    is_script: bool,
    is_stateful: bool,
    alias_known: bool,
) -> Option<Diagnostic> {
    let text = super::native::describe_placeholder_miss(
        module,
        name,
        is_script,
        is_stateful,
        alias_known,
    )?;
    Some(Diagnostic::new(
        KEY_DSL_CHECK_PLACEHOLDER_MISS,
        text,
        Diagnostic::make_fields(&[(FIELD_ALIAS, module), (FIELD_NAME, name)]),
    ))
}

pub const KEY_DSL_CHECK_TEMPLATE_ARITY_EXACT: &str = "dsl.check.template_arity_exact";

/// Static template call arity (exact). Takes the step position, scope
/// label, qualified name, expected total, and count.
pub fn check_template_arity_exact(
    pos: &str,
    label: &str,
    qualified: &str,
    total: usize,
    got: usize,
) -> Diagnostic {
    let message = format!("{pos} in {label}: {qualified}() expects {total} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_CHECK_TEMPLATE_ARITY_EXACT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_SCOPE, label),
            (FIELD_FUNCTION, qualified),
            (FIELD_EXPECTED, &total.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_CHECK_TEMPLATE_ARITY_RANGE: &str = "dsl.check.template_arity_range";

/// Static template call arity (range). Takes the step position, scope
/// label, qualified name, min, max, and count.
pub fn check_template_arity_range(
    pos: &str,
    label: &str,
    qualified: &str,
    min: usize,
    max: usize,
    got: usize,
) -> Diagnostic {
    let message =
        format!("{pos} in {label}: {qualified}() expects {min} to {max} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_CHECK_TEMPLATE_ARITY_RANGE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_SCOPE, label),
            (FIELD_FUNCTION, qualified),
            (FIELD_MIN, &min.to_string()),
            (FIELD_MAX, &max.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_CHECK_TEMPLATE_ARG_ALLOWED: &str = "dsl.check.template_arg_allowed";

/// Static template call closed-set miss. Takes the step position,
/// scope label, qualified and parameter names, the allowed values,
/// and the rendered literal; joining lives here.
pub fn check_template_arg_allowed(
    pos: &str,
    label: &str,
    qualified: &str,
    param: &str,
    allowed: &[&str],
    got: &str,
) -> Diagnostic {
    let joined = allowed.join(", ");
    let message = format!(
        "{pos} in {label}: {qualified}() argument `${param}` must be one of: {joined}, got {got:?}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_TEMPLATE_ARG_ALLOWED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_SCOPE, label),
            (FIELD_FUNCTION, qualified),
            (FIELD_PARAM, param),
            (FIELD_ALLOWED, &joined),
            (FIELD_GOT, got),
        ]),
    )
}

pub const KEY_DSL_CHECK_TEMPLATE_ARG_DEPTH: &str = "dsl.check.template_arg_depth";

/// Static template call argument nesting past the literal cap.
/// Parameterless: the cap renders from the shared constant.
pub fn check_template_arg_depth() -> Diagnostic {
    let max = oxdock_parser::template::MAX_TEMPLATE_ARG_DEPTH;
    let message = format!("placeholder call argument nests too deep (limit {max})");
    Diagnostic::new(
        KEY_DSL_CHECK_TEMPLATE_ARG_DEPTH,
        message,
        Diagnostic::make_fields(&[(FIELD_MAX, &max.to_string())]),
    )
}

pub const KEY_DSL_CHECK_EMPTY_PLACEHOLDER_ARG: &str = "dsl.check.empty_placeholder_arg";

/// Static empty template call argument. Parameterless: fixed wording.
pub fn check_empty_placeholder_arg() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_CHECK_EMPTY_PLACEHOLDER_ARG,
        "invalid placeholder call argument: empty variable reference".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_CHECK_DEPTH_FUNCTION: &str = "dsl.check.depth_function";

/// Static analysis nesting past the cap inside a function.
/// Takes the function key.
pub fn check_depth_function(key: &str) -> Diagnostic {
    let message = format!("static analysis depth exceeded in function `{key}`");
    Diagnostic::new(
        KEY_DSL_CHECK_DEPTH_FUNCTION,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, key)]),
    )
}

pub const KEY_DSL_CHECK_DEPTH_SCOPE: &str = "dsl.check.depth_scope";

/// Static analysis nesting past the cap inside a scope. Takes the
/// scope label.
pub fn check_depth_scope(label: &str) -> Diagnostic {
    let message = format!("static analysis depth exceeded in `{label}`");
    Diagnostic::new(
        KEY_DSL_CHECK_DEPTH_SCOPE,
        message,
        Diagnostic::make_fields(&[(FIELD_SCOPE, label)]),
    )
}
pub const KEY_DSL_CHECK_INVALID_PLACEHOLDER_ARG: &str = "dsl.check.invalid_placeholder_arg";

/// Static malformed placeholder call argument. Takes the source;
/// quoting lives here.
pub fn check_invalid_placeholder_arg(src: &str) -> Diagnostic {
    let message = format!("invalid placeholder call argument `{src}`");
    Diagnostic::new(
        KEY_DSL_CHECK_INVALID_PLACEHOLDER_ARG,
        message,
        Diagnostic::make_fields(&[(FIELD_SRC, src)]),
    )
}

pub const KEY_DSL_CHECK_INVALID_MAP_ENTRY: &str = "dsl.check.invalid_map_entry";

/// Static malformed map literal entry. Takes the entry; quoting lives
/// here.
pub fn check_invalid_map_entry(entry: &str) -> Diagnostic {
    let message = format!("invalid map literal entry `{entry}`: use key: value");
    Diagnostic::new(
        KEY_DSL_CHECK_INVALID_MAP_ENTRY,
        message,
        Diagnostic::make_fields(&[(FIELD_ENTRY, entry)]),
    )
}

pub const KEY_DSL_CHECK_DUPLICATE_MAP_KEY: &str = "dsl.check.duplicate_map_key";

/// Static duplicate map literal key. Takes the key; quoting lives
/// here.
pub fn check_duplicate_map_key(key: &str) -> Diagnostic {
    let message = format!("duplicate key `{key}` in map literal");
    Diagnostic::new(
        KEY_DSL_CHECK_DUPLICATE_MAP_KEY,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_VOID_BLOCK_BIND: &str = "dsl.check.void_block_bind";

/// Static `VOID` block bound to a variable. Takes the 1-based step
/// number and the variable; quoting lives here.
pub fn check_void_block_bind(step: usize, var: &str) -> Diagnostic {
    let message = format!("step {step}: {VOID_TYPE_NAME} block has no value to bind to `${var}`");
    Diagnostic::new(
        KEY_DSL_CHECK_VOID_BLOCK_BIND,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_VAR, var)]),
    )
}

pub const KEY_DSL_CHECK_CAPTURE_MISMATCH: &str = "dsl.check.capture_mismatch";

/// Static capture yield mismatch. Takes the 1-based step number, the
/// keyword (`LET`/`CONST`), the variable, and both sides; rendering
/// and quoting live here.
pub fn check_capture_mismatch(
    step: usize,
    kw: &str,
    var: &str,
    yield_tag: &TypeTag,
    tag: &TypeTag,
) -> Diagnostic {
    let y = render_structural(yield_tag);
    let t = render_structural(tag);
    let message = format!("step {step}: {kw} `${var}` captures {y} but declares {t}");
    Diagnostic::new(
        KEY_DSL_CHECK_CAPTURE_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_COMMAND, kw),
            (FIELD_VAR, var),
            (FIELD_YIELD, &y),
            (FIELD_DECLARES, &t),
        ]),
    )
}

pub const KEY_DSL_CHECK_AWAIT_NOT_HANDLE: &str = "dsl.check.await_not_handle";

/// Static `AWAIT` on a non-handle. Takes the 1-based step number, the
/// task variable, and the actual tag; rendering lives here.
pub fn check_await_not_handle(step: usize, task_var: &str, actual: &TypeTag) -> Diagnostic {
    let a = render_structural(actual);
    let message =
        format!("step {step}: {KEYWORD_AWAIT} `${task_var}` is {a}, not {HANDLE_TYPE_NAME}");
    Diagnostic::new(
        KEY_DSL_CHECK_AWAIT_NOT_HANDLE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_TASK, task_var),
            (FIELD_ACTUAL, &a),
        ]),
    )
}

pub const KEY_DSL_CHECK_AWAIT_VOID_PAYLOAD: &str = "dsl.check.await_void_payload";

/// Static `AWAIT` of a `HANDLE<VOID>` with an output binding. Takes
/// the 1-based step number and both variables.
pub fn check_await_void_payload(step: usize, task_var: &str, out_var: &str) -> Diagnostic {
    let message = format!(
        "step {step}: {KEYWORD_AWAIT} `${task_var}` is {HANDLE_TYPE_NAME}<{VOID_TYPE_NAME}>: no value to bind to `${out_var}`; use bare {KEYWORD_AWAIT} for join"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_AWAIT_VOID_PAYLOAD,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_TASK, task_var),
            (FIELD_VAR, out_var),
        ]),
    )
}

pub const KEY_DSL_CHECK_AWAIT_YIELD_MISMATCH: &str = "dsl.check.await_yield_mismatch";

/// Static `AWAIT` yield mismatch. Takes the 1-based step number, the
/// task and output variables, and both sides.
pub fn check_await_yield_mismatch(
    step: usize,
    task_var: &str,
    payload: &TypeTag,
    out_var: &str,
    tag: &TypeTag,
) -> Diagnostic {
    let p = render_structural(payload);
    let t = render_structural(tag);
    let message = format!(
        "step {step}: {KEYWORD_AWAIT} `${task_var}` yields {p} but `${out_var}` declares {t}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_AWAIT_YIELD_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_TASK, task_var),
            (FIELD_YIELD, &p),
            (FIELD_VAR, out_var),
            (FIELD_DECLARES, &t),
        ]),
    )
}

pub const KEY_DSL_CHECK_ASYNC_NOT_HANDLE: &str = "dsl.check.async_not_handle";

/// Static `ASYNC` binding with a non-`HANDLE` declaration. Takes the
/// 1-based step number, the variable, and the tag.
pub fn check_async_not_handle(step: usize, var: &str, tag: &TypeTag) -> Diagnostic {
    let t = render_structural(tag);
    let message = format!(
        "step {step}: {KEYWORD_ASYNC} `${var}` declares {t}, not {HANDLE_TYPE_NAME}; every {KEYWORD_ASYNC} position is {HANDLE_TYPE_NAME}-headed"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_ASYNC_NOT_HANDLE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_VAR, var),
            (FIELD_DECLARES, &t),
        ]),
    )
}

pub const KEY_DSL_CHECK_ASYNC_BARE_RETURN: &str = "dsl.check.async_bare_return";

/// Static `ASYNC` task with a bare `RETURN` under a valued payload.
/// Takes the 1-based step number, the variable, and the tag.
pub fn check_async_bare_return(step: usize, var: &str, tag: &TypeTag) -> Diagnostic {
    let t = render_structural(tag);
    let message = format!(
        "step {step}: {KEYWORD_ASYNC} `${var}` declares {t} but task has a bare {KEYWORD_RETURN}; bare {KEYWORD_RETURN} is only a void exit"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_ASYNC_BARE_RETURN,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_VAR, var),
            (FIELD_DECLARES, &t),
        ]),
    )
}

pub const KEY_DSL_CHECK_ASYNC_VOID_YIELD: &str = "dsl.check.async_void_yield";

/// Static `HANDLE<VOID>` task with a value `RETURN`. Takes the 1-based
/// step number, the return site, and the yielded tag.
pub fn check_async_void_yield(step: usize, site: DefSite, ty: &TypeTag) -> Diagnostic {
    let t = render_structural(ty);
    let line = site.line;
    let message = format!(
        "step {step}: {HANDLE_TYPE_NAME}<{VOID_TYPE_NAME}> task {KEYWORD_RETURN} at line {line} yields {t}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_ASYNC_VOID_YIELD,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_LINE, &line.to_string()),
            (FIELD_YIELD, &t),
        ]),
    )
}

pub const KEY_DSL_CHECK_ASYNC_NO_RETURN: &str = "dsl.check.async_no_return";

/// Static `ASYNC` task with no value `RETURN` under a valued payload.
/// Takes the 1-based step number, the variable, and the tag.
pub fn check_async_no_return(step: usize, var: &str, tag: &TypeTag) -> Diagnostic {
    let t = render_structural(tag);
    let message = format!(
        "step {step}: {KEYWORD_ASYNC} `${var}` declares {t} but task has no value {KEYWORD_RETURN}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_ASYNC_NO_RETURN,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_VAR, var),
            (FIELD_DECLARES, &t),
        ]),
    )
}

pub const KEY_DSL_CHECK_ASYNC_RETURN_MISMATCH: &str = "dsl.check.async_return_mismatch";

/// Static `ASYNC` task `RETURN` mismatching the payload. Takes the
/// 1-based step number, the variable, the declared tag, the return
/// site, and the yielded tag.
pub fn check_async_return_mismatch(
    step: usize,
    var: &str,
    tag: &TypeTag,
    site: DefSite,
    ty: &TypeTag,
) -> Diagnostic {
    let t = render_structural(tag);
    let y = render_structural(ty);
    let line = site.line;
    let message = format!(
        "step {step}: {KEYWORD_ASYNC} `${var}` declares {t} but task {KEYWORD_RETURN} at line {line} yields {y}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_ASYNC_RETURN_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_VAR, var),
            (FIELD_DECLARES, &t),
            (FIELD_LINE, &line.to_string()),
            (FIELD_YIELD, &y),
        ]),
    )
}

pub const KEY_DSL_CHECK_RETURN_OUTSIDE: &str = "dsl.check.return_outside";

/// Static `RETURN` outside any function, task, or block. Takes the
/// 1-based step number.
pub fn check_return_outside(step: usize) -> Diagnostic {
    let message = format!(
        "step {step}: {KEYWORD_RETURN} outside function, {KEYWORD_ASYNC} task, or {KEYWORD_LET} block"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_RETURN_OUTSIDE,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string())]),
    )
}

pub const KEY_DSL_CHECK_RETURN_CROSSES_ASYNC: &str = "dsl.check.return_crosses_async";

/// Static `RETURN` crossing an `ASYNC` statement boundary. Takes the
/// 1-based step number.
pub fn check_return_crosses_async(step: usize) -> Diagnostic {
    let message = format!("step {step}: {KEYWORD_RETURN} cannot cross {KEYWORD_ASYNC} boundary");
    Diagnostic::new(
        KEY_DSL_CHECK_RETURN_CROSSES_ASYNC,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string())]),
    )
}

pub const KEY_DSL_CHECK_UNDECLARED_SET: &str = "dsl.check.undeclared_set";

/// Static mutation of an undeclared variable. Takes the 1-based step
/// number and the key; quoting lives here.
pub fn check_undeclared_set(step: usize, key: &str) -> Diagnostic {
    let message = format!(
        "step {step}: undeclared variable `${key}`: declare it first with {KEYWORD_LET} `${key}`: {KEYWORD_TYPE} = ..."
    );
    Diagnostic::new(
        KEY_DSL_CHECK_UNDECLARED_SET,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_MUTATE_CONST: &str = "dsl.check.mutate_const";

/// Static mutation of a `CONST` binding. Takes the 1-based step number
/// and the key; quoting lives here.
pub fn check_mutate_const(step: usize, key: &str) -> Diagnostic {
    let message = format!(
        "step {step}: cannot mutate {KEYWORD_CONST} `{key}`: {KEYWORD_CONST} bindings are deeply immutable"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_MUTATE_CONST,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_ISOLATED_ALLOWLIST: &str = "dsl.check.isolated_allowlist";

/// Static isolated allowlist outside `ISOLATED`. Takes the 1-based
/// step number.
pub fn check_isolated_allowlist(step: usize) -> Diagnostic {
    let message = format!("step {step}: isolated allowlist outside {KEYWORD_ISOLATED}");
    Diagnostic::new(
        KEY_DSL_CHECK_ISOLATED_ALLOWLIST,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string())]),
    )
}

pub const KEY_DSL_CHECK_REMOTE_UNKNOWN_VAR: &str = "dsl.check.remote_unknown_var";

/// Static `REMOTE` use of a variable unknown outside. Takes the target
/// and the key; quoting lives here.
pub fn check_remote_unknown_var(target: &str, key: &str) -> Diagnostic {
    let message = format!("{KEYWORD_REMOTE} `{target}` uses unknown variable `${key}`");
    Diagnostic::new(
        KEY_DSL_CHECK_REMOTE_UNKNOWN_VAR,
        message,
        Diagnostic::make_fields(&[(FIELD_TARGET, target), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_REMOTE_UNDECLARED_ENV: &str = "dsl.check.remote_undeclared_env";

/// Static `REMOTE` shipment of an undeclared environment variable.
/// Takes the step position, scope label, target, and name.
pub fn check_remote_undeclared_env(pos: &str, label: &str, target: &str, name: &str) -> Diagnostic {
    let message = format!(
        "{pos} in {label}: {KEYWORD_REMOTE} `{target}` ships undeclared environment variable `env:{name}`: declare it first with {KEYWORD_ENV} or {KEYWORD_INHERIT_ENV}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_REMOTE_UNDECLARED_ENV,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_SCOPE, label),
            (FIELD_TARGET, target),
            (FIELD_NAME, name),
        ]),
    )
}

pub const KEY_DSL_CHECK_LIST_NOT_LIST: &str = "dsl.check.list_not_list";

/// Static `LIST_APPEND` on a non-list. Takes the 1-based step number,
/// the list variable, and the actual tag.
pub fn check_list_not_list(step: usize, list: &str, actual: &TypeTag) -> Diagnostic {
    let a = render_structural(actual);
    let message = format!(
        "step {step}: {KEYWORD_LIST_APPEND} `${list}`: variable is {a}, not {LIST_TYPE_NAME}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_LIST_NOT_LIST,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_LIST, list),
            (FIELD_ACTUAL, &a),
        ]),
    )
}

pub const KEY_DSL_CHECK_LIST_VOID_PUSH: &str = "dsl.check.list_void_push";

/// Static `LIST_APPEND` of a `VOID` item. Takes the 1-based step
/// number and the list variable.
pub fn check_list_void_push(step: usize, list: &str) -> Diagnostic {
    let message = format!(
        "step {step}: {KEYWORD_LIST_APPEND} `${list}`: {VOID_TYPE_NAME} has no value to push"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_LIST_VOID_PUSH,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_LIST, list)]),
    )
}

pub const KEY_DSL_CHECK_PIPE_MISMATCH: &str = "dsl.check.pipe_mismatch";

/// Static pipe binding to a non-`PIPE`. Takes the 1-based step number
/// and the actual tag name.
pub fn check_pipe_mismatch(step: usize, actual: &str) -> Diagnostic {
    let message = format!("step {step}: TypeMismatch: expected `{PIPE_TYPE_NAME}`, got `{actual}`");
    Diagnostic::new(
        KEY_DSL_CHECK_PIPE_MISMATCH,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_CHECK_MISSING_FIELD: &str = "dsl.check.missing_field";

/// Static record shape missing a required field. Takes the context
/// and the field name; quoting lives here.
pub fn check_missing_field(ctx: &str, name: &str) -> Diagnostic {
    let message = format!("{ctx}: missing field `{name}`");
    Diagnostic::new(
        KEY_DSL_CHECK_MISSING_FIELD,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, ctx), (FIELD_FIELD, name)]),
    )
}

pub const KEY_DSL_CHECK_RECORD_UNKNOWN_FIELD: &str = "dsl.check.record_unknown_field";

/// Static record shape with an unknown field. Takes the context and
/// the field name; quoting lives here.
pub fn check_record_unknown_field(ctx: &str, name: &str) -> Diagnostic {
    let message = format!("{ctx}: unknown field `{name}`");
    Diagnostic::new(
        KEY_DSL_CHECK_RECORD_UNKNOWN_FIELD,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, ctx), (FIELD_FIELD, name)]),
    )
}

pub const KEY_DSL_CHECK_BREAK_OUTSIDE_SWITCH: &str = "dsl.check.break_outside_switch";

/// Static `BREAK` outside any loop or `SWITCH`. Takes the 1-based
/// step number.
pub fn check_break_outside_switch(step: usize) -> Diagnostic {
    let message = format!("step {step}: {KEYWORD_BREAK} outside loop or {KEYWORD_SWITCH}");
    Diagnostic::new(
        KEY_DSL_CHECK_BREAK_OUTSIDE_SWITCH,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string())]),
    )
}

pub const KEY_DSL_CHECK_FLOW_OUTSIDE_LOOP: &str = "dsl.check.flow_outside_loop";

/// Static flow word outside any loop. Takes the 1-based step number
/// and the word (`BREAK`/`CONTINUE`).
pub fn check_flow_outside_loop(step: usize, word: &str) -> Diagnostic {
    let message = format!("step {step}: {word} outside loop");
    Diagnostic::new(
        KEY_DSL_CHECK_FLOW_OUTSIDE_LOOP,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_FLOW, word)]),
    )
}

pub const KEY_DSL_CHECK_FLOW_CROSSES_FUNC: &str = "dsl.check.flow_crosses_func";

/// Static flow word crossing a function boundary. Takes the 1-based
/// step number, the word, and the function name.
pub fn check_flow_crosses_func(step: usize, word: &str, name: &str) -> Diagnostic {
    let message = format!("step {step}: {word} cannot cross function boundary (in {name}())");
    Diagnostic::new(
        KEY_DSL_CHECK_FLOW_CROSSES_FUNC,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_FLOW, word),
            (FIELD_FUNCTION, name),
        ]),
    )
}

pub const KEY_DSL_CHECK_FLOW_CROSSES_BLOCK: &str = "dsl.check.flow_crosses_block";

/// Static flow word crossing a block boundary. Takes the 1-based step
/// number and the word.
pub fn check_flow_crosses_block(step: usize, word: &str) -> Diagnostic {
    let message = format!("step {step}: {word} cannot cross block boundary");
    Diagnostic::new(
        KEY_DSL_CHECK_FLOW_CROSSES_BLOCK,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_FLOW, word)]),
    )
}

pub const KEY_DSL_CHECK_FLOW_CROSSES_ASYNC: &str = "dsl.check.flow_crosses_async";

/// Static flow word crossing an `ASYNC` boundary. Takes the 1-based
/// step number and the word.
pub fn check_flow_crosses_async(step: usize, word: &str) -> Diagnostic {
    let message = format!("step {step}: {word} cannot cross {KEYWORD_ASYNC} boundary");
    Diagnostic::new(
        KEY_DSL_CHECK_FLOW_CROSSES_ASYNC,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_FLOW, word)]),
    )
}

pub const KEY_DSL_CHECK_ARG_VOID: &str = "dsl.check.arg_void";

/// Static `VOID` argument where a value is required. Takes the
/// context; the `VOID` wording lives here.
pub fn check_arg_void(ctx: &str) -> Diagnostic {
    let message = format!("{ctx}: {VOID_TYPE_NAME} has no value to pass");
    Diagnostic::new(
        KEY_DSL_CHECK_ARG_VOID,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, ctx)]),
    )
}

pub const KEY_DSL_CHECK_ANY_INTO_CONCRETE: &str = "dsl.check.any_into_concrete";

/// Static untyped `ANY` flowing into a concrete parameter. Takes the
/// context and the expected tag; rendering lives here.
pub fn check_any_into_concrete(ctx: &str, expected: &TypeTag) -> Diagnostic {
    let exp = render_structural(expected);
    let message = format!(
        "{ctx}: untyped ANY value flows into `{exp}` parameter; bind through {KEYWORD_LET} `$x`: `{exp}` first"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_ANY_INTO_CONCRETE,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, ctx), (FIELD_EXPECTED, &exp)]),
    )
}

pub const KEY_DSL_CHECK_ASYNC_DECL_NOT_HANDLE: &str = "dsl.check.async_decl_not_handle";

/// Static `ASYNC FUNC` without a `HANDLE` declaration. Takes the
/// function key and the declared tag.
pub fn check_async_decl_not_handle(key: &str, declared: &TypeTag) -> Diagnostic {
    let d = render_structural(declared);
    let message = format!(
        "function `{key}` declares {d}, but {KEYWORD_ASYNC} {KEYWORD_FUNC} must declare {HANDLE_TYPE_NAME} or {HANDLE_TYPE_NAME}<T>"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_ASYNC_DECL_NOT_HANDLE,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, key), (FIELD_DECLARES, &d)]),
    )
}

pub const KEY_DSL_CHECK_FUNC_FALLTHROUGH: &str = "dsl.check.func_fallthrough";

/// Static function falling through with no `RETURN` on some path.
/// Takes the function key and the declared tag.
pub fn check_func_fallthrough(key: &str, declared: &TypeTag) -> Diagnostic {
    let d = render_structural(declared);
    let message = format!(
        "function `{key}` declares {d} but may fall through with no {KEYWORD_RETURN} on some path"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_FUNC_FALLTHROUGH,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, key), (FIELD_DECLARES, &d)]),
    )
}

pub const KEY_DSL_CHECK_FUNC_NO_RETURN: &str = "dsl.check.func_no_return";

/// Static function with no `RETURN` on any path. Takes the function
/// key and the declared tag.
pub fn check_func_no_return(key: &str, declared: &TypeTag) -> Diagnostic {
    let d = render_structural(declared);
    let message = format!("function `{key}` declares {d} but has no {KEYWORD_RETURN} on any path");
    Diagnostic::new(
        KEY_DSL_CHECK_FUNC_NO_RETURN,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, key), (FIELD_DECLARES, &d)]),
    )
}

pub const KEY_DSL_CHECK_FUNC_BARE_RETURN: &str = "dsl.check.func_bare_return";

/// Static function with a bare `RETURN` under a valued declaration.
/// Takes the function key and the declared tag.
pub fn check_func_bare_return(key: &str, declared: &TypeTag) -> Diagnostic {
    let d = render_structural(declared);
    let message = format!(
        "function `{key}` declares {d} but has a bare {KEYWORD_RETURN} on some path; bare {KEYWORD_RETURN} is only a void exit"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_FUNC_BARE_RETURN,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, key), (FIELD_DECLARES, &d)]),
    )
}

pub const KEY_DSL_CHECK_FUNC_VOID_YIELD: &str = "dsl.check.func_void_yield";

/// Static `VOID` function with a value `RETURN`. Takes the function
/// key, the return site, and the yielded tag.
pub fn check_func_void_yield(key: &str, site: DefSite, ty: &TypeTag) -> Diagnostic {
    let t = render_structural(ty);
    let line = site.line;
    let message = format!(
        "function `{key}` declares {VOID_TYPE_NAME} but {KEYWORD_RETURN} at line {line} yields {t}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_FUNC_VOID_YIELD,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, key),
            (FIELD_LINE, &line.to_string()),
            (FIELD_YIELD, &t),
        ]),
    )
}

pub const KEY_DSL_CHECK_FUNC_NO_VALUE_RETURN: &str = "dsl.check.func_no_value_return";

/// Static function with no value `RETURN` on any path. Takes the
/// function key and the declared tag.
pub fn check_func_no_value_return(key: &str, declared: &TypeTag) -> Diagnostic {
    let d = render_structural(declared);
    let message =
        format!("function `{key}` declares {d} but has no value {KEYWORD_RETURN} on any path");
    Diagnostic::new(
        KEY_DSL_CHECK_FUNC_NO_VALUE_RETURN,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, key), (FIELD_DECLARES, &d)]),
    )
}

pub const KEY_DSL_CHECK_FUNC_RETURN_MISMATCH: &str = "dsl.check.func_return_mismatch";

/// Static function `RETURN` mismatching the declaration. Takes the
/// function key, the declared tag, the return site, and the yielded
/// tag.
pub fn check_func_return_mismatch(
    key: &str,
    declared: &TypeTag,
    site: DefSite,
    ty: &TypeTag,
) -> Diagnostic {
    let d = render_structural(declared);
    let t = render_structural(ty);
    let line = site.line;
    let message =
        format!("function `{key}` declares {d} but {KEYWORD_RETURN} at line {line} yields {t}");
    Diagnostic::new(
        KEY_DSL_CHECK_FUNC_RETURN_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, key),
            (FIELD_DECLARES, &d),
            (FIELD_LINE, &line.to_string()),
            (FIELD_YIELD, &t),
        ]),
    )
}

pub const KEY_DSL_CHECK_UNKNOWN_FUNCTION: &str = "dsl.check.unknown_function";

/// Static unknown function with an import hint suffix. Takes the name
/// and the hint (empty when no file exports the base); joining lives
/// here.
pub fn check_unknown_function(name: &str, hint: &str) -> Diagnostic {
    let message = format!("unknown function `{name}`{hint}");
    Diagnostic::new(
        KEY_DSL_CHECK_UNKNOWN_FUNCTION,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name), (FIELD_HINT, hint)]),
    )
}

pub const KEY_DSL_CHECK_CONST_NO_ALIAS_AT: &str = "dsl.check.const_no_alias_at";

/// Static `CONST` read with no import alias exporting the name. Takes
/// the step position, the qualified name, and the alias.
pub fn check_const_no_alias_at(pos: &str, qualified: &str, alias: &str) -> Diagnostic {
    let message = format!(
        "{pos}: unknown {KEYWORD_CONST} `{qualified}`: no import alias `{alias}` exports that name"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_CONST_NO_ALIAS_AT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_NAME, qualified),
            (FIELD_ALIAS, alias),
        ]),
    )
}

pub const KEY_DSL_CHECK_CONST_AMBIGUOUS_AT: &str = "dsl.check.const_ambiguous_at";

/// Static ambiguous `CONST` alias. Takes the step position, alias,
/// name, and holder files; the `function`->`CONST` wording lives in
/// the single owner in `super::native`.
pub fn check_const_ambiguous_at(
    pos: &str,
    alias: &str,
    name: &str,
    files: &std::collections::HashSet<String>,
) -> Diagnostic {
    let message = format!(
        "{pos}: {}",
        super::native::const_ambiguous_message(alias, name, files)
    );
    Diagnostic::new(
        KEY_DSL_CHECK_CONST_AMBIGUOUS_AT,
        message,
        Diagnostic::make_fields(&[(FIELD_POS, pos), (FIELD_ALIAS, alias), (FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_CHECK_CONST_IS_LET_AT: &str = "dsl.check.const_is_let_at";

/// Static `LET` binding read as `CONST`. Takes the step position and
/// the qualified name.
pub fn check_const_is_let_at(pos: &str, qualified: &str) -> Diagnostic {
    let message = format!(
        "{pos}: `{qualified}` is a {KEYWORD_LET} binding and cannot be exported: only {KEYWORD_CONST} bindings cross the module boundary"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_CONST_IS_LET_AT,
        message,
        Diagnostic::make_fields(&[(FIELD_POS, pos), (FIELD_NAME, qualified)]),
    )
}

pub const KEY_DSL_CHECK_CONST_HINTED_AT: &str = "dsl.check.const_hinted_at";

/// Static unknown `CONST` with a resolution hint. Takes the step
/// position, the qualified name, and the hint.
pub fn check_const_hinted_at(pos: &str, qualified: &str, hint: &str) -> Diagnostic {
    let message = format!("{pos}: unknown {KEYWORD_CONST} `{qualified}`: {hint}");
    Diagnostic::new(
        KEY_DSL_CHECK_CONST_HINTED_AT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_NAME, qualified),
            (FIELD_HINT, hint),
        ]),
    )
}

pub const KEY_DSL_CHECK_CALL_ARITY_EXACT: &str = "dsl.check.call_arity_exact";

/// Static call arity (exact). Takes the 1-based step number, the base
/// name, the expected total, and the count.
pub fn check_call_arity_exact(step: usize, display: &str, total: usize, got: usize) -> Diagnostic {
    let message = format!("step {step}: {display}() expects {total} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_CHECK_CALL_ARITY_EXACT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_FUNCTION, display),
            (FIELD_EXPECTED, &total.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_CHECK_CALL_ARITY_RANGE: &str = "dsl.check.call_arity_range";

/// Static call arity (range). Takes the 1-based step number, the base
/// name, min, max, and the count.
pub fn check_call_arity_range(
    step: usize,
    display: &str,
    min: usize,
    max: usize,
    got: usize,
) -> Diagnostic {
    let message = format!("step {step}: {display}() expects {min} to {max} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_CHECK_CALL_ARITY_RANGE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_FUNCTION, display),
            (FIELD_MIN, &min.to_string()),
            (FIELD_MAX, &max.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_CHECK_APPLY_ARITY_EXACT: &str = "dsl.check.apply_arity_exact";

/// Static checked-call arity (exact) with an optional RPN position.
/// Takes the location prefix, the base name, the expected total, and
/// the count.
pub fn check_apply_arity_exact(
    prefix: &str,
    display: &str,
    total: usize,
    got: usize,
) -> Diagnostic {
    let message = format!("{prefix}{display}() expects {total} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_CHECK_APPLY_ARITY_EXACT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PREFIX, prefix),
            (FIELD_FUNCTION, display),
            (FIELD_EXPECTED, &total.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_CHECK_APPLY_ARITY_RANGE: &str = "dsl.check.apply_arity_range";

/// Static checked-call arity (range) with an optional RPN position.
/// Takes the location prefix, the base name, min, max, and the count.
pub fn check_apply_arity_range(
    prefix: &str,
    display: &str,
    min: usize,
    max: usize,
    got: usize,
) -> Diagnostic {
    let message = format!("{prefix}{display}() expects {min} to {max} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_CHECK_APPLY_ARITY_RANGE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PREFIX, prefix),
            (FIELD_FUNCTION, display),
            (FIELD_MIN, &min.to_string()),
            (FIELD_MAX, &max.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_CHECK_CALL_ARG_ALLOWED: &str = "dsl.check.call_arg_allowed";

/// Static checked-call closed-set miss. Takes the argument context,
/// the allowed values, and the rendered literal; joining lives here.
pub fn check_call_arg_allowed(pat: &str, allowed: &[&str], text: &str) -> Diagnostic {
    let joined = allowed.join(", ");
    let message = format!("{pat} must be one of: {joined}, got {text:?}");
    Diagnostic::new(
        KEY_DSL_CHECK_CALL_ARG_ALLOWED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_CTX, pat),
            (FIELD_ALLOWED, &joined),
            (FIELD_GOT, text),
        ]),
    )
}

pub const KEY_DSL_CHECK_VOID_IN_ARITHMETIC: &str = "dsl.check.void_in_arithmetic";

/// Static `VOID` in arithmetic. Takes the location prefix (possibly
/// empty in RPN contexts).
pub fn check_void_in_arithmetic(prefix: &str) -> Diagnostic {
    let message = format!("{prefix}{VOID_TYPE_NAME} has no value in arithmetic");
    Diagnostic::new(
        KEY_DSL_CHECK_VOID_IN_ARITHMETIC,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix)]),
    )
}

pub const KEY_DSL_CHECK_ARITHMETIC_TYPE: &str = "dsl.check.arithmetic_type";

/// Static non-numeric arithmetic. Takes the location prefix.
pub fn check_arithmetic_type(prefix: &str) -> Diagnostic {
    let message = format!("{prefix}Type Error: arithmetic requires Int or Float");
    Diagnostic::new(
        KEY_DSL_CHECK_ARITHMETIC_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix)]),
    )
}

pub const KEY_DSL_CHECK_VOID_TO_NEGATE: &str = "dsl.check.void_to_negate";

/// Static `VOID` under unary negation. Takes the location prefix.
pub fn check_void_to_negate(prefix: &str) -> Diagnostic {
    let message = format!("{prefix}{VOID_TYPE_NAME} has no value to negate");
    Diagnostic::new(
        KEY_DSL_CHECK_VOID_TO_NEGATE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix)]),
    )
}

pub const KEY_DSL_CHECK_NEGATE_TYPE: &str = "dsl.check.negate_type";

/// Static non-numeric unary negation. Takes the location prefix and
/// the actual type name.
pub fn check_negate_type(prefix: &str, actual: &str) -> Diagnostic {
    let message = format!("{prefix}Type Error: unary '-' requires Int or Float, got {actual}");
    Diagnostic::new(
        KEY_DSL_CHECK_NEGATE_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix), (FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_CHECK_VOID_TO_COMPARE: &str = "dsl.check.void_to_compare";

/// Static `VOID` in an ordering comparison. Takes the location
/// prefix.
pub fn check_void_to_compare(prefix: &str) -> Diagnostic {
    let message = format!("{prefix}{VOID_TYPE_NAME} has no value to compare");
    Diagnostic::new(
        KEY_DSL_CHECK_VOID_TO_COMPARE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix)]),
    )
}

pub const KEY_DSL_CHECK_ORDERING_TYPE: &str = "dsl.check.ordering_type";

/// Static non-numeric ordering comparison. Takes the location prefix.
pub fn check_ordering_type(prefix: &str) -> Diagnostic {
    let message = format!("{prefix}Type Error: ordering comparison requires Int or Float");
    Diagnostic::new(
        KEY_DSL_CHECK_ORDERING_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix)]),
    )
}

pub const KEY_DSL_CHECK_RPN_UNDERFLOW: &str = "dsl.check.rpn_underflow";

/// Static RPN stack underflow. Parameterless: an internal invariant,
/// never user input.
pub fn check_rpn_underflow() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_CHECK_RPN_UNDERFLOW,
        "internal error: RPN stack underflow".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_CHECK_RPN_LEFTOVER: &str = "dsl.check.rpn_leftover";

/// Static RPN stack with leftover values. Takes the count.
pub fn check_rpn_leftover(count: usize) -> Diagnostic {
    let message = format!("internal error: RPN stack left {count} values");
    Diagnostic::new(
        KEY_DSL_CHECK_RPN_LEFTOVER,
        message,
        Diagnostic::make_fields(&[(FIELD_COUNT, &count.to_string())]),
    )
}

pub const KEY_DSL_CHECK_BLOCK_FALLTHROUGH: &str = "dsl.check.block_fallthrough";

/// Static block falling through with no `RETURN` on some path. Takes
/// the step position.
pub fn check_block_fallthrough(pos: &str) -> Diagnostic {
    let message = format!("{pos}: block may fall through with no {KEYWORD_RETURN} on some path");
    Diagnostic::new(
        KEY_DSL_CHECK_BLOCK_FALLTHROUGH,
        message,
        Diagnostic::make_fields(&[(FIELD_POS, pos)]),
    )
}

pub const KEY_DSL_CHECK_VOID_NO_VALUE: &str = "dsl.check.void_no_value";

/// Static `VOID` where a template value is required. Parameterless:
/// fixed wording, shared by map and list literals.
pub fn check_void_no_value() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_CHECK_VOID_NO_VALUE,
        "VOID has no value to pass".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

/// Test-only reason sample for `reason: &Diagnostic` ctors (see
/// the `tests` module below for the byte-identical contract).
#[cfg(test)]
pub(crate) const KEY_TEST_REASON_SAMPLE: &str = "test.reason.sample";

/// Test-only reason sample for `reason: &Diagnostic` ctors (see
/// the `tests` module below for the byte-identical contract).
#[cfg(test)]
pub(crate) fn reason_sample(msg: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_TEST_REASON_SAMPLE,
        msg.to_string(),
        Diagnostic::make_fields(&[]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `Utf8Error` sample built at runtime: a literal invalid
    /// sequence would trip the `invalid_from_utf8` lint, so the
    /// bytes go through a `Vec` first.
    fn utf8_err_sample() -> std::str::Utf8Error {
        String::from_utf8(vec![0xff]).unwrap_err().utf8_error()
    }

    /// A `regex::Error` sample built at runtime: a literal invalid
    /// pattern would trip the `invalid_regex` lint, so the pattern
    /// goes through a `String` first.
    fn regex_err_sample() -> regex::Error {
        let pattern = "[".to_owned();
        regex::Regex::new(&pattern).unwrap_err()
    }

    /// A `ParseError` sample built from a sourceless typing leaf:
    /// the round trip preserves the message, so pins observe the
    /// real inline shape instead of an anyhow placeholder.
    fn parse_err_sample() -> ParseError {
        use oxdock_parser::{ParseErrorKind, SpanContext};
        ParseError::from_diagnostic(
            ParseErrorKind::Syntax,
            typing_max_depth(8, "X"),
            &SpanContext::line_only(0),
        )
    }

    /// A `ParseError` sample with no embedded diagnostic: the
    /// engine fallback path owns these under
    /// `dsl.engine.parse_failed`.
    fn parse_err_fallback_sample() -> ParseError {
        use oxdock_parser::SpanContext;
        ParseError::syntax(
            "boom".to_string(),
            Vec::new(),
            None,
            &SpanContext::line_only(0),
        )
    }

    /// An `ExitStatus` sample built through the shared test helper:
    /// numeric codes render through the shared exit helper, so tests
    /// pin the numeric code in fields, never the platform text.
    fn exit_status_sample() -> std::process::ExitStatus {
        oxdock_sys_test_utils::exit_status_from_code(1)
    }

    /// A signal-terminated wait status (Unix only): no exit code, so
    /// the platform rendering applies instead of the numeric helper.
    #[cfg(unix)]
    fn exit_status_signal_sample() -> std::process::ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(9)
    }

    #[test]
    fn exit_status_fields_carry_code_for_normal_exits() {
        let status = exit_status_sample();
        assert_eq!(status.code(), Some(1));
        for diag in [
            eval_run_exit_status("echo hi", &status),
            eval_run_argv_exit_status(&["echo".to_string()], &status),
            eval_async_exit_status(None, &status),
            eval_await_exit_status("t", &status),
        ] {
            assert_eq!(diag.fields().get(FIELD_CODE), Some(&"1".to_string()));
            assert!(!diag.fields().contains_key(FIELD_STATUS));
        }
    }

    #[cfg(unix)]
    #[test]
    fn exit_status_fields_carry_status_for_signals() {
        let status = exit_status_signal_sample();
        assert_eq!(status.code(), None);
        for diag in [
            eval_run_exit_status("echo hi", &status),
            eval_run_argv_exit_status(&["echo".to_string()], &status),
            eval_async_exit_status(None, &status),
            eval_await_exit_status("t", &status),
        ] {
            assert!(diag.fields().contains_key(FIELD_STATUS));
            assert!(!diag.fields().contains_key(FIELD_CODE));
        }
    }

    #[test]
    fn clash_names_both_sides() {
        let d = alias_clash("x", "y", "z");
        assert_eq!(d.key(), KEY_DSL_ALIAS_CLASH);
        assert_eq!(d.message(), "alias `x` for field `y` clashes with `z`");
    }

    #[test]
    fn self_and_duplicate_have_distinct_keys() {
        assert_eq!(alias_self("a", "a").key(), KEY_DSL_ALIAS_SELF);
        assert_eq!(map_duplicate_field("a").key(), KEY_DSL_MAP_DUPLICATE_FIELD);
    }

    #[test]
    fn every_resolution_error_has_a_distinct_key() {
        let types = vec!["STRING".to_string()];
        let empty: Vec<String> = vec![];
        let keys = [
            typing_max_depth(8, "INT").key(),
            typing_bare_map().key(),
            typing_bare_list().key(),
            typing_bare_handle().key(),
            alias_cycle(&["A".to_string(), "A".to_string()]).key(),
            typing_unknown("NOPE", &types, &empty, &empty).key(),
            typing_unregistered("LET $x", "NOPE", &types).key(),
            typing_void_position("LET $x").key(),
            check_unknown_option("F", "k", &["a", "b"]).key(),
            check_option_value(&reason_sample("x")).key(),
            typing_no_args("STRING").key(),
            typing_handle_arity().key(),
            typing_list_arity().key(),
            typing_map_bare("MAP").key(),
            typing_default_mismatch("f", "INT").key(),
            typing_empty_union().key(),
            alias_already_defined("A").key(),
            alias_builtin_collision("A").key(),
            alias_host_collision("A").key(),
            alias_schema_collision("A").key(),
            alias_func_collision("A").key(),
            mcp_export_type_unknown("T").key(),
            mcp_break_outside_loop(1).key(),
            mcp_continue_outside_loop(1).key(),
            mcp_return_outside_function(1).key(),
            mcp_unknown_tool("FOO").key(),
            mcp_call_failed(&reason_sample("boom"), "", "").key(),
            import_cycle(&["a".to_string(), "b".to_string()]).key(),
            import_depth_limit(8, "f").key(),
            import_not_found("f").key(),
            import_cannot_resolve("f", &reason_sample("x")).key(),
            import_cannot_read("f", &reason_sample("x")).key(),
            import_bad_utf8("f", &utf8_err_sample()).key(),
            import_parse_failed("f", &parse_err_sample()).key(),
            engine_parse_failed(&parse_err_fallback_sample()).key(),
            import_missing_export("f", "FUNC", "g").key(),
            import_unknown_member("f", "function", "g").key(),
            import_unknown_type("f", "T", None).key(),
            import_failed_validation("f", typing_max_depth(8, "X")).key(),
            import_stateful_harvest("f", "g").key(),
            import_unknown_function("f", "g").key(),
            import_type_collision("f", "T", "a", "b").key(),
            import_const_no_alias("q", "A").key(),
            import_const_ambiguous("A", "N", &std::collections::HashSet::new()).key(),
            import_const_hinted("q", "h").key(),
            import_const_unknown("q").key(),
            import_const_uninitialized("q").key(),
            import_const_is_let("q").key(),
            import_const_forward_failed("x").key(),
            import_not_in_closure("f").key(),
            import_export_type_mismatch("f", "T").key(),
            check_var_tag("v", typing_max_depth(8, "X")).key(),
            check_func_tag("f", typing_max_depth(8, "X")).key(),
            check_step_wrap(3, typing_max_depth(8, "X")).key(),
            check_ctx_wrap("ctx", &import_const_forward_failed("x")).key(),
            check_exact_mismatch("ctx", &TypeTag::Int, &TypeTag::String).key(),
            check_cannot_unify("ctx", &TypeTag::Int, &TypeTag::String).key(),
            check_undefined_var("step 1: ", "x").key(),
            check_var_not_guaranteed("x").key(),
            check_unknown_field("step 1: ", "a", &[]).key(),
            check_invalid_array_index("", "0").key(),
            check_cannot_traverse("", "k").key(),
            check_duplicate_func("F", "f.oxdock").key(),
            check_redeclare_const(1, "x").key(),
            check_redeclare_let(1, "x").key(),
            check_undeclared_env("step 1", "top", "env:", "K").key(),
            check_empty_placeholder_var().key(),
            check_invalid_placeholder_key("foo").key(),
            check_bare_sigil("$x").key(),
            check_undefined_script_var("k").key(),
            check_placeholder_unknown("A::F").key(),
            check_disjoint_alias_miss(
                "A",
                "F",
                "F",
                &std::collections::HashSet::new(),
                false,
                &|_| false,
            )
            .key(),
            check_placeholder_miss("M", "F", true, false, false)
                .expect("described")
                .key(),
            check_template_arity_exact("step 1", "top", "F", 1, 2).key(),
            check_template_arity_range("step 1", "top", "F", 1, 2, 3).key(),
            check_template_arg_allowed("step 1", "top", "F", "p", &["a"], "b").key(),
            check_template_arg_depth().key(),
            check_empty_placeholder_arg().key(),
            check_invalid_placeholder_arg("x").key(),
            check_invalid_map_entry("e").key(),
            check_duplicate_map_key("k").key(),
            check_void_no_value().key(),
            check_depth_function("F").key(),
            check_depth_scope("top").key(),
            check_void_block_bind(1, "x").key(),
            check_capture_mismatch(1, "LET", "x", &TypeTag::String, &TypeTag::Int).key(),
            check_await_not_handle(1, "t", &TypeTag::String).key(),
            check_await_void_payload(1, "t", "x").key(),
            check_await_yield_mismatch(1, "t", &TypeTag::String, "x", &TypeTag::Int).key(),
            check_async_not_handle(1, "x", &TypeTag::Int).key(),
            check_async_bare_return(1, "x", &TypeTag::Int).key(),
            check_async_void_yield(1, DefSite::new(3, 0), &TypeTag::Int).key(),
            check_async_no_return(1, "x", &TypeTag::Int).key(),
            check_async_return_mismatch(
                1,
                "x",
                &TypeTag::Int,
                DefSite::new(3, 0),
                &TypeTag::String,
            )
            .key(),
            check_return_outside(1).key(),
            check_return_crosses_async(1).key(),
            check_undeclared_set(1, "x").key(),
            check_mutate_const(1, "x").key(),
            check_isolated_allowlist(1).key(),
            check_remote_unknown_var("t", "x").key(),
            check_remote_undeclared_env("step 1", "top", "t", "K").key(),
            check_list_not_list(1, "l", &TypeTag::String).key(),
            check_list_void_push(1, "l").key(),
            check_pipe_mismatch(1, "STRING").key(),
            check_missing_field("ctx", "f").key(),
            check_record_unknown_field("ctx", "f").key(),
            check_break_outside_switch(1).key(),
            check_flow_outside_loop(1, "CONTINUE").key(),
            check_flow_crosses_func(1, "BREAK", "F").key(),
            check_flow_crosses_block(1, "BREAK").key(),
            check_flow_crosses_async(1, "BREAK").key(),
            check_arg_void("ctx").key(),
            check_any_into_concrete("ctx", &TypeTag::String).key(),
            check_async_decl_not_handle("F", &TypeTag::Int).key(),
            check_func_fallthrough("F", &TypeTag::Int).key(),
            check_func_no_return("F", &TypeTag::Int).key(),
            check_func_bare_return("F", &TypeTag::Int).key(),
            check_func_void_yield("F", DefSite::new(3, 0), &TypeTag::Int).key(),
            check_func_no_value_return("F", &TypeTag::Int).key(),
            check_func_return_mismatch("F", &TypeTag::Int, DefSite::new(3, 0), &TypeTag::String)
                .key(),
            check_unknown_function("F", "").key(),
            check_const_no_alias_at("step 1", "A::C", "A").key(),
            check_const_ambiguous_at("step 1", "A", "C", &std::collections::HashSet::new()).key(),
            check_const_is_let_at("step 1", "A::C").key(),
            check_const_hinted_at("step 1", "A::C", "h").key(),
            check_call_arity_exact(1, "F", 1, 2).key(),
            check_call_arity_range(1, "F", 1, 2, 3).key(),
            check_apply_arity_exact("", "F", 1, 2).key(),
            check_apply_arity_range("", "F", 1, 2, 3).key(),
            check_call_arg_allowed("ctx", &["a"], "b").key(),
            check_void_in_arithmetic("").key(),
            check_arithmetic_type("").key(),
            check_void_to_negate("").key(),
            check_negate_type("", "STRING").key(),
            check_void_to_compare("").key(),
            check_ordering_type("").key(),
            check_rpn_underflow().key(),
            check_rpn_leftover(2).key(),
            check_block_fallthrough("step 1").key(),
            import_flow_crosses_boundary("BREAK", 3, "f").key(),
            func_zero_value_missing("MAP").key(),
            func_param_type("F", std_unknown_type("T")).key(),
            func_optional_param("F", "p", func_zero_value_missing("INT")).key(),
            func_shadow_reserved("F").key(),
            func_duplicate_in_scope("F").key(),
            func_param_values_without_type("p", "F").key(),
            func_optional_before_required("p", "F").key(),
            func_optional_without_map("p", "F").key(),
            func_ambiguous_alias("A", "F", &std::collections::HashSet::new()).key(),
            func_export_unknown("F").key(),
            func_placeholder_unknown("M", "F", &["M::F".to_string()]).key(),
            func_describe_unqualified("F").key(),
            func_unknown("F").key(),
            func_arg_arity_exact("F", 1, 0).key(),
            func_arg_arity_range("F", 1, 2, 3).key(),
            func_arg_must_be_string("F", "p").key(),
            func_arg_must_be_one_of("F", "p", &["a", "b"], "c").key(),
            func_arg_must_be_finite("F", "p", f64::INFINITY).key(),
            func_arg_must_be_bool("F", "p", "x").key(),
            func_arg_must_be_bool_or_string("F", "p", &crate::Value::string("x".to_string())).key(),
            func_arg_must_be_pipe("F", "p", "STRING").key(),
            func_arg_must_be_semaphore("F", "p", "STRING").key(),
            func_arg_must_be_handle("F", "p", "STRING").key(),
            func_arg_expects_custom("F", "p", "T", "STRING").key(),
            eval_call_unknown("F", "").key(),
            eval_call_unknown_rpn("F", "").key(),
            eval_call_failed("F", &reason_sample("x")).key(),
            eval_call_recursion_limit("F").key(),
            eval_call_arity_exact("F", 1, 0).key(),
            eval_call_arity_range("F", 1, 2, 0).key(),
            eval_call_missing_param("p", "F").key(),
            eval_call_zero_value_failed("F", "p", eval_remove_missing("x")).key(),
            eval_call_flow_crosses_func(3, "BREAK", "F").key(),
            eval_for_needs_key_value().key(),
            eval_for_map_key_type("INT").key(),
            eval_for_needs_list_or_map(&crate::Value::string("x".to_string())).key(),
            std_unknown_type("T").key(),
            std_contains_needle_type("INT").key(),
            std_contains_haystack_type("INT").key(),
            std_len_unexpected_type("INT").key(),
            std_is_terminal_expected("nope").key(),
            std_semaphore_needs_positive(0).key(),
            std_bool_needs_bool_or_string(&crate::Value::string("x".to_string())).key(),
            std_bool_cannot_coerce("BOOL", "x").key(),
            std_shell_split_failed(&shell_words::ParseError).key(),
            std_path_base_failed(&reason_sample("x")).key(),
            std_path_rel_failed(&reason_sample("x")).key(),
            std_parse_args_arity(2).key(),
            std_parse_args_bool_flag("f", "x").key(),
            std_parse_args_bool_type("f", "INT").key(),
            std_parse_args_needs_value("f").key(),
            std_parse_args_expects_int("f").key(),
            std_parse_args_expects_float("f").key(),
            std_parse_args_not_utf8().key(),
            std_parse_args_lex_error(&lexopt::Error::UnexpectedOption("--x".to_string())).key(),
            std_parse_args_schema_flag_empty().key(),
            std_parse_args_duplicate_flag("f", None).key(),
            std_parse_args_missing_flag("f", None).key(),
            std_parse_args_unknown_flag("f").key(),
            std_parse_args_schema_type("S", &reason_sample("x")).key(),
            std_parse_args_schema_shape("S").key(),
            std_parse_args_schema_field_type("f", "INT").key(),
            std_parse_args_arg_shape(&reason_sample("x")).key(),
            std_parse_flags_arity(2).key(),
            std_parse_flags_positional(&["a".to_string()]).key(),
            std_parse_positionals_arity(2).key(),
            std_parse_byte_count_negative(-1).key(),
            std_parse_byte_count_integral(1.5).key(),
            std_parse_byte_count_shape(&crate::Value::string("x".to_string())).key(),
            std_parse_byte_count_range("x").key(),
            std_int_non_integer_float(1.5).key(),
            std_int_bad_string("x").key(),
            std_int_bad_type(&crate::Value::string("x".to_string())).key(),
            std_float_non_finite_float(f64::INFINITY).key(),
            std_float_bad_string("x").key(),
            std_float_non_finite_string("inf").key(),
            std_float_bad_type(&crate::Value::string("x".to_string())).key(),
            eval_math_stack_underflow().key(),
            eval_math_stack_len(2).key(),
            eval_arith_overflow_div_zero().key(),
            eval_arith_needs_numeric(
                &crate::Value::string("x".to_string()),
                &crate::Value::string("y".to_string()),
            )
            .key(),
            eval_float_div_zero().key(),
            eval_non_finite_result().key(),
            eval_neg_overflow().key(),
            eval_neg_needs_numeric(&crate::Value::string("x".to_string())).key(),
            eval_condition_needs_bool(&crate::Value::string("x".to_string())).key(),
            eval_expected_int("x").key(),
            eval_int_arg_resolve(&reason_sample("x")).key(),
            eval_dispatch_failed(&reason_sample("x")).key(),
            eval_pipe_assertion_read_failed(&reason_sample("x")).key(),
            eval_with_io_unexpanded().key(),
            eval_with_io_geometry_needs_tty().key(),
            eval_with_io_tty_no_stderr().key(),
            eval_with_io_tty_needs_run().key(),
            eval_with_io_duplicate_stream("stdin").key(),
            eval_pipe_handle_mismatch("STRING", &crate::Value::string("x".to_string())).key(),
            eval_async_cancelled().key(),
            eval_flow_crosses_remote(1, "BREAK").key(),
            eval_stdin_lock_failed("READ").key(),
            eval_stdin_read_failed(None, &std::io::Error::other("x")).key(),
            eval_assert_stdin_overflow("ASSERT_EQ").key(),
            eval_assert_stdout_overflow("ASSERT_EQ").key(),
            eval_assert_no_exact_capture("ASSERT_EQ").key(),
            eval_assert_hash_mismatch("ASSERT_EQ", "a", "b").key(),
            eval_assert_hash_match("ASSERT_EQ", "a").key(),
            eval_assert_hash_needs_string("ASSERT_EQ", &crate::Value::string("x".to_string()))
                .key(),
            eval_assert_stream_mismatch("ASSERT_EQ", None, "a").key(),
            eval_assert_stream_mismatch_text("ASSERT_EQ", "a", "b").key(),
            eval_assert_stream_unexpected_equal("ASSERT_NE", "a").key(),
            eval_assert_stderr_unsupported("ASSERT_EQ").key(),
            eval_assert_requires_expected("ASSERT_EQ").key(),
            eval_assert_value_mismatch(
                "ASSERT_EQ",
                &crate::Value::string("a".to_string()),
                &crate::Value::string("b".to_string()),
            )
            .key(),
            eval_assert_value_unexpected_equal(
                "ASSERT_NE",
                &crate::Value::string("a".to_string()),
                &crate::Value::string("a".to_string()),
            )
            .key(),
            eval_assert_pipe_mismatch("ASSERT_EQ", None, "a").key(),
            eval_assert_pipe_mismatch_text("ASSERT_EQ", "a", "b").key(),
            eval_assert_pipe_unexpected_equal("ASSERT_NE", "a").key(),
            eval_assert_contains_str_mismatch("ASSERT_CONTAINS", "n", "h").key(),
            eval_assert_contains_value_mismatch(
                "ASSERT_CONTAINS",
                "n",
                &crate::Value::string("x".to_string()),
            )
            .key(),
            eval_assert_contains_missing("ASSERT_CONTAINS", "n").key(),
            eval_assert_contains_needs_haystack(
                "ASSERT_CONTAINS",
                &crate::Value::string("x".to_string()),
            )
            .key(),
            eval_assert_contains_emitted_mismatch("ASSERT_CONTAINS", "n", "e").key(),
            eval_assert_contains_pipe_mismatch("ASSERT_CONTAINS", "n", "h").key(),
            eval_break_outside_loop().key(),
            eval_continue_outside_loop().key(),
            eval_capture_flow_outside_loop(1, "BREAK").key(),
            eval_capture_return_outside_function(1).key(),
            eval_block_flow_crosses_block(1, "BREAK").key(),
            eval_async_flow_crosses_async(1, "BREAK").key(),
            eval_capture_with_io_stdout("LET").key(),
            eval_capture_not_utf8("LET", "a", eval_remove_missing("x")).key(),
            eval_async_entry_unavailable().key(),
            eval_task_var_undefined("t").key(),
            eval_task_not_handle("t").key(),
            eval_task_not_found("$t").key(),
            eval_await_cancelled("t").key(),
            eval_await_member_not_handle("$w[0]", "INT").key(),
            eval_await_timeout("t").key(),
            eval_await_exit_status("t", &exit_status_sample()).key(),
            eval_await_fell_off("LET", "o", "t").key(),
            eval_cancel_gone("t").key(),
            eval_cancel_already("t").key(),
            eval_timeout_deadline("1s").key(),
            eval_inside_isolated().key(),
            eval_isolated_outside_allowlist().key(),
            eval_placeholder_miss_text("placeholder miss").key(),
            eval_remote_copy_outside_guest().key(),
            eval_remote_rewind_failed(&std::io::Error::other("rewind")).key(),
            eval_remote_push_file_read_failed(&std::io::Error::other("r")).key(),
            eval_remote_push_file_write_failed(&std::io::Error::other("w")).key(),
            eval_remote_unknown_var("t", "v").key(),
            eval_remote_unrenderable_var("v", "HANDLE", "t").key(),
            eval_remote_unknown_env("t", "N").key(),
            eval_remote_fetch_missing("a/b", None).key(),
            eval_remote_fetch_entry_cap("a/b", 100_000).key(),
            eval_remote_fetch_no_file_name("a/b").key(),
            eval_remote_no_session("t").key(),
            eval_remote_exit_status("t", 3).key(),
            eval_remote_transport_failed("t").key(),
            eval_remote_push_destination_escapes("a", &reason_sample("x")).key(),
            eval_remote_push_target_outside("a", &reason_sample("x")).key(),
            eval_remote_push_symlink_over_dir("a").key(),
            eval_with_io_tty_live_pipe("stdin").key(),
            eval_write_live_pipe("stdout").key(),
            eval_run_cancelled("echo hi").key(),
            eval_run_argv_cancelled(&["echo".to_string()]).key(),
            eval_run_unexpected_capture("echo hi").key(),
            eval_run_argv_unexpected_capture(&["echo".to_string()]).key(),
            eval_run_exit_status("echo hi", &exit_status_sample()).key(),
            eval_run_argv_exit_status(&["echo".to_string()], &exit_status_sample()).key(),
            eval_run_needs_program("[]").key(),
            eval_run_pty_exit_status("echo hi", 1).key(),
            eval_run_exec_requires_arg().key(),
            eval_pipe_not_utf8("ASSERT", &String::from_utf8(vec![0xff]).unwrap_err()).key(),
            eval_run_spawn_failed("echo hi", &reason_sample("x")).key(),
            eval_run_argv_spawn_failed(&["echo".to_string()], &reason_sample("x")).key(),
            eval_run_exec_pipe_arg().key(),
            eval_run_exec_semaphore_arg().key(),
            eval_run_exec_permit_arg().key(),
            eval_run_exec_element_needs_string("map").key(),
            eval_sleep_cancelled().key(),
            eval_copy_failed("a", "b", &reason_sample("x")).key(),
            eval_copy_git_failed("r", "a", "b", &reason_sample("x")).key(),
            eval_copy_no_file_name("p").key(),
            eval_copy_destination_escapes("p", &reason_sample("x")).key(),
            eval_symlink_failed("a", "b", &reason_sample("x")).key(),
            eval_symlink_no_file_name("a").key(),
            eval_archive_failed("a", "b", &reason_sample("x")).key(),
            eval_archive_no_file_name("a", "b", "d").key(),
            eval_archive_refuses_symlink_source("a", "b").key(),
            eval_archive_refuses_symlink("a", "b", "c").key(),
            eval_archive_destination_is_source("a", "a").key(),
            eval_archive_destination_inside_tree("a", "b").key(),
            eval_unarchive_failed("a", "b", &reason_sample("x")).key(),
            eval_unarchive_member_failed("a", "b", &reason_sample("x")).key(),
            eval_unarchive_bad_max_bytes(
                "a",
                "b",
                "r",
                oxdock_parser::diagnostics::invalid_byte_count("r"),
            )
            .key(),
            eval_unarchive_expansion_cap("a", "b", 8, "p").key(),
            eval_unarchive_refuses_symlink("a", "b", "p", "t").key(),
            eval_unarchive_restore_mode_failed("a", "b", &reason_sample("x")).key(),
            eval_workdir_failed("p", &reason_sample("x")).key(),
            eval_mkdir_resolve_failed("p", &reason_sample("x")).key(),
            eval_mkdir_create_failed("p", &reason_sample("x")).key(),
            eval_set_executable_failed("p", &reason_sample("x")).key(),
            eval_ls_resolve_failed(Some("p"), &reason_sample("x")).key(),
            eval_ls_read_failed("p", &reason_sample("x")).key(),
            eval_read_resolve_failed("p", &reason_sample("x")).key(),
            eval_read_open_failed("p", &reason_sample("x")).key(),
            eval_read_file_failed(&std::io::Error::other("x")).key(),
            eval_read_write_failed(&std::io::Error::other("x")).key(),
            eval_read_needs_stdin().key(),
            eval_read_line_needs_stdin().key(),
            eval_read_line_not_utf8(&String::from_utf8(vec![0xff]).unwrap_err()).key(),
            eval_write_resolve_failed("p", &reason_sample("x")).key(),
            eval_ensure_parent_failed("p", &reason_sample("x")).key(),
            eval_write_file_failed("p", &reason_sample("x")).key(),
            eval_write_needs_stdin("p").key(),
            eval_write_open_failed("p", &reason_sample("x")).key(),
            eval_write_stream_failed("p", &reason_sample("x")).key(),
            eval_append_resolve_failed("p", &reason_sample("x")).key(),
            eval_append_failed("p", &reason_sample("x")).key(),
            eval_append_needs_stdin("p").key(),
            eval_append_open_failed("p", &reason_sample("x")).key(),
            eval_append_line_resolve_failed("p", &reason_sample("x")).key(),
            eval_remove_failed("p", &reason_sample("x")).key(),
            eval_remove_protected("p").key(),
            eval_remove_missing("p").key(),
            eval_remove_link_changed("p").key(),
            eval_remove_not_empty_failed("p", &reason_sample("x")).key(),
            eval_expand_resolve_failed("p", &reason_sample("x")).key(),
            eval_expand_read_failed("p", &reason_sample("x")).key(),
            eval_expand_write_failed(&std::io::Error::other("x")).key(),
            eval_stream_write_failed(&std::io::Error::other("x")).key(),
            eval_expand_needs_stdin().key(),
            eval_install_failed("a", "b", &reason_sample("x")).key(),
            eval_prompt_no_answer("m").key(),
            eval_prompt_write_failed("m", &std::io::Error::other("x")).key(),
            eval_prompt_flush_failed("m", &std::io::Error::other("x")).key(),
            eval_prompt_read_failed("m", &std::io::Error::other("x")).key(),
            eval_prompt_eof("m").key(),
            eval_prompt_bind_failed("v", eval_remove_missing("x")).key(),
            eval_list_append_failed("v", eval_remove_missing("x")).key(),
            eval_async_exit_status(None, &exit_status_sample()).key(),
            eval_arg_expr_needs_step_ctx(&Expr::Env("X".to_string())).key(),
            eval_arg_expand_failed(eval_template_placeholder_miss("x")).key(),
            coerce_type_mismatch(
                "coercion",
                &TypeTag::Int,
                &crate::Value::string("x".to_string()),
            )
            .key(),
            coerce_string_to_pipe("x").key(),
            coerce_pipe_to_string().key(),
            coerce_check_failed(&reason_sample("x")).key(),
            eval_host_return_failed(&reason_sample("x")).key(),
            eval_scope_underflow().key(),
            eval_redeclare_var("x").key(),
            eval_redeclare_const("x").key(),
            eval_no_var_scope().key(),
            eval_const_mutation("x").key(),
            eval_undeclared_declare("x", "TYPE").key(),
            eval_undeclared("x").key(),
            eval_list_not_list("x", "STRING").key(),
            eval_list_value_not_list("x").key(),
            eval_list_element_failed(&reason_sample("x")).key(),
            eval_scratch_materialize_failed(&reason_sample("x")).key(),
            eval_task_cap_exceeded(64).key(),
            eval_const_arg_bare_sigil("foo").key(),
            eval_template_missing_key("foo", false).key(),
            eval_template_empty_placeholder().key(),
            eval_template_invalid_key("foo").key(),
            eval_template_empty_env().key(),
            eval_template_bare_sigil("foo").key(),
            eval_template_placeholder_miss("unknown placeholder").key(),
            std_pipe_read_failed("TEXT_REPLACE", &reason_sample("x")).key(),
            std_pipe_create_failed("TEXT_REPLACE", &reason_sample("x")).key(),
            std_pipe_spawn_failed("TEXT_REPLACE", &std::io::Error::other("x")).key(),
            std_pipe_reader_lock_poisoned("TEXT_REPLACE").key(),
            std_pipe_writer_lock_poisoned("TEXT_REPLACE").key(),
            std_pump_not_utf8().key(),
            std_pump_writer_lock_poisoned().key(),
            std_pump_write_failed(&std::io::Error::other("x")).key(),
            std_pump_spill_drain_failed(&std::io::Error::other("x")).key(),
            std_pump_spill_failed(&std::io::Error::other("x")).key(),
            std_pump_downstream_closed().key(),
            std_pipe_handle_spent().key(),
            std_pipe_needs_pipe("TEXT_REPLACE", "STRING").key(),
            std_pipe_close_needs_script().key(),
            std_assert_lock_poisoned("TEXT_REPLACE").key(),
            std_pipe_chunk_read_failed("TEXT_REPLACE", &std::io::Error::other("x")).key(),
            std_pipe_input_not_utf8("TEXT_REPLACE").key(),
            std_pipe_spill_failed("TEXT_REPLACE", &std::io::Error::other("x")).key(),
            std_pipe_write_failed("TEXT_REPLACE", &std::io::Error::other("x")).key(),
            eval_compare_equality_shape().key(),
            eval_ordering_needs_numeric(
                &crate::Value::string("x".to_string()),
                &crate::Value::string("y".to_string()),
            )
            .key(),
            eval_unstaged_int_boundary(9223372036854775808).key(),
            eval_undefined_var("x").key(),
            eval_key_not_found("k").key(),
            eval_invalid_array_index("k").key(),
            eval_index_out_of_bounds(7).key(),
            eval_traverse_scalar("k").key(),
            eval_path_type_needs_arg().key(),
            eval_path_type_needs_string().key(),
            eval_is_exec_needs_arg().key(),
            eval_is_exec_needs_string().key(),
            eval_path_writable_needs_arg().key(),
            eval_path_writable_needs_string().key(),
            eval_path_resolve_failed("p", &reason_sample("x")).key(),
            eval_workdir_resolve_failed(&reason_sample("x")).key(),
            std_text_invalid_pattern("TEXT_MATCH", "[", &regex_err_sample()).key(),
            std_text_needs_search("TEXT_REPLACE").key(),
            std_text_needs_needle("TEXT_COUNT").key(),
            std_text_needs_one_based_start("TEXT_LINES_RANGE", 0).key(),
            std_text_needs_ordered_range("TEXT_LINES_RANGE", 3, 2).key(),
            std_pipe_needs_step_io("TEXT_REPLACE").key(),
            std_format_byte_count_negative(-1).key(),
            std_format_duration_negative(-1).key(),
            std_parse_duration_range("x").key(),
            std_to_json_non_finite_float(f64::NAN).key(),
            std_to_json_unencodable("VOID").key(),
            std_to_json_encode_failed(
                &serde_json::from_str::<serde_json::Value>("{bad").unwrap_err(),
            )
            .key(),
            std_load_toml_needs_arg().key(),
            std_load_toml_needs_string().key(),
            std_load_toml_resolve_failed("p", &reason_sample("x")).key(),
            std_load_toml_read_failed("p", &reason_sample("x")).key(),
            std_load_toml_not_utf8("p", &utf8_err_sample()).key(),
            std_toml_parse_failed(&toml::from_str::<serde_json::Value>("a = ").unwrap_err()).key(),
            std_parse_toml_needs_string("INT").key(),
            std_load_json_needs_arg().key(),
            std_load_json_needs_string().key(),
            std_load_json_resolve_failed("p", &reason_sample("x")).key(),
            std_load_json_read_failed("p", &reason_sample("x")).key(),
            std_load_json_not_utf8("p", &utf8_err_sample()).key(),
            std_json_parse_failed(&serde_json::from_str::<serde_json::Value>("{bad").unwrap_err())
                .key(),
            std_parse_json_needs_string("INT").key(),
            std_glob_needs_arg().key(),
            std_glob_needs_string().key(),
            std_glob_resolve_failed(&reason_sample("x")).key(),
            std_glob_list_failed(&std::io::Error::other("x")).key(),
            std_has_key_needs_map("INT").key(),
            std_map_set_needs_map("INT").key(),
            std_map_set_duplicate("k").key(),
            std_merge_maps_needs_list("INT").key(),
            std_merge_maps_needs_map(0, "INT").key(),
            std_merge_maps_duplicate("k").key(),
            std_base64_encode_needs_string("INT").key(),
            std_base64_decode_needs_string("INT").key(),
            std_base64_decode_failed("!!!", &base64::DecodeError::InvalidByte(0, b'!')).key(),
            std_base64_decode_not_utf8().key(),
            json_handle_needs_object(&serde_json::json!(7)).key(),
            json_handle_exact_shape().key(),
            json_handle_task_id_positive().key(),
            json_handle_encode_needs_handle("STRING").key(),
        ];
        let mut seen = std::collections::HashSet::new();
        for k in keys {
            assert!(seen.insert(k), "duplicate key {k}");
        }
    }

    #[test]
    fn messages_match_canonical_wording() {
        assert_eq!(
            typing_bare_map().message(),
            "bare `MAP` is not a declaration type: write a shape (`MAP<name: TYPE, ...>`) or `MAP<ANY>` for maps with unknown keys"
        );
        assert_eq!(
            typing_bare_list().message(),
            "bare `LIST` is not a declaration type: write a shape (`LIST<TYPE>`) or `LIST<ANY>` for lists with unknown elements"
        );
        assert_eq!(
            typing_bare_handle().message(),
            "bare `HANDLE` is not a declaration type: write `HANDLE<T>` for a known payload or `HANDLE<ANY>` for an unknown one"
        );
        assert_eq!(
            typing_no_args("STRING").message(),
            "`STRING` takes no type arguments"
        );
        assert_eq!(
            typing_handle_arity().message(),
            "`HANDLE` takes exactly one bare type argument"
        );
        assert_eq!(
            typing_list_arity().message(),
            "`LIST` takes exactly one bare type argument"
        );
        assert_eq!(
            typing_empty_union().message(),
            "empty union: no member shapes to admit"
        );
        assert_eq!(
            typing_unregistered("LET $x", "NOPE", &["STRING".to_string()]).message(),
            "LET $x declares unregistered type 'NOPE'; known types: STRING"
        );
        assert_eq!(
            typing_void_position("LET $x").message(),
            "LET $x declares VOID outside a return annotation: VOID is only a return type (or HANDLE<VOID> payload)"
        );
        assert_eq!(
            check_unknown_option("F", "k", &["a", "b"]).message(),
            "F() unknown option 'k' (expected: a, b)"
        );
        assert_eq!(
            check_option_value(&reason_sample("F() option 'k': expected INT, got STRING"))
                .message(),
            "F() option 'k': expected INT, got STRING"
        );
        assert_eq!(
            alias_cycle(&["A".to_string(), "B".to_string(), "A".to_string()]).message(),
            "type alias cycle: A -> B -> A"
        );
    }

    #[test]
    fn func_and_std_messages_match_canonical_wording() {
        assert_eq!(
            func_export_unknown("F").message(),
            "EXPORT `F` matches no defined script function or known host function"
        );
        assert!(
            func_placeholder_unknown("M", "F", &["M::F".to_string()])
                .message()
                .contains("`M::F`")
        );
        assert_eq!(func_unknown("F").message(), "unknown function `F`");
        assert_eq!(
            func_arg_arity_exact("F", 1, 0).key(),
            KEY_DSL_FUNC_ARG_ARITY_EXACT
        );
        assert_eq!(
            func_arg_arity_exact("F", 1, 0).message(),
            "F() expects 1 argument(s), got 0"
        );
        assert_eq!(
            func_arg_arity_range("F", 1, 2, 3).key(),
            KEY_DSL_FUNC_ARG_ARITY_RANGE
        );
        assert_eq!(
            func_arg_arity_range("F", 1, 2, 3).message(),
            "F() expects 1 to 2 argument(s), got 3"
        );
        assert_eq!(
            func_arg_must_be_string("F", "p").key(),
            KEY_DSL_FUNC_ARG_MUST_BE_STRING
        );
        assert_eq!(
            func_arg_must_be_string("F", "p").message(),
            "F() argument `$p` must be a STRING"
        );
        assert_eq!(
            func_arg_must_be_one_of("F", "p", &["a", "b"], "c").key(),
            KEY_DSL_FUNC_ARG_MUST_BE_ONE_OF
        );
        assert_eq!(
            func_arg_must_be_one_of("F", "p", &["a", "b"], "c").message(),
            "F() argument `$p` must be one of: a, b, got \"c\""
        );
        assert_eq!(
            func_arg_must_be_finite("F", "p", f64::INFINITY).key(),
            KEY_DSL_FUNC_ARG_MUST_BE_FINITE
        );
        assert_eq!(
            func_arg_must_be_finite("F", "p", f64::INFINITY).message(),
            "F() argument `$p` must be finite, found FLOAT (inf)"
        );
        assert_eq!(
            func_arg_must_be_bool("F", "p", "x").key(),
            KEY_DSL_FUNC_ARG_MUST_BE_BOOL
        );
        assert_eq!(
            func_arg_must_be_bool("F", "p", "x").message(),
            "F() argument `$p` must be a Bool, found \"x\""
        );
        assert_eq!(
            func_arg_must_be_bool_or_string("F", "p", &crate::Value::string("x".to_string())).key(),
            KEY_DSL_FUNC_ARG_MUST_BE_BOOL_OR_STRING
        );
        assert_eq!(
            func_arg_must_be_bool_or_string("F", "p", &crate::Value::string("x".to_string()))
                .message(),
            "F() argument `$p` must be a Bool or String, found STRING(\"x\")"
        );
        assert_eq!(
            func_arg_must_be_pipe("F", "p", "STRING").key(),
            KEY_DSL_FUNC_ARG_MUST_BE_PIPE
        );
        assert_eq!(
            func_arg_must_be_pipe("F", "p", "STRING").message(),
            "F() argument `$p` must be a PIPE, got STRING"
        );
        assert_eq!(
            func_arg_must_be_semaphore("F", "p", "STRING").key(),
            KEY_DSL_FUNC_ARG_MUST_BE_SEMAPHORE
        );
        assert_eq!(
            func_arg_must_be_semaphore("F", "p", "STRING").message(),
            "F() argument `$p` must be a SEMAPHORE, got STRING"
        );
        assert_eq!(
            func_arg_must_be_handle("F", "p", "STRING").key(),
            KEY_DSL_FUNC_ARG_MUST_BE_HANDLE
        );
        assert_eq!(
            func_arg_must_be_handle("F", "p", "STRING").message(),
            "F() argument `$p` must be a HANDLE, got STRING"
        );
        assert_eq!(
            func_arg_expects_custom("F", "p", "T", "STRING").key(),
            KEY_DSL_FUNC_ARG_EXPECTS_CUSTOM
        );
        assert_eq!(
            func_arg_expects_custom("F", "p", "T", "STRING").message(),
            "F() argument `$p` expects a T value, got STRING"
        );
        assert_eq!(eval_call_unknown("F", "").message(), "unknown function `F`");
        assert_eq!(
            eval_call_unknown("F", " (did you mean `X`?)").message(),
            "unknown function `F` (did you mean `X`?)"
        );
        assert_eq!(
            eval_call_unknown_rpn("F", "").message(),
            "unknown function F"
        );
        assert_eq!(
            eval_call_failed("F", &reason_sample("boom")).message(),
            "function `F` failed"
        );
        assert_eq!(
            eval_call_recursion_limit("BOOM").message(),
            "recursion depth limit exceeded in FUNC BOOM"
        );
        assert_eq!(
            eval_call_arity_exact("F", 1, 0).message(),
            "F() expects 1 argument(s), got 0"
        );
        assert_eq!(
            eval_call_arity_range("F", 1, 2, 3).message(),
            "F() expects 1 to 2 argument(s), got 3"
        );
        assert_eq!(
            eval_call_missing_param("p", "F").message(),
            "internal error: missing non-optional param `$p` in F()"
        );
        assert_eq!(
            eval_call_zero_value_failed("F", "p", eval_remove_missing("x")).message(),
            "function `F` optional param `$p` has no zero value"
        );
        assert_eq!(
            func_param_type("F", std_unknown_type("T")).message(),
            "function `F`"
        );
        assert_eq!(
            func_optional_param("F", "p", func_zero_value_missing("INT")).message(),
            "function `F` optional param `$p`"
        );
        assert_eq!(
            format!(
                "{:#}",
                anyhow::Error::new(func_param_type("F", std_unknown_type("T")))
            ),
            "function `F`: unknown type `T`"
        );
        assert_eq!(
            eval_call_flow_crosses_func(3, "BREAK", "F").message(),
            "step 3: BREAK cannot cross function boundary (in F())"
        );
        assert_eq!(
            eval_for_needs_key_value().message(),
            "FOR loop over Map requires key and value bindings: FOR $k: STRING, $v: TYPE IN $map"
        );
        assert_eq!(
            eval_for_map_key_type("INT").message(),
            "FOR loop over MAP requires a STRING key variable, got INT"
        );
        assert_eq!(
            eval_for_needs_list_or_map(&crate::Value::string("x".to_string())).message(),
            "FOR loop requires a List or Map iterable, found STRING(\"x\")"
        );
        assert_eq!(
            func_param_values_without_type("p", "F").message(),
            "param 'p' of 'F' declares values without a type"
        );
        assert_eq!(
            func_optional_before_required("p", "F").message(),
            "param 'p' of 'F' is optional before a required param"
        );
        assert_eq!(
            func_optional_without_map("p", "F").message(),
            "param 'p' of 'F' is optional without a MAP type"
        );
        assert_eq!(std_unknown_type("T").message(), "unknown type `T`");
        assert_eq!(
            std_parse_args_arity(2).message(),
            "PARSE_ARGS() expects 1 argument, got 2"
        );
        assert_eq!(
            std_parse_args_needs_value("f").message(),
            "PARSE_ARGS flag --f needs a value: use --f=<value>"
        );
        assert_eq!(
            std_parse_args_duplicate_flag("f", Some("g")).message(),
            "PARSE_ARGS duplicate flag --f/--g"
        );
        assert_eq!(
            std_parse_args_missing_flag("f", None).message(),
            "PARSE_ARGS missing required flag --f"
        );
        assert_eq!(
            std_parse_args_arg_shape(&reason_sample(
                "PARSE_FLAGS() argument `$args`: expected LIST<STRING>, got INT"
            ))
            .message(),
            "PARSE_FLAGS() argument `$args`: expected LIST<STRING>, got INT"
        );
        assert_eq!(
            std_int_non_integer_float(1.5).message(),
            "INT() requires an integer value, found FLOAT (1.5)"
        );
        assert_eq!(
            std_int_bad_string("x").message(),
            "INT() requires an integer string, found \"x\""
        );
        assert_eq!(
            std_int_bad_type(&crate::Value::string("x".to_string())).message(),
            "INT() requires an Int, Float, Bool, or String, found STRING(\"x\")"
        );
        assert_eq!(
            std_float_non_finite_float(f64::INFINITY).message(),
            "FLOAT() requires a finite value, found FLOAT (inf)"
        );
        assert_eq!(
            std_float_bad_string("x").message(),
            "FLOAT() requires a numeric string, found \"x\""
        );
        assert_eq!(
            std_float_non_finite_string("inf").message(),
            "FLOAT() requires a finite value, found \"inf\""
        );
        assert_eq!(
            std_float_bad_type(&crate::Value::string("x".to_string())).message(),
            "FLOAT() requires an Int, Float, or String, found STRING(\"x\")"
        );
        assert_eq!(
            eval_math_stack_underflow().message(),
            "compiled math stack underflow"
        );
        assert_eq!(
            eval_math_stack_len(2).message(),
            "compiled math left 2 values on the stack"
        );
        assert_eq!(
            eval_arith_overflow_div_zero().message(),
            "arithmetic error: integer overflow or division by zero"
        );
        assert_eq!(
            eval_arith_needs_numeric(
                &crate::Value::string("x".to_string()),
                &crate::Value::string("y".to_string()),
            )
            .message(),
            "Type Error: arithmetic requires Int or Float, found STRING(\"x\") and STRING(\"y\")"
        );
        assert_eq!(
            eval_float_div_zero().message(),
            "arithmetic error: float division by zero"
        );
        assert_eq!(
            eval_non_finite_result().message(),
            "arithmetic error: non-finite float result"
        );
        assert_eq!(
            eval_neg_overflow().message(),
            "arithmetic error: integer overflow"
        );
        assert_eq!(
            eval_neg_needs_numeric(&crate::Value::string("x".to_string())).message(),
            "Type Error: unary '-' requires Int or Float, found STRING(\"x\")"
        );
        assert_eq!(
            eval_condition_needs_bool(&crate::Value::string("x".to_string())).message(),
            "Type Error: condition must be a Bool, found STRING(\"x\")"
        );
        assert_eq!(
            eval_expected_int("12x").message(),
            "expected int, got \"12x\""
        );
        assert_eq!(
            eval_int_arg_resolve(&reason_sample("undefined variable `$x`")).message(),
            "undefined variable `$x`"
        );
        assert_eq!(
            eval_dispatch_failed(&reason_sample("boom")).message(),
            "boom"
        );
        assert_eq!(
            eval_pipe_assertion_read_failed(&reason_sample("boom")).message(),
            "step pipe assertion cannot read pipe: boom"
        );
        assert_eq!(
            eval_with_io_unexpanded().message(),
            "WITH_IO block should have been expanded during parsing"
        );
        assert_eq!(
            eval_with_io_geometry_needs_tty().message(),
            "WITH_IO [rows]/[cols] need [tty] on the same step: geometry without a terminal has nothing to size"
        );
        assert_eq!(
            eval_with_io_tty_no_stderr().message(),
            "WITH_IO [tty] cannot bind stderr: the pty master carries stdout and stderr interleaved, so the two streams cannot demultiplex"
        );
        assert_eq!(
            eval_with_io_tty_needs_run().message(),
            "WITH_IO [tty] only wraps a RUN step: the pty master is one interleaved child stream, so terminal-unaware commands cannot run under it"
        );
        assert_eq!(
            eval_with_io_duplicate_stream("stdin").message(),
            "WITH_IO declared stdin more than once"
        );
        assert_eq!(
            eval_pipe_handle_mismatch("STRING", &crate::Value::string("x".to_string())).message(),
            "TypeMismatch: expected PIPE, got STRING (STRING(\"x\"))"
        );
        assert_eq!(eval_async_cancelled().message(), "ASYNC task cancelled");
        assert_eq!(
            eval_flow_crosses_remote(3, "BREAK").message(),
            "step 3: BREAK cannot cross a REMOTE boundary"
        );
        assert_eq!(
            eval_stdin_lock_failed("READ").message(),
            "failed to lock stdin for READ"
        );
        assert_eq!(
            eval_stdin_read_failed(None, &std::io::Error::other("boom")).message(),
            "failed to read from stdin: boom"
        );
        assert_eq!(
            eval_stdin_read_failed(Some("WRITE"), &std::io::Error::other("boom")).message(),
            "failed to read from stdin for WRITE: boom"
        );
        assert_eq!(
            eval_assert_stdin_overflow("ASSERT_EQ").message(),
            "ASSERT_EQ stdin exceeded the 8 MiB exact buffer; assert via pipe targets or harness expect.stdout"
        );
        assert_eq!(
            eval_assert_stdout_overflow("ASSERT_EQ").message(),
            "ASSERT_EQ stdout overflowed the 8 MiB exact buffer; assert via pipe targets or harness expect.stdout"
        );
        assert_eq!(
            eval_assert_no_exact_capture("ASSERT_EQ").message(),
            "ASSERT_EQ stdout has no exact capture registered"
        );
        assert_eq!(
            eval_assert_hash_mismatch("ASSERT_EQ", "a", "b").message(),
            "ASSERT_EQ --hash mismatch: expected a, computed b"
        );
        assert_eq!(
            eval_assert_hash_match("ASSERT_NE", "a").message(),
            "ASSERT_NE --hash match: content matches a"
        );
        assert_eq!(
            eval_assert_stream_mismatch("ASSERT_EQ", None, "a").message(),
            "ASSERT_EQ stream mismatch\nexpected: None\nactual:   \"a\""
        );
        assert_eq!(
            eval_assert_stream_mismatch_text("ASSERT_EQ", "a", "b").message(),
            "ASSERT_EQ stream mismatch\nexpected: \"a\"\nactual:   \"b\""
        );
        assert_eq!(
            eval_assert_stream_unexpected_equal("ASSERT_NE", "a").message(),
            "ASSERT_NE stream unexpectedly equal: \"a\""
        );
        assert_eq!(
            eval_assert_stderr_unsupported("ASSERT_EQ").message(),
            "ASSERT_EQ over stderr is not supported; use ASSERT_CONTAINS stderr ..."
        );
        assert_eq!(
            eval_assert_requires_expected("ASSERT_EQ").message(),
            "ASSERT_EQ requires an expected value"
        );
        assert_eq!(
            eval_assert_pipe_mismatch_text("ASSERT_EQ", "a", "b").message(),
            "ASSERT_EQ pipe mismatch\nexpected: \"a\"\nactual:   \"b\""
        );
        assert_eq!(
            eval_assert_pipe_unexpected_equal("ASSERT_NE", "a").message(),
            "ASSERT_NE pipe unexpectedly equal: \"a\""
        );
        assert_eq!(
            eval_assert_contains_str_mismatch("ASSERT_CONTAINS", "n", "h").message(),
            "ASSERT_CONTAINS did not contain 'n'; actual: \"h\""
        );
        assert_eq!(
            eval_assert_contains_missing("ASSERT_CONTAINS", "n").message(),
            "ASSERT_CONTAINS did not contain 'n'"
        );
        assert_eq!(
            eval_assert_contains_emitted_mismatch("ASSERT_CONTAINS", "n", "e  ").message(),
            "ASSERT_CONTAINS did not contain 'n'; emitted:\ne"
        );
        assert_eq!(
            eval_assert_contains_pipe_mismatch("ASSERT_CONTAINS", "n", "h").message(),
            "ASSERT_CONTAINS did not contain 'n'; pipe held \"h\""
        );
        assert_eq!(eval_break_outside_loop().message(), "BREAK outside loop");
        assert_eq!(
            eval_continue_outside_loop().message(),
            "CONTINUE outside loop"
        );
        assert_eq!(
            eval_capture_flow_outside_loop(1, "BREAK").message(),
            "step 1: BREAK outside loop (cannot be captured)"
        );
        assert_eq!(
            eval_capture_return_outside_function(1).message(),
            "step 1: RETURN outside function (cannot be captured)"
        );
        assert_eq!(
            eval_block_flow_crosses_block(1, "BREAK").message(),
            "step 1: BREAK cannot cross block boundary"
        );
        assert_eq!(
            eval_async_flow_crosses_async(1, "RETURN").message(),
            "step 1: RETURN cannot cross ASYNC boundary"
        );
        assert_eq!(
            eval_capture_with_io_stdout("LET").message(),
            "LET capture cannot use WITH_IO [stdout=$var]; the capture binds the RETURN value"
        );
        assert_eq!(
            eval_capture_not_utf8("LET", "a", eval_remove_missing("x")).message(),
            "LET $a capture is not valid UTF-8"
        );
        assert_eq!(
            eval_with_io_tty_live_pipe("stdin").message(),
            "WITH_IO [tty] stdin cannot arrive on a live OS pipe; bind a script pipe with stdin=$var"
        );
        assert_eq!(
            eval_with_io_tty_live_pipe("stdout").message(),
            "WITH_IO [tty] stdout cannot arrive on a live OS pipe; bind a script pipe with stdout=$var"
        );
        assert_eq!(
            eval_write_live_pipe("stdout").message(),
            "cannot write DSL output to a live OS pipe"
        );
        assert_eq!(
            eval_write_live_pipe("stderr").message(),
            "cannot write DSL output to a live OS pipe"
        );
        assert_eq!(
            eval_async_entry_unavailable().message(),
            "ASYNC task entry unavailable"
        );
        assert_eq!(
            eval_task_var_undefined("t").message(),
            "variable '$t' is not defined"
        );
        assert_eq!(
            eval_task_not_handle("t").message(),
            "variable '$t' is not a task handle"
        );
        assert_eq!(
            eval_task_not_found("$t").message(),
            "task handle for '$t' was not found or has already been awaited"
        );
        assert_eq!(
            eval_await_cancelled("t").message(),
            "AWAIT task '$t' was cancelled"
        );
        assert_eq!(
            eval_await_member_not_handle("$w[0]", "INT").message(),
            "AWAIT '$w[0]' is not a task handle, got INT"
        );
        assert_eq!(
            eval_await_timeout("t").message(),
            "AWAIT task '$t' interrupted by TIMEOUT"
        );
        assert!(
            eval_await_exit_status("t", &exit_status_sample())
                .message()
                .starts_with("AWAIT task '$t' failed with status ")
        );
        assert_eq!(
            eval_await_fell_off("LET", "o", "t").message(),
            "LET $o = AWAIT $t fell off the end without RETURN: the task body can return a value on some path but this run produced none"
        );
        assert_eq!(
            eval_cancel_gone("t").message(),
            "CANCEL: task '$t' has already been awaited or does not exist"
        );
        assert_eq!(
            eval_cancel_already("t").message(),
            "CANCEL: task '$t' was already cancelled"
        );
        assert_eq!(
            eval_timeout_deadline("1s").message(),
            "TIMEOUT after 1s — deadline exceeded"
        );
        assert_eq!(eval_inside_isolated().message(), "inside ISOLATED block");
        assert_eq!(
            eval_isolated_outside_allowlist().message(),
            "isolated allowlist outside ISOLATED"
        );
        assert_eq!(
            eval_placeholder_miss_text("placeholder miss").message(),
            "placeholder miss"
        );
        assert_eq!(
            eval_remote_copy_outside_guest().message(),
            "COPY --from-host and --to-host execute only inside a remote guest session"
        );
        assert_eq!(
            eval_remote_rewind_failed(&std::io::Error::other("boom")).message(),
            "transfer stage rewind failed: boom"
        );
        assert_eq!(
            eval_remote_push_file_read_failed(&std::io::Error::other("boom")).message(),
            "REMOTE push file read failed: boom"
        );
        assert_eq!(
            eval_remote_push_file_write_failed(&std::io::Error::other("boom")).message(),
            "REMOTE push file write failed: boom"
        );
        assert_eq!(
            eval_remote_unknown_var("t", "v").message(),
            "REMOTE 't' uses unknown variable $v"
        );
        assert_eq!(
            eval_remote_unrenderable_var("v", "HANDLE", "t").message(),
            "cannot pass $v: HANDLE into REMOTE 't' (pass bytes via WITH_IO, files via the workspace)"
        );
        assert_eq!(
            eval_remote_unknown_env("t", "N").message(),
            "REMOTE 't' uses unknown env N"
        );
        assert_eq!(
            eval_remote_fetch_missing("a/b", None).message(),
            "REMOTE fetch source missing: a/b"
        );
        assert_eq!(
            eval_remote_fetch_missing("a/b", Some(&reason_sample("gone"))).message(),
            "REMOTE fetch source missing: a/b (gone)"
        );
        assert_eq!(
            eval_remote_fetch_entry_cap("a/b", 100_000).message(),
            "REMOTE fetch hit the 100000 entry cap: a/b names too many paths"
        );
        assert_eq!(
            eval_remote_fetch_no_file_name("a/b").message(),
            "REMOTE fetch source has no file name: a/b"
        );
        assert_eq!(
            eval_remote_no_session("t").message(),
            "REMOTE 't' has no registered session (bind it with --remote t=\"<command>\")"
        );
        assert_eq!(
            eval_remote_exit_status("t", 3).message(),
            "REMOTE 't' exited with code 3"
        );
        assert_eq!(
            eval_remote_transport_failed("t").message(),
            "REMOTE 't' transport failed"
        );
        assert_eq!(
            eval_remote_push_destination_escapes("a", &reason_sample("gone")).message(),
            "REMOTE push symlink destination \"a\" escapes the workspace: gone"
        );
        assert_eq!(
            eval_remote_push_target_outside("a", &reason_sample("gone")).message(),
            "REMOTE push symlink \"a\" points outside the workspace: gone"
        );
        assert_eq!(
            eval_remote_push_symlink_over_dir("a").message(),
            "REMOTE sync-back cannot replace directory \"a\" with a symlink"
        );
        assert_eq!(
            eval_run_cancelled("echo hi").message(),
            "RUN echo hi interrupted by cancellation"
        );
        assert_eq!(
            eval_run_argv_cancelled(&["echo".to_string()]).message(),
            "RUN [\"echo\"] interrupted by cancellation"
        );
        assert_eq!(
            eval_run_unexpected_capture("echo hi").message(),
            "RUN echo hi unexpectedly captured output"
        );
        assert_eq!(
            eval_run_needs_program("[]").message(),
            "RUN [] needs at least a program"
        );
        assert_eq!(
            eval_run_pty_exit_status("echo hi", 1).message(),
            "RUN echo hi exited with status 1"
        );
        assert_eq!(
            eval_run_exec_requires_arg().message(),
            "RUN exec form requires at least one argument"
        );
        assert!(
            eval_pipe_not_utf8("ASSERT", &String::from_utf8(vec![0xff]).unwrap_err())
                .message()
                .starts_with("ASSERT pipe content is not UTF-8: ")
        );
        assert!(
            eval_run_spawn_failed("echo hi", &reason_sample("boom"))
                .message()
                .starts_with("RUN echo hi: ")
        );
        assert!(
            eval_run_argv_spawn_failed(&["echo".to_string()], &reason_sample("boom"))
                .message()
                .starts_with("RUN [\"echo\"]: ")
        );
        assert_eq!(
            eval_run_exec_pipe_arg().message(),
            "cannot pass PIPE as a command argument: pipes carry streams between steps, not text. Capture the producing step's output with LET $var: STRING = ... instead."
        );
        assert_eq!(
            eval_run_exec_semaphore_arg().message(),
            "cannot pass SEMAPHORE as a command argument: semaphores coordinate task access between steps, not text."
        );
        assert_eq!(
            eval_run_exec_permit_arg().message(),
            "cannot pass PERMIT as a command argument: permits grant scoped task access, not text."
        );
        assert_eq!(
            eval_run_exec_element_needs_string("map").message(),
            "RUN exec form element must be a string, got map"
        );
        assert_eq!(
            eval_run_exec_element_needs_string("task handle task#7").message(),
            "RUN exec form element must be a string, got task handle task#7"
        );
        assert_eq!(
            eval_sleep_cancelled().message(),
            "SLEEP interrupted by cancellation"
        );
        assert!(
            eval_copy_failed("a", "b", &reason_sample("boom"))
                .message()
                .starts_with("COPY a b: ")
        );
        assert!(
            eval_copy_git_failed("r", "a", "b", &reason_sample("boom"))
                .message()
                .starts_with("COPY_GIT r a b: ")
        );
        assert_eq!(
            eval_copy_no_file_name("/x").message(),
            "COPY source has no file name: /x"
        );
        assert!(
            eval_copy_destination_escapes("/x", &reason_sample("boom"))
                .message()
                .starts_with("COPY destination escapes root: /x: ")
        );
        assert_eq!(
            eval_symlink_failed("a", "b", &reason_sample("boom")).message(),
            "SYMLINK a b"
        );
        assert_eq!(
            eval_symlink_no_file_name("a").message(),
            "SYMLINK source has no file name: a"
        );
        assert_eq!(
            eval_archive_failed("a", "b", &reason_sample("boom")).message(),
            "ARCHIVE a b"
        );
        assert_eq!(
            eval_archive_no_file_name("a", "b", "d").message(),
            "ARCHIVE a b: source has no file name: d"
        );
        assert_eq!(
            eval_archive_refuses_symlink_source("a", "b").message(),
            "ARCHIVE a b: refuses to pack symlink source \"a\""
        );
        assert_eq!(
            eval_archive_refuses_symlink("a", "b", "c").message(),
            "ARCHIVE a b: refuses to pack symlink \"c\""
        );
        assert_eq!(
            eval_archive_destination_is_source("a", "a").message(),
            "ARCHIVE a a: destination \"a\" cannot be the source itself"
        );
        assert_eq!(
            eval_archive_destination_inside_tree("a", "a/b").message(),
            "ARCHIVE a a/b: destination \"a/b\" cannot overwrite inside the packed tree"
        );
        assert_eq!(
            eval_unarchive_failed("a", "b", &reason_sample("boom")).message(),
            "UNARCHIVE a b"
        );
        assert_eq!(
            eval_unarchive_member_failed("a", "b", &reason_sample("boom")).message(),
            "UNARCHIVE a b: member"
        );
        assert_eq!(
            eval_unarchive_bad_max_bytes(
                "a",
                "b",
                "r",
                oxdock_parser::diagnostics::invalid_byte_count("r")
            )
            .message(),
            "UNARCHIVE a b: --max-bytes \"r\""
        );
        assert_eq!(
            format!(
                "{:#}",
                anyhow::Error::new(eval_unarchive_bad_max_bytes(
                    "a",
                    "b",
                    "r",
                    oxdock_parser::diagnostics::invalid_byte_count("r")
                ))
            ),
            "UNARCHIVE a b: --max-bytes \"r\": invalid byte count: r"
        );
        assert_eq!(
            eval_unarchive_expansion_cap("a", "b", 8, "p").message(),
            "UNARCHIVE a b: member: archive exceeds the 8-byte expansion cap at \"p\""
        );
        assert_eq!(
            eval_unarchive_refuses_symlink("a", "b", "p", "t").message(),
            "UNARCHIVE a b: member: refuses symlink member \"p\" -> \"t\""
        );
        assert_eq!(
            eval_unarchive_restore_mode_failed("a", "b", &reason_sample("boom")).message(),
            "UNARCHIVE a b: restoring mode"
        );
        assert_eq!(
            eval_workdir_failed("sub", &reason_sample("boom")).message(),
            "WORKDIR sub"
        );
        assert_eq!(
            eval_mkdir_resolve_failed("d", &reason_sample("boom")).message(),
            "MKDIR d"
        );
        assert_eq!(
            eval_mkdir_create_failed("/x", &reason_sample("boom")).message(),
            "failed to create dir /x"
        );
        assert_eq!(
            eval_set_executable_failed("bin", &reason_sample("boom")).message(),
            "SET_EXECUTABLE bin"
        );
        assert_eq!(
            eval_ls_resolve_failed(Some("dir"), &reason_sample("boom")).message(),
            "LS dir"
        );
        assert_eq!(
            eval_ls_resolve_failed(None, &reason_sample("boom")).message(),
            "LS"
        );
        assert_eq!(
            eval_ls_read_failed("/x", &reason_sample("boom")).message(),
            "LS /x"
        );
        assert_eq!(
            eval_read_resolve_failed("f", &reason_sample("boom")).message(),
            "READ f"
        );
        assert_eq!(
            eval_read_open_failed("/x", &reason_sample("boom")).message(),
            "failed to open /x"
        );
        assert_eq!(
            eval_read_file_failed(&std::io::Error::other("boom")).message(),
            "failed to read from file"
        );
        assert_eq!(
            eval_read_write_failed(&std::io::Error::other("boom")).message(),
            "failed to write to output"
        );
        assert_eq!(
            eval_read_needs_stdin().message(),
            "READ requires stdin (use WITH_IO [stdin=...] READ)"
        );
        assert_eq!(
            eval_read_line_needs_stdin().message(),
            "READ_LINE requires stdin (use WITH_IO [stdin=...] READ_LINE $var)"
        );
        assert_eq!(
            eval_read_line_not_utf8(&String::from_utf8(vec![0xff]).unwrap_err()).message(),
            "READ_LINE received non-UTF8 bytes"
        );
        assert_eq!(
            eval_write_resolve_failed("f", &reason_sample("boom")).message(),
            "WRITE f"
        );
        assert_eq!(
            eval_ensure_parent_failed("/x", &reason_sample("boom")).message(),
            "failed to create parent for /x"
        );
        assert_eq!(
            eval_write_file_failed("/x", &reason_sample("boom")).message(),
            "failed to write /x"
        );
        assert_eq!(
            eval_write_needs_stdin("f").message(),
            "WRITE f requires stdin (use WITH_IO [stdin=...] WRITE)"
        );
        assert_eq!(
            eval_write_open_failed("/x", &reason_sample("boom")).message(),
            "failed to open /x for writing"
        );
        assert_eq!(
            eval_write_stream_failed("/x", &reason_sample("boom")).message(),
            "failed to write to /x"
        );
        assert_eq!(
            eval_append_resolve_failed("f", &reason_sample("boom")).message(),
            "APPEND f"
        );
        assert_eq!(
            eval_append_failed("/x", &reason_sample("boom")).message(),
            "failed to append to /x"
        );
        assert_eq!(
            eval_append_needs_stdin("f").message(),
            "APPEND f requires stdin (use WITH_IO [stdin=...] APPEND)"
        );
        assert_eq!(
            eval_append_open_failed("/x", &reason_sample("boom")).message(),
            "failed to open /x for appending"
        );
        assert_eq!(
            eval_append_line_resolve_failed("f", &reason_sample("boom")).message(),
            "APPEND_LINE f"
        );
        assert_eq!(
            eval_remove_failed("f", &reason_sample("boom")).message(),
            "REMOVE f"
        );
        assert_eq!(
            eval_remove_protected("f").message(),
            "REMOVE f: cannot remove working directory or workspace root"
        );
        assert_eq!(
            eval_remove_missing("f").message(),
            "REMOVE f: no such file or directory"
        );
        assert_eq!(
            eval_remove_link_changed("f").message(),
            "REMOVE f: link changed during removal"
        );
        assert_eq!(
            eval_remove_not_empty_failed("f", &reason_sample("boom")).message(),
            "REMOVE f: directory not empty (use --recursive)"
        );
        assert_eq!(
            eval_expand_resolve_failed("f", &reason_sample("boom")).message(),
            "EXPAND f"
        );
        assert_eq!(
            eval_expand_read_failed("/x", &reason_sample("boom")).message(),
            "failed to read /x"
        );
        assert_eq!(
            eval_expand_write_failed(&std::io::Error::other("boom")).message(),
            "failed to write output"
        );
        assert_eq!(
            eval_stream_write_failed(&std::io::Error::other("boom")).message(),
            "boom"
        );
        assert_eq!(
            eval_expand_needs_stdin().message(),
            "EXPAND requires stdin when no file path is given (use WITH_IO [stdin=...] EXPAND)"
        );
        assert_eq!(
            eval_install_failed("a", "b", &reason_sample("boom")).message(),
            "INSTALL a b"
        );
        assert_eq!(
            eval_prompt_no_answer("hi").message(),
            "PROMPT hi: non-TTY stdin has no answer and no default"
        );
        assert_eq!(
            eval_prompt_write_failed("hi", &std::io::Error::other("boom")).message(),
            "PROMPT hi: failed to write prompt"
        );
        assert_eq!(
            eval_prompt_flush_failed("hi", &std::io::Error::other("boom")).message(),
            "PROMPT hi: failed to flush prompt"
        );
        assert_eq!(
            eval_prompt_read_failed("hi", &std::io::Error::other("boom")).message(),
            "PROMPT hi: failed reading stdin"
        );
        assert_eq!(
            eval_prompt_eof("hi").message(),
            "PROMPT hi: EOF on stdin before any input"
        );
        assert_eq!(
            eval_prompt_bind_failed("v", eval_remove_missing("x")).message(),
            "PROMPT $v"
        );
        assert_eq!(
            eval_list_append_failed("v", eval_remove_missing("x")).message(),
            "LIST_APPEND $v"
        );
        assert!(
            eval_run_exit_status("echo hi", &exit_status_sample())
                .message()
                .starts_with("RUN echo hi exited with status ")
        );
        assert!(
            eval_run_argv_exit_status(&["echo".to_string()], &exit_status_sample())
                .message()
                .starts_with("RUN [\"echo\"] exited with status ")
        );
        assert!(
            eval_async_exit_status(None, &exit_status_sample())
                .message()
                .starts_with("ASYNC process exited with status ")
        );
        assert!(
            eval_async_exit_status(Some(7), &exit_status_sample())
                .message()
                .starts_with("named ASYNC task 7 exited with status ")
        );
        assert_eq!(
            eval_arg_expr_needs_step_ctx(&Expr::Env("X".to_string())).message(),
            "Arg::Expr cannot be resolved without StepCtx: Env(\"X\")"
        );
        assert_eq!(
            eval_arg_expand_failed(eval_template_placeholder_miss("undefined variable `$x`"))
                .message(),
            "undefined variable `$x`"
        );
        assert_eq!(
            coerce_type_mismatch(
                "coercion",
                &TypeTag::Int,
                &crate::Value::string("x".to_string()),
            )
            .message(),
            "coercion: TypeMismatch: expected INT, got STRING"
        );
        assert_eq!(
            coerce_string_to_pipe("x").message(),
            "TypeMismatch: expected PIPE, got STRING (\"x\"); declare LET $x: PIPE and pass $x"
        );
        assert_eq!(
            coerce_pipe_to_string().message(),
            "coercion: TypeMismatch: expected STRING, got PIPE: pipes carry streams between steps, not text. Capture the producing step's output with LET $var: STRING = ... instead."
        );
        assert_eq!(coerce_check_failed(&reason_sample("x")).message(), "x");
        assert_eq!(eval_host_return_failed(&reason_sample("x")).message(), "x");
        assert_eq!(
            eval_scope_underflow().message(),
            "scope stack underflow during pop"
        );
        assert_eq!(
            eval_redeclare_var("x").message(),
            "redeclaration error: $x already declared in this scope; use $x = ... to mutate"
        );
        assert_eq!(
            eval_redeclare_const("x").message(),
            "redeclaration error: x already declared in this scope; CONST bindings are immutable and cannot redeclare it"
        );
        assert_eq!(
            eval_no_var_scope().message(),
            "no variable scope for declaration"
        );
        assert_eq!(
            eval_const_mutation("$x").message(),
            "cannot mutate CONST $x: CONST bindings are deeply immutable"
        );
        assert_eq!(
            eval_undeclared_declare("x", "TYPE").message(),
            "undeclared variable $x: declare it first with LET $x: TYPE = ..."
        );
        assert_eq!(eval_undeclared("x").message(), "undeclared variable $x");
        assert_eq!(
            eval_list_not_list("x", "STRING").message(),
            "LIST_APPEND $x: variable is STRING, not LIST"
        );
        assert_eq!(
            eval_list_value_not_list("x").message(),
            "LIST_APPEND $x: variable is not a LIST value"
        );
        assert_eq!(eval_list_element_failed(&reason_sample("x")).message(), "x");
        assert_eq!(
            eval_scratch_materialize_failed(&reason_sample("x")).message(),
            "x"
        );
        assert_eq!(
            eval_task_cap_exceeded(64).message(),
            "concurrency limit exceeded: maximum of 64 running background tasks allowed"
        );
        assert_eq!(
            eval_const_arg_bare_sigil("foo").message(),
            "bare `foo` never reads a binding here; use `$foo`"
        );
        assert_eq!(
            eval_template_missing_key("foo", false).message(),
            "undefined script variable: 'foo'; did you mean '$foo'?"
        );
        assert_eq!(
            eval_template_missing_key("foo", true).message(),
            "undefined script variable: 'foo'; did you mean 'env:foo' (environment variable)?"
        );
        assert_eq!(
            eval_template_empty_placeholder().message(),
            "empty template placeholder"
        );
        assert_eq!(
            eval_template_invalid_key("foo").message(),
            "invalid placeholder key: '$foo'"
        );
        assert_eq!(
            eval_template_empty_env().message(),
            "undefined environment variable: ''"
        );
        assert_eq!(
            eval_template_bare_sigil("foo").message(),
            "bare `foo` never reads a binding here; use `$foo`"
        );
        assert_eq!(
            eval_template_placeholder_miss("unknown placeholder function `M::F`").message(),
            "unknown placeholder function `M::F`"
        );
        assert_eq!(
            std_pipe_read_failed("TEXT_REPLACE", &reason_sample("denied")).message(),
            "TEXT_REPLACE cannot read PIPE input: denied"
        );
        assert_eq!(
            std_pipe_create_failed("TEXT_REPLACE", &reason_sample("denied")).message(),
            "TEXT_REPLACE cannot create PIPE output: denied"
        );
        assert_eq!(
            std_pipe_spawn_failed("TEXT_REPLACE", &std::io::Error::other("denied"),).message(),
            "TEXT_REPLACE cannot spawn pump thread: denied"
        );
        assert_eq!(
            std_pipe_reader_lock_poisoned("TEXT_REPLACE").message(),
            "TEXT_REPLACE pipe reader lock poisoned"
        );
        assert_eq!(
            std_pipe_writer_lock_poisoned("TEXT_REPLACE").message(),
            "TEXT_REPLACE pipe writer lock poisoned"
        );
        assert_eq!(
            std_pump_not_utf8().message(),
            "text pump input is not valid UTF-8"
        );
        assert_eq!(
            std_pump_writer_lock_poisoned().message(),
            "text pump writer lock poisoned"
        );
        assert_eq!(
            std_pump_write_failed(&std::io::Error::other("denied")).message(),
            "text pump write failed: denied"
        );
        assert_eq!(
            std_pump_spill_drain_failed(&std::io::Error::other("denied")).message(),
            "text pump spill drain failed: denied"
        );
        assert_eq!(
            std_pump_spill_failed(&std::io::Error::other("denied")).message(),
            "text pump spill failed: denied"
        );
        assert_eq!(
            std_pump_downstream_closed().message(),
            "text pump downstream closed its read end"
        );
        assert_eq!(
            std_pipe_handle_spent().message(),
            "OS pipe handle has already been consumed by another binding; declare a fresh LET $x: PIPE for a new session"
        );
        assert_eq!(
            std_pipe_needs_pipe("TEXT_REPLACE", "STRING").message(),
            "host TEXT_REPLACE needs a PIPE value, got STRING"
        );
        assert_eq!(
            std_pipe_close_needs_script().message(),
            "host close_pipe needs a script-materialized pipe (unbound and OS handles cannot be force-closed)"
        );
        assert_eq!(
            std_assert_lock_poisoned("TEXT_REPLACE").message(),
            "TEXT_REPLACE poisoned"
        );
        assert_eq!(
            std_pipe_chunk_read_failed("TEXT_REPLACE", &std::io::Error::other("denied"),).message(),
            "TEXT_REPLACE cannot read PIPE input: denied"
        );
        assert_eq!(
            std_pipe_input_not_utf8("TEXT_REPLACE").message(),
            "TEXT_REPLACE PIPE input is not valid UTF-8"
        );
        assert_eq!(
            std_pipe_spill_failed("TEXT_REPLACE", &std::io::Error::other("denied"),).message(),
            "TEXT_REPLACE PIPE input exceeds the spill backlog: denied"
        );
        assert_eq!(
            std_pipe_write_failed("TEXT_REPLACE", &std::io::Error::other("denied"),).message(),
            "TEXT_REPLACE cannot write PIPE output: denied"
        );
        assert_eq!(
            eval_compare_equality_shape().message(),
            "internal error: equality shape"
        );
        assert_eq!(
            eval_ordering_needs_numeric(
                &crate::Value::string("x".to_string()),
                &crate::Value::string("y".to_string()),
            )
            .message(),
            "Type Error: ordering comparison requires Int or Float, found STRING(\"x\") and STRING(\"y\")"
        );
        assert_eq!(
            eval_unstaged_int_boundary(9223372036854775808).message(),
            "internal error: unstaged integer boundary 9223372036854775808"
        );
        assert_eq!(
            eval_undefined_var("nope").message(),
            "undefined variable $nope"
        );
        assert_eq!(
            eval_key_not_found("k").message(),
            "Key 'k' not found in map"
        );
        assert_eq!(
            eval_invalid_array_index("k").message(),
            "Invalid array index 'k'"
        );
        assert_eq!(
            eval_index_out_of_bounds(7).message(),
            "Index 7 out of bounds"
        );
        assert_eq!(
            eval_traverse_scalar("k").message(),
            "Cannot traverse into scalar value at key 'k'"
        );
        assert_eq!(
            eval_path_type_needs_arg().message(),
            "PATH_TYPE requires a path argument"
        );
        assert_eq!(
            eval_path_type_needs_string().message(),
            "PATH_TYPE path argument must evaluate to a string"
        );
        assert_eq!(
            eval_is_exec_needs_arg().message(),
            "IS_EXEC requires a name argument"
        );
        assert_eq!(
            eval_is_exec_needs_string().message(),
            "IS_EXEC name argument must evaluate to a string"
        );
        assert_eq!(
            eval_path_writable_needs_arg().message(),
            "PATH_WRITABLE requires a path argument"
        );
        assert_eq!(
            eval_path_writable_needs_string().message(),
            "PATH_WRITABLE path argument must evaluate to a string"
        );
        assert_eq!(
            eval_path_resolve_failed("p", &reason_sample("denied")).message(),
            "failed to resolve path 'p': denied"
        );
        assert_eq!(
            eval_workdir_resolve_failed(&reason_sample("denied")).message(),
            "failed to resolve working directory: denied"
        );
        assert!(
            std_text_invalid_pattern("TEXT_MATCH", "[", &regex_err_sample())
                .message()
                .starts_with("TEXT_MATCH invalid pattern \"[\": "),
            "pattern failure must keep its prefix"
        );
        assert_eq!(
            std_text_needs_search("TEXT_REPLACE").message(),
            "TEXT_REPLACE needs a non-empty search string"
        );
        assert_eq!(
            std_text_needs_needle("TEXT_COUNT").message(),
            "TEXT_COUNT needs a non-empty needle"
        );
        assert_eq!(
            std_text_needs_one_based_start("TEXT_LINES_RANGE", 0).message(),
            "TEXT_LINES_RANGE needs a 1-based start line, got 0"
        );
        assert_eq!(
            std_text_needs_ordered_range("TEXT_LINES_RANGE", 3, 2).message(),
            "TEXT_LINES_RANGE needs start <= end, got 3..=2"
        );
        assert_eq!(
            std_pipe_needs_step_io("TEXT_REPLACE").message(),
            "TEXT_REPLACE on PIPE input needs step IO, unavailable to placeholder calls; pass a STRING there"
        );
        assert_eq!(
            std_bool_cannot_coerce("BOOL_OR", "x").message(),
            "BOOL_OR cannot coerce \"x\" to BOOL"
        );
        assert_eq!(
            std_contains_haystack_type("INT").message(),
            "CONTAINS needs a STRING or LIST haystack, found `INT`"
        );
        assert_eq!(
            std_to_json_non_finite_float(f64::INFINITY).message(),
            "TO_JSON cannot encode non-finite float inf"
        );
        assert_eq!(
            std_to_json_unencodable("VOID").message(),
            "TO_JSON cannot encode VOID values; use STRING, INT, FLOAT, BOOL, LIST, or MAP"
        );
        assert!(
            std_to_json_encode_failed(
                &serde_json::from_str::<serde_json::Value>("{bad").unwrap_err(),
            )
            .message()
            .starts_with("encode JSON: "),
            "json encode failure must keep its prefix"
        );
        assert_eq!(
            std_load_toml_needs_arg().message(),
            "LOAD_TOML requires a path argument"
        );
        assert_eq!(
            std_load_toml_needs_string().message(),
            "LOAD_TOML path argument must evaluate to a string"
        );
        assert_eq!(
            std_load_toml_resolve_failed("p", &reason_sample("denied")).message(),
            "failed to resolve TOML path 'p': denied"
        );
        assert_eq!(
            std_load_toml_read_failed("p", &reason_sample("denied")).message(),
            "failed to read TOML file 'p': denied"
        );
        assert_eq!(
            std_load_toml_not_utf8("p", &utf8_err_sample()).message(),
            "invalid UTF-8 in TOML file 'p': invalid utf-8 sequence of 1 bytes from index 0"
        );
        assert_eq!(
            std_parse_toml_needs_string("INT").message(),
            "PARSE_TOML expects a STRING, got INT"
        );
        assert_eq!(
            std_load_json_needs_arg().message(),
            "LOAD_JSON requires a path argument"
        );
        assert_eq!(
            std_load_json_needs_string().message(),
            "LOAD_JSON path argument must evaluate to a string"
        );
        assert_eq!(
            std_load_json_resolve_failed("p", &reason_sample("denied")).message(),
            "failed to resolve JSON path 'p': denied"
        );
        assert_eq!(
            std_load_json_read_failed("p", &reason_sample("denied")).message(),
            "failed to read JSON file 'p': denied"
        );
        assert_eq!(
            std_load_json_not_utf8("p", &utf8_err_sample()).message(),
            "invalid UTF-8 in JSON file 'p': invalid utf-8 sequence of 1 bytes from index 0"
        );
        assert_eq!(
            std_parse_json_needs_string("INT").message(),
            "PARSE_JSON expects a STRING, got INT"
        );
        assert_eq!(
            std_glob_needs_arg().message(),
            "GLOB requires a pattern argument"
        );
        assert_eq!(
            std_glob_needs_string().message(),
            "GLOB pattern argument must evaluate to a string"
        );
        assert_eq!(
            std_glob_resolve_failed(&reason_sample("denied")).message(),
            "denied"
        );
        assert_eq!(
            std_glob_list_failed(&std::io::Error::other("denied")).message(),
            "denied"
        );
        assert_eq!(
            std_has_key_needs_map("INT").message(),
            "HAS_KEY expects a MAP as its first argument, got INT"
        );
        assert_eq!(
            std_map_set_needs_map("INT").message(),
            "MAP_SET expects a MAP as its first argument, got INT"
        );
        assert_eq!(
            std_map_set_duplicate("k").message(),
            "MAP_SET duplicate key 'k'"
        );
        assert_eq!(
            std_merge_maps_needs_list("INT").message(),
            "MERGE_MAPS expects a LIST of MAPs, got INT"
        );
        assert_eq!(
            std_merge_maps_needs_map(1, "INT").message(),
            "MERGE_MAPS element 1 is INT, not MAP"
        );
        assert_eq!(
            std_merge_maps_duplicate("k").message(),
            "duplicate values key 'k'; later files must not repeat it under fail_on_duplicate"
        );
        assert!(
            std_json_parse_failed(&serde_json::from_str::<serde_json::Value>("{bad").unwrap_err())
                .message()
                .starts_with("JSON parse error: "),
            "json failure must keep its prefix"
        );
        assert!(
            std_toml_parse_failed(&toml::from_str::<serde_json::Value>("a = ").unwrap_err())
                .message()
                .starts_with("TOML parse error: "),
            "toml failure must keep its prefix"
        );
        assert_eq!(
            std_base64_encode_needs_string("INT").message(),
            "BASE64_ENCODE expects a STRING, got INT"
        );
        assert_eq!(
            std_base64_decode_needs_string("INT").message(),
            "BASE64_DECODE expects a STRING, got INT"
        );
        assert_eq!(
            std_base64_decode_failed("!!!", &base64::DecodeError::InvalidByte(0, b'!')).message(),
            "BASE64_DECODE cannot decode \"!!!\": Invalid symbol 33, offset 0."
        );
        assert_eq!(
            json_handle_needs_object(&serde_json::json!(7)).message(),
            "HANDLE argument must be an object like {\"task_id\": 7}, got 7"
        );
        assert_eq!(
            std_base64_decode_not_utf8().message(),
            "BASE64_DECODE decoded bytes are not UTF-8"
        );
        assert_eq!(
            json_handle_exact_shape().message(),
            "HANDLE argument must be exactly {\"task_id\": N} with no other keys"
        );
        assert_eq!(
            json_handle_task_id_positive().message(),
            "HANDLE argument `task_id` must be a positive integer"
        );
        assert_eq!(
            json_handle_encode_needs_handle("STRING").message(),
            "cannot encode STRING as HANDLE; expected a task handle"
        );
    }

    #[test]
    fn check_messages_match_canonical_wording() {
        assert_eq!(
            import_not_in_closure("f").message(),
            "IMPORT `f` cannot be read: not in the import closure"
        );
        assert_eq!(
            import_export_type_mismatch("f", "T").message(),
            "IMPORT `f` EXPORT TYPE `T` does not match any top-level TYPE in that file"
        );
        assert_eq!(
            check_var_tag("v", typing_max_depth(8, "X")).message(),
            "variable `$v`: type spelling exceeds maximum generic depth of 8: `X`"
        );
        assert_eq!(
            check_func_tag("F", typing_max_depth(8, "X")).message(),
            "function `F`: type spelling exceeds maximum generic depth of 8: `X`"
        );
        assert_eq!(
            check_step_wrap(3, typing_max_depth(8, "X")).message(),
            "step 3: type spelling exceeds maximum generic depth of 8: `X`"
        );
        assert_eq!(
            check_ctx_wrap("ctx", &import_const_forward_failed("boom")).message(),
            "ctx: boom"
        );
        assert_eq!(
            check_exact_mismatch("ctx", &TypeTag::Int, &TypeTag::String).message(),
            "ctx: TypeMismatch: expected `INT`, got `STRING`"
        );
        assert_eq!(
            check_cannot_unify("ctx", &TypeTag::Int, &TypeTag::String).message(),
            "ctx: cannot unify `INT` and `STRING`"
        );
        assert_eq!(
            check_undefined_var("step 1: ", "x").message(),
            "step 1: undefined variable `$x`"
        );
        assert_eq!(
            check_var_not_guaranteed("x").message(),
            "variable `$x` is not guaranteed to be defined on all reachable paths for this step"
        );
        assert_eq!(
            check_unknown_field("step 1: ", "a", &[]).message(),
            "step 1: unknown field `a`; expected fields: "
        );
        assert_eq!(
            check_invalid_array_index("", "0").message(),
            "invalid array index `0`"
        );
        assert_eq!(
            check_cannot_traverse("", "k").message(),
            "cannot traverse into scalar value at key `k`"
        );
        assert_eq!(
            check_duplicate_func("F", "f.oxdock").message(),
            "duplicate function `F` from `f.oxdock` collides across imports"
        );
        assert_eq!(
            check_redeclare_let(2, "x").message(),
            "step 2: redeclaration error: `$x` already declared in this scope; use `$x` = ... to mutate"
        );
        assert_eq!(
            check_redeclare_const(2, "x").message(),
            "step 2: redeclaration error: `x` is a CONST binding and cannot be redeclared; CONST and LET share one namespace"
        );
        assert_eq!(
            check_undeclared_env("step 1", "top", "env:", "K").message(),
            "step 1 in top: uses undeclared environment variable `env:K`: declare it first with ENV or INHERIT_ENV"
        );
        assert_eq!(
            check_empty_placeholder_var().message(),
            "invalid placeholder variable: empty variable reference"
        );
        assert_eq!(
            check_invalid_placeholder_key("foo").message(),
            "invalid placeholder key: '$foo'"
        );
        assert!(check_bare_sigil("$x").message().contains("`$x`"));
        assert_eq!(
            check_undefined_script_var("k").message(),
            "undefined script variable: `k`"
        );
        assert_eq!(
            check_placeholder_unknown("A::F").message(),
            "unknown placeholder function `A::F`"
        );
        assert_eq!(
            check_template_arity_exact("step 1", "top", "F", 1, 2).message(),
            "step 1 in top: F() expects 1 argument(s), got 2"
        );
        assert_eq!(
            check_template_arity_range("step 1", "top", "F", 1, 2, 3).message(),
            "step 1 in top: F() expects 1 to 2 argument(s), got 3"
        );
        assert_eq!(
            check_template_arg_allowed("step 1", "top", "F", "p", &["a"], "b").message(),
            "step 1 in top: F() argument `$p` must be one of: a, got \"b\""
        );
        assert!(
            check_template_arg_depth()
                .message()
                .contains("nests too deep")
        );
        assert_eq!(
            check_empty_placeholder_arg().message(),
            "invalid placeholder call argument: empty variable reference"
        );
        assert_eq!(
            check_invalid_placeholder_arg("x").message(),
            "invalid placeholder call argument `x`"
        );
        assert_eq!(
            check_invalid_map_entry("e").message(),
            "invalid map literal entry `e`: use key: value"
        );
        assert_eq!(
            check_duplicate_map_key("k").message(),
            "duplicate key `k` in map literal"
        );
        assert_eq!(check_void_no_value().message(), "VOID has no value to pass");
        assert_eq!(
            check_redeclare_const(2, "x").message(),
            "step 2: redeclaration error: `x` is a CONST binding and cannot be redeclared; CONST and LET share one namespace"
        );
        assert_eq!(
            check_capture_mismatch(1, "LET", "x", &TypeTag::String, &TypeTag::Int).message(),
            "step 1: LET `$x` captures STRING but declares INT"
        );
        assert_eq!(
            check_flow_outside_loop(1, "CONTINUE").message(),
            "step 1: CONTINUE outside loop"
        );
        assert_eq!(
            check_flow_crosses_func(1, "BREAK", "F").message(),
            "step 1: BREAK cannot cross function boundary (in F())"
        );
        assert_eq!(
            check_unknown_function("F", " (did you mean G?)").message(),
            "unknown function `F` (did you mean G?)"
        );
        assert_eq!(
            check_call_arity_exact(1, "F", 1, 2).message(),
            "step 1: F() expects 1 argument(s), got 2"
        );
        assert_eq!(
            check_arithmetic_type("step 1: ").message(),
            "step 1: Type Error: arithmetic requires Int or Float"
        );
        assert_eq!(
            check_rpn_underflow().message(),
            "internal error: RPN stack underflow"
        );
        assert_eq!(
            check_block_fallthrough("step 1").message(),
            "step 1: block may fall through with no RETURN on some path"
        );
    }

    #[test]
    fn mcp_messages_match_canonical_wording() {
        assert_eq!(
            mcp_export_type_unknown("T").message(),
            "EXPORT TYPE `T` matches no local TYPE and no imported file exports it"
        );
        assert_eq!(
            mcp_break_outside_loop(3).message(),
            "step 3: BREAK outside loop"
        );
        assert_eq!(
            mcp_continue_outside_loop(3).message(),
            "step 3: CONTINUE outside loop"
        );
        assert_eq!(
            mcp_return_outside_function(3).message(),
            "step 3: RETURN outside function, ASYNC task, or LET block"
        );
        assert_eq!(mcp_unknown_tool("FOO").message(), "unknown MCP tool `FOO`");
        let err = reason_sample("boom");
        assert_eq!(mcp_call_failed(&err, "", "").message(), "boom");
        assert_eq!(
            mcp_call_failed(&err, "out", "oops").message(),
            "boom\n--- captured stdout ---\nout\n--- captured stderr ---\noops"
        );
        // Long tails truncate to the last 4096 chars.
        let big = "x".repeat(5000);
        let d = mcp_call_failed(&err, &big, "");
        assert!(
            d.message().ends_with(&"x".repeat(4096)),
            "{}",
            d.message().len()
        );
        assert!(!d.message().contains(&"x".repeat(4097)));
    }

    #[test]
    fn import_messages_match_canonical_wording() {
        assert_eq!(
            import_cycle(&["a".to_string(), "b".to_string()]).message(),
            "IMPORT cycle detected: a -> b"
        );
        assert_eq!(
            import_depth_limit(8, "f").message(),
            "IMPORT depth limit exceeded (8): `f`"
        );
        assert!(import_not_found("f").message().contains("not found"));
        assert!(
            import_cannot_resolve("f", &reason_sample("root"))
                .message()
                .contains("cannot be resolved")
        );
        assert!(
            import_cannot_read("f", &reason_sample("root"))
                .message()
                .contains("cannot be read")
        );
        assert!(
            import_bad_utf8("f", &utf8_err_sample())
                .message()
                .contains("not valid UTF-8")
        );
        assert!(
            import_parse_failed("f", &parse_err_sample())
                .message()
                .contains("failed to parse")
        );
        assert_eq!(
            engine_parse_failed(&parse_err_fallback_sample()).key(),
            KEY_DSL_ENGINE_PARSE_FAILED
        );
        assert!(
            engine_parse_failed(&parse_err_fallback_sample())
                .message()
                .contains("boom")
        );
        assert_eq!(
            engine_parse_failed(&parse_err_sample()).key(),
            typing_max_depth(8, "X").key()
        );
        assert_eq!(
            engine_parse_failed(&parse_err_sample()).message(),
            typing_max_depth(8, "X").message()
        );
        assert_eq!(
            import_missing_export("f", "TYPE", "T").message(),
            "IMPORT `f` does not export TYPE `T`"
        );
        assert_eq!(
            import_missing_export("f", "FUNC", "g").message(),
            "IMPORT `f` does not export `g`"
        );
        assert_eq!(
            import_unknown_member("f", "function", "g").message(),
            "IMPORT `f` has no such function `g`"
        );
        assert_eq!(
            import_unknown_type("f", "T", None).message(),
            "IMPORT `f` has no such TYPE `T`"
        );
        assert!(
            import_unknown_type("f", "T", Some(typing_max_depth(8, "X")))
                .message()
                .contains(": type spelling exceeds maximum generic depth of 8: `X`")
        );
        assert_eq!(
            import_failed_validation("f", typing_max_depth(8, "X")).message(),
            "IMPORT `f` failed validation: type spelling exceeds maximum generic depth of 8: `X`"
        );
        assert_eq!(
            import_stateful_harvest("f", "g").message(),
            "IMPORT `f` cannot harvest stateful function `g`: import the file"
        );
        assert_eq!(
            import_unknown_function("f", "g").message(),
            "IMPORT `f` has no such function `g`"
        );
        assert!(
            import_type_collision("f", "T", "a", "b")
                .message()
                .contains("already defined with target `a`, new target `b`")
        );
        assert_eq!(
            import_const_no_alias("q", "A").message(),
            "unknown CONST `q`: no import alias `A` exports that name"
        );
        assert_eq!(
            import_const_hinted("q", "h").message(),
            "unknown CONST `q`: h"
        );
        assert_eq!(import_const_unknown("q").message(), "unknown CONST `q`");
        assert!(
            import_const_uninitialized("q")
                .message()
                .contains("never initialized")
        );
        assert!(import_const_is_let("q").message().contains("LET binding"));
        assert_eq!(
            import_const_forward_failed("unknown CONST `U::N`").message(),
            "unknown CONST `U::N`"
        );
        assert_eq!(
            import_flow_crosses_boundary("BREAK", 3, "f").message(),
            "step 3: BREAK cannot cross import boundary (in IMPORT `f`)"
        );
    }
}
