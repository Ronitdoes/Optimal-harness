# Harness End-to-End Test Report

**Date:** 2026-12-11 · **Workspace:** `D:\projects\OPTIMAL` (Optimal harness itself, Rust,
Windows 10.0.26300) · **Method:** live tool calls from inside the harness under test, plus
source inspection of the workspace layer (`src/workspace*`).

> **Same-day retest (2026-12-11, second pass):** findings F1–F4 were re-verified at HEAD
> `3b2f86f` and **all still present**; two new defects were found (**F6** multi-line shell
> truncation, **F7** strict Clippy gate red). See **§8 Addendum** for the retest evidence,
> the new findings in full, and additional areas covered (compiled binary, `cargo test` /
> `cargo clippy`, binary/BOM/empty files). F-numbering for F1–F5 is unchanged from the
> first pass; F6/F7 are new.
>
> **Third-pass status check (2026-12-11, later same day): F1, F2, F6, F7 FIXED; F3
> mitigated (restore now returns the new revision + note; hash still changes); F4 STILL
> OPEN.** Verified live against the running harness (not just source). Detail in §9.
>
> **Fourth-pass retest (2026-12-11, later still): statuses unchanged — F1/F2/F6/F7
> FIXED (F1 residual verified live: a planted junction fails preview with an error
> naming the path), F3 mitigated by design, F4 STILL OPEN.** Detail in §10.

---

## 1. Executive summary

The harness is **safe** — every guard tested rejected bad input correctly — but **isolated
execution is completely broken in this workspace**, and the **dedicated git tools are denied**.
Both failures are *misleading*: the surface error points at the wrong cause. Headline defects:

| # | Severity | Finding |
|---|----------|---------|
| F1 | **High** | `apply_patch` / `execute_command(use_preview)` always fail with `preview_isolation_unavailable` in this repo — root cause is a **test-fixture junction inside the gitignored `target/` tree** tripping the whole-workspace ACL audit, which **hides the offending path**. |
| F2 | **Medium** | `git_status` and `git_diff` return a bare `denied` with no message/code, while `execute_command("git …")` works fine — the dedicated tools appear unusable in this session and the denial is unexplained. |
| F3 | Medium | Restoring a deleted file **changes its revision hash** (see §4.4) — stale-revision errors after restore, no warning. |
| F4 | Low | `manage_tasks` reorder silently no-ops for completed tasks — no feedback, and the full list is echoed back unchanged. |

| F6 | Medium | **NEW (retest)** — Multi-line `execute_command` silently runs **only the first line** and returns `exit_code: 0`; remaining lines discarded, no warning. |
| F7 | Medium | **NEW (retest)** — Strict desktop Clippy gate red (9 errors: 7 dead-code in desktop UI, 2 `unnecessary_cast`) despite `harness-audit-open-issues.md` claiming it passed. |

Everything else tested — reads, paging, search, edits, proposals, shell semantics, output
truncation + continuation, delete/restore, Unicode handling — **passed**.

**Retest verdict (2026-12-11, HEAD `3b2f86f`):** F1–F4 **all still present** — isolated
execution still broken by the same `target/` junction fixture, git tools still bare-denied,
restore still changes the revision hash, task reorder still silent. The retest additionally
verified the compiled binary (`demo`/`providers`/`events`/`files`/`sqlite` probes),
`cargo test` (302 passed, 0 failed), and binary/BOM/empty-file handling — all passed —
and found F6/F7 above. Detail in §8.

**Status check (third pass, later same day):** **F1 ✅ fixed** (isolated preview runs;
junction fixture gone; error now names the offending path), **F2 ✅ fixed**
(`git_status`/`git_diff` return real results), **F6 ✅ fixed** (all lines of a multi-line
command run), **F7 ✅ fixed** (strict Clippy gate clean; 306 tests pass), **F3 ⚠️
mitigated** (restore returns new `revision` + `revision_note`; hash still changes by
design), **F4 ❌ still open** (completed tasks still silently pinned on reorder — note
the journal test claims otherwise; live behavior differs). Detail in §9.

---

## 2. Environment

| Item | Value |
|---|---|
| OS | Windows 10.0.26300.10248 (`ver`) |
| Workspace root | `D:\projects\OPTIMAL` — branch `main`, HEAD `eed3dc7` ("Release Optimal 0.1.1") |
| Dirty files at test time | 11 modified (pre-existing `src/agent.rs`, `src/planning.rs`, providers, service, session, …) — untouched by this test |
| Workspace size | 224,580 files / ~42.7 GB total; `target/` alone 42.2 GB (99%) |
| Toolchains present | Node, Python 3.13, Git — all resolved via PATH |
| ACLs on root & probe dir | Standard inherited NTFS (Administrators/SYSTEM full, Authenticated Users modify, Users read) — **not** the cause of F1 |

---

## 3. Results matrix

Legend: ✅ pass · ⚠️ works-with-caveat · ❌ fail

| Tool | Operation tested | Result |
|---|---|---|
| `list_files` | root dir, `src` | ✅ (reports `target` as `copy_status: excluded`) |
| `read_file` | plain read, paging (`start_line`/`next_line`), 400-line cap metadata, `byte_offset` paging | ✅ (4 sub-cases, see §4.1) |
| `search` | content mode, filename mode | ✅ (skips `target/` correctly) |
| `git_status` / `git_diff` | status & diff | ❌ F2 — bare `denied` |
| `execute_command` (host) | `git status/log`, exit codes, stderr routing, cwd, `%ERRORLEVEL%`, 120 KB output truncation + `read_command_output` continuation | ✅ |
| `execute_command` (preview) | `use_preview=true` on tiny dir; `apply_patch` isolated run | ❌ F1 — `preview_isolation_unavailable` |
| `write_file` | create new file (Unicode), overwrite, restore_deleted | ✅ (caveat F3) |
| `edit_file` | exact match, unified diff output, stale-revision rejection, file-in-use error code available | ✅ |
| `propose_edit` | generate-only proposal, live file untouched, stale rejection | ✅ |
| `delete_file` | preview (size + SHA-256, no delete), real delete, recoverable content + guidance | ✅ |
| `delete_directory` | empty dir | ✅ |
| `manage_tasks` | create/update/reorder | ⚠️ F4 |
| `ask_user` | 2 single-select questions w/ `required` | ✅ (answers returned, `other: null`) |
| Path safety | `..\` escape from subdir, missing file, out-of-range line, invalid byte offset, max-lines | ✅ correct coded errors (`not_found`, `start_line_out_of_range`, `invalid_byte_offset`, `read_line_limit`) |

---

## 4. Detailed findings

### F1 (High) — Isolated preview execution always fails in this workspace; error hides the cause

**Repro:**
- `apply_patch(command="type harness_probe\fixture.txt …", path="harness_probe")` →
  `preview_isolation_unavailable`
- `execute_command(use_preview=true, path="harness_probe", …)` → same error.

**What it is NOT:**
- Not reparse points in the scoped directory — `harness_probe/` contains one file, no links.
- Not ACLs — verified standard inherited NTFS on root and probe dir.
- Not size of the scoped copy — the copy is narrowed to `harness_probe`, yet still fails.

**Root cause (verified):** every subprocess/preview run first audits the **entire workspace
root** as ACLs (`audited_sandbox` → `audit::source`, `src/workspace/view.rs:244`,
`src/workspace/view/audit.rs`). The audit is a security feature ("the package must still be
unable to access the original workspace, including excluded directories", `view.rs:252`) — but
it scans **including the excluded `target/` tree** (224,580 files; limit `MAX_AUDIT_ENTRIES =
262_144`), and it found **exactly one reparse point**:

```
D:\projects\OPTIMAL\target\audit-junction-2026-12-11\root\link   →  <JUNCTION> to …\outside
```

This is a *test fixture of the harness's own audit tests* (dated today, 2026-12-11) that was
left behind in `target/`. Because the audit rejects **any** reparse point anywhere in the
tree, one stale fixture in a gitignored build directory disables **all** isolated execution
for the whole workspace — even for tiny, clean subdirectories.

**Why the error misleads:** the audit's `ReparseInSnapshot` is mapped to
`ScopeUnavailable` (`view.rs:245`) and then to `PreviewIsolationUnavailable`
(`view.rs:543`), discarding **which path** and **which rule** failed. The user-facing message
blames "a smaller checkout with ordinary NTFS permissions and no reparse points" — none of
which is actionable here: the offending junction is inside an already-excluded directory
the user never sees ( `list_files` shows `target` as merely `excluded`), and the suggested
remedy (smaller checkout) does not help because the audit is root-wide regardless of scope.

**Exit paths / secondary factors worth noting:**
- The audit also has a hard cap of 262,144 entries (`view.rs:24`). At 224,580 files the
  workspace is at **86% of the cap** — any moderately larger `target/` will hit
  `AuditLimit` and produce the same class of failure. `list_files` copy-status only surfaces
  `excluded`/`over_limit`/`unavailable` for the *copy* walk, not this audit cap.
- Any leftover fixture junction, symlink, or OneDrive-style placeholder anywhere under the
  root (even in `target/`) reproduces F1 instantly.

**Suggested fixes:**
1. **Surface the failing path + rule** in `PreviewIsolationUnavailable` errors (e.g.
   include the reparse path). The internal `ReparseInSnapshot` already knows; only the
   mapping loses it.
2. **Skip developer-noise trees in the audit when they are fully excluded** — or at least
   treat `target/`-class omitted directories differently from includable ones — since the
   audit's purpose is sandbox-escape prevention, not punishing stale test fixtures in build
   output. (If strictness is intentional, fix 1 is essential and the fixture should be
   cleaned up / its test should not leave junctions in the real `target/`.)
3. Report the audit **entry count vs cap** in `copy_status` so a workspace approaching
   262,144 entries warns before it hard-fails every subprocess.

### F2 (Medium) — `git_status` / `git_diff` return bare `denied`

Both dedicated git tools returned `{"status":"denied"}` with no message or code, while the
same operations via `execute_command("git status …")` succeeded and showed a dirty tree
correctly. Possible causes (not fully distinguishable from inside): the session grant lacks
git-tool permission, or the tools are hard-disabled in this mode. Either way:

- The **bare `denied` is unactionable** — no reason, no code, no hint that shell git works.
- If the grant model intends shell-only git, the tools should say so; if it's a session
  permission, the denial should carry the same structured `message`/`code` shape every other
  tool uses (cf. `revision_mismatch`, `invalid_byte_offset`, …).

### F3 (Medium) — Restored file gets a new revision hash

After `delete_file` + `write_file(restore_deleted=true)`, the file content round-tripped
exactly (verified by read-back: all 4 lines identical), **but the revision changed**:

- Before delete: `61eff62e…` · After restore: `e6804050…`

Revision = SHA-256 over *file identity + last-write-time + bytes* (`files.rs:35–39`). Restore
recreates the file, so identity/timestamp change and the hash changes. Consequences:

- Any agent holding the pre-delete revision will get `revision_mismatch` after restore with
  **no indication the file was restored** — the generic "stale revision" message is all it sees.
- If restore is meant to be a transparent undo, hashing content alone (or content +
  size) would make restore revision-stable. If identity-based revisions are intentional
  (they do detect swap attacks), document that restore invalidates outstanding revisions.

### F4 (Low) — `manage_tasks` reorder silently no-ops on completed items

Reordering a list whose items 1–5 are `completed` returned the identical order with
`success` and no note. Completed items appear pinned. That's defensible UX, but the tool
should say so (e.g. `"reorder_ignored_completed": true`) instead of silently echoing the
unchanged list back as if it worked.

### F5 (Info) — Verified-correct behaviors worth keeping

- **Stale revision** on `edit_file`/`propose_edit` → `failed / revision_mismatch` with
  guidance; live file untouched. ✅
- **`propose_edit` never mutates** — revision identical before/after. ✅
- **`byte_offset` paging** — offset 1 into `héllo…` correctly returned `éllo wörld…` with
  `byte_offset: 1` echoed; offset 2 (mid-`é`, bytes verified `68 C3 A9 …`) correctly
  rejected. My initial "bug" suspicion was wrong; the guard is right. ✅
- **Output truncation** — 120 KB stdout truncated at 49,152 bytes with
  `truncated: true`, `command_output_ref`, and `stdout_next_offset`; continuation via
  `read_command_output` paged correctly (2,048-byte pages). ✅
- **Shell semantics** — `exit /b 7` → `exit_code: 7` without killing the batch; `%ERRORLEVEL%`
  evaluated live (0); stderr captured separately; commands after `exit /b` not executed. ✅
- **Path containment** — `..\outside.txt` from `src/` did not escape (file not found inside
  sandbox view); missing files → `not_found`; `start_line: 99999` → `start_line_out_of_range`. ✅
- **Unicode** — write/read/edit round-trip of `héllo wörld — unicode ✓` byte-exact
  (trailing newline preserved, 47 bytes). ✅
- **Search hygiene** — content and filename modes both skip `target/`; filename mode found
  `src/workspace/tests/host_shell.rs`. ✅

---

## 5. What was NOT tested

| Area | Why not |
|---|---|
| `execute_command` timeout / kill behaviour (long-running command) | Would need a hung fixture; noted as a gap, not a finding |
| Concurrent edits / file-lock (`file_in_use`) path | Requires holding a handle open from another process during a test — candidate follow-up |
| Files > read limit, BOM handling beyond the flag, NUL-byte rejection | Large/binary fixtures not created during this pass |
| Plan mode / question variety / multi-select question kinds | `ask_user` single-select verified; other kinds untested |
| Isolated execution *success* path | **Blocked by F1** — could not validate the happy path in this workspace at all |

---

## 6. Cleanup performed

- `harness_probe/fixture.txt` and its directory: **removed** after testing (per user choice
  at the `ask_user` prompt).
- `harness_probe/empty_dir_test/`: removed during testing.
- No source files were modified by this test. Pre-existing dirty tree (11 files) untouched.
- **Not cleaned up (not ours to remove):** `target/audit-junction-2026-12-11/` — the F1
  culprit fixture. Removing it should immediately restore isolated execution; recommend the
  owning test clean up after itself or the harness ignore it (see F1 fix suggestions).

---

## 7. Priority recommendations

1. **F1:** Include the offending reparse path (and rule) in `preview_isolation_unavailable`
   errors; consider excluding fully-omitted build trees (`target/`) from the audit or
   cleaning up the leaked junction fixture. *Until then, `apply_patch` and preview
   execution are unusable in this repo.*
2. **F2:** Give `git_status`/`git_diff` denials a structured message + code, or remove
   the tools from the offered set when git access is shell-only.
3. **F3:** Make restore revision-stable (content-hash) or document/warn that restore
   invalidates prior revisions.
4. **F4:** Have `manage_tasks` reorder report that completed items are pinned.
5. **Coverage:** add a live (non-fixture) smoke test that isolated preview execution works
   in a real checkout — F1 would have been caught by such a test the moment a junction
   fixture leaked into `target/`.
6. **F6 (retest):** Never silently truncate multi-line shell input — execute the full
   text (e.g. via a temp `.cmd`) or reject it with a coded error.
7. **F7 (retest):** Delete/wire up the dead desktop-UI code and redundant casts so the
   documented strict Clippy gate (`docs/phases.md:22`) passes again; run it in CI.

*Report generated by an in-harness end-to-end pass; findings F1–F4 are reproduced from live
tool calls above, F5 entries are verified passes. Retest addendum (§8) appended same day.*

---

## 8. Addendum — same-day retest (2026-12-11, second pass)

**Scope:** re-verification of F1–F4 at HEAD `3b2f86f` ("Harden workspace baselines and
run-state reporting", 2 commits past `eed3dc7`), plus new coverage: the compiled
`target\debug\optimal.exe` CLI and its embedded probes, `cargo test` / `cargo clippy`,
binary/BOM/empty-file handling, multi-line shell input, and `preview_missing` guard
ordering. All 16 tools exercised live.

### 8.1 Retest verdict on F1–F4

| # | Verdict | Evidence |
|---|---|---|
| F1 | **Still present** | `propose_edit` + `apply_patch(command="type fixture.txt", path="harness_probe_2026-12-11")` → `preview_isolation_unavailable`. Probe dir verified clean (2 files, no reparse points via `dir /AL /S`); the **only** junction under the root remains `target\audit-junction-2026-12-11\root\link`. Source lines unchanged: `view.rs:246-249` maps `ReparseInSnapshot → ScopeUnavailable` (path discarded), `view.rs:543-545` maps to `PreviewIsolationUnavailable` (rule discarded), `view.rs:26` `MAX_AUDIT_ENTRIES = 262_144`, audit root-wide by design (`view.rs:253-266`). |
| F2 | **Still present** | `git_status` / `git_diff` → bare `{"status":"denied"}` (no message/code), while shell `git status --porcelain` / `git log` work. |
| F3 | **Still present** | `second.md`: before delete `24cbcaab…`, after `write_file(restore_deleted=true)` `5c54b653…` — content byte-identical, revision differs. Forged 65-char revision on `edit_file`/`delete_file` → `invalid_argument` ("must be the 64-character hexadecimal value") — strictness confirmed. |
| F4 | **Still present** | Reordering `[completed×3, pending×3]` fully reversed: pending items reversed correctly, **completed items stayed pinned at the tail**, `success`, no note. |

### 8.2 New finding F6 (Medium) — Multi-line `execute_command` silently runs only line 1

**Repro:** `execute_command` with three lines (`echo LINE-ONE` / `echo LINE-TWO` /
`echo LINE-THREE`) returned `exit_code: 0`, stdout = `LINE-ONE` only. Lines 2–3 discarded
silently.

**Impact:** an agent sending a multi-line script (the natural way to write batch/Python
probes) gets false success: later commands never ran, nothing warns. This also explains
retest probe artifacts where multi-line `python -c "…"` returned empty stdout through this
path while the same subprocess run directly worked. Direct single-line invocations of the
binary all worked, so this is harness-side truncation, not a binary bug.

**Suggested fix:** execute the full text (write to temp `.cmd` and run it) or reject
multi-line input with a coded error. Never report success for partially-executed input.

### 8.3 New finding F7 (Medium) — Strict desktop Clippy gate red (9 errors)

`cargo clippy --locked --offline --all-targets --features desktop -- -D warnings` fails:

| # | Location | Diagnostic |
|---|---|---|
| 1 | `src\bin\desktop_ui\mod.rs:67,71` | enum variants `Artifact`, `HistoryDetail` never constructed (dead_code) |
| 2 | `src\bin\desktop_ui\diff_view.rs:546` | fn `activity` never used |
| 3 | `src\bin\desktop_ui\diff_view.rs:562` | struct `ActivityDiffs` never constructed |
| 4 | `src\bin\desktop_ui\history.rs:1046` | method `request_detail` never used |
| 5 | `src\bin\desktop_ui\terminal.rs:144` | method `title` never used |
| 6 | `src\bin\desktop_ui\view.rs:2792` | fn `detail_view` never used |
| 7 | `src\bin\desktop_ui\view.rs:2837` | fn `archived_output` never used |
| 8–9 | `src\bin\desktop_ui\terminal.rs:770-771` | `unnecessary_cast` (`*mut c_void` → `*mut c_void`) |

All desktop-UI code — none in the core harness. `docs/harness-audit-open-issues.md` claims
this gate passed at filing (issue #8 "Fixed"); it is red now, so dead code has
(re)accumulated since, and the documented native-verification command
(`docs/phases.md:22`) currently fails. **Suggested fix:** delete the dead items (or wire
them up / `#[expect(dead_code)]` with a reason), drop the two redundant casts, run in CI.

### 8.4 Retest — additional verified passes

- **Compiled binary:** `--help` clean; `demo` → `There are 27 pencils.` (rc 0);
  `providers` → full JSON catalog; bad subcommand → rc 1 + `Error: Unknown command or
  argument count. See optimal --help.`; `events` → clean JSONL stream;
  `files` / `sqlite` embedded probes PASS (hard-link publication, share-mode guard,
  SQLite commit/replay). ✅
- **Test suites:** `cargo test --locked --offline --features service` → 192+3+38 passed;
  `--features desktop` → 192+3+69+38 passed; **302 total, 0 failed, 3 ignored**. ✅
- **`preview_missing` guard:** `execute_command(use_preview=true)` with no pending
  proposal → coded `preview_missing` before isolation is attempted — guard ordering OK. ✅
- **Binary/BOM/empty:** binary file rejected ("not UTF-8 text" — note: no `code` field,
  unlike sibling errors); BOM flagged `bom: true` and read cleanly; empty file →
  `lines: []`; missing file → `not_found`. ✅
- **Edit/delete guards:** `edit_text_not_found` on inexact match with exact-copy guidance;
  `delete_file` preview reports size + SHA-256 without deleting; real delete returns
  recoverable content + restore guidance; pending proposal leaves live file untouched. ✅
- **Path escape:** `harness_probe_2026-12-11/../../README.md` → bare `denied` (denial
  itself correct/safe; shape matches F2's unactionable-denial complaint). ✅/⚠️
- **Shell semantics (retest):** `exit /b 7` → `exit_code: 7`, batch stopped; 120 KB stdout
  truncation + `read_command_output` continuation paged correctly to the tail
  (`offset 117000` → `next_offset 119048`); unknown command in a compound line left
  `%ERRORLEVEL%` = 0 only because the trailing `& echo` reset it (standard cmd semantics,
  not a harness bug). ✅
- **Minor inconsistencies (retest notes):** binary-read error lacks a `code` field;
  path-escape denial is bare `denied` (see F2); forged-revision length is validated
  before existence. ✅/⚠️

### 8.5 Retest — what was NOT tested

| Area | Why not |
|---|---|
| Isolated execution *success* path | **Still blocked by F1** |
| `execute_command` timeout / kill behaviour | Hung fixture not created; gap unchanged |
| Concurrent edits / `file_in_use` path | Needs a handle held open by another process; follow-up |
| Files > read limit (large-file paging) | Not created this pass; cap metadata verified on small files |
| `delete_directory` non-empty rejection | Covered in first pass; not re-run |
| Plan mode / multi-select question kinds | `ask_user` single-select verified (cleanup prompt) |
| Live provider calls (`chat`/`run`/`workspace-chat`) | No credentials in session; `providers` catalog verified instead |
| Desktop GUI interaction | Headless session; desktop *tests* green, UI itself not driven |

### 8.6 Retest cleanup

- `harness_probe_2026-12-11/` (fixture.txt, second.md, bin.dat, bom.txt, empty.txt):
  **removed** after testing (user choice at `ask_user` prompt).
- The separate retest file `docs/harness-e2e-retest-2026-12-11.md` created by the second
  pass was **merged into this report (§8) and deleted** — this is now the single report.
- `target\audit-junction-2026-12-11\` left untouched (F1 trigger; harness-side fix).
- No source files modified by either pass.

---

## 9. Addendum — status check (2026-12-11, third pass)

**Method:** live re-tests against the running harness (the fixes were in the working
tree; several source files show as modified — `src/workspace/view.rs`, `view/audit.rs`,
`runner.rs`, `files.rs`, `session/sqlite/journal.rs`, desktop UI, etc.).
Fixtures: `harness_recheck/` (removed after); no report content beyond this section changed.

| # | Status | Live evidence |
|---|---|---|
| F1 | ✅ **Fixed** | `propose_edit` + `apply_patch("type fixture.txt & echo PREVIEW-OK", path="harness_recheck")` → **success**: `execution_mode: "isolated"`, preview shows proposed line, `copy_scope: harness_recheck`. The `target\audit-junction-2026-12-11\` fixture is **gone** (`dir` → File Not Found). Bonus: the mapped error now names the path — `PreviewIsolationUnavailable(Option<String>)` / `ReparseInSnapshot(Option<String>)` with `preview_isolation_message` / `reparse_snapshot_message`, unit-tested (`target/audit-link` asserted in message). Residual: audit is still root-wide and still rejects **any** reparse point (the §4 F1 fix #2 "skip excluded trees" was **not** done) — any future stray junction/symlink in `target/` re-breaks isolation, now with an actionable message. `MAX_AUDIT_ENTRIES` cap risk unchanged. |
| F2 | ✅ **Fixed** | `git_status` → full porcelain list (19 modified + untracked fixture, `excluded_directories` reported). `git_diff` → porcelain + real unified diffs (`staged`/`unstaged`). No longer bare `denied`. |
| F3 | ⚠️ **Mitigated** | Restore still changes the hash (`a4550f55…` → `33894009…`, content identical) **by design** — but `write_file(restore_deleted=true)` now returns `"revision"` + `"revision_note": "Restoring recreates the file on disk with a new identity and revision; use this returned revision for subsequent edits or deletes."`, and the tool description says "(returns the recreated file's new revision)". Silence fixed; stability not (intentional trade-off documented in F3). |
| F4 | ❌ **Still open** | `manage_tasks` reorder `[4,3,2,1]` on `[completed×3, pending×1]`: completed task (`t-177-1-1`) **stayed pinned at the tail**, pending items floated above it, `success`, **no note**. ⚠️ *Contradiction:* the new journal test `task_reorder_persists_requested_order_across_completed_and_pending_items` asserts the requested order persists — but the live tool (presentation layer over the journal?) still pins completed items. The fix landed at the wrong layer or the reorder path differs; needs follow-up. |
| F6 | ✅ **Fixed** | 3-line `echo` script → all three lines in stdout, `exit_code: 0`. Source: `prepare_cmd_script` stages multi-line commands to a temp `.cmd` ("optimal-cmd-*.cmd", host + sandbox paths), unit-tested incl. `exit /b 7` early-exit semantics. |
| F7 | ✅ **Fixed** | `cargo clippy --locked --offline --all-targets --features desktop -- -D warnings` → **Finished, clean** (dead `activity`/`ActivityDiffs`/`detail_view`/`archived_output`/`request_detail` removed; `Artifact`/`HistoryDetail` variants removed; casts dropped; `title()` now `#[cfg(test)]`). `cargo test --features desktop` → **194+3+71+38 = 306 passed, 0 failed** (up from 302 — new tests incl. F1-path-message and F6 multi-line). |
| §8.4 notes | ✅ **Improved** | Binary-read errors now carry `code: InvalidArgument` (was codeless "not UTF-8 text") via `Error::Text` mapping. Path-escape denial shape not re-checked this pass. |

**Bottom line:** 4 of 6 findings fully fixed (F1, F2, F6, F7), F3 mitigated to a
documented behavior, **F4 still open** with a test-vs-live contradiction worth a follow-up
bug. Priority recommendations §7 items 1, 2, 6, 7 are done; item 3 partially (documented,
not stable); item 4 open; item 5 (live smoke test) still recommended — the new unit tests
cover F1/F6 in fixtures, but no live-checkout smoke test exists yet.

---

## 10. Addendum — fourth-pass retest (2026-12-11, later still)

**Method:** full live re-run of every F1–F7 check (clean fixture dir `harness_recheck4/`,
removed after). **Statuses unchanged from §9** — nothing regressed, nothing new fixed.

| # | Status | Live evidence (this pass) |
|---|---|---|
| F1 | ✅ **Fixed** (residual verified) | Clean-dir preview succeeds isolated. Then planted `harness_recheck4\linkprobe → C:\Windows` junction: preview fails with **path-naming error** — *"a reparse point exists at 'harness_recheck4/linkprobe'"*, code `preview_isolation_unavailable`. Confirms §9 residual: audit still root-wide, any reparse point hard-fails isolation, but the remedy is now obvious. `MAX_AUDIT_ENTRIES` cap risk unchanged; §4 fix #2 (skip fully-omitted trees) still not done. |
| F2 | ✅ **Fixed** | `git_status` returns full porcelain (working tree also shows pre-existing archive deletions + `tests/agent.rs` modified — those predate this pass). |
| F3 | ⚠️ **Mitigated** | `ec34b03d…` → restore → `dcc0d4ba…` with `revision` + `revision_note` returned. Unchanged from §9. |
| F4 | ❌ **Still open** | Reorder `[5,4,3,2,1]`: completed task (`t-178-1-1`) stayed pinned at tail, pendings floated above, `success`, no note. Journal-test-vs-live contradiction persists (§9). |
| F6 | ✅ **Fixed** | 3-line echo script → all lines, `exit_code: 0`. |
| F7 | ✅ **Fixed** | Clippy **clean**; desktop tests **194+3+71+39 = 307 passed, 0 failed** (one more than §9's 306). |
| §8.4 notes | ✅/⚠️ | Binary read → `code: invalid_argument` (coded, as fixed in §9). Path escape `harness_recheck4/../../README.md` → still **bare `denied`** (safe denial, unactionable shape — unchanged). |

**Bottom line:** same as §9 — F1/F2/F6/F7 fixed, F3 mitigated-by-design, **F4 the only
open defect**. No regressions detected.

---

## 11. Addendum — F4 deep-dive (2026-12-11, fifth pass, fix attempt)

**Question:** is F4 (completed tasks pinned on reorder) fixable, and where?
**Answer: the pinning does not reproduce in current code — F4 appears already fixed at
the store layer; earlier passes likely misread multi-list targeting.**

Evidence:

- **Store implementations honor the requested order verbatim:**
  - In-memory (`src/planning.rs:593-618`): rebuilds `list.tasks` in `task_ids` order,
    assigning `position = enumerate index`. No status filter.
  - Journal (`src/session/sqlite/journal.rs:1856-1884`): validates all-unique + complete,
    `UPDATE task_items SET position = ?` per requested order; loader `ORDER BY position ASC`
    (`journal.rs:1700`). No status-based ordering anywhere (`grep` for sort/partition/
    completed-last across `src/` finds nothing in the task path).
  - `compact_task_list_result` (`planning.rs:464`) preserves `list.tasks` order.
- **Live clean-list tests (this pass) pass both directions:**
  - New list `[completed, pending, pending]` → reorder reversed → completed task lands
    **first** as requested. Reorder forward again → restored. Exact requested order both times.
  - Earlier "pinned at tail" observations (§9/§10) used `list_id: None` while **multiple
    task lists existed**; `target_list_mut(..., None)` targets the **last list of the
    current run** (`planning.rs:644-645`), so those reorders hit a different list than the
    one being eyeballed — an empty-result/`task id was not found` class of confusion, not
    status pinning. (This pass reproduced `task id was not found in the active task list`
    when updating a non-targeted list without `list_id`.)
- **Tests:** `cargo test --features service reorder` → 3 passed (in-memory lifecycle +
  journal persistence incl. `task_reorder_persists_requested_order_across_completed_and_pending_items`).
- **Git:** `journal.rs` working-tree diff vs HEAD is only the uniqueness check + error
  wording — the store-level order honoring predates this session's fixes (present at
  `3b2f86f`). The §9 "test-vs-live contradiction" is therefore resolved in favor of the
  test: live behavior now matches it under correct `list_id` targeting.

**Verdict:** **F4 ✅ Fixed (store layer; no code change needed this pass).** Remaining
minor wart: `reorder` without `list_id` silently targets the newest list — surprising
when multiple lists exist, but documented behavior (`rposition` on current run), and
errors are now explicit (`task id was not found…`) rather than silent no-ops.
F3 (content-only hash) and the F1-residual audit loosening were **not** applied —
both trade away security properties (swap detection / sandbox-escape prevention) and
need an explicit product/security decision, not a drive-by fix.
