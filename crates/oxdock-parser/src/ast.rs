use std::fmt;

use oxdock_diagnostics::Span;

pub use crate::commands::{AssertTarget, BindRhs, StepKind};
use crate::constants::{
    KEY_PATH_SEPARATOR, KEYWORD_APPEND, KEYWORD_APPEND_LINE, KEYWORD_ARCHIVE,
    KEYWORD_ASSERT_CONTAINS, KEYWORD_ASSERT_EQ, KEYWORD_ASSERT_NE, KEYWORD_ASYNC, KEYWORD_AWAIT,
    KEYWORD_BREAK, KEYWORD_CANCEL, KEYWORD_CASE, KEYWORD_CONST, KEYWORD_CONTINUE, KEYWORD_COPY,
    KEYWORD_COPY_GIT, KEYWORD_DEFAULT, KEYWORD_ECHO, KEYWORD_ECHO_STDERR, KEYWORD_ELSE,
    KEYWORD_ENV, KEYWORD_EXIT, KEYWORD_EXPAND, KEYWORD_EXPORT, KEYWORD_FAIL, KEYWORD_FOR,
    KEYWORD_FUNC, KEYWORD_IF, KEYWORD_IMPORT, KEYWORD_IN, KEYWORD_INHERIT_ENV, KEYWORD_INSPECT,
    KEYWORD_INSTALL, KEYWORD_ISOLATED, KEYWORD_LET, KEYWORD_LIST_APPEND, KEYWORD_LS, KEYWORD_MKDIR,
    KEYWORD_PROMPT, KEYWORD_READ, KEYWORD_READ_LINE, KEYWORD_REMOTE, KEYWORD_REMOVE,
    KEYWORD_RETURN, KEYWORD_RUN, KEYWORD_SET_EXECUTABLE, KEYWORD_SLEEP, KEYWORD_SWITCH,
    KEYWORD_SYMLINK, KEYWORD_TIMEOUT, KEYWORD_TYPE, KEYWORD_UNARCHIVE, KEYWORD_WHILE,
    KEYWORD_WITH_IO, KEYWORD_WORKDIR, KEYWORD_WORKSPACE, KEYWORD_WRITE, VAR_SIGIL, sigil_qualified,
};

pub use oxdock_types::guards::{
    ARCH_VALUES, EnvLookup, Guard, GuardExpr, Ns, WorkspaceTarget, guard_allows, guard_env_names,
    guard_expr_allows, guard_option_allows, guard_satisfiable, guard_valid, guards_overlap,
    visit_guard_attrs,
};
pub use oxdock_types::modules::{ModuleFuncs, ModuleTable};
pub use oxdock_types::ops::{
    ArithOp, CompareOp, IoBinding, IoStream, LogicalOp, MathOp, PipeTarget, format_compiled_math,
};

/// One `FUNC` parameter as spelled in source: the parameter name
/// (unsigiled), the declared type spelling, and whether the
/// parameter is optional (`$flag?: BOOL`). Single AST owner for the
/// spelling triple: `StepKind::FuncDef.params` stores this struct,
/// so exec call sites read named fields instead of tuple positions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpelledParam {
    pub name: String,
    pub type_spelling: String,
    pub optional: bool,
}

/// Core command vocabulary: every statement keyword the grammar accepts.
/// Multi-word commands group by domain prefix (`CATEGORY_ACTION`):
/// `LIST_APPEND`, `READ_LINE`, `ASSERT_EQ`, `COPY_GIT`. The first
/// underscore-separated segment is the category; introducing a command
/// under a new category means adding its prefix to
/// `COMMAND_CATEGORIES` below, so new groupings stay deliberate.
/// Single-word commands carry no category. Frozen names never change.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Command {
    InheritEnv,
    Workdir,
    Workspace,
    Env,
    Echo,
    EchoStderr,
    Run,
    Copy,
    WithIo,
    CopyGit,
    Symlink,
    Mkdir,
    Install,
    SetExecutable,
    Archive,
    Unarchive,
    Ls,
    Read,
    ReadLine,
    Prompt,
    Write,
    Append,
    AppendLine,
    Remove,
    Expand,
    AssertEq,
    AssertNe,
    AssertContains,
    Exit,
    Fail,
    Async,
    Timeout,
    Isolated,
    Sleep,
    ListAppend,
}

pub const COMMANDS: &[Command] = &[
    Command::InheritEnv,
    Command::Workdir,
    Command::Workspace,
    Command::Env,
    Command::Echo,
    Command::EchoStderr,
    Command::Run,
    Command::Copy,
    Command::WithIo,
    Command::CopyGit,
    Command::Symlink,
    Command::Mkdir,
    Command::Install,
    Command::SetExecutable,
    Command::Archive,
    Command::Unarchive,
    Command::Ls,
    Command::Read,
    Command::ReadLine,
    Command::Prompt,
    Command::Write,
    Command::Append,
    Command::AppendLine,
    Command::Remove,
    Command::Expand,
    Command::AssertEq,
    Command::AssertNe,
    Command::AssertContains,
    Command::Exit,
    Command::Fail,
    Command::Timeout,
    Command::Isolated,
    Command::Sleep,
    Command::ListAppend,
];

/// Registered multi-word command categories (first underscore-separated
/// segment). A new `CATEGORY_ACTION` command registers its prefix here;
/// reusing an existing category needs no change. Single-word commands
/// carry no category and are unaffected.
pub const COMMAND_CATEGORIES: &[&str] = &[
    "INHERIT", "WITH", "COPY", "HASH", "READ", "ASSERT", "LIST", "SET", "APPEND", "ECHO",
];

impl Command {
    pub const fn as_str(self) -> &'static str {
        match self {
            Command::InheritEnv => KEYWORD_INHERIT_ENV,
            Command::Workdir => KEYWORD_WORKDIR,
            Command::Workspace => KEYWORD_WORKSPACE,
            Command::Env => KEYWORD_ENV,
            Command::Echo => KEYWORD_ECHO,
            Command::EchoStderr => KEYWORD_ECHO_STDERR,
            Command::Run => KEYWORD_RUN,
            Command::Copy => KEYWORD_COPY,
            Command::WithIo => KEYWORD_WITH_IO,
            Command::CopyGit => KEYWORD_COPY_GIT,
            Command::Symlink => KEYWORD_SYMLINK,
            Command::Mkdir => KEYWORD_MKDIR,
            Command::Install => KEYWORD_INSTALL,
            Command::SetExecutable => KEYWORD_SET_EXECUTABLE,
            Command::Archive => KEYWORD_ARCHIVE,
            Command::Unarchive => KEYWORD_UNARCHIVE,
            Command::Ls => KEYWORD_LS,
            Command::Read => KEYWORD_READ,
            Command::ReadLine => KEYWORD_READ_LINE,
            Command::Prompt => KEYWORD_PROMPT,
            Command::Write => KEYWORD_WRITE,
            Command::Append => KEYWORD_APPEND,
            Command::AppendLine => KEYWORD_APPEND_LINE,
            Command::Remove => KEYWORD_REMOVE,
            Command::Expand => KEYWORD_EXPAND,
            Command::AssertEq => KEYWORD_ASSERT_EQ,
            Command::AssertNe => KEYWORD_ASSERT_NE,
            Command::AssertContains => KEYWORD_ASSERT_CONTAINS,
            Command::Exit => KEYWORD_EXIT,
            Command::Fail => KEYWORD_FAIL,
            Command::Async => KEYWORD_ASYNC,
            Command::Timeout => KEYWORD_TIMEOUT,
            Command::Isolated => KEYWORD_ISOLATED,
            Command::Sleep => KEYWORD_SLEEP,
            Command::ListAppend => KEYWORD_LIST_APPEND,
        }
    }

    pub const fn syntax(self) -> &'static str {
        match self {
            Command::InheritEnv => "INHERIT_ENV [KEY1, KEY2, ...]",
            Command::Workdir => "WORKDIR <path>",
            Command::Workspace => "WORKSPACE SNAPSHOT|LOCAL|CACHE|SYSTEM [--local]",
            Command::Env => "ENV KEY=value",
            Command::Echo => "ECHO <message>",
            Command::EchoStderr => "ECHO_STDERR <message>",
            Command::Run => "RUN <command...> | RUN [\"exe\", \"arg\", ...] | RUN $list",
            Command::Copy => "COPY [--from-workspace SNAPSHOT|LOCAL|CACHE|SYSTEM] <from> <to>",
            Command::CopyGit => "COPY_GIT [--include-dirty] <rev> <src> <dst>",
            Command::WithIo => "WITH_IO [bindings] [command | { block }]",
            Command::Symlink => {
                "SYMLINK [--from-workspace SNAPSHOT|LOCAL|CACHE|SYSTEM] <from> <to>"
            }
            Command::Mkdir => "MKDIR <path>",
            Command::Install => "INSTALL <source> <dest>",
            Command::SetExecutable => "SET_EXECUTABLE <path>",
            Command::Archive => "ARCHIVE [--raw] <src> <dst>",
            Command::Unarchive => "UNARCHIVE <src> <dst> [--max-bytes <bytes>]",
            Command::Ls => "LS [<path>]",
            Command::Read => "READ [<path>]",
            Command::ReadLine => "READ_LINE $var",
            Command::Prompt => "PROMPT $var <message> [<default>]",
            Command::Write => "WRITE <path> [<contents>]",
            Command::Append => "APPEND <path> [<contents>]",
            Command::AppendLine => "APPEND_LINE <path> <contents>",
            Command::Remove => "REMOVE [--recursive] <path>",
            Command::Expand => "EXPAND [<path>] [<KEY=val> ...]",
            Command::AssertEq => "ASSERT_EQ [--hash <sha256>] <actual> <expected>",
            Command::AssertNe => "ASSERT_NE [--hash <sha256>] <actual> <expected>",
            Command::AssertContains => "ASSERT_CONTAINS <haystack> <needle>",
            Command::Exit => "EXIT <code>",
            Command::Fail => "FAIL [<code>] [<message>] [{ <commands> }]",
            Command::Async => "ASYNC <command...> | ASYNC { <commands> }",
            Command::Timeout => {
                "TIMEOUT <duration> <command...> | TIMEOUT <duration> { <commands> }"
            }
            Command::Isolated => {
                "ISOLATED { INHERIT_ENV [...] <commands> } | ISOLATED <command...>"
            }
            Command::Sleep => "SLEEP <duration>",
            Command::ListAppend => "LIST_APPEND $list <item>",
        }
    }

    pub const fn expects_inner_command(self) -> bool {
        matches!(
            self,
            Command::WithIo | Command::Async | Command::Timeout | Command::Isolated
        )
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            KEYWORD_INHERIT_ENV => Some(Command::InheritEnv),
            KEYWORD_WORKDIR => Some(Command::Workdir),
            KEYWORD_WORKSPACE => Some(Command::Workspace),
            KEYWORD_ENV => Some(Command::Env),
            KEYWORD_ECHO => Some(Command::Echo),
            KEYWORD_ECHO_STDERR => Some(Command::EchoStderr),
            KEYWORD_RUN => Some(Command::Run),
            KEYWORD_COPY => Some(Command::Copy),
            KEYWORD_WITH_IO => Some(Command::WithIo),
            KEYWORD_COPY_GIT => Some(Command::CopyGit),
            KEYWORD_SYMLINK => Some(Command::Symlink),
            KEYWORD_MKDIR => Some(Command::Mkdir),
            KEYWORD_INSTALL => Some(Command::Install),
            KEYWORD_SET_EXECUTABLE => Some(Command::SetExecutable),
            KEYWORD_ARCHIVE => Some(Command::Archive),
            KEYWORD_UNARCHIVE => Some(Command::Unarchive),
            KEYWORD_LS => Some(Command::Ls),
            KEYWORD_READ => Some(Command::Read),
            KEYWORD_READ_LINE => Some(Command::ReadLine),
            KEYWORD_PROMPT => Some(Command::Prompt),
            KEYWORD_WRITE => Some(Command::Write),
            KEYWORD_APPEND => Some(Command::Append),
            KEYWORD_APPEND_LINE => Some(Command::AppendLine),
            KEYWORD_REMOVE => Some(Command::Remove),
            KEYWORD_EXPAND => Some(Command::Expand),
            KEYWORD_ASSERT_EQ => Some(Command::AssertEq),
            KEYWORD_ASSERT_NE => Some(Command::AssertNe),
            KEYWORD_ASSERT_CONTAINS => Some(Command::AssertContains),
            KEYWORD_EXIT => Some(Command::Exit),
            KEYWORD_FAIL => Some(Command::Fail),
            KEYWORD_ASYNC => Some(Command::Async),
            KEYWORD_TIMEOUT => Some(Command::Timeout),
            KEYWORD_ISOLATED => Some(Command::Isolated),
            KEYWORD_SLEEP => Some(Command::Sleep),
            KEYWORD_LIST_APPEND => Some(Command::ListAppend),
            _ => None,
        }
    }

    /// Whether a bare word opens a new statement in either parse pathway.
    /// Covers plain commands plus [`STRUCTURAL_KEYWORDS`]. Single source
    /// of truth for `Display` quoting and token-stream line splitting, which
    /// must agree or round-trips break.
    pub(crate) fn is_statement_keyword(s: &str) -> bool {
        Command::parse(s).is_some() || STRUCTURAL_KEYWORDS.contains(&s)
    }
}

/// Statement starters parsed structurally rather than through command
/// lowering (token-backend dispatch), living outside the [`Command`]
/// enum. Canonical registry backing `Command::is_statement_keyword`;
/// iterate this (plus [`crate::all_metadata`] names) instead of
/// hardcoding keyword lists elsewhere.
pub const STRUCTURAL_KEYWORDS: &[&str] = &[
    KEYWORD_LET,
    KEYWORD_CONST,
    KEYWORD_FOR,
    KEYWORD_IF,
    KEYWORD_ELSE,
    KEYWORD_SWITCH,
    KEYWORD_CASE,
    KEYWORD_DEFAULT,
    KEYWORD_ASYNC,
    KEYWORD_AWAIT,
    KEYWORD_CANCEL,
    KEYWORD_FUNC,
    KEYWORD_RETURN,
    KEYWORD_WHILE,
    KEYWORD_BREAK,
    KEYWORD_CONTINUE,
    KEYWORD_REMOTE,
    KEYWORD_IMPORT,
    KEYWORD_EXPORT,
    KEYWORD_TYPE,
];

/// Clause keywords that open no statement and need no `Display` quoting
/// (`IN` only heads `FOR` iterations). Declared alongside
/// [`STRUCTURAL_KEYWORDS`] so grammar-conformance tests never hardcode
/// exception lists of their own.
pub const CLAUSE_KEYWORDS: &[&str] = &[KEYWORD_IN];

/// A command argument : either an expandable string or an expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    /// Expandable string. The `bool` indicates whether the argument was
    /// quoted in the source (`true`) or unquoted (`false`). Quoted arguments
    /// that start with `--` are positional, not flags.
    String(String, bool),
    /// Expression : resolved at runtime via evaluate_expr.
    Expr(Expr),
    /// Mixed literal/expression value (e.g. `KEY={{ $x }} tail`). Fragments
    /// resolve independently at runtime and concatenate with no added
    /// separator : inter-fragment gaps are already materialized as `Text`.
    Parts(Vec<ArgPart>),
}

/// One fragment of a mixed [`Arg::Parts`] value.
#[derive(Debug, Clone, PartialEq)]
pub enum ArgPart {
    /// Literal text. The `bool` marks source-quoted regions (exact bytes);
    /// unquoted text carries single-space-normalized gaps.
    Text(String, bool),
    /// Typed expression : resolved via evaluate_expr, never stringified.
    Expr(Expr),
}

impl Arg {
    pub fn as_str(&self) -> &str {
        match self {
            Arg::String(s, _) => s,
            // Expressions and mixed values have no single borrowed string;
            // use `render()` for an owned display form.
            Arg::Expr(_) | Arg::Parts(_) => "",
        }
    }

    /// Owned display form: `String` verbatim, `Expr` as source (`$x`),
    /// `Parts` as fragment concatenation. Used for diagnostics and Display;
    /// runtime resolution must match on variants instead (see resolve_arg).
    pub fn render(&self) -> String {
        match self {
            Arg::String(s, _) => s.clone(),
            Arg::Expr(e) => e.to_string(),
            Arg::Parts(parts) => parts.iter().map(ArgPart::render).collect(),
        }
    }

    pub fn is_quoted(&self) -> bool {
        matches!(self, Arg::String(_, true))
    }
}

impl ArgPart {
    pub fn render(&self) -> String {
        match self {
            ArgPart::Text(s, _) => s.clone(),
            ArgPart::Expr(e) => e.to_string(),
        }
    }
}

impl From<String> for Arg {
    fn from(s: String) -> Self {
        Arg::String(s, false)
    }
}

impl From<&str> for Arg {
    fn from(s: &str) -> Self {
        Arg::String(s.to_string(), false)
    }
}

impl std::fmt::Display for Arg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Arg::String(s, _) => write!(f, "{}", s),
            Arg::Expr(e) => write!(f, "{}", e),
            Arg::Parts(parts) => {
                for part in parts {
                    match part {
                        ArgPart::Text(s, _) => write!(f, "{}", s)?,
                        ArgPart::Expr(e) => write!(f, "{}", e)?,
                    }
                }
                Ok(())
            }
        }
    }
}

impl AsRef<str> for Arg {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq<str> for Arg {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for Arg {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

/// Value-model re-exports: the word, its payload, type descriptors, and the
/// export hook live in [`oxdock_types::value`], the single representation for
/// every type.
pub use oxdock_types::value::{
    OxDockType, SemaphoreState, TypeDescriptor, Value, ValuePayload, clone_boxed, clone_copy,
    clone_shared, drop_boxed, drop_noop, drop_shared, eq_boxed, eq_inline, eq_shared, fmt_boxed,
    fmt_inline, fmt_shared, load_inline, startup_descriptors, store_inline, type_anchor,
    unshare_boxed, unshare_inline, unshare_shared,
};

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Literal(Value),
    /// Binding read (`$name`): `LET` and `CONST` bindings share one
    /// namespace and one read syntax. Whether the name is immutable
    /// is a declaration property, enforced at declare/mutate sites,
    /// never at the read.
    Var {
        name: String,
    },
    /// Qualified immutable read (`$ALIAS::NAME` with optional `.key`
    /// projection): a `CONST` exported by the module imported under
    /// `ALIAS`. Evaluation resolves through the active unit's alias
    /// targets and fails closed on unknown aliases, non-exported
    /// names, and `LET` bindings (never exportable). Non-empty `keys`
    /// traverse the resolved value exactly like `$base.key`.
    ConstRef {
        alias: String,
        name: String,
        keys: Vec<String>,
    },
    /// Environment read (`env:KEY`): resolves against the script
    /// environment at evaluation time.
    Env(String),
    /// Key path traversal (`$base.key`) over either binding family.
    KeyPath {
        base: String,
        keys: Vec<String>,
    },
    List(Vec<Expr>),
    Map(Vec<(String, Expr)>),
    /// Inline block (`LET $a: STRING = { RETURN "hi" }`): runs its steps in
    /// a fresh scope when evaluated and yields the `RETURN` value
    /// (fallthrough yields `""`, mirroring a zero-arg function body).
    /// Parsed only where `map_literal` fails, so `{k: v}` stays a map.
    Block(Vec<Step>),
    Call {
        name: String,
        args: Vec<Expr>,
    },
    /// Variable inspection (`INSPECT($var)`): carries the variable
    /// name unevaluated so evaluation can snapshot the binding.
    /// Produced only by the parser for the exact `INSPECT`
    /// name; evaluators match on this variant and never on a
    /// function-name string.
    Inspect {
        name: String,
    },
    Compare {
        op: CompareOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Arithmetic {
        op: ArithOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    /// Lowering-optimized form: folded literals stay `Literal`, dynamic
    /// arithmetic/comparison subtrees arrive here as flat RPN.
    CompiledMath(Vec<MathOp>),
    /// Fresh anonymous pipe backend (`LET $p: PIPE` with no initializer).
    /// Evaluates to a pipe value keyed by a generated name that no
    /// `pipe:` literal can spell, so bare declarations never collide
    /// with named pipes. Transitional representation until backends
    /// become owned handles.
    FreshPipe,
    /// Lowering-only intermediate staging `9223372036854775808` (the unsigned
    /// half of `i64::MIN`). Valid only as the direct child of unary `-`;
    /// any instance reaching lowering completion bails integer overflow.
    UnsignedIntBoundary(u64),
    Not(Box<Expr>),
    Logical {
        op: LogicalOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeMarkers {
    pub(crate) enter: usize,
    pub(crate) exit: usize,
}

impl ScopeMarkers {
    pub const NONE: Self = Self { enter: 0, exit: 0 };

    #[doc(hidden)]
    pub const fn __from_macro(enter: usize, exit: usize) -> Self {
        Self { enter, exit }
    }

    #[cfg(feature = "proc-macro-api")]
    #[doc(hidden)]
    pub const fn __macro_counts(self) -> (usize, usize) {
        (self.enter, self.exit)
    }
}

#[derive(Debug, Clone)]
pub struct Step {
    pub guard: Option<GuardExpr>,
    pub kind: StepKind,
    pub scope: ScopeMarkers,
    /// 1-based source line of the statement that produced this step
    /// (`0` when unknown: hand-built steps, synthetic streams). Stamped
    /// at lower time from the split statement, so runtime errors can
    /// name the failing line. Never rendered by `Display` (output must
    /// stay reparse-stable) and never compared by content equality
    /// (provenance, like quoting flags and scope markers).
    pub line: usize,
    /// 1-based column where the statement starts (`0` when unknown).
    /// Same stamping, same provenance rules as `line`; runtime errors
    /// render both.
    pub col: usize,
}

impl PartialEq for Step {
    fn eq(&self, other: &Self) -> bool {
        self.guard == other.guard && self.kind == other.kind && self.scope == other.scope
    }
}

impl Eq for Step {}

impl Step {
    pub fn clear_scope_markers(&mut self) {
        self.scope = ScopeMarkers::NONE;
    }

    /// Definition span for this step in the shared transport type.
    /// Derived from the stamped `line`/`col` provenance (no new data,
    /// so equality and rendering are untouched): line-only when the
    /// column is unknown, fully unknown when the line is `0`.
    pub fn span(&self) -> Span {
        if self.line == 0 {
            return Span::default();
        }
        if self.col == 0 {
            return Span::line_only(self.line);
        }
        Span::line_col(self.line, self.col)
    }

    /// Symbol this step defines, with its definition span. Covers
    /// `TYPE` aliases and `FUNC` definitions only: the go-to-definition
    /// primitive future symbol tables build on. Returns `None` for
    /// every other step.
    pub fn defined_symbol(&self) -> Option<(&str, Span)> {
        match &self.kind {
            StepKind::TypeAlias { name, .. } => Some((name.as_str(), self.span())),
            StepKind::FuncDef { name, .. } => Some((name.as_str(), self.span())),
            _ => None,
        }
    }
}

/// One folded scope event for a flat step slice. Single owner for
/// marker arithmetic: `oxdock-core` builds block trees from these
/// events without ever reading marker counts.
#[derive(Debug, Clone, Copy)]
pub enum ScopeFold<'a> {
    Enter { line: usize, col: usize },
    Leaf(&'a Step),
    Exit,
}

/// Fold flat scope markers into open, leaf, and close events. Enters
/// precede the leaf and exits follow it; excess exits clamp at zero
/// and an unclosed tail closes at the end, matching the historical
/// `lower_blocks` folding exactly.
pub fn fold_scope(steps: &[Step]) -> Vec<ScopeFold<'_>> {
    let mut out = Vec::new();
    let mut depth: usize = 0;
    for step in steps {
        for _ in 0..step.scope.enter {
            out.push(ScopeFold::Enter {
                line: step.line,
                col: step.col,
            });
            depth += 1;
        }
        out.push(ScopeFold::Leaf(step));
        for _ in 0..step.scope.exit {
            if depth == 0 {
                break;
            }
            out.push(ScopeFold::Exit);
            depth -= 1;
        }
    }
    while depth > 0 {
        out.push(ScopeFold::Exit);
        depth -= 1;
    }
    out
}

/// Flat-marker top-level steps: single owner for the import
/// pre-pass depth arithmetic. Add-enter, test zero, then sub-exit,
/// so a single-step block reads nested while the following sibling
/// restores zero, and an unclosed tail stays non-top-level. Excess
/// exits clamp at zero via `saturating_sub`.
pub fn flat_top_level_steps(steps: &[Step]) -> impl Iterator<Item = &Step> {
    let mut depth: usize = 0;
    steps.iter().filter(move |step| {
        depth = depth.saturating_add(step.scope.enter);
        let top = depth == 0;
        depth = depth.saturating_sub(step.scope.exit);
        top
    })
}

impl Expr {
    /// Visit this expression and every descendant, depth first. `Block`
    /// steps recurse through [`StepKind::walk_step_exprs`](crate::commands::StepKind::walk_step_exprs),
    /// so inline bodies are covered; `CompiledMath` ops are opaque here
    /// (match `MathOp::Call` in the visitor when call names matter).
    /// Exhaustive over variants: adding an `Expr` shape fails compilation
    /// here, never silently.
    pub fn walk(&self, f: &mut impl FnMut(&Expr)) {
        f(self);
        match self {
            Expr::Literal(_)
            | Expr::Var { .. }
            | Expr::ConstRef { .. }
            | Expr::Env(_)
            | Expr::KeyPath { .. }
            | Expr::Inspect { .. }
            | Expr::FreshPipe
            | Expr::UnsignedIntBoundary(_) => {}
            Expr::Call { args, .. } => {
                for arg in args {
                    arg.walk(f);
                }
            }
            Expr::List(items) => {
                for item in items {
                    item.walk(f);
                }
            }
            Expr::Map(entries) => {
                for (_, value) in entries {
                    value.walk(f);
                }
            }
            Expr::Block(steps) => {
                for step in steps {
                    step.kind.walk_step_exprs(f);
                }
            }
            Expr::Compare { left, right, .. }
            | Expr::Arithmetic { left, right, .. }
            | Expr::Logical { left, right, .. } => {
                left.walk(f);
                right.walk(f);
            }
            Expr::CompiledMath(_) => {}
            Expr::Not(inner) => inner.walk(f),
        }
    }

    /// Mutable twin of [`walk`](Self::walk): visits this expression and
    /// every descendant depth first. `Block` interiors are skipped:
    /// inline bodies were lowered as their own statements with their
    /// own `FUNC`/import frames, so outer-scope qualification must
    /// never rewrite them. `CompiledMath` stays opaque like above.
    /// Exhaustive over variants, so new shapes fail compilation here.
    pub fn walk_mut(&mut self, f: &mut impl FnMut(&mut Expr)) {
        f(self);
        match self {
            Expr::Literal(_)
            | Expr::Var { .. }
            | Expr::ConstRef { .. }
            | Expr::Env(_)
            | Expr::KeyPath { .. }
            | Expr::Inspect { .. }
            | Expr::FreshPipe
            | Expr::UnsignedIntBoundary(_) => {}
            Expr::Call { args, .. } => {
                for arg in args {
                    arg.walk_mut(f);
                }
            }
            Expr::List(items) => {
                for item in items {
                    item.walk_mut(f);
                }
            }
            Expr::Map(entries) => {
                for (_, value) in entries {
                    value.walk_mut(f);
                }
            }
            Expr::Block(_) => {}
            Expr::Compare { left, right, .. }
            | Expr::Arithmetic { left, right, .. }
            | Expr::Logical { left, right, .. } => {
                left.walk_mut(f);
                right.walk_mut(f);
            }
            Expr::CompiledMath(_) => {}
            Expr::Not(inner) => inner.walk_mut(f),
        }
    }
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Expr::Literal(v) => write!(f, "{}", v),
            Expr::Var { name } => {
                write!(f, "{VAR_SIGIL}{}", name)
            }
            Expr::ConstRef { alias, name, keys } => {
                write!(f, "{}", sigil_qualified(alias, name))?;
                for key in keys {
                    write!(f, "{KEY_PATH_SEPARATOR}{key}")?;
                }
                Ok(())
            }
            Expr::Env(key) => write!(f, "env:{}", key),
            Expr::KeyPath { base, keys } => {
                write!(f, "{VAR_SIGIL}{}", base)?;
                for key in keys {
                    write!(f, "{KEY_PATH_SEPARATOR}{key}")?;
                }
                Ok(())
            }
            Expr::Call { name, args } => {
                write!(f, "{}(", name)?;
                for (i, arg) in args.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", arg)?;
                }
                write!(f, ")")
            }
            Expr::Inspect { name } => {
                write!(f, "{KEYWORD_INSPECT}(${})", name)
            }
            Expr::List(items) => {
                write!(f, "[")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", item)?;
                }
                write!(f, "]")
            }
            Expr::Map(entries) => {
                write!(f, "{{")?;
                for (i, (key, val)) in entries.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "\"{}\": {}", key, val)?;
                }
                write!(f, "}}")
            }
            Expr::Block(steps) => {
                write!(f, "{{ ")?;
                for (i, step) in steps.iter().enumerate() {
                    if i > 0 {
                        write!(f, "; ")?;
                    }
                    write!(f, "{}", step.kind)?;
                }
                write!(f, " }}")
            }
            Expr::Compare { op, left, right } => {
                // Parenthesized like `Arithmetic`/`Logical` below, so
                // nested comparisons round-trip (`(a == b) == c` parses;
                // `a == b == c` does not). Found by expression fuzz.
                write!(f, "({} {} {})", left, op, right)
            }
            Expr::Arithmetic { op, left, right } => {
                write!(f, "({} {} {})", left, op, right)
            }
            Expr::CompiledMath(ops) => {
                write!(f, "{}", format_compiled_math(ops))
            }
            // No expression syntax produces this (bare `LET` is a
            // statement): render loudly non-round-trippable so a stray
            // use fails at re-parse instead of aliasing a named pipe.
            Expr::FreshPipe => write!(f, "<fresh pipe>"),
            Expr::UnsignedIntBoundary(n) => write!(f, "{}", n),
            Expr::Not(inner) => {
                // Parenthesize compound operands so Display round-trips:
                // `!(a == b)` must not render as `!a == b` (= `(!a) == b`).
                match inner.as_ref() {
                    Expr::Compare { .. } | Expr::Arithmetic { .. } | Expr::CompiledMath(_) => {
                        write!(f, "!({})", inner)
                    }
                    _ => write!(f, "!{}", inner),
                }
            }
            Expr::Logical { op, left, right } => {
                write!(f, "({} {} {})", left, op, right)
            }
        }
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(expr) = &self.guard {
            write!(f, "[{}] ", expr)?;
        }
        write!(f, "{}", self.kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Bidirectional lock between the token backend and the keyword registry.
    /// Fails CI if a statement keyword is renamed or deleted on either side.
    /// Every [`STRUCTURAL_KEYWORDS`] entry must be claimed by the backend:
    /// parsing it bare either succeeds (operand-less forms like `BREAK`)
    /// or fails structurally — never as a bare `unknown command` (issue
    /// #143). Conversely every head the element loop treats structurally
    /// must be registered here or in the command table.
    #[test]
    fn statement_keywords_match_backend() {
        // Transparency lock: for a bare keyword the backend must never
        // invent a failure of its own. Either it claims the shape
        // (`BREAK`/`CONTINUE`/operand-less `RETURN` lower directly) or
        // it routes straight to lowering and reports lowering's own
        // kind (production lowering, which knows every structural
        // head). A backend hard-fail shadowing lowering would fire
        // here; kind drift between the two would fire too.
        for kw in STRUCTURAL_KEYWORDS {
            let via_backend = crate::parse_script(kw, crate::commands::lower_command);
            let via_lowering =
                crate::commands::lower_command(kw, Vec::new()).map(|kind| crate::Step {
                    guard: None,
                    kind,
                    scope: ScopeMarkers::NONE,
                    line: 0,
                    col: 0,
                });
            match (via_backend, via_lowering) {
                (Ok(_), _) => {}
                (Err(a), Err(b)) => {
                    assert_eq!(
                        a.kind(),
                        b.kind(),
                        "backend kind drift for bare keyword {kw}: {a} vs {b}"
                    );
                }
                (Err(a), Ok(_)) => {
                    panic!("backend rejects bare keyword {kw} that lowering accepts: {a}")
                }
            }
        }
        // Heads the element loop dispatches structurally (not through
        // generic lowering) must stay registered; update this list with
        // the dispatch when adding a head.
        for head in [
            "LET",
            "CONST",
            "RETURN",
            "BREAK",
            "CONTINUE",
            "IF",
            "FOR",
            "WHILE",
            "FUNC",
            "REMOTE",
            "INHERIT_ENV",
            "WITH_IO",
            "ASYNC",
            "TIMEOUT",
            "ISOLATED",
            "AWAIT",
            "CANCEL",
            "RUN",
            "IMPORT",
            "EXPORT",
            "TYPE",
        ] {
            assert!(
                STRUCTURAL_KEYWORDS.contains(&head)
                    || crate::all_metadata().iter().any(|m| m.name == head),
                "structural head {head} is not registered"
            );
        }
    }

    /// Category convention lock: every multi-word command groups under a
    /// registered `COMMAND_CATEGORIES` prefix. Adding a command under a
    /// new category fails here until the prefix registers (one line).
    #[test]
    fn command_names_group_by_category() {
        for command in COMMANDS {
            let name = command.as_str();
            let Some((prefix, _)) = name.split_once('_') else {
                continue;
            };
            assert!(
                COMMAND_CATEGORIES.contains(&prefix),
                "command {name} introduces unregistered category {prefix}; add it to COMMAND_CATEGORIES"
            );
        }
    }

    /// Registry/parse parity: every indexed command name must resolve
    /// through `Command::parse` (or be a structural keyword). The
    /// token-stream splitter consults `parse`, never the metadata
    /// table, so a registry-only command glues onto the previous line
    /// and its arguments misparse as the neighbor's. Structural names
    /// take the keyword path instead, and doc-only entries (`in_index:
    /// false`, like `MUTATION`) are not parseable heads by design.
    #[test]
    fn registry_commands_all_parse() {
        for meta in crate::all_metadata() {
            if !meta.in_index || STRUCTURAL_KEYWORDS.contains(&meta.name) {
                continue;
            }
            assert!(
                Command::parse(meta.name).is_some(),
                "registry command {} has no Command::parse arm",
                meta.name
            );
        }
    }

    /// Definition spans ride the shared transport type: `TYPE`/`FUNC`
    /// steps expose their stamped line/col as a [`Span`], and
    /// `defined_symbol` names the symbol. Everything else defines
    /// nothing. Unknown positions stay unknown (`line == 0`).
    #[test]
    fn definition_spans_cover_type_and_func() {
        let alias = Step {
            guard: None,
            kind: StepKind::TypeAlias {
                name: "EMP".to_string(),
                target: "MAP<n: STRING>".to_string(),
            },
            scope: ScopeMarkers::NONE,
            line: 3,
            col: 5,
        };
        let (name, span) = alias.defined_symbol().expect("alias defines");
        assert_eq!(name, "EMP");
        assert_eq!(span.line, 3);
        assert_eq!(span.col_start, Some(5));

        let func = Step {
            guard: None,
            kind: StepKind::FuncDef {
                name: "F".to_string(),
                params: Vec::new(),
                return_type: "VOID".to_string(),
                is_async: false,
                body: Vec::new(),
                docs: None,
            },
            scope: ScopeMarkers::NONE,
            line: 7,
            col: 1,
        };
        let (name, span) = func.defined_symbol().expect("func defines");
        assert_eq!(name, "F");
        assert_eq!(span.line, 7);

        let plain = Step {
            guard: None,
            kind: StepKind::Break,
            scope: ScopeMarkers::NONE,
            line: 9,
            col: 1,
        };
        assert!(plain.defined_symbol().is_none());

        let unknown = Step {
            guard: None,
            kind: StepKind::Break,
            scope: ScopeMarkers::NONE,
            line: 0,
            col: 0,
        };
        assert_eq!(unknown.span().line, 0);
    }

    /// End to end: parsed `TYPE`/`FUNC` steps carry definition spans
    /// from stamping, so future symbol tables read positions off the
    /// AST instead of re-lexing.
    #[test]
    fn parsed_definitions_carry_spans() {
        let steps = crate::parse_script(
            indoc::indoc! {r#"
                TYPE EMP = MAP<n: STRING>
                FUNC F(): VOID {
                RETURN
                }
            "#},
            crate::commands::lower_command,
        )
        .expect("definitions parse");
        let mut names: Vec<(&str, usize)> = steps
            .iter()
            .filter_map(|s| s.defined_symbol().map(|(n, span)| (n, span.line)))
            .collect();
        names.sort();
        assert_eq!(names, vec![("EMP", 1), ("F", 2)]);
    }
}
