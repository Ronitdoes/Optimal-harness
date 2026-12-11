# Harness End-to-End Test Report

**Date:** 2026-12-11 · **Workspace:** `D:\projects\OPTIMAL` (Optimal harness itself, Rust,
Windows 10.0.26300) · **Method:** live tool calls from inside the harness under test, plus
source inspection of the workspace layer (`src/workspace*`).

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

Everything else tested — reads, paging, search, edits, proposals, shell semantics, output
truncation + continuation, delete/restore, Unicode handling — **passed**.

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

*Report generated by an in-harness end-to-end pass; findings F1–F4 are reproduced from live
tool calls above, F5 entries are verified passes.*
