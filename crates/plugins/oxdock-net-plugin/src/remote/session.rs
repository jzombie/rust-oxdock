//! Sync transport session behind `REMOTE` blocks: any command yielding a
//! bidirectional pipe to an `oxdock --remote-serve` guest (ssh, a local
//! binary, `docker exec -i`, `kubectl exec -i`, `wsl`). Framing and call
//! correlation ride muxio's sync client (`RpcSyncClient`); OxDock
//! owns only its three-method protocol on top. The child stderr stays
//! inherited so transport diagnostics reach host stderr directly.
//!
//! Lifecycle is one block, one process: lazy spawn on block entry, scoped
//! teardown on exit (streams ended, pumps joined, child killed on drop).
//! No pooling, no shared remote workspace. Host wins every failure: any
//! transport error, EOF, digest mismatch, or cancellation fails the step
//! before anything is applied.
//!
//! Wire layout: handshake is one streaming call carrying the hello JSON
//! with the verdict as its single response; exec is one streaming call
//! whose request sections are `[prefixed descriptor+tar][prefixed
//! script][stdin raw until end]` and whose response items are
//! single-tag chunks (`TAG_STDOUT`, `TAG_STDERR`, `TAG_RESULT` +
//! prefixed result, accumulated until the response stream ends).
//! Declared transfers stream straight between disk and wire with O(chunk)
//! memory through spill staging: no transfer size cap exists anywhere.

use crate::diagnostics as net_diag;
use futures_util::StreamExt;
use muxio_core::rpc::RpcRequest;
use muxio_core::rpc::rpc_internals::{RpcStreamEncoder, rpc_trait::RpcEmit};
use muxio_rpc_service_caller::RpcServiceCallerInterface;
use muxio_rpc_service_caller::dynamic_channel::{DynamicChannelType, DynamicReceiver};
use muxio_sync_rpc_client::RpcSyncClient;
use oxdock_core::{RemoteRequest, RemoteResponse, RemoteRunner};
use oxdock_diagnostics::DiagnosticResult;
use oxdock_fs::{GuardedPath, PathResolver, WorkspaceFs};
use oxdock_remote_proto::{channel, methods, types};
use oxdock_utils::{hex_encode, tar};
use sha2::Digest;
use std::io::{Read, Write};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

/// Host identity bundle for the handshake. Built once at CLI startup from
/// the compiled binary plus the engine module table. Module names are
/// data from the registered modules, never a cfg chain, so downstream
/// libraries surface automatically.
#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// Tokenized transport command; `--remote-serve` is appended at spawn.
    pub argv: Vec<String>,
    /// `CARGO_PKG_VERSION` of the host binary, diagnostics only.
    pub oxdock_version: String,
    /// Sorted registered module names, diagnostics only.
    pub modules: Vec<String>,
    /// sha256 over the sorted module table (modules plus function sets):
    /// language-surface identity. Agreement by construction.
    pub module_hash: String,
}

/// Canonical module-table hash: sorted `module::function` entries over
/// sha256. Both ends compute the identical string from their own engine,
/// so any language-surface drift fails the handshake.
pub fn module_hash(entries: &[(String, Vec<String>)]) -> String {
    use sha2::{Digest, Sha256};
    let mut sorted: Vec<(String, Vec<String>)> = entries.to_vec();
    sorted.sort();
    let mut hasher = Sha256::new();
    for (module, mut functions) in sorted {
        functions.sort();
        for function in functions {
            hasher.update(module.as_bytes());
            hasher.update(b"::");
            hasher.update(function.as_bytes());
            hasher.update(b"\n");
        }
    }
    hex_encode(hasher.finalize())
}

type Encoder = RpcStreamEncoder<Box<dyn RpcEmit + Send + Sync>>;

/// One `REMOTE` block execution over a fresh transport process.
pub struct StdioSession {
    config: SessionConfig,
}

impl StdioSession {
    pub fn new(config: SessionConfig) -> Self {
        Self { config }
    }
}

impl RemoteRunner for StdioSession {
    fn run_remote(
        &self,
        request: RemoteRequest,
        fs: &dyn WorkspaceFs,
    ) -> DiagnosticResult<RemoteResponse> {
        if self.config.argv.is_empty() {
            return Err(net_diag::remote_transport_command_empty());
        }
        let mut argv: Vec<&str> = self.config.argv.iter().map(String::as_str).collect();
        let program = argv.remove(0);
        let mut full_args: Vec<&str> = argv;
        full_args.push("--remote-serve");
        let (client, transport) = spawn_transport(program, &full_args, &request.envs)
            .map_err(|err| net_diag::remote_transport_spawn_failed_outer(&err))?;
        let session = MuxioSession::new(client, &request, transport);
        session.run(request, fs, &self.config)
    }
}

/// Spawn the transport process on the transport seed: loader
/// invariants plus extension/terminal defaults plus the `PATH`
/// baseline under the sanitized request envs, never host inherit and
/// never session scratch (transports are infrastructure, not session
/// workloads). The request arrives pre-sanitized against the session
/// seed (seeded scratch/identity values dropped); the transport seed
/// bridges the host profile when the request lacks one, so `ssh` keeps
/// host key discovery. The transport resolves its program through the
/// staged `PATH` like any `RUN` child. Child stderr stays inherited so
/// transport diagnostics reach host stderr directly, matching the
/// previous muxio spawn shape.
/// The returned child stays owned by the session and is killed in
/// teardown, preserving the lazy-spawn/scoped-teardown lifecycle.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn spawn_transport(
    program: &str,
    args: &[&str],
    envs: &[(String, String)],
) -> DiagnosticResult<(Arc<RpcSyncClient>, std::process::Child)> {
    let mut staged = oxdock_process::seed_transport();
    for (key, value) in envs {
        // De-duplicate casing variants before inserting, so the map
        // never carries two spellings of one name into dispatch.
        staged.retain(|k, _| !oxdock_process::names_eq(k, key));
        staged.insert(key.clone(), value.clone());
    }
    // Same unified pre-flight as every `RUN` child, one shared
    // implementation so the diagnostics cannot drift per call site.
    oxdock_process::check_spawn_anchors(program, &staged, false)?;
    let mut child = std::process::Command::new(program);
    child
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit());
    child.env_clear();
    child.envs(&staged);
    let mut child = child
        .spawn()
        .map_err(|err| net_diag::remote_transport_spawn_failed(&err))?;
    let stdin: std::process::ChildStdin = child
        .stdin
        .take()
        .ok_or_else(|| net_diag::remote_transport_stdio_missing("stdin"))?;
    let stdout: std::process::ChildStdout = child
        .stdout
        .take()
        .ok_or_else(|| net_diag::remote_transport_stdio_missing("stdout"))?;
    let client = RpcSyncClient::new(Box::new(stdout), Box::new(stdin));
    Ok((client, child))
}

/// Counter for unique spill names within one session: `create_spill_file`
/// fails when the name exists, so every stage gets its own. Native only:
/// under Miri the session stages to memory and never spills.
#[cfg(not(miri))]
static SPILL_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Live session driver: muxio streaming calls plus a stdin pump thread on
/// the calling thread. Dropping the client kills the transport on every
/// exit path, including early bail.
struct MuxioSession {
    client: Arc<RpcSyncClient>,
    cancelled: Arc<AtomicBool>,
    dead: Arc<AtomicBool>,
    stdin_pump: Option<std::thread::JoinHandle<()>>,
    /// Stdin backend feeding the pump: cancelled at teardown so the
    /// pump's blocking read ends without a tick.
    stdin_backend: Option<Arc<oxdock_pipe::PipeInner>>,
    stdout_backend: Option<Arc<oxdock_pipe::PipeInner>>,
    stderr_sink: Option<oxdock_process::SharedOutput>,
    stdout_accum: Vec<u8>,
    stdout_hash: sha2::Sha256,
    stderr_accum: Vec<u8>,
    /// Staged push tarball: result-section bytes stream here with an
    /// incremental hash, so no result size ever sits fully in memory.
    result_stage: Option<oxdock_core::TransferStage>,
    result_hash: Option<sha2::Sha256>,
    result_json: Option<Vec<u8>>,
    result_head: Vec<u8>,
    /// Owned transport child behind the muxio client: killed explicitly in
    /// teardown since `std` children (unlike the previous muxio-owned one)
    /// do not die on drop.
    #[allow(clippy::disallowed_types)]
    transport: Option<std::process::Child>,
}

impl MuxioSession {
    #[allow(clippy::disallowed_types)]
    fn new(
        client: Arc<RpcSyncClient>,
        request: &RemoteRequest,
        transport: std::process::Child,
    ) -> Self {
        Self {
            client,
            cancelled: Arc::clone(&request.cancelled),
            dead: Arc::new(AtomicBool::new(false)),
            stdin_pump: None,
            stdin_backend: None,
            stdout_backend: request.stdout.clone(),
            stderr_sink: request.stderr_sink.clone(),
            stdout_accum: Vec::new(),
            stdout_hash: sha2::Sha256::new(),
            stderr_accum: Vec::new(),
            result_stage: None,
            result_hash: None,
            result_json: None,
            result_head: Vec::new(),
            transport: Some(transport),
        }
    }

    fn check_cancelled(&self) -> DiagnosticResult<()> {
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(net_diag::remote_block_cancelled());
        }
        Ok(())
    }

    /// One streaming call: open, write the full payload, end, and collect
    /// every response item until the response stream ends.
    fn roundtrip(&self, method_id: u64, payload: &[u8]) -> DiagnosticResult<Vec<Vec<u8>>> {
        let request = RpcRequest {
            rpc_method_id: method_id,
            rpc_param_bytes: None,
            rpc_prebuffered_payload_bytes: None,
            is_finalized: false,
        };
        let (mut encoder, receiver) = futures_executor::block_on(
            self.client
                .call_rpc_streaming(request, DynamicChannelType::Unbounded),
        )
        .map_err(|err| {
            let inner = net_diag::from_anyhow(err.into());
            net_diag::remote_streaming_call_failed(&inner)
        })?;
        write_all(&mut encoder, payload)?;
        encoder.end_stream().map_err(|err| {
            let inner = net_diag::from_anyhow(err.into());
            net_diag::remote_end_stream_failed(&inner)
        })?;
        let mut items = Vec::new();
        let mut receiver = receiver;
        while let Some(item) = futures_executor::block_on(receiver.next()) {
            items.push(item.map_err(|err| {
                let inner = net_diag::from_anyhow(err.into());
                net_diag::remote_response_item_failed(&inner)
            })?);
        }
        Ok(items)
    }

    /// Open a streaming call for incremental writes (exec, stdin pump).
    /// The caller owns chunking, ending, and response collection.
    fn open_stream(
        &self,
        method_id: u64,
    ) -> DiagnosticResult<(Arc<Mutex<Encoder>>, DynamicReceiver)> {
        let request = RpcRequest {
            rpc_method_id: method_id,
            rpc_param_bytes: None,
            rpc_prebuffered_payload_bytes: None,
            is_finalized: false,
        };
        let (encoder, receiver) = futures_executor::block_on(
            self.client
                .call_rpc_streaming(request, DynamicChannelType::Unbounded),
        )
        .map_err(|err| {
            let inner = net_diag::from_anyhow(err.into());
            net_diag::remote_streaming_call_failed(&inner)
        })?;
        Ok((Arc::new(Mutex::new(encoder)), receiver))
    }

    fn route_stdout(&mut self, bytes: &[u8]) -> DiagnosticResult<()> {
        use sha2::Digest;
        self.stdout_hash.update(bytes);
        if let Some(backend) = &self.stdout_backend {
            let writer = backend.writer_handle();
            if let Ok(mut guard) = writer.lock() {
                guard
                    .write_all(bytes)
                    .map_err(|err| net_diag::remote_stdout_route_failed(&err))?;
                guard
                    .flush()
                    .map_err(|err| net_diag::remote_stdout_route_failed(&err))?;
            }
        } else {
            self.stdout_accum.extend_from_slice(bytes);
        }
        Ok(())
    }

    fn route_stderr(&mut self, bytes: &[u8]) -> DiagnosticResult<()> {
        // Stderr streams live when the step error handle is a shared
        // writer; otherwise it accumulates for the response return.
        if let Some(sink) = &self.stderr_sink {
            if let Ok(mut guard) = sink.lock() {
                guard
                    .write_all(bytes)
                    .map_err(|err| net_diag::remote_stderr_route_failed(&err))?;
                guard
                    .flush()
                    .map_err(|err| net_diag::remote_stderr_route_failed(&err))?;
            }
        } else {
            self.stderr_accum.extend_from_slice(bytes);
        }
        Ok(())
    }

    fn on_response_item(&mut self, item: &[u8]) -> DiagnosticResult<()> {
        if item.is_empty() {
            return Ok(());
        }
        match item[0] {
            tag if tag == channel::TAG_STDOUT => self.route_stdout(&item[1..]),
            tag if tag == channel::TAG_STDERR => self.route_stderr(&item[1..]),
            tag if tag == channel::TAG_RESULT => self.route_result(&item[1..]),
            tag => Err(net_diag::remote_unknown_response_tag(tag)),
        }
    }

    /// Route result-section bytes: the prefixed result JSON parses once
    /// its frame completes; tar bytes stream straight into the staged
    /// spill with an incremental hash. The stage is created up front in
    /// `run_inner`, so absence here is a bug.
    fn route_result(&mut self, bytes: &[u8]) -> DiagnosticResult<()> {
        if self.result_json.is_none() {
            self.result_head.extend_from_slice(bytes);
            if let Some((json, rest)) = channel::split_prefixed(&self.result_head) {
                self.result_json = Some(json.to_vec());
                let rest = rest.to_vec();
                self.result_head.clear();
                if !rest.is_empty() {
                    self.write_result_tar(&rest)?;
                }
            }
            return Ok(());
        }
        self.write_result_tar(bytes)
    }

    fn write_result_tar(&mut self, bytes: &[u8]) -> DiagnosticResult<()> {
        use sha2::Digest;
        let Some(stage) = self.result_stage.as_mut() else {
            return Err(net_diag::remote_result_no_staged_tarball());
        };
        stage
            .write_all(bytes)
            .map_err(|err| net_diag::remote_result_stage_write_failed(&err))?;
        if let Some(hash) = self.result_hash.as_mut() {
            hash.update(bytes);
        }
        Ok(())
    }

    fn spawn_stdin_pump(
        &mut self,
        backend: Arc<oxdock_pipe::PipeInner>,
        encoder: Arc<Mutex<Encoder>>,
    ) {
        let cancelled = Arc::clone(&self.cancelled);
        let dead = Arc::clone(&self.dead);
        let reader = backend.reader_handle();
        self.stdin_backend = Some(backend);
        let pump = std::thread::Builder::new()
            .name("oxdock-remote-stdin-pump".to_string())
            .spawn(move || {
                let mut buf = [0u8; 65536];
                loop {
                    if cancelled.load(Ordering::SeqCst) || dead.load(Ordering::SeqCst) {
                        break;
                    }
                    // Blocking read, no backstop: teardown cancels the
                    // backend, which ends the wait as EOF.
                    match oxdock_process::read_pump_chunk(&reader, &mut buf) {
                        Ok(0) => {
                            // EOF: writers detached. End the guest stdin.
                            let _ = encoder
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner())
                                .end_stream();
                            break;
                        }
                        Ok(n) => {
                            let done = encoder
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner())
                                .write_bytes(&buf[..n])
                                .is_err();
                            if done {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        if let Ok(pump) = pump {
            self.stdin_pump = Some(pump);
        }
    }

    /// Stage declared fetch entries to a spill tarball, streaming file
    /// content straight from disk with O(chunk) memory. Returns the spill
    /// (rewound for reading), its sha, byte length, and descriptor.
    fn stage_fetch(
        request: &RemoteRequest,
        fs: &dyn WorkspaceFs,
        scratch: &TransferScratch,
    ) -> DiagnosticResult<(
        oxdock_core::TransferStage,
        String,
        u64,
        types::TarDescriptor,
    )> {
        let mut entries: Vec<(String, u64, Box<dyn Read + Send>)> = Vec::new();
        for (guest_rel, host_path) in &request.fetch_files {
            let len = fs
                .metadata(host_path)
                .map_err(|err| {
                    net_diag::remote_fetch_source_unreadable(&host_path.display(), &err)
                })?
                .len();
            entries.push((
                guest_rel.clone(),
                len,
                fs.open_read(host_path)? as Box<dyn Read + Send>,
            ));
        }
        let mut stage = scratch.stage("fetch.tar.gz")?;
        let mut hashing = tar::HashingWriter::new(&mut stage);
        let count = tar::pack_to(&mut hashing, &mut entries, &request.fetch_dirs)?;
        hashing
            .flush()
            .map_err(|err| net_diag::remote_result_stage_write_failed(&err))?;
        drop(hashing);
        stage.rewind()?;
        let (sha, len) = scratch.hash_and_len(&mut stage)?;
        stage.rewind()?;
        Ok((
            stage,
            sha,
            len,
            types::TarDescriptor {
                sha256: String::new(),
                entry_count: count,
                tar_len: len,
            },
        ))
    }

    fn run(
        mut self,
        request: RemoteRequest,
        fs: &dyn WorkspaceFs,
        config: &SessionConfig,
    ) -> DiagnosticResult<RemoteResponse> {
        let outcome = self.run_inner(&request, fs, config);
        // Scoped teardown on every path: cancel the stdin backend so
        // its blocking read ends, stop the stdin pump, join it, then
        // kill the owned transport child. Dropping the client alone
        // no longer kills anything since the child is self-spawned.
        self.dead.store(true, Ordering::SeqCst);
        if let Some(backend) = self.stdin_backend.take() {
            backend.cancel();
        }
        if let Some(pump) = self.stdin_pump.take() {
            let _ = pump.join();
        }
        if let Some(mut transport) = self.transport.take() {
            let _ = transport.kill();
            let _ = transport.wait();
        }
        outcome
    }

    #[allow(clippy::too_many_lines)]
    fn run_inner(
        &mut self,
        request: &RemoteRequest,
        fs: &dyn WorkspaceFs,
        config: &SessionConfig,
    ) -> DiagnosticResult<RemoteResponse> {
        // Handshake first: hello out, verdict back, verified before any
        // script byte ships.
        let hello = types::HandshakeHello {
            proto_digest: oxdock_remote_proto::PROTO_DIGEST.to_string(),
            oxdock_version: config.oxdock_version.clone(),
            modules: config.modules.clone(),
            module_hash: config.module_hash.clone(),
        };
        let hello_bytes =
            serde_json::to_vec(&hello).map_err(|err| net_diag::remote_hello_encode_failed(&err))?;
        let mut verdict_bytes = Vec::new();
        for item in self.roundtrip(methods::HANDSHAKE, &hello_bytes)? {
            verdict_bytes.extend_from_slice(&item);
        }
        let verdict: types::HandshakeVerdict = serde_json::from_slice(&verdict_bytes)
            .map_err(|err| net_diag::remote_verdict_decode_failed(&err))?;
        if !verdict.accepted {
            return Err(net_diag::remote_handshake_rejected(
                &request.target,
                verdict.error.as_deref(),
            ));
        }
        if verdict.proto_digest != *oxdock_remote_proto::PROTO_DIGEST {
            return Err(net_diag::remote_proto_digest_mismatch(
                &request.target,
                oxdock_remote_proto::PROTO_DIGEST.as_str(),
                &verdict.proto_digest,
            ));
        }
        if verdict.module_hash != config.module_hash {
            return Err(net_diag::remote_language_mismatch(
                &request.target,
                &config.module_hash,
                &verdict.module_hash,
            ));
        }

        // Declared fetch in: stage to spill, then stream the staged
        // tarball in chunks inside the exec request sections.
        let scratch = TransferScratch::new()?;
        let (mut fetch_stage, fetch_sha, _fetch_len, mut descriptor) =
            Self::stage_fetch(request, fs, &scratch)?;
        descriptor.sha256.clone_from(&fetch_sha);
        let descriptor_json = serde_json::to_vec(&descriptor)
            .map_err(|err| net_diag::remote_fetch_descriptor_encode_failed(&err))?;

        // Exec call: fetch section, script section, then live stdin.
        let (encoder, receiver) = self.open_stream(methods::EXEC)?;
        {
            let mut guard = encoder.lock().unwrap_or_else(|poison| poison.into_inner());
            // Fetch section: prefixed descriptor, then tar_len raw bytes
            // streamed from spill.
            let mut frame = channel::pack_prefixed(&descriptor_json, &[]);
            // Descriptor carries tar_len; tar bytes follow raw.
            write_all(&mut guard, &frame)?;
            let mut chunk = [0u8; 65536];
            loop {
                let n = fetch_stage
                    .read(&mut chunk)
                    .map_err(|err| net_diag::remote_fetch_stage_read_failed(&err))?;
                if n == 0 {
                    break;
                }
                write_all(&mut guard, &chunk[..n])?;
            }
            // Script section: prefixed bytes.
            frame = channel::pack_bytes(request.script_text.as_bytes());
            write_all(&mut guard, &frame)?;
        }
        match &request.stdin {
            Some(backend) => self.spawn_stdin_pump(Arc::clone(backend), Arc::clone(&encoder)),
            None => {
                // No stdin: end the request stream now (script section is
                // the last structural part; the guest treats stream end as
                // stdin EOF).
                encoder
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .end_stream()
                    .map_err(|err| {
                        let inner = net_diag::from_anyhow(err.into());
                        net_diag::remote_stdin_end_failed(&inner)
                    })?;
            }
        }

        // Response loop on the calling thread; cancellation is supervised
        // between items by run(). The result stage is created up front so
        // result bytes stream straight to spill from the first item.
        let result_scratch = TransferScratch::new()?;
        let result_stage = result_scratch.stage("push.tar.gz")?;
        self.result_stage = Some(result_stage);
        self.result_hash = Some(sha2::Sha256::new());
        let mut receiver = receiver;
        loop {
            self.check_cancelled()?;
            let next = futures_executor::block_on(receiver.next());
            match next {
                Some(Ok(item)) => self.on_response_item(&item)?,
                Some(Err(err)) => {
                    let inner = net_diag::from_anyhow(err.into());
                    return Err(net_diag::remote_response_failed(&inner));
                }
                None => {
                    return self.finish_exec(request, fs, result_scratch);
                }
            }
        }
    }

    /// Assemble the response once the response stream ends: parse the
    /// result JSON, verify echo hashes, then verify the staged push
    /// tarball hash and stream-apply it straight to the host filesystem.
    /// The tarball never sits fully in memory: it rode the spill from
    /// the first result item.
    fn finish_exec(
        &mut self,
        request: &RemoteRequest,
        fs: &dyn WorkspaceFs,
        _result_scratch: TransferScratch,
    ) -> DiagnosticResult<RemoteResponse> {
        let Some(result_json) = self.result_json.take() else {
            return Err(net_diag::remote_no_result_frame(&request.target));
        };
        let result: types::ExecResult = serde_json::from_slice(&result_json)
            .map_err(|err| net_diag::remote_result_decode_failed(&err))?;
        if !result.ok {
            // Guest EXIT relays its code as a typed request so the host
            // re-raises it as its own EXIT (see `run_remote_block`); every
            // other guest failure keeps the plain message.
            if let Some(code) = result.exit_code {
                return Err(net_diag::remote_target_exit_status(&request.target, code)
                    .with_source(Arc::new(oxdock_core::ExitRequest::new(code))));
            }
            return Err(net_diag::remote_target_failed(
                &request.target,
                result.error.as_deref(),
            ));
        }
        // End-to-end integrity over the bytes each side actually saw.
        let script_hash = oxdock_utils::sha256_hex(request.script_text.as_bytes());
        if result.script_sha256 != script_hash {
            return Err(net_diag::remote_script_sha_mismatch(&request.target));
        }
        let stdout_hash = {
            use sha2::Digest;
            let digest = std::mem::replace(&mut self.stdout_hash, sha2::Sha256::new());
            hex_encode(digest.finalize())
        };
        if result.stdout_sha256 != stdout_hash {
            return Err(net_diag::remote_stdout_sha_mismatch(&request.target));
        }
        let Some(mut stage) = self.result_stage.take() else {
            return Err(net_diag::remote_no_result_tarball(&request.target));
        };
        let result_hash = self.result_hash.take().map(|hasher| {
            use sha2::Digest;
            hex_encode(hasher.finalize())
        });
        if result_hash.as_deref() != Some(result.result_tar_sha256.as_str()) {
            return Err(net_diag::remote_push_tarball_sha_mismatch(&request.target));
        }
        stage.rewind()?;
        Self::apply_push_tar(request, fs, &mut stage)?;
        // Bytes returned when no backend streams them; empty otherwise
        // (core appends these to whatever the backend already received).
        let stdout_bytes = if self.stdout_backend.is_some() {
            Vec::new()
        } else {
            std::mem::take(&mut self.stdout_accum)
        };
        Ok(RemoteResponse {
            stdout_bytes,
            stderr_bytes: std::mem::take(&mut self.stderr_accum),
        })
    }

    /// Apply a staged push tarball against the host active root: entries
    /// map through the declared pairs (exact file or directory prefix),
    /// and undeclared guest paths abort the session.
    fn apply_push_tar(
        request: &RemoteRequest,
        fs: &dyn WorkspaceFs,
        stage: &mut oxdock_core::TransferStage,
    ) -> DiagnosticResult<()> {
        let root = fs.root().clone();
        tar::unpack_from(stage, &mut |entry| match entry {
            tar::StreamedEntry::Dir { path, .. } => {
                let host_rel = map_push_path(&request.push_decls, &path).ok_or_else(|| {
                    anyhow::Error::from(net_diag::remote_undeclared_path(&request.target, &path))
                })?;
                oxdock_core::apply_push_dir(fs, &root, &host_rel).map_err(anyhow::Error::from)
            }
            tar::StreamedEntry::File { path, reader, .. } => {
                let host_rel = map_push_path(&request.push_decls, &path).ok_or_else(|| {
                    anyhow::Error::from(net_diag::remote_undeclared_path(&request.target, &path))
                })?;
                // Entry bytes stream straight into place: apply_push_file
                // pumps O(chunk) itself, so no staging sits between the
                // archive driver and disk.
                oxdock_core::apply_push_file(fs, &root, &host_rel, reader)
                    .map_err(anyhow::Error::from)
            }
            tar::StreamedEntry::Symlink { path, target } => {
                let host_rel = map_push_path(&request.push_decls, &path).ok_or_else(|| {
                    anyhow::Error::from(net_diag::remote_undeclared_path(&request.target, &path))
                })?;
                oxdock_core::apply_push_symlink(fs, &root, &host_rel, &target)
                    .map_err(anyhow::Error::from)
            }
            tar::StreamedEntry::Hardlink { path, target } => {
                // A hardlink target is an archive-root-relative
                // member path (not link-parent-relative like a
                // symlink target), so it maps through the push
                // declarations on its own before linking.
                let host_rel = map_push_path(&request.push_decls, &path).ok_or_else(|| {
                    anyhow::Error::from(net_diag::remote_undeclared_path(&request.target, &path))
                })?;
                let host_target = map_push_path(&request.push_decls, &target).ok_or_else(|| {
                    anyhow::Error::from(net_diag::remote_undeclared_path(&request.target, &target))
                })?;
                oxdock_core::apply_push_hardlink(fs, &root, &host_rel, &host_target)
                    .map_err(anyhow::Error::from)
            }
        })?;
        Ok(())
    }
}

/// Scratch space for one transfer tarball: a guarded tempdir plus resolver
/// for spill staging. Dropped (directory removed) when the transfer ends.
struct TransferScratch {
    _temp: GuardedPath,
    _tempdir: oxdock_fs::GuardedTempDir,
    // Spill staging only; unread under Miri, where sessions stage to
    // memory. Underscored like the other lifetime-held fields.
    _resolver: PathResolver,
}

impl TransferScratch {
    fn new() -> DiagnosticResult<Self> {
        let tempdir = GuardedPath::tempdir()
            .map_err(|err| net_diag::remote_transfer_scratch_tempdir_failed(&err))?;
        let root = tempdir.as_guarded_path().clone();
        let resolver = PathResolver::new(root.root(), root.root())?;
        Ok(Self {
            _temp: root,
            _tempdir: tempdir,
            _resolver: resolver,
        })
    }

    fn stage(&self, name: &str) -> DiagnosticResult<oxdock_core::TransferStage> {
        // Memory-backed under Miri: transports never run there (no process
        // spawning), so the spill path is unreachable; this exists only so
        // the session compiles under `--cfg miri`.
        #[cfg(miri)]
        {
            let _ = name;
            Ok(oxdock_core::TransferStage::new_mem())
        }
        #[cfg(not(miri))]
        {
            oxdock_core::TransferStage::new_spill(
                &self._resolver,
                &self._temp,
                &format!("{}-{}", next_spill_id(), name),
            )
        }
    }

    fn hash_and_len(
        &self,
        stage: &mut oxdock_core::TransferStage,
    ) -> DiagnosticResult<(String, u64)> {
        oxdock_utils::hash_stream(&mut *stage)
            .map_err(|err| net_diag::remote_stage_hash_failed(&err))
    }
}

#[cfg(not(miri))]
fn next_spill_id() -> u64 {
    SPILL_COUNTER.fetch_add(1, Ordering::SeqCst)
}

/// Write a full payload through a muxio encoder. `write_bytes` buffers
/// internally and reports emitted (not consumed) bytes, so one call
/// takes everything and `flush` pushes the remainder as a final frame.
fn write_all(encoder: &mut Encoder, bytes: &[u8]) -> DiagnosticResult<()> {
    encoder.write_bytes(bytes).map_err(|err| {
        let inner = net_diag::from_anyhow(err.into());
        net_diag::remote_stream_write_failed(&inner)
    })?;
    encoder.flush().map_err(|err| {
        let inner = net_diag::from_anyhow(err.into());
        net_diag::remote_stream_flush_failed(&inner)
    })?;
    Ok(())
}

/// Map one guest-source path from a push tarball to its declared host
/// destination: exact file match, or directory-prefix fan-out. `None`
/// means the guest sent an undeclared path. Both sides normalize leading
/// `./` first: declarations may spell `./out.txt` while tar entries
/// arrive canonicalized as `out.txt`.
fn map_push_path(decls: &[(String, String)], guest_path: &str) -> Option<String> {
    let guest_path = normalize_push_path(guest_path);
    for (guest_src, host_dst) in decls {
        let guest_src = normalize_push_path(guest_src);
        if guest_path == guest_src {
            return Some(host_dst.clone());
        }
        if let Some(rest) = guest_path.strip_prefix(guest_src.as_str())
            && rest.starts_with('/')
        {
            return Some(format!("{host_dst}{rest}"));
        }
    }
    None
}

fn normalize_push_path(path: &str) -> String {
    let mut rest = path;
    while let Some(stripped) = rest.strip_prefix("./") {
        rest = stripped;
    }
    rest.to_string()
}
