# Harness Deep Audit Report

Historical snapshot. See the [current harness audit assessment](../../harness-audit-recheck-2026-11-29.md) and [native verification record](../../qa-harness-verification.md).

**Date:** 2026-11-27  
**Scope:** Current working tree of the `optimal` harness  
**Method:** Source inspection and limited tool probing. Runtime test execution was blocked because `cargo`, `rustc`, `git`, and `rg` were unavailable on the sandbox `PATH`.

## Executive Summary

The harness has strong workspace confinement, staged file publication, durable journaling, and bounded subprocess design. The current source does not reproduce several older reported defects, including the byte-offset off-by-one, missing-parent-directory failure, missing-file error collapse, and shell loop/redirection breakage.

The most important remaining issues are:

1. Manual approval is bypassed in non-durable sessions.
2. The service permits only one active run globally.
3. Workspace tool calls are fully serialized.
4. Subprocess tools copy and audit the entire workspace.
5. The parallel ACL audit can deadlock after worker failure.
6. Truncated shell output has no continuation path.
7. The pinned Rust toolchain channel may be rejected by default `rustup`.
8. The tree lacks a clean baseline and contains stale audit evidence.

## Findings

### 1. High: Manual approval is bypassed in non-durable sessions

`MemorySessionStore::propose()` returns calls with `approval_id: None` (`src/session.rs:120-136`). In `Agent::authorize()`, the no-approval-ID branch only calls `policy.authorize()` and never checks `bound.manual` (`src/agent.rs:846-853`). `WorkspaceRun::requires_approval()` still returns true for writes and shell commands (`src/workspace.rs:318-321`).

**Effect:** `workspace-chat` without `--db`, using `MemorySessionStore` and `--allow-write` or `--allow-shell`, can execute mutations without the approval prompt enforced in durable sessions. This may be intentional for the non-durable CLI, but it is not documented as an approval bypass and is a security-relevant inconsistency.

### 2. High: The service allows only one active run globally

`Service::start()` rejects any new run when `live.controls.is_some()` (`src/service.rs:239-245`). `Live` holds a single key, preview, activity, and controls (`src/service.rs:43-49`).

**Effect:** Two desktop sessions cannot run concurrently, even for independent workspaces or read-only work. This is a functional bottleneck rather than a data-corruption bug.

### 3. Medium: Workspace tool calls are fully serialized

Every `WorkspaceRun::execute()` acquires one `worker` mutex (`src/workspace.rs:349-383`), and `Agent::execute_batch()` dispatches calls sequentially (`src/agent.rs:925-1000`).

**Effect:** Independent `read_file`, `list_files`, `search`, and Git calls in one batch do not run in parallel. A slow command blocks all later calls in that run.

### 4. Medium: Subprocess tools copy and audit the whole workspace

`audited_sandbox()` audits the entire source tree, then `snapshot()` copies the whole included tree for shell, Git, and whole-workspace ripgrep (`src/workspace/view.rs:205-252`, `391-440`). The 45-second setup deadline and 8,192-entry/128 MiB copy limits mean large workspaces can fail before the requested command runs.

Scoped filename and directory search uses the internal walker, but shell and Git still pay the full-root cost.

### 5. Medium: The parallel ACL audit can deadlock on worker failure

Workers exit on `failed`, but the traversal thread can block in `SyncSender::send()` when the queue is full (`src/workspace/view/audit.rs:43-60`, `131-139`). If all workers fail while queued batches remain, the sender has no receiver and no deadline check while blocked.

**Effect:** A permissions failure in a large tree can hang sandbox setup indefinitely instead of returning `permission_denied` or `ScopeUnavailable`.

### 6. Medium: Truncated shell output has no continuation path

`capture()` returns as soon as stdout plus stderr reaches the limit, with `code: None` and `truncated: true` (`src/workspace/runner.rs:456-463`). The shell result exposes no `next_offset` or output reference (`src/workspace/view.rs:441-448`).

**Effect:** Callers can tell output was cut off but cannot retrieve the remainder through the shell tool. They must rerun a narrower command. This is bounded-output behavior, but it is a usability and audit-coverage problem.

### 7. Build/Toolchain Risk

`rust-toolchain.toml` still uses `channel = "1.100.0-x86_64-pc-windows-gnu"` (`rust-toolchain.toml:2`). The repository's older audit records that default `rustup` rejects a target-qualified channel name and requires an override. This could not be verified in the current sandbox.

### 8. Repository Hygiene and Stale Audit Evidence

The tree has many modified source files and untracked QA artifacts, so there is no clean baseline for comparison. `qa-harness-stress-test-report.md` describes older failures that are not present in the current source, while `docs/qa-harness-verification.md` claims a fully passing native run that cannot be reproduced here.

## Checked and Not Confirmed as Current Defects

The current source does not show the old report's byte-offset off-by-one, missing-parent-directory failure, missing-file error collapse, or shell loop/redirection breakage. In particular:

- `read_file` uses `line.get(byte_offset..)` correctly and emits `next_byte_offset`.
- `create_target()` creates missing parents and cleans up abandoned empty directories.
- Missing files map to `not_found`.
- Shell commands use native `cmd.exe /D /S /C` with explicit grouping guidance.

## Recommended Priority

1. Fix or explicitly document the non-durable approval behavior.
2. Remove the global service run lock or scope it to the relevant workspace.
3. Add a cancellation/deadline guard around the ACL audit queue.
4. Parallelize independent read-only workspace calls.
5. Reduce full-workspace copy/audit costs for shell and Git.
6. Add a continuation mechanism for truncated shell output.
7. Verify and, if needed, correct the Rust toolchain channel.
8. Re-run the native test suite from a clean, identified revision.
