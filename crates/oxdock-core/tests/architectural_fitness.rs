//! Architectural fitness test for issue #373.
//!
//! Locks the bound-program geometry with a source scan over
//! `crates/oxdock-core/src/exec/`: the four normative audits from the
//! issue plus the `StepCtx` raw-slice confinement. Type boundaries
//! (private `ScopeMarkers`, narrowed `pub(crate)` visibility) make the
//! wrong path unrepresentable; this test fails loudly on whatever the
//! type system cannot express. Every assertion names the invariant it
//! encodes, per the issue's Approach section.
//!
//! The scanner reads its own workspace source tree, so filesystem
//! tests carry a Miri ignore with the isolation reason. Traversal uses
//! only `oxdock-fs` abstractions (`GuardedPath`, `PathResolver`): raw
//! `std::fs` calls and `DirEntry::path()` (which materializes the
//! denied `std::path::PathBuf`) are forbidden in this crate.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use oxdock_fs::EntryKind;
use oxdock_fs::GuardedPath;
use oxdock_fs::PathResolver;

// ---------------------------------------------------------------------------
// Lexer: comment- and string-aware Rust tokenizer.
// ---------------------------------------------------------------------------

/// Token kinds the audits match on. Identifiers carry their source
/// spelling with raw-identifier prefixes stripped (`r#parse_spelling`
/// matches as `parse_spelling`), so raw-identifier syntax cannot evade
/// identifier matching. String literals keep their full source
/// spelling as one `Str` token, so audits can pin literal arguments
/// (for example a sealed lock path) instead of seeing them lexed
/// away. All other characters surface as single-char symbols, which
/// keeps `.` and `::` path access detectable across whitespace and
/// newlines.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Str(String),
    Sym(char),
}

/// Byte length of a plain (non-escape) char literal body at the
/// byte after the opening `'`: one valid UTF-8 scalar value
/// immediately followed by `'`. Hex escapes, unicode escapes, and
/// multibyte chars all resolve here without ASCII-only indexing, so
/// `'—'`, `'α'`, and `'x'` close exactly while lifetimes fall
/// through to `None`.
fn plain_char_body_len(source: &str, body_start: usize) -> Option<usize> {
    let ch = source.get(body_start..)?.chars().next()?;
    if ch == '\\' || ch == '\n' || ch == '\'' {
        return None;
    }
    if source.as_bytes().get(body_start + ch.len_utf8()) == Some(&b'\'') {
        Some(ch.len_utf8())
    } else {
        None
    }
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn is_ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// A string-literal opener: whether the body scans raw (no
/// backslash escapes, closes only on `"` plus the exact hash count),
/// how many `#` bytes gate the closing quote, and the byte index of
/// the opening `"` itself.
struct StringOpen {
    is_raw: bool,
    hashes: usize,
    quote_pos: usize,
}

/// Parse a Rust string-literal opener at `pos`, matching exactly the
/// valid Edition 2024 forms: `""` (cooked), `b""` and `c""`
/// (cooked byte / C strings), `r""` (raw), and `br""` / `cr""`
/// (raw byte / raw C strings), each raw form with zero or more `#`
/// bytes between the prefix letters and the opening quote. Invalid
/// shapes (`b#"`, `c#"`, a bare `b`/`c`/`r`/`br`/`cr` identifier not
/// immediately followed by a quote or hashes-then-quote) return
/// `None`, so ordinary identifiers never misread as literal openers
/// and `r#ident` raw identifiers fall through to identifier lexing.
fn string_open(bytes: &[u8], pos: usize) -> Option<StringOpen> {
    if bytes.get(pos) == Some(&b'"') {
        return Some(StringOpen {
            is_raw: false,
            hashes: 0,
            quote_pos: pos,
        });
    }
    // Two-letter raw prefixes: `br` / `cr` plus optional hashes.
    for prefix in [b"br".as_slice(), b"cr".as_slice()] {
        if bytes[pos..].starts_with(prefix) {
            let mut j = pos + 2;
            let mut hashes = 0;
            while bytes.get(j) == Some(&b'#') {
                hashes += 1;
                j += 1;
            }
            if bytes.get(j) == Some(&b'"') {
                return Some(StringOpen {
                    is_raw: true,
                    hashes,
                    quote_pos: j,
                });
            }
            return None;
        }
    }
    match bytes.get(pos) {
        Some(b'b') | Some(b'c') => {
            // `b#` / `c#` are never literal prefixes: reject so the
            // identifier and hash lex separately.
            if bytes.get(pos + 1) == Some(&b'"') {
                return Some(StringOpen {
                    is_raw: false,
                    hashes: 0,
                    quote_pos: pos + 1,
                });
            }
            None
        }
        Some(b'r') => {
            if bytes.get(pos + 1) == Some(&b'"') {
                return Some(StringOpen {
                    is_raw: true,
                    hashes: 0,
                    quote_pos: pos + 1,
                });
            }
            if bytes.get(pos + 1) == Some(&b'#') {
                let mut j = pos + 1;
                let mut hashes = 0;
                while bytes.get(j) == Some(&b'#') {
                    hashes += 1;
                    j += 1;
                }
                if bytes.get(j) == Some(&b'"') {
                    return Some(StringOpen {
                        is_raw: true,
                        hashes,
                        quote_pos: j,
                    });
                }
            }
            None
        }
        _ => None,
    }
}

/// Skip a string literal opened as `open` (from [`string_open`]).
/// Returns the first byte past the closing quote. Raw bodies close
/// strictly on `"` followed by exactly `hashes` `#` bytes (a lone
/// `\` is content, never an escape); cooked bodies honor backslash
/// escapes. Line breaks inside are counted by the caller through the
/// returned span.
fn skip_string(bytes: &[u8], open: &StringOpen) -> usize {
    let mut j = open.quote_pos + 1;
    if open.is_raw {
        while j < bytes.len() {
            if bytes[j] == b'"' {
                let mut k = j + 1;
                let mut h = 0;
                while h < open.hashes && bytes.get(k) == Some(&b'#') {
                    h += 1;
                    k += 1;
                }
                if h == open.hashes {
                    return k;
                }
            }
            j += 1;
        }
        return j;
    }
    while j < bytes.len() {
        if bytes[j] == b'\\' {
            // Clamped: a malformed trailing backslash at EOF must end
            // the literal at the buffer end, never past it (the caller
            // slices `bytes[i..end]`).
            j = (j + 2).min(bytes.len());
            continue;
        }
        if bytes[j] == b'"' {
            return j + 1;
        }
        j += 1;
    }
    j
}

/// Tokenize Rust source into identifiers, string literals, and
/// symbols, stripping line comments, nested block comments, char
/// literals, and byte chars. String, byte-string, and C-string
/// literals (all Edition 2024 forms) surface as one `Str` token
/// carrying the full source spelling; their contents never lex as
/// identifiers or symbols. Lifetimes (`'a`, `'static`) never trigger
/// char-literal scanning. Raw identifiers normalize to their bare
/// spelling. Line numbers are 1-based and preserved through skipped
/// spans for failure reports.
fn lex(source: &str) -> Vec<(usize, Tok)> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1usize;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let mut depth = 1;
            i += 2;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'\n' {
                    line += 1;
                    i += 1;
                } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if let Some(open) = string_open(bytes, i) {
            let end = skip_string(bytes, &open);
            out.push((line, Tok::Str(source[i..end].to_string())));
            line += bytes[i..end].iter().filter(|b| **b == b'\n').count();
            i = end;
            continue;
        }
        if c == b'\'' {
            // Char literal: an escape opener (`'\..`) scans
            // escape-aware to the closing quote on the same line
            // (covering `\xNN`, `\u{...}`, `\n`, `\'`, `\\`, and
            // every other single-line escape without hardcoding
            // widths), while a plain char is one valid UTF-8 scalar
            // value immediately followed by `'`. Anything else is a
            // lifetime (`'a`, `'_`, `'static`), which carries no
            // audit signal and is dropped.
            if bytes.get(i + 1) == Some(&b'\\') {
                let mut j = i + 1;
                let mut closed = false;
                while j < bytes.len() && bytes[j] != b'\n' {
                    if bytes[j] == b'\\' {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == b'\'' {
                        i = j + 1;
                        closed = true;
                        break;
                    }
                    j += 1;
                }
                if !closed {
                    i += 1;
                }
            } else if let Some(body_len) = plain_char_body_len(source, i + 1) {
                i = i + 1 + body_len + 1;
            } else {
                i += 1;
                while i < bytes.len() && is_ident_char(bytes[i]) {
                    i += 1;
                }
            }
            continue;
        }
        if is_ident_start(c) {
            let mut j = i + 1;
            while j < bytes.len() && is_ident_char(bytes[j]) {
                j += 1;
            }
            let word = &source[i..j];
            if word == "r" && bytes.get(j) == Some(&b'#') {
                let mut k = j + 1;
                if k < bytes.len() && is_ident_start(bytes[k]) {
                    k += 1;
                    while k < bytes.len() && is_ident_char(bytes[k]) {
                        k += 1;
                    }
                    out.push((line, Tok::Ident(source[j + 1..k].to_string())));
                    i = k;
                    continue;
                }
            }
            if word == "b" && bytes.get(j) == Some(&b'\'') {
                // Byte char literal: escape bodies scan
                // escape-aware to the closing quote on the same
                // line (covering `\xNN` with no hardcoded width);
                // plain byte chars are one byte plus `'`. A malformed
                // shape falls back to `b` as an identifier so the
                // quote lexes separately instead of swallowing code.
                let q = j;
                if bytes.get(q + 1) == Some(&b'\\') {
                    let mut k = q + 1;
                    let mut closed = false;
                    while k < bytes.len() && bytes[k] != b'\n' {
                        if bytes[k] == b'\\' {
                            k += 2;
                            continue;
                        }
                        if bytes[k] == b'\'' {
                            i = k + 1;
                            closed = true;
                            break;
                        }
                        k += 1;
                    }
                    if closed {
                        continue;
                    }
                } else if bytes.get(q + 2) == Some(&b'\'') {
                    i = q + 3;
                    continue;
                }
                out.push((line, Tok::Ident(word.to_string())));
                i = j;
                continue;
            }
            out.push((line, Tok::Ident(word.to_string())));
            i = j;
            continue;
        }
        if c.is_ascii_digit() {
            i += 1;
            while i < bytes.len() && is_ident_char(bytes[i]) {
                i += 1;
            }
            continue;
        }
        out.push((line, Tok::Sym(c as char)));
        i += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// Test-span classification.
// ---------------------------------------------------------------------------

/// Out-of-file test modules from `mod.rs` or crate-root `lib.rs`
/// declarations: `#[cfg(test)] mod NAME;` names a whole test-scoped
/// file.
fn find_test_mods(tokens: &[(usize, Tok)]) -> Vec<String> {
    let mut mods = Vec::new();
    let mut i = 0;
    while i + 8 < tokens.len() {
        let is_attr = matches!(&tokens[i].1, Tok::Sym('#'))
            && matches!(&tokens[i + 1].1, Tok::Sym('['))
            && matches!(&tokens[i + 2].1, Tok::Ident(s) if s == "cfg")
            && matches!(&tokens[i + 3].1, Tok::Sym('('))
            && matches!(&tokens[i + 4].1, Tok::Ident(s) if s == "test")
            && matches!(&tokens[i + 5].1, Tok::Sym(')'))
            && matches!(&tokens[i + 6].1, Tok::Sym(']'))
            && matches!(&tokens[i + 7].1, Tok::Ident(s) if s == "mod");
        if is_attr {
            if let Tok::Ident(name) = &tokens[i + 8].1
                && matches!(&tokens.get(i + 9), Some((_, Tok::Sym(';'))))
            {
                mods.push(name.clone());
            }
            i += 9;
            continue;
        }
        i += 1;
    }
    mods
}

/// Split tokens into production and test spans. A `#[cfg(test)]`
/// attribute marks the following brace block (module, function, or
/// item) test-scoped through its matching close brace, so inline test
/// code never forces a production-code exemption in the same file.
/// Whole-file test modules (from `find_test_mods`) classify every
/// token test-scoped.
fn classify(tokens: &[(usize, Tok)], whole_file_test: bool) -> Vec<(usize, bool, Tok)> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut depth: usize = 0;
    let mut regions: Vec<(usize, bool)> = Vec::new();
    let mut pending_test = false;
    let mut i = 0;
    while i < tokens.len() {
        if !whole_file_test
            && i + 6 < tokens.len()
            && matches!(&tokens[i].1, Tok::Sym('#'))
            && matches!(&tokens[i + 1].1, Tok::Sym('['))
            && matches!(&tokens[i + 2].1, Tok::Ident(s) if s == "cfg")
            && matches!(&tokens[i + 3].1, Tok::Sym('('))
            && matches!(&tokens[i + 4].1, Tok::Ident(s) if s == "test")
            && matches!(&tokens[i + 5].1, Tok::Sym(')'))
            && matches!(&tokens[i + 6].1, Tok::Sym(']'))
        {
            pending_test = true;
            for k in 0..7 {
                out.push((tokens[i + k].0, true, tokens[i + k].1.clone()));
            }
            i += 7;
            continue;
        }
        let is_test = whole_file_test || regions.iter().any(|(_, t)| *t);
        match &tokens[i].1 {
            Tok::Sym('{') => {
                out.push((tokens[i].0, is_test, tokens[i].1.clone()));
                regions.push((depth, pending_test));
                pending_test = false;
                depth += 1;
            }
            Tok::Sym('}') => {
                depth = depth.saturating_sub(1);
                regions.retain(|(d, _)| *d < depth);
                out.push((tokens[i].0, is_test, tokens[i].1.clone()));
            }
            Tok::Sym(';') => {
                out.push((tokens[i].0, is_test, tokens[i].1.clone()));
                pending_test = false;
            }
            _ => {
                out.push((tokens[i].0, is_test, tokens[i].1.clone()));
            }
        }
        i += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// Structural matching helpers.
// ---------------------------------------------------------------------------

type CTok = (usize, bool, Tok);

fn ident_at(tokens: &[CTok], i: usize, name: &str) -> bool {
    matches!(&tokens.get(i), Some((_, _, Tok::Ident(s))) if s == name)
}

fn sym_at(tokens: &[CTok], i: usize, c: char) -> bool {
    matches!(&tokens.get(i), Some((_, _, Tok::Sym(d))) if *d == c)
}

/// Production-span identifier occurrences of `name`, as
/// `(line)` list. Raw identifiers already normalized by the lexer.
fn prod_ident_uses(tokens: &[CTok], name: &str) -> Vec<usize> {
    tokens
        .iter()
        .filter_map(|(line, test, tok)| match tok {
            Tok::Ident(s) if s == name && !test => Some(*line),
            _ => None,
        })
        .collect()
}

/// Any-span identifier occurrences of `name` (production and test).
fn any_ident_uses(tokens: &[CTok], name: &str) -> Vec<usize> {
    tokens
        .iter()
        .filter_map(|(line, _, tok)| match tok {
            Tok::Ident(s) if s == name => Some(*line),
            _ => None,
        })
        .collect()
}

/// Crate-aware allowlist match for single-owner exemptions.
/// Binder-owned modules (`closure.rs`, `typing.rs`, `type_binder.rs`,
/// `static_check.rs`) match the core path or the `binder/` path,
/// never an `exec/` path; executor-owned modules
/// (`native.rs`, `state.rs`, `steps.rs`) match the core path or the
/// `exec/` path, never a `binder/` path. A same-basename file in the
/// wrong crate inherits no exemption. Violation messages keep the
/// full rel.
fn allowlisted(rel: &str, file: &str) -> bool {
    if is_binder_owned(file) {
        rel == file || rel.strip_prefix("binder/") == Some(file)
    } else {
        rel == file || rel.strip_prefix("exec/") == Some(file)
    }
}

/// Modules whose single-owner exemptions travel with the binder.
/// Every other allowlisted module travels with the executor.
fn is_binder_owned(file: &str) -> bool {
    matches!(
        file,
        "closure.rs" | "typing.rs" | "type_binder.rs" | "static_check.rs"
    )
}

/// Capture the `{ ... }` body tokens of `struct NAME`, skipping
/// generic parameter lists and `where` clauses before the body.
fn struct_body<'a>(tokens: &'a [CTok], name: &str) -> Option<Vec<&'a CTok>> {
    let mut i = 0;
    while i < tokens.len() {
        if ident_at(tokens, i, "struct") && ident_at(tokens, i + 1, name) {
            let mut j = i + 2;
            if sym_at(tokens, j, '<') {
                let mut depth = 0;
                while j < tokens.len() {
                    if sym_at(tokens, j, '<') {
                        depth += 1;
                    } else if sym_at(tokens, j, '>') {
                        depth -= 1;
                        if depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                    j += 1;
                }
            }
            while j < tokens.len() && !sym_at(tokens, j, '{') && !sym_at(tokens, j, ';') {
                j += 1;
            }
            if !sym_at(tokens, j, '{') {
                return None;
            }
            let mut depth = 0;
            let mut body = Vec::new();
            let mut k = j + 1;
            while k < tokens.len() {
                if sym_at(tokens, k, '{') {
                    depth += 1;
                    body.push(&tokens[k]);
                } else if sym_at(tokens, k, '}') {
                    if depth == 0 {
                        return Some(body);
                    }
                    depth -= 1;
                    body.push(&tokens[k]);
                } else {
                    body.push(&tokens[k]);
                }
                k += 1;
            }
            return None;
        }
        i += 1;
    }
    None
}

/// Field names of a struct body: identifiers at brace depth 0
/// followed by a single colon (not part of `::`).
fn struct_fields(body: &[&CTok]) -> Vec<(usize, String)> {
    let mut fields = Vec::new();
    let mut depth = 0;
    let mut i = 0;
    while i < body.len() {
        match &body[i].2 {
            Tok::Sym('{') => depth += 1,
            Tok::Sym('}') => depth -= 1,
            Tok::Ident(name) if depth == 0 => {
                let is_field = matches!(&body.get(i + 1), Some(t) if matches!(&t.2, Tok::Sym(':')))
                    && !matches!(&body.get(i + 2), Some(t) if matches!(&t.2, Tok::Sym(':')))
                    && !matches!(
                        i.checked_sub(1).and_then(|p| body.get(p)),
                        Some(t) if matches!(&t.2, Tok::Sym(':'))
                    );
                if is_field {
                    fields.push((body[i].0, name.clone()));
                }
            }
            _ => {}
        }
        i += 1;
    }
    fields
}

/// Capture every `NAME { ... }` (or turbofished `NAME::<...> { ... }`)
/// literal span (balanced braces) that is not the struct definition
/// itself. The optional `:: < ... >` segment is skipped with balanced
/// angle depth, so `ExecState::<P> { ... }` literals cannot evade
/// Audit 4 through turbofish syntax.
fn literal_spans<'a>(tokens: &'a [CTok], name: &str) -> Vec<Vec<&'a CTok>> {
    /// Byte index just past an optional `:: < ... >` turbofish at `j`
    /// (`j` itself when no `::` follows). Angle brackets nest, so
    /// `Foo::<A<B>> { ... }` skips exactly.
    fn past_turbofish(tokens: &[CTok], j: usize) -> usize {
        if !(sym_at(tokens, j, ':') && sym_at(tokens, j + 1, ':') && sym_at(tokens, j + 2, '<')) {
            return j;
        }
        let mut k = j + 3;
        let mut depth = 1;
        while k < tokens.len() {
            if sym_at(tokens, k, '<') {
                depth += 1;
            } else if sym_at(tokens, k, '>') {
                depth -= 1;
                if depth == 0 {
                    return k + 1;
                }
            }
            k += 1;
        }
        j
    }

    let mut spans = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let is_def = i >= 1 && ident_at(tokens, i - 1, "struct");
        if ident_at(tokens, i, name) && !is_def {
            let j = past_turbofish(tokens, i + 1);
            if !matches!(&tokens.get(j), Some((_, _, Tok::Sym('{')))) {
                i += 1;
                continue;
            }
            let mut depth = 0;
            let mut body = Vec::new();
            let mut k = j;
            while k < tokens.len() {
                if sym_at(tokens, k, '{') {
                    depth += 1;
                } else if sym_at(tokens, k, '}') {
                    if depth == 1 {
                        spans.push(std::mem::take(&mut body));
                        break;
                    }
                    depth -= 1;
                }
                if depth >= 1 {
                    body.push(&tokens[k]);
                }
                k += 1;
            }
        }
        i += 1;
    }
    spans
}

// ---------------------------------------------------------------------------
// Audits.
// ---------------------------------------------------------------------------

/// The mandated crate-doc import as the file's first tokens:
/// `#![doc = include_str!(...)]` on line 1. Data for rustdoc
/// only, never code, so Audit 1 exempts exactly this shape and
/// nothing else.
fn is_crate_doc_include(tokens: &[CTok]) -> bool {
    matches!(tokens.first(), Some((1, false, Tok::Sym('#'))))
        && matches!(tokens.get(1).map(|t| &t.2), Some(Tok::Sym('!')))
        && matches!(tokens.get(2).map(|t| &t.2), Some(Tok::Sym('[')))
        && matches!(tokens.get(3).map(|t| &t.2), Some(Tok::Ident(s)) if s == "doc")
        && matches!(tokens.get(4).map(|t| &t.2), Some(Tok::Sym('=')))
        && matches!(tokens.get(5).map(|t| &t.2), Some(Tok::Ident(s)) if s == "include_str")
        && matches!(tokens.get(6).map(|t| &t.2), Some(Tok::Sym('!')))
        && matches!(tokens.get(7).map(|t| &t.2), Some(Tok::Sym('(')))
}

/// A sealed lock path literal: a plain quoted string naming one
/// flat file under the crate-root `schemas/` directory. The
/// `../../` prefix is relative to `src/exec/sealed_schemas.rs`
/// (two levels below the crate root); moving that file moves
/// the prefix here and in the `include_str!` together. The stem
/// is checked against the schema-id allowlist on the raw source
/// spelling, so escape sequences and backslash separators, which
/// `rustc` would unescape or resolve as separators before
/// `include_str!` opens the file, never reach the path.
fn is_sealed_lock_path(literal: &str) -> bool {
    let Some(path) = literal
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return false;
    };
    let Some(stem) = path
        .strip_prefix("../../schemas/")
        .and_then(|rest| rest.strip_suffix(".schema.json"))
    else {
        return false;
    };
    !stem.is_empty()
        && !stem.starts_with('.')
        && !stem.ends_with('.')
        && !stem.contains("..")
        && stem.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

/// The sealed lock embed as one exact shape per site:
/// `const NAME_SCHEMA_LOCK: &str =
/// include_str!("../../schemas/<id>.schema.json");`
/// Every production `include_str` in `sealed_schemas.rs` must match
/// it individually, so several sealed schemas may embed their locks
/// side by side and each site is still pinned. The prefix before
/// `_SCHEMA_LOCK` must be SCREAMING_SNAKE_CASE (leading `[A-Z]`,
/// then `[A-Z0-9_]`). A `&'static str` spelling matches the same
/// shape because the lexer drops lifetimes rather than emitting
/// them (see `lexer_keeps_lifetimes_out_of_char_scanning`).
fn is_sealed_lock_include(tokens: &[CTok], idx: usize) -> bool {
    let (Some(start), Some(end)) = (idx.checked_sub(6), idx.checked_add(5)) else {
        return false;
    };
    let Some(window) = tokens.get(start..=end) else {
        return false;
    };
    matches!(
        window,
        [
            (_, _, Tok::Ident(kw)),
            (_, _, Tok::Ident(name)),
            (_, _, Tok::Sym(':')),
            (_, _, Tok::Sym('&')),
            (_, _, Tok::Ident(ty)),
            (_, _, Tok::Sym('=')),
            (_, _, Tok::Ident(inc)),
            (_, _, Tok::Sym('!')),
            (_, _, Tok::Sym('(')),
            (_, _, Tok::Str(literal)),
            (_, _, Tok::Sym(')')),
            (_, _, Tok::Sym(';')),
        ] if kw == "const"
            && name
                .strip_suffix("_SCHEMA_LOCK")
                .is_some_and(|prefix| {
                    prefix
                        .bytes()
                        .next()
                        .is_some_and(|b| b.is_ascii_uppercase())
                        && prefix.bytes().all(|b| {
                            b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'
                        })
                })
            && ty == "str"
            && inc == "include_str"
            && is_sealed_lock_path(literal)
    )
}

/// Audit 1 (zero legacy raw execution): banned identifiers in any
/// span of every `exec/` file. Covers the
/// deleted raw `&[Step]` drivers and out-of-directory inclusion
/// macros that would smuggle code past the directory scan.
fn audit_legacy_execution(rel: &str, tokens: &[CTok]) -> Vec<String> {
    // `include!` pulls code into the module, so it stays banned in
    // every span: an out-of-directory file would otherwise ride into
    // `exec/` unscanned. `include_str!` and `include_bytes!` load
    // data, never code; they stay banned in production spans while
    // test spans may load fixture text (as `tests.rs` does to audit
    // handler sources). Production exemptions, each one exact shape:
    // - The crate-doc import (`#![doc = include_str!(...)]` first tokens).
    // - The sealed lock embeds in `sealed_schemas.rs`: every
    //   production `include_str` there must be one exact
    //   `const NAME_SCHEMA_LOCK: &str =
    //   include_str!("../../schemas/<id>.schema.json");` site.
    //   The `VALIDATE_OXDOCK_ENGINE_SCHEMA` rolling locks are data committed
    //   beside the crate, verified on every call, never code.
    let banned_both = [
        "execute_steps",
        "execute_single_step",
        "SingleStepArgs",
        "define_pipeline",
        "execute_command",
        "include",
    ];
    let mut out = Vec::new();
    for name in banned_both {
        for line in any_ident_uses(tokens, name) {
            out.push(format!("Audit 1: banned `{name}` at line {line}"));
        }
    }
    for line in prod_ident_uses(tokens, "include_bytes") {
        out.push(format!("Audit 1: banned `include_bytes` at line {line}"));
    }
    for (idx, (line, test, tok)) in tokens.iter().enumerate() {
        if *test || !matches!(tok, Tok::Ident(s) if s == "include_str") {
            continue;
        }
        if idx == 5 && is_crate_doc_include(tokens) {
            continue;
        }
        if rel == "sealed_schemas.rs" && is_sealed_lock_include(tokens, idx) {
            continue;
        }
        out.push(format!("Audit 1: banned `include_str` at line {line}"));
    }
    out
}

/// Audit 2 (fold-marker confinement): banned marker tokens in both
/// spans of every `exec/` file, with one narrow exemption:
/// `__from_macro` is allowed only in `closure.rs` test spans (the
/// fold owner's own unit tests build marked steps through the macro
/// constructor). `__macro_counts` is banned everywhere including
/// `closure.rs`: under workspace feature unification
/// `oxdock-parser/proc-macro-api` compiles in for workspace-wide
/// `cargo test` and `clippy --all-features`, so an unchecked
/// `step.scope.__macro_counts()` call in any `exec/` file would
/// compile and silently reopen marker reads. The parser-owned fold
/// helpers may only be named in `closure.rs`: `fold_scope` is banned
/// outright everywhere else (no module outside the fold owner has a
/// legitimate use), and every `flat_top_level_steps` outside
/// `closure.rs` must read `closure :: flat_top_level_steps` (as
/// `import.rs` does via `super::closure::`), so multi-segment paths
/// such as `oxdock_parser::ast::flat_top_level_steps` cannot evade
/// the check through a public re-export module. Other files never go
/// through `oxdock_parser` directly.
fn audit_fold_markers(rel: &str, tokens: &[CTok]) -> Vec<String> {
    let mut out = Vec::new();
    for name in ["scope_enter", "scope_exit", "__macro_counts"] {
        for line in any_ident_uses(tokens, name) {
            out.push(format!("Audit 2: banned `{name}` at line {line}"));
        }
    }
    for (line, test, tok) in tokens {
        if matches!(tok, Tok::Ident(s) if s == "__from_macro")
            && !(allowlisted(rel, "closure.rs") && *test)
        {
            out.push(format!("Audit 2: banned `__from_macro` at line {line}"));
        }
    }
    // Raw parser fold helpers: the fold owner `closure.rs` alone may
    // name them. Everywhere else `fold_scope` is banned outright, and
    // `flat_top_level_steps` must be the sanctioned `closure ::`
    // wrapper call (positional check, so `use` imports, aliased
    // modules, and multi-segment paths like
    // `oxdock_parser::ast::flat_top_level_steps` all fail alike).
    if !allowlisted(rel, "closure.rs") {
        for line in any_ident_uses(tokens, "fold_scope") {
            out.push(format!("Audit 2: banned `fold_scope` at line {line}"));
        }
        for (i, (line, _, tok)) in tokens.iter().enumerate() {
            if !matches!(tok, Tok::Ident(s) if s == "flat_top_level_steps") {
                continue;
            }
            let is_closure_wrapper = i >= 3
                && ident_at(tokens, i - 3, "closure")
                && sym_at(tokens, i - 2, ':')
                && sym_at(tokens, i - 1, ':');
            if !is_closure_wrapper {
                out.push(format!(
                    "Audit 2: raw parser fold helper `flat_top_level_steps` at line {line}"
                ));
            }
        }
        // `ScopeFold` event matching outside the fold owner is
        // parallel fold consumption.
        for line in any_ident_uses(tokens, "ScopeFold") {
            out.push(format!("Audit 2: banned `ScopeFold` at line {line}"));
        }
    }
    out
}

/// Per-symbol production allowlists for Audit 3 (resolution and
/// spelling confinement). Every entry must stay live: an allowlisted
/// pair with zero occurrences fails, so dead exemptions cannot linger
/// as future backdoors.
fn resolution_allowlist(symbol: &str) -> &'static [&'static str] {
    match symbol {
        "parse_spelling" => &["typing.rs", "type_binder.rs"],
        "canonicalize_spelling" => &["typing.rs"],
        "parse_script_with_modules_and_exports" => &["type_binder.rs"],
        "resolve_tag" => &[],
        "resolve_tag_with_targets" => &["typing.rs", "type_binder.rs"],
        "resolve_tag_with_targets_visible" => &[
            "typing.rs",
            "type_binder.rs",
            "static_check.rs",
            "native.rs",
        ],
        "resolve_script_params_visible" => &["native.rs", "type_binder.rs", "static_check.rs"],
        "resolve_script_params_with_targets_visible" => &["native.rs", "static_check.rs"],
        _ => &[],
    }
}

/// Audit 3 (resolution and spelling confinement): directory-wide ban
/// on resolution and spelling identifiers in production spans, with
/// per-symbol file allowlists. Also bans `pub` re-exports of
/// allowlisted symbols and wildcard `use ...::*` imports in
/// production spans, so banned functions cannot enter scope unnamed
/// or under a clean alias.
fn audit_resolution(rel: &str, tokens: &[CTok]) -> Vec<String> {
    let mut out = Vec::new();
    let symbols = [
        "parse_spelling",
        "canonicalize_spelling",
        "parse_script_with_modules_and_exports",
        "resolve_tag",
        "resolve_tag_with_targets",
        "resolve_tag_with_targets_visible",
        "resolve_script_params_visible",
        "resolve_script_params_with_targets_visible",
    ];
    for symbol in symbols {
        let uses = prod_ident_uses(tokens, symbol);
        let allowed = resolution_allowlist(symbol)
            .iter()
            .any(|file| allowlisted(rel, file));
        if allowed && uses.is_empty() {
            out.push(format!(
                "Audit 3: stale allowlist entry `{symbol}` in {rel} with zero occurrences"
            ));
        }
        if !allowed {
            for line in uses {
                out.push(format!("Audit 3: banned `{symbol}` at line {line}"));
            }
        }
    }
    // `pub` re-exports of allowlisted symbols inside allowlisted files.
    let mut i = 0;
    while i < tokens.len() {
        if ident_at(tokens, i, "use") && !tokens[i].1 {
            let mut j = i;
            let mut saw_pub = false;
            while j > 0
                && !sym_at(tokens, j - 1, ';')
                && !sym_at(tokens, j - 1, '{')
                && !sym_at(tokens, j - 1, '}')
            {
                j -= 1;
                if ident_at(tokens, j, "pub") {
                    saw_pub = true;
                }
            }
            let mut k = i + 1;
            let mut saw_banned = None;
            let mut saw_star = false;
            while k < tokens.len() && !sym_at(tokens, k, ';') {
                if matches!(&tokens[k].2, Tok::Sym('*')) {
                    saw_star = true;
                }
                if let Tok::Ident(s) = &tokens[k].2
                    && symbols.contains(&s.as_str())
                {
                    saw_banned = Some(s.clone());
                }
                k += 1;
            }
            if saw_pub && let Some(name) = saw_banned {
                out.push(format!(
                    "Audit 3: banned `pub` re-export of `{name}` at line {}",
                    tokens[i].0
                ));
            }
            if saw_star {
                out.push(format!(
                    "Audit 3: banned wildcard import at line {}",
                    tokens[i].0
                ));
            }
        }
        i += 1;
    }
    out
}

/// Single-owner confinement for script-function synthesis and
/// proof-body discovery (plan Section 3): `collect_proof_bodies_step`
/// stays private to `type_binder.rs` (any other file naming it is a
/// parallel proof-body walker), and production `FuncParam { ... }`
/// construction stays in `native.rs` (every script `FuncMeta`,
/// including the frame-walk materialization in `handlers.rs`, flows
/// through the single `script_func_params` owner, so the definition
/// paths can never disagree). Test spans may construct `FuncParam`
/// for assertions; production spans may not.
fn audit_single_owners(rel: &str, tokens: &[CTok]) -> Vec<String> {
    let mut out = Vec::new();
    if !allowlisted(rel, "type_binder.rs") {
        for line in any_ident_uses(tokens, "collect_proof_bodies_step") {
            out.push(format!(
                "single-owner: banned `collect_proof_bodies_step` at line {line}"
            ));
        }
    }
    if !allowlisted(rel, "native.rs") {
        let mut i = 0;
        while i < tokens.len() {
            if let (line, false, Tok::Ident(s)) = &tokens[i]
                && s == "FuncParam"
                && sym_at(tokens, i + 1, '{')
            {
                out.push(format!(
                    "single-owner: banned `FuncParam` literal at line {line}"
                ));
            }
            i += 1;
        }
    }
    out
}

/// Banned `ExecState` content: harvested alias state, harvest frames,
/// and the removed validation cache, plus any field mentioning
/// harvest or alias targets.
fn exec_state_banned(ident: &str) -> bool {
    matches!(
        ident,
        "AliasTargets"
            | "HarvestEntry"
            | "HarvestBindings"
            | "TypeHarvestOrigin"
            | "validated_modules"
    ) || {
        let lower = ident.to_lowercase();
        lower.contains("harvest") || lower.contains("alias_target")
    }
}

/// The explicit `ExecState` field allowlist: every field name must
/// belong here, so any new mutable state addition justifies itself
/// in review. Mirrors `state.rs` exactly.
fn exec_state_allowlist() -> BTreeSet<&'static str> {
    [
        "fs",
        "cargo_scratch",
        "seed",
        "cwd",
        "envs",
        "isolated_stack",
        "bg_children",
        "scope_stack",
        "scope_marks",
        "active_scopes",
        "io",
        "assert_windows",
        "assert_windows_stderr",
        "exact_stdout",
        "var_scopes",
        "const_scopes",
        "type_env",
        "module_states",
        "cancel_token",
        "cancel_hub",
        "active_process",
        "named_tasks",
        "next_task_id",
        "live_tasks",
        "inside_async",
        "keeper_expiry",
        "cancellable",
        "in_run_shell_arg",
        "reap_floor",
        "functions",
        "entry_file",
        "import_stack",
        "modules",
        "module_stack",
        "executed_import_sites",
        "scope_site_frames",
        "closure",
        "call_site_frames",
        "func_floors",
        "module_table",
        "call_depth",
        "init_inherit_stack",
        "init_scope_depths",
        "task_id",
        "push_manifest",
        "_marker",
    ]
    .into_iter()
    .collect()
}

/// Audit 4 (ExecState structural purity): the `ExecState` definition
/// in `state.rs` carries no harvested state, and every
/// `ExecState { ... }` literal in `exec/` (production and test
/// spans) is equally clean. Field-level allowlisting avoids the
/// self-exemption trap where exempting `state.rs` leaves the struct
/// unguarded.
fn audit_exec_state(rel: &str, tokens: &[CTok]) -> Vec<String> {
    let mut out = Vec::new();
    if allowlisted(rel, "state.rs") {
        match struct_body(tokens, "ExecState") {
            None => out.push("Audit 4: `pub struct ExecState` definition not found".to_string()),
            Some(body) => {
                for field in struct_fields(&body) {
                    let (line, name) = field;
                    if exec_state_banned(&name) {
                        out.push(format!(
                            "Audit 4: banned ExecState field `{name}` at line {line}"
                        ));
                    }
                    if !exec_state_allowlist().contains(name.as_str()) {
                        out.push(format!(
                            "Audit 4: ExecState field `{name}` outside the allowlist at line {line}"
                        ));
                    }
                }
                for tok in &body {
                    if let Tok::Ident(s) = &tok.2
                        && exec_state_banned(s)
                    {
                        out.push(format!(
                            "Audit 4: banned `{s}` inside ExecState definition at line {}",
                            tok.0
                        ));
                    }
                }
            }
        }
    }
    for span in literal_spans(tokens, "ExecState") {
        for tok in span {
            if let Tok::Ident(s) = &tok.2
                && exec_state_banned(s)
            {
                out.push(format!(
                    "Audit 4: banned `{s}` inside ExecState literal at line {}",
                    tok.0
                ));
            }
        }
    }
    out
}

/// `StepCtx` raw-slice confinement: the handler context carries no
/// `Step`, `StepKind`, or `steps` tokens in its struct span, so
/// handlers cannot regain raw `&[Step]` dispatch access through the
/// context. Raw slices stay confined to `steps.rs` plumbing
/// (positions, needles, leaf alignment, and the documented
/// capture and async payload passthrough).
fn audit_step_ctx(rel: &str, tokens: &[CTok]) -> Vec<String> {
    let mut out = Vec::new();
    if !allowlisted(rel, "steps.rs") {
        return out;
    }
    match struct_body(tokens, "StepCtx") {
        None => out.push("StepCtx confinement: `StepCtx` definition not found".to_string()),
        Some(body) => {
            for tok in &body {
                if let Tok::Ident(s) = &tok.2
                    && (s == "Step" || s == "StepKind" || s == "steps")
                {
                    out.push(format!(
                        "StepCtx confinement: banned `{s}` inside StepCtx at line {}",
                        tok.0
                    ));
                }
            }
        }
    }
    out
}

/// Run every audit over one classified file.
fn audit_exec_file(rel: &str, tokens: &[CTok]) -> Vec<String> {
    let mut out = Vec::new();
    out.extend(audit_legacy_execution(rel, tokens));
    out.extend(audit_fold_markers(rel, tokens));
    out.extend(audit_resolution(rel, tokens));
    out.extend(audit_single_owners(rel, tokens));
    out.extend(audit_exec_state(rel, tokens));
    out.extend(audit_step_ctx(rel, tokens));
    out.into_iter().map(|v| format!("{rel}:{v}")).collect()
}

// ---------------------------------------------------------------------------
// Directory walk.
// ---------------------------------------------------------------------------

/// Recursively collect `(rel_path, source)` for every `.rs` file
/// under `exec_dir`, sorted lexicographically for deterministic
/// failure order. Symlinks and non-`.rs` files fail closed, so an
/// out-of-tree file cannot be linked in or skipped silently.
fn collect_rs_files(
    resolver: &PathResolver,
    dir: &oxdock_fs::GuardedPath,
    prefix: &str,
    out: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let mut entries = resolver
        .read_dir_entries(dir)
        .map_err(|e| format!("read_dir_entries failed for {prefix}: {e:?}"))?;
    entries.sort_by(|a, b| {
        a.file_name()
            .to_string_lossy()
            .cmp(&b.file_name().to_string_lossy())
    });
    for entry in entries {
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| format!("non-UTF-8 filename in {prefix}"))?;
        let child = dir
            .join(&name)
            .map_err(|e| format!("join failed for {prefix}/{name}: {e:?}"))?;
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        match resolver
            .entry_kind_no_follow(&child)
            .map_err(|e| format!("kind check failed for {rel}: {e:?}"))?
        {
            EntryKind::Dir => collect_rs_files(resolver, &child, &rel, out)?,
            EntryKind::File => {
                if !name.ends_with(".rs") {
                    return Err(format!("unexpected non-.rs file: {rel}"));
                }
                let source = resolver
                    .read_to_string(&child)
                    .map_err(|e| format!("read failed for {rel}: {e:?}"))?;
                out.insert(rel, source);
            }
            EntryKind::Symlink => {
                return Err(format!("symlink rejected in exec tree: {rel}"));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Main test.
// ---------------------------------------------------------------------------

/// The bound-program geometry lock: every `exec/` file passes all
/// audits. A bypass (new raw loop, one-off spelling call, harvest
/// frame on `ExecState`) fails visibly on the next `cargo test`
/// run instead of rotting silently.
#[cfg_attr(miri, ignore = "scans workspace source tree on host filesystem")]
#[test]
fn bound_program_geometry_locked() {
    let resolver =
        PathResolver::from_manifest_env().expect("resolver roots at oxdock-core manifest");
    let exec_dir = resolver
        .root()
        .join("src/exec")
        .expect("exec dir joins under manifest root");
    let mut files = BTreeMap::new();
    collect_rs_files(&resolver, &exec_dir, "", &mut files).expect("exec tree walks cleanly");
    // Non-empty per crate: the combined assertion after the shared
    // walk pins the total audited surface, so moving files between
    // crates needs no arithmetic edits.
    assert!(!files.is_empty(), "expected core exec files, found 0");
    // Shared enrollment: binder and exec sources join the same
    // collection, so every source-hygiene, resolution, and
    // fold-marker audit walks all three roots together.
    // Crate-aware allowlist matching keeps per-file exemptions tied
    // to the owning crate when modules move across crates. Prefixed
    // rels keep violation messages unambiguous across same-named
    // files.
    {
        let repo = repo_resolver();
        for (dir_rel, prefix) in [
            ("crates/oxdock-binder/src", "binder"),
            ("crates/oxdock-exec/src", "exec"),
        ] {
            let dir = repo
                .root()
                .join(dir_rel)
                .expect("new crate dir joins under repo root");
            let mut extra = BTreeMap::new();
            collect_rs_files(&repo, &dir, prefix, &mut extra)
                .expect("new crate tree walks cleanly");
            assert!(
                !extra.is_empty(),
                "expected at least 1 file under {dir_rel}, found 0"
            );
            files.extend(extra);
        }
    }
    // Combined floor across all three roots: moved files stay
    // counted, so a cut that drops a file anywhere fails instead
    // of silently shrinking the audited surface. No per-crate
    // split is named here, so moving files between crates never
    // touches this assertion.
    assert!(
        files.len() >= 24,
        "expected at least 24 files across core plus binder plus exec, found {}",
        files.len()
    );
    // Out-of-file test modules: `#[cfg(test)] mod NAME;` in any
    // `mod.rs` or crate-root `lib.rs` marks the whole `NAME.rs`
    // file test-scoped. The declaring file's directory prefix
    // (`""`, `"binder/"`, `"exec/"`) carries over, so migrated
    // test modules never misclassify as production code.
    let mut test_files = BTreeSet::new();
    let mut lexed: BTreeMap<String, Vec<(usize, Tok)>> = BTreeMap::new();
    for (rel, source) in &files {
        let tokens = lex(source);
        if rel.ends_with("mod.rs") || rel.ends_with("lib.rs") {
            for name in find_test_mods(&tokens) {
                let dir = rel
                    .rsplit_once('/')
                    .map(|(d, _)| format!("{d}/"))
                    .unwrap_or_default();
                test_files.insert(format!("{dir}{name}.rs"));
            }
        }
        lexed.insert(rel.clone(), tokens);
    }
    let mut violations = Vec::new();
    for (rel, tokens) in &lexed {
        let whole_test = test_files.contains(rel);
        let classified = classify(tokens, whole_test);
        violations.extend(audit_exec_file(rel, &classified));
    }
    assert!(
        violations.is_empty(),
        "geometry lock violations:\n{}",
        violations.join("\n")
    );
    // New-crate enrollment: binder and exec sources stay audited
    // after migration, so moved files cannot bypass the geometry
    // lock by changing directories. Exec files must never name the
    // parser crate; binder files must never name runtime crates or
    // sibling executors. The manifest DAG test below locks the
    // `Cargo.toml` side of the same invariant.
    audit_new_crate_sources();
}

// ---------------------------------------------------------------------------
// Cargo DAG lock plus new-crate source enrollment.
// ---------------------------------------------------------------------------

/// Resolver rooted at the workspace root, derived from
/// `CARGO_MANIFEST_DIR` (`crates/oxdock-core` in this test).
/// New crates live beside core, outside the core guard, so the
/// core-rooted resolver cannot reach them without escaping.
fn repo_resolver() -> PathResolver {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR missing");
    // Separator-agnostic: strip trailing `oxdock-core`, then `crates`,
    // trimming both `/` and `\`, so Windows (`\`) and Unix (`/`)
    // `CARGO_MANIFEST_DIR` values resolve alike with no `std::path`.
    let after_core = manifest
        .strip_suffix("oxdock-core")
        .expect("test must live under crates/oxdock-core");
    let after_core = after_core.trim_end_matches(['/', '\\']);
    let after_crates = after_core
        .strip_suffix("crates")
        .expect("test must live under crates/oxdock-core");
    let repo = after_crates.trim_end_matches(['/', '\\']).to_string();
    let root = if repo.is_empty() {
        GuardedPath::new_root_from_str(".").expect("repo root joins")
    } else {
        GuardedPath::new_root_from_str(&repo).expect("repo root joins")
    };
    PathResolver::new_guarded(root.clone(), root).expect("repo resolver builds")
}

/// Audit the new crate sources: every `.rs` file under
/// `crates/oxdock-binder/src` and `crates/oxdock-exec/src` is
/// collected, so migrated files stay scanned. Exec sources must
/// never name `oxdock_parser` in any span; binder sources must
/// never name `oxdock_process`, `oxdock_pty`, `oxdock_exec`, or
/// `oxdock_core`. Lexer-based identifier matching keeps comments
/// from tripping the ban.
fn audit_new_crate_sources() {
    let resolver = repo_resolver();
    for (dir_rel, banned) in [
        ("crates/oxdock-exec/src", ["oxdock_parser"].as_slice()),
        (
            "crates/oxdock-binder/src",
            ["oxdock_process", "oxdock_pty", "oxdock_exec", "oxdock_core"].as_slice(),
        ),
    ] {
        let dir = resolver
            .root()
            .join(dir_rel)
            .expect("new crate dir joins under repo root");
        let mut files = BTreeMap::new();
        collect_rs_files(&resolver, &dir, dir_rel, &mut files)
            .expect("new crate tree walks cleanly");
        assert!(
            !files.is_empty(),
            "expected at least 1 file under {dir_rel}, found 0"
        );
        let mut violations = Vec::new();
        for (rel, source) in &files {
            let tokens = lex(source);
            let classified = classify(&tokens, false);
            for name in banned {
                for line in any_ident_uses(&classified, name) {
                    violations.push(format!("{rel}: banned `{name}` at line {line}"));
                }
            }
        }
        assert!(
            violations.is_empty(),
            "new-crate DAG violations:\n{}",
            violations.join("\n")
        );
    }
}

/// Cargo manifest DAG lock: `oxdock-exec` must never depend on
/// `oxdock-parser`, and `oxdock-binder` must never depend on
/// `oxdock-process`, `oxdock-pty`, `oxdock-exec`, or `oxdock-core`,
/// in any dependency table. Manifest text is scanned directly, so
/// workspace-inherited (`workspace = true`) and target-specific
/// entries fail alike, and the `Cargo.lock` transitive closure is
/// walked so helper hops cannot smuggle a banned edge. A stray
/// comment naming a banned crate fails closed, which keeps the
/// gate conservative.
#[cfg_attr(miri, ignore = "scans workspace manifests on host filesystem")]
#[test]
fn cargo_dag_locked() {
    let resolver = repo_resolver();
    let read_manifest = |rel: &str| {
        let path = resolver
            .root()
            .join(rel)
            .expect("manifest joins under repo root");
        resolver
            .read_to_string(&path)
            .expect("manifest reads cleanly")
    };
    let exec_manifest = read_manifest("crates/oxdock-exec/Cargo.toml");
    for banned in ["oxdock-parser", "oxdock_parser"] {
        assert!(
            !exec_manifest.contains(banned),
            "oxdock-exec must never depend on {banned}"
        );
    }
    let binder_manifest = read_manifest("crates/oxdock-binder/Cargo.toml");
    for banned in [
        "oxdock-process",
        "oxdock_process",
        "oxdock-pty",
        "oxdock_pty",
        "oxdock-exec",
        "oxdock_exec",
        "oxdock-core",
        "oxdock_core",
    ] {
        assert!(
            !binder_manifest.contains(banned),
            "oxdock-binder must never depend on {banned}"
        );
    }
    // Transitive closure: direct manifest text misses helper hops
    // (`exec -> helper -> parser`), so walk the resolved
    // `Cargo.lock` package graph. Two parser paths are sanctioned
    // and recorded here: `exec -> oxdock-binder -> parser`
    // (binder consumes parser steps by design while exec never
    // names the parser crate) and the pre-existing `exec ->
    // oxdock-process -> parser` edge (process already depends on
    // the parser today; exec links process for the manager
    // abstraction, never for parsing). Any other direct dep of
    // exec that reaches the parser is a smuggled edge and fails.
    let lock_text = read_manifest("Cargo.lock");
    let lock_graph = parse_lock_graph(&lock_text);
    let exec_direct = lock_graph.get("oxdock-exec").cloned().unwrap_or_default();
    assert!(
        !exec_direct.iter().any(|d| d == "oxdock-parser"),
        "oxdock-exec must never depend on oxdock-parser directly"
    );
    for direct in &exec_direct {
        if direct == "oxdock-binder" || direct == "oxdock-process" {
            continue;
        }
        assert!(
            !lock_reaches(&lock_graph, direct, "oxdock-parser"),
            "oxdock-exec must never reach oxdock-parser outside oxdock-binder (via {direct})"
        );
    }
    for banned in ["oxdock-process", "oxdock-pty", "oxdock-exec", "oxdock-core"] {
        assert!(
            !lock_reaches(&lock_graph, "oxdock-binder", banned),
            "oxdock-binder must never reach {banned} transitively"
        );
    }
}

/// Parse `Cargo.lock` into a package-to-dependencies map. Only
/// `[[package]]` `name` and `dependencies` lines are observed; dep
/// entries reduce to their leading name token (before any version
/// or source suffix), so path and registry edges resolve alike.
fn parse_lock_graph(lock_text: &str) -> BTreeMap<String, Vec<String>> {
    let mut graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut in_deps = false;
    for raw in lock_text.lines() {
        let line = raw.trim();
        if line == "[[package]]" {
            if let Some(name) = current.take() {
                graph.entry(name).or_default();
            }
            in_deps = false;
            continue;
        }
        if let Some(rest) = line.strip_prefix("name = ") {
            let name = rest.trim().trim_matches('"').to_string();
            current = Some(name);
            in_deps = false;
            continue;
        }
        if line.starts_with("dependencies = [") {
            in_deps = true;
            if line.ends_with(']') {
                in_deps = false;
            }
            continue;
        }
        if in_deps {
            if line.starts_with(']') {
                in_deps = false;
                continue;
            }
            let entry = line.trim().trim_matches([',', '"']);
            let dep = entry.split_whitespace().next().unwrap_or("").to_string();
            if !dep.is_empty()
                && let Some(ref name) = current
            {
                graph.entry(name.clone()).or_default().push(dep);
            }
        }
    }
    if let Some(name) = current {
        graph.entry(name).or_default();
    }
    graph
}

/// True when `banned` is reachable from `root` through the lock
/// graph (root itself counts when it equals `banned`).
fn lock_reaches(graph: &BTreeMap<String, Vec<String>>, root: &str, banned: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut stack = vec![root.to_string()];
    while let Some(name) = stack.pop() {
        if name == banned {
            return true;
        }
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some(deps) = graph.get(&name) {
            for dep in deps {
                if !seen.contains(dep) {
                    stack.push(dep.clone());
                }
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Lexer unit tests: Edition 2024 edge cases.
// ---------------------------------------------------------------------------

/// Lifetimes in generic signatures must never trigger char-literal
/// scanning: `<`a, `b, P>` style parameters leave the token stream
/// intact instead of swallowing code to the next lifetime.
#[test]
fn lexer_keeps_lifetimes_out_of_char_scanning() {
    let toks = lex("struct Foo<'a, 'b>(&'a str, &'b [u8]);");
    let idents: Vec<String> = toks
        .iter()
        .filter_map(|(_, t)| match t {
            Tok::Ident(s) => Some(s.clone()),
            _ => None,
        })
        .collect();
    assert!(idents.iter().any(|i| i == "Foo"), "struct name kept");
    assert!(idents.iter().any(|i| i == "str"), "no swallow to 'b");
    assert!(idents.iter().any(|i| i == "u8"), "tail intact");
    assert!(
        !idents.iter().any(|s| s == "a" || s == "b"),
        "lifetimes dropped, not identifiers"
    );
}

/// Raw C and byte strings containing comment and quote bytes scan as
/// single literals without disturbing line counts or tokens.
#[test]
fn lexer_skips_edition_2024_string_forms() {
    let src =
        "let a = b\"// not a comment\";\nlet b = c\"/* none */\";\nlet c = br#\"#\"#;\nfoo();";
    let toks = lex(src);
    assert!(
        !toks
            .iter()
            .any(|(_, t)| matches!(t, Tok::Ident(s) if s == "comment" || s == "none")),
        "string contents never lex"
    );
    let foo_line = toks
        .iter()
        .find_map(|(l, t)| matches!(t, Tok::Ident(s) if s == "foo").then_some(*l));
    assert_eq!(foo_line, Some(4), "line numbers survive literals");

    // Raw strings close only on the exact hash count: interior
    // quotes are content, never code. An even number of interior
    // quotes must not leak string contents as tokens (which would
    // corrupt brace depth), and an odd interior quote must not turn
    // the closing `"#` into a cooked opener that swallows real code.
    let toks = lex("r#\"hello \"execute_steps\" world\"#; fn ok() {}");
    assert!(
        !toks
            .iter()
            .any(|(_, t)| matches!(t, Tok::Ident(s) if s == "execute_steps")),
        "raw interior quotes stay content"
    );
    assert!(
        toks.iter()
            .any(|(_, t)| matches!(t, Tok::Ident(s) if s == "ok")),
        "code after raw string kept"
    );
    let toks = lex("r#\"odd \"quote\"#;\nfn real() { execute_steps(); }");
    let flagged: Vec<usize> = toks
        .iter()
        .filter_map(|(l, t)| matches!(t, Tok::Ident(s) if s == "execute_steps").then_some(*l))
        .collect();
    assert_eq!(
        flagged,
        vec![2],
        "odd interior quote still closes: {flagged:?}"
    );

    // Raw byte and C strings never treat `\` as an escape, so a
    // backslash before an interior quote cannot swallow the closer.
    for src in [
        "br#\"a \\\" b \"c\" d\"#; fn real() { execute_steps(); }",
        "cr#\"a \"b\"\"#; fn real() { execute_steps(); }",
    ] {
        let toks = lex(src);
        assert!(
            toks.iter()
                .any(|(_, t)| matches!(t, Tok::Ident(s) if s == "execute_steps")),
            "raw byte/C closer survives backslash: {src}"
        );
        assert!(
            toks.iter()
                .any(|(_, t)| matches!(t, Tok::Ident(s) if s == "real")),
            "code after raw byte/C string kept: {src}"
        );
    }
    // Zero-hash raw byte strings close at the first quote: the `\"`
    // sequence is a backslash plus the closer, not an escape, so the
    // cooked string that follows cannot merge with the raw opener.
    let toks = lex("br\"foo\\\" + \"bar\"; fn real() { execute_steps(); }");
    assert!(
        toks.iter()
            .any(|(_, t)| matches!(t, Tok::Ident(s) if s == "execute_steps")),
        "zero-hash raw byte string closes before cooked string"
    );
}

/// A malformed cooked string ending in a backslash at EOF ends the
/// literal at the buffer end instead of panicking on an
/// out-of-bounds slice.
#[test]
fn lexer_survives_trailing_backslash_at_eof() {
    let toks = lex("let a = \"foo\\");
    assert!(
        toks.iter()
            .any(|(_, t)| matches!(t, Tok::Ident(s) if s == "let")),
        "tokens before malformed string kept"
    );
}

/// A string literal surfaces as one `Str` token carrying its full
/// source spelling, so audits can pin literal arguments.
#[test]
fn lexer_preserves_string_literal_spelling() {
    let toks = lex("let p = \"../../schemas/oxdock.release.schema.json\";");
    let strings: Vec<&str> = toks
        .iter()
        .filter_map(|(_, t)| match t {
            Tok::Str(s) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        strings,
        vec!["\"../../schemas/oxdock.release.schema.json\""],
        "literal spelling kept: {strings:?}"
    );
}

/// Char and byte-char escapes of every width scan as one literal:
/// `\xNN` hex, `\u{...}`, and multibyte UTF-8 scalars never leak
/// trailing bytes as tokens, and lifetimes still lex as lifetimes.
#[test]
fn lexer_skips_char_escape_and_multibyte_forms() {
    let toks = lex("let a = '\\x1b';\nlet b = b'\\x7f';\nlet c = '—';\nexecute_steps();");
    let flagged: Vec<usize> = toks
        .iter()
        .filter_map(|(l, t)| matches!(t, Tok::Ident(s) if s == "execute_steps").then_some(*l))
        .collect();
    assert_eq!(flagged, vec![4], "char forms swallow nothing: {flagged:?}");
    for name in ["a", "b", "c"] {
        assert!(
            toks.iter()
                .any(|(_, t)| matches!(t, Tok::Ident(s) if s == name)),
            "binding {name} kept"
        );
    }
    // Lifetimes still drop out instead of scanning as chars.
    let toks = lex("fn f<'a>(x: &'a str) { execute_steps(); }");
    assert!(
        !toks
            .iter()
            .any(|(_, t)| matches!(t, Tok::Ident(s) if s == "a")),
        "lifetime dropped"
    );
    assert!(
        toks.iter()
            .any(|(_, t)| matches!(t, Tok::Ident(s) if s == "execute_steps")),
        "code after lifetimes kept"
    );
}

/// Nested block comments hide code exactly, including marker-like
/// tokens that must not trip Audit 2.
#[test]
fn lexer_strips_nested_block_comments() {
    let toks = lex("/* outer /* inner step.scope_enter */ still comment */ foo();");
    assert!(
        !toks
            .iter()
            .any(|(_, t)| matches!(t, Tok::Ident(s) if s == "scope_enter")),
        "commented marker hidden"
    );
    assert!(
        toks.iter()
            .any(|(_, t)| matches!(t, Tok::Ident(s) if s == "foo")),
        "code after comment kept"
    );
}

/// Raw identifiers normalize to their bare spelling, so
/// `oxdock_parser::r#parse_spelling` cannot evade Audit 3.
#[test]
fn lexer_normalizes_raw_identifiers() {
    let toks = lex("oxdock_parser::r#parse_spelling(x);");
    let idents: Vec<String> = toks
        .iter()
        .filter_map(|(_, t)| match t {
            Tok::Ident(s) => Some(s.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        idents,
        vec![
            "oxdock_parser".to_string(),
            "parse_spelling".to_string(),
            "x".to_string()
        ]
    );
}

// ---------------------------------------------------------------------------
// Negative proofs: synthetic bypasses fail, comments pass.
// ---------------------------------------------------------------------------

fn classified(source: &str) -> Vec<CTok> {
    let toks = lex(source);
    classify(&toks, false)
}

/// A novel unexempted file calling `parse_spelling` fails Audit 3.
#[test]
fn audit_rejects_novel_bypass_file() {
    let v = audit_exec_file(
        "bypass_helper.rs",
        &classified("use oxdock_parser::parse_spelling;\nfn f() { parse_spelling(x); }"),
    );
    assert!(
        v.iter().any(|s| s.contains("parse_spelling")),
        "bypass flagged: {v:?}"
    );
}

/// A legacy raw driver name fails Audit 1 even in a new file.
#[test]
fn audit_rejects_legacy_driver() {
    let v = audit_exec_file("bypass_helper.rs", &classified("fn execute_steps() {}"));
    assert!(
        v.iter().any(|s| s.contains("execute_steps")),
        "driver flagged: {v:?}"
    );
}

/// Multi-line member access still resolves: a newline between the
/// receiver, the dot, and the marker cannot split the match.
#[test]
fn audit_rejects_multiline_marker_access() {
    let v = audit_exec_file(
        "handlers.rs",
        &classified("let x = step\n    .scope_enter;"),
    );
    assert!(
        v.iter().any(|s| s.contains("scope_enter")),
        "multiline marker flagged: {v:?}"
    );
}

/// `resolve_tag` in `import.rs` and `mcp.rs` fails Audit 3.
#[test]
fn audit_rejects_resolution_in_banned_places() {
    for rel in ["import.rs", "mcp.rs"] {
        let v = audit_exec_file(rel, &classified("fn f() { resolve_tag(x); }"));
        assert!(
            v.iter().any(|s| s.contains("resolve_tag")),
            "{rel} flagged: {v:?}"
        );
    }
}

/// A raw-identifier spelling bypass fails Audit 3 identically.
#[test]
fn audit_rejects_raw_identifier_bypass() {
    let v = audit_exec_file(
        "handlers.rs",
        &classified("fn f() { oxdock_parser::r#parse_spelling(x); }"),
    );
    assert!(
        v.iter().any(|s| s.contains("parse_spelling")),
        "raw-identifier bypass flagged: {v:?}"
    );
}

/// Multi-segment parser paths fail Audit 2: `oxdock_parser::ast::`
/// is public, so a direct `flat_top_level_steps` call through it
/// compiles with no `use` import and no `ScopeFold` token.
#[test]
fn audit_rejects_multisegment_parser_path_bypass() {
    for src in [
        "fn f(steps: &[Step]) { oxdock_parser::ast::flat_top_level_steps(steps); }",
        "fn f(steps: &[Step]) { ::oxdock_parser::ast::flat_top_level_steps(steps); }",
        "fn f(steps: &[Step]) { oxdock_parser::flat_top_level_steps(steps); }",
        "use oxdock_parser::fold_scope;\nfn f(steps: &[Step]) { fold_scope(steps); }",
    ] {
        let v = audit_exec_file("handlers.rs", &classified(src));
        assert!(
            v.iter()
                .any(|s| s.contains("fold_scope") || s.contains("flat_top_level_steps")),
            "multi-segment bypass flagged: {src} -> {v:?}"
        );
    }
    // The sanctioned wrapper keeps passing.
    let v = audit_exec_file(
        "import.rs",
        &classified("fn f(steps: &[Step]) { super::closure::flat_top_level_steps(steps); }"),
    );
    assert!(v.is_empty(), "closure wrapper stays exempt: {v:?}");
}

/// A workspace-unified `__macro_counts` read fails Audit 2: under
/// feature unification `oxdock-parser/proc-macro-api` compiles in
/// for workspace-wide runs, so this bypass would otherwise build.
#[test]
fn audit_rejects_macro_counts_bypass() {
    let v = audit_exec_file(
        "handlers.rs",
        &classified("fn f(step: &oxdock_parser::Step) { step.scope.__macro_counts(); }"),
    );
    assert!(
        v.iter().any(|s| s.contains("__macro_counts")),
        "macro-counts bypass flagged: {v:?}"
    );
}

/// `__from_macro` in `closure.rs` production spans fails Audit 2;
/// only the fold owner's own test spans may name it.
#[test]
fn audit_rejects_from_macro_in_production_closure() {
    let src = "ScopeMarkers::__from_macro(1, 1)";
    let v = audit_exec_file("closure.rs", &classified(src));
    assert!(
        v.iter().any(|s| s.contains("__from_macro")),
        "production __from_macro flagged: {v:?}"
    );
    let toks = lex(src);
    let v = audit_exec_file("closure.rs", &classify(&toks, true));
    assert!(v.is_empty(), "closure test span stays exempt: {v:?}");
}

/// A turbofished `ExecState::<...>` literal cannot evade Audit 4.
#[test]
fn audit_rejects_turbofished_exec_state_literal() {
    let src = "fn f() { let s = ExecState::<MockProcessManager> { harvest_frames: vec![] }; }";
    let v = audit_exec_file("state.rs", &classified(src));
    assert!(
        v.iter().any(|s| s.contains("harvest")),
        "turbofish literal flagged: {v:?}"
    );
}

/// A parallel `FuncParam` synthesis outside `native.rs` fails the
/// single-owner audit, even for script entries.
#[test]
fn audit_rejects_parallel_func_param_synthesis() {
    let src = "fn f() { let m = super::native::FuncMeta { kind: super::native::FuncKind::Script, params: Some(vec![FuncParam { name: n }]) }; }";
    let v = audit_exec_file("handlers.rs", &classified(src));
    assert!(
        v.iter().any(|s| s.contains("FuncParam")),
        "parallel synthesis flagged: {v:?}"
    );
}

/// A parallel proof-body walker outside `type_binder.rs` fails the
/// single-owner audit.
#[test]
fn audit_rejects_foreign_proof_body_walker() {
    let v = audit_exec_file(
        "handlers.rs",
        &classified("fn f() { collect_proof_bodies_step(x, y, z); }"),
    );
    assert!(
        v.iter().any(|s| s.contains("collect_proof_bodies_step")),
        "foreign walker flagged: {v:?}"
    );
}

/// A harvest frame injected into `ExecState` fails Audit 4.
#[test]
fn audit_rejects_harvest_frame_on_exec_state() {
    let src = "pub struct ExecState<P: ProcessManager> {\n    pub(super) harvest_frames: Vec<HarvestBindings>,\n}";
    let v = audit_exec_file("state.rs", &classified(src));
    assert!(
        v.iter().any(|s| s.contains("harvest")),
        "harvest frame flagged: {v:?}"
    );
}

/// A stale allowlist entry (zero occurrences) fails Audit 3, so dead
/// exemptions cannot linger as future backdoors.
#[test]
fn audit_rejects_stale_allowlist_entry() {
    let v = audit_exec_file("typing.rs", &classified("fn f() {}"));
    assert!(
        v.iter().any(|s| s.contains("stale allowlist")),
        "stale entry flagged: {v:?}"
    );
}

/// Positive control: comments mentioning banned tokens pass cleanly.
#[test]
fn audit_accepts_comments_mentioning_banned_tokens() {
    let src = "// scope_enter, resolve_tag, and AliasTargets are discussed here\nfn f() {}";
    let v = audit_exec_file("handlers.rs", &classified(src));
    assert!(v.is_empty(), "comments pass: {v:?}");
}

/// The sealed lock embed stays exempt in `sealed_schemas.rs` only:
/// the exact `const *_SCHEMA_LOCK` shape with a lock path.
#[test]
fn audit_accepts_sealed_lock_include_only_in_sealed_schemas() {
    let src = "const RELEASE_SCHEMA_LOCK: &str = \
               include_str!(\"../../schemas/oxdock.release.schema.json\");";
    let v = audit_exec_file("sealed_schemas.rs", &classified(src));
    assert!(v.is_empty(), "sealed lock embed passes: {v:?}");
    // `&'static str` spells the same token shape: lifetimes lex away.
    let src = "const RELEASE_SCHEMA_LOCK: &'static str = \
               include_str!(\"../../schemas/oxdock.release.schema.json\");";
    let v = audit_exec_file("sealed_schemas.rs", &classified(src));
    assert!(v.is_empty(), "'static lock embed passes: {v:?}");
    let v = audit_exec_file("handlers.rs", &classified(src));
    assert!(
        v.iter().any(|s| s.contains("include_str")),
        "same embed elsewhere flagged: {v:?}"
    );
}

/// Several sealed schemas embed their locks side by side: every
/// site matching the exact shape passes on its own.
#[test]
fn audit_accepts_multiple_sealed_lock_includes() {
    let src = "const RELEASE_SCHEMA_LOCK: &str = \
               include_str!(\"../../schemas/oxdock.release.schema.json\");\n\
               const SECOND_SCHEMA_LOCK: &str = \
               include_str!(\"../../schemas/oxdock.second.schema.json\");";
    let v = audit_exec_file("sealed_schemas.rs", &classified(src));
    assert!(v.is_empty(), "multiple lock embeds pass: {v:?}");
}

/// Any `include_str` in `sealed_schemas.rs` beyond the exact lock
/// shape fails Audit 1: a non-`const` binding, a path outside
/// `../../schemas/*.schema.json`, an escape or backslash traversal
/// in the path stem, a name whose `_SCHEMA_LOCK` prefix is not
/// SCREAMING_SNAKE_CASE, a qualified or aliased spelling, a
/// method chain, or a missing terminator.
#[test]
fn audit_rejects_include_str_beyond_the_sealed_lock_shape() {
    for src in [
        "fn f() { let s = include_str!(\"fixture.json\"); }",
        "const X_SCHEMA_LOCK: &str = include_str!(\"../../Cargo.toml\");",
        "const X_SCHEMA_LOCK: &str = include_str!(\"schemas/x.schema.json\");",
        "const X_SCHEMA_LOCK: &str = include_str!(\"../../schemas/x.json\");",
        "const X_SCHEMA_LOCK: &str = \
         include_str!(\"../../schemas/nested/x.schema.json\");",
        "const X_SCHEMA_LOCK: &str = \
         include_str!(\"../../schemas/\\x2e\\x2e\\x2fx.schema.json\");",
        "const X_SCHEMA_LOCK: &str = \
         include_str!(\"../../schemas/\\u{2e}\\u{2e}\\u{2f}out.schema.json\");",
        "const X_SCHEMA_LOCK: &str = \
         include_str!(\"../../schemas/..\\\\x.schema.json\");",
        "const OTHER: &str = include_str!(\"../../schemas/x.schema.json\");",
        "const _SCHEMA_LOCK: &str = include_str!(\"../../schemas/x.schema.json\");",
        "const foo_SCHEMA_LOCK: &str = include_str!(\"../../schemas/x.schema.json\");",
        "const ___SCHEMA_LOCK: &str = include_str!(\"../../schemas/x.schema.json\");",
        "const X_SCHEMA_LOCK: &str = std::include_str!(\"../../schemas/x.schema.json\");",
        "use std::include_str as my_include;",
        "macro_rules! lock { () => { include_str!(\"../../schemas/x.schema.json\") } }",
        "const X_SCHEMA_LOCK: &str = \
         include_str!(\"../../schemas/x.schema.json\").trim_ascii();",
        "const X_SCHEMA_LOCK: &str = include_str!(\"../../schemas/x.schema.json\")",
    ] {
        let v = audit_exec_file("sealed_schemas.rs", &classified(src));
        assert!(
            v.iter().any(|s| s.contains("include_str")),
            "off-shape include flagged: {src} -> {v:?}"
        );
    }
    // One exact embed does not license a second off-shape site.
    let src = "const X_SCHEMA_LOCK: &str = \
               include_str!(\"../../schemas/x.schema.json\");\n\
               fn f() { let s = include_str!(\"../../Cargo.toml\"); }";
    let v = audit_exec_file("sealed_schemas.rs", &classified(src));
    assert!(
        v.iter().any(|s| s.contains("include_str")),
        "second off-shape include flagged: {v:?}"
    );
}

/// The sealed exemption is `include_str`-only: the other
/// inclusion macros stay banned in `sealed_schemas.rs` too,
/// so no sibling spelling rides the lock shape in.
#[test]
fn audit_rejects_other_inclusion_macros_in_sealed_schemas() {
    for (src, needle) in [
        (
            "const X_SCHEMA_LOCK: &str = include_bytes!(\"../../schemas/x.schema.json\");",
            "include_bytes",
        ),
        ("fn f() { include!(\"x.rs\"); }", "include"),
    ] {
        let v = audit_exec_file("sealed_schemas.rs", &classified(src));
        assert!(
            v.iter().any(|s| s.contains(needle)),
            "{needle} flagged in sealed_schemas.rs: {src} -> {v:?}"
        );
    }
}
