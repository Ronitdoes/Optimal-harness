# Harness end-to-end test problems (2026-12-19)

## Resolution

All five issues below have fixes in `optimal-workspace`. The original observations and reproductions follow for reference.

- Commands retain up to 1 MiB and continue draining both streams until exit, cancellation, or timeout.
- Creates and restores reopen the published file through the held parent handle, verify its identity and contents, and return its revision. Reopening newly created directories could conflict with Windows delete access held for rollback.
- Long lines use the largest UTF-8 prefix that fits after JSON escaping and entry overhead.
- Duplicate restores report `destination_exists`.
- HTTP body files are read during execution after path authorization. Missing files report `not_found` with a message identifying `body_file`.

## Original report

Problems reproduced while testing the Optimal tool harness directly and through its desktop automation host. Each item includes observed behavior, likely cause, impact, and reproduction notes.

## High: commands are terminated at the 1 MiB output cap but reported as success

**Observed**

A command that wrote 1.1 MiB to stdout and then attempted to create a marker file returned:

- `status: "success"`
- `exit_code: null`
- `capture_truncated: true`
- no `interruption_reason` or self-termination note

The marker file was not created, proving the process was terminated before its remaining work ran.

**Likely cause**

`crates/workspace/src/runner.rs` returns early from `capture()` when the 1 MiB capture limit is reached and another byte is available (`capture()` overflow branch, around lines 1042–1046). The job is then closed by `run_until()` around line 698, killing the process without setting a stop reason.

**Impact**

Commands whose output exceeds 1 MiB can silently lose side effects after the limit while being reported as successful with no exit code. This can leave files or operations in an unexpected state.

**Reproduction**

Run an argv command equivalent to:

```python
import sys
from pathlib import Path
sys.stdout.write("C" * 1100000)
sys.stdout.flush()
Path("after-big.txt").write_text("side-effect-ran", encoding="utf8")
print("SIDE_EFFECT_DONE", flush=True)
```

The command returns `exit_code: null` and `capture_truncated: true`, and `after-big.txt` is absent.

**Suggested direction**

Distinguish capture truncation from command termination. Either keep draining output without retaining it so the command can finish, or return an explicit failure/interrupted outcome with a clear reason and non-success status when the process is stopped.

## Medium: concurrent new-file `write_file` calls can omit `revision`

**Observed**

When multiple `write_file` calls created new files in a fresh directory concurrently, some applied results omitted the `revision` field:

- 1 of 4 concurrent creates (`gone.txt`) omitted `revision`.
- 2 of 10 concurrent creates (`b.txt`, `g.txt`) omitted `revision`.

The files existed and were readable afterward with valid revisions, and the result otherwise reported `edit: "applied"`.

**Likely cause**

`crates/workspace/src/files.rs` in `create()` only adds the revision when `file_revision(root, path)` succeeds:

```rust
if let Some(revision) = file_revision(root, path) {
    result["revision"] = json!(revision);
}
```

The post-publish read failure is silently ignored instead of retried or surfaced.

**Impact**

Callers cannot immediately use the returned revision for a revision-checked edit or delete, unlike normal successful creates. Tool behavior is nondeterministic under parallel file creation.

**Suggested direction**

Retry the post-create read briefly, compute the revision directly from the published handle/identity, or return an explicit failure rather than an applied result missing a revision.

## Medium/low: long-line `read_file` pages use only half the serialized byte budget

**Observed**

Reading a single-line file containing 70,001 `Z` bytes returned only 32,768 bytes with `next_byte_offset: 32768`, even though the documented serialized page budget is 65,536 bytes. A second continuation read is required.

**Likely cause**

`crates/workspace/src/files.rs` in `read_file` starts with up to `READ_LINES_JSON_BYTES` and halves the candidate length while the serialized entry exceeds the budget:

```rust
while entry(&remaining[..end]).to_string().len() + 1 > READ_LINES_JSON_BYTES {
    end = remaining.floor_char_boundary(end / 2);
}
```

Halving overshoots and drops a page from near 64 KiB to 32 KiB whenever a line is slightly over budget.

**Impact**

Long lines and large single-line documents require roughly twice as many read calls and produce unnecessary round trips.

**Suggested direction**

Trim the candidate slice by the measured excess (or binary-search the largest fitting boundary) rather than repeatedly halving it.

## Minor: duplicate `restore_deleted` reports generic `conflict`

**Observed**

Calling `write_file` with `restore_deleted: true` a second time while the restored name already exists returns:

- `code: "conflict"`
- message: `The workspace changed while the operation was in progress.`

The analogous create collision returns the more specific `destination_exists` message telling callers to read before overwriting.

**Suggested direction**

Map destination collisions in `DeletedFile::restore()` to `destination_exists` with the same actionable wording.

## Minor: `http_request` with missing `body_file` returns bare `denied`

**Observed**

`http_request` with `body_file` pointing to a nonexistent workspace file returns only:

```json
{"status":"denied"}
```

There is no message or machine-readable failure code, unlike other missing-path failures (`not_found`) and HTTP failures (`http_failed`).

**Suggested direction**

Return a `failed` outcome with `not_found` or `invalid_argument` and a message explaining the missing body file.

## Test context

- Environment: Windows 11 x64, Rust toolchain 1.100.0, Python 3.13.5.
- Verified on the working tree containing the in-flight runtime and workspace changes.
- Normal-path verification passed: the Rust workspace suite (369 passed, 4 ignored), formatting, dependency boundaries, 18 Python perf tests, all eight desktop automation workloads, and direct tool exercises across files, search, Git, shells, background processes, HTTP, and task management.
- Protected `.env` access was intentionally not tested, and `ask_user` was not invoked because no material question required user input.
