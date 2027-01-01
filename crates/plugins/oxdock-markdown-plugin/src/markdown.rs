//! Record data to Markdown table (issue 170).
//!
//! Single source for cell escaping and record to table conversion. The
//! `MARKDOWN` host module and the
//! `{{ MARKDOWN::MAP_TO_MD_TABLE($var) }}` placeholder call both
//! piggyback on [`map_to_table`]. Pure logic only: no filesystem,
//! no process, no engine calls.
//!
//! Table of contents support lives here too: [`TocOptions`] resolution,
//! [`Heading`] extraction via `pulldown-cmark`, and [`generate_toc`]
//! rendering. All immediate and pass-agnostic: deferred pipelines wrap
//! these through `DOCS::DEFER` instead of calling them mid-expansion.

use std::collections::BTreeMap;

use oxdock_diagnostics::DiagnosticResult;

use crate::diagnostics as md_diag;

/// TOC option keys. Single source for every lookup and error label, so
/// the `#[options]` spellings and the reads cannot drift.
const OPT_MIN_LEVEL: &str = "min_level";
const OPT_MAX_LEVEL: &str = "max_level";
const OPT_FORMAT: &str = "format";
const OPT_DELIMITER: &str = "delimiter";

/// Wire value selecting the tree TOC layout. Shared by the default
/// and the match arm, so a rename is one edit. (`inline` stays
/// inline: single prod use.)
const TOC_FORMAT_TREE: &str = "tree";

/// Escape pipe characters so `|` inside a value does not break the
/// enclosing Markdown table. Newlines become `<br>` so a multi line
/// value stays within one table row.
pub fn escape_table_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', "<br>")
}

/// Render one value as table cell text. Scalars stay verbatim, nested
/// maps and lists fall back to compact JSON, durations and paths use
/// their display forms, and opaque handles fail instead of rendering
/// noise.
fn cell_text(value: &oxdock_parser::Value) -> DiagnosticResult<String> {
    if let Some(s) = value.as_str() {
        return Ok(escape_table_cell(s));
    }
    if let Some(i) = value.as_i64() {
        return Ok(i.to_string());
    }
    if let Some(f) = value.as_f64() {
        return Ok(f.to_string());
    }
    if let Some(b) = value.as_bool() {
        return Ok(b.to_string());
    }
    if let Some(d) = value.as_duration() {
        return Ok(escape_table_cell(&oxdock_parser::command::format_duration(
            &d,
        )));
    }
    if let Some(p) = value.as_path() {
        return Ok(escape_table_cell(&p.to_string_lossy()));
    }
    if value.as_map().is_some() || value.as_list().is_some() {
        let nested = to_json(value)?;
        let encoded = serde_json::to_string(&nested)
            .map_err(|err| md_diag::table_json_encode_failed(&err))?;
        return Ok(escape_table_cell(&encoded));
    }
    Err(md_diag::table_unrenderable_type(value.type_name()))
}

/// Convert a script value to JSON for nested cell fallback. Mirrors the
/// shapes table cells accept; anything else fails naming the type.
///
/// Deliberately not the shared [`oxdock_core::value_to_json`]: this
/// converter is lossy on purpose, and lossy has no place in a data
/// boundary. Durations render through their human display form
/// (`30s`), which no longer parses back to a `DURATION` word, and paths
/// render through `to_string_lossy`, which silently replaces
/// non-UTF-8 bytes instead of failing. Both are exactly right for
/// display text a human reads, and both would corrupt machine output
/// that a script later parses back, which is why the shared converter
/// rejects them and this one must not be unified with it. Only nested
/// values arrive here (top-level scalars take the `cell_text` fast
/// path); the result is embedded inside already-escaped cell text
/// rather than emitted as standalone JSON.
fn to_json(value: &oxdock_parser::Value) -> DiagnosticResult<serde_json::Value> {
    if let Some(map) = value.as_map() {
        let mut out = serde_json::Map::with_capacity(map.len());
        for (key, item) in map {
            out.insert(key.clone(), to_json(item)?);
        }
        return Ok(serde_json::Value::Object(out));
    }
    if let Some(list) = value.as_list() {
        return list
            .iter()
            .map(to_json)
            .collect::<DiagnosticResult<Vec<_>>>()
            .map(serde_json::Value::Array);
    }
    if let Some(s) = value.as_str() {
        return Ok(serde_json::Value::String(s.to_string()));
    }
    if let Some(i) = value.as_i64() {
        return Ok(serde_json::Value::Number(serde_json::Number::from(i)));
    }
    if let Some(f) = value.as_f64() {
        let number =
            serde_json::Number::from_f64(f).ok_or_else(|| md_diag::table_non_finite_float(f))?;
        return Ok(serde_json::Value::Number(number));
    }
    if let Some(b) = value.as_bool() {
        return Ok(serde_json::Value::Bool(b));
    }
    if let Some(d) = value.as_duration() {
        return Ok(serde_json::Value::String(
            oxdock_parser::command::format_duration(&d),
        ));
    }
    if let Some(p) = value.as_path() {
        return Ok(serde_json::Value::String(p.to_string_lossy().to_string()));
    }
    Err(md_diag::table_unrenderable_type(value.type_name()))
}

/// Render record data as a Markdown table, dataframe style.
///
/// Each object is one row and each key is one column: a bare `MAP`
/// renders a single row, while a `LIST` of `MAP`s renders one row per
/// element with the sorted union of keys as columns. Cells missing
/// from a row render empty. Columns pad to their widest cell so pipes
/// align when read as plain text.
///
/// ```rust
/// let rows = oxdock_parser::Value::list(vec![
///     oxdock_parser::Value::map(
///         [
///             (
///                 "name".to_string(),
///                 oxdock_parser::Value::string("demo".to_string()),
///             ),
///             ("stars".to_string(), oxdock_parser::Value::int(3)),
///         ]
///         .into_iter()
///         .collect::<std::collections::BTreeMap<_, _>>(),
///     ),
///     oxdock_parser::Value::map(
///         [
///             (
///                 "name".to_string(),
///                 oxdock_parser::Value::string("other".to_string()),
///             ),
///             (
///                 "license".to_string(),
///                 oxdock_parser::Value::string("MIT".to_string()),
///             ),
///         ]
///         .into_iter()
///         .collect::<std::collections::BTreeMap<_, _>>(),
///     ),
/// ]);
/// let table =
///     oxdock_markdown_plugin::markdown::map_to_table(&rows).expect("table");
/// assert_eq!(
///     table,
///     indoc::indoc! {"
///         | license | name  | stars |
///         | ------- | ----- | ----- |
///         |         | demo  | 3     |
///         | MIT     | other |       |
///     "}
/// );
/// ```
///
/// Scalars, lists holding non `MAP`s, and empty input with no columns
/// fail strict instead of emitting a misleading table.
pub fn map_to_table(value: &oxdock_parser::Value) -> DiagnosticResult<String> {
    let records: Vec<&BTreeMap<String, oxdock_parser::Value>>;
    if let Some(map) = value.as_map() {
        records = vec![map];
    } else if let Some(items) = value.as_list() {
        let mut vec = Vec::with_capacity(items.len());
        for item in items {
            match item.as_map() {
                Some(map) => vec.push(map),
                None => {
                    return Err(md_diag::table_expects_map_or_list());
                }
            }
        }
        records = vec;
    } else {
        return Err(md_diag::table_expects_map_or_list());
    }
    // Raw keys drive lookups, escaped keys drive display: a key holding
    // `|` or a newline must not break the table it heads.
    let keys: Vec<&String> = records
        .iter()
        .flat_map(|record| record.keys())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if keys.is_empty() {
        return Err(md_diag::table_no_columns());
    }
    let headers: Vec<String> = keys.iter().map(|k| escape_table_cell(k)).collect();
    // Render every cell up front so unrenderable values fail strict here
    // instead of silently widening a column they never fill.
    let mut body: Vec<Vec<String>> = Vec::with_capacity(records.len());
    for record in &records {
        let mut row = Vec::with_capacity(keys.len());
        for key in &keys {
            match record.get(*key) {
                Some(cell) => row.push(cell_text(cell)?),
                None => row.push(String::new()),
            }
        }
        body.push(row);
    }
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(i, header)| {
            body.iter()
                .map(|row| row[i].chars().count())
                .max()
                .unwrap_or(0)
                .max(header.chars().count())
        })
        .collect();
    let mut out = String::new();
    out.push_str(&format_frame_row(
        &headers.iter().map(|h| h.as_str()).collect::<Vec<_>>(),
        &widths,
    ));
    let separators: Vec<String> = widths.iter().map(|w| "-".repeat((*w).max(3))).collect();
    out.push_str(&format_frame_row(
        &separators.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        &widths,
    ));
    for row in &body {
        out.push_str(&format_frame_row(
            &row.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
            &widths,
        ));
    }
    Ok(out)
}

/// Render one padded table row with any column count: cells joined as
/// `| a | b |`, each filled to its column width. Widths count chars;
/// CJK wide chars drift by a column in monospace views, which padded
/// ASCII content avoids.
fn format_frame_row(cells: &[&str], widths: &[usize]) -> String {
    let mut out = String::from("|");
    for (cell, width) in cells.iter().zip(widths.iter()) {
        out.push_str(&format!(" {:width$} |", cell, width = width));
    }
    out.push('\n');
    out
}

/// TOC output layout: nested bullets or a flat delimited bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TocFormat {
    /// Nested `- [text](#anchor)` bullets indented relative to `min_level`.
    Tree,
    /// Flat `[text](#anchor)` links joined with `delimiter`. Single level only.
    Inline,
}

/// Validated TOC options for [`generate_toc`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocOptions {
    /// Minimum heading level to collect (1 is `#`, 2 is `##`).
    pub min_level: u8,
    /// Maximum heading level to collect.
    pub max_level: u8,
    /// Output layout.
    pub format: TocFormat,
    /// Separator for inline layout.
    pub delimiter: String,
}

/// One markdown heading with its GitHub-compatible anchor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    /// Heading level (1 is `#`, 2 is `##`).
    pub level: u8,
    /// Plain heading text with inline formatting stripped.
    pub text: String,
    /// GitHub-style slug anchor with dedup suffixes.
    pub anchor: String,
}

/// Resolve and validate TOC options at the call boundary.
///
/// All constraints fail fast here: level bounds `1 <= min_level <=
/// max_level <= 6`, `format` in `tree|inline`, and inline requiring a
/// single layer. When `format` is inline and `max_level` was not
/// explicitly provided, it collapses to `min_level` so a bare
/// `{format: "inline"}` means the `min_level` layer instead of an
/// unforced multi-level failure.
pub fn resolve_toc_options(
    map: &BTreeMap<String, oxdock_parser::Value>,
) -> DiagnosticResult<TocOptions> {
    // Per-key reads: one shape check per key, then direct
    // narrowing. Bounds and cross-key rules below are domain logic.
    let min_level = match map.get(OPT_MIN_LEVEL) {
        Some(value) => {
            oxdock_parser::check_value_at(
                &oxdock_parser::TypeTag::Int,
                value,
                "TOC option '{OPT_MIN_LEVEL}'",
            )
            .map_err(|err| md_diag::toc_option_check_failed(&err))?;
            value.as_i64().expect("check_value_at verified INT")
        }
        None => 2,
    };
    let max_level_explicit = match map.get(OPT_MAX_LEVEL) {
        Some(value) => {
            oxdock_parser::check_value_at(
                &oxdock_parser::TypeTag::Int,
                value,
                "TOC option '{OPT_MAX_LEVEL}'",
            )
            .map_err(|err| md_diag::toc_option_check_failed(&err))?;
            Some(value.as_i64().expect("check_value_at verified INT"))
        }
        None => None,
    };
    let format_raw = match map.get(OPT_FORMAT) {
        Some(value) => {
            oxdock_parser::check_value_at(
                &oxdock_parser::TypeTag::String,
                value,
                "TOC option '{OPT_FORMAT}'",
            )
            .map_err(|err| md_diag::toc_option_check_failed(&err))?;
            value
                .as_str()
                .expect("check_value_at verified STRING")
                .to_string()
        }
        None => TOC_FORMAT_TREE.to_string(),
    };
    let delimiter = match map.get(OPT_DELIMITER) {
        Some(value) => {
            oxdock_parser::check_value_at(
                &oxdock_parser::TypeTag::String,
                value,
                "TOC option '{OPT_DELIMITER}'",
            )
            .map_err(|err| md_diag::toc_option_check_failed(&err))?;
            value
                .as_str()
                .expect("check_value_at verified STRING")
                .to_string()
        }
        None => " | ".to_string(),
    };
    let format = match format_raw.as_str() {
        TOC_FORMAT_TREE => TocFormat::Tree,
        "inline" => TocFormat::Inline,
        other => {
            return Err(md_diag::toc_invalid_format(other));
        }
    };
    let max_level = match (format, max_level_explicit) {
        (TocFormat::Inline, None) => min_level,
        (_, explicit) => explicit.unwrap_or(3),
    };
    if !(1..=6).contains(&min_level) {
        return Err(md_diag::toc_level_out_of_range(OPT_MIN_LEVEL, min_level));
    }
    if !(1..=6).contains(&max_level) {
        return Err(md_diag::toc_level_out_of_range(OPT_MAX_LEVEL, max_level));
    }
    if min_level > max_level {
        return Err(md_diag::toc_min_exceeds_max(min_level, max_level));
    }
    if format == TocFormat::Inline && max_level != min_level {
        return Err(md_diag::toc_inline_requires_single_level(
            min_level, max_level,
        ));
    }
    let min_level = min_level as u8;
    let max_level = max_level as u8;
    Ok(TocOptions {
        min_level,
        max_level,
        format,
        delimiter,
    })
}

/// GitHub-style slug: lowercase, alphanumeric kept, spaces and hyphens
/// to `-`, underscores kept, other punctuation dropped. Matches the
/// `docs_conformance` anchor check byte for byte: runs of `-` are
/// never collapsed and edges are never trimmed, exactly like GitHub.
/// Duplicates gain `-1`, `-2` suffixes in document order.
pub fn github_slug(text: &str, counts: &mut std::collections::HashMap<String, usize>) -> String {
    let mut base = String::with_capacity(text.len());
    for c in text.to_lowercase().chars() {
        if c.is_alphanumeric() {
            base.push(c);
        } else if c == ' ' || c == '-' {
            base.push('-');
        } else if c == '_' {
            base.push('_');
        }
    }
    let seen = counts.entry(base.clone()).or_insert(0);
    let slug = if *seen == 0 {
        base.clone()
    } else {
        format!("{base}-{}", *seen - 1 + 1)
    };
    *seen += 1;
    slug
}

/// Extract headings in `[min_level, max_level]` via `pulldown-cmark`.
///
/// Fenced code blocks never surface as headings: the parser emits them
/// as code events, so only real heading events are collected. Inline
/// formatting (emphasis, code spans, links) reduces to plain text.
pub fn extract_headings(document: &str, min_level: u8, max_level: u8) -> Vec<Heading> {
    use pulldown_cmark::{Event, Parser, Tag};
    let mut out = Vec::new();
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut current_level: Option<u8> = None;
    let mut current_text = String::new();
    for event in Parser::new(document) {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                current_level = Some(level as u8);
                current_text.clear();
            }
            Event::Text(text) | Event::Code(text) => {
                if current_level.is_some() {
                    current_text.push_str(&text);
                }
            }
            Event::End(pulldown_cmark::TagEnd::Heading(_)) => {
                if let Some(level) = current_level.take()
                    && level >= min_level
                    && level <= max_level
                {
                    let text = current_text.trim().to_string();
                    if !text.is_empty() {
                        let anchor = github_slug(&text, &mut counts);
                        out.push(Heading {
                            level,
                            text,
                            anchor,
                        });
                    }
                }
                current_text.clear();
            }
            _ => {}
        }
    }
    out
}

/// Extract one document section by heading prefix.
///
/// Finds the first heading whose plain text starts with `needle` and
/// returns the heading line plus its body, stopping before the next
/// heading of equal or higher level. Fenced code headings never match:
/// only real heading events qualify, so fences showing `##` shapes stay
/// invisible. The slice keeps its heading and ends with exactly one
/// trailing newline.
pub fn extract_section(document: &str, needle: &str) -> DiagnosticResult<String> {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};
    let mut headings: Vec<(u8, String, usize, usize)> = Vec::new();
    let mut current_level: Option<u8> = None;
    let mut current_text = String::new();
    let mut current_start = 0usize;
    for (event, range) in Parser::new(document).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                current_level = Some(level as u8);
                current_text.clear();
                current_start = range.start;
            }
            Event::Text(text) | Event::Code(text) => {
                if current_level.is_some() {
                    current_text.push_str(&text);
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(level) = current_level.take() {
                    let text = current_text.trim().to_string();
                    if !text.is_empty() {
                        headings.push((level, text, current_start, range.end));
                    }
                }
                current_text.clear();
            }
            _ => {}
        }
    }
    let start_index = headings
        .iter()
        .position(|(_, text, _, _)| text.starts_with(needle))
        .ok_or_else(|| md_diag::section_no_heading(needle))?;
    let level = headings[start_index].0;
    let slice_start = headings[start_index].2;
    let mut slice_end = document.len();
    for next in headings.iter().skip(start_index + 1) {
        if next.0 <= level {
            slice_end = next.2;
            break;
        }
    }
    let mut body = document
        .get(slice_start..slice_end)
        .ok_or_else(md_diag::section_offsets_out_of_bounds)?
        .to_string();
    while body.ends_with('\n') || body.ends_with('\r') {
        body.pop();
    }
    body.push('\n');
    Ok(body)
}

/// Render headings as nested bullets relative to `min_level`.
fn render_toc_tree(headings: &[Heading], min_level: u8) -> String {
    let mut out = String::new();
    for heading in headings {
        let indent = "  ".repeat(heading.level.saturating_sub(min_level) as usize);
        out.push_str(&format!(
            "{indent}- [{}](#{})\n",
            heading.text, heading.anchor
        ));
    }
    out
}

/// Render one heading layer as a flat delimited bar.
fn render_toc_inline(headings: &[Heading], delimiter: &str) -> String {
    headings
        .iter()
        .map(|heading| format!("[{}](#{})", heading.text, heading.anchor))
        .collect::<Vec<_>>()
        .join(delimiter)
}

/// Generate TOC markdown for a complete rendered document.
///
/// Headings outside `[min_level, max_level]` are ignored. No headings
/// means an empty string so empty sections still render.
pub fn generate_toc(document: &str, options: &TocOptions) -> DiagnosticResult<String> {
    if options.format == TocFormat::Inline && options.max_level != options.min_level {
        return Err(md_diag::toc_inline_requires_single_level(
            i64::from(options.min_level),
            i64::from(options.max_level),
        ));
    }
    let headings = extract_headings(document, options.min_level, options.max_level);
    match options.format {
        TocFormat::Tree => Ok(render_toc_tree(&headings, options.min_level)),
        TocFormat::Inline => Ok(render_toc_inline(&headings, &options.delimiter)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn str_value(s: &str) -> oxdock_parser::Value {
        oxdock_parser::Value::string(s.to_string())
    }

    fn map(entries: &[(&str, oxdock_parser::Value)]) -> oxdock_parser::Value {
        oxdock_parser::Value::map(
            entries
                .iter()
                .map(|(k, v)| ((*k).to_string(), v.clone()))
                .collect::<BTreeMap<_, _>>(),
        )
    }

    #[test]
    fn escapes_pipes_and_newlines() {
        assert_eq!(escape_table_cell("a|b"), "a\\|b");
        assert_eq!(escape_table_cell("a\nb"), "a<br>b");
    }

    #[test]
    fn renders_object_as_single_row_frame() {
        let value = map(&[("b", str_value("x")), ("a", oxdock_parser::Value::int(1))]);
        let table = map_to_table(&value).expect("table");
        assert_eq!(table, "| a | b |\n| --- | --- |\n| 1 | x |\n");
    }

    #[test]
    fn renders_list_of_maps_with_union_columns() {
        let value = oxdock_parser::Value::list(vec![
            map(&[
                ("name", str_value("demo")),
                ("stars", oxdock_parser::Value::int(3)),
            ]),
            map(&[("name", str_value("other")), ("license", str_value("MIT"))]),
        ]);
        let table = map_to_table(&value).expect("table");
        assert_eq!(
            table,
            indoc::indoc! {"
                | license | name  | stars |
                | ------- | ----- | ----- |
                |         | demo  | 3     |
                | MIT     | other |       |
            "}
        );
    }

    #[test]
    fn renders_nested_values_as_json() {
        let value = map(&[
            (
                "list",
                oxdock_parser::Value::list(vec![
                    oxdock_parser::Value::int(1),
                    oxdock_parser::Value::bool(true),
                ]),
            ),
            ("map", map(&[("k", str_value("v"))])),
            ("nil", str_value("")),
        ]);
        let table = map_to_table(&value).expect("table");
        assert_eq!(
            table,
            indoc::indoc! {"
                | list     | map       | nil |
                | -------- | --------- | --- |
                | [1,true] | {\"k\":\"v\"} |     |
            "}
        );
    }

    #[test]
    fn empty_object_has_no_columns() {
        assert!(map_to_table(&map(&[])).is_err());
    }

    #[test]
    fn empty_list_has_no_columns() {
        assert!(map_to_table(&oxdock_parser::Value::list(vec![])).is_err());
    }

    #[test]
    fn rejects_non_objects() {
        assert!(
            map_to_table(&oxdock_parser::Value::list(vec![
                oxdock_parser::Value::int(1),
                oxdock_parser::Value::int(2),
            ]))
            .is_err()
        );
        assert!(map_to_table(&str_value("s")).is_err());
    }

    fn toc_map(entries: &[(&str, oxdock_parser::Value)]) -> BTreeMap<String, oxdock_parser::Value> {
        entries
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn toc_defaults_skip_h1() {
        let options = resolve_toc_options(&toc_map(&[])).expect("defaults");
        assert_eq!(options.min_level, 2);
        assert_eq!(options.max_level, 3);
        assert_eq!(options.format, TocFormat::Tree);
        assert_eq!(options.delimiter, " | ");
    }

    #[test]
    fn toc_inline_collapses_default_max_level() {
        let options = resolve_toc_options(&toc_map(&[("format", str_value("inline"))]))
            .expect("inline defaults");
        assert_eq!(options.min_level, 2);
        assert_eq!(options.max_level, 2);
    }

    #[test]
    fn toc_rejects_multi_level_inline_in_pass_1() {
        let err = resolve_toc_options(&toc_map(&[
            ("format", str_value("inline")),
            ("min_level", oxdock_parser::Value::int(2)),
            ("max_level", oxdock_parser::Value::int(3)),
        ]))
        .expect_err("inline must be single level");
        assert!(err.to_string().contains("requires max_level == min_level"));
    }

    #[test]
    fn toc_rejects_bad_bounds_and_format() {
        assert!(
            resolve_toc_options(&toc_map(&[("min_level", oxdock_parser::Value::int(0))])).is_err()
        );
        assert!(
            resolve_toc_options(&toc_map(&[("max_level", oxdock_parser::Value::int(7))])).is_err()
        );
        assert!(
            resolve_toc_options(&toc_map(&[
                ("min_level", oxdock_parser::Value::int(4)),
                ("max_level", oxdock_parser::Value::int(2)),
            ]))
            .is_err()
        );
        assert!(resolve_toc_options(&toc_map(&[("format", str_value("grid"))])).is_err());
    }

    #[test]
    fn toc_slugs_match_conformance_anchors() {
        // Punctuation runs become hyphen runs with no collapsing and
        // no edge trimming, mirroring docs_conformance slugify (and
        // GitHub), so every generated `#anchor` resolves there.
        let mut counts = std::collections::HashMap::new();
        assert_eq!(
            github_slug("Workspaces & Filesystem", &mut counts),
            "workspaces--filesystem"
        );
        assert_eq!(
            github_slug("Testing & Coverage", &mut counts),
            "testing--coverage"
        );
    }

    #[test]
    fn toc_slugs_keep_non_ascii_alphanumeric() {
        // `is_alphanumeric` is Unicode-aware, matching the conformance
        // gate: accented and CJK characters survive instead of
        // vanishing into empty or hyphen-only anchors.
        let mut counts = std::collections::HashMap::new();
        assert_eq!(github_slug("Café au lait", &mut counts), "café-au-lait");
        assert_eq!(github_slug("日本語の見出し", &mut counts), "日本語の見出し");
        let document = "# Title\n\n## Café au lait\n\n## 日本語の見出し\n";
        let options = resolve_toc_options(&toc_map(&[
            ("min_level", oxdock_parser::Value::int(2)),
            ("max_level", oxdock_parser::Value::int(2)),
            ("format", str_value("inline")),
        ]))
        .expect("options");
        let toc = generate_toc(document, &options).expect("toc");
        assert_eq!(
            toc,
            "[Café au lait](#café-au-lait) | [日本語の見出し](#日本語の見出し)"
        );
    }

    #[test]
    fn toc_tree_ignores_h1_and_fenced_code() {
        let document = indoc::indoc! {r#"
            # Title

            ## Section One

            ```markdown
            ## Not a heading
            ```

            ### Sub One

            ## Section One

            ## Section Two
        "#};
        let options = resolve_toc_options(&toc_map(&[])).expect("options");
        let toc = generate_toc(document, &options).expect("toc");
        assert_eq!(
            toc,
            indoc::indoc! {r#"
                - [Section One](#section-one)
                  - [Sub One](#sub-one)
                - [Section One](#section-one-1)
                - [Section Two](#section-two)
            "#}
        );
    }

    #[test]
    fn toc_inline_joins_single_level_with_delimiter() {
        let document = "# Title\n\n## Alpha\n\n## Beta\n\n### Gamma\n";
        let options = resolve_toc_options(&toc_map(&[
            ("min_level", oxdock_parser::Value::int(2)),
            ("max_level", oxdock_parser::Value::int(2)),
            ("format", str_value("inline")),
        ]))
        .expect("options");
        let toc = generate_toc(document, &options).expect("toc");
        assert_eq!(toc, "[Alpha](#alpha) | [Beta](#beta)");
    }

    #[test]
    fn toc_empty_document_renders_empty() {
        let options = resolve_toc_options(&toc_map(&[])).expect("options");
        assert_eq!(generate_toc("# Only title\n", &options).expect("toc"), "");
    }

    #[test]
    fn section_extracts_heading_plus_body_up_to_next_sibling() {
        let document = indoc::indoc! {r#"
            # Changelog

            ## [0.24.0-alpha] - 2026-10-08

            ### Added

            - First line.

            ```text
            ## Not a heading
            ```

            ## [0.23.0-alpha] - 2026-10-07

            ### Added

            - Older line.
        "#};
        assert_eq!(
            extract_section(document, "[0.24.0-alpha]").expect("section"),
            indoc::indoc! {r#"
                ## [0.24.0-alpha] - 2026-10-08

                ### Added

                - First line.

                ```text
                ## Not a heading
                ```
            "#}
        );
    }

    #[test]
    fn section_missing_needle_names_the_needle() {
        let err = extract_section("# Title\n", "[9.9.9]").expect_err("missing must fail");
        let text = format!("{err:#}");
        assert!(text.contains("[9.9.9]"), "error names the needle: {text}");
    }
}
