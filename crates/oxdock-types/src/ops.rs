//! Effect and operator vocabulary shared by parsing and execution.
//!
//! IO bindings, comparison and arithmetic operators, the flat
//! stack-machine math ops, and workspace targets are plain data here.
//! The parser builds them; the binder and executor consume them.

use std::fmt;

use crate::constants::{KEY_PATH_SEPARATOR_CHAR, KEYWORD_INSPECT, VAR_SIGIL, sigil_qualified};
use crate::tag::TypeTag;
use crate::value::Value;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum IoStream {
    Stdin,
    Stdout,
    Stderr,
    /// Bare `tty` flag: run the wrapped `RUN` step under a pseudo-terminal.
    /// Takes no pipe (`tty = $x` is a parse error); the master carries one
    /// interleaved stream, so `stderr` bindings alongside it are rejected.
    Tty,
    /// `rows = <int>` terminal height. Requires `tty`; rejected without it.
    Rows(u16),
    /// `cols = <int>` terminal width. Requires `tty`; rejected without it.
    Cols(u16),
}

impl IoStream {
    /// Bare stream word (`stdin`, `stdout`, `stderr`, `tty`, `rows`,
    /// `cols`): the single owner of the `WITH_IO` binding vocabulary.
    /// Geometry carries no value here; render `rows=N` at the call
    /// site. Parse direction (`&str` to variant) stays in the parser.
    pub fn name(&self) -> &'static str {
        match self {
            IoStream::Stdin => "stdin",
            IoStream::Stdout => "stdout",
            IoStream::Stderr => "stderr",
            IoStream::Tty => "tty",
            IoStream::Rows(_) => "rows",
            IoStream::Cols(_) => "cols",
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct IoBinding {
    pub stream: IoStream,
    pub pipe: Option<PipeTarget>,
}

/// A pipe endpoint for a `WITH_IO` binding: a `$var` holding a `PIPE`
/// value, resolved against the live variable scope when the step runs.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum PipeTarget {
    Var { name: String },
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

impl ArithOp {
    /// The operand domain a successful operation's result always
    /// inhabits: modulo yields `INT`, the other operators yield
    /// `INT` or `FLOAT`. Binder guard elision queries this so a
    /// `FLOAT`-capable result is never treated as `INT`-guaranteed.
    pub fn result_domain(&self) -> OperandDomain {
        match self {
            ArithOp::Mod => OperandDomain::Integer,
            ArithOp::Add | ArithOp::Sub | ArithOp::Mul | ArithOp::Div => OperandDomain::Numeric,
        }
    }
}

/// Flat stack-machine op for expression-local arithmetic/comparison.
///
/// Lowering folds constant subtrees to `Expr::Literal` and compiles dynamic
/// arithmetic/comparison subtrees to post-order `Vec<MathOp>` so the runtime
/// executes a single instruction loop instead of recursive `Box` walking.
/// `Call` covers value-semantics functions only (`INT`, `FLOAT`, `GLOB`,
/// `LOAD_TOML`, `LOAD_JSON`); `INSPECT($var)` uses `Inspect` to preserve the
/// variable identifier (pre-evaluating to `Value` would lose the name).
#[derive(Debug, Clone, PartialEq)]
pub enum MathOp {
    PushConst(Value),
    Load {
        name: String,
    },
    LoadConstRef {
        alias: String,
        name: String,
        keys: Vec<String>,
    },
    LoadEnv(String),
    LoadKeyPath {
        base: String,
        keys: Vec<String>,
    },
    Call {
        name: String,
        arity: usize,
    },
    Inspect {
        name: String,
    },
    /// Binder-inserted guard: the stack top must be numeric.
    /// Peeks without consuming; the following consuming op is
    /// computation-only and trusts the guard.
    ExpectNumeric {
        ctx: NumericContext,
    },
    /// Binder-inserted guard: the top two stack words (left below
    /// right) must both be numeric, checked left first. Peeks
    /// without consuming.
    ExpectNumericPair {
        ctx: NumericContext,
    },
    Neg,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

/// Which diagnostic context a truthiness guard reports: a
/// condition (`IF`, `WHILE`, bare `SWITCH` case, `&&`/`||`
/// operand) or the unary `!` operand, which is not a condition.
/// The binder stamps the context at guard insertion; the static
/// rule and the runtime guard both dispatch on it, so the
/// context is defined once here.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum TruthinessContext {
    Condition,
    UnaryNot,
}

/// Which diagnostic context a numeric guard reports: unary `-`, a
/// binary arithmetic operand, an ordering-comparison operand, or a
/// modulo operand. Equality (`==`/`!=`) admits every word shape and
/// has no context.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum NumericContext {
    Neg,
    Arith,
    Ordering,
    Mod,
}

impl NumericContext {
    /// The operand domain this context guards: the single owner
    /// mapping a context to its membership rule, so binder elision
    /// and the runtime guard query the same definition. Modulo is
    /// `INT` only; every other numeric context admits `INT` and `FLOAT`.
    pub fn domain(&self) -> OperandDomain {
        match self {
            NumericContext::Mod => OperandDomain::Integer,
            NumericContext::Neg | NumericContext::Arith | NumericContext::Ordering => {
                OperandDomain::Numeric
            }
        }
    }
}

/// Single `STRING` to `BOOL` spelling rule for the whole runtime:
/// trim, case-insensitive `true`/`false`, plus `1`/`0`, plus
/// `yes`/`no`/`on`/`off`. Empty is `None`: an empty string is not
/// a boolean, so declared-but-absent names (which read empty)
/// fail here instead of silently picking a polarity. Flag sites
/// state their own absent-default explicitly through
/// `STD::BOOL_OR`. Anything else is `None` too. One rule, no
/// piecemeal. `BOOL` binding coercion and [`truthiness`] share
/// this owner, so the two never disagree about a spelling.
pub fn parse_bool_str(s: &str) -> Option<bool> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if t.eq_ignore_ascii_case("true")
        || t.eq_ignore_ascii_case("yes")
        || t.eq_ignore_ascii_case("on")
        || t == "1"
    {
        Some(true)
    } else if t.eq_ignore_ascii_case("false")
        || t.eq_ignore_ascii_case("no")
        || t.eq_ignore_ascii_case("off")
        || t == "0"
    {
        Some(false)
    } else {
        None
    }
}

/// The single truthiness rule for every condition position
/// (`!`, `IF`/`ELSE IF`, `WHILE`, bare `SWITCH` cases, `&&`/`||`
/// operands): `BOOL` is itself; `INT`/`FLOAT` are falsy only at
/// zero (`NaN` is falsy, any other number truthy); `STRING` reads
/// through [`parse_bool_str`], the same spellings as `BOOL`
/// binding coercion, so `IF $flag` and `LET $b: BOOL = $flag`
/// never disagree; `LIST`/`MAP` are falsy only when empty;
/// `NULL` is falsy; `DURATION`/`PATH` are falsy only when zero or
/// empty. `None` means no truthiness is defined: handles and
/// custom words, and strings with no boolean spelling (empty
/// string included). Callers fail closed on `None`.
pub fn truthiness(value: &Value) -> Option<bool> {
    if let Some(b) = value.as_bool() {
        return Some(b);
    }
    if let Some(n) = value.as_i64() {
        return Some(n != 0);
    }
    if let Some(f) = value.as_f64() {
        return Some(f != 0.0 && !f.is_nan());
    }
    if let Some(s) = value.as_str() {
        return parse_bool_str(s);
    }
    if let Some(l) = value.as_list() {
        return Some(!l.is_empty());
    }
    if let Some(m) = value.as_map() {
        return Some(!m.is_empty());
    }
    if value.is_null() {
        return Some(false);
    }
    if let Some(d) = value.as_duration() {
        return Some(!d.is_zero());
    }
    if let Some(p) = value.as_path() {
        return Some(!p.as_os_str().is_empty());
    }
    None
}

/// Whether a word already is a `BOOL` word, so a truthiness
/// guard returns it unchanged and the binder may elide the
/// guard. Distinct from domain membership: an `INT` word is in
/// the truthiness domain but still needs the guard conversion.
pub fn is_bool_word(value: &Value) -> bool {
    value.as_bool().is_some()
}

/// One operator operand domain: the single definition of which tags
/// (static side) and which words (runtime side) an operator accepts.
/// The static checker queries `verdict_for_tag` to accept, defer
/// (`ANY` to the runtime guard), or reject; binder-inserted guards
/// query `admits_value` at runtime. No layer restates membership.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum OperandDomain {
    Truthy,
    Numeric,
    Integer,
}

/// Static verdict for one operand against its `OperandDomain`.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum DomainVerdict {
    /// The tag is in the domain: the operand is statically sound.
    Accept,
    /// The tag is `ANY`: soundness is deferred to the runtime guard.
    Defer,
    /// The tag is concrete and outside the domain: reject statically.
    Reject,
}

/// Tag membership for the truthiness domain: every value tag
/// except handles (`PIPE`, `HANDLE` and payload, `SEMAPHORE`,
/// `PERMIT`, custom host handles) and `VOID`. A union is a member
/// only when every member is, so `STRING|PIPE` rejects statically
/// instead of half-accepting.
fn truthy_tag_accepted(tag: &TypeTag) -> bool {
    match tag {
        TypeTag::Bool
        | TypeTag::Int
        | TypeTag::Float
        | TypeTag::String
        | TypeTag::Null
        | TypeTag::List
        | TypeTag::Map
        | TypeTag::Duration
        | TypeTag::Path
        | TypeTag::ListOf(_)
        | TypeTag::Record(..)
        | TypeTag::MapOf(_) => true,
        TypeTag::Union(_, members) => members.iter().all(truthy_tag_accepted),
        // Literal strings are strings: truthiness decides by value
        // at runtime exactly like the bare `STRING` tag.
        TypeTag::LiteralUnion(..) => true,
        _ => false,
    }
}

impl OperandDomain {
    /// Whether every word in this domain is also a member of
    /// `required`: equality, plus the integer domain inside the
    /// numeric one. The sole containment rule, so elision sites
    /// never restate which domains imply which.
    pub fn satisfies(&self, required: OperandDomain) -> bool {
        *self == required
            || matches!(
                (self, required),
                (OperandDomain::Integer, OperandDomain::Numeric)
            )
    }

    /// Tag membership: the truthiness set for the truthy domain,
    /// `INT`/`FLOAT` for the numeric domain, `INT` alone for the
    /// integer domain, `ANY` defers, everything else rejects.
    pub fn verdict_for_tag(&self, tag: &TypeTag) -> DomainVerdict {
        let member = match self {
            OperandDomain::Truthy => truthy_tag_accepted(tag),
            OperandDomain::Numeric => matches!(tag, TypeTag::Int | TypeTag::Float),
            OperandDomain::Integer => matches!(tag, TypeTag::Int),
        };
        if member {
            DomainVerdict::Accept
        } else if matches!(tag, TypeTag::Any) {
            DomainVerdict::Defer
        } else {
            DomainVerdict::Reject
        }
    }

    /// Word membership, the runtime twin of `verdict_for_tag` for
    /// concrete values: for the truthy domain, exactly the words
    /// [`truthiness`] decides; for the numeric domain, exactly
    /// the words whose tags it accepts (a finite `FLOAT` counts
    /// as numeric; a non-finite float word is in no domain); for
    /// the integer domain, exactly the `INT` words.
    pub fn admits_value(&self, value: &Value) -> bool {
        match self {
            OperandDomain::Truthy => truthiness(value).is_some(),
            OperandDomain::Numeric => {
                value.as_i64().is_some() || matches!(value.as_f64(), Some(f) if f.is_finite())
            }
            OperandDomain::Integer => value.as_i64().is_some(),
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum LogicalOp {
    And,
    Or,
}

impl fmt::Display for CompareOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompareOp::Eq => write!(f, "=="),
            CompareOp::Ne => write!(f, "!="),
            CompareOp::Lt => write!(f, "<"),
            CompareOp::Le => write!(f, "<="),
            CompareOp::Gt => write!(f, ">"),
            CompareOp::Ge => write!(f, ">="),
        }
    }
}

impl fmt::Display for ArithOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArithOp::Add => write!(f, "+"),
            ArithOp::Sub => write!(f, "-"),
            ArithOp::Mul => write!(f, "*"),
            ArithOp::Div => write!(f, "/"),
            ArithOp::Mod => write!(f, "%"),
        }
    }
}

/// Render flat RPN back to parenthesized infix so `Display` round-trips
/// through the parser with identical semantics. Parentheses are emitted
/// unconditionally around binary/unary ops; redundant parens parse to the
/// same tree, which is what round-trip requires.
pub fn format_compiled_math(ops: &[MathOp]) -> String {
    let mut stack: Vec<String> = Vec::new();
    for op in ops {
        match op {
            MathOp::PushConst(v) => stack.push(format!("{}", v)),
            MathOp::Load { name } => {
                stack.push(format!("{VAR_SIGIL}{}", name));
            }
            MathOp::LoadConstRef { alias, name, keys } => {
                let mut s = sigil_qualified(alias, name);
                for key in keys {
                    s.push(KEY_PATH_SEPARATOR_CHAR);
                    s.push_str(key);
                }
                stack.push(s)
            }
            MathOp::LoadEnv(key) => stack.push(format!("env:{}", key)),
            MathOp::LoadKeyPath { base, keys } => {
                let mut s = format!("{VAR_SIGIL}{}", base);
                for key in keys {
                    s.push(KEY_PATH_SEPARATOR_CHAR);
                    s.push_str(key);
                }
                stack.push(s);
            }
            MathOp::Call { name, arity } => {
                let mut args = Vec::new();
                for _ in 0..*arity {
                    args.push(stack.pop().unwrap_or_else(|| "<underflow>".to_string()));
                }
                args.reverse();
                stack.push(format!("{}({})", name, args.join(", ")));
            }
            MathOp::Inspect { name } => {
                stack.push(format!("{KEYWORD_INSPECT}({VAR_SIGIL}{})", name));
            }
            // Guards peek without consuming: rendering is the
            // identity on the stack they inspect.
            MathOp::ExpectNumeric { .. } | MathOp::ExpectNumericPair { .. } => {}
            MathOp::Neg => {
                let inner = stack.pop().unwrap_or_else(|| "<underflow>".to_string());
                stack.push(format!("(-{})", inner));
            }
            MathOp::Add => push_bin(&mut stack, "+"),
            MathOp::Sub => push_bin(&mut stack, "-"),
            MathOp::Mul => push_bin(&mut stack, "*"),
            MathOp::Div => push_bin(&mut stack, "/"),
            MathOp::Mod => push_bin(&mut stack, "%"),
            MathOp::Lt => push_bin(&mut stack, "<"),
            MathOp::Le => push_bin(&mut stack, "<="),
            MathOp::Gt => push_bin(&mut stack, ">"),
            MathOp::Ge => push_bin(&mut stack, ">="),
            MathOp::Eq => push_bin(&mut stack, "=="),
            MathOp::Ne => push_bin(&mut stack, "!="),
        }
    }
    if stack.len() == 1 {
        let mut items = stack;
        items.pop().unwrap_or_else(|| "<empty>".to_string())
    } else {
        stack.join(" ")
    }
}

fn push_bin(stack: &mut Vec<String>, op: &str) {
    let right = stack.pop().unwrap_or_else(|| "<underflow>".to_string());
    let left = stack.pop().unwrap_or_else(|| "<underflow>".to_string());
    stack.push(format!("({} {} {})", left, op, right));
}

impl fmt::Display for LogicalOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LogicalOp::And => write!(f, "&&"),
            LogicalOp::Or => write!(f, "||"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operand_domain_is_the_single_membership_definition() {
        // Static verdicts and runtime admission agree by construction:
        // both query this one definition.
        assert_eq!(
            OperandDomain::Truthy.verdict_for_tag(&TypeTag::Bool),
            DomainVerdict::Accept
        );
        assert_eq!(
            OperandDomain::Truthy.verdict_for_tag(&TypeTag::Int),
            DomainVerdict::Accept
        );
        assert_eq!(
            OperandDomain::Truthy.verdict_for_tag(&TypeTag::String),
            DomainVerdict::Accept
        );
        assert_eq!(
            OperandDomain::Truthy.verdict_for_tag(&TypeTag::Any),
            DomainVerdict::Defer
        );
        assert_eq!(
            OperandDomain::Truthy.verdict_for_tag(&TypeTag::Pipe),
            DomainVerdict::Reject
        );
        assert_eq!(
            OperandDomain::Truthy.verdict_for_tag(&TypeTag::Void),
            DomainVerdict::Reject
        );
        assert_eq!(
            OperandDomain::Numeric.verdict_for_tag(&TypeTag::Float),
            DomainVerdict::Accept
        );
        assert_eq!(
            OperandDomain::Numeric.verdict_for_tag(&TypeTag::String),
            DomainVerdict::Reject
        );
        assert!(OperandDomain::Truthy.admits_value(&Value::bool(true)));
        assert!(OperandDomain::Truthy.admits_value(&Value::int(0)));
        assert!(!OperandDomain::Truthy.admits_value(&Value::string("hello".to_string())));
        assert!(OperandDomain::Numeric.admits_value(&Value::int(0)));
        assert!(OperandDomain::Numeric.admits_value(&Value::float(0.5)));
        assert!(!OperandDomain::Numeric.admits_value(&Value::float(f64::INFINITY)));
        assert!(!OperandDomain::Numeric.admits_value(&Value::string("1".to_string())));
        // The integer domain (modulo) accepts INT alone: FLOAT
        // rejects statically instead of deferring, ANY defers to
        // the runtime guard, and nothing else is a member.
        assert_eq!(
            OperandDomain::Integer.verdict_for_tag(&TypeTag::Int),
            DomainVerdict::Accept
        );
        assert_eq!(
            OperandDomain::Integer.verdict_for_tag(&TypeTag::Float),
            DomainVerdict::Reject
        );
        assert_eq!(
            OperandDomain::Integer.verdict_for_tag(&TypeTag::Any),
            DomainVerdict::Defer
        );
        assert_eq!(
            OperandDomain::Integer.verdict_for_tag(&TypeTag::String),
            DomainVerdict::Reject
        );
        assert!(OperandDomain::Integer.admits_value(&Value::int(-3)));
        assert!(!OperandDomain::Integer.admits_value(&Value::float(3.0)));
        assert!(!OperandDomain::Integer.admits_value(&Value::bool(true)));
        assert_eq!(NumericContext::Mod.domain(), OperandDomain::Integer);
        assert_eq!(NumericContext::Arith.domain(), OperandDomain::Numeric);
        assert_eq!(NumericContext::Neg.domain(), OperandDomain::Numeric);
        assert_eq!(NumericContext::Ordering.domain(), OperandDomain::Numeric);
        // Containment is the elision rule: INT guarantees satisfy a
        // numeric requirement, numeric guarantees never satisfy an
        // integer one, and truthiness implies neither.
        assert!(OperandDomain::Integer.satisfies(OperandDomain::Integer));
        assert!(OperandDomain::Integer.satisfies(OperandDomain::Numeric));
        assert!(OperandDomain::Numeric.satisfies(OperandDomain::Numeric));
        assert!(!OperandDomain::Numeric.satisfies(OperandDomain::Integer));
        assert!(!OperandDomain::Truthy.satisfies(OperandDomain::Numeric));
        assert!(!OperandDomain::Numeric.satisfies(OperandDomain::Truthy));
        assert_eq!(ArithOp::Mod.result_domain(), OperandDomain::Integer);
        assert_eq!(ArithOp::Add.result_domain(), OperandDomain::Numeric);
        assert_eq!(ArithOp::Div.result_domain(), OperandDomain::Numeric);
        // The one truthiness rule: zero and NaN falsy, any other
        // number truthy, strings read through the BOOL spellings,
        // empty collections falsy, null falsy.
        assert_eq!(truthiness(&Value::bool(true)), Some(true));
        assert_eq!(truthiness(&Value::int(0)), Some(false));
        assert_eq!(truthiness(&Value::int(-3)), Some(true));
        assert_eq!(truthiness(&Value::float(0.0)), Some(false));
        assert_eq!(truthiness(&Value::float(f64::NAN)), Some(false));
        assert_eq!(truthiness(&Value::float(f64::INFINITY)), Some(true));
        assert_eq!(truthiness(&Value::string("false".to_string())), Some(false));
        assert_eq!(truthiness(&Value::string("yes".to_string())), Some(true));
        assert_eq!(truthiness(&Value::string("hello".to_string())), None);
        assert_eq!(truthiness(&Value::string(String::new())), None);
        assert_eq!(truthiness(&Value::list(vec![])), Some(false));
        assert_eq!(truthiness(&Value::list(vec![Value::int(1)])), Some(true));
        assert_eq!(
            truthiness(&Value::map(std::collections::BTreeMap::new())),
            Some(false)
        );
        assert_eq!(truthiness(&Value::null()), Some(false));
        assert_eq!(
            truthiness(&Value::duration(std::time::Duration::ZERO)),
            Some(false)
        );
        assert_eq!(
            truthiness(&Value::duration(std::time::Duration::from_secs(5))),
            Some(true)
        );
        assert!(is_bool_word(&Value::bool(false)));
        assert!(!is_bool_word(&Value::int(1)));
    }

    #[test]
    fn modulo_renders_through_both_op_vocabularies() {
        assert_eq!(format!("{}", ArithOp::Mod), "%");
        let ops = vec![
            MathOp::Load {
                name: "year".to_string(),
            },
            MathOp::PushConst(Value::int(4)),
            MathOp::Mod,
        ];
        assert_eq!(format_compiled_math(&ops), "($year % 4)");
    }
}
