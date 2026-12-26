//! Render engine builtins for artifact pipelines.
//!
//! The renderer's own primitives: fragment keys and fragment
//! expansion. Map assembly (`MAP_SET`, `HAS_KEY`) and manifest encoding
//! (`TO_JSON`) live in STD; domain content comes from plugins (`OXDOCK`,
//! `RUST`, `MARKDOWN`, ...). A pipeline for a project outside OxDock
//! registers these plus its own domain plugins and nothing else.

use std::collections::{BTreeMap, HashMap};

use oxdock_core::{HostModule, OxDockFn, StepCtx, TypeTag, Value};
use oxdock_diagnostics::DiagnosticResult;
use oxdock_func_macro::oxdock_func;
use oxdock_process::ProcessManager;

use crate::diagnostics as render_diag;

/// Placeholder key for a fragment path: file name up to the first dot,
/// so `intro.md.tmpl` and `intro.md` both resolve as `intro`. Keys stay
/// `[A-Za-z0-9_-]` so every placeholder stays readable; anything else
/// fails with a rename hint instead of producing a placeholder nobody
/// can type with confidence.
#[oxdock_func(pure, returns = TypeTag::String)]
fn file_stem(#[union(String, Path)] path: Value) -> DiagnosticResult<Value> {
    let text = match path.as_str() {
        Some(s) => s.to_string(),
        None => path
            .as_path()
            .expect("union extractor admits STRING|PATH")
            .to_string_lossy()
            .to_string(),
    };
    let file = text.rsplit('/').next().unwrap_or(&text);
    let stem = file.split('.').next().unwrap_or("");
    if stem.is_empty()
        || !stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(render_diag::fragment_unsafe_stem(&text));
    }
    Ok(Value::string(stem.to_string()))
}

/// Expand one template with the stock streaming expander over a
/// caller-built scope: `vars` supplies every `$name` placeholder and
/// `env` supplies every `{{ env:KEY }}` one, so no variable name is
/// hardcoded here and each pipeline maps its own conventions. Then drop
/// one trailing newline: the placeholder line in the master template
/// supplies the line structure back, which keeps master assembly
/// byte-identical to plain concatenation. The scope assembly plus the
/// newline strip are this wrapper's whole job over core `EXPAND`.
/// Placeholder calls dispatch through the live registry snapshot, the
/// same table generic `EXPAND` uses: no module or function name is
/// hardcoded here, so `{{ MARKDOWN::MAP_TO_MD_TABLE($var) }}` and any
/// future pure helper resolve identically in every expansion scope.
#[oxdock_func(returns = TypeTag::String)]
fn expand_template<P: ProcessManager>(
    cx: &mut StepCtx<P>,
    raw: String,
    vars: BTreeMap<String, Value>,
    env: BTreeMap<String, Value>,
) -> DiagnosticResult<Value> {
    // Open maps (the extractor verified both above): re-wrap for the
    // shared fragment path, which keeps its own checks (non-STRING
    // env values fail naming the key) for direct callers.
    render_fragment(
        &raw,
        &Value::map(vars),
        &Value::map(env),
        Some(cx.pure_functions()),
    )
}

/// Fragment expansion over an explicit scope and call table. Pure over
/// its inputs so tests drive it without engine state: pass `None` for
/// plain key path scope, or `Some` shared table to enable
/// `{{ MODULE::FUNC(args) }}` calls. Lookup is nested by module and
/// function with zero allocation; the known-functions listing builds
/// only on failure.
pub(crate) fn render_fragment(
    raw: &str,
    vars: &Value,
    env: &Value,
    calls: Option<std::sync::Arc<oxdock_core::PureTable>>,
) -> DiagnosticResult<Value> {
    let vars_map = vars
        .as_map()
        .ok_or_else(|| render_diag::expand_vars_not_map(vars.type_name()))?;
    let env_map = env
        .as_map()
        .ok_or_else(|| render_diag::expand_env_not_map(env.type_name()))?;
    let mut inherit = HashMap::new();
    for (key, value) in env_map.iter() {
        let text = value
            .as_str()
            .ok_or_else(|| render_diag::expand_env_key_not_string(key, value.type_name()))?;
        inherit.insert(key.clone(), text.to_string());
    }
    let mut scope = HashMap::new();
    for (key, value) in vars_map.iter() {
        scope.insert(key.clone(), value.clone());
    }
    let call_resolver = calls.map(oxdock_core::placeholder_resolver);
    // Single owner: classification plus dispatch live in
    // `oxdock_core`; the writer only scans delimiters.
    let resolver =
        oxdock_core::streaming_placeholder_resolver(oxdock_core::StreamingResolveInput {
            overrides: HashMap::new(),
            env: inherit,
            vars: scope,
            calls: call_resolver,
        });
    let mut expander = oxdock_process::StreamingExpand::writer(
        oxdock_process::TemplateDelimiters::default(),
        resolver,
    );
    let mut out = Vec::with_capacity(raw.len());
    expander.process_bytes(raw.as_bytes(), &mut out)?;
    expander.flush(&mut out)?;
    let mut text = String::from_utf8(out).map_err(|_| render_diag::expand_not_utf8())?;
    if text.ends_with('\n') {
        text.pop();
    }
    Ok(Value::string(text))
}

/// Wsroot-relative parent directory of an absolute template path:
/// the `GENERATED by ... from ...` line source. Pure path math, no
/// filesystem reads: the lifecycle already resolved both sides, and
/// templates must never see host-absolute paths in checked-in output.
/// A template sitting directly under the workspace root yields an
/// empty directory, which banners render as no footer. Fails closed
/// when the template escapes the workspace root.
#[oxdock_func(pure, returns = TypeTag::String)]
fn template_dir(wsroot: String, abspath: String) -> DiagnosticResult<Value> {
    // Native separators first: Windows hands this function backslash
    // paths, and every operation below assumes forward slashes.
    let root = oxdock_fs::to_forward_slashes(&wsroot);
    let root = root.trim_end_matches('/');
    let abs = oxdock_fs::to_forward_slashes(&abspath);
    let rest = abs
        .strip_prefix(&format!("{root}/"))
        .ok_or_else(|| render_diag::template_escapes_root(&abspath))?;
    let parent = rest.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
    Ok(Value::string(parent.to_string()))
}

/// The render engine builtins, registered unconditionally by
/// `crate::run` alongside whichever domain plugins a pipeline needs.
pub fn module<P: ProcessManager>() -> HostModule<P> {
    HostModule {
        name: "RENDER_ENGINE".to_string(),
        funcs: vec![
            FileStem::registration(),
            TemplateDir::registration(),
            ExpandTemplate::registration(),
        ],
        types: vec![],
        record_schemas: vec![],
        literal_types: vec![],
        states: Vec::new(),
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
                .collect(),
        )
    }

    #[test]
    fn template_dir_names_wsroot_relative_parent() {
        let dir = |wsroot: &str, abs: &str| {
            super::template_dir(wsroot.to_string(), abs.to_string())
                .expect("dir")
                .as_str()
                .expect("string")
                .to_string()
        };
        assert_eq!(
            dir(
                "/repo",
                "/repo/.oxdock/template/github-actions/setup-action/action.yml.tmpl"
            ),
            ".oxdock/template/github-actions/setup-action"
        );
        // Trailing slash on the root changes nothing.
        assert_eq!(
            dir("/repo/", "/repo/.oxdock/template/cli/run-sh.tmpl"),
            ".oxdock/template/cli"
        );
        // Outside the root fails closed; directly under the root
        // yields no directory (banners render that as no footer).
        // Backslash separators normalize first, so Windows native
        // paths resolve exactly like forward-slash ones.
        assert!(super::template_dir("/repo".to_string(), "/elsewhere/a.tmpl".to_string()).is_err());
        assert_eq!(
            super::template_dir(
                "C:\\repo".to_string(),
                "C:\\repo\\.oxdock\\template\\github-actions\\setup-action\\action.yml.tmpl"
                    .to_string()
            )
            .expect("backslash root")
            .as_str(),
            Some(".oxdock/template/github-actions/setup-action")
        );
        assert_eq!(
            super::template_dir("C:\\".to_string(), "C:\\a.tmpl".to_string())
                .expect("backslash drive root")
                .as_str(),
            Some("")
        );
        assert_eq!(
            super::template_dir("/repo".to_string(), "/repo/a.tmpl".to_string())
                .expect("root template")
                .as_str(),
            Some("")
        );
    }

    #[test]
    fn expand_template_declares_map_shapes() {
        // Both maps stay open: `vars` holds arbitrary values and
        // `env` holds STRINGs built with `MAP_SET` (which returns
        // `MAP<ANY>`), so a narrowed `MAP<STRING>` env would reject
        // every pipeline-built map at static time. The fragment
        // path checks STRING-ness at runtime naming the key, so
        // the signature stays the check.
        let meta =
            match <ExpandTemplate as OxDockFn<oxdock_process::ShellProcessManager>>::registration()
            {
                oxdock_core::HostRegistration::Pure { meta, .. } => meta,
                oxdock_core::HostRegistration::Stateful { meta, .. } => meta,
                oxdock_core::HostRegistration::Both { meta, .. } => meta,
            };
        let shape = |name: &str| {
            meta.params
                .as_deref()
                .expect("params")
                .iter()
                .find(|param| param.name == name)
                .unwrap_or_else(|| panic!("param {name} exists"))
                .param_type
                .as_ref()
                .map(oxdock_parser::render_structural)
                .unwrap_or_default()
        };
        assert_eq!(shape("vars"), "MAP<ANY>");
        assert_eq!(shape("env"), "MAP<ANY>");
    }

    #[test]
    fn stem_strips_compound_extensions() {
        let stem = |rel: &str| {
            file_stem(Value::string(rel.to_string()))
                .expect("stem")
                .as_str()
                .expect("string")
                .to_string()
        };
        assert_eq!(stem("a/b/intro.md.tmpl"), "intro");
        assert_eq!(stem("x/y.md"), "y");
        assert_eq!(stem("header.md.tmpl"), "header");
        assert_eq!(stem("a/quick-start.md"), "quick-start");
    }

    #[test]
    fn stem_rejects_placeholder_hostile_names() {
        assert!(file_stem(Value::string("a/usage-(build.rs).md".to_string())).is_err());
        assert!(file_stem(Value::string("a/.md".to_string())).is_err());
    }

    #[test]
    fn fragment_expansion_mirrors_pipeline_scope() {
        let vars = map(&[
            (
                "global",
                map(&[("workspace", Value::string("OxDock".to_string()))]),
            ),
            ("ctx", map(&[("name", Value::string("oxdock".to_string()))])),
        ]);
        let env = map(&[("CRATE_VERSION", Value::string("1.2.3".to_string()))]);
        let out = render_fragment(
            "# {{ $ctx.name }} {{ $global.workspace }} {{ env:CRATE_VERSION }}\n",
            &vars,
            &env,
            None,
        )
        .expect("expand");
        assert_eq!(out.as_str().expect("string"), "# oxdock OxDock 1.2.3");
    }

    #[test]
    fn fragment_expansion_uses_caller_scope_keys() {
        // No variable name is hardcoded in the engine: a pipeline maps
        // whatever conventions it wants through the vars and env maps.
        let vars = map(&[("who", Value::string("ada".to_string()))]);
        let env = map(&[("RELEASE", Value::string("7".to_string()))]);
        let out =
            render_fragment("# {{ $who }} {{ env:RELEASE }}\n", &vars, &env, None).expect("expand");
        assert_eq!(out.as_str().expect("string"), "# ada 7");
    }

    #[test]
    fn fragment_expansion_rejects_non_map_scope() {
        let env = Value::map(BTreeMap::new());
        let err = render_fragment("hi\n", &Value::string("nope".to_string()), &env, None)
            .expect_err("vars must be a map");
        assert!(format!("{err:#}").contains("vars"));
        let vars = Value::map(BTreeMap::new());
        let err =
            render_fragment("hi\n", &vars, &Value::int(1), None).expect_err("env must be a map");
        assert!(format!("{err:#}").contains("env"));
    }

    #[test]
    fn fragment_expansion_rejects_non_string_env() {
        let vars = Value::map(BTreeMap::new());
        let env = map(&[("KEY", Value::int(1))]);
        let err = render_fragment("hi\n", &vars, &env, None).expect_err("env must be strings");
        assert!(format!("{err:#}").contains("KEY"));
    }

    #[test]
    fn fragment_expansion_keeps_doc_examples_literal() {
        let empty = Value::map(BTreeMap::new());
        let out =
            render_fragment("write `\\{{ $var }}` here\n", &empty, &empty, None).expect("expand");
        assert_eq!(out.as_str().expect("string"), "write `{{ $var }}` here");
    }

    /// Explicit call table for fragment tests: the qualified name below
    /// is test input data, not dispatch logic. Production passes the
    /// live registry snapshot instead of naming anything.
    fn markdown_call_table() -> std::sync::Arc<oxdock_core::PureTable> {
        let mut markdown = HashMap::new();
        markdown.insert(
            "MAP_TO_MD_TABLE".to_string(),
            Arc::new(|args: Vec<Value>| {
                if args.len() != 1 {
                    return Err(oxdock_diagnostics::Diagnostic::new(
                        "test.render.arity",
                        format!("MAP_TO_MD_TABLE expects 1 argument, got {}", args.len()),
                        oxdock_diagnostics::Diagnostic::make_fields(&[]),
                    ));
                }
                let table = oxdock_markdown_plugin::markdown::map_to_table(&args[0])?;
                Ok(Value::string(table))
            }) as oxdock_core::PureFn,
        );
        let mut table = HashMap::new();
        table.insert("MARKDOWN".to_string(), markdown);
        std::sync::Arc::new(table)
    }

    #[test]
    fn fragment_placeholder_call_renders_markdown_table() {
        let vars = map(&[(
            "ctx",
            map(&[(
                "skills",
                Value::list(vec![
                    map(&[
                        ("language", Value::string("rust".to_string())),
                        ("level", Value::string("advanced".to_string())),
                    ]),
                    map(&[
                        ("language", Value::string("toml".to_string())),
                        ("note", Value::string("learning".to_string())),
                    ]),
                ]),
            )]),
        )]);
        let env = Value::map(BTreeMap::new());
        let table = markdown_call_table();
        let out = render_fragment(
            indoc::indoc! {r#"
                # Skills
                {{ MARKDOWN::MAP_TO_MD_TABLE($ctx.skills) }}
            "#},
            &vars,
            &env,
            Some(table),
        )
        .expect("expand");
        assert_eq!(
            out.as_str().expect("string"),
            indoc::indoc! {r#"
                # Skills
                | language | level    | note     |
                | -------- | -------- | -------- |
                | rust     | advanced |          |
                | toml     |          | learning |
            "#}
        );
    }

    /// Banner-shaped call table for fragment tests: returns the
    /// body argument verbatim, so tests pin scanner and arg
    /// lowering without the real `COMMENT` plugin registration.
    fn banner_call_table() -> std::sync::Arc<oxdock_core::PureTable> {
        let mut comment = HashMap::new();
        comment.insert(
            "BANNER".to_string(),
            Arc::new(|args: Vec<Value>| {
                if args.len() != 4 {
                    return Err(oxdock_diagnostics::Diagnostic::new(
                        "test.render.arity",
                        format!("BANNER expects 4 arguments, got {}", args.len()),
                        oxdock_diagnostics::Diagnostic::make_fields(&[]),
                    ));
                }
                Ok(args[1].clone())
            }) as oxdock_core::PureFn,
        );
        let mut table = HashMap::new();
        table.insert("COMMENT".to_string(), comment);
        std::sync::Arc::new(table)
    }

    #[test]
    fn banner_body_github_expression_renders_literally() {
        // Regression for the banner-expression break: a `${{ }}`
        // expression inside the `"""` body must not close the
        // placeholder, and the `\{{` escape spelling folds to the
        // same literal braces as the plain spelling.
        let vars = map(&[("template_dir", Value::string(String::new()))]);
        let env = Value::map(BTreeMap::new());
        let table = banner_call_table();
        for raw in [
            indoc::indoc! {r##"
                {{ COMMENT::BANNER(
                    "Title",
                    """
                    Only (`if: $\{{ inputs.x }}`) runs.
                    """,
                    "#",
                    $template_dir)
                }}
            "##},
            indoc::indoc! {r##"
                {{ COMMENT::BANNER(
                    "Title",
                    """
                    Only (`if: ${{ inputs.x }}`) runs.
                    """,
                    "#",
                    $template_dir)
                }}
            "##},
        ] {
            let out = render_fragment(raw, &vars, &env, Some(table.clone()))
                .expect("banner with expression in body must render");
            assert_eq!(
                out.as_str().expect("string"),
                "Only (`if: ${{ inputs.x }}`) runs.",
                "template: {raw}"
            );
        }
    }

    #[test]
    fn oversized_placeholder_fails_closed() {
        // Past the scan cap with no closer, fragment expansion
        // errors with the keyed diagnostic instead of leaking the
        // unexpanded placeholder into generated output.
        let empty = Value::map(BTreeMap::new());
        let mut raw = "{{ ".to_string();
        raw.extend(std::iter::repeat_n('x', 64 * 1024 + 1));
        let err = render_fragment(&raw, &empty, &empty, None)
            .expect_err("oversized placeholder must fail");
        assert_eq!(
            err.key(),
            oxdock_process::diagnostics::placeholder_too_large(64 * 1024, "").key()
        );
    }

    #[test]
    fn fragment_placeholder_call_rejects_unknown_functions() {
        let empty = Value::map(BTreeMap::new());
        let table = markdown_call_table();
        let err = render_fragment("{{ NOPE::MISSING(\"hi\") }}", &empty, &empty, Some(table))
            .expect_err("unknown must fail");
        assert!(format!("{err:#}").contains("NOPE::MISSING"));
    }
}
