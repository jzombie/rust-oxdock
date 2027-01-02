use crate::ast::{Arg, Expr, StepKind};
use crate::diagnostics as dsl_diag;
use crate::error::{ParseError, ParseErrorKind, ParseResult, SpanContext};
use crate::{
    BOOL_TYPE_NAME, DURATION_TYPE_NAME, INT_TYPE_NAME, LIST_TYPE_NAME, PATH_TYPE_NAME,
    STRING_TYPE_NAME, VAR_SIGIL_CHAR,
};
use oxdock_diagnostics::DiagnosticResult;

pub use oxdock_types::command::{
    Example, format_byte_count, format_duration, parse_byte_count, parse_duration,
    strip_digit_separators,
};

/// Metadata for a single command argument.
pub struct ArgSpec {
    pub name: &'static str,
    pub arg_type: ArgType,
    pub description: &'static str,
    pub io: IoDirection,
    pub index: usize,
    pub required: bool,
    pub fallback_stream: Option<Stream>,
}

/// Closed vocabulary for argument value types: every variant names a
/// type explicitly present in the app, so the reference table never
/// lists a type that does not exist. Shapes (`$var` targets, `KEY=value`
/// pairs) are not types: the central validator only checks value types
/// and arity, while each command's `lower` enforces its own shapes with
/// command-specific errors.
/// [`ArgType::Any`] is the single exception: it renders as `<any>`,
/// visibly a placeholder rather than a type name.
/// [`ArgType::OneOf`] renders its inline options, likewise self-describing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgType {
    String,
    Path,
    Int,
    Duration,
    /// A `$variable` that must hold a `LIST` at runtime. Non-variable
    /// expressions fail at lower time; renders linked as `LIST`.
    List,
    /// Any evaluated value (plus stream markers like `stdout` where the
    /// command accepts them). Renders unlinked as `<any>`, visibly a
    /// placeholder rather than a type name.
    Any,
    /// Inline alternation for one-off enums (e.g. `SNAPSHOT|LOCAL`).
    /// Self-describing, so it renders unlinked.
    OneOf(&'static [&'static str]),
    /// Trailing variadic repetition (e.g. `RUN`'s `string...`).
    Rest(&'static ArgType),
}

impl ArgType {
    /// Table-cell label for the argument table's Type column.
    /// Canonical value types use their descriptor names; `ANY` renders
    /// as `<any>` and inline alternations render their options, so
    /// neither reads as a standalone type. Shapes (`$var` targets,
    /// `KEY=value` pairs) are validated in each command's `lower`, and
    /// the shape requirement lives in the argument description and
    /// command syntax.
    pub fn label(&self) -> String {
        match self {
            ArgType::String => STRING_TYPE_NAME.to_string(),
            ArgType::Path => PATH_TYPE_NAME.to_string(),
            ArgType::Int => INT_TYPE_NAME.to_string(),
            ArgType::Duration => DURATION_TYPE_NAME.to_string(),
            ArgType::List => LIST_TYPE_NAME.to_string(),
            ArgType::Any => "<any>".to_string(),
            ArgType::OneOf(options) => options.join("|"),
            ArgType::Rest(inner) => format!("{}...", inner.label()),
        }
    }

    /// Anchor of the type's reference section. Only types with a value-type
    /// reference section link; `<any>` and inline alternations render
    /// unlinked.
    pub fn anchor(&self) -> Option<String> {
        match self {
            ArgType::String => Some(crate::value::type_anchor(STRING_TYPE_NAME)),
            ArgType::Path => Some(crate::value::type_anchor(PATH_TYPE_NAME)),
            ArgType::Int => Some(crate::value::type_anchor(INT_TYPE_NAME)),
            ArgType::Duration => Some(crate::value::type_anchor(DURATION_TYPE_NAME)),
            ArgType::List => Some(crate::value::type_anchor(LIST_TYPE_NAME)),
            ArgType::Any => None,
            ArgType::OneOf(_) => None,
            ArgType::Rest(inner) => inner.anchor(),
        }
    }

    /// Validate a statically-known literal against this type.
    /// Templates and variables are never passed here : see `check_arg`.
    pub fn validate_literal(&self, literal: &str) -> DiagnosticResult<()> {
        match self {
            ArgType::String | ArgType::Path | ArgType::Any => Ok(()),
            ArgType::Int => strip_digit_separators(literal)
                .parse::<i64>()
                .map(|_| ())
                .map_err(|_| dsl_diag::expected_int(literal)),
            ArgType::Duration => parse_duration(literal).map(|_| ()),
            ArgType::List => {
                if literal.starts_with(VAR_SIGIL_CHAR) {
                    Ok(())
                } else {
                    Err(dsl_diag::expected_var(literal))
                }
            }
            ArgType::OneOf(options) => {
                // Exact match only: lowercase spellings are rejected so
                // keyword arguments stay uppercase across the DSL.
                if options.contains(&literal) {
                    Ok(())
                } else {
                    Err(dsl_diag::expected_one_of(options, literal))
                }
            }
            ArgType::Rest(inner) => inner.validate_literal(literal),
        }
    }

    /// Classify one positional arg for lower-time checking.
    /// `Static` literals validate now; templates, variables (except a
    /// `$var` where `List` is required), and mixed fragments defer to the
    /// runtime resolvers, which see interpolated values.
    pub fn check_arg(&self, arg: &Arg) -> DiagnosticResult<CheckOutcome> {
        match arg {
            Arg::String(s, _) if !s.contains("{{") => {
                self.validate_literal(s)?;
                Ok(CheckOutcome::Static)
            }
            Arg::String(_, _) => Ok(CheckOutcome::Deferred),
            Arg::Parts(_) => Ok(CheckOutcome::Deferred),
            Arg::Expr(Expr::Var { .. }) => {
                if matches!(*self, ArgType::List) {
                    Ok(CheckOutcome::Static)
                } else {
                    Ok(CheckOutcome::Deferred)
                }
            }
            Arg::Expr(_) => {
                if matches!(*self, ArgType::List) {
                    Err(dsl_diag::expected_var_expression(&arg.render()))
                } else {
                    Ok(CheckOutcome::Deferred)
                }
            }
        }
    }
}

/// Lower-time checking outcome for one positional arg.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome {
    /// Validated now; nothing deferred.
    Static,
    /// Unknowable until runtime (template, variable, or fragment);
    /// runtime resolvers enforce the type on the resolved value.
    Deferred,
}

/// Validate positional args against a command's declared specs.
/// Missing required positionals, statically-known type violations, and
/// trailing positionals beyond a fixed-arity spec all fail here;
/// templates, variables, and fragments defer to the runtime resolvers.
/// A trailing `Rest` spec absorbs any number of positionals.
pub fn validate_positionals_against_meta(
    cmd_name: &str,
    specs: &[ArgSpec],
    args: &[Arg],
) -> ParseResult<()> {
    let has_rest = specs
        .last()
        .is_some_and(|s| matches!(s.arg_type, ArgType::Rest(_)));

    if !has_rest && args.len() > specs.len() {
        return Err(ParseError::from_diagnostic(
            ParseErrorKind::Validation {
                command: cmd_name.to_string(),
            },
            dsl_diag::too_many_positionals(cmd_name, specs.len(), args.len()),
            &SpanContext::line_only(0),
        ));
    }

    for spec in specs {
        if let ArgType::Rest(inner) = spec.arg_type {
            // Variadic tail: every trailing positional checks against
            // the inner type, not just the first.
            let tail = args.get(spec.index..).unwrap_or(&[]);
            if tail.is_empty() && spec.required {
                return Err(ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: cmd_name.to_string(),
                    },
                    dsl_diag::missing_argument(cmd_name, spec.name),
                    &SpanContext::line_only(0),
                ));
            }
            for arg in tail {
                check_one(cmd_name, spec, inner, arg)?;
            }
            return Ok(());
        }
        match args.get(spec.index) {
            Some(arg) => check_one(cmd_name, spec, &spec.arg_type, arg)?,
            None if spec.required => {
                return Err(ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: cmd_name.to_string(),
                    },
                    dsl_diag::missing_argument(cmd_name, spec.name),
                    &SpanContext::line_only(0),
                ));
            }
            None => {}
        }
    }
    Ok(())
}

fn check_one(cmd_name: &str, spec: &ArgSpec, arg_type: &ArgType, arg: &Arg) -> ParseResult<()> {
    match arg_type.check_arg(arg) {
        Ok(_) => Ok(()),
        Err(e) => Err(ParseError::from_diagnostic(
            ParseErrorKind::Validation {
                command: cmd_name.to_string(),
            },
            dsl_diag::arg_type_mismatch(cmd_name, spec.name, &arg.render(), e),
            &SpanContext::line_only(0),
        )),
    }
}

/// Strip one layer of surrounding quotes (`"`, `'`, or `"""` block).
/// Block delimiters strip without dedenting: callers holding a block
/// spelling route through [`lower_block_string`] instead.
pub fn strip_surrounding_quotes(value: &str) -> &str {
    if let Some(inner) = value
        .strip_prefix("\"\"\"")
        .and_then(|s| s.strip_suffix("\"\"\""))
    {
        return inner;
    }
    value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(value)
}

/// Lower a `"""..."""` block literal to its string value. Escapes and
/// `{{ }}` pass through verbatim for runtime `expand_string`. Steps:
/// 1. Strip the delimiters, normalize `\r\n` and lone `\r` to `\n`.
/// 2. Leading newline: if the opening `"""` is followed only by
///    spaces/tabs then a newline, drop through that newline
///    (`split_leading_newline`). Otherwise the opening line holds
///    inline text (`"""text`), kept verbatim at zero indent and
///    excluded from prefix computation.
/// 3. Closing line: if the text holds a newline and the last line is
///    whitespace-only, the closing `"""` sits on its own line. Pop
///    that line (with its newline) and seat its whitespace as the
///    indentation baseline among the prefix candidates.
/// 4. Common prefix: longest shared leading-whitespace run across all
///    non-blank content lines. Blank lines never vote. No qualifying
///    line means an empty value.
/// 5. Strip the prefix from every non-blank line. The inline first
///    line and blank lines pass through untouched.
/// 6. Rejoin the lines with `\n`.
pub fn lower_block_string(s: &str) -> String {
    let inner = s.strip_prefix("\"\"\"").unwrap_or(s);
    let inner = inner.strip_suffix("\"\"\"").unwrap_or(inner);
    let norm = inner.replace("\r\n", "\n").replace('\r', "\n");
    let (body, inline_first) = match split_leading_newline(&norm) {
        Some(rest) => (rest.to_string(), false),
        None => (norm.clone(), true),
    };
    if body.is_empty() {
        return String::new();
    }
    let mut lines: Vec<&str> = body.split('\n').collect();
    let closing_own_line = norm.contains('\n') && lines.last().is_some_and(|l| l.trim().is_empty());
    let closing_indent = if closing_own_line {
        lines.pop().unwrap_or("").to_string()
    } else {
        String::new()
    };
    let content: &[&str] = if inline_first && !lines.is_empty() {
        &lines[1..]
    } else {
        &lines[..]
    };
    if inline_first && lines.len() == 1 && lines[0].trim().is_empty() {
        return String::new();
    }
    if !(inline_first && !lines.is_empty() && !lines[0].trim().is_empty())
        && !content.iter().any(|l| !l.trim().is_empty())
    {
        return String::new();
    }
    let mut candidates: Vec<&str> = Vec::new();
    if closing_own_line {
        candidates.push(closing_indent.as_str());
    }
    for line in content {
        if line.trim().is_empty() {
            continue;
        }
        let len = line
            .char_indices()
            .find(|(_, c)| *c != ' ' && *c != '\t')
            .map(|(i, _)| i)
            .unwrap_or(line.len());
        candidates.push(&line[..len]);
    }
    let mut prefix = candidates.first().copied().unwrap_or("").to_string();
    for indent in candidates.iter().skip(1) {
        prefix = common_prefix(&prefix, indent);
    }
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    for (idx, line) in lines.iter().enumerate() {
        if (inline_first && idx == 0) || line.trim().is_empty() {
            out.push(line);
        } else {
            out.push(line.strip_prefix(prefix.as_str()).unwrap_or(line));
        }
    }
    out.join("\n")
}

/// Split one leading newline preceded only by spaces/tabs.
fn split_leading_newline(s: &str) -> Option<&str> {
    let trimmed = s.trim_start_matches([' ', '\t']);
    trimmed.strip_prefix('\n')
}

/// Longest shared prefix of two indent strings.
fn common_prefix(a: &str, b: &str) -> String {
    a.chars()
        .zip(b.chars())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x)
        .collect()
}

/// Single-token `KEY=value` split for direct `lower_command` callers and
/// exotic keys the grammar cannot classify (single tokens only : no whitespace
/// reassembly, so the quoted-space corruption class cannot arise here).
/// Returns `Ok(None)` when there is no `=`.
pub fn split_assignment(text: &str) -> DiagnosticResult<Option<(String, Arg)>> {
    let Some((key, raw)) = text.split_once('=') else {
        return Ok(None);
    };
    if key.is_empty() {
        return Err(dsl_diag::assignment_requires_key_value());
    }
    Ok(Some((
        key.to_string(),
        Arg::String(strip_surrounding_quotes(raw).to_string(), false),
    )))
}

/// Data direction for an argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoDirection {
    Read,
    Write,
}

/// Stream type for fallback or default output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdin,
    Stdout,
    Stderr,
}

/// Metadata for a single flag.
pub struct FlagSpec {
    pub name: &'static str,
    pub long: &'static str,
    pub value_type: FlagValueType,
    pub required: bool,
    pub description: &'static str,
}

/// Type of value a flag accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagValueType {
    /// Boolean flag (no value required).
    Flag,
    /// String-valued flag.
    String,
    /// Integer-valued flag.
    Int,
}

impl FlagValueType {
    /// Display label using the type vocabulary. A bare `Flag`
    /// switch carries no value; `BOOL` names what its presence asserts.
    pub fn label(&self) -> &'static str {
        match self {
            FlagValueType::Flag => BOOL_TYPE_NAME,
            FlagValueType::String => STRING_TYPE_NAME,
            FlagValueType::Int => INT_TYPE_NAME,
        }
    }
}

/// Complete metadata for a command.
pub struct CommandMeta {
    pub name: &'static str,
    pub syntax: &'static str,
    pub summary: &'static str,
    pub description: &'static str,
    pub args: &'static [ArgSpec],
    pub flags: &'static [FlagSpec],
    pub default_output: Option<Stream>,
    pub examples: &'static [Example],
    /// Whether the entry lists in the command index table. Structural
    /// pseudo-entries with no typable keyword (e.g. `MUTATION` for
    /// `$var = <expr>`) document in the body but stay out of the index.
    pub in_index: bool,
}

/// Trait for command metadata and lowering. No execution types.
///
/// This trait lives in `oxdock-parser` and has zero dependencies on
/// `oxdock-core`.
pub trait CommandSpec {
    const NAME: &'static str;

    fn metadata() -> CommandMeta;
    fn lower(flags: Vec<(String, Arg)>, args: Vec<Arg>) -> ParseResult<StepKind>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Expr;

    fn lit(text: &str) -> Arg {
        Arg::String(text.to_string(), false)
    }

    fn var(name: &str) -> Arg {
        Arg::Expr(Expr::Var {
            name: name.to_string(),
        })
    }

    #[test]
    fn validate_literal_covers_each_variant() {
        ArgType::String.check_arg(&lit("anything at all")).unwrap();
        ArgType::Path.check_arg(&lit("a/b/../c")).unwrap();
        ArgType::Int.check_arg(&lit("3")).unwrap();
        assert!(ArgType::Int.check_arg(&lit("banana")).is_err());
        ArgType::Duration.check_arg(&lit("10s")).unwrap();
        ArgType::Duration.check_arg(&lit("30")).unwrap();
        assert!(ArgType::Duration.check_arg(&lit("banana")).is_err());
        assert!(ArgType::Duration.check_arg(&lit("0s")).is_err());
        ArgType::List.check_arg(&lit("$x")).unwrap();
        assert!(ArgType::List.check_arg(&lit("x")).is_err());
        // Only app types plus the visibly-marked placeholder remain.
        assert_eq!(ArgType::Any.label(), "<any>");
        ArgType::OneOf(&["SNAPSHOT", "LOCAL"])
            .check_arg(&lit("LOCAL"))
            .unwrap();
        // Lowercase spellings are rejected: keyword arguments stay uppercase.
        assert!(
            ArgType::OneOf(&["SNAPSHOT", "LOCAL"])
                .check_arg(&lit("local"))
                .is_err()
        );
        assert!(
            ArgType::OneOf(&["SNAPSHOT", "LOCAL"])
                .check_arg(&lit("REMOTE"))
                .is_err()
        );
    }

    #[test]
    fn check_arg_defers_dynamics_and_enforces_var() {
        // Templates defer: their values only exist after interpolation.
        assert_eq!(
            ArgType::Duration.check_arg(&lit("{{ $d }}")).unwrap(),
            CheckOutcome::Deferred
        );
        // Variables satisfy List statically and defer for everything else.
        assert_eq!(
            ArgType::List.check_arg(&var("x")).unwrap(),
            CheckOutcome::Static
        );
        assert_eq!(
            ArgType::Duration.check_arg(&var("d")).unwrap(),
            CheckOutcome::Deferred
        );
        // Non-variable expressions where a $var is required fail at lower.
        let list = Arg::Expr(Expr::List(vec![]));
        assert!(ArgType::List.check_arg(&list).is_err());
        assert_eq!(
            ArgType::String.check_arg(&list).unwrap(),
            CheckOutcome::Deferred
        );
        assert_eq!(ArgType::List.label(), "LIST");
        // `$var` shapes are enforced per command in `lower`, not here:
        // a bare word passes the String check and fails lowering.
        assert_eq!(
            ArgType::String.check_arg(&lit("x")).unwrap(),
            CheckOutcome::Static
        );
    }

    fn spec(index: usize, required: bool, arg_type: ArgType) -> ArgSpec {
        ArgSpec {
            name: "p",
            arg_type,
            description: "",
            io: IoDirection::Write,
            index,
            required,
            fallback_stream: None,
        }
    }

    #[test]
    fn positionals_enforce_required_and_rest_tails() {
        let specs = [spec(0, true, ArgType::Int)];
        assert!(validate_positionals_against_meta("T", &specs, &[]).is_err());
        assert!(validate_positionals_against_meta("T", &specs, &[lit("3")]).is_ok());
        assert!(validate_positionals_against_meta("T", &specs, &[lit("banana")]).is_err());

        // Rest validates EVERY trailing positional, not just the first.
        let specs = [ArgSpec {
            arg_type: ArgType::Rest(&ArgType::Int),
            ..spec(0, true, ArgType::Int)
        }];
        assert!(
            validate_positionals_against_meta("T", &specs, &[lit("1"), lit("2"), lit("banana")])
                .is_err()
        );
        assert!(validate_positionals_against_meta("T", &specs, &[lit("1"), lit("2")]).is_ok());
        // Extras beyond fixed-arity specs fail (no silent truncation).
        let specs = [spec(0, true, ArgType::Int)];
        let err = validate_positionals_against_meta("T", &specs, &[lit("1"), lit("extra")])
            .expect_err("extras must fail");
        assert!(
            err.to_string().contains("at most 1"),
            "unexpected error: {err:#}"
        );
    }
}
