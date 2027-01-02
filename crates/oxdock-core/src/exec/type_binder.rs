use std::collections::{HashMap, HashSet};

use oxdock_diagnostics::DiagnosticResult;
use oxdock_parser::{Arg, ArgPart, CompareOp, GuardExpr, StepKind, TypeTag};
use oxdock_types::{NumericContext, TruthinessContext};

use super::closure::{LoweredStep, SitedDirective, UnitId};

/// Definition-site coordinates for one declaring step: its `(line, col)`
/// in the defining unit. Bundled (never a bare tuple) so registration,
/// scope-key, and retention call sites cannot transpose the pair.
/// Copy for cheap key threading; no `Default` so synthetic `(0, 0)`
/// origins stay explicit via `unknown()` at each call site.
pub use oxdock_types::sites::DefSite;

/// Definition site of one parsed step. Free function (not a method):
/// `DefSite` lives in `oxdock-types`, which never sees a parser
/// `Step`, so the projection stays at the crate that links both.
pub fn def_site_from_step(step: &oxdock_parser::Step) -> DefSite {
    DefSite::new(step.line, step.col)
}

/// Binder-owned module parse entry (Cut 5b seam): file imports parse
/// through the binder, never by calling the parser directly from the
/// executor. Thin wrapper over
/// `parse_script_with_modules_and_exports` with the production
/// `lower_command`; error lifting stays with the caller so import
/// diagnostics keep their single owner in `import.rs`.
pub(crate) fn parse_import_module(
    text: &str,
    reserved: std::collections::HashSet<String>,
    table: oxdock_parser::ModuleTable,
) -> Result<oxdock_parser::ParsedScript, oxdock_parser::ParseError> {
    oxdock_parser::parse_script_with_modules_and_exports(
        text,
        oxdock_parser::lower_command,
        reserved,
        table,
    )
}

/// One pre-segmented inline template: literal spans already
/// unescaped, environment reads pre-split, expression bodies
/// pre-classified into owned `BoundTemplateExpr` once. The binder owns
/// segmentation plus the DSL `push_unescaped_template_text` flavor
/// once, so the runtime never re-scans the source string;
/// `expand_bound_template` iterates these parts snapshot-pure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundTemplate {
    pub parts: Vec<BoundTemplatePart>,
}

/// One inline template span: final literal text, one pre-split
/// environment read, or one pre-bound expression. Named fields
/// (never a bare tuple) so literal, environment, and expression
/// sites cannot transpose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundTemplatePart {
    Lit { text: String },
    Env { key: String, script_only: bool },
    Expr { expr: BoundTemplateExpr },
}

/// One pre-bound inline expression: the owned classification of a
/// single `{{ ... }}` key, bound once by `lower_placeholder`
/// through the shared parser `classify_placeholder_key` owner.
/// Only live expression shapes live here: `env:` / `script_env:`
/// map to `BoundTemplatePart::Env` at the same single match, so an
/// environment read inside `Expr` is unrepresentable by
/// construction. `$` paths split into base plus tail at bind time;
/// call args arrive pre-split via the shared
/// `split_placeholder_args` owner; bare-sigil spellings keep their
/// trimmed source for the single wording owner. The expanding
/// reader matches this enum directly and never re-classifies, so
/// bind-time and run-time shapes agree by construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundTemplateExpr {
    Empty,
    Dollar {
        base: String,
        keys: Vec<String>,
    },
    DollarQualified {
        alias: String,
        name: String,
        keys: Vec<String>,
    },
    Invalid {
        rest: String,
    },
    /// Bare-sigil spellings (`NAME`, `a.b`, `LIB::X`): never
    /// resolve, kept as the trimmed source for the single
    /// `eval_template_bare_sigil` wording owner.
    BareSigil {
        key: String,
    },
    /// Anything else verbatim: the missing-key diagnostic.
    /// Module-less `FUNC(...)` heads land here directly (no arg
    /// split, no dead fields), sharing the single diagnostic.
    Bare {
        key: String,
    },
    Call {
        module: String,
        name: String,
        args: Vec<String>,
    },
}

/// One pre-bound value expression: the owned mirror of
/// `oxdock_parser::Expr` with zero raw steps. Every variant clones
/// verbatim except `Block`, which lowers recursively through
/// `lower_bound_steps`, so bound expressions never name
/// `oxdock_parser::Step`. Lowering is infallible and total: one
/// `Expr` in, one `BoundExpr` out.
#[derive(Debug, Clone)]
pub enum BoundExpr {
    Literal(oxdock_types::Value),
    Var {
        name: String,
    },
    ConstRef {
        alias: String,
        name: String,
        keys: Vec<String>,
    },
    Env(String),
    KeyPath {
        base: String,
        keys: Vec<String>,
    },
    List(Vec<BoundExpr>),
    Map(Vec<(String, BoundExpr)>),
    Block(Vec<BoundStep>),
    Call {
        name: String,
        args: Vec<BoundExpr>,
    },
    Inspect {
        name: String,
    },
    Compare {
        op: oxdock_types::CompareOp,
        left: Box<BoundExpr>,
        right: Box<BoundExpr>,
    },
    Arithmetic {
        op: oxdock_types::ArithOp,
        left: Box<BoundExpr>,
        right: Box<BoundExpr>,
    },
    CompiledMath(Vec<oxdock_types::MathOp>),
    FreshPipe,
    UnsignedIntBoundary(u64),
    Not(Box<BoundExpr>),
    Logical {
        op: oxdock_types::LogicalOp,
        left: Box<BoundExpr>,
        right: Box<BoundExpr>,
    },
    /// Binder-inserted truthiness guard: the sole runtime
    /// admissibility gate for truthiness contexts (conditions,
    /// `&&`/`||` operands, the unary `!` operand), converting
    /// through the one `truthiness` rule into a `BOOL` word. It
    /// converts every non-`BOOL` truthy value (`INT`, `FLOAT`,
    /// `LIST`, `MAP`, `NULL`, `DURATION`, `PATH`, `STRING`) and
    /// rejects values with no truthiness: deferred `ANY` values
    /// and concrete `STRING` values with no boolean spelling.
    /// The static checker owns handle and `VOID` rejection.
    /// Dispatches its diagnostic by `ctx`. Consumers of a
    /// guaranteed-bool operand never re-decide.
    ExpectTruthy {
        inner: Box<BoundExpr>,
        ctx: TruthinessContext,
    },
    /// Binder-inserted numeric guard: the sole runtime
    /// admissibility gate for arithmetic, ordering, and unary-neg
    /// operands. Same ownership split as `ExpectTruthy`; computation
    /// operators downstream trust the guard and never re-decide.
    ExpectNumeric {
        inner: Box<BoundExpr>,
        ctx: NumericContext,
    },
}

/// Wrap a truthiness-context operand in its runtime guard.
/// Insertion is syntactic and unconditional for operands whose
/// shape does not already guarantee a `BOOL` word (a bool
/// literal, a comparison, `!`, `&&`/`||`, or an existing guard):
/// lowering is type-free, the checker rejects handles and
/// `VOID` before execution, and the guard converts every
/// non-`BOOL` truthy value at runtime, rejecting deferred
/// `ANY` values and concrete `STRING` values with no boolean
/// spelling.
fn expect_truthy(ctx: TruthinessContext, expr: BoundExpr) -> BoundExpr {
    match &expr {
        BoundExpr::Compare { .. } | BoundExpr::Not(_) | BoundExpr::Logical { .. } => expr,
        BoundExpr::Literal(value) if oxdock_types::is_bool_word(value) => expr,
        BoundExpr::ExpectTruthy { .. } => expr,
        _ => BoundExpr::ExpectTruthy {
            inner: Box::new(expr),
            ctx,
        },
    }
}

/// Wrap a numeric-context operand in its runtime guard. Same
/// insertion rule as `expect_truthy`: operands already guaranteeing
/// a word in the context domain lower directly. Elision is
/// domain-aware: an arithmetic node or existing guard elides
/// only when its guaranteed domain satisfies the context domain
/// (a `FLOAT`-capable `+` result never satisfies modulo's `INT`
/// requirement), and a literal elides only when the domain
/// admits it, so a `FLOAT` literal under modulo still takes the
/// guard.
fn expect_numeric(ctx: NumericContext, expr: BoundExpr) -> BoundExpr {
    let required = ctx.domain();
    match &expr {
        BoundExpr::Arithmetic { op, .. } if op.result_domain().satisfies(required) => expr,
        BoundExpr::ExpectNumeric { ctx: inner, .. } if inner.domain().satisfies(required) => expr,
        BoundExpr::Literal(value) if required.admits_value(value) => expr,
        _ => BoundExpr::ExpectNumeric {
            inner: Box::new(expr),
            ctx,
        },
    }
}

/// Insert numeric guards into a compiled-math stream: one peek
/// guard per consuming op (unary neg, binary arithmetic, ordering),
/// inserted immediately before it so computation ops downstream
/// trust their operands. Equality ops admit every shape and take
/// no guard. Timing differs from the AST path by construction:
/// on the AST path each operand guard wraps its operand, so a bad
/// left operand rejects before the right evaluates; in a flat
/// postfix stream both operands are already pushed (and their
/// sub-expressions already evaluated) when the pair guard runs,
/// and it checks left first. The verdict is identical; only
/// which side effects precede a rejection differs.
fn guard_math_ops(ops: Vec<oxdock_types::MathOp>) -> Vec<oxdock_types::MathOp> {
    use oxdock_types::MathOp;
    let mut out = Vec::with_capacity(ops.len() * 2);
    for op in ops {
        match op {
            MathOp::Neg => {
                out.push(MathOp::ExpectNumeric {
                    ctx: NumericContext::Neg,
                });
                out.push(op);
            }
            MathOp::Add | MathOp::Sub | MathOp::Mul | MathOp::Div => {
                out.push(MathOp::ExpectNumericPair {
                    ctx: NumericContext::Arith,
                });
                out.push(op);
            }
            MathOp::Mod => {
                out.push(MathOp::ExpectNumericPair {
                    ctx: NumericContext::Mod,
                });
                out.push(op);
            }
            MathOp::Lt | MathOp::Le | MathOp::Gt | MathOp::Ge => {
                out.push(MathOp::ExpectNumericPair {
                    ctx: NumericContext::Ordering,
                });
                out.push(op);
            }
            other => out.push(other),
        }
    }
    out
}

/// Single lowering owner for one value expression: verbatim for
/// every leaf, recursive for `List`, `Map`, `Call` args, unary and
/// binary operands, and `Block` bodies (which lower through
/// `lower_bound_steps`). One `Expr` in, one `BoundExpr` out.
/// `cursor` tracks per `(site, name)` consumption for the `Bind`
/// family, so repeated `(0, 0)` declarations bind in walk order
/// instead of colliding on the first row.
pub(crate) fn lower_bound_expr(
    expr: &oxdock_parser::Expr,
    binds: &[BoundBind],
    cursor: &mut HashMap<(DefSite, String, u8), usize>,
    dead: bool,
) -> BoundExpr {
    use oxdock_parser::Expr as Raw;
    match expr {
        Raw::Literal(v) => BoundExpr::Literal(v.clone()),
        Raw::Var { name } => BoundExpr::Var { name: name.clone() },
        Raw::ConstRef { alias, name, keys } => BoundExpr::ConstRef {
            alias: alias.clone(),
            name: name.clone(),
            keys: keys.clone(),
        },
        Raw::Env(key) => BoundExpr::Env(key.clone()),
        Raw::KeyPath { base, keys } => BoundExpr::KeyPath {
            base: base.clone(),
            keys: keys.clone(),
        },
        Raw::List(items) => BoundExpr::List(
            items
                .iter()
                .map(|e| lower_bound_expr(e, binds, cursor, dead))
                .collect(),
        ),
        Raw::Map(entries) => BoundExpr::Map(
            entries
                .iter()
                .map(|(key, value)| (key.clone(), lower_bound_expr(value, binds, cursor, dead)))
                .collect(),
        ),
        Raw::Block(body) => {
            BoundExpr::Block(lower_bound_steps_with_cursor(body, binds, cursor, dead))
        }
        Raw::Call { name, args } => BoundExpr::Call {
            name: name.clone(),
            args: args
                .iter()
                .map(|e| lower_bound_expr(e, binds, cursor, dead))
                .collect(),
        },
        Raw::Inspect { name } => BoundExpr::Inspect { name: name.clone() },
        Raw::Compare { op, left, right } => {
            let lowered_left = lower_bound_expr(left, binds, cursor, dead);
            let lowered_right = lower_bound_expr(right, binds, cursor, dead);
            // Ordering operands take the numeric guard; equality
            // admits every shape and lowers unguarded.
            let (lowered_left, lowered_right) = match op {
                CompareOp::Lt | CompareOp::Le | CompareOp::Gt | CompareOp::Ge => (
                    expect_numeric(NumericContext::Ordering, lowered_left),
                    expect_numeric(NumericContext::Ordering, lowered_right),
                ),
                CompareOp::Eq | CompareOp::Ne => (lowered_left, lowered_right),
            };
            BoundExpr::Compare {
                op: *op,
                left: Box::new(lowered_left),
                right: Box::new(lowered_right),
            }
        }
        Raw::Arithmetic { op, left, right } => {
            // Modulo guards operands with the INT context; every
            // other arithmetic op guards with the numeric context.
            let ctx = if matches!(op, oxdock_types::ArithOp::Mod) {
                NumericContext::Mod
            } else {
                NumericContext::Arith
            };
            BoundExpr::Arithmetic {
                op: *op,
                left: Box::new(expect_numeric(
                    ctx,
                    lower_bound_expr(left, binds, cursor, dead),
                )),
                right: Box::new(expect_numeric(
                    ctx,
                    lower_bound_expr(right, binds, cursor, dead),
                )),
            }
        }
        Raw::CompiledMath(ops) => BoundExpr::CompiledMath(guard_math_ops(ops.clone())),
        Raw::FreshPipe => BoundExpr::FreshPipe,
        Raw::UnsignedIntBoundary(n) => BoundExpr::UnsignedIntBoundary(*n),
        Raw::Not(inner) => BoundExpr::Not(Box::new(expect_truthy(
            TruthinessContext::UnaryNot,
            lower_bound_expr(inner, binds, cursor, dead),
        ))),
        Raw::Logical { op, left, right } => BoundExpr::Logical {
            op: *op,
            left: Box::new(expect_truthy(
                TruthinessContext::Condition,
                lower_bound_expr(left, binds, cursor, dead),
            )),
            right: Box::new(expect_truthy(
                TruthinessContext::Condition,
                lower_bound_expr(right, binds, cursor, dead),
            )),
        },
    }
}

/// Call-site scope view for one static template read: the
/// executing unit plus the dispatch site. Bundled (never a bare
/// pair) so unit and site cannot transpose at the retention
/// boundary. The pair already addresses scope: same site plus same
/// text means the same static scope within the unit, so a future
/// slot-binding slice resolves through this view with no new
/// identity fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeViewId {
    pub unit: String,
    pub site: DefSite,
}

/// Single placeholder owner: classifies one `{{ ... }}` key once
/// through the shared parser owner and maps `Env` / `ScriptEnv`
/// directly to `BoundTemplatePart::Env` (trimmed key plus the
/// script-only flag) and every remaining shape to
/// `BoundTemplatePart::Expr` with its owned `BoundTemplateExpr`. Module-less
/// `FUNC(...)` heads land as `Bare` without an arg split (they
/// share the missing-key diagnostic); malformed `$` paths land as
/// `Invalid`, never as `Dollar`. Lowering is infallible and
/// behavior-neutral by construction.
pub(crate) fn lower_placeholder(key: &str) -> BoundTemplatePart {
    use oxdock_parser::template::{PlaceholderKey, classify_placeholder_key};
    match classify_placeholder_key(key) {
        PlaceholderKey::Env(rest) => BoundTemplatePart::Env {
            key: rest.trim().to_string(),
            script_only: false,
        },
        PlaceholderKey::ScriptEnv(rest) => BoundTemplatePart::Env {
            key: rest.trim().to_string(),
            script_only: true,
        },
        PlaceholderKey::Empty => BoundTemplatePart::Expr {
            expr: BoundTemplateExpr::Empty,
        },
        PlaceholderKey::Dollar(rest) => match oxdock_parser::template::parse_var_path(rest) {
            Some(path) => {
                let mut segments = path.into_iter();
                match segments.next() {
                    Some(base) => BoundTemplatePart::Expr {
                        expr: BoundTemplateExpr::Dollar {
                            base,
                            keys: segments.collect(),
                        },
                    },
                    None => BoundTemplatePart::Expr {
                        expr: BoundTemplateExpr::Invalid {
                            rest: rest.to_string(),
                        },
                    },
                }
            }
            None => BoundTemplatePart::Expr {
                expr: BoundTemplateExpr::Invalid {
                    rest: rest.to_string(),
                },
            },
        },
        PlaceholderKey::DollarQualified { alias, name, keys } => BoundTemplatePart::Expr {
            expr: BoundTemplateExpr::DollarQualified {
                alias: alias.to_string(),
                name: name.to_string(),
                keys,
            },
        },
        PlaceholderKey::Invalid(rest) => BoundTemplatePart::Expr {
            expr: BoundTemplateExpr::Invalid {
                rest: rest.to_string(),
            },
        },
        PlaceholderKey::ConstRef { .. }
        | PlaceholderKey::KeyPath { .. }
        | PlaceholderKey::Var(_) => BoundTemplatePart::Expr {
            expr: BoundTemplateExpr::BareSigil {
                key: key.trim().to_string(),
            },
        },
        PlaceholderKey::Bare(bare) => BoundTemplatePart::Expr {
            expr: BoundTemplateExpr::Bare {
                key: bare.to_string(),
            },
        },
        PlaceholderKey::Call(call) => match call.module {
            Some(module) => BoundTemplatePart::Expr {
                expr: BoundTemplateExpr::Call {
                    module: module.to_string(),
                    name: call.name.to_string(),
                    args: oxdock_parser::template::split_placeholder_args(call.args_raw),
                },
            },
            None => BoundTemplatePart::Expr {
                expr: BoundTemplateExpr::Bare {
                    key: key.to_string(),
                },
            },
        },
    }
}

/// Single lowering owner for inline templates: splits via the shared
/// parser `TemplateSegments` scanner and unescapes literal spans via
/// the parser `push_unescaped_template_text` flavor; every
/// placeholder routes through the single `lower_placeholder` owner
/// (one `classify_placeholder_key` call per key, no second scan).
pub(crate) fn lower_inline_template(text: &str) -> BoundTemplate {
    use oxdock_parser::template::{TemplateSegment, TemplateSegments};
    let mut parts = Vec::new();
    for segment in TemplateSegments::new(text) {
        match segment {
            TemplateSegment::Text(span) => {
                let mut unescaped = String::with_capacity(span.len());
                oxdock_parser::template::push_unescaped_template_text(&mut unescaped, span);
                parts.push(BoundTemplatePart::Lit { text: unescaped });
            }
            TemplateSegment::Placeholder { key, .. } => {
                parts.push(lower_placeholder(key));
            }
        }
    }
    BoundTemplate { parts }
}

/// One pre-lowered inline template at its static site: the verbatim
/// source text plus the bound parts. Site-addressed, never
/// text-keyed: two identical literals in different lexical scopes
/// stay distinct entries, so when `Expr` binds against its scope the
/// entries already have per-site identity. Same site plus same text
/// means the same static scope, so one entry serves every
/// occurrence, including repeats within one step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitedTemplate {
    pub site: DefSite,
    pub source: String,
    pub template: BoundTemplate,
}

/// One pre-lowered command argument: mirrors `oxdock_parser::Arg`
/// with zero speculative fields, so the next `Arg`-bearing leaf
/// (`Env`, `Set`, `Run`, ...) reuses this carrier without churning
/// the binder. `String` fragments lower once through the shared
/// `lower_inline_template` owner; `Expr` fragments lower once
/// through `lower_bound_expr` and evaluate at runtime through
/// `evaluate_expr` plus `format_value_for_string`.
#[derive(Debug, Clone)]
pub enum BoundArg {
    Template(BoundTemplate),
    Parts(Vec<BoundArgPart>),
    Expr(BoundExpr),
}

/// One pre-lowered fragment of a mixed `BoundArg::Parts` value:
/// mirrors `oxdock_parser::ArgPart` with the same lowering rule as
/// `BoundArg` (text pre-lowers, expressions lower once).
#[derive(Debug, Clone)]
pub enum BoundArgPart {
    Text(BoundTemplate),
    Expr(BoundExpr),
}

/// One bound top-level step: the dispatch site, guard, plus the
/// per-kind payload. Scopes ride `Block` nesting, never flat
/// counts, so a new leaf adds only its payload arm. Every field is
/// read by the bound driver or dispatch; nothing speculative rides
/// along.
#[derive(Debug, Clone)]
pub struct BoundStep {
    pub site: DefSite,
    pub guard: Option<GuardExpr>,
    pub kind: BoundStepKind,
}

/// One bound `ELSE IF` branch: the guard condition plus its body.
/// Named (never a bare tuple) so guards and bodies cannot transpose
/// at the lowering or dispatch boundary.
#[derive(Debug, Clone)]
pub struct BoundElseIf {
    pub cond: BoundExpr,
    pub body: Vec<BoundStep>,
}

/// One bound `SWITCH` arm: the `CASE` value list plus its body.
/// Named (never a bare tuple) so values and bodies cannot transpose
/// at the lowering or dispatch boundary.
#[derive(Debug, Clone)]
pub struct BoundSwitchCase {
    pub values: Vec<BoundExpr>,
    pub body: Vec<BoundStep>,
}

/// Payload of one bound step: every `StepKind` family carries its
/// pre-lowered payload (headers clone verbatim, bodies lower
/// recursively, args pre-lower once). The key stays a verbatim
/// `String` on `Env` (never a template); the `Run` command resolves
/// through `resolve_bound_run_form` (whole-expression lists take the
/// direct argv form, everything else the shell form through the
/// run-specific resolvers, which fail closed on `LIST` values),
/// byte-identical to raw dispatch for shell forms.
///
/// One prebound tag dependency clause: conjunction across clauses,
/// disjunction within `ImportAny`. `ImportAny` names the consulted
/// providers for one spelling word (frame shadowing unit-top per
/// word, platform-dead excluded, shape-filtered): runtime trusts
/// the tag when at least one named site executed. `LocalAlias`
/// names a consulted unit-local `TYPE` alias: runtime trusts the
/// tag only when that alias is live. Empty overall means builtins
/// and untyped defaults, which consult nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreboundTagDep {
    ImportAny(Vec<super::closure::ImportSiteId>),
    LocalAlias(String),
}

#[derive(Debug, Clone)]
pub enum BoundStepKind {
    Echo(BoundArg),
    EchoStderr(BoundArg),
    Env {
        key: String,
        value: BoundArg,
    },
    Run(BoundArg),
    Workdir(BoundArg),
    Mkdir(BoundArg),
    Exit(BoundArg),
    Sleep {
        duration: BoundArg,
    },
    Write {
        path: BoundArg,
        contents: Option<BoundArg>,
    },
    Append {
        path: BoundArg,
        contents: Option<BoundArg>,
    },
    SetExecutable(BoundArg),
    AppendLine {
        path: BoundArg,
        contents: BoundArg,
    },
    Remove {
        path: BoundArg,
        recursive: bool,
    },
    Install {
        from: BoundArg,
        to: BoundArg,
    },
    Symlink {
        from_workspace: Option<oxdock_parser::WorkspaceTarget>,
        from: BoundArg,
        to: BoundArg,
    },
    Ls(Option<BoundArg>),
    Read(Option<BoundArg>),
    Archive {
        src: BoundArg,
        dst: BoundArg,
        raw: bool,
    },
    Unarchive {
        src: BoundArg,
        dst: BoundArg,
        max_bytes: Option<BoundArg>,
    },
    CopyGit {
        rev: BoundArg,
        from: BoundArg,
        to: BoundArg,
        include_dirty: bool,
    },
    Workspace(oxdock_parser::WorkspaceTarget),
    InheritEnv {
        keys: Vec<String>,
    },
    IsolatedInheritEnv {
        keys: Vec<String>,
    },
    ReadLine {
        var: String,
    },
    Prompt {
        var: String,
        message: BoundArg,
        default: Option<BoundArg>,
    },
    Set {
        var: String,
        expr: BoundExpr,
    },
    Await {
        var: String,
    },
    Cancel {
        var: String,
    },
    /// Static-declaration marker: `TYPE` is collected before the run,
    /// so dispatch is a no-op and the kind carries zero payload (the
    /// `BoundStep` zero-speculative-fields invariant forbids cloning
    /// `name`/`target` strings nothing reads).
    TypeAlias,
    Copy {
        from_workspace: Option<oxdock_parser::WorkspaceTarget>,
        from_host: bool,
        to_host: bool,
        from: BoundArg,
        to: BoundArg,
    },
    RunExec {
        argv: Vec<BoundArg>,
    },
    ListAppend {
        list: String,
        item: BoundArg,
    },
    AssertEq {
        hash: Option<String>,
        actual: BoundAssertTarget,
        expected: Option<BoundArg>,
    },
    AssertNe {
        hash: Option<String>,
        actual: BoundAssertTarget,
        expected: Option<BoundArg>,
    },
    AssertContains {
        haystack: BoundAssertTarget,
        needle: BoundArg,
    },
    Expand {
        path: Option<BoundArg>,
        overrides: Vec<(String, BoundArg)>,
    },
    Bind {
        var: String,
        tag: TypeTag,
        /// Consulted clauses the tag depends on (bind-time snapshot):
        /// runtime trusts the prebound tag only when every clause
        /// holds (at least one site per `ImportAny`, liveness per
        /// `LocalAlias`). Empty for builtins and untyped defaults.
        deps: Vec<PreboundTagDep>,
        is_const: bool,
        expr: BoundExpr,
    },
    BindAwait {
        var: String,
        tag: TypeTag,
        /// Consulted clauses the tag depends on: runtime trusts the
        /// prebound tag only when every clause holds.
        deps: Vec<PreboundTagDep>,
        is_const: bool,
        task_var: String,
    },
    /// Capture bind: `LET $v: T = <cmd>` binds its header once by
    /// clone and its single command recursively, so the inner dispatches
    /// bound through `dispatch_bound_kind` with the carried raw command.
    /// Evaluation stays in the shared capture owner, byte-identical to raw.
    BindCapture {
        var: String,
        tag: TypeTag,
        /// Consulted clauses the tag depends on: runtime trusts the
        /// prebound tag only when every clause holds.
        deps: Vec<PreboundTagDep>,
        is_const: bool,
        cmd: Box<BoundStepKind>,
    },
    /// Async bind: `LET $var: TYPE = ASYNC { ... }` binds its
    /// header once by clone and its task body recursively, so the inner
    /// dispatches bound in the worker thread through `dispatch_bound_kind`
    /// with the carried raw body. Evaluation stays in the shared async
    /// owner, byte-identical to raw.
    BindAsync {
        var: String,
        tag: TypeTag,
        /// Consulted clauses the tag depends on: runtime trusts the
        /// prebound tag only when every clause holds.
        deps: Vec<PreboundTagDep>,
        is_const: bool,
        body: Vec<BoundStep>,
    },
    Break,
    Continue,
    Return {
        expr: BoundExpr,
    },
    /// Scoped body carrier: `ISOLATED` binds its body recursively, so
    /// inner leaves dispatch bound through `dispatch_bound_kind` with
    /// the carried raw slice. The first compound family; body-less
    /// leaves stay flat.
    Isolated {
        body: Vec<BoundStep>,
    },
    /// Loop carrier: `WHILE` binds its condition once (evaluation
    /// stays in the arg reader, byte-identical to raw) and its body
    /// recursively, so inner leaves dispatch bound through
    /// `dispatch_bound_kind` with the carried raw slice. The
    /// per-iteration scope frame rides the shared scoped runners, never
    /// a duplicated arm rule.
    While {
        cond: BoundExpr,
        body: Vec<BoundStep>,
    },
    /// Branch carrier: `IF` binds its head condition once and every
    /// branch body recursively, so inner leaves dispatch bound through
    /// `dispatch_bound_kind` with the carried raw slices. Branch
    /// selection stays in the shared handler owner, byte-identical to
    /// raw; each winning body runs through the shared scoped runners,
    /// never a duplicated frame rule.
    If {
        cond: BoundExpr,
        then_body: Vec<BoundStep>,
        else_ifs: Vec<BoundElseIf>,
        else_body: Option<Vec<BoundStep>>,
    },
    /// Loop carrier: `FOR` binds its head expression once (evaluation
    /// stays in the shared arg reader, byte-identical to raw), clones
    /// the loop-variable spellings once, and binds its body
    /// recursively, so inner leaves dispatch bound through
    /// `dispatch_bound_kind` with the carried raw slice. Enumeration, per-iteration declarations, and the
    /// `Break`-consumes / `Return`-propagates mapping stay in the
    /// shared handler owner; the per-iteration scope frame rides the
    /// same enter-plus-restore rule as raw, never a duplicated arm.
    For {
        key_var: Option<String>,
        key_tag: Option<TypeTag>,
        key_deps: Vec<PreboundTagDep>,
        var: String,
        var_tag: TypeTag,
        var_deps: Vec<PreboundTagDep>,
        in_expr: BoundExpr,
        body: Vec<BoundStep>,
    },
    /// Deadline carrier: `TIMEOUT` pre-lowers its duration once
    /// (resolution stays in the shared arg reader, byte-identical to
    /// raw) and binds its body recursively, so inner leaves dispatch
    /// bound through `dispatch_bound_kind` with the carried raw slice.
    /// Arming, scoped execution, and disarming stay in the shared handler owner, so
    /// the deadline lifecycle lives once no matter how many executors
    /// ride below; `Flow` propagates unexamined, exactly like raw.
    Timeout {
        duration: BoundArg,
        body: Vec<BoundStep>,
    },
    /// Failure carrier: `FAIL` pre-lowers its optional code plus
    /// message once (resolution stays in the shared arg readers,
    /// byte-identical to raw, and runs after the body exactly like
    /// raw) and binds its body recursively, so inner leaves dispatch
    /// bound through `dispatch_bound_kind` with the carried raw slice.
    /// The stdout reroute, body-first ordering, and exit path stay in the shared handler
    /// owner, so the failure lifecycle lives once no matter how many
    /// executors ride below; non-`Done` body flow returns before arg
    /// resolution, exactly like raw.
    Fail {
        code: Option<BoundArg>,
        message: Option<BoundArg>,
        body: Vec<BoundStep>,
    },
    /// Branch carrier: `SWITCH` binds its discriminant (when present)
    /// once and every arm (each `CASE` value list plus body, the
    /// `DEFAULT` body) recursively, so inner leaves dispatch bound
    /// through `dispatch_bound_kind` with the carried raw slices. Arm selection stays in the
    /// shared handler owner, byte-identical to raw; the winning body
    /// runs through the shared scoped runners, never a duplicated
    /// frame rule. `BREAK` is consumed into `Done` here so an
    /// enclosing loop never sees it; `CONTINUE` and `RETURN`
    /// propagate unexamined, exactly like raw.
    Switch {
        discriminant: Option<BoundExpr>,
        cases: Vec<BoundSwitchCase>,
        default_body: Option<Vec<BoundStep>>,
    },
    /// Stream-override wrapper: `WITH_IO` binds its single wrapped
    /// command recursively, so the inner dispatches bound through
    /// `dispatch_bound_kind` with the carried raw command. Bindings clone verbatim: pipe
    /// endpoints are runtime `$var` lookups against live state, never
    /// lowered. Stream resolution plus the terminal rule stay in the
    /// shared handler owner, byte-identical to raw; the inner runs
    /// through the bound single-kind dispatcher with the resolved
    /// streams, never a duplicated resolve. Assertion generation plus
    /// index ride the parent's, so wrapped asserts key the same windows
    /// as raw; `Flow` propagates unexamined, exactly like raw.
    WithIo {
        bindings: Vec<oxdock_parser::IoBinding>,
        cmd: Box<BoundStepKind>,
    },
    /// Statement call: `CALL` binds its name plus argument expressions
    /// once by clone (evaluation stays in the shared call owner,
    /// byte-identical to raw). The callee body dispatches bound when
    /// the definition stored one (all bound definitions do), else raw
    /// through the shared call owner with no second walk. The
    /// statement form discards the return value, exactly like raw.
    Call {
        name: String,
        args: Vec<BoundExpr>,
    },
    /// Whole-file import: `IMPORT ["path" AS ALIAS]` binds its path
    /// plus alias once by clone (resolution plus loading stay in the
    /// shared import owner, byte-identical to raw). Imported `FUNC`
    /// bodies resolve their bound mirrors through the retained bound
    /// steps, so nested bodies dispatch bound with no second walk.
    ImportFile {
        path: String,
        alias: String,
    },
    /// Harvest import: `IMPORT [[F FROM "path"]]` binds its path,
    /// optional alias, plus harvested func/type names once by clone
    /// (same shared owner, same bound-body reuse as the whole-file
    /// shape).
    ImportFuncs {
        path: String,
        alias: Option<String>,
        func_names: Vec<String>,
        type_names: Vec<String>,
    },
    /// Unexpanded block marker: `WITH_IO` with a bare bracket (no
    /// inner command) never reaches execution in valid scripts; the
    /// parser holds it transiently and the raw path fails closed with
    /// `dsl.eval.with_io_unexpanded`. The bound shape clones its
    /// bindings verbatim and fails closed through the same shared
    /// owner, byte-identical to raw.
    WithIoBlock {
        bindings: Vec<oxdock_parser::IoBinding>,
    },
    /// Fire-and-forget spawn: `ASYNC` binds its body recursively, so
    /// the inner dispatches bound in the worker thread through
    /// `dispatch_bound_kind` with the carried raw body. Evaluation stays in the shared
    /// spawn owner, byte-identical to raw: keepers, state fork, and
    /// the flow-crosses-async mapping live once.
    AsyncBlock {
        body: Vec<BoundStep>,
    },
    /// Sealed remote body: `REMOTE` binds its header (target plus
    /// declared vars plus env names) once by clone and its body
    /// recursively, so the inner dispatches bound in guest mode. Host-mode
    /// shipping renders the prerendered guest text plus the pre-lowered
    /// transfer declarations, never raw steps.
    RemoteBlock {
        target: String,
        vars: Vec<String>,
        env: Vec<String>,
        body: Vec<BoundStep>,
        wrapped_text: String,
        transfers: Vec<BoundTransferDecl>,
    },
    /// Function definition: `FUNC` binds its header (name plus
    /// prebound param tags plus prebound return tag plus async flag)
    /// once and its body recursively, so the inner dispatches bound
    /// at call time. Definition stores the bound body for dispatch;
    /// runtime trusts the prebound tags only via the gate, never
    /// re-resolving spellings. Docs ride parser-only and never lower.
    FuncDef {
        name: String,
        params: Vec<BoundFuncParam>,
        return_tag: TypeTag,
        return_deps: Vec<PreboundTagDep>,
        is_async: bool,
        body: Vec<BoundStep>,
    },
    /// Bare-block scope frame: flat markers fold here through the
    /// same stack owner, so the driver pushes one mapped scope
    /// around the body instead of counting flat markers. The outer
    /// carries the opener site with no guard; each inner leaf carries
    /// its own site and guard. Keeper, needles, and error spans key
    /// by raw position in depth-first leaf order, which matches raw
    /// order by construction.
    Block {
        body: Vec<BoundStep>,
    },
}

/// One prebound function parameter: source name plus resolved tag
/// plus consulted clauses plus optional flag. Runtime trusts the tag
/// only when every clause holds, else fails closed.
#[derive(Debug, Clone)]
pub struct BoundFuncParam {
    pub name: String,
    pub tag: TypeTag,
    pub deps: Vec<PreboundTagDep>,
    pub optional: bool,
}

/// One pre-lowered remote transfer declaration: the bound mirror of
/// `remote::TransferDecl` with `from`/`to` pre-lowered once. Host-mode
/// shipping resolves them under their declaring site, so dead-branch
/// best-effort and unconditional fail-fast agree with the raw walk
/// without naming `Arg`.
#[derive(Debug, Clone)]
pub struct BoundTransferDecl {
    pub from_host: bool,
    pub unconditional: bool,
    pub from: BoundArg,
    pub to: BoundArg,
    pub from_workspace: Option<oxdock_types::WorkspaceTarget>,
    pub site: DefSite,
}

impl BoundStep {
    /// Single needle-sync owner for the bound loop: bound
    /// env-mutating leaves keep the raw needle rule, every other
    /// leaf skips it. A new leaf adds one arm here, never a restated
    /// `matches!` at the dispatch site.
    pub(crate) fn sync_env_needles(&self) -> bool {
        match &self.kind {
            BoundStepKind::Echo(_)
            | BoundStepKind::EchoStderr(_)
            | BoundStepKind::Run(_)
            | BoundStepKind::Workdir(_)
            | BoundStepKind::Mkdir(_)
            | BoundStepKind::Exit(_)
            | BoundStepKind::Sleep { .. }
            | BoundStepKind::Write { .. }
            | BoundStepKind::Append { .. }
            | BoundStepKind::SetExecutable(_)
            | BoundStepKind::AppendLine { .. }
            | BoundStepKind::Remove { .. }
            | BoundStepKind::Install { .. }
            | BoundStepKind::Symlink { .. }
            | BoundStepKind::Ls(_)
            | BoundStepKind::Read(_)
            | BoundStepKind::Archive { .. }
            | BoundStepKind::Unarchive { .. }
            | BoundStepKind::CopyGit { .. }
            | BoundStepKind::Workspace(_)
            | BoundStepKind::ReadLine { .. }
            | BoundStepKind::Prompt { .. }
            | BoundStepKind::Set { .. }
            | BoundStepKind::Await { .. }
            | BoundStepKind::Cancel { .. }
            | BoundStepKind::TypeAlias
            | BoundStepKind::Copy { .. }
            | BoundStepKind::RunExec { .. }
            | BoundStepKind::ListAppend { .. }
            | BoundStepKind::AssertEq { .. }
            | BoundStepKind::AssertNe { .. }
            | BoundStepKind::AssertContains { .. }
            | BoundStepKind::Expand { .. }
            | BoundStepKind::Bind { .. }
            | BoundStepKind::BindAwait { .. }
            | BoundStepKind::BindCapture { .. }
            | BoundStepKind::BindAsync { .. }
            | BoundStepKind::Break
            | BoundStepKind::Continue
            | BoundStepKind::Return { .. }
            | BoundStepKind::Isolated { .. }
            | BoundStepKind::While { .. }
            | BoundStepKind::If { .. }
            | BoundStepKind::For { .. }
            | BoundStepKind::Timeout { .. }
            | BoundStepKind::Fail { .. }
            | BoundStepKind::Switch { .. }
            | BoundStepKind::WithIo { .. }
            | BoundStepKind::Call { .. }
            | BoundStepKind::ImportFile { .. }
            | BoundStepKind::ImportFuncs { .. }
            | BoundStepKind::WithIoBlock { .. }
            | BoundStepKind::AsyncBlock { .. }
            | BoundStepKind::RemoteBlock { .. }
            | BoundStepKind::FuncDef { .. }
            | BoundStepKind::Block { .. } => false,
            BoundStepKind::Env { .. }
            | BoundStepKind::InheritEnv { .. }
            | BoundStepKind::IsolatedInheritEnv { .. } => true,
        }
    }
}

/// Single lowering owner for one command argument: `String`
/// fragments pre-lower once, `Parts` lower per fragment, `Expr`
/// lowers once through `lower_bound_expr`. Infallible: lowering
/// never fails, so the binder gains no new fail-closed paths here.
pub(crate) fn lower_bound_arg(
    arg: &Arg,
    binds: &[BoundBind],
    cursor: &mut HashMap<(DefSite, String, u8), usize>,
    dead: bool,
) -> BoundArg {
    match arg {
        Arg::String(text, _) => BoundArg::Template(lower_inline_template(text)),
        Arg::Parts(parts) => BoundArg::Parts(
            parts
                .iter()
                .map(|part| match part {
                    ArgPart::Text(text, _) => BoundArgPart::Text(lower_inline_template(text)),
                    ArgPart::Expr(expr) => {
                        BoundArgPart::Expr(lower_bound_expr(expr, binds, cursor, dead))
                    }
                })
                .collect(),
        ),
        Arg::Expr(expr) => BoundArg::Expr(lower_bound_expr(expr, binds, cursor, dead)),
    }
}

/// One pre-lowered assertion target: the bound mirror of
/// `oxdock_parser::AssertTarget`. `Value` carries the pre-bound
/// operand (a `$var` holding a `PIPE` still peeks its backend bytes
/// at runtime, exactly like raw); stream markers ride verbatim.
#[derive(Debug, Clone)]
pub enum BoundAssertTarget {
    Value(BoundArg),
    Stdout,
    Stderr,
}

/// Single lowering owner for one assertion target: values pre-lower
/// via `lower_bound_arg`, stream markers ride verbatim.
pub(crate) fn lower_bound_assert_target(
    target: &oxdock_parser::AssertTarget,
    binds: &[BoundBind],
    cursor: &mut HashMap<(DefSite, String, u8), usize>,
    dead: bool,
) -> BoundAssertTarget {
    match target {
        oxdock_parser::AssertTarget::Value(arg) => {
            BoundAssertTarget::Value(lower_bound_arg(arg, binds, cursor, dead))
        }
        oxdock_parser::AssertTarget::Stdout => BoundAssertTarget::Stdout,
        oxdock_parser::AssertTarget::Stderr => BoundAssertTarget::Stderr,
    }
}

/// Single lowering owner for flat steps: fold once through
/// `closure::lower_blocks` (the single `scope_enter` / `scope_exit`
/// reader), then map the folded tree below. Depth-first leaf order
/// matches raw order by construction, so the driver maps keeper,
/// needles, and error spans by raw cursor with no stored index.
/// Creates a fresh per-unit `(site, name)` cursor so repeated
/// `(0, 0)` declarations consume bind rows in walk order.
pub(crate) fn lower_bound_steps(
    steps: &[oxdock_parser::Step],
    binds: &[BoundBind],
    dead: bool,
) -> Vec<BoundStep> {
    let mut cursor: HashMap<(DefSite, String, u8), usize> = HashMap::new();
    lower_bound_steps_with_cursor(steps, binds, &mut cursor, dead)
}

/// Cursor-sharing half of `lower_bound_steps`: nested bodies reuse
/// the caller's cursor so sibling `(0, 0)` declarations across
/// depths consume distinct rows in walk order.
pub(crate) fn lower_bound_steps_with_cursor(
    steps: &[oxdock_parser::Step],
    binds: &[BoundBind],
    cursor: &mut HashMap<(DefSite, String, u8), usize>,
    dead: bool,
) -> Vec<BoundStep> {
    lower_bound_from_lowered(&super::closure::lower_blocks(steps), binds, cursor, dead)
}

/// Folded-tree map behind `lower_bound_steps`: one leaf per
/// `LoweredStep::Leaf` (site plus guard plus kind), one `Block`
/// frame per `LoweredStep::Block` (folded site plus folded guard,
/// body recursed). Carries the folded guard verbatim
/// (`lower_blocks` never emits guarded blocks today; synthetic
/// trees may). `dead` mirrors the bind walk's skip rule
/// (`step_live` for leaves, unsatisfiable block guards for
/// frames): binds under dead frames have no rows, so they lower
/// with the unreachable `Any` tag instead of failing the row
/// lookup. Dead steps never dispatch (the driver checks guards
/// first), so the placeholder never binds. `cursor` shares the
/// per-unit `(site, name)` consumption across depths.
fn lower_bound_from_lowered(
    lowered: &[LoweredStep],
    binds: &[BoundBind],
    cursor: &mut HashMap<(DefSite, String, u8), usize>,
    dead: bool,
) -> Vec<BoundStep> {
    lowered
        .iter()
        .map(|node| match node {
            LoweredStep::Leaf(step) => {
                let site = def_site_from_step(step);
                let leaf_dead = dead || !step_live(step);
                BoundStep {
                    site,
                    guard: step.guard.clone(),
                    kind: lower_bound_kind(&step.kind, site, binds, cursor, leaf_dead),
                }
            }
            LoweredStep::Block { guard, body, site } => {
                let frame_dead = dead
                    || guard
                        .as_ref()
                        .is_some_and(|g| !oxdock_parser::guard_satisfiable(g));
                BoundStep {
                    site: *site,
                    guard: guard.clone(),
                    kind: BoundStepKind::Block {
                        body: lower_bound_from_lowered(body, binds, cursor, frame_dead),
                    },
                }
            }
        })
        .collect()
}

/// Leaf count for the bound tree: single owner for the
/// length-divergence tripwire, so the driver fails closed when the
/// folded leaf count disagrees with the raw slice length. Blocks
/// recurse, leaves count one.
pub(crate) fn bound_leaf_count(bound: &[BoundStep]) -> usize {
    bound
        .iter()
        .map(|step| match &step.kind {
            BoundStepKind::Block { body } => bound_leaf_count(body),
            _ => 1,
        })
        .sum()
}

/// Bare module marker over the bound tree: the same sentinel the
/// parser owns, projected without naming `StepKind`. Single owner
/// so bound visible numbers cannot drift from raw.
pub(crate) fn bound_bare_module_marker(kind: &BoundStepKind) -> Option<&str> {
    match kind {
        BoundStepKind::ImportFuncs {
            path,
            alias,
            func_names,
            type_names,
        } if alias.is_none() && func_names.is_empty() && type_names.is_empty() => {
            Some(path.as_str())
        }
        _ => None,
    }
}

/// User-visible step number over a bound slice: bare module markers
/// never count, mirroring `visible_step_number`. Single owner so
/// runtime and static checks agree without naming raw slices.
pub(crate) fn bound_visible_step_number(bound: &[BoundStep], idx: usize) -> usize {
    if idx >= bound_leaf_count(bound) {
        return idx + 1;
    }
    let mut count = 0usize;
    for (flat, step) in bound_flat_steps(bound).enumerate() {
        if flat > idx {
            break;
        }
        if bound_bare_module_marker(&step.kind).is_none() {
            count += 1;
        }
    }
    count.max(1)
}

/// Flat leaf iterator over the bound tree in driver order.
/// Public owner so pre-registration, needle sync, and visible
/// numbers share one traversal without naming `Block` frames.
pub(crate) fn bound_flat_steps(bound: &[BoundStep]) -> impl Iterator<Item = &BoundStep> {
    BoundFlatIter::new(bound)
}

/// Depth-first leaf iterator over the bound tree in driver order:
/// `Block` frames recurse, leaves yield in raw order. Single owner
/// so visible numbers and driver order cannot disagree.
struct BoundFlatIter<'a> {
    stack: Vec<std::slice::Iter<'a, BoundStep>>,
}

impl<'a> BoundFlatIter<'a> {
    fn new(root: &'a [BoundStep]) -> Self {
        Self {
            stack: vec![root.iter()],
        }
    }
}

impl<'a> Iterator for BoundFlatIter<'a> {
    type Item = &'a BoundStep;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let top = self.stack.last_mut()?;
            match top.next() {
                None => {
                    self.stack.pop();
                }
                Some(step) => {
                    if let BoundStepKind::Block { body } = &step.kind {
                        self.stack.push(body.iter());
                        continue;
                    }
                    return Some(step);
                }
            }
        }
    }
}

/// Whether a bound body can publish a value: true when any step in
/// its own scope is a `RETURN`. Mirrors `body_returns_value`
/// without naming `Step`. Nested `FUNC` and nested `ASYNC` never
/// count, bare `Call` and bare `IMPORT` discard.
pub(crate) fn bound_body_returns_value(bound: &[BoundStep]) -> bool {
    bound
        .iter()
        .any(|step| bound_step_returns_value(&step.kind))
}

fn bound_step_returns_value(kind: &BoundStepKind) -> bool {
    match kind {
        BoundStepKind::Return { .. } => true,
        BoundStepKind::WithIo { cmd, .. } => bound_step_returns_value(cmd),
        BoundStepKind::Block { body }
        | BoundStepKind::For { body, .. }
        | BoundStepKind::While { body, .. }
        | BoundStepKind::Timeout { body, .. }
        | BoundStepKind::Isolated { body } => bound_body_returns_value(body),
        BoundStepKind::If {
            then_body,
            else_ifs,
            else_body,
            ..
        } => {
            bound_body_returns_value(then_body)
                || else_ifs
                    .iter()
                    .any(|branch| bound_body_returns_value(&branch.body))
                || else_body
                    .as_ref()
                    .is_some_and(|body| bound_body_returns_value(body))
        }
        BoundStepKind::Switch {
            cases,
            default_body,
            ..
        } => {
            cases
                .iter()
                .any(|case| bound_body_returns_value(&case.body))
                || default_body
                    .as_ref()
                    .is_some_and(|body| bound_body_returns_value(body))
        }
        BoundStepKind::Echo(_)
        | BoundStepKind::EchoStderr(_)
        | BoundStepKind::Env { .. }
        | BoundStepKind::Run(_)
        | BoundStepKind::Workdir(_)
        | BoundStepKind::Mkdir(_)
        | BoundStepKind::Exit(_)
        | BoundStepKind::Sleep { .. }
        | BoundStepKind::Write { .. }
        | BoundStepKind::Append { .. }
        | BoundStepKind::SetExecutable(_)
        | BoundStepKind::AppendLine { .. }
        | BoundStepKind::Remove { .. }
        | BoundStepKind::Install { .. }
        | BoundStepKind::Symlink { .. }
        | BoundStepKind::Ls(_)
        | BoundStepKind::Read(_)
        | BoundStepKind::Archive { .. }
        | BoundStepKind::Unarchive { .. }
        | BoundStepKind::CopyGit { .. }
        | BoundStepKind::Workspace(_)
        | BoundStepKind::InheritEnv { .. }
        | BoundStepKind::IsolatedInheritEnv { .. }
        | BoundStepKind::ReadLine { .. }
        | BoundStepKind::Prompt { .. }
        | BoundStepKind::Set { .. }
        | BoundStepKind::Await { .. }
        | BoundStepKind::Cancel { .. }
        | BoundStepKind::TypeAlias
        | BoundStepKind::Copy { .. }
        | BoundStepKind::RunExec { .. }
        | BoundStepKind::Fail { .. }
        | BoundStepKind::ListAppend { .. }
        | BoundStepKind::AssertEq { .. }
        | BoundStepKind::AssertNe { .. }
        | BoundStepKind::AssertContains { .. }
        | BoundStepKind::Expand { .. }
        | BoundStepKind::Bind { .. }
        | BoundStepKind::BindAwait { .. }
        | BoundStepKind::BindCapture { .. }
        | BoundStepKind::BindAsync { .. }
        | BoundStepKind::Break
        | BoundStepKind::Continue
        | BoundStepKind::Call { .. }
        | BoundStepKind::ImportFile { .. }
        | BoundStepKind::ImportFuncs { .. }
        | BoundStepKind::WithIoBlock { .. }
        | BoundStepKind::AsyncBlock { .. }
        | BoundStepKind::RemoteBlock { .. }
        | BoundStepKind::FuncDef { .. } => false,
    }
}

/// Collect remote transfer declarations from an already lowered
/// bound body: clones `from`/`to` `BoundArg`s directly instead of
/// re-walking raw steps, so no second lowering pass and no cursor
/// desync. Skips statically dead guards and literal-false `IF`
/// branches, mirroring the walk skip, so dead transfers emit no
/// rows. `guarded` tracks whether any ancestor carries a guard:
/// nested bodies are always conditional (`unconditional = false`).
pub(crate) fn collect_bound_transfer_decls_from_bound(
    body: &[BoundStep],
) -> Vec<BoundTransferDecl> {
    fn visit_kind(
        kind: &BoundStepKind,
        site: DefSite,
        guarded: bool,
        out: &mut Vec<BoundTransferDecl>,
    ) {
        if let BoundStepKind::Copy {
            from_workspace,
            from_host,
            to_host,
            from,
            to,
        } = kind
            && (*from_host || *to_host)
        {
            out.push(BoundTransferDecl {
                from_host: *from_host,
                unconditional: !guarded,
                from: from.clone(),
                to: to.clone(),
                from_workspace: from_workspace.clone(),
                site,
            });
        }
        match kind {
            BoundStepKind::If {
                cond,
                then_body,
                else_ifs,
                else_body,
            } => {
                let cond_dead = matches!(
                    cond,
                    BoundExpr::Literal(value) if value.as_bool() == Some(false)
                );
                if !cond_dead {
                    for step in then_body {
                        visit_step(step, true, out);
                    }
                }
                for branch in else_ifs {
                    let branch_dead = matches!(
                        &branch.cond,
                        BoundExpr::Literal(value) if value.as_bool() == Some(false)
                    );
                    if !branch_dead {
                        for step in &branch.body {
                            visit_step(step, true, out);
                        }
                    }
                }
                if let Some(body) = else_body {
                    for step in body {
                        visit_step(step, true, out);
                    }
                }
            }
            BoundStepKind::Switch {
                cases,
                default_body,
                ..
            } => {
                for case in cases {
                    for step in &case.body {
                        visit_step(step, true, out);
                    }
                }
                if let Some(body) = default_body {
                    for step in body {
                        visit_step(step, true, out);
                    }
                }
            }
            BoundStepKind::For { body, .. }
            | BoundStepKind::While { body, .. }
            | BoundStepKind::Timeout { body, .. }
            | BoundStepKind::Fail { body, .. }
            | BoundStepKind::Isolated { body }
            | BoundStepKind::AsyncBlock { body }
            | BoundStepKind::RemoteBlock { body, .. }
            | BoundStepKind::FuncDef { body, .. } => {
                for step in body {
                    visit_step(step, true, out);
                }
            }
            BoundStepKind::Block { body } => {
                for step in body {
                    visit_step(step, guarded, out);
                }
            }
            BoundStepKind::WithIo { cmd, .. } => visit_kind(cmd, site, true, out),
            BoundStepKind::BindCapture { cmd, .. } => visit_kind(cmd, site, true, out),
            BoundStepKind::BindAsync { body, .. } => {
                for step in body {
                    visit_step(step, true, out);
                }
            }
            BoundStepKind::Bind {
                expr: BoundExpr::Block(block_body),
                ..
            } => {
                for step in block_body {
                    visit_step(step, true, out);
                }
            }
            BoundStepKind::Bind { .. } | BoundStepKind::BindAwait { .. } => {}
            _ => {}
        }
    }
    fn visit_step(step: &BoundStep, parent_guarded: bool, out: &mut Vec<BoundTransferDecl>) {
        if step
            .guard
            .as_ref()
            .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
        {
            return;
        }
        visit_kind(
            &step.kind,
            step.site,
            parent_guarded || step.guard.is_some(),
            out,
        );
    }
    let mut out = Vec::new();
    for step in body {
        visit_step(step, false, &mut out);
    }
    out
}

/// Single tag owner for bound declaration lowering: the bind-time
/// `BoundBind` row at this exact definition site names the resolved
/// tag plus the consulted clauses, so `BoundStepKind::Bind` and its
/// siblings carry no spelling string for runtime to re-resolve.
/// `(site, name)` rows repeat on synthetic `(0, 0)` steps, so the
/// per-unit `cursor` consumes the next unconsumed row for the key
/// in walk order: the walk pushes in the same depth-first order
/// the lowering consumes (inner bodies before the outer header),
/// so repeats resolve to distinct rows instead of colliding on the
/// first. Only `is_bind` rows serve this lookup (`For` headers and
/// untyped reads share the same key space). Panics when no row
/// covers a live site: production always lowers through
/// `bind_program` (whose walk binds every live declaration,
/// including direct value-block bodies), so a miss means a caller
/// lowered past the binder, which must fail loudly, never as `Any`.
/// Dead sites (statically unsatisfiable guards, which the walk
/// skips) lower with the unreachable `Any` tag and no deps: the
/// driver checks guards before dispatch, so dead tags never bind.
/// `dead` must mirror the walk's `step_live` skip rule at the call
/// site, or live and dead tags disagree.
fn bind_tag_for_site(
    binds: &[BoundBind],
    site: DefSite,
    var: &str,
    cursor: &mut HashMap<(DefSite, String, u8), usize>,
    dead: bool,
) -> (TypeTag, Vec<PreboundTagDep>) {
    if dead {
        return (TypeTag::Any, Vec::new());
    }
    let stripped = oxdock_parser::strip_sigil(var);
    let key = (site, stripped.to_string(), 0u8);
    let seen = cursor.get(&key).copied().unwrap_or(0);
    let mut skipped = 0usize;
    for row in binds.iter().filter(|b| b.is_bind) {
        if row.site == key.0 && row.name == key.1 {
            if skipped == seen {
                cursor.insert(key, seen.saturating_add(1));
                return (row.tag.clone(), row.deps.clone());
            }
            skipped = skipped.saturating_add(1);
        }
    }
    panic!(
        "bound lowering missing bind for `{stripped}` at {site:?}: lower through bind_program so binds cover every declaration site"
    )
}

/// Single tag owner for `FOR` header lowering: the bind-time
/// `BoundBind` row with `is_for` at this exact definition site
/// names the resolved tag plus consulted clauses, so
/// `BoundStepKind::For` carries no spelling string for runtime
/// to re-resolve. Cursor key carries `1` for the `is_for`
/// family, so `Bind` (`0`), `For` (`1`), and `Func` (`2`, `3`)
/// rows with the same `(site, name)` consume independently.
/// Panics like `bind_tag_for_site` when no row covers a live
/// typed site.
fn for_tag_for_site(
    binds: &[BoundBind],
    site: DefSite,
    var: &str,
    cursor: &mut HashMap<(DefSite, String, u8), usize>,
    dead: bool,
) -> (TypeTag, Vec<PreboundTagDep>) {
    if dead {
        return (TypeTag::Any, Vec::new());
    }
    let stripped = oxdock_parser::strip_sigil(var);
    let key = (site, stripped.to_string(), 1u8);
    let seen = cursor.get(&key).copied().unwrap_or(0);
    let mut skipped = 0usize;
    for row in binds.iter().filter(|b| b.is_for) {
        if row.site == key.0 && row.name == key.1 {
            if skipped == seen {
                cursor.insert(key, seen.saturating_add(1));
                return (row.tag.clone(), row.deps.clone());
            }
            skipped = skipped.saturating_add(1);
        }
    }
    panic!(
        "bound lowering missing for header for `{stripped}` at {site:?}: lower through bind_program so binds cover every declaration site"
    )
}

/// Single tag owner for `FUNC` param lowering: the bind-time
/// `BoundBind` row with `is_func` at this exact definition site
/// names the resolved param tag plus consulted clauses, so
/// `BoundStepKind::FuncDef` carries no spelling string for runtime
/// to re-resolve. Cursor key carries `2`, so `Bind` (`0`),
/// `For` (`1`), and return (`3`) rows consume independently.
fn func_param_tag_for_site(
    binds: &[BoundBind],
    site: DefSite,
    var: &str,
    cursor: &mut HashMap<(DefSite, String, u8), usize>,
    dead: bool,
) -> (TypeTag, Vec<PreboundTagDep>) {
    if dead {
        return (TypeTag::Any, Vec::new());
    }
    let stripped = oxdock_parser::strip_sigil(var);
    let key = (site, stripped.to_string(), 2u8);
    let seen = cursor.get(&key).copied().unwrap_or(0);
    let mut skipped = 0usize;
    for row in binds.iter().filter(|b| b.is_func) {
        if row.site == key.0 && row.name == key.1 {
            if skipped == seen {
                cursor.insert(key, seen.saturating_add(1));
                return (row.tag.clone(), row.deps.clone());
            }
            skipped = skipped.saturating_add(1);
        }
    }
    panic!(
        "bound lowering missing func param for `{stripped}` at {site:?}: lower through bind_program so binds cover every declaration site"
    )
}

/// Single tag owner for `FUNC` return lowering: the bind-time
/// `BoundBind` row with `is_func` at this exact definition site
/// and synthetic return name carries the resolved return tag plus
/// consulted clauses. Cursor key carries `3`.
fn func_return_tag_for_site(
    binds: &[BoundBind],
    site: DefSite,
    func_name: &str,
    cursor: &mut HashMap<(DefSite, String, u8), usize>,
    dead: bool,
) -> (TypeTag, Vec<PreboundTagDep>) {
    if dead {
        return (TypeTag::Any, Vec::new());
    }
    let key = (site, func_return_row_name(func_name), 3u8);
    let seen = cursor.get(&key).copied().unwrap_or(0);
    let mut skipped = 0usize;
    for row in binds.iter().filter(|b| b.is_func) {
        if row.site == key.0 && row.name == key.1 {
            if skipped == seen {
                cursor.insert(key, seen.saturating_add(1));
                return (row.tag.clone(), row.deps.clone());
            }
            skipped = skipped.saturating_add(1);
        }
    }
    panic!(
        "bound lowering missing func return for `{func_name}` at {site:?}: lower through bind_program so binds cover every declaration site"
    )
}

/// Synthetic bind-row name for a `FUNC` return: namespaced so it can
/// never collide with a param or variable bind row at the same site.
pub(crate) fn func_return_row_name(func_name: &str) -> String {
    format!("{func_name}::\0return")
}

/// Single kind-structure owner for the lowering walk: one `StepKind`
/// in, one `BoundStepKind` out. Top-level steps ride it per step;
/// single-command wrappers (`WITH_IO`) ride it for the wrapped
/// command, so the wrapped structure lowers through the same owner
/// and bound stays 1:1 with raw at every depth with no second walk.
/// Test-only single-step pins ride it directly to lower one hand-built
/// kind for `dispatch_bound_kind`.
pub(crate) fn lower_bound_kind(
    kind: &StepKind,
    site: DefSite,
    binds: &[BoundBind],
    cursor: &mut HashMap<(DefSite, String, u8), usize>,
    dead: bool,
) -> BoundStepKind {
    match kind {
        StepKind::Echo(arg) => BoundStepKind::Echo(lower_bound_arg(arg, binds, cursor, dead)),
        StepKind::EchoStderr(arg) => {
            BoundStepKind::EchoStderr(lower_bound_arg(arg, binds, cursor, dead))
        }
        StepKind::Env { key, value } => BoundStepKind::Env {
            key: key.clone(),
            value: lower_bound_arg(value, binds, cursor, dead),
        },
        StepKind::Run(arg) => BoundStepKind::Run(lower_bound_arg(arg, binds, cursor, dead)),
        StepKind::Workdir(arg) => BoundStepKind::Workdir(lower_bound_arg(arg, binds, cursor, dead)),
        StepKind::Mkdir(arg) => BoundStepKind::Mkdir(lower_bound_arg(arg, binds, cursor, dead)),
        StepKind::Exit(arg) => BoundStepKind::Exit(lower_bound_arg(arg, binds, cursor, dead)),
        StepKind::Sleep { duration } => BoundStepKind::Sleep {
            duration: lower_bound_arg(duration, binds, cursor, dead),
        },
        StepKind::Write { path, contents } => BoundStepKind::Write {
            path: lower_bound_arg(path, binds, cursor, dead),
            contents: contents
                .as_ref()
                .map(|a| lower_bound_arg(a, binds, cursor, dead)),
        },
        StepKind::Append { path, contents } => BoundStepKind::Append {
            path: lower_bound_arg(path, binds, cursor, dead),
            contents: contents
                .as_ref()
                .map(|a| lower_bound_arg(a, binds, cursor, dead)),
        },
        StepKind::SetExecutable { path } => {
            BoundStepKind::SetExecutable(lower_bound_arg(path, binds, cursor, dead))
        }
        StepKind::AppendLine { path, contents } => BoundStepKind::AppendLine {
            path: lower_bound_arg(path, binds, cursor, dead),
            contents: lower_bound_arg(contents, binds, cursor, dead),
        },
        StepKind::Remove { path, recursive } => BoundStepKind::Remove {
            path: lower_bound_arg(path, binds, cursor, dead),
            recursive: *recursive,
        },
        StepKind::Install { from, to } => BoundStepKind::Install {
            from: lower_bound_arg(from, binds, cursor, dead),
            to: lower_bound_arg(to, binds, cursor, dead),
        },
        StepKind::Symlink {
            from_workspace,
            from,
            to,
        } => BoundStepKind::Symlink {
            from_workspace: from_workspace.clone(),
            from: lower_bound_arg(from, binds, cursor, dead),
            to: lower_bound_arg(to, binds, cursor, dead),
        },
        StepKind::Ls(arg) => BoundStepKind::Ls(
            arg.as_ref()
                .map(|a| lower_bound_arg(a, binds, cursor, dead)),
        ),
        StepKind::Read(arg) => BoundStepKind::Read(
            arg.as_ref()
                .map(|a| lower_bound_arg(a, binds, cursor, dead)),
        ),
        StepKind::Archive { src, dst, raw } => BoundStepKind::Archive {
            src: lower_bound_arg(src, binds, cursor, dead),
            dst: lower_bound_arg(dst, binds, cursor, dead),
            raw: *raw,
        },
        StepKind::Unarchive {
            src,
            dst,
            max_bytes,
        } => BoundStepKind::Unarchive {
            src: lower_bound_arg(src, binds, cursor, dead),
            dst: lower_bound_arg(dst, binds, cursor, dead),
            max_bytes: max_bytes
                .as_ref()
                .map(|a| lower_bound_arg(a, binds, cursor, dead)),
        },
        StepKind::CopyGit {
            rev,
            from,
            to,
            include_dirty,
        } => BoundStepKind::CopyGit {
            rev: lower_bound_arg(rev, binds, cursor, dead),
            from: lower_bound_arg(from, binds, cursor, dead),
            to: lower_bound_arg(to, binds, cursor, dead),
            include_dirty: *include_dirty,
        },
        StepKind::Workspace(target) => BoundStepKind::Workspace(target.clone()),
        StepKind::InheritEnv { keys } => BoundStepKind::InheritEnv { keys: keys.clone() },
        StepKind::IsolatedInheritEnv { keys } => {
            BoundStepKind::IsolatedInheritEnv { keys: keys.clone() }
        }
        StepKind::ReadLine { var } => BoundStepKind::ReadLine { var: var.clone() },
        StepKind::Prompt {
            var,
            message,
            default,
        } => BoundStepKind::Prompt {
            var: var.clone(),
            message: lower_bound_arg(message, binds, cursor, dead),
            default: default
                .as_ref()
                .map(|a| lower_bound_arg(a, binds, cursor, dead)),
        },
        StepKind::Set { var, expr } => BoundStepKind::Set {
            var: var.clone(),
            expr: lower_bound_expr(expr, binds, cursor, dead),
        },
        StepKind::Await { var } => BoundStepKind::Await { var: var.clone() },
        StepKind::Cancel { var } => BoundStepKind::Cancel { var: var.clone() },
        StepKind::TypeAlias { .. } => BoundStepKind::TypeAlias,
        StepKind::Copy {
            from_workspace,
            from_host,
            to_host,
            from,
            to,
        } => BoundStepKind::Copy {
            from_workspace: from_workspace.clone(),
            from_host: *from_host,
            to_host: *to_host,
            from: lower_bound_arg(from, binds, cursor, dead),
            to: lower_bound_arg(to, binds, cursor, dead),
        },
        StepKind::RunExec { argv } => BoundStepKind::RunExec {
            argv: argv
                .iter()
                .map(|a| lower_bound_arg(a, binds, cursor, dead))
                .collect(),
        },
        StepKind::ListAppend { list, item } => BoundStepKind::ListAppend {
            list: list.clone(),
            item: lower_bound_arg(item, binds, cursor, dead),
        },
        StepKind::AssertEq {
            hash,
            actual,
            expected,
        } => BoundStepKind::AssertEq {
            hash: hash.clone(),
            actual: lower_bound_assert_target(actual, binds, cursor, dead),
            expected: expected
                .as_ref()
                .map(|a| lower_bound_arg(a, binds, cursor, dead)),
        },
        StepKind::AssertNe {
            hash,
            actual,
            expected,
        } => BoundStepKind::AssertNe {
            hash: hash.clone(),
            actual: lower_bound_assert_target(actual, binds, cursor, dead),
            expected: expected
                .as_ref()
                .map(|a| lower_bound_arg(a, binds, cursor, dead)),
        },
        StepKind::AssertContains { haystack, needle } => BoundStepKind::AssertContains {
            haystack: lower_bound_assert_target(haystack, binds, cursor, dead),
            needle: lower_bound_arg(needle, binds, cursor, dead),
        },
        StepKind::Expand { path, overrides } => BoundStepKind::Expand {
            path: path
                .as_ref()
                .map(|a| lower_bound_arg(a, binds, cursor, dead)),
            overrides: overrides
                .iter()
                .map(|(key, value)| (key.clone(), lower_bound_arg(value, binds, cursor, dead)))
                .collect(),
        },
        StepKind::Bind {
            var,
            decl_type: _,
            is_const,
            rhs,
        } => {
            match rhs {
                oxdock_parser::BindRhs::Expr(expr) => {
                    // Inner first: the walk binds child bodies before
                    // the outer header, so the cursor consumes inner
                    // rows before the outer row in the same order.
                    let lowered = lower_bound_expr(expr, binds, cursor, dead);
                    let (tag, deps) = bind_tag_for_site(binds, site, var, cursor, dead);
                    BoundStepKind::Bind {
                        var: var.clone(),
                        tag,
                        deps,
                        is_const: *is_const,
                        expr: lowered,
                    }
                }
                oxdock_parser::BindRhs::Await { task_var } => {
                    let (tag, deps) = bind_tag_for_site(binds, site, var, cursor, dead);
                    BoundStepKind::BindAwait {
                        var: var.clone(),
                        tag,
                        deps,
                        is_const: *is_const,
                        task_var: task_var.clone(),
                    }
                }
                oxdock_parser::BindRhs::Capture(cmd) => {
                    let lowered_cmd = lower_bound_kind(cmd, site, binds, cursor, dead);
                    let (tag, deps) = bind_tag_for_site(binds, site, var, cursor, dead);
                    BoundStepKind::BindCapture {
                        var: var.clone(),
                        tag,
                        deps,
                        is_const: *is_const,
                        cmd: Box::new(lowered_cmd),
                    }
                }
                // `Async` bodies lower recursively through the same
                // owner, so bound and raw stay 1:1 at every depth; the
                // worker thread dispatches the bound body while keeper
                // expiry, the returns-value walk, spans, and needles ride
                // the carried raw mirror. Inner first for cursor order.
                oxdock_parser::BindRhs::Async(body) => {
                    let lowered_body = lower_bound_steps_with_cursor(body, binds, cursor, dead);
                    let (tag, deps) = bind_tag_for_site(binds, site, var, cursor, dead);
                    BoundStepKind::BindAsync {
                        var: var.clone(),
                        tag,
                        deps,
                        is_const: *is_const,
                        body: lowered_body,
                    }
                }
            }
        }
        StepKind::Break => BoundStepKind::Break,
        StepKind::Continue => BoundStepKind::Continue,
        // `is_bare` is display-only (bare `RETURN` synthesizes
        // the empty-string `expr` at parse): raw dispatch
        // ignores it too, so the bound shape carries only the
        // evaluated payload, never a dead flag.
        StepKind::Return { expr, .. } => BoundStepKind::Return {
            expr: lower_bound_expr(expr, binds, cursor, dead),
        },
        // First recursive body: the inner slice lowers through
        // the same owner, so bound and raw stay 1:1 at every
        // depth and inner dispatch needs no second walk.
        StepKind::Isolated { body } => BoundStepKind::Isolated {
            body: lower_bound_steps_with_cursor(body, binds, cursor, dead),
        },
        // Second recursive body: the loop condition clones once
        // (evaluation stays in the shared arg reader,
        // byte-identical to raw) and the inner slice lowers
        // through the same owner, so bound and raw stay 1:1 at
        // every depth.
        StepKind::While { cond, body } => BoundStepKind::While {
            cond: expect_truthy(
                TruthinessContext::Condition,
                lower_bound_expr(cond, binds, cursor, dead),
            ),
            body: lower_bound_steps_with_cursor(body, binds, cursor, dead),
        },
        // Third recursive body: the head guard clones once and
        // every branch (each `ELSE IF` guard plus body, the
        // `ELSE` body) lowers through the same owner, so bound
        // and raw stay 1:1 at every depth. All step-level
        // expressions lower before any branch body, matching the
        // walk's all-exprs-then-queued-bodies order, so the
        // `(site, name)` cursor consumes `(0, 0)` repeats in walk
        // order.
        StepKind::If {
            cond,
            then_body,
            else_ifs,
            else_body,
        } => {
            let lowered_cond = expect_truthy(
                TruthinessContext::Condition,
                lower_bound_expr(cond, binds, cursor, dead),
            );
            let lowered_else_conds: Vec<BoundExpr> = else_ifs
                .iter()
                .map(|(guard, _)| {
                    expect_truthy(
                        TruthinessContext::Condition,
                        lower_bound_expr(guard, binds, cursor, dead),
                    )
                })
                .collect();
            let lowered_then = lower_bound_steps_with_cursor(then_body, binds, cursor, dead);
            let lowered_branches: Vec<BoundElseIf> = else_ifs
                .iter()
                .zip(lowered_else_conds)
                .map(|((_, body), lowered_guard)| BoundElseIf {
                    cond: lowered_guard,
                    body: lower_bound_steps_with_cursor(body, binds, cursor, dead),
                })
                .collect();
            let lowered_else = else_body
                .as_ref()
                .map(|body| lower_bound_steps_with_cursor(body, binds, cursor, dead));
            BoundStepKind::If {
                cond: lowered_cond,
                then_body: lowered_then,
                else_ifs: lowered_branches,
                else_body: lowered_else,
            }
        }
        // Fourth recursive body: the head expression clones once
        // (evaluation stays in the shared arg reader,
        // byte-identical to raw), the loop-variable spellings
        // clone once, and the body lowers through the same owner,
        // so bound and raw stay 1:1 at every depth.
        StepKind::For {
            key_var,
            key_type,
            var,
            var_type: _,
            in_expr,
            body,
        } => {
            // Prebound header tags: the walk resolved each spelling
            // once plus consulted clauses, so runtime trusts the tag
            // via the gate with no spelling re-resolve. Untyped keys
            // still consume their walk row to keep the cursor aligned,
            // but lower as `None` so runtime iterates positionally.
            // `in_expr` lowers before the header tags: it evaluates
            // in the enclosing scope before the header declares, so
            // `(0, 0)` nested headers inside `in_expr` consume before
            // the outer header, matching the walk order.
            let lowered_in = lower_bound_expr(in_expr, binds, cursor, dead);
            let (key_tag, key_deps) = match (key_var, key_type) {
                (Some(kv), Some(_)) => {
                    let (tag, deps) = for_tag_for_site(binds, site, kv, cursor, dead);
                    (Some(tag), deps)
                }
                (Some(kv), None) => {
                    if !dead {
                        let _ = for_tag_for_site(binds, site, kv, cursor, dead);
                    }
                    (None, Vec::new())
                }
                (None, _) => (None, Vec::new()),
            };
            let (var_tag, var_deps) = for_tag_for_site(binds, site, var, cursor, dead);
            BoundStepKind::For {
                key_var: key_var.clone(),
                key_tag,
                key_deps,
                var: var.clone(),
                var_tag,
                var_deps,
                in_expr: lowered_in,
                body: lower_bound_steps_with_cursor(body, binds, cursor, dead),
            }
        }
        // Fifth recursive body: the duration pre-lowers once
        // (resolution stays in the shared arg reader,
        // byte-identical to raw) and the body lowers through
        // the same owner, so bound and raw stay 1:1.
        StepKind::Timeout { duration, body } => BoundStepKind::Timeout {
            duration: lower_bound_arg(duration, binds, cursor, dead),
            body: lower_bound_steps_with_cursor(body, binds, cursor, dead),
        },
        // Sixth recursive body: the optional code plus message
        // pre-lower once (resolution stays in the shared arg
        // readers, byte-identical to raw) and the body lowers
        // through the same owner, so bound and raw stay 1:1.
        StepKind::Fail {
            code,
            message,
            body,
        } => BoundStepKind::Fail {
            code: code
                .as_ref()
                .map(|a| lower_bound_arg(a, binds, cursor, dead)),
            message: message
                .as_ref()
                .map(|a| lower_bound_arg(a, binds, cursor, dead)),
            body: lower_bound_steps_with_cursor(body, binds, cursor, dead),
        },
        // Seventh recursive body: the discriminant (when
        // present) clones once and every arm (each `CASE`
        // value list plus body, the `DEFAULT` body) lowers
        // through the same owner, so bound and raw stay 1:1
        // at every depth. Discriminant plus all case values
        // lower before any arm body, matching the walk's
        // all-exprs-then-queued-bodies order.
        StepKind::Switch {
            discriminant,
            cases,
            default_body,
        } => {
            let lowered_disc = discriminant
                .as_deref()
                .map(|e| lower_bound_expr(e, binds, cursor, dead));
            // Bare case values are conditions and take the bool
            // guard; with a discriminant they are equality operands
            // and lower unguarded.
            let bare_guard = discriminant.is_none();
            let lowered_case_values: Vec<Vec<BoundExpr>> = cases
                .iter()
                .map(|(values, _)| {
                    values
                        .iter()
                        .map(|e| {
                            let lowered = lower_bound_expr(e, binds, cursor, dead);
                            if bare_guard {
                                expect_truthy(TruthinessContext::Condition, lowered)
                            } else {
                                lowered
                            }
                        })
                        .collect()
                })
                .collect();
            let lowered_cases: Vec<BoundSwitchCase> = cases
                .iter()
                .zip(lowered_case_values)
                .map(|((_, body), values)| BoundSwitchCase {
                    values,
                    body: lower_bound_steps_with_cursor(body, binds, cursor, dead),
                })
                .collect();
            let lowered_default = default_body
                .as_ref()
                .map(|body| lower_bound_steps_with_cursor(body, binds, cursor, dead));
            BoundStepKind::Switch {
                discriminant: lowered_disc,
                cases: lowered_cases,
                default_body: lowered_default,
            }
        }
        // Eighth single-command wrapper: the bindings clone
        // verbatim (pipe endpoints resolve against live state
        // at dispatch, never lowered) and the wrapped command
        // lowers through the same kind owner, so bound and raw
        // stay 1:1 with no second walk.
        StepKind::WithIo { bindings, cmd } => BoundStepKind::WithIo {
            bindings: bindings.clone(),
            cmd: Box::new(lower_bound_kind(cmd, site, binds, cursor, dead)),
        },
        // Ninth statement leaf: the name plus argument expressions
        // clone once (evaluation stays in the shared call owner,
        // byte-identical to raw); the callee body dispatches bound
        // when the definition stored one.
        StepKind::Call { name, args } => BoundStepKind::Call {
            name: name.clone(),
            args: args
                .iter()
                .map(|e| lower_bound_expr(e, binds, cursor, dead))
                .collect(),
        },
        // Tenth import leaf: the path plus alias clone once
        // (resolution plus loading stay in the shared import
        // owner, byte-identical to raw); imported `FUNC` bodies
        // resolve bound through the retained steps.
        StepKind::ImportFile { path, alias } => BoundStepKind::ImportFile {
            path: path.clone(),
            alias: alias.clone(),
        },
        // Eleventh import leaf: the path, optional alias, plus
        // harvested names clone once (same shared owner, same
        // raw-body reuse as the whole-file shape).
        StepKind::ImportFuncs {
            path,
            alias,
            func_names,
            type_names,
        } => BoundStepKind::ImportFuncs {
            path: path.clone(),
            alias: alias.clone(),
            func_names: func_names.clone(),
            type_names: type_names.clone(),
        },
        // Twelfth error-only leaf: the unexpanded block marker clones
        // its bindings verbatim (dispatch fails closed through the
        // shared owner, byte-identical to raw).
        StepKind::WithIoBlock { bindings } => BoundStepKind::WithIoBlock {
            bindings: bindings.clone(),
        },
        // Thirteenth fire-and-forget spawn: the body lowers through
        // the same owner, so bound and raw stay 1:1 at every depth;
        // the worker thread dispatches the bound body while keeper
        // expiry, spans, and needles ride the carried raw mirror.
        StepKind::AsyncBlock { body } => BoundStepKind::AsyncBlock {
            body: lower_bound_steps_with_cursor(body, binds, cursor, dead),
        },
        // Fourteenth sealed body: the header clones verbatim (target
        // plus declared names are runtime lookups against live state,
        // never lowered) and the body lowers through the same owner.
        // Host-mode shipping renders the prerendered guest text plus
        // the pre-lowered transfer declarations, never raw steps.
        StepKind::RemoteBlock {
            target,
            vars,
            env,
            body,
        } => {
            let wrapped_text = StepKind::RemoteBlock {
                target: target.clone(),
                vars: vars.clone(),
                env: env.clone(),
                body: body.clone(),
            }
            .to_string();
            let bound_body = lower_bound_steps_with_cursor(body, binds, cursor, dead);
            let transfers = collect_bound_transfer_decls_from_bound(&bound_body);
            BoundStepKind::RemoteBlock {
                target: target.clone(),
                vars: vars.clone(),
                env: env.clone(),
                body: bound_body,
                wrapped_text,
                transfers,
            }
        }
        // Fifteenth and final definition leaf: the header clones
        // verbatim (name plus param spellings plus return spelling
        // plus async flag resolve at definition time through the
        // shared signature owner, never lowered) and the body lowers
        // through the same owner, so bound and raw stay 1:1 at every
        // depth. Docs ride parser-only and never lower. Definition
        // stores both mirrors; calls dispatch the bound body with
        // the raw mirror carrying spans and needles.
        // Prebound `FUNC` header: params plus return lower from the
        // `is_func` bind rows pushed in walk order (params in order,
        // then the synthetic return row), so no spelling re-resolves
        // at lowering or runtime. Dead leaves lower as `Any`.
        StepKind::FuncDef {
            name,
            params,
            return_type,
            is_async,
            body,
            ..
        } => {
            let mut bound_params = Vec::with_capacity(params.len());
            for param in params {
                let stripped = oxdock_parser::strip_sigil(&param.name);
                let (tag, deps) = func_param_tag_for_site(binds, site, &param.name, cursor, dead);
                bound_params.push(BoundFuncParam {
                    name: stripped.to_string(),
                    tag,
                    deps,
                    optional: param.optional,
                });
            }
            let (return_tag, return_deps) =
                func_return_tag_for_site(binds, site, name, cursor, dead);
            // `return_type` spelling is consumed for documentation only:
            // the tag rides the bound kind, so an unexecuted import
            // fails closed via the gate instead of leaking a shape.
            let _ = return_type;
            BoundStepKind::FuncDef {
                name: name.clone(),
                params: bound_params,
                return_tag,
                return_deps,
                is_async: *is_async,
                body: lower_bound_steps_with_cursor(body, binds, cursor, dead),
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeId(pub u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeKind {
    UnitRoot,
    Block,
    FuncBody { name: String, site: DefSite },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotId(pub u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotBinding {
    pub name: String,
    pub scope: ScopeId,
    pub is_const: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SlotTable {
    pub slots: Vec<SlotBinding>,
}

#[derive(Debug, Clone)]
pub struct ScopeNode {
    pub unit: UnitId,
    pub parent: Option<ScopeId>,
    pub kind: ScopeKind,
    pub slots: Vec<SlotId>,
    /// Opening step coordinates: the site of the step that
    /// opens this scope in the walk. The runtime resolves an entered
    /// scope through the same coordinates (see `ScopeGraph::find_child_scope`),
    /// so the walk and the executor can never disagree on scope identity.
    /// Unit roots open at the unknown origin; `FuncBody` opens at its definition
    /// site (matching the scope key).
    pub open_site: DefSite,
    /// Static block guard of this scope (`Some` for lowered bare
    /// blocks, `None` for roots, `FuncBody`, headers, and arms whose
    /// entry is decided by runtime values). The runtime evaluates
    /// this guard separately from the opening step's combined guard:
    /// a live block whose first inner step carries its own failing
    /// guard still marks, while a guard-failed block never does.
    pub guard: Option<GuardExpr>,
}

/// Dense bit set over a unit's `ScopeId` values: one bit per scope
/// index. Single owner for executed-scope tracking: runtime sets a
/// scope's bit on entry (after its guard passes) and clears it on
/// exit, so introspection projects live declarations from the
/// retained `ScopeGraph` without reading the runtime registries.
/// Dense, no hash lookups at runtime. Unlike `ImportSiteSet` (which
/// is monotonic per run), scope bits clear on exit: blocks and loops
/// drop their declarations when they unwind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeSet {
    bits: Vec<u64>,
}

impl Default for ScopeSet {
    fn default() -> Self {
        Self::new()
    }
}

impl ScopeSet {
    pub fn new() -> Self {
        Self { bits: Vec::new() }
    }

    pub fn insert(&mut self, scope: ScopeId) {
        let idx = scope.0 as usize;
        let word = idx / 64;
        if self.bits.len() <= word {
            self.bits.resize(word + 1, 0);
        }
        self.bits[word] |= 1u64 << (idx % 64);
    }

    pub fn remove(&mut self, scope: ScopeId) {
        let idx = scope.0 as usize;
        let word = idx / 64;
        if let Some(w) = self.bits.get_mut(word) {
            *w &= !(1u64 << (idx % 64));
        }
        // Trim trailing empty words so a fully cleared set compares
        // equal to a fresh one (density also stays tight across
        // enter/exit churn).
        while self.bits.last() == Some(&0) {
            self.bits.pop();
        }
    }

    pub fn contains(&self, scope: ScopeId) -> bool {
        let idx = scope.0 as usize;
        let word = idx / 64;
        self.bits
            .get(word)
            .is_some_and(|w| (w & (1u64 << (idx % 64))) != 0)
    }

    pub fn is_empty(&self) -> bool {
        self.bits.is_empty()
    }
}

#[cfg(test)]
impl ScopeSet {
    pub fn len(&self) -> usize {
        self.bits.iter().map(|w| w.count_ones() as usize).sum()
    }

    pub fn iter(&self) -> impl Iterator<Item = ScopeId> + '_ {
        self.bits.iter().enumerate().flat_map(|(word, bits)| {
            (0..64).filter_map(move |bit| {
                ((bits >> bit) & 1 == 1).then_some(ScopeId((word * 64 + bit) as u32))
            })
        })
    }
}

#[derive(Debug, Clone)]
pub struct ScopeGraph {
    pub unit: UnitId,
    pub scopes: Vec<ScopeNode>,
    pub root: ScopeId,
    pub slots: SlotTable,
    /// Declaring scope per `TYPE` alias declaration site:
    /// the site of the alias step to the scope that owns it.
    /// Recorded for live leaves during the scope walk; unwalked or
    /// dead-guarded declarations stay absent from the map, so
    /// `alias_decl_scope` yields `None` and fails closed downstream.
    /// Lets introspection project exactly the live aliases from the
    /// retained vectors without re-walking.
    pub type_decl_scopes: HashMap<DefSite, ScopeId>,
}

impl ScopeGraph {
    pub fn parent(&self, id: ScopeId) -> Option<ScopeId> {
        self.scopes.get(id.0 as usize).and_then(|n| n.parent)
    }

    pub fn kind(&self, id: ScopeId) -> Option<&ScopeKind> {
        self.scopes.get(id.0 as usize).map(|n| &n.kind)
    }

    /// Child scope opened by the step at `site` directly under
    /// `parent`: the single runtime-to-compile-time scope resolver.
    /// Both sides key on the opening step's coordinates (block arms on
    /// their first step, headers on the header step, markers on the
    /// marker step), so nested blocks sharing coordinates resolve
    /// through the parent chain and never alias. `None` means the
    /// frame has no compile-time scope (unmapped expressions, skipped
    /// lookups): the caller pushes a bare frame.
    pub fn find_child_scope(&self, parent: ScopeId, site: DefSite) -> Option<ScopeId> {
        self.scopes
            .iter()
            .position(|node| node.parent == Some(parent) && node.open_site == site)
            .map(|idx| ScopeId(idx as u32))
    }
}

fn push_scope(
    graph: &mut ScopeGraph,
    unit: UnitId,
    parent: Option<ScopeId>,
    kind: ScopeKind,
    open_site: DefSite,
    guard: Option<GuardExpr>,
) -> ScopeId {
    let id = ScopeId(graph.scopes.len() as u32);
    graph.scopes.push(ScopeNode {
        unit,
        parent,
        kind,
        slots: Vec::new(),
        open_site,
        guard,
    });
    id
}

fn declare(graph: &mut ScopeGraph, scope: ScopeId, name: String, is_const: bool) {
    let id = SlotId(graph.slots.slots.len() as u32);
    graph.slots.slots.push(SlotBinding {
        name: oxdock_parser::strip_sigil(&name).to_string(),
        scope,
        is_const,
    });
    if let Some(node) = graph.scopes.get_mut(scope.0 as usize) {
        node.slots.push(id);
    }
}

fn walk_lowered(graph: &mut ScopeGraph, root: ScopeId, lowered: &[LoweredStep], current: ScopeId) {
    for node in lowered {
        match node {
            LoweredStep::Block { body, guard, site } => {
                if guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    continue;
                }
                let child = push_scope(
                    graph,
                    graph.unit,
                    Some(current),
                    ScopeKind::Block,
                    *site,
                    guard.clone(),
                );
                walk_lowered(graph, root, body, child);
            }
            LoweredStep::Leaf(step) => walk_leaf(graph, root, step, current),
        }
    }
}

/// Opening coordinates of a lowered arm body: its first step's
/// position. The runtime marks arm scopes through the same rule
/// (first body step), so both sides agree without sharing a walk.
/// Arm bodies are never empty (the lowering filters them).
fn lowered_open_coords(lowered_body: &[LoweredStep]) -> Option<DefSite> {
    match lowered_body.first() {
        Some(LoweredStep::Leaf(step)) => Some(def_site_from_step(step)),
        Some(LoweredStep::Block { site, .. }) => Some(*site),
        None => None,
    }
}

fn walk_leaf(graph: &mut ScopeGraph, root: ScopeId, step: &oxdock_parser::Step, current: ScopeId) {
    if !step_live(step) {
        return;
    }
    // `TYPE` alias declarations record their owning scope for
    // liveness-gated introspection: the alias lists exactly while
    // this scope executes. The parser only accepts `TYPE` at unit
    // top level (nested and guarded steps fail to parse), so live
    // leaves always map to the unit root; recording still keys on
    // the walk (never assumed) so hand-built steps fail closed.
    if matches!(step.kind, StepKind::TypeAlias { .. }) {
        graph
            .type_decl_scopes
            .insert(def_site_from_step(step), current);
    }
    if let StepKind::FuncDef {
        name, params, body, ..
    } = &step.kind
    {
        let site = def_site_from_step(step);
        let func_scope = push_scope(
            graph,
            graph.unit,
            Some(root),
            ScopeKind::FuncBody {
                name: name.clone(),
                site,
            },
            site,
            None,
        );
        for param in params {
            declare(graph, func_scope, param.name.clone(), false);
        }
        let lowered_body = super::closure::lower_blocks(body);
        walk_lowered(graph, root, &lowered_body, func_scope);
        return;
    }
    if let Some((key_var, _, var, _, in_expr, body)) = peeled_for_kind(&step.kind) {
        // `in_expr` inline blocks execute in the enclosing `current`
        // scope before the loop header declares: walk them first so
        // their slots and scopes exist, matching the bind walk and
        // the lowering order below. Read directly from the peeled
        // `in_expr`: `walk_exprs` on the outer wrapper stops at
        // `WithIo` and `Capture`, never reaching the loop iterable.
        {
            let mut expr_blocks: Vec<&[oxdock_parser::Step]> = Vec::new();
            super::import::collect_top_block_bodies(in_expr, &mut expr_blocks);
            for block_body in expr_blocks {
                if block_body.is_empty() {
                    continue;
                }
                let lowered_body = super::closure::lower_blocks(block_body);
                let Some(open_site) = lowered_open_coords(&lowered_body) else {
                    continue;
                };
                let expr_child = push_scope(
                    graph,
                    graph.unit,
                    Some(current),
                    ScopeKind::Block,
                    open_site,
                    None,
                );
                walk_lowered(graph, root, &lowered_body, expr_child);
            }
        }
        // Loop headers always declare their variables, even with an
        // empty body: the scope and slots exist independently of
        // whether the body uses them.
        let child = push_scope(
            graph,
            graph.unit,
            Some(current),
            ScopeKind::Block,
            def_site_from_step(step),
            None,
        );
        if let Some(key) = key_var {
            declare(graph, child, key.clone(), false);
        }
        declare(graph, child, var.to_string(), false);
        if !body.is_empty() {
            let lowered_body = super::closure::lower_blocks(body);
            walk_lowered(graph, root, &lowered_body, child);
        }
        // A capture-bind wrapping the loop declares its outer handle
        // in `current` scope like a bare bind, so scope slots stay
        // aligned with the bind rows below. Bare loops have no outer
        // binding (`step_decl_binding` is `None`), so this only fires
        // for wrapped capture-binds.
        if let Some((outer_var, _, outer_is_const)) = step_decl_binding(&step.kind) {
            declare(graph, current, outer_var.to_string(), outer_is_const);
        }
        return;
    }
    if let Some((var, _, is_const)) = step_decl_binding(&step.kind) {
        declare(graph, current, var.to_string(), is_const);
    }
    for lowered_body in super::closure::lowered_children(&step.kind) {
        let Some(open_site) = lowered_open_coords(&lowered_body) else {
            continue;
        };
        let child = push_scope(
            graph,
            graph.unit,
            Some(current),
            ScopeKind::Block,
            open_site,
            None,
        );
        walk_lowered(graph, root, &lowered_body, child);
    }
}

/// One classifier for every variable-binding step (`LET` / `CONST`
/// with its declared spelling, `READ_LINE` / `PROMPT` with none):
/// single owner shared by the scope walk (slot declaration) and the
/// bind pass (tag resolution), so the two can never disagree on
/// which step kinds declare. Returns the raw parser variable name,
/// the declared type spelling when one exists, and constness.
/// Single-command `WITH_IO` wrappers peel to the wrapped command:
/// a wrapped `LET` declares in the wrapper's own scope exactly like
/// a bare one, so scope slots and bind rows stay aligned without a
/// second wrapper rule at any call site.
fn step_decl_binding(kind: &StepKind) -> Option<(&str, Option<&str>, bool)> {
    let mut current = kind;
    loop {
        match current {
            StepKind::Bind {
                var,
                decl_type,
                is_const,
                ..
            } => return Some((var.as_str(), Some(decl_type.as_str()), *is_const)),
            StepKind::ReadLine { var } | StepKind::Prompt { var, .. } => {
                return Some((var.as_str(), None, false));
            }
            StepKind::WithIo { cmd, .. } => current = cmd,
            _ => return None,
        }
    }
}

/// Peeled `For` behind `WithIo` and `Bind(Capture)` wrappers: strips
/// any outer `WithIo { cmd }` and `Bind { rhs: Capture(cmd) }`
/// layers to find a wrapped loop header. Single owner for the
/// wrapper rule so `walk_leaf`, `walk_program_leaf`, and
/// `lower_bound_kind` (which recurses through the same wrappers)
/// can never disagree on what counts as a loop.
type PeeledFor<'a> = (
    &'a Option<String>,
    &'a Option<String>,
    &'a str,
    &'a str,
    &'a oxdock_parser::Expr,
    &'a [oxdock_parser::Step],
);
fn peeled_for_kind(kind: &StepKind) -> Option<PeeledFor<'_>> {
    let mut current = kind;
    loop {
        match current {
            StepKind::For {
                key_var,
                key_type,
                var,
                var_type,
                in_expr,
                body,
            } => {
                return Some((
                    key_var,
                    key_type,
                    var.as_str(),
                    var_type.as_str(),
                    in_expr,
                    body.as_slice(),
                ));
            }
            StepKind::WithIo { cmd, .. } => current = cmd,
            StepKind::Bind {
                rhs: oxdock_parser::BindRhs::Capture(cmd),
                ..
            } => current = cmd,
            _ => return None,
        }
    }
}

pub fn build_scope_graph(unit: UnitId, lowered: &[LoweredStep]) -> ScopeGraph {
    let mut graph = ScopeGraph {
        unit,
        scopes: Vec::new(),
        root: ScopeId(0),
        slots: SlotTable::default(),
        type_decl_scopes: HashMap::new(),
    };
    let root = push_scope(
        &mut graph,
        unit,
        None,
        ScopeKind::UnitRoot,
        DefSite::unknown(),
        None,
    );
    graph.root = root;
    walk_lowered(&mut graph, root, lowered, root);
    graph
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FuncSymId(pub u32);

#[derive(Debug, Clone)]
pub struct BoundFuncSig {
    pub sym: FuncSymId,
    pub name: String,
    pub params: Vec<(String, TypeTag, bool)>,
    pub return_tag: TypeTag,
    pub scope: ScopeId,
    /// True when the `FUNC` statement sits at unit top. The collector
    /// descends into blocks, kind bodies, and `FUNC` bodies (mirroring
    /// the scope walk's `FuncDef` visitation exactly), so nested
    /// definitions bind with this false; the unit-top-only read
    /// (`func_sig`) requires true, so nested spellings never ride
    /// the gate that never checks the non-unit-top imports they can
    /// observe.
    pub is_unit_top: bool,
    pub is_async: bool,
    pub site: DefSite,
}

pub fn func_scope_id(scopes: &ScopeGraph, name: &str, site: DefSite) -> Option<ScopeId> {
    scopes
        .scopes
        .iter()
        .position(
            |node| matches!(&node.kind, ScopeKind::FuncBody { name: candidate, site: s } if candidate == name && *s == site),
        )
        .map(|idx| ScopeId(idx as u32))
}

pub fn bind_unit_func_sigs(
    lowered: &[LoweredStep],
    scopes: &ScopeGraph,
    resolve_params: &mut impl FnMut(
        &str,
        &[oxdock_parser::SpelledParam],
    ) -> DiagnosticResult<Vec<(String, TypeTag, bool)>>,
    resolve_return: &mut impl FnMut(&str, &str) -> DiagnosticResult<TypeTag>,
    directives: &[SitedDirective],
) -> DiagnosticResult<Vec<BoundFuncSig>> {
    let mut out = Vec::new();
    // Hoisted once per unit: the non-unit-top alias/host/bare set is
    // built here (borrowed `&str`s, zero clones) and threaded through
    // the whole recursion, so `nested_sig_shadowed` never rebuilds
    // it per nested `FuncDef`.
    let provided = provided_names(directives);
    collect_sigs(
        lowered,
        scopes,
        resolve_params,
        resolve_return,
        true,
        &provided,
        &mut out,
    )?;
    Ok(out)
}

/// Names a non-unit-top `IMPORT` provides: its alias (or host name)
/// plus harvested bare type names. Single owner for the shadow
/// projection, so the skip check never restates the
/// four-variant match. Borrows (zero clones): the hoisted set in
/// `bind_unit_func_sigs` owns the only traversal.
fn non_unit_top_names(directive: &super::closure::ImportDirective) -> (Option<&str>, Vec<&str>) {
    match directive {
        super::closure::ImportDirective::HostModule { host, .. } => {
            (Some(host.as_str()), Vec::new())
        }
        super::closure::ImportDirective::HostTypes { alias, types, .. } => {
            (alias.as_deref(), types.iter().map(String::as_str).collect())
        }
        super::closure::ImportDirective::FileFull { alias, .. } => {
            (Some(alias.as_str()), Vec::new())
        }
        super::closure::ImportDirective::FileHarvest { alias, types, .. } => {
            (alias.as_deref(), types.iter().map(String::as_str).collect())
        }
    }
}

/// Hoisted shadow set: every name any non-unit-top `IMPORT`
/// provides, borrowed from the directives (no clones). Built once
/// in `bind_unit_func_sigs`, shared by the whole `collect_sigs`
/// recursion.
fn provided_names(directives: &[SitedDirective]) -> HashSet<&str> {
    let mut provided: HashSet<&str> = HashSet::new();
    for sited in directives.iter().filter(|sited| !sited.is_unit_top) {
        let (alias, bare) = non_unit_top_names(&sited.directive);
        if let Some(name) = alias {
            provided.insert(name);
        }
        for name in bare {
            provided.insert(name);
        }
    }
    provided
}

/// Whether a nested `FUNC`'s spellings touch a name a non-unit-top
/// `IMPORT` provides: any word token of its param/return spellings
/// matching a block- or call-local alias, host, or harvested bare
/// name. Conservative (word overlap, not scope-exact): a hit skips
/// the nested row instead of storing the outer unit-top tag, and
/// the runtime spelling fallback resolves it exactly like before
/// N1. No new failure modes: over-skipping only withholds rows
/// whose consumers stay gated off.
fn nested_sig_shadowed(
    params: &[oxdock_parser::SpelledParam],
    return_spelling: &str,
    provided: &HashSet<&str>,
) -> bool {
    if provided.is_empty() {
        return false;
    }
    let mut spellings: Vec<&str> = params
        .iter()
        .map(|param| param.type_spelling.as_str())
        .collect();
    spellings.push(return_spelling);
    for spelling in spellings {
        for token in spelling.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
            if !token.is_empty() && provided.contains(token) {
                return true;
            }
        }
    }
    false
}

/// Recursive `FuncDef` collector: the binder half of the shared
/// discovery rule. Descends `Block` frames (skipping unsatisfiable
/// guards exactly like the scope walk), `FUNC` bodies (lowered once
/// here, mirroring `walk_leaf`), and structured kind interiors
/// through the single `lowered_children` owner (`IF` arms, loops,
/// `TIMEOUT`/`FAIL`/`ISOLATED`/`ASYNC`/`REMOTE` bodies). `is_unit_top`
/// is true only for unit-root leaves; every deeper level binds
/// false, so the unit-top cache gate can never serve a nested
/// spelling. Mirrors the scope walk's `FuncDef` visitation set
/// exactly, so `func_scope_id` hits every emitted row and the
/// retention lookup (`find_func_body`, which descends the same
/// frames over bound steps) finds every bound body.
fn collect_sigs(
    lowered: &[LoweredStep],
    scopes: &ScopeGraph,
    resolve_params: &mut impl FnMut(
        &str,
        &[oxdock_parser::SpelledParam],
    ) -> DiagnosticResult<Vec<(String, TypeTag, bool)>>,
    resolve_return: &mut impl FnMut(&str, &str) -> DiagnosticResult<TypeTag>,
    is_unit_top: bool,
    provided: &HashSet<&str>,
    out: &mut Vec<BoundFuncSig>,
) -> DiagnosticResult<()> {
    for node in lowered {
        match node {
            LoweredStep::Block { body, guard, .. } => {
                if guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    continue;
                }
                collect_sigs(
                    body,
                    scopes,
                    resolve_params,
                    resolve_return,
                    false,
                    provided,
                    out,
                )?;
            }
            LoweredStep::Leaf(step) => {
                if !step_live(step) {
                    continue;
                }
                if let StepKind::FuncDef {
                    name,
                    params,
                    return_type,
                    is_async,
                    body,
                    ..
                } = &step.kind
                {
                    // Nested rows never abort the closure and never
                    // store an outer tag: a spelling a non-unit-top
                    // `IMPORT` provides skips outright (the runtime
                    // spelling fallback resolves it exactly like
                    // before N1), and a unit-top failure skips instead
                    // of failing closed (order/guard-conditional
                    // locals the unit-top tables cannot see). Only
                    // unit-top rows fail closed here. Skipped rows
                    // still descend into their bodies below, so deeper
                    // definitions bind; N2's scope-aware consumer gate
                    // then has nothing poisoned to read.
                    let shadowed =
                        !is_unit_top && nested_sig_shadowed(params, return_type, provided);
                    let pair = if shadowed {
                        None
                    } else if is_unit_top {
                        Some((
                            resolve_params(name, params)?,
                            resolve_return(name, return_type)?,
                        ))
                    } else {
                        match resolve_params(name, params) {
                            Ok(resolved) => match resolve_return(name, return_type) {
                                Ok(return_tag) => Some((resolved, return_tag)),
                                Err(_) => None,
                            },
                            Err(_) => None,
                        }
                    };
                    if let Some((resolved, return_tag)) = pair {
                        let Some(scope) = func_scope_id(scopes, name, def_site_from_step(step))
                        else {
                            return Err(super::diagnostics::eval_closure_missing_func_scope(name));
                        };
                        out.push(BoundFuncSig {
                            sym: FuncSymId(out.len() as u32),
                            name: name.clone(),
                            params: resolved,
                            return_tag,
                            scope,
                            is_unit_top,
                            is_async: *is_async,
                            site: def_site_from_step(step),
                        });
                    }
                    // `FUNC`-in-`FUNC`: the inner body lowers once here
                    // (mirroring `walk_leaf`), never through the kind
                    // pass below, so the visitation set stays exactly
                    // the scope walk's.
                    let lowered_body = super::closure::lower_blocks(body);
                    collect_sigs(
                        &lowered_body,
                        scopes,
                        resolve_params,
                        resolve_return,
                        false,
                        provided,
                        out,
                    )?;
                    continue;
                }
                for lowered_body in super::closure::lowered_children(&step.kind) {
                    collect_sigs(
                        &lowered_body,
                        scopes,
                        resolve_params,
                        resolve_return,
                        false,
                        provided,
                        out,
                    )?;
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct BoundBind {
    pub slot: SlotId,
    pub name: String,
    pub tag: TypeTag,
    pub scope: ScopeId,
    /// True when the declaring statement sits at unit top (walked at
    /// the unit root). Only these binds may serve the unit-top cache
    /// gate: block, branch, loop-body, and `FUNC` declarations can
    /// observe non-unit-top imports the gate never checks.
    pub is_unit_top: bool,
    pub is_const: bool,
    pub site: DefSite,
    /// True for `Bind` family declarations (the only rows
    /// `bind_tag_for_site` serves): `For` headers and untyped
    /// `READ_LINE`/`PROMPT` rows share the same `(site, name)` space
    /// on hand-built `(0, 0)` steps, so the lowering lookup filters
    /// to these rows and never collides with a header.
    pub is_bind: bool,
    /// True for `FOR` header declarations (the only rows
    /// `for_tag_for_site` serves). `Bind` rows and untyped
    /// `READ_LINE`/`PROMPT` rows share the same `(site, name)`
    /// space, so the lowering lookup filters to these rows and
    /// never collides with a bind or untyped read. The cursor key
    /// carries `1` for this family, so `Bind` (`0`), `For` (`1`),
    /// and `Func` (`2` params, `3` return) rows with the same
    /// `(site, name)` consume independently.
    pub is_for: bool,
    /// True for `FUNC` header declarations (the only rows
    /// `func_param_tag_for_site` and `func_return_tag_for_site`
    /// serve). `Bind` and `For` rows share the same `(site, name)`
    /// space on hand-built `(0, 0)` steps, so the lowering lookup
    /// filters to these rows and never collides.
    pub is_func: bool,
    /// Consulted clauses for this declaration: conjunction of
    /// per-word `ImportAny` groups plus transitive `LocalAlias`
    /// requirements. Runtime trusts the prebound tag only when every
    /// clause holds; a skipped import or dead alias fails closed
    /// instead of leaking its static shape. Empty for builtins and
    /// untyped defaults, which consult no import. Single snapshot at
    /// declaration, so lowering and dispatch agree on relevance
    /// without re-resolving.
    pub deps: Vec<PreboundTagDep>,
}

/// One bound `TYPE` alias: name plus its resolved tag, canonical
/// target spelling, definition site, and declaring scope. Built
/// once by `build_unit_tables` alongside the unit maps, so tags match
/// the tables by construction; sites disambiguate same-name
/// aliases across units, the scope gates liveness filtering, and the
/// retained target spelling keeps introspection text-exact without
/// re-reading the raw tables. Published on `ClosureGraph` for
/// retention without a second table lookup. `scope` backfills at
/// retention from the unit scope graph (see `alias_decl_scope`);
/// `None` means the walk never saw the declaration (dead or
/// hand-built) and never lists as live. `is_unit_top` mirrors
/// `BoundBind`.
#[derive(Debug, Clone)]
pub(crate) struct BoundTypeAlias {
    pub name: String,
    pub tag: TypeTag,
    pub target: String,
    pub site: DefSite,
    pub scope: Option<ScopeId>,
    pub is_unit_top: bool,
}

/// Declaring scope for a bound alias, if the scope walk recorded
/// one: the scope owning the declaration site. The parser
/// only accepts `TYPE` at unit top level (nested and guarded steps
/// fail to parse), so live declarations always map to the unit
/// root; anything unmapped (dead leaves never walked, hand-built
/// steps) yields `None` and fails closed downstream, never the
/// permanently live root. Single owner for the no-fallback rule so
/// retention and any future reader agree.
pub fn alias_decl_scope(graph: &ScopeGraph, site: DefSite) -> Option<ScopeId> {
    graph.type_decl_scopes.get(&site).copied()
}

/// Single owner for the live unit-top alias lookup: the bound row
/// with this name declared at the unit root. Dead (`scope: None`)
/// and block-nested rows never match, so a declaration invisible
/// in its defining unit never serves cross-unit reads. Both the
/// retained defining-namespace reader and the frozen qualified
/// file-target branch project from here, never restating the
/// `name && is_unit_top` pair.
pub fn unit_top_alias_entry<'a>(
    bound: &'a [BoundTypeAlias],
    name: &str,
) -> Option<&'a BoundTypeAlias> {
    bound
        .iter()
        .find(|alias| alias.name == name && alias.is_unit_top)
}

/// Single owner for bound-alias to unit-map projection: name to
/// resolved tag, cloning once per entry. `bind_type_aliases` inserts
/// through here so the table and the bound vector can never drift.
pub(super) fn unit_map_from_bound_aliases(bound: &[BoundTypeAlias]) -> HashMap<String, TypeTag> {
    let mut out = HashMap::with_capacity(bound.len());
    for alias in bound {
        out.insert(alias.name.clone(), alias.tag.clone());
    }
    out
}

/// Per-unit `TYPE` alias resolver: resolves a bare name in its
/// defining unit's namespace (locals plus that unit's own qualified
/// imports plus harvested globals plus host/builtins), never caller
/// entries. Stores `TypeTag` directly so defaults and field aliases
/// survive. Every failure propagates: broken exports fail the
/// closure even when unused, so no dead code hides a bad shape.
/// Single owner for alias resolution, backing `bind_program`'s
/// declaration path.
struct TypeAliasResolver<'a> {
    state: &'a super::state::TypeSnapshot,
    raw_bare: &'a HashMap<String, HashMap<String, super::typing::SpelledTypeAlias>>,
    targets: &'a HashMap<String, super::native::AliasTargets>,
    exports: &'a HashMap<String, Vec<String>>,
    harvests: HashMap<(String, String), super::state::TypeHarvestOrigin>,
    bare_cache: HashMap<(String, String), (TypeTag, usize)>,
    stack: Vec<(String, String)>,
    hop_stack: Vec<usize>,
    harvested: HashMap<(String, String), TypeTag>,
    harvest_hops: HashMap<(String, String), usize>,
}

impl super::typing::SpelledLookup for TypeAliasResolver<'_> {
    fn resolve_bare_leaf(
        &mut self,
        unit: &str,
        name: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        self.resolve_bare(unit, name, depth)
    }

    fn resolve_qualified_leaf(
        &mut self,
        importer_unit: &str,
        alias: &str,
        base: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        self.resolve_qualified(importer_unit, alias, base, depth)
    }

    fn unknown(&self, unit: &str, spelling: &str) -> DiagnosticResult<TypeTag> {
        Err(self
            .state
            .unknown_type_diag(unit, spelling, self.targets.get(unit), None))
    }
}

impl<'a> TypeAliasResolver<'a> {
    fn builtin_or_host(&self, name: &str) -> Option<TypeTag> {
        if super::typing::check_bare_payload(name).is_err() {
            return None;
        }
        self.state.bare_builtin_host_schema(name)
    }

    fn host_owned_tag(&self, host: &str, name: &str) -> Option<TypeTag> {
        if super::typing::check_bare_payload(name).is_err() {
            return None;
        }
        self.state.host_owned_tag_free(host, name)
    }

    fn harvest_tag(
        &mut self,
        importer: &str,
        origin: &super::state::TypeHarvestOrigin,
        name: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        match origin {
            super::state::TypeHarvestOrigin::File { file } => {
                let exported = self
                    .exports
                    .get(file)
                    .is_some_and(|v| v.iter().any(|e| e == name));
                if !exported {
                    return Err(self.state.unknown_type_diag(
                        importer,
                        name,
                        self.targets.get(importer),
                        None,
                    ));
                }
                self.resolve_bare(file, name, depth)
            }
            super::state::TypeHarvestOrigin::Host { host } => {
                if let Some(tag) = self.host_owned_tag(host, name) {
                    return Ok(tag);
                }
                Err(self
                    .state
                    .unknown_type_diag(importer, name, self.targets.get(importer), None))
            }
        }
    }

    fn resolve_bare(&mut self, unit: &str, name: &str, depth: usize) -> DiagnosticResult<TypeTag> {
        use oxdock_parser::MAX_GENERIC_DEPTH;
        use oxdock_parser::MODULE_SEPARATOR;
        if depth > MAX_GENERIC_DEPTH {
            return Err(super::diagnostics::typing_max_depth(
                MAX_GENERIC_DEPTH,
                name,
            ));
        }
        let key = (unit.to_string(), name.to_string());
        if let Some((hit, hit_hops)) = self.bare_cache.get(&key).cloned() {
            if let Some(top) = self.hop_stack.last_mut() {
                *top = (*top).max(hit_hops);
            }
            if self.stack.len().saturating_add(hit_hops) > MAX_GENERIC_DEPTH {
                return Err(super::diagnostics::typing_max_depth(
                    MAX_GENERIC_DEPTH,
                    name,
                ));
            }
            if depth.saturating_add(super::typing::tag_nesting_depth(&hit)) > MAX_GENERIC_DEPTH {
                return Err(super::diagnostics::typing_max_depth(
                    MAX_GENERIC_DEPTH,
                    name,
                ));
            }
            return Ok(hit);
        }
        if self.stack.iter().any(|(u, n)| u == unit && n == name) {
            let mut chain: Vec<String> = self
                .stack
                .iter()
                .map(|(u, n)| format!("{u}{MODULE_SEPARATOR}{n}"))
                .collect();
            chain.push(format!("{unit}{MODULE_SEPARATOR}{name}"));
            return Err(super::diagnostics::alias_cycle(&chain));
        }
        if self.stack.len() > MAX_GENERIC_DEPTH {
            return Err(super::diagnostics::typing_max_depth(
                MAX_GENERIC_DEPTH,
                name,
            ));
        }
        if let Some(spelled) = self.raw_bare.get(unit).and_then(|m| m.get(name)) {
            self.stack.push((unit.to_string(), name.to_string()));
            self.hop_stack.push(0);
            let parsed = oxdock_parser::parse_spelling(&spelled.target)?;
            let out = super::typing::resolve_spelled_shared(self, unit, &parsed, depth);
            let child_max = self.hop_stack.pop().unwrap_or(0);
            self.stack.pop();
            let tag = out?;
            if depth.saturating_add(super::typing::tag_nesting_depth(&tag)) > MAX_GENERIC_DEPTH {
                return Err(super::diagnostics::typing_max_depth(
                    MAX_GENERIC_DEPTH,
                    name,
                ));
            }
            let my_hops = 1usize.saturating_add(child_max);
            if self.stack.len().saturating_add(my_hops) > MAX_GENERIC_DEPTH {
                return Err(super::diagnostics::typing_max_depth(
                    MAX_GENERIC_DEPTH,
                    name,
                ));
            }
            self.bare_cache.insert(key.clone(), (tag.clone(), my_hops));
            if let Some(parent) = self.hop_stack.last_mut() {
                *parent = (*parent).max(my_hops);
            }
            return Ok(tag);
        }
        if let Some(tag) = self.harvested.get(&key).cloned()
            && self.harvests.contains_key(&key)
        {
            // Alias building resolves only through top-level harvests:
            // a cached local harvest must never let a unit-wide
            // `TYPE SNEAKY = BAR` leak it. Direct local uses resolve
            // later via live `HarvestBindings` entries gated by
            // `harvest_visible`, never through this builder.
            let hops = self.harvest_hops.get(&key).copied().unwrap_or(1);
            if let Some(top) = self.hop_stack.last_mut() {
                *top = (*top).max(hops);
            }
            if self.stack.len().saturating_add(hops) > MAX_GENERIC_DEPTH {
                return Err(super::diagnostics::typing_max_depth(
                    MAX_GENERIC_DEPTH,
                    name,
                ));
            }
            if depth.saturating_add(super::typing::tag_nesting_depth(&tag)) > MAX_GENERIC_DEPTH {
                return Err(super::diagnostics::typing_max_depth(
                    MAX_GENERIC_DEPTH,
                    name,
                ));
            }
            return Ok(tag);
        }
        if TypeTag::builtin(name).is_none()
            && let Some(origin) = self.harvests.get(&key).cloned()
        {
            self.stack.push((unit.to_string(), name.to_string()));
            self.hop_stack.push(0);
            let out = self.harvest_tag(unit, &origin, name, depth);
            let child_max = self.hop_stack.pop().unwrap_or(0);
            self.stack.pop();
            let tag = out?;
            if depth.saturating_add(super::typing::tag_nesting_depth(&tag)) > MAX_GENERIC_DEPTH {
                return Err(super::diagnostics::typing_max_depth(
                    MAX_GENERIC_DEPTH,
                    name,
                ));
            }
            let my_hops = 1usize.saturating_add(child_max);
            if self.stack.len().saturating_add(my_hops) > MAX_GENERIC_DEPTH {
                return Err(super::diagnostics::typing_max_depth(
                    MAX_GENERIC_DEPTH,
                    name,
                ));
            }
            self.harvested.insert(key.clone(), tag.clone());
            self.harvest_hops.insert(key.clone(), my_hops);
            self.bare_cache.insert(key, (tag.clone(), my_hops));
            if let Some(parent) = self.hop_stack.last_mut() {
                *parent = (*parent).max(my_hops);
            }
            return Ok(tag);
        }
        super::typing::check_bare_payload(name)?;
        if let Some(targets) = self.targets.get(unit)
            && let Some(outcome) = self.state.bare_across_imports(targets, name)
        {
            let tag = outcome?;
            self.state
                .check_tag_known(super::typing::DECLARATION_SITE, &tag, false)?;
            return Ok(tag);
        }
        if let Some(tag) = self.builtin_or_host(name) {
            self.state
                .check_tag_known(super::typing::DECLARATION_SITE, &tag, false)?;
            return Ok(tag);
        }
        Err(self.state.unknown_type_diag(
            unit,
            &format!("{unit}{MODULE_SEPARATOR}{name}"),
            self.targets.get(unit),
            None,
        ))
    }

    fn resolve_qualified(
        &mut self,
        importer_unit: &str,
        alias: &str,
        base: &str,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        use oxdock_parser::MAX_GENERIC_DEPTH;
        use oxdock_parser::MODULE_SEPARATOR;
        if depth > MAX_GENERIC_DEPTH {
            return Err(super::diagnostics::typing_max_depth(
                MAX_GENERIC_DEPTH,
                base,
            ));
        }
        let unknown = || {
            self.state.unknown_type_diag(
                importer_unit,
                &format!("{importer_unit}{MODULE_SEPARATOR}{alias}{MODULE_SEPARATOR}{base}"),
                self.targets.get(importer_unit),
                None,
            )
        };
        let targets = self.targets.get(importer_unit);
        let Some(entries) = targets.and_then(|m| m.get(alias)) else {
            return Err(unknown());
        };
        let mut matches: Vec<(TypeTag, Option<oxdock_parser::GuardExpr>)> = Vec::new();
        for target in entries {
            if let Some(fkey) = &target.file {
                let exported = self.exports.get(fkey);
                let is_exported = exported.is_some_and(|v| v.iter().any(|e| e == base));
                if !is_exported {
                    continue;
                }
                let tag = self.resolve_bare(fkey, base, depth)?;
                matches.push((tag, target.guard.clone()));
            } else if let Some(host) = &target.host {
                if let Some(allow) = &target.allowed
                    && !allow.iter().any(|a| a == base)
                {
                    continue;
                }
                if let Some(tag) = self.host_owned_tag(host, base) {
                    matches.push((tag, target.guard.clone()));
                }
            }
        }
        super::typing::collapse_qualified_matches(matches, alias, base, unknown)
    }
}

/// Single owner for harvest-source text in collision diagnostics:
/// file keys and host names render directly from the origin enum.
fn describe_harvest_source(origin: &super::state::TypeHarvestOrigin) -> String {
    match origin {
        super::state::TypeHarvestOrigin::File { file } => file.clone(),
        super::state::TypeHarvestOrigin::Host { host } => host.clone(),
    }
}

/// Build per-unit bare tables: single owner for `TYPE` alias
/// resolution backing `bind_program`. Resolves each alias once,
/// pairs it with its site into `BoundTypeAlias`, then projects
/// unit maps through `unit_map_from_bound_aliases` so tables and
/// bound vectors can never drift. Returns bound vectors per unit
/// key for `ClosureGraph` retention without a second lookup.
pub(super) fn bind_type_aliases(
    type_env: &mut super::state::TypeSnapshot,
    input: &super::typing::BuildUnitTablesInput<'_>,
) -> DiagnosticResult<HashMap<String, Vec<BoundTypeAlias>>> {
    let super::typing::BuildUnitTablesInput {
        raw_bare,
        targets,
        exports,
        harvests,
    } = *input;
    let mut harvest_sources: HashMap<(String, String), super::state::TypeHarvestOrigin> =
        HashMap::new();
    let mut harvest_map: HashMap<(String, String), super::state::TypeHarvestOrigin> =
        HashMap::new();
    for req in harvests {
        if !req.top_level {
            continue;
        }
        harvest_map.insert((req.importer.clone(), req.name.clone()), req.origin.clone());
    }
    let mut resolver = TypeAliasResolver {
        state: &*type_env,
        raw_bare,
        targets,
        exports,
        harvests: harvest_map,
        bare_cache: HashMap::new(),
        stack: Vec::new(),
        hop_stack: Vec::new(),
        harvested: HashMap::new(),
        harvest_hops: HashMap::new(),
    };
    for req in harvests {
        if !req.top_level {
            if matches!(req.origin, super::state::TypeHarvestOrigin::File { .. }) {
                resolver.harvest_tag(&req.importer, &req.origin, &req.name, 0)?;
            }
            continue;
        }
        match &req.origin {
            super::state::TypeHarvestOrigin::Host { host } => {
                if TypeTag::builtin(&req.name).is_some() {
                    continue;
                }
                if let Some(tag) = resolver.host_owned_tag(host, &req.name) {
                    let key = (req.importer.clone(), req.name.clone());
                    if let Some(existing) = resolver.harvested.get(&key).cloned() {
                        if !super::typing::tags_equal(&existing, &tag) {
                            let prev = harvest_sources
                                .get(&key)
                                .map(describe_harvest_source)
                                .unwrap_or_default();
                            return Err(super::diagnostics::typing_harvest_collision(
                                &req.name,
                                &prev,
                                &describe_harvest_source(&req.origin),
                            ));
                        }
                        continue;
                    }
                    harvest_sources.insert(key.clone(), req.origin.clone());
                    resolver.harvested.insert(key.clone(), tag);
                    resolver.harvest_hops.insert(key, 1);
                }
                continue;
            }
            super::state::TypeHarvestOrigin::File { file } => {
                let key = (req.importer.clone(), req.name.clone());
                let tag = resolver.harvest_tag(&req.importer, &req.origin, &req.name, 0)?;
                let hops = resolver
                    .bare_cache
                    .get(&(file.clone(), req.name.clone()))
                    .map(|(_, h)| 1usize.saturating_add(*h))
                    .unwrap_or(1);
                if let Some(existing) = resolver.harvested.get(&key).cloned() {
                    if !super::typing::tags_equal(&existing, &tag) {
                        let prev = harvest_sources
                            .get(&key)
                            .map(describe_harvest_source)
                            .unwrap_or_default();
                        return Err(super::diagnostics::typing_harvest_collision(
                            &req.name,
                            &prev,
                            &describe_harvest_source(&req.origin),
                        ));
                    }
                    continue;
                }
                harvest_sources.insert(key.clone(), req.origin.clone());
                resolver.harvest_hops.insert(key.clone(), hops);
                resolver.harvested.insert(key, tag);
            }
        }
    }
    let mut units: Vec<&String> = raw_bare.keys().collect();
    units.sort();
    let mut bound_by_unit: HashMap<String, Vec<BoundTypeAlias>> = HashMap::new();
    for unit in units {
        let names = &raw_bare[unit];
        let mut ordered: Vec<&String> = names.keys().collect();
        ordered.sort();
        let mut bound: Vec<BoundTypeAlias> = Vec::with_capacity(ordered.len());
        for name in ordered {
            let spelled = &names[name];
            let tag = resolver.resolve_bare(unit, name, 0)?;
            bound.push(BoundTypeAlias {
                name: (*name).clone(),
                tag,
                target: spelled.target.clone(),
                site: spelled.site,
                // Declaring scope backfills at retention from the
                // unit scope graph (see `alias_decl_scope`): the
                // binder has the site but no graph. `None` fails
                // closed until the backfill runs.
                scope: None,
                is_unit_top: false,
            });
        }
        bound.sort_by_key(|alias| alias.site);
        bound_by_unit.insert((*unit).clone(), bound);
    }
    let mut bare_tags: HashMap<String, HashMap<String, TypeTag>> = HashMap::new();
    for (unit, bound) in &bound_by_unit {
        bare_tags.insert(unit.clone(), unit_map_from_bound_aliases(bound));
    }
    for unit in raw_bare.keys() {
        bare_tags.entry(unit.clone()).or_default();
    }
    for importer in targets.keys() {
        bare_tags.entry(importer.clone()).or_default();
    }
    bare_tags
        .entry(super::import::ENTRY_UNIT.to_string())
        .or_default();
    drop(resolver);
    type_env.type_registry.units = bare_tags;
    Ok(bound_by_unit)
}

/// Lexical import frame: alias targets plus bare-harvest shapes
/// contributed by `IMPORT` steps in one scope. Frames stack exactly
/// like lexical scopes; resolution searches innermost-first, so a
/// nested import shadows (never merges with) a sibling scope's,
/// while same-path duplicates append and stay ambiguity-checked
/// like the runtime and static layers.
#[derive(Debug, Clone, Default)]
struct ImportFrame {
    targets: super::native::AliasTargets,
    entries: super::state::HarvestBindings,
    /// Non-unit-top directive sites recorded into this frame in walk
    /// order: the imports whose names this scope chain observes. Binds
    /// snapshot the active chain at declaration, so runtime can demand
    /// execution of exactly the imports the tag saw.
    sites: Vec<super::closure::ImportSiteId>,
}

/// Compile-time import context for the binder: everything needed to
/// resolve a compiled site into its frame entry without executing.
/// Directives arrive compiled (classification in `ImportDirective::lower`
/// plus the `defining` file key in `compile_closure`); this bundle
/// only carries the tag-resolution inputs. All plain data; no
/// `ExecState` borrow, so binding stays a pure function of the closure.
pub struct BindImportCtx<'a> {
    pub unit_key: &'a str,
    pub unit_targets: &'a super::native::AliasTargets,
    pub all_targets: &'a HashMap<String, super::native::AliasTargets>,
    pub type_exports: &'a HashMap<String, Vec<String>>,
    pub snapshot: &'a super::state::TypeSnapshot,
}

/// Lower one compiled import site into its frame contribution: alias
/// targets for full and aliased harvests, bare names plus
/// defining-namespace shapes for bare harvests. Single owner for
/// directive-to-frame lowering, shared by func-entry seeding and
/// walk-time recording, so the two can never disagree. Takes the
/// whole `SitedDirective` (directive plus compiled `defining` key
/// plus guard) so file resolution rides the compile-once decision
/// in `compile_closure` and never re-probes the filesystem here.
/// `guard` carries the step's import guard onto every emitted alias
/// target, mirroring the static walk and runtime stores. Same-frame
/// bare harvests with distinct shapes fail closed (like the static
/// `append_harvest` and runtime `collide_harvest`); disjoint
/// sibling frames never meet, so they reuse names freely.
fn frame_entry_for_directive(
    sited: &super::closure::SitedDirective,
    ctx: &BindImportCtx<'_>,
) -> DiagnosticResult<ImportFrame> {
    use super::closure::ImportDirective;
    let guard = sited.guard.as_ref();
    let directive = &sited.directive;
    let mut frame = ImportFrame::default();
    match directive {
        ImportDirective::HostModule { host, .. } => {
            frame
                .targets
                .entry(host.clone())
                .or_default()
                .push(super::native::AliasTarget {
                    file: None,
                    host: Some(host.clone()),
                    guard: guard.cloned(),
                    allowed: None,
                });
        }
        ImportDirective::HostTypes {
            host, alias, types, ..
        } => {
            if let Some(alias) = alias {
                frame
                    .targets
                    .entry(alias.clone())
                    .or_default()
                    .push(super::native::AliasTarget {
                        file: None,
                        host: Some(host.clone()),
                        guard: guard.cloned(),
                        allowed: Some(types.clone()),
                    });
            } else {
                for name in types {
                    if oxdock_parser::TypeTag::builtin(name).is_some() {
                        continue;
                    }
                    let Some(tag) = ctx.snapshot.host_owned_tag_free(host, name) else {
                        return Err(super::diagnostics::import_unknown_type(host, name, None));
                    };
                    insert_frame_entry(
                        &mut frame,
                        name.clone(),
                        super::state::HarvestEntry {
                            raw: super::state::RawTarget(name.clone()),
                            shape: Some(tag),
                            from_host: true,
                        },
                        host,
                    )?;
                }
            }
        }
        ImportDirective::FileFull { alias, .. } => {
            // Compiled defining key only: `compile_closure` resolved
            // the path once, so this walk never re-probes the
            // filesystem and cannot disagree on file-vs-host.
            if let Some(key) = sited.defining.clone() {
                frame
                    .targets
                    .entry(alias.clone())
                    .or_default()
                    .push(super::native::AliasTarget {
                        file: Some(key),
                        host: None,
                        guard: guard.cloned(),
                        allowed: None,
                    });
            }
        }
        ImportDirective::FileHarvest {
            path, alias, types, ..
        } => {
            // Same compiled-defining owner as `FileFull`: an
            // unresolvable path (`defining: None`) binds nothing
            // here, like the old re-resolution early return, and
            // host fallback stays with the readers.
            let Some(key) = sited.defining.clone() else {
                return Ok(frame);
            };
            if let Some(alias) = alias {
                frame
                    .targets
                    .entry(alias.clone())
                    .or_default()
                    .push(super::native::AliasTarget {
                        file: Some(key.clone()),
                        host: None,
                        guard: guard.cloned(),
                        allowed: Some(types.clone()),
                    });
            } else {
                let empty: super::native::AliasTargets = HashMap::new();
                let defining_targets = ctx.all_targets.get(&key).unwrap_or(&empty);
                for name in types {
                    let tag = ctx.snapshot.resolve_tag_with_targets(
                        &key,
                        defining_targets,
                        ctx.type_exports,
                        name,
                    )?;
                    insert_frame_entry(
                        &mut frame,
                        name.clone(),
                        super::state::HarvestEntry {
                            raw: super::state::RawTarget(name.clone()),
                            shape: Some(tag),
                            from_host: false,
                        },
                        path,
                    )?;
                }
            }
        }
    }
    Ok(frame)
}

/// Insert one bare-harvest entry into a frame: same name with an
/// identical shape (or unknown) stays idempotent; distinct shapes
/// in one frame fail closed, mirroring the static walk and the
/// runtime collision owner. Sibling frames never share storage,
/// so disjoint branches reuse names freely.
fn insert_frame_entry(
    frame: &mut ImportFrame,
    name: String,
    entry: super::state::HarvestEntry,
    source: &str,
) -> DiagnosticResult<()> {
    if let Some(existing) = frame.entries.get(&name) {
        match (&existing.shape, &entry.shape) {
            (Some(prev), Some(next)) if !super::typing::tags_equal(prev, next) => {
                return Err(super::diagnostics::typing_harvest_collision(
                    &name,
                    "previous import in same block",
                    source,
                ));
            }
            _ => return Ok(()),
        }
    }
    frame.entries.insert(name, entry);
    Ok(())
}

/// Unit-top harvest bindings for binds: merge every unit-top
/// directive's bare-harvest entries (shapes resolved in their defining
/// namespace). Single owner for the unit-top projection so binds and
/// func-sig binding serve identical harvests. Alias targets stay with
/// `ctx.unit_targets` (never duplicated here); entries from different
/// directives collide on distinct shapes like the static walk and the
/// runtime scope-frame collision.
pub(crate) fn unit_top_harvest_view(
    directives: &[SitedDirective],
    ctx: &BindImportCtx<'_>,
) -> DiagnosticResult<super::state::HarvestBindings> {
    let mut acc = ImportFrame::default();
    for sited in directives.iter().filter(|sited| sited.is_unit_top) {
        let frame = frame_entry_for_directive(sited, ctx)?;
        let source: &str = sited.directive.import_path();
        for (name, entry) in frame.entries {
            insert_frame_entry(&mut acc, name, entry, source)?;
        }
    }
    Ok(acc.entries)
}

/// Seed for unit-top `FUNC` signature resolution: the shared import
/// context plus the precomputed unit-top harvest view. Bundles the
/// five resolver arguments so `closure.rs` never restates them.
pub(crate) struct SigResolveSeed<'a> {
    pub ctx: &'a BindImportCtx<'a>,
    pub unit_top_entries: &'a super::state::HarvestBindings,
}

/// Param half of the signature resolvers: thread the seed through
/// the snapshot owner with unrestricted harvest visibility.
fn resolve_sig_params(
    seed: &SigResolveSeed<'_>,
    name: &str,
    params: &[oxdock_parser::SpelledParam],
) -> DiagnosticResult<Vec<(String, TypeTag, bool)>> {
    seed.ctx.snapshot.resolve_script_params_visible(
        seed.ctx.unit_key,
        seed.ctx.unit_targets,
        seed.ctx.type_exports,
        name,
        params,
        super::typing::ResolveVisibility {
            harvest_visible: None,
            harvest_entries: Some(seed.unit_top_entries),
            // Bind time predates retention: the tables stay.
            local_aliases: None,
            defining_aliases: None,
        },
    )
}

/// Return half of the signature resolvers: resolve the spelling
/// through the seed, then gate `VOID` to return position. Both
/// failures name the function via the shared constructor.
fn resolve_sig_return(
    seed: &SigResolveSeed<'_>,
    name: &str,
    spelling: &str,
) -> DiagnosticResult<TypeTag> {
    seed.ctx
        .snapshot
        .resolve_tag_with_targets_visible(
            seed.ctx.unit_key,
            seed.ctx.unit_targets,
            seed.ctx.type_exports,
            spelling,
            super::typing::ResolveVisibility {
                harvest_visible: None,
                harvest_entries: Some(seed.unit_top_entries),
                // Bind time predates retention: the tables stay.
                local_aliases: None,
                defining_aliases: None,
            },
        )
        .map_err(|err| super::diagnostics::check_func_tag(name, err))
        .and_then(|tag| {
            seed.ctx
                .snapshot
                .check_return_tag(&format!("function `{name}` returns"), &tag)
                .map_err(|err| super::diagnostics::check_func_tag(name, err))?;
            Ok(tag)
        })
}

/// Bind every `FUNC` signature through the seed: the two
/// named resolvers above serve `bind_unit_func_sigs`, so the
/// closure builder owns no spelling logic. Nested rows that a
/// non-unit-top `IMPORT` shadows (or that unit-top tables cannot
/// see) skip instead of aborting or poisoning: the runtime
/// spelling fallback resolves them exactly like before N1.
pub(crate) fn bind_unit_func_sigs_for_seed(
    lowered: &[LoweredStep],
    scopes: &ScopeGraph,
    seed: &SigResolveSeed<'_>,
    directives: &[SitedDirective],
) -> DiagnosticResult<Vec<BoundFuncSig>> {
    bind_unit_func_sigs(
        lowered,
        scopes,
        &mut |name, params| resolve_sig_params(seed, name, params),
        &mut |name, spelling| resolve_sig_return(seed, name, spelling),
        directives,
    )
}

/// One bound variable reference: source name plus the resolved
/// `SlotId`. `None` slot means unresolvable in the walked lexical
/// scope (use-before-declaration or unknown name): kept for
/// diagnostics, never executed.
#[derive(Debug, Clone)]
pub struct BoundVarRef {
    pub name: String,
    pub slot: Option<SlotId>,
    pub scope: ScopeId,
}

/// One bound program fragment per unit: every variable binding with
/// its tag, every variable read with its slot, plus every inline
/// template pre-lowered at its static site. Binds and refs come from
/// the lexical scope pass (dead steps bind nothing); templates come
/// from a separate liveness-blind syntactic pass (`collect_unit_templates`),
/// so liveness-filtered readers (needles, guarded transfers) keep
/// entries the bind walk skips. Both passes share the parser-owned
/// enumeration, so coverage agrees by construction.
/// Bound program for one unit: lexical binds and refs plus the
/// syntactic template precompute plus the bound top-level steps plus
/// the bound expression-inline block bodies. `steps` stays 1:1 with
/// the raw top-level slice by construction
/// (`lower_bound_steps` maps one to one in order), so bound dispatch
/// and raw error positions agree without a second walk.
#[derive(Debug, Default)]
pub struct BoundProgramData {
    pub binds: Vec<BoundBind>,
    pub refs: Vec<BoundVarRef>,
    pub templates: Vec<SitedTemplate>,
    pub steps: Vec<BoundStep>,
}

struct BindState<'a> {
    scopes: &'a ScopeGraph,
    calls: &'a CallGraph,
    ctx: &'a BindImportCtx<'a>,
    directives: &'a [SitedDirective],
    unit_top_entries: &'a super::state::HarvestBindings,
    order_next: usize,
    env: Vec<(ScopeId, Vec<(String, SlotId)>)>,
    imports: Vec<ImportFrame>,
    /// Per-site directive outputs keyed by `ImportSiteId`: each
    /// site's own `AliasTargets` plus bare `HarvestBindings`,
    /// populated once via `frame_entry_for_directive` for unit-top
    /// at init and for walked non-unit-top imports. `shape_for_site`
    /// and alias resolution inspect the site's own entry, never the
    /// overwritten scope-wide map, so same-scope overwrites keep
    /// distinct per-site shapes.
    site_frames: HashMap<super::closure::ImportSiteId, ImportFrame>,
    /// Merged import views borrowed by every bind: the unit base
    /// (`ctx.unit_targets` + `unit_top_entries`) plus all live
    /// frames, rebuilt only on scope push/pop (never per lookup).
    /// Inside `FUNC` bodies the base is the dominance-filtered seed,
    /// never the unit top. Single cache so `ctx.unit_targets` stays
    /// the sole owner of the unit base (borrowed once at init, never
    /// cloned per bind).
    merged_targets: super::native::AliasTargets,
    merged_entries: super::state::HarvestBindings,
    func_depth: usize,
    /// Next unconsumed directive index for the walk-order cursor:
    /// `record_walk_import` consumes non-unit-top sites in walk
    /// order instead of re-lowering steps, so the walk and the
    /// compiled sites can never disagree on classification.
    /// Unit-top sites are skipped (they live in the unit targets).
    /// Monotonic: the walk visits each import leaf once.
    dir_cursor: usize,
    binds: Vec<BoundBind>,
    refs: Vec<BoundVarRef>,
    cursor: HashMap<ScopeId, usize>,
    root_full: Vec<(String, SlotId, usize)>,
}

impl<'a> BindState<'a> {
    fn consume(&mut self, parent: ScopeId) -> DiagnosticResult<ScopeId> {
        let idx = self.order_next;
        self.order_next += 1;
        let node = self
            .scopes
            .scopes
            .get(idx)
            .ok_or_else(super::diagnostics::eval_closure_missing_scope_truncated)?;
        if node.parent != Some(parent) {
            return Err(super::diagnostics::eval_closure_missing_scope_diverged());
        }
        Ok(ScopeId(idx as u32))
    }

    /// O(1) slot linkage: declarations walk in creation order, so
    /// the next slot of the scope must name this binding.
    fn link(&mut self, scope: ScopeId, name: &str) -> DiagnosticResult<SlotId> {
        let pos = self.cursor.entry(scope).or_insert(0);
        let node = self
            .scopes
            .scopes
            .get(scope.0 as usize)
            .ok_or_else(|| super::diagnostics::eval_closure_missing_slot(name))?;
        let slot = *node
            .slots
            .get(*pos)
            .ok_or_else(|| super::diagnostics::eval_closure_missing_slot(name))?;
        *pos += 1;
        let binding = self
            .scopes
            .slots
            .slots
            .get(slot.0 as usize)
            .ok_or_else(|| super::diagnostics::eval_closure_missing_slot(name))?;
        if binding.name != name || binding.scope != scope {
            return Err(super::diagnostics::eval_closure_missing_slot(name));
        }
        Ok(slot)
    }

    fn resolve_ref(&self, name: &str) -> Option<SlotId> {
        let stripped = oxdock_parser::strip_sigil(name);
        for (_, bindings) in self.env.iter().rev() {
            for (declared, slot) in bindings.iter().rev() {
                if declared == stripped {
                    return Some(*slot);
                }
            }
        }
        None
    }

    fn push_ref(&mut self, scope: ScopeId, name: String) {
        let slot = self.resolve_ref(&name);
        self.refs.push(BoundVarRef {
            name: oxdock_parser::strip_sigil(&name).to_string(),
            slot,
            scope,
        });
    }

    /// Lexical reads of one step: immediate expressions via the
    /// parser-owned exhaustive walker (new carriers fail
    /// compilation there), string-carried names invisible to it,
    /// plus boxed sub-commands the main walk never visits as
    /// leaves.
    fn bind_step_refs(&mut self, kind: &StepKind, scope: ScopeId) {
        let mut names: Vec<String> = Vec::new();
        collect_kind_refs(kind, &mut names);
        for name in names {
            self.push_ref(scope, name);
        }
    }

    /// Paired scope push: env frame plus an empty import frame. The
    /// empty frame contributes nothing, so the merged views stay
    /// valid without a rebuild. Single owner for paired pushes so
    /// env and imports can never drift apart.
    fn push_paired(&mut self, scope: ScopeId, vars: Vec<(String, SlotId)>) {
        self.env.push((scope, vars));
        self.imports.push(ImportFrame::default());
    }

    /// Paired scope pop: env frame plus its import frame; rebuild
    /// the merged views only when the popped frame carried imports.
    /// Import-free blocks (the common case: `IF`, `FOR`, `WHILE`,
    /// plain nesting) skip the unit-base clone entirely. Pops run
    /// once per block (not per bind), so even the non-empty rebuild
    /// never pays per lookup. Inside `FUNC` bodies the merge covers
    /// frames only (the seed is `imports[0]`); outside it layers
    /// frames over the unit base.
    fn pop_paired(&mut self) {
        self.env.pop();
        if let Some(popped) = self.imports.pop()
            && (!popped.targets.is_empty() || !popped.entries.is_empty())
        {
            self.rebuild_merged();
        }
    }

    /// Rebuild merged views from the live frames. Runs only on scope
    /// pop and `FUNC` entry/exit (never per bind). Merge order is
    /// oldest-first so inner frames shadow outer harvests (last
    /// wins) and alias targets append in walk order, exactly like
    /// the old per-lookup merge it replaces.
    fn rebuild_merged(&mut self) {
        let (mut targets, mut entries) = if self.func_depth > 0 {
            (
                super::native::AliasTargets::new(),
                super::state::HarvestBindings::new(),
            )
        } else {
            (self.ctx.unit_targets.clone(), self.unit_top_entries.clone())
        };
        for frame in &self.imports {
            for (alias, frame_targets) in &frame.targets {
                targets
                    .entry(alias.clone())
                    .or_default()
                    .extend(frame_targets.iter().cloned());
            }
            for (name, entry) in &frame.entries {
                entries.insert(name.clone(), entry.clone());
            }
        }
        self.merged_targets = targets;
        self.merged_entries = entries;
    }

    /// Apply one lowered frame entry to both the live scope frame
    /// and the merged views. The frame insert stays collision-checked
    /// (same-frame distinct shapes fail with the real source); the
    /// merged insert overwrites (inner shadows outer/base), mirroring
    /// the rebuild order. Disjoint field borrows write both maps in
    /// one pass with no intermediate buffers.
    fn apply_frame_entry(&mut self, entry: ImportFrame, source: &str) -> DiagnosticResult<()> {
        let Some(frame) = self.imports.last_mut() else {
            return Err(super::diagnostics::eval_closure_missing_scope_diverged());
        };
        for (alias, frame_targets) in entry.targets {
            frame
                .targets
                .entry(alias.clone())
                .or_default()
                .extend(frame_targets.iter().cloned());
            self.merged_targets
                .entry(alias)
                .or_default()
                .extend(frame_targets);
        }
        for (name, frame_entry) in entry.entries {
            insert_frame_entry(frame, name.clone(), frame_entry.clone(), source)?;
            self.merged_entries.insert(name, frame_entry);
        }
        Ok(())
    }
}

/// Every variable reference carried by one step kind: immediate
/// expressions, string-carried names (`SET` targets, task vars,
/// `REMOTE` vars, list names, pipe bindings, `Await` payloads),
/// and boxed sub-commands the leaf walk never visits.
fn collect_kind_refs(kind: &StepKind, out: &mut Vec<String>) {
    kind.walk_exprs(&mut |expr| collect_expr_names(expr, out));
    match kind {
        StepKind::Set { var, .. } => out.push(var.clone()),
        StepKind::Await { var } | StepKind::Cancel { var } => out.push(var.clone()),
        StepKind::RemoteBlock { vars, .. } => out.extend(vars.iter().cloned()),
        StepKind::ListAppend { list, .. } => out.push(list.clone()),
        StepKind::WithIo { bindings, .. } | StepKind::WithIoBlock { bindings } => {
            for binding in bindings {
                if let Some(oxdock_parser::PipeTarget::Var { name }) = &binding.pipe {
                    out.push(name.clone());
                }
            }
        }
        StepKind::Bind {
            rhs: oxdock_parser::BindRhs::Await { task_var },
            ..
        } => out.push(task_var.clone()),
        _ => {}
    }
    match kind {
        StepKind::WithIo { cmd, .. } => collect_kind_refs(cmd, out),
        StepKind::Bind {
            rhs: oxdock_parser::BindRhs::Capture(cmd),
            ..
        } => collect_kind_refs(cmd, out),
        _ => {}
    }
}

fn collect_expr_names(expr: &oxdock_parser::Expr, out: &mut Vec<String>) {
    match expr {
        oxdock_parser::Expr::Var { name } => out.push(name.clone()),
        oxdock_parser::Expr::KeyPath { base, .. } => out.push(base.clone()),
        oxdock_parser::Expr::List(items) => {
            for item in items {
                collect_expr_names(item, out);
            }
        }
        oxdock_parser::Expr::Map(pairs) => {
            for (_, value) in pairs {
                collect_expr_names(value, out);
            }
        }
        oxdock_parser::Expr::Call { args, .. } => {
            for arg in args {
                collect_expr_names(arg, out);
            }
        }
        oxdock_parser::Expr::Compare { left, right, .. }
        | oxdock_parser::Expr::Arithmetic { left, right, .. } => {
            collect_expr_names(left, out);
            collect_expr_names(right, out);
        }
        oxdock_parser::Expr::CompiledMath(ops) => {
            for op in ops {
                match op {
                    oxdock_parser::MathOp::Load { name } => out.push(name.clone()),
                    oxdock_parser::MathOp::LoadKeyPath { base, .. } => out.push(base.clone()),
                    oxdock_parser::MathOp::Inspect { name } => out.push(name.clone()),
                    _ => {}
                }
            }
        }
        oxdock_parser::Expr::Not(inner) => collect_expr_names(inner, out),
        oxdock_parser::Expr::Logical { left, right, .. } => {
            collect_expr_names(left, out);
            collect_expr_names(right, out);
        }
        // Inline blocks carry their own lexical scope via the main
        // `child_bodies` walk: collecting their inner reads here
        // would emit duplicates in the outer scope (and resolve
        // block-locals before declaration), so the main walk owns
        // them exclusively.
        oxdock_parser::Expr::Block(_) => {}
        // Qualified const reads resolve through alias targets, never
        // lexical slots; env reads and literals name no binding.
        oxdock_parser::Expr::ConstRef { .. }
        | oxdock_parser::Expr::Env(_)
        | oxdock_parser::Expr::Literal(_)
        | oxdock_parser::Expr::FreshPipe
        | oxdock_parser::Expr::UnsignedIntBoundary(_) => {}
        oxdock_parser::Expr::Inspect { name } => out.push(name.clone()),
    }
}

/// Input bundle for one lexical bind pass: the lowered unit plus
/// its scopes, calls, import directives, compile-time context, and
/// the unit's raw top-level steps. `top_steps` feeds only the
/// infallible `lower_bound_steps` walk, so bound steps stay 1:1 with
/// the raw slice the engine executes; the scope walk still reads
/// `lowered` alone. Named fields so call sites read as documentation
/// and argument order can never drift silently.
pub struct BindProgramInput<'a> {
    pub lowered: &'a [LoweredStep],
    pub scopes: &'a ScopeGraph,
    pub calls: &'a CallGraph,
    pub directives: &'a [SitedDirective],
    pub ctx: &'a BindImportCtx<'a>,
    pub unit_top_entries: &'a super::state::HarvestBindings,
    pub top_steps: &'a [oxdock_parser::Step],
}

/// Bind every declaration and expression read in one lexical pass:
/// scope creation order drives a lockstep cursor (every divergence
/// fails closed), the env stack resolves reads against declarations
/// already walked (RHS and `ASYNC` bodies bind before the LHS
/// inserts, siblings never leak), import frames shadow per scope,
/// and `FUNC` bodies see the dominance-filtered unit root
/// (pre-call declarations for init-called funcs, post-init scope
/// otherwise). Tags resolve lexically (`None` visible set serves
/// frame entries first, then unit-wide tables); `VOID`, syntax,
/// and unknown types fail closed on both paths, never `Any`.
pub fn bind_program(input: BindProgramInput<'_>) -> DiagnosticResult<BoundProgramData> {
    let BindProgramInput {
        lowered,
        scopes,
        calls,
        directives,
        ctx,
        unit_top_entries,
        top_steps,
    } = input;
    let seqs = collect_root_decl_seq(lowered, scopes)?;
    let root_node = scopes
        .scopes
        .get(scopes.root.0 as usize)
        .ok_or_else(super::diagnostics::eval_closure_missing_scope_truncated)?;
    let mut root_full: Vec<(String, SlotId, usize)> = Vec::new();
    for (slot, seq) in root_node.slots.iter().zip(seqs.iter()) {
        let name = scopes
            .slots
            .slots
            .get(slot.0 as usize)
            .map(|binding| binding.name.clone())
            .unwrap_or_default();
        root_full.push((name, *slot, *seq));
    }
    // Per-site outputs for unit-top directives: each site's own
    // targets plus bare entries, so later shape reads never see the
    // overwritten merged map.
    let mut site_frames: HashMap<super::closure::ImportSiteId, ImportFrame> = HashMap::new();
    for sited in directives.iter().filter(|s| s.is_unit_top) {
        // Unit-top lowering is infallible here (bind-time): an
        // unresolvable path binds an empty frame, matching
        // `frame_entry_for_directive` exactly.
        if let Ok(frame) = frame_entry_for_directive(sited, ctx) {
            site_frames.insert(sited.site, frame);
        }
    }
    let mut state = BindState {
        scopes,
        calls,
        ctx,
        directives,
        unit_top_entries,
        order_next: 1,
        env: vec![(scopes.root, Vec::new())],
        imports: vec![ImportFrame::default()],
        site_frames,
        // Single precompute of the unit base: borrowed below, never
        // rebuilt per bind. Scope pushes/pops and `IMPORT` records
        // maintain it incrementally.
        merged_targets: ctx.unit_targets.clone(),
        merged_entries: unit_top_entries.clone(),
        func_depth: 0,
        dir_cursor: 0,
        binds: Vec::new(),
        refs: Vec::new(),
        cursor: HashMap::new(),
        root_full,
    };
    walk_program_lowered(lowered, &mut state, scopes.root)?;
    // Fail-closed cursor exhaustion: every non-unit-top directive
    // must have been consumed by the walk. A compiled site the walk
    // never visits would otherwise bind nothing silently, breaking
    // the 1:1 walk/compile contract in the direction the per-step
    // tripwire cannot see.
    if state.directives[state.dir_cursor..]
        .iter()
        .any(|sited| !sited.is_unit_top)
    {
        return Err(super::diagnostics::eval_closure_missing_scope_diverged());
    }
    // Template precompute rides a syntactic pass, not the scope walk:
    // infallible lowering needs no env, and dead steps keep entries
    // for liveness-blind readers (needles, guarded transfers).
    let mut templates = Vec::new();
    collect_unit_templates(lowered, &mut templates);
    // Bound steps lower from the raw top-level slice, not the folded
    // blocks: one entry per step in order, so the bound sequence is
    // 1:1 with the slice the engine executes. The folded `Block`
    // tree stays the scope walk's input alone; step lowering never
    // re-derives scope counts from block depth. Declaration tags ride
    // the bind walk's rows (same site identity), so no spelling
    // re-resolves here.
    let steps = lower_bound_steps(top_steps, &state.binds, false);
    Ok(BoundProgramData {
        binds: state.binds,
        refs: state.refs,
        templates,
        steps,
    })
}

/// Unit-top leaf positions for dominance: every unit-top leaf
/// (live or dead, `FUNC` or plain) advances the counter exactly
/// like `CallGraph::collect_top_direct`, so root declaration
/// sequences compare directly against `earliest` call indices.
/// Block interiors recurse inline; `FUNC` bodies and structured
/// arms never count (their leaves are not unit-top calls).
fn collect_root_decl_seq(
    lowered: &[LoweredStep],
    scopes: &ScopeGraph,
) -> DiagnosticResult<Vec<usize>> {
    let mut seqs: Vec<usize> = Vec::new();
    let mut idx = 0usize;
    fn walk(
        lowered: &[LoweredStep],
        is_top: bool,
        at_root: bool,
        idx: &mut usize,
        seqs: &mut Vec<usize>,
    ) {
        for node in lowered {
            match node {
                LoweredStep::Block { body, guard, .. } => {
                    if guard
                        .as_ref()
                        .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                    {
                        continue;
                    }
                    // Blocks keep the unit-top leaf counter but leave
                    // the unit-root scope: their declarations bind in
                    // the block scope, never the root.
                    walk(body, is_top, false, idx, seqs);
                }
                LoweredStep::Leaf(step) => {
                    if !is_top {
                        continue;
                    }
                    let at = *idx;
                    *idx += 1;
                    if at_root && step_live(step) && step_decl_binding(&step.kind).is_some() {
                        seqs.push(at);
                    }
                }
            }
        }
    }
    walk(lowered, true, true, &mut idx, &mut seqs);
    let root_len = scopes
        .scopes
        .get(scopes.root.0 as usize)
        .map(|node| node.slots.len())
        .unwrap_or(usize::MAX);
    if seqs.len() != root_len {
        return Err(super::diagnostics::eval_closure_missing_scope_diverged());
    }
    Ok(seqs)
}

fn walk_program_lowered(
    lowered: &[LoweredStep],
    state: &mut BindState<'_>,
    current: ScopeId,
) -> DiagnosticResult<()> {
    for node in lowered {
        match node {
            LoweredStep::Block { body, guard, .. } => {
                if guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    continue;
                }
                let child = state.consume(current)?;
                state.push_paired(child, Vec::new());
                walk_program_lowered(body, state, child)?;
                state.pop_paired();
            }
            LoweredStep::Leaf(step) => {
                walk_program_leaf(step, state, current)?;
            }
        }
    }
    Ok(())
}

/// Collect every inline template in the unit through a syntactic
/// pass over the lowered tree: no guard checks, no scopes, no env.
/// `lower_inline_template` is infallible and scope-free, so dead and
/// other-platform steps lower safely with zero diagnostic drift,
/// while pre-registration needles and guarded remote transfers (which
/// resolve without liveness filtering) find their entries. Body
/// steps arrive through `walk_child_steps`, boxed payloads through
/// `walk_boxed_kinds`, immediates through `walk_raw_strings`: the
/// same parser-owned enumeration the static gate checks, so coverage
/// agrees fragment for fragment by construction.
fn collect_unit_templates(lowered: &[LoweredStep], out: &mut Vec<SitedTemplate>) {
    for node in lowered {
        match node {
            LoweredStep::Block { body, .. } => collect_unit_templates(body, out),
            LoweredStep::Leaf(step) => collect_step_templates(step, out),
        }
    }
}

/// Collect one step plus its full subtree under the step's site.
/// One-line wrapper: the kind visitor below owns immediates, boxed
/// payloads, child steps, and expression-inline blocks, so a future
/// nesting shape lands in exactly one place.
fn collect_step_templates(step: &oxdock_parser::Step, out: &mut Vec<SitedTemplate>) {
    collect_kind_templates(&step.kind, def_site_from_step(step), out);
}

/// Collect one kind's templates: immediates through the shared
/// parser `walk_raw_strings`, boxed payloads (which execute in place
/// under the enclosing dispatch site) through `walk_boxed_kinds`,
/// child steps (which dispatch under their own coordinates) through
/// `walk_child_steps`, and expression-inline blocks (which execute
/// as steps at runtime through `block_value`) through the
/// full-subtree `walk_step_exprs`. Boxed payloads inherit the site;
/// every other subtree keeps its own coordinates. Skips entries
/// already recorded for the site, so one entry serves every repeat
/// within the step, upholding the documented invariant.
fn collect_kind_templates(kind: &StepKind, site: DefSite, out: &mut Vec<SitedTemplate>) {
    kind.walk_raw_strings(&mut |text: &str| {
        if !out
            .iter()
            .any(|entry| entry.site == site && entry.source == text)
        {
            out.push(SitedTemplate {
                site,
                source: text.to_string(),
                template: lower_inline_template(text),
            });
        }
    });
    kind.walk_boxed_kinds(&mut |boxed| {
        collect_kind_templates(boxed, site, out);
    });
    kind.walk_child_steps(&mut |child| {
        collect_step_templates(child, out);
    });
    // Expression-inline blocks run as steps, so their templates
    // pre-lower here too. The parser-owned full-subtree visitor finds
    // every `Expr::Block` once; repeats dedupe by (site, source).
    kind.walk_step_exprs(&mut |expr| {
        if let oxdock_parser::Expr::Block(body) = expr {
            for step in body.iter() {
                collect_step_templates(step, out);
            }
        }
    });
}

fn walk_program_leaf(
    step: &oxdock_parser::Step,
    state: &mut BindState<'_>,
    current: ScopeId,
) -> DiagnosticResult<()> {
    if !step_live(step) {
        return Ok(());
    }
    let root = state.scopes.root;
    if let StepKind::FuncDef {
        name,
        params,
        return_type,
        body,
        ..
    } = &step.kind
    {
        // Header tags resolve in the enclosing `current` scope before
        // the function child scope exists, matching `Bind` headers.
        // Each param and the return push an `is_func` row so lowering
        // consumes them in walk order via the func cursor families.
        let site = def_site_from_step(step);
        let is_unit_top = current == root;
        let func_scope = state.consume(root)?;
        let mut param_frame: Vec<(String, SlotId)> = Vec::with_capacity(params.len());
        for param in params {
            let stripped = oxdock_parser::strip_sigil(&param.name);
            let slot = state.link(func_scope, stripped)?;
            param_frame.push((stripped.to_string(), slot));
        }
        // Second pass over params now that slots exist: resolve tags
        // against the outer merged views (still intact: the func seed
        // below has not replaced them yet) and push `is_func` rows.
        // Zip with the linked frame so slot order matches param order
        // by construction, and validate the resolved header up front.
        let mut resolved_params: Vec<(String, TypeTag, bool)> = Vec::with_capacity(params.len());
        for (param, (_, slot)) in params.iter().zip(param_frame.iter()) {
            let stripped = oxdock_parser::strip_sigil(&param.name);
            let tag = resolve_func_param_tag(state, name, param)?;
            let deps = bind_dep_sites(state, Some(param.type_spelling.as_str()));
            resolved_params.push((stripped.to_string(), tag.clone(), param.optional));
            state.binds.push(BoundBind {
                slot: *slot,
                name: stripped.to_string(),
                tag,
                scope: func_scope,
                is_unit_top,
                is_const: false,
                site,
                is_bind: false,
                is_for: false,
                is_func: true,
                deps,
            });
        }
        super::native::check_script_param_tags(name, &resolved_params)?;
        {
            let tag = resolve_func_return_tag(state, name, return_type)?;
            let deps = bind_dep_sites(state, Some(return_type.as_str()));
            // Return row carries a dummy slot: returns declare no
            // variable, so no scope slot exists. The slot never serves
            // reads; lowering consumes only tag plus deps.
            state.binds.push(BoundBind {
                slot: SlotId(u32::MAX),
                name: func_return_row_name(name),
                tag,
                scope: func_scope,
                is_unit_top,
                is_const: false,
                site,
                is_bind: false,
                is_for: false,
                is_func: true,
                deps,
            });
        }
        let override_root: Vec<(String, SlotId)> = if let Some(&at) = state.calls.earliest.get(name)
        {
            state
                .root_full
                .iter()
                .filter(|(_, _, seq)| *seq < at)
                .map(|(name, slot, _)| (name.clone(), *slot))
                .collect()
        } else {
            state
                .root_full
                .iter()
                .map(|(name, slot, _)| (name.clone(), *slot))
                .collect()
        };
        let mut seed = ImportFrame::default();
        for sited in state
            .directives
            .iter()
            .filter(|sited| sited.is_unit_top)
            .filter(|sited| {
                state
                    .calls
                    .earliest
                    .get(name)
                    .is_none_or(|at| sited.step_idx < *at)
            })
        {
            let entry = frame_entry_for_directive(sited, state.ctx)?;
            let source: &str = sited.directive.import_path();
            for (alias, targets) in entry.targets {
                seed.targets.entry(alias).or_default().extend(targets);
            }
            for (bare, entry) in entry.entries {
                insert_frame_entry(&mut seed, bare, entry, source)?;
            }
        }
        let saved_env = std::mem::take(&mut state.env);
        let saved_imports = std::mem::take(&mut state.imports);
        let saved_targets = std::mem::take(&mut state.merged_targets);
        let saved_entries = std::mem::take(&mut state.merged_entries);
        state.env = vec![(root, override_root), (func_scope, param_frame)];
        state.merged_targets = seed.targets.clone();
        state.merged_entries = seed.entries.clone();
        state.imports = vec![seed];
        state.func_depth += 1;
        let lowered_body = super::closure::lower_blocks(body);
        let outcome = walk_program_lowered(&lowered_body, state, func_scope);
        state.func_depth -= 1;
        state.env = saved_env;
        state.imports = saved_imports;
        state.merged_targets = saved_targets;
        state.merged_entries = saved_entries;
        outcome?;
        return Ok(());
    }
    // Reads bind against declarations already walked: RHS before LHS,
    // loop conditions before loop vars, `ASYNC` bodies before the
    // LHS inserts, siblings never leak.
    state.bind_step_refs(&step.kind, current);
    if let Some((key_var, key_type, var, var_type, in_expr, body)) = peeled_for_kind(&step.kind) {
        // `in_expr` inline blocks evaluate in the enclosing `current`
        // scope before the header declares: bind them first so their
        // rows precede the header rows, matching the lowering order
        // (`in_expr` then header then body). Read directly from the
        // peeled `in_expr`, never `walk_exprs` on the outer wrapper.
        {
            let mut expr_blocks: Vec<&[oxdock_parser::Step]> = Vec::new();
            super::import::collect_top_block_bodies(in_expr, &mut expr_blocks);
            for block_body in expr_blocks {
                if block_body.is_empty() {
                    continue;
                }
                let lowered_body = super::closure::lower_blocks(block_body);
                let expr_child = state.consume(current)?;
                state.push_paired(expr_child, Vec::new());
                walk_program_lowered(&lowered_body, state, expr_child)?;
                state.pop_paired();
            }
        }
        // Loop headers always bind, even with an empty body: the
        // child scope, slots, and key/value tags exist regardless.
        let child = state.consume(current)?;
        let mut frame: Vec<(String, SlotId)> = Vec::new();
        if let Some(key) = key_var {
            let stripped = oxdock_parser::strip_sigil(key);
            // Untyped keys iterate positionally: no declared tag.
            let tag = match key_type {
                Some(spelling) => resolve_nested(state, stripped, spelling)?,
                None => TypeTag::Any,
            };
            let slot = state.link(child, stripped)?;
            frame.push((stripped.to_string(), slot));
            state.binds.push(BoundBind {
                slot,
                name: stripped.to_string(),
                tag,
                scope: child,
                // The header statement sits at `current`, not in the
                // child loop scope: a unit-top header stays gated.
                is_unit_top: current == root,
                is_const: false,
                site: def_site_from_step(step),
                is_bind: false,
                is_for: true,
                is_func: false,
                deps: bind_dep_sites(state, key_type.as_deref()),
            });
        }
        let stripped = oxdock_parser::strip_sigil(var);
        let tag = resolve_nested(state, stripped, var_type)?;
        let slot = state.link(child, stripped)?;
        frame.push((stripped.to_string(), slot));
        state.binds.push(BoundBind {
            slot,
            name: stripped.to_string(),
            tag,
            scope: child,
            // The header statement sits at `current`, not in the
            // child loop scope: a unit-top header stays gated.
            is_unit_top: current == root,
            is_const: false,
            site: def_site_from_step(step),
            is_bind: false,
            is_for: true,
            is_func: false,
            deps: bind_dep_sites(state, Some(var_type)),
        });
        if !body.is_empty() {
            state.push_paired(child, frame);
            let lowered_body = super::closure::lower_blocks(body);
            walk_program_lowered(&lowered_body, state, child)?;
            state.pop_paired();
        }
        // A capture-bind wrapping the loop binds its outer handle in
        // `current` scope after the loop rows, matching
        // `lower_bound_kind` on `BindRhs::Capture` (which lowers `cmd`
        // before `bind_tag_for_site` for the outer var), without
        // re-walking `child_bodies`.
        if let Some((outer_var, outer_spelling, outer_is_const)) = step_decl_binding(&step.kind) {
            let stripped = oxdock_parser::strip_sigil(outer_var);
            let outer_tag = match outer_spelling {
                Some(spelling) => resolve_nested(state, stripped, spelling)?,
                None => TypeTag::String,
            };
            let outer_slot = state.link(current, stripped)?;
            match state.env.last_mut() {
                Some(frame) if frame.0 == current => {
                    frame.1.push((stripped.to_string(), outer_slot));
                }
                _ => return Err(super::diagnostics::eval_closure_missing_slot(stripped)),
            }
            state.binds.push(BoundBind {
                slot: outer_slot,
                name: stripped.to_string(),
                tag: outer_tag,
                scope: current,
                is_unit_top: current == root,
                is_const: outer_is_const,
                site: def_site_from_step(step),
                is_bind: outer_spelling.is_some(),
                is_for: false,
                is_func: false,
                deps: bind_dep_sites(state, outer_spelling),
            });
        }
        return Ok(());
    }
    if let Some((var, spelling, is_const)) = step_decl_binding(&step.kind) {
        // `ASYNC` / capture / inline-block bodies bind before the LHS
        // inserts, so an `ASYNC` body never sees its own handle.
        for lowered_body in super::closure::lowered_children(&step.kind) {
            let child = state.consume(current)?;
            state.push_paired(child, Vec::new());
            walk_program_lowered(&lowered_body, state, child)?;
            state.pop_paired();
        }
        let stripped = oxdock_parser::strip_sigil(var);
        let tag = match spelling {
            Some(spelling) => resolve_nested(state, stripped, spelling)?,
            None => TypeTag::String,
        };
        let slot = state.link(current, stripped)?;
        match state.env.last_mut() {
            Some(frame) if frame.0 == current => frame.1.push((stripped.to_string(), slot)),
            _ => return Err(super::diagnostics::eval_closure_missing_slot(stripped)),
        }
        state.binds.push(BoundBind {
            slot,
            name: stripped.to_string(),
            tag,
            scope: current,
            is_unit_top: current == root,
            is_const,
            site: def_site_from_step(step),
            is_bind: spelling.is_some(),
            is_for: false,
            is_func: false,
            deps: bind_dep_sites(state, spelling),
        });
        return Ok(());
    }
    // Live imports record into the active scope frame as the walk
    // encounters them; unit-top imports already live in the unit
    // targets, so the root frame stays empty.
    if current != root {
        record_walk_import(step, state)?;
    }
    for lowered_body in super::closure::lowered_children(&step.kind) {
        let child = state.consume(current)?;
        state.push_paired(child, Vec::new());
        walk_program_lowered(&lowered_body, state, child)?;
        state.pop_paired();
    }
    Ok(())
}

/// Tag for one declaration through the precomputed merged views:
/// the unit base plus live frames outside functions, the
/// dominance-filtered seed plus live frames inside. No per-lookup
/// rebuild and no `ctx.unit_targets` clone: binds borrow the cache
/// maintained on scope push/pop and `IMPORT` records. Fails closed
/// like the walk (`VOID`, syntax, unknown types never `Any`).
fn resolve_nested(state: &BindState<'_>, var: &str, spelling: &str) -> DiagnosticResult<TypeTag> {
    let ctx = state.ctx;
    ctx.snapshot
        .resolve_tag_with_targets_visible(
            ctx.unit_key,
            &state.merged_targets,
            ctx.type_exports,
            spelling,
            super::typing::ResolveVisibility {
                harvest_visible: None,
                harvest_entries: Some(&state.merged_entries),
                // Bind time predates retention: the tables stay.
                local_aliases: None,
                defining_aliases: None,
            },
        )
        .map_err(|err| super::diagnostics::check_var_tag(var, err))
        .and_then(|tag| {
            ctx.snapshot
                .check_declaration_tag(&format!("binding `${var}` declares"), &tag)
                .map_err(|err| super::diagnostics::check_var_tag(var, err))?;
            Ok(tag)
        })
}

/// Param-position tag resolve for `FUNC` headers: same merged views
/// as `resolve_nested`, but errors name the function param and
/// optional params additionally prove a zero value exists.
fn resolve_func_param_tag(
    state: &BindState<'_>,
    func_name: &str,
    param: &oxdock_parser::SpelledParam,
) -> DiagnosticResult<TypeTag> {
    let clean = oxdock_parser::strip_sigil(&param.name);
    let ctx = state.ctx;
    let tag = ctx
        .snapshot
        .resolve_tag_with_targets_visible(
            ctx.unit_key,
            &state.merged_targets,
            ctx.type_exports,
            &param.type_spelling,
            super::typing::ResolveVisibility {
                harvest_visible: None,
                harvest_entries: Some(&state.merged_entries),
                local_aliases: None,
                defining_aliases: None,
            },
        )
        .map_err(|err| super::diagnostics::func_param_type(func_name, err))?;
    ctx.snapshot
        .check_declaration_tag(&format!("function `{func_name}` param `${clean}`"), &tag)
        .map_err(|err| super::diagnostics::func_param_type(func_name, err))?;
    if param.optional {
        super::native::optional_zero_value(&tag)
            .map(|_| ())
            .map_err(|err| super::diagnostics::func_optional_param(func_name, clean, err))?;
    }
    Ok(tag)
}

/// Return-position tag resolve for `FUNC` headers: `VOID` is legal
/// here (and only here besides handles), so the return gate runs
/// instead of the declaration gate.
fn resolve_func_return_tag(
    state: &BindState<'_>,
    func_name: &str,
    spelling: &str,
) -> DiagnosticResult<TypeTag> {
    let ctx = state.ctx;
    let tag = ctx
        .snapshot
        .resolve_tag_with_targets_visible(
            ctx.unit_key,
            &state.merged_targets,
            ctx.type_exports,
            spelling,
            super::typing::ResolveVisibility {
                harvest_visible: None,
                harvest_entries: Some(&state.merged_entries),
                local_aliases: None,
                defining_aliases: None,
            },
        )
        .map_err(|err| super::diagnostics::check_func_tag(func_name, err))?;
    ctx.snapshot
        .check_return_tag(&format!("function `{func_name}` returns"), &tag)
        .map_err(|err| super::diagnostics::check_func_tag(func_name, err))?;
    Ok(tag)
}

/// Whether one import directive contributes a bare-harvest entry
/// for `word`: alias-free `HostTypes` or `FileHarvest` naming it, or
/// a `HostModule` owning `word`. Aliased harvests and file-full
/// imports provide no bare name, so a bare spelling never depends on
/// them. Single owner for the bare provider check, so frame and
/// unit-top searches agree.
fn directive_provides_bare(
    state: &BindState,
    directive: &super::closure::ImportDirective,
    word: &str,
) -> bool {
    match directive {
        super::closure::ImportDirective::HostModule { host, .. } => state
            .ctx
            .snapshot
            .host_modules
            .get(host)
            .is_some_and(|owned| owned.types.contains_key(word)),
        super::closure::ImportDirective::HostTypes { alias, types, .. } => {
            alias.is_none() && types.iter().any(|t| t == word)
        }
        super::closure::ImportDirective::FileHarvest { alias, types, .. } => {
            alias.is_none() && types.iter().any(|t| t == word)
        }
        super::closure::ImportDirective::FileFull { .. } => false,
    }
}

/// Whether one import directive contributes the alias namespace
/// `word` (host name, file-full alias, or aliased harvest alias).
/// Bare harvests provide no alias. Single owner for the alias
/// provider check, so frame and unit-top searches agree.
fn directive_provides_alias(directive: &super::closure::ImportDirective, word: &str) -> bool {
    match directive {
        super::closure::ImportDirective::HostModule { host, .. } => host == word,
        super::closure::ImportDirective::HostTypes { alias, .. } => {
            alias.as_deref().is_some_and(|a| a == word)
        }
        super::closure::ImportDirective::FileFull { alias, .. } => alias == word,
        super::closure::ImportDirective::FileHarvest { alias, .. } => {
            alias.as_deref().is_some_and(|a| a == word)
        }
    }
}

/// Live alias-provider sites for one `ALIAS::BASE` with per-site
/// shape filtering: innermost frame providing the alias wins
/// (shadowing outer frames exactly like resolution), else unit-top.
/// The winning level is selected ignoring `guard_platform_dead` so a
/// platform-dead inner shadow never falls through to an outer or
/// unit-top alias. Within the winning level platform-dead sites are
/// excluded and the survivors filter by shape with no fallback:
/// `None` means no provider at any level, `Some(vec)` means the
/// winning level had a provider (`vec` may be empty, which fails
/// closed through the empty `ImportAny` gate).
fn alias_provider_sites(
    state: &BindState,
    alias: &str,
    base: &str,
    expected: Option<&TypeTag>,
) -> Option<Vec<super::closure::ImportSiteId>> {
    for frame_state in state.imports.iter().rev() {
        if !frame_has_alias_provider(state, frame_state, alias) {
            continue;
        }
        let mut sites = Vec::new();
        for site in frame_state.sites.iter() {
            let Some(sited) = state.directives.iter().find(|s| s.site == *site) else {
                continue;
            };
            if sited
                .guard
                .as_ref()
                .is_some_and(oxdock_parser::guard_platform_dead)
            {
                continue;
            }
            if !directive_provides_alias(&sited.directive, alias) {
                continue;
            }
            if !site_provides_base(state, site, alias, base) {
                continue;
            }
            sites.push(*site);
        }
        return Some(filter_alias_sites_by_shape(
            state, alias, base, sites, expected,
        ));
    }
    if unit_top_has_alias_provider(state, alias) {
        let mut base_sites = Vec::new();
        for sited in state.directives.iter().filter(|s| s.is_unit_top) {
            if sited
                .guard
                .as_ref()
                .is_some_and(oxdock_parser::guard_platform_dead)
            {
                continue;
            }
            if !directive_provides_alias(&sited.directive, alias) {
                continue;
            }
            if !site_provides_base(state, &sited.site, alias, base) {
                continue;
            }
            base_sites.push(sited.site);
        }
        return Some(filter_alias_sites_by_shape(
            state, alias, base, base_sites, expected,
        ));
    }
    None
}

/// Whether one walked frame contains any alias provider for
/// `alias`, ignoring `guard_platform_dead`. The winning level
/// shadows by alias namespace alone (an inner frame rebinding
/// `AS LIB` shadows the outer one even when the inner module does
/// not export the base); the surviving level then filters by base
/// and shape with no fallthrough. Single owner for the
/// winning-level check so shadowing never falls through a dead
/// inner shadow.
fn frame_has_alias_provider(state: &BindState, frame_state: &ImportFrame, alias: &str) -> bool {
    for site in frame_state.sites.iter() {
        let Some(sited) = state.directives.iter().find(|s| s.site == *site) else {
            continue;
        };
        if directive_provides_alias(&sited.directive, alias) {
            return true;
        }
    }
    false
}

/// Whether any unit-top directive provides `alias`, ignoring guards.
/// Namespace-only, mirroring the frame check above.
fn unit_top_has_alias_provider(state: &BindState, alias: &str) -> bool {
    for sited in state.directives.iter().filter(|s| s.is_unit_top) {
        if directive_provides_alias(&sited.directive, alias) {
            return true;
        }
    }
    false
}

/// Whether one site's directive provides `BASE` under `ALIAS`:
/// the harvested subset must name it, file-full and host modules
/// must own it. Single owner so alias groups never count a
/// namespace that cannot serve the base.
fn site_provides_base(
    state: &BindState,
    site: &super::closure::ImportSiteId,
    alias: &str,
    base: &str,
) -> bool {
    let Some(sited) = state.directives.iter().find(|s| s.site == *site) else {
        return false;
    };
    match &sited.directive {
        super::closure::ImportDirective::HostModule { host, .. } => {
            if host != alias {
                return false;
            }
            state
                .ctx
                .snapshot
                .host_modules
                .get(host)
                .is_some_and(|owned| owned.types.contains_key(base))
        }
        super::closure::ImportDirective::HostTypes {
            alias: got, types, ..
        } => {
            if got.as_deref() != Some(alias) {
                return false;
            }
            types.iter().any(|t| t == base)
        }
        super::closure::ImportDirective::FileFull { alias: got, .. } => {
            if got != alias {
                return false;
            }
            let Some(key) = sited.defining.as_deref() else {
                return false;
            };
            state
                .ctx
                .type_exports
                .get(key)
                .is_some_and(|v| v.iter().any(|e| e == base))
        }
        super::closure::ImportDirective::FileHarvest {
            alias: got, types, ..
        } => {
            if got.as_deref() != Some(alias) {
                return false;
            }
            types.iter().any(|t| t == base)
        }
    }
}

/// Per-site shape filter for `ALIAS::BASE`: keep sites whose own
/// targets resolve the qualified name to the expected tag, plus
/// unknown resolutions. When `expected` is `None`, keep all. No
/// fallback: a winning level with zero shape-matching survivors
/// returns empty so the gate fails closed.
fn filter_alias_sites_by_shape(
    state: &BindState,
    alias: &str,
    base: &str,
    sites: Vec<super::closure::ImportSiteId>,
    expected: Option<&TypeTag>,
) -> Vec<super::closure::ImportSiteId> {
    let Some(want) = expected else {
        return sites;
    };
    let mut kept = Vec::new();
    for site in &sites {
        match qualified_shape_for_site(state, site, alias, base) {
            None => kept.push(*site),
            Some(got) => {
                if super::typing::tags_equal(&got, want) {
                    kept.push(*site);
                }
            }
        }
    }
    kept
}

/// Qualified shape from one site's own targets: resolve
/// `ALIAS::BASE` through the site's recorded `AliasTargets` alone.
/// `None` means unresolvable through this site (conservative keep
/// at the filter, exclusion at the provider check already ran).
fn qualified_shape_for_site(
    state: &BindState,
    site: &super::closure::ImportSiteId,
    alias: &str,
    base: &str,
) -> Option<TypeTag> {
    let frame = state.site_frames.get(site)?;
    let spelling = format!("{}{}{}", alias, oxdock_types::MODULE_SEPARATOR, base);
    state
        .ctx
        .snapshot
        .resolve_tag_with_targets(
            state.ctx.unit_key,
            &frame.targets,
            state.ctx.type_exports,
            &spelling,
        )
        .ok()
}

/// Live bare-provider sites for one word with shape filtering:
/// innermost frame providing the word wins (shadowing outer frames
/// exactly like resolution), else unit-top. The winning level is
/// selected ignoring `guard_platform_dead` so a platform-dead inner
/// shadow never falls through to an outer or unit-top alias. Within
/// the winning level platform-dead sites are excluded and survivors
/// filter by shape with no fallback. `None` means no provider at any
/// level; `Some(vec)` means the winning level had a provider (`vec`
/// may be empty, which fails closed through the empty gate).
fn bare_provider_sites_filtered(
    state: &BindState,
    word: &str,
    expected: Option<&TypeTag>,
) -> Option<Vec<super::closure::ImportSiteId>> {
    for frame_state in state.imports.iter().rev() {
        if !frame_has_bare_provider(state, frame_state, word) {
            continue;
        }
        let mut sites = Vec::new();
        for site in frame_state.sites.iter() {
            let Some(sited) = state.directives.iter().find(|s| s.site == *site) else {
                continue;
            };
            if sited
                .guard
                .as_ref()
                .is_some_and(oxdock_parser::guard_platform_dead)
            {
                continue;
            }
            if directive_provides_bare(state, &sited.directive, word) && !sites.contains(site) {
                sites.push(*site);
            }
        }
        return Some(filter_sites_by_shape(state, word, sites, expected));
    }
    if unit_top_has_bare_provider(state, word) {
        let mut base_sites = Vec::new();
        for sited in state.directives.iter().filter(|s| s.is_unit_top) {
            if sited
                .guard
                .as_ref()
                .is_some_and(oxdock_parser::guard_platform_dead)
            {
                continue;
            }
            if directive_provides_bare(state, &sited.directive, word) {
                base_sites.push(sited.site);
            }
        }
        return Some(filter_sites_by_shape(state, word, base_sites, expected));
    }
    None
}

/// Whether one walked frame contains any bare provider for `word`,
/// ignoring `guard_platform_dead`. Single owner for the winning-level
/// check so shadowing never falls through a dead inner shadow.
fn frame_has_bare_provider(state: &BindState, frame_state: &ImportFrame, word: &str) -> bool {
    for site in frame_state.sites.iter() {
        let Some(sited) = state.directives.iter().find(|s| s.site == *site) else {
            continue;
        };
        if directive_provides_bare(state, &sited.directive, word) {
            return true;
        }
    }
    false
}

/// Whether any unit-top directive provides `word` bare, ignoring
/// guards. Single owner for the unit-top winning-level check.
fn unit_top_has_bare_provider(state: &BindState, word: &str) -> bool {
    for sited in state.directives.iter().filter(|s| s.is_unit_top) {
        if directive_provides_bare(state, &sited.directive, word) {
            return true;
        }
    }
    false
}

/// Shape filter for bare candidates: keep sites whose own shape
/// equals the resolved word shape, plus unknown shapes. When
/// `expected` is `None`, keep all. No fallback: a winning level with
/// zero survivors returns empty so the gate fails closed. Single
/// owner so frame and unit-top paths filter identically.
fn filter_sites_by_shape(
    state: &BindState,
    word: &str,
    sites: Vec<super::closure::ImportSiteId>,
    expected: Option<&TypeTag>,
) -> Vec<super::closure::ImportSiteId> {
    let Some(want) = expected else {
        return sites;
    };
    let mut kept = Vec::new();
    for site in &sites {
        let shape = shape_for_site(state, word, site);
        match shape {
            None => kept.push(*site),
            Some(got) => {
                if super::typing::tags_equal(&got, want) {
                    kept.push(*site);
                }
            }
        }
    }
    kept
}

/// Concrete shape for one bare site from its own directive output,
/// never the overwritten scope-wide map. Host modules and host
/// harvests read the owned host tag; file harvests resolve through
/// the site's own targets (falling back to the recorded entry shape).
/// The importing unit's locals stay isolated (empty unit key), so a
/// same-named unit-top `TYPE` alias can never shadow the site's own harvest
/// shape. `None` means unknown (conservative keep).
fn shape_for_site(
    state: &BindState,
    word: &str,
    site: &super::closure::ImportSiteId,
) -> Option<TypeTag> {
    let sited = state.directives.iter().find(|s| s.site == *site)?;
    match &sited.directive {
        super::closure::ImportDirective::HostModule { host, .. } => {
            state.ctx.snapshot.host_owned_tag_free(host, word)
        }
        super::closure::ImportDirective::HostTypes { host, .. } => {
            state.ctx.snapshot.host_owned_tag_free(host, word)
        }
        super::closure::ImportDirective::FileHarvest { .. } => {
            let frame = state.site_frames.get(site)?;
            if let Ok(tag) = state.ctx.snapshot.resolve_tag_with_targets_visible(
                "",
                &frame.targets,
                state.ctx.type_exports,
                word,
                super::typing::ResolveVisibility {
                    harvest_visible: None,
                    harvest_entries: Some(&frame.entries),
                    local_aliases: None,
                    defining_aliases: None,
                },
            ) {
                return Some(tag);
            }
            frame
                .entries
                .get(word)
                .and_then(|entry| entry.shape.clone())
        }
        super::closure::ImportDirective::FileFull { .. } => None,
    }
}

/// Consulted clauses for one declaration spelling in CNF:
/// conjunction across words, disjunction within each `ImportAny`
/// group, plus transitive `LocalAlias` requirements. `None`
/// (untyped bindings) consults nothing. Local aliases expand
/// transitively with cycle protection; guarded aliases add a
/// liveness clause so a skipped definition fails closed. Bare words
/// consult bare harvests (shape-filtered); qualified `ALIAS::BASE`
/// consults the alias namespace only. Single owner for bind
/// snapshots, so all push sites agree.
fn bind_dep_sites(state: &BindState, spelling: Option<&str>) -> Vec<PreboundTagDep> {
    let Some(spelling) = spelling else {
        return Vec::new();
    };
    let Ok(parsed) = oxdock_parser::parse_spelling(spelling) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();
    collect_spelling_deps(state, &parsed, &mut visited, &mut out);
    out
}

/// Recursive clause collector over one parsed spelling: bare names
/// prefer active frame harvests over unit-top locals (shadowing),
/// expand locals transitively, qualified names gate the alias with
/// per-site shape filtering, generics recurse into name plus args,
/// unions recurse into members. Container and builtin names add no
/// clause.
fn collect_spelling_deps(
    state: &BindState,
    spelled: &oxdock_parser::Spelled,
    visited: &mut HashSet<String>,
    out: &mut Vec<PreboundTagDep>,
) {
    match spelled {
        oxdock_parser::Spelled::Named(name) => {
            if let Some((alias, base)) = name.split_once(oxdock_types::MODULE_SEPARATOR) {
                let expected = resolve_nested(
                    state,
                    "dep",
                    &format!("{alias}{}{base}", oxdock_types::MODULE_SEPARATOR),
                )
                .ok();
                if let Some(sites) = alias_provider_sites(state, alias, base, expected.as_ref()) {
                    push_import_any(out, sites);
                }
                return;
            }
            if TypeTag::builtin(name).is_some() {
                return;
            }
            if frame_provides_bare(state, name) {
                let expected = resolve_nested(state, "dep", name).ok();
                if let Some(sites) = bare_provider_sites_filtered(state, name, expected.as_ref()) {
                    push_import_any(out, sites);
                }
                return;
            }
            if is_local_alias(state, name) {
                if !visited.insert(name.clone()) {
                    return;
                }
                push_local_alias(out, name.clone());
                if let Some(target) = local_alias_target(state, name)
                    && let Ok(inner) = oxdock_parser::parse_spelling(&target)
                {
                    collect_spelling_deps(state, &inner, visited, out);
                }
                return;
            }
            let expected = resolve_nested(state, "dep", name).ok();
            if let Some(sites) = bare_provider_sites_filtered(state, name, expected.as_ref()) {
                push_import_any(out, sites);
            }
        }
        oxdock_parser::Spelled::Generic { name, args, .. } => {
            if let Some((alias, base)) = name.split_once(oxdock_types::MODULE_SEPARATOR) {
                let expected = resolve_nested(
                    state,
                    "dep",
                    &format!("{alias}{}{base}", oxdock_types::MODULE_SEPARATOR),
                )
                .ok();
                if let Some(sites) = alias_provider_sites(state, alias, base, expected.as_ref()) {
                    push_import_any(out, sites);
                }
            } else if TypeTag::builtin(name).is_none() {
                if frame_provides_bare(state, name) {
                    let expected = resolve_nested(state, "dep", name).ok();
                    if let Some(sites) =
                        bare_provider_sites_filtered(state, name, expected.as_ref())
                    {
                        push_import_any(out, sites);
                    }
                } else if is_local_alias(state, name) && visited.insert(name.clone()) {
                    push_local_alias(out, name.clone());
                    if let Some(target) = local_alias_target(state, name)
                        && let Ok(inner) = oxdock_parser::parse_spelling(&target)
                    {
                        collect_spelling_deps(state, &inner, visited, out);
                    }
                } else if !is_local_alias(state, name) {
                    let expected = resolve_nested(state, "dep", name).ok();
                    if let Some(sites) =
                        bare_provider_sites_filtered(state, name, expected.as_ref())
                    {
                        push_import_any(out, sites);
                    }
                }
            }
            for field in args {
                collect_spelling_deps(state, &field.ty, visited, out);
            }
        }
        oxdock_parser::Spelled::Union(members) => {
            for member in members {
                collect_spelling_deps(state, member, visited, out);
            }
        }
        // Literal members depend on no alias, harvest, or import.
        oxdock_parser::Spelled::Literal(_) => {}
    }
}

/// Whether `word` names a unit-local `TYPE` alias in this unit.
fn is_local_alias(state: &BindState, word: &str) -> bool {
    state
        .ctx
        .snapshot
        .raw_aliases
        .get(state.ctx.unit_key)
        .is_some_and(|map| map.contains_key(word))
}

/// Whether any active frame provides a bare harvest for `word`,
/// ignoring `guard_platform_dead` so a platform-dead inner shadow
/// still wins over unit-top locals. Checked before unit-top locals
/// so a block-local import shadows a same-named `TYPE` alias exactly
/// like resolution does.
fn frame_provides_bare(state: &BindState, word: &str) -> bool {
    for frame_state in state.imports.iter() {
        if frame_has_bare_provider(state, frame_state, word) {
            return true;
        }
    }
    false
}

/// Canonical target spelling of one unit-local alias.
fn local_alias_target(state: &BindState, word: &str) -> Option<String> {
    state
        .ctx
        .snapshot
        .raw_aliases
        .get(state.ctx.unit_key)
        .and_then(|map| map.get(word))
        .cloned()
}

/// Push one `ImportAny` clause, preserving CNF conjunction:
/// distinct consulted atoms stay separate conjuncts, never merged
/// into one disjunction. Identical clauses dedup to keep snapshots
/// minimal. Empty clauses are pushed: a winning level with zero live
/// shape-matching survivors fails closed through the gate's empty
/// check.
fn push_import_any(out: &mut Vec<PreboundTagDep>, sites: Vec<super::closure::ImportSiteId>) {
    let mut sites = sites;
    sites.sort_by_key(|s| s.0);
    sites.dedup_by_key(|s| s.0);
    let clause = PreboundTagDep::ImportAny(sites);
    if !out.contains(&clause) {
        out.push(clause);
    }
}

/// Push one `LocalAlias` clause, deduped by name.
fn push_local_alias(out: &mut Vec<PreboundTagDep>, name: String) {
    if out
        .iter()
        .any(|dep| matches!(dep, PreboundTagDep::LocalAlias(existing) if existing == &name))
    {
        return;
    }
    out.push(PreboundTagDep::LocalAlias(name));
}

/// Record one live `IMPORT` step into the active scope frame.
/// Consumes the unit's compiled `SitedDirective`s in walk order
/// instead of re-lowering the step: unit-top sites are skipped
/// (they already live in the unit targets, so the root frame stays
/// empty and no duplicate targets can collide), and the next
/// non-unit-top site must be this import. The shape-plus-path
/// tripwire fails closed on any walk/compile divergence, so a skew
/// can never bind the wrong file or the wrong directive shape.
/// Classification (file-vs-host-vs-bare), span, and guards ride the
/// compiled site, so this walk cannot disagree with expansion or
/// validation on what counts.
fn record_walk_import(
    step: &oxdock_parser::Step,
    state: &mut BindState<'_>,
) -> DiagnosticResult<()> {
    // Single shape owner: `StepKind::import_parts` carries path plus
    // full-vs-harvest in one check, so the tripwire cannot disagree
    // with collection on what counts as an import or which shape it
    // is. The `StepImportKind` match below is exhaustive, so a future
    // import shape fails to compile here instead of binding silently.
    let Some(parts) = step.kind.import_parts() else {
        return Ok(());
    };
    let step_path = parts.path;
    // `state.directives` is a `Copy` shared slice: bind it once so
    // the site borrows below never tie to the `&mut state` borrow,
    // and the verified `step_path` (borrowed from the step, never
    // from `state`) can serve as the frame source with no clone.
    let directives = state.directives;
    let mut cursor = state.dir_cursor;
    while directives
        .get(cursor)
        .is_some_and(|sited| sited.is_unit_top)
    {
        cursor += 1;
    }
    let Some(sited) = directives.get(cursor) else {
        return Err(super::diagnostics::eval_closure_missing_scope_diverged());
    };
    // Shape plus path: a same-path full/harvest skew would otherwise
    // bind the wrong directive silently. Wildcard-free match over
    // both enums, so a future `StepImportKind` or `ImportDirective`
    // variant fails to compile here instead of binding silently.
    let shape_matches = match (parts.kind, &sited.directive) {
        (oxdock_parser::StepImportKind::Full, super::closure::ImportDirective::FileFull { .. })
        | (
            oxdock_parser::StepImportKind::Harvest,
            super::closure::ImportDirective::FileHarvest { .. }
            | super::closure::ImportDirective::HostTypes { .. }
            | super::closure::ImportDirective::HostModule { .. },
        ) => true,
        (
            oxdock_parser::StepImportKind::Full,
            super::closure::ImportDirective::FileHarvest { .. }
            | super::closure::ImportDirective::HostTypes { .. }
            | super::closure::ImportDirective::HostModule { .. },
        )
        | (
            oxdock_parser::StepImportKind::Harvest,
            super::closure::ImportDirective::FileFull { .. },
        ) => false,
    };
    if !shape_matches || sited.directive.import_path() != step_path {
        return Err(super::diagnostics::eval_closure_missing_scope_diverged());
    }
    let ctx = state.ctx;
    let frame = frame_entry_for_directive(sited, ctx)?;
    state.dir_cursor = cursor + 1;
    // Per-site output for later shape reads: the site's own
    // targets plus bare entries, never the overwritten merged map.
    state.site_frames.insert(sited.site, frame.clone());
    // Record the directive site in the live frame (walk order), so a
    // bind declared under this scope snapshots exactly the imports
    // its tag resolution observed. Unit-top imports skip this path
    // (they live in the unit base, gated separately), so the root
    // frame stays empty and unit-top binds snapshot no deps.
    if let Some(live) = state.imports.last_mut() {
        live.sites.push(sited.site);
    }
    // Single owner for frame + merged updates: the helper applies
    // the entry to the live frame (collision-checked) and shadows it
    // into the merged views, so binds borrowing the cache never see
    // a stale projection.
    state.apply_frame_entry(frame, step_path)
}

/// Type names visible through an executed `ImportSiteSet`: host
/// modules and bare host-type harvests whose directive bit is set.
/// Aliased harvests (`AS T`) expose no bare name: they resolve only
/// as `ALIAS::TYPE`. Same-shape host names collapse (one tag);
/// distinct shapes stay qualified-only. Callers union this with
/// unit-local aliases.
pub fn visible_host_types_through_sites(
    directives: &[SitedDirective],
    executed: &super::closure::ImportSiteSet,
    snapshot: &super::state::TypeSnapshot,
) -> Vec<String> {
    use std::collections::BTreeSet;
    let mut bare: BTreeSet<String> = BTreeSet::new();
    let mut module_names: HashMap<String, Vec<(String, TypeTag)>> = HashMap::new();
    for sited in directives {
        if !executed.contains(&sited.site) {
            continue;
        }
        match &sited.directive {
            super::closure::ImportDirective::HostModule { host, .. } => {
                if let Some(owned) = snapshot.host_modules.get(host) {
                    for (name, entry) in &owned.types {
                        module_names
                            .entry(name.clone())
                            .or_default()
                            .push((host.clone(), entry.tag.clone()));
                    }
                }
            }
            super::closure::ImportDirective::HostTypes { .. } => {
                // Single bare-type owner like retention: the host
                // shape (`alias: None` plus non-empty `types`)
                // lives once in `bare_type_harvest`, so visibility
                // cannot disagree with the order and request scans.
                // Aliased harvests never open bare names.
                let Some(super::closure::BareHarvestSite::Host { host, types }) =
                    sited.directive.bare_type_harvest()
                else {
                    continue;
                };
                if let Some(owned) = snapshot.host_modules.get(host) {
                    for ty in types {
                        if owned.types.contains_key(ty) {
                            bare.insert(ty.clone());
                        }
                    }
                }
            }
            super::closure::ImportDirective::FileFull { .. }
            | super::closure::ImportDirective::FileHarvest { .. } => {}
        }
    }
    for (name, holders) in &module_names {
        if holders
            .iter()
            .all(|(_, tag)| super::typing::tags_equal(tag, &holders[0].1))
        {
            bare.insert(name.clone());
        }
    }
    bare.into_iter().collect()
}

#[derive(Debug, Clone)]
pub struct FuncReturnProof {
    pub sym: FuncSymId,
    pub effective_return: TypeTag,
    pub has_return: bool,
    pub falls_through: bool,
}

pub fn async_payload_tag(tag: &TypeTag) -> Option<TypeTag> {
    match tag {
        TypeTag::Handle => Some(TypeTag::Any),
        TypeTag::HandleOf(inner) => Some((**inner).clone()),
        _ => None,
    }
}

/// Single step of proof-body discovery: the leaf body shared by
/// the lowered and raw walkers. `FUNC` bodies recurse explicitly
/// and skip the generic child loop (which would revisit the same
/// body); every other kind recurses through `child_bodies` once.
/// Dead steps contribute nothing. Single owner so the two walkers
/// can never disagree on the set.
fn collect_proof_bodies_step<'a>(
    step: &'a oxdock_parser::Step,
    scopes: &ScopeGraph,
    out: &mut HashMap<ScopeId, &'a [oxdock_parser::Step]>,
) {
    if !step_live(step) {
        return;
    }
    if let StepKind::FuncDef { name, body, .. } = &step.kind {
        if let Some(scope) = func_scope_id(scopes, name, def_site_from_step(step)) {
            out.insert(scope, body.as_slice());
        }
        collect_proof_bodies_raw(body, scopes, out);
        return;
    }
    for child in super::import::child_bodies(&step.kind) {
        collect_proof_bodies_raw(child, scopes, out);
    }
}

/// Proof-body discovery: the return-proof half of the shared
/// `FuncDef` visitation rule. Walks folded `Block` frames (skipping
/// unsatisfiable guards exactly like the scope walk and
/// `collect_sigs`), `FUNC` bodies, and every structured kind and
/// value-block interior through the single `child_bodies` owner
/// (the same definition set `collect_sigs` binds). Raw slices borrow
/// from the walked inputs (never lowered temporaries): `FUNC`
/// bodies borrow from their declaring step, child interiors from
/// their parent step. Single owner for the lowered/raw split, so
/// the two walkers can never disagree on the set.
fn collect_proof_bodies_lowered<'a>(
    lowered: &'a [LoweredStep],
    scopes: &ScopeGraph,
    out: &mut HashMap<ScopeId, &'a [oxdock_parser::Step]>,
) {
    for node in lowered {
        match node {
            LoweredStep::Block { body, guard, .. } => {
                if guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    continue;
                }
                collect_proof_bodies_lowered(body, scopes, out);
            }
            LoweredStep::Leaf(step) => collect_proof_bodies_step(step, scopes, out),
        }
    }
}

/// Raw half of proof-body discovery: linear scan (scope markers
/// ride the steps, never separate nodes), delegating each step to
/// the shared owner above.
fn collect_proof_bodies_raw<'a>(
    steps: &'a [oxdock_parser::Step],
    scopes: &ScopeGraph,
    out: &mut HashMap<ScopeId, &'a [oxdock_parser::Step]>,
) {
    for step in steps {
        collect_proof_bodies_step(step, scopes, out);
    }
}

pub fn prove_unit_func_returns(
    lowered: &[LoweredStep],
    sigs: &[BoundFuncSig],
    scopes: &ScopeGraph,
) -> DiagnosticResult<Vec<FuncReturnProof>> {
    // N2: bodies collected through the same discovery rule as
    // `collect_sigs` (folded `Block` frames, `FUNC` bodies, all
    // structured kind and value-block interiors), so every bound
    // row (unit-top or nested) proves. Raw slices borrow from
    // the walked inputs (never lowered temporaries), so no
    // allocation and no dangling borrows.
    let mut bodies: HashMap<ScopeId, &[oxdock_parser::Step]> = HashMap::new();
    collect_proof_bodies_lowered(lowered, scopes, &mut bodies);
    let mut out = Vec::with_capacity(sigs.len());
    for sig in sigs {
        let Some(body) = bodies.get(&sig.scope).copied() else {
            return Err(super::diagnostics::eval_closure_missing_func_body(
                &sig.name,
            ));
        };
        let effective_return = if sig.is_async {
            async_payload_tag(&sig.return_tag).ok_or_else(|| {
                super::diagnostics::check_async_decl_not_handle(&sig.name, &sig.return_tag)
            })?
        } else {
            sig.return_tag.clone()
        };
        let proof = proof_body(body);
        let is_void = matches!(effective_return, TypeTag::Void);
        if proof.has_return && proof.falls_through && !is_void {
            return Err(super::diagnostics::check_func_fallthrough(
                &sig.name,
                &effective_return,
            ));
        }
        if !proof.has_return {
            if is_void || !proof.falls_through {
                out.push(FuncReturnProof {
                    sym: sig.sym,
                    effective_return,
                    has_return: false,
                    falls_through: proof.falls_through,
                });
                continue;
            }
            return Err(super::diagnostics::check_func_no_return(
                &sig.name,
                &effective_return,
            ));
        }
        if proof.bare_return && !is_void {
            return Err(super::diagnostics::check_func_bare_return(
                &sig.name,
                &effective_return,
            ));
        }
        out.push(FuncReturnProof {
            sym: sig.sym,
            effective_return,
            has_return: true,
            falls_through: proof.falls_through,
        });
    }
    Ok(out)
}

struct ProofOut {
    has_return: bool,
    bare_return: bool,
    falls_through: bool,
}

fn proof_body(steps: &[oxdock_parser::Step]) -> ProofOut {
    let mut out = ProofOut {
        has_return: false,
        bare_return: false,
        falls_through: true,
    };
    for step in steps {
        if !step_live(step) {
            continue;
        }
        if proof_guard_conditional(step.guard.as_ref()) {
            let inner = proof_kind(&step.kind);
            out.has_return |= inner.has_return;
            out.bare_return |= inner.bare_return;
            continue;
        }
        let inner = proof_kind(&step.kind);
        out.has_return |= inner.has_return;
        out.bare_return |= inner.bare_return;
        if !inner.falls_through {
            out.falls_through = false;
            return out;
        }
    }
    out
}

fn proof_guard_conditional(guard: Option<&oxdock_parser::GuardExpr>) -> bool {
    match guard {
        None => false,
        Some(expr) => oxdock_parser::guard_satisfiable(expr) && !oxdock_parser::guard_valid(expr),
    }
}

fn proof_kind(kind: &StepKind) -> ProofOut {
    let live = |falls_through: bool| ProofOut {
        has_return: false,
        bare_return: false,
        falls_through,
    };
    match kind {
        StepKind::Return { is_bare, .. } => ProofOut {
            has_return: true,
            bare_return: *is_bare,
            falls_through: false,
        },
        StepKind::Exit(_) => live(false),
        StepKind::Break | StepKind::Continue => live(true),
        StepKind::If {
            then_body,
            else_ifs,
            else_body,
            ..
        } => {
            let mut out = live(true);
            let mut arms_terminal = true;
            let mut arms: Vec<&[oxdock_parser::Step]> = vec![then_body.as_slice()];
            for (_, arm) in else_ifs {
                arms.push(arm.as_slice());
            }
            for arm in arms {
                let arm_out = proof_body(arm);
                out.has_return |= arm_out.has_return;
                out.bare_return |= arm_out.bare_return;
                arms_terminal &= !arm_out.falls_through;
            }
            match else_body {
                Some(arm) => {
                    let arm_out = proof_body(arm);
                    out.has_return |= arm_out.has_return;
                    out.bare_return |= arm_out.bare_return;
                    arms_terminal &= !arm_out.falls_through;
                }
                None => arms_terminal = false,
            }
            out.falls_through = !arms_terminal;
            out
        }
        StepKind::Switch {
            cases,
            default_body,
            ..
        } => {
            let mut out = live(true);
            let mut arms_terminal = true;
            for (_, arm) in cases {
                let arm_out = proof_body(arm);
                out.has_return |= arm_out.has_return;
                out.bare_return |= arm_out.bare_return;
                arms_terminal &= !arm_out.falls_through;
            }
            match default_body {
                Some(arm) => {
                    let arm_out = proof_body(arm);
                    out.has_return |= arm_out.has_return;
                    out.bare_return |= arm_out.bare_return;
                    arms_terminal &= !arm_out.falls_through;
                }
                None => arms_terminal = false,
            }
            out.falls_through = !arms_terminal;
            out
        }
        StepKind::For { body, .. } | StepKind::While { body, .. } => {
            let body_out = proof_body(body);
            ProofOut {
                has_return: body_out.has_return,
                bare_return: body_out.bare_return,
                falls_through: true,
            }
        }
        StepKind::Timeout { body, .. } | StepKind::Isolated { body, .. } => {
            let inner = proof_body(body);
            ProofOut {
                has_return: inner.has_return,
                bare_return: inner.bare_return,
                falls_through: inner.falls_through,
            }
        }
        // Scope-marker leaf: a parsed `WITH_IO [..] { .. }` block is
        // consumed into an io scope, so block contents (if any) ride
        // as siblings in the linear walk, never as children here.
        StepKind::WithIoBlock { .. } => live(true),
        StepKind::Fail { body, .. } => {
            let inner = proof_body(body);
            ProofOut {
                has_return: inner.has_return,
                bare_return: inner.bare_return,
                falls_through: false,
            }
        }
        StepKind::WithIo { cmd, .. } => proof_kind(cmd),
        StepKind::RemoteBlock { .. } | StepKind::AsyncBlock { .. } => live(true),
        StepKind::FuncDef { .. } => live(true),
        _ => {
            let mut out = live(true);
            for child in super::import::child_bodies(kind) {
                let inner = proof_body(child);
                out.has_return |= inner.has_return;
                out.bare_return |= inner.bare_return;
            }
            out
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CallGraph {
    pub earliest: HashMap<String, usize>,
}

pub fn visible_imports_for_func(
    func: &str,
    calls: &CallGraph,
    unit_directives: &[SitedDirective],
) -> super::closure::ImportSiteSet {
    let unit_top = unit_directives.iter().filter(|sited| sited.is_unit_top);
    let Some(&at) = calls.earliest.get(func) else {
        return unit_top.map(|sited| sited.site).collect();
    };
    unit_top
        .filter(|sited| sited.step_idx < at)
        .map(|sited| sited.site)
        .collect()
}

pub fn build_visible_imports(
    lowered: &[LoweredStep],
    calls: &CallGraph,
    unit_directives: &[SitedDirective],
) -> HashMap<String, super::closure::ImportSiteSet> {
    let mut names: HashSet<String> = calls.earliest.keys().cloned().collect();
    collect_defined_funcs(lowered, &mut names);
    names
        .into_iter()
        .map(|name| {
            let visible = visible_imports_for_func(&name, calls, unit_directives);
            (name, visible)
        })
        .collect()
}

fn step_live(step: &oxdock_parser::Step) -> bool {
    step.guard
        .as_ref()
        .is_none_or(oxdock_parser::guard_satisfiable)
}

fn collect_defined_funcs(lowered: &[LoweredStep], out: &mut HashSet<String>) {
    for node in lowered {
        match node {
            LoweredStep::Block { body, guard, .. } => {
                if guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    continue;
                }
                collect_defined_funcs(body, out);
            }
            LoweredStep::Leaf(step) => collect_slice_defined(std::slice::from_ref(step), out),
        }
    }
}

fn collect_slice_defined(steps: &[oxdock_parser::Step], out: &mut HashSet<String>) {
    for step in steps {
        if !step_live(step) {
            continue;
        }
        if let StepKind::FuncDef { name, .. } = &step.kind {
            out.insert(name.clone());
        }
        for child in super::import::child_bodies(&step.kind) {
            collect_slice_defined(child, out);
        }
    }
}

pub fn build_call_graph(lowered: &[LoweredStep]) -> CallGraph {
    let mut top_direct: HashMap<String, usize> = HashMap::new();
    let mut callees: HashMap<String, Vec<String>> = HashMap::new();
    let mut idx = 0usize;
    collect_top_direct(lowered, &mut top_direct, &mut callees, &mut idx);
    let mut earliest = top_direct;
    for _ in 0..callees.len().saturating_add(1) {
        let mut changed = false;
        for (caller, targets) in callees.clone() {
            let Some(&at) = earliest.get(&caller) else {
                continue;
            };
            for target in targets {
                let entry = earliest.entry(target).or_insert(usize::MAX);
                if *entry > at {
                    *entry = at;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    earliest.retain(|_, at| *at != usize::MAX);
    CallGraph { earliest }
}

fn leaf_names(kind: &StepKind, enter_funcdefs: bool, out: &mut Vec<String>) {
    if let StepKind::Call { name, .. } = kind {
        super::static_check::push_entry_call_name(name, out);
    }
    super::static_check::step_call_names(kind, enter_funcdefs, out);
}

fn collect_top_direct(
    lowered: &[LoweredStep],
    top_direct: &mut HashMap<String, usize>,
    callees: &mut HashMap<String, Vec<String>>,
    idx: &mut usize,
) {
    for node in lowered {
        match node {
            LoweredStep::Block { body, guard, .. } => {
                if guard
                    .as_ref()
                    .is_some_and(|g| !oxdock_parser::guard_satisfiable(g))
                {
                    // Dead blocks never execute, but their leaves still
                    // occupy flat `steps` positions: advance past them so
                    // later call indices stay aligned with the `step_idx`
                    // values `collect_imports` records for the same units
                    // (compared directly in `visible_imports_for_func`).
                    // `lower_blocks` never emits guarded blocks today, so
                    // this fires only for synthetic trees (pinned below).
                    *idx += super::closure::lowered_leaf_count(body);
                    continue;
                }
                collect_top_direct(body, top_direct, callees, idx);
            }
            LoweredStep::Leaf(step) => {
                if let StepKind::FuncDef { name, body, .. } = &step.kind {
                    if step_live(step) {
                        record_funcdef_callees(name, body, callees);
                    }
                    *idx += 1;
                    continue;
                }
                if step_live(step) {
                    let mut names = Vec::new();
                    leaf_names(&step.kind, false, &mut names);
                    for name in names {
                        top_direct
                            .entry(name)
                            .and_modify(|at| *at = (*at).min(*idx))
                            .or_insert(*idx);
                    }
                    for child in super::import::child_bodies(&step.kind) {
                        collect_nested_funcdefs(child, callees);
                    }
                }
                *idx += 1;
            }
        }
    }
}

fn record_funcdef_callees(
    name: &str,
    body: &[oxdock_parser::Step],
    callees: &mut HashMap<String, Vec<String>>,
) {
    let mut names = Vec::new();
    collect_body_calls(body, &mut names);
    callees.entry(name.to_string()).or_default().extend(names);
    collect_nested_funcdefs(body, callees);
}

fn collect_body_calls(steps: &[oxdock_parser::Step], out: &mut Vec<String>) {
    for step in steps {
        if !step_live(step) {
            continue;
        }
        leaf_names(&step.kind, false, out);
    }
}

fn collect_nested_funcdefs(
    steps: &[oxdock_parser::Step],
    callees: &mut HashMap<String, Vec<String>>,
) {
    for step in steps {
        if !step_live(step) {
            continue;
        }
        if let StepKind::FuncDef { name, body, .. } = &step.kind {
            record_funcdef_callees(name, body, callees);
            continue;
        }
        for child in super::import::child_bodies(&step.kind) {
            collect_nested_funcdefs(child, callees);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxdock_parser::{Guard, GuardExpr, Ns, StepKind};

    #[test]
    fn scope_set_tracks_insert_remove_contains() {
        // ScopeSet owns the dense bit mechanics for executed-scope
        // tracking: set on entry, clear on exit. Matched insert and
        // remove round-trip through equality, and the read API
        // (`contains`/`len`/`is_empty`/`iter`) projects exactly the
        // live bits for introspection.
        let mut set = ScopeSet::new();
        assert_eq!(set, ScopeSet::new());
        assert!(set.is_empty());
        assert_eq!(set.len(), 0);
        set.insert(ScopeId(0));
        set.insert(ScopeId(65));
        assert!(set.contains(ScopeId(0)));
        assert!(set.contains(ScopeId(65)));
        assert!(!set.contains(ScopeId(1)));
        assert!(!set.is_empty());
        assert_eq!(set.len(), 2);
        let mut seen: Vec<ScopeId> = set.iter().collect();
        seen.sort_by_key(|id| id.0);
        assert_eq!(seen, vec![ScopeId(0), ScopeId(65)]);
        let mut expected = ScopeSet::new();
        expected.insert(ScopeId(0));
        expected.insert(ScopeId(65));
        assert_eq!(set, expected);
        set.remove(ScopeId(0));
        assert!(!set.contains(ScopeId(0)));
        assert_eq!(set.len(), 1);
        let mut shrunk = ScopeSet::new();
        shrunk.insert(ScopeId(65));
        assert_eq!(set, shrunk);
        set.remove(ScopeId(65));
        assert!(set.is_empty());
        assert_eq!(set, ScopeSet::new());
    }

    fn leaf(kind: StepKind) -> LoweredStep {
        LoweredStep::Leaf(Box::new(oxdock_parser::Step {
            guard: None,
            kind,
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        }))
    }

    #[test]
    fn single_step_markers_fold_to_block() {
        // Shape pin for the R5-c2 cutover: lone and multi-step
        // markers fold through the same stack owner. A lone marker
        // becomes one outer `Block` with one leaf; an
        // open-interior-close run becomes one outer `Block` with
        // three leaves in raw order. Nested openers fold to nested
        // `Block`s carrying their own opener sites, so a `meta`
        // push/pop swap would mis-key the scope graph lookup.
        // Marked steps come from the parser (the only marker owner),
        // never from synthetic literals.
        let single = lower_bound_steps(
            &crate::parse_script("[env:A] {\nBREAK\n}").expect("single block parses"),
            &[],
            false,
        );
        assert_eq!(single.len(), 1);
        assert!(matches!(
            &single[0].kind,
            BoundStepKind::Block { body } if body.len() == 1
        ));
        let multi = lower_bound_steps(
            &crate::parse_script("[env:A] {\nBREAK\nBREAK\nBREAK\n}").expect("multi block parses"),
            &[],
            false,
        );
        assert_eq!(multi.len(), 1);
        match &multi[0].kind {
            BoundStepKind::Block { body } => {
                assert_eq!(body.len(), 3);
                assert!(
                    body.iter()
                        .all(|s| !matches!(s.kind, BoundStepKind::Block { .. }))
                );
            }
            other => panic!("multi-step must fold to Block, got {other:?}"),
        }
        assert_eq!(bound_leaf_count(&single), 1);
        assert_eq!(bound_leaf_count(&multi), 3);
        // Nested run: outer opener at line 2, inner opener at line 4.
        // Expect outer `Block` (site line 2) holding the outer-open
        // leaf, one inner `Block` (site line 4), and the outer-close
        // leaf; the inner `Block` holds its two leaves in raw order.
        let nested = lower_bound_steps(
            &crate::parse_script("[env:A] {\nBREAK\n[env:B] {\nBREAK\nBREAK\n}\nBREAK\n}")
                .expect("nested blocks parse"),
            &[],
            false,
        );
        assert_eq!(nested.len(), 1, "nested run folds to one outer Block");
        let outer_body = match &nested[0].kind {
            BoundStepKind::Block { body } => body,
            other => panic!("nested run must fold to Block, got {other:?}"),
        };
        assert_eq!(nested[0].site, DefSite::new(2, 1));
        assert_eq!(outer_body.len(), 3);
        let inner_body = match &outer_body[1].kind {
            BoundStepKind::Block { body } => body,
            other => panic!("middle element must be the inner Block, got {other:?}"),
        };
        assert_eq!(outer_body[1].site, DefSite::new(4, 1));
        assert_eq!(inner_body.len(), 2);
        assert_eq!(inner_body[0].site, DefSite::new(4, 1));
        assert_eq!(inner_body[1].site, DefSite::new(5, 1));
        assert_eq!(outer_body[0].site, DefSite::new(2, 1));
        assert_eq!(outer_body[2].site, DefSite::new(7, 1));
        assert_eq!(bound_leaf_count(&nested), 4);
    }

    #[test]
    fn bound_lowering_rides_closure_fold() {
        // R5-e pin: `lower_bound_steps` folds through the single
        // `closure::lower_blocks` owner, so a double opener on one
        // step nests two `Block` frames carrying the opener site. A
        // flat map ignoring markers would emit bare leaves and fail
        // the `Block` asserts. Marked steps come from the parser.
        let bound = lower_bound_steps(
            &crate::parse_script("[env:A] {\n[env:B] {\nBREAK\nBREAK\n}\n}")
                .expect("double block parses"),
            &[],
            false,
        );
        assert_eq!(bound.len(), 1, "double opener folds to one outer Block");
        assert_eq!(bound[0].site, DefSite::new(3, 1));
        let outer_body = match &bound[0].kind {
            BoundStepKind::Block { body } => body,
            other => panic!("double opener must fold to Block, got {other:?}"),
        };
        assert_eq!(outer_body.len(), 1);
        assert_eq!(outer_body[0].site, DefSite::new(3, 1));
        let inner_body = match &outer_body[0].kind {
            BoundStepKind::Block { body } => body,
            other => panic!("second level must fold to Block, got {other:?}"),
        };
        assert_eq!(inner_body.len(), 2);
        assert_eq!(bound_leaf_count(&bound), 2);
    }

    fn guarded_leaf(kind: StepKind, guard: GuardExpr) -> LoweredStep {
        LoweredStep::Leaf(Box::new(oxdock_parser::Step {
            guard: Some(guard),
            kind,
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        }))
    }

    fn dead_guard() -> GuardExpr {
        GuardExpr::All(vec![
            GuardExpr::Predicate(Guard::Attr {
                ns: Ns::Bool,
                key: None,
                val: Some("true".to_string()),
            }),
            GuardExpr::Predicate(Guard::Attr {
                ns: Ns::Bool,
                key: None,
                val: Some("false".to_string()),
            }),
        ])
    }

    #[test]
    fn func_body_parents_to_root() {
        let lowered = vec![leaf(StepKind::FuncDef {
            name: "F".to_string(),
            params: Vec::new(),
            return_type: "VOID".to_string(),
            is_async: false,
            body: Vec::new(),
            docs: None,
        })];
        let graph = build_scope_graph(UnitId::ENTRY, &lowered);
        assert_eq!(graph.scopes.len(), 2);
        let func_id = ScopeId(1);
        assert_eq!(graph.parent(func_id), Some(graph.root));
        assert!(matches!(
            graph.kind(func_id),
            Some(ScopeKind::FuncBody { .. })
        ));
    }

    #[test]
    fn nested_blocks_nest_scopes() {
        let lowered = vec![LoweredStep::Block {
            guard: None,
            body: vec![leaf(StepKind::Break)],
            site: DefSite::unknown(),
        }];
        let graph = build_scope_graph(UnitId::ENTRY, &lowered);
        assert_eq!(graph.scopes.len(), 2);
        assert_eq!(graph.parent(ScopeId(1)), Some(graph.root));
    }

    fn bind(var: &str, is_const: bool) -> LoweredStep {
        leaf(StepKind::Bind {
            var: var.to_string(),
            decl_type: "STRING".to_string(),
            is_const,
            rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                name: "$other".to_string(),
            }),
        })
    }

    #[test]
    fn slots_cover_let_params_and_loop_vars() {
        let lowered = vec![
            bind("$a", true),
            leaf(StepKind::FuncDef {
                name: "F".to_string(),
                params: vec![oxdock_parser::SpelledParam {
                    name: "$p".to_string(),
                    type_spelling: "STRING".to_string(),
                    optional: false,
                }],
                return_type: "VOID".to_string(),
                is_async: false,
                body: vec![oxdock_parser::Step {
                    guard: None,
                    kind: StepKind::Bind {
                        var: "$b".to_string(),
                        decl_type: "STRING".to_string(),
                        is_const: false,
                        rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                            name: "$p".to_string(),
                        }),
                    },
                    scope: oxdock_parser::ScopeMarkers::NONE,
                    line: 0,
                    col: 0,
                }],
                docs: None,
            }),
            leaf(StepKind::For {
                key_var: None,
                key_type: None,
                var: "$x".to_string(),
                var_type: "STRING".to_string(),
                in_expr: oxdock_parser::Expr::Var {
                    name: "$items".to_string(),
                },
                body: vec![oxdock_parser::Step {
                    guard: None,
                    kind: StepKind::Break,
                    scope: oxdock_parser::ScopeMarkers::NONE,
                    line: 0,
                    col: 0,
                }],
            }),
        ];
        let graph = build_scope_graph(UnitId::ENTRY, &lowered);
        let names: Vec<&str> = graph
            .slots
            .slots
            .iter()
            .map(|slot| slot.name.as_str())
            .collect();
        assert_eq!(names, ["a", "p", "b", "x"]);
        assert!(graph.slots.slots[0].is_const);
        assert!(!graph.slots.slots[1].is_const);
        assert_eq!(graph.scopes.len(), 3);
        assert_eq!(graph.scopes[0].slots, vec![SlotId(0)]);
        assert_eq!(graph.scopes[1].slots, vec![SlotId(1), SlotId(2)]);
        assert_eq!(graph.scopes[2].slots, vec![SlotId(3)]);
        assert_eq!(graph.slots.slots[3].scope, ScopeId(2));
    }

    #[test]
    fn dead_guarded_bind_declares_no_slot() {
        let lowered = vec![guarded_leaf(
            StepKind::Bind {
                var: "$a".to_string(),
                decl_type: "STRING".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                    name: "$other".to_string(),
                }),
            },
            dead_guard(),
        )];
        let graph = build_scope_graph(UnitId::ENTRY, &lowered);
        assert!(graph.slots.slots.is_empty());
        assert_eq!(graph.scopes.len(), 1);
    }

    #[test]
    fn earliest_call_skips_funcdef_bodies() {
        let call = leaf(StepKind::Call {
            name: "F".to_string(),
            args: Vec::new(),
        });
        let def = leaf(StepKind::FuncDef {
            name: "G".to_string(),
            params: Vec::new(),
            return_type: "VOID".to_string(),
            is_async: false,
            body: vec![oxdock_parser::Step {
                guard: None,
                kind: StepKind::Call {
                    name: "H".to_string(),
                    args: Vec::new(),
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            }],
            docs: None,
        });
        let graph = build_call_graph(&[call, def]);
        assert_eq!(graph.earliest.get("F"), Some(&0));
        assert!(!graph.earliest.contains_key("H"));
    }

    #[test]
    fn transitive_callee_inherits_caller_index() {
        let top = leaf(StepKind::Call {
            name: "OUTER".to_string(),
            args: Vec::new(),
        });
        let outer = leaf(StepKind::FuncDef {
            name: "OUTER".to_string(),
            params: Vec::new(),
            return_type: "VOID".to_string(),
            is_async: false,
            body: vec![oxdock_parser::Step {
                guard: None,
                kind: StepKind::Call {
                    name: "HELPER".to_string(),
                    args: Vec::new(),
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            }],
            docs: None,
        });
        let helper = leaf(StepKind::FuncDef {
            name: "HELPER".to_string(),
            params: Vec::new(),
            return_type: "VOID".to_string(),
            is_async: false,
            body: Vec::new(),
            docs: None,
        });
        let graph = build_call_graph(&[top, outer, helper]);
        assert_eq!(graph.earliest.get("OUTER"), Some(&0));
        assert_eq!(graph.earliest.get("HELPER"), Some(&0));
    }

    #[test]
    fn dead_guarded_calls_do_not_pin_earliest() {
        assert!(!oxdock_parser::guard_satisfiable(&dead_guard()));
        let dead = guarded_leaf(
            StepKind::Call {
                name: "F".to_string(),
                args: Vec::new(),
            },
            dead_guard(),
        );
        let live = leaf(StepKind::Call {
            name: "F".to_string(),
            args: Vec::new(),
        });
        let graph = build_call_graph(&[dead.clone(), live]);
        assert_eq!(graph.earliest.get("F"), Some(&1));
        let only_dead = build_call_graph(&[dead]);
        assert!(!only_dead.earliest.contains_key("F"));
    }

    #[test]
    fn pruned_dead_block_advances_call_index() {
        // Pruned dead-guarded blocks still occupy flat positions:
        // `collect_top_direct` advances past their leaves so later
        // call indices stay aligned with the `step_idx` values
        // `collect_imports` records for the same units.
        // `lower_blocks` never emits guarded blocks today, so the
        // tree is synthetic; without the advance the trailing call
        // stamps 0 instead of 2, shrinking the RHS of
        // `step_idx < call_idx` so valid pre-call imports after
        // the dead block read as hidden.
        let lowered = vec![
            LoweredStep::Block {
                body: vec![leaf(StepKind::Break), leaf(StepKind::Break)],
                guard: Some(dead_guard()),
                site: DefSite::unknown(),
            },
            leaf(StepKind::Call {
                name: "F".to_string(),
                args: Vec::new(),
            }),
        ];
        let graph = build_call_graph(&lowered);
        assert_eq!(
            graph.earliest.get("F"),
            Some(&2),
            "trailing call must keep its flat index"
        );
    }

    #[test]
    fn dead_guarded_body_calls_do_not_propagate() {
        let outer = leaf(StepKind::FuncDef {
            name: "OUTER".to_string(),
            params: Vec::new(),
            return_type: "VOID".to_string(),
            is_async: false,
            body: vec![oxdock_parser::Step {
                guard: Some(dead_guard()),
                kind: StepKind::Call {
                    name: "WIN_HELPER".to_string(),
                    args: Vec::new(),
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            }],
            docs: None,
        });
        let top = leaf(StepKind::Call {
            name: "OUTER".to_string(),
            args: Vec::new(),
        });
        let graph = build_call_graph(&[top, outer]);
        assert_eq!(graph.earliest.get("OUTER"), Some(&0));
        assert!(!graph.earliest.contains_key("WIN_HELPER"));
    }

    fn funcdef(
        name: &str,
        params: Vec<oxdock_parser::SpelledParam>,
        body: Vec<oxdock_parser::Step>,
    ) -> LoweredStep {
        leaf(StepKind::FuncDef {
            name: name.to_string(),
            params,
            return_type: "STRING".to_string(),
            is_async: false,
            body,
            docs: None,
        })
    }

    fn stub_params(
        _name: &str,
        params: &[oxdock_parser::SpelledParam],
    ) -> oxdock_diagnostics::DiagnosticResult<Vec<(String, TypeTag, bool)>> {
        Ok(params
            .iter()
            .map(|param| {
                (
                    oxdock_parser::strip_sigil(&param.name).to_string(),
                    TypeTag::String,
                    param.optional,
                )
            })
            .collect())
    }

    fn stub_return(_name: &str, _spelling: &str) -> oxdock_diagnostics::DiagnosticResult<TypeTag> {
        Ok(TypeTag::String)
    }

    #[test]
    fn func_sigs_bind_params_return_and_scope() {
        let lowered = vec![
            funcdef(
                "F",
                vec![oxdock_parser::SpelledParam {
                    name: "$p".to_string(),
                    type_spelling: "STRING".to_string(),
                    optional: false,
                }],
                Vec::new(),
            ),
            funcdef("G", Vec::new(), Vec::new()),
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let sigs = bind_unit_func_sigs(&lowered, &scopes, &mut stub_params, &mut stub_return, &[])
            .expect("stubs resolve");
        assert_eq!(sigs.len(), 2);
        assert_eq!(sigs[0].sym, FuncSymId(0));
        assert_eq!(sigs[1].sym, FuncSymId(1));
        assert_eq!(sigs[0].params.len(), 1);
        assert_eq!(sigs[0].params[0].0, "p");
        assert!(super::super::typing::tags_equal(
            &sigs[0].return_tag,
            &TypeTag::String
        ));
        assert_eq!(
            sigs[0].scope,
            func_scope_id(&scopes, "F", DefSite::unknown()).expect("func scope")
        );
        assert_eq!(
            sigs[1].scope,
            func_scope_id(&scopes, "G", DefSite::unknown()).expect("func scope")
        );
        assert_ne!(sigs[0].scope, sigs[1].scope);
    }

    #[test]
    fn func_sigs_skip_dead_but_bind_live_nested() {
        // Dead definitions never bind; live nested definitions bind
        // with `is_unit_top: false` (the unit-top cache gate keeps
        // missing them by exact flag, falling back to walk-time
        // resolution exactly like before).
        let lowered = vec![
            LoweredStep::Leaf(Box::new(oxdock_parser::Step {
                guard: Some(dead_guard()),
                kind: StepKind::FuncDef {
                    name: "DEAD".to_string(),
                    params: Vec::new(),
                    return_type: "STRING".to_string(),
                    is_async: false,
                    body: Vec::new(),
                    docs: None,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            })),
            leaf(StepKind::If {
                cond: Box::new(oxdock_parser::Expr::Var {
                    name: "$flag".to_string(),
                }),
                then_body: vec![oxdock_parser::Step {
                    guard: None,
                    kind: StepKind::FuncDef {
                        name: "NESTED".to_string(),
                        params: Vec::new(),
                        return_type: "STRING".to_string(),
                        is_async: false,
                        body: Vec::new(),
                        docs: None,
                    },
                    scope: oxdock_parser::ScopeMarkers::NONE,
                    line: 0,
                    col: 0,
                }],
                else_ifs: Vec::new(),
                else_body: None,
            }),
            LoweredStep::Block {
                guard: None,
                body: vec![funcdef("BLOCKED", Vec::new(), Vec::new())],
                site: DefSite::unknown(),
            },
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let sigs = bind_unit_func_sigs(&lowered, &scopes, &mut stub_params, &mut stub_return, &[])
            .expect("stubs resolve");
        assert_eq!(sigs.len(), 2);
        assert!(sigs.iter().all(|sig| !sig.is_unit_top));
        let nested = sigs
            .iter()
            .find(|sig| sig.name == "NESTED")
            .expect("if-arm sig");
        assert_eq!(
            nested.scope,
            func_scope_id(&scopes, "NESTED", DefSite::unknown()).expect("nested scope")
        );
        let blocked = sigs
            .iter()
            .find(|sig| sig.name == "BLOCKED")
            .expect("block sig");
        assert_eq!(
            blocked.scope,
            func_scope_id(&scopes, "BLOCKED", DefSite::unknown()).expect("block scope")
        );
        assert!(!sigs.iter().any(|sig| sig.name == "DEAD"));
    }

    #[test]
    fn nested_func_sigs_bind_with_scope_identity() {
        // N1 pin plus N2 proofs: the binder's discovery (unit-top leaves, `Block`
        // interiors, `FUNC` bodies, structured kind interiors) binds
        // every live definition the scope walk sees, keyed by unit
        // plus `(name, DefSite)` plus the enclosing `FuncBody`
        // scope. Top-level rows keep `is_unit_top: true` with dense
        // walk-order syms; nested rows bind false and now carry
        // return-proof rows (N2 proves every bound row).
        fn funcdef_at(
            name: &str,
            line: usize,
            col: usize,
            body: Vec<oxdock_parser::Step>,
        ) -> LoweredStep {
            LoweredStep::Leaf(Box::new(oxdock_parser::Step {
                guard: None,
                kind: StepKind::FuncDef {
                    name: name.to_string(),
                    params: Vec::new(),
                    return_type: "STRING".to_string(),
                    is_async: false,
                    body,
                    docs: None,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line,
                col,
            }))
        }
        fn rawdef(name: &str, line: usize, col: usize) -> oxdock_parser::Step {
            // Proof-passing body: every bound row proves in N2, so
            // nested fixtures carry a `RETURN` like their unit-top
            // siblings.
            let body = vec![ret()];
            oxdock_parser::Step {
                guard: None,
                kind: StepKind::FuncDef {
                    name: name.to_string(),
                    params: Vec::new(),
                    return_type: "STRING".to_string(),
                    is_async: false,
                    body,
                    docs: None,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line,
                col,
            }
        }
        fn ret() -> oxdock_parser::Step {
            oxdock_parser::Step {
                guard: None,
                kind: StepKind::Return {
                    expr: Box::new(oxdock_parser::Expr::Var {
                        name: "$x".to_string(),
                    }),
                    is_bare: false,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            }
        }
        let inner_body = vec![rawdef("INNER", 4, 1)];
        let lowered = vec![
            funcdef_at("TOP", 1, 1, vec![ret()]),
            LoweredStep::Block {
                guard: None,
                body: vec![LoweredStep::Leaf(Box::new(rawdef("BLOCKED", 2, 1)))],
                site: DefSite::new(2, 1),
            },
            funcdef_at("OUTER", 3, 1, {
                let mut body = inner_body;
                body.push(ret());
                body
            }),
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let sigs = bind_unit_func_sigs(&lowered, &scopes, &mut stub_params, &mut stub_return, &[])
            .expect("stubs resolve");
        assert_eq!(sigs.len(), 4);
        for (idx, sig) in sigs.iter().enumerate() {
            assert_eq!(sig.sym, FuncSymId(idx as u32));
        }
        let top = &sigs[0];
        assert_eq!(top.name, "TOP");
        assert!(top.is_unit_top);
        let blocked = sigs
            .iter()
            .find(|sig| sig.name == "BLOCKED")
            .expect("block sig");
        assert!(!blocked.is_unit_top);
        assert_eq!(
            blocked.scope,
            func_scope_id(&scopes, "BLOCKED", DefSite::new(2, 1)).expect("block scope")
        );
        let outer = sigs
            .iter()
            .find(|sig| sig.name == "OUTER")
            .expect("outer sig");
        assert!(outer.is_unit_top);
        let inner = sigs
            .iter()
            .find(|sig| sig.name == "INNER")
            .expect("inner sig");
        assert!(!inner.is_unit_top);
        assert_eq!(
            inner.scope,
            func_scope_id(&scopes, "INNER", DefSite::new(4, 1)).expect("inner scope")
        );
        assert_ne!(inner.scope, outer.scope);
        // N2: every bound row proves, nested included.
        let proofs = prove_unit_func_returns(&lowered, &sigs, &scopes).expect("proofs prove");
        assert_eq!(proofs.len(), 4);
        for proof in &proofs {
            assert!(
                sigs.iter().any(|sig| sig.sym == proof.sym),
                "every proof rows a bound sig"
            );
        }
    }

    #[test]
    fn nested_return_proofs_cover_two_levels_and_reject_fallthrough() {
        // N2 proof-discovery pin: `FUNC` inside a `FUNC` body inside
        // a unit-top `FUNC` proves (two-level descent through the
        // raw walker), and a non-`VOID` nested `FUNC` whose body
        // falls through without `RETURN` fails closed.
        fn rawdef_with(
            name: &str,
            line: usize,
            body: Vec<oxdock_parser::Step>,
        ) -> oxdock_parser::Step {
            oxdock_parser::Step {
                guard: None,
                kind: StepKind::FuncDef {
                    name: name.to_string(),
                    params: Vec::new(),
                    return_type: "STRING".to_string(),
                    is_async: false,
                    body,
                    docs: None,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line,
                col: 1,
            }
        }
        fn ret() -> oxdock_parser::Step {
            oxdock_parser::Step {
                guard: None,
                kind: StepKind::Return {
                    expr: Box::new(oxdock_parser::Expr::Var {
                        name: "$x".to_string(),
                    }),
                    is_bare: false,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            }
        }
        // Two-level nest: DEEP lives in MID's body, MID in OUTER's.
        let lowered = vec![LoweredStep::Leaf(Box::new(rawdef_with(
            "OUTER",
            1,
            vec![
                rawdef_with("MID", 2, vec![rawdef_with("DEEP", 3, vec![ret()]), ret()]),
                ret(),
            ],
        )))];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let sigs = bind_unit_func_sigs(&lowered, &scopes, &mut stub_params, &mut stub_return, &[])
            .expect("stubs resolve");
        assert_eq!(sigs.len(), 3);
        assert!(
            sigs.iter()
                .any(|sig| sig.name == "DEEP" && !sig.is_unit_top)
        );
        let proofs = prove_unit_func_returns(&lowered, &sigs, &scopes).expect("deep nest proves");
        assert_eq!(proofs.len(), 3);
        // Fallthrough: a nested non-`VOID` body with no `RETURN`
        // fails closed exactly like a unit-top one.
        let bad = vec![LoweredStep::Leaf(Box::new(rawdef_with(
            "OUTER",
            1,
            vec![rawdef_with("NORET", 2, Vec::new()), ret()],
        )))];
        let bad_scopes = build_scope_graph(UnitId::ENTRY, &bad);
        let bad_sigs =
            bind_unit_func_sigs(&bad, &bad_scopes, &mut stub_params, &mut stub_return, &[])
                .expect("stubs resolve");
        assert!(
            bad_sigs
                .iter()
                .any(|sig| sig.name == "NORET" && !sig.is_unit_top),
            "fallthrough fixture binds a nested row"
        );
        assert!(
            prove_unit_func_returns(&bad, &bad_sigs, &bad_scopes).is_err(),
            "nested fallthrough without RETURN fails closed"
        );
    }

    #[test]
    fn dead_func_body_declares_no_scopes_or_slots() {
        let inner = oxdock_parser::Step {
            guard: None,
            kind: StepKind::Bind {
                var: "$inner".to_string(),
                decl_type: "STRING".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                    name: "$other".to_string(),
                }),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        };
        let lowered = vec![LoweredStep::Leaf(Box::new(oxdock_parser::Step {
            guard: Some(dead_guard()),
            kind: StepKind::FuncDef {
                name: "DEAD".to_string(),
                params: vec![oxdock_parser::SpelledParam {
                    name: "$p".to_string(),
                    type_spelling: "STRING".to_string(),
                    optional: false,
                }],
                return_type: "STRING".to_string(),
                is_async: false,
                body: vec![inner],
                docs: None,
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        }))];
        let graph = build_scope_graph(UnitId::ENTRY, &lowered);
        assert_eq!(graph.scopes.len(), 1);
        assert!(graph.slots.slots.is_empty());
    }

    #[test]
    fn sibling_same_name_funcs_bind_distinct_scopes() {
        fn funcdef_at(name: &str, line: usize, col: usize) -> LoweredStep {
            LoweredStep::Leaf(Box::new(oxdock_parser::Step {
                guard: None,
                kind: StepKind::FuncDef {
                    name: name.to_string(),
                    params: Vec::new(),
                    return_type: "STRING".to_string(),
                    is_async: false,
                    body: Vec::new(),
                    docs: None,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line,
                col,
            }))
        }
        let lowered = vec![funcdef_at("F", 1, 1), funcdef_at("F", 2, 5)];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let first = func_scope_id(&scopes, "F", DefSite::new(1, 1)).expect("first scope");
        let second = func_scope_id(&scopes, "F", DefSite::new(2, 5)).expect("second scope");
        assert_ne!(first, second);
        let sigs = bind_unit_func_sigs(&lowered, &scopes, &mut stub_params, &mut stub_return, &[])
            .expect("stubs resolve");
        assert_eq!(sigs.len(), 2);
        assert_eq!(sigs[0].scope, first);
        assert_eq!(sigs[1].scope, second);
    }

    #[test]
    fn nested_func_sig_unresolvable_at_unit_top_skips() {
        // SEV-1 pin: a nested `FUNC` whose spellings the unit-top
        // tables cannot see skips instead of aborting the closure.
        // Skipping never prunes the subtree: deeper definitions
        // inside the skipped body still bind.
        fn nested_with(spelling: &str, body: Vec<oxdock_parser::Step>) -> LoweredStep {
            LoweredStep::Leaf(Box::new(oxdock_parser::Step {
                guard: None,
                kind: StepKind::FuncDef {
                    name: "INNER".to_string(),
                    params: vec![oxdock_parser::SpelledParam {
                        name: "$x".to_string(),
                        type_spelling: spelling.to_string(),
                        optional: false,
                    }],
                    return_type: "STRING".to_string(),
                    is_async: false,
                    body,
                    docs: None,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 2,
                col: 1,
            }))
        }
        fn rawdef(name: &str, line: usize, col: usize) -> oxdock_parser::Step {
            oxdock_parser::Step {
                guard: None,
                kind: StepKind::FuncDef {
                    name: name.to_string(),
                    params: Vec::new(),
                    return_type: "STRING".to_string(),
                    is_async: false,
                    body: Vec::new(),
                    docs: None,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line,
                col,
            }
        }
        let mut params_no_qualified = |_name: &str, params: &[oxdock_parser::SpelledParam]| {
            for param in params {
                if param.type_spelling.contains("::") {
                    return Err(oxdock_diagnostics::Diagnostic::new(
                        "dsl.test.unknown",
                        "unknown".to_string(),
                        oxdock_diagnostics::Diagnostic::make_fields(&[]),
                    ));
                }
            }
            stub_params(_name, params)
        };
        let lowered = vec![
            funcdef("TOP", Vec::new(), Vec::new()),
            LoweredStep::Block {
                guard: None,
                body: vec![nested_with("L::T", vec![rawdef("DEEP", 3, 1)])],
                site: DefSite::unknown(),
            },
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let sigs = bind_unit_func_sigs(
            &lowered,
            &scopes,
            &mut params_no_qualified,
            &mut stub_return,
            &[],
        )
        .expect("nested failure skips, never aborts");
        let names: Vec<&str> = sigs.iter().map(|sig| sig.name.as_str()).collect();
        assert_eq!(names, vec!["TOP", "DEEP"]);
        assert!(
            sigs.iter()
                .all(|sig| sig.is_unit_top == (sig.name == "TOP"))
        );
    }

    #[test]
    fn nested_func_sig_shadowed_by_block_import_skips() {
        // SEV-1 pin: a nested `FUNC` spelling that a non-unit-top
        // `IMPORT` provides never stores the outer unit-top tag,
        // even when unit-top resolution would succeed. The skip is
        // spelling-specific: an unrelated nested spelling in the
        // same unit still binds.
        use super::super::closure::{ImportDirective, ImportSiteId, SitedDirective};
        let directives = vec![SitedDirective {
            unit: UnitId::ENTRY,
            site: ImportSiteId(0),
            step_idx: 0,
            is_unit_top: false,
            guard: None,
            defining: Some("b.oxfile".to_string()),
            directive: ImportDirective::FileFull {
                path: "b.oxfile".to_string(),
                alias: "L".to_string(),
                span: oxdock_diagnostics::Span::default(),
            },
        }];
        fn nested_named(name: &str, spelling: &str, line: usize) -> LoweredStep {
            LoweredStep::Leaf(Box::new(oxdock_parser::Step {
                guard: None,
                kind: StepKind::FuncDef {
                    name: name.to_string(),
                    params: vec![oxdock_parser::SpelledParam {
                        name: "$x".to_string(),
                        type_spelling: spelling.to_string(),
                        optional: false,
                    }],
                    return_type: "STRING".to_string(),
                    is_async: false,
                    body: Vec::new(),
                    docs: None,
                },
                scope: oxdock_parser::ScopeMarkers::NONE,
                line,
                col: 1,
            }))
        }
        let lowered = vec![LoweredStep::Block {
            guard: None,
            body: vec![
                nested_named("SHADOWED", "L::T", 2),
                nested_named("CLEAN", "STRING", 3),
            ],
            site: DefSite::unknown(),
        }];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let sigs = bind_unit_func_sigs(
            &lowered,
            &scopes,
            &mut stub_params,
            &mut stub_return,
            &directives,
        )
        .expect("shadow skips, never poisons");
        assert_eq!(sigs.len(), 1);
        assert_eq!(sigs[0].name, "CLEAN");
        assert!(!sigs[0].is_unit_top);
    }

    #[test]
    fn func_sigs_propagate_resolver_errors() {
        const FAILING_KEY: &str = "dsl.test.failing";
        let lowered = vec![funcdef("F", Vec::new(), Vec::new())];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let mut failing = |_name: &str, _spelling: &str| {
            stub_return("unreachable", "unreachable").and_then(|_| {
                Err(oxdock_diagnostics::Diagnostic::new(
                    FAILING_KEY,
                    "failing".to_string(),
                    oxdock_diagnostics::Diagnostic::make_fields(&[]),
                ))
            })
        };
        assert!(
            bind_unit_func_sigs(&lowered, &scopes, &mut stub_params, &mut failing, &[]).is_err()
        );
    }

    fn bind_program_stub(
        lowered: &[LoweredStep],
        scopes: &ScopeGraph,
    ) -> DiagnosticResult<BoundProgramData> {
        let snapshot = super::super::state::TypeSnapshot::new();
        let targets = super::super::native::AliasTargets::new();
        let all_targets: HashMap<String, super::super::native::AliasTargets> = HashMap::new();
        let type_exports: HashMap<String, Vec<String>> = HashMap::new();
        let ctx = BindImportCtx {
            unit_key: super::super::import::ENTRY_UNIT,
            unit_targets: &targets,
            all_targets: &all_targets,
            type_exports: &type_exports,
            snapshot: &snapshot,
        };
        bind_program(BindProgramInput {
            lowered,
            scopes,
            calls: &CallGraph::default(),
            directives: &[],
            ctx: &ctx,
            unit_top_entries: &super::super::state::HarvestBindings::new(),
            top_steps: &[],
        })
    }

    fn bind_rhs(var: &str, rhs: &str, is_const: bool) -> LoweredStep {
        leaf(StepKind::Bind {
            var: var.to_string(),
            decl_type: "STRING".to_string(),
            is_const,
            rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                name: rhs.to_string(),
            }),
        })
    }

    fn echo_var(name: &str) -> LoweredStep {
        leaf(StepKind::Echo(oxdock_parser::Arg::Expr(
            oxdock_parser::Expr::Var {
                name: name.to_string(),
            },
        )))
    }

    fn readline(var: &str) -> LoweredStep {
        leaf(StepKind::ReadLine {
            var: var.to_string(),
        })
    }

    #[test]
    fn binds_resolve_tags_and_link_slots() {
        let lowered = vec![bind("$a", true), bind("$b", false), readline("$c")];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let program = bind_program_stub(&lowered, &scopes).expect("stubs resolve");
        assert_eq!(program.binds.len(), 3);
        assert_eq!(program.binds[0].name, "a");
        assert_eq!(program.binds[1].name, "b");
        assert_eq!(program.binds[2].name, "c");
        assert!(program.binds[0].is_const);
        assert!(!program.binds[1].is_const);
        assert!(!program.binds[2].is_const);
        for bind in &program.binds {
            assert_eq!(bind.scope, scopes.root);
            assert!(super::super::typing::tags_equal(
                &bind.tag,
                &TypeTag::String
            ));
        }
        assert_eq!(program.binds[0].slot, SlotId(0));
        assert_eq!(program.binds[1].slot, SlotId(1));
        assert_eq!(program.binds[2].slot, SlotId(2));
        assert_eq!(scopes.slots.slots[1].name, "b");
    }

    #[test]
    fn binds_include_block_local_and_skip_dead() {
        let lowered = vec![
            bind("$top", false),
            guarded_leaf(
                StepKind::Bind {
                    var: "$dead".to_string(),
                    decl_type: "STRING".to_string(),
                    is_const: false,
                    rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                        name: "$other".to_string(),
                    }),
                },
                dead_guard(),
            ),
            LoweredStep::Block {
                guard: None,
                body: vec![bind("$inner", false)],
                site: DefSite::unknown(),
            },
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let program = bind_program_stub(&lowered, &scopes).expect("stubs resolve");
        assert_eq!(program.binds.len(), 2);
        assert_eq!(program.binds[0].name, "top");
        assert_eq!(program.binds[0].slot, SlotId(0));
        assert_eq!(program.binds[1].name, "inner");
        assert_ne!(program.binds[1].scope, scopes.root);
        assert_eq!(program.binds[1].slot, SlotId(1));
    }

    #[test]
    fn empty_for_body_still_binds_loop_vars() {
        // Loop headers declare their variables even with an empty
        // body: the scope, slots, and key/value validation exist
        // regardless of whether the body uses them.
        let lowered = vec![leaf(StepKind::For {
            key_var: None,
            key_type: None,
            var: "$x".to_string(),
            var_type: "STRING".to_string(),
            in_expr: oxdock_parser::Expr::Var {
                name: "$items".to_string(),
            },
            body: Vec::new(),
        })];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        assert_eq!(scopes.scopes.len(), 2);
        let program = bind_program_stub(&lowered, &scopes).expect("empty loop binds");
        assert_eq!(program.binds.len(), 1);
        assert_eq!(program.binds[0].name, "x");
        assert_ne!(program.binds[0].scope, scopes.root);

        // Invalid loop-var types fail closed on empty bodies too.
        let bad = vec![leaf(StepKind::For {
            key_var: None,
            key_type: None,
            var: "$x".to_string(),
            var_type: "NOPE".to_string(),
            in_expr: oxdock_parser::Expr::Var {
                name: "$items".to_string(),
            },
            body: Vec::new(),
        })];
        let scopes = build_scope_graph(UnitId::ENTRY, &bad);
        assert!(bind_program_stub(&bad, &scopes).is_err());
    }

    #[test]
    fn frame_entry_preserves_guard_and_rejects_distinct_harvests() {
        // Guard fidelity without union semantics: the step guard
        // reaches every emitted alias target, while same-frame bare
        // harvests with distinct shapes fail closed (fail-closed on
        // every path per `dsl.typing.ambiguous`, never `STRING|INT`).
        use super::super::closure::{ImportDirective, ImportSiteId, SitedDirective};
        use oxdock_parser::{Guard, GuardExpr, Ns};
        let guard = GuardExpr::Predicate(Guard::Attr {
            ns: Ns::Env,
            key: Some("A".to_string()),
            val: None,
        });
        let snapshot = super::super::state::TypeSnapshot::new();
        let targets = super::super::native::AliasTargets::new();
        let all_targets: HashMap<String, super::super::native::AliasTargets> = HashMap::new();
        let type_exports: HashMap<String, Vec<String>> = HashMap::new();
        {
            let ctx = BindImportCtx {
                unit_key: super::super::import::ENTRY_UNIT,
                unit_targets: &targets,
                all_targets: &all_targets,
                type_exports: &type_exports,
                snapshot: &snapshot,
            };
            let sited = SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: Some(guard.clone()),
                defining: None,
                directive: ImportDirective::HostModule {
                    host: "STD".to_string(),
                    span: oxdock_diagnostics::Span::default(),
                },
            };
            let frame = frame_entry_for_directive(&sited, &ctx).expect("lowers");
            assert_eq!(frame.targets["STD"][0].guard, Some(guard.clone()));
            let unguarded_sited = SitedDirective {
                guard: None,
                ..sited
            };
            let unguarded = frame_entry_for_directive(&unguarded_sited, &ctx).expect("lowers");
            assert_eq!(unguarded.targets["STD"][0].guard, None);
        }
        // Distinct same-frame harvests collide even when guarded.
        let mut frame = ImportFrame::default();
        insert_frame_entry(
            &mut frame,
            "T".to_string(),
            super::super::state::HarvestEntry {
                raw: super::super::state::RawTarget("T".to_string()),
                shape: Some(TypeTag::String),
                from_host: true,
            },
            "a",
        )
        .expect("first harvest inserts");
        assert!(
            insert_frame_entry(
                &mut frame,
                "T".to_string(),
                super::super::state::HarvestEntry {
                    raw: super::super::state::RawTarget("T".to_string()),
                    shape: Some(TypeTag::Int),
                    from_host: true,
                },
                "b",
            )
            .is_err(),
            "distinct same-frame harvests fail closed"
        );
    }

    #[test]
    fn frame_entry_serves_compiled_defining_without_re_resolution() {
        // `frame_entry_for_directive` reads the compiled `defining`
        // key, never re-resolves the path: a file site with
        // `defining: Some` binds its target with no filesystem at
        // all, while `defining: None` binds nothing. A
        // re-resolution implementation would bind nothing in both
        // cases (no files to resolve against), so this pin fails
        // without the defining threading. Both file arms are
        // pinned: `FileFull` plus the aliased `FileHarvest` shape.
        use super::super::closure::{ImportDirective, ImportSiteId, SitedDirective};
        let targets = super::super::native::AliasTargets::new();
        let all_targets: HashMap<String, super::super::native::AliasTargets> = HashMap::new();
        let type_exports: HashMap<String, Vec<String>> = HashMap::new();
        let snapshot = super::super::state::TypeSnapshot::new();
        let ctx = BindImportCtx {
            unit_key: super::super::import::ENTRY_UNIT,
            unit_targets: &targets,
            all_targets: &all_targets,
            type_exports: &type_exports,
            snapshot: &snapshot,
        };
        let resolved = SitedDirective {
            unit: UnitId::ENTRY,
            site: ImportSiteId(0),
            step_idx: 0,
            is_unit_top: false,
            guard: None,
            defining: Some("lib.oxfile".to_string()),
            directive: ImportDirective::FileFull {
                path: "lib.oxfile".to_string(),
                alias: "L".to_string(),
                span: oxdock_diagnostics::Span::default(),
            },
        };
        let frame = frame_entry_for_directive(&resolved, &ctx).expect("resolved binds");
        assert_eq!(
            frame.targets["L"][0].file.as_deref(),
            Some("lib.oxfile"),
            "compiled defining serves the target"
        );
        let unresolved = SitedDirective {
            defining: None,
            ..resolved
        };
        let empty = frame_entry_for_directive(&unresolved, &ctx).expect("unresolved binds empty");
        assert!(
            empty.targets.is_empty(),
            "missing defining binds nothing, got: {:?}",
            empty.targets
        );
        // Aliased `FileHarvest` rides the same compiled key: the
        // target carries the defining file plus the allowed subset,
        // and `None` binds nothing here (host fallback stays with
        // the readers, like the old re-resolution early return).
        let resolved_harvest = SitedDirective {
            unit: UnitId::ENTRY,
            site: ImportSiteId(1),
            step_idx: 1,
            is_unit_top: false,
            guard: None,
            defining: Some("lib.oxfile".to_string()),
            directive: ImportDirective::FileHarvest {
                path: "lib.oxfile".to_string(),
                alias: Some("L".to_string()),
                funcs: Vec::new(),
                types: vec!["T".to_string()],
                span: oxdock_diagnostics::Span::default(),
            },
        };
        let harvest_frame =
            frame_entry_for_directive(&resolved_harvest, &ctx).expect("harvest binds");
        assert_eq!(
            harvest_frame.targets["L"][0].file.as_deref(),
            Some("lib.oxfile"),
            "harvest defining serves the target"
        );
        assert_eq!(
            harvest_frame.targets["L"][0].allowed,
            Some(vec!["T".to_string()]),
            "harvest allowed subset rides the site"
        );
        let unresolved_harvest = SitedDirective {
            defining: None,
            ..resolved_harvest
        };
        let empty_harvest =
            frame_entry_for_directive(&unresolved_harvest, &ctx).expect("harvest binds empty");
        assert!(
            empty_harvest.targets.is_empty(),
            "harvest without defining binds nothing, got: {:?}",
            empty_harvest.targets
        );
    }

    #[test]
    fn init_called_func_body_ignores_post_call_unit_targets() {
        // Binder-level dominance: the seed (imports before the
        // earliest call) is the whole unit-top view inside a
        // function body. `HM` is a valid unit-top alias imported
        // after `F`'s only call, so `F`'s body must fail closed
        // even though `ctx.unit_targets` names it. Cloning the
        // unfiltered unit targets into the body would bind `HM::TAG`
        // and miss the dominance violation entirely.
        use super::super::closure::{ImportDirective, ImportSiteId, SitedDirective};
        use super::super::native::{AliasTarget, AliasTargets};
        let lowered = vec![
            leaf(StepKind::Call {
                name: "F".to_string(),
                args: Vec::new(),
            }),
            func_leaf(
                "F",
                "STRING",
                false,
                vec![
                    raw_step(StepKind::Bind {
                        var: "$x".to_string(),
                        decl_type: "HM::TAG".to_string(),
                        is_const: false,
                        rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                            name: "$other".to_string(),
                        }),
                    }),
                    ret_step(),
                ],
            ),
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let calls = build_call_graph(&lowered);
        assert_eq!(calls.earliest.get("F"), Some(&0));
        let directives = vec![SitedDirective {
            unit: UnitId::ENTRY,
            site: ImportSiteId(0),
            step_idx: 1,
            is_unit_top: true,
            guard: None,
            defining: None,
            directive: ImportDirective::HostTypes {
                host: "TEST".to_string(),
                alias: Some("HM".to_string()),
                types: vec!["TAG".to_string()],
                span: oxdock_diagnostics::Span::default(),
            },
        }];
        let mut targets: AliasTargets = HashMap::new();
        targets.insert(
            "HM".to_string(),
            vec![AliasTarget {
                file: None,
                host: Some("TEST".to_string()),
                guard: None,
                allowed: Some(vec!["TAG".to_string()]),
            }],
        );
        let all_targets: HashMap<String, AliasTargets> = HashMap::new();
        let type_exports: HashMap<String, Vec<String>> = HashMap::new();
        let mut snapshot = super::super::state::TypeSnapshot::new();
        snapshot.insert_host_type("TEST", "TAG", TypeTag::String);
        {
            let ctx = BindImportCtx {
                unit_key: super::super::import::ENTRY_UNIT,
                unit_targets: &targets,
                all_targets: &all_targets,
                type_exports: &type_exports,
                snapshot: &snapshot,
            };
            let err = bind_program(BindProgramInput {
                lowered: &lowered,
                scopes: &scopes,
                calls: &calls,
                directives: &directives,
                ctx: &ctx,
                unit_top_entries: &super::super::state::HarvestBindings::new(),
                top_steps: &[],
            })
            .expect_err("post-call alias must stay invisible in init-called body");
            let msg = format!("{err:#}");
            assert!(msg.contains("HM"), "names the late alias, got: {msg}");
        }
    }

    #[test]
    fn binds_propagate_resolver_errors() {
        // Unknown spellings fail closed through the real snapshot
        // path (no injected resolver): the declaration gate names
        // the stripped binding.
        let lowered = vec![leaf(StepKind::Bind {
            var: "$a".to_string(),
            decl_type: "NOPE".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                name: "$other".to_string(),
            }),
        })];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let err = bind_program_stub(&lowered, &scopes).expect_err("unknown type fails");
        let msg = format!("{err:#}");
        assert!(msg.contains('a'), "names the binding: {msg}");
        assert!(!msg.contains("$$"), "single sigil only: {msg}");
    }

    #[test]
    fn binds_reject_nested_void_and_unknown() {
        let bad_void = vec![LoweredStep::Block {
            guard: None,
            body: vec![leaf(StepKind::Bind {
                var: "$x".to_string(),
                decl_type: "VOID".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                    name: "$other".to_string(),
                }),
            })],
            site: DefSite::unknown(),
        }];
        let scopes = build_scope_graph(UnitId::ENTRY, &bad_void);
        assert!(bind_program_stub(&bad_void, &scopes).is_err());

        let bad_unknown = vec![LoweredStep::Block {
            guard: None,
            body: vec![leaf(StepKind::Bind {
                var: "$x".to_string(),
                decl_type: "NOPE".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                    name: "$other".to_string(),
                }),
            })],
            site: DefSite::unknown(),
        }];
        let scopes = build_scope_graph(UnitId::ENTRY, &bad_unknown);
        assert!(bind_program_stub(&bad_unknown, &scopes).is_err());
    }

    #[test]
    fn binds_fail_closed_on_scope_mismatch() {
        let lowered = vec![bind("$a", false), bind("$b", false)];
        let scopes = build_scope_graph(UnitId::ENTRY, &[bind("$a", false)]);
        let err = bind_program_stub(&lowered, &scopes).expect_err("slot must align");
        assert_eq!(
            err.key(),
            super::super::diagnostics::KEY_EVAL_CLOSURE_MISSING
        );
    }

    #[test]
    fn shadow_use_before_declaration_resolves_lexically() {
        let lowered = vec![
            bind_rhs("$x", "$other", false),
            LoweredStep::Block {
                guard: None,
                body: vec![
                    bind_rhs("$y", "$x", false),
                    // Self-read binds before the LHS declares: this
                    // must see the outer `$x`, never its own slot.
                    bind_rhs("$x", "$x", false),
                    echo_var("$x"),
                ],
                site: DefSite::unknown(),
            },
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let program = bind_program_stub(&lowered, &scopes).expect("binds hold");
        let outer = SlotId(0);
        let inner = SlotId(2);
        assert_eq!(program.binds[0].slot, outer);
        assert_eq!(program.binds[2].slot, inner);
        let x_slots: Vec<Option<SlotId>> = program
            .refs
            .iter()
            .filter(|r| r.name == "x")
            .map(|r| r.slot)
            .collect();
        // Walk order: `LET $y` RHS, self-read RHS, trailing `ECHO`.
        // `$other` reads resolve to no slot (never declared).
        assert_eq!(x_slots, vec![Some(outer), Some(outer), Some(inner)]);
    }

    fn host_import_leaf() -> LoweredStep {
        leaf(StepKind::ImportFuncs {
            path: "TEST".to_string(),
            alias: None,
            func_names: Vec::new(),
            type_names: Vec::new(),
        })
    }

    fn qualified_bind(var: &str) -> LoweredStep {
        leaf(StepKind::Bind {
            var: var.to_string(),
            decl_type: "TEST::TAG".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                name: "$other".to_string(),
            }),
        })
    }

    fn bind_with_host_snapshot(
        lowered: &[LoweredStep],
        scopes: &ScopeGraph,
        snapshot: &super::super::state::TypeSnapshot,
    ) -> DiagnosticResult<BoundProgramData> {
        let targets = super::super::native::AliasTargets::new();
        let all_targets: HashMap<String, super::super::native::AliasTargets> = HashMap::new();
        let type_exports: HashMap<String, Vec<String>> = HashMap::new();
        let table = oxdock_parser::ModuleTable::default();
        // Production path: the walk consumes compiled directives,
        // never re-lowers steps. Compile them here through the same
        // `lower_imports` owner (no files exist, so bare markers stay
        // file-shaped).
        let directives = super::super::closure::with_sites(
            UnitId::ENTRY,
            super::super::closure::lower_imports(lowered, &table, |_| false),
        );
        let ctx = BindImportCtx {
            unit_key: super::super::import::ENTRY_UNIT,
            unit_targets: &targets,
            all_targets: &all_targets,
            type_exports: &type_exports,
            snapshot,
        };
        bind_program(BindProgramInput {
            lowered,
            scopes,
            calls: &CallGraph::default(),
            directives: &directives,
            ctx: &ctx,
            unit_top_entries: &super::super::state::HarvestBindings::new(),
            top_steps: &[],
        })
    }

    #[test]
    fn block_import_serves_repeated_binds_through_merged_views() {
        // Production path (`bind_program`): a block-level `IMPORT`
        // records once into the merged views, and every later bind in
        // the same block borrows the cache (no per-lookup rebuild).
        // Both binds must resolve the host tag identically.
        let lowered = vec![LoweredStep::Block {
            guard: None,
            body: vec![
                host_import_leaf(),
                qualified_bind("$a"),
                qualified_bind("$b"),
            ],
            site: DefSite::unknown(),
        }];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let mut snapshot = super::super::state::TypeSnapshot::new();
        snapshot.insert_host_type("TEST", "TAG", TypeTag::String);
        let program =
            bind_with_host_snapshot(&lowered, &scopes, &snapshot).expect("block binds resolve");
        assert_eq!(program.binds.len(), 2);
        for bind in &program.binds {
            assert!(super::super::typing::tags_equal(
                &bind.tag,
                &TypeTag::String
            ));
        }
    }

    #[test]
    fn block_import_does_not_leak_to_sibling_after_pop() {
        // Pop rebuilds the merged views from the remaining frames, so
        // a sibling block never observes the first block's `IMPORT`.
        // If the cache leaked, this program would bind cleanly; it
        // must fail closed on the sibling instead.
        let lowered = vec![
            LoweredStep::Block {
                guard: None,
                body: vec![host_import_leaf(), qualified_bind("$a")],
                site: DefSite::unknown(),
            },
            LoweredStep::Block {
                guard: None,
                body: vec![qualified_bind("$b")],
                site: DefSite::unknown(),
            },
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let mut snapshot = super::super::state::TypeSnapshot::new();
        snapshot.insert_host_type("TEST", "TAG", TypeTag::String);
        let err = bind_with_host_snapshot(&lowered, &scopes, &snapshot)
            .expect_err("sibling must not see the import");
        assert_eq!(err.key(), super::super::diagnostics::KEY_DSL_CHECK_VAR_TAG);
        assert!(format!("{err:#}").contains('b'), "names sibling: {err:#}");
    }

    #[test]
    fn block_bare_harvest_shadows_outer_and_restores_after_pop() {
        // `merged_entries` shadowing through the production path:
        // the unit-top bare `TAG` is `STRING`; a block-local bare
        // `IMPORT [TYPE TAG FROM TEST]` (`INT`) shadows it for binds
        // in that block only. The sibling block after the pop must
        // see `STRING` again. A stale cache would serve one shape in
        // both blocks.
        fn bare_bind(var: &str) -> LoweredStep {
            leaf(StepKind::Bind {
                var: var.to_string(),
                decl_type: "TAG".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                    name: "$other".to_string(),
                }),
            })
        }
        let lowered = vec![
            LoweredStep::Block {
                guard: None,
                body: vec![
                    leaf(StepKind::ImportFuncs {
                        path: "TEST".to_string(),
                        alias: None,
                        func_names: Vec::new(),
                        type_names: vec!["TAG".to_string()],
                    }),
                    bare_bind("$a"),
                ],
                site: DefSite::unknown(),
            },
            LoweredStep::Block {
                guard: None,
                body: vec![bare_bind("$b")],
                site: DefSite::unknown(),
            },
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let mut snapshot = super::super::state::TypeSnapshot::new();
        snapshot.insert_host_type("TEST", "TAG", TypeTag::Int);
        let mut unit_top_entries = super::super::state::HarvestBindings::new();
        unit_top_entries.insert(
            "TAG".to_string(),
            super::super::state::HarvestEntry {
                raw: super::super::state::RawTarget("TAG".to_string()),
                shape: Some(TypeTag::String),
                from_host: true,
            },
        );
        let targets = super::super::native::AliasTargets::new();
        let all_targets: HashMap<String, super::super::native::AliasTargets> = HashMap::new();
        let type_exports: HashMap<String, Vec<String>> = HashMap::new();
        let mut table = oxdock_parser::ModuleTable::default();
        table.modules.insert("TEST".to_string(), None);
        // Production path: the walk consumes compiled directives.
        // Compile them through the same `lower_imports` owner (no
        // files exist, so the `TEST` harvest stays host-shaped).
        let directives = super::super::closure::with_sites(
            UnitId::ENTRY,
            super::super::closure::lower_imports(&lowered, &table, |_| false),
        );
        let ctx = BindImportCtx {
            unit_key: super::super::import::ENTRY_UNIT,
            unit_targets: &targets,
            all_targets: &all_targets,
            type_exports: &type_exports,
            snapshot: &snapshot,
        };
        let program = bind_program(BindProgramInput {
            lowered: &lowered,
            scopes: &scopes,
            calls: &CallGraph::default(),
            directives: &directives,
            ctx: &ctx,
            unit_top_entries: &unit_top_entries,
            top_steps: &[],
        })
        .expect("shadowed binds resolve");
        assert_eq!(program.binds.len(), 2);
        assert!(
            super::super::typing::tags_equal(&program.binds[0].tag, &TypeTag::Int),
            "block sees the shadowing harvest"
        );
        assert!(
            super::super::typing::tags_equal(&program.binds[1].tag, &TypeTag::String),
            "sibling sees the outer harvest after pop"
        );
    }

    #[test]
    fn walk_diverges_on_skewed_compiled_directives() {
        // The bind walk consumes compiled `SitedDirective`s in walk
        // order instead of re-lowering steps: the next non-unit-top
        // site must be the walked import. A skewed directive list
        // (right shape, wrong path) fails closed with the divergence
        // diagnostic instead of binding the wrong file.
        use super::super::closure::{ImportDirective, ImportSiteId, SitedDirective};
        let lowered = vec![LoweredStep::Block {
            guard: None,
            body: vec![leaf(StepKind::ImportFuncs {
                path: "TEST".to_string(),
                alias: None,
                func_names: Vec::new(),
                type_names: vec!["TAG".to_string()],
            })],
            site: DefSite::unknown(),
        }];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let mut snapshot = super::super::state::TypeSnapshot::new();
        snapshot.insert_host_type("TEST", "TAG", TypeTag::Int);
        let targets = super::super::native::AliasTargets::new();
        let all_targets: HashMap<String, super::super::native::AliasTargets> = HashMap::new();
        let type_exports: HashMap<String, Vec<String>> = HashMap::new();
        let directives = vec![SitedDirective {
            unit: UnitId::ENTRY,
            site: ImportSiteId(0),
            step_idx: 0,
            is_unit_top: false,
            guard: None,
            defining: None,
            directive: ImportDirective::FileHarvest {
                path: "OTHER".to_string(),
                alias: None,
                funcs: Vec::new(),
                types: vec!["TAG".to_string()],
                span: oxdock_diagnostics::Span::default(),
            },
        }];
        let ctx = BindImportCtx {
            unit_key: super::super::import::ENTRY_UNIT,
            unit_targets: &targets,
            all_targets: &all_targets,
            type_exports: &type_exports,
            snapshot: &snapshot,
        };
        let err = bind_program(BindProgramInput {
            lowered: &lowered,
            scopes: &scopes,
            calls: &CallGraph::default(),
            directives: &directives,
            ctx: &ctx,
            unit_top_entries: &super::super::state::HarvestBindings::new(),
            top_steps: &[],
        })
        .expect_err("skewed directives must diverge");
        assert_eq!(
            err.key(),
            super::super::diagnostics::KEY_EVAL_CLOSURE_MISSING,
            "divergence is fail-closed: {err:#}"
        );
    }

    #[test]
    fn walk_diverges_on_same_path_shape_skew() {
        // The tripwire checks shape alongside path: a walked
        // `ImportFile` step must not consume a `FileHarvest`
        // directive for the same path (or vice versa). Paths alone
        // would agree here, so a path-only gate would bind the wrong
        // directive silently.
        use super::super::closure::{ImportDirective, ImportSiteId, SitedDirective};
        let lowered = vec![LoweredStep::Block {
            guard: None,
            body: vec![leaf(StepKind::ImportFile {
                path: "lib".to_string(),
                alias: "L".to_string(),
            })],
            site: DefSite::unknown(),
        }];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let snapshot = super::super::state::TypeSnapshot::new();
        let targets = super::super::native::AliasTargets::new();
        let all_targets: HashMap<String, super::super::native::AliasTargets> = HashMap::new();
        let type_exports: HashMap<String, Vec<String>> = HashMap::new();
        let directives = vec![SitedDirective {
            unit: UnitId::ENTRY,
            site: ImportSiteId(0),
            step_idx: 0,
            is_unit_top: false,
            guard: None,
            defining: None,
            directive: ImportDirective::FileHarvest {
                path: "lib".to_string(),
                alias: Some("L".to_string()),
                funcs: Vec::new(),
                types: vec!["T".to_string()],
                span: oxdock_diagnostics::Span::default(),
            },
        }];
        let ctx = BindImportCtx {
            unit_key: super::super::import::ENTRY_UNIT,
            unit_targets: &targets,
            all_targets: &all_targets,
            type_exports: &type_exports,
            snapshot: &snapshot,
        };
        let err = bind_program(BindProgramInput {
            lowered: &lowered,
            scopes: &scopes,
            calls: &CallGraph::default(),
            directives: &directives,
            ctx: &ctx,
            unit_top_entries: &super::super::state::HarvestBindings::new(),
            top_steps: &[],
        })
        .expect_err("same-path shape skew must diverge");
        assert_eq!(
            err.key(),
            super::super::diagnostics::KEY_EVAL_CLOSURE_MISSING,
            "shape skew is fail-closed: {err:#}"
        );
    }

    #[test]
    fn walk_diverges_on_unconsumed_trailing_directive() {
        // End-of-walk exhaustion closes the contract in the other
        // direction: a compiled non-unit-top site the walk never
        // visits must fail instead of binding nothing silently. The
        // per-step tripwire cannot see this skew (no step runs), so
        // `bind_program` checks the cursor tail itself.
        use super::super::closure::{ImportDirective, ImportSiteId, SitedDirective};
        let lowered = vec![LoweredStep::Block {
            guard: None,
            body: vec![leaf(StepKind::ImportFuncs {
                path: "TEST".to_string(),
                alias: None,
                func_names: Vec::new(),
                type_names: vec!["TAG".to_string()],
            })],
            site: DefSite::unknown(),
        }];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let mut snapshot = super::super::state::TypeSnapshot::new();
        snapshot.insert_host_type("TEST", "TAG", TypeTag::Int);
        let targets = super::super::native::AliasTargets::new();
        let all_targets: HashMap<String, super::super::native::AliasTargets> = HashMap::new();
        let type_exports: HashMap<String, Vec<String>> = HashMap::new();
        let directives = vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: false,
                guard: None,
                defining: None,
                directive: ImportDirective::HostTypes {
                    host: "TEST".to_string(),
                    alias: None,
                    types: vec!["TAG".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 0,
                is_unit_top: false,
                guard: None,
                defining: None,
                directive: ImportDirective::FileHarvest {
                    path: "orphan".to_string(),
                    alias: None,
                    funcs: Vec::new(),
                    types: vec!["TAG".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
        ];
        let ctx = BindImportCtx {
            unit_key: super::super::import::ENTRY_UNIT,
            unit_targets: &targets,
            all_targets: &all_targets,
            type_exports: &type_exports,
            snapshot: &snapshot,
        };
        let err = bind_program(BindProgramInput {
            lowered: &lowered,
            scopes: &scopes,
            calls: &CallGraph::default(),
            directives: &directives,
            ctx: &ctx,
            unit_top_entries: &super::super::state::HarvestBindings::new(),
            top_steps: &[],
        })
        .expect_err("unconsumed trailing directive must diverge");
        assert_eq!(
            err.key(),
            super::super::diagnostics::KEY_EVAL_CLOSURE_MISSING,
            "trailing skew is fail-closed: {err:#}"
        );
    }

    #[test]
    fn func_params_shadow_globals_in_body() {
        fn ret_var(name: &str) -> oxdock_parser::Step {
            raw_step(StepKind::Return {
                expr: Box::new(oxdock_parser::Expr::Var {
                    name: name.to_string(),
                }),
                is_bare: false,
            })
        }
        fn func_with_body(name: &str, params: Vec<oxdock_parser::SpelledParam>) -> LoweredStep {
            leaf(StepKind::FuncDef {
                name: name.to_string(),
                params,
                return_type: "STRING".to_string(),
                is_async: false,
                body: vec![ret_var("$p")],
                docs: None,
            })
        }
        let lowered = vec![
            bind_rhs("$p", "$other", false),
            func_with_body(
                "F",
                vec![oxdock_parser::SpelledParam {
                    name: "$p".to_string(),
                    type_spelling: "STRING".to_string(),
                    optional: false,
                }],
            ),
            func_with_body("G", Vec::new()),
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let program = bind_program_stub(&lowered, &scopes).expect("binds hold");
        let f_scope = func_scope_id(&scopes, "F", DefSite::unknown()).expect("F scope");
        let param_slot = scopes
            .slots
            .slots
            .iter()
            .position(|b| b.name == "p" && b.scope == f_scope)
            .map(|i| SlotId(i as u32))
            .expect("param slot");
        assert_ne!(param_slot, SlotId(0));
        let p_refs: Vec<&BoundVarRef> = program.refs.iter().filter(|r| r.name == "p").collect();
        // `LET $p` reads `$other`; `F`'s `RETURN $p` must hit the
        // parameter slot (not the global), while param-less `G`
        // falls back to the global.
        assert_eq!(p_refs.len(), 2);
        let f_ref = p_refs
            .iter()
            .find(|r| r.scope == f_scope)
            .expect("F-body read");
        assert_eq!(f_ref.slot, Some(param_slot));
        let g_ref = p_refs
            .iter()
            .find(|r| r.scope != f_scope)
            .expect("G-body read");
        assert_eq!(g_ref.slot, Some(SlotId(0)));
    }

    #[test]
    fn await_payload_reads_bind_to_task_var() {
        let lowered = vec![leaf(StepKind::Bind {
            var: "$h".to_string(),
            decl_type: "STRING".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Await {
                task_var: "$t".to_string(),
            },
        })];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let program = bind_program_stub(&lowered, &scopes).expect("binds hold");
        assert_eq!(program.binds.len(), 1);
        assert_eq!(program.binds[0].name, "h");
        let task_refs: Vec<&BoundVarRef> = program.refs.iter().filter(|r| r.name == "t").collect();
        assert_eq!(task_refs.len(), 1, "Await payload read binds once");
        assert_eq!(task_refs[0].scope, scopes.root);
    }

    #[test]
    fn block_rhs_reads_bind_before_lhs_inserts() {
        let lowered = vec![
            bind_rhs("$h", "$other", false),
            leaf(StepKind::Bind {
                var: "$h".to_string(),
                decl_type: "STRING".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Block(vec![
                    raw_step(StepKind::Echo(oxdock_parser::Arg::Expr(
                        oxdock_parser::Expr::Var {
                            name: "$h".to_string(),
                        },
                    ))),
                    raw_step(StepKind::Bind {
                        var: "$tmp".to_string(),
                        decl_type: "STRING".to_string(),
                        is_const: false,
                        rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Literal(
                            oxdock_parser::Value::string("a".to_string()),
                        )),
                    }),
                    raw_step(StepKind::Echo(oxdock_parser::Arg::Expr(
                        oxdock_parser::Expr::Var {
                            name: "$tmp".to_string(),
                        },
                    ))),
                ])),
            }),
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let program = bind_program_stub(&lowered, &scopes).expect("binds hold");
        let h_refs: Vec<&BoundVarRef> = program.refs.iter().filter(|r| r.name == "h").collect();
        assert_eq!(h_refs.len(), 1, "block body reads the enclosing `$h` once");
        assert_eq!(
            h_refs[0].slot,
            Some(SlotId(0)),
            "RHS and inline block see the outer `$h`, never the uninitialized LHS"
        );
        assert_ne!(
            h_refs[0].scope, scopes.root,
            "block reads bind in the block child scope"
        );
        let tmp_refs: Vec<&BoundVarRef> = program.refs.iter().filter(|r| r.name == "tmp").collect();
        assert_eq!(tmp_refs.len(), 1, "block-local read binds once");
        let tmp_slot = program
            .binds
            .iter()
            .find(|b| b.name == "tmp")
            .expect("block-local `$tmp` binds")
            .slot;
        assert_eq!(tmp_refs[0].slot, Some(tmp_slot));
        assert_eq!(tmp_refs[0].scope, h_refs[0].scope);
    }

    #[test]
    fn if_else_arms_bind_distinct_scopes() {
        let cond = Box::new(oxdock_parser::Expr::Var {
            name: "$cond".to_string(),
        });
        let lowered = vec![leaf(StepKind::If {
            cond,
            then_body: vec![raw_step(StepKind::Bind {
                var: "$a".to_string(),
                decl_type: "STRING".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                    name: "$other".to_string(),
                }),
            })],
            else_ifs: Vec::new(),
            else_body: Some(vec![raw_step(StepKind::Bind {
                var: "$b".to_string(),
                decl_type: "STRING".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                    name: "$other".to_string(),
                }),
            })]),
        })];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        assert_eq!(scopes.scopes.len(), 3);
        let program = bind_program_stub(&lowered, &scopes).expect("binds hold");
        assert_eq!(program.binds.len(), 2);
        let (a, b) = (&program.binds[0], &program.binds[1]);
        assert_eq!((a.name.as_str(), b.name.as_str()), ("a", "b"));
        assert_ne!(a.scope, b.scope);
        assert_ne!(a.scope, scopes.root);
        assert_ne!(b.scope, scopes.root);
        assert_ne!(a.slot, b.slot);
    }

    fn raw_step(kind: StepKind) -> oxdock_parser::Step {
        oxdock_parser::Step {
            guard: None,
            kind,
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        }
    }

    fn ret_step() -> oxdock_parser::Step {
        raw_step(StepKind::Return {
            expr: Box::new(oxdock_parser::Expr::Literal(oxdock_parser::Value::string(
                "ok".to_string(),
            ))),
            is_bare: false,
        })
    }

    fn bare_ret_step() -> oxdock_parser::Step {
        raw_step(StepKind::Return {
            expr: Box::new(oxdock_parser::Expr::Literal(oxdock_parser::Value::string(
                "".to_string(),
            ))),
            is_bare: true,
        })
    }

    fn func_leaf(
        name: &str,
        return_type: &str,
        is_async: bool,
        body: Vec<oxdock_parser::Step>,
    ) -> LoweredStep {
        LoweredStep::Leaf(Box::new(oxdock_parser::Step {
            guard: None,
            kind: StepKind::FuncDef {
                name: name.to_string(),
                params: Vec::new(),
                return_type: return_type.to_string(),
                is_async,
                body,
                docs: None,
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        }))
    }

    fn sigs_for(lowered: &[LoweredStep], scopes: &ScopeGraph) -> Vec<BoundFuncSig> {
        bind_unit_func_sigs(
            lowered,
            scopes,
            &mut stub_params,
            &mut |_, spelling| match spelling {
                "VOID" => Ok(TypeTag::Void),
                "HANDLE" => Ok(TypeTag::Handle),
                "HANDLE<VOID>" => Ok(TypeTag::HandleOf(std::sync::Arc::new(TypeTag::Void))),
                s if s.starts_with("HANDLE<") => {
                    Ok(TypeTag::HandleOf(std::sync::Arc::new(TypeTag::String)))
                }
                _ => Ok(TypeTag::String),
            },
            &[],
        )
        .expect("sigs resolve")
    }

    #[test]
    fn return_proofs_cover_void_and_value_paths() {
        let lowered = vec![
            func_leaf("VOID_OK", "VOID", false, Vec::new()),
            func_leaf("VAL_OK", "STRING", false, vec![ret_step()]),
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let sigs = sigs_for(&lowered, &scopes);
        let proofs = prove_unit_func_returns(&lowered, &sigs, &scopes).expect("proofs hold");
        assert_eq!(proofs.len(), 2);
        assert!(!proofs[0].has_return);
        assert!(proofs[1].has_return);
        assert!(!proofs[1].falls_through);
    }

    #[test]
    fn return_proofs_reject_missing_and_fallthrough_and_bare() {
        let missing = vec![func_leaf("MISSING", "STRING", false, Vec::new())];
        let scopes = build_scope_graph(UnitId::ENTRY, &missing);
        let sigs = sigs_for(&missing, &scopes);
        assert!(prove_unit_func_returns(&missing, &sigs, &scopes).is_err());

        let fallthrough = vec![func_leaf(
            "FALL",
            "STRING",
            false,
            vec![raw_step(StepKind::If {
                cond: Box::new(oxdock_parser::Expr::Literal(oxdock_parser::Value::bool(
                    true,
                ))),
                then_body: vec![ret_step()],
                else_ifs: Vec::new(),
                else_body: None,
            })],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &fallthrough);
        let sigs = sigs_for(&fallthrough, &scopes);
        assert!(prove_unit_func_returns(&fallthrough, &sigs, &scopes).is_err());

        let bare = vec![func_leaf("BARE", "STRING", false, vec![bare_ret_step()])];
        let scopes = build_scope_graph(UnitId::ENTRY, &bare);
        let sigs = sigs_for(&bare, &scopes);
        assert!(prove_unit_func_returns(&bare, &sigs, &scopes).is_err());
    }

    #[test]
    fn return_proofs_gate_async_handle_shape() {
        let bad_async = vec![func_leaf("BAD_ASYNC", "STRING", true, vec![ret_step()])];
        let scopes = build_scope_graph(UnitId::ENTRY, &bad_async);
        let sigs = sigs_for(&bad_async, &scopes);
        assert!(prove_unit_func_returns(&bad_async, &sigs, &scopes).is_err());

        let good_async = vec![func_leaf(
            "GOOD_ASYNC",
            "HANDLE<STRING>",
            true,
            vec![ret_step()],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &good_async);
        let sigs = sigs_for(&good_async, &scopes);
        let proofs = prove_unit_func_returns(&good_async, &sigs, &scopes).expect("handle holds");
        assert_eq!(proofs.len(), 1);
        assert!(async_payload_tag(&sigs[0].return_tag).is_some());
    }

    #[test]
    fn return_proofs_branch_coverage_needs_all_arms() {
        let both_arms = vec![func_leaf(
            "BOTH",
            "STRING",
            false,
            vec![raw_step(StepKind::If {
                cond: Box::new(oxdock_parser::Expr::Literal(oxdock_parser::Value::bool(
                    true,
                ))),
                then_body: vec![ret_step()],
                else_ifs: Vec::new(),
                else_body: Some(vec![ret_step()]),
            })],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &both_arms);
        let sigs = sigs_for(&both_arms, &scopes);
        let proofs = prove_unit_func_returns(&both_arms, &sigs, &scopes).expect("both arms end");
        assert!(!proofs[0].falls_through);
    }

    #[test]
    fn return_proofs_accept_async_void_payloads() {
        let empty = vec![func_leaf("BG_EMPTY", "HANDLE<VOID>", true, Vec::new())];
        let scopes = build_scope_graph(UnitId::ENTRY, &empty);
        let sigs = sigs_for(&empty, &scopes);
        let proofs = prove_unit_func_returns(&empty, &sigs, &scopes).expect("void payload holds");
        assert_eq!(proofs.len(), 1);
        assert!(!proofs[0].has_return);
        assert!(super::super::typing::tags_equal(
            &proofs[0].effective_return,
            &TypeTag::Void
        ));

        let bare = vec![func_leaf(
            "BG_BARE",
            "HANDLE<VOID>",
            true,
            vec![bare_ret_step()],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &bare);
        let sigs = sigs_for(&bare, &scopes);
        prove_unit_func_returns(&bare, &sigs, &scopes).expect("bare void return holds");
    }

    #[test]
    fn return_proofs_accept_diverging_exit_and_fail() {
        let exit = vec![func_leaf(
            "ABORT",
            "STRING",
            false,
            vec![raw_step(StepKind::Exit(oxdock_parser::Arg::String(
                "1".to_string(),
                false,
            )))],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &exit);
        let sigs = sigs_for(&exit, &scopes);
        let proofs = prove_unit_func_returns(&exit, &sigs, &scopes).expect("exit diverges");
        assert!(!proofs[0].has_return);
        assert!(!proofs[0].falls_through);

        let fail = vec![func_leaf(
            "DIE",
            "STRING",
            false,
            vec![raw_step(StepKind::Fail {
                code: None,
                message: None,
                body: Vec::new(),
            })],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &fail);
        let sigs = sigs_for(&fail, &scopes);
        let proofs = prove_unit_func_returns(&fail, &sigs, &scopes).expect("fail diverges");
        assert!(!proofs[0].falls_through);
    }

    #[test]
    fn return_proofs_see_through_with_io_forms() {
        let single = vec![func_leaf(
            "PIPED",
            "STRING",
            false,
            vec![raw_step(StepKind::WithIo {
                bindings: Vec::new(),
                cmd: Box::new(StepKind::Return {
                    expr: Box::new(oxdock_parser::Expr::Literal(oxdock_parser::Value::string(
                        "ok".to_string(),
                    ))),
                    is_bare: false,
                }),
            })],
        )];
        let scopes = build_scope_graph(UnitId::ENTRY, &single);
        let sigs = sigs_for(&single, &scopes);
        let proofs = prove_unit_func_returns(&single, &sigs, &scopes).expect("with-io holds");
        assert!(proofs[0].has_return);
        assert!(!proofs[0].falls_through);

        let mut inner = crate::parse_script("[env:A] {\nRETURN \"ok\"\n}").expect("block parses");
        // Guards cleared: the pin is return visibility through the
        // folded block, not guard-conditional fallthrough.
        for s in &mut inner {
            s.guard = None;
        }
        let block = vec![func_leaf("BLOCKED", "STRING", false, inner)];
        let scopes = build_scope_graph(UnitId::ENTRY, &block);
        let sigs = sigs_for(&block, &scopes);
        let proofs = prove_unit_func_returns(&block, &sigs, &scopes).expect("block holds");
        assert!(proofs[0].has_return);
        assert!(!proofs[0].falls_through);
    }

    #[test]
    fn visible_imports_follow_call_dominance() {
        use super::super::closure::{lower_imports, with_sites};
        let table = oxdock_parser::ModuleTable::default();
        let lowered = vec![
            leaf(StepKind::ImportFuncs {
                path: "STD".to_string(),
                alias: None,
                func_names: Vec::new(),
                type_names: Vec::new(),
            }),
            leaf(StepKind::Call {
                name: "F".to_string(),
                args: Vec::new(),
            }),
            leaf(StepKind::ImportFile {
                path: "lib.oxfile".to_string(),
                alias: "L".to_string(),
            }),
        ];
        let directives = with_sites(UnitId::ENTRY, lower_imports(&lowered, &table, |_| false));
        assert_eq!(directives.len(), 2);
        let calls = build_call_graph(&lowered);
        assert_eq!(calls.earliest.get("F"), Some(&1));
        let visible = visible_imports_for_func("F", &calls, &directives);
        assert!(visible.contains(&super::super::closure::ImportSiteId(0)));
        assert!(!visible.contains(&super::super::closure::ImportSiteId(1)));
        let uncalled = visible_imports_for_func("NEVER", &calls, &directives);
        assert_eq!(uncalled.len(), 2);
        let mut per_unit = HashMap::new();
        per_unit.insert(UnitId::ENTRY, directives);
        per_unit.insert(
            UnitId(1),
            with_sites(
                UnitId(1),
                lower_imports(
                    &[leaf(StepKind::ImportFuncs {
                        path: "STD".to_string(),
                        alias: None,
                        func_names: Vec::new(),
                        type_names: Vec::new(),
                    })],
                    &table,
                    |_| false,
                ),
            ),
        );
        assert_eq!(per_unit[&UnitId::ENTRY].len(), 2);
        assert_eq!(per_unit[&UnitId(1)].len(), 1);
        let entry_visible = visible_imports_for_func("F", &calls, &per_unit[&UnitId::ENTRY]);
        assert_eq!(entry_visible.len(), 1);
    }

    #[test]
    fn block_scoped_imports_stay_out_of_func_visibility() {
        use super::super::closure::{ImportSiteId, lower_imports, with_sites};
        let table = oxdock_parser::ModuleTable::default();
        let lowered = vec![
            leaf(StepKind::ImportFuncs {
                path: "STD".to_string(),
                alias: None,
                func_names: Vec::new(),
                type_names: Vec::new(),
            }),
            LoweredStep::Block {
                guard: None,
                body: vec![leaf(StepKind::ImportFuncs {
                    path: "TEST".to_string(),
                    alias: None,
                    func_names: Vec::new(),
                    type_names: Vec::new(),
                })],
                site: DefSite::unknown(),
            },
            LoweredStep::Block {
                guard: Some(dead_guard()),
                body: vec![leaf(StepKind::ImportFile {
                    path: "dead.oxfile".to_string(),
                    alias: "D".to_string(),
                })],
                site: DefSite::unknown(),
            },
            leaf(StepKind::Call {
                name: "F".to_string(),
                args: Vec::new(),
            }),
        ];
        let directives = with_sites(UnitId::ENTRY, lower_imports(&lowered, &table, |_| false));
        assert_eq!(directives.len(), 2);
        assert!(directives[0].is_unit_top);
        assert!(!directives[1].is_unit_top);
        let calls = build_call_graph(&lowered);
        // Flat positions: import=0, block import=1, dead import=2
        // (pruned but occupying), call=3.
        assert_eq!(calls.earliest.get("F"), Some(&3));
        let visible = visible_imports_for_func("F", &calls, &directives);
        assert!(visible.contains(&ImportSiteId(0)));
        assert!(!visible.contains(&ImportSiteId(1)));
        let uncalled = visible_imports_for_func("NEVER", &calls, &directives);
        assert_eq!(uncalled.len(), 1);
        assert!(uncalled.contains(&ImportSiteId(0)));
    }

    #[test]
    fn all_binds_cover_nested_scopes_with_slots() {
        let inner = oxdock_parser::Step {
            guard: None,
            kind: StepKind::Bind {
                var: "$inner".to_string(),
                decl_type: "STRING".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                    name: "$top".to_string(),
                }),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        };
        let lowered = vec![
            bind("$top", false),
            LoweredStep::Block {
                guard: None,
                body: vec![leaf(StepKind::Bind {
                    var: "$blocked".to_string(),
                    decl_type: "STRING".to_string(),
                    is_const: false,
                    rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::Var {
                        name: "$top".to_string(),
                    }),
                })],
                site: DefSite::unknown(),
            },
            leaf(StepKind::FuncDef {
                name: "F".to_string(),
                params: vec![oxdock_parser::SpelledParam {
                    name: "$p".to_string(),
                    type_spelling: "STRING".to_string(),
                    optional: false,
                }],
                return_type: "VOID".to_string(),
                is_async: false,
                body: vec![inner],
                docs: None,
            }),
        ];
        let scopes = build_scope_graph(UnitId::ENTRY, &lowered);
        let program = bind_program_stub(&lowered, &scopes).expect("binds hold");
        assert_eq!(program.binds.len(), 5);
        assert!(
            program
                .binds
                .iter()
                .any(|b| b.name == "top" && b.scope == scopes.root)
        );
        assert!(
            program
                .binds
                .iter()
                .any(|b| b.name == "blocked" && b.scope != scopes.root)
        );
        assert!(program.binds.iter().any(|b| b.name == "inner"));
        assert!(
            program
                .refs
                .iter()
                .any(|r| r.name == "top" && r.slot.is_some())
        );
    }

    #[test]
    fn host_types_visible_through_executed_sites() {
        use super::super::closure::{ImportDirective, ImportSiteId, ImportSiteSet, SitedDirective};
        use super::super::state::TypeSnapshot;
        let snapshot = TypeSnapshot::new();
        let directives = vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::HostModule {
                    host: "STD".to_string(),
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 1,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::HostModule {
                    host: "MISSING".to_string(),
                    span: oxdock_diagnostics::Span::default(),
                },
            },
        ];
        let mut executed = ImportSiteSet::new();
        executed.insert(ImportSiteId(0));
        let names = visible_host_types_through_sites(&directives, &executed, &snapshot);
        assert!(!names.is_empty());
        assert!(names.iter().any(|i| i == "STRING"));
    }

    #[test]
    fn host_types_gate_aliased_and_ambiguous() {
        use super::super::closure::{ImportDirective, ImportSiteId, ImportSiteSet, SitedDirective};
        use super::super::state::TypeSnapshot;
        let mut snapshot = TypeSnapshot::new();
        snapshot.insert_host_type(
            "MOD_A",
            "TAG",
            TypeTag::Record(std::sync::Arc::from([]), false),
        );
        snapshot.insert_host_type(
            "MOD_B",
            "TAG",
            TypeTag::Record(
                std::sync::Arc::from([oxdock_parser::Field {
                    name: "x".to_string(),
                    ty: TypeTag::String,
                    docs: "",
                    optional: false,
                    default: None,
                    alias: None,
                }]),
                false,
            ),
        );
        let directives = vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::HostModule {
                    host: "MOD_A".to_string(),
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 1,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::HostModule {
                    host: "MOD_B".to_string(),
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(2),
                step_idx: 2,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::HostTypes {
                    host: "MOD_A".to_string(),
                    alias: Some("T".to_string()),
                    types: vec!["TAG".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
        ];
        // Ambiguous bare `TAG` across modules stays qualified-only;
        // aliased harvests never leak bare names.
        let mut executed = ImportSiteSet::new();
        executed.insert(ImportSiteId(0));
        executed.insert(ImportSiteId(1));
        executed.insert(ImportSiteId(2));
        let names = visible_host_types_through_sites(&directives, &executed, &snapshot);
        assert!(!names.iter().any(|i| i == "TAG"));
        // Same-shape duplicates collapse to one bare name.
        let mut snapshot = TypeSnapshot::new();
        snapshot.insert_host_type(
            "MOD_A",
            "TAG",
            TypeTag::Record(std::sync::Arc::from([]), false),
        );
        snapshot.insert_host_type(
            "MOD_B",
            "TAG",
            TypeTag::Record(std::sync::Arc::from([]), false),
        );
        let names = visible_host_types_through_sites(&directives, &executed, &snapshot);
        assert!(names.iter().any(|i| i == "TAG"));
    }

    #[test]
    fn bare_host_harvest_opens_bare_name_only_when_executed() {
        // Single-owner check: bare `HostTypes` harvests open bare
        // names through `bare_type_harvest`, gated on executed
        // sites. The harvest site alone (module site unexecuted)
        // proves the harvest arm serves the name, not the module arm.
        use super::super::closure::{ImportDirective, ImportSiteId, ImportSiteSet, SitedDirective};
        use super::super::state::TypeSnapshot;
        let mut snapshot = TypeSnapshot::new();
        snapshot.insert_host_type(
            "MOD_A",
            "TAG",
            TypeTag::Record(std::sync::Arc::from([]), false),
        );
        let directives = vec![
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(0),
                step_idx: 0,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::HostModule {
                    host: "MOD_A".to_string(),
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(1),
                step_idx: 1,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::HostTypes {
                    host: "MOD_A".to_string(),
                    alias: None,
                    types: vec!["TAG".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
            SitedDirective {
                unit: UnitId::ENTRY,
                site: ImportSiteId(2),
                step_idx: 2,
                is_unit_top: true,
                guard: None,
                defining: None,
                directive: ImportDirective::HostTypes {
                    host: "MOD_A".to_string(),
                    alias: Some("A".to_string()),
                    types: vec!["TAG".to_string()],
                    span: oxdock_diagnostics::Span::default(),
                },
            },
        ];
        let mut executed = ImportSiteSet::new();
        executed.insert(ImportSiteId(1));
        let names = visible_host_types_through_sites(&directives, &executed, &snapshot);
        assert!(
            names.iter().any(|i| i == "TAG"),
            "executed bare host harvest opens its bare name"
        );
        // An executed aliased harvest opens no bare name: this pins
        // `bare_type_harvest` against `type_harvest`, which would
        // project the aliased site too.
        let mut executed = ImportSiteSet::new();
        executed.insert(ImportSiteId(2));
        let names = visible_host_types_through_sites(&directives, &executed, &snapshot);
        assert!(
            !names.iter().any(|i| i == "TAG"),
            "executed aliased host harvest opens no bare name"
        );
        let names = visible_host_types_through_sites(&directives, &ImportSiteSet::new(), &snapshot);
        assert!(
            !names.iter().any(|i| i == "TAG"),
            "unexecuted harvest opens no bare name"
        );
    }

    fn alias_step(name: &str, line: usize, col: usize) -> oxdock_parser::Step {
        oxdock_parser::Step {
            guard: None,
            kind: StepKind::TypeAlias {
                name: name.to_string(),
                target: "STRING".to_string(),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line,
            col,
        }
    }

    #[test]
    fn type_aliases_project_coords_and_tags() {
        // Single-owner projection: bound vectors carry coords, the unit
        // map carries tags. Both sides match by construction.
        let bound = vec![
            BoundTypeAlias {
                name: "A".to_string(),
                tag: TypeTag::String,
                target: "STRING".to_string(),
                site: DefSite::new(3, 7),
                scope: Some(ScopeId(0)),
                is_unit_top: true,
            },
            BoundTypeAlias {
                name: "B".to_string(),
                tag: TypeTag::Bool,
                target: "BOOL".to_string(),
                site: DefSite::new(5, 1),
                scope: Some(ScopeId(0)),
                is_unit_top: true,
            },
        ];
        let map = unit_map_from_bound_aliases(&bound);
        assert_eq!(map.len(), 2);
        assert!(super::super::typing::tags_equal(
            &map["A"],
            &TypeTag::String
        ));
        assert!(super::super::typing::tags_equal(&map["B"], &TypeTag::Bool));
        assert_eq!(bound[0].site, DefSite::new(3, 7));
        assert_eq!(bound[1].site, DefSite::new(5, 1));
        // Enumeration coverage matches the collector: flat top-level
        // only, dead-guarded included, nested excluded.
        let steps = vec![
            alias_step("A", 3, 7),
            alias_step("B", 5, 1),
            oxdock_parser::Step {
                guard: None,
                kind: StepKind::Break,
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            },
        ];
        let spellings: Vec<_> = super::super::typing::type_alias_spellings(&steps).collect();
        assert_eq!(spellings.len(), 2);
        assert_eq!(spellings[0].site, DefSite::new(3, 7));
        assert_eq!(spellings[1].site, DefSite::new(5, 1));
    }

    #[test]
    fn type_aliases_keep_source_order() {
        // Reverse-alphabetical declarations retain source order in the
        // bound vector while the table still holds both tags:
        // resolution stays alphabetical for determinism, retention
        // follows the site like `func_sigs` and `binds`.
        let steps = vec![alias_step("Z", 1, 1), alias_step("A", 5, 2)];
        let snapshot = super::super::state::TypeSnapshot::new();
        let spelled =
            super::super::typing::collect_spelled_type_aliases(&steps, &snapshot).expect("spelled");
        let raw = HashMap::from([("entry".to_string(), spelled)]);
        let mut snapshot = super::super::state::TypeSnapshot::new();
        let bound = super::super::typing::build_unit_tables(
            &mut snapshot,
            &super::super::typing::BuildUnitTablesInput {
                raw_bare: &raw,
                targets: &HashMap::new(),
                exports: &HashMap::new(),
                harvests: &[],
            },
        )
        .expect("build")["entry"]
            .clone();
        assert_eq!(bound.len(), 2);
        assert_eq!(bound[0].name, "Z");
        assert_eq!(bound[0].site, DefSite::new(1, 1));
        assert_eq!(bound[1].name, "A");
        assert_eq!(bound[1].site, DefSite::new(5, 2));
        let table = snapshot.type_registry.units["entry"].clone();
        assert_eq!(table.len(), 2);
        assert!(super::super::typing::tags_equal(&table["Z"], &bound[0].tag));
        assert!(super::super::typing::tags_equal(&table["A"], &bound[1].tag));
    }

    #[test]
    fn type_aliases_duplicate_names_fail_closed() {
        // Duplicate spellings fail closed at collection: the raw map
        // never forms, so the table build cannot silently last-win.
        let snapshot = super::super::state::TypeSnapshot::new();
        let steps = vec![alias_step("A", 1, 1), alias_step("A", 2, 5)];
        assert!(super::super::typing::collect_type_aliases(&steps, &snapshot).is_err());
    }

    #[test]
    fn bound_template_lowering_splits_and_unescapes() {
        // Single lowering owner pin: segmentation via `TemplateSegments`
        // plus DSL `push_unescaped_template_text` flavor once. Literals
        // arrive unescaped, `env:` shapes pre-split with their trimmed
        // key plus the script-only flag, escaped openers and unclosed
        // spans stay text, and every remaining shape binds once into
        // an owned `BoundTemplateExpr` (`$x` to `Dollar`, `{{ }}` to `Empty`).
        let bound = super::lower_inline_template(
            "a\\n{{ env:GREETING }}b{{ script_env: ONLY }}c{{ $x }}d{{ }}e\\{{f{{ unclosed",
        );
        assert_eq!(bound.parts.len(), 9);
        assert_eq!(
            bound.parts[0],
            super::BoundTemplatePart::Lit {
                text: "a\n".to_string()
            }
        );
        assert_eq!(
            bound.parts[1],
            super::BoundTemplatePart::Env {
                key: "GREETING".to_string(),
                script_only: false,
            }
        );
        assert_eq!(
            bound.parts[2],
            super::BoundTemplatePart::Lit {
                text: "b".to_string()
            }
        );
        assert_eq!(
            bound.parts[3],
            super::BoundTemplatePart::Env {
                key: "ONLY".to_string(),
                script_only: true,
            }
        );
        assert_eq!(
            bound.parts[4],
            super::BoundTemplatePart::Lit {
                text: "c".to_string()
            }
        );
        assert_eq!(
            bound.parts[5],
            super::BoundTemplatePart::Expr {
                expr: super::BoundTemplateExpr::Dollar {
                    base: "x".to_string(),
                    keys: Vec::new(),
                },
            }
        );
        assert_eq!(
            bound.parts[6],
            super::BoundTemplatePart::Lit {
                text: "d".to_string()
            }
        );
        assert_eq!(
            bound.parts[7],
            super::BoundTemplatePart::Expr {
                expr: super::BoundTemplateExpr::Empty,
            }
        );
        assert_eq!(
            bound.parts[8],
            super::BoundTemplatePart::Lit {
                text: "e{{f{{ unclosed".to_string()
            }
        );
    }

    #[test]
    fn lower_placeholder_covers_every_shape() {
        // Single-owner pin for `lower_placeholder`: one
        // `classify_placeholder_key` call maps every shape to its
        // `BoundTemplatePart` directly. `Env` / `ScriptEnv` land as
        // `Env` (never as `Expr`, so misrouting is unrepresentable);
        // module-less call heads land as `Bare` with no arg split;
        // bare-sigil spellings share one `BareSigil` variant.
        assert_eq!(
            super::lower_placeholder("env: GREETING"),
            super::BoundTemplatePart::Env {
                key: "GREETING".to_string(),
                script_only: false,
            }
        );
        assert_eq!(
            super::lower_placeholder("script_env: ONLY"),
            super::BoundTemplatePart::Env {
                key: "ONLY".to_string(),
                script_only: true,
            }
        );
        assert_eq!(
            super::lower_placeholder("$x.y"),
            super::BoundTemplatePart::Expr {
                expr: super::BoundTemplateExpr::Dollar {
                    base: "x".to_string(),
                    keys: vec!["y".to_string()],
                },
            }
        );
        assert_eq!(
            super::lower_placeholder("$LIB::NAME.k"),
            super::BoundTemplatePart::Expr {
                expr: super::BoundTemplateExpr::DollarQualified {
                    alias: "LIB".to_string(),
                    name: "NAME".to_string(),
                    keys: vec!["k".to_string()],
                },
            }
        );
        assert_eq!(
            super::lower_placeholder("$LIB::LIMITS."),
            super::BoundTemplatePart::Expr {
                expr: super::BoundTemplateExpr::Invalid {
                    rest: "LIB::LIMITS.".to_string(),
                },
            }
        );
        assert_eq!(
            super::lower_placeholder(""),
            super::BoundTemplatePart::Expr {
                expr: super::BoundTemplateExpr::Empty,
            }
        );
        for sigil in ["NAME", "a.b", "LIB::X"] {
            assert_eq!(
                super::lower_placeholder(sigil),
                super::BoundTemplatePart::Expr {
                    expr: super::BoundTemplateExpr::BareSigil {
                        key: sigil.to_string(),
                    },
                },
                "{sigil}"
            );
        }
        assert_eq!(
            super::lower_placeholder("has-dash"),
            super::BoundTemplatePart::Expr {
                expr: super::BoundTemplateExpr::Bare {
                    key: "has-dash".to_string(),
                },
            }
        );
        // Call args arrive pre-split: one source string per arg, so
        // the reader never re-splits.
        assert_eq!(
            super::lower_placeholder("STD::PING($x, \"hi\")"),
            super::BoundTemplatePart::Expr {
                expr: super::BoundTemplateExpr::Call {
                    module: "STD".to_string(),
                    name: "PING".to_string(),
                    args: vec!["$x".to_string(), "\"hi\"".to_string()],
                },
            }
        );
        // Bare heads keep the raw key for the missing-key error with
        // no arg split and no dead fields.
        assert_eq!(
            super::lower_placeholder("MISSING()"),
            super::BoundTemplatePart::Expr {
                expr: super::BoundTemplateExpr::Bare {
                    key: "MISSING()".to_string(),
                },
            }
        );
    }

    #[test]
    fn collect_unit_templates_dedupes_repeated_source() {
        // One entry per `(site, source)`: repeats within a step share
        // the pre-lowered template instead of cloning entries.
        let step = oxdock_parser::Step {
            guard: None,
            kind: oxdock_parser::StepKind::Write {
                path: oxdock_parser::Arg::String("{{ $x }}".to_string(), false),
                contents: Some(oxdock_parser::Arg::String("{{ $x }}".to_string(), false)),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 3,
            col: 1,
        };
        let lowered = super::super::closure::lower_blocks(std::slice::from_ref(&step));
        let mut out = Vec::new();
        super::collect_unit_templates(&lowered, &mut out);
        assert_eq!(out.len(), 1, "repeats share one entry: {out:?}");
        assert_eq!(out[0].site, super::DefSite::new(3, 1));
        assert_eq!(out[0].source, "{{ $x }}");
    }

    #[test]
    fn collect_unit_templates_descends_boxed_into_child_steps() {
        // `Box<StepKind> -> &[Step]` composition pin: a `WithIo`
        // wrapping a `Timeout` block records the inner step's
        // template under the child's site (not the wrapper's) while
        // the wrapper's own immediate (`duration`) stays under the
        // enclosing site.
        let inner = oxdock_parser::Step {
            guard: None,
            kind: oxdock_parser::StepKind::Write {
                path: oxdock_parser::Arg::String("out.txt".to_string(), false),
                contents: Some(oxdock_parser::Arg::String(
                    "hi {{ $who }}".to_string(),
                    false,
                )),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 5,
            col: 9,
        };
        let outer = oxdock_parser::Step {
            guard: None,
            kind: oxdock_parser::StepKind::WithIo {
                bindings: Vec::new(),
                cmd: Box::new(oxdock_parser::StepKind::Timeout {
                    duration: oxdock_parser::Arg::String("30s".to_string(), false),
                    body: vec![inner],
                }),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 2,
            col: 1,
        };
        let lowered = super::super::closure::lower_blocks(std::slice::from_ref(&outer));
        let mut out = Vec::new();
        super::collect_unit_templates(&lowered, &mut out);
        assert!(
            out.iter()
                .any(|entry| entry.site == super::DefSite::new(5, 9)
                    && entry.source == "hi {{ $who }}"),
            "boxed block body keeps its own site: {out:?}"
        );
        assert!(
            out.iter()
                .any(|entry| entry.site == super::DefSite::new(2, 1) && entry.source == "30s"),
            "wrapper immediates stay under the enclosing site: {out:?}"
        );
        assert!(
            !out.iter()
                .any(|entry| entry.site == super::DefSite::new(2, 1)
                    && entry.source == "hi {{ $who }}"),
            "child text never aliases the wrapper site: {out:?}"
        );
    }
}
