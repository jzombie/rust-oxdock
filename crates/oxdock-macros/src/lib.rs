#![doc = include_str!("../README.md")]

use oxdock_build::{
    MaterializeLock, STAGING_LOCK_FILE, asset_input_fingerprint_rooted, clear_materialize_dir,
    embed_debug_enabled, embed_force_rebuild, execution_is_skipped, lock_materialize_target,
    stage_materialize, stage_materialize_locked, try_lock_materialize_target,
};
use oxdock_core::{ExecIo, run_steps_with_lazy_snapshot};
use oxdock_embed::{emit_embed_module, gather_assets, runtime_support_tokens};
#[allow(clippy::disallowed_types)]
use oxdock_fs::UnguardedPath;
use oxdock_fs::{GuardedPath, PathResolver};
use oxdock_parser::{DslMacroInput, RootSource, ScriptSource};
use oxdock_process::BuiltinEnv;
use proc_macro::TokenStream;
use proc_macro2::TokenTree;
use quote::quote;
use syn::parse_macro_input;

/// Runs the DSL at compile-time, materializes assets, and emits a struct
/// with embedded bytes via include_bytes!.
///
/// See the crate docs for the full inline contract.
#[proc_macro]
pub fn oxdock_embed(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DslMacroInput);
    expand_embed_tokens(&input).into()
}

/// Executes the DSL like [`oxdock_embed!`] but emits no runtime module. Use this when
/// the assets only need to exist during the build.
#[proc_macro]
pub fn oxdock_prepare(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DslMacroInput);
    match expand_prepare_internal(&input) {
        Ok(()) => TokenStream::new(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Cache validity file: first line is the hex digest, every following
/// line must be empty or a `#` comment. `# written by ...` names the
/// invoking macro; `# asset: <rel>` pins one staged file. Validation
/// requires the digest to match and every listed asset to exist, so a
/// wiped staging dir with a surviving hash fails instead of embedding
/// silence. Anything else fails closed, and the file always answers
/// who wrote it.
const HASH_FILE: &str = ".oxdock_hash";
const STAGING_DIR: &str = ".oxdock-staging";

/// True when an internal artifact (`hash` marker / staging residue / sandbox
/// markers) would otherwise leak into embedded assets.
fn is_internal_artifact(rel_path: &str) -> bool {
    rel_path == HASH_FILE
        || rel_path == STAGING_LOCK_FILE
        || rel_path.starts_with(STAGING_DIR)
        || rel_path.starts_with(".oxdock-tempdir")
}

fn join_guard(base: &GuardedPath, rel: &str, span: proc_macro2::Span) -> syn::Result<GuardedPath> {
    base.join(rel)
        .map_err(|e| syn::Error::new(span, e.to_string()))
}

fn embed_module_ident(name: &syn::Ident) -> syn::Ident {
    syn::Ident::new(
        &format!("__oxdock_embed_{}", name),
        proc_macro2::Span::call_site(),
    )
}

fn embed_error_stub(name: &syn::Ident) -> proc_macro2::TokenStream {
    let mod_ident = embed_module_ident(name);
    let runtime_support = runtime_support_tokens();
    quote! {
        #[allow(clippy::disallowed_methods, clippy::disallowed_types, non_snake_case)]
        pub mod #mod_ident {
            #runtime_support

            pub struct #name;

            impl #name {
                pub fn get(
                    _file: &str,
                ) -> Option<EmbeddedFile> {
                    None
                }

                pub fn iter() -> Filenames {
                    static EMPTY: [&str; 0] = [];
                    Filenames::from_slice(&EMPTY)
                }
            }
        }

        pub use #mod_ident::#name;
    }
}

fn expand_embed_tokens(input: &DslMacroInput) -> proc_macro2::TokenStream {
    match expand_embed_internal(input) {
        Ok(ts) => ts,
        Err(err) => {
            let compile_error = err.to_compile_error();
            let stub = embed_error_stub(&input.name);
            quote! {
                #compile_error
                #stub
            }
        }
    }
}

/// Extracts DSL text plus a representative span from either literal or braced
/// script forms.
fn script_source_text(
    source: &ScriptSource,
    fallback_span: proc_macro2::Span,
) -> syn::Result<(String, proc_macro2::Span)> {
    match source {
        ScriptSource::Literal(lit) => Ok((lit.value(), lit.span())),
        ScriptSource::Braced(ts) => {
            let text = oxdock_parser::script_from_braced_tokens(ts);
            Ok((text, fallback_span))
        }
    }
}

/// Runs `f`, converting panics from the asset engine into `syn::Error`s so a
/// bug can never unwind the host compiler process.
fn catch_engine_panics<T>(
    span: proc_macro2::Span,
    f: impl FnOnce() -> syn::Result<T>,
) -> syn::Result<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(payload) => {
            let msg = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_string()))
                .unwrap_or_else(|| "unknown panic".to_string());
            Err(syn::Error::new(
                span,
                format!("asset engine panicked: {msg}"),
            ))
        }
    }
}

struct InlinePlan {
    script_src: String,
    script_span: proc_macro2::Span,
    manifest_resolver: PathResolver,
    out_dir: GuardedPath,
    workspace_root: GuardedPath,
    fingerprint: String,
}

/// Resolve the explicit `root:` field (or discovery when absent) to
/// the LOCAL workspace root the script runs against. The root never
/// enters the script text; its discriminator (below) enters the
/// fingerprint so switching `root:` invalidates the cache.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn resolve_workspace_root(
    input: &DslMacroInput,
    manifest_resolver: &PathResolver,
    span: proc_macro2::Span,
) -> syn::Result<GuardedPath> {
    match &input.root {
        None => {
            oxdock_fs::discover_workspace_root().map_err(|e| syn::Error::new(span, e.to_string()))
        }
        Some(RootSource::CargoManifest) => Ok(manifest_resolver.root().clone()),
        Some(RootSource::Literal(path)) => {
            let raw = std::path::Path::new(path);
            let joined;
            let abs = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                joined = manifest_resolver.root().as_path().join(raw);
                joined
            };
            GuardedPath::new_root(&abs).map_err(|e| syn::Error::new(span, e.to_string()))
        }
    }
}

/// Normalize a relative literal path for the root discriminator:
/// `.` components drop, `..` components keep, separators become `/`.
/// The empty result reads as `.` (the manifest directory itself).
#[allow(clippy::disallowed_types)]
fn normalize_rel_key(path: &std::path::Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => parts.push("..".to_string()),
            std::path::Component::Normal(os) => parts.push(os.to_string_lossy().into_owned()),
            std::path::Component::RootDir => parts.push("/".to_string()),
            std::path::Component::Prefix(prefix) => {
                parts.push(prefix.as_os_str().to_string_lossy().into_owned())
            }
        }
    }
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

/// Canonicalize `path` through its deepest existing ancestor
/// (the suffix appends lexically, resolving `.`/`..`): a fully
/// spelled path through symlinked components (`/tmp` on macOS)
/// reduces to the same form as the canonical manifest root, while
/// a not-yet-existing literal still canonicalizes its existing
/// prefix instead of falling back to the raw spelling.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn canonicalize_deepest(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut ancestor = path.to_path_buf();
    while !ancestor.exists() {
        match ancestor.parent() {
            Some(parent) if parent != ancestor => ancestor = parent.to_path_buf(),
            _ => break,
        }
    }
    let base = std::fs::canonicalize(&ancestor).unwrap_or_else(|_| ancestor.clone());
    let Ok(suffix) = path.strip_prefix(&ancestor) else {
        return base;
    };
    let mut out = base;
    for component in suffix.components() {
        match component {
            Component::Normal(seg) => out.push(seg),
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                out.pop();
            }
        }
    }
    out
}

/// Location-independent discriminator for the execution root, hashed
/// into the fingerprint: discovery and the manifest helper spell
/// themselves out, relative literals keep their normalized
/// manifest-relative form, absolute literals under the manifest
/// reduce to that same relative form (so a copied tree still
/// validates), and absolute literals elsewhere contribute their
/// canonical path (the invocation is already machine-pinned there).
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn root_discriminator(input: &DslMacroInput, manifest_resolver: &PathResolver) -> String {
    match &input.root {
        // Unrooted invocations contribute nothing, preserving legacy
        // digests and parity with `oxdock_build::asset_input_fingerprint`.
        None => String::new(),
        Some(RootSource::CargoManifest) => "cargo_manifest".to_string(),
        Some(RootSource::Literal(literal)) => {
            let raw = std::path::Path::new(literal);
            if !raw.is_absolute() {
                format!("root-rel:{}", normalize_rel_key(raw))
            } else {
                // Compare canonical forms on both sides: the raw
                // literal may spell the manifest tree through a
                // symlinked prefix the resolver root does not.
                let canonical = canonicalize_deepest(raw);
                let canonical_root = canonicalize_deepest(manifest_resolver.root().as_path());
                if let Ok(rel) = canonical.strip_prefix(&canonical_root) {
                    format!("root-rel:{}", normalize_rel_key(rel))
                } else if let Ok(rel) = raw.strip_prefix(manifest_resolver.root().as_path()) {
                    format!("root-rel:{}", normalize_rel_key(rel))
                } else {
                    format!("root-abs:{}", canonical.display())
                }
            }
        }
    }
}

/// Content fingerprint for a staging location: parse plus environment
/// collection live here so the read-only fallback can recompute for a
/// relocated out_dir without duplicating the sequence. The key is the
/// user-relative out_dir name, never an absolute display path: absolute
/// paths would pin validation to one machine and break consumers
/// building from vendored staging. Script inputs hash through a
/// resolver rooted at the execution root, matching the directory
/// `WORKSPACE LOCAL` execution resolves them against, and the root
/// discriminator distinguishes switching `root:`.
fn compute_fingerprint(
    workspace_root: &GuardedPath,
    root_key: &str,
    script_src: &str,
    script_span: proc_macro2::Span,
    out_dir_key: &str,
) -> syn::Result<String> {
    let steps = oxdock_core::parse_script(script_src)
        .map_err(|e| syn::Error::new(script_span, format!("parse error: {e}")))?;
    let envs = BuiltinEnv::collect(workspace_root).into_envs();
    let rooted_resolver = PathResolver::new_guarded(workspace_root.clone(), workspace_root.clone())
        .map_err(|e| syn::Error::new(script_span, e.to_string()))?;
    catch_engine_panics(script_span, || {
        asset_input_fingerprint_rooted(
            &rooted_resolver,
            script_src,
            &steps,
            out_dir_key,
            &envs,
            root_key,
        )
        .map_err(|e| syn::Error::new(script_span, format!("fingerprint failed: {e:#}")))
    })
}

fn prepare_inline_plan(input: &DslMacroInput) -> syn::Result<InlinePlan> {
    let (script_src, script_span) =
        script_source_text(&input.script, proc_macro2::Span::call_site())?;
    let manifest_resolver = PathResolver::from_manifest_env()
        .map_err(|e| syn::Error::new(script_span, e.to_string()))?;
    let out_dir = join_guard(
        manifest_resolver.root(),
        &input.out_dir.value(),
        input.out_dir.span(),
    )?;

    let workspace_root = resolve_workspace_root(input, &manifest_resolver, script_span)?;
    let root_key = root_discriminator(input, &manifest_resolver);
    let fingerprint = compute_fingerprint(
        &workspace_root,
        &root_key,
        &script_src,
        script_span,
        &input.out_dir.value(),
    )?;

    Ok(InlinePlan {
        script_src,
        script_span,
        manifest_resolver,
        out_dir,
        workspace_root,
        fingerprint,
    })
}

/// Force lever wins over cache validity: `OXDOCK_EMBED_FORCE_REBUILD`
/// short-circuits the `.oxdock_hash` comparison entirely.
fn should_rebuild(force: bool, cache_valid: bool) -> bool {
    force || !cache_valid
}

fn cached_out_dir_valid(plan: &InlinePlan) -> bool {
    if plan.out_dir.as_path().exists() && !plan.out_dir.as_path().is_dir() {
        return false;
    }
    let hash_path = match plan.out_dir.join(HASH_FILE) {
        Ok(path) => path,
        Err(_) => return false,
    };
    plan.manifest_resolver
        .read_to_string(&hash_path)
        .map(|contents| {
            parse_hash_file(&contents) == Some(plan.fingerprint.as_str())
                && staged_assets_present(&plan.manifest_resolver, &plan.out_dir, &contents)
        })
        .unwrap_or(false)
}

/// Split a hash file into its digest: first non-empty line, trimmed.
/// Every line after it must be empty or a `#` comment; anything else
/// fails closed.
fn parse_hash_file(contents: &str) -> Option<&str> {
    let mut lines = contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let digest = lines.next()?;
    if lines.any(|line| !line.starts_with('#')) {
        return None;
    }
    Some(digest)
}

/// Asset paths pinned by `# asset: <rel>` lines. Unknown `#` comments
/// are inert provenance; only `asset:` lines constrain validation.
fn hash_file_assets(contents: &str) -> Vec<String> {
    contents
        .lines()
        .map(str::trim)
        .filter_map(|line| line.strip_prefix("# asset:"))
        .map(|rest| rest.trim().to_string())
        .filter(|rel| !rel.is_empty())
        .collect()
}

/// True when every pinned asset exists under `out_dir`. A wiped
/// staging dir with a surviving hash fails here, forcing a rebuild
/// on writable trees or a loud preflight error on read-only ones,
/// instead of silently embedding nothing.
fn staged_assets_present(resolver: &PathResolver, out_dir: &GuardedPath, contents: &str) -> bool {
    hash_file_assets(contents).iter().all(|rel| {
        out_dir
            .join(rel)
            .map(|path| resolver.entry_kind(&path).is_ok())
            .unwrap_or(false)
    })
}

fn record_cache_hash(plan: &InlinePlan, writer: &str) -> syn::Result<()> {
    let hash_path = plan
        .out_dir
        .join(HASH_FILE)
        .map_err(|e| syn::Error::new(plan.script_span, e.to_string()))?;
    // Pin the staged asset names alongside the digest: validation
    // re-checks their existence, so later deletion fails the cache
    // instead of embedding an empty module. A gather failure degrades
    // to digest-only rather than blocking the record.
    let mut contents = format!("{}\n# written by {}\n", plan.fingerprint, writer);
    if let Ok(assets) = gather_assets(&plan.manifest_resolver, &plan.out_dir) {
        let mut rels: Vec<&str> = assets
            .iter()
            .map(|asset| asset.rel_path.as_str())
            .filter(|rel| *rel != HASH_FILE && !is_internal_artifact(rel))
            .collect();
        rels.sort_unstable();
        for rel in rels {
            contents.push_str(&format!("# asset: {rel}\n"));
        }
    }
    plan.manifest_resolver
        .write_file(&hash_path, contents.as_bytes())
        .map_err(|e| {
            syn::Error::new(
                plan.script_span,
                format!("failed to record cache hash {}: {e}", hash_path.display()),
            )
        })
}

fn expand_prepare_internal(input: &DslMacroInput) -> syn::Result<()> {
    if execution_is_skipped() {
        return Ok(());
    }
    let plan = catch_engine_panics(proc_macro2::Span::call_site(), || {
        prepare_inline_plan(input)
    })?;

    if should_rebuild(embed_force_rebuild(), cached_out_dir_valid(&plan)) {
        // The lock lives in host temp storage and touches nothing in
        // `<out_dir>`, so it is taken FIRST: preflight's probe file
        // then runs inside the locked transaction instead of racing
        // a concurrent expansion's gather. The cache is rechecked
        // under the lock before building.
        let lock = lock_materialize_target(&plan.manifest_resolver, &plan.out_dir)
            .map_err(|e| syn::Error::new(input.out_dir.span(), e.to_string()))?;
        if should_rebuild(embed_force_rebuild(), cached_out_dir_valid(&plan)) {
            preflight_out_dir_for_build(&plan.out_dir, input.out_dir.span())?;
            catch_engine_panics(plan.script_span, || {
                build_assets(
                    &plan.script_src,
                    plan.script_span,
                    &plan.out_dir,
                    &plan.workspace_root,
                    Some(&lock),
                )
            })?;
            record_cache_hash(&plan, &format!("oxdock_prepare! {}", input.name))?;
        }
    }
    Ok(())
}

fn expand_embed_internal(input: &DslMacroInput) -> syn::Result<proc_macro2::TokenStream> {
    let name = &input.name;

    if execution_is_skipped() {
        return Ok(embed_error_stub(name));
    }
    let plan = catch_engine_panics(proc_macro2::Span::call_site(), || {
        prepare_inline_plan(input)
    })?;

    // Hold the target lock across any rebuild, hash record, and the
    // final gather so concurrent expansions of this out_dir cannot
    // mutate the tree mid-transaction. The lock lives in host temp
    // storage and touches nothing in `<out_dir>`, so a stale cache
    // takes it strictly FIRST (before any preflight probe inside
    // `<out_dir>`, which would otherwise race a concurrent gather);
    // a valid cache takes it best-effort so read-only vendored
    // trees still gather.
    let needs_rebuild = should_rebuild(embed_force_rebuild(), cached_out_dir_valid(&plan));
    let mut lock: Option<MaterializeLock> = if needs_rebuild {
        Some(
            lock_materialize_target(&plan.manifest_resolver, &plan.out_dir)
                .map_err(|e| syn::Error::new(input.out_dir.span(), e.to_string()))?,
        )
    } else {
        try_lock_materialize_target(&plan.manifest_resolver, &plan.out_dir)
            .map_err(|e| syn::Error::new(input.out_dir.span(), e.to_string()))?
    };

    // Rebuild when the cache is stale (rechecked under the lock: a
    // concurrent expansion may have rebuilt while this one waited),
    // then gather. A valid-but-vacuous cache (a pre-asset-list hash
    // with wiped staging) gathers nothing: retry the build once
    // before failing closed. Preflight runs only inside
    // `rebuild_embed`, always under the lock held here.
    let mut rebuilt = false;
    if should_rebuild(embed_force_rebuild(), cached_out_dir_valid(&plan)) {
        if lock.is_none() {
            lock = Some(
                lock_materialize_target(&plan.manifest_resolver, &plan.out_dir)
                    .map_err(|e| syn::Error::new(input.out_dir.span(), e.to_string()))?,
            );
        }
        rebuild_embed(&plan, name, input.out_dir.span(), lock.as_ref())?;
        rebuilt = true;
    }

    let mut assets = gather_assets(&plan.manifest_resolver, &plan.out_dir)
        .map_err(|e| syn::Error::new(plan.script_span, e.to_string()))?;
    assets.retain(|asset| !is_internal_artifact(&asset.rel_path));
    if assets.is_empty() && !rebuilt {
        // Vacuous-cache retry under a transaction lock, even when the
        // best-effort cache-hit lock could not be taken.
        if lock.is_none() {
            lock = Some(
                lock_materialize_target(&plan.manifest_resolver, &plan.out_dir)
                    .map_err(|e| syn::Error::new(input.out_dir.span(), e.to_string()))?,
            );
        }
        rebuild_embed(&plan, name, input.out_dir.span(), lock.as_ref())?;
        assets = gather_assets(&plan.manifest_resolver, &plan.out_dir)
            .map_err(|e| syn::Error::new(plan.script_span, e.to_string()))?;
        assets.retain(|asset| !is_internal_artifact(&asset.rel_path));
    }
    // An embed with no assets is always a bug (`get()` could never
    // succeed): fail here with the staging location instead of
    // emitting an empty module that panics at runtime.
    if assets.is_empty() {
        return Err(syn::Error::new(
            plan.script_span,
            format!(
                "oxdock_embed! {} staged no assets in {}; refusing to emit an empty module",
                name,
                plan.out_dir.display()
            ),
        ));
    }
    emit_embed_module(name, &assets)
}

/// Preflight, build, and record one embed staging. Shared by the
/// stale-cache and vacuous-cache paths above so both behave alike.
fn rebuild_embed(
    plan: &InlinePlan,
    name: &syn::Ident,
    out_dir_span: proc_macro2::Span,
    lock: Option<&MaterializeLock>,
) -> syn::Result<()> {
    preflight_out_dir_for_build(&plan.out_dir, out_dir_span)?;
    catch_engine_panics(plan.script_span, || {
        build_assets(
            &plan.script_src,
            plan.script_span,
            &plan.out_dir,
            &plan.workspace_root,
            lock,
        )
    })?;
    record_cache_hash(plan, &format!("oxdock_embed! {name}"))
}

fn preflight_out_dir_for_build(
    out_dir: &GuardedPath,
    out_dir_span: proc_macro2::Span,
) -> syn::Result<()> {
    // Build a resolver rooted at the manifest; ensure out_dir is created
    let resolver = PathResolver::from_manifest_env()
        .map_err(|e| syn::Error::new(out_dir_span, e.to_string()))?;
    // Ensure out_dir exists
    if out_dir.as_path().exists() {
        if !out_dir.as_path().is_dir() {
            return Err(syn::Error::new(
                out_dir_span,
                format!(
                    "out_dir exists but is not a directory: {}",
                    out_dir.display()
                ),
            ));
        }
    } else {
        resolver.create_dir_all(out_dir).map_err(|e| {
            syn::Error::new(
                out_dir_span,
                format!(
                    "failed to create out_dir {} during pre-check: {e}",
                    out_dir.display()
                ),
            )
        })?;
    }

    // Probe writeability by writing and removing a small file through the resolver.
    let probe = out_dir
        .join(".oxdock_write_probe")
        .map_err(|e| syn::Error::new(out_dir_span, e.to_string()))?;
    match resolver.write_file(&probe, b"") {
        Ok(_) => {
            let _ = resolver.remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(syn::Error::new(
            out_dir_span,
            format!(
                "out_dir not writable: {} ({e}); published crates must vendor their staging dir",
                out_dir.display()
            ),
        )),
    }
}

fn build_assets(
    script: &str,
    span: proc_macro2::Span,
    out_dir: &GuardedPath,
    workspace_root: &GuardedPath,
    lock: Option<&MaterializeLock>,
) -> syn::Result<GuardedPath> {
    let debug_embed = embed_debug_enabled();

    // Parse first so LOCAL-only scripts never create a snapshot directory;
    // the snapshot materializes lazily on first snapshot-targeted use.
    let steps = oxdock_core::parse_script(script)
        .map_err(|e| syn::Error::new(span, format!("parse error: {e}")))?;

    let resolver =
        PathResolver::from_manifest_env().map_err(|e| syn::Error::new(span, e.to_string()))?;

    let output = catch_engine_panics(span, || {
        run_steps_with_lazy_snapshot(workspace_root, &steps, ExecIo::new()).map_err(|e| {
            // IMPORTANT: Use alternate formatting to include the full error chain and filesystem snapshot.
            syn::Error::new(span, format!("execution error: {e:#}"))
        })
    })?;
    let final_cwd = output.final_cwd;

    if debug_embed {
        eprintln!(
            "oxdock: build_assets script ok; final_cwd={}, out_dir={}",
            final_cwd.display(),
            out_dir.display()
        );
    }

    // Ensure destination exists in both branches below.
    ensure_out_dir(&resolver, out_dir, span)?;
    if !output.snapshot.is_materialized() {
        // LOCKED contract (issue #131): LOCAL-only scripts yield an EMPTY
        // output dir. `ensure()` is prohibited here. Clear directly instead
        // of syncing from any snapshot or the live workspace tree.
        clear_materialize_dir(&resolver, out_dir)
            .map_err(|e| syn::Error::new(span, format!("failed to clear out_dir: {e:#}")))?;
        return Ok(final_cwd);
    }

    #[allow(clippy::disallowed_types)]
    let final_cwd_external = UnguardedPath::external(final_cwd.as_path().to_path_buf());

    let meta = resolver
        .metadata_unguarded(&final_cwd_external)
        .map_err(|e| {
            syn::Error::new(
                span,
                format!(
                    "final workdir missing after build: {} ({e})",
                    final_cwd.display()
                ),
            )
        })?;
    if !meta.is_dir() {
        return Err(syn::Error::new(
            span,
            format!("final workdir is not a directory: {}", final_cwd.display()),
        ));
    }

    // Atomically stage-and-sync the new output over the live directory
    // (no destructive wipe window). Under the caller's transaction
    // lock when one is held, so materialize + hash + gather stay
    // atomic against concurrent expansions of this out_dir.
    let materialized = match lock {
        Some(_) => stage_materialize_locked(&resolver, &final_cwd_external, out_dir),
        None => stage_materialize(&resolver, &final_cwd_external, out_dir),
    };
    materialized
        .map_err(|e| syn::Error::new(span, format!("failed to materialize into out_dir: {e:#}")))?;

    Ok(final_cwd)
}

fn ensure_out_dir(
    resolver: &PathResolver,
    out_dir: &GuardedPath,
    span: proc_macro2::Span,
) -> syn::Result<()> {
    if out_dir.as_path().exists() {
        if !out_dir.as_path().is_dir() {
            return Err(syn::Error::new(
                span,
                format!(
                    "out_dir exists but is not a directory: {}",
                    out_dir.display()
                ),
            ));
        }
        return Ok(());
    }
    resolver.create_dir_all(out_dir).map_err(|e| {
        syn::Error::new(
            span,
            format!("failed to create out_dir {}: {e}", out_dir.display()),
        )
    })
}

// ---------------------------------------------------------------------------
// oxdock! : runtime AST construction macro with #var interpolation
// ---------------------------------------------------------------------------

use oxdock_parser::{Arg, ArgPart, AssertTarget, Expr, Step, StepKind, Value};

const INJECT_PREFIX: &str = "__OXDOCK_INJECT_";
const INJECT_SUFFIX: &str = "__";

fn placeholder_for(idx: usize) -> String {
    format!("{INJECT_PREFIX}{idx}{INJECT_SUFFIX}")
}

fn is_placeholder(s: &str) -> Option<usize> {
    s.strip_prefix(INJECT_PREFIX)
        .and_then(|rest| rest.strip_suffix(INJECT_SUFFIX))
        .and_then(|num| num.parse::<usize>().ok())
}

/// Runtime AST construction macro with `#var` interpolation.
///
/// Accepts the same DSL syntax as `oxdock_embed!`'s `script:` block,
/// but returns `Vec<oxdock_parser::Step>` instead of embedding files.
///
/// Use `#var` to inject Rust variables (must implement `Display`, used via `.to_string()`).
/// The `#` must ride gapless against the name: `#var` interpolates,
/// while a gapped `#` starts a DSL comment (`# comment`, whole line,
/// like string scripts). DSL variables (`$var` in LET/FOR) are distinct
/// and unaffected.
#[proc_macro]
pub fn oxdock(input: TokenStream) -> TokenStream {
    match expand_oxdock(input.into()) {
        Ok(ts) => ts.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

fn expand_oxdock(input: proc_macro2::TokenStream) -> syn::Result<proc_macro2::TokenStream> {
    let ts = input;
    let interp = collect_hash_idents(ts.clone())?;

    // Opaque host modules (membership unknown at compile time) declared up
    // front: `modules: [DOCS]` lets the script `IMPORT [DOCS]` and call
    // `DOCS::F(...)` or unambiguous bare names, checked at runtime.
    let (opaque_modules, script_ts) = oxdock_parser::split_modules_prefix(&ts)
        .map_err(|e| syn::Error::new(proc_macro2::Span::call_site(), format!("{e:#}")))?;

    // Preprocess: remove `#` tokens and replace ident tokens with placeholders
    // so script_from_braced_tokens never sees the `#` sigil.
    let sanitized = sanitize_hash_tokens(script_ts, &interp)?;

    let dsl_text = oxdock_parser::script_from_braced_tokens(&sanitized);

    let dsl_text = dsl_text.trim();
    if dsl_text.is_empty() {
        let ts_out = quote! { Vec::<oxdock_parser::Step>::new() };
        return Ok(ts_out);
    }

    let mut table = oxdock_core::std_module_table();
    for module in opaque_modules {
        table.modules.insert(module, None);
    }
    // Docs ride on the steps themselves (stamped from `#` blocks), so
    // the macro product carries function documentation without a
    // signature change; exports stay out (the macro returns steps).
    let steps = oxdock_core::parse_script_with_modules_and_exports(dsl_text, table)
        .map(|parsed| parsed.steps)
        .map_err(|e| {
            let msg = format!("parse error: {e}\ndsl:\n{dsl_text}");
            syn::Error::new(proc_macro2::Span::call_site(), msg)
        })?;

    let step_tokens: Vec<_> = steps.iter().map(|step| emit_step(step, &interp)).collect();

    let ts_out = quote! {
        {
            use oxdock_parser::{Arg, ArgPart, AssertTarget, Expr, Step, StepKind, Value,
                IoBinding, IoStream, WorkspaceTarget, GuardExpr, Guard, Ns};
            vec![#(#step_tokens),*]
        }
    };
    Ok(ts_out)
}

/// Run the DSL to completion under an explicit guarded root, capturing
/// stdout and stderr separately. Returns `DiagnosticResult<ExecOutput>`
/// (re-exported by the `oxdock` facade); nonzero inner exits ride in
/// `exit_code`. Script args are empty unless supplied explicitly with
/// `args: <Vec<String> expr>,` before the DSL block; the host process
/// argv is never staged implicitly. The expansion is
/// self-contained: it calls `::oxdock::run_steps_captured` and
/// evaluates the steps block under an inner
/// `use ::oxdock::oxdock_parser;`, so no caller import of
/// `oxdock_parser` (or `oxdock_core`) is ever required.
#[proc_macro]
pub fn oxdock_exec(input: TokenStream) -> TokenStream {
    match expand_exec_like(input.into(), false) {
        Ok(ts) => ts.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Spawn the DSL on a background thread under an explicit guarded
/// root. Returns `DiagnosticResult<SpawnedExec>`; see
/// `oxdock_exec!` for the `args:` override.
#[proc_macro]
pub fn oxdock_spawn(input: TokenStream) -> TokenStream {
    match expand_exec_like(input.into(), true) {
        Ok(ts) => ts.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

struct ExecMacroInput {
    root: syn::Expr,
    args: Option<syn::Expr>,
    script: proc_macro2::TokenStream,
}

impl syn::parse::Parse for ExecMacroInput {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        let root: syn::Expr = input.parse()?;
        input.parse::<syn::Token![,]>()?;
        let mut args = None;
        if input.peek(syn::Ident) {
            let fork = input.fork();
            let label: syn::Ident = fork.parse()?;
            if label == "args" && fork.peek(syn::Token![:]) {
                input.parse::<syn::Ident>()?;
                input.parse::<syn::Token![:]>()?;
                args = Some(input.parse()?);
                input.parse::<syn::Token![,]>()?;
            }
        }
        let content;
        syn::braced!(content in input);
        let script: proc_macro2::TokenStream = content.parse()?;
        if !input.is_empty() {
            return Err(syn::Error::new(
                input.span(),
                "trailing tokens after DSL block",
            ));
        }
        Ok(Self { root, args, script })
    }
}

fn expand_exec_like(
    input: proc_macro2::TokenStream,
    spawn: bool,
) -> syn::Result<proc_macro2::TokenStream> {
    let parsed: ExecMacroInput = syn::parse2(input)?;
    let steps_ts = expand_oxdock(parsed.script)?;
    let root = &parsed.root;
    let args_ts = match &parsed.args {
        Some(args) => quote! { Some(#args) },
        None => quote! { None },
    };
    // Hygienic mixed-site bindings, evaluated in caller order: root
    // and args first (they may reference caller locals such as a
    // variable named `steps`), then the steps block inside its own
    // inner scope, whose `#var` interpolations keep their call-site
    // spans. The inner `use ::oxdock::oxdock_parser;` resolves the
    // `oxdock!` emission's bare `oxdock_parser::` paths without any
    // caller import, and the runner resolves absolutely through the
    // facade: no local `mod oxdock` can shadow either path, and no
    // bare `oxdock_core::` path is emitted.
    let root_ident = syn::Ident::new("__oxdock_root", proc_macro2::Span::mixed_site());
    let args_ident = syn::Ident::new("__oxdock_args", proc_macro2::Span::mixed_site());
    let steps_ident = syn::Ident::new("__oxdock_steps", proc_macro2::Span::mixed_site());
    if spawn {
        Ok(quote! {
            {
                let #root_ident = #root;
                let #args_ident = #args_ts;
                let #steps_ident = {
                    use ::oxdock::oxdock_parser;
                    #steps_ts
                };
                ::oxdock::spawn_steps_captured(#root_ident, #steps_ident, #args_ident)
            }
        })
    } else {
        Ok(quote! {
            {
                let #root_ident = #root;
                let #args_ident = #args_ts;
                let #steps_ident = {
                    use ::oxdock::oxdock_parser;
                    #steps_ts
                };
                ::oxdock::run_steps_captured(#root_ident, &#steps_ident, #args_ident)
            }
        })
    }
}

/// Walk the token stream and collect all `#ident` pairs, recursing into groups.
fn collect_hash_idents(
    ts: proc_macro2::TokenStream,
) -> syn::Result<Vec<(proc_macro2::Ident, usize)>> {
    let tokens: Vec<TokenTree> = ts.into_iter().collect();
    let mut interp: Vec<(proc_macro2::Ident, usize)> = Vec::new();
    let mut idx = 0;
    collect_hash_idents_inner(&tokens, &mut interp, &mut idx);
    Ok(interp)
}

/// True when `ident` rides gapless right after the `#` punct: the
/// interpolation shape (`#var`). A gapped `#` (`# comment`) is a DSL
/// comment, never interpolation, mirroring the string grammar where
/// `#` comments occupy whole lines. Degenerate spans (synthetic
/// `call_site`/`quote!` streams, zero-width everywhere) carry no
/// adjacency signal and keep the greedy reading, preserving old
/// behavior there.
fn hash_glued(punct: &proc_macro2::Punct, ident: &proc_macro2::Ident) -> bool {
    let span = punct.span();
    if span.start() == span.end() {
        return true;
    }
    let end = span.end();
    let start = ident.span().start();
    end.line == start.line && end.column == start.column
}

fn collect_hash_idents_inner(
    tokens: &[TokenTree],
    interp: &mut Vec<(proc_macro2::Ident, usize)>,
    idx: &mut usize,
) {
    let mut i = 0;
    while i < tokens.len() {
        #[allow(clippy::collapsible_if)]
        if let TokenTree::Punct(p) = &tokens[i] {
            if p.as_char() == '#'
                && i + 1 < tokens.len()
                && let TokenTree::Ident(ident) = &tokens[i + 1]
                && hash_glued(p, ident)
            {
                if !interp.iter().any(|(id, _)| id == ident) {
                    interp.push((ident.clone(), *idx));
                    *idx += 1;
                }
                i += 2;
                continue;
            }
        }
        if let TokenTree::Group(g) = &tokens[i] {
            let inner: Vec<TokenTree> = g.stream().into_iter().collect();
            collect_hash_idents_inner(&inner, interp, idx);
        }
        i += 1;
    }
}

/// Remove `#` tokens and replace following ident tokens with placeholder idents,
/// recursing into groups so nested #var references are handled. Runs on
/// the original stream before any placeholder exists, so a user literal
/// shaped like one (`__OXDOCK_INJECT_{n}__` as an ident or string
/// value) is rejected here instead of silently substituting (or
/// panicking on) an unrelated `#var` at emission.
fn sanitize_hash_tokens(
    ts: proc_macro2::TokenStream,
    interp: &[(proc_macro2::Ident, usize)],
) -> syn::Result<proc_macro2::TokenStream> {
    let tokens: Vec<TokenTree> = ts.into_iter().collect();
    sanitize_hash_tokens_inner(&tokens, interp)
}

fn reserved_placeholder_err(span: proc_macro2::Span) -> syn::Error {
    syn::Error::new(
        span,
        "literal shaped like the reserved interpolation placeholder `__OXDOCK_INJECT_{n}__`: rename it",
    )
}

fn sanitize_hash_tokens_inner(
    tokens: &[TokenTree],
    interp: &[(proc_macro2::Ident, usize)],
) -> syn::Result<proc_macro2::TokenStream> {
    let mut output = proc_macro2::TokenStream::new();
    let mut i = 0;
    while i < tokens.len() {
        #[allow(clippy::collapsible_if)]
        if let TokenTree::Punct(p) = &tokens[i] {
            if p.as_char() == '#'
                && i + 1 < tokens.len()
                && let TokenTree::Ident(ident) = &tokens[i + 1]
                && hash_glued(p, ident)
                && let Some((_, idx)) = interp.iter().find(|(id, _)| id == ident)
            {
                let ph = placeholder_for(*idx);
                output.extend(std::iter::once(TokenTree::Ident(proc_macro2::Ident::new(
                    &ph,
                    ident.span(),
                ))));
                i += 2;
                continue;
            }
        }
        if let TokenTree::Group(g) = &tokens[i] {
            let inner =
                sanitize_hash_tokens_inner(&g.stream().into_iter().collect::<Vec<_>>(), interp)?;
            let mut new_group = proc_macro2::Group::new(g.delimiter(), inner);
            new_group.set_span(g.span());
            output.extend(std::iter::once(TokenTree::Group(new_group)));
            i += 1;
            continue;
        }
        match &tokens[i] {
            TokenTree::Ident(ident) if is_placeholder(&ident.to_string()).is_some() => {
                return Err(reserved_placeholder_err(ident.span()));
            }
            TokenTree::Literal(lit) => {
                let spelled = lit.to_string();
                if spelled.starts_with('"')
                    && let Ok(s) = syn::parse_str::<syn::LitStr>(&spelled)
                    && is_placeholder(&s.value()).is_some()
                {
                    return Err(reserved_placeholder_err(lit.span()));
                }
                output.extend(std::iter::once(tokens[i].clone()));
            }
            _ => output.extend(std::iter::once(tokens[i].clone())),
        }
        i += 1;
    }
    Ok(output)
}

// ---------------------------------------------------------------------------
// AST emission helpers
// ---------------------------------------------------------------------------

fn emit_arg(arg: &Arg, interp: &[(proc_macro2::Ident, usize)]) -> proc_macro2::TokenStream {
    match arg {
        Arg::String(s, quoted) => {
            if let Some(idx) = is_placeholder(s) {
                let ident = &interp.iter().find(|(_, i)| *i == idx).unwrap().0;
                quote! { Arg::String(#ident.to_string(), false) }
            } else {
                quote! { Arg::String(#s.to_string(), #quoted) }
            }
        }
        Arg::Expr(e) => {
            let tok = emit_expr(e, interp);
            quote! { Arg::Expr(#tok) }
        }
        Arg::Parts(parts) => {
            let toks: Vec<_> = parts.iter().map(|p| emit_arg_part(p, interp)).collect();
            quote! { Arg::Parts(vec![#(#toks),*]) }
        }
    }
}

fn emit_arg_part(
    part: &ArgPart,
    interp: &[(proc_macro2::Ident, usize)],
) -> proc_macro2::TokenStream {
    match part {
        ArgPart::Text(s, quoted) => {
            if let Some(idx) = is_placeholder(s) {
                let ident = &interp.iter().find(|(_, i)| *i == idx).unwrap().0;
                quote! { ArgPart::Text(#ident.to_string(), #quoted) }
            } else {
                quote! { ArgPart::Text(#s.to_string(), #quoted) }
            }
        }
        ArgPart::Expr(e) => {
            let tok = emit_expr(e, interp);
            quote! { ArgPart::Expr(#tok) }
        }
    }
}

fn emit_expr(expr: &Expr, interp: &[(proc_macro2::Ident, usize)]) -> proc_macro2::TokenStream {
    match expr {
        Expr::Literal(v) => emit_value(v, interp),
        Expr::Var { name: s } => {
            if let Some(idx) = is_placeholder(s) {
                let ident = &interp.iter().find(|(_, i)| *i == idx).unwrap().0;
                quote! { Expr::Var { name: #ident.to_string() } }
            } else {
                quote! { Expr::Var { name: #s.to_string() } }
            }
        }
        Expr::ConstRef { alias, name, keys } => {
            quote! { Expr::ConstRef { alias: #alias.to_string(), name: #name.to_string(), keys: vec![#(#keys.to_string()),*] } }
        }
        Expr::Env(k) => {
            quote! { Expr::Env(#k.to_string()) }
        }
        Expr::KeyPath { base, keys } => {
            let base_stream = if let Some(idx) = is_placeholder(base) {
                let ident = &interp.iter().find(|(_, i)| *i == idx).unwrap().0;
                quote! { #ident.to_string() }
            } else {
                quote! { #base.to_string() }
            };
            let key_strs: Vec<_> = keys
                .iter()
                .map(|k| {
                    if let Some(idx) = is_placeholder(k) {
                        let ident = &interp.iter().find(|(_, i)| *i == idx).unwrap().0;
                        quote! { #ident.to_string() }
                    } else {
                        quote! { #k.to_string() }
                    }
                })
                .collect();
            quote! { Expr::KeyPath { base: #base_stream, keys: vec![#(#key_strs),*] } }
        }
        Expr::List(items) => {
            let item_tokens: Vec<_> = items.iter().map(|e| emit_expr(e, interp)).collect();
            quote! { Expr::List(vec![#(#item_tokens),*]) }
        }
        Expr::Map(entries) => {
            let entry_tokens: Vec<_> = entries
                .iter()
                .map(|(k, v)| {
                    let val = emit_expr(v, interp);
                    quote! { (#k.to_string(), #val) }
                })
                .collect();
            quote! { Expr::Map(vec![#(#entry_tokens),*]) }
        }
        Expr::Block(steps) => {
            let step_tokens: Vec<_> = steps.iter().map(|s| emit_step(s, interp)).collect();
            quote! { Expr::Block(vec![#(#step_tokens),*]) }
        }
        Expr::Call { name, args } => {
            let arg_tokens: Vec<_> = args.iter().map(|e| emit_expr(e, interp)).collect();
            quote! { Expr::Call { name: #name.to_string(), args: vec![#(#arg_tokens),*] } }
        }
        Expr::Inspect { name: var } => {
            quote! { Expr::Inspect { name: #var.to_string() } }
        }
        Expr::Compare { op, left, right } => {
            let op_token = match op {
                oxdock_parser::ast::CompareOp::Eq => quote! { oxdock_parser::ast::CompareOp::Eq },
                oxdock_parser::ast::CompareOp::Ne => quote! { oxdock_parser::ast::CompareOp::Ne },
                oxdock_parser::ast::CompareOp::Lt => quote! { oxdock_parser::ast::CompareOp::Lt },
                oxdock_parser::ast::CompareOp::Le => quote! { oxdock_parser::ast::CompareOp::Le },
                oxdock_parser::ast::CompareOp::Gt => quote! { oxdock_parser::ast::CompareOp::Gt },
                oxdock_parser::ast::CompareOp::Ge => quote! { oxdock_parser::ast::CompareOp::Ge },
            };
            let left_tokens = emit_expr(left, interp);
            let right_tokens = emit_expr(right, interp);
            quote! {
                oxdock_parser::ast::Expr::Compare {
                    op: #op_token,
                    left: Box::new(#left_tokens),
                    right: Box::new(#right_tokens),
                }
            }
        }
        Expr::Arithmetic { op, left, right } => {
            let op_token = match op {
                oxdock_parser::ast::ArithOp::Add => quote! { oxdock_parser::ast::ArithOp::Add },
                oxdock_parser::ast::ArithOp::Sub => quote! { oxdock_parser::ast::ArithOp::Sub },
                oxdock_parser::ast::ArithOp::Mul => quote! { oxdock_parser::ast::ArithOp::Mul },
                oxdock_parser::ast::ArithOp::Div => quote! { oxdock_parser::ast::ArithOp::Div },
                oxdock_parser::ast::ArithOp::Mod => quote! { oxdock_parser::ast::ArithOp::Mod },
            };
            let left_tokens = emit_expr(left, interp);
            let right_tokens = emit_expr(right, interp);
            quote! {
                oxdock_parser::ast::Expr::Arithmetic {
                    op: #op_token,
                    left: Box::new(#left_tokens),
                    right: Box::new(#right_tokens),
                }
            }
        }
        Expr::CompiledMath(ops) => {
            let op_tokens: Vec<_> = ops.iter().map(emit_math_op).collect();
            quote! { oxdock_parser::ast::Expr::CompiledMath(vec![#(#op_tokens),*]) }
        }
        Expr::FreshPipe => {
            quote! { oxdock_parser::ast::Expr::FreshPipe }
        }
        Expr::UnsignedIntBoundary(_) => {
            panic!("internal error: UnsignedIntBoundary must not survive lowering")
        }
        Expr::Logical { op, left, right } => {
            let op_token = match op {
                oxdock_parser::ast::LogicalOp::And => quote! { oxdock_parser::ast::LogicalOp::And },
                oxdock_parser::ast::LogicalOp::Or => quote! { oxdock_parser::ast::LogicalOp::Or },
            };
            let left_tokens = emit_expr(left, interp);
            let right_tokens = emit_expr(right, interp);
            quote! {
                oxdock_parser::ast::Expr::Logical {
                    op: #op_token,
                    left: Box::new(#left_tokens),
                    right: Box::new(#right_tokens),
                }
            }
        }
        Expr::Not(inner) => {
            let inner_tokens = emit_expr(inner, interp);
            quote! { oxdock_parser::ast::Expr::Not(Box::new(#inner_tokens)) }
        }
    }
}

fn emit_math_op(op: &oxdock_parser::ast::MathOp) -> proc_macro2::TokenStream {
    use oxdock_parser::ast::MathOp as M;
    match op {
        M::PushConst(v) => {
            let raw = emit_raw_value(v, &[]);
            quote! { oxdock_parser::ast::MathOp::PushConst(#raw) }
        }
        M::Load { name } => {
            quote! { oxdock_parser::ast::MathOp::Load { name: #name.to_string() } }
        }
        M::LoadConstRef { alias, name, keys } => {
            quote! { oxdock_parser::ast::MathOp::LoadConstRef { alias: #alias.to_string(), name: #name.to_string(), keys: vec![#(#keys.to_string()),*] } }
        }
        M::LoadEnv(k) => quote! { oxdock_parser::ast::MathOp::LoadEnv(#k.to_string()) },
        M::LoadKeyPath { base, keys } => {
            quote! { oxdock_parser::ast::MathOp::LoadKeyPath { base: #base.to_string(), keys: vec![#(#keys.to_string()),*] } }
        }
        M::Call { name, arity } => {
            quote! { oxdock_parser::ast::MathOp::Call { name: #name.to_string(), arity: #arity } }
        }
        M::Inspect { name } => {
            quote! { oxdock_parser::ast::MathOp::Inspect { name: #name.to_string() } }
        }
        M::ExpectNumeric { ctx } => {
            let ctx_token = match ctx {
                oxdock_parser::NumericContext::Neg => quote! { oxdock_parser::NumericContext::Neg },
                oxdock_parser::NumericContext::Arith => {
                    quote! { oxdock_parser::NumericContext::Arith }
                }
                oxdock_parser::NumericContext::Ordering => {
                    quote! { oxdock_parser::NumericContext::Ordering }
                }
                oxdock_parser::NumericContext::Mod => {
                    quote! { oxdock_parser::NumericContext::Mod }
                }
            };
            quote! { oxdock_parser::ast::MathOp::ExpectNumeric { ctx: #ctx_token } }
        }
        M::ExpectNumericPair { ctx } => {
            let ctx_token = match ctx {
                oxdock_parser::NumericContext::Neg => quote! { oxdock_parser::NumericContext::Neg },
                oxdock_parser::NumericContext::Arith => {
                    quote! { oxdock_parser::NumericContext::Arith }
                }
                oxdock_parser::NumericContext::Ordering => {
                    quote! { oxdock_parser::NumericContext::Ordering }
                }
                oxdock_parser::NumericContext::Mod => {
                    quote! { oxdock_parser::NumericContext::Mod }
                }
            };
            quote! { oxdock_parser::ast::MathOp::ExpectNumericPair { ctx: #ctx_token } }
        }
        M::Neg => quote! { oxdock_parser::ast::MathOp::Neg },
        M::Add => quote! { oxdock_parser::ast::MathOp::Add },
        M::Sub => quote! { oxdock_parser::ast::MathOp::Sub },
        M::Mul => quote! { oxdock_parser::ast::MathOp::Mul },
        M::Div => quote! { oxdock_parser::ast::MathOp::Div },
        M::Mod => quote! { oxdock_parser::ast::MathOp::Mod },
        M::Lt => quote! { oxdock_parser::ast::MathOp::Lt },
        M::Le => quote! { oxdock_parser::ast::MathOp::Le },
        M::Gt => quote! { oxdock_parser::ast::MathOp::Gt },
        M::Ge => quote! { oxdock_parser::ast::MathOp::Ge },
        M::Eq => quote! { oxdock_parser::ast::MathOp::Eq },
        M::Ne => quote! { oxdock_parser::ast::MathOp::Ne },
    }
}

fn emit_value(v: &Value, interp: &[(proc_macro2::Ident, usize)]) -> proc_macro2::TokenStream {
    let raw = emit_raw_value(v, interp);
    quote! { Expr::Literal(#raw) }
}

fn emit_raw_value(v: &Value, interp: &[(proc_macro2::Ident, usize)]) -> proc_macro2::TokenStream {
    if let Some(s) = v.as_str() {
        if let Some(idx) = is_placeholder(s) {
            let ident = &interp.iter().find(|(_, i)| *i == idx).unwrap().0;
            return quote! { Value::string(#ident.to_string()) };
        }
        return quote! { Value::string(#s.to_string()) };
    }
    if let Some(items) = v.as_list() {
        let item_tokens: Vec<_> = items
            .iter()
            .map(|item| emit_raw_value(item, interp))
            .collect();
        return quote! { Value::list(vec![#(#item_tokens),*]) };
    }
    if let Some(map) = v.as_map() {
        let mut pairs: Vec<_> = map.iter().collect();
        pairs.sort_by_key(|(k, _)| k.to_owned());
        let kv_tokens: Vec<_> = pairs
            .iter()
            .map(|(k, v)| {
                let val_tokens = emit_raw_value(v, interp);
                quote! { (#k.to_string(), #val_tokens) }
            })
            .collect();
        return quote! { Value::map(vec![#(#kv_tokens),*].into_iter().collect()) };
    }
    if let Some(b) = v.as_bool() {
        return quote! { Value::bool(#b) };
    }
    if let Some(i) = v.as_i64() {
        return quote! { Value::int(#i) };
    }
    if let Some(f) = v.as_f64() {
        return quote! { Value::float(#f) };
    }
    // PIPE words hold runtime-owned backends: generated code mints a
    // fresh unbound handle (same shape as bare `LET $p: PIPE`).
    if v.as_pipe_handle().is_some() {
        return quote! { Value::pipe_fresh() };
    }
    if let Some(d) = v.as_duration() {
        let ms = d.as_millis() as u64;
        return quote! { Value::duration(std::time::Duration::from_millis(#ms)) };
    }
    if let Some(p) = v.as_path() {
        let s = p.to_string_lossy().to_string();
        return quote! { Value::path(std::path::PathBuf::from(#s)) };
    }
    if let Some(id) = v.as_handle() {
        return quote! { Value::handle(#id) };
    }
    // Opaque host payloads only exist at runtime (host functions return
    // them); parsed literals never produce them, so generated code has
    // no way to reconstruct one.
    quote! { compile_error!("custom values cannot appear as literals in macro scripts") }
}

fn emit_typekind(t: &str) -> proc_macro2::TokenStream {
    quote! { #t.to_string() }
}

fn emit_assert_target(
    target: &AssertTarget,
    interp: &[(proc_macro2::Ident, usize)],
) -> proc_macro2::TokenStream {
    match target {
        AssertTarget::Value(arg) => {
            let t = emit_arg(arg, interp);
            quote! { AssertTarget::Value(#t) }
        }
        AssertTarget::Stdout => quote! { AssertTarget::Stdout },
        AssertTarget::Stderr => quote! { AssertTarget::Stderr },
    }
}

fn emit_stepkind(
    kind: &StepKind,
    interp: &[(proc_macro2::Ident, usize)],
) -> proc_macro2::TokenStream {
    match kind {
        StepKind::Workdir(a) => {
            let t = emit_arg(a, interp);
            quote! { StepKind::Workdir(#t) }
        }
        StepKind::Run(a) => {
            let t = emit_arg(a, interp);
            quote! { StepKind::Run(#t) }
        }
        StepKind::Echo(a) => {
            let t = emit_arg(a, interp);
            quote! { StepKind::Echo(#t) }
        }
        StepKind::EchoStderr(a) => {
            let t = emit_arg(a, interp);
            quote! { StepKind::EchoStderr(#t) }
        }
        StepKind::AsyncBlock { body } => {
            let steps: Vec<_> = body.iter().map(|s| emit_step(s, interp)).collect();
            quote! { StepKind::AsyncBlock { body: vec![#(#steps),*] } }
        }
        StepKind::Mkdir(a) => {
            let t = emit_arg(a, interp);
            quote! { StepKind::Mkdir(#t) }
        }
        StepKind::Install { from, to } => {
            let f = emit_arg(from, interp);
            let t = emit_arg(to, interp);
            quote! { StepKind::Install { from: #f, to: #t } }
        }
        StepKind::SetExecutable { path } => {
            let t = emit_arg(path, interp);
            quote! { StepKind::SetExecutable { path: #t } }
        }
        StepKind::Archive { src, dst, raw } => {
            let s = emit_arg(src, interp);
            let d = emit_arg(dst, interp);
            quote! { StepKind::Archive { src: #s, dst: #d, raw: #raw } }
        }
        StepKind::Unarchive {
            src,
            dst,
            max_bytes,
        } => {
            let s = emit_arg(src, interp);
            let d = emit_arg(dst, interp);
            let m = match max_bytes {
                Some(v) => {
                    let t = emit_arg(v, interp);
                    quote! { Some(#t) }
                }
                None => quote! { None },
            };
            quote! { StepKind::Unarchive { src: #s, dst: #d, max_bytes: #m } }
        }
        StepKind::AssertEq {
            hash,
            actual,
            expected,
        } => {
            let a = emit_assert_target(actual, interp);
            let e = match expected {
                Some(v) => {
                    let t = emit_arg(v, interp);
                    quote! { Some(#t) }
                }
                None => quote! { None },
            };
            match hash {
                Some(h) => {
                    quote! { StepKind::AssertEq { hash: Some(#h.to_string()), actual: #a, expected: #e } }
                }
                None => {
                    quote! { StepKind::AssertEq { hash: None, actual: #a, expected: #e } }
                }
            }
        }
        StepKind::AssertNe {
            hash,
            actual,
            expected,
        } => {
            let a = emit_assert_target(actual, interp);
            let e = match expected {
                Some(v) => {
                    let t = emit_arg(v, interp);
                    quote! { Some(#t) }
                }
                None => quote! { None },
            };
            match hash {
                Some(h) => {
                    quote! { StepKind::AssertNe { hash: Some(#h.to_string()), actual: #a, expected: #e } }
                }
                None => {
                    quote! { StepKind::AssertNe { hash: None, actual: #a, expected: #e } }
                }
            }
        }
        StepKind::AssertContains { haystack, needle } => {
            let h = emit_assert_target(haystack, interp);
            let n = emit_arg(needle, interp);
            quote! { StepKind::AssertContains { haystack: #h, needle: #n } }
        }
        StepKind::Ls(opt) => match opt {
            Some(a) => {
                let t = emit_arg(a, interp);
                quote! { StepKind::Ls(Some(#t)) }
            }
            None => quote! { StepKind::Ls(None) },
        },
        StepKind::Read(opt) => match opt {
            Some(a) => {
                let t = emit_arg(a, interp);
                quote! { StepKind::Read(Some(#t)) }
            }
            None => quote! { StepKind::Read(None) },
        },
        StepKind::Env { key, value } => {
            let v = emit_arg(value, interp);
            quote! { StepKind::Env { key: #key.to_string(), value: #v } }
        }
        StepKind::Workspace(t) => {
            let variant = match t {
                oxdock_parser::WorkspaceTarget::Snapshot => quote! { Snapshot },
                oxdock_parser::WorkspaceTarget::Local => quote! { Local },
                oxdock_parser::WorkspaceTarget::Cache { local } => {
                    quote! { Cache { local: #local } }
                }
                oxdock_parser::WorkspaceTarget::System => quote! { System },
            };
            quote! { StepKind::Workspace(oxdock_parser::WorkspaceTarget::#variant) }
        }
        StepKind::InheritEnv { keys } => {
            quote! { StepKind::InheritEnv { keys: vec![#(#keys.to_string()),*] } }
        }
        StepKind::Copy {
            from_workspace,
            from_host,
            to_host,
            from,
            to,
        } => {
            let f = emit_arg(from, interp);
            let t = emit_arg(to, interp);
            let w = match from_workspace {
                None => quote! { None },
                Some(oxdock_parser::WorkspaceTarget::Snapshot) => {
                    quote! { Some(oxdock_parser::WorkspaceTarget::Snapshot) }
                }
                Some(oxdock_parser::WorkspaceTarget::Local) => {
                    quote! { Some(oxdock_parser::WorkspaceTarget::Local) }
                }
                Some(oxdock_parser::WorkspaceTarget::Cache { .. }) => {
                    quote! { Some(oxdock_parser::WorkspaceTarget::Cache { local: false }) }
                }
                Some(oxdock_parser::WorkspaceTarget::System) => {
                    quote! { Some(oxdock_parser::WorkspaceTarget::System) }
                }
            };
            quote! { StepKind::Copy { from_workspace: #w, from_host: #from_host, to_host: #to_host, from: #f, to: #t } }
        }
        StepKind::Symlink {
            from_workspace,
            from,
            to,
        } => {
            let w = match from_workspace {
                None => quote! { None },
                Some(oxdock_parser::WorkspaceTarget::Snapshot) => {
                    quote! { Some(oxdock_parser::WorkspaceTarget::Snapshot) }
                }
                Some(oxdock_parser::WorkspaceTarget::Local) => {
                    quote! { Some(oxdock_parser::WorkspaceTarget::Local) }
                }
                Some(oxdock_parser::WorkspaceTarget::Cache { .. }) => {
                    quote! { Some(oxdock_parser::WorkspaceTarget::Cache { local: false }) }
                }
                Some(oxdock_parser::WorkspaceTarget::System) => {
                    quote! { Some(oxdock_parser::WorkspaceTarget::System) }
                }
            };
            let f = emit_arg(from, interp);
            let t = emit_arg(to, interp);
            quote! { StepKind::Symlink { from_workspace: #w, from: #f, to: #t } }
        }
        StepKind::Write { path, contents } => {
            let p = emit_arg(path, interp);
            match contents {
                Some(a) => {
                    let c = emit_arg(a, interp);
                    quote! { StepKind::Write { path: #p, contents: Some(#c) } }
                }
                None => quote! { StepKind::Write { path: #p, contents: None } },
            }
        }
        StepKind::Append { path, contents } => {
            let p = emit_arg(path, interp);
            match contents {
                Some(a) => {
                    let c = emit_arg(a, interp);
                    quote! { StepKind::Append { path: #p, contents: Some(#c) } }
                }
                None => quote! { StepKind::Append { path: #p, contents: None } },
            }
        }
        StepKind::AppendLine { path, contents } => {
            let p = emit_arg(path, interp);
            let c = emit_arg(contents, interp);
            quote! { StepKind::AppendLine { path: #p, contents: #c } }
        }
        StepKind::Remove { path, recursive } => {
            let p = emit_arg(path, interp);
            quote! { StepKind::Remove { path: #p, recursive: #recursive } }
        }
        StepKind::Expand { path, overrides } => match path {
            Some(a) => {
                let p = emit_arg(a, interp);
                let over: Vec<_> = overrides
                    .iter()
                    .map(|(k, v)| {
                        let vt = emit_arg(v, interp);
                        quote! { (#k.to_string(), #vt) }
                    })
                    .collect();
                quote! { StepKind::Expand { path: Some(#p), overrides: vec![#(#over),*] } }
            }
            None => {
                let over: Vec<_> = overrides
                    .iter()
                    .map(|(k, v)| {
                        let vt = emit_arg(v, interp);
                        quote! { (#k.to_string(), #vt) }
                    })
                    .collect();
                quote! { StepKind::Expand { path: None, overrides: vec![#(#over),*] } }
            }
        },
        StepKind::WithIo { bindings, cmd } => {
            let bindings_tokens = emit_io_bindings(bindings);
            let cmd_token = emit_stepkind(cmd, interp);
            quote! { StepKind::WithIo { bindings: #bindings_tokens, cmd: Box::new(#cmd_token) } }
        }
        StepKind::WithIoBlock { bindings } => {
            let bindings_tokens = emit_io_bindings(bindings);
            quote! { StepKind::WithIoBlock { bindings: #bindings_tokens } }
        }
        StepKind::CopyGit {
            rev,
            from,
            to,
            include_dirty,
        } => {
            let r = emit_arg(rev, interp);
            let f = emit_arg(from, interp);
            let t = emit_arg(to, interp);
            quote! { StepKind::CopyGit { rev: #r, from: #f, to: #t, include_dirty: #include_dirty } }
        }
        StepKind::Exit(code) => {
            let c = emit_arg(code, interp);
            quote! { StepKind::Exit(#c) }
        }
        StepKind::Fail {
            code,
            message,
            body,
        } => {
            let steps: Vec<_> = body.iter().map(|s| emit_step(s, interp)).collect();
            let code_tokens = match code {
                Some(c) => {
                    let t = emit_arg(c, interp);
                    quote! { Some(#t) }
                }
                None => quote! { None },
            };
            let msg_tokens = match message {
                Some(m) => {
                    let t = emit_arg(m, interp);
                    quote! { Some(#t) }
                }
                None => quote! { None },
            };
            quote! { StepKind::Fail { code: #code_tokens, message: #msg_tokens, body: vec![#(#steps),*] } }
        }
        StepKind::For {
            key_var,
            key_type,
            var,
            var_type,
            in_expr,
            body,
        } => {
            let in_tok = emit_expr(in_expr, interp);
            let body_tokens: Vec<_> = body.iter().map(|s| emit_step(s, interp)).collect();
            let key_var_tokens = match key_var {
                Some(k) => quote! { Some(#k.to_string()) },
                None => quote! { None },
            };
            let key_type_tokens = match key_type {
                Some(t) => {
                    let tt = emit_typekind(t);
                    quote! { Some(#tt) }
                }
                None => quote! { None },
            };
            let vt = emit_typekind(var_type);
            quote! { StepKind::For { key_var: #key_var_tokens, key_type: #key_type_tokens, var: #var.to_string(), var_type: #vt, in_expr: #in_tok, body: vec![#(#body_tokens),*] } }
        }
        StepKind::If {
            cond,
            then_body,
            else_ifs,
            else_body,
        } => {
            let cond_tokens = emit_expr(cond, interp);
            let then_tokens: Vec<_> = then_body.iter().map(|s| emit_step(s, interp)).collect();
            let else_if_tokens: Vec<_> = else_ifs
                .iter()
                .map(|(c, b)| {
                    let ec = emit_expr(c, interp);
                    let eb: Vec<_> = b.iter().map(|s| emit_step(s, interp)).collect();
                    quote! { (Box::new(#ec), vec![#(#eb),*]) }
                })
                .collect();
            let else_tokens = match else_body {
                Some(body) => {
                    let eb: Vec<_> = body.iter().map(|s| emit_step(s, interp)).collect();
                    quote! { Some(vec![#(#eb),*]) }
                }
                None => quote! { None },
            };
            quote! {
                oxdock_parser::ast::StepKind::If {
                    cond: Box::new(#cond_tokens),
                    then_body: vec![#(#then_tokens),*],
                    else_ifs: vec![#(#else_if_tokens),*],
                    else_body: #else_tokens,
                }
            }
        }
        StepKind::Switch {
            discriminant,
            cases,
            default_body,
        } => {
            let disc_tokens = match discriminant {
                Some(disc) => {
                    let d = emit_expr(disc, interp);
                    quote! { Some(Box::new(#d)) }
                }
                None => quote! { None },
            };
            let case_tokens: Vec<_> = cases
                .iter()
                .map(|(values, body)| {
                    let vs: Vec<_> = values.iter().map(|v| emit_expr(v, interp)).collect();
                    let bs: Vec<_> = body.iter().map(|s| emit_step(s, interp)).collect();
                    quote! { (vec![#(#vs),*], vec![#(#bs),*]) }
                })
                .collect();
            let default_tokens = match default_body {
                Some(body) => {
                    let bs: Vec<_> = body.iter().map(|s| emit_step(s, interp)).collect();
                    quote! { Some(vec![#(#bs),*]) }
                }
                None => quote! { None },
            };
            quote! {
                oxdock_parser::ast::StepKind::Switch {
                    discriminant: #disc_tokens,
                    cases: vec![#(#case_tokens),*],
                    default_body: #default_tokens,
                }
            }
        }
        StepKind::Bind {
            var,
            decl_type,
            is_const,
            rhs,
        } => {
            use oxdock_parser::BindRhs;
            let t = emit_typekind(decl_type);
            match rhs {
                BindRhs::Expr(expr) => {
                    let e = emit_expr(expr, interp);
                    quote! { StepKind::Bind { var: #var.to_string(), decl_type: #t, is_const: #is_const, rhs: oxdock_parser::BindRhs::Expr(#e) } }
                }
                BindRhs::Capture(cmd) => {
                    let c = emit_stepkind(cmd, interp);
                    quote! { StepKind::Bind { var: #var.to_string(), decl_type: #t, is_const: #is_const, rhs: oxdock_parser::BindRhs::Capture(Box::new(#c)) } }
                }
                BindRhs::Await { task_var } => {
                    quote! { StepKind::Bind { var: #var.to_string(), decl_type: #t, is_const: #is_const, rhs: oxdock_parser::BindRhs::Await { task_var: #task_var.to_string() } } }
                }
                BindRhs::Async(body) => {
                    let steps: Vec<_> = body.iter().map(|s| emit_step(s, interp)).collect();
                    quote! { StepKind::Bind { var: #var.to_string(), decl_type: #t, is_const: #is_const, rhs: oxdock_parser::BindRhs::Async(vec![#(#steps),*]) } }
                }
            }
        }
        StepKind::Set { var, expr } => {
            let e = emit_expr(expr, interp);
            quote! { StepKind::Set { var: #var.to_string(), expr: #e } }
        }
        StepKind::Await { var } => {
            quote! { StepKind::Await { var: #var.to_string() } }
        }
        StepKind::Cancel { var } => {
            quote! { StepKind::Cancel { var: #var.to_string() } }
        }
        StepKind::Timeout { duration, body } => {
            let steps: Vec<_> = body.iter().map(|s| emit_step(s, interp)).collect();
            let d = emit_arg(duration, interp);
            quote! { StepKind::Timeout { duration: #d, body: vec![#(#steps),*] } }
        }
        StepKind::Isolated { body } => {
            let steps: Vec<_> = body.iter().map(|s| emit_step(s, interp)).collect();
            quote! { StepKind::Isolated { body: vec![#(#steps),*] } }
        }
        StepKind::IsolatedInheritEnv { keys } => {
            quote! { StepKind::IsolatedInheritEnv { keys: vec![#(#keys.to_string()),*] } }
        }
        StepKind::RemoteBlock {
            target,
            vars,
            env,
            body,
        } => {
            let steps: Vec<_> = body.iter().map(|s| emit_step(s, interp)).collect();
            quote! { StepKind::RemoteBlock { target: #target.to_string(), vars: vec![#(#vars.to_string()),*], env: vec![#(#env.to_string()),*], body: vec![#(#steps),*] } }
        }
        StepKind::Sleep { duration } => {
            let d = emit_arg(duration, interp);
            quote! { StepKind::Sleep { duration: #d } }
        }
        StepKind::ReadLine { var } => {
            quote! { StepKind::ReadLine { var: #var.to_string() } }
        }
        StepKind::Prompt {
            var,
            message,
            default,
        } => {
            let m = emit_arg(message, interp);
            let d = match default {
                Some(v) => {
                    let t = emit_arg(v, interp);
                    quote! { Some(#t) }
                }
                None => quote! { None },
            };
            quote! { StepKind::Prompt { var: #var.to_string(), message: #m, default: #d } }
        }
        StepKind::TypeAlias { name, target } => {
            quote! { StepKind::TypeAlias { name: #name.to_string(), target: #target.to_string() } }
        }
        StepKind::ListAppend { list, item } => {
            let it = emit_arg(item, interp);
            quote! { StepKind::ListAppend { list: #list.to_string(), item: #it } }
        }
        StepKind::RunExec { argv } => {
            let args: Vec<_> = argv.iter().map(|a| emit_arg(a, interp)).collect();
            quote! { StepKind::RunExec { argv: vec![#(#args),*] } }
        }
        StepKind::FuncDef {
            name,
            params,
            return_type,
            is_async,
            body,
            docs,
        } => {
            let steps: Vec<_> = body.iter().map(|s| emit_step(s, interp)).collect();
            let ps: Vec<_> = params
                .iter()
                .map(|param| {
                    let tt = emit_typekind(&param.type_spelling);
                    let p = &param.name;
                    let optional = param.optional;
                    quote! { oxdock_parser::SpelledParam { name: #p.to_string(), type_spelling: #tt, optional: #optional } }
                })
                .collect();
            let docs = match docs {
                Some((summary, full)) => quote! { Some((#summary.to_string(), #full.to_string())) },
                None => quote! { None },
            };
            quote! { StepKind::FuncDef { name: #name.to_string(), params: vec![#(#ps),*], return_type: #return_type.to_string(), is_async: #is_async, body: vec![#(#steps),*], docs: #docs } }
        }
        StepKind::Call { name, args } => {
            let toks: Vec<_> = args.iter().map(|a| emit_expr(a, interp)).collect();
            quote! { StepKind::Call { name: #name.to_string(), args: vec![#(#toks),*] } }
        }
        StepKind::Return { expr, is_bare } => {
            let e = emit_expr(expr, interp);
            quote! { StepKind::Return { expr: Box::new(#e), is_bare: #is_bare } }
        }
        StepKind::While { cond, body } => {
            let c = emit_expr(cond, interp);
            let steps: Vec<_> = body.iter().map(|s| emit_step(s, interp)).collect();
            quote! { StepKind::While { cond: Box::new(#c), body: vec![#(#steps),*] } }
        }
        StepKind::Break => quote! { StepKind::Break },
        StepKind::Continue => quote! { StepKind::Continue },
        StepKind::ImportFile { path, alias } => {
            quote! { StepKind::ImportFile { path: #path.to_string(), alias: #alias.to_string() } }
        }
        StepKind::ImportFuncs {
            path,
            alias,
            func_names,
            type_names,
        } => {
            let alias = match alias {
                Some(alias) => quote! { Some(#alias.to_string()) },
                None => quote! { None },
            };
            quote! { StepKind::ImportFuncs { path: #path.to_string(), alias: #alias, func_names: vec![#(#func_names.to_string()),*], type_names: vec![#(#type_names.to_string()),*] } }
        }
    }
}

fn emit_io_bindings(bindings: &[oxdock_parser::IoBinding]) -> proc_macro2::TokenStream {
    let tokens: Vec<_> = bindings
        .iter()
        .map(|b| {
            let stream = match b.stream {
                oxdock_parser::IoStream::Stdin => quote! { Stdin },
                oxdock_parser::IoStream::Stdout => quote! { Stdout },
                oxdock_parser::IoStream::Stderr => quote! { Stderr },
                oxdock_parser::IoStream::Tty => quote! { Tty },
                oxdock_parser::IoStream::Rows(rows) => quote! { Rows(#rows) },
                oxdock_parser::IoStream::Cols(cols) => quote! { Cols(#cols) },
            };
            let pipe = match &b.pipe {
                None => quote! { None },
                Some(oxdock_parser::PipeTarget::Var { name: v }) => {
                    quote! { Some(oxdock_parser::PipeTarget::Var { name: #v.to_string() }) }
                }
            };
            quote! { oxdock_parser::IoBinding { stream: oxdock_parser::IoStream::#stream, pipe: #pipe } }
        })
        .collect();
    quote! { vec![#(#tokens),*] }
}

fn emit_guard(
    guard: &oxdock_parser::GuardExpr,
    interp: &[(proc_macro2::Ident, usize)],
) -> proc_macro2::TokenStream {
    match guard {
        oxdock_parser::GuardExpr::Predicate(g) => {
            let inner = emit_guard_pred(g, interp);
            quote! { oxdock_parser::GuardExpr::Predicate(#inner) }
        }
        oxdock_parser::GuardExpr::All(exprs) => {
            let inner: Vec<_> = exprs.iter().map(|e| emit_guard(e, interp)).collect();
            quote! { oxdock_parser::GuardExpr::All(vec![#(#inner),*]) }
        }
        oxdock_parser::GuardExpr::Or(exprs) => {
            let inner: Vec<_> = exprs.iter().map(|e| emit_guard(e, interp)).collect();
            quote! { oxdock_parser::GuardExpr::Or(vec![#(#inner),*]) }
        }
        oxdock_parser::GuardExpr::Not(inner) => {
            let inner_tok = emit_guard(inner, interp);
            quote! { oxdock_parser::GuardExpr::Not(Box::new(#inner_tok)) }
        }
    }
}

fn emit_guard_pred(
    g: &oxdock_parser::Guard,
    interp: &[(proc_macro2::Ident, usize)],
) -> proc_macro2::TokenStream {
    match g {
        oxdock_parser::Guard::Attr { ns, key, val } => {
            // Namespace is parser-validated closed: emit directly,
            // never interpolated. Key and value keep interpolation.
            let ns_variant = match ns {
                oxdock_parser::Ns::Os => quote! { Os },
                oxdock_parser::Ns::Arch => quote! { Arch },
                oxdock_parser::Ns::Bool => quote! { Bool },
                oxdock_parser::Ns::Env => quote! { Env },
            };
            let key_tok = match key {
                Some(k) => {
                    let k = resolve_placeholder_or_literal(k, interp);
                    quote! { Some(#k) }
                }
                None => quote! { None },
            };
            let val_tok = match val {
                Some(v) => {
                    let v = resolve_placeholder_or_literal(v, interp);
                    quote! { Some(#v) }
                }
                None => quote! { None },
            };
            quote! {
                oxdock_parser::Guard::Attr {
                    ns: oxdock_parser::Ns::#ns_variant,
                    key: #key_tok,
                    val: #val_tok,
                }
            }
        }
    }
}

fn resolve_placeholder_or_literal(
    s: &str,
    interp: &[(proc_macro2::Ident, usize)],
) -> proc_macro2::TokenStream {
    if let Some(idx) = is_placeholder(s) {
        let ident = &interp
            .iter()
            .find(|(_, i)| *i == idx)
            .expect("unmapped placeholder index in guard predicate")
            .0;
        quote! { #ident.to_string() }
    } else {
        quote! { #s.to_string() }
    }
}

fn emit_step(step: &Step, interp: &[(proc_macro2::Ident, usize)]) -> proc_macro2::TokenStream {
    let guard = match &step.guard {
        Some(g) => {
            let g_tok = emit_guard(g, interp);
            quote! { Some(#g_tok) }
        }
        None => quote! { None },
    };
    let kind = emit_stepkind(&step.kind, interp);
    let (scope_enter, scope_exit) = step.scope.__macro_counts();
    let line = step.line;
    let col = step.col;
    quote! {
        oxdock_parser::Step {
            guard: #guard,
            kind: #kind,
            scope: oxdock_parser::ScopeMarkers::__from_macro(#scope_enter, #scope_exit),
            line: #line,
            col: #col,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_like_macros_expand_to_captured_runners() {
        let exec: proc_macro2::TokenStream = "&root, { WORKSPACE LOCAL; ECHO hi; }"
            .parse()
            .expect("tokens");
        let text = expand_exec_like(exec, false).expect("expand").to_string();
        assert!(text.contains("run_steps_captured"), "{text}");
        assert!(text.contains("None"), "{text}");
        // The runner resolves through the facade crate name, and the
        // caller's root expression binds before the steps block so a
        // caller local named `steps` is never shadowed by expansion.
        assert!(text.contains(":: oxdock :: run_steps_captured"), "{text}");
        assert!(text.contains(":: oxdock :: oxdock_parser"), "{text}");
        assert!(
            !text.contains("oxdock_core ::"),
            "bare oxdock_core path must not be emitted: {text}"
        );
        let root_at = text.find("__oxdock_root").expect("root binding");
        let steps_at = text.find("__oxdock_steps").expect("steps binding");
        assert!(root_at < steps_at, "root must bind before steps: {text}");

        let spawn: proc_macro2::TokenStream = concat!(
            "&root, args: vec![\"--container=x\".to_string()], ",
            "{ WORKSPACE LOCAL; ECHO hi; }"
        )
        .parse()
        .expect("tokens");
        let text = expand_exec_like(spawn, true).expect("expand").to_string();
        assert!(text.contains("spawn_steps_captured"), "{text}");
        assert!(text.contains("--container=x"), "{text}");
    }

    fn make_ctx() -> (oxdock_fs::GuardedTempDir, PathResolver, GuardedPath) {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let root = temp.as_guarded_path().clone();
        let resolver = PathResolver::new_guarded(root.clone(), root.clone()).expect("resolver");
        (temp, resolver, root)
    }

    #[test]
    fn hash_glued_stays_greedy_without_span_signal() {
        // Synthetic spans (`call_site`, `quote!`) are zero-width: with
        // no adjacency signal the old greedy reading must hold, so
        // every `#ident` still interpolates there. Real-span behavior
        // (adjacent interpolates, gapped comments) is pinned by the
        // real-macro corpus test, which runs under rustc spans.
        let punct = proc_macro2::Punct::new('#', proc_macro2::Spacing::Alone);
        let ident = proc_macro2::Ident::new("word", proc_macro2::Span::call_site());
        assert!(
            hash_glued(&punct, &ident),
            "degenerate spans must keep greedy interpolation"
        );
    }

    #[test]
    fn force_flag_overrides_cache_validity() {
        assert!(
            should_rebuild(true, true),
            "force must bypass a valid cache"
        );
        assert!(!should_rebuild(false, true));
        assert!(should_rebuild(false, false));
        assert!(should_rebuild(true, false));
    }

    #[test]
    fn internal_artifacts_are_excluded_from_assets() {
        assert!(is_internal_artifact(".oxdock_hash"));
        assert!(is_internal_artifact(".oxdock-staging"));
        assert!(is_internal_artifact(".oxdock-staging/x"));
        assert!(is_internal_artifact(".oxdock-tempdir"));
        assert!(!is_internal_artifact("hello.txt"));
        assert!(!is_internal_artifact("nested/dir/file.bin"));
    }

    fn include_bytes_paths(ts: &proc_macro2::TokenStream) -> Vec<String> {
        use syn::visit::Visit;
        let file: syn::File = syn::parse2(ts.clone()).expect("parse output as file");

        struct IncludeVisitor {
            matches: Vec<String>,
        }

        impl<'ast> Visit<'ast> for IncludeVisitor {
            fn visit_macro(&mut self, mac: &'ast syn::Macro) {
                if mac
                    .path
                    .segments
                    .last()
                    .map(|seg| seg.ident == "include_bytes")
                    .unwrap_or(false)
                    && let Ok(lit) = syn::parse2::<syn::LitStr>(mac.tokens.clone())
                {
                    self.matches.push(lit.value());
                }
                syn::visit::visit_macro(self, mac);
            }
        }

        let mut visitor = IncludeVisitor {
            matches: Vec::new(),
        };
        visitor.visit_file(&file);
        visitor.matches
    }

    #[test]
    fn join_guard_appends_relative_paths() {
        let temp = GuardedPath::tempdir().unwrap();
        let base = temp.as_guarded_path().clone();
        let joined = join_guard(&base, "some/rel/path", proc_macro2::Span::call_site()).unwrap();
        assert!(joined.as_path().starts_with(base.as_path()));
    }

    #[test]
    fn join_guard_rejects_paths_escaping_manifest_root() {
        let temp = GuardedPath::tempdir().unwrap();
        let base = temp.as_guarded_path().clone();
        let err = join_guard(&base, "../outside", proc_macro2::Span::call_site());
        assert!(err.is_err(), "escaping paths must be rejected");
    }

    #[test]
    fn join_guard_accepts_within_root() {
        let temp = GuardedPath::tempdir().unwrap();
        let base = temp.as_guarded_path().clone();
        let ok = join_guard(&base, "./inside", proc_macro2::Span::call_site());
        assert!(ok.is_ok());
    }

    #[test]
    fn uses_final_workdir_for_folder() {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let manifest_dir = temp.as_guarded_path().clone();
        let resolver =
            PathResolver::new_guarded(manifest_dir.clone(), manifest_dir.clone()).unwrap();
        resolver
            .write_file(&manifest_dir.join("seed.txt").unwrap(), b"seed")
            .ok();

        // Route CARGO_MANIFEST_DIR at the fixture root for this test.
        let _guard = oxdock_sys_test_utils::TestEnvGuard::set(
            "CARGO_MANIFEST_DIR",
            manifest_dir.display().to_string().as_str(),
        );
        let _ws = oxdock_sys_test_utils::TestEnvGuard::remove("OXDOCK_WORKSPACE_ROOT");

        let assets_rel = "prebuilt";
        let script = ["MKDIR dist", "WRITE dist/hello.txt hi", "WORKDIR dist"].join("\n");

        let input = DslMacroInput {
            name: syn::Ident::new("DemoAssets", proc_macro2::Span::call_site()),
            script: ScriptSource::Literal(syn::LitStr::new(
                &script,
                proc_macro2::Span::call_site(),
            )),
            out_dir: syn::LitStr::new(assets_rel, proc_macro2::Span::call_site()),
            root: None,
        };

        let ts = expand_embed_internal(&input).expect("inline build should succeed");
        let include_paths = include_bytes_paths(&ts);
        assert_eq!(include_paths.len(), 1, "only final WORKDIR file embedded");
        assert!(
            include_paths[0].contains("prebuilt") && include_paths[0].contains("hello.txt"),
            "unexpected path: {:?}",
            include_paths[0]
        );
    }

    #[test]
    fn cache_validation_requires_matching_hash_and_directory() {
        let (_temp, resolver, root) = make_ctx();
        let out = root.join("prebuilt").expect("join");
        resolver.create_dir_all(&out).expect("mkdir");

        let plan = InlinePlan {
            script_src: "WRITE x.txt y".into(),
            script_span: proc_macro2::Span::call_site(),
            manifest_resolver: resolver,
            out_dir: out,
            workspace_root: root.clone(),
            fingerprint: "deadbeef".into(),
        };
        assert!(!cached_out_dir_valid(&plan), "no hash file yet");

        let hash_path = plan.out_dir.join(HASH_FILE).unwrap();
        plan.manifest_resolver
            .write_file(&hash_path, b"cafebabe\n")
            .unwrap();
        assert!(!cached_out_dir_valid(&plan), "mismatched hash");

        plan.manifest_resolver
            .write_file(&hash_path, b" deadbeef \n")
            .unwrap();
        assert!(cached_out_dir_valid(&plan), "trimmed equality");
    }

    #[test]
    fn hash_file_provenance_is_inert_but_tampering_fails() {
        assert_eq!(
            parse_hash_file("deadbeef\n# written by oxdock_embed! Demo\n"),
            Some("deadbeef")
        );
        assert_eq!(parse_hash_file("  deadbeef  \n"), Some("deadbeef"));
        assert_eq!(
            parse_hash_file("\n\ndeadbeef\n# note\n\n"),
            Some("deadbeef")
        );
        assert_eq!(parse_hash_file(""), None);
        assert_eq!(parse_hash_file("deadbeef\ntampered\n"), None);
        assert_eq!(parse_hash_file("deadbeef\n# ok\njunk\n"), None);
    }

    #[test]
    fn staged_assets_present_pins_listed_files() {
        let (_temp, resolver, root) = make_ctx();
        let out = root.join("prebuilt").expect("join");
        resolver.create_dir_all(&out).expect("mkdir");
        let asset = out.join("a.txt").expect("join");
        resolver.write_file(&asset, b"a").expect("seed");
        let contents = "deadbeef\n# written by x\n# asset: a.txt\n# asset: b.txt\n";
        assert_eq!(
            hash_file_assets(contents),
            vec!["a.txt".to_string(), "b.txt".to_string()]
        );
        // b.txt is missing: the staging no longer matches its record.
        assert!(!staged_assets_present(&resolver, &out, contents));
        resolver
            .write_file(&out.join("b.txt").expect("join"), b"b")
            .expect("seed");
        assert!(staged_assets_present(&resolver, &out, contents));
        // No asset lines: digest-only validation, unchanged behavior.
        assert!(staged_assets_present(&resolver, &out, "deadbeef\n"));
    }

    #[test]
    fn wiped_staging_with_surviving_hash_fails_validation() {
        // A staging dir wiped with its hash intact must fail
        // validation, so the build rebuilds (writable) or errors
        // loudly (read-only) instead of embedding an empty module.
        let (_temp, resolver, root) = make_ctx();
        let out = root.join("prebuilt").expect("join");
        resolver.create_dir_all(&out).expect("mkdir");
        let plan = InlinePlan {
            script_src: "WRITE x.txt y".into(),
            script_span: proc_macro2::Span::call_site(),
            manifest_resolver: resolver,
            out_dir: out,
            workspace_root: root.clone(),
            fingerprint: "deadbeef".into(),
        };
        let live = plan.out_dir.join("x.txt").expect("join");
        plan.manifest_resolver
            .write_file(&live, b"y")
            .expect("stage an asset first");
        record_cache_hash(&plan, "oxdock_embed! Demo").expect("record");
        assert!(cached_out_dir_valid(&plan), "fresh staging validates");
        plan.manifest_resolver
            .remove_file(&live)
            .expect("simulate the wipe");
        assert!(
            !cached_out_dir_valid(&plan),
            "wiped staging must fail validation"
        );
    }

    #[test]
    fn record_cache_hash_names_the_invoker() {
        let (_temp, resolver, root) = make_ctx();
        let out = root.join("prebuilt").expect("join");
        resolver.create_dir_all(&out).expect("mkdir");
        let plan = InlinePlan {
            script_src: "WRITE x.txt y".into(),
            script_span: proc_macro2::Span::call_site(),
            manifest_resolver: resolver,
            out_dir: out,
            workspace_root: root.clone(),
            fingerprint: "deadbeef".into(),
        };
        record_cache_hash(&plan, "oxdock_embed! Demo").expect("record");
        assert!(
            cached_out_dir_valid(&plan),
            "recorded provenance must validate"
        );
        let text = plan
            .manifest_resolver
            .read_to_string(&plan.out_dir.join(HASH_FILE).unwrap())
            .unwrap();
        assert!(
            text.contains("oxdock_embed! Demo"),
            "hash file must name its writer: {text}"
        );
    }

    /// Vendored staging validates across machines: the fingerprint key
    /// is the user-relative out_dir name, so a tree copied to another
    /// location (registry consumer) still matches. An absolute display
    /// key would fail the same check.
    #[test]
    fn fingerprint_key_is_location_independent() {
        let (_temp_a, resolver_a, root_a) = make_ctx();
        let out_a = root_a.join("prebuilt").expect("join");
        resolver_a.create_dir_all(&out_a).expect("mkdir");
        resolver_a
            .write_file(&out_a.join("asset.txt").expect("join"), b"vendored bytes")
            .expect("seed asset");

        let script = "WRITE asset.txt x";
        let steps = oxdock_core::parse_script(script).expect("parse");
        let envs = std::collections::HashMap::new();
        let hash =
            asset_input_fingerprint_rooted(&resolver_a, script, &steps, "prebuilt", &envs, "")
                .expect("fingerprint");
        let hash_path = out_a.join(HASH_FILE).expect("join");
        resolver_a
            .write_file(&hash_path, hash.as_bytes())
            .expect("seed hash");

        // Copy the staging tree to a second location, as a registry
        // extraction would: same content, different prefix.
        let (_temp_b, resolver_b, root_b) = make_ctx();
        let out_b = root_b.join("prebuilt").expect("join");
        resolver_b.create_dir_all(&out_b).expect("mkdir");
        for name in ["asset.txt", HASH_FILE] {
            let bytes = resolver_a
                .read_file(&out_a.join(name).expect("join"))
                .expect("read staged");
            resolver_b
                .write_file(&out_b.join(name).expect("join"), &bytes)
                .expect("copy staged");
        }

        // The user-relative key validates at the new location.
        let plan = InlinePlan {
            script_src: script.into(),
            script_span: proc_macro2::Span::call_site(),
            manifest_resolver: resolver_b,
            out_dir: out_b,
            workspace_root: root_b.clone(),
            fingerprint: hash,
        };
        assert!(
            cached_out_dir_valid(&plan),
            "vendored staging must validate at a new location"
        );

        // An absolute display key would not: location leaks into the
        // digest and every move looks like a content change.
        let abs_hash = asset_input_fingerprint_rooted(
            &plan.manifest_resolver,
            script,
            &steps,
            &plan.out_dir.display().to_string(),
            &envs,
            "",
        )
        .expect("fingerprint");
        let moved = InlinePlan {
            script_src: script.into(),
            script_span: proc_macro2::Span::call_site(),
            manifest_resolver: plan.manifest_resolver.clone(),
            out_dir: plan.out_dir.clone(),
            workspace_root: plan.workspace_root.clone(),
            fingerprint: abs_hash,
        };
        assert!(
            !cached_out_dir_valid(&moved),
            "absolute display keys pin validation to one machine"
        );
    }

    // Proc-macro expansion is a pure function
    // (`proc_macro2::TokenStream` in, `TokenStream` out): these tests pin
    // expansion shapes in-process in milliseconds, without spawning Cargo.
    // The `buildtime_macros` fixtures keep covering the cargo-integration
    // boundary (dylib loading, build-script env relay, `OUT_DIR` flows).
    fn timeout_kind(millis: &str) -> StepKind {
        StepKind::Timeout {
            duration: Arg::String(millis.to_string(), false),
            body: vec![Step {
                guard: None,
                kind: StepKind::Run(Arg::String("echo hi".to_string(), false)),
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            }],
        }
    }

    #[test]
    fn emit_timeout_preserves_duration_and_body() {
        let tokens = emit_stepkind(&timeout_kind("10000"), &[]);
        let rendered = tokens.to_string();
        assert!(
            rendered.contains("Timeout"),
            "must emit Timeout variant: {rendered}"
        );
        assert!(
            rendered.contains("10000"),
            "must embed duration arg: {rendered}"
        );
        assert!(
            rendered.contains("echo hi"),
            "must embed body steps: {rendered}"
        );
    }

    #[test]
    fn emit_sleep_preserves_duration() {
        let kind = StepKind::Sleep {
            duration: Arg::String("500".to_string(), false),
        };
        let rendered = emit_stepkind(&kind, &[]).to_string();
        assert!(rendered.contains("Sleep"), "must emit Sleep: {rendered}");
        assert!(
            rendered.contains("500"),
            "must embed duration arg: {rendered}"
        );
    }

    #[test]
    fn user_shaped_placeholders_are_rejected() {
        // A user literal shaped like an interpolation placeholder must
        // fail at sanitize time, never substitute (or panic on) a `#var`
        // at emission. Both the ident and quoted-string shapes are
        // user-typeable, so both are gated.
        let ident_ts: proc_macro2::TokenStream = "__OXDOCK_INJECT_0__".parse().unwrap();
        let err = sanitize_hash_tokens(ident_ts, &[]).expect_err("ident placeholder must fail");
        assert!(
            err.to_string()
                .contains("reserved interpolation placeholder")
        );
        let lit_ts: proc_macro2::TokenStream = "ECHO \"__OXDOCK_INJECT_0__\"".parse().unwrap();
        let err = sanitize_hash_tokens(lit_ts, &[]).expect_err("string placeholder must fail");
        assert!(
            err.to_string()
                .contains("reserved interpolation placeholder")
        );
        // Neighbors that merely resemble the shape still pass through.
        let ok_ts: proc_macro2::TokenStream = "ECHO __OXDOCK_INJECT_X__".parse().unwrap();
        sanitize_hash_tokens(ok_ts, &[]).expect("non-numeric shape must pass");
    }

    #[test]
    fn emit_async_await_round_trip() {
        let task = StepKind::Bind {
            var: "job".to_string(),
            decl_type: "HANDLE".to_string(),
            is_const: false,
            rhs: oxdock_parser::BindRhs::Async(vec![Step {
                guard: None,
                kind: StepKind::Echo(Arg::String("hi".to_string(), false)),
                scope: oxdock_parser::ScopeMarkers::NONE,
                line: 0,
                col: 0,
            }]),
        };
        let rendered = emit_stepkind(&task, &[]).to_string();
        assert!(rendered.contains("Bind"), "shape: {rendered}");
        assert!(rendered.contains("BindRhs :: Async"), "rhs: {rendered}");
        assert!(rendered.contains("job"), "var name: {rendered}");

        let awaited = StepKind::Await {
            var: "job".to_string(),
        };
        let rendered = emit_stepkind(&awaited, &[]).to_string();
        assert!(rendered.contains("Await"), "shape: {rendered}");
    }

    #[test]
    fn emit_step_wraps_kind_with_scope() {
        let step = Step {
            guard: None,
            kind: timeout_kind("2s"),
            scope: oxdock_parser::ScopeMarkers::__from_macro(1, 1),
            line: 0,
            col: 0,
        };
        let rendered = emit_step(&step, &[]).to_string();
        assert!(rendered.contains("Timeout"), "shape: {rendered}");
    }

    #[test]
    fn dsl_macro_input_parses_literal_and_braced_forms() {
        let literal: DslMacroInput =
            syn::parse_str(r#"name: DemoAssets, script: "WRITE x.txt y", out_dir: "prebuilt""#)
                .expect("literal form");
        assert_eq!(literal.name.to_string(), "DemoAssets");
        assert!(matches!(literal.script, ScriptSource::Literal(_)));

        let braced: DslMacroInput =
            syn::parse_str("name: DemoAssets, script: { WRITE x.txt y }, out_dir: \"prebuilt\"")
                .expect("braced form");
        assert!(matches!(braced.script, ScriptSource::Braced(_)));

        // The README leads with `out_dir` ahead of the script block.
        let reordered: DslMacroInput =
            syn::parse_str("name: DemoAssets, out_dir: \"prebuilt\", script: { WRITE x.txt y }")
                .expect("reordered form");
        assert_eq!(reordered.name.to_string(), "DemoAssets");
        assert!(matches!(reordered.script, ScriptSource::Braced(_)));

        assert!(syn::parse_str::<DslMacroInput>("script: \"x\", out_dir: \"y\"").is_err());
    }
}
