//! Executor diagnostics for the bound executor: host-function
//! argument and call failures, fail-closed bind guards, task plus
//! isolation guards, remote guards, run guards, the keyed pipeline
//! exit request, and the chunk-read failure.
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
    KEYWORD_CANCEL, KEYWORD_COPY, KEYWORD_EXIT, KEYWORD_FUNC, KEYWORD_ISOLATED, KEYWORD_REMOTE,
    KEYWORD_RUN, KEYWORD_TIMEOUT, KEYWORD_WITH_IO, Value,
};

/// Structured field keys used by the constructors below.
const FIELD_ACTUAL: &str = "actual";
const FIELD_ALLOWED: &str = "allowed";
const FIELD_ARGV: &str = "argv";
const FIELD_BUDGET: &str = "budget";
const FIELD_CAP: &str = "cap";
const FIELD_CODE: &str = "code";
const FIELD_COMMAND: &str = "command";
const FIELD_ENV: &str = "env";
const FIELD_EXPECTED: &str = "expected";
const FIELD_FLOW: &str = "flow";
const FIELD_FUNCTION: &str = "function";
const FIELD_GOT: &str = "got";
const FIELD_HINT: &str = "hint";
const FIELD_MAX: &str = "max";
const FIELD_MIN: &str = "min";
const FIELD_NAME: &str = "name";
const FIELD_PARAM: &str = "param";
const FIELD_REASON: &str = "reason";
const FIELD_REL: &str = "rel";
const FIELD_STATUS: &str = "status";
const FIELD_STEP: &str = "step";
const FIELD_TARGET: &str = "target";
const FIELD_VALUE: &str = "value";
const FIELD_VAR: &str = "var";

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
        ];
        keys.sort_unstable();
        let before = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), before, "every owned key is distinct");
        assert_eq!(keys.len(), 56, "all fifty-six owned keys are listed");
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
