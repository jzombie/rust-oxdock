#!/usr/bin/env bash
# Pick the release script, the single owner behind every
# `Pick the release script` step. Resolves the downstream
# three-phase script: the caller checkout path when
# RELEASE_OXFILE names one, else the built-in Rust preset from
# the pipeline checkout. Fails closed on whitespace-only,
# backslash, newline, absolute, drive-letter, or parent-escape
# inputs, and confines the resolved file to the caller checkout
# (realpath prefix check, so committed symlinks cannot escape).
# Writes `path=<resolved>` to GITHUB_OUTPUT.
# Why bash instead of `uses:`: the pipeline pin is derived at
# runtime and `uses:` takes no expressions; why a file instead of
# inline YAML: the same pick runs in four jobs and inline copies
# drift. Requires RELEASE_OXFILE, GITHUB_WORKSPACE, PIPELINE_DIR,
# and GITHUB_OUTPUT in the environment.
set -euo pipefail
trimmed="$(printf '%s' "${RELEASE_OXFILE:-}")"
# Trim leading/trailing whitespace without spawning sed: a
# whitespace-only input counts as unset and selects the preset.
trimmed="${trimmed#"${trimmed%%[![:space:]]*}"}"
trimmed="${trimmed%"${trimmed##*[![:space:]]}"}"
if [ -z "$trimmed" ]; then
  preset_path="$PIPELINE_DIR/.github/scripts/release-preset-rust.oxfile"
  if command -v cygpath >/dev/null 2>&1; then
    preset_path="$(cygpath -m "$preset_path")"
  fi
  echo "path=$preset_path" >> "$GITHUB_OUTPUT"
  echo "is_preset=true" >> "$GITHUB_OUTPUT"
  exit 0
fi
case "$trimmed" in
  *\\*)
    echo "release_oxfile must be a workspace-relative path without backslashes: got '$trimmed'" >&2
    exit 1
    ;;
esac
# Command substitution strips trailing newlines, so an embedded
# newline test must scan the raw variable, not the trimmed copy.
case "${RELEASE_OXFILE:-}" in
  *$'\n'*|*$'\r'*)
    echo "release_oxfile must be a single line without newlines: got '$trimmed'" >&2
    exit 1
    ;;
esac
case "$trimmed" in
  /*|*:*|*..*)
    echo "release_oxfile must be a workspace-relative path without '..': got '$trimmed'" >&2
    exit 1
    ;;
esac
candidate="$GITHUB_WORKSPACE/$trimmed"
if [ ! -f "$candidate" ]; then
  echo "release_oxfile '$trimmed' not found in the caller checkout" >&2
  exit 1
fi
# realpath confinement: a committed symlink pointing outside the
# checkout must fail here instead of executing foreign code. The
# candidate was verified as a file above, so both GNU (`-e`) and
# BSD (macOS legs run this too) realpath fully canonicalize it;
# try GNU flags first, fall back to plain realpath. The candidate
# is always absolute (GITHUB_WORKSPACE-joined), so no flavor ever
# parses it as flags.
canon() {
  realpath -e -- "$1" 2>/dev/null || realpath "$1" 2>/dev/null
}
if command -v realpath >/dev/null 2>&1; then
  ws_root="$(canon "$GITHUB_WORKSPACE")"
  resolved="$(canon "$candidate")" || {
    echo "release_oxfile '$trimmed' does not resolve inside the caller checkout" >&2
    exit 1
  }
  # Root-slash guard: without it, a sibling checkout named
  # "$GITHUB_WORKSPACE-evil" passes the prefix check. cygpath
  # converts the MSYS2 /d/a/... mount path to a Win32 path that
  # native oxdock.exe can resolve.
  case "$resolved" in
    "${ws_root%/}"/*) ;;
    *)
      echo "release_oxfile '$trimmed' escapes the caller checkout: refusing to run '$resolved'" >&2
      exit 1
      ;;
  esac
  if command -v cygpath >/dev/null 2>&1; then
    resolved="$(cygpath -m "$resolved")"
  fi
  echo "path=$resolved" >> "$GITHUB_OUTPUT"
  echo "is_preset=false" >> "$GITHUB_OUTPUT"
else
  echo "release_oxfile '$trimmed' cannot be confined without realpath: refusing to run '$candidate'" >&2
  exit 1
fi
