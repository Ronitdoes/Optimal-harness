# Harness Outstanding Issues

Historical snapshot. See the [current harness audit assessment](../../harness-audit-recheck-2026-11-29.md) and [native verification record](../../qa-harness-verification.md).

## Status as recorded on November 29, 2026

| Finding | Disposition |
|---|---|
| Scoped subprocess audit cost | Shell and Git scope the copy. The Windows AppContainer isolation check covers the whole source tree, and its timeout identifies that stage. The startup benchmark measures both root and scoped copies against the same source tree. |
| Stalled ACL I/O | A dedicated, bounded audit worker owns the source handles. The caller returns on cancellation or at the deadline. A stalled native read keeps its slot and handles until the operation returns. An incomplete audit cannot launch a subprocess. |
| Existing-file edits | Both edit tools intentionally return revision-checked proposals with manual apply and test guidance. The documented NTFS guard does not qualify an atomic replacement against independent saves. [Workspace tool contract](../../phase-2.md) |
| Working tree and conflicting reports | Native verification uses an identified source archive and a hashed harness overlay. The original audit, recheck, and final report are historical snapshots. |
| Native verification | The current source passed 103 service tests and 120 desktop tests, including the stalled-I/O and AppContainer loopback regressions. The QA record identifies the source hash and benchmark results. |
| Follow-up date | The November 29 follow-up matches the current workspace date. The date objection below belongs to the earlier report. |

## Historical report

**Date:** 2026-11-27

**Scope:** Items from the harness audit that remain unresolved or only partially resolved

**Method:** Current source inspection. Runtime verification was unavailable because `cargo`, `rustc`, and a reliable Git baseline were not accessible in the sandbox.

## Summary

| # | Outstanding issue | State |
|---|---|---|
| 1 | Scoped subprocess views still audit the entire source workspace | Partially resolved |
| 2 | ACL audit can still be delayed by an in-flight synchronous filesystem call | Residual risk |
| 3 | Existing-file edits are not applied in place | Not fixed |
| 4 | Repository hygiene and stale/conflicting audit evidence | Not fully resolved |
| 5 | Native runtime verification is missing | Not verified |
| 6 | The final report contains a future-dated follow-up and overlapping reports | Documentation defect |

## 1. Scoped subprocess views still audit the entire source workspace

**Status:** Partially resolved.

Shell and Git commands now copy only the selected subdirectory through `snapshot_scope()` (`src/workspace/view.rs:287-305`). However, `audit_source()` still walks and audits the entire original workspace before creating the sandbox (`src/workspace/view.rs:205-223`).

**Impact:** A large workspace can still fail or time out during setup even when the requested command only needs a small subdirectory. The full audit is intentional for AppContainer isolation, but the performance and availability cost remains.

**Remaining work:**

- Avoid auditing unrelated source trees where it can be done without weakening isolation.
- If the full audit must remain, document the cost and provide a clear setup-stage timeout.
- Add a native benchmark comparing full-source and scoped-subdirectory setup.

## 2. ACL audit can still be delayed by synchronous filesystem work

**Status:** Residual risk.

The queue deadlock was fixed: `flush()` now uses `try_send`, rechecks failure, cancellation, and deadline, and handles disconnection (`src/workspace/view/audit.rs:136-160`).

However, an `audit_leaf()` call already in progress can still block worker shutdown indefinitely if the underlying filesystem operation hangs.

**Impact:** The known full-queue deadlock is gone, but a pathological filesystem or ACL operation can still delay cancellation and cleanup.

**Remaining work:**

- Move blocking ACL/file operations to a bounded worker with cancellation.
- Add a fault-injection test for a stalled filesystem call.
- Document the distinction between queue deadlock and in-flight I/O delay.

## 3. Existing-file edits are not applied in place

**Status:** Not fixed.

`edit_file` returns a proposed patch without applying it. Replacing an existing file through `write_file` also produced an unapplied patch. Creating a new file works.

**Impact:** A request to update an existing document cannot be completed through the exposed editing tools. The updated content must be written to a new file or applied manually.

**Remaining work:**

- Make `edit_file` apply atomically against a valid revision and return an `applied` result.
- Allow revision-checked `write_file` replacement of an existing file.
- Keep `write_file` without a revision restricted to new files.
- Add regression tests for:
  - editing an existing file;
  - stale revision rejection;
  - replacing an existing file with a revision;
  - creating a new file;
  - failed edits leaving the original unchanged.
- If proposal-only behavior is intentional, rename the tool to `propose_edit` and add a separate `apply_patch` tool.

## 4. Repository hygiene and stale audit evidence

**Status:** Not fully resolved.

The root listing no longer shows the older `qa-*` artifacts, but the tree still contains local modifications, historical reports, and a `vendor` directory. A clean Git baseline could not be verified because `git_status` timed out during the workspace audit.

`qa-harness-stress-test-report.md`, `docs/qa-harness-verification.md`, and the newer audit reports contain conflicting or historical claims.

**Impact:** It is difficult to distinguish current source behavior from older test evidence or local work.

**Remaining work:**

- Establish a clean, identified baseline revision.
- Remove or archive stale QA artifacts.
- Reconcile the conflicting reports.
- Re-run native tests from that baseline.

## 5. Native runtime verification is missing

**Status:** Not verified.

The sandbox did not expose `cargo` or `rustc`, and the Git probe timed out. The fixes were checked by source inspection only.

**Impact:** The reported fixes are not runtime-certified in this environment.

**Remaining work:**

- Run the locked native test suite.
- Run the ACL queue fault-injection tests.
- Run scoped shell and Git regressions.
- Record the exact revision and test output.

## 6. Final report has a future-dated follow-up and overlapping reports

**Status:** Documentation defect.

`HARNESS-AUDIT-FINAL.md` contains a “November 29, 2026 follow-up,” while the current date is November 27, 2026. The workspace also contains overlapping reports: `HARNESS-AUDIT.md`, `HARNESS-AUDIT-RECHECK.md`, and `HARNESS-AUDIT-FINAL.md`.

**Impact:** Readers cannot tell which report is authoritative or when the follow-up was actually written.

**Remaining work:**

- Correct or remove the future-dated section.
- Consolidate the reports into one authoritative document.
- Archive superseded reports.

## Priority

1. Fix or explicitly document the existing-file editing behavior.
2. Resolve the full-source audit cost for scoped subprocess views.
3. Bound in-flight ACL/file operations.
4. Establish a clean baseline and re-run native tests.
5. Remove stale reports and correct the future-dated follow-up.
