//! Sealed remote execution blocks (`REMOTE <target> [...] { ... }`).
//!
//! Core owns the keyword, the scope discipline, and the interception
//! plumbing. Core never spawns `ssh`, never frames `muxio`, and never
//! packs tarballs: a [`RemoteRunner`] performs the transport, registered
//! per target through [`ExecIo::set_remote_runner_for_target`](super::ExecIo::set_remote_runner_for_target)
//! (the NET plugin registers its SSH session at CLI startup; tests stage
//! a mock). Without a runner every `REMOTE` step bails with an actionable
//! error naming the missing feature.
//!
//! The boundary contract, enforced here:
//! - Nothing crosses as variables. Header-listed `$var` / `env:NAME`
//!   entries render to `LET` / `ENV` source lines prepended to the shipped
//!   text, so the guest parses ordinary steps and no value protocol exists.
//! - Files cross as declared path pairs resolved against the active root:
//!   the runner streams bytes straight from disk with O(chunk) memory, so
//!   no transfer size cap exists anywhere. Undeclared guest writes never
//!   cross; guest deletions affect nothing on the host.
//! - Bytes cross through `WITH_IO` backends passed live to the runner.
//! - The host never switches workspace selection for a remote block.

use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use oxdock_diagnostics::DiagnosticResult;
use oxdock_fs::{EntryKind, GuardedPath};
use oxdock_parser::{
    KEYWORD_ENV, KEYWORD_LET, render_dsl_literal, render_quoted, render_structural,
};
use oxdock_pipe::PipeInner;
use oxdock_process::ProcessManager;
use oxdock_utils::tar::sanitize_rel;

use super::diagnostics as diag;
use super::io::write_stdout;
use super::steps::StepCtx;

/// Cap on path entries collected for one declared transfer. The walk
/// records names only (never bytes), so this guards metadata bombs, not
/// payload size: legit bulk movement rides explicit repeated blocks.
const MAX_TRANSFER_ENTRIES: usize = 100_000;

/// Collected workspace entries for one declared transfer: guest-dest
/// names plus host guarded paths. The runner opens readers lazily while
/// packing, so collection itself is metadata-only.
type FetchedEntries = (Vec<(String, GuardedPath)>, Vec<String>);

/// Bound `COPY` transfer runner: resolves `BoundArg`s through the
/// same [`copy_transfer_with`] owner, so bound transfer paths
/// share the guest guard and the lazy `to-host`-only resolution. One
/// expression, never a restated guard.
pub(super) fn copy_transfer_bound<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    from_host: bool,
    to_host: bool,
    from: &super::type_binder::BoundArg,
    to: &super::type_binder::BoundArg,
) -> DiagnosticResult<()> {
    copy_transfer_with(cx, from_host, to_host, |cx| {
        let guest_src = super::args::resolve_bound_arg(from, cx)?;
        let host_dst = super::args::resolve_bound_arg(to, cx)?;
        Ok((guest_src, host_dst))
    })
}

/// Single transfer owner for flagged `COPY`: the guest guard runs
/// first (an outside-guest step never evaluates its paths), and path
/// resolution runs lazily inside `if to_host` (a `--from-host`
/// acknowledgement stays a zero-resolution no-op). Bound transfer
/// calls arrive as one `resolve` closure, so the guard precedence and
/// the lazy boundary live once and cannot drift.
fn copy_transfer_with<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    from_host: bool,
    to_host: bool,
    resolve: impl FnOnce(&mut StepCtx<'_, P>) -> DiagnosticResult<(String, String)>,
) -> DiagnosticResult<()> {
    if !cx.state.io.is_remote_guest() {
        return Err(super::diagnostics::eval_remote_copy_outside_guest());
    }
    if to_host {
        let (guest_src, host_dst) = resolve(cx)?;
        cx.state
            .push_manifest
            .push((guest_src.clone(), host_dst.clone()));
        if let Some(sink) = cx.state.io.push_manifest_sink()
            && let Ok(mut guard) = sink.lock()
        {
            guard.push((guest_src, host_dst));
        }
    }
    let _ = from_host;
    Ok(())
}

/// Staging for one transfer tarball: memory below, spill file on disk
/// above. Only [`TransferStage::new_mem`] and [`TransferStage::new_spill`]
/// construct: native builds spill through a guarded temp file past 8 MiB,
/// Miri/unix-minimal builds stay memory-only (transports never run there;
/// mocks use tiny payloads). Either way the caller sees streaming `Read`
/// + `Write` + rewind with O(chunk) memory.
pub enum TransferStage {
    Mem(std::io::Cursor<Vec<u8>>),
    #[cfg(not(miri))]
    File(oxdock_fs::SpillFile),
}

impl TransferStage {
    /// Memory-backed stage (tests, Miri, tiny control frames).
    pub fn new_mem() -> Self {
        Self::Mem(std::io::Cursor::new(Vec::new()))
    }

    /// Disk-backed stage under a guarded tempdir. Created through the
    /// resolver so access checks apply; the caller owns cleanup by
    /// dropping the tempdir after the transfer completes.
    #[cfg(not(miri))]
    pub fn new_spill(
        resolver: &oxdock_fs::PathResolver,
        dir: &GuardedPath,
        name: &str,
    ) -> DiagnosticResult<Self> {
        let path = dir.join(name)?;
        Ok(Self::File(resolver.create_spill_file(&path)?))
    }

    /// Rewind to the start for the read-back pass.
    pub fn rewind(&mut self) -> DiagnosticResult<()> {
        let result: std::io::Result<()> = match self {
            Self::Mem(cursor) => {
                cursor.set_position(0);
                Ok(())
            }
            #[cfg(not(miri))]
            Self::File(file) => {
                use std::io::Seek;
                file.seek(std::io::SeekFrom::Start(0)).map(|_| ())
            }
        };
        result.map_err(|err| super::diagnostics::eval_remote_rewind_failed(&err))
    }
}

impl std::io::Read for TransferStage {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Mem(cursor) => cursor.read(buf),
            #[cfg(not(miri))]
            Self::File(file) => file.read(buf),
        }
    }
}

impl std::io::Write for TransferStage {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Mem(cursor) => cursor.write(buf),
            #[cfg(not(miri))]
            Self::File(file) => file.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Mem(cursor) => cursor.flush(),
            #[cfg(not(miri))]
            Self::File(file) => file.flush(),
        }
    }
}

/// What the host hands a [`RemoteRunner`]: rendered script text, declared
/// file transfers, and live pipe backends. The runner owns streaming and
/// the guest lifecycle; core owns rendering, declaration resolution, and
/// application.
///
/// No bulk sync exists: the guest starts empty and only declared entries
/// cross. `fetch_files` carries host-resolved bytes keyed by guest-dest
/// paths; `push_decls` carries guest-source to host-dest path pairs the
/// runner fulfills after successful execution.
///
/// Stdio contract: the runner MAY write guest output incrementally into
/// the provided backends (bounded memory for large outputs); any bytes it
/// returns in the response are APPENDED by core. Runners that never touch
/// the backends return everything. Core always force-closes the stdout
/// backend after routing, so downstream readers observe EOF either way.
pub struct RemoteRequest {
    /// Inventory target name, for session selection and diagnostics.
    pub target: String,
    /// `LET` / `ENV` injection lines plus the body rendered to source text.
    pub script_text: String,
    /// Declared `--from-host` entries as `(guest_rel, host GuardedPath)`,
    /// resolved by core against the host active root under guard. Paths
    /// only: the runner opens readers and streams straight to the wire,
    /// so collection itself is metadata-only.
    pub fetch_files: Vec<(String, GuardedPath)>,
    /// Declared `--from-host` directories as guest-relative paths.
    pub fetch_dirs: Vec<String>,
    /// Declared `--to-host` entries as `(guest_rel, host_rel)` string
    /// pairs for the runner to fulfill after successful execution.
    pub push_decls: Vec<(String, String)>,
    /// Live stdin backend when `WITH_IO [stdin=$p]` wraps the block.
    pub stdin: Option<Arc<PipeInner>>,
    /// Live stdout backend when `WITH_IO [stdout=$p]` wraps the block.
    /// The runner writes guest output incrementally (bounded memory);
    /// anything returned in the response is APPENDED by core.
    pub stdout: Option<Arc<PipeInner>>,
    /// Live stderr sink when the step error stream is a shared writer.
    /// Same incremental contract as `stdout`; `None` (OS pipes) means the
    /// runner returns all stderr bytes in the response instead.
    pub stderr_sink: Option<oxdock_process::SharedOutput>,
    /// Host cancellation token (`CANCEL` / `TIMEOUT` / drop): the runner
    /// polls this on every pump tick and tears the session down promptly
    /// when set, so a blocked transport never strands the pipeline.
    pub cancelled: Arc<AtomicBool>,
    /// Script environment snapshot for the transport process itself: the
    /// runner spawns with exactly these names (closed child env, never
    /// host inherit), sorted for deterministic diagnostics.
    pub envs: Vec<(String, String)>,
}

/// What a [`RemoteRunner`] returns: stdio bytes only. Declared pushes are
/// applied directly against the passed filesystem by the runner, so no
/// file payload ever crosses this boundary in either direction.
pub struct RemoteResponse {
    /// Guest stdout bytes, routed to the backend or step stream by core.
    pub stdout_bytes: Vec<u8>,
    /// Guest stderr bytes, routed to the step error stream by core.
    pub stderr_bytes: Vec<u8>,
}

/// Transport behind a `REMOTE` block: SSH plus framing in production, an
/// in-process mock in tests. Object safe so runners stage through
/// [`ExecIo`](super::ExecIo) as `Arc<dyn RemoteRunner>`. The filesystem
/// handle lets the runner stream declared transfers straight between
/// disk and wire with O(chunk) memory; core never holds file bytes.
pub trait RemoteRunner: Send + Sync {
    /// Execute rendered script text with the given declarations and stdio
    /// backends, applying declared pushes to `fs`. Errors fail the
    /// `REMOTE` step on the host (host wins).
    fn run_remote(
        &self,
        request: RemoteRequest,
        fs: &dyn oxdock_fs::WorkspaceFs,
    ) -> DiagnosticResult<RemoteResponse>;
}

/// Resolve the header list against live host scope and render injection
/// lines. Unknown names bail; non-renderable types bail naming the
/// variable with the pipe-or-file remedy.
fn resolve_header<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    target: &str,
    vars: &[String],
    env_names: &[String],
) -> DiagnosticResult<Vec<String>> {
    let mut lines = Vec::new();
    for name in vars {
        let Some((decl_type, value)) = cx.state.get_var_typed(name) else {
            return Err(super::diagnostics::eval_remote_unknown_var(target, name));
        };
        let literal = render_dsl_literal(&value).map_err(|inner| {
            super::diagnostics::eval_remote_unrenderable_var(name, value.type_name(), target)
                .with_source(Arc::new(inner))
        })?;
        // The declared type renders structurally, never as the coarse
        // word: the guest re-parses these lines under the same rules,
        // so a coarse word the guest rejects would break the seal.
        lines.push(format!(
            "{KEYWORD_LET} ${name}: {} = {literal}",
            render_structural(&decl_type)
        ));
    }
    for name in env_names {
        let Some(value) = cx.get_env(name) else {
            return Err(super::diagnostics::eval_remote_unknown_env(target, name));
        };
        lines.push(format!("{KEYWORD_ENV} {name}={}", render_quoted(&value)));
    }
    Ok(lines)
}

/// Resolve declared `--from-host` entries against the host side: each
/// source becomes file bytes keyed by guest-dest relative paths,
/// following Docker destination semantics (file onto a trailing-slash
/// dest lands under its basename; directory sources fan their contents
/// out under the dest). Missing sources fail fast before any session byte
/// ships. Symlinks resolve through to content, exactly like local `COPY`
/// (`entry_kind` follows): the guest receives plain files.
/// One host-resolved fetch declaration: source and destination relative
/// paths plus the workspace root the host side resolves against.
struct ResolvedFetch {
    host_rel: String,
    guest_rel: String,
    from_workspace: Option<oxdock_parser::WorkspaceTarget>,
    /// False under guards or control flow: resolve best-effort (skip
    /// missing sources) instead of failing fast.
    unconditional: bool,
}

/// Resolve declared `--from-host` entries against the host side: each
/// source becomes a `(guest_rel, host GuardedPath)` pair, following
/// Docker destination semantics (file onto a trailing-slash dest lands
/// under its basename; directory sources fan their contents out under the
/// dest). Paths only, never bytes: the runner opens readers and streams
/// straight to the wire with O(chunk) memory. Missing sources fail fast
/// before any session byte ships (unconditional) or skip silently
/// (conditional dead branches; the guest fails loudly if executed).
/// Symlinks resolve through to content, exactly like local `COPY`
/// (`entry_kind` follows): the guest receives plain files.
fn resolve_fetch_entries<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    decls: &[ResolvedFetch],
) -> DiagnosticResult<FetchedEntries> {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for decl in decls {
        resolve_one_fetch(cx, decl, &mut files, &mut dirs)?;
    }
    Ok((files, dirs))
}

fn resolve_one_fetch<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    decl: &ResolvedFetch,
    files: &mut Vec<(String, GuardedPath)>,
    dirs: &mut Vec<String>,
) -> DiagnosticResult<()> {
    let source = match &decl.from_workspace {
        Some(target) => cx.state.fs.resolve_copy_source_from_target(
            super::handlers::copy_source_root(target.clone()),
            &decl.host_rel,
        ),
        None => cx.state.fs.resolve_copy_source(&decl.host_rel),
    };
    let source = match source {
        Ok(source) => source,
        // Conditional declarations under guards or control flow resolve
        // best-effort: a missing source in a dead branch must not abort
        // the block. The guest fails loudly with the path if the branch
        // actually executes. Unconditional declarations fail fast here.
        Err(_) if !decl.unconditional => return Ok(()),
        Err(_) => {
            return Err(super::diagnostics::eval_remote_fetch_missing(
                &decl.host_rel,
                None,
            ));
        }
    };
    // Guest-dest mapping first so directory fan-out anchors correctly.
    let dest_base = decl.guest_rel.clone();
    match cx.state.fs.entry_kind(&source) {
        Ok(EntryKind::Dir) => {
            dirs.push(dest_base.clone());
            let mut stack = vec![(source, dest_base)];
            while let Some((dir, rel)) = stack.pop() {
                let mut entries = cx.state.fs.read_dir_entries(&dir)?;
                entries.sort_by_key(|entry| entry.file_name());
                for entry in entries {
                    let name = entry.file_name().to_string_lossy().to_string();
                    let child = dir.join(&name)?;
                    let child_rel = format!("{rel}/{name}");
                    match cx.state.fs.entry_kind(&child)? {
                        EntryKind::Dir => {
                            dirs.push(child_rel.clone());
                            stack.push((child, child_rel));
                        }
                        _ => {
                            files.push((child_rel, child));
                        }
                    }
                    if files.len() + dirs.len() > MAX_TRANSFER_ENTRIES {
                        return Err(super::diagnostics::eval_remote_fetch_entry_cap(
                            &decl.host_rel,
                            MAX_TRANSFER_ENTRIES,
                        ));
                    }
                }
            }
        }
        Ok(_) => {
            // File source: trailing-slash dest duplicates inside under the
            // basename, mirroring `place_file_in_dir`.
            let dest = if dest_base.ends_with('/') || dest_base.ends_with('\\') {
                let base = source
                    .as_path()
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .ok_or_else(|| {
                        super::diagnostics::eval_remote_fetch_no_file_name(&decl.host_rel)
                    })?;
                format!("{dest_base}{base}")
            } else {
                dest_base
            };
            files.push((dest, source));
        }
        Err(err) => {
            return Err(super::diagnostics::eval_remote_fetch_missing(
                &decl.host_rel,
                Some(&err),
            ));
        }
    }
    Ok(())
}

/// Apply one declared push file under the active root through guarded
/// writes, streaming bytes from the reader with O(chunk) memory and
/// creating parent directories as needed. Shared by runners (real
/// sessions) and mocks through `&dyn WorkspaceFs`.
pub fn apply_push_file(
    fs: &dyn oxdock_fs::WorkspaceFs,
    root: &GuardedPath,
    rel: &str,
    reader: &mut dyn Read,
) -> DiagnosticResult<()> {
    // Sanitize at the public boundary: backslash or escaping
    // spellings fail closed here instead of splitting differently
    // in the ancestor walk below (`/`-only) and in host joins.
    let rel_buf = sanitize_rel(rel)?;
    let rel = rel_buf.as_str();
    refuse_push_link_ancestors(fs, root, rel)?;
    // A symlink planted at the final slot (by an earlier push in
    // this session, say) is removed no-follow before the joined
    // path can resolve through it, so re-pushes update in place
    // instead of writing through the link into its target.
    let (parent_abs, leaf) = push_parent_and_leaf(root, rel)?;
    fs.remove_link_if_symlink(&parent_abs, &leaf)?;
    let path = root.join(rel)?;
    if let Some(parent) = parent_rel(rel) {
        let dir = root.join(&parent)?;
        fs.create_dir_all(&dir)?;
    }
    let mut writer = fs.open_write(&path)?;
    let mut buf = [0u8; 65536];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|err| super::diagnostics::eval_remote_push_file_read_failed(&err))?;
        if n == 0 {
            break;
        }
        writer
            .write_all(&buf[..n])
            .map_err(|err| super::diagnostics::eval_remote_push_file_write_failed(&err))?;
    }
    writer
        .flush()
        .map_err(|err| super::diagnostics::eval_remote_push_file_write_failed(&err))?;
    Ok(())
}

/// Apply one declared push directory under the active root.
pub fn apply_push_dir(
    fs: &dyn oxdock_fs::WorkspaceFs,
    root: &GuardedPath,
    rel: &str,
) -> DiagnosticResult<()> {
    if rel.is_empty() {
        return Ok(());
    }
    // Same boundary rules as the file/link pushes: sanitize,
    // refuse link ancestors, and drop a final-slot symlink
    // no-follow so `create_dir_all` cannot act through it.
    let rel_buf = sanitize_rel(rel)?;
    let rel = rel_buf.as_str();
    refuse_push_link_ancestors(fs, root, rel)?;
    let (parent_abs, leaf) = push_parent_and_leaf(root, rel)?;
    fs.remove_link_if_symlink(&parent_abs, &leaf)?;
    let path = root.join(rel)?;
    fs.create_dir_all(&path)?;
    Ok(())
}

fn parent_rel(rel: &str) -> Option<String> {
    rel.rfind('/').map(|idx| rel[..idx].to_string())
}

/// Route guest stdout bytes: into the `WITH_IO` backend when present,
/// else onto the step output stream. Guest stderr bytes always ride the
/// step error stream.
///
/// No explicit close here by design: the backend belongs to the
/// redirection scope, which concurrent REMOTE steps can share, so the
/// first finisher must not close it for the others. End of stream comes
/// from writer and keeper detach (session chunks are transient, task
/// workers hold keepers, redirection writers drop with their step), which
/// closes exactly when the last producer is gone.
fn route_stdio<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    stdout_backend: Option<Arc<PipeInner>>,
    stdout_bytes: &[u8],
    stderr_bytes: &[u8],
) -> DiagnosticResult<()> {
    if let Some(backend) = stdout_backend {
        if !stdout_bytes.is_empty() {
            let writer = backend.writer_handle();
            if let Ok(mut guard) = writer.lock() {
                guard
                    .write_all(stdout_bytes)
                    .map_err(|e| diag::eval_stream_write_failed(&e))?;
                guard
                    .flush()
                    .map_err(|e| diag::eval_stream_write_failed(&e))?;
            }
        }
    } else if !stdout_bytes.is_empty() {
        let owned = stdout_bytes.to_vec();
        write_stdout(cx.out.clone(), |writer| {
            writer
                .write_all(&owned)
                .map_err(|e| diag::eval_stream_write_failed(&e))?;
            writer
                .flush()
                .map_err(|e| diag::eval_stream_write_failed(&e))?;
            Ok(())
        })?;
    }
    if !stderr_bytes.is_empty() {
        let owned = stderr_bytes.to_vec();
        write_stdout(cx.err.clone(), |writer| {
            writer
                .write_all(&owned)
                .map_err(|e| diag::eval_stream_write_failed(&e))?;
            writer
                .flush()
                .map_err(|e| diag::eval_stream_write_failed(&e))?;
            Ok(())
        })?;
    }
    Ok(())
}

/// Execute one `REMOTE` block in host mode: resolve the header, ship
/// the prerendered guest text, resolve declared `--from-host`
/// transfers, run the transport, route stdio, and apply declared
/// `--to-host` pushes to the active root. Scope unwinds through the
/// normal step machinery; this function pushes nothing and switches
/// no selection. The guest starts empty: only declared entries cross
/// in either direction. Guest mode never reaches this owner:
/// `remote_with` routes guests through the bound scoped runner before
/// this host-only path. Bound counterpart: script text plus transfer
/// declarations ride bind time, never raw steps.
pub(super) fn run_remote_block<P: ProcessManager>(
    cx: &mut StepCtx<'_, P>,
    target: &str,
    vars: &[String],
    env_names: &[String],
    wrapped_text: &str,
    transfers: &[super::type_binder::BoundTransferDecl],
) -> DiagnosticResult<()> {
    let runner = cx
        .state
        .io
        .remote_runner(target)
        .ok_or_else(|| super::diagnostics::eval_remote_no_session(target))?;
    let mut script_text = resolve_header(cx, target, vars, env_names)?.join("\n");
    if !script_text.is_empty() {
        script_text.push('\n');
    }
    // Ship the whole REMOTE step, wrapper included: the guest re-parses
    // flagged COPY declarations in place (placement validation passes) and
    // executes the body locally in guest mode. Shipping bare body steps
    // would strand the declarations at guest top level. The wrapper text
    // rides bind time, so host shipping never renders raw steps.
    script_text.push_str(wrapped_text);
    script_text.push('\n');
    let mut fetch_decls = Vec::new();
    let mut push_decls = Vec::new();
    for decl in transfers {
        let from_resolved = super::args::resolve_bound_arg_at(&decl.from, decl.site, cx)?;
        let to_resolved = super::args::resolve_bound_arg_at(&decl.to, decl.site, cx)?;
        if decl.from_host {
            // `COPY --from-host <host-path> <guest-path>`.
            fetch_decls.push(ResolvedFetch {
                host_rel: from_resolved,
                guest_rel: to_resolved,
                from_workspace: decl.from_workspace.clone(),
                unconditional: decl.unconditional,
            });
        } else {
            // `COPY --to-host <guest-path> <host-path>`: stored
            // guest-source first for the runner.
            push_decls.push((from_resolved, to_resolved));
        }
    }
    let (fetch_files, fetch_dirs) = resolve_fetch_entries(cx, &fetch_decls)?;
    // Stderr streams live when the step error handle is a shared writer;
    // otherwise the runner returns all stderr bytes in the response.
    let stderr_sink = cx.err_shared();
    let mut transport_env: Vec<(String, String)> = cx
        .env_snapshot()
        .into_iter()
        .filter(|(key, value)| oxdock_process::seed_differs(&cx.state.seed, key, value))
        .collect();
    transport_env.sort();
    let request = RemoteRequest {
        target: target.to_string(),
        script_text,
        fetch_files,
        fetch_dirs,
        push_decls,
        stdin: cx.stdin_pipe.clone(),
        stdout: cx.out_pipe.clone(),
        stderr_sink,
        cancelled: Arc::clone(&cx.state.cancel_token),
        envs: transport_env,
    };
    // Host wins on partition: transport errors fail the step here and no
    // partial guest state is ever applied. The runner applies declared
    // pushes directly against the active filesystem.
    let fs = cx.state.fs.as_ref();
    let response = match runner.run_remote(request, fs) {
        Ok(response) => response,
        // Guest EXIT relays its code: the step fails as a host EXIT with
        // the same code instead of a transport error, so the CLI exits
        // with what the guest asked for. Anything else keeps the
        // transport-failed wrapper.
        Err(err) => match super::exit::exit_code_of_diag(&err) {
            Some(code) => {
                return Err(super::diagnostics::eval_remote_exit_status(target, code)
                    .with_source(Arc::new(err)));
            }
            None => {
                return Err(super::diagnostics::eval_remote_transport_failed(target)
                    .with_source(Arc::new(err)));
            }
        },
    };
    route_stdio(
        cx,
        cx.out_pipe.clone(),
        &response.stdout_bytes,
        &response.stderr_bytes,
    )?;
    Ok(())
}

/// Materialize one declared push symlink under the active root: both the
/// link path and the resolved target route through `GuardedPath`
/// containment, and any escape aborts the session. Relative targets join
/// the link parent; absolute targets must already sit under the root.
/// Existing destinations are replaced through guarded remove plus create,
/// never when the destination is a real directory. Shared by runners
/// (real sessions) and mocks through `&dyn WorkspaceFs`.
pub fn apply_push_symlink(
    fs: &dyn oxdock_fs::WorkspaceFs,
    root: &GuardedPath,
    rel: &str,
    target: &str,
) -> DiagnosticResult<()> {
    // Sanitize at the public boundary (see `apply_push_file`).
    let rel_buf = sanitize_rel(rel)?;
    let rel = rel_buf.as_str();
    refuse_push_link_ancestors(fs, root, rel)?;
    // Idempotent re-push, ordered before any `join`:
    // - no `join(rel)` yet: on the host resolver it would
    //   canonicalize through a planted final symlink (even one
    //   pointing outside the root) and abort before unlinking.
    // - the final slot is removed no-follow (parent+leaf), so
    //   the joins below cannot resolve through the old link.
    let (parent_abs, leaf) = push_parent_and_leaf(root, rel)?;
    fs.remove_link_if_symlink(&parent_abs, &leaf)?;
    // Join-then-guard is the whole verdict: `GuardedPath::join`
    // normalizes `..` lexically and rejects escapes, so chains like
    // `a/b/c/d/../../../../etc/passwd` fail here instead of passing a
    // hand-rolled depth counter.
    let src = if target.starts_with('/') {
        root.join(target)
            .map_err(|err| super::diagnostics::eval_remote_push_target_outside(rel, &err))?
    } else if let Some(parent) = rel.rfind('/') {
        root.join(&format!("{}/{target}", &rel[..parent]))
            .map_err(|err| super::diagnostics::eval_remote_push_target_outside(rel, &err))?
    } else {
        root.join(target)
            .map_err(|err| super::diagnostics::eval_remote_push_target_outside(rel, &err))?
    };
    let dst = root
        .join(rel)
        .map_err(|err| super::diagnostics::eval_remote_push_destination_escapes(rel, &err))?;
    match fs.entry_kind_no_follow(&dst) {
        Ok(EntryKind::Dir) => {
            return Err(super::diagnostics::eval_remote_push_symlink_over_dir(rel));
        }
        Ok(_) => {
            fs.remove_file(&dst)?;
        }
        Err(_) => {}
    }
    if let Some(parent) = parent_rel(rel) {
        let dir = root.join(&parent)?;
        fs.create_dir_all(&dir)?;
    }
    fs.symlink(&src, &dst)?;
    Ok(())
}

/// Refuse a push `rel` whose proper ancestor slots hold symlinks:
/// joining through a planted ancestor link would redirect the
/// write outside the declared destination. Each level is probed
/// no-follow (`read_link` on the running parent plus the part)
/// before advancing, so an in-root symlink ancestor is caught
/// even though `GuardedPath::join` would canonicalize through it;
/// join failures (escapes) propagate instead of being skipped.
fn refuse_push_link_ancestors(
    fs: &dyn oxdock_fs::WorkspaceFs,
    root: &GuardedPath,
    rel: &str,
) -> DiagnosticResult<()> {
    let mut current = root.clone();
    let parts: Vec<&str> = rel.split('/').collect();
    for part in &parts[..parts.len().saturating_sub(1)] {
        if part.is_empty() || *part == "." {
            continue;
        }
        if fs.read_link(&current, part).is_ok() {
            return Err(diag::eval_dispatch_fallback(&format!(
                "push path \"{rel}\" traverses symlink \"{part}\""
            )));
        }
        // Second probe in case a backend answers `read_link`
        // errors for a slot that is in fact a link; a missing slot
        // (entry-kind error) advances the walk lexically, and the
        // create/open that follows still fails loudly there.
        let joined = current.join(part)?;
        if matches!(fs.entry_kind_no_follow(&joined), Ok(EntryKind::Symlink)) {
            return Err(diag::eval_dispatch_fallback(&format!(
                "push path \"{rel}\" traverses symlink \"{part}\""
            )));
        }
        current = joined;
    }
    Ok(())
}

/// Whether the final slot (`parent`/`leaf`) is itself a link.
///
/// - Primary probe: `read_link(parent, leaf)` (no-follow).
/// - Fallback probe: joined `entry_kind_no_follow` reports
///   `Symlink` (dangling links keep a lexical joined guard).
/// - The joined probe alone is untrustworthy: `join`
///   canonicalizes an existing final link onto its target, so
///   an inside-pointing link would probe as the target kind.
fn push_final_slot_is_link(
    fs: &dyn oxdock_fs::WorkspaceFs,
    root: &GuardedPath,
    parent: &GuardedPath,
    leaf: &str,
    rel: &str,
) -> bool {
    if fs.read_link(parent, leaf).is_ok() {
        return true;
    }
    matches!(
        root.join(rel)
            .ok()
            .and_then(|guard| fs.entry_kind_no_follow(&guard).ok()),
        Some(EntryKind::Symlink)
    )
}

/// Split a push `rel` into its parent guard and leaf name for
/// no-follow final-slot probes.
fn push_parent_and_leaf(root: &GuardedPath, rel: &str) -> DiagnosticResult<(GuardedPath, String)> {
    match rel.rsplit_once('/') {
        Some((parent, leaf)) => Ok((root.join(parent)?, leaf.to_string())),
        None => Ok((root.clone(), rel.to_string())),
    }
}

/// Materialize one declared push hard link under the active root.
/// `target_rel` is the already-mapped host path of the member the
/// hard link names (an archive-root-relative member path, unlike a
/// symlink target): the source must already be pushed, which the
/// sender's sorted pack order guarantees (the dedup target streams
/// first). Existing destinations are replaced through guarded
/// remove plus create, never when the destination is a real
/// directory. Shared by runners (real sessions) and mocks through
/// `&dyn WorkspaceFs`.
pub fn apply_push_hardlink(
    fs: &dyn oxdock_fs::WorkspaceFs,
    root: &GuardedPath,
    rel: &str,
    target_rel: &str,
) -> DiagnosticResult<()> {
    // Sanitize both member paths at the public boundary (see
    // `apply_push_file`). No `join` runs until every planted
    // link at the involved slots has been probed or removed:
    // on the host resolver a join canonicalizes through links.
    let rel_buf = sanitize_rel(rel)?;
    let rel = rel_buf.as_str();
    let target_buf = sanitize_rel(target_rel)?;
    let target_rel = target_buf.as_str();
    refuse_push_link_ancestors(fs, root, rel)?;
    refuse_push_link_ancestors(fs, root, target_rel)?;
    // Source final slot must not be a link: the ancestor walk
    // covers proper ancestors only, and a joined source would
    // canonicalize through a final symlink onto its target.
    let (target_parent, target_leaf) = push_parent_and_leaf(root, target_rel)?;
    if push_final_slot_is_link(fs, root, &target_parent, &target_leaf, target_rel) {
        return Err(diag::eval_dispatch_fallback(&format!(
            "hardlink source \"{target_rel}\" is a symlink"
        )));
    }
    let (parent_abs, leaf) = push_parent_and_leaf(root, rel)?;
    // Self-link no-op, decided on sanitized strings (no join yet):
    // - `sanitize_rel` maps `./a/b.txt` and `a/b.txt` to one
    //   spelling, so string equality is path equality here.
    // - Equal strings share the slot probed above: not a link.
    // - Removing `dst` first would delete `src`, so a regular
    //   file already in place returns before the unlink below.
    // - The join here is safe: ancestors verified non-link and
    //   the final slot verified non-link above.
    if rel == target_rel {
        let src = root
            .join(target_rel)
            .map_err(|err| super::diagnostics::eval_remote_push_target_outside(rel, &err))?;
        if matches!(fs.entry_kind_no_follow(&src), Ok(EntryKind::File)) {
            return Ok(());
        }
    }
    // Idempotent re-push: drop a final-slot symlink no-follow,
    // then join so no later operation resolves through it.
    fs.remove_link_if_symlink(&parent_abs, &leaf)?;
    let dst = root
        .join(rel)
        .map_err(|err| super::diagnostics::eval_remote_push_destination_escapes(rel, &err))?;
    let src = root
        .join(target_rel)
        .map_err(|err| super::diagnostics::eval_remote_push_target_outside(rel, &err))?;
    // Replace an existing non-directory destination; a directory
    // destination falls through to `hard_link`, which refuses it.
    if matches!(fs.entry_kind_no_follow(&dst), Ok(kind) if kind != EntryKind::Dir) {
        fs.remove_file(&dst)?;
    }
    if let Some(parent) = parent_rel(rel) {
        let dir = root.join(&parent)?;
        fs.create_dir_all(&dir)?;
    }
    fs.hard_link(&src, &dst)?;
    Ok(())
}
