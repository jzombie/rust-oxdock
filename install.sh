#!/usr/bin/env bash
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
# Install with the default product, or set OXDOCK_PRODUCT.
#
#   curl -fsSL https://github.com/jzombie/rust-oxdock/releases/latest/download/install.sh | bash
#
# That copy is the newest release's own script: saved and
# run later, it still installs the release it was fetched with.
#
# Pin an exact release by taking this script from that
# release's tag: the script installs its baked release:
#
#   curl -fsSL https://github.com/jzombie/rust-oxdock/releases/download/v1.2.3/install.sh | bash
#
# Asset downloads inside are bounded by INSTALL_DOWNLOAD_TIMEOUT
# (seconds, default 60). The stub fetch itself is interactive:
# Ctrl+C stops a stalled download. The script body runs inside
# main(), invoked on the last line, so a truncated pipe executes
# nothing.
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

main() {
set -euo pipefail

RELEASE_BASE='https://github.com/jzombie/rust-oxdock/releases/latest/download'

# Baked at generation time. The environment VERSION is never
# read: an ambient export cannot skew or break this install.
VERSION="latest"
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

CACHE_DIR="${OXDOCK_CACHE_DIR:-$HOME/.cache/oxdock}"

# Authenticate downloads only to the configured server origin
# (CI bridges GITHUB_TOKEN; users never need one). The bases are
# configuration and may point at any host or mirror, so the
# token must never ride to an arbitrary origin: it attaches only
# over https to github.com or to $GITHUB_SERVER_URL (default
# https://github.com), and to nothing else, http included. A
# function, not a flags string: quoted flag strings word-split
# into garbage on expansion. The URL is always argument 1.
gh_curl() {
  local url="$1"
  local download_timeout="${DOWNLOAD_TIMEOUT:-60}"
  local proto proto_redir
  case "$url" in
    https://*) proto='=https'; proto_redir='=https' ;;
    http://*) proto='=http,https'; proto_redir='=http,https' ;;
    file://*) proto='=file'; proto_redir='=file' ;;
    *) echo "unsupported URL scheme: $url" >&2; return 1 ;;
  esac
  local server="${GITHUB_SERVER_URL:-https://github.com}"
  server="${server%/}"
  # Only an https origin with a host may receive the token: an
  # http:// server or a bare https:// falls to an origin no
  # download URL starts with.
  case "$server" in
    https://?*) ;;
    *) server='https://invalid.invalid' ;;
  esac
  if [ -n "${GITHUB_TOKEN:-}" ]; then
    case "$url" in
      https://github.com/* | "$server"/*) curl -sSL --connect-timeout "$download_timeout" --speed-limit 1024 --speed-time "$download_timeout" --max-redirs 10 --proto "$proto" --proto-redir "$proto_redir" -H "Authorization: Bearer $GITHUB_TOKEN" "$@" ;;

      *) curl -sSL --connect-timeout "$download_timeout" --speed-limit 1024 --speed-time "$download_timeout" --max-redirs 10 --proto "$proto" --proto-redir "$proto_redir" "$@" ;;
    esac
  else
    curl -sSL --connect-timeout "$download_timeout" --speed-limit 1024 --speed-time "$download_timeout" --max-redirs 10 --proto "$proto" --proto-redir "$proto_redir" "$@"
  fi
}

download_to_file() {
  local url="$1" dest="$2" part="$2.part" rc code attempt
  # Transient statuses (408/429/5xx) retry the whole transfer a
  # bounded number of times, mirroring the PowerShell helper:
  # release hosts answer blips with 503s that clear in seconds.
  # Stalls, resets, and other statuses fail on first sight.
  for attempt in 1 2 3 4; do
    rc=0
    code="$(gh_curl "$url" -o "$part" -w '%{http_code}')" || rc=$?
    if [ "$rc" -ne 0 ]; then
      rm -f "$part"
      return "$rc"
    fi
    case "$url:$code" in
      file://*:000 | http://*:200 | https://*:200)
        mv -f "$part" "$dest" || {
          rc=$?
          rm -f "$part"
          return "$rc"
        }
        return 0
        ;;
    esac
    case "$code" in
      408|429|500|502|503|504)
        if [ "$attempt" -lt 4 ]; then
          rm -f "$part"
          sleep "$attempt"
          continue
        fi
        ;;
    esac
    echo "download failed: $url : HTTP $code" >&2
    rm -f "$part"
    return 22
  done
}

# The baked version word is the cache key: "latest" for an
# unpinned copy, the exact tag otherwise. An explicit
# OXDOCK_RELEASE_BASE wins the base; the key stays baked.
# The sums refresh before the warm check below keeps the latest
# cache honest: its key never changes, so without it a warm run
# would serve the first release it ever fetched, forever.
if [ -n "${OXDOCK_RELEASE_BASE:-}" ]; then
  base="${OXDOCK_RELEASE_BASE%/}"
else
  base="$RELEASE_BASE"
fi

# Install name and expected version ride through untouched: the
# single strip lives in install.oxfile (TEXT_TRIM_SUFFIX/PREFIX),
# never here. The product selects the asset; the stem defaults to the
# product so each release installs under its own name unless
# OXDOCK_BINARY_NAME says otherwise.

# Product-aware asset: every product ships one `<product>-<target>`
# tarball holding all of its binaries (sidecars ride along), so the
# download follows the product, never a hardcoded name.
PRODUCT="${OXDOCK_PRODUCT:-oxdock}"
RAW_NAME="${OXDOCK_BINARY_NAME:-$PRODUCT}"

case "$PRODUCT" in
  ''|*[!A-Za-z0-9_-]*|-*|_*) echo "invalid OXDOCK_PRODUCT '$PRODUCT' (want a product slug: leading letter or digit, then letters, digits, '_' or '-')" >&2; exit 1 ;;
esac
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) TARGET="aarch64-apple-darwin" ;;

  # Rosetta 2 translated shells report x86_64 on ARM64 Macs; the
  # hw.optional.arm64 sysctl still answers for the hardware, so a
  # translated shell takes the native ARM64 asset, never x86_64.
  Darwin-x86_64)
    if [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = "1" ]; then
      TARGET="aarch64-apple-darwin"
    else
      TARGET="x86_64-apple-darwin"
    fi ;;

  Linux-x86_64) TARGET="x86_64-unknown-linux-musl" ;;

  Linux-aarch64) TARGET="aarch64-unknown-linux-musl" ;;

  # Emulated shells lie about -m: x64 Git Bash on ARM64 Windows reports
  # x86_64, and msys does not forward PROCESSOR_ARCHITEW6432 into the
  # shell, so the usual variable tells are absent. Two independent host
  # signals remain: the kernel release carries an -ARM64 suffix, and the
  # SysArm32 system directory exists only on ARM64 Windows (checked
  # under both msys and Cygwin drive prefixes). W6432 stays as a
  # fallback for shells that forward it. The installed binary runs
  # outside the shell, so native always wins.
  MINGW64*-x86_64 | MSYS*-x86_64 | CYGWIN*-x86_64)
    if [ "${PROCESSOR_ARCHITEW6432:-}" = "ARM64" ]; then
      TARGET="aarch64-pc-windows-msvc"
    else
      case "$(uname -s)" in
        *-ARM64) TARGET="aarch64-pc-windows-msvc" ;;

        *)
          if [ -d "/c/Windows/SysArm32" ] || [ -d "/cygdrive/c/Windows/SysArm32" ]; then
            TARGET="aarch64-pc-windows-msvc"
          else
            TARGET="x86_64-pc-windows-msvc"
          fi ;;
      esac
    fi ;;

  MINGW64*-aarch64 | MSYS*-aarch64 | CYGWIN*-aarch64) TARGET="aarch64-pc-windows-msvc" ;;

  *) echo "unsupported platform: $(uname -s)-$(uname -m)" >&2; exit 1 ;;
esac

# Platform forensics: which detection inputs chose the asset below, so a
# mistargeted download names its cause instead of surfacing as a bare 404.
echo "platform: $(uname -s)-$(uname -m) target: $TARGET" >&2

ASSET="$PRODUCT-$TARGET.tar.gz"

# Non-interpreter products cannot run the installer logic themselves:
# the interpreter tarball rides along as an ephemeral engine. It is
# unpacked to scratch and executed, never placed: only the product
# members land in the destination. An explicit OXDOCK_ENGINE wins and
# skips this download. Mirrors install.oxfile PRODUCT_CHECKS_VERSION:
# only "oxdock" interprets.
ENGINE_ASSET="oxdock-$TARGET.tar.gz"
NEEDS_ENGINE=false
if [ "$PRODUCT" != "oxdock" ] && [ -z "${OXDOCK_ENGINE:-}" ]; then
  NEEDS_ENGINE=true
fi

VDIR="$CACHE_DIR/$VERSION"

mkdir -p "$VDIR"

verify_asset() {
  asset="$1"
  # Exact-field lookup: the name field must equal the asset (or
  # carry the `*` binary marker), never merely end with it, so a
  # suffix-colliding sibling asset cannot verify ours. The awk
  # END guard fails unless exactly one entry matched: zero
  # matches must not pass as an empty successful check.
  if command -v sha256sum >/dev/null 2>&1; then
    (cd "$VDIR" && awk -v a="$asset" '$2 == a || $2 == "*" a { print; n++ } END { exit (n != 1) }' SHA256SUMS 2>/dev/null | sha256sum -c - >/dev/null 2>&1)
  else
    (cd "$VDIR" && awk -v a="$asset" '$2 == a || $2 == "*" a { print; n++ } END { exit (n != 1) }' SHA256SUMS 2>/dev/null | shasum -a 256 -c - >/dev/null 2>&1)
  fi
}

# One unpack shape for product and engine alike: stage into a fresh
# dir, mark executable, resolve the named exe (tolerating the
# Windows `.exe` the tarball carries). Fails closed when the tarball
# held nothing expected.
unpack_tarball_exe() {
  local asset="$1" dest="$2" stem="$3" label="$4"
  local candidate
  mkdir -p "$dest"
  tar -xzf "$VDIR/$asset" -C "$dest"
  chmod +x "$dest"/"$stem"*
  candidate="$dest/$stem"
  if [ -f "${candidate}.exe" ]; then
    candidate="${candidate}.exe"
  fi
  [ -f "$candidate" ] || { echo "no $label unpacked from $asset" >&2; exit 1; }
  printf '%s' "$candidate"
}

# Drain a piped stdin capture once: a TTY is never drained, and
# under handoff re-entry the outer copy already drained, so the
# inherited capture stands. The bridged file travels by env.
drain_stdin() {
  if [ -n "${OXDOCK_STUB_ACTIVE:-}" ]; then
    return 0
  fi
  OXDOCK_PIPED_SCRIPT=""
  if [ ! -t 0 ]; then
    stdin_tmp=$(mktemp)

    trap 'rm -rf "${tmp:-}" "${stdin_tmp:-}"' EXIT

    cat > "$stdin_tmp"
    if [ -s "$stdin_tmp" ]; then
      OXDOCK_PIPED_SCRIPT="$stdin_tmp"
    else
      rm -f "$stdin_tmp"
    fi
  fi
}
# Same hash as last time means same bytes: reuse the cached tarball
# after re-verifying it. Anything missing or mismatched falls through
# to a fresh download, so a corrupt cache heals itself. The executing
# stub itself is part of the warm contract: a cache warmed by the other
# stub, or by a release predating bundled installers, repopulates
# instead of handing off to a file that is not there.
# Warm only when every needed asset verifies: warm runs never touch
# network, so a missing or corrupt interpreter asset repopulates like
# the product one.
engine_cached=true
if [ "$NEEDS_ENGINE" = true ]; then
  engine_cached=false
  if [ -f "$VDIR/$ENGINE_ASSET" ] && verify_asset "$ENGINE_ASSET"; then
    engine_cached=true
  fi
fi

# Warm integrity covers the whole cached payload, not just the
# product asset: both stubs must verify against the cached
# checksums (so a cache refreshed by the other shell, whose
# sums may have moved, repopulates instead of bricking at the
# handoff), and the oxfile must verify too unless an explicit
# OXDOCK_OXFILE_URL override supplied it. A mismatch anywhere
# falls through to a fresh download below, so the cache heals.
stubs_cached=false
if [ -f "$VDIR/install.sh" ] && [ -f "$VDIR/install.ps1" ] && verify_asset "install.sh" && verify_asset "install.ps1"; then
  stubs_cached=true
fi

oxfile_cached=false
if [ -f "$VDIR/install.oxfile" ]; then
  if [ -n "${OXDOCK_OXFILE_URL:-}" ]; then
    oxfile_cached=true
  elif verify_asset "install.oxfile"; then
    oxfile_cached=true
  fi
fi

# Latest mode re-checks the published checksums before trusting
# a warm cache. Tag-pinned copies skip the network entirely and
# stay offline-warm. The probe is skipped when no cached sums exist yet
# (the populate block below downloads them anyway) and in the
# re-executed stub, whose parent already probed this run.
latest_stale=false
probe_sums=""
if [ "$VERSION" = "latest" ] && [ -z "${OXDOCK_STUB_ACTIVE:-}" ] && [ -f "$VDIR/SHA256SUMS" ]; then
  probe_sums=$(gh_curl "$base/SHA256SUMS")

  cached_sums=$(cat "$VDIR/SHA256SUMS")
  if [ "$probe_sums" != "$cached_sums" ]; then
    latest_stale=true
  fi
fi

# Unpinned copies resolve the bundled-stub handoff before the warm
# check: this cache key never holds the payload (the pinned child
# caches it under its tag), so testing the payload here would miss
# on every warm run. A verified cached stub hands off with zero
# downloads; a cold or stale one fetches only the sums and the stub
# (reusing the probe's sums when it fetched them) and hands off, so
# the outer copy prints no download line of its own. A bundle with
# no stub entry (predating bundled installers) falls through to the
# warm check and full population below.
if [ "$VERSION" = "latest" ] && [ -z "${OXDOCK_STUB_ACTIVE:-}" ]; then
  if [ "$latest_stale" = false ] && [ -f "$VDIR/SHA256SUMS" ] && [ -f "$VDIR/install.sh" ] && verify_asset "install.sh"; then
    drain_stdin
    OXDOCK_STUB_ACTIVE=1
    export OXDOCK_STUB_ACTIVE
    export OXDOCK_PIPED_SCRIPT
    # No exec: the outer EXIT trap must fire to unlink the bridged
    # stdin capture. The child exits first, then this copy exits
    # with the child's code.
    rc=0
    bash "$VDIR/install.sh" || rc=$?
    exit "$rc"
  fi

  tmp=$(mktemp -d)

  trap 'rm -rf "$tmp"' EXIT

  if [ -n "$probe_sums" ]; then
    printf '%s\n' "$probe_sums" > "$tmp/SHA256SUMS"
  else
    download_to_file "$base/SHA256SUMS" "$tmp/SHA256SUMS"
  fi

  if awk -v a="install.sh" '$2 == a || $2 == "*" a { print; n++ } END { exit (n != 1) }' "$tmp/SHA256SUMS" >/dev/null 2>&1; then
    download_to_file "$base/install.sh" "$tmp/install.sh"
    if command -v sha256sum >/dev/null 2>&1; then
      (cd "$tmp" && awk -v a="install.sh" '$2 == a || $2 == "*" a { print; n++ } END { exit (n != 1) }' SHA256SUMS | sha256sum -c - >/dev/null) || { echo "installer stub failed verification" >&2; exit 1; }
    else
      (cd "$tmp" && awk -v a="install.sh" '$2 == a || $2 == "*" a { print; n++ } END { exit (n != 1) }' SHA256SUMS | shasum -a 256 -c - >/dev/null) || { echo "installer stub failed verification" >&2; exit 1; }
    fi
    mv "$tmp/SHA256SUMS" "$VDIR/SHA256SUMS"
    mv "$tmp/install.sh" "$VDIR/install.sh"
    drain_stdin
    OXDOCK_STUB_ACTIVE=1
    export OXDOCK_STUB_ACTIVE
    export OXDOCK_PIPED_SCRIPT
    rm -rf "$tmp"
    # No exec and no trap reset: the outer EXIT trap fires on exit
    # below to unlink the bridged stdin capture.
    rc=0
    bash "$VDIR/install.sh" || rc=$?
    exit "$rc"
  fi

  rm -rf "$tmp"

  trap - EXIT
fi

if [ "$latest_stale" = false ] && [ "$stubs_cached" = true ] && [ "$oxfile_cached" = true ] && [ -f "$VDIR/$ASSET" ] && [ -f "$VDIR/SHA256SUMS" ] && verify_asset "$ASSET" && [ "$engine_cached" = true ]; then
  echo "using cached $PRODUCT $VERSION" >&2
else
  echo "downloading $PRODUCT $VERSION" >&2
  if [ "$NEEDS_ENGINE" = true ]; then
    echo "downloading ephemeral interpreter for $PRODUCT install" >&2
  fi

  tmp=$(mktemp -d)

  trap 'rm -rf "$tmp"' EXIT

  base="${base%/}"

  # Download under the release filename: `sha256sum -c` resolves names
  # from the checksums file, so a renamed download would never verify.
  download_to_file "$base/$ASSET" "$tmp/$ASSET"

  # Ephemeral interpreter for non-interpreter products, verified and
  # cached beside the product below. Never placed: only executed.
  if [ "$NEEDS_ENGINE" = true ]; then
    download_to_file "$base/$ENGINE_ASSET" "$tmp/$ENGINE_ASSET"
  fi

  download_to_file "$base/SHA256SUMS" "$tmp/SHA256SUMS"

  # Installer logic rides with the release bundle. An explicit
  # OXDOCK_OXFILE_URL wins over the bundle (pre-merge testing,
  # mirrors). Fetched here, inside population, so warm runs never
  # touch network.
  if [ -n "${OXDOCK_OXFILE_URL:-}" ]; then
    download_to_file "$OXDOCK_OXFILE_URL" "$tmp/install.oxfile"
  else
    download_to_file "$base/install.oxfile" "$tmp/install.oxfile"
  fi

  # The bundled stubs travel beside everything else so execution below
  # hands off to logic matching the engine version, and so a cache warmed
  # by one stub serves the other: every supported release lists both. A
  # missing entry fails closed at verification.
  download_to_file "$base/install.sh" "$tmp/install.sh"

  download_to_file "$base/install.ps1" "$tmp/install.ps1"
  if command -v sha256sum >/dev/null 2>&1; then
    (cd "$tmp" && awk -v a="$ASSET" '$2 == a || $2 == "*" a { print; n++ } END { exit (n != 1) }' SHA256SUMS | sha256sum -c - >/dev/null)
  else
    (cd "$tmp" && awk -v a="$ASSET" '$2 == a || $2 == "*" a { print; n++ } END { exit (n != 1) }' SHA256SUMS | shasum -a 256 -c - >/dev/null)
  fi

  if [ "$NEEDS_ENGINE" = true ]; then
    if command -v sha256sum >/dev/null 2>&1; then
      (cd "$tmp" && awk -v a="$ENGINE_ASSET" '$2 == a || $2 == "*" a { print; n++ } END { exit (n != 1) }' SHA256SUMS | sha256sum -c - >/dev/null)
    else
      (cd "$tmp" && awk -v a="$ENGINE_ASSET" '$2 == a || $2 == "*" a { print; n++ } END { exit (n != 1) }' SHA256SUMS | shasum -a 256 -c - >/dev/null)
    fi
  fi

  mv "$tmp/$ASSET" "$VDIR/$ASSET"

  if [ "$NEEDS_ENGINE" = true ]; then
    mv "$tmp/$ENGINE_ASSET" "$VDIR/$ENGINE_ASSET"
  fi

  mv "$tmp/SHA256SUMS" "$VDIR/SHA256SUMS"

  mv "$tmp/install.oxfile" "$VDIR/install.oxfile"

  mv "$tmp/install.sh" "$VDIR/install.sh"

  mv "$tmp/install.ps1" "$VDIR/install.ps1"

  trap - EXIT

  rm -rf "$tmp"
fi

# Provenance for smoke forensics: which oxfile payload executes below
# and its digest. A version-skewed payload names its source here
# instead of surfacing as a bare parse error downstream.
oxfile_src="${OXDOCK_OXFILE_URL:-release $VERSION}"
if command -v sha256sum >/dev/null 2>&1; then
  oxfile_digest=$(sha256sum "$VDIR/install.oxfile" | cut -d' ' -f1)
else
  oxfile_digest=$(shasum -a 256 "$VDIR/install.oxfile" | cut -d' ' -f1)
fi

echo "installer oxfile: $oxfile_src $oxfile_digest" >&2

EXPECTED=$(awk -v a="$ASSET" '$2 == a || $2 == "*" a { print $1; exit }' "$VDIR/SHA256SUMS")

[ -n "$EXPECTED" ] || { echo "asset $ASSET missing from SHA256SUMS" >&2; exit 1; }

# The installer runs from the cache, never the network: population
# above stored the release's own logic beside its bytes.
tmp=$(mktemp -d)

trap 'rm -rf "$tmp"' EXIT

cp "$VDIR/install.oxfile" "$tmp/install.oxfile"

# Exact primary, tolerating the Windows `.exe` the tarball carries
# under Git Bash/MSYS (extensionless probes must not leak into
# PRIMARY, or the oxfile demotes the primary to a sidecar).
BIN=$(unpack_tarball_exe "$ASSET" "$tmp/x" "$PRODUCT" "binary")

# The product tarball holds every binary of the product: bridge the
# full member inventory (newline-separated basenames) plus the
# primary's tarball name, so the installer places any subset by name
# with no pattern assumptions. Newline-separated, so spaces in the
# scratch path never split an entry.
SIBLING_DIR="$tmp/x"
PRIMARY=$(basename "$BIN")
MEMBERS=""
for f in "$tmp"/x/*; do
  if [ -f "$f" ]; then
    if [ -z "$MEMBERS" ]; then
      MEMBERS=$(basename "$f")
    else
      MEMBERS="$MEMBERS
$(basename "$f")"
    fi
  fi
done

# Ephemeral interpreter for non-interpreter products: unpacked
# beside the product, executed below, never placed.
if [ "$NEEDS_ENGINE" = true ]; then
  ENGINE_CANDIDATE=$(unpack_tarball_exe "$ENGINE_ASSET" "$tmp/engine" "oxdock" "interpreter")
fi

# INSTALL_DIR passes through untouched (possibly unset): the name
# mapping lives here because only the stub knows both sides.
# An explicit OXDOCK_ENGINE runs the installer instead of the unpacked
# release; it must name an executable file, and fails closed otherwise.
ENGINE="$BIN"
if [ -n "${OXDOCK_ENGINE:-}" ]; then

  # Resolve relative to the caller's directory: execution below runs
  # from the scratch dir, where a relative path would no longer point
  # at the engine.
  case "$OXDOCK_ENGINE" in
    /*|[A-Za-z]:*) ENGINE="$OXDOCK_ENGINE" ;;

    *) ENGINE="$PWD/$OXDOCK_ENGINE" ;;
  esac
elif [ "$NEEDS_ENGINE" = true ]; then
  ENGINE="$ENGINE_CANDIDATE"
fi

[ -x "$ENGINE" ] || { echo "installer engine is not executable: $ENGINE" >&2; exit 1; }

# Destination default lives here in native shell; empty keeps the
# installer's loud gate instead of rooted garbage. Under Git Bash the
# msys HOME shadows the real profile, so Windows takes the same
# WindowsApps default as install.ps1 instead of $HOME/.local/bin.
OXDOCK_DIR="${INSTALL_DIR:-}"
case "$(uname -s)" in
  MINGW64*|MSYS*|CYGWIN*)
    if [ -z "$OXDOCK_DIR" ] && [ -n "${LOCALAPPDATA:-}" ]; then
      OXDOCK_DIR="$LOCALAPPDATA\Microsoft\WindowsApps"
    fi

    ;;

  *)
    if [ -z "$OXDOCK_DIR" ] && [ -n "${HOME:-}" ]; then
      OXDOCK_DIR="$HOME/.local/bin"
    fi

    ;;
esac

# A function so piped delivery is fully read before the drain runs;
# straight-line code would let it swallow unread script tail. The
# handoff lives in here, after the drain, for the same reason: a
# top-level exec would re-run the prologue below against a stdin
# offset in the middle of the script, and the re-executed copy would
# bridge stub tail as a user script.
run_installer() {
# Stdin capture, no decisions (see drain_stdin): a TTY is never
# drained, and under re-entry the outer capture stands.
drain_stdin

# Interactive consoles confirm the destination in the oxfile: export the
# flag only with a console behind stdin. Re-probed, never inherited:
# the descriptor survives re-entry unchanged, so the answer matches.
OXDOCK_INTERACTIVE=""
if [ -t 0 ]; then
  OXDOCK_INTERACTIVE=true
fi

# Hand off to the release-bundled installer: the executed logic always
# matches the engine version, and warm runs keep working because the
# bundled copy lives in the cache beside everything else. The flag
# prevents re-entry: the re-executed copy skips this block and the
# drain above. Digest verification fails closed when the entry is
# missing or mismatched.
if [ -z "${OXDOCK_STUB_ACTIVE:-}" ]; then
  if command -v sha256sum >/dev/null 2>&1; then
    (cd "$VDIR" && awk -v a="install.sh" '$2 == a || $2 == "*" a { print; n++ } END { exit (n != 1) }' SHA256SUMS | sha256sum -c - >/dev/null) || { echo "installer stub failed verification" >&2; exit 1; }
  else
    (cd "$VDIR" && awk -v a="install.sh" '$2 == a || $2 == "*" a { print; n++ } END { exit (n != 1) }' SHA256SUMS | shasum -a 256 -c - >/dev/null) || { echo "installer stub failed verification" >&2; exit 1; }
  fi

  OXDOCK_STUB_ACTIVE=1

  export OXDOCK_STUB_ACTIVE

  export OXDOCK_PIPED_SCRIPT

  export OXDOCK_INTERACTIVE

  # The outer unpack stays behind: exec discards its EXIT trap, and the
  # re-executed copy unpacks the cache into its own directory below.
  rm -rf "$tmp"

  exec bash "$VDIR/install.sh"
fi

# Re-entry owns the inherited capture now: the outer trap died with
# the exec, so this process unlinks the bridged file on exit. Only
# re-entry reaches past the handoff above with a capture present.
if [ -n "${OXDOCK_PIPED_SCRIPT:-}" ] && [ -f "$OXDOCK_PIPED_SCRIPT" ]; then
  trap 'rm -rf "$tmp" "$OXDOCK_PIPED_SCRIPT"' EXIT
fi

(cd "$tmp" && \
  OXDOCK_ASSET="$VDIR/$ASSET" \
  OXDOCK_SHA="$EXPECTED" \
  OXDOCK_BIN="$BIN" \
  OXDOCK_PRODUCT="$PRODUCT" \
  OXDOCK_SIBLING_DIR="$SIBLING_DIR" \
  OXDOCK_MEMBERS="$MEMBERS" \
  OXDOCK_PRIMARY="$PRIMARY" \
  OXDOCK_DIR="$OXDOCK_DIR" \
  OXDOCK_VERSION="$VERSION" \
  OXDOCK_BINARY_NAME="$RAW_NAME" \
  OXDOCK_EXPECTED_VERSION="$VERSION" \
  OXDOCK_SKIP_DOWNLOAD=false \
  OXDOCK_PIPED_SCRIPT="$OXDOCK_PIPED_SCRIPT" \
  OXDOCK_INTERACTIVE="$OXDOCK_INTERACTIVE" \
  "$ENGINE" "$tmp/install.oxfile") || {
  code=$?

  echo "installer failed with exit code $code" >&2

  exit "$code"
}

# CI tail under the proof binary: the oxfile above verified and
# placed; re-running the same file with SKIP=1 verifies placement and
# publishes PATH before the directory lands on it. The proof binary is
# the fresh install when it interprets (oxdock), else the ephemeral
# engine that placed the product. Gated here on the PATH file as well
# (the oxfile owns the version gate), and never in piped-run mode:
# nothing was placed there, so no fresh binary exists. Off-runner
# installs skip silently either way.
if [ -z "${OXDOCK_PIPED_SCRIPT:-}" ] && [ -n "${GITHUB_PATH:-}" ] && [ -f "$GITHUB_PATH" ]; then
  TAIL_BIN="$ENGINE"
  if [ "$PRODUCT" = "oxdock" ]; then
    RAW_NAME="${OXDOCK_BINARY_NAME:-$PRODUCT}"

    case "$RAW_NAME" in
      *.exe) FRESH="$OXDOCK_DIR/$RAW_NAME" ;;
      *)
        FRESH="$OXDOCK_DIR/$RAW_NAME"

        case "$(uname -s)" in
          MINGW64*|MSYS*|CYGWIN*) FRESH="$FRESH.exe" ;;
        esac
        ;;
    esac

    TAIL_BIN="$FRESH"
  fi

  (cd "$tmp" && \
    OXDOCK_DIR="$OXDOCK_DIR" \
    OXDOCK_VERSION="$VERSION" \
    OXDOCK_BINARY_NAME="$RAW_NAME" \
    OXDOCK_PRODUCT="$PRODUCT" \
    OXDOCK_SIBLING_DIR="$SIBLING_DIR" \
    OXDOCK_MEMBERS="$MEMBERS" \
    OXDOCK_PRIMARY="$PRIMARY" \
    OXDOCK_EXPECTED_VERSION="$VERSION" \
    OXDOCK_SKIP_DOWNLOAD=true \
    "$TAIL_BIN" "$tmp/install.oxfile") || {
    code=$?

    echo "installer failed with exit code $code (fresh tail)" >&2

    exit "$code"
  }
fi
}

run_installer
}
main "$@"
