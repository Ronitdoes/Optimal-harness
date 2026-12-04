# Harness audit recheck, November 29, 2026

Historical snapshot. See the [current harness audit assessment](../../harness-audit-recheck-2026-11-29.md) and [native verification record](../../qa-harness-verification.md).

**Scope:** The six open findings in [HARNESS-AUDIT-OUTSTANDING.md](HARNESS-AUDIT-OUTSTANDING.md).
**Method:** Live tool probes run inside the harness, plus source inspection. No native test run.
**Result:** 1 fixed, 2 documented as intentional, 3 still open.

## Verdicts

| # | Finding | Verdict |
|---|---|---|
| 1 | Scoped subprocess views audit the whole source tree | Mitigated and documented, not removed |
| 2 | ACL audit delayed by in-flight synchronous I/O | Fixed |
| 3 | Existing-file edits are not applied in place | Not fixed, now documented as intentional |
| 4 | Working tree and stale audit evidence | Not resolved |
| 5 | Native runtime verification | Not reproducible in this environment |
| 6 | Future-dated follow-up and overlapping reports | Partly resolved |

## Environment limits

`cargo`, `rustc` and `git` are not on `PATH` in this sandbox, so no test result below is
runtime-certified here. `git_status` and `git_diff` still work through the harness, and the
system date reads 2026-11-29.

## 1. Scoped subprocess views still audit the entire source tree

Scoped copies work. `execute_command` with a subdirectory path and `git_diff` with a path both
succeeded, and `snapshot_scope()` resolves the requested directory to a copy scope
(`src/workspace/view.rs:284-305`).

The full audit remains. `audited_sandbox()` calls `audit_source(workspace.root)` before
`create_sandbox()` (`src/workspace/view.rs:205-212`), and the benchmark path does the same
(`src/workspace/view.rs:236-253`). `audit_source()` walks the whole root regardless of copy
scope (`src/workspace/view.rs:214-221`).

The audit's fallback conditions are met: the cost is documented (`docs/phase-2.md:31`), the
timeout names the audit stage, and an opt-in benchmark compares root and scoped copies
(`src/workspace/tests.rs:1714`). Avoiding the unrelated-tree walk is still open.

## 2. In-flight ACL I/O is bounded

`run_bounded()` runs each audit on a dedicated worker, caps concurrent audits at four, and
returns to the caller on cancellation or at the deadline
(`src/workspace/view/audit.rs:45-91`, limits at `:15-19`). A stalled native read keeps its
slot and pinned handles until it returns, which is documented at `docs/phase-2.md:33`.

`stalled_leaf_observes_caller_deadline_and_keeps_its_worker_slot`
(`src/workspace/view/audit.rs:309-367`) covers cancellation and deadline expiry, asserts a
waiting audit cannot take the held slot, and reuses the slot after release.

## 3. Existing-file edits stay proposal-only

Confirmed by probe. A valid revision on `edit_file` returned `edit: "unapplied"` with a diff,
and `write_file` with a valid revision returned the same. Only new-file creation returns
`edit: "applied"` (`src/workspace/files.rs:123-136`). A stale revision is rejected with
`invalid_argument`.

This is now declared intentional in the tool descriptions (`src/workspace.rs:717`, `:726`) and
in `docs/phase-2.md:24`, and `use_preview` overlays the proposal in the copy: a preview command
printed the edited bytes. The audit's alternative remedy, renaming the tool to `propose_edit`
and adding `apply_patch`, was not done.

## 4. Working tree and stale evidence

`git_status` no longer times out. The tree is still dirty: 33 modified files, plus untracked
`vendor/gpui-pre-windows/`, `src/workspace/output.rs`, `src/bin/desktop_ui/scroll.rs`, the
three audit reports and this file's scratch directory. The older `tests/qa/qa-*` artifacts are
still present. No clean identified baseline exists.

The three earlier reports now open with a "Historical snapshot" banner pointing at
`HARNESS-AUDIT-OUTSTANDING.md`, so the authority question is answered, but nothing is archived.

## 5. Native verification is not reproducible here

The QA record holds the evidence: two November 29 runs with source archive
`261a40e6d23c96bfee3457c680866647c5de6800` and manifest hashes
`3efbf525...` and `6147c4f4...` (`docs/qa-harness-verification.md:3-51`).

The counts in the status table do not match the later run. "103 service and 120 desktop" is
86+1+16 and 86+1+17+16, which is the earlier bounded-audit run. The ACL and edit follow-up
reports 85+1+16 = 102 service and 119 desktop. One of the two figures should be corrected.

## 6. Follow-up date and overlapping reports

The system date is 2026-11-29, so the "November 29, 2026 follow-up" in
`HARNESS-AUDIT-FINAL.md:125` is no longer future-dated.

Consolidation did not happen. `HARNESS-AUDIT.md`, `HARNESS-AUDIT-RECHECK.md`,
`HARNESS-AUDIT-FINAL.md` and `HARNESS-AUDIT-OUTSTANDING.md` all remain at the root.

## Remaining work

1. Remove the full-source audit from scoped views, or keep the documented cost and benchmark.
2. Decide whether proposal-only editing is final; if so, close finding 3 and drop the
   `apply_patch` suggestion.
3. Commit or stash the local work, archive `vendor/` and the superseded reports, and tag a
   baseline revision.
4. Reconcile the 103/120 and 102/119 test counts in the QA record.
5. Archive the three historical reports and keep one authoritative document.
6. Delete the leftover `tmp-audit-check/` scratch directory.
