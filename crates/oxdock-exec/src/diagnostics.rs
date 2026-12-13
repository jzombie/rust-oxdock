//! Executor diagnostics for the bound executor: host-function
//! argument and call failures, fail-closed bind guards, task plus
//! isolation guards, remote, run, pipe, sleep, copy, symlink,
//! archive, unarchive, workdir, dir, listing, read, write, append,
//! remove, expand, install, prompt, and list guards, the
//! keyed pipeline exit request, and the chunk-read failure.
//!
//! One constructor per failure shape. Stable keys, structured
//! fields, and whole-sentence templates. Call sites pass decoded
//! values, never `format!` strings; joining and quoting live here.
//! The field keys below spell the same wire fields used by the
//! remaining core diagnostics. Core builds these diagnostics only
//! through the re-exported constructors, so each spelling has one
//! owner.

use oxdock_diagnostics::{Diagnostic, flatten_chain};
use oxdock_types::{
    KEYWORD_APPEND, KEYWORD_APPEND_LINE, KEYWORD_ARCHIVE, KEYWORD_CANCEL, KEYWORD_COPY,
    KEYWORD_COPY_GIT, KEYWORD_EXIT, KEYWORD_EXPAND, KEYWORD_FUNC, KEYWORD_INSTALL,
    KEYWORD_ISOLATED, KEYWORD_LET, KEYWORD_LIST_APPEND, KEYWORD_LS, KEYWORD_MKDIR, KEYWORD_PROMPT,
    KEYWORD_READ, KEYWORD_READ_LINE, KEYWORD_REMOTE, KEYWORD_REMOVE, KEYWORD_RUN,
    KEYWORD_SET_EXECUTABLE, KEYWORD_SLEEP, KEYWORD_SYMLINK, KEYWORD_TIMEOUT, KEYWORD_UNARCHIVE,
    KEYWORD_WITH_IO, KEYWORD_WORKDIR, KEYWORD_WRITE, PERMIT_TYPE_NAME, PIPE_TYPE_NAME,
    SEMAPHORE_TYPE_NAME, STRING_TYPE_NAME, Value,
};

/// Structured field keys used by the constructors below.
const FIELD_ACTUAL: &str = "actual";
const FIELD_ALLOWED: &str = "allowed";
const FIELD_ARGV: &str = "argv";
const FIELD_BUDGET: &str = "budget";
const FIELD_CAP: &str = "cap";
const FIELD_CHILD: &str = "child";
const FIELD_CODE: &str = "code";
const FIELD_COMMAND: &str = "command";
const FIELD_DISPLAY: &str = "display";
const FIELD_DST: &str = "dst";
const FIELD_ENV: &str = "env";
const FIELD_EXPECTED: &str = "expected";
const FIELD_FLOW: &str = "flow";
const FIELD_FROM: &str = "from";
const FIELD_FUNCTION: &str = "function";
const FIELD_GOT: &str = "got";
const FIELD_HINT: &str = "hint";
const FIELD_MAX: &str = "max";
const FIELD_MESSAGE: &str = "message";
const FIELD_MIN: &str = "min";
const FIELD_NAME: &str = "name";
const FIELD_PARAM: &str = "param";
const FIELD_PATH: &str = "path";
const FIELD_RAW: &str = "raw";
const FIELD_REASON: &str = "reason";
const FIELD_REL: &str = "rel";
const FIELD_REV: &str = "rev";
const FIELD_SRC: &str = "src";
const FIELD_STATUS: &str = "status";
const FIELD_STEP: &str = "step";
const FIELD_TARGET: &str = "target";
const FIELD_TO: &str = "to";
const FIELD_VALUE: &str = "value";
const FIELD_VAR: &str = "var";
const FIELD_VERB: &str = "verb";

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
        ];
        keys.sort_unstable();
        let before = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), before, "every owned key is distinct");
        assert_eq!(
            keys.len(),
            122,
            "all one hundred twenty-two owned keys are listed"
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

        let diag = eval_run_exec_pipe_arg();
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_EXEC_PIPE_ARG);
        assert_eq!(
            diag.message(),
            "cannot pass PIPE as a command argument: pipes carry streams between steps, not text. Capture the producing step's output with LET $var: STRING = ... instead."
        );
        assert!(diag.fields().is_empty());

        let diag = eval_run_exec_semaphore_arg();
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_EXEC_SEMAPHORE_ARG);
        assert_eq!(
            diag.message(),
            "cannot pass SEMAPHORE as a command argument: semaphores coordinate task access between steps, not text."
        );
        assert!(diag.fields().is_empty());

        let diag = eval_run_exec_permit_arg();
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_EXEC_PERMIT_ARG);
        assert_eq!(
            diag.message(),
            "cannot pass PERMIT as a command argument: permits grant scoped task access, not text."
        );
        assert!(diag.fields().is_empty());

        let diag = eval_run_exec_element_needs_string("map");
        assert_eq!(diag.key(), KEY_DSL_EVAL_RUN_EXEC_ELEMENT_NEEDS_STRING);
        assert_eq!(
            diag.message(),
            "RUN exec form element must be a string, got map"
        );
        assert_eq!(field(&diag, "got"), "map");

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
