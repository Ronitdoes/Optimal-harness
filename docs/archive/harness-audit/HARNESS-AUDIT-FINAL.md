# Harness Deep Audit Report

Historical snapshot. The [November 29, 2026 follow-up](#november-29-2026-follow-up) records the earlier recheck and implementation. See the [current harness audit assessment](../../harness-audit-recheck-2026-11-29.md) and [native verification record](../../qa-harness-verification.md) for later work.

**Date:** 2026-11-27

**Scope:** Current working tree of the `optimal` harness

**Method:** Source inspection and limited tool probing. Runtime test execution was blocked because `cargo`, `rustc`, `git`, and `rg` were unavailable on the sandbox `PATH`. A `git_status` probe also timed out while auditing workspace permissions.

## Executive Summary

The harness has strong workspace confinement, staged file publication, durable journaling, and bounded subprocess design. The current source does not reproduce several older reported defects, including the byte-offset off-by-one, missing-parent-directory failure, missing-file error collapse, and shell loop/redirection breakage.

Most issues from the original audit have been addressed. The remaining blockers are the parallel ACL audit deadlock and the full-workspace audit still performed for scoped subprocess views. Repository hygiene and native runtime verification also remain unresolved.

A separate tooling limitation was observed while updating this report: existing-file edits are returned as unapplied patches, so a new file had to be created to preserve the updated content.

## Recheck Status

| # | Issue | Status |
|---|---|---|
| 1 | Manual approval bypass in non-durable sessions | **Fixed** |
| 2 | Global service run lock | **Fixed** |
| 3 | Fully serialized workspace tools | **Fixed** |
| 4 | Whole-workspace copy and audit | **Partially fixed** |
| 5 | ACL audit deadlock after worker failure | **Still present** |
| 6 | No continuation for truncated shell output | **Fixed** |
| 7 | Rust toolchain channel risk | **Fixed** |
| 8 | Dirty tree and stale audit evidence | **Still present** |
| 9 | Existing-file edits are not applied | **Tooling limitation** |

## Findings

### 1. Fixed: Manual approval in non-durable sessions

`ToolPolicy::approve_ephemeral()` now defaults to `Decision::Deny` (`src/tools.rs:207-210`). The no-approval-ID path in `Agent::authorize()` calls it whenever `bound.manual` is true (`src/agent.rs:847-859`). The CLI supplies an interactive terminal approval flow and denies non-interactive use without `--db` (`src/harness.rs:406-456`).

**Result:** Non-durable workspace mutations no longer bypass manual approval silently.

### 2. Fixed: Global service run lock

`Live` now tracks runs by `SessionKey` in a branch map (`src/service.rs:46-56`). `Service::start()` checks only whether the requested branch already has controls (`src/service.rs:267-285`). Overlapping branches share the process execution lease through `share_execution()` (`src/session/sqlite.rs:166-179`).

**Result:** Independent branches can run concurrently. The same branch still cannot start a second concurrent run.

### 3. Fixed: Serialized workspace tool calls

`WorkspaceRun` now uses a semaphore with four permits (`src/workspace.rs:308`, `src/workspace.rs:247`). Read-only tools take one permit, while mutating tools take all four (`src/workspace.rs:355-379`). `Agent::execute_batch()` groups up to four eligible non-manual read-only calls and joins them (`src/agent.rs:931-989`).

**Result:** Independent read-only calls can execute in parallel without weakening the exclusive mutation path.

### 4. Partially fixed: Whole-workspace copy and audit

Shell and Git now resolve a scoped subdirectory with `snapshot_scope()` and copy only that scope (`src/workspace/view.rs:255-275`, `440-443`, `478-497`). However, `audited_sandbox()` still audits the entire source tree before creating the sandbox (`src/workspace/view.rs:205-223`, `src/workspace/view/audit.rs:27-75`).

**Result:** Copy cost is reduced for scoped commands, but large workspaces can still fail or time out during the full ACL audit before the command runs.

### 5. Still present: ACL audit can deadlock on worker failure

Workers exit when `failed` is set, but the traversal thread can block in `SyncSender::send()` when the queue is full (`src/workspace/view/audit.rs:43-60`, `131-139`). The blocking send has no deadline or cancellation check. If all workers fail while batches remain queued, the sender can wait forever.

**Result:** A permissions failure in a large tree can hang sandbox setup indefinitely instead of returning a permission or scope error. This remains the highest-priority correctness blocker.

### 6. Fixed: Truncated shell output continuation

Captured command output is retained in run-scoped history and exposed through `read_command_output` (`src/workspace/output.rs:50-110`, `src/workspace.rs:596-600`, `671-675`). Results include `command_output_ref`, `stdout_next_offset`, and `stderr_next_offset`. The regression test reconstructs both streams and verifies expiry after `finish_run()` (`src/workspace/tests.rs:1525-1601`).

**Result:** Callers can page captured output by UTF-8 byte offset. Capture remains bounded to 256 KiB and only the four newest captures remain pageable.

### 7. Fixed: Rust toolchain channel

`rust-toolchain.toml` now uses `channel = "1.100.0"` (`rust-toolchain.toml:2`), removing the target-qualified channel name that older audit evidence reported as a `rustup` compatibility risk.

### 8. Still present: Repository hygiene and stale evidence

The tree still contains many modified source files and untracked QA artifacts, so there is no clean baseline for comparison. `qa-harness-stress-test-report.md` describes older failures that are not present in the current source, while `docs/qa-harness-verification.md` claims a fully passing native run that cannot be reproduced here.

### 9. Tooling limitation: Existing-file edits are not applied

`edit_file` returns a proposed patch without applying it. Replacing an existing file through `write_file` also produced an unapplied patch, while creating a new file succeeded. This is consistent with the exposed tool contract, but it prevents an existing report from being updated in place.

**Result:** The updated report had to be written to a new file. This is a workflow limitation rather than a harness source defect.

## How to Fix the Editing Limitation

### Immediate workaround

- Keep the updated report in a new file and rename it over the original.
- Or manually apply the patch returned by `edit_file`.

### Proper tool fix

1. Make `edit_file` apply the patch atomically against the supplied revision and return an `applied` result.
2. Make `write_file` with a valid `revision` replace the existing file atomically.
3. Keep `write_file` without a revision restricted to new files.
4. Add regression tests for:
   - editing an existing file;
   - stale revision rejection;
   - replacing an existing file with a revision;
   - creating a new file;
   - failed edits leaving the original unchanged.

If proposal-only behavior is intentional, rename the tool to `propose_edit` and add a separate `apply_patch` tool.

## Checked and Not Confirmed as Current Defects

The current source does not show the old report's byte-offset off-by-one, missing-parent-directory failure, missing-file error collapse, or shell loop/redirection breakage. In particular:

- `read_file` uses `line.get(byte_offset..)` correctly and emits `next_byte_offset`.
- `create_target()` creates missing parents and cleans up abandoned empty directories.
- Missing files map to `not_found`.
- Shell commands use native `cmd.exe /D /S /C` with explicit grouping guidance.

## Recommended Priority

1. Fix the ACL audit queue so worker failure or deadline expiry always wakes the traversal thread.
2. Avoid auditing unrelated directories when a subprocess view is scoped to a subdirectory.
3. Re-run the native test suite from a clean, identified revision.
4. Remove or archive stale QA artifacts and reconcile the conflicting audit documents.
5. Add a regression test that forces all ACL workers to fail with a full queue.
6. Verify that scoped shell and Git views do not scan excluded or unrelated source trees.
7. Recheck output retention and capture limits against expected audit workflows.
8. Fix or explicitly document the existing-file editing behavior.
9. Update this report after the remaining fixes are verified.

## November 29, 2026 follow-up

- After an ordinary ACL error, workers continued receiving and discarding batches until the sender closed. The actual gap was the producer's blocking enqueue, which could wait without rechecking cancellation or the deadline. The producer now retries a full queue with a bounded interval, preserves the first worker error, and handles receiver disconnection. An in-flight synchronous filesystem call can still delay worker shutdown.
- Scoped shell and Git copy the selected directory. The AppContainer still depends on auditing the entire source workspace for isolation, and an audit timeout now identifies that scope. The scoped native regression passed, including rejection of an unsafe ACL outside the copy.
- Existing-file edits remain revision-checked proposals. Unapplied results now include guidance for reviewing, testing and manually applying the diff. The tests cover stale revisions, unchanged proposals, and new-file creation.
- The working tree contains local work and historical reports. The native run used an isolated source archive with the harness changes applied. The dated results, benchmark timings and separate AppContainer loopback outcome are recorded in the [QA verification record](../../qa-harness-verification.md).
