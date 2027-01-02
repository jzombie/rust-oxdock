//! Static type tags: spelling machinery over the `oxdock-types` vocabulary.
//!
//! The tag vocabulary (`TypeTag`, `Field`, shape checks, structural
//! rendering) lives in [`oxdock_types::tag`]; this module keeps the
//! spelling parser (`Spelled`, `parse_spelling`, `canonicalize_spelling`)
//! and re-exports the vocabulary so existing `oxdock_parser::tag`
//! paths keep compiling.

pub use oxdock_types::tag::{
    ALIAS_KEYWORD, ANY_TAG, ANY_TYPE_NAME, BOOL_TYPE_NAME, DURATION_TYPE_NAME, FLOAT_TYPE_NAME,
    Field, HANDLE_TYPE_NAME, INT_TYPE_NAME, LIST_TAG, LIST_TYPE_NAME, MAP_TAG, MAP_TYPE_NAME,
    MAX_GENERIC_DEPTH, PATH_TYPE_NAME, PERMIT_TYPE_NAME, PIPE_TYPE_NAME, REST_MARKER,
    SEMAPHORE_TYPE_NAME, STRING_TYPE_NAME, TypeTag, VOID_TYPE_NAME, check_value, check_value_at,
    render_default_value, render_literal_member, render_structural,
};
pub use oxdock_types::union_tag;

use oxdock_diagnostics::Diagnostic;
use oxdock_types::{MODULE_SEPARATOR, Value};

use crate::diagnostics as dsl_diag;

/// One parsed type spelling: a bare name, a double-quoted string
/// literal (one member of a literal union), a generic application
/// with positional (`LIST<MAP>`) or named (`MAP<name: STRING>`)
/// arguments, or a union (`STRING|PIPE`) of sibling shapes. A named
/// field with a `?` suffix is optional
/// (`MAP<permit?: PERMIT>`), and a trailing `...` argument permits
/// extra record fields (`MAP<name: STRING, ...>`): `allow_extra`
/// records the marker, and resolution decides which heads may carry
/// it. Arity and shape enforce at resolution, never here: `LIST<A, B>`
/// and `STRING<INT>` parse and fail later naming the rule each breaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spelled {
    Named(String),
    /// One double-quoted string literal: a member of a literal union
    /// (`"full" | "prose"`), or a singleton set on its own. Resolution
    /// owns the rule that literal members only union with literals
    /// or `STRING`.
    Literal(String),
    Generic {
        name: String,
        args: Vec<SpelledField>,
        allow_extra: bool,
    },
    Union(Vec<Spelled>),
}

/// One generic argument: a bare type or a named (possibly optional)
/// record field carrying its nested spelling, optional `ALIAS`
/// alternate flag spelling, and optional `= literal` default.
/// Defaults are plain data here and become Values where the
/// alias resolves, so spellings stay total and comparable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpelledField {
    pub name: Option<String>,
    pub optional: bool,
    pub ty: Spelled,
    pub alias: Option<String>,
    pub default: Option<SpelledDefault>,
}

/// One field default literal (`= 2`, `= "hi"`): integers, floats
/// (stored as bits, since floats are not `Eq`), booleans, and
/// double-quoted strings using the DSL string escapes. Plain data by design:
/// resolution materializes the Value and checks it against the
/// field type, so an ill-typed default fails naming the alias.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpelledDefault {
    Str(String),
    Int(i64),
    Float(u64),
    Bool(bool),
}

impl SpelledDefault {
    /// Materialize the literal as a runtime word. Infallible by
    /// construction: parsing validates, resolution converts.
    pub fn to_value(&self) -> Value {
        match self {
            SpelledDefault::Str(s) => Value::string(s.clone()),
            SpelledDefault::Int(n) => Value::int(*n),
            SpelledDefault::Float(bits) => Value::float(f64::from_bits(*bits)),
            SpelledDefault::Bool(b) => Value::bool(*b),
        }
    }

    /// Canonical literal text: integers and booleans verbatim,
    /// floats through `Debug` (shortest round-trip, always a
    /// decimal point), strings double-quoted.
    pub fn render(&self) -> String {
        match self {
            SpelledDefault::Str(s) => render_literal_member(s),
            SpelledDefault::Int(n) => format!("{n}"),
            SpelledDefault::Float(bits) => format!("{:?}", f64::from_bits(*bits)),
            SpelledDefault::Bool(b) => format!("{b}"),
        }
    }
}

/// Canonical spelling: exactly the structural representation
/// (`MAP<name: STRING, age: INT>`), so stored declarations, intern
/// keys, alias targets, and rendered signatures are one form, never
/// two. Any input spacing parses to the same shape and renders to
/// this form, which keeps every parse pathway in agreement.
/// Malformed input passes through trimmed for the resolver to
/// reject by name.
pub fn canonicalize_spelling(s: &str) -> String {
    match parse_spelling(s) {
        Ok(spelled) => render_spelled(&spelled),
        Err(_) => s.trim().to_string(),
    }
}

/// Render one parsed spelling in canonical form: `LIST<MAP>`,
/// `MAP<name: STRING, age: INT>`, `STRING|PIPE`. Deterministic by
/// construction, so equal shapes share intern entries.
pub fn render_spelled(spelled: &Spelled) -> String {
    match spelled {
        Spelled::Named(name) => name.clone(),
        Spelled::Literal(literal) => render_literal_member(literal),
        Spelled::Union(members) => {
            // Adjacent literal alternatives space the pipe; every
            // other join stays compact (`STRING|PIPE`, and the pipe
            // beside `NULL` in a nullable set). This matches the
            // tag constructor's spelling, where a merged literal
            // set renders spaced inside the compact union join, so
            // rendered tags and canonical spellings agree.
            let mut rendered = String::new();
            for (index, member) in members.iter().enumerate() {
                let spaced = index > 0
                    && matches!(member, Spelled::Literal(_))
                    && matches!(members[index - 1], Spelled::Literal(_));
                if index > 0 {
                    rendered.push_str(if spaced { " | " } else { "|" });
                }
                rendered.push_str(&render_spelled(member));
            }
            rendered
        }
        Spelled::Generic {
            name,
            args,
            allow_extra,
        } => {
            let mut rendered: Vec<String> = args
                .iter()
                .map(|field| match &field.name {
                    Some(field_name) => format!(
                        "{}{}: {}{}{}",
                        field_name,
                        if field.optional { "?" } else { "" },
                        render_spelled(&field.ty),
                        field
                            .alias
                            .as_ref()
                            .map(|a| format!(" {ALIAS_KEYWORD} {a}"))
                            .unwrap_or_default(),
                        field
                            .default
                            .as_ref()
                            .map(|d| format!(" = {}", d.render()))
                            .unwrap_or_default(),
                    ),
                    None => render_spelled(&field.ty),
                })
                .collect();
            if *allow_extra {
                rendered.push(REST_MARKER.to_string());
            }
            format!("{name}<{}>", rendered.join(", "))
        }
    }
}

/// Parse a spelling into its shape. Hand-rolled descent: the
/// grammar guarantees shape for parser strings, this keeps the
/// public resolution API safe for direct callers. Whitespace strips
/// quote-aware (double-quoted default strings keep their spaces);
/// any other spaced form parses.
pub fn parse_spelling(s: &str) -> Result<Spelled, Diagnostic> {
    let text: String = strip_spelling_whitespace(s);
    let (spelled, rest) = parse_spelled_one(&text, 0)?;
    if !rest.is_empty() {
        return Err(dsl_diag::spelling_trailing_text(
            &dsl_diag::decode_spelling_fragment(rest),
        ));
    }
    Ok(spelled)
}

/// Decode a mid-parse fragment for user output: the transient
/// [`WS_SENTINEL`] boundary becomes a space, so no internal encoding
/// ever reaches a [`Diagnostic`]. Single owner for the decode rule.
fn decode_spelling_fragment(raw: &str) -> String {
    dsl_diag::decode_spelling_fragment(raw)
}

/// Boundary marker surviving whitespace stripping: records where
/// whitespace separated two word characters, so keywords fused by
/// stripping stay distinguishable (`BOOL ALIAS help` keeps its
/// boundaries while `FLAG_ALIAS` never gains one). Never valid in
/// spellings; matched transiently mid-parse only.
pub(crate) const WS_SENTINEL: char = '\u{1f}';

/// Word characters for boundary tracking: ASCII alphanumerics plus
/// underscore, matching field, type, and alias name shapes.
fn is_spelling_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

/// Strip whitespace outside double-quoted default strings: quoted
/// regions keep their bytes verbatim, everything else drops gaps,
/// except a [`WS_SENTINEL`] is left where whitespace separated two
/// word characters so later stages still see the boundary.
/// Escape pairs inside quotes are atomic (`\"` never toggles), so a
/// quoted member containing a quote or backslash survives stripping
/// byte for byte until the literal parser decodes it.
fn strip_spelling_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut quoted = false;
    let mut pending_space = false;
    let mut prev_word = false;
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted && ch == '\\' {
            out.push(ch);
            if let Some(next) = chars.next() {
                out.push(next);
            }
            prev_word = false;
            continue;
        }
        if ch == '"' {
            pending_space = false;
            out.push(ch);
            quoted = !quoted;
            prev_word = false;
            continue;
        }
        if !quoted && ch.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && prev_word && !quoted && is_spelling_word_char(ch) {
            out.push(WS_SENTINEL);
        }
        pending_space = false;
        out.push(ch);
        prev_word = !quoted && is_spelling_word_char(ch);
    }
    out
}

fn parse_spelled_one(text: &str, depth: usize) -> Result<(Spelled, &str), Diagnostic> {
    let (first, mut rest) = parse_spelled_shape(text, depth)?;
    if !rest.starts_with('|') {
        return Ok((first, rest));
    }
    // Union tail: `A|B|C` accumulates sibling shapes at any level, so
    // unions combine inside generic arguments as well as at top
    // level. Members share the depth budget (siblings, not nesting);
    // every piece consumes input, so the loop always terminates.
    let mut members = vec![first];
    while let Some(tail) = rest.strip_prefix('|') {
        let (next, after) = parse_spelled_shape(tail, depth)?;
        members.push(next);
        rest = after;
    }
    Ok((Spelled::Union(members), rest))
}

fn parse_spelled_shape(text: &str, depth: usize) -> Result<(Spelled, &str), Diagnostic> {
    if depth > MAX_GENERIC_DEPTH {
        return Err(dsl_diag::spelling_max_depth(
            MAX_GENERIC_DEPTH,
            &decode_spelling_fragment(text),
        ));
    }
    let mut chars = text.char_indices();
    let Some((_, first)) = chars.next() else {
        return Err(dsl_diag::spelling_expected_type_name());
    };
    // String literal member: the shared default-literal parser owns
    // the quoted shape, so union tails and generic arguments read
    // literals exactly like field defaults do.
    if first == '"' {
        let (lit, rest) = parse_spelled_literal(text)?;
        return match lit {
            SpelledDefault::Str(member) => Ok((Spelled::Literal(member), rest)),
            _ => Err(dsl_diag::spelling_expected_literal(
                &decode_spelling_fragment(text),
            )),
        };
    }
    if !first.is_ascii_uppercase() {
        return Err(dsl_diag::spelling_expected_uppercase(&first.to_string()));
    }
    let mut end = first.len_utf8();
    for (idx, ch) in chars {
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_' {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    let (first_name, mut rest) = text.split_at(end);
    let mut owned = first_name.to_string();
    // Qualified `ALIAS::NAME` refs: the alias and base are both
    // uppercase words; the spelling stores the joined form so
    // per-unit resolution can split it without re-parsing.
    if let Some(after_colons) = rest.strip_prefix(MODULE_SEPARATOR) {
        let mut tail_chars = after_colons.char_indices();
        let Some((_, tail_first)) = tail_chars.next() else {
            return Err(dsl_diag::spelling_expected_type_name());
        };
        if !tail_first.is_ascii_uppercase() {
            return Err(dsl_diag::spelling_expected_uppercase(
                &tail_first.to_string(),
            ));
        }
        let mut tail_end = tail_first.len_utf8();
        for (idx, ch) in tail_chars {
            if ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_' {
                tail_end = idx + ch.len_utf8();
            } else {
                break;
            }
        }
        let (tail_name, tail_rest) = after_colons.split_at(tail_end);
        owned = format!("{owned}{MODULE_SEPARATOR}{tail_name}");
        rest = tail_rest;
    }
    let name = owned;
    if !rest.starts_with('<') {
        return Ok((Spelled::Named(name), rest));
    }
    rest = &rest[1..];
    let mut args = Vec::new();
    let mut allow_extra = false;
    loop {
        // Trailing `...` marker: where a field would start, the marker
        // claims the rest of the spelling. Anything but `>` after it
        // fails here naming the rule (the spelling parser owns the
        // marker position, like duplicate `ALIAS` below); which heads
        // may carry it enforces at resolution.
        if let Some(after_rest) = rest.strip_prefix(REST_MARKER) {
            allow_extra = true;
            if let Some(tail) = after_rest.strip_prefix('>') {
                rest = tail;
                break;
            }
            return Err(dsl_diag::spelling_rest_not_trailing(
                &decode_spelling_fragment(after_rest),
            ));
        }
        let (field_name, optional, after_name) = parse_spelled_field_name(rest);
        let (arg, after_arg) = parse_spelled_one(after_name, depth + 1)?;
        let (alias, after_alias) = parse_spelled_alias(after_arg)?;
        // Aliases ride named MAP fields only: bare arguments never
        // carry an alternate spelling.
        if alias.is_some() && field_name.is_none() {
            return Err(dsl_diag::alias_needs_field(&decode_spelling_fragment(rest)));
        }
        // Second ALIAS on the same field: the spelling parser owns
        // arity, so decode both names and fail here naming the rule.
        // The token skipper in `parser.rs` never restates this.
        if let Some(second) = peek_second_alias(after_alias) {
            let field = field_name.as_deref().unwrap_or("<bare>");
            let first = alias.as_deref().unwrap_or("<unknown>");
            return Err(dsl_diag::alias_duplicate_on_field(field, first, &second));
        }
        let (default, after_default) = parse_spelled_default(after_alias)?;
        args.push(SpelledField {
            name: field_name,
            optional,
            ty: arg,
            alias,
            default,
        });
        rest = after_default;
        if let Some(tail) = rest.strip_prefix(',') {
            rest = tail;
            continue;
        }
        if let Some(tail) = rest.strip_prefix('>') {
            rest = tail;
            break;
        }
        return Err(dsl_diag::spelling_expected_delimiter(
            &decode_spelling_fragment(rest),
        ));
    }
    Ok((
        Spelled::Generic {
            name,
            args,
            allow_extra,
        },
        rest,
    ))
}

/// Peek for a second `ALIAS name` after a first alias: returns the
/// decoded second name when the keyword follows. Single owner for the
/// duplicate-`ALIAS` rule alongside [`parse_spelled_alias`]. Bounded:
/// only the next token up to `,`, `>`, `=`, or a word boundary is
/// reported, never the unparsed remainder.
fn peek_second_alias(after: &str) -> Option<String> {
    let text = after.strip_prefix(WS_SENTINEL).unwrap_or(after);
    let after_keyword = text.strip_prefix(ALIAS_KEYWORD)?;
    let after_keyword = after_keyword
        .strip_prefix(WS_SENTINEL)
        .unwrap_or(after_keyword);
    if after_keyword.is_empty() {
        return Some("<missing>".to_string());
    }
    let mut end = 0usize;
    for (idx, ch) in after_keyword.char_indices() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if end == 0 {
        let token: String = after_keyword
            .chars()
            .take_while(|c| {
                !matches!(c, ',' | '>' | '=') && *c != WS_SENTINEL && !c.is_whitespace()
            })
            .collect();
        if token.is_empty() {
            return Some("<invalid>".to_string());
        }
        return Some(dsl_diag::decode_spelling_fragment(&token));
    }
    Some(after_keyword[..end].to_string())
}

/// Optional `field:` or `field?:` prefix of one generic argument. A
/// lowercase-initial name (mixed case allowed: external keys such as
/// `schemaVersion` stay typable) followed by an optional `?` and `:`
/// claims the prefix (recording optionality); anything else leaves
/// the text untouched for the bare-argument path.
fn parse_spelled_field_name(text: &str) -> (Option<String>, bool, &str) {
    let mut chars = text.char_indices();
    let Some((_, first)) = chars.next() else {
        return (None, false, text);
    };
    if !first.is_ascii_lowercase() {
        return (None, false, text);
    };
    let mut end = first.len_utf8();
    for (idx, ch) in chars {
        if ch.is_ascii_lowercase() || ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_' {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    let (candidate, rest) = text.split_at(end);
    let (optional, rest) = match rest.strip_prefix('?') {
        Some(after) => (true, after),
        None => (false, rest),
    };
    match rest.strip_prefix(':') {
        Some(after) => (Some(candidate.to_string()), optional, after),
        None => (None, false, text),
    }
}

/// Optional `ALIAS name` after a field type: one alternate CLI
/// spelling for `TYPE FLAGS` fields. Whitespace stripping leaves a
/// [`WS_SENTINEL`] boundary around a separately-written keyword, so
/// `BOOL ALIAS help` arrives splittable while `FLAG_ALIAS` never
/// does; lowercase alias names keep the same shape as field names.
/// No `ALIAS` means no alternate spelling.
fn parse_spelled_alias(text: &str) -> Result<(Option<String>, &str), Diagnostic> {
    let text = text.strip_prefix(WS_SENTINEL).unwrap_or(text);
    let Some(after_keyword) = text.strip_prefix(ALIAS_KEYWORD) else {
        return Ok((None, text));
    };
    let after_keyword = after_keyword
        .strip_prefix(WS_SENTINEL)
        .unwrap_or(after_keyword);
    if after_keyword.is_empty() {
        return Err(dsl_diag::alias_needs_name());
    }
    let mut chars = after_keyword.char_indices();
    let Some((_, first)) = chars.next() else {
        return Err(dsl_diag::alias_needs_name());
    };
    if !first.is_ascii_lowercase() {
        if !first.is_ascii_alphabetic() {
            return Err(dsl_diag::alias_needs_name());
        }
        return Err(dsl_diag::alias_name_lowercase(
            &first.to_string(),
            &decode_spelling_fragment(after_keyword),
        ));
    }
    let mut end = first.len_utf8();
    for (idx, ch) in chars {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    let (alias, rest) = after_keyword.split_at(end);
    if alias.is_empty() {
        return Err(dsl_diag::alias_needs_name());
    }
    Ok((Some(alias.to_string()), rest))
}

/// Optional `= literal` default after a field type: integers
/// (optional `-`), decimals, `true`/`false`, or a double-quoted
/// string with DSL escapes. No `=` means no default. Anything else
/// fails naming the position, so malformed defaults never parse as
/// a longer type.
fn parse_spelled_default(text: &str) -> Result<(Option<SpelledDefault>, &str), Diagnostic> {
    let Some(after_eq) = text.strip_prefix('=') else {
        return Ok((None, text));
    };
    let (lit, rest) = parse_spelled_literal(after_eq)?;
    Ok((Some(lit), rest))
}

/// One default literal: the single owner for default spellings, so
/// resolution and rendering agree on what parses. Trailing boundary
/// checks belong to the caller: anything but `,` or `>` after the
/// literal fails there naming the remainder. Quoted bodies decode
/// through the DSL template unescaper (the runtime flavor), the
/// exact inverse of [`render_literal_member`], so every rendered
/// spelling reparses to the member it names.
fn parse_spelled_literal(text: &str) -> Result<(SpelledDefault, &str), Diagnostic> {
    if let Some(after) = text.strip_prefix('"') {
        // Scan the raw body first: escape pairs stay intact so the
        // shared unescaper below owns every decode rule.
        let mut raw = String::new();
        let mut chars = after.char_indices();
        while let Some((idx, ch)) = chars.next() {
            match ch {
                '"' => {
                    let mut body = String::with_capacity(raw.len());
                    crate::template::push_unescaped_template_text(&mut body, &raw);
                    return Ok((SpelledDefault::Str(body), &after[idx + 1..]));
                }
                '\\' => {
                    raw.push(ch);
                    if let Some((_, next)) = chars.next() {
                        raw.push(next);
                    }
                }
                _ => raw.push(ch),
            }
        }
        return Err(dsl_diag::spelling_unterminated_string(
            &decode_spelling_fragment(text),
        ));
    }
    if let Some(rest) = text.strip_prefix("true") {
        return Ok((SpelledDefault::Bool(true), rest));
    }
    if let Some(rest) = text.strip_prefix("false") {
        return Ok((SpelledDefault::Bool(false), rest));
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    if bytes.first() == Some(&b'-') {
        i += 1;
    }
    let mut is_float = false;
    // Leading-dot floats (`-.5`, `.5`) carry no integer digits: the
    // dot plus fraction digits is the whole literal.
    if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(|b| b.is_ascii_digit()) {
        is_float = true;
        i += 1;
        while bytes.get(i).is_some_and(|b| b.is_ascii_digit()) {
            i += 1;
        }
    } else {
        let int_start = i;
        while bytes.get(i).is_some_and(|b| b.is_ascii_digit()) {
            i += 1;
        }
        if i == int_start {
            return Err(dsl_diag::spelling_expected_literal(
                &decode_spelling_fragment(text),
            ));
        }
        if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(|b| b.is_ascii_digit()) {
            is_float = true;
            i += 1;
            while bytes.get(i).is_some_and(|b| b.is_ascii_digit()) {
                i += 1;
            }
        }
    }
    let (num, rest) = text.split_at(i);
    if is_float {
        match num.parse::<f64>() {
            Ok(f) if f.is_finite() => Ok((SpelledDefault::Float(f.to_bits()), rest)),
            _ => Err(dsl_diag::spelling_invalid_float(&decode_spelling_fragment(
                num,
            ))),
        }
    } else {
        match num.parse::<i64>() {
            Ok(n) => Ok((SpelledDefault::Int(n), rest)),
            Err(_) => Err(dsl_diag::spelling_invalid_int(&decode_spelling_fragment(
                num,
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    fn map(entries: &[(&str, Value)]) -> Value {
        Value::map(
            entries
                .iter()
                .map(|(k, v)| ((*k).to_string(), v.clone()))
                .collect::<BTreeMap<_, _>>(),
        )
    }

    #[test]
    fn builtin_round_trips_through_names() {
        for name in [
            "STRING",
            "INT",
            "FLOAT",
            "BOOL",
            "LIST",
            "MAP",
            "PIPE",
            "HANDLE",
            "DURATION",
            "PATH",
            "SEMAPHORE",
            "PERMIT",
        ] {
            let tag = TypeTag::builtin(name).expect("builtin");
            assert_eq!(tag.name(), name);
        }
        assert!(TypeTag::builtin("NOPE").is_none());
        assert!(TypeTag::builtin("string").is_none());
    }

    #[test]
    fn scalars_conform_by_discriminant() {
        assert!(check_value(&TypeTag::String, &Value::string("x".to_string())).is_ok());
        assert!(check_value(&TypeTag::Int, &Value::int(1)).is_ok());
        assert!(check_value(&TypeTag::String, &Value::int(1)).is_err());
        // No cross coercion here: 3.0 is FLOAT, not INT.
        assert!(check_value(&TypeTag::Int, &Value::float(3.0)).is_err());
    }

    #[test]
    fn record_rejects_missing_and_extra_fields() {
        let fields: Arc<[Field]> = Arc::from([
            Field {
                name: "a".to_string(),
                ty: TypeTag::String,
                docs: "",
                optional: false,
                default: None,

                alias: None,
            },
            Field {
                name: "b".to_string(),
                ty: TypeTag::Int,
                docs: "",
                optional: false,
                default: None,

                alias: None,
            },
        ]);
        let tag = TypeTag::Record(fields, false);
        let good = map(&[("a", Value::string("x".to_string())), ("b", Value::int(1))]);
        assert!(check_value(&tag, &good).is_ok());
        let missing = map(&[("a", Value::string("x".to_string()))]);
        let err = check_value(&tag, &missing).expect_err("missing must fail");
        assert!(format!("{err:#}").contains('b'), "names the field: {err:#}");
        let extra = map(&[
            ("a", Value::string("x".to_string())),
            ("b", Value::int(1)),
            ("c", Value::int(2)),
        ]);
        let err = check_value(&tag, &extra).expect_err("extra must fail");
        assert!(format!("{err:#}").contains('c'), "names the field: {err:#}");
        let mistyped = map(&[
            ("a", Value::string("x".to_string())),
            ("b", Value::string("nope".to_string())),
        ]);
        assert!(check_value(&tag, &mistyped).is_err());
    }

    #[test]
    fn record_open_allows_extra_fields_and_keeps_optional_rules() {
        // The trailing `...` marker permits extra keys unchecked while
        // pinned rules stay exact: required fields must be present and
        // well-typed, optional fields validate only when present.
        let field = |name: &str, ty: TypeTag, optional: bool| Field {
            name: name.to_string(),
            ty,
            docs: "",
            optional,
            default: None,
            alias: None,
        };
        let tag = TypeTag::Record(
            Arc::from([
                field("a", TypeTag::String, false),
                field("b", TypeTag::Int, true),
            ]),
            true,
        );
        assert!(tag.allows_extra_fields());
        assert_eq!(render_structural(&tag), "MAP<a: STRING, b?: INT, ...>");
        let exact = map(&[("a", Value::string("x".to_string()))]);
        assert!(check_value(&tag, &exact).is_ok(), "pinned only must pass");
        let extra = map(&[
            ("a", Value::string("x".to_string())),
            ("b", Value::int(1)),
            ("c", Value::int(2)),
            ("d", Value::bool(true)),
        ]);
        assert!(
            check_value(&tag, &extra).is_ok(),
            "extras must pass: {extra:?}"
        );
        let missing_required = map(&[("b", Value::int(1)), ("c", Value::int(2))]);
        let err = check_value(&tag, &missing_required).expect_err("missing must fail");
        assert!(format!("{err:#}").contains('a'), "names the field: {err:#}");
        let mistyped_pinned = map(&[("a", Value::int(1)), ("c", Value::int(2))]);
        assert!(check_value(&tag, &mistyped_pinned).is_err());
        let mistyped_optional = map(&[
            ("a", Value::string("x".to_string())),
            ("b", Value::string("nope".to_string())),
        ]);
        assert!(check_value(&tag, &mistyped_optional).is_err());
        // The closed twin with identical fields still rejects extras.
        let closed = TypeTag::Record(
            Arc::from([
                field("a", TypeTag::String, false),
                field("b", TypeTag::Int, true),
            ]),
            false,
        );
        assert!(!closed.allows_extra_fields());
        assert!(check_value(&closed, &extra).is_err());
    }

    #[test]
    fn record_optional_fields_may_be_absent() {
        // Optional fields validate when present and pass when absent;
        // required fields and extra keys still fail exactly.
        let fields: Arc<[Field]> = Arc::from([
            Field {
                name: "held".to_string(),
                ty: TypeTag::Int,
                docs: "",
                optional: false,
                default: None,

                alias: None,
            },
            Field {
                name: "permit".to_string(),
                ty: TypeTag::String,
                docs: "",
                optional: true,
                default: None,

                alias: None,
            },
        ]);
        let tag = TypeTag::Record(fields, false);
        let full = map(&[
            ("held", Value::int(1)),
            ("permit", Value::string("p".to_string())),
        ]);
        assert!(check_value(&tag, &full).is_ok());
        let missing_optional = map(&[("held", Value::int(0))]);
        assert!(check_value(&tag, &missing_optional).is_ok());
        let missing_required = map(&[("permit", Value::string("p".to_string()))]);
        let err = check_value(&tag, &missing_required).expect_err("missing required must fail");
        assert!(
            format!("{err:#}").contains("held"),
            "names the field: {err:#}"
        );
        let mistyped_optional = map(&[("held", Value::int(1)), ("permit", Value::int(2))]);
        assert!(check_value(&tag, &mistyped_optional).is_err());
    }

    #[test]
    fn list_of_checks_elements_with_index() {
        let tag = TypeTag::ListOf(Arc::new(TypeTag::Int));
        let good = Value::list(vec![Value::int(1), Value::int(2)]);
        assert!(check_value(&tag, &good).is_ok());
        let bad = Value::list(vec![Value::int(1), Value::string("x".to_string())]);
        let err = check_value(&tag, &bad).expect_err("bad element must fail");
        assert!(
            format!("{err:#}").contains("[1]"),
            "names the index: {err:#}"
        );
    }

    #[test]
    fn canonicalization_unifies_input_spacing() {
        // Every spaced form lands on the structural representation:
        // the stored, keyed, and rendered form is one form.
        assert_eq!(canonicalize_spelling("LIST<MAP>"), "LIST<MAP>");
        assert_eq!(canonicalize_spelling("LIST< MAP >"), "LIST<MAP>");
        assert_eq!(
            canonicalize_spelling("MAP<name:STRING,age:INT>"),
            "MAP<name: STRING, age: INT>"
        );
        assert_eq!(
            canonicalize_spelling("MAP<name : STRING>"),
            "MAP<name: STRING>"
        );
    }

    #[test]
    fn spellings_parse_to_shapes() {
        assert_eq!(
            parse_spelling("LIST<MAP>").expect("parses"),
            Spelled::Generic {
                name: "LIST".to_string(),
                args: vec![SpelledField {
                    name: None,
                    optional: false,
                    ty: Spelled::Named("MAP".to_string()),
                    default: None,

                    alias: None,
                }],
                allow_extra: false,
            }
        );
        assert_eq!(
            parse_spelling("MAP<name: STRING>").expect("parses"),
            Spelled::Generic {
                name: "MAP".to_string(),
                args: vec![SpelledField {
                    name: Some("name".to_string()),
                    optional: false,
                    ty: Spelled::Named("STRING".to_string()),
                    default: None,

                    alias: None,
                }],
                allow_extra: false,
            }
        );
        // Arity violations parse; resolution rejects them naming
        // the rule (`LIST` arity, `MAP` bare fields).
        assert!(parse_spelling("LIST<A, B>").is_ok());
        assert!(parse_spelling("MAP<STRING>").is_ok());
    }

    #[test]
    fn optional_field_spelling_parses_and_renders() {
        // A `?` suffix marks one field optional: it parses into the
        // flag, canonicalizes with the mark, and renders back.
        assert_eq!(
            parse_spelling("MAP<permit?: PERMIT>").expect("parses"),
            Spelled::Generic {
                name: "MAP".to_string(),
                args: vec![SpelledField {
                    name: Some("permit".to_string()),
                    optional: true,
                    ty: Spelled::Named("PERMIT".to_string()),
                    default: None,

                    alias: None,
                }],
                allow_extra: false,
            }
        );
        assert_eq!(
            canonicalize_spelling("MAP<permit ? : PERMIT>"),
            "MAP<permit?: PERMIT>"
        );
    }

    #[test]
    fn mixed_case_field_spelling_parses_and_renders() {
        // External JSON keys are often camelCase (`schemaVersion` on
        // the shields badge schema): the field prefix accepts mixed
        // case so such records stay precisely typable instead of
        // forcing `MAP<ANY>`.
        assert_eq!(
            parse_spelling("MAP<schemaVersion: INT, label: STRING>").expect("parses"),
            Spelled::Generic {
                name: "MAP".to_string(),
                args: vec![
                    SpelledField {
                        name: Some("schemaVersion".to_string()),
                        optional: false,
                        ty: Spelled::Named("INT".to_string()),
                        default: None,
                        alias: None,
                    },
                    SpelledField {
                        name: Some("label".to_string()),
                        optional: false,
                        ty: Spelled::Named("STRING".to_string()),
                        default: None,
                        alias: None,
                    },
                ],
                allow_extra: false,
            }
        );
        assert_eq!(
            canonicalize_spelling("MAP<schemaVersion:INT>"),
            "MAP<schemaVersion: INT>"
        );
        assert_eq!(
            canonicalize_spelling("MAP<schemaVersion?: INT, ...>"),
            "MAP<schemaVersion?: INT, ...>"
        );
    }

    #[test]
    fn open_record_spelling_parses_and_renders() {
        // A trailing `...` parses into the flag, canonicalizes with
        // spacing unified, and renders back identically. `?` optionals
        // compose with it, and heads that reject the marker at
        // resolution still parse here (resolution owns head rules).
        assert_eq!(
            parse_spelling("MAP<name: STRING, ...>").expect("parses"),
            Spelled::Generic {
                name: "MAP".to_string(),
                args: vec![SpelledField {
                    name: Some("name".to_string()),
                    optional: false,
                    ty: Spelled::Named("STRING".to_string()),
                    default: None,

                    alias: None,
                }],
                allow_extra: true,
            }
        );
        assert_eq!(
            canonicalize_spelling("MAP< name : STRING , ... >"),
            "MAP<name: STRING, ...>"
        );
        assert_eq!(
            canonicalize_spelling("MAP<permit?: PERMIT, ...>"),
            "MAP<permit?: PERMIT, ...>"
        );
        assert_eq!(canonicalize_spelling("MAP<...>"), "MAP<...>");
        assert_eq!(canonicalize_spelling("LIST<INT, ...>"), "LIST<INT, ...>");
        // A non-trailing marker fails at parse naming the rule: the
        // spelling parser owns the marker position.
        let err = parse_spelling("MAP<name: STRING, ..., age: INT>")
            .expect_err("non-trailing marker must fail");
        assert_eq!(err.key(), dsl_diag::KEY_DSL_SPELLING_REST_NOT_TRAILING);
        assert!(err.message().contains("`...`"), "{err}");
        assert!(err.message().contains("last"), "{err}");
    }

    #[test]
    fn default_spellings_parse_render_and_materialize() {
        // `= literal` rides one field: ints, negative ints, floats,
        // bools, and quoted strings (spaces kept). Each parses into
        // the literal, canonicalizes back, and materializes the word.
        for (spelling, canonical, value) in [
            (
                "MAP<retries: INT = 2>",
                "MAP<retries: INT = 2>",
                Value::int(2),
            ),
            (
                "MAP<retries: INT=-2>",
                "MAP<retries: INT = -2>",
                Value::int(-2),
            ),
            (
                "MAP<ratio: FLOAT = 2.5>",
                "MAP<ratio: FLOAT = 2.5>",
                Value::float(2.5),
            ),
            (
                "MAP<ratio: FLOAT = .5>",
                "MAP<ratio: FLOAT = 0.5>",
                Value::float(0.5),
            ),
            (
                "MAP<ratio: FLOAT = -.5>",
                "MAP<ratio: FLOAT = -0.5>",
                Value::float(-0.5),
            ),
            (
                "MAP<on: BOOL = true>",
                "MAP<on: BOOL = true>",
                Value::bool(true),
            ),
            (
                "MAP<model: STRING = \"gpt-4\">",
                "MAP<model: STRING = \"gpt-4\">",
                Value::string("gpt-4".to_string()),
            ),
            (
                "MAP<msg: STRING = \"hello world\">",
                "MAP<msg: STRING = \"hello world\">",
                Value::string("hello world".to_string()),
            ),
        ] {
            let spelled = parse_spelling(spelling).expect("parses");
            assert_eq!(render_spelled(&spelled), canonical, "canonical: {spelling}");
            assert_eq!(canonicalize_spelling(spelling), canonical);
            match spelled {
                Spelled::Generic { args, .. } => {
                    let found = args.iter().find(|f| f.default.is_some()).expect("default");
                    let lit = found.default.as_ref().expect("lit");
                    assert_eq!(lit.to_value(), value);
                    assert!(
                        canonical.contains(&format!("= {}", lit.render())),
                        "canonical carries the default: {canonical}"
                    );
                }
                other => panic!("expected generic, got {other:?}"),
            }
        }
        // Rendered tags agree with rendered spellings on defaults.
        let tag = TypeTag::Record(
            Arc::from([Field {
                name: "retries".to_string(),
                ty: TypeTag::Int,
                docs: "",
                optional: false,
                default: Some(Value::int(2)),

                alias: None,
            }]),
            false,
        );
        assert_eq!(
            render_structural(&tag),
            "MAP<retries: INT = 2>",
            "tag renders defaults canonically"
        );
        assert_eq!(
            render_default_value(&Value::float(2.5)),
            "2.5",
            "float keeps its point"
        );
        // Malformed defaults fail loudly: empty, non-literal,
        // unterminated strings, and bad numbers.
        for bad in [
            "MAP<a: INT = >",
            "MAP<a: INT = x>",
            "MAP<a: INT = 1.2.3>",
            "MAP<a: FLOAT = .5.5>",
            "MAP<a: FLOAT = .5s>",
            "MAP<a: INT = \"x>",
            "MAP<a: INT = 9999999999999999999999>",
        ] {
            assert!(parse_spelling(bad).is_err(), "must fail: {bad}");
        }
    }

    #[test]
    fn unknown_map_spelling_parses_and_renders() {
        // `MAP<ANY>` is the explicit unknown map: it parses like any
        // other generic spelling and renders back to itself.
        assert_eq!(
            parse_spelling("MAP<ANY>").expect("parses"),
            Spelled::Generic {
                name: "MAP".to_string(),
                args: vec![SpelledField {
                    name: None,
                    optional: false,
                    ty: Spelled::Named("ANY".to_string()),
                    default: None,

                    alias: None,
                }],
                allow_extra: false,
            }
        );
        assert_eq!(canonicalize_spelling("MAP< ANY >"), "MAP<ANY>");
        assert_eq!(
            render_structural(&TypeTag::MapOf(Arc::new(TypeTag::Any))),
            "MAP<ANY>"
        );
    }

    #[test]
    fn literal_union_spellings_parse_and_render() {
        // #342: literal members parse like sibling shapes, spacing
        // outside quotes canonicalizes to one space around the
        // pipe, and quoted bytes (spaces, pipes) ride through
        // verbatim.
        assert_eq!(
            parse_spelling("\"full\"|\"prose\"").expect("parses"),
            Spelled::Union(vec![
                Spelled::Literal("full".to_string()),
                Spelled::Literal("prose".to_string()),
            ])
        );
        assert_eq!(
            canonicalize_spelling("\"full\"|\"prose\"|\"structure\""),
            "\"full\" | \"prose\" | \"structure\""
        );
        assert_eq!(
            parse_spelling("\"only\"").expect("singleton parses"),
            Spelled::Literal("only".to_string())
        );
        assert_eq!(canonicalize_spelling("\"only\""), "\"only\"");
        assert_eq!(
            canonicalize_spelling("\"hello world\"|\"a|b\""),
            "\"hello world\" | \"a|b\""
        );
        // Escaped members round-trip: quotes, backslashes, and
        // control escapes decode on parse and re-escape canonically.
        assert_eq!(
            parse_spelling("\"a\\\"b\"|\"c\\\\d\"|\"e\\nf\"").expect("escaped parses"),
            Spelled::Union(vec![
                Spelled::Literal("a\"b".to_string()),
                Spelled::Literal("c\\d".to_string()),
                Spelled::Literal("e\nf".to_string()),
            ])
        );
        assert_eq!(
            canonicalize_spelling("\"a\\\"b\"|\"c\\\\d\"|\"e\\nf\""),
            "\"a\\\"b\" | \"c\\\\d\" | \"e\\nf\""
        );
        assert_eq!(
            canonicalize_spelling("MAP<x: STRING = \"a\\\"b\">"),
            "MAP<x: STRING = \"a\\\"b\">"
        );
        // Literal unions nest inside generics like any sibling shape.
        assert_eq!(
            canonicalize_spelling("MAP< role : \"a\"|\"b\" >"),
            "MAP<role: \"a\" | \"b\">"
        );
        assert_eq!(
            canonicalize_spelling("LIST<\"a\"|\"b\">"),
            "LIST<\"a\" | \"b\">"
        );
        // Canonical forms are fixed points.
        for canonical in [
            "\"full\" | \"prose\"",
            "\"only\"",
            "\"hello world\" | \"a|b\"",
            "MAP<role: \"a\" | \"b\">",
        ] {
            assert_eq!(canonicalize_spelling(canonical), canonical, "{canonical}");
        }
        // Unterminated members fail loudly at the spelling parser.
        assert!(parse_spelling("\"full|\"prose\"").is_err());
        assert!(parse_spelling("\"full\"|").is_err());
    }

    #[test]
    fn literal_union_checks_membership() {
        // #342: admitted literals pass; non-members and non-strings
        // fail with the closed-set key naming the set and value.
        let tag = TypeTag::literal_union(vec!["full".to_string(), "prose".to_string()]);
        assert_eq!(render_structural(&tag), "\"full\" | \"prose\"");
        assert_eq!(tag.name(), "\"full\" | \"prose\"");
        assert_eq!(
            tag.literal_members(),
            Some(["full".to_string(), "prose".to_string()].as_slice())
        );
        assert!(check_value(&tag, &Value::string("full".to_string())).is_ok());
        assert!(check_value(&tag, &Value::string("prose".to_string())).is_ok());
        let err = check_value(&tag, &Value::string("bogus".to_string()))
            .expect_err("non-member must fail");
        assert_eq!(err.key(), "dsl.type.literal_not_allowed");
        assert!(
            format!("{err:#}").contains("expected one of \"full\", \"prose\", got \"bogus\""),
            "{err:#}"
        );
        let err = check_value(&tag, &Value::int(1)).expect_err("non-string must fail");
        assert_eq!(err.key(), "dsl.type.literal_not_allowed");
        assert!(format!("{err:#}").contains("got INT"), "{err:#}");
        // Singleton sets admit exactly their one member.
        let tag = TypeTag::literal_union(vec!["only".to_string()]);
        assert!(check_value(&tag, &Value::string("only".to_string())).is_ok());
        assert!(check_value(&tag, &Value::string("other".to_string())).is_err());
        // Construction deduplicates members (first-seen order), so
        // direct callers naming one set twice compare equal.
        let tag = TypeTag::literal_union(vec![
            "a".to_string(),
            "a".to_string(),
            "b".to_string(),
            "a".to_string(),
        ]);
        assert_eq!(tag.name(), "\"a\" | \"b\"");
        assert_eq!(
            tag.literal_members(),
            Some(["a".to_string(), "b".to_string()].as_slice())
        );
        // A nullable set (`"a" | "b"` beside `NULL`, the shape
        // `finish_union` builds for `ROLE|NULL`) renders one union
        // spelling that reparses and canonicalizes to itself, and
        // admits both members and null while rejecting the rest.
        let nullable = TypeTag::union(vec![tag.clone(), TypeTag::Null]);
        assert_eq!(canonicalize_spelling(nullable.name()), nullable.name());
        assert!(check_value(&nullable, &Value::string("a".to_string())).is_ok());
        assert!(check_value(&nullable, &Value::null()).is_ok());
        assert!(check_value(&nullable, &Value::string("c".to_string())).is_err());
        assert!(check_value(&nullable, &Value::int(1)).is_err());
        // The shared shape test sees the set bare and nullable
        // alike, and nothing else: doc rendering and sidecar
        // checks gate on this one owner instead of restating the
        // pattern per spelling.
        assert!(tag.has_literal_union());
        assert!(nullable.has_literal_union());
        assert!(!TypeTag::String.has_literal_union());
        assert!(!TypeTag::union(vec![TypeTag::String, TypeTag::Null]).has_literal_union());
        assert!(!TypeTag::Null.has_literal_union());
    }

    #[test]
    #[should_panic(expected = "at least one member")]
    fn literal_union_rejects_empty_set() {
        // Audit directive 4: an empty set names nothing, renders an
        // empty spelling, and admits vacuously, so construction
        // fails loud on the programmer error.
        let _ = TypeTag::literal_union(Vec::new());
    }

    #[test]
    fn map_of_checks_values_with_paths() {
        // Value shapes walk every entry with key paths; non-maps fail
        // naming the structural shape, never the coarse word.
        let tag = TypeTag::MapOf(Arc::new(TypeTag::Int));
        let good = map(&[("a", Value::int(1))]);
        assert!(check_value(&tag, &good).is_ok());
        let bad = map(&[("a", Value::string("x".to_string()))]);
        let err = check_value(&tag, &bad).expect_err("bad value must fail");
        assert!(format!("{err:#}").contains(".a"), "names the key: {err:#}");
        let not_map = Value::list(vec![Value::int(1)]);
        let err = check_value(&tag, &not_map).expect_err("non-map must fail");
        assert!(format!("{err:#}").contains("MAP<INT>"), "{err:#}");
    }

    #[test]
    fn spellings_reject_malformed_input() {
        for bad in [
            "",
            "LIST<>",
            "LIST<A,>",
            "MAP<name:>",
            "LIST<A",
            "list<MAP>",
            "LIST<A>>",
        ] {
            assert!(parse_spelling(bad).is_err(), "{bad:?} must fail");
        }
        // Depth cap counts syntactic nesting; deeper bails naming it.
        let mut deep = "INT".to_string();
        for _ in 0..MAX_GENERIC_DEPTH + 1 {
            deep = format!("LIST<{deep}>");
        }
        let err = parse_spelling(&deep).expect_err("over-deep spelling must fail");
        assert!(err.message().contains("generic depth"), "{err}");
        assert_eq!(err.key(), dsl_diag::KEY_DSL_SPELLING_MAX_DEPTH);
    }

    #[test]
    fn second_alias_on_same_field_fails_with_both_names() {
        let err =
            parse_spelling("MAP<h: BOOL ALIAS help ALIAS h2>").expect_err("second ALIAS must fail");
        assert_eq!(err.key(), dsl_diag::KEY_DSL_ALIAS_DUPLICATE_ON_FIELD);
        assert!(err.message().contains("`h`"), "{err}");
        assert!(err.message().contains("`help`"), "{err}");
        assert!(err.message().contains("`h2`"), "{err}");
        assert!(err.message().contains("only one `ALIAS`"), "{err}");
        // No internal encodings in user output.
        assert!(!err.message().contains('\u{1f}'), "{err}");
    }

    #[test]
    fn second_alias_with_bad_name_is_bounded() {
        let err = parse_spelling("MAP<h: BOOL ALIAS help ALIAS Bad, x: INT>")
            .expect_err("second ALIAS with bad name must fail");
        assert_eq!(err.key(), dsl_diag::KEY_DSL_ALIAS_DUPLICATE_ON_FIELD);
        assert!(!err.message().contains('>'), "{err}");
        assert!(!err.message().contains("x: INT"), "{err}");
        assert!(!err.message().contains('\u{1f}'), "{err}");
    }

    #[test]
    fn structural_rendering_names_contents() {
        let fields: Arc<[Field]> = Arc::from([Field {
            name: "name".to_string(),
            ty: TypeTag::String,
            docs: "",
            optional: false,
            default: None,

            alias: None,
        }]);
        let record = TypeTag::Record(fields, false);
        let list = TypeTag::ListOf(Arc::new(record));
        assert_eq!(render_structural(&list), "LIST<MAP<name: STRING>>");
        assert_eq!(render_structural(&TypeTag::Int), "INT");
    }
}
