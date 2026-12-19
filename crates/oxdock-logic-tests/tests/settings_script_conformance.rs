use anyhow::{Context, Result};
use oxdock_fs::{GuardedPath, PathResolver, to_forward_slashes};

fn repo_root() -> Result<String> {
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

fn load_settings_script() -> Result<String> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    let script_path = resolver
        .root()
        .join(".github/scripts/internal/gha-apply-settings.oxfile")?;
    Ok(resolver.read_to_string(&script_path)?)
}

/// The settings applier must always parse, and it must own every
/// settings surface: environments via `gh api` plus secrets via
/// `gh secret set`, with no per-repo hand steps hiding outside it.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/scripts/internal/gha-apply-settings.oxfile from the repository checkout layout"
)]
fn settings_script_parses_and_covers_all_surfaces() -> Result<()> {
    let text = load_settings_script()?;
    oxdock_core::parse_script(&text).map_err(|err| {
        anyhow::anyhow!(".github/scripts/internal/gha-apply-settings.oxfile failed to parse: {err}")
    })?;
    assert!(
        text.contains("environments"),
        "settings script converges environments"
    );
    assert!(
        text.contains("\"gh\", \"secret\", \"set\""),
        "settings script converges secrets"
    );
    assert!(
        !text.contains("--body"),
        "secret values never ride argv: they pipe through stdin"
    );
    assert!(
        text.contains("branches/{{ $branch.name }}/protection")
            && text.contains("required_status_checks"),
        "settings script converges branch protection"
    );
    let workflow = load_repo_file(".github/workflows/oxdock-settings.yml")?;
    assert!(
        workflow.contains("source: local")
            && workflow
                .lines()
                .filter(|line| !line.trim_start().starts_with('#'))
                .all(|line| !line.contains("OXDOCK_PINNED_ENGINE")),
        "settings workflow must build the engine from source: pinned releases cannot parse the newest DSL"
    );
    assert!(
        workflow.contains("#   OXDOCK_PINNED_ENGINE: v0.33.0-alpha"),
        "previous pinned engine value stays as a commented placeholder for the eventual re-pin"
    );
    assert!(
        workflow.contains("GH_TOKEN: ${{ secrets.SETTINGS_PAT }}"),
        "settings workflow must bridge SETTINGS_PAT as GH_TOKEN for the applier"
    );
    assert!(
        workflow.contains("environment: release"),
        "settings job runs inside release so the bridged token resolves from the environment-scoped secret"
    );
    // Child env is scrubbed to INHERIT_ENV names, so GH_TOKEN
    // must be declared here or every `gh` child starts
    // unauthenticated (the live settings run failed with
    // exit 4 exactly this way). The declaration is pinned
    // textually because this harness seeds io inherit
    // overrides unconditionally; the live CLI only copies
    // declared names from the host env.
    assert!(
        text.contains("INHERIT_ENV [CARGO_REGISTRY_TOKEN, GH_TOKEN]"),
        "settings script must inherit GH_TOKEN so scrubbed gh children stay authenticated"
    );
    assert!(
        text.contains("deployment_branch_policy"),
        "settings script converges each environment's deployment branch policy"
    );
    assert!(
        text.contains("\"--env\""),
        "secrets converge into their declaring environment, never repository scope"
    );
    Ok(())
}

/// The `release` environment runs finalize with no approval pause
/// (empty reviewers), so its only platform gate is the deployment
/// branch policy: protected branches only (`main`, `pre-release`),
/// never any branch a workflow happens to be defined on.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads .github/settings.json from the repository checkout layout"
)]
fn settings_json_gates_release_environment_by_branch_policy() -> Result<()> {
    let settings: serde_json::Value =
        serde_json::from_str(&load_repo_file(".github/settings.json")?)?;
    let repo = &settings["repos"][0];
    let env = repo["environments"]
        .as_array()
        .context("settings.json repos[0].environments must be a list")?
        .iter()
        .find(|entry| entry["name"] == "release")
        .context("settings.json must declare the release environment")?;
    assert_eq!(
        env["reviewers"],
        serde_json::json!([]),
        "release environment carries no required reviewers (no approval pause)"
    );
    assert_eq!(
        env["deployment_branch_policy"]["protected_branches"],
        serde_json::json!(true),
        "release environment deploys from protected branches only"
    );
    assert_eq!(
        env["deployment_branch_policy"]["custom_branch_policies"],
        serde_json::json!(false),
        "release environment deploys from protected branches only"
    );
    assert_eq!(
        env["secrets"],
        serde_json::json!(["CARGO_REGISTRY_TOKEN"]),
        "the publish token is declared under the release environment"
    );
    assert!(
        repo.get("secrets").is_none(),
        "the publish token must not be declared at repository scope"
    );
    Ok(())
}

/// Job-id to `needs: [...]` map for one workflow, scanning the
/// `jobs:` block only: job ids sit at indent 2, `needs:` at 4.
fn workflow_job_needs(text: &str) -> std::collections::HashMap<String, Vec<String>> {
    let mut needs_by_job: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut in_jobs = false;
    let mut current: Option<String> = None;
    for line in text.lines() {
        if line == "jobs:" {
            in_jobs = true;
            continue;
        }
        if !in_jobs {
            continue;
        }
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let trimmed = trimmed.trim();
        if indent == 2 && trimmed.ends_with(':') {
            let id = trimmed.trim_end_matches(':');
            if !id.is_empty()
                && id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '-' || c.is_ascii_digit())
            {
                current = Some(id.to_string());
                needs_by_job.entry(id.to_string()).or_default();
                continue;
            }
        }
        if indent == 4
            && let Some(rest) = trimmed.strip_prefix("needs: [")
            && let (Some(cur), Some(end)) = (&current, rest.find(']'))
        {
            needs_by_job.insert(
                cur.clone(),
                rest[..end]
                    .split(',')
                    .map(|part| part.trim().to_string())
                    .filter(|part| !part.is_empty())
                    .collect(),
            );
        }
    }
    needs_by_job
}

/// Static (non-matrix) job `name:` values at indent 4: the exact
/// check contexts GitHub reports for gate jobs.
fn static_job_names(text: &str) -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if line.len() - trimmed.len() != 4 {
            continue;
        }
        if let Some(name) = trimmed.strip_prefix("name: ")
            && !name.contains("${{")
        {
            names.insert(name.trim().to_string());
        }
    }
    names
}

fn load_repo_file(relative: &str) -> Result<String> {
    let repo_root = repo_root()?;
    let root = GuardedPath::new_root_from_str(&repo_root)?;
    let resolver = PathResolver::new_guarded(root.clone(), root)?;
    Ok(resolver.read_to_string(&resolver.root().join(relative)?)?)
}

/// Branch protection converges from settings.json, so its required
/// contexts must be real job names today: a renamed gate job or a
/// typo'd context would otherwise lock merges until an admin
/// bypasses. The staging branch therefore requires the two
/// stable matrix gates (`verdict` / `install verdict`, each
/// needing every other job in its workflow), while `main`
/// requires the composed reusable-workflow context only:
/// promotion PRs run no matrices, and the gate proves the
/// merge tree is bit-identical to the certified staging tip.
/// GitHub reports a `workflow_call` job as
/// `<caller job name> / <callee job name>`, so the required
/// context is composed here from both files rather than
/// scraped from either one alone. Both branches require strict
/// up-to-date merging.
#[test]
#[cfg_attr(
    miri,
    ignore = "reads repository workflows and settings from the checkout layout"
)]
fn branch_protection_pins_gate_contexts() -> Result<()> {
    let settings: serde_json::Value =
        serde_json::from_str(&load_repo_file(".github/settings.json")?)?;
    let manifest = load_repo_file("Cargo.toml")?;
    let manifest_doc = manifest.parse::<toml_edit::DocumentMut>()?;
    let staging_branch = manifest_doc["workspace"]["metadata"]["release"]["release_branch"]
        .as_str()
        .unwrap_or("pre-release")
        .to_string();
    let expected_contexts: std::collections::BTreeSet<String> =
        ["verdict".to_string(), "install verdict".to_string()]
            .into_iter()
            .collect();
    let mut static_names = std::collections::BTreeSet::new();
    for (workflow, gate_name) in [
        (".github/workflows/oxdock-rust-checks.yml", "verdict"),
        (
            ".github/workflows/oxdock-install-smoke.yml",
            "install verdict",
        ),
    ] {
        let text = load_repo_file(workflow)?;
        static_names.extend(static_job_names(&text));
        let needs_by_job = workflow_job_needs(&text);
        let gate_needs: std::collections::BTreeSet<String> = needs_by_job
            .get("verdict")
            .context(format!("{workflow} must declare a verdict gate job"))?
            .iter()
            .cloned()
            .collect();
        let all_jobs: std::collections::BTreeSet<String> = needs_by_job.keys().cloned().collect();
        let expected_needs: std::collections::BTreeSet<String> = all_jobs
            .difference(&["verdict".to_string()].into_iter().collect())
            .cloned()
            .collect();
        assert_eq!(
            gate_needs, expected_needs,
            "{workflow} {gate_name} gate must need every other job"
        );
        // `if: always()` makes `needs:` ordering-only: the gate only
        // fails when its body asserts each `needs.<job>.result`, and
        // the required context exists only if the verdict job itself
        // owns `name: <gate_name>`.
        let block_start = text
            .find("\n  verdict:")
            .context(format!("{workflow} must declare the verdict job"))?
            + 1;
        // Bound the block at the next indent-2 job header so a job
        // added below verdict cannot leak its lines into the gate.
        let mut block_end = text.len();
        let mut offset = block_start;
        for chunk in text[block_start..].split_inclusive('\n').skip(1) {
            let line = chunk.trim_end_matches(['\r', '\n']);
            let indent = line.len() - line.trim_start().len();
            offset += chunk.len();
            if indent == 2 && !line.trim().is_empty() {
                block_end = offset - chunk.len();
                break;
            }
        }
        let block = &text[block_start..block_end];
        let own_name = block
            .lines()
            .find_map(|line| line.strip_prefix("    name: "));
        assert_eq!(
            own_name,
            Some(gate_name),
            "{workflow} verdict job must own the {gate_name:?} context name"
        );
        for job in &expected_needs {
            assert!(
                block.contains(&format!("needs.{job}.result")),
                "{workflow} {gate_name} gate must assert needs.{job}.result or job {job} can fail behind a green gate"
            );
        }
    }
    let promotion_text = load_repo_file(".github/workflows/oxdock-promotion-gate.yml")?;
    // No static_names harvest from the caller: its only job is
    // a `uses:` call, so GitHub never emits a standalone
    // "promotion-gate" context. The composed context below is
    // the only promotion name protection may require.
    let promotion_jobs: std::collections::BTreeSet<String> = workflow_job_needs(&promotion_text)
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        promotion_jobs,
        ["promotion-gate".to_string()].into_iter().collect(),
        "oxdock-promotion-gate.yml must declare only the promotion-gate job"
    );
    let caller_name = promotion_text
        .lines()
        .find_map(|line| line.strip_prefix("    name: "))
        .context("oxdock-promotion-gate.yml job must declare a static name")?;
    assert_eq!(
        caller_name, "promotion-gate",
        "promotion-gate job must own the promotion-gate caller context name"
    );
    // The caller job calls a reusable workflow, so GitHub
    // reports the callee job under the composed name
    // "<caller> / <callee>", never under either name alone.
    // Identical caller and callee names would report
    // "promotion-gate / promotion-gate" and deadlock main
    // protection, which requires the composed context.
    let gate_text = load_repo_file(".github/workflows/generic-promotion-gate.yml")?;
    let gate_jobs: std::collections::BTreeSet<String> =
        workflow_job_needs(&gate_text).keys().cloned().collect();
    assert_eq!(
        gate_jobs,
        ["certify".to_string()].into_iter().collect(),
        "generic-promotion-gate.yml must declare only the certify job: a sibling job would run outside main's required context"
    );
    let callee_name = gate_text
        .lines()
        .find_map(|line| line.strip_prefix("    name: "))
        .context("generic-promotion-gate.yml job must declare a static name")?;
    assert_ne!(
        callee_name, caller_name,
        "reusable gate job name must differ from the caller job name or the composed check context deadlocks protection"
    );
    let promotion_context = format!("{caller_name} / {callee_name}");
    assert_eq!(
        promotion_context, "promotion-gate / certify",
        "composed promotion context must stay promotion-gate / certify until settings.json moves with it"
    );
    static_names.insert(promotion_context.clone());
    let branches = settings["repos"][0]["branches"]
        .as_array()
        .context("settings.json must declare branches")?;
    let branch_names: std::collections::BTreeSet<String> = branches
        .iter()
        .filter_map(|branch| branch["name"].as_str().map(str::to_string))
        .collect();
    assert_eq!(
        branch_names,
        ["main".to_string(), staging_branch.clone()]
            .into_iter()
            .collect(),
        "settings.json must protect main and the manifest staging branch"
    );
    for branch in branches {
        assert_eq!(
            branch["strict"].as_bool(),
            Some(true),
            "branch {} must require strict up-to-date merging",
            branch["name"]
        );
        let contexts: std::collections::BTreeSet<String> = branch["required_status_checks"]
            .as_array()
            .context("branch must declare required_status_checks")?
            .iter()
            .filter_map(|ctx| ctx.as_str().map(str::to_string))
            .collect();
        let expected: std::collections::BTreeSet<String> =
            if branch["name"].as_str() == Some("main") {
                [promotion_context.clone()].into_iter().collect()
            } else {
                expected_contexts.clone()
            };
        assert_eq!(
            contexts, expected,
            "branch {} required contexts must be its stable gates",
            branch["name"]
        );
        for ctx in &contexts {
            assert!(
                static_names.contains(ctx),
                "required context {ctx:?} must be a real static job name in oxdock-rust-checks, oxdock-install-smoke, or the composed promotion-gate context"
            );
        }
    }
    Ok(())
}

/// The applier must emit a complete protection body: GitHub's PUT
/// requires `required_status_checks`, `enforce_admins`,
/// `required_pull_request_reviews`, and `restrictions` (explicit
/// null on user-owned repos), and a missing key is an HTTP 422 at
/// converge time, days after merge. Execute the real script
/// against a fixture settings file with `gh` recorded, then parse
/// the exact body it wrote.
#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for the fixture root")]
fn settings_applier_emits_full_protection_body() -> Result<()> {
    let temp = GuardedPath::tempdir().context("tempdir")?;
    let fixture = temp.as_guarded_path().clone();
    let setup = PathResolver::new_guarded(fixture.clone(), fixture.clone())?;
    setup.create_dir_all(&fixture.join(".github")?)?;
    let real_settings = load_repo_file(".github/settings.json")?;
    setup.write_file(
        &fixture.join(".github/settings.json")?,
        real_settings.as_bytes(),
    )?;
    let script = load_settings_script()?;
    let steps = oxdock_core::parse_script(&script).map_err(|err| {
        anyhow::anyhow!(".github/scripts/internal/gha-apply-settings.oxfile failed to parse: {err}")
    })?;
    let mut io = oxdock_core::ExecIo::new();
    io.insert_inherit_env("CARGO_REGISTRY_TOKEN", "");
    let manager = oxdock_logic_tests::recording::RecordingManager::new();
    let fs: Box<dyn oxdock_fs::WorkspaceFs> =
        Box::new(PathResolver::new_guarded(fixture.clone(), fixture.clone())?);
    oxdock_core::run_steps_with_manager_with_modules(fs, &steps, manager.clone(), io, Vec::new())?;
    let calls = format!("{:?}", manager.calls());
    assert!(
        calls.contains("branches/main/protection")
            && calls.contains("branches/pre-release/protection"),
        "applier must PUT protection for both declared branches: {calls}"
    );
    let body_text = setup.read_to_string(&fixture.join("target/settings-body.json")?)?;
    let body: serde_json::Value = serde_json::from_str(&body_text)?;
    assert!(
        body["restrictions"].is_null(),
        "protection body must carry explicit restrictions null: {body}"
    );
    assert_eq!(body["enforce_admins"], serde_json::json!(false));
    assert_eq!(
        body["required_pull_request_reviews"]["required_approving_review_count"],
        serde_json::json!(0)
    );
    assert_eq!(
        body["required_status_checks"]["strict"],
        serde_json::json!(true)
    );
    let contexts: Vec<&str> = body["required_status_checks"]["contexts"]
        .as_array()
        .context("contexts must serialize as an array")?
        .iter()
        .filter_map(|ctx| ctx.as_str())
        .collect();
    // The applier overwrites one body file per branch, so the
    // surviving body belongs to the last declared branch.
    let declared: serde_json::Value = serde_json::from_str(&real_settings)?;
    let declared_contexts: Vec<String> = declared["repos"][0]["branches"]
        .as_array()
        .context("declared branches must serialize as an array")?
        .last()
        .context("declared branches must not be empty")?["required_status_checks"]
        .as_array()
        .context("declared contexts must serialize as an array")?
        .iter()
        .filter_map(|ctx| ctx.as_str().map(str::to_string))
        .collect();
    let expected_refs: Vec<&str> = declared_contexts.iter().map(String::as_str).collect();
    assert_eq!(contexts, expected_refs);
    Ok(())
}
