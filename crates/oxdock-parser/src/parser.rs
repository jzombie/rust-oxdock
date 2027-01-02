//! Script parser: [`Tok`] stream to [`Step`].
//!
//! The single parser for string scripts and braced-macro token
//! streams. The string entry points at the bottom of this module lex
//! with `lex_str` and lower here; the braced-macro frontend fuses
//! span-adjacent literals, runs the same scanner, and lowers here.
//!
//! Statement boundaries resolve here from grammar state, never in the
//! lexers: groups arrive structurally atomic, so at each nesting level
//! a `Newline`/`Semicolon` ends the statement. Continuation exceptions
//! (trailing `=`, `IN`, trailing `ASYNC`, bare wrapper heads) land with
//! their structural slices; the decision point is
//! `boundary_ends_statement`.
//!
//! Coverage: generic commands (head word plus gap-split args with
//! quote-accurate joins), guards (leading `[..]` groups; in-body
//! brackets splice to raw text), `LET`/reassignment (`$var = <expr>`)/`RETURN`
//! with the full expression tiers, static calls and RUN-exec with instruction
//! exactness, single-command wrappers (`WITH_IO`/`TIMEOUT`/`ISOLATED`/
//! `ASYNC`), io-blocks, `AWAIT`/`CANCEL`, multi-element statements,
//! block statements (`IF`/`FOR`/`WHILE`/`FUNC`/`REMOTE`/`TYPE`/
//! `IMPORT`/`EXPORT`), guard blocks, and a whole-script post-pass
//! (prelude order, COPY placement, EXPORT membership). Comments ride
//! as `TokKind::Comment` markers plus mid-line `//`/`#`/`/*` gap
//! rules.
//!
//! Design record: shared lowering cores with parser-native token
//! classification. Each item below states what is shared and what is
//! parser-native (verified by the lexer-agreement oracle and the fuzz
//! harness).
//! - Argument assembly matches single-quoted-string `quoted=true` and
//!   multi-fragment space-or-empty joins by the `joint` flag.
//! - `key_char`/`bare_run`/`value_run` implement the guard key/value
//!   charsets (everything but `: = ! , | ( ) ] $`, whitespace, and
//!   comment opens; `eq` values cross gaps like the atomic span).
//! - `ns_guard` validates namespaces with shared messages.
//! - Guard validation strings (`any(...)/all(...)/eq(...)` shapes)
//!   carry shared messages.
//! - `parse_guard_groups` folds stacked brackets with `All` (the
//!   statement-guard stash semantics).
//! - The expression tiers implement or/and/compare/ordering/add/mul/
//!   unary/atom precedence over [`Tok`]; lowering runs through the
//!   shared constructors (`make_arith`, `make_compare`,
//!   `apply_unary_neg`, `reject_boundary`, `classify_numeric_text`,
//!   `canonicalize_spelling`, `lower_block_string`).
//! - Static call resolution is truly shared (`resolve_call_name`,
//!   `check_func_ident` in `resolve.rs`).
//! - Instruction tokens are truly shared (`InsToken`,
//!   `lower_env_tokens`, `lower_expand_tokens`,
//!   `canonical_assignment_arg` in `commands.rs`); only the
//!   token-level classifiers (key runs, boundaries, call shapes,
//!   expression extension) are parser-native.
//! - Numeric `_`-separator shape gating, bare-word charsets, and
//!   `-`-prefix dispatch match the lexical rules (durations, paths,
//!   and versions lex as bare words; `-f` stays literal).
//! - Wrapper validators are truly shared (`check_tty_wrapping`,
//!   `reject_async_in_capture`, `reject_pipe_stdout_in_capture`,
//!   `rewrite_isolated_inherit`, `contains_inherit_env`,
//!   `reject_nested_inherit_env`, `merge_bindings`, `IoBindingSet`,
//!   `and_guard_exprs`, `reject_with_io_in_async` in `commands.rs`;
//!   in `commands.rs`); only the token-level shape classifiers
//!   (duration gate, binding splitter, await/cancel shapes,
//!   block-vs-template, inherit keys) are parser-native.
//! - The element loop lowers consecutive elements to end of run:
//!   structural pairs end mid-line and trailing elements form
//!   following steps (guards attach to the first only); the `WITH_IO`
//!   pending wait holds bare brackets across separators.
//! - Block headers: `IF`/`FOR`/`WHILE` conditions miss to generic
//!   on unclassified expression failure (classified callee failures
//!   and inline-block failures propagate); `FUNC` paren-group params parse with `gap_nl`
//!   discipline (shared helper, like call args); `REMOTE` targets/blocks/bindings; `TYPE` maximal
//!   shape match; `IMPORT`/`EXPORT` lists. Shared
//!   validators are truly shared (`validate_remote_copy_placement`,
//!   `contains_remote_block`, `collect_remote_body_symbols`,
//!   `validate_exports` in `commands.rs`).
//! - Scope marking: top-level guard nesting
//!   bumps each level (stateful `pending_scope_enters`); wrapper and
//!   guard-block bodies pin 0/0 (`parse_body_steps` without marking).
//! - Comment handling: statement-position
//!   comments vanish (releasing `ELSE` holds), gap positions skip,
//!   arg positions type or glue literally; `/*` depth protects
//!   separators in the splitter, and group scanning copies comments
//!   through for the recursive re-lex.

use crate::ast::{
    Arg, ArithOp, CompareOp, Expr, Guard, GuardExpr, IoBinding, IoStream, LogicalOp, ModuleTable,
    Ns, ScopeMarkers, Step, StepKind, Value,
};
use crate::command::ArgType;
use crate::commands::{
    BindRhs, InsToken, apply_unary_neg, canonical_assignment_arg, check_tty_wrapping,
    classify_numeric_text, invalid_float_literal, is_known_command, lower_env_tokens,
    lower_expand_tokens, make_arith, make_compare, numeric_shape_ok, reject_boundary,
};
use crate::constants::{
    INJECT_PREFIX, INJECT_SUFFIX, KEY_PATH_SEPARATOR_CHAR, KEYWORD_AS, KEYWORD_ASYNC,
    KEYWORD_AWAIT, KEYWORD_BREAK, KEYWORD_CANCEL, KEYWORD_CASE, KEYWORD_CONST, KEYWORD_CONTINUE,
    KEYWORD_DEFAULT, KEYWORD_ECHO, KEYWORD_ELSE, KEYWORD_ENV, KEYWORD_EXPAND, KEYWORD_EXPORT,
    KEYWORD_FAIL, KEYWORD_FOR, KEYWORD_FROM, KEYWORD_FUNC, KEYWORD_IF, KEYWORD_IMPORT, KEYWORD_IN,
    KEYWORD_INHERIT_ENV, KEYWORD_INSPECT, KEYWORD_ISOLATED, KEYWORD_LET, KEYWORD_REMOTE,
    KEYWORD_RETURN, KEYWORD_RUN, KEYWORD_SWITCH, KEYWORD_TIMEOUT, KEYWORD_TYPE, KEYWORD_WHILE,
    KEYWORD_WITH_IO, MODULE_SEPARATOR, VAR_SIGIL_CHAR, qualify, sigil_qualified, sigil_var,
};
use crate::diagnostics as dsl_diag;
use crate::error::{ParseError, ParseErrorKind, ParseResult, SpanContext};
use crate::tag::{HANDLE_TYPE_NAME, INT_TYPE_NAME, STRING_TYPE_NAME};
use oxdock_diagnostics::Diagnostic;

use crate::resolve::resolve_call_name;
use crate::tok::{GroupDelim, LexError, Tok, TokKind, lex_str};
use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt;

/// Backend error. Carries the statement index and message; the string
/// entry points below map it to [`crate::ParseError`]. Lowering
/// failures from the shared `lower` dispatcher stringify through here
/// so success paths compare exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenError {
    pub stmt: usize,
    /// 1-based source line, `0` when unknown (the split loops stamp the
    /// enclosing statement's line on the way out, so only genuinely
    /// position-less errors stay `0`).
    pub line: usize,
    /// 1-based start column of the enclosing statement, `0` when
    /// unknown (stamped alongside `line`).
    pub col: usize,
    pub msg: String,
    /// Lowering failures preserve the dispatcher's classification
    /// (`UnknownCommand`, `InvalidSyntax`, `Validation`); `None` means
    /// a parser-native structural failure.
    pub kind: Option<ParseErrorKind>,
    /// Owning keyed diagnostic, when this error wraps a dispatcher
    /// [`ParseError`] built via `ParseError::from_diagnostic` or a
    /// direct `check_arg` failure carrying its own diagnostic. The
    /// entry points reattach it verbatim so stable keys survive the
    /// token-stream round trip; other parser-native errors leave this
    /// as `None` and rewrap from the message string as before. Boxed:
    /// diagnostics are cold-path only and `TokenError` travels by
    /// value in every `Result`.
    pub diagnostic: Option<Box<Diagnostic>>,
    /// Structured hint from the wrapped [`ParseError`], when the
    /// dispatcher set one. Reattached alongside the diagnostic so
    /// `hint()` survives the round trip; parser-native errors leave
    /// this as `None`.
    pub hint: Option<String>,
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "parse error in statement {}: {}",
            self.stmt + 1,
            self.msg
        )
    }
}

impl std::error::Error for TokenError {}

/// Lift a dispatcher/resolver [`ParseError`] into a [`TokenError`],
/// preserving its machine-readable classification (the entry points
/// convert it back verbatim, so `UnknownCommand`/`InvalidSyntax`/
/// `Validation` survive the round trip) and its owning diagnostic, so
/// stable keys survive too. The message is the dispatcher's own
/// display text; the split loops stamp the line.
fn lower_err(stmt: usize, e: ParseError) -> TokenError {
    TokenError {
        stmt,
        line: 0,
        col: 0,
        msg: e.to_string(),
        kind: Some(e.kind().clone()),
        diagnostic: e.diagnostic().cloned().map(Box::new),
        hint: e.hint().map(str::to_string),
    }
}

/// One split statement: leading bracket groups (guard region) plus
/// the body tokens. `brace_detached` records a
/// `Newline`/`Semicolon` between the guard region and a brace-headed
/// body: in-body such statements are hard errors (a bare `{` is
/// illegal inside blocks), while top level merges or parses guard
/// blocks regardless.
#[derive(Debug, Clone)]
struct Stmt {
    guard: Vec<Tok>,
    body: Vec<Tok>,
    brace_detached: bool,
    /// 1-based source line where the body starts (guards ride on
    /// earlier lines; errors report this).
    line: usize,
    /// 1-based column where the body starts (`0` when the head token
    /// carries no coordinates: synthetic streams). Read off the first
    /// body token, which always has the statement's own start.
    col: usize,
}

impl PartialEq for Stmt {
    fn eq(&self, other: &Self) -> bool {
        // Coordinates are provenance (never rendered, never compared),
        // like `Step`/`Tok`: two splits of one text compare equal.
        self.guard == other.guard
            && self.body == other.body
            && self.brace_detached == other.brace_detached
    }
}

impl Eq for Stmt {}

/// True when a newline continues the statement for a multi-line
/// generic: the body opens a type-carrying statement (TYPE/LET/CONST/FOR)
/// and holds an unclosed `<...>` shape. Only a joint `<` after an
/// uppercase word opens (never `<=`, never `$VAR<`), so spaced
/// comparisons keep ending the statement as before. FUNC needs no
/// gate: parameter types ride inside the atomic paren group, and the
/// grammar defines no return-type position after the group.
fn type_continuation_rides(body: &[Tok], next: Option<&Tok>) -> bool {
    if !matches!(
        body.first().map(|t| &t.kind),
        Some(TokKind::Word(w)) if w == KEYWORD_TYPE || w == KEYWORD_LET || w == KEYWORD_CONST || w == KEYWORD_FOR
    ) {
        return false;
    }
    open_generic_depth(body, next) > 0
}

/// Index of the first meaningful token at or after `from`: skips
/// newlines, lexer comment markers, and `#`/`//`/`/* */` runs (the
/// gap rule's comment territory). `None` when only gaps remain (an
/// unclosed block comment leaves nothing meaningful either).
fn next_meaningful(toks: &[Tok], mut j: usize) -> Option<usize> {
    loop {
        match toks.get(j).map(|t| &t.kind) {
            None => return None,
            Some(TokKind::Newline | TokKind::Comment(_)) => j += 1,
            Some(TokKind::Punct('#')) => {
                while j < toks.len() && !matches!(&toks[j].kind, TokKind::Newline) {
                    j += 1;
                }
            }
            Some(TokKind::Punct('/')) if is_comment_open(toks, j) => {
                j = skip_inline_comment(toks, j)?;
            }
            Some(_) => return Some(j),
        }
    }
}

/// True when a newline continues an expression-headed statement
/// (IF/WHILE/LET/CONST/FOR/RETURN/SWITCH/CASE, `$var` assignment):
/// the body ends in a binary operator awaiting its operand, or the
/// next token opens one. Only operator-adjacent breaks ride, so a
/// complete expression still ends its statement at the newline.
fn expr_continuation_rides(body: &[Tok], rest: &[Tok]) -> bool {
    let head_word = match body.first().map(|t| &t.kind) {
        Some(TokKind::Word(w)) => Some(w.as_str()),
        _ => None,
    };
    let expr_head = matches!(
        head_word,
        Some(
            KEYWORD_IF
                | KEYWORD_WHILE
                | KEYWORD_LET
                | KEYWORD_CONST
                | KEYWORD_FOR
                | KEYWORD_RETURN
                | KEYWORD_SWITCH
                | KEYWORD_CASE
        )
    ) || matches!(
        body.first().map(|t| &t.kind),
        Some(TokKind::Punct(VAR_SIGIL_CHAR))
    );
    if !expr_head {
        return false;
    }
    // Capture bindings (`LET $s: STRING = RUN ...`) hold shell/arg
    // payload, not an expression: a trailing operator there is text
    // (`%VAR%`, globs), so the statement still ends at the newline.
    // The RHS lead decides, mirroring `parse_let_rhs`: a statement
    // keyword right after the binding `=` captures; anything else
    // parses as an expression. Pure expression heads never capture.
    let capture_head = matches!(head_word, Some(KEYWORD_LET | KEYWORD_CONST))
        || matches!(
            body.first().map(|t| &t.kind),
            Some(TokKind::Punct(VAR_SIGIL_CHAR))
        );
    if capture_head
        && let Some(eq) = find_assign_eq(body)
        && let Some(lead_idx) = next_meaningful(body, eq + 1)
        && matches!(&body[lead_idx].kind, TokKind::Word(w) if crate::ast::Command::is_statement_keyword(w))
    {
        return false;
    }
    // Last meaningful token in the body, found by walking
    // `next_meaningful` forward: it skips newlines, lexer comment
    // markers, and `#`/`//`/`/* */` runs wherever they sit
    // (comment-only lines between operator and operand, an inline
    // block comment before the trailing operator, trailing comment
    // tails), so the token awaiting an operand is the body's last
    // meaningful token regardless of line shape. A complete
    // expression ends in its operand token, never an operator, so
    // earlier ridden lines cannot swallow the next statement.
    let mut last_meaningful: Option<&Tok> = None;
    let mut pos = 0;
    while let Some(idx) = next_meaningful(body, pos) {
        last_meaningful = Some(&body[idx]);
        pos = idx + 1;
    }
    let awaits_operand = last_meaningful.is_some_and(|t| {
        matches!(
            &t.kind,
            TokKind::Punct('&' | '|' | '=' | '!' | '<' | '>' | '+' | '-' | '*' | '/' | ',')
        )
    });
    // A leading operator continues the expression only as a real
    // binary operator: `&&`/`||`/`==`/`!=` ride as joint pairs (the
    // `eat_op` rule), never as lone `&`/`|`/`=`/`!` starts.
    let joint_pair = |idx: usize, second: char| {
        rest.get(idx + 1)
            .is_some_and(|t| t.joint && matches!(&t.kind, TokKind::Punct(c) if *c == second))
    };
    let opens_operator = next_meaningful(rest, 0).is_some_and(|j| match &rest[j].kind {
        TokKind::Punct('&') => joint_pair(j, '&'),
        TokKind::Punct('|') => joint_pair(j, '|'),
        TokKind::Punct('=') => joint_pair(j, '='),
        TokKind::Punct('!') => joint_pair(j, '='),
        TokKind::Punct('<' | '>' | '+' | '-' | '*' | '/') => true,
        _ => false,
    });
    awaits_operand || opens_operator
}

/// Unclosed `<...>` depth over a statement body: a joint `<` after
/// an uppercase word opens (generic instantiation), `>` closes.
fn open_generic_depth(body: &[Tok], next: Option<&Tok>) -> usize {
    let mut depth = 0usize;
    for (idx, tok) in body.iter().enumerate() {
        if !matches!(&tok.kind, TokKind::Punct('<')) {
            if matches!(&tok.kind, TokKind::Punct('>')) && depth > 0 {
                depth -= 1;
            }
            continue;
        }
        if !tok.joint {
            continue;
        }
        if idx == 0 {
            continue;
        }
        if !matches!(
            body.get(idx - 1).map(|t| &t.kind),
            Some(TokKind::Word(w)) if is_upper_ident(w)
        ) {
            continue;
        }
        // `$VAR<` is a comparison, never a generic.
        if idx >= 2
            && body.get(idx - 1).is_some_and(|t| t.joint)
            && matches!(
                body.get(idx - 2).map(|t| &t.kind),
                Some(TokKind::Punct(VAR_SIGIL_CHAR))
            )
        {
            continue;
        }
        // `<=` is a comparison lead, never a generic open.
        let followed_by_eq = matches!(
            body.get(idx + 1).map(|t| &t.kind),
            Some(TokKind::Punct('='))
        ) || (idx + 1 == body.len()
            && matches!(next.map(|t| &t.kind), Some(TokKind::Punct('='))));
        if !followed_by_eq {
            depth += 1;
        }
    }
    depth
}

/// Grammar-state boundary decision: does this `Newline`/`Semicolon`
/// end the statement? Groups are atomic, so every statement fits one
/// logical token line; every keyword-headed statement (commands,
/// wrappers, `LET`/`AWAIT`, block statements, directives) ends here.
/// Only non-word heads fail, exactly like the grammar's element
/// mismatch.
fn boundary_ends_statement(body: &[Tok]) -> Result<bool, String> {
    let head = match body.first() {
        None => return Ok(true),
        Some(t) => t,
    };
    match &head.kind {
        TokKind::Word(_) | TokKind::Punct(VAR_SIGIL_CHAR) => Ok(true),
        // A lone leading `{...}` ends here too: the splitter merges
        // it into pending waits (`WITH_IO`, `IF`/`ELSE` chains) or
        // emits it for block-statement lowering, never splitting
        // inside.
        TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        } => Ok(true),
        _ => Err("statement must open with a command word".to_string()),
    }
}

/// Bare `WITH_IO [..]` with no inner command: holds the line for a
/// following `{...}` block (bare-bracket hold), which merges into one
/// io-block statement. Anything else (or EOF) fails exactly like the
/// grammar's `must be followed by '{'`.
fn is_bare_with_io(body: &[Tok]) -> bool {
    matches!(body.first().map(|t| &t.kind), Some(TokKind::Word(w)) if w == KEYWORD_WITH_IO)
        && matches!(
            body.get(1).map(|t| (&t.kind, t.joint)),
            Some((
                TokKind::Group {
                    delim: GroupDelim::Bracket,
                    ..
                },
                false
            ))
        )
        && body.len() == 2
}

/// An if-tailed statement body: head `IF`, ends with a non-template
/// brace (the then/else-if block), ignoring trailing gap comments.
/// Trailing `//`/`#` runs and balanced `/* */` strip backward (the
/// grammar's `gap` eats them before the `ELSE` chain, joint state
/// irrelevant after a complete pair); anything else trailing (text,
/// groups, strings) breaks the tail. Over-holding is safe: a merged
/// non-`ELSE` follower releases, and a merged `ELSE` parses exactly
/// where the grammar would.
fn is_if_tail(body: &[Tok]) -> bool {
    if !matches!(body.first().map(|t| &t.kind), Some(TokKind::Word(w)) if w == KEYWORD_IF) {
        return false;
    }
    let mut end = body.len();
    loop {
        // Lexer comment markers.
        while end > 0 && matches!(&body[end - 1].kind, TokKind::Comment(_)) {
            end -= 1;
        }
        // Earliest comment opener (`//`-pair, `#`, `/*`-pair) starts
        // trailing comment territory.
        let mut cut = None;
        let mut k = 0;
        while k < end {
            match &body[k].kind {
                TokKind::Punct('#') => {
                    cut = Some(k);
                    break;
                }
                TokKind::Punct('/') if is_comment_open(&body[..end], k) => {
                    cut = Some(k);
                    break;
                }
                _ => k += 1,
            }
        }
        match cut {
            Some(k) => {
                // A balanced `/* */` may be followed by more gap
                // comments; anything else ends the strip for the
                // brace check below.
                if matches!(&body[k].kind, TokKind::Punct('/'))
                    && !matches!(body.get(k + 1).map(|t| &t.kind), Some(TokKind::Punct('/')))
                {
                    match skip_inline_comment(&body[..end], k) {
                        Some(past) if past < end => {
                            end = past;
                            continue;
                        }
                        _ => {}
                    }
                }
                end = k;
                continue;
            }
            None => break,
        }
    }
    matches!(
        body[..end].last().map(|t| &t.kind),
        Some(TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        })
    ) && body[..end].last().is_some_and(|t| !is_template_brace(t))
}

/// True when a body opens with a brace group (guard-block position
/// or bare block).
fn starts_brace(body: &[Tok]) -> bool {
    matches!(
        body.first().map(|t| &t.kind),
        Some(TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        })
    )
}

/// Source lines spanned by one token (for the splitter's line
/// counter): newlines, `/* */` comment interiors, and nested group
/// contents. Everything else occupies its own line.
fn tok_newlines(tok: &Tok) -> usize {
    match &tok.kind {
        TokKind::Newline => 1,
        TokKind::Comment(text) => text.matches('\n').count(),
        TokKind::Group { inner, .. } => inner.iter().map(tok_newlines).sum(),
        _ => 0,
    }
}

/// Stamp an error with the innermost statement's position when it
/// has none yet (deeper frames stamp first, so outer frames never
/// overwrite real positions). Each component fills independently.
fn stamp_pos(err: TokenError, line: usize, col: usize) -> TokenError {
    TokenError {
        line: if err.line == 0 { line } else { err.line },
        col: if err.col == 0 { col } else { err.col },
        ..err
    }
}

/// Split top-level tokens into statements. Leading `[..]` groups attach
/// to the following statement as its guard region; `Newline`/`Semicolon`
/// end statements per [`boundary_ends_statement`]. Empty statements
/// (blank lines, stray `;`) drop, matching the blank/semicolon
/// grammar elements. Comment markers drop silently everywhere except
/// pending `ELSE` waits, which a comment line breaks exactly like the
/// grammar. Mid-line `//` runs and `#`/`/*` opens with an empty body
/// skip as comments (statement position, like the grammar's silent
/// elements); anywhere else they stay payload text for the arg engine.
fn split_statements(toks: &[Tok], base: usize) -> Result<Vec<Stmt>, TokenError> {
    let mut stmts = Vec::new();
    let mut guard = Vec::new();
    let mut body: Vec<Tok> = Vec::new();
    let mut stmt_idx = 0;
    // 1-based source line tracker: `base` is the line `toks[0]` starts
    // on (1 at top level, the enclosing statement's line inside
    // groups, where headers are single-line so the brace shares it).
    // Groups and block comments advance past their inner newlines;
    // every pushed statement records its body's start line for errors.
    let mut line = base;
    let mut start_line = base;
    let mut start_col = 0;
    // Bare `WITH_IO [..]` awaiting its `{...}` block (see
    // `is_bare_with_io`): the guard and body hold across any
    // separator until the brace arrives or the wait fails.
    // Pending holds carry their body's start line with them.
    let mut pending_io: Option<(Vec<Tok>, Vec<Tok>, usize, usize)> = None;
    // If-tailed statement awaiting an `ELSE` continuation across
    // newlines only (a `;` breaks the chain like the grammar).
    let mut pending_if: Option<(Vec<Tok>, Vec<Tok>, usize, usize)> = None;
    // Separator crossed between the guard region and the body start:
    // only observed for brace-headed bodies (`brace_detached`).
    let mut detached = false;
    // Flush a statement, resolving pending waits first. `via_newline`
    // records the separator kind: only newlines hold/merge `ELSE`
    // chains; `;` and EOF release them. `line` is the current tracker
    // for wait-failure errors; `start_line` is this body's start.
    let flush_or_hold = |stmts: &mut Vec<Stmt>,
                         guard: &mut Vec<Tok>,
                         body: &mut Vec<Tok>,
                         detached: &mut bool,
                         stmt_idx: &mut usize,
                         pending_io: &mut Option<(Vec<Tok>, Vec<Tok>, usize, usize)>,
                         pending_if: &mut Option<(Vec<Tok>, Vec<Tok>, usize, usize)>,
                         via_newline: bool,
                         start_line: usize,
                         start_col: usize,
                         line: usize|
     -> Result<(), TokenError> {
        if body.is_empty() {
            guard.clear();
            *detached = false;
            return Ok(());
        }
        // Pending `WITH_IO` wait takes precedence (the holds are
        // mutually exclusive: setting either returns first).
        if let Some((pending_guard, mut pending_body, pending_line, pending_col)) =
            pending_io.take()
        {
            // Only a lone guard-less `{...}` group satisfies the wait;
            // anything else (commands, guarded braces) fails like the
            // grammar's `must be followed by '{'`.
            let lone_brace = guard.is_empty()
                && body.len() == 1
                && matches!(
                    body.first().map(|t| &t.kind),
                    Some(TokKind::Group {
                        delim: GroupDelim::Brace,
                        ..
                    })
                );
            if !lone_brace {
                return Err(TokenError {
                    diagnostic: None,
                    hint: None,
                    stmt: *stmt_idx,
                    msg: format!("{KEYWORD_WITH_IO} block must be followed by '{{'"),
                    line: pending_line,
                    col: pending_col,
                    kind: None,
                });
            }
            pending_body.extend(std::mem::take(body));
            guard.clear();
            *detached = false;
            stmts.push(Stmt {
                guard: pending_guard,
                body: pending_body,
                brace_detached: false,
                line: pending_line,
                col: pending_col,
            });
            *stmt_idx += 1;
            return Ok(());
        }
        // Pending `ELSE` wait: merge guard-less `ELSE`-led statements.
        // The wait was set across a newline (only newlines hold), so
        // the separator kind of *this* flush is irrelevant — `;` and
        // EOF merge too; anything else releases the held IF.
        if let Some((held_guard, mut held_body, held_line, held_col)) = pending_if.take() {
            let else_start = guard.is_empty()
                && matches!(
                    body.first().map(|t| &t.kind),
                    Some(TokKind::Word(w)) if w == KEYWORD_ELSE
                );
            if !else_start {
                stmts.push(Stmt {
                    guard: held_guard,
                    body: held_body,
                    brace_detached: false,
                    line: held_line,
                    col: held_col,
                });
                *stmt_idx += 1;
            } else {
                // The merged chain may hold again for a further
                // `ELSE`, newlines only, like the grammar. A newline
                // marker joins the parts: `#` comments end at it
                // (their extent is unrecoverable post-merge), while
                // `//`/`/*` carry their own extents.
                held_body.push(Tok::fresh(TokKind::Newline, false));
                held_body.extend(std::mem::take(body));
                guard.clear();
                *detached = false;
                if via_newline && is_if_tail(&held_body) {
                    *pending_if = Some((held_guard, held_body, held_line, held_col));
                    return Ok(());
                }
                stmts.push(Stmt {
                    guard: held_guard,
                    body: held_body,
                    brace_detached: false,
                    line: held_line,
                    col: held_col,
                });
                *stmt_idx += 1;
                return Ok(());
            }
        }
        if is_bare_with_io(body) {
            if pending_io.is_some() {
                return Err(TokenError {
                    diagnostic: None,
                    hint: None,
                    stmt: *stmt_idx,
                    msg: format!("previous {KEYWORD_WITH_IO} block is still waiting for '{{'"),
                    line,
                    col: start_col,
                    kind: None,
                });
            }
            *pending_io = Some((
                std::mem::take(guard),
                std::mem::take(body),
                start_line,
                start_col,
            ));
            *detached = false;
            return Ok(());
        }
        // Ordinary statement: emit it, holding if-tailed bodies for
        // an `ELSE` continuation across newlines only.
        if via_newline && is_if_tail(body) {
            *pending_if = Some((
                std::mem::take(guard),
                std::mem::take(body),
                start_line,
                start_col,
            ));
            *detached = false;
            return Ok(());
        }
        let brace_detached = *detached && !guard.is_empty() && starts_brace(body);
        stmts.push(Stmt {
            guard: std::mem::take(guard),
            body: std::mem::take(body),
            brace_detached,
            line: start_line,
            col: start_col,
        });
        *detached = false;
        *stmt_idx += 1;
        Ok(())
    };
    // Release a pending `ELSE` wait by emitting the held IF as-is.
    // (Inlined at use sites: a closure would collide with
    // `flush_or_hold`'s borrow of the statement buffer.)
    let mut i = 0;
    // Open text-`/*` depth (line-start comments arrive as `Comment`
    // toks; `//` never spans separators): newlines and semicolons
    // inside never split, and `[` never guards (the closer, an
    // error, or downstream rules resolve everything, exactly like
    // the grammar).
    let mut comment_depth = 0usize;
    // True when `toks[i]` opens a text block comment (`/` plus a
    // joint `*`; `//` is line-comment territory, handled elsewhere).
    let block_open_at = |toks: &[Tok], i: usize| {
        matches!(toks.get(i).map(|t| &t.kind), Some(TokKind::Punct('/')))
            && matches!(
                toks.get(i + 1).map(|t| (&t.kind, t.joint)),
                Some((TokKind::Punct('*'), true))
            )
    };
    // True when `toks[i]` closes one (`*` plus a joint `/`).
    let block_close_at = |toks: &[Tok], i: usize| {
        matches!(toks.get(i).map(|t| &t.kind), Some(TokKind::Punct('*')))
            && matches!(
                toks.get(i + 1).map(|t| (&t.kind, t.joint)),
                Some((TokKind::Punct('/'), true))
            )
    };
    while i < toks.len() {
        let tok = &toks[i];
        // Statement-start `/*` (silent gap position): skip balanced,
        // failing unclosed like the grammar; mid-body opens only
        // deepen the tracker below and ride into args as payload.
        if body.is_empty() && comment_depth == 0 && block_open_at(toks, i) {
            match skip_inline_comment(toks, i) {
                Some(past) => {
                    // The skipped span may cross lines (`/*a\nb*/`).
                    line += toks[i..past].iter().map(tok_newlines).sum::<usize>();
                    i = past;
                    continue;
                }
                None => {
                    return Err(TokenError {
                        diagnostic: None,
                        hint: None,
                        stmt: stmt_idx,
                        msg: "unclosed block comment".to_string(),
                        line,
                        col: tok.col,
                        kind: None,
                    });
                }
            }
        }
        // Nesting transitions on text pairs (mid-body opens deepen;
        // closers pop when nested).
        if block_open_at(toks, i) && (comment_depth > 0 || !body.is_empty()) {
            comment_depth += 1;
        } else if block_close_at(toks, i) && comment_depth > 0 {
            comment_depth -= 1;
        }
        // Inside a block comment everything rides into the current
        // body (never splits, never guards, never releases waits,
        // never skips): gap positions swallow it downstream, arg
        // positions fail or math over it, exactly like the grammar.
        if comment_depth > 0 {
            if body.is_empty() {
                // Head-token coordinates are authoritative: the line
                // tracker lags content stripped before lexing (comments
                // vanish on the token path, leaving no newline behind).
                // Zero coordinates (synthetic streams) keep the tracker.
                if tok.line > 0 {
                    start_line = tok.line;
                } else {
                    start_line = line;
                }
                if tok.col > 0 {
                    start_col = tok.col;
                }
            }
            line += tok_newlines(tok);
            body.push(tok.clone());
            detached = false;
            i += 1;
            continue;
        }
        match &tok.kind {
            TokKind::Newline => {
                if body.is_empty() {
                    // A separator between the guard region and a
                    // following brace matters (see `brace_detached`).
                    detached = true;
                    line += 1;
                    i += 1;
                    continue;
                }
                // Multi-line generics: a newline inside an unclosed
                // `<...>` rides into the body, so `MAP<...>` shapes may
                // span lines. Anything else ends here as before.
                if type_continuation_rides(&body, toks.get(i + 1))
                    || expr_continuation_rides(&body, &toks[i + 1..])
                {
                    line += 1;
                    body.push(tok.clone());
                    detached = false;
                    i += 1;
                    continue;
                }
                match boundary_ends_statement(&body) {
                    Ok(true) => flush_or_hold(
                        &mut stmts,
                        &mut guard,
                        &mut body,
                        &mut detached,
                        &mut stmt_idx,
                        &mut pending_io,
                        &mut pending_if,
                        true,
                        start_line,
                        start_col,
                        line,
                    )?,
                    Ok(false) => {}
                    Err(msg) => {
                        return Err(TokenError {
                            diagnostic: None,
                            hint: None,
                            stmt: stmt_idx,
                            msg,
                            line: start_line,
                            col: start_col,
                            kind: None,
                        });
                    }
                }
                line += 1;
                i += 1;
            }
            TokKind::Semicolon => {
                if body.is_empty() {
                    // A `;` breaks `ELSE` chains (release the hold)
                    // but not `WITH_IO` waits (probed `;` merge).
                    if let Some((held_guard, held_body, held_line, held_col)) = pending_if.take() {
                        stmts.push(Stmt {
                            guard: held_guard,
                            body: held_body,
                            brace_detached: false,
                            line: held_line,
                            col: held_col,
                        });
                        stmt_idx += 1;
                    }
                    detached = true;
                    i += 1;
                    continue;
                }
                match boundary_ends_statement(&body) {
                    Ok(true) => flush_or_hold(
                        &mut stmts,
                        &mut guard,
                        &mut body,
                        &mut detached,
                        &mut stmt_idx,
                        &mut pending_io,
                        &mut pending_if,
                        false,
                        start_line,
                        start_col,
                        line,
                    )?,
                    Ok(false) => {}
                    Err(msg) => {
                        return Err(TokenError {
                            diagnostic: None,
                            hint: None,
                            stmt: stmt_idx,
                            msg,
                            line: start_line,
                            col: start_col,
                            kind: None,
                        });
                    }
                }
                i += 1;
            }
            // Lexer comment markers drop silently, but release a
            // pending `ELSE` wait (a comment line breaks the chain
            // like the grammar); `WITH_IO` waits survive comments.
            TokKind::Comment(text) => {
                if let Some((held_guard, held_body, held_line, held_col)) = pending_if.take() {
                    stmts.push(Stmt {
                        guard: held_guard,
                        body: held_body,
                        brace_detached: false,
                        line: held_line,
                        col: held_col,
                    });
                    stmt_idx += 1;
                }
                // A joint marker (`a//b`) is payload, not trivia: it
                // rides into the body so arg assembly glues it
                // literally, exactly like the grammar. Gapped and
                // line-start markers drop.
                if tok.joint && !body.is_empty() {
                    line += text.matches('\n').count();
                    body.push(tok.clone());
                    detached = false;
                    i += 1;
                    continue;
                }
                // Block markers may span lines (`/*a\nb*/`).
                line += text.matches('\n').count();
                i += 1;
            }
            // A `//` run with an empty body (mid-line, e.g. after
            // `;`) is a comment to the line end; with a non-empty
            // body the slash-run rule owns it as payload text.
            TokKind::Punct('/') if body.is_empty() && is_comment_open(toks, i) => {
                if matches!(toks.get(i + 1).map(|t| &t.kind), Some(TokKind::Punct('/'))) {
                    while i < toks.len() && !matches!(&toks[i].kind, TokKind::Newline) {
                        i += 1;
                    }
                } else {
                    match skip_inline_comment(toks, i) {
                        Some(past) => i = past,
                        None => {
                            return Err(TokenError {
                                diagnostic: None,
                                hint: None,
                                stmt: stmt_idx,
                                msg: "unclosed block comment".to_string(),
                                line,
                                col: tok.col,
                                kind: None,
                            });
                        }
                    }
                }
            }
            // `#` with an empty body (e.g. after `;`) is a comment
            // to the line end; mid-body it stays arg text.
            TokKind::Punct('#') if body.is_empty() => {
                while i < toks.len() && !matches!(&toks[i].kind, TokKind::Newline) {
                    i += 1;
                }
            }
            TokKind::Group { delim, .. } if body.is_empty() && *delim == GroupDelim::Bracket => {
                // Guard groups may span lines; the body starts after.
                line += tok_newlines(tok);
                guard.push(tok.clone());
                detached = false;
                i += 1;
            }
            _ => {
                if body.is_empty() {
                    // Head-token coordinates are authoritative (see
                    // above); the tracker is the fallback.
                    if tok.line > 0 {
                        start_line = tok.line;
                    } else {
                        start_line = line;
                    }
                    if tok.col > 0 {
                        start_col = tok.col;
                    }
                }
                line += tok_newlines(tok);
                body.push(tok.clone());
                i += 1;
            }
        }
    }
    if !body.is_empty() {
        match boundary_ends_statement(&body) {
            Ok(_) => flush_or_hold(
                &mut stmts,
                &mut guard,
                &mut body,
                &mut detached,
                &mut stmt_idx,
                &mut pending_io,
                &mut pending_if,
                false,
                start_line,
                start_col,
                line,
            )?,
            Err(msg) => {
                return Err(TokenError {
                    diagnostic: None,
                    hint: None,
                    stmt: stmt_idx,
                    msg,
                    line: start_line,
                    col: start_col,
                    kind: None,
                });
            }
        }
    } else if !guard.is_empty() {
        // Trailing guards with no following command error (probed: a
        // lone `[env:X]` is an error), never drop silently.
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt: stmt_idx,
            msg: "guard declared without a following command".to_string(),
            line,
            col: 0,
            kind: None,
        });
    }
    // Release a trailing `ELSE` wait; a trailing `WITH_IO` wait fails.
    if let Some((held_guard, held_body, held_line, held_col)) = pending_if.take() {
        stmts.push(Stmt {
            guard: held_guard,
            body: held_body,
            brace_detached: false,
            line: held_line,
            col: held_col,
        });
    }
    if let Some((_, _, pending_line, pending_col)) = pending_io.take() {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt: stmt_idx,
            msg: format!("{KEYWORD_WITH_IO} block must be followed by '{{'"),
            line: pending_line,
            col: pending_col,
            kind: None,
        });
    }
    Ok(stmts)
}

/// Splice in-body bracket/paren groups to flat raw text: arg-position
/// brackets read as ordinary characters split purely on whitespace
/// (`ECHO [a, b]` is args `"[a,"` + `"b]"`), so the parser expands
/// each group to open-punct + inner + close-punct and lets the normal
/// gap-split/render reproduce the bytes exactly (probed parity).
/// Recursion handles nesting; edge joints ride along untouched. Brace
/// groups stay put (blocks, never args). Newlines/semicolons spliced
/// from multi-line groups fail loudly in assembly.
fn splice_arg_groups(body: &[Tok], stmt: usize) -> Result<Vec<Tok>, TokenError> {
    let _ = stmt;
    let mut out = Vec::new();
    for tok in body.iter() {
        match &tok.kind {
            TokKind::Group {
                delim: GroupDelim::Brace,
                ..
            } => out.push(tok.clone()),
            // Call parens stay structural: exploding them to puncts
            // would strand full-region calls (`MAKE()` in arg position)
            // as raw text, disagreeing with assignment values and
            // RUN-exec items, which both parse calls. Brackets keep
            // the raw-text splicing below (whitespace splits inside
            // them, strings de-quote to words).
            TokKind::Group {
                delim: GroupDelim::Paren,
                ..
            } => out.push(tok.clone()),
            TokKind::Group {
                delim: GroupDelim::Bracket,
                inner,
                close_joint,
                ..
            } => {
                out.push(Tok::fresh(TokKind::Punct('['), tok.joint));
                // Inside brackets raw-text rules apply: quotes are
                // characters, blocks never dedent, and whitespace splits
                // runs (`['a b']` is args `"['a"` + `"b']"`). Convert
                // spliced strings back to word text (splitting it like
                // raw text); top-level strings stay structural.
                for t in splice_arg_groups(inner, stmt)? {
                    match &t.kind {
                        TokKind::Str { text, quote } => {
                            out.extend(split_word_text(&format!("{quote}{text}{quote}"), t.joint));
                        }
                        TokKind::BlockStr(full) => {
                            out.extend(split_word_text(full, t.joint));
                        }
                        _ => out.push(t),
                    }
                }
                out.push(Tok::fresh(TokKind::Punct(']'), *close_joint));
            }
            _ => out.push(tok.clone()),
        }
    }
    Ok(out)
}

/// Split re-quoted raw text on whitespace runs. The first piece keeps the source joint flag; the rest break
/// (whitespace separates args). Multi-space gaps normalize to one
/// (documented edge, same class as group rendering).
fn split_word_text(text: &str, joint: bool) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut first = true;
    for piece in text.split_whitespace() {
        out.push(Tok::fresh(
            TokKind::Word(piece.to_string()),
            if first { joint } else { false },
        ));
        first = false;
    }
    if out.is_empty() {
        out.push(Tok::fresh(TokKind::Word(text.to_string()), joint));
    }
    out
}

/// Assignment key charset, minus the `=` the
/// classifier handles separately. Words are pre-filtered by the same
/// set; `$`, quotes, and groups never start a key.
fn is_assign_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':')
}

/// A `--`-led run at an argument start: the flag reservation behind
/// `match_assign_key`'s `--` exclusion. Assignment value spans end
/// where such a run begins, so `K=v --k2=v2` tokenizes the flag-like
/// tail as its own positional instead of gluing it into `v`
/// (which made `EXPAND 0=a --=0` parse as one override).
/// Quoted text never counts: `"--x"` is literal data, not a flag.
/// Character-level inspection across the joint run, so mixed
/// `Word`/`Punct` splits can never disagree with `match_assign_key`.
fn starts_double_dash_run(toks: &[Tok], pos: usize) -> bool {
    let Some(t) = toks.get(pos) else {
        return false;
    };
    if t.joint {
        return false;
    }
    let first_rest = match &t.kind {
        TokKind::Word(w) => match w.strip_prefix('-') {
            Some(rest) => rest,
            None => return false,
        },
        TokKind::Punct('-') => "",
        _ => return false,
    };
    if first_rest.starts_with('-') {
        return true;
    }
    if !first_rest.is_empty() {
        return false;
    }
    match toks.get(pos + 1) {
        Some(next) if next.joint => match &next.kind {
            TokKind::Punct('-') => true,
            TokKind::Word(w) => w.starts_with('-'),
            _ => false,
        },
        _ => false,
    }
}
/// Match an assignment key run at an argument start: joint
/// word/punct run in the key charset, non-empty, not `--`-led
/// (flags keep their literal reading). Returns the key and end index.
fn match_assign_key(toks: &[Tok], pos: usize) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut p = pos;
    loop {
        let t = toks.get(p)?;
        if !out.is_empty() && !t.joint {
            break;
        }
        match &t.kind {
            TokKind::Word(w) => out.push_str(w),
            TokKind::Punct(c) if is_assign_key_char(*c) => out.push(*c),
            _ => break,
        }
        p += 1;
    }
    if out.is_empty() || out.starts_with("--") {
        return None;
    }
    if !out
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':'))
    {
        return None;
    }
    Some((out, p))
}

/// Assignment boundary ahead (for value scanning): an argument start
/// holding `KEY=` (key run plus `=` at any gap).
/// Groups and strings are opaque: a `=` inside them never counts.
fn at_assign_boundary(toks: &[Tok], pos: usize) -> bool {
    match match_assign_key(toks, pos) {
        Some((_, end)) => matches!(toks.get(end).map(|t| &t.kind), Some(TokKind::Punct('='))),
        None => false,
    }
}

/// Line breaks nested in a raw paren run fail like flat ones did
/// before parens stayed structural: splicing used to surface every
/// `;`/newline to `render_raw_text`'s reject arm. Brace contents are
/// skipped (templates and blocks render whole, then and now);
/// brackets nested in parens were spliced before, so their breaks
/// fail here too. Single owner for the rule; both raw fallbacks
/// (positional args, assignment values) ride `render_raw_text`.
fn reject_paren_line_breaks(inner: &[Tok], stmt: usize) -> Result<(), TokenError> {
    for tok in inner {
        match &tok.kind {
            TokKind::Newline | TokKind::Semicolon => {
                return Err(TokenError {
                    diagnostic: None,
                    hint: None,
                    stmt,
                    msg: "unexpected line break in argument".to_string(),
                    line: tok.line,
                    col: tok.col,
                    kind: None,
                });
            }
            TokKind::Group {
                delim: GroupDelim::Brace,
                ..
            } => {}
            TokKind::Group { inner, .. } => reject_paren_line_breaks(inner, stmt)?,
            _ => {}
        }
    }
    Ok(())
}

/// Raw-text render of one gap-run (or value span): words/puncts
/// literally (`$`+word literally, `$` elsewhere errors), strings by
/// their inner bytes, blocks lowered, groups spliced. Gaps collapse
/// to one space like `collapse_ws`; newlines/semicolons fail (the
/// grammar's raw span excludes them).
fn render_raw_text(toks: &[Tok], stmt: usize) -> Result<String, TokenError> {
    let mut out = String::new();
    let mut i = 0;
    while i < toks.len() {
        let tok = &toks[i];
        if !tok.joint && !out.is_empty() {
            out.push(' ');
        }
        match &tok.kind {
            TokKind::Word(w) => out.push_str(w),
            TokKind::Punct(c) => {
                if *c == VAR_SIGIL_CHAR {
                    // Lone-`$` runs never reach here (expression
                    // extension claims them first and fails loudly).
                    // Elsewhere `$` renders literally (probed `a$(x)`
                    // reads raw) except before a brace group, where
                    // the grammar strands it (probed `K=${x}` fails).
                    let next = toks.get(i + 1);
                    let brace_next = next.is_some_and(|t| {
                        matches!(
                            &t.kind,
                            TokKind::Group {
                                delim: GroupDelim::Brace,
                                ..
                            }
                        )
                    });
                    if brace_next {
                        return Err(TokenError {
                            diagnostic: None,
                            hint: None,
                            stmt,
                            msg: "unexpected `$` in argument".to_string(),
                            line: 0,
                            col: 0,
                            kind: None,
                        });
                    }
                    out.push(VAR_SIGIL_CHAR);
                } else {
                    out.push(*c);
                }
            }
            // Standalone quotes strip (the caller handles single-tok
            // runs); glued quotes keep their marks, like the grammar's
            // mixed fragments (`>"a"` stays quoted, `"a"` strips).
            TokKind::Str { text: s, quote } => {
                let glued = tok.joint || toks.get(i + 1).is_some_and(|t| t.joint);
                if toks.len() > 1 && glued {
                    out.push(*quote);
                    out.push_str(s);
                    out.push(*quote);
                } else {
                    out.push_str(s);
                }
            }
            // Comments reproduce verbatim (templates keep comment
            // text like the atomic grammar span); gaps collapse
            // around them like other fragments per the documented
            // single-space normalization.
            TokKind::Comment(text) => out.push_str(text),
            TokKind::BlockStr(full) => {
                // Glued blocks keep their delimiters, like quotes.
                let glued = tok.joint || toks.get(i + 1).is_some_and(|t| t.joint);
                if toks.len() > 1 && glued {
                    out.push_str(full);
                } else {
                    out.push_str(&crate::command::lower_block_string(full));
                }
            }
            TokKind::Group {
                delim: GroupDelim::Brace,
                inner,
                open_joint,
                close_joint,
                ..
            } => out.push_str(&render_brace_run_text(inner, *open_joint, *close_joint)),
            TokKind::Group {
                delim: GroupDelim::Bracket,
                inner,
                open_joint,
                close_joint,
                ..
            } => out.push_str(&render_group('[', ']', inner, *open_joint, *close_joint)),
            TokKind::Group {
                delim: GroupDelim::Paren,
                inner,
                open_joint,
                close_joint,
                ..
            } => {
                // Parens stayed structural (call shapes need them), so
                // surface the breaks splicing used to expose: a `;` or
                // newline anywhere inside fails exactly like a flat one
                // did. Brace contents keep the verbatim whole-render
                // below; brackets nested in parens were spliced before,
                // so their breaks fail here too.
                reject_paren_line_breaks(inner, stmt)?;
                out.push_str(&render_group('(', ')', inner, *open_joint, *close_joint))
            }
            TokKind::Newline | TokKind::Semicolon => {
                return Err(TokenError {
                    diagnostic: None,
                    hint: None,
                    stmt,
                    msg: "unexpected line break in argument".to_string(),
                    line: 0,
                    col: 0,
                    kind: None,
                });
            }
        }
        i += 1;
    }
    Ok(out)
}

/// Build an assignment value `Arg` over a region that runs to the next
/// boundary or end. Single quoted/block strings keep `quoted=true`; a
/// region that is exactly one lone `$var`/keypath/`env:`/call shape
/// stays typed (calls resolve through the shared resolver, matching
/// `assign_expr`); everything else renders raw. A quoted unit followed
/// by joint content errors (probed: `K="a"b` fails), like the grammar.
/// Lone-shape failures stash into `deferred` and render raw: the
/// command's own lowering error (if any) takes precedence, and the
/// stashed call error surfaces only when lowering succeeds.
fn build_value_arg(
    region: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
    lone_ok: bool,
    strict_squote: bool,
    deferred: &mut Option<TokenError>,
) -> Result<Arg, TokenError> {
    if region.is_empty() {
        return Ok(Arg::String(String::new(), false));
    }
    if region.len() == 1 {
        match &region[0].kind {
            TokKind::Str { text: s, .. } => return Ok(Arg::String(s.clone(), true)),
            TokKind::BlockStr(full) => {
                return Ok(Arg::String(crate::command::lower_block_string(full), true));
            }
            _ => {}
        }
    }
    if region.len() > 1
        && matches!(&region[0].kind, TokKind::Str { .. } | TokKind::BlockStr(_))
        && region[1].joint
    {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: "unexpected text after quoted value".to_string(),
            line: 0,
            col: 0,
            kind: None,
        });
    }
    // Single-quoted values mid-line (`K='a b'`): the string lexer only
    // opens `'` gapped, so these arrive as fragments; the grammar's
    // `quoted_string` admits them anywhere. Reassemble a region that
    // opens with `'` and closes at its end, stripping exactly like a
    // structural string (escapes intact for runtime, like `Str`).
    if matches!(&region[0].kind, TokKind::Punct('\'')) {
        if let Some(text) = try_squote_value(region) {
            return Ok(Arg::String(text, true));
        }
        if strict_squote {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                msg: "malformed single-quoted value".to_string(),
                line: region[0].line,
                col: region[0].col,
                kind: None,
            });
        }
    }
    // Lone typed values apply only at a true end/boundary, never
    // past a comment (the grammar's `!assign_expr_cont` guard).
    // Failures stash (see above) so command syntax owns precedence.
    if lone_ok {
        match try_lone_value_expr(region, stmt, ctx) {
            Ok(Some(expr)) => return Ok(expr),
            Ok(None) => {}
            Err(err) => {
                deferred.get_or_insert(err);
            }
        }
    }
    Ok(Arg::String(render_raw_text(region, stmt)?, false))
}

/// Closing-quote index for a joint single-quoted fragment span
/// opening at `open`: first unescaped `'` past the opener. A
/// backslash token skips the next token only when that token is
/// adjacent (`joint`) and not a comment, so whitespace before a
/// closing quote ends the escape. Single owner for the escape rule
/// shared by value assembly and span scanning.
fn group_has_unescaped_squote(toks: &[Tok]) -> bool {
    let mut i = 0;
    while i < toks.len() {
        match &toks[i].kind {
            TokKind::Punct('\\')
                if toks
                    .get(i + 1)
                    .is_some_and(|n| n.joint && !matches!(n.kind, TokKind::Comment(_))) =>
            {
                i += 2;
            }
            TokKind::Punct('\'') | TokKind::Str { quote: '\'', .. } => return true,
            TokKind::Group { inner, .. } if group_has_unescaped_squote(inner) => return true,
            _ => i += 1,
        }
    }
    false
}

fn squote_close_index(toks: &[Tok], open: usize) -> Option<usize> {
    if !matches!(toks.get(open).map(|t| &t.kind), Some(TokKind::Punct('\''))) {
        return None;
    }
    let mut i = open + 1;
    while i < toks.len() {
        match &toks[i].kind {
            TokKind::Comment(_) | TokKind::Str { quote: '\'', .. } => return None,
            TokKind::Punct('\\')
                if toks
                    .get(i + 1)
                    .is_some_and(|n| n.joint && !matches!(n.kind, TokKind::Comment(_))) =>
            {
                i += 2;
            }
            TokKind::Group { inner, .. } if group_has_unescaped_squote(inner) => return None,
            TokKind::Punct('\'') => return Some(i),
            _ => i += 1,
        }
    }
    None
}

/// Reassemble a single-quoted assignment value (`K='a b'`) from its
/// lexer fragments: the opener must close at the region end (a
/// trailing fragment falls back to raw text, which fails downstream
/// like the grammar). Inner gaps join with one space and nested
/// double quotes re-quote (the atomic span keeps them); `\'` escapes
/// pass through intact for runtime, like structural strings. Brace
/// groups render as literal template text (single quotes suppress
/// interpolation, so `K='{{ $x }}'` keeps its bytes verbatim);
/// bracket/paren groups splice back byte-identically. `None`
/// on shape miss.
fn try_squote_value(region: &[Tok]) -> Option<String> {
    // Closing `'`: first unescaped quote past the opener.
    if squote_close_index(region, 0) != Some(region.len() - 1) {
        return None;
    }
    let mut out = String::new();
    for tok in &region[1..region.len() - 1] {
        if !tok.joint && !out.is_empty() {
            out.push(' ');
        }
        match &tok.kind {
            TokKind::Word(w) => out.push_str(w),
            TokKind::Punct(c) => out.push(*c),
            TokKind::Semicolon => out.push(';'),
            // Nested double quotes keep their marks (the atomic span
            // never strips them); triple quotes pass through whole.
            TokKind::Str { text, quote: '"' } => {
                out.push('"');
                out.push_str(text);
                out.push('"');
            }
            TokKind::BlockStr(full) => out.push_str(full),
            TokKind::Group {
                delim: GroupDelim::Brace,
                inner,
                open_joint,
                close_joint,
                ..
            } => out.push_str(&render_brace_run_text(inner, *open_joint, *close_joint)),
            TokKind::Group {
                delim,
                inner,
                open_joint,
                close_joint,
                ..
            } => {
                let (open, close) = match delim {
                    GroupDelim::Bracket => ('[', ']'),
                    GroupDelim::Paren => ('(', ')'),
                    GroupDelim::Brace => unreachable!(),
                };
                out.push_str(&render_group(open, close, inner, *open_joint, *close_joint));
            }
            // Newlines never occur in value regions (the splitter
            // owns them); anything else breaks the shape.
            _ => return None,
        }
    }
    Some(out)
}

/// Lone assignable shapes (`assign_expr` without continuation): `$var`,
/// key paths, `env:KEY`, `$`-sigiled `CONST` reads (`$NAME`,
/// `$ALIAS::NAME`), and full-region calls
/// (resolved). Anything longer renders raw; the caller decides
/// strictness.
fn try_lone_value_expr(
    region: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<Arg>, TokenError> {
    // `$` shapes: exactly Punct+Word or dotted runs, all joint past
    // the first (the region starts at an argument start by construction).
    if matches!(
        region.first().map(|t| &t.kind),
        Some(TokKind::Punct(VAR_SIGIL_CHAR))
    ) {
        let mut cur = Cursor::expr(region, stmt);
        cur.pos += 1;
        let base = match cur.next() {
            Some(t) if t.joint && matches!(&t.kind, TokKind::Word(w) if is_ident_word(w)) => {
                match &t.kind {
                    TokKind::Word(w) => w.clone(),
                    _ => unreachable!(),
                }
            }
            _ => return Ok(None),
        };
        // Qualified immutable read (`$ALIAS::NAME[.key]`): key paths
        // traverse the resolved CONST exactly like `$base.key`. Any
        // trailing text after the full path fails closed: there is no
        // grammar where trailing tokens fall back to word parsing.
        if let Some(name) = match_joint_qualified(cur.toks, cur.pos) {
            cur.pos += 3;
            let root = sigil_qualified(&base, &name);
            let keys = parse_joint_key_segments(&mut cur, &root)?;
            if cur.pos != region.len() {
                let mut display = root;
                for key in &keys {
                    display.push(KEY_PATH_SEPARATOR_CHAR);
                    display.push_str(key);
                }
                return Err(cur.err(format!("unexpected text after {display}")));
            }
            return Ok(Some(Arg::Expr(Expr::ConstRef {
                alias: base,
                name,
                keys,
            })));
        }
        let root = sigil_var(&base);
        let keys = parse_joint_key_segments(&mut cur, &root)?;
        if cur.pos != region.len() {
            return Ok(None);
        }
        return Ok(Some(Arg::Expr(if keys.is_empty() {
            Expr::Var { name: base }
        } else {
            Expr::KeyPath { base, keys }
        })));
    }
    // `env:KEY` read, gapless and exact.
    if region.len() == 3
        && matches!(&region[0].kind, TokKind::Word(w) if w == "env")
        && matches!(&region[1].kind, TokKind::Punct(':'))
        && region[1].joint
        && let TokKind::Word(k) = &region[2].kind
        && is_env_key(k)
        && region[2].joint
    {
        return Ok(Some(Arg::Expr(Expr::Env(k.clone()))));
    }
    // Full-region call: resolve and keep typed (canonical rendering
    // happens per command: verbatim for ENV/EXPAND, `K=`-joined text
    // elsewhere, all from the same `Arg::Expr`). Single owner for the
    // call tail; positional args share it (see `build_arg_tokens`).
    if let Some(arg) = try_lone_call_expr(region, stmt, ctx)? {
        return Ok(Some(arg));
    }
    Ok(None)
}

/// Full-region call shape (`NAME(...)`, `MOD::NAME(...)`) over one
/// argument run: parse args through the shared call owner and resolve
/// through the shared resolver, so assignment values, RUN-exec items,
/// and generic positional args can never disagree on what a call is.
/// `None` on shape miss (caller renders raw); errors propagate, so a
/// misspelled callee fails loud instead of going literal.
fn try_lone_call_expr(
    region: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<Arg>, TokenError> {
    if let Some((name, paren)) = call_shape_at(region, 0, false)
        && paren + 1 == region.len()
        && let TokKind::Group { inner, .. } = &region[paren].kind
    {
        let inner = inner.clone();
        let args = parse_call_args(&inner, stmt, ctx)?;
        if name == KEYWORD_INSPECT {
            let [arg] = args.as_slice() else {
                return Err(TokenError {
                    diagnostic: None,
                    hint: None,
                    stmt,
                    msg: format!(
                        "{KEYWORD_INSPECT} requires exactly one argument: {KEYWORD_INSPECT}($var)"
                    ),
                    line: 0,
                    col: 0,
                    kind: None,
                });
            };
            if let Expr::Var { name } = arg {
                return Ok(Some(Arg::Expr(Expr::Inspect { name: name.clone() })));
            }
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                msg: format!("{KEYWORD_INSPECT} requires a $variable argument, found {arg:?}"),
                line: 0,
                col: 0,
                kind: None,
            });
        }
        let qualified = resolve_name(ctx, stmt, &name)?;
        return Ok(Some(Arg::Expr(Expr::Call {
            name: qualified,
            args,
        })));
    }
    Ok(None)
}

/// Expression extension for `$`/`env:`-led argument starts: parse a
/// full expression (operators reach across gaps exactly like the
/// grammar's inner `gap`s). Ending at a gap/end yields a typed single
/// group; ending mid-run falls back to raw text of the run (`$x=K`);
/// parse failure is fatal (every fragment alternative failed).
/// Returns the arg and tokens consumed.
fn try_expr_arg(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(Arg, usize)>, TokenError> {
    let extend = matches!(
        toks.get(pos).map(|t| &t.kind),
        Some(TokKind::Punct(VAR_SIGIL_CHAR))
    ) || matches!(toks.get(pos).map(|t| &t.kind), Some(TokKind::Word(w)) if w == "env");
    if !extend {
        return Ok(None);
    }
    // A bare `env` head only extends into a real `env:KEY` read (joint
    // `:`); dotted bare words (`env.txt`) stay raw strings like the
    // grammar's `unquoted_arg`, which precedes `expr`.
    if matches!(toks.get(pos).map(|t| &t.kind), Some(TokKind::Word(w)) if w == "env")
        && !matches!(
            (
                toks.get(pos + 1).map(|t| &t.kind),
                toks.get(pos + 1).map(|t| t.joint)
            ),
            (Some(TokKind::Punct(':')), Some(true))
        )
    {
        return Ok(None);
    }
    let mut cur = Cursor::expr(&toks[pos..], stmt);
    let expr = parse_expr_or(&mut cur, ctx)?;
    let end = pos + cur.pos;
    // Mid-run stop (joint follower): the whole run renders raw
    // (`$x=K`, `$a$b`); the run always ends the fallback span here
    // because extension starts groups.
    if toks.get(end).is_some_and(|t| t.joint) {
        let mut run_end = end;
        while toks.get(run_end).is_some_and(|t| t.joint) {
            run_end += 1;
        }
        let text = render_raw_text(&toks[pos..run_end], stmt)?;
        return Ok(Some((Arg::String(text, false), run_end - pos)));
    }
    Ok(Some((Arg::Expr(expr), end - pos)))
}

/// Render a brace group inside raw text (`{{..}}` templates and
/// mid-run `{..}` shapes): verbatim bytes, single-space-normalized
/// gaps. Run-start non-template braces never reach here (they parse
/// as maps/blocks in `build_arg_tokens`).
fn render_brace_run_text(inner: &[Tok], open_joint: bool, close_joint: bool) -> String {
    render_group('{', '}', inner, open_joint, close_joint)
}

/// Inner bytes of a fully-quoted word (`"hi"`, `'a'`): the re-quoted
/// standalone strings spliced from groups strip exactly like
/// structural ones. Triple-quote pieces never qualify (block lowering
/// owns them); glued quotes (`['a`) never reach here as sole runs.
fn quoted_word_inner(w: &str) -> Option<String> {
    if w.len() >= 2 && !w.starts_with("\"\"\"") {
        let q = w.as_bytes()[0] as char;
        if (q == '"' || q == '\'') && w.ends_with(q) {
            return Some(w[1..w.len() - 1].to_string());
        }
    }
    None
}

/// Build instruction tokens over generic args, mirroring
/// `assignment | argument` order at every argument start: assignments
/// merge across gaps to the next boundary, `$`/`env:`-led runs extend
/// as expressions, brace-led runs try templates then maps/blocks, and
/// everything else renders raw. Single quoted strings keep their flag.
/// `expand_double_dash` reconstitutes `--k=v` runs as assignments so
/// `EXPAND` keeps the RHS literal flag; every other command leaves
/// them positional so flags keep their literal reading. `strict_squote`
/// makes malformed single-quoted assignment segments (`ENV`, `EXPAND`)
/// fail closed instead of rendering raw quote text.
fn build_arg_tokens(
    toks: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
    expand_double_dash: bool,
    strict_squote: bool,
) -> Result<(Vec<InsToken>, Option<TokenError>), TokenError> {
    // Splice bracket groups first: they read as ordinary
    // characters (whitespace splits inside them), with strings
    // re-quoted back to word text. Paren groups stay structural (see
    // `splice_arg_groups`); brace groups stay structural
    // (templates render whole; blocks parse as expressions).
    let flat = splice_arg_groups(toks, stmt)?;
    let mut deferred: Option<TokenError> = None;
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < flat.len() {
        // 1. Assignment: key run plus `=` at any gap.
        if let Some((key, key_end)) = match_assign_key(&flat, pos)
            && let Some(tok) = flat.get(key_end)
            && matches!(&tok.kind, TokKind::Punct('='))
        {
            // Value runs to the next boundary, but raw text also
            // stops at `//` / `/*` (raw-text rule):
            // a line comment swallows the rest silently, a block
            // comment must be followed by nothing or a boundary
            // (anything else strands text and fails the line, like
            // the grammar). Lone typed values (`$x`, calls) apply
            // only at a true end/boundary, never past a comment
            // (the grammar's `!assign_expr_cont` guard).
            let mut vend = key_end + 1;
            let mut lone_ok = true;
            let mut failed: Option<String> = None;
            'scan: while vend < flat.len() {
                // A segment-opening `'` is one atomic span: jump to
                // its closing quote so gaps and assignment-looking
                // text inside it never read as boundaries (the
                // `--` branch below shares the rule). Mid-word
                // apostrophes (`don't`) stay literal payload. Under
                // strict commands an unclosed quote or a joint tail
                // (`'a'_'b'`) fails closed instead of rendering raw.
                if strict_squote
                    && (vend == key_end + 1 || !flat[vend].joint)
                    && matches!(&flat[vend].kind, TokKind::Str { quote: '\'', .. })
                    && flat
                        .get(vend + 1)
                        .is_some_and(|next| next.joint && !matches!(next.kind, TokKind::Comment(_)))
                    && failed.is_none()
                {
                    failed = Some("malformed single-quoted value".to_string());
                }
                if (vend == key_end + 1 || !flat[vend].joint)
                    && matches!(&flat[vend].kind, TokKind::Punct('\''))
                {
                    match squote_close_index(&flat, vend) {
                        Some(close) => {
                            let has_joint_tail = close + 1 < flat.len()
                                && flat[close + 1].joint
                                && !matches!(&flat[close + 1].kind, TokKind::Comment(_));
                            if has_joint_tail {
                                if strict_squote && failed.is_none() {
                                    failed = Some("malformed single-quoted value".to_string());
                                }
                            } else {
                                vend = close + 1;
                                continue;
                            }
                        }
                        None => {
                            if strict_squote && failed.is_none() {
                                failed = Some("malformed single-quoted value".to_string());
                            }
                        }
                    }
                }
                if !flat[vend].joint && at_assign_boundary(&flat, vend) {
                    break;
                }
                // A `--`-led run ends the value span: it tokenizes as
                // its own positional (flag or `--k=v` override) instead
                // of gluing into the value. `match_assign_key` already
                // refuses `--` keys, so without this the tail would
                // silently merge and reparse differently.
                if starts_double_dash_run(&flat, vend) {
                    break;
                }
                // Lexer comment markers end the raw span like `//`
                // (they run to end of line by construction).
                if matches!(&flat[vend].kind, TokKind::Comment(_)) {
                    lone_ok = false;
                    vend = flat.len();
                    break;
                }
                if matches!(&flat[vend].kind, TokKind::Punct('/')) && is_comment_open(&flat, vend) {
                    // Comments end the raw span: line comments eat
                    // the rest silently, block comments must be
                    // followed by nothing, a boundary, or more
                    // comments (stranded text fails the line, like
                    // the grammar).
                    lone_ok = false;
                    loop {
                        if vend >= flat.len()
                            || (!flat[vend].joint && at_assign_boundary(&flat, vend))
                        {
                            break 'scan;
                        }
                        if !matches!(&flat[vend].kind, TokKind::Punct('/'))
                            || !is_comment_open(&flat, vend)
                        {
                            failed = Some("unexpected text after assignment value".to_string());
                            break 'scan;
                        }
                        if matches!(
                            flat.get(vend + 1).map(|t| &t.kind),
                            Some(TokKind::Punct('/'))
                        ) {
                            vend = flat.len();
                            break 'scan;
                        }
                        match skip_inline_comment(&flat, vend) {
                            None => {
                                failed = Some("unclosed block comment".to_string());
                                break 'scan;
                            }
                            Some(past) => vend = past,
                        }
                    }
                }
                vend += 1;
            }
            if let Some(msg) = failed {
                return Err(TokenError {
                    diagnostic: None,
                    hint: None,
                    stmt,
                    msg,
                    line: 0,
                    col: 0,
                    kind: None,
                });
            }
            let value = build_value_arg(
                &flat[key_end + 1..vend],
                stmt,
                ctx,
                lone_ok,
                strict_squote,
                &mut deferred,
            )?;
            out.push(InsToken::Assign(key, value));
            pos = vend;
            continue;
        }
        // 2. Brace-led run: template text, else map/block expression.
        if matches!(
            flat.get(pos).map(|t| &t.kind),
            Some(TokKind::Group {
                delim: GroupDelim::Brace,
                ..
            })
        ) {
            let mut run_end = pos + 1;
            while flat.get(run_end).is_some_and(|t| t.joint) {
                run_end += 1;
            }
            let run = &flat[pos..run_end];
            let is_template = is_template_brace(&run[0]);
            if is_template {
                out.push(InsToken::Pos(Arg::String(
                    render_raw_text(run, stmt)?,
                    false,
                )));
            } else {
                let inner = match &run[0].kind {
                    TokKind::Group { inner, .. } => inner.clone(),
                    _ => unreachable!(),
                };
                // Map success alone stays typed; map success with a
                // joint tail renders raw (`{k:1}x`, like the grammar's
                // mixed fragments); map failure defers/errors exactly
                // like the expression path.
                match parse_map_or_block(&inner, stmt, ctx) {
                    Ok(expr) if run.len() == 1 => {
                        out.push(InsToken::Pos(Arg::Expr(expr)));
                    }
                    Ok(_) => out.push(InsToken::Pos(Arg::String(
                        render_raw_text(run, stmt)?,
                        false,
                    ))),
                    Err(e) => return Err(e),
                }
            }
            pos = run_end;
            continue;
        }
        // 3. `$`/`env:`-led expression extension.
        if let Some((arg, used)) = try_expr_arg(&flat, pos, stmt, ctx)? {
            // A lone expression group stays typed; the fallback
            // already rendered text above.
            out.push(InsToken::Pos(arg));
            pos += used;
            continue;
        }
        // 4. Raw text run to the next gap.
        let mut run_end = pos + 1;
        while flat.get(run_end).is_some_and(|t| t.joint) {
            run_end += 1;
        }
        let run = &flat[pos..run_end];
        // `--`-led `k=v` runs tokenize as assignments, preserving the
        // RHS quote/literal rules: `match_assign_key` rejects `--`
        // keys, so without this they collapse to single positionals
        // and `EXPAND`'s `=`-split drops the literal flag (`--='0'`
        // reparses as unquoted). The span still ends at the first
        // gap, so `COPY --from='builder' src dst` never consumes
        // `src dst`. Scoped to `EXPAND`: every other command leaves
        // `--flag=value` positional (flags keep their literal
        // reading, and generic lowering canonicalizes them
        // byte-identically).
        if expand_double_dash && starts_double_dash_run(&flat, pos) {
            let mut eq = pos;
            let mut key = String::new();
            while eq < run_end {
                match &flat[eq].kind {
                    TokKind::Word(w) => key.push_str(w),
                    TokKind::Punct(c) if is_assign_key_char(*c) => key.push(*c),
                    _ => break,
                }
                eq += 1;
            }
            if eq < run_end
                && matches!(&flat[eq].kind, TokKind::Punct('='))
                && key.starts_with("--")
                && key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':'))
            {
                // RHS span: the first RHS token always belongs to
                // the value (mirroring the assignment scanner), then
                // the joint run. A joint single-quoted RHS extends
                // atomically to its closing quote across gaps, so
                // `--='b c'` never splits mid-literal; an unclosed
                // opener runs to the next boundary like the plain
                // assignment scanner.
                let rhs_start = eq + 1;
                let mut rhs_end = rhs_start;
                let is_comment = |idx: usize| {
                    matches!(flat.get(idx).map(|t| &t.kind), Some(TokKind::Comment(_)))
                };
                if rhs_end < flat.len() && flat[rhs_end].joint && !is_comment(rhs_end) {
                    rhs_end += 1;
                    while rhs_end < flat.len() && flat[rhs_end].joint && !is_comment(rhs_end) {
                        rhs_end += 1;
                    }
                    if matches!(&flat[rhs_start].kind, TokKind::Punct('\'')) {
                        match squote_close_index(&flat, rhs_start) {
                            Some(close) => {
                                let mut end = close + 1;
                                while end < flat.len() && flat[end].joint && !is_comment(end) {
                                    end += 1;
                                }
                                rhs_end = end;
                            }
                            None => {
                                let mut end = rhs_end;
                                while end < flat.len()
                                    && !is_comment(end)
                                    && (flat[end].joint
                                        || (!at_assign_boundary(&flat, end)
                                            && !starts_double_dash_run(&flat, end)))
                                {
                                    end += 1;
                                }
                                rhs_end = end;
                            }
                        }
                    }
                }
                let value = build_value_arg(
                    &flat[rhs_start..rhs_end],
                    stmt,
                    ctx,
                    true,
                    strict_squote,
                    &mut deferred,
                )?;
                out.push(InsToken::Assign(key, value));
                pos = rhs_end;
                continue;
            }
        }
        // Slash-pair-led runs (`/*c*/`; `//` arrives as `Comment`
        // toks) parse as expression fragments (typed when single,
        // glued verbatim otherwise).
        if is_slash_run(run) {
            out.push(InsToken::Pos(parse_slash_run(run, stmt, ctx)?));
            pos = run_end;
            continue;
        }
        // Trailing `Comment` (`//` to end of line) glues as a
        // literal fragment (typed when alone, verbatim otherwise),
        // exactly like the grammar's expression fragments.
        if let Some(TokKind::Comment(text)) = run.last().map(|t| &t.kind) {
            if run.len() == 1 {
                out.push(InsToken::Pos(Arg::Expr(Expr::Literal(Value::string(
                    text.clone(),
                )))));
            } else {
                let mut bytes = render_raw_text(&run[..run.len() - 1], stmt)?;
                bytes.push_str(text);
                out.push(InsToken::Pos(Arg::String(bytes, false)));
            }
            pos = run_end;
            continue;
        }
        if run.len() == 1 {
            match &run[0].kind {
                TokKind::Str { text: s, .. } => {
                    out.push(InsToken::Pos(Arg::String(s.clone(), true)));
                    pos = run_end;
                    continue;
                }
                TokKind::BlockStr(full) => {
                    out.push(InsToken::Pos(Arg::String(
                        crate::command::lower_block_string(full),
                        true,
                    )));
                    pos = run_end;
                    continue;
                }
                // Re-quoted standalone strings (spliced from groups)
                // strip exactly like structural ones (`["hi"]` gives
                // `hi`); glued quotes stay literal (`['a` keeps its
                // mark). Triple-quote pieces never qualify.
                TokKind::Word(w) if quoted_word_inner(w).is_some() => {
                    out.push(InsToken::Pos(Arg::String(
                        quoted_word_inner(w).unwrap(),
                        true,
                    )));
                    pos = run_end;
                    continue;
                }
                _ => {}
            }
        }
        // Bare full-region calls stay typed like assignment values and
        // RUN-exec items (same owner, `try_lone_call_expr`), so every
        // argument position evaluates them instead of one silently
        // appending the source text. Failures stash: the command's own
        // lowering error (if any) takes precedence, and the stashed
        // call error surfaces only when lowering succeeds.
        match try_lone_call_expr(run, stmt, ctx) {
            Ok(Some(arg)) => {
                out.push(InsToken::Pos(arg));
                pos = run_end;
                continue;
            }
            Ok(None) => {}
            Err(err) => {
                deferred.get_or_insert(err);
            }
        }
        out.push(InsToken::Pos(Arg::String(
            render_raw_text(run, stmt)?,
            false,
        )));
        pos = run_end;
    }
    Ok((out, deferred))
}

/// A raw run starting with `//` or `/*` (a slash-pair: `/` plus a
/// joint `/` or `*`) parses as expression fragments: both route to
/// `expr` there (so `//c` types as a literal and `/*c*/` as math). A single
/// fully-consuming expression stays typed; anything longer glues to
/// verbatim text exactly like the grammar's mixed fragments (byte
/// for byte, since joint runs admit no span gaps). An unparseable
/// unterminated block open (`/*` with no `*/` in the run) reads
/// literally like the old backend (`ECHO /*`, `[a /* c]`); a
/// terminated span keeps the loud failure.
fn parse_slash_run(run: &[Tok], stmt: usize, ctx: &ParseCtx) -> Result<Arg, TokenError> {
    let mut cur = Cursor::expr(run, stmt);
    match parse_expr_checked(&mut cur, ctx) {
        Ok(expr) if cur.done() => Ok(Arg::Expr(expr)),
        Ok(_) => Ok(Arg::String(render_raw_text(run, stmt)?, false)),
        Err(_) if !run_has_block_close(run) => Ok(Arg::String(render_raw_text(run, stmt)?, false)),
        Err(e) => Err(e),
    }
}

/// True when the run holds a `*/` close pair (`*` plus a joint `/`),
/// mirroring [`skip_inline_comment`]'s terminator: only unterminated
/// block opens read literally.
fn run_has_block_close(run: &[Tok]) -> bool {
    run.windows(2).any(|w| {
        matches!(&w[0].kind, TokKind::Punct('*'))
            && matches!(&w[1].kind, TokKind::Punct('/'))
            && w[1].joint
    })
}

/// True when a raw run opens with a slash-pair (`/` plus a joint
/// `/` or `*`), routing it to expression fragments (see
/// [`parse_slash_run`]). A lone `/` (`/a`, `/`) stays raw text.
fn is_slash_run(run: &[Tok]) -> bool {
    matches!(run.first().map(|t| &t.kind), Some(TokKind::Punct('/')))
        && matches!(
            run.get(1).map(|t| (&t.kind, t.joint)),
            Some((TokKind::Punct('/'), true)) | Some((TokKind::Punct('*'), true))
        )
}

/// Lower generic args through the shared cores: `ENV`/`EXPAND` bypass
/// the injected dispatcher; everything else
/// canonicalizes assignments and calls it.
fn lower_generic_args(
    name: &str,
    tokens: Vec<InsToken>,
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<StepKind, TokenError> {
    if name == KEYWORD_ENV {
        return lower_env_tokens(&lowering_ctx(stmt), tokens).map_err(|e| lower_err(stmt, e));
    }
    if name == KEYWORD_EXPAND {
        return lower_expand_tokens(&lowering_ctx(stmt), tokens).map_err(|e| lower_err(stmt, e));
    }
    let args = tokens
        .into_iter()
        .map(|token| match token {
            InsToken::Pos(arg) => arg,
            InsToken::Assign(key, value) => canonical_assignment_arg(&key, &value),
        })
        .collect();
    (ctx.lower)(name, args).map_err(|e| lower_err(stmt, e))
}

/// Render a bracket/paren/brace group back to source text for raw-text
/// positions (in-body groups are args, template braces render whole).
/// Fragments join with a space on gaps and glue on `joint`, so both
/// lexers render the same source identically; quote styles round-trip
/// exactly. Known normalization (documented, not silent): multi-space
/// gaps collapse to one.
fn render_group(
    open: char,
    close: char,
    inner: &[Tok],
    open_joint: bool,
    close_joint: bool,
) -> String {
    let mut out = String::from(open);
    if !open_joint && !inner.is_empty() {
        out.push(' ');
    }
    let mut first = true;
    for tok in inner {
        match &tok.kind {
            TokKind::Newline => out.push('\n'),
            TokKind::Semicolon => out.push(';'),
            // Comments reproduce verbatim (templates keep comment
            // text like the atomic grammar span); like newlines they
            // carry their own separation, never a synthetic space.
            TokKind::Comment(text) => out.push_str(text),
            _ => {
                if !first && !tok.joint {
                    out.push(' ');
                }
                match &tok.kind {
                    TokKind::Word(w) => out.push_str(w),
                    TokKind::Punct(c) => out.push(*c),
                    TokKind::Str { text, quote } => {
                        out.push(*quote);
                        out.push_str(text);
                        out.push(*quote);
                    }
                    TokKind::BlockStr(full) => out.push_str(full),
                    TokKind::Group {
                        delim: GroupDelim::Bracket,
                        inner,
                        open_joint,
                        close_joint,
                        ..
                    } => out.push_str(&render_group('[', ']', inner, *open_joint, *close_joint)),
                    TokKind::Group {
                        delim: GroupDelim::Paren,
                        inner,
                        open_joint,
                        close_joint,
                        ..
                    } => out.push_str(&render_group('(', ')', inner, *open_joint, *close_joint)),
                    TokKind::Group {
                        delim: GroupDelim::Brace,
                        inner,
                        open_joint,
                        close_joint,
                        ..
                    } => out.push_str(&render_group('{', '}', inner, *open_joint, *close_joint)),
                    // Comments reproduce verbatim (nested groups keep
                    // comment text like the atomic grammar span).
                    TokKind::Comment(text) => out.push_str(text),
                    TokKind::Newline | TokKind::Semicolon => unreachable!(),
                }
            }
        }
        first = false;
    }
    if !close_joint && !inner.is_empty() {
        out.push(' ');
    }
    out.push(close);
    out
}

/// Positional cursor over guard/group token slices. Newlines skip
/// freely between tokens (`ws` admits linebreaks in the grammar);
/// bare key/value runs never cross them (the grammar excludes
/// linebreaks there), so runs read raw.
///
/// Expression parsing reuses this cursor with `nl_skip = false`:
/// expressions are single-line (`gap`, never `gap_nl`, between
/// operands), so a newline terminates instead of vanishing. Newlines
/// inside group inners (call args, lists, maps) skip via explicit
/// `skip_newlines` calls at the grammar's `gap_nl` junctures.
struct Cursor<'t> {
    toks: &'t [Tok],
    pos: usize,
    stmt: usize,
    nl_skip: bool,
}

impl<'t> Cursor<'t> {
    fn new(toks: &'t [Tok], stmt: usize) -> Self {
        Self {
            toks,
            pos: 0,
            stmt,
            nl_skip: true,
        }
    }

    /// Expression-mode cursor: newlines stop, never skip.
    fn expr(toks: &'t [Tok], stmt: usize) -> Self {
        Self {
            toks,
            pos: 0,
            stmt,
            nl_skip: false,
        }
    }

    fn err(&self, msg: impl Into<String>) -> TokenError {
        TokenError {
            diagnostic: None,
            hint: None,
            stmt: self.stmt,
            line: 0,
            col: 0,
            msg: msg.into(),
            kind: None,
        }
    }

    fn skip_newlines(&mut self) {
        while matches!(
            self.toks.get(self.pos).map(|t| &t.kind),
            Some(TokKind::Newline)
        ) {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<&'t Tok> {
        if self.nl_skip {
            self.skip_newlines();
        }
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<&'t Tok> {
        if self.nl_skip {
            self.skip_newlines();
        }
        let t = self.toks.get(self.pos)?;
        self.pos += 1;
        Some(t)
    }

    fn done(&mut self) -> bool {
        if self.nl_skip {
            self.skip_newlines();
        }
        self.pos >= self.toks.len()
    }

    fn eat_punct(&mut self, c: char) -> bool {
        if self.nl_skip {
            self.skip_newlines();
        }
        match self.peek() {
            Some(t) if matches!(&t.kind, TokKind::Punct(p) if *p == c) => {
                self.pos += 1;
                true
            }
            _ => false,
        }
    }

    /// Skip one gap's worth of comments (`gap`: `//`-to-newline,
    /// balanced `/* */` even across newlines, `#`-to-newline —
    /// never a standalone newline, which ends single-line
    /// expressions. Greedy gap before operators and operands; whitespace itself is
    /// already invisible in the token stream.
    fn skip_gap(&mut self) {
        loop {
            match self.toks.get(self.pos).map(|t| &t.kind) {
                Some(TokKind::Comment(_)) => {
                    self.pos += 1;
                }
                Some(TokKind::Punct('/')) if is_comment_open(self.toks, self.pos) => {
                    match skip_inline_comment(self.toks, self.pos) {
                        Some(next) => self.pos = next,
                        // Unclosed block comments fail the gap (and
                        // the enclosing rule) like the grammar.
                        None => break,
                    }
                }
                Some(TokKind::Punct('#')) => {
                    while self.pos < self.toks.len()
                        && !matches!(&self.toks[self.pos].kind, TokKind::Newline)
                    {
                        self.pos += 1;
                    }
                }
                _ => break,
            }
        }
    }

    /// Skip gap comments plus standalone newlines (`gap_nl`: call
    /// args, list items, maps, parenthesized expressions).
    fn skip_gap_nl(&mut self) {
        loop {
            match self.toks.get(self.pos).map(|t| &t.kind) {
                Some(TokKind::Newline) => {
                    self.pos += 1;
                }
                _ => {
                    let before = self.pos;
                    self.skip_gap();
                    if self.pos == before {
                        break;
                    }
                }
            }
        }
    }

    /// Consume the parenthesized group following a call word (`not`,
    /// `any`, `all`, `eq`, `ne`), ignoring gap width exactly like the
    /// grammar's implicit whitespace.
    fn eat_paren_group(&mut self) -> Option<Vec<Tok>> {
        match self.peek() {
            Some(t) => match &t.kind {
                TokKind::Group {
                    delim: GroupDelim::Paren,
                    inner,
                    ..
                } => {
                    let inner = inner.clone();
                    self.pos += 1;
                    Some(inner)
                }
                _ => None,
            },
            None => None,
        }
    }
}

/// Final-segment trivia a comma-split caller admits after its last
/// comma (see [`split_top_commas`]): the caller declares which trivia
/// its own edge handling already skips, so the trailing-comma rule
/// never widens one position's comment policy past its siblings.
#[derive(Debug, Clone, Copy)]
enum FinalTrivia {
    /// Newline tokens only. Comments stay content and fail or miss
    /// exactly like a comment-only segment anywhere else in the list.
    NewlinesOnly,
    /// Newline and whole-line comment tokens.
    NewlinesAndComments,
    /// Full `gap_nl`: newlines, comment tokens, and inline
    /// `/* */` / `#` runs (`skip_gap_nl` reaches the segment end).
    GapNl,
}

/// Split a flat token slice on top-level commas (nesting lives inside
/// atomic groups, so a flat scan is exact).
///
/// This splitter owns the one trailing-comma rule for every
/// comma-separated list routed through it: a final segment holding
/// only the caller's declared [`FinalTrivia`] after a comma is
/// dropped, so multi-line and same-line trailing commas parse
/// exactly like the comma-free spelling. Empty segments anywhere
/// else (leading or doubled commas) survive, so each caller still
/// fails or misses on them instead of silently swallowing an item.
fn split_top_commas(toks: &[Tok], final_trivia: FinalTrivia) -> Vec<&[Tok]> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (i, t) in toks.iter().enumerate() {
        if matches!(&t.kind, TokKind::Punct(',')) {
            parts.push(&toks[start..i]);
            start = i + 1;
        }
    }
    parts.push(&toks[start..]);
    if parts.len() > 1
        && let Some(last) = parts.last()
    {
        let trivia_only = match final_trivia {
            FinalTrivia::NewlinesOnly => last.iter().all(|t| matches!(&t.kind, TokKind::Newline)),
            FinalTrivia::NewlinesAndComments => last
                .iter()
                .all(|t| matches!(&t.kind, TokKind::Newline | TokKind::Comment(_))),
            FinalTrivia::GapNl => {
                let mut cur = Cursor::expr(last, 0);
                cur.skip_gap_nl();
                cur.done()
            }
        };
        if trivia_only {
            parts.pop();
        }
    }
    parts
}

/// Punctuation admissible inside bare guard key runs: everything but
/// the terminators the parser enforces separately. `;` arrives as its
/// own token kind; the key charset admits it, so runs accept it literally.
fn key_char(c: char) -> bool {
    !matches!(
        c,
        ':' | '=' | '!' | ',' | '|' | '(' | ')' | ']' | VAR_SIGIL_CHAR
    )
}

/// Consume a joint run of words/punctuation as one bare key or value.
/// Gaps end the run; terminators and groups end or fail it per `extra`.
fn bare_run(cur: &mut Cursor, extra: fn(char) -> bool, what: &str) -> Result<String, TokenError> {
    let mut out = String::new();
    loop {
        let tok = match cur.toks.get(cur.pos) {
            Some(t) if matches!(&t.kind, TokKind::Newline) => break,
            Some(t) => t,
            None => break,
        };
        // First element may follow a gap; continuations must be gapless.
        if !out.is_empty() && !tok.joint {
            break;
        }
        match &tok.kind {
            TokKind::Word(w) => out.push_str(w),
            TokKind::Punct(c) if key_char(*c) && extra(*c) => out.push(*c),
            TokKind::Semicolon if extra(';') => out.push(';'),
            _ => break,
        }
        cur.pos += 1;
    }
    if out.is_empty() {
        return Err(cur.err(format!("missing {what}")));
    }
    Ok(out)
}

/// The `guard_term` negative lookahead: a complete term followed by
/// `(`, `:`, `=`, or `!` is malformed, never a longer form.
fn check_term_end(cur: &mut Cursor) -> Result<(), TokenError> {
    cur.skip_newlines();
    match cur.toks.get(cur.pos) {
        Some(t) => match &t.kind {
            TokKind::Group {
                delim: GroupDelim::Paren,
                ..
            } => Err(cur.err("unexpected `(` after guard term")),
            TokKind::Punct(c) if matches!(c, ':' | '=' | '!') => {
                Err(cur.err(format!("unexpected `{c}` after guard term")))
            }
            _ => Ok(()),
        },
        None => Ok(()),
    }
}

fn os_guard(value: &str) -> GuardExpr {
    GuardExpr::Predicate(Guard::Attr {
        ns: Ns::Os,
        key: None,
        val: Some(value.to_string()),
    })
}

/// Namespace validation for guard predicates with closed domains
/// (`family`, `os`, `arch`); open namespaces pass through.
fn ns_guard(ns: &str, val: &str, cur: &Cursor) -> Result<GuardExpr, TokenError> {
    match ns {
        "family" => match val {
            "unix" => Ok(GuardExpr::or(vec![os_guard("macos"), os_guard("linux")])),
            "windows" => Ok(os_guard("windows")),
            _ => Err(cur.err(format!(
                "unknown family '{val}'; known values: unix, windows"
            ))),
        },
        "os" => match val {
            "macos" | "linux" | "windows" => Ok(os_guard(val)),
            _ => Err(cur.err(format!(
                "unknown os '{val}'; known values: macos, linux, windows"
            ))),
        },
        "arch" => {
            if crate::ARCH_VALUES.contains(&val) {
                Ok(GuardExpr::Predicate(Guard::Attr {
                    ns: Ns::Arch,
                    key: None,
                    val: Some(val.to_string()),
                }))
            } else {
                Err(cur.err(format!(
                    "unknown arch '{val}'; known values: {}",
                    crate::ARCH_VALUES.join(", ")
                )))
            }
        }
        _ => Err(cur.err(format!(
            "unknown guard namespace '{ns}'; known namespaces: family, os, arch, env, bool"
        ))),
    }
}

fn parse_guard_term(cur: &mut Cursor) -> Result<GuardExpr, TokenError> {
    let tok = cur
        .next()
        .ok_or_else(|| cur.err("missing guard predicate"))?;
    // A `!` prefix is never negation in guards (only `not(...)` negates).
    if matches!(&tok.kind, TokKind::Punct('!')) {
        return Err(cur.err("unexpected `!` in guard; negation uses `not(...)`"));
    }
    let word = match &tok.kind {
        TokKind::Word(w) => w.clone(),
        _ => return Err(cur.err("missing guard predicate")),
    };
    // `__OXDOCK_INJECT_N__` interpolation placeholder: env-key shape.
    if let Some(rest) = word.strip_prefix(INJECT_PREFIX) {
        if !rest.is_empty()
            && rest
                .strip_suffix(INJECT_SUFFIX)
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        {
            return Ok(GuardExpr::Predicate(Guard::Attr {
                ns: Ns::Env,
                key: Some(word),
                val: None,
            }));
        }
        return Err(cur.err("missing guard predicate"));
    }
    match word.as_str() {
        "eq" | "ne" => {
            let inner = cur
                .eat_paren_group()
                .ok_or_else(|| cur.err(format!("`{word}` requires `(env:KEY, value)`")))?;
            let mut arg = Cursor::new(&inner, cur.stmt);
            if arg.next().map(|t| &t.kind) != Some(&TokKind::Word("env".to_string())) {
                return Err(arg.err(format!("`{word}` requires `(env:KEY, value)`")));
            }
            if !arg.eat_punct(':') {
                return Err(arg.err(format!("`{word}` requires `(env:KEY, value)`")));
            }
            let key = bare_run(&mut arg, |_| true, "guard key")?;
            if !arg.eat_punct(',') {
                return Err(arg.err(format!("`{word}` requires `(env:KEY, value)`")));
            }
            arg.skip_newlines();
            let value = match arg.next() {
                Some(t) => match &t.kind {
                    TokKind::Str { text, .. } => text.clone(),
                    TokKind::BlockStr(full) => crate::command::lower_block_string(full),
                    _ => {
                        // Bare value: runs to the region end (commas and
                        // groups terminate it with an error, matching the
                        // bare-value exclusions).
                        arg.pos -= 1;
                        value_run(&mut arg)?
                    }
                },
                None => return Err(arg.err(format!("`{word}` requires `(env:KEY, value)`"))),
            };
            if !arg.done() {
                return Err(arg.err(format!("unexpected text after `{word}` value")));
            }
            let pred = GuardExpr::Predicate(Guard::Attr {
                ns: Ns::Env,
                key: Some(key),
                val: Some(value),
            });
            if word == "ne" {
                Ok(GuardExpr::Not(Box::new(pred)))
            } else {
                Ok(pred)
            }
        }
        "bool" => {
            if !cur.eat_punct(':') {
                return Err(cur.err("`bool` requires `:value`"));
            }
            let val = bare_run(cur, |_| true, "bool value")?;
            check_term_end(cur)?;
            Ok(GuardExpr::Predicate(Guard::Attr {
                ns: Ns::Bool,
                key: None,
                val: Some(val),
            }))
        }
        "env" => {
            if !cur.eat_punct(':') {
                return Err(cur.err("`env` requires `:KEY`"));
            }
            let key = bare_run(cur, |_| true, "guard key")?;
            check_term_end(cur)?;
            Ok(GuardExpr::Predicate(Guard::Attr {
                ns: Ns::Env,
                key: Some(key),
                val: None,
            }))
        }
        _ => {
            if !cur.eat_punct(':') {
                return Err(cur.err("missing guard predicate"));
            }
            let val = bare_run(cur, |_| true, "guard value")?;
            check_term_end(cur)?;
            ns_guard(&word, &val, cur)
        }
    }
}

/// Bare `eq`/`ne` value run: key charset plus `:`/`=`/`!` (the grammar
/// admits them in values, never in keys), with nested groups rendered
/// for the pathological `(`-in-value shape. `$`, `|`, `,` terminate
/// with an error downstream.
/// Bare `eq`/`ne` value with atomic bare-value semantics:
/// everything except `, | ) ] $`, linebreaks, and comment opens —
/// gaps included (joined with one space; the token stream cannot
/// preserve gap width). Quotes ride literally mid-run (the atomic
/// span keeps them); a *leading* quote never reaches here (the
/// caller strips it as the `quoted_string` alternative, which then
/// requires end-of-region like the grammar's committed choice).
fn value_run(arg: &mut Cursor) -> Result<String, TokenError> {
    let mut out = String::new();
    while let Some(tok) = arg.toks.get(arg.pos) {
        // Terminators: the grammar's negative-lookahead set.
        match &tok.kind {
            TokKind::Newline | TokKind::Comment(_) => break,
            TokKind::Punct(',')
            | TokKind::Punct('|')
            | TokKind::Punct(']')
            | TokKind::Punct(')') => break,
            TokKind::Punct(VAR_SIGIL_CHAR) => break,
            TokKind::Punct('/') if is_comment_open(arg.toks, arg.pos) => break,
            TokKind::Group { .. } => break,
            _ => {}
        }
        if !out.is_empty() && !tok.joint {
            out.push(' ');
        }
        match &tok.kind {
            TokKind::Word(w) => out.push_str(w),
            TokKind::Punct(c) => out.push(*c),
            TokKind::Semicolon => out.push(';'),
            // Mid-run quotes keep their marks, like the atomic span.
            TokKind::Str { text, quote } => {
                out.push(*quote);
                out.push_str(text);
                out.push(*quote);
            }
            TokKind::BlockStr(full) => out.push_str(full),
            _ => break,
        }
        arg.pos += 1;
    }
    if out.is_empty() {
        return Err(arg.err("missing guard value"));
    }
    Ok(out)
}

/// True when the cursor sits on `name` followed (over newlines,
/// like the grammar's implicit whitespace) by a paren group.
fn at_call(cur: &Cursor, name: &str) -> bool {
    let mut pos = cur.pos;
    // Leading newlines skip (the grammar's implicit whitespace gaps
    // multi-line guards, e.g. `[\nnot(env:K)\n]`).
    while matches!(cur.toks.get(pos).map(|t| &t.kind), Some(TokKind::Newline)) {
        pos += 1;
    }
    match cur.toks.get(pos) {
        Some(t) if matches!(&t.kind, TokKind::Word(w) if w == name) => pos += 1,
        _ => return false,
    }
    while matches!(cur.toks.get(pos).map(|t| &t.kind), Some(TokKind::Newline)) {
        pos += 1;
    }
    matches!(
        cur.toks.get(pos).map(|t| &t.kind),
        Some(TokKind::Group {
            delim: GroupDelim::Paren,
            ..
        })
    )
}

fn parse_guard_primary(cur: &mut Cursor) -> Result<GuardExpr, TokenError> {
    // Call shapes dispatch on word + paren group regardless of gap
    // width (the grammar's implicit whitespace); anything else is a term.
    for name in ["not", "any", "all"] {
        if at_call(cur, name) {
            cur.next();
            let inner = cur
                .eat_paren_group()
                .ok_or_else(|| cur.err("unreachable"))?;
            let parts = split_top_commas(&inner, FinalTrivia::NewlinesOnly);
            match name {
                "not" => {
                    if parts.len() != 1 {
                        return Err(cur.err("`not` takes exactly one guard expression"));
                    }
                    let mut sub = Cursor::new(parts[0], cur.stmt);
                    let expr = parse_guard_seq(&mut sub)?;
                    if !sub.done() {
                        return Err(sub.err("unexpected text in `not`"));
                    }
                    return Ok(GuardExpr::Not(Box::new(expr)));
                }
                "any" => {
                    if parts.len() < 2 {
                        return Err(cur.err("any(...) requires at least two guard expressions"));
                    }
                    let mut exprs = Vec::new();
                    for part in parts {
                        let mut sub = Cursor::new(part, cur.stmt);
                        exprs.push(parse_guard_seq(&mut sub)?);
                        if !sub.done() {
                            return Err(sub.err("unexpected text in `any`"));
                        }
                    }
                    return Ok(GuardExpr::or(exprs));
                }
                _ => {
                    if parts.is_empty() {
                        return Err(cur.err("all(...) requires at least one guard expression"));
                    }
                    let mut exprs = Vec::new();
                    for part in parts {
                        if part.iter().all(|t| matches!(&t.kind, TokKind::Newline)) {
                            return Err(cur.err("all(...) requires at least one guard expression"));
                        }
                        let mut sub = Cursor::new(part, cur.stmt);
                        exprs.push(parse_guard_seq(&mut sub)?);
                        if !sub.done() {
                            return Err(sub.err("unexpected text in `all`"));
                        }
                    }
                    return Ok(GuardExpr::all(exprs));
                }
            }
        }
    }
    match cur.peek() {
        Some(t) => match &t.kind {
            TokKind::Group {
                delim: GroupDelim::Paren,
                inner,
                ..
            } => {
                let inner = inner.clone();
                cur.next();
                let mut sub = Cursor::new(&inner, cur.stmt);
                let expr = parse_guard_seq(&mut sub)?;
                if !sub.done() {
                    return Err(sub.err("unexpected text in guard group"));
                }
                Ok(expr)
            }
            _ => parse_guard_term(cur),
        },
        None => Err(cur.err("missing guard expression")),
    }
}

fn parse_guard_seq(cur: &mut Cursor) -> Result<GuardExpr, TokenError> {
    let first = parse_guard_primary(cur)?;
    let mut rest = vec![first];
    while cur.eat_punct(',') {
        rest.push(parse_guard_primary(cur)?);
    }
    if rest.len() == 1 {
        Ok(rest.pop().unwrap())
    } else {
        Ok(GuardExpr::all(rest))
    }
}

/// Parse one bracket group's contents as a guard expression.
fn parse_guard_inner(inner: &[Tok], stmt: usize) -> Result<GuardExpr, TokenError> {
    let mut cur = Cursor::new(inner, stmt);
    let expr = parse_guard_seq(&mut cur)?;
    if !cur.done() {
        return Err(cur.err("unexpected text in guard"));
    }
    Ok(expr)
}

/// Parse one standalone guard expression from lexed tokens (the
/// `parse_guard_expr_str` entry point): a bare `guard_seq` with full
/// consumption.
pub(crate) fn parse_single_guard(toks: &[Tok], stmt: usize) -> Result<GuardExpr, TokenError> {
    let mut cur = Cursor::new(toks, stmt);
    if cur.done() {
        return Err(cur.err("empty guard"));
    }
    let expr = parse_guard_seq(&mut cur)?;
    if !cur.done() {
        return Err(cur.err("unexpected text in guard"));
    }
    Ok(expr)
}

/// Combine a statement's leading guard groups: stacked brackets `All`
/// together, a single bracket stands alone.
fn parse_guard_groups(guard: &[Tok], stmt: usize) -> Result<Option<GuardExpr>, TokenError> {
    let mut acc: Option<GuardExpr> = None;
    for tok in guard {
        let inner = match &tok.kind {
            TokKind::Group {
                delim: GroupDelim::Bracket,
                inner,
                ..
            } => inner.clone(),
            _ => {
                return Err(TokenError {
                    diagnostic: None,
                    hint: None,
                    stmt,
                    msg: "unsupported non-bracket guard".to_string(),
                    line: 0,
                    col: 0,
                    kind: None,
                });
            }
        };
        let expr = parse_guard_inner(&inner, stmt)?;
        acc = Some(match acc {
            None => expr,
            Some(prev) => GuardExpr::all(vec![prev, expr]),
        });
    }
    Ok(acc)
}

// ---- Calls, RUN-exec, instruction exactness ----
// Static call resolution runs through the shared `resolve_call_name`
// (same module table, same messages); only the token-level call-shape
// detector is v2-native. Generic arguments classify like the
// `assignment | argument` grammar order (assignments merge across
// gaps, `$`/`env:`-led runs extend as expressions, everything else
// renders raw), and `ENV`/`EXPAND` lower through the shared direct
// cores instead of the injected dispatcher.

/// Parse context: shared lowering dispatcher plus module table for
/// static call resolution, with `FUNC`/import frames per braced body.
pub struct ParseCtx<'a> {
    pub lower: &'a dyn Fn(&str, Vec<Arg>) -> ParseResult<StepKind>,
    pub modules: &'a ModuleTable,
    /// Host-registered function names for the `FUNC` shadow check
    /// (empty when hosts are unknown).
    pub reserved: &'a HashSet<String>,
    /// `FUNC` scopes (innermost last) and import frames, pushed per
    /// braced body; short borrows only,
    /// never held across recursive parses.
    pub funcs: RefCell<Vec<HashSet<String>>>,
    pub imports: RefCell<Vec<Vec<(String, bool)>>>,
    /// Single-file `EXPORT` metadata in source order, validated at end
    /// of parse (forward references allowed). One struct for all three
    /// kinds so holders never thread parallel lists.
    pub exports: RefCell<Exports>,
    /// Top-level `FUNC` names pre-declared before lowering, so forward
    /// references resolve regardless of order. Separate from `funcs`
    /// frames so duplicate detection in `declare_func` stays intact;
    /// `visible_snapshot` unions this set.
    pub forward: RefCell<Vec<HashSet<String>>>,
    /// 1-based source line of the statement currently lowering (the
    /// innermost split statement; updated per statement by the body
    /// loops, read as the base for nested splits). Lets every error
    /// carry its statement's line without threading it through every
    /// header function by hand.
    pub current_line: RefCell<usize>,
}

impl<'a> ParseCtx<'a> {
    /// Context with empty tables.
    pub fn empty(
        lower: &'a dyn Fn(&str, Vec<Arg>) -> ParseResult<StepKind>,
        modules: &'a ModuleTable,
        reserved: &'a HashSet<String>,
    ) -> Self {
        Self {
            lower,
            modules,
            reserved,
            funcs: RefCell::new(vec![HashSet::new()]),
            imports: RefCell::new(vec![Vec::new()]),
            exports: RefCell::new(Exports::default()),
            forward: RefCell::new(vec![HashSet::new()]),
            current_line: RefCell::new(0),
        }
    }

    /// Snapshot of everything visible at this point: `FUNC` names
    /// unioned across frames plus imports flattened outer-to-inner
    /// (unions `FUNC` names across frames, flattens imports outer-to-inner,
    /// dropping guardedness: call resolution only needs names).
    fn visible_snapshot(&self) -> (HashSet<String>, Vec<String>) {
        let mut funcs = HashSet::new();
        for scope in self.funcs.borrow().iter() {
            funcs.extend(scope.iter().cloned());
        }
        funcs.extend(
            self.forward
                .borrow()
                .iter()
                .flat_map(|frame| frame.iter().cloned()),
        );
        let mut imports = Vec::new();
        for frame in self.imports.borrow().iter() {
            for (module, _) in frame {
                if !imports.contains(module) {
                    imports.push(module.clone());
                }
            }
        }
        (funcs, imports)
    }

    /// Record a `FUNC` name in the innermost scope. Returns false when
    /// already defined in that same scope (nested shadowing stays
    /// allowed (nested shadowing stays permitted).
    fn declare_func(&self, name: &str) -> bool {
        match self.funcs.borrow_mut().last_mut() {
            Some(current) => current.insert(name.to_string()),
            None => true,
        }
    }

    /// Record `IMPORT`ed modules in the innermost frame (deduped,
    /// (deduped; the unknown-module table check lives at the import site),
    /// which lives at the import site. `guarded` marks guard-gated
    /// imports so the same-frame duplicate gate can tell a probable
    /// typo (unguarded, always collides) from a platform branch
    /// (guarded, disjointness decided by the static pass).
    fn import_into_frame(&self, modules: &[String], guarded: bool) {
        match self.imports.borrow_mut().last_mut() {
            Some(frame) => {
                for module in modules {
                    if !frame.iter().any(|(known, _)| known == module) {
                        frame.push((module.clone(), guarded));
                    }
                }
            }
            None => {
                self.imports
                    .borrow_mut()
                    .push(modules.iter().map(|m| (m.clone(), guarded)).collect());
            }
        }
    }

    /// Guardedness of every visible entry for `alias`, outer to inner.
    /// Single owner for the duplicate-gate input, so the gate never
    /// restates the frame walk.
    fn import_guard_flags(&self, alias: &str) -> Vec<bool> {
        let mut out = Vec::new();
        for frame in self.imports.borrow().iter() {
            for (known, guarded) in frame {
                if known == alias {
                    out.push(*guarded);
                }
            }
        }
        out
    }
}

fn resolve_name(ctx: &ParseCtx, stmt: usize, name: &str) -> Result<String, TokenError> {
    let (funcs, imports) = ctx.visible_snapshot();
    resolve_call_name(ctx.modules, &funcs, &imports, &lowering_ctx(stmt), name)
        .map_err(|e| lower_err(stmt, e))
}

/// Pre-declare `FUNC` names before lowering, so forward references
/// resolve regardless of order. Only valid non-reserved headers hoist:
/// the head (`FUNC NAME`, `ASYNC FUNC NAME`), a parameter Paren group,
/// a `:` return-type shape (via the shared `parse_type_shape` owner),
/// and a trailing non-template Brace body. Malformed headers
/// (`FUNC FOO() ECHO hi`) and reserved names (`FUNC LEN`) stay silent
/// here so the main pass owns their diagnostics. Runs per scope: the
/// caller pre-declares each statement list into its own frame, so
/// nested blocks resolve forward without leaking outward.
fn predeclare_forward_funcs(stmts: &[Stmt], ctx: &ParseCtx) {
    // Guarded definitions hoist like unguarded ones: `parse_func_at`
    // registers the name in `ctx.funcs` unconditionally, so the
    // forward set must see the same statement regardless of its
    // guard, or forward calls to `[os:macos] FUNC FOO` would fail
    // while backward calls resolve.
    for stmt in stmts {
        let body = &stmt.body;
        // `ASYNC FUNC` carries the prefix; the shared header owner
        // takes `pos` at `FUNC` in both cases.
        let pos = match body.first().map(|t| &t.kind) {
            Some(TokKind::Word(w)) if w == KEYWORD_FUNC => 0,
            Some(TokKind::Word(w)) if w == KEYWORD_ASYNC => match body.get(1).map(|t| &t.kind) {
                Some(TokKind::Word(next)) if next == KEYWORD_FUNC => 1,
                _ => continue,
            },
            _ => continue,
        };
        // Header grammar lives in the single owner: parameter lists,
        // return types, and trailing tokens validate exactly like the
        // real path, so malformed headers never hoist. Diagnostics
        // drop here (silent skip); the main pass owns the error.
        let Ok(Some((header, _))) = parse_func_header(body, pos, 0, KEYWORD_FUNC) else {
            continue;
        };
        if ctx.reserved.contains(&header.name)
            || ctx.modules.reserved_base_names().contains(&header.name)
        {
            continue;
        }
        // Trailing tokens after the body block are malformed (the real
        // path consumes the header exactly, leaving them to fail as the
        // next element), so such headers never hoist into `forward`:
        // only gap trivia may follow.
        if body.len() != header.block + 1
            && !body[header.block + 1..]
                .iter()
                .all(|t| matches!(&t.kind, TokKind::Newline | TokKind::Comment(_)))
        {
            continue;
        }
        if let Some(frame) = ctx.forward.borrow_mut().last_mut() {
            frame.insert(header.name.clone());
        }
    }
}

/// Qualify bare placeholder calls in template text through the
/// shared static resolver, so `{{ NAME(args) }}` obeys exactly the
/// same scope rule as statement-position calls: `IMPORT [MOD]`
/// brings the names into scope, unimported names fail naming the
/// fix, ambiguity fails closed. Qualified (`MOD::FUNC`), variable
/// (`$x`, `bare_key`), env (`env:K`), and non-call keys pass
/// through untouched for the runtime to handle exactly as before;
/// only keys that are entirely one bare call shape are rewritten,
/// and only the head identifier's bytes change: surrounding
/// spacing and neighboring placeholders stay byte-identical, so
/// string payloads never lose formatting. Returns `None` when
/// nothing qualified, leaving the text completely untouched.
/// Shape detection is the shared `template::parse_placeholder_call`
/// grammar (also behind runtime dispatch), so parse and runtime
/// can never disagree on what counts as one call.
fn qualify_template_calls(
    text: &str,
    ctx: &ParseCtx,
    stmt: usize,
) -> Result<Option<String>, TokenError> {
    use crate::template::{TemplateSegment, TemplateSegments, parse_placeholder_call};
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    for segment in TemplateSegments::new(text) {
        match segment {
            TemplateSegment::Text(raw) => out.push_str(raw),
            TemplateSegment::Placeholder { key, raw } => {
                let call = match parse_placeholder_call(key) {
                    Some(call) if call.module.is_none() => call,
                    _ => {
                        out.push_str(raw);
                        continue;
                    }
                };
                let head = call.name;
                let resolved = resolve_name(ctx, stmt, head)?;
                if !resolved.contains(MODULE_SEPARATOR) {
                    // Unqualified resolutions (`INSPECT`) keep today's
                    // runtime handling untouched.
                    out.push_str(raw);
                    continue;
                }
                changed = true;
                // Splice only the head span: `name_span` is the byte
                // range of the head inside `key`, and `key` is the
                // trimmed interior of `raw`, so the raw offset is the
                // interior start plus the span start.
                let key_off = raw.find(key).expect("key is trimmed interior");
                let off = key_off + call.name_span.start;
                out.push_str(&raw[..off]);
                out.push_str(&resolved);
                out.push_str(&raw[off + head.len()..]);
            }
        }
    }
    if changed { Ok(Some(out)) } else { Ok(None) }
}

/// Call shape at `pos`: UPPERCASE head plus joint `::` segments and a
/// paren group (joint iff required: statements forbid the gap;
/// expressions allow it).
/// Peek-only; anything else falls through (not a call shape).
/// Returns the dotted name and paren index.
fn call_shape_at(toks: &[Tok], pos: usize, joint_paren: bool) -> Option<(String, usize)> {
    let head = match toks.get(pos).map(|t| &t.kind) {
        Some(TokKind::Word(w))
            if !w.is_empty()
                && w.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && w.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') =>
        {
            w.clone()
        }
        _ => return None,
    };
    let mut name = head;
    let mut p = pos + 1;
    loop {
        let colons = matches!(toks.get(p).map(|t| &t.kind), Some(TokKind::Punct(':')))
            && toks.get(p).is_some_and(|t| t.joint)
            && matches!(toks.get(p + 1).map(|t| &t.kind), Some(TokKind::Punct(':')))
            && toks.get(p + 1).is_some_and(|t| t.joint)
            && matches!(toks.get(p + 2).map(|t| &t.kind), Some(TokKind::Word(_)))
            && toks.get(p + 2).is_some_and(|t| t.joint);
        if !colons {
            break;
        }
        if let Some(TokKind::Word(seg)) = toks.get(p + 2).map(|t| &t.kind) {
            name.push_str(MODULE_SEPARATOR);
            name.push_str(seg);
        }
        p += 3;
    }
    match toks.get(p).map(|t| &t.kind) {
        Some(TokKind::Group {
            delim: GroupDelim::Paren,
            ..
        }) => {
            if joint_paren && !toks[p].joint {
                return None;
            }
            Some((name, p))
        }
        _ => None,
    }
}

/// Call arguments over a paren group's contents: comma-separated full
/// expressions with `gap_nl` newlines at the edges (each arg rejects
/// a stray boundary).
fn parse_call_args(inner: &[Tok], stmt: usize, ctx: &ParseCtx) -> Result<Vec<Expr>, TokenError> {
    let mut probe = Cursor::expr(inner, stmt);
    probe.skip_gap_nl();
    if probe.done() {
        return Ok(vec![]);
    }
    // Items ride the shared splitter, so the trailing-comma rule is
    // the one owner in `split_top_commas` (see there).
    let mut args = Vec::new();
    for part in split_top_commas(inner, FinalTrivia::GapNl) {
        let mut cur = Cursor::expr(part, stmt);
        cur.skip_gap_nl();
        let arg = parse_expr_or(&mut cur, ctx)?;
        reject_boundary(&lowering_ctx(stmt), &arg).map_err(|e| cur.err(e.to_string()))?;
        cur.skip_gap_nl();
        if !cur.done() {
            return Err(trailing_items_error(
                &cur,
                ctx,
                stmt,
                "call arguments",
                "unexpected text in call",
            ));
        }
        args.push(arg);
    }
    Ok(args)
}

/// Lower a call-shape to `Expr`: `INSPECT` keeps its variable
/// unevaluated (`INSPECT($var)` for `LET` and `$`-sigiled `CONST`
/// reads); everything else resolves statically through the shared
/// resolver.
fn parse_expr_call(
    name: String,
    inner: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Expr, TokenError> {
    let args = parse_call_args(inner, stmt, ctx)?;
    if name == KEYWORD_INSPECT {
        let [arg] = args.as_slice() else {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                msg: format!(
                    "{KEYWORD_INSPECT} requires exactly one argument: {KEYWORD_INSPECT}($var)"
                ),
                line: 0,
                col: 0,
                kind: None,
            });
        };
        if let Expr::Var { name } = arg {
            return Ok(Expr::Inspect { name: name.clone() });
        }
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: format!("{KEYWORD_INSPECT} requires a $variable argument, found {arg:?}"),
            line: 0,
            col: 0,
            kind: None,
        });
    }
    let qualified = resolve_name(ctx, stmt, &name)?;
    Ok(Expr::Call {
        name: qualified,
        args,
    })
}

/// Item rule selecting which `[...]` position the shared list core
/// parses for. The loop, comma rule, empty rule, trailing-content rule,
/// and newline tolerance are identical for every position (see
/// [`parse_bracket_list`]); only items and miss handling differ.
#[derive(Clone, Copy)]
enum BracketItems {
    /// Full checked expressions; a miss fails loudly.
    Expr,
    /// RUN-exec restricted atoms (brace groups try maps only, so blocks
    /// miss); a miss is shell fallthrough (`None`), never an error, so
    /// POSIX `[ -f ... ]` and malformed shapes stay shell.
    Exec,
}

/// Trailing-content error for comma-separated positions (list
/// items, call arguments): stamps the offending token's position so
/// the caret names the line that actually fails instead of the
/// statement head, and names the likely missing comma when the
/// remainder parses as another item. Genuine trailing garbage keeps
/// the previous message verbatim. Error-path only, so the probe
/// parse costs nothing on success.
fn trailing_items_error(
    cur: &Cursor,
    ctx: &ParseCtx,
    stmt: usize,
    missing_what: &str,
    fallback: &str,
) -> TokenError {
    let (line, col) = cur
        .toks
        .get(cur.pos)
        .map(|t| (t.line, t.col))
        .unwrap_or((0, 0));
    let mut probe = Cursor::expr(&cur.toks[cur.pos.min(cur.toks.len())..], stmt);
    let msg = if parse_expr_checked(&mut probe, ctx).is_ok() {
        format!("missing comma between {missing_what}")
    } else {
        fallback.to_string()
    };
    TokenError {
        diagnostic: None,
        hint: None,
        stmt,
        line,
        col,
        msg,
        kind: None,
    }
}

/// Shared comma-separated `[...]` core behind every bracket position.
/// There is exactly one list loop: one empty rule, one comma rule, one
/// trailing-content rule, newlines riding every gap. A bracket group
/// already lexes across lines, so rejecting newlines here only strands
/// the statement in raw-text rendering.
fn parse_bracket_list(
    inner: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
    items: BracketItems,
) -> Result<Option<Expr>, TokenError> {
    let mut probe = Cursor::expr(inner, stmt);
    probe.skip_gap_nl();
    if probe.done() {
        return Ok(Some(Expr::List(vec![])));
    }
    // Items ride the shared splitter, so the trailing-comma rule is
    // the one owner in `split_top_commas` (see there): a trailing
    // comma in `Exec` mode parses as exec, never as shell fallthrough.
    let mut list = Vec::new();
    for part in split_top_commas(inner, FinalTrivia::GapNl) {
        let mut cur = Cursor::expr(part, stmt);
        cur.skip_gap_nl();
        let item = match items {
            BracketItems::Expr => parse_expr_checked(&mut cur, ctx),
            BracketItems::Exec => match parse_run_exec_atom(&mut cur, ctx) {
                Ok(Some(atom)) => Ok(atom),
                // Not an exec shape at all: shell fallthrough.
                Ok(None) | Err(_) => return Ok(None),
            },
        };
        // Only expression positions can fail here: exec misses
        // return `None` above.
        let item = item?;
        match reject_boundary(&lowering_ctx(stmt), &item) {
            Ok(()) => {}
            Err(e) if matches!(items, BracketItems::Expr) => {
                return Err(cur.err(e.to_string()));
            }
            Err(_) => return Ok(None),
        }
        cur.skip_gap_nl();
        if !cur.done() {
            return match items {
                BracketItems::Expr => Err(trailing_items_error(
                    &cur,
                    ctx,
                    stmt,
                    "list items",
                    "unexpected text in list",
                )),
                BracketItems::Exec => Ok(None),
            };
        }
        list.push(item);
    }
    Ok(Some(Expr::List(list)))
}

/// RUN exec-form list: the shared bracket core in `Exec` mode (atoms
/// only, except parenthesized/calls/lists/maps which recurse fully).
/// Anything that is not a clean comma-separated list misses the whole
/// exec shape (`None`): the grammar falls through to the shell path,
/// which reads the bracket literally and lets the shared lowering
/// decide (POSIX `[ -f ... ]` stays shell; non-map blocks and malformed
/// shapes behave exactly like the grammar's fallthrough).
/// (`instruction`), which reads the bracket literally and lets the
/// shared lowering decide (POSIX `[ -f ... ]` stays shell, malformed
/// shapes fail there exactly like the grammar). Only the
/// joint-bracket gate stays a hard error (it precedes this function).
fn parse_run_exec_list(
    inner: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<Expr>, TokenError> {
    parse_bracket_list(inner, stmt, ctx, BracketItems::Exec)
}

/// One RUN-exec item: brace groups try maps only (blocks miss);
/// everything else parses as a full atom (nested lists and map
/// values still admit blocks, like the grammar).
fn parse_run_exec_atom(cur: &mut Cursor, ctx: &ParseCtx) -> Result<Option<Expr>, TokenError> {
    if matches!(
        cur.toks.get(cur.pos).map(|t| &t.kind),
        Some(TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        })
    ) {
        let inner = match &cur.toks[cur.pos].kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        return match parse_map_literal(&inner, cur.stmt, ctx) {
            Ok(map) => {
                cur.pos += 1;
                Ok(Some(map))
            }
            Err(_) => Ok(None),
        };
    }
    parse_expr_atom(cur, ctx).map(Some)
}

// ---- Single-command wrappers + AWAIT/CANCEL ----
// Wrappers parse through the shared validators (`check_tty_wrapping`,
// capture rejects, isolated rewrite, nesting reject, binding merge,
// guard `and`) promoted verbatim to `commands.rs`; only the
// token-level shape classifiers (duration gate, binding splitter,
// await/cancel shapes, block-vs-template) are v2-native. Statements
// lower to step VECTORS: structural pairs (calls, RUN-exec,
// await/cancel, wrapper blocks) end mid-line and trailing elements
// form following steps, exactly like the grammar's `element*`.
//
// Deferred: block STATEMENTS (slice 5: top-level `IF`/`FOR`/`WHILE`
// bodies, guard blocks, `REMOTE`, directives).

/// Static duration shape mirror (`timeout_literal`, atomic): ASCII
/// digits plus one optional unit, full-match only. Anything else
/// (`10ss`, `banana`, `-5s`) misses the wrapper shape and falls back
/// to the generic instruction path, which fails in lowering exactly
/// like the grammar's committed `instruction`.
fn is_timeout_literal(text: &str) -> bool {
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 {
        return false;
    }
    matches!(&text[digits..], "" | "ms" | "s" | "m" | "h")
}

/// Template-brace test: a brace group whose first inner token opens
/// another brace (`{{...}}`); anything else braced is a block body.
/// Same shape the arg engine uses; single source from here.
fn is_template_brace(tok: &Tok) -> bool {
    matches!(
        &tok.kind,
        TokKind::Group {
            delim: GroupDelim::Brace,
            inner,
            ..
        } if matches!(
            inner.first().map(|t| &t.kind),
            Some(TokKind::Group {
                delim: GroupDelim::Brace,
                ..
            })
        )
    )
}

/// Parse one TIMEOUT duration unit at `pos` (the token after the
/// head, gapped like the grammar's `sep`). Returns the arg and
/// tokens consumed, or `None` on shape miss (caller falls back to
/// generic, which fails in lowering). Static
/// literals validate now through the shared Duration check
/// (`TIMEOUT 0s` fails here, probed); dynamics defer to runtime.
fn parse_timeout_duration_at(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
) -> Result<Option<(Arg, usize)>, TokenError> {
    let Some(head) = toks.get(pos) else {
        return Ok(None);
    };
    if head.joint {
        return Ok(None);
    }
    let arg = match &head.kind {
        TokKind::Word(w) if is_timeout_literal(w) => Arg::String(w.clone(), false),
        TokKind::Punct(VAR_SIGIL_CHAR) => match toks.get(pos + 1) {
            Some(var) if var.joint && matches!(&var.kind, TokKind::Word(w) if is_ident_word(w)) => {
                match &var.kind {
                    TokKind::Word(w) => Arg::Expr(Expr::Var { name: w.clone() }),
                    _ => unreachable!(),
                }
            }
            _ => return Ok(None),
        },
        TokKind::Str { text, .. } => Arg::String(text.clone(), true),
        TokKind::BlockStr(full) => Arg::String(crate::command::lower_block_string(full), true),
        TokKind::Group {
            delim: GroupDelim::Brace,
            inner,
            open_joint,
            close_joint,
        } if is_template_brace(&toks[pos]) => Arg::String(
            render_group('{', '}', inner, *open_joint, *close_joint),
            false,
        ),
        _ => return Ok(None),
    };
    let used = match &head.kind {
        TokKind::Punct(VAR_SIGIL_CHAR) => 2,
        _ => 1,
    };
    ArgType::Duration.check_arg(&arg).map_err(|e| TokenError {
        hint: None,
        stmt,
        msg: e.to_string(),
        line: 0,
        col: 0,
        kind: None,
        diagnostic: Some(Box::new(e)),
    })?;
    Ok(Some((arg, used)))
}

/// Parse `WITH_IO [...]` bindings over a bracket group's inner
/// tokens: comma-separated `stream[=$var]` / `rows|cols=int`
/// bindings, newlines skipping freely like `ws`. Returns `None` on
/// shape miss (empty flags, bad stream words, missing commas or
/// values: the caller falls back to generic, which fails in lowering).
/// Grammar-matched but invalid bindings (tty
/// values, out-of-range geometry) fail loudly, mirroring
/// `parse_io_binding`'s messages one by one.
fn parse_io_bindings(
    inner: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<Vec<IoBinding>>, TokenError> {
    // Newlines skip freely like `ws` (filtered per part below);
    // commas split bindings through the shared splitter, so a
    // trailing comma drops its empty final segment there. Final
    // trivia is newline-only: comments stay content, as elsewhere
    // in this list.
    let parts = split_top_commas(inner, FinalTrivia::NewlinesOnly);
    // An empty flag list (`[]`, `[,]`) misses the shape.
    if parts.len() == 1 && parts[0].iter().all(|t| matches!(&t.kind, TokKind::Newline)) {
        return Ok(None);
    }
    let mut out = Vec::new();
    for part in parts {
        let part: Vec<&Tok> = part
            .iter()
            .filter(|t| !matches!(&t.kind, TokKind::Newline))
            .collect();
        match parse_io_binding_part(&part, stmt, ctx)? {
            Some(binding) => out.push(binding),
            None => return Ok(None),
        }
    }
    if out.is_empty() {
        return Ok(None);
    }
    Ok(Some(out))
}

/// One `stream[=$var]` / `rows|cols=int` binding.
/// Gaps ride free around `=`/`,`/names like `ws?`; only `$`+name
/// stays gapless (atomic `dollar_ident`), covering `LET` and
/// `$`-sigiled `CONST` pipes alike. Streams and size names outside the grammar's words
/// miss the shape; a valued `tty` and out-of-range geometry fail
/// loudly with exact messages.
fn parse_io_binding_part(
    part: &[&Tok],
    stmt: usize,
    _ctx: &ParseCtx,
) -> Result<Option<IoBinding>, TokenError> {
    let fail = |msg: String| TokenError {
        diagnostic: None,
        hint: None,
        stmt,
        msg,
        line: 0,
        col: 0,
        kind: None,
    };
    let Some(first) = part.first() else {
        return Ok(None);
    };
    let TokKind::Word(stream) = &first.kind else {
        return Ok(None);
    };
    let is_stream = matches!(stream.as_str(), "stdin" | "stdout" | "stderr" | "tty");
    let is_size = matches!(stream.as_str(), "rows" | "cols");
    if !is_stream && !is_size {
        return Ok(None);
    }
    let rest = &part[1..];
    if rest.is_empty() {
        if is_size {
            // Bare `rows` misses `io_size` (`=` + digits required).
            return Ok(None);
        }
        return Ok(Some(IoBinding {
            stream: io_stream_of(stream),
            pipe: None,
        }));
    }
    // `= value` at any gap.
    if !matches!(rest.first().map(|t| &t.kind), Some(TokKind::Punct('='))) {
        return Ok(None);
    }
    let value = &rest[1..];
    if is_size {
        // Geometry: one all-digit word, 1-65535 (mirrors `parse_io_size`).
        if value.len() != 1 {
            return Ok(None);
        }
        let TokKind::Word(digits) = &value[0].kind else {
            return Ok(None);
        };
        if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
            return Ok(None);
        }
        let dim = digits
            .parse::<u64>()
            .ok()
            .filter(|v| (1..=u64::from(u16::MAX)).contains(v))
            .ok_or_else(|| {
                fail(
                    "WITH_IO terminal geometry needs a positive integer 1-65535 (e.g. `rows=40`)"
                        .to_string(),
                )
            })?;
        let dim = dim as u16;
        return Ok(Some(IoBinding {
            stream: if stream == "rows" {
                IoStream::Rows(dim)
            } else {
                IoStream::Cols(dim)
            },
            pipe: None,
        }));
    }
    // Stream pipe: `= $var` with a gapless name.
    if value.len() == 2
        && matches!(&value[0].kind, TokKind::Punct(VAR_SIGIL_CHAR))
        && let TokKind::Word(var) = &value[1].kind
        && value[1].joint
        && is_ident_word(var)
    {
        if stream == "tty" {
            return Err(fail(
                "WITH_IO [tty] takes no value: use bare `tty`, with `rows = <int>` / `cols = <int>` for geometry (e.g. `[tty, rows=40, cols=100]`)"
                    .to_string(),
            ));
        }
        return Ok(Some(IoBinding {
            stream: io_stream_of(stream),
            pipe: Some(crate::ast::PipeTarget::Var { name: var.clone() }),
        }));
    }
    Ok(None)
}

/// Stream word to [`IoStream`]: only grammar words reach here, so
/// the mapping is total (mirrors `parse_io_stream`).
fn io_stream_of(name: &str) -> IoStream {
    match name {
        "stdin" => IoStream::Stdin,
        "stdout" => IoStream::Stdout,
        "stderr" => IoStream::Stderr,
        _ => IoStream::Tty,
    }
}

/// `AWAIT`/`CANCEL $var` shape at `pos` (`$`-sigiled, covering `LET`
/// and `CONST` handles alike). A head without `$` misses
/// (`None`: generic fails it in lowering); once `$` commits, the
/// name must follow and parse errors stay loud. `var_joint`
/// enforces atomic adjacency inside compound parents.
fn parse_await_cancel_at(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    var_joint: bool,
    _ctx: &ParseCtx,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    let head = match toks.get(pos).map(|t| &t.kind) {
        Some(TokKind::Word(w)) if w == KEYWORD_AWAIT || w == KEYWORD_CANCEL => w.clone(),
        _ => return Ok(None),
    };
    if matches!(
        toks.get(pos + 1).map(|t| &t.kind),
        Some(TokKind::Punct(VAR_SIGIL_CHAR))
    ) {
        let var = match toks.get(pos + 2) {
            Some(t)
                if matches!(&t.kind, TokKind::Word(w) if is_ident_word(w))
                    && (!var_joint || t.joint) =>
            {
                match &t.kind {
                    TokKind::Word(w) => w.clone(),
                    _ => unreachable!(),
                }
            }
            _ => {
                return Err(TokenError {
                    diagnostic: None,
                    hint: None,
                    stmt,
                    msg: format!("{head} requires a variable"),
                    line: 0,
                    col: 0,
                    kind: None,
                });
            }
        };
        return Ok(Some((
            if head == KEYWORD_AWAIT {
                StepKind::Await { var }
            } else {
                StepKind::Cancel { var }
            },
            3,
        )));
    }
    Ok(None)
}

/// Wrapper strictness for one single-command inner: `AWAIT` parses
/// dedicated in `TIMEOUT`/`ISOLATED` inners but falls to generic in
/// `WITH_IO`/`ASYNC` inners (where lowering fails it, probed), and
/// `WITH_IO` recurses everywhere but directly under `ASYNC` (where
/// lowering fails it, probed). Shared predicates, never restated.
#[derive(Clone, Copy)]
struct InnerRules {
    allow_await: bool,
    allow_with_io: bool,
}

/// Parse one single (non-block) inner command, returning the kind
/// and tokens consumed: dedicated await/cancel, while/remote, calls,
/// RUN-exec, nested wrappers, strict `INHERIT_ENV` (the caller
/// rejects the nesting or rewrites it), or the generic instruction
/// path (which consumes everything and fails unknown heads in
/// lowering, exactly like the grammar's committed `instruction`).
fn parse_single_inner(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
    rules: InnerRules,
) -> Result<(StepKind, usize), TokenError> {
    let head_word = match toks.get(pos).map(|t| &t.kind) {
        Some(TokKind::Word(w)) => Some(w.clone()),
        _ => None,
    };
    // Nested `WHILE`/`REMOTE` recurse structurally (both ride every
    // inner-command set in the grammar); misses fall through to
    // generic below.
    if head_word.as_deref() == Some(KEYWORD_WHILE) {
        match parse_while_single(toks, pos, stmt, ctx) {
            Ok(Some((kind, used))) => return Ok((kind, used)),
            Ok(None) => {}
            Err(e) => return Err(e),
        }
    }
    if head_word.as_deref() == Some(KEYWORD_REMOTE) {
        match parse_remote_single(toks, pos, stmt, ctx) {
            Ok(Some((kind, used))) => return Ok((kind, used)),
            Ok(None) => {}
            Err(e) => return Err(e),
        }
    }
    // File `IMPORT "path" AS ALIAS` (#115) rides every single-inner
    // set (TIMEOUT/ISOLATED/WITH_IO/ASYNC, LET ASYNC): exactly one file
    // entry and no modules, else a hard error; shape misses fall through
    // to generic below, which fails them in lowering.
    if head_word.as_deref() == Some(KEYWORD_IMPORT)
        && let Some((path, alias, used)) = parse_single_file_import(toks, pos, stmt, ctx)?
    {
        return Ok((StepKind::ImportFile { path, alias }, used));
    }
    // Dedicated await/cancel first (await gated by parent); anything
    // they decline falls through to generic below.
    if head_word.as_deref() == Some(KEYWORD_AWAIT)
        && rules.allow_await
        && let Some(found) = parse_await_cancel_at(toks, pos, stmt, true, ctx)?
    {
        return Ok(found);
    }
    if head_word.as_deref() == Some(KEYWORD_CANCEL)
        && let Some(found) = parse_await_cancel_at(toks, pos, stmt, true, ctx)?
    {
        return Ok(found);
    }
    // Calls and RUN-exec end mid-run; the caller continues past them.
    if let Some((call_name, paren)) = call_shape_at(toks, pos, true) {
        let inner = match &toks[paren].kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        let args = parse_call_args(&inner, stmt, ctx)?;
        if !call_name.contains(MODULE_SEPARATOR) {
            crate::resolve::check_func_ident(&lowering_ctx(stmt), &call_name)
                .map_err(|e| lower_err(stmt, e))?;
        }
        let qualified = resolve_name(ctx, stmt, &call_name)?;
        return Ok((
            StepKind::Call {
                name: qualified,
                args,
            },
            paren + 1 - pos,
        ));
    }
    if head_word.as_deref() == Some(KEYWORD_RUN)
        && matches!(
            toks.get(pos + 1).map(|t| &t.kind),
            Some(TokKind::Group {
                delim: GroupDelim::Bracket,
                ..
            })
        )
    {
        // Gapped like the grammar's `sep`; a joint bracket is a
        // hard error, never a spliced arg (probed `RUN["a"]`).
        if toks[pos + 1].joint {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                msg: format!("{KEYWORD_RUN} [...] requires a gap after {KEYWORD_RUN}"),
                line: 0,
                col: 0,
                kind: None,
            });
        }
        let inner = match &toks[pos + 1].kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        let exec_list = parse_run_exec_list(&inner, stmt, ctx)?;
        // Non-map blocks miss the exec shape (the grammar has no
        // `block` alternative here); fall through to generic below,
        // which reads the shell path literally.
        if let Some(list) = exec_list {
            let kind =
                (ctx.lower)(KEYWORD_RUN, vec![Arg::Expr(list)]).map_err(|e| lower_err(stmt, e))?;
            return Ok((kind, 2));
        }
    }
    // Nested wrappers recurse structurally; a `WITH_IO` directly
    // under `ASYNC` goes generic instead (lowering fails it, probed).
    match head_word.as_deref() {
        Some(KEYWORD_WITH_IO) if rules.allow_with_io => {
            match parse_with_io_single(toks, pos, stmt, ctx) {
                Ok(Some((kind, used))) => return Ok((kind, used)),
                Ok(None) => {}
                Err(e) => return Err(e),
            }
        }
        Some(KEYWORD_TIMEOUT) => match parse_timeout_single(toks, pos, stmt, ctx) {
            Ok(Some((kind, used))) => return Ok((kind, used)),
            Ok(None) => {}
            Err(e) => return Err(e),
        },
        Some(KEYWORD_ISOLATED) => match parse_isolated_single(toks, pos, stmt, ctx) {
            Ok(Some((kind, used))) => return Ok((kind, used)),
            Ok(None) => {}
            Err(e) => return Err(e),
        },
        Some(KEYWORD_ASYNC) => match parse_async_single(toks, pos, stmt, ctx) {
            Ok(Some((kind, used))) => return Ok((kind, used)),
            Ok(None) => {}
            Err(e) => return Err(e),
        },
        // `INHERIT_ENV [...]` parses strictly here (shared with
        // element level); the caller either rejects the nesting or
        // rewrites it, same as the shared validator. Trailing
        // elements loop on outside (a bad follower fails there, like
        // the grammar's line end).
        Some(KEYWORD_INHERIT_ENV) => {
            if let Some(found) = parse_inherit_env_at(toks, pos, stmt)? {
                return Ok(found);
            }
        }
        _ => {}
    }
    // Generic instruction: consumes the whole run; unknown heads
    // (LET/RETURN/FUNC/IF/...) fail in lowering.
    let (kind, used) = parse_inner_command(&toks[pos..], stmt, ctx)?;
    Ok((kind, used))
}

/// Parse an `INHERIT_ENV [...]` key list over a bracket group's
/// inner tokens, mirroring `inherit_list` strictly: comma-separated
/// keys, gaps/newlines only around keys and commas (never inside:
/// keys are atomic), each key a joint run validated against the
/// `guard_key_char` exclusions (`: = ! , | ( ) ] $`, plus the `//`
/// and `/*` comment opens). Groups and strings render raw (they read
/// as ordinary characters here); anything else misses
/// the shape (`None`: generic fails it in lowering).
/// Statement-level `INHERIT_ENV` stays generic (slice 5 directives);
/// this serves wrapper inners, where the nesting check (or the
/// isolated rewrite) consumes the result.
fn parse_inherit_keys(inner: &[Tok], stmt: usize) -> Result<Option<Vec<String>>, TokenError> {
    // Shared splitter: a trailing comma drops its empty final
    // segment there (see `split_top_commas`), same- or multi-line.
    // Final trivia is newline-only, matching the edge trim below:
    // a comment-only final segment stays content and misses.
    let parts = split_top_commas(inner, FinalTrivia::NewlinesOnly);
    let mut out = Vec::new();
    for part in parts {
        // Newlines skip at the edges only, like `ws?`.
        let mut part = part;
        while matches!(part.first().map(|t| &t.kind), Some(TokKind::Newline)) {
            part = &part[1..];
        }
        while matches!(part.last().map(|t| &t.kind), Some(TokKind::Newline)) {
            part = &part[..part.len() - 1];
        }
        let Some(key) = render_inherit_key(part, stmt)? else {
            return Ok(None);
        };
        out.push(key);
    }
    if out.is_empty() {
        return Ok(None);
    }
    Ok(Some(out))
}

/// True when a `/` opens an inline comment: joint `//` or `/*`
/// (mirroring the grammar's comment literals, which need adjacency;
/// a gapped second char is payload text, like `a/ /b`). Used
/// everywhere `gap`/`gap_nl` admit comments.
fn is_comment_open(toks: &[Tok], pos: usize) -> bool {
    matches!(toks.get(pos).map(|t| &t.kind), Some(TokKind::Punct('/')))
        && matches!(
            toks.get(pos + 1).map(|t| (&t.kind, t.joint)),
            Some((TokKind::Punct('/'), true)) | Some((TokKind::Punct('*'), true))
        )
}

/// Skip one inline comment starting at `pos` (which holds the `/`;
/// see [`is_comment_open`): `//` runs to a newline or the end,
/// `/* */` balances (nesting like the grammar) across newlines.
/// Returns the first position past the comment, or `None` when the
/// block never closes (the grammar fails unclosed comments too).
fn skip_inline_comment(toks: &[Tok], pos: usize) -> Option<usize> {
    let second = match toks.get(pos + 1).map(|t| &t.kind) {
        Some(TokKind::Punct('/')) => '/',
        Some(TokKind::Punct('*')) => '*',
        _ => return None,
    };
    if second == '/' {
        let mut p = pos + 2;
        while p < toks.len() && !matches!(&toks[p].kind, TokKind::Newline) {
            p += 1;
        }
        return Some(p);
    }
    let mut depth = 1usize;
    let mut p = pos + 2;
    while p < toks.len() {
        let is_open = matches!(toks.get(p).map(|t| &t.kind), Some(TokKind::Punct('/')))
            && matches!(
                toks.get(p + 1).map(|t| (&t.kind, t.joint)),
                Some((TokKind::Punct('*'), true))
            );
        let is_close = matches!(toks.get(p).map(|t| &t.kind), Some(TokKind::Punct('*')))
            && matches!(
                toks.get(p + 1).map(|t| (&t.kind, t.joint)),
                Some((TokKind::Punct('/'), true))
            );
        if is_open {
            depth += 1;
            p += 2;
        } else if is_close {
            depth -= 1;
            p += 2;
            if depth == 0 {
                return Some(p);
            }
        } else {
            p += 1;
        }
    }
    None
}

/// Parse one inherit key: a maximal key-char run, then only
/// trailing gap content (`gap_nl`: newlines, comments, `#`). Key
/// chars exclude `: = ! , | ( ) ] $`, whitespace, and the `//` / `/*`
/// comment opens; a joint `#`
/// stays literal, a gapped one opens a trailing comment. Groups and
/// strings render raw for the exclusion check (they read as
/// ordinary characters here). `None` on shape miss.
fn render_inherit_key(part: &[Tok], stmt: usize) -> Result<Option<String>, TokenError> {
    let mut out = String::new();
    let mut i = 0;
    // Key run: words, puncts (except comment opens), groups and
    // strings rendered raw; ends at any gap, newline, comment, or
    // `//` / `/*` open.
    while i < part.len() {
        let tok = &part[i];
        if i > 0 && !tok.joint {
            break;
        }
        match &tok.kind {
            TokKind::Word(w) => {
                out.push_str(w);
                i += 1;
            }
            TokKind::Punct('/') if is_comment_open(part, i) => break,
            // `#` stays literal at key start (`#c`) or joint
            // (`a#b`); gapped mid-key it opens a trailing
            // comment like the grammar's `gap_nl`.
            TokKind::Punct('#') if tok.joint || out.is_empty() => {
                // `#` stays literal at key start (`#c`) or joint
                // (`a#b`).
                out.push('#');
                i += 1;
            }
            // Gapped mid-key `#` opens a trailing comment (handled
            // by the trailer check below, like `gap_nl`).
            TokKind::Punct('#') => break,
            TokKind::Punct(c) => {
                out.push(*c);
                i += 1;
            }
            TokKind::Semicolon => {
                out.push(';');
                i += 1;
            }
            TokKind::Str { text, quote } => {
                out.push(*quote);
                out.push_str(text);
                out.push(*quote);
                i += 1;
            }
            TokKind::BlockStr(full) => {
                out.push_str(full);
                i += 1;
            }
            TokKind::Group {
                delim,
                inner,
                open_joint,
                close_joint,
            } => {
                let (open, close) = match delim {
                    GroupDelim::Bracket => ('[', ']'),
                    GroupDelim::Paren => ('(', ')'),
                    GroupDelim::Brace => ('{', '}'),
                };
                out.push_str(&render_group(open, close, inner, *open_joint, *close_joint));
                i += 1;
            }
            // Newlines and comment markers end the key; the trailer
            // check below admits them.
            TokKind::Newline | TokKind::Comment(_) => break,
        }
    }
    if out.is_empty() {
        return Ok(None);
    }
    // Trailer: only gap content (`gap_nl`) may follow the key.
    let mut j = i;
    while j < part.len() {
        let tok = &part[j];
        match &tok.kind {
            TokKind::Newline | TokKind::Comment(_) => {
                j += 1;
            }
            TokKind::Punct('/') if is_comment_open(part, j) => {
                j = skip_inline_comment(part, j).ok_or(TokenError {
                    diagnostic: None,
                    hint: None,
                    stmt,
                    msg: "unclosed block comment".to_string(),
                    line: 0,
                    col: 0,
                    kind: None,
                })?;
            }
            TokKind::Punct('#') => {
                // `#` comment runs to a newline or the part end.
                while j < part.len() && !matches!(&part[j].kind, TokKind::Newline) {
                    j += 1;
                }
            }
            _ => return Ok(None),
        }
    }
    // `guard_key_char` exclusions: the single-char set plus the
    // comment opens (`//`, `/*`); lone `/` stays legal.
    if out.contains("//") || out.contains("/*") {
        return Ok(None);
    }
    if out.chars().any(|c| {
        matches!(
            c,
            ':' | '=' | '!' | ',' | '|' | '(' | ')' | ']' | VAR_SIGIL_CHAR
        )
    }) {
        return Ok(None);
    }
    Ok(Some(out))
}

/// Strict `INHERIT_ENV [...]` at an element or single-inner
/// position: bracket riding gapped with valid keys yields the
/// directive (trailing elements loop on outside); anything else
/// misses (`None`) and generic fails it in lowering.
/// Serves both levels so keys stay exact everywhere; slice 5 adds
/// only the prelude-order validation.
fn parse_inherit_env_at(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    // The bracket rides gapped (`sep`); anything else misses and
    // generic fails it in lowering.
    let bracket = match toks.get(pos + 1) {
        Some(t)
            if !t.joint
                && matches!(
                    &t.kind,
                    TokKind::Group {
                        delim: GroupDelim::Bracket,
                        ..
                    }
                ) =>
        {
            Some(t)
        }
        _ => None,
    };
    let Some(bracket) = bracket else {
        return Ok(None);
    };
    let inner = match &bracket.kind {
        TokKind::Group { inner, .. } => inner,
        _ => unreachable!(),
    };
    match parse_inherit_keys(inner, stmt)? {
        Some(keys) => Ok(Some((StepKind::InheritEnv { keys }, 2))),
        None => Ok(None),
    }
}

/// Parse a brace block body into steps: statements split and lower
/// recursively, each keeping its own guard. `mark` selects scope
/// marking: top-level guard-block bodies mark (each nesting level
/// bumps first/last); wrapper bodies
/// (`IF`/`FOR`/`WHILE`/`FUNC`/`REMOTE`/wrappers/io-blocks) never mark
/// (block-element lowering pins 0/0).
fn parse_body_steps(
    inner: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
    mark: bool,
) -> Result<Vec<Step>, TokenError> {
    // One function/import scope per braced body (mirroring the
    // runtime push/pop boundary): same-block
    // `FUNC` redefinition errors, nested shadowing stays allowed.
    // Errors abort the whole parse (frames discarded with it), so no
    // exit runs on failure.
    ctx.funcs.borrow_mut().push(HashSet::new());
    ctx.imports.borrow_mut().push(Vec::new());
    ctx.forward.borrow_mut().push(HashSet::new());
    // Nested splits count lines from the enclosing statement's line
    // (headers are single-line, so the brace shares it). Save and
    // restore the discipline around the loop: sibling bodies after
    // this one must see the enclosing line, not the last inner one.
    // (On error the parse aborts and the context is discarded.)
    let saved = *ctx.current_line.borrow();
    let mut out = Vec::new();
    let stmts = split_statements(inner, saved)?;
    predeclare_forward_funcs(&stmts, ctx);

    for s in &stmts {
        // The innermost statement owns error positions: record it for
        // nested splits and stamp failures that have none yet (deeper
        // frames stamp first, so this never overwrites real positions).
        *ctx.current_line.borrow_mut() = s.line;
        out.extend(
            lower_stmt_steps(s, stmt, ctx, true, mark).map_err(|e| stamp_pos(e, s.line, s.col))?,
        );
    }
    *ctx.current_line.borrow_mut() = saved;
    ctx.funcs.borrow_mut().pop();
    ctx.imports.borrow_mut().pop();
    ctx.forward.borrow_mut().pop();
    Ok(out)
}

/// Single (non-block) `WITH_IO`: bindings plus an optional inner
/// command. `None` on shape miss (no/gapped bracket: generic fails
/// it in lowering). A brace in single-inner position is
/// the grammar's pending-guard error, never an io-block; a bare
/// bracket leaks the transient `WithIoBlock` into the body (probed).
fn parse_with_io_single(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    let bracket = match toks.get(pos + 1) {
        // The bracket rides gapped (`sep`); anything else misses the
        // shape and generic fails it in lowering.
        Some(t)
            if !t.joint
                && matches!(
                    &t.kind,
                    TokKind::Group {
                        delim: GroupDelim::Bracket,
                        ..
                    }
                ) =>
        {
            t
        }
        _ => return Ok(None),
    };
    let inner = match &bracket.kind {
        TokKind::Group { inner, .. } => inner.clone(),
        _ => unreachable!(),
    };
    let bindings = match parse_io_bindings(&inner, stmt, ctx)? {
        Some(bindings) => bindings,
        None => return Ok(None),
    };
    let rest = pos + 2;
    // A brace directly after the bracket is the pending-guard error
    // in single-inner position (probed); templates fall to generic.
    if let Some(next) = toks.get(rest)
        && matches!(
            &next.kind,
            TokKind::Group {
                delim: GroupDelim::Brace,
                ..
            }
        )
        && !is_template_brace(next)
    {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: "'{' without a pending guard".to_string(),
            line: 0,
            col: 0,
            kind: None,
        });
    }
    if rest >= toks.len() {
        // Bare bracket: the transient block node leaks into wrapper
        // bodies (statement level never reaches
        // here; the splitter holds it for `{`).
        return Ok(Some((StepKind::WithIoBlock { bindings }, 2)));
    }
    // A joint follower misses the inner `sep`: the bracket stands
    // bare (probed `TIMEOUT 10s WITH_IO [..]ECHO hi` yields the
    // transient node) and trailing elements loop on outside.
    if toks[rest].joint {
        return Ok(Some((StepKind::WithIoBlock { bindings }, 2)));
    }
    let (cmd, used) = parse_single_inner(
        toks,
        rest,
        stmt,
        ctx,
        InnerRules {
            allow_await: false,
            allow_with_io: true,
        },
    )?;
    let span = lowering_ctx(stmt);
    check_tty_wrapping(&bindings, Some(&cmd), &span).map_err(|e| lower_err(stmt, e))?;
    let kind = StepKind::WithIo {
        bindings,
        cmd: Box::new(cmd),
    };
    crate::commands::reject_nested_inherit_env(&span, &kind).map_err(|e| lower_err(stmt, e))?;
    Ok(Some((kind, 2 + used)))
}

/// Single (non-block) `TIMEOUT`: duration plus one inner command.
/// `None` on shape miss (bad duration, missing/joint inner: generic
/// fails it in lowering). Blocks parse inline; the body
/// holds one step for single inners.
fn parse_timeout_single(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    let Some((duration, dused)) = parse_timeout_duration_at(toks, pos + 1, stmt)? else {
        return Ok(None);
    };
    let rest = pos + 1 + dused;
    let Some(next) = toks.get(rest) else {
        // `TIMEOUT 10s` alone is a generic instruction (lowering
        // fails it, probed), never a bare wrapper.
        return Ok(None);
    };
    if next.joint {
        return Ok(None);
    }
    let body = if matches!(
        &next.kind,
        TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        }
    ) && !is_template_brace(next)
    {
        let inner = match &next.kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        let steps = parse_body_steps(&inner, stmt, ctx, false)?;
        (steps, 1)
    } else {
        let (cmd, used) = parse_single_inner(
            toks,
            rest,
            stmt,
            ctx,
            InnerRules {
                allow_await: true,
                allow_with_io: true,
            },
        )?;
        (
            vec![Step {
                guard: None,
                kind: cmd,
                scope: ScopeMarkers::NONE,
                line: toks.get(pos).map(|t| t.line).unwrap_or(0),
                col: toks.get(pos).map(|t| t.col).unwrap_or(0),
            }],
            used,
        )
    };
    let kind = StepKind::Timeout {
        duration,
        body: body.0,
    };
    let span = lowering_ctx(stmt);
    crate::commands::reject_nested_inherit_env(&span, &kind).map_err(|e| lower_err(stmt, e))?;
    Ok(Some((kind, 1 + dused + body.1)))
}

/// Single (non-block) `ISOLATED`: one inner command or block; the
/// body rewrites nested `INHERIT_ENV` through the shared pass.
/// `None` on shape miss (missing/joint inner: generic fails it).
fn parse_isolated_single(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    let Some(next) = toks.get(pos + 1) else {
        return Ok(None);
    };
    if next.joint {
        return Ok(None);
    }
    let (mut body, used) = if matches!(
        &next.kind,
        TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        }
    ) && !is_template_brace(next)
    {
        let inner = match &next.kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        (parse_body_steps(&inner, stmt, ctx, false)?, 1)
    } else {
        let (cmd, used) = parse_single_inner(
            toks,
            pos + 1,
            stmt,
            ctx,
            InnerRules {
                allow_await: true,
                allow_with_io: true,
            },
        )?;
        (
            vec![Step {
                guard: None,
                kind: cmd,
                scope: ScopeMarkers::NONE,
                line: toks.get(pos).map(|t| t.line).unwrap_or(0),
                col: toks.get(pos).map(|t| t.col).unwrap_or(0),
            }],
            used,
        )
    };
    crate::commands::rewrite_isolated_inherit(&mut body);
    Ok(Some((StepKind::Isolated { body }, 1 + used)))
}

/// `FAIL [<code>] [<message>] [{ <block> }]`: message and/or block
/// required, code optional. The trailing brace (when present and not
/// a `{{ }}` template) parses as a child-scope body that reads
/// caller locals; the remaining tokens lower as 0-2 plain args (no `KEY=VAL`). One arg
/// is the message unless it is a bare int literal, which is the
/// code (`FAIL 2` exits silently, `FAIL "2"` prints); two args are
/// code plus message with the code statically int-checked like
/// `EXIT`. `None` on shape miss (joint head, `KEY=VAL`, >2 args fall
/// to generic, which fails with the `FAIL` hint).
fn parse_fail_single(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    let head_ok =
        matches!(toks.get(pos).map(|t| &t.kind), Some(TokKind::Word(w)) if w == KEYWORD_FAIL);
    if !head_ok {
        return Ok(None);
    }
    let next_joint = toks.get(pos + 1).is_some_and(|t| t.joint);
    if next_joint {
        return Ok(None);
    }
    let end = toks.len();
    let mut arg_end = end;
    let mut body: Vec<Step> = Vec::new();
    // Brace presence is tracked apart from body length: `FAIL {}`
    // is a valid empty block, while a missing block leaves no
    // braces at all.
    let mut has_block = false;
    if let Some(last) = toks.last()
        && matches!(
            &last.kind,
            TokKind::Group {
                delim: GroupDelim::Brace,
                ..
            }
        )
        && !is_template_brace(last)
        && end > pos + 1
    {
        let inner = match &last.kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        body = parse_body_steps(&inner, stmt, ctx, false)?;
        arg_end = end - 1;
        has_block = true;
    }
    let arg_toks = if arg_end > pos + 1 {
        &toks[pos + 1..arg_end]
    } else {
        &[]
    };
    if !arg_toks.is_empty() && arg_toks.first().is_some_and(|t| t.joint) {
        return Ok(None);
    }
    let (tokens, deferred) = build_arg_tokens(arg_toks, stmt, ctx, false, false)?;
    let mut args: Vec<Arg> = Vec::with_capacity(tokens.len());
    for token in tokens {
        match token {
            InsToken::Pos(arg) => args.push(arg),
            InsToken::Assign(..) => return Ok(None),
        }
    }
    if args.len() > 2 {
        return Ok(None);
    }
    if args.is_empty() && !has_block {
        return Ok(None);
    }
    if let Some(err) = deferred {
        return Err(err);
    }
    let (code, message) = match args.len() {
        0 => (None, None),
        1 => {
            let mut it = args.into_iter();
            let only = it.next();
            // A lone bare int is a silent code (`FAIL 2`); anything
            // else (quoted text, `$var`, templates) is the message.
            // Quoting decides: `FAIL "2"` prints `2` and exits 1.
            match &only {
                Some(Arg::String(s, false))
                    if crate::command::strip_digit_separators(s)
                        .parse::<i64>()
                        .is_ok() =>
                {
                    (only, None)
                }
                _ => (None, only),
            }
        }
        _ => {
            let mut it = args.into_iter();
            let code = it.next();
            let message = it.next();
            // The code position is statically int-checked like
            // `EXIT`: a non-int literal fails here, while `$var`
            // and templates defer to runtime resolution.
            if let Some(arg) = &code {
                crate::command::ArgType::Int
                    .check_arg(arg)
                    .map_err(|e| TokenError {
                        hint: None,
                        stmt,
                        msg: e.to_string(),
                        line: 0,
                        col: 0,
                        kind: Some(ParseErrorKind::Validation {
                            command: KEYWORD_FAIL.to_string(),
                        }),
                        diagnostic: Some(Box::new(e)),
                    })?;
            }
            (code, message)
        }
    };
    crate::commands::rewrite_isolated_inherit(&mut body);
    let kind = StepKind::Fail {
        code,
        message,
        body,
    };
    let span = lowering_ctx(stmt);
    crate::commands::reject_nested_inherit_env(&span, &kind).map_err(|e| lower_err(stmt, e))?;
    Ok(Some((kind, end - pos)))
}

/// Single (non-block) `ASYNC`: one inner command or block (blocks
/// admit a joint brace, like `async_statement_block`'s `sep?`).
/// Top-level `WITH_IO` steps fail through the shared reject; the
/// `LET` path never scans (probed: it accepts). `None` on shape
/// miss (missing/joint-single inner: generic fails it).
fn parse_async_single(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    let Some(next) = toks.get(pos + 1) else {
        return Ok(None);
    };
    // Block form admits a joint brace (`ASYNC{...}`, probed); the
    // single form needs its `sep`.
    if matches!(
        &next.kind,
        TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        }
    ) && !is_template_brace(next)
    {
        let inner = match &next.kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        let body = parse_body_steps(&inner, stmt, ctx, false)?;
        let span = lowering_ctx(stmt);
        crate::commands::reject_with_io_in_async(&span, &body).map_err(|e| lower_err(stmt, e))?;
        let kind = StepKind::AsyncBlock { body };
        crate::commands::reject_nested_inherit_env(&span, &kind).map_err(|e| lower_err(stmt, e))?;
        return Ok(Some((kind, 2)));
    }
    if next.joint {
        return Ok(None);
    }
    let (cmd, used) = parse_single_inner(
        toks,
        pos + 1,
        stmt,
        ctx,
        InnerRules {
            allow_await: false,
            allow_with_io: false,
        },
    )?;
    let body = vec![Step {
        guard: None,
        kind: cmd,
        scope: ScopeMarkers::NONE,
        line: toks.get(pos).map(|t| t.line).unwrap_or(0),
        col: toks.get(pos).map(|t| t.col).unwrap_or(0),
    }];
    let span = lowering_ctx(stmt);
    crate::commands::reject_with_io_in_async(&span, &body).map_err(|e| lower_err(stmt, e))?;
    let kind = StepKind::AsyncBlock { body };
    crate::commands::reject_nested_inherit_env(&span, &kind).map_err(|e| lower_err(stmt, e))?;
    Ok(Some((kind, 1 + used)))
}

// ---- Block statements, directives, REMOTE ----
// `IF`/`FOR`/`WHILE`/`FUNC` parse their headers token-natively with
// miss-to-generic fallback (the grammar's committed `instruction`
// path); bodies lower recursively with pushed scopes. `TYPE` builds
// aliases through a maximal type-shape match; `IMPORT`/`EXPORT` are
// zero-step frame/table directives; `REMOTE` validates targets,
// bindings, bodies, and outer-call containment through the shared
// validators. Guard blocks fold guards with scope markers at top
// level and mirror the nested quirk formula in bodies. A whole-script
// post-pass runs the shared validations (prelude order, COPY
// placement, EXPORT membership).

/// Uppercase identifier mirror (`func_ident`, `type_name`,
/// `import_module`): ASCII upper start, upper/digit/`_` rest.
fn is_upper_ident(w: &str) -> bool {
    !w.is_empty()
        && w.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && w.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Lowercase identifier mirror (`field_name`): ASCII lower start,
/// lower/digit/`_` rest.
fn is_lower_ident(w: &str) -> bool {
    !w.is_empty()
        && w.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && w.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// `$name` with gapless adjacency (atomic `dollar_ident`); `None` on
/// shape miss (the caller falls back to generic, which fails in
/// lowering like the grammar's committed `instruction`).
fn peek_dollar_var(toks: &[Tok], pos: usize) -> Option<(String, usize)> {
    match (toks.get(pos), toks.get(pos + 1)) {
        (Some(dollar), Some(name))
            if matches!(&dollar.kind, TokKind::Punct(VAR_SIGIL_CHAR))
                && name.joint
                && matches!(&name.kind, TokKind::Word(w) if is_ident_word(w)) =>
        {
            match &name.kind {
                TokKind::Word(w) => Some((w.clone(), 2)),
                _ => unreachable!(),
            }
        }
        _ => None,
    }
}

/// Skip statement-level newlines (multi-line `<...>` shapes ride
/// them into the body) before the next type token. Narrower than
/// `gap_nl` on purpose: comments keep failing here exactly like
/// single-line shapes, so only the separator moves.
fn skip_type_nl(toks: &[Tok], mut p: usize) -> usize {
    while matches!(toks.get(p).map(|t| &t.kind), Some(TokKind::Newline)) {
        p += 1;
    }
    p
}

/// Maximal `type_tag` match over toks (non-atomic: gaps free
/// everywhere): atoms with `<>` args, double-quoted string literal
/// atoms, `|` unions, `name?:` fields,
/// one `= literal` default tail per field, and a trailing `...`
/// extra-key marker where a field would start.
/// Returns the exclusive end index, or `None` on shape miss.
fn parse_type_shape(toks: &[Tok], pos: usize) -> Option<usize> {
    let mut p = parse_type_atom(toks, skip_type_nl(toks, pos))?;
    loop {
        let q = skip_type_nl(toks, p);
        if !matches!(toks.get(q).map(|t| &t.kind), Some(TokKind::Punct('|'))) {
            return Some(p);
        }
        p = parse_type_atom(toks, skip_type_nl(toks, q + 1))?;
    }
}

fn parse_type_atom(toks: &[Tok], pos: usize) -> Option<usize> {
    let pos = skip_type_nl(toks, pos);
    // Double-quoted string literal member (`"full"`): one atom of a
    // literal union, spelled exactly like the resolution spelling.
    if matches!(
        toks.get(pos).map(|t| &t.kind),
        Some(TokKind::Str { quote: '"', .. })
    ) {
        return Some(pos + 1);
    }
    match toks.get(pos).map(|t| &t.kind) {
        Some(TokKind::Word(w)) if is_upper_ident(w) => {}
        _ => return None,
    }
    let mut p = skip_type_nl(toks, pos + 1);
    // Qualified `ALIAS::NAME`: two colons plus a second uppercase word.
    // The renderer joins tokens joint-aware so the spelling keeps `::`.
    if matches!(toks.get(p).map(|t| &t.kind), Some(TokKind::Punct(':')))
        && matches!(toks.get(p + 1).map(|t| &t.kind), Some(TokKind::Punct(':')))
        && matches!(toks.get(p + 2).map(|t| &t.kind), Some(TokKind::Word(w)) if is_upper_ident(w))
    {
        p = skip_type_nl(toks, p + 3);
    }
    if matches!(toks.get(p).map(|t| &t.kind), Some(TokKind::Punct('<'))) {
        p = parse_type_args(toks, skip_type_nl(toks, p + 1))?;
        p = skip_type_nl(toks, p);
        if !matches!(toks.get(p).map(|t| &t.kind), Some(TokKind::Punct('>'))) {
            return None;
        }
        p += 1;
    }
    Some(p)
}

fn parse_type_args(toks: &[Tok], pos: usize) -> Option<usize> {
    let mut p = parse_type_field(toks, skip_type_nl(toks, pos))?;
    loop {
        let q = skip_type_nl(toks, p);
        if !matches!(toks.get(q).map(|t| &t.kind), Some(TokKind::Punct(','))) {
            return Some(p);
        }
        p = parse_type_field(toks, skip_type_nl(toks, q + 1))?;
    }
}

fn parse_type_field(toks: &[Tok], pos: usize) -> Option<usize> {
    let mut p = skip_type_nl(toks, pos);
    // Trailing `...` extra-key marker: three dot puncts where a field
    // would start. The renderer carries the raw dots through and the
    // spelling parser owns position validation, exactly like `ALIAS`
    // clauses below.
    {
        let d2 = skip_type_nl(toks, p + 1);
        let d3 = skip_type_nl(toks, d2 + 1);
        if matches!(toks.get(p).map(|t| &t.kind), Some(TokKind::Punct('.')))
            && matches!(toks.get(d2).map(|t| &t.kind), Some(TokKind::Punct('.')))
            && matches!(toks.get(d3).map(|t| &t.kind), Some(TokKind::Punct('.')))
        {
            return Some(d3 + 1);
        }
    }
    // Optional `name?:` prefix (lowercase names only, like the
    // grammar's `field_name`).
    if let Some(TokKind::Word(w)) = toks.get(p).map(|t| &t.kind)
        && is_lower_ident(w)
    {
        let mut q = skip_type_nl(toks, p + 1);
        if matches!(toks.get(q).map(|t| &t.kind), Some(TokKind::Punct('?'))) {
            q = skip_type_nl(toks, q + 1);
        }
        if matches!(toks.get(q).map(|t| &t.kind), Some(TokKind::Punct(':'))) {
            p = skip_type_nl(toks, q + 1);
        }
    }
    let mut p = parse_type_shape(toks, p)?;
    // Optional `ALIAS name` clauses (#310.5): one alternate CLI spelling
    // per field, but the matcher covers every consecutive clause so the
    // spelling parser owns arity (second ALIAS fails there naming both
    // names, never here as shape miss). The renderer carries raw tokens
    // through. Order is fixed: `TYPE [ALIAS alias]* [= default]`.
    loop {
        let q = skip_type_nl(toks, p);
        if !matches!(toks.get(q).map(|t| &t.kind), Some(TokKind::Word(w)) if w == crate::tag::ALIAS_KEYWORD)
        {
            break;
        }
        p = skip_type_nl(toks, q + 1);
        if matches!(toks.get(p).map(|t| &t.kind), Some(TokKind::Word(_))) {
            p = skip_type_nl(toks, p + 1);
        } else {
            break;
        }
    }
    // Optional `= ...` default tail: consume to the next field
    // delimiter (`,`, `>`, `|` at angle depth zero), tracking `<>`
    // so nested shapes ride along. Any spacing, any tokens:
    // literals, `$vars`, `env:` reads, calls. The spelling parser
    // owns literal validation, so non-literals fail there naming
    // the alias instead of missing here as unknown-command noise.
    let q = skip_type_nl(toks, p);
    if matches!(toks.get(q).map(|t| &t.kind), Some(TokKind::Punct('=')))
        && !matches!(toks.get(q + 1).map(|t| &t.kind), Some(TokKind::Punct('=')))
    {
        let mut r = skip_type_nl(toks, q + 1);
        let mut depth = 0usize;
        loop {
            match toks.get(r).map(|t| &t.kind) {
                Some(TokKind::Punct('<')) => {
                    depth += 1;
                    r = skip_type_nl(toks, r + 1);
                }
                Some(TokKind::Punct('>')) => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                    r = skip_type_nl(toks, r + 1);
                }
                Some(TokKind::Punct(',' | '|')) if depth == 0 => break,
                Some(_) => {
                    r += 1;
                }
                None => break,
            }
        }
        p = r;
    }
    Some(p)
}

/// Single (non-block) `IF`: condition plus then-block with an
/// opportunistic `ELSE` chain (a malformed `ELSE` stays for the
/// element loop, which fails it in lowering exactly like the
/// grammar). `None` on shape miss (missing/joint-agnostic block or
/// unclassified bad condition: generic fails it); classified
/// expression failures (unknown/ambiguous callees) and inline-block
/// failures propagate (blocks lower here, so their errors surface
/// directly).
fn parse_if_at(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    // Condition entry skips leading gap comments (`IF` uses `gap`).
    let mut lead = Cursor::expr(&toks[pos + 1..], stmt);
    lead.skip_gap();
    let mut cur = Cursor::expr(&toks[pos + 1 + lead.pos..], stmt);
    let cond = match parse_expr_checked(&mut cur, ctx) {
        Ok(expr) => expr,
        Err(e) if e.msg.starts_with("unsupported in parse_tokens") => return Err(e),
        // Classified failures (unknown/ambiguous callees) name the
        // culprit instead of missing to the generic IF hint: the head
        // is unambiguously `IF`, so there is no alternative parse.
        Err(e) if e.kind.is_some() => return Err(e),
        Err(_) => return Ok(None),
    };
    let cond_end = pos + 1 + lead.pos + cur.pos;
    // Then-block: any gap (`gap` zero-width), never a template.
    let then_brace = match toks.get(cond_end) {
        Some(t)
            if matches!(
                &t.kind,
                TokKind::Group {
                    delim: GroupDelim::Brace,
                    ..
                }
            ) && !is_template_brace(t) =>
        {
            t
        }
        _ => return Ok(None),
    };
    let then_inner = match &then_brace.kind {
        TokKind::Group { inner, .. } => inner.clone(),
        _ => unreachable!(),
    };
    let then_body = parse_body_steps(&then_inner, stmt, ctx, false)?;
    let mut p = cond_end + 1;
    // Gap comments between the blocks and `ELSE` vanish (merge
    // junctions contribute newlines, crossed like `blank*`).
    {
        let mut gcur = Cursor::expr(&toks[p..], stmt);
        gcur.skip_gap_nl();
        p += gcur.pos;
    }
    let mut else_ifs = Vec::new();
    let mut else_body = None;
    loop {
        // `ELSE IF cond block`: any gaps (non-atomic chain).
        let is_else_if = matches!(
            toks.get(p).map(|t| &t.kind),
            Some(TokKind::Word(w)) if w == KEYWORD_ELSE
        ) && matches!(
            toks.get(p + 1).map(|t| &t.kind),
            Some(TokKind::Word(w)) if w == KEYWORD_IF
        );
        if is_else_if {
            let mut ecur = Cursor::expr(&toks[p + 2..], stmt);
            ecur.skip_gap();
            let econd = match parse_expr_checked(&mut ecur, ctx) {
                Ok(expr) => expr,
                Err(e) if e.msg.starts_with("unsupported in parse_tokens") => return Err(e),
                // Same classified-error rule as the `IF` head above:
                // an `ELSE IF` with a resolvable-but-unknown callee
                // names it instead of silently dropping the branch.
                Err(e) if e.kind.is_some() => return Err(e),
                Err(_) => break,
            };
            let ebrace = p + 2 + ecur.pos;
            let eblock_ok = matches!(
                toks.get(ebrace).map(|t| &t.kind),
                Some(TokKind::Group {
                    delim: GroupDelim::Brace,
                    ..
                })
            ) && toks.get(ebrace).is_some_and(|t| !is_template_brace(t));
            if !eblock_ok {
                break;
            }
            let einner = match &toks[ebrace].kind {
                TokKind::Group { inner, .. } => inner.clone(),
                _ => unreachable!(),
            };
            let ebody = parse_body_steps(&einner, stmt, ctx, false)?;
            else_ifs.push((Box::new(econd), ebody));
            p = ebrace + 1;
            // Gap comments before a further `ELSE` vanish too
            // (merge junctions contribute newlines).
            {
                let mut gcur = Cursor::expr(&toks[p..], stmt);
                gcur.skip_gap_nl();
                p += gcur.pos;
            }
            continue;
        }
        // `ELSE block`: same opportunism (a bare `ELSE` stays for
        // the loop, failing in lowering like the grammar).
        let is_else = matches!(
            toks.get(p).map(|t| &t.kind),
            Some(TokKind::Word(w)) if w == KEYWORD_ELSE
        ) && matches!(
            toks.get(p + 1).map(|t| &t.kind),
            Some(TokKind::Group {
                delim: GroupDelim::Brace,
                ..
            })
        ) && toks.get(p + 1).is_some_and(|t| !is_template_brace(t));
        if !is_else {
            break;
        }
        let einner = match &toks[p + 1].kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        else_body = Some(parse_body_steps(&einner, stmt, ctx, false)?);
        p += 2;
        break;
    }
    let kind = StepKind::If {
        cond: Box::new(cond),
        then_body,
        else_ifs,
        else_body,
    };
    Ok(Some((kind, p - pos)))
}

/// Parse one `CASE` value list: comma-separated expressions up to (not
/// including) the arm body brace. Groups are atomic tokens, so commas
/// inside calls, lists, and maps never split. Returns the values plus
/// the token count consumed past the `CASE` word.
fn parse_case_values(
    toks: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<(Vec<Expr>, usize), TokenError> {
    let mut values = Vec::new();
    let mut p = 0;
    loop {
        let mut gcur = Cursor::expr(&toks[p..], stmt);
        gcur.skip_gap_nl();
        let start = p + gcur.pos;
        let mut vcur = Cursor::expr(&toks[start..], stmt);
        let value = match parse_expr_checked(&mut vcur, ctx) {
            Ok(expr) => expr,
            Err(e) if e.msg.starts_with("unsupported in parse_tokens") => return Err(e),
            Err(e) => return Err(e),
        };
        // A `{ ... }` block is never a case value: without this, a
        // missing `CASE` value consumes the arm body as a block
        // expression and fails downstream instead of naming the miss.
        if matches!(value, Expr::Block(_)) {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                line: 0,
                col: 0,
                msg: format!(
                    "{KEYWORD_SWITCH} {KEYWORD_CASE} requires a value or condition before '{{'"
                ),
                kind: None,
            });
        }
        values.push(value);
        p = start + vcur.pos;
        let mut gcur = Cursor::expr(&toks[p..], stmt);
        gcur.skip_gap_nl();
        p += gcur.pos;
        if matches!(toks.get(p).map(|t| &t.kind), Some(TokKind::Punct(','))) {
            p += 1;
            continue;
        }
        break;
    }
    Ok((values, p))
}

/// Parsed `SWITCH` arms: one value list plus body per `CASE`, with
/// an optional trailing `DEFAULT` body.
type SwitchArms = (Vec<(Vec<Expr>, Vec<Step>)>, Option<Vec<Step>>);

/// Parse the arms inside a `SWITCH` body brace: `CASE <values> { ... }`
/// arms plus an optional trailing `DEFAULT { ... }`. Hard errors once
/// committed (the `SWITCH` head is unambiguous): unknown words, empty
/// bodies, missing blocks, duplicate or non-trailing `DEFAULT`.
fn parse_switch_body(inner: &[Tok], stmt: usize, ctx: &ParseCtx) -> Result<SwitchArms, TokenError> {
    let err = |msg: String| TokenError {
        diagnostic: None,
        hint: None,
        stmt,
        line: 0,
        col: 0,
        msg,
        kind: None,
    };
    let mut cases: Vec<(Vec<Expr>, Vec<Step>)> = Vec::new();
    let mut default_body: Option<Vec<Step>> = None;
    let mut p = 0;
    loop {
        let mut gcur = Cursor::expr(&inner[p..], stmt);
        gcur.skip_gap_nl();
        p += gcur.pos;
        if p >= inner.len() {
            break;
        }
        let word = match &inner[p].kind {
            TokKind::Word(w) => w.clone(),
            _ => {
                return Err(err(format!(
                    "{KEYWORD_SWITCH} body must hold {KEYWORD_CASE} or {KEYWORD_DEFAULT} arms, e.g. `{KEYWORD_SWITCH} $cmd {{ {KEYWORD_CASE} \"a\" {{ {KEYWORD_ECHO} yes }} {KEYWORD_DEFAULT} {{ {KEYWORD_ECHO} no }} }}`"
                )));
            }
        };
        if word == KEYWORD_CASE {
            if default_body.is_some() {
                return Err(err(format!(
                    "{KEYWORD_SWITCH} {KEYWORD_DEFAULT} must be the last arm; no {KEYWORD_CASE} may follow it"
                )));
            }
            let (values, used) = parse_case_values(&inner[p + 1..], stmt, ctx)?;
            p += 1 + used;
            let mut bcur = Cursor::expr(&inner[p..], stmt);
            bcur.skip_gap_nl();
            p += bcur.pos;
            let arm_ok = matches!(
                inner.get(p).map(|t| &t.kind),
                Some(TokKind::Group {
                    delim: GroupDelim::Brace,
                    ..
                })
            ) && inner.get(p).is_some_and(|t| !is_template_brace(t));
            if !arm_ok {
                return Err(err(
                    "SWITCH CASE needs a braced block, e.g. `CASE \"a\", \"b\" { ECHO yes }`"
                        .to_string(),
                ));
            }
            let arm_inner = match &inner[p].kind {
                TokKind::Group { inner, .. } => inner.clone(),
                _ => unreachable!(),
            };
            let body = parse_body_steps(&arm_inner, stmt, ctx, false)?;
            cases.push((values, body));
            p += 1;
        } else if word == KEYWORD_DEFAULT {
            if default_body.is_some() {
                return Err(err(format!(
                    "{KEYWORD_SWITCH} allows only one {KEYWORD_DEFAULT} arm"
                )));
            }
            p += 1;
            let mut bcur = Cursor::expr(&inner[p..], stmt);
            bcur.skip_gap_nl();
            p += bcur.pos;
            let arm_ok = matches!(
                inner.get(p).map(|t| &t.kind),
                Some(TokKind::Group {
                    delim: GroupDelim::Brace,
                    ..
                })
            ) && inner.get(p).is_some_and(|t| !is_template_brace(t));
            if !arm_ok {
                return Err(err(
                    "SWITCH DEFAULT needs a braced block, e.g. `DEFAULT { ECHO fallback }`"
                        .to_string(),
                ));
            }
            let arm_inner = match &inner[p].kind {
                TokKind::Group { inner, .. } => inner.clone(),
                _ => unreachable!(),
            };
            default_body = Some(parse_body_steps(&arm_inner, stmt, ctx, false)?);
            p += 1;
        } else {
            return Err(err(format!(
                "{KEYWORD_SWITCH} body must hold {KEYWORD_CASE} or {KEYWORD_DEFAULT} arms, e.g. `{KEYWORD_SWITCH} $cmd {{ {KEYWORD_CASE} \"a\" {{ {KEYWORD_ECHO} yes }} {KEYWORD_DEFAULT} {{ {KEYWORD_ECHO} no }} }}`"
            )));
        }
    }
    if cases.is_empty() && default_body.is_none() {
        return Err(err(format!(
            "{KEYWORD_SWITCH} needs at least one {KEYWORD_CASE} or {KEYWORD_DEFAULT} arm"
        )));
    }
    Ok((cases, default_body))
}

/// `SWITCH [disc] { CASE v, ... { ... } ... [DEFAULT { ... }] }` or
/// bare `SWITCH { CASE <bool> { ... } ... }`. `None` on shape miss (no
/// outer brace: falls to generic, which fails it with the SWITCH hint);
/// classified expression failures propagate like `IF`, and arm errors
/// are hard (the head commits the shape).
fn parse_switch_at(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    // Bare head: gaps skipped like the discriminant entry below; the
    // token then opens the body brace, so no discriminant is parsed
    // (every `CASE` carries its own condition).
    let mut gap = Cursor::expr(&toks[pos + 1..], stmt);
    gap.skip_gap();
    let brace_pos = pos + 1 + gap.pos;
    let bare_head = matches!(
        toks.get(brace_pos).map(|t| &t.kind),
        Some(TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        })
    ) && toks.get(brace_pos).is_some_and(|t| !is_template_brace(t));
    let p: usize;
    let discriminant = if bare_head {
        p = brace_pos;
        None
    } else {
        // Discriminant entry reuses the skipped gaps above (`IF` uses
        // the same gap rule).
        let mut cur = Cursor::expr(&toks[brace_pos..], stmt);
        let disc = match parse_expr_checked(&mut cur, ctx) {
            Ok(expr) => expr,
            Err(e) if e.msg.starts_with("unsupported in parse_tokens") => return Err(e),
            // Same classified-error rule as the `IF` head above: the
            // head is unambiguous, so resolvable-but-unknown callees
            // name the culprit instead of the generic hint.
            Err(e) if e.kind.is_some() => return Err(e),
            Err(_) => return Ok(None),
        };
        p = brace_pos + cur.pos;
        Some(Box::new(disc))
    };
    let body_ok = matches!(
        toks.get(p).map(|t| &t.kind),
        Some(TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        })
    ) && toks.get(p).is_some_and(|t| !is_template_brace(t));
    if !body_ok {
        return Ok(None);
    }
    let inner = match &toks[p].kind {
        TokKind::Group { inner, .. } => inner.clone(),
        _ => unreachable!(),
    };
    let (cases, default_body) = parse_switch_body(&inner, stmt, ctx)?;
    let kind = StepKind::Switch {
        discriminant,
        cases,
        default_body,
    };
    Ok(Some((kind, p + 1 - pos)))
}

/// Single (non-block) `FOR`: `$var[: TYPE] (, $var[: TYPE])? IN
/// expr` plus block. Header shapes miss to generic (a third variable,
/// a missing block, a bad name all fail in lowering like the
/// grammar); completed headers validate counts and key types loudly.
/// Expression failures from inline blocks propagate (blocks lower
/// here); other expression failures miss (generic fails them like a
/// committed `instruction` would).
fn parse_for_at(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    let mut p = pos + 1;
    let mut idents = Vec::new();
    let mut types = Vec::new();
    // First `$var[: TYPE]` (gapless `$var`; gaps free elsewhere).
    let Some((var1, _)) = peek_dollar_var(toks, p) else {
        return Ok(None);
    };
    idents.push(var1);
    p += 2;
    let mut cur = Cursor::expr(&toks[p..], stmt);
    cur.skip_gap_nl();
    p += cur.pos;
    if matches!(toks.get(p).map(|t| &t.kind), Some(TokKind::Punct(':'))) {
        p += 1;
        let mut tcur = Cursor::expr(&toks[p..], stmt);
        tcur.skip_gap_nl();
        let tstart = p + tcur.pos;
        let Some(tend) = parse_type_shape(toks, tstart) else {
            return Ok(None);
        };
        // `render_type_region` canonicalizes (shared spelling).
        types.push(render_type_region(&toks[tstart..tend], stmt)?);
        p = tend;
    }
    // Optional `, $var2[: TYPE2]`.
    {
        let mut ccur = Cursor::expr(&toks[p..], stmt);
        ccur.skip_gap_nl();
        if matches!(
            ccur.toks.get(ccur.pos).map(|t| &t.kind),
            Some(TokKind::Punct(','))
        ) {
            ccur.pos += 1;
            ccur.skip_gap_nl();
            let base = p + ccur.pos;
            let Some((var2, _)) = peek_dollar_var(toks, base) else {
                return Ok(None);
            };
            idents.push(var2);
            let mut q = base + 2;
            let mut qcur = Cursor::expr(&toks[q..], stmt);
            qcur.skip_gap_nl();
            q += qcur.pos;
            if matches!(toks.get(q).map(|t| &t.kind), Some(TokKind::Punct(':'))) {
                q += 1;
                let mut tcur = Cursor::expr(&toks[q..], stmt);
                tcur.skip_gap_nl();
                let tstart = q + tcur.pos;
                let Some(tend) = parse_type_shape(toks, tstart) else {
                    return Ok(None);
                };
                types.push(render_type_region(&toks[tstart..tend], stmt)?);
                q = tend;
            }
            p = q;
        }
    }
    // `IN expr block`.
    {
        let mut icur = Cursor::expr(&toks[p..], stmt);
        icur.skip_gap_nl();
        if !matches!(
            icur.toks.get(icur.pos).map(|t| &t.kind),
            Some(TokKind::Word(w)) if w == KEYWORD_IN
        ) {
            return Ok(None);
        }
        icur.pos += 1;
        p += icur.pos;
    }
    let mut ecur = Cursor::expr(&toks[p..], stmt);
    ecur.skip_gap_nl();
    let in_expr = match parse_expr_checked(&mut ecur, ctx) {
        Ok(expr) => expr,
        Err(e) if e.msg.starts_with("unsupported in parse_tokens") => return Err(e),
        // Classified failures name the callee: `FOR ... IN` is
        // committed once the header matched this far.
        Err(e) if e.kind.is_some() => return Err(e),
        Err(_) => return Ok(None),
    };
    p += ecur.pos;
    let block_ok = matches!(
        toks.get(p).map(|t| &t.kind),
        Some(TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        })
    ) && toks.get(p).is_some_and(|t| !is_template_brace(t));
    if !block_ok {
        return Ok(None);
    }
    let inner = match &toks[p].kind {
        TokKind::Group { inner, .. } => inner.clone(),
        _ => unreachable!(),
    };
    let body = parse_body_steps(&inner, stmt, ctx, false)?;
    p += 1;
    if idents.len() != types.len() {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: format!(
                "FOR requires explicit types: FOR $item: TYPE IN <expr> (got {} vars, {} types)",
                idents.len(),
                types.len()
            ),
            line: 0,
            col: 0,
            kind: Some(ParseErrorKind::Validation {
                command: KEYWORD_FOR.to_string(),
            }),
        });
    }
    let (key_var, key_type, var, var_type) = match idents.len() {
        1 => (
            None,
            None,
            idents.into_iter().next().unwrap_or_default(),
            types.into_iter().next().unwrap_or_default(),
        ),
        2 => {
            let mut iv = idents.into_iter();
            let mut tv = types.into_iter();
            (
                Some(iv.next().unwrap_or_default()),
                Some(tv.next().unwrap_or_default()),
                iv.next().unwrap_or_default(),
                tv.next().unwrap_or_default(),
            )
        }
        _ => {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                msg: format!("{KEYWORD_FOR} requires one or two variables"),
                line: 0,
                col: 0,
                kind: Some(ParseErrorKind::Validation {
                    command: KEYWORD_FOR.to_string(),
                }),
            });
        }
    };
    if let Some(kt) = &key_type
        && kt != crate::TypeTag::String.name()
        && kt != crate::TypeTag::Int.name()
    {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: format!(
                "{KEYWORD_FOR} key variable must be {INT_TYPE_NAME} or {STRING_TYPE_NAME}, got {kt}"
            ),
            line: 0,
            col: 0,
            kind: Some(ParseErrorKind::Validation {
                command: KEYWORD_FOR.to_string(),
            }),
        });
    }
    let kind = StepKind::For {
        key_var,
        key_type,
        var,
        var_type,
        in_expr,
        body,
    };
    Ok(Some((kind, p - pos)))
}

/// Single (non-block) `WHILE`: condition plus block. `None` on
/// shape miss (missing block: generic fails it); classified
/// expression failures and inline-block failures propagate, other
/// expression failures miss (generic fails them like a committed
/// `instruction` would).
/// No leading gap-skip: `WHILE` takes `sep`, so a joint follower
/// never reaches here with a valid shape... (misses fall through
/// the same way regardless).
fn parse_while_single(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    let mut cur = Cursor::expr(&toks[pos + 1..], stmt);
    let cond = match parse_expr_checked(&mut cur, ctx) {
        Ok(expr) => expr,
        Err(e) if e.msg.starts_with("unsupported in parse_tokens") => return Err(e),
        // Same rule as `IF`: the head is unambiguous, so classified
        // failures name the culprit instead of the generic hint.
        Err(e) if e.kind.is_some() => return Err(e),
        Err(_) => return Ok(None),
    };
    let brace = pos + 1 + cur.pos;
    let block_ok = matches!(
        toks.get(brace).map(|t| &t.kind),
        Some(TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        })
    ) && toks.get(brace).is_some_and(|t| !is_template_brace(t));
    if !block_ok {
        return Ok(None);
    }
    let inner = match &toks[brace].kind {
        TokKind::Group { inner, .. } => inner.clone(),
        _ => unreachable!(),
    };
    let body = parse_body_steps(&inner, stmt, ctx, false)?;
    let kind = StepKind::While {
        cond: Box::new(cond),
        body,
    };
    Ok(Some((kind, brace + 1 - pos)))
}

/// Validated `FUNC` header shape: name, parameter list, return type,
/// and body block. Single owner for the header grammar, shared by
/// `parse_func_at` and `predeclare_forward_funcs` so the hoist set can
/// never admit what the real path rejects (or reject what it admits).
/// Returns the header plus tokens consumed; `None` on shape miss
/// (lowercase names, missing paren/colon/block all miss to generic,
/// probed). Content failures (bad params, missing return type, bad
/// trailing tokens) carry the bare diagnostic: `parse_func_at`
/// adorns it, pre-declaration drops it (silent skip, letting the main
/// pass own the error).
struct FuncHeader {
    name: String,
    params: Vec<crate::SpelledParam>,
    return_type: String,
    block: usize,
}

#[allow(clippy::too_many_lines)]
fn parse_func_header(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    keyword: &str,
) -> Result<Option<(FuncHeader, usize)>, String> {
    // Head word: `FUNC` (callers normalize `ASYNC FUNC` to `pos`
    // first, so the header shape stays prefix-free).
    if !matches!(toks.get(pos).map(|t| &t.kind), Some(TokKind::Word(w)) if w == KEYWORD_FUNC) {
        return Ok(None);
    }
    // Name: UPPERCASE ident (lowercase misses to generic, probed).
    let def_name = match toks.get(pos + 1).map(|t| &t.kind) {
        Some(TokKind::Word(w))
            if crate::resolve::check_func_ident(&lowering_ctx(stmt), w).is_ok() =>
        {
            w.clone()
        }
        _ => return Ok(None),
    };
    // Paren group at any gap (`gap` zero-width): params live inside
    // its inner tokens, parsed with `gap_nl` discipline (newlines ride
    // free like call args and generics, via the shared helper).
    let mut p = pos + 2;
    let paren_inner = match toks.get(p).map(|t| &t.kind) {
        Some(TokKind::Group {
            delim: GroupDelim::Paren,
            inner,
            ..
        }) => inner.clone(),
        _ => return Ok(None),
    };
    p += 1;
    let mut params = Vec::new();
    let mut seen_optional = false;
    {
        let mut pcur = Cursor::expr(&paren_inner, stmt);
        pcur.skip_gap_nl();
        if !pcur.done() {
            loop {
                let base = pcur.pos;
                let Some((pname, _)) = peek_dollar_var(&paren_inner, base) else {
                    return Err(format!(
                        "FUNC {def_name} params must be `$name: TYPE` separated by commas"
                    ));
                };
                pcur.pos = base + 2;
                pcur.skip_gap_nl();
                // Optional params carry `?` before the colon
                // (`$flag?: BOOL`); all params are otherwise required.
                let optional = pcur.eat_punct('?');
                pcur.skip_gap_nl();
                if !pcur.eat_punct(':') {
                    return Err(format!(
                        "FUNC {def_name} param `${pname}` needs `: TYPE` after the name"
                    ));
                }
                pcur.skip_gap_nl();
                let tstart = pcur.pos;
                let Some(tend) = parse_type_shape(&paren_inner, tstart) else {
                    let got = match paren_inner.get(tstart).map(|tok| &tok.kind) {
                        Some(TokKind::Word(word)) => format!("; got `{word}`"),
                        _ => String::new(),
                    };
                    return Err(format!(
                        "FUNC {def_name} param `${pname}` needs an uppercase type after `:` (e.g. STRING, INT, BOOL){got}"
                    ));
                };
                // Post-match the span holds words/puncts only, so the
                // shared renderer cannot fail; stay failed regardless.
                let ptype =
                    render_type_region(&paren_inner[tstart..tend], stmt).unwrap_or_default();
                if optional {
                    seen_optional = true;
                } else if seen_optional {
                    return Err(format!(
                        "FUNC {def_name} optional ? params must be trailing: `${pname}` follows an optional param"
                    ));
                }
                params.push(crate::SpelledParam {
                    name: pname,
                    type_spelling: ptype,
                    optional,
                });
                pcur.pos = tend;
                pcur.skip_gap_nl();
                if pcur.eat_punct(',') {
                    pcur.skip_gap_nl();
                    // Trailing comma misses (a param must follow).
                    if pcur.done() {
                        return Err(format!(
                            "FUNC {def_name} params must not end with a trailing comma"
                        ));
                    }
                    continue;
                }
                break;
            }
            // Trailing junk (including newlines) misses to generic.
            pcur.skip_gap_nl();
            if !pcur.done() {
                return Err(format!(
                    "FUNC {def_name} params must be `$name: TYPE` separated by commas"
                ));
            }
        }
    }
    // Mandatory return annotation: FUNC NAME(...): RET { ... }.
    // After paren group, require gap-optional colon then type shape.
    // Missing colon after matched name+parens is a hard parse error
    // (no legacy fallback). Non-block tails (neither colon nor brace)
    // miss to generic (probed FUNC FOO() ECHO hi).
    let is_colon = matches!(toks.get(p).map(|t| &t.kind), Some(TokKind::Punct(':')));
    if !is_colon {
        let is_brace = matches!(
            toks.get(p).map(|t| &t.kind),
            Some(TokKind::Group {
                delim: GroupDelim::Brace,
                ..
            })
        ) && toks.get(p).is_some_and(|t| !is_template_brace(t));
        if is_brace {
            return Err(format!(
                "{keyword} {def_name} requires a return type : TYPE (e.g. : VOID, : STRING)"
            ));
        }
        return Ok(None);
    }
    let Some(ret_end) = parse_type_shape(toks, p + 1) else {
        return Err(format!(
            "{keyword} {def_name} requires a return type : TYPE after ':'"
        ));
    };
    let return_type = render_type_region(&toks[p + 1..ret_end], stmt).map_err(|_| {
        format!("{keyword} {def_name} requires a return type : {KEYWORD_TYPE} after ':'")
    })?;
    let return_type = crate::canonicalize_spelling(&return_type);
    p = ret_end;
    // Block at any gap (never a template); missing blocks miss to
    // generic (probed FUNC FOO() ECHO hi).
    let block_ok = matches!(
        toks.get(p).map(|t| &t.kind),
        Some(TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        })
    ) && toks.get(p).is_some_and(|t| !is_template_brace(t));
    if !block_ok {
        return Ok(None);
    }
    Ok(Some((
        FuncHeader {
            name: def_name,
            params,
            return_type,
            block: p,
        },
        p + 1 - pos,
    )))
}

/// Single (non-block) `FUNC`: name, parenthesized params, block. The
/// shape parses purely first (misses fall to generic, declaring
/// nothing — the grammar only lowers matched pairs); then the name
/// declares in the enclosing scope before the body lowers (so
/// recursion resolves), and the body pushes a fresh scope.
/// Duplicates, reserved shadows, and parameter dupes fail loudly.
fn parse_func_at(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
    is_async: bool,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    let keyword = if is_async { "ASYNC FUNC" } else { KEYWORD_FUNC };
    let fail = |msg: String| TokenError {
        diagnostic: None,
        hint: None,
        stmt,
        msg,
        line: 0,
        col: 0,
        kind: Some(ParseErrorKind::Validation {
            command: KEYWORD_FUNC.to_string(),
        }),
    };
    // Phase 1 (pure shape) through the single header owner:
    // adorn content errors with the `FUNC` / `ASYNC FUNC` keyword,
    // miss to generic on shape miss exactly as before.
    let Some((header, used)) = parse_func_header(toks, pos, stmt, keyword).map_err(fail)? else {
        return Ok(None);
    };
    let FuncHeader {
        name: def_name,
        params,
        return_type,
        block: p,
    } = header;
    // Phase 2 (effects): reserved shadows and same-scope duplicates
    // fail at the definition line, verbatim.
    if ctx.reserved.contains(&def_name) || ctx.modules.reserved_base_names().contains(&def_name) {
        return Err(fail(format!(
            "FUNC {def_name} cannot shadow reserved function `{def_name}`"
        )));
    }
    if !ctx.declare_func(&def_name) {
        return Err(fail(format!(
            "duplicate function `{def_name}` in same scope"
        )));
    }
    let mut seen = HashSet::new();
    for param in &params {
        if !seen.insert(param.name.as_str()) {
            return Err(fail(format!(
                "FUNC {def_name} declares duplicate parameter ${}",
                param.name
            )));
        }
    }
    let inner = match &toks[p].kind {
        TokKind::Group { inner, .. } => inner.clone(),
        _ => unreachable!(),
    };
    let body = parse_body_steps(&inner, stmt, ctx, false)?;
    let kind = StepKind::FuncDef {
        name: def_name,
        params,
        return_type,
        is_async,
        body,
        docs: None,
    };
    Ok(Some((kind, used)))
}

/// `REMOTE` header bindings `[$var, env:KEY]` over a bracket
/// group's inner tokens: comma-separated, newlines and comments free
/// like `gap_nl`. `$`+name and `env`+`:`+key all ride gapless (the
/// enclosing rule is compound-atomic). Empty lists parse (probed);
/// anything else misses the shape (`None`: generic fails it like
/// the grammar's dropped optional).
#[allow(clippy::type_complexity)]
fn parse_remote_bindings(
    inner: &[Tok],
    stmt: usize,
    _ctx: &ParseCtx,
) -> Result<Option<(Vec<String>, Vec<String>)>, TokenError> {
    let _ = stmt;
    // Shared splitter: a trailing comma drops its empty final
    // segment there (see `split_top_commas`). Final trivia matches
    // the edge trim below: newlines and comment tokens.
    let parts = split_top_commas(inner, FinalTrivia::NewlinesAndComments);
    // An empty list (`[]`, whitespace/comment-only) holds no bindings.
    // The check reads the raw inner tokens, so a comma-only list
    // (`[,]`) keeps its empty segment and misses below.
    if inner
        .iter()
        .all(|t| matches!(&t.kind, TokKind::Newline | TokKind::Comment(_)))
    {
        return Ok(Some((Vec::new(), Vec::new())));
    }
    let mut vars = Vec::new();
    let mut env = Vec::new();
    for part in parts {
        // Edges admit gaps, newlines, and comments, like `gap_nl`.
        let mut part = part;
        while matches!(
            part.first().map(|t| &t.kind),
            Some(TokKind::Newline | TokKind::Comment(_))
        ) {
            part = &part[1..];
        }
        while matches!(
            part.last().map(|t| &t.kind),
            Some(TokKind::Newline | TokKind::Comment(_))
        ) {
            part = &part[..part.len() - 1];
        }
        // `$var` entries only: bare words are literal text, never
        // bindings.
        if matches!(
            part.first().map(|t| &t.kind),
            Some(TokKind::Punct(VAR_SIGIL_CHAR))
        ) && part.len() == 2
        {
            if part[1].joint
                && let TokKind::Word(w) = &part[1].kind
                && is_ident_word(w)
            {
                vars.push(w.clone());
                continue;
            }
            return Ok(None);
        }
        // `env:KEY`: gapless triple with an uppercase key.
        if part.len() == 3
            && matches!(&part[0].kind, TokKind::Word(w) if w == "env")
            && matches!(&part[1].kind, TokKind::Punct(':'))
            && part[1].joint
            && part[2].joint
        {
            if let TokKind::Word(k) = &part[2].kind
                && is_env_key(k)
            {
                env.push(k.clone());
                continue;
            }
            return Ok(None);
        }
        return Ok(None);
    }
    Ok(Some((vars, env)))
}

/// `IMPORT` statement at `pos` (#115): module form (`IMPORT MOD`,
/// `IMPORT [A, B]`), file form (`IMPORT "p" AS A`,
/// `IMPORT ["p" AS A]`), mixed/multi forms
/// (`IMPORT [STD, "p" AS A, "q" AS B]`, multi-line included), and
/// selective harvests (`IMPORT [[F, G FROM "p" (AS A)?]]`).
/// Returns module names plus `ImportFile`/`ImportFuncs` steps in source
/// order, plus tokens consumed (relative to `pos`), or `None` on shape
/// miss (generic lowering fails it like the grammar). Validation is
/// hard: unknown modules, bad names, collisions, templates, and remote
/// URLs fail here, and validated entries register immediately
/// (modules, aliases, and bare harvest names share the innermost
/// frames).
type ImportEntries = (Vec<String>, Vec<StepKind>);

fn parse_import_statement(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
    guarded: bool,
) -> Result<Option<(ImportEntries, usize)>, TokenError> {
    let fail = |msg: String| TokenError {
        diagnostic: None,
        hint: None,
        stmt,
        msg,
        line: 0,
        col: 0,
        kind: Some(ParseErrorKind::Validation {
            command: KEYWORD_IMPORT.to_string(),
        }),
    };
    let next = match toks.get(pos + 1) {
        // `sep` after `IMPORT`: joint followers miss.
        Some(t) if !t.joint => t,
        _ => return Ok(None),
    };
    // Parse entries first, validate in source order after.
    enum RawEntry {
        Module(String),
        File {
            path: String,
            alias: String,
        },
        From {
            func_names: Vec<String>,
            type_names: Vec<String>,
            path: String,
            alias: Option<String>,
        },
    }
    let mut raw: Vec<RawEntry> = Vec::new();
    let used;
    if matches!(
        &next.kind,
        TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        }
    ) {
        return Ok(None);
    }
    if let TokKind::Group {
        delim: GroupDelim::Bracket,
        inner,
        ..
    } = &next.kind
    {
        // Comma-separated entries, `ws` gaps (newlines ok inside and
        // around entries, comments MISS — `ws` admits neither).
        // Single-file multi-name harvests skip the split: in
        // `[TYPE A, TYPE B FROM "f"]` the first comma-part (`[TYPE A]`)
        // carries no FROM and is invalid alone, so the whole bracket
        // is one harvest (see `whole_file_harvest`).
        // Bare-multi hint: `[FOO, BAR FROM "f"]` reads FOO as a
        // module for back-compat (bare words stay modules in single
        // brackets). If that word is not a known module but a harvest
        // follows, fail fast naming the two valid spellings instead
        // of the misleading unknown-module error.
        if let Some(comment) = find_bracket_comment(inner) {
            let mut err = lower_err(
                stmt,
                ParseError::from_diagnostic(
                    ParseErrorKind::InvalidSyntax {
                        command: KEYWORD_IMPORT.to_string(),
                    },
                    dsl_diag::spelling_bracket_list_comment(KEYWORD_IMPORT),
                    &lowering_ctx(stmt),
                ),
            );
            err.line = comment.line;
            err.col = comment.col;
            return Err(err);
        }
        let whole = whole_file_harvest(inner);
        if whole.is_none()
            && let Some(word) = single_bare_first_part(inner)
            && !ctx.modules.modules.contains_key(word)
            && has_top_level_from_after_comma(inner)
        {
            return Err(fail(format!(
                "unknown module `{word}`; to harvest multiple names qualify each kind (`IMPORT [FUNC FOO, FUNC BAR FROM \"f\"]`)"
            )));
        }
        let mut parts: Vec<&[Tok]> = Vec::new();
        if whole.is_some() {
            parts.push(inner);
        } else {
            // Shared splitter: a trailing comma drops its empty
            // final segment there (see `split_top_commas`). Comment
            // tokens already hard-fail above (`find_bracket_comment`);
            // remaining punct comments stay content, so the final
            // trivia is newline-only like the dense filter below.
            parts = split_top_commas(inner, FinalTrivia::NewlinesOnly);
        }
        for part in parts {
            let dense: Vec<&Tok> = part
                .iter()
                .filter(|t| !matches!(&t.kind, TokKind::Newline))
                .collect();
            // `[[F, G FROM "path" (AS ALIAS)?]]`: selective function
            // harvest. Anything else bracketed here misses.
            if let [bracket] = dense.as_slice()
                && let TokKind::Group {
                    delim: GroupDelim::Bracket,
                    inner,
                    ..
                } = &bracket.kind
            {
                let Some(HarvestImport {
                    func_names,
                    type_names,
                    path,
                    alias,
                }) = parse_from_entry(inner)
                else {
                    return Ok(None);
                };
                raw.push(RawEntry::From {
                    func_names,
                    type_names,
                    path,
                    alias,
                });
                continue;
            }
            // `[F FROM "path" (AS ALIAS)?]`: single harvest without
            // inner brackets. The `FROM` keyword is the discriminant
            // (module and file parts never contain a top-level one);
            // multi-name harvests keep `[[F, G FROM ...]]` so the comma
            // stays grouped inside its own scope.
            if dense.len() >= 3 {
                let owned: Vec<Tok> = dense.iter().map(|t| (*t).clone()).collect();
                if let Some(HarvestImport {
                    func_names,
                    type_names,
                    path,
                    alias,
                }) = parse_from_entry(&owned)
                {
                    raw.push(RawEntry::From {
                        func_names,
                        type_names,
                        path,
                        alias,
                    });
                    continue;
                }
            }
            match dense.as_slice() {
                [tok] => match &tok.kind {
                    TokKind::Word(w) if is_upper_ident(w) => {
                        raw.push(RawEntry::Module(w.clone()));
                    }
                    _ => return Ok(None),
                },
                [path_tok, as_tok, alias_tok] if !as_tok.joint && !alias_tok.joint => {
                    let (
                        TokKind::Str { text, .. },
                        TokKind::Word(as_word),
                        TokKind::Word(alias_word),
                    ) = (&path_tok.kind, &as_tok.kind, &alias_tok.kind)
                    else {
                        return Ok(None);
                    };
                    if as_word != KEYWORD_AS {
                        return Ok(None);
                    }
                    raw.push(RawEntry::File {
                        path: text.clone(),
                        alias: alias_word.clone(),
                    });
                }
                _ => return Ok(None),
            }
        }
        if raw.is_empty() {
            return Ok(None);
        }
        used = 2;
    } else if let TokKind::Word(w) = &next.kind {
        // Bare `IMPORT MOD` (single module, probed).
        if !is_upper_ident(w) {
            return Ok(None);
        }
        raw.push(RawEntry::Module(w.clone()));
        used = 2;
    } else if let TokKind::Str { text, .. } = &next.kind {
        // Bare `IMPORT "path" AS ALIAS`.
        let (Some(as_tok), Some(alias_tok)) = (toks.get(pos + 2), toks.get(pos + 3)) else {
            return Ok(None);
        };
        if as_tok.joint || alias_tok.joint {
            return Ok(None);
        }
        let (TokKind::Word(as_word), TokKind::Word(alias_word)) = (&as_tok.kind, &alias_tok.kind)
        else {
            return Ok(None);
        };
        if as_word != KEYWORD_AS {
            return Ok(None);
        }
        raw.push(RawEntry::File {
            path: text.clone(),
            alias: alias_word.clone(),
        });
        used = 4;
    } else {
        return Ok(None);
    }
    // Validate in source order: unknown modules fail with the exact
    // backend message (sorted known list); file and harvest entries
    // validate hard (bad names, collisions, templates, remote URLs).
    let mut modules = Vec::new();
    let mut steps = Vec::new();
    for entry in raw {
        match entry {
            RawEntry::Module(module) => {
                if !ctx.modules.modules.contains_key(&module) {
                    let mut known: Vec<String> = ctx.modules.modules.keys().cloned().collect();
                    known.sort();
                    return Err(fail(format!(
                        "unknown module `{module}`; known modules: {}",
                        known.join(", ")
                    )));
                }
                ctx.import_into_frame(std::slice::from_ref(&module), false);
                modules.push(module);
            }
            RawEntry::File { path, alias } => {
                let (path, alias) =
                    validate_file_import(&path, &alias, ctx, guarded).map_err(fail)?;
                steps.push(StepKind::ImportFile { path, alias });
            }
            RawEntry::From {
                func_names,
                type_names,
                path,
                alias,
            } => {
                let HarvestImport {
                    func_names,
                    type_names,
                    path,
                    alias,
                } = validate_from_import(
                    &func_names,
                    &type_names,
                    &path,
                    alias.as_deref(),
                    ctx,
                    guarded,
                )
                .map_err(fail)?;
                steps.push(StepKind::ImportFuncs {
                    path,
                    alias,
                    func_names,
                    type_names,
                });
            }
        }
    }
    Ok(Some(((modules, steps), used)))
}

/// Single file import for value positions (#115): exactly one
/// `"path" AS ALIAS` entry and no modules. Anything else shaped like an
/// import is a hard error naming the restriction; shape misses return
/// `None` for the generic path.
fn parse_single_file_import(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(String, String, usize)>, TokenError> {
    let Some(((modules, mut kinds), used)) = parse_import_statement(toks, pos, stmt, ctx, false)?
    else {
        return Ok(None);
    };
    if !modules.is_empty() || !matches!(kinds.as_slice(), [StepKind::ImportFile { .. }]) {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: if !modules.is_empty()
                || kinds
                    .iter()
                    .any(|k| matches!(k, StepKind::ImportFuncs { .. }))
            {
                format!(
                    "{KEYWORD_IMPORT} here takes a single file import ({KEYWORD_IMPORT} [\"<path>\" AS <ALIAS>]); modules and function harvests stay at statement level"
                )
            } else {
                "IMPORT here takes a single file import (IMPORT [\"<path>\" AS <ALIAS>])"
                    .to_string()
            },
            line: 0,
            col: 0,
            kind: Some(ParseErrorKind::Validation {
                command: KEYWORD_IMPORT.to_string(),
            }),
        });
    }
    let Some(StepKind::ImportFile { path, alias }) = kinds.pop() else {
        unreachable!("length and variant checked above")
    };
    Ok(Some((path, alias, used)))
}

/// One `EXPORT` name: an uppercase word with an optional joint
/// `::UPPER` tail. Returns the name and tokens consumed, `Ok(None)`
/// on shape miss, or `Err` when a recognizable identifier carries
/// the wrong sigil (`CONST` requires `$`, `FUNC`/`TYPE` forbid it).
fn parse_export_name(
    toks: &[Tok],
    pos: usize,
    require_sigil: bool,
    stmt: usize,
) -> Result<Option<(String, usize)>, TokenError> {
    // Sigil rule: `EXPORT CONST $N` and `EXPORT CONST $LIB::V` require
    // the `$`, exactly like every other `CONST` read; `EXPORT FOO`,
    // `EXPORT TYPE T`, and qualified func forwards never take one.
    // Stored without the sigil; downstream matching (top-level tables,
    // harvest maps) is unchanged. `$` must ride gapless onto the
    // name, like every `$` read.
    let fail = |msg: String| TokenError {
        diagnostic: None,
        hint: None,
        stmt,
        line: 0,
        col: 0,
        kind: None,
        msg,
    };
    let offset = match toks.get(pos).map(|t| &t.kind) {
        Some(TokKind::Punct(VAR_SIGIL_CHAR)) if toks.get(pos + 1).is_some_and(|t| t.joint) => 1,
        Some(TokKind::Punct(VAR_SIGIL_CHAR)) => return Ok(None),
        _ => 0,
    };
    if require_sigil != (offset == 1) {
        let head = toks.get(pos + offset).map(|t| &t.kind);
        let recognizable = matches!(head, Some(TokKind::Word(w)) if is_upper_ident(w));
        if !recognizable {
            return Ok(None);
        }
        if require_sigil {
            return Err(fail(format!(
                "{KEYWORD_EXPORT} {KEYWORD_CONST} requires `$`: write {KEYWORD_EXPORT} {KEYWORD_CONST} $NAME (never bare)"
            )));
        } else {
            return Err(fail(format!(
                "{KEYWORD_EXPORT} {KEYWORD_FUNC} and {KEYWORD_EXPORT} {KEYWORD_TYPE} names never take `$`: write {KEYWORD_EXPORT} FOO"
            )));
        }
    }
    let head = match toks.get(pos + offset).map(|t| &t.kind) {
        Some(TokKind::Word(w)) if is_upper_ident(w) => w.clone(),
        _ => return Ok(None),
    };
    let mut name = head;
    let mut used = 1 + offset;
    // Greedy-prefix `::tail` (atomic, like the grammar): a valid
    // tail joins, an invalid one stays trailing (failing downstream
    // exactly like the grammar's committed prefix).
    if matches!(
        toks.get(pos + offset + 1).map(|t| &t.kind),
        Some(TokKind::Punct(':'))
    ) && toks.get(pos + offset + 1).is_some_and(|t| t.joint)
        && matches!(
            toks.get(pos + offset + 2).map(|t| &t.kind),
            Some(TokKind::Punct(':'))
        )
        && toks.get(pos + offset + 2).is_some_and(|t| t.joint)
        && let Some(TokKind::Word(tail)) = toks.get(pos + offset + 3).map(|t| &t.kind)
        && toks[pos + offset + 3].joint
        && is_upper_ident(tail)
    {
        name.push_str(MODULE_SEPARATOR);
        name.push_str(tail);
        used = 4 + offset;
    }
    Ok(Some((name, used)))
}

/// One selective harvest (`[[F, G FROM "path" (AS ALIAS)?]]`): the
/// wanted function and type names plus the path and optional alias.
/// Bare names are functions; `TYPE`/`FUNC` prefixes select the kind
/// explicitly (`[[TYPE PERSON, FUNC FOO, BAR FROM "path"]]`).
struct HarvestImport {
    func_names: Vec<String>,
    type_names: Vec<String>,
    path: String,
    alias: Option<String>,
}

/// One `[[F, G FROM "path" (AS ALIAS)?]]` entry: selective function
/// harvest with optional `TYPE`/`FUNC` qualifiers per name:
/// `[[TYPE PERSON, FUNC FOO, BAR FROM "path"]]`
/// (bare stays func for back-compat).
/// Returns the harvest, or `None` on shape miss (generic lowering fails
/// it). Name case is validated hard by the caller, like file aliases.
fn parse_from_entry(inner: &[Tok]) -> Option<HarvestImport> {
    let dense: Vec<&Tok> = inner
        .iter()
        .filter(|t| !matches!(&t.kind, TokKind::Newline))
        .collect();
    let from = dense
        .iter()
        .position(|t| matches!(&t.kind, TokKind::Word(w) if w == KEYWORD_FROM))?;
    if from == 0 {
        return None;
    }
    // Names: comma-separated entries, each `NAME` (func) or
    // `TYPE NAME` / `FUNC NAME` (explicit kind for clarity).
    let mut func_names = Vec::new();
    let mut type_names = Vec::new();
    let mut start = 0;
    let head = &dense[..from];
    // Local helper: classify one comma-separated part.
    fn classify_part(part: &[&Tok]) -> Option<(bool, String)> {
        match part {
            [tok] => {
                let TokKind::Word(w) = &tok.kind else {
                    return None;
                };
                Some((false, w.clone()))
            }
            // `TYPE NAME` / `FUNC NAME`: the name must be `sep` (gapped
            // from the kind); the kind may be joint to a preceding `[`
            // or `,` (no space required there), so only the name's joint
            // flag matters.
            [kind_tok, name_tok] if !name_tok.joint => {
                let (TokKind::Word(kind), TokKind::Word(name)) = (&kind_tok.kind, &name_tok.kind)
                else {
                    return None;
                };
                if kind == KEYWORD_TYPE {
                    Some((true, name.clone()))
                } else if kind == KEYWORD_FUNC {
                    Some((false, name.clone()))
                } else {
                    None
                }
            }
            _ => None,
        }
    }
    for (i, tok) in head.iter().enumerate() {
        if matches!(&tok.kind, TokKind::Punct(',')) {
            let part = &head[start..i];
            let (is_type, name) = classify_part(part)?;
            if is_type {
                type_names.push(name);
            } else {
                func_names.push(name);
            }
            start = i + 1;
        }
    }
    let part = &head[start..];
    let (is_type, name) = classify_part(part)?;
    if is_type {
        type_names.push(name);
    } else {
        func_names.push(name);
    }
    // Tail: `"path"` or bare `MODULE` with an optional gapped `AS ALIAS`.
    // Quoted is a file path (module fallback only when no file matches);
    // bare is a host module (no file probe ambiguity).
    let tail = &dense[from + 1..];
    let path_text = |tok: &Tok| match &tok.kind {
        TokKind::Str { text, .. } => Some(text.clone()),
        TokKind::Word(w) if is_upper_ident(w) => Some(w.clone()),
        _ => None,
    };
    match tail {
        [path_tok] => {
            let text = path_text(path_tok)?;
            Some(HarvestImport {
                func_names,
                type_names,
                path: text,
                alias: None,
            })
        }
        [path_tok, as_tok, alias_tok] if !as_tok.joint && !alias_tok.joint => {
            let text = path_text(path_tok)?;
            let (TokKind::Word(as_word), TokKind::Word(alias_word)) =
                (&as_tok.kind, &alias_tok.kind)
            else {
                return None;
            };
            if as_word != KEYWORD_AS {
                return None;
            }
            Some(HarvestImport {
                func_names,
                type_names,
                path: text,
                alias: Some(alias_word.clone()),
            })
        }
        _ => None,
    }
}

/// First comma-part of a bracket when it is exactly one bare
/// uppercase word: the back-compat module reading. Anything else
/// (prefixed names, groups, multiple words) is not a bare module.
fn single_bare_first_part(inner: &[Tok]) -> Option<&str> {
    let end = inner
        .iter()
        .position(|t| matches!(&t.kind, TokKind::Punct(',')))
        .unwrap_or(inner.len());
    let mut words = inner[..end]
        .iter()
        .filter(|t| !matches!(&t.kind, TokKind::Newline));
    match (words.next(), words.next()) {
        (Some(tok), None) => match &tok.kind {
            TokKind::Word(w) if is_upper_ident(w) => Some(w.as_str()),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a top-level `FROM` follows the first top-level comma:
/// distinguishes a module-plus-harvest entry (`[STD, T FROM "f"]`)
/// from a bare word the author meant as a harvest name.
fn has_top_level_from_after_comma(inner: &[Tok]) -> bool {
    let mut seen_comma = false;
    for tok in inner {
        match &tok.kind {
            TokKind::Punct(',') => seen_comma = true,
            TokKind::Word(w) if seen_comma && w == KEYWORD_FROM => return true,
            _ => {}
        }
    }
    false
}

/// Whole-bracket single-file harvest (`[TYPE A, TYPE B FROM "f"]`):
/// the comma-split would orphan `[TYPE A]` (no FROM, invalid alone),
/// so the entire bracket parses as one harvest. Only explicitly
/// prefixed names qualify: a bare word keeps its legacy module
/// reading, so `[STD, TYPE T FROM "f"]` still splits into a module
/// plus a harvest instead of harvesting STD as a function.
fn whole_file_harvest(inner: &[Tok]) -> Option<HarvestImport> {
    let owned: Vec<Tok> = inner.to_vec();
    let harvest = parse_from_entry(&owned)?;
    let dense: Vec<&Tok> = inner
        .iter()
        .filter(|t| !matches!(&t.kind, TokKind::Newline))
        .collect();
    let from = dense
        .iter()
        .position(|t| matches!(&t.kind, TokKind::Word(w) if w == KEYWORD_FROM))?;
    let mut start = 0;
    for (i, tok) in dense[..from].iter().enumerate() {
        if matches!(&tok.kind, TokKind::Punct(',')) {
            if !is_prefixed_name(&dense[start..i]) {
                return None;
            }
            start = i + 1;
        }
    }
    if !is_prefixed_name(&dense[start..from]) {
        return None;
    }
    Some(harvest)
}

/// One explicitly prefixed name (`TYPE NAME` / `FUNC NAME`): the name
/// stays gapped from its kind; the kind may joint to `[` or `,`.
fn is_prefixed_name(part: &[&Tok]) -> bool {
    match part {
        [kind_tok, name_tok] if !name_tok.joint => {
            matches!(
                (&kind_tok.kind, &name_tok.kind),
                (
                    TokKind::Word(kind),
                    TokKind::Word(_)
                ) if kind == KEYWORD_TYPE || kind == KEYWORD_FUNC
            )
        }
        _ => false,
    }
}

/// Validate an `IMPORT` alias: hard errors (never shape misses) plus
/// registration into the innermost import frame. Same-frame duplicates
/// reject, unless the new import and every visible same-alias entry
/// are guard-gated: an unguarded duplicate always collides at runtime
/// (probable typo, fail fast), while guarded duplicates may be
/// platform branches whose disjointness the static pass decides.
fn validate_import_alias(alias: &str, ctx: &ParseCtx, guarded: bool) -> Result<String, String> {
    if !is_upper_ident(alias) {
        return Err(format!(
            "IMPORT alias must be UPPERCASE (ASCII_ALPHA_UPPER, digits, _), got `{alias}`"
        ));
    }
    if ctx.modules.modules.contains_key(alias) {
        return Err(format!(
            "IMPORT alias `{alias}` collides with module `{alias}`"
        ));
    }
    let flags = ctx.import_guard_flags(alias);
    if !flags.is_empty() && (!guarded || flags.iter().any(|g| !g)) {
        return Err(format!("duplicate {KEYWORD_IMPORT} alias `{alias}`"));
    }
    ctx.import_into_frame(std::slice::from_ref(&alias.to_string()), guarded);
    Ok(alias.to_string())
}

/// Validate an `IMPORT` path: hard errors, never shape misses.
fn validate_import_path(path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Err(format!("{KEYWORD_IMPORT} path must not be empty"));
    }
    if path.contains("{{") {
        return Err(format!(
            "{KEYWORD_IMPORT} path must be a literal string (no {{{{ }}}} templates)"
        ));
    }
    if path.contains("://") {
        return Err(
            "remote imports are deferred to #270 (net: Run scripts from a remote URL)".to_string(),
        );
    }
    Ok(path.to_string())
}

/// Validate a file-import path/alias pair: hard errors (never shape
/// misses) plus alias registration into the innermost import frame.
/// `guarded` marks a guard-gated statement, relaxing the same-frame
/// duplicate gate for platform branches (see `validate_import_alias`).
fn validate_file_import(
    path: &str,
    alias: &str,
    ctx: &ParseCtx,
    guarded: bool,
) -> Result<(String, String), String> {
    let alias = validate_import_alias(alias, ctx, guarded)?;
    let path = validate_import_path(path)?;
    Ok((path, alias))
}

/// Validate a `[[F, G FROM "path" (AS ALIAS)?]]` entry: hard errors
/// (never shape misses). Bare func names declare into the innermost
/// `FUNC` frame so calls resolve statically; the runtime defines them
/// (and fails unknown names there). Type names need no func-frame
/// declaration (types resolve through the global type directory);
/// the runtime validates them against the file's `EXPORT TYPE` list.
/// An alias registers like a file import.
fn validate_from_import(
    func_names: &[String],
    type_names: &[String],
    path: &str,
    alias: Option<&str>,
    ctx: &ParseCtx,
    guarded: bool,
) -> Result<HarvestImport, String> {
    let path = validate_import_path(path)?;
    let mut out_func_names = Vec::with_capacity(func_names.len());
    for name in func_names {
        if !is_upper_ident(name) {
            return Err(format!(
                "IMPORT function names must be UPPERCASE (ASCII_ALPHA_UPPER, digits, _), got `{name}`"
            ));
        }
        if ctx.reserved.contains(name) {
            return Err(format!("cannot shadow reserved function `{name}`"));
        }
        out_func_names.push(name.clone());
    }
    let mut out_type_names = Vec::with_capacity(type_names.len());
    for name in type_names {
        if !is_upper_ident(name) {
            return Err(format!(
                "IMPORT type names must be UPPERCASE (ASCII_ALPHA_UPPER, digits, _), got `{name}`"
            ));
        }
        out_type_names.push(name.clone());
    }
    if out_func_names.is_empty() && out_type_names.is_empty() {
        return Err(format!(
            "{KEYWORD_IMPORT} harvest needs at least one function or type name"
        ));
    }
    if let Some(alias) = alias {
        let alias = validate_import_alias(alias, ctx, guarded)?;
        Ok(HarvestImport {
            func_names: out_func_names,
            type_names: out_type_names,
            path,
            alias: Some(alias),
        })
    } else {
        for name in &out_func_names {
            if !ctx.declare_func(name) {
                return Err(format!("duplicate function `{name}` in same scope"));
            }
        }
        // Type harvests without alias land bare in the global type
        // directory: duplicates across files fail at import time
        // (different targets), not at parse time (targets need IO).
        Ok(HarvestImport {
            func_names: out_func_names,
            type_names: out_type_names,
            path,
            alias: None,
        })
    }
}

/// One `EXPORT ...` name list: function, type, and const names in
/// source order. Bare names are functions; explicit `TYPE`/`FUNC`/
/// `CONST` prefixes select the kind.
struct ExportNames {
    func_names: Vec<String>,
    type_names: Vec<String>,
    const_names: Vec<String>,
}

/// `EXPORT ...` names at `pos`: bracket list (strict, `ws` gaps:
/// newlines ok, comments miss) or a bare greedy-prefix name.
/// Supports explicit `TYPE`/`FUNC`/`CONST` qualifiers for clarity:
/// `EXPORT TYPE FOO`, `EXPORT FUNC FOO`, `EXPORT CONST $FOO`,
/// plus mixed `EXPORT [TYPE A, FUNC B, CONST $C, D]` (bare stays func).
/// Returns the name lists plus tokens consumed, `Ok(None)` on shape
/// miss (generic fails it in lowering like the grammar), or `Err`
/// when a recognizable name carries the wrong sigil. Recording and
/// duplicate checks live with the caller (they need the guard and
/// level context).
fn parse_export_at(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
) -> Result<Option<(ExportNames, usize)>, TokenError> {
    let next = match toks.get(pos + 1) {
        // `sep` after `EXPORT`: joint followers miss.
        Some(t) if !t.joint => t,
        _ => return Ok(None),
    };
    // Explicit `EXPORT TYPE ...`, `EXPORT FUNC ...`, or
    // `EXPORT CONST ...` prefix.
    if let TokKind::Word(w) = &next.kind
        && (w == KEYWORD_TYPE || w == KEYWORD_FUNC || w == KEYWORD_CONST)
    {
        let kind = w.as_str();
        let after = match toks.get(pos + 2) {
            Some(t) if !t.joint => t,
            _ => return Ok(None),
        };
        if let TokKind::Group {
            delim: GroupDelim::Bracket,
            inner,
            ..
        } = &after.kind
        {
            if let Some(comment) = find_bracket_comment(inner) {
                let mut err = lower_err(
                    stmt,
                    ParseError::from_diagnostic(
                        ParseErrorKind::InvalidSyntax {
                            command: KEYWORD_EXPORT.to_string(),
                        },
                        dsl_diag::spelling_bracket_list_comment(KEYWORD_EXPORT),
                        &lowering_ctx(stmt),
                    ),
                );
                err.line = comment.line;
                err.col = comment.col;
                return Err(err);
            }
            let mut func_names = Vec::new();
            let mut type_names = Vec::new();
            let mut const_names = Vec::new();
            for part in split_bracket_entries(inner) {
                let part = trim_export_part(part);
                let require_sigil = kind == KEYWORD_CONST;
                let Some((name, used)) = parse_export_name(part, 0, require_sigil, stmt)? else {
                    return Ok(None);
                };
                if used != part.len() {
                    return Ok(None);
                }
                match kind {
                    k if k == KEYWORD_TYPE => type_names.push(name),
                    k if k == KEYWORD_CONST => const_names.push(name),
                    _ => func_names.push(name),
                }
            }
            if func_names.is_empty() && type_names.is_empty() && const_names.is_empty() {
                return Ok(None);
            }
            return Ok(Some((
                ExportNames {
                    func_names,
                    type_names,
                    const_names,
                },
                3,
            )));
        }
        if matches!(&after.kind, TokKind::Group { .. }) {
            return Ok(None);
        }
        let require_sigil = kind == KEYWORD_CONST;
        let Some((name, used)) = parse_export_name(toks, pos + 2, require_sigil, stmt)? else {
            return Ok(None);
        };
        // Bare name after TYPE/FUNC/CONST prefix must consume exactly
        // one name; trailing loops stay outside like the unprefixed
        // case. `used` counts from pos+2, so 1 name is valid.
        if used == 0 {
            return Ok(None);
        }
        return Ok(Some((
            match kind {
                k if k == KEYWORD_TYPE => ExportNames {
                    func_names: Vec::new(),
                    type_names: vec![name],
                    const_names: Vec::new(),
                },
                k if k == KEYWORD_CONST => ExportNames {
                    func_names: Vec::new(),
                    type_names: Vec::new(),
                    const_names: vec![name],
                },
                _ => ExportNames {
                    func_names: vec![name],
                    type_names: Vec::new(),
                    const_names: Vec::new(),
                },
            },
            2 + used,
        )));
    }
    if let TokKind::Group {
        delim: GroupDelim::Bracket,
        inner,
        ..
    } = &next.kind
    {
        if let Some(comment) = find_bracket_comment(inner) {
            let mut err = lower_err(
                stmt,
                ParseError::from_diagnostic(
                    ParseErrorKind::InvalidSyntax {
                        command: KEYWORD_EXPORT.to_string(),
                    },
                    dsl_diag::spelling_bracket_list_comment(KEYWORD_EXPORT),
                    &lowering_ctx(stmt),
                ),
            );
            err.line = comment.line;
            err.col = comment.col;
            return Err(err);
        }
        let mut func_names = Vec::new();
        let mut type_names = Vec::new();
        let mut const_names = Vec::new();
        for part in split_bracket_entries(inner) {
            let part = trim_export_part(part);
            let (kind, rest) = split_export_prefix(part);
            let is_const = matches!(&kind, TokKind::Word(w) if w == KEYWORD_CONST);
            let is_type = matches!(&kind, TokKind::Word(w) if w == KEYWORD_TYPE);
            // Exactly one name per entry (entries never trail).
            let Some((name, used)) = parse_export_name(rest, 0, is_const, stmt)? else {
                return Ok(None);
            };
            if used != rest.len() {
                return Ok(None);
            }
            if is_const {
                const_names.push(name);
            } else if is_type {
                type_names.push(name);
            } else {
                func_names.push(name);
            }
        }
        if func_names.is_empty() && type_names.is_empty() && const_names.is_empty() {
            return Ok(None);
        }
        return Ok(Some((
            ExportNames {
                func_names,
                type_names,
                const_names,
            },
            2,
        )));
    }
    if matches!(&next.kind, TokKind::Group { .. }) {
        return Ok(None);
    }
    // Bare name (greedy `::` prefix; trailing loops outside). Bare
    // stays func for back-compat; `TYPE`/`FUNC` prefix selects above.
    // Func names never take `$`: `EXPORT $X` errors inside
    // `parse_export_name`, exactly like a `$`-less read elsewhere.
    match parse_export_name(toks, pos + 1, false, stmt)? {
        Some((name, used)) => Ok(Some((
            ExportNames {
                func_names: vec![name],
                type_names: Vec::new(),
                const_names: Vec::new(),
            },
            1 + used,
        ))),
        None => Ok(None),
    }
}

/// Trim leading/trailing newlines around one `EXPORT` bracket entry.
/// Single owner so the explicit-prefix and mixed-list loops cannot
/// drift on trailing-comma handling.
fn trim_export_part(part: &[Tok]) -> &[Tok] {
    let mut part = part;
    while matches!(part.first().map(|t| &t.kind), Some(TokKind::Newline)) {
        part = &part[1..];
    }
    while matches!(part.last().map(|t| &t.kind), Some(TokKind::Newline)) {
        part = &part[..part.len() - 1];
    }
    part
}

/// Split one mixed-list `EXPORT` entry into its kind prefix and name
/// slice. `TYPE`/`FUNC`/`CONST` plus a gapped name selects the kind;
/// anything else defaults to `FUNC`. Single owner so both bracket
/// loops agree on prefix parsing.
fn split_export_prefix(part: &[Tok]) -> (TokKind, &[Tok]) {
    // Optional per-entry `TYPE`/`FUNC`/`CONST` prefix for mixed
    // lists: `EXPORT [TYPE A, FUNC B, CONST $C, D]` (bare stays
    // func, `CONST` entries require `$`). The name must be `sep`
    // from the prefix; the prefix itself may be joint to a
    // preceding `[` or `,`, so only the name's joint flag matters.
    match part {
        [first, second, ..]
            if matches!(&first.kind, TokKind::Word(w) if w == KEYWORD_TYPE || w == KEYWORD_FUNC || w == KEYWORD_CONST)
                && !second.joint =>
        {
            (first.kind.clone(), &part[1..])
        }
        _ => (TokKind::Word(KEYWORD_FUNC.to_string()), part),
    }
}

/// Split bracket inner tokens on top-level commas, preserving entries
/// for per-entry `TYPE`/`FUNC` handling. Newlines trim at the caller.
/// Delegates to the shared splitter, so the trailing-comma rule
/// (final trivia-only segment dropped) lives there alone.
fn split_bracket_entries(inner: &[Tok]) -> Vec<&[Tok]> {
    // Comment tokens already hard-fail at the EXPORT call sites
    // (`find_bracket_comment`); punct comments stay content, so the
    // final trivia is newline-only, matching `trim_export_part`.
    split_top_commas(inner, FinalTrivia::NewlinesOnly)
}

/// First comment token inside a bracket name list, if any. Single
/// owner for the shared `IMPORT`/`EXPORT` bracket rule (newlines ok,
/// comments miss): every bracket-list entry loop consults this
/// before treating the list as a shape miss, so the failure names
/// and points at the comment instead of falling through to the
/// generic statement error. Recurses into nested groups so
/// selective-harvest `[[...]]` entries report the same way through
/// the one key. Callers stamp the returned token's coordinates onto
/// the error (`stamp_pos` never overwrites real positions).
fn find_bracket_comment(inner: &[Tok]) -> Option<&Tok> {
    inner.iter().find_map(|t| match &t.kind {
        TokKind::Comment(_) => Some(t),
        TokKind::Group { inner, .. } => find_bracket_comment(inner),
        _ => None,
    })
}

/// `TYPE NAME = SHAPE` at `pos`: uppercase name, single `=`, maximal
/// type-tag shape canonicalized through the shared spelling.
/// Returns the alias plus tokens consumed, or `None` on shape miss
/// (generic fails it in lowering like the grammar).
fn parse_type_stmt_at(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    let name = match toks.get(pos + 1).map(|t| &t.kind) {
        Some(TokKind::Word(w)) if is_upper_ident(w) => w.clone(),
        _ => return Ok(None),
    };
    // Single `=` at any gap (`gap` zero-width); `==` misses.
    if !matches!(
        toks.get(pos + 2).map(|t| &t.kind),
        Some(TokKind::Punct('='))
    ) {
        return Ok(None);
    }
    if matches!(
        toks.get(pos + 3).map(|t| &t.kind),
        Some(TokKind::Punct('='))
    ) {
        return Ok(None);
    }
    let Some(end) = parse_type_shape(toks, pos + 3) else {
        return Ok(None);
    };
    // Post-match the span holds words, puncts, and default literals
    // only, so the shared renderer cannot fail; stay failed regardless.
    let target = render_type_region(&toks[pos + 3..end], stmt).unwrap_or_default();
    Ok(Some((StepKind::TypeAlias { name, target }, end - pos)))
}

/// Single (non-block) `REMOTE`: target, optional bindings, block.
/// The target reads a maximal joint run in the grammar's superset
/// charset (misses fall to generic); strict validity fails loudly
/// with the exact backend message. Bindings miss to generic;
/// empty/missing bodies and nesting violations fail loudly.
fn parse_remote_single(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    let fail = |msg: String| TokenError {
        diagnostic: None,
        hint: None,
        stmt,
        msg,
        line: 0,
        col: 0,
        kind: Some(ParseErrorKind::Validation {
            command: KEYWORD_REMOTE.to_string(),
        }),
    };
    // Target: joint run in the superset charset (alnum/`_`/`-`/`.`/`:`).
    // Anything else (joint or not) ends the run; an empty run misses
    // to generic. (`sep` needs no explicit check: a joint `(` is a
    // call routed before this ever runs, and anything unparseable
    // misses the same way.)
    let mut target = String::new();
    let mut p = pos + 1;
    while let Some(t) = toks.get(p) {
        if !t.joint && !target.is_empty() {
            break;
        }
        match &t.kind {
            TokKind::Word(w)
                if w.chars().all(|c| {
                    c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' || c == ':'
                }) =>
            {
                // Words arrive whole from the lexer; a bad word ends
                // the run (never partially appends), like the grammar.
                target.push_str(w);
                p += 1;
            }
            TokKind::Punct(c)
                if matches!(c, '_' | '-' | '.' | ':') && (target.is_empty() || t.joint) =>
            {
                target.push(*c);
                p += 1;
            }
            _ => break,
        }
    }
    if target.is_empty() {
        return Ok(None);
    }
    if !crate::commands::is_valid_remote_target(&target) {
        return Err(fail(format!(
            "invalid REMOTE target `{target}`: start alphanumeric, then alphanumeric, `_`, or `-`, max 64 chars, never SNAPSHOT, LOCAL, CACHE, SYSTEM, or REMOTE"
        )));
    }
    // Optional bindings `[$var, env:KEY]` at any gap (even joint,
    // probed); malformed bindings miss the whole shape to generic.
    let mut vars = Vec::new();
    let mut env = Vec::new();
    if let Some(bracket) = toks.get(p)
        && matches!(
            &bracket.kind,
            TokKind::Group {
                delim: GroupDelim::Bracket,
                ..
            }
        )
    {
        let inner = match &bracket.kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        match parse_remote_bindings(&inner, stmt, ctx)? {
            Some((v, e)) => {
                vars = v;
                env = e;
            }
            None => return Ok(None),
        }
        p += 1;
    }
    // Block required (any gap, never a template); missing blocks
    // miss to generic.
    let block_ok = matches!(
        toks.get(p).map(|t| &t.kind),
        Some(TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        })
    ) && toks.get(p).is_some_and(|t| !is_template_brace(t));
    if !block_ok {
        return Ok(None);
    }
    let inner = match &toks[p].kind {
        TokKind::Group { inner, .. } => inner.clone(),
        _ => unreachable!(),
    };
    let body = parse_body_steps(&inner, stmt, ctx, false)?;
    p += 1;
    if body.is_empty() {
        return Err(fail(format!(
            "{KEYWORD_REMOTE} requires a non-empty braced block"
        )));
    }
    if crate::commands::contains_remote_block(&body) {
        return Err(fail(format!(
            "REMOTE blocks cannot nest (target `{target}` contains another REMOTE block)"
        )));
    }
    if body
        .iter()
        .any(|s| crate::commands::contains_inherit_env(&s.kind))
    {
        return Err(fail(format!(
            "{KEYWORD_INHERIT_ENV} cannot appear inside a {KEYWORD_REMOTE} block: the guest inherits its own process environment"
        )));
    }
    // Outer-function containment (same rule as the shared remote
    // validators): body calls resolving to visible
    // outer `SCRIPT` defs (without same-body definitions) fail.
    {
        let mut inner_defs = HashSet::new();
        let mut calls = Vec::new();
        crate::commands::collect_remote_body_symbols(&body, &mut inner_defs, &mut calls);
        let outer_defs: HashSet<String> = ctx.funcs.borrow().iter().flatten().cloned().collect();
        for call in &calls {
            let bare = crate::constants::base_name(call);
            let is_script_call = match crate::constants::split_qualified(call) {
                Some((module, _)) => module == crate::constants::SCRIPT_MODULE_NAME,
                None => true,
            };
            if is_script_call && outer_defs.contains(bare) && !inner_defs.contains(bare) {
                return Err(fail(format!(
                    "REMOTE '{target}' calls outer function '{bare}' (functions must be defined inside the block)"
                )));
            }
        }
    }
    Ok(Some((
        StepKind::RemoteBlock {
            target,
            vars,
            env,
            body,
        },
        p - pos,
    )))
}
// ---- LET/SET/RETURN + expressions ----
// Expression tiers over [`Tok`] implement the precedence chain
// (or > and > comparison > ordering > add > mul > unary > atom);
// arithmetic/comparison lowering runs through the shared constructors
// (`make_arith`, `make_compare`, `apply_unary_neg`), so folding, RPN
// compilation, and overflow behavior are identical by construction,
// never re-derived.

/// Eat a one- or two-char operator: single puncts match directly;
/// pairs (`==`, `!=`, `<=`, `>=`, `&&`, `||`, `::`) require a joint
/// second punct. Gaps and ridden continuation newlines skip before
/// every operator, so a condition may wrap before its operator.
fn eat_op(cur: &mut Cursor, first: char, second: Option<char>) -> bool {
    cur.skip_gap_nl();
    let (a, b) = match (cur.toks.get(cur.pos), cur.toks.get(cur.pos + 1)) {
        (Some(a), b) => (a, b),
        _ => return false,
    };
    if !matches!(&a.kind, TokKind::Punct(c) if *c == first) {
        return false;
    }
    match second {
        None => {
            cur.pos += 1;
            true
        }
        Some(c2) => match b {
            Some(t) if t.joint && matches!(&t.kind, TokKind::Punct(c) if *c == c2) => {
                cur.pos += 2;
                true
            }
            _ => false,
        },
    }
}

/// Dummy span for the shared lowering constructors: v2 owns no source
/// positions yet, so only success values (span-free) participate in
/// parity; failures surface through [`TokenError`] text.
fn lowering_ctx(stmt: usize) -> SpanContext<'static> {
    let _ = stmt;
    SpanContext::line_only(0)
}

fn parse_expr_or(cur: &mut Cursor, ctx: &ParseCtx) -> Result<Expr, TokenError> {
    let mut left = parse_expr_and(cur, ctx)?;
    while eat_op(cur, '|', Some('|')) {
        cur.skip_gap_nl();
        let right = parse_expr_and(cur, ctx)?;
        // No folding, no boundary checks: unfused literal runs stay
        // literal here.
        left = Expr::Logical {
            op: LogicalOp::Or,
            left: Box::new(left),
            right: Box::new(right),
        };
    }
    Ok(left)
}

fn parse_expr_and(cur: &mut Cursor, ctx: &ParseCtx) -> Result<Expr, TokenError> {
    let mut left = parse_expr_cmp(cur, ctx)?;
    while eat_op(cur, '&', Some('&')) {
        cur.skip_gap_nl();
        let right = parse_expr_cmp(cur, ctx)?;
        reject_boundary(&lowering_ctx(cur.stmt), &left).map_err(|e| cur.err(e.to_string()))?;
        reject_boundary(&lowering_ctx(cur.stmt), &right).map_err(|e| cur.err(e.to_string()))?;
        left = Expr::Logical {
            op: LogicalOp::And,
            left: Box::new(left),
            right: Box::new(right),
        };
    }
    Ok(left)
}

fn parse_expr_cmp(cur: &mut Cursor, ctx: &ParseCtx) -> Result<Expr, TokenError> {
    let left = parse_expr_ord(cur, ctx)?;
    let op = if eat_op(cur, '=', Some('=')) {
        CompareOp::Eq
    } else if eat_op(cur, '!', Some('=')) {
        CompareOp::Ne
    } else {
        return Ok(left);
    };
    cur.skip_gap_nl();
    let right = parse_expr_ord(cur, ctx)?;
    let expr = make_compare(&lowering_ctx(cur.stmt), op, left, right)
        .map_err(|e| cur.err(e.to_string()))?;
    reject_chained_compare(cur, false)?;
    Ok(expr)
}

/// Reject a comparison operator trailing a complete comparison:
/// no grammar position continues with one, so the shape always fails —
/// loudly here instead of stranding text for a confusing downstream
/// error. The equality tier rejects all six (`$a == $b == $c`,
/// `$a == $b < $c < $d`); the ordering tier rejects ordering only
/// (`$a < $b < $c`), since `$a < $b == $c` is a legitimate equality
/// over an ordering result. Probes without consuming.
fn reject_chained_compare(cur: &mut Cursor, ordering_only: bool) -> Result<(), TokenError> {
    let mut probe = Cursor::expr(cur.toks, cur.stmt);
    probe.pos = cur.pos;
    probe.skip_gap_nl();
    let chained = match probe.toks.get(probe.pos).map(|t| &t.kind) {
        Some(TokKind::Punct('<' | '>')) => true,
        Some(TokKind::Punct('=' | '!')) => !ordering_only,
        _ => false,
    };
    if chained {
        return Err(cur
            .err("chained comparison operators need explicit parentheses, e.g. `($a < $b) < $c`"));
    }
    Ok(())
}

fn parse_expr_ord(cur: &mut Cursor, ctx: &ParseCtx) -> Result<Expr, TokenError> {
    let left = parse_expr_add(cur, ctx)?;
    let op = if eat_op(cur, '<', Some('=')) {
        CompareOp::Le
    } else if eat_op(cur, '>', Some('=')) {
        CompareOp::Ge
    } else if eat_op(cur, '<', None) {
        CompareOp::Lt
    } else if eat_op(cur, '>', None) {
        CompareOp::Gt
    } else {
        return Ok(left);
    };
    cur.skip_gap_nl();
    let right = parse_expr_add(cur, ctx)?;
    let expr = make_compare(&lowering_ctx(cur.stmt), op, left, right)
        .map_err(|e| cur.err(e.to_string()))?;
    reject_chained_compare(cur, true)?;
    Ok(expr)
}

fn parse_expr_add(cur: &mut Cursor, ctx: &ParseCtx) -> Result<Expr, TokenError> {
    let mut left = parse_expr_mul(cur, ctx)?;
    loop {
        let op = if eat_op(cur, '+', None) {
            ArithOp::Add
        } else if eat_op(cur, '-', None) {
            ArithOp::Sub
        } else {
            break;
        };
        cur.skip_gap_nl();
        let right = parse_expr_mul(cur, ctx)?;
        left = make_arith(&lowering_ctx(cur.stmt), op, left, right)
            .map_err(|e| cur.err(e.to_string()))?;
    }
    Ok(left)
}

fn parse_expr_mul(cur: &mut Cursor, ctx: &ParseCtx) -> Result<Expr, TokenError> {
    let mut left = parse_expr_unary(cur, ctx)?;
    loop {
        let op = if eat_op(cur, '*', None) {
            ArithOp::Mul
        } else if eat_op(cur, '/', None) {
            ArithOp::Div
        } else if eat_op(cur, '%', None) {
            ArithOp::Mod
        } else {
            break;
        };
        cur.skip_gap_nl();
        let right = parse_expr_unary(cur, ctx)?;
        left = make_arith(&lowering_ctx(cur.stmt), op, left, right)
            .map_err(|e| cur.err(e.to_string()))?;
    }
    Ok(left)
}

/// A `-` opens a bare word (never negation) when gaplessly followed by
/// a letter, `_`, or `/` — the `neg_op` lookahead, read off `joint`.
fn dash_is_bare(cur: &Cursor) -> bool {
    let next = cur.toks.get(cur.pos + 1);
    match next {
        Some(t) if t.joint => match &t.kind {
            TokKind::Word(w) => w
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_'),
            TokKind::Punct('/') => true,
            _ => false,
        },
        _ => false,
    }
}

fn parse_expr_unary(cur: &mut Cursor, ctx: &ParseCtx) -> Result<Expr, TokenError> {
    let mut prefixes = Vec::new();
    loop {
        match cur.toks.get(cur.pos).map(|t| &t.kind) {
            Some(TokKind::Punct('!')) => {
                cur.pos += 1;
                // Each prefix is gap-separated.
                cur.skip_gap_nl();
                prefixes.push(false);
            }
            Some(TokKind::Punct('-')) if !dash_is_bare(cur) => {
                cur.pos += 1;
                cur.skip_gap_nl();
                prefixes.push(true);
            }
            _ => break,
        }
    }
    let mut expr = parse_expr_atom(cur, ctx)?;
    // Innermost prefix is closest to the atom: apply in reverse order.
    for is_neg in prefixes.into_iter().rev() {
        if is_neg {
            expr = apply_unary_neg(&lowering_ctx(cur.stmt), expr)
                .map_err(|e| cur.err(e.to_string()))?;
        } else {
            reject_boundary(&lowering_ctx(cur.stmt), &expr).map_err(|e| cur.err(e.to_string()))?;
            expr = Expr::Not(Box::new(expr));
        }
    }
    Ok(expr)
}

/// Identifier charset for `$var` and `.segment` parts. Segments admit
/// digits-only too (`$a.0`); anything else ends the key path and errors
/// downstream, like the grammar's backtrack to `variable`.
fn is_ident_word(w: &str) -> bool {
    !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// One joint `::NAME` tail at `pos` (the first `:`): both colons and
/// the name ride gapless, and the name matches [`is_ident_word`].
/// Single owner for qualified-`$ALIAS::NAME` matching, so `$` arms
/// and bare-word diagnostics cannot drift on jointness or charset.
fn match_joint_qualified(toks: &[Tok], pos: usize) -> Option<String> {
    let first = matches!(toks.get(pos).map(|t| &t.kind), Some(TokKind::Punct(':')))
        && toks.get(pos).is_some_and(|t| t.joint);
    let second = matches!(
        toks.get(pos + 1).map(|t| &t.kind),
        Some(TokKind::Punct(':'))
    ) && toks.get(pos + 1).is_some_and(|t| t.joint);
    let name_tok = toks.get(pos + 2);
    let ok = first
        && second
        && matches!(name_tok.map(|t| &t.kind), Some(TokKind::Word(w)) if is_ident_word(w))
        && name_tok.is_some_and(|t| t.joint);
    if !ok {
        return None;
    }
    match &name_tok.expect("checked").kind {
        TokKind::Word(w) => Some(w.clone()),
        _ => unreachable!(),
    }
}

fn is_key_segment(w: &str) -> bool {
    crate::template::is_key_segment_str(w)
}

/// Single owner for gapless `.key` segment consumption after a `$`
/// read (qualified `$ALIAS::NAME` or bare `$base`): advances `cur`
/// past every joint `.segment` pair. A joint dot with no valid joint
/// key segment after it fails closed instead of leaking the raw `.`
/// into surrounding parsing. `root` names the consumed read for the
/// error (the full `$ALIAS::NAME[.keys]` or `$base[.keys]` path built
/// so far, extended with each consumed key).
fn parse_joint_key_segments(cur: &mut Cursor, root: &str) -> Result<Vec<String>, TokenError> {
    let mut keys: Vec<String> = Vec::new();
    loop {
        let dot = matches!(
            cur.toks.get(cur.pos).map(|t| &t.kind),
            Some(TokKind::Punct(KEY_PATH_SEPARATOR_CHAR))
        ) && cur.toks.get(cur.pos).is_some_and(|t| t.joint);
        if !dot {
            break;
        }
        let seg = cur.toks.get(cur.pos + 1);
        let seg_ok = matches!(seg.map(|t| &t.kind), Some(TokKind::Word(w)) if is_key_segment(w))
            && seg.is_some_and(|t| t.joint);
        if !seg_ok {
            let mut display = root.to_string();
            for key in &keys {
                display.push(KEY_PATH_SEPARATOR_CHAR);
                display.push_str(key);
            }
            return Err(cur.err(format!("invalid key segment after {display}")));
        }
        if let Some(TokKind::Word(w)) = seg.map(|t| &t.kind) {
            keys.push(w.clone());
        }
        cur.pos += 2;
    }
    Ok(keys)
}

fn is_env_key(w: &str) -> bool {
    !w.is_empty()
        && w.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && w.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Maximal joint run of words and `-/.'/'` puncts: the bare-word
/// shape (which admits `/` anywhere, so `//c`, `/a`, `a/b`, and the
/// `/`-`c`-`/` operands of `/*c*/` math all read literally here).
/// Callers classify (`true`/`false`/string); the numeric path
/// runs first and falls back here on shape/follower mismatch.
/// Backslash escapes are arg-position syntax: the bare-word shape admits
/// no `\`, so expression runs containing one fail here (never drift
/// into a string the grammar rejects).
fn expr_bare_run(cur: &mut Cursor, leading_dash: bool) -> Result<String, TokenError> {
    let out = joint_bare_run(cur, leading_dash, false)
        .ok_or_else(|| cur.err("missing expression operand"))?;
    if out.contains('\\') {
        return Err(cur.err("unexpected escape in expression"));
    }
    Ok(out)
}

/// The joint-run core behind [`expr_bare_run`]: one owner for the
/// bare-word charset and its joint continuation loop. `None` means
/// the head token is not a bare-word start. Error naming for a
/// rejected leading-dot float reuses the same core with
/// `allow_dot_lead` so the attempted spelling reads whole.
fn joint_bare_run(cur: &mut Cursor, leading_dash: bool, allow_dot_lead: bool) -> Option<String> {
    let mut out = String::new();
    if leading_dash {
        match cur.next() {
            Some(t) if matches!(&t.kind, TokKind::Punct('-')) => out.push('-'),
            _ => return None,
        }
    }
    let t = cur.next()?;
    match &t.kind {
        TokKind::Word(w) => out.push_str(w),
        // Leading `/` (operand position only; operators are
        // consumed by the tiers before operands parse).
        TokKind::Punct('/') => out.push('/'),
        TokKind::Punct('.') if allow_dot_lead => out.push('.'),
        _ => return None,
    }
    loop {
        let next = match cur.toks.get(cur.pos) {
            Some(t) if t.joint => t,
            _ => break,
        };
        match &next.kind {
            TokKind::Word(w) => {
                // Abutting words only continue through an operator gap
                // the tiers own (`a -b` never fuses); without a joint
                // punct between, stop. Since this token IS joint, the
                // previous token must have been a bare punct.
                out.push_str(w);
                cur.pos += 1;
            }
            TokKind::Punct(c) if matches!(c, '-' | '.' | '/') => {
                out.push(*c);
                cur.pos += 1;
            }
            _ => break,
        }
    }
    Some(out)
}

/// Numeric literal head: a digit-led word, or a leading `.` gaplessly
/// followed by a digit-led word (`.5`), plus joint `.digits` tails in
/// both shapes. Returns the rejoined text, the token count consumed,
/// and whether the head led with a dot. Callers apply the
/// separator-shape gate and the follower rule, then the shared
/// classifier.
fn number_head(cur: &Cursor) -> Option<(String, usize, bool)> {
    let (mut text, mut pos, leading_dot) = match cur.toks.get(cur.pos).map(|t| &t.kind) {
        Some(TokKind::Word(w)) if w.chars().next().is_some_and(|c| c.is_ascii_digit()) => {
            (w.clone(), cur.pos + 1, false)
        }
        Some(TokKind::Punct('.'))
            if matches!(
                cur.toks.get(cur.pos + 1).map(|t| &t.kind),
                Some(TokKind::Word(w)) if w.chars().next().is_some_and(|c| c.is_ascii_digit())
            ) && cur.toks.get(cur.pos + 1).is_some_and(|t| t.joint) =>
        {
            match &cur.toks[cur.pos + 1].kind {
                TokKind::Word(w) => (format!(".{w}"), cur.pos + 2, true),
                _ => return None,
            }
        }
        _ => return None,
    };
    loop {
        let dot = matches!(
            cur.toks.get(pos).map(|t| &t.kind),
            Some(TokKind::Punct('.'))
        ) && cur.toks.get(pos).is_some_and(|t| t.joint);
        let digits = cur.toks.get(pos + 1);
        let digits_ok = dot
            && matches!(digits.map(|t| &t.kind), Some(TokKind::Word(w)) if w.chars().all(|c| c.is_ascii_digit() || c == '_'))
            && digits.is_some_and(|t| t.joint);
        if !digits_ok {
            break;
        }
        text.push('.');
        if let Some(TokKind::Word(w)) = digits.map(|t| &t.kind) {
            text.push_str(w);
        }
        pos += 2;
    }
    Some((text, pos - cur.pos, leading_dot))
}

/// Follower rule mirroring the `numeric_literal` trailing guard
/// (`!(ALNUM | "_" | "." | "/")`): a joint word, `.`, or `/` continues
/// into a bare word (`30s`, `1.`, `4/2`); `-`/`+`/operators let the
/// number stand for the tiers (`1-2` is `Sub`, like the grammar).
fn number_falls_to_bare(cur: &Cursor, consumed: usize) -> bool {
    match cur.toks.get(cur.pos + consumed) {
        Some(t) if t.joint => matches!(
            &t.kind,
            TokKind::Word(_) | TokKind::Punct('.') | TokKind::Punct('/')
        ),
        _ => false,
    }
}

fn parse_expr_atom(cur: &mut Cursor, ctx: &ParseCtx) -> Result<Expr, TokenError> {
    match cur.toks.get(cur.pos).map(|t| &t.kind) {
        Some(TokKind::Group {
            delim: GroupDelim::Paren,
            inner,
            ..
        }) => {
            let inner = inner.clone();
            cur.pos += 1;
            let mut sub = Cursor::expr(&inner, cur.stmt);
            sub.skip_gap_nl();
            let expr = parse_expr_or(&mut sub, ctx)?;
            sub.skip_gap_nl();
            if !sub.done() {
                return Err(sub.err("unexpected text in parentheses"));
            }
            Ok(expr)
        }
        Some(TokKind::Word(_)) if call_shape_at(cur.toks, cur.pos, false).is_some() => {
            let (name, paren) =
                call_shape_at(cur.toks, cur.pos, false).ok_or_else(|| cur.err("unreachable"))?;
            let inner = match &cur.toks[paren].kind {
                TokKind::Group { inner, .. } => inner.clone(),
                _ => unreachable!(),
            };
            cur.pos = paren + 1;
            parse_expr_call(name, &inner, cur.stmt, ctx)
        }
        Some(TokKind::Punct(VAR_SIGIL_CHAR)) => {
            cur.pos += 1;
            // Atomic `variable`: `$` and the name ride gapless (the
            // enclosing rules are compound-atomic).
            let base = match cur.next() {
                Some(t) if t.joint && matches!(&t.kind, TokKind::Word(w) if is_ident_word(w)) => {
                    match &t.kind {
                        TokKind::Word(w) => w.clone(),
                        _ => unreachable!(),
                    }
                }
                _ => return Err(cur.err("`$` requires a variable name")),
            };
            // Qualified immutable read (`$ALIAS::NAME[.key]`): key paths
            // traverse the resolved CONST exactly like `$base.key`.
            if let Some(name) = match_joint_qualified(cur.toks, cur.pos) {
                cur.pos += 3;
                let root = sigil_qualified(&base, &name);
                let keys = parse_joint_key_segments(&mut *cur, &root)?;
                return Ok(Expr::ConstRef {
                    alias: base,
                    name,
                    keys,
                });
            }
            let root = sigil_var(&base);
            let keys = parse_joint_key_segments(&mut *cur, &root)?;
            if keys.is_empty() {
                Ok(Expr::Var { name: base })
            } else {
                Ok(Expr::KeyPath { base, keys })
            }
        }
        Some(TokKind::Word(w)) if w == "env" => {
            // `env:KEY` read when the full shape matches gaplessly
            // (atomic `env_read`); otherwise a bare word (`env` alone,
            // `env:k` lowercase) for the error path, exactly like the
            // grammar's mismatch.
            let key_ok = matches!(
                cur.toks.get(cur.pos + 1).map(|t| &t.kind),
                Some(TokKind::Punct(':'))
            ) && cur.toks.get(cur.pos + 1).is_some_and(|t| t.joint)
                && matches!(
                    cur.toks.get(cur.pos + 2).map(|t| &t.kind),
                    Some(TokKind::Word(k)) if is_env_key(k)
                )
                && cur.toks.get(cur.pos + 2).is_some_and(|t| t.joint);
            if !key_ok {
                return parse_bare_atom(cur, ctx, false);
            }
            cur.pos += 1;
            cur.pos += 1;
            match cur.next() {
                Some(t) => match &t.kind {
                    TokKind::Word(k) => Ok(Expr::Env(k.clone())),
                    _ => Err(cur.err("unreachable")),
                },
                None => Err(cur.err("unreachable")),
            }
        }
        Some(TokKind::Group {
            delim: GroupDelim::Bracket,
            inner,
            ..
        }) => {
            let inner = inner.clone();
            cur.pos += 1;
            parse_list_literal(&inner, cur.stmt, ctx)
        }
        Some(TokKind::Group {
            delim: GroupDelim::Brace,
            inner,
            ..
        }) => {
            let inner = inner.clone();
            cur.pos += 1;
            parse_map_or_block(&inner, cur.stmt, ctx)
        }
        Some(TokKind::Str { text, .. }) => {
            let text = text.clone();
            cur.pos += 1;
            Ok(Expr::Literal(Value::string(text)))
        }
        Some(TokKind::BlockStr(full)) => {
            let full = full.clone();
            cur.pos += 1;
            Ok(Expr::Literal(Value::string(
                crate::command::lower_block_string(&full),
            )))
        }
        Some(TokKind::Word(w)) if w.chars().next().is_some_and(|c| c.is_ascii_digit()) => {
            parse_numeric_atom(cur, ctx)
        }
        Some(TokKind::Word(_)) => {
            // Bare `ALIAS::NAME` never reads: without the `$` sigil
            // there is no qualified shape, only a bare word followed
            // by stray punctuation. Name the `$` form instead of
            // stranding the reader on the colons.
            if let Some(TokKind::Word(base)) = cur.toks.get(cur.pos).map(|t| &t.kind)
                && is_ident_word(base)
                && let Some(name) = match_joint_qualified(cur.toks, cur.pos + 1)
            {
                let base = base.clone();
                return Err(cur.err(crate::template::bare_sigil_error(&qualify(&base, &name))));
            }
            parse_bare_atom(cur, ctx, false)
        }
        Some(TokKind::Punct('.')) => parse_numeric_atom(cur, ctx),
        Some(TokKind::Punct('-')) => parse_bare_atom(cur, ctx, true),
        Some(TokKind::Punct('/')) => parse_bare_atom(cur, ctx, false),
        _ => Err(cur.err("missing expression operand")),
    }
}

/// Bare-word atom with a `-` lead (the caller proved it is not
/// negation): consumes the joint `-/.'/'` run for the bare-word
/// shape.
fn parse_bare_atom(
    cur: &mut Cursor,
    _ctx: &ParseCtx,
    leading_dash: bool,
) -> Result<Expr, TokenError> {
    let text = expr_bare_run(cur, leading_dash)?;
    match text.as_str() {
        "true" => Ok(Expr::Literal(Value::bool(true))),
        "false" => Ok(Expr::Literal(Value::bool(false))),
        "null" => Ok(Expr::Literal(Value::null())),
        _ => Ok(Expr::Literal(Value::string(text))),
    }
}

/// Numeric atom: rejoin dotted tails, apply the shape gate and the
/// follower rule, then the shared classifier. Digit-led failures
/// reparse as a bare word (durations, versions, paths), exactly like
/// the grammar's numeric-literal-or-bare-word order; a leading-dot
/// failure can never be a bare word (the shape admits no `.` lead),
/// so it fails closed as `invalid float literal` naming the whole
/// gapless run.
fn parse_numeric_atom(cur: &mut Cursor, ctx: &ParseCtx) -> Result<Expr, TokenError> {
    let (text, consumed, leading_dot) =
        number_head(cur).ok_or_else(|| cur.err("missing expression operand"))?;
    if !numeric_shape_ok(&text) || number_falls_to_bare(cur, consumed) {
        if leading_dot {
            let run = joint_bare_run(cur, false, true).unwrap_or(text);
            return Err(match classify_numeric_text(&run) {
                Err(msg) => cur.err(msg),
                Ok(_) => cur.err(invalid_float_literal(&run)),
            });
        }
        return parse_bare_atom(cur, ctx, false);
    }
    cur.pos += consumed;
    classify_numeric_text(&text).map_err(|msg| cur.err(msg))
}

/// Full expression with the top-level boundary rejection (mirrors
/// `parse_expr`): a stray `UnsignedIntBoundary` that no unary `-`
/// consumed is an overflow error.
fn parse_expr_checked(cur: &mut Cursor, ctx: &ParseCtx) -> Result<Expr, TokenError> {
    let expr = parse_expr_or(cur, ctx)?;
    if matches!(expr, Expr::UnsignedIntBoundary(_)) {
        return Err(cur.err("integer overflow: 9223372036854775808 exceeds i64::MAX"));
    }
    Ok(expr)
}

/// List literal over a bracket group's contents: the shared bracket
/// core (see [`parse_bracket_list`]) in `Expr` mode. Expression
/// positions fail loudly instead of missing, so `None` is unreachable.
fn parse_list_literal(inner: &[Tok], stmt: usize, ctx: &ParseCtx) -> Result<Expr, TokenError> {
    parse_bracket_list(inner, stmt, ctx, BracketItems::Expr)
        .map(|list| list.expect("expression lists fail loudly, never miss"))
}

/// Map literal attempt over a brace group's contents: comma-separated
/// `key: value` entries with `gap` (never newline) around the colon.
/// Any entry failing the shape is not a map: the caller reports the
/// deferred block slice (the grammar tries `block` next, which fails
/// the same inputs at this stage).
/// Marker message for a map entry run that ends without a comma
/// where another entry follows. Matched by exact equality in
/// [`parse_map_or_block`], never by prefix, so wording changes stay
/// local to this const and its one reader.
const MISSING_MAP_COMMA_MSG: &str = "missing comma between map entries";

fn parse_map_literal(inner: &[Tok], stmt: usize, ctx: &ParseCtx) -> Result<Expr, TokenError> {
    let mut entries = Vec::new();
    // Empty (or blank/comment-only) braces are an empty map.
    if inner
        .iter()
        .all(|t| matches!(&t.kind, TokKind::Newline | TokKind::Comment(_)))
    {
        return Ok(Expr::Map(vec![]));
    }
    for part in split_top_commas(inner, FinalTrivia::GapNl) {
        let mut sub = Cursor::expr(part, stmt);
        sub.skip_gap_nl();
        let (key, val) = parse_map_entry(&mut sub, ctx, stmt)?;
        sub.skip_gap_nl();
        if !sub.done() {
            return Err(map_trailing_error(&sub, ctx, stmt));
        }
        entries.push((key, val));
    }
    Ok(Expr::Map(entries))
}

/// One `key: value` map entry: string, block-string, or bare key,
/// a colon, then a full checked expression. Every failure reads
/// `not a map literal` exactly like the old inline loop, so only
/// the trailing rule changes the surface.
fn parse_map_entry(
    sub: &mut Cursor,
    ctx: &ParseCtx,
    stmt: usize,
) -> Result<(String, Expr), TokenError> {
    let key = match sub.toks.get(sub.pos).map(|t| &t.kind) {
        Some(TokKind::Str { text, .. }) => {
            let key = text.clone();
            sub.pos += 1;
            key
        }
        Some(TokKind::BlockStr(full)) => {
            let key = crate::command::lower_block_string(full);
            sub.pos += 1;
            key
        }
        Some(TokKind::Word(_)) | Some(TokKind::Punct('-')) | Some(TokKind::Punct('/')) => {
            map_bare_key(sub)?
        }
        _ => return Err(sub.err("not a map literal")),
    };
    sub.skip_gap();
    if !sub.eat_punct(':') {
        return Err(sub.err("not a map literal"));
    }
    let val = parse_expr_checked(sub, ctx)?;
    reject_boundary(&lowering_ctx(stmt), &val).map_err(|e| sub.err(e.to_string()))?;
    Ok((key, val))
}

/// Trailing content after a complete map entry: stamps the
/// offending token and names the likely missing comma when the
/// remainder parses as another entry. Anything else keeps the old
/// `not a map literal` text. Error-path only.
fn map_trailing_error(sub: &Cursor, ctx: &ParseCtx, stmt: usize) -> TokenError {
    let (line, col) = sub
        .toks
        .get(sub.pos)
        .map(|t| (t.line, t.col))
        .unwrap_or((0, 0));
    let mut probe = Cursor::expr(&sub.toks[sub.pos.min(sub.toks.len())..], stmt);
    probe.skip_gap_nl();
    if parse_map_entry(&mut probe, ctx, stmt).is_ok() {
        return TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            line,
            col,
            msg: MISSING_MAP_COMMA_MSG.to_string(),
            kind: None,
        };
    }
    sub.err("not a map literal")
}

/// Bare map key: joint `-/.'/'`-run, mirroring the bare-word charset
/// (no bool/numeric classification: keys are always strings).
fn map_bare_key(sub: &mut Cursor) -> Result<String, TokenError> {
    let mut out = String::new();
    if matches!(
        sub.toks.get(sub.pos).map(|t| &t.kind),
        Some(TokKind::Punct('-'))
    ) {
        out.push('-');
        sub.pos += 1;
    }
    // Leading `/` reads literally too (the bare-word shape admits `/`
    // anywhere: `{/a: 1}`, `{//c: 1}`); the joint loop below
    // continues the run.
    if matches!(
        sub.toks.get(sub.pos).map(|t| &t.kind),
        Some(TokKind::Punct('/'))
    ) {
        out.push('/');
        sub.pos += 1;
    }
    match sub.toks.get(sub.pos).map(|t| &t.kind) {
        Some(TokKind::Word(w)) => {
            out.push_str(w);
            sub.pos += 1;
        }
        // A leading `/` above already started the run; anything
        // else still needs a word head.
        _ if !out.is_empty() => {}
        _ => return Err(sub.err("not a map literal")),
    }
    while let Some(t) = sub.toks.get(sub.pos) {
        if !t.joint {
            break;
        }
        match &t.kind {
            TokKind::Word(w) => {
                out.push_str(w);
                sub.pos += 1;
            }
            TokKind::Punct(c) if matches!(c, '-' | '.' | '/') => {
                out.push(*c);
                sub.pos += 1;
            }
            _ => break,
        }
    }
    if out.contains('\\') {
        return Err(sub.err("unexpected escape in map key"));
    }
    Ok(out)
}

/// Map-or-block over a brace group's contents: maps parse literally;
/// anything else is an inline block (`Expr::Block` over the body
/// steps, scopes unmarked like every braced body).
fn parse_map_or_block(inner: &[Tok], stmt: usize, ctx: &ParseCtx) -> Result<Expr, TokenError> {
    match parse_map_literal(inner, stmt, ctx) {
        Ok(map) => Ok(map),
        // A detected missing comma is never a block: its `key:`
        // remainder cannot parse as a statement (a `name: "a"` line
        // fails as `unknown command`), so the block path can only
        // misreport it. Surface the map error instead; every other
        // map failure keeps the block fallback exactly as before.
        Err(e) if e.msg == MISSING_MAP_COMMA_MSG => Err(e),
        Err(_) => Ok(Expr::Block(parse_body_steps(inner, stmt, ctx, false)?)),
    }
}

/// Parse one standalone expression from lexed tokens (the
/// `parse_expression_str` entry point): a full tier parse with
/// top-level boundary rejection and full consumption.
pub(crate) fn parse_single_expr(
    toks: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Expr, TokenError> {
    let mut cur = Cursor::expr(toks, stmt);
    let expr = parse_expr_checked(&mut cur, ctx)?;
    if !cur.done() {
        return Err(cur.err("unexpected text in expression"));
    }
    Ok(expr)
}

/// Assignment `=`: the first depth-zero `=` neither glued to a
/// following `=` (`==`) nor glued after `!`/`<`/`>`/`=` (`!=`, `<=`,
/// `>=`, second of `==`). `<>` shape brackets own any `=` inside
/// them (field defaults), so LET annotations with defaults find the
/// real assignment. Glued-ness reads off the `=`'s own `joint` (gap
/// before it) and the follower's (gap after it). Anything else leaves
/// the statement bare (`LET $p: PIPE`), exactly where the grammar's
/// `"="` match fails.
fn find_assign_eq(body: &[Tok]) -> Option<usize> {
    let mut depth = 0usize;
    for (i, tok) in body.iter().enumerate() {
        match &tok.kind {
            TokKind::Punct('<') => depth += 1,
            TokKind::Punct('>') if depth > 0 => depth -= 1,
            TokKind::Punct('=') if depth == 0 => {
                let next_eq = body
                    .get(i + 1)
                    .is_some_and(|t| t.joint && matches!(&t.kind, TokKind::Punct('=')));
                let prev_op = tok.joint
                    && i > 0
                    && matches!(&body[i - 1].kind, TokKind::Punct('!' | '<' | '>' | '='));
                if !next_eq && !prev_op {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Render a type region joint-aware (`LIST< MAP >` keeps its gaps for
/// the shared canonicalizer, exactly like `type_tag.as_str()`).
fn render_type_region(toks: &[Tok], stmt: usize) -> Result<String, TokenError> {
    let mut out = String::new();
    for tok in toks {
        // Ridden newlines from multi-line `<...>` shapes carry no
        // output, so the shape canonicalizes exactly like one line.
        if matches!(&tok.kind, TokKind::Newline) {
            continue;
        }
        if !tok.joint && !out.is_empty() {
            out.push(' ');
        }
        match &tok.kind {
            TokKind::Word(w) => out.push_str(w),
            TokKind::Punct(c) => out.push(*c),
            TokKind::Str { text, quote } => {
                out.push(*quote);
                out.push_str(text);
                out.push(*quote);
            }
            TokKind::BlockStr(full) => out.push_str(full),
            _ => {
                return Err(TokenError {
                    diagnostic: None,
                    hint: None,
                    stmt,
                    msg: format!("malformed type in {KEYWORD_LET}"),
                    line: 0,
                    col: 0,
                    kind: None,
                });
            }
        }
    }
    if out.is_empty() {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: format!(
                "{KEYWORD_LET} requires explicit type: {KEYWORD_LET} $var: {KEYWORD_TYPE} = <expr>"
            ),
            line: 0,
            col: 0,
            kind: None,
        });
    }
    Ok(crate::canonicalize_spelling(&out))
}

fn expect_dollar_var(cur: &mut Cursor, msg: &str) -> Result<String, TokenError> {
    // Atomic `dollar_ident`: no gap between `$` and the name (the
    // enclosing statements are compound-atomic, so implicit spacing is
    // off and only explicit `gap`s admit whitespace).
    match cur.next() {
        Some(t) if matches!(&t.kind, TokKind::Punct(VAR_SIGIL_CHAR)) => {}
        _ => return Err(cur.err(msg)),
    }
    match cur.next() {
        Some(t) if t.joint && matches!(&t.kind, TokKind::Word(w) if is_ident_word(w)) => {
            match &t.kind {
                TokKind::Word(w) => Ok(w.clone()),
                _ => unreachable!(),
            }
        }
        _ => Err(cur.err(msg)),
    }
}

/// Reject a qualified `$ALIAS::NAME` where a declaration or mutation
/// target stands: bindings declare plain locals, and module `CONST`s
/// are immutable (reads use `$ALIAS::NAME` in expressions).
/// Single owner for the qualified-target gate, shared by the binding
/// (`LET`/`CONST`) and reassignment (`$var = <expr>`) heads so all fail
/// with one message shape.
fn reject_qualified_target(cur: &Cursor, base: &str) -> Result<(), TokenError> {
    let first = matches!(
        cur.toks.get(cur.pos).map(|t| &t.kind),
        Some(TokKind::Punct(':'))
    ) && cur.toks.get(cur.pos).is_some_and(|t| t.joint);
    let second = matches!(
        cur.toks.get(cur.pos + 1).map(|t| &t.kind),
        Some(TokKind::Punct(':'))
    ) && cur.toks.get(cur.pos + 1).is_some_and(|t| t.joint);
    if first && second {
        return Err(cur.err(format!(
            "cannot declare or assign ${base}::...: module values read as $ALIAS::NAME in expressions and are never binding targets"
        )));
    }
    Ok(())
}

/// `LET`/`CONST` body: the keyword is already matched. Returns `None`
/// (miss to generic, which fails in lowering like the grammar's
/// committed `instruction`) when the shape cannot match any binding
/// form: no gapless `$var`, or no `:` after it
/// (every form needs `: TYPE`). Past that the shape is committed and
/// malformed tails fail loudly. `kw` selects the produced StepKind
/// family (`LET` or `CONST`) and the diagnostic spellings.
fn parse_let_body(
    body: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    parse_binding_body(body, stmt, ctx, KEYWORD_LET)
}

/// `CONST` body: same shapes as `LET`, producing the `Const` family.
/// Miss semantics mirror [`parse_let_body`].
fn parse_const_body(
    body: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    parse_binding_body(body, stmt, ctx, KEYWORD_CONST)
}

/// Shared `LET`/`CONST` body: the head keyword is already matched.
/// `kw` must be `KEYWORD_LET` or `KEYWORD_CONST`. Both take a `$var`
/// head; `CONST` additionally requires an uppercase name.
/// Single owner for the binding header: the `is_const` flag rides
/// straight into [`StepKind::Bind`], so no post-pass flips per form.
fn parse_binding_body(
    body: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
    kw: &'static str,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    use crate::commands::BindRhs;
    let is_const = kw == KEYWORD_CONST;
    let mut cur = Cursor::expr(body, stmt);
    match cur.next() {
        Some(t) if matches!(&t.kind, TokKind::Word(w) if w == kw) => {}
        _ => return Err(cur.err("unreachable")),
    }
    // Head: `$var` for both `LET` and `CONST`. `CONST` additionally
    // requires an uppercase name (see `validate_const_name`). The
    // keyword already committed to a binding, so a malformed head
    // fails loudly; only a non-name head misses to generic.
    let var = if is_const {
        cur.skip_gap();
        match cur.toks.get(cur.pos).map(|t| &t.kind) {
            Some(TokKind::Punct(VAR_SIGIL_CHAR)) => {
                let var = expect_dollar_var(
                    &mut cur,
                    "CONST requires a `$NAME` head: CONST $NAME: TYPE = ...",
                )?;
                reject_qualified_target(&cur, &var)?;
                validate_const_name(ctx, &cur, &var)?;
                var
            }
            Some(TokKind::Word(_)) => {
                return Err(
                    cur.err(format!("{KEYWORD_CONST} requires `$`: write {KEYWORD_CONST} $NAME: {KEYWORD_TYPE} = ... (never bare)"))
                );
            }
            _ => return Ok(None),
        }
    } else {
        // No `$var`: no binding form can match (miss, never a hard fail).
        let var = match expect_dollar_var(&mut cur, &format!("{kw} requires a variable")) {
            Ok(var) => var,
            Err(_) => return Ok(None),
        };
        reject_qualified_target(&cur, &var)?;
        var
    };
    // The header allows gaps (comments, never newlines).
    cur.skip_gap();
    // No `:`: untyped bindings are rejected outright. Every binding is
    // typed; the old miss-to-generic path only hid that behind a
    // rambling "invalid syntax" message. (FOR already does this.)
    let head_example = if is_const { "$NAME" } else { "$var" };
    if !cur.eat_punct(':') {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: format!(
                "{kw} requires explicit types: {kw} {head_example}: {KEYWORD_TYPE} = <expr>"
            ),
            line: 0,
            col: 0,
            kind: Some(ParseErrorKind::InvalidSyntax {
                command: kw.to_string(),
            }),
        });
    }
    // Type region runs to the depth-zero assignment `=`; `<>`
    // shapes own any `=` inside them (field defaults).
    let type_start = cur.pos;
    let assign = find_assign_eq(&body[type_start..]).map(|i| i + type_start);
    let Some(eq) = assign else {
        // Bare `$p: PIPE` mints a fresh pipe and ends with the
        // type word (trailing elements loop on, probed); every other
        // bare type is a validation error, mirroring the grammar.
        if matches!(
            body.get(type_start).map(|t| &t.kind),
            Some(TokKind::Word(w)) if w == crate::TypeTag::Pipe.name()
        ) {
            let kind = StepKind::Bind {
                var: var.clone(),
                decl_type: crate::TypeTag::Pipe.name().to_string(),
                is_const,
                rhs: BindRhs::Expr(Expr::FreshPipe),
            };
            return Ok(Some((kind, type_start + 1)));
        }
        return Err(cur.err(format!(
            "{kw} requires an expression: {kw} {head_example}: TYPE = <expr> (only {kw} {head_example}: PIPE omits the initializer)"
        )));
    };
    let decl_type = render_type_region(&body[type_start..eq], stmt)?;
    let (kind, rhs_used) = parse_let_rhs(&body[eq + 1..], var, decl_type, stmt, ctx, is_const)?;
    Ok(Some((kind, eq + 1 + rhs_used)))
}

/// Collision gate for `CONST` names: uppercase plus keywords,
/// commands, types, and workspace targets. `FUNC` names and host
/// functions live in separate namespaces and may share a spelling
/// with a private `CONST`.
/// Same-scope `LET`/`CONST` duplicates rely on the static gate so
/// guard-disjoint declarations stay legal.
fn validate_const_name(ctx: &ParseCtx, cur: &Cursor, name: &str) -> Result<(), TokenError> {
    let _ = ctx;
    // Single gate for the declaration spelling: uppercase plus
    // freedom from reserved words (see [`crate::constants`]).
    if !crate::constants::is_const_name(name) {
        return Err(cur.err(format!(
            "{KEYWORD_CONST} names must be UPPERCASE: got `{name}`"
        )));
    }
    if crate::commands::is_reserved_const_name(name) {
        return Err(cur.err(format!(
            "CONST {name} collides with reserved keyword `{name}`"
        )));
    }
    Ok(())
}

/// LET right-hand side dispatch, mirroring the grammar order
/// (`let_async`, then `let_capture`, then `let_statement`):
/// `WITH_IO`-led lines branch async/sync like
/// `parse_let_async_statement_from_pair`, `ASYNC`-led lines spawn
/// tasks, `TIMEOUT`-led lines capture through the wrapper,
/// `AWAIT $v` captures, RUN exec-form captures, known commands
/// capture through the generic parser (lowering failures fatal,
/// exactly like the committed grammar alternative), and anything
/// else parses as an expression (unknown leads included). Returns
/// the kind and RHS tokens consumed: captures ending in structural
/// pairs leave trailing elements for the caller.
fn parse_let_rhs(
    rhs: &[Tok],
    var: String,
    decl_type: String,
    stmt: usize,
    ctx: &ParseCtx,
    is_const: bool,
) -> Result<(StepKind, usize), TokenError> {
    // Leading gap comments (and a ridden continuation newline after
    // the binding `=`) vanish like the `=` gap (but a `//`/`#` to end
    // of input leaves no expression, failing).
    let mut lead = Cursor::expr(rhs, stmt);
    lead.skip_gap_nl();
    let (rhs, skipped) = (&rhs[lead.pos..], lead.pos);
    let head_word = match rhs.first().map(|t| &t.kind) {
        Some(TokKind::Word(w)) => Some(w.clone()),
        _ => None,
    };
    // `WITH_IO`-led lines share `let_async_statement` with the
    // `ASYNC` forms (the grammar claims every WITH_IO-led LET
    // there); shape misses fall through to generic below.
    if head_word.as_deref() == Some(KEYWORD_WITH_IO)
        && let Some(found) =
            try_let_with_io_rhs(rhs, var.clone(), decl_type.clone(), stmt, ctx, is_const)?
    {
        let (kind, used) = found;
        return Ok((kind, skipped + used));
    }
    // `ASYNC`-led lines (with followers; alone they commit to the
    // generic path like the grammar, failing in lowering) spawn
    // background tasks. No `WITH_IO` scan here (probed: the LET
    // path accepts what statement `ASYNC` rejects).
    if head_word.as_deref() == Some(KEYWORD_ASYNC) && rhs.len() > 1 {
        let (kind, used) = parse_let_async_rhs(&rhs[1..], var, decl_type, stmt, ctx, is_const)?;
        return Ok((kind, skipped + 1 + used));
    }
    // `TIMEOUT`-led lines capture through the wrapper (shape misses
    // fall through to generic, which fails in lowering).
    if head_word.as_deref() == Some(KEYWORD_TIMEOUT)
        && let Some((kind, used)) = parse_timeout_single(rhs, 0, stmt, ctx)?
    {
        let span = lowering_ctx(stmt);
        crate::commands::reject_async_in_capture(&span, &kind).map_err(|e| lower_err(stmt, e))?;
        crate::commands::reject_pipe_stdout_in_capture(&span, &kind)
            .map_err(|e| lower_err(stmt, e))?;
        return Ok((
            StepKind::Bind {
                var,
                decl_type,
                is_const,
                rhs: BindRhs::Capture(Box::new(kind)),
            },
            skipped + used,
        ));
    }
    // `AWAIT $v` captures the task output (`$`+name ride gapless in
    // this atomic position, like the grammar). Anything else
    // `AWAIT`-led goes generic below (lowering fails it, probed).
    if head_word.as_deref() == Some(KEYWORD_AWAIT)
        && rhs.len() == 3
        && let (Some(dollar), Some(task)) = (rhs.get(1), rhs.get(2))
        && matches!(&dollar.kind, TokKind::Punct(VAR_SIGIL_CHAR))
        && task.joint
        && let TokKind::Word(task_var) = &task.kind
        && is_ident_word(task_var)
    {
        return Ok((
            StepKind::Bind {
                var,
                decl_type,
                is_const,
                rhs: BindRhs::Await {
                    task_var: task_var.clone(),
                },
            },
            skipped + 3,
        ));
    }
    // RUN exec form captures the structured argv (gapped bracket;
    // a joint bracket falls through to generic, which fails it in
    // lowering).
    if head_word.as_deref() == Some(KEYWORD_RUN)
        && matches!(
            rhs.get(1).map(|t| (&t.kind, t.joint)),
            Some((
                TokKind::Group {
                    delim: GroupDelim::Bracket,
                    ..
                },
                false
            ))
        )
        && rhs.len() == 2
    {
        let inner = match &rhs[1].kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        // Non-map blocks miss the exec shape; fall through below
        // (known-command capture, then expression), mirroring the
        // grammar's ordered alternatives.
        if let Some(list) = parse_run_exec_list(&inner, stmt, ctx)? {
            let kind =
                (ctx.lower)(KEYWORD_RUN, vec![Arg::Expr(list)]).map_err(|e| lower_err(stmt, e))?;
            return Ok((
                StepKind::Bind {
                    var,
                    decl_type,
                    is_const,
                    rhs: BindRhs::Capture(Box::new(kind)),
                },
                skipped + 2,
            ));
        }
    }
    // File `IMPORT ["path" AS ALIAS]` (#115) captures the imported
    // pipeline's `RETURN` value like a call (`LET $r: STRING = IMPORT ...`
    // lowers to `AssignCapture`): exactly one file entry, no modules.
    // Anything else shaped like an import is a hard error; shape misses
    // fall through to generic below, which fails them in lowering.
    if head_word.as_deref() == Some(KEYWORD_IMPORT)
        && let Some((path, alias, used)) = parse_single_file_import(rhs, 0, stmt, ctx)?
    {
        return Ok((
            StepKind::Bind {
                var,
                decl_type,
                is_const,
                rhs: BindRhs::Capture(Box::new(StepKind::ImportFile { path, alias })),
            },
            skipped + used,
        ));
    }
    // Known-command leads capture through the generic parser
    // (lowering failures are fatal here, exactly like the committed
    // grammar alternative: probed wrapper-alone and `ISOLATED`-led
    // shapes error in lowering); unknown leads parse as expressions.
    match &head_word {
        Some(head) if is_known_command(head) => {
            let (cmd, used) = parse_inner_command(rhs, stmt, ctx)?;
            let span = lowering_ctx(stmt);
            crate::commands::reject_async_in_capture(&span, &cmd)
                .map_err(|e| lower_err(stmt, e))?;
            crate::commands::reject_pipe_stdout_in_capture(&span, &cmd)
                .map_err(|e| lower_err(stmt, e))?;
            // `INHERIT_ENV`-led lines land here (generic): the
            // nesting check rejects them (probed).
            crate::commands::reject_nested_inherit_env(&span, &cmd)
                .map_err(|e| lower_err(stmt, e))?;
            return Ok((
                StepKind::Bind {
                    var,
                    decl_type,
                    is_const,
                    rhs: BindRhs::Capture(Box::new(cmd)),
                },
                skipped + used,
            ));
        }
        _ => {}
    }
    let mut cur = Cursor::expr(rhs, stmt);
    let expr = parse_expr_checked(&mut cur, ctx)?;
    let used = skipped + cur.pos;
    Ok((
        StepKind::Bind {
            var,
            decl_type,
            is_const,
            rhs: BindRhs::Expr(expr),
        },
        used,
    ))
}

/// `WITH_IO`-led LET right-hand side, mirroring
/// `parse_let_async_statement_from_pair`'s `with_io_command` branch:
/// wrapping `ASYNC` binds a pipe-wired background task (multi-step
/// blocks fail loudly), wrapping a sync command captures its stdout
/// (async bodies and `stdout` pipes fail loudly), and a bare
/// bracket fails validation. `None` on shape miss (bad bracket:
/// the caller goes generic, which fails in lowering).
fn try_let_with_io_rhs(
    rhs: &[Tok],
    var: String,
    decl_type: String,
    stmt: usize,
    ctx: &ParseCtx,
    is_const: bool,
) -> Result<Option<(StepKind, usize)>, TokenError> {
    let kw = if is_const { KEYWORD_CONST } else { KEYWORD_LET };
    let bracket = match rhs.get(1) {
        Some(t)
            if !t.joint
                && matches!(
                    &t.kind,
                    TokKind::Group {
                        delim: GroupDelim::Bracket,
                        ..
                    }
                ) =>
        {
            t
        }
        _ => return Ok(None),
    };
    let inner = match &bracket.kind {
        TokKind::Group { inner, .. } => inner.clone(),
        _ => unreachable!(),
    };
    let bindings = match parse_io_bindings(&inner, stmt, ctx)? {
        Some(bindings) => bindings,
        None => return Ok(None),
    };
    let fail = |msg: String| TokenError {
        diagnostic: None,
        hint: None,
        stmt,
        msg,
        line: 0,
        col: 0,
        kind: None,
    };
    let rest = &rhs[2..];
    let Some(first) = rest.first() else {
        // Bare bracket: the grammar's committed validation error.
        return Err(fail(format!(
            "{kw} $var: TYPE = WITH_IO requires an ASYNC command (e.g. {kw} $t: HANDLE<VOID> = WITH_IO [stdin=$p] ASYNC WRITE \"f\")"
        )));
    };
    if first.joint {
        // The inner rides after a `sep`: joint followers miss the
        // shape and fail validation like the grammar's bare bracket.
        return Err(fail(format!(
            "{kw} $var: TYPE = WITH_IO requires an ASYNC command (e.g. {kw} $t: HANDLE<VOID> = WITH_IO [stdin=$p] ASYNC WRITE \"f\")"
        )));
    }
    if matches!(&first.kind, TokKind::Word(w) if w == KEYWORD_ASYNC) {
        // `WITH_IO [..] ASYNC <single|block>`: the bindings apply
        // inside the task thread (same shape as a one-step body
        // holding one `WITH_IO` step, which the runtime supports).
        // A bare `ASYNC` goes generic and fails in lowering
        // (`unknown command: ASYNC`, probed).
        let after = &rest[1..];
        if after.is_empty() {
            // Bare `ASYNC`: the grammar commits to `instruction`
            // and lowering fails it (`unknown command: ASYNC`,
            // probed); mirror by running generic, staying failed
            // even under a lenient dispatcher.
            match parse_inner_command(&rest[..1], stmt, ctx) {
                Err(e) => return Err(e),
                Ok(_) => {
                    return Err(fail(format!(
                        "{kw} $var: HANDLE<T> = ASYNC requires a body"
                    )));
                }
            }
        }
        if let Some(second) = after.first()
            && matches!(
                &second.kind,
                TokKind::Group {
                    delim: GroupDelim::Brace,
                    ..
                }
            )
            && !is_template_brace(second)
        {
            let brace_inner = match &second.kind {
                TokKind::Group { inner, .. } => inner.clone(),
                _ => unreachable!(),
            };
            let body = parse_body_steps(&brace_inner, stmt, ctx, false)?;
            if body.len() != 1 {
                return Err(fail(format!(
                    "{kw} $var: TYPE = WITH_IO [..] ASYNC accepts a single command; use {kw} $var: HANDLE<T> = ASYNC {{ ... }} with WITH_IO inside the block for multi-step tasks"
                )));
            }
            let wrapped = Step {
                guard: None,
                kind: StepKind::WithIo {
                    bindings,
                    cmd: Box::new(
                        body.into_iter()
                            .next()
                            .ok_or_else(|| {
                                fail(format!("{KEYWORD_LET} $var: {HANDLE_TYPE_NAME}<T> = {KEYWORD_ASYNC} requires a body"))
                            })?
                            .kind,
                    ),
                },
                scope: ScopeMarkers::NONE,
                line: 0,
                col: 0,
            };
            return Ok(Some((
                StepKind::Bind {
                    var,
                    decl_type,
                    is_const,
                    rhs: BindRhs::Async(vec![wrapped]),
                },
                2 + 2,
            )));
        }
        if after.first().is_some_and(|t| t.joint) {
            // Joint followers miss the inner `sep`: same validation
            // error as the bare bracket.
            return Err(fail(
                "LET $var: TYPE = WITH_IO requires an ASYNC command (e.g. LET $t: HANDLE<VOID> = WITH_IO [stdin=$p] ASYNC WRITE \"f\")"
                    .to_string(),
            ));
        }
        let (cmd, used) = parse_single_inner(
            rest,
            1,
            stmt,
            ctx,
            InnerRules {
                allow_await: false,
                allow_with_io: false,
            },
        )?;
        let wrapped = Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings,
                cmd: Box::new(cmd),
            },
            scope: ScopeMarkers::NONE,
            line: 0,
            col: 0,
        };
        let kind = StepKind::Bind {
            var,
            decl_type,
            is_const,
            rhs: BindRhs::Async(vec![wrapped]),
        };
        let span = lowering_ctx(stmt);
        crate::commands::reject_nested_inherit_env(&span, &kind).map_err(|e| lower_err(stmt, e))?;
        return Ok(Some((kind, 2 + 1 + used)));
    }
    if matches!(
        &first.kind,
        TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        }
    ) {
        // A brace is no sync command: same validation error (probed).
        return Err(fail(format!(
            "{kw} $var: TYPE = WITH_IO requires an ASYNC command (e.g. {kw} $t: HANDLE<VOID> = WITH_IO [stdin=$p] ASYNC WRITE \"f\")"
        )));
    }
    // Sync inner: capture with the shared checks (the capture sink
    // owns stdout; async never runs inline).
    let (cmd, used) = parse_single_inner(
        rest,
        0,
        stmt,
        ctx,
        InnerRules {
            allow_await: false,
            allow_with_io: true,
        },
    )?;
    let span = lowering_ctx(stmt);
    if crate::commands::has_stdout_pipe(&bindings) {
        return Err(fail(format!(
            "{kw} capture cannot use WITH_IO [stdout=$var]; the capture sink owns stdout"
        )));
    }
    crate::commands::reject_async_in_capture(&span, &cmd).map_err(|e| lower_err(stmt, e))?;
    Ok(Some((
        StepKind::Bind {
            var,
            decl_type,
            is_const,
            rhs: BindRhs::Capture(Box::new(StepKind::WithIo {
                bindings,
                cmd: Box::new(cmd),
            })),
        },
        2 + used,
    )))
}

/// `ASYNC`-led LET right-hand side (the tokens after `ASYNC`):
/// a block or single command becomes the task body. No `WITH_IO`
/// scan (probed: this path accepts what statement `ASYNC`
/// rejects); nesting still fails loudly through the shared check.
fn parse_let_async_rhs(
    rest: &[Tok],
    var: String,
    decl_type: String,
    stmt: usize,
    ctx: &ParseCtx,
    is_const: bool,
) -> Result<(StepKind, usize), TokenError> {
    let Some(first) = rest.first() else {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: format!("binding $var: {HANDLE_TYPE_NAME}<T> = {KEYWORD_ASYNC} requires a body"),
            line: 0,
            col: 0,
            kind: None,
        });
    };
    if matches!(
        &first.kind,
        TokKind::Group {
            delim: GroupDelim::Brace,
            ..
        }
    ) && !is_template_brace(first)
    {
        let inner = match &first.kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        let body = parse_body_steps(&inner, stmt, ctx, false)?;
        let kind = StepKind::Bind {
            var,
            decl_type,
            is_const,
            rhs: BindRhs::Async(body),
        };
        let span = lowering_ctx(stmt);
        crate::commands::reject_nested_inherit_env(&span, &kind).map_err(|e| lower_err(stmt, e))?;
        return Ok((kind, 1));
    }
    if first.joint {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: format!("binding $var: {HANDLE_TYPE_NAME}<T> = {KEYWORD_ASYNC} requires a body"),
            line: 0,
            col: 0,
            kind: None,
        });
    }
    let (cmd, used) = parse_single_inner(
        rest,
        0,
        stmt,
        ctx,
        InnerRules {
            allow_await: false,
            allow_with_io: false,
        },
    )?;
    let kind = StepKind::Bind {
        var,
        decl_type,
        is_const,
        rhs: BindRhs::Async(vec![Step {
            guard: None,
            kind: cmd,
            scope: ScopeMarkers::NONE,
            line: rest.first().map(|t| t.line).unwrap_or(0),
            col: rest.first().map(|t| t.col).unwrap_or(0),
        }]),
    };
    let span = lowering_ctx(stmt);
    crate::commands::reject_nested_inherit_env(&span, &kind).map_err(|e| lower_err(stmt, e))?;
    Ok((kind, used))
}

fn parse_set_body(
    body: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<(StepKind, usize), TokenError> {
    let mut cur = Cursor::expr(body, stmt);
    if matches!(
        cur.toks.get(cur.pos).map(|t| &t.kind),
        Some(TokKind::Punct(VAR_SIGIL_CHAR))
    ) {
        let var = expect_dollar_var(&mut cur, "mutation requires a variable: $var = <expr>")?;
        reject_qualified_target(&cur, &var)?;
        // Key paths never serve as mutation targets: without this,
        // `$M.a = ...` would drop `.a` when the head jumps to `=`
        // below and silently rebind the whole `$M`. Reads use key
        // paths in expressions; writes rebind the variable
        // (e.g. `$M = MAP_SET($M, "a", 2)`).
        if matches!(
            cur.toks.get(cur.pos).map(|t| &t.kind),
            Some(TokKind::Punct(KEY_PATH_SEPARATOR_CHAR))
        ) {
            let mut target = sigil_var(&var);
            let mut p = cur.pos;
            loop {
                let dot = matches!(
                    cur.toks.get(p).map(|t| &t.kind),
                    Some(TokKind::Punct(KEY_PATH_SEPARATOR_CHAR))
                );
                let word = match cur.toks.get(p + 1).map(|t| &t.kind) {
                    Some(TokKind::Word(w)) if is_key_segment(w) => w.clone(),
                    _ => break,
                };
                if !dot {
                    break;
                }
                target.push(KEY_PATH_SEPARATOR_CHAR);
                target.push_str(&word);
                p += 2;
            }
            return Err(cur.err(format!(
                "cannot assign to {target}: key paths read in expressions but are never mutation targets; rebind the variable instead (e.g. {example} = MAP_SET({example}, \"a\", 2))",
                example = sigil_var(&var),
            )));
        }
        let assign = find_assign_eq(&body[cur.pos..]).map(|i| i + cur.pos);
        let eq = match assign {
            Some(eq) => eq,
            None => {
                return Err(cur.err("mutation requires a variable: $var = <expr>"));
            }
        };
        cur.pos = eq + 1;
        cur.skip_gap_nl();
        let expr = parse_expr_checked(&mut cur, ctx)?;
        return Ok((StepKind::Set { var, expr }, cur.pos));
    }
    // Bare words are literal text, never variable targets: only
    // `$var = <expr>` mutates.
    Err(cur.err("mutation requires a variable: $var = <expr>"))
}

fn parse_return_body(
    body: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<(StepKind, usize), TokenError> {
    let mut cur = Cursor::expr(body, stmt);
    match cur.next() {
        Some(t) if matches!(&t.kind, TokKind::Word(w) if w == KEYWORD_RETURN) => {}
        _ => return Err(cur.err("unreachable")),
    }
    if cur.done() {
        return Ok((
            StepKind::Return {
                expr: Box::new(Expr::Literal(Value::string(String::new()))),
                is_bare: true,
            },
            cur.pos,
        ));
    }
    let expr = parse_expr_checked(&mut cur, ctx)?;
    Ok((
        StepKind::Return {
            expr: Box::new(expr),
            is_bare: false,
        },
        cur.pos,
    ))
}

/// Lower one statement to steps through the element loop: the
/// statement guard attaches to the first element only (trailing
/// elements ride guardless, probed): the pending guard clears after
/// the first command token.
fn lower_stmt_steps(
    stmt: &Stmt,
    idx: usize,
    ctx: &ParseCtx,
    in_block: bool,
    mark: bool,
) -> Result<Vec<Step>, TokenError> {
    let guard = parse_guard_groups(&stmt.guard, idx)?;
    // Statement-head braces route here (mid-run braces fail inside
    // the element loop): templates and guardless/bare blocks fail
    // loudly; guarded braces open guard blocks (top level) or the
    // nested quirk (in bodies).
    let mut steps = if starts_brace(&stmt.body) {
        parse_brace_head(stmt, guard, idx, ctx, in_block, mark)?
    } else {
        parse_elements(&stmt.body, idx, ctx, guard, in_block)?
    };
    // Stamp the statement's source position on every directly
    // produced step still missing one. Nested body steps were stamped
    // by their own statements during recursion, so only direct
    // products are claimed here; inner statements keep their own
    // lines and columns.
    for step in &mut steps {
        if step.line == 0 {
            step.line = stmt.line;
        }
        if step.col == 0 {
            step.col = stmt.col;
        }
    }
    // Qualify bare placeholder calls (`{{ NAME(args) }}`) through
    // the shared static resolver, so templates obey exactly the
    // statement-position scope rule. Nested bodies were already
    // qualified by their own recursive statements with their own
    // frames, so only direct products are visited here. Both
    // `Arg::String` fragments (via `walk_raw_strings_mut`) and
    // `Expr::Literal` strings (LET/SET/RETURN/call args/list/map
    // literals/parenthesized args) are qualified: expression
    // positions expand through the same `expand_string` at runtime,
    // so they must see the same parse-time rewrite. `WithIo` and
    // `AssignCapture` box their inner command directly (no recursive
    // statement pass), so the helper descends into them; all other
    // bodies were already qualified with their own frames.
    // `Step.guards` carry no template text (`Guard::Attr` triples
    // evaluated via `guard_allows`, never expanded), so there is
    // nothing to qualify there.
    let mut failed: Option<TokenError> = None;
    for step in &mut steps {
        qualify_step_templates(step, ctx, idx, &mut failed);
        if failed.is_some() {
            break;
        }
    }
    if let Some(err) = failed {
        return Err(err);
    }
    Ok(steps)
}

/// Qualify one direct statement product plus any boxed `WithIo` /
/// `AssignCapture` inner command (same scope frame, never a
/// recursive statement pass). Body vectors are skipped: their steps
/// were qualified by their own recursive statements.
fn qualify_step_templates(
    step: &mut Step,
    ctx: &ParseCtx,
    stmt: usize,
    failed: &mut Option<TokenError>,
) {
    qualify_kind_templates(&mut step.kind, ctx, stmt, failed);
}

/// Qualify one `StepKind` plus boxed inner commands sharing the
/// same scope frame.
fn qualify_kind_templates(
    kind: &mut StepKind,
    ctx: &ParseCtx,
    stmt: usize,
    failed: &mut Option<TokenError>,
) {
    kind.walk_raw_strings_mut(&mut |text| {
        if failed.is_none() {
            match qualify_template_calls(text, ctx, stmt) {
                Ok(Some(rewritten)) => *text = rewritten,
                Ok(None) => {}
                Err(err) => *failed = Some(err),
            }
        }
    });
    if failed.is_some() {
        return;
    }
    kind.walk_exprs_mut(&mut |expr| {
        if failed.is_some() {
            return;
        }
        expr.walk_mut(&mut |node| {
            if failed.is_some() {
                return;
            }
            if let Expr::Literal(value) = node
                && let Some(text) = value.as_str()
            {
                match qualify_template_calls(text, ctx, stmt) {
                    Ok(Some(rewritten)) => {
                        *value = Value::string(rewritten);
                    }
                    Ok(None) => {}
                    Err(err) => *failed = Some(err),
                }
            }
        });
    });
    if failed.is_some() {
        return;
    }
    // Boxed single commands share the outer scope frame (no recursive
    // statement pass built them): qualify the inner kind directly.
    match kind {
        StepKind::WithIo { cmd, .. } => {
            qualify_kind_templates(cmd, ctx, stmt, failed);
        }
        StepKind::Bind {
            rhs: BindRhs::Capture(cmd),
            ..
        } => {
            qualify_kind_templates(cmd, ctx, stmt, failed);
        }
        _ => {}
    }
    if failed.is_some() {
        return;
    }
    // Single-command synthetic bodies share the outer frame: `TIMEOUT 5s
    // <cmd>`, `ISOLATED <cmd>`, `ASYNC <cmd>`, and `AssignAsync` wrappers
    // build their `body` inline via `parse_single_inner` with no recursive
    // `lower_stmt_steps` pass, so their one synthetic step needs this one.
    // Brace-delimited bodies are NEVER re-walked here: they were already
    // lowered via `parse_body_steps` with their own frames and statement
    // indices (mirroring `Expr::walk_mut` skipping `Expr::Block`), and
    // re-resolving under the outer frame would corrupt scope isolation
    // and error attribution. The match names only the synthetic carriers;
    // any other body (If/For/While/FuncDef/RemoteBlock/WithIoBlock) stays
    // exactly as its own recursive pass left it.
    match kind {
        StepKind::Timeout { body, .. }
        | StepKind::Isolated { body }
        | StepKind::AsyncBlock { body } => {
            for step in body.iter_mut() {
                if failed.is_some() {
                    return;
                }
                qualify_step_templates(step, ctx, stmt, failed);
            }
        }
        StepKind::Bind { rhs, .. } => match rhs {
            BindRhs::Async(body) => {
                for step in body.iter_mut() {
                    if failed.is_some() {
                        return;
                    }
                    qualify_step_templates(step, ctx, stmt, failed);
                }
            }
            BindRhs::Capture(_) | BindRhs::Expr(_) | BindRhs::Await { .. } => {}
        },
        _ => {}
    }
}

/// Statement-head `{...}` dispatcher. Template braces fail (the
/// grammar strands them); guardless top-level braces fail; detached
/// or guardless in-body braces fail (no `block_start` in
/// `block_element`); guarded braces open a guard scope at top level
/// or mirror the nested quirk formula in bodies. Trailing elements
/// loop on guardless outside (like the grammar's continued line).
fn parse_brace_head(
    stmt: &Stmt,
    guard: Option<GuardExpr>,
    idx: usize,
    ctx: &ParseCtx,
    in_block: bool,
    mark: bool,
) -> Result<Vec<Step>, TokenError> {
    let brace = &stmt.body[0];
    if is_template_brace(brace) {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt: idx,
            msg: "'{' without a pending guard".to_string(),
            line: 0,
            col: 0,
            kind: None,
        });
    }
    let inner = match &brace.kind {
        TokKind::Group { inner, .. } => inner.clone(),
        _ => unreachable!(),
    };
    if in_block {
        // Attached guarded braces only: pending holds all groups but
        // the last (the block's own), mirroring the pair structure.
        if guard.is_none() || stmt.brace_detached || stmt.guard.is_empty() {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt: idx,
                msg: "unexpected '{' in block body".to_string(),
                line: 0,
                col: 0,
                kind: None,
            });
        }
        let n = stmt.guard.len();
        let mut pending = None;
        if n > 1 {
            pending = parse_guard_groups(&stmt.guard[..n - 1], idx)?;
        }
        let block_guard = parse_guard_groups(&stmt.guard[n - 1..n], idx)?.ok_or(TokenError {
            diagnostic: None,
            hint: None,
            stmt: idx,
            msg: "unexpected '{' in block body".to_string(),
            line: 0,
            col: 0,
            kind: None,
        })?;
        let mut steps = parse_body_steps(&inner, idx, ctx, mark)?;
        // Guard-block bodies propagate the ambient marking context
        // (top-level nesting marks; wrapper bodies never mark).
        // Quirk formula verbatim (including the dropped block guard
        // with inner guards, probed).
        for s in &mut steps {
            let inner_guard = s.guard.take();
            s.guard = Some(match (pending.clone(), inner_guard) {
                (Some(p), Some(e)) => GuardExpr::all(vec![p, e]),
                (Some(p), None) => GuardExpr::all(vec![p, block_guard.clone()]),
                (None, Some(e)) => e,
                (None, None) => block_guard.clone(),
            });
        }
        // Marking contexts bump each nesting level (probed top-level
        // double-block 2/2); wrapper bodies stay 0/0.
        // Trailing elements ride outside, unmarked.
        if mark {
            if let Some(first) = steps.first_mut() {
                first.scope.enter += 1;
            }
            if let Some(last) = steps.last_mut() {
                last.scope.exit += 1;
            }
        }
        // Trailing elements loop on guardless outside.
        if stmt.body.len() > 1 {
            let mut rest = parse_elements(&stmt.body[1..], idx, ctx, None, in_block)?;
            steps.append(&mut rest);
        }
        return Ok(steps);
    }
    // Top level: guardless braces fail; guarded braces open a guard
    // scope (each step folds outer-then-inner with markers).
    let Some(outer) = guard else {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt: idx,
            msg: "'{' without a pending guard".to_string(),
            line: 0,
            col: 0,
            kind: None,
        });
    };
    let mut steps = parse_body_steps(&inner, idx, ctx, mark)?;
    if steps.is_empty() {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt: idx,
            msg: "guard block must contain at least one command".to_string(),
            line: 0,
            col: 0,
            kind: None,
        });
    }
    for s in &mut steps {
        let inner_guard = s.guard.take();
        s.guard = Some(match inner_guard {
            Some(e) => GuardExpr::all(vec![outer.clone(), e]),
            None => outer.clone(),
        });
    }
    if let Some(first) = steps.first_mut() {
        first.scope.enter += 1;
    }
    if let Some(last) = steps.last_mut() {
        last.scope.exit += 1;
    }
    if stmt.body.len() > 1 {
        let mut rest = parse_elements(&stmt.body[1..], idx, ctx, None, in_block)?;
        steps.append(&mut rest);
    }
    Ok(steps)
}

/// Parse consecutive elements to end of run (the grammar's
/// `element*`): structural pairs (calls, RUN-exec, await/cancel,
/// wrapper blocks) end mid-run and trailing elements form following
/// steps; instructions and expressions consume greedily to the end.
fn parse_elements(
    toks: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
    guard: Option<GuardExpr>,
    in_block: bool,
) -> Result<Vec<Step>, TokenError> {
    let mut steps = Vec::new();
    let mut pos = 0;
    // Statement guard: consumed by the first element that yields a
    // step. `IMPORT` yields none, so the guard leaks to the next
    // element (probed).
    let mut pending_guard: Option<GuardExpr> = guard;
    while pos < toks.len() {
        // Trailing gap comments between elements (`} #c`, `F("a")
        // /*c*/ ECHO`, `LET $x: INT = 1 //c` — the pair ended, so the
        // comment is silent like the grammar, never payload):
        // `#` and lexer `Comment` markers run to the run end, `//`
        // likewise (line comments eat `;` too, and runs hold no
        // newlines), `/* */` balances. Mid-run `#`/`/*` stay payload
        // text inside the generic path, which consumes everything
        // and never loops back here.
        if matches!(&toks[pos].kind, TokKind::Punct('#'))
            || matches!(&toks[pos].kind, TokKind::Comment(_))
        {
            break;
        }
        if matches!(&toks[pos].kind, TokKind::Punct('/')) && is_comment_open(toks, pos) {
            if matches!(
                toks.get(pos + 1).map(|t| &t.kind),
                Some(TokKind::Punct('/'))
            ) {
                break;
            }
            match skip_inline_comment(toks, pos) {
                Some(past) => {
                    pos = past;
                    continue;
                }
                None => {
                    return Err(TokenError {
                        diagnostic: None,
                        hint: None,
                        stmt,
                        msg: "unclosed block comment".to_string(),
                        line: 0,
                        col: 0,
                        kind: None,
                    });
                }
            }
        }
        // `IMPORT` statements update the import frames; module entries
        // emit no step (the guard leaks to the next element, probed,
        // unless this is top level, where a guarded module import
        // fails), while each file entry emits one `ImportFile` step
        // carrying the guard. Shape misses fall through to generic
        // (lowering fails them).
        if matches!(
            toks.get(pos).map(|t| &t.kind),
            Some(TokKind::Word(w)) if w == KEYWORD_IMPORT
        ) {
            // Unified statement form (#115): each entry validates hard
            // (unknown modules, bad aliases, templates, remote URLs);
            // module entries update the frame and emit no step, file
            // and harvest entries emit one step each, in source order.
            // A top-level guard on a statement with module entries fails
            // like the historical directive; file-only statements consume
            // the guard like any other element.
            if let Some(((modules, kinds), used)) =
                parse_import_statement(toks, pos, stmt, ctx, pending_guard.is_some())?
            {
                if !modules.is_empty() && !in_block && pending_guard.is_some() {
                    return Err(TokenError {
                        diagnostic: None,
                        hint: None,
                        stmt,
                        msg: format!("{KEYWORD_IMPORT} cannot be guarded"),
                        line: 0,
                        col: 0,
                        kind: None,
                    });
                }
                // Module imports record a self-import marker per module
                // (`IMPORT [TEST]` records `TEST -> host TEST`) so both
                // bare and qualified host-type resolution can gate on
                // the importing unit's scope. Markers carry no guard so
                // a modules-only statement stays a directive: the guard
                // still leaks to the next element (probed). Anything
                // with file or harvest entries consumes it.
                let guard = if kinds.is_empty() {
                    None
                } else {
                    pending_guard.take()
                };
                // Real spans: markers carry the import statement's
                // coordinates so diagnostics point at source instead of
                // `line 0`. Markers stay scope-neutral (block unwind
                // runs through the alias frames, not scope counts).
                let (iline, icol) = toks.get(pos).map(|t| (t.line, t.col)).unwrap_or((0, 0));
                for module in &modules {
                    steps.push(Step {
                        guard: None,
                        kind: StepKind::ImportFuncs {
                            path: module.clone(),
                            alias: None,
                            func_names: vec![],
                            type_names: vec![],
                        },
                        scope: ScopeMarkers::NONE,
                        line: iline,
                        col: icol,
                    });
                }
                for kind in kinds {
                    steps.push(Step {
                        guard: guard.clone(),
                        kind,
                        scope: ScopeMarkers::NONE,
                        line: iline,
                        col: icol,
                    });
                }
                pos += used;
                continue;
            }
        }
        let guard = pending_guard.take();
        let (mut got, used) = parse_element_at(toks, pos, stmt, ctx, guard, in_block)?;
        if used == 0 {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                msg: "element consumed no input".to_string(),
                line: 0,
                col: 0,
                kind: None,
            });
        }
        steps.append(&mut got);
        pos += used;
    }
    Ok(steps)
}

/// Parse one element at `pos`, returning built steps (guard already
/// assigned: `first_guard` for the first, folded per io-block inner
/// step) and tokens consumed.
fn parse_element_at(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
    first_guard: Option<GuardExpr>,
    in_block: bool,
) -> Result<(Vec<Step>, usize), TokenError> {
    let step = |kind: StepKind| Step {
        guard: first_guard.clone(),
        kind,
        scope: ScopeMarkers::NONE,
        line: 0,
        col: 0,
    };
    let head_word = match toks.get(pos).map(|t| &t.kind) {
        Some(TokKind::Word(w)) => Some(w.clone()),
        _ => None,
    };
    // Mid-run `{...}` (after a call, wrapper block, ...): the
    // grammar strands it (`block_start` needs a pending guard or
    // `WITH_IO` wait, both consumed), so fail loudly. Statement-head
    // braces route through `lower_stmt_steps`, never here.
    if starts_brace(&toks[pos..]) {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: "'{' without a pending guard".to_string(),
            line: 0,
            col: 0,
            kind: None,
        });
    }
    // LET/CONST/SET/RETURN heads parse with groups intact, then trailing
    // elements loop on (probed `LET $x: INT = 1 ECHO bye`). Binding shape
    // misses fall to generic (lowering fails them like a committed
    // `instruction` would, e.g. `LET foo`).
    if head_word.as_deref() == Some(KEYWORD_LET)
        && let Some((kind, used)) = parse_let_body(&toks[pos..], stmt, ctx)?
    {
        return Ok((vec![step(kind)], used));
    }
    if head_word.as_deref() == Some(KEYWORD_CONST)
        && let Some((kind, used)) = parse_const_body(&toks[pos..], stmt, ctx)?
    {
        return Ok((vec![step(kind)], used));
    }
    if matches!(
        toks.get(pos).map(|t| &t.kind),
        Some(TokKind::Punct(VAR_SIGIL_CHAR))
    ) {
        let (kind, used) = parse_set_body(&toks[pos..], stmt, ctx)?;
        return Ok((vec![step(kind)], used));
    }
    if head_word.as_deref() == Some(KEYWORD_RETURN) {
        let (kind, used) = parse_return_body(&toks[pos..], stmt, ctx)?;
        return Ok((vec![step(kind)], used));
    }
    // Calls route before heads (even known commands take the call
    // path with a joint paren, probed `ECHO("hi")`); the call ends
    // mid-run and trailing elements loop on (fixes the slice-4a
    // divergence, probed).
    if call_shape_at(toks, pos, true).is_some() {
        let (kind, used) = parse_inner_command(&toks[pos..], stmt, ctx)?;
        return Ok((vec![step(kind)], used));
    }
    if let Some(TokKind::Word(base)) = toks.get(pos).map(|t| &t.kind)
        && is_ident_word(base)
        && match_joint_qualified(toks, pos + 1).is_some()
    {
        // Qualified calls already returned above; anything else
        // starting `ALIAS::NAME` is a binding-target misuse.
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: "cannot declare or assign ALIAS::NAME: module values read as $ALIAS::NAME in expressions and are never binding targets".to_string(),
            line: 0,
            col: 0,
            kind: None,
        });
    }
    // Block statements (shape misses fall to generic, which fails
    // them in lowering like the grammar's committed `instruction`).
    // `BREAK`/`CONTINUE` take no args (structural, like the grammar):
    // each consumes one token and trailing elements loop on (probed
    // `BREAK ECHO hi`); a lone trailing word fails downstream like
    // the grammar's committed mismatch.
    match head_word.as_deref() {
        Some(KEYWORD_BREAK) => {
            return Ok((vec![step(StepKind::Break)], 1));
        }
        Some(KEYWORD_CONTINUE) => {
            return Ok((vec![step(StepKind::Continue)], 1));
        }
        Some(KEYWORD_IF) => {
            if let Some((kind, used)) = parse_if_at(toks, pos, stmt, ctx)? {
                return Ok((vec![step(kind)], used));
            }
        }
        Some(KEYWORD_SWITCH) => {
            if let Some((kind, used)) = parse_switch_at(toks, pos, stmt, ctx)? {
                return Ok((vec![step(kind)], used));
            }
        }
        Some(KEYWORD_FOR) => {
            if let Some((kind, used)) = parse_for_at(toks, pos, stmt, ctx)? {
                return Ok((vec![step(kind)], used));
            }
        }
        Some(KEYWORD_WHILE) => {
            if let Some((kind, used)) = parse_while_single(toks, pos, stmt, ctx)? {
                return Ok((vec![step(kind)], used));
            }
        }
        Some(KEYWORD_FUNC) => {
            if let Some((kind, used)) = parse_func_at(toks, pos, stmt, ctx, false)? {
                return Ok((vec![step(kind)], used));
            }
        }
        Some(KEYWORD_REMOTE) => {
            if let Some((kind, used)) = parse_remote_single(toks, pos, stmt, ctx)? {
                return Ok((vec![step(kind)], used));
            }
        }
        _ => {}
    }
    // Wrappers (block or single); shape misses fall to generic.
    match head_word.as_deref() {
        Some(KEYWORD_WITH_IO) => {
            return parse_with_io_element(toks, pos, stmt, ctx, first_guard);
        }
        Some(KEYWORD_TIMEOUT) => {
            if let Some((kind, used)) = parse_timeout_single(toks, pos, stmt, ctx)? {
                return Ok((vec![step(kind)], used));
            }
        }
        Some(KEYWORD_ISOLATED) => {
            if let Some((kind, used)) = parse_isolated_single(toks, pos, stmt, ctx)? {
                return Ok((vec![step(kind)], used));
            }
        }
        Some(KEYWORD_FAIL) => {
            if let Some((kind, used)) = parse_fail_single(toks, pos, stmt, ctx)? {
                return Ok((vec![step(kind)], used));
            }
        }
        Some(KEYWORD_ASYNC) => {
            // ASYNC FUNC definition form: prefix, parser records is_async
            // with no type-constraint validation (checker owns HANDLE rule).
            if matches!(toks.get(pos + 1).map(|t| &t.kind), Some(TokKind::Word(w)) if w == KEYWORD_FUNC)
                && let Some((kind, used)) = parse_func_at(toks, pos + 1, stmt, ctx, true)?
            {
                return Ok((vec![step(kind)], 1 + used));
            }
            if let Some((kind, used)) = parse_async_single(toks, pos, stmt, ctx)? {
                return Ok((vec![step(kind)], used));
            }
        }
        _ => {}
    }
    // AWAIT/CANCEL statements (element level admits the `$` gap,
    // probed); heads without `$` go generic (lowering fails the
    // rest).
    if matches!(
        head_word.as_deref(),
        Some(KEYWORD_AWAIT) | Some(KEYWORD_CANCEL)
    ) && let Some((kind, used)) = parse_await_cancel_at(toks, pos, stmt, false, ctx)?
    {
        return Ok((vec![step(kind)], used));
    }
    // `INHERIT_ENV [...]` parses strictly even at element level
    // (keys stay exact everywhere; slice 5 adds only the
    // prelude-order validation). Shape misses go generic.
    if head_word.as_deref() == Some(KEYWORD_INHERIT_ENV)
        && let Some((kind, used)) = parse_inherit_env_at(toks, pos, stmt)?
    {
        return Ok((vec![step(kind)], used));
    }
    // `EXPORT ...` records names (zero steps) or misses to generic;
    // level, guard, and sigil violations fail loudly like the backend.
    if head_word.as_deref() == Some(KEYWORD_EXPORT) {
        if in_block {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                msg: format!("{KEYWORD_EXPORT} is only allowed at the top level"),
                line: 0,
                col: 0,
                kind: None,
            });
        }
        if first_guard.is_some() {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                msg: format!("{KEYWORD_EXPORT} cannot be guarded"),
                line: 0,
                col: 0,
                kind: None,
            });
        }
        if let Some((
            ExportNames {
                func_names,
                type_names,
                const_names,
            },
            used,
        )) = parse_export_at(toks, pos, stmt)?
        {
            for name in &func_names {
                for part in name.split(MODULE_SEPARATOR) {
                    crate::resolve::check_func_ident(&lowering_ctx(stmt), part)
                        .map_err(|e| lower_err(stmt, e))?;
                }
                // Recording and the duplicate rule live in
                // `Exports::insert` (single owner); this loop only
                // validates identifier shapes.
                if let Err(msg) = ctx
                    .exports
                    .borrow_mut()
                    .insert(ExportKind::Func, name.clone())
                {
                    return Err(TokenError {
                        diagnostic: None,
                        hint: None,
                        stmt,
                        msg,
                        line: 0,
                        col: 0,
                        kind: Some(ParseErrorKind::Validation {
                            command: KEYWORD_EXPORT.to_string(),
                        }),
                    });
                }
            }
            for name in &type_names {
                for part in name.split(MODULE_SEPARATOR) {
                    crate::resolve::check_func_ident(&lowering_ctx(stmt), part)
                        .map_err(|e| lower_err(stmt, e))?;
                }
                if let Err(msg) = ctx
                    .exports
                    .borrow_mut()
                    .insert(ExportKind::Type, name.clone())
                {
                    return Err(TokenError {
                        diagnostic: None,
                        hint: None,
                        stmt,
                        msg,
                        line: 0,
                        col: 0,
                        kind: Some(ParseErrorKind::Validation {
                            command: KEYWORD_EXPORT.to_string(),
                        }),
                    });
                }
            }
            for name in &const_names {
                for part in name.split(MODULE_SEPARATOR) {
                    crate::resolve::check_func_ident(&lowering_ctx(stmt), part)
                        .map_err(|e| lower_err(stmt, e))?;
                }
                if let Err(msg) = ctx
                    .exports
                    .borrow_mut()
                    .insert(ExportKind::Const, name.clone())
                {
                    return Err(TokenError {
                        diagnostic: None,
                        hint: None,
                        stmt,
                        msg,
                        line: 0,
                        col: 0,
                        kind: Some(ParseErrorKind::Validation {
                            command: KEYWORD_EXPORT.to_string(),
                        }),
                    });
                }
            }
            return Ok((Vec::new(), used));
        }
    }
    // `TYPE NAME = SHAPE` aliases (zero or one step); level and guard
    // violations fail loudly, shape misses fall to generic.
    if head_word.as_deref() == Some(KEYWORD_TYPE) {
        if in_block {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                msg: format!("{KEYWORD_TYPE} must appear at top level"),
                line: 0,
                col: 0,
                kind: None,
            });
        }
        if first_guard.is_some() {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                msg: format!("{KEYWORD_TYPE} cannot be guarded"),
                line: 0,
                col: 0,
                kind: None,
            });
        }
        if let Some((kind, used)) = parse_type_stmt_at(toks, pos, stmt)? {
            return Ok((vec![step(kind)], used));
        }
    }
    // Lowercase heads name their uppercase form (the grammar's
    // `command_name` mismatch): never a bare unknown-command.
    if let Some(head) = head_word.as_deref()
        && head.chars().all(|c| c.is_ascii_lowercase())
        && let upper = head.to_ascii_uppercase()
        && (is_known_command(&upper) || crate::STRUCTURAL_KEYWORDS.contains(&upper.as_str()))
    {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: format!("command must be uppercase: found `{head}`, expected `{upper}`"),
            line: 0,
            col: 0,
            kind: Some(ParseErrorKind::Syntax),
        });
    }
    // RUN-exec ends mid-run (trailing loops on, probed); generic
    // instructions consume everything.
    let (kind, used) = parse_inner_command(&toks[pos..], stmt, ctx)?;
    Ok((vec![step(kind)], used))
}

/// Element-level `WITH_IO`: a same-run brace (any gap: `]{` works,
/// probed) opens the io-block form, wrapping every inner step with
/// scope markers; a joint non-brace follower is the pending-guard
/// error (the splitter only holds bare brackets); anything else is
/// the single form. Shape misses go generic.
fn parse_with_io_element(
    toks: &[Tok],
    pos: usize,
    stmt: usize,
    ctx: &ParseCtx,
    first_guard: Option<GuardExpr>,
) -> Result<(Vec<Step>, usize), TokenError> {
    // The bracket rides gapped (`sep`); anything else misses the
    // shape and generic fails it in lowering.
    let bracket = match toks.get(pos + 1) {
        Some(t)
            if !t.joint
                && matches!(
                    &t.kind,
                    TokKind::Group {
                        delim: GroupDelim::Bracket,
                        ..
                    }
                ) =>
        {
            Some(t)
        }
        _ => None,
    };
    let Some(bracket) = bracket else {
        // Shape miss: generic fails it in lowering.
        let (kind, used) = parse_inner_command(&toks[pos..], stmt, ctx)?;
        return Ok((
            vec![Step {
                guard: first_guard,
                kind,
                scope: ScopeMarkers::NONE,
                line: toks.get(pos).map(|t| t.line).unwrap_or(0),
                col: toks.get(pos).map(|t| t.col).unwrap_or(0),
            }],
            used,
        ));
    };
    let inner = match &bracket.kind {
        TokKind::Group { inner, .. } => inner.clone(),
        _ => unreachable!(),
    };
    let bindings = match parse_io_bindings(&inner, stmt, ctx)? {
        Some(bindings) => bindings,
        // Shape miss: generic fails it.
        None => {
            let (kind, used) = parse_inner_command(&toks[pos..], stmt, ctx)?;
            return Ok((
                vec![Step {
                    guard: first_guard,
                    kind,
                    scope: ScopeMarkers::NONE,
                    line: toks.get(pos).map(|t| t.line).unwrap_or(0),
                    col: toks.get(pos).map(|t| t.col).unwrap_or(0),
                }],
                used,
            ));
        }
    };
    let rest = pos + 2;
    // Same-run brace opens the io-block form (block-expanded
    // bindings skip the tty checks: the runtime repeats them).
    if let Some(next) = toks.get(rest)
        && matches!(
            &next.kind,
            TokKind::Group {
                delim: GroupDelim::Brace,
                ..
            }
        )
        && !is_template_brace(next)
    {
        let brace_inner = match &next.kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        let mut steps = parse_body_steps(&brace_inner, stmt, ctx, false)?;
        if steps.is_empty() {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                msg: format!("{KEYWORD_WITH_IO} block must contain at least one command"),
                line: 0,
                col: 0,
                kind: None,
            });
        }
        // Every inner step wraps (merging when already wrapped,
        // like nested io scopes); the line guard folds into each
        // inner guard, inner-first (probed fold order).
        for s in &mut steps {
            let merged = match std::mem::replace(&mut s.kind, StepKind::Continue) {
                StepKind::WithIo {
                    bindings: inner_bindings,
                    cmd,
                } => StepKind::WithIo {
                    bindings: crate::commands::merge_bindings(&bindings, &inner_bindings),
                    cmd,
                },
                other => StepKind::WithIo {
                    bindings: bindings.clone(),
                    cmd: Box::new(other),
                },
            };
            s.kind = merged;
            s.guard = crate::commands::and_guard_exprs(s.guard.take(), first_guard.clone());
        }
        let span = lowering_ctx(stmt);
        for s in &steps {
            crate::commands::reject_nested_inherit_env(&span, &s.kind)
                .map_err(|e| lower_err(stmt, e))?;
        }
        if let Some(first) = steps.first_mut() {
            first.scope.enter += 1;
        }
        if let Some(last) = steps.last_mut() {
            last.scope.exit += 1;
        }
        return Ok((steps, rest + 1 - pos));
    }
    if rest >= toks.len() {
        // Unreachable: the splitter holds bare brackets for `{`.
        // Kept for body-parsed runs, mirroring the transient node.
        return Ok((
            vec![Step {
                guard: first_guard,
                kind: StepKind::WithIoBlock { bindings },
                scope: ScopeMarkers::NONE,
                line: toks.get(pos).map(|t| t.line).unwrap_or(0),
                col: toks.get(pos).map(|t| t.col).unwrap_or(0),
            }],
            2,
        ));
    }
    // A joint follower misses the inner `sep`: the pending wait
    // fails exactly like the grammar.
    if toks[rest].joint {
        return Err(TokenError {
            diagnostic: None,
            hint: None,
            stmt,
            msg: format!("{KEYWORD_WITH_IO} block must be followed by '{{'"),
            line: 0,
            col: 0,
            kind: None,
        });
    }
    // Single form, shared with single-inner (element guards the step).
    let (cmd, used) = parse_single_inner(
        toks,
        rest,
        stmt,
        ctx,
        InnerRules {
            allow_await: false,
            allow_with_io: true,
        },
    )?;
    let span = lowering_ctx(stmt);
    check_tty_wrapping(&bindings, Some(&cmd), &span).map_err(|e| lower_err(stmt, e))?;
    let kind = StepKind::WithIo {
        bindings,
        cmd: Box::new(cmd),
    };
    crate::commands::reject_nested_inherit_env(&span, &kind).map_err(|e| lower_err(stmt, e))?;
    Ok((
        vec![Step {
            guard: first_guard,
            kind,
            scope: ScopeMarkers::NONE,
            line: toks.get(pos).map(|t| t.line).unwrap_or(0),
            col: toks.get(pos).map(|t| t.col).unwrap_or(0),
        }],
        2 + used,
    ))
}

/// Shared inner-command parser: statement calls (joint paren, even on
/// known commands), RUN exec
/// form, and generic instructions. Returns the kind and tokens
/// consumed: calls and RUN-exec end mid-run (the caller continues
/// past them, like the grammar's `element*`); generic instructions
/// consume everything. Wrappers never route here (element and
/// single-inner dispatch own them); slice 4b reuses the call/RUN
/// arms for trailing elements.
fn parse_inner_command(
    body: &[Tok],
    stmt: usize,
    ctx: &ParseCtx,
) -> Result<(StepKind, usize), TokenError> {
    // Bare `NAME(...)` calls invoke functions with one syntax; the head
    // and `(` ride gapless or the shape stays an instruction (which
    // fails later as UnknownCommand), exactly like the grammar.
    if let Some((call_name, paren)) = call_shape_at(body, 0, true) {
        let inner = match &body[paren].kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        let args = parse_call_args(&inner, stmt, ctx)?;
        // Statement-level `INSPECT(...)` resolves like any other call
        // (only expression position mints the node); unknown functions
        // fail in the shared resolver with identical messages.
        if !call_name.contains(MODULE_SEPARATOR) {
            crate::resolve::check_func_ident(&lowering_ctx(stmt), &call_name)
                .map_err(|e| lower_err(stmt, e))?;
        }
        let qualified = resolve_name(ctx, stmt, &call_name)?;
        return Ok((
            StepKind::Call {
                name: qualified,
                args,
            },
            paren + 1,
        ));
    }
    let head = match body.first().map(|t| &t.kind) {
        Some(TokKind::Word(n)) => n.clone(),
        _ => {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                msg: "statement must open with a command word".to_string(),
                line: 0,
                col: 0,
                kind: None,
            });
        }
    };
    // RUN exec form: the list routes structured through `lower` (the
    // mock wraps it in `Run`; production maps it to `RunExec`); the
    // caller continues past the list, like the grammar. The list
    // rides gapped (`sep`): a joint bracket is a hard error, never
    // a spliced arg (probed `RUN["a"]`).
    if head == KEYWORD_RUN
        && matches!(
            body.get(1).map(|t| &t.kind),
            Some(TokKind::Group {
                delim: GroupDelim::Bracket,
                ..
            })
        )
    {
        if body[1].joint {
            return Err(TokenError {
                diagnostic: None,
                hint: None,
                stmt,
                msg: format!("{KEYWORD_RUN} [...] requires a gap after {KEYWORD_RUN}"),
                line: 0,
                col: 0,
                kind: None,
            });
        }
        let inner = match &body[1].kind {
            TokKind::Group { inner, .. } => inner.clone(),
            _ => unreachable!(),
        };
        // Non-map blocks miss the exec shape (the grammar has no
        // `block` alternative here); fall through to the shell path
        // below, which reads the bracket literally.
        if let Some(list) = parse_run_exec_list(&inner, stmt, ctx)? {
            let kind =
                (ctx.lower)(KEYWORD_RUN, vec![Arg::Expr(list)]).map_err(|e| lower_err(stmt, e))?;
            return Ok((kind, 2));
        }
    }
    let (tokens, deferred) = build_arg_tokens(
        &body[1..],
        stmt,
        ctx,
        head == KEYWORD_EXPAND,
        matches!(head.as_str(), KEYWORD_EXPAND | KEYWORD_ENV),
    )?;
    let lowered = lower_generic_args(&head, tokens, stmt, ctx);
    match lowered {
        Ok(kind) => {
            // Stashed call errors surface only for otherwise well-formed
            // statements: the command head owns its syntax, so a malformed
            // header keeps its tailored error instead of being masked by an
            // argument-position resolution failure.
            if let Some(err) = deferred {
                return Err(err);
            }
            Ok((kind, body.len()))
        }
        Err(lower_err) => {
            // Fallback raw strings (`NOPE()` rendered as text) can fail
            // argument-shape lowering with a misleading error. The
            // stashed unknown-callee error names the real culprit, so
            // it wins over every argument-level failure (`Validation`,
            // `Syntax`, `InvalidSyntax`, or the `None` classification
            // that `ENV`/`EXPAND` lowering uses). Heads owned by a
            // statement-header parser (`FUNC`, `LET`, `IF`, `FOR`,
            // `WHILE`, `TYPE`, `IMPORT`, `EXPORT`, `REMOTE`, `WITH_IO`)
            // keep their lowering `InvalidSyntax`: those parsers miss to
            // this path on shape miss (e.g. `FUNC FOO() ECHO hi` has no
            // body block), so the lowering error names the malformed
            // header while the stashed name is its definiendum, never an
            // argument-position call. Every other head is a plain
            // command, so a lowering `InvalidSyntax` there is an
            // argument-shape failure from the raw-text fallback, and
            // the stashed callee names the culprit. Only
            // head-identity errors (`UnknownCommand`, `Structural`)
            // keep their tailored diagnostic everywhere.
            let is_header_syntax = matches!(
                head.as_str(),
                KEYWORD_FUNC
                    | KEYWORD_LET
                    | KEYWORD_CONST
                    | KEYWORD_IF
                    | KEYWORD_SWITCH
                    | KEYWORD_FOR
                    | KEYWORD_WHILE
                    | KEYWORD_TYPE
                    | KEYWORD_IMPORT
                    | KEYWORD_EXPORT
                    | KEYWORD_REMOTE
                    | KEYWORD_WITH_IO
            ) && matches!(
                lower_err.kind,
                Some(crate::error::ParseErrorKind::InvalidSyntax { .. })
            );
            if let Some(deferred_err) = deferred
                && !is_header_syntax
                && matches!(
                    lower_err.kind,
                    Some(crate::error::ParseErrorKind::Validation { .. })
                        | Some(crate::error::ParseErrorKind::Syntax)
                        | Some(crate::error::ParseErrorKind::InvalidSyntax { .. })
                        | None
                )
            {
                return Err(deferred_err);
            }
            Err(lower_err)
        }
    }
}

/// Parse a token stream (either lexer) into steps. Markers normalize to
/// 0/0 like the fuzz harness; scopes arrive with block slices.
pub fn parse_tokens(
    toks: &[Tok],
    lower: impl Fn(&str, Vec<Arg>) -> ParseResult<StepKind>,
) -> Result<Vec<Step>, TokenError> {
    let modules = ModuleTable::default();
    let reserved = HashSet::new();
    let ctx = ParseCtx::empty(&lower, &modules, &reserved);
    parse_tokens_with_ctx(toks, &ctx)
}

/// Parse with an explicit context (module table for call resolution).
/// `parse_tokens` uses empty modules.
pub fn parse_tokens_with_ctx(toks: &[Tok], ctx: &ParseCtx) -> Result<Vec<Step>, TokenError> {
    let mut out = Vec::new();
    *ctx.current_line.borrow_mut() = 1;
    let stmts = split_statements(toks, 1)?;
    predeclare_forward_funcs(&stmts, ctx);
    for (i, s) in stmts.iter().enumerate() {
        *ctx.current_line.borrow_mut() = s.line;
        out.extend(
            lower_stmt_steps(s, i, ctx, false, true).map_err(|e| stamp_pos(e, s.line, s.col))?,
        );
    }
    // Whole-script validations through the shared validators.
    // `INHERIT_ENV` prelude order: only leading positions read.
    {
        let mut seen_non_prelude = false;
        for step in &out {
            match &step.kind {
                StepKind::InheritEnv { .. } => {
                    if seen_non_prelude {
                        return Err(TokenError {
                            diagnostic: None,
                            hint: None,
                            stmt: out.len(),
                            msg: format!(
                                "{KEYWORD_INHERIT_ENV} must appear before any other commands"
                            ),
                            line: 0,
                            col: 0,
                            kind: None,
                        });
                    }
                }
                kind => {
                    if crate::commands::contains_inherit_env(kind) {
                        return Err(TokenError {
                            diagnostic: None,
                            hint: None,
                            stmt: out.len(),
                            msg: format!(
                                "{KEYWORD_INHERIT_ENV} cannot be nested inside other commands"
                            ),
                            line: 0,
                            col: 0,
                            kind: None,
                        });
                    }
                    // Harvest imports stay prelude: they bind functions
                    // and types without executing module bodies, so they
                    // neither read nor disturb the inherited environment.
                    // File imports execute arbitrary top-level steps on
                    // import, so they end the prelude like any other
                    // side-effecting command. Host-only IMPORTs emit no
                    // step at all, which is why they never tripped this
                    // gate.
                    if !matches!(kind, StepKind::ImportFuncs { .. }) {
                        seen_non_prelude = true;
                    }
                }
            }
        }
    }
    crate::commands::validate_remote_copy_placement(&out, &lowering_ctx(out.len()))
        .map_err(|e| lower_err(out.len(), e))?;
    {
        let top: HashSet<String> = ctx.funcs.borrow().first().cloned().unwrap_or_default();
        let top_imports: Vec<String> = ctx
            .imports
            .borrow()
            .first()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        let mut top_types = HashSet::new();
        let mut top_consts = HashSet::new();
        for step in &out {
            if let StepKind::TypeAlias { name, .. } = &step.kind {
                top_types.insert(name.clone());
            }
            match &step.kind {
                StepKind::Bind { var, is_const, .. } if *is_const => {
                    top_consts.insert(var.clone());
                }
                _ => {}
            }
        }
        crate::commands::validate_exports(
            &lowering_ctx(out.len()),
            &ctx.exports.borrow(),
            &top,
            &top_types,
            &top_consts,
            ctx.modules,
            &top_imports,
        )
        .map_err(|e| lower_err(out.len(), e))?;
    }
    Ok(out)
}

// ---- String entry points: lex, lower, collect exports and docs ----

/// Source text of a 1-based line. The line just past a trailing
/// newline (where unbalanced groups report) reads as empty text so
/// caret blocks still render.
fn source_line_of(input: &str, line: usize) -> Option<String> {
    let count = input.lines().count();
    let idx = line.checked_sub(1)?;
    if idx < count {
        input.lines().nth(idx).map(str::to_string)
    } else if idx == count {
        Some(String::new())
    } else {
        None
    }
}

/// Last script line (end-of-script validations blame it).
fn last_line(input: &str) -> usize {
    input.lines().count().max(1)
}

/// Convert a lexer failure: low-level syntax kind, exact lexer
/// position, and the source line for the caret block. Unclosed groups
/// name their opener (no grammar dumps); the closer expectation rides
/// along so `expected()` stays informative. A lexer-known kind (an
/// unclosed `WITH_IO` bracket) converts verbatim.
fn lex_error(input: &str, e: LexError) -> ParseError {
    let line = e.line.max(1);
    let ctx = match source_line_of(input, line) {
        Some(source_line) => SpanContext::full(line, e.col.max(1), e.col.max(1), source_line),
        None => SpanContext::line_only(line),
    };
    if let Some(ParseErrorKind::InvalidSyntax { command }) = e.kind {
        // Lexer-known command syntax (an unclosed `WITH_IO` bracket).
        return ParseError::invalid_syntax(
            &command,
            e.msg,
            None,
            vec!["`]`".to_string()],
            None,
            &ctx,
        );
    }
    let expected = if e.msg.starts_with("unclosed") {
        vec!["`}`".to_string()]
    } else {
        Vec::new()
    };
    ParseError::syntax(e.msg, expected, None, &ctx)
}

/// Convert a backend failure, preserving the dispatcher's error kind
/// and completing line/source context the token stream knows. Spans
/// open at the statement's start column and cover its whole first line
/// (multi-line spans clamp to the start line), so caret blocks render
/// for every string-path error.
fn token_error(input: &str, e: TokenError) -> ParseError {
    let line = if e.line == 0 {
        last_line(input)
    } else {
        e.line
    };
    let start_col = e.col.max(1);
    let ctx = match source_line_of(input, line) {
        Some(source_line) => {
            let end = source_line.len().max(start_col);
            SpanContext::full(line, start_col, end, source_line)
        }
        None => SpanContext::line_only(line),
    };
    // Column spans are statement granularity (every error names its
    // statement's first column); the caret block still renders.
    // A carried diagnostic reattaches verbatim (key and fields
    // survive); only parser-native errors rewrap from the message
    // string as before. A carried hint reattaches alongside, so
    // `hint()` survives the round trip on every path.
    if let Some(diagnostic) = e.diagnostic {
        let kind = e.kind.unwrap_or(ParseErrorKind::Structural {
            rule: "statement".to_string(),
        });
        return ParseError::from_diagnostic(kind, *diagnostic, &ctx).with_hint(e.hint);
    }
    let hint = e.hint;
    match e.kind {
        Some(crate::error::ParseErrorKind::UnknownCommand { name }) => {
            ParseError::unknown_command(&name, e.msg, hint, &ctx)
        }
        Some(crate::error::ParseErrorKind::InvalidSyntax { command }) => {
            ParseError::invalid_syntax(&command, e.msg, None, Vec::new(), hint, &ctx)
        }
        Some(crate::error::ParseErrorKind::Validation { command }) => {
            ParseError::validation(&command, e.msg, &ctx)
        }
        Some(crate::error::ParseErrorKind::Syntax) => {
            ParseError::syntax(e.msg, Vec::new(), hint, &ctx)
        }
        Some(crate::error::ParseErrorKind::Structural { rule }) => {
            ParseError::structural(&rule, e.msg, &ctx)
        }
        None => ParseError::structural("statement", e.msg, &ctx),
    }
}

/// Shared parse driver: lex, lower with preseeded frames, and collect
/// `EXPORT` names (validated at end of parse, forward references
/// allowed).
fn parse_with_ctx(
    input: &str,
    lower: impl Fn(&str, Vec<Arg>) -> ParseResult<StepKind>,
    reserved_names: HashSet<String>,
    modules: ModuleTable,
    preseed_funcs: HashSet<String>,
    preseed_imports: Vec<String>,
) -> ParseResult<ScriptWithExports> {
    let toks = lex_str(input).map_err(|e| lex_error(input, e))?;
    let ctx = ParseCtx::empty(&lower, &modules, &reserved_names);
    // Snippet re-parses seed their base frames so lookup behaves
    // identically; snippets never define, only read.
    ctx.funcs.borrow_mut()[0].extend(preseed_funcs);
    ctx.imports.borrow_mut()[0].extend(preseed_imports.into_iter().map(|name| (name, false)));
    let steps = parse_tokens_with_ctx(&toks, &ctx).map_err(|e| token_error(input, e))?;
    let mut steps = steps;
    stamp_func_docs(input, &mut steps);
    Ok(ScriptWithExports {
        steps,
        exports: ctx.exports.borrow().clone(),
    })
}

/// Steps plus single-file `EXPORT` metadata, before `#` doc stamping.
/// Callers needing docs build a [`ParsedScript`] from this.
struct ScriptWithExports {
    steps: Vec<Step>,
    exports: Exports,
}

/// Parse a script with an unknown host environment.
pub fn parse_script(
    input: &str,
    lower: impl Fn(&str, Vec<Arg>) -> ParseResult<StepKind>,
) -> ParseResult<Vec<Step>> {
    Ok(parse_with_ctx(
        input,
        lower,
        HashSet::new(),
        ModuleTable::default(),
        HashSet::new(),
        Vec::new(),
    )?
    .steps)
}

/// Parse a snippet with an enclosing parse's visible scope state, so
/// re-parsed inner commands (async bodies) resolve calls identically.
/// The snippet never defines, only reads: seeds affect lookup alone.
pub fn parse_script_with_preseed(
    input: &str,
    lower: impl Fn(&str, Vec<Arg>) -> ParseResult<StepKind>,
    reserved_names: HashSet<String>,
    modules: ModuleTable,
    preseed_funcs: HashSet<String>,
    preseed_imports: Vec<String>,
) -> ParseResult<Vec<Step>> {
    Ok(parse_with_ctx(
        input,
        lower,
        reserved_names,
        modules,
        preseed_funcs,
        preseed_imports,
    )?
    .steps)
}

/// Parse with a module provenance table so calls resolve statically:
/// qualified `MODULE::NAME` checks membership, bare `NAME` resolves through
/// `SCRIPT` definitions and `IMPORT`ed modules, and anything else fails at
/// parse time instead of at runtime.
pub fn parse_script_with_modules(
    input: &str,
    lower: impl Fn(&str, Vec<Arg>) -> ParseResult<StepKind>,
    reserved_names: HashSet<String>,
    modules: ModuleTable,
) -> ParseResult<Vec<Step>> {
    Ok(parse_script_with_modules_and_exports(input, lower, reserved_names, modules)?.steps)
}

/// Parse with modules plus single-file `EXPORT` metadata and `#` doc
/// comments for top-level `FUNC`s. Used by the MCP host; the linear
/// runner keeps using `parse_script_with_modules` and ignores exports.
pub fn parse_script_with_modules_and_exports(
    input: &str,
    lower: impl Fn(&str, Vec<Arg>) -> ParseResult<StepKind>,
    reserved_names: HashSet<String>,
    modules: ModuleTable,
) -> ParseResult<ParsedScript> {
    let ScriptWithExports { steps, exports } = parse_with_ctx(
        input,
        lower,
        reserved_names,
        modules,
        HashSet::new(),
        Vec::new(),
    )?;
    Ok(ParsedScript {
        func_docs: collect_func_docs(input, &steps),
        steps,
        exports,
    })
}

/// Parse without modules plus `EXPORT` metadata. Used by tests and
/// tooling that lower with the shared mock.
pub fn parse_script_with_exports(
    input: &str,
    lower: impl Fn(&str, Vec<Arg>) -> ParseResult<StepKind>,
) -> ParseResult<ParsedScript> {
    let ScriptWithExports { steps, exports } = parse_with_ctx(
        input,
        lower,
        HashSet::new(),
        ModuleTable::default(),
        HashSet::new(),
        Vec::new(),
    )?;
    Ok(ParsedScript {
        func_docs: collect_func_docs(input, &steps),
        steps,
        exports,
    })
}

/// Parse one expression from source text with an empty module scope, for
/// tooling that shows lowering without running (docs demos, explain output).
/// No imports exist here, so bare function calls fail and qualified calls
/// fail against the empty table; only `INSPECT` passes through untouched.
/// Arithmetic, comparison, variables, env reads, keypaths, and literals
/// lower normally, with literal only subtrees folded before flattening.
pub fn parse_expression_str(input: &str) -> ParseResult<Expr> {
    // Trailing whitespace lexes unconsumed, so lex the trimmed text:
    // otherwise padded but valid input fails the full consumption check.
    let trimmed = input.trim();
    let toks = lex_str(trimmed).map_err(|e| lex_error(trimmed, e))?;
    let modules = ModuleTable::default();
    let reserved = HashSet::new();
    let lower = crate::commands::lower_command as fn(&str, Vec<Arg>) -> ParseResult<StepKind>;
    let ctx = ParseCtx::empty(&lower, &modules, &reserved);
    *ctx.current_line.borrow_mut() = 1;
    parse_single_expr(&toks, 0, &ctx).map_err(|e| token_error(trimmed, e))
}

/// Parse one guard expression from source text (a bare `guard_seq`:
/// predicates, `not`/`any`/`all`, comma lists), for tooling and tests.
pub fn parse_guard_expr_str(input: &str) -> ParseResult<GuardExpr> {
    let toks = lex_str(input).map_err(|e| lex_error(input, e))?;
    parse_single_guard(&toks, 0).map_err(|e| token_error(input, e))
}

/// Parsed script with single-file `EXPORT` metadata. `steps` is the
/// linear execution plan, `exports` the `EXPORT` names in source order
/// per kind, and `func_docs` maps top-level `FUNC` base names to
/// (summary, docs) collected from the immediately preceding `#`
/// comment block.
#[derive(Debug, Clone, Default)]
pub struct ParsedScript {
    pub steps: Vec<Step>,
    pub exports: Exports,
    pub func_docs: std::collections::HashMap<String, (String, String)>,
}

pub use oxdock_types::modules::{ExportKind, Exports};

fn collect_func_docs(
    input: &str,
    steps: &[Step],
) -> std::collections::HashMap<String, (String, String)> {
    use std::collections::{HashMap, HashSet};
    let lines: Vec<&str> = input.lines().collect();
    // Top-level FUNC definition lines keyed by base name. Brace depth
    // tracks nesting so only depth-0 `FUNC` lines count; the first
    // occurrence wins because same-scope duplicates fail at lowering.
    let mut def_lines: HashMap<String, usize> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut depth: usize = 0;
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let is_comment = trimmed.starts_with('#');
        let is_guard_only = trimmed.starts_with('[');
        if !is_comment
            && !is_guard_only
            && let Some(rest) = strip_func_head(trimmed)
            && depth == 0
            && !seen.contains(&rest)
        {
            seen.insert(rest.clone());
            def_lines.insert(rest, idx + 1);
        }
        if !is_comment {
            for ch in line.chars() {
                if ch == '{' {
                    depth = depth.saturating_add(1);
                } else if ch == '}' {
                    depth = depth.saturating_sub(1);
                }
            }
        }
    }
    let mut out: HashMap<String, (String, String)> = HashMap::new();
    for step in steps {
        if let StepKind::FuncDef { name, .. } = &step.kind
            && !out.contains_key(name)
            && let Some(&line_no) = def_lines.get(name)
            && let Some((summary, docs)) = docs_above(&lines, line_no)
        {
            out.insert(name.clone(), (summary, docs));
        }
    }
    out
}

/// Stamp `#` doc blocks onto top-level `FUNC` steps, from the same map
/// that feeds `func_docs`, so step-carried docs and the sidecar can
/// never disagree. Only top-level definitions qualify (same rule as
/// collection); nested shadowing keeps `docs: None`.
fn stamp_func_docs(input: &str, steps: &mut [Step]) {
    let docs = collect_func_docs(input, steps);
    for step in steps {
        if let StepKind::FuncDef {
            name, docs: slot, ..
        } = &mut step.kind
            && slot.is_none()
            && let Some(pair) = docs.get(name)
        {
            *slot = Some(pair.clone());
        }
    }
}

fn strip_func_head(trimmed: &str) -> Option<String> {
    let rest = trimmed.strip_prefix(KEYWORD_FUNC)?;
    let after = rest.strip_prefix([' ', '\t'])?;
    if after.is_empty() {
        return None;
    }
    let name: String = after
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit())
    {
        return None;
    }
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    Some(name)
}

fn docs_above(lines: &[&str], line_no: usize) -> Option<(String, String)> {
    if line_no <= 1 {
        return None;
    }
    let mut block: Vec<String> = Vec::new();
    let mut idx = line_no - 1;
    while idx > 0 {
        idx -= 1;
        let trimmed = lines[idx].trim_start();
        if trimmed.is_empty() {
            break;
        }
        if let Some(body) = trimmed.strip_prefix('#') {
            let text = body.strip_prefix(' ').unwrap_or(body);
            block.push(text.to_string());
        } else {
            break;
        }
        if idx == 0 {
            break;
        }
    }
    if block.is_empty() {
        return None;
    }
    block.reverse();
    let summary = block.first().cloned().unwrap_or_default();
    let docs = block.join("\n");
    Some((summary, docs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_lower_mock;
    use indoc::indoc;

    fn lower(name: &str, args: Vec<Arg>) -> ParseResult<StepKind> {
        test_lower_mock::lower(name, args)
    }

    /// Lexer-agreement oracle: both frontends must deliver identical
    /// steps through the single backend. `parse_script` is the string
    /// entry point; `parse_tokens` runs each lexer's output directly.
    fn assert_parity(text: &str) {
        let old = crate::parse_script(text, lower)
            .unwrap_or_else(|e| panic!("backend must parse parity script {text:?}: {e}"));
        let toks = crate::tok::lex_str(text).expect("string lex must succeed");
        let new = parse_tokens(&toks, lower)
            .unwrap_or_else(|e| panic!("token path must parse {text:?}: {e}"));
        assert_eq!(new, old, "token/string-lex mismatch for {text:?}");
        #[cfg(feature = "proc-macro-api")]
        {
            let ts: proc_macro2::TokenStream = text.parse().expect("must tokenize");
            let toks = crate::tok::lex_tokens(&ts).expect("token lex must succeed");
            let new = parse_tokens(&toks, lower).expect("token path must parse token script");
            assert_eq!(new, old, "v2/token-lex mismatch for {text:?}");
        }
    }

    /// String-path-only oracle for shapes `rustc` cannot carry at all
    /// (lifetime-like quotes). The backend must still agree there.
    fn assert_parity_string_only(text: &str) {
        let old = crate::parse_script(text, lower)
            .unwrap_or_else(|e| panic!("backend must parse parity script {text:?}: {e}"));
        let toks = crate::tok::lex_str(text).expect("string lex must succeed");
        let new = parse_tokens(&toks, lower)
            .unwrap_or_else(|e| panic!("token path must parse {text:?}: {e}"));
        assert_eq!(new, old, "token/string-lex mismatch for {text:?}");
    }

    #[test]
    fn token_and_string_paths_agree_on_leading_dot_floats() {
        // `.5` stages the `0.5` float on every frontend: string lex,
        // raw token lex, and the `rustc` token stream (which glues
        // `5.5` into one literal after a leading dot). Type-spelled
        // defaults canonicalize through the same spelling text.
        for text in [
            "LET $x: FLOAT = .5",
            "LET $x: FLOAT = -.5",
            "LET $x: FLOAT = .5 + .25",
            "LET $i: FLOAT = 5\n$i = $i * .5\nECHO $i",
            "RETURN .5",
            "FUNC FOO($v: FLOAT): FLOAT { RETURN $v }\nLET $x: FLOAT = FOO(.5)",
            "LET $x: LIST = [.5, -.25]",
            "LET $x: MAP = {a: .5}",
            "LET $x: MAP<ratio: FLOAT = .5> = {ratio: .5}",
            "LET $x: FLOAT = .5_0",
        ] {
            assert_parity(text);
        }
        // Malformed leading-dot floats fail with the same wording on
        // both frontends, never the generic missing-operand span.
        for text in ["LET $x: FLOAT = .5s", "LET $x: FLOAT = .5.5"] {
            let err = crate::parse_script(text, lower).expect_err("must fail");
            assert!(
                err.to_string().contains("invalid float literal"),
                "string path names the float: {err}"
            );
            #[cfg(feature = "proc-macro-api")]
            {
                let ts: proc_macro2::TokenStream = text.parse().expect("must tokenize");
                let toks = crate::tok::lex_tokens(&ts).expect("token lex must succeed");
                let err = parse_tokens(&toks, lower).expect_err("must fail");
                assert!(
                    err.to_string().contains("invalid float literal"),
                    "token path names the float: {err}"
                );
            }
        }
    }

    #[test]
    fn token_and_string_paths_agree_on_wrappers() {
        // Single-command wrappers, io-blocks, await/cancel,
        // LET wrapper forms — three-way agreement per script.
        for text in [
            "WITH_IO [stdout=$p] ECHO hi",
            "WITH_IO [stdin=$p] ECHO hi",
            "WITH_IO [stdin] ECHO hi",
            "WITH_IO [stdout] ECHO hi",
            "WITH_IO [stdin=$p, stdout=$q] ECHO hi",
            "WITH_IO [stdin=$p, stdin=$q] ECHO hi",
            "WITH_IO [tty] RUN echo hi",
            "WITH_IO [tty, rows=40, cols=100] RUN echo hi",
            "WITH_IO [rows=40, cols=100, tty] RUN echo hi",
            "WITH_IO [stdin =$p] ECHO hi",
            "WITH_IO [stdin= $p] ECHO hi",
            "WITH_IO [ stdin=$p ] ECHO hi",
            "WITH_IO [\nstdin=$p\n] ECHO hi",
            "WITH_IO [stdin=$p\n, stdout=$q] ECHO hi",
            "WITH_IO [stdout=$p] ASYNC ECHO hi",
            "WITH_IO [stdin=$p] WITH_IO [stderr=$e] ECHO hi",
            "WITH_IO [stdin=$p] TIMEOUT 5s ECHO hi",
            "WITH_IO [stdin=$p] ISOLATED ECHO hi",
            "WITH_IO [stdin=$p] CANCEL $t",
            "WITH_IO [stdin=$p] CANCEL $t ECHO bye",
            "WITH_IO [stdin=$p] { ECHO hi }",
            "WITH_IO [stdin=$p]\n{ ECHO hi }",
            "WITH_IO [stdin=$p]; { ECHO hi }",
            "WITH_IO [stdin=$p]{ ECHO hi }",
            "WITH_IO [stdin=$p] { ECHO a\nECHO b }",
            "WITH_IO [stdin=$p] { ECHO hi } ECHO bye",
            "WITH_IO [rows=40] { ECHO hi }",
            "WITH_IO [tty] { ECHO hi }",
            "WITH_IO [stdin=$p] { WITH_IO [stderr=$e] ECHO hi }",
            "TIMEOUT 10s ECHO hi",
            "TIMEOUT 10 ECHO hi",
            "TIMEOUT 500ms ECHO hi",
            "TIMEOUT 5m ECHO hi",
            "TIMEOUT 2h ECHO hi",
            "TIMEOUT $d ECHO hi",
            "TIMEOUT \"10s\" ECHO hi",
            "TIMEOUT \"30 s\" ECHO hi",
            "TIMEOUT {{ $d }} ECHO hi",
            "TIMEOUT 10s AWAIT $t",
            "TIMEOUT 10s CANCEL $t",
            "TIMEOUT 10s AWAIT $t ECHO bye",
            "TIMEOUT 10s CANCEL $t ECHO bye",
            "TIMEOUT 10s { ECHO hi }",
            "TIMEOUT 10s {\nECHO hi\n}",
            "TIMEOUT 10s { ECHO hi } ECHO bye",
            "TIMEOUT 10s { ECHO hi } TIMEOUT 5s ECHO bye",
            "TIMEOUT 10s TIMEOUT 5s ECHO hi",
            "TIMEOUT 10s { ECHO a\nECHO b }",
            "TIMEOUT 10s ECHO hi extra",
            "ISOLATED ECHO hi",
            "ISOLATED { ECHO hi }",
            "ISOLATED { ECHO hi } ECHO bye",
            "ISOLATED AWAIT $t",
            "ISOLATED INHERIT_ENV [M]",
            "ISOLATED { INHERIT_ENV [M] }",
            "ISOLATED { INHERIT_ENV [MODE]\nECHO hi }",
            "ASYNC ECHO hi",
            "ASYNC { ECHO hi }",
            "ASYNC{ECHO hi}",
            "ASYNC { ECHO a\nECHO b }",
            "ASYNC { ECHO hi } ECHO bye",
            "ASYNC CANCEL $t",
            "ASYNC CANCEL $t ECHO bye",
            "AWAIT $t",
            "AWAIT$t",
            "AWAIT $ t",
            "AWAIT $T",
            "AWAIT $t2",
            "AWAIT $_t",
            "CANCEL $t",
            "CANCEL$t",
            "CANCEL $ t",
            "AWAIT $t ECHO bye",
            "CANCEL $t ECHO bye",
            "AWAIT $t AWAIT $u",
            "AWAIT $t\nECHO bye",
            "LET $t: HANDLE = ASYNC ECHO hi",
            "LET $t: HANDLE = ASYNC { ECHO hi }",
            "LET $t: HANDLE = ASYNC { ECHO hi } ECHO bye",
            "LET $a: STRING = ASYNC ECHO hi",
            "LET $t: HANDLE = ASYNC { WITH_IO [stdin=$p] ECHO hi }",
            "LET $w: STRING = WITH_IO [stdin=$p] ASYNC ECHO hi",
            "LET $w: HANDLE = WITH_IO [stdin=$p] ASYNC ECHO hi",
            "LET $w: HANDLE = WITH_IO [stdin=$p] ASYNC { ECHO hi }",
            "LET $w: HANDLE = WITH_IO [stdin=$p] ASYNC { ECHO hi } ECHO bye",
            "LET $x: STRING = WITH_IO [stdin=$p] ECHO hi",
            "LET $x: STRING = WITH_IO [stdin=$p] TIMEOUT 5s ECHO hi",
            "LET $x: STRING = TIMEOUT 10s ECHO hi",
            "LET $x: STRING = TIMEOUT 10s { ECHO hi }",
            "LET $x: STRING = TIMEOUT 10s ECHO hi ECHO bye",
            "LET $o: STRING = AWAIT $t",
            "LET $p: PIPE ECHO bye",
            "TIMEOUT 10s WITH_IO [stdin=$p]",
            "TIMEOUT 10s WITH_IO [stdin=$p]ECHO hi",
            "ISOLATED INHERIT_ENV [A, B]",
            "ISOLATED INHERIT_ENV [A-B]",
            "TIMEOUT 10s { [os:linux] ECHO hi }",
            "ASYNC { [os:linux] ECHO hi }",
            "ISOLATED { [os:linux] ECHO hi }",
            "[os:linux] WITH_IO [stdin=$p]\n{ ECHO hi }",
            "LET $x: INT = 1 ECHO bye",
            "CANCEL $t LET $x: INT = 1",
            "CANCEL $t $x = 1",
            "CANCEL $t RETURN \"hi\"",
            "TIMEOUT 10s { ECHO hi } LET $x: INT = 1",
            "RUN [\"a\"] ECHO bye",
            "[os:linux] AWAIT $t",
            "[os:linux] TIMEOUT 10s { ECHO hi } ECHO bye",
            "[os:linux] ASYNC CANCEL $t ECHO bye",
            "[os:linux] WITH_IO [stdin=$p] { [os:macos] ECHO hi }",
        ] {
            assert_parity(text);
        }
    }

    #[test]
    fn token_and_string_paths_agree_on_blocks() {
        // Slice 5: `IF`/`FOR`/`WHILE`/`FUNC` with inline and
        // cross-newline `ELSE` chains, guard blocks (top-level and
        // nested quirk), and multi-element trailing — three-way
        // agreement per script.
        for text in [
            "IF true { ECHO hi }",
            "IF $x { ECHO hi } ELSE { ECHO bye }",
            "IF true { ECHO a } ELSE IF false { ECHO b } ELSE { ECHO c }",
            "IF true{ ECHO hi }",
            "IF true { ECHO hi } ECHO bye",
            "IF true { ECHO hi }\nELSE { ECHO bye }",
            "IF true { ECHO hi }\nELSE IF false { ECHO b }\nELSE { ECHO c }",
            "IF true { ECHO hi } //c\nELSE { ECHO bye }",
            "IF true { ECHO hi } #c\nELSE { ECHO bye }",
            "IF true { ECHO hi }//c\nELSE { ECHO bye }",
            "IF true { ECHO hi } /*c*/ ELSE { ECHO bye }",
            "IF true { ECHO hi } /*c1*/ /*c2*/\nELSE { ECHO bye }",
            "IF true { /*c*/ ECHO hi }",
            "IF true { [os:linux] ECHO hi }",
            "TIMEOUT 10s { IF true { ECHO hi } }",
            "TIMEOUT 10s { IF true { ECHO hi }\nELSE { ECHO bye } }",
            "FOR $x: INT IN [1] { ECHO hi }",
            "FOR $k: STRING, $v: INT IN $m { ECHO hi }",
            "FOR $k: INT IN [1] { ECHO hi }",
            "FOR $x: INT IN [1]{ ECHO hi }",
            "FOR $x: MAP<name: STRING> IN [1] { ECHO hi }",
            "FOR $x: INT IN [1] { ECHO hi } ECHO bye",
            "WHILE true { ECHO hi }",
            "WHILE $x { ECHO hi }",
            "WHILE true{ ECHO hi }",
            "TIMEOUT 10s WHILE true { ECHO hi }",
            "ASYNC WHILE true { ECHO hi }",
            "FUNC FOO(): INT { RETURN 1 }",
            "FUNC FOO(): INT { RETURN 1 }",
            "FUNC FOO($x: INT): INT { RETURN $x }",
            "FUNC FOO($x: INT, $y: STRING): INT { RETURN $x }",
            "FUNC FOO(): INT { FUNC FOO(): INT { RETURN 1 } }",
            "FUNC FOO(): INT { RETURN 1 }\nFUNC BAR(): VOID { FOO() }\nBAR()",
            "TYPE PERSON = MAP<name: STRING>",
            "TYPE A=B",
            "TYPE A = B | C",
            "TYPE A = B\nTYPE A = C",
            "INHERIT_ENV [A]\nECHO hi",
            "[os:linux] INHERIT_ENV [M]",
            "INHERIT_ENV [A]\nINHERIT_ENV [B]\nECHO hi",
            "ISOLATED INHERIT_ENV [M]",
            "ISOLATED { INHERIT_ENV [M] }",
            "ISOLATED INHERIT_ENV [A, B]",
            "ISOLATED INHERIT_ENV [A-B]",
            "REMOTE prod { ECHO hi }",
            "REMOTE prod [$v] { ECHO hi }",
            "REMOTE prod [$v, env:E] { ECHO hi }",
            "REMOTE prod [] { ECHO hi }",
            "REMOTE prod[$v] { ECHO hi }",
            "REMOTE prod [$v]{ ECHO hi }",
            "REMOTE prod{ ECHO hi }",
            "REMOTE  prod  { ECHO hi }",
            "REMOTE prod [$v, $v] { ECHO hi }",
            "REMOTE prod { ECHO hi } ECHO bye",
            "TIMEOUT 10s REMOTE prod { ECHO hi }",
            "ASYNC REMOTE prod [$v] { ECHO hi }",
            "[os:linux] { ECHO hi }",
            "[os:linux]\n{ ECHO hi }",
            "[os:linux] { [os:macos] ECHO hi }",
            "[os:linux] { [os:macos] ECHO hi\nECHO bye }",
            "[os:linux] { [os:macos] { ECHO hi } }",
            "TIMEOUT 10s { [os:linux] { [os:macos] ECHO hi } }",
            "TIMEOUT 10s { [os:linux] [os:windows] { ECHO hi } }",
            "TIMEOUT 10s { [os:linux] { ECHO hi } ECHO bye }",
            "LET $x: INT = 1 ECHO bye",
            KEYWORD_BREAK,
            KEYWORD_CONTINUE,
            "BREAK ECHO hi",
            "FOR $x: INT IN [1] { BREAK }",
            "LET $b: STRING = { RETURN \"hi\" }",
            "ECHO { RETURN \"hi\" }",
            "RUN [{ RETURN \"hi\" }]",
            "[not(env:FOO)] WRITE x",
            "[\nnot(env:FOO)\n] WRITE x",
            "WRITE env.txt \"{{ env:GREETING }}\"",
            "CANCEL $t LET $x: INT = 1",
            "RUN [\"a\"] ECHO bye",
        ] {
            assert_parity(text);
        }
    }

    #[test]
    fn multi_line_generics_match_single_line_shape() {
        // Multi-line `<...>` shapes parse, and canonicalize exactly
        // like their single-line spelling.
        for (single, multi) in [
            (
                "TYPE R = MAP<name: STRING, value: INT>",
                "TYPE R = MAP<name: STRING,\nvalue: INT>",
            ),
            (
                "TYPE R = MAP<name: STRING, value: LIST<INT>>",
                "TYPE R = MAP<name: STRING,\nvalue: LIST<INT>>",
            ),
            (
                "TYPE R = MAP<name: STRING, value: INT>",
                "TYPE R = MAP<\nname: STRING,\nvalue: INT\n>",
            ),
            (
                "LET $m: MAP<name: STRING, value: INT> = {}",
                "LET $m: MAP<name: STRING,\nvalue: INT> = {}",
            ),
            (
                "FOR $x: LIST<INT> IN [1] { ECHO hi }",
                "FOR $x: LIST<\nINT> IN [1] { ECHO hi }",
            ),
            ("TYPE R = MAP<x: A | B>", "TYPE R = MAP<x: A |\nB>"),
        ] {
            assert_parity(multi);
            let want = crate::parse_script(single, lower)
                .unwrap_or_else(|e| panic!("single-line shape must parse {single:?}: {e}"));
            let got = crate::parse_script(multi, lower)
                .unwrap_or_else(|e| panic!("multi-line shape must parse {multi:?}: {e}"));
            assert_eq!(
                got, want,
                "multi-line must canonicalize like one line: {multi:?}"
            );
        }
    }

    #[test]
    fn multi_line_expr_conditions_match_single_line_shape() {
        // Rule: a newline after a binary operator (or before a
        // leading one) continues an expression-headed statement, so
        // wrapped conditions canonicalize like their single-line
        // spelling on every lexer frontend.
        for (single, multi) in [
            (
                "IF $a == 1 && $b == 2 { ECHO hi }",
                "IF $a == 1 &&\n$b == 2 { ECHO hi }",
            ),
            (
                "IF $a == 1 && $b == 2 { ECHO hi }",
                "IF $a == 1 &&\n    $b == 2 { ECHO hi }",
            ),
            (
                "IF $a == 1 && $b == 2 { ECHO hi }",
                "IF $a == 1 && # note\n$b == 2 { ECHO hi }",
            ),
            (
                "IF $a == 1 && $b == 2 { ECHO hi }",
                "IF $a == 1\n&& $b == 2 { ECHO hi }",
            ),
            (
                "IF $a == 1 || $b == 2 { ECHO hi }",
                "IF $a == 1 ||\n$b == 2 { ECHO hi }",
            ),
            (
                "IF $a == 1 && $b == 2 { ECHO hi }",
                "IF ($a == 1 &&\n$b == 2) { ECHO hi }",
            ),
            (
                "IF false { ECHO a } ELSE IF $a == 1 && $b == 2 { ECHO b }",
                "IF false { ECHO a } ELSE IF $a == 1 &&\n$b == 2 { ECHO b }",
            ),
            (
                "WHILE $a < 3 && $a >= 0 { ECHO hi }",
                "WHILE $a < 3 &&\n$a >= 0 { ECHO hi }",
            ),
            (
                "LET $ok: BOOL = $a == 1 && $b == 2",
                "LET $ok: BOOL = $a == 1 &&\n$b == 2",
            ),
            ("LET $n: INT = $a + $b * 2", "LET $n: INT = $a +\n$b * 2"),
            ("LET $n: INT = $a + $b * 2", "LET $n: INT = $a + $b *\n2"),
            (
                "FUNC F(): BOOL { RETURN $a == 1 && $b == 2 }",
                "FUNC F(): BOOL { RETURN $a == 1 &&\n$b == 2 }",
            ),
            ("$ok = $a == 1 && $b == 2", "$ok = $a == 1 &&\n$b == 2"),
            ("LET $n: INT = $a + $b", "LET $n: INT =\n$a + $b"),
            ("$ok = $a == 1", "$ok =\n$a == 1"),
            (
                "[family:unix] IF $a == 1 && $b == 2 { ECHO hi }",
                "[family:unix] IF $a == 1 &&\n$b == 2 { ECHO hi }",
            ),
            (
                "[family:unix] LET $n: INT = $a + $b",
                "[family:unix] LET $n: INT = $a +\n$b",
            ),
            (
                "[family:unix] $ok = $a == 1 && $b == 2",
                "[family:unix] $ok = $a == 1 &&\n$b == 2",
            ),
            (
                "SWITCH $x { CASE 1, 2 { ECHO hi } }",
                "SWITCH $x { CASE 1,\n2 { ECHO hi } }",
            ),
            (
                "FOR $k: STRING, $v: INT IN $m { ECHO hi }",
                "FOR $k: STRING,\n$v: INT IN $m { ECHO hi }",
            ),
            (
                "IF $x == 0 { ECHO zero } ELSE IF $a == 1 && $b == 2 { ECHO both }",
                "IF $x == 0 {\n# comment inside first arm\nECHO zero\n} ELSE IF $a == 1 &&\n$b == 2 { ECHO both }",
            ),
        ] {
            assert_parity(multi);
            let want = crate::parse_script(single, lower)
                .unwrap_or_else(|e| panic!("single-line shape must parse {single:?}: {e}"));
            let got = crate::parse_script(multi, lower)
                .unwrap_or_else(|e| panic!("multi-line shape must parse {multi:?}: {e}"));
            assert_eq!(
                got, want,
                "wrapped expression must canonicalize like one line: {multi:?}"
            );
        }
        // Boundary both ways: a trailing operator with no operand
        // still fails loudly, and non-expression heads stay split
        // (shell `&&` is payload, never a DSL continuation).
        let err = crate::parse_script("IF $a == 1 &&\n", lower)
            .expect_err("trailing && at EOF must fail");
        assert!(
            err.to_string().contains("missing expression operand"),
            "names the missing operand: {err}"
        );
        let steps = crate::parse_script("RUN echo a &&\nECHO hi", lower)
            .expect("RUN line stays its own statement");
        assert_eq!(
            steps.len(),
            2,
            "RUN does not ride the continuation: {steps:?}"
        );
        // Capture bindings hold payload, not an expression: a
        // trailing `%`/`*`/`&&` there is shell text (Windows `%VAR%`
        // spelling, globs), so the next line stays its own statement.
        for text in [
            "LET $o: STRING = RUN echo serving on %PROXY_PORT%\nECHO hi",
            "LET $s: STRING = RUN ls *\nECHO hi",
            "LET $s: STRING = RUN echo a &&\nECHO hi",
        ] {
            let steps = crate::parse_script(text, lower)
                .unwrap_or_else(|e| panic!("capture line must parse {text:?}: {e}"));
            assert_eq!(
                steps.len(),
                2,
                "capture statement ends at the newline: {text:?} gave {steps:?}"
            );
        }
        // `%` is not a DSL operator (no modulo): a wrapped `%` still
        // fails loudly instead of riding.
        crate::parse_script("LET $n: INT = $a %\n$b", lower)
            .expect_err("modulo wrap must fail: % is not an operator");
        // A lone `|` in value position is not an operator either:
        // union `|` belongs to type spellings, so an initializer
        // cannot join alternatives with it.
        let err = crate::parse_script("LET $a: STRING = \"A\" | \"B\"", lower)
            .expect_err("lone | in an initializer must fail");
        assert!(
            err.to_string()
                .contains("statement must open with a command word"),
            "names the statement rule: {err}"
        );
        // A `#` comment on a ridden line bounds only that line: the
        // statement ends at its complete expression, and the next
        // statement survives (the scan never reaches back across the
        // ridden newline to the earlier `&&`).
        for (wrapped, single) in [
            (
                "LET $ok: BOOL = $a == 1 && # comment on line 1\n$b == 2\nECHO hi",
                "LET $ok: BOOL = $a == 1 && $b == 2\nECHO hi",
            ),
            (
                "IF true {\nLET $y: INT = 1 + # comment inside block\n2\n}\nECHO after",
                "IF true {\nLET $y: INT = 1 + 2\n}\nECHO after",
            ),
        ] {
            assert_parity_string_only(wrapped);
            let want = crate::parse_script(single, lower)
                .unwrap_or_else(|e| panic!("single-line shape must parse {single:?}: {e}"));
            let got = crate::parse_script(wrapped, lower)
                .unwrap_or_else(|e| panic!("commented wrap must parse {wrapped:?}: {e}"));
            assert_eq!(
                got, want,
                "commented wrap ends at its expression: {wrapped:?}"
            );
        }
        // A `#` note between the binding `=` and a capture RHS does
        // not hide the capture: the statement still ends at the
        // newline after the shell text instead of swallowing the
        // next line. The binding `=` itself may wrap into the
        // capture (the macro rebuild fuses there too).
        for wrapped in [
            "LET $s: STRING = # note\nRUN echo a &&\nECHO hi",
            "LET $s: STRING =\nRUN echo hi\nECHO after",
        ] {
            let steps = crate::parse_script(wrapped, lower)
                .unwrap_or_else(|e| panic!("capture wrap must parse {wrapped:?}: {e}"));
            assert_eq!(
                steps.len(),
                2,
                "capture ends at its line end: {wrapped:?} gave {steps:?}"
            );
        }
        // Lone `&`/`|`/`=` cannot open a continuation (only the
        // joint pairs `&&`/`||`/`==` are binary operators).
        for text in [
            "IF $a == 1\n& $a { ECHO hi }",
            "IF $a == 1\n| $a { ECHO hi }",
            "IF $a == 1\n= $a { ECHO hi }",
        ] {
            crate::parse_script(text, lower)
                .expect_err("lone leading punctuation must fail loudly");
        }
        // No operator, no continuation: `{` on the next line is not
        // part of the `IF` (the condition is complete without it).
        crate::parse_script("IF $a == 1 && $b == 2\n{ ECHO hi }", lower)
            .expect_err("brace on next line stays detached");
    }

    #[test]
    fn multi_line_expr_every_operator_wraps() {
        // Rule: every binary operator in the grammar (logical,
        // comparison, arithmetic) plus the unary prefixes may sit at
        // line end, and joint binary operators may lead the
        // continuation line; each wrapped spelling canonicalizes
        // like its single-line form in every expression head.
        fn assert_canonical(single: &str, multi: &str) {
            assert_parity(multi);
            let want = crate::parse_script(single, lower)
                .unwrap_or_else(|e| panic!("single-line shape must parse {single:?}: {e}"));
            let got = crate::parse_script(multi, lower)
                .unwrap_or_else(|e| panic!("wrapped shape must parse {multi:?}: {e}"));
            assert_eq!(got, want, "wrapped must canonicalize: {multi:?}");
        }
        for op in ["&&", "||", "==", "!=", "<", "<=", ">", ">="] {
            assert_canonical(
                &format!("IF $a {op} $b {{ ECHO hi }}"),
                &format!("IF $a {op}\n$b {{ ECHO hi }}"),
            );
        }
        for op in ["&&", "||", "==", "!=", "<=", ">="] {
            assert_canonical(
                &format!("IF $a {op} $b {{ ECHO hi }}"),
                &format!("IF $a\n{op} $b {{ ECHO hi }}"),
            );
        }
        for op in ["+", "-", "*", "/"] {
            assert_canonical(
                &format!("LET $n: INT = $a {op} $b"),
                &format!("LET $n: INT = $a {op}\n$b"),
            );
        }
        for (single, multi) in [
            (
                "WHILE $a < 3 || $a == 3 { ECHO hi }",
                "WHILE $a < 3 ||\n$a == 3 { ECHO hi }",
            ),
            (
                "LET $ok: BOOL = $a == 1 || $b == 2",
                "LET $ok: BOOL = $a == 1 ||\n$b == 2",
            ),
            (
                "FUNC F(): BOOL { RETURN $a == 1 || $b == 2 }",
                "FUNC F(): BOOL { RETURN $a == 1 ||\n$b == 2 }",
            ),
            ("$ok = $a == 1 || $b == 2", "$ok = $a == 1 ||\n$b == 2"),
            ("LET $ok: BOOL = $a == 1", "LET $ok: BOOL = $a ==\n1"),
            ("IF !$ok { ECHO hi }", "IF !\n$ok { ECHO hi }"),
            ("IF $a && !$b { ECHO hi }", "IF $a &&\n!$b { ECHO hi }"),
            ("LET $n: INT = $a + -5", "LET $n: INT = $a +\n-5"),
            (
                "IF $a == 1 && INSPECT($p) == INSPECT($p) { ECHO hi }",
                "IF $a == 1 &&\nINSPECT($p) == INSPECT($p) { ECHO hi }",
            ),
            (
                "IF $a == 1 && ($b == 2) { ECHO hi }",
                "IF $a == 1 &&\n($b == 2) { ECHO hi }",
            ),
            (
                "IF $a == 1 && $b == 2 && $c == 3 { ECHO hi }",
                "IF $a == 1 &&\n$b == 2 &&\n$c == 3 { ECHO hi }",
            ),
            (
                "IF $a == 1 && $b == 2 { ECHO hi }",
                "IF $a == 1 &&\n\n$b == 2 { ECHO hi }",
            ),
            // A comment-only line between the operator and its
            // operand rides too: on the token frontend the `#` run
            // is punct/word tokens inside the body, never a
            // `Comment` marker, so the last meaningful token is
            // still the trailing operator before it.
            (
                "IF $a == 1 && $b == 2 { ECHO hi }",
                "IF $a == 1 &&\n# explain second clause\n$b == 2 { ECHO hi }",
            ),
            (
                "LET $ok: BOOL = $a == 1 && $b == 2",
                "LET $ok: BOOL = $a == 1 &&\n# explain second clause\n$b == 2",
            ),
            (
                "IF $a == 1 || $b == 2 { ECHO hi }",
                "IF $a == 1 ||\n# explain second clause\n$b == 2 { ECHO hi }",
            ),
            ("LET $n: INT = -$a * 2", "LET $n: INT = -\n$a * 2"),
        ] {
            assert_canonical(single, multi);
        }
        // Comment tails of every shape ride the same way (the token
        // frontend strips `//`/`/* */` before lexing, so these agree
        // on the string frontend only).
        for (single, multi) in [
            (
                "IF $a == 1 && $b == 2 { ECHO hi }",
                "IF $a == 1 && // note\n$b == 2 { ECHO hi }",
            ),
            (
                "IF $a == 1 && $b == 2 { ECHO hi }",
                "IF $a == 1 && /* note */\n$b == 2 { ECHO hi }",
            ),
            (
                "IF $a == 1 || $b == 2 { ECHO hi }",
                "IF $a == 1 || # note\n$b == 2 { ECHO hi }",
            ),
            // Comment-only lines of the `/`-run shapes ride the same
            // way on the string frontend.
            (
                "IF $a == 1 && $b == 2 { ECHO hi }",
                "IF $a == 1 &&\n// explain second clause\n$b == 2 { ECHO hi }",
            ),
            (
                "IF $a == 1 && $b == 2 { ECHO hi }",
                "IF $a == 1 &&\n/* explain second clause */\n$b == 2 { ECHO hi }",
            ),
            // An inline block comment before the trailing operator
            // must not truncate it: `/* ... */` is skipped whole, so
            // the operator after it still awaits its operand.
            (
                "IF $a == 1 && $b == 2 { ECHO hi }",
                "IF $a == 1 /* note */ &&\n$b == 2 { ECHO hi }",
            ),
            (
                "IF $a == 1 || $b == 2 { ECHO hi }",
                "IF $a == 1 /* note */ ||\n$b == 2 { ECHO hi }",
            ),
            (
                "LET $ok: BOOL = $a == 1 && $b == 2",
                "LET $ok: BOOL = $a == 1 /* note */ &&\n$b == 2",
            ),
        ] {
            assert_parity_string_only(multi);
            let want = crate::parse_script(single, lower).expect("single-line shape parses");
            let got = crate::parse_script(multi, lower)
                .unwrap_or_else(|e| panic!("comment-tailed wrap must parse {multi:?}: {e}"));
            assert_eq!(got, want, "comment-tailed wrap canonicalizes: {multi:?}");
        }
        // Every operator class still fails loudly with no operand.
        // A lone prefix `!` misses the speculative `IF` parse into
        // generic lowering, whose raw-arg render names the break.
        for (text, needle) in [
            ("IF $a ||\n", "missing expression operand"),
            ("IF $a ==\n", "missing expression operand"),
            ("LET $n: INT = $a +\n", "missing expression operand"),
            ("LET $n: INT = $a *\n", "missing expression operand"),
            ("IF !\n", "unexpected line break in argument"),
        ] {
            let err =
                crate::parse_script(text, lower).expect_err("trailing operator at EOF must fail");
            assert!(
                err.to_string().contains(needle),
                "names the failure for {text:?}: {err}"
            );
        }
    }

    #[test]
    fn type_field_defaults_parse_to_canonical_targets() {
        // Token-level regression: `= literal` tails belong to the
        // field (floats lex as three tokens), and the statement
        // target canonicalizes exactly like the spelling parser.
        for (text, want) in [
            ("TYPE F = MAP<retries: INT = 2>", "MAP<retries: INT = 2>"),
            ("TYPE F = MAP<retries: INT=-2>", "MAP<retries: INT = -2>"),
            (
                "TYPE F = MAP<ratio: FLOAT = 2.5>",
                "MAP<ratio: FLOAT = 2.5>",
            ),
            ("TYPE F = MAP<on: BOOL = true>", "MAP<on: BOOL = true>"),
            (
                "TYPE F = MAP<model: STRING = \"gpt-4\">",
                "MAP<model: STRING = \"gpt-4\">",
            ),
            (
                "TYPE F = MAP<k: STRING = \"d\", n: INT = 3>",
                "MAP<k: STRING = \"d\", n: INT = 3>",
            ),
        ] {
            assert_parity(text);
            let steps = crate::parse_script(text, lower)
                .unwrap_or_else(|e| panic!("default spelling must parse {text:?}: {e}"));
            let target = steps
                .iter()
                .find_map(|s| match &s.kind {
                    StepKind::TypeAlias { target, .. } => Some(target.clone()),
                    _ => None,
                })
                .expect("TYPE alias step");
            assert_eq!(target, want, "canonical target for {text:?}");
        }
    }

    #[test]
    fn multi_line_run_exec_matches_single_line_shape() {
        // `RUN [...]` rides the shared bracket core, so a wrapped exec
        // list parses exactly like its single-line spelling (and agrees
        // across lexer frontends).
        for (single, multi) in [
            ("RUN [\"echo\", \"hi\"]", "RUN [\"echo\",\n\"hi\"]"),
            ("RUN [\"echo\", \"hi\"]", "RUN [\n\"echo\",\n\"hi\"\n]"),
            (
                "LET $o: STRING = RUN [\"echo\", \"hi\"]",
                "LET $o: STRING = RUN [\"echo\",\n\"hi\"]",
            ),
        ] {
            assert_parity(multi);
            let want = crate::parse_script(single, lower)
                .unwrap_or_else(|e| panic!("single-line shape must parse {single:?}: {e}"));
            let got = crate::parse_script(multi, lower)
                .unwrap_or_else(|e| panic!("multi-line shape must parse {multi:?}: {e}"));
            assert_eq!(
                got, want,
                "multi-line must canonicalize like one line: {multi:?}"
            );
        }
    }

    #[test]
    fn untyped_let_fails_in_every_rhs_shape() {
        // The everything-typed rule: a missing `:` is a hard error
        // carrying the explicit-types message, regardless of what
        // follows the `=`. Every binding shape is covered, so no
        // untyped position can slip back in unnoticed.
        for text in [
            "LET $x = 1\n",
            "LET $x = \"hi\"\n",
            "LET $x = $y\n",
            "LET $x = [\"a\", \"b\"]\n",
            "LET $x = [\"a\",\n\"b\"]\n",
            "LET $x = ECHO hi\n",
            "LET $x = AWAIT $t\n",
            "LET $x = ASYNC ECHO hi\n",
            "LET $x = {\nRETURN 1\n}\n",
            "LET $x = WITH_IO [stdin=$p] ASYNC ECHO hi\n",
        ] {
            let err = crate::parse_script(text, lower).expect_err("untyped LET must fail");
            assert!(
                err.to_string().contains("LET requires explicit types"),
                "wrong error for {text:?}: {err}"
            );
        }
        // Typed spellings of the same shapes keep parsing through
        // every lexer frontend.
        for text in [
            "LET $x: INT = 1\n",
            "LET $x: STRING = \"hi\"\n",
            "LET $x: LIST<STRING> = [\"a\", \"b\"]\n",
            "LET $x: LIST<STRING> = [\"a\",\n\"b\"]\n",
            "LET $x: STRING = ECHO hi\n",
            "LET $x: STRING = AWAIT $t\n",
            "LET $x: HANDLE<VOID> = ASYNC ECHO hi\n",
            "LET $x: INT = {\nRETURN 1\n}\n",
        ] {
            assert_parity(text);
        }
    }

    #[test]
    fn missing_comma_points_at_the_item() {
        // A forgotten comma between items names the missing
        // comma and points at the item's line, not the statement
        // head. Lists and call arguments share the rule.
        let text = indoc! {r#"
            LET $x: LIST<STRING> = [
            "a"
            "b",
            "c"
            ]
        "#};
        let err = crate::parse_script(text, lower).expect_err("missing comma must fail");
        assert!(
            err.to_string().contains("missing comma between list items"),
            "wrong error: {err}"
        );
        assert_eq!(err.line(), 3, "caret names the item line: {err}");
        // Same shape on one line.
        let err = crate::parse_script("LET $x: LIST<STRING> = [\"a\" \"b\"]\n", lower)
            .expect_err("missing comma must fail");
        assert!(
            err.to_string().contains("missing comma between list items"),
            "wrong error: {err}"
        );
        assert_eq!(err.line(), 1, "single-line points at line 1: {err}");
        // Call arguments share the rule.
        let err = crate::parse_script("LET $x: STRING = FOO(\"a\" \"b\")\n", lower)
            .expect_err("missing comma must fail");
        assert!(
            err.to_string()
                .contains("missing comma between call arguments"),
            "wrong error: {err}"
        );
        // Genuine trailing garbage keeps the old message but still
        // points at the garbage instead of the statement head.
        let err = crate::parse_script("LET $x: LIST<STRING> = [\"a\" : \"b\"]\n", lower)
            .expect_err("garbage must fail");
        assert!(
            err.to_string().contains("unexpected text in list"),
            "wrong error: {err}"
        );
        // Maps share the rule: a forgotten comma between entries
        // names it at the entry's line instead of misreporting the
        // key as an unknown command.
        let text = indoc! {r#"
            LET $m: MAP<name: STRING> = {
            name: "a"
            value: "b"
            }
        "#};
        let err = crate::parse_script(text, lower).expect_err("missing comma must fail");
        assert!(
            err.to_string()
                .contains("missing comma between map entries"),
            "wrong error: {err}"
        );
        assert_eq!(err.line(), 3, "caret names the entry line: {err}");
        let err = crate::parse_script(
            "LET $m: MAP<name: STRING> = {name: \"a\" value: \"b\"}\n",
            lower,
        )
        .expect_err("missing comma must fail");
        assert!(
            err.to_string()
                .contains("missing comma between map entries"),
            "wrong error: {err}"
        );
    }

    #[test]
    fn spaced_comparisons_still_end_the_statement() {
        // A spaced `<` is a comparison, never a generic open: the
        // newline still ends the statement.
        let steps = crate::parse_script("LET $b: BOOL = $a < $b\nECHO hi", lower)
            .expect("comparison plus follower must parse");
        assert_eq!(steps.len(), 2, "newline ends the comparison statement");
    }

    #[test]
    fn token_and_string_paths_agree_on_flat_commands() {
        for text in [
            "ECHO hi",
            "ECHO hi\nWRITE x out",
            "WRITE x",
            "ECHO \"quoted\" unquoted",
            "ENV COVERAGE=covered",
            "ECHO a; ECHO b",
            "// comment\nECHO hi",
            "ECHO 1.0.0 --flag a/b",
            "ECHO $x",
            "\n\nECHO hi\n\n",
        ] {
            assert_parity(text);
        }
    }

    #[cfg(feature = "proc-macro-api")]
    #[test]
    fn backslash_outside_strings_is_string_only() {
        // `rustc` rejects a bare `\`, so unquoted backslash escapes
        // cannot cross `TokenStream` (same exclusion class as raw-`"`
        // blocks): the string lexer keeps them, the token path fails to
        // tokenize before v2 is ever reached.
        let toks = crate::tok::lex_str("ECHO a\\nb").expect("string lex keeps escapes");
        let old = crate::parse_script("ECHO a\\nb", lower).expect("string path parses it");
        assert_eq!(
            parse_tokens(&toks, lower).expect("token path parses it"),
            old
        );
        assert!("ECHO a\\nb".parse::<proc_macro2::TokenStream>().is_err());
    }

    #[test]
    fn escaped_backslash_pair_is_atomic() {
        // `"a\\"` parses (one escape pair plus the closer): the pair
        // scans atomically, like the block-string arm and `lex_word`.
        // The value stays raw (`\\` verbatim for runtime
        // `expand_string`), so this pins parsing, not unescaping.
        assert_parity("ECHO \"a\\\\\"");
        let steps = crate::parse_script("ECHO \"a\\\\\"", lower).expect("escaped pair must parse");
        match &steps[..] {
            [s] => assert!(
                matches!(&s.kind, StepKind::Echo(a) if a.as_str() == "a\\\\"),
                "escaped pair must survive raw: {s:?}"
            ),
            _ => panic!("one step: {steps:?}"),
        }
    }

    #[test]
    fn joint_double_slash_stays_literal() {
        // `rustc` strips `//` before the macro ever runs, so these are
        // string-path-only by construction: joint `a//b` is one literal
        // arg, and `[a //c]` closes its group (the in-group `//` copy
        // stops at the closer).
        for text in ["ECHO a//b", "ECHO [a //c]"] {
            assert_parity_string_only(text);
        }
        let steps = crate::parse_script("ECHO a//b", lower).expect("joint slashes parse");
        match &steps[..] {
            [s] => assert!(
                matches!(&s.kind, StepKind::Echo(a) if a.as_str() == "a//b"),
                "joint `//` must glue literally: {s:?}"
            ),
            _ => panic!("one step: {steps:?}"),
        }
        let steps = crate::parse_script("ECHO [a //c]", lower).expect("group must close");
        assert_eq!(steps.len(), 1, "one step: {steps:?}");
        // Full content survives literally: the mock joins WRITE args
        // with spaces, so the round trip is byte-exact here.
        let steps = crate::parse_script("WRITE f [a //c]", lower).expect("group must close");
        match &steps[..] {
            [s] => assert!(
                matches!(&s.kind, StepKind::Write { contents: Some(c), .. } if c.as_str() == "[a //c]"),
                "group content must survive literally: {s:?}"
            ),
            _ => panic!("one step: {steps:?}"),
        }
    }

    #[test]
    fn block_comment_in_group_closes_like_line_comment() {
        // `[a /* c]` reads literally on the old backend (first arg
        // `[a`, joined `[a /* c]`), so the in-group `/*` copy breaks
        // at the depth-zero closer exactly like `//` does. The bare
        // `/*` reads literally too.
        for text in ["ECHO [a /* c]", "WRITE f [a /* c]", "ECHO /*"] {
            assert_parity_string_only(text);
        }
        let steps = crate::parse_script("ECHO /*", lower).expect("bare block open parses");
        match &steps[..] {
            [s] => assert!(
                matches!(&s.kind, StepKind::Echo(a) if a.as_str() == "/*"),
                "bare `/*` must stay literal: {s:?}"
            ),
            _ => panic!("one step: {steps:?}"),
        }
        let steps = crate::parse_script("WRITE f [a /* c]", lower).expect("group must close");
        match &steps[..] {
            [s] => assert!(
                matches!(&s.kind, StepKind::Write { contents: Some(c), .. } if c.as_str() == "[a /* c]"),
                "group content must survive literally: {s:?}"
            ),
            _ => panic!("one step: {steps:?}"),
        }
        // Terminated spans keep working through the same path: the
        // run carries its closer, so math still gets first refusal.
        let steps = crate::parse_script("WRITE f [a /* c */ d]", lower).expect("group must close");
        match &steps[..] {
            [s] => assert!(
                matches!(&s.kind, StepKind::Write { contents: Some(c), .. } if c.as_str() == "[a /* c */ d]"),
                "terminated group content must survive: {s:?}"
            ),
            _ => panic!("one step: {steps:?}"),
        }
    }

    #[test]
    fn single_quoted_multiline_keeps_line_tracking() {
        // The `'` arm counts embedded newlines like the `"` arm, so the
        // statement after a multiline single-quoted string keeps its
        // own lines (func-docs stamping keys off them).
        let text = "ECHO 'a\nb'\nECHO c";
        assert_parity_string_only(text);
        let steps = crate::parse_script(text, lower).expect("must parse");
        assert_eq!(steps.len(), 2, "two steps: {steps:?}");
        assert_eq!((steps[0].line, steps[0].col), (1, 1));
        assert_eq!((steps[1].line, steps[1].col), (3, 1), "{steps:?}");
    }

    #[test]
    fn token_and_string_paths_agree_on_guarded_commands() {
        for text in [
            "[env:X] ECHO hi",
            "[env:A] [os:linux] ECHO hi",
            "[os:macos] WRITE x",
            "[not(os:windows)] WRITE f x",
            "[any(os:macos, os:linux)] ECHO hi",
            "[all(env:A, os:linux)] ECHO hi",
            "[eq(env:K, v)] ECHO hi",
            "[ne(env:K, v)] ECHO hi",
            "[bool:true] ECHO hi",
            "[arch:arm] ECHO hi",
            "[family:unix] ECHO hi",
            "[(os:linux)] ECHO hi",
            "[env:A, os:linux] ECHO hi",
            "WRITE x\n[env:X] ECHO hi",
            "[env:K] ECHO $x",
            "[__OXDOCK_INJECT_1__] ECHO hi",
            "[eq(env:K, \"a b\")] ECHO hi",
            "[\nenv:X\n] ECHO hi",
            // In-body brackets are raw text split on whitespace (probed
            // parity: `[a, b]` is args `"[a,"` + `"b]"`, quotes kept).
            "ECHO [a, b] hi",
            "WRITE f [env:X]",
            "ECHO [env:X] hi",
            "WRITE f [\"a b\"]",
            "ECHO foo[bar]baz",
            "ECHO [a ]",
            "ECHO [ a]",
            "WRITE out x [env:X]",
        ] {
            assert_parity(text);
        }
        // `rustc` lexes `'a` as a lifetime start and rejects the
        // space: string-path-only by construction.
        assert_parity_string_only("ECHO ['a b']");
    }

    #[test]
    fn token_and_string_paths_agree_on_calls_and_exact_args() {
        use crate::ast::{ModuleFuncs, ModuleTable};
        use std::collections::{HashMap, HashSet};
        let std_table = || ModuleTable {
            modules: HashMap::from([(
                crate::constants::STD_MODULE_NAME.to_string(),
                Some(ModuleFuncs {
                    func_names: HashSet::from(["LEN".to_string()]),
                }),
            )]),
        };
        fn lower_fn(name: &str, args: Vec<Arg>) -> ParseResult<StepKind> {
            test_lower_mock::lower(name, args)
        }
        // One table for both pathways: STD exports LEN.
        // Rebuilt per case (parse-time only, keeps borrows local).
        for text in [
            "LET $n: INT = STD::LEN(\"hi\")",
            "STD::LEN(\"hi\")",
            "LET $n: INT = STD::LEN(\"a\", \"b\")",
            "LET $s: STRING = INSPECT($x)",
            "INSPECT($x)",
            "LET $x: STRING = ECHO hi",
            "LET $t: STRING = WRITE x",
            "LET $o: STRING = RUN echo hi",
            "RUN [\"echo\", \"hi\"]",
            "RUN echo [a]",
            "LET $r: STRING = RUN [\"echo\"]",
            "ECHO K=v",
            "ECHO K = v",
            "ECHO K=a b",
            "ECHO K=a, b",
            "ECHO K=\"a b\"",
            "ECHO K=$x",
            "ECHO K=",
            "ECHO a = = b",
            "WRITE f K=v",
            "ECHO $a + $b",
            "ECHO $a==$b",
            "ECHO a $x b",
            "ECHO 5 + 3",
            "WRITE f ( \"hi\" )",
            "ECHO [a, b] hi",
            "ECHO {{x}}",
            "ECHO {{ $x }}",
            "ECHO $x=K",
            "ECHO a$x",
            "ECHO a$(x)",
            "ECHO K=$x tail",
            "EXPAND K1=$x K2=$y",
            "EXPAND a",
            "ENV K = v",
            "COPY a b",
            "ECHO foo[bar]baz",
            "LET $x: STRING = FOOBAR",
            "STD::LEN(\"hi\") ECHO bye",
            "LET $n: INT = STD::LEN(\"a\") ECHO bye",
            "TIMEOUT 10s STD::LEN(\"hi\")",
            "TIMEOUT 10s STD::LEN(\"hi\") ECHO bye",
            "LET $n: INT = STD::LEN(\"a\")STD::LEN(\"b\")",
        ] {
            let table = std_table();
            let old =
                crate::parse_script_with_modules(text, lower_fn, HashSet::new(), table.clone())
                    .unwrap_or_else(|e| panic!("backend must parse parity script {text:?}: {e}"));
            let reserved = HashSet::new();
            let ctx = ParseCtx::empty(&lower_fn, &table, &reserved);
            let toks = crate::tok::lex_str(text).expect("string lex must succeed");
            let new = parse_tokens_with_ctx(&toks, &ctx)
                .unwrap_or_else(|e| panic!("token path must parse {text:?}: {e}"));
            assert_eq!(new, old, "token/string-lex mismatch for {text:?}");
            #[cfg(feature = "proc-macro-api")]
            {
                let ts: proc_macro2::TokenStream = text.parse().expect("must tokenize");
                let toks = crate::tok::lex_tokens(&ts).expect("token lex must succeed");
                let new = parse_tokens_with_ctx(&toks, &ctx)
                    .unwrap_or_else(|e| panic!("token path must parse token {text:?}: {e}"));
                assert_eq!(new, old, "v2/token-lex mismatch for {text:?}");
            }
        }
    }

    #[test]
    fn placeholder_bare_calls_resolve_like_statements() {
        // `{{ NAME(args) }}` obeys exactly the statement-position
        // scope rule: `IMPORT [MOD]` brings the names into scope,
        // unimported names fail naming the fix, ambiguity fails
        // closed. The rewrite below is byte-identical past the
        // qualified head, so expansion sees the same args.
        use crate::ast::{ModuleFuncs, ModuleTable};
        use std::collections::{HashMap, HashSet};
        let table = || ModuleTable {
            modules: HashMap::from([
                (
                    crate::constants::STD_MODULE_NAME.to_string(),
                    Some(ModuleFuncs {
                        func_names: HashSet::from(["LEN".to_string()]),
                    }),
                ),
                (
                    "OTHER".to_string(),
                    Some(ModuleFuncs {
                        func_names: HashSet::from(["LEN".to_string()]),
                    }),
                ),
            ]),
        };
        fn lower_fn(name: &str, args: Vec<Arg>) -> ParseResult<StepKind> {
            test_lower_mock::lower(name, args)
        }
        fn echo_text(steps: &[crate::Step]) -> String {
            // Modules-only imports record self-import markers ahead of
            // the meaningful steps: skip them, like every shape test.
            let meaningful: Vec<&crate::Step> = steps
                .iter()
                .filter(|s| s.kind.bare_module_marker().is_none())
                .collect();
            match meaningful.as_slice() {
                [s] => match &s.kind {
                    StepKind::Echo(Arg::String(text, _)) => text.clone(),
                    other => panic!("expected ECHO string, got {other:?}"),
                },
                _ => panic!("expected one step, got {steps:?}"),
            }
        }
        fn parse(text: &str, table: ModuleTable) -> ParseResult<Vec<crate::Step>> {
            crate::parse_script_with_modules(text, lower_fn, HashSet::new(), table)
        }
        // Imported bare names qualify; everything else rides through
        // byte-identical for the runtime to handle as before.
        let text = "IMPORT [STD]\nECHO \"n: {{ LEN($x) }}\"\n";
        let out = echo_text(&parse(text, table()).expect("imported bare call parses"));
        assert_eq!(out, "n: {{ STD::LEN($x) }}", "bare call qualifies: {out}");
        let text = "IMPORT [STD]\nECHO \"n: {{ STD::LEN($x) }}\"\n";
        let out = echo_text(&parse(text, table()).expect("qualified parses"));
        assert_eq!(
            out, "n: {{ STD::LEN($x) }}",
            "qualified keys stay untouched: {out}"
        );
        let text = "IMPORT [STD]\nECHO \"hi {{ $x }} and {{ bare }} and {{ env:K }}\"\n";
        let out = echo_text(&parse(text, table()).expect("non-calls parse"));
        assert_eq!(
            out, "hi {{ $x }} and {{ bare }} and {{ env:K }}",
            "non-call keys stay untouched: {out}"
        );
        let text = "IMPORT [STD]\nECHO \"lit \\{{ LEN($x) }}\"\n";
        let out = echo_text(&parse(text, table()).expect("escaped parses"));
        assert_eq!(
            out, "lit \\{{ LEN($x) }}",
            "escaped openers stay literal: {out}"
        );
        // Nested bodies resolve against the enclosing imports, exactly
        // like statement-position calls in the same body.
        let text = indoc! {r#"
            IMPORT [STD]
            FUNC F(): VOID {
            ECHO "n: {{ LEN($x) }}"
            }
        "#};
        let steps = parse(text, table()).expect("nested bare call parses");
        let body = steps.iter().find_map(|s| match &s.kind {
            StepKind::FuncDef { body, .. } => Some(body),
            _ => None,
        });
        match body.map(Vec::as_slice) {
            Some([inner]) => match &inner.kind {
                StepKind::Echo(Arg::String(echoed, _)) => assert_eq!(
                    echoed, "n: {{ STD::LEN($x) }}",
                    "nested body qualifies: {echoed}"
                ),
                other => panic!("expected nested ECHO, got {other:?}"),
            },
            _ => panic!("expected one FUNC with one body step, got {steps:?}"),
        };
        // Neighboring placeholders keep their exact bytes: only the
        // head span changes, so payloads never lose formatting.
        let text = "IMPORT [STD]\nECHO \"Call {{ LEN($x) }} and value {{ $y }}\"\n";
        let out = echo_text(&parse(text, table()).expect("mixed template parses"));
        assert_eq!(
            out, "Call {{ STD::LEN($x) }} and value {{ $y }}",
            "only the head span changes: {out}"
        );
        // Unimported bare names fail exactly like statement position:
        // qualify it or add the import.
        let err = parse("ECHO \"n: {{ LEN($x) }}\"\n", table()).expect_err("must fail");
        assert!(
            err.to_string().contains("unknown function `LEN`")
                && err.to_string().contains("or add `IMPORT"),
            "names the fix: {err}"
        );
        // Two exporters fail closed instead of picking one.
        let err = parse(
            "IMPORT [STD]\nIMPORT [OTHER]\nECHO \"n: {{ LEN($x) }}\"\n",
            table(),
        )
        .expect_err("must fail");
        assert!(
            err.to_string().contains("ambiguous function `LEN`"),
            "ambiguity fails closed: {err}"
        );
        // Both lexing pathways agree on rewritten templates.
        let text = "IMPORT [STD]\nECHO \"n: {{ LEN($x) }} and {{ $y }}\"\n";
        let table = table();
        let old = crate::parse_script_with_modules(text, lower_fn, HashSet::new(), table.clone())
            .expect("string path parses");
        let reserved = HashSet::new();
        let ctx = ParseCtx::empty(&lower_fn, &table, &reserved);
        let toks = crate::tok::lex_str(text).expect("string lex must succeed");
        let new = parse_tokens_with_ctx(&toks, &ctx).expect("token path parses");
        assert_eq!(new, old, "token/string-lex mismatch for {text:?}");
    }

    #[test]
    fn placeholder_bare_calls_qualify_in_expr_positions() {
        // Regression: `walk_raw_strings_mut` skips `Assign`/`Set`/
        // `Call`/`Return`/`If`/`For`/`While`, so `LET`/`RETURN`/call
        // args/list/map literals never qualified and failed at
        // runtime as undefined variables. Both carriers now qualify.
        use crate::ast::{ModuleFuncs, ModuleTable};
        use std::collections::{HashMap, HashSet};
        let table = || ModuleTable {
            modules: HashMap::from([(
                crate::constants::STD_MODULE_NAME.to_string(),
                Some(ModuleFuncs {
                    func_names: HashSet::from(["LEN".to_string()]),
                }),
            )]),
        };
        fn lower_fn(name: &str, args: Vec<Arg>) -> ParseResult<StepKind> {
            test_lower_mock::lower(name, args)
        }
        fn parse(text: &str, table: ModuleTable) -> ParseResult<Vec<crate::Step>> {
            // Modules-only imports record self-import markers ahead of
            // the meaningful steps: strip them like every shape test.
            Ok(
                crate::parse_script_with_modules(text, lower_fn, HashSet::new(), table)?
                    .into_iter()
                    .filter(|s| s.kind.bare_module_marker().is_none())
                    .collect(),
            )
        }
        // LET string literal qualifies.
        let steps = parse(
            "IMPORT [STD]\nLET $s: STRING = \"n: {{ LEN($x) }}\"\n",
            table(),
        )
        .expect("LET template parses");
        match &steps[0].kind {
            StepKind::Bind {
                rhs: BindRhs::Expr(expr),
                ..
            } => match expr {
                Expr::Literal(value) => assert_eq!(
                    value.as_str().unwrap_or_default(),
                    "n: {{ STD::LEN($x) }}",
                    "LET qualifies"
                ),
                other => panic!("expected literal, got {other:?}"),
            },
            other => panic!("expected Bind, got {other:?}"),
        }
        // RETURN string literal qualifies.
        let steps = parse(
            "IMPORT [STD]\nFUNC F(): STRING {\nRETURN \"n: {{ LEN($x) }}\"\n}\n",
            table(),
        )
        .expect("RETURN template parses");
        let body = steps.iter().find_map(|s| match &s.kind {
            StepKind::FuncDef { body, .. } => Some(body),
            _ => None,
        });
        match body.map(Vec::as_slice) {
            Some([inner]) => match &inner.kind {
                StepKind::Return { expr, .. } => match &**expr {
                    Expr::Literal(value) => assert_eq!(
                        value.as_str().unwrap_or_default(),
                        "n: {{ STD::LEN($x) }}",
                        "RETURN qualifies"
                    ),
                    other => panic!("expected literal, got {other:?}"),
                },
                other => panic!("expected RETURN, got {other:?}"),
            },
            _ => panic!("expected one FUNC, got {steps:?}"),
        }
        // Call args, list and map literals qualify.
        let steps = parse(
            "IMPORT [STD]\nLET $y: INT = LEN(\"b: {{ LEN($x) }}\")\n",
            table(),
        )
        .expect("call-arg template parses");
        let rendered = format!("{:?}", steps[0].kind);
        assert!(
            rendered.contains("STD::LEN"),
            "call arg qualifies: {rendered}"
        );
        let steps = parse(
            "IMPORT [STD]\nLET $l: LIST<STRING> = [\"{{ LEN($x) }}\"]\n",
            table(),
        )
        .expect("list template parses");
        let rendered = format!("{:?}", steps[0].kind);
        assert!(rendered.contains("STD::LEN"), "list qualifies: {rendered}");
        // Compound placeholders are not single calls: they pass
        // through untouched (no partial rewrite) for the runtime to
        // fail closed on the whole key.
        let text = "IMPORT [STD]\nECHO \"v: {{ LEN($a) + LEN($b) }}\"\n";
        let steps = parse(text, table()).expect("compound parses");
        match &steps[0].kind {
            StepKind::Echo(Arg::String(echoed, _)) => assert_eq!(
                echoed, "v: {{ LEN($a) + LEN($b) }}",
                "compound untouched: {echoed}"
            ),
            other => panic!("expected ECHO string, got {other:?}"),
        }
        // Quoted parens inside args do not end the call early.
        let text = "IMPORT [STD]\nECHO 'v: {{ LEN(\"a(b\") }}'\n";
        let steps = parse(text, table()).expect("quoted paren parses");
        match &steps[0].kind {
            StepKind::Echo(Arg::String(echoed, _)) => assert_eq!(
                echoed, "v: {{ STD::LEN(\"a(b\") }}",
                "quoted paren qualifies: {echoed}"
            ),
            other => panic!("expected ECHO string, got {other:?}"),
        }
        // Single-quoted args balance the same way.
        let text = "IMPORT [STD]\nECHO \"v: {{ LEN('a(b') }}\"\n";
        let steps = parse(text, table()).expect("single-quoted paren parses");
        match &steps[0].kind {
            StepKind::Echo(Arg::String(echoed, _)) => assert_eq!(
                echoed, "v: {{ STD::LEN('a(b') }}",
                "single-quoted paren qualifies: {echoed}"
            ),
            other => panic!("expected ECHO string, got {other:?}"),
        }
        // `WithIo` boxes its inner command directly (no recursive
        // statement pass), so the qualifier must descend into it.
        // `LET $p: PIPE` plus bindings keep the shape realistic.
        let text = "IMPORT [STD]\nLET $p: PIPE\nWITH_IO [stdout=$p] ECHO 'v: {{ LEN($x) }}'\n";
        let steps = parse(text, table()).expect("with-io template parses");
        match &steps[1].kind {
            StepKind::WithIo { cmd, .. } => {
                let rendered = format!("{cmd:?}");
                assert!(
                    rendered.contains("STD::LEN"),
                    "with-io inner qualifies: {rendered}"
                );
            }
            other => panic!("expected WithIo, got {other:?}"),
        }
        // Single-command wrappers build synthetic body steps without a
        // recursive pass: `TIMEOUT 5s <cmd>` and `ASYNC <cmd>` share
        // the outer frame, so the qualifier must descend into bodies.
        let text = "IMPORT [STD]\nTIMEOUT 5s ECHO 't: {{ LEN($x) }}'\n";
        let steps = parse(text, table()).expect("timeout template parses");
        let rendered = format!("{:?}", steps[0].kind);
        assert!(
            rendered.contains("STD::LEN"),
            "timeout single qualifies: {rendered}"
        );
        let text = "IMPORT [STD]\nLET $h: HANDLE<ANY> = ASYNC ECHO 'a: {{ LEN($x) }}'\n";
        let steps = parse(text, table()).expect("async template parses");
        let rendered = format!("{:?}", steps[0].kind);
        assert!(
            rendered.contains("STD::LEN"),
            "async single qualifies: {rendered}"
        );
        // Brace bodies keep their own frames: the outer qualifier must
        // never re-walk them. A valid nested body qualifies via its own
        // recursive pass, and an unknown callee inside one fails with
        // the inner position, never re-resolved against the outer frame.
        let text = "IMPORT [STD]\nIF true {\nECHO 'v: {{ LEN($x) }}'\n}\n";
        let steps = parse(text, table()).expect("nested body qualifies");
        let rendered = format!("{:?}", steps[0].kind);
        assert!(
            rendered.contains("STD::LEN"),
            "nested IF body qualifies via its own frame: {rendered}"
        );
        let err = parse(
            "IMPORT [STD]\nIF true {\nECHO 'v: {{ NOPE($x) }}'\n}\n",
            table(),
        )
        .expect_err("nested unknown must fail");
        assert!(
            err.to_string().contains("unknown function `NOPE`"),
            "nested unknown names culprit: {err}"
        );
    }

    #[test]
    fn block_conditions_name_unknown_callees() {
        // Regression: an unknown callee in a block header condition
        // used to miss to the generic `IF needs a condition and a
        // block` hint. Classified resolution failures now propagate
        // and name the culprit on all four speculative headers.
        use crate::ast::{ModuleFuncs, ModuleTable};
        use std::collections::{HashMap, HashSet};
        let table = || ModuleTable {
            modules: HashMap::from([(
                crate::constants::STD_MODULE_NAME.to_string(),
                Some(ModuleFuncs {
                    func_names: HashSet::from(["LEN".to_string()]),
                }),
            )]),
        };
        fn lower_fn(name: &str, args: Vec<Arg>) -> ParseResult<StepKind> {
            test_lower_mock::lower(name, args)
        }
        fn parse(text: &str, table: ModuleTable) -> ParseResult<Vec<crate::Step>> {
            crate::parse_script_with_modules(text, lower_fn, HashSet::new(), table)
        }
        for text in [
            "IMPORT [STD]\nIF NOPE($x) == 0 {\nECHO hi\n}\n",
            "IMPORT [STD]\nIF LEN($x) == 0 {\nECHO hi\n} ELSE IF NOPE($x) == 1 {\nECHO yo\n}\n",
            "IMPORT [STD]\nWHILE NOPE($x) > 0 {\nECHO hi\n}\n",
            "IMPORT [STD]\nFOR $i: STRING IN NOPE($x) {\nECHO $i\n}\n",
        ] {
            let err = parse(text, table()).expect_err("unknown callee must fail");
            assert!(
                err.to_string().contains("unknown function `NOPE`"),
                "names the culprit: {err}"
            );
        }
        // Unclassified shape misses still miss (the exact generic
        // hint comes from the real dispatcher, which the mock lacks).
        parse("IF {\nECHO hi\n}\n", table()).expect_err("empty condition must still fail");
    }

    #[test]
    fn token_and_string_paths_agree_on_let_set_return() {
        for text in [
            "LET $x: INT = 1",
            "LET $s: STRING = \"hi\"",
            "LET $b: BOOL = true",
            "LET $f: FLOAT = 1.5",
            "LET $p: PIPE",
            "LET $l: LIST<STRING> = [\"a\", \"b\"]",
            "LET $e: LIST<STRING> = []",
            "LET $m: MAP = {k: 1}",
            "LET $m2: MAP = {\"a b\": 2, k: [1, 2]}",
            "LET $n: INT = $a + $b",
            "LET $c: BOOL = ($a == 3) && ($b == 4)",
            "LET $g: BOOL = !$ok",
            "LET $nn: BOOL = true && false",
            "LET $e2: STRING = env:HOME",
            "LET $k: STRING = $a.b.c",
            "LET $u: INT = -5",
            "LET $v: INT = 9223372036854775807",
            "LET $min: INT = -9223372036854775808",
            "LET $w: INT = 1_000",
            "LET $z: STRING = a/b",
            "LET $d: STRING = -f",
            "LET $t: STRING = 30s",
            "LET $q: STRING = \"\"\"hi\"\"\"",
            "LET $f2: FLOAT = 2 * -3",
            "LET $o: BOOL = 2 + 3 > 4",
            "LET $l2: LIST< MAP > = []",
            "LET $a1: INT = 1 + 2",
            "LET $s1: INT = 10 - 4 - 3",
            "LET $m1: INT = 2 * 3 + 4",
            "LET $x1: BOOL = 1 < 2 == true",
            "LET $or: BOOL = $a || $b",
            "LET $dbl: BOOL = !!$x",
            "LET $ver: STRING = 1.0.0",
            "LET $dash: STRING = a-b",
            "LET $div: INT = 4 / 2",
            "LET $bad: INT = 1__0 + 0",
            "LET $strdiv: STRING = 4/2",
            "LET $sp: INT = $a - $b",
            "$x = 1",
            "$x = $a + 1",
            "RETURN 1",
            KEYWORD_RETURN,
            "RETURN $x",
            "[env:X] LET $x: INT = 1",
            "[os:linux] $x = 2",
        ] {
            assert_parity(text);
        }
    }

    #[test]
    fn malformed_shapes_fail_on_both_paths() {
        // Malformed shapes fail on both lexers (messages may differ;
        // success/failure must agree). Unbalanced groups fail even
        // earlier, at lex time: both layers reject, which is what the
        // oracle pins.
        for text in [
            "[a] ECHO hi",
            "[os:atari] ECHO hi",
            "[foo:bar] ECHO hi",
            "[any(os:linux)] ECHO hi",
            "[all()] ECHO hi",
            "[env:] ECHO hi",
            "[eq(env:K)] ECHO hi",
            "[not] ECHO hi",
            "ECHO [a;b]",
            "ECHO (a;b)",
            "ECHO a;b",
            "LET $x = 1",
            "LET $s: STRING",
            "LET $x: INT = 1 2",
            "LET $x: INT = (1",
            "LET $x: INT = 9223372036854775808",
            "$x =",
            "RETURN (",
            "[env:X]",
            "LET $x: INT = $a == $b == $c",
            "LET $x: BOOL = $a < $b < $c",
            "LET $bs: STRING = a\\nb",
            "FOO(\"a\")",
            "FOO (\"a\")",
            "ECHO FOO(\"a\")",
            "ECHO(\"hi\")",
            "RUN [a] extra",
            "RUN[\"a\"]",
            "TIMEOUT 10s RUN[\"a\"]",
            "LET $r: STRING = RUN[\"a\"]",
            "LET $e: STRING = ECHO",
            "ENV A=1 B=2",
            "EXPAND \"a b\" c",
            "ECHO {a}",
            "ECHO K=${x}",
            "[!env:A==1] RUN echo no",
            "run echo hi",
            "LET $x: STRING = AWAIT",
            "LET $o: STRING = CANCEL $t",
            "LET $x: STRING = ASYNC",
            "LET $x: STRING = WITH_IO",
            "LET $x: STRING = TIMEOUT",
            "LET $x: STRING = ISOLATED",
            "LET $x: STRING = ISOLATED ECHO hi",
            "COPY A=1",
            "WITH_IO [rows=40] RUN echo hi",
            "WITH_IO [tty] ECHO hi",
            "WITH_IO [tty, stderr=$p] RUN echo hi",
            "WITH_IO [tty=$p] RUN echo hi",
            "WITH_IO [cols=0] RUN echo hi",
            "WITH_IO [cols=65536] RUN echo hi",
            "WITH_IO [] ECHO hi",
            "WITH_IO stdin=$p ECHO hi",
            "WITH_IO [STDIN=$p] ECHO hi",
            "WITH_IO [rows] RUN echo hi",
            KEYWORD_WITH_IO,
            "WITH_IO [stdout=$p]",
            "WITH_IO [stdin=$p]\n[os:linux] { ECHO hi }",
            "WITH_IO [stdin=$p] { }",
            "WITH_IO[stdin=$p] ECHO hi",
            "WITH_IO [stdin=$p]ECHO hi",
            "WITH_IO [stdin=$p] {{ $x }}",
            "ASYNC WITH_IO [stdout=$p] ECHO hi",
            "WITH_IO [stdin=$p] AWAIT $t",
            "ASYNC AWAIT $t",
            "WITH_IO [stdin=$p] RETURN \"hi\"",
            "ASYNC RETURN \"hi\"",
            "TIMEOUT 10s RETURN \"hi\"",
            "TIMEOUT banana ECHO hi",
            "TIMEOUT 10ss ECHO hi",
            "TIMEOUT 10 s ECHO hi",
            "TIMEOUT -5s ECHO hi",
            "TIMEOUT 0s ECHO hi",
            KEYWORD_TIMEOUT,
            "TIMEOUT 10s",
            "TIMEOUT { ECHO hi }",
            "TIMEOUT \"10s\"",
            "TIMEOUT 10s{ECHO hi}",
            "TIMEOUT 10sECHO hi",
            "TIMEOUT 10s {{ $d }}",
            "TIMEOUT 10s { $d }",
            "TIMEOUT { $d } ECHO hi",
            KEYWORD_ASYNC,
            KEYWORD_ISOLATED,
            "ISOLATED{ECHO hi}",
            KEYWORD_AWAIT,
            KEYWORD_CANCEL,
            "AWAIT t",
            "AWAIT $",
            "AWAIT $t extra",
            "CANCEL $t extra",
            "TIMEOUT 5s INHERIT_ENV [M]",
            "TIMEOUT 5s { INHERIT_ENV [M] }",
            "ASYNC { INHERIT_ENV [M] }",
            "LET $x: STRING = INHERIT_ENV [M]",
            "TIMEOUT 10s WITH_IO [stdin=$p] { ECHO hi }",
            "ISOLATED WITH_IO [stdin=$p] { ECHO hi }",
            "TIMEOUT 10s AWAIT $ t",
            "LET $o: STRING = AWAIT $ t",
            "ISOLATED AWAIT $ t",
            "WITH_IO [stdin=$p] CANCEL $ t",
            "LET $ x: INT = 1",
            "LET $x: STRING = WITH_IO [stdin=$p] { ECHO hi }",
            "LET $x: STRING = WITH_IO [stdin=$p] ASYNC",
            "LET $w: HANDLE = WITH_IO [stdin=$p] ASYNC { ECHO a\nECHO b }",
            "LET $x: STRING = WITH_IO [stdout=$p] ECHO hi",
            "LET $x: STRING = TIMEOUT 10s AWAIT $t",
            "LET $x: STRING = CANCEL $t",
            "LET $x: STRING = ASYNC",
            "LET $x: STRING = WITH_IO",
            "TIMEOUT 10s LET $x: INT = 1",
            "LET $x: STRING = FOO bar",
            "LET(\"a\")",
            "AWAIT($t)",
            "CANCEL($t)",
            "TIMEOUT(\"10s\") ECHO hi",
            "RETURN ECHO bye",
        ] {
            match crate::tok::lex_str(text) {
                Err(_) => {
                    assert!(
                        crate::parse_script(text, lower).is_err(),
                        "backend must also reject lex-broken input: {text:?}"
                    );
                    continue;
                }
                Ok(toks) => {
                    assert!(
                        parse_tokens(&toks, lower).is_err(),
                        "v2 must explicitly reject (not silently drift): {text:?}"
                    );
                }
            }
            assert!(
                crate::parse_script(text, lower).is_err(),
                "backend must also reject (oracle agreement): {text:?}"
            );
        }
        // No deferred shapes remain: every statement-level block and
        // inline-block expression parses natively.
    }

    #[test]
    fn trailing_comma_parses_exactly_like_comma_free_in_every_list_position() {
        // One rule, owned by `split_top_commas`: a trailing comma
        // (same-line or multi-line) parses exactly like the
        // comma-free spelling at every bracket/paren list position.
        // Pairs keep identical line layouts, so full step equality
        // (kinds plus line/col) must hold, and the parity oracle
        // pins string/token agreement (plus the proc-macro token
        // stream when that feature is on).
        let pairs: [(&str, &str); 12] = [
            (
                indoc! {r#"
                    INHERIT_ENV [
                    HOME,
                    PATH
                    ]
                    ECHO ok"#},
                indoc! {r#"
                    INHERIT_ENV [
                    HOME,
                    PATH,
                    ]
                    ECHO ok"#},
            ),
            (
                "INHERIT_ENV [HOME, PATH]\nECHO ok\n",
                "INHERIT_ENV [HOME, PATH,]\nECHO ok\n",
            ),
            (
                indoc! {r#"
                    ISOLATED {
                    INHERIT_ENV [
                    HOME
                    ]
                    ECHO ok
                    }"#},
                indoc! {r#"
                    ISOLATED {
                    INHERIT_ENV [
                    HOME,
                    ]
                    ECHO ok
                    }"#},
            ),
            (
                indoc! {r#"
                    LET $l: LIST<STRING> = [
                    "a",
                    "b"
                    ]
                    ECHO ok"#},
                indoc! {r#"
                    LET $l: LIST<STRING> = [
                    "a",
                    "b",
                    ]
                    ECHO ok"#},
            ),
            (
                "LET $l: LIST<STRING> = [\"a\", \"b\"]\nECHO ok\n",
                "LET $l: LIST<STRING> = [\"a\", \"b\",]\nECHO ok\n",
            ),
            (
                indoc! {r#"
                    LET $m: MAP = {
                    "k": "v"
                    }
                    ECHO ok"#},
                indoc! {r#"
                    LET $m: MAP = {
                    "k": "v",
                    }
                    ECHO ok"#},
            ),
            (
                "LET $m: MAP = {\"k\": \"v\"}\nECHO ok\n",
                "LET $m: MAP = {\"k\": \"v\",}\nECHO ok\n",
            ),
            (
                indoc! {r#"
                    RUN [
                    "echo",
                    "hi"
                    ]"#},
                indoc! {r#"
                    RUN [
                    "echo",
                    "hi",
                    ]"#},
            ),
            ("RUN [\"echo\", \"hi\"]\n", "RUN [\"echo\", \"hi\",]\n"),
            (
                indoc! {r#"
                    WITH_IO [
                    stdout=$p
                    ] ECHO hi"#},
                indoc! {r#"
                    WITH_IO [
                    stdout=$p,
                    ] ECHO hi"#},
            ),
            (
                "WITH_IO [stdout=$p] ECHO hi\n",
                "WITH_IO [stdout=$p,] ECHO hi\n",
            ),
            (
                "REMOTE host [$x] {\nECHO hi\n}\n",
                "REMOTE host [$x,] {\nECHO hi\n}\n",
            ),
        ];
        for (control, trailing) in pairs {
            assert_parity(control);
            assert_parity(trailing);
            let want = crate::parse_script(control, lower)
                .unwrap_or_else(|e| panic!("comma-free script must parse {control:?}: {e}"));
            let got = crate::parse_script(trailing, lower)
                .unwrap_or_else(|e| panic!("trailing-comma script must parse {trailing:?}: {e}"));
            assert_eq!(
                got, want,
                "trailing comma must parse exactly like comma-free: {trailing:?}"
            );
        }
        // Module-resolving positions ride the STD table (the default
        // table is empty): `IMPORT [STD,]` and call arguments, both
        // frontends plus the proc-macro token stream when on.
        use crate::ast::{ModuleFuncs, ModuleTable};
        use std::collections::{HashMap, HashSet};
        let std_table = || ModuleTable {
            modules: HashMap::from([(
                crate::constants::STD_MODULE_NAME.to_string(),
                Some(ModuleFuncs {
                    func_names: HashSet::from(["LEN".to_string()]),
                }),
            )]),
        };
        let module_pairs: [(&str, &str); 4] = [
            (
                indoc! {r#"
                    IMPORT [
                    STD
                    ]
                    ECHO ok"#},
                indoc! {r#"
                    IMPORT [
                    STD,
                    ]
                    ECHO ok"#},
            ),
            ("IMPORT [STD]\nECHO ok\n", "IMPORT [STD,]\nECHO ok\n"),
            (
                indoc! {r#"
                    LET $n: INT = STD::LEN(
                    "hi"
                    )"#},
                indoc! {r#"
                    LET $n: INT = STD::LEN(
                    "hi",
                    )"#},
            ),
            (
                "LET $n: INT = STD::LEN(\"hi\")\n",
                "LET $n: INT = STD::LEN(\"hi\",)\n",
            ),
        ];
        for (control, trailing) in module_pairs {
            for text in [control, trailing] {
                let table = std_table();
                let old =
                    crate::parse_script_with_modules(text, lower, HashSet::new(), table.clone())
                        .unwrap_or_else(|e| {
                            panic!("backend must parse module script {text:?}: {e}")
                        });
                let reserved = HashSet::new();
                let ctx = ParseCtx::empty(&lower, &table, &reserved);
                let toks = crate::tok::lex_str(text).expect("string lex must succeed");
                let new = parse_tokens_with_ctx(&toks, &ctx).unwrap_or_else(|e| {
                    panic!("token path must parse module script {text:?}: {e}")
                });
                assert_eq!(new, old, "token/string-lex mismatch for {text:?}");
                #[cfg(feature = "proc-macro-api")]
                {
                    let ts: proc_macro2::TokenStream = text.parse().expect("must tokenize");
                    let toks = crate::tok::lex_tokens(&ts).expect("token lex must succeed");
                    let new = parse_tokens_with_ctx(&toks, &ctx).unwrap_or_else(|e| {
                        panic!("token path must parse module script {text:?}: {e}")
                    });
                    assert_eq!(new, old, "v2/token-lex mismatch for {text:?}");
                }
            }
            let table = std_table();
            let want = crate::parse_script_with_modules(control, lower, HashSet::new(), table)
                .expect("comma-free module script must parse");
            let table = std_table();
            let got = crate::parse_script_with_modules(trailing, lower, HashSet::new(), table)
                .unwrap_or_else(|e| {
                    panic!("trailing-comma module script must parse {trailing:?}: {e}")
                });
            assert_eq!(
                got, want,
                "trailing comma must parse exactly like comma-free: {trailing:?}"
            );
        }
    }

    #[test]
    fn trailing_comma_rule_rejects_empty_items_elsewhere() {
        // Only the final segment drops: leading, doubled, and
        // comma-only lists still fail loudly instead of swallowing
        // an empty item.
        for text in [
            // List literals: doubled, leading, comma-only.
            "LET $l: LIST<STRING> = [\"a\",, \"b\"]",
            "LET $l: LIST<STRING> = [, \"a\"]",
            "LET $l: LIST<STRING> = [,]",
            // Map literals: doubled, comma-only.
            "LET $m: MAP = {\"k\": \"v\",, \"k2\": \"v2\"}",
            "LET $m: MAP = {,}",
            // `WITH_IO` bindings: doubled, comma-only.
            "WITH_IO [stdout=$p,,] ECHO hi",
            "WITH_IO [,] ECHO hi",
            // `REMOTE` bindings: doubled, comma-only.
            "REMOTE host [$x,,] {\nECHO hi\n}",
            "REMOTE host [,] {\nECHO hi\n}",
            // `EXPORT` names: comma-only, doubled, explicit-kind comma-only.
            "EXPORT [,]",
            "EXPORT [FOO,, BAR]",
            "EXPORT FUNC [,]",
        ] {
            assert!(
                crate::parse_script(text, lower).is_err(),
                "empty item must fail: {text}"
            );
        }
        // Module-resolving positions ride the STD table (the default
        // table above is empty): the comma-free control parses, so
        // rejection below names the comma, never module resolution.
        use crate::ast::{ModuleFuncs, ModuleTable};
        use std::collections::{HashMap, HashSet};
        let std_table = || ModuleTable {
            modules: HashMap::from([(
                crate::constants::STD_MODULE_NAME.to_string(),
                Some(ModuleFuncs {
                    func_names: HashSet::from(["LEN".to_string()]),
                }),
            )]),
        };
        crate::parse_script_with_modules(
            "LET $n: INT = STD::LEN(\"hi\")",
            lower,
            HashSet::new(),
            std_table(),
        )
        .expect("comma-free call must parse under the STD table");
        for text in [
            "LET $n: INT = STD::LEN(\"hi\",,)",
            "LET $n: INT = STD::LEN(,)",
            "LET $n: INT = STD::LEN(,\"hi\")",
            "IMPORT [,]\nECHO ok\n",
            "IMPORT [STD,,]\nECHO ok\n",
        ] {
            let err = crate::parse_script_with_modules(text, lower, HashSet::new(), std_table())
                .expect_err(&format!("empty item must fail: {text}"));
            let rendered = err.to_string();
            assert!(
                !rendered.contains("unknown module") && !rendered.contains("unknown function"),
                "rejection must name the comma shape, not resolution: {text}: {rendered}"
            );
        }
        for text in [
            "LET $n: INT = STD::LEN(\"hi\",,)",
            "LET $n: INT = STD::LEN(,)",
        ] {
            let err = crate::parse_script_with_modules(text, lower, HashSet::new(), std_table())
                .expect_err(&format!("empty arg must fail: {text}"));
            assert!(
                err.to_string().contains("missing expression operand"),
                "call-arg rejection must name the missing operand: {text}: {err}"
            );
        }
        // A comment line after the comma in `IMPORT` hits the keyed
        // bracket-comment diagnostic, never a silent parse.
        let err = crate::parse_script_with_modules(
            indoc! {r#"
                IMPORT [
                STD,
                // trailing comment
                ]
                ECHO ok"#},
            lower,
            HashSet::new(),
            std_table(),
        )
        .expect_err("comment inside IMPORT brackets must fail");
        assert!(
            err.to_string().contains("do not allow comments"),
            "IMPORT comment rejection must name the comment rule: {err}"
        );
    }

    #[test]
    fn split_top_commas_final_trivia_is_caller_declared() {
        // The splitter drops the final segment only when it holds
        // nothing but the caller's declared trivia: newline-only
        // callers keep comment segments as content, gap positions
        // drop them, and empty middle segments always survive.
        fn inner_of(text: &str) -> Vec<Tok> {
            let toks = crate::tok::lex_str(text).expect("must lex");
            match &toks[0].kind {
                TokKind::Group { inner, .. } => inner.clone(),
                other => panic!("expected bracket group, got {other:?}"),
            }
        }
        for trivia in [
            FinalTrivia::NewlinesOnly,
            FinalTrivia::NewlinesAndComments,
            FinalTrivia::GapNl,
        ] {
            let inner = inner_of("[a,]");
            assert_eq!(
                split_top_commas(&inner, trivia).len(),
                1,
                "same-line trailing comma drops in every mode: {trivia:?}"
            );
            let inner = inner_of("[a,\n]");
            assert_eq!(
                split_top_commas(&inner, trivia).len(),
                1,
                "multi-line trailing comma drops in every mode: {trivia:?}"
            );
            let inner = inner_of("[a,,]");
            let parts = split_top_commas(&inner, trivia);
            assert_eq!(
                parts.len(),
                2,
                "doubled comma keeps its empty item: {trivia:?}"
            );
            assert!(
                parts[1].is_empty(),
                "empty middle segment survives: {trivia:?}"
            );
            let inner = inner_of("[,]");
            let parts = split_top_commas(&inner, trivia);
            assert_eq!(
                parts.len(),
                1,
                "comma-only list keeps one empty segment: {trivia:?}"
            );
            assert!(
                parts[0].is_empty(),
                "comma-only segment is empty: {trivia:?}"
            );
        }
        // Whole-line `//` comments lex as comment tokens.
        let inner = inner_of("[a, // trailing\n]");
        assert_eq!(
            split_top_commas(&inner, FinalTrivia::NewlinesOnly).len(),
            2,
            "newline-only callers keep the comment segment"
        );
        assert_eq!(
            split_top_commas(&inner, FinalTrivia::NewlinesAndComments).len(),
            1,
            "comment-token callers drop the comment segment"
        );
        assert_eq!(
            split_top_commas(&inner, FinalTrivia::GapNl).len(),
            1,
            "gap callers drop the comment segment"
        );
        // Mid-line `/* */` lexes as punctuation: only `gap_nl`
        // skipping (the expression positions) treats it as trivia.
        let inner = inner_of("[a, /* trailing */]");
        assert_eq!(
            split_top_commas(&inner, FinalTrivia::NewlinesOnly).len(),
            2,
            "newline-only callers keep the punct comment segment"
        );
        assert_eq!(
            split_top_commas(&inner, FinalTrivia::NewlinesAndComments).len(),
            2,
            "comment-token callers keep the punct comment segment"
        );
        assert_eq!(
            split_top_commas(&inner, FinalTrivia::GapNl).len(),
            1,
            "gap callers drop the punct comment segment"
        );
    }

    #[test]
    fn trailing_comment_after_comma_keeps_caller_policy() {
        // Gap positions (list/map literals): a comment after the
        // trailing comma is gap trivia, exactly like the same
        // comment before the closing delimiter without a comma.
        for (control, trailing) in [
            (
                "LET $l: LIST<STRING> = [\"a\"]\n",
                "LET $l: LIST<STRING> = [\"a\", /* trailing */]\n",
            ),
            (
                "LET $m: MAP = {\"k\": \"v\"}\n",
                "LET $m: MAP = {\"k\": \"v\", /* trailing */}\n",
            ),
        ] {
            let want = crate::parse_script(control, lower)
                .unwrap_or_else(|e| panic!("comma-free script must parse {control:?}: {e}"));
            let got = crate::parse_script(trailing, lower)
                .unwrap_or_else(|e| panic!("trailing-comment script must parse {trailing:?}: {e}"));
            assert_eq!(
                got, want,
                "trailing comment must not change the parse: {trailing:?}"
            );
        }
        // Newline-only caller (`WITH_IO`): the same trailing comment
        // fails with and without the comma (strict miss, generic
        // lowering rejects it in the mock).
        for text in [
            indoc! {r#"
                WITH_IO [stdout=$p, # trailing
                ] ECHO hi"#},
            indoc! {r#"
                WITH_IO [stdout=$p # trailing
                ] ECHO hi"#},
        ] {
            assert!(
                crate::parse_script(text, lower).is_err(),
                "WITH_IO trailing comment must fail like the comma-free shape: {text:?}"
            );
        }
        // Comment-token caller (`REMOTE` bindings): a trailing
        // comment line after the comma parses, bindings unchanged.
        let steps = crate::parse_script(
            indoc! {r#"
                REMOTE host [
                $x,
                // trailing
                ] {
                ECHO hi
                }"#},
            lower,
        )
        .expect("REMOTE trailing comment line parses");
        match &steps[0].kind {
            StepKind::RemoteBlock { vars, .. } => {
                assert_eq!(
                    vars,
                    &vec!["x".to_string()],
                    "bindings unchanged: {steps:?}"
                )
            }
            other => panic!("expected RemoteBlock, got {other:?}"),
        }
    }

    #[test]
    fn deferred_unknown_callee_beats_validation_arg_error() {
        // Directive 5: `WORKSPACE NOPE()` stashes `unknown function
        // NOPE` while the fallback raw string fails `WORKSPACE`
        // validation. On a well-formed header the stashed callee error
        // names the culprit instead of the misleading arg-shape error.
        let err =
            crate::parse_script("WORKSPACE NOPE()", lower).expect_err("unknown callee must fail");
        assert!(
            err.to_string().contains("unknown function `NOPE`"),
            "deferred must beat validation, got: {err}"
        );
    }

    #[test]
    fn paren_line_break_reports_token_position() {
        // Directive 5: multiline paren breaks carry the offending
        // token's line/col, not a stamped 0/0. The break sits on line 2
        // while the statement opens on line 1.
        let err = crate::parse_script("ECHO (a\nb)", lower).expect_err("break must fail");
        let rendered = err.to_string();
        assert!(
            rendered.contains("unexpected line break"),
            "break must report, got: {rendered}"
        );
    }

    #[test]
    fn deferred_unknown_callee_beats_invalid_syntax_arg_error() {
        // Fallback raw strings can trigger `InvalidSyntax` lowering
        // (for example `COPY NOPE()`). The stashed unknown-callee error
        // still names the culprit on a recognized head.
        for text in ["COPY NOPE()", "WRITE NOPE()"] {
            let err = crate::parse_script(text, lower).expect_err("unknown callee must fail");
            assert!(
                err.to_string().contains("unknown function `NOPE`"),
                "deferred must beat InvalidSyntax for {text:?}, got: {err}"
            );
        }
    }

    #[test]
    fn deferred_beats_lowering_invalid_syntax_on_plain_heads() {
        // Plain command heads own no header grammar, so a lowering
        // `InvalidSyntax` there is an argument-shape failure from the
        // raw-text fallback: the stashed unknown-callee names the
        // culprit on every such head (no per-command allowlist).
        let lower_invalid =
            |name: &str, _args: Vec<crate::Arg>| -> crate::ParseResult<crate::StepKind> {
                Err(crate::ParseError::invalid_syntax(
                    name,
                    format!("{name} header is malformed"),
                    None,
                    Vec::new(),
                    None,
                    &crate::error::SpanContext::line_only(0),
                ))
            };
        for text in [
            "ASSERT_EQ $a NOSUCHFUNC()",
            "SYMLINK $a NOSUCHFUNC()",
            "COPY $a NOSUCHFUNC()",
            "WRITE $a NOSUCHFUNC()",
        ] {
            let err = crate::parse_script(text, lower_invalid).expect_err("arg error must fail");
            assert!(
                err.to_string().contains("unknown function `NOSUCHFUNC`"),
                "deferred must beat lowering InvalidSyntax for {text:?}, got: {err}"
            );
        }
        // Header-owned heads keep their lowering `InvalidSyntax`: the
        // native parser missed to the generic path on shape miss, so
        // the lowering error names the malformed header while the
        // stashed name is its definiendum, never a call.
        let err = crate::parse_script("FUNC $a NOSUCHFUNC()", lower_invalid)
            .expect_err("header syntax must fail");
        assert!(
            err.to_string().contains("header is malformed"),
            "header InvalidSyntax must stand on FUNC, got: {err}"
        );
    }

    #[test]
    fn trailing_tokens_after_func_block_never_hoist() {
        // A `FUNC` header with trailing tokens after the body block is
        // malformed (the real path rejects it), so pre-declaration
        // must not hoist the name: the forward call fails instead of
        // resolving.
        let err = crate::parse_script(
            "LET $x: STRING = FOO()\nFUNC FOO(): STRING { RETURN \"a\" } TRAILING\n",
            lower,
        )
        .expect_err("trailing tokens must fail");
        assert!(
            err.to_string().contains("unknown function `FOO`"),
            "unhoisted forward call must fail, got: {err}"
        );
    }

    #[test]
    fn forward_reference_resolves_regardless_of_order() {
        // `CALLER` calls `CALLEE` defined later. Top-level
        // pre-declaration hoists names before lowering, so order
        // does not matter. Runtime still executes sequentially;
        // the call below runs after both definitions.
        let steps = crate::parse_script(
            "FUNC CALLER(): STRING { RETURN CALLEE() }\nFUNC CALLEE(): STRING { RETURN \"forward-ok\" }\n",
            lower,
        )
        .expect("forward ref must parse");
        assert!(
            matches!(&steps[0].kind, crate::StepKind::FuncDef { name, .. } if name == "CALLER"),
            "first def kept, got: {:?}",
            steps[0].kind
        );
    }

    #[test]
    fn lone_qualified_value_rejects_trailing_text_and_bad_dots() {
        // `try_lone_value_expr` is the lone-shape gate for unquoted
        // command arguments: trailing text after a full
        // `$ALIAS::NAME[.key...]` path fails closed with the whole
        // path named, keys or not, and dangling dots fail naming the
        // valid prefix. Both sides route through the shared
        // `parse_joint_key_segments` helper, so no call site restates
        // the loop.
        use crate::ast::ModuleTable;
        use std::collections::{HashMap, HashSet};
        fn lower_fn(name: &str, args: Vec<Arg>) -> ParseResult<StepKind> {
            test_lower_mock::lower(name, args)
        }
        let table = ModuleTable {
            modules: HashMap::new(),
        };
        let reserved = HashSet::new();
        let ctx = ParseCtx::empty(&lower_fn, &table, &reserved);
        for (text, message) in [
            ("$LIB::LIMITS::X", "unexpected text after $LIB::LIMITS"),
            (
                "$LIB::LIMITS.nested::X",
                "unexpected text after $LIB::LIMITS.nested",
            ),
            ("$LIB::LIMITS.", "invalid key segment after $LIB::LIMITS"),
            (
                "$LIB::LIMITS.nested.",
                "invalid key segment after $LIB::LIMITS.nested",
            ),
            ("$LIB::LIMITS..x", "invalid key segment after $LIB::LIMITS"),
        ] {
            let toks = crate::tok::lex_str(text).expect("must lex");
            match try_lone_value_expr(&toks, 0, &ctx) {
                Err(err) => assert!(
                    err.msg.contains(message),
                    "{text} must fail naming the path, got: {}",
                    err.msg
                ),
                Ok(shape) => panic!("{text} must fail, got: {shape:?}"),
            }
        }
        // Bare reads keep their fallthrough: trailing text that is not
        // a joint key path misses the lone shape and renders raw
        // downstream instead of failing here.
        let toks = crate::tok::lex_str("$m/foo").expect("must lex");
        assert!(
            matches!(try_lone_value_expr(&toks, 0, &ctx), Ok(None)),
            "bare trailing text must miss the lone shape"
        );
    }

    #[test]
    fn double_dash_assign_conversion_is_expand_scoped() {
        // `--k=v` reconstitutes as an assignment only for `EXPAND`
        // (which lowers it to an override with the RHS literal flag
        // intact); every other command keeps the flag-like run
        // positional so `--flag=value` lowers byte-identically on
        // both pathways.
        use crate::ast::ModuleTable;
        use std::collections::{HashMap, HashSet};
        let table = ModuleTable {
            modules: HashMap::new(),
        };
        let reserved = HashSet::new();
        let ctx = ParseCtx::empty(&lower, &table, &reserved);
        let toks = crate::tok::lex_str("--foo=bar").expect("must lex");
        let (plain, _) = build_arg_tokens(&toks, 0, &ctx, false, false).expect("must build");
        assert!(
            matches!(plain.as_slice(), [InsToken::Pos(arg)] if arg.render() == "--foo=bar"),
            "non-EXPAND keeps the flag positional, got: {plain:?}"
        );
        let (expanded, _) = build_arg_tokens(&toks, 0, &ctx, true, true).expect("must build");
        assert!(
            matches!(expanded.as_slice(), [InsToken::Assign(k, v)] if k == "--foo" && v.render() == "bar"),
            "EXPAND reconstitutes the override, got: {expanded:?}"
        );
    }

    #[test]
    fn forward_reference_to_guarded_func_resolves() {
        // Guarded definitions hoist like unguarded ones: `parse_func_at`
        // registers `[os:macos] FUNC FOO` unconditionally, so a forward
        // call before the definition must resolve identically to a
        // backward call after it.
        let steps = crate::parse_script(
            "LET $x: STRING = FOO()\n[os:macos] FUNC FOO(): STRING { RETURN \"guarded\" }\n",
            lower,
        )
        .expect("forward guarded ref must parse");
        assert!(
            matches!(&steps[1].kind, crate::StepKind::FuncDef { name, .. } if name == "FOO"),
            "guarded def kept, got: {:?}",
            steps[1].kind
        );
    }
}
