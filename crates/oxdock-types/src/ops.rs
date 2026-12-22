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
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

/// Which diagnostic context a `BOOL` guard reports: a condition
/// (`IF`, `WHILE`, bare `SWITCH` case, `&&`/`||` operand) or the
/// unary `!` operand, which is not a condition. The binder stamps
/// the context at guard insertion; the static rule and the runtime
/// guard both dispatch on it, so the context is defined once here.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum BoolContext {
    Condition,
    UnaryNot,
}

/// Which diagnostic context a numeric guard reports: unary `-`, a
/// binary arithmetic operand, or an ordering-comparison operand.
/// Equality (`==`/`!=`) admits every word shape and has no context.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum NumericContext {
    Neg,
    Arith,
    Ordering,
}

/// One operator operand domain: the single definition of which tags
/// (static side) and which words (runtime side) an operator accepts.
/// The static checker queries `verdict_for_tag` to accept, defer
/// (`ANY` to the runtime guard), or reject; binder-inserted guards
/// query `admits_value` at runtime. No layer restates membership.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum OperandDomain {
    Bool,
    Numeric,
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

impl OperandDomain {
    /// Tag membership: `BOOL` for the bool domain, `INT`/`FLOAT` for
    /// the numeric domain, `ANY` defers, everything else rejects.
    pub fn verdict_for_tag(&self, tag: &TypeTag) -> DomainVerdict {
        let member = match self {
            OperandDomain::Bool => matches!(tag, TypeTag::Bool),
            OperandDomain::Numeric => matches!(tag, TypeTag::Int | TypeTag::Float),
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
    /// concrete values: exactly the words whose tags the domain
    /// accepts (a finite `FLOAT` counts as numeric; a non-finite
    /// float word is in no domain).
    pub fn admits_value(&self, value: &Value) -> bool {
        match self {
            OperandDomain::Bool => value.as_bool().is_some(),
            OperandDomain::Numeric => {
                value.as_i64().is_some() || matches!(value.as_f64(), Some(f) if f.is_finite())
            }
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
            OperandDomain::Bool.verdict_for_tag(&TypeTag::Bool),
            DomainVerdict::Accept
        );
        assert_eq!(
            OperandDomain::Bool.verdict_for_tag(&TypeTag::Any),
            DomainVerdict::Defer
        );
        assert_eq!(
            OperandDomain::Bool.verdict_for_tag(&TypeTag::Int),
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
        assert!(OperandDomain::Bool.admits_value(&Value::bool(true)));
        assert!(!OperandDomain::Bool.admits_value(&Value::int(0)));
        assert!(OperandDomain::Numeric.admits_value(&Value::int(0)));
        assert!(OperandDomain::Numeric.admits_value(&Value::float(0.5)));
        assert!(!OperandDomain::Numeric.admits_value(&Value::float(f64::INFINITY)));
        assert!(!OperandDomain::Numeric.admits_value(&Value::string("1".to_string())));
    }
}
