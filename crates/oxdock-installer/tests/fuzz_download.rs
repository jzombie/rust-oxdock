#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

mod common;

use oxdock_installer::{InstallerConfig, Variant};
use proptest::prelude::*;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

static FUZZ_TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn unique_fuzz_tmp(tag: &str) -> PathBuf {
    let n = FUZZ_TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("oxdock-fuzz-{tag}-{}-{n}", std::process::id()))
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self(path)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------
// Canonical hardened blocks (must match templates byte-for-byte once landed)
// ---------------------------------------------------------------------------

const SH_TIMEOUT_SNIPPET: &str = r#"
DOWNLOAD_TIMEOUT="${INSTALL_DOWNLOAD_TIMEOUT:-60}"
case "$DOWNLOAD_TIMEOUT" in
  ''|*[!0-9]*|???????*)
    echo "invalid INSTALL_DOWNLOAD_TIMEOUT '$DOWNLOAD_TIMEOUT': want integer seconds in 1..86400" >&2
    exit 1
    ;;
esac
if [ "$DOWNLOAD_TIMEOUT" -lt 1 ] || [ "$DOWNLOAD_TIMEOUT" -gt 86400 ]; then
  echo "invalid INSTALL_DOWNLOAD_TIMEOUT '$DOWNLOAD_TIMEOUT': want integer seconds in 1..86400" >&2
  exit 1
fi
"#;

const PS_TIMEOUT_SNIPPET: &str = r#"
$DownloadTimeoutSec = 60
if (-not [string]::IsNullOrEmpty($env:INSTALL_DOWNLOAD_TIMEOUT)) {
  if ($env:INSTALL_DOWNLOAD_TIMEOUT -notmatch '\A[0-9]{1,6}\z') {
    throw "invalid INSTALL_DOWNLOAD_TIMEOUT '$env:INSTALL_DOWNLOAD_TIMEOUT': want integer seconds in 1..86400"
  }
  $parsedTimeout = 0
  if (-not [int]::TryParse($env:INSTALL_DOWNLOAD_TIMEOUT, [ref]$parsedTimeout) -or $parsedTimeout -lt 1 -or $parsedTimeout -gt 86400) {
    throw "invalid INSTALL_DOWNLOAD_TIMEOUT '$env:INSTALL_DOWNLOAD_TIMEOUT': want integer seconds in 1..86400"
  }
  $DownloadTimeoutSec = $parsedTimeout
}
"#;

const SH_SUMS_SNIPPET: &str = r#"
guard_rc=0
expected="$(awk 'BEGIN { a = ENVIRON["ASSET"]; n = 0 } { line = $0; sub(/\r$/, "", line); if (line == "") next; if (!match(line, /^[0-9A-Fa-f]+[ \t]+/)) next; found = substr(line, 1, RLENGTH); sub(/[ \t]+$/, "", found); rest = substr(line, RLENGTH + 1); if (rest == a || rest == "*" a) { hash = found; n++ } } END { if (n == 1) print hash; if (n == 0) exit 10; if (n > 1) exit 11; exit 0 }' "$tmp/SHA256SUMS")" || guard_rc=$?
if [ "$guard_rc" -eq 10 ]; then
  echo "asset $ASSET missing from SHA256SUMS for target $TARGET" >&2
  exit 1
fi
if [ "$guard_rc" -eq 11 ]; then
  echo "duplicate entry for $ASSET in SHA256SUMS for target $TARGET" >&2
  exit 1
fi
if [ "$guard_rc" -ne 0 ]; then
  echo "failed reading SHA256SUMS for target $TARGET" >&2
  exit 1
fi
"#;

const PS_SUMS_SNIPPET: &str = r#"
$hashes = @(
  ([IO.File]::ReadAllText((Join-Path $tmp 'SHA256SUMS')) -split "`n") | ForEach-Object {
    $line = $_ -replace "`r$", ""
    if ($line -match '^([0-9A-Fa-f]+)[ \t]+(\*?)(.+)$') {
      $rest = $Matches[2] + $Matches[3]
      if ($rest -ceq $Asset -or $rest -ceq "*$Asset") { $Matches[1] }
    }
  }
)
if ($hashes.Count -eq 0) { throw "asset $Asset missing from SHA256SUMS for target $ArchTarget" }
if ($hashes.Count -gt 1) { throw "duplicate entry for $Asset in SHA256SUMS for target $ArchTarget" }
$expected = $hashes[0]
"#;

const PS_DOWNLOAD_HELPER: &str = r#"
function Invoke-DownloadFile {
  param([string]$Url, [string]$OutFile, [scriptblock]$HeadersForUrl)
  $part = "$OutFile.part"
  try {
    $initialUri = [Uri]$Url
    if ($initialUri.Scheme -eq 'file') {
      $localPath = $initialUri.LocalPath
      if (-not (Test-Path -LiteralPath $localPath -PathType Leaf)) { throw "download failed: $Url : not found" }
      Copy-Item -LiteralPath $localPath -Destination $part -Force
      Move-Item -LiteralPath $part -Destination $OutFile -Force
      return
    }
    if ($initialUri.Scheme -notin 'http', 'https') {
      throw "download failed: $Url : unsupported scheme '$($initialUri.Scheme)'"
    }
    # Transient statuses (408/429/5xx) retry the whole transfer a
    # bounded number of times: release hosts answer blips with 503s
    # that clear in seconds, and a fresh attempt re-resolves the
    # redirect chain. Stalls, resets, and any other status or shape
    # error still fail on first sight.
    for ($attempt = 1; $attempt -le 4; $attempt++) {
      $currentUrl = $Url
      $transientFailure = $null
      for ($hop = 0; $hop -le 10; $hop++) {
        $request = [Net.HttpWebRequest]::Create($currentUrl)
        $request.Timeout = $DownloadTimeoutSec * 1000
        $request.ReadWriteTimeout = $DownloadTimeoutSec * 1000
        $request.AllowAutoRedirect = $false
        $request.UserAgent = 'oxdock-installer'
        $headers = @{}
        if ($HeadersForUrl) { $headers = & $HeadersForUrl $currentUrl }
        foreach ($name in $headers.Keys) { $request.Headers[$name] = [string]$headers[$name] }
        try {
          $response = $request.GetResponse()
        } catch [Net.WebException] {
          if ($null -ne $_.Exception.Response) {
            $response = [Net.HttpWebResponse]$_.Exception.Response
          } else {
            throw "download failed: $currentUrl : $($_.Exception.Message)"
          }
        } catch {
          throw "download failed: $currentUrl : $($_.Exception.Message)"
        }
        try {
          $status = [int]$response.StatusCode
          if ($status -in 301, 302, 303, 307, 308) {
            $location = $response.Headers['Location']
            if (-not $location) { throw "download failed: $currentUrl : HTTP $status without Location" }
            if ($hop -eq 10) { throw "download failed: $Url : too many redirects" }
            $nextUri = [Uri]::new([Uri]$currentUrl, $location)
            if ($nextUri.Scheme -notin 'http', 'https') {
              throw "download failed: $currentUrl : redirect to unsupported scheme '$($nextUri.Scheme)'"
            }
            if ($initialUri.Scheme -eq 'https' -and $nextUri.Scheme -ne 'https') {
              throw "download failed: $currentUrl : refusing HTTPS to HTTP redirect downgrade"
            }
            $currentUrl = $nextUri.AbsoluteUri
            continue
          }
          if ($status -ne 200) {
            if ($status -in 408, 429, 500, 502, 503, 504) {
              $transientFailure = "download failed: $currentUrl : HTTP $status"
              break
            }
            throw "download failed: $currentUrl : HTTP $status"
          }
          $expectedLen = $response.ContentLength
          $stream = $response.GetResponseStream()
          try {
            $file = [IO.File]::Create($part)
            try {
              try {
                $stream.CopyTo($file)
                $file.Flush()
                $actualLen = $file.Length
              } catch {
                $actualLen = $file.Length
                # Some runtimes throw mid-copy on a premature EOF
                # instead of returning a short body. Only that shape
                # (no inner exception, premature-EOF type or wording)
                # defers to the length check below; timeouts, resets,
                # and disk errors keep their real message. PowerShell
                # wraps method exceptions, so unwrap before sniffing.
                $copyEx = $_.Exception
                $realEx = $copyEx
                while ($realEx -is [System.Management.Automation.MethodInvocationException] -and $null -ne $realEx.InnerException) {
                  $realEx = $realEx.InnerException
                }
                $isPrematureEof = ($null -eq $realEx.InnerException) -and (
                  $realEx.GetType().FullName -eq 'System.Net.Http.HttpIOException' -or
                  $realEx.Message -match 'ended prematurely'
                )
                if (-not $isPrematureEof -or $expectedLen -lt 0 -or $actualLen -eq $expectedLen) {
                  throw "download failed: $currentUrl : $($realEx.Message)"
                }
              }
            } finally { $file.Dispose() }
            if ($expectedLen -ge 0 -and $actualLen -ne $expectedLen) {
              throw "download failed: $currentUrl : truncated body ($actualLen of $expectedLen bytes)"
            }
          } finally { $stream.Dispose() }
          Move-Item -LiteralPath $part -Destination $OutFile -Force
          return
        } finally { $response.Dispose() }
      }
      if ($null -eq $transientFailure) { throw "download failed: $Url : too many redirects" }
      if ($attempt -eq 4) { throw $transientFailure }
      if (Test-Path -LiteralPath $part) { Remove-Item -LiteralPath $part -Force }
      Start-Sleep -Seconds $attempt
    }
  } catch {
    if (Test-Path -LiteralPath $part) { Remove-Item -LiteralPath $part -Force }
    throw
  }
}
"#;

const SH_OUTER_VALIDATION_SNIPPET: &str = r#"
t="${INSTALL_DOWNLOAD_TIMEOUT:-60}"; case "$t" in ''|*[!0-9]*|???????*) echo "invalid INSTALL_DOWNLOAD_TIMEOUT '$t': want integer seconds in 1..86400" >&2; exit 1;; esac; if [ "$t" -lt 1 ] || [ "$t" -gt 86400 ]; then echo "invalid INSTALL_DOWNLOAD_TIMEOUT '$t': want integer seconds in 1..86400" >&2; exit 1; fi
"#;

const PS_OUTER_VALIDATION_SNIPPET: &str = r#"
$ErrorActionPreference = 'Stop'; if ($PSVersionTable.PSVersion.Major -lt 6) { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 }; $t = 60; if (-not [string]::IsNullOrEmpty($env:INSTALL_DOWNLOAD_TIMEOUT)) { if ($env:INSTALL_DOWNLOAD_TIMEOUT -notmatch '\A[0-9]{1,6}\z') { throw 'invalid INSTALL_DOWNLOAD_TIMEOUT: want integer seconds in 1..86400' }; $t = [int]$env:INSTALL_DOWNLOAD_TIMEOUT; if ($t -lt 1 -or $t -gt 86400) { throw 'invalid INSTALL_DOWNLOAD_TIMEOUT: want integer seconds in 1..86400' } }
"#;

// ---------------------------------------------------------------------------
// Reference Oracles
// ---------------------------------------------------------------------------

fn rust_timeout_oracle(raw: Option<&str>) -> Option<u32> {
    match raw {
        None | Some("") => Some(60),
        Some(s) if s.bytes().all(|b| b.is_ascii_digit()) && s.len() <= 6 => {
            s.parse::<u32>().ok().filter(|v| (1..=86_400).contains(v))
        }
        Some(_) => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SumsVerdict {
    Found(String),
    Missing,
    Duplicate,
}

fn rust_sums_oracle(manifest: &str, asset: &str) -> SumsVerdict {
    // Exact grammar (plan Step 5, sole owner): <hex>[ \t]+[*]<asset>[\r]
    // No trailing fields/whitespace; at most one `*`; case-sensitive.
    let starred = format!("*{asset}");
    let mut hits = Vec::new();
    for raw_line in manifest.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let hex_end = line
            .find(|c: char| !(c.is_ascii_hexdigit()))
            .unwrap_or(line.len());
        if hex_end == 0 {
            continue;
        }
        let rest = &line[hex_end..];
        if !rest.starts_with([' ', '\t']) {
            continue;
        }
        let target = rest.trim_start_matches([' ', '\t']);
        if target == asset || target == starred {
            hits.push(line[..hex_end].to_string());
        }
    }
    match hits.len() {
        0 => SumsVerdict::Missing,
        1 => SumsVerdict::Found(hits.remove(0)),
        _ => SumsVerdict::Duplicate,
    }
}

// ---------------------------------------------------------------------------
// Transport Encoders & Persistent Subprocess Workers
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn encode_bash_octal(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 5);
    for b in input.as_bytes() {
        let _ = write!(out, "\\0{:03o}", b);
    }
    out
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn pwsh_present() -> bool {
    Command::new("pwsh")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$PSVersionTable.PSVersion.Major",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

struct LineWorker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl LineWorker {
    fn spawn(mut cmd: Command) -> Self {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut child = cmd.spawn().expect("failed to spawn worker process");
        let stdin = child.stdin.take().expect("missing child stdin");
        let stdout = BufReader::new(child.stdout.take().expect("missing child stdout"));
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn request(&mut self, line: &str) -> String {
        writeln!(self.stdin, "{line}").expect("failed writing line to worker");
        self.stdin.flush().expect("failed flushing worker stdin");
        let mut resp = String::new();
        self.stdout
            .read_line(&mut resp)
            .expect("failed reading response from worker");
        resp.trim_end_matches(['\r', '\n']).to_string()
    }
}

impl Drop for LineWorker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------
// Template Sync Gate
// ---------------------------------------------------------------------------

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate sits under crates/oxdock-installer")
        .to_path_buf()
}

fn contains_dedented(haystack: &str, needle: &str) -> bool {
    // The plain PS stanza is indented 2 spaces under `try {` in the
    // template; snippet constants are column-0. Match line-by-line
    // after trimming leading whitespace (Step 0b lint owns indent).
    let norm = |s: &str| {
        s.lines()
            .map(|l| l.trim_start())
            .collect::<Vec<_>>()
            .join("\n")
    };
    norm(haystack).contains(&norm(needle.trim()))
}

fn oxdock_test_config() -> InstallerConfig {
    InstallerConfig {
        latest_base: "https://github.com/jzombie/rust-oxdock/releases/latest/download".to_string(),
        tag_base: "https://github.com/jzombie/rust-oxdock/releases/download".to_string(),
        product: "oxdock".to_string(),
        variant: Variant::Oxdock,
        pinned_version: Some("9.9.9-test".to_string()),
        cargo_installs: Vec::new(),
        bins: Vec::new(),
    }
}

fn generic_test_config() -> InstallerConfig {
    InstallerConfig {
        latest_base: "https://example.com/demo/releases/latest/download".to_string(),
        tag_base: "https://example.com/demo/releases/download".to_string(),
        product: "demo".to_string(),
        variant: Variant::Generic,
        pinned_version: None,
        cargo_installs: Vec::new(),
        bins: Vec::new(),
    }
}

#[test]
#[cfg_attr(miri, ignore = "reads committed workspace root files")]
fn rendered_installers_embed_canonical_hardened_blocks() {
    let root = workspace_root();
    let sh = fs::read_to_string(root.join("install.sh")).expect("read root install.sh");
    let ps = fs::read_to_string(root.join("install.ps1")).expect("read root install.ps1");

    // (a) Root scripts are the engine (oxdock) variant only: plain-only
    // sums stanzas are stripped by assemble() and must NOT be asserted here.
    assert!(
        sh.contains(SH_TIMEOUT_SNIPPET.trim()),
        "root install.sh drifted from SH_TIMEOUT_SNIPPET"
    );
    assert!(
        ps.contains(PS_TIMEOUT_SNIPPET.trim()),
        "root install.ps1 drifted from PS_TIMEOUT_SNIPPET"
    );
    assert!(
        ps.contains(PS_DOWNLOAD_HELPER.trim()),
        "root install.ps1 drifted from PS_DOWNLOAD_HELPER"
    );
    assert_eq!(
        sh.matches("--max-time").count(),
        0,
        "root install.sh must carry no total-time cap anywhere"
    );
    assert_eq!(
        ps.matches("-TimeoutSec 60").count(),
        0,
        "root install.ps1 headers must stay plain"
    );
    assert_eq!(
        ps.lines()
            .filter(|l| l.trim_start().starts_with('#') && l.contains("(irm "))
            .count(),
        2,
        "root install.ps1 headers must be the wrapped powershell -c form"
    );
    assert!(
        !sh.contains("(trap '' PIPE;") && !sh.contains(SH_OUTER_VALIDATION_SNIPPET.trim()),
        "root install.sh headers must stay plain; validation lives in action.yml"
    );
    assert!(
        !ps.contains("& { $ErrorActionPreference = 'Stop';"),
        "root install.ps1 headers must stay plain; validation lives in action.yml"
    );
    assert!(
        sh.contains("\nmain() {\nset -euo pipefail") && sh.trim_end().ends_with("}\nmain \"$@\""),
        "root install.sh body must run inside main() invoked last"
    );
    // The validated outer snippets now live only in the CI legs of
    // the generated action.yml, where humans never copy-paste them.
    let action = fs::read_to_string(root.join("action.yml")).expect("read root action.yml");
    assert!(
        action.contains(SH_OUTER_VALIDATION_SNIPPET.trim()),
        "root action.yml Unix leg drifted from SH_OUTER_VALIDATION_SNIPPET"
    );
    assert!(
        action.contains(PS_OUTER_VALIDATION_SNIPPET.trim()),
        "root action.yml Windows leg drifted from PS_OUTER_VALIDATION_SNIPPET"
    );
    assert!(
        action.contains("-o \"$stub_file\"") && action.contains("bash \"$stub_file\""),
        "root action.yml Unix leg must deliver the stub by file"
    );
    assert!(
        sh.contains("curl -fsSL https://"),
        "root install.sh headers must be the plain curl pipe form"
    );
    assert_eq!(
        sh.matches("file://*:000 | http://*:200 | https://*:200")
            .count(),
        1,
        "root install.sh must scope status 000 to file:// transfers only"
    );

    // (b) Generic render (in-process) carries the plain-only sums stanzas.
    let gsh = generic_test_config()
        .render_sh()
        .expect("render generic sh");
    let gps = generic_test_config()
        .render_ps1()
        .expect("render generic ps1");
    assert!(
        gsh.contains(SH_TIMEOUT_SNIPPET.trim()),
        "generic install.sh drifted from SH_TIMEOUT_SNIPPET"
    );
    assert!(
        gps.contains(PS_TIMEOUT_SNIPPET.trim()),
        "generic install.ps1 drifted from PS_TIMEOUT_SNIPPET"
    );
    assert!(
        gsh.contains(SH_SUMS_SNIPPET.trim()),
        "generic install.sh drifted from SH_SUMS_SNIPPET"
    );
    assert!(
        contains_dedented(&gps, PS_SUMS_SNIPPET),
        "generic install.ps1 drifted from PS_SUMS_SNIPPET"
    );
    assert!(
        gps.contains(PS_DOWNLOAD_HELPER.trim()),
        "generic install.ps1 drifted from PS_DOWNLOAD_HELPER"
    );
    assert_eq!(
        gsh.matches("--max-time").count(),
        0,
        "generic install.sh must carry no total-time cap anywhere"
    );
    assert_eq!(
        gps.matches("-TimeoutSec 60").count(),
        0,
        "generic install.ps1 headers must stay plain"
    );
    assert!(
        !gsh.contains("(trap '' PIPE;") && !gsh.contains(SH_OUTER_VALIDATION_SNIPPET.trim()),
        "generic install.sh headers must stay plain"
    );
    assert_eq!(
        gsh.matches("file://*:000 | http://*:200 | https://*:200")
            .count(),
        1,
        "generic install.sh must scope status 000 to file:// transfers only"
    );
    assert!(
        gsh.contains("\nmain() {\nset -euo pipefail") && gsh.trim_end().ends_with("}\nmain \"$@\""),
        "generic install.sh body must run inside main() invoked last"
    );
}

// ---------------------------------------------------------------------------
// Fuzz 1: Batched Differential INSTALL_DOWNLOAD_TIMEOUT Validation
// ---------------------------------------------------------------------------

fn timeout_input_strategy() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        1 => Just(None),
        1 => Just(Some(String::new())),
        3 => (0u32..=90_000u32).prop_map(|n| Some(n.to_string())),
        3 => prop::sample::select(vec![
            "0", "00", "01", "60", "060", "86400", "86401",
            "2147483", "2147484", "2147483647", "2147483648", "60\n", "1\n",
            "999999999999999999999999999999",
            "-1", "-0", "+60", " 60", "60 ", "60\r", "60\n1",
            "0.5", "0.6", "60.0", "1e2", "0x10",
            "\u{0661}\u{0660}", "\u{FF16}\u{FF10}",
            "abc", "$null", "$(exit 0)", "`n60",
        ]).prop_map(|s| Some(s.to_string())),
        4 => any::<String>()
            .prop_filter("env vars cannot contain NUL", |s| !s.contains('\0') && s.len() <= 64)
            .prop_map(Some),
    ]
}

fn fuzz_runner(default_cases: u32) -> proptest::test_runner::TestRunner {
    use proptest::test_runner::{Config, FileFailurePersistence, TestRunner};
    // SourceParallel cannot resolve a crate root from a tests/ source
    // file (it searches upward for lib.rs/main.rs beside the source),
    // so pin the regression file absolutely at the crate root.
    let regression_file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/proptest-regressions/fuzz_download.txt"
    );
    if let Some(parent) = Path::new(regression_file).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut cfg = Config {
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(regression_file))),
        source_file: Some(file!()),
        ..Config::default()
    };
    if std::env::var_os("PROPTEST_CASES").is_none() {
        cfg.cases = default_cases;
    }
    TestRunner::new(cfg)
}

#[cfg(unix)]
fn spawn_sh_timeout_worker() -> LineWorker {
    let script = format!(
        r#"
set -u
check_one() {{
  {SH_TIMEOUT_SNIPPET}
  printf 'OK:%s\n' "$((10#$DOWNLOAD_TIMEOUT))"
}}
while IFS= read -r line; do
  if [ "$line" = "UNSET" ]; then
    out="$(unset INSTALL_DOWNLOAD_TIMEOUT; check_one 2>/dev/null)" || out="ERR"
  else
    payload="${{line#SET:}}"
    raw="$(printf '%b' "$payload"; printf 'x')"
    raw="${{raw%x}}"
    out="$(INSTALL_DOWNLOAD_TIMEOUT="$raw" check_one 2>/dev/null)" || out="ERR"
  fi
  printf '%s\n' "$out"
done
"#
    );
    let mut cmd = Command::new("bash");
    cmd.args(["-c", &script]);
    LineWorker::spawn(cmd)
}

#[cfg(unix)]
fn eval_timeout_batch_bash(worker: &mut LineWorker, batch: &[Option<String>]) -> Vec<Option<u32>> {
    batch
        .iter()
        .map(|item| {
            let req = match item {
                None => "UNSET".to_string(),
                Some(s) => format!("SET:{}", encode_bash_octal(s)),
            };
            let resp = worker.request(&req);
            resp.strip_prefix("OK:").and_then(|v| v.parse::<u32>().ok())
        })
        .collect()
}

fn spawn_pwsh_timeout_worker() -> LineWorker {
    // Win32 SetEnvironmentVariable deletes empty strings, which reads back as $null -> 60.
    // Setting $env:INSTALL_DOWNLOAD_TIMEOUT directly reproduces exact runtime behavior.
    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
function Test-TimeoutOnce {{
  {PS_TIMEOUT_SNIPPET}
  return $DownloadTimeoutSec
}}
while ($null -ne ($line = [Console]::In.ReadLine())) {{
  try {{
    if ($line -eq 'UNSET') {{
      Remove-Item Env:INSTALL_DOWNLOAD_TIMEOUT -ErrorAction SilentlyContinue
    }} else {{
      $b64 = $line.Substring(4)
      $raw = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($b64))
      $env:INSTALL_DOWNLOAD_TIMEOUT = $raw
    }}
    $v = Test-TimeoutOnce
    [Console]::Out.WriteLine("OK:$v")
  }} catch {{
    [Console]::Out.WriteLine("ERR")
  }}
  [Console]::Out.Flush()
}}
"#
    );
    let mut cmd = Command::new("pwsh");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    LineWorker::spawn(cmd)
}

fn eval_timeout_batch_pwsh(worker: &mut LineWorker, batch: &[Option<String>]) -> Vec<Option<u32>> {
    batch
        .iter()
        .map(|item| {
            let req = match item {
                None => "UNSET".to_string(),
                Some(s) => format!("SET:{}", encode_base64(s.as_bytes())),
            };
            let resp = worker.request(&req);
            resp.strip_prefix("OK:").and_then(|v| v.parse::<u32>().ok())
        })
        .collect()
}

#[test]
#[cfg_attr(miri, ignore = "spawns host shell/pwsh processes")]
fn timeout_validation_matches_oracle_across_shells() {
    let mut runner = fuzz_runner(24);
    #[cfg(unix)]
    let sh_worker = std::cell::RefCell::new(spawn_sh_timeout_worker());
    let ps_worker = pwsh_present().then(|| std::cell::RefCell::new(spawn_pwsh_timeout_worker()));
    runner
        .run(
            &prop::collection::vec(timeout_input_strategy(), 128),
            |batch| {
                let expected: Vec<Option<u32>> = batch
                    .iter()
                    .map(|opt| rust_timeout_oracle(opt.as_deref()))
                    .collect();
                #[cfg(unix)]
                {
                    let sh_actual = eval_timeout_batch_bash(&mut sh_worker.borrow_mut(), &batch);
                    prop_assert_eq!(
                        &expected,
                        &sh_actual,
                        "bash timeout validation diverged from oracle"
                    );
                }
                if let Some(ps_worker) = ps_worker.as_ref() {
                    let ps_actual = eval_timeout_batch_pwsh(&mut ps_worker.borrow_mut(), &batch);
                    prop_assert_eq!(
                        &expected,
                        &ps_actual,
                        "pwsh timeout validation diverged from oracle"
                    );
                }
                Ok(())
            },
        )
        .unwrap();
}

// ---------------------------------------------------------------------------
// Fuzz 2: Batched Differential SHA256SUMS Exact-Field Lookup
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct SumsCase {
    asset: String,
    manifest: String,
}

fn sums_case_strategy() -> impl Strategy<Value = SumsCase> {
    let asset_strat = prop::sample::select(vec![
        "oxdock-x86_64-unknown-linux-gnu.tar.gz".to_string(),
        "oxdock-v1.2.3+meta[0].zip".to_string(),
        "app$prod.tar.gz".to_string(),
        "oxdock\\back.tar.gz".to_string(),
    ]);

    (
        asset_strat,
        prop::collection::vec(
            (
                prop_oneof![
                    3 => "[0-9a-f]{64}",
                    1 => "[0-9A-Fa-f]{1,70}",
                    1 => "[0-9a-f]{1,63}",
                ],
                prop::sample::select(vec!["  ", " *", "\t"]),
                prop::sample::select(vec![
                    "oxdock-x86_64-unknown-linux-gnu.tar.gz",
                    "oxdock-x86_64-unknown-linux-gnu.tar.gz.sig",
                    "pre-oxdock-x86_64-unknown-linux-gnu.tar.gz",
                    "oxdock-v1.2.3+meta[0].zip",
                    "oxdock-v1.2.3+meta[0].zip.sha256",
                    "app$prod.tar.gz",
                    "other-target.tar.gz",
                    "**oxdock-x86_64-unknown-linux-gnu.tar.gz",
                    "oxdock-x86_64-unknown-linux-gnu.tar.gz ",
                    "oxdock-x86_64-unknown-linux-gnu.tar.gz extra",
                ]),
                prop::sample::select(vec!["\n", "\r\n", "\r", "\r\r\n"]),
            ),
            0..=8,
        ),
    )
        .prop_map(|(asset, rows)| {
            let mut manifest = String::new();
            let strip_final_eol = rows.len() % 2 == 0;
            for (hash, sep, name, eol) in rows {
                let _ = write!(manifest, "{hash}{sep}{name}{eol}");
            }
            if strip_final_eol {
                while manifest.ends_with(['\n', '\r']) {
                    manifest.pop();
                }
            }
            SumsCase { asset, manifest }
        })
}

#[test]
#[cfg_attr(miri, ignore = "spawns host shell/pwsh processes")]
fn sha256sums_lookup_matches_oracle_across_shells() {
    let mut runner = fuzz_runner(32);
    let _tmp_guard = TempDirGuard::new(unique_fuzz_tmp("sums"));
    let tmp = _tmp_guard.0.clone();
    fs::create_dir_all(&tmp).expect("create temp dir");
    let sums_path = tmp.join("SHA256SUMS");

    #[cfg(unix)]
    let sh_worker = std::cell::RefCell::new({
        let script = format!(
            r#"
set -u
while IFS='|' read -r asset_oct file_path; do
  ASSET="$(printf '%b' "$asset_oct"; printf 'x')"
  ASSET="${{ASSET%x}}"
  export ASSET
  tmp="$(dirname "$file_path")"
  TARGET='test-target'
  err_file="$tmp/.sums-err"
  if hash_out="$( ( {SH_SUMS_SNIPPET} printf '%s' "$expected" ) 2>"$err_file" )"; then
    printf 'FOUND:%s\n' "$hash_out"
  else
    rc=$?
    err="$(tr '\r\n' '  ' <"$err_file")"
    case "$err" in
      *'missing from SHA256SUMS for target'*) printf 'MISSING\n' ;;
      *'duplicate entry for'*) printf 'DUPLICATE\n' ;;
      *) printf 'ERR:rc=%s:%s\n' "$rc" "$err" ;;
    esac
  fi
done
"#
        );
        let mut cmd = Command::new("bash");
        cmd.args(["-c", &script]);
        LineWorker::spawn(cmd)
    });

    let ps_worker = pwsh_present().then(|| {
        let script = format!(
            r#"
$ErrorActionPreference = 'Stop'
while ($null -ne ($line = [Console]::In.ReadLine())) {{
  $parts = $line -split '\|', 2
  $asset = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($parts[0]))
  $file = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($parts[1]))
  $tmp = Split-Path -Parent $file
  $Asset = $asset
  $ArchTarget = 'test-target'
  try {{
    {PS_SUMS_SNIPPET}
    [Console]::Out.WriteLine("FOUND:$expected")
  }} catch {{
    $msg = $_.Exception.Message -replace '[\r\n]+', ' '
    if ($msg -like '*missing from SHA256SUMS*') {{ [Console]::Out.WriteLine('MISSING') }}
    elseif ($msg -like '*duplicate entry for*') {{ [Console]::Out.WriteLine('DUPLICATE') }}
    else {{ [Console]::Out.WriteLine("ERR:$msg") }}
  }}
  [Console]::Out.Flush()
}}
"#
        );
        let mut cmd = Command::new("pwsh");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
        LineWorker::spawn(cmd)
    });
    let ps_worker = ps_worker.map(std::cell::RefCell::new);

    runner
        .run(&prop::collection::vec(sums_case_strategy(), 32), |cases| {
            for case in &cases {
                fs::write(&sums_path, case.manifest.as_bytes()).expect("write sums fixture");
                let expected = rust_sums_oracle(&case.manifest, &case.asset);

                #[cfg(unix)]
                {
                    let req = format!("{}|{}", encode_bash_octal(&case.asset), sums_path.display());
                    let resp = sh_worker.borrow_mut().request(&req);
                    prop_assert!(
                        !resp.starts_with("ERR:"),
                        "unexpected sh worker error: {resp}"
                    );
                    let actual = match resp.as_str() {
                        "MISSING" => SumsVerdict::Missing,
                        "DUPLICATE" => SumsVerdict::Duplicate,
                        other => SumsVerdict::Found(
                            other.strip_prefix("FOUND:").unwrap_or(other).to_string(),
                        ),
                    };
                    prop_assert_eq!(&expected, &actual, "awk sums diverged on {:?}", case);
                }

                if let Some(worker) = ps_worker.as_ref() {
                    let req = format!(
                        "{}|{}",
                        encode_base64(case.asset.as_bytes()),
                        encode_base64(sums_path.to_string_lossy().as_bytes())
                    );
                    let resp = worker.borrow_mut().request(&req);
                    prop_assert!(
                        !resp.starts_with("ERR:"),
                        "unexpected pwsh worker error: {resp}"
                    );
                    let actual = match resp.as_str() {
                        "MISSING" => SumsVerdict::Missing,
                        "DUPLICATE" => SumsVerdict::Duplicate,
                        other => SumsVerdict::Found(
                            other.strip_prefix("FOUND:").unwrap_or(other).to_string(),
                        ),
                    };
                    prop_assert_eq!(&expected, &actual, "pwsh sums diverged on {:?}", case);
                }
            }

            Ok(())
        })
        .unwrap();
}

// ---------------------------------------------------------------------------
// Fuzz 3: Stateful Dual-Origin HTTP Hop & Fault-Injection Harness
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum OriginKind {
    TrustedA,
    UntrustedB,
}

#[derive(Debug, Clone)]
enum RedirectTarget {
    SameOriginRelative,
    SameOriginAbsolute,
    CrossOriginUntrustedB,
    BackToTrustedA,
    SelfLoop,
    EmptyLocation,
    DisallowedSchemeFile,
    DisallowedSchemeFtp,
}

#[derive(Debug, Clone)]
struct RedirectHop {
    status: u16,
    target: RedirectTarget,
}

#[derive(Debug, Clone)]
enum TerminalAction {
    ValidBody(Vec<u8>),
    TruncatedBody { declared_len: usize, sent: Vec<u8> },
    HttpStatus(u16),
    MalformedWire,
}

#[derive(Debug, Clone)]
struct HttpSequence {
    hops: Vec<RedirectHop>,
    terminal: TerminalAction,
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    origin: OriginKind,
    path: String,
    headers: HashMap<String, String>,
}

struct DualLoopbackRig {
    addr_a: String,
    addr_b: String,
    state: Arc<Mutex<RigState>>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

#[derive(Default)]
struct RigState {
    routes: HashMap<(OriginKind, String), WireResponse>,
    recorded: Vec<RecordedRequest>,
}

#[derive(Clone)]
enum WireResponse {
    Redirect {
        status: u16,
        location: Option<String>,
    },
    Full {
        status: u16,
        body: Vec<u8>,
    },
    Truncated {
        declared_len: usize,
        partial: Vec<u8>,
    },
    RawGarbage(Vec<u8>),
}

impl DualLoopbackRig {
    fn start() -> Self {
        let listener_a = TcpListener::bind("127.0.0.1:0").expect("bind OriginA");
        let listener_b = TcpListener::bind("127.0.0.1:0").expect("bind OriginB");
        listener_a.set_nonblocking(true).expect("nonblocking A");
        listener_b.set_nonblocking(true).expect("nonblocking B");

        let addr_a = format!("http://{}", listener_a.local_addr().unwrap());
        let addr_b = format!("http://{}", listener_b.local_addr().unwrap());
        let state = Arc::new(Mutex::new(RigState::default()));
        let stop = Arc::new(AtomicBool::new(false));

        let t_a = Self::spawn_accept_loop(
            listener_a,
            OriginKind::TrustedA,
            Arc::clone(&state),
            Arc::clone(&stop),
        );
        let t_b = Self::spawn_accept_loop(
            listener_b,
            OriginKind::UntrustedB,
            Arc::clone(&state),
            Arc::clone(&stop),
        );

        Self {
            addr_a,
            addr_b,
            state,
            stop,
            threads: vec![t_a, t_b],
        }
    }

    fn spawn_accept_loop(
        listener: TcpListener,
        origin: OriginKind,
        state: Arc<Mutex<RigState>>,
        stop: Arc<AtomicBool>,
    ) -> JoinHandle<()> {
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                        Self::handle_conn(stream, origin, &state);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        })
    }

    fn handle_conn(mut stream: TcpStream, origin: OriginKind, state: &Arc<Mutex<RigState>>) {
        let mut buf = Vec::with_capacity(2048);
        let mut chunk = [0u8; 1024];
        while buf.len() < 16 * 1024 {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let text = String::from_utf8_lossy(&buf);
        let mut lines = text.split("\r\n");
        let req_line = lines.next().unwrap_or("");
        let path = req_line
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .to_string();

        let mut headers = HashMap::new();
        for line in lines {
            if line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let value = v.trim();
                // Scheme case is transport-dependent and insignificant.
                // Canonicalize through the shared owner; the credential
                // after the scheme keeps its exact case.
                let value = if key == "authorization" {
                    common::normalize_auth_scheme(value)
                } else {
                    value.to_string()
                };
                headers.insert(key, value);
            }
        }

        let action = {
            let mut guard = state.lock().unwrap();
            guard.recorded.push(RecordedRequest {
                origin,
                path: path.clone(),
                headers,
            });
            guard
                .routes
                .get(&(origin, path))
                .cloned()
                .unwrap_or(WireResponse::Full {
                    status: 404,
                    body: b"unmapped route".to_vec(),
                })
        };

        match action {
            WireResponse::Redirect { status, location } => {
                let loc_hdr = location
                    .map(|l| format!("Location: {l}\r\n"))
                    .unwrap_or_default();
                let head = format!(
                    "HTTP/1.1 {status} Redirect\r\n{loc_hdr}Content-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes());
            }
            WireResponse::Full { status, body } => {
                let head = format!(
                    "HTTP/1.1 {status} Status\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
            WireResponse::Truncated {
                declared_len,
                partial,
            } => {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {declared_len}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&partial);
            }
            WireResponse::RawGarbage(raw) => {
                let _ = stream.write_all(&raw);
            }
        }
        let _ = stream.flush();
        let _ = stream.shutdown(Shutdown::Write);
        // Winsock: brief read-half drain before drop so closesocket
        // delivers a clean FIN, not WSAECONNRESET/RST.
        let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
        let mut drain_buf = [0u8; 256];
        while matches!(stream.read(&mut drain_buf), Ok(n) if n > 0) {}
    }

    fn load_sequence(&self, seq: &HttpSequence) -> (String, Option<Vec<u8>>) {
        let mut guard = self.state.lock().unwrap();
        guard.routes.clear();
        guard.recorded.clear();

        let mut cur_origin = OriginKind::TrustedA;
        let mut will_terminate_cleanly = seq.hops.len() <= 10;

        for (idx, hop) in seq.hops.iter().enumerate() {
            let cur_path = format!("/hop/{idx}");
            let next_path = if idx + 1 == seq.hops.len() {
                "/final".to_string()
            } else {
                format!("/hop/{}", idx + 1)
            };

            let cur_base = match cur_origin {
                OriginKind::TrustedA => &self.addr_a,
                OriginKind::UntrustedB => &self.addr_b,
            };

            let (loc, next_origin) = match hop.target {
                RedirectTarget::SameOriginRelative => (Some(next_path.clone()), cur_origin),
                RedirectTarget::SameOriginAbsolute => {
                    (Some(format!("{cur_base}{next_path}")), cur_origin)
                }
                RedirectTarget::CrossOriginUntrustedB => (
                    Some(format!("{}{next_path}", self.addr_b)),
                    OriginKind::UntrustedB,
                ),
                RedirectTarget::BackToTrustedA => (
                    Some(format!("{}{next_path}", self.addr_a)),
                    OriginKind::TrustedA,
                ),
                RedirectTarget::SelfLoop => {
                    will_terminate_cleanly = false;
                    (Some(cur_path.clone()), cur_origin)
                }
                RedirectTarget::EmptyLocation => {
                    will_terminate_cleanly = false;
                    (None, cur_origin)
                }
                RedirectTarget::DisallowedSchemeFile => {
                    will_terminate_cleanly = false;
                    (Some("file:///tmp/oxdock-smuggle".to_string()), cur_origin)
                }
                RedirectTarget::DisallowedSchemeFtp => {
                    will_terminate_cleanly = false;
                    (Some("ftp://127.0.0.1:21/payload".to_string()), cur_origin)
                }
            };

            guard.routes.insert(
                (cur_origin, cur_path),
                WireResponse::Redirect {
                    status: hop.status,
                    location: loc,
                },
            );
            if matches!(
                hop.target,
                RedirectTarget::SelfLoop
                    | RedirectTarget::EmptyLocation
                    | RedirectTarget::DisallowedSchemeFile
                    | RedirectTarget::DisallowedSchemeFtp
            ) {
                break;
            }
            cur_origin = next_origin;
        }

        let entry_path = if seq.hops.is_empty() {
            "/final"
        } else {
            "/hop/0"
        };

        let expected_bytes = match &seq.terminal {
            TerminalAction::ValidBody(body) => {
                guard.routes.insert(
                    (cur_origin, "/final".to_string()),
                    WireResponse::Full {
                        status: 200,
                        body: body.clone(),
                    },
                );
                will_terminate_cleanly.then(|| body.clone())
            }
            TerminalAction::TruncatedBody { declared_len, sent } => {
                guard.routes.insert(
                    (cur_origin, "/final".to_string()),
                    WireResponse::Truncated {
                        declared_len: *declared_len,
                        partial: sent.clone(),
                    },
                );
                None
            }
            TerminalAction::HttpStatus(code) => {
                guard.routes.insert(
                    (cur_origin, "/final".to_string()),
                    WireResponse::Full {
                        status: *code,
                        body: b"error payload".to_vec(),
                    },
                );
                None
            }
            TerminalAction::MalformedWire => {
                guard.routes.insert(
                    (cur_origin, "/final".to_string()),
                    WireResponse::RawGarbage(b"\x00\xffNOT_HTTP\r\n\r\n".to_vec()),
                );
                None
            }
        };

        (format!("{}{entry_path}", self.addr_a), expected_bytes)
    }

    fn take_recorded(&self) -> Vec<RecordedRequest> {
        std::mem::take(&mut self.state.lock().unwrap().recorded)
    }
}

impl Drop for DualLoopbackRig {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

fn http_sequence_strategy() -> impl Strategy<Value = HttpSequence> {
    let hop_strat = (
        prop::sample::select(vec![301u16, 302, 303, 307, 308]),
        prop_oneof![
            3 => Just(RedirectTarget::SameOriginRelative),
            2 => Just(RedirectTarget::SameOriginAbsolute),
            4 => Just(RedirectTarget::CrossOriginUntrustedB),
            2 => Just(RedirectTarget::BackToTrustedA),
            1 => Just(RedirectTarget::SelfLoop),
            1 => Just(RedirectTarget::EmptyLocation),
            1 => Just(RedirectTarget::DisallowedSchemeFile),
            1 => Just(RedirectTarget::DisallowedSchemeFtp),
        ],
    )
        .prop_map(|(status, target)| RedirectHop { status, target });

    let terminal_strat = prop_oneof![
        4 => prop::collection::vec(any::<u8>(), 0..=4096).prop_map(TerminalAction::ValidBody),
        2 => prop::collection::vec(any::<u8>(), 1..=256).prop_map(|sent| {
            let declared_len = sent.len() + 512;
            TerminalAction::TruncatedBody { declared_len, sent }
        }),
        2 => prop::sample::select(vec![204u16, 206, 400, 401, 403, 404, 500, 502])
            .prop_map(TerminalAction::HttpStatus),
        1 => Just(TerminalAction::MalformedWire),
    ];

    (prop::collection::vec(hop_strat, 0..=13), terminal_strat)
        .prop_map(|(hops, terminal)| HttpSequence { hops, terminal })
}

#[cfg(unix)]
fn extract_sh_fn(rendered: &str, sig: &str) -> String {
    // Order-independent: find the definition wherever it sits, slice to
    // its column-0 closing brace. No assumption gh_curl precedes it.
    let start = rendered
        .find(sig)
        .unwrap_or_else(|| panic!("{sig} in render"));
    let end = rendered[start..]
        .find("\n}\n")
        .map(|i| start + i + 3)
        .unwrap_or_else(|| panic!("{sig} end in render"));
    rendered[start..end].to_string()
}

#[test]
#[cfg_attr(
    miri,
    ignore = "needs loopback TCP listeners and host curl/pwsh processes"
)]
fn http_hop_sequences_ps() {
    if !pwsh_present() {
        return;
    }
    let mut runner = fuzz_runner(32);
    let rig = DualLoopbackRig::start();
    let _tmp_guard = TempDirGuard::new(unique_fuzz_tmp("http"));
    let tmp = _tmp_guard.0.clone();
    fs::create_dir_all(&tmp).expect("create temp dir");

    let ps_worker = std::cell::RefCell::new({
        let origin_a = rig.addr_a.clone();
        // Extract the production helper from the render (never the
        // hardcoded PS_DOWNLOAD_HELPER constant, which is drift-gate
        // expected text only).
        let rendered_ps = oxdock_test_config()
            .render_ps1()
            .expect("render engine ps1");
        let h_start = rendered_ps
            .find("function Invoke-DownloadFile {")
            .expect("Invoke-DownloadFile in render");
        let h_end = rendered_ps[h_start..]
            .find("\n}\n")
            .map(|i| h_start + i + 3)
            .expect("Invoke-DownloadFile end in render");
        let helper = &rendered_ps[h_start..h_end];
        let script = format!(
            r#"
$ErrorActionPreference = 'Stop'
$DownloadTimeoutSec = 5
$TrustedOrigin = '{origin_a}'
{helper}
$cb = {{
  param($u)
  $cand = [Uri]$u
  $trust = [Uri]$TrustedOrigin
  if ($cand.Scheme -eq $trust.Scheme -and $cand.Authority -eq $trust.Authority) {{
    return @{{ Authorization = 'Bearer secret-fuzz-token' }}
  }}
  return @{{}}
}}
while ($null -ne ($line = [Console]::In.ReadLine())) {{
  $parts = $line -split '\|', 2
  $url = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($parts[0]))
  $out = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($parts[1]))
  try {{
    Invoke-DownloadFile -Url $url -OutFile $out -HeadersForUrl $cb
    [Console]::Out.WriteLine('OK')
  }} catch {{
    [Console]::Out.WriteLine("ERR:" + ($_.Exception.Message -replace '[\r\n]+', ' '))
  }}
  [Console]::Out.Flush()
}}
"#
        );
        let mut cmd = Command::new("pwsh");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
        LineWorker::spawn(cmd)
    });

    runner
        .run(
            &prop::collection::vec(http_sequence_strategy(), 8),
            |sequences| {
                for (idx, seq) in sequences.iter().enumerate() {
                    // --- Leg 1: PowerShell Invoke-DownloadFile ---
                    {
                        let mut worker = ps_worker.borrow_mut();
                        let out_ps = tmp.join(format!("ps-out-{idx}.bin"));
                        let part_ps = tmp.join(format!("ps-out-{idx}.bin.part"));
                        let _ = fs::remove_file(&out_ps);
                        let _ = fs::remove_file(&part_ps);

                        let (entry_url, expected_body) = rig.load_sequence(seq);
                        let req = format!(
                            "{}|{}",
                            encode_base64(entry_url.as_bytes()),
                            encode_base64(out_ps.to_string_lossy().as_bytes())
                        );
                        let verdict = worker.request(&req);
                        let recorded = rig.take_recorded();

                        // Invariant 1: UntrustedB must not receive Authorization on any hop;
                        // every TrustedA hop MUST receive it (a callback returning @{} passes negatively, fails here)
                        for rec in &recorded {
                            if rec.origin == OriginKind::UntrustedB {
                                prop_assert!(
                                    !rec.headers.contains_key("authorization"),
                                    "PS leaked Authorization to UntrustedB on {}: {:?}",
                                    rec.path,
                                    seq
                                );
                            }
                            if rec.origin == OriginKind::TrustedA {
                                prop_assert_eq!(
                                    rec.headers.get("authorization").map(String::as_str),
                                    Some("Bearer secret-fuzz-token"),
                                    "PS dropped Authorization on TrustedA hop {}: {:?}",
                                    rec.path,
                                    seq
                                );
                            }
                        }

                        // Invariant 2: No leftover .part files
                        prop_assert!(!part_ps.exists(), "PS leaked .part file on {:?}", seq);

                        // Invariant 3 & 4: Exit verdict & output file atomicity
                        match &expected_body {
                            Some(body) => {
                                prop_assert_eq!(
                                    &verdict,
                                    "OK",
                                    "PS failed valid sequence {:?}",
                                    seq
                                );
                                let disk = fs::read(&out_ps).expect("read PS output");
                                prop_assert_eq!(&disk, body, "PS payload mismatch");
                            }
                            None => {
                                prop_assert!(
                                    verdict.starts_with("ERR:"),
                                    "PS succeeded on faulted sequence {:?}: {}",
                                    seq,
                                    verdict
                                );
                                prop_assert!(
                                    !out_ps.exists(),
                                    "PS left partial destination file on faulted sequence {:?}",
                                    seq
                                );
                            }
                        }
                    }
                }

                Ok(())
            },
        )
        .unwrap();
}

#[test]
#[cfg(unix)]
#[cfg_attr(
    miri,
    ignore = "needs loopback TCP listeners and host bash/curl processes"
)]
fn http_hop_sequences_sh() {
    let mut runner = fuzz_runner(32);
    let rig = DualLoopbackRig::start();
    let _tmp_guard = TempDirGuard::new(unique_fuzz_tmp("httpsh"));
    let tmp = _tmp_guard.0.clone();
    fs::create_dir_all(&tmp).expect("create temp dir");

    let engine_sh = oxdock_test_config().render_sh().expect("render engine sh");
    let generic_sh = generic_test_config()
        .render_sh()
        .expect("render generic sh");
    let engine_fns = format!(
        "{}\n{}",
        extract_sh_fn(&engine_sh, "gh_curl() {"),
        extract_sh_fn(&engine_sh, "download_to_file() {")
    );
    let plain_fns = extract_sh_fn(&generic_sh, "download_to_file() {");

    runner
        .run(&prop::collection::vec(http_sequence_strategy(), 8), |sequences| {
        for (idx, seq) in sequences.iter().enumerate() {
            for (label, fns) in [("engine", &engine_fns), ("plain", &plain_fns)] {
                let out = tmp.join(format!("{label}-{idx}.bin"));
                let part = tmp.join(format!("{label}-{idx}.bin.part"));
                let _ = fs::remove_file(&out);
                let _ = fs::remove_file(&part);

                let (entry_url, expected_body) = rig.load_sequence(seq);
                let script = format!(
                    "set -euo pipefail\nDOWNLOAD_TIMEOUT=5\n{fns}\ndownload_to_file \"$1\" \"$2\"\n"
                );
                let status = Command::new("bash")
                    .args(["-c", &script, "fuzz-sh", &entry_url, &out.to_string_lossy()])
                    .stderr(Stdio::null())
                    .env("GITHUB_TOKEN", "secret-fuzz-token")
                    .env("GITHUB_SERVER_URL", rig.addr_a.clone())
                    .status()
                    .expect("spawn extracted download_to_file");
                let recorded = rig.take_recorded();

                // Negative auth on every plaintext hop for both wrappers:
                // engine gh_curl refuses http tokens; plain sends none.
                for rec in &recorded {
                    prop_assert!(
                        !rec.headers.contains_key("authorization"),
                        "{label} sent Authorization over plaintext http on {}: {:?}",
                        rec.path,
                        seq
                    );
                }
                prop_assert!(!part.exists(), "{label} leaked .part file on {:?}", seq);
                match &expected_body {
                    Some(body) => {
                        prop_assert!(status.success(), "{label} failed valid sequence {:?}", seq);
                        prop_assert_eq!(&fs::read(&out).expect("read output"), body);
                    }
                    None => {
                        prop_assert!(!status.success(), "{label} exited 0 on faulted sequence {:?}", seq);
                        prop_assert!(!out.exists(), "{label} left partial destination on {:?}", seq);
                    }
                }
            }
        }
        Ok(())
        })
        .unwrap();
}

// ---------------------------------------------------------------------------
// Step 7 outer-fetch differential: the validated outer snippets (now
// living only in the action.yml CI legs; copy-paste headers carry
// plain literal bounds) follow the same D1 oracle as the inner blocks.
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn spawn_sh_outer_worker() -> LineWorker {
    let script = format!(
        r#"
set -u
check_one() {{
  {SH_OUTER_VALIDATION_SNIPPET}
  printf 'OK:%s\n' "$t"
}}
while IFS= read -r line; do
  if [ "$line" = "UNSET" ]; then
    out="$(unset INSTALL_DOWNLOAD_TIMEOUT; check_one 2>/dev/null)" || out="ERR"
  else
    payload="${{line#SET:}}"
    raw="$(printf '%b' "$payload"; printf 'x')"
    raw="${{raw%x}}"
    out="$(INSTALL_DOWNLOAD_TIMEOUT="$raw" check_one 2>/dev/null)" || out="ERR"
  fi
  printf '%s\n' "$out"
done
"#
    );
    let mut cmd = Command::new("bash");
    cmd.args(["-c", &script]);
    LineWorker::spawn(cmd)
}

fn spawn_pwsh_outer_worker() -> LineWorker {
    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
function Test-OuterOnce {{
  {PS_OUTER_VALIDATION_SNIPPET}
  return $t
}}
while ($null -ne ($line = [Console]::In.ReadLine())) {{
  try {{
    if ($line -eq 'UNSET') {{
      Remove-Item Env:INSTALL_DOWNLOAD_TIMEOUT -ErrorAction SilentlyContinue
    }} else {{
      $b64 = $line.Substring(4)
      $raw = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($b64))
      $env:INSTALL_DOWNLOAD_TIMEOUT = $raw
    }}
    $v = Test-OuterOnce
    [Console]::Out.WriteLine("OK:$v")
  }} catch {{
    [Console]::Out.WriteLine("ERR")
  }}
  [Console]::Out.Flush()
}}
"#
    );
    let mut cmd = Command::new("pwsh");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    LineWorker::spawn(cmd)
}

#[test]
#[cfg_attr(miri, ignore = "spawns host shell/pwsh processes")]
fn outer_timeout_validation_matches_oracle_across_shells() {
    let mut runner = fuzz_runner(24);
    #[cfg(unix)]
    let sh_worker = std::cell::RefCell::new(spawn_sh_outer_worker());
    let ps_worker = pwsh_present().then(|| std::cell::RefCell::new(spawn_pwsh_outer_worker()));
    runner
        .run(
            &prop::collection::vec(timeout_input_strategy(), 128),
            |batch| {
                let expected: Vec<Option<u32>> = batch
                    .iter()
                    .map(|opt| rust_timeout_oracle(opt.as_deref()))
                    .collect();
                #[cfg(unix)]
                {
                    let sh_actual = eval_timeout_batch_bash(&mut sh_worker.borrow_mut(), &batch);
                    prop_assert_eq!(&expected, &sh_actual, "bash outer validation diverged");
                }
                if let Some(ps_worker) = ps_worker.as_ref() {
                    let ps_actual = eval_timeout_batch_pwsh(&mut ps_worker.borrow_mut(), &batch);
                    prop_assert_eq!(&expected, &ps_actual, "pwsh outer validation diverged");
                }
                Ok(())
            },
        )
        .unwrap();
}

// ---------------------------------------------------------------------------
// Tier 3: template -> AST. Generated configs render scripts their
// native grammars accept; illegal configs are rejected before render.
// ---------------------------------------------------------------------------

fn config_case_strategy() -> impl Strategy<Value = (InstallerConfig, bool)> {
    let legal_generic =
        prop::sample::select(vec!["demo", "my-tool", "a1", "x", "prod2"]).prop_map(|p| {
            (
                InstallerConfig {
                    latest_base: format!("https://example.com/{p}/releases/latest/download"),
                    tag_base: format!("https://example.com/{p}/releases/download"),
                    product: p.to_string(),
                    variant: Variant::Generic,
                    pinned_version: None,
                    cargo_installs: Vec::new(),
                    bins: Vec::new(),
                },
                true,
            )
        });
    let legal_oxdock =
        prop::sample::select(vec!["9.9.9-test", "1.2.3", "0.54.0-alpha"]).prop_map(|v| {
            (
                InstallerConfig {
                    latest_base: "https://github.com/jzombie/rust-oxdock/releases/latest/download"
                        .to_string(),
                    tag_base: "https://github.com/jzombie/rust-oxdock/releases/download"
                        .to_string(),
                    product: "oxdock".to_string(),
                    variant: Variant::Oxdock,
                    pinned_version: Some(v.to_string()),
                    cargo_installs: Vec::new(),
                    bins: Vec::new(),
                },
                true,
            )
        });
    let illegal_product = prop::sample::select(vec!["", "-x", "a.b", "a/b", "a b"]).prop_map(|p| {
        (
            InstallerConfig {
                latest_base: "https://example.com/demo/releases/latest/download".to_string(),
                tag_base: "https://example.com/demo/releases/download".to_string(),
                product: p.to_string(),
                variant: Variant::Generic,
                pinned_version: None,
                cargo_installs: Vec::new(),
                bins: Vec::new(),
            },
            false,
        )
    });
    let illegal_base = prop::sample::select(vec![
        "ftp://example.com/x",
        "https://exa mple.com/x",
        "example.com/x",
    ])
    .prop_map(|b| {
        (
            InstallerConfig {
                latest_base: b.to_string(),
                tag_base: "https://example.com/demo/releases/download".to_string(),
                product: "demo".to_string(),
                variant: Variant::Generic,
                pinned_version: None,
                cargo_installs: Vec::new(),
                bins: Vec::new(),
            },
            false,
        )
    });
    prop_oneof![3 => legal_generic, 2 => legal_oxdock, 1 => illegal_product, 1 => illegal_base]
}

#[cfg(unix)]
fn spawn_bash_parse_worker() -> LineWorker {
    let script = r#"
while IFS= read -r line; do
  p="$(printf '%b' "$line"; printf 'x')"
  p="${p%x}"
  if bash -n "$p" 2>/dev/null; then printf 'OK\n'; else printf 'ERR\n'; fi
done
"#;
    let mut cmd = Command::new("bash");
    cmd.args(["-c", script]);
    LineWorker::spawn(cmd)
}

fn spawn_pwsh_parse_worker() -> LineWorker {
    let script = r#"
$ErrorActionPreference = 'Stop'
while ($null -ne ($line = [Console]::In.ReadLine())) {
  $p = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($line))
  $tok = $null; $errs = $null
  [void][System.Management.Automation.Language.Parser]::ParseFile($p, [ref]$tok, [ref]$errs)
  if ($errs.Count -gt 0) { [Console]::Out.WriteLine('ERR') } else { [Console]::Out.WriteLine('OK') }
  [Console]::Out.Flush()
}
"#;
    let mut cmd = Command::new("pwsh");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    LineWorker::spawn(cmd)
}

#[test]
#[cfg_attr(miri, ignore = "spawns host bash/pwsh processes")]
fn rendered_configs_parse_under_native_grammars() {
    let mut runner = fuzz_runner(24);
    let _tmp_guard = TempDirGuard::new(unique_fuzz_tmp("tier3"));
    let tmp = _tmp_guard.0.clone();
    fs::create_dir_all(&tmp).expect("create temp dir");
    #[cfg(unix)]
    let bash_worker = std::cell::RefCell::new(spawn_bash_parse_worker());
    let ps_worker = pwsh_present().then(|| std::cell::RefCell::new(spawn_pwsh_parse_worker()));
    let counter = std::cell::RefCell::new(0usize);
    runner
        .run(&config_case_strategy(), |case| {
            let (cfg, legal) = &case;
            if !legal {
                prop_assert!(
                    cfg.validate().is_err(),
                    "illegal config must not validate: {cfg:?}"
                );
                prop_assert!(cfg.render_sh().is_err(), "illegal config must not render");
                return Ok(());
            }
            let sh = cfg.render_sh().expect("legal sh renders");
            let ps1 = cfg.render_ps1().expect("legal ps1 renders");
            prop_assert!(!sh.contains("__OXDOCK_"), "leftover token in sh");
            prop_assert!(!ps1.contains("__OXDOCK_"), "leftover token in ps1");
            let n = {
                let mut c = counter.borrow_mut();
                *c += 1;
                *c
            };
            #[cfg(unix)]
            {
                let sh_path = tmp.join(format!("render-{n}.sh"));
                fs::write(&sh_path, &sh).expect("write sh render");
                let resp = bash_worker
                    .borrow_mut()
                    .request(&encode_bash_octal(&sh_path.to_string_lossy()));
                prop_assert_eq!(resp, "OK", "bash -n rejected a legal render: {:?}", cfg);
            }
            if let Some(worker) = ps_worker.as_ref() {
                let ps_path = tmp.join(format!("render-{n}.ps1"));
                fs::write(&ps_path, &ps1).expect("write ps1 render");
                let resp = worker
                    .borrow_mut()
                    .request(&encode_base64(ps_path.to_string_lossy().as_bytes()));
                prop_assert_eq!(resp, "OK", "pwsh parser rejected a legal render: {:?}", cfg);
            }
            Ok(())
        })
        .unwrap();
}

// ---------------------------------------------------------------------------
// Whitespace-injection metamorphic (Step 0b rules): the oracle is the
// five lint rules re-evaluated over adjacency in the *original*
// document, compared against the lint outcome on the mutated one.
// ---------------------------------------------------------------------------

fn whitespace_rule_violations(text: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    if !text.ends_with('\n') || text.ends_with("\n\n") {
        out.push("eof-newline");
    }
    let lines: Vec<&str> = text.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        if line.ends_with([' ', '\t']) {
            out.push("trailing-ws");
        }
        if line.contains('\t') {
            out.push("tab");
        }
        if line.trim().is_empty() {
            let prev = idx.checked_sub(1).and_then(|i| lines.get(i));
            let next = lines.get(idx + 1);
            if prev.is_some_and(|p| p.trim().is_empty()) {
                out.push("consecutive-blank");
            }
            if next.is_some_and(|n| {
                let t = n.trim();
                t.starts_with('}') || matches!(t, "fi" | "done" | "esac")
            }) {
                out.push("blank-before-closer");
            }
            if prev.is_some_and(|p| p.trim_end().ends_with('{')) {
                out.push("blank-after-opener");
            }
        }
    }
    out
}

#[test]
#[cfg_attr(miri, ignore = "spawns host bash processes")]
fn whitespace_injection_matches_lint_rules() {
    let mut runner = fuzz_runner(32);
    let generic_sh = generic_test_config().render_sh().expect("generic sh");
    let generic_ps = generic_test_config().render_ps1().expect("generic ps1");
    assert!(whitespace_rule_violations(&generic_sh).is_empty());
    assert!(whitespace_rule_violations(&generic_ps).is_empty());
    let _tmp_guard = TempDirGuard::new(unique_fuzz_tmp("wsmeta"));
    let tmp = _tmp_guard.0.clone();
    fs::create_dir_all(&tmp).expect("create temp dir");
    #[cfg(unix)]
    let bash_worker = std::cell::RefCell::new(spawn_bash_parse_worker());
    let ps_worker = pwsh_present().then(|| std::cell::RefCell::new(spawn_pwsh_parse_worker()));
    let counter = std::cell::RefCell::new(0usize);
    runner
        .run(
            &(
                any::<bool>(),
                prop::sample::select(vec![0u8, 1, 2]),
                0usize..4000,
            ),
            |(is_sh, kind, raw_idx)| {
                let base = if is_sh { &generic_sh } else { &generic_ps };
                let lines: Vec<&str> = base.lines().collect();
                let idx = raw_idx % lines.len();
                let owned: Vec<String> = lines.iter().map(|l| (*l).to_string()).collect();
                let (mutated_lines, expected_dirty) = match kind {
                    1 => {
                        let mut m = owned.clone();
                        m[idx] = format!("{} ", m[idx]);
                        (m, true)
                    }
                    2 => {
                        let mut m = owned.clone();
                        m[idx] = format!("{}\t", m[idx]);
                        (m, true)
                    }
                    _ => {
                        let next_is_closer = {
                            let t = lines[idx].trim();
                            t.starts_with('}') || matches!(t, "fi" | "done" | "esac")
                        };
                        let prev_blank = idx > 0 && lines[idx - 1].trim().is_empty();
                        let cur_blank = lines[idx].trim().is_empty();
                        let prev_opens = idx > 0 && lines[idx - 1].trim_end().ends_with('{');
                        let mut m = owned.clone();
                        m.insert(idx, String::new());
                        (m, next_is_closer || prev_blank || cur_blank || prev_opens)
                    }
                };
                let mutated = mutated_lines.join("\n") + "\n";
                let actual_dirty = !whitespace_rule_violations(&mutated).is_empty();
                prop_assert_eq!(
                    actual_dirty,
                    expected_dirty,
                    "kind={} idx={} is_sh={}",
                    kind,
                    idx,
                    is_sh
                );
                // Parse invariance only at syntax-safe positions: never
                // right after a backslash-continued sh line or a
                // backtick-continued ps1 line. Both legs reuse the
                // persistent parse workers from tier 3.
                #[cfg(unix)]
                if is_sh
                    && kind == 0
                    && !expected_dirty
                    && idx > 0
                    && !lines[idx - 1].ends_with('\\')
                {
                    let n = {
                        let mut c = counter.borrow_mut();
                        *c += 1;
                        *c
                    };
                    let path = tmp.join(format!("mut-{n}.sh"));
                    fs::write(&path, &mutated).expect("write mutated");
                    let resp = bash_worker
                        .borrow_mut()
                        .request(&encode_bash_octal(&path.to_string_lossy()));
                    prop_assert_eq!(resp, "OK", "blank injection broke bash -n at {}", idx);
                }
                if !is_sh
                    && kind == 0
                    && !expected_dirty
                    && (idx == 0 || !lines[idx - 1].ends_with('`'))
                    && let Some(worker) = ps_worker.as_ref()
                {
                    let n = {
                        let mut c = counter.borrow_mut();
                        *c += 1;
                        *c
                    };
                    let path = tmp.join(format!("mut-{n}.ps1"));
                    fs::write(&path, &mutated).expect("write mutated ps1");
                    let resp = worker
                        .borrow_mut()
                        .request(&encode_base64(path.to_string_lossy().as_bytes()));
                    prop_assert_eq!(resp, "OK", "blank injection broke ps1 parse at {}", idx);
                }
                Ok(())
            },
        )
        .unwrap();
}
