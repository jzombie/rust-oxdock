# Plan: Installer download hardening (issue #409)

Source: https://github.com/jzombie/rust-oxdock/issues/409
Status: not started. Line numbers below are the audit snapshot at plan time;
re-grep before each step, templates drift across releases.

Items land one at a time, each as its own commit/PR with the verification its
item requires (issue categories: (a) behavioral loopback test, (b) rendered
text assertion, (c) manual PowerShell 5.1 retest). No step closes its issue
checkbox on (b) alone where the issue demands (a) or (c).

## Current state (audited)

PowerShell (`crates/oxdock-installer/templates/install.ps1.tmpl`):

- Inner scripts already force TLS 1.2 on PS < 6 in the `always` section
  (lines 77-79) and both generic downloads carry `-UseBasicParsing
  -TimeoutSec 60` (lines 204, 206; asserted at
  `crates/oxdock-installer/tests/integration.rs:158-162`).
- The eight engine `Invoke-WebRequest` calls (lines 320, 336, 341, 344, 367,
  369, 377, 379) carry neither `-UseBasicParsing` nor `-TimeoutSec`.
- `$ProgressPreference` is never set; `$ErrorActionPreference = 'Stop'` is at
  line 73.
- Outer-fetch header one-liners (engine lines 17, 22; plain lines 59, 64)
  are bare `(irm '...') | iex`: no TLS forcing, no timeout, and they run
  before any script code, so the in-script TLS block cannot help them.
- Plain section downloads `$Asset` (line 204) before `SHA256SUMS`
  (line 206); the exact-field lookup at lines 212-217 already throws
  `asset $Asset missing from SHA256SUMS` but only after the tarball fetch.
- `Get-AuthHeaders` (lines 108-116) attaches the token only for https github
  / configured-server origins. Whether PS 5.1 `Invoke-WebRequest` forwards
  that header across a cross-host redirect is unverified.

Shell (`crates/oxdock-installer/templates/install.sh.tmpl`):

- No timeout anywhere. All engine downloads (8 call sites plus the latest
  probe at line 333) go through `gh_curl` (lines 105-126, three internal
  `curl -fsSL` branches at lines 118, 120, 123) with no time bounds. The
  two plain curls at lines 429, 431 bypass `gh_curl` and are likewise
  unbounded. Plain downloads `$ASSET` before `SHA256SUMS` (lines 429, 431).
- Outer-fetch headers (engine lines 18, 23; plain lines 61, 66) are bare
  `curl -fsSL ... | bash`.

Entry surfaces that must stay in sync (all verified by grep at audit time):

| Surface | PS one-liner | Shell one-liner |
| --- | --- | --- |
| `install.ps1.tmpl` headers (engine + plain, latest + pinned) | lines 17, 22, 59, 64 | n/a |
| `install.sh.tmpl` headers (engine + plain, latest + pinned) | n/a | lines 18, 23, 61, 66 |
| `.oxdock/template/shared/install.md.tmpl` | lines 15, 26 | lines 9, 22 |
| `crates/oxdock-installer/.oxdock/template/fragments/overview.md.tmpl` | line 61 | line 60 |
| `.oxdock/template/github-actions/setup-action/action.yml.tmpl` | line 112 (executed `irm`, pwsh leg) | line 96 (executed curl, Unix leg) |

Generated outputs are never hand-edited (AGENTS.md): root `README.md`,
`install.sh`, `install.ps1`, `action.yml`,
`crates/oxdock-installer/README.md` regenerate via
`cargo run -p oxdock-render`. The committed-root test
(`crates/oxdock-installer/src/lib.rs:674`) fails on drift.

Out of scope, classified so the final grep sweep does not churn them:
loopback smoke fixtures in `.github/workflows/oxdock-install-smoke.yml`
(`curl -fsS http://127.0.0.1:...` at lines 616-617, 732-733; `irm` loopback
at lines 641, 655) are CI harness commands against a local server, bounded
by the runner, not documented entry surfaces. The comment examples in
`.github/workflows/generic-prepare-release.yml:100-101` are abbreviated
prose in a pipeline comment, not user entry commands; leave them.

Further surfaces audited after review and classified out of scope (Step 9
grep must still classify them, not silently skip):

- `.github/scripts/internal/bootstrap-engine.sh` (rustup fetch at lines
  87, 91): CI-internal, bounded by the runner job timeout, not a user
  installer surface.
- `.oxdock/template/shared/quick-install.md.tmpl`: `cargo add` /
  `cargo install` prose, no fetch.
- `.oxdock/template/shared/run-script.md.tmpl`,
  `.oxdock/template/readme/fragments/quick-start-cli.md.tmpl`,
  `crates/oxdock-cli/.oxdock/template/fragments/quick-start.md.tmpl`:
  local `oxdock <PATH>` usage, no network fetch.
- `.oxdock/template/cli/run-sh.tmpl`, `run-ps1.tmpl`, and fragments
  `run-ephemeral-sh.md.tmpl` / `run-ephemeral-ps1.md.tmpl`: local
  `cat ./install.sh` / `Get-Content .\install.ps1` stub loading
  (values in `.oxdock/template/cli/values.json`), no network fetch.
- Env contracts (`.oxdock/template/envcontracts/ENV_CONTRACTS.md.tmpl`,
  `generated/env_contracts.md.tmpl`, rendered `ENV_CONTRACTS.md`,
  `.oxdock/template/readme/fragments/environment.md.tmpl`): generated
  from `define_env_contract!` (`crates/sys/oxdock-process/src/env_policy.rs`,
  names in `crates/sys/oxdock-fs/src/env.rs`) for variables the *engine*
  reads. Installer-shell variables are absent by precedent
  (`INSTALL_DIR`, `INSTALL_RELEASE_BASE` appear nowhere there), so
  `INSTALL_DOWNLOAD_TIMEOUT` is documented in the installer script
  headers and the installer crate README, not in env contracts; adding
  it there would need an engine-side contract entry for a variable the
  engine never reads (wrong owner).

`INSTALL_DOWNLOAD_TIMEOUT` does not exist anywhere yet (grep: zero hits in
templates). No `pwsh` on the authoring host; PS behavioral tests gate on
`pwsh` presence like the existing parse test
(`integration.rs:460-466, 477-507`) and run for real on Windows runners.

Whitespace audit (Step 0b): rendered scripts have inconsistent blank
lines around block closers/openers, authored in the templates (section
assembly creates none: zero double-blank lines in every render).
Blank line immediately before a closing line / after an opening line,
by variant:

| Render | before `}` | before `fi`/`done`/`esac` | after `{` |
| --- | --- | --- | --- |
| PS engine | 10 | n/a | 2 |
| PS generic | 2 | n/a | 0 |
| sh engine | 2 | 14 | 1 |
| sh generic | 0 | 0 | 0 |
| `oxdock.oxfile.tmpl` (render_oxfile) | 0 | 0 | 0 (265 lines, verified) |

Trailing whitespace and tabs: zero everywhere. Indentation is already
uniform even (2-space) everywhere; the visible mess is blank-line
placement only, e.g. `install.ps1.tmpl:609, 628, 612, 633` (blank before
`}` / after `} finally {`). No lint currently catches it.

## Decisions (made here, recorded on the issue in Step 0)

- D1. One override, seconds: `INSTALL_DOWNLOAD_TIMEOUT`, default `60`
  everywhere a bound is added; preserves today's 60s where a bound exists.
  Meaning: connect/headers bound AND mid-body inactivity bound. It is never
  a curl `--max-time` total bound, so a slow-but-progressing multi-megabyte
  download is never aborted for total duration.
  Validation is identical in all four execution contexts (inner sh, inner
  PS, outer sh, outer PS): unset *or empty* defaults to 60 (empty must
  equal unset: on Windows/.NET assigning `""` to an env var deletes it,
  so `$env:INSTALL_DOWNLOAD_TIMEOUT` reads back `$null` — treating
  empty as invalid on Unix would diverge by platform, per
  `.opencode/plans/TODO-FUZZ.md` constraint 1); non-digit (regex
  `\A[0-9]{1,6}\z`; no sign, whitespace, float, or hex), zero, or >86400
  fails closed before any network I/O. The 86400 cap also keeps
  PS millisecond multiplication (`sec * 1000`) far inside Int32 and shell
  `-lt`/`-gt` tests on bounded-length digit strings. This strictness is
  load-bearing: curl accepts `--connect-timeout 0` (resets to its 300s
  default, verified locally) and floats like `0.5`, so delegating
  validation to curl's parser would silently disable the bound.
- D2. Shell inactivity rule: `--speed-limit 1024 --speed-time
  "$DOWNLOAD_TIMEOUT"` beside `--connect-timeout "$DOWNLOAD_TIMEOUT"`.
  1024 B/s sustained is below any real link yet far above a trickle/stall
  server; `speed-time` rides the same owner variable so tests shorten both
  with one env var.
- D3. PowerShell mid-body: adopt a `[Net.HttpWebRequest]` download helper
  with `Timeout` and `ReadWriteTimeout` set from the override (primary
  path, Step 4), gated on a spike. Fallback if the spike fails on
  PS 5.1/pwsh: keep `Invoke-WebRequest` with `-UseBasicParsing
  -TimeoutSec`, document the accepted .NET 300s read default in both script
  headers, record the acceptance on the issue (the issue's explicit
  alternative). The spike decides; no speculative dual implementation.
  Redirect handling is part of the helper from its first commit, never a
  follow-up: manual redirect following with per-hop header re-evaluation
  (Step 4). Shipping `AllowAutoRedirect` first and fixing auth later
  would put a cross-origin `Authorization` forwarding window on PS 5.1
  (framework stripping behavior differs by runtime and is exactly what
  the spike cannot prove for 5.1 from pwsh 7).
- D4. No new setup-action input. Both action legs read the env var directly
  (job-level env reaches composite steps), defaulting to 60. Timeout
  plumbing stays in the shell/`pwsh` the step already runs.
- D5. Per-call flags stay per-call (existing generic shape); the single
  owner is the resolved timeout variable in the `always` section. Under
  D3-primary the owner instead becomes the one helper; either way no call
  site restates a numeric bound.
- D6. Machine-level stalls (WPAD proxy auto-detection, IPv6-first routing,
  firewall consent prompt for `powershell.exe`): accepted, no code change,
  recorded on the issue in Step 8. `-TimeoutSec` / `--connect-timeout`
  bound the phases curl/.NET control; the rest is host configuration
  outside script control.
- D7. No CHANGELOG restructure. Add one `Fixed` bullet per landed step to
  the pending/unreleased section only if one exists at implementation
  time; never edit released sections.
- D8. Whitespace cleanup (Step 0b, lands first): lint by rendered-output
  test plus hand-fixes in the two templates; no auto-formatter and no
  silent normalizer in the render path. `Invoke-Formatter` (pwsh) and
  `shfmt` are host tools the Rust renderer cannot depend on without
  making output host-dependent, and blank-line stripping inside
  `substitute()` would silently eat meaningful blanks in any future
  here-string. A failing lint test is the repo's fail-closed shape.

## Step 0: Record decisions and baselines on issue #409

- Comment on the issue with D1-D6 (defaults, speed-limit value, HttpWebRequest
  spike gate, machine-stall acceptance text from Step 8 drafted now).
- Baseline: `cargo test -p oxdock-installer` green before touching
  templates; note the existing assertions that later steps must update:
  `-TimeoutSec 60` count of 2 (`integration.rs:158-162`), awk-guard counts
  generic 2 / engine 8 (`integration.rs:259-271`), the `gh_curl` token probe
  (`integration.rs:309-385`), committed-root equality (`lib.rs:674`).

## Step 0b: Whitespace lint + template cleanup (lands first, rider on #409)

Independent of every timeout item; land before Step 1 so all later
template diffs start from clean files. Mention it in the Step 0 issue
comment as a rider (output readability; no behavior change).

1. Add the lint as one owner function in the `lib.rs` test module (next
   to the render tests), e.g. `assert_clean_whitespace(script, label)`,
   checking a rendered script for:
   - no trailing whitespace on any line;
   - no tab characters;
   - no blank line immediately before a closing line (trimmed line
     starts with `}` for PS/sh, or equals `fi`, `done`, or `esac` for sh);
   - no blank line immediately after a line whose trimmed form ends
     with `{`;
   - no two consecutive blank lines;
   - exactly one trailing newline at EOF.
   Single blank lines elsewhere (stanza separation) stay legal. Indent
   depth is deliberately not linted: continuation-line alignment makes
   depth rules false-positive prone, and the audit shows indent is
   already uniform 2-space (D8).
2. Test `rendered_scripts_have_clean_whitespace`: iterate
   `[generic(), oxdock()]` configs x `render_sh()` / `render_ps1()` /
   `render_oxfile()` (when present) and run the one helper on each.
   This test fails on the current templates with the counts in the
   audit table; that failure is the specification.
3. Hand-fix both templates (`install.ps1.tmpl`, `install.sh.tmpl`):
   delete the offending blank lines only (PS engine 10 + 2, PS generic
   2, sh engine 2 + 14 + 1 at audit time; re-derive by running the new
   test, not by trusting these counts). No re-indentation, no line
   joins, no wording changes in this step. `oxdock.oxfile.tmpl` is in
   lint scope (step 2 runs the helper on `render_oxfile()`): audit
   found 0 violations, so it is expected to need no edit; if the lint
   flags it at implementation time, fix it in this step too (its
   heredocs/comments must not false-positive: the five rules apply to
   trimmed closing/opening lines only, not to DSL content lines).
4. Regenerate committed roots (`cargo run -p oxdock-render`); the
   `committed_root_installers_match_the_oxdock_render` test
   (`lib.rs:674`) enforces root `install.sh`/`install.ps1` equality.
   Review the generated diff: it must show blank-line deletions only.

Verification: new lint test green on both variants; `bash -n` gates and
the PS parse gate (`integration.rs:477-507`) unchanged and green; the
staged-bundle install test and `gh_curl` token probe (its
`"\n}\n"` function-end scan at `integration.rs:326` still finds the
same boundary) pass; `cargo test -p oxdock-installer` green. To prove
the lint has teeth, temporarily reintroducing one blank line before a
`}` must fail exactly this test (do it locally, do not commit it).

## Step 1: `INSTALL_DOWNLOAD_TIMEOUT` owner in both inner scripts

Templates only; no call-site behavior change beyond adopting the variable.

`install.ps1.tmpl`, `always` section beside `$ErrorActionPreference`
(line 73), PS 5.1-compatible (no ternary/`??`/`&&` chains):

```powershell
$DownloadTimeoutSec = 60
if ($null -ne $env:INSTALL_DOWNLOAD_TIMEOUT -and $env:INSTALL_DOWNLOAD_TIMEOUT -ne '') {
  if ($env:INSTALL_DOWNLOAD_TIMEOUT -notmatch '\A[0-9]{1,6}\z') {
    throw "invalid INSTALL_DOWNLOAD_TIMEOUT '$env:INSTALL_DOWNLOAD_TIMEOUT': want integer seconds in 1..86400"
  }
  $parsedTimeout = 0
  if (-not [int]::TryParse($env:INSTALL_DOWNLOAD_TIMEOUT, [ref]$parsedTimeout) -or $parsedTimeout -lt 1 -or $parsedTimeout -gt 86400) {
    throw "invalid INSTALL_DOWNLOAD_TIMEOUT '$env:INSTALL_DOWNLOAD_TIMEOUT': want integer seconds in 1..86400"
  }
  $DownloadTimeoutSec = $parsedTimeout
}
```

Notes: `\A...\z` anchors are load-bearing, not style: .NET regex `$`
also matches *before a trailing `\n`*, and both `[int]::TryParse` and
the `[int]` cast strip trailing whitespace, so `'^[0-9]{1,6}$'` would
accept `"60\n"` (returning 60) while bash `*[!0-9]*` and the Rust
oracle reject it: a D1 parity break reachable by any env value
carrying a trailing LF. `\z` matches only the true end of string.
`[0-9]` (not `\d`) rejects non-ASCII Unicode digits before
`TryParse`; `{1,6}` matches the shell length cap and the fuzz oracle's
`len <= 6` (without it, PS would accept `0000060` that sh rejects — the
Step 10 differential exists to catch exactly this); the regex runs
before `TryParse` so `[int]` cast quirks (hex `0x10`, float rounding
`0.6`, leading `+`/whitespace) never apply because no cast is used.
`$ProgressPreference` is NOT in this block; it
lands alone in Step 3 so each PR verifies atomically.

`install.sh.tmpl`: extend the `always` VERSION section (line 91) so both
variants resolve and validate before any download. This is the canonical
block from `.opencode/plans/TODO-FUZZ.md` (`SH_TIMEOUT_SNIPPET`, imported
verbatim into the Step 10 fuzz harness and drift-checked against the
render; templates and fuzz constants must stay byte-identical modulo
trim): `${VAR:-60}` makes unset and empty both default (D1), and the
length cap in the `case` (`???????*` = 7+ chars rejected) keeps
`-lt`/`-gt` inputs bounded (max 6 digits) on every shell:

```sh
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
```

The digits check guarantees `-lt` only ever sees digit strings (so `00`
fails the range check, `060` passes as decimal 60). `gh_curl` reads
`${DOWNLOAD_TIMEOUT:-60}` into its own `local` (Step 2) so the
extracted-function token probe still works under `set -u` semantics in
the real script, where the `always` section has already set and
validated it.

Verification (b): rendered generic and engine scripts both contain the
resolution block; generic PS1's two `-TimeoutSec 60` become
`-TimeoutSec $DownloadTimeoutSec` and the assertion at
`integration.rs:158-162` updates to count the variable form (it flips
again in Step 4 if D3-primary lands; update in the same commit as the
call-site change, never ahead of it).

Verification (a): invalid values fail closed before network.
Shell: run generated generic `install.sh` with
`INSTALL_DOWNLOAD_TIMEOUT` in {`abc`, `0`, `0.5`, `0x10`,
`+60`, ` 60`, `86401`, `0000060` (7 chars), `99999999999999999999`} via
the existing `parse_and_run` harness (`integration.rs:16-26`), assert
error and nothing placed; the adjacent legal cases (unset, set-empty
(defaults 60 on both platforms per D1), `060`, `2`, `86400`) are the
existing staged-bundle test and Step 2's loopback cases.
PowerShell: gated on `pwsh` presence (`pwsh_present` helper), execute
the generated generic script with the env set to `abc` and to `0`, assert
loud failure mentioning `INSTALL_DOWNLOAD_TIMEOUT`; skip-clean where
`pwsh` is absent, mandatory on the Windows runner. The exhaustive
cross-context parity check over generated strings is Step 10's
differential proptest (inner sh + inner PS, this step's snippet in both).

## Step 2: Shell timeout flags (`gh_curl` owner + plain curls)

`install.sh.tmpl`:

- `gh_curl` (lines 105-126): capture once at function top with
  `local download_timeout="${DOWNLOAD_TIMEOUT:-60}"`, and use
  `"$download_timeout"` (the local, matching case) in all three internal
  curl branches (lines 118, 120, 123). Every branch gains all four
  timeout/redirect flags plus scheme pinning:
  `--connect-timeout "$download_timeout" --speed-limit 1024 --speed-time "$download_timeout" --max-redirs 10`
  plus scheme pinning decided once at function top from `$url`
  (always argument 1) into two scalar variables (never a quoted flags
  string: the comment at lines 103-104 records the word-splitting
  hazard; bash 3.2 + `set -u` also rules out empty `"${arr[@]}"`):
  `https://*` -> `proto='=https' proto_redir='=https'`;
  `http://*` -> `proto='=http,https' proto_redir='=http,https'`;
  `file://*` -> `proto='=file' proto_redir='=file'`;
  anything else (`ftp://`, `smb://`, `gopher://`, `scp://`, bare
  host) fails closed before curl runs:
  `echo "unsupported URL scheme: $url" >&2; return 1`.
  `file://` keeps curl's native URI decoding (`localhost`, `%20`)
  that `cp` and `${url#file://}` stripping get wrong, and pinning it
  to `=file` keeps **every** curl branch passing
  `--proto "$proto" --proto-redir "$proto_redir"` uniformly: no
  separate file branch, no unflagged curl line, counts stay 3/1.
  The `*)` arm must never degrade to "no proto flags": env-supplied
  bases (`OXDOCK_RELEASE_BASE`, `INSTALL_RELEASE_BASE`, `STUB_URL`)
  are runtime input, and an unrestricted first hop is exactly the
  smuggling Step 4's helper refuses.
  `--proto`/`--proto-redir` block `ftp://`/`smb://`/`file://` redirect
  smuggling and `https://` -> `http://` downgrade on old and new curl
  alike; `--max-redirs 10` is parity with the PS helper's 10-hop cap
  (curl's `-L` default is 50; TODO-FUZZ constraint 3). The token-branch
  structure and trailing `"$@"` stay **byte-identical** (no `shift`:
  `local url="$1"` exists only for the origin case tests, and the URL
  itself rides in `"$@"` on every curl line). That passthrough is
  load-bearing: engine `download_to_file` calls
  `gh_curl "$url" -o "$part"` and relies on `"$@"` carrying both.
  What changes is only the *callers*: stdout callers (latest-probe)
  keep bare `gh_curl <url>`; external file-download call sites stop
  appending `-o <file>` to `gh_curl` and migrate to
  `download_to_file <url> <file>`.
  Using the unset-prone uppercase name inside the extracted-function
  probe crashes it under `set -u`; the local with `:-60` fallback is the
  one spelling that works in both the real script (always-section value
  already validated) and the lifted-function probe. Script shebang is
  `#!/usr/bin/env bash` (line 2); `local` is fine there and in the
  `bash` pipe target, no POSIX-`sh` conversion needed.
- Atomic file downloads: `download_to_file <url> <dest>` exists twice,
  one per section that can call it, because `gh_curl` lives only in
  the `engine` section (an `always`-section wrapper would reference a
  missing function in generic renders):
  - engine `download_to_file` (engine section, beside `gh_curl`):
    stages via `gh_curl "$url" -o "$dest.part"`, `mv -f` on exit 0,
    `rm -f "$dest.part"` + propagate rc on failure. Zero curl lines
    of its own (flags live in `gh_curl`'s three branches).
  - plain `download_to_file` (plain section, no `gh_curl`): same
    `.part` staging around plain `curl` with the scalar
    `proto`/`proto_redir` case above (one curl line for all schemes,
    `file://` pinned `=file`; `*)` fails closed). One curl line in
    total in the generic render.
  Exact `set -euo pipefail`-safe shape (both twins; a bare failing
  curl outside `if` would abort before cleanup and leak `.part`):

  ```sh
  download_to_file() {
    local url="$1" dest="$2" part="$2.part" rc
    if gh_curl "$url" -o "$part"; then
      mv -f "$part" "$dest"
    else
      rc=$?
      rm -f "$part"
      return "$rc"
    fi
  }
  ```

  Plain twin: identical skeleton, binding
  `local download_timeout="${DOWNLOAD_TIMEOUT:-60}"` at function top
  (same fallback spelling as `gh_curl`, so lifted-function probes
  work under `set -u` without pre-exporting `DOWNLOAD_TIMEOUT`) and
  passing `"$download_timeout"` to `--connect-timeout`/`--speed-time`:
  `curl -fsSL --connect-timeout "$download_timeout" --speed-limit 1024 --speed-time "$download_timeout" --max-redirs 10 --proto "$proto" --proto-redir "$proto_redir" "$url" -o "$part"`
  in the `if` condition (four flags + scalar proto case exactly as in
  `gh_curl`).
  All engine file downloads (asset, engine asset, sums, oxfile,
  stubs) go through the engine twin; both plain curls through the
  plain twin; `gh_curl` itself stays the stdout fetcher for the
  latest-probe. Today engine downloads
  land in `$tmp` and are `mv`d to `$VDIR` only after verification, so
  the cache is not poisoned by a truncated file; `.part` staging still
  matters because a truncated `$tmp/$ASSET` on a mid-stream abort
  (exit 18/28) must never be mistaken for, or verified as, a complete
  download on any path that skips verification, and it makes the
  failure leave zero residue by construction. Step 10 tier 2 drives
  this real wrapper (extracted function), never an inline fake.
- Plain section curls (lines 429, 431): delete both raw curls; both
  call sites become `download_to_file "$BASE/..." "$tmp/..."`. The
  four flags (`--connect-timeout`, `--speed-limit 1024`,
  `--speed-time`, `--max-redirs 10`) plus scalar
  `--proto`/`--proto-redir` live once, inside the plain-section
  `download_to_file` above, keyed on the URL scheme with `*)` failing
  closed; call sites restate no flags and no numeric bound (D5: owner
  is the helper, mirroring `gh_curl` in engine).

No `--max-time` anywhere (D1).

Verification (b): `gh_curl` extraction probe (extend the existing token
probe at `integration.rs:324-353`) asserts every recorded curl line
carries `--connect-timeout 60` by default and `--connect-timeout 2
--speed-time 2` when the probe exports `DOWNLOAD_TIMEOUT=2`; the five
token assertions at lines 359-383 must keep passing unchanged (update
only the `-o` passthrough assertions for the `download_to_file`
callers). Rendered counts at this step (`--connect-timeout`
occurrences): engine render = 3 (one per `gh_curl` token branch;
`download_to_file` adds none), generic render = 1 (the single curl
line in plain `download_to_file`). The header one-liners add 0 until
Step 7; Step 7 asserts the post-header totals (engine 5, generic 3).

Verification (a): loopback stall/trickle harness (build once here, reuse
in Steps 4 and 6). New helpers in `integration.rs`:

- `serve_loopback(mode)`: `std::net::TcpListener::bind("127.0.0.1:0")`
  (ephemeral port read back from `local_addr()`, never a fixed port;
  tests stay outside the DSL `NET_*` rules because this is Rust harness
  code driving a subprocess, per issue category (a)), spawned thread,
  `AtomicBool` stop flag plus nonblocking accept so the thread always
  exits. Socket lifecycle is explicit, not inherited: every accepted
  `TcpStream` gets `set_nonblocking(false)` (accepted sockets can
  inherit `O_NONBLOCK` from the listener on BSD/macOS, turning reads
  into `WouldBlock`) and `set_read_timeout(Some(250ms))`; `Stall` and
  `Trickle` hold loops poll the stop flag in 50ms sleeps (and notice
  client disconnect via read returning 0/error) instead of one blocking
  sleep; a guard struct joins the thread on `Drop` so no listener leaks
  across tests. Modes: `Stall` (accept, read request, never respond),
  `Trickle` (respond 200 with `Content-Length: 1048576`, send exactly
  64 bytes, then hold — 64B in a 2s window averages 32 B/s, far below
  the 1024 B/s speed rule, so the first window tick fires), `Record`
  (serve files from a staged bundle dir, append each request path to
  `Arc<Mutex<Vec<String>>>`), `Redirect` (Step 4/6).
- Tests get `#[cfg(unix)]` and
  `#[cfg_attr(miri, ignore = "needs host processes (bash, curl) and a loopback listener")]`
  like their neighbors.
- Engine stall case: generated engine `install.sh`, cold cache
  (`OXDOCK_CACHE_DIR` empty temp), `OXDOCK_RELEASE_BASE=http://127.0.0.1:<port>`,
  `INSTALL_DOWNLOAD_TIMEOUT=2`. First network call is the asset fetch
  through `gh_curl` (line 357; the latest-probe at line 333 is skipped
  with no cached sums). Assert: run fails, elapsed < 10s, nothing in the
  cache dir verifies/places.
- Generic stall case: same harness against the generic script
  (`INSTALL_RELEASE_BASE` loopback), both plain curls now bounded;
  assert bounded loud failure.
- Trickle case (shell mid-body, issue verification (a)): generic script
  against `Trickle` with timeout 2; assert the speed rule fires (failure
  well under the hold duration), destination empty.
- Warm-cache probe case (both shells; PS twin in Step 4): semantics are
  fail-closed and identical across shells — a stalled latest-probe
  (`install.sh.tmpl:333`, `install.ps1.tmpl:320`) aborts the install
  loudly within the bound rather than silently serving a possibly-stale
  latest cache. Pre-populate `OXDOCK_CACHE_DIR` from a staged bundle
  (warm valid cache + cached sums), point the base at `Stall` with
  timeout 1, assert: bounded loud failure, no placement changes. This
  pins today's implicit behavior (sh: assignment failure under
  `set -e`; PS: throw under `$ErrorActionPreference = 'Stop'`, no
  catch) as tested contract instead of accident. Timing budgets:
  Unix/bash elapsed < 10s; Windows `pwsh` cases (Step 4) assert
  < 25s against a 45s server hold to absorb cold `pwsh.exe` startup
  on shared runners — never assert tight wall-clock on `pwsh`.

## Step 3: PowerShell `$ProgressPreference`

One line in the `always` section beside `$ErrorActionPreference`
(line 73): `$ProgressPreference = 'SilentlyContinue'`. No other edit in
this step (the Step 1 block deliberately excludes it).

Verification (b): both rendered variants contain
`$ProgressPreference = 'SilentlyContinue'` exactly once (presence in
both renders is the always-section evidence, since `always` is the only
section both variants share for this line). Engine-download flags and
the mid-body bound are Step 4, decided by its spike; do not pre-empt
them here with `Invoke-WebRequest` flag edits that Step 4 would revert.

## Step 4: PowerShell mid-body bound via download helper (D3 primary)

Spike first (throwaway, on a Windows runner with `pwsh` and on a manual
PS 5.1 host if available): exercise `[Net.HttpWebRequest]` for
(i) manual redirect following with per-hop headers (the design below;
framework auto-redirect stripping behavior is not relied on, per D3),
(ii) a trickle body with `ReadWriteTimeout` set, (iii) proxy-from-
environment behavior, (iv) `file://` handling via the explicit branch
below. Record results on the issue. Proceed only if all behave;
otherwise take the fallback branch below and skip the helper. The spike
is a gate on this step's merge, not a substitute for Step 6's manual
5.1 evidence.

Implementation in `install.ps1.tmpl`:

- One helper in the `always` section (both variants), after the Step 1
  timeout block:

Headers arrive via an optional `-HeadersForUrl` scriptblock (engine call
sites pass `{ param($u) Get-AuthHeaders $u }`; generic calls omit it,
since `Get-AuthHeaders` exists only in the engine render). Redirects are
followed manually inside this one function from the first commit (D3):
`AllowAutoRedirect = $false`, the callback re-invoked per hop so the
token attaches only to eligible origins and never crosses to
`objects.githubusercontent.com` or any other redirect target. Shape
(PS 5.1-safe; the loop body is the spec, exact formatting per Step 0b):

```powershell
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
    $currentUrl = $Url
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
        if ($status -ne 200) { throw "download failed: $currentUrl : HTTP $status" }
        $expectedLen = $response.ContentLength
        $stream = $response.GetResponseStream()
        try {
          $file = [IO.File]::Create($part)
          try {
            $stream.CopyTo($file)
            $file.Flush()
            $actualLen = $file.Length
          } finally { $file.Dispose() }
          if ($expectedLen -ge 0 -and $actualLen -ne $expectedLen) {
            throw "download failed: $currentUrl : truncated body ($actualLen of $expectedLen bytes)"
          }
        } finally { $stream.Dispose() }
        Move-Item -LiteralPath $part -Destination $OutFile -Force
        return
      } finally { $response.Dispose() }
    }
  } catch {
    if (Test-Path -LiteralPath $part) { Remove-Item -LiteralPath $part -Force }
    throw
  }
}
```

  (`-in` exists in PS 3.0+, safe on 5.1. `continue` inside `try/finally`
  still runs the `finally` disposal; verify in spike. This exact block
  is `PS_DOWNLOAD_HELPER` in the fuzz harness: same variable names
  (`$initialUri`/`$part`/`$status`/`$location`), same property order,
  same error strings, outer `try/catch` `.part` cleanup, and
  `-PathType Leaf` so a directory `file://` URI is "not found", not a
  copy source. The fallback `catch` after `catch [Net.WebException]`
  keeps the uniform `download failed:` prefix for non-WebException
  transport failures.)

  Non-obvious requirements this shape encodes, learned in review:
  - `file://` bases (`INSTALL_RELEASE_BASE` / `OXDOCK_RELEASE_BASE`
    overrides, staged-bundle fixtures) must work: bare
    `[Net.HttpWebRequest]::Create` returns `FileWebRequest` for file
    URIs, which lacks `ReadWriteTimeout`/`StatusCode` and would throw
    `HTTP 0`. The explicit scheme branch copies via `LocalPath` and
    throws the same `download failed: <url> : ...` shape on a miss.
  - Scheme pinning (initial and every hop): the `file` branch is the
    only non-http(s) path, taken once before the loop. Inside the
    loop the resolved `$nextUri` is validated before any request is
    created: scheme must be `http`/`https`, and an `https` initial
    scheme forbids any later `http` hop. Without this a
    `302 Location: file://evil/share/x` makes
    `[Net.HttpWebRequest]::Create` return a `FileWebRequest` against
    a remote UNC path on Windows (SMB/NetNTLMv2 exposure, then a
    crash on `HttpWebRequest`-only properties), and `ftp://` returns
    `FtpWebRequest` (crash casting the response). The post-loop
    `too many redirects` throw is deleted: unreachable, since the
    in-branch `$hop -eq 10` throw is the single owner.
  - Every filesystem cmdlet uses `-LiteralPath` (`Test-Path`,
    `Copy-Item`, `Move-Item`, `Remove-Item`): the positional `-Path`
    binder treats `[`/`]` as wildcard ranges, so a cache/temp path or
    asset name containing brackets would silently misbehave.
  - `$request.UserAgent` must be set (`oxdock-installer`): raw
    `HttpWebRequest` sends no UA and strict edges answer 403.
  - Body streams into sibling `$OutFile.part`, moved over `$OutFile`
    only on complete success; any failure deletes the `.part`, so a
    `ReadWriteTimeout` can never leave a truncated artifact in
    `OXDOCK_CACHE_DIR` (warm-cache verification would heal it, but do
    not rely on that).
  - Length check before commit: .NET response streams can return EOF
    from `CopyTo` on a premature FIN (server closes before
    `Content-Length` bytes) *without* throwing, where curl exits 18
    (`CURLE_PARTIAL_FILE`). Compare `$response.ContentLength` against
    bytes written and throw `truncated body` on mismatch
    (TODO-FUZZ constraint 2); the tier-2 `RespondTruncated` scenarios
    prove it. `$file.Length` is captured before `Dispose`.
  - `GetResponse` failures arrive as `[Net.WebException]` carrying the
    response for error statuses; extract it so 4xx/5xx surface as
    `HTTP <code>` through the same path as redirects, while transport
    failures without a response become `download failed: <url> : ...`.
  - `$DownloadTimeoutSec * 1000` cannot overflow: D1 caps the value at
    86400 (86,400,000 ms, far inside Int32).
  - `CopyTo` exists on .NET Framework 4.x streams (PS 5.1) and .NET
    Core (pwsh 7). `HttpWebRequest` is deprecated-but-functional on
    pwsh 7; the spike confirms. Truncated bodies still fail closed
    downstream at checksum verification, unchanged.

- Replace all ten call sites mechanically:
  - generic plain lines 204, 206:
    `Invoke-DownloadFile "$Base/$Asset" (Join-Path $tmp $Asset)` and the
    `SHA256SUMS` twin (headers default empty).
  - engine lines 320, 336, 341, 344, 367, 369, 377, 379:
    `Invoke-DownloadFile <same url> <same outfile> { param($u) Get-AuthHeaders $u }`.
  - Update the Step 1 counts in the same commit: IWR flag counts go to
    zero, `Invoke-DownloadFile` count is 2 (generic render) / 8 (engine
    render), `ReadWriteTimeout` present once in both renders.
- Script headers (engine lines 1-13, plain lines 55-69) gain one line:
  downloads stall-bound by `INSTALL_DOWNLOAD_TIMEOUT` (seconds, default
  60) covering connect and body reads. Keep the existing env-pass
  documentation shape.

Verification (b): counts above on both rendered variants; parse gate
unchanged and still green (`integration.rs:477-507`).
Verification (a): `pwsh`-gated loopback tests mirroring Step 2: `Stall`
(headers never arrive) and `Trickle` (partial body then silence;
`ReadWriteTimeout` fires) against the generic script with
`INSTALL_DOWNLOAD_TIMEOUT=2`, run through `pwsh -File` on the Windows
runner; engine variant stall case likewise; warm-cache stalled-probe
case (Step 2 semantics, PS twin at template line 320: bounded loud
failure, cache untouched); `file://` staged bundle installs and a
missing `file://` asset fails with `download failed: <url> : not found`.
Timing: pwsh assertions use the < 25s budget against a 45s hold (Step 2
note), never tight wall-clock. Assert bounded failure, no placement, and
no `.part` file left beside `$OutFile` after trickle/stall failures.
The staged-bundle happy path under `pwsh` (existing smoke legs in
`oxdock-install-smoke.yml`, loopback http) must stay green, and the
redirect behavior is verified in Step 6 (now a merge gate on this step,
not a follow-up PR).

Fallback branch (spike failed): keep `Invoke-WebRequest`, add
`-UseBasicParsing -TimeoutSec $DownloadTimeoutSec` to all eight engine
calls (lines 320, 336, 341, 344, 367, 369, 377, 379), and convert the
two generic calls from `-TimeoutSec 60` to the variable. Verification
(b): `-UseBasicParsing` 8 times and `-TimeoutSec $DownloadTimeoutSec`
8 times in the engine render, 2 `-UseBasicParsing` in generic.
Verification (a): Windows-runner `pwsh` stall test with
`INSTALL_DOWNLOAD_TIMEOUT=2` gated on `pwsh` presence. Mid-body then
closes via documented acceptance: header text in both PS variants
stating the .NET 300s read-timeout default is accepted, asserted by
rendered-text check, decision recorded on the issue. Steps 5-9 read
identically under either branch (`Invoke-DownloadFile` call sites
become `Invoke-WebRequest ... -UseBasicParsing -TimeoutSec
$DownloadTimeoutSec` sites; manual per-hop redirect following is still
required from the first commit in this branch too: an engine-section
wrapper over `Invoke-WebRequest -MaximumRedirection 0` catching the
redirect exception, re-evaluating `Get-AuthHeaders` per hop (generic
plain has no auth to re-evaluate). `Location` extraction is
runtime-split and must branch on the response type, never assume one:
PS 5.1 `HttpWebResponse.Headers['Location']` returns `string`, pwsh 7
`HttpResponseHeaders.Location` returns `[Uri]` with no string indexer,
so use `if ($resp.Headers -is [Net.WebHeaderCollection]) { $resp.Headers['Location'] } else { $resp.Headers.Location.OriginalString }`.
Apply the same scheme pinning as the helper (initial + per-hop
`http`/`https` only, refuse `https` -> `http`; `Invoke-WebRequest`
itself would happily follow `file://`/`ftp://` locations). The
`file://`, User-Agent-equivalent
(`Invoke-WebRequest` sets one itself), and `.part` concerns do not arise
on the IWR path the same way; `.part` discipline still applies if the
wrapper writes directly to `$OutFile` on failure paths the checksum
step cannot distinguish — keep the sibling-temp shape.

## Step 5: Sums-first in the plain sections + named missing member

Scope: plain (generic) sections only, per issue. Engine order (asset,
engine asset, sums, stubs) stays; it verifies multiple members + stubs
against one sums file and its warm-cache logic depends on that order.

`install.ps1.tmpl` plain block (currently lines 203-220): move the
`SHA256SUMS` download and the exact-field lookup above the `$Asset`
download:

```powershell
Invoke-DownloadFile "$Base/SHA256SUMS" (Join-Path $tmp 'SHA256SUMS')   # or IWR form if D3 fallback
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
Invoke-DownloadFile "$Base/$Asset" (Join-Path $tmp $Asset)
$actual = ... # unchanged verification
```

The block from `$hashes = @(` through `$expected = $hashes[0]` is
`PS_SUMS_SNIPPET` byte-for-byte modulo the template's 2-space `try {`
indent (fuzz worker sets `$tmp`/`$Asset`/`$ArchTarget` around it; no
divergent `MISSING:` mini-script; the Step 10 drift gate dedents
before matching, see there).
`[IO.File]::ReadAllText` + split on LF, never `Get-Content`:
`StreamReader.ReadLine` also breaks on a standalone `\r`, so
`<hash>  <asset>\r\r\n` would become a hit plus an empty line, while
awk (`RS="\n"`) and the Rust oracle (`split('\n')`) keep
`"<hash>  <asset>\r"` and return Missing. Splitting on LF only, then
stripping exactly one trailing `\r`, makes all three agree; LF-only
files, a missing final newline, and the empty tail element after a
final LF all parse identically. `ReadAllText` takes the joined path
literally (no wildcard binder): bracket paths safe, no
`-LiteralPath` needed on this call. `TrimStart('*')` is forbidden:
it strips *every* leading `*`, so `**asset` would match; the grammar
allows at most one binary-mode `*`. The `@(...)` wrap is
load-bearing: bare filtering over duplicate matches returns
`Object[]`, and taking `[0]` silently takes the first hash instead
of failing.
One exact `SHA256SUMS` grammar is the single owner for template,
fuzz snippet, and oracle (Step 10): `<hex>[ \t]+[*]<exact-asset>[\r]`
at end of line, no trailing fields, no trailing whitespace (trailing
spaces are part of the filename and therefore a miss), at most one
`*`. Comparison is case-sensitive (`-ceq`) against `$Asset` and
`"*$Asset"`.

`install.sh.tmpl` plain block (lines 422-440): download `SHA256SUMS`
first, capture `$expected` from the exact-grammar guard, download the
asset, then verify against a **synthesized LF-only** checklist line.
The old lines 436-440 filter (`awk '$2 == a ...' SHA256SUMS | sha256sum -c -`)
is deleted, not kept: it has no `\r` strip, so on CRLF sums files
(BSD awk/macOS `shasum`, mawk) `$2` carries `\r` and the install
fails *after* downloading, breaking the CRLF-installs case below.

```sh
download_to_file "$BASE/SHA256SUMS" "$tmp/SHA256SUMS"   # + Step 2 flags/proto, .part-staged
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
download_to_file "$BASE/$ASSET" "$tmp/$ASSET"           # + Step 2 flags/proto, .part-staged
if command -v sha256sum >/dev/null 2>&1; then
  printf '%s  %s\n' "$expected" "$tmp/$ASSET" | sha256sum -c - >/dev/null
else
  printf '%s  %s\n' "$expected" "$tmp/$ASSET" | shasum -a 256 -c - >/dev/null
fi
```

The block from `guard_rc=0` through the final `fi` below is
`SH_SUMS_SNIPPET` byte-for-byte (fuzz worker sets `ASSET`/`TARGET`/
`tmp` around it and runs it in a subshell so its `exit 1` arms become
verdict classes). Asset passes via `ENVIRON["ASSET"]`, never
`awk -v a="$ASSET"`: `-v` interprets backslash escapes in the value,
so a generated filename containing `\n` or `\t` would diverge from
the PS/Rust comparisons.
Two details: explicit `match($0, /^[0-9A-Fa-f]+[ \t]+/)` + `substr`
rest extraction, never default field splitting: `$2` silently eats
trailing spaces/tabs and extra fields, which would classify
`"<hash>  <asset>  "` and `"<hash> <asset> extra"` as hits while the
PS regex and the Rust oracle return Missing on the same bytes; and
`sub(/\r$/, "", line)` strips exactly one trailing CR before matching,
because BSD awk/mawk leave `\r` attached on CRLF sums files. Exit
codes 10/11 distinguish *missing*
from *duplicate* (the old `n != 1` guard conflated them, and the
post-download `sha256sum -c` alone would pass identical duplicates).
Note the guard is not in an `if !` trap and never relies on bare
sequential `$?` capture: under the script's `set -euo pipefail` a bare
failing awk would exit before any capture runs, so the
`|| guard_rc=$?` form (failure in a `||` context does not trigger
`set -e`) is load-bearing; confirm by the duplicate/missing tests
below running the real script.

Verification (b): in both plain renders, the `SHA256SUMS` download index
precedes the asset download index (anchor on the download lines, not
header comments); the `... missing from SHA256SUMS for target ...`
message text present in both renders; rendered generic `install.sh`
contains no `END { exit (n != 1) }` old-filter text. Update the
guard-count assertion at `integration.rs:259-271` in this step:
old pattern `END { exit (n != 1) }` counts become generic **0** /
engine **8** (engine verification sites unchanged, out of scope), and
add the new guard pattern (`exit 10` awk) counts generic **1** /
engine **0**.
Verification (a): shell (local, no pwsh needed): loopback `Record`
server serving a staged bundle whose `SHA256SUMS` lacks the selected
asset; run generic `install.sh`; assert failure, destination empty, and
the recorded request list contains `SHA256SUMS` but never the tarball
path. Adjacent cases in the same harness: CRLF-line-ended sums with a
correct entry installs; duplicate entries for the asset fail before
the tarball request. This strengthens the existing file://
missing-member test (`integration.rs:250-307`), which keeps passing
unchanged. PowerShell: same missing scenario under `pwsh` on the
Windows runner; assert failure before any tarball request in the
record, plus the duplicate-entry case fails naming the duplicate.
Engine-section verification sites (`verify_asset`, `Get-SumHash`
callers) are out of this step's scope per the issue; the Step 10 sums
fuzz records their current CRLF/duplicate behavior as known behavior
rather than silently expanding scope.

## Step 6: Auth-redirect verification gate (merged into Step 4, no separate PR)

Manual per-hop redirects already ship inside the Step 4 helper (D3);
this step is the evidence gate that must pass *before* Step 4 merges,
on both runtimes. There is no intermediate commit with
`AllowAutoRedirect` (or IWR auto-redirect with manually inserted
`Authorization`), because GitHub release downloads redirect cross-host
(github.com -> objects.githubusercontent.com): a forwarding window
would both leak `GITHUB_TOKEN` across origins and break presigned
blob URLs (400/403 when `Authorization` rides along with the signature).

1. Loopback probe (build here, `pwsh`-gated like the parse test): two
   loopback origins A and B (distinct ports). A redirects to B; B
   records request headers; a same-origin path A1 -> A2 records too.
   Drive the real extracted pair (`Get-AuthHeaders` + helper, lifted
   from the engine render like the `gh_curl` probe) with
   `GITHUB_TOKEN` set. Origin policy note: `Get-AuthHeaders` attaches
   only for https github/configured-server URLs, so against plain
   loopback http it returns empty and the probe would be vacuous.
   Exercise per-hop re-evaluation honestly with an origin-scoped
   callback mirroring that policy shape:
   `{ param($u) if ($u.StartsWith($originA)) { @{ Authorization = 'Bearer secret-token' } } else { @{} } }`
   plus recording every URL the callback is invoked with. Assert:
   callback invoked once per hop with the hop URL; B never sees
   `Authorization`; A2 (same origin) still receives it; the final body
   is the served file. A static callback returning the token for every
   URL is explicitly forbidden here: after manual following lands it
   would re-attach at B and invalidate the probe. Under the D3
   fallback branch, drive the IWR wrapper the same way.
2. Manual PS 5.1 retest (category (c), mandatory): same probe executed
   by `powershell.exe` on a Windows 10/11 host (Appendix checklist).
   Record captured headers for A, B, and A2 on the issue. pwsh 7
   results never substitute for this (issue).
3. Failure handling: any leak, missing same-origin re-attach, or hop
   accounting mismatch blocks Step 4's merge; fix inside the Step 4
   helper/wrapper and re-run 1-2. Redirect loops and >10 hops fail
   closed with `download failed: ... : too many redirects` (assert in
   the randomized redirect scenarios, Step 10).

Shell side needs no change: curl strips `Authorization` on cross-host
redirects in modern versions, and the existing token probe
(`integration.rs:309-385`) guards the attach policy; Step 2 keeps it
green.

## Step 7: Outer-fetch hardening on every entry surface

One commit touching all surfaces below, then regenerate. The inner
`always`-section TLS/timeout cannot cover these: they execute before
the script loads.

Shell form. Two review-proven defects rule out the plain
`curl ... "${INSTALL_DOWNLOAD_TIMEOUT:-60}" ... | bash` spelling:
curl accepts `0`/float timeouts (D1: silently disables the bound), and
without `pipefail` (default in sh, interactive bash/zsh) `curl|bash`
exits 0 when curl fails (verified locally: invalid option + empty
stdin -> pipeline exit 0); a mid-body stall also lets `bash` start
executing a partial top-level script. So the documented form validates
(D1 semantics; `${VAR:-60}`: unset and empty both ->60)
and buffers the whole (~30 KB) script before spawning `bash`. The user
visible shape is unchanged: one line, ends `| bash`, nothing downloaded
to a file. Pinned adds `export VERSION=vX;` inside the same subshell.

```sh
(t="${INSTALL_DOWNLOAD_TIMEOUT:-60}"; case "$t" in ''|*[!0-9]*|???????*) echo "invalid INSTALL_DOWNLOAD_TIMEOUT '$t': want integer seconds in 1..86400" >&2; exit 1;; esac; if [ "$t" -lt 1 ] || [ "$t" -gt 86400 ]; then echo "invalid INSTALL_DOWNLOAD_TIMEOUT '$t': want integer seconds in 1..86400" >&2; exit 1; fi; if ! s="$(curl -fsSL --connect-timeout "$t" --speed-limit 1024 --speed-time "$t" --max-redirs 10 --proto '=https' --proto-redir '=https' '<url>/install.sh')"; then exit 1; fi; (trap '' PIPE; printf '%s\n' "$s" 2>/dev/null || :) | bash)
```

Docs surfaces (`install.sh.tmpl` headers, `install.md.tmpl`, root
README) carry statically `https://` URLs, so the scheme check is
collapsed at authoring time: exactly one curl invocation with
`--proto '=https' --proto-redir '=https'` (no `case`, no duplicated
curl). SIGPIPE guard is load-bearing, not decoration: GitHub Actions
runs `bash -eo pipefail`; when `bash` reads the script from a pipe it
stops consuming stdin at the first top-level `exit 0` (engine
warm-cache hit) and closes the read end. `printf` is a bash builtin
running in the left-hand subshell, so the kernel delivers SIGPIPE
directly to that subshell (141) and `|| :` never runs: redirecting
stderr or appending `|| :` alone does **not** fix it. `(trap ''
PIPE; printf ... || :)` ignores SIGPIPE in the left subshell only, so
`write()` returns EPIPE and `|| :` completes with 0; the right-hand
bash keeps the default disposition and its exit status governs.
(Equivalent alternative: `bash -c "$s"`, no pipe at all; the guarded
pipe keeps the documented `| bash` shape.) The validation statement
(prefix through the `fi;` before the curl capture) is
`SH_OUTER_VALIDATION_SNIPPET` in the fuzz harness (Step 10); the
drift gate asserts it plus the full collapsed curl line and the trap
tail separately.

`if ! s="$(curl ...)"` is the `set -e`-safe capture (bare assignment
under `set -e` would exit before any `$?` handling; here curl's own
diagnostic prints and the subshell exits 1). Buffering replaces the
`main()`-guard restructure of `install.sh`: wrapping the whole script
in `main() { ... }; main "$@"` would also stop partial execution, but
touches every top-level statement/trap for a benefit buffering gives
at the one entry point that streams. Direct `bash install.sh` execution
reads a complete file, so no guard is needed there. Note PS has no
equivalent hazard: `irm` returns the complete string or throws before
`iex` runs anything.

PowerShell form (scriptblock-scoped so no variables leak into the
caller's session; PS 5.1-safe):

```powershell
& { $ErrorActionPreference = 'Stop'; if ($PSVersionTable.PSVersion.Major -lt 6) { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 }; $t = 60; if ($null -ne $env:INSTALL_DOWNLOAD_TIMEOUT -and $env:INSTALL_DOWNLOAD_TIMEOUT -ne '') { if ($env:INSTALL_DOWNLOAD_TIMEOUT -notmatch '\A[0-9]{1,6}\z') { throw 'invalid INSTALL_DOWNLOAD_TIMEOUT: want integer seconds in 1..86400' }; $t = [int]$env:INSTALL_DOWNLOAD_TIMEOUT; if ($t -lt 1 -or $t -gt 86400) { throw 'invalid INSTALL_DOWNLOAD_TIMEOUT: want integer seconds in 1..86400' } }; $ProgressPreference = 'SilentlyContinue'; (irm '<url>/install.ps1' -TimeoutSec $t) | iex }
```

Details: `$ErrorActionPreference = 'Stop'` opens the scriptblock
(scoped by `& {}`): without it `irm` inherits the caller's preference
(`Continue` in interactive PS 5.1 / `powershell.exe -Command`), and a
failed fetch would not throw before `iex`. `-bor` preserves the caller's existing protocol flags (plain
assignment would strip e.g. Tls13 process-wide); strict regex before
the `[int]` cast avoids hex/float/whitespace cast quirks (an over-long
digit string overflows the cast and throws — still fail-closed before
`irm`); `$ProgressPreference` assignment is scriptblock-scoped.
Pinned form wraps the download in VERSION save/restore inside the same
scriptblock (env vars are process-wide and not scoped by `& {}`):
`$prevVersion = $env:VERSION; try { $env:VERSION = 'vX'; (irm '<tag-url>' -TimeoutSec $t) | iex } finally { $env:VERSION = $prevVersion }`
(assigning `$null` back removes the variable, restoring absence).
No `-UseBasicParsing` on `irm`: that parameter is `Invoke-WebRequest`'s
(IE/mshtml rendering avoidance); `Invoke-RestMethod` has no such
parameter on PS 5.1 and never used mshtml parsing. `-TimeoutSec` on
`irm` to be confirmed on the manual 5.1 host (Appendix item 1) before
this step merges; pwsh 7 accepts it today.

Per surface:

- `install.ps1.tmpl` / `install.sh.tmpl` header comments: engine and
  plain sections, latest and pinned (4 PS + 4 shell lines). Keep each
  explanation block's prose; only the command lines change, plus the
  Step 8 policy lines where noted.
- `.oxdock/template/shared/install.md.tmpl` lines 9, 15, 22, 26: same
  forms with `{{ $global.stub_url_sh }}` / `{{ $global.stub_url_ps1 }}`
  / workspace URL placeholders. These fences are `sh`/`powershell`
  language fences, not executed by `docs_conformance`.
- `crates/oxdock-installer/.oxdock/template/fragments/overview.md.tmpl`
  lines 58-61: prose summary only — name the bounded forms with literal
  `60` (`curl -fsSL --connect-timeout 60 ... | bash` /
  TLS-prefix + `(irm ... -TimeoutSec 60) | iex`) and point at the script
  headers for the validated forms; the full subshell/scriptblock forms
  would make the sentence unreadable and this surface executes nothing.
  Rendered assertion below checks the markers (`--connect-timeout`,
  `SecurityProtocol`, `-TimeoutSec`) are present.
- `.oxdock/template/github-actions/setup-action/action.yml.tmpl`:
  - line 96 (Unix, executed): replace the bare curl pipe with the
    validate-then-buffer subshell over `"$STUB_URL"` (a variable, so
    unlike docs surfaces the scheme case stays live):
    `https://*` -> `--proto '=https' --proto-redir '=https'`;
    `http://*` -> `--proto '=http,https' --proto-redir '=http,https'`;
    `*)` -> `echo "unsupported STUB_URL scheme" >&2; exit 1` before any
    curl. Keep `${GITHUB_TOKEN:+-H ...}` inside the curl call, and use
    the SIGPIPE-guarded `(trap '' PIPE; printf '%s\n' "$s" 2>/dev/null || :) | bash`
    tail: this leg is exactly where `bash -eo pipefail` + early
    warm-cache `exit 0` + macOS 16 KB pipe would otherwise fail a good
    install with 141.
  - lines 108-112 (Windows `pwsh` leg, executed): apply the scriptblock
    form adapted to the leg's variables, opening with
    `$ErrorActionPreference = 'Stop';`: TLS `-bor` guard, `$t`
    strict validation, then `(irm $stubUrl -Headers $h -TimeoutSec $t) | iex`.
    pwsh 7 makes the guard a no-op but the surface stays in sync.
    This is `PS_OUTER_VALIDATION_SNIPPET` modulo leg variables.
- Do not add a `TimeoutSec`-style flag to the `oxdock-install-smoke.yml`
  loopback fixtures (classified out of scope above).

Regenerate: `cargo run -p oxdock-render`, then review the full diff of
generated outputs (root `README.md`, `install.sh`, `install.ps1`,
`action.yml`, `crates/oxdock-installer/README.md`, plus anything else
the renderer touches). Hand-edited generated files are a review reject.

Verification (b): rendered-text assertions in `integration.rs` (extend
the generic test or add a dedicated rendered-surfaces test reading
generated scripts via `write_assets`, following the
`committed_root_installers_match_the_oxdock_render` path derivation at
`lib.rs:679-684` for root files):

- generated generic + engine `install.sh`: buffered validated subshell
  (`--connect-timeout "$t"`, SIGPIPE-guarded
  `(trap '' PIPE; printf '%s\n' "$s" 2>/dev/null || :) | bash`) in both header
  one-liners, each carrying exactly one `--connect-timeout`; plain
  `download_to_file` (generic) / `gh_curl` (engine, per Step 2 probe)
  carry their flags.
- generated `install.ps1` both variants: `& {` scriptblock form
  opening `$ErrorActionPreference = 'Stop';`, `SecurityProtocol -bor`,
  `-notmatch '\A[0-9]{1,6}\z'`, and `-TimeoutSec $t`
  in the header block (in addition to the in-script guard); pinned
  lines carry the VERSION save/restore.
- root `README.md`: both bounded forms present (shell latest + PS
  latest at minimum; pinned lines too).
- root `action.yml`: Unix leg is the buffered validated subshell;
  Windows leg carries `-TimeoutSec` and the `-bor` TLS guard.
- `crates/oxdock-installer/README.md`: `--connect-timeout`,
  `SecurityProtocol`, `-TimeoutSec` markers present (prose form).
- Header `--connect-timeout` totals (moved here from Step 2; counts
  are occurrences in the whole rendered script): generic = 3 (1 in
  plain `download_to_file` + latest header 1 + pinned header 1);
  engine = 5 (3 in `gh_curl` branches + 2 headers). Any other count
  means a duplicated or dropped curl.
- `cargo test -p oxdock-logic-tests` in this step's own verification
  (docs_conformance / smoke_script_conformance over the touched
  READMEs and header fences): a README/header regression must fail in
  the PR that introduces it, not at Step 9.
- Behavioral (a) shell-only, added here: run the action-leg live-case
  buffered subshell (the docs form is `https`-pinned and cannot dial
  the plaintext loopback) against the loopback `Stall` server with
  `INSTALL_DOWNLOAD_TIMEOUT=2` (fails nonzero, nothing executes —
  serve a script whose first line would create a marker file and
  assert its absence), and with `=0` / `=abc` (fails before any
  request hits the Record log). SIGPIPE case: serve a >128 KB script
  (past Linux's 64 KB pipe buffer, not just macOS's 16 KB: a 26 KB
  payload false-passes on Linux) whose first executed line is
  `exit 0` (warm-cache shape) followed by comment padding, under
  `bash -eo pipefail`; assert exit 0, not 141. Unsupported-scheme
  case: same form with an `ftp://` URL fails before any connection.

Verification (c): manual PS 5.1 retest is mandatory for this step
(Appendix items 1-2). Shell header is a comment on every surface, so a
real-host run of the literal line against a stall listener is the
behavioral evidence; Appendix item 5.

## Step 8: Header documentation (non-header execution) + machine stalls

Headers (`install.ps1.tmpl` engine and plain comment blocks): add two
lines next to the install command block:

```powershell
# Run via the piped form above. .\install.ps1 directly fails under the
# default execution policy ("running scripts is disabled on this system").
```

Verification (b): both rendered PS variants contain `execution policy`
and the error text; both contain the timeout-override line from Step 4.
Verification (c): manual item (Appendix 4): run `.\install.ps1` on a
stock Windows host, confirm the named error matches the header text.

Machine-level stalls: no code. Post the acceptance comment on #409
covering, per case, the bound that does apply and the accepted remainder:

- Proxy auto-detection (WPAD): system-proxy resolution precedes the
  request; `-TimeoutSec` / `--connect-timeout` bound the request phases
  curl/.NET control, proxy discovery latency itself is host config.
  Accepted.
- Broken IPv6-first routing: OS happy-eyeballs behavior; the connect
  bound caps the stall once dialing starts. Accepted.
- Firewall consent prompt for `powershell.exe`: interactive host
  prompt, no timer exists in script land. Accepted; the bounded fetch
  starts once consent is given.

No automated test exists for this item (issue agrees); manual notes
where reproducible, recorded on the issue.

## Step 9: Final sweep and close-out

1. Grep audit, classify every hit (entry surface / internal download /
   loopback fixture / prose comment / classified-out per Current state).
   Match on command verbs and template variables, not literal filenames
   (which miss `{{ $global.stub_url_sh }}` / `stub_url_ps1` / `$stubUrl`
   spellings): `\bcurl\b`, `\birm\b`, `Invoke-RestMethod`,
   `Invoke-WebRequest`, `HttpWebRequest`/`WebRequest::Create`,
   `stub_url_sh`, `stub_url_ps1`, `gh_curl`, `-TimeoutSec`,
   `--connect-timeout`, across `.tmpl`, `.oxfile`, `.sh`, `.ps1`,
   `.yml`, `.md`. Any undocumented entry surface found is fixed in this
   step or explicitly classified out of scope on the issue.
2. Regenerate once more (`cargo run -p oxdock-render`) and confirm the
   tree is clean of further diffs on a second run.
3. Test ladder, in order:
   - `cargo test -p oxdock-installer` (rendered assertions, loopback
     harness, parse gates, committed-root equality, Step 0b whitespace
     lint on every render) and
     `cargo test -p oxdock-installer --test fuzz_download` (Step 10,
     drift gate un-ignored by then).
   - `cargo test -p oxdock-logic-tests` (docs conformance over the
     touched READMEs; `smoke_script_conformance` markers still hold).
   - `cargo test --workspace --tests` before the final step merges.
   - Windows runner: `pwsh` stall/trickle/missing-member tests and the
     PS 5.1 parse leg (`generated_ps1_parses_under_powershell_grammars`)
     green; `oxdock-install-smoke.yml` legs unchanged and green.
4. Diff review checklist: generated files only via renderer; no
   hand-edited README/root installer/`action.yml`; no numeric timeout
   restated at any call site (all read the Step 1 variable or the
   helper); no new fixed port anywhere (loopback tests bind `:0`).
5. Close-out on #409, per item: link the landed commit, attach its
   (a)/(b) evidence, attach manual 5.1 results (Appendix) where the
   issue requires (c), and paste the Step 8 acceptance text. Checkboxes
   flip only with their category of evidence present.

## Step 10: Fuzz / property testing (differential, repo-native proptest)

Yes, this is fuzzable, and the highest-value targets are exactly where
review found divergence risk: the same rule spelled in four execution
contexts (inner/outer x sh/PS) and two checksum parsers. The repo
already runs in-process proptest this way
(`crates/oxdock-logic-tests/tests/fuzz/{fuzz_parity,fuzz_numeric}.rs`,
harness `tests/fuzz_harness.rs`, dev-dep `proptest.workspace`;
run `cargo test -p oxdock-logic-tests --test fuzz_harness`). Follow that
pattern; do not introduce cargo-fuzz/libFuzzer (nightly toolchain, new
CI surface) for shell/PS text logic it cannot execute anyway.

Coverage-guided libFuzzer is the wrong tool here: it instruments Rust
IR, but feedback goes dark across `std::process::Command` into bash/
curl/awk/pwsh, and per-case subprocess spawns cap throughput (hundreds
per second for bash, single digits for cold `pwsh`). Three proptest
tiers instead, all batched so no case pays a process spawn:

| Tier | Surface | Oracle / invariant | Notes |
| --- | --- | --- | --- |
| 1. Batched differential | timeout validation, `SHA256SUMS` parsers | verdict parity vs Rust spec oracle | persistent bash/pwsh workers, base64 line protocol |
| 2. Stateful HTTP | `gh_curl`, `Invoke-DownloadFile`, redirect hops, truncated/corrupt bodies | no cross-origin credential leak; termination; filesystem atomicity; nonzero exit on any fault | generated `Vec<HopAction>`, no wall-clock sleeps in the fuzz loop |
| 3. Template -> AST | renderer output for generated configs | zero `bash -n` / PS `Language.Parser` diagnostics | in-process render, batched parse in one persistent pwsh |

Source of truth: `.opencode/plans/TODO-FUZZ.md` (added by the user) is
the canonical implementation guide for this step; its harness code is
imported with the integration fixes noted in tiers 1-2 below. Where
TODO-FUZZ.md and this plan conflict (PS timeout regex, sums grammar,
helper text, drift-gate coverage, fused `.part` curl leg, RST teardown,
vacuous auth check), this plan wins and TODO-FUZZ.md is patched to
match in the same commit; importing it unpatched deterministically
fails its own differential and drift gate.
Worker lifetime: tests are plain `#[test]` functions driving
`proptest::test_runner::TestRunner` explicitly
(`runner.run(&strategy, |case| ...)`), **not** `proptest!` closures:
`sh_worker`, `ps_worker`, and `DualLoopbackRig` are stack locals
spawned once before `run`, so `pwsh` cold-starts once per test
function instead of once per case (88 at default counts, 768 under
`PROPTEST_CASES=256`). Three `run()` realities shape the harness:
`run(&mut self, impl Fn)` needs `let mut runner` and an `Fn` (not
`FnMut`) closure, so persistent workers sit in `RefCell` and are
borrowed via `borrow_mut()` inside; the shared `fuzz_runner(n)`
constructor builds on `Config::default()` (which reads
`PROPTEST_CASES` at construction; the default case count applies only
when the env var is absent, so `PROPTEST_CASES=256` keeps working)
and sets `failure_persistence` to
`FileFailurePersistence::SourceParallel("proptest-regressions")` with
`source_file: Some(file!())`, without which manual runners write no
`proptest-regressions/fuzz_download.txt` seeds.
`http_hop_sequences_ps` returns immediately when `pwsh` is absent
(before starting the rig) and constructs its worker directly, with
no second presence probe. Unix-only helpers carry `#[cfg(unix)]` so
Windows builds have no `dead_code` failures.
Placement is a single dedicated integration test binary,
`crates/oxdock-installer/tests/fuzz_download.rs` (compiles alongside
`tests/integration.rs`; no `fuzz/` module tree). Setup:
`proptest = { workspace = true }` under `[dev-dependencies]` in
`crates/oxdock-installer/Cargo.toml`. Every proptest gets
`#[cfg_attr(miri, ignore = "...")]`; failing seeds persist to
`crates/oxdock-installer/proptest-regressions/fuzz_download.txt`
(same layout as `crates/oxdock-core/proptest-regressions/`), committed
with the accompanying template fix. Run:
`cargo test -p oxdock-installer --test fuzz_download`
(`PROPTEST_CASES=256` env overrides case counts for extended runs).

Template drift gate: the harness carries canonical snippet constants
(`SH_TIMEOUT_SNIPPET`, `PS_TIMEOUT_SNIPPET`, `SH_SUMS_SNIPPET`,
`PS_SUMS_SNIPPET`, `PS_DOWNLOAD_HELPER`, `SH_OUTER_VALIDATION_SNIPPET`,
`PS_OUTER_VALIDATION_SNIPPET`) and a `#[ignore]`d
`rendered_installers_embed_canonical_hardened_blocks` test, split by
variant because the committed roots are engine-only
(`InstallerConfig::oxdock()`, `lib.rs:674`) and Step 5's plain-only
sums stanzas are stripped from engine renders by `assemble()`:
(a) root `install.sh`/`install.ps1` (engine) must contain
`SH_TIMEOUT_SNIPPET`, `PS_TIMEOUT_SNIPPET`, `PS_DOWNLOAD_HELPER`, and
both outer snippets; (b) an in-process generic render (explicit
`InstallerConfig { variant: Generic, .. }` mirroring the `lib.rs`
test helper; there is no public `generic()` constructor) must contain
all five core snippets plus both outer snippets. Matching is
byte-for-byte after a dedent helper: the plain PS stanza sits under a
2-space `try {` indent in the template while `PS_SUMS_SNIPPET` is
column-0, so the gate strips the common leading indent per line
(`contains_dedented`) instead of failing on indentation alone;
indent uniformity itself remains Step 0b lint's job. The outer
constants are **complete syntactically valid validation statements**
(executable by the Step 7 outer differential workers), not truncated
mid-quote prefixes: `SH_OUTER_VALIDATION_SNIPPET` is
`t="${INSTALL_DOWNLOAD_TIMEOUT:-60}"; case "$t" in ''|*[!0-9]*|???????*) ... exit 1;; esac; if [ "$t" -lt 1 ] || [ "$t" -gt 86400 ]; then ... exit 1; fi;`
and `PS_OUTER_VALIDATION_SNIPPET` is the complete prefix
`$ErrorActionPreference = 'Stop'; if ($PSVersionTable.PSVersion.Major -lt 6) { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 }; $t = 60; if ($null -ne $env:INSTALL_DOWNLOAD_TIMEOUT ...) { ... };`
(the error-scope/TLS prefix both PS headers share, then the timeout
validation). The gate asserts `.matches(needle).count() == 2` for both
outer snippets on both root and generic scripts (latest **and**
pinned headers; a single `.contains()` would pass with one header
drifted), and additionally asserts the full collapsed curl flags
(`--proto '=https' --proto-redir '=https'`) / `irm` line and the
`(trap '' PIPE; ...)` tail as separate substrings, since a complete
outer one-liner embeds a substituted URL and cannot be one constant.
Asserting the plain sums snippets against root files fails
unconditionally and is expressly not the gate. Substring checks
(`function Invoke-DownloadFile`, `ReadWriteTimeout`) are not a
substitute. The PS timeout constant must use `'\A[0-9]{1,6}\z'`;
`PS_DOWNLOAD_HELPER` is the exact Step 4 block (variable names, error
strings, `-PathType Leaf`, outer try/catch, fallback catch, scheme
pinning, `-LiteralPath`, no interior blank line).
Sequencing (per-test ignores, never a whole-file placeholder): the
file lands with Step 1 with **only**
`timeout_validation_matches_oracle_across_shells` active.
`sha256sums_lookup_matches_oracle_across_shells` lands
`#[ignore = "enable in Step 5"]`, and Tier 2 is **two test functions
from landing**: `http_hop_sequences_sh` (`#[cfg(unix)]`,
`#[ignore = "enable in Step 2"]`) and `http_hop_sequences_ps`
(`#[ignore = "enable in Step 4"]`; calls `oxdock_test_config()`
unconditionally so Windows builds have no `dead_code` copy). The
drift gate stays
ignored until Steps 2, 4, 5, and 7 land and roots regenerate. Each
ignore comes off in the commit landing its production code; the
synthetic inline curl placeholder is deleted at import (Step 1), not
"replaced in Step 2", so no intermediate main ever runs a vacuous
atomicity leg. Snippet constants and templates are one edit in two
places, enforced by the gate.

Tier 1 — batched differential (timeout + sums):

- Protocol (per TODO-FUZZ, superseding the earlier base64-everywhere
  sketch): one persistent `bash` worker and one persistent `pwsh`
  worker per test function, each reading line-delimited requests on
  stdin and emitting `OK:<value>`/`ERR` (plus verdict class for sums)
  per line. Bash transport encodes arbitrary bytes as POSIX octal
  escapes decoded via `printf -v raw '%b'` — no GNU-vs-BSD
  `base64 -d`/`-D` divergence on macOS Bash 3.2, and embedded
  newlines/CRLF (`"60\n1"`, `"60\r"`) survive intact. PowerShell
  transport is standard Base64 via `[Convert]::FromBase64String`;
  empty-string env assignment on Windows deleting the variable is
  exactly the runtime behavior under test (D1). Snippets under test
  are the harness's canonical constants (drift-gated against the
  templates, above), not runtime-extracted text — extraction probes
  remain the deterministic tests' job (Steps 1/2), the fuzz tier's
  job is verdict parity at volume. Workers emit exactly one line per
  request: every `ERR:` payload collapses `\r`/`\n` before printing
  (bash `tr '\r\n' '  '`, PS `-replace '[\r\n]+', ' '`), because
  `LineWorker` reads one line per request and a multi-line exception
  message would desynchronize the persistent pipe for all later
  cases; any `ERR:` response fails the case immediately
  (`unexpected worker error`), never mapping into a verdict. The
  sums sh worker additionally separates channels: verdict dispatches
  on the snippet subshell's **exit code** with stderr in its own file
  (collapsed for the protocol), and stdout carries `FOUND:<hash>`
  verbatim: merged-stderr substring matching (`*FOUND*`) both
  discards the hash and misclassifies when `$ASSET` itself contains
  a marker substring.
  Canonical counts: timeout
  `with_cases(24)` x batch 128; sums `with_cases(32)` x batch 32.
- Timeout oracle (independent Rust spec, the D1 rule):
  `match raw { None | Some("") => Some(60), Some(s) if s.bytes().all(|b| b.is_ascii_digit()) && s.len() <= 6 => s.parse::<u32>().ok().filter(|v| (1..=86_400).contains(v)), Some(_) => None }`
  (unset and empty both travel the protocol: `UNSET` sentinel vs
  `SET:<empty>`). Corpus generators:
  regex-shaped digit strings mixed with targeted edges — Unicode digits
  (`\u{0661}\u{0660}`, fullwidth `６０`; catches PS `\d` vs `[0-9]`
  drift), `+60`, `-0`, `0`, `00`, `0x10`, `1e2`, `0.6`, `060`, Int32/
  Int64 boundaries (`2147483`, `2147484`, `i32::MAX`, `u64::MAX`,
  30-digit strings), whitespace/CRLF padding including deterministic
  `"60\n"` / `"1\n"` samples (the .NET `$`-before-trailing-LF trap,
  Step 1 notes: exercised every run, not by PRNG luck), shell/PS metacharacters
  (`$(touch pwn)`, backticks, `$null`) asserting no file appears.
  Actuals: inner sh, inner PS, and both Step 7 outer snippets, verdict
  parity against the oracle. PS worker skip-clean without `pwsh`,
  mandatory on Windows runners. This is the test that would have
  caught curl `0`/float acceptance and `[int]` cast quirks.
- Sums oracle: generated manifests (mixed LF/CRLF, `*` binary markers,
  prefix/suffix collisions `asset.tar.gz.sig` vs `asset.tar.gz`,
  duplicates with conflicting hashes, tab vs multi-space delimiters,
  missing final newline, wrong-length/uppercase hashes, metachars in
  names, standalone-`\r` and `\r\r\n` line endings, trailing spaces,
  extra trailing fields, `**asset` double-asterisk prefixes, hex
  strings of arbitrary length (`[0-9A-Fa-f]{1,70}` incl. wrong-length
  and uppercase), and asset names containing a backslash) classified
  exactly-one / missing / duplicate in Rust; actuals
  are the harness's canonical sums snippets in both workers,
  verdict-class parity. One exact grammar everywhere (Step 5 is the
  owner; template, both snippets, and `rust_sums_oracle` are copies of
  it): `<hex>[ \t]+[*]<exact-asset>[\r]`, no trailing fields, no
  trailing whitespace, at most one `*`. The oracle enforces the same
  prefix rule explicitly: split on `\n` only (never on standalone
  `\r`: PS `Get-Content`/`ReadLine` does, awk and this oracle do not,
  so `<hash>  <asset>\r\r\n` would diverge), optional single trailing
  `\r` stripped, `split_once` on the first `[ \t]+` run after a
  `[0-9A-Fa-f]+` prefix, rest compared exactly (case-sensitive) to
  `asset` or `"*"+asset`. Corpus includes standalone-`\r` and
  `\r\r\n` manifests pinning the LF-only split. Assets containing
  backslashes: shell side passes the asset via `ENVIRON`
  (Step 5), PS comparison is literal `-ceq`, so no escape layer can
  diverge.
  Never `NF` field splitting, never `-split '\s+', 2` + `TrimEnd("\r")`
  alone, and never `TrimStart('*')`: each of those diverges from the
  others on trailing-space lines (`"<hash>  <asset>  "`) or multi-`*`
  prefixes (`"**asset"`). TODO-FUZZ's shipped snippets (`NF >= 2`,
  `-split`, `-eq`) are replaced by the Step 5 forms in both files in
  the same commit. Full-script file:// runs stay deterministic
  integration tests (Step 5), not fuzz iterations. Engine sites are
  recorded as known behavior only (Step 5 scope note).

Tier 2 — stateful HTTP protocol fuzz (no sleeps):

- The loopback server is TODO-FUZZ's dual-origin rig (`DualLoopbackRig`:
  two `127.0.0.1:0` listeners as trusted A / untrusted B, routes +
  recorded headers in shared state, explicit `set_nonblocking(false)`
  + read/write timeouts on accepted streams, join-on-`Drop`) driven by
  a proptest-generated `HttpSequence { hops: Vec<RedirectHop>,
  terminal: TerminalAction }` (hops <= 13 generated, >10 must fail):
  `Redirect { status 301/302/303/307/308, target:
  SameOriginRelative | SameOriginAbsolute | CrossOriginUntrustedB |
  BackToTrustedA | SelfLoop | EmptyLocation | DisallowedSchemeFile |
  DisallowedSchemeFtp }` (`Location: file:///tmp/oxdock-smuggle` and
  `Location: ftp://127.0.0.1:21/payload` prove Step 4/Step 2 scheme
  pinning fail-closed over plaintext http: both must error before any
  such request is created, `will_terminate_cleanly = false`). There is
  deliberately no `HttpsToHttpDowngrade` variant: the rig is plaintext
  `TcpListener`s and cannot complete a TLS handshake to serve the
  initial https response. The downgrade guard is pinned by the
  byte-for-byte drift gate plus Step 6 manual evidence if a TLS rig is
  ever added; tier 2 does not claim to execute it,
  `TruncatedBody { declared_len, sent }` (short body then FIN; this is
  what exercises the ContentLength check in Step 4),
  `ValidBody(bytes)` (200, correct framing; checksum layer is out of
  scope here — corrupt-body rejection is Step 5's file:// tests),
  `HttpStatus(u16)` (204/206/400/401/403/404/500/502),
  `MalformedWire` (non-HTTP garbage). Canonical counts:
  `with_cases(32)` x `Vec<HttpSequence>` of 8, in two independent
  tests (Step 2 enables sh, Step 4 enables ps; neither waits for the
  other):
  - `http_hop_sequences_sh` (`#[cfg(unix)]`): drives **both** real
    wrappers extracted order-independently (`extract_sh_fn(rendered,
    "download_to_file() {")` finds the definition wherever it sits,
    then slices to its column-0 closing brace; no assumption that
    `gh_curl` precedes it): engine `download_to_file`+`gh_curl` from
    the oxdock render, and plain `download_to_file` from the generic
    render. Production flags, `--max-redirs 10`, scalar
    `--proto`/`--proto-redir` (`=file` included) with fail-closed
    `*)`, `.part` staging + `mv`.
  - `http_hop_sequences_ps`: drives `Invoke-DownloadFile` **extracted
    from `oxdock_test_config().render_ps1()`** (slice from
    `function Invoke-DownloadFile {` to its column-0 closing brace),
    never the hardcoded `PS_DOWNLOAD_HELPER` constant (the constant
    is only the drift gate's expected text), via persistent `pwsh`
    worker with an origin-scoped callback (scheme+authority match
    against A).
  Never a synthetic inline `curl -o "$part" && mv` script, which
  would pass atomicity while production code stays non-atomic.
  Auth on this leg is *negative-only by design*: real `gh_curl`
  attaches `Authorization` only on https github/`GITHUB_SERVER_URL`
  origins and never over plaintext http (`integration.rs:359-383`),
  and the rig is plaintext http, so leg 2 asserts the token is absent
  on **every** hop (TrustedA included) with `GITHUB_TOKEN` set and
  `GITHUB_SERVER_URL=http://127.0.0.1:<portA>`. Positive https attach
  stays with the deterministic curl-stub probe (Step 2), which records
  the exact command line `gh_curl` builds per origin class. `Stall`/
  `Trickle` wall-clock cases stay in the deterministic Steps 2/4 tests
  and are excluded from this loop (1-2s sleeps per iteration would
  destroy iteration count for no added state coverage). The Step 2
  `serve_loopback` modes remain for deterministic tests; this rig is
  additive for fuzzing, sharing the socket-lifecycle rules.
- Rig teardown: after writing a truncated response the rig flushes
  then `shutdown(Shutdown::Write)` only (clean FIN), then drains the
  read half briefly (`set_read_timeout(50ms)`, read until EOF/zero)
  before dropping the stream: an immediate `closesocket` after FIN
  can still RST on Windows/Winsock under timing jitter and mask the
  `ContentLength` check with `WSAECONNRESET`. `Shutdown::Both`
  with unread request bytes still in the receive buffer can emit RST,
  turning the premature-FIN case into a socket-reset error that never
  exercises the `ContentLength` check. Temp dirs are unique per
  invocation (`std::process::id()` + `AtomicUsize` counter) behind a
  real RAII guard
  (`struct TempDirGuard(PathBuf)` with `Drop` calling
  `fs::remove_dir_all`): bare trailing `remove_dir_all` calls are
  bypassed by every early `prop_assert!` return
  (`Err(TestCaseError::Fail)`) and leak on each failure/shrink. The
  shipped `oxdock-fuzz-http-{pid}` reuse both leaks and collides.
- Invariants on every sequence: (1) auth, per leg (the legs have
  different correct behavior and must not share one assertion): PS
  leg (origin-scoped callback, Step 6) *positive and negative*:
  `Authorization: Bearer <token>` present on every TrustedA hop
  including `BackToTrustedA`, absent on every UntrustedB hop; a
  callback returning `@{}` unconditionally must fail. Curl leg
  *negative everywhere*: real `gh_curl` never sends the token over
  plaintext http, so no hop (TrustedA or UntrustedB) may carry
  `Authorization` — asserting the old "initial TrustedA hop receives
  it" invariant here would fail production-correct code; (2) loops and >10-hop chains exit nonzero without hanging
  (test-level timeout as backstop only); (3) filesystem atomicity —
  unless the sequence ends in a valid sums+tarball serve, install dir
  and `OXDOCK_CACHE_DIR` hold zero binaries and zero `.part` files;
  (4) every faulted sequence exits nonzero (catches pipeline swallows
  and `StatusCode` coercion bugs). Driven against `gh_curl` (sh,
  local) and the PS helper (pwsh worker where the harness allows,
  else per-sequence `pwsh -File` at reduced case count on the Windows
  runner).
- Step ownership (every tier-1/2/3 claim above lands with a step, or
  it does not exist): Step 0b -> item 4 whitespace metamorphic + item 6
  Rust render proptests; Step 1 -> Tier 1 timeout differential **only**
  (sums and HTTP tests land ignored, see sequencing); Step 2 -> Tier 2
  curl leg against the real wrapper (un-ignore sh half); Step 4 ->
  Tier 2 PS leg (un-ignore ps half); Step 5 -> Tier 1 sums differential
  + sums snippet constants (drift gate un-ignored when Step 7 outer
  snippets also land, since the gate checks both variants whole);
  Step 7 -> outer-fetch differential workers for both Step 7 snippets
  (timeout intent says "both Step 7 outer snippets" above: they are
  added by this step, against the same D1 oracle, not before);
  Step 7 also -> Tier 3 template->AST. TODO-FUZZ.md ships only the
  Tier 1/Tier 2 core; items 4-6 and the outer differential are added
  to the harness by their owning steps. Nothing is claimed before its
  step lands.
4. Whitespace-injection metamorphic (with Step 0b): take rendered
   scripts, inject random blank lines/trailing whitespace/tabs at
   random positions. Oracle is **not** the injection sites: it is the
   five Step 0b lint rules re-evaluated over the mutated document
   (an injection beside an existing blank line newly violates the
   consecutive-blank rule; one before `}` violates the
   blank-before-closer rule; both must be predicted by running the
   rules, not by remembering where blanks landed). Parse invariance
   (`bash -n` / PS parser still pass) is asserted only for injections
   at syntax-safe positions: never immediately after a `\`-continued
   line (sh) or backtick-continued line (PS), and never inside
   here-strings/here-docs; those positions are excluded from the
   parse-invariance half (lint half still runs everywhere).
5. Tier 3 — template -> AST grammar fuzz: proptest generates legal
   `InstallerConfig`s (product/base/pinned-version strategies matching
   the `validate()` grammar in `lib.rs` — generation constrained to
   legal spellings, plus a minority of illegal ones asserting
   `validate()` rejects before any render). Render in-process via
   `render_sh`/`render_ps1`; feed each `install.sh` to one persistent
   `bash -n` worker and each `install.ps1` to one persistent `pwsh`
   worker calling `[Language.Parser]::ParseInput` per script over the
   same base64 stdin protocol (count diagnostics; assert zero). This
   catches quoting/interpolation breakage from config values landing
   in script literals. (The existing per-file parse test
   `integration.rs:477-507` stays as the deterministic gate; this tier
   widens the input space, batched so it does not pay a `pwsh` spawn
   per render.)
6. Rust-side render properties (pure, no subprocess): arbitrary section
   marker soups through `assemble` (never panics; valid inputs filter
   exactly by variant; malformed markers error), arbitrary accepted
   base URLs through `validate`/`substitute` (no leftover
   `__OXDOCK_` token, CRLF input normalizes to LF, output is a fixpoint
   under re-render). These live as unit proptests in `lib.rs` tests or
   the fuzz harness module calling the private fns via the crate's own
   test code.

Not fuzzed, explicitly: network timing itself (stall/trickle durations
are deterministic Steps 2/4 scenarios, excluded from tier 2's loop),
and PS 5.1-only behavior (no oracle available in CI; Appendix manual
items remain the evidence).

## Verification matrix (issue item -> step -> evidence)

| Issue item | Step | Evidence |
| --- | --- | --- |
| Whitespace lint + cleanup (rider, user-requested) | 0b | (b) rendered-output lint test, both variants x sh/ps1/oxfile; generated diff is blank-line deletions only |
| Test-shortenable timeout (prerequisite) | 1 | (a) invalid-value fail-closed, shell local + pwsh gated; (b) owner block in both renders/variants |
| Outer fetch, PowerShell | 7 | (b) all surfaces + rendered diffs; (c) mandatory manual 5.1 |
| Engine downloads, PowerShell | 4 | (b) flag/helper counts; (a) pwsh loopback stall, Windows runner |
| Auth header across redirects, PS 5.1 | 4+6 (gate) | (a) origin-scoped loopback probe: token absent cross-origin, present same-origin; (c) manual 5.1 capture; manual redirects ship in Step 4 from day one |
| `$ProgressPreference` | 3 | (b) both variants, always section |
| Fuzz/property parity (validation, sums, redirects, whitespace) | 10 (+1, 4, 5) | proptest differential vs spec oracle; pwsh contexts Windows-runner gated |
| Mid-body stalls, PowerShell | 4 | (a) pwsh trickle test if helper lands; else (b) header acceptance text + issue decision |
| Machine-level stalls | 8 | No test; accepted text recorded on issue, (c) where reproducible |
| Non-header execution | 8 | (b) header text both variants; (c) manual policy error |
| Missing target asset | 5 | (b) sums-before-asset order both plain renders; (a) loopback record shows no tarball request (shell local, PS pwsh) |
| Outer fetch, shell | 7 | (b) all surfaces; (c) real-host stall run of literal line |
| Engine downloads, shell | 2 | (b) `gh_curl` flags via probe; (a) loopback stall bounded loud failure; token probe keeps passing |
| Generic downloads, shell | 2 | (a) staged installs keep passing + loopback stall case; (b) flags on both plain curls |
| Mid-body stalls, shell | 2 | (a) trickle loopback case, speed rule fires under short override |

## Risks and gotchas

- PS 5.1 grammar: no ternary, `??`, `&&`/`||` chains, or `?.` anywhere
  in `install.ps1.tmpl` additions; the parse gate at
  `integration.rs:477-507` is the only automated guard and pwsh 7 will
  happily parse PS7-only syntax. Write everything in 5.1 shape and let
  the Windows-runner `powershell.exe` parse leg judge.
- `HttpWebRequest` on pwsh 7 is deprecated-but-functional; the Step 4
  spike proves primitive behaviors (manual redirect loop, trickle
  `ReadWriteTimeout`, proxy), but no design point may rely on framework
  redirect stripping: the helper follows redirects manually and
  re-evaluates headers per hop on every runtime (D3).
- `curl` `--speed-limit` semantics: average speed over a
  `speed-time` window, checked after at least that many seconds; with
  `speed-time` equal to the 1-2s test override the trickle test fires
  fast, with the 60s default a genuine stall costs the user 60s, same
  as the connect bound. Accepted by design (D1/D2).
- `file://` staged-bundle tests: connect/speed flags are no-ops for
  local files but curl must still exit 0; Step 2's existing tests prove
  this before the loopback cases are trusted.
- macOS ships bash 3.2: no associative arrays, no `mapfile`; the
  Step 1 validation uses `case` patterns only. `gh_curl` keeps its
  quoted-`"$@"` discipline (word-splitting hazard noted at template
  lines 103-104).
- Engine `gh_curl` is also the latest-probe path (`install.sh.tmpl:333`);
  the PS twin is `install.ps1.tmpl:320`. Semantics chosen in Step 2:
  probe timeout aborts loudly in bounded time in both shells (fail
  closed; never silently serve a stale `latest`). The risk is parity
  drift (sh `set -e` assignment exit vs PS uncaught throw), pinned by
  the warm-cache tests in Steps 2 and 4, not by code symmetry.
- Header one-liners in templates are comments in the generated scripts
  but executable-documentation in READMEs; a quoting mistake there
  (single quotes in PS URL, `VERSION` delivery across the pipe in sh)
  only surfaces on a real host. Appendix item 5 covers the shell form;
  item 1 the PS form.
- Adding `DOWNLOAD_TIMEOUT` validation to the `always` section changes
  generic-script behavior for a previously-ignored env var; that is the
  intended fail-closed change (issue), called out in the Step 0 comment.
- Empty env var semantics are platform-defined (TODO-FUZZ constraint 1):
  Win32/.NET delete on `""` assignment, so PS reads `$null`; sh keeps
  `""`. D1 therefore defaults empty to 60 in both — and the fuzz oracle
  encodes exactly that, so a future "strict empty" cleanup in either
  template fails tier 1 by design.
- Premature FIN is silent on .NET (TODO-FUZZ constraint 2): without the
  `ContentLength` check the PS helper would commit truncated `.part`
  bodies that curl rejects with exit 18. Chunked responses
  (`ContentLength == -1`) skip the check and rely on downstream
  checksum for detection, same as curl.
- Redirect caps differ by default (curl 50, helper 10): without
  `--max-redirs 10` on every curl site the two runtimes terminate
  chains at different hops and tier 2's parity assertions between the
  curl and PS legs would be meaningless (TODO-FUZZ constraint 3).
- Redirect scheme smuggling: without per-hop scheme pinning a
  `Location: file://evil/share/x` reaches `[Net.HttpWebRequest]::Create`
  and instantiates `FileWebRequest` against a remote UNC path on
  Windows (SMB negotiation, NetNTLMv2 disclosure risk), `ftp://`
  instantiates `FtpWebRequest` and crashes the response cast, and
  `https://` -> `http://` downgrade lets a MITM replace both
  `SHA256SUMS` and the asset (trust is sums-only, no signature).
  Step 4 pins schemes in the helper; Step 2/7 pin them in curl via
  `--proto`/`--proto-redir`; tier 2 generates all three shapes.

## Appendix: Manual PowerShell 5.1 retest checklist

Host: Windows 10/11, stock Windows PowerShell 5.1 profile, default
execution policy, no `pwsh` involved. Record output per item on #409.

1. Outer fetch: run the latest and pinned PS one-liners from Step 7
   verbatim. Confirm: no parser errors, TLS prefix executes cleanly,
   `irm -TimeoutSec` accepted by 5.1, install completes. Then set
   `INSTALL_DOWNLOAD_TIMEOUT=5` and point the URL at a non-responding
   loopback stall listener; confirm loud failure in ~5s, not a hang.
2. Outer fetch with `INSTALL_DOWNLOAD_TIMEOUT=abc`: confirm immediate
   loud failure before any network activity.
3. Redirect auth: run the Step 6 loopback probe under `powershell.exe`;
   attach the target server's captured headers. Confirm no
   `Authorization` header at the cross-origin target and that the
   same-origin target still receives it. Any leak blocks Step 4.
4. Non-header execution: run `.\install.ps1`; confirm the error names
   execution policy / "running scripts is disabled on this system"
   matching the header text from Step 8.
5. Shell outer fetch (Unix host): run the literal Step 7 curl line
   with the URL rewritten to `https://127.0.0.1:<port>/install.sh`
   against a raw TCP stall listener (accepts, never speaks) with
   `INSTALL_DOWNLOAD_TIMEOUT=5`. The scheme **must** be https: the
   docs form pins `--proto '=https'`, so an `http://` loopback URL
   aborts instantly with `CURLE_UNSUPPORTED_PROTOCOL` and tests
   nothing; against https the stalled TLS handshake is what
   `--connect-timeout` bounds. Confirm bounded loud failure in ~5s
   and that nothing reaches `bash`.
6. Mid-body: downstream of a trickle server (headers + partial body,
   then silence) with `INSTALL_DOWNLOAD_TIMEOUT=5`, confirm the
   generic PS install aborts in ~5s (helper path) or record the 300s
   acceptance decision (fallback path).
7. Progress silence: run a normal PS install on 5.1 and confirm no
   per-chunk progress rendering (visual/manual only).

Completion rule: every item above either passes with output recorded on
the issue, or its step does not close. The `pwsh` parse gate and
rendered-text assertions are supporting evidence, never substitutes.

