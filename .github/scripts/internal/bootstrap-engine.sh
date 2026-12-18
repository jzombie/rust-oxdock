#!/usr/bin/env bash
# Pipeline engine bootstrap, the single owner behind every
# `Setup pipeline engine` step. Puts the pipeline's own OxDock
# engine on PATH: the published binary at the pin when the ref
# still points at the pinned SHA, else a source build from the
# pipeline checkout. Never the caller's checkout build: callers
# may not even have an oxdock member. Arguments: <pipeline-dir>
# <pin-ref> <pipeline-sha>. GH_TOKEN must ride the environment: an
# unauthenticated `gh release download` fails on runners and would
# silently force a source build on every run. The runner's own
# OS/arch picks the asset (uname case below), never a hardcoded
# triple: a linux asset on a macOS, Windows, or ARM64 runner would
# poison it with an unexecutable binary. RUNNER_TEMP (not /tmp)
# keeps paths valid on Win32 runners outside MSYS, and GNU tar gets
# --force-local there so a drive-colon path is never mistaken for a
# remote HOST:FILE.
set -euo pipefail
pipeline_dir="${1:?usage: bootstrap-engine.sh <pipeline-dir> <pin-ref> <pipeline-sha>}"
pin_ref="${2:?usage: bootstrap-engine.sh <pipeline-dir> <pin-ref> <pipeline-sha>}"
pipeline_sha="${3:?usage: bootstrap-engine.sh <pipeline-dir> <pin-ref> <pipeline-sha>}"
if [ -z "${GH_TOKEN:-}" ]; then
  echo "GH_TOKEN is empty: refusing an unauthenticated engine download" >&2
  exit 1
fi
# The tag must still point at the pinned checkout: a moving tag
# (v1, latest, a force-moved pre-release) that advanced while an
# `environment: release` approval waited must never smuggle an
# unapproved binary into a secret-bearing job. Mismatch (or an
# unresolvable ref) falls through to the source build from the
# pinned checkout below.
tag_sha=""
if remote_refs="$(git -C "$pipeline_dir" ls-remote --tags origin "refs/tags/$pin_ref" "refs/tags/$pin_ref^{}" 2>/dev/null)"; then
  tag_sha="$(printf '%s\n' "$remote_refs" | awk 'substr($2, length($2) - 2) == "^{}" {peeled=$1} substr($2, length($2) - 2) != "^{}" {plain=$1} END {print (peeled != "" ? peeled : plain)}')"
fi
case "$(uname -s)/$(uname -m)" in
  Linux/x86_64) asset="oxdock-x86_64-unknown-linux-musl.tar.gz"; exe="" ;;
  Linux/aarch64) asset="oxdock-aarch64-unknown-linux-musl.tar.gz"; exe="" ;;
  Darwin/arm64) asset="oxdock-aarch64-apple-darwin.tar.gz"; exe="" ;;
  # No prebuilt Intel-Mac engine asset: skip the download below
  # straight into the cargo source build instead of exiting, so
  # Darwin/x86_64 runners stay usable for custom targets and
  # non-Rust callers.
  Darwin/x86_64) asset="" ; exe="" ;;
  MINGW*/x86_64|MSYS*/x86_64|CYGWIN*/x86_64) asset="oxdock-x86_64-pc-windows-msvc.tar.gz"; exe=".exe"; tar_flags="--force-local" ;;
  MINGW*/aarch64|MSYS*/aarch64|CYGWIN*/aarch64) asset="oxdock-aarch64-pc-windows-msvc.tar.gz"; exe=".exe"; tar_flags="--force-local" ;;
  *) echo "unsupported runner $(uname -s)/$(uname -m): refusing to guess" >&2; exit 1 ;;
esac
case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*)
    # Git Bash hands arguments to native tools (gh, tar, cargo)
    # through MSYS2 path conversion, which interprets backslash
    # escapes in drive-letter paths: `D:\a\_temp\pipeline-bin`
    # arrives at native tar as `D:<BEL>\_temp\pipeline-bin`
    # ("tar: D\:\a\\_temp/pipeline-bin: Cannot open"), while MSYS
    # tools (mkdir) create the unmangled directory. Forward
    # slashes cannot be escape-mangled and every tool involved
    # accepts them; --force-local above still covers the colon.
    RUNNER_TEMP="${RUNNER_TEMP//\\//}"
    pipeline_dir="${pipeline_dir//\\//}"
    ;;
esac
bin_dir="$RUNNER_TEMP/pipeline-bin"
mkdir -p "$bin_dir" "$RUNNER_TEMP/pipeline-dl"
if [ -n "$asset" ] && [ -n "$tag_sha" ] && [ "$tag_sha" = "$pipeline_sha" ] && gh release download "$pin_ref" -R jzombie/rust-oxdock -p "$asset" -D "$RUNNER_TEMP/pipeline-dl" --clobber; then
  # Unquoted on purpose: empty by default, --force-local under MSYS
  # where GNU tar would read a drive-colon path as HOST:FILE.
  # shellcheck disable=SC2086
  tar ${tar_flags:-} -xzf "$RUNNER_TEMP/pipeline-dl/$asset" -C "$bin_dir"
else
  if ! command -v cargo >/dev/null 2>&1; then
    # No toolchain on the runner: install one for the host. Under
    # MSYS2/MinGW (Windows runners) the sh.rustup.rs script would
    # detect *-pc-windows-gnu (missing for aarch64, MSVC-less on
    # x86_64), so fetch the native Windows installer instead.
    # Pin CARGO_HOME/RUSTUP_HOME first: native Win32 rustup-init.exe
    # installs into %USERPROFILE%\.cargo when these are unset, which
    # diverges from MSYS2 $HOME on self-hosted runners, so the PATH
    # export below must match the directory the installer used.
    export CARGO_HOME="$RUNNER_TEMP/cargo-home"
    export RUSTUP_HOME="$RUNNER_TEMP/rustup-home"
    case "$(uname -s)/$(uname -m)" in
      MINGW*|MSYS*|CYGWIN*)
        case "$(uname -m)" in
          aarch64|arm64) rustup_url="https://win.rustup.rs/aarch64" ;;
          *) rustup_url="https://win.rustup.rs/x86_64" ;;
        esac
        curl --proto '=https' --tlsv1.2 -sSf "$rustup_url" -o "$RUNNER_TEMP/rustup-init.exe"
        "$RUNNER_TEMP/rustup-init.exe" -y --profile minimal --default-toolchain stable
        ;;
      *)
        curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
        ;;
    esac
    export PATH="$CARGO_HOME/bin:$PATH"
    # Later steps run as fresh processes: the exports above die
    # with this step, so publish the installer locations for the
    # rest of the job (resolve metadata probes, preset guards).
    # The bin dir keeps `rustup` resolving; the homes keep it
    # looking in the installed toolchain dir instead of
    # redownloading stable into the default home.
    echo "$CARGO_HOME/bin" >> "$GITHUB_PATH"
    echo "CARGO_HOME=$CARGO_HOME" >> "$GITHUB_ENV"
    echo "RUSTUP_HOME=$RUSTUP_HOME" >> "$GITHUB_ENV"
  fi
  cargo build --manifest-path "$pipeline_dir/Cargo.toml" --target-dir "$RUNNER_TEMP/pipeline-build" -p oxdock --release
  cp "$RUNNER_TEMP/pipeline-build/release/oxdock$exe" "$bin_dir/oxdock$exe"
fi
chmod +x "$bin_dir/oxdock$exe"
echo "$bin_dir" >> "$GITHUB_PATH"
