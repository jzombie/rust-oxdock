//! Shared token model for the unified parser backend.
//!
//! Two context-free lexers emit [`Tok`]: [`lex_str`] for string sources
//! and `lex_tokens` (behind `proc-macro-api`) for `TokenStream`.
//! Both are positional only: they record gap adjacency (`joint`) and
//! literal newlines, but never decide statement boundaries. Whether a
//! newline ends a statement (or a `[` opens a guard vs. args, or a word
//! continues a wrapper) is grammar state, so it lives in the parser
//! backend, never here.
//!
//! String semantics are single-sourced in `lex_string_spelling`: the
//! `TokenStream` frontend fuses span-adjacent shredded literals back to
//! their source spelling (`""` + `"hi"` + `""` is `"""hi"""`) and runs
//! the same scanner. Contents stay verbatim (escapes expand at runtime
//! `expand_string`, matching `parse_quoted_string`); `"""` bodies lower
//! later through the shared `lower_block_string`.

use crate::constants::{
    KEYWORD_ASYNC, KEYWORD_CASE, KEYWORD_DEFAULT, KEYWORD_ELSE, KEYWORD_FOR, KEYWORD_FUNC,
    KEYWORD_IF, KEYWORD_ISOLATED, KEYWORD_REMOTE, KEYWORD_SWITCH, KEYWORD_TIMEOUT, KEYWORD_WHILE,
    KEYWORD_WITH_IO, VAR_SIGIL_CHAR,
};
use crate::error::ParseErrorKind;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupDelim {
    Bracket,
    Paren,
    Brace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokKind {
    /// Bare word: commands, keywords, numbers-as-spelled, paths, flags.
    /// Any run of non-delimiter chars; never contains whitespace.
    Word(String),
    /// Verbatim inner of `"..."` / `'...'` (escapes intact for runtime).
    /// The quote style round-trips raw-text positions (in-arg groups).
    Str { text: String, quote: char },
    /// Full `"""..."""` spelling including delimiters; lower with
    /// `lower_block_string` at parse time.
    BlockStr(String),
    /// Single punctuation char (`=`, `$`, `:`, `!`, `<`, `>`, `,`, `|`,
    /// `&`, `@`). Multi-char operators combine in the parser using
    /// `joint`.
    Punct(char),
    /// Delimited group with recursively lexed contents. `open_joint`
    /// is gaplessness between the opener and the first inner token;
    /// `close_joint` between the last inner token and the closer (both
    /// vacuously true when empty). Statement splitting and guard
    /// parsing ignore them; raw-text splices need them.
    Group {
        delim: GroupDelim,
        inner: Vec<Tok>,
        open_joint: bool,
        close_joint: bool,
    },
    /// Literal newline (`\n`, `\r\n`, `\r` all normalize to one).
    Newline,
    /// Explicit `;` statement terminator.
    Semicolon,
    /// A skipped comment's raw spelling (`//...`, `#...`, `/*...*/`),
    /// emitted only where the lexer skips comments (line starts, top
    /// level and inside groups). Statement splitting ignores them but
    /// releases pending `ELSE` continuations (a comment line breaks
    /// the `}`/`ELSE` chain like the grammar); raw-text renders
    /// reproduce them byte-identically (templates keep comment text
    /// like the atomic grammar span). The token frontend never emits
    /// these (`rustc` strips comments before us).
    Comment(String),
}

/// One token plus the gap signal: `joint` is true when no gap (no
/// whitespace, comment, or newline) precedes it. The parser uses this
/// where the grammar requires adjacency (`::`, `$var`, `==`, `"a""b"`
/// fragment joins, `FOO (` not-a-call); it never affects token identity.
/// `line`/`col` are the 1-based start coordinates (`0` when unknown:
/// synthetic streams, fused fragments, group interiors lexed without
/// position context). Only statement-head positions are consumed
/// (statement starts for errors and step coordinates); everything else
/// rides along for future tooling. Equality ignores coordinates so
/// token streams compare by content across frontends.
#[derive(Debug, Clone)]
pub struct Tok {
    pub kind: TokKind,
    pub joint: bool,
    pub line: usize,
    pub col: usize,
}

impl PartialEq for Tok {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind && self.joint == other.joint
    }
}

impl Eq for Tok {}

impl Tok {
    pub(crate) fn fresh(kind: TokKind, joint: bool) -> Self {
        Self {
            kind,
            joint,
            line: 0,
            col: 0,
        }
    }

    pub(crate) fn at(kind: TokKind, joint: bool, line: usize, col: usize) -> Self {
        Self {
            kind,
            joint,
            line,
            col,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexError {
    pub line: usize,
    pub col: usize,
    pub msg: String,
    /// Machine-readable kind when the lexer knows it (an unclosed
    /// `WITH_IO` bracket is that command's syntax error, never a bare
    /// grammar failure); `None` means a plain syntax failure.
    pub kind: Option<ParseErrorKind>,
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "lex error at {}:{}: {}", self.line, self.col, self.msg)
    }
}

impl std::error::Error for LexError {}

/// Keywords that open a `{...}` block head (`IF`, `WHILE`, ...).
/// The unclosed-group diagnostic names the first unsatisfied one so
/// fragmented blocks blame their opener, never the enclosing head.
fn is_block_head(w: &str) -> bool {
    matches!(
        w,
        KEYWORD_IF
            | KEYWORD_ELSE
            | KEYWORD_SWITCH
            | KEYWORD_CASE
            | KEYWORD_DEFAULT
            | KEYWORD_FOR
            | KEYWORD_WHILE
            | KEYWORD_FUNC
            | KEYWORD_TIMEOUT
            | KEYWORD_ISOLATED
            | KEYWORD_ASYNC
            | KEYWORD_REMOTE
            | KEYWORD_WITH_IO
    )
}

/// True for template placeholders (`{{ .. }}` lex as a brace group
/// holding a brace group).
fn is_template_group(t: &Tok) -> bool {
    if let TokKind::Group {
        delim: GroupDelim::Brace,
        inner,
        ..
    } = &t.kind
    {
        matches!(
            inner.first().map(|f| &f.kind),
            Some(TokKind::Group {
                delim: GroupDelim::Brace,
                ..
            })
        )
    } else {
        false
    }
}

/// Chars that always delimit words in string sources. The set mirrors
/// `rustc` tokenization so both frontends emit identical streams:
/// operators and structural chars split in both (`--flag` arrives as
/// `-`, `-`, `flag` with joint flags; the parser backend reassembles
/// payloads losslessly). `.` splits too (`a.b`, `1.0.0`); `~` and
/// backtick stay word chars (`rustc` rejects them, so they are
/// string-pathway-only by construction, like raw-`"` blocks).
fn is_delim(c: char) -> bool {
    matches!(
        c,
        '"' | '\''
            | VAR_SIGIL_CHAR
            | ':'
            | ','
            | '='
            | '!'
            | '<'
            | '>'
            | '+'
            | '-'
            | '*'
            | '/'
            | '%'
            | '.'
            | '?'
            | '^'
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | ';'
            | '#'
            | '|'
            | '&'
            | '@'
    )
}

/// Scan one string literal at the head of `s` (which must start with
/// `"`, `'`, or `"""`), mirroring the `quoted_string` / `block_string`
/// pest rules. Returns the token kind plus bytes consumed.
pub(crate) fn scan_string(s: &str) -> Result<(TokKind, usize), String> {
    if s.starts_with("\"\"\"") {
        let mut end = 3;
        while end < s.len() {
            if s[end..].starts_with('\\') {
                let next_len = s[end + 1..]
                    .chars()
                    .next()
                    .map(|c| c.len_utf8())
                    .unwrap_or(0);
                if next_len == 0 {
                    return Err("trailing backslash in block string".to_string());
                }
                end += 1 + next_len;
                continue;
            }
            if s[end..].starts_with("\"\"\"") {
                end += 3;
                return Ok((TokKind::BlockStr(s[..end].to_string()), end));
            }
            end += s[end..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        }
        return Err("unterminated block string".to_string());
    }
    let quote = s.as_bytes()[0] as char;
    if quote != '"' && quote != '\'' {
        return Err("string must open with a quote".to_string());
    }
    let mut end = 1;
    while end < s.len() {
        let rest = &s[end..];
        let c = rest.chars().next().unwrap();
        if c == '\\' {
            // An escape pair is atomic: skip the backslash plus
            // whatever follows (matching the block-string arm and
            // `lex_word`). Skipping only before the quote char
            // misreads `"a\\"` as unterminated: the second
            // backslash would escape the closing quote.
            let mut it = rest.chars();
            it.next();
            match it.next() {
                Some(n) => end += 1 + n.len_utf8(),
                None => end += 1,
            }
            continue;
        }
        if c == quote {
            end += c.len_utf8();
            return Ok((
                TokKind::Str {
                    text: s[1..end - 1].to_string(),
                    quote,
                },
                end,
            ));
        }
        end += c.len_utf8();
    }
    Err("unterminated string".to_string())
}

/// Lex one or more adjacent string spellings (the fused `TokenStream`
/// shreds, or a single literal): `""".."""` reads as one
/// [`TokKind::BlockStr`], `"a""b"` as two [`TokKind::Str`]. The first
/// token inherits `joint`; later ones are always joint (no gap inside a
/// spelling). Only the `TokenStream` frontend needs multi-spelling
/// input; the string lexer calls [`scan_string`] directly.
#[cfg(feature = "proc-macro-api")]
fn lex_string_spelling(s: &str, joint: bool) -> Result<Vec<Tok>, String> {
    let mut out = Vec::new();
    let mut rest = s;
    let mut first = true;
    while !rest.is_empty() {
        let (kind, used) = scan_string(rest)?;
        out.push(Tok::fresh(kind, if first { joint } else { true }));
        first = false;
        rest = &rest[used..];
    }
    if out.is_empty() {
        return Err("empty string spelling".to_string());
    }
    Ok(out)
}

/// Where a reconstructed buffer ends: clean (every segment closed),
/// inside an unterminated `"""` block, or inside an unterminated
/// single/double-quoted string. The offset is where that trailing
/// segment starts. Both token frontends share this scan so a block
/// that closes mid-buffer splits at the consumed boundary instead of
/// discarding or ignoring the trailing bytes.
#[cfg(feature = "proc-macro-api")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BufferTail {
    Clean,
    OpenBlock(usize),
    OpenQuote(usize),
}

/// Scan a reconstructed fragment (fused string spellings plus any
/// DSL debris a spanning literal carried across a block boundary)
/// segment by segment: complete strings and blocks advance past
/// themselves via [`scan_string`], words and punctuation advance one
/// char, and line comments outside quotes (`//` anywhere, `#` at
/// line start, mirroring `lex_str`) skip to end of line. Returns the
/// offset where the trailing unterminated segment starts (`buf.len()`
/// when clean) plus its kind.
#[cfg(feature = "proc-macro-api")]
pub(crate) fn scan_buffer_tail(buf: &str) -> (usize, BufferTail) {
    fn at_line_start(buf: &str, pos: usize) -> bool {
        let line_start = buf[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
        buf[line_start..pos].chars().all(|c| c == ' ' || c == '\t')
    }
    let mut pos = 0;
    while pos < buf.len() {
        let rest = &buf[pos..];
        let c = rest.chars().next().unwrap();
        if c.is_whitespace() {
            pos += c.len_utf8();
            continue;
        }
        if rest.starts_with("//") || (c == '#' && at_line_start(buf, pos)) {
            pos += rest.find('\n').unwrap_or(rest.len());
            continue;
        }
        if rest.starts_with("\"\"\"") {
            match scan_string(rest) {
                Ok((_, used)) => pos += used,
                Err(_) => return (pos, BufferTail::OpenBlock(pos)),
            }
            continue;
        }
        if c == '"' || (c == '\'' && quote_opens_before(&buf[..pos])) {
            match scan_string(rest) {
                Ok((_, used)) => pos += used,
                Err(_) => return (pos, BufferTail::OpenQuote(pos)),
            }
            continue;
        }
        pos += c.len_utf8();
    }
    (buf.len(), BufferTail::Clean)
}

/// True when `s` is exactly a run of adjacent complete string
/// spellings (the pure pending shape `lex_string_spelling` owns).
#[cfg(feature = "proc-macro-api")]
fn spelling_is_pure_strings(s: &str) -> bool {
    let mut pos = 0;
    while pos < s.len() {
        let rest = &s[pos..];
        if !(rest.starts_with('"') || rest.starts_with('\'')) {
            return false;
        }
        match scan_string(rest) {
            Ok((_, used)) => pos += used,
            Err(_) => return false,
        }
    }
    true
}

/// A `'` opens a string where a gap precedes it (`= 'hi'`, `['a']`);
/// inside a payload word (`coverage's`) it stays a literal char. The
/// top-level lexer tracks this via its gap flag; group scanning uses
/// the raw text before the quote for the same decision.
fn quote_opens_before(src: &str) -> bool {
    src.chars()
        .rev()
        .find(|c| !c.is_whitespace())
        .map(|c| {
            matches!(
                c,
                '[' | '(' | '{' | ',' | ':' | '=' | VAR_SIGIL_CHAR | '!' | '<' | '>' | '|' | '&'
            )
        })
        .unwrap_or(true)
}

struct StrLexer<'a> {
    src: &'a str,
    pos: usize,
    line: usize,
    col: usize,
    out: Vec<Tok>,
    /// Top-level words with their source lines, plus the output length
    /// when pushed. Unclosed-group errors scan this for the block head
    /// whose opener never closed (issue #215's "unclosed `IF` block
    /// opened on line N" naming, without grammar internals).
    heads: Vec<(String, usize, usize)>,
    /// Start coordinates of the token currently being scanned, captured
    /// at token begin and stamped by `push`. The main loop marks every
    /// iteration (each scans exactly one token); group interiors inherit
    /// absolute positions from a seeded child lexer instead.
    mark_line: usize,
    mark_col: usize,
    /// True when a gap (space, tab, comment, newline, `;`) precedes the
    /// next token. Reset after each emitted token.
    gapped: bool,
}

impl<'a> StrLexer<'a> {
    fn new(src: &'a str) -> Self {
        Self::with_start(src, 1, 1)
    }

    /// Child lexer over group-interior text starting at an absolute
    /// position (just past the opener): interior tokens and errors
    /// come out absolute, so no remapping is needed downstream.
    fn with_start(src: &'a str, line: usize, col: usize) -> Self {
        Self {
            src,
            pos: 0,
            line,
            col,
            out: Vec::new(),
            heads: Vec::new(),
            mark_line: 0,
            mark_col: 0,
            gapped: true,
        }
    }

    fn err(&self, msg: impl Into<String>) -> LexError {
        LexError {
            line: self.line,
            col: self.col,
            msg: msg.into(),
            kind: None,
        }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn bump(&mut self, n: usize, newlines: usize) {
        self.pos += n;
        if newlines > 0 {
            self.line += newlines;
            self.col = 1;
        } else {
            self.col += n;
        }
    }

    fn push(&mut self, kind: TokKind) {
        let joint = !self.gapped;
        self.gapped = false;
        if let TokKind::Word(w) = &kind {
            self.heads.push((w.clone(), self.line, self.out.len()));
        }
        let (line, col) = (self.mark_line, self.mark_col);
        self.out.push(Tok::at(kind, joint, line, col));
    }

    /// Block-head keyword whose `{...}` never closed: the first head
    /// word with no balanced brace group after it (a head whose block
    /// closed is satisfied, like `IF` in `IF {..} ELSE {..}`; other
    /// groups such as `[...]` lists never satisfy). Returns the head
    /// and its opener line for the unclosed-block diagnostic.
    fn unclosed_head(&self) -> Option<(String, usize)> {
        for (word, line, idx) in &self.heads {
            if !is_block_head(word) {
                continue;
            }
            // Templates (`{{ .. }}`, a brace group holding a brace
            // group) never satisfy: only real blocks close a head.
            let satisfied = self.out[*idx..].iter().any(|t| {
                matches!(
                    &t.kind,
                    TokKind::Group {
                        delim: GroupDelim::Brace,
                        ..
                    }
                ) && !is_template_group(t)
            });
            if !satisfied {
                return Some((word.clone(), *line));
            }
        }
        None
    }

    /// True when only whitespace precedes on this line (comment position).
    fn at_line_start(&self) -> bool {
        let line_start = self.src[..self.pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
        self.src[line_start..self.pos]
            .chars()
            .all(|c| c == ' ' || c == '\t' || c == '\r')
    }

    fn lex_word(&mut self) {
        let mut word = String::new();
        while self.pos < self.src.len() {
            let rest = self.rest();
            let c = rest.chars().next().unwrap();
            if c == '\\' {
                let mut it = rest.chars();
                it.next();
                match it.next() {
                    Some(n) => {
                        word.push('\\');
                        word.push(n);
                        self.bump(1 + n.len_utf8(), 0);
                    }
                    None => {
                        word.push('\\');
                        self.bump(1, 0);
                    }
                }
                continue;
            }
            if c.is_whitespace() || is_delim(c) {
                break;
            }
            word.push(c);
            self.bump(c.len_utf8(), 0);
        }
        self.push(TokKind::Word(word));
    }

    /// Scan a delimited group, copying its raw inner text (with `"..."`
    /// and `'...'` regions protected so brackets inside strings never
    /// affect nesting) and re-lexing it recursively. Edge gaps are
    /// positional: `open_joint` is false when whitespace follows the
    /// opener, `close_joint` is false when it precedes the closer.
    fn lex_group(&mut self, close: char, delim: GroupDelim) -> Result<(), LexError> {
        let (start_line, start_col) = (self.line, self.col);
        self.bump(1, 0);
        let open_joint = !self.rest().starts_with([' ', '\t', '\r', '\n']);
        let mut stack: Vec<char> = Vec::new();
        let mut inner_src = String::new();
        while self.pos < self.src.len() {
            let rest = self.rest();
            let c = rest.chars().next().unwrap();
            if c == '"' || (c == '\'' && quote_opens_before(&inner_src)) {
                let (kind, used) = scan_string(rest).map_err(|m| self.err(m))?;
                match kind {
                    TokKind::Str { text, quote } => {
                        inner_src.push(quote);
                        inner_src.push_str(&text);
                        inner_src.push(quote);
                    }
                    TokKind::BlockStr(full) => inner_src.push_str(&full),
                    _ => unreachable!(),
                }
                let newlines = rest[..used].matches('\n').count();
                self.bump(used, newlines);
                continue;
            }
            if c == '[' || c == '(' || c == '{' {
                stack.push(c);
            } else if c == '/' && (rest.starts_with("//") || rest.starts_with("/*")) {
                // Comments never nest groups (`// {` stays text like
                // the grammar): copy through the comment terminator
                // verbatim for the recursive re-lex.
                if rest.starts_with("//") {
                    inner_src.push_str("//");
                    let mut k = 2;
                    while k < rest.len() {
                        let ch = rest[k..].chars().next().unwrap();
                        if ch == '\n' || ch == '\r' {
                            break;
                        }
                        // A closer at nesting depth zero ends the
                        // comment copy: `//` runs to end of line,
                        // and inside a group the closer is never
                        // past a newline (`[a //c]` closes here,
                        // like the grammar's literal reading).
                        if ch == close && stack.is_empty() {
                            break;
                        }
                        inner_src.push(ch);
                        k += ch.len_utf8();
                    }
                    self.bump(k, 0);
                    continue;
                }
                inner_src.push_str("/*");
                self.bump(2, 0);
                let mut k = 2;
                let mut depth = 1usize;
                while k < rest.len() && depth > 0 {
                    if rest[k..].starts_with("/*") {
                        depth += 1;
                        inner_src.push_str("/*");
                        self.bump(2, 0);
                        k += 2;
                    } else if rest[k..].starts_with("*/") {
                        depth -= 1;
                        inner_src.push_str("*/");
                        self.bump(2, 0);
                        k += 2;
                    } else {
                        let ch = rest[k..].chars().next().unwrap();
                        // A depth-zero closer ends the copy even when no
                        // `*/` has closed the span (`[a /* c]` closes
                        // here, the old literal reading; the splice
                        // re-adds the closer downstream, so bytes stay
                        // exact).
                        if ch == close && stack.is_empty() {
                            break;
                        }
                        if ch == '\r' && rest[k..].starts_with("\r\n") {
                            inner_src.push('\n');
                            self.bump(2, 1);
                            k += 2;
                        } else {
                            inner_src.push(ch);
                            let nl = usize::from(ch == '\n');
                            self.bump(ch.len_utf8(), nl);
                            k += ch.len_utf8();
                        }
                    }
                }
                continue;
            } else if c == ']' || c == ')' || c == '}' {
                if c == close && stack.is_empty() {
                    let close_joint = !matches!(
                        self.src[..self.pos].chars().next_back(),
                        Some(' ' | '\t' | '\r' | '\n')
                    );
                    self.bump(c.len_utf8(), 0);
                    // Interior text starts just past the opener, so a
                    // child lexer seeded there yields absolute
                    // coordinates for interior tokens and errors alike
                    // (no remapping downstream).
                    let mut child = StrLexer::with_start(&inner_src, start_line, start_col + 1);
                    child.run()?;
                    let mut inner = child.out;
                    if open_joint
                        && let Some(first) = inner.first()
                        && !matches!(
                            first.kind,
                            TokKind::Newline | TokKind::Semicolon | TokKind::Comment(_)
                        )
                    {
                        inner[0].joint = true;
                    }
                    self.push(TokKind::Group {
                        delim,
                        inner,
                        open_joint,
                        close_joint,
                    });
                    return Ok(());
                }
                if stack.pop().is_none() {
                    return Err(self.err(format!("unmatched `{c}`")));
                }
            }
            if c == '\r' && rest.starts_with("\r\n") {
                inner_src.push('\n');
                self.bump(2, 1);
                continue;
            }
            if c == '\n' || c == '\r' {
                inner_src.push('\n');
                self.bump(c.len_utf8(), 1);
                continue;
            }
            inner_src.push(c);
            self.bump(c.len_utf8(), 0);
        }
        // Fragmented blocks blame their opener past the head (never
        // the enclosing head, never a grammar dump): the first
        // unsatisfied block head names the message; anything else
        // reports the opener position. The EOF position lands the
        // span past every head line.
        let (msg, kind) = match (delim, self.unclosed_head()) {
            (GroupDelim::Brace, Some((head, opened))) => (
                format!("unclosed `{head}` block opened on line {opened}"),
                None,
            ),
            // An unclosed `WITH_IO` bracket is that command's syntax
            // error (never unknown): it names the missing closer.
            (GroupDelim::Bracket, Some((head, opened))) if head == KEYWORD_WITH_IO => (
                format!("{KEYWORD_WITH_IO} bindings missing closing `]` (opened on line {opened})"),
                Some(ParseErrorKind::InvalidSyntax {
                    command: KEYWORD_WITH_IO.to_string(),
                }),
            ),
            _ => (format!("unclosed group, expected `{close}`"), None),
        };
        Err(LexError {
            line: self.line,
            col: self.col,
            msg,
            kind,
        })
    }

    fn skip_line_comment(&mut self) -> String {
        let start = self.pos;
        while self.pos < self.src.len() {
            let c = self.rest().chars().next().unwrap();
            if c == '\n' || c == '\r' {
                break;
            }
            self.bump(c.len_utf8(), 0);
        }
        self.src[start..self.pos].to_string()
    }

    fn skip_block_comment(&mut self) -> Result<String, LexError> {
        let start = self.pos;
        self.bump(2, 0);
        let mut depth = 1usize;
        while self.pos < self.src.len() {
            let rest = self.rest();
            if rest.starts_with("/*") {
                depth += 1;
                self.bump(2, 0);
            } else if rest.starts_with("*/") {
                depth -= 1;
                self.bump(2, 0);
                if depth == 0 {
                    self.gapped = true;
                    return Ok(self.src[start..self.pos].to_string());
                }
            } else {
                let c = rest.chars().next().unwrap();
                if c == '\r' && rest.starts_with("\r\n") {
                    self.bump(2, 1);
                } else if c == '\n' || c == '\r' {
                    self.bump(c.len_utf8(), 1);
                } else {
                    self.bump(c.len_utf8(), 0);
                }
            }
        }
        Err(self.err("unclosed block comment"))
    }

    fn run(&mut self) -> Result<(), LexError> {
        while self.pos < self.src.len() {
            let rest = self.rest();
            let c = rest.chars().next().unwrap();
            // Every iteration scans exactly one token: record its start
            // coordinates for the positioned emits below (`push` reads
            // the same marks; group interiors are seeded absolute).
            self.mark_line = self.line;
            self.mark_col = self.col;
            match c {
                ' ' | '\t' => {
                    self.bump(c.len_utf8(), 0);
                    self.gapped = true;
                }
                '\r' if rest.starts_with("\r\n") => {
                    self.bump(2, 1);
                    self.out.push(Tok::at(
                        TokKind::Newline,
                        false,
                        self.mark_line,
                        self.mark_col,
                    ));
                    self.gapped = true;
                }
                '\n' | '\r' => {
                    self.bump(c.len_utf8(), 1);
                    self.out.push(Tok::at(
                        TokKind::Newline,
                        false,
                        self.mark_line,
                        self.mark_col,
                    ));
                    self.gapped = true;
                }
                ';' => {
                    self.bump(1, 0);
                    self.out.push(Tok::at(
                        TokKind::Semicolon,
                        false,
                        self.mark_line,
                        self.mark_col,
                    ));
                    self.gapped = true;
                }
                // `//` opens a comment anywhere (line comment to end
                // of line, like the grammar): line starts emit the
                // marker for the splitter; mid-line markers let raw
                // runs type them as literals and gap positions skip
                // them, exactly like the grammar's dual reading.
                // (`#` and `/*` stay payload mid-line: `#` is arg text
                // there, `/*` reads as math operators.)
                '/' if rest.starts_with("//") && self.at_line_start() => {
                    let text = self.skip_line_comment();
                    self.out.push(Tok::at(
                        TokKind::Comment(text),
                        false,
                        self.mark_line,
                        self.mark_col,
                    ));
                    self.gapped = true;
                }
                '/' if rest.starts_with("//") => {
                    let text = self.skip_line_comment();
                    let joint = !self.gapped;
                    self.out.push(Tok::at(
                        TokKind::Comment(text),
                        joint,
                        self.mark_line,
                        self.mark_col,
                    ));
                    self.gapped = false;
                }
                '/' if rest.starts_with("/*") && self.at_line_start() => {
                    let text = self.skip_block_comment()?;
                    self.out.push(Tok::at(
                        TokKind::Comment(text),
                        false,
                        self.mark_line,
                        self.mark_col,
                    ));
                }
                '#' if self.at_line_start() => {
                    let text = self.skip_line_comment();
                    self.out.push(Tok::at(
                        TokKind::Comment(text),
                        false,
                        self.mark_line,
                        self.mark_col,
                    ));
                    self.gapped = true;
                }
                '"' => {
                    let joint = !self.gapped;
                    let (kind, used) = scan_string(rest).map_err(|m| self.err(m))?;
                    let newlines = rest[..used].matches('\n').count();
                    self.bump(used, newlines);
                    self.gapped = false;
                    self.out
                        .push(Tok::at(kind, joint, self.mark_line, self.mark_col));
                }
                '\'' if self.gapped => {
                    let joint = !self.gapped;
                    match scan_string(rest) {
                        Ok((kind, used)) => {
                            let newlines = rest[..used].matches('\n').count();
                            self.bump(used, newlines);
                            self.gapped = false;
                            self.out
                                .push(Tok::at(kind, joint, self.mark_line, self.mark_col));
                        }
                        // Lone `'` (lifetimes, apostrophes): matches the
                        // `TokenStream` shape (`'` punct + word) instead
                        // of failing where `rustc` would not.
                        Err(_) => {
                            self.bump(1, 0);
                            self.push(TokKind::Punct('\''));
                        }
                    }
                }
                '[' => self.lex_group(']', GroupDelim::Bracket)?,
                '(' => self.lex_group(')', GroupDelim::Paren)?,
                '{' => self.lex_group('}', GroupDelim::Brace)?,
                ']' | ')' | '}' => {
                    return Err(self.err(format!("unmatched `{c}`")));
                }
                _ if is_delim(c) => {
                    self.bump(c.len_utf8(), 0);
                    self.push(TokKind::Punct(c));
                }
                _ => self.lex_word(),
            }
        }
        Ok(())
    }
}

fn lex_str_inner(s: &str) -> Result<Vec<Tok>, LexError> {
    let mut lx = StrLexer::new(s);
    lx.run()?;
    Ok(lx.out)
}

/// Lex a string source into context-free tokens. Newlines normalize to
/// [`TokKind::Newline`] (one per line break); statement-level `//`,
/// `/* */`, and whole-line `#` comments emit [`TokKind::Comment`]
/// markers (the newline itself still emits).
pub fn lex_str(s: &str) -> Result<Vec<Tok>, LexError> {
    lex_str_inner(s)
}

/// Whitespace between two span positions: newlines for line advances
/// (plus the next column's worth of leading indentation, which is
/// payload inside multiline blocks), one space per column otherwise.
/// Reconstructs the gap between shredded block pieces from span
/// coordinates alone.
#[cfg(feature = "proc-macro-api")]
pub(crate) fn span_gap_text(
    prev: proc_macro2::LineColumn,
    next: proc_macro2::LineColumn,
) -> String {
    if next.line > prev.line {
        let mut out = "\n".repeat(next.line - prev.line);
        out.push_str(&" ".repeat(next.column));
        out
    } else if next.line == prev.line && next.column > prev.column {
        " ".repeat(next.column - prev.column)
    } else {
        String::new()
    }
}

/// Verbatim source spelling of one token tree, rebuilding group
/// interiors from span gaps instead of `Display` spacing. Used for
/// tokens shredded out of a triple-quoted block, where every byte
/// between the delimiters is payload. Inner-quoted runs must still
/// tokenize as valid `rustc` tokens: comment or char-lexer hazards
/// there are stripped or rejected before a proc macro runs.
#[cfg(feature = "proc-macro-api")]
pub(crate) fn token_tree_verbatim(tt: &proc_macro2::TokenTree) -> String {
    use proc_macro2::{Delimiter, TokenTree};
    match tt {
        TokenTree::Group(g) => {
            let (open, close) = match g.delimiter() {
                Delimiter::Parenthesis => ('(', ')'),
                Delimiter::Bracket => ('[', ']'),
                Delimiter::Brace => ('{', '}'),
                Delimiter::None => ('\0', '\0'),
            };
            let start = g.span().start();
            let end = g.span().end();
            let mut out = String::new();
            if open != '\0' {
                out.push(open);
            }
            let mut prev = proc_macro2::LineColumn {
                line: start.line,
                // `Delimiter::None` groups have no opener in source, so
                // their first inner token baselines at the group start.
                column: if open != '\0' {
                    start.column + 1
                } else {
                    start.column
                },
            };
            for inner in g.stream() {
                out.push_str(&span_gap_text(prev, inner.span().start()));
                out.push_str(&token_tree_verbatim(&inner));
                prev = inner.span().end();
            }
            if close != '\0' {
                let close_pos = proc_macro2::LineColumn {
                    line: end.line,
                    column: end.column.saturating_sub(1),
                };
                out.push_str(&span_gap_text(prev, close_pos));
                out.push(close);
            }
            out
        }
        TokenTree::Ident(ident) => ident.to_string(),
        TokenTree::Literal(lit) => lit.to_string(),
        TokenTree::Punct(p) => p.as_char().to_string(),
    }
}

/// Lex a `TokenStream` into the same context-free tokens. Newlines come
/// from span positions only (one per line advanced, inside groups too);
/// no syntax is consulted. Span-adjacent string shreds fuse back to
/// source spelling before `lex_string_spelling`; degenerate
/// (zero-width, e.g. `quote!`) spans carry no adjacency signal, so
/// literals there take the spaced reading. Runs between inner quotes
/// arrive as bare `rustc` tokens, so they must tokenize cleanly there:
/// `//` or `/*` inside inner quotes is stripped as a Rust comment
/// before this runs (use file input or escaped quotes for such
/// payloads, e.g. `xmlns="http://..."` after an even quote count).
#[cfg(feature = "proc-macro-api")]
pub fn lex_tokens(ts: &proc_macro2::TokenStream) -> Result<Vec<Tok>, LexError> {
    use proc_macro2::{Delimiter, Spacing, TokenTree};

    struct Walker {
        out: Vec<Tok>,
        gapped: bool,
        prev_end: Option<proc_macro2::LineColumn>,
        prev_joint: bool,
        /// Fused raw spellings of an adjacent string-literal run plus
        /// the joint flag of its first piece.
        pending_str: Option<(String, bool)>,
        /// Start coordinates of the pending run's first piece (`0`
        /// when unknown). Only used to rebase fragment-relative
        /// positions when a spanning literal splits the run.
        pending_line: usize,
        pending_col: usize,
        /// Start coordinates of the token currently being scanned
        /// (1-based; `0` means unknown). Set by `note_position` from
        /// each token's own span; degenerate spans record `(0, 0)`.
        mark_line: usize,
        mark_col: usize,
    }

    impl Walker {
        fn new() -> Self {
            Self {
                out: Vec::new(),
                gapped: true,
                prev_end: None,
                prev_joint: false,
                pending_str: None,
                pending_line: 0,
                pending_col: 0,
                mark_line: 0,
                mark_col: 0,
            }
        }

        /// Positional only: newlines from line advances, adjacency from
        /// span equality (or joint spacing). Degenerate spans reset to
        /// gapped: they carry no position signal.
        fn note_position(&mut self, start: proc_macro2::LineColumn, end: proc_macro2::LineColumn) {
            if start == end {
                self.gapped = true;
                self.mark_line = 0;
                self.mark_col = 0;
            } else {
                match self.prev_end {
                    None => self.gapped = true,
                    Some(prev) => {
                        if start.line > prev.line {
                            for i in 0..(start.line - prev.line) {
                                // Newlines terminate the lines being left;
                                // columns are unknowable here, so only the
                                // line is recorded (`0` col = unknown).
                                self.out
                                    .push(Tok::at(TokKind::Newline, false, prev.line + i, 0));
                            }
                            self.gapped = true;
                        } else {
                            self.gapped = !(prev == start || self.prev_joint);
                        }
                    }
                }
                // proc_macro2 columns are 0-based byte offsets; toks are
                // 1-based.
                self.mark_line = start.line;
                self.mark_col = start.column + 1;
            }
            self.prev_end = Some(end);
            self.prev_joint = false;
        }

        /// True when the pending fused run ends inside an open
        /// string segment, wherever that segment starts in the run
        /// (a glued string or word prefix ahead of `"""` does not
        /// hide it). Both shapes stay in raw collection: an open
        /// `"""` block, and a dangling `"` an open quote left by a
        /// spanning literal when a normal quoted string sits between
        /// two odd-quote blocks (its content then arrives as bare
        /// tokens). Every following token until the close is payload,
        /// whatever shape `rustc` shredded it into (bare digits
        /// between inner quotes, idents, punctuation, groups).
        fn pending_open_string(&self) -> bool {
            match &self.pending_str {
                Some((raw, _)) => matches!(
                    scan_buffer_tail(raw).1,
                    BufferTail::OpenBlock(_) | BufferTail::OpenQuote(_)
                ),
                None => false,
            }
        }

        /// Emit one pending fragment: pure string spellings keep the
        /// `lex_string_spelling` reading; fragments carrying DSL
        /// debris from a spanning literal (a completed block, then
        /// the next statement's words, then an opening quote) lex
        /// through `lex_str_inner` with the pending joint and start
        /// coordinates rebased onto the first token.
        fn emit_raw(
            &mut self,
            raw: &str,
            joint: bool,
            line: usize,
            col: usize,
        ) -> Result<(), LexError> {
            if raw.is_empty() {
                return Ok(());
            }
            if spelling_is_pure_strings(raw) {
                let toks = lex_string_spelling(raw, joint).map_err(|m| LexError {
                    line: 0,
                    col: 0,
                    msg: m,
                    kind: None,
                })?;
                self.out.extend(toks);
                return Ok(());
            }
            let mut toks = lex_str_inner(raw)?;
            if let Some(first) = toks.first_mut() {
                first.joint = joint;
            }
            if line > 0 {
                for tok in &mut toks {
                    if tok.line > 0 {
                        if tok.line == 1 && col > 0 {
                            tok.col += col - 1;
                        }
                        tok.line += line - 1;
                    }
                }
            }
            self.out.extend(toks);
            Ok(())
        }

        /// Split the pending run at a completed segment boundary:
        /// when an append closed a block and left DSL debris plus an
        /// unterminated quote behind, emit everything before that
        /// quote now and keep the quote as the new pending run, so
        /// the next fused piece can complete the next block. Pure
        /// string runs and still-open blocks stay pending for the
        /// next fusion. Emission failures defer (the run is restored
        /// whole); the eventual flush re-lexes and reports for real.
        fn settle_pending(&mut self) -> Result<(), LexError> {
            let Some((raw, joint)) = self.pending_str.take() else {
                return Ok(());
            };
            let (line, col) = (self.pending_line, self.pending_col);
            let (start, tail) = scan_buffer_tail(&raw);
            let keep = match tail {
                BufferTail::OpenBlock(_) => true,
                BufferTail::Clean => spelling_is_pure_strings(&raw),
                BufferTail::OpenQuote(_) => spelling_is_pure_strings(&raw[..start]),
            };
            if keep {
                self.pending_str = Some((raw, joint));
                return Ok(());
            }
            let emit_upto = match tail {
                BufferTail::Clean => raw.len(),
                _ => start,
            };
            if self.emit_raw(&raw[..emit_upto], joint, line, col).is_err() {
                self.pending_str = Some((raw, joint));
                return Ok(());
            }
            if emit_upto < raw.len() {
                let prefix = &raw[..emit_upto];
                let newlines = prefix.matches('\n').count();
                let tail_joint = !prefix.ends_with(|c: char| c.is_whitespace());
                let (tline, tcol) = if line > 0 {
                    let tcol = if newlines == 0 {
                        if col > 0 {
                            col + prefix.chars().count()
                        } else {
                            0
                        }
                    } else {
                        let line_start = prefix.rfind('\n').map(|i| i + 1).unwrap_or(0);
                        prefix[line_start..].chars().count() + 1
                    };
                    (line + newlines, tcol)
                } else {
                    (0, 0)
                };
                self.pending_str = Some((raw[emit_upto..].to_string(), tail_joint));
                self.pending_line = tline;
                self.pending_col = tcol;
            }
            Ok(())
        }

        fn flush_str(&mut self) -> Result<(), LexError> {
            if let Some((raw, joint)) = self.pending_str.take() {
                let (line, col) = (self.pending_line, self.pending_col);
                self.emit_raw(&raw, joint, line, col)?;
            }
            Ok(())
        }

        fn push(&mut self, kind: TokKind) {
            let joint = !self.gapped;
            self.gapped = false;
            self.out
                .push(Tok::at(kind, joint, self.mark_line, self.mark_col));
        }

        fn walk_stream(&mut self, ts: &proc_macro2::TokenStream) -> Result<(), LexError> {
            let trees: Vec<TokenTree> = ts.clone().into_iter().collect();
            self.walk_trees(&trees)
        }

        fn walk_trees(&mut self, trees: &[TokenTree]) -> Result<(), LexError> {
            for tt in trees {
                // Inside an open string segment (a triple-quoted
                // block, or a dangling quote a spanning literal left
                // around a normal quoted string between blocks) every
                // token is payload: fuse its verbatim spelling (plus
                // the span gap before it) into the pending run instead
                // of flushing an unterminated string. Bare runs
                // between inner quotes (`width="14"`) arrive as digit,
                // ident, punct, or group tokens here. Degenerate spans
                // carry no adjacency signal and keep the spaced
                // reading below.
                let (start, end) = (tt.span().start(), tt.span().end());
                if start != end && self.pending_open_string() {
                    let gap = self
                        .prev_end
                        .map(|prev| span_gap_text(prev, start))
                        .unwrap_or_default();
                    let spelling = token_tree_verbatim(tt);
                    if let Some((raw, _)) = &mut self.pending_str {
                        raw.push_str(&gap);
                        raw.push_str(&spelling);
                    }
                    self.prev_end = Some(end);
                    self.prev_joint = false;
                    self.gapped = false;
                    self.settle_pending()?;
                    continue;
                }
                match tt {
                    TokenTree::Group(g) => {
                        let (start, end) = (g.span().start(), g.span().end());
                        self.flush_str()?;
                        self.note_position(start, end);
                        let mut inner = Walker::new();
                        inner.walk_stream(&g.stream())?;
                        inner.flush_str()?;
                        // Edge gaps are positional: the opener sits at the
                        // group start (one column wide), the closer just
                        // before the group end. Degenerate spans report a
                        // gap (spaced reading, like string lexing).
                        let inner_trees: Vec<TokenTree> = g.stream().into_iter().collect();
                        let open_joint = inner_trees.first().is_some_and(|first| {
                            let s = first.span().start();
                            s.line == start.line && s.column == start.column + 1
                        }) || inner_trees.is_empty();
                        let close_joint = inner_trees.last().is_some_and(|last| {
                            let e = last.span().end();
                            e.line == end.line && e.column + 1 == end.column
                        }) || inner_trees.is_empty();
                        if open_joint
                            && let Some(idx) = inner.out.iter().position(|t| {
                                !matches!(t.kind, TokKind::Newline | TokKind::Semicolon)
                            })
                        {
                            inner.out[idx].joint = true;
                        }
                        let mut group = |delim| TokKind::Group {
                            delim,
                            inner: std::mem::take(&mut inner.out),
                            open_joint,
                            close_joint,
                        };
                        match g.delimiter() {
                            Delimiter::Parenthesis => self.push(group(GroupDelim::Paren)),
                            Delimiter::Bracket => self.push(group(GroupDelim::Bracket)),
                            Delimiter::Brace => self.push(group(GroupDelim::Brace)),
                            // Transparent: splice contents through.
                            Delimiter::None => {
                                for mut t in inner.out {
                                    if matches!(t.kind, TokKind::Newline | TokKind::Semicolon) {
                                        self.out.push(t);
                                        self.gapped = true;
                                    } else {
                                        t.joint = false;
                                        self.out.push(t);
                                        self.gapped = false;
                                    }
                                }
                            }
                        }
                    }
                    TokenTree::Ident(ident) => {
                        let (start, end) = (ident.span().start(), ident.span().end());
                        self.flush_str()?;
                        self.note_position(start, end);
                        self.push(TokKind::Word(ident.to_string()));
                    }
                    TokenTree::Literal(lit) => {
                        let (start, end) = (lit.span().start(), lit.span().end());
                        let spelling = lit.to_string();
                        let stringy = spelling.starts_with('"') || spelling.starts_with('\'');
                        if stringy
                            && start != end
                            && self.prev_end.map(|p| p == start).unwrap_or(false)
                        {
                            // Shredded `"""` run (or `"a""b"`): fuse raw.
                            if self.pending_str.is_none() {
                                self.pending_line = start.line;
                                self.pending_col = start.column + 1;
                            }
                            let raw = match self.pending_str.take() {
                                Some((mut raw, joint)) => {
                                    raw.push_str(&spelling);
                                    (raw, joint)
                                }
                                None => (spelling, !self.gapped),
                            };
                            self.pending_str = Some(raw);
                            self.prev_end = Some(end);
                            self.prev_joint = false;
                            self.settle_pending()?;
                            continue;
                        }
                        self.flush_str()?;
                        self.note_position(start, end);
                        if stringy {
                            let joint = !self.gapped;
                            self.pending_str = Some((spelling, joint));
                            self.pending_line = self.mark_line;
                            self.pending_col = self.mark_col;
                            self.gapped = false;
                        } else {
                            self.push(TokKind::Word(spelling));
                        }
                    }
                    TokenTree::Punct(p) => {
                        let (start, end) = (p.span().start(), p.span().end());
                        let ch = p.as_char();
                        self.flush_str()?;
                        self.note_position(start, end);
                        if ch == ';' {
                            self.out.push(Tok::at(
                                TokKind::Semicolon,
                                false,
                                self.mark_line,
                                self.mark_col,
                            ));
                            self.gapped = true;
                        } else {
                            self.push(TokKind::Punct(ch));
                        }
                        if p.spacing() == Spacing::Joint {
                            self.prev_joint = true;
                            self.gapped = false;
                        }
                    }
                }
            }
            Ok(())
        }
    }

    let mut w = Walker::new();
    w.walk_stream(ts)?;
    w.flush_str()?;
    Ok(w.out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Tok {
        Tok::fresh(TokKind::Word(s.to_string()), false)
    }

    fn wj(s: &str) -> Tok {
        Tok::fresh(TokKind::Word(s.to_string()), true)
    }

    fn punct(c: char) -> Tok {
        Tok::fresh(TokKind::Punct(c), false)
    }

    fn punctj(c: char) -> Tok {
        Tok::fresh(TokKind::Punct(c), true)
    }

    fn str_tok(s: &str) -> Tok {
        str_tok_q(s, '"')
    }

    fn str_tok_q(s: &str, quote: char) -> Tok {
        Tok::fresh(
            TokKind::Str {
                text: s.to_string(),
                quote,
            },
            false,
        )
    }

    fn block_tok(s: &str) -> Tok {
        Tok::fresh(TokKind::BlockStr(s.to_string()), false)
    }

    fn nl() -> Tok {
        Tok::fresh(TokKind::Newline, false)
    }

    fn comment(s: &str) -> Tok {
        Tok::fresh(TokKind::Comment(s.to_string()), false)
    }

    fn semi() -> Tok {
        Tok::fresh(TokKind::Semicolon, false)
    }

    /// Both frontends must emit identical streams for the same source.
    /// `TokenStream` parsing normalizes `\r\n` to `\n`, so inputs here
    /// use `\n` only.
    #[cfg(feature = "proc-macro-api")]
    fn assert_both(text: &str, expected: Vec<Tok>) {
        let from_str = lex_str(text).expect("string lex must succeed");
        assert_eq!(from_str, expected, "string lexer mismatch for {text:?}");
        let ts: proc_macro2::TokenStream = text.parse().expect("must tokenize");
        let from_tokens = lex_tokens(&ts).expect("token lex must succeed");
        assert_eq!(
            from_tokens, expected,
            "token lexer mismatch for {text:?}\nstring: {from_str:?}"
        );
    }

    #[test]
    fn lex_simple_command() {
        let toks = lex_str("ECHO hi").unwrap();
        assert_eq!(toks, vec![w("ECHO"), w("hi")]);
    }

    #[test]
    fn lex_newlines_and_semicolons() {
        let toks = lex_str("ECHO hi\nWRITE x").unwrap();
        assert_eq!(toks, vec![w("ECHO"), w("hi"), nl(), w("WRITE"), w("x")]);
        let toks = lex_str("ECHO hi; WRITE x").unwrap();
        assert_eq!(toks, vec![w("ECHO"), w("hi"), semi(), w("WRITE"), w("x")]);
    }

    #[test]
    fn lex_operators_are_positional() {
        let toks = lex_str("LET $x: INT = $a == 1").unwrap();
        assert_eq!(
            toks,
            vec![
                w("LET"),
                punct(VAR_SIGIL_CHAR),
                wj("x"),
                punctj(':'),
                w("INT"),
                punct('='),
                punct(VAR_SIGIL_CHAR),
                wj("a"),
                punct('='),
                punctj('='),
                w("1"),
            ]
        );
    }

    #[test]
    fn lex_strings_verbatim() {
        let toks = lex_str("ECHO \"a\\nb\"").unwrap();
        assert_eq!(toks, vec![w("ECHO"), str_tok("a\\nb")]);
        let toks = lex_str("ECHO 'hi'").unwrap();
        assert_eq!(toks, vec![w("ECHO"), str_tok_q("hi", '\'')]);
    }

    #[test]
    fn lex_block_string_atomic() {
        let toks = lex_str("ECHO \"\"\"hi\"\"\"").unwrap();
        assert_eq!(toks, vec![w("ECHO"), block_tok("\"\"\"hi\"\"\"")]);
    }

    #[test]
    fn lex_groups_nest() {
        let toks = lex_str("[env:X] ECHO hi").unwrap();
        assert_eq!(
            toks,
            vec![
                Tok::fresh(
                    TokKind::Group {
                        delim: GroupDelim::Bracket,
                        inner: vec![wj("env"), punctj(':'), wj("X")],
                        open_joint: true,
                        close_joint: true,
                    },
                    false,
                ),
                w("ECHO"),
                w("hi"),
            ]
        );
    }

    #[test]
    fn lex_comments_emit_markers_but_newline_stays() {
        let toks = lex_str("// hello\nECHO hi").unwrap();
        assert_eq!(toks, vec![comment("// hello"), nl(), w("ECHO"), w("hi")]);
        // Mid-line `//` marks too (jointness preserved for run
        // gluing); mid-line `/* */` is payload text, not a comment:
        // comments are statement-level (line start) only, matching
        // the grammar's dual reading.
        let toks = lex_str("ECHO hi //c").unwrap();
        assert_eq!(toks, vec![w("ECHO"), w("hi"), comment("//c")]);
        let toks = lex_str("ECHO a//b").unwrap();
        assert_eq!(
            toks,
            vec![
                w("ECHO"),
                w("a"),
                Tok::fresh(TokKind::Comment("//b".to_string()), true),
            ]
        );
        let toks = lex_str("ECHO hi /* mid */").unwrap();
        assert_eq!(
            toks,
            vec![
                w("ECHO"),
                w("hi"),
                punct('/'),
                punctj('*'),
                w("mid"),
                punct('*'),
                punctj('/'),
            ]
        );
    }

    #[test]
    fn lex_splits_where_rustc_splits() {
        // Operators split in both frontends (joint flags keep payloads
        // reassemblable in the parser); only `10s`-style alphanumerics
        // stay whole.
        let toks = lex_str("RUN echo --flag a/b 10s 1.0.0").unwrap();
        assert_eq!(
            toks,
            vec![
                w("RUN"),
                w("echo"),
                punct('-'),
                punctj('-'),
                wj("flag"),
                w("a"),
                punctj('/'),
                wj("b"),
                w("10s"),
                w("1"),
                punctj('.'),
                wj("0"),
                punctj('.'),
                wj("0"),
            ]
        );
    }

    #[test]
    fn lex_crlf_normalizes() {
        let toks = lex_str("ECHO hi\r\nWRITE x").unwrap();
        assert_eq!(toks, vec![w("ECHO"), w("hi"), nl(), w("WRITE"), w("x")]);
    }

    #[test]
    fn lex_unclosed_group_errors() {
        assert!(lex_str("ECHO [hi").is_err());
        assert!(lex_str("ECHO \"hi").is_err());
    }

    #[cfg(feature = "proc-macro-api")]
    #[test]
    fn both_frontends_agree_on_commands() {
        assert_both("ECHO hi", vec![w("ECHO"), w("hi")]);
        assert_both(
            "ECHO hi\nWRITE x",
            vec![w("ECHO"), w("hi"), nl(), w("WRITE"), w("x")],
        );
        assert_both(
            "[env:X] ECHO hi",
            vec![
                Tok::fresh(
                    TokKind::Group {
                        delim: GroupDelim::Bracket,
                        inner: vec![wj("env"), punctj(':'), wj("X")],
                        open_joint: true,
                        close_joint: true,
                    },
                    false,
                ),
                w("ECHO"),
                w("hi"),
            ],
        );
    }

    #[cfg(feature = "proc-macro-api")]
    #[test]
    fn both_frontends_agree_on_exprs() {
        assert_both(
            "LET $x: INT = $a + $b",
            vec![
                w("LET"),
                punct(VAR_SIGIL_CHAR),
                wj("x"),
                punctj(':'),
                w("INT"),
                punct('='),
                punct(VAR_SIGIL_CHAR),
                wj("a"),
                punct('+'),
                punct(VAR_SIGIL_CHAR),
                wj("b"),
            ],
        );
    }

    #[cfg(feature = "proc-macro-api")]
    #[test]
    fn both_frontends_fuse_block_strings() {
        assert_both(
            "ECHO \"\"\"hi\"\"\"",
            vec![w("ECHO"), block_tok("\"\"\"hi\"\"\"")],
        );
    }

    #[cfg(feature = "proc-macro-api")]
    #[test]
    fn both_frontends_agree_on_block_with_bare_runs() {
        // Bare runs between inner quotes shred into digit, punct,
        // ident, and group tokens. Inside an open block they fuse
        // back verbatim: one block token, no padding, same as the
        // string lexer. Spaced literals outside a block are not
        // fused (see `degenerate_spans_take_spaced_reading` and the
        // gap cases in `both_frontends_agree_on_commands`).
        assert_both(
            "ECHO \"\"\"<svg width=\"14\"></svg>\"\"\"",
            vec![w("ECHO"), block_tok("\"\"\"<svg width=\"14\"></svg>\"\"\"")],
        );
        assert_both(
            "ECHO \"\"\"<svg a=\"2.5\" b=\"-3\" c=\"x-y\" d=\"(1,2)\" e=\"true\"></svg>\"\"\"",
            vec![
                w("ECHO"),
                block_tok(
                    "\"\"\"<svg a=\"2.5\" b=\"-3\" c=\"x-y\" d=\"(1,2)\" e=\"true\"></svg>\"\"\"",
                ),
            ],
        );
        assert_both(
            "ECHO \"\"\"<svg points=\"14 20\"></svg>\"\"\"",
            vec![
                w("ECHO"),
                block_tok("\"\"\"<svg points=\"14 20\"></svg>\"\"\""),
            ],
        );
        // Two blocks with odd inner-quote counts: `rustc` pairs the
        // third closing quote of the first with the first opening
        // quote of the second into one spanning literal. The split
        // at the consumed boundary keeps both blocks and the word
        // between them exact.
        assert_both(
            "ECHO \"\"\"3\" bolt\"\"\"\nECHO \"\"\"5\" pipe width=\"14\" ok\"\"\"",
            vec![
                w("ECHO"),
                block_tok("\"\"\"3\" bolt\"\"\""),
                nl(),
                w("ECHO"),
                block_tok("\"\"\"5\" pipe width=\"14\" ok\"\"\""),
            ],
        );
        // A normal quoted string between two odd-quote blocks: the
        // spanning literals pair each block boundary with a quote of
        // `"hello"`, leaving a dangling `"` (an open quote, not an
        // open block) around the bare `hello` ident. Raw collection
        // must stay active across it or the flush dies unterminated.
        assert_both(
            "ECHO \"\"\"3\" bolt\"\"\"\nECHO \"hello\"\nECHO \"\"\"5\" ok\"\"\"",
            vec![
                w("ECHO"),
                block_tok("\"\"\"3\" bolt\"\"\""),
                nl(),
                w("ECHO"),
                str_tok("hello"),
                nl(),
                w("ECHO"),
                block_tok("\"\"\"5\" ok\"\"\""),
            ],
        );
        // Multiline bare runs keep their leading indentation on
        // continued lines, in digits and in groups alike.
        assert_both(
            "ECHO \"\"\"\n    <svg viewBox=\"0 0\n        100 100\"></svg>\n    \"\"\"",
            vec![
                w("ECHO"),
                block_tok("\"\"\"\n    <svg viewBox=\"0 0\n        100 100\"></svg>\n    \"\"\""),
            ],
        );
        assert_both(
            "ECHO \"\"\"<svg data-cfg=\"{\n        a: 1\n    }\" width=\"14\"></svg>\"\"\"",
            vec![
                w("ECHO"),
                block_tok(
                    "\"\"\"<svg data-cfg=\"{\n        a: 1\n    }\" width=\"14\"></svg>\"\"\"",
                ),
            ],
        );
        // A glued word prefix ahead of `"""` hides nothing: the
        // block token stays joint with the prefix, as `lex_str`
        // reads it.
        assert_both(
            "ECHO prefix\"\"\"<svg width=\"14\"></svg>\"\"\"",
            vec![
                w("ECHO"),
                w("prefix"),
                Tok::fresh(
                    TokKind::BlockStr("\"\"\"<svg width=\"14\"></svg>\"\"\"".to_string()),
                    true,
                ),
            ],
        );
        // Paired delimiters straddling two blocks: the group token
        // carries the first block's close and the second's open in
        // one spelling. Both frontends still agree token for token.
        let text = "LET $a: STRING = \"\"\"open \"(\" \"\"\"\nLET $b: STRING = \"\"\" \")\" width=\"14\" \"\"\"";
        let from_str = lex_str(text).expect("string lex must succeed");
        let ts: proc_macro2::TokenStream = text.parse().expect("must tokenize");
        let from_tokens = lex_tokens(&ts).expect("token lex must succeed");
        assert_eq!(from_tokens, from_str, "group-straddled blocks for {text:?}");
    }

    #[cfg(feature = "proc-macro-api")]
    #[test]
    fn degenerate_spans_take_spaced_reading() {
        let ts = quote::quote! { ECHO "a" "b" };
        let toks = lex_tokens(&ts).expect("degenerate lex must succeed");
        let strs: Vec<_> = toks
            .iter()
            .filter(|t| matches!(t.kind, TokKind::Str { .. }))
            .collect();
        assert_eq!(strs.len(), 2, "synthetic spans must not fuse: {toks:?}");
    }
}
