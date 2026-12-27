//! Helpers that let proc-macro inputs reuse the regular string parser.
//!
//! The macros ultimately want everything to flow through `parse_script`, since
//! that code already does the heavy lifting of guard handling, scope tracking,
//! and AST construction.  Unfortunately `TokenStream` values do not retain
//! whitespace or “line” structure, so we first have to rebuild a textual DSL
//! representation that the parser understands.  The `sticky`/`needs_space`
//! helpers below exist solely to recreate enough spacing for commands such as
//! `ENV FOO=bar` or `RUN echo && ls` to look exactly like the string DSL,
//! keeping both pathways unified.

use super::constants::{
    KEYWORD_ASYNC, KEYWORD_CONST, KEYWORD_ELSE, KEYWORD_IF, KEYWORD_IN, KEYWORD_ISOLATED,
    KEYWORD_LET, KEYWORD_TIMEOUT, KEYWORD_WITH_IO, MODULE_SEPARATOR,
};
use super::diagnostics as macro_diag;
use crate::{Command, Step};
use oxdock_diagnostics::DiagnosticResult;
use proc_macro2::{Delimiter, LineColumn, Spacing, TokenStream as TokenStream2, TokenTree};
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{Ident, LitStr, Token};

/// Parsed macro arguments for `oxdock_embed!` and `oxdock_prepare!`.
pub struct DslMacroInput {
    pub name: Ident,
    pub script: ScriptSource,
    pub out_dir: LitStr,
    pub root: Option<RootSource>,
}

/// Explicit run root for embed macros (#465 R2). Resolved at expansion
/// time in the macros crate; never part of the script text, so the
/// fingerprint stays location-independent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootSource {
    /// Literal path: absolute as written, or relative to the manifest.
    Literal(String),
    /// `env!("CARGO_MANIFEST_DIR")` or `guarded_root_from_cargo!()`:
    /// the consuming crate's manifest directory.
    CargoManifest,
}

fn parse_root_source(expr: syn::Expr) -> syn::Result<RootSource> {
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(lit),
            ..
        }) => Ok(RootSource::Literal(lit.value())),
        syn::Expr::Macro(m) => {
            let last = m
                .mac
                .path
                .segments
                .last()
                .map(|segment| segment.ident.to_string())
                .unwrap_or_default();
            match last.as_str() {
                "guarded_root_from_cargo" => {
                    if !m.mac.tokens.is_empty() {
                        return Err(syn::Error::new(
                            m.mac.path.span(),
                            "guarded_root_from_cargo! takes no arguments",
                        ));
                    }
                    Ok(RootSource::CargoManifest)
                }
                "env" => {
                    let lit: LitStr = syn::parse2(m.mac.tokens).map_err(|_| {
                        syn::Error::new(m.mac.path.span(), "expected env!(\"CARGO_MANIFEST_DIR\")")
                    })?;
                    if lit.value() == "CARGO_MANIFEST_DIR" {
                        Ok(RootSource::CargoManifest)
                    } else {
                        Err(syn::Error::new(
                            lit.span(),
                            "root env! must name CARGO_MANIFEST_DIR",
                        ))
                    }
                }
                _ => Err(syn::Error::new(
                    m.mac.path.span(),
                    "root must be a string literal path, env!(\"CARGO_MANIFEST_DIR\"), or guarded_root_from_cargo!()",
                )),
            }
        }
        other => Err(syn::Error::new(
            other.span(),
            "root must be a string literal path, env!(\"CARGO_MANIFEST_DIR\"), or guarded_root_from_cargo!()",
        )),
    }
}

/// The script payload, either as a literal string or a braced token stream.
pub enum ScriptSource {
    Literal(LitStr),
    Braced(TokenStream2),
}

impl Parse for DslMacroInput {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        // Fields accept any order so call sites can lead with the
        // staging directory ahead of a long script block. Each field
        // must appear exactly once.
        let mut name: Option<Ident> = None;
        let mut script: Option<ScriptSource> = None;
        let mut out_dir: Option<LitStr> = None;
        let mut root: Option<RootSource> = None;
        while !input.is_empty() {
            let label: Ident = input.parse()?;
            let label_span = label.span();
            let label_name = label.to_string();
            input.parse::<Token![:]>()?;
            match label_name.as_str() {
                "name" => {
                    if name.is_some() {
                        return Err(syn::Error::new(label_span, "duplicate `name` label"));
                    }
                    name = Some(input.parse()?);
                }
                "script" => {
                    if script.is_some() {
                        return Err(syn::Error::new(label_span, "duplicate `script` label"));
                    }
                    if input.peek(LitStr) {
                        let s: LitStr = input.parse()?;
                        script = Some(ScriptSource::Literal(s));
                    } else if input.peek(syn::token::Brace) {
                        let content;
                        syn::braced!(content in input);
                        let ts: TokenStream2 = content.parse()?;
                        script = Some(ScriptSource::Braced(ts));
                    } else {
                        return Err(syn::Error::new(
                            input.span(),
                            "expected string literal or braced script block",
                        ));
                    }
                }
                "out_dir" => {
                    if out_dir.is_some() {
                        return Err(syn::Error::new(label_span, "duplicate `out_dir` label"));
                    }
                    out_dir = Some(input.parse()?);
                }
                "root" => {
                    if root.is_some() {
                        return Err(syn::Error::new(label_span, "duplicate `root` label"));
                    }
                    let expr: syn::Expr = input.parse()?;
                    root = Some(parse_root_source(expr)?);
                }
                _ => {
                    return Err(syn::Error::new(
                        label_span,
                        format!(
                            "unknown label `{label_name}`: expected `name`, `script`, `out_dir`, or `root`"
                        ),
                    ));
                }
            }
            let _ = input.parse::<Token![,]>().ok();
        }

        Ok(Self {
            name: name.ok_or_else(|| syn::Error::new(input.span(), "missing `name: ...` field"))?,
            script: script
                .ok_or_else(|| syn::Error::new(input.span(), "missing `script: ...` field"))?,
            out_dir: out_dir
                .ok_or_else(|| syn::Error::new(input.span(), "missing `out_dir: ...` field"))?,
            root,
        })
    }
}

fn finalize_line(lines: &mut Vec<String>, line: &mut String, capture_has_inner: &mut bool) {
    let trimmed = line.trim();
    if !trimmed.is_empty() {
        lines.push(trimmed.to_string());
    }
    line.clear();
    *capture_has_inner = false;
}

fn sticky(c: char) -> bool {
    matches!(c, '/' | '.' | '-' | ':' | '=' | '$' | '{' | '}')
}

fn needs_space(prev: char, next: char) -> bool {
    if next == ';' {
        return false;
    }
    if prev.is_whitespace() || next.is_whitespace() {
        return false;
    }
    if sticky(prev) || sticky(next) {
        return false;
    }
    if (prev == '&' && next == '&') || (prev == '|' && next == '|') {
        return false;
    }
    true
}

fn push_fragment(buf: &mut String, frag: &str, force_space: bool) {
    if frag.is_empty() {
        return;
    }
    let next_char = frag.chars().next().unwrap_or(' ');
    if let Some(prev) = buf.chars().rev().find(|c| !c.is_whitespace())
        && ((force_space && !prev.is_whitespace()) || needs_space(prev, next_char))
    {
        buf.push(' ');
    }
    buf.push_str(frag);
}

fn span_gap_requires_space(prev: LineColumn, next: LineColumn) -> bool {
    prev.line == next.line && next.column > prev.column
}

fn delim_pair(delim: Delimiter) -> Option<(char, char)> {
    match delim {
        Delimiter::Parenthesis => Some(('(', ')')),
        Delimiter::Brace => Some(('{', '}')),
        Delimiter::Bracket => Some(('[', ']')),
        Delimiter::None => None,
    }
}

fn current_line_command(line: &str) -> Option<Command> {
    let trimmed = line.trim_start();
    let head = trimmed.split_whitespace().next()?;
    Command::parse(head)
}

/// True for UPPERCASE function heads (`GREET`, `LOAD_TOML`): the token-level
/// call-head rule.
fn is_upper_func_head(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if first.is_ascii_uppercase() => (),
        _ => return false,
    }
    chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// True for a call-head token, plain (`GREET`) or module-qualified
/// (`MOCK::READ_CSV`): every `::` segment is non-empty, leading segments
/// are UPPERCASE, and the tail is identifier-shaped. The tail stays
/// case-open so `STD::glob(` attaches contiguously and fails at lowering
/// with a span-accurate UPPERCASE error; the grammar still rejects it.
/// Lets the `(` attach contiguously so the string grammar routes `M::F(...)`
/// to `call_statement`; deeper paths (`A::B::F`) still fail at parse
/// time.
fn is_call_head_token(token: &str) -> bool {
    match token.rsplit_once(MODULE_SEPARATOR) {
        // Qualified: every leading segment is a non-empty UPPERCASE
        // identifier and the tail is identifier-shaped (case checked at
        // lowering, so `STD::glob(` still attaches and fails with a span).
        Some((head, tail)) => {
            !tail.is_empty()
                && tail.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !head.is_empty()
                && head
                    .split(MODULE_SEPARATOR)
                    .all(|part| !part.is_empty() && is_upper_func_head(part))
        }
        // Plain: exactly the old rule, so bare lowercase heads keep falling
        // through to the unknown-command path with its did-you-mean hint.
        None => is_upper_func_head(token),
    }
}

/// True when the current line ends with a bare-call head: an uppercase
/// identifier that is neither a known command nor a statement keyword.
/// Used to attach `(` contiguously (see the parenthesis group handling).
fn trailing_call_head(line: &str) -> bool {
    let Some(token) = line.split_whitespace().last() else {
        return false;
    };
    is_call_head_token(token)
        && Command::parse(token).is_none()
        && !Command::is_statement_keyword(token)
}

/// Check if a brace group is a `{{ ... }}` template placeholder.
/// Rust lexes `{{ env:KEY }}` as a brace group containing a single nested brace group.
fn is_template_group(g: &proc_macro2::Group) -> bool {
    let mut inner_tokens = g.stream().into_iter();
    matches!(
        inner_tokens.next(),
        Some(TokenTree::Group(inner))
            if inner.delimiter() == Delimiter::Brace && inner_tokens.next().is_none()
    )
}

/// True when a brace group's first entry (after any leading `#`
/// comment lines) has map shape: a key token, single `:`, value.
fn is_map_literal_brace(g: &proc_macro2::Group) -> bool {
    let tokens: Vec<TokenTree> = g.stream().into_iter().collect();
    let mut i = 0;
    while i < tokens.len() {
        let tt = &tokens[i];
        if matches!(tt, TokenTree::Punct(p) if p.as_char() == '#') {
            let span = tt.span();
            let glued_brace = span.start() != span.end()
                && matches!(
                    tokens.get(i + 1),
                    Some(TokenTree::Group(ng))
                        if ng.delimiter() == Delimiter::Brace
                            && span.end() == ng.span().start()
                );
            if !glued_brace && span.start() != span.end() {
                let mut comment_line = span.start().line;
                i += 1;
                while i < tokens.len() {
                    let s = tokens[i].span();
                    if s.start() == s.end() || s.start().line != comment_line {
                        break;
                    }
                    comment_line = s.end().line;
                    i += 1;
                }
                continue;
            }
        }
        break;
    }
    let (Some(first), Some(TokenTree::Punct(colon)), Some(third)) =
        (tokens.get(i), tokens.get(i + 1), tokens.get(i + 2))
    else {
        return false;
    };
    if colon.as_char() != ':'
        || matches!(third, TokenTree::Punct(p) if matches!(p.as_char(), ':' | ';'))
    {
        return false;
    }
    match first {
        TokenTree::Ident(_) => true,
        TokenTree::Literal(lit) => {
            let s = lit.to_string();
            s.starts_with('"') || s.starts_with('\'')
        }
        _ => false,
    }
}

/// Emit a `{{ ... }}` template placeholder on the current line,
/// reconstructing interior spacing from span positions.
fn emit_template_placeholder(
    g: &proc_macro2::Group,
    line: &mut String,
    span: proc_macro2::Span,
    gap_space: bool,
    in_guard: bool,
    last_span_end: &mut Option<LineColumn>,
) {
    let Some(TokenTree::Group(inner)) = g.stream().into_iter().next() else {
        unreachable!("is_template_group checked above")
    };
    push_fragment(line, "{{", gap_space);

    let mut inner_tokens = inner.stream().into_iter();
    let leading_space = inner_tokens
        .next()
        .map(|tt| {
            let start = tt.span().start();
            start.line == span.start().line && start.column > span.start().column + 2
        })
        .unwrap_or(false);
    if leading_space {
        line.push(' ');
    }
    let mut inner_span_end = None;
    let mut last_was_command = false;
    let mut capture_has_inner = false;
    let mut decl = DeclTypeState::default();
    walk(
        inner.stream(),
        line,
        &mut Vec::new(),
        &mut last_was_command,
        false,
        in_guard,
        &mut capture_has_inner,
        &mut inner_span_end,
        false,
        &mut decl,
    );
    let trailing_space = inner_span_end
        .map(|end| span.end().line == end.line && span.end().column > end.column + 2)
        .unwrap_or(false);
    let close_text = if trailing_space { " }}" } else { "}}" };
    push_fragment(line, close_text, false);
    *last_span_end = Some(span.end());
}

/// True when a rebuilt line ends where an expression continues
/// (`=`, `:`, `(`, `[`, `,`, or `IN`): a following group is an
/// expression (map, list, call args), not a statement block.
/// True when the rebuilt line carries nothing but leading statement
/// guards: balanced `[...]` groups, or the lone `]` closers a guard
/// leaves behind when its `[`/`contents` were finalized onto their
/// own lines. `[bool:true] LET ...` reaches `LET` with line `]`, so this
/// is what lets a guarded declaration still arm the type state.
fn line_is_only_leading_guards(line: &str) -> bool {
    // Consume a whitespace-separated run of lone `]` closers and
    // balanced `[...]` groups in any mixture: stacked guards reach
    // here as `]`, `] [unix]`, `[a] ]`, and friends, depending on
    // which guards finalized onto their own lines.
    let mut rest = line.trim();
    let mut seen = false;
    loop {
        if let Some(stripped) = rest.strip_prefix(']') {
            seen = true;
            rest = stripped.trim_start();
            continue;
        }
        let Some(stripped) = rest.strip_prefix('[') else {
            break;
        };
        let mut depth = 0usize;
        let mut close = None;
        // Brackets inside quoted guard strings (`[$x == "["]`) must not
        // move depth; backslash escapes the next char inside a quote.
        let mut quote: Option<char> = None;
        let mut escaped = false;
        for (idx, ch) in stripped.char_indices() {
            if let Some(q) = quote {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == q {
                    quote = None;
                }
                continue;
            }
            match ch {
                '"' | '\'' => quote = Some(ch),
                '[' => depth += 1,
                ']' => {
                    if depth == 0 {
                        close = Some(idx);
                        break;
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            return false;
        };
        seen = true;
        rest = stripped[close + 1..].trim_start();
    }
    seen && rest.is_empty()
}

fn line_continues_expr(trimmed: &str) -> bool {
    trimmed.ends_with('=')
        || trimmed.ends_with(':')
        || trimmed.ends_with('(')
        || trimmed.ends_with('[')
        || trimmed.ends_with(',')
        || trimmed.split_whitespace().last() == Some(KEYWORD_IN)
}

/// True when a rebuilt line still awaits its inner command: a bare
/// wrapper head (`ISOLATED`, `ASYNC`), a `WITH_IO [...]` bindings line
/// with no command yet, or the expression continuations (`=`, `IN`,
/// trailing `ASYNC`, `TIMEOUT` duration). A new statement keyword on a
/// later line glues only in these cases; a complete wrapper line
/// (`ISOLATED ENV K=v`) splits. Found by multistep fuzz: the token
/// rebuild dropped newlines after complete single-form wrappers.
fn line_awaits_inner_command(trimmed: &str) -> bool {
    let trimmed_end = trimmed.trim_end();
    let last_word = trimmed_end.split_whitespace().last();
    if trimmed_end.ends_with('=')
        || last_word == Some(KEYWORD_IN)
        || last_word == Some(KEYWORD_ASYNC)
        || line_ends_in_timeout_duration(trimmed_end)
    {
        return true;
    }
    if matches!(last_word, Some(KEYWORD_ISOLATED) | Some(KEYWORD_ASYNC)) {
        return true;
    }
    if trimmed_end.ends_with(']') {
        let head = trimmed.split_whitespace().next();
        if head == Some(KEYWORD_WITH_IO) {
            return true;
        }
    }
    false
}

fn line_expects_inner_command(line: &str) -> bool {
    matches!(
        current_line_command(line),
        Some(cmd) if cmd.expects_inner_command()
    )
}

/// True when the line ends in a `TIMEOUT <duration>` still awaiting its
/// command: `TIMEOUT 10s` or `LET $x: STRING = TIMEOUT 10s`. Mirrors
/// `timeout_literal` (`digits` plus optional `ms`/`s`/`m`/`h`; bare
/// digits are seconds), so the wrapped command glues instead of
/// starting a new line.
fn line_ends_in_timeout_duration(line: &str) -> bool {
    let mut words = line.split_whitespace().rev();
    let duration = words.next().unwrap_or("");
    if words.next() != Some(KEYWORD_TIMEOUT) {
        return false;
    }
    let digits = duration.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    matches!(&duration[digits.len()..], "" | "ms" | "s" | "m" | "h")
}

fn line_is_run_context(line: &str) -> bool {
    matches!(current_line_command(line), Some(Command::Run))
}

/// True when the rebuilt line carries a same-line `#` comment still
/// open at its end: a `#` outside any quoted fragment. Everything
/// after it on the rendered line is comment text in the DSL, so a
/// token opening on a later source line must start a fresh rendered
/// line instead of gluing onto the comment.
fn line_has_open_hash_comment(line: &str) -> bool {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in line.chars() {
        match quote {
            Some(q) => {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            }
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' => return true,
            None => {}
        }
    }
    false
}

/// Finalize the current line when it carries an open `#` comment:
/// everything after the `#` on the rendered line is comment text
/// in the DSL, so nothing synthesized (a following token, a
/// closing delimiter) may glue onto it.
fn finalize_open_hash_comment(
    line: &mut String,
    lines: &mut Vec<String>,
    capture_has_inner: &mut bool,
) {
    if !line.trim().is_empty() && line_has_open_hash_comment(line) {
        finalize_line(lines, line, capture_has_inner);
    }
}

/// Declaration type-annotation state for the `> =` split. Compact
/// source (`LIST<STRING> =`) lexes `>=` jointly, so spacing alone
/// cannot tell a generic close from a written `>=` operator. The
/// state tracks only strict statement-leading declarations — the
/// exact prefix `LET|CONST` -> `$` -> `<ident>` -> `:` (alone) at
/// statement start in statement context (leading `[...]` guards on
/// the same line do not disqualify it) — then balanced `<`/`>`
/// depth across lines until the assignment `=`, which splits from
/// a preceding `>` only when that `>` closed the outermost generic.
/// Any other token, group, literal, or newline before the `:`
/// resets the prefix; inside the type, tokens valid in type
/// spellings (literals, `|`, `.`, and field-default `=`/`-` while
/// a generic is open) stay in type, while other punctuation
/// resets. Map keys, command arguments, and value expressions
/// therefore never enter the state, and their `>=` survives
/// verbatim.
#[derive(Default, PartialEq, Eq)]
enum DeclPhase {
    #[default]
    Idle,
    SawKeyword,
    SawDollar,
    SawName,
    InType,
}

#[derive(Default)]
struct DeclTypeState {
    phase: DeclPhase,
    angle_depth: i32,
    awaiting_assign: bool,
}

impl DeclTypeState {
    fn reset(&mut self) {
        *self = Self::default();
    }

    /// `leading` is true only when the ident opens a statement in
    /// statement context (blank rebuilt line, no guard/interpolation).
    fn on_ident(&mut self, text: &str, leading: bool) {
        match self.phase {
            DeclPhase::SawDollar => self.phase = DeclPhase::SawName,
            DeclPhase::InType => {}
            DeclPhase::Idle => {
                if leading && matches!(text, KEYWORD_LET | KEYWORD_CONST) {
                    self.phase = DeclPhase::SawKeyword;
                }
            }
            DeclPhase::SawKeyword | DeclPhase::SawName => self.reset(),
        }
    }

    fn on_punct(&mut self, ch: char, spacing: Spacing, in_guard: bool, in_interpolation: bool) {
        if in_guard || in_interpolation {
            return;
        }
        match self.phase {
            DeclPhase::SawKeyword => {
                if ch == '$' {
                    self.phase = DeclPhase::SawDollar;
                } else {
                    self.reset();
                }
            }
            DeclPhase::SawDollar => self.reset(),
            DeclPhase::SawName => {
                if ch == ':' && spacing == Spacing::Alone {
                    self.phase = DeclPhase::InType;
                    self.angle_depth = 0;
                    self.awaiting_assign = false;
                } else {
                    self.reset();
                }
            }
            DeclPhase::InType => match ch {
                '<' => {
                    self.angle_depth += 1;
                    self.awaiting_assign = false;
                }
                '>' => {
                    self.angle_depth -= 1;
                    if self.angle_depth < 0 {
                        self.reset();
                    } else {
                        self.awaiting_assign = self.angle_depth == 0;
                    }
                }
                ':' | ',' | '?' => {}
                // Unions (`STRING | INT`, literal unions) and the
                // open-record rest marker (`...`) stay inside the
                // type at any depth; the type has not closed, so
                // no assignment is pending.
                '|' | '.' => {
                    self.awaiting_assign = false;
                }
                // Field defaults inside a generic (`MAP<n: INT =
                // -1>`): `=` and `-` are type syntax while a
                // generic is open. At depth zero `=` is the
                // assignment separator and resets below.
                '=' | '-' if self.angle_depth > 0 => {
                    self.awaiting_assign = false;
                }
                _ => self.reset(),
            },
            DeclPhase::Idle => {}
        }
    }

    /// A group token never continues a declaration prefix or type.
    fn on_group(&mut self) {
        self.reset();
    }

    /// A literal token never continues a declaration prefix, but
    /// inside a type it is a union member or field default
    /// (`"full" | "prose"`, `MAP<n: INT = -1>`): stay in type with
    /// no assignment pending (the following `=` needs no split,
    /// and a later `>` re-arms it).
    fn on_literal(&mut self) {
        match self.phase {
            DeclPhase::InType => {
                self.awaiting_assign = false;
            }
            _ => self.reset(),
        }
    }

    /// Newlines abandon an incomplete prefix; a type annotation may
    /// wrap across lines freely.
    fn on_newline(&mut self) {
        match self.phase {
            DeclPhase::SawKeyword | DeclPhase::SawDollar | DeclPhase::SawName => self.reset(),
            DeclPhase::Idle | DeclPhase::InType => {}
        }
    }

    fn gt_eq_split(&self, prev_is_gt: bool) -> bool {
        prev_is_gt && self.phase == DeclPhase::InType && self.awaiting_assign
    }
}

/// Token-to-text rebuild: threading eight independent states (input,
/// line buffers, command tracking, interpolation/guard modes, capture
/// flags, span tracking) is clearer than bundling them into a context
/// object the ten call sites would construct field by field.
#[allow(clippy::too_many_arguments)]
fn walk(
    ts: TokenStream2,
    line: &mut String,
    lines: &mut Vec<String>,
    last_was_command: &mut bool,
    in_interpolation: bool,
    in_guard: bool,
    capture_has_inner: &mut bool,
    last_span_end: &mut Option<LineColumn>,
    statement_context: bool,
    decl: &mut DeclTypeState,
) {
    let tokens: Vec<TokenTree> = ts.into_iter().collect();
    let mut idx = 0;
    // Open-string state for this token stream: `block_run`
    // accumulates the current span-contiguous literal run, and once it
    // opens a `"""` block (or a dangling quote from a spanning literal)
    // with no close (the shared `scan_buffer_tail` owns that scan,
    // splitting at consumed boundaries so trailing bytes a spanning
    // literal carried over survive), every following token until the
    // close is payload and rebuilds verbatim.
    // Bare runs between inner quotes (`width="14"`) arrive shredded as
    // digit, ident, punct, or group tokens; the normal arms would pad
    // them with invented spaces or split them as statements. Those
    // runs must still tokenize as valid `rustc` tokens: `//` or `/*`
    // inside inner quotes is stripped as a Rust comment before this
    // runs, and stray apostrophes or backslashes can fail its lexer.
    let mut open_block = false;
    let mut block_run = String::new();
    // Open `#` comment's source line: same-line tokens rebuild verbatim.
    let mut hash_comment_line: Option<usize> = None;
    // End span of a glued payload `#`: the next token appends directly.
    let mut glued_hash_end: Option<LineColumn> = None;
    // Previous sibling token's span, for adjacency proof: synthetic
    // (`quote!`) spans are zero-width or alias onto one call-site
    // span, so only a non-degenerate predecessor proves a real
    // source gap (or lack of one) between the two tokens.
    let mut prev_token_span: Option<(LineColumn, LineColumn)> = None;
    while idx < tokens.len() {
        let tt = tokens[idx].clone();
        let next = tokens.get(idx + 1);
        let span = tt.span();
        let prev_end_before = *last_span_end;
        let prev_nondegenerate = prev_token_span.is_some_and(|(start, end)| start != end);
        let prev_aliased =
            prev_token_span.is_some_and(|(start, end)| start == span.start() && end == span.end());
        prev_token_span = Some((span.start(), span.end()));
        let glue_after_hash = glued_hash_end
            .take()
            .is_some_and(|end| span.start() != span.end() && end == span.start());
        if open_block {
            let gap = prev_end_before
                .map(|prev| crate::tok::span_gap_text(prev, span.start()))
                .unwrap_or_default();
            let chunk = format!("{}{}", gap, crate::tok::token_tree_verbatim(&tt));
            line.push_str(&chunk);
            block_run.push_str(&chunk);
            *last_was_command = false;
            *last_span_end = Some(span.end());
            // Stay in raw mode while the run still ends inside an
            // open segment: a `"""` block, or a dangling quote a
            // spanning literal left around a normal quoted string
            // sitting between two odd-quote blocks (its bare content
            // tokens are payload too). Trimming to the tail boundary
            // keeps only the active segment, so chained spanning
            // literals never re-scan completed blocks. A clean run
            // exits raw mode with nothing retained.
            match crate::tok::scan_buffer_tail(&block_run) {
                (
                    start,
                    crate::tok::BufferTail::OpenBlock(_) | crate::tok::BufferTail::OpenQuote(_),
                ) => {
                    block_run.drain(..start);
                    open_block = true;
                }
                (_, crate::tok::BufferTail::Clean) => {
                    block_run.clear();
                    open_block = false;
                }
            }
            idx += 1;
            continue;
        }
        if let Some(comment_line) = hash_comment_line {
            if span.start() == span.end() || span.start().line != comment_line {
                finalize_line(lines, line, capture_has_inner);
                hash_comment_line = None;
            } else {
                let gap = prev_end_before
                    .map(|prev| crate::tok::span_gap_text(prev, span.start()))
                    .unwrap_or_default();
                line.push_str(&gap);
                line.push_str(&crate::tok::token_tree_verbatim(&tt));
                block_run.clear();
                *last_was_command = false;
                *last_span_end = Some(span.end());
                if span.end().line != comment_line {
                    let tail = line.rsplit('\n').next().unwrap_or(line.as_str());
                    hash_comment_line = if tail.trim_start().starts_with('#') {
                        Some(span.end().line)
                    } else {
                        None
                    };
                }
                idx += 1;
                continue;
            }
        }
        if span.start() != span.end()
            && prev_end_before.is_some_and(|prev| span.start().line > prev.line)
        {
            decl.on_newline();
        }
        let raw_gap = last_span_end
            .map(|prev| span_gap_requires_space(prev, span.start()))
            .unwrap_or(false);
        // Inside `${ guard_line ... }` implicit whitespace is off, so the
        // rebuild must not invent spaces the grammar cannot skip: glue at
        // structural punctuation, keep source spacing elsewhere (bare
        // values like `a b` need their space). Commas always allow the
        // space (`ws?` in the grammar); brackets, parens, colons, pipes,
        // and `$` never do.
        let gap_space = if in_guard {
            let prev_punct = line
                .trim_end()
                .ends_with(['(', ')', ',', '[', ']', ':', '|', '$']);
            let next_punct = matches!(
                &tt,
                TokenTree::Punct(p)
                    if matches!(p.as_char(), '(' | ')' | ',' | '[' | ']' | ':' | '|' | '$')
            );
            raw_gap && (line.trim_end().ends_with(',') || (!prev_punct && !next_punct))
        } else {
            raw_gap
        };
        // Blank source lines survive the rebuild as empty lines:
        // TokenStreams carry no blank tokens, but span line numbers jump
        // over them, and blank lines are significant (a blank line severs
        // a `#` doc block from its FUNC). Finalize any open line, then
        // emit one empty line per skipped line. Degenerate spans never
        // gap, so synthetic streams are unaffected.
        if !in_guard
            && !in_interpolation
            && let Some(prev) = *last_span_end
            && span.start().line > prev.line + 1
        {
            finalize_line(lines, line, capture_has_inner);
            for _ in prev.line + 1..span.start().line {
                lines.push(String::new());
            }
        }
        // A RUN step consumes the rest of its source line as shell text
        // (`RUN echo && ls` stays one step), but any token opening on a later
        // line starts a new statement: without this, `RUN echo hi` followed by
        // `WRITE x` : or by a punctuation-led statement like `$count = 1` :
        // would glue into a single shell command. Punctuation must participate
        // too: `$`/`#` would otherwise advance `last_span_end` and blind the
        // check for the tokens that follow them on the same line.
        if !in_guard
            && last_span_end.is_some_and(|prev| span.start().line > prev.line)
            && !line.trim().is_empty()
            && line_is_run_context(line.trim())
        {
            finalize_line(lines, line, capture_has_inner);
        }
        // A same-line `#` comment owns the rest of its rendered
        // line: a token opening on a later source line starts a new
        // rendered line instead of gluing onto the comment text
        // (literal continuations have no arm of their own to split).
        if !in_guard
            && !in_interpolation
            && last_span_end.is_some_and(|prev| span.start().line > prev.line)
        {
            finalize_open_hash_comment(line, lines, capture_has_inner);
        }
        match tt {
            TokenTree::Group(g) => {
                // Captured before `on_group` resets: a trailing `:`
                // continues an expression only inside a declaration
                // type (`LET $x:`), which the bracket arm consults.
                let decl_in_type = decl.phase == DeclPhase::InType;
                decl.on_group();
                block_run.clear();
                if let Some((open, close)) = delim_pair(g.delimiter()) {
                    match g.delimiter() {
                        Delimiter::Brace => {
                            let trimmed = line.trim_end();

                            // 1. Interpolation context: ${var} or #{expr}
                            //    Keep the entire expression on one line.
                            if trimmed.ends_with('$') || trimmed.ends_with('#') {
                                push_fragment(line, &open.to_string(), false);
                                *last_was_command = false;
                                let mut inner_span_end = None;
                                walk(
                                    g.stream(),
                                    line,
                                    lines,
                                    last_was_command,
                                    true,
                                    in_guard,
                                    capture_has_inner,
                                    &mut inner_span_end,
                                    false,
                                    decl,
                                );
                                push_fragment(line, &close.to_string(), false);
                            }
                            // 2. Template placeholder: {{ env:KEY }}
                            //    Rust lexes this as nested brace groups.
                            else if is_template_group(&g) {
                                emit_template_placeholder(
                                    &g,
                                    line,
                                    span,
                                    gap_space,
                                    in_guard,
                                    last_span_end,
                                );
                            }
                            // 3. DSL statement block: WITH_IO [...] {, FOR ..., LET ...
                            //    Attach opening brace to the current line, then walk body.
                            else if !trimmed.is_empty() {
                                let inner_statement_context = !is_map_literal_brace(&g);
                                push_fragment(line, &open.to_string(), gap_space);
                                finalize_line(lines, line, capture_has_inner);
                                *last_was_command = false;
                                let mut inner_span_end = None;
                                walk(
                                    g.stream(),
                                    line,
                                    lines,
                                    last_was_command,
                                    false,
                                    in_guard,
                                    capture_has_inner,
                                    &mut inner_span_end,
                                    inner_statement_context,
                                    decl,
                                );
                                finalize_line(lines, line, capture_has_inner);
                                push_fragment(line, &close.to_string(), false);
                                finalize_line(lines, line, capture_has_inner);
                            }
                            // 4. Standalone / top-level block
                            else {
                                finalize_line(lines, line, capture_has_inner);
                                line.push(open);
                                finalize_line(lines, line, capture_has_inner);
                                *last_was_command = false;
                                let mut inner_span_end = None;
                                walk(
                                    g.stream(),
                                    line,
                                    lines,
                                    last_was_command,
                                    false,
                                    in_guard,
                                    capture_has_inner,
                                    &mut inner_span_end,
                                    !is_map_literal_brace(&g),
                                    decl,
                                );
                                finalize_line(lines, line, capture_has_inner);
                                line.push(close);
                                finalize_line(lines, line, capture_has_inner);
                                *last_was_command = false;
                            }
                        }
                        Delimiter::Bracket => {
                            // A `[` group continues the current statement when it
                            // reads as an expression: argv/bindings right after a
                            // command (`RUN [...]`, `WITH_IO [...]`), or a list
                            // literal after `=`, `IN`, `(`, `[`, `,`. Otherwise
                            // it starts a guard on a new line. This is purely
                            // syntactic so it also holds for synthetic spans
                            // (e.g. `quote!`), where line numbers carry no signal.
                            let trimmed_here = line.trim_end();
                            // A trailing `:` continues the expression
                            // only for a declaration type (`LET $x:`)
                            // or outside statement context (map-literal
                            // values). At statement level a value colon
                            // (`EXPAND a=:`) ends the statement, and a
                            // bracket on the next line is the following
                            // statement's guard, not a list literal.
                            let continues_expr = line_continues_expr(trimmed_here)
                                && (!trimmed_here.ends_with(':')
                                    || decl_in_type
                                    || !statement_context);
                            // A bracket opening on a later line than the
                            // previous token starts a new statement (a
                            // leading guard), even right after a bare
                            // command: without this, `LS` followed by
                            // `[env:X] ECHO` glues into `LS [env:X]`,
                            // dropping the guard or failing arity.
                            // Expression continuations (`=`/`IN`/etc.)
                            // still attach across lines.
                            let opens_new_line = last_span_end
                                .map(|prev| span.start().line > prev.line)
                                .unwrap_or(false);
                            if (*last_was_command && !opens_new_line) || continues_expr {
                                // First bracket group after a command: attach to the command
                                // (e.g., INHERIT_ENV [keys], WITH_IO [bindings]).
                                // Same-line groups elsewhere attach as expressions.
                                push_fragment(line, &open.to_string(), gap_space);
                                let mut inner_span_end = None;
                                walk(
                                    g.stream(),
                                    line,
                                    lines,
                                    last_was_command,
                                    false,
                                    in_guard,
                                    capture_has_inner,
                                    &mut inner_span_end,
                                    false,
                                    decl,
                                );
                                // A synthesized `]` never glues onto
                                // a same-line `#` comment: the close
                                // is comment text there, so the
                                // comment line finalizes first.
                                if !in_guard && !in_interpolation {
                                    finalize_open_hash_comment(line, lines, capture_has_inner);
                                }
                                push_fragment(line, &close.to_string(), false);
                                // Reset so the next bracket group (if any) is recognized as a guard.
                                *last_was_command = false;
                            } else {
                                // Guard bracket (e.g., [bool:true], [env:KEY])
                                // or second bracket group after a command.
                                // Finalize any previous line and render the
                                // guard open/expr/close exactly like the
                                // string grammar reads them (a guard_line may
                                // span lines; it guards the next element).
                                // But do NOT finalize after `]`: the grammar
                                // joins a guard block's `]` to its `{` with
                                // gap only, so the brace must attach to the
                                // `]` line or the enclosing block misparses
                                // (misreported at its opener).
                                finalize_line(lines, line, capture_has_inner);
                                push_fragment(line, &open.to_string(), gap_space);
                                finalize_line(lines, line, capture_has_inner);
                                let mut inner_span_end = None;
                                walk(
                                    g.stream(),
                                    line,
                                    lines,
                                    last_was_command,
                                    false,
                                    true,
                                    capture_has_inner,
                                    &mut inner_span_end,
                                    false,
                                    decl,
                                );
                                finalize_line(lines, line, capture_has_inner);
                                push_fragment(line, &close.to_string(), false);
                            }
                        }
                        _ => {
                            // A `(` group after an uppercase non-command head
                            // is a bare call: push it contiguously so the
                            // string grammar routes `FOO(...)` to
                            // `call_statement`, except when source spans
                            // show a real gap (`FOO (` stays an instruction).
                            // Commands keep existing spacing (`ECHO (1 + 2)`).
                            // Note: this bypasses `push_fragment`, whose
                            // `needs_space` heuristic would re-insert the
                            // space we are deliberately dropping.
                            let attach_call = open == '('
                                && trailing_call_head(line)
                                && last_span_end
                                    .map(|prev| prev == span.start())
                                    .unwrap_or(true);
                            // Guard parens glue unconditionally: the
                            // atomic context admits no gaps around them.
                            let guard_paren = in_guard && (open == '(' || open == ')');
                            if attach_call || guard_paren {
                                line.push(open);
                            } else {
                                push_fragment(
                                    line,
                                    &open.to_string(),
                                    *last_was_command || gap_space,
                                );
                            }
                            *last_was_command = false;
                            let mut inner_span_end = None;
                            walk(
                                g.stream(),
                                line,
                                lines,
                                last_was_command,
                                in_interpolation,
                                in_guard,
                                capture_has_inner,
                                &mut inner_span_end,
                                false,
                                decl,
                            );
                            // A synthesized `)` never glues onto a
                            // same-line `#` comment: the close is
                            // comment text there, so the comment
                            // line finalizes first. Guards and
                            // interpolations stay on one line.
                            if !in_guard && !in_interpolation {
                                finalize_open_hash_comment(line, lines, capture_has_inner);
                            }
                            if in_guard && close == ')' {
                                line.push(close);
                            } else {
                                push_fragment(line, &close.to_string(), *last_was_command);
                            }
                        }
                    }
                } else {
                    let mut inner_span_end = None;
                    walk(
                        g.stream(),
                        line,
                        lines,
                        last_was_command,
                        in_interpolation,
                        in_guard,
                        capture_has_inner,
                        &mut inner_span_end,
                        statement_context,
                        decl,
                    );
                }
                *last_span_end = Some(span.end());
            }
            TokenTree::Literal(lit) => {
                decl.on_literal();
                let frag = lit.to_string();
                // Fused string runs: Rust lexes `"""..."""` as adjacent
                // string literals, and the string grammar reads contiguous
                // literals with no gap. Rebuilding them spaced would glue a
                // different value (or shred a block), so a literal with
                // no span gap before it fuses verbatim instead. Spaced literals
                // keep their separating space. Synthetic (`quote!`) spans
                // carry no adjacency signal, so they always take the spaced
                // reading. Once a fused run opens a `"""` block, the
                // raw-mode branch above rebuilds the shredded payload
                // tokens verbatim until the close. Inner-quoted runs must
                // still tokenize as valid `rustc` tokens (`//` there is a
                // stripped Rust comment, not payload); see the walker
                // header.
                let contiguous = span.start() != span.end()
                    && prev_end_before
                        .map(|prev| prev == span.start())
                        .unwrap_or(false);
                // Adjacency is only proof when the previous token
                // carried a real span: synthetic streams alias every
                // span onto the call site and keep the spaced
                // reading (`ECHO "a"`, never `ECHO"a"`).
                let fuse = contiguous && prev_nondegenerate;
                // Contiguous quote junctions fuse regardless of context;
                // structural junctions inside guards glue for the same
                // reason: the grammar takes no gap in either spot.
                if fuse || in_guard && line.trim_end().ends_with(['(', ',', '[', ':', '|', '$']) {
                    line.push_str(&frag);
                } else {
                    push_fragment(line, &frag, *last_was_command || gap_space);
                }
                *last_was_command = false;
                *last_span_end = Some(span.end());
                // Track the contiguous literal run for block opening:
                // a gap starts a fresh run and the non-literal arms
                // clear it. The shared tail scan finds an open segment
                // anywhere in the run (a glued prefix ahead of `"""`
                // hides nothing, and a dangling quote from a spanning
                // literal opens raw collection just like a block).
                // Trimming to the tail boundary keeps only the active
                // segment. A clean run is retained, not cleared: a
                // shredded `"""` opening arrives as individually clean
                // pieces (`""` then `"...`) that only read as a block
                // once accumulated, and the raw branch above trims
                // from there on.
                if !contiguous {
                    block_run.clear();
                }
                block_run.push_str(&frag);
                if !in_guard && !in_interpolation {
                    match crate::tok::scan_buffer_tail(&block_run) {
                        (
                            start,
                            crate::tok::BufferTail::OpenBlock(_)
                            | crate::tok::BufferTail::OpenQuote(_),
                        ) => {
                            block_run.drain(..start);
                            open_block = true;
                        }
                        (_, crate::tok::BufferTail::Clean) => {
                            open_block = false;
                        }
                    }
                }
            }
            TokenTree::Punct(p) => {
                block_run.clear();
                let ch = p.as_char();
                let mut force_space = gap_space || (*last_was_command && ch != ';');
                // Glued dashes in RUN shell text stay glued (`W-XYZ`):
                // `Spacing::Alone` only means "followed by a non-punct",
                // not "gapped", so an adjacent non-degenerate `-` must
                // not invent a space. Degenerate spans (`quote!`, all
                // zero-width) carry no adjacency signal and keep the
                // spaced reading, which shell flags need.
                let dash_glued = last_span_end.is_some_and(|prev| prev == span.start())
                    && span.start() != span.end();
                if ch == '-'
                    && p.spacing() == Spacing::Alone
                    && !dash_glued
                    && line_is_run_context(line)
                    && matches!(next, Some(TokenTree::Ident(_) | TokenTree::Literal(_)))
                    && let Some(prev) = line.chars().rev().find(|c| !c.is_whitespace())
                    && (prev.is_ascii_alphanumeric() || matches!(prev, ')' | ']' | '"' | '\''))
                {
                    force_space = true;
                }
                // A `#` comment opening on a later line starts a new
                // rebuilt line, so contiguous doc blocks above `FUNC`
                // stay one-comment-per-line for `func_docs` collection.
                // Same-line `#` (`#var` interpolation, `#{expr}`) keeps
                // gluing; guards keep gluing (never a comment there).
                if ch == '#'
                    && !in_guard
                    && !in_interpolation
                    && !line.trim().is_empty()
                    && last_span_end.is_some_and(|prev| span.start().line > prev.line)
                {
                    finalize_line(lines, line, capture_has_inner);
                }
                // A `$var` mutate statement opening on a later line starts
                // a new statement, mirroring the Ident arm: without this,
                // `$x = 1` after a complete step glues onto its line.
                // Restricted to `$`+Ident (`${..}` interpolation has a
                // Group next, `=` continuations await) so same-line args
                // (`ECHO $x`) and interpolation never split.
                if ch == '$'
                    && matches!(next, Some(TokenTree::Ident(_)))
                    && !line.trim().is_empty()
                    && !line_is_run_context(line.trim())
                    && !line_awaits_inner_command(line.trim())
                    && last_span_end.is_some_and(|prev| span.start().line > prev.line)
                {
                    finalize_line(lines, line, capture_has_inner);
                }
                // Atomic guard context admits no implicit gaps around
                // structural punctuation: push directly instead of
                // letting `push_fragment` invent spacing the grammar
                // cannot skip. (No trailing space can exist here: pushes
                // never leave any, so gluing is always faithful.)
                let starts_hash_brace = ch == '#'
                    && span.start() != span.end()
                    && matches!(
                        next,
                        Some(TokenTree::Group(g))
                            if g.delimiter() == Delimiter::Brace
                                && span.end() == g.span().start()
                    );
                let hash_glued_prev = ch == '#'
                    && (statement_context || starts_hash_brace)
                    && !line.trim().is_empty()
                    && span.start() != span.end()
                    && prev_nondegenerate
                    && prev_end_before == Some(span.start());
                // A generic close `>` followed by `=` starts the
                // assignment; it must not fuse into `>=`. Compact
                // source (`LIST<STRING> =`) lexes the pair jointly,
                // so spacing alone cannot tell this from a written
                // `>=` operator: the declaration type state can (the
                // preceding `>` closed the outermost generic of a
                // LET/CONST annotation). Outside a type tail, a joint
                // `>` keeps the operator.
                let gt_eq_split = ch == '='
                    && !in_guard
                    && idx > 0
                    && matches!(&tokens[idx - 1], TokenTree::Punct(prev) if prev.as_char() == '>')
                    && decl.gt_eq_split(true);
                if (in_guard && matches!(ch, '(' | ')' | ',' | '[' | ']' | ':' | '|' | '$'))
                    || hash_glued_prev
                    || (glue_after_hash && ch != ';')
                {
                    line.push(ch);
                } else if gt_eq_split {
                    if !line.is_empty() && !line.ends_with(' ') {
                        line.push(' ');
                    }
                    line.push('=');
                } else {
                    push_fragment(line, &ch.to_string(), force_space);
                }
                *last_was_command = false;
                *last_span_end = Some(span.end());
                decl.on_punct(ch, p.spacing(), in_guard, in_interpolation);
                if hash_glued_prev && !starts_hash_brace {
                    glued_hash_end = Some(span.end());
                }
                // Only a glued brace group keeps the `#{expr}` reading.
                if ch == '#'
                    && !hash_glued_prev
                    && !in_guard
                    && !in_interpolation
                    && span.start() != span.end()
                    && !starts_hash_brace
                {
                    hash_comment_line = Some(span.start().line);
                }
                // `;` ends statements everywhere except inside guards,
                // where the key charset admits it literally.
                if ch == ';' && !in_guard {
                    finalize_line(lines, line, capture_has_inner);
                }
            }
            TokenTree::Ident(ident) => {
                block_run.clear();
                let ident_text = ident.to_string();
                if in_interpolation {
                    push_fragment(line, &ident_text, false);
                    *last_was_command = false;
                    idx += 1;
                    continue;
                }
                // A RUN step consumes the rest of its source line as shell
                // text, but an ident opening on a later line starts a new
                // statement: the hoisted check at the top of the loop already
                // finalized the RUN line, so statement detection below sees a
                // fresh line.
                let is_command = super::Command::parse(&ident_text).is_some();
                // LET and FOR introduce new statements but aren't in the Command enum.
                // They must still trigger line finalization so they start on a new line.
                // The same holds for the other structural statements parsed by PEG
                // rules rather than plain-command lowering (AWAIT, CANCEL, FUNC,
                // RETURN, WHILE, BREAK, CONTINUE): without this, `FUNC`
                // after `MKDIR dist` would glue onto the same line.
                let is_new_statement = super::Command::is_statement_keyword(&ident_text);
                // A bare `NAME(...)` call opens a statement when it starts a
                // new source line with an empty continuation state. This
                // mirrors the string grammar, where statement calls begin
                // lines: `GREET("ada")` after `WRITE a.txt hi` must split,
                // while `ECHO GREET("ada")` (same line, argument position)
                // and `LET $r: STRING = GREET("ada")` (after `=`) stay glued.
                // `FOO (` with a space is not a call (calls need a joint paren), so a
                // gap between the head and the paren group opts out.
                let is_call_statement_start = !is_command
                    && is_upper_func_head(&ident_text)
                    && matches!(
                        next,
                        Some(TokenTree::Group(g))
                            if g.delimiter() == Delimiter::Parenthesis
                    )
                    && {
                        let head_end = span.end();
                        match next {
                            Some(TokenTree::Group(g)) => {
                                let paren_start = g.span().start();
                                paren_start.line == head_end.line
                                    && paren_start.column == head_end.column
                            }
                            _ => false,
                        }
                    };
                // A qualified `MODULE::NAME(...)` call opens a statement
                // under the same conditions: the head starts at the module
                // identifier, so look ahead over `::`, the name, and the
                // paren group. Without this, `MOCK::READ_CSV(..)` after a
                // complete statement glues onto its line (the module ident
                // alone matches neither the keyword nor the bare-call rule).
                let is_qualified_call_start = is_upper_func_head(&ident_text)
                    && matches!(next, Some(TokenTree::Punct(p)) if p.as_char() == ':')
                    && matches!(tokens.get(idx + 2), Some(TokenTree::Punct(p)) if p.as_char() == ':')
                    && matches!(tokens.get(idx + 3), Some(TokenTree::Ident(_)))
                    && matches!(
                        tokens.get(idx + 4),
                        Some(TokenTree::Group(g))
                            if g.delimiter() == Delimiter::Parenthesis
                    );
                let trimmed = line.trim();
                let trimmed_empty = trimmed.is_empty();
                let line_requires_inner = line_expects_inner_command(trimmed);
                // A line ending in `=` (or the `IN` of a FOR header) expects an
                // expression next: `LET $o: STRING = ECHO hi`,
                // `LET $r: STRING = F()`,
                // `LET $t: HANDLE<T> = ASYNC ...`, `FOR $x: STRING IN [...]`.
                // A trailing `ASYNC` expects its command the same way:
                // without this, `LET $t: HANDLE<VOID> = ASYNC ECHO hi` splits
                // the command onto its own line and misparses.
                // A statement keyword there continues the line instead of
                // starting a new one.
                let trimmed_end = trimmed.trim_end();
                let last_word = trimmed_end.split_whitespace().last();
                let expects_expr = trimmed_end.ends_with('=')
                    || last_word == Some(KEYWORD_IN)
                    || last_word == Some(KEYWORD_ASYNC)
                    || line_ends_in_timeout_duration(trimmed_end);
                let mut should_finalize = false;
                // ELSE always appends to current line : grammar handles } \n ELSE via blank*
                // IF after ELSE stays on same line (ELSE IF clause)
                if ident_text == KEYWORD_ELSE
                    || (ident_text == KEYWORD_IF && trimmed.ends_with(KEYWORD_ELSE))
                {
                    should_finalize = false;
                // Guard idents are values, never statements: even a
                // command-named value (`LS`) or a guard call (`not(`)
                // must glue, so the split rules below stay quiet here.
                } else if is_new_statement && !in_guard && !trimmed_empty && !expects_expr {
                    // A statement keyword opening on a later source line
                    // starts a new statement unless the line still awaits
                    // its inner command (bare wrapper head, bindings
                    // without command, `=`/`IN`/duration continuations).
                    // Same-line occurrences keep gluing (wrapper
                    // continuations like `ISOLATED ECHO hi`).
                    // Degenerate spans (synthetic `call_site`/`quote!`
                    // streams where every token reports the same
                    // position) carry no line signal: fall back to
                    // splitting, preserving the old behavior there.
                    // Degeneracy is a zero-width or aliased predecessor,
                    // never mere adjacency: real tokens butt joint
                    // (`K:IF` in an EXPAND override) with no gap, and
                    // the keyword there is an argument, not a statement.
                    let new_line = last_span_end
                        .map(|prev| span.start().line > prev.line)
                        .unwrap_or(false);
                    let spans_degenerate =
                        last_span_end.is_some() && (!prev_nondegenerate || prev_aliased);
                    should_finalize = !line_is_run_context(trimmed)
                        && !line_awaits_inner_command(trimmed)
                        && (new_line || spans_degenerate);
                }
                // Bare and qualified calls split like keywords when they open
                // a new source line after a complete statement. Same-line
                // occurrences (command arguments, parenthesized groups)
                // attach instead. A head continuing a `MODULE::` qualifier
                // never splits: `MOCK::` plus `READ_CSV(` is one call head
                // (the split, if any, already happened at the module ident).
                if (is_call_statement_start || is_qualified_call_start)
                    && !in_guard
                    && !trimmed_empty
                    && !expects_expr
                    && !line_is_run_context(trimmed)
                    && !trimmed_end.ends_with(MODULE_SEPARATOR)
                    && last_span_end.is_some_and(|prev| span.start().line > prev.line)
                {
                    should_finalize = true;
                }
                if is_command
                    && !trimmed_empty
                    && *capture_has_inner
                    && line_requires_inner
                    && ident_text != KEYWORD_ASYNC
                {
                    finalize_line(lines, line, capture_has_inner);
                }
                if should_finalize {
                    finalize_line(lines, line, capture_has_inner);
                }
                // Statement-leading exactly when the rebuilt line is
                // blank at push time (after any finalize above), or
                // carries only leading guards (`[bool:true] LET ...`
                // reaches here with a lone `]` line).
                let leading = statement_context
                    && !in_guard
                    && !in_interpolation
                    && (line.trim().is_empty() || line_is_only_leading_guards(line));
                decl.on_ident(&ident_text, leading);
                // Guard structural punctuation glues to the next token:
                // `(env`, `,env` need no space (the grammar takes none),
                // while word-word junctions keep source spacing below.
                if (in_guard && line.trim_end().ends_with(['(', ',', '[', ':', '|', '$']))
                    || glue_after_hash
                {
                    line.push_str(&ident_text);
                } else {
                    push_fragment(line, &ident_text, *last_was_command || gap_space);
                }
                if is_command
                    && line_expects_inner_command(line)
                    && !matches!(
                        Command::parse(&ident_text),
                        Some(cmd) if cmd.expects_inner_command()
                    )
                {
                    *capture_has_inner = true;
                }
                *last_was_command = is_new_statement;
                *last_span_end = Some(span.end());
            }
        }
        idx += 1;
    }
}

/// Split an optional leading `modules: [A, B]` prefix off a braced macro
/// token stream. The names declare opaque modules (membership unknown at
/// compile time) for the `oxdock!` parse; the remainder walks as DSL.
/// Returns no names when the stream opens with anything else, so plain
/// scripts pass through untouched.
pub fn split_modules_prefix(ts: &TokenStream2) -> DiagnosticResult<(Vec<String>, TokenStream2)> {
    use std::iter::FromIterator;
    let mut tokens: Vec<TokenTree> = ts.clone().into_iter().collect();
    let prefix = match tokens.as_slice() {
        [
            TokenTree::Ident(head),
            TokenTree::Punct(colon),
            TokenTree::Group(list),
            ..,
        ] if head == "modules"
            && colon.as_char() == ':'
            && list.delimiter() == Delimiter::Bracket =>
        {
            let mut names = Vec::new();
            for item in list.stream().into_iter() {
                match item {
                    TokenTree::Ident(name) => names.push(name.to_string()),
                    TokenTree::Punct(comma) if comma.as_char() == ',' => {}
                    other => {
                        return Err(macro_diag::macro_input_modules_prefix_other(
                            &other.to_string(),
                        ));
                    }
                }
            }
            names
        }
        _ => return Ok((Vec::new(), ts.clone())),
    };
    tokens.drain(..3);
    // An optional comma separates the prefix from the script body.
    if let Some(TokenTree::Punct(comma)) = tokens.first()
        && comma.as_char() == ','
    {
        tokens.drain(..1);
    }
    Ok((prefix, TokenStream2::from_iter(tokens)))
}

/// Convert a braced Rust token stream into textual DSL lines. Infallible:
/// the walker only rebuilds spacing, so every token stream renders.
pub fn script_from_braced_tokens(ts: &TokenStream2) -> String {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut last_was_command = false;
    let mut capture_has_inner = false;
    let mut last_span_end = None;
    let mut decl = DeclTypeState::default();
    walk(
        ts.clone(),
        &mut current,
        &mut lines,
        &mut last_was_command,
        false,
        false,
        &mut capture_has_inner,
        &mut last_span_end,
        true,
        &mut decl,
    );
    finalize_line(&mut lines, &mut current, &mut capture_has_inner);
    lines.join("\n")
}

/// Parse a braced token stream directly into DSL steps.
/// Requires a lowering function : callers must provide it.
/// Returns [`DiagnosticResult`] (unlike the string entry points'
/// `ParseResult`) because macro-side failures carry the head
/// token span enrichment, which has no `ParseError` channel: the
/// `ParseError` text rides verbatim under
/// [`macro_diag::macro_input_parse_failed`], and the caller keeps
/// its own span handle for `syn::Error` squiggles.
pub fn parse_braced_tokens(
    ts: &TokenStream2,
    lower: impl Fn(&str, Vec<crate::Arg>) -> crate::ParseResult<crate::StepKind>,
) -> DiagnosticResult<Vec<Step>> {
    Ok(parse_braced_tokens_with_exports(ts, lower)?.steps)
}

/// Parse a braced token stream with single-file `EXPORT` metadata and
/// `#` doc comments for top-level `FUNC`s, mirroring
/// [`crate::parse_script_with_exports`]. `#` comment lines survive the
/// `walk()` rebuild as literal `# ...` lines (like the existing `#cmd`
/// comment test), so `func_docs` collection sees the same text the
/// string path would.
pub fn parse_braced_tokens_with_exports(
    ts: &TokenStream2,
    lower: impl Fn(&str, Vec<crate::Arg>) -> crate::ParseResult<crate::StepKind>,
) -> DiagnosticResult<crate::ParsedScript> {
    let script = script_from_braced_tokens(ts);
    // The string rebuild loses per token positions. Forward the head
    // token coordinates so failures still carry a macro position; the
    // caller keeps its own span handle for `syn::Error` squiggles.
    let head_ctx = ts.clone().into_iter().next().map(|t| {
        let start = t.span().start();
        crate::SpanContext::from_compiler_span(
            start.line.max(1),
            Some(start.column.saturating_add(1)),
            Some(start.column.saturating_add(1)),
            t.span(),
        )
    });
    crate::parse_script_with_exports(&script, lower).map_err(|e| {
        let e = match &head_ctx {
            Some(ctx) => e.with_span(ctx),
            None => e,
        };
        macro_diag::macro_input_parse_failed(&e.to_string())
    })
}

/// Parse a braced token stream with an explicit module table, so
/// qualified calls resolve exactly like the string pathway with the
/// same table. `parse_braced_tokens` stays table-free for callers
/// without host modules. Same [`DiagnosticResult`] carrier as the
/// other braced entry points (macro-side span enrichment).
pub fn parse_braced_tokens_with_modules(
    ts: &TokenStream2,
    lower: impl Fn(&str, Vec<crate::Arg>) -> crate::ParseResult<crate::StepKind>,
    reserved_names: std::collections::HashSet<String>,
    modules: crate::ModuleTable,
) -> DiagnosticResult<Vec<Step>> {
    Ok(parse_braced_tokens_with_modules_and_exports(ts, lower, reserved_names, modules)?.steps)
}

/// Parse a braced token stream with an explicit module table plus
/// single-file `EXPORT` metadata and `#` doc comments, mirroring
/// [`crate::parse_script_with_modules_and_exports`]. Future MCP hosts
/// reading braced input get the same `exports` + `func_docs` the file
/// path provides today.
pub fn parse_braced_tokens_with_modules_and_exports(
    ts: &TokenStream2,
    lower: impl Fn(&str, Vec<crate::Arg>) -> crate::ParseResult<crate::StepKind>,
    reserved_names: std::collections::HashSet<String>,
    modules: crate::ModuleTable,
) -> DiagnosticResult<crate::ParsedScript> {
    let script = script_from_braced_tokens(ts);
    let head_ctx = ts.clone().into_iter().next().map(|t| {
        let start = t.span().start();
        crate::SpanContext::from_compiler_span(
            start.line.max(1),
            Some(start.column.saturating_add(1)),
            Some(start.column.saturating_add(1)),
            t.span(),
        )
    });
    crate::parse_script_with_modules_and_exports(&script, lower, reserved_names, modules).map_err(
        |e| {
            let e = match &head_ctx {
                Some(ctx) => e.with_span(ctx),
                None => e,
            };
            macro_diag::macro_input_parse_failed(&e.to_string())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StepKind;
    use indoc::indoc;
    use quote::quote;

    /// Mock lowering for macro_input tests.
    fn mock_lower(name: &str, args: Vec<crate::Arg>) -> crate::ParseResult<StepKind> {
        crate::test_lower_mock::lower(name, args)
    }

    #[test]
    fn synthesized_generic_close_does_not_fuse_with_assignment() {
        // `quote!`-generated `LIST<STRING> =` carries puncts on one
        // shared span, and compact source lexes `>=` jointly;
        // rebuilding must still keep `> =` split instead of lexing
        // the `>=` operator.
        let ts = quote! { LET $args : LIST<STRING> = []; };
        let script = script_from_braced_tokens(&ts);
        assert!(script.contains("> ="), "generic close fused: {script:?}");
        assert!(!script.contains(">="), "generic close fused: {script:?}");
        let braced = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
        let string =
            crate::parse_script("LET $args: LIST<STRING> = []", mock_lower).expect("string parse");
        assert_eq!(braced, string, "pathways must agree (rebuilt: {script:?})");
    }

    #[test]
    fn guarded_generic_declarations_split_assignment() {
        // `[bool:true] LET ...` reaches LET with a lone `]` rebuilt line:
        // the declaration must still arm, for LET and CONST alike.
        for text in [
            "[bool:true] LET $args: LIST<STRING> = [];",
            "[bool:true] CONST $args: LIST<STRING> = [];",
        ] {
            let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
            let script = script_from_braced_tokens(&ts);
            assert!(script.contains("> ="), "guarded close fused: {script:?}");
            assert!(!script.contains(">="), "guarded close fused: {script:?}");
        }
        let text = "[bool:true] LET $args: LIST<STRING> = [];";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let braced = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
        let string = crate::parse_script("[bool:true] LET $args: LIST<STRING> = []", mock_lower)
            .expect("string parse");
        assert_eq!(braced, string, "pathways must agree");
    }

    #[test]
    fn stacked_guards_split_generic_assignment() {
        // Stacked leading guards (`[bool:true] [unix] LET ...`) reach
        // LET with a mixed `]` / `[...]` rebuilt line; the type state
        // must still arm so `> =` splits instead of fusing.
        let text = "[bool:true] [unix] LET $args: LIST<STRING> = [];";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let script = script_from_braced_tokens(&ts);
        assert!(
            script.contains("> ="),
            "stacked-guard close fused: {script:?}"
        );
        assert!(
            !script.contains(">="),
            "stacked-guard close fused: {script:?}"
        );

        // The same shape with grammar-valid stacked guards parses
        // end to end and agrees with the string pathway.
        let text = "[bool:true] [env:OXDOCK_X] LET $args: LIST<STRING> = [];";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let braced = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
        let string = crate::parse_script(
            "[bool:true] [env:OXDOCK_X] LET $args: LIST<STRING> = []",
            mock_lower,
        )
        .expect("string parse");
        assert_eq!(braced, string, "pathways must agree");
    }

    #[test]
    fn quoted_brackets_in_leading_guard_do_not_fuse_generic_close() {
        // `[$x == "["] LET ...`: the `[` inside the quoted guard string
        // must not move bracket depth, or the declaration never arms
        // and `LIST<STRING> =` fuses into `LIST<STRING> >=`. The `]`
        // spelling and an escaped quote are covered the same way.
        assert!(line_is_only_leading_guards(r#"[$x == "["]"#));
        assert!(line_is_only_leading_guards(r#"[$x == "]"]"#));
        assert!(line_is_only_leading_guards(r#"[$x == "a\"[b"]"#));
        assert!(!line_is_only_leading_guards(r#"[$x == "["] LET"#));
        for text in [
            r#"[$x == "["] LET $args: LIST<STRING> = [];"#,
            r#"[$x == "]"] LET $args: LIST<STRING> = [];"#,
            r#"[$x == "a\"[b"] LET $args: LIST<STRING> = [];"#,
            r"[$x == '['] LET $args: LIST<STRING> = [];",
        ] {
            let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
            let script = script_from_braced_tokens(&ts);
            assert!(
                script.contains("> ="),
                "quoted-bracket close fused: {script:?}"
            );
            assert!(
                !script.contains(">="),
                "quoted-bracket close fused: {script:?}"
            );
        }
    }

    #[test]
    fn written_greater_equal_in_value_expression_does_not_split() {
        // The type-state split must not fire outside a LET/CONST type
        // annotation: a colon-prefixed map value carrying `<` before
        // a written `>=` keeps the operator intact.
        let text = "LET $m = { k: $a < $b && $c >= $d };";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let script = script_from_braced_tokens(&ts);
        assert!(script.contains(">="), "written >= split apart: {script:?}");
        assert!(
            !script.contains("> ="),
            "written >= split apart: {script:?}"
        );
    }

    #[test]
    fn map_key_named_const_does_not_split_greater_equal() {
        // `CONST` as a map key is not a statement-leading declaration:
        // the prefix never arms, so the written `>=` survives.
        let text = "LET $m = { CONST: $a < $b && $c >= $d };";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let script = script_from_braced_tokens(&ts);
        assert!(script.contains(">="), "written >= split apart: {script:?}");
        assert!(
            !script.contains("> ="),
            "written >= split apart: {script:?}"
        );
    }

    #[test]
    fn non_declaration_let_does_not_arm_type_state_across_lines() {
        // `ECHO LET` is a command argument, not a declaration: the
        // state must not stay armed into the next line's comparison.
        let text = "ECHO LET\nIF $a >= $b { ECHO hi }";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let script = script_from_braced_tokens(&ts);
        assert!(script.contains(">="), "written >= split apart: {script:?}");
        assert!(
            !script.contains("> ="),
            "written >= split apart: {script:?}"
        );
    }

    #[test]
    fn multiline_generic_type_annotation_splits_assignment() {
        // The annotation wraps after the type: line flushing must not
        // lose the state, and the assignment split must still fire.
        let text = "LET $args: LIST<STRING>\n= [];";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let script = script_from_braced_tokens(&ts);
        assert!(!script.contains(">="), "generic close fused: {script:?}");
        let braced = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
        let string =
            crate::parse_script("LET $args: LIST<STRING> = []", mock_lower).expect("string parse");
        assert_eq!(braced, string, "pathways must agree (rebuilt: {script:?})");

        // Nested generics: only the outermost close splits.
        let nested = "LET $m: MAP<STRING, LIST<STRING>> = [];";
        let ts: proc_macro2::TokenStream = nested.parse().expect("tokens");
        let script = script_from_braced_tokens(&ts);
        assert!(!script.contains(">>="), "nested close fused: {script:?}");
        assert!(
            script.contains("> ="),
            "outer close did not split: {script:?}"
        );
    }

    #[test]
    fn union_and_default_type_spellings_split_assignment() {
        // Type-internal tokens (union `|`, literal-union members,
        // the `...` rest marker, field-default `=`/`-`) must not
        // reset the declaration state before the outermost `>`:
        // the assignment `=` after it still splits off the close.
        // Compact token text (lexes `>=` jointly) against the
        // spaced string pathway, which is the only spelling the
        // text parser itself accepts.
        for (text, spaced) in [
            (
                "LET $x: LIST<STRING | PIPE>=[];",
                "LET $x: LIST<STRING | PIPE> = []",
            ),
            (
                "LET $x: LIST<\"full\" | \"prose\">=[];",
                "LET $x: LIST<\"full\" | \"prose\"> = []",
            ),
            (
                "LET $x: MAP<k: STRING, ...>={};",
                "LET $x: MAP<k: STRING, ...> = {}",
            ),
            (
                "LET $x: MAP<k: INT = -1>={};",
                "LET $x: MAP<k: INT = -1> = {}",
            ),
            (
                "LET $x: LIST<STRING> | LIST<INT>=[];",
                "LET $x: LIST<STRING> | LIST<INT> = []",
            ),
            (
                "LET $x: \"full\" | \"prose\"=\"full\";",
                "LET $x: \"full\" | \"prose\" = \"full\"",
            ),
        ] {
            let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
            let script = script_from_braced_tokens(&ts);
            assert!(
                !script.contains(">="),
                "type close fused with assignment: {script:?} (from {text:?})"
            );
            let braced = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
            let string = crate::parse_script(spaced, mock_lower).expect("string parse");
            assert_eq!(braced, string, "pathways must agree (rebuilt: {script:?})");
        }
    }

    #[test]
    fn root_field_parses_literal_env_and_helper_forms() {
        for (src, expected) in [
            (
                "name: N, script: \"x\", out_dir: \"y\", root: \"some/dir\"",
                RootSource::Literal("some/dir".to_string()),
            ),
            (
                "name: N, script: \"x\", out_dir: \"y\", root: env!(\"CARGO_MANIFEST_DIR\")",
                RootSource::CargoManifest,
            ),
            (
                "name: N, script: \"x\", out_dir: \"y\", root: guarded_root_from_cargo!()",
                RootSource::CargoManifest,
            ),
            (
                "name: N, script: \"x\", out_dir: \"y\", root: ::oxdock::guarded_root_from_cargo!()",
                RootSource::CargoManifest,
            ),
        ] {
            let input: DslMacroInput = syn::parse_str(src).expect("parse");
            assert_eq!(input.root, Some(expected), "src: {src}");
        }
        let bare: DslMacroInput =
            syn::parse_str("name: N, script: \"x\", out_dir: \"y\"").expect("parse");
        assert_eq!(bare.root, None);
        // The helper macro takes no arguments; anything inside is an error.
        let bad: Result<DslMacroInput, _> = syn::parse_str(
            "name: N, script: \"x\", out_dir: \"y\", root: guarded_root_from_cargo!(1)",
        );
        assert!(
            bad.is_err(),
            "guarded_root_from_cargo! args must be rejected"
        );
    }

    #[test]
    fn leading_guard_after_bare_command_starts_new_line() {
        // A guard opening on a later line than a bare command starts a
        // new statement: without this, `LS` followed by `[env:X] ECHO`
        // glues into `LS [env:X]` and fails arity. Found by multistep
        // fuzz (`LS` + guarded step); real `oxdock!` users hit the same
        // shape writing guarded steps after bare commands.
        let text = "LS\n[env:X] ECHO hi";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let script = script_from_braced_tokens(&ts);
        let braced = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
        let string = crate::parse_script(text, mock_lower).expect("string parse");
        assert_eq!(braced, string, "pathways must agree (rebuilt: {script:?})");
        assert_eq!(braced.len(), 2, "steps split: {script:?}");
        assert!(
            braced[1].guard.is_some(),
            "guard dropped in rebuild: {script:?}"
        );
    }

    #[test]
    fn braced_close_after_hash_comment_starts_new_line() {
        // Rule: a synthesized `)`/`]` close never glues onto a
        // same-line `#` comment (close text inside a comment is
        // comment text to the DSL grammar): the comment line
        // finalizes first and the close opens the next rendered
        // line, exactly like a token opening on a later source
        // line. The string lexer's group balancing happens to
        // count a glued closer inside the comment today; the
        // rebuild must not rely on that accident.
        for (text, close_line) in [
            (
                "IF ($a == 1 &&\n$b == 2 # comment before closing paren\n) {\nECHO hi\n}",
                ") {",
            ),
            (
                "LET $xs: LIST<INT> = [1,\n2 # comment before closing bracket\n]",
                "]",
            ),
        ] {
            let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
            let script = script_from_braced_tokens(&ts);
            assert!(
                script.lines().any(|line| line.trim() == close_line),
                "close must start its own rendered line: {script:?}"
            );
            assert!(
                !script
                    .lines()
                    .any(|line| line.contains('#')
                        && line.contains(close_line.trim_end_matches(" {"))),
                "close must not ride the comment line: {script:?}"
            );
            let braced = parse_braced_tokens(&ts, mock_lower)
                .unwrap_or_else(|e| panic!("braced parse for {text:?}: {e} (rebuilt: {script:?})"));
            let string = crate::parse_script(text, mock_lower)
                .unwrap_or_else(|e| panic!("string parse for {text:?}: {e}"));
            assert_eq!(braced, string, "pathways must agree (rebuilt: {script:?})");
        }
    }

    #[test]
    fn braced_hash_comment_captures_to_end_of_source_line() {
        // Rule (issue #326): `#` text is opaque to end of line. rustc
        // strips a URL's `//`, leaving the comment anchored at `https:`.
        let url_text = "# see https://example.com/issues/1\nECHO hi";
        let ts: proc_macro2::TokenStream = url_text.parse().expect("tokens");
        let script = script_from_braced_tokens(&ts);
        assert_eq!(
            script.lines().next(),
            Some("# see https:"),
            "comment must stay one line: {script:?}"
        );
        let braced = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
        let string = crate::parse_script(url_text, mock_lower).expect("string parse");
        assert_eq!(braced, string, "pathways must agree (rebuilt: {script:?})");
        assert_eq!(braced.len(), 1, "comment adds no step: {script:?}");

        // `//` comments never tokenize; both pathways drop them.
        for text in [
            "# type the doc; see https://example.com/issues/1\nECHO hi",
            "# use { foo } and (bar) and [baz]; done\nECHO hi",
            "#cmd; still comment\nECHO hi",
            "# Does {things}; fast.\nFUNC FOO(): STRING {\nRETURN \"x\"\n}",
            "// comment; still comment\nECHO hi",
            "// use { foo } and (bar) and [baz]; done\nECHO hi",
            "ECHO hi // trailing; comment\nECHO yo",
        ] {
            let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
            let braced = parse_braced_tokens(&ts, mock_lower)
                .unwrap_or_else(|e| panic!("braced parse for {text:?}: {e}"));
            let string = crate::parse_script(text, mock_lower)
                .unwrap_or_else(|e| panic!("string parse for {text:?}: {e}"));
            assert_eq!(braced, string, "pathways must agree on {text:?}");
        }
        // Without `//`, the rebuild is verbatim.
        let text = "# use { foo } and (bar) and [baz]; done\nECHO hi";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        assert_eq!(script_from_braced_tokens(&ts), text);
        // FUNC docs carry the punctuation; it never leaks as steps.
        let text = "# Does {things}; fast.\nFUNC FOO(): STRING {\nRETURN \"x\"\n}";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        match &parse_braced_tokens(&ts, mock_lower).expect("braced parse")[0].kind {
            StepKind::FuncDef { docs, .. } => assert_eq!(
                docs.as_ref().map(|(_, full)| full.as_str()),
                Some("Does {things}; fast.")
            ),
            other => panic!("expected FuncDef, saw {other:?}"),
        }
        // Boundary: `;` outside a comment splits; `#{x}` is not a comment.
        let text = "ECHO a; # note; more\nECHO b";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let steps = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
        assert_eq!(steps.len(), 2, "steps: {steps:?}");
        for (step, want) in steps.iter().zip(["a", "b"]) {
            match &step.kind {
                StepKind::Echo(arg) => assert_eq!(arg.as_str(), want),
                other => panic!("expected Echo, saw {other:?}"),
            }
        }
        let text = "ECHO #{x}\nECHO hi";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let braced = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
        let string = crate::parse_script(text, mock_lower).expect("string parse");
        assert_eq!(braced, string, "`#{{x}}` interpolation must survive");
        // The rejected trailing shape fails on both pathways.
        let text = "ECHO hi # trailing; comment\nECHO yo";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        assert!(
            parse_braced_tokens(&ts, mock_lower).is_err(),
            "braced trailing-`;` comment text must fail like the string form"
        );
        assert!(
            crate::parse_script(text, mock_lower).is_err(),
            "string trailing-`;` comment text must fail (the parity anchor)"
        );
        // Gapped `# {`, multi-line groups, trailing gap comments.
        for text in [
            "# { foo }; bar\nECHO hi",
            "# {json} payload; notes\nECHO hi",
            "# see (\n#   foo\n# ) for details; more\nECHO hi",
            "# shapes {\n#   foo\n# }; done\nECHO hi",
            "LET $m: MAP = {\nkey_path: \"x\" # Fixed; relative\n}\nECHO hi",
            "LET $m: MAP = {\nkey_path: \"x\"#Fixed; relative\n}\nECHO hi",
            "IF ($a == 1 &&\n$b == 2 # note; more\n) {\nECHO hi\n}",
            "IF ($a == 1 &&\n$b == 2#note; more\n) {\nECHO hi\n}",
        ] {
            let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
            let braced = parse_braced_tokens(&ts, mock_lower)
                .unwrap_or_else(|e| panic!("braced parse for {text:?}: {e}"));
            let string = crate::parse_script(text, mock_lower)
                .unwrap_or_else(|e| panic!("string parse for {text:?}: {e}"));
            assert_eq!(braced, string, "pathways must agree on {text:?}");
        }
        // Glued `#` is payload: `;` still splits, blocks still lower.
        for (text, shell) in [
            ("RUN echo a#b; ECHO yo", "echo a#b"),
            ("RUN echo --color=#fff; ECHO yo", "echo --color=#fff"),
        ] {
            let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
            assert_eq!(
                script_from_braced_tokens(&ts),
                format!("RUN {shell};\nECHO yo"),
                "rebuilt: {text:?}"
            );
            let steps = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
            assert_eq!(steps.len(), 2, "steps: {steps:?}");
            match &steps[0].kind {
                StepKind::Run(arg) => assert_eq!(arg.as_str(), shell),
                other => panic!("expected Run, saw {other:?}"),
            }
            match &steps[1].kind {
                StepKind::Echo(arg) => assert_eq!(arg.as_str(), "yo"),
                other => panic!("expected Echo, saw {other:?}"),
            }
        }
        let text = "ECHO a#b; IF true { ECHO ok }";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let steps = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
        assert_eq!(steps.len(), 2, "steps: {steps:?}");
        match &steps[0].kind {
            StepKind::Echo(arg) => assert_eq!(arg.as_str(), "a#b"),
            other => panic!("expected Echo, saw {other:?}"),
        }
        assert!(
            matches!(steps[1].kind, StepKind::If { .. }),
            "block lowering lost: {steps:?}"
        );
        // Glued `#` stays payload inside statement blocks too.
        let text = "IF true {\nRUN echo a#b; ECHO yo\n}";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        assert_eq!(
            script_from_braced_tokens(&ts),
            "IF true {\nRUN echo a#b;\nECHO yo\n}"
        );
        let steps = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
        assert_eq!(steps.len(), 1, "steps: {steps:?}");
        let StepKind::If { then_body, .. } = &steps[0].kind else {
            panic!("expected If, saw {:?}", steps[0].kind);
        };
        assert_eq!(then_body.len(), 2, "then_body: {then_body:?}");
        match &then_body[0].kind {
            StepKind::Run(arg) => assert_eq!(arg.as_str(), "echo a#b"),
            other => panic!("expected Run, saw {other:?}"),
        }
        match &then_body[1].kind {
            StepKind::Echo(arg) => assert_eq!(arg.as_str(), "yo"),
            other => panic!("expected Echo, saw {other:?}"),
        }
        let text = "IF true {\nECHO a#b; IF true { ECHO ok }\n}";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let steps = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
        assert_eq!(steps.len(), 1, "steps: {steps:?}");
        let StepKind::If { then_body, .. } = &steps[0].kind else {
            panic!("expected If, saw {:?}", steps[0].kind);
        };
        assert_eq!(then_body.len(), 2, "then_body: {then_body:?}");
        match &then_body[0].kind {
            StepKind::Echo(arg) => assert_eq!(arg.as_str(), "a#b"),
            other => panic!("expected Echo, saw {other:?}"),
        }
        assert!(
            matches!(then_body[1].kind, StepKind::If { .. }),
            "inner block lowering lost: {then_body:?}"
        );
        // Literal-after-`#` and glued interpolation stay gapless nested.
        let text = "IF true {\nECHO a#1; IF true { ECHO ok }\n}";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let steps = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
        let StepKind::If { then_body, .. } = &steps[0].kind else {
            panic!("expected If, saw {:?}", steps[0].kind);
        };
        assert_eq!(then_body.len(), 2, "then_body: {then_body:?}");
        match &then_body[0].kind {
            StepKind::Echo(arg) => assert_eq!(arg.as_str(), "a#1"),
            other => panic!("expected Echo, saw {other:?}"),
        }
        assert!(
            matches!(then_body[1].kind, StepKind::If { .. }),
            "inner block lowering lost: {then_body:?}"
        );
        let text = "IF true {\nECHO prefix#{x}\n}";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        assert_eq!(
            script_from_braced_tokens(&ts),
            "IF true {\nECHO prefix#{x}\n}"
        );
        // Block-capture braces are statements, not maps.
        let text = "LET $s: STRING = {\nRUN echo a#b; ECHO yo\nRETURN \"ok\"\n}";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        assert_eq!(
            script_from_braced_tokens(&ts),
            "LET $s: STRING = {\nRUN echo a#b;\nECHO yo\nRETURN \"ok\"\n}"
        );
        assert_eq!(
            parse_braced_tokens(&ts, mock_lower)
                .expect("braced parse")
                .len(),
            1
        );
        // RETURN braces with map shape are maps.
        let text = "FUNC FOO(): MAP {\nRETURN {\nkey_path: \"x\"#Fixed; relative\n}\n}";
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        assert_eq!(
            parse_braced_tokens(&ts, mock_lower).expect("braced parse"),
            crate::parse_script(text, mock_lower).expect("string parse"),
            "pathways must agree on {text:?}"
        );
        // Glued `#{expr}` stays gapless in expressions.
        for text in [
            "LET $xs: LIST<STRING> = [prefix#{x}]",
            "LET $m: MAP = { k: prefix#{x} }",
        ] {
            let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
            let script = script_from_braced_tokens(&ts);
            assert!(
                script.contains("prefix#{x}") && !script.contains("prefix #"),
                "rebuilt: {script:?}"
            );
        }
        // Synthetic spans keep the spaced reading after `#`.
        let ts = proc_macro2::TokenStream::from_iter([
            TokenTree::Ident(proc_macro2::Ident::new(
                "ECHO",
                proc_macro2::Span::call_site(),
            )),
            TokenTree::Punct(proc_macro2::Punct::new('#', Spacing::Alone)),
            TokenTree::Ident(proc_macro2::Ident::new(
                "hi",
                proc_macro2::Span::call_site(),
            )),
        ]);
        assert_eq!(script_from_braced_tokens(&ts), "ECHO # hi");
        // Foreign spans exit capture instead of being absorbed.
        let mut ts: proc_macro2::TokenStream = "# note; words\n".parse().expect("tokens");
        ts.extend([
            TokenTree::Ident(proc_macro2::Ident::new(
                "ECHO",
                proc_macro2::Span::call_site(),
            )),
            TokenTree::Ident(proc_macro2::Ident::new(
                "synthetic",
                proc_macro2::Span::call_site(),
            )),
        ]);
        assert_eq!(
            script_from_braced_tokens(&ts),
            "# note; words\nECHO synthetic"
        );
        let mut ts: proc_macro2::TokenStream = "\n\n# note; words\n".parse().expect("tokens");
        ts.extend(
            "ECHO yo"
                .parse::<proc_macro2::TokenStream>()
                .expect("tokens"),
        );
        assert_eq!(script_from_braced_tokens(&ts), "# note; words\nECHO yo");
    }

    #[test]
    fn braced_wrapper_continuations_stay_glued() {
        // Every wrapper that takes a trailing command must rebuild on
        // one line, exactly as the string grammar requires. Regression
        // coverage for the `ASYNC` split and the `TIMEOUT` duration split.
        for text in [
            "TIMEOUT 10s ECHO hi",
            "WITH_IO [stdout=$p] ECHO hi",
            "ISOLATED ECHO hi",
            "RETURN $x",
            "LET $t: HANDLE = ASYNC ECHO hi",
            "LET $o: STRING = AWAIT $t",
            "ASYNC ECHO hi",
            "LET $x: STRING = TIMEOUT 10s ECHO hi",
        ] {
            let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
            let script = script_from_braced_tokens(&ts);
            assert_eq!(script.lines().count(), 1, "{text:?} split: {script:?}");
            let braced = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
            let string = crate::parse_script(text, mock_lower).expect("string parse");
            assert_eq!(braced, string, "pathways must agree on {text:?}");
        }
    }

    #[test]
    fn braced_triple_quote_fuses_to_block() {
        // Rust lexes `"""hi"""` as three adjacent string literals. The
        // walker fuses the quote junction back, so the string grammar
        // reads one block, exactly as the string path does.
        let ts: proc_macro2::TokenStream = "ECHO \"\"\"hi\"\"\"".parse().expect("tokens");
        let script = script_from_braced_tokens(&ts);
        assert_eq!(script, "ECHO \"\"\"hi\"\"\"", "got: {script}");
        let braced = parse_braced_tokens(&ts, mock_lower).expect("parse");
        let string = crate::parse_script("ECHO \"\"\"hi\"\"\"", mock_lower).expect("string parse");
        assert_eq!(braced, string, "braced and string forms must agree");
        match &braced[0].kind {
            StepKind::Echo(arg) => assert_eq!(arg.as_str(), "hi"),
            other => panic!("expected Echo, saw {:?}", other),
        }
    }

    #[test]
    fn braced_multiline_block_dedents() {
        // Contiguous literals fuse with their newlines intact, so block
        // payloads keep their indentation and dedent normally.
        let ts: proc_macro2::TokenStream = "ECHO \"\"\"\n    SELECT *\n    FROM users\n    \"\"\""
            .parse()
            .expect("tokens");
        let steps = parse_braced_tokens(&ts, mock_lower).expect("parse");
        match &steps[0].kind {
            StepKind::Echo(arg) => assert_eq!(arg.as_str(), "SELECT *\nFROM users"),
            other => panic!("expected Echo, saw {:?}", other),
        }
    }

    #[test]
    fn braced_statement_after_block_starts_new_line() {
        // Fused newlines must not glue the next statement onto the block.
        let ts: proc_macro2::TokenStream = "ECHO \"\"\"\n    hi\n    \"\"\"\nWRITE out.txt done"
            .parse()
            .expect("tokens");
        let steps = parse_braced_tokens(&ts, mock_lower).expect("parse");
        assert_eq!(steps.len(), 2, "got: {steps:?}");
        match &steps[0].kind {
            StepKind::Echo(arg) => assert_eq!(arg.as_str(), "hi"),
            other => panic!("expected Echo, saw {:?}", other),
        }
    }

    #[test]
    fn braced_contiguous_strings_match_string_path() {
        // `"a""b"` fuses to its source spelling, agreeing with the
        // string grammar (one glued value), instead of the spaced
        // reading (`a b`).
        let ts: proc_macro2::TokenStream = "ECHO \"a\"\"b\"".parse().expect("tokens");
        let braced = parse_braced_tokens(&ts, mock_lower).expect("parse");
        let string = crate::parse_script("ECHO \"a\"\"b\"", mock_lower).expect("string parse");
        assert_eq!(braced, string, "braced and string forms must agree");
    }

    #[test]
    fn braced_adjacent_strings_with_gaps_still_rebuild() {
        // Spaced literals are genuinely separate fragments: no triple
        // quote forms, so the guard must stay quiet. Parsed from text,
        // so spans are real, exactly as rustc hands a proc macro.
        let ts: proc_macro2::TokenStream = "ECHO \"a\" \"b\"".parse().expect("tokens");
        let script = script_from_braced_tokens(&ts);
        assert_eq!(script, "ECHO \"a\" \"b\"", "got: {script}");
    }

    #[test]
    fn braced_quote_macro_strings_stay_unflagged() {
        // `quote!` spans are synthetic (zero-width, no adjacency
        // signal), so the triple-quote guard cannot apply there. This
        // pins the exemption: contiguous literals from `quote!` rebuild
        // spaced, and the string grammar glues them into one value.
        // Divergent from the string path (`"a""b"` reads `ab`), but the
        // token stream no longer carries the contiguity proof, so the
        // walker takes the spaced reading instead of guessing.
        let ts = quote! { ECHO "a" "b" };
        let script = script_from_braced_tokens(&ts);
        assert_eq!(script, "ECHO \"a\" \"b\"", "got: {script}");
        let braced = parse_braced_tokens(&ts, mock_lower).expect("parse");
        let string = crate::parse_script("ECHO \"a\" \"b\"", mock_lower).expect("string parse");
        assert_eq!(braced, string, "braced and string forms must agree");
    }

    #[test]
    fn literal_script_form_parses_block_string() {
        // The supported route for blocks in macros: a string literal
        // passes through untouched, so dedent baselines survive.
        let src = "name: foo, script: r#\"ECHO \"\"\"\n    hi\n    \"\"\"\"#, out_dir: \"out\"";
        let input: DslMacroInput = syn::parse_str(src).expect("parse literal script");
        let ScriptSource::Literal(lit) = input.script else {
            panic!("expected literal script");
        };
        let steps = crate::parse_script(&lit.value(), mock_lower).expect("block parses");
        assert_eq!(steps.len(), 1);
        match &steps[0].kind {
            StepKind::Echo(arg) => assert_eq!(arg.as_str(), "hi"),
            other => panic!("expected Echo, saw {:?}", other),
        }
    }

    #[test]
    fn parse_dsl_macro_input_literal_script() {
        let input: DslMacroInput =
            syn::parse_str("name: foo, script: \"RUN echo hi\", out_dir: \"target/out\"")
                .expect("parse literal script");
        assert!(matches!(input.script, ScriptSource::Literal(_)));
        assert_eq!(input.name.to_string(), "foo");
        assert_eq!(input.out_dir.value(), "target/out");
    }

    #[test]
    fn parse_dsl_macro_input_braced_script() {
        let input: DslMacroInput =
            syn::parse_str("name: foo, script: { RUN echo hi }, out_dir: \"out\"")
                .expect("parse braced script");
        assert!(matches!(input.script, ScriptSource::Braced(_)));
    }

    #[test]
    fn parse_dsl_macro_input_accepts_any_field_order() {
        // The README leads with `out_dir` ahead of a long script block.
        let input: DslMacroInput =
            syn::parse_str("name: foo, out_dir: \"out\", script: { RUN echo hi }")
                .expect("out_dir before script");
        assert_eq!(input.name.to_string(), "foo");
        assert_eq!(input.out_dir.value(), "out");
        assert!(matches!(input.script, ScriptSource::Braced(_)));

        let input: DslMacroInput =
            syn::parse_str("out_dir: \"out\", script: \"RUN echo hi\", name: foo")
                .expect("fully reversed order");
        assert_eq!(input.name.to_string(), "foo");
        assert!(matches!(input.script, ScriptSource::Literal(_)));
    }

    #[test]
    fn parse_dsl_macro_input_rejects_duplicates_unknown_and_missing() {
        assert!(
            syn::parse_str::<DslMacroInput>(
                "name: foo, name: bar, script: \"RUN echo hi\", out_dir: \"out\""
            )
            .is_err()
        );
        assert!(
            syn::parse_str::<DslMacroInput>(
                "name: foo, script: \"RUN echo hi\", script: \"RUN echo yo\", out_dir: \"out\""
            )
            .is_err()
        );
        assert!(
            syn::parse_str::<DslMacroInput>(
                "name: foo, script: \"RUN echo hi\", out_dir: \"a\", out_dir: \"b\""
            )
            .is_err()
        );
        assert!(
            syn::parse_str::<DslMacroInput>(
                "name: foo, script: \"RUN echo hi\", out_dir: \"out\", extra: 1"
            )
            .is_err()
        );
        assert!(syn::parse_str::<DslMacroInput>("script: \"x\", out_dir: \"y\"").is_err());
        assert!(syn::parse_str::<DslMacroInput>("name: foo, out_dir: \"y\"").is_err());
        assert!(syn::parse_str::<DslMacroInput>("name: foo, script: \"x\"").is_err());
    }

    #[test]
    fn braced_and_string_agree_on_escape_layers() {
        // Escaped content (`\"`, `\\`) stays verbatim through lowering on
        // purpose (runtime decodes it), so both pathways must produce the
        // SAME layered value. This pins the agreement the fuzzer cannot
        // cover: its alphabet excludes `\` and `"` as unrepresentable
        // across render cycles, but direct source parses fine on both.
        for text in [
            "ECHO \"a\\\"b\"",
            "ECHO \"a\\\\b\"",
            "ECHO \"\"\"\nescaped \\\"\\\"\\\" stays\n\"\"\"",
        ] {
            let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
            let braced = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
            let string = crate::parse_script(text, mock_lower).expect("string parse");
            assert_eq!(braced, string, "pathways must agree on {text:?}");
        }
    }

    #[test]
    fn braced_quote_shredding_block_matches_string_path() {
        // Rule: a block holding a raw `"` crosses a token stream
        // shredded at every quote, but span-contiguous pieces fuse
        // back to source spelling and the payload tokens between
        // inner quotes rebuild verbatim. Bare digit runs
        // (`width="14"`), floats, negatives, idents, and groups
        // carry no invented padding, and braced and string forms
        // agree exactly. Spaced literals outside a block keep
        // their separating space (see the adjacent gap tests).
        // Boundary: inner-quoted runs must still tokenize as valid
        // `rustc` tokens (`//` there is stripped as a Rust comment
        // before the macro runs), so comment-like payloads stay
        // file-input only.
        for text in [
            "ECHO \"\"\"\nsay \"hi\"\n\"\"\"",
            "ECHO \"\"\"<svg width=\"14\" height=\"20\"></svg>\"\"\"",
            "WRITE out.svg \"\"\"<svg width=\"14\"></svg>\"\"\"",
            "ECHO \"\"\"<svg a=\"2.5\" b=\"-3\" c=\"x-y\" d=\"(1,2)\" e=\"true\"></svg>\"\"\"",
            "ECHO \"\"\"<svg points=\"14 20\"></svg>\"\"\"",
            "ECHO \"\"\"<p>{{ $w }}</p><svg width=\"14\"></svg>\"\"\"",
            "ECHO \"\"\"\n<svg width=\"14\">\n\"\"\"\nWRITE out.txt done",
            "ECHO \"\"\"3\" bolt\"\"\"\nECHO \"\"\"5\" pipe width=\"14\" ok\"\"\"",
            "ECHO \"\"\"3\" bolt\"\"\"\nECHO \"hello\"\nECHO \"\"\"5\" ok\"\"\"",
            "ECHO \"\"\"\n    <svg viewBox=\"0 0\n        100 100\"></svg>\n    \"\"\"",
            "ECHO \"\"\"<svg data-cfg=\"{\n        a: 1\n    }\" width=\"14\"></svg>\"\"\"",
            "LET $a: STRING = \"\"\"open \"(\" \"\"\"\nLET $b: STRING = \"\"\" \")\" width=\"14\" \"\"\"",
            "ECHO prefix\"\"\"<svg width=\"14\"></svg>\"\"\"",
        ] {
            let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
            let script = script_from_braced_tokens(&ts);
            assert_eq!(script, text, "rebuild must be verbatim for {text:?}");
            let braced = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
            let string = crate::parse_script(text, mock_lower).expect("string parse");
            assert_eq!(braced, string, "pathways must agree on {text:?}");
        }
        let text = "ECHO \"\"\"\nsay \"hi\"\n\"\"\"";
        let string = crate::parse_script(text, mock_lower).expect("string parse");
        match &string[0].kind {
            StepKind::Echo(arg) => assert_eq!(arg.as_str(), "say \"hi\""),
            other => panic!("expected Echo, saw {:?}", other),
        }
    }

    #[test]
    fn braced_let_run_exec_stays_exec_form() {
        // End-to-end guard for the README embed example: tokens shaped
        // exactly like the macro receives them must rebuild to text
        // that still lowers to RunExec, never shell text. A prior
        // revision executed `[ cargo , --version ]` through zsh.
        let ts: proc_macro2::TokenStream = r#"LET $cargo: STRING = RUN ["cargo", "--version"]"#
            .parse()
            .expect("tokens");
        let script = script_from_braced_tokens(&ts);
        let steps =
            crate::parse_script(&script, crate::lower_command).expect("parse rebuilt script");
        assert_eq!(steps.len(), 1);
        match &steps[0].kind {
            StepKind::Bind {
                var,
                rhs: crate::commands::BindRhs::Capture(cmd),
                ..
            } => {
                assert_eq!(var, "cargo");
                assert!(
                    matches!(cmd.as_ref(), StepKind::RunExec { .. }),
                    "rebuilt {script:?} degraded to {cmd:?}"
                );
            }
            other => panic!("expected Bind Capture, got {other:?}"),
        }
    }

    #[test]
    fn braced_script_preserves_dot_path_spacing() {
        // Parsed from real text so span-column gaps drive spacing decisions,
        // exactly like the historical proc-macro input pathway.
        let ts: proc_macro2::TokenStream = "SYMLINK ./client ./client".parse().expect("tokens");
        let script = script_from_braced_tokens(&ts);
        assert!(
            script.contains("SYMLINK ./client ./client"),
            "expected dot paths separated, got: {script}"
        );
    }

    #[test]
    fn braced_script_splits_semicolon_commands() {
        let ts = quote! { RUN echo; LS; RUN echo && ls };
        let script = script_from_braced_tokens(&ts);
        assert!(script.lines().count() >= 3, "got: {script}");
    }

    #[test]
    fn braced_script_with_guard_block_parses() {
        let ts = quote! {
            [env:TEST_SCOPE] {
                WRITE inner.txt inside
            }
        };
        let steps = parse_braced_tokens(&ts, mock_lower).expect("parse guarded block");
        assert_eq!(steps.len(), 1);
    }

    #[test]
    fn braced_guard_block_keeps_brace_on_bracket_line() {
        // The grammar joins a guard block's `]` to its `{` with gap only,
        // so the walker must attach the brace to the `]` line: a split
        // `]` / `{` never parses back and misreports at the enclosing
        // block opener.
        let ts: proc_macro2::TokenStream = indoc! {r#"
            FUNC FOO($x: MAP): VOID {
                [bool:true] {
                    WRITE inner.txt inside
                }
            }
        "#}
        .parse()
        .expect("tokens");
        let script = script_from_braced_tokens(&ts);
        assert!(
            script.contains("] {"),
            "guard close and block open must share a line, got:\n{script}"
        );
        let steps = parse_braced_tokens(&ts, mock_lower).expect("guarded block parses");
        assert_eq!(steps.len(), 1, "got: {steps:?}");
    }

    #[test]
    fn braced_script_preserves_template_placeholders() {
        // `{{ env:X }}` nests as brace-within-brace in the token stream; the
        // normalizer must re-emit it verbatim instead of exploding it across
        // lines.
        let ts: proc_macro2::TokenStream = "WRITE dist/hello.txt Built with {{ env:PROJECT }}"
            .parse()
            .expect("tokens");
        let script = script_from_braced_tokens(&ts);
        assert_eq!(
            script, "WRITE dist/hello.txt Built with {{ env:PROJECT }}",
            "template placeholder must round-trip"
        );

        let steps = parse_braced_tokens(&ts, mock_lower).expect("parse templated script");
        match &steps[0].kind {
            StepKind::Write { path, contents } => {
                assert_eq!(path.as_ref(), "dist/hello.txt");
                assert_eq!(
                    contents.as_ref().map(AsRef::as_ref),
                    Some("Built with {{ env:PROJECT }}")
                );
            }
            other => panic!("expected WRITE, saw {:?}", other),
        }
    }

    #[test]
    fn braced_and_string_forms_agree_on_templates() {
        let text = indoc! {r#"
            ENV GREETING=hello
            ECHO <{{ env:GREETING }}>
        "#}
        .trim();
        let ts: proc_macro2::TokenStream = text.parse().expect("tokens");
        let braced = parse_braced_tokens(&ts, mock_lower).expect("braced parse");
        let string = crate::parse_script(text, mock_lower).expect("string parse");
        assert_eq!(braced, string, "template AST parity between forms");
    }

    #[test]
    fn braced_template_spacing_round_trips_both_variants() {
        for source in [
            "WRITE f.txt Built with {{ env:P }}",
            "WRITE f.txt Built with {{env:P}}",
        ] {
            let ts: proc_macro2::TokenStream = source.parse().expect("tokens");
            let script = script_from_braced_tokens(&ts);
            assert_eq!(script, source, "spacing must round-trip verbatim");

            let steps = parse_braced_tokens(&ts, mock_lower).expect("parse");
            match &steps[0].kind {
                StepKind::Write { path, contents } => {
                    assert_eq!(path.as_ref(), "f.txt", "path must match for {source}");
                    assert_eq!(
                        contents.as_ref().map(AsRef::as_ref),
                        Some(source.strip_prefix("WRITE f.txt ").expect("prefix")),
                        "AST interior must match source for {source}"
                    );
                }
                other => panic!("expected WRITE, saw {:?}", other),
            }
        }
    }

    #[test]
    fn braced_structural_statements_start_new_lines() {
        // FUNC, bare calls, WHILE (and friends) are parsed by PEG rules
        // rather than plain-command lowering, so the token walker must still
        // recognize them as statement starters instead of gluing them onto
        // the previous line.
        let ts: proc_macro2::TokenStream = indoc! {r#"
            WRITE a.txt hi
            FUNC GREET($name: STRING): STRING {
                RETURN $name
            }
            GREET("ada")
            WHILE $flag {
                BREAK
            }
        "#}
        .parse()
        .expect("tokens");
        let steps = parse_braced_tokens(&ts, mock_lower).expect("structural statements parse");
        assert_eq!(steps.len(), 4, "got: {steps:?}");
        assert!(matches!(steps[0].kind, StepKind::Write { .. }));
        assert!(matches!(steps[1].kind, StepKind::FuncDef { .. }));
        assert!(matches!(steps[2].kind, StepKind::Call { .. }));
        assert!(matches!(steps[3].kind, StepKind::While { .. }));
    }

    #[test]
    fn braced_expression_continuations_stay_on_one_line() {
        // A statement keyword after `=` or `IN` continues the line: LET-capture
        // (`= ECHO ...`, `= F(...)`) and list literals (`= [...]`,
        // `IN [...]`) must not split.
        let ts: proc_macro2::TokenStream = indoc! {r#"
            LET $names: LIST = ["alpha", "beta"]
            FOR $n: STRING IN ["alpha", "beta"] {
                WRITE out.txt hi
            }
            LET $echo: STRING = ECHO hi
        "#}
        .parse()
        .expect("tokens");
        let steps = parse_braced_tokens(&ts, mock_lower).expect("continuations parse");
        assert_eq!(steps.len(), 3, "got: {steps:?}");
        assert!(matches!(steps[0].kind, StepKind::Bind { .. }));
        assert!(matches!(steps[1].kind, StepKind::For { .. }));
        assert!(matches!(steps[2].kind, StepKind::Bind { .. }));
    }

    #[test]
    fn braced_map_literal_with_list_value_parses() {
        // A list literal after a map entry colon (`{ key: [...] }`) is an
        // expression fragment, not a guard: it must not split onto a new line.
        let ts: proc_macro2::TokenStream = indoc! {r#"
            LET $m: MAP = {"key": ["a", "b"]}
        "#}
        .parse()
        .expect("tokens");
        let steps = parse_braced_tokens(&ts, mock_lower).expect("map literal parses");
        assert_eq!(steps.len(), 1, "got: {steps:?}");
        assert!(matches!(steps[0].kind, StepKind::Bind { .. }));
    }

    #[test]
    fn braced_run_ends_at_source_line_break() {
        // Shell text stays on one step (`RUN echo && ls`), but a step opening
        // on a later source line must not glue onto the RUN command.
        let ts: proc_macro2::TokenStream = indoc! {r#"
            RUN echo hi
            WRITE out.txt hi
            RUN echo again
        "#}
        .parse()
        .expect("tokens");
        let steps = parse_braced_tokens(&ts, mock_lower).expect("run lines parse");
        assert_eq!(steps.len(), 3, "got: {steps:?}");
    }

    #[test]
    fn braced_run_followed_by_mutation_or_interpolation_ends_line() {
        // Punctuation-led statements (`$count = 1`, `#cmd`) open with `$`/`#`,
        // not an Ident: the RUN line break must fire for any token type, or the
        // `$` would merely advance the span cursor and blind the check for the
        // tokens that follow it on the same line. (`#cmd` is a DSL comment, so
        // only the RUN and the mutation survive as steps.)
        let ts: proc_macro2::TokenStream = indoc! {r#"
            RUN echo hi
            $count = 1
            #cmd
        "#}
        .parse()
        .expect("tokens");
        let steps = parse_braced_tokens(&ts, mock_lower).expect("post-RUN lines parse");
        assert_eq!(steps.len(), 2, "got: {steps:?}");
        assert!(matches!(steps[0].kind, StepKind::Run(_)));
        assert!(matches!(steps[1].kind, StepKind::Set { .. }));
    }

    #[test]
    fn braced_guards_still_start_new_lines() {
        // A `[` group on a fresh line is a guard, even though same-line
        // brackets attach as expressions.
        let ts: proc_macro2::TokenStream = indoc! {r#"
            WRITE a.txt hi
            [bool:true] WRITE b.txt yo
        "#}
        .parse()
        .expect("tokens");
        let steps = parse_braced_tokens(&ts, mock_lower).expect("guarded lines parse");
        assert_eq!(steps.len(), 2, "got: {steps:?}");
        assert!(matches!(steps[0].kind, StepKind::Write { .. }));
        assert!(matches!(steps[1].kind, StepKind::Write { .. }));
    }

    #[test]
    fn qualified_call_never_splits_at_double_colon() {
        // `MOCK::READ_CSV(...)` lexes as Ident Punct Punct Ident Group:
        // the statement split happens at the module ident (own line), and
        // the walker must not split again between `::` and the name.
        // Intra-line spacing is cosmetic; line structure is what's pinned.
        // Real spans required: `quote!` stamps every token line 1, which
        // disables line-driven splitting by design.
        let ts: proc_macro2::TokenStream = indoc! {r#"
            WRITE a.txt hi
            MOCK::READ_CSV("a")
        "#}
        .parse()
        .expect("tokens");
        let script = script_from_braced_tokens(&ts);
        let lines: Vec<&str> = script.lines().collect();
        assert_eq!(lines.len(), 2, "got: {script}");
        assert_eq!(lines[0], "WRITE a.txt hi", "got: {script}");
        assert_eq!(
            lines[1].replace(' ', ""),
            "MOCK::READ_CSV(\"a\")",
            "got: {script}"
        );
    }

    #[test]
    fn qualified_call_in_expression_position_stays_glued() {
        let ts = quote! {
            LET $x: STRING = STD::INT("2")
        };
        let script = script_from_braced_tokens(&ts);
        assert_eq!(
            script.replace(' ', ""),
            "LET$x:STRING=STD::INT(\"2\")",
            "got: {script}"
        );
    }

    #[test]
    fn modules_prefix_splits_off_and_leaves_script() {
        let ts = quote! {
            modules: [DOCS]
            IMPORT [STD, DOCS]
        };
        let (names, rest) = split_modules_prefix(&ts).expect("split prefix");
        assert_eq!(names, vec!["DOCS".to_string()]);
        let script = script_from_braced_tokens(&rest);
        assert_eq!(script.replace(' ', ""), "IMPORT[STD,DOCS]", "got: {script}");
    }

    #[test]
    fn modules_prefix_absent_passes_through() {
        let ts = quote! {
            WRITE a.txt hi
        };
        let (names, rest) = split_modules_prefix(&ts).expect("split prefix");
        assert!(names.is_empty());
        let script = script_from_braced_tokens(&rest);
        assert_eq!(script.trim(), "WRITE a.txt hi", "got: {script}");
    }

    #[test]
    fn modules_prefix_rejects_non_ident_entries() {
        let ts = quote! {
            modules: [42]
        };
        assert!(split_modules_prefix(&ts).is_err());
    }
}
