//! Build-script asset pipeline: executes an OxDock DSL script in a tempdir
//! sandbox, materializes the final workdir under `$OUT_DIR`, and emits the
//! typed module consumed by `oxdock_macros::oxdock_embed!`.
//!
//! Contract:
//! - IDE/miri skip predicates emit NO rerun directives, restoring cargo's
//!   default conservative invalidation. Embed additionally writes a
//!   placeholder module (typed surface, `get() -> None`) so symbol
//!   resolution stays intact; prepare writes nothing.
//! - A successful build writes the real module and emits
//!   `cargo:rerun-if-changed` for build.rs, the DSL file (when file-based),
//!   every statically discoverable input, and each `extra_inputs` entry,
//!   plus `cargo:rerun-if-env-changed` for referenced env keys.
//! - Any failure prints a decorated error (full chain + filesystem snapshot)
//!   to stderr so cargo surfaces it before compiling the consumer.

use std::collections::BTreeSet;
use std::collections::HashMap;

use oxdock_diagnostics::DiagnosticResult;

use crate::diagnostics as build_diag;
use oxdock_core::{ExecIo, run_steps_with_lazy_snapshot};
use oxdock_embed::{emit_embed_module, gather_assets, runtime_support_tokens};
#[allow(clippy::disallowed_types)]
use oxdock_fs::UnguardedPath;
use oxdock_fs::{EntryKind, GuardedPath, PathResolver, env as oxdock_env};
use sha2::{Digest, Sha256};

use crate::manifest_paths::module_file_name;
use crate::track::{collect_env_references, plan_input_directives};

/// Where the DSL script comes from.
#[derive(Clone, Copy)]
pub enum DslSource {
    /// DSL file relative to `$CARGO_MANIFEST_DIR`. Watched via
    /// `cargo:rerun-if-changed`.
    File(&'static str),
    /// Inline literal inside build.rs itself (covered by the build.rs watch).
    Inline(&'static str),
}

/// Description of one embedded asset set.
#[derive(Clone)]
pub struct EmbedSpec {
    /// Logical name; also the generated struct identifier.
    pub name: String,
    pub script: DslSource,
    /// Destination directory under `$OUT_DIR`; defaults to lowercase name.
    pub subdir: Option<String>,
    /// Extra watched files/dirs (manifest-relative).
    pub extra_inputs: Vec<&'static str>,
}

impl EmbedSpec {
    pub fn new(name: impl Into<String>, script: DslSource) -> Self {
        Self {
            name: name.into(),
            script,
            subdir: None,
            extra_inputs: Vec::new(),
        }
    }

    pub fn extra_input(mut self, path: &'static str) -> Self {
        self.extra_inputs.push(path);
        self
    }

    pub fn subdir(mut self, dir: impl Into<String>) -> Self {
        self.subdir = Some(dir.into());
        self
    }
}

/// Description of one prepare-only asset set (no runtime module).
///
/// Materializes under `$OUT_DIR/prepared` by default so a bare `prepare`
/// can never wipe sibling asset directories or generated modules.
#[derive(Clone)]
pub struct PrepareSpec {
    pub script: DslSource,
    /// Destination directory under `$OUT_DIR`; defaults to `prepared`.
    pub subdir: Option<String>,
    pub extra_inputs: Vec<&'static str>,
}

impl PrepareSpec {
    pub fn new(script: DslSource) -> Self {
        Self {
            script,
            subdir: None,
            extra_inputs: Vec::new(),
        }
    }

    pub fn extra_input(mut self, path: &'static str) -> Self {
        self.extra_inputs.push(path);
        self
    }

    pub fn subdir(mut self, dir: impl Into<String>) -> Self {
        self.subdir = Some(dir.into());
        self
    }

    fn subdir_name(&self) -> String {
        self.subdir
            .clone()
            .unwrap_or_else(|| "prepared".to_string())
    }
}

/// True when macro/build execution should be skipped for IDE safety.
///
/// Mirrors the historical proc-macro predicates: rust-analyzer internals env,
/// `--cfg miri` in RUSTFLAGS, a rust-analyzer-named host executable, or a
/// VS Code background task (VSCODE_PID without TERM).
pub fn execution_is_skipped() -> bool {
    execution_is_skipped_with(
        |key| std::env::var(key).ok(),
        || {
            std::env::current_exe()
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        },
    )
}

/// Pure form of [`execution_is_skipped`] with injectable lookups so the
/// branch matrix stays unit-testable without mutating process-global state.
pub fn execution_is_skipped_with(
    env: impl Fn(&str) -> Option<String>,
    current_exe: impl FnOnce() -> Option<String>,
) -> bool {
    if env("RUST_ANALYZER_INTERNALS_DO_NOT_USE").is_some() {
        return true;
    }

    if env("RUSTFLAGS")
        .map(|flags| flags.contains("--cfg miri"))
        .unwrap_or(false)
    {
        return true;
    }

    if current_exe()
        .map(|pb| pb.contains("rust-analyzer"))
        .unwrap_or(false)
    {
        return true;
    }

    if env("VSCODE_PID").is_some() && env("TERM").is_none() {
        return true;
    }

    false
}

/// Environment variable whose value is folded into the asset fingerprint
/// when defined, forcing exactly one rebuild per change.
pub const FINGERPRINT_SALT_ENV: &str = "OXDOCK_EMBED_FINGERPRINT_SALT";

/// Environment variable that bypasses the `.oxdock_hash` cache read when
/// truthy (`"1"` or case-insensitive `"true"`).
pub const FORCE_REBUILD_ENV: &str = "OXDOCK_EMBED_FORCE_REBUILD";

/// Pure truthiness rules for [`FORCE_REBUILD_ENV`].
pub fn embed_force_rebuild_from(value: Option<String>) -> bool {
    value
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Process-env form of [`embed_force_rebuild_from`].
pub fn embed_force_rebuild() -> bool {
    embed_force_rebuild_from(std::env::var(FORCE_REBUILD_ENV).ok())
}

/// True when `OXDOCK_EMBED_DEBUG` requests verbose asset-pipeline logging
/// (`1` or any casing of `true`).
pub fn embed_debug_enabled() -> bool {
    debug_enabled_from(std::env::var(oxdock_env::oxdock::EMBED_DEBUG).ok())
}

/// Truthiness rules for debug logging: enabled by `1` or any casing of `true`.
fn debug_enabled_from(value: Option<String>) -> bool {
    value
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Build-script entry point. On failure prints `error[oxdock]: …` plus the
/// decorated executor diagnostics to stderr; cargo then aborts before
/// compiling the consumer.
pub fn embed_assets(spec: &EmbedSpec) -> DiagnosticResult<()> {
    try_embed_assets(spec).inspect_err(|err| {
        eprintln!("error[oxdock]: {err:#}");
    })?;
    Ok(())
}

/// Testable core behind [`embed_assets`]: identical behavior but returns the
/// emitted directive list instead of printing it.
pub fn try_embed_assets(spec: &EmbedSpec) -> DiagnosticResult<Vec<String>> {
    init();
    if execution_is_skipped() {
        init();
        let out_dir = out_dir_root()?;
        let resolver = PathResolver::from_manifest_env()?;
        let module_path = module_guarded_path(&out_dir, &module_file_name(&spec.name))?;
        // Placeholder keeps symbol resolution intact; no directives means
        // cargo's conservative default invalidation still applies.
        resolver.write_file(
            &module_path,
            placeholder_module_source(&spec.name).as_bytes(),
        )?;
        return Ok(Vec::new());
    }

    let directives = run_spec(
        &spec.name,
        spec.script,
        &spec.subdir_name(),
        &spec.extra_inputs,
    )?;

    let out_dir = out_dir_root()?;
    let resolver = PathResolver::from_manifest_env()?;
    let module_path = module_guarded_path(&out_dir, &module_file_name(&spec.name))?;
    let asset_root = out_dir.join(&spec.subdir_name())?;
    // Gather under the target lock so a concurrent materialization of
    // the same tree cannot mutate it mid-walk. The lock is taken
    // unconditionally: it lives in host temp storage and creates
    // nothing in the target, and gating it on the asset root
    // existing would race a concurrent materialization creating
    // that root between the probe and the gather. A missing asset
    // root stays missing (gather reports it).
    let _lock = lock_materialize_target(&resolver, &asset_root)?;
    let assets = gather_assets(&resolver, &asset_root)
        .map_err(|err| build_diag::collect_assets_failed(&err))?;
    let name_ident = syn::Ident::new(&spec.name, proc_macro2::Span::call_site());
    let module =
        emit_embed_module(&name_ident, &assets).map_err(|e| build_diag::emit_module_failed(&e))?;
    resolver.write_file(&module_path, module.to_string().as_bytes())?;
    Ok(directives)
}

/// Prepare-only entry point: materializes assets into `$OUT_DIR` but writes
/// no runtime module.
pub fn prepare_assets(spec: &PrepareSpec) -> DiagnosticResult<()> {
    try_prepare_assets(spec).inspect_err(|err| {
        eprintln!("error[oxdock]: {err:#}");
    })?;
    Ok(())
}

/// Testable core behind [`prepare_assets`].
///
/// Pure delegation to `run_spec`: no cache record is written into
/// `$OUT_DIR/<subdir>`, which stays exactly the materialized script
/// output for build.rs consumers that walk it. Alignment with the
/// proc-macro path lives in `run_spec` itself, whose tracked-input
/// directives resolve against the execution workspace root just
/// like `asset_input_fingerprint_rooted` hashes through it.
pub fn try_prepare_assets(spec: &PrepareSpec) -> DiagnosticResult<Vec<String>> {
    init();
    if execution_is_skipped() {
        return Ok(Vec::new());
    }
    let directives = run_spec(
        "prepare",
        spec.script,
        &spec.subdir_name(),
        &spec.extra_inputs,
    )?;
    Ok(directives)
}

fn init() {
    oxdock_fs::init_temp_gc();
}

fn out_dir_root() -> DiagnosticResult<GuardedPath> {
    let out = std::env::var(oxdock_env::cargo::build::OUT_DIR)
        .map_err(|err| build_diag::out_dir_missing(&err))?;
    GuardedPath::new_root_from_str(&out).map_err(|e| build_diag::invalid_out_dir(&out, &e))
}

fn module_guarded_path(out_dir: &GuardedPath, rel: &str) -> DiagnosticResult<GuardedPath> {
    out_dir
        .join(rel)
        .map_err(|e| build_diag::module_path_rejected(&e))
}

impl EmbedSpec {
    fn subdir_name(&self) -> String {
        self.subdir
            .clone()
            .unwrap_or_else(|| self.name.to_lowercase())
    }
}

fn script_text(source: DslSource) -> DiagnosticResult<(String, Option<String>)> {
    match source {
        DslSource::Inline(text) => Ok((text.to_string(), None)),
        DslSource::File(rel) => {
            let resolver = PathResolver::from_manifest_env()
                .map_err(|err| build_diag::manifest_dir_missing_for_dsl_resolution(&err))?;
            let guarded = resolver
                .root()
                .join(rel)
                .map_err(|e| build_diag::dsl_path_escapes_manifest(rel, &e))?;
            let text = resolver
                .read_to_string(&guarded)
                .map_err(|err| build_diag::dsl_script_read_failed(rel, &err))?;
            Ok((text, Some(rel.to_string())))
        }
    }
}

fn run_spec(
    name: &str,
    script: DslSource,
    subdir: &str,
    extra_inputs: &[&'static str],
) -> DiagnosticResult<Vec<String>> {
    let (text, file_rel) = script_text(script)?;

    // Directives are computed even on the skip path callers may inspect them,
    // but only the non-skip path returns them for emission.
    let steps =
        oxdock_core::parse_script(&text).map_err(|diag| build_diag::script_parse_failed(&diag))?;
    let (changed, env_changed) = plan_input_directives(&steps);

    let mut directives: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let push = |directives: &mut Vec<String>, seen: &mut BTreeSet<String>, d: String| {
        if seen.insert(d.clone()) {
            directives.push(d);
        }
    };

    // Emitting ANY rerun directive disables cargo's default invalidate-
    // everything, so watching build.rs is mandatory completeness.
    let manifest = std::env::var(oxdock_env::cargo::MANIFEST_DIR)
        .map_err(|err| build_diag::manifest_dir_missing_for_directives(&err))?;
    push(
        &mut directives,
        &mut seen,
        format!(
            "cargo:rerun-if-changed={}",
            join_manifest(&manifest, "build.rs")
        ),
    );
    if let Some(rel) = &file_rel {
        push(
            &mut directives,
            &mut seen,
            format!("cargo:rerun-if-changed={}", join_manifest(&manifest, rel)),
        );
    }
    // Tracked script inputs resolve against the execution workspace
    // root (the same root `asset_input_fingerprint_rooted` hashes
    // through and the script snapshots), not the manifest dir: in a
    // multi-crate workspace `COPY in.txt ...` reads
    // `<workspace_root>/in.txt`, so the watch must name that file.
    // build.rs, the DSL file, and `extra_inputs` stay manifest-
    // relative by their own contracts.
    let workspace_root_str = {
        let workspace_root = oxdock_fs::discover_workspace_root()
            .map_err(|err| build_diag::workspace_root_discover_failed(&err))?;
        oxdock_fs::normalized_path(&workspace_root)
    };
    for rel in &changed {
        push(
            &mut directives,
            &mut seen,
            format!(
                "cargo:rerun-if-changed={}",
                join_manifest(&workspace_root_str, rel)
            ),
        );
    }
    for key in &env_changed {
        push(
            &mut directives,
            &mut seen,
            format!("cargo:rerun-if-env-changed={key}"),
        );
    }
    for rel in extra_inputs {
        push(
            &mut directives,
            &mut seen,
            format!("cargo:rerun-if-changed={}", join_manifest(&manifest, rel)),
        );
    }

    build_and_materialize(name, &text, subdir)?;

    Ok(directives)
}

/// Join a directive base and a workspace/manifest-relative input the
/// way a path would: a root base (`/`) yields `/<rel>`, never
/// `//<rel>`, and `.`/`./` inputs name the base itself rather than
/// `<base>/.`. Trailing slashes on the base collapse to one join.
fn join_manifest(manifest: &str, rel: &str) -> String {
    let base = manifest.trim_end_matches('/');
    let base = if base.is_empty() { "/" } else { base };
    let rel = rel.trim_start_matches("./");
    let rel = rel.strip_prefix('/').unwrap_or(rel);
    if rel.is_empty() || rel == "." {
        return base.to_string();
    }
    if base == "/" {
        format!("/{rel}")
    } else {
        format!("{base}/{rel}")
    }
}

/// Execute the DSL in a lazily-created sandbox and copy the final workdir
/// contents into `$OUT_DIR/<subdir>` after clearing stale entries
/// (no merge-with-stale).
///
/// The snapshot directory is created only on first snapshot-targeted use
/// (issue #131): `WORKSPACE LOCAL`-only scripts never create one. LOCKED
/// contract for such runs: `ensure()` is prohibited here. The output dir is
/// emitted EMPTY directly, without syncing from any snapshot or (worse) the
/// live workspace tree.
fn build_and_materialize(name: &str, script: &str, subdir: &str) -> DiagnosticResult<()> {
    let debug = debug_enabled_from(std::env::var(oxdock_env::oxdock::EMBED_DEBUG).ok());

    // Parse first so LOCAL-only scripts never create a snapshot directory.
    let steps =
        oxdock_core::parse_script(script).map_err(|diag| build_diag::script_parse_failed(&diag))?;
    let resolver =
        PathResolver::from_manifest_env().map_err(|err| build_diag::manifest_dir_missing(&err))?;
    let workspace_root = oxdock_fs::discover_workspace_root()
        .map_err(|err| build_diag::workspace_root_discover_failed(&err))?;

    let output = run_steps_with_lazy_snapshot(&workspace_root, &steps, ExecIo::new())
        .map_err(|e| build_diag::script_execution_failed(&e))?;
    let final_cwd = output.final_cwd;

    if debug {
        eprintln!("oxdock: [{name}] final_cwd={}", final_cwd.display());
    }

    let out_dir = out_dir_root()?;
    let target = if subdir.is_empty() {
        out_dir.clone()
    } else {
        out_dir.join(subdir)?
    };

    ensure_materialize_dir(&resolver, &target)?;
    if !output.snapshot.is_materialized() {
        clear_materialize_dir(&resolver, &target)?;
    } else {
        // Narrow allowance: crossing into OUT_DIR requires the audited
        // unguarded escape hatch, exactly as in the historical proc-macro flow.
        #[allow(clippy::disallowed_types)]
        let final_external = UnguardedPath::external(final_cwd.as_path().to_path_buf());
        let meta = resolver
            .metadata_unguarded(&final_external)
            .map_err(|e| build_diag::final_workdir_missing(&final_cwd.display().to_string(), &e))?;
        if !meta.is_dir() {
            return Err(build_diag::final_workdir_not_dir(
                &final_cwd.display().to_string(),
            ));
        }

        stage_materialize(&resolver, &final_external, &target)?;
    }

    if debug {
        eprintln!(
            "oxdock: [{name}] materialized into {}; entries={:?}",
            target.display(),
            resolver.read_dir_entries(&target).ok().map(|v| v.len())
        );
    }
    Ok(())
}

/// Empty a materialize target without a snapshot source: remove every entry
/// except the `.oxdock_hash` cache marker (mirrors `sync_tree`'s stale-entry
/// removal with an empty source set). Used for `WORKSPACE LOCAL`-only runs,
/// where `ensure()` is prohibited and no snapshot exists to sync from.
pub fn clear_materialize_dir(
    resolver: &PathResolver,
    target: &GuardedPath,
) -> DiagnosticResult<()> {
    for entry in resolver.read_dir_entries(target)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".oxdock_hash" || name.starts_with(".oxdock-staging") {
            continue;
        }
        let child = target.join(&name)?;
        match resolver.entry_kind(&child) {
            Ok(EntryKind::Dir) => {
                let _ = resolver.remove_dir_all(&child);
            }
            Ok(EntryKind::File) | Ok(EntryKind::Symlink) => {
                let _ = resolver.remove_file(&child);
            }
            Err(_) => {}
        }
    }
    Ok(())
}

fn ensure_materialize_dir(resolver: &PathResolver, target: &GuardedPath) -> DiagnosticResult<()> {
    if target.as_path().exists() {
        let kind = resolver.entry_kind(target)?;
        if kind != EntryKind::Dir {
            return Err(build_diag::out_dir_target_not_dir(
                &target.display().to_string(),
            ));
        }
        return Ok(());
    }
    resolver
        .create_dir_all(target)
        .map_err(|e| build_diag::out_dir_create_failed(&target.display().to_string(), &e))
}

/// Typed placeholder used when IDE-skip predicates short-circuit the build:
/// same module surface (`get()` → `None`, empty `iter()`), no compile error.
fn placeholder_module_source(name: &str) -> String {
    let mod_ident = format!("__oxdock_embed_{name}");
    let runtime_support = runtime_support_tokens();
    format!(
        "#[allow(clippy::disallowed_methods, clippy::disallowed_types, non_snake_case)]\n\
         pub mod {mod_ident} {{\n    {runtime_support}\n\n    pub struct {name};\n\n    \
         impl {name} {{\n        pub fn get(_file: &str) -> Option<EmbeddedFile> {{\n            None\n        }}\n\n        \
         pub fn iter() -> Filenames {{\n            static EMPTY: [&str; 0] = [];\n            Filenames::from_slice(&EMPTY)\n        }}\n    }}\n}}\n\n\
         pub use {mod_ident}::{name};\n"
    )
}

/// Content fingerprint deciding whether `<out_dir>` may be reused.
///
/// Digest inputs: the raw script text, the out-dir key, every statically
/// discoverable input file (contents; directories walked sorted; missing
/// paths recorded as markers), and every referenced environment variable
/// resolved to `KEY=VALUE` (or `KEY=<unset>`) so environment drift : including
/// `[env:KEY]` guard gating : invalidates the cache.
///
/// `resolver` must be anchored at the directory the script executes
/// against (its `WORKSPACE LOCAL` root), so tracked inputs resolve
/// exactly as they resolve at execution time; `envs` should be the
/// builtin env map (`BuiltinEnv::collect(...).into_envs()`), with
/// `std::env` consulted as fallback for keys it does not define.
pub fn asset_input_fingerprint(
    resolver: &PathResolver,
    script_text: &str,
    steps: &[oxdock_parser::Step],
    out_dir_key: &str,
    envs: &HashMap<String, String>,
) -> DiagnosticResult<String> {
    asset_input_fingerprint_rooted(resolver, script_text, steps, out_dir_key, envs, "")
}

/// Root-aware form of [`asset_input_fingerprint`]: `root_key` is a
/// location-independent discriminator for the execution root (for
/// example `"discover"`, `"cargo_manifest"`, or a normalized
/// manifest-relative literal path), hashed so switching `root:`
/// invalidates the cache even when script text and environment are
/// unchanged. An empty `root_key` contributes nothing, preserving
/// legacy digests for callers without an explicit root.
pub fn asset_input_fingerprint_rooted(
    resolver: &PathResolver,
    script_text: &str,
    steps: &[oxdock_parser::Step],
    out_dir_key: &str,
    envs: &HashMap<String, String>,
    root_key: &str,
) -> DiagnosticResult<String> {
    let mut hasher = Sha256::new();
    hasher.update(script_text.as_bytes());
    hasher.update(b"\0");
    hasher.update(out_dir_key.as_bytes());
    hasher.update(b"\0");
    if !root_key.is_empty() {
        // Length-framed: the root segment can never be confused with
        // the tracked input/env records that follow it.
        hasher.update(b"root\0");
        hasher.update((root_key.len() as u64).to_le_bytes());
        hasher.update(root_key.as_bytes());
        hasher.update(b"\0");
    }

    let root = resolver.root().clone();
    let (changed, _env_changed) = plan_input_directives(steps);
    for rel in &changed {
        hash_input_path(resolver, &root, rel, &mut hasher)?;
    }

    for key in collect_env_references(steps) {
        let value = envs.get(&key).cloned().or_else(|| std::env::var(&key).ok());
        match value {
            Some(v) => hasher.update(format!("{key}={v}\0").as_bytes()),
            None => hasher.update(format!("{key}=<unset>\0").as_bytes()),
        }
    }

    // Precision invalidation lever: a defined salt shifts the expected digest,
    // forcing exactly one rebuild; absent salt contributes nothing so existing
    // caches stay valid across the upgrade.
    let salt = envs
        .get(FINGERPRINT_SALT_ENV)
        .cloned()
        .or_else(|| std::env::var(FINGERPRINT_SALT_ENV).ok());
    if let Some(salt) = salt {
        hasher.update(format!("SALT={salt}\0").as_bytes());
    }

    let digest = hasher.finalize();
    let bytes: &[u8] = digest.as_ref();
    Ok(oxdock_utils::hex_encode(bytes))
}

fn hash_input_path(
    resolver: &PathResolver,
    root: &GuardedPath,
    rel: &str,
    hasher: &mut Sha256,
) -> DiagnosticResult<()> {
    let guarded = root.join(rel)?;
    match resolver.entry_kind(&guarded) {
        // Following inspection resolves links to their targets, so a
        // symlink hashes exactly like the file it points at.
        Ok(EntryKind::File) | Ok(EntryKind::Symlink) => {
            hasher.update(b"F\0");
            hasher.update(rel.as_bytes());
            hasher.update(b"\0");
            hasher.update(&resolver.read_file(&guarded)?);
        }
        Ok(EntryKind::Dir) => {
            hasher.update(b"D\0");
            hasher.update(rel.as_bytes());
            hasher.update(b"\0");
            let mut entries = resolver.read_dir_entries(&guarded)?;
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let name = entry.file_name().to_string_lossy().to_string();
                let child_rel = format!("{rel}/{name}");
                hash_input_path(resolver, root, &child_rel, hasher)?;
            }
        }
        Err(_) => {
            hasher.update(b"MISSING\0");
            hasher.update(rel.as_bytes());
            hasher.update(b"\0");
        }
    }
    Ok(())
}

/// Internal sandbox marker files stripped from materialized output.
const SANDBOX_MARKERS: [&str; 2] = [".oxdock-tempdir", ".oxdock-tempdir.lock"];

/// Legacy in-target lock file name, kept so pre-relocation lock
/// files are still excluded from `sync_tree` extras removal and
/// `gather_assets`. New locks never create it: see
/// [`lock_materialize_target`].
pub const STAGING_LOCK_FILE: &str = ".oxdock-staging.lock";

/// Exclusive cross-process lock for one materialize target, held for
/// the whole materialize + cache-record + gather transaction so no
/// concurrent expansion of the same `out_dir` can observe or mutate
/// the tree mid-transaction. Backed by an OS advisory file lock
/// (`oxdock_fs::lock_file_exclusive`): the kernel releases it on
/// holder death, with no stealing window.
pub struct MaterializeLock {
    _lock: oxdock_fs::FileLock,
}

/// Host-temp lock file for `target`: keyed by a SHA-256 of the
/// canonical target path under a dedicated per-user temp lock
/// directory. Keeping the lock out of `<out_dir>` means lock
/// acquisition (on cache hits above all) never creates or modifies
/// a file inside the source tree, so `cargo package` verification
/// over an unpacked `.crate` stays clean, and read-only trees can
/// still be locked. The directory is scoped by effective UID on
/// Unix and created owner-only (symlink/other-owner dirs rejected)
/// behind `oxdock_fs::lock_user_temp_key`, which owns that system
/// boundary: shared `/tmp` is sticky-bit world-writable, so a single
/// global lock directory would be owned by whichever user built
/// first and every other UID would fail creating lock files inside
/// it. The lock file is persistent and never unlinked, exactly as
/// `lock_file_exclusive` requires.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn materialize_lock_path(target: &GuardedPath) -> DiagnosticResult<std::path::PathBuf> {
    let canonical = canonical_target_path(target.as_path());
    let digest = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
    let key = oxdock_utils::hex_encode(digest.as_slice());
    oxdock_fs::lock_user_temp_key("oxdock-materialize-locks", &key)
}

/// Canonical form of a (possibly not-yet-existing) target path:
/// canonicalize the deepest existing ancestor, then append the
/// remaining suffix lexically (`.` drops, `..` pops). Under Miri
/// there is no host filesystem to canonicalize against, so the
/// whole path is normalized lexically.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn canonical_target_path(path: &std::path::Path) -> std::path::PathBuf {
    #[cfg(miri)]
    {
        lexical_normalize(path, std::path::PathBuf::new())
    }
    #[cfg(not(miri))]
    {
        let mut ancestor = path;
        while !ancestor.exists() {
            match ancestor.parent() {
                Some(parent) if parent != ancestor => ancestor = parent,
                _ => break,
            }
        }
        let base = std::fs::canonicalize(ancestor).unwrap_or_else(|_| ancestor.to_path_buf());
        let suffix = path.strip_prefix(ancestor).unwrap_or(path);
        lexical_normalize(suffix, base)
    }
}

/// Append `rel` onto `base`, resolving `.`/`..` lexically.
#[allow(clippy::disallowed_types)]
fn lexical_normalize(rel: &std::path::Path, mut base: std::path::PathBuf) -> std::path::PathBuf {
    use std::path::Component;
    if rel.is_absolute() && base.as_os_str().is_empty() {
        // Absolute path with no base: keep its own root/prefix.
        for component in rel.components() {
            match component {
                Component::RootDir => base.push("/"),
                Component::Prefix(prefix) => base.push(prefix.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    base.pop();
                }
                Component::Normal(seg) => base.push(seg),
            }
        }
        return base;
    }
    for component in rel.components() {
        match component {
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                base.pop();
            }
            Component::Normal(seg) => base.push(seg),
        }
    }
    base
}

/// Lock `target` for a materialize transaction. The advisory lock
/// file lives in host temp storage (see `materialize_lock_path`),
/// never inside `target`, and acquiring it creates nothing in the
/// target tree: callers that need the directory itself create it
/// through their resolver before or during the transaction. The
/// `resolver` parameter is retained for call-site compatibility;
/// lock placement deliberately bypasses it so cache-hit reads over
/// read-only or package-verified trees stay mutation-free.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub fn lock_materialize_target(
    _resolver: &PathResolver,
    target: &GuardedPath,
) -> DiagnosticResult<MaterializeLock> {
    let lock_path = materialize_lock_path(target)?;
    let lock = oxdock_fs::lock_file_exclusive(&lock_path).map_err(|err| {
        build_diag::operation_failed_fallback(&format!(
            "failed to lock staging target {}: {err:#}",
            target.display()
        ))
    })?;
    Ok(MaterializeLock { _lock: lock })
}

/// Best-effort form of [`lock_materialize_target`] for cache-hit
/// paths.
///
/// - Success: `Some(lock)`; the caller gathers under the lock.
/// - This lock never writes inside `target`, so a pure cache hit
///   leaves packaged/read-only trees byte-for-byte untouched.
/// - Ordinary failures degrade to `None` (caller gathers
///   unlocked): read-only temp, timeout vs a live holder.
/// - Refusals propagate as `Err` (active-attack signal, never
///   silently downgraded to an unlocked gather):
///   - lock dir refused (`fs.lock_dir.refused`), and
///   - lock file is a planted link (`fs.lock_file.refused`).
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub fn try_lock_materialize_target(
    _resolver: &PathResolver,
    target: &GuardedPath,
) -> DiagnosticResult<Option<MaterializeLock>> {
    let lock_path = match materialize_lock_path(target) {
        Ok(path) => path,
        Err(err) if err.key() == oxdock_fs::diagnostics::KEY_LOCK_DIR_REFUSED => {
            return Err(err);
        }
        Err(_) => return Ok(None),
    };
    match oxdock_fs::lock_file_exclusive(&lock_path) {
        Ok(lock) => Ok(Some(MaterializeLock { _lock: lock })),
        // A planted link at the lock file is an active-attack
        // signal like a refused lock dir: fail loudly instead
        // of gathering unlocked over it.
        Err(err) if err.key() == oxdock_fs::diagnostics::KEY_LOCK_FILE_REFUSED => Err(err),
        Err(_) => Ok(None),
    }
}

/// Atomically-ish materialize `final_external` into `target`.
///
/// Takes the target lock first, copies the built tree into a
/// per-call managed temp staging directory (outside the source
/// tree entirely, so concurrent `WORKSPACE LOCAL` walks and
/// `gather_assets` never observe live staging content), strips
/// sandbox markers, then syncs into `target`
/// file-by-file (overwrite-copy: no destructive wipe of the live
/// directory, no exclusive-handle renames), removing top-level
/// entries that are no longer part of the build output (except
/// `.oxdock_hash`, the lock file, and staging dirs, which are
/// preserved), and finally deletes its own staging directory.
/// Windows-safe by construction: no remove-then-rename races
/// against AV/indexer handle locks. Concurrent expansions of the
/// same crate materialize safely (#465 R6).
#[allow(clippy::disallowed_types)]
pub fn stage_materialize(
    resolver: &PathResolver,
    final_external: &UnguardedPath,
    target: &GuardedPath,
) -> DiagnosticResult<()> {
    let _lock = lock_materialize_target(resolver, target)?;
    stage_materialize_locked(resolver, final_external, target)
}

/// [`stage_materialize`] for callers that already hold the target
/// lock from [`lock_materialize_target`] across a wider transaction
/// (materialize + cache-hash record + gather). The caller owns
/// keeping the lock alive for the whole transaction.
#[allow(clippy::disallowed_types)]
pub fn stage_materialize_locked(
    resolver: &PathResolver,
    final_external: &UnguardedPath,
    target: &GuardedPath,
) -> DiagnosticResult<()> {
    // Stage in managed temp storage, never in the source tree: a
    // `GuardedTempDir` (PID-locked, temp-GC swept, deleted on drop)
    // keeps `CARGO_MANIFEST_DIR` clean across concurrent expansions
    // for every guard-root shape of target and resolver. Sync is
    // copy-based, so the temp filesystem need not match the target.
    //
    // The staged tree lives in a `stage` CHILD of the tempdir root:
    // the root's own `.oxdock-tempdir`/`.oxdock-tempdir.lock` are
    // the live owner's PID-lock markers and must survive untouched
    // until `stage_temp` drops (a concurrent temp-GC sweep would
    // otherwise reclaim the tree mid-sync, and on Windows deleting
    // the held lock file can fail with a sharing violation).
    let stage_temp = GuardedPath::tempdir()?;
    let stage_root = stage_temp.as_guarded_path().clone();
    let stage = stage_root.join("stage")?;
    // One system-switched resolver rooted at the staging tempdir:
    // it reads/cleans the stage only. Every write to `target` goes
    // through the caller's `resolver` under its guard policy (see
    // `sync_tree_split`), never through this unrestricted resolver.
    let mut stage_resolver = PathResolver::new_guarded(stage_root.clone(), stage_root)?;
    stage_resolver.switch_to_system();

    let copied = stage_resolver
        .copy_dir_from_unguarded(final_external, &stage)
        .map_err(|e| build_diag::stage_copy_failed(&e));
    let copied = copied.and_then(|()| {
        // Strip sandbox markers the copied tree carried at its own
        // root (inside the `stage` child); the tempdir root's own
        // markers are a different set of files and stay intact.
        for marker in SANDBOX_MARKERS {
            let marker_path = stage.join(marker)?;
            if stage_resolver.entry_kind(&marker_path).is_ok() {
                stage_resolver.remove_file(&marker_path)?;
            }
        }
        Ok(())
    });

    let result = copied.and_then(|()| sync_tree_split(&stage_resolver, &stage, resolver, target));

    // Staging cleanup must complete before the caller records the cache
    // hash. On success a cleanup failure is the result (a stranded
    // staging tree must fail loud instead of shipping under a valid
    // hash); on failure the original error wins and cleanup is
    // best-effort (the tempdir drop retries the whole root either way).
    // Only the `stage` child is removed here, never the tempdir root.
    match result {
        Ok(()) => {
            stage_resolver.remove_dir_all(&stage)?;
            Ok(())
        }
        Err(err) => {
            let _ = stage_resolver.remove_dir_all(&stage);
            Err(err)
        }
    }
}

/// Overwrite-copy merge of `src` into `dst`: files are copied over existing
/// destinations, directories are created as needed and recursed, and entries
/// present in `dst` but absent from `src` are removed (best-effort, except
/// `.oxdock_hash`, which is always preserved) so the
/// destination never accumulates stale artifacts.
pub fn sync_tree(
    resolver: &PathResolver,
    src: &GuardedPath,
    dst: &GuardedPath,
) -> DiagnosticResult<()> {
    sync_tree_split(resolver, src, resolver, dst)
}

/// [`sync_tree`] across two resolvers: reads and source-side checks
/// go through `src_resolver`, while every directory creation, file
/// write, and stale-entry removal on the destination goes through
/// `dst_resolver` under its guard policy. Staging uses this split so
/// the unrestricted temp resolver never writes the target, and so
/// synthetic (Miri) backends see each side through its own resolver.
#[allow(clippy::disallowed_types)]
fn sync_tree_split(
    src_resolver: &PathResolver,
    src: &GuardedPath,
    dst_resolver: &PathResolver,
    dst: &GuardedPath,
) -> DiagnosticResult<()> {
    dst_resolver.create_dir_all(dst)?;

    let src_entries = src_resolver.read_dir_entries(src)?;
    let mut src_names: std::collections::BTreeSet<String> = Default::default();
    for entry in &src_entries {
        src_names.insert(entry.file_name().to_string_lossy().into_owned());
    }

    for entry in &src_entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let src_child = src.join(&name)?;
        let dst_child = dst.join(&name)?;
        match entry
            .file_type()
            .map_err(|e| build_diag::dir_entry_type_failed(&e))?
        {
            ft if ft.is_dir() => {
                dst_resolver.create_dir_all(&dst_child)?;
                sync_tree_split(src_resolver, &src_child, dst_resolver, &dst_child)?;
            }
            _ => {
                // Native copy preserves `fs::copy` permission
                // semantics and applies the destination resolver's
                // write policy to `dst_child`; the source is our own
                // freshly staged tree, read host-direct. Under Miri
                // there is no host file to copy from, so bytes move
                // through each side's own backend instead.
                #[cfg(not(miri))]
                {
                    let src_external = UnguardedPath::external(src_child.as_path().to_path_buf());
                    dst_resolver.copy_file_from_unguarded(&src_external, &dst_child)?;
                }
                #[cfg(miri)]
                {
                    let bytes = src_resolver.read_file(&src_child)?;
                    dst_resolver.write_file(&dst_child, &bytes)?;
                }
            }
        }
    }

    // Remove destination extras the new output no longer contains.
    // Staging dirs (any caller's) are internal artifacts, never output:
    // removing another in-flight expansion's staging would race its copy.
    for entry in dst_resolver.read_dir_entries(dst)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if src_names.contains(&name)
            || name == ".oxdock_hash"
            || name.starts_with(".oxdock-staging")
        {
            continue;
        }
        let dst_child = dst.join(&name)?;
        match dst_resolver.entry_kind(&dst_child) {
            Ok(EntryKind::Dir) => {
                let _ = dst_resolver.remove_dir_all(&dst_child);
            }
            Ok(EntryKind::File) | Ok(EntryKind::Symlink) => {
                let _ = dst_resolver.remove_file(&dst_child);
            }
            Err(_) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod fingerprint_tests {
    use super::*;
    use oxdock_parser::{
        Arg, KEYWORD_COPY, KEYWORD_ECHO, KEYWORD_ECHO_STDERR, KEYWORD_ENV, KEYWORD_WRITE, StepKind,
        commands::join_value, parse_script,
    };
    use std::collections::HashMap;

    fn test_lower(name: &str, args: Vec<Arg>) -> oxdock_parser::ParseResult<StepKind> {
        match name {
            KEYWORD_COPY => {
                let from = args.first().cloned().ok_or_else(|| {
                    oxdock_parser::ParseError::validation(
                        KEYWORD_COPY,
                        format!("{KEYWORD_COPY} requires source"),
                        &oxdock_parser::SpanContext::line_only(0),
                    )
                })?;
                let to = args.get(1).cloned().ok_or_else(|| {
                    oxdock_parser::ParseError::validation(
                        KEYWORD_COPY,
                        format!("{KEYWORD_COPY} requires destination"),
                        &oxdock_parser::SpanContext::line_only(0),
                    )
                })?;
                Ok(StepKind::Copy {
                    from_workspace: None,
                    from_host: false,
                    to_host: false,
                    from,
                    to,
                })
            }
            KEYWORD_WRITE => {
                let mut it = args.into_iter();
                let path = it.next().ok_or_else(|| {
                    oxdock_parser::ParseError::validation(
                        KEYWORD_WRITE,
                        format!("{KEYWORD_WRITE} requires path"),
                        &oxdock_parser::SpanContext::line_only(0),
                    )
                })?;
                let remaining: Vec<_> = it.collect();
                let contents = if remaining.is_empty() {
                    None
                } else {
                    Some(join_value(remaining, KEYWORD_WRITE)?)
                };
                Ok(StepKind::Write { path, contents })
            }
            KEYWORD_ECHO => Ok(StepKind::Echo(join_value(args, KEYWORD_ECHO)?)),
            KEYWORD_ECHO_STDERR => Ok(StepKind::EchoStderr(join_value(args, KEYWORD_ECHO_STDERR)?)),
            KEYWORD_ENV => Ok(oxdock_parser::commands::lower_env_assignment(args)?),
            _ => Err(oxdock_parser::ParseError::unknown_command(
                name,
                format!("unknown command {name:?}"),
                None,
                &oxdock_parser::SpanContext::line_only(0),
            )),
        }
    }

    fn ctx() -> (oxdock_fs::GuardedTempDir, PathResolver) {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        let resolver = PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver");
        resolver
            .write_file(&root.join("in.txt").unwrap(), b"payload")
            .ok();
        resolver
            .write_file(
                &root.join("script.oxdock").unwrap(),
                b"COPY \"in.txt\" out.txt",
            )
            .ok();
        (temp, resolver)
    }

    const SCRIPT: &str = "COPY in.txt out.txt";

    /// LOCKED contract (issue #131): LOCAL-only runs emit an EMPTY output dir
    /// without any snapshot. Stale entries are cleared, the `.oxdock_hash`
    /// cache marker is preserved.
    #[test]
    fn clear_materialize_dir_empties_target_but_keeps_hash() -> DiagnosticResult<()> {
        let (_t, resolver) = ctx();
        let ctx_root = resolver.root().clone();
        let target = ctx_root.join("out-target").unwrap();
        resolver.create_dir_all(&target)?;
        resolver.write_file(&target.join("stale.txt").unwrap(), b"stale")?;
        resolver.create_dir_all(&target.join("stale-dir").unwrap())?;
        resolver.write_file(&target.join(".oxdock_hash").unwrap(), b"hash")?;

        super::clear_materialize_dir(&resolver, &target)?;

        let names: Vec<String> = resolver
            .read_dir_entries(&target)?
            .iter()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![".oxdock_hash".to_string()]);
        Ok(())
    }

    #[test]
    fn fingerprint_is_deterministic_and_sensitive() -> DiagnosticResult<()> {
        // Hermetic: pin the process-level salt away from other parallel tests.
        let _salt = oxdock_sys_test_utils::TestEnvGuard::remove(FINGERPRINT_SALT_ENV);
        let (_t, resolver) = ctx();
        let steps = parse_script(SCRIPT, test_lower).unwrap();
        let mut envs = HashMap::new();

        let a = asset_input_fingerprint(&resolver, SCRIPT, &steps, "out", &envs).unwrap();
        // Environment drift only applies to keys the script actually
        // references; use an env-referencing variant for that scenario.
        const ENV_SCRIPT: &str = "WRITE out.txt \"{{ env:TAG }}\"";
        let env_steps = parse_script(ENV_SCRIPT, test_lower).unwrap();
        let base_env =
            asset_input_fingerprint(&resolver, ENV_SCRIPT, &env_steps, "out", &envs).unwrap();
        let b = asset_input_fingerprint(&resolver, SCRIPT, &steps, "out", &envs).unwrap();
        assert_eq!(a, b, "deterministic");

        let script_edit =
            asset_input_fingerprint(&resolver, "COPY in.txt other.txt", &steps, "out", &envs)
                .unwrap();
        assert_ne!(a, script_edit, "script edit must invalidate");

        let out_edit = asset_input_fingerprint(&resolver, SCRIPT, &steps, "other", &envs).unwrap();
        assert_ne!(a, out_edit, "out-dir key change must invalidate");

        // Input file content change.
        let root = resolver.root().clone();
        resolver.write_file(&root.join("in.txt").unwrap(), b"payload2")?;
        let input_edit = asset_input_fingerprint(&resolver, SCRIPT, &steps, "out", &envs).unwrap();
        assert_ne!(a, input_edit, "input content edit must invalidate");

        // Environment drift: value change invalidates for referenced keys.
        envs.insert("TAG".into(), "v1".into());
        let env_v1 =
            asset_input_fingerprint(&resolver, ENV_SCRIPT, &env_steps, "out", &envs).unwrap();
        envs.insert("TAG".into(), "v2".into());
        let env_v2 =
            asset_input_fingerprint(&resolver, ENV_SCRIPT, &env_steps, "out", &envs).unwrap();
        assert_ne!(base_env, env_v1, "unset->set must invalidate");
        assert_ne!(env_v1, env_v2, "env value drift must invalidate");
        let _ = env_edit_placeholder(&a);
        Ok(())
    }

    fn env_edit_placeholder(a: &str) -> &str {
        a
    }

    #[test]
    fn salt_changes_digest_only_when_defined() -> DiagnosticResult<()> {
        let (_t, resolver) = ctx();
        let steps = parse_script(SCRIPT, test_lower).unwrap();
        let envs: HashMap<String, String> = HashMap::new();

        let baseline = asset_input_fingerprint(&resolver, SCRIPT, &steps, "out", &envs).unwrap();

        // Defined salt (even empty) shifts the digest...
        let mut salted_empty = envs.clone();
        salted_empty.insert(FINGERPRINT_SALT_ENV.into(), String::new());
        let with_empty_salt =
            asset_input_fingerprint(&resolver, SCRIPT, &steps, "out", &salted_empty).unwrap();
        assert_ne!(baseline, with_empty_salt, "empty-but-defined salt counts");

        // ...and different values differ from each other.
        let mut salted_a = envs.clone();
        salted_a.insert(FINGERPRINT_SALT_ENV.into(), "a".into());
        let salt_a = asset_input_fingerprint(&resolver, SCRIPT, &steps, "out", &salted_a).unwrap();
        assert_ne!(with_empty_salt, salt_a);

        // Unsalted baseline is unaffected by an unrelated process env value
        // because absent-from-map + absent-from-process contributes nothing.
        Ok(())
    }

    #[test]
    fn salt_map_entry_overrides_process_env() -> DiagnosticResult<()> {
        use oxdock_sys_test_utils::TestEnvGuard;

        let (_t, resolver) = ctx();
        let steps = parse_script(SCRIPT, test_lower).unwrap();
        const SCRIPT_REF: &str = SCRIPT;

        let mut map_only = HashMap::new();
        map_only.insert(FINGERPRINT_SALT_ENV.into(), "from-map".into());

        // Process env says something different; the explicit map must win.
        let _proc = TestEnvGuard::set(FINGERPRINT_SALT_ENV, "from-process");
        let with_proc =
            asset_input_fingerprint(&resolver, SCRIPT_REF, &steps, "out", &map_only).unwrap();
        drop(_proc);

        let without_proc =
            asset_input_fingerprint(&resolver, SCRIPT_REF, &steps, "out", &map_only).unwrap();
        assert_eq!(
            with_proc, without_proc,
            "map entry must override process env"
        );
        Ok(())
    }

    #[test]
    fn force_rebuild_truthiness_matrix() {
        use super::{FORCE_REBUILD_ENV, embed_force_rebuild_from};
        let f = embed_force_rebuild_from;
        assert!(f(Some("1".into())));
        assert!(f(Some("true".into())));
        assert!(f(Some("TRUE".into())));
        assert!(f(Some("True".into())));
        assert!(!f(Some("0".into())));
        assert!(!f(Some("yes".into())));
        assert!(!f(Some(String::new())));
        assert!(!f(None));
        // Constant sanity so renames break loudly.
        assert_eq!(FORCE_REBUILD_ENV, "OXDOCK_EMBED_FORCE_REBUILD");
    }

    #[test]
    fn guard_referenced_keys_affect_fingerprint() -> DiagnosticResult<()> {
        // Hermetic: pin the process-level salt away from other parallel tests.
        let _salt = oxdock_sys_test_utils::TestEnvGuard::remove(FINGERPRINT_SALT_ENV);
        let (_t, resolver) = ctx();
        let steps = parse_script("[env:MODE] ECHO on", test_lower).unwrap();
        let mut envs = HashMap::new();
        let unset = asset_input_fingerprint(&resolver, "", &steps, "o", &envs).unwrap();
        envs.insert("MODE".into(), "on".into());
        let set = asset_input_fingerprint(&resolver, "", &steps, "o", &envs).unwrap();
        assert_ne!(unset, set, "guard key unset->set must invalidate");
        Ok(())
    }

    #[test]
    fn rooted_fingerprint_hashes_root_resolver_inputs_and_root_key() -> DiagnosticResult<()> {
        let _salt = oxdock_sys_test_utils::TestEnvGuard::remove(FINGERPRINT_SALT_ENV);
        let (_t_a, resolver_a) = ctx();
        let (_t_b, resolver_b) = ctx();
        let root_b = resolver_b.root().clone();
        resolver_b.write_file(&root_b.join("in.txt")?, b"other payload")?;
        let steps = parse_script(SCRIPT, test_lower).unwrap();
        let envs: HashMap<String, String> = HashMap::new();

        let a =
            asset_input_fingerprint_rooted(&resolver_a, SCRIPT, &steps, "out", &envs, "root-a")?;
        // Same root key, different execution root: the input under the
        // new root hashes differently, so the fingerprint tracks the
        // files execution actually reads.
        let b =
            asset_input_fingerprint_rooted(&resolver_b, SCRIPT, &steps, "out", &envs, "root-a")?;
        assert_ne!(a, b, "rooted resolver must hash the new root's inputs");
        // Same resolver, different root key: switching `root:` alone
        // invalidates even when script and inputs are unchanged.
        let c =
            asset_input_fingerprint_rooted(&resolver_a, SCRIPT, &steps, "out", &envs, "root-b")?;
        assert_ne!(a, c, "root key change must invalidate");
        // Empty key keeps the legacy digest.
        let legacy = asset_input_fingerprint(&resolver_a, SCRIPT, &steps, "out", &envs)?;
        let empty_rooted =
            asset_input_fingerprint_rooted(&resolver_a, SCRIPT, &steps, "out", &envs, "")?;
        assert_eq!(legacy, empty_rooted);
        Ok(())
    }
}

#[cfg(test)]
mod staging_tests {
    use super::*;
    #[allow(clippy::disallowed_types)]
    use oxdock_fs::UnguardedPath;
    use oxdock_fs::{GuardedPath, PathResolver};

    #[test]
    #[cfg_attr(
        miri,
        ignore = "GuardedPath::tempdir and stage_materialize use real filesystem ops"
    )]
    fn staged_materialize_overwrites_removes_stale_and_strips_markers() -> DiagnosticResult<()> {
        let temp = GuardedPath::tempdir()?;
        let root = temp.as_guarded_path().clone();
        let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;

        // Build output tree.
        let src = root.join("__src")?;
        resolver.create_dir_all(&src)?;
        resolver.write_file(&src.join("keep.txt")?, b"new")?;
        resolver.write_file(&src.join("nested/deep.txt")?, b"d")?;

        // Pre-existing target with stale content + markers.
        let target = root.join("assets")?;
        resolver.create_dir_all(&target)?;
        resolver.write_file(&target.join("keep.txt")?, b"old")?;
        resolver.write_file(&target.join("stale.txt")?, b"stale")?;
        resolver.write_file(&target.join(".oxdock-tempdir")?, b"m")?;

        #[allow(clippy::disallowed_types)]
        let external = UnguardedPath::external(src.as_path().to_path_buf());
        stage_materialize(&resolver, &external, &target)?;

        assert_eq!(
            resolver.read_to_string(&target.join("keep.txt")?)?,
            "new",
            "existing files must be overwritten"
        );
        assert_eq!(
            resolver.read_to_string(&target.join("nested/deep.txt")?)?,
            "d"
        );
        assert!(
            resolver.entry_kind(&target.join("stale.txt")?).is_err(),
            "stale top-level entries must be removed"
        );
        assert!(
            resolver
                .entry_kind(&target.join(".oxdock-tempdir")?)
                .is_err(),
            "sandbox markers must be stripped"
        );
        assert!(
            resolver
                .entry_kind(&target.join(".oxdock-staging")?)
                .is_err(),
            "no staging residue may remain"
        );
        Ok(())
    }

    #[test]
    fn join_manifest_normalizes_root_and_dot_inputs() {
        assert_eq!(join_manifest("/", "in.txt"), "/in.txt");
        assert_eq!(join_manifest("/", "."), "/");
        assert_eq!(join_manifest("/ws", "."), "/ws");
        assert_eq!(join_manifest("/ws/", "in.txt"), "/ws/in.txt");
        assert_eq!(join_manifest("/ws", "./in.txt"), "/ws/in.txt");
        assert_eq!(join_manifest("/ws/", "./in.txt"), "/ws/in.txt");
        assert_eq!(join_manifest("/ws", "sub/in.txt"), "/ws/sub/in.txt");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "lock path derivation probes the host filesystem for existing ancestors"
    )]
    fn cache_hit_lock_never_touches_target() -> DiagnosticResult<()> {
        // A pure cache hit takes the best-effort lock and gathers: the
        // lock file must land in host temp storage, never inside the
        // target, or `cargo package` verification over an unpacked
        // `.crate` would observe a created file in the source tree.
        let temp = GuardedPath::tempdir()?;
        let root = temp.as_guarded_path().clone();
        let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
        let target = root.join("prebuilt")?;
        resolver.create_dir_all(&target)?;
        resolver.write_file(&target.join("keep.txt")?, b"payload")?;

        let lock_path = materialize_lock_path(&target)?;
        assert!(
            !lock_path.starts_with(target.as_path()),
            "lock file must live outside the target: {}",
            lock_path.display()
        );
        assert!(
            lock_path
                .parent()
                .and_then(|p| p.file_name())
                .is_some_and(|n| n.to_string_lossy().starts_with("oxdock-materialize-locks")),
            "lock dir must be the dedicated per-user temp dir: {}",
            lock_path.display()
        );

        let _lock = try_lock_materialize_target(&resolver, &target)?
            .expect("host-temp lock must be takable");
        let names: Vec<String> = resolver
            .read_dir_entries(&target)?
            .iter()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec!["keep.txt".to_string()],
            "target must stay untouched"
        );
        Ok(())
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "GuardedPath::tempdir and stage_materialize use real filesystem ops"
    )]
    fn concurrent_stage_materialize_into_same_target() -> DiagnosticResult<()> {
        let temp = GuardedPath::tempdir()?;
        let root = temp.as_guarded_path().clone();
        let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
        let target = root.join("assets")?;
        resolver.create_dir_all(&target)?;

        let mut externals = Vec::new();
        for (name, body) in [("a", "aaaa"), ("b", "bbbb")] {
            let src = root.join(&format!("__src{name}"))?;
            resolver.create_dir_all(&src)?;
            resolver.write_file(&src.join("keep.txt")?, body.as_bytes())?;
            #[allow(clippy::disallowed_types)]
            externals.push(UnguardedPath::external(src.as_path().to_path_buf()));
        }

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(externals.len()));
        let mut handles = Vec::new();
        for external in externals {
            let resolver = resolver.clone();
            let target = target.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                stage_materialize(&resolver, &external, &target)
            }));
        }
        for handle in handles {
            handle
                .join()
                .expect("staging thread")
                .expect("concurrent staging");
        }

        let final_body = resolver.read_to_string(&target.join("keep.txt")?)?;
        assert!(
            final_body == "aaaa" || final_body == "bbbb",
            "final tree must be one complete staging, got {final_body:?}"
        );
        for entry in resolver.read_dir_entries(&target)? {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with(".oxdock-staging"),
                "staging residue remains: {name}"
            );
        }
        assert!(
            resolver
                .entry_kind(&root.join(".oxdock-staging.lock")?)
                .is_err(),
            "no lock file may be written beside the target"
        );
        assert!(
            resolver
                .entry_kind(&target.join(STAGING_LOCK_FILE)?)
                .is_err(),
            "no lock file may be written inside the target"
        );
        for entry in resolver.read_dir_entries(&root)? {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with(".oxdock-staging"),
                "sibling staging residue remains: {name}"
            );
        }
        Ok(())
    }
}
