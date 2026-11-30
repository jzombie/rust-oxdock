//! In-process mock REMOTE transport session, shared by the
//! `ast_commands` fixture runner and the docs-conformance fence runner.
//!
//! Sealed guest execution on a temp workspace with the same engine and
//! parser the host uses: empty staging plus declared fetches in,
//! declared pushes plus stdio bytes out, nothing else crosses. Mirrors
//! the mock in oxdock-core's remote integration tests.

use anyhow::{Result, anyhow};
use oxdock_core::{Engine, ExecIo, RemoteRequest, RemoteResponse, RemoteRunner};
use oxdock_diagnostics::{Diagnostic, DiagnosticResult};
use oxdock_fs::{GuardedPath, PathResolver, WorkspaceFs};
use std::sync::{Arc, Mutex};

/// Test-only failure owner: the mock is harness code (out of scope for
/// prod dep closure), so internal helpers stay `anyhow` and convert at
/// the single trait boundary with the full chain inlined. One key
/// covers every mock failure mode; the message carries `{err:#}` so
/// transport-context assertions keep passing. Guest EXIT codes ride
/// typed (`ExitRequest` as source) instead of flattening into text,
/// so the host `exit_status` wrapper keys off them exactly like the
/// production session relay.
fn mock_failed(err: anyhow::Error) -> Diagnostic {
    // Single owner for the code lookup is `exit_code_of_diag`
    // (Diagnostic-side): this anyhow chain can only carry a code
    // via a wrapped guest Diagnostic (guest EXIT relays through
    // `Error::from(diag)`), so reclaim the first keyed payload
    // in-chain and reuse the Diagnostic owner.
    let code = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<Diagnostic>())
        .and_then(oxdock_core::exit_code_of_diag);
    let mut diag = Diagnostic::new(
        "test.remote.mock_failed",
        format!("{err:#}"),
        Diagnostic::make_fields(&[]),
    );
    if let Some(code) = code {
        diag = diag.with_source(Arc::new(oxdock_core::ExitRequest::new(code)));
    }
    diag
}

/// In-process stand-in for a REMOTE transport session: sealed guest
/// execution on a temp workspace with the same engine and parser the host
/// uses. Bound per target by harness configuration (`mock_remote`).
pub struct MockRemoteRunner;

impl MockRemoteRunner {
    fn drain_backend(backend: &std::sync::Arc<oxdock_pipe::PipeInner>) -> Result<Vec<u8>> {
        // EOF-driven: the guest stdin ends when its writers detach,
        // the same rule the real transport pump enforces. No quiet
        // timeout: stopping early on a lull would lose late bytes.
        let reader = backend.reader_handle();
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let count = reader
                .lock()
                .map_err(|_| anyhow!("mock stdin lock poisoned"))?
                .read(&mut buf)?;
            if count == 0 {
                break;
            }
            out.extend_from_slice(&buf[..count]);
        }
        Ok(out)
    }

    fn seed(
        fs: &dyn WorkspaceFs,
        root: &GuardedPath,
        files: &[(String, GuardedPath)],
        dirs: &[String],
    ) -> Result<()> {
        use std::io::{Read, Write};
        let resolver = PathResolver::new(root.root(), root.root())?;
        for dir in dirs {
            if dir.is_empty() {
                continue;
            }
            resolver.create_dir_all(&root.join(dir)?)?;
        }
        for (rel, host_path) in files {
            if let Some(idx) = rel.rfind('/') {
                resolver.create_dir_all(&root.join(&rel[..idx])?)?;
            }
            let mut reader = fs.open_read(host_path)?;
            let mut writer = resolver.open_write(&root.join(rel)?)?;
            let mut buf = [0u8; 65536];
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                writer.write_all(&buf[..n])?;
            }
            writer.flush()?;
        }
        Ok(())
    }

    fn copy_back(
        fs: &dyn WorkspaceFs,
        host_root: &GuardedPath,
        guest_resolver: &PathResolver,
        guest_root: &GuardedPath,
        guest_src: &str,
        host_dst: &str,
    ) -> Result<()> {
        use std::io::{Read, Write};
        let src = guest_root
            .join(guest_src)
            .map_err(|err| anyhow!("guest push source {guest_src:?} escapes staging: {err:#}"))?;
        let dst = host_root.join(host_dst).map_err(|err| {
            anyhow!("push destination {host_dst:?} escapes the workspace: {err:#}")
        })?;
        if let Some(idx) = host_dst.rfind('/') {
            let dir = host_root.join(&host_dst[..idx])?;
            fs.create_dir_all(&dir)?;
        }
        let mut reader = guest_resolver
            .open_read(&src)
            .map_err(|err| anyhow!("guest push source {guest_src:?} unreadable: {err:#}"))?;
        let mut writer = fs.open_write(&dst)?;
        let mut buf = [0u8; 65536];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
        }
        writer.flush()?;
        Ok(())
    }

    fn copy_dir_back(
        fs: &dyn WorkspaceFs,
        host_root: &GuardedPath,
        guest_resolver: &PathResolver,
        guest_root: &GuardedPath,
        guest_src: &str,
        host_dst: &str,
    ) -> Result<()> {
        let mut stack = vec![(guest_src.to_string(), host_dst.to_string())];
        while let Some((guest_rel, host_rel)) = stack.pop() {
            let host_dir = host_root.join(&host_rel).map_err(|err| {
                anyhow!("push destination {host_rel:?} escapes the workspace: {err:#}")
            })?;
            fs.create_dir_all(&host_dir)?;
            let guest_dir = guest_root.join(&guest_rel).map_err(|err| {
                anyhow!("guest push source {guest_rel:?} escapes staging: {err:#}")
            })?;
            let mut entries = guest_resolver.read_dir_entries(&guest_dir)?;
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let name = entry.file_name().to_string_lossy().to_string();
                let child_guest_rel = format!("{guest_rel}/{name}");
                let child_host_rel = format!("{host_rel}/{name}");
                let child = guest_dir.join(&name)?;
                match guest_resolver.entry_kind(&child)? {
                    oxdock_fs::EntryKind::Dir => {
                        stack.push((child_guest_rel, child_host_rel));
                    }
                    _ => {
                        Self::copy_back(
                            fs,
                            host_root,
                            guest_resolver,
                            guest_root,
                            &child_guest_rel,
                            &child_host_rel,
                        )?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl RemoteRunner for MockRemoteRunner {
    fn run_remote(
        &self,
        request: RemoteRequest,
        fs: &dyn WorkspaceFs,
    ) -> DiagnosticResult<RemoteResponse> {
        let stdin_bytes = match &request.stdin {
            Some(backend) => Self::drain_backend(backend).map_err(mock_failed)?,
            None => Vec::new(),
        };
        let temp = GuardedPath::tempdir()?;
        let root = temp.as_guarded_path().clone();
        Self::seed(fs, &root, &request.fetch_files, &request.fetch_dirs).map_err(mock_failed)?;

        let stdout_sink: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let stderr_sink: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let mut io = ExecIo::new();
        io.set_stdin(Some(Arc::new(Mutex::new(std::io::Cursor::new(
            stdin_bytes,
        )))));
        io.set_stdout(Some(stdout_sink.clone()));
        io.set_stderr(Some(stderr_sink.clone()));
        io.set_remote_guest(true);
        Engine::new()
            .with_io(io)
            .run_script(&root, &request.script_text)
            .map_err(|diag| mock_failed(anyhow::Error::from(diag)))?;

        let guest_resolver = PathResolver::new(root.root(), root.root())?;
        let host_root = fs.root().clone();
        for (guest_src, host_dst) in &request.push_decls {
            let src = root.join(guest_src).map_err(|err| {
                mock_failed(anyhow!(
                    "guest push source {guest_src:?} escapes staging: {err:#}"
                ))
            })?;
            let kind = guest_resolver.entry_kind(&src).map_err(|err| {
                mock_failed(anyhow!("guest push source {guest_src:?} missing: {err:#}"))
            })?;
            match kind {
                oxdock_fs::EntryKind::Dir => {
                    Self::copy_dir_back(
                        fs,
                        &host_root,
                        &guest_resolver,
                        &root,
                        guest_src,
                        host_dst,
                    )
                    .map_err(mock_failed)?;
                }
                _ => {
                    Self::copy_back(fs, &host_root, &guest_resolver, &root, guest_src, host_dst)
                        .map_err(mock_failed)?;
                }
            }
        }
        let stdout_bytes = stdout_sink.lock().unwrap().clone();
        let stderr_bytes = stderr_sink.lock().unwrap().clone();
        Ok(RemoteResponse {
            stdout_bytes,
            stderr_bytes,
        })
    }
}
