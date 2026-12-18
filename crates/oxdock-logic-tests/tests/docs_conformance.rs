use anyhow::{Context, Result, bail};
use line_ending::LineEnding;
use oxdock_core::{ExecIo, run_steps_with_context_result_with_io};
use oxdock_fs::{GuardedPath, PathResolver, to_forward_slashes};
use oxdock_logic_tests::mock_remote::MockRemoteRunner;
use oxdock_parser::{COMMANDS, FencedBlock, base_name, extract_fenced_blocks};
use std::collections::HashSet;
use std::sync::Arc;

const README_NAME: &str = "README.md";
const OXDOCK_README_NAME: &str = "oxdock/README.md";
const CRATE_DOCS_NAME: &str = "oxdock/docs/crate_docs.md";

/// Main documents whose relative references must resolve: the
/// workspace README carries the full command reference, and the
/// `oxdock` README mirrors the shared sections without bundling
/// it. Fence execution discovery does not use this list: see
/// `discovered_readme_documents`.
const FENCE_DOCUMENTS: &[&str] = &[README_NAME, OXDOCK_README_NAME];
const ANCHOR_DOCUMENTS: &[&str] = &[README_NAME, OXDOCK_README_NAME, CRATE_DOCS_NAME];

fn repo_root() -> Result<String> {
    // Normalize separators first: Windows CARGO_MANIFEST_DIR uses backslashes.
    let manifest_dir = to_forward_slashes(
        &std::env::var(oxdock_fs::env::cargo::MANIFEST_DIR)
            .context("CARGO_MANIFEST_DIR missing")?,
    );
    Ok(manifest_dir
        .strip_suffix("crates/oxdock-logic-tests")
        .context("test must live under crates/oxdock-logic-tests")?
        .trim_end_matches('/')
        .to_string())
}

fn load_markdown(name: &str) -> Result<String> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let readme_path = resolver.root().join(name)?;
    Ok(resolver.read_to_string(&readme_path)?)
}

fn load_blocks(name: &str) -> Result<Vec<FencedBlock>> {
    Ok(extract_fenced_blocks(&load_markdown(name)?, "oxdock")?)
}

/// Every `README.md` in the checkout carrying `oxdock` fences,
/// discovered by walking the tree. Adding a fence to any README
/// puts it under conformance with no list to update here.
/// Build output (`target/`), VCS and hidden directories, and
/// test fixtures never count as documents.
fn discovered_readme_documents() -> Result<Vec<String>> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let mut found = Vec::new();
    let mut stack = vec![(resolver.root().clone(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        for entry in resolver.read_dir_entries(&dir)? {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let child_rel = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if entry.file_type()?.is_dir() {
                if name != "target"
                    && child_rel != "crates/oxdock-logic-tests/fixtures"
                    && !child_rel.starts_with("crates/oxdock-logic-tests/fixtures/")
                {
                    stack.push((dir.join(&name)?, child_rel));
                }
            } else if name == "README.md" {
                let path = dir.join(&name)?;
                let text = resolver.read_to_string(&path)?;
                if text.lines().any(is_oxdock_fence_opener) {
                    found.push(child_rel);
                }
            }
        }
    }
    found.sort();
    Ok(found)
}

fn load_readme_blocks() -> Result<Vec<FencedBlock>> {
    load_blocks(README_NAME)
}

/// True when `keyword` occurs in `haystack` with non-identifier boundaries.
fn contains_keyword(haystack: &str, keyword: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(keyword) {
        let abs = start + pos;
        let end = abs + keyword.len();
        let boundary = |b: Option<u8>| {
            b.map(|c| !(c.is_ascii_alphanumeric() || c == b'_'))
                .unwrap_or(true)
        };
        let before = if abs == 0 { None } else { Some(bytes[abs - 1]) };
        if boundary(before) && boundary(bytes.get(end).copied()) {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// Lines outside fenced blocks: headings and links inside fences are
/// examples, not document structure.
fn prose_lines(markdown: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut fenced = false;
    for (idx, line) in markdown.lines().enumerate() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if !fenced {
            out.push((idx + 1, line));
        }
    }
    out
}

/// GitHub-style heading slug: lowercase, punctuation dropped (underscores
/// kept), spaces become hyphens.
fn slugify(heading: &str) -> String {
    heading
        .trim()
        .trim_end_matches('#')
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == ' ' || *c == '-' || *c == '_')
        .collect::<String>()
        .replace(' ', "-")
}

fn heading_slugs(markdown: &str) -> HashSet<String> {
    prose_lines(markdown)
        .into_iter()
        .filter_map(|(_, line)| {
            let hashes = line.trim_start().chars().take_while(|c| *c == '#').count();
            let rest = &line.trim_start()[hashes.min(line.trim_start().len())..];
            if (1..=6).contains(&hashes) && rest.starts_with(' ') {
                Some(slugify(rest))
            } else {
                None
            }
        })
        .collect()
}

/// Pure in-page anchor targets (`](#slug)`), with 1-based line numbers.
fn anchor_targets(markdown: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (line_no, line) in prose_lines(markdown) {
        let mut scanned = line;
        while let Some(pos) = scanned.find("](#") {
            let after = &scanned[pos + 3..];
            if let Some(close) = after.find(')') {
                out.push((line_no, after[..close].to_string()));
                scanned = &after[close..];
            } else {
                break;
            }
        }
    }
    out
}

#[test]
#[cfg_attr(
    miri,
    ignore = "requires CARGO_MANIFEST_DIR and host filesystem for README resolution"
)]
fn readme_snippets_cover_every_function() -> Result<()> {
    // Strict parity with commands: every registered builtin must appear
    // in an executed workspace-README fence. `INSPECT` is syntax, not a
    // registry entry, so it stays outside this rule by construction.
    let blocks = load_readme_blocks()?;
    let bodies: String = blocks
        .iter()
        .map(|b| b.body.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for meta in oxdock_core::builtin_function_metas() {
        let keyword = base_name(&meta.name);
        assert!(
            contains_keyword(&bodies, keyword),
            "{README_NAME}: no executable example demonstrates the '{keyword}' function"
        );
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "requires CARGO_MANIFEST_DIR and host filesystem for README resolution"
)]
fn plugin_readme_snippets_cover_every_function() -> Result<()> {
    // Same parity per plugin module: every registered function appears
    // in an executed fence of its own README, which the plugin fence
    // executor runs end to end.
    // Modules and their functions come live from the registry;
    // each module's README follows the plugin directory
    // convention, so no per-plugin site list exists here either.
    for (module, metas) in plugin_modules_for_metas() {
        let name = format!(
            "crates/plugins/oxdock-{}-plugin/README.md",
            module.to_lowercase()
        );
        let blocks = load_blocks(&name)?;
        let bodies: String = blocks
            .iter()
            .map(|b| b.body.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !metas.is_empty(),
            "{name}: no registered functions found for {module}"
        );
        for qualified in &metas {
            let keyword = base_name(qualified);
            assert!(
                contains_keyword(&bodies, keyword),
                "{name}: no executable example demonstrates the '{keyword}' function"
            );
        }
    }
    Ok(())
}

/// Qualified names registered by each plugin module, read live
/// from the modules under test instead of a parallel list.
fn plugin_modules_for_metas() -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    let ssh = oxdock_ssh_plugin::module();
    out.push((
        ssh.name.clone(),
        ssh.funcs
            .iter()
            .map(|registration| registration.meta().name.clone())
            .collect(),
    ));
    let net = oxdock_net_plugin::module();
    out.push((
        net.name.clone(),
        net.funcs
            .iter()
            .map(|registration| registration.meta().name.clone())
            .collect(),
    ));
    #[cfg(feature = "markdown")]
    {
        let markdown = oxdock_markdown_plugin::module();
        out.push((
            markdown.name.clone(),
            markdown
                .funcs
                .iter()
                .map(|registration| registration.meta().name.clone())
                .collect(),
        ));
    }
    out
}

#[test]
#[cfg_attr(
    miri,
    ignore = "requires CARGO_MANIFEST_DIR and host filesystem for README resolution"
)]
fn readme_snippets_parse_and_cover_every_command() -> Result<()> {
    let blocks = load_readme_blocks()?;
    assert!(
        blocks.len() >= 20,
        "expected a substantial number of ```oxdock examples in {README_NAME}, found {}",
        blocks.len()
    );

    for block in &blocks {
        // Negative examples declare their failure upfront and are
        // executed (not just parsed) by the executor test, which
        // asserts the expected message; here they are exempt from the
        // must-parse rule by construction.
        if block.metadata.expect_error.is_some() {
            continue;
        }
        oxdock_core::parse_script(&block.body).map_err(|e| {
            anyhow::anyhow!(
                "{README_NAME}:{0}: snippet failed to parse: {e}",
                block.line_no
            )
        })?;
    }

    let bodies: String = blocks
        .iter()
        .map(|b| b.body.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for command in COMMANDS {
        let keyword = command.as_str();
        assert!(
            contains_keyword(&bodies, keyword),
            "{README_NAME}: no executable example demonstrates the '{keyword}' command"
        );
    }

    for marker in ["any(", "{{ env:", "[env:"] {
        assert!(
            bodies.contains(marker),
            "{README_NAME}: DSL reference must document structural feature '{marker}'"
        );
    }
    Ok(())
}

/// True when a line opens an oxdock fence: a run of 3+ backticks
/// or tildes (the emitter widens past runs inside the body), then
/// optional whitespace, then exactly `oxdock` as the first info
/// token.
fn is_oxdock_fence_opener(line: &str) -> bool {
    let trimmed = line.trim_start();
    let Some(fence_ch) = trimmed.chars().next().filter(|&c| c == '`' || c == '~') else {
        return false;
    };
    let run = trimmed.chars().take_while(|&c| c == fence_ch).count();
    if run < 3 {
        return false;
    }
    trimmed[run..].split_whitespace().next() == Some("oxdock")
}

#[test]
#[cfg_attr(
    miri,
    ignore = "requires CARGO_MANIFEST_DIR and host filesystem for README resolution"
)]
fn example_fences_extract_completely() -> Result<()> {
    // Every oxdock fence opener in the documents must extract as
    // exactly one block. A backtick inside a backtick fence's info
    // string inverts the fence (CommonMark §4.5): extraction
    // silently loses the block and rustdoc inherits an unlabeled
    // block it tries to parse as Rust. `render_examples` rides
    // tilde fences for needles quoting backticked names; this
    // count pins that no opener is ever lost on any surface.
    for name in discovered_readme_documents()?
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(CRATE_DOCS_NAME))
    {
        let markdown = load_markdown(name)?;
        let openers = markdown
            .lines()
            .filter(|line| is_oxdock_fence_opener(line))
            .count();
        let blocks = extract_fenced_blocks(&markdown, "oxdock")?;
        assert_eq!(
            blocks.len(),
            openers,
            "{name}: every oxdock fence opener must extract exactly one block"
        );
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "requires CARGO_MANIFEST_DIR and host filesystem for README resolution"
)]
fn oxdock_readme_snippets_parse() -> Result<()> {
    // The `oxdock` README mirrors the shared sections without bundling the
    // full command reference, so per-command coverage stays workspace-only;
    // every snippet here must still parse.
    let blocks = load_blocks(OXDOCK_README_NAME)?;
    assert!(
        blocks.len() >= 10,
        "expected ```oxdock examples in {OXDOCK_README_NAME}, found {}",
        blocks.len()
    );

    for block in &blocks {
        oxdock_core::parse_script(&block.body).map_err(|e| {
            anyhow::anyhow!(
                "{OXDOCK_README_NAME}:{0}: snippet failed to parse: {e}",
                block.line_no
            )
        })?;
    }
    Ok(())
}

/// Plugin READMEs under conformance: every ```oxdock snippet in the
/// generated plugin references executes end to end, not just parses.
/// Session flows need live servers and clients, so these run against
/// loopback with the plugin modules registered (miri-ignored like all
/// socket tests). Kept separate from FENCE_DOCUMENTS: that list feeds
/// the module-unaware STD-only executor, while plugin fences need their
/// modules and network.
fn plugin_fence_documents() -> Result<Vec<String>> {
    let docs: Vec<String> = discovered_readme_documents()?
        .into_iter()
        .filter(|name| name.starts_with("crates/plugins/"))
        .collect();
    // Optional dependency: minimal builds skip the markdown fences
    // instead of failing to link the plugin.
    #[cfg(not(feature = "markdown"))]
    let docs = docs
        .into_iter()
        .filter(|name| name != "crates/plugins/oxdock-markdown-plugin/README.md")
        .collect();
    Ok(docs)
}

fn plugin_module_table() -> oxdock_parser::ModuleTable {
    let mut engine = oxdock_core::Engine::new();
    engine.register_module(oxdock_ssh_plugin::module());
    engine.register_module(oxdock_net_plugin::module());
    #[cfg(feature = "markdown")]
    engine.register_module(oxdock_markdown_plugin::module());
    engine.module_table()
}

#[test]
#[cfg_attr(
    miri,
    ignore = "needs loopback TCP plus threads plus a Tokio runtime for plugin fences"
)]
fn plugin_readme_snippets_execute() -> Result<()> {
    pin_doc_cache_dir()?;
    for name in plugin_fence_documents()? {
        for block in load_blocks(&name)? {
            execute_plugin_block(&block, &name)?;
        }
    }
    Ok(())
}

/// Execute one plugin fence end to end with the plugin modules
/// registered, mirroring `execute_block` (tempdir isolation, fence
/// metadata, expected-error matching). A join timeout fails loudly
/// instead of hanging the suite if an example ever strands.
fn execute_plugin_block(block: &FencedBlock, name: &str) -> Result<()> {
    use std::time::Duration;

    let table = plugin_module_table();
    let steps = oxdock_core::parse_script_with_modules(&block.body, table)
        .map_err(|e| anyhow::anyhow!("{name}:{0}: snippet failed to parse: {e}", block.line_no))?;

    let workspace_temp = GuardedPath::tempdir().context("failed to create workspace tempdir")?;
    let context_temp = if block.metadata.unified_roots {
        None
    } else {
        Some(GuardedPath::tempdir().context("failed to create context tempdir")?)
    };
    let fs_root = workspace_temp.as_guarded_path().clone();
    let context_root = match &context_temp {
        Some(temp) => temp.as_guarded_path().clone(),
        None => fs_root.clone(),
    };

    let mut io = ExecIo::new();
    for (key, value) in &block.metadata.env {
        io.insert_inherit_env(key.clone(), value.clone());
    }
    for target in &block.metadata.mock_remote {
        io.set_remote_runner_for_target(target.clone(), Arc::new(MockRemoteRunner));
    }

    let mut resolver =
        PathResolver::new_guarded(fs_root.clone(), context_root.clone()).context("fs setup")?;
    resolver.set_workspace_root(context_root.clone());
    let fs: Box<dyn oxdock_fs::WorkspaceFs> = Box::new(resolver);
    // Doc fences name logical services, never physical addresses, so
    // the harness maps them the way a CLI runner would: ephemeral
    // loopback binds resolved through the registry. Scripts declare,
    // the runner binds.
    let ssh_registry = std::sync::Arc::new(oxdock_net_plugin::EndpointRegistry::new(false));
    for service in [
        "doc-ssh-route",
        "doc-ssh-serve",
        "doc-ssh-accept",
        "doc-ssh-pump",
        "doc-ssh-close",
        "doc-ssh-connect",
        "doc-ssh-exec",
        "doc-ssh-pty",
        "doc-ssh-run",
        "doc-ssh-exit-status",
        "doc-ssh-demo",
        "doc-ssh-gen-pass",
    ] {
        ssh_registry
            .add_cli_mapping(service, "127.0.0.1:0")
            .context("map doc service")?;
    }
    ssh_registry.bind_all().context("bind doc services")?;
    let net_registry = std::sync::Arc::new(oxdock_net_plugin::EndpointRegistry::new(false));
    for service in [
        "doc-net-listen",
        "doc-net-demo",
        "doc-net-connect",
        "doc-net-observe",
        "doc-net-dial",
        "doc-net-close",
        "doc-net-fetch",
    ] {
        net_registry
            .add_cli_mapping(service, "127.0.0.1:0")
            .context("map doc service")?;
    }
    net_registry.bind_all().context("bind doc services")?;
    let mut modules = vec![
        oxdock_ssh_plugin::module_with_endpoints(ssh_registry),
        oxdock_net_plugin::module_with_endpoints(net_registry),
    ];
    #[cfg(feature = "markdown")]
    modules.push(oxdock_markdown_plugin::module());
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let execution = oxdock_core::run_steps_with_manager_with_modules(
            fs,
            &steps,
            oxdock_process::default_process_manager(),
            io,
            modules,
        );
        let _ = done_tx.send(execution.map(|_| ()).map_err(|err| format!("{err:#}")));
    });
    let execution: Result<()> = match done_rx.recv_timeout(Duration::from_secs(120)) {
        Ok(result) => result.map_err(|text| anyhow::anyhow!("{text}")),
        Err(_) => Err(anyhow::anyhow!(
            "{name}: snippet opened at line {} hung past 120s",
            block.line_no
        )),
    };

    match (&execution, &block.metadata.expect_error) {
        (Ok(_), None) => {}
        (Ok(_), Some(expected)) => {
            bail!("{name}: snippet was expected to fail with '{expected}' but succeeded")
        }
        (Err(err), Some(expected)) => {
            let rendered = LineEnding::normalize(&format!("{err:#}"));
            if !rendered.contains(expected.as_str()) {
                bail!("{name}: error message did not contain '{expected}'; got: {rendered}");
            }
        }
        (Err(err), None) => bail!("{name}: snippet failed unexpectedly: {err:#}"),
    }
    Ok(())
}

#[test]
#[cfg_attr(miri, ignore = "requires the repository checkout layout")]
fn readme_references_resolve() -> Result<()> {
    let repo_root_str = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root_str)?;
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    for name in FENCE_DOCUMENTS {
        let markdown = load_markdown(name)?;

        // Every relative Markdown link target must exist on disk. Anchors are
        // stripped first; targets that are pure anchors are skipped here and
        // pinned by `readme_anchors_resolve` instead.
        let mut scanned = &markdown[..];
        while let Some(pos) = scanned.find("](") {
            let after = &scanned[pos + 2..];
            let Some(close) = after.find(')') else {
                bail!("unterminated link target near: {after:.60}");
            };
            let raw_target = &after[..close];
            scanned = &after[close..];

            if raw_target.starts_with("http://")
                || raw_target.starts_with("https://")
                || raw_target.starts_with("mailto:")
            {
                continue;
            }
            // Drop Markdown title attributes, then anchors, then ./ prefixes.
            let raw_path = raw_target.split_whitespace().next().unwrap_or_default();
            let target = raw_path
                .split('#')
                .next()
                .unwrap_or_default()
                .trim_start_matches("./");
            if target.is_empty() {
                continue;
            }
            let candidate = root
                .join(target)
                .with_context(|| format!("link target '{raw_target}'"))?;
            assert!(
                resolver.entry_kind(&candidate).is_ok(),
                "{name}: broken relative link '{raw_target}' (resolved {candidate})",
                candidate = candidate.display()
            );
        }

        // Bash fences: referenced repo scripts and --path packages must exist.
        for block in extract_fenced_blocks(&markdown, "bash")? {
            let mut previous: Option<&str> = None;
            for raw_token in block.body.split_whitespace() {
                // Strip trailing shell syntax before path checks.
                let token = raw_token.trim_matches(|c| matches!(c, ';' | ')' | '"' | '\''));
                if let Some(script_rel) = token.strip_prefix("scripts/") {
                    let candidate = root.join("scripts/")?.join(script_rel)?;
                    assert!(
                        resolver.entry_kind(&candidate).is_ok(),
                        "{name}: bash fence references missing script '{}'",
                        candidate.display()
                    );
                }
                if previous == Some("--path") && !token.starts_with('$') {
                    let candidate = root.join(token)?;
                    assert!(
                        resolver.entry_kind(&candidate).is_ok(),
                        "{name}: bash fence references missing package path '{}'",
                        candidate.display()
                    );
                }
                previous = Some(token);
            }
        }
    }
    Ok(())
}

#[test]
#[cfg_attr(miri, ignore = "requires the repository checkout layout")]
fn readme_anchors_resolve() -> Result<()> {
    for name in ANCHOR_DOCUMENTS {
        let markdown = load_markdown(name)?;
        let slugs = heading_slugs(&markdown);
        for (line_no, anchor) in anchor_targets(&markdown) {
            assert!(
                slugs.contains(&anchor),
                "{name}:{line_no}: anchor '#{anchor}' matches no heading"
            );
        }
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "examples execute real processes (RUN/ASYNC RUN/git) against host tempdirs"
)]
fn readme_snippets_execute_as_documented() -> Result<()> {
    pin_doc_cache_dir()?;
    // Discovery, not a list: every README with oxdock fences runs
    // here except plugin READMEs, which need their modules and
    // network (`plugin_readme_snippets_execute`).
    for name in discovered_readme_documents()? {
        if name.starts_with("crates/plugins/") {
            continue;
        }
        for block in load_blocks(&name)? {
            execute_block(&block, &name).with_context(|| {
                format!(
                    "{name}: while executing example opened at line {}",
                    block.line_no
                )
            })?;
        }
    }
    Ok(())
}

/// Path of the workspace CLI binary built beside the test profile.
/// Doc fences that reinvoke the interpreter (`INTERPRETER()` + `RUN`)
/// run against this binary; the harness binary itself cannot interpret
/// scripts. Resolved through the shared layout-free lookup
/// (`oxdock-sys-test-utils`), so old (`deps/`) and new
/// (`build/<pkg>/out/`) cargo agree. Bails when the binary is missing
/// so the failure names the fix (`cargo build -p oxdock`) instead
/// of spawning nonsense.
fn conformance_interpreter() -> Result<String> {
    oxdock_sys_test_utils::find_built_binary("oxdock").ok_or_else(|| {
        anyhow::anyhow!(
            "interpreter binary missing: no `oxdock` above the test executable; run `cargo build -p oxdock` first"
        )
    })
}

/// Pin the project cache dir for doc-fence execution (issue #163).
/// `WORKSPACE CACHE` fences must not write to the developer's real OS
/// cache: every fence resolver computes its cache guard from this override,
/// so all cache I/O stays under a suite tempdir. Process-lifetime storage
/// (never dropped until exit) keeps the pin stable across parallel fences.
static DOC_CACHE_PIN: std::sync::OnceLock<oxdock_fs::GuardedTempDir> = std::sync::OnceLock::new();

fn pin_doc_cache_dir() -> Result<()> {
    DOC_CACHE_PIN
        .get_or_init(|| GuardedPath::tempdir().expect("failed to create doc cache tempdir"));
    let dir = DOC_CACHE_PIN
        .get()
        .expect("doc cache pin initialized")
        .as_guarded_path()
        .as_path()
        .to_string_lossy()
        .into_owned();
    // SAFETY: written once per process to the same value before any fence
    // resolver is constructed; fences never mutate it back.
    unsafe {
        std::env::set_var(oxdock_fs::env::oxdock::CACHE_DIR, dir);
    }
    Ok(())
}

fn execute_block(block: &FencedBlock, name: &str) -> Result<()> {
    // Parse errors match `expect_error` the same way runtime errors do:
    // syntax rules are otherwise undemonstrable in fences, since every
    // snippet parses before it runs.
    let steps = match oxdock_core::parse_script(&block.body) {
        Ok(steps) => steps,
        Err(err) => match &block.metadata.expect_error {
            Some(expected)
                if LineEnding::normalize(&format!("{err:#}")).contains(expected.as_str()) =>
            {
                return Ok(());
            }
            _ => {
                return Err(anyhow::anyhow!("{name}: snippet failed to parse: {err:#}"));
            }
        },
    };

    // Tempdirs must outlive execution; dropping a GuardedTempDir removes it.
    let workspace_temp = GuardedPath::tempdir().context("failed to create workspace tempdir")?;
    let context_temp = if block.metadata.unified_roots {
        None
    } else {
        Some(GuardedPath::tempdir().context("failed to create context tempdir")?)
    };
    let fs_root = workspace_temp.as_guarded_path().clone();
    let context_root = match &context_temp {
        Some(temp) => temp.as_guarded_path().clone(),
        None => fs_root.clone(),
    };

    let mut io = ExecIo::new();
    for (key, value) in &block.metadata.env {
        io.insert_inherit_env(key.clone(), value.clone());
    }
    // Doc examples execute sealed blocks against the in-process mock,
    // never real transports (```oxdock mock_remote:"prod"`).
    for target in &block.metadata.mock_remote {
        io.set_remote_runner_for_target(target.clone(), Arc::new(MockRemoteRunner));
    }
    // Reinvocation fences (`INTERPRETER()` + `RUN`) need a real CLI:
    // the harness binary cannot interpret scripts. Point the run at
    // the workspace CLI binary next to the test executable
    // (`target/debug/oxdock`); the binary must exist, so build it
    // first (`cargo build -p oxdock`). Fails loudly instead of
    // spawning the test runner as a script interpreter.
    io.set_interpreter(conformance_interpreter().with_context(|| {
        format!("{name}: snippet needs the oxdock CLI binary; run `cargo build -p oxdock` first")
    })?);

    let execution = run_steps_with_context_result_with_io(&fs_root, &context_root, &steps, io);

    match (&execution, &block.metadata.expect_error) {
        (Ok(_), None) => {}
        (Ok(_), Some(expected)) => {
            bail!("{name}: snippet was expected to fail with '{expected}' but succeeded")
        }
        (Err(err), Some(expected)) => {
            let rendered = LineEnding::normalize(&format!("{err:#}"));
            if !rendered.contains(expected.as_str()) {
                bail!("{name}: error message did not contain '{expected}'; got: {rendered}");
            }
        }
        (Err(err), None) => bail!("{name}: snippet failed unexpectedly: {err:#}"),
    }
    Ok(())
}
