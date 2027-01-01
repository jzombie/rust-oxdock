//! Executor diagnostics for the bound executor: host-function
//! argument and call failures, fail-closed bind guards, task plus
//! isolation guards, remote, run, pipe, sleep, copy, symlink,
//! archive, unarchive, workdir, dir, listing, read, write, append,
//! remove, expand, install, prompt, list, template, arg,
//! coercion, scope, declaration, std pipe, and pump guards,
//! compare, lookup, path, and task-cap guards, live-pipe,
//! async, task, and await guards, assertion guards, math,
//! with-io, stdin, flow, and capture guards, for-loop,
//! std type, serialization, load, text, json handle,
//! func registry, mcp, import load, and import member
//! guards, the keyed pipeline exit request, and the
//! chunk-read failure.
//!
//! One constructor per failure shape. Stable keys, structured
//! fields, and whole-sentence templates. Call sites pass decoded
//! values, never `format!` strings; joining and quoting live here.
//! The field keys below spell the same wire fields used by the
//! remaining core diagnostics. Core builds these diagnostics only
//! through the re-exported constructors, so each spelling has one
//! owner.

use super::function_names::{
    FUNC_BASE64_DECODE, FUNC_BASE64_ENCODE, FUNC_BOOL, FUNC_CARGO_PACKAGE_DIR, FUNC_CONTAINS,
    FUNC_FLOAT, FUNC_FORMAT_BYTE_COUNT, FUNC_FORMAT_DURATION, FUNC_GLOB, FUNC_HAS_KEY, FUNC_INT,
    FUNC_IS_EXEC, FUNC_LEN, FUNC_LOAD_JSON, FUNC_LOAD_TOML, FUNC_MAP_GET, FUNC_MAP_SET,
    FUNC_MERGE_MAPS, FUNC_PARSE_ARGS, FUNC_PARSE_BYTE_COUNT, FUNC_PARSE_DURATION, FUNC_PARSE_FLAGS,
    FUNC_PARSE_JSON, FUNC_PARSE_POSITIONALS, FUNC_PARSE_TOML, FUNC_PATH_ABS, FUNC_PATH_BASE,
    FUNC_PATH_DIR, FUNC_PATH_REL, FUNC_PATH_TYPE, FUNC_PATH_WRITABLE, FUNC_SEMAPHORE_NEW,
    FUNC_SHELL_SPLIT_ARGS, FUNC_TO_JSON,
};
use oxdock_diagnostics::{Diagnostic, flatten_chain};
use oxdock_types::{
    BOOL_TYPE_NAME, FLOAT_TYPE_NAME, HANDLE_TYPE_NAME, INT_TYPE_NAME, KEYWORD_APPEND,
    KEYWORD_APPEND_LINE, KEYWORD_ARCHIVE, KEYWORD_ASSERT_CONTAINS, KEYWORD_ASYNC, KEYWORD_AWAIT,
    KEYWORD_BREAK, KEYWORD_CANCEL, KEYWORD_CONST, KEYWORD_CONTINUE, KEYWORD_COPY, KEYWORD_COPY_GIT,
    KEYWORD_EXIT, KEYWORD_EXPAND, KEYWORD_EXPORT, KEYWORD_FOR, KEYWORD_FUNC, KEYWORD_IMPORT,
    KEYWORD_INSTALL, KEYWORD_ISOLATED, KEYWORD_LET, KEYWORD_LIST_APPEND, KEYWORD_LS, KEYWORD_MKDIR,
    KEYWORD_PROMPT, KEYWORD_READ, KEYWORD_READ_LINE, KEYWORD_REMOTE, KEYWORD_REMOVE,
    KEYWORD_RETURN, KEYWORD_RUN, KEYWORD_SET_EXECUTABLE, KEYWORD_SLEEP, KEYWORD_SYMLINK,
    KEYWORD_TIMEOUT, KEYWORD_TYPE, KEYWORD_UNARCHIVE, KEYWORD_WITH_IO, KEYWORD_WORKDIR,
    KEYWORD_WRITE, LIST_TYPE_NAME, MAP_TYPE_NAME, MODULE_SEPARATOR, NULL_TYPE_NAME, PATH_TYPE_NAME,
    PERMIT_TYPE_NAME, PIPE_TYPE_NAME, SEMAPHORE_TYPE_NAME, STRING_TYPE_NAME, TypeTag, Value,
    render_structural,
};

/// Structured field keys used by the constructors below.
const FIELD_ACTUAL: &str = "actual";
const FIELD_ALIAS: &str = "alias";
const FIELD_ALLOWED: &str = "allowed";
const FIELD_ARGV: &str = "argv";
const FIELD_BUDGET: &str = "budget";
const FIELD_CAP: &str = "cap";
const FIELD_CHAIN: &str = "chain";
const FIELD_CHILD: &str = "child";
const FIELD_CODE: &str = "code";
const FIELD_COMMAND: &str = "command";
const FIELD_COMPUTED: &str = "computed";
const FIELD_COUNT: &str = "count";
const FIELD_CTX: &str = "ctx";
const FIELD_DETAIL: &str = "detail";
const FIELD_DISPLAY: &str = "display";
const FIELD_DST: &str = "dst";
const FIELD_EMITTED: &str = "emitted";
const FIELD_ENV: &str = "env";
const FIELD_EXISTING: &str = "existing";
const FIELD_EXPECTED: &str = "expected";
const FIELD_FIELD: &str = "field";
const FIELD_FLAG: &str = "flag";
const FIELD_FLOW: &str = "flow";
const FIELD_FOUND: &str = "found";
const FIELD_FROM: &str = "from";
const FIELD_FUNC: &str = "func";
const FIELD_FUNCTION: &str = "function";
const FIELD_GOT: &str = "got";
const FIELD_HAY: &str = "hay";
const FIELD_HINT: &str = "hint";
const FIELD_INDEX: &str = "index";
const FIELD_INPUT: &str = "input";
const FIELD_KEY: &str = "key";
const FIELD_KEYWORD: &str = "keyword";
const FIELD_KIND: &str = "kind";
const FIELD_KNOWN: &str = "known";
const FIELD_LABEL: &str = "label";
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
const FIELD_PARAM: &str = "param";
const FIELD_PATH: &str = "path";
const FIELD_PATTERN: &str = "pattern";
const FIELD_RAW: &str = "raw";
const FIELD_REASON: &str = "reason";
const FIELD_REL: &str = "rel";
const FIELD_REV: &str = "rev";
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
const FIELD_VALUE: &str = "value";
const FIELD_VAR: &str = "var";
const FIELD_VERB: &str = "verb";
const FIELD_WHAT: &str = "what";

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

/// Ranged arity mismatch (trailing optional `MAP` params). Takes the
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
pub fn func_arg_must_be_bool_or_string(func: &str, param: &str, got: &Value) -> Diagnostic {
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

/// Ranged arity mismatch (trailing optional `MAP` params). Takes the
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

pub const KEY_DSL_EVAL_BIND_UNEXECUTED_IMPORT: &str = "dsl.eval.bind_unexecuted_import";

/// Bound `LET`/`CONST` whose prebound tag observed a frame import
/// that did not execute on this path. Takes the stripped variable
/// name. The static tag may name a skipped harvest's shape, so
/// trusting it would bind under the wrong type; failing closed keeps
/// the skipped import invisible exactly like the spelling fallback
/// did. No source rides along.
pub fn eval_bind_unexecuted_import(var: &str) -> Diagnostic {
    let message = format!(
        "LET ${var} depends on an import that did not execute: the prebound type names a skipped import, so the declaration fails closed instead of binding under the wrong type"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_BIND_UNEXECUTED_IMPORT,
        message,
        Diagnostic::make_fields(&[(FIELD_VAR, var)]),
    )
}

pub const KEY_DSL_EVAL_BIND_UNEXECUTED_FUNC_PARAM: &str = "dsl.eval.bind_unexecuted_func_param";

/// Bound `FUNC` param whose prebound tag observed a frame import
/// that did not execute on this path. Distinct key from
/// [`eval_bind_unexecuted_import`]: the distinct-key invariant
/// requires one key per constructor, so the subject names the
/// function plus parameter here instead of sharing the `LET` key.
pub fn eval_bind_unexecuted_func_param(func: &str, param: &str) -> Diagnostic {
    let message = format!(
        "FUNC {func} parameter ${param} depends on an import that did not execute: the prebound type names a skipped import, so the definition fails closed instead of registering under the wrong type"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_BIND_UNEXECUTED_FUNC_PARAM,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func), (FIELD_VAR, param)]),
    )
}

pub const KEY_DSL_EVAL_BIND_UNEXECUTED_FUNC_RETURN: &str = "dsl.eval.bind_unexecuted_func_return";

/// Bound `FUNC` return whose prebound tag observed a frame import
/// that did not execute on this path. Distinct key for the same
/// distinct-key reason; subject names the function return type.
pub fn eval_bind_unexecuted_func_return(func: &str) -> Diagnostic {
    let message = format!(
        "FUNC {func} return type depends on an import that did not execute: the prebound type names a skipped import, so the definition fails closed instead of registering under the wrong type"
    );
    Diagnostic::new(
        KEY_DSL_EVAL_BIND_UNEXECUTED_FUNC_RETURN,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func)]),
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
    let status_text = crate::exit::describe_exit_status(status);
    let code_text = crate::exit::exit_status_code(status).map(|code| code.to_string());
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
    let status_text = crate::exit::describe_exit_status(status);
    let code_text = crate::exit::exit_status_code(status).map(|code| code.to_string());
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

/// Pipe handle in `RUN` argv position. Takes the flattened argv
/// `index` the element would have occupied, mirroring
/// `eval_run_exec_element_needs_string`. No source rides along.
pub fn eval_run_exec_pipe_arg(index: usize) -> Diagnostic {
    let message = format!(
        "{KEYWORD_RUN} exec form element {index}: cannot pass {PIPE_TYPE_NAME} as a command argument: pipes carry streams between steps, not text. Capture the producing step's output with {KEYWORD_LET} $var: {STRING_TYPE_NAME} = ... instead."
    );
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_EXEC_PIPE_ARG,
        message,
        Diagnostic::make_fields(&[(FIELD_INDEX, &index.to_string())]),
    )
}

pub const KEY_DSL_EVAL_RUN_EXEC_SEMAPHORE_ARG: &str = "dsl.eval.run_exec_semaphore_arg";

/// Semaphore in `RUN` argv position. Takes the flattened argv
/// `index` the element would have occupied, mirroring
/// `eval_run_exec_element_needs_string`. No source rides along.
pub fn eval_run_exec_semaphore_arg(index: usize) -> Diagnostic {
    let message = format!(
        "{KEYWORD_RUN} exec form element {index}: cannot pass {SEMAPHORE_TYPE_NAME} as a command argument: semaphores coordinate task access between steps, not text."
    );
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_EXEC_SEMAPHORE_ARG,
        message,
        Diagnostic::make_fields(&[(FIELD_INDEX, &index.to_string())]),
    )
}

pub const KEY_DSL_EVAL_RUN_EXEC_PERMIT_ARG: &str = "dsl.eval.run_exec_permit_arg";

/// Permit in `RUN` argv position. Takes the flattened argv `index`
/// the element would have occupied, mirroring
/// `eval_run_exec_element_needs_string`. No source rides along.
pub fn eval_run_exec_permit_arg(index: usize) -> Diagnostic {
    let message = format!(
        "{KEYWORD_RUN} exec form element {index}: cannot pass {PERMIT_TYPE_NAME} as a command argument: permits grant scoped task access, not text."
    );
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_EXEC_PERMIT_ARG,
        message,
        Diagnostic::make_fields(&[(FIELD_INDEX, &index.to_string())]),
    )
}

pub const KEY_DSL_EVAL_RUN_EXEC_ELEMENT_NEEDS_STRING: &str =
    "dsl.eval.run_exec_element_needs_string";

/// `RUN` exec-form element that is not stringifiable. Takes the
/// rendered `got` (`map` or `task handle task#N`) plus the flattened
/// argv `index` the element would have occupied; one key covers both
/// shapes, mirroring `check_flow_outside_loop`. No source rides
/// along.
pub fn eval_run_exec_element_needs_string(got: &str, index: usize) -> Diagnostic {
    let message = format!("{KEYWORD_RUN} exec form element {index} must be a string, got {got}");
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_EXEC_ELEMENT_NEEDS_STRING,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, got), (FIELD_INDEX, &index.to_string())]),
    )
}

pub const KEY_DSL_EVAL_RUN_LIST_IN_SHELL: &str = "dsl.eval.run_list_in_shell";

/// `LIST` value expanded inside a shell-form `RUN` argument (a
/// template placeholder, a parts expression, or a bare `$var` the
/// shell post-pass would space-join). Joining loses word boundaries
/// and exposes shell metacharacters, so the run fails closed with
/// the direct-argv and explicit-join recipes. Parameterless: the
/// wording is fixed. No source rides along.
pub fn eval_run_list_in_shell() -> Diagnostic {
    let message = format!(
        "cannot expand {LIST_TYPE_NAME} value in shell-form {KEYWORD_RUN}: joining elements with spaces loses word boundaries and exposes shell metacharacters. Use {KEYWORD_RUN} [\"cmd\", $list, ...] for direct argv, {KEYWORD_LIST_APPEND} to extend the list, or STD::SHELL_JOIN_ARGS($list) to build shell text explicitly."
    );
    Diagnostic::new(
        KEY_DSL_EVAL_RUN_LIST_IN_SHELL,
        message,
        Diagnostic::make_fields(&[]),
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
pub fn coerce_type_mismatch(ctx: &str, expected: &TypeTag, value: &Value) -> Diagnostic {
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
        KEYWORD_CONST,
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
        KEYWORD_CONST, KEYWORD_CONST,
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

/// `LIST_APPEND` on a non-`LIST` binding. Takes the key and the actual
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

/// Stable key for the text-pump downstream-closed stop signal.
/// Single spelling: the ctor and the pump-loop guards reference
/// this, never literals, so a key rename is one edit.
pub const KEY_STD_PUMP_DOWNSTREAM_CLOSED: &str = "dsl.std.pump_downstream_closed";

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

/// Host pipe accessor handed a non-`PIPE` word. Takes the invoking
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

pub const KEY_DSL_EVAL_ORDERING_OPERAND_NEEDS_NUMERIC: &str =
    "dsl.eval.ordering_operand_needs_numeric";

/// Non-numeric operand to an ordering comparison, reported by the
/// binder-inserted numeric guard. Takes the operand; `Debug`
/// rendering lives here.
pub fn eval_ordering_operand_needs_numeric(got: &Value) -> Diagnostic {
    let message = format!("Type Error: ordering comparison requires Int or Float, found {got:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ORDERING_OPERAND_NEEDS_NUMERIC,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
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
    let status_text = crate::exit::describe_exit_status(status);
    let code_text = crate::exit::exit_status_code(status).map(|code| code.to_string());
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
pub fn eval_assert_hash_needs_string(verb: &str, actual: &Value) -> Diagnostic {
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
    expected: Option<&Value>,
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
pub fn eval_assert_value_mismatch(verb: &str, expected: &Value, actual: &Value) -> Diagnostic {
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
    expected: &Value,
    actual: &Value,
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
pub fn eval_assert_pipe_mismatch(verb: &str, expected: Option<&Value>, actual: &str) -> Diagnostic {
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
pub fn eval_assert_contains_value_mismatch(verb: &str, needle: &str, actual: &Value) -> Diagnostic {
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
pub fn eval_assert_contains_needs_haystack(verb: &str, actual: &Value) -> Diagnostic {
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

/// Stable key for `ASYNC` cancellation. Single spelling for the
/// ctor and test assertions.
pub const KEY_EVAL_ASYNC_CANCELLED: &str = "dsl.eval.async_cancelled";

/// Stable key for `ASYNC` thread panic. Single spelling for the
/// ctor and test assertions.
pub const KEY_EVAL_ASYNC_THREAD_PANICKED: &str = "dsl.eval.async_thread_panicked";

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

/// Integer arithmetic overflow or division by zero (including
/// remainder by zero). Parameterless: the operands ride the
/// enclosing expression, so no value is attached.
pub fn eval_arith_overflow_div_zero() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_EVAL_ARITH_OVERFLOW_DIV_ZERO,
        "arithmetic error: integer overflow or division by zero".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_EVAL_ARITH_OPERAND_NEEDS_NUMERIC: &str = "dsl.eval.arith_operand_needs_numeric";

/// Non-numeric operand to a binary arithmetic operator, reported by
/// the binder-inserted numeric guard. Takes the operand; `Debug`
/// rendering lives here.
pub fn eval_arith_operand_needs_numeric(got: &Value) -> Diagnostic {
    let message = format!("Type Error: arithmetic requires Int or Float, found {got:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_ARITH_OPERAND_NEEDS_NUMERIC,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
    )
}

pub const KEY_DSL_EVAL_MOD_OPERAND_NEEDS_INT: &str = "dsl.eval.mod_operand_needs_int";

/// Non-`INT` operand to modulo, reported by the binder-inserted
/// integer guard. Takes the operand; `Debug` rendering lives here.
pub fn eval_mod_operand_needs_int(got: &Value) -> Diagnostic {
    let message = format!("Type Error: modulo requires Int, found {got:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_MOD_OPERAND_NEEDS_INT,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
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
pub fn eval_neg_needs_numeric(got: &Value) -> Diagnostic {
    let message = format!("Type Error: unary '-' requires Int or Float, found {got:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_NEG_NEEDS_NUMERIC,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
    )
}

pub const KEY_DSL_EVAL_CONDITION_NEEDS_BOOL: &str = "dsl.eval.condition_needs_bool";

/// Condition value with no truthiness. Takes the value; `Debug`
/// rendering lives here.
pub fn eval_condition_needs_truthy(got: &Value) -> Diagnostic {
    let message = format!("Type Error: condition requires a truthy value, found {got:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_CONDITION_NEEDS_BOOL,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
    )
}

pub const KEY_DSL_EVAL_NOT_NEEDS_BOOL: &str = "dsl.eval.not_needs_bool";

/// Operand with no truthiness to unary `!`. Takes the value;
/// `Debug` rendering lives here.
pub fn eval_not_needs_truthy(got: &Value) -> Diagnostic {
    let message = format!("Type Error: unary '!' requires a truthy value, found {got:?}");
    Diagnostic::new(
        KEY_DSL_EVAL_NOT_NEEDS_BOOL,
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

/// `WITH_IO` pipe endpoint holding a non-`PIPE` value. Takes the actual
/// type name and the offending value; `Debug` rendering lives here.
/// One key covers both match arms since the outer text is identical.
pub fn eval_pipe_handle_mismatch(actual: &str, value: &Value) -> Diagnostic {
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
    let status_text = crate::exit::describe_exit_status(status);
    let code_text = crate::exit::exit_status_code(status).map(|code| code.to_string());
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

/// `FOR` loop over a map with a non-`STRING` key variable. Takes the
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
pub fn eval_for_needs_list_or_map(got: &Value) -> Diagnostic {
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
pub fn std_bool_needs_bool_or_string(got: &Value) -> Diagnostic {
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

pub const KEY_DSL_STD_PATH_DIR_FAILED: &str = "dsl.std.path_dir_failed";

/// `PATH_DIR` failure. Takes the underlying failure.
pub fn std_path_dir_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{FUNC_PATH_DIR}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PATH_DIR_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_PATH_ABS_FAILED: &str = "dsl.std.path_abs_failed";

/// `PATH_ABS` failure. Takes the underlying failure.
pub fn std_path_abs_failed(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("{FUNC_PATH_ABS}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_PATH_ABS_FAILED,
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

/// `PARSE_ARGS` `BOOL` flag with an unparseable string. Takes the flag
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

/// `PARSE_ARGS` `BOOL` flag with a non-string value. Takes the flag and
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

/// `PARSE_ARGS` `INT` flag with an unparseable value.
pub fn std_parse_args_expects_int(flag: &str) -> Diagnostic {
    let message = format!("{FUNC_PARSE_ARGS} flag --{flag} expects {INT_TYPE_NAME}");
    Diagnostic::new(
        KEY_DSL_STD_PARSE_ARGS_EXPECTS_INT,
        message,
        Diagnostic::make_fields(&[(FIELD_FLAG, flag)]),
    )
}

pub const KEY_DSL_STD_PARSE_ARGS_EXPECTS_FLOAT: &str = "dsl.std.parse_args_expects_float";

/// `PARSE_ARGS` `FLOAT` flag with an unparseable value.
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

/// `PARSE_ARGS` schema type that is not a `MAP` of scalars.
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
pub fn std_parse_byte_count_shape(got: &Value) -> Diagnostic {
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
pub fn std_int_bad_type(got: &Value) -> Diagnostic {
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
pub fn std_float_bad_type(got: &Value) -> Diagnostic {
    let message = format!("{FUNC_FLOAT}() requires an Int, Float, or String, found {got:?}");
    Diagnostic::new(
        KEY_DSL_STD_FLOAT_BAD_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_GOT, &format!("{got:?}"))]),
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
        "{FUNC_TO_JSON} cannot encode {actual} values; use {STRING_TYPE_NAME}, {INT_TYPE_NAME}, {FLOAT_TYPE_NAME}, {BOOL_TYPE_NAME}, {NULL_TYPE_NAME}, {PATH_TYPE_NAME}, {LIST_TYPE_NAME}, or {MAP_TYPE_NAME}"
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

pub const KEY_DSL_STD_WINDOWS_PE_IMPORTS_RESOLVE_FAILED: &str =
    "dsl.std.windows_pe_imports_resolve_failed";

/// `WINDOWS_PE_IMPORTS` path resolution failure. Takes the spelling and the
/// underlying failure.
pub fn std_windows_pe_imports_resolve_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to resolve PE imports path '{path}': {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_WINDOWS_PE_IMPORTS_RESOLVE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_WINDOWS_PE_IMPORTS_READ_FAILED: &str =
    "dsl.std.windows_pe_imports_read_failed";

/// `WINDOWS_PE_IMPORTS` file read failure. Takes the spelling and the
/// underlying failure.
pub fn std_windows_pe_imports_read_failed(path: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    let message = format!("failed to read PE imports file '{path}': {reason_text}");
    Diagnostic::new(
        KEY_DSL_STD_WINDOWS_PE_IMPORTS_READ_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_STD_WINDOWS_PE_IMPORTS_PARSE_FAILED: &str =
    "dsl.std.windows_pe_imports_parse_failed";

/// `WINDOWS_PE_IMPORTS` bytes that are not a well-formed PE image. Takes the
/// spelling and the parser's short reason.
pub fn std_windows_pe_imports_parse_failed(path: &str, reason: &str) -> Diagnostic {
    let message = format!("PE import parse failed for '{path}': {reason}");
    Diagnostic::new(
        KEY_DSL_STD_WINDOWS_PE_IMPORTS_PARSE_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, reason)]),
    )
}

pub const KEY_DSL_STD_CARGO_WORKSPACE_NO_WORKSPACE: &str = "dsl.std.cargo_workspace_no_workspace";

/// Cargo manifest without a `[workspace]` table. Takes the manifest
/// spelling.
pub fn std_cargo_workspace_no_workspace(path: &str) -> Diagnostic {
    let message = format!("Cargo manifest '{path}' has no [workspace] table");
    Diagnostic::new(
        KEY_DSL_STD_CARGO_WORKSPACE_NO_WORKSPACE,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path)]),
    )
}

pub const KEY_DSL_STD_CARGO_WORKSPACE_MANIFEST_FAILED: &str =
    "dsl.std.cargo_workspace_manifest_failed";

/// Cargo manifest that fails to resolve, read, decode, or parse.
/// Takes the manifest spelling and the underlying failure text.
pub fn std_cargo_workspace_manifest_failed(path: &str, reason: &str) -> Diagnostic {
    let message = format!("failed to load Cargo manifest '{path}': {reason}");
    Diagnostic::new(
        KEY_DSL_STD_CARGO_WORKSPACE_MANIFEST_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_REASON, reason)]),
    )
}

pub const KEY_DSL_STD_CARGO_WORKSPACE_INVALID_SHAPE: &str = "dsl.std.cargo_workspace_invalid_shape";

/// Cargo manifest value of the wrong shape. Takes the manifest field
/// path, the expected shape, and the actual type name.
pub fn std_cargo_workspace_invalid_shape(field: &str, expected: &str, actual: &str) -> Diagnostic {
    let message = format!("Cargo manifest '{field}' must be {expected}, got {actual}");
    Diagnostic::new(
        KEY_DSL_STD_CARGO_WORKSPACE_INVALID_SHAPE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FIELD, field),
            (FIELD_EXPECTED, expected),
            (FIELD_ACTUAL, actual),
        ]),
    )
}

pub const KEY_DSL_STD_CARGO_WORKSPACE_INVALID_ENTRY: &str = "dsl.std.cargo_workspace_invalid_entry";

/// Cargo workspace list entry that cannot name a directory inside the
/// workspace. Takes the manifest field path, the entry spelling, and
/// the short rule it broke.
pub fn std_cargo_workspace_invalid_entry(field: &str, entry: &str, reason: &str) -> Diagnostic {
    let message = format!("Cargo manifest '{field}' entry '{entry}' is invalid: {reason}");
    Diagnostic::new(
        KEY_DSL_STD_CARGO_WORKSPACE_INVALID_ENTRY,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FIELD, field),
            (FIELD_VALUE, entry),
            (FIELD_REASON, reason),
        ]),
    )
}

pub const KEY_DSL_STD_CARGO_WORKSPACE_GLOB_FAILED: &str = "dsl.std.cargo_workspace_glob_failed";

/// Cargo workspace glob entry that fails to expand. Takes the entry
/// spelling and the underlying failure text.
pub fn std_cargo_workspace_glob_failed(entry: &str, reason: &str) -> Diagnostic {
    let message = format!("failed to expand Cargo workspace pattern '{entry}': {reason}");
    Diagnostic::new(
        KEY_DSL_STD_CARGO_WORKSPACE_GLOB_FAILED,
        message,
        Diagnostic::make_fields(&[(FIELD_PATTERN, entry), (FIELD_REASON, reason)]),
    )
}

pub const KEY_DSL_STD_CARGO_PACKAGE_NOT_FOUND: &str = "dsl.std.cargo_package_not_found";

/// `CARGO_PACKAGE_DIR` with no effective member carrying the name.
/// Takes the name and the effective member directories.
pub fn std_cargo_package_not_found(name: &str, members: &[String]) -> Diagnostic {
    let joined = if members.is_empty() {
        "none".to_string()
    } else {
        members.join(", ")
    };
    let message = format!(
        "{FUNC_CARGO_PACKAGE_DIR} found no workspace member package named '{name}' (members: {joined})"
    );
    Diagnostic::new(
        KEY_DSL_STD_CARGO_PACKAGE_NOT_FOUND,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name), (FIELD_KNOWN, &joined)]),
    )
}

pub const KEY_DSL_STD_CARGO_PACKAGE_AMBIGUOUS: &str = "dsl.std.cargo_package_ambiguous";

/// `CARGO_PACKAGE_DIR` with more than one effective member carrying
/// the name. Takes the name and the colliding member directories.
pub fn std_cargo_package_ambiguous(name: &str, dirs: &[String]) -> Diagnostic {
    let joined = dirs.join(", ");
    let message = format!("{FUNC_CARGO_PACKAGE_DIR} package name '{name}' is ambiguous: {joined}");
    Diagnostic::new(
        KEY_DSL_STD_CARGO_PACKAGE_AMBIGUOUS,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name), (FIELD_KNOWN, &joined)]),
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

pub const KEY_DSL_STD_MAP_GET_NON_MAP_INTERMEDIATE: &str = "dsl.std.map_get_non_map_intermediate";

/// `MAP_GET` stopped at a present-but-non-map intermediate segment.
/// Takes the consumed path prefix (dot-joined segments up to and
/// including the offending segment) and the actual type name.
pub fn std_map_get_non_map_intermediate(prefix: &str, actual: &str) -> Diagnostic {
    let message = format!("{FUNC_MAP_GET} path '{prefix}' is {actual}, not {MAP_TYPE_NAME}");
    Diagnostic::new(
        KEY_DSL_STD_MAP_GET_NON_MAP_INTERMEDIATE,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, prefix), (FIELD_ACTUAL, actual)]),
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

/// `FUNC_DESCRIBE` with an unqualified name.
pub fn func_describe_unqualified(name: &str) -> Diagnostic {
    let message = format!(
        "unknown function `{name}`: FUNC_DESCRIBE requires a qualified name (e.g. `STD::{name}`)"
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
/// every caller passes a tag-resolution failure, and the whole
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

/// Stable key for the pipeline `EXIT` request diagnostic. Single
/// spelling: the ctor and the code predicate reference this, never
/// literals, so a key rename is one edit.
pub const KEY_EVAL_EXIT_REQUESTED: &str = "dsl.eval.exit_requested";

/// Pipeline `EXIT` request. Takes the numeric code; the message matches
/// the historic carrier text byte-identically and the code rides as the
/// `code` field. No `ExitRequest` source rides along: the key plus field
/// carry the code (recognized by both exit-code walkers), so `{err:#}`
/// renders the message once instead of duplicating it behind an
/// identical source node.
pub fn eval_exit_requested(code: i64) -> Diagnostic {
    let code_text = code.to_string();
    Diagnostic::new(
        KEY_EVAL_EXIT_REQUESTED,
        format!("{KEYWORD_EXIT} requested with code {code}"),
        Diagnostic::make_fields(&[(FIELD_CODE, &code_text)]),
    )
}

/// Code carried by the keyed exit-requested diagnostic, if this node
/// is one. The key-plus-field predicate lives here with the
/// constructor, so both exit-code walkers delegate here instead of
/// restating the strings. Reads the `code` field so the bare-exit
/// relay needs no identical `ExitRequest` source node (which would
/// duplicate `{err:#}`). Visible across crates; the module itself
/// stays `#[doc(hidden)]`.
pub fn eval_exit_requested_code(diag: &Diagnostic) -> Option<i64> {
    if diag.key() != KEY_EVAL_EXIT_REQUESTED {
        return None;
    }
    diag.fields().get(FIELD_CODE)?.parse::<i64>().ok()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn func_arg_keys_are_stable() {
        assert_eq!(KEY_DSL_FUNC_ARG_ARITY_EXACT, "dsl.func.arg_arity_exact");
        assert_eq!(KEY_DSL_FUNC_ARG_ARITY_RANGE, "dsl.func.arg_arity_range");
        assert_eq!(
            KEY_DSL_FUNC_ARG_MUST_BE_STRING,
            "dsl.func.arg_must_be_string"
        );
        assert_eq!(
            KEY_DSL_FUNC_ARG_MUST_BE_ONE_OF,
            "dsl.func.arg_must_be_one_of"
        );
        assert_eq!(
            KEY_DSL_FUNC_ARG_MUST_BE_FINITE,
            "dsl.func.arg_must_be_finite"
        );
        assert_eq!(KEY_DSL_FUNC_ARG_MUST_BE_BOOL, "dsl.func.arg_must_be_bool");
        assert_eq!(
            KEY_DSL_FUNC_ARG_MUST_BE_BOOL_OR_STRING,
            "dsl.func.arg_must_be_bool_or_string"
        );
        assert_eq!(KEY_DSL_FUNC_ARG_MUST_BE_PIPE, "dsl.func.arg_must_be_pipe");
        assert_eq!(
            KEY_DSL_FUNC_ARG_MUST_BE_SEMAPHORE,
            "dsl.func.arg_must_be_semaphore"
        );
        assert_eq!(
            KEY_DSL_FUNC_ARG_MUST_BE_HANDLE,
            "dsl.func.arg_must_be_handle"
        );
        assert_eq!(
            KEY_DSL_FUNC_ARG_EXPECTS_CUSTOM,
            "dsl.func.arg_expects_custom"
        );
    }

    #[test]
    fn executor_diagnostic_keys_are_distinct() {
        let mut keys = vec![
            KEY_DSL_FUNC_ARG_ARITY_EXACT,
            KEY_DSL_FUNC_ARG_ARITY_RANGE,
            KEY_DSL_FUNC_ARG_MUST_BE_STRING,
            KEY_DSL_FUNC_ARG_MUST_BE_ONE_OF,
            KEY_DSL_FUNC_ARG_MUST_BE_FINITE,
            KEY_DSL_FUNC_ARG_MUST_BE_BOOL,
            KEY_DSL_FUNC_ARG_MUST_BE_BOOL_OR_STRING,
            KEY_DSL_FUNC_ARG_MUST_BE_PIPE,
            KEY_DSL_FUNC_ARG_MUST_BE_SEMAPHORE,
            KEY_DSL_FUNC_ARG_MUST_BE_HANDLE,
            KEY_DSL_FUNC_ARG_EXPECTS_CUSTOM,
            KEY_EVAL_EXIT_REQUESTED,
            KEY_DSL_EVAL_READ_FILE_FAILED,
            KEY_DSL_EVAL_CALL_UNKNOWN,
            KEY_DSL_EVAL_CALL_UNKNOWN_RPN,
            KEY_DSL_EVAL_CALL_FAILED,
            KEY_DSL_EVAL_CALL_RECURSION_LIMIT,
            KEY_DSL_EVAL_CALL_ARITY_EXACT,
            KEY_DSL_EVAL_CALL_ARITY_RANGE,
            KEY_DSL_EVAL_CALL_MISSING_PARAM,
            KEY_DSL_EVAL_CALL_ZERO_VALUE_FAILED,
            KEY_DSL_EVAL_CALL_FLOW_CROSSES_FUNC,
            KEY_DSL_EVAL_BIND_UNEXECUTED_IMPORT,
            KEY_DSL_EVAL_BIND_UNEXECUTED_FUNC_PARAM,
            KEY_DSL_EVAL_BIND_UNEXECUTED_FUNC_RETURN,
            KEY_DSL_EVAL_CANCEL_GONE,
            KEY_DSL_EVAL_CANCEL_ALREADY,
            KEY_DSL_EVAL_TIMEOUT_DEADLINE,
            KEY_DSL_EVAL_INSIDE_ISOLATED,
            KEY_DSL_EVAL_ISOLATED_OUTSIDE_ALLOWLIST,
            KEY_DSL_EVAL_PLACEHOLDER_MISS_TEXT,
            KEY_DSL_EVAL_REMOTE_COPY_OUTSIDE_GUEST,
            KEY_DSL_EVAL_REMOTE_REWIND_FAILED,
            KEY_DSL_EVAL_REMOTE_PUSH_FILE_READ_FAILED,
            KEY_DSL_EVAL_REMOTE_PUSH_FILE_WRITE_FAILED,
            KEY_DSL_EVAL_REMOTE_UNKNOWN_VAR,
            KEY_DSL_EVAL_REMOTE_UNRENDERABLE_VAR,
            KEY_DSL_EVAL_REMOTE_UNKNOWN_ENV,
            KEY_DSL_EVAL_REMOTE_FETCH_MISSING,
            KEY_DSL_EVAL_REMOTE_FETCH_ENTRY_CAP,
            KEY_DSL_EVAL_REMOTE_FETCH_NO_FILE_NAME,
            KEY_DSL_EVAL_REMOTE_NO_SESSION,
            KEY_DSL_EVAL_REMOTE_EXIT_STATUS,
            KEY_DSL_EVAL_REMOTE_TRANSPORT_FAILED,
            KEY_DSL_EVAL_REMOTE_PUSH_DESTINATION_ESCAPES,
            KEY_DSL_EVAL_REMOTE_PUSH_TARGET_OUTSIDE,
            KEY_DSL_EVAL_REMOTE_PUSH_SYMLINK_OVER_DIR,
            KEY_DSL_EVAL_RUN_CANCELLED,
            KEY_DSL_EVAL_RUN_ARGV_CANCELLED,
            KEY_DSL_EVAL_RUN_UNEXPECTED_CAPTURE,
            KEY_DSL_EVAL_RUN_ARGV_UNEXPECTED_CAPTURE,
            KEY_DSL_EVAL_RUN_EXIT_STATUS,
            KEY_DSL_EVAL_RUN_ARGV_EXIT_STATUS,
            KEY_DSL_EVAL_RUN_NEEDS_PROGRAM,
            KEY_DSL_EVAL_RUN_PTY_EXIT_STATUS,
            KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG,
            KEY_DSL_EVAL_PIPE_NOT_UTF8,
            KEY_DSL_EVAL_RUN_SPAWN_FAILED,
            KEY_DSL_EVAL_RUN_ARGV_SPAWN_FAILED,
            KEY_DSL_EVAL_RUN_EXEC_PIPE_ARG,
            KEY_DSL_EVAL_RUN_EXEC_SEMAPHORE_ARG,
            KEY_DSL_EVAL_RUN_EXEC_PERMIT_ARG,
            KEY_DSL_EVAL_RUN_EXEC_ELEMENT_NEEDS_STRING,
            KEY_DSL_EVAL_RUN_LIST_IN_SHELL,
            KEY_DSL_EVAL_SLEEP_CANCELLED,
            KEY_DSL_EVAL_COPY_FAILED,
            KEY_DSL_EVAL_COPY_GIT_FAILED,
            KEY_DSL_EVAL_COPY_NO_FILE_NAME,
            KEY_DSL_EVAL_COPY_DESTINATION_ESCAPES,
            KEY_DSL_EVAL_SYMLINK_FAILED,
            KEY_DSL_EVAL_SYMLINK_NO_FILE_NAME,
            KEY_DSL_EVAL_ARCHIVE_FAILED,
            KEY_DSL_EVAL_ARCHIVE_NO_FILE_NAME,
            KEY_DSL_EVAL_ARCHIVE_REFUSES_SYMLINK_SOURCE,
            KEY_DSL_EVAL_ARCHIVE_REFUSES_SYMLINK,
            KEY_DSL_EVAL_ARCHIVE_DESTINATION_IS_SOURCE,
            KEY_DSL_EVAL_ARCHIVE_DESTINATION_INSIDE_TREE,
            KEY_DSL_EVAL_UNARCHIVE_FAILED,
            KEY_DSL_EVAL_UNARCHIVE_MEMBER_FAILED,
            KEY_DSL_EVAL_UNARCHIVE_BAD_MAX_BYTES,
            KEY_DSL_EVAL_UNARCHIVE_EXPANSION_CAP,
            KEY_DSL_EVAL_UNARCHIVE_REFUSES_SYMLINK,
            KEY_DSL_EVAL_UNARCHIVE_RESTORE_MODE_FAILED,
            KEY_DSL_EVAL_WORKDIR_FAILED,
            KEY_DSL_EVAL_MKDIR_RESOLVE_FAILED,
            KEY_DSL_EVAL_MKDIR_CREATE_FAILED,
            KEY_DSL_EVAL_SET_EXECUTABLE_FAILED,
            KEY_DSL_EVAL_LS_RESOLVE_FAILED,
            KEY_DSL_EVAL_LS_READ_FAILED,
            KEY_DSL_EVAL_READ_RESOLVE_FAILED,
            KEY_DSL_EVAL_READ_OPEN_FAILED,
            KEY_DSL_EVAL_READ_WRITE_FAILED,
            KEY_DSL_EVAL_READ_NEEDS_STDIN,
            KEY_DSL_EVAL_READ_LINE_NEEDS_STDIN,
            KEY_DSL_EVAL_READ_LINE_NOT_UTF8,
            KEY_DSL_EVAL_WRITE_RESOLVE_FAILED,
            KEY_DSL_EVAL_ENSURE_PARENT_FAILED,
            KEY_DSL_EVAL_WRITE_FILE_FAILED,
            KEY_DSL_EVAL_WRITE_NEEDS_STDIN,
            KEY_DSL_EVAL_WRITE_OPEN_FAILED,
            KEY_DSL_EVAL_WRITE_STREAM_FAILED,
            KEY_DSL_EVAL_APPEND_RESOLVE_FAILED,
            KEY_DSL_EVAL_APPEND_FAILED,
            KEY_DSL_EVAL_APPEND_NEEDS_STDIN,
            KEY_DSL_EVAL_APPEND_OPEN_FAILED,
            KEY_DSL_EVAL_APPEND_LINE_RESOLVE_FAILED,
            KEY_DSL_EVAL_REMOVE_FAILED,
            KEY_DSL_EVAL_REMOVE_PROTECTED,
            KEY_DSL_EVAL_REMOVE_MISSING,
            KEY_DSL_EVAL_REMOVE_LINK_CHANGED,
            KEY_DSL_EVAL_REMOVE_NOT_EMPTY_FAILED,
            KEY_DSL_EVAL_EXPAND_RESOLVE_FAILED,
            KEY_DSL_EVAL_EXPAND_READ_FAILED,
            KEY_DSL_EVAL_EXPAND_WRITE_FAILED,
            KEY_DSL_EVAL_EXPAND_NEEDS_STDIN,
            KEY_DSL_EVAL_INSTALL_FAILED,
            KEY_DSL_EVAL_PROMPT_NO_ANSWER,
            KEY_DSL_EVAL_PROMPT_WRITE_FAILED,
            KEY_DSL_EVAL_PROMPT_FLUSH_FAILED,
            KEY_DSL_EVAL_PROMPT_READ_FAILED,
            KEY_DSL_EVAL_PROMPT_EOF,
            KEY_DSL_EVAL_PROMPT_BIND_FAILED,
            KEY_DSL_EVAL_LIST_APPEND_FAILED,
            KEY_DSL_EVAL_INT_ARG_RESOLVE,
            KEY_DSL_EVAL_ARG_EXPAND_FAILED,
            KEY_DSL_COERCE_TYPE_MISMATCH,
            KEY_DSL_COERCE_STRING_TO_PIPE,
            KEY_DSL_COERCE_PIPE_TO_STRING,
            KEY_DSL_COERCE_CHECK_FAILED,
            KEY_DSL_EVAL_HOST_RETURN_FAILED,
            KEY_DSL_EVAL_SCOPE_UNDERFLOW,
            KEY_DSL_EVAL_REDECLARE_VAR,
            KEY_DSL_EVAL_REDECLARE_CONST,
            KEY_DSL_EVAL_NO_VAR_SCOPE,
            KEY_DSL_EVAL_CONST_MUTATION,
            KEY_DSL_EVAL_UNDECLARED_DECLARE,
            KEY_DSL_EVAL_UNDECLARED,
            KEY_DSL_EVAL_LIST_NOT_LIST,
            KEY_DSL_EVAL_LIST_VALUE_NOT_LIST,
            KEY_DSL_EVAL_LIST_ELEMENT_FAILED,
            KEY_DSL_EVAL_TEMPLATE_MISSING_KEY,
            KEY_DSL_EVAL_TEMPLATE_EMPTY_PLACEHOLDER,
            KEY_DSL_EVAL_TEMPLATE_EMPTY_ENV,
            KEY_DSL_EVAL_TEMPLATE_PLACEHOLDER_MISS,
            KEY_STD_PUMP_DOWNSTREAM_CLOSED,
            KEY_DSL_STD_PIPE_READ_FAILED,
            KEY_DSL_STD_PIPE_CREATE_FAILED,
            KEY_DSL_STD_PIPE_SPAWN_FAILED,
            KEY_DSL_STD_PIPE_READER_LOCK_POISONED,
            KEY_DSL_STD_PIPE_WRITER_LOCK_POISONED,
            KEY_DSL_STD_PUMP_NOT_UTF8,
            KEY_DSL_STD_PUMP_WRITER_LOCK_POISONED,
            KEY_DSL_STD_PUMP_WRITE_FAILED,
            KEY_DSL_STD_PUMP_SPILL_DRAIN_FAILED,
            KEY_DSL_STD_PUMP_SPILL_FAILED,
            KEY_DSL_STD_PIPE_HANDLE_SPENT,
            KEY_DSL_STD_PIPE_NEEDS_PIPE,
            KEY_DSL_STD_PIPE_CLOSE_NEEDS_SCRIPT,
            KEY_DSL_STD_ASSERT_LOCK_POISONED,
            KEY_DSL_STD_PIPE_CHUNK_READ_FAILED,
            KEY_DSL_STD_PIPE_INPUT_NOT_UTF8,
            KEY_DSL_STD_PIPE_SPILL_FAILED,
            KEY_DSL_STD_PIPE_WRITE_FAILED,
            KEY_DSL_EVAL_ORDERING_OPERAND_NEEDS_NUMERIC,
            KEY_DSL_EVAL_UNSTAGED_INT_BOUNDARY,
            KEY_DSL_EVAL_UNDEFINED_VAR,
            KEY_DSL_EVAL_KEY_NOT_FOUND,
            KEY_DSL_EVAL_INVALID_ARRAY_INDEX,
            KEY_DSL_EVAL_INDEX_OUT_OF_BOUNDS,
            KEY_DSL_EVAL_TRAVERSE_SCALAR,
            KEY_DSL_EVAL_PATH_TYPE_NEEDS_ARG,
            KEY_DSL_EVAL_PATH_TYPE_NEEDS_STRING,
            KEY_DSL_EVAL_IS_EXEC_NEEDS_ARG,
            KEY_DSL_EVAL_IS_EXEC_NEEDS_STRING,
            KEY_DSL_EVAL_PATH_WRITABLE_NEEDS_ARG,
            KEY_DSL_EVAL_PATH_WRITABLE_NEEDS_STRING,
            KEY_DSL_EVAL_PATH_RESOLVE_FAILED,
            KEY_DSL_EVAL_WORKDIR_RESOLVE_FAILED,
            KEY_DSL_EVAL_SCRATCH_MATERIALIZE_FAILED,
            KEY_DSL_EVAL_TASK_CAP_EXCEEDED,
            KEY_DSL_EVAL_WITH_IO_TTY_LIVE_PIPE,
            KEY_DSL_EVAL_WRITE_LIVE_PIPE,
            KEY_DSL_EVAL_ASYNC_ENTRY_UNAVAILABLE,
            KEY_DSL_EVAL_TASK_VAR_UNDEFINED,
            KEY_DSL_EVAL_TASK_NOT_HANDLE,
            KEY_DSL_EVAL_TASK_NOT_FOUND,
            KEY_DSL_EVAL_AWAIT_CANCELLED,
            KEY_DSL_EVAL_AWAIT_MEMBER_NOT_HANDLE,
            KEY_DSL_EVAL_AWAIT_TIMEOUT,
            KEY_DSL_EVAL_AWAIT_EXIT_STATUS,
            KEY_DSL_EVAL_AWAIT_FELL_OFF,
            KEY_DSL_EVAL_ASSERT_STDIN_OVERFLOW,
            KEY_DSL_EVAL_ASSERT_STDOUT_OVERFLOW,
            KEY_DSL_EVAL_ASSERT_NO_EXACT_CAPTURE,
            KEY_DSL_EVAL_ASSERT_HASH_MISMATCH,
            KEY_DSL_EVAL_ASSERT_HASH_MATCH,
            KEY_DSL_EVAL_ASSERT_HASH_NEEDS_STRING,
            KEY_DSL_EVAL_ASSERT_STREAM_MISMATCH,
            KEY_DSL_EVAL_ASSERT_STREAM_MISMATCH_TEXT,
            KEY_DSL_EVAL_ASSERT_STREAM_UNEXPECTED_EQUAL,
            KEY_DSL_EVAL_ASSERT_STDERR_UNSUPPORTED,
            KEY_DSL_EVAL_ASSERT_REQUIRES_EXPECTED,
            KEY_DSL_EVAL_ASSERT_VALUE_MISMATCH,
            KEY_DSL_EVAL_ASSERT_VALUE_UNEXPECTED_EQUAL,
            KEY_DSL_EVAL_ASSERT_PIPE_MISMATCH,
            KEY_DSL_EVAL_ASSERT_PIPE_MISMATCH_TEXT,
            KEY_DSL_EVAL_ASSERT_PIPE_UNEXPECTED_EQUAL,
            KEY_DSL_EVAL_ASSERT_CONTAINS_STR_MISMATCH,
            KEY_DSL_EVAL_ASSERT_CONTAINS_VALUE_MISMATCH,
            KEY_DSL_EVAL_ASSERT_CONTAINS_MISSING,
            KEY_DSL_EVAL_ASSERT_CONTAINS_NEEDS_HAYSTACK,
            KEY_DSL_EVAL_ASSERT_CONTAINS_EMITTED_MISMATCH,
            KEY_DSL_EVAL_ASSERT_CONTAINS_PIPE_MISMATCH,
            KEY_EVAL_ASYNC_CANCELLED,
            KEY_EVAL_ASYNC_THREAD_PANICKED,
            KEY_DSL_EVAL_MATH_STACK_UNDERFLOW,
            KEY_DSL_EVAL_MATH_STACK_LEN,
            KEY_DSL_EVAL_ARITH_OVERFLOW_DIV_ZERO,
            KEY_DSL_EVAL_ARITH_OPERAND_NEEDS_NUMERIC,
            KEY_DSL_EVAL_MOD_OPERAND_NEEDS_INT,
            KEY_DSL_EVAL_FLOAT_DIV_ZERO,
            KEY_DSL_EVAL_NON_FINITE_RESULT,
            KEY_DSL_EVAL_NEG_OVERFLOW,
            KEY_DSL_EVAL_NEG_NEEDS_NUMERIC,
            KEY_DSL_EVAL_CONDITION_NEEDS_BOOL,
            KEY_DSL_EVAL_NOT_NEEDS_BOOL,
            KEY_DSL_EVAL_EXPECTED_INT,
            KEY_DSL_EVAL_DISPATCH_FAILED,
            KEY_DSL_EVAL_STREAM_WRITE_FAILED,
            KEY_DSL_EVAL_PIPE_ASSERTION_READ_FAILED,
            KEY_DSL_EVAL_WITH_IO_UNEXPANDED,
            KEY_DSL_EVAL_WITH_IO_GEOMETRY_NEEDS_TTY,
            KEY_DSL_EVAL_WITH_IO_TTY_NO_STDERR,
            KEY_DSL_EVAL_WITH_IO_TTY_NEEDS_RUN,
            KEY_DSL_EVAL_WITH_IO_DUPLICATE_STREAM,
            KEY_DSL_EVAL_PIPE_HANDLE_MISMATCH,
            KEY_DSL_EVAL_SNAPSHOT_CONTEXT,
            KEY_DSL_EVAL_ASYNC_EXIT_STATUS,
            KEY_DSL_EVAL_FLOW_CROSSES_REMOTE,
            KEY_DSL_EVAL_STDIN_LOCK_FAILED,
            KEY_DSL_EVAL_STDIN_READ_FAILED,
            KEY_DSL_EVAL_BREAK_OUTSIDE_LOOP,
            KEY_DSL_EVAL_CONTINUE_OUTSIDE_LOOP,
            KEY_DSL_EVAL_CAPTURE_FLOW_OUTSIDE_LOOP,
            KEY_DSL_EVAL_CAPTURE_RETURN_OUTSIDE_FUNCTION,
            KEY_DSL_EVAL_BLOCK_FLOW_CROSSES_BLOCK,
            KEY_DSL_EVAL_ASYNC_FLOW_CROSSES_ASYNC,
            KEY_DSL_EVAL_CAPTURE_WITH_IO_STDOUT,
            KEY_DSL_EVAL_CAPTURE_NOT_UTF8,
            KEY_DSL_EVAL_FOR_NEEDS_KEY_VALUE,
            KEY_DSL_EVAL_FOR_MAP_KEY_TYPE,
            KEY_DSL_EVAL_FOR_NEEDS_LIST_OR_MAP,
            KEY_DSL_STD_UNKNOWN_TYPE,
            KEY_DSL_STD_CONTAINS_NEEDLE_TYPE,
            KEY_DSL_STD_CONTAINS_HAYSTACK_TYPE,
            KEY_DSL_STD_LEN_UNEXPECTED_TYPE,
            KEY_DSL_STD_SEMAPHORE_NEEDS_POSITIVE,
            KEY_DSL_STD_BOOL_NEEDS_BOOL_OR_STRING,
            KEY_DSL_STD_BOOL_CANNOT_COERCE,
            KEY_DSL_STD_PATH_ABS_FAILED,
            KEY_DSL_STD_PATH_BASE_FAILED,
            KEY_DSL_STD_PATH_DIR_FAILED,
            KEY_DSL_STD_PATH_REL_FAILED,
            KEY_DSL_STD_SHELL_SPLIT_FAILED,
            KEY_DSL_STD_PARSE_ARGS_ARITY,
            KEY_DSL_STD_PARSE_ARGS_BOOL_FLAG,
            KEY_DSL_STD_PARSE_ARGS_BOOL_TYPE,
            KEY_DSL_STD_PARSE_ARGS_NEEDS_VALUE,
            KEY_DSL_STD_PARSE_ARGS_EXPECTS_INT,
            KEY_DSL_STD_PARSE_ARGS_EXPECTS_FLOAT,
            KEY_DSL_STD_PARSE_ARGS_NOT_UTF8,
            KEY_DSL_STD_PARSE_ARGS_LEX_ERROR,
            KEY_DSL_STD_PARSE_ARGS_SCHEMA_FLAG_EMPTY,
            KEY_DSL_STD_PARSE_ARGS_DUPLICATE_FLAG,
            KEY_DSL_STD_PARSE_ARGS_MISSING_FLAG,
            KEY_DSL_STD_PARSE_ARGS_UNKNOWN_FLAG,
            KEY_DSL_STD_PARSE_ARGS_SCHEMA_TYPE,
            KEY_DSL_STD_PARSE_ARGS_SCHEMA_SHAPE,
            KEY_DSL_STD_PARSE_ARGS_SCHEMA_FIELD_TYPE,
            KEY_DSL_STD_PARSE_ARGS_ARG_SHAPE,
            KEY_DSL_STD_PARSE_FLAGS_ARITY,
            KEY_DSL_STD_PARSE_FLAGS_POSITIONAL,
            KEY_DSL_STD_PARSE_POSITIONALS_ARITY,
            KEY_DSL_STD_PARSE_BYTE_COUNT_NEGATIVE,
            KEY_DSL_STD_PARSE_BYTE_COUNT_INTEGRAL,
            KEY_DSL_STD_PARSE_BYTE_COUNT_SHAPE,
            KEY_DSL_STD_PARSE_BYTE_COUNT_RANGE,
            KEY_DSL_STD_INT_NON_INTEGER_FLOAT,
            KEY_DSL_STD_INT_BAD_STRING,
            KEY_DSL_STD_INT_BAD_TYPE,
            KEY_DSL_STD_FLOAT_NON_FINITE_FLOAT,
            KEY_DSL_STD_FLOAT_BAD_STRING,
            KEY_DSL_STD_FLOAT_NON_FINITE_STRING,
            KEY_DSL_STD_FLOAT_BAD_TYPE,
            KEY_DSL_STD_FORMAT_BYTE_COUNT_NEGATIVE,
            KEY_DSL_STD_FORMAT_DURATION_NEGATIVE,
            KEY_DSL_STD_PARSE_DURATION_RANGE,
            KEY_DSL_STD_TO_JSON_NON_FINITE_FLOAT,
            KEY_DSL_STD_TO_JSON_UNENCODABLE,
            KEY_DSL_STD_TO_JSON_ENCODE_FAILED,
            KEY_DSL_STD_BASE64_ENCODE_NEEDS_STRING,
            KEY_DSL_STD_BASE64_DECODE_NEEDS_STRING,
            KEY_DSL_STD_BASE64_DECODE_FAILED,
            KEY_DSL_STD_BASE64_DECODE_NOT_UTF8,
            KEY_DSL_STD_LOAD_TOML_NEEDS_ARG,
            KEY_DSL_STD_LOAD_TOML_NEEDS_STRING,
            KEY_DSL_STD_LOAD_TOML_RESOLVE_FAILED,
            KEY_DSL_STD_LOAD_TOML_READ_FAILED,
            KEY_DSL_STD_LOAD_TOML_NOT_UTF8,
            KEY_DSL_STD_TOML_PARSE_FAILED,
            KEY_DSL_STD_PARSE_TOML_NEEDS_STRING,
            KEY_DSL_STD_LOAD_JSON_NEEDS_ARG,
            KEY_DSL_STD_LOAD_JSON_NEEDS_STRING,
            KEY_DSL_STD_LOAD_JSON_RESOLVE_FAILED,
            KEY_DSL_STD_LOAD_JSON_READ_FAILED,
            KEY_DSL_STD_LOAD_JSON_NOT_UTF8,
            KEY_DSL_STD_JSON_PARSE_FAILED,
            KEY_DSL_STD_PARSE_JSON_NEEDS_STRING,
            KEY_DSL_STD_CARGO_WORKSPACE_NO_WORKSPACE,
            KEY_DSL_STD_CARGO_WORKSPACE_MANIFEST_FAILED,
            KEY_DSL_STD_CARGO_WORKSPACE_INVALID_SHAPE,
            KEY_DSL_STD_CARGO_WORKSPACE_INVALID_ENTRY,
            KEY_DSL_STD_CARGO_WORKSPACE_GLOB_FAILED,
            KEY_DSL_STD_CARGO_PACKAGE_NOT_FOUND,
            KEY_DSL_STD_CARGO_PACKAGE_AMBIGUOUS,
            KEY_DSL_STD_GLOB_NEEDS_ARG,
            KEY_DSL_STD_GLOB_NEEDS_STRING,
            KEY_DSL_STD_GLOB_RESOLVE_FAILED,
            KEY_DSL_STD_GLOB_LIST_FAILED,
            KEY_DSL_STD_HAS_KEY_NEEDS_MAP,
            KEY_DSL_STD_MAP_SET_NEEDS_MAP,
            KEY_DSL_STD_MAP_SET_DUPLICATE,
            KEY_DSL_STD_MAP_GET_NON_MAP_INTERMEDIATE,
            KEY_DSL_STD_MERGE_MAPS_NEEDS_LIST,
            KEY_DSL_STD_MERGE_MAPS_NEEDS_MAP,
            KEY_DSL_STD_MERGE_MAPS_DUPLICATE,
            KEY_DSL_STD_TEXT_INVALID_PATTERN,
            KEY_DSL_STD_TEXT_NEEDS_SEARCH,
            KEY_DSL_STD_TEXT_NEEDS_NEEDLE,
            KEY_DSL_STD_TEXT_NEEDS_ONE_BASED_START,
            KEY_DSL_STD_TEXT_NEEDS_ORDERED_RANGE,
            KEY_DSL_STD_PIPE_NEEDS_STEP_IO,
            KEY_DSL_JSON_HANDLE_NEEDS_OBJECT,
            KEY_DSL_JSON_HANDLE_EXACT_SHAPE,
            KEY_DSL_JSON_HANDLE_TASK_ID_POSITIVE,
            KEY_DSL_JSON_HANDLE_ENCODE_NEEDS_HANDLE,
            KEY_DSL_IMPORT_CONST_FORWARD_FAILED,
            KEY_DSL_IMPORT_FLOW_CROSSES_BOUNDARY,
            KEY_DSL_FUNC_ZERO_VALUE_MISSING,
            KEY_DSL_FUNC_SHADOW_RESERVED,
            KEY_DSL_FUNC_DUPLICATE_IN_SCOPE,
            KEY_DSL_FUNC_EXPORT_UNKNOWN,
            KEY_DSL_FUNC_PLACEHOLDER_UNKNOWN,
            KEY_DSL_FUNC_DESCRIBE_UNQUALIFIED,
            KEY_DSL_FUNC_UNKNOWN,
            KEY_DSL_MCP_EXPORT_TYPE_UNKNOWN,
            KEY_DSL_MCP_BREAK_OUTSIDE_LOOP,
            KEY_DSL_MCP_CONTINUE_OUTSIDE_LOOP,
            KEY_DSL_MCP_RETURN_OUTSIDE_FUNCTION,
            KEY_DSL_MCP_UNKNOWN_TOOL,
            KEY_DSL_MCP_CALL_FAILED,
            KEY_DSL_IMPORT_CYCLE,
            KEY_DSL_IMPORT_DEPTH_LIMIT,
            KEY_DSL_IMPORT_NOT_FOUND,
            KEY_DSL_IMPORT_CANNOT_RESOLVE,
            KEY_DSL_IMPORT_CANNOT_READ,
            KEY_DSL_IMPORT_BAD_UTF8,
            KEY_DSL_IMPORT_MISSING_EXPORT,
            KEY_DSL_IMPORT_UNKNOWN_MEMBER,
            KEY_DSL_IMPORT_UNKNOWN_TYPE,
            KEY_DSL_IMPORT_FAILED_VALIDATION,
            KEY_DSL_IMPORT_STATEFUL_HARVEST,
            KEY_DSL_IMPORT_UNKNOWN_FUNCTION,
            KEY_DSL_IMPORT_TYPE_COLLISION,
            KEY_DSL_IMPORT_CONST_NO_ALIAS,
            KEY_DSL_IMPORT_CONST_HINTED,
            KEY_DSL_IMPORT_CONST_UNKNOWN,
            KEY_DSL_IMPORT_CONST_UNINITIALIZED,
            KEY_DSL_IMPORT_CONST_IS_LET,
        ];
        keys.sort_unstable();
        let before = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), before, "every owned key is distinct");
        assert_eq!(
            keys.len(),
            379,
            "all three hundred seventy nine owned keys are listed"
        );
    }

    fn field(diag: &Diagnostic, name: &str) -> String {
        diag.fields()
            .get(name)
            .unwrap_or_else(|| panic!("missing field {name}"))
            .clone()
    }

    #[test]
    fn func_arg_messages_render_at_owner() {
        let diag = func_arg_arity_exact("F", 2, 3);
        assert_eq!(diag.key(), KEY_DSL_FUNC_ARG_ARITY_EXACT);
        assert_eq!(diag.message(), "F() expects 2 argument(s), got 3");
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "expected"), "2");
        assert_eq!(field(&diag, "got"), "3");

        let diag = func_arg_arity_range("F", 1, 2, 3);
        assert_eq!(diag.key(), KEY_DSL_FUNC_ARG_ARITY_RANGE);
        assert_eq!(diag.message(), "F() expects 1 to 2 argument(s), got 3");
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "min"), "1");
        assert_eq!(field(&diag, "max"), "2");
        assert_eq!(field(&diag, "got"), "3");

        let diag = func_arg_must_be_string("F", "p");
        assert_eq!(diag.key(), KEY_DSL_FUNC_ARG_MUST_BE_STRING);
        assert_eq!(diag.message(), "F() argument `$p` must be a STRING");
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "param"), "p");

        let diag = func_arg_must_be_one_of("F", "p", &["a", "b"], "c");
        assert_eq!(diag.key(), KEY_DSL_FUNC_ARG_MUST_BE_ONE_OF);
        assert_eq!(
            diag.message(),
            "F() argument `$p` must be one of: a, b, got \"c\""
        );
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "param"), "p");
        assert_eq!(field(&diag, "allowed"), "a, b");
        assert_eq!(field(&diag, "got"), "c");

        let diag = func_arg_must_be_finite("F", "p", f64::INFINITY);
        assert_eq!(diag.key(), KEY_DSL_FUNC_ARG_MUST_BE_FINITE);
        assert_eq!(
            diag.message(),
            "F() argument `$p` must be finite, found FLOAT (inf)"
        );
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "param"), "p");
        assert_eq!(field(&diag, "value"), "inf");

        let diag = func_arg_must_be_bool("F", "p", "x");
        assert_eq!(diag.key(), KEY_DSL_FUNC_ARG_MUST_BE_BOOL);
        assert_eq!(
            diag.message(),
            "F() argument `$p` must be a Bool, found \"x\""
        );
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "param"), "p");
        assert_eq!(field(&diag, "got"), "x");

        let diag = func_arg_must_be_bool_or_string("F", "p", &Value::string("x".to_string()));
        assert_eq!(diag.key(), KEY_DSL_FUNC_ARG_MUST_BE_BOOL_OR_STRING);
        assert_eq!(
            diag.message(),
            "F() argument `$p` must be a Bool or String, found STRING(\"x\")"
        );
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "param"), "p");
        assert_eq!(field(&diag, "got"), "STRING(\"x\")");

        let diag = func_arg_must_be_pipe("F", "p", "STRING");
        assert_eq!(diag.key(), KEY_DSL_FUNC_ARG_MUST_BE_PIPE);
        assert_eq!(
            diag.message(),
            "F() argument `$p` must be a PIPE, got STRING"
        );
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "param"), "p");
        assert_eq!(field(&diag, "got"), "STRING");

        let diag = func_arg_must_be_semaphore("F", "p", "STRING");
        assert_eq!(diag.key(), KEY_DSL_FUNC_ARG_MUST_BE_SEMAPHORE);
        assert_eq!(
            diag.message(),
            "F() argument `$p` must be a SEMAPHORE, got STRING"
        );
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "param"), "p");
        assert_eq!(field(&diag, "got"), "STRING");

        let diag = func_arg_must_be_handle("F", "p", "STRING");
        assert_eq!(diag.key(), KEY_DSL_FUNC_ARG_MUST_BE_HANDLE);
        assert_eq!(
            diag.message(),
            "F() argument `$p` must be a HANDLE, got STRING"
        );
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "param"), "p");
        assert_eq!(field(&diag, "got"), "STRING");

        let diag = func_arg_expects_custom("F", "p", "T", "STRING");
        assert_eq!(diag.key(), KEY_DSL_FUNC_ARG_EXPECTS_CUSTOM);
        assert_eq!(
            diag.message(),
            "F() argument `$p` expects a T value, got STRING"
        );
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "param"), "p");
        assert_eq!(field(&diag, "expected"), "T");
        assert_eq!(field(&diag, "got"), "STRING");
    }

    #[test]
    fn eval_call_messages_render_at_owner() {
        use std::error::Error as _;

        let diag = eval_call_unknown("F", "");
        assert_eq!(diag.key(), KEY_DSL_EVAL_CALL_UNKNOWN);
        assert_eq!(diag.message(), "unknown function `F`");
        assert_eq!(field(&diag, "name"), "F");
        assert_eq!(field(&diag, "hint"), "");

        let diag = eval_call_unknown("F", " (did you mean `X`?)");
        assert_eq!(diag.message(), "unknown function `F` (did you mean `X`?)");
        assert_eq!(field(&diag, "hint"), " (did you mean `X`?)");

        let diag = eval_call_unknown_rpn("F", "");
        assert_eq!(diag.key(), KEY_DSL_EVAL_CALL_UNKNOWN_RPN);
        assert_eq!(diag.message(), "unknown function F");
        assert_eq!(field(&diag, "name"), "F");
        assert_eq!(field(&diag, "hint"), "");

        let inner = func_arg_must_be_string("G", "q");
        let diag = eval_call_failed("F", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_CALL_FAILED);
        assert_eq!(diag.message(), "function `F` failed");
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "reason"), inner.message());
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_FUNC_ARG_MUST_BE_STRING);

        let diag = eval_call_recursion_limit("BOOM");
        assert_eq!(diag.key(), KEY_DSL_EVAL_CALL_RECURSION_LIMIT);
        assert_eq!(
            diag.message(),
            "recursion depth limit exceeded in FUNC BOOM"
        );
        assert_eq!(field(&diag, "function"), "BOOM");

        let diag = eval_call_arity_exact("F", 1, 0);
        assert_eq!(diag.key(), KEY_DSL_EVAL_CALL_ARITY_EXACT);
        assert_eq!(diag.message(), "F() expects 1 argument(s), got 0");
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "expected"), "1");
        assert_eq!(field(&diag, "got"), "0");

        let diag = eval_call_arity_range("F", 1, 2, 3);
        assert_eq!(diag.key(), KEY_DSL_EVAL_CALL_ARITY_RANGE);
        assert_eq!(diag.message(), "F() expects 1 to 2 argument(s), got 3");
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "min"), "1");
        assert_eq!(field(&diag, "max"), "2");
        assert_eq!(field(&diag, "got"), "3");

        let diag = eval_call_missing_param("p", "F");
        assert_eq!(diag.key(), KEY_DSL_EVAL_CALL_MISSING_PARAM);
        assert_eq!(
            diag.message(),
            "internal error: missing non-optional param `$p` in F()"
        );
        assert_eq!(field(&diag, "param"), "p");
        assert_eq!(field(&diag, "function"), "F");

        let inner = func_arg_must_be_string("G", "q");
        let expected_reason = inner.to_string();
        let inner_key = inner.key().to_string();
        let diag = eval_call_zero_value_failed("F", "p", inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_CALL_ZERO_VALUE_FAILED);
        assert_eq!(
            diag.message(),
            "function `F` optional param `$p` has no zero value"
        );
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "param"), "p");
        assert_eq!(field(&diag, "reason"), expected_reason);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), inner_key);

        let diag = eval_call_flow_crosses_func(3, "BREAK", "F");
        assert_eq!(diag.key(), KEY_DSL_EVAL_CALL_FLOW_CROSSES_FUNC);
        assert_eq!(
            diag.message(),
            "step 3: BREAK cannot cross function boundary (in F())"
        );
        assert_eq!(field(&diag, "step"), "3");
        assert_eq!(field(&diag, "flow"), "BREAK");
        assert_eq!(field(&diag, "function"), "F");
    }

    #[test]
    fn eval_bind_messages_render_at_owner() {
        let diag = eval_bind_unexecuted_import("v");
        assert_eq!(diag.key(), KEY_DSL_EVAL_BIND_UNEXECUTED_IMPORT);
        assert_eq!(
            diag.message(),
            "LET $v depends on an import that did not execute: the prebound type names a skipped import, so the declaration fails closed instead of binding under the wrong type"
        );
        assert_eq!(field(&diag, "var"), "v");

        let diag = eval_bind_unexecuted_func_param("F", "p");
        assert_eq!(diag.key(), KEY_DSL_EVAL_BIND_UNEXECUTED_FUNC_PARAM);
        assert_eq!(
            diag.message(),
            "FUNC F parameter $p depends on an import that did not execute: the prebound type names a skipped import, so the definition fails closed instead of registering under the wrong type"
        );
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "var"), "p");

        let diag = eval_bind_unexecuted_func_return("F");
        assert_eq!(diag.key(), KEY_DSL_EVAL_BIND_UNEXECUTED_FUNC_RETURN);
        assert_eq!(
            diag.message(),
            "FUNC F return type depends on an import that did not execute: the prebound type names a skipped import, so the definition fails closed instead of registering under the wrong type"
        );
        assert_eq!(field(&diag, "function"), "F");
    }

    #[test]
    fn eval_task_isolation_messages_render_at_owner() {
        let diag = eval_cancel_gone("t");
        assert_eq!(diag.key(), KEY_DSL_EVAL_CANCEL_GONE);
        assert_eq!(
            diag.message(),
            "CANCEL: task '$t' has already been awaited or does not exist"
        );
        assert_eq!(field(&diag, "var"), "t");

        let diag = eval_cancel_already("t");
        assert_eq!(diag.key(), KEY_DSL_EVAL_CANCEL_ALREADY);
        assert_eq!(diag.message(), "CANCEL: task '$t' was already cancelled");
        assert_eq!(field(&diag, "var"), "t");

        let diag = eval_timeout_deadline("5s");
        assert_eq!(diag.key(), KEY_DSL_EVAL_TIMEOUT_DEADLINE);
        assert_eq!(diag.message(), "TIMEOUT after 5s — deadline exceeded");
        assert_eq!(field(&diag, "budget"), "5s");

        let diag = eval_inside_isolated();
        assert_eq!(diag.key(), KEY_DSL_EVAL_INSIDE_ISOLATED);
        assert_eq!(diag.message(), "inside ISOLATED block");
        assert!(diag.fields().is_empty());

        let diag = eval_isolated_outside_allowlist();
        assert_eq!(diag.key(), KEY_DSL_EVAL_ISOLATED_OUTSIDE_ALLOWLIST);
        assert_eq!(diag.message(), "isolated allowlist outside ISOLATED");
        assert!(diag.fields().is_empty());

        let diag = eval_placeholder_miss_text("missing $x");
        assert_eq!(diag.key(), KEY_DSL_EVAL_PLACEHOLDER_MISS_TEXT);
        assert_eq!(diag.message(), "missing $x");
        assert_eq!(field(&diag, "reason"), "missing $x");
    }

    #[test]
    fn eval_remote_messages_render_at_owner() {
        let diag = eval_remote_copy_outside_guest();
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_COPY_OUTSIDE_GUEST);
        assert_eq!(
            diag.message(),
            "COPY --from-host and --to-host execute only inside a remote guest session"
        );
        assert!(diag.fields().is_empty());

        let err = std::io::Error::other("boom");
        let diag = eval_remote_rewind_failed(&err);
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_REWIND_FAILED);
        assert_eq!(diag.message(), "transfer stage rewind failed: boom");
        assert_eq!(field(&diag, "reason"), "boom");

        let err = std::io::Error::other("boom");
        let diag = eval_remote_push_file_read_failed(&err);
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_PUSH_FILE_READ_FAILED);
        assert_eq!(diag.message(), "REMOTE push file read failed: boom");
        assert_eq!(field(&diag, "reason"), "boom");

        let err = std::io::Error::other("boom");
        let diag = eval_remote_push_file_write_failed(&err);
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_PUSH_FILE_WRITE_FAILED);
        assert_eq!(diag.message(), "REMOTE push file write failed: boom");
        assert_eq!(field(&diag, "reason"), "boom");

        let diag = eval_remote_unknown_var("g", "x");
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_UNKNOWN_VAR);
        assert_eq!(diag.message(), "REMOTE 'g' uses unknown variable $x");
        assert_eq!(field(&diag, "target"), "g");
        assert_eq!(field(&diag, "var"), "x");

        let diag = eval_remote_unrenderable_var("x", "INT", "g");
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_UNRENDERABLE_VAR);
        assert_eq!(
            diag.message(),
            "cannot pass $x: INT into REMOTE 'g' (pass bytes via WITH_IO, files via the workspace)"
        );
        assert_eq!(field(&diag, "var"), "x");
        assert_eq!(field(&diag, "actual"), "INT");
        assert_eq!(field(&diag, "target"), "g");
    }

    #[test]
    fn eval_remote_fetch_messages_render_at_owner() {
        let diag = eval_remote_unknown_env("g", "K");
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_UNKNOWN_ENV);
        assert_eq!(diag.message(), "REMOTE 'g' uses unknown env K");
        assert_eq!(field(&diag, "target"), "g");
        assert_eq!(field(&diag, "env"), "K");

        let diag = eval_remote_fetch_missing("host/a.txt", None);
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_FETCH_MISSING);
        assert_eq!(diag.message(), "REMOTE fetch source missing: host/a.txt");
        assert_eq!(field(&diag, "rel"), "host/a.txt");
        assert!(!diag.fields().contains_key("reason"));

        let inner = eval_remote_fetch_no_file_name("host/a.txt");
        let diag = eval_remote_fetch_missing("host/a.txt", Some(&inner));
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_FETCH_MISSING);
        assert_eq!(
            diag.message(),
            "REMOTE fetch source missing: host/a.txt (REMOTE fetch source has no file name: host/a.txt)"
        );
        assert_eq!(field(&diag, "rel"), "host/a.txt");
        assert_eq!(
            field(&diag, "reason"),
            "REMOTE fetch source has no file name: host/a.txt"
        );

        let diag = eval_remote_fetch_entry_cap("host/a.txt", 7);
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_FETCH_ENTRY_CAP);
        assert_eq!(
            diag.message(),
            "REMOTE fetch hit the 7 entry cap: host/a.txt names too many paths"
        );
        assert_eq!(field(&diag, "rel"), "host/a.txt");
        assert_eq!(field(&diag, "cap"), "7");

        let diag = eval_remote_fetch_no_file_name("host/a.txt");
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_FETCH_NO_FILE_NAME);
        assert_eq!(
            diag.message(),
            "REMOTE fetch source has no file name: host/a.txt"
        );
        assert_eq!(field(&diag, "rel"), "host/a.txt");

        let diag = eval_remote_no_session("g");
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_NO_SESSION);
        assert_eq!(
            diag.message(),
            "REMOTE 'g' has no registered session (bind it with --remote g=\"<command>\")"
        );
        assert_eq!(field(&diag, "target"), "g");

        let diag = eval_remote_exit_status("g", 3);
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_EXIT_STATUS);
        assert_eq!(diag.message(), "REMOTE 'g' exited with code 3");
        assert_eq!(field(&diag, "target"), "g");
        assert_eq!(field(&diag, "code"), "3");
    }

    #[test]
    fn eval_remote_push_messages_render_at_owner() {
        let diag = eval_remote_transport_failed("g");
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_TRANSPORT_FAILED);
        assert_eq!(diag.message(), "REMOTE 'g' transport failed");
        assert_eq!(field(&diag, "target"), "g");

        let inner = eval_remote_fetch_no_file_name("host/a.txt");
        let diag = eval_remote_push_destination_escapes("link/l", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_PUSH_DESTINATION_ESCAPES);
        assert_eq!(
            diag.message(),
            "REMOTE push symlink destination \"link/l\" escapes the workspace: REMOTE fetch source has no file name: host/a.txt"
        );
        assert_eq!(field(&diag, "rel"), "link/l");
        assert_eq!(
            field(&diag, "reason"),
            "REMOTE fetch source has no file name: host/a.txt"
        );

        let diag = eval_remote_push_target_outside("link/l", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_PUSH_TARGET_OUTSIDE);
        assert_eq!(
            diag.message(),
            "REMOTE push symlink \"link/l\" points outside the workspace: REMOTE fetch source has no file name: host/a.txt"
        );
        assert_eq!(field(&diag, "rel"), "link/l");
        assert_eq!(
            field(&diag, "reason"),
            "REMOTE fetch source has no file name: host/a.txt"
        );

        let diag = eval_remote_push_symlink_over_dir("link/l");
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOTE_PUSH_SYMLINK_OVER_DIR);
        assert_eq!(
            diag.message(),
            "REMOTE sync-back cannot replace directory \"link/l\" with a symlink"
        );
        assert_eq!(field(&diag, "rel"), "link/l");
    }

    #[test]
    fn eval_run_messages_render_at_owner() {
        let diag = eval_run_cancelled("echo hi");
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_CANCELLED);
        assert_eq!(diag.message(), "RUN echo hi interrupted by cancellation");
        assert_eq!(field(&diag, "command"), "echo hi");

        let diag = eval_run_argv_cancelled(&["echo".to_string()]);
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_ARGV_CANCELLED);
        assert_eq!(diag.message(), "RUN [\"echo\"] interrupted by cancellation");
        assert_eq!(field(&diag, "argv"), "[\"echo\"]");

        let diag = eval_run_unexpected_capture("echo hi");
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_UNEXPECTED_CAPTURE);
        assert_eq!(diag.message(), "RUN echo hi unexpectedly captured output");
        assert_eq!(field(&diag, "command"), "echo hi");

        let diag = eval_run_argv_unexpected_capture(&["echo".to_string()]);
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_ARGV_UNEXPECTED_CAPTURE);
        assert_eq!(
            diag.message(),
            "RUN [\"echo\"] unexpectedly captured output"
        );
        assert_eq!(field(&diag, "argv"), "[\"echo\"]");

        let status = oxdock_sys_test_utils::exit_status_from_code(1);
        let diag = eval_run_exit_status("echo hi", &status);
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_EXIT_STATUS);
        assert_eq!(diag.message(), "RUN echo hi exited with status 1");
        assert_eq!(field(&diag, "command"), "echo hi");
        assert_eq!(field(&diag, "code"), "1");
        assert!(!diag.fields().contains_key("status"));

        let diag = eval_run_argv_exit_status(&["echo".to_string()], &status);
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_ARGV_EXIT_STATUS);
        assert_eq!(diag.message(), "RUN [\"echo\"] exited with status 1");
        assert_eq!(field(&diag, "argv"), "[\"echo\"]");
        assert_eq!(field(&diag, "code"), "1");
        assert!(!diag.fields().contains_key("status"));

        let diag = eval_run_needs_program("echo hi");
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_NEEDS_PROGRAM);
        assert_eq!(diag.message(), "RUN echo hi needs at least a program");
        assert_eq!(field(&diag, "command"), "echo hi");

        let diag = eval_run_pty_exit_status("echo hi", 3);
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_PTY_EXIT_STATUS);
        assert_eq!(diag.message(), "RUN echo hi exited with status 3");
        assert_eq!(field(&diag, "command"), "echo hi");
        assert_eq!(field(&diag, "code"), "3");

        let diag = eval_run_exec_requires_arg();
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);
        assert_eq!(
            diag.message(),
            "RUN exec form requires at least one argument"
        );
        assert!(diag.fields().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn eval_run_exit_status_signal_carries_status_field_at_owner() {
        use std::os::unix::process::ExitStatusExt;
        let status = std::process::ExitStatus::from_raw(9);
        assert_eq!(status.code(), None);
        for diag in [
            eval_run_exit_status("echo hi", &status),
            eval_run_argv_exit_status(&["echo".to_string()], &status),
        ] {
            assert!(diag.fields().contains_key("status"));
            assert!(!diag.fields().contains_key("code"));
        }
    }

    #[test]
    fn eval_spawn_pipe_sleep_messages_render_at_owner() {
        let utf8_err = String::from_utf8(vec![0xff]).unwrap_err();
        let diag = eval_pipe_not_utf8("ASSERT", &utf8_err);
        assert_eq!(diag.key(), KEY_DSL_EVAL_PIPE_NOT_UTF8);
        assert_eq!(field(&diag, "verb"), "ASSERT");
        assert_eq!(field(&diag, "reason"), utf8_err.to_string());
        assert_eq!(
            diag.message(),
            format!("ASSERT pipe content is not UTF-8: {utf8_err}")
        );

        let inner = eval_run_exec_requires_arg();
        let diag = eval_run_spawn_failed("echo hi", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_SPAWN_FAILED);
        assert_eq!(
            diag.message(),
            "RUN echo hi: RUN exec form requires at least one argument"
        );
        assert_eq!(field(&diag, "command"), "echo hi");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );

        let diag = eval_run_argv_spawn_failed(&["echo".to_string()], &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_ARGV_SPAWN_FAILED);
        assert_eq!(
            diag.message(),
            "RUN [\"echo\"]: RUN exec form requires at least one argument"
        );
        assert_eq!(field(&diag, "argv"), "[\"echo\"]");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );

        let diag = eval_run_exec_pipe_arg(3);
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_EXEC_PIPE_ARG);
        assert_eq!(
            diag.message(),
            "RUN exec form element 3: cannot pass PIPE as a command argument: pipes carry streams between steps, not text. Capture the producing step's output with LET $var: STRING = ... instead."
        );
        assert_eq!(field(&diag, "index"), "3");

        let diag = eval_run_exec_semaphore_arg(0);
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_EXEC_SEMAPHORE_ARG);
        assert_eq!(
            diag.message(),
            "RUN exec form element 0: cannot pass SEMAPHORE as a command argument: semaphores coordinate task access between steps, not text."
        );
        assert_eq!(field(&diag, "index"), "0");

        let diag = eval_run_exec_permit_arg(1);
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_EXEC_PERMIT_ARG);
        assert_eq!(
            diag.message(),
            "RUN exec form element 1: cannot pass PERMIT as a command argument: permits grant scoped task access, not text."
        );
        assert_eq!(field(&diag, "index"), "1");

        let diag = eval_run_list_in_shell();
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_LIST_IN_SHELL);
        assert_eq!(
            diag.message(),
            "cannot expand LIST value in shell-form RUN: joining elements with spaces loses word boundaries and exposes shell metacharacters. Use RUN [\"cmd\", $list, ...] for direct argv, LIST_APPEND to extend the list, or STD::SHELL_JOIN_ARGS($list) to build shell text explicitly."
        );
        assert!(diag.fields().is_empty());

        let diag = eval_run_exec_element_needs_string("map", 2);
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_EXEC_ELEMENT_NEEDS_STRING);
        assert_eq!(
            diag.message(),
            "RUN exec form element 2 must be a string, got map"
        );
        assert_eq!(field(&diag, "got"), "map");
        assert_eq!(field(&diag, "index"), "2");

        let diag = eval_sleep_cancelled();
        assert_eq!(diag.key(), KEY_DSL_EVAL_SLEEP_CANCELLED);
        assert_eq!(diag.message(), "SLEEP interrupted by cancellation");
        assert!(diag.fields().is_empty());
    }

    #[test]
    fn eval_copy_symlink_messages_render_at_owner() {
        use std::error::Error as _;
        let inner = eval_run_exec_requires_arg();
        let diag = eval_copy_failed("a", "b", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_COPY_FAILED);
        assert_eq!(
            diag.message(),
            "COPY a b: RUN exec form requires at least one argument"
        );
        assert_eq!(field(&diag, "from"), "a");
        assert_eq!(field(&diag, "to"), "b");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );

        let diag = eval_copy_git_failed("r1", "a", "b", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_COPY_GIT_FAILED);
        assert_eq!(
            diag.message(),
            "COPY_GIT r1 a b: RUN exec form requires at least one argument"
        );
        assert_eq!(field(&diag, "rev"), "r1");
        assert_eq!(field(&diag, "from"), "a");
        assert_eq!(field(&diag, "to"), "b");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );

        let diag = eval_copy_no_file_name("a");
        assert_eq!(diag.key(), KEY_DSL_EVAL_COPY_NO_FILE_NAME);
        assert_eq!(diag.message(), "COPY source has no file name: a");
        assert_eq!(field(&diag, "path"), "a");

        let diag = eval_copy_destination_escapes("a", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_COPY_DESTINATION_ESCAPES);
        assert_eq!(
            diag.message(),
            "COPY destination escapes root: a: RUN exec form requires at least one argument"
        );
        assert_eq!(field(&diag, "path"), "a");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );

        let diag = eval_symlink_failed("a", "b", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_SYMLINK_FAILED);
        assert_eq!(diag.message(), "SYMLINK a b");
        assert_eq!(field(&diag, "from"), "a");
        assert_eq!(field(&diag, "to"), "b");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_symlink_no_file_name("a");
        assert_eq!(diag.key(), KEY_DSL_EVAL_SYMLINK_NO_FILE_NAME);
        assert_eq!(diag.message(), "SYMLINK source has no file name: a");
        assert_eq!(field(&diag, "from"), "a");
    }

    #[test]
    fn eval_archive_unarchive_messages_render_at_owner() {
        use std::error::Error as _;
        let inner = eval_run_exec_requires_arg();

        let diag = eval_archive_failed("s", "d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_ARCHIVE_FAILED);
        assert_eq!(diag.message(), "ARCHIVE s d");
        assert_eq!(field(&diag, "src"), "s");
        assert_eq!(field(&diag, "dst"), "d");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_archive_no_file_name("s", "d", "disp");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ARCHIVE_NO_FILE_NAME);
        assert_eq!(diag.message(), "ARCHIVE s d: source has no file name: disp");
        assert_eq!(field(&diag, "src"), "s");
        assert_eq!(field(&diag, "dst"), "d");
        assert_eq!(field(&diag, "display"), "disp");

        let diag = eval_archive_refuses_symlink_source("s", "d");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ARCHIVE_REFUSES_SYMLINK_SOURCE);
        assert_eq!(
            diag.message(),
            "ARCHIVE s d: refuses to pack symlink source \"s\""
        );
        assert_eq!(field(&diag, "src"), "s");
        assert_eq!(field(&diag, "dst"), "d");

        let diag = eval_archive_refuses_symlink("s", "d", "c");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ARCHIVE_REFUSES_SYMLINK);
        assert_eq!(diag.message(), "ARCHIVE s d: refuses to pack symlink \"c\"");
        assert_eq!(field(&diag, "src"), "s");
        assert_eq!(field(&diag, "dst"), "d");
        assert_eq!(field(&diag, "child"), "c");

        let diag = eval_archive_destination_is_source("s", "s");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ARCHIVE_DESTINATION_IS_SOURCE);
        assert_eq!(
            diag.message(),
            "ARCHIVE s s: destination \"s\" cannot be the source itself"
        );
        assert_eq!(field(&diag, "src"), "s");
        assert_eq!(field(&diag, "dst"), "s");

        let diag = eval_archive_destination_inside_tree("s", "d");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ARCHIVE_DESTINATION_INSIDE_TREE);
        assert_eq!(
            diag.message(),
            "ARCHIVE s d: destination \"d\" cannot overwrite inside the packed tree"
        );
        assert_eq!(field(&diag, "src"), "s");
        assert_eq!(field(&diag, "dst"), "d");

        let diag = eval_unarchive_failed("s", "d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_UNARCHIVE_FAILED);
        assert_eq!(diag.message(), "UNARCHIVE s d");
        assert_eq!(field(&diag, "src"), "s");
        assert_eq!(field(&diag, "dst"), "d");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_unarchive_member_failed("s", "d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_UNARCHIVE_MEMBER_FAILED);
        assert_eq!(diag.message(), "UNARCHIVE s d: member");
        assert_eq!(field(&diag, "src"), "s");
        assert_eq!(field(&diag, "dst"), "d");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let reason = eval_run_exec_requires_arg();
        let diag = eval_unarchive_bad_max_bytes("s", "d", "raw", reason);
        assert_eq!(diag.key(), KEY_DSL_EVAL_UNARCHIVE_BAD_MAX_BYTES);
        assert_eq!(diag.message(), "UNARCHIVE s d: --max-bytes \"raw\"");
        assert_eq!(field(&diag, "src"), "s");
        assert_eq!(field(&diag, "dst"), "d");
        assert_eq!(field(&diag, "raw"), "raw");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_unarchive_expansion_cap("s", "d", 7, "p");
        assert_eq!(diag.key(), KEY_DSL_EVAL_UNARCHIVE_EXPANSION_CAP);
        assert_eq!(
            diag.message(),
            "UNARCHIVE s d: member: archive exceeds the 7-byte expansion cap at \"p\""
        );
        assert_eq!(field(&diag, "src"), "s");
        assert_eq!(field(&diag, "dst"), "d");
        assert_eq!(field(&diag, "cap"), "7");
        assert_eq!(field(&diag, "path"), "p");

        let diag = eval_unarchive_refuses_symlink("s", "d", "p", "t");
        assert_eq!(diag.key(), KEY_DSL_EVAL_UNARCHIVE_REFUSES_SYMLINK);
        assert_eq!(
            diag.message(),
            "UNARCHIVE s d: member: refuses symlink member \"p\" -> \"t\""
        );
        assert_eq!(field(&diag, "src"), "s");
        assert_eq!(field(&diag, "dst"), "d");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "target"), "t");

        let diag = eval_unarchive_restore_mode_failed("s", "d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_UNARCHIVE_RESTORE_MODE_FAILED);
        assert_eq!(diag.message(), "UNARCHIVE s d: restoring mode");
        assert_eq!(field(&diag, "src"), "s");
        assert_eq!(field(&diag, "dst"), "d");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);
    }

    #[test]
    fn eval_workdir_read_messages_render_at_owner() {
        use std::error::Error as _;
        let inner = eval_run_exec_requires_arg();

        let diag = eval_workdir_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_WORKDIR_FAILED);
        assert_eq!(diag.message(), "WORKDIR p");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_mkdir_resolve_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_MKDIR_RESOLVE_FAILED);
        assert_eq!(diag.message(), "MKDIR p");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_mkdir_create_failed("d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_MKDIR_CREATE_FAILED);
        assert_eq!(diag.message(), "failed to create dir d");
        assert_eq!(field(&diag, "path"), "d");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_set_executable_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_SET_EXECUTABLE_FAILED);
        assert_eq!(diag.message(), "SET_EXECUTABLE p");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_ls_resolve_failed(Some("p"), &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_LS_RESOLVE_FAILED);
        assert_eq!(diag.message(), "LS p");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_ls_resolve_failed(None, &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_LS_RESOLVE_FAILED);
        assert_eq!(diag.message(), "LS");
        assert!(!diag.fields().contains_key("path"));
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_ls_read_failed("d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_LS_READ_FAILED);
        assert_eq!(diag.message(), "LS d");
        assert_eq!(field(&diag, "path"), "d");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_read_resolve_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_READ_RESOLVE_FAILED);
        assert_eq!(diag.message(), "READ p");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_read_open_failed("d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_READ_OPEN_FAILED);
        assert_eq!(diag.message(), "failed to open d");
        assert_eq!(field(&diag, "path"), "d");
        assert_eq!(
            field(&diag, "reason"),
            "RUN exec form requires at least one argument"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let io_err = std::io::Error::other("boom");
        let diag = eval_read_write_failed(&io_err);
        assert_eq!(diag.key(), KEY_DSL_EVAL_READ_WRITE_FAILED);
        assert_eq!(diag.message(), "failed to write to output");
        assert_eq!(field(&diag, "reason"), "boom");
        let source = diag
            .source()
            .expect("chained io source")
            .downcast_ref::<std::io::Error>()
            .expect("source keeps its io type");
        assert_eq!(source.kind(), std::io::ErrorKind::Other);

        let diag = eval_read_needs_stdin();
        assert_eq!(diag.key(), KEY_DSL_EVAL_READ_NEEDS_STDIN);
        assert_eq!(
            diag.message(),
            "READ requires stdin (use WITH_IO [stdin=...] READ)"
        );
        assert!(diag.fields().is_empty());

        let diag = eval_read_line_needs_stdin();
        assert_eq!(diag.key(), KEY_DSL_EVAL_READ_LINE_NEEDS_STDIN);
        assert_eq!(
            diag.message(),
            "READ_LINE requires stdin (use WITH_IO [stdin=...] READ_LINE $var)"
        );
        assert!(diag.fields().is_empty());

        let utf8_err = String::from_utf8(vec![0xff]).unwrap_err();
        let diag = eval_read_line_not_utf8(&utf8_err);
        assert_eq!(diag.key(), KEY_DSL_EVAL_READ_LINE_NOT_UTF8);
        assert_eq!(diag.message(), "READ_LINE received non-UTF8 bytes");
        assert_eq!(field(&diag, "reason"), utf8_err.to_string());
        assert!(
            diag.source()
                .expect("chained utf8 source")
                .downcast_ref::<std::string::FromUtf8Error>()
                .is_some()
        );
    }

    #[test]
    fn eval_write_append_remove_messages_render_at_owner() {
        use std::error::Error as _;
        let inner = eval_run_exec_requires_arg();
        let reason_text = "RUN exec form requires at least one argument";

        let diag = eval_write_resolve_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_WRITE_RESOLVE_FAILED);
        assert_eq!(diag.message(), "WRITE p");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_ensure_parent_failed("d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_ENSURE_PARENT_FAILED);
        assert_eq!(diag.message(), "failed to create parent for d");
        assert_eq!(field(&diag, "path"), "d");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_write_file_failed("d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_WRITE_FILE_FAILED);
        assert_eq!(diag.message(), "failed to write d");
        assert_eq!(field(&diag, "path"), "d");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_write_needs_stdin("p");
        assert_eq!(diag.key(), KEY_DSL_EVAL_WRITE_NEEDS_STDIN);
        assert_eq!(
            diag.message(),
            "WRITE p requires stdin (use WITH_IO [stdin=...] WRITE)"
        );
        assert_eq!(field(&diag, "path"), "p");
        assert!(diag.source().is_none());

        let diag = eval_write_open_failed("d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_WRITE_OPEN_FAILED);
        assert_eq!(diag.message(), "failed to open d for writing");
        assert_eq!(field(&diag, "path"), "d");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_write_stream_failed("d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_WRITE_STREAM_FAILED);
        assert_eq!(diag.message(), "failed to write to d");
        assert_eq!(field(&diag, "path"), "d");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_append_resolve_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_APPEND_RESOLVE_FAILED);
        assert_eq!(diag.message(), "APPEND p");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_append_failed("d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_APPEND_FAILED);
        assert_eq!(diag.message(), "failed to append to d");
        assert_eq!(field(&diag, "path"), "d");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_append_needs_stdin("p");
        assert_eq!(diag.key(), KEY_DSL_EVAL_APPEND_NEEDS_STDIN);
        assert_eq!(
            diag.message(),
            "APPEND p requires stdin (use WITH_IO [stdin=...] APPEND)"
        );
        assert_eq!(field(&diag, "path"), "p");
        assert!(diag.source().is_none());

        let diag = eval_append_open_failed("d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_APPEND_OPEN_FAILED);
        assert_eq!(diag.message(), "failed to open d for appending");
        assert_eq!(field(&diag, "path"), "d");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_append_line_resolve_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_APPEND_LINE_RESOLVE_FAILED);
        assert_eq!(diag.message(), "APPEND_LINE p");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_remove_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOVE_FAILED);
        assert_eq!(diag.message(), "REMOVE p");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_remove_protected("p");
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOVE_PROTECTED);
        assert_eq!(
            diag.message(),
            "REMOVE p: cannot remove working directory or workspace root"
        );
        assert_eq!(field(&diag, "path"), "p");
        assert!(diag.source().is_none());

        let diag = eval_remove_missing("p");
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOVE_MISSING);
        assert_eq!(diag.message(), "REMOVE p: no such file or directory");
        assert_eq!(field(&diag, "path"), "p");
        assert!(diag.source().is_none());

        let diag = eval_remove_link_changed("p");
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOVE_LINK_CHANGED);
        assert_eq!(diag.message(), "REMOVE p: link changed during removal");
        assert_eq!(field(&diag, "path"), "p");
        assert!(diag.source().is_none());

        let diag = eval_remove_not_empty_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_REMOVE_NOT_EMPTY_FAILED);
        assert_eq!(
            diag.message(),
            "REMOVE p: directory not empty (use --recursive)"
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);
    }

    #[test]
    fn eval_expand_install_prompt_list_messages_render_at_owner() {
        use std::error::Error as _;
        let inner = eval_run_exec_requires_arg();
        let reason_text = "RUN exec form requires at least one argument";

        let diag = eval_expand_resolve_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_EXPAND_RESOLVE_FAILED);
        assert_eq!(diag.message(), "EXPAND p");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_expand_read_failed("d", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_EXPAND_READ_FAILED);
        assert_eq!(diag.message(), "failed to read d");
        assert_eq!(field(&diag, "path"), "d");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let io_err = std::io::Error::other("boom");
        let diag = eval_expand_write_failed(&io_err);
        assert_eq!(diag.key(), KEY_DSL_EVAL_EXPAND_WRITE_FAILED);
        assert_eq!(diag.message(), "failed to write output");
        assert_eq!(field(&diag, "reason"), "boom");
        let source = diag
            .source()
            .expect("chained io source")
            .downcast_ref::<std::io::Error>()
            .expect("source keeps its io type");
        assert_eq!(source.kind(), std::io::ErrorKind::Other);

        let diag = eval_expand_needs_stdin();
        assert_eq!(diag.key(), KEY_DSL_EVAL_EXPAND_NEEDS_STDIN);
        assert_eq!(
            diag.message(),
            "EXPAND requires stdin when no file path is given (use WITH_IO [stdin=...] EXPAND)"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_install_failed("f", "t", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_INSTALL_FAILED);
        assert_eq!(diag.message(), "INSTALL f t");
        assert_eq!(field(&diag, "from"), "f");
        assert_eq!(field(&diag, "to"), "t");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_prompt_no_answer("m");
        assert_eq!(diag.key(), KEY_DSL_EVAL_PROMPT_NO_ANSWER);
        assert_eq!(
            diag.message(),
            "PROMPT m: non-TTY stdin has no answer and no default"
        );
        assert_eq!(field(&diag, "message"), "m");
        assert!(diag.source().is_none());

        let diag = eval_prompt_write_failed("m", &io_err);
        assert_eq!(diag.key(), KEY_DSL_EVAL_PROMPT_WRITE_FAILED);
        assert_eq!(diag.message(), "PROMPT m: failed to write prompt");
        assert_eq!(field(&diag, "message"), "m");
        assert_eq!(field(&diag, "reason"), "boom");
        let source = diag
            .source()
            .expect("chained io source")
            .downcast_ref::<std::io::Error>()
            .expect("source keeps its io type");
        assert_eq!(source.kind(), std::io::ErrorKind::Other);

        let diag = eval_prompt_flush_failed("m", &io_err);
        assert_eq!(diag.key(), KEY_DSL_EVAL_PROMPT_FLUSH_FAILED);
        assert_eq!(diag.message(), "PROMPT m: failed to flush prompt");
        assert_eq!(field(&diag, "message"), "m");
        assert_eq!(field(&diag, "reason"), "boom");
        let source = diag
            .source()
            .expect("chained io source")
            .downcast_ref::<std::io::Error>()
            .expect("source keeps its io type");
        assert_eq!(source.kind(), std::io::ErrorKind::Other);

        let diag = eval_prompt_read_failed("m", &io_err);
        assert_eq!(diag.key(), KEY_DSL_EVAL_PROMPT_READ_FAILED);
        assert_eq!(diag.message(), "PROMPT m: failed reading stdin");
        assert_eq!(field(&diag, "message"), "m");
        assert_eq!(field(&diag, "reason"), "boom");
        let source = diag
            .source()
            .expect("chained io source")
            .downcast_ref::<std::io::Error>()
            .expect("source keeps its io type");
        assert_eq!(source.kind(), std::io::ErrorKind::Other);

        let diag = eval_prompt_eof("m");
        assert_eq!(diag.key(), KEY_DSL_EVAL_PROMPT_EOF);
        assert_eq!(diag.message(), "PROMPT m: EOF on stdin before any input");
        assert_eq!(field(&diag, "message"), "m");
        assert!(diag.source().is_none());

        let diag = eval_prompt_bind_failed("v", inner.clone());
        assert_eq!(diag.key(), KEY_DSL_EVAL_PROMPT_BIND_FAILED);
        assert_eq!(diag.message(), "PROMPT $v");
        assert_eq!(field(&diag, "var"), "v");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);

        let diag = eval_list_append_failed("v", inner.clone());
        assert_eq!(diag.key(), KEY_DSL_EVAL_LIST_APPEND_FAILED);
        assert_eq!(diag.message(), "LIST_APPEND $v");
        assert_eq!(field(&diag, "var"), "v");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);
    }

    #[test]
    fn eval_arg_coerce_scope_declare_messages_render_at_owner() {
        use std::error::Error as _;
        let inner = eval_run_exec_requires_arg();
        let reason_text = "RUN exec form requires at least one argument";

        let diag = eval_int_arg_resolve(&inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_INT_ARG_RESOLVE);
        assert_eq!(diag.message(), reason_text);
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = eval_arg_expand_failed(inner.clone());
        assert_eq!(diag.key(), KEY_DSL_EVAL_ARG_EXPAND_FAILED);
        assert_eq!(diag.message(), reason_text);
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = coerce_type_mismatch("C", &TypeTag::String, &Value::int(0));
        assert_eq!(diag.key(), KEY_DSL_COERCE_TYPE_MISMATCH);
        assert_eq!(diag.message(), "C: TypeMismatch: expected STRING, got INT");
        assert_eq!(field(&diag, "ctx"), "C");
        assert_eq!(field(&diag, "expected"), "STRING");
        assert_eq!(field(&diag, "actual"), "INT");
        assert!(diag.source().is_none());

        let diag = coerce_string_to_pipe("s");
        assert_eq!(diag.key(), KEY_DSL_COERCE_STRING_TO_PIPE);
        assert_eq!(
            diag.message(),
            "TypeMismatch: expected PIPE, got STRING (\"s\"); declare LET $x: PIPE and pass $x"
        );
        assert_eq!(field(&diag, "got"), "s");
        assert!(diag.source().is_none());

        let diag = coerce_pipe_to_string();
        assert_eq!(diag.key(), KEY_DSL_COERCE_PIPE_TO_STRING);
        assert_eq!(
            diag.message(),
            "coercion: TypeMismatch: expected STRING, got PIPE: pipes carry streams between steps, not text. Capture the producing step's output with LET $var: STRING = ... instead."
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = coerce_check_failed(&inner);
        assert_eq!(diag.key(), KEY_DSL_COERCE_CHECK_FAILED);
        assert_eq!(diag.message(), reason_text);
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = eval_host_return_failed(&inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_HOST_RETURN_FAILED);
        assert_eq!(diag.message(), reason_text);
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = eval_scope_underflow();
        assert_eq!(diag.key(), KEY_DSL_EVAL_SCOPE_UNDERFLOW);
        assert_eq!(diag.message(), "scope stack underflow during pop");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_redeclare_var("k");
        assert_eq!(diag.key(), KEY_DSL_EVAL_REDECLARE_VAR);
        assert_eq!(
            diag.message(),
            "redeclaration error: $k already declared in this scope; use $k = ... to mutate"
        );
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());

        let diag = eval_redeclare_const("k");
        assert_eq!(diag.key(), KEY_DSL_EVAL_REDECLARE_CONST);
        assert_eq!(
            diag.message(),
            "redeclaration error: k already declared in this scope; CONST bindings are immutable and cannot redeclare it"
        );
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());

        let diag = eval_no_var_scope();
        assert_eq!(diag.key(), KEY_DSL_EVAL_NO_VAR_SCOPE);
        assert_eq!(diag.message(), "no variable scope for declaration");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_const_mutation("w");
        assert_eq!(diag.key(), KEY_DSL_EVAL_CONST_MUTATION);
        assert_eq!(
            diag.message(),
            "cannot mutate CONST w: CONST bindings are deeply immutable"
        );
        assert_eq!(field(&diag, "what"), "w");
        assert!(diag.source().is_none());

        let diag = eval_undeclared_declare("k", "TYPE");
        assert_eq!(diag.key(), KEY_DSL_EVAL_UNDECLARED_DECLARE);
        assert_eq!(
            diag.message(),
            "undeclared variable $k: declare it first with LET $k: TYPE = ..."
        );
        assert_eq!(field(&diag, "key"), "k");
        assert_eq!(field(&diag, "expected"), "TYPE");
        assert!(diag.source().is_none());

        let diag = eval_undeclared("k");
        assert_eq!(diag.key(), KEY_DSL_EVAL_UNDECLARED);
        assert_eq!(diag.message(), "undeclared variable $k");
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());
    }

    #[test]
    fn eval_list_template_messages_render_at_owner() {
        use std::error::Error as _;
        let inner = eval_run_exec_requires_arg();
        let reason_text = "RUN exec form requires at least one argument";

        let diag = eval_list_not_list("k", "ACT");
        assert_eq!(diag.key(), KEY_DSL_EVAL_LIST_NOT_LIST);
        assert_eq!(diag.message(), "LIST_APPEND $k: variable is ACT, not LIST");
        assert_eq!(field(&diag, "key"), "k");
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = eval_list_value_not_list("k");
        assert_eq!(diag.key(), KEY_DSL_EVAL_LIST_VALUE_NOT_LIST);
        assert_eq!(
            diag.message(),
            "LIST_APPEND $k: variable is not a LIST value"
        );
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());

        let diag = eval_list_element_failed(&inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_LIST_ELEMENT_FAILED);
        assert_eq!(diag.message(), reason_text);
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = eval_template_missing_key("k", false);
        assert_eq!(diag.key(), KEY_DSL_EVAL_TEMPLATE_MISSING_KEY);
        assert_eq!(
            diag.message(),
            "undefined script variable: 'k'; did you mean '$k'?"
        );
        assert_eq!(field(&diag, "key"), "k");
        assert_eq!(field(&diag, "suggestion"), "$k");
        assert!(diag.source().is_none());

        let diag = eval_template_missing_key("k", true);
        assert_eq!(diag.key(), KEY_DSL_EVAL_TEMPLATE_MISSING_KEY);
        assert_eq!(
            diag.message(),
            "undefined script variable: 'k'; did you mean 'env:k' (environment variable)?"
        );
        assert_eq!(field(&diag, "key"), "k");
        assert_eq!(field(&diag, "suggestion"), "env:k");
        assert!(diag.source().is_none());

        let diag = eval_template_empty_placeholder();
        assert_eq!(diag.key(), KEY_DSL_EVAL_TEMPLATE_EMPTY_PLACEHOLDER);
        assert_eq!(diag.message(), "empty template placeholder");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_template_empty_env();
        assert_eq!(diag.key(), KEY_DSL_EVAL_TEMPLATE_EMPTY_ENV);
        assert_eq!(diag.message(), "undefined environment variable: ''");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_template_placeholder_miss("t");
        assert_eq!(diag.key(), KEY_DSL_EVAL_TEMPLATE_PLACEHOLDER_MISS);
        assert_eq!(diag.message(), "t");
        assert_eq!(field(&diag, "reason"), "t");
        assert!(diag.source().is_none());
    }

    #[test]
    fn std_pipe_pump_messages_render_at_owner() {
        use std::error::Error as _;
        let inner = eval_run_exec_requires_arg();
        let reason_text = "RUN exec form requires at least one argument";

        let diag = std_pipe_read_failed("F", &inner);
        assert_eq!(diag.key(), KEY_DSL_STD_PIPE_READ_FAILED);
        assert_eq!(
            diag.message(),
            "F cannot read PIPE input: RUN exec form requires at least one argument"
        );
        assert_eq!(field(&diag, "func"), "F");
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = std_pipe_create_failed("F", &inner);
        assert_eq!(diag.key(), KEY_DSL_STD_PIPE_CREATE_FAILED);
        assert_eq!(
            diag.message(),
            "F cannot create PIPE output: RUN exec form requires at least one argument"
        );
        assert_eq!(field(&diag, "func"), "F");
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let io_err = std::io::Error::other("boom");
        let diag = std_pipe_spawn_failed("F", &io_err);
        assert_eq!(diag.key(), KEY_DSL_STD_PIPE_SPAWN_FAILED);
        assert_eq!(diag.message(), "F cannot spawn pump thread: boom");
        assert_eq!(field(&diag, "func"), "F");
        assert_eq!(field(&diag, "reason"), "boom");
        assert!(diag.source().is_none());

        let diag = std_pipe_reader_lock_poisoned("F");
        assert_eq!(diag.key(), KEY_DSL_STD_PIPE_READER_LOCK_POISONED);
        assert_eq!(diag.message(), "F pipe reader lock poisoned");
        assert_eq!(field(&diag, "func"), "F");
        assert!(diag.source().is_none());

        let diag = std_pipe_writer_lock_poisoned("F");
        assert_eq!(diag.key(), KEY_DSL_STD_PIPE_WRITER_LOCK_POISONED);
        assert_eq!(diag.message(), "F pipe writer lock poisoned");
        assert_eq!(field(&diag, "func"), "F");
        assert!(diag.source().is_none());

        let diag = std_pump_not_utf8();
        assert_eq!(diag.key(), KEY_DSL_STD_PUMP_NOT_UTF8);
        assert_eq!(diag.message(), "text pump input is not valid UTF-8");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = std_pump_writer_lock_poisoned();
        assert_eq!(diag.key(), KEY_DSL_STD_PUMP_WRITER_LOCK_POISONED);
        assert_eq!(diag.message(), "text pump writer lock poisoned");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = std_pump_write_failed(&io_err);
        assert_eq!(diag.key(), KEY_DSL_STD_PUMP_WRITE_FAILED);
        assert_eq!(diag.message(), "text pump write failed: boom");
        assert_eq!(field(&diag, "reason"), "boom");
        assert!(diag.source().is_none());

        let diag = std_pump_downstream_closed();
        assert_eq!(diag.key(), KEY_STD_PUMP_DOWNSTREAM_CLOSED);
        assert_eq!(diag.message(), "text pump downstream closed its read end");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = std_pump_spill_drain_failed(&io_err);
        assert_eq!(diag.key(), KEY_DSL_STD_PUMP_SPILL_DRAIN_FAILED);
        assert_eq!(diag.message(), "text pump spill drain failed: boom");
        assert_eq!(field(&diag, "reason"), "boom");
        assert!(diag.source().is_none());

        let diag = std_pump_spill_failed(&io_err);
        assert_eq!(diag.key(), KEY_DSL_STD_PUMP_SPILL_FAILED);
        assert_eq!(diag.message(), "text pump spill failed: boom");
        assert_eq!(field(&diag, "reason"), "boom");
        assert!(diag.source().is_none());

        let diag = std_pipe_handle_spent();
        assert_eq!(diag.key(), KEY_DSL_STD_PIPE_HANDLE_SPENT);
        assert_eq!(
            diag.message(),
            "OS pipe handle has already been consumed by another binding; declare a fresh LET $x: PIPE for a new session"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = std_pipe_needs_pipe("F", "ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_PIPE_NEEDS_PIPE);
        assert_eq!(diag.message(), "host F needs a PIPE value, got ACT");
        assert_eq!(field(&diag, "func"), "F");
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_pipe_close_needs_script();
        assert_eq!(diag.key(), KEY_DSL_STD_PIPE_CLOSE_NEEDS_SCRIPT);
        assert_eq!(
            diag.message(),
            "host close_pipe needs a script-materialized pipe (unbound and OS handles cannot be force-closed)"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = std_assert_lock_poisoned("L");
        assert_eq!(diag.key(), KEY_DSL_STD_ASSERT_LOCK_POISONED);
        assert_eq!(diag.message(), "L poisoned");
        assert_eq!(field(&diag, "lock"), "L");
        assert!(diag.source().is_none());

        let diag = std_pipe_chunk_read_failed("F", &io_err);
        assert_eq!(diag.key(), KEY_DSL_STD_PIPE_CHUNK_READ_FAILED);
        assert_eq!(diag.message(), "F cannot read PIPE input: boom");
        assert_eq!(field(&diag, "func"), "F");
        assert_eq!(field(&diag, "reason"), "boom");
        assert!(diag.source().is_none());

        let diag = std_pipe_input_not_utf8("F");
        assert_eq!(diag.key(), KEY_DSL_STD_PIPE_INPUT_NOT_UTF8);
        assert_eq!(diag.message(), "F PIPE input is not valid UTF-8");
        assert_eq!(field(&diag, "func"), "F");
        assert!(diag.source().is_none());

        let diag = std_pipe_spill_failed("F", &io_err);
        assert_eq!(diag.key(), KEY_DSL_STD_PIPE_SPILL_FAILED);
        assert_eq!(
            diag.message(),
            "F PIPE input exceeds the spill backlog: boom"
        );
        assert_eq!(field(&diag, "func"), "F");
        assert_eq!(field(&diag, "reason"), "boom");
        assert!(diag.source().is_none());

        let diag = std_pipe_write_failed("F", &io_err);
        assert_eq!(diag.key(), KEY_DSL_STD_PIPE_WRITE_FAILED);
        assert_eq!(diag.message(), "F cannot write PIPE output: boom");
        assert_eq!(field(&diag, "func"), "F");
        assert_eq!(field(&diag, "reason"), "boom");
        assert!(diag.source().is_none());
    }

    #[test]
    fn eval_compare_lookup_path_taskcap_messages_render_at_owner() {
        use std::error::Error as _;
        let inner = eval_run_exec_requires_arg();
        let reason_text = "RUN exec form requires at least one argument";

        let left = Value::int(0);
        let diag = eval_ordering_operand_needs_numeric(&left);
        assert_eq!(diag.key(), KEY_DSL_EVAL_ORDERING_OPERAND_NEEDS_NUMERIC);
        assert_eq!(
            diag.message(),
            format!("Type Error: ordering comparison requires Int or Float, found {left:?}")
        );
        assert_eq!(field(&diag, "got"), format!("{left:?}"));
        assert!(diag.source().is_none());

        let diag = eval_unstaged_int_boundary(5);
        assert_eq!(diag.key(), KEY_DSL_EVAL_UNSTAGED_INT_BOUNDARY);
        assert_eq!(
            diag.message(),
            "internal error: unstaged integer boundary 5"
        );
        assert_eq!(field(&diag, "got"), "5");
        assert!(diag.source().is_none());

        let diag = eval_undefined_var("k");
        assert_eq!(diag.key(), KEY_DSL_EVAL_UNDEFINED_VAR);
        assert_eq!(diag.message(), "undefined variable $k");
        assert_eq!(field(&diag, "name"), "k");
        assert!(diag.source().is_none());

        let diag = eval_key_not_found("k");
        assert_eq!(diag.key(), KEY_DSL_EVAL_KEY_NOT_FOUND);
        assert_eq!(diag.message(), "Key 'k' not found in map");
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());

        let diag = eval_invalid_array_index("k");
        assert_eq!(diag.key(), KEY_DSL_EVAL_INVALID_ARRAY_INDEX);
        assert_eq!(diag.message(), "Invalid array index 'k'");
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());

        let diag = eval_index_out_of_bounds(3);
        assert_eq!(diag.key(), KEY_DSL_EVAL_INDEX_OUT_OF_BOUNDS);
        assert_eq!(diag.message(), "Index 3 out of bounds");
        assert_eq!(field(&diag, "index"), "3");
        assert!(diag.source().is_none());

        let diag = eval_traverse_scalar("k");
        assert_eq!(diag.key(), KEY_DSL_EVAL_TRAVERSE_SCALAR);
        assert_eq!(
            diag.message(),
            "Cannot traverse into scalar value at key 'k'"
        );
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());

        let diag = eval_path_type_needs_arg();
        assert_eq!(diag.key(), KEY_DSL_EVAL_PATH_TYPE_NEEDS_ARG);
        assert_eq!(diag.message(), "PATH_TYPE requires a path argument");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_path_type_needs_string();
        assert_eq!(diag.key(), KEY_DSL_EVAL_PATH_TYPE_NEEDS_STRING);
        assert_eq!(
            diag.message(),
            "PATH_TYPE path argument must evaluate to a string"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_is_exec_needs_arg();
        assert_eq!(diag.key(), KEY_DSL_EVAL_IS_EXEC_NEEDS_ARG);
        assert_eq!(diag.message(), "IS_EXEC requires a name argument");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_is_exec_needs_string();
        assert_eq!(diag.key(), KEY_DSL_EVAL_IS_EXEC_NEEDS_STRING);
        assert_eq!(
            diag.message(),
            "IS_EXEC name argument must evaluate to a string"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_path_writable_needs_arg();
        assert_eq!(diag.key(), KEY_DSL_EVAL_PATH_WRITABLE_NEEDS_ARG);
        assert_eq!(diag.message(), "PATH_WRITABLE requires a path argument");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_path_writable_needs_string();
        assert_eq!(diag.key(), KEY_DSL_EVAL_PATH_WRITABLE_NEEDS_STRING);
        assert_eq!(
            diag.message(),
            "PATH_WRITABLE path argument must evaluate to a string"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_path_resolve_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_PATH_RESOLVE_FAILED);
        assert_eq!(
            diag.message(),
            "failed to resolve path 'p': RUN exec form requires at least one argument"
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = eval_workdir_resolve_failed(&inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_WORKDIR_RESOLVE_FAILED);
        assert_eq!(
            diag.message(),
            "failed to resolve working directory: RUN exec form requires at least one argument"
        );
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = eval_scratch_materialize_failed(&inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_SCRATCH_MATERIALIZE_FAILED);
        assert_eq!(diag.message(), reason_text);
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = eval_task_cap_exceeded(4);
        assert_eq!(diag.key(), KEY_DSL_EVAL_TASK_CAP_EXCEEDED);
        assert_eq!(
            diag.message(),
            "concurrency limit exceeded: maximum of 4 running background tasks allowed"
        );
        assert_eq!(field(&diag, "max"), "4");
        assert!(diag.source().is_none());
    }

    #[test]
    fn eval_live_pipe_async_task_await_messages_render_at_owner() {
        use std::error::Error as _;

        let diag = eval_with_io_tty_live_pipe("stdin");
        assert_eq!(diag.key(), KEY_DSL_EVAL_WITH_IO_TTY_LIVE_PIPE);
        assert_eq!(
            diag.message(),
            "WITH_IO [tty] stdin cannot arrive on a live OS pipe; bind a script pipe with stdin=$var"
        );
        assert_eq!(field(&diag, "stream"), "stdin");
        assert!(diag.source().is_none());

        let diag = eval_write_live_pipe("stdout");
        assert_eq!(diag.key(), KEY_DSL_EVAL_WRITE_LIVE_PIPE);
        assert_eq!(diag.message(), "cannot write DSL output to a live OS pipe");
        assert_eq!(field(&diag, "stream"), "stdout");
        assert!(diag.source().is_none());

        let diag = eval_async_entry_unavailable();
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASYNC_ENTRY_UNAVAILABLE);
        assert_eq!(diag.message(), "ASYNC task entry unavailable");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_task_var_undefined("v");
        assert_eq!(diag.key(), KEY_DSL_EVAL_TASK_VAR_UNDEFINED);
        assert_eq!(diag.message(), "variable '$v' is not defined");
        assert_eq!(field(&diag, "var"), "v");
        assert!(diag.source().is_none());

        let diag = eval_task_not_handle("v");
        assert_eq!(diag.key(), KEY_DSL_EVAL_TASK_NOT_HANDLE);
        assert_eq!(diag.message(), "variable '$v' is not a task handle");
        assert_eq!(field(&diag, "var"), "v");
        assert!(diag.source().is_none());

        let diag = eval_task_not_found("$v");
        assert_eq!(diag.key(), KEY_DSL_EVAL_TASK_NOT_FOUND);
        assert_eq!(
            diag.message(),
            "task handle for '$v' was not found or has already been awaited"
        );
        assert_eq!(field(&diag, "label"), "$v");
        assert!(diag.source().is_none());

        let diag = eval_await_cancelled("v");
        assert_eq!(diag.key(), KEY_DSL_EVAL_AWAIT_CANCELLED);
        assert_eq!(diag.message(), "AWAIT task '$v' was cancelled");
        assert_eq!(field(&diag, "var"), "v");
        assert!(diag.source().is_none());

        let diag = eval_await_member_not_handle("$v[0]", "INT");
        assert_eq!(diag.key(), KEY_DSL_EVAL_AWAIT_MEMBER_NOT_HANDLE);
        assert_eq!(
            diag.message(),
            "AWAIT '$v[0]' is not a task handle, got INT"
        );
        assert_eq!(field(&diag, "label"), "$v[0]");
        assert_eq!(field(&diag, "got"), "INT");
        assert!(diag.source().is_none());

        let diag = eval_await_timeout("v");
        assert_eq!(diag.key(), KEY_DSL_EVAL_AWAIT_TIMEOUT);
        assert_eq!(diag.message(), "AWAIT task '$v' interrupted by TIMEOUT");
        assert_eq!(field(&diag, "var"), "v");
        assert!(diag.source().is_none());

        let status = oxdock_sys_test_utils::exit_status_from_code(1);
        let diag = eval_await_exit_status("t", &status);
        assert_eq!(diag.key(), KEY_DSL_EVAL_AWAIT_EXIT_STATUS);
        assert_eq!(diag.message(), "AWAIT task '$t' failed with status 1");
        assert_eq!(field(&diag, "var"), "t");
        assert_eq!(field(&diag, "code"), "1");
        assert!(!diag.fields().contains_key(FIELD_STATUS));
        assert!(diag.source().is_none());

        let diag = eval_await_fell_off("LET", "o", "t");
        assert_eq!(diag.key(), KEY_DSL_EVAL_AWAIT_FELL_OFF);
        assert_eq!(
            diag.message(),
            "LET $o = AWAIT $t fell off the end without RETURN: the task body can return a value on some path but this run produced none"
        );
        assert_eq!(field(&diag, "keyword"), "LET");
        assert_eq!(field(&diag, "out"), "o");
        assert_eq!(field(&diag, "task"), "t");
        assert!(diag.source().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn eval_await_exit_status_signal_rides_status_field_at_owner() {
        use std::error::Error as _;
        use std::os::unix::process::ExitStatusExt;
        let status = std::process::ExitStatus::from_raw(9);
        assert_eq!(status.code(), None);
        let diag = eval_await_exit_status("t", &status);
        assert_eq!(diag.key(), KEY_DSL_EVAL_AWAIT_EXIT_STATUS);
        assert!(diag.fields().contains_key(FIELD_STATUS));
        assert!(!diag.fields().contains_key(FIELD_CODE));
        assert!(diag.source().is_none());
    }

    #[test]
    fn eval_assert_messages_render_at_owner() {
        use std::error::Error as _;
        let expected = Value::int(0);
        let actual = Value::int(1);

        let diag = eval_assert_stdin_overflow("V");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_STDIN_OVERFLOW);
        assert_eq!(
            diag.message(),
            "V stdin exceeded the 8 MiB exact buffer; assert via pipe targets or harness expect.stdout"
        );
        assert_eq!(field(&diag, "verb"), "V");
        assert!(diag.source().is_none());

        let diag = eval_assert_stdout_overflow("V");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_STDOUT_OVERFLOW);
        assert_eq!(
            diag.message(),
            "V stdout overflowed the 8 MiB exact buffer; assert via pipe targets or harness expect.stdout"
        );
        assert_eq!(field(&diag, "verb"), "V");
        assert!(diag.source().is_none());

        let diag = eval_assert_no_exact_capture("V");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_NO_EXACT_CAPTURE);
        assert_eq!(diag.message(), "V stdout has no exact capture registered");
        assert_eq!(field(&diag, "verb"), "V");
        assert!(diag.source().is_none());

        let diag = eval_assert_hash_mismatch("V", "e", "c");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_HASH_MISMATCH);
        assert_eq!(diag.message(), "V --hash mismatch: expected e, computed c");
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "expected"), "e");
        assert_eq!(field(&diag, "computed"), "c");
        assert!(diag.source().is_none());

        let diag = eval_assert_hash_match("V", "s");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_HASH_MATCH);
        assert_eq!(diag.message(), "V --hash match: content matches s");
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "sha"), "s");
        assert!(diag.source().is_none());

        let diag = eval_assert_hash_needs_string("V", &actual);
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_HASH_NEEDS_STRING);
        assert_eq!(
            diag.message(),
            format!("V --hash needs a string actual, found {actual:?}")
        );
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "actual"), format!("{actual:?}"));
        assert!(diag.source().is_none());

        let diag = eval_assert_stream_mismatch("V", Some(&expected), "a");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_STREAM_MISMATCH);
        assert_eq!(
            diag.message(),
            format!(
                "V stream mismatch\nexpected: {:?}\nactual:   {:?}",
                Some(&expected),
                "a",
            )
        );
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "expected"), format!("{:?}", Some(&expected)));
        assert_eq!(field(&diag, "actual"), "a");
        assert!(diag.source().is_none());

        let diag = eval_assert_stream_mismatch_text("V", "e", "a");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_STREAM_MISMATCH_TEXT);
        assert_eq!(
            diag.message(),
            "V stream mismatch\nexpected: \"e\"\nactual:   \"a\""
        );
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "expected"), "e");
        assert_eq!(field(&diag, "actual"), "a");
        assert!(diag.source().is_none());

        let diag = eval_assert_stream_unexpected_equal("V", "e");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_STREAM_UNEXPECTED_EQUAL);
        assert_eq!(diag.message(), "V stream unexpectedly equal: \"e\"");
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "expected"), "e");
        assert!(diag.source().is_none());

        let diag = eval_assert_stderr_unsupported("V");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_STDERR_UNSUPPORTED);
        assert_eq!(
            diag.message(),
            "V over stderr is not supported; use ASSERT_CONTAINS stderr ..."
        );
        assert_eq!(field(&diag, "verb"), "V");
        assert!(diag.source().is_none());

        let diag = eval_assert_requires_expected("V");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_REQUIRES_EXPECTED);
        assert_eq!(diag.message(), "V requires an expected value");
        assert_eq!(field(&diag, "verb"), "V");
        assert!(diag.source().is_none());

        let diag = eval_assert_value_mismatch("V", &expected, &actual);
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_VALUE_MISMATCH);
        assert_eq!(
            diag.message(),
            format!("V mismatch\nexpected: {expected:?}\nactual:   {actual:?}")
        );
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "expected"), format!("{expected:?}"));
        assert_eq!(field(&diag, "actual"), format!("{actual:?}"));
        assert!(diag.source().is_none());

        let diag = eval_assert_value_unexpected_equal("V", &expected, &actual);
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_VALUE_UNEXPECTED_EQUAL);
        assert_eq!(
            diag.message(),
            format!("V mismatch: values are equal\nexpected: {expected:?}\nactual:   {actual:?}")
        );
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "expected"), format!("{expected:?}"));
        assert_eq!(field(&diag, "actual"), format!("{actual:?}"));
        assert!(diag.source().is_none());

        let diag = eval_assert_pipe_mismatch("V", Some(&expected), "a");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_PIPE_MISMATCH);
        assert_eq!(
            diag.message(),
            format!(
                "V pipe mismatch\nexpected: {:?}\nactual:   {:?}",
                Some(&expected),
                "a",
            )
        );
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "expected"), format!("{:?}", Some(&expected)));
        assert_eq!(field(&diag, "actual"), "a");
        assert!(diag.source().is_none());

        let diag = eval_assert_pipe_mismatch_text("V", "e", "a");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_PIPE_MISMATCH_TEXT);
        assert_eq!(
            diag.message(),
            "V pipe mismatch\nexpected: \"e\"\nactual:   \"a\""
        );
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "expected"), "e");
        assert_eq!(field(&diag, "actual"), "a");
        assert!(diag.source().is_none());

        let diag = eval_assert_pipe_unexpected_equal("V", "e");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_PIPE_UNEXPECTED_EQUAL);
        assert_eq!(diag.message(), "V pipe unexpectedly equal: \"e\"");
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "expected"), "e");
        assert!(diag.source().is_none());

        let diag = eval_assert_contains_str_mismatch("V", "n", "a");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_CONTAINS_STR_MISMATCH);
        assert_eq!(diag.message(), "V did not contain 'n'; actual: \"a\"");
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "needle"), "n");
        assert_eq!(field(&diag, "actual"), "a");
        assert!(diag.source().is_none());

        let diag = eval_assert_contains_value_mismatch("V", "n", &actual);
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_CONTAINS_VALUE_MISMATCH);
        assert_eq!(
            diag.message(),
            format!("V did not contain 'n'; actual: {actual:?}")
        );
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "needle"), "n");
        assert_eq!(field(&diag, "actual"), format!("{actual:?}"));
        assert!(diag.source().is_none());

        let diag = eval_assert_contains_missing("V", "n");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_CONTAINS_MISSING);
        assert_eq!(diag.message(), "V did not contain 'n'");
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "needle"), "n");
        assert!(diag.source().is_none());

        let diag = eval_assert_contains_needs_haystack("V", &actual);
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_CONTAINS_NEEDS_HAYSTACK);
        assert_eq!(
            diag.message(),
            format!("V needs a string, list, or map haystack, found {actual:?}")
        );
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "actual"), format!("{actual:?}"));
        assert!(diag.source().is_none());

        let diag = eval_assert_contains_emitted_mismatch("V", "n", "emitted  \n");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_CONTAINS_EMITTED_MISMATCH);
        assert_eq!(diag.message(), "V did not contain 'n'; emitted:\nemitted");
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "needle"), "n");
        assert_eq!(field(&diag, "emitted"), "emitted");
        assert!(diag.source().is_none());

        let diag = eval_assert_contains_pipe_mismatch("V", "n", "h");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASSERT_CONTAINS_PIPE_MISMATCH);
        assert_eq!(diag.message(), "V did not contain 'n'; pipe held \"h\"");
        assert_eq!(field(&diag, "verb"), "V");
        assert_eq!(field(&diag, "needle"), "n");
        assert_eq!(field(&diag, "hay"), "h");
        assert!(diag.source().is_none());
    }

    #[test]
    fn eval_math_flow_capture_messages_render_at_owner() {
        use std::error::Error as _;
        let inner = eval_run_exec_requires_arg();
        let reason_text = "RUN exec form requires at least one argument";
        let io_err = std::io::Error::other("boom");
        let right = Value::int(1);

        let diag = eval_math_stack_underflow();
        assert_eq!(diag.key(), KEY_DSL_EVAL_MATH_STACK_UNDERFLOW);
        assert_eq!(diag.message(), "compiled math stack underflow");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_math_stack_len(2);
        assert_eq!(diag.key(), KEY_DSL_EVAL_MATH_STACK_LEN);
        assert_eq!(diag.message(), "compiled math left 2 values on the stack");
        assert_eq!(field(&diag, "count"), "2");
        assert!(diag.source().is_none());

        let diag = eval_arith_overflow_div_zero();
        assert_eq!(diag.key(), KEY_DSL_EVAL_ARITH_OVERFLOW_DIV_ZERO);
        assert_eq!(
            diag.message(),
            "arithmetic error: integer overflow or division by zero"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_arith_operand_needs_numeric(&right);
        assert_eq!(diag.key(), KEY_DSL_EVAL_ARITH_OPERAND_NEEDS_NUMERIC);
        assert_eq!(
            diag.message(),
            format!("Type Error: arithmetic requires Int or Float, found {right:?}")
        );
        assert_eq!(field(&diag, "got"), format!("{right:?}"));
        assert!(diag.source().is_none());

        let diag = eval_mod_operand_needs_int(&Value::float(1.5));
        assert_eq!(diag.key(), KEY_DSL_EVAL_MOD_OPERAND_NEEDS_INT);
        assert_eq!(
            diag.message(),
            "Type Error: modulo requires Int, found FLOAT(1.5)"
        );
        assert_eq!(field(&diag, "got"), "FLOAT(1.5)");
        assert!(diag.source().is_none());

        let diag = eval_float_div_zero();
        assert_eq!(diag.key(), KEY_DSL_EVAL_FLOAT_DIV_ZERO);
        assert_eq!(diag.message(), "arithmetic error: float division by zero");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_non_finite_result();
        assert_eq!(diag.key(), KEY_DSL_EVAL_NON_FINITE_RESULT);
        assert_eq!(diag.message(), "arithmetic error: non-finite float result");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_neg_overflow();
        assert_eq!(diag.key(), KEY_DSL_EVAL_NEG_OVERFLOW);
        assert_eq!(diag.message(), "arithmetic error: integer overflow");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_neg_needs_numeric(&right);
        assert_eq!(diag.key(), KEY_DSL_EVAL_NEG_NEEDS_NUMERIC);
        assert_eq!(
            diag.message(),
            format!("Type Error: unary '-' requires Int or Float, found {right:?}")
        );
        assert_eq!(field(&diag, "got"), format!("{right:?}"));
        assert!(diag.source().is_none());

        let diag = eval_condition_needs_truthy(&right);
        assert_eq!(diag.key(), KEY_DSL_EVAL_CONDITION_NEEDS_BOOL);
        assert_eq!(
            diag.message(),
            format!("Type Error: condition requires a truthy value, found {right:?}")
        );
        assert_eq!(field(&diag, "got"), format!("{right:?}"));
        assert!(diag.source().is_none());

        let diag = eval_not_needs_truthy(&right);
        assert_eq!(diag.key(), KEY_DSL_EVAL_NOT_NEEDS_BOOL);
        assert_eq!(
            diag.message(),
            format!("Type Error: unary '!' requires a truthy value, found {right:?}")
        );
        assert_eq!(field(&diag, "got"), format!("{right:?}"));
        assert!(diag.source().is_none());

        let diag = eval_expected_int("x");
        assert_eq!(diag.key(), KEY_DSL_EVAL_EXPECTED_INT);
        assert_eq!(diag.message(), "expected int, got \"x\"");
        assert_eq!(field(&diag, "got"), "x");
        assert!(diag.source().is_none());

        let diag = eval_dispatch_failed(&inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_DISPATCH_FAILED);
        assert_eq!(diag.message(), reason_text);
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = eval_dispatch_fallback("t");
        assert_eq!(diag.key(), KEY_DSL_EVAL_DISPATCH_FAILED);
        assert_eq!(diag.message(), "t");
        assert_eq!(field(&diag, "reason"), "t");
        assert!(diag.source().is_none());

        let diag = eval_stream_write_failed(&io_err);
        assert_eq!(diag.key(), KEY_DSL_EVAL_STREAM_WRITE_FAILED);
        assert_eq!(diag.message(), "boom");
        assert_eq!(field(&diag, "reason"), "boom");
        assert!(diag.source().is_none());

        let diag = eval_pipe_assertion_read_failed(&inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_PIPE_ASSERTION_READ_FAILED);
        assert_eq!(
            diag.message(),
            "step pipe assertion cannot read pipe: RUN exec form requires at least one argument"
        );
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = eval_with_io_unexpanded();
        assert_eq!(diag.key(), KEY_DSL_EVAL_WITH_IO_UNEXPANDED);
        assert_eq!(
            diag.message(),
            "WITH_IO block should have been expanded during parsing"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_with_io_geometry_needs_tty();
        assert_eq!(diag.key(), KEY_DSL_EVAL_WITH_IO_GEOMETRY_NEEDS_TTY);
        assert_eq!(
            diag.message(),
            "WITH_IO [rows]/[cols] need [tty] on the same step: geometry without a terminal has nothing to size"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_with_io_tty_no_stderr();
        assert_eq!(diag.key(), KEY_DSL_EVAL_WITH_IO_TTY_NO_STDERR);
        assert_eq!(
            diag.message(),
            "WITH_IO [tty] cannot bind stderr: the pty master carries stdout and stderr interleaved, so the two streams cannot demultiplex"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_with_io_tty_needs_run();
        assert_eq!(diag.key(), KEY_DSL_EVAL_WITH_IO_TTY_NEEDS_RUN);
        assert_eq!(
            diag.message(),
            "WITH_IO [tty] only wraps a RUN step: the pty master is one interleaved child stream, so terminal-unaware commands cannot run under it"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_with_io_duplicate_stream("stdin");
        assert_eq!(diag.key(), KEY_DSL_EVAL_WITH_IO_DUPLICATE_STREAM);
        assert_eq!(diag.message(), "WITH_IO declared stdin more than once");
        assert_eq!(field(&diag, "stream"), "stdin");
        assert!(diag.source().is_none());

        let diag = eval_pipe_handle_mismatch("ACT", &right);
        assert_eq!(diag.key(), KEY_DSL_EVAL_PIPE_HANDLE_MISMATCH);
        assert_eq!(
            diag.message(),
            format!("TypeMismatch: expected PIPE, got ACT ({right:?})")
        );
        assert_eq!(field(&diag, "actual"), "ACT");
        assert_eq!(field(&diag, "got"), format!("{right:?}"));
        assert!(diag.source().is_none());

        let diag = eval_async_cancelled();
        assert_eq!(diag.key(), KEY_EVAL_ASYNC_CANCELLED);
        assert_eq!(diag.message(), "ASYNC task cancelled");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_async_thread_panicked("d");
        assert_eq!(diag.key(), KEY_EVAL_ASYNC_THREAD_PANICKED);
        assert_eq!(diag.message(), "d");
        assert_eq!(field(&diag, "detail"), "d");
        assert!(diag.source().is_none());

        let diag = eval_run_snapshot_context("f", "s");
        assert_eq!(diag.key(), KEY_DSL_EVAL_SNAPSHOT_CONTEXT);
        assert_eq!(diag.message(), "f\ns");
        assert_eq!(field(&diag, "snapshot"), "s");
        assert!(diag.source().is_none());

        let status = oxdock_sys_test_utils::exit_status_from_code(1);
        let diag = eval_async_exit_status(Some(7), &status);
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASYNC_EXIT_STATUS);
        assert_eq!(diag.message(), "named ASYNC task 7 exited with status 1");
        assert_eq!(field(&diag, "task"), "7");
        assert_eq!(field(&diag, "code"), "1");
        assert!(!diag.fields().contains_key(FIELD_STATUS));
        assert!(diag.source().is_none());

        let diag = eval_async_exit_status(None, &status);
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASYNC_EXIT_STATUS);
        assert_eq!(diag.message(), "ASYNC process exited with status 1");
        assert!(!diag.fields().contains_key(FIELD_TASK));
        assert_eq!(field(&diag, "code"), "1");
        assert!(diag.source().is_none());

        let diag = eval_flow_crosses_remote(3, "BREAK");
        assert_eq!(diag.key(), KEY_DSL_EVAL_FLOW_CROSSES_REMOTE);
        assert_eq!(
            diag.message(),
            "step 3: BREAK cannot cross a REMOTE boundary"
        );
        assert_eq!(field(&diag, "step"), "3");
        assert_eq!(field(&diag, "flow"), "BREAK");
        assert!(diag.source().is_none());

        let diag = eval_stdin_lock_failed("READ");
        assert_eq!(diag.key(), KEY_DSL_EVAL_STDIN_LOCK_FAILED);
        assert_eq!(diag.message(), "failed to lock stdin for READ");
        assert_eq!(field(&diag, "func"), "READ");
        assert!(diag.source().is_none());

        let diag = eval_stdin_read_failed(Some("READ"), &io_err);
        assert_eq!(diag.key(), KEY_DSL_EVAL_STDIN_READ_FAILED);
        assert_eq!(diag.message(), "failed to read from stdin for READ: boom");
        assert_eq!(field(&diag, "func"), "READ");
        assert_eq!(field(&diag, "reason"), "boom");
        assert!(diag.source().is_none());

        let diag = eval_stdin_read_failed(None, &io_err);
        assert_eq!(diag.key(), KEY_DSL_EVAL_STDIN_READ_FAILED);
        assert_eq!(diag.message(), "failed to read from stdin: boom");
        assert!(!diag.fields().contains_key(FIELD_FUNC));
        assert_eq!(field(&diag, "reason"), "boom");
        assert!(diag.source().is_none());

        let diag = eval_break_outside_loop();
        assert_eq!(diag.key(), KEY_DSL_EVAL_BREAK_OUTSIDE_LOOP);
        assert_eq!(diag.message(), "BREAK outside loop");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_continue_outside_loop();
        assert_eq!(diag.key(), KEY_DSL_EVAL_CONTINUE_OUTSIDE_LOOP);
        assert_eq!(diag.message(), "CONTINUE outside loop");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_capture_flow_outside_loop(2, "BREAK");
        assert_eq!(diag.key(), KEY_DSL_EVAL_CAPTURE_FLOW_OUTSIDE_LOOP);
        assert_eq!(
            diag.message(),
            "step 2: BREAK outside loop (cannot be captured)"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "flow"), "BREAK");
        assert!(diag.source().is_none());

        let diag = eval_capture_return_outside_function(2);
        assert_eq!(diag.key(), KEY_DSL_EVAL_CAPTURE_RETURN_OUTSIDE_FUNCTION);
        assert_eq!(
            diag.message(),
            "step 2: RETURN outside function (cannot be captured)"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert!(diag.source().is_none());

        let diag = eval_block_flow_crosses_block(2, "BREAK");
        assert_eq!(diag.key(), KEY_DSL_EVAL_BLOCK_FLOW_CROSSES_BLOCK);
        assert_eq!(diag.message(), "step 2: BREAK cannot cross block boundary");
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "flow"), "BREAK");
        assert!(diag.source().is_none());

        let diag = eval_async_flow_crosses_async(2, "RETURN");
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASYNC_FLOW_CROSSES_ASYNC);
        assert_eq!(diag.message(), "step 2: RETURN cannot cross ASYNC boundary");
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "flow"), "RETURN");
        assert!(diag.source().is_none());

        let diag = eval_capture_with_io_stdout("LET");
        assert_eq!(diag.key(), KEY_DSL_EVAL_CAPTURE_WITH_IO_STDOUT);
        assert_eq!(
            diag.message(),
            "LET capture cannot use WITH_IO [stdout=$var]; the capture binds the RETURN value"
        );
        assert_eq!(field(&diag, "keyword"), "LET");
        assert!(diag.source().is_none());

        let diag = eval_capture_not_utf8("LET", "v", inner);
        assert_eq!(diag.key(), KEY_DSL_EVAL_CAPTURE_NOT_UTF8);
        assert_eq!(diag.message(), "LET $v capture is not valid UTF-8");
        assert_eq!(field(&diag, "keyword"), "LET");
        assert_eq!(field(&diag, "var"), "v");
        assert_eq!(field(&diag, "reason"), reason_text);
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_EVAL_RUN_EXEC_REQUIRES_ARG);
    }

    #[cfg(unix)]
    #[test]
    fn eval_async_exit_status_signal_rides_status_field_at_owner() {
        use std::error::Error as _;
        use std::os::unix::process::ExitStatusExt;
        let status = std::process::ExitStatus::from_raw(9);
        assert_eq!(status.code(), None);
        let diag = eval_async_exit_status(Some(7), &status);
        assert_eq!(diag.key(), KEY_DSL_EVAL_ASYNC_EXIT_STATUS);
        assert_eq!(field(&diag, "task"), "7");
        assert!(diag.fields().contains_key(FIELD_STATUS));
        assert!(!diag.fields().contains_key(FIELD_CODE));
        assert!(diag.source().is_none());
    }

    #[test]
    fn eval_for_std_type_messages_render_at_owner() {
        use std::error::Error as _;
        let inner = eval_run_exec_requires_arg();
        let reason_text = "RUN exec form requires at least one argument";
        let got = Value::int(0);

        let diag = eval_for_needs_key_value();
        assert_eq!(diag.key(), KEY_DSL_EVAL_FOR_NEEDS_KEY_VALUE);
        assert_eq!(
            diag.message(),
            "FOR loop over Map requires key and value bindings: FOR $k: STRING, $v: TYPE IN $map"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = eval_for_map_key_type("ACT");
        assert_eq!(diag.key(), KEY_DSL_EVAL_FOR_MAP_KEY_TYPE);
        assert_eq!(
            diag.message(),
            "FOR loop over MAP requires a STRING key variable, got ACT"
        );
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = eval_for_needs_list_or_map(&got);
        assert_eq!(diag.key(), KEY_DSL_EVAL_FOR_NEEDS_LIST_OR_MAP);
        assert_eq!(
            diag.message(),
            format!("FOR loop requires a List or Map iterable, found {got:?}")
        );
        assert_eq!(field(&diag, "got"), format!("{got:?}"));
        assert!(diag.source().is_none());

        let diag = std_unknown_type("n");
        assert_eq!(diag.key(), KEY_DSL_STD_UNKNOWN_TYPE);
        assert_eq!(diag.message(), "unknown type `n`");
        assert_eq!(field(&diag, "name"), "n");
        assert!(diag.source().is_none());

        let diag = std_contains_needle_type("ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_CONTAINS_NEEDLE_TYPE);
        assert_eq!(
            diag.message(),
            "CONTAINS needs a STRING needle for a STRING haystack, found `ACT`"
        );
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_contains_haystack_type("ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_CONTAINS_HAYSTACK_TYPE);
        assert_eq!(
            diag.message(),
            "CONTAINS needs a STRING or LIST haystack, found `ACT`"
        );
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_len_unexpected_type("ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_LEN_UNEXPECTED_TYPE);
        assert_eq!(
            diag.message(),
            "LEN needs a STRING, LIST, or MAP value, got `ACT`"
        );
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_semaphore_needs_positive(0);
        assert_eq!(diag.key(), KEY_DSL_STD_SEMAPHORE_NEEDS_POSITIVE);
        assert_eq!(
            diag.message(),
            "SEMAPHORE_NEW() requires a positive max, got 0"
        );
        assert_eq!(field(&diag, "max"), "0");
        assert!(diag.source().is_none());

        let diag = std_bool_needs_bool_or_string(&got);
        assert_eq!(diag.key(), KEY_DSL_STD_BOOL_NEEDS_BOOL_OR_STRING);
        assert_eq!(
            diag.message(),
            format!("BOOL needs a Bool or String, found {got:?}")
        );
        assert_eq!(field(&diag, "got"), format!("{got:?}"));
        assert!(diag.source().is_none());

        let diag = std_bool_cannot_coerce("CMD", "g");
        assert_eq!(diag.key(), KEY_DSL_STD_BOOL_CANNOT_COERCE);
        assert_eq!(diag.message(), "CMD cannot coerce \"g\" to BOOL");
        assert_eq!(field(&diag, "command"), "CMD");
        assert_eq!(field(&diag, "got"), "g");
        assert!(diag.source().is_none());

        let diag = std_path_abs_failed(&inner);
        assert_eq!(diag.key(), KEY_DSL_STD_PATH_ABS_FAILED);
        assert_eq!(diag.message(), format!("PATH_ABS: {reason_text}"));
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = std_path_base_failed(&inner);
        assert_eq!(diag.key(), KEY_DSL_STD_PATH_BASE_FAILED);
        assert_eq!(diag.message(), format!("PATH_BASE: {reason_text}"));
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = std_path_dir_failed(&inner);
        assert_eq!(diag.key(), KEY_DSL_STD_PATH_DIR_FAILED);
        assert_eq!(diag.message(), format!("PATH_DIR: {reason_text}"));
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = std_path_rel_failed(&inner);
        assert_eq!(diag.key(), KEY_DSL_STD_PATH_REL_FAILED);
        assert_eq!(diag.message(), format!("PATH_REL: {reason_text}"));
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let shell_err = shell_words::split("foo 'bar").expect_err("unclosed quote fails");
        let shell_text = format!("{shell_err}");
        let diag = std_shell_split_failed(&shell_err);
        assert_eq!(diag.key(), KEY_DSL_STD_SHELL_SPLIT_FAILED);
        assert_eq!(diag.message(), format!("SHELL_SPLIT_ARGS: {shell_text}"));
        assert_eq!(field(&diag, "reason"), shell_text);
        assert!(diag.source().is_none());

        let diag = std_parse_args_arity(2);
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_ARITY);
        assert_eq!(diag.message(), "PARSE_ARGS() expects 1 argument, got 2");
        assert_eq!(field(&diag, "got"), "2");
        assert!(diag.source().is_none());

        let diag = std_parse_args_bool_flag("f", "g");
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_BOOL_FLAG);
        assert_eq!(
            diag.message(),
            "PARSE_ARGS flag --f expects BOOL (true/false, 1/0, yes/no, on/off), got \"g\""
        );
        assert_eq!(field(&diag, "flag"), "f");
        assert_eq!(field(&diag, "got"), "g");
        assert!(diag.source().is_none());

        let diag = std_parse_args_bool_type("f", "ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_BOOL_TYPE);
        assert_eq!(
            diag.message(),
            "PARSE_ARGS flag --f expects BOOL, got `ACT`"
        );
        assert_eq!(field(&diag, "flag"), "f");
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_parse_args_needs_value("f");
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_NEEDS_VALUE);
        assert_eq!(
            diag.message(),
            "PARSE_ARGS flag --f needs a value: use --f=<value>"
        );
        assert_eq!(field(&diag, "flag"), "f");
        assert!(diag.source().is_none());

        let diag = std_parse_args_expects_int("f");
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_EXPECTS_INT);
        assert_eq!(diag.message(), "PARSE_ARGS flag --f expects INT");
        assert_eq!(field(&diag, "flag"), "f");
        assert!(diag.source().is_none());

        let diag = std_parse_args_expects_float("f");
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_EXPECTS_FLOAT);
        assert_eq!(diag.message(), "PARSE_ARGS flag --f expects FLOAT");
        assert_eq!(field(&diag, "flag"), "f");
        assert!(diag.source().is_none());

        let diag = std_parse_args_not_utf8();
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_NOT_UTF8);
        assert_eq!(diag.message(), "PARSE_ARGS: argument must be UTF-8");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let lex_err = lexopt::Error::UnexpectedOption("x".to_string());
        let lex_text = format!("{lex_err:#}");
        let diag = std_parse_args_lex_error(&lex_err);
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_LEX_ERROR);
        assert_eq!(diag.message(), format!("PARSE_ARGS: {lex_text}"));
        assert_eq!(field(&diag, "reason"), lex_text);
        assert!(diag.source().is_none());

        let diag = std_parse_args_schema_flag_empty();
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_SCHEMA_FLAG_EMPTY);
        assert_eq!(
            diag.message(),
            "PARSE_ARGS schema flag names must be non-empty"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = std_parse_args_duplicate_flag("f", Some("a"));
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_DUPLICATE_FLAG);
        assert_eq!(diag.message(), "PARSE_ARGS duplicate flag --f/--a");
        assert_eq!(field(&diag, "flag"), "f");
        assert_eq!(field(&diag, "display"), "--f/--a");
        assert!(diag.source().is_none());

        let diag = std_parse_args_duplicate_flag("f", None);
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_DUPLICATE_FLAG);
        assert_eq!(diag.message(), "PARSE_ARGS duplicate flag --f");
        assert_eq!(field(&diag, "flag"), "f");
        assert_eq!(field(&diag, "display"), "--f");
        assert!(diag.source().is_none());

        let diag = std_parse_args_missing_flag("f", Some("a"));
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_MISSING_FLAG);
        assert_eq!(diag.message(), "PARSE_ARGS missing required flag --f/--a");
        assert_eq!(field(&diag, "flag"), "f");
        assert_eq!(field(&diag, "display"), "--f/--a");
        assert!(diag.source().is_none());

        let diag = std_parse_args_missing_flag("f", None);
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_MISSING_FLAG);
        assert_eq!(diag.message(), "PARSE_ARGS missing required flag --f");
        assert_eq!(field(&diag, "flag"), "f");
        assert_eq!(field(&diag, "display"), "--f");
        assert!(diag.source().is_none());

        let diag = std_parse_args_unknown_flag("f");
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_UNKNOWN_FLAG);
        assert_eq!(diag.message(), "PARSE_ARGS unknown flag --f");
        assert_eq!(field(&diag, "flag"), "f");
        assert!(diag.source().is_none());

        let diag = std_parse_args_schema_type("n", &inner);
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_SCHEMA_TYPE);
        assert_eq!(
            diag.message(),
            format!("PARSE_ARGS schema type \"n\": {reason_text}")
        );
        assert_eq!(field(&diag, "name"), "n");
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = std_parse_args_schema_shape("n");
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_SCHEMA_SHAPE);
        assert_eq!(
            diag.message(),
            "PARSE_ARGS schema type \"n\" must be a MAP shape with scalar fields"
        );
        assert_eq!(field(&diag, "name"), "n");
        assert!(diag.source().is_none());

        let diag = std_parse_args_schema_field_type("f", "ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_SCHEMA_FIELD_TYPE);
        assert_eq!(
            diag.message(),
            "PARSE_ARGS schema for --f: type must be one of STRING, BOOL, INT, or FLOAT, got ACT"
        );
        assert_eq!(field(&diag, "field"), "f");
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_parse_args_arg_shape(&inner);
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_ARGS_ARG_SHAPE);
        assert_eq!(diag.message(), reason_text);
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = std_parse_flags_arity(2);
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_FLAGS_ARITY);
        assert_eq!(diag.message(), "PARSE_FLAGS() expects 1 argument, got 2");
        assert_eq!(field(&diag, "got"), "2");
        assert!(diag.source().is_none());

        let diag = std_parse_flags_positional(&["a".to_string(), "b".to_string()]);
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_FLAGS_POSITIONAL);
        assert_eq!(
            diag.message(),
            "PARSE_FLAGS() does not accept positional arguments; found a, b"
        );
        assert_eq!(field(&diag, "found"), "a, b");
        assert!(diag.source().is_none());

        let diag = std_parse_positionals_arity(2);
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_POSITIONALS_ARITY);
        assert_eq!(
            diag.message(),
            "PARSE_POSITIONALS() expects 1 argument, got 2"
        );
        assert_eq!(field(&diag, "got"), "2");
        assert!(diag.source().is_none());

        let diag = std_parse_byte_count_negative(-1);
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_BYTE_COUNT_NEGATIVE);
        assert_eq!(
            diag.message(),
            "PARSE_BYTE_COUNT needs a non-negative byte count, got -1"
        );
        assert_eq!(field(&diag, "got"), "-1");
        assert!(diag.source().is_none());

        let diag = std_parse_byte_count_integral(1.5);
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_BYTE_COUNT_INTEGRAL);
        assert_eq!(
            diag.message(),
            "PARSE_BYTE_COUNT needs an integral byte count, got 1.5"
        );
        assert_eq!(field(&diag, "got"), "1.5");
        assert!(diag.source().is_none());

        let diag = std_parse_byte_count_shape(&got);
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_BYTE_COUNT_SHAPE);
        assert_eq!(
            diag.message(),
            format!("PARSE_BYTE_COUNT needs a token or number, found {got:?}")
        );
        assert_eq!(field(&diag, "got"), format!("{got:?}"));
        assert!(diag.source().is_none());

        let diag = std_parse_byte_count_range("s");
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_BYTE_COUNT_RANGE);
        assert_eq!(diag.message(), "PARSE_BYTE_COUNT out of INT range: \"s\"");
        assert_eq!(field(&diag, "got"), "s");
        assert!(diag.source().is_none());

        let diag = std_int_non_integer_float(1.5);
        assert_eq!(diag.key(), KEY_DSL_STD_INT_NON_INTEGER_FLOAT);
        assert_eq!(
            diag.message(),
            "INT() requires an integer value, found FLOAT (1.5)"
        );
        assert_eq!(field(&diag, "got"), "1.5");
        assert!(diag.source().is_none());

        let diag = std_int_bad_string("s");
        assert_eq!(diag.key(), KEY_DSL_STD_INT_BAD_STRING);
        assert_eq!(
            diag.message(),
            "INT() requires an integer string, found \"s\""
        );
        assert_eq!(field(&diag, "got"), "s");
        assert!(diag.source().is_none());

        let diag = std_int_bad_type(&got);
        assert_eq!(diag.key(), KEY_DSL_STD_INT_BAD_TYPE);
        assert_eq!(
            diag.message(),
            format!("INT() requires an Int, Float, Bool, or String, found {got:?}")
        );
        assert_eq!(field(&diag, "got"), format!("{got:?}"));
        assert!(diag.source().is_none());

        let diag = std_float_non_finite_float(f64::INFINITY);
        assert_eq!(diag.key(), KEY_DSL_STD_FLOAT_NON_FINITE_FLOAT);
        assert_eq!(
            diag.message(),
            "FLOAT() requires a finite value, found FLOAT (inf)"
        );
        assert_eq!(field(&diag, "got"), "inf");
        assert!(diag.source().is_none());

        let diag = std_float_bad_string("s");
        assert_eq!(diag.key(), KEY_DSL_STD_FLOAT_BAD_STRING);
        assert_eq!(
            diag.message(),
            "FLOAT() requires a numeric string, found \"s\""
        );
        assert_eq!(field(&diag, "got"), "s");
        assert!(diag.source().is_none());

        let diag = std_float_non_finite_string("s");
        assert_eq!(diag.key(), KEY_DSL_STD_FLOAT_NON_FINITE_STRING);
        assert_eq!(
            diag.message(),
            "FLOAT() requires a finite value, found \"s\""
        );
        assert_eq!(field(&diag, "got"), "s");
        assert!(diag.source().is_none());

        let diag = std_float_bad_type(&got);
        assert_eq!(diag.key(), KEY_DSL_STD_FLOAT_BAD_TYPE);
        assert_eq!(
            diag.message(),
            format!("FLOAT() requires an Int, Float, or String, found {got:?}")
        );
        assert_eq!(field(&diag, "got"), format!("{got:?}"));
        assert!(diag.source().is_none());
    }

    #[test]
    fn eval_std_codec_load_text_messages_render_at_owner() {
        use std::error::Error as _;
        let inner = eval_run_exec_requires_arg();
        let reason_text = "RUN exec form requires at least one argument";

        let diag = std_format_byte_count_negative(-1);
        assert_eq!(diag.key(), KEY_DSL_STD_FORMAT_BYTE_COUNT_NEGATIVE);
        assert_eq!(
            diag.message(),
            "FORMAT_BYTE_COUNT needs a non-negative byte count, got -1"
        );
        assert_eq!(field(&diag, "got"), "-1");
        assert!(diag.source().is_none());

        let diag = std_format_duration_negative(-2);
        assert_eq!(diag.key(), KEY_DSL_STD_FORMAT_DURATION_NEGATIVE);
        assert_eq!(
            diag.message(),
            "FORMAT_DURATION needs non-negative milliseconds, got -2"
        );
        assert_eq!(field(&diag, "got"), "-2");
        assert!(diag.source().is_none());

        let diag = std_parse_duration_range("s");
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_DURATION_RANGE);
        assert_eq!(diag.message(), "PARSE_DURATION out of INT range: \"s\"");
        assert_eq!(field(&diag, "got"), "s");
        assert!(diag.source().is_none());

        let diag = std_to_json_non_finite_float(f64::INFINITY);
        assert_eq!(diag.key(), KEY_DSL_STD_TO_JSON_NON_FINITE_FLOAT);
        assert_eq!(diag.message(), "TO_JSON cannot encode non-finite float inf");
        assert_eq!(field(&diag, "got"), "inf");
        assert!(diag.source().is_none());

        let diag = std_to_json_unencodable("ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_TO_JSON_UNENCODABLE);
        assert_eq!(
            diag.message(),
            "TO_JSON cannot encode ACT values; use STRING, INT, FLOAT, BOOL, NULL, PATH, LIST, or MAP"
        );
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let json_err =
            serde_json::from_str::<serde_json::Value>("{bad").expect_err("bad JSON fails");
        let json_text = format!("{json_err}");
        let diag = std_to_json_encode_failed(&json_err);
        assert_eq!(diag.key(), KEY_DSL_STD_TO_JSON_ENCODE_FAILED);
        assert_eq!(diag.message(), format!("encode JSON: {json_text}"));
        assert_eq!(field(&diag, "reason"), json_text);
        assert!(diag.source().is_none());

        let diag = std_base64_encode_needs_string("ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_BASE64_ENCODE_NEEDS_STRING);
        assert_eq!(diag.message(), "BASE64_ENCODE expects a STRING, got ACT");
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_base64_decode_needs_string("ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_BASE64_DECODE_NEEDS_STRING);
        assert_eq!(diag.message(), "BASE64_DECODE expects a STRING, got ACT");
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let decode_err = base64::DecodeError::InvalidByte(0, b'!');
        let decode_text = format!("{decode_err}");
        let diag = std_base64_decode_failed("!!!", &decode_err);
        assert_eq!(diag.key(), KEY_DSL_STD_BASE64_DECODE_FAILED);
        assert_eq!(
            diag.message(),
            format!("BASE64_DECODE cannot decode \"!!!\": {decode_text}")
        );
        assert_eq!(field(&diag, "input"), "!!!");
        assert_eq!(field(&diag, "reason"), decode_text);
        assert!(diag.source().is_none());

        let diag = std_base64_decode_not_utf8();
        assert_eq!(diag.key(), KEY_DSL_STD_BASE64_DECODE_NOT_UTF8);
        assert_eq!(diag.message(), "BASE64_DECODE decoded bytes are not UTF-8");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = std_load_toml_needs_arg();
        assert_eq!(diag.key(), KEY_DSL_STD_LOAD_TOML_NEEDS_ARG);
        assert_eq!(diag.message(), "LOAD_TOML requires a path argument");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = std_load_toml_needs_string();
        assert_eq!(diag.key(), KEY_DSL_STD_LOAD_TOML_NEEDS_STRING);
        assert_eq!(
            diag.message(),
            "LOAD_TOML path argument must evaluate to a string"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = std_load_toml_resolve_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_STD_LOAD_TOML_RESOLVE_FAILED);
        assert_eq!(
            diag.message(),
            format!("failed to resolve TOML path 'p': {reason_text}")
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = std_load_toml_read_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_STD_LOAD_TOML_READ_FAILED);
        assert_eq!(
            diag.message(),
            format!("failed to read TOML file 'p': {reason_text}")
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let utf8_err = String::from_utf8(vec![0xff])
            .expect_err("invalid UTF-8 fails")
            .utf8_error();
        let utf8_text = format!("{utf8_err}");
        let diag = std_load_toml_not_utf8("p", &utf8_err);
        assert_eq!(diag.key(), KEY_DSL_STD_LOAD_TOML_NOT_UTF8);
        assert_eq!(
            diag.message(),
            format!("invalid UTF-8 in TOML file 'p': {utf8_text}")
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), utf8_text);
        assert!(diag.source().is_none());

        let toml_err = toml::from_str::<serde_json::Value>("a = ").expect_err("bad TOML fails");
        let toml_text = format!("{toml_err}");
        let diag = std_toml_parse_failed(&toml_err);
        assert_eq!(diag.key(), KEY_DSL_STD_TOML_PARSE_FAILED);
        assert_eq!(diag.message(), format!("TOML parse error: {toml_text}"));
        assert_eq!(field(&diag, "reason"), toml_text);
        assert!(diag.source().is_none());

        let diag = std_parse_toml_needs_string("ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_TOML_NEEDS_STRING);
        assert_eq!(diag.message(), "PARSE_TOML expects a STRING, got ACT");
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_load_json_needs_arg();
        assert_eq!(diag.key(), KEY_DSL_STD_LOAD_JSON_NEEDS_ARG);
        assert_eq!(diag.message(), "LOAD_JSON requires a path argument");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = std_load_json_needs_string();
        assert_eq!(diag.key(), KEY_DSL_STD_LOAD_JSON_NEEDS_STRING);
        assert_eq!(
            diag.message(),
            "LOAD_JSON path argument must evaluate to a string"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = std_load_json_resolve_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_STD_LOAD_JSON_RESOLVE_FAILED);
        assert_eq!(
            diag.message(),
            format!("failed to resolve JSON path 'p': {reason_text}")
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = std_load_json_read_failed("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_STD_LOAD_JSON_READ_FAILED);
        assert_eq!(
            diag.message(),
            format!("failed to read JSON file 'p': {reason_text}")
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = std_load_json_not_utf8("p", &utf8_err);
        assert_eq!(diag.key(), KEY_DSL_STD_LOAD_JSON_NOT_UTF8);
        assert_eq!(
            diag.message(),
            format!("invalid UTF-8 in JSON file 'p': {utf8_text}")
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), utf8_text);
        assert!(diag.source().is_none());

        let diag = std_json_parse_failed(&json_err);
        assert_eq!(diag.key(), KEY_DSL_STD_JSON_PARSE_FAILED);
        assert_eq!(diag.message(), format!("JSON parse error: {json_text}"));
        assert_eq!(field(&diag, "reason"), json_text);
        assert!(diag.source().is_none());

        let diag = std_parse_json_needs_string("ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_PARSE_JSON_NEEDS_STRING);
        assert_eq!(diag.message(), "PARSE_JSON expects a STRING, got ACT");
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_glob_needs_arg();
        assert_eq!(diag.key(), KEY_DSL_STD_GLOB_NEEDS_ARG);
        assert_eq!(diag.message(), "GLOB requires a pattern argument");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = std_glob_needs_string();
        assert_eq!(diag.key(), KEY_DSL_STD_GLOB_NEEDS_STRING);
        assert_eq!(
            diag.message(),
            "GLOB pattern argument must evaluate to a string"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = std_glob_resolve_failed(&inner);
        assert_eq!(diag.key(), KEY_DSL_STD_GLOB_RESOLVE_FAILED);
        assert_eq!(diag.message(), reason_text);
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let io_err = std::io::Error::other("denied");
        let io_text = format!("{io_err}");
        let diag = std_glob_list_failed(&io_err);
        assert_eq!(diag.key(), KEY_DSL_STD_GLOB_LIST_FAILED);
        assert_eq!(diag.message(), io_text);
        assert_eq!(field(&diag, "reason"), io_text);
        assert!(diag.source().is_none());

        let diag = std_cargo_workspace_no_workspace("Cargo.toml");
        assert_eq!(diag.key(), KEY_DSL_STD_CARGO_WORKSPACE_NO_WORKSPACE);
        assert_eq!(
            diag.message(),
            "Cargo manifest 'Cargo.toml' has no [workspace] table"
        );
        assert_eq!(field(&diag, "path"), "Cargo.toml");
        assert!(diag.source().is_none());

        let diag = std_cargo_workspace_manifest_failed("Cargo.toml", "denied");
        assert_eq!(diag.key(), KEY_DSL_STD_CARGO_WORKSPACE_MANIFEST_FAILED);
        assert_eq!(
            diag.message(),
            "failed to load Cargo manifest 'Cargo.toml': denied"
        );
        assert_eq!(field(&diag, "path"), "Cargo.toml");
        assert_eq!(field(&diag, "reason"), "denied");
        assert!(diag.source().is_none());

        let diag =
            std_cargo_workspace_invalid_shape("workspace.members", "a list of strings", "STRING");
        assert_eq!(diag.key(), KEY_DSL_STD_CARGO_WORKSPACE_INVALID_SHAPE);
        assert_eq!(
            diag.message(),
            "Cargo manifest 'workspace.members' must be a list of strings, got STRING"
        );
        assert_eq!(field(&diag, "field"), "workspace.members");
        assert_eq!(field(&diag, "expected"), "a list of strings");
        assert_eq!(field(&diag, "actual"), "STRING");
        assert!(diag.source().is_none());

        let diag = std_cargo_workspace_invalid_entry(
            "workspace.members",
            "../outside",
            "entry must not contain a '..' component",
        );
        assert_eq!(diag.key(), KEY_DSL_STD_CARGO_WORKSPACE_INVALID_ENTRY);
        assert_eq!(
            diag.message(),
            "Cargo manifest 'workspace.members' entry '../outside' is invalid: entry must not contain a '..' component"
        );
        assert_eq!(field(&diag, "field"), "workspace.members");
        assert_eq!(field(&diag, "value"), "../outside");
        assert_eq!(
            field(&diag, "reason"),
            "entry must not contain a '..' component"
        );
        assert!(diag.source().is_none());

        let diag = std_cargo_workspace_glob_failed("crates/[", "invalid pattern");
        assert_eq!(diag.key(), KEY_DSL_STD_CARGO_WORKSPACE_GLOB_FAILED);
        assert_eq!(
            diag.message(),
            "failed to expand Cargo workspace pattern 'crates/[': invalid pattern"
        );
        assert_eq!(field(&diag, "pattern"), "crates/[");
        assert_eq!(field(&diag, "reason"), "invalid pattern");
        assert!(diag.source().is_none());

        let diag =
            std_cargo_package_not_found("ghost", &["crates/alpha".to_string(), ".".to_string()]);
        assert_eq!(diag.key(), KEY_DSL_STD_CARGO_PACKAGE_NOT_FOUND);
        assert_eq!(
            diag.message(),
            "CARGO_PACKAGE_DIR found no workspace member package named 'ghost' (members: crates/alpha, .)"
        );
        assert_eq!(field(&diag, "name"), "ghost");
        assert_eq!(field(&diag, "known"), "crates/alpha, .");
        assert!(diag.source().is_none());

        let diag = std_cargo_package_not_found("ghost", &[]);
        assert_eq!(
            diag.message(),
            "CARGO_PACKAGE_DIR found no workspace member package named 'ghost' (members: none)"
        );

        let diag =
            std_cargo_package_ambiguous("dup", &["crates/a".to_string(), "crates/b".to_string()]);
        assert_eq!(diag.key(), KEY_DSL_STD_CARGO_PACKAGE_AMBIGUOUS);
        assert_eq!(
            diag.message(),
            "CARGO_PACKAGE_DIR package name 'dup' is ambiguous: crates/a, crates/b"
        );
        assert_eq!(field(&diag, "name"), "dup");
        assert_eq!(field(&diag, "known"), "crates/a, crates/b");
        assert!(diag.source().is_none());

        let diag = std_has_key_needs_map("ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_HAS_KEY_NEEDS_MAP);
        assert_eq!(
            diag.message(),
            "HAS_KEY expects a MAP as its first argument, got ACT"
        );
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_map_set_needs_map("ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_MAP_SET_NEEDS_MAP);
        assert_eq!(
            diag.message(),
            "MAP_SET expects a MAP as its first argument, got ACT"
        );
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_map_set_duplicate("k");
        assert_eq!(diag.key(), KEY_DSL_STD_MAP_SET_DUPLICATE);
        assert_eq!(diag.message(), "MAP_SET duplicate key 'k'");
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());

        let diag = std_map_get_non_map_intermediate("workspace.metadata", "ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_MAP_GET_NON_MAP_INTERMEDIATE);
        assert_eq!(
            diag.message(),
            "MAP_GET path 'workspace.metadata' is ACT, not MAP"
        );
        assert_eq!(field(&diag, "path"), "workspace.metadata");
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_merge_maps_needs_list("ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_MERGE_MAPS_NEEDS_LIST);
        assert_eq!(diag.message(), "MERGE_MAPS expects a LIST of MAPs, got ACT");
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_merge_maps_needs_map(1, "ACT");
        assert_eq!(diag.key(), KEY_DSL_STD_MERGE_MAPS_NEEDS_MAP);
        assert_eq!(diag.message(), "MERGE_MAPS element 1 is ACT, not MAP");
        assert_eq!(field(&diag, "index"), "1");
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());

        let diag = std_merge_maps_duplicate("k");
        assert_eq!(diag.key(), KEY_DSL_STD_MERGE_MAPS_DUPLICATE);
        assert_eq!(
            diag.message(),
            "duplicate values key 'k'; later files must not repeat it under fail_on_duplicate"
        );
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());

        let pattern = "[".to_owned();
        let regex_err = regex::Regex::new(&pattern).expect_err("open class fails");
        let regex_text = format!("{regex_err}");
        let diag = std_text_invalid_pattern("F", "[", &regex_err);
        assert_eq!(diag.key(), KEY_DSL_STD_TEXT_INVALID_PATTERN);
        assert_eq!(
            diag.message(),
            format!("F invalid pattern \"[\": {regex_text}")
        );
        assert_eq!(field(&diag, "func"), "F");
        assert_eq!(field(&diag, "pattern"), "[");
        assert_eq!(field(&diag, "reason"), regex_text);
        assert!(diag.source().is_none());

        let diag = std_text_needs_search("F");
        assert_eq!(diag.key(), KEY_DSL_STD_TEXT_NEEDS_SEARCH);
        assert_eq!(diag.message(), "F needs a non-empty search string");
        assert_eq!(field(&diag, "func"), "F");
        assert!(diag.source().is_none());

        let diag = std_text_needs_needle("F");
        assert_eq!(diag.key(), KEY_DSL_STD_TEXT_NEEDS_NEEDLE);
        assert_eq!(diag.message(), "F needs a non-empty needle");
        assert_eq!(field(&diag, "func"), "F");
        assert!(diag.source().is_none());

        let diag = std_text_needs_one_based_start("F", 0);
        assert_eq!(diag.key(), KEY_DSL_STD_TEXT_NEEDS_ONE_BASED_START);
        assert_eq!(diag.message(), "F needs a 1-based start line, got 0");
        assert_eq!(field(&diag, "func"), "F");
        assert_eq!(field(&diag, "from"), "0");
        assert!(diag.source().is_none());

        let diag = std_text_needs_ordered_range("F", 3, 1);
        assert_eq!(diag.key(), KEY_DSL_STD_TEXT_NEEDS_ORDERED_RANGE);
        assert_eq!(diag.message(), "F needs start <= end, got 3..=1");
        assert_eq!(field(&diag, "func"), "F");
        assert_eq!(field(&diag, "from"), "3");
        assert_eq!(field(&diag, "to"), "1");
        assert!(diag.source().is_none());

        let diag = std_pipe_needs_step_io("F");
        assert_eq!(diag.key(), KEY_DSL_STD_PIPE_NEEDS_STEP_IO);
        assert_eq!(
            diag.message(),
            "F on PIPE input needs step IO, unavailable to placeholder calls; pass a STRING there"
        );
        assert_eq!(field(&diag, "func"), "F");
        assert!(diag.source().is_none());
    }

    #[test]
    fn eval_json_handle_messages_render_at_owner() {
        use std::error::Error as _;

        let other: serde_json::Value = serde_json::from_str("42").expect("number parses");
        let diag = json_handle_needs_object(&other);
        assert_eq!(diag.key(), KEY_DSL_JSON_HANDLE_NEEDS_OBJECT);
        assert_eq!(
            diag.message(),
            "HANDLE argument must be an object like {\"task_id\": 7}, got 42"
        );
        assert_eq!(field(&diag, "got"), "42");
        assert!(diag.source().is_none());

        let diag = json_handle_exact_shape();
        assert_eq!(diag.key(), KEY_DSL_JSON_HANDLE_EXACT_SHAPE);
        assert_eq!(
            diag.message(),
            "HANDLE argument must be exactly {\"task_id\": N} with no other keys"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = json_handle_task_id_positive();
        assert_eq!(diag.key(), KEY_DSL_JSON_HANDLE_TASK_ID_POSITIVE);
        assert_eq!(
            diag.message(),
            "HANDLE argument `task_id` must be a positive integer"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = json_handle_encode_needs_handle("ACT");
        assert_eq!(diag.key(), KEY_DSL_JSON_HANDLE_ENCODE_NEEDS_HANDLE);
        assert_eq!(
            diag.message(),
            "cannot encode ACT as HANDLE; expected a task handle"
        );
        assert_eq!(field(&diag, "actual"), "ACT");
        assert!(diag.source().is_none());
    }

    #[test]
    fn eval_func_registry_messages_render_at_owner() {
        use std::error::Error as _;

        let diag = import_const_forward_failed("chain broke");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_CONST_FORWARD_FAILED);
        assert_eq!(diag.message(), "chain broke");
        assert_eq!(field(&diag, "reason"), "chain broke");
        assert!(diag.source().is_none());

        let diag = import_flow_crosses_boundary("BREAK", 2, "p");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_FLOW_CROSSES_BOUNDARY);
        assert_eq!(
            diag.message(),
            "step 2: BREAK cannot cross import boundary (in IMPORT `p`)"
        );
        assert_eq!(field(&diag, "flow"), "BREAK");
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "path"), "p");
        assert!(diag.source().is_none());

        let diag = func_zero_value_missing("INT");
        assert_eq!(diag.key(), KEY_DSL_FUNC_ZERO_VALUE_MISSING);
        assert_eq!(
            diag.message(),
            "no zero value for INT; omit the `?` or pass the argument explicitly"
        );
        assert_eq!(field(&diag, "spelling"), "INT");
        assert!(diag.source().is_none());

        let diag = func_shadow_reserved("n");
        assert_eq!(diag.key(), KEY_DSL_FUNC_SHADOW_RESERVED);
        assert_eq!(diag.message(), "cannot shadow reserved function `n`");
        assert_eq!(field(&diag, "name"), "n");
        assert!(diag.source().is_none());

        let diag = func_duplicate_in_scope("n");
        assert_eq!(diag.key(), KEY_DSL_FUNC_DUPLICATE_IN_SCOPE);
        assert_eq!(diag.message(), "duplicate function `n` in same scope");
        assert_eq!(field(&diag, "name"), "n");
        assert!(diag.source().is_none());

        let diag = func_export_unknown("n");
        assert_eq!(diag.key(), KEY_DSL_FUNC_EXPORT_UNKNOWN);
        assert_eq!(
            diag.message(),
            "EXPORT `n` matches no defined script function or known host function"
        );
        assert_eq!(field(&diag, "name"), "n");
        assert!(diag.source().is_none());

        let diag = func_placeholder_unknown("m", "f", &["b".to_string(), "a".to_string()]);
        assert_eq!(diag.key(), KEY_DSL_FUNC_PLACEHOLDER_UNKNOWN);
        assert_eq!(
            diag.message(),
            "unknown placeholder function `m::f`; known functions: a, b"
        );
        assert_eq!(field(&diag, "module"), "m");
        assert_eq!(field(&diag, "name"), "f");
        assert_eq!(field(&diag, "known"), "a, b");
        assert!(diag.source().is_none());

        let diag = func_describe_unqualified("n");
        assert_eq!(diag.key(), KEY_DSL_FUNC_DESCRIBE_UNQUALIFIED);
        assert_eq!(
            diag.message(),
            "unknown function `n`: FUNC_DESCRIBE requires a qualified name (e.g. `STD::n`)"
        );
        assert_eq!(field(&diag, "name"), "n");
        assert!(diag.source().is_none());

        let diag = func_unknown("n");
        assert_eq!(diag.key(), KEY_DSL_FUNC_UNKNOWN);
        assert_eq!(diag.message(), "unknown function `n`");
        assert_eq!(field(&diag, "name"), "n");
        assert!(diag.source().is_none());
    }

    #[test]
    fn eval_mcp_messages_render_at_owner() {
        use std::error::Error as _;

        let diag = mcp_export_type_unknown("T");
        assert_eq!(diag.key(), KEY_DSL_MCP_EXPORT_TYPE_UNKNOWN);
        assert_eq!(
            diag.message(),
            "EXPORT TYPE `T` matches no local TYPE and no imported file exports it"
        );
        assert_eq!(field(&diag, "name"), "T");
        assert!(diag.source().is_none());

        let diag = mcp_break_outside_loop(2);
        assert_eq!(diag.key(), KEY_DSL_MCP_BREAK_OUTSIDE_LOOP);
        assert_eq!(diag.message(), "step 2: BREAK outside loop");
        assert_eq!(field(&diag, "step"), "2");
        assert!(diag.source().is_none());

        let diag = mcp_continue_outside_loop(3);
        assert_eq!(diag.key(), KEY_DSL_MCP_CONTINUE_OUTSIDE_LOOP);
        assert_eq!(diag.message(), "step 3: CONTINUE outside loop");
        assert_eq!(field(&diag, "step"), "3");
        assert!(diag.source().is_none());

        let diag = mcp_return_outside_function(4);
        assert_eq!(diag.key(), KEY_DSL_MCP_RETURN_OUTSIDE_FUNCTION);
        assert_eq!(
            diag.message(),
            "step 4: RETURN outside function, ASYNC task, or LET block"
        );
        assert_eq!(field(&diag, "step"), "4");
        assert!(diag.source().is_none());

        let diag = mcp_unknown_tool("tool");
        assert_eq!(diag.key(), KEY_DSL_MCP_UNKNOWN_TOOL);
        assert_eq!(diag.message(), "unknown MCP tool `tool`");
        assert_eq!(field(&diag, "tool"), "tool");
        assert!(diag.source().is_none());

        let inner = mcp_unknown_tool("tool");
        let diag = mcp_call_failed(&inner, "out", "err");
        assert_eq!(diag.key(), KEY_DSL_MCP_CALL_FAILED);
        assert_eq!(
            diag.message(),
            "unknown MCP tool `tool`\n--- captured stdout ---\nout\n--- captured stderr ---\nerr"
        );
        assert_eq!(field(&diag, "reason"), "unknown MCP tool `tool`");
        assert!(diag.source().is_none());

        let diag = mcp_call_failed(&inner, "", "");
        assert_eq!(diag.message(), "unknown MCP tool `tool`");
        assert!(diag.source().is_none());

        assert_eq!(tail_chars("abcdef", 3), "def");
        assert_eq!(tail_chars("ab", 5), "ab");
        assert_eq!(tail_chars("aé中🦀", 2), "中🦀");
    }

    #[test]
    fn eval_import_load_messages_render_at_owner() {
        use std::error::Error as _;

        let diag = import_cycle(&["a".to_string(), "b".to_string(), "a".to_string()]);
        assert_eq!(diag.key(), KEY_DSL_IMPORT_CYCLE);
        assert_eq!(diag.message(), "IMPORT cycle detected: a -> b -> a");
        assert_eq!(field(&diag, "chain"), "a -> b -> a");
        assert!(diag.source().is_none());

        let diag = import_depth_limit(8, "p");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_DEPTH_LIMIT);
        assert_eq!(diag.message(), "IMPORT depth limit exceeded (8): `p`");
        assert_eq!(field(&diag, "max"), "8");
        assert_eq!(field(&diag, "path"), "p");
        assert!(diag.source().is_none());

        let diag = import_not_found("p");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_NOT_FOUND);
        assert_eq!(
            diag.message(),
            "IMPORT `p` not found: the file must exist when the run starts (generated imports are not supported)"
        );
        assert_eq!(field(&diag, "path"), "p");
        assert!(diag.source().is_none());

        let inner = import_not_found("q");
        let diag = import_cannot_resolve("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_IMPORT_CANNOT_RESOLVE);
        assert_eq!(
            diag.message(),
            "IMPORT `p` cannot be resolved: IMPORT `q` not found: the file must exist when the run starts (generated imports are not supported)"
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(
            field(&diag, "reason"),
            "IMPORT `q` not found: the file must exist when the run starts (generated imports are not supported)"
        );
        assert!(diag.source().is_none());

        let diag = import_cannot_read("p", &inner);
        assert_eq!(diag.key(), KEY_DSL_IMPORT_CANNOT_READ);
        assert_eq!(
            diag.message(),
            "IMPORT `p` cannot be read: IMPORT `q` not found: the file must exist when the run starts (generated imports are not supported)"
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(
            field(&diag, "reason"),
            "IMPORT `q` not found: the file must exist when the run starts (generated imports are not supported)"
        );
        assert!(diag.source().is_none());

        let bytes = vec![b'a', 0xFF, b'b'];
        let err = std::str::from_utf8(&bytes).expect_err("0xFF is never valid UTF-8");
        let err_text = format!("{err}");
        let diag = import_bad_utf8("p", &err);
        assert_eq!(diag.key(), KEY_DSL_IMPORT_BAD_UTF8);
        assert_eq!(
            diag.message(),
            format!("IMPORT `p` is not valid UTF-8: {err_text}")
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), err_text);
        assert!(diag.source().is_none());
    }

    #[test]
    fn eval_import_member_messages_render_at_owner() {
        use std::error::Error as _;

        let diag = import_missing_export("p", "FUNC", "f");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_MISSING_EXPORT);
        assert_eq!(diag.message(), "IMPORT `p` does not export `f`");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "kind"), "FUNC");
        assert_eq!(field(&diag, "name"), "f");
        assert!(diag.source().is_none());

        let diag = import_missing_export("p", "TYPE", "t");
        assert_eq!(diag.message(), "IMPORT `p` does not export TYPE `t`");
        assert!(diag.source().is_none());

        let diag = import_unknown_member("p", "function", "f");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_UNKNOWN_MEMBER);
        assert_eq!(diag.message(), "IMPORT `p` has no such function `f`");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "noun"), "function");
        assert_eq!(field(&diag, "name"), "f");
        assert!(diag.source().is_none());

        let inner = import_not_found("q");
        let reason_text = format!("{inner:#}");
        let diag = import_unknown_type("p", "t", Some(inner));
        assert_eq!(diag.key(), KEY_DSL_IMPORT_UNKNOWN_TYPE);
        assert_eq!(
            diag.message(),
            format!("IMPORT `p` has no such TYPE `t`: {reason_text}")
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "name"), "t");
        assert!(diag.source().is_none());

        let diag = import_unknown_type("p", "t", None);
        assert_eq!(diag.message(), "IMPORT `p` has no such TYPE `t`");
        assert!(diag.source().is_none());

        let inner = import_not_found("q");
        let reason_text = format!("{inner:#}");
        let diag = import_failed_validation("p", inner);
        assert_eq!(diag.key(), KEY_DSL_IMPORT_FAILED_VALIDATION);
        assert_eq!(
            diag.message(),
            format!("IMPORT `p` failed validation: {reason_text}")
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "reason"), reason_text);
        assert!(diag.source().is_none());

        let diag = import_stateful_harvest("p", "f");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_STATEFUL_HARVEST);
        assert_eq!(
            diag.message(),
            "IMPORT `p` cannot harvest stateful function `f`: import the file"
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "offender"), "f");
        assert!(diag.source().is_none());

        let diag = import_unknown_function("p", "f");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_UNKNOWN_FUNCTION);
        assert_eq!(diag.message(), "IMPORT `p` has no such function `f`");
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "name"), "f");
        assert!(diag.source().is_none());

        let diag = import_type_collision("p", "t", "a", "b");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_TYPE_COLLISION);
        assert_eq!(
            diag.message(),
            "IMPORT `p` TYPE `t` collides: already defined with target `a`, new target `b`"
        );
        assert_eq!(field(&diag, "path"), "p");
        assert_eq!(field(&diag, "name"), "t");
        assert_eq!(field(&diag, "existing"), "a");
        assert_eq!(field(&diag, "target"), "b");
        assert!(diag.source().is_none());

        let diag = import_const_no_alias("A::C", "a");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_CONST_NO_ALIAS);
        assert_eq!(
            diag.message(),
            "unknown CONST `A::C`: no import alias `a` exports that name"
        );
        assert_eq!(field(&diag, "name"), "A::C");
        assert_eq!(field(&diag, "alias"), "a");
        assert!(diag.source().is_none());

        let diag = import_const_hinted("A::C", "hint text");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_CONST_HINTED);
        assert_eq!(diag.message(), "unknown CONST `A::C`: hint text");
        assert_eq!(field(&diag, "name"), "A::C");
        assert_eq!(field(&diag, "hint"), "hint text");
        assert!(diag.source().is_none());

        let diag = import_const_unknown("A::C");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_CONST_UNKNOWN);
        assert_eq!(diag.message(), "unknown CONST `A::C`");
        assert_eq!(field(&diag, "name"), "A::C");
        assert!(diag.source().is_none());

        let diag = import_const_uninitialized("A::C");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_CONST_UNINITIALIZED);
        assert_eq!(
            diag.message(),
            "`A::C` cannot be read: the module was harvested but never initialized; import the file"
        );
        assert_eq!(field(&diag, "name"), "A::C");
        assert!(diag.source().is_none());

        let diag = import_const_is_let("A::C");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_CONST_IS_LET);
        assert_eq!(
            diag.message(),
            "`A::C` is a LET binding and cannot be exported: only CONST bindings cross the module boundary"
        );
        assert_eq!(field(&diag, "name"), "A::C");
        assert!(diag.source().is_none());
    }

    #[test]
    fn exit_requested_code_round_trips_at_owner() {
        let diag = eval_exit_requested(7);
        assert_eq!(diag.key(), KEY_EVAL_EXIT_REQUESTED);
        assert_eq!(diag.message(), "EXIT requested with code 7");
        assert_eq!(field(&diag, "code"), "7");
        assert_eq!(eval_exit_requested_code(&diag), Some(7));
        let other = func_arg_must_be_string("F", "p");
        assert_eq!(eval_exit_requested_code(&other), None);
    }

    #[test]
    fn read_file_failed_carries_reason_and_source() {
        use std::error::Error as _;
        let err = eval_read_file_failed(&std::io::Error::other("x"));
        assert_eq!(err.key(), KEY_DSL_EVAL_READ_FILE_FAILED);
        assert_eq!(err.message(), "failed to read from file");
        assert_eq!(field(&err, "reason"), "x");
        let source = err
            .source()
            .expect("chained io source")
            .downcast_ref::<std::io::Error>()
            .expect("source keeps its io type");
        assert_eq!(source.kind(), std::io::ErrorKind::Other);
    }
}
