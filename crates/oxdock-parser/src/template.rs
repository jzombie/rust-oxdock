//! Template placeholder scanning shared by expansion and static
//! checks: one implementation of the `{{ ... }}` rules, so the two
//! can never disagree on what counts as a read.
//!
//! Rules (mirroring the historical `expand_string` loop one for one):
//! - `\{{` is literal text, never an opener. `\\` is a literal
//!   backslash and never escapes what follows it.
//! - A lone backslash escapes nothing for scanning: only the
//!   backslash is literal, the next character reprocesses normally.
//! - `{{` opens only when a matching `}}` follows outside every
//!   string literal in the placeholder body (`".."`, `'..'`, and
//!   `""".."""` blocks with backslash escapes honored, exactly as
//!   [`scan_atoms`] reads them); otherwise the rest is literal text,
//!   exactly as expansion renders it verbatim. A `}}` inside a
//!   string is arg text, so `${{ inputs.x }}` rides in call args.
//! - Placeholder keys arrive trimmed; closers never nest.
//! - Byte-oriented and allocation-free: braces and the backslash are
//!   ASCII, so no multibyte character can match, and every cut lands
//!   on an ASCII boundary.

use oxdock_diagnostics::{Diagnostic, DiagnosticResult};

use crate::constants::{KEY_PATH_SEPARATOR, VAR_SIGIL_CHAR};
use crate::diagnostics as template_diag;

/// One raw segment of template text: literal bytes, or one unescaped
/// `{{ ... }}` with its trimmed key plus the verbatim raw slice.
/// Escapes are NOT processed here; consumers apply them to
/// [`TemplateSegment::Text`] themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateSegment<'a> {
    /// Literal text up to the next placeholder (may hold backslashes
    /// and unclosed `{{`, verbatim).
    Text(&'a str),
    /// An unescaped placeholder; `key` is the trimmed interior and
    /// `raw` is the full `{{ ... }}` slice verbatim (braces plus the
    /// original inner spacing), so rewriters can splice the key
    /// without touching surrounding bytes.
    Placeholder { key: &'a str, raw: &'a str },
}

/// One parsed `{{ ... }}` call body: `[MODULE::]FUNC(args_raw)`.
///
/// Single grammar behind every phase: parse-time qualification,
/// static checking, and runtime dispatch all read the same shape,
/// so the three can never disagree on what counts as a call.
/// `module` is `None` for bare `FUNC(...)` heads (statement-scope
/// resolution decides those); `name_span` is the byte range of
/// `name` inside the input `key`, so rewriters can splice exactly
/// the head without touching surrounding spacing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceholderCall<'a> {
    /// `MODULE` in `MODULE::FUNC(...)`, or `None` for bare heads.
    pub module: Option<&'a str>,
    /// Function head (`FUNC`).
    pub name: &'a str,
    /// Byte range of `name` inside the input `key`.
    pub name_span: std::ops::Range<usize>,
    /// Raw bytes between the parens (untrimmed, unsplit).
    pub args_raw: &'a str,
}

fn is_module_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn is_bare_head(name: &str) -> bool {
    let mut chars = name.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_uppercase()) {
        return false;
    }
    chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Parse one placeholder key as `[MODULE::]FUNC(args)`.
///
/// Returns `None` when the key is not exactly one call: missing
/// parens, lowercase bare heads, bad `MODULE`/`FUNC` spellings, an
/// unbalanced paren group, or trailing bytes past the closer
/// (compounds like `LEN($a) + LEN($b)` stay untouched). The paren
/// scan tracks both quote styles with backslash escapes, so a paren
/// inside `'a(b'` or `"a(b"` never affects depth; whether the arg
/// grammar accepts that style is the caller's decision.
pub fn parse_placeholder_call(key: &str) -> Option<PlaceholderCall<'_>> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base = key.find(trimmed).unwrap_or(0);
    let paren = trimmed.find('(')?;
    let (head_raw, rest) = trimmed.split_at(paren);
    let head = head_raw.trim_end();
    if head.is_empty() {
        return None;
    }
    enum Head<'a> {
        Bare(&'a str),
        Qualified { name: &'a str, start: usize },
    }
    let head_parsed =
        if let Some((left, right)) = head.split_once(crate::constants::MODULE_SEPARATOR) {
            if left.is_empty() || !left.chars().all(is_module_char) {
                return None;
            }
            let name = right.trim();
            if name.is_empty() || !name.chars().all(is_module_char) {
                return None;
            }
            // Qualified heads stay permissive here (runtime spellings
            // allow `alnum _ -`); resolution validates case later, so an
            // unknown-case head still fails naming the culprit.
            // `head` opens `trimmed`, so the name offset inside `head`
            // is its offset inside `trimmed` too.
            let colon = head
                .find(crate::constants::MODULE_SEPARATOR)
                .expect("split found ::");
            let leading = head[colon + 2..].len() - head[colon + 2..].trim_start().len();
            Head::Qualified {
                name,
                start: colon + 2 + leading,
            }
        } else {
            if !is_bare_head(head) {
                return None;
            }
            Head::Bare(head)
        };
    // The shared atom scan drives depth: quoted runs (including
    // `"""` blocks) arrive whole as Text, so parens inside strings
    // never count. Only structural opens and closes move depth.
    let mut depth: usize = 0;
    let mut close_at: Option<usize> = None;
    for atom in scan_atoms(rest) {
        match atom.kind {
            // Only parens move depth here, exactly as before: quoted
            // runs arrive whole as Text, and other brackets never
            // counted. Unbalanced cross-kind input fails closed below.
            AtomKind::Open if atom.text == "(" => depth += 1,
            AtomKind::Close if atom.text == ")" => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
                if depth == 0 {
                    close_at = Some(atom.start);
                    break;
                }
            }
            _ => {}
        }
    }
    let close_at = close_at?;
    if !rest[close_at + 1..].trim().is_empty() {
        return None;
    }
    let args_raw = &rest[1..close_at];
    match head_parsed {
        Head::Bare(name) => {
            let start = base + trimmed.find(name).unwrap_or(0);
            Some(PlaceholderCall {
                module: None,
                name,
                name_span: start..start + name.len(),
                args_raw,
            })
        }
        Head::Qualified { name, start } => {
            let abs = base + start;
            Some(PlaceholderCall {
                module: Some(
                    &head[..head
                        .find(crate::constants::MODULE_SEPARATOR)
                        .expect("split found ::")],
                ),
                name,
                name_span: abs..abs + name.len(),
                args_raw,
            })
        }
    }
}

/// One lexical atom of placeholder arg text. Bracket depth tracking
/// and top-level splitting share this single scan, so quote rules —
/// including `"""` blocks — can never disagree between the splitter
/// and the paren matcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtomKind {
    /// One of `([{`.
    Open,
    /// One of `)]}`.
    Close,
    /// A separator candidate (`,` or `:`); consumers decide which splits.
    Sep(char),
    /// Anything else: a maximal run that is either one quoted string
    /// (`".."`, `'..'`, or a whole `""".."""` block with backslash
    /// escapes honored) or unquoted text up to the next structural
    /// character. Commas and brackets inside a quoted run never surface.
    Text,
}

/// A scanned atom with its byte offset in the scanned source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Atom<'a> {
    pub kind: AtomKind,
    pub text: &'a str,
    pub start: usize,
}

/// Scan placeholder arg text into atoms. Unterminated quotes run to
/// end of input as text; downstream value resolution fails those
/// closed, exactly as before.
pub fn scan_atoms(src: &str) -> Vec<Atom<'_>> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut text_from: Option<usize> = None;
    while i < bytes.len() {
        let b = bytes[i];
        // A `"""` opener consumes through its unescaped closer.
        if b == b'"' && bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"') {
            if let Some(s) = text_from.take()
                && s != i
            {
                out.push(Atom {
                    kind: AtomKind::Text,
                    text: &src[s..i],
                    start: s,
                });
            }
            let start = i;
            i += 3;
            let mut escaped = false;
            while i < bytes.len() {
                if escaped {
                    escaped = false;
                    i += 1;
                } else if bytes[i] == b'\\' {
                    escaped = true;
                    i += 1;
                } else if bytes[i] == b'"'
                    && bytes.get(i + 1) == Some(&b'"')
                    && bytes.get(i + 2) == Some(&b'"')
                {
                    i += 3;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push(Atom {
                kind: AtomKind::Text,
                text: &src[start..i],
                start,
            });
            continue;
        }
        // A single-quote opener consumes through its unescaped closer.
        if b == b'"' || b == b'\'' {
            if let Some(s) = text_from.take()
                && s != i
            {
                out.push(Atom {
                    kind: AtomKind::Text,
                    text: &src[s..i],
                    start: s,
                });
            }
            let q = b;
            let start = i;
            i += 1;
            let mut escaped = false;
            while i < bytes.len() {
                if escaped {
                    escaped = false;
                } else if bytes[i] == b'\\' {
                    escaped = true;
                } else if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(Atom {
                kind: AtomKind::Text,
                text: &src[start..i],
                start,
            });
            continue;
        }
        let kind = match b {
            b'(' | b'[' | b'{' => Some(AtomKind::Open),
            b')' | b']' | b'}' => Some(AtomKind::Close),
            b',' | b':' => Some(AtomKind::Sep(b as char)),
            _ => None,
        };
        if let Some(kind) = kind {
            if let Some(s) = text_from.take()
                && s != i
            {
                out.push(Atom {
                    kind: AtomKind::Text,
                    text: &src[s..i],
                    start: s,
                });
            }
            out.push(Atom {
                kind,
                text: &src[i..i + 1],
                start: i,
            });
            i += 1;
        } else {
            if text_from.is_none() {
                text_from = Some(i);
            }
            i += 1;
        }
    }
    if let Some(s) = text_from.take()
        && s < bytes.len()
    {
        out.push(Atom {
            kind: AtomKind::Text,
            text: &src[s..],
            start: s,
        });
    }
    out
}

/// Split on a top-level separator, keeping quoted strings, `"""`
/// blocks, and bracket groups intact. Shared by comma arg lists and
/// map-entry `key: value` pairs; only the separator differs.
fn split_on(src: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut depth: usize = 0;
    for atom in scan_atoms(src) {
        match atom.kind {
            AtomKind::Open => {
                depth += 1;
                current.push_str(atom.text);
            }
            AtomKind::Close => {
                depth = depth.saturating_sub(1);
                current.push_str(atom.text);
            }
            AtomKind::Sep(c) if c == sep && depth == 0 => {
                out.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push_str(atom.text),
        }
    }
    let last = current.trim();
    if !(out.is_empty() && last.is_empty()) {
        out.push(last.to_string());
    }
    out
}

/// Split call args on top-level commas, keeping quoted strings,
/// `"""` blocks, and bracket groups intact.
pub fn split_placeholder_args(src: &str) -> Vec<String> {
    split_on(src, ',')
}

/// Split on a top-level separator character. Only `,` and `:` are
/// tokenized by [`scan_atoms`]; anything else is a programming error
/// and fails fast. (A plain assert: the workspace bans `cfg`-based
/// macros outside the `sys` crates, so no `debug_assert!` here.)
pub fn split_top_level(src: &str, sep: char) -> Vec<String> {
    assert!(
        matches!(sep, ',' | ':'),
        "scan_atoms only tokenizes ',' and ':' separators"
    );
    split_on(src, sep)
}

/// Parse one string literal in any spelling: `"""` blocks lower
/// through the shared block lowering, `"..."` and `'...'` unescape
/// through the shared unescaper. Returns `None` when `src` is not a
/// single string literal. Single owner for placeholder string syntax:
/// value and key paths both route here, so a new spelling lands once.
///
/// Closer validation rides [`scan_atoms`]: the input must scan as one
/// quoted text atom spanning all of `src`, and the closer is matched
/// from the opener with escapes honored. Adjacent literals (`"a" "b"`),
/// infix expressions (`"a" + "b"`), and trailing-escape inputs (`"foo\"`)
/// fail closed instead of merging or truncating.
pub fn parse_string_literal(src: &str) -> Option<DiagnosticResult<String>> {
    let atoms = scan_atoms(src);
    let [atom] = atoms.as_slice() else {
        return None;
    };
    if atom.kind != AtomKind::Text || atom.start != 0 || atom.text != src {
        return None;
    }
    if src.starts_with("\"\"\"") {
        return Some(parse_block_literal(src));
    }
    for quote in ['"', '\''] {
        if src.starts_with(quote) {
            return Some(parse_quoted_literal(src, quote));
        }
    }
    None
}

/// Match one `"..."` or `'...'` literal from its opener to its first
/// unescaped closer, which must end the input. `\\` skips the next
/// byte unconditionally, so a trailing escape fails unterminated.
fn parse_quoted_literal(src: &str, quote: char) -> DiagnosticResult<String> {
    let bytes = src.as_bytes();
    let mut i = 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote as u8 {
            if i + 1 != src.len() {
                return Err(template_diag::template_string_trailing_text(src));
            }
            return unescape_literal(&src[1..i], quote);
        }
        i += 1;
    }
    Err(template_diag::template_string_unterminated(src))
}

/// Match one `"""..."""` block from its opener to its first unescaped
/// closer triple, which must end the input. Lowers through the shared
/// block lowering, so placeholder blocks read exactly like statement
/// block strings.
fn parse_block_literal(src: &str) -> DiagnosticResult<String> {
    let bytes = src.as_bytes();
    let mut i = 3;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' && bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"') {
            if i + 3 != src.len() {
                return Err(template_diag::template_block_trailing_text(src));
            }
            return Ok(unescape_escaped_opener(
                &crate::command::lower_block_string(src),
            ));
        }
        i += 1;
    }
    Err(template_diag::template_block_unterminated(src))
}

/// Unescape a quoted literal: `\\`, the enclosing quote, and the
/// `\{{` opener escape only. Anything else keeps its backslash so
/// template text stays predictable. `\{{` folds here, in the one
/// placeholder-arg string unescaper, because arg values are
/// terminal: the braces become literal text in the value, exactly
/// like the plain-text `\{{` escape in template text.
fn unescape_literal(src: &str, quote: char) -> DiagnosticResult<String> {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('\\') => {
                chars.next();
                out.push('\\');
            }
            Some(&q) if q == quote => {
                chars.next();
                out.push(quote);
            }
            Some('{') => {
                let mut lookahead = chars.clone();
                lookahead.next();
                if lookahead.next() == Some('{') {
                    chars.next();
                    chars.next();
                    out.push_str("{{");
                } else {
                    out.push('\\');
                }
            }
            Some(_) => out.push('\\'),
            None => {
                return Err(template_diag::template_string_unterminated_escape());
            }
        }
    }
    Ok(out)
}

/// Fold `\{{` to literal `{{` in a lowered block literal, leaving
/// every other escape byte-identical: block lowering passes escapes
/// verbatim for runtime template expansion, but placeholder arg
/// values are terminal, so the opener escape folds here instead.
/// Backslash runs pair exactly like [`unescape_literal`]: a run of
/// `k` backslashes immediately before `{{` emits `k / 2` backslashes
/// plus literal `{{`, so `\\{{` keeps one backslash and `\\\{{`
/// folds to `\{{`, identical to the quoted spellings.
fn unescape_escaped_opener(src: &str) -> String {
    if !src.contains("\\{{") {
        return src.to_string();
    }
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let run_start = i;
            while i < bytes.len() && bytes[i] == b'\\' {
                i += 1;
            }
            let count = i - run_start;
            if i + 1 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' {
                for _ in 0..(count / 2) {
                    out.push('\\');
                }
                out.push_str("{{");
                i += 2;
            } else {
                out.push_str(&src[run_start..i]);
            }
            continue;
        }
        let ch = src[i..].chars().next().expect("valid utf-8 slice");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Unescape one literal template text span: the single owner for DSL
/// string-literal escapes in command-argument expansion. Braces are
/// always literal here because the shared template splitter already
/// pulled every live placeholder out. File templates
/// (`oxdock-process` streaming writer) intentionally do NOT share
/// this: they keep `\n`, `\t`, `\r`, `\"` literal and only unescape
/// delimiters (`\\`, `\{{`), so JSON, shell, and regex content in
/// files survives byte-identical.
pub fn push_unescaped_template_text(output: &mut String, text: &str) {
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.peek() {
                Some(&'\\') => {
                    output.push('\\');
                    chars.next();
                }
                Some(&'{') => {
                    // Check for \{{ (literal {{)
                    let mut lookahead = chars.clone();
                    lookahead.next(); // skip first {
                    if lookahead.next() == Some('{') {
                        output.push_str("{{");
                        chars.next(); // skip first {
                        chars.next(); // skip second {
                    } else {
                        output.push('\\');
                    }
                }
                Some(&'n') => {
                    output.push('\n');
                    chars.next();
                }
                Some(&'t') => {
                    output.push('\t');
                    chars.next();
                }
                Some(&'r') => {
                    output.push('\r');
                    chars.next();
                }
                Some(&'"') => {
                    output.push('"');
                    chars.next();
                }
                _ => {
                    output.push('\\');
                }
            },
            _ => {
                output.push(c);
            }
        }
    }
}

/// Strip one wrapping delimiter pair, built on [`scan_atoms`] instead
/// of a local quote loop: the opener at 0 must match the closer at the
/// end with no earlier top-level closer. `"""` blocks scan as single
/// text atoms, so brackets inside them never disturb the depth.
pub fn strip_wrapped_delimiters(src: &str, open: char, close: char) -> Option<&str> {
    let atoms = scan_atoms(src);
    let first = atoms.first()?;
    if first.kind != AtomKind::Open || first.start != 0 || first.text.chars().count() != 1 {
        return None;
    }
    if !first.text.starts_with(open) {
        return None;
    }
    let mut depth = 0usize;
    for atom in &atoms {
        match atom.kind {
            AtomKind::Open => depth += 1,
            AtomKind::Close => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    if atom.start + atom.text.len() != src.len() {
                        return None;
                    }
                    if !atom.text.starts_with(close) {
                        return None;
                    }
                    return Some(&src[open.len_utf8()..src.len() - close.len_utf8()]);
                }
            }
            AtomKind::Text | AtomKind::Sep(_) => {}
        }
    }
    None
}
/// One variable read inside a `{{ ... }}` key: a `$a.b` path as its
/// dotted parts, or a bare `key` as one literal lookup. Call args
/// contribute their nested `$` refs; env keys contribute nothing.
/// Bare `CONST` shapes (`ConstRef`, `KeyPath`, `Var`) still classify
/// here so phases can name them in the `$`-sigil error; only `$`
/// paths ever resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateVar {
    Path(Vec<String>),
    Bare(String),
    ConstRef { alias: String, name: String },
    KeyPath { base: String, keys: Vec<String> },
    Var(String),
}

/// One `{{ ... }}` key, classified. The single grammar behind every
/// expansion and check phase: parse-time qualification, the static
/// gate, script-engine expansion, and override-map expansion all route
/// through this, so the phases can never disagree on what shape a key
/// is. Payloads stay raw (untrimmed, unsplit): trimming, splitting,
/// lookup sources, and errors belong to the caller, whose contracts
/// differ. Input must arrive trimmed: every producer trims at its
/// boundary (`TemplateSegments` yields trimmed keys; the streaming
/// expander trims on extract).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaceholderKey<'a> {
    /// Empty key: every phase rejects it.
    Empty,
    /// `$` plus the raw rest: split through [`split_var_path`].
    /// Valid `ALIAS::NAME` shapes classify as
    /// [`PlaceholderKey::DollarQualified`]; malformed qualified tails
    /// (see [`is_malformed_dollar_qualified`]) classify as
    /// [`PlaceholderKey::Invalid`], never here.
    Dollar(&'a str),
    /// `$ALIAS::NAME` with optional `.key` tail. Single owner for
    /// the split (see [`parse_dollar_qualified`]), so no call site
    /// restates [`crate::constants::split_qualified`].
    /// Both shapes resolve: the tail traverses the CONST value
    /// exactly like `$base.key`.
    DollarQualified {
        alias: &'a str,
        name: &'a str,
        keys: Vec<String>,
    },
    /// `env:` plus the raw name.
    Env(&'a str),
    /// `script_env:` plus the raw name.
    ScriptEnv(&'a str),
    /// One `[MODULE::]FUNC(args)` body, through the shared
    /// [`parse_placeholder_call`] grammar.
    Call(PlaceholderCall<'a>),
    /// Bare `ALIAS::NAME` shape. Never resolves: phases reject it
    /// with [`bare_sigil_error`] (use `$ALIAS::NAME`).
    ConstRef { alias: &'a str, name: &'a str },
    /// Bare `NAME.key...` shape (keys validated non-empty, no
    /// spaces or commas; base is a bare identifier). Never resolves:
    /// phases reject it with [`bare_sigil_error`].
    KeyPath { base: &'a str, keys: Vec<String> },
    /// Bare identifier shape (`NAME`). Never resolves: phases reject
    /// it with [`bare_sigil_error`] (use `$NAME`).
    Var(&'a str),
    /// Malformed `$ALIAS::NAME` shape (see
    /// [`is_malformed_dollar_qualified`]). Never resolves and never
    /// masquerades as [`PlaceholderKey::Dollar`]: phases reject it
    /// with the invalid-placeholder-key diagnostic, exactly like
    /// [`TemplateArg::Invalid`] does for call args.
    Invalid(&'a str),
    /// Anything else, verbatim: script-var lookup, step-override
    /// lookup, or a hard error, per the caller's contract.
    Bare(&'a str),
}

/// Bare identifier rule shared by every CONST shape: ASCII
/// alphanumeric plus underscore, non-empty. Dots, commas, spaces,
/// dashes, and sigils never qualify, so override keys with `-` stay
/// `Bare` and CONST shapes classify identically everywhere.
pub fn is_bare_ident(src: &str) -> bool {
    !src.is_empty() && src.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// One `ALIAS::NAME` CONST reference from trimmed source. `None` means
/// not that shape: the caller keeps its own invalid-syntax error.
/// Single owner for qualified-CONST syntax; every phase routes here.
pub fn parse_qualified_const(src: &str) -> Option<(&str, &str)> {
    let (alias, rest) = crate::constants::split_qualified(src)?;
    if !is_bare_ident(alias) || !is_bare_ident(rest) {
        return None;
    }
    if rest.contains(['.', ',', ' ', '\t']) {
        return None;
    }
    Some((alias, rest))
}

/// One `BASE.key...` path from trimmed source. Base and every dot
/// segment are bare identifiers. `None` means not that shape.
/// Single owner for key-path syntax; empty segments (`A.`, `A..b`)
/// and punctuation (`A.foo-bar`, `A.@#$`) never parse here, so
/// static and runtime agree by construction.
pub fn parse_bare_key_path(src: &str) -> Option<(&str, Vec<String>)> {
    let (base, tail) = src.split_once(KEY_PATH_SEPARATOR)?;
    if !is_bare_ident(base) {
        return None;
    }
    if tail.is_empty() {
        return None;
    }
    let segs: Vec<String> = tail
        .split(KEY_PATH_SEPARATOR)
        .map(|s| s.to_string())
        .collect();
    if segs.iter().any(|s| !is_bare_ident(s)) {
        return None;
    }
    Some((base, segs))
}

/// Error text for a bare word where only `$` reads a binding:
/// command arguments, `{{ }}` keys, and placeholder call args never
/// resolve bare words. Single owner for the wording, so the static
/// gate and runtime expansion agree word for word.
pub fn bare_sigil_error(src: &str) -> String {
    format!(
        "bare `{src}` never reads a binding here; use `{}{src}`",
        crate::constants::VAR_SIGIL
    )
}

/// One `.key` segment spelling, shared with the token parser:
/// digits-only indices (`0`) or `alpha/_`-start identifiers. Single
/// owner for dot-tail validity, so `{{ }}` splits and token loops
/// agree on every segment.
pub fn is_key_segment_str(s: &str) -> bool {
    !s.is_empty()
        && (s.chars().all(|c| c.is_ascii_digit())
            || (s
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')))
}

/// One `$ALIAS::NAME[.key...]` shape from post-`$` rest. Returns the
/// alias, the name, and the dot tail (possibly empty). `None` means
/// not that shape (including malformed dot tails: trailing dots,
/// empty segments, and invalid segment characters never produce
/// entries here). Single owner for the `$`-qualified split (see
/// [`crate::constants::split_qualified`]), so no call site restates it.
pub fn parse_dollar_qualified(rest: &str) -> Option<(&str, &str, Vec<String>)> {
    let (head, tail) = match rest.split_once(KEY_PATH_SEPARATOR) {
        Some((h, t)) => (h, Some(t)),
        None => (rest, None),
    };
    let (alias, name) = crate::constants::split_qualified(head)?;
    if !is_bare_ident(alias) || !is_bare_ident(name) {
        return None;
    }
    let keys = match tail {
        Some(t) => {
            let segs: Vec<String> = t.split(KEY_PATH_SEPARATOR).map(|s| s.to_string()).collect();
            if segs.iter().any(|s| !is_key_segment_str(s)) {
                return None;
            }
            segs
        }
        None => Vec::new(),
    };
    Some((alias, name, keys))
}

/// Whether post-`$` rest names a malformed `$ALIAS::NAME` shape: any
/// string containing `::` that is not a valid qualified read (dangling
/// qualifier, empty segments, invalid characters). No valid local
/// `$` variable can ever contain `::`, so such shapes never resolve
/// and never classify as bare `$` paths: callers reject them
/// deterministically as invalid placeholder/call-arg key paths in
/// both static check and eval. Single owner for the distinction, so
/// classifiers never restate it.
pub fn is_malformed_dollar_qualified(rest: &str) -> bool {
    rest.contains(crate::constants::MODULE_SEPARATOR) && parse_dollar_qualified(rest).is_none()
}

/// Single owner for `$` shape split: qualified `$A::B[.k]` vs bare
/// `$rest`. Both placeholder and arg classifiers route here, then
/// re-route malformed qualified tails (see
/// [`is_malformed_dollar_qualified`]) to their invalid arms, so a new
/// `$` shape lands once.
pub enum DollarShape<'a> {
    Qualified {
        alias: &'a str,
        name: &'a str,
        keys: Vec<String>,
    },
    Bare(&'a str),
}

pub fn dollar_shape(rest: &str) -> DollarShape<'_> {
    if let Some((alias, name, keys)) = parse_dollar_qualified(rest) {
        DollarShape::Qualified { alias, name, keys }
    } else {
        DollarShape::Bare(rest)
    }
}

/// Classify one trimmed placeholder key. Shape only, no resolution:
/// runtimes keep their own check order (e.g. overrides-first) and
/// their own trimming, sources, and errors.
pub fn classify_placeholder_key(key: &str) -> PlaceholderKey<'_> {
    if key.is_empty() {
        return PlaceholderKey::Empty;
    }
    if let Some(rest) = key.strip_prefix(VAR_SIGIL_CHAR) {
        match dollar_shape(rest) {
            DollarShape::Qualified { alias, name, keys } => {
                return PlaceholderKey::DollarQualified { alias, name, keys };
            }
            // Malformed `$ALIAS::NAME` shapes never masquerade as bare
            // `$` paths: reject them as invalid placeholders here,
            // exactly like call args reject them as invalid args.
            DollarShape::Bare(bare) => {
                if is_malformed_dollar_qualified(bare) {
                    return PlaceholderKey::Invalid(bare);
                }
                return PlaceholderKey::Dollar(bare);
            }
        }
    }
    if let Some(rest) = key.strip_prefix("env:") {
        return PlaceholderKey::Env(rest);
    }
    if let Some(rest) = key.strip_prefix("script_env:") {
        return PlaceholderKey::ScriptEnv(rest);
    }
    if let Some(call) = parse_placeholder_call(key) {
        return PlaceholderKey::Call(call);
    }
    if let Some((alias, name)) = parse_qualified_const(key) {
        return PlaceholderKey::ConstRef { alias, name };
    }
    if let Some((base, keys)) = parse_bare_key_path(key) {
        return PlaceholderKey::KeyPath { base, keys };
    }
    if is_bare_ident(key) {
        return PlaceholderKey::Var(key);
    }
    PlaceholderKey::Bare(key)
}

/// One `$a.b` path split: on `.` with each part trimmed, exactly like
/// runtime expansion. No validity judgment: callers decide what empty
/// parts mean under their own contract.
pub fn split_var_path(rest: &str) -> Vec<String> {
    rest.split(KEY_PATH_SEPARATOR)
        .map(|part| part.trim().to_string())
        .collect()
}

/// Variable reads inside one pre-split call argument, through the
/// shared argument classifier: `$` paths plus bare `ALIAS::NAME` /
/// `NAME.key` / `NAME` shapes; strings, scalars, qualified refs,
/// and invalid shapes contribute nothing (inference owns those
/// errors). Single per-arg owner: static checking rides it per
/// pre-split arg, so one split serves var detection and callee
/// checking without re-scanning the raw call.
pub fn call_arg_vars(src: &str) -> Vec<TemplateVar> {
    let mut out = Vec::new();
    collect_call_arg_vars(src, &mut out);
    out
}

/// One `$a.b` path from its post-`$` rest. `None` means malformed:
/// the caller owns that error. Single owner for `$` path syntax.
pub fn parse_var_path(rest: &str) -> Option<Vec<String>> {
    let parts = split_var_path(rest);
    if parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    Some(parts)
}

/// Maximum nesting for map and list literals in placeholder call
/// args. Single depth budget shared by static inference and runtime
/// resolution.
pub const MAX_TEMPLATE_ARG_DEPTH: usize = 16;

/// One placeholder call argument's shape. Single owner for the
/// argument grammar: every path classifies here, then acts on the
/// result with its own types and errors.
pub enum TemplateArg<'a> {
    /// `$` variable path: raw rest after `$` (validate with
    /// [`parse_var_path`]). Never holds `ALIAS::NAME`: valid shapes
    /// classify as [`TemplateArg::DollarQualified`], malformed ones
    /// as [`TemplateArg::Invalid`].
    Dollar(&'a str),
    /// `$ALIAS::NAME` with optional `.key` tail: both resolve, the
    /// tail traversing the CONST value exactly like `$base.key`.
    /// Single owner for the split (see [`parse_dollar_qualified`]),
    /// so no call site restates [`crate::constants::split_qualified`].
    DollarQualified {
        alias: &'a str,
        name: &'a str,
        keys: Vec<String>,
    },
    /// String literal source in any spelling (parse with
    /// [`parse_string_literal`]).
    Str(&'a str),
    /// `{...}` map inner source.
    Map(&'a str),
    /// `[...]` list inner source.
    List(&'a str),
    /// Bare scalar source (`true`, `false`, numbers; see
    /// [`parse_scalar_literal`]).
    Scalar(&'a str),
    /// Bare `ALIAS::NAME` shape. Never resolves: phases reject it
    /// with [`bare_sigil_error`].
    ConstRef { alias: &'a str, name: &'a str },
    /// Bare `NAME.key...` path (validated by [`parse_bare_key_path`]).
    /// Never resolves: phases reject it with [`bare_sigil_error`].
    KeyPath { base: &'a str, keys: Vec<String> },
    /// Bare `NAME` identifier. Never resolves: phases reject it with
    /// [`bare_sigil_error`] (use `$NAME`).
    Var(&'a str),
    /// Anything else: the caller owns the invalid-syntax error.
    Invalid(&'a str),
}

/// Classify one call argument by shape. Inputs arrive trimmed from
/// [`split_placeholder_args`].
pub fn classify_template_arg(src: &str) -> TemplateArg<'_> {
    let src = src.trim();
    if let Some(rest) = src.strip_prefix(VAR_SIGIL_CHAR) {
        match dollar_shape(rest) {
            DollarShape::Qualified { alias, name, keys } => {
                return TemplateArg::DollarQualified { alias, name, keys };
            }
            // Malformed `$ALIAS::NAME.` tails never masquerade as bare
            // `$` paths: reject them as invalid args here, exactly like
            // static check and eval do.
            DollarShape::Bare(bare) => {
                if is_malformed_dollar_qualified(bare) {
                    return TemplateArg::Invalid(src);
                }
                return TemplateArg::Dollar(bare);
            }
        }
    }
    if parse_string_literal(src).is_some() {
        return TemplateArg::Str(src);
    }
    if let Some(inner) = strip_wrapped_delimiters(src, '{', '}') {
        return TemplateArg::Map(inner);
    }
    if let Some(inner) = strip_wrapped_delimiters(src, '[', ']') {
        return TemplateArg::List(inner);
    }
    if parse_scalar_literal(src).is_some() {
        return TemplateArg::Scalar(src);
    }
    if let Some((alias, name)) = parse_qualified_const(src) {
        return TemplateArg::ConstRef { alias, name };
    }
    if let Some((base, keys)) = parse_bare_key_path(src) {
        return TemplateArg::KeyPath { base, keys };
    }
    if is_bare_ident(src) {
        return TemplateArg::Var(src);
    }
    TemplateArg::Invalid(src)
}

/// One bare scalar literal's value shape. Shared by static inference
/// (tags) and runtime resolution (values), which map the same shapes
/// instead of restating the cascade.
pub enum ScalarLit {
    Bool(bool),
    Int(i64),
    Float(f64),
    Null,
}

/// Parse one bare scalar literal: `true`/`false`, `null`, then int,
/// then float. `None` means not scalar-shaped at all.
pub fn parse_scalar_literal(src: &str) -> Option<ScalarLit> {
    match src {
        "true" => Some(ScalarLit::Bool(true)),
        "false" => Some(ScalarLit::Bool(false)),
        "null" => Some(ScalarLit::Null),
        _ => src
            .parse::<i64>()
            .map(ScalarLit::Int)
            .ok()
            .or_else(|| src.parse::<f64>().map(ScalarLit::Float).ok()),
    }
}

/// Top-level single-`:` separator indices in one atom scan. A `::`
/// qualified separator never counts: an index fires only when neither
/// neighbor is a `:` at depth zero. Single owner for colon logic;
/// [`split_map_entry`] pulls the first index and rejects a second,
/// so no call site restates the depth or `::` rule.
fn single_colon_indices(atoms: &[Atom<'_>]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut depth: usize = 0;
    let mut i = 0;
    while i < atoms.len() {
        match atoms[i].kind {
            AtomKind::Open => depth += 1,
            AtomKind::Close => depth = depth.saturating_sub(1),
            AtomKind::Sep(':') if depth == 0 => {
                let prev_double = i > 0 && matches!(atoms[i - 1].kind, AtomKind::Sep(':'));
                let next_double = atoms
                    .get(i + 1)
                    .is_some_and(|a| matches!(a.kind, AtomKind::Sep(':')));
                if !prev_double && !next_double {
                    out.push(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// One `{key: value}` entry's key and value sources, split once on
/// the first top-level single `:`. A `::` qualified separator never
/// splits: `$LIB::NAME` values stay whole, so nested qualified refs
/// survive map literals in both static inference and runtime
/// resolution. `None` when the entry is not exactly one pair.
pub fn split_map_entry(entry: &str) -> Option<(String, String)> {
    let atoms = scan_atoms(entry);
    let indices = single_colon_indices(&atoms);
    if indices.len() != 1 {
        return None;
    }
    let i = indices[0];
    let key: String = atoms[..i].iter().map(|a| a.text).collect();
    let value: String = atoms[i + 1..].iter().map(|a| a.text).collect();
    let key = key.trim().to_string();
    let value = value.trim().to_string();
    if key.is_empty() || value.is_empty() {
        return None;
    }
    Some((key, value))
}

/// One map literal key: a string literal in any spelling or a bare
/// ASCII identifier. Shared by static inference and runtime
/// resolution, which report identical diagnostics.
pub fn parse_map_key(src: &str) -> DiagnosticResult<String> {
    if let Some(literal) = parse_string_literal(src) {
        return literal;
    }
    if !src.is_empty() && src.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Ok(src.to_string());
    }
    Err(template_diag::template_map_key_invalid(src))
}

/// One placeholder call argument folded through the shared grammar:
/// recursion, depth budget, entry splitting, key parsing, and
/// duplicate-key detection live here once. Leaf policies (variable
/// reads, `CONST` resolution, literal lowering, map/list combining)
/// and every error key belong to the folder, so static inference
/// (`dsl.check.*`) and runtime resolution (`dsl.eval.*` /
/// `proc.expand.*`) ride one traversal and can never disagree on
/// shape. The folder is a trait (never positional closures) so
/// source, policies, and outputs cannot transpose across the three
/// call sites.
pub trait CallArgFolder {
    /// Folded output: `StaticTy` for static inference, `Value` for
    /// runtime resolution.
    type Output;
    /// Depth budget overflowed.
    fn depth_overflow(&self) -> Diagnostic;
    /// `$` path failed to split.
    fn empty_var(&self) -> Diagnostic;
    /// Unresolvable shape (including unparseable literals).
    fn invalid(&self, src: &str) -> Diagnostic;
    /// Bare leaf (`ALIAS::NAME`, `NAME.key`, `NAME`): never resolves.
    fn bare(&self, src: &str) -> Diagnostic;
    /// Malformed `{key: value}` entry.
    fn map_entry_invalid(&self, entry: &str) -> Diagnostic;
    /// Repeated key in one map literal.
    fn map_duplicate(&self, key: &str) -> Diagnostic;
    /// `$var.path` tail: the caller owns root lookup, nested-call
    /// guards, and traversal order, so check sequencing never moves
    /// into the shared walk.
    fn dollar(&mut self, path: Vec<String>) -> Result<Self::Output, Diagnostic>;
    /// `$ALIAS::NAME` tail: the caller owns the `CONST` store (or its
    /// absence), so `src` renders the invalid fallback verbatim.
    fn dollar_qualified(
        &mut self,
        src: &str,
        alias: &str,
        name: &str,
        keys: &[String],
    ) -> Result<Self::Output, Diagnostic>;
    /// Lowered string literal.
    fn string(&mut self, value: String) -> Self::Output;
    /// Bare scalar literal.
    fn scalar(&mut self, lit: ScalarLit) -> Self::Output;
    /// Combined map literal.
    fn map(&mut self, entries: Vec<(String, Self::Output)>) -> Result<Self::Output, Diagnostic>;
    /// Combined list literal.
    fn list(&mut self, items: Vec<Self::Output>) -> Result<Self::Output, Diagnostic>;
}

/// Fold one placeholder call argument through `folder`: the single
/// grammar, depth-budget, and map/list recursion owner for static
/// inference and both runtime expansion paths.
pub fn walk_call_arg<F: CallArgFolder>(src: &str, folder: &mut F) -> Result<F::Output, Diagnostic> {
    walk_call_arg_at(src, folder, 0)
}

/// Recursive worker behind [`walk_call_arg`]: `src` is trimmed on
/// entry at every level (depth 0, map values, and list items alike),
/// so folders always see the canonical trimmed spelling and
/// diagnostic payloads never leak surrounding whitespace. `depth`
/// counts `{...}` / `[...]` nesting against the shared budget.
/// Every error key comes from the folder; string-literal and map-key
/// parse failures propagate their parser diagnostics directly
/// (identical for every caller).
fn walk_call_arg_at<F: CallArgFolder>(
    src: &str,
    folder: &mut F,
    depth: usize,
) -> Result<F::Output, Diagnostic> {
    let src = src.trim();
    if depth > MAX_TEMPLATE_ARG_DEPTH {
        return Err(folder.depth_overflow());
    }
    match classify_template_arg(src) {
        TemplateArg::Dollar(rest) => match parse_var_path(rest) {
            Some(path) => folder.dollar(path),
            None => Err(folder.empty_var()),
        },
        TemplateArg::DollarQualified { alias, name, keys } => {
            folder.dollar_qualified(src, alias, name, &keys)
        }
        TemplateArg::Str(literal_src) => match parse_string_literal(literal_src) {
            Some(Ok(value)) => Ok(folder.string(value)),
            Some(Err(err)) => Err(err),
            None => Err(folder.invalid(src)),
        },
        TemplateArg::Map(inner) => {
            if inner.trim().is_empty() {
                return folder.map(Vec::new());
            }
            let mut seen = std::collections::HashSet::new();
            let mut entries = Vec::new();
            for entry in split_top_level(inner, ',') {
                let Some((key_src, value_src)) = split_map_entry(&entry) else {
                    return Err(folder.map_entry_invalid(&entry));
                };
                let key = parse_map_key(&key_src)?;
                if !seen.insert(key.clone()) {
                    return Err(folder.map_duplicate(&key));
                }
                let value = walk_call_arg_at(&value_src, folder, depth + 1)?;
                entries.push((key, value));
            }
            folder.map(entries)
        }
        TemplateArg::List(inner) => {
            if inner.trim().is_empty() {
                return folder.list(Vec::new());
            }
            let mut items = Vec::new();
            for item in split_top_level(inner, ',') {
                items.push(walk_call_arg_at(&item, folder, depth + 1)?);
            }
            folder.list(items)
        }
        TemplateArg::Scalar(scalar_src) => match parse_scalar_literal(scalar_src) {
            Some(lit) => Ok(folder.scalar(lit)),
            None => Err(folder.invalid(src)),
        },
        TemplateArg::ConstRef { .. } | TemplateArg::KeyPath { .. } | TemplateArg::Var(_) => {
            Err(folder.bare(src))
        }
        TemplateArg::Invalid(_) => Err(folder.invalid(src)),
    }
}

fn parse_dollar_path(rest: &str) -> Option<TemplateVar> {
    parse_var_path(rest).map(TemplateVar::Path)
}

/// Nested `$` refs inside one call arg, through the shared argument
/// classifier: strings, scalars, and invalid shapes hold none; maps
/// and lists recurse into their entries; malformed entries are
/// runtime-owned invalid syntax and contribute nothing here.
fn collect_call_arg_vars(src: &str, out: &mut Vec<TemplateVar>) {
    match classify_template_arg(src) {
        TemplateArg::Dollar(rest) => {
            out.extend(parse_dollar_path(rest));
        }
        TemplateArg::Map(inner) => {
            if inner.trim().is_empty() {
                return;
            }
            for entry in split_top_level(inner, ',') {
                if let Some((_, value)) = split_map_entry(&entry) {
                    collect_call_arg_vars(&value, out);
                }
            }
        }
        TemplateArg::List(inner) => {
            if inner.trim().is_empty() {
                return;
            }
            for item in split_top_level(inner, ',') {
                collect_call_arg_vars(&item, out);
            }
        }
        TemplateArg::ConstRef { alias, name } => {
            out.push(TemplateVar::ConstRef {
                alias: alias.to_string(),
                name: name.to_string(),
            });
        }
        TemplateArg::KeyPath { base, keys } => {
            out.push(TemplateVar::KeyPath {
                base: base.to_string(),
                keys,
            });
        }
        TemplateArg::Var(name) => {
            out.push(TemplateVar::Var(name.to_string()));
        }
        TemplateArg::DollarQualified { .. } => {}
        TemplateArg::Str(_) | TemplateArg::Scalar(_) | TemplateArg::Invalid(_) => {}
    }
}
/// How one fed byte classified against the placeholder closer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceholderCloseFeed {
    /// Ordinary placeholder content: buffer the byte.
    Content,
    /// First byte of a possible closer outside every string: hold
    /// it (do not buffer yet) until the next byte decides.
    CloseFirst,
    /// This byte completes the closer outside every string: the
    /// held first byte and this byte are the delimiter, not content.
    CloseComplete,
    /// The held first byte turned out to be content, and this byte
    /// is content too: buffer the held closer byte, then this byte.
    HeldCloseThenContent,
    /// The held first byte turned out to be content, and this byte
    /// starts a new possible closer: buffer the held closer byte,
    /// then hold this byte.
    HeldCloseThenCloseFirst,
}

/// Quote state of a [`PlaceholderCloseScan`]: outside every string,
/// inside a single-line string, or inside a `"""` block. Quote
/// rules mirror [`scan_atoms`] exactly: a backslash escapes the
/// next byte inside a string, `"` opens a block only when two more
/// quotes follow, and an unescaped `"""` closes a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseScanState {
    Outside,
    /// Saw one `"` outside a string: single-line or block opener.
    DoubleQuotePending,
    /// Saw two `"` outside a string: a third opens a block, any
    /// other byte means the pair was an empty single-line string.
    DoubleQuotePending2,
    /// Inside a single-line string delimited by the quote byte.
    InSingle(u8),
    /// Inside a single-line string, previous byte was a backslash.
    InSingleEscaped(u8),
    /// Inside a `"""` block: escape flag plus consecutive closing
    /// quote count (0, 1, or 2 pending quotes).
    InTriple {
        escaped: bool,
        quotes: u8,
    },
}

/// Single owner for where a placeholder ends: the incremental
/// close-delimiter scan behind [`TemplateSegments`] and the
/// streaming file expander, so whole-string and chunked expansion
/// agree on every `}}` byte-for-byte, including splits across
/// chunk boundaries (quote opens, escapes, triple closers, and the
/// closer pair itself all persist in this state).
#[derive(Debug, Clone)]
pub struct PlaceholderCloseScan {
    close: [u8; 2],
    state: CloseScanState,
    pending_close: bool,
}

impl PlaceholderCloseScan {
    /// Start a scan for the two-byte `close` delimiter.
    pub fn new(close: [u8; 2]) -> Self {
        Self {
            close,
            state: CloseScanState::Outside,
            pending_close: false,
        }
    }

    /// Feed one placeholder-body byte; see [`PlaceholderCloseFeed`]
    /// for how the caller buffers it.
    pub fn feed(&mut self, byte: u8) -> PlaceholderCloseFeed {
        if self.pending_close {
            self.pending_close = false;
            if byte == self.close[1] {
                return PlaceholderCloseFeed::CloseComplete;
            }
            return match self.feed_outside(byte) {
                PlaceholderCloseFeed::CloseFirst => PlaceholderCloseFeed::HeldCloseThenCloseFirst,
                _ => PlaceholderCloseFeed::HeldCloseThenContent,
            };
        }
        match self.state {
            CloseScanState::Outside => self.feed_outside(byte),
            CloseScanState::DoubleQuotePending => {
                if byte == b'"' {
                    self.state = CloseScanState::DoubleQuotePending2;
                } else {
                    self.state = CloseScanState::InSingle(b'"');
                    return self.feed_single(byte, b'"');
                }
                PlaceholderCloseFeed::Content
            }
            CloseScanState::DoubleQuotePending2 => {
                if byte == b'"' {
                    self.state = CloseScanState::InTriple {
                        escaped: false,
                        quotes: 0,
                    };
                    PlaceholderCloseFeed::Content
                } else {
                    // The pair closed an empty single-line string;
                    // this byte is outside it again.
                    self.state = CloseScanState::Outside;
                    self.feed_outside(byte)
                }
            }
            CloseScanState::InSingle(quote) => self.feed_single(byte, quote),
            CloseScanState::InSingleEscaped(quote) => {
                self.state = CloseScanState::InSingle(quote);
                PlaceholderCloseFeed::Content
            }
            CloseScanState::InTriple { escaped, quotes } => {
                if escaped {
                    self.state = CloseScanState::InTriple {
                        escaped: false,
                        quotes: 0,
                    };
                } else if byte == b'\\' {
                    self.state = CloseScanState::InTriple {
                        escaped: true,
                        quotes: 0,
                    };
                } else if byte == b'"' {
                    let quotes = quotes + 1;
                    self.state = if quotes == 3 {
                        CloseScanState::Outside
                    } else {
                        CloseScanState::InTriple {
                            escaped: false,
                            quotes,
                        }
                    };
                } else {
                    self.state = CloseScanState::InTriple {
                        escaped: false,
                        quotes: 0,
                    };
                }
                PlaceholderCloseFeed::Content
            }
        }
    }

    /// Whether a held first closer byte is waiting for its second.
    pub fn has_held_close(&self) -> bool {
        self.pending_close
    }

    fn feed_outside(&mut self, byte: u8) -> PlaceholderCloseFeed {
        if byte == self.close[0] {
            self.pending_close = true;
            PlaceholderCloseFeed::CloseFirst
        } else if byte == b'"' {
            self.state = CloseScanState::DoubleQuotePending;
            PlaceholderCloseFeed::Content
        } else if byte == b'\'' {
            self.state = CloseScanState::InSingle(b'\'');
            PlaceholderCloseFeed::Content
        } else {
            PlaceholderCloseFeed::Content
        }
    }

    fn feed_single(&mut self, byte: u8, quote: u8) -> PlaceholderCloseFeed {
        if byte == b'\\' {
            self.state = CloseScanState::InSingleEscaped(quote);
        } else if byte == quote {
            self.state = CloseScanState::Outside;
        }
        PlaceholderCloseFeed::Content
    }
}

/// Allocation-free segment iterator over template text. See the module
/// docs for the exact rules; the unit tests below pin every escape
/// and boundary shape.
#[derive(Debug, Clone)]
pub struct TemplateSegments<'a> {
    text: &'a str,
    pos: usize,
    pending: Option<(usize, &'a str, &'a str)>,
}

impl<'a> TemplateSegments<'a> {
    /// Scan `text` front to back.
    pub fn new(text: &'a str) -> Self {
        Self {
            text,
            pos: 0,
            pending: None,
        }
    }
}

impl<'a> Iterator for TemplateSegments<'a> {
    type Item = TemplateSegment<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some((end, key, raw)) = self.pending.take() {
            self.pos = end;
            return Some(TemplateSegment::Placeholder { key, raw });
        }
        // Copy out: every slice below then ties to `'a`, never to the
        // `&mut self` borrow, so staging `pending` never conflicts.
        let text: &'a str = self.text;
        let bytes = text.as_bytes();
        let len = bytes.len();
        if self.pos >= len {
            return None;
        }
        let start = self.pos;
        let mut i = start;
        while i < len {
            if bytes[i] == b'\\' {
                // `\\` consumes both (the opener after it stays live);
                // `\{{` consumes all three as literal text; anything
                // else consumes only the backslash and reprocesses.
                if i + 2 < len && bytes[i + 1] == b'{' && bytes[i + 2] == b'{' {
                    i += 3;
                } else if i + 1 < len && bytes[i + 1] == b'\\' {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if bytes[i] == b'{' && i + 1 < len && bytes[i + 1] == b'{' {
                // The shared close scan owns the end: `}}` inside a
                // string arg never closes, so the closer is the byte
                // before the completing feed plus that byte.
                let mut scan = PlaceholderCloseScan::new(*b"}}");
                let mut j = i + 2;
                let mut close_at = None;
                while j < len {
                    if scan.feed(bytes[j]) == PlaceholderCloseFeed::CloseComplete {
                        close_at = Some(j - 1);
                        break;
                    }
                    j += 1;
                }
                let Some(j) = close_at else {
                    break;
                };
                let key = text[i + 2..j].trim();
                let raw = &text[i..j + 2];
                if i > start {
                    self.pending = Some((j + 2, key, raw));
                    return Some(TemplateSegment::Text(&text[start..i]));
                }
                self.pos = j + 2;
                return Some(TemplateSegment::Placeholder { key, raw });
            }
            i += 1;
        }
        self.pos = len;
        Some(TemplateSegment::Text(&text[start..]))
    }
}

#[cfg(test)]
mod tests {
    use super::{TemplateSegment, TemplateSegments};

    fn segments(text: &str) -> Vec<TemplateSegment<'_>> {
        TemplateSegments::new(text).collect()
    }

    #[test]
    fn plain_text_is_one_segment() {
        assert_eq!(segments("hello"), vec![TemplateSegment::Text("hello")],);
    }

    #[test]
    fn placeholder_splits_around_text() {
        assert_eq!(
            segments("a{{ $x }}b"),
            vec![
                TemplateSegment::Text("a"),
                TemplateSegment::Placeholder {
                    key: "$x",
                    raw: "{{ $x }}"
                },
                TemplateSegment::Text("b"),
            ],
        );
    }

    #[test]
    fn keys_trim() {
        assert_eq!(
            segments("{{  env:A  }}"),
            vec![TemplateSegment::Placeholder {
                key: "env:A",
                raw: "{{  env:A  }}"
            }],
        );
    }

    #[test]
    fn escaped_opener_stays_text() {
        assert_eq!(
            segments("\\{{ env:A }}"),
            vec![TemplateSegment::Text("\\{{ env:A }}")],
        );
    }

    #[test]
    fn escaped_backslash_keeps_opener_live() {
        assert_eq!(
            segments("\\\\{{ env:A }}"),
            vec![
                TemplateSegment::Text("\\\\"),
                TemplateSegment::Placeholder {
                    key: "env:A",
                    raw: "{{ env:A }}"
                },
            ],
        );
    }

    #[test]
    fn escaped_opener_before_braces_stays_text() {
        // `\{{{x}}`: the `\{{` consumes as literal, exactly like the
        // historical expansion loop; no placeholder opens inside it.
        assert_eq!(
            segments("\\{{{x}}"),
            vec![TemplateSegment::Text("\\{{{x}}")],
        );
    }

    #[test]
    fn close_inside_string_args_does_not_end_placeholder() {
        // `}}` inside any string spelling is arg text, never the
        // placeholder closer: GitHub expressions such as
        // `${{ inputs.x }}` ride inside banner bodies verbatim.
        assert_eq!(
            segments("{{ FOO(\"a}}b\") }}"),
            vec![TemplateSegment::Placeholder {
                key: "FOO(\"a}}b\")",
                raw: "{{ FOO(\"a}}b\") }}"
            }],
        );
        assert_eq!(
            segments("{{ FOO('a}}b') }}"),
            vec![TemplateSegment::Placeholder {
                key: "FOO('a}}b')",
                raw: "{{ FOO('a}}b') }}"
            }],
        );
        assert_eq!(
            segments("{{ FOO(\"\"\"a}}b\"\"\") }}"),
            vec![TemplateSegment::Placeholder {
                key: "FOO(\"\"\"a}}b\"\"\")",
                raw: "{{ FOO(\"\"\"a}}b\"\"\") }}"
            }],
        );
        // An escaped quote keeps the string open, so the `}}` after
        // it stays arg text; the real closer follows the string.
        assert_eq!(
            segments(r#"{{ FOO("a\"}}b") }}"#),
            vec![TemplateSegment::Placeholder {
                key: r#"FOO("a\"}}b")"#,
                raw: r#"{{ FOO("a\"}}b") }}"#
            }],
        );
        // An unterminated string has no matching closer outside it:
        // the tail stays literal text, exactly like an unclosed opener.
        assert_eq!(
            segments("{{ FOO(\"abc }}tail"),
            vec![TemplateSegment::Text("{{ FOO(\"abc }}tail")],
        );
    }

    #[test]
    fn unclosed_opener_stays_text() {
        assert_eq!(
            segments("hi {{ unclosed"),
            vec![TemplateSegment::Text("hi {{ unclosed")],
        );
    }

    #[test]
    fn empty_and_blank_keys_are_placeholders() {
        assert_eq!(
            segments("{{}}"),
            vec![TemplateSegment::Placeholder {
                key: "",
                raw: "{{}}"
            }],
        );
        assert_eq!(
            segments("{{ }}"),
            vec![TemplateSegment::Placeholder {
                key: "",
                raw: "{{ }}"
            }],
        );
    }

    #[test]
    fn adjacent_placeholders_emit_no_empty_text() {
        assert_eq!(
            segments("{{a}}{{b}}"),
            vec![
                TemplateSegment::Placeholder {
                    key: "a",
                    raw: "{{a}}"
                },
                TemplateSegment::Placeholder {
                    key: "b",
                    raw: "{{b}}"
                },
            ],
        );
    }

    #[test]
    fn call_shapes_parse_once() {
        use super::{parse_placeholder_call, split_placeholder_args};
        // Bare head: module-less, name span covers the head.
        let call = parse_placeholder_call("LEN($x)").expect("bare parses");
        assert_eq!(call.module, None);
        assert_eq!(call.name, "LEN");
        assert_eq!(&"LEN($x)"[call.name_span.clone()], "LEN");
        assert_eq!(call.args_raw, "$x");
        // Qualified head with gap before parens.
        let call = parse_placeholder_call("STD::LEN ($x)").expect("qualified parses");
        assert_eq!(call.module, Some("STD"));
        assert_eq!(call.name, "LEN");
        assert_eq!(call.args_raw, "$x");
        // Quoted parens never affect depth, both styles.
        assert!(parse_placeholder_call("LEN(\"a(b\")").is_some());
        assert!(parse_placeholder_call("LEN('a(b')").is_some());
        assert!(parse_placeholder_call("STD::LEN('a(b')").is_some());
        // Compounds and trailing garbage are not single calls.
        assert!(parse_placeholder_call("LEN($a) + LEN($b)").is_none());
        assert!(parse_placeholder_call("LEN($x))").is_none());
        // Lowercase bare heads keep non-call handling.
        assert!(parse_placeholder_call("foo($x)").is_none());
        // Empty and missing parens miss.
        assert!(parse_placeholder_call("$x").is_none());
        assert!(parse_placeholder_call("").is_none());
        // Args split shields commas in both quote styles.
        assert_eq!(
            split_placeholder_args("$a, \"b,c\", 'd,e'"),
            vec!["$a".to_string(), "\"b,c\"".to_string(), "'d,e'".to_string()],
        );
    }

    #[test]
    fn call_arg_vars_cover_args_and_bad_paths() {
        use super::parse_var_path;
        use super::{PlaceholderKey, TemplateVar, call_arg_vars, classify_placeholder_key};
        // `$` paths parse through the single path owner both
        // production readers ride (static `Dollar` arm, binder
        // lowering): valid shapes split, malformed shapes (empty
        // segments) fail closed with `None`.
        assert_eq!(parse_var_path("x"), Some(vec!["x".to_string()]));
        assert_eq!(
            parse_var_path("a.b.c"),
            Some(vec!["a".to_string(), "b".to_string(), "c".to_string()])
        );
        assert_eq!(parse_var_path(""), None);
        assert_eq!(parse_var_path("a."), None);
        assert_eq!(parse_var_path(".a"), None);
        // Bare identifiers classify as `Var` (never resolve without
        // `$`): the arm `lower_placeholder` rides for `BareSigil`
        // rejection.
        assert!(matches!(
            classify_placeholder_key("key"),
            PlaceholderKey::Var("key")
        ));
        // The per-arg owner serves every nested shape: single `$`,
        // multi-segment `$`, maps, bare words; strings, qualified
        // refs, and invalid shapes contribute nothing.
        assert_eq!(
            call_arg_vars("$a"),
            vec![TemplateVar::Path(vec!["a".to_string()])],
        );
        assert_eq!(
            call_arg_vars("$a.b.c"),
            vec![TemplateVar::Path(vec![
                "a".to_string(),
                "b".to_string(),
                "c".to_string()
            ])],
        );
        assert_eq!(
            call_arg_vars("{k: [$b, \"ignored\"]}"),
            vec![TemplateVar::Path(vec!["b".to_string()])],
        );
        assert_eq!(
            call_arg_vars("bare"),
            vec![TemplateVar::Var("bare".to_string())],
        );
        assert!(call_arg_vars("\"ignored\"").is_empty());
        assert!(call_arg_vars("$A::B.c").is_empty());
    }

    #[test]
    fn qualified_dot_tails_validate_every_segment() {
        use super::{
            PlaceholderKey, TemplateArg, classify_placeholder_key, classify_template_arg,
            is_malformed_dollar_qualified, parse_dollar_qualified,
        };
        // Valid shapes split with intact keys, including chained numerics.
        assert_eq!(
            parse_dollar_qualified("LIB::M"),
            Some(("LIB", "M", Vec::new()))
        );
        assert_eq!(
            parse_dollar_qualified("LIB::M.a"),
            Some(("LIB", "M", vec!["a".to_string()]))
        );
        assert_eq!(
            parse_dollar_qualified("LIB::M.a.0.1"),
            Some((
                "LIB",
                "M",
                vec!["a".to_string(), "0".to_string(), "1".to_string()]
            ))
        );
        // Malformed tails never produce entries.
        assert_eq!(parse_dollar_qualified("LIB::M."), None);
        assert_eq!(parse_dollar_qualified("LIB::M..c"), None);
        assert_eq!(parse_dollar_qualified("LIB::M.nested."), None);
        assert_eq!(parse_dollar_qualified("LIB::M.bad-seg"), None);
        assert_eq!(parse_dollar_qualified("LIB::M.a b"), None);
        assert_eq!(parse_dollar_qualified("LIB::"), None);
        assert_eq!(parse_dollar_qualified("::M"), None);
        // The malformed distinction fires on any `::` string that is
        // not a valid qualified read, with zero gaps.
        for rest in [
            "LIB::M.",
            "LIB::M..c",
            "LIB::M.nested.",
            "LIB::M.bad-seg",
            "LIB::",
            "::M",
            "LIB:::M",
        ] {
            assert!(is_malformed_dollar_qualified(rest), "{rest}");
        }
        for rest in ["LIB::M", "LIB::M.a.0", "foo.bar", "M", "LIB::M.a_b2"] {
            assert!(!is_malformed_dollar_qualified(rest), "{rest}");
        }
        // Leading-digit names parse as shapes (both token and template
        // sides agree) and fail closed at resolve time, never as
        // malformed tails.
        assert!(!is_malformed_dollar_qualified("LIB::0bad.a"));
        assert!(matches!(
            classify_template_arg("$LIB::0bad.a"),
            TemplateArg::DollarQualified { .. }
        ));
        assert!(matches!(
            classify_template_arg("$LIB::M."),
            TemplateArg::Invalid(_)
        ));
        assert!(matches!(
            classify_template_arg("$LIB::M.bad-seg"),
            TemplateArg::Invalid(_)
        ));
        assert!(matches!(
            classify_template_arg("$LIB::M.a"),
            TemplateArg::DollarQualified { .. }
        ));
        // Placeholders reject malformed tails as invalid too, never as
        // bare `$` paths.
        assert!(matches!(
            classify_placeholder_key("$LIB::M."),
            PlaceholderKey::Invalid(_)
        ));
        assert!(matches!(
            classify_placeholder_key("$LIB::M.bad-seg"),
            PlaceholderKey::Invalid(_)
        ));
        assert!(matches!(
            classify_placeholder_key("$LIB::"),
            PlaceholderKey::Invalid(_)
        ));
        assert!(matches!(
            classify_placeholder_key("$LIB::M.a"),
            PlaceholderKey::DollarQualified { .. }
        ));
    }

    #[test]
    fn map_entries_keep_qualified_separators_whole() {
        use super::split_map_entry;
        // `::` never splits: qualified values stay whole in both
        // static inference and runtime resolution.
        assert_eq!(
            split_map_entry("k: $LIB::ITEMS.0"),
            Some(("k".to_string(), "$LIB::ITEMS.0".to_string()))
        );
        assert_eq!(
            split_map_entry("k: $LIB::M.a.0"),
            Some(("k".to_string(), "$LIB::M.a.0".to_string()))
        );
        // Quoted keys and nested literals keep their separators too.
        assert_eq!(
            split_map_entry("\"k\": {inner: $LIB::X}"),
            Some(("\"k\"".to_string(), "{inner: $LIB::X}".to_string()))
        );
        // Genuine multi-pair entries still fail: exactly one pair.
        assert_eq!(split_map_entry("k: a: b"), None);
        assert_eq!(split_map_entry("k:"), None);
        assert_eq!(split_map_entry(": v"), None);
        assert_eq!(split_map_entry("k"), None);
    }

    #[test]
    fn triple_quoted_blocks_split_and_parse_whole() {
        use super::{parse_placeholder_call, split_placeholder_args};
        // Commas, parens, and brackets inside `"""` never split depth.
        assert_eq!(
            split_placeholder_args("\"\"\"a, b (c) [d]\"\"\", $x"),
            vec!["\"\"\"a, b (c) [d]\"\"\"".to_string(), "$x".to_string()],
        );
        // A block arg spanning lines survives as one arg.
        assert_eq!(
            split_placeholder_args("\"\"\"line one\nline two\"\"\""),
            vec!["\"\"\"line one\nline two\"\"\"".to_string()],
        );
        // Parens inside blocks never affect the call paren match.
        let call = parse_placeholder_call("M::F(\"\"\"a(b\"\"\", $x)").expect("block parens parse");
        assert_eq!(call.name, "F");
        assert_eq!(call.args_raw, "\"\"\"a(b\"\"\", $x");
    }

    #[test]
    fn string_literal_spellings_agree() {
        use super::parse_string_literal;
        let plain = parse_string_literal("\"Release installs\"")
            .expect("quoted")
            .expect("ok");
        let single = parse_string_literal("'Release installs'")
            .expect("single")
            .expect("ok");
        let block = parse_string_literal("\"\"\"Release installs\"\"\"")
            .expect("block")
            .expect("ok");
        assert_eq!(plain, "Release installs");
        assert_eq!(single, plain);
        assert_eq!(block, plain);
    }

    #[test]
    fn string_literal_escaped_opener_unescapes_to_literal_braces() {
        use super::parse_string_literal;
        // `\{{` inside a placeholder string arg is the plain-text
        // escape spelling: the value carries literal `{{`, so a
        // GitHub expression written `$\{{ inputs.x }}` renders as
        // `${{ inputs.x }}`. Plain `{{` in the arg stays verbatim,
        // and an escaped backslash before braces keeps one backslash.
        for src in ["\"a\\{{b\"", "'a\\{{b'", "\"\"\"a\\{{b\"\"\""] {
            assert_eq!(
                parse_string_literal(src).expect("literal").expect("ok"),
                "a{{b",
                "spelling {src} must unescape the opener"
            );
        }
        assert_eq!(
            parse_string_literal("\"a{{b}}c\"")
                .expect("literal")
                .expect("ok"),
            "a{{b}}c"
        );
        assert_eq!(
            parse_string_literal("\"a\\\\{{b\"")
                .expect("literal")
                .expect("ok"),
            "a\\{{b"
        );
        assert_eq!(
            parse_string_literal("\"\"\"a\\\\{{b\"\"\"")
                .expect("literal")
                .expect("ok"),
            "a\\{{b"
        );
        // Backslash runs pair identically in every spelling: `k`
        // backslashes before `{{` keep `k / 2`, so the block form
        // cannot diverge from the quoted forms on longer runs.
        for src in ["\"a\\\\\\{{b\"", "'a\\\\\\{{b'", "\"\"\"a\\\\\\{{b\"\"\""] {
            assert_eq!(
                parse_string_literal(src).expect("literal").expect("ok"),
                "a\\{{b",
                "3-backslash spelling {src}"
            );
        }
        for src in [
            "\"a\\\\\\\\{{b\"",
            "'a\\\\\\\\{{b'",
            "\"\"\"a\\\\\\\\{{b\"\"\"",
        ] {
            assert_eq!(
                parse_string_literal(src).expect("literal").expect("ok"),
                "a\\\\{{b",
                "4-backslash spelling {src}"
            );
        }
        // Runs not before `{{` stay byte-identical in block form.
        assert_eq!(
            parse_string_literal("\"\"\"a\\\\b\\{{c\"\"\"")
                .expect("literal")
                .expect("ok"),
            "a\\\\b{{c"
        );
    }

    #[test]
    fn banner_call_arg_agrees_across_segment_and_lowering() {
        // One chain, one answer: segmentation finds the whole call,
        // the call grammar splits its args, and string lowering
        // folds the escaped opener. Static reads and both runtime
        // expansions share this chain, so they cannot disagree.
        use super::{
            TemplateSegment, parse_placeholder_call, parse_string_literal, split_placeholder_args,
        };
        let text =
            "{{ COMMENT::BANNER(\"T\", \"\"\"Only (`if: $\\{{ inputs.x }}`) runs.\"\"\", \"#\") }}";
        let segs = segments(text);
        assert_eq!(segs.len(), 1, "one placeholder: {segs:?}");
        let TemplateSegment::Placeholder { key, .. } = segs[0] else {
            panic!("expected placeholder, got {:?}", segs[0]);
        };
        let call = parse_placeholder_call(key).expect("call parses");
        assert_eq!(call.module, Some("COMMENT"));
        assert_eq!(call.name, "BANNER");
        let args = split_placeholder_args(call.args_raw);
        assert_eq!(args.len(), 3, "args: {args:?}");
        assert_eq!(
            parse_string_literal(&args[1])
                .expect("literal")
                .expect("ok"),
            "Only (`if: ${{ inputs.x }}`) runs."
        );
    }

    #[test]
    fn string_literal_rejects_merged_and_unterminated() {
        use super::parse_string_literal;
        // Adjacent literals and infix expressions scan as several atoms:
        // not one literal, so the caller rejects them.
        assert!(parse_string_literal("\"a\" \"b\"").is_none());
        assert!(parse_string_literal("\"a\" + \"b\"").is_none());
        assert!(parse_string_literal("\"\"\"a\"\"\" \"\"\"b\"\"\"").is_none());
        // Trailing escapes and missing closers fail closed.
        assert!(parse_string_literal("\"foo\\\"").expect("quoted").is_err());
        assert!(parse_string_literal("'foo\\'").expect("single").is_err());
        assert!(
            parse_string_literal("\"\"\"foo\\")
                .expect("block escape")
                .is_err()
        );
        assert!(
            parse_string_literal("\"\"\"foo\"\"")
                .expect("block short")
                .is_err()
        );
        assert!(parse_string_literal("\"foo").expect("open").is_err());
        assert!(
            parse_string_literal("\"\"\"foo")
                .expect("open block")
                .is_err()
        );
    }

    #[test]
    fn wrapped_delimiters_see_through_block_strings() {
        use super::strip_wrapped_delimiters;
        assert_eq!(
            strip_wrapped_delimiters("[\"\"\"a]b\"\"\"]", '[', ']'),
            Some("\"\"\"a]b\"\"\"")
        );
        assert_eq!(
            strip_wrapped_delimiters("{k: \"\"\"a}b\"\"\"}", '{', '}'),
            Some("k: \"\"\"a}b\"\"\"")
        );
        assert_eq!(strip_wrapped_delimiters("[a, b]", '[', ']'), Some("a, b"));
        assert!(strip_wrapped_delimiters("[a], [b]", '[', ']').is_none());
        assert!(strip_wrapped_delimiters("[a", '[', ']').is_none());
    }

    #[test]
    fn unescape_template_text_covers_dsl_escapes() {
        use super::push_unescaped_template_text;
        // DSL string-literal contract: control escapes fold, `\\`
        // collapses, `\{{` stays a literal opener, and unknown
        // escapes keep the backslash.
        fn unescaped(text: &str) -> String {
            let mut out = String::new();
            push_unescaped_template_text(&mut out, text);
            out
        }
        assert_eq!(unescaped("a\\nTab\\there\\rQ\\\""), "a\nTab\there\rQ\"");
        assert_eq!(unescaped("\\\\"), "\\");
        assert_eq!(unescaped("\\{{"), "{{");
        assert_eq!(unescaped("\\{ once }"), "\\{ once }");
        assert_eq!(unescaped("a\\b"), "a\\b");
        assert_eq!(unescaped("end\\"), "end\\");
        let mut out = String::from("pre:");
        push_unescaped_template_text(&mut out, "x\\n");
        assert_eq!(out, "pre:x\n");
    }

    #[test]
    fn walk_call_arg_delegates_nested_failures_to_folder() {
        // Single recursion/duplicate owner: nested `{...}` values
        // recurse through the walker (not the folder), while the
        // duplicate key and depth errors come from the folder, so
        // every caller keeps its own keys over one traversal.
        use super::{CallArgFolder, ScalarLit, walk_call_arg};
        use oxdock_diagnostics::Diagnostic;
        struct Stub {
            log: Vec<String>,
        }
        impl CallArgFolder for Stub {
            type Output = String;
            fn depth_overflow(&self) -> Diagnostic {
                Diagnostic::new(
                    "stub.depth",
                    "depth".to_string(),
                    Diagnostic::make_fields(&[]),
                )
            }
            fn empty_var(&self) -> Diagnostic {
                Diagnostic::new(
                    "stub.empty",
                    "empty".to_string(),
                    Diagnostic::make_fields(&[]),
                )
            }
            fn invalid(&self, src: &str) -> Diagnostic {
                Diagnostic::new(
                    "stub.invalid",
                    format!("invalid {src}"),
                    Diagnostic::make_fields(&[]),
                )
            }
            fn bare(&self, src: &str) -> Diagnostic {
                Diagnostic::new(
                    "stub.bare",
                    format!("bare {src}"),
                    Diagnostic::make_fields(&[]),
                )
            }
            fn map_entry_invalid(&self, entry: &str) -> Diagnostic {
                Diagnostic::new(
                    "stub.entry",
                    format!("entry {entry}"),
                    Diagnostic::make_fields(&[]),
                )
            }
            fn map_duplicate(&self, key: &str) -> Diagnostic {
                Diagnostic::new(
                    "stub.dup",
                    format!("dup {key}"),
                    Diagnostic::make_fields(&[]),
                )
            }
            fn dollar(&mut self, path: Vec<String>) -> Result<String, Diagnostic> {
                self.log.push(format!("dollar:{}", path.join(".")));
                Ok(path.join("."))
            }
            fn dollar_qualified(
                &mut self,
                src: &str,
                alias: &str,
                name: &str,
                keys: &[String],
            ) -> Result<String, Diagnostic> {
                let _ = (src, alias, name, keys);
                Ok("qualified".to_string())
            }
            fn string(&mut self, value: String) -> String {
                value
            }
            fn scalar(&mut self, lit: ScalarLit) -> String {
                match lit {
                    ScalarLit::Bool(value) => value.to_string(),
                    ScalarLit::Int(value) => value.to_string(),
                    ScalarLit::Float(value) => value.to_string(),
                    ScalarLit::Null => "null".to_string(),
                }
            }
            fn map(&mut self, entries: Vec<(String, String)>) -> Result<String, Diagnostic> {
                Ok(entries
                    .into_iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(","))
            }
            fn list(&mut self, items: Vec<String>) -> Result<String, Diagnostic> {
                Ok(items.join(","))
            }
        }
        let mut folder = Stub { log: Vec::new() };
        let err =
            walk_call_arg("{k: {a: 1, a: 2}}", &mut folder).expect_err("nested dup must fail");
        assert_eq!(err.key(), "stub.dup");
        // Values recurse through the walker: a nested `$` leaf reaches
        // the folder with its full path.
        let mut folder = Stub { log: Vec::new() };
        let out = walk_call_arg("{k: $a.b}", &mut folder).expect("nested dollar must fold");
        assert_eq!(out, "k=a.b");
        assert_eq!(folder.log, vec!["dollar:a.b".to_string()]);
        // Trimming holds at every level: padded top-level and nested
        // invalid leaves report the canonical spelling, never the
        // surrounding whitespace.
        let mut folder = Stub { log: Vec::new() };
        let err = walk_call_arg("  @bad  ", &mut folder).expect_err("padded invalid must fail");
        assert_eq!(err.key(), "stub.invalid");
        assert_eq!(err.message(), "invalid @bad");
        let mut folder = Stub { log: Vec::new() };
        let err = walk_call_arg("[1,   @bad  ]", &mut folder).expect_err("padded nested must fail");
        assert_eq!(err.key(), "stub.invalid");
        assert_eq!(err.message(), "invalid @bad");
    }
}
