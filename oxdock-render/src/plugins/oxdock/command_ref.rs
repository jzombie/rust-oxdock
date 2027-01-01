use oxdock_core::startup_descriptors;
use oxdock_core::{ArgType, CommandMeta, Example, all_metadata, all_structural_metadata};
use oxdock_core::{FuncMeta, FuncParam, TypeDescriptor, TypeTag, builtin_function_metas};
use oxdock_diagnostics::DiagnosticResult;
use oxdock_markdown_plugin::markdown::escape_table_cell;
use oxdock_parser::{
    KEY_PATH_SEPARATOR_CHAR, MathOp, STD_MODULE_NAME, render_literal_member, sigil_qualified,
};
use std::collections::HashSet;

use crate::diagnostics as render_diag;

/// GitHub heading anchor for a `### NAME` section: lowercase. Command names
/// are `[A-Z_]+`, so lowercasing is the whole transformation.
fn index_anchor(name: &str) -> String {
    name.to_lowercase()
}

/// GitHub heading anchor for a context section: `AST` renders as
/// `#context-ast`, matching the `### Context: AST` heading GitHub slugs
/// by lowercasing, dropping the colon, and turning the space into a dash.
fn context_anchor(name: &str) -> String {
    format!("context-{}", name.to_lowercase())
}

/// Normative context definitions: the single source for the generated
/// `## Contexts` section. Short rule statements only. The long form
/// evaluator essay stays solely in the shared host extension fragment.
struct ContextDef {
    name: &'static str,
    body: &'static str,
}

const CONTEXTS: &[ContextDef] = &[
    ContextDef {
        name: "AST",
        body: "The parsed tree of a script, walked one step at a time. \
         Statements, declarations, scopes, pipes, and IO live here. \
         Every step knows its line number, so failures name it. \
         Every function runs in this context.",
    },
    ContextDef {
        name: "RPN",
        body: "Arithmetic and comparison expressions compiled to a flat \
         stack program of values with no statements, scopes, pipes, or \
         step numbers. Pure functions run here with no flag. Stateful \
         functions run here only when they opt in with `#[oxdock_func(rpn)]`, \
         which is reserved for read only queries that stay meaningful \
         inside math (`GLOB`, `LOAD_TOML`, `LOAD_JSON` do this). A call \
         that fails inside math reports the bare error with no step number.",
    },
];

/// One op of a lowered math program, rendered for the live lowering demo.
/// The match is exhaustive over `MathOp`, so a new op is a compile error
/// here until its rendering exists: the docs cannot silently miss it.
fn render_math_op(op: &MathOp) -> String {
    match op {
        MathOp::PushConst(value) => format!("PushConst({value})"),
        MathOp::Load { name } => {
            format!("LoadVar(${name})")
        }
        MathOp::LoadConstRef { alias, name, keys } => {
            let mut rendered = sigil_qualified(alias, name);
            for key in keys {
                rendered.push(KEY_PATH_SEPARATOR_CHAR);
                rendered.push_str(key);
            }
            format!("LoadConstRef({rendered})")
        }
        MathOp::LoadEnv(key) => format!("LoadEnv(env:{key})"),
        MathOp::LoadKeyPath { base, keys } => {
            let mut rendered = format!("${base}");
            for key in keys {
                rendered.push(KEY_PATH_SEPARATOR_CHAR);
                rendered.push_str(key);
            }
            format!("LoadKeyPath({rendered})")
        }
        MathOp::Call { name, arity } => format!("Call({name}/{arity})"),
        MathOp::Inspect { name } => {
            format!("Inspect(${name})")
        }
        MathOp::ExpectNumeric { ctx } => format!("ExpectNumeric({ctx:?})"),
        MathOp::ExpectNumericPair { ctx } => format!("ExpectNumericPair({ctx:?})"),
        MathOp::Neg => "Neg".to_string(),
        MathOp::Add => "Add".to_string(),
        MathOp::Sub => "Sub".to_string(),
        MathOp::Mul => "Mul".to_string(),
        MathOp::Div => "Div".to_string(),
        MathOp::Mod => "Mod".to_string(),
        MathOp::Lt => "Lt".to_string(),
        MathOp::Le => "Le".to_string(),
        MathOp::Gt => "Gt".to_string(),
        MathOp::Ge => "Ge".to_string(),
        MathOp::Eq => "Eq".to_string(),
        MathOp::Ne => "Ne".to_string(),
    }
}

/// Lower one expression to its op program and render the result as a
/// `text` fence, for live machine docs. Computed from the real parser on
/// every docs run, so the shown ops cannot drift from the implementation:
/// folded literals vanish, unencodable shapes report the tree node.
pub(crate) fn render_lowered_math(source: &str) -> DiagnosticResult<String> {
    let expr = oxdock_parser::parse_expression_str(source)
        .map_err(|err| render_diag::oxdock_lower_failed(source, &err))?;
    let body = match &expr {
        oxdock_parser::Expr::CompiledMath(ops) => {
            let lines = ops
                .iter()
                .enumerate()
                .map(|(index, op)| format!("{}. {}", index + 1, render_math_op(op)))
                .collect::<Vec<_>>()
                .join("\n");
            let count = match ops.len() {
                1 => "1 op".to_string(),
                n => format!("{n} ops"),
            };
            format!("lowers to {count}:\n{lines}")
        }
        oxdock_parser::Expr::Literal(value) => {
            format!("folds to the literal `{value}` at parse time: no ops are emitted")
        }
        other => format!("has no RPN encoding and stays a tree node: `{other}`"),
    };
    Ok(format!("```text\n`{source}` {body}\n```"))
}

/// Context reference for the function listings: one `## Contexts` section
/// with one `### Context: NAME` subsection per context, derived from the
/// `CONTEXTS` table above. Rendered as its own generated fragment and
/// included exactly once per master that embeds any function reference,
/// so N function sections combine into a single unambiguous link target.
pub(crate) fn render_context_reference() -> String {
    let mut out = String::new();
    out.push_str(
        "<!-- GENERATED by oxdock-render from function context metadata. Do not edit by hand. -->\n",
    );
    out.push_str("## Contexts\n\n");
    out.push_str(
        "Every function lists the contexts it runs in. `AST` is always \
         available. `RPN` additionally requires a pure function or an \
         explicit `rpn` opt in.\n\n",
    );
    for def in CONTEXTS {
        out.push_str(&format!("### Context: {}\n\n", def.name));
        out.push_str(&escape_placeholders(&format!("{}\n\n", def.body)));
    }
    while out.ends_with('\n') {
        out.pop();
    }
    out.push('\n');
    out
}

/// Escape placeholders in emitted prose and examples so the
/// reference passes through the strict downstream EXPAND and comes
/// out byte-identical for the conformance runner.
/// - EXPAND collapses only `\\` to `\` and `\{{` to `{{`; a lone
///   backslash before any other character passes through verbatim
/// - Registry metadata carries no render-time pins
/// - A run of n backslashes followed by `{{` emits 2n+1 backslashes
///   plus `{{`, so `\{{` renders back identically
/// - A run of n >= 2 backslashes not before `{{` emits 2n backslashes
/// - A lone backslash not before `{{` emits unchanged
fn escape_placeholders(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' {
            let start = i;
            while i < chars.len() && chars[i] == '\\' {
                i += 1;
            }
            let n = i - start;
            let follows_opener = i + 1 < chars.len() && chars[i] == '{' && chars[i + 1] == '{';
            let emit = if follows_opener {
                2 * n + 1
            } else if n >= 2 {
                2 * n
            } else {
                1
            };
            for _ in 0..emit {
                out.push('\\');
            }
            if follows_opener {
                out.push_str("{{");
                i += 2;
            }
            continue;
        }
        if chars[i] == '{' && i + 1 < chars.len() && chars[i + 1] == '{' {
            out.push_str("\\{{");
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Generate the command index table from the same metadata registry as
/// the reference body, so the index can never list a removed command
/// (e.g. the stale `RUN_BG` row) or miss a new one.
pub(crate) fn render_index() -> String {
    let mut out = String::new();
    out.push_str(
        "<!-- GENERATED by oxdock-render from oxdock-parser metadata. Do not edit by hand. -->\n",
    );
    out.push_str("## Command Reference\n\n");
    out.push_str(
        "See the [changelog]({{ $global.changelog_url }}) for what changed in each release.\n\n",
    );
    out.push_str("| Command | Syntax |\n");
    out.push_str("| --- | --- |\n");
    for meta in all_metadata() {
        if !meta.in_index {
            continue;
        }
        out.push_str(&format!(
            "| [`{}`](#{}) | `{}` |\n",
            meta.name,
            index_anchor(meta.name),
            escape_table_cell(meta.syntax),
        ));
    }
    out
}

/// Render one argument type cell: canonical types link to the Value types
/// reference; inline alternations stay plain (they are self-describing).
/// Pipes are escaped so `|` alternations cannot split table rows.
fn render_arg_type(arg_type: &ArgType) -> String {
    let label = escape_table_cell(&arg_type.label());
    match arg_type.anchor() {
        Some(anchor) => format!("[`{label}`](#{anchor})"),
        None => format!("`{label}`"),
    }
}

/// Value type reference, generated from the startup descriptors, so the
/// documented types cannot drift from the type system.
/// Argument shapes (`$var`, `KEY=value`) are not value types: they render
/// unlinked in argument tables (like inline `OneOf` alternations) and are
/// documented where they are used (LET, MUTATION, ENV). Rendered as its
/// own generated artifact so templates place it independently of the
/// command body.
pub(crate) fn render_value_types() -> DiagnosticResult<String> {
    let mut out = String::new();
    out.push_str("## Value types\n\n");
    for (name, descriptor) in startup_descriptors() {
        out.push_str(&format!(
            "### {}\n\n{}\n\n",
            escape_placeholders(&format!("Value type: {name}")),
            escape_placeholders(descriptor.docs),
        ));
        if !descriptor.examples.is_empty() {
            out.push_str(&render_examples(descriptor.examples)?);
        }
    }
    out.push('\n');
    Ok(out)
}

fn render_meta(meta: &CommandMeta) -> DiagnosticResult<String> {
    let mut out = String::new();
    out.push_str(&format!("### {}\n\n", meta.name));
    out.push_str(&format!("{}\n\n", escape_placeholders(meta.summary)));
    out.push_str(&format!("**Syntax:** `{}`\n\n", meta.syntax));

    if !meta.description.is_empty() {
        out.push_str(&format!("{}\n\n", escape_placeholders(meta.description)));
    }

    if !meta.args.is_empty() {
        out.push_str("**Arguments:**\n\n");
        out.push_str("| Name | Type | Required | Description |\n");
        out.push_str("| --- | --- | --- | --- |\n");
        for arg in meta.args {
            let req = if arg.required { "yes" } else { "no" };
            // Escape pipes so `|` alternations in type strings (e.g.
            // `SNAPSHOT|LOCAL`) cannot split the row into extra columns
            // on renderers without GitHub's code-span table handling.
            // Canonical types link to the Value types reference below.
            out.push_str(&format!(
                "| `{}` | {} | {} | {} |\n",
                escape_table_cell(arg.name),
                render_arg_type(&arg.arg_type),
                req,
                escape_table_cell(&escape_placeholders(arg.description))
            ));
        }
        out.push('\n');
    }

    if !meta.flags.is_empty() {
        out.push_str("**Flags:**\n\n");
        out.push_str("| Flag | Type | Description |\n");
        out.push_str("| --- | --- | --- |\n");
        for flag in meta.flags {
            out.push_str(&format!(
                "| `{}` | `{}` | {} |\n",
                escape_table_cell(flag.long),
                escape_table_cell(flag.value_type.label()),
                escape_table_cell(&escape_placeholders(flag.description))
            ));
        }
        out.push('\n');
    }

    if let Some(stream) = meta.default_output {
        out.push_str(&format!("**Output:** {:?}\n\n", stream));
    }

    if !meta.examples.is_empty() {
        out.push_str("**Examples:**\n\n");
        out.push_str(&render_examples(meta.examples)?);
    }

    out.push('\n');
    Ok(out)
}

/// Inline code span for prose: the delimiter is one backtick
/// longer than the longest backtick run inside the text, padded
/// with a space on each side when the text starts or ends with
/// a backtick, so diagnostics quoting backticked names stay a
/// single code span under CommonMark.
fn code_span(text: &str) -> String {
    let mut max_run = 0usize;
    let mut run = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            run += 1;
            max_run = max_run.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(max_run + 1);
    if text.starts_with('`') || text.ends_with('`') {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

/// Fence delimiter for one example. Backtick fences cannot carry
/// backticks in the info string (CommonMark inverts the fence), so
/// a needle quoting backticked names rides a tilde fence instead.
/// The run is longer than any same-char run inside the code body.
fn fence_delimiter(info: &str, code: &str) -> String {
    let ch = if info.contains('`') { '~' } else { '`' };
    let mut longest = 0usize;
    let mut run = 0usize;
    for c in code.chars() {
        if c == ch {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    ch.to_string().repeat((longest + 1).max(3))
}

/// Render executable examples as oxdock fences: shared by command
/// and function references, so both execute under docs_conformance.
/// Fences that must fail print their needle as prose: readers see the
/// expected error, and the conformance runner pins it.
fn render_examples(examples: &[Example]) -> DiagnosticResult<String> {
    let mut out = String::new();
    for example in examples {
        out.push_str(&format!("**Example: {}**\n\n", example.name));
        let fence = example
            .fence_meta
            .map_or_else(|| "oxdock".to_string(), |m| format!("oxdock {m}"));
        // Attribute bodies open with a newline (`code = r###"\n...`);
        // strip exactly one like `indoc!` does for command examples,
        // so no blank line follows the fence opener.
        let code = example
            .code
            .strip_prefix('\n')
            .unwrap_or(example.code)
            .trim_end();
        let delimiter = fence_delimiter(&fence, code);
        out.push_str(&format!(
            "{delimiter}{fence}\n{}\n{delimiter}\n\n",
            escape_placeholders(code)
        ));
        // Fences that must fail carry their needle in the info string
        // (invisible once rendered), so print it as prose: readers see
        // the expected error, and the conformance runner pins it.
        if let Some(fence_meta) = example.fence_meta {
            let needle = oxdock_parser::expect_error_from_info(&format!("oxdock {fence_meta}"))?;
            if let Some(needle) = needle {
                out.push_str(&format!(
                    "**Expected error:** {}\n\n",
                    code_span(&escape_placeholders(&needle))
                ));
            }
        }
    }
    Ok(out)
}

pub(crate) fn render_body() -> DiagnosticResult<String> {
    let mut out = String::new();

    // Structural constructs (parsed by PEG rules, documented via the
    // structural registry in oxdock-parser : never hardcoded here).
    let structural = all_structural_metadata();
    let structural_names: HashSet<&str> = structural.iter().map(|meta| meta.name).collect();
    for meta in &structural {
        out.push_str(&render_meta(meta)?);
    }

    // Leaf commands (from declare_commands! metadata), excluding anything
    // already rendered above so every entry appears exactly once.
    for meta in all_metadata() {
        if structural_names.contains(meta.name) {
            continue;
        }
        out.push_str(&render_meta(&meta)?);
    }

    while out.ends_with('\n') {
        out.pop();
    }
    out.push('\n');
    Ok(out)
}

/// Render one function signature from its derived metadata:
/// `NAME($param: TYPE, ...): RET`. Every parameter renders its
/// type (bare `Value` is `ANY`, never a hole); absent return types
/// render no arrow. Closed `#[values]` sets declare literal-union
/// tags, so the type itself spells the set; a bare tag carrying a
/// sidecar `allowed` set renders it after the type instead
/// (`$policy: STRING = "a" | "b"`). Generated from the same tokens
/// as the extractor check. Options-bearing `MAP`
/// parameters render their known keys in record form
/// (`MAP<timeout?: DURATION>`), the same grammar record returns use.
/// Render one closed `#[values]` set: quoted alternation
/// (`"a" | "b"`), quoted because callers pass strings and the
/// extractor matches string literals. Single source for signatures
/// and parameter bullets, so the two can never disagree.
fn render_allowed(values: &[&str]) -> String {
    values
        .iter()
        .map(|value| render_literal_member(value))
        .collect::<Vec<_>>()
        .join(" | ")
}

fn render_signature(meta: &FuncMeta) -> String {
    let params = meta
        .params
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|param| {
            let name = render_param_name(param);
            let rendered = render_param_type(param);
            match param.param_type.as_ref().zip(param.allowed.as_ref()) {
                // A literal-union tag already spells the set: the
                // `allowed` suffix would restate it. Nullable sets
                // (`Union([LiteralUnion, Null])` from `Option<E>`)
                // spell it too, so the shared shape test covers both.
                Some((tag, values)) if !tag.has_literal_union() => {
                    format!("{name}: {} = {}", rendered, render_allowed(values))
                }
                _ => format!("{name}: {rendered}"),
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let returns = meta
        .returns
        .as_ref()
        .map(|tag| format!(": {}", render_tag(tag)))
        .unwrap_or_default();
    format!("{}({}){}", meta.name, params, returns)
}

/// Render one parameter's type: options-bearing `MAP` params name
/// their known keys in the record grammar (`MAP<timeout?: DURATION>`,
/// defaults in nested bullets only), everything else renders its tag
/// structurally. Single source for signatures and parameter bullets,
/// so the two can never disagree.
fn render_param_type(param: &FuncParam) -> String {
    if let Some(keys) = param.options
        && !keys.is_empty()
    {
        let rendered = keys
            .iter()
            .map(|key| {
                format!(
                    "{}{}: {}",
                    key.name,
                    if key.required { "" } else { "?" },
                    render_tag(&key.value),
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        return format!("MAP<{rendered}>");
    }
    param
        .param_type
        .as_ref()
        .map(render_tag)
        .unwrap_or_default()
}

/// Render one parameter's name: a `?` suffix marks an omittable
/// trailing options `MAP` (omission fills `{}`), matching the `?`
/// convention optional options keys and record fields already use.
fn render_param_name(param: &FuncParam) -> String {
    if param.optional {
        format!("${}?", param.name)
    } else {
        format!("${}", param.name)
    }
}

/// Render one tag structurally: shaped tags name their contents
/// (`LIST<MAP>`, `MAP<name: TYPE, ...>`), so the signature shows the
/// generics the extractor enforces instead of the coarse word kind.
/// Single renderer shared with the core (`FUNC_DESCRIBE` output).
fn render_tag(tag: &TypeTag) -> String {
    oxdock_parser::render_structural(tag)
}

/// Render one function's parameter docs: a bullet per parameter with
/// its structural type, plus nested bullets for options keys, plus a
/// returns block naming the return shape and every record field.
/// Bullets derive entirely from typed metadata (names, tags, allowed
/// sets, options keys, return shapes); per-parameter prose, when the
/// author wrote `///` docs on the parameter itself, appends after a
/// colon. Structure never depends on prose, so nothing can vary.
fn render_parameters(meta: &FuncMeta) -> String {
    let params = meta.params.as_deref().unwrap_or(&[]);
    let mut bullets = Vec::new();
    for param in params {
        let mut cell = render_param_type(param);
        // Literal-union tags already spell the set; the suffix
        // stays only for bare tags carrying a sidecar `allowed`.
        // Nullable sets spell it too (see `render_signature`).
        if let Some(values) = param.allowed.as_ref()
            && !param
                .param_type
                .as_ref()
                .is_some_and(TypeTag::has_literal_union)
        {
            cell.push_str(&format!(" = {}", render_allowed(values)));
        }
        let mut bullet = format!("- `{}` (`{cell}`)", render_param_name(param));
        if !param.docs.is_empty() {
            bullet.push_str(&format!(": {}", escape_placeholders(param.docs)));
        }
        if let Some(keys) = param.options {
            for key in keys.iter() {
                bullet.push_str(&format!(
                    "\n  - `{}` (`{}`, {}{})",
                    key.name,
                    render_tag(&key.value),
                    if key.required { "required" } else { "optional" },
                    key.default
                        .map(|default| format!(", default `{default}`"))
                        .unwrap_or_default(),
                ));
            }
        }
        bullets.push(bullet);
    }
    let mut sections = Vec::new();
    if !bullets.is_empty() {
        sections.push(format!("**Parameters:**\n\n{}", bullets.join("\n")));
    }
    if let Some(returns) = meta.returns.as_ref() {
        sections.push(render_returns(returns));
    }
    if sections.is_empty() {
        return String::new();
    }
    format!("{}\n\n", sections.join("\n\n"))
}

/// Render one function's return shape: the structural type plus a
/// nested bullet per record field (optional marks included). Derived
/// entirely from the return tag, like parameters: fixed-shape
/// returns document every property, unknown shapes render bare.
fn render_returns(returns: &TypeTag) -> String {
    let mut out = format!("**Returns:** `{}`", render_tag(returns));
    if let TypeTag::Record(fields, _) = returns {
        out.push('\n');
        for field in fields.iter() {
            out.push_str(&format!(
                "\n  - `{}` (`{}`{})",
                field.name,
                render_tag(&field.ty),
                if field.optional { ", optional" } else { "" },
            ));
            if !field.docs.is_empty() {
                out.push_str(&format!(": {}", escape_placeholders(field.docs)));
            }
        }
    }
    out
}

/// Function reference for one module, generated from its function
/// metadata, so the documented functions cannot drift from the
/// implementation. Staged as its own fragment per plugin README; the
/// STD rendering shares this path through `render_function_reference`.
/// Callable names render verbatim (`MODULE::NAME` for builtins,
/// `MODULE_NAME` for plugin entries, matching the registry).
pub(crate) fn render_plugin_reference(
    metas: &[FuncMeta],
    module: &str,
) -> DiagnosticResult<String> {
    let mut out = String::new();
    out.push_str(&format!(
        "<!-- GENERATED by oxdock-render from {module} function metadata. Do not edit by hand. -->\n",
    ));
    if module == STD_MODULE_NAME {
        out.push_str("## Built-in functions\n\n");
        out.push_str(
            "The STD standard library: built-in functions available to every script. \
             Callable as `MODULE::NAME(...)` in expressions (or bare `NAME(...)` \
             with the module imported via `IMPORT`). Plugin modules \
             ([`NET`, `SSH`, `MARKDOWN`]({{ $global.workspace_url }}#plugin-references)) \
             add more functions the same way, and hosts can extend the language \
             with their own modules \
             ([Extending OxDock from Rust]({{ $global.workspace_url }}#extending-oxdock-from-rust)). \
             Introspectable from scripts with `FUNCTIONS()` and `FUNC_DESCRIBE(name)`.\n\n",
        );
    } else {
        out.push_str("## Functions\n\n");
        out.push_str(
            "Callable as `MODULE::NAME(...)` in expressions (or bare `NAME(...)` \
             with the module imported via `IMPORT`). Introspectable from scripts \
             with `FUNCTIONS()` and `FUNC_DESCRIBE(name)`.\n\n",
        );
    }
    for meta in metas {
        out.push_str(&format!("### {}\n\n", meta.name));
        // Prose first: the description reads immediately below the
        // heading, with the signature and machine detail after it.
        // The full docs already open with the summary line: print
        // whichever carries more, never both stacked.
        if meta.docs.starts_with(meta.summary) && !meta.summary.is_empty() {
            out.push_str(&escape_placeholders(&format!("{}\n\n", meta.docs)));
        } else {
            if !meta.summary.is_empty() {
                out.push_str(&escape_placeholders(&format!("{}\n\n", meta.summary)));
            }
            if !meta.docs.is_empty() {
                out.push_str(&escape_placeholders(&format!("{}\n\n", meta.docs)));
            }
        }
        // No cell escaping: the signature renders inside backticks,
        // which already isolate `|` from table parsing. Escaping here
        // would print a literal backslash (closed `#[values]` sets
        // render `a | b`).
        out.push_str(&format!("**Signature:** `{}`\n\n", render_signature(meta)));
        // Links only, never headings: the `## Contexts` targets live in
        // the dedicated context reference fragment, included exactly once
        // per master, so rendered documents keep a single unambiguous
        // `#context-ast` and `#context-rpn`.
        let contexts = if meta.rpn {
            format!(
                "[`AST`](#{}), [`RPN`](#{})",
                context_anchor("AST"),
                context_anchor("RPN"),
            )
        } else {
            format!("[`AST`](#{}) only", context_anchor("AST"))
        };
        out.push_str(&format!("**Contexts:** {contexts}\n\n"));
        out.push_str(&render_parameters(meta));
        if !meta.examples.is_empty() {
            out.push_str("**Examples:**\n\n");
            out.push_str(&render_examples(meta.examples)?);
        }
    }
    while out.ends_with('\n') {
        out.pop();
    }
    out.push('\n');
    Ok(out)
}

/// Function reference for the STD builtins: the same renderer plugins
/// share, over the `#[oxdock_func]` registry.
pub(crate) fn render_function_reference() -> DiagnosticResult<String> {
    render_plugin_reference(&builtin_function_metas(), STD_MODULE_NAME)
}

/// Plugin handle types, rendered like the startup value types so anchors
/// stay consistent across references. Minted-by and consumed-by lists
/// derive from function metadata (record returns carrying the handle,
/// parameters taking it), so the lifecycle story cannot rot apart from
/// the signatures that enforce it.
pub(crate) fn render_plugin_types(
    descriptors: &[&TypeDescriptor],
    metas: &[FuncMeta],
) -> DiagnosticResult<String> {
    let mut out = String::new();
    out.push_str("## Value types\n\n");
    for descriptor in descriptors {
        out.push_str(&format!(
            "### {}\n\n{}\n\n",
            escape_placeholders(&format!("Value type: {}", descriptor.name)),
            escape_placeholders(descriptor.docs),
        ));
        if !descriptor.examples.is_empty() {
            out.push_str(&render_examples(descriptor.examples)?);
        }
        let mut minted: Vec<&str> = Vec::new();
        let mut consumed: Vec<&str> = Vec::new();
        for meta in metas {
            if meta
                .returns
                .as_ref()
                .is_some_and(|returns| tag_mentions(returns, descriptor))
            {
                minted.push(meta.name.as_str());
            }
            let takes = meta
                .params
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .filter_map(|param| param.param_type.as_ref())
                .any(|tag| tag_mentions(tag, descriptor));
            if takes {
                consumed.push(meta.name.as_str());
            }
        }
        let mut origins = Vec::new();
        if !minted.is_empty() {
            origins.push(format!("Minted by {}", backticked(&minted)));
        }
        if !consumed.is_empty() {
            origins.push(format!("used by {}", backticked(&consumed)));
        }
        if !origins.is_empty() {
            out.push_str(&format!("{}.\n\n", origins.join("; ")));
        }
    }
    while out.ends_with('\n') {
        out.pop();
    }
    out.push('\n');
    Ok(out)
}

/// Whether a tag carries a custom handle descriptor, recursing through
/// compounds: record returns mint the handles nested in their fields.
/// Every non-carrying variant is listed: a new tag fails here until
/// its nesting rule is explicit, so a custom handle can never hide
/// inside an unexamined shape.
fn tag_mentions(tag: &TypeTag, descriptor: &TypeDescriptor) -> bool {
    match tag {
        TypeTag::Custom(other) => std::ptr::eq(*other, descriptor),
        TypeTag::ListOf(inner) | TypeTag::MapOf(inner) | TypeTag::HandleOf(inner) => {
            tag_mentions(inner, descriptor)
        }
        TypeTag::Record(fields, _) => fields
            .iter()
            .any(|field| tag_mentions(&field.ty, descriptor)),
        TypeTag::Union(_, members) => members
            .iter()
            .any(|member| tag_mentions(member, descriptor)),
        TypeTag::String
        | TypeTag::Int
        | TypeTag::Float
        | TypeTag::Bool
        | TypeTag::Null
        | TypeTag::List
        | TypeTag::Map
        | TypeTag::Pipe
        | TypeTag::Handle
        | TypeTag::Void
        | TypeTag::Duration
        | TypeTag::Path
        | TypeTag::Semaphore
        | TypeTag::Permit
        // Literal sets carry plain strings, never descriptors.
        | TypeTag::LiteralUnion(..)
        | TypeTag::Any => false,
    }
}

/// Comma-joined backticked names for origin lines.
fn backticked(names: &[&str]) -> String {
    names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxdock_core::FuncKind;

    /// Emitted templates survive one downstream EXPAND level
    /// byte-identically. EXPAND collapses only `\\` and `\{{`, so
    /// only those runs gain backslashes:
    /// - A run of 2+ doubles wherever it sits
    /// - A lone backslash stays put unless it precedes `{{`
    /// - A bare opener gains its single escape
    #[test]
    fn escape_placeholders_doubles_backslashes_and_escapes_openers() {
        assert_eq!(
            escape_placeholders(r#"NORMALIZE_DIR("some-dir\\sub")"#),
            r#"NORMALIZE_DIR("some-dir\\\\sub")"#,
        );
        assert_eq!(escape_placeholders(r"\{{ x }}"), r"\\\{{ x }}");
        assert_eq!(escape_placeholders("{{ x }}"), r"\{{ x }}");
        assert_eq!(escape_placeholders(r"a\nb"), r"a\nb");
        assert_eq!(escape_placeholders(r"a\\nb"), r"a\\\\nb");
        assert_eq!(escape_placeholders(r"a\\\nb"), r"a\\\\\\nb");
    }

    #[test]
    fn optional_param_renders_question_mark() {
        // The `?` suffix is the only marker omittability gets: pin it
        // literally in both surfaces, not via self-rendered output.
        let meta = FuncMeta {
            name: "NET_FETCH".to_string(),
            module: "NET".to_string(),
            kind: FuncKind::HostCtx,
            params: Some(vec![
                FuncParam {
                    name: "url".to_string(),
                    param_type: Some(TypeTag::String),
                    allowed: None,
                    docs: "",
                    options: None,
                    optional: false,
                },
                FuncParam {
                    name: "options".to_string(),
                    param_type: Some(TypeTag::Map),
                    allowed: None,
                    docs: "",
                    options: None,
                    optional: true,
                },
            ]),
            returns: Some(TypeTag::String),
            rpn: false,
            summary: "",
            docs: "",
            examples: &[],
        };
        let signature = render_signature(&meta);
        assert!(
            signature.contains("$options?: MAP"),
            "signature must mark the omittable param: {signature}"
        );
        assert!(
            !signature.contains("$url?"),
            "required params stay unmarked: {signature}"
        );
        let params = render_parameters(&meta);
        assert!(
            params.contains("`$options?` (`MAP`)"),
            "bullet must mark the omittable param: {params}"
        );
    }

    #[test]
    fn unions_render_structurally_everywhere() {
        // Single-renderer rule: docs spell exactly what
        // `render_structural` spells, in signatures, bullets, and
        // returns alike. No docs-local union formatter exists.
        use oxdock_parser::Field;
        use std::sync::Arc;
        let string_path = oxdock_parser::union_tag!(String, Path);
        let list_union = TypeTag::ListOf(Arc::new(oxdock_parser::union_tag!(Int, String)));
        let map_union = TypeTag::MapOf(Arc::new(oxdock_parser::union_tag!(Int, String)));
        let record_union = TypeTag::Record(
            Arc::from([Field {
                name: "target".to_string(),
                ty: string_path.clone(),
                docs: "",
                optional: false,
                default: None,

                alias: None,
            }]),
            false,
        );
        for tag in [&string_path, &list_union, &map_union, &record_union] {
            assert_eq!(
                render_tag(tag),
                oxdock_parser::render_structural(tag),
                "docs delegate, never reformat"
            );
        }
        assert_eq!(render_tag(&list_union), "LIST<INT|STRING>");
        assert_eq!(render_tag(&map_union), "MAP<INT|STRING>");
        assert_eq!(render_tag(&record_union), "MAP<target: STRING|PATH>");
        let meta = FuncMeta {
            name: "T::F".to_string(),
            module: "T".to_string(),
            kind: FuncKind::HostPure,
            params: Some(vec![
                FuncParam {
                    name: "pattern".to_string(),
                    param_type: Some(string_path),
                    allowed: None,
                    docs: "",
                    options: None,
                    optional: false,
                },
                FuncParam {
                    name: "items".to_string(),
                    param_type: Some(list_union),
                    allowed: None,
                    docs: "",
                    options: None,
                    optional: false,
                },
            ]),
            returns: Some(record_union),
            rpn: false,
            summary: "",
            docs: "",
            examples: &[],
        };
        let signature = render_signature(&meta);
        assert!(
            signature.contains("$pattern: STRING|PATH"),
            "signature names the set: {signature}"
        );
        assert!(
            signature.contains("$items: LIST<INT|STRING>"),
            "signature nests the set: {signature}"
        );
        assert!(
            signature.contains(": MAP<target: STRING|PATH>"),
            "returns name the set: {signature}"
        );
        let params = render_parameters(&meta);
        assert!(
            params.contains("`$pattern` (`STRING|PATH`)"),
            "bullet names the set: {params}"
        );
        assert!(
            params.contains("**Returns:** `MAP<target: STRING|PATH>`"),
            "returns block names the set: {params}"
        );
    }

    #[test]
    fn nullable_literal_enum_param_does_not_duplicate_allowed_set() {
        // `Option<E>` params carry `Union([LiteralUnion, Null])`
        // plus the sidecar `allowed` set the type already spells:
        // neither surface may append `= "fast-path" | "slow-path"`
        // a second time. A bare `STRING` tag with the same sidecar
        // still renders the suffix (the adjacent legal shape).
        let mode = TypeTag::union(vec![
            TypeTag::literal_union(vec!["fast-path".to_string(), "slow-path".to_string()]),
            TypeTag::Null,
        ]);
        let meta = FuncMeta {
            name: "T::F".to_string(),
            module: "T".to_string(),
            kind: FuncKind::HostPure,
            params: Some(vec![
                FuncParam {
                    name: "mode".to_string(),
                    param_type: Some(mode),
                    allowed: Some(&["fast-path", "slow-path"]),
                    docs: "",
                    options: None,
                    optional: true,
                },
                FuncParam {
                    name: "policy".to_string(),
                    param_type: Some(TypeTag::String),
                    allowed: Some(&["fast-path", "slow-path"]),
                    docs: "",
                    options: None,
                    optional: false,
                },
            ]),
            returns: Some(TypeTag::String),
            rpn: false,
            summary: "",
            docs: "",
            examples: &[],
        };
        let signature = render_signature(&meta);
        assert!(
            signature.contains("$mode?: \"fast-path\" | \"slow-path\"|NULL"),
            "nullable set spells once: {signature}"
        );
        assert!(
            !signature.contains("|NULL = "),
            "no duplicate allowed suffix after the nullable set: {signature}"
        );
        assert_eq!(
            signature.matches("\"fast-path\"").count(),
            2,
            "mode spells its set once, policy suffix names it once: {signature}"
        );
        assert!(
            signature.contains("$policy: STRING = \"fast-path\" | \"slow-path\""),
            "bare tag still renders the sidecar suffix: {signature}"
        );
        let params = render_parameters(&meta);
        assert!(
            params.contains("`$mode?` (`\"fast-path\" | \"slow-path\"|NULL`)"),
            "bullet spells the nullable set once: {params}"
        );
        assert!(
            params.contains("`$policy` (`STRING = \"fast-path\" | \"slow-path\"`)"),
            "bullet still renders the bare-tag suffix: {params}"
        );
    }

    #[test]
    fn body_has_all_commands() {
        let body = render_body().expect("render");
        for meta in all_metadata() {
            assert!(
                body.contains(&format!("### {}", meta.name)),
                "missing section for command {}",
                meta.name
            );
        }
    }

    #[test]
    fn body_has_structural_constructs() {
        // Derived from the registry : not a hardcoded list : so adding a
        // structural entry automatically extends this check.
        let body = render_body().expect("render");
        for meta in all_structural_metadata() {
            assert!(
                body.contains(&format!("### {}", meta.name)),
                "missing section for structural construct {}",
                meta.name
            );
        }
    }

    #[test]
    fn failing_examples_render_their_expected_error() {
        // Fences that must fail carry the needle only in the info string,
        // which renderers hide: the prose line below is what readers see.
        let body = render_body().expect("render");
        assert!(
            body.contains("**Expected error:** `undefined variable`"),
            "LET no-hoisting example must print its needle"
        );
        assert!(
            body.contains("**Expected error:** `EXIT requested with code 0`"),
            "EXIT example must print its needle"
        );
    }

    #[test]
    fn expected_error_code_span_survives_inner_backticks() {
        assert_eq!(code_span("undefined variable"), "`undefined variable`");
        assert_eq!(
            code_span("TypeMismatch: expected `STRING`, got `NULL`"),
            "`` TypeMismatch: expected `STRING`, got `NULL` ``"
        );
        assert_eq!(code_span("`already quoted`"), "`` `already quoted` ``");
        assert_eq!(code_span("run ``x`` now"), "```run ``x`` now```");
    }

    #[test]
    fn backticked_needle_renders_tilde_fence_and_round_trips() {
        // A needle quoting backticked names cannot ride a backtick
        // fence: CommonMark inverts it, blinding extraction and
        // handing rustdoc an unlabeled block. The tilde fence keeps
        // the full needle in the info string.
        let rendered = render_examples(&[Example {
            name: "binding fails",
            fence_meta: Some("expect_error:\"TypeMismatch: expected `STRING`, got `NULL`\""),
            code: "\nLET $s: STRING = null\nECHO $s\n",
        }])
        .expect("render");
        assert!(
            rendered.starts_with("**Example: binding fails**\n\n~~~oxdock expect_error:\"TypeMismatch: expected `STRING`, got `NULL`\"\n"),
            "backticked needle must ride a tilde fence: {rendered}"
        );
        let blocks = oxdock_parser::extract_fenced_blocks(&rendered, "oxdock").expect("extract");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].body, "LET $s: STRING = null\nECHO $s");
        assert_eq!(
            blocks[0].metadata.expect_error.as_deref(),
            Some("TypeMismatch: expected `STRING`, got `NULL`")
        );
        let plain = render_examples(&[Example {
            name: "plain",
            fence_meta: Some("expect_error:\"undefined variable\""),
            code: "\nECHO $missing\n",
        }])
        .expect("render");
        assert!(
            plain.contains("\n```oxdock expect_error:\"undefined variable\"\n"),
            "plain needle must keep the backtick fence: {plain}"
        );
        // Bodies carrying a fence run widen the delimiter past it,
        // on both fence characters, or the body line would close
        // the block early.
        let tilde_body = render_examples(&[Example {
            name: "tilde body",
            fence_meta: Some("expect_error:\"TypeMismatch: expected `STRING`, got `NULL`\""),
            code: "\nECHO before\n~~~\nECHO after\n",
        }])
        .expect("render");
        assert!(
            tilde_body.contains(
                "\n~~~~oxdock expect_error:\"TypeMismatch: expected `STRING`, got `NULL`\"\n"
            ),
            "tilde run in body must widen the tilde fence: {tilde_body}"
        );
        let tilde_blocks =
            oxdock_parser::extract_fenced_blocks(&tilde_body, "oxdock").expect("extract");
        assert_eq!(tilde_blocks.len(), 1);
        assert_eq!(tilde_blocks[0].body, "ECHO before\n~~~\nECHO after");
        let tick_body = render_examples(&[Example {
            name: "tick body",
            fence_meta: Some("expect_error:\"undefined variable\""),
            code: "\nECHO before\n```\nECHO after\n",
        }])
        .expect("render");
        assert!(
            tick_body.contains("\n````oxdock expect_error:\"undefined variable\"\n"),
            "backtick run in body must widen the backtick fence: {tick_body}"
        );
        let tick_blocks =
            oxdock_parser::extract_fenced_blocks(&tick_body, "oxdock").expect("extract");
        assert_eq!(tick_blocks.len(), 1);
        assert_eq!(tick_blocks[0].body, "ECHO before\n```\nECHO after");
    }

    #[test]
    fn metadata_names_are_unique() {
        // A command registered in both the leaf and structural registries
        // would render twice (or be shadowed by the skip filter). Structural
        // entries must live in exactly one registry.
        let mut seen = HashSet::new();
        for meta in all_metadata() {
            assert!(
                seen.insert(meta.name),
                "duplicate metadata entry for {}",
                meta.name
            );
        }
    }

    #[test]
    fn escape_table_cell_escapes_pipes() {
        assert_eq!(
            escape_table_cell("WORKSPACE SNAPSHOT|LOCAL"),
            "WORKSPACE SNAPSHOT\\|LOCAL"
        );
        assert_eq!(escape_table_cell("RUN <command...>"), "RUN <command...>");
    }

    #[test]
    fn index_lists_every_command_exactly_once() {
        // The index table is the drift detector for the command list: a
        // removed command must disappear and a new one must appear, with no
        // hand-maintained rows to forget. Entries with no typable keyword
        // (MUTATION documents `$var = <expr>`) stay in the body but out
        // of the index.
        let body = render_index();
        for meta in all_metadata() {
            let row = format!("| [`{}`](#{}) |", meta.name, index_anchor(meta.name));
            if meta.in_index {
                assert!(
                    body.matches(&row).count() == 1,
                    "index must list {} exactly once",
                    meta.name
                );
            } else {
                assert!(
                    !body.contains(&row),
                    "index must not list non-keyword entry {}",
                    meta.name
                );
            }
        }
        assert!(
            !body.contains("RUN_BG"),
            "index must not contain removed commands"
        );
    }

    #[test]
    fn function_reference_covers_every_builtin() {
        // Derived from the `#[oxdock_func]` registry, not a hardcoded
        // list, so adding a builtin automatically extends this check.
        let reference = render_function_reference().expect("reference renders");
        for meta in builtin_function_metas() {
            assert!(
                reference.contains(&format!("### {}", meta.name)),
                "missing section for function {}",
                meta.name
            );
            assert!(
                reference.contains(&render_signature(&meta)),
                "missing signature for function {}",
                meta.name
            );
        }
        for name in [
            "STD::TYPES",
            "STD::TYPE_DESCRIBE",
            "STD::FUNCTIONS",
            "STD::FUNC_DESCRIBE",
            "STD::GLOB",
        ] {
            assert!(
                reference.contains(&format!("### {name}")),
                "function reference must document {name}",
            );
        }
        let glob = reference
            .split("### STD::GLOB")
            .nth(1)
            .expect("GLOB section renders");
        assert!(
            glob.contains("**Contexts:** [`AST`](#context-ast), [`RPN`](#context-rpn)"),
            "RPN-capable functions must link both contexts",
        );
        let types = reference
            .split("### STD::TYPES\n")
            .nth(1)
            .expect("TYPES section renders");
        assert!(
            types.contains("**Contexts:** [`AST`](#context-ast) only"),
            "AST-only functions must link their restriction",
        );
        // Decoupling: function fragments emit links only. The `## Contexts`
        // targets live in the dedicated context reference fragment, included
        // exactly once per master, so rendered documents keep one target.
        assert!(
            !reference.contains("## Contexts"),
            "function reference must not carry its own context section",
        );
        assert!(
            !reference.contains("### Context:"),
            "function reference must not carry context subsections",
        );
    }

    #[test]
    fn context_reference_renders_one_section_with_both_contexts() {
        let contexts = render_context_reference();
        assert_eq!(
            contexts.matches("## Contexts").count(),
            1,
            "exactly one context section: {contexts}",
        );
        for name in ["AST", "RPN"] {
            assert!(
                contexts.contains(&format!("### Context: {name}")),
                "context reference must document {name}: {contexts}",
            );
        }
        // Self contained: no outbound in-page links, so the section renders
        // identically in plugin READMEs that lack the host extension essay.
        assert!(
            !contexts.contains("](#"),
            "context section must not link outside itself: {contexts}",
        );
    }

    #[test]
    fn every_math_op_renders() {
        // Pins the exact bytes the live lowering demo shows. The renderer
        // match is exhaustive, so a new `MathOp` breaks compilation until
        // its rendering exists; this test then pins the new bytes too.
        use oxdock_core::Value;
        let cases = [
            (MathOp::PushConst(Value::int(2)), "PushConst(2)"),
            (
                MathOp::Load {
                    name: "a".to_string(),
                },
                "LoadVar($a)",
            ),
            (
                MathOp::Load {
                    name: "C".to_string(),
                },
                "LoadVar($C)",
            ),
            (
                MathOp::LoadEnv(oxdock_fs::env::os::unix::HOME.to_string()),
                "LoadEnv(env:HOME)",
            ),
            (
                MathOp::LoadKeyPath {
                    base: "m".to_string(),
                    keys: vec!["key".to_string(), "0".to_string()],
                },
                "LoadKeyPath($m.key.0)",
            ),
            (
                MathOp::LoadKeyPath {
                    base: "C".to_string(),
                    keys: vec!["key".to_string()],
                },
                "LoadKeyPath($C.key)",
            ),
            (
                MathOp::Call {
                    name: "STD::ABS".to_string(),
                    arity: 1,
                },
                "Call(STD::ABS/1)",
            ),
            (
                MathOp::Inspect {
                    name: "x".to_string(),
                },
                "Inspect($x)",
            ),
            (
                MathOp::Inspect {
                    name: "C".to_string(),
                },
                "Inspect($C)",
            ),
            (MathOp::Neg, "Neg"),
            (MathOp::Add, "Add"),
            (MathOp::Sub, "Sub"),
            (MathOp::Mul, "Mul"),
            (MathOp::Div, "Div"),
            (MathOp::Mod, "Mod"),
            (MathOp::Lt, "Lt"),
            (MathOp::Le, "Le"),
            (MathOp::Gt, "Gt"),
            (MathOp::Ge, "Ge"),
            (MathOp::Eq, "Eq"),
            (MathOp::Ne, "Ne"),
        ];
        for (op, expected) in cases {
            assert_eq!(render_math_op(&op), expected, "op renders as {expected}");
        }
    }

    #[test]
    fn lowered_math_shows_real_ops_folding_and_fallback() {
        let program = render_lowered_math("$a + 2 * $b").expect("lowers");
        assert_eq!(
            program,
            indoc::indoc! {r#"
                ```text
                `$a + 2 * $b` lowers to 5 ops:
                1. LoadVar($a)
                2. PushConst(2)
                3. LoadVar($b)
                4. Mul
                5. Add
                ```"#}
        );
        let folded = render_lowered_math("1 + 2 * 3").expect("folds");
        assert_eq!(
            folded,
            indoc::indoc! {r#"
                ```text
                `1 + 2 * 3` folds to the literal `7` at parse time: no ops are emitted
                ```"#}
        );
        let tree = render_lowered_math("!$ready").expect("stays a tree");
        assert!(
            tree.contains("has no RPN encoding and stays a tree node"),
            "fallback names itself: {tree}"
        );
        let padded = render_lowered_math("  $a + 2 * $b\n").expect("padded lowers");
        assert!(
            padded.contains("1. LoadVar($a)"),
            "padded input lowers like trimmed input: {padded}"
        );
        assert!(
            render_lowered_math("F($b)").is_err(),
            "calls need imports and fail in the empty demo scope",
        );
    }

    #[test]
    fn context_anchors_match_github_heading_slugs() {
        // `### Context: AST` slugs to `#context-ast` under GitHub rules
        // (lowercase, colon dropped, space to dash), which is what the
        // `**Contexts:**` links point at.
        assert_eq!(context_anchor("AST"), "context-ast");
        assert_eq!(context_anchor("RPN"), "context-rpn");
    }
}
