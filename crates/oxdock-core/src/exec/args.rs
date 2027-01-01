use oxdock_diagnostics::DiagnosticResult;
use oxdock_fs::EntryKind;
use oxdock_fs::env as oxdock_env;
use oxdock_fs::to_forward_slashes;
use oxdock_parser::{ArithOp, CompareOp, LogicalOp, MathOp, TypeTag, VAR_SIGIL_CHAR, Value};
use oxdock_pipe::{SharedInput, SharedOutput, SpillBuffer};
use oxdock_process::{ProcessManager, format_value_for_string};
use oxdock_types::{NumericContext, TruthinessContext, parse_bool_str, truthiness};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use super::diagnostics as args_diag;
use super::state::ExecState;
use super::steps::StepCtx;
use super::type_binder::BoundExpr;
use super::typing::{
    CoercionOp, CoercionPlanInput, CoercionPolicy, plan_coercion, plan_coercion_for,
};

/// Strict return-slot check for host functions: the value a host body
/// hands back must satisfy its declared `returns` tag exactly. Shape
/// defaults fill first (same rule as every binding site), then the
/// check runs with no other coercion: a mismatch is an implementation
/// bug, so it fails loudly naming the function instead of reshaping
/// the value. Script bodies carry no declared slot (their type is
/// inferred by unification), so they never reach here. Shared by the
/// expression call path here and the statement call path in
/// `handlers::call_func_value`.
pub(crate) fn check_host_return_value(
    ctx: &str,
    returns: &Option<TypeTag>,
    value: &Value,
) -> DiagnosticResult<()> {
    let Some(slot) = returns else {
        return Ok(());
    };
    let filled = fill_record_defaults(slot, value);
    oxdock_parser::check_value_at(slot, &filled, ctx)
        .map_err(|err| args_diag::eval_host_return_failed(&err))
}

/// Narrow a `STRING|PATH` word to display text: strings verbatim,
/// paths lossy-rendered. The caller guarantees admission (macro
/// `#[union]` extractor or an explicit check), so anything else is
/// a bug, not a user error.
pub(crate) fn string_or_path_text(value: &Value) -> DiagnosticResult<String> {
    if let Some(s) = value.as_str() {
        return Ok(s.to_string());
    }
    if let Some(p) = value.as_path() {
        return Ok(p.to_string_lossy().to_string());
    }
    Err(args_diag::coerce_type_mismatch(
        "string-or-path position",
        &oxdock_parser::union_tag!(String, Path),
        value,
    ))
}

/// Mint a `PATH` word from path text: the single owner for
/// text-to-`PATH` materialization. Stored text renders verbatim
/// (native separators as constructed) at every boundary. Guard
/// checks still run at use time through `oxdock-fs`.
pub(crate) fn path_value(text: &str) -> Value {
    #[allow(clippy::disallowed_types)]
    let path = std::path::PathBuf::from(text);
    Value::path(path)
}

/// Fill absent defaulted record fields before verification: the
/// single owner for shape defaults, so LET, mutation, script params,
/// host returns, and PARSE_ARGS all observe the same filled shape
/// instead of restating the rule. Pure fill, never a verdict:
/// missing required fields stay missing for the check below to
/// name, and already-complete values pass through untouched.
/// Recursion descends into present nested maps and lists; unions
/// try members in order with the first filled-and-verifying member
/// winning, mirroring coercion's member-wise rule.
fn fill_record_defaults(expected: &TypeTag, value: &Value) -> Value {
    fill_record(expected, value).unwrap_or_else(|| value.clone())
}

fn fill_record(expected: &TypeTag, value: &Value) -> Option<Value> {
    match expected {
        TypeTag::Record(fields, _) => {
            let map = value.as_map()?;
            let mut out: Option<BTreeMap<String, Value>> = None;
            for field in fields.iter() {
                match map.get(field.name.as_str()) {
                    Some(item) => {
                        if let Some(filled) = fill_record(&field.ty, item) {
                            out.get_or_insert_with(|| map.clone())
                                .insert(field.name.clone(), filled);
                        }
                    }
                    None => {
                        if let Some(default) = field.default.as_ref() {
                            out.get_or_insert_with(|| map.clone())
                                .insert(field.name.clone(), default.clone());
                        }
                    }
                }
            }
            out.map(Value::map)
        }
        TypeTag::ListOf(inner) => {
            let items = value.as_list()?;
            let mut out: Option<Vec<Value>> = None;
            for (idx, item) in items.iter().enumerate() {
                if let Some(filled) = fill_record(inner, item) {
                    out.get_or_insert_with(|| items.clone())[idx] = filled;
                }
            }
            out.map(Value::list)
        }
        TypeTag::MapOf(inner) => {
            let map = value.as_map()?;
            let mut out: Option<BTreeMap<String, Value>> = None;
            for (key, item) in map.iter() {
                if let Some(filled) = fill_record(inner, item) {
                    out.get_or_insert_with(|| map.clone())
                        .insert(key.clone(), filled);
                }
            }
            out.map(Value::map)
        }
        TypeTag::Union(_, members) => {
            for member in members.iter() {
                let filled = fill_record(member, value).unwrap_or_else(|| value.clone());
                if oxdock_parser::check_value(member, &filled).is_ok() {
                    return (filled != *value).then_some(filled);
                }
            }
            None
        }
        _ => None,
    }
}

/// Bundled inputs for [`apply_coercion`]: the planned op, the
/// runtime word, the declared slot, and the call-site context naming
/// mismatch diagnostics. One struct so conversions never restate it.
pub(crate) struct CoercionApplyInput<'a> {
    pub(crate) operation: CoercionOp,
    pub(crate) value: &'a Value,
    pub(crate) expected: &'a TypeTag,
    pub(crate) context: &'a str,
}

/// Single runtime executor for scalar coercions. Runs the op planned
/// by [`plan_coercion`]: value-dependent refusals (unparseable bool,
/// duration, non-0/1 int, mistyped narrowing elements) report the
/// same diagnostics the direct arms did. `Identity` passes through;
/// `VerifyShape` re-validates elements, so every op is self-contained.
pub(crate) fn apply_coercion(input: &CoercionApplyInput<'_>) -> DiagnosticResult<Value> {
    let mismatch = || args_diag::coerce_type_mismatch(input.context, input.expected, input.value);
    match input.operation {
        CoercionOp::Identity => Ok(input.value.clone()),
        CoercionOp::VerifyShape => {
            oxdock_parser::check_value(input.expected, input.value)
                .map_err(|err| args_diag::coerce_check_failed(&err))?;
            Ok(input.value.clone())
        }
        CoercionOp::StringToBool => match input.value.as_str() {
            Some(s) => match parse_bool_str(s) {
                Some(b) => Ok(Value::bool(b)),
                None => Err(mismatch()),
            },
            None => Err(mismatch()),
        },
        CoercionOp::StringToDuration => match input.value.as_str() {
            Some(s) => oxdock_parser::command::parse_duration(s.trim())
                .map(Value::duration)
                .map_err(|_| mismatch()),
            None => Err(mismatch()),
        },
        CoercionOp::StringToPath => match input.value.as_str() {
            // A NUL byte can never name a filesystem path, so the
            // conversion refuses it instead of minting a dead word.
            Some(s) if !s.contains('\0') => Ok(path_value(s.trim())),
            _ => Err(mismatch()),
        },
        CoercionOp::IntToString => match input.value.as_i64() {
            Some(n) => Ok(Value::string(n.to_string())),
            None => Err(mismatch()),
        },
        CoercionOp::IntToFloat => match input.value.as_i64() {
            Some(n) => Ok(Value::float(n as f64)),
            None => Err(mismatch()),
        },
        CoercionOp::IntToBool => match input.value.as_i64() {
            Some(1) => Ok(Value::bool(true)),
            Some(0) => Ok(Value::bool(false)),
            _ => Err(mismatch()),
        },
        CoercionOp::FloatToString => match input.value.as_f64() {
            Some(f) => Ok(Value::string(f.to_string())),
            None => Err(mismatch()),
        },
        CoercionOp::BoolToString => match input.value.as_bool() {
            Some(b) => Ok(Value::string(b.to_string())),
            None => Err(mismatch()),
        },
        CoercionOp::DurationToString => match input.value.as_duration() {
            Some(d) => Ok(Value::string(oxdock_parser::command::format_duration(&d))),
            None => Err(mismatch()),
        },
        CoercionOp::PathToString => match input.value.as_path() {
            Some(p) => Ok(Value::string(p.to_string_lossy().to_string())),
            None => Err(mismatch()),
        },
    }
}

/// Coerce a runtime [`Value`] word into a declared type name. Single
/// coercion point. Type references are plain names resolved against the
/// run's name directory here (not at parse time, where host descriptors
/// are not visible). Pipe targets validate against the live PipeRegistry
/// via ExecState.
pub(crate) fn coerce_value(value: Value, expected: &TypeTag) -> DiagnosticResult<Value> {
    // `ANY` accepts every word: the boundary already let it through,
    // so coercion is a passthrough, never a second opinion.
    if matches!(expected, TypeTag::Any) {
        return Ok(value);
    }
    // Shape defaults fill before anything verifies: a missing field
    // with a default is satisfied, never a hole. Values already
    // complete pass through untouched, so this changes no passing
    // bind; only previously-failing defaulted binds now fill.
    let value = fill_record_defaults(expected, &value);
    // Exact conformance first: passthrough when the value already
    // satisfies the tag, including shaped records and typed lists.
    // A shaped violation returns here with its indexed path: no
    // scalar or string ever coerces into a compound, so the shape
    // error is the honest one (call boundaries already report it
    // through `check_value_at`; declarations match them now).
    if let Err(err) = oxdock_parser::check_value(expected, &value) {
        if matches!(
            expected,
            TypeTag::ListOf(_) | TypeTag::Record(..) | TypeTag::MapOf(_)
        ) {
            return Err(args_diag::coerce_check_failed(&err));
        }
    } else {
        return Ok(value);
    }
    // Unions coerce member-wise, first success in written order: a
    // union admits everything its members admit, so `LET $u:
    // INT|FLOAT = "123"` coerces exactly like `LET $x: INT = "123"`.
    // Static `check_arg` admits the same member pairs, so both layers
    // agree by construction instead of one promising what the other
    // rejects. Total failure falls through to the arms below, which
    // name the set.
    if let TypeTag::Union(_, members) = expected {
        for member in members.iter() {
            if let Ok(coerced) = coerce_value(value.clone(), member) {
                return Ok(coerced);
            }
        }
    }
    // Values of other shapes never cross-coerce; the mismatch below
    // reports both names through the tag.
    if let Some(s) = value.as_str() {
        if let TypeTag::Pipe = expected {
            // Strict: plain strings never coerce to pipes, so a handle is
            // always created explicitly via `LET $p: PIPE`. Anything else
            // is a TypeMismatch.
            return Err(args_diag::coerce_string_to_pipe(s));
        }
        // Admission runs through the single planned table so static
        // and runtime agree by construction instead of one promising
        // what the other rejects. `STRING` into `INT`/`FLOAT` stays
        // rejected here: parsing belongs to the explicit converters.
        let actual = TypeTag::String;
        match plan_coercion(&CoercionPlanInput {
            actual: &actual,
            expected,
        }) {
            Some(operation) => {
                return apply_coercion(&CoercionApplyInput {
                    operation,
                    value: &value,
                    expected,
                    context: "coercion",
                });
            }
            None => {
                return Err(args_diag::coerce_type_mismatch(
                    "coercion", expected, &value,
                ));
            }
        }
    }
    coerce_scalar(&value, expected)
}

/// Runtime `RETURN` exit for script functions: normalize a text
/// result to the declared slot. A value that already satisfies the
/// declaration passes untouched (a `STRING|PATH` declaration keeps
/// the active variant); a `PATH` word leaving a `STRING` function
/// and a `STRING` word leaving a `PATH` function run the planned
/// text op. Everything else also passes untouched: static checking
/// already rejected non-text mismatches, and this exit adds no new
/// admission. Pairs with the static `TextNormalizing` policy in
/// `can_coerce_static`, which runs the same policy-filtered plan
/// (`plan_coercion_for`), so expected-union arm order never picks
/// a disallowed conversion over the text arm.
pub(crate) fn coerce_return_value(value: Value, declared: &TypeTag) -> DiagnosticResult<Value> {
    if oxdock_parser::check_value(declared, &value).is_ok() {
        return Ok(value);
    }
    let actual = if value.as_path().is_some() {
        TypeTag::Path
    } else if value.as_str().is_some() {
        TypeTag::String
    } else {
        return Ok(value);
    };
    match plan_coercion_for(
        &CoercionPlanInput {
            actual: &actual,
            expected: declared,
        },
        CoercionPolicy::TextNormalizing,
    ) {
        Some(op) if op.allowed_in(CoercionPolicy::TextNormalizing) => {
            apply_coercion(&CoercionApplyInput {
                operation: op,
                value: &value,
                expected: declared,
                context: "return coercion",
            })
        }
        _ => Ok(value),
    }
}

/// Scalar cross-coercions between numeric, boolean, duration, path, and
/// pipe-name words. Anything else is a `TypeMismatch`. Admissions run
/// through the planned table; the fallthrough rejects closed, so a
/// new tag is refused here until its coercion rule is written.
fn coerce_scalar(value: &Value, expected: &TypeTag) -> DiagnosticResult<Value> {
    // Strict: floats never narrow to integers here. Whole floats
    // pass through the explicit `INT()` converter instead, so an
    // `INT` slot names the mismatch rather than truncating.
    if value.as_pipe_handle().is_some() {
        // Pipes are refused in string slots: they carry streams between
        // steps, not text, and silently rendering a handle hides a bug.
        // Capture the producing step's output with LET instead.
        if matches!(expected, TypeTag::String) {
            return Err(args_diag::coerce_pipe_to_string());
        }
        return Err(args_diag::coerce_type_mismatch("coercion", expected, value));
    }
    let actual = if value.as_i64().is_some() {
        TypeTag::Int
    } else if value.as_f64().is_some() {
        TypeTag::Float
    } else if value.as_bool().is_some() {
        TypeTag::Bool
    } else if value.as_duration().is_some() {
        TypeTag::Duration
    } else if value.as_path().is_some() {
        TypeTag::Path
    } else {
        return Err(args_diag::coerce_type_mismatch("coercion", expected, value));
    };
    match plan_coercion(&CoercionPlanInput {
        actual: &actual,
        expected,
    }) {
        Some(operation) => apply_coercion(&CoercionApplyInput {
            operation,
            value,
            expected,
            context: "coercion",
        }),
        None => Err(args_diag::coerce_type_mismatch("coercion", expected, value)),
    }
}

/// Resolve a pre-lowered [`super::type_binder::BoundArg`] using an
/// [`ExecState`] directly (no [`StepCtx`] needed). `Template` and
/// all-`Text` `Parts` resolve through the embedded template,
/// `Expr` fragments need a `StepCtx`. Single owner for the
/// state-only bound path, so pre-registration and needle sync never
/// restate the match.
pub(crate) fn resolve_bound_arg_state<P: ProcessManager>(
    arg: &super::type_binder::BoundArg,
    state: &ExecState<P>,
) -> DiagnosticResult<String> {
    use super::type_binder::BoundArg;
    use super::type_binder::BoundArgPart;
    match arg {
        BoundArg::Template(template) => expand_bound_template(ExpandBoundTemplate {
            template,
            env: &state.envs,
            state,
        }),
        BoundArg::Expr(expr) => Err(super::diagnostics::eval_bound_arg_expr_needs_step_ctx(expr)),
        BoundArg::Parts(parts) => {
            let mut out = String::new();
            for part in parts {
                match part {
                    BoundArgPart::Text(template) => {
                        out.push_str(&expand_bound_template(ExpandBoundTemplate {
                            template,
                            env: &state.envs,
                            state,
                        })?);
                    }
                    BoundArgPart::Expr(expr) => {
                        return Err(super::diagnostics::eval_bound_arg_expr_needs_step_ctx(expr));
                    }
                }
            }
            Ok(out)
        }
    }
}

/// Resolve a pre-lowered [`super::type_binder::BoundArg`] as if
/// executing at `site`: single owner for site-override resolution.
/// Remote transfer declarations evaluate body-step args under their
/// declaring step's site while the dispatch site names the `REMOTE`
/// wrapper; every other caller resolves under its own dispatch site.
/// Bound templates embed directly (no retention lookup), so the
/// override threads through the step context site for expression
/// evaluation parity with the raw owner.
pub(crate) fn resolve_bound_arg_at<P: ProcessManager>(
    arg: &super::type_binder::BoundArg,
    site: super::type_binder::DefSite,
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<String> {
    let saved = cx.site;
    cx.site = site;
    let result = resolve_bound_arg(arg, cx);
    cx.site = saved;
    result
}

/// Resolve a pre-lowered [`super::type_binder::BoundArg`]: the bound
/// execution path for one pre-lowered argument (every `BoundStep`
/// leaf carrying an `Arg` rides here: `Echo`, `Env`, ...). `Template` and `Text`
/// fragments expand through the embedded `BoundTemplate` directly
/// (no retention lookup, no re-lowering fallback: the embed is the
/// single source); `BoundExpr` fragments evaluate through the existing
/// `evaluate_expr` plus `format_value_for_string` owners. Diagnostics
/// and formatting stay byte-identical by
/// construction: same expanding reader, same expression evaluator,
/// same stringifier.
pub(crate) fn resolve_bound_arg<P: ProcessManager>(
    arg: &super::type_binder::BoundArg,
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<String> {
    resolve_bound_arg_inner(arg, cx, false)
}

/// [`resolve_bound_arg`] for shell-form `RUN` arguments: identical,
/// except a `LIST` value in any template or parts slot fails closed
/// (`eval_run_list_in_shell`) instead of space-joining into the
/// shell string. Whole-expression lists never reach here: `RUN`
/// dispatch routes them to direct argv first.
pub(crate) fn resolve_bound_arg_for_run_shell<P: ProcessManager>(
    arg: &super::type_binder::BoundArg,
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<String> {
    resolve_bound_arg_inner(arg, cx, true)
}

fn resolve_bound_arg_inner<P: ProcessManager>(
    arg: &super::type_binder::BoundArg,
    cx: &mut StepCtx<'_, P>,
    reject_list: bool,
) -> DiagnosticResult<String> {
    use super::type_binder::{BoundArg, BoundArgPart};
    // One template-expansion owner per mode, selected once here so
    // the parts loop below never restates the branch.
    let expand = |template: &super::type_binder::BoundTemplate,
                  cx: &StepCtx<'_, P>|
     -> DiagnosticResult<String> {
        let input = ExpandBoundTemplate {
            template,
            env: &cx.state.envs,
            state: cx.state,
        };
        if reject_list {
            expand_bound_template_run(input)
        } else {
            expand_bound_template(input)
        }
    };
    // Expression slots evaluate under the shell gate: string
    // literals inside the expression (parenthesized text, inline
    // blocks, RPN constants) expand through `expand_string`, so the
    // gate flag rides the state for this call and restores after,
    // on success and failure alike.
    let saved_run_arg = cx.state.in_run_shell_arg;
    if reject_list {
        cx.state.in_run_shell_arg = true;
    }
    // The closure captures the outcome as a value first, so the
    // restore below runs on every path (the `?`s inside exit the
    // closure, never this function).
    let result = (|| match arg {
        BoundArg::Template(template) => expand(template, cx),
        BoundArg::Expr(expr) => {
            let val = evaluate_expr(expr, cx)?;
            reject_run_shell_list(&val, reject_list)?;
            Ok(format_value_for_string(&val)?)
        }
        BoundArg::Parts(parts) => {
            let mut out = String::new();
            for part in parts {
                match part {
                    BoundArgPart::Text(template) => {
                        out.push_str(&expand(template, cx)?);
                    }
                    BoundArgPart::Expr(expr) => {
                        let val = evaluate_expr(expr, cx)?;
                        reject_run_shell_list(&val, reject_list)?;
                        out.push_str(&format_value_for_string(&val)?);
                    }
                }
            }
            Ok(out)
        }
    })();
    cx.state.in_run_shell_arg = saved_run_arg;
    result
}

/// Single owner for the shell-form `RUN` list guard: one `LIST`
/// value in a shell slot fails closed before it can space-join.
fn reject_run_shell_list(val: &Value, reject_list: bool) -> DiagnosticResult<()> {
    if reject_list && val.as_list().is_some() {
        return Err(args_diag::eval_run_list_in_shell());
    }
    Ok(())
}

/// Resolve an optional [`super::type_binder::BoundArg`] with the same `None`-passthrough, byte-identical
/// diagnostics. Optional-contents leaves (`Write`, `Append`) ride
/// this instead of restating the match at the dispatch site.
pub(crate) fn resolve_bound_arg_opt<P: ProcessManager>(
    arg: &Option<super::type_binder::BoundArg>,
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Option<String>> {
    match arg {
        Some(a) => resolve_bound_arg(a, cx).map(Some),
        None => Ok(None),
    }
}

/// Evaluate a pre-lowered assertion operand to a typed [`Value`] with the same strict rule
/// (expressions evaluate, templates render to `String`, no coercion).
/// Operand leaves (`ListAppend`, later asserts) ride this instead of
/// restating the match at the dispatch site.
pub(crate) fn evaluate_bound_assert_operand<P: ProcessManager>(
    arg: &super::type_binder::BoundArg,
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Value> {
    match arg {
        super::type_binder::BoundArg::Expr(expr) => evaluate_expr(expr, cx),
        _ => Ok(Value::string(resolve_bound_arg(arg, cx)?)),
    }
}

/// Resolve a list of pre-lowered `(name, BoundArg)` override pairs with the same order plus key clone,
/// byte-identical diagnostics. `Expand` rides this instead of
/// restating the map at the dispatch site.
pub(crate) fn resolve_bound_overrides<P: ProcessManager>(
    overrides: &[(String, super::type_binder::BoundArg)],
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Vec<(String, String)>> {
    overrides
        .iter()
        .map(|(k, v)| resolve_bound_arg(v, cx).map(|val| (k.clone(), val)))
        .collect()
}

/// Parse an already-resolved string to an integer, enforcing the
/// declared `int` type. Single owner for the strip-plus-parse tail,
/// so digit separators and diagnostics agree by construction.
fn parse_resolved_int(resolved: DiagnosticResult<String>) -> DiagnosticResult<i64> {
    let resolved = resolved.map_err(|err| args_diag::eval_int_arg_resolve(&err))?;
    oxdock_parser::command::strip_digit_separators(&resolved)
        .parse::<i64>()
        .map_err(|_| args_diag::eval_expected_int(&resolved))
}

/// Resolve a [`super::type_binder::BoundArg`] to an integer, sharing the strip-plus-parse tail owner,
/// byte-identical diagnostics. Scalar-converting leaves (`Exit`) ride
/// this instead of restating the sequence at the dispatch site.
pub(crate) fn resolve_bound_arg_as_int<P: ProcessManager>(
    arg: &super::type_binder::BoundArg,
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<i64> {
    parse_resolved_int(resolve_bound_arg(arg, cx))
}

/// Resolve a [`super::type_binder::BoundArg`] to a duration with the same parser owner, byte-identical
/// diagnostics. Scalar-converting leaves (`Sleep`) ride this instead
/// of restating the resolve-plus-parse sequence at the dispatch site.
pub(crate) fn resolve_bound_arg_as_duration<P: ProcessManager>(
    arg: &super::type_binder::BoundArg,
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<std::time::Duration> {
    let resolved = resolve_bound_arg(arg, cx)?;
    oxdock_parser::command::parse_duration(&resolved)
}

/// Evaluate a [`BoundExpr`] to a [`Value`].
/// Single owner for binding reads at runtime: every `Var`,
/// `KeyPath` base, and `Inspect` read gates here, so AST and RPN
/// agree by construction. `$` reads whichever family the name was
/// declared in; constness is a declaration property enforced at
/// declare/mutate sites, never at reads.
pub(crate) fn load_var_binding<P: ProcessManager>(
    state: &ExecState<P>,
    name: &str,
) -> DiagnosticResult<Value> {
    state
        .get_var(name)
        .ok_or_else(|| args_diag::eval_undefined_var(name))
}

pub(crate) fn evaluate_expr<P: ProcessManager>(
    expr: &BoundExpr,
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Value> {
    match expr {
        BoundExpr::Literal(v) => {
            if let Some(s) = v.as_str() {
                // Expand {{ $var }} and {{ env:KEY }} in string literals
                return Ok(Value::string(expand_string(s, &cx.state.envs, cx.state)?));
            }
            Ok(v.clone())
        }
        BoundExpr::Var { name } => Ok(load_var_binding(cx.state, name)?),
        BoundExpr::ConstRef { alias, name, keys } => {
            let base = super::import::resolve_const_ref(cx.state, alias, name)?;
            Ok(descend_value(base, keys)?)
        }
        BoundExpr::Env(key) => match cx.state.get_env(key) {
            Some(v) => Ok(Value::string(v.to_string())),
            // Declared-but-absent reads empty, exactly like a host
            // that bridged nothing: undeclared names never reach here,
            // the static gate rejects them before any step runs.
            None => Ok(Value::string(String::new())),
        },
        BoundExpr::KeyPath { base, keys } => {
            let base_value = load_var_binding(cx.state, base)?;
            Ok(descend_value(base_value, keys)?)
        }
        BoundExpr::List(items) => {
            let mut result = Vec::new();
            for item in items {
                result.push(evaluate_expr(item, cx)?);
            }
            Ok(Value::list(result))
        }
        BoundExpr::Map(entries) => {
            let mut result = std::collections::BTreeMap::new();
            for (key, val_expr) in entries {
                let val = evaluate_expr(val_expr, cx)?;
                result.insert(key.clone(), val);
            }
            Ok(Value::map(result))
        }
        // Inline block (`LET $a: STRING = { ... }`): run the bound steps in a
        // fresh scope and yield the boundary value, mirroring a zero-arg
        // function body (see `handlers::block_value`).
        BoundExpr::Block(body) => super::handlers::block_value(cx, body),
        BoundExpr::Call { name, args } => super::handlers::call_func_value(cx, name, args),
        // Variable inspection carries the binding name unevaluated (see
        // `BoundExpr::Inspect`): no function-name matching happens here.
        // Gates through the single owner so reads fail exactly like
        // ordinary reads.
        BoundExpr::Inspect { name } => {
            let _ = load_var_binding(cx.state, name)?;
            Ok(evaluate_inspect_var(name, cx)?)
        }
        // Bare `LET $p: PIPE`: mint a fresh unbound handle tagged with
        // the declaring task. Backends materialize lazily on first
        // binding, so declaration never pre-commits a backend type with
        // zero usage context.
        BoundExpr::FreshPipe => Ok(Value::pipe_fresh_in_task(cx.state.task_id)),
        BoundExpr::Arithmetic { op, left, right } => {
            let left_val = evaluate_expr(left, cx)?;
            let right_val = evaluate_expr(right, cx)?;
            Ok(apply_arith(*op, left_val, right_val)?)
        }
        BoundExpr::CompiledMath(ops) => evaluate_compiled_math(ops, cx),
        BoundExpr::UnsignedIntBoundary(n) => Err(args_diag::eval_unstaged_int_boundary(*n)),
        BoundExpr::Compare { op, left, right } => {
            let lv = evaluate_expr(left, cx)?;
            let rv = evaluate_expr(right, cx)?;
            Ok(apply_compare(*op, &lv, &rv)?)
        }
        BoundExpr::Logical { op, left, right } => {
            let left_val = evaluate_expr(left, cx)?;
            let left_truthy = guaranteed_truthy(&left_val);
            match op {
                LogicalOp::Or => {
                    if left_truthy {
                        Ok(Value::bool(true))
                    } else {
                        Ok(Value::bool(guaranteed_truthy(&evaluate_expr(right, cx)?)))
                    }
                }
                LogicalOp::And => {
                    if !left_truthy {
                        Ok(Value::bool(false))
                    } else {
                        Ok(Value::bool(guaranteed_truthy(&evaluate_expr(right, cx)?)))
                    }
                }
            }
        }
        BoundExpr::Not(inner) => Ok(Value::bool(!guaranteed_truthy(&evaluate_expr(inner, cx)?))),
        // The sole runtime admissibility gates. The binder inserts
        // these nodes at every truthiness/numeric operand. The
        // truthiness guard converts every non-`BOOL` truthy value
        // through the one `truthiness` rule into a `BOOL` word
        // consumers trust, and rejects deferred `ANY` values plus
        // concrete `STRING` values with no boolean spelling. The
        // static checker owns handle/`VOID` (truthiness) and
        // concrete non-numeric (numeric) rejection. Wording
        // dispatches on the context the binder stamped at insertion.
        BoundExpr::ExpectTruthy { inner, ctx } => {
            let value = evaluate_expr(inner, cx)?;
            match truthiness(&value) {
                Some(b) => Ok(Value::bool(b)),
                None => Err(match ctx {
                    TruthinessContext::Condition => args_diag::eval_condition_needs_truthy(&value),
                    TruthinessContext::UnaryNot => args_diag::eval_not_needs_truthy(&value),
                }),
            }
        }
        BoundExpr::ExpectNumeric { inner, ctx } => {
            let value = evaluate_expr(inner, cx)?;
            expect_numeric_value(*ctx, &value)?;
            Ok(value)
        }
    }
}

/// Read a word the binder's `ExpectTruthy` guard has already
/// converted to `BOOL`. Consumers never re-decide admissibility:
/// a non-`BOOL` word here means the guard insertion contract was
/// bypassed (a hand-built bound program), which is an internal
/// invariant failure, not a user Type Error.
pub(crate) fn guaranteed_truthy(val: &Value) -> bool {
    val.as_bool()
        .expect("binder ExpectTruthy guard guarantees a BOOL word")
}

/// The numeric guard behind `ExpectNumeric` nodes and compiled-math
/// guard ops: one membership query against the context domain
/// shared by every numeric context, wording dispatched by `ctx`.
fn expect_numeric_value(ctx: NumericContext, val: &Value) -> DiagnosticResult<()> {
    if ctx.domain().admits_value(val) {
        Ok(())
    } else {
        Err(match ctx {
            NumericContext::Neg => args_diag::eval_neg_needs_numeric(val),
            NumericContext::Arith => args_diag::eval_arith_operand_needs_numeric(val),
            NumericContext::Ordering => args_diag::eval_ordering_operand_needs_numeric(val),
            NumericContext::Mod => args_diag::eval_mod_operand_needs_int(val),
        })
    }
}

/// Evaluate an `INSPECT($var)` node to a `MAP` snapshot: declared type and
/// value plus live details (pipe backend stats, task phase). Like
/// `LOAD_JSON`/`LOAD_TOML`, this evaluates to a value without running
/// script steps. The parser guarantees the argument is a `$variable`, so
/// the snapshot can name what it describes.
fn evaluate_inspect_var<P: ProcessManager>(
    var: &str,
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Value> {
    super::handlers::inspect_var_map(cx, var).map(Value::map)
}

/// Value-semantics core of `PATH_TYPE()`: operates on an already-evaluated
/// path value so the registry can dispatch without re-evaluating.
pub(crate) fn path_type_from_value<P: ProcessManager>(
    args: &[Value],
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Value> {
    let path_val = args
        .first()
        .ok_or_else(args_diag::eval_path_type_needs_arg)?;
    let path_str = match path_val.as_str() {
        Some(s) => s.to_string(),
        None => return Err(args_diag::eval_path_type_needs_string()),
    };
    let target = cx
        .state
        .fs
        .resolve_write(&cx.state.cwd, &path_str)
        .map_err(|err| args_diag::eval_path_resolve_failed(&path_str, &err))?;
    let kind = match cx.state.fs.entry_kind_no_follow(&target) {
        Ok(EntryKind::Symlink) => "symlink",
        Ok(EntryKind::File) => "file",
        Ok(EntryKind::Dir) => "dir",
        Err(_) => "absent",
    };
    Ok(Value::string(kind.to_string()))
}

/// Shared no-follow probe for `IS_FILE`, `IS_DIR`, and `EXISTS`.
/// Single owner so all three read identically: resolve failures and
/// missing entries are `None`, never errors. Symlinks stay distinct:
/// callers compare against `File` or `Dir`, so a symlink is neither.
fn path_entry_kind<P: ProcessManager>(cx: &StepCtx<'_, P>, path: &str) -> Option<EntryKind> {
    let target = cx.state.fs.resolve_write(&cx.state.cwd, path).ok()?;
    cx.state.fs.entry_kind_no_follow(&target).ok()
}

/// True iff the path names an ordinary file (no-follow).
pub(crate) fn path_is_file<P: ProcessManager>(cx: &StepCtx<'_, P>, path: &str) -> bool {
    matches!(path_entry_kind(cx, path), Some(EntryKind::File))
}

/// True iff the path names a directory (no-follow).
pub(crate) fn path_is_dir<P: ProcessManager>(cx: &StepCtx<'_, P>, path: &str) -> bool {
    matches!(path_entry_kind(cx, path), Some(EntryKind::Dir))
}

/// True iff the path exists in any form (file, dir, or symlink).
pub(crate) fn path_exists<P: ProcessManager>(cx: &StepCtx<'_, P>, path: &str) -> bool {
    path_entry_kind(cx, path).is_some()
}

/// Value-semantics core of `PATH_ABS()`: the absolute host path
/// for `path`, resolved against the working directory and rendered
/// through `GuardedPath::display` like `CWD()`. Empty input and
/// escapes above the workspace root fail under the `PATH_ABS` key.
pub(crate) fn path_abs<P: ProcessManager>(
    cx: &StepCtx<'_, P>,
    path: &str,
) -> DiagnosticResult<Value> {
    if path.is_empty() {
        return Err(args_diag::std_path_abs_failed(
            &oxdock_fs::diagnostics::path_abs_empty(),
        ));
    }
    let target = cx
        .state
        .fs
        .resolve_read(&cx.state.cwd, path)
        .map_err(|err| args_diag::std_path_abs_failed(&err))?;
    Ok(path_value(&target.display()))
}

/// Value-semantics core of `IS_EXEC()` (#100): true iff the name
/// resolves to an executable file on the current platform. Bare
/// command names search `env:PATH` (plus a `.exe` spelling on
/// Windows); spellings containing a separator check that file
/// directly. The empty string is immediately false. Paths resolve
/// through the workspace like everything else: absolute `PATH`
/// entries need `WORKSPACE SYSTEM` to be visible, and scripts only
/// see a `PATH` they inherit. Only [`WorkspaceFs`](oxdock_fs::WorkspaceFs)
/// trait methods are used; backends without metadata (mocks) simply
/// report false. TOCTOU races are inherent and accepted.
pub(crate) fn is_exec_from_value<P: ProcessManager>(
    args: &[Value],
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Value> {
    let name_val = args.first().ok_or_else(args_diag::eval_is_exec_needs_arg)?;
    let name = match name_val.as_str() {
        Some(s) => s.to_string(),
        None => return Err(args_diag::eval_is_exec_needs_string()),
    };
    if name.is_empty() {
        return Ok(Value::bool(false));
    }
    Ok(Value::bool(is_exec_name(cx, &name)))
}

/// Resolve one tool spelling: direct files by path, bare names by
/// `PATH` search.
fn is_exec_name<P: ProcessManager>(cx: &StepCtx<'_, P>, name: &str) -> bool {
    let exts = platform_exts(cx);
    if name.contains('/') || name.contains('\\') {
        return exe_candidates(name, &exts)
            .iter()
            .any(|candidate| is_executable_candidate(cx, candidate, &exts));
    }
    let path_var = cx.state.get_env(oxdock_env::os::PATH).unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let dir = dir.to_string_lossy();
        let base = dir.trim_end_matches(['/', '\\']);
        // Empty segments traditionally mean the working directory;
        // probing it implicitly would surprise, so skip them.
        if base.is_empty() {
            continue;
        }
        for candidate in exe_candidates(name, &exts) {
            if is_executable_candidate(cx, &format!("{base}/{candidate}"), &exts) {
                return true;
            }
        }
    }
    false
}

/// Split a `PATHEXT` value into dotted extensions (`.EXE`, `.BAT`,
/// ...): `;`-separated, trimmed, empties skipped, missing dots added,
/// duplicates dropped case-insensitively. An unset variable probes
/// nothing: extension search needs a host-provided list, and inventing
/// one would resolve names the script world cannot see.
#[cfg(windows)]
pub(crate) fn parse_pathext(raw: Option<&str>) -> Vec<String> {
    let mut exts = Vec::new();
    for piece in raw.unwrap_or_default().split(';') {
        let stem = piece.trim().trim_start_matches('.');
        if stem.is_empty() {
            continue;
        }
        let dotted = format!(".{stem}");
        if !exts
            .iter()
            .any(|seen: &String| seen.eq_ignore_ascii_case(&dotted))
        {
            exts.push(dotted);
        }
    }
    exts
}

/// Extension list for candidate probing: the script's `PATHEXT` on
/// Windows, empty elsewhere (Unix probes the bare name only). Read
/// from the script environment like `PATH`, never the host's, so the
/// answer matches the world the script runs in.
#[cfg(windows)]
fn platform_exts<P: ProcessManager>(cx: &StepCtx<'_, P>) -> Vec<String> {
    parse_pathext(cx.state.get_env(oxdock_env::os::windows::PATHEXT))
}

/// Extension list for candidate probing: the script's `PATHEXT` on
/// Windows, empty elsewhere (Unix probes the bare name only).
#[cfg(not(windows))]
fn platform_exts<P: ProcessManager>(cx: &StepCtx<'_, P>) -> Vec<String> {
    let _ = cx;
    Vec::new()
}

/// Candidate spellings for one tool name: the bare name everywhere,
/// plus one per executable extension on Windows. A name already
/// carrying an extension probes as-is: appending again (`tool.bat.exe`)
/// would never match what the shell resolves.
fn exe_candidates(name: &str, exts: &[String]) -> Vec<String> {
    #[cfg(windows)]
    {
        let lower = name.to_ascii_lowercase();
        if exts
            .iter()
            .any(|ext| lower.ends_with(&ext.to_ascii_lowercase()))
        {
            vec![name.to_string()]
        } else {
            let mut out = vec![name.to_string()];
            out.extend(exts.iter().map(|ext| format!("{name}{ext}")));
            out
        }
    }
    #[cfg(not(windows))]
    {
        let _ = exts;
        vec![name.to_string()]
    }
}

/// True iff the candidate guards to a runnable file: a real file
/// everywhere, plus an executable bit on Unix or a `PATHEXT` extension
/// on Windows. Unresolvable spellings (missing files, paths outside
/// the selected roots) read false, never error.
fn is_executable_candidate<P: ProcessManager>(
    cx: &StepCtx<'_, P>,
    candidate: &str,
    exts: &[String],
) -> bool {
    let Ok(guard) = cx.state.fs.resolve_read(&cx.state.cwd, candidate) else {
        return false;
    };
    if !matches!(
        cx.state.fs.entry_kind(&guard),
        Ok(oxdock_fs::EntryKind::File)
    ) {
        return false;
    }
    #[cfg(unix)]
    {
        let _ = exts;
        use std::os::unix::fs::PermissionsExt;
        cx.state
            .fs
            .metadata(&guard)
            .map(|meta| meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(windows)]
    {
        let lower = candidate.to_ascii_lowercase();
        exts.iter()
            .any(|ext| lower.ends_with(&ext.to_ascii_lowercase()))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (candidate, &guard, exts);
        return false;
    }
}
/// Value-semantics core of `PATH_WRITABLE()`: true iff an ordinary file
/// can be created at the path, decided WITHOUT creating anything
/// permanent. The empty string is immediately false (it would otherwise
/// alias the working directory and yield a false positive). Otherwise
/// walks up to the nearest existing ancestor, requires it be a directory,
/// and probes writability by creating and deleting a randomized probe
/// file behind an RAII drop-guard. Only [`WorkspaceFs`](oxdock_fs::WorkspaceFs)
/// trait methods are used, so native runs probe the real path while Miri
/// runs probe the synthetic backend. TOCTOU races are inherent and
/// accepted; `INSTALL` stays fail-closed regardless.
pub(crate) fn path_writable_from_value<P: ProcessManager>(
    args: &[Value],
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Value> {
    let path_val = args
        .first()
        .ok_or_else(args_diag::eval_path_writable_needs_arg)?;
    let path_str = match path_val.as_str() {
        Some(s) => s.to_string(),
        None => return Err(args_diag::eval_path_writable_needs_string()),
    };
    if path_str.is_empty() {
        return Ok(Value::bool(false));
    }
    let target = cx
        .state
        .fs
        .resolve_write(&cx.state.cwd, &path_str)
        .map_err(|err| args_diag::eval_path_resolve_failed(&path_str, &err))?;
    let mut current = target;
    loop {
        match cx.state.fs.entry_kind_no_follow(&current) {
            Ok(EntryKind::Dir) => {
                return Ok(Value::bool(probe_dir_writable(cx, &current)));
            }
            Ok(EntryKind::File) | Ok(EntryKind::Symlink) => {
                return Ok(Value::bool(false));
            }
            Err(_) => {
                let Some(parent) = current.parent() else {
                    return Ok(Value::bool(false));
                };
                if parent.as_path().as_os_str().is_empty() {
                    let cwd = cx.state.cwd.clone();
                    let anchor = cx
                        .state
                        .fs
                        .resolve_write(&cwd, ".")
                        .map_err(|err| args_diag::eval_workdir_resolve_failed(&err))?;
                    return Ok(Value::bool(probe_dir_writable(cx, &anchor)));
                }
                current = parent;
            }
        }
    }
}

/// Probe whether a file can be created inside `dir` by creating and
/// deleting `.oxdock_probe_<counter>`. The [`ProbeGuard`] removes the
/// probe on drop, so early returns cannot litter. Any failure to create
/// reads as not-writable, never as an error.
fn probe_dir_writable<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    dir: &oxdock_fs::GuardedPath,
) -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    static PROBE_COUNTER: AtomicU64 = AtomicU64::new(0);
    // Counter only, no wall clock or pid: the guard deletes the probe
    // before return, so process-local uniqueness is all correctness
    // needs. A timestamp here would abort under Miri isolation
    // (`clock_gettime` REALTIME is blocked) for zero benefit.
    let id = PROBE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = format!(".oxdock_probe_{id:x}");
    let Ok(probe) = dir.join(&name) else {
        return false;
    };
    if cx.state.fs.write_file(&probe, b"").is_err() {
        return false;
    }
    let _guard = ProbeGuard {
        fs: cx.state.fs.clone_box(),
        path: probe,
    };
    true
}

/// Best-effort probe cleanup: removes the probe file when the probe
/// scope exits, so retry loops cannot litter orphan files.
struct ProbeGuard {
    fs: Box<dyn oxdock_fs::WorkspaceFs>,
    path: oxdock_fs::GuardedPath,
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        let _ = self.fs.remove_file(&self.path);
    }
}

/// Pop one operand off the RPN stack with a structured error instead of a
/// panic on malformed/truncated `CompiledMath` vectors.
fn pop_stack(stack: &mut Vec<Value>) -> DiagnosticResult<Value> {
    stack.pop().ok_or_else(args_diag::eval_math_stack_underflow)
}

fn as_f64_value(val: &Value) -> Option<f64> {
    if let Some(n) = val.as_i64() {
        return Some(n as f64);
    }
    match val.as_f64() {
        Some(f) if f.is_finite() => Some(f),
        _ => None,
    }
}

/// Shared integer/float arithmetic computation: `Int x Int -> Int`
/// (checked, integer division, div-by-zero and overflow bail); any
/// `Float` operand promotes (`Int as f64`) to `Float`; float
/// div-by-zero bails; non-finite results bail rather than storing.
/// Modulo is `INT` only: a `Float` operand never promotes into a
/// float remainder. Operand admissibility is not decided here:
/// binder-inserted numeric guards guarantee numeric operands
/// (integer guards for modulo), and the failures above are
/// computation outcomes (overflow, division by zero), not domain
/// decisions.
fn apply_arith(op: ArithOp, left: Value, right: Value) -> DiagnosticResult<Value> {
    if matches!(op, ArithOp::Mod) {
        let (a, b) = left
            .as_i64()
            .zip(right.as_i64())
            .expect("binder integer guard guarantees INT operands");
        return a
            .checked_rem(b)
            .map(Value::int)
            .ok_or_else(args_diag::eval_arith_overflow_div_zero);
    }
    if let (Some(a), Some(b)) = (left.as_i64(), right.as_i64()) {
        let v = match op {
            ArithOp::Add => a.checked_add(b),
            ArithOp::Sub => a.checked_sub(b),
            ArithOp::Mul => a.checked_mul(b),
            ArithOp::Div => a.checked_div(b),
            ArithOp::Mod => unreachable!("modulo handled above"),
        };
        return v
            .map(Value::int)
            .ok_or_else(args_diag::eval_arith_overflow_div_zero);
    }
    let (a, b) = as_f64_value(&left)
        .zip(as_f64_value(&right))
        .expect("binder numeric guard guarantees numeric operands");
    if matches!(op, ArithOp::Div) && b == 0.0 {
        return Err(args_diag::eval_float_div_zero());
    }
    let v = match op {
        ArithOp::Add => a + b,
        ArithOp::Sub => a - b,
        ArithOp::Mul => a * b,
        ArithOp::Div => a / b,
        ArithOp::Mod => unreachable!("modulo handled above"),
    };
    if v.is_finite() {
        Ok(Value::float(v))
    } else {
        Err(args_diag::eval_non_finite_result())
    }
}

/// Unary negation computation. The operand is guaranteed numeric
/// by the binder guard; integer overflow remains a computation
/// outcome.
fn apply_neg(val: Value) -> DiagnosticResult<Value> {
    if let Some(n) = val.as_i64() {
        return n
            .checked_neg()
            .map(Value::int)
            .ok_or_else(args_diag::eval_neg_overflow);
    }
    let f = val
        .as_f64()
        .filter(|f| f.is_finite())
        .expect("binder numeric guard guarantees a numeric operand");
    Ok(Value::float(-f))
}

/// Strict value equality for `SWITCH` matching and membership
/// tests: delegates to the single `==` computation owner
/// ([`apply_compare`]) instead of restating numeric-or-strict
/// equality here. Numerics compare across `INT` and `FLOAT`;
/// every other cross-type pair is unequal.
pub(crate) fn values_equal(left: &Value, right: &Value) -> bool {
    guaranteed_truthy(
        &apply_compare(CompareOp::Eq, left, right).expect("equality computation cannot fail"),
    )
}

/// Shared comparison computation: both `Int`/`Float` compare
/// numerically (`1 == 1.0` is true, exact equality, no epsilon).
/// Exactness follows binary fractions: decimals whose reduced
/// denominator is a power of 2 (0.5, 0.25, 0.75) compare cleanly,
/// while denominators containing factor 5 (0.1, 0.2, 0.3) are
/// repeating fractions in binary, so `0.1 + 0.2 == 0.3` is false.
/// The LET reference documents this with examples. `==`/`!=` are
/// otherwise strict: cross-type words compare unequal
/// (`"true" == true` is false), matching `ASSERT_EQ` value
/// equality. Ordering admissibility is not decided here: binder
/// numeric guards guarantee numeric ordering operands.
fn apply_compare(op: CompareOp, left: &Value, right: &Value) -> DiagnosticResult<Value> {
    if let (Some(a), Some(b)) = (as_f64_value(left), as_f64_value(right)) {
        // Both numeric (finite floats; ints always qualify).
        if left.as_i64().is_some() && right.as_i64().is_some() {
            let (a, b) = (left.as_i64().unwrap_or(0), right.as_i64().unwrap_or(0));
            let result = match op {
                CompareOp::Eq => a == b,
                CompareOp::Ne => a != b,
                CompareOp::Lt => a < b,
                CompareOp::Le => a <= b,
                CompareOp::Gt => a > b,
                CompareOp::Ge => a >= b,
            };
            return Ok(Value::bool(result));
        }
        let result = match op {
            CompareOp::Eq => a == b,
            CompareOp::Ne => a != b,
            CompareOp::Lt => a < b,
            CompareOp::Le => a <= b,
            CompareOp::Gt => a > b,
            CompareOp::Ge => a >= b,
        };
        return Ok(Value::bool(result));
    }
    match op {
        CompareOp::Eq => Ok(Value::bool(left == right)),
        CompareOp::Ne => Ok(Value::bool(left != right)),
        CompareOp::Lt | CompareOp::Le | CompareOp::Gt | CompareOp::Ge => {
            let _guaranteed: (f64, f64) = as_f64_value(left)
                .zip(as_f64_value(right))
                .expect("binder numeric guard guarantees numeric ordering operands");
            unreachable!("numeric ordering operands are handled above")
        }
    }
}

fn trim_ascii(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_ascii_whitespace())
}

/// `INT(x)`: trims ASCII whitespace and parses `i64`. Passes `Int`
/// through; `Float` only when integral and finite; `Bool` as 1/0;
/// anything else bails. The explicit converter owns every admission:
/// callers convert here, never at consumer slots.
pub(crate) fn int_from_value(val: Value) -> DiagnosticResult<Value> {
    if val.as_i64().is_some() {
        return Ok(val);
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && f >= i64::MIN as f64 && f <= i64::MAX as f64 {
            return Ok(Value::int(f as i64));
        }
        return Err(args_diag::std_int_non_integer_float(f));
    }
    if let Some(b) = val.as_bool() {
        return Ok(Value::int(i64::from(b)));
    }
    if let Some(s) = val.as_str() {
        let trimmed = trim_ascii(s);
        let clean = oxdock_parser::command::strip_digit_separators(trimmed);
        return clean
            .parse::<i64>()
            .map(Value::int)
            .map_err(|_| args_diag::std_int_bad_string(s));
    }
    Err(args_diag::std_int_bad_type(&val))
}

/// `FLOAT(x)`: parses `f64` (accepts int strings), bails on non-finite or
/// non-numeric. Passes `Float`/`Int as f64` through.
pub(crate) fn float_from_value(val: Value) -> DiagnosticResult<Value> {
    if let Some(f) = val.as_f64() {
        if f.is_finite() {
            return Ok(Value::float(f));
        }
        return Err(args_diag::std_float_non_finite_float(f));
    }
    if let Some(n) = val.as_i64() {
        return Ok(Value::float(n as f64));
    }
    if let Some(s) = val.as_str() {
        let trimmed = trim_ascii(s);
        let parsed: f64 = trimmed
            .parse()
            .map_err(|_| args_diag::std_float_bad_string(s))?;
        if parsed.is_finite() {
            return Ok(Value::float(parsed));
        }
        return Err(args_diag::std_float_non_finite_string(s));
    }
    Err(args_diag::std_float_bad_type(&val))
}

/// Value-semantics core of `HAS_KEY()`: report whether a map holds a key
/// so scripts can branch on optional fields without tripping the strict
/// missing-key error.
pub(crate) fn has_key_from_value(map: Value, key: &str) -> DiagnosticResult<Value> {
    let entries = map
        .as_map()
        .ok_or_else(|| args_diag::std_has_key_needs_map(map.type_name()))?;
    Ok(Value::bool(entries.contains_key(key)))
}

/// Value-semantics core of `MAP_SET()`: insert one key into a map,
/// failing on duplicates so two entries sharing a key fail the run
/// instead of silently shadowing each other.
pub(crate) fn map_set_from_value(map: Value, key: String, value: Value) -> DiagnosticResult<Value> {
    let entries = map
        .as_map()
        .ok_or_else(|| args_diag::std_map_set_needs_map(map.type_name()))?;
    if entries.contains_key(&key) {
        return Err(args_diag::std_map_set_duplicate(&key));
    }
    let mut next = entries.clone();
    next.insert(key, value);
    Ok(Value::map(next))
}

/// Value-semantics core of `MAP_GET()`: resolve one key, or walk
/// nested maps by a key path, returning `default` when a key or
/// segment is absent at any depth. A present-but-non-`MAP`
/// intermediate fails naming the consumed path prefix instead of
/// silently returning the default. An empty path returns the input
/// map itself.
///
/// - `key` as `STRING` names exactly one level; a segment containing
///   a dot is one key, never two levels.
/// - `key` as `LIST<STRING>` names one level per segment; a
///   single-element list and the bare string agree.
///
/// The root arrives as the extractor's `BTreeMap` directly: the
/// macro boundary already rejected non-`MAP` roots and non-key
/// shapes against the declared `MAP<ANY>` / `STRING|LIST<STRING>`
/// signature, so no needs-map diagnostic lives here. Intermediates
/// are untyped `Value`s, so their shape is checked during the walk.
pub(crate) fn map_get_from_value(
    map: &BTreeMap<String, Value>,
    key: &Value,
    default: Value,
) -> DiagnosticResult<Value> {
    if let Some(single) = key.as_str() {
        return Ok(map.get(single).cloned().unwrap_or(default));
    }
    let items = key
        .as_list()
        .expect("union extractor enforces STRING|LIST<STRING>");
    let path: Vec<&str> = items
        .iter()
        .map(|item| {
            item.as_str()
                .expect("union extractor enforces LIST<STRING>")
        })
        .collect();
    if path.is_empty() {
        return Ok(Value::map(map.clone()));
    }
    let mut current = map;
    for (index, segment) in path.iter().enumerate() {
        let Some(found) = current.get(*segment) else {
            return Ok(default);
        };
        if index + 1 == path.len() {
            return Ok(found.clone());
        }
        let Some(next) = found.as_map() else {
            let prefix = path[..=index].join(".");
            return Err(args_diag::std_map_get_non_map_intermediate(
                &prefix,
                found.type_name(),
            ));
        };
        current = next;
    }
    Ok(default)
}

/// Value-semantics core of `MERGE_MAPS()`: merge a `LIST` of `MAP`s in
/// order. `policy` must be one of the values the DSL extractor
/// enforces (`fail_on_duplicate`, `overwrite`); the core compares
/// against `fail_on_duplicate` only and treats anything else as
/// overwrite, so all production traffic enters through the checked
/// boundary.
pub(crate) fn merge_maps_from_value(maps: Value, policy: String) -> DiagnosticResult<Value> {
    let items = maps
        .as_list()
        .ok_or_else(|| args_diag::std_merge_maps_needs_list(maps.type_name()))?;
    let mut merged = std::collections::BTreeMap::new();
    for (index, item) in items.iter().enumerate() {
        let entries = item
            .as_map()
            .ok_or_else(|| args_diag::std_merge_maps_needs_map(index, item.type_name()))?;
        for (key, value) in entries {
            if merged.contains_key(key) && policy == "fail_on_duplicate" {
                return Err(args_diag::std_merge_maps_duplicate(key));
            }
            merged.insert(key.clone(), value.clone());
        }
    }
    Ok(Value::map(merged))
}

/// Value-semantics core of `TYPE_OF()`: name the word a value holds.
///
/// Returns the registered descriptor name, the same string arity and
/// coercion errors print, so scripts branch on config shapes with the
/// vocabulary the errors already teach.
pub(crate) fn type_of_from_value(value: Value) -> DiagnosticResult<Value> {
    Ok(Value::string(value.type_name().to_string()))
}

/// Value-semantics core of `RAND()`: draw a `FLOAT` uniformly from
/// `[0, 1)`. Without a seed the draw comes from the thread RNG;
/// with one it is the first draw of a `StdRng` stream, so the same
/// seed draws the same value on every run. Impure by design either
/// way: unseeded calls differ, so this never rides the pure
/// placeholder or RPN paths.
pub(crate) fn rand_float_from_value(seed: Option<i64>) -> DiagnosticResult<Value> {
    use rand::{RngExt, SeedableRng};
    let draw = match seed {
        Some(n) => rand::rngs::StdRng::seed_from_u64(n as u64).random_range(0.0..1.0),
        None => rand::random::<f64>(),
    };
    Ok(Value::float(draw))
}

/// Value-semantics core of `BASE64_ENCODE()`: standard-alphabet
/// base64 with padding. Rejects non-`STRING` input naming the type
/// instead of rendering a silent empty.
pub(crate) fn base64_encode_from_value(text: Value) -> DiagnosticResult<Value> {
    use base64::Engine as _;
    let input = text
        .as_str()
        .ok_or_else(|| args_diag::std_base64_encode_needs_string(text.type_name()))?;
    Ok(Value::string(
        base64::engine::general_purpose::STANDARD.encode(input.as_bytes()),
    ))
}

/// Value-semantics core of `BASE64_DECODE()`: standard-alphabet
/// base64 back to UTF-8 text. Invalid alphabet characters and
/// non-UTF-8 payloads fail naming the input instead of rendering a
/// silent empty.
pub(crate) fn base64_decode_from_value(text: Value) -> DiagnosticResult<Value> {
    use base64::Engine as _;
    let input = text
        .as_str()
        .ok_or_else(|| args_diag::std_base64_decode_needs_string(text.type_name()))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(input)
        .map_err(|err| args_diag::std_base64_decode_failed(input, &err))?;
    let decoded = String::from_utf8(bytes).map_err(|_| args_diag::std_base64_decode_not_utf8())?;
    Ok(Value::string(decoded))
}

/// Value-semantics core of `TO_JSON()`: encode a script value as
/// JSON text. Only template-safe shapes survive; anything else
/// fails here instead of rendering as a silent empty. `pretty`
/// selects the two-space indented form; the compact form stays
/// the default and both keep sorted keys.
pub(crate) fn to_json_from_value(value: Value, pretty: bool) -> DiagnosticResult<Value> {
    value_to_json_string(&value, pretty).map(Value::string)
}

/// Read the `pretty` flag from a `TO_JSON` options `MAP`: missing means
/// compact output, `true` selects the indented form. A present
/// non-`BOOL` value (including `null`) fails the `BOOL` shape check with
/// the same keyed diagnostic `check_options` produces, so a dynamic
/// map reaching here unvalidated fails closed instead of panicking.
pub(crate) fn to_json_pretty_flag(options: &BTreeMap<String, Value>) -> DiagnosticResult<bool> {
    match options.get("pretty") {
        None => Ok(false),
        Some(value) => match value.as_bool() {
            Some(pretty) => Ok(pretty),
            None => Err(args_diag::check_option_value(
                &oxdock_parser::check_value_at(
                    &TypeTag::Bool,
                    value,
                    &format!("{}() option 'pretty'", super::function_names::FUNC_TO_JSON),
                )
                .expect_err("a non-BOOL word fails the BOOL shape check"),
            )),
        },
    }
}

/// Script values to JSON. Maps stay sorted (the word holds a BTreeMap);
/// only `STRING`, `INT`, `FLOAT`, `BOOL`, `NULL`, `PATH`, `LIST`, and `MAP` survive, plus
/// `HANDLE` words, which project as `{"task_id": N}` so task handles cross
/// JSON boundaries the same shape the typed helpers enforce. `PATH` words
/// project as their stored text, the same rendering the `PATH` to
/// `STRING` coercion produces. Anything else fails naming the type
/// instead of rendering a silent empty. Shared by `TO_JSON` and any host
/// bridging values across a JSON boundary (sentinel payloads, wire frames).
pub fn value_to_json(value: &Value) -> DiagnosticResult<serde_json::Value> {
    if let Some(id) = value.as_handle() {
        let mut map = serde_json::Map::new();
        map.insert(
            "task_id".to_string(),
            serde_json::Value::Number(serde_json::Number::from(id)),
        );
        return Ok(serde_json::Value::Object(map));
    }
    if value.is_null() {
        return Ok(serde_json::Value::Null);
    }
    if let Some(map) = value.as_map() {
        return map
            .iter()
            .map(|(key, item)| value_to_json(item).map(|v| (key.clone(), v)))
            .collect::<DiagnosticResult<serde_json::Map<_, _>>>()
            .map(serde_json::Value::Object);
    }
    if let Some(list) = value.as_list() {
        return list
            .iter()
            .map(value_to_json)
            .collect::<DiagnosticResult<Vec<_>>>()
            .map(serde_json::Value::Array);
    }
    if value.as_str().is_some() || value.as_path().is_some() {
        return Ok(serde_json::Value::String(string_or_path_text(value)?));
    }
    if let Some(i) = value.as_i64() {
        return Ok(serde_json::Value::Number(serde_json::Number::from(i)));
    }
    if let Some(f) = value.as_f64() {
        let number = serde_json::Number::from_f64(f)
            .ok_or_else(|| args_diag::std_to_json_non_finite_float(f))?;
        return Ok(serde_json::Value::Number(number));
    }
    if let Some(b) = value.as_bool() {
        return Ok(serde_json::Value::Bool(b));
    }
    Err(args_diag::std_to_json_unencodable(value.type_name()))
}

/// Serialize a script value to JSON text: the Rust-facing `TO_JSON`
/// encoder alongside [`value_to_json`]. `pretty` selects the
/// two-space indented form; the compact form stays available and
/// both keep sorted keys. No trailing newline is added: callers
/// whose output contract promises one append it at their boundary.
/// Shapes `value_to_json` rejects fail here with the same diagnostic.
pub fn value_to_json_string(value: &Value, pretty: bool) -> DiagnosticResult<String> {
    let json = value_to_json(value)?;
    let out = if pretty {
        serde_json::to_string_pretty(&json)
    } else {
        serde_json::to_string(&json)
    }
    .map_err(|err| args_diag::std_to_json_encode_failed(&err))?;
    Ok(out)
}

/// Descend one value through map keys / list indices: the shared
/// traversal behind every key-path read (AST, RPN, and templates),
/// so all report the same hard errors on missing keys instead of
/// rendering empty. Callers fetch the base through
/// [`load_var_binding`], the single read owner.
fn descend_value(current: Value, keys: &[String]) -> DiagnosticResult<Value> {
    // One shared walk behind every key-path read: the parser-owned
    // traversal does the stepping, this maps its shapes to eval
    // diagnostics so messages stay byte-identical.
    use oxdock_parser::value::TraverseError;
    Value::traverse_key_path(&current, keys)
        .cloned()
        .map_err(|err| match err {
            TraverseError::MissingKey { key } => args_diag::eval_key_not_found(&key),
            TraverseError::BadIndex { segment } => args_diag::eval_invalid_array_index(&segment),
            TraverseError::IndexOutOfBounds { index, .. } => {
                args_diag::eval_index_out_of_bounds(index)
            }
            TraverseError::OnPrimitive { segment } => args_diag::eval_traverse_scalar(&segment),
        })
}

/// Execute flat `CompiledMath` RPN with a local stack loop. All pops are
/// checked (`pop_stack`); `Call` args are popped then reversed to restore
/// left-to-right order before dispatch.
fn evaluate_compiled_math<P: ProcessManager>(
    ops: &[MathOp],
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Value> {
    let mut stack: Vec<Value> = Vec::with_capacity(8);
    for op in ops {
        match op {
            MathOp::PushConst(v) => {
                if let Some(s) = v.as_str() {
                    stack.push(Value::string(expand_string(s, &cx.state.envs, cx.state)?));
                } else {
                    stack.push(v.clone());
                }
            }
            MathOp::Load { name } => {
                stack.push(load_var_binding(cx.state, name)?);
            }
            MathOp::LoadConstRef { alias, name, keys } => {
                let base = super::import::resolve_const_ref(cx.state, alias, name)?;
                stack.push(descend_value(base, keys)?);
            }
            MathOp::LoadEnv(key) => match cx.state.get_env(key) {
                Some(v) => stack.push(Value::string(v.to_string())),
                // Same declared-absent rule as `BoundExpr::Env` above.
                None => stack.push(Value::string(String::new())),
            },
            MathOp::LoadKeyPath { base, keys } => {
                let base_value = load_var_binding(cx.state, base)?;
                stack.push(descend_value(base_value, keys)?);
            }
            MathOp::Call { name, arity } => {
                let mut args = Vec::with_capacity(*arity);
                for _ in 0..*arity {
                    args.push(pop_stack(&mut stack)?);
                }
                args.reverse();
                // RPN math routes through the single call owner:
                // resolution, the arity gate, and body dispatch live
                // in `resolve_call_entry`/`gate_call`/`execute_call_entry`
                // (`rpn_only`), shared with expression and statement
                // calls. Stateful fns run only when opted into `rpn`.
                let entry = super::handlers::resolve_call_entry(cx, name.as_str())?;
                super::handlers::gate_call(cx, name.as_str(), &entry, args.len())?;
                let val =
                    super::handlers::execute_call_entry(cx, name.as_str(), entry, args, true)?;
                stack.push(val);
            }
            MathOp::Inspect { name } => {
                let _ = load_var_binding(cx.state, name)?;
                stack.push(Value::map(super::handlers::inspect_var_map(cx, name)?));
            }
            // Binder-inserted guards peek without consuming; the
            // consuming ops below are computation-only.
            MathOp::ExpectNumeric { ctx } => {
                let top = stack
                    .last()
                    .ok_or_else(args_diag::eval_math_stack_underflow)?;
                expect_numeric_value(*ctx, top)?;
            }
            MathOp::ExpectNumericPair { ctx } => {
                if stack.len() < 2 {
                    return Err(args_diag::eval_math_stack_underflow());
                }
                let left = &stack[stack.len() - 2];
                let right = &stack[stack.len() - 1];
                expect_numeric_value(*ctx, left)?;
                expect_numeric_value(*ctx, right)?;
            }
            MathOp::Neg => {
                let val = pop_stack(&mut stack)?;
                stack.push(apply_neg(val)?);
            }
            MathOp::Add => {
                let right = pop_stack(&mut stack)?;
                let left = pop_stack(&mut stack)?;
                stack.push(apply_arith(ArithOp::Add, left, right)?);
            }
            MathOp::Sub => {
                let right = pop_stack(&mut stack)?;
                let left = pop_stack(&mut stack)?;
                stack.push(apply_arith(ArithOp::Sub, left, right)?);
            }
            MathOp::Mul => {
                let right = pop_stack(&mut stack)?;
                let left = pop_stack(&mut stack)?;
                stack.push(apply_arith(ArithOp::Mul, left, right)?);
            }
            MathOp::Div => {
                let right = pop_stack(&mut stack)?;
                let left = pop_stack(&mut stack)?;
                stack.push(apply_arith(ArithOp::Div, left, right)?);
            }
            MathOp::Mod => {
                let right = pop_stack(&mut stack)?;
                let left = pop_stack(&mut stack)?;
                stack.push(apply_arith(ArithOp::Mod, left, right)?);
            }
            MathOp::Lt => {
                let right = pop_stack(&mut stack)?;
                let left = pop_stack(&mut stack)?;
                stack.push(apply_compare(CompareOp::Lt, &left, &right)?);
            }
            MathOp::Le => {
                let right = pop_stack(&mut stack)?;
                let left = pop_stack(&mut stack)?;
                stack.push(apply_compare(CompareOp::Le, &left, &right)?);
            }
            MathOp::Gt => {
                let right = pop_stack(&mut stack)?;
                let left = pop_stack(&mut stack)?;
                stack.push(apply_compare(CompareOp::Gt, &left, &right)?);
            }
            MathOp::Ge => {
                let right = pop_stack(&mut stack)?;
                let left = pop_stack(&mut stack)?;
                stack.push(apply_compare(CompareOp::Ge, &left, &right)?);
            }
            MathOp::Eq => {
                let right = pop_stack(&mut stack)?;
                let left = pop_stack(&mut stack)?;
                stack.push(apply_compare(CompareOp::Eq, &left, &right)?);
            }
            MathOp::Ne => {
                let right = pop_stack(&mut stack)?;
                let left = pop_stack(&mut stack)?;
                stack.push(apply_compare(CompareOp::Ne, &left, &right)?);
            }
        }
    }
    if stack.len() != 1 {
        return Err(args_diag::eval_math_stack_len(stack.len()));
    }
    pop_stack(&mut stack)
}

/// Value-semantics core of `GLOB()`: operates on an already-evaluated
/// pattern value so both the AST and RPN paths share one implementation.
pub(crate) fn glob_from_value<P: ProcessManager>(
    args: &[Value],
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Value> {
    let pattern_val = args.first().ok_or_else(args_diag::std_glob_needs_arg)?;
    let Some(raw_pattern) = pattern_val.as_str() else {
        return Err(args_diag::std_glob_needs_string());
    };
    let raw_pattern = raw_pattern.to_string();

    // Up-front sandbox gate (mirrors `GuardedPath::glob_paths`): patterns are
    // sandbox-root-relative, so any `..` component escapes. Return empty
    // without traversing : the same empty-on-no-match GLOB semantics.
    if to_forward_slashes(&raw_pattern)
        .split('/')
        .any(|seg| seg == "..")
    {
        return Ok(Value::list(Vec::new()));
    }

    // GLOB lists the current root: ride the snapshot choke point so a
    // pending snapshot materializes here (a snapshot read), while local
    // roots resolve with zero I/O. The listing below then runs on concrete
    // paths in both cases.
    let _ = cx
        .state
        .fs
        .resolve_read(&cx.state.cwd, ".")
        .map_err(|err| args_diag::std_glob_resolve_failed(&err))?;
    let root = cx.state.fs.root().clone();
    let root_path = root.as_path().to_path_buf();
    let mut entries: Vec<Value> = root
        .glob_paths(&raw_pattern)
        .map_err(|err| args_diag::std_glob_list_failed(&err))?
        .into_iter()
        .filter_map(|p| {
            p.strip_prefix(&root_path)
                .ok()
                .map(|rel| Value::string(to_forward_slashes(&rel.to_string_lossy())))
        })
        .collect();

    entries.sort_by(|a, b| format!("{}", a).cmp(&format!("{}", b)));
    Ok(Value::list(entries))
}

/// Value-semantics core of `LOAD_TOML()`.
pub(crate) fn load_toml_from_value<P: ProcessManager>(
    args: &[Value],
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Value> {
    let path_val = args
        .first()
        .ok_or_else(args_diag::std_load_toml_needs_arg)?;
    let Some(path_str) = path_val.as_str() else {
        return Err(args_diag::std_load_toml_needs_string());
    };
    let path_str = path_str.to_string();
    let target = cx
        .state
        .fs
        .resolve_read(&cx.state.cwd, &path_str)
        .map_err(|err| args_diag::std_load_toml_resolve_failed(&path_str, &err))?;
    let content = cx
        .state
        .fs
        .read_file(&target)
        .map_err(|err| args_diag::std_load_toml_read_failed(&path_str, &err))?;
    let content_str = std::str::from_utf8(&content)
        .map_err(|err| args_diag::std_load_toml_not_utf8(&path_str, &err))?;
    load_toml_value(content_str)
}

/// Value-semantics core of `LOAD_JSON()`.
pub(crate) fn load_json_from_value<P: ProcessManager>(
    args: &[Value],
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Value> {
    let path_val = args
        .first()
        .ok_or_else(args_diag::std_load_json_needs_arg)?;
    let Some(path_str) = path_val.as_str() else {
        return Err(args_diag::std_load_json_needs_string());
    };
    let path_str = path_str.to_string();
    let target = cx
        .state
        .fs
        .resolve_read(&cx.state.cwd, &path_str)
        .map_err(|err| args_diag::std_load_json_resolve_failed(&path_str, &err))?;
    let content = cx
        .state
        .fs
        .read_file(&target)
        .map_err(|err| args_diag::std_load_json_read_failed(&path_str, &err))?;
    let content_str = std::str::from_utf8(&content)
        .map_err(|err| args_diag::std_load_json_not_utf8(&path_str, &err))?;
    load_json_value(content_str)
}

/// File core of `WINDOWS_PE_IMPORTS()`: resolve and read the
/// path, then parse its import directory.
pub(crate) fn windows_pe_imports_at_path<P: ProcessManager>(
    path_str: &str,
    cx: &mut StepCtx<'_, P>,
) -> DiagnosticResult<Value> {
    let target = cx
        .state
        .fs
        .resolve_read(&cx.state.cwd, path_str)
        .map_err(|err| args_diag::std_windows_pe_imports_resolve_failed(path_str, &err))?;
    let bytes = cx
        .state
        .fs
        .read_file(&target)
        .map_err(|err| args_diag::std_windows_pe_imports_read_failed(path_str, &err))?;
    let dlls = pe_imported_dlls(&bytes)
        .map_err(|reason| args_diag::std_windows_pe_imports_parse_failed(path_str, reason))?;
    Ok(Value::list(dlls.into_iter().map(Value::string).collect()))
}

/// Parse the DLL names a Windows Portable Executable (PE) image
/// imports, from its import directory (DataDirectory entry 1). Passive header
/// read: the image never executes, so any architecture's PE
/// parses on any host. Only imported names count; DLL-like
/// strings elsewhere in the image are ignored. Every bounds
/// or signature failure is an `Err` with a short reason, so
/// a malformed image fails closed instead of reporting no
/// imports.
pub fn pe_imported_dlls(bytes: &[u8]) -> Result<Vec<String>, &'static str> {
    fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
        bytes
            .get(offset..offset.checked_add(2)?)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
    }
    fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
        bytes
            .get(offset..offset.checked_add(4)?)
            .map(|quad| u32::from_le_bytes([quad[0], quad[1], quad[2], quad[3]]))
    }

    if bytes.len() < 64 {
        return Err("file too small to be a PE image");
    }
    if bytes[0] != b'M' || bytes[1] != b'Z' {
        return Err("missing MZ signature");
    }
    let pe_offset = usize::try_from(u32_at(bytes, 60).ok_or("truncated DOS header")?)
        .map_err(|_| "PE header offset out of bounds")?;
    if pe_offset
        .checked_add(24)
        .is_none_or(|end| end > bytes.len())
    {
        return Err("PE header offset out of bounds");
    }
    if bytes[pe_offset..pe_offset + 4] != *b"PE\0\0" {
        return Err("missing PE signature");
    }
    let number_of_sections =
        usize::from(u16_at(bytes, pe_offset + 6).ok_or("truncated COFF header")?);
    let size_of_optional =
        usize::from(u16_at(bytes, pe_offset + 20).ok_or("truncated COFF header")?);
    let optional_offset = pe_offset + 24;
    if size_of_optional < 2
        || optional_offset
            .checked_add(size_of_optional)
            .is_none_or(|end| end > bytes.len())
    {
        return Err("truncated optional header");
    }
    // The full COFF section table must lie inside the file
    // before any early return below, so a truncated table
    // fails closed even on images claiming no imports.
    let section_offset = optional_offset + size_of_optional;
    if section_offset
        .checked_add(number_of_sections * 40)
        .is_none_or(|end| end > bytes.len())
    {
        return Err("truncated section header");
    }
    let directory_offset =
        match u16_at(bytes, optional_offset).ok_or("truncated optional header")? {
            0x10B => optional_offset + 96,
            0x20B => optional_offset + 112,
            _ => return Err("unsupported optional header magic"),
        };
    if directory_offset > optional_offset + size_of_optional {
        return Err("optional header too small for data directories");
    }
    let number_of_directories =
        u32_at(bytes, directory_offset - 4).ok_or("truncated optional header")?;
    if number_of_directories < 2 {
        return Ok(Vec::new());
    }
    if directory_offset + 16 > optional_offset + size_of_optional {
        return Err("truncated import directory entry");
    }
    let import_rva = u32_at(bytes, directory_offset + 8).ok_or("truncated import directory")?;
    let import_size = u32_at(bytes, directory_offset + 12).ok_or("truncated import directory")?;
    if import_rva == 0 || import_size == 0 {
        return Ok(Vec::new());
    }
    // Section-bounded slice for an RVA: at least `min_len`
    // bytes must remain in the containing section's raw data,
    // and that raw data must lie inside the file. Reads can
    // never bleed into a neighbouring section on disk or
    // into the unbacked virtual tail.
    let rva_slice = |rva: u32, min_len: usize| -> Result<&[u8], &'static str> {
        let rva = u64::from(rva);
        for index in 0..number_of_sections {
            let header = section_offset + index * 40;
            let virtual_span =
                u64::from(u32_at(bytes, header + 8).ok_or("truncated section header")?);
            let raw_span = u64::from(u32_at(bytes, header + 16).ok_or("truncated section header")?);
            let span = virtual_span.max(raw_span);
            if span == 0 {
                continue;
            }
            let virtual_address =
                u64::from(u32_at(bytes, header + 12).ok_or("truncated section header")?);
            if rva >= virtual_address && rva < virtual_address + span {
                let delta = rva - virtual_address;
                if delta
                    .checked_add(u64::try_from(min_len).map_err(|_| "RVA out of bounds")?)
                    .is_none_or(|end| end > raw_span)
                {
                    return Err("RVA not backed by section data");
                }
                let raw_ptr =
                    u64::from(u32_at(bytes, header + 20).ok_or("truncated section header")?);
                let start = usize::try_from(raw_ptr + delta)
                    .map_err(|_| "RVA not backed by section data")?;
                let end = usize::try_from(raw_ptr + raw_span)
                    .map_err(|_| "RVA not backed by section data")?;
                if end > bytes.len() || start > end {
                    return Err("RVA not backed by section data");
                }
                return Ok(&bytes[start..end]);
            }
        }
        Err("RVA not backed by section data")
    };
    fn descriptor_field(descriptor: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes([
            descriptor[offset],
            descriptor[offset + 1],
            descriptor[offset + 2],
            descriptor[offset + 3],
        ])
    }
    let mut dlls = Vec::new();
    for index in 0.. {
        let desc_offset = u32::try_from(index * 20).map_err(|_| "import directory overflow")?;
        let desc_rva = import_rva
            .checked_add(desc_offset)
            .ok_or("import directory overflow")?;
        let descriptor = rva_slice(desc_rva, 20)?;
        let orig_thunk = descriptor_field(descriptor, 0);
        let name_rva = descriptor_field(descriptor, 12);
        let first_thunk = descriptor_field(descriptor, 16);
        if orig_thunk == 0 && name_rva == 0 && first_thunk == 0 {
            break;
        }
        if name_rva == 0 {
            return Err("import descriptor without a name");
        }
        let name_bytes = rva_slice(name_rva, 1)?;
        let nul = name_bytes
            .iter()
            .position(|byte| *byte == 0)
            .ok_or("unterminated DLL name in import directory")?;
        if nul == 0 {
            return Err("empty DLL name in import directory");
        }
        let raw_name = &name_bytes[..nul];
        if !raw_name.iter().all(|byte| (0x20..=0x7E).contains(byte)) {
            return Err("non-ASCII DLL name in import directory");
        }
        let name =
            std::str::from_utf8(raw_name).map_err(|_| "non-ASCII DLL name in import directory")?;
        dlls.push(name.to_string());
    }
    Ok(dlls)
}

/// Parse TOML content into a DSL `Value`.
pub fn load_toml_value(content: &str) -> DiagnosticResult<Value> {
    let json_val: serde_json::Value =
        toml::from_str(content).map_err(|err| args_diag::std_toml_parse_failed(&err))?;
    Ok(json_to_value(json_val))
}

/// Value-semantics core of `PARSE_TOML()`: parse TOML text already held
/// in memory, using the same conversion as file loading.
pub(crate) fn parse_toml_from_value(value: Value) -> DiagnosticResult<Value> {
    let Some(text) = value.as_str() else {
        return Err(args_diag::std_parse_toml_needs_string(value.type_name()));
    };
    load_toml_value(text)
}

/// Parse JSON content into a DSL `Value`.
pub fn load_json_value(content: &str) -> DiagnosticResult<Value> {
    let stripped = strip_json_comments(content);
    let json_val: serde_json::Value =
        serde_json::from_str(&stripped).map_err(|err| args_diag::std_json_parse_failed(&err))?;
    Ok(json_to_value(json_val))
}

/// Strip `//` line and `/* */` block comments outside strings, so
/// config and data files can carry usage notes. Comment bytes become
/// spaces (newlines kept) to hold error line numbers steady.
/// `//` inside a `"quoted string"` is data and survives.
pub fn strip_json_comments(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let mut chars = content.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            continue;
        }
        if c == '/' {
            match chars.peek() {
                Some('/') => {
                    chars.next();
                    out.push(' ');
                    out.push(' ');
                    for c2 in chars.by_ref() {
                        if c2 == '\n' {
                            out.push('\n');
                            break;
                        }
                        out.push(' ');
                    }
                    continue;
                }
                Some('*') => {
                    chars.next();
                    out.push(' ');
                    out.push(' ');
                    let mut prev_star = false;
                    for c2 in chars.by_ref() {
                        if c2 == '\n' {
                            out.push('\n');
                        } else {
                            out.push(' ');
                        }
                        if prev_star && c2 == '/' {
                            break;
                        }
                        prev_star = c2 == '*';
                    }
                    continue;
                }
                _ => {
                    out.push(c);
                    continue;
                }
            }
        }
        out.push(c);
    }
    out
}

/// Value-semantics core of `PARSE_JSON()`: parse JSON text already held
/// in memory, using the same conversion as file loading.
pub(crate) fn parse_json_from_value(value: Value) -> DiagnosticResult<Value> {
    let Some(text) = value.as_str() else {
        return Err(args_diag::std_parse_json_needs_string(value.type_name()));
    };
    load_json_value(text)
}

/// Tag-directed JSON decoding for host boundaries. `None` and
/// non-`HANDLE` tags behave exactly like [`json_to_value`]; a
/// `Some(TypeTag::Handle)` tag requires the `{"task_id": N}` object
/// form and rejects anything else naming the shape. Shape errors
/// (non-object, missing key, surplus keys, zero id) fail here;
/// unknown ids fail later at task lookup.
pub fn json_to_value_typed(tag: Option<&TypeTag>, v: serde_json::Value) -> DiagnosticResult<Value> {
    if !matches!(tag, Some(TypeTag::Handle)) {
        return Ok(json_to_value(v));
    }
    let map = match v {
        serde_json::Value::Object(map) => map,
        other => return Err(args_diag::json_handle_needs_object(&other)),
    };
    if map.len() != 1 || !map.contains_key("task_id") {
        return Err(args_diag::json_handle_exact_shape());
    }
    let id = match map["task_id"] {
        serde_json::Value::Number(ref n) => n.as_u64().filter(|id| *id >= 1),
        _ => None,
    }
    .ok_or_else(args_diag::json_handle_task_id_positive)?;
    Ok(Value::handle(id))
}

/// Tag-directed JSON encoding for host boundaries. `None` and
/// non-`HANDLE` tags behave exactly like [`value_to_json`]; a
/// `Some(TypeTag::Handle)` tag projects the id as `{"task_id": N}`
/// and fails naming the type for anything that is not a handle.
pub fn value_to_json_typed(
    tag: Option<&TypeTag>,
    value: &Value,
) -> DiagnosticResult<serde_json::Value> {
    if !matches!(tag, Some(TypeTag::Handle)) {
        return value_to_json(value);
    }
    match value.as_handle() {
        Some(id) => {
            let mut map = serde_json::Map::new();
            map.insert(
                "task_id".to_string(),
                serde_json::Value::Number(serde_json::Number::from(id)),
            );
            Ok(serde_json::Value::Object(map))
        }
        None => Err(args_diag::json_handle_encode_needs_handle(
            value.type_name(),
        )),
    }
}

/// Convert a `serde_json::Value` to a DSL `Value`. The strict inverse
/// of [`value_to_json`] over the shapes it emits: numbers that fit
/// `i64` bind `INT`, the rest bind `FLOAT`, and null binds the `NULL`
/// word (never a string), so `TO_JSON(PARSE_JSON(s))` round-trips
/// null exactly. Shared by `PARSE_JSON` and any host decoding
/// values back across a JSON boundary.
pub fn json_to_value(v: serde_json::Value) -> Value {
    match v {
        serde_json::Value::String(s) => Value::string(s),
        serde_json::Value::Bool(b) => Value::bool(b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::int(i)
            } else if let Some(f) = n.as_f64() {
                Value::float(f)
            } else {
                Value::string(n.to_string())
            }
        }
        serde_json::Value::Array(arr) => Value::list(arr.into_iter().map(json_to_value).collect()),
        serde_json::Value::Object(map) => Value::map(
            map.into_iter()
                .map(|(k, v)| (k, json_to_value(v)))
                .collect(),
        ),
        serde_json::Value::Null => Value::null(),
    }
}

/// Bundled bound-template expansion input: the pre-lowered template
/// plus its environment snapshot and executing state. Threaded as one
/// struct (never positional) so future site/scope threading cannot
/// transpose the triple.
pub(crate) struct ExpandBoundTemplate<'a, P: ProcessManager> {
    pub template: &'a super::type_binder::BoundTemplate,
    pub env: &'a std::collections::HashMap<String, String>,
    pub state: &'a ExecState<P>,
}

/// Single expanding reader for pre-lowered inline templates: iterates
/// `BoundTemplate` parts snapshot-pure (no source re-scan, no
/// re-classification). Literal parts arrive already unescaped from
/// `lower_inline_template`; environment reads arrive pre-split with
/// their trimmed key; expression bodies arrive pre-bound through
/// `lower_placeholder`, so the reader matches `BoundTemplateExpr` directly.
/// Diagnostics and keys are byte-identical to the legacy string loop
/// by construction.
pub(crate) fn expand_bound_template<P: ProcessManager>(
    input: ExpandBoundTemplate<'_, P>,
) -> DiagnosticResult<String> {
    expand_bound_template_impl(input, false)
}

/// [`expand_bound_template`] for shell-form `RUN` arguments: a
/// placeholder resolving to a `LIST` fails closed
/// (`eval_run_list_in_shell`) instead of space-joining.
pub(crate) fn expand_bound_template_run<P: ProcessManager>(
    input: ExpandBoundTemplate<'_, P>,
) -> DiagnosticResult<String> {
    expand_bound_template_impl(input, true)
}

fn expand_bound_template_impl<P: ProcessManager>(
    input: ExpandBoundTemplate<'_, P>,
    reject_list: bool,
) -> DiagnosticResult<String> {
    use super::type_binder::{BoundTemplateExpr, BoundTemplatePart};
    let template = input.template;
    let env = input.env;
    let state = input.state;
    let mut output = String::with_capacity(
        template
            .parts
            .iter()
            .filter_map(|part| match part {
                BoundTemplatePart::Lit { text } => Some(text.len()),
                BoundTemplatePart::Env { .. } | BoundTemplatePart::Expr { .. } => None,
            })
            .sum::<usize>()
            .max(template.parts.len()),
    );
    // One diagnostic for every unresolvable bare key: missing keys
    // never render empty. Bare keys read the same store as $vars, so
    // a miss suggests the sigil form (or the env form when the host
    // bridges that name).
    let missing_key = |key: &str| {
        let env_hint = env.contains_key(key) || state.get_env(key).is_some();
        args_diag::eval_template_missing_key(key, env_hint)
    };
    for part in &template.parts {
        match part {
            BoundTemplatePart::Lit { text } => output.push_str(text),
            // `{{ env:KEY }}` reads the script env: absent names
            // read empty. Undeclared names never reach here: the
            // static gate rejects them before any step runs, so
            // a runtime miss is always a declared name the host
            // did not bridge. `{{ script_env:KEY }}` reads the
            // explicit script env only. Keys arrive trimmed once
            // from lowering, so the reader never re-trims; empty
            // names bail like the streaming layer instead of
            // reading empty.
            BoundTemplatePart::Env { key, script_only } => {
                if key.is_empty() {
                    return Err(args_diag::eval_template_empty_env());
                }
                if *script_only {
                    if let Some(v) = env.get(key.as_str()).map(String::as_str) {
                        output.push_str(v);
                    }
                } else if let Some(v) = env
                    .get(key.as_str())
                    .map(String::as_str)
                    .or_else(|| state.get_env(key.as_str()))
                {
                    output.push_str(v);
                }
            }
            BoundTemplatePart::Expr { expr } => match expr {
                BoundTemplateExpr::Empty => {
                    return Err(args_diag::eval_template_empty_placeholder());
                }
                BoundTemplateExpr::DollarQualified { alias, name, keys } => {
                    let base = super::import::resolve_const_ref(state, alias, name)?;
                    let value = descend_value(base, keys)?;
                    reject_run_shell_list(&value, reject_list)?;
                    output.push_str(&format_value_for_string(&value)?);
                }
                BoundTemplateExpr::Dollar { base, keys } => {
                    // {{ $var }} or {{ $var.path.0 }} : same hard
                    // resolution as expression-position key paths, so
                    // templates and code agree on every error. Bare
                    // $var never reads the environment; use {{ env:KEY }}.
                    // Base plus tail split once at bind time, so the
                    // reader loads directly with no fallback.
                    let base_value = load_var_binding(state, base)?;
                    let value = descend_value(base_value, keys)?;
                    reject_run_shell_list(&value, reject_list)?;
                    output.push_str(&format_value_for_string(&value)?);
                }
                BoundTemplateExpr::Invalid { rest } => {
                    return Err(args_diag::eval_template_invalid_key(rest));
                }
                // Bare-sigil spellings never resolve (use the `$`
                // form): one wording owner for every shape.
                BoundTemplateExpr::BareSigil { key } => {
                    return Err(args_diag::eval_template_bare_sigil(key));
                }
                BoundTemplateExpr::Bare { key } => {
                    return Err(missing_key(key));
                }
                BoundTemplateExpr::Call {
                    module,
                    name,
                    args: arg_srcs,
                } => {
                    // `{{ MODULE::FUNC(args) }}` through the shared
                    // pure table: the same registry EXPAND
                    // templates resolve, so ordinary strings and
                    // file templates agree. Shape detection ran once
                    // at bind time through the shared template
                    // grammar (also behind parse-time
                    // qualification), so the two can never disagree
                    // on what counts as one call.
                    // Dispatch and the unknown-name error live in
                    // [`super::native::placeholder_resolver`]; known
                    // script, stateful, and aliased callees get the
                    // descriptive static-gate wording instead of the
                    // unknown-function listing (file-backed templates
                    // skip static validation, so runtime names them).
                    let resolve = super::native::placeholder_resolver(state.pure_function_table());
                    let vars = state.all_vars();
                    // Args arrive pre-split from the binder; the
                    // shared call-arg vector owner resolves each one
                    // with the live-`CONST` store plus the shared
                    // descend owner and the `dsl.eval.*` bare-leaf
                    // key, so ordinary strings and file templates
                    // agree on arity and order by construction.
                    let args =
                        oxdock_process::resolve_call_arg_vec(oxdock_process::CallArgVecInput {
                            arg_srcs,
                            vars: &vars,
                            const_resolver: Some(&|alias, name, keys| {
                                let base = super::import::resolve_const_ref(state, alias, name)?;
                                descend_value(base, keys)
                            }),
                            on_bare: &|bare| args_diag::eval_const_arg_bare_sigil(bare.trim()),
                        })?;
                    let result = match resolve(module, name, args) {
                        Ok(value) => value,
                        Err(err) => {
                            // Lazy miss classification on resolver failure.
                            if let Some(text) = state.functions.describe_unit_placeholder_miss(
                                &super::import::active_unit_alias_targets(state),
                                module,
                                name,
                            ) {
                                return Err(args_diag::eval_template_placeholder_miss(&text));
                            }
                            return Err(err);
                        }
                    };
                    reject_run_shell_list(&result, reject_list)?;
                    output.push_str(&format_value_for_string(&result)?);
                }
            },
        }
    }
    Ok(output)
}

/// Single-pass string expansion: thin wrapper over the bound path.
/// Lowers via the single `lower_inline_template` owner (segmentation
/// plus DSL unescape) then expands via `expand_bound_template`.
/// Dynamic fallback only: static step-bound readers resolve through
/// retention (`resolve_static_template`) without re-scanning; this
/// stays for genuinely dynamic text (expression-internal literals,
/// streaming paths) and unbound test phases.
///
/// `{{ $var }}` : interpolates script variable (supports key-paths:
/// `{{ $d.name.0 }}`); unknown names are a hard error.
/// `{{ env:KEY }}` : interpolates a declared environment variable
/// (`INHERIT_ENV`); absent names read empty. Undeclared names never
/// reach here: the static gate rejects them before any step runs.
/// `{{ script_env:KEY }}` : same, script env only.
/// `{{ bare_key }}` : interpolates a DSL variable, never env;
/// unknown names are a hard error.
/// `{{ MODULE::FUNC(args) }}` : pure call through the registry;
/// unknown functions are a hard error.
/// Bare `$` is literal text : `{{ }}` is the ONLY interpolation trigger.
///
/// Missing keys never render empty, with one deliberate exception:
/// absent environment reads. Undeclared `env:` names fail statically
/// before any step runs, so a runtime miss is always a declared name
/// whose host bridged nothing — which reads empty, exactly like a
/// host-provided empty value.
///
/// Escape rules (applied once at lowering):
/// - `\\` is a literal backslash
/// - `\{{` is a literal opener (skip template expansion)
/// - `\n`, `\t`, `\r`, `\"` are control characters
/// - Unrecognized escapes keep the backslash
pub(crate) fn expand_string<P: ProcessManager>(
    input: &str,
    env: &std::collections::HashMap<String, String>,
    state: &ExecState<P>,
) -> DiagnosticResult<String> {
    let bound = super::type_binder::lower_inline_template(input);
    let input = ExpandBoundTemplate {
        template: &bound,
        env,
        state,
    };
    // Single owner for the mode choice: while a shell-form `RUN`
    // argument is resolving (`in_run_shell_arg`), literal templates
    // expand through the run gate so a `LIST` placeholder fails
    // closed instead of space-joining. Every other context keeps
    // the plain expansion.
    if state.in_run_shell_arg {
        expand_bound_template_run(input)
    } else {
        expand_bound_template(input)
    }
}

/// Expand bare `$var` references in a string using DSL scope.
/// Used by RUN commands to expand DSL variables before passing to shell.
/// Undefined variables are left as-is (shell will handle them).
/// Two escape hatches pass text through to the shell untouched:
/// `\$` emits a literal `$` (backslash consumed, no expansion), and `$`
/// inside a `{{ ... }}` span is never expanded (such spans are literal by
/// construction : real templates were already interpolated upstream, and
/// `\{{` escapes arrive here with their braces intact).
/// Note: `\\$var` (literal backslash plus interpolation) is indistinguishable
/// from `\$var` at this stage (`expand_string` already collapsed `\\`), so it
/// also yields a literal `$var`; prefer `{{ $var }}`-adjacent forms when a
/// literal backslash must precede an interpolated value.
#[cfg(test)]
pub(crate) fn expand_dsl_vars<P: ProcessManager>(
    input: &str,
    state: &ExecState<P>,
) -> DiagnosticResult<String> {
    expand_dsl_vars_impl(input, state, false)
}

/// `expand_dsl_vars` for shell-form `RUN` arguments: a `$var`
/// holding a `LIST` fails closed (`eval_run_list_in_shell`) instead
/// of space-joining into the shell string.
pub(crate) fn expand_dsl_vars_for_run<P: ProcessManager>(
    input: &str,
    state: &ExecState<P>,
) -> DiagnosticResult<String> {
    expand_dsl_vars_impl(input, state, true)
}

/// One segment of shell text under the bare-`$var` rule: literal
/// text (escapes already folded, `{{ ... }}` spans verbatim) or one
/// unescaped `$ident` reference (sigil stripped).
enum DslVarSegment {
    Text(String),
    Var(String),
}

/// Single owner for the bare-`$var` boundary rule: `\$` folds to a
/// literal `$`, `$` inside a `{{ ... }}` span is never a reference,
/// and a reference is `$` plus a maximal `[A-Za-z0-9_]` run. The
/// runtime post-pass (`expand_dsl_vars_impl`) and the static
/// shell-list scan (`bare_dsl_var_idents`) both ride this
/// segmentation, so what counts as one bare reference can never
/// drift between the gates.
fn dsl_var_segments(input: &str) -> Vec<DslVarSegment> {
    let mut segments = Vec::new();
    let mut text = String::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&VAR_SIGIL_CHAR) {
            text.push(VAR_SIGIL_CHAR);
            chars.next();
            continue;
        }
        if c == '{' && chars.peek() == Some(&'{') {
            text.push('{');
            text.push(chars.next().unwrap_or('{'));
            while let Some(ch) = chars.next() {
                text.push(ch);
                if ch == '}' && chars.peek() == Some(&'}') {
                    text.push(chars.next().unwrap_or('}'));
                    break;
                }
            }
            continue;
        }
        if c == VAR_SIGIL_CHAR {
            let mut var_name = String::new();
            while let Some(&ch) = chars.peek() {
                if ch.is_ascii_alphanumeric() || ch == '_' {
                    var_name.push(ch);
                    chars.next();
                } else {
                    break;
                }
            }
            if var_name.is_empty() {
                text.push(VAR_SIGIL_CHAR);
                continue;
            }
            if !text.is_empty() {
                segments.push(DslVarSegment::Text(std::mem::take(&mut text)));
            }
            segments.push(DslVarSegment::Var(var_name));
            continue;
        }
        text.push(c);
    }
    if !text.is_empty() {
        segments.push(DslVarSegment::Text(text));
    }
    segments
}

/// Bare `$ident` references in shell text, sigils stripped, in
/// occurrence order: the static twin of the runtime post-pass. The
/// checker rejects references whose binding is statically
/// `LIST`-typed; undeclared names stay shell text here exactly as
/// they do at runtime.
pub(crate) fn bare_dsl_var_idents(input: &str) -> Vec<String> {
    dsl_var_segments(input)
        .into_iter()
        .filter_map(|segment| match segment {
            DslVarSegment::Var(name) => Some(name),
            DslVarSegment::Text(_) => None,
        })
        .collect()
}

fn expand_dsl_vars_impl<P: ProcessManager>(
    input: &str,
    state: &ExecState<P>,
    reject_list: bool,
) -> DiagnosticResult<String> {
    let mut output = String::with_capacity(input.len());
    for segment in dsl_var_segments(input) {
        match segment {
            DslVarSegment::Text(text) => output.push_str(&text),
            DslVarSegment::Var(var_name) => {
                if let Some(val) = state.get_var(&var_name) {
                    reject_run_shell_list(&val, reject_list)?;
                    output.push_str(&format_value_for_string(&val)?);
                } else {
                    output.push(VAR_SIGIL_CHAR);
                    output.push_str(&var_name);
                }
            }
        }
    }
    Ok(output)
}

/// Compile size limit for `TEXT_*` regex patterns. Bounds automata
/// construction so a hostile pattern fails closed at compile time.
pub(crate) const TEXT_REGEX_SIZE_LIMIT: usize = 1_000_000;

/// Bound on cached compiled patterns. Loops reusing a few patterns (a
/// per-line `TEXT_MATCH` over many lines) compile once; adversarial
/// pattern churn clears instead of growing without bound. Keyed by the
/// pattern text alone: compilation is a pure function of it.
const TEXT_PATTERN_CACHE_MAX: usize = 64;

static TEXT_PATTERN_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, regex::Regex>>,
> = std::sync::OnceLock::new();

fn text_pattern_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, regex::Regex>>
{
    TEXT_PATTERN_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Compile a `TEXT_*` regex pattern, failing closed with position
/// info on bad patterns. The `regex` crate is automata backed with
/// linear-time matching and no backtracking. Compiled successes cache
/// by pattern text so repeated calls skip reconstruction; a poisoned
/// cache degrades to recompiling instead of failing.
pub(crate) fn text_compile_pattern(func: &str, pattern: &str) -> DiagnosticResult<regex::Regex> {
    if let Some(hit) = text_pattern_cache()
        .lock()
        .map(|guard| guard.get(pattern).cloned())
        .unwrap_or(None)
    {
        return Ok(hit);
    }
    let re = regex::RegexBuilder::new(pattern)
        .size_limit(TEXT_REGEX_SIZE_LIMIT)
        .build()
        .map_err(|err| args_diag::std_text_invalid_pattern(func, pattern, &err))?;
    if let Ok(mut guard) = text_pattern_cache().lock() {
        if guard.len() >= TEXT_PATTERN_CACHE_MAX {
            guard.clear();
        }
        guard.insert(pattern.to_string(), re.clone());
    }
    Ok(re)
}

/// Trim Unicode whitespace from both ends.
pub(crate) fn text_trim_str(s: &str) -> String {
    s.trim().to_string()
}

/// Strip one leading `prefix`, returning the input unchanged when absent.
pub(crate) fn text_trim_prefix_str(s: &str, prefix: &str) -> String {
    s.strip_prefix(prefix).unwrap_or(s).to_string()
}

/// Strip one trailing `suffix`, returning the input unchanged when absent.
pub(crate) fn text_trim_suffix_str(s: &str, suffix: &str) -> String {
    s.strip_suffix(suffix).unwrap_or(s).to_string()
}

/// Split on a literal delimiter. An empty delimiter splits into chars.
pub(crate) fn text_split_str(s: &str, delimiter: &str) -> Vec<String> {
    if delimiter.is_empty() {
        return s.chars().map(|c| c.to_string()).collect();
    }
    s.split(delimiter).map(str::to_string).collect()
}

/// Split into whitespace-separated fields, ignoring empties.
pub(crate) fn text_fields_str(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_string).collect()
}

/// Split into lines with universal newline handling: normalize through
/// the line-ending crate first so LF, CRLF, CR, and mixed endings all
/// split, then delegate the split itself to `LineEnding::split` rather
/// than hand-rolling the scan. Bare `LineEnding::split` alone only
/// splits the predominant ending, leaving mixed breaks joined.
pub(crate) fn text_lines_str(s: &str) -> Vec<String> {
    line_ending::LineEnding::split(&line_ending::LineEnding::normalize(s))
}

/// Literal replacement, failing closed on an empty search string:
/// `str::replace` with an empty needle injects between every char.
pub(crate) fn text_replace_literal_str(
    s: &str,
    from: &str,
    to: &str,
    func: &str,
) -> DiagnosticResult<String> {
    if from.is_empty() {
        return Err(args_diag::std_text_needs_search(func));
    }
    Ok(s.replace(from, to))
}

/// Regex replacement with `$1` and `$name` capture expansion over every
/// match. Bad patterns fail closed through the shared compiler.
pub(crate) fn text_replace_regex_str(
    s: &str,
    pattern: &str,
    replacement: &str,
    func: &str,
) -> DiagnosticResult<String> {
    let re = text_compile_pattern(func, pattern)?;
    Ok(re.replace_all(s, replacement).into_owned())
}

/// Count non-overlapping literal occurrences, failing closed on an
/// empty needle: `str` matching with an empty needle binds every
/// character boundary, which is never the caller's intent.
pub(crate) fn text_count_str(s: &str, needle: &str, func: &str) -> DiagnosticResult<i64> {
    if needle.is_empty() {
        return Err(args_diag::std_text_needs_needle(func));
    }
    Ok(s.match_indices(needle).count() as i64)
}

/// Lines matching a pattern, splitting with universal newline
/// handling like `TEXT_LINES`: the `grep` shape (matching lines out, a
/// miss binds an empty list, never an error). `invert` flips the
/// filter to the `grep -v` shape: every non-matching line comes back
/// in order. Case follows the pattern: an inline `(?i)` flag makes
/// uppercase and lowercase letters match each other.
pub(crate) fn text_grep_str(
    s: &str,
    pattern: &str,
    invert: bool,
    func: &str,
) -> DiagnosticResult<Vec<String>> {
    let re = text_compile_pattern(func, pattern)?;
    Ok(text_lines_str(s)
        .into_iter()
        .filter(|line| re.is_match(line) != invert)
        .collect())
}

/// Count lines matching a pattern: the `grep -c` shape over
/// [`text_grep_str`], so one line counts once no matter how many times
/// it hits.
pub(crate) fn text_count_matches_str(s: &str, pattern: &str, func: &str) -> DiagnosticResult<i64> {
    Ok(text_grep_str(s, pattern, false, func)?.len() as i64)
}

/// Read the `invert` flag from a `TEXT_GREP` options `MAP`: missing
/// means keep matching lines, `true` flips to the `grep -v` shape.
/// `check_options` verified the shape above; the read below narrows
/// infallibly after.
pub(crate) fn text_invert_flag(options: &std::collections::BTreeMap<String, Value>) -> bool {
    options
        .get("invert")
        .map(|value| value.as_bool().expect("check_options verified BOOL"))
        .unwrap_or(false)
}

/// Slice universal lines 1-based inclusive, clamping past the end
/// like `sed -n 'A,Bp'`: a start past the last line binds an empty
/// list, and an end past it stops at the last line. `from < 1` or
/// `from > to` fails closed, since no line reading satisfies it.
pub(crate) fn text_lines_range_str(
    s: &str,
    from: i64,
    to: i64,
    func: &str,
) -> DiagnosticResult<Vec<String>> {
    if from < 1 {
        return Err(args_diag::std_text_needs_one_based_start(func, from));
    }
    if from > to {
        return Err(args_diag::std_text_needs_ordered_range(func, from, to));
    }
    let lines = text_lines_str(s);
    let start = (from - 1) as usize;
    if start >= lines.len() {
        return Ok(Vec::new());
    }
    let end = (to as usize).min(lines.len());
    Ok(lines[start..end].to_vec())
}

/// Capture groups for the first match: index 0 is the full match,
/// following indexes are groups in order. Non-participating groups
/// bind empty so indexes stay stable. No match binds an empty list.
pub(crate) fn text_extract_str(
    s: &str,
    pattern: &str,
    func: &str,
) -> DiagnosticResult<Vec<String>> {
    let re = text_compile_pattern(func, pattern)?;
    let Some(caps) = re.captures(s) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(caps.len());
    for i in 0..caps.len() {
        out.push(
            caps.get(i)
                .map(|m| m.as_str().to_string())
                .unwrap_or_default(),
        );
    }
    Ok(out)
}

/// One streaming text transform over a pipe. String inputs apply
/// eagerly through `apply_str` with identical semantics; pipe inputs
/// stream chunk by chunk on a pump thread with O(chunk) memory plus
/// op-bounded windows, spilling through `SpillBuffer` where a
/// hold-back can grow (trim's trailing whitespace). Backpressure rides
/// the pipe substrate: a stalled reader stalls the pump, and output
/// past the spill backlog cap fails its write and ends the stream.
pub(crate) enum TextPump {
    Trim,
    TrimPrefix(String),
    TrimSuffix(String),
    ToUpper,
    ToLower,
    ReplaceLiteral { from: String, to: String },
}

impl TextPump {
    /// Eager string application with the exact semantics the pump
    /// produces chunk by chunk, so string and pipe inputs agree.
    /// Shared by the stateful body and the template projection.
    pub(crate) fn apply_str(&self, s: &str, func: &str) -> DiagnosticResult<String> {
        match self {
            TextPump::Trim => Ok(text_trim_str(s)),
            TextPump::TrimPrefix(prefix) => Ok(text_trim_prefix_str(s, prefix)),
            TextPump::TrimSuffix(suffix) => Ok(text_trim_suffix_str(s, suffix)),
            TextPump::ToUpper => Ok(s.to_uppercase()),
            TextPump::ToLower => Ok(s.to_lowercase()),
            TextPump::ReplaceLiteral { from, to } => {
                Ok(text_replace_literal_str(s, from, to, func)?)
            }
        }
    }
}

/// String-only projection of a mirror op for `{{ }}` placeholder
/// expansion: strings apply eagerly through the shared pump semantics,
/// pipes bail naming the step IO they need (placeholder evaluation
/// has no step context to pump through).
pub(crate) fn mirror_string(func: &str, value: &Value, pump: TextPump) -> DiagnosticResult<Value> {
    if let Some(s) = value.as_str() {
        return pump.apply_str(s, func).map(Value::string);
    }
    Err(args_diag::std_pipe_needs_step_io(func))
}

/// Mirror a `STRING|PIPE` input through a transform: strings apply
/// eagerly, pipes stream on a named pump thread while the output
/// handle returns immediately. Argument validation that can fail
/// (empty search strings) runs before spawning so misuses bail at the
/// call site instead of truncating a stream.
pub(crate) fn mirror_stream<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    func: &str,
    value: &Value,
    pump: TextPump,
) -> DiagnosticResult<Value> {
    if let Some(s) = value.as_str() {
        return pump.apply_str(s, func).map(Value::string);
    }
    if value.as_pipe_handle().is_none() {
        return Err(args_diag::coerce_type_mismatch(
            &format!("{func} text position"),
            &oxdock_parser::union_tag!(String, Pipe),
            value,
        ));
    }
    if let TextPump::ReplaceLiteral { from, .. } = &pump
        && from.is_empty()
    {
        return Err(args_diag::std_text_needs_search(func));
    }
    let reader = cx
        .pipe_reader(value)
        .map_err(|err| args_diag::std_pipe_read_failed(func, &err))?;
    let output = cx.new_pipe();
    let writer = cx
        .pipe_writer(&output)
        .map_err(|err| args_diag::std_pipe_create_failed(func, &err))?;
    let cancelled = cx.cancel_token();
    let thread_name = format!("oxdock-text-{func}-pump");
    std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || run_text_pump(reader, writer, pump, &cancelled))
        .map_err(|err| args_diag::std_pipe_spawn_failed(func, &err))?;
    Ok(output)
}

/// Pump body: move bytes from `reader` to `writer` through one
/// transform until input EOF, cancellation, or failure. The writer
/// drops on every exit path, so the output pipe closes and downstream
/// readers observe EOF instead of hanging. Mid-stream failures
/// (undecodable bytes in a char-interpreting op, a spill write past
/// the backlog cap) trip the shared cancellation flag before exiting:
/// the pump thread owns no call-site error channel, so tripping cancel
/// fails the run loudly at the next step boundary instead of letting
/// consumers proceed on truncated bytes. A downstream disconnect
/// (`BrokenPipe`) stops cleanly with no trip: short-circuiting a
/// pipeline must never read as an engine abort.
fn run_text_pump(
    reader: SharedInput,
    writer: SharedOutput,
    pump: TextPump,
    cancelled: &AtomicBool,
) {
    let fail_closed = |cancelled: &AtomicBool| {
        cancelled.store(true, Ordering::SeqCst);
    };
    let mut state = TextPumpState::new(pump);
    let mut chunk = [0u8; super::io::CHUNK_SIZE];
    loop {
        if cancelled.load(Ordering::SeqCst) {
            break;
        }
        let n = match reader.lock() {
            Ok(mut guard) => match guard.read(&mut chunk) {
                Ok(n) => n,
                Err(_) => {
                    fail_closed(cancelled);
                    break;
                }
            },
            Err(_) => {
                fail_closed(cancelled);
                break;
            }
        };
        if n == 0 {
            if let Err(e) = state.flush(&writer)
                && e.key() != args_diag::KEY_STD_PUMP_DOWNSTREAM_CLOSED
            {
                fail_closed(cancelled);
            }
            break;
        }
        if let Err(e) = state.push(&chunk[..n], &writer) {
            if e.key() != args_diag::KEY_STD_PUMP_DOWNSTREAM_CLOSED {
                fail_closed(cancelled);
            }
            break;
        }
    }
}

/// Per-op streaming state behind `run_text_pump`. `push` transforms one
/// input chunk and writes output promptly; `flush` emits the trailing
/// remainder at input EOF. Either fails on undecodable bytes (char
/// interpreting ops), poisoned locks, or spill writes past the backlog
/// cap; the pump ends the stream on any failure.
enum TextPumpState {
    Case {
        upper: bool,
        carry: Vec<u8>,
    },
    Trim {
        leading: bool,
        carry: Vec<u8>,
        held: SpillBuffer,
    },
    Prefix {
        prefix: Vec<u8>,
        buf: Vec<u8>,
        decided: bool,
    },
    Suffix {
        suffix: Vec<u8>,
        window: Vec<u8>,
    },
    Replace {
        from: Vec<u8>,
        to: Vec<u8>,
        buf: Vec<u8>,
    },
}

impl TextPumpState {
    fn new(pump: TextPump) -> Self {
        match pump {
            TextPump::Trim => Self::Trim {
                leading: false,
                carry: Vec::new(),
                held: SpillBuffer::new(),
            },
            TextPump::TrimPrefix(prefix) => Self::Prefix {
                prefix: prefix.into_bytes(),
                buf: Vec::new(),
                decided: false,
            },
            TextPump::TrimSuffix(suffix) => Self::Suffix {
                suffix: suffix.into_bytes(),
                window: Vec::new(),
            },
            TextPump::ToUpper => Self::Case {
                upper: true,
                carry: Vec::new(),
            },
            TextPump::ToLower => Self::Case {
                upper: false,
                carry: Vec::new(),
            },
            TextPump::ReplaceLiteral { from, to } => Self::Replace {
                from: from.into_bytes(),
                to: to.into_bytes(),
                buf: Vec::new(),
            },
        }
    }

    fn push(&mut self, data: &[u8], writer: &SharedOutput) -> DiagnosticResult<()> {
        match self {
            Self::Case { upper, carry } => Self::push_case(*upper, carry, data, writer),
            Self::Trim {
                leading,
                carry,
                held,
            } => Self::push_trim(leading, carry, held, data, writer),
            Self::Prefix {
                prefix,
                buf,
                decided,
            } => Self::push_prefix(prefix, buf, decided, data, writer),
            Self::Suffix { suffix, window } => Self::push_suffix(suffix, window, data, writer),
            Self::Replace { from, to, buf } => Self::push_replace(from, to, buf, data, writer),
        }
    }

    fn flush(&mut self, writer: &SharedOutput) -> DiagnosticResult<()> {
        match self {
            Self::Case { upper, carry } => {
                let text =
                    std::str::from_utf8(carry).map_err(|_| args_diag::std_pump_not_utf8())?;
                let mapped = if *upper {
                    text.to_uppercase()
                } else {
                    text.to_lowercase()
                };
                Self::write(writer, mapped.as_bytes())
            }
            Self::Trim {
                leading,
                carry,
                held,
            } => {
                if !*leading {
                    return Ok(());
                }
                // Trailing whitespace stays held: drop the spill
                // without draining, then emit the decoded tail minus
                // its own trailing run.
                let _ = held;
                let text =
                    std::str::from_utf8(carry).map_err(|_| args_diag::std_pump_not_utf8())?;
                let head = text.trim_end_matches(char::is_whitespace);
                Self::write(writer, head.as_bytes())
            }
            Self::Prefix { buf, decided, .. } => {
                if *decided {
                    return Ok(());
                }
                *decided = true;
                let rest = std::mem::take(buf);
                Self::write(writer, &rest)
            }
            Self::Suffix { suffix, window } => {
                let rest = std::mem::take(window);
                if !suffix.is_empty() && rest.as_slice() == suffix.as_slice() {
                    return Ok(());
                }
                Self::write(writer, &rest)
            }
            Self::Replace { from, to, buf } => {
                let (out, consumed) = Self::replace_scan(from, to, buf, buf.len());
                buf.drain(..consumed);
                Self::write(writer, &out)
            }
        }
    }

    /// Write one output segment, skipping empties so the pipe never
    /// observes a zero-length write. A broken downstream read end
    /// carries the keyed `std_pump_downstream_closed` stop signal
    /// instead of a failure, so the pump exits cleanly without
    /// tripping cancellation.
    fn write(writer: &SharedOutput, bytes: &[u8]) -> DiagnosticResult<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        writer
            .lock()
            .map_err(|_| args_diag::std_pump_writer_lock_poisoned())?
            .write_all(bytes)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::BrokenPipe {
                    args_diag::std_pump_downstream_closed()
                } else {
                    args_diag::std_pump_write_failed(&e)
                }
            })?;
        Ok(())
    }

    /// Drain a spill hold-back into the output (spill failures past the
    /// backlog cap end the stream through the caller).
    fn drain_into(held: &SpillBuffer, writer: &SharedOutput) -> DiagnosticResult<()> {
        let bytes = held
            .drain_bytes()
            .map_err(|e| args_diag::std_pump_spill_drain_failed(&e))?;
        Self::write(writer, &bytes)
    }

    /// Split staged bytes into a char-boundary valid head plus an
    /// incomplete tail to carry, so multibyte characters split across
    /// pipe chunks never misdecode.
    fn head_tail(staged: &[u8]) -> (&[u8], &[u8]) {
        let hold = trailing_incomplete_len(staged);
        staged.split_at(staged.len() - hold)
    }

    fn push_case(
        upper: bool,
        carry: &mut Vec<u8>,
        data: &[u8],
        writer: &SharedOutput,
    ) -> DiagnosticResult<()> {
        let mut staged = std::mem::take(carry);
        staged.extend_from_slice(data);
        let (head, tail) = Self::head_tail(&staged);
        let text = std::str::from_utf8(head).map_err(|_| args_diag::std_pump_not_utf8())?;
        let mapped = if upper {
            text.to_uppercase()
        } else {
            text.to_lowercase()
        };
        Self::write(writer, mapped.as_bytes())?;
        *carry = tail.to_vec();
        Ok(())
    }

    fn push_trim(
        leading: &mut bool,
        carry: &mut Vec<u8>,
        held: &SpillBuffer,
        data: &[u8],
        writer: &SharedOutput,
    ) -> DiagnosticResult<()> {
        let mut staged = std::mem::take(carry);
        staged.extend_from_slice(data);
        let (head, tail) = Self::head_tail(&staged);
        let mut text = std::str::from_utf8(head).map_err(|_| args_diag::std_pump_not_utf8())?;
        if !*leading {
            text = text.trim_start_matches(char::is_whitespace);
            if text.is_empty() {
                *carry = tail.to_vec();
                return Ok(());
            }
            *leading = true;
        }
        let content = text.trim_end_matches(char::is_whitespace);
        let ws = &text[content.len()..];
        if !content.is_empty() {
            Self::drain_into(held, writer)?;
            Self::write(writer, content.as_bytes())?;
        }
        held.push_bytes(ws.as_bytes())
            .map_err(|e| args_diag::std_pump_spill_failed(&e))?;
        *carry = tail.to_vec();
        Ok(())
    }

    fn push_prefix(
        prefix: &[u8],
        buf: &mut Vec<u8>,
        decided: &mut bool,
        data: &[u8],
        writer: &SharedOutput,
    ) -> DiagnosticResult<()> {
        if *decided {
            return Self::write(writer, data);
        }
        buf.extend_from_slice(data);
        if buf.len() < prefix.len() {
            return Ok(());
        }
        *decided = true;
        let taken = std::mem::take(buf);
        match taken.strip_prefix(prefix) {
            Some(rest) => Self::write(writer, rest),
            None => Self::write(writer, &taken),
        }
    }

    fn push_suffix(
        suffix: &[u8],
        window: &mut Vec<u8>,
        data: &[u8],
        writer: &SharedOutput,
    ) -> DiagnosticResult<()> {
        if suffix.is_empty() {
            return Self::write(writer, data);
        }
        window.extend_from_slice(data);
        if window.len() > suffix.len() {
            let emit = window.len() - suffix.len();
            Self::write(writer, &window[..emit])?;
            window.drain(..emit);
        }
        Ok(())
    }

    fn push_replace(
        from: &[u8],
        to: &[u8],
        buf: &mut Vec<u8>,
        data: &[u8],
        writer: &SharedOutput,
    ) -> DiagnosticResult<()> {
        buf.extend_from_slice(data);
        let retain = (from.len() - 1).min(buf.len());
        let emit_until = buf.len() - retain;
        let (out, consumed) = Self::replace_scan(from, to, buf, emit_until);
        buf.drain(..consumed);
        Self::write(writer, &out)
    }

    /// Scan `buf[..limit]` for non-overlapping literal matches,
    /// returning the rewritten bytes plus the consumed length. Matches
    /// crossing `limit` stay buffered: their visible part is a needle
    /// prefix that future bytes may complete.
    fn replace_scan(from: &[u8], to: &[u8], buf: &[u8], limit: usize) -> (Vec<u8>, usize) {
        let mut out = Vec::with_capacity(limit);
        let mut i = 0;
        while i < limit {
            if buf[i..].starts_with(from) {
                out.extend_from_slice(to);
                i += from.len();
            } else {
                out.push(buf[i]);
                i += 1;
            }
        }
        (out, i)
    }
}

/// Length of a possibly-incomplete UTF-8 sequence at the end of `buf`:
/// a lead byte plus fewer continuations than it needs. Complete tails
/// validate immediately (return 0); anything strictly invalid is left
/// for `from_utf8` to reject rather than hidden in the hold-back.
fn trailing_incomplete_len(buf: &[u8]) -> usize {
    for n in 1..=3 {
        if n > buf.len() {
            break;
        }
        let b = buf[buf.len() - n];
        if b < 0x80 {
            break;
        }
        if b >= 0xC0 {
            // 0xF5-0xFF never leads a valid sequence: fail now
            // instead of holding bytes no future read can redeem.
            if b > 0xF4 {
                break;
            }
            let need = if b < 0xE0 {
                2
            } else if b < 0xF0 {
                3
            } else {
                4
            };
            if n < need {
                return n;
            }
            break;
        }
    }
    0
}

/// Eager pipe read for ops whose framing needs the whole content at
/// once (regex replacement: matches span chunks). Stages through the
/// spill substrate (memory then disk, failing closed past its backlog
/// cap) instead of one heap buffer, with incremental UTF-8 validation
/// per chunk so a bad lead byte fails on arrival.
pub(crate) fn read_pipe_eager<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    func: &str,
    value: &Value,
) -> DiagnosticResult<String> {
    if value.as_pipe_handle().is_none() {
        return Err(args_diag::coerce_type_mismatch(
            &format!("{func} text position"),
            &oxdock_parser::union_tag!(String, Pipe),
            value,
        ));
    }
    let reader = cx
        .pipe_reader(value)
        .map_err(|err| args_diag::std_pipe_read_failed(func, &err))?;
    let spill = SpillBuffer::new();
    let mut carry = Vec::new();
    let mut chunk = [0u8; super::io::CHUNK_SIZE];
    loop {
        let n = reader.lock().map(|mut guard| guard.read(&mut chunk));
        let n = n
            .map_err(|_| args_diag::std_pipe_reader_lock_poisoned(func))?
            .map_err(|err| args_diag::std_pipe_chunk_read_failed(func, &err))?;
        if n == 0 {
            break;
        }
        let mut staged = std::mem::take(&mut carry);
        staged.extend_from_slice(&chunk[..n]);
        let hold = trailing_incomplete_len(&staged);
        let valid_len = staged.len() - hold;
        std::str::from_utf8(&staged[..valid_len])
            .map_err(|_| args_diag::std_pipe_input_not_utf8(func))?;
        spill
            .push_bytes(&staged[..valid_len])
            .map_err(|err| args_diag::std_pipe_spill_failed(func, &err))?;
        carry = staged[valid_len..].to_vec();
    }
    spill
        .push_bytes(&carry)
        .map_err(|err| args_diag::std_pipe_spill_failed(func, &err))?;
    spill
        .drain_string_strict()
        .map_err(|_| args_diag::std_pipe_input_not_utf8(func))
}

/// Completed pipe for eager pipe-out: mints a task-owned handle, writes
/// the bytes, and closes by dropping the writer, so readers drain the
/// content then observe EOF exactly like a finished pump.
pub(crate) fn write_completed_pipe<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    func: &str,
    text: String,
) -> DiagnosticResult<Value> {
    let pipe = cx.new_pipe();
    let writer = cx
        .pipe_writer(&pipe)
        .map_err(|err| args_diag::std_pipe_create_failed(func, &err))?;
    {
        let mut guard = writer
            .lock()
            .map_err(|_| args_diag::std_pipe_writer_lock_poisoned(func))?;
        guard
            .write_all(text.as_bytes())
            .map_err(|err| args_diag::std_pipe_write_failed(func, &err))?;
        guard
            .flush()
            .map_err(|err| args_diag::std_pipe_write_failed(func, &err))?;
    }
    Ok(pipe)
}

/// Lift a string list into a `LIST<STRING>` word.
pub(crate) fn text_list_value(items: Vec<String>) -> Value {
    Value::list(items.into_iter().map(Value::string).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pop_stack_underflow_returns_error() {
        let mut stack: Vec<Value> = Vec::new();
        assert!(
            pop_stack(&mut stack).is_err(),
            "empty pop must error, not panic"
        );
        stack.push(Value::int(1));
        assert_eq!(pop_stack(&mut stack).unwrap(), Value::int(1));
        assert!(pop_stack(&mut stack).is_err());
    }

    #[test]
    fn type_of_names_words_for_branching() {
        use oxdock_parser::{
            BOOL_TYPE_NAME, DURATION_TYPE_NAME, FLOAT_TYPE_NAME, HANDLE_TYPE_NAME, INT_TYPE_NAME,
            LIST_TYPE_NAME, MAP_TYPE_NAME, NULL_TYPE_NAME, PATH_TYPE_NAME, PERMIT_TYPE_NAME,
            PIPE_TYPE_NAME, SEMAPHORE_TYPE_NAME, STRING_TYPE_NAME,
        };
        use std::collections::BTreeMap;
        // Table-driven over the startup registry itself: a new word
        // without a sampler below fails here naming the word, so the
        // table can never silently shrink behind a hand list.
        fn sample(name: &str) -> Option<Value> {
            match name {
                INT_TYPE_NAME => Some(Value::int(1)),
                FLOAT_TYPE_NAME => Some(Value::float(1.5)),
                STRING_TYPE_NAME => Some(Value::string("x".to_string())),
                BOOL_TYPE_NAME => Some(Value::bool(true)),
                NULL_TYPE_NAME => Some(Value::null()),
                LIST_TYPE_NAME => Some(Value::list(vec![])),
                MAP_TYPE_NAME => Some(Value::map(BTreeMap::new())),
                PATH_TYPE_NAME => Some(path_value("x")),
                DURATION_TYPE_NAME => Some(Value::duration(std::time::Duration::from_secs(1))),
                PIPE_TYPE_NAME => Some(Value::pipe_fresh()),
                HANDLE_TYPE_NAME => Some(Value::handle(1)),
                SEMAPHORE_TYPE_NAME => Some(Value::semaphore(1)),
                PERMIT_TYPE_NAME => {
                    let sem = Value::semaphore(1);
                    let backend = sem.as_semaphore().expect("semaphore backend");
                    Some(Value::permit(&backend))
                }
                _ => None,
            }
        }
        for (name, _) in oxdock_parser::startup_descriptors() {
            let value =
                sample(name).unwrap_or_else(|| panic!("no sampler for startup word {name}"));
            let word = type_of_from_value(value).expect("type_of runs");
            assert_eq!(word.as_str(), Some(name), "TYPE_OF must name {name}");
        }
    }

    #[test]
    fn map_set_inserts_and_rejects_duplicates() {
        use std::collections::BTreeMap;
        let empty = Value::map(BTreeMap::new());
        let one = map_set_from_value(empty, "a".to_string(), Value::string("x".to_string()))
            .expect("insert");
        assert_eq!(
            one.as_map().expect("map").get("a").expect("key").as_str(),
            Some("x")
        );
        assert!(map_set_from_value(one, "a".to_string(), Value::string("y".to_string())).is_err());
        assert!(
            map_set_from_value(
                Value::string("nope".to_string()),
                "a".to_string(),
                Value::int(1)
            )
            .is_err()
        );
    }

    #[test]
    fn has_key_reports_presence() {
        use std::collections::BTreeMap;
        let mut entries = BTreeMap::new();
        entries.insert("name".to_string(), Value::string("mary".to_string()));
        let mary = Value::map(entries);
        assert_eq!(
            has_key_from_value(mary.clone(), "name")
                .expect("has")
                .as_bool(),
            Some(true)
        );
        assert_eq!(
            has_key_from_value(mary, "globs").expect("has").as_bool(),
            Some(false)
        );
        assert!(has_key_from_value(Value::int(1), "name").is_err());
    }

    #[test]
    fn map_get_walks_present_paths_and_defaults_absent_segments() {
        fn map(entries: Vec<(&str, Value)>) -> Value {
            Value::map(
                entries
                    .into_iter()
                    .map(|(key, value)| (key.to_string(), value))
                    .collect::<BTreeMap<_, _>>(),
            )
        }
        fn root_map(entries: Vec<(&str, Value)>) -> BTreeMap<String, Value> {
            entries
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect()
        }
        fn path_key(segments: &[&str]) -> Value {
            Value::list(
                segments
                    .iter()
                    .map(|segment| Value::string(segment.to_string()))
                    .collect(),
            )
        }
        let manifest = root_map(vec![(
            "workspace",
            map(vec![(
                "metadata",
                map(vec![(
                    "release",
                    map(vec![(
                        "github",
                        map(vec![(
                            "installer_variant",
                            Value::string("oxdock".to_string()),
                        )]),
                    )]),
                )]),
            )]),
        )]);
        let default = Value::string("fallback".to_string());
        // Present leaves return verbatim at depth 1 and beyond: a
        // bare STRING key and a one-element LIST key agree.
        assert!(
            map_get_from_value(
                &manifest,
                &Value::string("workspace".to_string()),
                default.clone()
            )
            .expect("depth 1 string")
            .as_map()
            .expect("map")
            .contains_key("metadata")
        );
        assert!(
            map_get_from_value(&manifest, &path_key(&["workspace"]), default.clone())
                .expect("depth 1 list")
                .as_map()
                .expect("map")
                .contains_key("metadata")
        );
        assert_eq!(
            map_get_from_value(
                &manifest,
                &path_key(&[
                    "workspace",
                    "metadata",
                    "release",
                    "github",
                    "installer_variant",
                ]),
                default.clone(),
            )
            .expect("deep leaf")
            .as_str(),
            Some("oxdock")
        );
        // Absent segments at the first, middle, and last level return
        // the default.
        for path in [
            vec!["nope"],
            vec!["workspace", "nope"],
            vec!["workspace", "metadata", "release", "github", "nope"],
        ] {
            assert_eq!(
                map_get_from_value(&manifest, &path_key(&path), default.clone())
                    .expect("absent returns default")
                    .as_str(),
                Some("fallback"),
                "path {path:?} defaults"
            );
        }
        // An absent STRING key returns the default too.
        assert_eq!(
            map_get_from_value(
                &manifest,
                &Value::string("nope".to_string()),
                default.clone()
            )
            .expect("absent string")
            .as_str(),
            Some("fallback")
        );
        // An empty path returns the input itself.
        assert_eq!(
            map_get_from_value(&manifest, &Value::list(vec![]), default).expect("empty path"),
            Value::map(manifest.clone())
        );
    }

    #[test]
    fn map_get_rejects_non_map_intermediates_but_returns_non_map_leaves() {
        use std::collections::BTreeMap;
        let mut inner = BTreeMap::new();
        inner.insert("metadata".to_string(), Value::string("nope".to_string()));
        let mut root = BTreeMap::new();
        root.insert("workspace".to_string(), Value::map(inner));
        // A non-MAP leaf at the final segment returns verbatim: only
        // intermediates must be maps.
        assert_eq!(
            map_get_from_value(
                &root,
                &Value::list(vec![
                    Value::string("workspace".to_string()),
                    Value::string("metadata".to_string()),
                ]),
                Value::string("fallback".to_string()),
            )
            .expect("leaf returns verbatim")
            .as_str(),
            Some("nope")
        );
        // A non-MAP intermediate fails naming the consumed prefix.
        let err = map_get_from_value(
            &root,
            &Value::list(vec![
                Value::string("workspace".to_string()),
                Value::string("metadata".to_string()),
                Value::string("release".to_string()),
            ]),
            Value::string("fallback".to_string()),
        )
        .expect_err("non-map intermediate must fail");
        assert_eq!(
            err.key(),
            args_diag::KEY_DSL_STD_MAP_GET_NON_MAP_INTERMEDIATE
        );
        assert_eq!(
            err.message(),
            "MAP_GET path 'workspace.metadata' is STRING, not MAP"
        );
    }

    #[test]
    fn parse_text_matches_file_load_shapes() {
        let json = parse_json_from_value(Value::string("{\"a\": 1}".to_string())).expect("parse");
        assert_eq!(
            json.as_map().expect("map").get("a").expect("key").as_i64(),
            Some(1)
        );
        let toml = parse_toml_from_value(Value::string("a = 2\n".to_string())).expect("parse");
        assert_eq!(
            toml.as_map().expect("map").get("a").expect("key").as_i64(),
            Some(2)
        );
        // Any-shape inputs stay any-shape: arrays parse to LIST, which is
        // why PARSE_JSON returns ANY instead of MAP.
        let list = parse_json_from_value(Value::string("[1, 2]".to_string())).expect("parse");
        assert_eq!(list.as_list().expect("list").len(), 2);
        assert!(parse_json_from_value(Value::string("{bad".to_string())).is_err());
        assert!(parse_toml_from_value(Value::string("a = ".to_string())).is_err());
        assert!(parse_json_from_value(Value::int(1)).is_err());
        assert!(parse_toml_from_value(Value::bool(true)).is_err());
    }

    #[test]
    fn json_comments_strip_outside_strings_only() {
        // Line and block notes vanish; `//` inside a string stays data.
        let stripped = strip_json_comments("{\"u\": \"http://x/y\"} // note\n");
        assert!(stripped.contains("http://x/y"), "string kept: {stripped}");
        let doc = load_json_value(
            "{\n// leading note\n\"a\": 1, /* mid note */ \"u\": \"http://x/y\"\n}\n",
        )
        .expect("commented json parses");
        let map = doc.as_map().expect("map");
        assert_eq!(map.get("a").expect("key").as_i64(), Some(1));
        assert_eq!(map.get("u").expect("key").as_str(), Some("http://x/y"));
        assert!(load_json_value("{\"a\": 1} // trailing note").is_ok());
        assert!(load_json_value("{\"a\": 1, /* unterminated").is_err());
    }

    #[test]
    fn json_comment_stripping_preserves_error_columns() {
        // Every consumed comment byte becomes one space (newlines kept),
        // so `serde_json` line/column offsets still name the original site.
        let src = "{\"a\": 1 /* note */, bad}";
        let stripped = strip_json_comments(src);
        assert_eq!(stripped.len(), src.len(), "columns hold: {stripped:?}");
        let err = load_json_value(src).expect_err("bad key must fail");
        assert!(
            format!("{err:#}").contains("line 1 column 21"),
            "error names the original column: {err:#}"
        );
        let lined = "{\n  \"a\": 1,\n  // note\n  bad\n}";
        let lined_stripped = strip_json_comments(lined);
        assert_eq!(lined_stripped.len(), lined.len());
        let err = load_json_value(lined).expect_err("bad key must fail");
        assert!(
            format!("{err:#}").contains("line 4 column 3"),
            "error names the original line: {err:#}"
        );
    }

    #[test]
    fn merge_maps_layers_in_order() {
        use std::collections::BTreeMap;
        let mut base_entries = BTreeMap::new();
        base_entries.insert("a".to_string(), Value::string("1".to_string()));
        let mut overlay_entries = BTreeMap::new();
        overlay_entries.insert("b".to_string(), Value::string("2".to_string()));
        overlay_entries.insert("c".to_string(), Value::int(3));
        let merged = merge_maps_from_value(
            Value::list(vec![Value::map(base_entries), Value::map(overlay_entries)]),
            "overwrite".to_string(),
        )
        .expect("merge")
        .as_map()
        .expect("map")
        .clone();
        assert_eq!(merged.get("a").expect("a").as_str(), Some("1"));
        assert_eq!(merged.get("c").expect("c").as_i64(), Some(3));
    }

    #[test]
    fn merge_maps_fail_on_duplicate_names_the_key() {
        use std::collections::BTreeMap;
        let mut first_entries = BTreeMap::new();
        first_entries.insert("name".to_string(), Value::string("base".to_string()));
        let mut second_entries = BTreeMap::new();
        second_entries.insert("name".to_string(), Value::string("overlay".to_string()));
        let err = merge_maps_from_value(
            Value::list(vec![Value::map(first_entries), Value::map(second_entries)]),
            "fail_on_duplicate".to_string(),
        )
        .expect_err("duplicate must fail");
        assert!(
            format!("{err:#}").contains("name"),
            "error names the key: {err:#}"
        );
    }

    #[test]
    fn merge_maps_rejects_bad_shapes() {
        assert!(
            merge_maps_from_value(Value::string("nope".to_string()), "overwrite".to_string())
                .is_err(),
            "non LIST fails",
        );
        for (element, word) in [
            (Value::int(1), "INT"),
            (Value::string("nope".to_string()), "STRING"),
            (Value::list(vec![Value::int(1)]), "LIST"),
            (Value::bool(true), "BOOL"),
        ] {
            let err = merge_maps_from_value(Value::list(vec![element]), "overwrite".to_string())
                .expect_err("non MAP element must fail");
            let text = format!("{err:#}");
            assert!(
                text.contains("element 0") && text.contains(word),
                "error names position and offending shape: {text}"
            );
        }
    }

    #[test]
    fn rand_draws_stay_in_unit_interval() {
        for _ in 0..1000 {
            let draw = rand_float_from_value(None)
                .expect("draw")
                .as_f64()
                .expect("float");
            assert!((0.0..1.0).contains(&draw), "draw out of [0, 1): {draw}");
        }
    }

    #[test]
    fn rand_seed_is_deterministic() {
        let first = rand_float_from_value(Some(7))
            .expect("seeded")
            .as_f64()
            .expect("float");
        let second = rand_float_from_value(Some(7))
            .expect("seeded")
            .as_f64()
            .expect("float");
        assert_eq!(first, second, "same seed draws the same value");
        assert!(
            (0.0..1.0).contains(&first),
            "seeded draw out of [0, 1): {first}"
        );
    }

    #[test]
    fn base64_round_trips_standard_alphabet() {
        let encoded = base64_encode_from_value(Value::string("hello".to_string()))
            .expect("encode")
            .as_str()
            .expect("string")
            .to_string();
        assert_eq!(encoded, "aGVsbG8=");
        let decoded = base64_decode_from_value(Value::string(encoded))
            .expect("decode")
            .as_str()
            .expect("string")
            .to_string();
        assert_eq!(decoded, "hello");
        assert!(base64_decode_from_value(Value::string("!!!".to_string())).is_err());
        assert!(base64_encode_from_value(Value::int(1)).is_err());
        assert!(base64_decode_from_value(Value::int(1)).is_err());
    }

    #[test]
    fn to_json_sorts_keys() {
        use std::collections::BTreeMap;
        let mut entries = BTreeMap::new();
        entries.insert("b".to_string(), Value::int(2));
        entries.insert(
            "a".to_string(),
            Value::list(vec![Value::string("x".to_string()), Value::bool(true)]),
        );
        let encoded = to_json_from_value(Value::map(entries), false)
            .expect("encode")
            .as_str()
            .expect("string")
            .to_string();
        assert_eq!(encoded, "{\"a\":[\"x\",true],\"b\":2}");
        assert_eq!(
            to_json_from_value(Value::handle(1), false)
                .expect("handles project")
                .as_str()
                .expect("string"),
            "{\"task_id\":1}"
        );
    }

    #[test]
    fn value_to_json_string_omits_trailing_newline() {
        use std::collections::BTreeMap;
        let mut entries = BTreeMap::new();
        entries.insert("b".to_string(), Value::int(2));
        entries.insert("a".to_string(), Value::bool(true));
        let compact =
            value_to_json_string(&Value::map(entries.clone()), false).expect("encode compact");
        assert_eq!(compact, "{\"a\":true,\"b\":2}");
        assert!(
            !compact.ends_with('\n'),
            "compact form adds no trailing newline"
        );
        let pretty = value_to_json_string(&Value::map(entries), true).expect("encode pretty");
        assert_eq!(
            pretty,
            indoc::indoc! {r#"
                {
                  "a": true,
                  "b": 2
                }"#}
        );
        assert!(
            !pretty.ends_with('\n'),
            "pretty form adds no trailing newline"
        );
        for pretty_flag in [false, true] {
            let scalar = value_to_json_string(&Value::int(1), pretty_flag).expect("encode scalar");
            assert_eq!(scalar, "1");
            assert!(
                !scalar.ends_with('\n'),
                "scalar form adds no trailing newline"
            );
        }
    }

    #[test]
    fn to_json_pretty_indents_sorted_keys() {
        use std::collections::BTreeMap;
        let encode = |v: Value| -> String {
            to_json_from_value(v, true)
                .expect("encode")
                .as_str()
                .expect("string")
                .to_string()
        };
        let mut entries = BTreeMap::new();
        entries.insert("b".to_string(), Value::int(2));
        entries.insert(
            "a".to_string(),
            Value::list(vec![Value::string("x".to_string()), Value::bool(true)]),
        );
        assert_eq!(
            encode(Value::map(entries)),
            indoc::indoc! {r#"
                {
                  "a": [
                    "x",
                    true
                  ],
                  "b": 2
                }"#},
            "pretty MAP keeps sorted keys under two-space indent"
        );
        assert_eq!(
            encode(Value::map(BTreeMap::new())),
            "{}",
            "empty MAP stays on one line"
        );
        assert_eq!(
            encode(Value::list(Vec::new())),
            "[]",
            "empty LIST stays on one line"
        );
        assert_eq!(
            encode(Value::int(1)),
            "1",
            "pretty scalar matches compact scalar"
        );
        assert_eq!(
            encode(Value::string("x".to_string())),
            "\"x\"",
            "pretty STRING matches compact STRING"
        );
        assert_eq!(
            encode(Value::handle(1)),
            indoc::indoc! {r#"
                {
                  "task_id": 1
                }"#},
            "handle projection indents like any MAP"
        );
        assert!(
            to_json_from_value(Value::duration(std::time::Duration::from_secs(1)), true).is_err(),
            "DURATION still refuses in pretty mode"
        );
    }

    #[test]
    fn to_json_pretty_flag_rejects_non_bool_without_panicking() {
        use std::collections::BTreeMap;
        let flag = |value: Option<Value>| -> DiagnosticResult<bool> {
            let mut options = BTreeMap::new();
            if let Some(value) = value {
                options.insert("pretty".to_string(), value);
            }
            to_json_pretty_flag(&options)
        };
        assert!(!flag(None).expect("missing reads compact"));
        assert!(flag(Some(Value::bool(true))).expect("true reads pretty"));
        assert!(!flag(Some(Value::bool(false))).expect("false reads compact"));
        for value in [
            Value::null(),
            Value::string("yes".to_string()),
            Value::int(1),
        ] {
            let err = flag(Some(value)).expect_err("non-BOOL pretty must fail closed");
            let text = format!("{err:#}");
            assert!(
                text.contains("option 'pretty'") && text.contains("expected BOOL"),
                "names the option and shape: {text}"
            );
        }
    }

    #[test]
    fn to_json_encodes_paths_as_stored_text() {
        use std::collections::BTreeMap;
        let encode = |v: Value| -> String {
            to_json_from_value(v, false)
                .expect("encode")
                .as_str()
                .expect("string")
                .to_string()
        };
        assert_eq!(
            encode(path_value("some-dir/sub")),
            "\"some-dir/sub\"",
            "top level PATH encodes as its stored text"
        );
        let mut entries = BTreeMap::new();
        entries.insert("out".to_string(), path_value("some-dir/sub"));
        assert_eq!(
            encode(Value::map(entries)),
            "{\"out\":\"some-dir/sub\"}",
            "nested PATH in a MAP encodes as stored text"
        );
        assert_eq!(
            encode(Value::list(vec![path_value("some-dir/sub")])),
            "[\"some-dir/sub\"]",
            "nested PATH in a LIST encodes as stored text"
        );
        assert!(
            to_json_from_value(Value::duration(std::time::Duration::from_secs(1)), false).is_err(),
            "DURATION still refuses: no defined JSON projection"
        );
        assert_eq!(
            to_json_from_value(
                Value::map({
                    let mut entries = BTreeMap::new();
                    entries.insert("out".to_string(), path_value("some-dir/sub"));
                    entries
                }),
                true
            )
            .expect("encode pretty")
            .as_str()
            .expect("string"),
            indoc::indoc! {r#"
                {
                  "out": "some-dir/sub"
                }"#},
            "nested PATH in a pretty MAP encodes as stored text"
        );
    }

    #[test]
    fn pe_imported_dlls_reads_import_directory_only() {
        fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
            bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }
        fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        // Minimal PE image: one section whose import
        // directory names `import_dll`, with `embedded` bytes
        // sitting in the same section unreferenced.
        fn synthetic_pe(import_dll: &str, embedded: &str) -> Vec<u8> {
            synthetic_pe_impl(import_dll, embedded, false)
        }
        fn synthetic_pe_impl(import_dll: &str, embedded: &str, pe32: bool) -> Vec<u8> {
            const SECTION_RVA: u32 = 0x1000;
            const SECTION_RAW: usize = 0x200;
            let size_of_optional: u16 = if pe32 { 224 } else { 240 };
            let directory_offset: usize = if pe32 { 96 } else { 112 };
            let mut bytes = vec![0u8; 0x400];
            bytes[0] = b'M';
            bytes[1] = b'Z';
            put_u32(&mut bytes, 60, 64);
            bytes[64..68].copy_from_slice(b"PE\0\0");
            let coff = 68;
            put_u16(&mut bytes, coff + 2, 1);
            put_u16(&mut bytes, coff + 16, size_of_optional);
            let optional = coff + 20;
            put_u16(&mut bytes, optional, if pe32 { 0x10B } else { 0x20B });
            put_u32(&mut bytes, optional + directory_offset - 4, 16);
            put_u32(&mut bytes, optional + directory_offset + 8, SECTION_RVA);
            put_u32(&mut bytes, optional + directory_offset + 12, 40);
            let section = optional + usize::from(size_of_optional);
            bytes[section..section + 8].copy_from_slice(b".idata\0\0");
            put_u32(&mut bytes, section + 8, 0x200);
            put_u32(&mut bytes, section + 12, SECTION_RVA);
            put_u32(&mut bytes, section + 16, 0x200);
            put_u32(&mut bytes, section + 20, SECTION_RAW as u32);
            let name_offset = SECTION_RAW + 40;
            let name_rva = SECTION_RVA + (name_offset - SECTION_RAW) as u32;
            put_u32(&mut bytes, SECTION_RAW + 12, name_rva);
            put_u32(&mut bytes, SECTION_RAW + 16, name_rva);
            bytes[name_offset..name_offset + import_dll.len()]
                .copy_from_slice(import_dll.as_bytes());
            let embedded_offset = name_offset + import_dll.len() + 16;
            bytes[embedded_offset..embedded_offset + embedded.len()]
                .copy_from_slice(embedded.as_bytes());
            bytes
        }

        // Only the imported name counts: the embedded
        // VCRUNTIME140.dll string is never reported.
        assert_eq!(
            pe_imported_dlls(&synthetic_pe("KERNEL32.dll", "VCRUNTIME140.dll")).expect("parse"),
            vec!["KERNEL32.dll".to_string()]
        );
        assert_eq!(
            pe_imported_dlls(&synthetic_pe("VCRUNTIME140_1.dll", "")).expect("parse"),
            vec!["VCRUNTIME140_1.dll".to_string()]
        );
        // Zero import RVA reads as no imports, not an error.
        let mut none = synthetic_pe("KERNEL32.dll", "");
        put_u32(&mut none, 88 + 120, 0);
        assert_eq!(
            pe_imported_dlls(&none).expect("parse"),
            Vec::<String>::new()
        );
        // Non-PE, empty, and unbacked-RVA images fail closed.
        assert!(pe_imported_dlls(b"not a PE image").is_err());
        assert!(pe_imported_dlls(&[]).is_err());
        let mut unbacked = synthetic_pe("KERNEL32.dll", "");
        put_u32(&mut unbacked, 88 + 240 + 8, 0x300);
        put_u32(&mut unbacked, 88 + 120, 0x1000 + 0x250);
        assert!(pe_imported_dlls(&unbacked).is_err());
        // PE32 (0x10B) images parse through the 96-byte
        // directory offset, preserving the imported spelling.
        assert_eq!(
            pe_imported_dlls(&synthetic_pe_impl("kernel32.dll", "", true)).expect("parse"),
            vec!["kernel32.dll".to_string()]
        );
        // A truncated section table fails closed, even on an
        // image claiming no imports.
        let mut truncated = synthetic_pe("KERNEL32.dll", "");
        put_u16(&mut truncated, 68 + 2, 20);
        assert!(pe_imported_dlls(&truncated).is_err());
        let mut truncated_none = truncated.clone();
        put_u32(&mut truncated_none, 88 + 120, 0);
        assert!(pe_imported_dlls(&truncated_none).is_err());
        // Empty and non-ASCII DLL names fail closed.
        assert!(pe_imported_dlls(&synthetic_pe("", "")).is_err());
        let mut non_ascii = synthetic_pe("KERNEL32.dll", "");
        non_ascii[0x200 + 40] = 0xFF;
        assert!(pe_imported_dlls(&non_ascii).is_err());
        // A descriptor straddling the section raw end fails
        // closed even though the following bytes would
        // complete a valid descriptor on disk.
        let mut desc_bleed = synthetic_pe("KERNEL32.dll", "");
        desc_bleed.resize(0x600, 0);
        let descriptor_bytes = desc_bleed[0x200..0x214].to_vec();
        desc_bleed[0x3F8..0x400].copy_from_slice(&descriptor_bytes[..8]);
        desc_bleed[0x400..0x40C].copy_from_slice(&descriptor_bytes[8..]);
        put_u32(&mut desc_bleed, 88 + 120, 0x1000 + 0x1F8);
        assert!(pe_imported_dlls(&desc_bleed).is_err());
        // A DLL name with no NUL inside its section fails
        // closed even though a NUL sits past the raw end.
        let mut name_bleed = synthetic_pe("KERNEL32.dll", "");
        name_bleed.resize(0x600, 0);
        name_bleed[0x3F0..0x400].copy_from_slice(b"AAAAAAAAAAAAAAAA");
        put_u32(&mut name_bleed, 0x200 + 12, 0x1000 + 0x1F0);
        assert!(pe_imported_dlls(&name_bleed).is_err());
    }

    mod pe_props {
        use crate::exec::args::pe_imported_dlls;
        use proptest::prelude::*;

        proptest! {
            #[test]
            #[cfg_attr(miri, ignore = "proptest case loops are impractical under Miri isolation")]
            fn pe_imported_dlls_never_panics_on_arbitrary_bytes(
                bytes in proptest::collection::vec(any::<u8>(), 0..1024),
            ) {
                // Arbitrary bytes may parse or fail; the only
                // contract is that the parser never panics.
                let _ = pe_imported_dlls(&bytes);
            }
        }
    }

    #[test]
    fn apply_arith_int_and_errors() {
        assert_eq!(
            apply_arith(ArithOp::Add, Value::int(2), Value::int(3)).unwrap(),
            Value::int(5)
        );
        assert!(apply_arith(ArithOp::Div, Value::int(1), Value::int(0)).is_err());
        assert_eq!(
            apply_arith(ArithOp::Mod, Value::int(2026), Value::int(4)).unwrap(),
            Value::int(2)
        );
        assert_eq!(
            apply_arith(ArithOp::Mod, Value::int(-7), Value::int(3)).unwrap(),
            Value::int(-1),
            "remainder keeps the dividend sign (truncated division)"
        );
        assert!(
            apply_arith(ArithOp::Mod, Value::int(1), Value::int(0)).is_err(),
            "modulo by zero must bail"
        );
        assert!(
            apply_arith(ArithOp::Mod, Value::int(i64::MIN), Value::int(-1)).is_err(),
            "MIN % -1 overflows and must bail"
        );
        assert!(
            apply_arith(ArithOp::Add, Value::int(i64::MAX), Value::int(1)).is_err(),
            "int overflow must bail"
        );
        // Non-numeric operands never reach computation: the binder
        // guard (and the static owner for concrete types) decides
        // admissibility, covered by the integration guard tests.
        assert!(apply_neg(Value::int(i64::MIN)).is_err());
    }

    #[test]
    fn apply_arith_float_promotion() {
        assert_eq!(
            apply_arith(ArithOp::Add, Value::int(1), Value::float(2.5)).unwrap(),
            Value::float(3.5)
        );
        assert!(apply_arith(ArithOp::Div, Value::float(1.0), Value::float(0.0)).is_err());
        // Modulo never promotes. A FLOAT operand never reaches
        // computation: the binder integer guard rejects it first
        // (covered by the integration guard tests), so there is
        // no float-remainder outcome to assert here.
    }

    #[test]
    fn apply_compare_numeric_and_fallback() {
        assert_eq!(
            apply_compare(CompareOp::Eq, &Value::int(1), &Value::float(1.0)).unwrap(),
            Value::bool(true)
        );
        assert_eq!(
            apply_compare(CompareOp::Lt, &Value::int(3), &Value::float(4.5)).unwrap(),
            Value::bool(true)
        );
        assert_eq!(
            apply_compare(
                CompareOp::Eq,
                &Value::string("a".to_string()),
                &Value::string("a".to_string())
            )
            .unwrap(),
            Value::bool(true)
        );
        // Ordering on non-numerics never reaches computation: the
        // binder guard (and the static owner for concrete types)
        // decides admissibility, covered by the integration guard
        // tests.
    }

    #[test]
    fn int_float_conversions() {
        assert_eq!(
            int_from_value(Value::string("  123\n".to_string())).unwrap(),
            Value::int(123)
        );
        assert_eq!(int_from_value(Value::float(3.0)).unwrap(), Value::int(3));
        assert!(int_from_value(Value::float(3.5)).is_err());
        assert!(int_from_value(Value::string("abc".to_string())).is_err());
        assert_eq!(int_from_value(Value::bool(true)).unwrap(), Value::int(1));
        assert_eq!(int_from_value(Value::bool(false)).unwrap(), Value::int(0));
        assert_eq!(
            float_from_value(Value::string("2.5".to_string())).unwrap(),
            Value::float(2.5)
        );
        assert_eq!(float_from_value(Value::int(3)).unwrap(), Value::float(3.0));
        for bad in ["nan", "inf", "-inf", "abc"] {
            assert!(
                float_from_value(Value::string(bad.to_string())).is_err(),
                "{bad:?} must fail"
            );
        }
    }

    #[test]
    fn coerce_value_coerces_union_members_in_order() {
        use oxdock_parser::union_tag;
        // Built by macro: no hand-written spelling to drift.
        let union = union_tag!(Int, Float);
        assert_eq!(union.name(), "INT|FLOAT");
        // Exact members pass through untouched.
        assert_eq!(
            coerce_value(Value::int(7), &union)
                .expect("int passes")
                .as_i64(),
            Some(7)
        );
        // Strict boundary: strings never parse into numeric slots.
        // The explicit `INT()` converter owns that parsing; coercion
        // names the set instead of silently re-parsing.
        let err = coerce_value(Value::string("123".to_string()), &union).expect_err("string fails");
        assert!(
            format!("{err:#}").contains("expected INT|FLOAT"),
            "names the set: {err:#}"
        );
        let mixed = union_tag!(Float, String);
        assert_eq!(
            coerce_value(Value::int(10), &mixed)
                .expect("int coerces")
                .as_f64(),
            Some(10.0)
        );
        // Total failure names the set, never a single member.
        let err = coerce_value(Value::bool(true), &union).expect_err("bool fails");
        assert!(
            format!("{err:#}").contains("expected INT|FLOAT"),
            "names the set: {err:#}"
        );
    }

    #[test]
    fn coerce_value_never_decodes_the_null_word() {
        use oxdock_parser::union_tag;
        // Coercion is boundary-blind by design: the string "null"
        // stays a string in every slot, CLI argv included. No
        // boundary rewrites a scalar string into another type.
        assert!(coerce_value(Value::string("null".to_string()), &TypeTag::Null).is_err());
        assert!(coerce_value(Value::string("banana".to_string()), &TypeTag::Null).is_err());
        let string_null = union_tag!(String, Null);
        assert_eq!(
            coerce_value(Value::string("null".to_string()), &string_null)
                .expect("text passes")
                .as_str(),
            Some("null")
        );
        let int_null = union_tag!(Int, Null);
        assert!(coerce_value(Value::string("null".to_string()), &int_null).is_err());
        assert!(coerce_value(Value::string("42".to_string()), &int_null).is_err());
        assert!(
            !coerce_value(Value::int(42), &int_null)
                .expect("int passes")
                .is_null()
        );
    }

    #[test]
    fn planned_coercions_agree_with_runtime() {
        use std::time::Duration;
        struct PlannedCase {
            actual: TypeTag,
            expected: TypeTag,
            operation: CoercionOp,
            value: Value,
        }
        // String-to-path through production coercion: no direct
        // path construction here, so the disallowed path type never
        // appears in test code.
        let path_value =
            coerce_value(Value::string("x".to_string()), &TypeTag::Path).expect("string to path");
        let cases = vec![
            PlannedCase {
                actual: TypeTag::String,
                expected: TypeTag::Bool,
                operation: CoercionOp::StringToBool,
                value: Value::string("true".to_string()),
            },
            PlannedCase {
                actual: TypeTag::String,
                expected: TypeTag::Duration,
                operation: CoercionOp::StringToDuration,
                value: Value::string("10s".to_string()),
            },
            PlannedCase {
                actual: TypeTag::String,
                expected: TypeTag::Path,
                operation: CoercionOp::StringToPath,
                value: Value::string("x".to_string()),
            },
            PlannedCase {
                actual: TypeTag::Int,
                expected: TypeTag::String,
                operation: CoercionOp::IntToString,
                value: Value::int(7),
            },
            PlannedCase {
                actual: TypeTag::Int,
                expected: TypeTag::Float,
                operation: CoercionOp::IntToFloat,
                value: Value::int(7),
            },
            PlannedCase {
                actual: TypeTag::Int,
                expected: TypeTag::Bool,
                operation: CoercionOp::IntToBool,
                value: Value::int(1),
            },
            PlannedCase {
                actual: TypeTag::Float,
                expected: TypeTag::String,
                operation: CoercionOp::FloatToString,
                value: Value::float(2.5),
            },
            PlannedCase {
                actual: TypeTag::Bool,
                expected: TypeTag::String,
                operation: CoercionOp::BoolToString,
                value: Value::bool(true),
            },
            PlannedCase {
                actual: TypeTag::Duration,
                expected: TypeTag::String,
                operation: CoercionOp::DurationToString,
                value: Value::duration(Duration::from_secs(1)),
            },
            PlannedCase {
                actual: TypeTag::Path,
                expected: TypeTag::String,
                operation: CoercionOp::PathToString,
                value: path_value,
            },
        ];
        for case in &cases {
            let planned = plan_coercion(&CoercionPlanInput {
                actual: &case.actual,
                expected: &case.expected,
            });
            assert_eq!(planned, Some(case.operation), "plan must admit the pair");
            let applied = apply_coercion(&CoercionApplyInput {
                operation: case.operation,
                value: &case.value,
                expected: &case.expected,
                context: "coercion",
            })
            .expect("planned op applies");
            let coerced = coerce_value(case.value.clone(), &case.expected).expect("runtime agrees");
            assert_eq!(applied, coerced, "apply must match coercion");
        }
        // Only the STRING/PATH pair is text-normalizing. RETURN
        // positions accept exactly these planned ops, and the
        // runtime return exit applies them (can_coerce_static runs
        // this same owner under the TextNormalizing policy).
        for (actual, expected) in [
            (TypeTag::String, TypeTag::Path),
            (TypeTag::Path, TypeTag::String),
        ] {
            let op = plan_coercion(&CoercionPlanInput {
                actual: &actual,
                expected: &expected,
            })
            .expect("text pair must plan");
            assert!(
                op.allowed_in(CoercionPolicy::TextNormalizing),
                "text pair must be text-normalizing"
            );
            assert!(
                !op.allowed_in(CoercionPolicy::IdentityOnly),
                "text pair converts, so it is not identity"
            );
        }
        let int_to_string = plan_coercion(&CoercionPlanInput {
            actual: &TypeTag::Int,
            expected: &TypeTag::String,
        })
        .expect("int to string must plan");
        assert!(
            !int_to_string.allowed_in(CoercionPolicy::TextNormalizing),
            "scalar conversions never run at RETURN"
        );
        assert!(
            int_to_string.allowed_in(CoercionPolicy::BindOrArg),
            "scalar conversions run at binds and arguments"
        );
        // Value-dependent refusals plan but fail at runtime with the
        // same mismatch key as direct coercion.
        for (value, expected) in [
            (Value::string("maybe".to_string()), TypeTag::Bool),
            (Value::string("junk".to_string()), TypeTag::Duration),
            (Value::int(2), TypeTag::Bool),
        ] {
            let err = coerce_value(value, &expected).expect_err("must refuse");
            assert_eq!(err.key(), args_diag::KEY_DSL_COERCE_TYPE_MISMATCH);
        }
        // Refused pairs plan nothing and fail with keyed diagnostics.
        let actual = TypeTag::String;
        assert!(
            plan_coercion(&CoercionPlanInput {
                actual: &actual,
                expected: &TypeTag::Int,
            })
            .is_none()
        );
        let err =
            coerce_value(Value::string("123".to_string()), &TypeTag::Int).expect_err("must refuse");
        assert_eq!(err.key(), args_diag::KEY_DSL_COERCE_TYPE_MISMATCH);
        let actual = TypeTag::Float;
        assert!(
            plan_coercion(&CoercionPlanInput {
                actual: &actual,
                expected: &TypeTag::Int,
            })
            .is_none()
        );
        let err = coerce_value(Value::float(2.5), &TypeTag::Int).expect_err("must refuse");
        assert_eq!(err.key(), args_diag::KEY_DSL_COERCE_TYPE_MISMATCH);
        let actual = TypeTag::String;
        assert!(
            plan_coercion(&CoercionPlanInput {
                actual: &actual,
                expected: &TypeTag::Pipe,
            })
            .is_none()
        );
        let err =
            coerce_value(Value::string("x".to_string()), &TypeTag::Pipe).expect_err("must refuse");
        assert_eq!(err.key(), args_diag::KEY_DSL_COERCE_STRING_TO_PIPE);
        let actual = TypeTag::Pipe;
        assert!(
            plan_coercion(&CoercionPlanInput {
                actual: &actual,
                expected: &TypeTag::String,
            })
            .is_none()
        );
        let err = coerce_value(Value::pipe_fresh(), &TypeTag::String).expect_err("must refuse");
        assert_eq!(err.key(), args_diag::KEY_DSL_COERCE_PIPE_TO_STRING);
        // Narrowing plans shape verification: valid elements pass,
        // mistyped elements fail with the shape-check key.
        let list_of_int = TypeTag::ListOf(std::sync::Arc::new(TypeTag::Int));
        let actual = TypeTag::List;
        assert_eq!(
            plan_coercion(&CoercionPlanInput {
                actual: &actual,
                expected: &list_of_int,
            }),
            Some(CoercionOp::VerifyShape)
        );
        let good = Value::list(vec![Value::int(1)]);
        let applied = apply_coercion(&CoercionApplyInput {
            operation: CoercionOp::VerifyShape,
            value: &good,
            expected: &list_of_int,
            context: "coercion",
        })
        .expect("valid elements pass");
        assert_eq!(applied, good);
        let bad = Value::list(vec![Value::bool(true)]);
        let err = apply_coercion(&CoercionApplyInput {
            operation: CoercionOp::VerifyShape,
            value: &bad,
            expected: &list_of_int,
            context: "coercion",
        })
        .expect_err("mistyped elements fail");
        assert_eq!(err.key(), args_diag::KEY_DSL_COERCE_CHECK_FAILED);
        let map_of_int = TypeTag::MapOf(std::sync::Arc::new(TypeTag::Int));
        let actual = TypeTag::Map;
        assert_eq!(
            plan_coercion(&CoercionPlanInput {
                actual: &actual,
                expected: &map_of_int,
            }),
            Some(CoercionOp::VerifyShape)
        );
        // `VOID` plans only against itself, as identity: it carries
        // no runtime value to convert, in or out, not even `ANY`.
        assert_eq!(
            plan_coercion(&CoercionPlanInput {
                actual: &TypeTag::Void,
                expected: &TypeTag::Void,
            }),
            Some(CoercionOp::Identity)
        );
        for (actual, expected) in [
            (TypeTag::Void, TypeTag::Any),
            (TypeTag::Int, TypeTag::Void),
            (TypeTag::String, TypeTag::Void),
        ] {
            assert!(
                plan_coercion(&CoercionPlanInput {
                    actual: &actual,
                    expected: &expected,
                })
                .is_none(),
                "void must never convert"
            );
        }
    }

    #[test]
    fn literal_union_narrowing_plans_shape_verification() {
        // Monotonicity: a narrower literal set is accepted where
        // `STRING` is, decided by value at runtime; disjoint or
        // empty-target sets never plan.
        let wide = TypeTag::literal_union(vec![
            "generic".to_string(),
            "oxdock".to_string(),
            String::new(),
        ]);
        let narrow = TypeTag::literal_union(vec!["generic".to_string(), "oxdock".to_string()]);
        assert_eq!(
            plan_coercion(&CoercionPlanInput {
                actual: &wide,
                expected: &narrow,
            }),
            Some(CoercionOp::VerifyShape)
        );
        // Widening stays identity; equal sets stay identity.
        assert_eq!(
            plan_coercion(&CoercionPlanInput {
                actual: &narrow,
                expected: &wide,
            }),
            Some(CoercionOp::Identity)
        );
        assert_eq!(
            plan_coercion(&CoercionPlanInput {
                actual: &wide,
                expected: &wide.clone(),
            }),
            Some(CoercionOp::Identity)
        );
        // Runtime membership decides: "" is in the wide set but
        // not the narrow one.
        let blank = Value::string(String::new());
        let err = apply_coercion(&CoercionApplyInput {
            operation: CoercionOp::VerifyShape,
            value: &blank,
            expected: &narrow,
            context: "coercion",
        })
        .expect_err("non-member of the narrow set must fail");
        assert_eq!(err.key(), args_diag::KEY_DSL_COERCE_CHECK_FAILED);
        let good = Value::string("generic".to_string());
        assert_eq!(
            apply_coercion(&CoercionApplyInput {
                operation: CoercionOp::VerifyShape,
                value: &good,
                expected: &narrow,
                context: "coercion",
            })
            .expect("member of the narrow set passes"),
            good
        );
        // Disjoint and empty-target pairs never plan statically.
        let disjoint = TypeTag::literal_union(vec!["other".to_string()]);
        assert!(
            plan_coercion(&CoercionPlanInput {
                actual: &wide,
                expected: &disjoint,
            })
            .is_none()
        );
        // Hand-built empty set (the constructor refuses one):
        // narrowing into it can never admit a value, so it never
        // plans.
        let empty: TypeTag =
            TypeTag::LiteralUnion(std::sync::Arc::from(""), std::sync::Arc::from([]));
        assert!(
            plan_coercion(&CoercionPlanInput {
                actual: &wide,
                expected: &empty,
            })
            .is_none()
        );
    }

    #[test]
    fn return_coercion_normalizes_text_and_rejects_nul_paths() {
        use std::sync::Arc;
        // PATH word leaving a STRING function becomes a STRING word.
        let path =
            coerce_value(Value::string("./x".to_string()), &TypeTag::Path).expect("string to path");
        let normalized =
            coerce_return_value(path, &TypeTag::String).expect("path result normalizes at return");
        assert_eq!(normalized.as_str(), Some("./x"));
        assert!(normalized.as_path().is_none());
        // STRING word leaving a PATH function becomes a PATH word.
        let normalized = coerce_return_value(Value::string("./y".to_string()), &TypeTag::Path)
            .expect("string result normalizes at return");
        assert!(normalized.as_str().is_none());
        assert!(normalized.as_path().is_some());
        // A union declaration preserves the active variant: no
        // conversion runs when the word already satisfies it.
        let union = TypeTag::union(vec![TypeTag::String, TypeTag::Path]);
        let kept = coerce_return_value(Value::string("./z".to_string()), &union)
            .expect("string already fits the union");
        assert_eq!(kept.as_str(), Some("./z"));
        // A NUL byte can never name a path: StringToPath refuses.
        let err = coerce_return_value(Value::string("a\0b".to_string()), &TypeTag::Path)
            .expect_err("nul path text must fail");
        assert_eq!(err.key(), args_diag::KEY_DSL_COERCE_TYPE_MISMATCH);
        // Container interiors convert nothing at any policy below
        // BindOrArg identity: LIST<PATH> never plans into
        // LIST<STRING>, while scalar text still plans.
        assert!(!crate::exec::typing::can_coerce_static(
            &TypeTag::ListOf(Arc::new(TypeTag::Path)),
            &TypeTag::ListOf(Arc::new(TypeTag::String)),
            CoercionPolicy::TextNormalizing,
        ));
        assert!(crate::exec::typing::can_coerce_static(
            &TypeTag::Path,
            &TypeTag::String,
            CoercionPolicy::TextNormalizing,
        ));
        // Expected-union arm order never changes the plan: a
        // disallowed converting arm (`StringToBool`,
        // `StringToDuration`) must not shadow the text arm, in
        // either order, statically or at the runtime exit.
        for arms in [
            vec![TypeTag::Bool, TypeTag::Path],
            vec![TypeTag::Path, TypeTag::Bool],
            vec![TypeTag::Duration, TypeTag::Path],
            vec![TypeTag::Path, TypeTag::Duration],
        ] {
            let expected = TypeTag::union(arms);
            assert!(crate::exec::typing::can_coerce_static(
                &TypeTag::String,
                &expected,
                CoercionPolicy::TextNormalizing,
            ));
            let got = coerce_return_value(Value::string("./y".to_string()), &expected)
                .expect("string result normalizes into the union text arm");
            assert_eq!(
                got.as_path().map(|p| p.to_string_lossy().into_owned()),
                Some("./y".to_string())
            );
            assert!(got.as_str().is_none());
        }
        // No text arm, no admission: the disallowed arms alone
        // never plan under TextNormalizing.
        let no_text = TypeTag::union(vec![TypeTag::Bool, TypeTag::Duration]);
        assert!(!crate::exec::typing::can_coerce_static(
            &TypeTag::String,
            &no_text,
            CoercionPolicy::TextNormalizing,
        ));
    }

    #[test]
    fn text_helpers_cover_table_ops() {
        assert_eq!(text_trim_str("  hello  "), "hello");
        assert_eq!(text_trim_prefix_str("v1.2.3", "v"), "1.2.3");
        assert_eq!(text_trim_prefix_str("1.2.3", "v"), "1.2.3");
        assert_eq!(text_trim_suffix_str("archive.tar.gz", ".gz"), "archive.tar");
        assert_eq!(text_trim_suffix_str("archive.tar", ".gz"), "archive.tar");
        assert_eq!(text_split_str("a,b,c", ","), vec!["a", "b", "c"]);
        assert_eq!(text_split_str("ab", ""), vec!["a", "b"]);
        assert_eq!(text_fields_str("  abc  def "), vec!["abc", "def"]);
        assert_eq!(
            text_lines_str("one\ntwo\nthree"),
            vec!["one", "two", "three"]
        );
        assert_eq!(
            text_lines_str("one\r\ntwo\r\nthree"),
            vec!["one", "two", "three"]
        );
        assert_eq!(
            text_lines_str("one\rtwo\rthree"),
            vec!["one", "two", "three"]
        );
        assert_eq!(text_lines_str("a\r\nb\nc\rd"), vec!["a", "b", "c", "d"]);
        assert_eq!(
            text_replace_literal_str("hello world", "world", "there", "TEXT_REPLACE")
                .expect("replace"),
            "hello there"
        );
        assert!(
            text_replace_literal_str("hello", "", "x", "TEXT_REPLACE").is_err(),
            "empty search strings must fail closed"
        );
        assert_eq!(
            text_replace_regex_str(
                "2026-10-13",
                "(\\d+)-(\\d+)-(\\d+)",
                "$3/$2/$1",
                "TEXT_REPLACE_REGEX"
            )
            .expect("regex replace"),
            "13/10/2026"
        );
        assert_eq!(trailing_incomplete_len("abc".as_bytes()), 0);
        assert_eq!(trailing_incomplete_len("é".as_bytes()), 0);
        assert_eq!(trailing_incomplete_len(&[0xC3]), 1);
        assert_eq!("héllo".chars().count(), 5);
        assert_eq!(
            text_count_str("hello world", "o", "TEXT_COUNT").expect("count"),
            2
        );
        assert_eq!(text_count_str("aaa", "aa", "TEXT_COUNT").expect("once"), 1);
        assert!(text_count_str("aaa", "", "TEXT_COUNT").is_err());
        assert_eq!(
            text_count_matches_str("test a: test\ntest b: nope", ": test", "TEXT_COUNT_MATCHES")
                .expect("count matches"),
            1
        );
        assert_eq!(
            text_count_matches_str("a\r\nb\nc", "^[ab]$", "TEXT_COUNT_MATCHES")
                .expect("universal lines"),
            2
        );
        assert_eq!(
            text_grep_str("one\ntwo\none more", "^one", false, "TEXT_GREP").expect("grep"),
            vec!["one", "one more"]
        );
        assert!(
            text_grep_str("one\ntwo", "^z", false, "TEXT_GREP")
                .expect("miss")
                .is_empty()
        );
        assert_eq!(
            text_grep_str("one\ntwo\none more", "^one", true, "TEXT_GREP").expect("invert"),
            vec!["two"]
        );
        assert!(
            text_grep_str("one\ntwo", "^", true, "TEXT_GREP")
                .expect("invert match-all")
                .is_empty()
        );
        // Compiled patterns cache by text: same pattern, same automaton.
        let first = text_compile_pattern("TEXT_MATCH", "\\d+").expect("compile");
        let second = text_compile_pattern("TEXT_MATCH", "\\d+").expect("cached");
        assert_eq!(first.as_str(), second.as_str());
        assert_eq!(
            text_lines_range_str("one\ntwo\nthree\nfour", 2, 3, "TEXT_LINES_RANGE")
                .expect("window"),
            vec!["two", "three"]
        );
        assert_eq!(
            text_lines_range_str("one\ntwo", 2, 9, "TEXT_LINES_RANGE").expect("clamp"),
            vec!["two"]
        );
        assert!(
            text_lines_range_str("one\ntwo", 9, 12, "TEXT_LINES_RANGE")
                .expect("past end")
                .is_empty()
        );
        assert!(text_lines_range_str("one", 0, 2, "TEXT_LINES_RANGE").is_err());
        assert!(text_lines_range_str("one", 3, 2, "TEXT_LINES_RANGE").is_err());
        assert_eq!(
            text_extract_str("abc123", "([a-z]+)(\\d+)", "TEXT_EXTRACT").expect("extract"),
            vec!["abc123", "abc", "123"]
        );
        assert!(
            text_extract_str("abc", "^\\d+$", "TEXT_EXTRACT")
                .expect("miss")
                .is_empty()
        );
        assert!(text_compile_pattern("TEXT_MATCH", "([").is_err());
        assert_eq!(
            text_list_value(vec!["a".to_string()])
                .as_list()
                .expect("list")
                .len(),
            1
        );
    }

    /// Drive one pump state through chunked pushes plus flush, collecting
    /// output from a spill-backed writer. Lets pump framing tests run
    /// without threads or script pipes.
    fn pump_to_string(pump: TextPump, chunks: &[&[u8]]) -> String {
        use std::sync::Arc;
        let spill = Arc::new(SpillBuffer::new());
        let writer = spill.writer();
        let mut state = TextPumpState::new(pump);
        for chunk in chunks {
            state.push(chunk, &writer).expect("pump push runs");
        }
        state.flush(&writer).expect("pump flush runs");
        let out = spill.drain_bytes().expect("spill drains");
        String::from_utf8(out).expect("pump output is UTF-8")
    }

    #[test]
    fn text_pump_streams_case_across_char_cuts() {
        // A two-byte char split across pushes still folds as one char.
        let out = pump_to_string(TextPump::ToUpper, &[&[0xC3], &[0xA9]]);
        assert_eq!(out, "É");
        let out = pump_to_string(TextPump::ToLower, &[b"HE", b"LLO"]);
        assert_eq!(out, "hello");
        // Invalid bytes end the stream at the bad chunk.
        use std::sync::Arc;
        let spill = Arc::new(SpillBuffer::new());
        let writer = spill.writer();
        let mut state = TextPumpState::new(TextPump::ToUpper);
        state.push(b"ok", &writer).expect("valid prefix writes");
        assert!(state.push(&[0xFF], &writer).is_err());
    }

    #[test]
    fn text_pump_trims_edges_streaming() {
        // Leading whitespace falls at the head, trailing at EOF, and
        // interior whitespace passes through across chunk cuts.
        let out = pump_to_string(TextPump::Trim, &[b"   hel", b"lo   ", b"   "]);
        assert_eq!(out, "hello");
        let out = pump_to_string(TextPump::Trim, &[b"  a  b  "]);
        assert_eq!(out, "a  b");
        // All-whitespace input strips to empty.
        let out = pump_to_string(TextPump::Trim, &[b"   ", b"\n\t "]);
        assert_eq!(out, "");
    }

    #[test]
    fn text_pump_prefix_decides_once_at_head() {
        // A prefix split across pushes still strips exactly once.
        let out = pump_to_string(TextPump::TrimPrefix("v".to_string()), &[b"v", b"1.2.3"]);
        assert_eq!(out, "1.2.3");
        // Absent prefixes pass through untouched, and short inputs
        // emit whole at EOF.
        let out = pump_to_string(TextPump::TrimPrefix("v".to_string()), &[b"1", b".2"]);
        assert_eq!(out, "1.2");
        // Only the head decides: later occurrences stay.
        let out = pump_to_string(TextPump::TrimPrefix("ab".to_string()), &[b"ababa"]);
        assert_eq!(out, "aba");
    }

    #[test]
    fn text_pump_suffix_holds_trailing_window() {
        // A suffix split across pushes still strips exactly once.
        let out = pump_to_string(
            TextPump::TrimSuffix(".gz".to_string()),
            &[b"archive.tar", b".g", b"z"],
        );
        assert_eq!(out, "archive.tar");
        // Near misses and short inputs pass through untouched.
        let out = pump_to_string(TextPump::TrimSuffix(".gz".to_string()), &[b"archive.tar"]);
        assert_eq!(out, "archive.tar");
        let out = pump_to_string(TextPump::TrimSuffix(".gz".to_string()), &[b"ab"]);
        assert_eq!(out, "ab");
    }

    #[test]
    fn text_pump_replace_spans_chunk_cuts() {
        // A needle split across pushes still rewrites, in order, with
        // no recursive rescan of replacement text.
        let out = pump_to_string(
            TextPump::ReplaceLiteral {
                from: "world".to_string(),
                to: "there".to_string(),
            },
            &[b"hello wo", b"rld and world"],
        );
        assert_eq!(out, "hello there and there");
        // Single-byte needles stream byte by byte.
        let out = pump_to_string(
            TextPump::ReplaceLiteral {
                from: "a".to_string(),
                to: "b".to_string(),
            },
            &[b"aaa", b"aa"],
        );
        assert_eq!(out, "bbbbb");
    }

    #[test]
    fn expand_string_invalid_key_matches_static_gate() {
        // Direct runtime coverage for the `PlaceholderKey::Invalid`
        // arm: bypasses `static_check`, so a static-gate regression
        // cannot mask a runtime drift. Both phases share one message
        // owner, pinned byte-for-byte here.
        use oxdock_fs::{MockFs, WorkspaceFs};
        let fs: Box<dyn WorkspaceFs> = Box::new(MockFs::new());
        let state: ExecState<oxdock_process::MockProcessManager> =
            crate::exec::new_state(fs, crate::exec::io::ExecIo::new()).expect("state");
        let env = std::collections::HashMap::new();
        for bad in ["{{ $LIB::LIMITS. }}", "{{ $LIB::LIMITS.bad-seg }}"] {
            let err = expand_string(bad, &env, &state).expect_err("must fail");
            assert_eq!(
                err.key(),
                crate::exec::diagnostics::KEY_EVAL_TEMPLATE_INVALID_KEY,
                "{bad}"
            );
            let rest = bad.trim_start_matches('{').trim().trim_start_matches('$');
            let rest = rest.trim_end_matches('}').trim();
            let expected = crate::exec::diagnostics::check_invalid_placeholder_key(rest);
            assert_eq!(err.to_string(), expected.to_string(), "{bad}");
        }
    }

    #[test]
    fn expand_bound_template_rides_lowered_parts() {
        // Production-reader pin for the bound seam: the pre-lowered
        // template expands snapshot-pure. The `Ok` arm proves literal
        // unescape plus a trimmed live `env:` resolve; the
        // `script_env:` arm proves isolation from the state fallback;
        // the `Err` arms pin the empty-placeholder and empty-env keys
        // directly.
        use oxdock_fs::{MockFs, WorkspaceFs};
        let fs: Box<dyn WorkspaceFs> = Box::new(MockFs::new());
        // Explicit probe entry through the production layering path:
        // under Miri isolation the host contributes nothing
        // (`host_var` resolves absent by design), so grabbing an
        // arbitrary seeded var reads empty. The `io` override wins in
        // `new_state` on every platform, keeping this hermetic.
        let mut io = crate::exec::io::ExecIo::new();
        io.insert_inherit_env("SEED_PROBE", "seed-probe-value");
        let state: ExecState<oxdock_process::MockProcessManager> =
            crate::exec::new_state(fs, io).expect("state");
        let env = std::collections::HashMap::from([("GREETING".to_string(), "hi".to_string())]);
        let bound =
            crate::exec::type_binder::lower_inline_template("a\\n{{ env: GREETING }}b\\{{c");
        let rendered = expand_bound_template(ExpandBoundTemplate {
            template: &bound,
            env: &env,
            state: &state,
        })
        .expect("bound template expands");
        assert_eq!(rendered, "a\nhib{{c");
        // The staged override rides the seed layering into `envs`,
        // so the fallback probe is hermetic on every platform.
        let probe = ("SEED_PROBE".to_string(), "seed-probe-value".to_string());
        assert_eq!(
            state.envs.get(&probe.0),
            Some(&probe.1),
            "override rides the seed layering"
        );
        let empty_map = std::collections::HashMap::new();
        let via_state =
            crate::exec::type_binder::lower_inline_template(&format!("{{{{ env:{} }}}}", probe.0));
        let rendered_state = expand_bound_template(ExpandBoundTemplate {
            template: &via_state,
            env: &empty_map,
            state: &state,
        })
        .expect("env: reads the state fallback");
        assert_eq!(rendered_state, probe.1);
        let via_script = crate::exec::type_binder::lower_inline_template(&format!(
            "{{{{ script_env:{} }}}}",
            probe.0
        ));
        let rendered_script = expand_bound_template(ExpandBoundTemplate {
            template: &via_script,
            env: &empty_map,
            state: &state,
        })
        .expect("script_env: absent reads empty");
        assert_eq!(rendered_script, "");
        let empty = crate::exec::type_binder::lower_inline_template("a\\n{{ }}");
        let err = expand_bound_template(ExpandBoundTemplate {
            template: &empty,
            env: &env,
            state: &state,
        })
        .expect_err("empty placeholder must fail");
        assert_eq!(
            err.key(),
            crate::exec::diagnostics::KEY_DSL_EVAL_TEMPLATE_EMPTY_PLACEHOLDER
        );
        for bad in ["{{ env: }}", "{{ env:   }}", "{{ script_env: }}"] {
            let lowered = crate::exec::type_binder::lower_inline_template(bad);
            let err = expand_bound_template(ExpandBoundTemplate {
                template: &lowered,
                env: &env,
                state: &state,
            })
            .expect_err("empty env name must fail");
            assert_eq!(
                err.key(),
                crate::exec::diagnostics::KEY_DSL_EVAL_TEMPLATE_EMPTY_ENV,
                "{bad}"
            );
        }
    }

    #[test]
    fn expand_bound_template_bare_call_arg_fails_with_dsl_key() {
        // Bare leaves in call args keep the inline `dsl.eval` key
        // through the shared walker (the streaming path reports its
        // own `proc.expand` key for the same shape). Fails before
        // dispatch, so no function registration is needed.
        use oxdock_fs::{MockFs, WorkspaceFs};
        let fs: Box<dyn WorkspaceFs> = Box::new(MockFs::new());
        let state: ExecState<oxdock_process::MockProcessManager> =
            crate::exec::new_state(fs, crate::exec::io::ExecIo::new()).expect("state");
        let env = std::collections::HashMap::new();
        let bound = crate::exec::type_binder::lower_inline_template("{{ M::F(bareword) }}");
        let err = expand_bound_template(ExpandBoundTemplate {
            template: &bound,
            env: &env,
            state: &state,
        })
        .expect_err("bare call arg must fail");
        assert_eq!(
            err.key(),
            crate::exec::diagnostics::KEY_DSL_EVAL_CONST_ARG_BARE_SIGIL
        );
    }
}
