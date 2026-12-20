# Harness end-to-end test problems (2026-12-20)

Problems reproduced while testing the Windows tool harness directly and through the desktop automation host. Each item records observed behavior, likely cause, impact, and reproduction notes.

## Summary

| Severity | Problem |
|---|---|
| Medium | Unicode case-insensitive Windows paths are rejected |
| Medium | `bg_process` reports `exited` while job descendants are still running |
| Medium/low | `wait_for(kind="sleep")` ignores `session_id` |
| Minor | `http_request` discards repeated response headers |
| Minor | `batch_file_ops` reports no-op edits as `applied` |
| Minor | Automation requests silently coerce wrong-typed `after` and `timeout_ms` values |
| Minor | `cargo fmt --check` fails in two modified files |

Two additional risks were identified by inspection but not reproduced: batched edits ignore backup `sync_all` failures, and background log trimming is not UTF-16-aware. They are listed at the end.

## Medium: Unicode case-insensitive Windows paths are rejected

**Observed**

On NTFS, `read_file` with `{"path":"CAFÉ.TXT"}` for an existing file named `café.txt` returned:

```json
{"status":"denied"}
```

Windows filesystems and the tool's own path-containment checks treat non-ASCII case variants as the same path. Only the final canonical-name verification fails.

**Likely cause**

[`check_name`](../crates/workspace/src/paths.rs) compares the expected path with `GetFinalPathNameByHandleW` using `eq_ignore_ascii_case`:

```rust
if !expected.as_os_str().eq_ignore_ascii_case(&actual) {
    return Err(Error::Denied);
}
```

That comparison only folds ASCII letters. Other path checks use `same_name`, which calls `CompareStringOrdinal` with case-insensitive comparison enabled.

**Impact**

Files or directories whose actual spelling differs from the requested path only by non-ASCII letter case cannot be read, listed, edited, or searched through that spelling. This affects international filenames even though Windows otherwise resolves them normally.

**Reproduction**

Create `café.txt` in a workspace, then call `read_file` with `path: "CAFÉ.TXT"`. The correct result is the file contents; the observed result is `denied`.

**Suggested direction**

Compare the full UTF-16 path spelling with Windows ordinal Unicode case-insensitive rules, as the rest of the path layer does. Preserve the full-path equality check so DOS short-name aliases remain rejected.

## Medium: `bg_process` reports `exited` while job descendants are still running

**Observed**

A background command launched a detached child in the same Job Object and exited:

```cmd
start "" /b cmd.exe /d /c "ping -n 5 127.0.0.1 >nul & echo CHILD_STARTED>detached-started.txt & ping -n 5 127.0.0.1 >nul"
exit /b 0
```

After `detached-started.txt` was written by the live child, `bg_process list` reported:

```json
{
  "status": "exited",
  "exit_code": 0,
  "session_id": "proc-1",
  "command": "...",
  "pid": 12204
}
```

The child was still running inside the session's Job Object.

**Likely cause**

[`ProcessSession::refresh_exit`](../crates/workspace/src/processes.rs) inspects only the top-level process handle. Status is set from `exit_code.is_some()` in the session summary, while the Job Object can still contain active descendants. `has_running()` and the active-session limit in `ProcessRegistry::start()` also count only running top-level processes.

**Impact**

- `wait_for(..., session_id)` can fail early because the top-level process exited while a descendant is still starting a server or doing work.
- `bg_process list` gives a misleading status.
- The desktop busy/tray logic can consider the harness idle while background descendants remain.
- Exited sessions retain their buffers and Job Objects, while new sessions are admitted against an active-only cap, allowing unbounded retention and descendant trees across many short-lived top-level commands.

**Reproduction**

Start the command above with `bg_process(action="start")`, wait for `detached-started.txt`, then call `bg_process(action="list")`. Stop the session afterward to terminate its descendants.

**Suggested direction**

Define session liveness from the Job Object as well as the top-level process. Do not report `exited` or consider the session inactive/has-no-running until the job is empty or the session is explicitly stopped. Consider bounding or evicting retained exited sessions and their buffers.

## Medium/low: `wait_for(kind="sleep")` ignores `session_id`

**Observed**

After starting a background process and waiting until `bg_process list` reported it exited, this request was sent:

```json
{
  "kind": "sleep",
  "duration_ms": 1500,
  "session_id": "proc-1",
  "timeout_ms": 5000,
  "poll_interval_ms": 50
}
```

It slept the full 1509 ms and returned:

```json
{"kind":"sleep","waited":true,"elapsed_ms":1509}
```

The tool description says the optional `session_id` exits early with logs if that background process dies.

**Likely cause**

[`wait::execute`](../crates/workspace/src/wait.rs) handles `WaitTarget::Sleep` and returns before the `session_id` check used by port and HTTP waits.

**Impact**

A dead watched process is not reported, and the caller can block for the full sleep duration (up to 30 seconds) instead of receiving the failure and log tail immediately.

**Reproduction**

Start a short-lived background process, wait until it exits, then call `wait_for` with `kind: "sleep"` and that `session_id`.

**Suggested direction**

Validate `session_id` and check watched-session liveness before and during the sleep, waking early when the session dies. Reuse the same session-exit path as port and HTTP waits.

## Minor: `http_request` discards repeated response headers

**Observed**

A local server returned two headers:

```http
Set-Cookie: a=1
Set-Cookie: b=2
```

`http_request` returned only the last value:

```json
{"headers":{"content-length":"2","set-cookie":"b=2"}}
```

**Likely cause**

[`http::execute`](../crates/workspace/src/http.rs) iterates response headers and inserts each value into a JSON object keyed by header name. Repeated names overwrite earlier values.

**Impact**

Repeated security and protocol headers such as `Set-Cookie`, `WWW-Authenticate`, or `Link` lose values. Callers cannot inspect all response headers.

**Reproduction**

Serve two `Set-Cookie` response headers from a loopback listener and call `http_request` against it.

**Suggested direction**

Represent repeated header values without overwriting them, for example as an array per header name or a `{ "name": "value" }` entry list while retaining a compatibility shape for single-valued headers.

## Minor: `batch_file_ops` reports no-op edits as `applied`

**Observed**

A batch with one edit replacing `"same"` with `"same"` returned:

```json
{
  "status": "applied",
  "result": {
    "results": [
      {
        "path": "note.txt",
        "edit": "unchanged",
        "diff": "",
        "status": "applied",
        "revision": "..."
      }
    ]
  }
}
```

The top-level outcome was `ToolOutcome::Applied`, while a single no-op `edit_file` returns `ToolOutcome::Success` with `edit: "unchanged"`.

**Likely cause**

[`Operation::run_with_baseline`](../crates/workspace/src/operations.rs) marks every successful batch entry as `status: "applied"` and sets `any_applied` for every successful result, ignoring `edit == "unchanged"`.

**Impact**

The model and UI can treat an unchanged file as edited. Batch and single-tool outcome semantics disagree.

**Reproduction**

Call `batch_file_ops` with one edit whose `old_text` and `new_text` are identical.

**Suggested direction**

Use `status: "unchanged"` when the per-file result reports `edit: "unchanged"`, and set `any_applied` only when at least one mutation actually changed a file. Preserve the top-level `Success` versus `Applied` distinction.

## Minor: Automation requests silently coerce wrong-typed values

**Observed**

On the authenticated desktop automation API:

- `replay` with `"after": -1` returned `{"error":"the replay cursor must be nonnegative"}`.
- `replay` with `"after": "not-a-number"` returned `{"result":[]}`, identical to `after: 0`.

The `wait_run` handler uses the same pattern for `timeout_ms`:

```rust
let after = body["after"].as_i64().unwrap_or(0);
let ms = body["timeout_ms"].as_u64().unwrap_or(5000).min(5000);
```

**Impact**

A script with a typo or incorrectly typed cursor silently replays from the beginning instead of failing, which can duplicate or reprocess events. Invalid timeout values similarly fall back silently.

**Suggested direction**

Deserialize these fields strictly as optional integers and reject wrong types. Apply range validation consistently (for example, reject negative `after` before dispatch).

## Minor: Formatting gate fails

`cargo fmt --all -- --check` reports diffs in two modified files:

- `apps/desktop/src/components/scroll.rs` around line 856
- `crates/providers/src/codec.rs` around lines 297 and 308

The formatted forms should be applied after the in-flight edits settle so the formatting check is green.

## Additional risks identified but not reproduced

- [`apply_batched_writes`](../crates/workspace/src/files.rs) spawns backup `sync_all` calls but ignores join and sync errors before committing target writes. A flush failure could allow edits to commit without a confirmed durable recovery record. The agent parallel-edit path in `registry.rs` handles sync failures; the `batch_file_ops` path does not.
- [`StreamBuffer::push`](../crates/workspace/src/processes.rs) trims at the first byte `0x0a` after the 4 MiB cap. For UTF-16LE background output, that byte can be the low byte of a newline or part of another code unit, so trimming could split a code unit and corrupt decoded logs. This requires more than 4 MiB of background output.

## Test context and verification

- Environment: Windows 11 x64, Rust 1.100 GNU toolchain (`RUSTFLAGS=-C link-self-contained=yes`), Python 3.13.5.
- The workspace requires the GNU toolchain; the default MSVC toolchain has no `link.exe`. A parallel GNU build hit Windows error 1816 (`Not enough quota`); `-j 1` succeeded.
- Verification results on the tested snapshot:
  - Rust workspace: **385 passed, 0 failed, 4 ignored**.
  - Desktop suite: **88 passed, 0 failed, 1 ignored**. The previously failing motion-layout test passed.
  - Python benchmark-harness tests: **19 passed**.
  - Dependency-boundary script: passed.
  - Desktop automation workloads: **8/8 passed** (`parallel`, `fix`, `refactor`, `git`, `history`, `cancel`, `explore`, `search`).
  - Named-pipe checks: wrong HMAC and oversized frames closed silently; blocked shutdown, deletion, backup, credential, and shell-configuration requests returned errors.
  - `list_files` with an exclusively locked directory member: passed.
  - Missing `http_request.body_file`: returned structured `not_found`.
  - Strict Clippy was not run because the clean desktop compile took 16m43s.
- No protected `.env` file outside disposable test fixtures was directly accessed.
- The working tree was dirty and changed concurrently during testing; results reflect the compiled snapshot. Temporary probe tests, scripts, benchmark output, and the frozen executable copy were removed after testing. No source files were edited by the test run.
