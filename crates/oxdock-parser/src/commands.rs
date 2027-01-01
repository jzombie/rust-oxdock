//! Single-site command registry for all OxDock commands.
//!
//! `declare_commands!` is the sole source of truth. It generates:
//! - StepKind enum : all command + structural AST variants
//! - `pub fn lower_command(name, raw_args)` : name-dispatched lowering
//! - `pub fn all_metadata()` : collects `CommandMeta` from all declarations
//!   plus `all_structural_metadata()` (structural statements are documented
//!   through the same pipeline so reference docs cannot drift).
//!
//! To add a command: add one block inside `declare_commands!`.
//! To add a structural statement: extend the `structural [...]` list,
//! `all_structural_metadata()`, and the `structural_metadata_covers_all_structural_kinds`
//! tripwire below.

use std::collections::HashSet;
use std::fmt;

use crate::ast::{
    Arg, ArgPart, ArithOp, Command, CompareOp, Expr, GuardExpr, IoBinding, IoStream, MathOp,
    ModuleTable, PipeTarget, SpelledParam, Step, Value, WorkspaceTarget,
};
use crate::command::{
    ArgSpec, ArgType, CommandMeta, Example, FlagSpec, FlagValueType, IoDirection, Stream,
    split_assignment,
};
use crate::constants::{
    KEYWORD_APPEND, KEYWORD_APPEND_LINE, KEYWORD_ARCHIVE, KEYWORD_ASSERT_CONTAINS,
    KEYWORD_ASSERT_EQ, KEYWORD_ASSERT_NE, KEYWORD_ASYNC, KEYWORD_AWAIT, KEYWORD_BREAK,
    KEYWORD_CANCEL, KEYWORD_CASE, KEYWORD_CONST, KEYWORD_CONTINUE, KEYWORD_COPY, KEYWORD_COPY_GIT,
    KEYWORD_DEFAULT, KEYWORD_ECHO, KEYWORD_ECHO_STDERR, KEYWORD_ELSE, KEYWORD_ENV, KEYWORD_EXIT,
    KEYWORD_EXPAND, KEYWORD_EXPORT, KEYWORD_FAIL, KEYWORD_FOR, KEYWORD_FUNC, KEYWORD_IF,
    KEYWORD_IMPORT, KEYWORD_INHERIT_ENV, KEYWORD_INSTALL, KEYWORD_ISOLATED, KEYWORD_LET,
    KEYWORD_LIST_APPEND, KEYWORD_LS, KEYWORD_MKDIR, KEYWORD_PROMPT, KEYWORD_READ,
    KEYWORD_READ_LINE, KEYWORD_REMOTE, KEYWORD_REMOVE, KEYWORD_RETURN, KEYWORD_RUN,
    KEYWORD_SET_EXECUTABLE, KEYWORD_SLEEP, KEYWORD_SWITCH, KEYWORD_SYMLINK, KEYWORD_TIMEOUT,
    KEYWORD_TYPE, KEYWORD_UNARCHIVE, KEYWORD_WHILE, KEYWORD_WITH_IO, KEYWORD_WORKDIR,
    KEYWORD_WORKSPACE, KEYWORD_WRITE, VAR_SIGIL_CHAR, WORKSPACE_CACHE, WORKSPACE_LOCAL,
    WORKSPACE_SNAPSHOT, WORKSPACE_SYSTEM, sigil_var, strip_sigil,
};
use crate::diagnostics as dsl_diag;
use crate::error::{ParseError, ParseErrorKind, ParseResult, SpanContext};
use crate::tag::{HANDLE_TYPE_NAME, PIPE_TYPE_NAME, STRING_TYPE_NAME, VOID_TYPE_NAME};
use indoc::indoc;

// ── Helpers ────────────────────────────────────────────────────────────────

// Value-parsing helpers (`strip_surrounding_quotes`,
// `split_assignment`, `parse_duration`, `format_duration`) live in
// `crate::command` beside the `ArgType` validators that call them.

/// Reserved words that can never name a `REMOTE` target: the workspace
/// roots plus the block keyword itself. Shared with CLI inventory
/// validation so charset rules cannot drift between parser and host.
pub const REMOTE_RESERVED_WORDS: &[&str] = &[
    WORKSPACE_SNAPSHOT,
    WORKSPACE_LOCAL,
    WORKSPACE_CACHE,
    WORKSPACE_SYSTEM,
    KEYWORD_REMOTE,
];

/// Validate a `REMOTE` target name: start alnum, then alnum, `_`, or
/// `-`, max 64 chars. Safe in CLI flags, log lines, tarball names, and
/// muxio stream labels without quoting.
pub fn is_valid_remote_target(target: &str) -> bool {
    if target.is_empty() || target.len() > 64 {
        return false;
    }
    if REMOTE_RESERVED_WORDS.contains(&target) {
        return false;
    }
    let mut chars = target.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Join free-text tail arguments into one value. Single args pass through
/// untouched (preserving `Arg::Expr`); all-`String` tails join exactly like the
/// historical `join_args`; tails containing expressions become `Arg::Parts`
/// with single-space separators so `$x` is never silently dropped.
pub fn join_value(args: Vec<Arg>, cmd_name: &str) -> ParseResult<Arg> {
    if args.is_empty() {
        return Err(ParseError::from_diagnostic(
            ParseErrorKind::Validation {
                command: cmd_name.to_string(),
            },
            dsl_diag::needs_value(cmd_name),
            &SpanContext::line_only(0),
        ));
    }
    if args.len() == 1 {
        return Ok(args.into_iter().next().unwrap());
    }
    if args.iter().all(|a| matches!(a, Arg::String(..))) {
        return Ok(Arg::String(
            args.iter()
                .map(|a| a.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            false,
        ));
    }
    let mut parts = Vec::new();
    for (index, arg) in args.into_iter().enumerate() {
        if index > 0 {
            parts.push(ArgPart::Text(" ".to_string(), false));
        }
        match arg {
            Arg::String(text, quoted) => parts.push(ArgPart::Text(text, quoted)),
            Arg::Expr(expr) => parts.push(ArgPart::Expr(expr)),
            Arg::Parts(inner) => parts.extend(inner),
        }
    }
    Ok(Arg::Parts(parts))
}

/// Single owner for `$var` operand lowering shared by `READ_LINE` and
/// `PROMPT`. Every `$var` target routes here, so a new spelling lands
/// once.
fn lower_var_operand(
    arg: Arg,
    command: &'static str,
    missing: impl FnOnce() -> oxdock_diagnostics::Diagnostic,
    needs_sigil: impl FnOnce(&str) -> oxdock_diagnostics::Diagnostic,
) -> ParseResult<String> {
    let var = match arg {
        Arg::Expr(Expr::Var { name, .. }) => name,
        Arg::String(s, _) if s.starts_with(VAR_SIGIL_CHAR) || s.contains("{{") => {
            strip_sigil(s.as_str()).to_string()
        }
        other => {
            let got = other.render();
            return Err(ParseError::from_diagnostic(
                ParseErrorKind::Validation {
                    command: command.to_string(),
                },
                needs_sigil(&got),
                &SpanContext::line_only(0),
            ));
        }
    };
    if var.is_empty() {
        return Err(ParseError::from_diagnostic(
            ParseErrorKind::Validation {
                command: command.to_string(),
            },
            missing(),
            &SpanContext::line_only(0),
        ));
    }
    Ok(var)
}

/// Canonical `lower_command` entry for direct callers holding one pre-joined
/// `KEY=value` token. Script parsing never reaches this : the grammar splits
/// assignments on raw spans first (see `lower_env_command` in parser.rs).
pub fn lower_env_assignment(args: Vec<Arg>) -> ParseResult<StepKind> {
    let arg = args.into_iter().next().ok_or_else(|| {
        ParseError::from_diagnostic(
            ParseErrorKind::Validation {
                command: KEYWORD_ENV.to_string(),
            },
            dsl_diag::env_requires_assignment(),
            &SpanContext::line_only(0),
        )
    })?;
    let Some((key, value)) = split_assignment(arg.as_str()).map_err(|e| {
        ParseError::from_diagnostic(
            ParseErrorKind::Validation {
                command: KEYWORD_ENV.to_string(),
            },
            dsl_diag::env_assignment_error(e),
            &SpanContext::line_only(0),
        )
    })?
    else {
        return Err(ParseError::from_diagnostic(
            ParseErrorKind::Validation {
                command: KEYWORD_ENV.to_string(),
            },
            dsl_diag::env_bad_format(),
            &SpanContext::line_only(0),
        ));
    };
    // `--`-led keys are flags, never environment variables.
    if key.starts_with("--") {
        return Err(ParseError::from_diagnostic(
            ParseErrorKind::Validation {
                command: KEYWORD_ENV.to_string(),
            },
            dsl_diag::env_bad_format(),
            &SpanContext::line_only(0),
        ));
    }
    Ok(StepKind::Env { key, value })
}

/// Collapse a grammar-classified assignment for commands that take no
/// assignments (`RUN`, `COPY`, ...): canonical `key=<rendered value>` text.
/// Runtime semantics survive intact : `{{ }}` templates stay textual for
/// `expand_string`, and `RUN`'s own post-pass expands bare `$var`.
pub(crate) fn canonical_assignment_arg(key: &str, value: &Arg) -> Arg {
    Arg::String(format!("{key}={}", value.render()), false)
}

/// Render an [`AssertTarget`] for `Display`: stream markers print bare
/// (`stdout` reparses to the marker); values print like other args.
fn fmt_assert_target(target: &AssertTarget) -> String {
    match target {
        AssertTarget::Value(arg) => fmt_value(arg, quote_msg),
        _ => target.render(),
    }
}

/// Render one `Arg` for `Display`: expressions print raw (`$x` must never be
/// quoted or reparsing would literalize them); mixed values print raw unless
/// they hold instruction-boundary characters (`;`, `}`, linebreaks), which
/// force quoting for reparseability.
fn fmt_value(arg: &Arg, quote: fn(&str) -> String) -> String {
    match arg {
        Arg::Expr(_) => arg.render(),
        Arg::String(text, _) => quote(text),
        Arg::Parts(_) => {
            let rendered = arg.render();
            if rendered.contains(';')
                || rendered.contains('}')
                || rendered.contains('\n')
                || rendered.contains('\r')
            {
                quote(&rendered)
            } else {
                rendered
            }
        }
    }
}

fn quote_dsl_string(s: &str) -> String {
    // Single quoting core for Display output: backslash and quote
    // escapes only. The `quote_*`/`fmt_*` helpers below differ in *when*
    // a value needs quoting, never in *how*. No brace or control
    // handling: the parser passes literal contents verbatim, so Display
    // round-trips without them (unlike `escape_dsl_string` in `literal`,
    // which inverts runtime `expand_string` and must also
    // escape `{{` triples and controls).
    // Multi-line values render as `"""` blocks on their own lines at
    // column zero, so lowering recovers the bytes exactly: the leading
    // newline strips once, the empty closing baseline contributes no
    // common prefix, and the trailing newline strips once. Quote-holding
    // values stay double-quoted with `\"` escapes: blocks admit raw
    // quotes for the string grammar, but no Rust token stream can carry
    // them (the lexer ends the literal at every raw `"`), so block
    // rendering would shred on the token pathway while escaping keeps
    // both pathways agreeing. Blank-only and carriage-return values
    // keep the legacy raw double-quoted spelling instead: block
    // lowering would normalize them away.
    if s.contains('\n') && !s.contains('"') && !s.contains('\r') && !s.trim().is_empty() {
        let escaped = escape_block_text(s);
        return format!("\"\"\"\n{escaped}\n\"\"\"");
    }
    format!("\"{}\"", escape_inline_text(s))
}

/// Escape text for double-quoted rendering so a render cycle adds no
/// layer: recognized escapes pass through verbatim (the parser keeps
/// them verbatim and both lexers accept them), while the delimiter and
/// anything neither lexer takes raw gets escaped.
fn escape_inline_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => {
                // Recognized pairs emit atomically: reprocessing the
                // trailing quote through the `"` arm above would grow
                // the pair a second backslash.
                if matches!(
                    chars.peek(),
                    Some('n' | 't' | 'r' | '\\' | '"' | '\'' | '0')
                ) {
                    out.push('\\');
                    out.push(chars.next().unwrap_or('\\'));
                } else {
                    out.push_str("\\\\");
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Escape block payloads: the delimiter triple always escapes first,
/// and a backslash survives raw only where both lexers take it
/// (recognized escapes, including the ones just introduced; a real
/// newline or `{` after it would break Rust lexing, so those double
/// like everything else unrecognized).
fn escape_block_text(s: &str) -> String {
    let preescaped = s.replace("\"\"\"", "\\\"\\\"\\\"");
    let mut out = String::with_capacity(preescaped.len());
    let mut chars = preescaped.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let keep = matches!(
            chars.peek(),
            Some('n' | 't' | 'r' | '\\' | '"' | '\'' | '0')
        );
        out.push('\\');
        if !keep {
            out.push('\\');
        }
    }
    out
}

/// Reserved uppers that never name a `CONST`: statement keywords,
/// known commands, builtin types, and workspace targets. Single
/// owner for the definition gate and the bare-read gate so a word
/// the definition rejects never parses as a const read. Type
/// spellings reuse the canonical `*_TYPE_NAME` constants and
/// workspace targets reuse `REMOTE_RESERVED_WORDS` instead of
/// restating the literals.
pub(crate) fn is_reserved_const_name(name: &str) -> bool {
    if crate::Command::is_statement_keyword(name) || is_known_command(name) {
        return true;
    }
    if [
        crate::tag::STRING_TYPE_NAME,
        crate::tag::INT_TYPE_NAME,
        crate::tag::FLOAT_TYPE_NAME,
        crate::tag::BOOL_TYPE_NAME,
        crate::tag::LIST_TYPE_NAME,
        crate::tag::MAP_TYPE_NAME,
        crate::tag::PIPE_TYPE_NAME,
        crate::tag::HANDLE_TYPE_NAME,
        crate::tag::VOID_TYPE_NAME,
        crate::tag::DURATION_TYPE_NAME,
        crate::tag::PATH_TYPE_NAME,
        crate::tag::SEMAPHORE_TYPE_NAME,
        crate::tag::PERMIT_TYPE_NAME,
        crate::tag::ANY_TYPE_NAME,
    ]
    .contains(&name)
    {
        return true;
    }
    REMOTE_RESERVED_WORDS.contains(&name)
}

/// Render one literal so it re-parses to itself: bare-safe words
/// stay bare, everything else quotes. Statement keywords always
/// quote: a bare keyword would parse as the statement, not the
/// value. Bare uppercase words are literal text, never `CONST`
/// refs, so they render bare like any other literal.
fn quote_arg(s: &str) -> String {
    let is_safe = s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !s.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '/' || c == '.')
        && !crate::Command::is_statement_keyword(s);
    if is_safe && !s.is_empty() {
        s.to_string()
    } else {
        quote_dsl_string(s)
    }
}

fn quote_msg(s: &str) -> String {
    let safe = s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !s.starts_with(|c: char| c.is_ascii_digit())
        && !crate::Command::is_statement_keyword(s);
    if safe && !s.is_empty() {
        s.to_string()
    } else {
        quote_dsl_string(s)
    }
}

fn quote_run(s: &str) -> String {
    if s.is_empty() || s.chars().any(|c| c == ';' || c == '\n') || s.contains("//") {
        return quote_dsl_string(s);
    }
    s.split(' ')
        .map(|w| {
            if w.starts_with(|c: char| c.is_ascii_digit())
                || w.starts_with(['/', '.', '-', ':', '='])
            {
                quote_dsl_string(w)
            } else {
                w.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Render one exec-form (`RUN [...]`) argv element for `Display`:
/// string literals print JSON-quoted; typed expressions (`$var`,
/// `F()`, ints, bools, nested lists) print raw via `render` so
/// reparsing yields the same typed element; mixed values print raw
/// unless they hold instruction-boundary characters.
fn fmt_exec_arg(arg: &Arg) -> String {
    match arg {
        Arg::String(text, _) => quote_dsl_string(text),
        Arg::Expr(_) => arg.render(),
        Arg::Parts(_) => {
            let rendered = arg.render();
            if rendered.contains(';')
                || rendered.contains('}')
                || rendered.contains('\n')
                || rendered.contains('\r')
            {
                quote_dsl_string(&rendered)
            } else {
                rendered
            }
        }
    }
}

/// Render an [`Arg`] for `Display`: the quoted flag drives quoting (not
/// content sniffing : digit-leading values like `10s` or `0` must stay
/// bare to reparse with the same flag).
fn fmt_raw_arg(arg: &Arg) -> String {
    match arg {
        Arg::String(s, true) => quote_dsl_string(s),
        _ => arg.render(),
    }
}

/// Single-quoted `Display` spelling for literal template text,
/// admitted only when the exact `EXPAND K='...'` candidate reparses
/// to the identical `Arg::String(s, true)`. The parse check keeps
/// nested `"..."` literals, fragment spacing, escapes, and rejected
/// delimiters all in lockstep with the parser, so no spelling can
/// mutate the value or turn literal text into interpolation.
fn try_quote_single_dsl_string(s: &str) -> Option<String> {
    if s.chars().any(char::is_control) {
        return None;
    }
    let candidate = format!("'{s}'");
    let steps =
        crate::parse_script(&format!("EXPAND --K={candidate} NEXT=1\n"), lower_command).ok()?;
    match steps.as_slice() {
        [step] => match &step.kind {
            StepKind::Expand {
                path: None,
                overrides,
            } => match overrides.as_slice() {
                [
                    (k, Arg::String(parsed, true)),
                    (next, Arg::String(one, false)),
                ] if k == "--K" && parsed == s && next == "NEXT" && one == "1" => Some(candidate),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// True when `raw` (the text after `=` in a pre-joined `KEY=value`
/// token) is one complete quoted literal: `"""..."""` checked first
/// (its prefix also matches `"..."`), then a single `"`/`'` pair
/// whose opener never closes early (escape-aware, so `"a\"b"` holds
/// while `"a"_"b"` composites do not). Guards the direct-call
/// `EXPAND` lowering against the old prefix/suffix false positive,
/// matching the token pathway's per-token literal flag.
fn is_single_quoted_raw(raw: &str) -> bool {
    if raw.len() >= 6 && raw.starts_with("\"\"\"") && raw.ends_with("\"\"\"") {
        let bytes = raw.as_bytes();
        let mut i = 3;
        while i + 3 <= bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if &bytes[i..i + 3] == b"\"\"\"" {
                return i + 3 == bytes.len();
            }
            i += 1;
        }
        return false;
    }
    let Some(q) = raw.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
        return false;
    };
    if raw.len() < 2 {
        return false;
    }
    let mut chars = raw[1..].chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if chars.next().is_none() {
                return false;
            }
        } else if q == '\'' && c == '"' {
            let mut closed = false;
            if chars.as_str().starts_with("\"\"") {
                let _ = chars.next();
                let _ = chars.next();
                while let Some(nc) = chars.next() {
                    if nc == '\\' {
                        if chars.next().is_none() {
                            return false;
                        }
                    } else if nc == '"' && chars.as_str().starts_with("\"\"") {
                        let _ = chars.next();
                        let _ = chars.next();
                        closed = true;
                        break;
                    }
                }
            } else {
                while let Some(nc) = chars.next() {
                    if nc == '\\' {
                        if chars.next().is_none() {
                            return false;
                        }
                    } else if nc == '"' {
                        closed = true;
                        break;
                    }
                }
            }
            if !closed {
                return false;
            }
        } else if c == q {
            return chars.as_str().is_empty();
        }
    }
    false
}

/// Render an `EXPAND` override value: quoted flags stay quoted so the
/// literal survives; unquoted values stay bare when every byte
/// survives all parse pathways verbatim (the fuzz `safe_string`
/// charset, minus `//`, which the lexer reads as a line comment to
/// end-of-line: `a//b` bare would swallow trailing overrides, and
/// minus `env:`-led strings, which reparse as typed reads).
/// Digit-leading `--=0` and empty (`K=`) stay bare so they reparse
/// unquoted; anything else quotes exactly like the other formatters,
/// with content parity as the contract (the token pathway rebuilds
/// spacing from spans, so spaced or punctuated text must travel
/// quoted to agree). Either spelling holding `{{` renders
/// single-quoted when that spelling round-trips byte for byte, so
/// the literal never reparses as interpolation.
fn fmt_expand_value(arg: &Arg) -> String {
    match arg {
        Arg::Expr(_) => arg.render(),
        Arg::String(s, true) => {
            if s.contains("{{")
                && let Some(sq) = try_quote_single_dsl_string(s)
            {
                sq
            } else {
                quote_dsl_string(s)
            }
        }
        Arg::String(s, false) => {
            let bare_safe = !s.starts_with("env:")
                && !s.contains("//")
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':'));
            if bare_safe {
                s.clone()
            } else if s.contains("{{")
                && let Some(sq) = try_quote_single_dsl_string(s)
            {
                sq
            } else {
                quote_dsl_string(s)
            }
        }
        Arg::Parts(_) => {
            let rendered = arg.render();
            if rendered.contains(';')
                || rendered.contains('}')
                || rendered.contains('\n')
                || rendered.contains('\r')
            {
                quote_dsl_string(&rendered)
            } else {
                rendered
            }
        }
    }
}

fn fmt_io(b: &IoBinding) -> String {
    let s = match b.stream {
        IoStream::Rows(rows) => format!("{}={rows}", b.stream.name()),
        IoStream::Cols(cols) => format!("{}={cols}", b.stream.name()),
        ref stream => stream.name().to_string(),
    };
    match &b.pipe {
        Some(PipeTarget::Var { name }) => format!("{}=${}", s, name),
        None => s,
    }
}

// ── declare_commands! ──────────────────────────────────────────────────────

// Keywords parsed by PEG rules rather than plain-command lowering (`WITH_IO`,
// `AWAIT`, ...). When a line starts with one of these but fails to parse as
// such, lowering falls through here : report a committed syntax error instead
// of an unknown command.
pub(crate) fn is_known_command(name: &str) -> bool {
    if name == KEYWORD_ELSE {
        return true;
    }
    all_metadata().iter().any(|meta| meta.name == name)
}

pub(crate) fn invalid_syntax_error(name: &str, raw_args: &[Arg]) -> ParseError {
    let received = raw_args
        .iter()
        .map(Arg::render)
        .collect::<Vec<_>>()
        .join(" ");
    let got = if received.is_empty() {
        "nothing".to_string()
    } else {
        format!("`{received}`")
    };
    let found = if received.is_empty() {
        None
    } else {
        Some(received.clone())
    };
    let expected = all_metadata()
        .iter()
        .find(|meta| meta.name == name)
        .map(|meta| vec![meta.syntax.to_string()])
        .unwrap_or_default();
    let ctx = SpanContext::line_only(0);
    let hint = structural_hint(name, &received);
    let diag = dsl_diag::invalid_syntax(name, &got, hint.as_deref());
    ParseError::from_diagnostic(
        ParseErrorKind::InvalidSyntax {
            command: name.to_string(),
        },
        diag,
        &ctx,
    )
    .with_found(found)
    .with_expected(expected)
    .with_hint(hint)
}

fn unknown_command_error(name: &str, raw_args: &[Arg]) -> ParseError {
    let received = raw_args
        .iter()
        .map(Arg::render)
        .collect::<Vec<_>>()
        .join(" ");
    let hint = structural_hint(name, &received).or_else(|| case_hint(name));
    let ctx = SpanContext::line_only(0);
    let diag = dsl_diag::unknown_command(name, hint.as_deref());
    ParseError::from_diagnostic(
        ParseErrorKind::UnknownCommand {
            name: name.to_string(),
        },
        diag,
        &ctx,
    )
    .with_hint(hint)
}

/// Single decision function for the lowering fallback: keyword led lines
/// (structural statements, `ELSE`, every registered command) are committed
/// syntax errors, never unknown commands. Only truly unknown names fall
/// through to `unknown_command_error`. Callers enrich the result with the
/// token span via `ParseError::with_span`.
pub(crate) fn classify(name: &str, raw_args: &[Arg]) -> ParseError {
    if is_known_command(name) {
        invalid_syntax_error(name, raw_args)
    } else {
        unknown_command_error(name, raw_args)
    }
}

fn structural_hint(name: &str, received: &str) -> Option<String> {
    let got = if received.is_empty() {
        "nothing".to_string()
    } else {
        format!("`{received}`")
    };
    match name {
        name if name == KEYWORD_WITH_IO => Some(with_io_hint(&got, received)),
        name if name == KEYWORD_AWAIT => Some(format!(
            "{KEYWORD_AWAIT} waits for a background task variable, e.g. `{KEYWORD_LET} $t: {HANDLE_TYPE_NAME}<{VOID_TYPE_NAME}> = {KEYWORD_ASYNC} {KEYWORD_ECHO} hi` then `{KEYWORD_AWAIT} $t`; got {got}"
        )),
        name if name == KEYWORD_CANCEL => Some(format!(
            "{KEYWORD_CANCEL} stops a background task variable, e.g. `{KEYWORD_CANCEL} $t` (from `{KEYWORD_LET} $t: {HANDLE_TYPE_NAME}<{VOID_TYPE_NAME}> = {KEYWORD_ASYNC} ...`); got {got}"
        )),
        name if name == KEYWORD_ASYNC => Some(format!(
            "{KEYWORD_ASYNC} runs a command in the background, e.g. `{KEYWORD_ASYNC} {KEYWORD_RUN} ...`, `{KEYWORD_ASYNC} {{ ... }}`, or `{KEYWORD_LET} $t: {HANDLE_TYPE_NAME}<T> = {KEYWORD_ASYNC} ...`; got {got}"
        )),
        name if name == KEYWORD_FOR => Some(format!(
            "{KEYWORD_FOR} loops need `{KEYWORD_FOR} $item: {KEYWORD_TYPE} IN <expr> {{ ... }}` (or `{KEYWORD_FOR} $key: {STRING_TYPE_NAME}, $value: {KEYWORD_TYPE} IN <expr> {{ ... }}`); got {got}"
        )),
        name if name == KEYWORD_IF => Some(format!(
            "{KEYWORD_IF} needs a condition and a block, e.g. `{KEYWORD_IF} true {{ {KEYWORD_ECHO} yes }}`; got {got}"
        )),
        name if name == KEYWORD_ELSE => Some(format!(
            "{KEYWORD_ELSE} must directly follow an `{KEYWORD_IF} ... {{ ... }}` block, e.g. `{KEYWORD_IF} true {{ {KEYWORD_ECHO} yes }} {KEYWORD_ELSE} {{ {KEYWORD_ECHO} no }}`; got {got}"
        )),
        name if name == KEYWORD_SWITCH => Some(format!(
            "{KEYWORD_SWITCH} needs a value or bare condition list plus braced {KEYWORD_CASE} arms, e.g. `{KEYWORD_SWITCH} $cmd {{ {KEYWORD_CASE} \"a\" {{ {KEYWORD_ECHO} yes }} {KEYWORD_DEFAULT} {{ {KEYWORD_ECHO} no }} }}`; got {got}"
        )),
        name if name == KEYWORD_CASE => Some(format!(
            "{KEYWORD_CASE} only appears inside a {KEYWORD_SWITCH} body, e.g. `{KEYWORD_SWITCH} $cmd {{ {KEYWORD_CASE} \"a\", \"b\" {{ {KEYWORD_ECHO} yes }} }}`; got {got}"
        )),
        name if name == KEYWORD_DEFAULT => Some(format!(
            "{KEYWORD_DEFAULT} only appears inside a {KEYWORD_SWITCH} body, e.g. `{KEYWORD_SWITCH} $cmd {{ {KEYWORD_CASE} \"a\" {{ {KEYWORD_ECHO} yes }} {KEYWORD_DEFAULT} {{ {KEYWORD_ECHO} no }} }}`; got {got}"
        )),
        name if name == KEYWORD_LET => Some(format!(
            "{KEYWORD_LET} assigns a variable, e.g. `{KEYWORD_LET} $name: {STRING_TYPE_NAME} = <expr>`, `{KEYWORD_LET} $t: {HANDLE_TYPE_NAME}<T> = {KEYWORD_ASYNC} ...`, `{KEYWORD_LET} $out: {STRING_TYPE_NAME} = <command>` (capture), `{KEYWORD_LET} $out: {STRING_TYPE_NAME} = {KEYWORD_AWAIT} $t`, or `{KEYWORD_LET} $var: {KEYWORD_TYPE} = {{ ... }}` (inline block); got {got}"
        )),
        "SET" => Some(
            "`SET` is not a keyword; mutate a declared variable with `$var = <expr>`, e.g. `$count = 2`".to_string(),
        ),
        name if name == KEYWORD_TIMEOUT => Some(format!(
            "{KEYWORD_TIMEOUT} needs a duration and a command or block, e.g. `{KEYWORD_TIMEOUT} 30s {KEYWORD_RUN} ...`; got {got}"
        )),
        name if name == KEYWORD_FAIL => Some(format!(
            "{KEYWORD_FAIL} needs a message, a code, or a block, e.g. `{KEYWORD_FAIL} \"boom\"`, `{KEYWORD_FAIL} 2 \"boom\"`, or `{KEYWORD_FAIL} \"boom\" {{ {KEYWORD_ECHO} usage }}`; got {got}"
        )),
        name if name == KEYWORD_REMOTE => Some(format!(
            "{KEYWORD_REMOTE} needs a target and a braced block, e.g. `{KEYWORD_REMOTE} prod [$version, env:DEPLOY_ENV] {{ ... }}`; got {got}"
        )),
        name if name == KEYWORD_FUNC => Some(format!(
            "{KEYWORD_FUNC} defines a function, e.g. `{KEYWORD_FUNC} GREET($name: {STRING_TYPE_NAME}): {STRING_TYPE_NAME} {{ {KEYWORD_RETURN} $name }}`; got {got}"
        )),
        name if name == KEYWORD_RETURN => Some(format!(
            "{KEYWORD_RETURN} ends the nearest function, {KEYWORD_ASYNC} task, or inline {KEYWORD_LET} block with a value, e.g. `{KEYWORD_RETURN} $x`; got {got}"
        )),
        name if name == KEYWORD_WHILE => Some(format!(
            "{KEYWORD_WHILE} needs a Bool condition and a block, e.g. `{KEYWORD_WHILE} !$done {{ ... }}`; got {got}"
        )),
        name if name == KEYWORD_BREAK => Some(
            "`{KEYWORD_BREAK}` exits the innermost enclosing {KEYWORD_FOR}/{KEYWORD_WHILE} loop or {KEYWORD_SWITCH}; it must appear inside a loop or {KEYWORD_SWITCH}".to_string(),
        ),
        name if name == KEYWORD_CONTINUE => Some(
            "`{KEYWORD_CONTINUE}` skips to the next iteration of the innermost enclosing {KEYWORD_FOR}/{KEYWORD_WHILE} loop; it must appear inside a loop (a {KEYWORD_SWITCH} never captures it)".to_string(),
        ),
        name if name == KEYWORD_INHERIT_ENV => Some(format!(
            "{KEYWORD_INHERIT_ENV} takes a key list, e.g. `{KEYWORD_INHERIT_ENV} [HOME, PATH]`; got {got}"
        )),
        name if name == KEYWORD_IMPORT => Some(format!(
            "{KEYWORD_IMPORT} brings module functions into bare-call scope, e.g. `{KEYWORD_IMPORT} [STD]` or `{KEYWORD_IMPORT} [STD, MOCK]`; file imports take a quoted path with a mandatory alias, e.g. `{KEYWORD_IMPORT} [\"./lib.oxdock\" AS LIB]`, and brackets mix both across lines, e.g. `{KEYWORD_IMPORT} [STD, \"a.oxdock\" AS A]`; got {got}"
        )),
        name if name == KEYWORD_EXPORT => Some(
            "{KEYWORD_EXPORT} marks script FUNCs and qualified host functions as tools, e.g. `{KEYWORD_EXPORT} FOO`, `{KEYWORD_EXPORT} [FOO, STD::INT]`"
                .to_string(),
        ),
        _ => None,
    }
}

/// Diagnose a `WITH_IO` line that failed to parse: most often a malformed
/// binding list (bindings are bare streams, `<stream>=$var`, bare `tty`,
/// or `rows`/`cols` dimensions).
fn with_io_hint(got: &str, received: &str) -> String {
    fn with_io_syntax() -> String {
        format!(
            "{KEYWORD_WITH_IO} needs `{KEYWORD_WITH_IO} [bindings] <command>` or `{KEYWORD_WITH_IO} [bindings] {{ <commands> }}`"
        )
    }
    fn with_io_bindings() -> String {
        format!(
            "bindings are `stdin`, `stdout`, `stderr`, or `<stream>=$var` with a {PIPE_TYPE_NAME}-typed variable (e.g. `[stdout=$p]`, `[stdin=$p]`); `tty` is a bare flag for {KEYWORD_RUN} steps, with `rows = <int>` / `cols = <int>` geometry (e.g. `[tty, rows=40, cols=100]`)"
        )
    }
    if let Some(after_open) = received.strip_prefix('[') {
        match after_open.split_once(']') {
            None => {
                return format!(
                    "{}: missing closing `]` in the binding list; got {got}",
                    with_io_syntax()
                );
            }
            Some((bindings, _)) => {
                for part in bindings.split(',') {
                    let part = part.trim();
                    if part.is_empty() {
                        continue;
                    }
                    let (stream, binding) = match part.split_once('=') {
                        Some((stream, binding)) => (stream.trim(), Some(binding.trim())),
                        None => (part, None),
                    };
                    if matches!(stream, "rows" | "cols") {
                        let valid = binding.is_some_and(|value| {
                            value
                                .parse::<u64>()
                                .is_ok_and(|dim| (1..=u64::from(u16::MAX)).contains(&dim))
                        });
                        if !valid {
                            return format!(
                                "{}: invalid geometry `{part}`; `rows`/`cols` need a positive integer 1-65535 (e.g. `rows=40`) and require `tty`; got {got}",
                                with_io_syntax()
                            );
                        }
                        continue;
                    }
                    if stream == "tty" {
                        if binding.is_some() {
                            return format!(
                                "{}: invalid binding `{part}`; `tty` is a bare flag (geometry rides `rows`/`cols`, e.g. `[tty, rows=40]`); got {got}",
                                with_io_syntax()
                            );
                        }
                        continue;
                    }
                    if !matches!(stream, "stdin" | "stdout" | "stderr") {
                        return format!(
                            "{}: invalid stream `{stream}`; expected `stdin`, `stdout`, `stderr`, or `tty`; got {got}",
                            with_io_syntax()
                        );
                    }
                    let valid = match binding {
                        None => true,
                        Some(value) => value.strip_prefix(VAR_SIGIL_CHAR).is_some_and(|var| {
                            !var.trim().is_empty()
                                && var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                        }),
                    };
                    if !valid {
                        return format!(
                            "{}: invalid binding `{part}`; {}; got {got}",
                            with_io_syntax(),
                            with_io_bindings()
                        );
                    }
                }
            }
        }
    }
    format!("{}; got {got}; {}", with_io_syntax(), with_io_bindings())
}

/// `echo hi` is almost certainly `ECHO hi`: commands are uppercase.
fn case_hint(name: &str) -> Option<String> {
    let upper = name.to_ascii_uppercase();
    if upper != name
        && all_metadata()
            .iter()
            .any(|meta| meta.name == upper.as_str())
    {
        return Some(format!("did you mean `{upper}`? commands are uppercase"));
    }
    None
}

macro_rules! declare_commands {
    (
        structural [
            $( $sname:ident $( { $( $sfname:ident : $sftype:ty ),* $(,)? } )? ),* $(,)?
        ]

        $(
            $cmd_ident:ident => [
                name: $name:expr,
                variant: $vname:ident $( { $( $vfname:ident : $vftype:ty ),* $(,)? } )? $( ( $( $ttuple:ty ),* $(,)? ) )?,
                syntax: $syntax:expr,
                summary: $summary:expr,
                description: $desc:expr,
                args: $args:expr,
                flags: $flags:expr,
                default_output: $out:expr,
                examples: $examples:expr,
                lower: $lower:expr,
            ]
        ),* $(,)?
    ) => {
        #[derive(Debug, Clone, PartialEq)]
        pub enum StepKind {
            $( $vname $( { $( $vfname : $vftype ),* } )? $( ( $( $ttuple ),* ) )?, )*
            $( $sname $( { $( $sfname : $sftype ),* } )?, )*
        }

        pub fn lower_command(name: &str, raw_args: Vec<Arg>) -> ParseResult<StepKind> {
            match name {
                $(
                    s if s == $name => {
                        let meta = CommandMeta {
                            name: $name, syntax: $syntax, summary: $summary,
                            description: $desc, args: $args, flags: $flags,
                            default_output: $out, examples: $examples,
                            in_index: true,
                        };
                        let (flags, positional) = crate::strip_flags(raw_args, &meta)?;
                        crate::command::validate_positionals_against_meta(
                            s,
                            &meta.args,
                            &positional,
                        )?;
                        let lower_fn: fn(Vec<(String, Arg)>, Vec<Arg>) -> ParseResult<StepKind> = $lower;
                        lower_fn(flags, positional)
                    }
                )*
                _ => {
                    Err(classify(name, &raw_args))
                }
            }
        }

        pub fn all_metadata() -> Vec<CommandMeta> {
            let mut out = vec![
                $( CommandMeta {
                    name: $name, syntax: $syntax, summary: $summary,
                    description: $desc, args: $args, flags: $flags,
                    default_output: $out, examples: $examples,
                    in_index: true,
                }, )*
            ];
            // Structural statements are registered separately (see
            // all_structural_metadata) but documented through the same
            // pipeline so oxdock-render never drifts from the parser.
            out.extend(all_structural_metadata());
            out
        }
    };
}

/// Generate both raw-string fragment walkers from one match:
/// helper and closure names arrive as macro arguments (so every
/// reference shares the invocation's syntax context), types are
/// fixed per method, and the arm list rides as one trailing brace
/// group (no repetition, so no follow-token ambiguity). A new
/// string-carrying variant fails compilation at both expansion
/// sites until it is added here, and the two walkers can never
/// disagree about what counts as template text.
macro_rules! define_raw_string_walkers {
    ($f:ident, $wa:ident, $wo:ident, $wt:ident, { $($arms:tt)* }) => {
        /// Visit every immediate raw string fragment (literal argument text
        /// and mixed-value text fragments). Typed expressions are NOT
        /// visited here. Boxed sub-kinds and bodies are NOT descended, same
        /// as [`walk_exprs`](Self::walk_exprs): the caller recurses through
        /// [`walk_child_kinds`](Self::walk_child_kinds) or the checker's own
        /// body walk. Exhaustive for the same reason: a new string-carrying
        /// variant must appear here or env-template checking misses it.
        pub fn walk_raw_strings(&self, $f: &mut impl FnMut(&str)) {
            // One `Arg`: literal text and mixed-text fragments; typed expressions are skipped.
            fn $wa(arg: &Arg, $f: &mut impl FnMut(&str)) {
                match arg {
                    Arg::String(text, _) => $f(text),
                    Arg::Expr(_) => {}
                    Arg::Parts(parts) => {
                        for part in parts {
                            if let ArgPart::Text(text, _) = part {
                                $f(text);
                            }
                        }
                    }
                }
            }
            // An optional `Arg`, when present.
            fn $wo(arg: &Option<Arg>, $f: &mut impl FnMut(&str)) {
                if let Some(arg) = arg {
                    $wa(arg, $f);
                }
            }
            // An assertion target holding a value.
            fn $wt(target: &AssertTarget, $f: &mut impl FnMut(&str)) {
                if let AssertTarget::Value(arg) = target {
                    $wa(arg, $f);
                }
            }
            match self {
                $($arms)*
            }
        }
        /// Mutable twin of [`walk_raw_strings`](Self::walk_raw_strings):
        /// same fragments, same non-descending boundary. The parse-time
        /// placeholder qualifier runs through this; the static env check
        /// runs through the shared twin, so both agree fragment for fragment.
        pub fn walk_raw_strings_mut(&mut self, $f: &mut impl FnMut(&mut String)) {
            // One `Arg`: literal text and mixed-text fragments; typed expressions are skipped.
            fn $wa(arg: &mut Arg, $f: &mut impl FnMut(&mut String)) {
                match arg {
                    Arg::String(text, _) => $f(text),
                    Arg::Expr(_) => {}
                    Arg::Parts(parts) => {
                        for part in parts {
                            if let ArgPart::Text(text, _) = part {
                                $f(text);
                            }
                        }
                    }
                }
            }
            // An optional `Arg`, when present.
            fn $wo(arg: &mut Option<Arg>, $f: &mut impl FnMut(&mut String)) {
                if let Some(arg) = arg {
                    $wa(arg, $f);
                }
            }
            // An assertion target holding a value.
            fn $wt(target: &mut AssertTarget, $f: &mut impl FnMut(&mut String)) {
                if let AssertTarget::Value(arg) = target {
                    $wa(arg, $f);
                }
            }
            match self {
                $($arms)*
            }
        }
    };
}

// Generate both expression walkers from one match:
/// helper and closure names arrive as macro arguments (so every
/// reference shares the invocation's syntax context), types are
/// fixed per method, and the arm list rides as one trailing brace
/// group (no repetition, so no follow-token ambiguity). A new
/// expression-carrying variant fails compilation at both expansion
/// sites until it is added here, and the two walkers can never
/// disagree about what counts as an immediate child expression.
macro_rules! define_expr_walkers {
    ($f:ident, $wa:ident, $wo:ident, $wt:ident, { $($arms:tt)* }) => {
        /// Visit every immediate child expression (arguments, conditions,
        /// durations, initializers). Boxed sub-kinds and bodies are NOT
        /// descended: pair with [`walk_child_kinds`](Self::walk_child_kinds)
        /// or use [`walk_step_exprs`](Self::walk_step_exprs) for the full
        /// tree. Exhaustive: a new variant fails compilation here, so AST
        /// passes built on this visitor can never silently miss a command.
        pub fn walk_exprs<'a>(&'a self, $f: &mut impl FnMut(&'a Expr)) {
            // One `Arg`: the typed expressions inside; literal text is skipped.
            fn $wa<'a>(arg: &'a Arg, $f: &mut impl FnMut(&'a Expr)) {
                match arg {
                    Arg::Expr(expr) => $f(expr),
                    Arg::Parts(parts) => {
                        for part in parts {
                            if let ArgPart::Expr(expr) = part {
                                $f(expr);
                            }
                        }
                    }
                    Arg::String(..) => {}
                }
            }
            // An optional `Arg`, when present.
            fn $wo<'a>(arg: &'a Option<Arg>, $f: &mut impl FnMut(&'a Expr)) {
                if let Some(arg) = arg {
                    $wa(arg, $f);
                }
            }
            // An assertion target holding a value.
            fn $wt<'a>(target: &'a AssertTarget, $f: &mut impl FnMut(&'a Expr)) {
                if let AssertTarget::Value(arg) = target {
                    $wa(arg, $f);
                }
            }
            match self {
                $($arms)*
            }
        }
        /// Mutable twin of [`walk_exprs`](Self::walk_exprs): visits every
        /// immediate child expression mutably. Bodies are NOT descended,
        /// matching the immutable boundary: the parse-time placeholder
        /// qualifier recurses per statement with its own frames.
        /// Exhaustive for the same reason: new expression carriers fail
        /// compilation here.
        pub fn walk_exprs_mut(&mut self, $f: &mut impl FnMut(&mut Expr)) {
            // One `Arg`: the typed expressions inside; literal text is skipped.
            fn $wa(arg: &mut Arg, $f: &mut impl FnMut(&mut Expr)) {
                match arg {
                    Arg::Expr(expr) => $f(expr),
                    Arg::Parts(parts) => {
                        for part in parts {
                            if let ArgPart::Expr(expr) = part {
                                $f(expr);
                            }
                        }
                    }
                    Arg::String(..) => {}
                }
            }
            // An optional `Arg`, when present.
            fn $wo(arg: &mut Option<Arg>, $f: &mut impl FnMut(&mut Expr)) {
                if let Some(arg) = arg {
                    $wa(arg, $f);
                }
            }
            // An assertion target holding a value.
            fn $wt(target: &mut AssertTarget, $f: &mut impl FnMut(&mut Expr)) {
                if let AssertTarget::Value(arg) = target {
                    $wa(arg, $f);
                }
            }
            match self {
                $($arms)*
            }
        }
    };
}

/// Full-vs-harvest shape of an `IMPORT` leaf: whole-file inline
/// (`ImportFile`) or nested-harvests-only (`ImportFuncs`). Single
/// owner for the `StepKind` side of the file-kind split, so core
/// readers never restate the discriminant to derive it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepImportKind {
    Full,
    Harvest,
}

/// Borrowed path plus full-vs-harvest shape of one `IMPORT` leaf.
/// Named struct, never a tuple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepImportParts<'a> {
    pub path: &'a str,
    pub kind: StepImportKind,
}

/// Borrowed import payload of one `IMPORT` leaf: whole-file (`Full`)
/// or harvest (`Harvest`, bare markers included). Single
/// destructuring owner for the `ImportFile` / `ImportFuncs` payloads,
/// so core walkers that need alias and name lists never restate the
/// two-arm match. Probe-free and zero-clone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepImport<'a> {
    Full {
        path: &'a str,
        alias: &'a str,
    },
    Harvest {
        path: &'a str,
        alias: Option<&'a str>,
        func_names: &'a [String],
        type_names: &'a [String],
    },
}

impl<'a> StepImport<'a> {
    /// Thin shape tag plus path over the borrowed payload, so
    /// [`StepKind::import_parts`] delegates here and the
    /// which-variants-carry-a-path rule lives once.
    pub fn parts(self) -> StepImportParts<'a> {
        match self {
            StepImport::Full { path, .. } => StepImportParts {
                path,
                kind: StepImportKind::Full,
            },
            StepImport::Harvest { path, .. } => StepImportParts {
                path,
                kind: StepImportKind::Harvest,
            },
        }
    }
}

impl StepKind {
    define_expr_walkers!(f, walk_arg, walk_opt, walk_target, {
            StepKind::Bind { rhs: BindRhs::Expr(expr), .. } | StepKind::Set { expr, .. } => f(expr),
            StepKind::Return { expr, .. } => f(expr),
            StepKind::Call { args, .. } => {
                for arg in args {
                    f(arg);
                }
            }
            StepKind::ImportFile { .. } | StepKind::ImportFuncs { .. } => {}
            StepKind::For { in_expr, .. } => f(in_expr),
            StepKind::If { cond, else_ifs, .. } => {
                f(cond);
                for (cond, _) in else_ifs {
                    f(cond);
                }
            }
            StepKind::Switch {
                discriminant,
                cases,
                ..
            } => {
                if let Some(disc) = discriminant {
                    f(disc);
                }
                for (exprs, _) in cases {
                    for expr in exprs {
                        f(expr);
                    }
                }
            }
            StepKind::While { cond, .. } => f(cond),
            StepKind::Timeout { duration, .. } | StepKind::Sleep { duration } => {
                walk_arg(duration, f);
            }
            StepKind::Fail { code, message, .. } => {
                walk_opt(code, f);
                walk_opt(message, f);
            }
            StepKind::Workdir(arg)
            | StepKind::Echo(arg)
            | StepKind::EchoStderr(arg)
            | StepKind::Run(arg)
            | StepKind::Mkdir(arg)
            | StepKind::Exit(arg) => walk_arg(arg, f),
            StepKind::Env { value, .. } => walk_arg(value, f),
            StepKind::Copy { from, to, .. }
            | StepKind::Symlink { from, to, .. }
            | StepKind::Archive {
                src: from, dst: to, ..
            }
            | StepKind::Install { from, to } => {
                walk_arg(from, f);
                walk_arg(to, f);
            }
            StepKind::SetExecutable { path } => walk_arg(path, f),
            StepKind::Unarchive {
                src,
                dst,
                max_bytes,
            } => {
                walk_arg(src, f);
                walk_arg(dst, f);
                walk_opt(max_bytes, f);
            }
            StepKind::CopyGit { rev, from, to, .. } => {
                walk_arg(rev, f);
                walk_arg(from, f);
                walk_arg(to, f);
            }
            StepKind::Ls(arg) | StepKind::Read(arg) => walk_opt(arg, f),
            StepKind::Remove { path, .. } => walk_arg(path, f),
            StepKind::Prompt {
                message, default, ..
            } => {
                walk_arg(message, f);
                walk_opt(default, f);
            }
            StepKind::Write { path, contents } | StepKind::Append { path, contents } => {
                walk_arg(path, f);
                walk_opt(contents, f);
            }
            StepKind::AppendLine { path, contents } => {
                walk_arg(path, f);
                walk_arg(contents, f);
            }
            StepKind::Expand { path, overrides } => {
                walk_opt(path, f);
                for (_, value) in overrides {
                    walk_arg(value, f);
                }
            }
            StepKind::AssertEq {
                actual, expected, ..
            }
            | StepKind::AssertNe {
                actual, expected, ..
            } => {
                walk_target(actual, f);
                walk_opt(expected, f);
            }
            StepKind::AssertContains { haystack, needle } => {
                walk_target(haystack, f);
                walk_arg(needle, f);
            }
            StepKind::ListAppend { item, .. } => walk_arg(item, f),
            StepKind::RunExec { argv } => {
                for arg in argv {
                    walk_arg(arg, f);
                }
            }
            StepKind::WithIo { .. }
            | StepKind::WithIoBlock { .. }
            | StepKind::TypeAlias { .. }
            | StepKind::Workspace(_)
            | StepKind::InheritEnv { .. }
            | StepKind::Isolated { .. }
            | StepKind::IsolatedInheritEnv { .. }
            | StepKind::ReadLine { .. }
            | StepKind::Bind { .. }
            | StepKind::AsyncBlock { .. }
            | StepKind::Await { .. }
            | StepKind::Cancel { .. }
            | StepKind::RemoteBlock { .. }
            | StepKind::FuncDef { .. }
            | StepKind::Break
            | StepKind::Continue => {}
    });

    define_raw_string_walkers!(f, walk_arg, walk_opt, walk_target, {
        StepKind::Set { .. }
                | StepKind::Call { .. }
                | StepKind::Return { .. }
                | StepKind::For { .. }
                | StepKind::If { .. }
                | StepKind::Switch { .. }
                | StepKind::While { .. } => {}
                StepKind::Timeout { duration, .. } | StepKind::Sleep { duration } => {
                    walk_arg(duration, f);
                }
                StepKind::Fail { code, message, .. } => {
                    walk_opt(code, f);
                    walk_opt(message, f);
                }
                StepKind::Workdir(arg)
                | StepKind::Echo(arg)
                | StepKind::EchoStderr(arg)
                | StepKind::Run(arg)
                | StepKind::Mkdir(arg)
                | StepKind::Exit(arg) => walk_arg(arg, f),
                StepKind::Env { value, .. } => walk_arg(value, f),
                StepKind::Copy { from, to, .. }
                | StepKind::Symlink { from, to, .. }
                | StepKind::Archive {
                    src: from, dst: to, ..
                }
                | StepKind::Install { from, to } => {
                    walk_arg(from, f);
                    walk_arg(to, f);
                }
                StepKind::SetExecutable { path } => walk_arg(path, f),
                StepKind::Unarchive {
                    src,
                    dst,
                    max_bytes,
                } => {
                    walk_arg(src, f);
                    walk_arg(dst, f);
                    walk_opt(max_bytes, f);
                }
                StepKind::CopyGit { rev, from, to, .. } => {
                    walk_arg(rev, f);
                    walk_arg(from, f);
                    walk_arg(to, f);
                }
                StepKind::Ls(arg) | StepKind::Read(arg) => walk_opt(arg, f),
                StepKind::Remove { path, .. } => walk_arg(path, f),
                StepKind::Prompt {
                    message, default, ..
                } => {
                    walk_arg(message, f);
                    walk_opt(default, f);
                }
                StepKind::Write { path, contents } | StepKind::Append { path, contents } => {
                    walk_arg(path, f);
                    walk_opt(contents, f);
                }
                StepKind::AppendLine { path, contents } => {
                    walk_arg(path, f);
                    walk_arg(contents, f);
                }
                StepKind::Expand { path, overrides } => {
                    walk_opt(path, f);
                    for (_, value) in overrides {
                        walk_arg(value, f);
                    }
                }
                StepKind::AssertEq {
                    actual, expected, ..
                }
                | StepKind::AssertNe {
                    actual, expected, ..
                } => {
                    walk_target(actual, f);
                    walk_opt(expected, f);
                }
                StepKind::AssertContains { haystack, needle } => {
                    walk_target(haystack, f);
                    walk_arg(needle, f);
                }
                StepKind::ListAppend { item, .. } => walk_arg(item, f),
                StepKind::RunExec { argv } => {
                    for arg in argv {
                        walk_arg(arg, f);
                    }
                }
                StepKind::WithIo { .. }
                | StepKind::WithIoBlock { .. }
                | StepKind::TypeAlias { .. }
                | StepKind::Workspace(_)
                | StepKind::ImportFile { .. }
                | StepKind::ImportFuncs { .. }
                | StepKind::InheritEnv { .. }
                | StepKind::Isolated { .. }
                | StepKind::IsolatedInheritEnv { .. }
                | StepKind::ReadLine { .. }
                | StepKind::Bind { .. }
                | StepKind::AsyncBlock { .. }
                | StepKind::Await { .. }
                | StepKind::Cancel { .. }
                | StepKind::RemoteBlock { .. }
                | StepKind::FuncDef { .. }
                | StepKind::Break
                | StepKind::Continue => {}
    });

    /// Visit every immediate child kind: boxed sub-commands and the kinds
    /// of every body step. Delegates to the partition visitors so the
    /// two traversals can never disagree: [`walk_boxed_kinds`](Self::walk_boxed_kinds)
    /// first (payloads execute in place), then [`walk_child_steps`](Self::walk_child_steps)
    /// projected back to kinds (bodies dispatch under their own sites).
    pub fn walk_child_kinds(&self, f: &mut impl FnMut(&StepKind)) {
        self.walk_boxed_kinds(f);
        self.walk_child_steps(&mut |step| f(&step.kind));
    }

    /// Visit every immediate boxed sub-command: unsited `Box<StepKind>`
    /// payloads that execute in place under the enclosing dispatch
    /// site (`WithIo` commands, `Bind` captures). Sited child steps
    /// are NOT visited here; [`walk_child_steps`](Self::walk_child_steps)
    /// owns those. Exhaustive like
    /// [`walk_child_kinds`](Self::walk_child_kinds): a new boxed
    /// wrapper fails compilation here instead of silently skipping
    /// bind-time lowering.
    pub fn walk_boxed_kinds(&self, f: &mut impl FnMut(&StepKind)) {
        match self {
            StepKind::WithIo { cmd, .. } => f(cmd),
            StepKind::Bind { rhs, .. } => match rhs {
                BindRhs::Capture(cmd) => f(cmd),
                BindRhs::Async(_) | BindRhs::Expr(_) | BindRhs::Await { .. } => {}
            },
            StepKind::For { .. }
            | StepKind::While { .. }
            | StepKind::FuncDef { .. }
            | StepKind::Timeout { .. }
            | StepKind::Fail { .. }
            | StepKind::Isolated { .. }
            | StepKind::AsyncBlock { .. }
            | StepKind::RemoteBlock { .. }
            | StepKind::If { .. }
            | StepKind::Switch { .. }
            | StepKind::InheritEnv { .. }
            | StepKind::IsolatedInheritEnv { .. }
            | StepKind::TypeAlias { .. }
            | StepKind::Workdir(_)
            | StepKind::Workspace(_)
            | StepKind::Env { .. }
            | StepKind::Echo(_)
            | StepKind::EchoStderr(_)
            | StepKind::Run(_)
            | StepKind::RunExec { .. }
            | StepKind::Copy { .. }
            | StepKind::CopyGit { .. }
            | StepKind::Symlink { .. }
            | StepKind::Archive { .. }
            | StepKind::Unarchive { .. }
            | StepKind::Install { .. }
            | StepKind::SetExecutable { .. }
            | StepKind::Mkdir(_)
            | StepKind::Ls(_)
            | StepKind::Read(_)
            | StepKind::ReadLine { .. }
            | StepKind::Prompt { .. }
            | StepKind::Write { .. }
            | StepKind::Append { .. }
            | StepKind::AppendLine { .. }
            | StepKind::Remove { .. }
            | StepKind::Expand { .. }
            | StepKind::AssertEq { .. }
            | StepKind::AssertNe { .. }
            | StepKind::AssertContains { .. }
            | StepKind::Exit(_)
            | StepKind::WithIoBlock { .. }
            | StepKind::Set { .. }
            | StepKind::Await { .. }
            | StepKind::Cancel { .. }
            | StepKind::Sleep { .. }
            | StepKind::ListAppend { .. }
            | StepKind::Call { .. }
            | StepKind::ImportFile { .. }
            | StepKind::ImportFuncs { .. }
            | StepKind::Return { .. }
            | StepKind::Break
            | StepKind::Continue => {}
        }
    }

    /// Visit every immediate child step: sited `&[Step]` bodies whose
    /// coordinates the runtime dispatches under. Boxed sub-commands
    /// are NOT visited here; [`walk_boxed_kinds`](Self::walk_boxed_kinds)
    /// owns those. Exhaustive: a new block shape fails compilation
    /// here instead of silently skipping traversal.
    pub fn walk_child_steps(&self, f: &mut impl FnMut(&Step)) {
        fn walk_body(body: &[Step], f: &mut impl FnMut(&Step)) {
            for step in body {
                f(step);
            }
        }
        match self {
            StepKind::WithIo { .. } => {}
            StepKind::Bind { rhs, .. } => match rhs {
                BindRhs::Async(body) => walk_body(body, f),
                BindRhs::Capture(_) | BindRhs::Expr(_) | BindRhs::Await { .. } => {}
            },
            StepKind::For { body, .. }
            | StepKind::While { body, .. }
            | StepKind::FuncDef { body, .. }
            | StepKind::Timeout { body, .. }
            | StepKind::Fail { body, .. }
            | StepKind::Isolated { body }
            | StepKind::AsyncBlock { body }
            | StepKind::RemoteBlock { body, .. } => walk_body(body, f),
            StepKind::If {
                then_body,
                else_ifs,
                else_body,
                ..
            } => {
                walk_body(then_body, f);
                for (_, body) in else_ifs {
                    walk_body(body, f);
                }
                if let Some(body) = else_body {
                    walk_body(body, f);
                }
            }
            StepKind::Switch {
                cases,
                default_body,
                ..
            } => {
                for (_, body) in cases {
                    walk_body(body, f);
                }
                if let Some(body) = default_body {
                    walk_body(body, f);
                }
            }
            StepKind::InheritEnv { .. }
            | StepKind::IsolatedInheritEnv { .. }
            | StepKind::TypeAlias { .. }
            | StepKind::Workdir(_)
            | StepKind::Workspace(_)
            | StepKind::Env { .. }
            | StepKind::Echo(_)
            | StepKind::EchoStderr(_)
            | StepKind::Run(_)
            | StepKind::RunExec { .. }
            | StepKind::Copy { .. }
            | StepKind::CopyGit { .. }
            | StepKind::Symlink { .. }
            | StepKind::Archive { .. }
            | StepKind::Unarchive { .. }
            | StepKind::Install { .. }
            | StepKind::SetExecutable { .. }
            | StepKind::Mkdir(_)
            | StepKind::Ls(_)
            | StepKind::Read(_)
            | StepKind::ReadLine { .. }
            | StepKind::Prompt { .. }
            | StepKind::Write { .. }
            | StepKind::Append { .. }
            | StepKind::AppendLine { .. }
            | StepKind::Remove { .. }
            | StepKind::Expand { .. }
            | StepKind::AssertEq { .. }
            | StepKind::AssertNe { .. }
            | StepKind::AssertContains { .. }
            | StepKind::Exit(_)
            | StepKind::WithIoBlock { .. }
            | StepKind::Set { .. }
            | StepKind::Await { .. }
            | StepKind::Cancel { .. }
            | StepKind::Sleep { .. }
            | StepKind::ListAppend { .. }
            | StepKind::Call { .. }
            | StepKind::ImportFile { .. }
            | StepKind::ImportFuncs { .. }
            | StepKind::Return { .. }
            | StepKind::Break
            | StepKind::Continue => {}
        }
    }

    /// Visit every descendant expression in the full subtree: immediate
    /// expressions (deep via [`Expr::walk`](crate::ast::Expr::walk)) plus
    /// every nested body and boxed sub-command. The single traversal every
    /// AST inspection pass should use.
    pub fn walk_step_exprs(&self, f: &mut impl FnMut(&Expr)) {
        self.walk_exprs(&mut |expr| expr.walk(f));
        self.walk_child_kinds(&mut |kind| kind.walk_step_exprs(f));
    }

    /// Bare host-module import marker (`IMPORT [MOD]` lowers to
    /// `ImportFuncs { path: MOD, alias: None, no names }`): a scope
    /// directive, never a file load. Single owner for the sentinel
    /// shape so parser emission and every core consumer (expansion,
    /// dry-run, static, runtime) cannot disagree on what counts.
    /// Returns the module name when `self` is a marker.
    pub fn bare_module_marker(&self) -> Option<&str> {
        match self {
            StepKind::ImportFuncs {
                path,
                alias,
                func_names,
                type_names,
            } if is_bare_module_parts(path, alias.as_deref(), func_names, type_names) => {
                Some(path.as_str())
            }
            _ => None,
        }
    }

    /// Borrowed import payload of one `IMPORT` leaf (`Full` plus
    /// every `ImportFuncs` shape, bare markers included). Single
    /// owner for the `ImportFile` / `ImportFuncs` match, so core
    /// walkers never restate the discriminant to read payloads.
    /// Probe-free and zero-clone.
    pub fn as_import(&self) -> Option<StepImport<'_>> {
        match self {
            StepKind::ImportFile { path, alias } => Some(StepImport::Full {
                path: path.as_str(),
                alias: alias.as_str(),
            }),
            StepKind::ImportFuncs {
                path,
                alias,
                func_names,
                type_names,
            } => Some(StepImport::Harvest {
                path: path.as_str(),
                alias: alias.as_deref(),
                func_names: func_names.as_slice(),
                type_names: type_names.as_slice(),
            }),
            _ => None,
        }
    }

    /// Borrowed path plus full-vs-harvest shape for `IMPORT` leaves.
    /// Thin projection over [`StepKind::as_import`] via
    /// [`StepImport::parts`], so the which-variants-carry-a-path
    /// rule lives once. Probe-free and zero-clone.
    pub fn import_parts(&self) -> Option<StepImportParts<'_>> {
        self.as_import().map(StepImport::parts)
    }

    /// Borrowed import path for `IMPORT` leaves. Thin projection over
    /// [`StepKind::import_parts`], so the variant rule lives once.
    pub fn import_path(&self) -> Option<&str> {
        self.import_parts().map(|parts| parts.path)
    }
}

/// Parts-level owner for [`StepKind::bare_module_marker`]: true when
/// `(path, alias, func_names, type_names)` is a bare module marker.
/// Callers holding components (runtime `import_funcs`, expansion)
/// run here instead of restating the emptiness check.
pub fn is_bare_module_parts(
    _path: &str,
    alias: Option<&str>,
    func_names: &[String],
    type_names: &[String],
) -> bool {
    alias.is_none() && func_names.is_empty() && type_names.is_empty()
}

/// Parts-level owner for unaliased `TYPE` harvests (`IMPORT [TYPE T
/// FROM ...]`, mixed func+type harvests included): true when the
/// harvest binds bare names into the importing unit. The static
/// harvest scan and the walk's lexical accumulation both run here
/// instead of restating the shape, so collection and visibility
/// cannot disagree on what counts.
pub fn is_bare_type_harvest_parts(alias: Option<&str>, type_names: &[String]) -> bool {
    alias.is_none() && !type_names.is_empty()
}

/// Parts-level owner for unaliased `FUNC` harvests (`IMPORT [F FROM
/// ...]`, mixed func+type harvests included): true when the harvest
/// binds bare names into the importing unit. Mirrors
/// [`is_bare_type_harvest_parts`]: the static func-edge scan and the
/// retained-closure func recording both run here instead of restating
/// the shape, so collection and retention cannot disagree on what counts.
pub fn is_bare_func_harvest_parts(alias: Option<&str>, func_names: &[String]) -> bool {
    alias.is_none() && !func_names.is_empty()
}

/// User-visible step number for `steps[idx]`: bare module markers
/// (`IMPORT [MOD]` directives) never count, so diagnostics name the
/// script position the user sees. Single owner so runtime and static
/// checks cannot drift.
pub fn visible_step_number(steps: &[Step], idx: usize) -> usize {
    if idx >= steps.len() {
        return idx + 1;
    }
    steps
        .iter()
        .take(idx.saturating_add(1))
        .filter(|s| s.kind.bare_module_marker().is_none())
        .count()
        .max(1)
}

/// First-argument target for `ASSERT_EQ` / `ASSERT_CONTAINS`.
///
/// Values (`Arg`) evaluate in memory and never touch disk. The `Stdout`
/// and `Stderr` markers observe stream buffers. Pipes are asserted through
/// plain variables: a `$var` holding a `PIPE` peeks its backend bytes at
/// runtime, so no pipe marker variant exists. Bare `stdout` / `stderr`
/// spellings lower to markers; quoted spellings stay literal string
/// values, so quoting remains interchangeable everywhere.
#[derive(Debug, Clone, PartialEq)]
pub enum AssertTarget {
    Value(Arg),
    Stdout,
    Stderr,
}

impl AssertTarget {
    pub fn render(&self) -> String {
        match self {
            AssertTarget::Value(arg) => arg.render(),
            AssertTarget::Stdout => "stdout".to_string(),
            AssertTarget::Stderr => "stderr".to_string(),
        }
    }
}

/// Lower the first positional of `ASSERT_EQ` / `ASSERT_CONTAINS`.
///
/// `Arg::Expr` (variables, key-paths, calls) is always a value : a `$var`
/// holding a `PIPE` peeks its backend bytes at runtime. Bare (unquoted)
/// `stdout` / `stderr` spellings become stream markers; every other
/// spelling, quoted or not, stays a literal value. In particular a `$var`
/// holding a path never reads disk, and quoted `"stdout"` names the
/// seven-character string, not the stream.
fn lower_assert_target(arg: Arg) -> ParseResult<AssertTarget> {
    match arg {
        Arg::Expr(_) => Ok(AssertTarget::Value(arg)),
        Arg::String(text, quoted) if !quoted => match text.as_str() {
            "stdout" => Ok(AssertTarget::Stdout),
            "stderr" => Ok(AssertTarget::Stderr),
            _ => Ok(AssertTarget::Value(lower_assert_operand(Arg::String(
                text, false,
            )))),
        },
        other => Ok(AssertTarget::Value(lower_assert_operand(other))),
    }
}

/// Give bare (unquoted, template-free) assertion operands the same typing
/// they carry in expression positions, so `ASSERT_EQ $status 200` compares
/// `Int(200)` rather than the string `"200"`. Signed integers (`-5` in
/// first position), decimals (`3.5`), and `true`/`false` all convert;
/// everything else, including quoted strings, stays a string. Note a
/// grammar property, not a limitation of this helper: `$x -5` in argument
/// position parses as subtraction (`expr_add_sub`), so negative expected
/// values must be bound first (`LET $e: INT = 0 - 5`).
fn lower_assert_operand(arg: Arg) -> Arg {
    match arg {
        Arg::String(text, false) => {
            // Separators strip only when well-formed, so `1_000_000`
            // types as Int while `1__0` keeps its literal reading,
            // exactly like expression position. The original text
            // survives below for the string case.
            let clean = crate::command::strip_digit_separators(&text);
            if let Ok(i) = clean.parse::<i64>() {
                Arg::Expr(Expr::Literal(Value::int(i)))
            } else if clean.contains('.') && clean.parse::<f64>().is_ok() {
                Arg::Expr(Expr::Literal(Value::float(
                    clean.parse::<f64>().unwrap_or(f64::NAN),
                )))
            } else if text == "true" {
                Arg::Expr(Expr::Literal(Value::bool(true)))
            } else if text == "false" {
                Arg::Expr(Expr::Literal(Value::bool(false)))
            } else if text == "null" {
                Arg::Expr(Expr::Literal(Value::null()))
            } else {
                Arg::String(text, false)
            }
        }
        other => other,
    }
}

/// Shared positional lowering for `ASSERT_EQ`/`ASSERT_NE`: one actual plus
/// an optional expected, with `--hash` carrying the expectation in the
/// flag. Combining `--hash` with a positional expected is rejected so a
/// stray value cannot silently vanish. `verb` names the command for errors.
fn lower_equality_args(
    verb: &str,
    flags: Vec<(String, Arg)>,
    args: Vec<Arg>,
) -> ParseResult<(Option<String>, AssertTarget, Option<Arg>)> {
    let hash = flags
        .iter()
        .find(|(k, _)| k == "hash")
        .map(|(_, v)| v.as_str().to_string());
    let mut it = args.into_iter();
    let actual = lower_assert_target(it.next().ok_or_else(|| {
        ParseError::from_diagnostic(
            ParseErrorKind::Validation {
                command: verb.to_string(),
            },
            dsl_diag::assert_equality_requires_value(verb),
            &SpanContext::line_only(0),
        )
    })?)?;
    let remaining: Vec<Arg> = it.map(lower_assert_operand).collect::<Vec<Arg>>();
    let expected = if remaining.is_empty() {
        if hash.is_some() {
            None
        } else {
            return Err(ParseError::from_diagnostic(
                ParseErrorKind::Validation {
                    command: verb.to_string(),
                },
                dsl_diag::assert_equality_requires_expected(verb),
                &SpanContext::line_only(0),
            ));
        }
    } else {
        if hash.is_some() {
            return Err(ParseError::from_diagnostic(
                ParseErrorKind::Validation {
                    command: verb.to_string(),
                },
                dsl_diag::assert_equality_hash_with_expected(verb),
                &SpanContext::line_only(0),
            ));
        }
        Some(join_value(remaining, verb)?)
    };
    Ok((hash, actual, expected))
}

/// Right-hand side of one [`StepKind::Bind`]: the single owner for
/// the four binding forms, so parsing, `Display`, static checking,
/// and dispatch never restate the `LET`/`CONST` split per form.
#[derive(Debug, Clone, PartialEq)]
pub enum BindRhs {
    /// `LET $v: T = <expr>` / `CONST $N: T = <expr>`.
    Expr(Expr),
    /// `LET $v: T = <cmd>` capture (single command or wrapper).
    Capture(Box<StepKind>),
    /// `LET $v: T = ASYNC { ... }` task body.
    Async(Vec<crate::ast::Step>),
    /// `LET $v: T = AWAIT $t` join-and-bind.
    Await { task_var: String },
}

declare_commands! {
    structural [
        WithIo { bindings: Vec<IoBinding>, cmd: Box<StepKind> },
        WithIoBlock { bindings: Vec<IoBinding> },
        TypeAlias { name: String, target: String },
        For { key_var: Option<String>, key_type: Option<String>, var: String, var_type: String, in_expr: Expr, body: Vec<Step> },
        If { cond: Box<Expr>, then_body: Vec<Step>, else_ifs: Vec<(Box<Expr>, Vec<Step>)>, else_body: Option<Vec<Step>> },
        Switch { discriminant: Option<Box<Expr>>, cases: Vec<(Vec<Expr>, Vec<Step>)>, default_body: Option<Vec<Step>> },
        Bind { var: String, decl_type: String, is_const: bool, rhs: BindRhs },
        Set { var: String, expr: Expr },
        AsyncBlock { body: Vec<Step> },
        Await { var: String },
        Cancel { var: String },
        Timeout { duration: Arg, body: Vec<Step> },
        Fail { code: Option<Arg>, message: Option<Arg>, body: Vec<Step> },
        Isolated { body: Vec<Step> },
        IsolatedInheritEnv { keys: Vec<String> },
        RemoteBlock { target: String, vars: Vec<String>, env: Vec<String>, body: Vec<Step> },
        RunExec { argv: Vec<Arg> },
        FuncDef { name: String, params: Vec<SpelledParam>, return_type: String, is_async: bool, body: Vec<Step>, docs: Option<(String, String)> },
        Call { name: String, args: Vec<Expr> },
        Return { expr: Box<Expr>, is_bare: bool },
        ImportFile { path: String, alias: String },
        ImportFuncs {
            path: String,
            alias: Option<String>,
            func_names: Vec<String>,
            type_names: Vec<String>,
        },
        While { cond: Box<Expr>, body: Vec<Step> },
        Break,
        Continue,
    ]

    Workdir => [
        name: KEYWORD_WORKDIR,
        variant: Workdir(Arg),
        syntax: "WORKDIR <path>",
        summary: "Change the working directory.",
        description: indoc! {r#"
            Sets the current working directory.

            Relative paths resolve against the current directory; `/` resets to
            the workspace root. Paths cannot escape the workspace.
        "#},
        args: &[ ArgSpec { name: "path", arg_type: ArgType::Path, description: "Directory to change to", io: IoDirection::Write, index: 0, required: true, fallback_stream: None } ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "change working directory", fence_meta: None, code: indoc! {r#"
            # Later relative paths resolve under the new directory.
            WORKDIR project/src
            WRITE generated.txt generated-under-workdir

            LET $body: STRING = READ generated.txt
            ASSERT_EQ $body "generated-under-workdir"
        "#} },             Example { name: "workdir in a scoped block", fence_meta: None, code: indoc! {r#"
            # The block reverts to the starting directory on exit.
            IMPORT [STD]
            LET $outside: PATH = CWD()
            MKDIR project

            [bool:true] {
                WORKDIR project
                WRITE inner.txt inner
            }

            LET $back: PATH = CWD()
            ASSERT_EQ $back $outside
            LET $body: STRING = READ project/inner.txt
            ASSERT_EQ $body "inner"
        "#} } ],
        lower: |_flags, args| {
            let path = args.into_iter().next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_WORKDIR.to_string(),
                    },
                    dsl_diag::workdir_requires_path(),
                    &SpanContext::line_only(0),
                )
            })?;
            Ok(StepKind::Workdir(path))
        },
    ],

    Workspace => [
        name: KEYWORD_WORKSPACE,
        variant: Workspace(WorkspaceTarget),
        syntax: "WORKSPACE (SNAPSHOT|LOCAL|CACHE|SYSTEM) [--local]",
        summary: "Switch workspace roots.",
        description: indoc! {r#"
            Switches the workspace root. The selection reverts at scope
            exit like `WORKDIR`.

            - `SNAPSHOT`: the materialized build snapshot (the default).
              One session-shared directory: every selection resolves to
              it, in any block.
            - `LOCAL`: the local workspace directory.
            - `CACHE`: a persistent per-project directory shared across
              runs, never evicted. It lives under the OS user cache
              (`OXDOCK_CACHE_DIR` pins an exact directory);
              `WORKSPACE CACHE --local` keeps it in
              `<project>/.cache/workspace` instead.
            - `SYSTEM`: full filesystem access. Scripts using it are not
              hermetic.
        "#},
        args: &[ ArgSpec { name: "target", arg_type: ArgType::OneOf(&[WORKSPACE_SNAPSHOT, WORKSPACE_LOCAL, WORKSPACE_CACHE, WORKSPACE_SYSTEM]), description: "Target root", io: IoDirection::Write, index: 0, required: true, fallback_stream: None } ],
        flags: &[ FlagSpec { name: "local", long: "--local", value_type: FlagValueType::Flag, required: false, description: "Use the project-local cache directory instead of the OS user cache (CACHE only)" } ],
        default_output: None,
        examples: &[ Example { name: "switch roots", fence_meta: None, code: indoc! {r#"
            IMPORT [STD]
            WORKSPACE LOCAL

            LET $t: STRING = PATH_TYPE(".")
            ASSERT_EQ $t "dir"
        "#} }, Example { name: "workspace cache in a scoped block", fence_meta: None, code: indoc! {r#"
            [bool:true] {
                WORKSPACE CACHE
                WRITE cached.txt cached-content
            }

            COPY --from-workspace CACHE cached.txt restored.txt
            LET $body: STRING = READ restored.txt
            ASSERT_EQ $body "cached-content"
        "#} } ],
        lower: |flags, args| {
            let local = flags.iter().any(|(k, _)| k == "local");
            let target = args.into_iter().next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_WORKSPACE.to_string(),
                    },
                    dsl_diag::workspace_requires_target(),
                    &SpanContext::line_only(0),
                )
            })?;
            match target.as_str() {
                WORKSPACE_SNAPSHOT | WORKSPACE_LOCAL | WORKSPACE_SYSTEM if local => Err(ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_WORKSPACE.to_string(),
                    },
                    dsl_diag::workspace_local_needs_cache(),
                    &SpanContext::line_only(0),
                )),
                WORKSPACE_SNAPSHOT => Ok(StepKind::Workspace(WorkspaceTarget::Snapshot)),
                WORKSPACE_LOCAL => Ok(StepKind::Workspace(WorkspaceTarget::Local)),
                WORKSPACE_CACHE => Ok(StepKind::Workspace(WorkspaceTarget::Cache { local })),
                WORKSPACE_SYSTEM => Ok(StepKind::Workspace(WorkspaceTarget::System)),
                other => Err(ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_WORKSPACE.to_string(),
                    },
                    dsl_diag::workspace_unknown_target(other),
                    &SpanContext::line_only(0),
                )),
            }
        },
    ],

    Env => [
        name: KEYWORD_ENV,
        variant: Env { key: String, value: Arg },
        syntax: "ENV KEY=value",
        summary: "Set an environment variable.",
        description: indoc! {r#"
            Inserts or updates an env var.

            The value uses the unified string-value rules shared by every command:
            `"..."` or `'...'` quotes keep exact bytes (spaces, tabs), a lone `$var`
            evaluates that variable, `{{ ... }}` placeholders interpolate, unquoted
            words join with single spaces, and the first `=` splits key from value
            (`KEY=a=b` stores `a=b`).

            A `$var` inside larger text stays literal — write `{{ $var }}` to
            interpolate there.
        "#},
        args: &[ ArgSpec { name: "assignment", arg_type: ArgType::String, description: "KEY=value pair; the value resolves as `STRING`", io: IoDirection::Write, index: 0, required: true, fallback_stream: None } ],
        flags: &[],
        default_output: None,
        examples: &[
            Example { name: "set env", fence_meta: None, code: indoc! {r#"
                ENV APP_MODE=production
                LET $mode: STRING = env:APP_MODE
                ASSERT_EQ $mode "production"
            "#} },
            Example { name: "quoted value with spaces", fence_meta: None, code: indoc! {r#"
                # Quotes keep the space: SET_FORTH stores `outer scope`.
                ENV SET_FORTH="outer scope"
                WRITE out.txt "{{ env:SET_FORTH }}"

                LET $body: STRING = READ out.txt
                ASSERT_EQ $body "outer scope"
            "#} },
            Example { name: "variable value", fence_meta: None, code: indoc! {r#"
                # A lone $var evaluates, like ECHO $var.
                LET $who: STRING = "Alice"
                ENV GREETING=$who
                WRITE out.txt "{{ env:GREETING }}"

                LET $body: STRING = READ out.txt
                ASSERT_EQ $body "Alice"
            "#} },
            Example { name: "all value forms agree", fence_meta: None, code: indoc! {r#"
                # A bare variable, a quoted literal, and a template all
                # store plain strings through the same value rules.
                LET $x: STRING = "Ada"
                ENV A=$x
                ENV B="hello world"
                ENV C="{{ $x }} concatenated"
                WRITE check.txt "{{ env:A }}|{{ env:B }}|{{ env:C }}"

                LET $body: STRING = READ check.txt
                ASSERT_EQ $body "Ada|hello world|Ada concatenated"
            "#} },
            Example { name: "scoped env reverts", fence_meta: None, code: indoc! {r#"
                # ENV inside a braced block reverts when the block exits
                ENV MODE=production

                [bool:true] {
                    ENV MODE=staging
                    WRITE inner.txt "{{ env:MODE }}"
                }

                WRITE outer.txt "{{ env:MODE }}"

                LET $inner_body: STRING = READ inner.txt
                ASSERT_EQ $inner_body "staging"

                LET $outer_body: STRING = READ outer.txt
                ASSERT_EQ $outer_body "production"
            "#} },
            Example { name: "guarded assignment persists, guarded block reverts", fence_meta: None, code: indoc! {r#"
                # A guarded single assignment persists in the enclosing scope.
                ENV MODE=production
                ENV STAGE_IT=yes
                [env:STAGE_IT] ENV MODE=staging
                LET $staged: STRING = "{{ env:MODE }}"
                ASSERT_EQ $staged "staging"

                # The same guard on a block opens a scope instead, so the
                # assignment inside reverts when the block closes.
                [env:STAGE_IT] {
                    ENV MODE=temporary
                    WRITE inner.txt "{{ env:MODE }}"
                }

                # MODE is staging again after the block, and the file written
                # inside the block persists.
                LET $in_block: STRING = READ inner.txt
                ASSERT_EQ $in_block "temporary"
                LET $back: STRING = "{{ env:MODE }}"
                ASSERT_EQ $back "staging"

                # A false guard skips the whole block, so its assignment
                # never happens at all.
                [not(env:STAGE_IT)] {
                    ENV MODE=never
                    WRITE never.txt "{{ env:MODE }}"
                }
                LET $still: STRING = "{{ env:MODE }}"
                ASSERT_EQ $still "staging"
            "#} },
            Example { name: "shell reads env per platform", fence_meta: None, code: indoc! {r#"
                # A shell command reads its own environment, with
                # per-platform spelling: quoted "$VAR" passes the parser
                # through untouched on Unix ...
                ENV PROXY_PORT=23791

                [family:unix] LET $o: STRING = RUN echo serving on "$PROXY_PORT"

                # ... while cmd expands %VAR% on Windows.
                [family:windows] LET $o: STRING = RUN echo serving on %PROXY_PORT%

                ASSERT_CONTAINS $o "23791"
            "#} },
            Example { name: "env guard presence", fence_meta: None, code: indoc! {r#"
                # Bare guards test presence, not truth: empty fails,
                # every non-empty string passes, even `false` and `0`.
                ENV EMPTY_VALUE = ""
                ENV FALSE_WORD = "false"
                ENV ZERO_WORD = "0"

                # Empty is absent, so this write is skipped.
                [env:EMPTY_VALUE] ECHO should-not-appear

                # Non-empty words run, even when they look boolean or numeric.
                [env:FALSE_WORD] ECHO falsy-passes
                [env:ZERO_WORD] ECHO zero-passes

                # Negation inverts presence, so the empty case runs here.
                [not(env:EMPTY_VALUE)] ECHO negated-passes

                # Exact stdout proves the skipped guard never emitted.
                ASSERT_EQ stdout "falsy-passes\nzero-passes\nnegated-passes\n"
            "#} },
            Example { name: "undeclared env guard fails", fence_meta: Some("expect_error:\"env:OXDOCK_DOC_NO_SUCH_GUARD\""), code: indoc! {r#"
                # Guard names need the same declaration as reads: no
                # ENV or INHERIT_ENV declares this name, so the static
                # gate fails closed before anything runs.
                [env:OXDOCK_DOC_NO_SUCH_GUARD] ECHO never-runs
            "#} },
        ],
        lower: |_flags, args| lower_env_assignment(args),
    ],

    InheritEnv => [
        name: KEYWORD_INHERIT_ENV,
        variant: InheritEnv { keys: Vec<String> },
        syntax: "INHERIT_ENV [<key>, ...]",
        summary: "Inherit env vars from host.",
        description: indoc! {r#"
            Declares which host environment variables to inherit into the script.

            Must appear before any other commands. Several directives may
            appear so platform-specific names ride explicit guards
            (`[family:windows] INHERIT_ENV [USERPROFILE]`); each guarded
            line runs only when its guard passes.

            Sandbox defaults need no declaration: loader bindings,
            terminal defaults, the host lookup path, and the user's
            profile locations seed automatically. See OxDock
            Environment Variable Contracts for the exact list, which grows with the
            engine.

            Secrets and tool config stay opt-in here: a token or a
            `CARGO_HOME` override arrives only through this directive.
        "#},
        args: &[ ArgSpec { name: "keys", arg_type: ArgType::Rest(&ArgType::String), description: "Host variables to inherit", io: IoDirection::Read, index: 0, required: false, fallback_stream: None } ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "inherit env", fence_meta: None, code: indoc! {r#"
            [family:unix] INHERIT_ENV [HOME]
            LET $path: STRING = env:PATH
            [family:unix] ASSERT_CONTAINS $path ":"
            [family:windows] ASSERT_CONTAINS $path ";"
        "#} } ],
        lower: |_flags, args| {
            let keys = args.into_iter().map(|a| a.as_str().to_string()).collect();
            Ok(StepKind::InheritEnv { keys })
        },
    ],

    Echo => [
        name: KEYWORD_ECHO,
        variant: Echo(Arg),
        syntax: "ECHO <message>",
        summary: "Print to stdout.",
        description: "Outputs message to stdout.",
        args: &[ ArgSpec { name: "message", arg_type: ArgType::Rest(&ArgType::String), description: "Text", io: IoDirection::Write, index: 0, required: true, fallback_stream: None } ],
        flags: &[],
        default_output: Some(Stream::Stdout),
        examples: &[
            Example { name: "echo", fence_meta: None, code: indoc! {r#"
                ECHO build-complete
                ASSERT_CONTAINS stdout "build-complete"
            "#} },
            Example { name: "variables", fence_meta: None, code: indoc! {r#"
                # {{ }} interpolates inside text; a lone $var evaluates on its own.
                LET $x: STRING = "World"
                ECHO "braced:{{ $x }}"
                ECHO $x
                ASSERT_EQ stdout "braced:World\nWorld\n"
            "#} },
            Example { name: "interpolation", fence_meta: None, code: indoc! {r#"
                # `{{ env:KEY }}` reads the script environment; `$NAME`
                # reads either binding. Spelling rules:
                # `script_env:` is always case-sensitive; `env:` is
                # case-sensitive too, except on Windows where it matches
                # case-insensitively. Every read must be declared first:
                # KEY here comes from the ENV below.
                ENV USER=OxDock
                CONST $WHO: STRING = "Ada"
                ECHO "Hello {{ env:USER }}! Hi {{ $WHO }}! Again {{ script_env:USER }}!"
                ASSERT_CONTAINS stdout "Hello OxDock! Hi Ada! Again OxDock!"
            "#} },
            Example { name: "undeclared env read fails", fence_meta: Some("expect_error:\"env:OXDOCK_DOC_NO_SUCH_KEY\""), code: indoc! {r#"
                # No declaration anywhere: the whole-closure static gate
                # rejects the read before the first step runs. (The
                # error names the variable: undeclared environment
                # variable `env:OXDOCK_DOC_NO_SUCH_KEY`.)
                ECHO "Hello {{ env:OXDOCK_DOC_NO_SUCH_KEY }}!"
            "#} },
        ],
        lower: |_flags, args| Ok(StepKind::Echo(join_value(args, KEYWORD_ECHO)?)),
    ],

    EchoStderr => [
        name: KEYWORD_ECHO_STDERR,
        variant: EchoStderr(Arg),
        syntax: "ECHO_STDERR <message>",
        summary: "Print to stderr.",
        description: "Outputs message to stderr. Diagnostics and warnings ride this stream so stdout stays machine-readable for pipes and captures.",
        args: &[ ArgSpec { name: "message", arg_type: ArgType::Rest(&ArgType::String), description: "Text", io: IoDirection::Write, index: 0, required: true, fallback_stream: None } ],
        flags: &[],
        default_output: Some(Stream::Stderr),
        examples: &[
            Example { name: "echo stderr", fence_meta: None, code: indoc! {r#"
                ECHO_STDERR build-failed
                ASSERT_CONTAINS stderr "build-failed"
            "#} },
            Example { name: "variables", fence_meta: None, code: indoc! {r#"
                LET $x: STRING = "World"
                ECHO_STDERR "braced:{{ $x }}"
                ECHO_STDERR $x
                ECHO_STDERR hello dear $x
                ASSERT_CONTAINS stderr "braced:World\nWorld\nhello dear World\n"
            "#} },
        ],
        lower: |_flags, args| Ok(StepKind::EchoStderr(join_value(args, KEYWORD_ECHO_STDERR)?)),
    ],

    Run => [
        name: KEYWORD_RUN,
        variant: Run(Arg),
        syntax: "RUN <command...> | RUN [\"exe\", \"arg\", ...] | RUN $list",
        summary: "Execute shell command or direct executable.",
        description: indoc! {r#"
            Three forms, picked by the argument shape:

            - Shell form (`RUN <command...>`): runs the joined command
              string in the batch shell (`sh -c` / `cmd /C`). A `STRING`
              argument, literal or variable, keeps this form.
            - Exec form (`RUN ["exe", "arg", ...]`): spawns the executable
              directly, with no shell (no expansion, globbing, redirection,
              or pipes). Quoted `{{ ... }}` templates interpolate per
              literal element.
            - Variable form (`RUN $list`): any `LIST` value takes the
              direct-argv path, including `LIST<STRING>`, `LIST<PATH>`, and
              nested lists flattened like the exec form. Each element is
              one literal word: spaces stay inside the word, shell
              metacharacters are never interpreted, and `{{ ... }}` text
              inside an element passes verbatim as data.

            Never the operator's login shell: login shells re-pollute
            scrubbed children from system profiles and break script
            portability, so step execution is pinned to POSIX `sh`
            (interactive `oxdock --shell` still uses `$SHELL`).

            A `LIST` inside a mixed shell line (`RUN $list --flag`,
            `RUN cmd $list`, `RUN "{{ $list }}"`) fails closed instead of
            space-joining. Extend the list with `LIST_APPEND`, pass it as
            one exec-form element, or build shell text explicitly with
            `STD::SHELL_JOIN_ARGS($list)`.

            Guards and wrappers (`ASYNC`, `TIMEOUT`, `WITH_IO`, `LET`)
            apply to all forms.
        "#},
        args: &[ ArgSpec { name: "command", arg_type: ArgType::Rest(&ArgType::String), description: "Command", io: IoDirection::Write, index: 0, required: true, fallback_stream: None } ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "run", fence_meta: None, code: indoc! {r#"
            # Spawned children resolve through the seeded host PATH:
            # closed child env is the default, not ambient inherit.
            RUN echo hello

            # Captured runs prove the output, not just the exit status.
            LET $o: STRING = RUN echo hello
            ASSERT_CONTAINS $o "hello"
        "#}         }, Example { name: "run exec form", fence_meta: None, code: indoc! {r#"
            # No shell: `>` stays a literal argument, so no file is created.
            # Toolchain spawns bridge the host home explicitly: rustup
            # shims resolve toolchains through the host home.
            IMPORT [STD]
            [family:unix] INHERIT_ENV [HOME]
            [family:windows] INHERIT_ENV [USERPROFILE]
            RUN ["cargo", "--version", ">", "x.txt"]
            ASSERT_CONTAINS stdout "cargo"

            LET $t: STRING = PATH_TYPE("x.txt")
            ASSERT_EQ $t "absent"
        "#} }, Example { name: "run variable form", fence_meta: None, code: indoc! {r#"
            # Variable form: a LIST value spawns direct argv, exactly
            # like the exec form. Toolchain spawns bridge the host
            # home explicitly, as in the exec form example.
            IMPORT [STD]
            [family:unix] INHERIT_ENV [HOME]
            [family:windows] INHERIT_ENV [USERPROFILE]
            LET $argv: LIST<STRING> = ["cargo", "--version"]
            RUN $argv
            ASSERT_CONTAINS stdout "cargo"

            # Elements stay single literal words on Unix: the space
            # inside "hello world" survives, and the semicolon never
            # reaches a shell, so no second command runs.
            [family:unix] {
              LET $words: LIST<STRING> = [
                "/bin/echo",
                "hello world",
                "a; echo not-run"
              ]
              RUN $words
              ASSERT_CONTAINS stdout "hello world"
              ASSERT_CONTAINS stdout "a; echo not-run"
            }
        "#} }, Example { name: "run binding reads", fence_meta: None, code: indoc! {r#"
            # The shell line expands templates and `$var` reads before
            # spawning: the shell sees values, never spellings.
            CONST $WHO: STRING = "world"
            LET $tpl: STRING = RUN echo "{{ $WHO }}"
            ASSERT_CONTAINS $tpl "world"

            # A bare `$var` outside a template reads the same way.
            LET $sigil: STRING = RUN echo $WHO
            ASSERT_CONTAINS $sigil "world"

            # Bare words pass through untouched and never resolve.
            LET $raw: STRING = RUN echo who
            ASSERT_CONTAINS $raw "who"
        "#} }, Example { name: "run interpolation", fence_meta: None, code: indoc! {r#"
            # DSL fills templates before the shell runs. The shell
            # expands only what DSL leaves behind.
            IMPORT [STD]
            ENV DEMO_MSG=from-env
            CONST $WHO: STRING = "world"

            # DSL variable: template and bare sigil read the same binding.
            LET $a: STRING = RUN echo "{{ $WHO }}"
            ASSERT_CONTAINS $a "world"
            LET $b: STRING = RUN echo $WHO
            ASSERT_CONTAINS $b "world"

            # Embedded sigil expands too when a DSL var matches.
            LET $c: STRING = RUN echo hi-$WHO
            ASSERT_CONTAINS $c "hi-world"

            # DSL env: both template spellings read the script env above.
            LET $d: STRING = RUN echo "{{ env:DEMO_MSG }}"
            ASSERT_CONTAINS $d "from-env"
            LET $e: STRING = RUN echo "{{ script_env:DEMO_MSG }}"
            ASSERT_CONTAINS $e "from-env"

            # Expression read first, template second: same value either way.
            LET $v: STRING = env:DEMO_MSG
            LET $w: STRING = RUN echo "{{ $v }}"
            ASSERT_CONTAINS $w "from-env"

            # Pure call inside a placeholder runs before the shell.
            LET $f: STRING = RUN echo '{{ STD::TEXT_TO_UPPER("hi") }}'
            ASSERT_CONTAINS $f "HI"

            # Bare words pass through untouched and never resolve.
            LET $g: STRING = RUN echo who
            ASSERT_CONTAINS $g "who"

            # Escaped dollar skips DSL, so the shell reads the env.
            # Unix expands it, Windows cmd leaves dollars literal.
            LET $h: STRING = RUN echo \$DEMO_MSG
            [family:unix] ASSERT_CONTAINS $h "from-env"
            [family:windows] ASSERT_CONTAINS $h "$DEMO_MSG"

            # Escaped braces skip the template, so both shells print it.
            # The needle escapes too, or the assert would interpolate it.
            LET $i: STRING = RUN echo "\{{ env:DEMO_MSG }}"
            ASSERT_CONTAINS $i "\{{ env:DEMO_MSG }}"

            # Shell native reads: no DSL var by that name, so DSL leaves
            # the spelling and the child env expands it. Quoted dollar
            # on Unix, percent signs on Windows.
            [family:unix] LET $s: STRING = RUN echo serving on "$DEMO_MSG"
            [family:unix] ASSERT_CONTAINS $s "from-env"
            [family:windows] LET $s: STRING = RUN echo serving on %DEMO_MSG%
            [family:windows] ASSERT_CONTAINS $s "from-env"
        "#} } ],
        lower: |_flags, args| match args.as_slice() {
            [Arg::Expr(Expr::List(elems))] if elems.is_empty() => {
                Err(ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_RUN.to_string(),
                    },
                    dsl_diag::needs_value(KEYWORD_RUN),
                    &SpanContext::line_only(0),
                ))
            }
            [Arg::Expr(Expr::List(elems))] => Ok(StepKind::RunExec {
                argv: elems.iter().cloned().map(Arg::Expr).collect(),
            }),
            _ => Ok(StepKind::Run(join_value(args, KEYWORD_RUN)?)),
        },
    ],

    Copy => [
        name: KEYWORD_COPY,
        variant: Copy { from_workspace: Option<WorkspaceTarget>, from_host: bool, to_host: bool, from: Arg, to: Arg },
        syntax: "COPY [--from-workspace SNAPSHOT|LOCAL|CACHE|SYSTEM] [--from-host | --to-host] <from> <to>",
        summary: "Copy file into workspace.",
        description: "Copies from host (the source is never moved or modified). Docker destination semantics: a file copied onto a directory (an existing one, or a trailing-slash spell like `out/`) is duplicated inside it under its own basename; a directory source duplicates its contents into the destination; any other destination path is created holding the copied bytes.",
        args: &[
            ArgSpec { name: "from", arg_type: ArgType::Path, description: "Source", io: IoDirection::Read, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "to", arg_type: ArgType::Path, description: "Dest", io: IoDirection::Write, index: 1, required: true, fallback_stream: None },
        ],
        flags: &[ FlagSpec { name: "from_workspace", long: "--from-workspace", value_type: FlagValueType::String, required: false, description: "Copy from the given workspace root instead of the build context" }, FlagSpec { name: "from_host", long: "--from-host", value_type: FlagValueType::Flag, required: false, description: "Fetch from the host workspace into the guest (REMOTE bodies only)" }, FlagSpec { name: "to_host", long: "--to-host", value_type: FlagValueType::Flag, required: false, description: "Push from the guest workspace back to the host (REMOTE bodies only)" } ],
        default_output: None,
        examples: &[ Example { name: "copy", fence_meta: Some("roots:unified"), code: indoc! {r#"
            # Copy to a new name, then read back.
            WRITE src.txt content
            COPY src.txt dst.txt

            LET $body: STRING = READ dst.txt
            ASSERT_EQ $body "content"
        "#} }, Example { name: "copy from workspace", fence_meta: None, code: indoc! {r#"
            # Same name, different contents per root: only LOCAL has ws-content.
            WRITE shared.txt from-snapshot
            WORKSPACE LOCAL
            WRITE shared.txt ws-content

            WORKSPACE SNAPSHOT
            COPY --from-workspace LOCAL shared.txt ws-copy.txt

            LET $body: STRING = READ ws-copy.txt
            ASSERT_EQ $body "ws-content"
        "#} } ],
        lower: |flags, args| {
            let from_workspace = flags
                .iter()
                .find(|(k, _)| k == "from_workspace")
                .map(|(_, v)| match v.as_str() {
                    WORKSPACE_SNAPSHOT => Ok(WorkspaceTarget::Snapshot),
                    WORKSPACE_LOCAL => Ok(WorkspaceTarget::Local),
                    WORKSPACE_CACHE => Ok(WorkspaceTarget::Cache { local: false }),
                    WORKSPACE_SYSTEM => Ok(WorkspaceTarget::System),
                    other => Err(ParseError::from_diagnostic(
                        ParseErrorKind::Validation {
                            command: KEYWORD_COPY.to_string(),
                        },
                        dsl_diag::unknown_workspace_source(KEYWORD_COPY, other),
                        &SpanContext::line_only(0),
                    )),
                })
                .transpose()?;
            let mut it = args.into_iter();
            let from = it.next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_COPY.to_string(),
                    },
                    dsl_diag::copy_requires_source(),
                    &SpanContext::line_only(0),
                )
            })?;
            let to = it.next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_COPY.to_string(),
                    },
                    dsl_diag::copy_requires_destination(),
                    &SpanContext::line_only(0),
                )
            })?;
            let from_host = flags.iter().any(|(k, _)| k == "from_host");
            let to_host = flags.iter().any(|(k, _)| k == "to_host");
            if from_host && to_host {
                return Err(ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_COPY.to_string(),
                    },
                    dsl_diag::copy_host_exclusion(),
                    &SpanContext::line_only(0),
                ));
            }
            Ok(StepKind::Copy { from_workspace, from_host, to_host, from, to })
        },
    ],

    CopyGit => [
        name: KEYWORD_COPY_GIT,
        variant: CopyGit { rev: Arg, from: Arg, to: Arg, include_dirty: bool },
        syntax: "COPY_GIT [--include-dirty] <rev> <src> <dst>",
        summary: "Copy from git revision.",
        description: "Checkout and copy.",
        args: &[
            ArgSpec { name: "rev", arg_type: ArgType::String, description: "Rev", io: IoDirection::Read, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "src", arg_type: ArgType::Path, description: "Src", io: IoDirection::Read, index: 1, required: true, fallback_stream: None },
            ArgSpec { name: "dst", arg_type: ArgType::Path, description: "Dst", io: IoDirection::Write, index: 2, required: true, fallback_stream: None },
        ],
        flags: &[ FlagSpec { name: "dirty", long: "--include-dirty", value_type: FlagValueType::Flag, required: false, description: "Include dirty" } ],
        default_output: None,
        examples: &[ Example { name: "git copy missing source errors", fence_meta: Some("expect_error:\"COPY source missing\""), code: indoc! {r#"COPY_GIT HEAD src.txt dst.txt"#} } ],
        lower: |flags, args| {
            let include_dirty = flags.iter().any(|(k, _)| k == "dirty");
            let mut it = args.into_iter();
            let rev = it.next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_COPY_GIT.to_string(),
                    },
                    dsl_diag::copy_git_requires_revision(),
                    &SpanContext::line_only(0),
                )
            })?;
            let from = it.next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_COPY_GIT.to_string(),
                    },
                    dsl_diag::copy_git_requires_source(),
                    &SpanContext::line_only(0),
                )
            })?;
            let to = it.next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_COPY_GIT.to_string(),
                    },
                    dsl_diag::copy_git_requires_destination(),
                    &SpanContext::line_only(0),
                )
            })?;
            Ok(StepKind::CopyGit { rev, from, to, include_dirty })
        },
    ],

    Symlink => [
        name: KEYWORD_SYMLINK,
        variant: Symlink { from_workspace: Option<WorkspaceTarget>, from: Arg, to: Arg },
        syntax: "SYMLINK [--from-workspace SNAPSHOT|LOCAL|CACHE|SYSTEM] <from> <to>",
        summary: "Create symlink.",
        description: "Creates symlink. A directory destination (existing, or a trailing-slash spell) receives the link under the source basename.",
        args: &[
            ArgSpec { name: "from", arg_type: ArgType::Path, description: "Target", io: IoDirection::Read, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "to", arg_type: ArgType::Path, description: "Link", io: IoDirection::Write, index: 1, required: true, fallback_stream: None },
        ],
        flags: &[ FlagSpec { name: "from_workspace", long: "--from-workspace", value_type: FlagValueType::String, required: false, description: "Symlink from the given workspace root instead of the build context" } ],
        default_output: None,
        examples: &[ Example { name: "symlink", fence_meta: Some("roots:unified"), code: indoc! {r#"
            # A symlink reads like its target.
            WRITE original.txt content
            SYMLINK original.txt link.txt

            LET $body: STRING = READ link.txt
            ASSERT_EQ $body "content"
        "#} }, Example { name: "symlink from workspace", fence_meta: None, code: indoc! {r#"
            # Same name, different contents per root: only LOCAL has ws-content.
            WRITE shared.txt from-snapshot
            WORKSPACE LOCAL
            WRITE shared.txt ws-content

            WORKSPACE SNAPSHOT
            SYMLINK --from-workspace LOCAL shared.txt ws-link.txt

            LET $body: STRING = READ ws-link.txt
            ASSERT_EQ $body "ws-content"
        "#} } ],
        lower: |flags, args| {
            let from_workspace = flags
                .iter()
                .find(|(k, _)| k == "from_workspace")
                .map(|(_, v)| match v.as_str() {
                    WORKSPACE_SNAPSHOT => Ok(WorkspaceTarget::Snapshot),
                    WORKSPACE_LOCAL => Ok(WorkspaceTarget::Local),
                    WORKSPACE_CACHE => Ok(WorkspaceTarget::Cache { local: false }),
                    WORKSPACE_SYSTEM => Ok(WorkspaceTarget::System),
                    other => Err(ParseError::from_diagnostic(
                        ParseErrorKind::Validation {
                            command: KEYWORD_SYMLINK.to_string(),
                        },
                        dsl_diag::unknown_workspace_source(KEYWORD_SYMLINK, other),
                        &SpanContext::line_only(0),
                    )),
                })
                .transpose()?;
            let mut it = args.into_iter();
            let from = it.next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_SYMLINK.to_string(),
                    },
                    dsl_diag::symlink_requires_source(),
                    &SpanContext::line_only(0),
                )
            })?;
            let to = it.next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_SYMLINK.to_string(),
                    },
                    dsl_diag::symlink_requires_target(),
                    &SpanContext::line_only(0),
                )
            })?;
            Ok(StepKind::Symlink { from_workspace, from, to })
        },
    ],

    Mkdir => [
        name: KEYWORD_MKDIR,
        variant: Mkdir(Arg),
        syntax: "MKDIR <path>",
        summary: "Create directory.",
        description: "Creates dir with parents.",
        args: &[ ArgSpec { name: "path", arg_type: ArgType::Path, description: "Dir path", io: IoDirection::Write, index: 0, required: true, fallback_stream: None } ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "mkdir", fence_meta: None, code: indoc! {r#"
            IMPORT [STD]
            MKDIR deeply/nested/tree

            LET $t: STRING = PATH_TYPE("deeply/nested/tree")
            ASSERT_EQ $t "dir"
        "#} } ],
        lower: |_flags, args| Ok(StepKind::Mkdir(args.into_iter().next().ok_or_else(|| ParseError::from_diagnostic(
            ParseErrorKind::Validation { command: KEYWORD_MKDIR.to_string() },
            dsl_diag::mkdir_requires_path(),
            &SpanContext::line_only(0),
        ))?)),
    ],

    Install => [
        name: KEYWORD_INSTALL,
        variant: Install { from: Arg, to: Arg },
        syntax: "INSTALL <source> <dest>",
        summary: "Atomically install a verified binary as executable.",
        description: "Stages the source as a temp file in the dest dir, sets executable mode, then renames into place.",
        args: &[
            ArgSpec { name: "from", arg_type: ArgType::Path, description: "Source file", io: IoDirection::Read, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "to", arg_type: ArgType::Path, description: "Dest file", io: IoDirection::Write, index: 1, required: true, fallback_stream: None },
        ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "install", fence_meta: Some("roots:unified"), code: indoc! {r#"
            # Place a verified binary with executable mode.
            IMPORT [STD]
            WRITE src.bin payload
            INSTALL src.bin dst-bin/tool

            LET $t: STRING = PATH_TYPE("dst-bin/tool")
            ASSERT_EQ $t "file"
        "#} } ],
        lower: |_flags, args| {
            let mut it = args.into_iter();
            let from = it.next().ok_or_else(|| ParseError::from_diagnostic(
                ParseErrorKind::Validation { command: KEYWORD_INSTALL.to_string() },
                dsl_diag::install_requires_source(),
                &SpanContext::line_only(0),
            ))?;
            let to = it.next().ok_or_else(|| ParseError::from_diagnostic(
                ParseErrorKind::Validation { command: KEYWORD_INSTALL.to_string() },
                dsl_diag::install_requires_destination(),
                &SpanContext::line_only(0),
            ))?;
            Ok(StepKind::Install { from, to })
        },
    ],

    SetExecutable => [
        name: KEYWORD_SET_EXECUTABLE,
        variant: SetExecutable { path: Arg },
        syntax: "SET_EXECUTABLE <path>",
        summary: "Mark a file executable.",
        description: "Sets the executable bit on an existing file without moving it. Owner rwx on Unix, bit no-op elsewhere, so the same script runs on every platform; a missing path fails everywhere. `INSTALL` stages, marks, and renames in one atomic step; this command only flips the bit where the file already lives.",
        args: &[ ArgSpec { name: "path", arg_type: ArgType::Path, description: "File to mark executable", io: IoDirection::Write, index: 0, required: true, fallback_stream: None } ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "set-executable", fence_meta: Some("roots:unified"), code: indoc! {r#"
            # Mark a rendered script executable in place.
            IMPORT [STD]
            WRITE tool.sh "echo hi"
            SET_EXECUTABLE tool.sh

            LET $t: STRING = PATH_TYPE("tool.sh")
            ASSERT_EQ $t "file"
        "#} } ],
        lower: |_flags, args| Ok(StepKind::SetExecutable { path: args.into_iter().next().ok_or_else(|| ParseError::from_diagnostic(
            ParseErrorKind::Validation { command: KEYWORD_SET_EXECUTABLE.to_string() },
            dsl_diag::set_executable_requires_path(),
            &SpanContext::line_only(0),
        ))? }),
    ],

    Archive => [
        name: KEYWORD_ARCHIVE,
        variant: Archive { src: Arg, dst: Arg, raw: bool },
        syntax: "ARCHIVE [--raw] <src> <dst>",
        summary: "Pack a file or directory into a tarball.",
        description: indoc! {r#"
            Packs a file or directory into a tarball, gzip-compressed by
            default (`--raw` writes an uncompressed tar instead).

            A lone file packs as a single top-level entry under its
            basename; a directory recurses, preserving empty dirs. Source
            modes ride in the headers on Unix, so system `tar` restores
            them elsewhere. Symlink members pack as links with their
            target text verbatim (never resolved into member bytes);
            a symlink source root itself refuses. Hashing
            stays with `HASH_SHA256`, which reads the finished archive
            like any other file.
        "#},
        args: &[
            ArgSpec { name: "src", arg_type: ArgType::Path, description: "File or directory to pack", io: IoDirection::Read, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "dst", arg_type: ArgType::Path, description: "Archive file to write", io: IoDirection::Write, index: 1, required: true, fallback_stream: None },
        ],
        flags: &[ FlagSpec { name: "raw", long: "--raw", value_type: FlagValueType::Flag, required: false, description: "Write an uncompressed tar instead of gzip" } ],
        default_output: None,
        examples: &[ Example { name: "archive directory", fence_meta: None, code: indoc! {r#"
            # Stage a small tree to pack.
            WRITE bundle/app.txt bundled-payload
            WRITE bundle/nested/deep.txt deep-payload

            # ARCHIVE packs it gzip-compressed by default.
            ARCHIVE bundle bundle.tar.gz

            # UNARCHIVE restores the tree under the destination.
            UNARCHIVE bundle.tar.gz restored

            # The payloads arrive byte-identical.
            LET $body: STRING = READ restored/app.txt
            ASSERT_EQ $body "bundled-payload"

            LET $deep: STRING = READ restored/nested/deep.txt
            ASSERT_EQ $deep "deep-payload"
        "#} }, Example { name: "archive raw", fence_meta: None, code: indoc! {r#"
            # A lone file packs as a single top-level entry.
            WRITE tool.bin tool-payload

            # Raw archives skip gzip and stay readable by any tar.
            ARCHIVE --raw tool.bin tool.tar
            UNARCHIVE tool.tar tool-out

            # The entry lands under its basename.
            LET $body: STRING = READ tool-out/tool.bin
            ASSERT_EQ $body "tool-payload"
        "#} } ],
        lower: |flags, args| {
            let raw = flags.iter().any(|(k, _)| k == "raw");
            let mut it = args.into_iter();
            let src = it.next().ok_or_else(|| ParseError::from_diagnostic(
                ParseErrorKind::Validation { command: KEYWORD_ARCHIVE.to_string() },
                dsl_diag::archive_requires_source(),
                &SpanContext::line_only(0),
            ))?;
            let dst = it.next().ok_or_else(|| ParseError::from_diagnostic(
                ParseErrorKind::Validation { command: KEYWORD_ARCHIVE.to_string() },
                dsl_diag::archive_requires_destination(),
                &SpanContext::line_only(0),
            ))?;
            Ok(StepKind::Archive { src, dst, raw })
        },
    ],

    Unarchive => [
        name: KEYWORD_UNARCHIVE,
        variant: Unarchive { src: Arg, dst: Arg, max_bytes: Option<Arg> },
        syntax: "UNARCHIVE <src> <dst> [--max-bytes <bytes>]",
        summary: "Unpack a tarball into a directory.",
        description: indoc! {r#"
            Unpacks a tarball under the destination directory, creating
            it first. Gzip and raw (`ARCHIVE --raw`) tarballs
            self-identify by magic bytes, so no flag is needed.

            Member bytes meter against a 1 GiB default expansion cap
            across the whole archive: a decompression bomb trips it
            instead of filling the disk, and `--max-bytes` moves the
            ceiling either way (plain integer bytes). The tripped member
            stays truncated on disk while the step fails loudly.

            Symlink members materialize with their target text
            verbatim when the target is relative and resolves
            inside the destination; absolute or escaping targets
            refuse naming the entry, as do special members.
            Hardlink members link to the already-extracted target
            file inside the destination. Absolute or escaping
            paths fail closed before any byte
            lands: the member sanitizer plus the destination join check
            form two independent walls. Unix modes recorded in the
            headers restore on unpack; other platforms land default
            modes (confer executability with `INSTALL` there).
        "#},
        args: &[
            ArgSpec { name: "src", arg_type: ArgType::Path, description: "Archive file to unpack", io: IoDirection::Read, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "dst", arg_type: ArgType::Path, description: "Directory to unpack under", io: IoDirection::Write, index: 1, required: true, fallback_stream: None },
        ],
        flags: &[ FlagSpec { name: "max_bytes", long: "--max-bytes", value_type: FlagValueType::String, required: false, description: "Cap total unpacked member bytes: bare digits are bytes (`1_000_000` grouping allowed), suffixes B/KB/MB/GB/TB (decimal) and KIB/MIB/GIB/TIB (binary), any case, one optional space before the unit (defaults to 1 GiB)" } ],
        default_output: None,
        examples: &[ Example { name: "unarchive", fence_meta: None, code: indoc! {r#"
            # Pack a note, then restore it under a fresh destination.
            WRITE pack/note.txt packed-note
            ARCHIVE pack pack.tar.gz
            UNARCHIVE pack.tar.gz unpacked

            LET $body: STRING = READ unpacked/note.txt
            ASSERT_EQ $body "packed-note"
        "#}         }, Example { name: "unarchive with a lower cap", fence_meta: None, code: indoc! {r#"
            # Small payloads clear even a tight ceiling.
            WRITE pack/note.txt packed-note
            ARCHIVE pack pack.tar.gz
            UNARCHIVE pack.tar.gz capped --max-bytes 100KB

            LET $body: STRING = READ capped/note.txt
            ASSERT_EQ $body "packed-note"
        "#} } ],
        lower: |flags, args| {
            let mut it = args.into_iter();
            let src = it.next().ok_or_else(|| ParseError::from_diagnostic(
                ParseErrorKind::Validation { command: KEYWORD_UNARCHIVE.to_string() },
                dsl_diag::unarchive_requires_archive(),
                &SpanContext::line_only(0),
            ))?;
            let dst = it.next().ok_or_else(|| ParseError::from_diagnostic(
                ParseErrorKind::Validation { command: KEYWORD_UNARCHIVE.to_string() },
                dsl_diag::unarchive_requires_destination(),
                &SpanContext::line_only(0),
            ))?;
            let max_bytes = flags
                .into_iter()
                .find_map(|(k, v)| (k == "max_bytes").then_some(v));
            // Static literals fail fast at parse; templates and
            // variables defer to the runtime resolver, which enforces
            // the same shape on the resolved value.
            if let Some(Arg::String(text, _)) = max_bytes.as_ref()
                && !text.contains("{{")
                && let Err(e) = crate::command::parse_byte_count(text)
            {
                return Err(ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: "UNARCHIVE".to_string(),
                    },
                    dsl_diag::unarchive_bad_max_bytes(e),
                    &SpanContext::line_only(0),
                ));
            }
            Ok(StepKind::Unarchive { src, dst, max_bytes })
        },
    ],

    Ls => [
        name: KEYWORD_LS,
        variant: Ls(Option<Arg>),
        syntax: "LS [<path>]",
        summary: "List directory.",
        description: "Lists entries.",
        args: &[ ArgSpec { name: "path", arg_type: ArgType::Path, description: "Dir", io: IoDirection::Read, index: 0, required: false, fallback_stream: None } ],
        flags: &[],
        default_output: Some(Stream::Stdout),
        examples: &[ Example { name: "ls", fence_meta: None, code: indoc! {r#"
            MKDIR inventory
            WRITE inventory/a.txt a
            LS inventory
            ASSERT_CONTAINS stdout "a.txt"
        "#} } ],
        lower: |_flags, args| Ok(StepKind::Ls(args.into_iter().next())),
    ],

    Read => [
        name: KEYWORD_READ,
        variant: Read(Option<Arg>),
        syntax: "READ [<path>]",
        summary: "Read file to stdout.",
        description: "Outputs file contents.",
        args: &[ ArgSpec { name: "path", arg_type: ArgType::Path, description: "File", io: IoDirection::Read, index: 0, required: false, fallback_stream: None } ],
        flags: &[],
        default_output: Some(Stream::Stdout),
        examples: &[ Example { name: "read", fence_meta: None, code: indoc! {r#"
            WRITE note.txt "hello"
            READ note.txt

            LET $body: STRING = READ note.txt
            ASSERT_EQ $body "hello"
        "#} } ],
        lower: |_flags, args| Ok(StepKind::Read(args.into_iter().next())),
    ],

    ReadLine => [
        name: KEYWORD_READ_LINE,
        variant: ReadLine { var: String },
        syntax: "READ_LINE $var",
        summary: "Read one line from stdin into a variable.",
        description: indoc! {r#"
            Reads bytes until newline without waiting for EOF, leaving the pipe open.

            Trailing newline is stripped (shell-read parity). On premature EOF
            assigns accumulated bytes and returns.
        "#},
        args: &[ ArgSpec { name: "var", arg_type: ArgType::String, description: "Target variable (`$name`); the line binds as `STRING`", io: IoDirection::Write, index: 0, required: true, fallback_stream: None } ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "read line", fence_meta: None, code: indoc! {r#"
            # The trailing newline is stripped: the variable holds exactly `first`.
            LET $lines: PIPE
            WITH_IO [stdout=$lines] ECHO "first"
            WITH_IO [stdin=$lines] READ_LINE $reply
            ASSERT_EQ $reply "first"
        "#} } ],
        lower: |_flags, args| {
            let arg = args.into_iter().next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_READ_LINE.to_string(),
                    },
                    dsl_diag::read_line_requires_variable(),
                    &SpanContext::line_only(0),
                )
            })?;
            let var = lower_var_operand(
                arg,
                KEYWORD_READ_LINE,
                dsl_diag::read_line_requires_variable,
                dsl_diag::read_line_requires_sigil,
            )?;
            Ok(StepKind::ReadLine { var })
        },
    ],

    Prompt => [
        name: KEYWORD_PROMPT,
        variant: Prompt { var: String, message: Arg, default: Option<Arg> },
        syntax: "PROMPT $var <message> [<default>]",
        summary: "Prompt on the terminal into a variable.",
        description: indoc! {r#"
            Prints `{message} [{default}]: ` (or `{message}: ` with no
            default) to stderr and reads one line from the terminal.

            Empty input yields the default when one is given, else an
            empty string. EOF aborts loudly. Non-TTY stdin never reads:
            a default binds with a stderr note, while no default bails.
        "#},
        args: &[
            ArgSpec { name: "var", arg_type: ArgType::String, description: "Target variable (`$name`); the answer binds as `STRING`", io: IoDirection::Write, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "message", arg_type: ArgType::String, description: "Prompt message", io: IoDirection::Read, index: 1, required: true, fallback_stream: None },
            ArgSpec { name: "default", arg_type: ArgType::String, description: "Default on empty input", io: IoDirection::Read, index: 2, required: false, fallback_stream: None },
        ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "prompt needs a terminal", fence_meta: Some("expect_error:\"non-TTY\""), code: indoc! {r#"
            # A redirected stdin can never answer: without a default the
            # prompt fails instead of hanging or reading piped stdin.
            LET $p: PIPE
            WITH_IO [stdin=$p] PROMPT $dir "Install destination?"
        "#} } ],
        lower: |_flags, args| {
            let mut it = args.into_iter();
            let var_arg = it.next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_PROMPT.to_string(),
                    },
                    dsl_diag::prompt_requires_variable(),
                    &SpanContext::line_only(0),
                )
            })?;
            let var = lower_var_operand(
                var_arg,
                KEYWORD_PROMPT,
                dsl_diag::prompt_requires_variable,
                dsl_diag::prompt_requires_sigil,
            )?;
            let message = it.next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_PROMPT.to_string(),
                    },
                    dsl_diag::prompt_requires_message(),
                    &SpanContext::line_only(0),
                )
            })?;
            let default = it.next();
            Ok(StepKind::Prompt { var, message, default })
        },
    ],

    Write => [
        name: KEYWORD_WRITE,
        variant: Write { path: Arg, contents: Option<Arg> },
        syntax: "WRITE <path> [<contents>]",
        summary: "Write to file.",
        description: "Writes contents. Bytes land exactly as given: no line-ending translation happens on any platform (LF stays LF, even on Windows), so the same script produces identical files everywhere.",
        args: &[
            ArgSpec { name: "path", arg_type: ArgType::Path, description: "File", io: IoDirection::Write, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "contents", arg_type: ArgType::Rest(&ArgType::String), description: "Content", io: IoDirection::Write, index: 1, required: false, fallback_stream: Some(Stream::Stdin) },
        ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "write", fence_meta: None, code: indoc! {r#"
            WRITE output.txt hello-world
            LET $body: STRING = READ output.txt
            ASSERT_EQ $body "hello-world"
        "#} } ],
        lower: |_flags, args| {
            let mut it = args.into_iter();
            let path = it.next().ok_or_else(|| ParseError::from_diagnostic(
                ParseErrorKind::Validation { command: KEYWORD_WRITE.to_string() },
                dsl_diag::write_requires_path(),
                &SpanContext::line_only(0),
            ))?;
            let remaining: Vec<Arg> = it.collect();
            let contents = if remaining.is_empty() { None } else { Some(join_value(remaining, KEYWORD_WRITE)?) };
            Ok(StepKind::Write { path, contents })
        },
    ],

    Append => [
        name: KEYWORD_APPEND,
        variant: Append { path: Arg, contents: Option<Arg> },
        syntax: "APPEND <path> [<contents>]",
        summary: "Append to file.",
        description: "Appends contents with no separator and no line ending: bytes concatenate exactly, so `APPEND` never terminates the line (use `APPEND_LINE` for that). Bytes land exactly as given: no line-ending translation happens on any platform (LF stays LF, even on Windows), so the same script produces identical files everywhere.",
        args: &[
            ArgSpec { name: "path", arg_type: ArgType::Path, description: "File", io: IoDirection::Write, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "contents", arg_type: ArgType::Rest(&ArgType::String), description: "Content", io: IoDirection::Write, index: 1, required: false, fallback_stream: Some(Stream::Stdin) },
        ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "append", fence_meta: None, code: indoc! {r#"
            WRITE log.txt line1
            APPEND log.txt line2

            # No separator or newline is added: the bytes concatenate
            # exactly, so this asserts the unterminated form.
            LET $all: STRING = READ log.txt
            ASSERT_EQ $all "line1line2"
        "#} } ],
        lower: |_flags, args| {
            let mut it = args.into_iter();
            let path = it.next().ok_or_else(|| ParseError::from_diagnostic(
                ParseErrorKind::Validation { command: KEYWORD_APPEND.to_string() },
                dsl_diag::append_requires_path(),
                &SpanContext::line_only(0),
            ))?;
            let remaining: Vec<Arg> = it.collect();
            let contents = if remaining.is_empty() { None } else { Some(join_value(remaining, KEYWORD_APPEND)?) };
            Ok(StepKind::Append { path, contents })
        },
    ],

    AppendLine => [
        name: KEYWORD_APPEND_LINE,
        variant: AppendLine { path: Arg, contents: Arg },
        syntax: "APPEND_LINE <path> <contents>",
        summary: "Append one line to a file.",
        description: "Appends contents plus exactly one trailing LF newline (`\\n`, never the platform newline), so callers never spell the terminator by hand and output bytes stay identical on every OS. Contents are required: unlike APPEND there is no stdin form, a line is a complete value, not a stream.",
        args: &[
            ArgSpec { name: "path", arg_type: ArgType::Path, description: "File", io: IoDirection::Write, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "contents", arg_type: ArgType::Rest(&ArgType::String), description: "Line content (the newline is added)", io: IoDirection::Write, index: 1, required: true, fallback_stream: None },
        ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "append-line", fence_meta: None, code: indoc! {r#"
            WRITE log.txt line1
            APPEND_LINE log.txt line2
            APPEND_LINE log.txt line3

            # Each APPEND_LINE terminates its own write.
            LET $all: STRING = READ log.txt
            ASSERT_EQ $all "line1line2\nline3\n"
        "#} } ],
        lower: |_flags, args| {
            let mut it = args.into_iter();
            let path = it.next().ok_or_else(|| ParseError::from_diagnostic(
                ParseErrorKind::Validation { command: KEYWORD_APPEND_LINE.to_string() },
                dsl_diag::append_line_requires_path(),
                &SpanContext::line_only(0),
            ))?;
            let remaining: Vec<Arg> = it.collect();
            let contents = join_value(remaining, KEYWORD_APPEND_LINE)?;
            Ok(StepKind::AppendLine { path, contents })
        },
    ],

    Remove => [
        name: KEYWORD_REMOVE,
        variant: Remove { path: Arg, recursive: bool },
        syntax: "REMOVE [--recursive] <path>",
        summary: "Remove a file, symlink, or directory.",
        description: "Removes a file, symlink (the link itself), or empty dir. With --recursive removes a directory tree.",
        args: &[ ArgSpec { name: "path", arg_type: ArgType::Path, description: "Path to remove", io: IoDirection::Write, index: 0, required: true, fallback_stream: None } ],
        flags: &[ FlagSpec { name: "recursive", long: "--recursive", value_type: FlagValueType::Flag, required: false, description: "Remove a directory tree" } ],
        default_output: None,
        examples: &[ Example { name: "remove", fence_meta: None, code: indoc! {r#"
            # WRITE then REMOVE leaves nothing behind.
            IMPORT [STD]
            WRITE scratch.txt content

            # Assert original file is written
            LET $o: STRING = PATH_TYPE("scratch.txt")
            ASSERT_EQ $o "file"

            REMOVE scratch.txt

            # Assert file has been removed
            LET $t: STRING = PATH_TYPE("scratch.txt")
            ASSERT_EQ $t "absent"
        "#} } ],
        lower: |flags, args| {
            let recursive = flags.iter().any(|(k, _)| k == "recursive");
            let path = args.into_iter().next().ok_or_else(|| ParseError::from_diagnostic(
                ParseErrorKind::Validation { command: KEYWORD_REMOVE.to_string() },
                dsl_diag::remove_requires_path(),
                &SpanContext::line_only(0),
            ))?;
            Ok(StepKind::Remove { path, recursive })
        },
    ],

    Expand => [
        name: KEYWORD_EXPAND,
        variant: Expand { path: Option<Arg>, overrides: Vec<(String, Arg)> },
        syntax: "EXPAND [<path>] [<KEY=val> ...]",
        summary: "Expand a template file (or stdin) to stdout.",
        description: indoc! {r#"
            A template is any text file — or piped stdin when no path is given —
            containing `{{ ... }}` placeholders. EXPAND replaces each placeholder
            and prints the result to stdout.

            Placeholders: `{{ NAME }}` reads a `KEY=val` override passed on this
            command; `{{ env:NAME }}` reads an override, falling back to the
            environment; `{{ $var }}` reads a script variable (dotted paths allowed).
            A missing key is an error, never a silent empty.

            Calls: `{{ MODULE::FUNC(args) }}` invokes a pure registry function
            with `$var.path` references and `STRING`, `INT`, `FLOAT`, and `BOOL`
            literals as arguments. A bare `{{ NAME(args) }}` resolves exactly
            like a statement-position call: `IMPORT [MODULE]` brings the names
            into scope, unimported names fail naming the fix, ambiguity fails
            closed. Arguments check against the registered
            signature, so wrong arity or mistyped values fail at the call;
            unknown names fail listing the known functions. Only pure
            functions resolve here: stateful, script-defined, and pipe-backed
            entries fail naming themselves, since placeholder evaluation
            carries no step context. The same calls resolve in ordinary
            strings, so both paths agree.

            Substitution runs in a single pass. `EXPAND` is not recursive and does not
            expand nested placeholders: a value that itself contains `{{ ... }}` is
            inserted verbatim and never expanded again.

            A bare `$var` argument is a template path; `KEY=val` arguments are
            overrides whose values follow the unified string-value rules (same as
            `ENV`: quotes keep exact bytes, a lone `$var` evaluates,
            `{{ ... }}` interpolates).

            NOTE: `WRITE` interpolates `{{ ... }}` while writing, so escape it
            (`\{{ ... }}`) when writing a template file for a later `EXPAND`.

            With no path, the template arrives on stdin through a pipe. When piping
            from a shell, single-quote the template (`echo '{{ $x }}'`): double
            quotes let the shell swallow `$x`, so oxdock receives an empty `{{ }}`
            placeholder and errors.
        "#},
        args: &[
            ArgSpec { name: "path", arg_type: ArgType::Path, description: "Template file to expand; omit to expand stdin", io: IoDirection::Read, index: 0, required: false, fallback_stream: None },
            ArgSpec { name: "overrides", arg_type: ArgType::Rest(&ArgType::String), description: "Template overrides shadowing that key (unified string values)", io: IoDirection::Read, index: 1, required: false, fallback_stream: None },
        ],
        flags: &[],
        default_output: Some(Stream::Stdout),
        examples: &[
            Example { name: "expand", fence_meta: None, code: indoc! {r#"
                # Placeholders read overrides first, then the environment.
                ENV NAME="Alice"
                WRITE template.md "Hello {{ env:NAME }}!"
                EXPAND template.md

                ASSERT_CONTAINS stdout "Hello Alice!"
            "#} },
            Example { name: "override with spaces", fence_meta: None, code: indoc! {r#"
                # WRITE would interpolate {{ }} right away, so escape it.
                # The file must literally contain {{ env:NAME }} for EXPAND.
                WRITE template.md "Hello \{{ env:NAME }}!"
                EXPAND template.md NAME="Alice Smith"

                ASSERT_CONTAINS stdout "Hello Alice Smith!"
            "#} },
            Example { name: "variable override", fence_meta: None, code: indoc! {r#"
                # Same escaping: keep the placeholder literal until EXPAND.
                # A lone $who evaluates, like ECHO $who.
                LET $who: STRING = "Bob"
                WRITE template.md "Hi \{{ env:WHO }}!"
                EXPAND template.md WHO=$who

                ASSERT_CONTAINS stdout "Hi Bob!"
            "#} },
            Example { name: "override forms agree", fence_meta: None, code: indoc! {r#"
                # A bare variable and a template-with-tail expand identically.
                LET $x: STRING = "Ada"
                WRITE template.md "Hi \{{ env:NAME }} and \{{ env:NAME2 }}!"
                EXPAND template.md NAME=$x NAME2="{{ $x }} concatenated"

                ASSERT_CONTAINS stdout "Hi Ada and Ada concatenated!"
            "#} },
            Example { name: "expand stdin", fence_meta: None, code: indoc! {r#"
                # No path: the template arrives on stdin through a pipe.
                LET $tpl: PIPE
                WITH_IO [stdout=$tpl] ECHO "Hello \{{ env:NAME }}!"
                WITH_IO [stdin=$tpl] EXPAND NAME=Alice

                ASSERT_CONTAINS stdout "Hello Alice!"
            "#} },
            Example { name: "override does not leak", fence_meta: None, code: indoc! {r#"
                # KEY=val overrides shadow env for that EXPAND only.
                # They never update the environment itself.
                ENV NAME="Alice"
                WRITE template.md "Hi \{{ env:NAME }}!"

                EXPAND template.md NAME="Bob"
                ASSERT_CONTAINS stdout "Hi Bob!"

                EXPAND template.md
                ASSERT_CONTAINS stdout "Hi Alice!"
            "#} },
            Example { name: "function call", fence_meta: None, code: indoc! {r#"
                # Pure registry functions run inside placeholders.
                # WRITE would interpolate {{ }} right away, so escape it.
                IMPORT [STD]
                WRITE template.md "Count: \{{ STD::TEXT_COUNT(\"one two two three\", \"two\") }}!"

                EXPAND template.md
                ASSERT_CONTAINS stdout "Count: 2!"
            "#} },
            Example { name: "bare override", fence_meta: None, code: indoc! {r#"
                # A bare name reads a KEY=val override with no prefix.
                WRITE template.md "Hi \{{ NAME }}!"

                EXPAND template.md NAME=Ada
                ASSERT_CONTAINS stdout "Hi Ada!"
            "#} },
            Example { name: "variable placeholder", fence_meta: None, code: indoc! {r#"
                # `{{ $var }}` placeholders read script variables, dotted
                # paths included. Escape at WRITE so EXPAND sees it.
                LET $u: MAP<name: STRING> = {name: "Bo"}
                WRITE template.md "Hi \{{ $u.name }}!"

                EXPAND template.md
                ASSERT_CONTAINS stdout "Hi Bo!"
            "#} },
            Example { name: "missing key fails", fence_meta: Some("expect_error:\"missing required step override argument\""), code: indoc! {r#"
                # A missing key is an error, never a silent empty.
                WRITE template.md "Hi \{{ NAME }}!"

                EXPAND template.md
            "#} },
        ],
        lower: |_flags, args| {
            let mut path = None;
            let mut overrides = Vec::new();
            for arg in args {
                let text = arg.as_str();
                if let Some((key, value)) = split_assignment(text).map_err(|e| {
                    ParseError::from_diagnostic(
                        ParseErrorKind::Validation {
                            command: KEYWORD_EXPAND.to_string(),
                        },
                        dsl_diag::expand_assignment_error(e),
                        &SpanContext::line_only(0),
                    )
                })? {
                    // Preserve the literal flag when the joined token
                    // is one literal (`--k='0'` stays literal, like
                    // the token pathway's `build_value_arg`);
                    // composites (`"a"_"b"`) stay unquoted on both.
                    let quoted = text
                        .split_once('=')
                        .is_some_and(|(_, raw)| is_single_quoted_raw(raw));
                    let value = match value {
                        Arg::String(s, false) if quoted => Arg::String(s, true),
                        other => other,
                    };
                    overrides.push((key, value));
                } else if path.is_none() { path = Some(arg); }
                else {
                    return Err(ParseError::from_diagnostic(
                        ParseErrorKind::Validation {
                            command: KEYWORD_EXPAND.to_string(),
                        },
                        dsl_diag::expand_extra_path(),
                        &SpanContext::line_only(0),
                    ));
                }
            }
            Ok(StepKind::Expand { path, overrides })
        },
    ],

    AssertEq => [
        name: KEYWORD_ASSERT_EQ,
        variant: AssertEq { hash: Option<String>, actual: AssertTarget, expected: Option<Arg> },
        syntax: Command::AssertEq.syntax(),
        summary: "Assert strict equality.",
        description: indoc! {r#"
            Compares two evaluated values with typed equality (no coercion:
            `INT(42)` never equals `STRING("42")`), aborting the pipeline
            with a step-numbered error showing expected vs actual otherwise.
            The mismatch error prints both values to stderr, so never
            assert against a live secret: a failure would write it into
            the log.

            Both sides are values: `$var`, literals, templates, and calls
            evaluate in memory and never touch disk. Read files explicitly
            first (`LET $text: STRING = READ "out.txt"`, then
            `ASSERT_EQ $text ...`).
            Bare `stdout` / `stderr` observe stream buffers; a `$var`
            holding a `PIPE` observes its backend bytes. `--hash` compares
            the SHA-256 of a string, pipe, or captured-stdout actual
            instead of the raw bytes (`stderr` is unsupported).
        "#},
        args: &[
            ArgSpec { name: "actual", arg_type: ArgType::Any, description: "Value, stdout, stderr, or a $var holding a `PIPE`", io: IoDirection::Read, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "expected", arg_type: ArgType::Rest(&ArgType::Any), description: "Expected (required unless --hash)", io: IoDirection::Read, index: 1, required: false, fallback_stream: None },
        ],
        flags: &[ FlagSpec { name: "hash", long: "--hash", value_type: FlagValueType::String, required: false, description: "SHA-256" } ],
        default_output: None,
        examples: &[ Example { name: "assert eq", fence_meta: None, code: indoc! {r#"
            LET $status: INT = 200
            ASSERT_EQ $status 200
        "#} },
        Example { name: "assert eq file", fence_meta: None, code: indoc! {r#"
            WRITE payload.bin stable-content
            LET $body: STRING = READ payload.bin
            ASSERT_EQ $body "stable-content"
        "#} },
        Example { name: "assert eq hash", fence_meta: None, code: indoc! {r#"
            # --hash compares the SHA-256 digest instead of raw bytes.
            WRITE payload.bin stable-content
            LET $body: STRING = READ payload.bin
            ASSERT_EQ --hash 08135c1b6349b0e4f894c36221952f0de00e6b4d82f80895abf359755e77103c $body
        "#} } ],
        lower: |flags, args| {
            let (hash, actual, expected) = lower_equality_args(Command::AssertEq.as_str(), flags, args)?;
            Ok(StepKind::AssertEq { hash, actual, expected })
        },
    ],

    AssertNe => [
        name: KEYWORD_ASSERT_NE,
        variant: AssertNe { hash: Option<String>, actual: AssertTarget, expected: Option<Arg> },
        syntax: Command::AssertNe.syntax(),
        summary: "Assert strict inequality.",
        description: indoc! {r#"
            Compares two evaluated values with typed inequality (no coercion:
            `INT(42)` never equals `STRING("42")`), aborting the pipeline
            with a step-numbered error showing expected vs actual when they
            are equal; differing values pass silently. The match error
            prints both values to stderr, so never assert against a live
            secret: a failure would write it into the log.

            Both sides are values: `$var`, literals, templates, and calls
            evaluate in memory and never touch disk. Read files explicitly
            first (`LET $text: STRING = READ "out.txt"`, then
            `ASSERT_NE $text ...`).
            Bare `stdout` / `stderr` observe stream buffers; a `$var`
            holding a `PIPE` observes its backend bytes. `--hash` compares
            the SHA-256 of a string, pipe, or captured-stdout actual
            instead of the raw bytes (`stderr` is unsupported); the digest
            must differ from the given hash.
        "#},
        args: &[
            ArgSpec { name: "actual", arg_type: ArgType::Any, description: "Value, stdout, stderr, or a $var holding a `PIPE`", io: IoDirection::Read, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "expected", arg_type: ArgType::Rest(&ArgType::Any), description: "Value the actual must differ from (required unless --hash)", io: IoDirection::Read, index: 1, required: false, fallback_stream: None },
        ],
        flags: &[ FlagSpec { name: "hash", long: "--hash", value_type: FlagValueType::String, required: false, description: "SHA-256" } ],
        default_output: None,
        examples: &[ Example { name: "assert ne", fence_meta: None, code: indoc! {r#"
            LET $status: INT = 200
            ASSERT_NE $status 404
        "#} },
        Example { name: "assert ne file", fence_meta: None, code: indoc! {r#"
            WRITE payload.bin stable-content
            LET $body: STRING = READ payload.bin
            ASSERT_NE $body "other-content"
        "#} },
        Example { name: "assert ne hash", fence_meta: None, code: indoc! {r#"
            # --hash compares the SHA-256 digest instead of raw bytes.
            WRITE payload.bin stable-content
            LET $body: STRING = READ payload.bin
            ASSERT_NE --hash 0000000000000000000000000000000000000000000000000000000000000000 $body
        "#} } ],
        lower: |flags, args| {
            let (hash, actual, expected) = lower_equality_args(Command::AssertNe.as_str(), flags, args)?;
            Ok(StepKind::AssertNe { hash, actual, expected })
        },
    ],

    AssertContains => [
        name: KEYWORD_ASSERT_CONTAINS,
        variant: AssertContains { haystack: AssertTarget, needle: Arg },
        syntax: Command::AssertContains.syntax(),
        summary: "Assert containment.",
        description: indoc! {r#"
            Checks containment and aborts the pipeline with a step-numbered
            error otherwise: substring for strings, element match for lists,
            key presence for maps, substring over stream and pipe buffers.

            Like `ASSERT_EQ`, both sides are values read without implicit
            I/O; read files explicitly first
            (`LET $text: STRING = READ "cfg.txt"`).
            Bare `stdout` / `stderr` observe stream buffers; a `$var`
            holding a `PIPE` observes its backend bytes.
        "#},
        args: &[
            ArgSpec { name: "haystack", arg_type: ArgType::Any, description: "Value, stdout, stderr, or a $var holding a `PIPE`", io: IoDirection::Read, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "needle", arg_type: ArgType::Rest(&ArgType::Any), description: "Substring, element, or key", io: IoDirection::Read, index: 1, required: true, fallback_stream: None },
        ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "assert contains", fence_meta: None, code: indoc! {r#"
            ECHO build-complete
            ASSERT_CONTAINS stdout "build-complete"
        "#} } ],
        lower: |flags, args| {
            let _ = flags;
            let mut it = args.into_iter();
            let haystack = lower_assert_target(it.next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: Command::AssertContains.as_str().to_string(),
                    },
                    dsl_diag::assert_contains_requires_value(),
                    &SpanContext::line_only(0),
                )
            })?)?;
            let remaining: Vec<Arg> = it
                .map(lower_assert_operand)
                .collect::<Vec<Arg>>();
            if remaining.is_empty() {
                return Err(ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: Command::AssertContains.as_str().to_string(),
                    },
                    dsl_diag::assert_contains_requires_needle(),
                    &SpanContext::line_only(0),
                ));
            }
            let needle = join_value(remaining, Command::AssertContains.as_str())?;
            Ok(StepKind::AssertContains { haystack, needle })
        },
    ],

    Exit => [
        name: KEYWORD_EXIT,
        variant: Exit(Arg),
        syntax: "EXIT <code>",
        summary: "Exit pipeline.",
        description: indoc! {r#"
            Stops the pipeline immediately with an `EXIT requested with code <code>`
            error; steps after it never run, at any nesting depth.

            Enclosing blocks still unwind their LET/ENV/WORKDIR/WORKSPACE state,
            anonymous background tasks are killed synchronously, and files written
            before the EXIT persist.

            The code reaches the OS: the CLI exits with `<code>` clamped to
            0..=255, and a guest EXIT relays through `REMOTE` the same way.
        "#},
        args: &[ ArgSpec { name: "code", arg_type: ArgType::Int, description: "Code", io: IoDirection::Write, index: 0, required: true, fallback_stream: None } ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "exit", fence_meta: Some("expect_error:\"EXIT requested with code 0\""), code: indoc! {r#"EXIT 0"#} } ],
        lower: |_flags, args| {
            // Static literals were already Int-checked by the central
            // validator; dynamics resolve (and validate) at runtime.
            let code = args.into_iter().next().ok_or_else(|| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_EXIT.to_string(),
                    },
                    dsl_diag::exit_requires_code(),
                    &SpanContext::line_only(0),
                )
            })?;
            Ok(StepKind::Exit(code))
        },
    ],

    Sleep => [
        name: KEYWORD_SLEEP,
        variant: Sleep { duration: Arg },
        syntax: "SLEEP <duration>",
        summary: "Pause execution for a duration.",
        description: indoc! {r#"
            Parks the step for the duration (e.g. 500ms, 10s, 2m).

            Cooperative: checks for cancellation so an enclosing TIMEOUT or task
            teardown interrupts the sleep. Cross-platform alternative to shell sleep
            for testing time boundaries.
        "#},
        args: &[ ArgSpec { name: "duration", arg_type: ArgType::Duration, description: "How long to sleep", io: IoDirection::Write, index: 0, required: true, fallback_stream: None } ],
        flags: &[],
        default_output: None,
        examples: &[
            Example { name: "sleep", fence_meta: None, code: indoc! {r#"SLEEP 100ms"#} },
            Example {
                name: "sleep variable duration",
                fence_meta: None,
                code: indoc! {r#"
                # Durations resolve at runtime, so variables work too:
                # quoted or bare, both bind the same string.
                LET $pause: STRING = "100ms"
                SLEEP $pause

                LET $bare: STRING = 100ms
                SLEEP $bare
            "#},
            },
        ],
        lower: |_flags, args| {
            let mut it = args.into_iter();
            let raw = it
                .next()
                .ok_or_else(|| ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_SLEEP.to_string(),
                    },
                    dsl_diag::sleep_requires_duration(),
                    &SpanContext::line_only(0),
                ))?;
            if it.next().is_some() {
                return Err(ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_SLEEP.to_string(),
                    },
                    dsl_diag::sleep_takes_one(),
                    &SpanContext::line_only(0),
                ));
            }
            // Static literals were Duration-checked by the central
            // validator; dynamics ($var, templates) resolve at runtime.
            Ok(StepKind::Sleep { duration: raw })
        },
    ],

    ListAppend => [
        name: KEYWORD_LIST_APPEND,
        variant: ListAppend { list: String, item: Arg },
        syntax: "LIST_APPEND $list <item>",
        summary: "Append an item to a `LIST` variable in place.",
        description: indoc! {r#"
            Appends the item to the `LIST` variable in place.

            When the binding holds the only reference the push runs in
            amortized constant time. Aliased buffers detach first, so
            other holders keep their contents.
        "#},
        args: &[
            ArgSpec { name: "list", arg_type: ArgType::List, description: "Target `LIST` variable (`$name`)", io: IoDirection::Write, index: 0, required: true, fallback_stream: None },
            ArgSpec { name: "item", arg_type: ArgType::Any, description: "Item to append (any value)", io: IoDirection::Write, index: 1, required: true, fallback_stream: None },
        ],
        flags: &[],
        default_output: None,
        examples: &[ Example { name: "list append", fence_meta: None, code: indoc! {r#"
            # Appends accumulate in order.
            LET $items: LIST<STRING> = []
            LIST_APPEND $items "first"
            LIST_APPEND $items "second"

            LET $want: LIST<STRING> = ["first", "second"]
            ASSERT_EQ $items $want
        "#} } ],
        lower: |_flags, args| {
            let mut it = args.into_iter();
            let raw_list = it
                .next()
                .ok_or_else(|| ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_LIST_APPEND.to_string(),
                    },
                    dsl_diag::list_append_requires_list(),
                    &SpanContext::line_only(0),
                ))?;
            let list = match raw_list {
                Arg::Expr(Expr::Var { name, .. }) => name,
                Arg::String(s, _) => strip_sigil(s.as_str()).to_string(),
                other => {
                    let got = other.render();
                    return Err(ParseError::from_diagnostic(
                        ParseErrorKind::Validation {
                            command: KEYWORD_LIST_APPEND.to_string(),
                        },
                        dsl_diag::list_append_requires_sigil(&got),
                        &SpanContext::line_only(0),
                    ));
                }
            };
            if list.is_empty() {
                return Err(ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_LIST_APPEND.to_string(),
                    },
                    dsl_diag::list_append_requires_list(),
                    &SpanContext::line_only(0),
                ));
            }
            let item = it
                .next()
                .ok_or_else(|| ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_LIST_APPEND.to_string(),
                    },
                    dsl_diag::list_append_requires_item(),
                    &SpanContext::line_only(0),
                ))?;
            if it.next().is_some() {
                return Err(ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_LIST_APPEND.to_string(),
                    },
                    dsl_diag::list_append_takes_two(),
                    &SpanContext::line_only(0),
                ));
            }
            Ok(StepKind::ListAppend { list, item })
        },
    ],
}

// ── Structural metadata ──────────────────────────────────────────────────
// Single source of truth for structural-statement documentation (TIMEOUT,
// ASYNC, AWAIT, WITH_IO, IF, FOR, ...). These constructs are parsed by PEG
// rules rather than `declare_commands!`, so their reference docs live here
// instead of `crates/docs-gen/src/command_ref.rs` : adding a structural
// StepKind without registering it here fails `structural_metadata_covers_all_structural_kinds`
// below, and oxdock-render renders these entries dynamically (no hardcoded copy).
pub fn all_structural_metadata() -> Vec<CommandMeta> {
    vec![
        CommandMeta {
            in_index: true,
            name: KEYWORD_WITH_IO,
            syntax: "WITH_IO [<stream>[=$var], ...] <command> | WITH_IO [bindings] { <commands> } | WITH_IO [tty[, stdin=$p][, rows=<int>][, cols=<int>]] RUN ...",
            summary: "Reroute standard streams.",
            description: indoc! {r#"
                Reroutes the standard streams of the next command or, in block form,
                of every enclosed command.

                Bindings map streams (`stdin`, `stdout`, `stderr`) to a `PIPE`-typed
                variable (`stdout=$p`, `stdin=$p`), resolved from the variable
                when the step runs. Both stdout and stderr pipes capture output
                the same way. Declare the handle first with `LET $p: PIPE`.

                A `RUN` step can opt into a pseudo-terminal with the bare `tty`
                flag instead of a new command: `WITH_IO [tty] RUN [...]`
                spawns the child under a pty sized from the host terminal
                when it names none (24x80 fallback off-terminal;
                `rows = <int>` / `cols = <int>` override each side).
                Unnamed sides track the host window while the step runs
                (signal-driven on Unix, polled where no window signal
                exists); explicit sides stay pinned.

                The master carries the child's interleaved stdout and stderr
                as one stream, so it routes exclusively to `stdout` (step
                capture or a `stdout = $p` pipe): `stderr` bindings alongside
                `tty` are rejected, and `tty` outside a `RUN` step is
                rejected. Pty-backed descriptors never promote to OS
                kernel pipes, even inside `ASYNC` single-`RUN` bodies.

                `stdin = $p` feeds the master; bare `[tty]`
                with a real terminal stdin feeds host keys the same
                way (raw, transparent) and stays closed headless. Host
                interrupt keys reach the child instead of cancelling the
                step, so bind a step `TIMEOUT` for a guaranteed exit.

                Expect pty translation in assertions:
                newlines arrive as carriage return plus newline, and prompts
                echo input. On Windows, lone line feeds in fed input expand
                to carriage-return line feeds for console submission, so
                portable scripts need no per-platform line endings.

                An input pipe that EOFs contributes a
                terminal-echoed end-of-transmission marker on some
                platforms: prefer `ASSERT_CONTAINS` over byte-exact
                assertions on fed sessions.

                Pipes hold bytes in memory and spill to a temp file above 8 MiB, so a
                producer can finish before the consumer starts.

                If WITH_IO wraps an ASYNC block whose body is a single RUN, guarded or
                not, the pipe is a zero copy OS kernel pipe instead: pair it with a
                consumer that runs while the producer is alive, since output past the
                64 KiB kernel buffer stalls until drained. That promotion never crosses
                a function boundary: pipes created, bound, or passed by variable inside FUNC
                bodies are always script pipes, even when the surrounding task would
                otherwise promote.

                A second producer or consumer on a live handle is an explicit
                error. A handle bound as output can later feed another
                command's `stdin`, connecting commands without touching the
                terminal. Binding `stdout` and `stderr` to the same live
                handle fails deterministically. Merge streams in shell
                via `2>&1` instead.

                Nested blocks stack defaults; inline bindings override inherited ones for
                their command only; closing a block restores previous wiring.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "with_io block",
                    fence_meta: None,
                    code: indoc! {r#"
                LET $log: PIPE
                WITH_IO [stdout=$log] {
                  ECHO first
                  ECHO second
                }
                WITH_IO [stdin=$log] WRITE captured.txt

                # The piped bytes landed in the file.
                LET $body: STRING = READ captured.txt
                ASSERT_CONTAINS $body "first"
                ASSERT_CONTAINS $body "second"
            "#},
                },
                Example {
                    name: "variable pipe binding",
                    fence_meta: None,
                    code: indoc! {r#"
                # Declare the pipe first: `LET $p: PIPE` mints a fresh
                # backend without touching a stream. A plain string here
                # would be a TypeMismatch.
                LET $p: PIPE
                WITH_IO [stdout=$p] ECHO hello
                WITH_IO [stdin=$p] READ_LINE $line
                ASSERT_EQ $line "hello"
            "#},
                },
                Example {
                    name: "pty terminal binding",
                    fence_meta: None,
                    code: indoc! {r#"
                # A RUN step under bare `tty` sees a terminal: newlines
                # arrive translated, so assert with CONTAINS, never EQ.
                LET $p: PIPE
                WITH_IO [tty, stdout=$p] RUN "echo hello-tty"
                WITH_IO [stdin=$p] READ_LINE $line
                ASSERT_CONTAINS $line "hello-tty"
            "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_FOR,
            syntax: "FOR $item: TYPE IN <expr> { <commands> } | FOR $key: STRING, $value: TYPE IN <expr> { <commands> }",
            summary: "Iterate over a list or map.",
            description: indoc! {r#"
                The loop variable receives each element (lists) or value (maps); with
                two variables, the first receives the key.

                Loop variables are declared with explicit types and scoped per iteration;
                they do not leak outward. The body may be a braced block
                or a single-line `{ ... }` command.

                `GLOB("...")` patterns must be quoted (`*` is not a bare word, so
                `GLOB(*)` is a parse error); GLOB returns a root-relative sorted list,
                empty when nothing matches, and rejects `..` escapes.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "for loop",
                    fence_meta: None,
                    code: indoc! {r#"
                # Each element binds in turn; the loop body sees every one.
                LET $items: LIST<STRING> = ["a", "b"]
                FOR $item: STRING IN $items {
                  ECHO $item
                }
                ASSERT_CONTAINS stdout "a"
                ASSERT_CONTAINS stdout "b"

                # Key and value bind together for maps.
                LET $map: MAP<x: INT> = {"x": 1}
                FOR $k: STRING, $v: INT IN $map {
                  ECHO "{{ $k }}={{ $v }}"
                }
                ASSERT_CONTAINS stdout "x=1"
            "#},
                },
                Example {
                    name: "expand every match",
                    fence_meta: None,
                    code: indoc! {r#"
                # Single-line body; $x is a template path, WHO an override.
                IMPORT [STD]
                WRITE a.txt "hi \{{ env:WHO }}!"
                FOR $x: STRING IN GLOB("*.txt") { EXPAND $x WHO=World }

                ASSERT_CONTAINS stdout "hi World!"
            "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_IF,
            syntax: "IF <expr> { <commands> } [ELSE IF <expr> { <commands> } ...] [ELSE { <commands> }]",
            summary: "Conditional execution.",
            description: indoc! {r#"
                The condition is evaluated as a boolean expression.

                Prefix `!` negates (`IF !false`); `&&` binds tighter than
                `||`. Both operands are checked before the first step
                runs, undefined names included, while evaluation
                short-circuits at runtime, so `IF true || $missing` is
                a static error while a guarded right side such as
                `$x != 0 && 10 / $x > 2` never divides by zero.
                Conditions read through the one truthiness rule (see
                `BOOL`): numbers are falsy only at zero, strings read
                through the `BOOL` spellings, and handles and `VOID`
                fail statically. A long condition may wrap
                across lines after a binary operator (`&&`, `||`, a
                comparison, arithmetic) or before a leading one: the
                continuation line belongs to the same `IF`. A lone
                `|` is not a binary operator (`||` is the joint
                spelling), so it cannot continue a condition; a
                single `|` joins union members in type spellings
                only.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "if else",
                    fence_meta: None,
                    code: indoc! {r#"
                IMPORT [STD]

                # True branch runs; the false branch is skipped.
                IF true {
                  WRITE yes.txt taken
                } ELSE {
                  WRITE yes.txt skipped
                }

                # ELSE IF selects the first true branch.
                IF false {
                  WRITE skipped.txt no
                } ELSE IF true {
                  WRITE fallback.txt taken
                }

                # !false evaluates to true, so this branch runs.
                IF !false {
                  WRITE negated.txt taken
                }

                LET $yes_body: STRING = READ yes.txt
                LET $fallback_body: STRING = READ fallback.txt
                LET $negated_body: STRING = READ negated.txt
                ASSERT_EQ $yes_body "taken"
                ASSERT_EQ $fallback_body "taken"
                ASSERT_EQ $negated_body "taken"
                LET $t: STRING = PATH_TYPE("skipped.txt")
                ASSERT_EQ $t "absent"
            "#},
                },
                Example {
                    name: "logical condition combination",
                    fence_meta: None,
                    code: indoc! {r#"
                IMPORT [STD]
                LET $role: STRING = "admin"
                LET $level: INT = 3

                # || is true when either side holds; && needs both.
                IF $role == "owner" || $level >= 5 {
                    WRITE unexpected.txt no
                } ELSE {
                    WRITE fallback.txt or-false
                }

                LET $fb: STRING = READ fallback.txt
                ASSERT_EQ $fb "or-false"
                LET $t1: STRING = PATH_TYPE("unexpected.txt")
                ASSERT_EQ $t1 "absent"

                IF $role == "admin" || $level >= 5 {
                    WRITE chosen.txt or-true
                }

                LET $ch: STRING = READ chosen.txt
                ASSERT_EQ $ch "or-true"

                IF $role == "admin" && $level >= 5 {
                    WRITE unexpected-too.txt no
                } ELSE {
                    WRITE and.txt and-false
                }

                LET $an: STRING = READ and.txt
                ASSERT_EQ $an "and-false"
                LET $t2: STRING = PATH_TYPE("unexpected-too.txt")
                ASSERT_EQ $t2 "absent"
            "#},
                },
                Example {
                    name: "wrapped condition",
                    fence_meta: None,
                    code: indoc! {r#"
                IMPORT [STD]
                LET $a: INT = 1
                LET $b: INT = 2

                # A condition may wrap after a trailing binary operator.
                IF $a == 1 &&
                $b == 2 {
                  WRITE wrapped.txt taken
                }

                # A condition may also wrap before a leading joint operator.
                IF $a == 2
                || $b == 2 {
                  WRITE leading.txt taken
                }

                LET $w: STRING = READ wrapped.txt
                ASSERT_EQ $w "taken"
                LET $l: STRING = READ leading.txt
                ASSERT_EQ $l "taken"
            "#},
                },
                Example {
                    name: "lone pipe cannot continue a condition",
                    fence_meta: Some("expect_error:\"statement must open with a command word\""),
                    code: indoc! {r#"
                # A lone `|` is not a binary operator, so it cannot
                # open a continuation line. The joint spelling is `||`.
                LET $a: INT = 1
                IF $a == 1
                | $a == 1 { ECHO hi }
            "#},
                },
                Example {
                    name: "truthy conditions",
                    fence_meta: None,
                    code: indoc! {r#"
                # A nonzero INT condition runs its branch.
                LET $n: INT = 2
                IF $n {
                  WRITE n.txt yes
                }
                LET $n_body: STRING = READ n.txt
                ASSERT_EQ $n_body "yes"

                # Both logical operands read through truthiness and return BOOL.
                LET $b: BOOL = $n && true
                ASSERT_EQ $b true
                LET $z: INT = 0
                LET $c: BOOL = $z || false
                ASSERT_EQ $c false
            "#},
                },
                Example {
                    name: "handle condition fails statically",
                    fence_meta: Some(
                        "expect_error:\"condition requires a truthy value, got PIPE\"",
                    ),
                    code: indoc! {r#"
                # A known PIPE fails before any step runs: handles have no truthiness.
                LET $p: PIPE
                IF $p {
                  ECHO hi
                }
            "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_SWITCH,
            syntax: "SWITCH [<expr>] { CASE <expr>[, <expr> ...] { <commands> } ... [DEFAULT { <commands> }] }",
            summary: "Multi-way branch on a value or a condition list.",
            description: indoc! {r#"
                Compares one discriminant against each `CASE` value list in
                order with strict `==` (same rule as `IF` conditions:
                numerics compare across `INT` and `FLOAT`, every other
                cross-type pair is unequal). The first matching arm runs
                exclusively: later arms never run and there is no
                fallthrough, so group values with commas
                (`CASE "help", "h"`) instead of stacking bodies.

                With no discriminant (`SWITCH { ... }`), each `CASE`
                carries its own truthiness condition (a call counts: any
                truthy expression), and the first true arm
                runs. Bare cases follow the `IF` truthiness rule: a
                known handle or `VOID` case fails before the first
                step runs, and an `ANY` case defers to the runtime
                guard. Conditions evaluate
                in order and stop at the first match, so later calls
                never run. A final `DEFAULT` arm
                runs when nothing matched; without one, no match is a
                no-op.

                `BREAK` exits the `SWITCH` early (the remainder of the arm
                is skipped and an enclosing loop is unaffected); `CONTINUE`
                continues an enclosing loop; `RETURN` and `EXIT` propagate
                as usual.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "switch on a value",
                    fence_meta: None,
                    code: indoc! {r#"
                # The first arm whose value list contains the discriminant
                # runs; no later arm runs.
                LET $cmd: STRING = "help"
                SWITCH $cmd {
                  CASE "help", "h" {
                    WRITE chosen.txt help
                  }
                  CASE "summarize" {
                    WRITE chosen.txt summarize
                  }
                  DEFAULT {
                    WRITE chosen.txt fallback
                  }
                }

                LET $body: STRING = READ chosen.txt
                ASSERT_EQ $body "help"
            "#},
                },
                Example {
                    name: "switch on conditions",
                    fence_meta: None,
                    code: indoc! {r#"
                # With no discriminant each CASE is its own condition;
                # calls work as conditions too.
                LET $n: INT = 2
                SWITCH {
                  CASE $n > 5 {
                    WRITE band.txt high
                  }
                  CASE $n > 1 {
                    WRITE band.txt mid
                  }
                  DEFAULT {
                    WRITE band.txt low
                  }
                }

                LET $band: STRING = READ band.txt
                ASSERT_EQ $band "mid"
            "#},
                },
                Example {
                    name: "bare CASE with handle fails statically",
                    fence_meta: Some(
                        "expect_error:\"condition requires a truthy value, got PIPE\"",
                    ),
                    code: indoc! {r#"
                # A bare CASE is a condition: a known PIPE fails before any step runs.
                LET $p: PIPE
                SWITCH {
                  CASE $p {
                    ECHO hi
                  }
                }
            "#},
                },
                Example {
                    name: "break and continue inside switch",
                    fence_meta: None,
                    code: indoc! {r#"
                # BREAK exits the SWITCH early: the trailing FAIL
                # never runs, so reaching it fails the script.
                # CONTINUE passes through to the enclosing loop.
                LET $items: LIST<STRING> = ["a", "skip", "b"]
                FOR $item: STRING IN $items {
                  SWITCH $item {
                    CASE "skip" {
                      CONTINUE
                    }
                    CASE "a" {
                      ECHO saw-a
                      BREAK
                      FAIL "trap: BREAK must skip trailing steps"
                    }
                    DEFAULT {
                      ECHO saw-other
                    }
                  }
                }

                ASSERT_CONTAINS stdout "saw-a"
                ASSERT_CONTAINS stdout "saw-other"
            "#},
                },
                Example {
                    name: "switch arms with nested loops",
                    fence_meta: None,
                    code: indoc! {r#"
                # Loops nested in arms obey the innermost rule: inner
                # BREAK ends only the inner FOR, inner CONTINUE skips
                # only its iteration, and the arm keeps running past both.
                LET $hits: LIST<STRING> = []
                SWITCH "b" {
                  CASE "b" {
                    FOR $o: STRING IN ["x", "y"] {
                      FOR $i: INT IN [1, 2, 3] {
                        IF $i == 2 {
                          BREAK
                        }
                        LIST_APPEND $hits "b{{ $o }}{{ $i }}"
                      }
                    }
                    LIST_APPEND $hits "b-after"
                  }
                  DEFAULT {
                    LIST_APPEND $hits "b-wrong"
                  }
                }

                SWITCH "c" {
                  CASE "c" {
                    FOR $o: STRING IN ["x", "y"] {
                      FOR $i: INT IN [1, 2, 3] {
                        IF $i == 2 {
                          CONTINUE
                        }
                        LIST_APPEND $hits "c{{ $o }}{{ $i }}"
                      }
                    }
                    LIST_APPEND $hits "c-after"
                  }
                  DEFAULT {
                    LIST_APPEND $hits "c-wrong"
                  }
                }

                LET $want: LIST<STRING> = ["bx1", "by1", "b-after", "cx1", "cx3", "cy1", "cy3", "c-after"]
                ASSERT_EQ $hits $want
            "#},
                },
                Example {
                    name: "overlapping arms run first match only",
                    fence_meta: None,
                    code: indoc! {r#"
                # Overlapping arms never both run: the first match wins,
                # so order arms most specific first. There is no
                # fallthrough to the next CASE; CONTINUE would continue
                # an enclosing loop, not advance to the next arm.
                LET $n: INT = 10
                SWITCH {
                  CASE $n > 1 {
                    WRITE band.txt wide
                  }
                  CASE $n > 5 {
                    WRITE band.txt narrow
                  }
                  DEFAULT {
                    WRITE band.txt low
                  }
                }

                LET $band: STRING = READ band.txt
                ASSERT_EQ $band "wide"
            "#},
                },
                Example {
                    name: "no fallthrough without break",
                    fence_meta: None,
                    code: indoc! {r#"
                # C falls through without break: this SWITCH does not.
                # One value matches two arms and neither uses BREAK,
                # yet only the first arm runs.
                LET $hits: LIST<STRING> = []
                SWITCH 1 {
                  CASE 1 {
                    LIST_APPEND $hits "first"
                  }
                  CASE 1 {
                    LIST_APPEND $hits "second"
                  }
                  DEFAULT {
                    LIST_APPEND $hits "default"
                  }
                }

                LET $want: LIST<STRING> = ["first"]
                ASSERT_EQ $hits $want
            "#},
                },
                Example {
                    name: "continue never advances to the next arm",
                    fence_meta: None,
                    code: indoc! {r#"
                # 3 satisfies both CASE conditions, but only the first matching
                # arm runs. CONTINUE then jumps straight to the next loop
                # iteration: skipping both "small-unreached" in the arm and
                # "after" in the loop body (whereas BREAK would only exit the
                # SWITCH and still run "after").
                IMPORT [STD]
                LET $hits: LIST<STRING> = []
                FOR $n: INT IN [3] {
                  SWITCH {
                    CASE $n < 5 {
                      LIST_APPEND $hits "small"
                      CONTINUE
                      LIST_APPEND $hits "small-unreached"
                    }
                    CASE $n < 10 {
                      LIST_APPEND $hits "mid"
                    }
                  }
                  LIST_APPEND $hits "after"
                }

                LET $want: LIST<STRING> = ["small"]
                ASSERT_EQ $hits $want

                # Exactly one append ran: neither the rest of the arm
                # ("small-unreached"), the also-matching second arm
                # ("mid"), nor the trailing step ("after") executed.
                LET $count: INT = LEN($hits)
                ASSERT_EQ $count 1
            "#},
                },
                Example {
                    name: "strict equality, not C coercion",
                    fence_meta: None,
                    code: indoc! {r#"
                # No C-style coercion: STRING "1" never equals INT 1.
                # Numerics still compare across INT and FLOAT.
                LET $hits: LIST<STRING> = []
                SWITCH "1" {
                  CASE 1 {
                    LIST_APPEND $hits "coerced"
                  }
                  DEFAULT {
                    LIST_APPEND $hits "no-coercion"
                  }
                }

                SWITCH 2 {
                  CASE 2.0 {
                    LIST_APPEND $hits "numeric-match"
                  }
                  DEFAULT {
                    LIST_APPEND $hits "numeric-miss"
                  }
                }

                LET $want: LIST<STRING> = ["no-coercion", "numeric-match"]
                ASSERT_EQ $hits $want
            "#},
                },
                Example {
                    name: "later conditions never evaluate",
                    fence_meta: None,
                    code: indoc! {r#"
                # Each CASE without a discriminant is a call, and calls
                # stop at the first true arm. PROBE writes a marker, so
                # its absence proves it never ran.
                IMPORT [STD]
                FUNC PROBE($v: BOOL): BOOL {
                  WRITE probed.txt hit
                  RETURN $v
                }
                LET $n: INT = 2
                SWITCH {
                  CASE $n > 1 {
                    WRITE band.txt mid
                  }
                  CASE PROBE(true) {
                    WRITE band.txt probed
                  }
                  DEFAULT {
                    WRITE band.txt low
                  }
                }

                LET $band: STRING = READ band.txt
                ASSERT_EQ $band "mid"
                LET $t: STRING = PATH_TYPE("probed.txt")
                ASSERT_EQ $t "absent"
            "#},
                },
                Example {
                    name: "no match without default is a no-op",
                    fence_meta: None,
                    code: indoc! {r#"
                # No arm matches and no DEFAULT: nothing runs and nothing
                # fails, so the write never happens.
                IMPORT [STD]
                SWITCH "zzz" {
                  CASE "a" {
                    WRITE picked.txt a
                  }
                  CASE "b" {
                    WRITE picked.txt b
                  }
                }

                LET $t: STRING = PATH_TYPE("picked.txt")
                ASSERT_EQ $t "absent"
            "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_LET,
            syntax: "LET $var: TYPE = <expr> | LET $p: PIPE | LET $var: TYPE = ASYNC { <commands> } | LET $var: TYPE = <command> | LET $var: TYPE = AWAIT $task | LET $var: TYPE = { <commands> }",
            summary: "Bind script-local variables.",
            description: indoc! {r#"
                Declares a script-local variable with an explicit type (`STRING`, `INT`,
                `FLOAT`, `BOOL`, `PIPE`, `LIST`, `MAP`, `HANDLE`, `DURATION`, `PATH`). Duplicate LET
                in the same scope frame is a redeclaration error; mutate with
                `$var = <expr>`.

                A trailing `...` in a record shape opens it: only the listed
                fields are pinned, `?` fields may be absent, and extra keys
                pass unchecked but cannot be read through the shape.

                Variables are usable in templates (`{{ $var }}`), guards, and
                expressions. With `ASYNC`, spawns a background task and stores its
                handle (see ASYNC). The `$` sigil on the name is mandatory.

                No hoisting: a variable exists only after its LET runs, in
                execution order. Reading `$var` before its LET (or after the
                block that declared it exits) fails with
                `undefined variable $var`. Scopes are a stack of frames and
                resolution walks innermost outward, so nothing pre-declares
                names. Function bodies read outer variables through the same
                walk, but their own LETs never leak out (see FUNC).

                The right-hand side is always an expression — literals, lists, maps,
                arithmetic (`+ - * / %` with `*`, `/`, and `%` binding
                tighter, unary `-`, parentheses), comparisons (`< <= > >=` binding tighter than
                `== !=`), logical `&&` (tighter) and `||` with short-circuit,
                `!` negation, `env:KEY` reads, `INSPECT($var)` snapshots,
                `GLOB("*.md")`, `INT(x)` / `FLOAT(x)` conversions — never a
                `{{ ... }}` template; interpolation happens in string values,
                not here. An expression may wrap across lines after a
                binary operator or the binding `=`: the continuation
                belongs to the same statement. Captured commands
                (`LET $s: STRING = RUN ...`) are not expressions, so
                an operator at the end of a captured command line is
                shell text, never a continuation; the binding `=`
                may still wrap into the captured command.
                The one exception is pipes: `LET $p: PIPE` with no `=`
                and no initializer mints a fresh anonymous backend,
                lazily materialized at first binding, so two declarations
                never share a channel.

                Numbers are numeric literals: `42` binds `INT`, `3.14` binds
                `FLOAT`. `Int x Int` stays `INT` (checked, integer division,
                so `7 / 2` is `3`); any `Float` operand promotes to `FLOAT`.
                Remainder `%` (same tier as `*` and `/`) is `INT` only and
                keeps the dividend sign, so `2026 % 4` is `2` and
                `-7 % 3` is `-1`. Division or remainder by zero, overflow,
                and non-finite results are errors.
                Both numeric sides compare numerically (`1 == 1.0` is true);
                otherwise `==`/`!=` are strict (cross-type words are unequal,
                so `"true" == true` is false) and ordering on
                non-numerics is a Type Error. Constant subtrees fold at parse
                time and dynamic arithmetic compiles to flat RPN with
                identical semantics.

                Truthiness operands (`!`, conditions, `&&`/`||`) read
                through the one truthiness rule documented under
                `BOOL`; `+`, `-`, `*`, `/`, and ordering operands take
                only `INT` or `FLOAT`, while `%` operands take only
                `INT`, so a known operand outside its domain fails
                before the first step runs. `ANY` operands defer to
                runtime guards that name the found value, except that
                a concrete operand outside the domain beside an `ANY`
                sibling still fails statically.

                Float equality is exact with no epsilon. Floats store decimals
                in binary, so a value is exact only when its reduced fraction
                has a power-of-2 denominator: 0.5 (1/2), 0.25 (1/4), 0.75
                (3/4) are exact, while 0.1 (1/10), 0.2 (1/5), 0.3 (3/10)
                repeat forever in binary (like 1/3 in decimal) and truncate,
                so `0.1 + 0.2 == 0.3` is false (the sum is
                `0.30000000000000004`). Rule of thumb: endings .5, .25, .75,
                .125, .625, .875 are exact; .1, .2, .3 and similar are
                approximations. Bound approximations instead of comparing
                them: `IF $sum > 0.299999 && $sum < 0.300001`.

                Comparisons do not chain: `a < b < c` is a parse error, not
                `(a < b) < c`. Chaining would compare a `BOOL` against a
                number (a runtime Type Error in C-style parsing) or evaluate
                the middle term twice (Python-style chaining), so the grammar
                accepts exactly one comparison operator per level. Write the
                conjunction explicitly: `$a < $b && $b < $c`. The same holds
                for equality (`$a == $b == $c` is rejected).

                Captured command output is a string, so convert before math:
                `LET $total: INT = $total + INT($size_str)` (`INT` trims ASCII
                whitespace; `FLOAT` accepts int strings and rejects
                non-finite).

                Bare words need no quotes: `LET $d: STRING = 30s` binds the same string
                as quoted.

                When the right-hand side is a synchronous command
                (`LET $out: STRING = ECHO hi`), the command runs to completion and its
                exact stdout bytes are captured into the variable as a string (no newline
                stripping; commands with no stdout capture as `""`; non-UTF8 stdout is
                an error). Combining capture with an explicit
                `WITH_IO [stdout=$var]` is a parse error.

                Coming from Bash, the capture line looks familiar but behaves
                strictly:

                | | Bash `output=$(...)` | OxDock `LET $out: STRING = ...` |
                | --- | --- | --- |
                | Trailing newlines | Stripped (all of them) | Preserved byte-exact |
                | Variable type | Always an untyped string | Declared: `STRING`, `INT`, `FLOAT`, ... |
                | Math on output | Implicit: `$((var + 1))` | Explicit: `INT($out) + 1` |
                | Failing command | Continues with empty output unless `set -e` | Step fails immediately, binds nothing |

                `LET $out: TYPE = AWAIT $var` binds the background task's
                explicit `RETURN` value instead (tasks stream their stdout
                live, so there is no output left to capture); a task that
                succeeded without `RETURN` yields `INT` 0, like a process
                exit status.

                An inline block (`LET $var: TYPE = { <commands> }`) runs its
                steps in a fresh scope and binds the nearest `RETURN` value,
                like a zero-arg function body: fallthrough without `RETURN`
                binds `""`, and `BREAK`/`CONTINUE` escaping the block are
                errors. Think IIFE: the block executes immediately where it
                stands and its value is the result. The block reads outer
                variables but its own LETs never leak out. A `{k: v}` shape
                still parses as a map literal; anything else in braces is
                a block.

                The split is deliberate: synchronous commands capture
                stdout because they run inline to completion on the same
                thread; background tasks never capture stdout because
                concurrent output has no well-defined value. Task results
                travel only through `RETURN` (or `INT` 0 for void tasks).

                `LET $e: STRING = env:FOO` reads the script environment into a plain
                string.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "let",
                    fence_meta: None,
                    code: indoc! {r#"
                LET $name: STRING = "world"
                ECHO "hello, {{ $name }}"
                ASSERT_CONTAINS stdout "hello, world"

                LET $items: LIST<STRING> = ["a", "b"]
                ASSERT_CONTAINS $items "a"
                ASSERT_CONTAINS $items "b"

                LET $count: INT = 42
                ASSERT_EQ $count 42
            "#},
                },
                Example {
                    name: "open record admits extra keys",
                    fence_meta: None,
                    code: indoc! {r#"
                # An open record pins only the listed fields and admits extra keys.
                LET $p: MAP<name: STRING, nick?: STRING, ...> = {name: "ada", age: 36, admin: true}
                ASSERT_EQ $p.name "ada"

                # A TYPE alias carries the trailing marker into every declaration form.
                TYPE PERSON = MAP<name: STRING, ...>
                LET $q: PERSON = {name: "bo", age: 4}
                ASSERT_EQ $q.name "bo"
            "#},
                },
                Example {
                    name: "open record rejects unpinned reads",
                    fence_meta: Some("expect_error:\"unknown field\""),
                    code: indoc! {r#"
                # An unpinned key cannot be read through an open shape, even when present in the map.
                TYPE PERSON = MAP<name: STRING, ...>
                LET $q: PERSON = {name: "bo", age: 4}
                LET $a: INT = $q.age
            "#},
                },
                Example {
                    name: "literal union admits members",
                    fence_meta: None,
                    code: indoc! {r#"
                # A literal union pins a closed string set at the call site.
                TYPE ROLE = "full" | "prose"
                LET $r: ROLE = "prose"
                ASSERT_EQ $r "prose"

                # Plain string values decide by membership at runtime.
                LET $s: STRING = "full"
                LET $back: ROLE = $s
                ASSERT_EQ $back "full"
            "#},
                },
                Example {
                    name: "literal union rejects non-members",
                    fence_meta: Some("expect_error:\"bogus\""),
                    code: indoc! {r#"
                # A literal outside the set fails type checking.
                TYPE ROLE = "full" | "prose"
                LET $r: ROLE = "bogus"
            "#},
                },
                Example {
                    name: "bool coercion",
                    fence_meta: None,
                    code: indoc! {r#"
                # BOOL spellings coerce case-insensitively. Empty is
                # not a boolean: absent flags state a default through
                # BOOL_OR instead of converting here.
                LET $t: BOOL = "TRUE"
                ASSERT_EQ $t true
                LET $f: BOOL = "no"
                ASSERT_EQ $f false

                # The words guards pass on still coerce to false here:
                # presence and parsing are separate layers.
                LET $word_false: BOOL = "false"
                ASSERT_EQ $word_false false

                LET $word_zero: BOOL = "0"
                ASSERT_EQ $word_zero false
            "#},
                },
                Example {
                    name: "bool coercion rejects empty",
                    fence_meta: Some("expect_error:\"expected BOOL\""),
                    code: indoc! {r#"
                # Empty never reads as false: an empty string fails
                # BOOL coercion instead of picking a polarity.
                ENV EMPTY_FLAG=""
                LET $e: BOOL = "{{ env:EMPTY_FLAG }}"
            "#},
                },
                Example {
                    name: "no hoisting",
                    fence_meta: Some("expect_error:\"undefined variable\""),
                    code: indoc! {r#"
                # Reading before the LET runs is an error, not an empty value.
                ECHO $too_early
                LET $too_early: STRING = "too late"
            "#},
                },
                Example {
                    name: "glob binding",
                    fence_meta: None,
                    code: indoc! {r#"
                # The RHS is an expression: GLOB(...) runs and binds a list.
                IMPORT [STD]
                WRITE a.txt "x"
                LET $files: LIST<STRING> = GLOB("*.txt")
                FOR $f: STRING IN $files { ECHO $f }

                ASSERT_CONTAINS stdout "a.txt"
            "#},
                },
                Example {
                    name: "scoped variable reverts",
                    fence_meta: None,
                    code: indoc! {r#"
                # LET inside a braced block reverts when the block exits.
                LET $a: STRING = "outer"

                [bool:true] {
                    LET $a: STRING = "inner"
                    WRITE inner.txt "{{ $a }}"
                }

                WRITE outer.txt "{{ $a }}"

                LET $in_body: STRING = READ inner.txt
                ASSERT_EQ $in_body "inner"

                LET $out_body: STRING = READ outer.txt
                ASSERT_EQ $out_body "outer"
            "#},
                },
                Example {
                    name: "capture command output",
                    fence_meta: None,
                    code: indoc! {r#"
                # Capture keeps the trailing newline.
                LET $out: STRING = ECHO hi
                ASSERT_EQ $out "hi\n"
            "#},
                },
                Example {
                    name: "inline block",
                    fence_meta: None,
                    code: indoc! {r#"
                LET $who: STRING = "ada"

                # An inline block binds its RETURN value like a function body.
                LET $res: STRING = {
                    LET $loud: STRING = "{{ $who }}!"
                    RETURN $loud
                }
                ASSERT_EQ $res "ada!"

                # Any declared type works: the block value checks like any RHS.
                LET $n: INT = {
                    RETURN 40 + 2
                }
                ASSERT_EQ $n 42
            "#},
                },
                Example {
                    name: "arithmetic over captured output",
                    fence_meta: None,
                    code: indoc! {r#"
                # Captured output converts explicitly: INT() then arithmetic.
                IMPORT [STD]
                LET $size_str: STRING = ECHO 41
                LET $total: INT = INT($size_str) + 1
                ASSERT_EQ $total 42

                # FLOAT() promotes instead of truncating.
                LET $ratio: FLOAT = 1 + 2.5
                ASSERT_EQ $ratio 3.5

                # Int x Int stays INT: integer division truncates.
                LET $half: INT = 7 / 2
                ASSERT_EQ $half 3
            "#},
                },
                Example {
                    name: "float equality is exact",
                    fence_meta: None,
                    code: indoc! {r#"
                # Binary fractions compare cleanly; decimal fractions may not:
                # 0.1 + 0.2 is 0.30000000000000004, so == is false.
                IMPORT [STD]
                LET $exact: BOOL = 0.5 + 0.25 == 0.75
                LET $decimal: BOOL = 0.1 + 0.2 == 0.3
                IF $exact {
                    WRITE exact.txt yes
                }
                IF $decimal {
                    WRITE unexpected.txt no
                }

                LET $ok: STRING = READ exact.txt
                ASSERT_EQ $ok "yes"

                LET $t: STRING = PATH_TYPE("unexpected.txt")
                ASSERT_EQ $t "absent"
            "#},
                },
                Example {
                    name: "bound inexact decimals",
                    fence_meta: None,
                    code: indoc! {r#"
                # Never test inexact decimals for equality; bound them.
                LET $sum: FLOAT = 0.1 + 0.2
                IF $sum > 0.299999 && $sum < 0.300001 {
                    WRITE bounded.txt yes
                }

                LET $ok: STRING = READ bounded.txt
                ASSERT_EQ $ok "yes"
            "#},
                },
                Example {
                    name: "inspect a variable",
                    fence_meta: None,
                    code: indoc! {r#"
                # INSPECT($var) snapshots a variable into a MAP: declared
                # type plus live details (pipe backend stats here), so
                # scripts can branch on engine state.
                IMPORT [STD]
                LET $p: PIPE
                WITH_IO [stdout=$p] ECHO hello
                LET $info: MAP<
                  type: STRING,
                  variable: STRING,
                  name: STRING,
                  value: STRING,
                  is_os_pipe: BOOL,
                  pipe_kind: STRING,
                  buffer_bytes: INT,
                  readers: INT,
                  writers: INT
                > = INSPECT($p)
                IF $info.is_os_pipe {
                    WRITE unexpected.txt "should be a script pipe"
                }

                ASSERT_EQ $info.type "PIPE"
                LET $t: STRING = PATH_TYPE("unexpected.txt")
                ASSERT_EQ $t "absent"
            "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_CONST,
            syntax: "CONST $NAME: TYPE = <expr> | CONST $NAME: PIPE | CONST $NAME: TYPE = ASYNC { <commands> } | CONST $NAME: TYPE = <command> | CONST $NAME: TYPE = AWAIT $TASK | CONST $NAME: TYPE = { <commands> }",
            summary: "Bind deeply immutable script-local values.",
            description: indoc! {r#"
                Declares a script-local constant with an explicit type. The
                right-hand side accepts every `LET` form (expression,
                capture, `ASYNC`, `AWAIT`, inline block, bare `PIPE`).

                Immutability is deep and total: reassignment (`$var = ...`),
                `LIST_APPEND`, and `MAP_SET`/`MERGE_MAPS`
                on a `CONST` value all fail. Nested containers freeze with
                the binding, so reaching a list or map through a `CONST`
                never exposes a mutable handle. Reads use `$NAME`,
                exactly like `LET` reads.

                `CONST` and `LET` share one namespace: declaring either
                twice in the same scope frame is a redeclaration error.
                A `CONST` name cannot collide with a reserved word or
                another binding. `FUNC` names live in a separate namespace
                and may share the spelling; only `EXPORT`s share one
                registry, so at most one of a same-named `FUNC`/`CONST`
                pair may be exported. Shadowing an outer binding in
                an inner block stays legal and the inner declaration
                reverts on block exit.

                A file's top-level `CONST`s read inside that file's
                own `FUNC` bodies: immutable file state is visible by
                scope, while mutable state crosses only as explicit
                arguments. Visibility is declaration-ordered: a call
                landing before the `CONST` executes fails instead of
                reading uninitialized memory. `$ALIAS::NAME` reads work
                in bodies exactly like at top level. Writes stay
                forbidden everywhere: a body mutating a file `CONST`
                fails with the same message as a top-level write.

                `CONST` is the only variable binding an `EXPORT` can name
                (`EXPORT CONST $NAME`, `EXPORT [CONST $A, $B]`): `LET`
                bindings never cross the module boundary. Importers read
                the value as `$ALIAS::NAME` (see IMPORT).

                Qualified reads project like bare reads: `$ALIAS::NAME.key`,
                numeric indices, and chains traverse the exported value in
                every position bare key paths work. Projections stay frozen
                like the copied value, and dangling dots fail at parse time.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "const",
                    fence_meta: None,
                    code: indoc! {r#"
                # CONST reads through `$`, like LET.
                CONST $NAME: STRING = "world"
                ECHO "hello, {{ $NAME }}"
                ASSERT_CONTAINS stdout "hello, world"

                # Containers freeze with the binding.
                CONST $ITEMS: LIST<STRING> = ["a", "b"]
                ASSERT_CONTAINS {{ $ITEMS }} "a"

                # File CONSTs read inside the file's own FUNCs.
                CONST $GREETING: STRING = "hi"
                FUNC SHOUT(): STRING {
                    RETURN $GREETING
                }
                LET $s: STRING = SHOUT()
                ASSERT_EQ $s "hi"
            "#},
                },
                Example {
                    name: "const alias reads across modules",
                    fence_meta: Some("roots:unified"),
                    code: indoc! {r#"
                # Exported CONSTs cross only as alias reads, never bare.
                IMPORT [STD]
                WRITE lib.oxfile """
                    CONST $VERSION: STRING = "1.2.3"
                    CONST $BUILD: INT = 4
                    EXPORT CONST $VERSION
                    EXPORT [CONST $BUILD]
                    """

                # The entry reads the exports at top level, in math, and in templates.
                WRITE main.oxfile """
                    IMPORT ["lib.oxfile" AS LIB]
                    LET $v: STRING = $LIB::VERSION
                    ASSERT_EQ $v "1.2.3"
                    LET $e: INT = $LIB::BUILD * 2
                    ASSERT_EQ $e 8
                    LET $w: STRING = "v\{{ $LIB::VERSION }}"
                    ASSERT_EQ $w "v1.2.3"
                    ECHO "export-ok \{{ $LIB::VERSION }}"
                    """

                # A child run proves the import from a fresh interpreter.
                LET $exe: STRING = INTERPRETER()
                LET $out: STRING = RUN [$exe, "main.oxfile"]
                ASSERT_CONTAINS $out "export-ok 1.2.3"
            "#},
                },
                Example {
                    name: "const alias reads inside func bodies",
                    fence_meta: Some("roots:unified"),
                    code: indoc! {r#"
                # Alias reads work inside importer FUNC bodies exactly like at top level.
                IMPORT [STD]
                WRITE lib.oxfile """
                    CONST $VERSION: STRING = "1.2.3"
                    EXPORT CONST $VERSION
                    """

                # The importer FUNCs return alias reads from expressions and templates.
                WRITE main.oxfile """
                    IMPORT ["lib.oxfile" AS LIB]
                    FUNC SHOW(): STRING {
                        RETURN $LIB::VERSION
                    }
                    FUNC LABELED(): STRING {
                        RETURN "v\{{ $LIB::VERSION }}"
                    }
                    LET $s: STRING = SHOW()
                    ASSERT_EQ $s "1.2.3"
                    LET $t: STRING = LABELED()
                    ASSERT_EQ $t "v1.2.3"
                    ECHO "body-ok \{{ $LIB::VERSION }}"
                    """

                # A child run proves body reads from a fresh interpreter.
                LET $exe: STRING = INTERPRETER()
                LET $out: STRING = RUN [$exe, "main.oxfile"]
                ASSERT_CONTAINS $out "body-ok 1.2.3"
            "#},
                },
                Example {
                    name: "const rejects mutation",
                    fence_meta: Some("expect_error:\"cannot mutate CONST\""),
                    code: indoc! {r#"
                # SET on a CONST fails instead of rebinding.
                CONST $N: INT = 1
                $N = 2
            "#},
                },
                Example {
                    name: "const rejects append",
                    fence_meta: Some("expect_error:\"cannot mutate CONST\""),
                    code: indoc! {r#"
                # LIST_APPEND on a CONST fails instead of pushing.
                CONST $ITEMS: LIST<STRING> = ["a"]
                LIST_APPEND $ITEMS "b"
            "#},
                },
                Example {
                    name: "const freeze detaches from its source",
                    fence_meta: None,
                    code: indoc! {r#"
                # Freezing detaches: the LET source stays mutable.
                LET $inner: LIST<STRING> = ["a"]
                CONST $C: LIST<ANY> = [$inner]
                LIST_APPEND $inner "b"
                ASSERT_CONTAINS $inner "b"

                # Equality ignores CONST-ness: the frozen copy equals an unfrozen twin.
                LET $twin: LIST<ANY> = [["a"]]
                ASSERT_EQ $C $twin
            "#},
                },
                Example {
                    name: "const nested freeze",
                    fence_meta: Some("expect_error:\"cannot mutate CONST\""),
                    code: indoc! {r#"
                # Nested containers freeze with the binding.
                CONST $C: LIST<ANY> = [["a"]]
                LET $nested: LIST<STRING> = $C.0
                LIST_APPEND $nested "b"
            "#},
                },
                Example {
                    name: "const alias shares frozenness",
                    fence_meta: Some("expect_error:\"cannot mutate CONST\""),
                    code: indoc! {r#"
                # Aliases share frozenness: copying a CONST never thaws it.
                CONST $C: LIST<STRING> = ["a"]
                LET $alias: LIST<STRING> = $C
                LIST_APPEND $alias "b"
            "#},
                },
                Example {
                    name: "const map set fails",
                    fence_meta: Some("expect_error:\"cannot mutate CONST\""),
                    code: indoc! {r#"
                # MAP_SET on a CONST fails instead of deriving.
                IMPORT [STD]
                CONST $M: MAP<a: INT> = {a: 1}
                LET $z: MAP<a: INT, x: INT> = MAP_SET($M, "x", 1)
            "#},
                },
                Example {
                    name: "const merge maps fails",
                    fence_meta: Some("expect_error:\"cannot mutate CONST\""),
                    code: indoc! {r#"
                # MERGE_MAPS over a CONST fails instead of merging.
                IMPORT [STD]
                CONST $M: MAP<a: INT> = {a: 1}
                LET $n: MAP<a: INT> = MERGE_MAPS([$M], "overwrite")
            "#},
                },
            ],
        },
        CommandMeta {
            // `MUTATION` is not an actual keyword, so don't index it as such.
            in_index: false,
            name: "MUTATION",
            syntax: "$var = <expr>",
            summary: "Mutate a declared variable.",
            description: indoc! {r#"
                Reassigns an existing variable, converting the new value to
                the type declared at LET time through the same narrow
                coercion pairs as declaration. Strings never parse to
                numbers implicitly: `$n = "42"` is a TypeMismatch for an
                `INT`, write `$n = INT("42")` instead.
                Expressions never convert: `"100" + 1` is a Type Error, use
                `INT()` / `FLOAT()` to cross that boundary explicitly.

                The leading `$` distinguishes mutation from `KEY=value` command
                assignments. Assigning an undeclared variable or a mismatched type is
                an error.

                Mutation writes through to the scope where the variable was
                declared, so it survives block exit: `LET $x` outside a block
                followed by `$x = ...` inside still reads back the new value
                afterwards, for every type. This is the counterpart to LET
                shadowing, where `LET $x` *inside* the block declares a
                separate inner variable that reverts on exit.

                Reassignment rebinds the variable to a new value: values
                captured earlier keep the old word (see the rebinding
                example below).
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "mutate",
                    fence_meta: None,
                    code: indoc! {r#"
                # Mutation writes through: the binding holds the new value.
                LET $count: INT = 1
                $count = 2
                ASSERT_EQ $count 2
            "#},
                },
                Example {
                    name: "rebind keeps earlier captures",
                    fence_meta: None,
                    code: indoc! {r#"
                # Reassignment rebinds: a map built from `$s` still
                # reads the original string after `$s` moves on.
                LET $s: STRING = "test"
                LET $m: MAP<a: STRING> = {a: $s}
                $s = "changed"
                ASSERT_EQ $m.a "test"

                # Appending to one list binding never touches its clones.
                LET $a: LIST<STRING> = ["1"]
                LET $b: LIST<STRING> = $a
                LIST_APPEND $a "2"
                LET $want: LIST<STRING> = ["1"]
                ASSERT_EQ $b $want
            "#},
                },
                Example {
                    name: "convert before math",
                    fence_meta: None,
                    code: indoc! {r#"
                # Captured output is a string: `"100" + 1` is a Type Error.
                # Convert explicitly, then mutate with arithmetic.
                IMPORT [STD]
                LET $raw: STRING = ECHO 100
                LET $n: INT = INT($raw)
                $n = $n + 1

                # The declared slot stays strict: strings parse only
                # through the explicit converter, never on assignment.
                $n = INT("42")
                ASSERT_EQ $n 42

                # Same crossing for decimals via FLOAT().
                LET $frac_str: STRING = ECHO 2.5
                LET $f: FLOAT = FLOAT($frac_str) + 0.25
                ASSERT_EQ $f 2.75
            "#},
                },
                Example {
                    name: "reject keypath target",
                    fence_meta: Some("expect_error:\"cannot assign to $M.a\""),
                    code: indoc! {r#"
                # Rebind the whole variable to update one entry.
                IMPORT [STD]
                LET $M: MAP<a: INT> = {a: 1}
                $M = MAP_SET($M, "a", 2)
                ASSERT_EQ $M.a 2

                # Key paths read in expressions but are never mutation targets.
                $M.a = 3
            "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_ASYNC,
            syntax: "ASYNC <command...> | ASYNC { <commands> } | LET $var: HANDLE<T> = ASYNC { <commands> }",
            summary: "Run steps in a background thread.",
            description: indoc! {r#"
                Runs a command or block of commands in a background thread with
                subshell isolation.

                Mutations (ENV, WORKDIR) stay within the block. With `LET`, stores a
                task handle for `AWAIT`. Task output streams live to the parent
                stdout; a task publishes a value with an explicit `RETURN`,
                which `LET $out: TYPE = AWAIT $task` binds.

                `WITH_IO` must wrap `ASYNC` from the outside (`LET $p: PIPE` first,
                then `WITH_IO [stdout=$p] ASYNC ...`) so pipe endpoints allocate on
                the main thread before the worker spawns. Placing `WITH_IO` directly
                inside `ASYNC` is rejected at parse time.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "async",
                    fence_meta: None,
                    code: indoc! {r#"
                # Inline and block forms both run in the background; AWAIT joins them.
                ASYNC ECHO "warming-up"
                LET $a: HANDLE<VOID> = ASYNC ECHO "first"
                LET $b: HANDLE<VOID> = ASYNC {
                    ECHO "second"
                }
                AWAIT $a
                AWAIT $b
                ASSERT_CONTAINS stdout "first"
                ASSERT_CONTAINS stdout "second"
                "#},
                },
                Example {
                    name: "async task handle",
                    fence_meta: None,
                    code: indoc! {r#"
                    LET $task: HANDLE<VOID> = ASYNC {
                        ECHO "built"
                    }
                    AWAIT $task
                    ASSERT_CONTAINS stdout "built"
                "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_AWAIT,
            syntax: "AWAIT $var | LET $out: STRING = AWAIT $var",
            summary: "Join a background task.",
            description: indoc! {r#"
                Blocks until the named task completes. Propagates errors if the task failed.

                Task output streams live during the run; joining binds nothing by
                itself. `LET $out: TYPE = AWAIT $var` binds the task's explicit
                `RETURN` value instead, or `INT` 0 when the task succeeded
                without one (add `RETURN <expr>` to the task body to yield
                a value).
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "await",
                    fence_meta: None,
                    code: indoc! {r#"
                LET $task: HANDLE<VOID> = ASYNC ECHO "done"
                AWAIT $task
                ASSERT_CONTAINS stdout "done"
            "#},
                },
                Example {
                    name: "await capture",
                    fence_meta: None,
                    code: indoc! {r#"
                LET $task: HANDLE<STRING> = ASYNC {
                    ECHO "logged"
                    RETURN "returned"
                }

                # AWAIT binds the RETURN value, not the streamed output.
                LET $out: STRING = AWAIT $task
                ASSERT_EQ $out "returned"
            "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_CANCEL,
            syntax: "CANCEL $var",
            summary: "Synchronously cancel a background task.",
            description: indoc! {r#"
                Kills the named background task spawned via `LET $var: HANDLE<T> = ASYNC ...`.

                Blocking: returns only after the task thread has been joined and its OS
                process reaped, so no residual filesystem or stream mutation follows. A
                later AWAIT $var reports cancellation. Only named tasks can be cancelled.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "cancel",
                    fence_meta: None,
                    code: indoc! {r#"
                LET $task: HANDLE<VOID> = ASYNC SLEEP 30s
                CANCEL $task
            "#},
                },
                Example {
                    name: "await after cancel reports cancellation",
                    fence_meta: Some("expect_error:\"was cancelled\""),
                    code: indoc! {r#"
                # A cancelled task stays cancelled: joining it reports.
                LET $task: HANDLE<VOID> = ASYNC SLEEP 30s
                CANCEL $task
                AWAIT $task
            "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_TIMEOUT,
            syntax: "TIMEOUT <duration> <command...> | TIMEOUT <duration> { <commands> } | TIMEOUT <duration> AWAIT $var",
            summary: "Enforce an execution deadline.",
            description: indoc! {r#"
                Aborts the wrapped step or block with a deadline error if it exceeds the
                duration (e.g. 500ms, 10s, 2m; a bare number means seconds).

                A blocking foreground process is killed.

                ASYNC nests in either order with order-dependent deadline
                semantics: `LET $task: HANDLE<VOID> = ASYNC TIMEOUT 30s RUN "build"` enforces
                the deadline inside the background thread (a later `AWAIT $task`
                surfaces the `TIMEOUT` error), while `TIMEOUT 30s AWAIT $task`
                preempts a hung task from the awaiting side.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "timeout",
                    fence_meta: None,
                    code: indoc! {r#"
                    TIMEOUT 30s WRITE heartbeat.txt alive
                    LET $beat: STRING = READ heartbeat.txt
                    ASSERT_EQ $beat "alive"
                "#},
                },
                Example {
                    name: "timeout block",
                    fence_meta: None,
                    code: indoc! {r#"
                    TIMEOUT 30s {
                        WRITE a.txt one
                        WRITE b.txt two
                    }
                    LET $a: STRING = READ a.txt
                    LET $b: STRING = READ b.txt
                    ASSERT_EQ $a "one"
                    ASSERT_EQ $b "two"
                "#},
                },
                Example {
                    name: "deadline aborts the step",
                    fence_meta: Some("expect_error:\"TIMEOUT after\""),
                    code: indoc! {r#"
                    # 50ms expires long before the sleep does: the step dies
                    # with a deadline error instead of running out the clock.
                    TIMEOUT 50ms SLEEP 30s
                "#},
                },
                Example {
                    name: "timeout variable duration",
                    fence_meta: None,
                    code: indoc! {r#"
                    # Durations resolve at runtime, so variables work too.
                    LET $budget: DURATION = "30s"
                    TIMEOUT $budget WRITE heartbeat.txt alive

                    LET $beat: STRING = READ heartbeat.txt
                    ASSERT_EQ $beat "alive"
                "#},
                },
                Example {
                    name: "timeout await",
                    fence_meta: None,
                    code: indoc! {r#"
                    # AWAIT form bounds a task join instead of a step.
                    LET $quick: HANDLE<VOID> = ASYNC {
                        ECHO hi
                    }
                    TIMEOUT 30s AWAIT $quick
                "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_FAIL,
            syntax: "FAIL [<code>] [<message>] [{ <commands> }]",
            summary: "Print a failure message and exit.",
            description: indoc! {r#"
                Prints the message to stderr (the `ECHO` plus `EXIT` idiom as
                one step, rerouted to the error stream), runs the optional
                block first, then exits through the `EXIT` path with
                `EXIT requested with code <code>`.

                With no code the exit code is 1; with a code it clamps to
                0..=255 like `EXIT`. The block runs first in a child scope
                that reads caller locals, with its stdout rerouted to
                stderr, so usage text, cleanup, and callee output all land
                on the error stream while stdout stays empty: the only
                form a `FUNC` cannot express, since functions take values,
                never blocks. At least one of message or block is required.

                A lone bare int is a silent code (`FAIL 2` exits 2 with no
                output); quoting decides, so `FAIL "2"` prints `2` and
                exits 1.
            "#},
            args: &[],
            flags: &[],
            default_output: Some(Stream::Stderr),
            examples: &[
                Example {
                    name: "fail",
                    fence_meta: Some("expect_error:\"EXIT requested with code 1\""),
                    code: indoc! {r#"
                    # The message prints to stderr, never stdout, so a
                    # failure cannot pollute captured output. No code
                    # means exit 1.
                    FAIL "cargo not found in image"
                    "#},
                },
                Example {
                    name: "fail code",
                    fence_meta: Some("expect_error:\"EXIT requested with code 2\""),
                    code: indoc! {r#"
                    # An explicit code exits with that code (clamped to
                    # 0..=255 like EXIT); the message still prints to
                    # stderr.
                    FAIL 2 "cargo not found in image"
                    "#},
                },
                Example {
                    name: "fail block",
                    fence_meta: Some("expect_error:\"EXIT requested with code 1\""),
                    code: indoc! {r#"
                    # The block runs first with its stdout rerouted to
                    # stderr: usage text and cleanup land on the error
                    # stream beside the message, and stdout stays empty.
                    # Callee output reroutes too: a FUNC called here
                    # inherits the swapped handle.
                    FAIL "unknown command" {
                        ECHO usage-text
                    }
                    "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_ISOLATED,
            syntax: "ISOLATED { INHERIT_ENV [...] <commands> } | ISOLATED <command...>",
            summary: "Run steps with the seeded script environment.",
            description: indoc! {r#"
                Resets the script environment for the block to the session
                seed: spawned children see the sandbox defaults plus names
                the block re-adds through its leading `INHERIT_ENV`.

                The allowlist resolves against the outer scope, never the
                host. Absent names stay absent silently, matching top-level
                `INHERIT_ENV`.

                Script variables, pipes, and files flow through untouched;
                only `env:` is reset. Files share the session workspace:
                blocks selecting the same `WORKSPACE` target resolve to the
                same directory with no per-block overlay, so one block's
                writes are visible to another.

                Blocks nest (each level re-seeds from the same seed, so
                nesting only narrows through the allowlists) and combine
                with `ASYNC` and `FUNC`. Scope exit restores the prior
                environment.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "isolated scope",
                    fence_meta: None,
                    code: indoc! {r#"
                    # The block sees a clean env; plain steps still run and
                    # outer bindings survive untouched.
                    ENV MODE=outer
                    ISOLATED {
                        ENV MODE=inner
                        WRITE inner.txt "{{ env:MODE }}"
                    }
                    LET $back: STRING = "{{ env:MODE }}"
                    ASSERT_EQ $back "outer"
                    LET $body: STRING = READ inner.txt
                    ASSERT_EQ $body "inner"
                "#},
                },
                Example {
                    name: "reseeded child env",
                    fence_meta: None,
                    code: indoc! {r#"
                    # The block resets to the session seed: plain steps and
                    # spawns run with zero prelude. PATH needs no
                    # declaration: contract seed rows are always admitted.
                    WRITE top-path.txt "{{ env:PATH }}"
                    ISOLATED {
                        WRITE inner-path.txt "{{ env:PATH }}"
                        RUN "echo seed-ok"
                    }
                    LET $top: STRING = READ top-path.txt
                    LET $inner: STRING = READ inner-path.txt
                    ASSERT_EQ $inner $top
                    ASSERT_CONTAINS stdout "seed-ok"
                "#},
                },
                Example {
                    name: "outer customs stay out",
                    fence_meta: Some("expect_error:\"env:OUTER_CUSTOM\""),
                    code: indoc! {r#"
                    # Outer customs never enter the block: without an
                    # allowlist entry the static gate rejects the read
                    # before the first step runs.
                    ENV OUTER_CUSTOM=outer-val
                    ISOLATED {
                        WRITE inner-custom.txt "{{ env:OUTER_CUSTOM }}"
                    }
                "#},
                },
                Example {
                    name: "absent names stay absent",
                    fence_meta: None,
                    code: indoc! {r#"
                    # Listing a name the outer scope lacks is not an error:
                    # the block simply runs without it.
                    ISOLATED {
                        INHERIT_ENV [OXDOC_DEFINITELY_ABSENT_12345]
                        ECHO still-runs
                    }
                    ASSERT_CONTAINS stdout "still-runs"
                "#},
                },
                Example {
                    name: "nesting narrows",
                    fence_meta: None,
                    code: indoc! {r#"
                    # Each level snapshots the already-scrubbed parent, so
                    # an inner block cannot recover what the outer dropped.
                    ENV KEEP=yes
                    ISOLATED {
                        INHERIT_ENV [KEEP]
                        ISOLATED {
                            ENV KEEP=inner
                            WRITE deep.txt "{{ env:KEEP }}"
                        }
                        LET $mid: STRING = "{{ env:KEEP }}"
                        ASSERT_EQ $mid "yes"
                    }
                    LET $deep: STRING = READ deep.txt
                    ASSERT_EQ $deep "inner"
                "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_REMOTE,
            syntax: "REMOTE <target> [[$var, ...] [env:NAME, ...]] { <commands> }",
            summary: "Run a sealed block on a remote target.",
            description: indoc! {r#"
                Runs the braced block on the named remote target, which the
                host binds at startup (`--remote`). The block is sealed:
                only header-listed `$var` and `env:NAME` entries cross, the
                guest starts empty, and results return through declared
                transfers or `WITH_IO` pipes.

                The target is a static literal, never a variable. Unknown
                targets fail before execution starts.

                Bodies check twice: the host static pass validates the
                body before anything ships, and the guest re-validates on
                arrival through the same entry point, so a body type error
                fails locally, never mid-run on the remote.

                A failing guest fails the host step: EXIT in the body
                exits the guest, and the host relays the code to its own
                process exit status (see EXIT).
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "sealed header values cross, outer scope does not",
                    fence_meta: Some("mock_remote:prod"),
                    code: indoc! {r#"
                    # Only header-listed names arrive: `$version` is visible
                    # on the guest, `$secret` was never sent.
                    LET $version: STRING = "1.2.3"
                    LET $secret: STRING = "host-only"
                    REMOTE prod [$version] {
                        WRITE version.txt "{{ $version }}"
                        COPY --to-host ./version.txt back.txt
                    }

                    # The pushed file proves the guest saw the injected value.
                    LET $back: STRING = READ back.txt
                    ASSERT_EQ $back "1.2.3"
                "#},
                },
                Example {
                    name: "background tasks stream through shared pipes",
                    fence_meta: Some("mock_remote:prod"),
                    code: indoc! {r#"
                    # Two background REMOTEs share one capture pipe while a
                    # WITH_IO block holds the write end open.
                    IMPORT [STD]
                    LET $cap: PIPE
                    WITH_IO [stdout=$cap] {
                        LET $a: HANDLE<VOID> = ASYNC REMOTE prod {
                            ECHO "from-a"
                        }
                        LET $b: HANDLE<VOID> = ASYNC REMOTE prod {
                            ECHO "from-b"
                        }
                        AWAIT $a
                        AWAIT $b
                    }

                    # EOF ends the drain: no sentinel line, no baked-in count.
                    LET $n: INT = 0
                    WHILE !EOF($cap) {
                        WITH_IO [stdin=$cap] READ_LINE $line
                        $n = $n + 1
                    }
                    ASSERT_EQ $n 2
                "#},
                },
                Example {
                    name: "declared files cross both directions",
                    fence_meta: Some("mock_remote:prod roots:unified"),
                    code: indoc! {r#"
                    # Fetches ride in, pushes ride back. Anything undeclared
                    # never leaves its side.
                    WRITE send.txt "payload"
                    REMOTE prod {
                        COPY --from-host ./send.txt got.txt
                        LET $v: STRING = READ got.txt
                        ASSERT_EQ $v "payload"
                        WRITE back.txt "returned"
                        COPY --to-host ./back.txt back.txt
                    }

                    # The push landed on the host; guest staging is gone.
                    LET $b: STRING = READ back.txt
                    ASSERT_EQ $b "returned"
                "#},
                },
                Example {
                    name: "guest workspace selection stays on the guest",
                    fence_meta: Some("mock_remote:prod"),
                    code: indoc! {r#"
                    # WORKSPACE switches inside the block resolve against the
                    # guest staging dir, which serves as both the SNAPSHOT
                    # root and the LOCAL build context. The host selection
                    # restores when the block exits.
                    REMOTE prod {
                        WORKSPACE SNAPSHOT
                        WRITE out.txt "from-snapshot"
                        COPY --to-host ./out.txt snap.txt
                    }

                    LET $s: STRING = READ snap.txt
                    ASSERT_EQ $s "from-snapshot"
                "#},
                },
                Example {
                    name: "guest cache persists across execs",
                    fence_meta: Some("mock_remote:prod"),
                    code: indoc! {r#"
                    # WORKSPACE CACHE addresses guest-local persistent
                    # storage: the second block reads what the first wrote,
                    # while the guest staging starts empty every time.
                    REMOTE prod {
                        WORKSPACE CACHE
                        WRITE marker.txt "run-marker"
                    }
                    REMOTE prod {
                        WORKSPACE CACHE
                        LET $m: STRING = READ marker.txt
                        ASSERT_EQ $m "run-marker"
                    }
                "#},
                },
                Example {
                    name: "pushes outside staging fail closed",
                    fence_meta: Some("mock_remote:prod expect_error:\"escapes staging\""),
                    code: indoc! {r#"
                    # WORKSPACE SYSTEM exposes the whole guest machine, but
                    # transfers stay staging scoped: a push source outside
                    # staging fails loudly instead of crossing.
                    REMOTE prod {
                        WORKSPACE SYSTEM
                        COPY --to-host /no/such/file.txt got.txt
                    }
                "#},
                },
                Example {
                    name: "guest exit fails the step, host survives",
                    fence_meta: Some(
                        "mock_remote:prod expect_error:\"REMOTE 'prod' exited with code 3\"",
                    ),
                    code: indoc! {r#"
                    # EXIT in the body exits the guest with code 3. The
                    # host is unaffected: it keeps executing after the
                    # guest is already dead, and the failure surfaces as
                    # a host step error carrying the same code. The CLI
                    # then exits with it, so the guest code reaches the OS.
                    LET $t: HANDLE<VOID> = ASYNC REMOTE prod {
                        EXIT 3
                    }
                    WRITE host-alive.txt "still here"
                    AWAIT $t
                "#},
                },
                Example {
                    name: "remote block without a runner",
                    fence_meta: Some("expect_error:\"has no registered session\""),
                    code: indoc! {r#"
                    # Without a bound session, the block bails instead of
                    # executing anywhere unexpected.
                    REMOTE prod {
                        ECHO "do something on remote"
                    }
                "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_FUNC,
            syntax: "FUNC NAME([$param: TYPE, ...]): RET { <commands> } | ASYNC FUNC NAME([$param: TYPE, ...]): HANDLE<T> { <commands> }",
            summary: "Define a user function.",
            description: indoc! {r#"
                Defines a user function with UPPERCASE name and explicitly typed
                parameters. `FUNC` runs synchronously; `ASYNC FUNC` is the same
                with a structural guarantee: the declaration must be
                `HANDLE<T>`, so every `RETURN` hands out a task handle.

                Params bind by position, converting each argument to its
                declared parameter type before the body runs.
                A trailing `$name?: TYPE` marks an optional param: callers
                may omit trailing optionals, which fill with zero values
                (`false`, `""`, `0`, `0.0`, `[]`, `{}`) before the body
                binds. A required param after an optional one fails at
                definition, and an optional param with no zero value
                (records with required fields, unions, handles, custom
                types) fails at definition naming the fix: drop the `?`
                or pass the argument explicitly.
                Bodies run isolated: a fresh variable scope plus the
                callee definition-site jail (workspace, cwd, and env
                reset; only explicit arguments cross, #322). Module
                bodies restore the workspace selection and cwd their
                own top-level left behind, so a lib declaring
                WORKSPACE at the top serves its FUNCs from there no
                matter which workspace the caller sits in; entry
                bodies restore the workspace selection and cwd sealed
                at their definition site (defaulting to the snapshot
                jail when none was set before definition). A FUNC-level
                WORKSPACE or WORKDIR statement overrides the file
                default for that call, and the caller context returns
                on every exit path. Conditional top-level configuration
                uses guards (`[env:FLAG] WORKSPACE LOCAL`): `IF` bodies
                unwind on exit and never become the jail; see IMPORT.
                LETs inside do not leak. A nested
                FUNC definition is scoped to its block and reverts on exit. Names share
                one namespace with native and host-registered functions, which a FUNC
                may never shadow.

                Top-level functions can be called from anywhere in
                the file, in any order. A function may call itself.
                It may call a function defined later. Two or more
                functions may call each other in a circle. This
                works in RETURN too: `RETURN OTHER(...)` is fine.
                The call is checked against the type OTHER
                declares. If the circle declares different return
                types, the check fails at the RETURN that does
                not fit, with `dsl.check.func_return_mismatch`.

                Imported functions work the same way inside their
                own file.

                A function defined inside a block is different.
                Code in the block can call it. But its body cannot
                call itself or another function defined in the
                block. That call fails the check with
                `unknown function`, before the script runs.
                Define recursive functions at the top level, not
                in a block.

                Calls can nest 64 deep. Deeper recursion fails
                with `recursion depth limit exceeded in FUNC NAME`.

                Calls name their module (`STD::GLOB(...)`) unless
                imported; see IMPORT.

                Invoke any function with one syntax: `NAME(...)` as a statement
                (discarding the value) or `LET $var: TYPE = NAME(...)` to capture
                the RETURN value (fallthrough without RETURN is a static error unless RET is `VOID`).

                `ASYNC FUNC` does not spawn on call. The body runs
                synchronously on the caller thread up to its inner `ASYNC`
                step, which spawns the background task and yields its handle
                immediately; the function then hands that handle out with
                `RETURN $t`. The caller joins it separately with `AWAIT`.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "func def call",
                    fence_meta: None,
                    code: indoc! {r#"
                FUNC GREET($name: STRING): STRING {
                  RETURN $name
                }

                LET $res: STRING = GREET("ada")
                ASSERT_EQ $res "ada"

                # Statement form: parens stay, the value drops.
                GREET("bex")
            "#},
                },
                Example {
                    name: "bind then interpolate",
                    fence_meta: None,
                    code: indoc! {r#"
                # Script FUNCs run as steps, never inside {{ }}.
                FUNC GREET($name: STRING): STRING {
                  RETURN $name
                }

                # Call as a step to capture the RETURN.
                LET $res: STRING = GREET("ada")

                # {{ }} reads the bound var.
                LET $msg: STRING = "says {{ $res }}"

                ASSERT_EQ $msg "says ada"
            "#},
                },
                Example {
                    name: "script funcs never resolve in placeholders",
                    fence_meta: Some(
                        "expect_error:\"placeholder function 'SCRIPT::GREET' is a script function\"",
                    ),
                    code: indoc! {r#"
                # Placeholders carry no step context: pure registry only.
                FUNC GREET($name: STRING): STRING {
                  RETURN $name
                }

                # Bind the argument as a step var to keep quoting flat.
                LET $who: STRING = "ada"

                # This fails naming the pure-only boundary.
                ECHO "{{ SCRIPT::GREET($who) }}"
            "#},
                },
                Example {
                    name: "optional params fill zero values",
                    fence_meta: None,
                    code: indoc! {r#"
                IMPORT [STD]
                # Trailing `?` params may be omitted; they fill with
                # zero values (false, empty map) before the body binds,
                # so plain IF works on an omitted BOOL.
                FUNC ENSURE($check?: BOOL, $opts?: MAP<mode?: STRING>): STRING {
                    IF $check {
                        RETURN "checked"
                    }
                    IF HAS_KEY($opts, "mode") {
                        RETURN "opts"
                    }
                    RETURN "plain"
                }
                LET $a: STRING = ENSURE()
                ASSERT_EQ $a "plain"
                LET $b: STRING = ENSURE(true)
                ASSERT_EQ $b "checked"
                LET $opts: MAP<mode?: STRING> = PARSE_JSON("{\"mode\": \"fast\"}")
                LET $c: STRING = ENSURE(false, $opts)
                ASSERT_EQ $c "opts"
            "#},
                },
                Example {
                    name: "optional params must trail",
                    fence_meta: Some("expect_error:\"optional ? params must be trailing\""),
                    code: indoc! {r#"
                # A required param after an optional one fails at definition.
                FUNC BAD($a?: STRING, $b: STRING): STRING {
                    RETURN $b
                }
            "#},
                },
                Example {
                    name: "async func is a handle guarantee",
                    fence_meta: None,
                    code: indoc! {r#"
                # Side by side: identical bodies, identical handling. The
                # ASYNC marker only guarantees the HANDLE declaration.
                ASYNC FUNC FETCH(): HANDLE<STRING> {
                  LET $t: HANDLE<STRING> = ASYNC { RETURN "hi" }
                  RETURN $t
                }
                FUNC MAKE(): HANDLE<STRING> {
                  LET $t: HANDLE<STRING> = ASYNC { RETURN "hi" }
                  RETURN $t
                }

                # Both run synchronously to RETURN; the inner ASYNC spawns.
                LET $a: HANDLE<STRING> = FETCH()
                LET $b: HANDLE<STRING> = MAKE()
                LET $x: STRING = AWAIT $a
                LET $y: STRING = AWAIT $b
                ASSERT_EQ $x "hi"
                ASSERT_EQ $y "hi"
            "#},
                },
                Example {
                    name: "call with pipes",
                    fence_meta: None,
                    code: indoc! {r#"
                # A pipe handle travels into a function as a typed argument
                # and is usable as a binding target in both directions.
                # `LET $p: PIPE` mints the handle; `$p` passes it on.
                FUNC DRAIN($q: PIPE): STRING {
                  WITH_IO [stdin=$q] READ_LINE $line
                  RETURN $line
                }

                LET $p: PIPE
                WITH_IO [stdout=$p] ECHO "payload"

                LET $got: STRING = DRAIN($p)
                ASSERT_EQ $got "payload"
            "#},
                },
                Example {
                    name: "recursion in RETURN position",
                    fence_meta: None,
                    code: indoc! {r#"
                # Direct self-recursion: the tail call takes the declared BOOL.
                FUNC DOWN($n: INT): BOOL {
                  IF $n == 0 {
                    RETURN true
                  }
                  RETURN DOWN($n - 1)
                }

                # Branching recursion in arithmetic needs no LET bridge.
                FUNC FIB($n: INT): INT {
                  IF $n < 2 {
                    RETURN $n
                  }
                  RETURN FIB($n - 1) + FIB($n - 2)
                }

                # Linear recursion keeps the factored call in the product.
                FUNC FACT($n: INT): INT {
                  IF $n == 0 {
                    RETURN 1
                  }
                  RETURN $n * FACT($n - 1)
                }

                LET $down: BOOL = DOWN(3)
                ASSERT_EQ $down true
                LET $fib: INT = FIB(10)
                ASSERT_EQ $fib 55
                LET $fact: INT = FACT(5)
                ASSERT_EQ $fact 120
            "#},
                },
                Example {
                    name: "mutual recursion in RETURN position",
                    fence_meta: None,
                    code: indoc! {r#"
                # Mutual recursion: neither body binds through LET first.
                FUNC IS_EVEN($n: INT): BOOL {
                  IF $n == 0 {
                    RETURN true
                  }
                  RETURN IS_ODD($n - 1)
                }

                # IS_ODD is just the negation of IS_EVEN.
                FUNC IS_ODD($n: INT): BOOL {
                  RETURN !IS_EVEN($n)
                }

                # Both directions run with the calls directly in RETURN.
                LET $e: BOOL = IS_EVEN(4)
                ASSERT_EQ $e true
                LET $o: BOOL = IS_ODD(4)
                ASSERT_EQ $o false
            "#},
                },
                Example {
                    name: "forward references and longer cycles",
                    fence_meta: None,
                    code: indoc! {r#"
                # Forward reference: CALLER names CALLEE before its definition.
                FUNC CALLER(): STRING {
                  RETURN CALLEE()
                }

                FUNC CALLEE(): STRING {
                  RETURN "forward-ok"
                }

                # Longer cycle: MOD0 calls MOD1, MOD1 calls MOD2, MOD2 calls MOD0.
                FUNC MOD0($n: INT): INT {
                  IF $n == 0 {
                    RETURN 0
                  }
                  RETURN MOD1($n - 1)
                }

                FUNC MOD1($n: INT): INT {
                  IF $n == 0 {
                    RETURN 1
                  }
                  RETURN MOD2($n - 1)
                }

                FUNC MOD2($n: INT): INT {
                  IF $n == 0 {
                    RETURN 2
                  }
                  RETURN MOD0($n - 1)
                }

                LET $c: STRING = CALLER()
                ASSERT_EQ $c "forward-ok"
                LET $m: INT = MOD0(7)
                ASSERT_EQ $m 1
            "#},
                },
                Example {
                    name: "recursion with a union return",
                    fence_meta: None,
                    code: indoc! {r#"
                IMPORT [STD]

                # The recursive call keeps the declared STRING|PATH return.
                FUNC UP($n: INT): STRING|PATH {
                  IF $n == 0 {
                    RETURN "."
                  }
                  RETURN UP($n - 1)
                }

                # The union result feeds PATH_JOIN directly, no LET bridge.
                LET $joined: STRING = STD::PATH_JOIN(UP(2), "x")
                LET $expected: STRING = STD::PATH_JOIN(".", "x")
                ASSERT_EQ $joined $expected
            "#},
                },
                Example {
                    name: "recursion depth limit",
                    fence_meta: Some(
                        "expect_error:\"recursion depth limit exceeded in FUNC BOOM\"",
                    ),
                    code: indoc! {r#"
                # Unbounded recursion fails loudly at the depth budget.
                FUNC BOOM(): INT {
                  RETURN BOOM()
                }

                LET $x: INT = BOOM()
            "#},
                },
                Example {
                    name: "mismatched cycle declarations fail",
                    fence_meta: Some(
                        "expect_error:\"declares BOOL but RETURN at line 5 yields STRING\"",
                    ),
                    code: indoc! {r#"
                FUNC IS_EVEN($n: INT): BOOL {
                  IF $n == 0 {
                    RETURN true
                  }
                  RETURN IS_ODD($n - 1)
                }

                FUNC IS_ODD($n: INT): STRING {
                  IF $n == 0 {
                    RETURN "odd"
                  }
                  RETURN IS_EVEN($n - 1)
                }

                LET $e: BOOL = IS_EVEN(4)
            "#},
                },
                Example {
                    name: "block-local recursion boundary",
                    fence_meta: Some("expect_error:\"unknown function `SCRIPT::DOWN2`\""),
                    code: indoc! {r#"
                # A block-local body cannot call itself: hoist recursive
                # functions to the top level instead.
                IF true {
                  FUNC DOWN2($n: INT): BOOL {
                    IF $n == 0 {
                      RETURN true
                    }
                    RETURN DOWN2($n - 1)
                  }
                  LET $b: BOOL = DOWN2(2)
                }
            "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_RETURN,
            syntax: "RETURN [<expr>]",
            summary: "Return a value from a function, task, or inline block.",
            description: indoc! {r#"
                Ends the nearest enclosing boundary with a value: a function
                call, an `ASYNC` task (bound by `LET $out: STRING = AWAIT $t`), or an
                inline `LET` block. Bare `RETURN` with no expression yields
                `""`.

                RETURN checks the value against the declared
                return type before the function runs.

                `STRING` and `PATH` both hold text. Either one
                fits where the other is declared. So a function
                that declares `STRING` may return
                `STD::PATH_JOIN(...)`, which produces a `PATH`.

                Unions work the same way here as in arguments.
                Every part of the value type must fit. `STRING|PATH`
                fits `STRING`. `INT|BOOL` does not fit `INT`.

                RETURN converts between `STRING` and `PATH` to
                match the declared type. A `PATH` result from a
                `STRING` function arrives as `STRING`. A `STRING`
                result from a `PATH` function is checked as a
                path and arrives as `PATH`. No other conversion
                happens at RETURN. Numbers and booleans are
                converted when bound with `LET` or passed as
                arguments, not when returned. If the value does
                not fit, the check fails with
                `dsl.check.func_return_mismatch` and names the
                line.

                Falling off the end without RETURN yields "". RETURN with no
                enclosing boundary (including at top level) is an error; use
                EXIT or ECHO there.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "return",
                    fence_meta: None,
                    code: indoc! {r#"
                FUNC PICK($flag: BOOL): STRING {
                  IF $flag {
                    RETURN "yes"
                  }
                  RETURN "no"
                }

                LET $res: STRING = PICK(true)
                ASSERT_EQ $res "yes"

                # Fallthrough without RETURN yields its own value.
                LET $no: STRING = PICK(false)
                ASSERT_EQ $no "no"
            "#},
                },
                Example {
                    name: "`PATH` result returned as `STRING`",
                    fence_meta: None,
                    code: indoc! {r#"
                IMPORT [STD]

                # PATH_JOIN yields PATH, and PATH fits a STRING return:
                # both carry text, so no LET bridge is needed.
                FUNC JOINED(): STRING {
                  RETURN STD::PATH_JOIN(".", "x")
                }

                LET $got: STRING = JOINED()
                LET $expected: STRING = STD::PATH_JOIN(".", "x")
                ASSERT_EQ $got $expected
            "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_WHILE,
            syntax: "WHILE <bool-expr> { <commands> }",
            summary: "Loop while a condition holds.",
            description: indoc! {r#"
                Re-evaluates a Bool condition each iteration (the IF
                truthiness rule: a known handle or `VOID` fails before
                the first step runs, and an `ANY` condition defers to
                a runtime guard that names the found value).

                Each iteration runs in a fresh scope; mutate outer state with $var = ...
                so the next check observes it. BREAK exits the loop; CONTINUE skips to
                the next check.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "while loop",
                    fence_meta: None,
                    code: indoc! {r#"
                # The condition re-evaluates every iteration: three passes, then stop.
                LET $n: INT = 0
                WHILE $n < 3 {
                  WRITE tick.txt "{{ $n }}"
                  $n = $n + 1
                }

                ASSERT_EQ $n 3
                LET $tick: STRING = READ tick.txt
                ASSERT_EQ $tick "2"
            "#},
                },
                Example {
                    name: "handle condition fails statically",
                    fence_meta: Some(
                        "expect_error:\"condition requires a truthy value, got PIPE\"",
                    ),
                    code: indoc! {r#"
                # A known PIPE fails before any step runs: handles have no truthiness.
                LET $p: PIPE
                WHILE $p {
                  ECHO hi
                }
            "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_BREAK,
            syntax: KEYWORD_BREAK,
            summary: "Exit the innermost loop.",
            description: indoc! {r#"
                Exits the innermost enclosing FOR or WHILE loop.

                BREAK outside a loop, or across a FUNC or ASYNC boundary, is an error.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "break",
                    fence_meta: None,
                    code: indoc! {r#"
                # BREAK leaves after the first pass: only "a" is written.
                FOR $x: STRING IN ["a", "b"] {
                  WRITE picked.txt "{{ $x }}"
                  BREAK
                }

                LET $body: STRING = READ picked.txt
                ASSERT_EQ $body "a"
            "#},
                },
                Example {
                    name: "break nested",
                    fence_meta: None,
                    code: indoc! {r#"
                # Inner BREAK exits only the inner loop: the outer runs
                # both passes, and each inner stops before 2.
                LET $hits: LIST<STRING> = []
                FOR $o: STRING IN ["x", "y"] {
                  FOR $i: INT IN [1, 2, 3] {
                    IF $i == 2 {
                      BREAK
                    }
                    LIST_APPEND $hits "{{ $o }}{{ $i }}"
                  }
                }

                LET $want: LIST<STRING> = ["x1", "y1"]
                ASSERT_EQ $hits $want
            "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_CONTINUE,
            syntax: KEYWORD_CONTINUE,
            summary: "Skip to the next loop iteration.",
            description: indoc! {r#"
                Skips the rest of the innermost enclosing FOR or WHILE body and starts
                the next iteration.

                CONTINUE outside a loop, or across a FUNC or ASYNC boundary, is an error.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "continue",
                    fence_meta: None,
                    code: indoc! {r#"
                # CONTINUE skips the write on "a": only "b" lands.
                FOR $x: STRING IN ["a", "b"] {
                  IF $x == "a" {
                    CONTINUE
                  }
                  WRITE picked.txt "{{ $x }}"
                }

                LET $body: STRING = READ picked.txt
                ASSERT_EQ $body "b"
            "#},
                },
                Example {
                    name: "continue nested",
                    fence_meta: None,
                    code: indoc! {r#"
                # Inner CONTINUE skips only the inner 2: the outer runs
                # both passes, and each inner still reaches 3.
                LET $hits: LIST<STRING> = []
                FOR $o: STRING IN ["x", "y"] {
                  FOR $i: INT IN [1, 2, 3] {
                    IF $i == 2 {
                      CONTINUE
                    }
                    LIST_APPEND $hits "{{ $o }}{{ $i }}"
                  }
                }

                LET $want: LIST<STRING> = ["x1", "x3", "y1", "y3"]
                ASSERT_EQ $hits $want
            "#},
                },
            ],
        },
        CommandMeta {
            in_index: true,
            name: KEYWORD_IMPORT,
            syntax: "IMPORT [<module>, ...] | IMPORT <module> | IMPORT [\"<path>\" AS <ALIAS>] | IMPORT [<module | \"<path>\" AS <ALIAS> | [F, ... FROM (\"<path>\" | <module>) (AS <ALIAS>)?]>, ...]",
            summary: "Bring module functions into bare-call scope; import script files and types.",
            description: indoc! {r#"
                Bare calls:
                - Every call names its module (`STD::GLOB(...)`)
                  unless the module is imported. `IMPORT [STD]` lets
                  the rest of the scope call `GLOB(...)` bare.
                - Calls resolve at parse time: `SCRIPT` definitions
                  first, then imported modules. Unknown modules,
                  unknown functions, and unimported bare calls are
                  parse errors, never runtime surprises.

                Scope:
                - A file or harvest `IMPORT` applies from its line to
                  the enclosing block exit, then unwinds like `LET`
                  scoping: reads inside the block resolve, reads past
                  it fail closed. Top-level imports persist for the
                  unit. Module-only imports (`IMPORT [STD]`) register
                  names with no step and no scope.
                - An `IMPORT` that never executes leaves its alias
                  unknown: reads must follow the import in execution
                  order.
                - Guards gate execution: a guarded `IMPORT` runs only
                  where its guard holds. Same-frame duplicates reject
                  at parse unless every entry is guard-gated;
                  all-guarded duplicates resolve per platform when
                  their guards are disjoint, and fail ambiguous on
                  overlap.
                - Two imported modules exporting one name is an
                  ambiguity error: qualify the call instead.

                File imports:
                - Form: `IMPORT ["./lib.oxdock" AS LIB]` (any file
                  extension). The alias is mandatory and becomes the
                  namespace (`LIB::FOO`), with no filename inference.
                - Only `EXPORT`ed top-level `FUNC`s cross the
                  boundary. Unexported means private; variables are
                  never exportable.
                - Types cross qualified: a whole-file import exposes
                  every exported alias as `ALIAS::NAME` only
                  (`LET $p: LIB::PERSON` after
                  `IMPORT ["./lib.oxfile" AS LIB]`), mirroring func
                  views. Nothing bare leaks from an aliased import,
                  so same-named types in different files coexist;
                  harvests below stay the explicit way to request a
                  bare name.
                - Each file initializes once; every alias shares the
                  module's top-level bindings.
                - The file must exist when the run starts. Generated
                  imports are rejected before the first step.

                Mixed brackets:
                - Brackets mix both kinds across lines if needed
                  (`IMPORT [STD, "a.oxdock" AS A]`). Each module entry
                  registers in order; each file entry runs in order.
                - Without an alias a file entry is a parse error.
                - Value positions (`LET`, `ASYNC`,
                  `WITH_IO`/`TIMEOUT` inners) take exactly one file
                  entry and no modules.

                Selective harvests:
                - Form: `IMPORT [FOO FROM "x.oxdock"]`,
                  optionally `AS ALIAS`. Only the named top-level
                  functions register, bare or namespaced under the
                  alias. Harvested names must be `EXPORT`ed.
                - Single name needs no inner brackets
                  (`IMPORT [FOO FROM "x.oxdock"]`); several names from
                  one file combine in one bracket with explicit kinds
                  (`IMPORT [TYPE A, TYPE B FROM "x.oxdock"]`, file or
                  host alike: `IMPORT [FUNC FOO, FUNC BAR FROM
                  "x.oxdock"]`). Bare names always read as modules, so
                  a bare multi-name fails naming the explicit-kind
                  fix. Prefer one import per file over grouping
                  harvests.
                - Types and functions combine in one entry
                  (`IMPORT [TYPE PERSON, FUNC FOO FROM "x.oxdock"]`).
                  Harvested types must be `EXPORT TYPE`d. Unaliased
                  harvests persist bare globally (collision-checked),
                  so `FUNC` signatures keep working; aliased harvests
                  persist qualified-only, like whole-file imports.
                - The file body never executes, so harvesting is
                  side-effect free. The file's own nested imports
                  still load. Harvests produce no value and never
                  appear in value positions.

                Host library types:
                - Form: `IMPORT [TYPE PIPE FROM STD]`. The import
                  validates the type resolves globally and records no
                  file. Host types stay global with or without the
                  harvest; the explicit form only documents the
                  dependency and fails fast on typos.
                - Bare `FROM` names a library; quoted `FROM`
                  names a file path. Quoted `FROM "STD"` still parses
                  for backcompat, but bare is preferred.

                Paths:
                - Workspace-side, against the importing file's
                  directory. An entry script named outside the
                  workspace roots its imports at its containing git
                  tree when one exists (else at its own parent), so a
                  checked-out pipeline living elsewhere still loads
                  helpers beside the entry; general file operations
                  stay rooted in the workspace. stdin and inline runs
                  resolve against the workspace root.
                - Relative operation paths resolve against the
                  defining file's own jail: each module top-level
                  runs isolated in the snapshot jail, and its
                  WORKSPACE and WORKDIR statements establish the
                  context its FUNCs restore on every call (#322).
                - Missing files fail before the first step runs.
                  Write-then-import in one script is rejected; check
                  libraries into the tree, or combine them at runtime
                  and run a child interpreter (see the child run
                  examples below).

                Module rules (every file import is a module):
                - Context: never inherits the caller's namespace. Env
                  resets to the seed plus the module init's own
                  contributions (declared `INHERIT_ENV` names re-read
                  from the host on every call). Workspace selection
                  and cwd reset to the module top-level jail: the
                  init body runs isolated in the snapshot jail, and
                  the selection plus cwd it leaves behind become the
                  default every FUNC of that file restores on entry,
                  unless the FUNC body overrides them. A module
                  function needing the caller directory takes it as
                  a path argument.
                - Determinism: behavior is a pure function of the
                  file. The same file behaves identically no matter
                  who imports it or which workspace the importer
                  sits in.
                - State: one init per file, shared by every alias.
                  Top-level `LET` bindings drain into a single store
                  visible to all of the module's functions.
                - Workspace: `WORKSPACE` and `WORKDIR` at a module
                  top-level establish that module's jail for its
                  FUNCs; `WORKSPACE` and `WORKDIR` inside a FUNC
                  body override the file default for that call.
                  Caller and callee selections never leak across
                  the call in either direction.
                - Conditional top-level: `IF` bodies unwind on exit,
                  so a `WORKSPACE` inside one never becomes the jail.
                  Guard-gated steps (`[env:FLAG]`) run in place, so
                  they persist: use guards for conditional config.
                - Exports: only `EXPORT`ed top-level `FUNC`s and
                  `EXPORT TYPE` aliases cross. Variables never cross.
                - Imports: whole-file or harvest, only exported
                  functions and types cross. Stateful harvests are
                  rejected (import the file to share its module).
                  Nested imports load automatically.
                - Cycles: circular imports and depth over 32 fail
                  before the first step runs.

                Exports and tools:
                - `EXPORT` marks top-level `FUNC`s as externally
                  callable (`EXPORT FOO`, `EXPORT [FOO, BAR]`) and as
                  the file importable interface. Re-exports promote
                  an import (`IMPORT ["x.oxdock" AS A]` then `EXPORT
                  A::FOO`).
                - `EXPORT TYPE` marks aliases the same way
                  (`EXPORT TYPE PERSON`, `EXPORT TYPE [A, B]`, mixed
                  `EXPORT [TYPE A, FUNC B]`). Only exported aliases
                  cross, so `FUNC` signatures survive imports.
                - Serving resolves re-exports through the registry;
                  unexported names fail tool setup instead of serving
                  a dead tool. The MCP server skips `TYPE` exports
                  when building tools while still resolving imported
                  types for signatures. Single-file scope otherwise;
                  see the MCP host for consumption.
            "#},
            args: &[],
            flags: &[],
            default_output: None,
            examples: &[
                Example {
                    name: "import",
                    fence_meta: None,
                    code: indoc! {r#"
                # Calls name their module (STD::GLOB); IMPORT [STD] drops the prefix.
                WRITE a.txt "hi \{{ env:WHO }}!"
                IMPORT [STD]
                FOR $x: STRING IN GLOB("*.txt") { EXPAND $x WHO=World }
                ASSERT_CONTAINS stdout "hi World!"
            "#},
                },
                Example {
                    name: "module top-level jail",
                    fence_meta: Some("roots:unified"),
                    code: indoc! {r#"
                # A module top-level establishes its own jail: the lib
                # selects WORKSPACE LOCAL and a WORKDIR up front, and
                # its FUNC restores both on entry while the entry sits
                # elsewhere. Unified roots: the child inherits one
                # workspace, so parent and child see the same files.
                IMPORT [STD]
                WRITE lib.oxfile """
                    IMPORT [STD]
                    WORKSPACE LOCAL
                    MKDIR modsub
                    WORKDIR modsub
                    EXPORT [FUNC WHERE]
                    FUNC WHERE(): PATH {
                        LET $c: PATH = CWD()
                        RETURN $c
                    }
                    """
                WRITE main.oxfile """
                    IMPORT [STD, "lib.oxfile" AS LIB]
                    MKDIR entry-sub
                    WORKDIR entry-sub
                    LET $caller: PATH = CWD()
                    LET $callee: PATH = LIB::WHERE()
                    ASSERT_NE $caller $callee
                    LET $base: STRING = STD::PATH_BASE($callee)
                    ECHO "base \{{ $base }}"
                    """
                LET $exe: STRING = INTERPRETER()
                LET $out: STRING = RUN [$exe, "main.oxfile"]
                ASSERT_CONTAINS $out "base modsub"
            "#},
                },
                Example {
                    name: "blocks unwind, guards persist",
                    fence_meta: None,
                    code: indoc! {r#"
                # Blocks unwind on exit: the WORKDIR inside IF reverts,
                # so it never becomes a module jail. Bare guarded blocks
                # unwind the same way. Guards only skip, never push a
                # scope, so a guard-gated step persists.
                IMPORT [STD]
                WORKSPACE LOCAL
                LET $root: PATH = CWD()
                LET $go: BOOL = true
                IF $go {
                    MKDIR inner
                    WORKDIR inner
                }
                LET $after_if: PATH = CWD()
                ASSERT_EQ $root $after_if
                [bool:true] WORKDIR inner
                LET $after_guard: PATH = CWD()
                ASSERT_NE $root $after_guard
                MKDIR bare
                [bool:true] {
                    WORKDIR bare
                }
                LET $after_bare: PATH = CWD()
                ASSERT_EQ $after_guard $after_bare
            "#},
                },
                Example {
                    name: "import missing file fails upfront",
                    fence_meta: Some("expect_error:\"must exist when the run starts\""),
                    code: indoc! {r#"
                # Generated imports are rejected: a file that does not
                # exist when the run starts cannot be analyzed, so the
                # import fails before the first step runs.
                WORKSPACE LOCAL
                WRITE lib.oxdock 'FUNC F($x: STRING): STRING { RETURN $x } EXPORT F'
                IMPORT ["lib.oxdock" AS LIB]
            "#},
                },
                Example {
                    name: "import missing alias fails",
                    fence_meta: Some("expect_error:\"mandatory alias\""),
                    code: indoc! {r#"
                # A file entry without AS is a parse error.
                IMPORT ["./lib.oxdock"]
            "#},
                },
                Example {
                    name: "module cannot export a variable",
                    fence_meta: Some("expect_error:\"does not match any top-level FUNC\""),
                    code: indoc! {r#"
                # Only top-level FUNCs are exportable, never variables.
                LET $FOO: STRING = "x"
                EXPORT FOO
            "#},
                },
                Example {
                    name: "import re-export unknown alias fails",
                    fence_meta: Some("expect_error:\"does not match any top-level FUNC\""),
                    code: indoc! {r#"
                # Re-exports name a visible import alias.
                IMPORT ["x.oxdock" AS A]
                EXPORT NOSUCH::FOO
            "#},
                },
                Example {
                    name: "export type aliases",
                    fence_meta: None,
                    code: indoc! {r#"
                # TYPE aliases declare shapes once; EXPORT TYPE shares
                # them so importing files can use the same spelling.
                TYPE PERSON = MAP<name: STRING>

                FUNC GREET($p: PERSON): STRING {
                    RETURN "hi {{ $p.name }}"
                }
                EXPORT GREET
                EXPORT TYPE PERSON

                LET $p: PERSON = {name: "Ada"}
                LET $greeting: STRING = GREET($p)
                ASSERT_EQ $greeting "hi Ada"
            "#},
                },
                Example {
                    name: "import type from library",
                    fence_meta: None,
                    code: indoc! {r#"
                # One bracket mixes entry kinds: STD brings functions bare,
                # each harvest names a type. Types resolve globally with
                # or without the harvests; the explicit form only documents
                # the dependency, so this grouping is example only. Bare
                # FROM names a library; quoted FROM names a file path.
                IMPORT [STD, [TYPE PIPE FROM STD], [TYPE DURATION FROM STD]]

                LET $p: PIPE
                WITH_IO [stdout=$p] ECHO hello
                WITH_IO [stdin=$p] READ_LINE $line
                ASSERT_EQ $line "hello"

                LET $d: DURATION = "5s"
                LET $files: LIST<STRING> = GLOB("*.oxdock")
            "#},
                },
                Example {
                    name: "run rendered modules in a child",
                    fence_meta: Some("roots:unified"),
                    code: indoc! {r#"
                # Dynamic assembly with files: the parent writes a
                # library and an entry script, then runs the entry in a
                # fresh interpreter. Child-side {{ }} stays escaped so
                # the parent does not interpolate it while writing. The
                # child runs by path so entry-relative IMPORT resolves.
                # Unified roots: the child inherits one workspace, so
                # parent and child see the same files.
                IMPORT [STD]
                WRITE lib.oxfile """
                    FUNC GREET($x: STRING): STRING { RETURN "hi \{{ $x }}" }
                    EXPORT GREET
                    """
                WRITE main.oxfile """
                    IMPORT ["lib.oxfile" AS LIB]
                    LET $g: STRING = LIB::GREET("Ada")
                    ECHO "says \{{ $g }}"
                    """
                LET $exe: STRING = INTERPRETER()
                LET $out: STRING = RUN [$exe, "main.oxfile"]
                ASSERT_CONTAINS $out "says hi Ada"
            "#},
                },
                Example {
                    name: "dynamic module assembly",
                    fence_meta: Some("roots:unified"),
                    code: indoc! {r#"
                # A function that assembles a module: MAKE_GREETER bakes
                # its argument into a generated file with a bare {{ }},
                # then a child run imports the result. Bare {{ }} injects
                # parent values at write time; escaped \{{ }} survives for
                # the child to interpolate. Bind imported calls with LET:
                # {{ }} placeholders resolve pure functions only.
                IMPORT [STD]

                # The renderer: parent values land in the module source.
                FUNC MAKE_GREETER($who: STRING): STRING {
                    WRITE greeter.oxfile """
                        FUNC GREET(): STRING { RETURN "hi {{ $who }}" }
                        EXPORT GREET
                        """
                    RETURN "greeter.oxfile"
                }

                # The entry: imports the rendered module by its path.
                WRITE main.oxfile """
                    IMPORT ["greeter.oxfile" AS G]
                    LET $g: STRING = G::GREET()
                    ECHO "says \{{ $g }}"
                    """

                # Assemble, then run the entry in a fresh interpreter.
                LET $made: STRING = MAKE_GREETER("Ada")
                ASSERT_EQ $made "greeter.oxfile"
                LET $exe: STRING = INTERPRETER()
                LET $out: STRING = RUN [$exe, "main.oxfile"]
                ASSERT_CONTAINS $out "says hi Ada"
            "#},
                },
                Example {
                    name: "export unknown type fails",
                    fence_meta: Some("expect_error:\"does not match any top-level TYPE\""),
                    code: indoc! {r#"
                # Only declared TYPE aliases are exportable.
                TYPE PERSON = MAP<name: STRING>
                EXPORT TYPE ANIMAL
            "#},
                },
                Example {
                    name: "undeclared type fails",
                    fence_meta: Some("expect_error:\"unknown type\""),
                    code: indoc! {r#"
                # TYPE names must be declared before use.
                LET $p: PERSON = {name: "Ada"}
            "#},
                },
            ],
        },
    ]
}

// ── Display ────────────────────────────────────────────────────────────────

impl fmt::Display for StepKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StepKind::InheritEnv { keys } => {
                write!(f, "{} [{}]", KEYWORD_INHERIT_ENV, keys.join(", "))
            }
            StepKind::Workdir(a) => write!(f, "{} {}", KEYWORD_WORKDIR, fmt_value(a, quote_arg)),
            StepKind::Workspace(t) => write!(f, "{} {}", KEYWORD_WORKSPACE, t),
            StepKind::Env { key, value } => {
                write!(f, "{} {}={}", KEYWORD_ENV, key, fmt_value(value, quote_arg))
            }
            StepKind::Run(c) => write!(f, "{} {}", KEYWORD_RUN, fmt_value(c, quote_run)),
            StepKind::RunExec { argv } => {
                let parts: Vec<String> = argv.iter().map(fmt_exec_arg).collect();
                write!(f, "{} [{}]", KEYWORD_RUN, parts.join(", "))
            }
            StepKind::Echo(m) => write!(f, "{} {}", KEYWORD_ECHO, fmt_value(m, quote_msg)),
            StepKind::EchoStderr(m) => {
                write!(f, "{} {}", KEYWORD_ECHO_STDERR, fmt_value(m, quote_msg))
            }
            StepKind::Copy {
                from_workspace,
                from_host,
                to_host,
                from,
                to,
            } => {
                let mut head = String::from(KEYWORD_COPY);
                if let Some(target) = from_workspace {
                    head.push_str(&format!(" --from-workspace {target}"));
                }
                if *from_host {
                    head.push_str(" --from-host");
                }
                if *to_host {
                    head.push_str(" --to-host");
                }
                write!(
                    f,
                    "{head} {} {}",
                    fmt_value(from, quote_arg),
                    fmt_value(to, quote_arg)
                )
            }
            StepKind::Symlink {
                from_workspace,
                from,
                to,
            } => {
                if let Some(target) = from_workspace {
                    write!(
                        f,
                        "{} --from-workspace {} {} {}",
                        KEYWORD_SYMLINK,
                        target,
                        fmt_value(from, quote_arg),
                        fmt_value(to, quote_arg)
                    )
                } else {
                    write!(
                        f,
                        "{} {} {}",
                        KEYWORD_SYMLINK,
                        fmt_value(from, quote_arg),
                        fmt_value(to, quote_arg)
                    )
                }
            }
            StepKind::Mkdir(a) => write!(f, "{} {}", KEYWORD_MKDIR, fmt_value(a, quote_arg)),
            StepKind::Install { from, to } => write!(
                f,
                "{} {} {}",
                KEYWORD_INSTALL,
                fmt_value(from, quote_arg),
                fmt_value(to, quote_arg)
            ),
            StepKind::SetExecutable { path } => {
                write!(
                    f,
                    "{} {}",
                    KEYWORD_SET_EXECUTABLE,
                    fmt_value(path, quote_arg)
                )
            }
            StepKind::Archive { src, dst, raw } => {
                if *raw {
                    write!(
                        f,
                        "{} --raw {} {}",
                        KEYWORD_ARCHIVE,
                        fmt_value(src, quote_arg),
                        fmt_value(dst, quote_arg)
                    )
                } else {
                    write!(
                        f,
                        "{} {} {}",
                        KEYWORD_ARCHIVE,
                        fmt_value(src, quote_arg),
                        fmt_value(dst, quote_arg)
                    )
                }
            }
            StepKind::Unarchive {
                src,
                dst,
                max_bytes,
            } => {
                write!(f, "{KEYWORD_UNARCHIVE}")?;
                if let Some(n) = max_bytes {
                    write!(f, " --max-bytes {}", fmt_value(n, quote_arg))?;
                }
                write!(
                    f,
                    " {} {}",
                    fmt_value(src, quote_arg),
                    fmt_value(dst, quote_arg)
                )
            }
            StepKind::Ls(a) => {
                write!(f, "{KEYWORD_LS}")?;
                if let Some(x) = a {
                    write!(f, " {}", fmt_value(x, quote_arg))?;
                }
                Ok(())
            }
            StepKind::Read(a) => {
                write!(f, "{KEYWORD_READ}")?;
                if let Some(x) = a {
                    write!(f, " {}", fmt_value(x, quote_arg))?;
                }
                Ok(())
            }
            StepKind::ReadLine { var } => write!(f, "{} ${}", KEYWORD_READ_LINE, var),
            StepKind::Prompt {
                var,
                message,
                default,
            } => {
                write!(
                    f,
                    "{} ${} {}",
                    KEYWORD_PROMPT,
                    var,
                    fmt_value(message, quote_arg)
                )?;
                if let Some(d) = default {
                    write!(f, " {}", fmt_value(d, quote_arg))?;
                }
                Ok(())
            }
            StepKind::Write { path, contents } => {
                write!(f, "{} {}", KEYWORD_WRITE, fmt_value(path, quote_arg))?;
                if let Some(b) = contents {
                    write!(f, " {}", fmt_value(b, quote_msg))?;
                }
                Ok(())
            }
            StepKind::Append { path, contents } => {
                write!(f, "{} {}", KEYWORD_APPEND, fmt_value(path, quote_arg))?;
                if let Some(b) = contents {
                    write!(f, " {}", fmt_value(b, quote_msg))?;
                }
                Ok(())
            }
            StepKind::AppendLine { path, contents } => {
                write!(
                    f,
                    "{} {} {}",
                    KEYWORD_APPEND_LINE,
                    fmt_value(path, quote_arg),
                    fmt_value(contents, quote_msg)
                )
            }
            StepKind::Remove { path, recursive } => {
                if *recursive {
                    write!(
                        f,
                        "{} --recursive {}",
                        KEYWORD_REMOVE,
                        fmt_value(path, quote_arg)
                    )
                } else {
                    write!(f, "{} {}", KEYWORD_REMOVE, fmt_value(path, quote_arg))
                }
            }
            StepKind::Expand { path, overrides } => {
                write!(f, "{KEYWORD_EXPAND}")?;
                if let Some(p) = path {
                    write!(f, " {}", fmt_value(p, quote_arg))?;
                }
                for (k, v) in overrides {
                    write!(f, " {}={}", k, fmt_expand_value(v))?;
                }
                Ok(())
            }
            StepKind::AssertEq {
                hash,
                actual,
                expected,
            }
            | StepKind::AssertNe {
                hash,
                actual,
                expected,
            } => {
                let verb = match self {
                    StepKind::AssertEq { .. } => KEYWORD_ASSERT_EQ,
                    _ => KEYWORD_ASSERT_NE,
                };
                if let Some(d) = hash {
                    write!(f, "{verb} --hash {d} {}", fmt_assert_target(actual))?;
                } else {
                    write!(
                        f,
                        "{verb} {} {}",
                        fmt_assert_target(actual),
                        fmt_value(
                            expected
                                .as_ref()
                                .expect("Display of ASSERT without --hash needs expected"),
                            quote_msg
                        )
                    )?;
                }
                Ok(())
            }
            StepKind::AssertContains { haystack, needle } => write!(
                f,
                "{} {} {}",
                KEYWORD_ASSERT_CONTAINS,
                fmt_assert_target(haystack),
                fmt_value(needle, quote_msg)
            ),
            StepKind::WithIo { bindings, cmd } => {
                let p: Vec<String> = bindings.iter().map(fmt_io).collect();
                write!(f, "{} [{}] {}", KEYWORD_WITH_IO, p.join(", "), cmd)
            }
            StepKind::WithIoBlock { bindings } => {
                let p: Vec<String> = bindings.iter().map(fmt_io).collect();
                write!(f, "{} [{}] {{...}}", KEYWORD_WITH_IO, p.join(", "))
            }
            StepKind::CopyGit {
                rev,
                from,
                to,
                include_dirty,
            } => {
                if *include_dirty {
                    write!(
                        f,
                        "{} --include-dirty {} {} {}",
                        KEYWORD_COPY_GIT,
                        fmt_value(rev, quote_arg),
                        fmt_value(from, quote_arg),
                        fmt_value(to, quote_arg)
                    )
                } else {
                    write!(
                        f,
                        "{} {} {} {}",
                        KEYWORD_COPY_GIT,
                        fmt_value(rev, quote_arg),
                        fmt_value(from, quote_arg),
                        fmt_value(to, quote_arg)
                    )
                }
            }
            StepKind::Exit(code) => write!(f, "{} {}", KEYWORD_EXIT, fmt_raw_arg(code)),
            StepKind::Fail {
                code,
                message,
                body,
            } => {
                write!(f, "{}", KEYWORD_FAIL)?;
                if let Some(c) = code {
                    write!(f, " {}", fmt_raw_arg(c))?;
                }
                if let Some(m) = message {
                    // Quoting decides (`FAIL 2` is a silent code,
                    // `FAIL "2"` prints): a bare int-like message with
                    // no code alongside would reparse as the code, so
                    // pin quotes to keep the round-trip from inverting
                    // a message into a silent code.
                    let rendered = match m {
                        Arg::String(s, _)
                            if code.is_none()
                                && crate::command::strip_digit_separators(s)
                                    .parse::<i64>()
                                    .is_ok() =>
                        {
                            quote_dsl_string(s)
                        }
                        _ => fmt_value(m, quote_msg),
                    };
                    write!(f, " {rendered}")?;
                }
                if body.is_empty() {
                    // Only `FAIL {}` reaches here with neither code nor
                    // message (bare `FAIL` is a parse error): render the
                    // braces back so the empty block round-trips instead
                    // of collapsing into unparseable `FAIL`.
                    if code.is_none() && message.is_none() {
                        return write!(f, " {{}}");
                    }
                    return Ok(());
                }
                write!(f, " {{")?;
                for s in body {
                    write!(f, "\n    {}", s)?;
                }
                write!(f, "\n}}")
            }
            StepKind::Sleep { duration } => {
                write!(f, "{} {}", KEYWORD_SLEEP, fmt_raw_arg(duration))
            }
            StepKind::ListAppend { list, item } => {
                write!(f, "{} ${} {}", KEYWORD_LIST_APPEND, list, fmt_raw_arg(item))
            }
            StepKind::For {
                key_var,
                key_type,
                var,
                var_type,
                in_expr,
                body,
            } => {
                match key_var {
                    Some(k) => {
                        let kt = key_type.as_deref().unwrap_or(crate::tag::STRING_TYPE_NAME);
                        write!(
                            f,
                            "{} ${}: {}, ${}: {} IN {} {{",
                            KEYWORD_FOR, k, kt, var, var_type, in_expr
                        )?
                    }
                    None => write!(
                        f,
                        "{} ${}: {} IN {} {{",
                        KEYWORD_FOR, var, var_type, in_expr
                    )?,
                }
                for s in body {
                    write!(f, "\n    {}", s)?;
                }
                write!(f, "\n}}")
            }
            StepKind::If {
                cond,
                then_body,
                else_ifs,
                else_body,
            } => {
                write!(f, "{} {} {{", KEYWORD_IF, cond)?;
                for s in then_body {
                    write!(f, "\n    {}", s)?;
                }
                write!(f, " }}")?;
                for (c, b) in else_ifs {
                    write!(f, " {} {} {} {{", KEYWORD_ELSE, KEYWORD_IF, c)?;
                    for s in b {
                        write!(f, "\n    {}", s)?;
                    }
                    write!(f, " }}")?;
                }
                if let Some(b) = else_body {
                    write!(f, " {} {{", KEYWORD_ELSE)?;
                    for s in b {
                        write!(f, "\n    {}", s)?;
                    }
                    write!(f, " }}")?;
                }
                Ok(())
            }
            StepKind::Switch {
                discriminant,
                cases,
                default_body,
            } => {
                match discriminant {
                    Some(disc) => write!(f, "{} {} {{", KEYWORD_SWITCH, disc)?,
                    None => write!(f, "{} {{", KEYWORD_SWITCH)?,
                }
                for (exprs, body) in cases {
                    write!(f, " {} ", KEYWORD_CASE)?;
                    for (i, expr) in exprs.iter().enumerate() {
                        if i > 0 {
                            write!(f, ", ")?;
                        }
                        write!(f, "{}", expr)?;
                    }
                    write!(f, " {{")?;
                    for s in body {
                        write!(f, "\n    {}", s)?;
                    }
                    write!(f, " }}")?;
                }
                if let Some(b) = default_body {
                    write!(f, " {} {{", KEYWORD_DEFAULT)?;
                    for s in b {
                        write!(f, "\n    {}", s)?;
                    }
                    write!(f, " }}")?;
                }
                write!(f, " }}")
            }
            StepKind::Bind {
                var,
                decl_type,
                is_const,
                rhs,
            } => {
                let keyword = if *is_const {
                    KEYWORD_CONST
                } else {
                    KEYWORD_LET
                };
                let name = sigil_var(var);
                match rhs {
                    BindRhs::Expr(expr) => {
                        // Bare pipe declarations round-trip without an initializer.
                        if matches!(expr, Expr::FreshPipe) {
                            write!(f, "{} {}: {}", keyword, name, decl_type)
                        } else {
                            write!(f, "{} {}: {} = {}", keyword, name, decl_type, expr)
                        }
                    }
                    BindRhs::Capture(cmd) => {
                        write!(f, "{} {}: {} = {}", keyword, name, decl_type, cmd)
                    }
                    BindRhs::Async(body) => {
                        write!(
                            f,
                            "{} {}: {} = {} {{",
                            keyword, name, decl_type, KEYWORD_ASYNC
                        )?;
                        for s in body {
                            write!(f, "\n    {}", s)?;
                        }
                        write!(f, "\n}}")
                    }
                    BindRhs::Await { task_var } => {
                        write!(
                            f,
                            "{} {}: {} = {} ${}",
                            keyword, name, decl_type, KEYWORD_AWAIT, task_var
                        )
                    }
                }
            }
            StepKind::Set { var, expr } => write!(f, "${} = {}", var, expr),
            StepKind::AsyncBlock { body } => {
                write!(f, "{} {{", KEYWORD_ASYNC)?;
                for s in body {
                    write!(f, "\n    {}", s)?;
                }
                write!(f, "\n}}")
            }
            StepKind::Await { var } => {
                write!(f, "{} ${}", KEYWORD_AWAIT, var)
            }
            StepKind::Cancel { var } => {
                write!(f, "{} ${}", KEYWORD_CANCEL, var)
            }
            StepKind::Timeout { duration, body } => {
                let budget = fmt_raw_arg(duration);
                // Single-command form cannot carry an inner guard (the
                // grammar has no guard slot there), so guarded singles
                // take block form rather than silently dropping it.
                if body.len() == 1 && body[0].guard.is_none() {
                    write!(f, "{} {} {}", KEYWORD_TIMEOUT, budget, body[0].kind)
                } else {
                    write!(f, "{} {} {{", KEYWORD_TIMEOUT, budget)?;
                    for s in body {
                        write!(f, "\n    {}", s)?;
                    }
                    write!(f, "\n}}")
                }
            }
            StepKind::Isolated { body } => {
                if body.len() == 1 && body[0].guard.is_none() {
                    write!(f, "{} {}", KEYWORD_ISOLATED, body[0].kind)
                } else {
                    write!(f, "{} {{", KEYWORD_ISOLATED)?;
                    for s in body {
                        write!(f, "\n    {}", s)?;
                    }
                    write!(f, "\n}}")
                }
            }
            StepKind::IsolatedInheritEnv { keys } => {
                // Deliberately the prelude spelling: the node only ever
                // renders nested inside ISOLATED Display, where readers
                // see the enclosing block for what it is.
                write!(f, "{} [{}]", KEYWORD_INHERIT_ENV, keys.join(", "))
            }
            StepKind::RemoteBlock {
                target,
                vars,
                env,
                body,
            } => {
                let mut entries: Vec<String> = vars.iter().map(|v| sigil_var(v)).collect();
                entries.extend(env.iter().map(|e| format!("env:{e}")));
                if entries.is_empty() {
                    write!(f, "{} {target} {{", KEYWORD_REMOTE)?;
                } else {
                    write!(f, "{} {target} [{}] {{", KEYWORD_REMOTE, entries.join(", "))?;
                }
                for s in body {
                    write!(f, "\n    {}", s)?;
                }
                write!(f, "\n}}")
            }
            StepKind::FuncDef {
                name,
                params,
                return_type,
                is_async,
                body,
                docs,
            } => {
                // Doc blocks render back as `#` lines so Display
                // reparses to identical docs (first line is the
                // summary, the rest follow verbatim).
                if let Some((_, full)) = docs {
                    for doc_line in full.split('\n') {
                        writeln!(f, "# {doc_line}")?;
                    }
                }
                let ps: Vec<String> = params
                    .iter()
                    .map(|param| {
                        format!(
                            "{}{}: {}",
                            sigil_var(&param.name),
                            if param.optional { "?" } else { "" },
                            param.type_spelling
                        )
                    })
                    .collect();
                if *is_async {
                    write!(
                        f,
                        "{} {} {}({}): {} {{",
                        KEYWORD_ASYNC,
                        KEYWORD_FUNC,
                        name,
                        ps.join(", "),
                        return_type
                    )?;
                } else {
                    write!(
                        f,
                        "{} {}({}): {} {{",
                        KEYWORD_FUNC,
                        name,
                        ps.join(", "),
                        return_type
                    )?;
                }
                for s in body {
                    write!(f, "\n    {}", s)?;
                }
                write!(f, "\n}}")
            }
            StepKind::Call { name, args } => {
                let ps: Vec<String> = args.iter().map(|a| format!("{}", a)).collect();
                write!(f, "{}({})", name, ps.join(", "))
            }
            StepKind::ImportFile { path, alias } => {
                write!(f, "{} [\"{}\" AS {}]", KEYWORD_IMPORT, path, alias)
            }
            StepKind::ImportFuncs {
                path,
                alias,
                func_names,
                type_names,
            } => {
                // Modules-only self-import markers round-trip as the
                // directive that produced them (`IMPORT [MOD]`), never
                // the harvest shape (which needs at least one name).
                if alias.is_none() && func_names.is_empty() && type_names.is_empty() {
                    write!(f, "{KEYWORD_IMPORT} [{path}]")?;
                    return Ok(());
                }
                let mut parts: Vec<String> = Vec::new();
                for t in type_names {
                    parts.push(format!("{KEYWORD_TYPE} {t}"));
                }
                for n in func_names {
                    parts.push(n.clone());
                }
                match alias {
                    Some(alias) => write!(
                        f,
                        "{} [[{} FROM \"{}\" AS {}]]",
                        KEYWORD_IMPORT,
                        parts.join(", "),
                        path,
                        alias
                    ),
                    None => write!(
                        f,
                        "{} [[{} FROM \"{}\"]]",
                        KEYWORD_IMPORT,
                        parts.join(", "),
                        path
                    ),
                }
            }
            StepKind::Return { expr, is_bare } => {
                if *is_bare {
                    write!(f, "{KEYWORD_RETURN}")
                } else {
                    write!(f, "{} {}", KEYWORD_RETURN, expr)
                }
            }
            StepKind::TypeAlias { name, target } => {
                write!(f, "{} {} = {}", KEYWORD_TYPE, name, target)
            }
            StepKind::While { cond, body } => {
                write!(f, "{} {} {{", KEYWORD_WHILE, cond)?;
                for s in body {
                    write!(f, "\n    {}", s)?;
                }
                write!(f, "\n}}")
            }
            StepKind::Break => write!(f, "{KEYWORD_BREAK}"),
            StepKind::Continue => write!(f, "{KEYWORD_CONTINUE}"),
        }
    }
}

/// One lowered instruction token: a positional argument, or a pre-split
/// `KEY=value` assignment from the unified grammar rule. Assignments reach
/// ENV/EXPAND lowerings intact; every other command sees them collapsed to
/// canonical `key=value` text (see `lower_instruction_pair`).
#[derive(Debug)]
pub(crate) enum InsToken {
    Pos(Arg),
    Assign(String, Arg),
}

pub(crate) fn lower_env_tokens(ctx: &SpanContext, tokens: Vec<InsToken>) -> ParseResult<StepKind> {
    if tokens.is_empty() {
        return Err(ParseError::from_diagnostic(
            ParseErrorKind::Validation {
                command: KEYWORD_ENV.to_string(),
            },
            dsl_diag::env_requires_assignment(),
            ctx,
        ));
    }
    match tokens.as_slice() {
        [InsToken::Assign(key, value)] => {
            // `--`-led keys never define environment variables: flags
            // keep their literal reading, so fail closed instead of
            // silently storing `--k`.
            if key.starts_with("--") {
                return Err(ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_ENV.to_string(),
                    },
                    dsl_diag::env_bad_format(),
                    ctx,
                ));
            }
            // Same KEY=value check the ENV lower applies on the
            // `lower_command` path, over the joined assignment form.
            if crate::command::split_assignment(&format!("{key}={}", value.render()))
                .map_err(|e| {
                    ParseError::from_diagnostic(
                        ParseErrorKind::Validation {
                            command: KEYWORD_ENV.to_string(),
                        },
                        dsl_diag::env_assignment_error(e),
                        ctx,
                    )
                })?
                .is_none()
            {
                return Err(ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_ENV.to_string(),
                    },
                    dsl_diag::env_bad_format(),
                    ctx,
                ));
            }
            Ok(StepKind::Env {
                key: key.clone(),
                value: value.clone(),
            })
        }
        [InsToken::Pos(Arg::String(text, _))] => match crate::command::split_assignment(text)
            .map_err(|e| {
                ParseError::from_diagnostic(
                    ParseErrorKind::Validation {
                        command: KEYWORD_ENV.to_string(),
                    },
                    dsl_diag::env_assignment_error(e),
                    ctx,
                )
            })? {
            Some((key, value)) => {
                // Same `--` reservation as the assignment arm: a lone
                // `--k=v` positional never becomes an env var.
                if key.starts_with("--") {
                    return Err(ParseError::from_diagnostic(
                        ParseErrorKind::Validation {
                            command: KEYWORD_ENV.to_string(),
                        },
                        dsl_diag::env_bad_format(),
                        ctx,
                    ));
                }
                Ok(StepKind::Env { key, value })
            }
            None => Err(ParseError::from_diagnostic(
                ParseErrorKind::Validation {
                    command: KEYWORD_ENV.to_string(),
                },
                dsl_diag::env_bad_format(),
                ctx,
            )),
        },
        _ => Err(ParseError::from_diagnostic(
            ParseErrorKind::Validation {
                command: KEYWORD_ENV.to_string(),
            },
            dsl_diag::env_bad_format(),
            ctx,
        )),
    }
}

/// Parser-direct `EXPAND` lowering: positional tokens are the optional path,
/// assignments are overrides. Split quoted values can never masquerade as
/// extra paths : tokenize time already proved they are one value.
pub(crate) fn lower_expand_tokens(
    ctx: &SpanContext,
    tokens: Vec<InsToken>,
) -> ParseResult<StepKind> {
    let mut path = None;
    let mut overrides = Vec::new();
    for token in tokens {
        match token {
            InsToken::Assign(key, value) => {
                if key.is_empty() {
                    return Err(ParseError::from_diagnostic(
                        ParseErrorKind::Validation {
                            command: KEYWORD_EXPAND.to_string(),
                        },
                        dsl_diag::expand_bad_override(),
                        ctx,
                    ));
                }
                overrides.push((key, value));
            }
            InsToken::Pos(arg) => match &arg {
                Arg::String(text, quoted) if !quoted && text.contains('=') => {
                    let Some((key, value)) =
                        crate::command::split_assignment(text).map_err(|e| {
                            ParseError::from_diagnostic(
                                ParseErrorKind::Validation {
                                    command: KEYWORD_EXPAND.to_string(),
                                },
                                dsl_diag::expand_assignment_error(e),
                                ctx,
                            )
                        })?
                    else {
                        return Err(ParseError::from_diagnostic(
                            ParseErrorKind::Validation {
                                command: KEYWORD_EXPAND.to_string(),
                            },
                            dsl_diag::expand_bad_override(),
                            ctx,
                        ));
                    };
                    overrides.push((key, value));
                }
                _ => {
                    if path.is_none() {
                        // Path-typed positional, checked like every other
                        // `lower_command` path arg (literals always pass;
                        // resolution stays runtime).
                        ArgType::Path.check_arg(&arg).map_err(|e| {
                            ParseError::from_diagnostic(
                                ParseErrorKind::Validation {
                                    command: KEYWORD_EXPAND.to_string(),
                                },
                                dsl_diag::expand_path_error(e),
                                ctx,
                            )
                        })?;
                        path = Some(arg);
                    } else {
                        return Err(ParseError::from_diagnostic(
                            ParseErrorKind::Validation {
                                command: KEYWORD_EXPAND.to_string(),
                            },
                            dsl_diag::expand_extra_path(),
                            ctx,
                        ));
                    }
                }
            },
        }
    }
    Ok(StepKind::Expand { path, overrides })
}

/// Wrapper-shared validators, promoted verbatim from the retired pest
/// backend, so every parse entry point enforces identical bodies.
/// Pure outcome logic over [`StepKind`]: contexts only feed error spans.
#[derive(Default)]
pub(crate) struct IoBindingSet {
    stdin: Option<IoBinding>,
    stdout: Option<IoBinding>,
    stderr: Option<IoBinding>,
    tty: Option<IoBinding>,
    rows: Option<IoBinding>,
    cols: Option<IoBinding>,
}

impl IoBindingSet {
    pub(crate) fn insert(&mut self, binding: IoBinding) {
        match binding.stream {
            IoStream::Stdin => self.stdin = Some(binding),
            IoStream::Stdout => self.stdout = Some(binding),
            IoStream::Stderr => self.stderr = Some(binding),
            IoStream::Tty => self.tty = Some(binding),
            IoStream::Rows(_) => self.rows = Some(binding),
            IoStream::Cols(_) => self.cols = Some(binding),
        }
    }

    pub(crate) fn into_vec(self) -> Vec<IoBinding> {
        let mut out = Vec::new();
        if let Some(binding) = self.stdin {
            out.push(binding);
        }
        if let Some(binding) = self.stdout {
            out.push(binding);
        }
        if let Some(binding) = self.stderr {
            out.push(binding);
        }
        if let Some(binding) = self.tty {
            out.push(binding);
        }
        if let Some(binding) = self.rows {
            out.push(binding);
        }
        if let Some(binding) = self.cols {
            out.push(binding);
        }
        out
    }
}

pub(crate) fn merge_bindings(defaults: &[IoBinding], overrides: &[IoBinding]) -> Vec<IoBinding> {
    let mut set = IoBindingSet::default();
    for binding in defaults {
        set.insert(binding.clone());
    }
    for binding in overrides {
        set.insert(binding.clone());
    }
    set.into_vec()
}

pub(crate) fn and_guard_exprs(
    left: Option<GuardExpr>,
    right: Option<GuardExpr>,
) -> Option<GuardExpr> {
    match (left, right) {
        (None, None) => None,
        (Some(expr), None) | (None, Some(expr)) => Some(expr),
        (Some(lhs), Some(rhs)) => Some(GuardExpr::all(vec![lhs, rhs])),
    }
}

pub(crate) fn has_stdout_pipe(bindings: &[IoBinding]) -> bool {
    bindings
        .iter()
        .any(|b| b.stream == IoStream::Stdout && b.pipe.is_some())
}

/// Reject async machinery inside a capture body: background tasks are
/// captured via `LET $o: STRING = AWAIT $t`, never inline.
pub(crate) fn reject_async_in_capture(ctx: &SpanContext, kind: &StepKind) -> ParseResult<()> {
    let bad = match kind {
        StepKind::AsyncBlock { .. }
        | StepKind::Bind {
            rhs: BindRhs::Async(_) | BindRhs::Await { .. },
            ..
        }
        | StepKind::Await { .. }
        | StepKind::Cancel { .. } => true,
        _ => {
            let mut bad = false;
            kind.walk_child_kinds(&mut |child| {
                bad = bad || reject_async_in_capture(ctx, child).is_err();
            });
            bad
        }
    };
    if bad {
        return Err(ParseError::from_diagnostic(
            ParseErrorKind::Structural {
                rule: KEYWORD_LET.to_lowercase(),
            },
            dsl_diag::let_capture_async(),
            ctx,
        ));
    }
    Ok(())
}

/// Reject `WITH_IO [stdout=$var]` anywhere inside a capture body: the
/// capture sink owns stdout.
pub(crate) fn reject_pipe_stdout_in_capture(ctx: &SpanContext, kind: &StepKind) -> ParseResult<()> {
    if let StepKind::WithIo { bindings, .. } = kind
        && has_stdout_pipe(bindings)
    {
        return Err(ParseError::from_diagnostic(
            ParseErrorKind::Structural {
                rule: KEYWORD_LET.to_lowercase(),
            },
            dsl_diag::let_capture_pipe_stdout(),
            ctx,
        ));
    }
    let mut result = Ok(());
    kind.walk_child_kinds(&mut |child| {
        if result.is_ok() {
            result = reject_pipe_stdout_in_capture(ctx, child);
        }
    });
    result
}

/// Rewrite prelude-shaped `INHERIT_ENV` nodes anywhere inside an `ISOLATED`
/// body into `IsolatedInheritEnv`: the nested allowlist reads the isolated
/// snapshot, never the host.
pub(crate) fn rewrite_isolated_inherit(body: &mut [Step]) {
    for step in body {
        rewrite_isolated_inherit_kind(&mut step.kind);
    }
}

/// Single-kind half of [`rewrite_isolated_inherit`]: rewrite the node
/// itself, then recurse through whatever it contains (`WITH_IO` wraps and
/// captures hold one kind; loop/if bodies hold steps).
pub(crate) fn rewrite_isolated_inherit_kind(kind: &mut StepKind) {
    if let StepKind::InheritEnv { keys } = kind {
        *kind = StepKind::IsolatedInheritEnv { keys: keys.clone() };
    }
    match kind {
        StepKind::For { body, .. }
        | StepKind::While { body, .. }
        | StepKind::Timeout { body, .. }
        | StepKind::Fail { body, .. }
        | StepKind::Isolated { body }
        | StepKind::AsyncBlock { body } => rewrite_isolated_inherit(body),
        StepKind::Bind {
            rhs: BindRhs::Async(body),
            ..
        } => rewrite_isolated_inherit(body),
        StepKind::If {
            then_body,
            else_ifs,
            else_body,
            ..
        } => {
            rewrite_isolated_inherit(then_body);
            for (_, branch) in else_ifs {
                rewrite_isolated_inherit(branch);
            }
            if let Some(else_body) = else_body {
                rewrite_isolated_inherit(else_body);
            }
        }
        StepKind::Switch {
            cases,
            default_body,
            ..
        } => {
            for (_, branch) in cases {
                rewrite_isolated_inherit(branch);
            }
            if let Some(default_body) = default_body {
                rewrite_isolated_inherit(default_body);
            }
        }
        StepKind::WithIo { cmd, .. } => {
            rewrite_isolated_inherit_kind(cmd);
        }
        StepKind::Bind {
            rhs: BindRhs::Capture(cmd),
            ..
        } => {
            rewrite_isolated_inherit_kind(cmd);
        }
        _ => {}
    }
}

pub(crate) fn contains_inherit_env(kind: &StepKind) -> bool {
    if matches!(kind, StepKind::InheritEnv { .. }) {
        return true;
    }
    let mut found = false;
    kind.walk_child_kinds(&mut |child| {
        found = found || contains_inherit_env(child);
    });
    found
}

/// Reject an `INHERIT_ENV` nested anywhere inside another command: the
/// prelude directive only reads at statement level (and, rewritten,
/// inside `ISOLATED` bodies, which never reach here).
pub(crate) fn reject_nested_inherit_env(ctx: &SpanContext, kind: &StepKind) -> ParseResult<()> {
    if contains_inherit_env(kind) {
        return Err(ParseError::from_diagnostic(
            ParseErrorKind::Structural {
                rule: KEYWORD_INHERIT_ENV.to_lowercase(),
            },
            dsl_diag::nested_inherit_env(),
            ctx,
        ));
    }
    Ok(())
}

pub(crate) fn check_tty_wrapping(
    bindings: &[IoBinding],
    cmd: Option<&StepKind>,
    span: &SpanContext,
) -> ParseResult<()> {
    let has_tty = bindings.iter().any(|b| matches!(b.stream, IoStream::Tty));
    let has_geometry = bindings
        .iter()
        .any(|b| matches!(b.stream, IoStream::Rows(_) | IoStream::Cols(_)));
    if has_geometry && !has_tty {
        return Err(ParseError::from_diagnostic(
            ParseErrorKind::Structural {
                rule: KEYWORD_WITH_IO.to_lowercase(),
            },
            dsl_diag::tty_geometry_without_tty(),
            span,
        ));
    }
    if !has_tty {
        return Ok(());
    }
    if bindings
        .iter()
        .any(|b| matches!(b.stream, IoStream::Stderr))
    {
        return Err(ParseError::from_diagnostic(
            ParseErrorKind::Structural {
                rule: KEYWORD_WITH_IO.to_lowercase(),
            },
            dsl_diag::tty_with_stderr(),
            span,
        ));
    }
    match cmd {
        Some(StepKind::Run(_) | StepKind::RunExec { .. }) | None => Ok(()),
        Some(_) => Err(ParseError::from_diagnostic(
            ParseErrorKind::Structural {
                rule: KEYWORD_WITH_IO.to_lowercase(),
            },
            dsl_diag::tty_wraps_non_run(),
            span,
        )),
    }
}

/// Reject `WITH_IO` steps directly inside an `ASYNC` body: pipe wiring
/// belongs outside the task (`WITH_IO [...] ASYNC ...`), never inside.
pub(crate) fn reject_with_io_in_async(ctx: &SpanContext, body: &[Step]) -> ParseResult<()> {
    for step in body {
        if matches!(&step.kind, StepKind::WithIo { .. }) {
            return Err(ParseError::from_diagnostic(
                ParseErrorKind::Structural {
                    rule: KEYWORD_ASYNC.to_lowercase(),
                },
                dsl_diag::with_io_in_async(),
                ctx,
            ));
        }
    }
    Ok(())
}

/// Validate `EXPORT` names at end of parse. Forward references are
/// allowed (EXPORT may precede its FUNCs, TYPEs, and CONSTs), so this
/// runs against the completed top-level scope. Bare names must match
/// a top-level `FUNC`; qualified `MOD::NAME` names must match a known
/// module member (opaque modules skip the member check; the runtime
/// registry resolves them or fails serving). `EXPORT CONST` names must
/// match a top-level `CONST` binding, or forward one with a qualified
/// `$ALIAS::NAME` naming a visible import (same gate as func
/// re-exports; existence resolves where the import loads, since parse
/// performs no IO). `LET` bindings never satisfy an export.
/// Duplicates are rejected at the EXPORT site. Promoted
/// verbatim (the pest finish pass delegates).
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_exports(
    ctx: &SpanContext,
    exports: &super::parser::Exports,
    top: &HashSet<String>,
    top_types: &HashSet<String>,
    top_consts: &HashSet<String>,
    modules: &ModuleTable,
    top_imports: &[String],
) -> ParseResult<()> {
    for name in &exports.funcs {
        let valid = match crate::constants::split_qualified(name) {
            None => top.contains(name),
            Some((module, base)) if module == crate::constants::SCRIPT_MODULE_NAME => {
                top.contains(base)
            }
            Some((module, _base)) => match modules.modules.get(module) {
                None => {
                    // File-import aliases (#115) never enter the module
                    // table: a re-export names an imported function for
                    // the entry's own tool surface. The alias must be a
                    // visible import; whether the file actually exports
                    // the name is checked where the import loads (closure
                    // validation, then serving), since parse performs no
                    // IO. Anything else is an unknown module.
                    top_imports.iter().any(|m| m == module)
                }
                Some(None) => true,
                Some(Some(funcs)) => funcs.func_names.contains(_base),
            },
        };
        if !valid {
            return Err(ParseError::from_diagnostic(
                ParseErrorKind::Validation {
                    command: crate::constants::KEYWORD_EXPORT.to_string(),
                },
                dsl_diag::export_unknown_func(name),
                ctx,
            ));
        }
    }
    for name in &exports.types {
        // `EXPORT TYPE` names the alias bare. Qualified `ALIAS::TYPE`
        // is rejected here instead of stranding a reader later: no
        // downstream path serves it (MCP takes bare only, closure
        // validation matches top-level TYPEs in the file, harvests
        // address bare names). Bare re-exports of imported types
        // (whole-file types land bare) defer when the file has
        // imports, so `EXPORT PERSON` after `IMPORT ["lib" AS LIB]`
        // can promote the imported type.
        if crate::constants::split_qualified(name).is_some() {
            return Err(ParseError::from_diagnostic(
                ParseErrorKind::Validation {
                    command: crate::constants::KEYWORD_EXPORT.to_string(),
                },
                dsl_diag::export_type_qualified(name),
                ctx,
            ));
        }
        if !top_types.contains(name) && top_imports.is_empty() {
            return Err(ParseError::from_diagnostic(
                ParseErrorKind::Validation {
                    command: crate::constants::KEYWORD_EXPORT.to_string(),
                },
                dsl_diag::export_unknown_type(name),
                ctx,
            ));
        }
    }
    for name in &exports.consts {
        // `CONST` exports name the binding with `$`, exactly like a
        // read (`EXPORT CONST $N`): the binding must be a top-level
        // `CONST` in this file. `LET` bindings never satisfy an export,
        // even when the spelling matches.
        // Qualified `$ALIAS::NAME` forwards re-export an imported
        // file's `CONST` under this file's alias (same gate as func
        // re-exports): the alias must be a visible import here, and
        // whether the target file exports the name is checked where
        // the import loads (closure validation, then serving), since
        // parse performs no IO. `SCRIPT::` is not a `CONST`
        // namespace (local `CONST`s always read through `$`), so it is
        // rejected here instead of stranding a reader later.
        let valid = match crate::constants::split_qualified(name) {
            None => top_consts.contains(name),
            Some((module, _)) if module == crate::constants::SCRIPT_MODULE_NAME => false,
            Some((module, _base)) => top_imports.iter().any(|m| m == module),
        };
        if !valid {
            let diag = match crate::constants::split_qualified(name) {
                Some((module, _)) if module == crate::constants::SCRIPT_MODULE_NAME => {
                    dsl_diag::export_const_script_namespace(name)
                }
                Some((module, _)) => dsl_diag::export_const_unknown_alias(name, module),
                None => dsl_diag::export_const_unknown(name),
            };
            return Err(ParseError::from_diagnostic(
                ParseErrorKind::Validation {
                    command: crate::constants::KEYWORD_EXPORT.to_string(),
                },
                diag,
                ctx,
            ));
        }
    }
    Ok(())
}

/// REMOTE whole-script validators and body-symbol collectors,
/// promoted verbatim from the pest backend (which delegates) so both
/// parse pathways enforce identical blocks.
/// Reject `COPY --from-host` / `--to-host` outside `REMOTE` bodies.
/// Transfer declarations only mean something where a session hoists them;
/// anywhere else they would silently behave as local copies.
pub(crate) fn validate_remote_copy_placement(steps: &[Step], ctx: &SpanContext) -> ParseResult<()> {
    fn visit_kind(kind: &StepKind, in_remote: bool, ctx: &SpanContext) -> ParseResult<()> {
        if let StepKind::Copy {
            from_host, to_host, ..
        } = kind
            && (*from_host || *to_host)
            && !in_remote
        {
            return Err(ParseError::from_diagnostic(
                ParseErrorKind::Structural {
                    rule: KEYWORD_COPY.to_lowercase(),
                },
                dsl_diag::copy_host_outside_remote(),
                ctx,
            ));
        }
        let child_remote = in_remote || matches!(kind, StepKind::RemoteBlock { .. });
        let mut result = Ok(());
        kind.walk_child_kinds(&mut |child| {
            if result.is_ok() {
                result = visit_kind(child, child_remote, ctx);
            }
        });
        result
    }
    for step in steps {
        visit_kind(&step.kind, false, ctx)?;
    }
    Ok(())
}

/// True when any step in the slice (transitively, through nested bodies)
/// is a `REMOTE` block. `REMOTE` blocks never nest: the inner block would
/// have no session, no inventory, and no defined sync boundary.
pub(crate) fn contains_remote_block(steps: &[Step]) -> bool {
    steps.iter().any(|step| contains_remote_kind(&step.kind))
}

pub(crate) fn contains_remote_kind(kind: &StepKind) -> bool {
    if matches!(kind, StepKind::RemoteBlock { .. }) {
        return true;
    }
    let mut found = false;
    kind.walk_child_kinds(&mut |child| {
        found = found || contains_remote_kind(child);
    });
    found
}

/// Collect transitively defined `FUNC` names and invoked call names from a
/// `REMOTE` body. Statement calls, expression calls (including compiled
/// math ops and inline blocks), and calls nested in any sub-body are all
/// covered through the uniform [`StepKind`] walkers. Only user-defined
/// `SCRIPT` symbols matter downstream: qualified module calls pass through.
pub(crate) fn collect_remote_body_symbols(
    steps: &[Step],
    defs: &mut HashSet<String>,
    calls: &mut Vec<String>,
) {
    for step in steps {
        collect_remote_kind_symbols(&step.kind, defs, calls);
    }
}

pub(crate) fn collect_remote_kind_symbols(
    kind: &StepKind,
    defs: &mut HashSet<String>,
    calls: &mut Vec<String>,
) {
    if let StepKind::FuncDef { name, .. } = kind {
        defs.insert(name.clone());
    }
    if let StepKind::Call { name, .. } = kind {
        calls.push(name.clone());
    }
    kind.walk_step_exprs(&mut |expr| match expr {
        Expr::Call { name, .. } => calls.push(name.clone()),
        Expr::CompiledMath(ops) => {
            for op in ops {
                if let MathOp::Call { name, .. } = op {
                    calls.push(name.clone());
                }
            }
        }
        Expr::Block(steps) => collect_remote_body_symbols(steps, defs, calls),
        _ => {}
    });
}

/// Expression lowering core, promoted verbatim from the retired pest
/// backend: folding constructors, RPN compilation, boundary rejection,
/// and numeric classification. The parser calls
/// these directly, so folding and overflow behavior are single-sourced.
/// Reject a staged `UnsignedIntBoundary` in any position where unary `-`
/// cannot consume it (every compound constructor calls this on children).
/// Expression lowering core (promoted verbatim from the retired pest
/// backend): operates on `Expr`, never on token pairs.
pub(crate) fn reject_boundary(ctx: &SpanContext, expr: &Expr) -> ParseResult<()> {
    if matches!(expr, Expr::UnsignedIntBoundary(_)) {
        return Err(ParseError::from_diagnostic(
            ParseErrorKind::Structural {
                rule: "expr".to_string(),
            },
            dsl_diag::int_boundary_overflow(),
            ctx,
        ));
    }
    Ok(())
}

/// Apply unary `-`: fold literals, consume the `i64::MIN` boundary, else
/// compile to RPN `Neg` (or AST `0 - x` fallback for non-math operands).
/// Shared with the v2 backend.
pub(crate) fn apply_unary_neg(ctx: &SpanContext, expr: Expr) -> ParseResult<Expr> {
    match expr {
        Expr::Literal(v) => match (v.as_i64(), v.as_f64()) {
            (Some(n), _) => match n.checked_neg() {
                Some(neg) => Ok(Expr::Literal(Value::int(neg))),
                None => Ok(Expr::CompiledMath(vec![MathOp::PushConst(v), MathOp::Neg])),
            },
            (None, Some(f)) => Ok(Expr::Literal(Value::float(-f))),
            (None, None) => {
                let other = Expr::Literal(v);
                if let Some(mut ops) = expr_to_rpn(&other) {
                    ops.push(MathOp::Neg);
                    Ok(Expr::CompiledMath(ops))
                } else {
                    // Non-math operand (list/map/logical): `0 - x` evaluates via
                    // the shared arithmetic helper to a runtime Type Error.
                    Ok(Expr::Arithmetic {
                        op: ArithOp::Sub,
                        left: Box::new(Expr::Literal(Value::int(0))),
                        right: Box::new(other),
                    })
                }
            }
        },
        Expr::UnsignedIntBoundary(n) => {
            if n == i64::MAX as u64 + 1 {
                Ok(Expr::Literal(Value::int(i64::MIN)))
            } else {
                Err(ParseError::from_diagnostic(
                    ParseErrorKind::Structural {
                        rule: "expr".to_string(),
                    },
                    dsl_diag::int_overflow(n),
                    ctx,
                ))
            }
        }
        other => {
            if let Some(mut ops) = expr_to_rpn(&other) {
                ops.push(MathOp::Neg);
                Ok(Expr::CompiledMath(ops))
            } else {
                // Non-math operand (list/map/logical): `0 - x` evaluates via
                // the shared arithmetic helper to a runtime Type Error.
                Ok(Expr::Arithmetic {
                    op: ArithOp::Sub,
                    left: Box::new(Expr::Literal(Value::int(0))),
                    right: Box::new(other),
                })
            }
        }
    }
}

/// Try parse-time constant folding for binary arithmetic/comparison.
/// Returns `Some(literal)` on success, `None` when not both literals or
/// when the op would error at runtime (div-zero/overflow/non-finite:
/// leave for the RPN evaluator so the error surfaces at runtime).
fn try_fold_arith(op: ArithOp, left: &Expr, right: &Expr) -> Option<Expr> {
    let (Expr::Literal(lv), Expr::Literal(rv)) = (left, right) else {
        return None;
    };
    fold_arith_values(op, lv, rv).map(Expr::Literal)
}

fn fold_arith_values(op: ArithOp, left: &Value, right: &Value) -> Option<Value> {
    match (left.as_i64(), right.as_i64()) {
        (Some(a), Some(b)) => {
            let v = match op {
                ArithOp::Add => a.checked_add(b)?,
                ArithOp::Sub => a.checked_sub(b)?,
                ArithOp::Mul => a.checked_mul(b)?,
                ArithOp::Div => a.checked_div(b)?,
                ArithOp::Mod => a.checked_rem(b)?,
            };
            Some(Value::int(v))
        }
        _ => {
            let (af, bf) = (as_f64(left)?, as_f64(right)?);
            fold_float(op, af, bf)
        }
    }
}

fn fold_float(op: ArithOp, a: f64, b: f64) -> Option<Value> {
    if !a.is_finite() || !b.is_finite() {
        return None;
    }
    let v = match op {
        ArithOp::Add => a + b,
        ArithOp::Sub => a - b,
        ArithOp::Mul => a * b,
        ArithOp::Div => {
            if b == 0.0 {
                return None;
            }
            a / b
        }
        // Modulo is INT only: never fold a float remainder. The
        // unfolded RPN reaches the static INT rule, which rejects.
        ArithOp::Mod => return None,
    };
    if v.is_finite() {
        Some(Value::float(v))
    } else {
        None
    }
}

fn try_fold_compare(op: CompareOp, left: &Expr, right: &Expr) -> Option<Expr> {
    let (Expr::Literal(lv), Expr::Literal(rv)) = (left, right) else {
        return None;
    };
    match (lv.as_i64(), rv.as_i64()) {
        (Some(a), Some(b)) => {
            let r = match op {
                CompareOp::Eq => a == b,
                CompareOp::Ne => a != b,
                CompareOp::Lt => a < b,
                CompareOp::Le => a <= b,
                CompareOp::Gt => a > b,
                CompareOp::Ge => a >= b,
            };
            Some(Expr::Literal(Value::bool(r)))
        }
        _ => {
            if let (Some(a), Some(b)) = (lv.as_bool(), rv.as_bool()) {
                return match op {
                    CompareOp::Eq => Some(Expr::Literal(Value::bool(a == b))),
                    CompareOp::Ne => Some(Expr::Literal(Value::bool(a != b))),
                    _ => None,
                };
            }
            let (af, bf) = (as_f64(lv)?, as_f64(rv)?);
            let r = match op {
                CompareOp::Eq => af == bf,
                CompareOp::Ne => af != bf,
                CompareOp::Lt => af < bf,
                CompareOp::Le => af <= bf,
                CompareOp::Gt => af > bf,
                CompareOp::Ge => af >= bf,
            };
            Some(Expr::Literal(Value::bool(r)))
        }
    }
}

fn as_f64(v: &Value) -> Option<f64> {
    if let Some(n) = v.as_i64() {
        return Some(n as f64);
    }
    match v.as_f64() {
        Some(f) if f.is_finite() => Some(f),
        _ => None,
    }
}

/// Shared with the v2 backend: fold, compile to RPN, or keep the AST node.
pub(crate) fn make_arith(
    ctx: &SpanContext,
    op: ArithOp,
    left: Expr,
    right: Expr,
) -> ParseResult<Expr> {
    reject_boundary(ctx, &left)?;
    reject_boundary(ctx, &right)?;
    if let Some(folded) = try_fold_arith(op, &left, &right) {
        return Ok(folded);
    }
    if let (Some(mut lops), Some(mut rops)) = (expr_to_rpn(&left), expr_to_rpn(&right)) {
        lops.append(&mut rops);
        lops.push(match op {
            ArithOp::Add => MathOp::Add,
            ArithOp::Sub => MathOp::Sub,
            ArithOp::Mul => MathOp::Mul,
            ArithOp::Div => MathOp::Div,
            ArithOp::Mod => MathOp::Mod,
        });
        return Ok(Expr::CompiledMath(lops));
    }
    Ok(Expr::Arithmetic {
        op,
        left: Box::new(left),
        right: Box::new(right),
    })
}

/// Shared with the v2 backend: fold, compile to RPN, or keep the AST node.
pub(crate) fn make_compare(
    ctx: &SpanContext,
    op: CompareOp,
    left: Expr,
    right: Expr,
) -> ParseResult<Expr> {
    reject_boundary(ctx, &left)?;
    reject_boundary(ctx, &right)?;
    if let Some(folded) = try_fold_compare(op, &left, &right) {
        return Ok(folded);
    }
    if let (Some(mut lops), Some(mut rops)) = (expr_to_rpn(&left), expr_to_rpn(&right)) {
        lops.append(&mut rops);
        lops.push(match op {
            CompareOp::Eq => MathOp::Eq,
            CompareOp::Ne => MathOp::Ne,
            CompareOp::Lt => MathOp::Lt,
            CompareOp::Le => MathOp::Le,
            CompareOp::Gt => MathOp::Gt,
            CompareOp::Ge => MathOp::Ge,
        });
        return Ok(Expr::CompiledMath(lops));
    }
    Ok(Expr::Compare {
        op,
        left: Box::new(left),
        right: Box::new(right),
    })
}

/// Convert an operand subtree to flat RPN. Returns `None` for shapes with
/// no RPN encoding (`Not`/`Logical`/`List`/`Map`/`FreshPipe`/stray boundary): callers
/// fall back to AST nodes evaluated recursively.
/// Shared with the v2 backend.
///
pub(crate) fn expr_to_rpn(expr: &Expr) -> Option<Vec<MathOp>> {
    match expr {
        Expr::Literal(v) => Some(vec![MathOp::PushConst(v.clone())]),
        Expr::Var { name } => Some(vec![MathOp::Load { name: name.clone() }]),
        Expr::ConstRef { alias, name, keys } => Some(vec![MathOp::LoadConstRef {
            alias: alias.clone(),
            name: name.clone(),
            keys: keys.clone(),
        }]),
        Expr::Env(key) => Some(vec![MathOp::LoadEnv(key.clone())]),
        Expr::KeyPath { base, keys } => Some(vec![MathOp::LoadKeyPath {
            base: base.clone(),
            keys: keys.clone(),
        }]),
        Expr::Call { name, args } => {
            let mut ops = Vec::new();
            for arg in args {
                ops.extend(expr_to_rpn(arg)?);
            }
            ops.push(MathOp::Call {
                name: name.clone(),
                arity: args.len(),
            });
            Some(ops)
        }
        Expr::Inspect { name } => Some(vec![MathOp::Inspect { name: name.clone() }]),
        Expr::Arithmetic { op, left, right } => {
            let mut ops = expr_to_rpn(left)?;
            ops.extend(expr_to_rpn(right)?);
            ops.push(match op {
                ArithOp::Add => MathOp::Add,
                ArithOp::Sub => MathOp::Sub,
                ArithOp::Mul => MathOp::Mul,
                ArithOp::Div => MathOp::Div,
                ArithOp::Mod => MathOp::Mod,
            });
            Some(ops)
        }
        Expr::Compare { op, left, right } => {
            let mut ops = expr_to_rpn(left)?;
            ops.extend(expr_to_rpn(right)?);
            ops.push(match op {
                CompareOp::Eq => MathOp::Eq,
                CompareOp::Ne => MathOp::Ne,
                CompareOp::Lt => MathOp::Lt,
                CompareOp::Le => MathOp::Le,
                CompareOp::Gt => MathOp::Gt,
                CompareOp::Ge => MathOp::Ge,
            });
            Some(ops)
        }
        Expr::CompiledMath(ops) => Some(ops.clone()),
        Expr::FreshPipe => None,
        Expr::Not(_) | Expr::Logical { .. } | Expr::List(_) | Expr::Map(_) | Expr::Block(_) => None,
        Expr::UnsignedIntBoundary(_) => None,
    }
}

/// Single owner for the `invalid float literal` wording: the
/// classifier and the token backend's leading-dot rejection share it.
pub(crate) fn invalid_float_literal(text: &str) -> String {
    format!("invalid float literal {text:?}")
}

/// `_`-separator shape gate mirroring the `numeric_literal` rule:
/// digits with single-underscore separators, at most one fraction.
/// A leading dot (`".5"`) carries an empty integer part and is
/// allowed only with a fraction.
pub(crate) fn numeric_shape_ok(text: &str) -> bool {
    let mut parts = text.split('.');
    let int_part = parts.next().unwrap_or("");
    let frac_part = parts.next();
    if parts.next().is_some() {
        return false;
    }
    fn run_ok(s: &str) -> bool {
        !s.is_empty()
            && s.chars().all(|c| c.is_ascii_digit() || c == '_')
            && !s.starts_with('_')
            && !s.ends_with('_')
            && !s.contains("__")
    }
    let int_ok = if int_part.is_empty() {
        frac_part.is_some()
    } else {
        run_ok(int_part)
    };
    int_ok && frac_part.is_none_or(run_ok)
}

/// Pure numeric classification (the token backend gates
/// `_`-separator shape before calling for the bare-word fallback:
/// the classifier strips them, so `1__0` must never reach it as
/// numeric; dot-shaped texts re-check the shape here so a
/// leading-dot attempt fails as `invalid float literal`, never as a
/// silently accepted exponent or stripped separator). Returns the
/// literal, `UnsignedIntBoundary` staging, or the exact pest error
/// text.
pub(crate) fn classify_numeric_text(text: &str) -> Result<Expr, String> {
    let clean = text.replace('_', "");
    if clean.contains('.') {
        if !numeric_shape_ok(text) {
            return Err(invalid_float_literal(text));
        }
        let parsed: f64 = clean.parse().map_err(|_| invalid_float_literal(text))?;
        if !parsed.is_finite() {
            return Err(invalid_float_literal(text));
        }
        return Ok(Expr::Literal(Value::float(parsed)));
    }
    let digits: u64 = clean
        .parse()
        .map_err(|_| format!("integer overflow: {text:?} exceeds i64::MAX"))?;
    if digits <= i64::MAX as u64 {
        Ok(Expr::Literal(Value::int(digits as i64)))
    } else if digits == i64::MAX as u64 + 1 {
        Ok(Expr::UnsignedIntBoundary(digits))
    } else {
        Err(format!("integer overflow: {text:?} exceeds i64::MAX"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{
        format_byte_count, format_duration, parse_byte_count, parse_duration,
        strip_digit_separators,
    };
    use crate::parser::parse_script;

    fn parse_err(script: &str) -> String {
        parse_script(script, lower_command)
            .expect_err("script must fail to parse")
            .to_string()
    }

    #[test]
    fn malformed_with_io_binding_names_the_bad_binding() {
        let err = parse_err("WITH_IO [stdout=discard] ECHO \"test\"\n");
        assert!(err.contains("WITH_IO"), "{err}");
        assert!(!err.contains("unknown command"), "{err}");
        assert!(err.contains("stdout=discard"), "{err}");
        assert!(err.contains("[stdout=$p]"), "{err}");
    }

    #[test]
    fn connect_is_unknown_command() {
        // `CONNECT` left core for the NET plugin: the builtin name no
        // longer resolves. Use `NET_CONNECT` with explicit pipes.
        let err = parse_err("CONNECT 127.0.0.1:8080\n");
        assert!(err.contains("unknown command"), "{err}");
        assert!(err.contains("CONNECT"), "{err}");
    }

    #[test]
    fn listen_is_unknown_command() {
        // `LISTEN` left core for the NET plugin: the builtin name no
        // longer resolves. Use `NET_LISTEN` for a listener handle.
        let err = parse_err("LISTEN 127.0.0.1:8080\n");
        assert!(err.contains("unknown command"), "{err}");
        assert!(err.contains("LISTEN"), "{err}");
    }

    #[test]
    fn await_without_task_variable_points_at_syntax() {
        let err = parse_err("AWAIT ECHO \"test\"\n");
        assert!(err.starts_with("AWAIT"), "{err}");
        assert!(!err.contains("unknown command"), "{err}");
        assert!(err.contains("AWAIT $t"), "{err}");
        assert!(err.contains("ECHO"), "{err}");
    }

    #[test]
    fn bare_let_without_type_points_at_typed_syntax() {
        let err = parse_err("LET $x = 1\n");
        assert!(err.contains("LET requires explicit types"), "{err}");
        assert!(err.contains("LET $var: TYPE = <expr>"), "{err}");
    }

    #[test]
    fn workspace_accepts_all_four_targets_uppercase_only() {
        // WORKSPACE targets are uppercase-only, like every other DSL
        // keyword argument: lowercase spellings are rejected.
        for (spelling, target) in [
            ("SNAPSHOT", WorkspaceTarget::Snapshot),
            ("LOCAL", WorkspaceTarget::Local),
            ("CACHE", WorkspaceTarget::Cache { local: false }),
            ("SYSTEM", WorkspaceTarget::System),
        ] {
            let steps =
                parse_script(&format!("WORKSPACE {spelling}\n"), lower_command).expect("parses");
            assert_eq!(steps.len(), 1);
            assert_eq!(steps[0].kind, StepKind::Workspace(target.clone()));
            assert_eq!(steps[0].kind.to_string(), format!("WORKSPACE {target}"));
        }
        for spelling in ["snapshot", "local", "cache", "system"] {
            let err = parse_err(&format!("WORKSPACE {spelling}\n"));
            assert!(
                err.contains("expected one of SNAPSHOT|LOCAL|CACHE|SYSTEM"),
                "{spelling}: {err}"
            );
        }
        let err = parse_err("WORKSPACE REMOTE\n");
        assert!(
            err.contains("expected one of SNAPSHOT|LOCAL|CACHE|SYSTEM"),
            "{err}"
        );

        // `--local` selects the project-tree cache and round-trips
        // through Display; anywhere else it is rejected.
        let steps = parse_script("WORKSPACE CACHE --local\n", lower_command).expect("parses");
        assert_eq!(
            steps[0].kind,
            StepKind::Workspace(WorkspaceTarget::Cache { local: true })
        );
        assert_eq!(steps[0].kind.to_string(), "WORKSPACE CACHE --local");
        for bad in [
            "WORKSPACE SNAPSHOT --local\n",
            "WORKSPACE LOCAL --local\n",
            "WORKSPACE SYSTEM --local\n",
        ] {
            let err = parse_err(bad);
            assert!(err.contains("--local requires CACHE"), "{bad}: {err}");
        }
    }

    #[test]
    fn archive_unarchive_parse_and_round_trip() {
        let steps = parse_script("ARCHIVE bundle bundle.tar.gz\n", lower_command).expect("parses");
        match &steps[0].kind {
            StepKind::Archive { src, dst, raw } => {
                assert_eq!(src.as_str(), "bundle");
                assert_eq!(dst.as_str(), "bundle.tar.gz");
                assert!(!raw);
            }
            other => panic!("expected Archive, got {other:?}"),
        }
        assert_eq!(
            steps[0].kind.to_string(),
            "ARCHIVE bundle \"bundle.tar.gz\""
        );

        let steps =
            parse_script("ARCHIVE --raw tool.bin tool.tar\n", lower_command).expect("parses");
        assert!(
            matches!(&steps[0].kind, StepKind::Archive { raw: true, .. }),
            "unexpected lowering: {:?}",
            steps[0].kind
        );
        assert_eq!(
            steps[0].kind.to_string(),
            "ARCHIVE --raw \"tool.bin\" \"tool.tar\""
        );

        let steps =
            parse_script("UNARCHIVE pack.tar.gz unpacked\n", lower_command).expect("parses");
        match &steps[0].kind {
            StepKind::Unarchive {
                src,
                dst,
                max_bytes,
            } => {
                assert_eq!(src.as_str(), "pack.tar.gz");
                assert_eq!(dst.as_str(), "unpacked");
                assert_eq!(max_bytes, &None);
            }
            other => panic!("expected Unarchive, got {other:?}"),
        }
        assert_eq!(
            steps[0].kind.to_string(),
            "UNARCHIVE \"pack.tar.gz\" unpacked"
        );

        let steps = parse_script(
            "UNARCHIVE pack.tar.gz unpacked --max-bytes 100_000\n",
            lower_command,
        )
        .expect("parses");
        match &steps[0].kind {
            StepKind::Unarchive {
                src,
                dst,
                max_bytes,
            } => {
                assert_eq!(src.as_str(), "pack.tar.gz");
                assert_eq!(dst.as_str(), "unpacked");
                assert_eq!(max_bytes.as_ref().map(|a| a.as_str()), Some("100_000"));
            }
            other => panic!("expected Unarchive, got {other:?}"),
        }
        assert_eq!(
            steps[0].kind.to_string(),
            "UNARCHIVE --max-bytes \"100_000\" \"pack.tar.gz\" unpacked"
        );

        for script in [
            "ARCHIVE bundle bundle.tar.gz\n",
            "ARCHIVE --raw tool.bin tool.tar\n",
            "UNARCHIVE pack.tar.gz unpacked\n",
            "UNARCHIVE pack.tar.gz unpacked --max-bytes 100_000\n",
        ] {
            let first = parse_script(script, lower_command).expect("parses");
            let rendered = first[0].kind.to_string() + "\n";
            let second = parse_script(&rendered, lower_command).expect("reparses");
            // Quoting is parse provenance (Display normalizes it), so the
            // fixpoint is on rendering, not on full equality.
            assert_eq!(
                second[0].kind.to_string(),
                first[0].kind.to_string(),
                "Display must fixpoint for {script:?}"
            );
        }

        for bad in ["ARCHIVE only-src\n", "ARCHIVE\n", "UNARCHIVE only-src\n"] {
            let err = parse_err(bad);
            assert!(
                err.contains("ARCHIVE") || err.contains("UNARCHIVE"),
                "{bad}: {err}"
            );
        }
    }

    #[test]
    fn copy_from_workspace_selects_source_root() {
        for (spelling, target) in [
            ("SNAPSHOT", WorkspaceTarget::Snapshot),
            ("LOCAL", WorkspaceTarget::Local),
            ("CACHE", WorkspaceTarget::Cache { local: false }),
            ("SYSTEM", WorkspaceTarget::System),
        ] {
            let steps = parse_script(
                &format!("COPY --from-workspace {spelling} a.txt b.txt\n"),
                lower_command,
            )
            .expect("parses");
            assert!(
                matches!(&steps[0].kind, StepKind::Copy { from_workspace: Some(t), .. } if *t == target),
                "unexpected lowering for {spelling}: {:?}",
                steps[0].kind
            );
        }
        // The `=` form carries the value inline on one token: `--`
        // tokens never match `assignment`, so `strip_flags` splits it.
        for script in [
            "COPY --from-workspace=CACHE a.txt b.txt\n",
            "COPY --from-workspace=\"CACHE\" a.txt b.txt\n",
        ] {
            let steps = parse_script(script, lower_command).expect("parses");
            assert!(
                matches!(
                    &steps[0].kind,
                    StepKind::Copy {
                        from_workspace: Some(WorkspaceTarget::Cache { local: false }),
                        ..
                    }
                ),
                "unexpected lowering for {script:?}: {:?}",
                steps[0].kind
            );
        }
        // An absent flag means the build-context default.
        let steps = parse_script("COPY a.txt b.txt\n", lower_command).expect("parses");
        assert!(
            matches!(
                &steps[0].kind,
                StepKind::Copy {
                    from_workspace: None,
                    ..
                }
            ),
            "unexpected lowering: {:?}",
            steps[0].kind
        );
        // Unknown and lowercase values are rejected uppercase-only.
        for bad in ["REMOTE", "local"] {
            let err = parse_err(&format!("COPY --from-workspace {bad} a.txt b.txt\n"));
            assert!(err.contains("unknown workspace source"), "{bad}: {err}");
        }
    }

    #[test]
    fn symlink_from_workspace_selects_source_root() {
        for (spelling, target) in [
            ("SNAPSHOT", WorkspaceTarget::Snapshot),
            ("LOCAL", WorkspaceTarget::Local),
            ("CACHE", WorkspaceTarget::Cache { local: false }),
            ("SYSTEM", WorkspaceTarget::System),
        ] {
            let steps = parse_script(
                &format!("SYMLINK --from-workspace {spelling} a.txt b.txt\n"),
                lower_command,
            )
            .expect("parses");
            assert!(
                matches!(&steps[0].kind, StepKind::Symlink { from_workspace: Some(t), .. } if *t == target),
                "unexpected lowering for {spelling}: {:?}",
                steps[0].kind
            );
            let roundtrip = steps[0].kind.to_string();
            assert!(
                roundtrip.contains("--from-workspace"),
                "display should round-trip the flag: {roundtrip}"
            );
        }
        let steps = parse_script("SYMLINK a.txt b.txt\n", lower_command).expect("parses");
        assert!(
            matches!(
                &steps[0].kind,
                StepKind::Symlink {
                    from_workspace: None,
                    ..
                }
            ),
            "unexpected lowering: {:?}",
            steps[0].kind
        );
        for bad in ["REMOTE", "local"] {
            let err = parse_err(&format!("SYMLINK --from-workspace {bad} a.txt b.txt\n"));
            assert!(err.contains("unknown workspace source"), "{bad}: {err}");
        }
        // The `=` form carries the value inline, like COPY.
        let steps = parse_script(
            "SYMLINK --from-workspace=LOCAL a.txt b.txt\n",
            lower_command,
        )
        .expect("parses");
        assert!(
            matches!(
                &steps[0].kind,
                StepKind::Symlink {
                    from_workspace: Some(WorkspaceTarget::Local),
                    ..
                }
            ),
            "unexpected lowering: {:?}",
            steps[0].kind
        );
    }

    #[test]
    fn dash_dash_equals_tokens_bypass_assignment() {
        // `--` tokens never match `assignment`: flags keep their `=`
        // form as one argument, while other commands see the same text.
        // `ENV` fails closed on `--` keys instead of defining a bogus
        // `--foo` variable; unquoted `--flag` / `--k=v` tails after a
        // value are extra positionals, which `ENV` also rejects.
        for bad in [
            "ENV --foo=bar\n",
            "ENV A=foo --bar\n",
            "ENV A=foo --bar=baz\n",
        ] {
            let err = parse_err(bad);
            assert!(
                err.contains("KEY=value"),
                "expected ENV format failure for {bad:?}, got: {err}"
            );
        }

        let steps = parse_script("RUN echo --foo=bar\n", lower_command).expect("parses");
        let StepKind::Run(cmd) = &steps[0].kind else {
            panic!("expected Run, got {:?}", steps[0].kind);
        };
        assert!(
            cmd.as_str().contains("--foo=bar"),
            "unexpected RUN lowering: {cmd:?}"
        );

        let digest = "08135c1b6349b0e4f894c36221952f0de00e6b4d82f80895abf359755e77103c";
        let steps = parse_script(&format!("ASSERT_EQ --hash={digest} $body\n"), lower_command)
            .expect("parses");
        let StepKind::AssertEq { hash, .. } = &steps[0].kind else {
            panic!("expected AssertEq, got {:?}", steps[0].kind);
        };
        assert_eq!(hash.as_deref(), Some(digest));

        // EXPAND still treats `--k=v` positionals as overrides.
        let steps = parse_script("EXPAND --k=v\n", lower_command).expect("parses");
        let StepKind::Expand { path, overrides } = &steps[0].kind else {
            panic!("expected Expand, got {:?}", steps[0].kind);
        };
        assert!(path.is_none());
        assert_eq!(overrides.len(), 1);
        assert_eq!(overrides[0].0.as_str(), "--k");

        // A `--`-led override after another assignment tokenizes as
        // its own positional instead of gluing into the previous
        // value: the value scanner ends where the flag-like run
        // begins, so the round trip preserves both overrides.
        let steps = parse_script("EXPAND 0=a --=0\n", lower_command).expect("parses");
        let StepKind::Expand { path, overrides } = &steps[0].kind else {
            panic!("expected Expand, got {:?}", steps[0].kind);
        };
        assert!(path.is_none());
        assert_eq!(
            overrides
                .iter()
                .map(|(k, v)| (k.clone(), v.render()))
                .collect::<Vec<_>>(),
            vec![
                ("0".to_string(), "a".to_string()),
                ("--".to_string(), "0".to_string())
            ],
            "trailing double-dash override must not merge into the previous value"
        );
        let roundtrip = steps[0].kind.to_string();
        let again = parse_script(&roundtrip, lower_command).expect("reparses");
        assert_eq!(again[0].kind, steps[0].kind, "expand overrides round-trip");

        // Boundary matrix: every `--`-led shape round-trips through
        // `Display` with strict AST equality; joint `--` inside a
        // value never splits; `//` values travel quoted so the line
        // comment cannot swallow trailing overrides; single-quoted
        // `{{ }}` literals travel single-quoted so they never reparse
        // as active interpolation.
        for script in [
            "EXPAND 0=a --k=0\n",
            "EXPAND 0=a --0=0\n",
            "EXPAND 0=a --='0'\n",
            "EXPAND 0=a --=\"b c\"\n",
            "EXPAND 0=--0\n",
            "EXPAND 0=a--b\n",
            "EXPAND 0= --=0\n",
            "EXPAND 0=\"//a\"\n",
            "EXPAND 0=\"http://example\" 1=c\n",
            "EXPAND --k='{{ $x }}'\n",
            "EXPAND 0=a --='{{ $x }}'\n",
            "EXPAND 0=a --='b c'\n",
            "EXPAND tmpl 0=a --='b c'\n",
            "EXPAND --k='a {{ $x }}'\n",
            "EXPAND --k='C:\\\\foo\\\\{{ $x }}'\n",
            "EXPAND --k='a\\'b {{ $x }}'\n",
            "EXPAND k='a K2=v'\n",
            "EXPAND --k='a K2=v'\n",
            "EXPAND --k= --x=1\n",
        ] {
            let steps = parse_script(script, lower_command).expect("parses");
            let roundtrip = steps[0].kind.to_string();
            let again = parse_script(&roundtrip, lower_command).expect("reparses");
            assert_eq!(
                again[0].kind, steps[0].kind,
                "round-trip {script:?} via {roundtrip:?}"
            );
        }
        // `env:`-led literals never travel bare: `env:FOO` would
        // reparse as a typed read, so the spelling quotes and the
        // values stay strings (content parity, never `Expr`).
        let kind = StepKind::Expand {
            path: None,
            overrides: vec![
                ("0".to_string(), Arg::String("env:FOO".to_string(), false)),
                ("1".to_string(), Arg::String("env:0".to_string(), false)),
            ],
        };
        let rendered = kind.to_string();
        let again = parse_script(&rendered, lower_command).expect("reparses");
        let StepKind::Expand { overrides, .. } = &again[0].kind else {
            panic!("expected Expand, got {:?}", again[0].kind);
        };
        assert_eq!(
            overrides
                .iter()
                .map(|(k, v)| (k.clone(), v.render()))
                .collect::<Vec<_>>(),
            vec![
                ("0".to_string(), "env:FOO".to_string()),
                ("1".to_string(), "env:0".to_string()),
            ],
            "env-led values stay string content via {rendered:?}"
        );
        assert!(
            overrides.iter().all(|(_, v)| matches!(v, Arg::String(..))),
            "env-led values must not mutate into Expr: {overrides:?}"
        );
        // Single-quoted `--` values keep the normal-key reading
        // exactly, literal flag included: `--k` and `k` agree value
        // for value.
        let dash = parse_script("EXPAND --k='{{ $x }}'\n", lower_command).expect("parses");
        let plain = parse_script("EXPAND k='{{ $x }}'\n", lower_command).expect("parses");
        let (
            StepKind::Expand {
                overrides: dash_o, ..
            },
            StepKind::Expand {
                overrides: plain_o, ..
            },
        ) = (&dash[0].kind, &plain[0].kind)
        else {
            panic!("expected Expand");
        };
        assert_eq!(dash_o.len(), 1);
        assert_eq!(dash_o[0].1, plain_o[0].1, "--k and k read identically");
        // Non-`EXPAND` commands keep `--flag=value` positional on
        // both lowerings: the token pathway never mints an
        // assignment for them, so legacy `Arg` lowering agrees.
        for (name, script) in [
            ("MKDIR", "MKDIR --foo=bar\n"),
            ("WORKDIR", "WORKDIR --foo=bar\n"),
            ("ECHO", "ECHO --foo=bar\n"),
        ] {
            let via_tokens = parse_script(script, lower_command).expect("parses");
            let via_legacy = lower_command(name, vec![Arg::String("--foo=bar".to_string(), false)])
                .expect("legacy lowers");
            assert_eq!(
                via_tokens[0].kind, via_legacy,
                "{name} pathways agree on --foo=bar"
            );
        }
        // Composite quotes never classify as one literal on either
        // pathway: `"a"_"b"` starts and ends with a quote but the
        // opener closes early, so the direct lowering leaves the
        // flag unset (like the token pathway's multi-token read).
        assert!(is_single_quoted_raw("\"a\""));
        assert!(is_single_quoted_raw("'a'"));
        assert!(is_single_quoted_raw("\"\"\"a\"\"\""));
        assert!(!is_single_quoted_raw("\"a\"_\"b\""));
        assert!(!is_single_quoted_raw("\"a\"b\""));
        assert!(!is_single_quoted_raw("abc"));
        assert!(!is_single_quoted_raw("\"a\\\""));
        assert!(!is_single_quoted_raw("\"\"\"a\"\"\"\""));
        for key in ["--k", "k"] {
            let lowered = lower_command(
                "EXPAND",
                vec![Arg::String(format!("{key}=\"a\"_\"b\""), false)],
            )
            .expect("direct lowers");
            let StepKind::Expand { overrides, .. } = &lowered else {
                panic!("expected Expand, got {lowered:?}");
            };
            assert_eq!(overrides.len(), 1);
            assert_eq!(overrides[0].0.as_str(), key);
            assert!(
                matches!(&overrides[0].1, Arg::String(_, false)),
                "composite stays unquoted for {key}: {:?}",
                overrides[0].1
            );
            let err = parse_err(&format!("EXPAND {key}=\"a\"_\"b\"\n"));
            assert!(
                err.contains("unexpected text after quoted value"),
                "{key} token path fails like the grammar, got: {err}"
            );
        }
        // Quoted `"--=0"` never triggers the flag break: it joins the
        // `ENV` value across the gap. `Display` quotes the spaced
        // value, so the reparse normalizes the quoted flag (content
        // is the contract here, like every other spaced value).
        let steps = parse_script("ENV A=a \"--=0\"\n", lower_command).expect("parses");
        let StepKind::Env { key, value } = &steps[0].kind else {
            panic!("expected Env, got {:?}", steps[0].kind);
        };
        assert_eq!(key, "A");
        assert_eq!(value.render().as_str(), "a --=0");
        let roundtrip = steps[0].kind.to_string();
        let again = parse_script(&roundtrip, lower_command).expect("reparses");
        let StepKind::Env {
            key: key2,
            value: value2,
        } = &again[0].kind
        else {
            panic!("expected Env, got {:?}", again[0].kind);
        };
        assert_eq!(key2, key);
        assert_eq!(
            value2.render(),
            value.render(),
            "ENV spaced value content round-trips"
        );
    }

    #[test]
    fn expand_trailing_gaps_comments_and_nested_quotes() {
        // Empty `--k=` ends at the whitespace gap: the trailing word
        // stays the EXPAND path instead of folding into the override.
        let steps = parse_script("EXPAND --k= tmpl\n", lower_command).expect("parses");
        let StepKind::Expand { path, overrides } = &steps[0].kind else {
            panic!("expected Expand, got {:?}", steps[0].kind);
        };
        assert!(
            matches!(path, Some(Arg::String(s, false)) if s == "tmpl"),
            "path must survive: {path:?}"
        );
        assert_eq!(overrides.len(), 1, "one override: {overrides:?}");
        assert_eq!(overrides[0].0, "--k");
        assert!(
            matches!(&overrides[0].1, Arg::String(s, false) if s.is_empty()),
            "empty --k= value must stay empty: {:?}",
            overrides[0].1
        );
        let roundtrip = steps[0].kind.to_string();
        let again = parse_script(&roundtrip, lower_command).expect("reparses");
        assert_eq!(
            again[0].kind, steps[0].kind,
            "empty --k= round-trips via {roundtrip:?}"
        );

        let err = parse_err("EXPAND tmpl --k= extra\n");
        assert!(
            err.contains("at most one path"),
            "extra positional must fail, got: {err}"
        );

        for (script, expected_override) in [
            ("EXPAND --k= // comment\n", ""),
            ("EXPAND --k=//comment\n", ""),
            ("EXPAND --k=a//comment\n", "a"),
            ("EXPAND --k='a'//comment\n", "a"),
        ] {
            let steps = parse_script(script, lower_command).expect("parses");
            let StepKind::Expand { overrides, .. } = &steps[0].kind else {
                panic!("expected Expand, got {:?}", steps[0].kind);
            };
            assert_eq!(
                overrides.len(),
                1,
                "unexpected overrides for {script:?}: {overrides:?}"
            );
            assert_eq!(overrides[0].0, "--k");
            assert_eq!(
                overrides[0].1.render(),
                expected_override,
                "comment leaked for {script:?}: {:?}",
                overrides[0].1
            );
            assert!(!overrides[0].1.render().contains("comment"));
        }

        // A backslash before whitespace does not escape the closing
        // quote: both overrides stay separate on the same line.
        for (script, keys) in [
            ("EXPAND k='a\\ ' k2='b'\n", ["k", "k2"]),
            ("EXPAND --k='a\\ ' --x='b'\n", ["--k", "--x"]),
        ] {
            let steps = parse_script(script, lower_command).expect("parses");
            let StepKind::Expand { path, overrides } = &steps[0].kind else {
                panic!("expected Expand, got {:?}", steps[0].kind);
            };
            assert!(path.is_none(), "unexpected path for {script:?}: {path:?}");
            assert_eq!(
                overrides
                    .iter()
                    .map(|(k, _)| k.as_str())
                    .collect::<Vec<_>>(),
                keys,
                "overrides must stay separate for {script:?}: {overrides:?}"
            );
            assert_eq!(overrides[0].1.render(), "a\\ ");
            assert_eq!(overrides[1].1.render(), "b");
        }

        // Nested double-quoted literals inside single quotes keep the
        // literal flag and round-trip as `Arg::String`, never mutating
        // into active `Arg::Parts` interpolation.
        for script in [
            "EXPAND --k='\"hi\" {{ $x }}'\n",
            "EXPAND --k='\"a'b\" {{ $x }}'\n",
        ] {
            let steps = parse_script(script, lower_command).expect("parses");
            let StepKind::Expand { overrides, .. } = &steps[0].kind else {
                panic!("expected Expand, got {:?}", steps[0].kind);
            };
            assert_eq!(overrides.len(), 1);
            assert!(
                matches!(&overrides[0].1, Arg::String(_, true)),
                "literal flag kept for {script:?}: {:?}",
                overrides[0].1
            );
            let roundtrip = steps[0].kind.to_string();
            let again = parse_script(&roundtrip, lower_command).expect("reparses");
            assert_eq!(
                again[0].kind, steps[0].kind,
                "nested quotes round-trip {script:?} via {roundtrip:?}"
            );
        }
    }

    #[test]
    fn expand_malformed_and_trailing_squote_parity() {
        for bad in [
            "ENV K='{a' B='}'\n",
            "ENV K='(a' B=')'\n",
            "EXPAND open='{a' close='}'\n",
            "EXPAND --open='(a' --close=')'\n",
            "ENV K='{ ' B='}'\n",
            "EXPAND open='{ ' close='}'\n",
            "EXPAND --open='( ' --close=')'\n",
            "EXPAND open='{'a'}'\n",
            "EXPAND k='a 'b' c'\n",
            "EXPAND --k='a 'b' c'\n",
            "ENV K='a 'b' c'\n",
        ] {
            let err = parse_err(bad);
            assert!(!err.is_empty(), "expected failure for {bad:?} got empty");
        }
        for bad in [
            "EXPAND k='a'_'b'\n",
            "EXPAND --k='a'_'b'\n",
            "EXPAND --k='unclosed\n",
            "EXPAND k='unclosed\n",
            "ENV A=don't B='ok'\n",
            "ENV A=a 'unclosed B='ok'\n",
            "EXPAND 0=a 'unclosed\n",
            "EXPAND 0=a 'b'_'c'\n",
            "EXPAND 0=a 'unclosed k2='b'\n",
            "EXPAND 0=a 'unclosed k2=' '\n",
        ] {
            let err = parse_err(bad);
            assert!(
                err.contains("malformed single-quoted value") || err.contains("ENV requires"),
                "expected malformed single-quote failure for {bad:?}, got: {err}"
            );
        }

        for (script, expected_key) in [
            ("EXPAND a=don't b='ok'\n", "b"),
            ("EXPAND a=don't --k='ok'\n", "--k"),
        ] {
            let steps = parse_script(script, lower_command).expect("parses");
            let StepKind::Expand { path, overrides } = &steps[0].kind else {
                panic!("expected Expand, got {:?}", steps[0].kind);
            };
            assert!(path.is_none(), "unexpected path for {script:?}: {path:?}");
            assert_eq!(
                overrides.len(),
                2,
                "mid-word apostrophe split for {script:?}: {overrides:?}"
            );
            assert_eq!(overrides[0].0, "a");
            assert_eq!(overrides[0].1.render(), "don't");
            assert_eq!(overrides[1].0, expected_key);
            assert_eq!(overrides[1].1.render(), "ok");
        }

        let steps = parse_script("ENV A=a 'b --=0'\n", lower_command).expect("parses");
        let StepKind::Env { key, value } = &steps[0].kind else {
            panic!("expected Env, got {:?}", steps[0].kind);
        };
        assert_eq!(key, "A");
        assert_eq!(value.render(), "a b --=0");

        for (script, expected) in [
            ("EXPAND 0=a 'b --=0'\n", "a b --=0"),
            ("EXPAND 0=a 'b K2=v'\n", "a b K2=v"),
        ] {
            let steps = parse_script(script, lower_command).expect("parses");
            let StepKind::Expand { path, overrides } = &steps[0].kind else {
                panic!("expected Expand, got {:?}", steps[0].kind);
            };
            assert!(path.is_none(), "unexpected path for {script:?}: {path:?}");
            assert_eq!(
                overrides.len(),
                1,
                "single-quoted segment split for {script:?}: {overrides:?}"
            );
            assert_eq!(overrides[0].0, "0");
            assert_eq!(
                overrides[0].1.render(),
                expected,
                "unexpected override for {script:?}: {:?}",
                overrides[0].1
            );
        }

        assert!(is_single_quoted_raw("'\"a'b\" {{ $x }}'"));
        assert!(!is_single_quoted_raw("'\"a'"));
        assert!(is_single_quoted_raw("'\"\"\"a\"b'c\"\"\" {{ $x }}'"));
        let script = "EXPAND --k='\"\"\"a\"b'c\"\"\" {{ $x }}'\n";
        let steps = parse_script(script, lower_command).expect("parses");
        let roundtrip = steps[0].kind.to_string();
        let again = parse_script(&roundtrip, lower_command).expect("reparses");
        assert_eq!(
            again[0].kind, steps[0].kind,
            "nested block string round-trips via {roundtrip:?}"
        );
        assert!(try_quote_single_dsl_string("{{ $x }} 'b' c").is_none());
    }

    #[test]
    fn assert_ne_lowers_and_round_trips() {
        let steps = parse_script("ASSERT_NE $status 404\n", lower_command).expect("parses");
        let StepKind::AssertNe {
            hash,
            actual,
            expected,
        } = &steps[0].kind
        else {
            panic!("expected AssertNe, got {:?}", steps[0].kind);
        };
        assert!(hash.is_none());
        assert!(
            matches!(actual, AssertTarget::Value(_)),
            "unexpected actual: {actual:?}"
        );
        assert!(
            matches!(expected, Some(Arg::Expr(_))),
            "numeric expected lowers to an expression: {expected:?}"
        );
        let roundtrip = steps[0].kind.to_string();
        assert!(
            roundtrip.contains(Command::AssertNe.as_str()) && roundtrip.contains("404"),
            "display should round-trip the command: {roundtrip}"
        );

        let err = parse_script("ASSERT_NE $status\n", lower_command).expect_err("needs expected");
        assert!(
            err.to_string().contains("requires an expected value"),
            "unexpected error: {err}"
        );

        let err = parse_script("ASSERT_NE --hash abc123 $status \"junk\"\n", lower_command)
            .expect_err("hash plus expected must fail");
        assert!(
            err.to_string().contains("cannot be combined"),
            "unexpected error: {err}"
        );

        // Parity: the shared lowering rejects the combination for EQ too.
        let err = parse_script("ASSERT_EQ --hash abc123 $status \"junk\"\n", lower_command)
            .expect_err("hash plus expected must fail");
        assert!(
            err.to_string().contains("cannot be combined"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn space_before_paren_is_not_a_call() {
        // The call head and `(` must be contiguous: `ECHO (1 + 2)` is an
        // instruction, never a function invocation.
        let steps = parse_script("ECHO (1 + 2)\n", lower_command).expect("parses");
        assert_eq!(steps.len(), 1);
        assert!(
            !matches!(steps[0].kind, crate::ast::StepKind::Call { .. }),
            "space before paren must not route to a call: {:?}",
            steps[0].kind
        );
    }

    #[test]
    fn unknown_type_tag_parses_as_custom() {
        // Open type tags: declarations carry plain names and resolve
        // against the descriptor table at runtime, so host types need no
        // grammar change (see the custom_types core tests).
        let steps = parse_script("LET $x: FOO = 1\n", lower_command).expect("custom tag parses");
        let StepKind::Bind {
            decl_type,
            rhs: BindRhs::Expr(_),
            ..
        } = &steps[0].kind
        else {
            panic!("expected Bind, got {:?}", steps[0].kind);
        };
        assert_eq!(decl_type, "FOO");
    }

    #[test]
    fn bare_for_without_types_is_rejected() {
        let err = parse_err("FOR $i IN [1] { ECHO hi }\n");
        assert!(err.contains("FOR requires explicit types"), "{err}");
    }

    #[test]
    fn mutate_statement_parses_without_keyword() {
        let steps = parse_script("$y = 2\n", lower_command).expect("mutation parses");
        assert!(matches!(steps[0].kind, StepKind::Set { .. }));
    }

    #[test]
    fn keypath_mutation_target_is_rejected() {
        // `$M.a = ...` must fail instead of dropping `.a` and
        // silently rebinding the whole `$M`.
        for script in ["$M.a = 2\n", "$C.0 = 2\n"] {
            let err = parse_err(script);
            assert!(err.contains("cannot assign to"), "{script}: {err}");
            assert!(err.contains("never mutation targets"), "{script}: {err}");
        }
    }

    #[test]
    fn set_keyword_is_rejected_with_mutation_hint() {
        let err = parse_err("SET $y = 2\n");
        assert!(err.contains("not a keyword"), "{err}");
        assert!(err.contains("$var = <expr>"), "{err}");
    }

    #[test]
    fn structural_fallthrough_commits_per_keyword() {
        for (script, cmd) in [
            ("CANCEL foo\n", "CANCEL"),
            ("TIMEOUT foo\n", "TIMEOUT"),
            ("FOR foo\n", "FOR"),
            ("IF foo\n", "IF"),
            ("LET foo\n", "LET"),
            // NOTE: INHERIT_ENV is dual-registered as a leaf command
            // (`INHERIT_ENV <key>...`), so `INHERIT_ENV foo` lowers
            // successfully instead of erroring : excluded here.
            ("ASYNC\n", "ASYNC"),
            ("ELSE foo\n", "ELSE"),
        ] {
            let err = parse_err(script);
            assert!(err.starts_with(cmd), "{cmd}: {err}");
            assert!(!err.contains("unknown command"), "{cmd}: {err}");
        }
    }

    #[test]
    fn syntax_strings_open_with_their_keyword() {
        // `Command::syntax` is a `const fn` returning `&'static str`,
        // so it cannot `format!` the keyword constants in. This lock
        // is the divergence guard instead: renaming a keyword fails
        // here until its syntax string follows.
        for cmd in crate::COMMANDS {
            let keyword = cmd.as_str();
            let syntax = cmd.syntax();
            assert!(
                syntax.starts_with(keyword),
                "syntax for {keyword} diverges from its keyword: {syntax:?}"
            );
        }
        for meta in all_metadata() {
            // Pseudo-entry: documents `$var = <expr>`, which opens
            // with a variable, never its non-keyword name.
            if meta.name == "MUTATION" {
                continue;
            }
            assert!(
                meta.syntax.starts_with(meta.name),
                "syntax for {} diverges from its keyword: {:?}",
                meta.name,
                meta.syntax
            );
        }
    }

    #[test]
    fn leaf_arity_errors_are_command_lead() {
        let err = parse_err("SLEEP 1s 2s\n");
        assert!(err.starts_with("SLEEP"), "{err}");
        assert!(!err.contains("unknown command"), "{err}");
    }

    #[test]
    fn list_append_lowers_variable_and_item() {
        let steps = parse_script("LIST_APPEND $items \"hi\"\n", lower_command).expect("parses");
        let StepKind::ListAppend { list, item } = &steps[0].kind else {
            panic!("expected ListAppend, got {:?}", steps[0].kind);
        };
        assert_eq!(list, "items");
        assert!(matches!(item, Arg::String(s, _) if s == "hi"));
        assert_eq!(steps[0].kind.to_string(), "LIST_APPEND $items \"hi\"");
    }

    #[test]
    fn list_append_accepts_call_shaped_item() {
        // A bare full-region call in arg position stays typed
        // (evaluated at runtime) instead of appending the source
        // text: same owner as assignment values and RUN-exec items.
        let steps = parse_script(
            "FUNC MAKE(): STRING { RETURN \"made\" }\nLIST_APPEND $items MAKE()\n",
            lower_command,
        )
        .expect("parses");
        let StepKind::ListAppend { list, item } = &steps[1].kind else {
            panic!("expected ListAppend, got {:?}", steps[1].kind);
        };
        assert_eq!(list, "items");
        assert!(
            matches!(item, Arg::Expr(Expr::Call { name, .. }) if name == "SCRIPT::MAKE"),
            "{item:?}"
        );
    }

    #[test]
    fn list_append_rejects_unknown_call_shaped_item() {
        // Unknown callees fail loud (unknown-function, with span),
        // never silently append. Well-formed-statement errors win:
        // see `func_def_malformed_params_name_the_shape`.
        let err = parse_err("LIST_APPEND $items NOPE()\n");
        assert!(err.contains("unknown function `NOPE`"), "{err}");
    }

    #[test]
    fn list_append_rejects_wrong_arity() {
        for script in [
            "LIST_APPEND\n",
            "LIST_APPEND $items\n",
            "LIST_APPEND $items \"a\" \"b\"\n",
        ] {
            let err = parse_err(script);
            assert!(err.starts_with("LIST_APPEND"), "{script}: {err}");
            assert!(!err.contains("unknown command"), "{script}: {err}");
        }
    }

    #[test]
    fn list_append_rejects_non_variable_target() {
        let err = parse_err("LIST_APPEND items \"a\"\n");
        assert!(err.starts_with("LIST_APPEND"), "{err}");
        assert!(!err.contains("unknown command"), "{err}");
        // Bare uppercase words are literal text, never variable
        // targets: a `CONST` list cannot be named here at all.
        let err = parse_err("LIST_APPEND ITEMS \"a\"\n");
        assert!(err.starts_with("LIST_APPEND"), "{err}");
        assert!(!err.contains("unknown command"), "{err}");
    }

    #[test]
    fn read_line_rejects_bare_word_target() {
        // The `$var` shape lives in the lower function now that the
        // central vocabulary holds value types only: a missing sigil
        // fails lowering with the command-specific error. Bare
        // uppercase is literal text, never a variable target.
        let err = parse_err("READ_LINE reply\n");
        assert!(err.contains("READ_LINE requires a $variable"), "{err}");
        assert!(!err.contains("unknown command"), "{err}");
        let err = parse_err("READ_LINE X\n");
        assert!(err.contains("READ_LINE requires a $variable"), "{err}");
        assert!(!err.contains("unknown command"), "{err}");
    }

    #[test]
    fn genuinely_unknown_command_keeps_bare_message() {
        let err = parse_err("FROBNICATE hi\n");
        assert!(err.contains("unknown command \"FROBNICATE\""), "{err}");
        assert!(!err.contains("did you mean"), "{err}");
    }

    #[test]
    fn lowercase_command_suggests_uppercase() {
        // Lowercase never reaches lowering through `parse_script` (the
        // grammar rejects it with its own uppercase hint), so exercise the
        // public `lower_command` dispatcher directly.
        let err = lower_command("echo", vec![Arg::String("hi".to_string(), false)])
            .expect_err("must fail")
            .to_string();
        assert!(err.contains("unknown command \"echo\""), "{err}");
        assert!(err.contains("did you mean `ECHO`"), "{err}");
    }

    #[test]
    fn func_def_requires_typed_uppercase_name() {
        let steps = parse_script(
            "FUNC GREET($name: STRING): STRING {\n  RETURN $name\n}\n",
            lower_command,
        )
        .expect("func def parses");
        let StepKind::FuncDef {
            name,
            params,
            return_type,
            is_async,
            body,
            docs,
        } = &steps[0].kind
        else {
            panic!("expected FuncDef, got {:?}", steps[0].kind);
        };
        assert_eq!(name, "GREET");
        assert_eq!(
            params,
            &vec![SpelledParam {
                name: "name".to_string(),
                type_spelling: "STRING".to_string(),
                optional: false,
            }],
            "{params:?}"
        );
        assert_eq!(return_type, "STRING", "{return_type:?}");
        assert!(!is_async, "plain FUNC is not async");
        assert!(matches!(body[0].kind, StepKind::Return { .. }));
        assert!(docs.is_none(), "undocumented FUNC carries no docs");
    }

    #[test]
    fn lowercase_func_name_is_rejected() {
        let err = parse_err("FUNC greet($x: STRING) {\n  RETURN $x\n}\n");
        assert!(err.contains("FUNC"), "{err}");
    }

    #[test]
    fn func_def_optional_params_parse_with_flag() {
        let steps = parse_script(
            "FUNC F($a: STRING, $b?: INT): STRING {\n  RETURN $a\n}\n",
            lower_command,
        )
        .expect("optional params parse");
        let StepKind::FuncDef { params, .. } = &steps[0].kind else {
            panic!("expected FuncDef, got {:?}", steps[0].kind);
        };
        assert_eq!(
            params,
            &vec![
                SpelledParam {
                    name: "a".to_string(),
                    type_spelling: "STRING".to_string(),
                    optional: false,
                },
                SpelledParam {
                    name: "b".to_string(),
                    type_spelling: "INT".to_string(),
                    optional: true,
                },
            ],
            "{params:?}"
        );
        assert_eq!(
            steps[0].kind.to_string(),
            "FUNC F($a: STRING, $b?: INT): STRING {\n    RETURN $a\n}",
            "display marks the optional"
        );
    }

    #[test]
    fn func_def_optional_params_must_trail() {
        let err = parse_err("FUNC F($a?: INT, $b: STRING): STRING {\n  RETURN $b\n}\n");
        assert!(err.contains("optional ? params must be trailing"), "{err}");
        assert!(err.contains("`$b`"), "{err}");
    }

    #[test]
    fn func_def_param_type_must_be_uppercase() {
        let err = parse_err("FUNC F($q: string): STRING {\n  RETURN $q\n}\n");
        assert!(err.contains("needs an uppercase type"), "{err}");
        assert!(err.contains("`string`"), "{err}");
    }

    #[test]
    fn func_def_malformed_params_name_the_shape() {
        for (script, expected) in [
            (
                "FUNC F($x?): STRING {\n  RETURN \"hi\"\n}\n",
                "needs `: TYPE` after the name",
            ),
            (
                "FUNC F(bar): STRING {\n  RETURN \"hi\"\n}\n",
                "must be `$name: TYPE` separated by commas",
            ),
            (
                "FUNC F($x: STRING,): STRING {\n  RETURN $x\n}\n",
                "must not end with a trailing comma",
            ),
        ] {
            let err = parse_err(script);
            assert!(err.contains(expected), "{script}: {err}");
        }
        // `FUNC FOO() ECHO hi` still misses to generic: the
        // header-only invalid syntax echoes just the header.
        let err = parse_err("FUNC FOO() ECHO hi\n");
        assert!(err.starts_with("FUNC"), "{err}");
        assert!(err.contains("got `FOO() ECHO hi`"), "{err}");
    }

    #[test]
    fn call_and_while_lower_correctly() {
        let steps = parse_script(
            "FUNC GREET($name: STRING): STRING {\n  RETURN $name\n}\nGREET(\"ada\")\n",
            lower_command,
        )
        .expect("call parses");
        assert!(
            matches!(&steps[1].kind, StepKind::Call { name, .. } if name == "SCRIPT::GREET"),
            "{:?}",
            steps[1].kind
        );
        let steps = parse_script(
            "FUNC GREET($a: STRING, $b: STRING): STRING {\n  RETURN $a\n}\nGREET(\"ada\", \"bex\")\n",
            lower_command,
        )
        .expect("spaced call parses");
        assert!(
            matches!(&steps[1].kind, StepKind::Call { name, args } if name == "SCRIPT::GREET" && args.len() == 2),
            "{:?}",
            steps[1].kind
        );
        let steps = parse_script(
            indoc! {r#"
                WHILE !$done {
                  BREAK
                }
            "#},
            lower_command,
        )
        .expect("while parses");
        let StepKind::While { body, .. } = &steps[0].kind else {
            panic!("expected While, got {:?}", steps[0].kind);
        };
        assert!(matches!(body[0].kind, StepKind::Break));
    }

    #[test]
    fn let_capture_call_and_async_call_lower() {
        // A bare `NAME(...)` on the LET RHS stays an expression assignment;
        // only ASYNC/TIMEOUT/command captures produce AssignCapture.
        let steps = parse_script(
            indoc! {r#"
                FUNC GREET($name: STRING): STRING {
                  RETURN $name
                }
                LET $r: STRING = GREET("ada")
            "#},
            lower_command,
        )
        .expect("capture call parses");
        let StepKind::Bind {
            var,
            rhs: BindRhs::Expr(expr),
            ..
        } = &steps[1].kind
        else {
            panic!("expected Bind, got {:?}", steps[1].kind);
        };
        assert_eq!(var, "r");
        assert!(
            matches!(expr, Expr::Call { name, .. } if name == "SCRIPT::GREET"),
            "{expr:?}"
        );
        let steps = parse_script(
            "FUNC GREET($name: STRING): STRING {\n  RETURN $name\n}\nLET $t: HANDLE<STRING> = ASYNC GREET(\"a\")\n",
            lower_command,
        )
        .expect("async call parses");
        assert!(
            matches!(
                &steps[1].kind,
                StepKind::Bind {
                    rhs: BindRhs::Async(_),
                    ..
                }
            ),
            "{:?}",
            steps[1].kind
        );
    }

    #[test]
    fn multiline_call_args_span_lines() {
        // Regression: long invocations (e.g. 4-arg SSH_SERVE with an
        // options map) may put one argument per line. Bracket interiors
        // tolerate linebreaks while statement structure stays single-line.
        let steps = parse_script(
            "FUNC SERVE($b: STRING, $u: STRING, $p: STRING, $o: MAP): STRING {\n  RETURN $b\n}\nLET $m: MAP = SERVE(\n  \"127.0.0.1:2241\",\n  \"test\",\n  \"test123\", {\n    key_path: \"test_key\"\n  }\n)\n",
            lower_command,
        )
        .expect("multiline call parses");
        let StepKind::Bind {
            rhs: BindRhs::Expr(expr),
            ..
        } = &steps[1].kind
        else {
            panic!("expected Bind, got {:?}", steps[1].kind);
        };
        let Expr::Call { name, args } = expr else {
            panic!("expected Call expr, got {expr:?}");
        };
        assert_eq!(name, "SCRIPT::SERVE");
        assert_eq!(args.len(), 4);
        assert!(matches!(&args[3], Expr::Map(entries) if entries.len() == 1));
        // Display stays single-line; reparsing the same text is identical.
        let rendered = steps[1].to_string();
        assert!(!rendered.contains('\n'), "{rendered}");
        let script = "FUNC SERVE($b: STRING, $u: STRING, $p: STRING, $o: MAP): STRING {\n  RETURN $b\n}\nLET $m: MAP = SERVE(\n  \"127.0.0.1:2241\",\n  \"test\",\n  \"test123\", {\n    key_path: \"test_key\"\n  }\n)\n";
        let again = parse_script(script, lower_command).expect("reparse ok");
        assert_eq!(again, steps);
    }

    #[test]
    fn multiline_bare_call_and_list_span_lines() {
        let steps = parse_script(
            indoc! {r#"
                FUNC GREET($a: STRING): STRING {
                  RETURN $a
                }
                GREET(
                  "ada"
                )
            "#},
            lower_command,
        )
        .expect("multiline bare call parses");
        let StepKind::Call { name, args } = &steps[1].kind else {
            panic!("expected Call, got {:?}", steps[1].kind);
        };
        assert_eq!(name, "SCRIPT::GREET");
        assert_eq!(args.len(), 1);
        let steps = parse_script(
            indoc! {r#"
                LET $l: LIST = [
                  "a",
                  "b"
                ]
            "#},
            lower_command,
        )
        .expect("multiline list parses");
        let StepKind::Bind {
            rhs: BindRhs::Expr(expr),
            ..
        } = &steps[0].kind
        else {
            panic!("expected Bind, got {:?}", steps[0].kind);
        };
        assert!(
            matches!(expr, Expr::List(items) if items.len() == 2),
            "{expr:?}"
        );
    }

    #[test]
    fn parse_duration_units() {
        use std::time::Duration;
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("10s").unwrap(), Duration::from_secs(10));
        assert_eq!(parse_duration("2m").unwrap(), Duration::from_secs(120));
        assert_eq!(parse_duration("1h").unwrap(), Duration::from_secs(3600));
        assert_eq!(parse_duration("30").unwrap(), Duration::from_secs(30));
        // One optional space separates number from unit, like bytes.
        assert_eq!(parse_duration("30 s").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_duration("2 m").unwrap(), Duration::from_secs(120));
    }

    #[test]
    fn parse_duration_rejects_garbage() {
        assert!(parse_duration("").is_err());
        assert!(parse_duration("banana").is_err());
        assert!(parse_duration("10x").is_err());
        assert!(parse_duration("0s").is_err());
        assert!(parse_duration("0").is_err());
        assert!(parse_duration("-5s").is_err());
        // Three parts or a split digit run stay rejected.
        assert!(parse_duration("30 s s").is_err());
        assert!(parse_duration("3 0s").is_err());
    }

    #[test]
    fn parse_byte_count_units() {
        assert_eq!(parse_byte_count("500").unwrap(), 500);
        assert_eq!(parse_byte_count("500B").unwrap(), 500);
        assert_eq!(parse_byte_count("10KB").unwrap(), 10_000);
        assert_eq!(parse_byte_count("2MB").unwrap(), 2_000_000);
        assert_eq!(parse_byte_count("1GB").unwrap(), 1_000_000_000);
        assert_eq!(parse_byte_count("1TB").unwrap(), 1_000_000_000_000);
        assert_eq!(parse_byte_count("10KIB").unwrap(), 10 * 1_024);
        assert_eq!(parse_byte_count("2MIB").unwrap(), 2 * 1_024 * 1_024);
        assert_eq!(parse_byte_count("1GIB").unwrap(), 1_024 * 1_024 * 1_024);
        assert_eq!(
            parse_byte_count("1TIB").unwrap(),
            1_024 * 1_024 * 1_024 * 1_024
        );
        // Case-insensitive: `1gb`, `1GB`, and `1Gb` agree.
        assert_eq!(parse_byte_count("1gb").unwrap(), 1_000_000_000);
        assert_eq!(parse_byte_count("1Gb").unwrap(), 1_000_000_000);
        assert_eq!(parse_byte_count("1gib").unwrap(), 1_024 * 1_024 * 1_024);
        assert_eq!(parse_byte_count("1Gib").unwrap(), 1_024 * 1_024 * 1_024);
        // Rust-literal grouping: separators ride between digits only.
        assert_eq!(parse_byte_count("1_000").unwrap(), 1_000);
        assert_eq!(
            parse_byte_count("1_000_000_000_000").unwrap(),
            1_000_000_000_000
        );
        assert_eq!(parse_byte_count("1_0KB").unwrap(), 10_000);
        assert_eq!(
            parse_byte_count("1_0GiB").unwrap(),
            10 * 1_024 * 1_024 * 1_024
        );
        // One optional space separates number from unit, never digits.
        assert_eq!(parse_byte_count("1 GB").unwrap(), 1_000_000_000);
        assert_eq!(parse_byte_count("10 KiB").unwrap(), 10_240);
        assert_eq!(parse_byte_count("  2MB  ").unwrap(), 2_000_000);
        // A leading `+` rides spaced or glued; `-` stays rejected.
        assert_eq!(parse_byte_count("+1 GB").unwrap(), 1_000_000_000);
        assert!(parse_byte_count("-1 GB").is_err());
    }

    #[test]
    fn parse_byte_count_rejects_garbage() {
        for bad in [
            "",
            "banana",
            "10x",
            "1G",
            "1K",
            "1.5GB",
            "-5",
            "-5GB",
            "0",
            "0GB",
            "_100",
            "100_",
            "1__000",
            "_",
            "1_GB",
            // A space splits tokens, never digit runs or units.
            "1 G B",
            "1 2",
            "1 0",
            // Absurd magnitudes fail loudly instead of wrapping.
            "1000000000000000000000000",
            "1000000000TB",
        ] {
            assert!(parse_byte_count(bad).is_err(), "{bad:?} must fail");
        }
    }

    #[test]
    fn format_byte_count_round_trips() {
        for text in [
            "500", "500B", "10KB", "2MB", "1GB", "1TB", "10KIB", "2MIB", "1GIB", "1TIB", "1500B",
        ] {
            let parsed = parse_byte_count(text).unwrap();
            let rendered = format_byte_count(parsed);
            assert_eq!(
                parse_byte_count(&rendered).unwrap(),
                parsed,
                "round-trip failed for {text}"
            );
        }
        assert_eq!(format_byte_count(1_024 * 1_024 * 1_024), "1GiB");
        assert_eq!(format_byte_count(1_000_000_000), "1GB");
    }

    #[test]
    fn strip_digit_separators_passes_signs_through() {
        // Signs belong to signed domains: the strip keeps them so
        // `-1_000` reads as -1000 wherever ints coerce, while unsigned
        // callers (byte counts) still reject at parse time.
        assert_eq!(strip_digit_separators("-1_000"), "-1000");
        assert_eq!(strip_digit_separators("+1_000_000"), "+1000000");
        assert_eq!(strip_digit_separators("-1_000.5"), "-1000.5");
        assert_eq!(strip_digit_separators("1_000"), "1000");
        for untouched in ["+", "-", "", "1__0", "abc", "+-5", "--5"] {
            assert_eq!(strip_digit_separators(untouched), untouched);
        }
        // Unsigned byte counts reject `-` at parse time but take `+`
        // like every other Rust-parsed number in the DSL.
        assert!(parse_byte_count("-1_000").is_err());
        assert_eq!(parse_byte_count("+1GB").unwrap(), 1_000_000_000);
    }

    #[test]
    fn format_byte_count_is_lossless() {
        // The canonical form parses back to the exact input value:
        // formatting never loses information, only spelling.
        // Zero is unrepresentable by design (like durations): the
        // parser rejects it, so it cannot round-trip.
        for n in [
            1,
            500,
            999,
            1_000,
            1_024,
            1_500,
            1_000_000,
            1_048_576,
            1_000_000_000,
            1_073_741_824,
            1_000_000_000_000,
            1_099_511_627_776,
            u64::MAX,
        ] {
            assert_eq!(
                parse_byte_count(&format_byte_count(n)).unwrap(),
                n,
                "lossless round-trip failed for {n}"
            );
        }
    }

    #[test]
    fn format_duration_round_trips() {
        for text in ["500ms", "10s", "2m", "1h", "90s", "1500ms"] {
            let parsed = parse_duration(text).unwrap();
            let rendered = format_duration(&parsed);
            assert_eq!(
                parse_duration(&rendered).unwrap(),
                parsed,
                "round-trip failed for {text}"
            );
        }
        assert_eq!(format_duration(&parse_duration("90s").unwrap()), "90s");
        assert_eq!(format_duration(&parse_duration("2m").unwrap()), "2m");
    }

    #[test]
    fn structural_metadata_covers_all_structural_kinds() {
        use crate::ast::Value;

        // Tripwire: adding a structural StepKind variant without registering
        // documentation fails to compile here (non-exhaustive match). Leaf
        // commands map to None; they are covered by declare_commands!.
        fn metadata_name(kind: &StepKind) -> Option<&'static str> {
            match kind {
                StepKind::WithIo { .. } | StepKind::WithIoBlock { .. } => Some(KEYWORD_WITH_IO),
                StepKind::For { .. } => Some(KEYWORD_FOR),
                StepKind::If { .. } => Some(KEYWORD_IF),
                StepKind::Switch { .. } => Some(KEYWORD_SWITCH),
                StepKind::Bind { is_const, rhs, .. } => Some(match rhs {
                    BindRhs::Await { .. } => {
                        if *is_const {
                            KEYWORD_CONST
                        } else {
                            KEYWORD_AWAIT
                        }
                    }
                    BindRhs::Async(_) => {
                        if *is_const {
                            KEYWORD_CONST
                        } else {
                            KEYWORD_ASYNC
                        }
                    }
                    _ => {
                        if *is_const {
                            KEYWORD_CONST
                        } else {
                            KEYWORD_LET
                        }
                    }
                }),
                StepKind::Set { .. } => Some("MUTATION"),
                StepKind::AsyncBlock { .. } => Some(KEYWORD_ASYNC),
                StepKind::Await { .. } => Some(KEYWORD_AWAIT),
                StepKind::Cancel { .. } => Some(KEYWORD_CANCEL),
                StepKind::Timeout { .. } => Some(KEYWORD_TIMEOUT),
                StepKind::Fail { .. } => Some(KEYWORD_FAIL),
                StepKind::Isolated { .. } => Some(KEYWORD_ISOLATED),
                StepKind::IsolatedInheritEnv { .. } => Some(KEYWORD_ISOLATED),
                StepKind::RemoteBlock { .. } => Some(KEYWORD_REMOTE),
                StepKind::FuncDef { .. } => Some(KEYWORD_FUNC),
                // Bare `NAME(...)` calls share the `FUNC` reference page;
                // there is no call keyword to document on its own.
                StepKind::Call { .. } => None,
                // Both import forms are documented on the `IMPORT` page.
                StepKind::ImportFile { .. } | StepKind::ImportFuncs { .. } => Some(KEYWORD_IMPORT),
                StepKind::Return { .. } => Some(KEYWORD_RETURN),
                StepKind::While { .. } => Some(KEYWORD_WHILE),
                StepKind::Break => Some(KEYWORD_BREAK),
                StepKind::Continue => Some(KEYWORD_CONTINUE),
                // Aliases are declared by `TYPE` but documented with the
                // type-word prose on the `LET` page (define-once,
                // use-everywhere); no dedicated reference page.
                StepKind::TypeAlias { .. } => Some(KEYWORD_LET),
                StepKind::RunExec { .. } => None,
                StepKind::Workdir(_)
                | StepKind::Workspace(_)
                | StepKind::Env { .. }
                | StepKind::InheritEnv { .. }
                | StepKind::Run(_)
                | StepKind::Echo(_)
                | StepKind::EchoStderr(_)
                | StepKind::Copy { .. }
                | StepKind::Symlink { .. }
                | StepKind::Mkdir(_)
                | StepKind::Archive { .. }
                | StepKind::Unarchive { .. }
                | StepKind::Install { .. }
                | StepKind::SetExecutable { .. }
                | StepKind::Ls(_)
                | StepKind::Read(_)
                | StepKind::ReadLine { .. }
                | StepKind::Prompt { .. }
                | StepKind::Write { .. }
                | StepKind::Append { .. }
                | StepKind::AppendLine { .. }
                | StepKind::Remove { .. }
                | StepKind::Expand { .. }
                | StepKind::AssertEq { .. }
                | StepKind::AssertContains { .. }
                | StepKind::AssertNe { .. }
                | StepKind::CopyGit { .. }
                | StepKind::Exit(_)
                | StepKind::Sleep { .. }
                | StepKind::ListAppend { .. } => None,
            }
        }

        // Exercise the matcher once per structural variant so the arms cannot
        // rot (a new variant breaks compilation above first).
        let dummies: Vec<StepKind> = vec![
            StepKind::WithIo {
                bindings: Vec::new(),
                cmd: Box::new(StepKind::Echo(crate::ast::Arg::String(
                    "x".to_string(),
                    false,
                ))),
            },
            StepKind::For {
                key_var: None,
                key_type: None,
                var: "i".to_string(),
                var_type: crate::tag::STRING_TYPE_NAME.to_string(),
                in_expr: Expr::Literal(Value::bool(true)),
                body: Vec::new(),
            },
            StepKind::If {
                cond: Box::new(Expr::Literal(Value::bool(true))),
                then_body: Vec::new(),
                else_ifs: Vec::new(),
                else_body: None,
            },
            StepKind::Switch {
                discriminant: None,
                cases: Vec::new(),
                default_body: None,
            },
            StepKind::Bind {
                var: "v".to_string(),
                decl_type: crate::tag::BOOL_TYPE_NAME.to_string(),
                is_const: false,
                rhs: BindRhs::Expr(Expr::Literal(Value::bool(true))),
            },
            StepKind::Bind {
                var: "v".to_string(),
                decl_type: crate::tag::BOOL_TYPE_NAME.to_string(),
                is_const: true,
                rhs: BindRhs::Expr(Expr::Literal(Value::bool(true))),
            },
            StepKind::Set {
                var: "v".to_string(),
                expr: Expr::Literal(Value::bool(true)),
            },
            StepKind::Bind {
                var: "v".to_string(),
                decl_type: crate::tag::STRING_TYPE_NAME.to_string(),
                is_const: false,
                rhs: BindRhs::Capture(Box::new(StepKind::Echo(crate::ast::Arg::String(
                    "x".to_string(),
                    false,
                )))),
            },
            StepKind::Bind {
                var: "o".to_string(),
                decl_type: crate::tag::STRING_TYPE_NAME.to_string(),
                is_const: false,
                rhs: BindRhs::Await {
                    task_var: "t".to_string(),
                },
            },
            StepKind::AsyncBlock { body: Vec::new() },
            StepKind::Bind {
                var: "t".to_string(),
                decl_type: crate::tag::HANDLE_TYPE_NAME.to_string(),
                is_const: false,
                rhs: BindRhs::Async(Vec::new()),
            },
            StepKind::Await {
                var: "t".to_string(),
            },
            StepKind::Cancel {
                var: "t".to_string(),
            },
            StepKind::Timeout {
                duration: Arg::String("1s".to_string(), false),
                body: Vec::new(),
            },
            StepKind::Fail {
                code: None,
                message: None,
                body: Vec::new(),
            },
            StepKind::Isolated { body: Vec::new() },
            StepKind::IsolatedInheritEnv { keys: Vec::new() },
            StepKind::RemoteBlock {
                target: "prod".to_string(),
                vars: Vec::new(),
                env: Vec::new(),
                body: Vec::new(),
            },
            StepKind::FuncDef {
                name: "F".to_string(),
                params: Vec::new(),
                return_type: "STRING".to_string(),
                is_async: false,
                body: Vec::new(),
                docs: None,
            },
            StepKind::Call {
                name: "F".to_string(),
                args: Vec::new(),
            },
            StepKind::Return {
                expr: Box::new(Expr::Literal(Value::bool(true))),
                is_bare: false,
            },
            StepKind::While {
                cond: Box::new(Expr::Literal(Value::bool(true))),
                body: Vec::new(),
            },
            StepKind::Break,
            StepKind::Continue,
            StepKind::TypeAlias {
                name: "PERSON".to_string(),
                target: "MAP<name: STRING>".to_string(),
            },
        ];
        let registry = all_structural_metadata();
        for kind in &dummies {
            // Bare calls share the FUNC reference page and map to None.
            let Some(name) = metadata_name(kind) else {
                continue;
            };
            assert!(
                registry.iter().any(|meta| meta.name == name),
                "no structural metadata entry for {}",
                name
            );
        }
    }
}
