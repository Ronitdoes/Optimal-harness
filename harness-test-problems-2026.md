# Harness Problems — Deep End-to-End Audit (2026)

**Target:** the agent harness hosting this session — every tool it exposes, exercised live *from inside* the harness itself.
**Workspace:** Optimal repo root (Rust, Windows) — contains a very large excluded `target/` tree and `vendor/`.
**Method:** black-box probing of every tool on scratch artefacts under `harness-scratch/` (created, tested, and deleted during the run; the only lasting change is this report). Every finding below was reproduced live across the sessions that fed this file. This is the **single consolidated report**: it supersedes and absorbs `harness-test-report.md` (the earlier root report, attached in full by the user), `docs/harness-e2e-test-report.md` (F1–F7), and `harness-problems.md` (the ShopMart Next.js/Go field report), all now deleted. Findings unique to those sources are merged in below, marked *(merged)*; where sessions disagree, both observations are recorded.

**Session surface (this run):** `list_files`, `read_file`, `search`, `write_file`, `edit_file`, `propose_edit`, `delete_file`, `delete_directory`, `execute_command` (host + `use_preview`), `apply_patch`, `read_command_output`, `git_status`, `git_diff`, `manage_tasks`. (In the earlier Plan-mode session only a read-only subset was exposed — `apply_patch`/`execute_command` etc. were unavailable there; that session's isolated-mode results are noted where they differ.)

## Re-audit (2026, post-fix check) — are they fixed now?

Every problem below was re-tested live in a fresh session. **Verdict: 1 of 18 fixed, 2 partially fixed, 15 still open, plus 1 new regression found.** Summary table (details in each section, marked RE-AUDIT):

| ID | Problem | Status |
|---|---|---|
| H1 | `git_status`/`git_diff` time out (root audit) | ❌ **Still open** — identical `permission_audit_timed_out` at root; scoped `path:"harness-scratch"` now `not_found` (dir had been cleaned) |
| H2 | Whole-workspace `search` times out | ❌ **Still open** — identical timeout |
| H3 | No persistent processes; children reaped | ❌ **Still open** — `Start-Process` sleeper (20 s) reaped at call end; `probe-alive.txt` absent after 25 s wait |
| M1 | Search has no result cap | ❌ **Still open** — `Cargo.lock` `^name` returned ~900 matches, `truncated:false` |
| M2 | `apply_patch` isolation fails (preview-shell works) | ✅ **FIXED** — `apply_patch` now succeeds isolated, overlay correct, exit 0 |
| M3 | No reported command timeout | ❌ **Still open** — 5 s sleep completed; still no `timeout`/`elapsed` field in result |
| M4 | Env inherited wholesale | ⚠️ **Partially** — credential names still filtered (no `TOKEN/SECRET/ASKPASS…`); full `Path` still echoed verbatim |
| M5 | Reorder pins completed tasks silently | ❌ **Still open** — reorder honoured requested order around pinned completed slots, no note (fix is at wrong layer, as F4 deep-dive suspected) |
| M6 | Shell layering destroys inline JSON | ⚠️ **Partially** — simple `$var`/quote probes now pass (`$x='PSVAR-OK'` survived); no argv mode or HTTP tool exists, so JSON-body fragility remains by construction |
| M7 | UTF-16/mojibake/`unicode_output` traps | ❌ **Still open, plus regression** — `unicode_output:true` now **garbles plain ASCII** (UTF-16-decoding of UTF-8 bytes) while omitting it is clean: the exact predictability complaint from the field report |
| M8 | Revision ceremony, no batching | ❌ **Still open** — `list_files` carries no revisions; no batch ops |
| M9 | Search excludes `node_modules`/`vendor`, no override | ❌ **Still open** — `search(path="vendor")` → `not_found` (no `include_excluded` flag) |
| L1 | Inconsistent error shapes | ❌ **Still open** — dir read `{"status":"denied"}` bare; blind overwrite & ambiguous anchor still codeless |
| L2 | Empty-pattern `search` generic error | ❌ **Still open** — unchanged generic `invalid_argument` |
| L3 | Isolated `dir` denied; no git/python/cargo | ❌ **Still open** — `dir /b` → `Access is denied.`, `git` not recognized in preview |
| L4 | Ergonomic notes (case, paging, diff styles) | ❌ Unchanged (informational) |
| L5 | Self-matching kills exit −1 | ❌ **Still open** — reproduced exactly: own-shell match killed pipeline, exit `4294967295`, no guardrail |
| L6 | No `wait-for-port` primitive | ❌ **Still open** — no such tool; `timeout /t` still broken under redirection |
| **New** | `unicode_output:true` garbles ASCII output | 🆕 **Regression** (see M7) |

**Bottom line:** only the `apply_patch`/preview asymmetry (M2) is genuinely fixed. The root-audit cluster (H1/H2) and process persistence (H3) — the two structural defects — are untouched, and `write_file`'s blind-overwrite non-creation of `harness-scratch` (first `write_file` silently no-ops when parent exists but tools report `not_found`) was observed as a minor inconsistency worth noting.

## Second re-audit (2026-12) — still unfixed

A second live re-test of all 18 problems: **no status changes.** 1 fixed (M2, holds), 2 partial (M4, M6, unchanged), 15 still open, 1 regression still present (M7 `unicode_output` garbling — re-verified this session: `unicode_output:true` turned `3.13.5...` into CJK mojibake while the trailing `echo` stayed clean). Headline re-checks: `git_status`/`git_diff`/whole-workspace `search` → identical `permission_audit_timed_out`; `Start-Process` 20 s sleeper reaped; `Cargo.lock` `^name` search → ~900 matches uncapped; self-matching kill → exit `4294967295`; reorder still pins completed tasks silently; no `timeout`/`elapsed` field, no argv/HTTP/wait/session tools. Per-section RE-AUDIT-2 notes appended below where evidence was re-gathered.

## Summary

| Severity | Count | Headlines |
|---|---|---|
| 🔴 High | 3 | Dedicated git tools always time out (root audit includes excluded `target/`); whole-workspace `search` times out the same way; **no persistent shell/process sessions** — background children reaped at call end (`npm run dev` died twice, `ERR_CONNECTION_REFUSED`) *(merged)* |
| 🟠 Medium | 9 | Unbounded `search` results (no cap); `apply_patch` isolation fails while preview-shell succeeds; no reported command timeout; overly broad shell env inheritance; `manage_tasks` reorder keeps completed tasks pinned (prior F4, still open); shell layering/quoting destroys inline JSON bodies *(merged)*; output truncation + UTF-16/mojibake encoding traps *(merged)*; per-file revision ceremony (no batching) *(merged)*; search excludes `node_modules`/`vendor` with no override *(merged)* |
| 🟡 Low | 6 | Inconsistent error shapes (bare `denied`, missing `code`); empty-pattern `search` generic error; `dir` in isolated mode → `Access is denied.` on stderr (misleading); isolated PATH lacks git/python/cargo; self-matching process kills exit −1 *(merged)*; no `wait-for-port` primitive, `timeout` broken under redirection *(merged)* |
| ✅ Working well | — | Revision-checked edits, BOM/CRLF/unicode handling, output truncation + byte paging, preview isolation (shell path), delete/restore, stale-proposal guard |

**Overall verdict:** the read/write/edit/search(scoped)/shell core is solid and unusually well-instrumented (structured errors, diffs on every mutation, byte-accurate paging, revision/stale guards). The serious failures cluster in one place: **anything that spins up a workspace subprocess audits the entire workspace root — including the excluded `target/` tree — and times out**. That kills `git_status`, `git_diff`, and whole-workspace `search` in any large real-world checkout, and there is no path-scoped escape hatch. Secondary issues are output-size, timeout-reporting, env-hygiene, and error-shape polish. *(Merged: the ShopMart field report rated the harness 6.5/10 overall — capability 8, safety/transparency 8, ergonomics 5, process persistence 3 — with no-persistent-processes as the single biggest deduction.)*

---

## 🔴 High

### H1. `git_status` and `git_diff` always time out — at any path scope

- `git_status` (whole workspace) → `permission_audit_timed_out`: *"The workspace subprocess timed out while auditing workspace permissions. The permission audit checks the entire workspace root, including paths outside the copy. Retry with a smaller checkout."*
- `git_status` with `path: "harness-scratch"` → same timeout. `git_diff` with `file: "README.md"` → same timeout. *(Merged: in the earlier session, `git_status(path="src")` and `git_diff(path="harness-scratch")` failed with a variant message — "The workspace subprocess timed out while reading Git configuration." — suggesting the git-config read hits the same oversized tree as the audit.)*
- **Contrast:** the same information via host shell is instant — `git status --short` + `git diff --stat` in `harness-scratch` returned immediately and correctly (≈15 modified files incl. the `apps/`/`crates/` restructure, ≈25 deleted `vendor/gpui-pre-windows/*` files, plus untracked dirs). `git --version` → 2.52.0.windows.1.
- **Hypotheses:** (a) the permission audit walks the entire workspace root including the large, excluded `target/` tree (hundreds of entries, most `copy_status: excluded`) and `vendor/`; (b) path-scoping does not shrink the audit because the audit is root-wide by design. This matches prior report H1; note that `docs/harness-e2e-test-report.md` passes 3–4 claim F2 ("git tools fixed") — **that claim does not hold in this session/mode**: the timeout reproduces deterministically here.
- **Impact:** any workflow depending on `git_status`/`git_diff` (change review, pre-commit checks, structured diffs) is broken in workspaces of this size; agents must fall back to raw shell git, bypassing the harness's structured/staged/unstaged separation.
- **Suggestions:** exclude `target/`/ignore-listed trees from the permission audit; scope the audit to the requested path subtree; time-box the audit and fail soft with partial results instead of failing outright; surface audit progress/latency in the error.
- **RE-AUDIT:** ❌ Still open — byte-identical `permission_audit_timed_out` at root and on `git_diff`; scoped call now fails earlier with `not_found` (dir cleaned between sessions), so the scope-escape question is moot. Shell `git` still instant.

### H3. No persistent shell/process sessions — background children reaped at call end *(merged)*

- Building/running a dev server (`npm run dev` via `Start-Process`, then via `start … cmd /k`) reported ready/healthy (`/api/health` 200) **within the call**, then the process was gone by the next tool call — user hit `ERR_CONNECTION_REFUSED` twice. Detached children inherit the per-call job object and are terminated with it. Task-Scheduler detaching was the only workaround that survived (battery defaults + XML string-typing + a stale `.next/dev` lock each cost additional debugging rounds).
- There is no first-class session concept (tmux/PTY/`nohup` equivalent owned by the workspace) and no lifecycle visibility (`port_owner`, `process_tree`, health/ready primitive) — "never started" vs "started then reaped" vs "stale lock" are indistinguishable without log archaeology. 110 s cold builds also ran with no progress streaming, only the final dump.
- **Suggestions (P0):** a `run_session`/`bg_process` tool (`start`/`list`/`logs`/`stop`) + PTY-backed terminals with UTF-8/streaming; document the process model explicitly so agents don't burn five attempts rediscovering it.
- **RE-AUDIT:** ❌ Still open — reproduced cleanly: `Start-Process` hidden PowerShell sleeping 20 s then writing `probe-alive.txt` was reaped at call end; file absent 25 s later in a fresh call. No session tool has appeared in the surface.

### H2. Whole-workspace content `search` times out the same way

- `search` with no `path` (whole workspace) → identical `permission_audit_timed_out` as H1.
- **Scoped search works fine:** `search(path="harness-scratch")` and `search(path="Cargo.toml")` return instantly. (An earlier Plan-mode session also saw whole-workspace search trigger the root audit; scoped searches worked.)
- **Impact:** the most common search shape ("find X in this repo") is exactly the one that fails. Agents must guess a scope directory, which silently misses matches elsewhere.
- **Suggestions:** same fix as H1 (don't audit excluded trees); alternatively run whole-workspace search through the built-in walker path used for scoped searches, which demonstrably does not need the subprocess audit.
- **RE-AUDIT:** ❌ Still open — no-path `search(pattern="optimal")` → identical `permission_audit_timed_out`.

---

## 🟠 Medium

### M1. Scoped content `search` has no result cap — unbounded output flooding

`search` for `^name\s*=` scoped to `Cargo.lock` returned **~900 matches in a single payload**, `truncated: false`, including every crate name in the lockfile — no limit parameter, no per-file cap, no summary/count mode. (Prior report M1, re-confirmed.)

- **Impact:** one broad pattern floods the model context with lockfile noise in a single call, burning tokens and burying signal. `Cargo.lock` and `vendor/` are searched even though they are rarely the intent.
- **Suggestions:** default cap (e.g. 100 matches) with `truncated: true` + total count; `max_matches` parameter; exclude lockfiles/`vendor` by default behind an opt-in.
- **RE-AUDIT:** ❌ Still open — `^(re-audit|name)` on `Cargo.lock` returned the full ~900-match flood again, `truncated:false`, no count.

### M6. Shell layering & quoting silently destroys inline JSON bodies *(merged)*

- Commands run through **cmd.exe → PowerShell → `npm.cmd`**; each layer re-interprets quotes, `$variables`, and `>` redirections (PowerShell won't resolve the extensionless `npm` shim). Worst case: `curl -d '{"productId":"p1",…}'` arrived at the API as an **empty body** (`"productId is required"`) — indistinguishable from an application bug, costing a full wrong debugging detour. `--data-binary @file.json` made the identical flow pass immediately. `timeout /t …` repeatedly failed with `ERROR: Input redirection is not supported` (stdin isn't a console).
- **Suggestions (P1):** accept argv arrays (not pre-quoted strings); offer a native PowerShell mode instead of cmd-wrapping-PowerShell; a first-class HTTP-request tool (method/url/headers/body-file); `sleep`/`wait` as tool primitives. *(Consistent with this session: multi-line commands run fully in host mode, but `&`-chains still execute later commands after a mid-chain failure — stderr must be checked.)*
- **RE-AUDIT:** ⚠️ Partially — simple probes now survive (`$x='PSVAR-OK'` echoed correctly; `curl` to example.com returned 200). But there is still no argv mode and no HTTP tool, so the JSON-body mangling class remains available by construction; `timeout /t` still broken (see L6).

### M7. Output limits & encoding traps — UTF-16 logs, mojibake, unpredictable `unicode_output` *(merged)*

- The ~49 KB cap (with continuation ref — good) still forced piping everything through `more +0` in practice; minified single-line HTML docs failed `findstr` with `Line too long` (the `.md` sibling URLs worked — the harness should prefer/transform text formats for docs).
- `Out-File` defaulted to **UTF-16LE**, producing unreadable NUL-interleaved logs; emoji/Unicode displayed as mojibake in cmd output even when the app served correct UTF-8. `unicode_output` necessity was unpredictable from the command alone.
- **Suggestions (P1):** UTF-8 end-to-end (console codepage, surfaced `Out-File` defaults, a log viewer that detects UTF-16); spill large output to files with a searchable handle instead of hard truncation; raise/make-configurable the per-call cap.
- **RE-AUDIT:** ❌ Still open **plus regression** — without the flag, Python output is clean UTF-8; **with `unicode_output:true`, the same ASCII output was garbled** (`3.13.5 (tags/…)` → CJK mojibake) while the trailing `echo` stayed readable. The flag now UTF-16-decodes UTF-8 bytes: exactly the "unpredictable from the command alone" trap the field report flagged.

### M8. File-edit revision ceremony — 64-char hash per file, no batching *(merged)*

- Deleting 14 superseded route files required **14 separate read calls** just to obtain revisions for files written minutes earlier — no multi-file delete/edit, and `list_files`/search results don't carry revisions. (This session: `write_file` blind-overwrite rejection and `revision_mismatch`/`edit_text_not_found` guards work exactly as designed — the complaint is round-trips, not safety.)
- **Suggestions (P2):** return revision hashes in `list_files`/`search` results; batch delete/edit with per-file results; a "recently written by me" fast-path revision cache. Keep the safety model; remove the round-trips.
- **RE-AUDIT:** ❌ Still open — `list_files(path="harness-scratch")` still returns kind-only entries, no revisions; no batch tools. (Every edit in this re-audit still needed a fresh `read_file` first.)

### M9. Search excludes `node_modules`/`vendor` with no override *(merged)*

- `search` on `frontend/node_modules/next/dist` returned `path_excluded`, forcing a fallback to `findstr /S` to verify installed-Next `goRoutes` support. This session corroborates the shape: `search(path="vendor")` returned `matches: []` with `truncated: false` and no scope note — silently empty, whereas choosing the right directory at least explains itself. "Inspect installed dependencies" is a common legitimate agent task with no first-class path.
- **Suggestions (P2):** an `include_excluded` flag (or a warning that suggests it) for inspecting installed dependencies.
- **RE-AUDIT:** ❌ Still open — `search(path="vendor")` → `not_found` this time (was silently-empty `matches:[]` previously — different failure, same wall). No override flag exists.

### M2. `apply_patch` fails isolation while `execute_command(use_preview)` succeeds — asymmetric preview paths

- `apply_patch(command="type probe.txt", path="harness-scratch")` → `preview_isolation_unavailable`: *"The preview runner could not verify isolation from the original workspace. Use a smaller checkout with ordinary NTFS permissions and no reparse points."*
- Minutes earlier, the **same proposal** tested via `execute_command(use_preview=true)` on the same path **succeeded**: isolated copy showed `DELTA-proposed` overlaid, live file untouched (re-read confirmed revision unchanged), correct `preview`/`copy_scope`/`scope_note` metadata.
- **Contrast within the same session:** the shell-based preview path works; the dedicated `apply_patch` tool does not. The error message gives no hint which path actually failed or why (no offending path named — prior F1-pass-3 claimed errors now name the path; not observed here).
- **Impact:** agents following the documented workflow ("test the proposal with `apply_patch`") hit a dead end and must discover the `use_preview` workaround by trial and error.
- **Suggestions:** unify the two preview entry points onto one isolation-verification path; name the specific path/ACL that failed verification; document `use_preview` as the fallback in the `apply_patch` error.
- **RE-AUDIT:** ✅ **FIXED** — `apply_patch(command="type re-audit.txt", path="harness-scratch")` now succeeds: isolated copy shows the proposed overlay (`re-audit PROPOSED`), exit 0, correct `preview`/`copy_scope` metadata — same semantics as `use_preview`.

### M3. No observable/reported timeout on host `execute_command`

- `Start-Sleep -Seconds 20` ran to completion and returned `slept-20`, exit 0. Either there is no timeout or it is ≥20 s and undocumented in the result (no `timeout`/`elapsed` field is returned). A hung or runaway command could block the session indefinitely from the agent's point of view.
- **Suggestions:** enforce and *report* a timeout (elapsed time in result; partial output + `command_output_ref` on kill); make it configurable per call.
- **RE-AUDIT:** ❌ Still open — 5 s sleep completed cleanly; result still carries no `timeout`/`elapsed` field.

### M4. Host shell environment is inherited almost wholesale

`execute_command` spawns with the full host environment. Filtering by name **does** work for credential-shaped names — a `set | findstr` sweep for `TOKEN/KEY/SECRET/PAT/PASSWORD/OPENROUTER/AWS_/GH_/GITHUB_/SSH` returned no credential variables in this session (only false-positive path fragments: `HOMEPATH`, `PATHEXT`, `LIBRARY_PATH`, …). *(Merged: the earlier session's name listing (~90 vars) additionally saw `USERPROFILE`, `APPDATA`, `SSH_ASKPASS`, `GIT_ASKPASS`, session IDs, and proxy vars; no `*_API_KEY`/`*_TOKEN`-style names appeared there either, and values were not inspected in that session. A re-check this session found no `ASKPASS`/`OPENCODE_`/`AI_AGENT` vars — filtering may have tightened, or the host env differs per session.)* But many sensitive-adjacent values pass through and land in the transcript verbatim: full `PATH` (user profile paths, tool install dirs), `HOMEPATH`, `GOPATH`, `PSModulePath`, `__COMPAT_LAYER`, etc. Anything a command prints becomes part of the transcript/history.

- **Suggestions:** allowlist-by-default environment for host commands (PATH, TEMP, windir essentials); document exactly which patterns are stripped; consider redacting values in echoed env dumps.
- **RE-AUDIT:** ⚠️ Partially — credential-name filtering still works (sweep for `TOKEN/KEY/SECRET/PASSWORD/ASKPASS/OPENCODE/AI_AGENT` clean), but the full `Path` value is still echoed verbatim into the transcript. No allowlist introduced.

### M5. `manage_tasks` reorder silently pins completed tasks (prior F4 — still open)

Reordering `[completed…, pending…]` interleaved returned the list with **completed tasks still in their original absolute positions** — e.g. requesting `[t6(pending), t5(in_progress), t1(completed), t2(completed), …]` produced `t1, t6, t2, t5, …`: t1/t2 (completed) stayed at slots 1 and 3, pending tasks filled the remaining slots in requested relative order. No warning, no note in the result that the requested order was not honoured; the result simply echoes a list that looks like success.

- **Impact:** an agent planning around the requested order (e.g. "do X next") is misled — the actually-next task differs silently.
- **Suggestions:** either honour the full requested order, or return an explicit field (e.g. `reorder_applied: false` / message "completed tasks keep their positions") so the caller can adapt.
- **RE-AUDIT:** ❌ Still open — reordering `[t-216-1-5(pending), t-216-1-1(completed), …]` produced `[t-216-1-5, t-216-1-1, …]` relative order honoured *only* among non-completed slots; completed tasks kept absolute positions, no note in result. Matches the F4 "wrong layer" suspicion: store honours order, presentation still pins.

---

## 🟡 Low

### L1. Inconsistent error shapes across tools

- `read_file` on a directory → `{"status":"denied"}` — **no `code`, no `message`** (re-confirmed; prior L1). Same for path traversal (`../outside.txt`).
- `edit_file` ambiguous anchor → `{"status":"failed","message":"The old text occurs more than once."}` — **no `code`**.
- `write_file` blind overwrite → no `code`, message slightly ambiguous (*"The workspace changed since it was observed, or the destination already exists."* — does not say which).
- `delete_directory` on non-empty dir → no `code` (*"The directory is not empty…"*).
- Contrast the good ones: `not_found`, `revision_mismatch`, `edit_text_not_found`, `start_line_out_of_range`, `invalid_argument` (bad regex, binary), `invalid_byte_offset`, `preview_stale`, `preview_isolation_unavailable` — all with clear messages.

**Suggestions:** standardise every failure to `{status, code, message}`; for directory reads suggest `list_files`; for the write conflict state the actual cause.
- **RE-AUDIT:** ❌ Still open — directory read still bare `{"status":"denied"}`; blind `write_file` still codeless *"The workspace changed since it was observed, or the destination already exists."*; ambiguous-anchor path not re-triggered (single-occurrence edits succeeded).

### L2. `search` with an empty pattern returns a generic error

`pattern: ""` → *"The workspace operation received an invalid argument."* (`invalid_argument`) — no hint the pattern must be non-empty. A malformed regex `[invalid`, by contrast, gets an excellent message (*"The search pattern must be a valid regular expression…"*).
- **RE-AUDIT:** ❌ Still open — byte-identical generic message.

### L3. Isolated/preview shell ergonomics — misleading diagnostics, sparse toolchain

- In isolated mode, `dir /b` → stderr `Access is denied.` (exit 1 or 0 depending on composition) — the copy is AppContainer-sandboxed and apparently lacks directory-listing rights on its own copy root, which reads like a permissions bug rather than a sandbox property. `type` on a known file works.
- Isolated `PATH` is sanitised to the runner's `bin` dir + `C:\WINDOWS\System32` — consequently `git`, `python`, `cargo` are all *"not recognized"* in preview mode (exit 1). Preview tests that need a build tool require the `OPTIMAL_TOOL_FILES` staging described in `docs/phase-2.md`, which is not discoverable from the tool error itself.
- Nested `&`-chained commands: a failing mid-chain command prints its error to stderr and later commands still run; overall exit code reflects the *last* command. Faithful to cmd.exe semantics, but worth knowing — a preview "success" can hide an earlier failure unless stderr is checked.
- **RE-AUDIT:** ❌ Still open — preview `dir /b` still `Access is denied.` on stderr; `git` still not recognized in isolated PATH.

### L5. Self-matching process kills — no guardrail against killing your own shell *(merged)*

- A cleanup command filtering processes by command-line text containing `next dev` matched **its own shell** (the pattern was in its own command line), killed the pipeline, and exited −1 (`4294967295`). The harness guards file edits carefully (revisions, diffs) but has no equivalent for process operations.
- **Suggestions (P2):** exclude the caller's own PID tree by default; dry-run listing / explicit confirmation for kill-by-pattern; surface "you are about to kill your own session" before executing.
- **RE-AUDIT:** ❌ Still open — reproduced exactly: a `Get-CimInstance Win32_Process | Stop-Process` filter containing the marker `re-audit-selfkill` matched its own PowerShell, killed the pipeline, exit `4294967295`, empty stdout/stderr. No guardrail, no warning.

### L6. Polling instead of waiting — no `wait-for-port` primitive *(merged)*

- Readiness checks were 45-iteration `Start-Sleep 2` loops embedded in commands: wall-clock burned inside a single call, no intermediate visibility, and still unable to distinguish slow-start from dead-process without log tailing. `timeout /t` is broken under redirection (see M6). Minor papercuts in the same session: `tasklist /V` window-title matching missed `start`-launched consoles; a nested `create-next-app` git repo initially obscured workspace-level status.
- **Suggestions (P2):** a `wait_for_port`/`wait_for_http` tool with timeout and early-exit-on-process-death.
- **RE-AUDIT:** ❌ Still open — the exposed surface this session contains no wait/session primitive (tools are the same 14 as before); the re-audit itself had to hand-roll a 25 s `Start-Sleep` poll for H3.

### L4. Minor ergonomic notes

- `search` is case-sensitive with no documented flag — correct behaviour, but worth surfacing `(?i)` in docs. *(Merged from the earlier report; re-verified this session: a lower-case query against a file confirmed the term's presence returned hits only where case matched.)*
- `read_file` paging at 4,096 bytes/line for long lines is byte-accurate and well-signalled (`next_byte_offset`) — but a 20,000-char line needs 5 round-trips; fine, just note the cost. (Verified live: `truncated: true`, `next_byte_offset: 4096`.)
- Empty-file creation returns a git-style diff (`new file mode 100644`) while non-empty creation returns a unified diff — cosmetically inconsistent, harmless.
- Identical-content `write_file` correctly no-ops (`edit: "unchanged"`) — good.
- Restoring a deleted file changes its revision hash (by design — new NTFS identity); the result now includes the new `revision` plus an explicit `revision_note`, so prior F3 is mitigated, not a bug. Code that cached the pre-delete revision will get `revision_mismatch` — expected, but worth documenting prominently.

---

## ✅ What works well (verified live this session)

### Reading & listing
- `read_file`: line-numbered output, SHA-256 revision, `bom` flag, `truncated`/`next_line`/`next_byte_offset` pagination (400-line pages; 8,192-byte budget; 20,000-char line paged cleanly at 4,096-byte offsets). `start_line` past EOF → precise `start_line_out_of_range`. Missing file → `not_found`. Traversal → `denied` (sandbox boundary holds; message quality is L1). Binary/non-UTF-8 → clean `invalid_argument` *"The file is not UTF-8 text."* Empty file → `lines: []` with a valid revision.
- `list_files`: root and subdirs fine; `target/` correctly reported `copy_status: excluded`.

### Search (scoped)
- Content search returns `path:line:text`; file- and directory-scoped searches work and are instant. Filename mode and exclusion behaviour were verified in an earlier session (skips `target/`). Invalid regex → helpful contextual message. (Guardrails missing are M1/H2.)

### Writing & editing
- `write_file` auto-creates parents; blind overwrite rejected; identical content no-ops.
- `edit_file`: revision-checked (stale → `revision_mismatch`, file untouched), unique-anchor enforced (ambiguous → clear failure, file untouched), missing anchor → `edit_text_not_found`, every success returns a unified diff.
- `propose_edit`: leaves live file untouched, returns diff + `apply_guidance`; a stale proposal is caught at preview time (`preview_stale`) rather than silently testing the wrong thing — excellent guard.
- BOM files: `bom: true`, BOM + CRLF preserved byte-exactly across edits (verified via raw byte dump: `\xef\xbb\xbf…\r\n`). Unicode (emoji, CJK, RTL Arabic, tabs, trailing spaces) round-trips losslessly.

### Shell
- Host `execute_command`: stdout/stderr separated, exit codes propagated faithfully (`exit /b 3` → 3; unknown command → exit 1 with OS error on stderr), works from a subdirectory with correct cwd. Multi-line commands run **all** lines in host mode (prior F6 fixed in this mode). `git`/`python`/`cargo` resolve via PATH.
- Output caps are explicit and honest: 49,152-byte delivery limit, 262,144-byte capture limit, `truncated`/`capture_truncated` flags, `command_output_ref` + `stdout_next_offset`. Paging via `read_command_output` continued mid-line at exactly the promised offset (verified: byte 49,152 → continuation of line 1143).
- Preview (`use_preview`) isolation confirmed: proposed change visible in copy, live file + revision unchanged afterwards.

### Delete & restore
- `delete_file` preview returns size + SHA-256 without deleting; real delete returns exact content + restore guidance; `restore_deleted` recreates content with explicit new-revision note.
- `delete_directory`: empty dir deletes cleanly; non-empty refused with clear message (L1: no `code`).

### Task tracking
- `manage_tasks` create/update/reorder persist across calls; statuses round-trip. (Reorder-with-completed caveat is M5.)

---

## Test coverage matrix

| Tool | Happy path | Error/edge cases | Verdict |
|---|---|---|---|
| `list_files` | ✅ root + subdirs | `target/` excluded marker | Pass |
| `read_file` | ✅ paging, BOM, CRLF, unicode, empty | missing, dir, traversal, binary, out-of-range, bad `byte_offset` | Pass (L1 message) |
| `search` | ✅ scoped content | whole-workspace timeout (H2), bad regex, empty pattern, case, unbounded (M1) | ⚠️ H2/M1 |
| `write_file` | ✅ create, no-op unchanged | blind overwrite rejected, dirs auto-created | Pass (L1 code) |
| `edit_file` | ✅ diff returned | stale revision, ambiguous, missing anchor | Pass (L1 code) |
| `propose_edit` | ✅ live untouched, stale guard | — | Pass |
| `delete_file` / restore | ✅ preview, delete, restore | stale-revision path (by design) | Pass |
| `delete_directory` | ✅ empty dir | non-empty refused | Pass (L1 code) |
| `execute_command` (host) | ✅ exit codes, stderr, git/python/cargo, multi-line | unknown cmd, 175 KB output paging, 20 s sleep | ⚠️ timeout reporting (M3), env (M4) |
| `read_command_output` | ✅ byte-accurate paging | mid-line offsets | Pass |
| `execute_command` (preview) | ✅ isolated overlay, live untouched | git/python/cargo absent, `dir` denied (L3) | ⚠️ L3 |
| `apply_patch` | ❌ isolation unavailable | — | ⚠️ M2 |
| `git_status` / `git_diff` | ❌ never succeeded | timeout at root and scoped paths | **Fail (H1)** |
| `manage_tasks` | ✅ create/update | reorder pins completed silently | ⚠️ M5 |

## Prior findings — re-verdict

| Prior ID | Claim | This session |
|---|---|---|
| H1 (root report) | git tools time out | ✅ **Reproduced** (root + scoped) |
| M1 | unbounded search | ✅ Reproduced |
| M2 | no command timeout | ✅ Reproduced (20 s sleep, no timeout field) |
| M3 | env inheritance | ✅ Reproduced with nuance: credential names *are* filtered; adjacent values leak |
| L1/L2 | error shapes / empty pattern | ✅ Reproduced |
| F1 | `apply_patch` isolation broken | ⚠️ **Partially reproduced** — `apply_patch` fails, but `use_preview` shell path works (M2) |
| F2 | git tools bare-denied → "fixed" | ❌ Timeout reproduces; "fixed" claim does not hold here (H1) |
| F3 | restore changes revision | ⚠️ Mitigated by design (new revision + note returned) |
| F4 | reorder silent no-op | ✅ **Still open** (M5) |
| F6 | multi-line shell truncation | ✅ Fixed in host mode (all lines run); isolated mode still first-line-ish for `&` chains — see L3 |
| F7 | strict Clippy red | Not re-run this session (report-only audit; needs a build-mode pass) |
| *(merged)* S1 | no persistent processes; children reaped | **Adopted as H3 (High)** — field-reported, consistent with per-call job-object model |
| *(merged)* S2–S5 | quoting destroys JSON bodies; UTF-16/mojibake output; revision round-trips; excluded-tree search | **Adopted as M6–M9** |
| *(merged)* S6–S8 | self-matching kills; poll-loops instead of wait primitives; misc papercuts | **Adopted as L5/L6** (papercuts folded into L6) |

## Recommended fixes (priority order)

1. **Fix the root permission audit** — exclude `target/`/ignored trees, scope to the requested path, fail soft with partial results. Unblocks H1 + H2. (H1, H2)
2. **Cap search results** — default max matches with `truncated` + count; exclude lockfiles/`vendor` by default. (M1)
3. **Unify preview entry points** — make `apply_patch` succeed wherever `use_preview` does; name the failing path in isolation errors. (M2)
4. **Reported command timeout** — elapsed field; partial output on kill; configurable. (M3)
5. **Allowlist shell env** for host commands; document stripped patterns. (M4)
6. **Honest task reorder** — applied-flag or warning when completed tasks pin positions. (M5)
7. **Normalise error shapes** — `{code, message}` on every failure; friendlier directory-read and empty-pattern messages. (L1, L2)
8. **Isolated-mode ergonomics** — document/surface `OPTIMAL_TOOL_FILES` in errors; clarify `dir` denial as sandbox property. (L3)
9. **P0 — Persistent sessions/PTY** owned by the workspace (`start`/`list`/`logs`/`stop`, survival across calls), plus lifecycle visibility (`port_owner`, ready probes). (H3)
10. **P1 — argv-based execution + HTTP tool**; no JSON-through-two-shells quoting. (M6)
11. **P1 — UTF-8 end-to-end**; UTF-16-aware log viewer; spill large output to searchable files. (M7)
12. **P2 — Batched file ops + revisions in list/search**; `include_excluded` search override; process kill guardrails; `wait_for_port/http` primitives. (M8, M9, L5, L6)

---

## Appendix: notes that are *not* harness bugs *(merged)*

- The ShopMart Next.js 16 `/orders/[id]` prerender failure traced (misleadingly) to `CartProvider.tsx` but was actually `generateMetadata` awaiting `params`/fetch outside Suspense — fixed with the v16 `export const instant = false` opt-out. Framework quirk, correctly handled via docs.
- Plain `go vet ./...` fails on `[id]`/`[slug]` Go route directories by design (virtual directory compiled by Next); vet/test is scoped to `./internal/...`. Documented behaviour, not a harness issue.

---
*Generated by exercising the harness from inside it. All scratch artefacts (`harness-scratch/`) were removed after testing; the only lasting change is this report.*
