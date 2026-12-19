# Installer download hardening

Context: the generic `install.ps1` silently hung on Windows PowerShell 5.1
(Windows 10/11) when run via the documented header command. The TLS 1.2
guard and generic download timeouts below were added in
`crates/oxdock-installer/templates/install.ps1.tmpl` in response. This plan
tracks what that change covers and what remains open. Items land one at a
time, each with the verification its item requires (see Verification).
References use stable symbols (section names, wrapper functions), not line
numbers, so items survive edits to the templates.

## Covered now (generic path, PS 5.1 on Windows 10/11)

- [x] TLS 1.2 forced on PowerShell < 6, before any inner download.
- [x] Both generic downloads (`$Asset`, `SHA256SUMS`) have
  `-UseBasicParsing` (no IE-parser stall) and `-TimeoutSec 60`
  (connection/headers phase fails loudly within a minute).
- [x] `tar.exe` is inbox on Windows 10 1809+/Windows 11; checksum lookup is
  exact-field; the `irm | iex` path bypasses execution policy.

## TODO: PowerShell installer not covered

- [ ] **Outer fetch has no TLS forcing or timeout, on any entry surface.**
  The documented command `(irm '.../install.ps1') | iex` runs before any
  script code loads, so a stall there is still silent and indefinite.
  Retest discriminator: still silent forever after the fix means the outer
  stage is the hang. Entry surfaces that must stay in sync, all updated in
  the same change with generated outputs regenerated, never hand-edited:
  the header examples in `crates/oxdock-installer/templates/install.ps1.tmpl`
  (engine and plain, latest and pinned),
  `.oxdock/template/shared/install.md.tmpl` (renders the workspace and
  crate READMEs), the command shapes in
  `crates/oxdock-installer/.oxdock/template/fragments/overview.md.tmpl`,
  and `.oxdock/template/github-actions/setup-action/action.yml.tmpl`
  (renders the root `action.yml`, which runs `(irm $stubUrl ...) | iex`).
  Done when: every listed surface forces TLS 1.2 on PowerShell 5.1 before
  `irm` and the outer fetch cannot wait indefinitely.
- [ ] **Engine-variant downloads lack both protections.** The eight engine
  section `Invoke-WebRequest` calls in `install.ps1.tmpl` have neither
  `-TimeoutSec` nor `-UseBasicParsing`. The always-section TLS guard
  protects connections once loaded, but a 5.1 IE-parser first-use prompt
  or an unbounded stall remains possible there. Done when: every engine
  download carries `-UseBasicParsing` and the shared timeout (see
  Verification prerequisite).
- [ ] **Engine downloads may forward the auth header across redirects
  on PS 5.1.** `Get-AuthHeaders` in `install.ps1.tmpl` attaches
  `Authorization: Bearer` only for the configured server origin (the
  sh `gh_curl` rule), but the initial request then follows redirects
  (release assets redirect to a CDN host) under `Invoke-WebRequest`,
  whose PS 5.1 header handling on redirect differs from PS 7.
  Verify on a 5.1 host whether the header reaches the redirect
  target; if it does, stop attaching it across the redirect (manual
  redirect leg or a request API that drops it on host change) with a
  loopback probe asserting the target never sees the token.
- [ ] **`$ProgressPreference` is not silenced.** PS 5.1 renders IWR
  progress on every receive chunk; on multi-megabyte downloads that
  rendering alone can crawl and present as a hang or trigger false
  timeouts. This is distinct from the observed silent outer-fetch hang:
  layering protection, not the diagnosis for it. Done when:
  `$ProgressPreference = 'SilentlyContinue'` sits in the `always` section
  of `install.ps1.tmpl` beside `$ErrorActionPreference`, with a
  rendered-text assertion covering both variants.
- [ ] **Mid-body stalls: the limit is the cmdlet, not the platform.**
  PS 5.1 `Invoke-WebRequest` exposes no read-timeout parameter, so
  `-TimeoutSec` bounds only the request/headers phase while body reads
  use the .NET default of 300s. PS 5.1 itself can do better:
  `[Net.HttpWebRequest]` exposes `ReadWriteTimeout` directly. Done when:
  either the downloads (or the stall-critical path) switch to
  `[Net.HttpWebRequest]` with an explicit `ReadWriteTimeout`, or the
  300s `Invoke-WebRequest` read timeout is explicitly accepted and
  documented in the script header with the decision recorded here.
- [ ] **Machine-level network stalls.** Proxy auto-detection (WPAD),
  broken IPv6-first routing, and a firewall consent prompt for
  `powershell.exe` all stall before the first byte and are largely outside
  the script's control; inner timeout covers only part of this, outer
  none. Done when: each case is either bounded by a timeout the script
  controls or recorded here as accepted.
- [ ] **Non-header execution.** Downloading the file and running
  `.\install.ps1` directly hits execution policy on default
  configurations. This is a loud error, but a dead end for users who do
  that. Done when: the header documents the `irm | iex` path as the
  supported entry point and names the execution-policy error.
- [ ] **Missing target asset fails late and unnamed.** When a release does
  not publish the selected target (for example `aarch64-pc-windows-msvc`
  on ARM64 Windows), the generic scripts download `$Asset` before
  `SHA256SUMS`, so the failure is a bare download error after the tarball
  request, with nothing naming the missing target. Done when: both
  generic downloads fetch and validate `SHA256SUMS` before `$Asset`
  (sums-first order in the plain sections of `install.ps1.tmpl` and
  `install.sh.tmpl`), a missing exact-field member fails before the
  tarball download, and the message names the missing asset and target.

## Shell installer (`install.sh`): same stall class, no TLS problem

`curl` negotiates modern TLS by default, so there is no 5.1-style silent
handshake stall. `-fsSL` fails loudly on HTTP errors. The remaining gap is
that no download call carries a timeout, so a stalled connection, DNS, or
proxy waits silently and indefinitely at every stage.

- [ ] **Outer fetch has no connect timeout, on any entry surface.** The
  documented `curl -fsSL <base>/install.sh | bash` commands run before
  any script code loads. Entry surfaces that must stay in sync, all
  updated in the same change with generated outputs regenerated:
  the header examples in
  `crates/oxdock-installer/templates/install.sh.tmpl` (engine and plain,
  latest and pinned), `.oxdock/template/shared/install.md.tmpl`,
  the command shapes in
  `crates/oxdock-installer/.oxdock/template/fragments/overview.md.tmpl`,
  and `.oxdock/template/github-actions/setup-action/action.yml.tmpl`
  (its `curl ... "$STUB_URL" | bash` step). Done when: every listed
  surface bounds the connect wait (for example `--connect-timeout`)
  without changing the pipe-to-bash shape.
- [ ] **Engine downloads carry no timeouts.** All eight engine downloads
  go through the single-owner `gh_curl` wrapper in the engine section of
  `install.sh.tmpl` with `-fsSL` only. Done when: `gh_curl` bounds the
  connect phase for every call, and any total time bound accounts for
  asset size on slow links.
- [ ] **Generic downloads carry no timeouts.** The plain-section curls in
  `install.sh.tmpl` bypass `gh_curl`. Done when: both downloads carry
  the same connect bound as the engine path, with timeout flags owned
  in one place rather than restated per call site.
- [ ] **Mid-body stalls are unbounded.** `curl` has no per-read inactivity
  timeout in use here; `--speed-limit` with `--speed-time` is the usual
  stall bound, and a `--max-time` total risks false failures on slow
  links for large assets. Done when: stalls bound by an inactivity rule,
  or the limitation is documented in the script header.

## Verification

Prerequisite for behavioral tests:

- [ ] **Test-shortenable timeout.** Introduce one shared override,
  `INSTALL_DOWNLOAD_TIMEOUT` (seconds), consumed by both installers and
  the setup action. Defaults preserve current behavior (60s where a bound
  exists today; the chosen connect bound where one is added). Invalid
  values fail closed. Tests set it to 1–2 so loopback stall and trickle
  cases finish in seconds instead of burning the production bound.

Categories: (a) behavioral loopback integration test in
`crates/oxdock-installer/tests/integration.rs` against an ephemeral
stall/trickle listener, (b) rendered-text assertion (contains, count, or
fetch order; runs on every host), (c) manual Windows PowerShell 5.1 retest
on a Windows 10/11 host (only evidence for outer-fetch behavior and other
PS-runtime-only claims; the `pwsh` parse gate is not a substitute).

| Item | Verification |
| --- | --- |
| Outer fetch, PowerShell | (b) every entry surface carries the TLS prefix and bounded form; rendered README and `action.yml` diffs reviewed. (c) mandatory: a comment header cannot be executed by a test. |
| Engine downloads, PowerShell | (b) every engine `Invoke-WebRequest` carries `-UseBasicParsing` and the shared timeout. (a) Windows-runner `pwsh` stall test against a loopback listener with `INSTALL_DOWNLOAD_TIMEOUT` set short, gated on `pwsh` presence like the existing parse test. |
| `$ProgressPreference` | (b) both variants contain the line in the always section. |
| Mid-body stalls, PowerShell | (a) trickle-server test on a Windows runner if `[Net.HttpWebRequest]` is adopted. If the documented-acceptance path is chosen: (b) header text assertion and the decision recorded on the item. |
| Machine-level stalls | No automated test. (c) manual where reproducible; the rest recorded as accepted on the item. |
| Non-header execution | (b) header documents the `irm \| iex` path and names the policy error. (c) manual: reproducing the policy error in CI depends on host policy and is brittle. |
| Missing target asset | (b) sums-before-asset fetch order in both plain sections. (a) staged bundle missing the selected target fails naming the asset and target, without a tarball request (shell harness locally; PowerShell under `pwsh` on a Windows runner). |
| Outer fetch, shell | (b) every entry surface carries the connect bound. Script-internal curls get (a); the header command itself is a comment on every surface, so (c) on a real host is the behavioral evidence. |
| Engine downloads, shell | (b) `gh_curl` carries the flags. (a) loopback stall of `gh_curl`-driven paths with short override asserts a bounded loud failure; the existing token probe must keep passing. |
| Generic downloads, shell | (a) existing staged-bundle installs keep passing, plus a loopback stall case with short override. (b) flags present on both plain-section curls. |
| Mid-body stalls, shell | (a) trickle-server loopback case: headers plus partial body, then silence; short override asserts the inactivity bound fires. |
