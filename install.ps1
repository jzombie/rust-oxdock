# Install the OxDock binary from GitHub releases. Thin fetcher only:
# every install decision lives in install.oxfile, executed below with
# the fetched binary.
#
# Piped stdin is saved to a scratch file and bridged to install.oxfile
# as OXDOCK_PIPED_SCRIPT.
#
# Content-addressed local cache: the first run downloads and verifies,
# later runs reuse the cached tarball after re-verifying its hash, so
# reruns need no network once warm.
# Override the cache root with OXDOCK_CACHE_DIR.

# =====================================================================
# Install with the default product, or set $env:OXDOCK_PRODUCT.
#
#   powershell -c "(irm https://github.com/jzombie/rust-oxdock/releases/latest/download/install.ps1) | iex"
#
# That copy is the newest release's own script: saved and
# run later, it still installs the release it was fetched with.
#
# Pin an exact release by taking this script from that
# release's tag: the script installs its baked release:
#
#   powershell -c "(irm https://github.com/jzombie/rust-oxdock/releases/download/v1.2.3/install.ps1) | iex"
#
# Asset downloads inside are bounded by INSTALL_DOWNLOAD_TIMEOUT
# (seconds, default 60). The stub fetch itself is interactive:
# Ctrl+C stops a stalled download. Run via the wrapped form above. .\install.ps1 directly fails
# under the default execution policy ("running scripts is disabled
# on this system").
# On Windows PowerShell 5.1 without TLS 1.2 enabled, put a
# SecurityProtocol assignment adding Tls12 (-bor) inside the -c
# payload, before the irm call:
#   [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12;
# =====================================================================
# Pass INSTALL_DIR to choose the destination; the installer defaults
# it when absent.
#
# Pass OXDOCK_PRODUCT to choose the release product (default
# `oxdock`; `oxdock-render` installs the renderer). The asset and
# the installed stem both follow the product unless OXDOCK_BINARY_NAME
# overrides the stem. Non-interpreter products fetch the `oxdock`
# asset as an ephemeral engine; it runs the installer and is never
# placed.
#
# Pass OXDOCK_BINS to choose which tarball members to place
# (space-separated basenames, `.exe` optional on Windows; default
# places the whole product). The primary takes the OXDOCK_BINARY_NAME
# stem, companions keep their tarball names. Unknown names fail
# listing the tarball members.
#
# Pass OXDOCK_BINARY_NAME to choose the installed stem (default
# follows the product; the installer appends `.exe` on Windows). CI passes
# `oxdock-engine` to free the bare name for a binary under test.
#
# Point OXDOCK_ENGINE at a branch-built binary to run the installer
# with it instead of the downloaded release (CI smoke proves behavior
# fixes before any release ships them). The asset still downloads and
# verifies; only the execution engine swaps.
#
# Point OXDOCK_RELEASE_BASE at a mirror root (no trailing slash) to
# fetch the asset and checksums from elsewhere; CI smoke serves a
# staged branch build over loopback through it.

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

# PowerShell 5.1 defaults to TLS protocols modern servers
# reject; the connection then stalls silently.
if ($PSVersionTable.PSVersion.Major -lt 6) {
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
}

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

function Remove-VerbatimPrefix {
  param([string]$Path)
  if (-not $Path) { return $Path }
  if ($Path.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) { return '\\' + $Path.Substring(8) }
  if ($Path.StartsWith('\\?\')) { return $Path.Substring(4) }
  return $Path
}

$ReleaseBase = 'https://github.com/jzombie/rust-oxdock/releases/latest/download'

# Baked at generation time. The environment VERSION is never
# read: an ambient export cannot skew or break this install.
$Version = 'latest'

$CacheRoot = if ($env:OXDOCK_CACHE_DIR) { $env:OXDOCK_CACHE_DIR } else { Join-Path $HOME '.cache\oxdock' }
$CacheRoot = Remove-VerbatimPrefix $CacheRoot

# Authenticate downloads only to the configured server origin
# (CI bridges GITHUB_TOKEN; users never need one). The bases are
# configuration and may point at any host or mirror, so the
# token must never ride to an arbitrary origin: it attaches only
# over https to github.com or to $env:GITHUB_SERVER_URL (default
# https://github.com), and to nothing else, http included. An
# empty table sends no headers.
function Get-AuthHeaders {
  param([string]$Url)
  $headers = @{}
  if (-not $env:GITHUB_TOKEN) { return $headers }
  $server = if ($env:GITHUB_SERVER_URL) { $env:GITHUB_SERVER_URL.TrimEnd('/') } else { 'https://github.com' }
  $toServer = $server.StartsWith('https://') -and $Url.StartsWith("$server/")
  if ($Url -like 'https://github.com/*' -or $toServer) { $headers['Authorization'] = "Bearer $($env:GITHUB_TOKEN)" }
  return $headers
}

# The baked version word is the cache key: 'latest' for an
# unpinned copy, the exact tag otherwise. An explicit
# OXDOCK_RELEASE_BASE wins the base; the key stays baked.
# The sums refresh before the warm check below keeps the latest
# cache honest: its key never changes, so without it a warm run
# would serve the first release it ever fetched, forever.
if ($env:OXDOCK_RELEASE_BASE) {
  $Base = $env:OXDOCK_RELEASE_BASE.TrimEnd('/')
} else {
  $Base = $ReleaseBase
}

# Install name and expected version ride through untouched: the
# single strip lives in install.oxfile, never here. The product
# selects the asset; the stem defaults to the product so each release
# installs under its own name unless OXDOCK_BINARY_NAME says
# otherwise.
$Product = if ($env:OXDOCK_PRODUCT) { $env:OXDOCK_PRODUCT } else { 'oxdock' }
$RawName = if ($env:OXDOCK_BINARY_NAME) { $env:OXDOCK_BINARY_NAME } else { $Product }

if ($Product -notmatch '^[A-Za-z0-9][A-Za-z0-9_-]*$') { throw "invalid OXDOCK_PRODUCT '$Product' (want a product slug: leading letter or digit, then letters, digits, '_' or '-')" }
# Emulated x64 PowerShell on ARM64 Windows reports AMD64 through
# PROCESSOR_ARCHITECTURE; the W6432 variable carries the native
# architecture underneath emulation, so it wins when present.
$Arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }

$ArchTarget = switch ($Arch) {
  'AMD64' { 'x86_64-pc-windows-msvc' }

  'ARM64' { 'aarch64-pc-windows-msvc' }

  default { Write-Error "unsupported platform: $Arch"; return }
}

$Asset = "$Product-$ArchTarget.tar.gz"

# Non-interpreter products cannot run the installer logic themselves:
# the interpreter tarball rides along as an ephemeral engine. It is
# unpacked to scratch and executed, never placed: only the product
# members land in the destination. An explicit OXDOCK_ENGINE wins and
# skips this download. Mirrors install.oxfile PRODUCT_CHECKS_VERSION:
# only "oxdock" interprets.
$EngineAsset = "oxdock-$ArchTarget.tar.gz"
$NeedsEngine = ($Product -ne 'oxdock') -and (-not $env:OXDOCK_ENGINE)

$VDir = Join-Path $CacheRoot $Version

New-Item -ItemType Directory -Force -Path $VDir | Out-Null

# Exact-field checksum lookup: the name field must equal the
# asset (after the optional `*` binary marker), never merely
# contain it, so a suffix-colliding sibling asset cannot verify
# ours. Returns the hash field, or $null when absent.
function Get-SumHash {
  param([string]$SumsPath, [string]$Name)
  $line = (Get-Content $SumsPath) | Where-Object {
    $parts = $_ -split '\s+', 2
    $parts.Count -eq 2 -and $parts[1].TrimStart('*') -ceq $Name
  } | Select-Object -First 1
  if (-not $line) { return $null }
  return ($line -split '\s+')[0]
}

function Test-CachedAsset {
  $sums = Join-Path $VDir 'SHA256SUMS'

  $path = Join-Path $VDir $Asset

  $logic = Join-Path $VDir 'install.oxfile'

  $stub = Join-Path $VDir 'install.ps1'

  # The executing stubs themselves are part of the warm contract: a
  # cache warmed by the other stub, or by a release predating bundled
  # installers, repopulates instead of handing off to a file that is
  # not there. Both stubs verify against the cached sums, so a cache
  # refreshed by the other shell (whose sums may have moved) heals
  # here instead of bricking at the handoff. The oxfile verifies
  # too, unless an explicit OXDOCK_OXFILE_URL override supplied it.
  $stubSh = Join-Path $VDir 'install.sh'
  if (-not (Test-Path $path) -or -not (Test-Path $sums) -or -not (Test-Path $logic) -or -not (Test-Path $stub) -or -not (Test-Path $stubSh)) { return $false }
  $expected = Get-SumHash $sums $Asset
  if (-not $expected) { return $false }
  $actual = (Get-FileHash $path -Algorithm SHA256).Hash

  if ($expected.ToLowerInvariant() -ne $actual.ToLowerInvariant()) { return $false }

  foreach ($stubName in @('install.ps1', 'install.sh')) {
    $stubWantEarly = Get-SumHash $sums $stubName
    if (-not $stubWantEarly) { return $false }
    $stubGotEarly = (Get-FileHash (Join-Path $VDir $stubName) -Algorithm SHA256).Hash
    if ($stubWantEarly.ToLowerInvariant() -ne $stubGotEarly.ToLowerInvariant()) { return $false }
  }

  if (-not $env:OXDOCK_OXFILE_URL) {
    $logicWant = Get-SumHash $sums 'install.oxfile'
    if (-not $logicWant) { return $false }
    $logicGot = (Get-FileHash $logic -Algorithm SHA256).Hash
    if ($logicWant.ToLowerInvariant() -ne $logicGot.ToLowerInvariant()) { return $false }
  }

  # Warm only when every needed asset verifies: warm runs never touch
  # network, so a missing or corrupt interpreter asset repopulates
  # like the product one.
  if ($NeedsEngine) {
    $enginePath = Join-Path $VDir $EngineAsset
    if (-not (Test-Path $enginePath)) { return $false }
    $engineExpected = Get-SumHash $sums $EngineAsset
    if (-not $engineExpected) { return $false }
    $engineActual = (Get-FileHash $enginePath -Algorithm SHA256).Hash
    if ($engineExpected.ToLowerInvariant() -ne $engineActual.ToLowerInvariant()) { return $false }
  }

  return $true
}

# One unpack shape for product and engine alike: stage into a fresh
# dir and resolve the named exe. The tarballs carry `.exe`
# names, so the stem plus extension is the probe. Fails closed when
# the tarball held nothing expected.
function Expand-TarballExe {
  param([string]$Asset, [string]$Dest, [string]$Stem, [string]$Label)
  New-Item -ItemType Directory -Force -Path $Dest | Out-Null
  tar.exe -xzf (Join-Path $VDir $Asset) -C $Dest
  if ($LASTEXITCODE -ne 0) { throw "tar.exe failed unpacking $Asset with exit code $LASTEXITCODE" }
  $candidate = Join-Path $Dest "$Stem.exe"
  if (-not (Test-Path $candidate -PathType Leaf)) { throw "no $Label unpacked from $Asset" }
  return $candidate
}

# Same hash as last time means same bytes: reuse the cached tarball
# after re-verifying it. Anything missing or mismatched falls through
# to a fresh download, so a corrupt cache heals itself. Direct fd
# writes: Write-Warning follows stdout when stdout is redirected, so
# pipe captures would miss the announcement.
# Latest mode re-checks the published checksums before trusting
# a warm cache. Tag-pinned copies skip the network entirely and
# stay offline-warm.
$LatestStale = $false
$probeSumsBytes = $null
$cachedSums = Join-Path $VDir 'SHA256SUMS'
if ($Version -eq 'latest' -and -not $env:OXDOCK_STUB_ACTIVE -and (Test-Path -LiteralPath $cachedSums)) {
  $sumsTmp = Join-Path ([IO.Path]::GetTempPath()) "oxdock-sums-$([Guid]::NewGuid())"
  try {
    Invoke-DownloadFile "$Base/SHA256SUMS" $sumsTmp { param($u) Get-AuthHeaders $u }
    $probeSumsBytes = [IO.File]::ReadAllBytes($sumsTmp)
    if ((Get-FileHash -LiteralPath $sumsTmp -Algorithm SHA256).Hash -ne (Get-FileHash -LiteralPath $cachedSums -Algorithm SHA256).Hash) { $LatestStale = $true }
  } finally {
    Remove-Item -Force $sumsTmp -ErrorAction SilentlyContinue
  }
}

# Unpinned copies resolve the bundled-stub handoff before the warm
# check: this cache key never holds the payload (the pinned child
# caches it under its tag), so testing the payload here would miss
# on every warm run. A verified cached stub hands off with zero
# downloads; a cold or stale one fetches only the sums and the stub
# into a temp dir (reusing the probe's sums when it fetched them),
# verifies, and only then moves them into the cache, so a tampered
# download never persists unverified. The outer copy prints no
# download line of its own. A bundle with no stub entry falls
# through to the warm check and full population below. The handoff
# block further down drains stdin and invokes the verified stub.
$handedOffEarly = $false
if ($Version -eq 'latest' -and -not $env:OXDOCK_STUB_ACTIVE) {
  $cachedStub = Join-Path $VDir 'install.ps1'
  $stubWarm = $false
  if (-not $LatestStale -and (Test-Path -LiteralPath $cachedSums) -and (Test-Path -LiteralPath $cachedStub)) {
    $stubWantWarm = Get-SumHash $cachedSums 'install.ps1'
    if ($stubWantWarm) {
      $stubGotWarm = (Get-FileHash -LiteralPath $cachedStub -Algorithm SHA256).Hash
      if ($stubWantWarm.ToLowerInvariant() -eq $stubGotWarm.ToLowerInvariant()) { $stubWarm = $true }
    }
  }

  if ($stubWarm) {
    $handedOffEarly = $true
  } else {
    $tmpEarly = Join-Path ([IO.Path]::GetTempPath()) "oxdock-early-$([Guid]::NewGuid())"

    New-Item -ItemType Directory -Force -Path $tmpEarly | Out-Null
    try {
      if ($null -ne $probeSumsBytes) {
        [IO.File]::WriteAllBytes((Join-Path $tmpEarly 'SHA256SUMS'), $probeSumsBytes)
      } else {
        Invoke-DownloadFile "$base/SHA256SUMS" (Join-Path $tmpEarly 'SHA256SUMS') { param($u) Get-AuthHeaders $u }
      }

      $stubWantEarly = Get-SumHash (Join-Path $tmpEarly 'SHA256SUMS') 'install.ps1'
      if ($stubWantEarly) {
        Invoke-DownloadFile "$base/install.ps1" (Join-Path $tmpEarly 'install.ps1') { param($u) Get-AuthHeaders $u }

        $stubGotEarly = (Get-FileHash (Join-Path $tmpEarly 'install.ps1') -Algorithm SHA256).Hash
        if ($stubWantEarly.ToLowerInvariant() -ne $stubGotEarly.ToLowerInvariant()) { throw "installer stub failed verification" }

        Move-Item (Join-Path $tmpEarly 'SHA256SUMS') (Join-Path $VDir 'SHA256SUMS') -Force

        Move-Item (Join-Path $tmpEarly 'install.ps1') (Join-Path $VDir 'install.ps1') -Force

        $handedOffEarly = $true
      }
    } finally {
      Remove-Item -Recurse -Force $tmpEarly -ErrorAction SilentlyContinue
    }
  }
}

if (-not $handedOffEarly) {
  if ((Test-CachedAsset) -and -not $LatestStale) {
    [Console]::Error.WriteLine("using cached $PRODUCT $VERSION")
  } else {
    [Console]::Error.WriteLine("downloading $PRODUCT $VERSION")

    $tmp = Join-Path ([IO.Path]::GetTempPath()) "oxdock-install-$([Guid]::NewGuid())"

    New-Item -ItemType Directory -Force -Path $tmp | Out-Null
    try {
      Invoke-DownloadFile "$base/$Asset" (Join-Path $tmp 'asset.tar.gz') { param($u) Get-AuthHeaders $u }

      # Ephemeral interpreter for non-interpreter products, cached
      # beside the product below. Never placed: only executed.
      if ($NeedsEngine) {
        Invoke-DownloadFile "$base/$EngineAsset" (Join-Path $tmp 'engine.tar.gz') { param($u) Get-AuthHeaders $u }
      }

      Invoke-DownloadFile "$base/SHA256SUMS" (Join-Path $tmp 'SHA256SUMS') { param($u) Get-AuthHeaders $u }

      $expected = Get-SumHash (Join-Path $tmp 'SHA256SUMS') $Asset
      if (-not $expected) { throw "asset $Asset missing from SHA256SUMS" }

      $actual = (Get-FileHash (Join-Path $tmp 'asset.tar.gz') -Algorithm SHA256).Hash
      if ($expected.ToLowerInvariant() -ne $actual.ToLowerInvariant()) { throw "checksum mismatch for $Asset" }

      # The engine tarball verifies against the same checksums file,
      # which is why this runs after its download above.
      if ($NeedsEngine) {
        $engineExpected = Get-SumHash (Join-Path $tmp 'SHA256SUMS') $EngineAsset
        if (-not $engineExpected) { throw "asset $EngineAsset missing from SHA256SUMS" }

        $engineActual = (Get-FileHash (Join-Path $tmp 'engine.tar.gz') -Algorithm SHA256).Hash
        if ($engineExpected.ToLowerInvariant() -ne $engineActual.ToLowerInvariant()) { throw "checksum mismatch for $EngineAsset" }
      }

      # Installer logic rides with the release bundle. An explicit
      # OXDOCK_OXFILE_URL wins over the bundle (pre-merge testing,
      # mirrors). Fetched here, inside population, so warm runs never
      # touch network.
      if ($env:OXDOCK_OXFILE_URL) {
        Invoke-DownloadFile $env:OXDOCK_OXFILE_URL (Join-Path $tmp 'install.oxfile') { param($u) Get-AuthHeaders $u }
      } else {
        Invoke-DownloadFile "$base/install.oxfile" (Join-Path $tmp 'install.oxfile') { param($u) Get-AuthHeaders $u }
      }

      # The bundled stubs travel beside everything else so execution
      # below hands off to logic matching the engine version, and so a
      # cache warmed by one stub serves the other: every supported release
      # lists both. A missing entry fails closed at verification.
      Invoke-DownloadFile "$base/install.ps1" (Join-Path $tmp 'install.ps1') { param($u) Get-AuthHeaders $u }

      Invoke-DownloadFile "$base/install.sh" (Join-Path $tmp 'install.sh') { param($u) Get-AuthHeaders $u }

      Move-Item (Join-Path $tmp 'asset.tar.gz') (Join-Path $VDir $Asset) -Force

      if ($NeedsEngine) {
        Move-Item (Join-Path $tmp 'engine.tar.gz') (Join-Path $VDir $EngineAsset) -Force
      }

      Move-Item (Join-Path $tmp 'SHA256SUMS') (Join-Path $VDir 'SHA256SUMS') -Force

      Move-Item (Join-Path $tmp 'install.oxfile') (Join-Path $VDir 'install.oxfile') -Force

      Move-Item (Join-Path $tmp 'install.ps1') (Join-Path $VDir 'install.ps1') -Force

      Move-Item (Join-Path $tmp 'install.sh') (Join-Path $VDir 'install.sh') -Force
    } finally {
      Remove-Item -Recurse -Force $tmp
    }
  }
}

# Hand off to the release-bundled installer: the executed logic always
# matches the engine version, and warm runs keep working because the
# bundled copy lives in the cache beside everything else. The flag
# prevents re-entry: the re-executed copy skips this block. Digest
# verification fails closed when the entry is missing or mismatched.
if (-not $env:OXDOCK_STUB_ACTIVE) {
  $stubWant = Get-SumHash (Join-Path $VDir 'SHA256SUMS') 'install.ps1'
  if (-not $stubWant) { throw "installer stub missing from SHA256SUMS" }

  $stubGot = (Get-FileHash (Join-Path $VDir 'install.ps1') -Algorithm SHA256).Hash
  if ($stubWant.ToLowerInvariant() -ne $stubGot.ToLowerInvariant()) { throw "installer stub failed verification" }

  # Stdin capture, no decisions: collect any piped input and bridge that
  # file for the oxfile below as OXDOCK_PIPED_SCRIPT, which alone decides
  # run vs install. Captured here, after verification, so a failed handoff
  # leaves nothing behind; the re-executed copy below inherits the bridge
  # instead of draining again. Pipeline input belongs to this invocation:
  # it never crosses an `&` file call, so only this process can read it
  # (`irm ... | iex` lands here with none and installs as before).
  # Pipeline objects arrive via $input, which console-stdin redirection
  # never sees: a piped string lives in $input while [Console]::In sits
  # at EOF, so $input is read first and redirected bytes only as
  # fallback. A TTY is never drained.
  $env:OXDOCK_PIPED_SCRIPT = $null

  $stdinText = [string]::Join("`n", @($input))
  if ([string]::IsNullOrWhiteSpace($stdinText) -and [Console]::IsInputRedirected) {
    $stdinText = [Console]::In.ReadToEnd()
  }

  if (-not [string]::IsNullOrWhiteSpace($stdinText)) {
    $pipedDir = Join-Path ([IO.Path]::GetTempPath()) "oxdock-piped-$([Guid]::NewGuid())"

    New-Item -ItemType Directory -Force -Path $pipedDir | Out-Null

    $stdinFile = Join-Path $pipedDir 'piped.oxfile'

    [IO.File]::WriteAllText($stdinFile, $stdinText)

    $env:OXDOCK_PIPED_SCRIPT = $stdinFile
  }

  # Interactive consoles confirm the destination in the oxfile: export
  # the flag only with a console behind stdin. Re-probed, never
  # inherited: under ConPTY the session is interactive with no
  # redirection, under pipes the stdin drain above already decided
  # piped vs install, so the answer matches on re-entry.
  if ([Environment]::UserInteractive -and -not [Console]::IsInputRedirected) {
    $env:OXDOCK_INTERACTIVE = 'true'
  }

  $env:OXDOCK_STUB_ACTIVE = '1'

  # In-memory handoff: the outer stub arrived via iex, and invoking the
  # cached file as a path would trip Restricted execution policy on
  # vanilla Windows (plus any GPO-enforced policy a process-scope
  # bypass cannot relax). Compiling the verified content to a
  # scriptblock keeps every stage in memory, so no session mutation is
  # needed. Stdin was already bridged to a file above and travels via
  # env, so no pipeline state crosses this call. Native binaries below
  # are unaffected by script policy either way.
  & ([scriptblock]::Create((Get-Content -Raw -LiteralPath (Join-Path $VDir 'install.ps1'))))
  if ($LASTEXITCODE -ne 0) { throw "installer failed with exit code $LASTEXITCODE" }
  return
}

# Provenance for smoke forensics: which oxfile payload executes below
# and its digest. A version-skewed payload names its source here
# instead of surfacing as a bare parse error downstream.
$oxfileSrc = if ($env:OXDOCK_OXFILE_URL) { $env:OXDOCK_OXFILE_URL } else { "release $Version" }

$oxfileDigest = (Get-FileHash (Join-Path $VDir 'install.oxfile') -Algorithm SHA256).Hash

[Console]::Error.WriteLine("installer oxfile: $oxfileSrc $oxfileDigest")

$Expected = Get-SumHash (Join-Path $VDir 'SHA256SUMS') $Asset
if (-not $Expected) { throw "asset $Asset missing from SHA256SUMS" }

# The installer runs from the cache, never the network.
$tmp = Join-Path ([IO.Path]::GetTempPath()) "oxdock-install-$([Guid]::NewGuid())"

New-Item -ItemType Directory -Force -Path $tmp | Out-Null
try {
  Copy-Item (Join-Path $VDir 'install.oxfile') (Join-Path $tmp 'install.oxfile') -Force

  New-Item -ItemType Directory -Force -Path (Join-Path $tmp 'x') | Out-Null

  tar.exe -xzf (Join-Path $VDir $Asset) -C (Join-Path $tmp 'x')
  if ($LASTEXITCODE -ne 0) { throw "tar.exe failed unpacking $Asset with exit code $LASTEXITCODE" }

  $env:OXDOCK_ASSET = (Join-Path $VDir $Asset)

  # The product tarball holds every binary of the product: bridge the
  # full member inventory plus the primary's tarball name, so the
  # installer places any subset by name with no pattern assumptions.
  # Fail closed when the tarball held nothing expected.
  $env:OXDOCK_BIN = Expand-TarballExe $Asset (Join-Path $tmp 'x') $Product 'binary'
  $env:OXDOCK_SIBLING_DIR = (Join-Path $tmp 'x')
  $env:OXDOCK_MEMBERS = ((Get-ChildItem (Join-Path $tmp 'x\*') -File | ForEach-Object { $_.Name }) -join "`n")
  $env:OXDOCK_PRIMARY = (Split-Path $env:OXDOCK_BIN -Leaf)

  # Ephemeral interpreter for non-interpreter products: unpacked
  # beside the product, executed below, never placed.
  if ($NeedsEngine) {
    $EngineCandidate = Expand-TarballExe $EngineAsset (Join-Path $tmp 'engine') 'oxdock' 'interpreter'
  }

  # Destination default lives here in native shell; empty keeps the
  # installer's loud gate. The engine normalizes separators itself.
  if ($env:INSTALL_DIR) { $env:OXDOCK_DIR = Remove-VerbatimPrefix $env:INSTALL_DIR } elseif ($env:LOCALAPPDATA) { $env:OXDOCK_DIR = Join-Path $env:LOCALAPPDATA 'Microsoft\WindowsApps' }

  $env:OXDOCK_SHA = $Expected

  $env:OXDOCK_VERSION = $Version

  $env:OXDOCK_BINARY_NAME = $RawName

  $env:OXDOCK_PRODUCT = $Product

  $env:OXDOCK_EXPECTED_VERSION = $Version

  $env:OXDOCK_SKIP_DOWNLOAD = 'false'

  # An explicit OXDOCK_ENGINE runs the installer instead of the
  # unpacked release; it must name an existing file, and fails closed
  # otherwise. A non-interpreter product without one runs under the
  # ephemeral interpreter unpacked above.
  # Resolve relative to the caller's directory: execution below runs
  # from the scratch dir, where a relative path would no longer point
  # at the engine.
  $Engine = if ($env:OXDOCK_ENGINE) { $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($env:OXDOCK_ENGINE) } elseif ($NeedsEngine) { $EngineCandidate } else { $env:OXDOCK_BIN }

  if (-not (Test-Path $Engine)) { throw "installer engine missing: $Engine" }

  Push-Location $tmp
  try {
    # Absolute script path: the engine resolves relative script names
    # against the workspace root, which would run the checkout's copy
    # instead of the fetched payload above.
    & $Engine (Join-Path $tmp 'install.oxfile')

    $code = $LASTEXITCODE

    if ($code -ne 0) { throw "installer failed with exit code $code" }

    # CI tail under the proof binary: the oxfile above verified and
    # placed; re-running the same file with SKIP=1 verifies placement
    # and publishes PATH before the directory lands on it. The proof
    # binary is the fresh install when it interprets (oxdock), else
    # the ephemeral engine that placed the product. Gated here on the
    # PATH file as well (the oxfile owns the version gate), and never
    # in piped-run mode: nothing was placed there, so no fresh binary
    # exists. Off-runner installs skip silently either way.
    if (-not $env:OXDOCK_PIPED_SCRIPT -and $env:GITHUB_PATH -and (Test-Path $env:GITHUB_PATH -PathType Leaf)) {
      $TailBin = $Engine
      if ($Product -eq 'oxdock') {
        $RawName = if ($env:OXDOCK_BINARY_NAME) { $env:OXDOCK_BINARY_NAME } else { $Product }

        if ($RawName -like '*.exe') {
          $Fresh = Join-Path $env:OXDOCK_DIR $RawName
        } else {
          $Fresh = Join-Path $env:OXDOCK_DIR "$RawName.exe"
        }

        $TailBin = $Fresh
      }

      $env:OXDOCK_EXPECTED_VERSION = $Version
      $env:OXDOCK_SKIP_DOWNLOAD = 'true'

      try {
        & $TailBin (Join-Path $tmp 'install.oxfile')

        $freshCode = $LASTEXITCODE

        if ($freshCode -ne 0) { throw "installer failed with exit code $freshCode (fresh tail)" }
      } finally {
        $env:OXDOCK_SKIP_DOWNLOAD = $null
      }
    }
  } finally {
    # Restore first: deleting the working directory while standing
    # inside it fails as in use and would mask the real error.
    Pop-Location

    # The handoff bridged a piped script through its own directory
    # outside the scratch space above: unlink it here, on success and
    # failure alike. The empty-parent check keeps this from touching
    # anything it did not create.
    if ($env:OXDOCK_PIPED_SCRIPT -and (Test-Path $env:OXDOCK_PIPED_SCRIPT -PathType Leaf)) {
      Remove-Item -Force $env:OXDOCK_PIPED_SCRIPT

      $pipedParent = Split-Path $env:OXDOCK_PIPED_SCRIPT -Parent
      if ($pipedParent -and (Test-Path $pipedParent) -and @(Get-ChildItem $pipedParent -Force).Count -eq 0) {
        Remove-Item -Force $pipedParent
      }
    }
  }
} finally {
  Remove-Item -Recurse -Force $tmp
}
