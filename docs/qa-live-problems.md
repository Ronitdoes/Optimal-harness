# Live harness problems observed in an end-to-end run

A live session of the Optimal harness (version 0.1.11, Windows 11 x64, `main` at `bf6ac8d`,
2026-12-21) exercised every tool end to end against this checkout. This file records the
problems found. The checkout was being edited concurrently by another Optimal session, so
the running harness binary predated some uncommitted changes (for example the running build
still said "Another run holds the workspace mutation lock." while the working tree renames
that message and adds `contention.rs`/`file_lease`). Re-check item 9 after those changes land.

## Summary

| # | Severity | Problem |
| --- | --- | --- |
| 1 | Medium | `inspect_catalog` has no output bound and floods the model context |
| 2 | Medium | Scoped `git_status`/`git_diff` report gitignored files as untracked |
| 3 | Medium-Low | `delete_directory` on a file returns a bare `denied` with no message or code |
| 4 | Low-Medium | Many invalid inputs return generic errors, and some failures omit `code` |
| 5 | Low | File tools write and delete outside the project without a prompt; README mentions reads only |
| 6 | Low | `manage_tasks` `reorder` requires every unique task id but the description does not say so |
| 7 | Low | Tool descriptions omit parameter ranges; rejections are the generic invalid-argument message |
| 8 | Low | `shell: "argv"` with `program: "cmd"` misparses a `/c` command |
| 9 | Info | The workspace mutation lock is run-lifetime and has no wait/queue affordance |
| 10 | Info | `optimal-runtime` has an unused dependency warning under the tested feature set |

## Details

### 1. `inspect_catalog` floods the context

`inspect_catalog` with no arguments returned the entire bundled catalog (hundreds of
providers). `inspect_catalog({"query": "openai"})` returned every provider that matched,
each with its **full** `models` array, not just matching models. Both responses were tens of
thousands of tokens with no truncation, paging or limit field. A single call can exhaust a
model's context window.

Expected: a bounded or summarized response, or a required `provider`/`query` plus a result
limit. Observed: unbounded provider and model lists.

### 2. Scoped git views ignore `.gitignore` ancestry

With `.gitignore` containing `/target/`:

- `git_status({"path": "target/qa-live"})` and `git_diff({"path": "target/qa-live"})`
  reported the files there as untracked (`?? target/qa-live/lines.txt`, ...).
- `git status --porcelain -- target/qa-live` returns nothing, and root-level `git_status`
  omits them correctly.

Likely cause: `collect_untracked` in `crates/workspace/src/view/git_native.rs` starts at the
scoped directory and only tests its children. A directory-only anchored rule such as
`/target/` never fires on the ancestor.

### 3. `delete_directory` on a file returns a bare `denied`

`delete_directory({"path": "target/qa-live/lines.txt"})` returned `{"status": "denied"}` with
no `message` and no `code`. Other failures include both, for example
`directory_not_empty` with "The directory is not empty. Delete its contents before removing it."

The backend maps `Error::NotADirectory` to `Error::Denied` in `crates/workspace/src/operations.rs`,
discarding "The workspace path must be a directory.", and failures without a code lose their
message in the displayed result.

### 4. Generic or missing error details

Several rejections returned only "The workspace operation received an invalid argument."
(`code: "invalid_argument"`) without naming the field or the bound, for example:

- `read_file` `max_lines: 0`
- `http_request` `max_bytes: 30` (the minimum is 64)
- `wait_for` `timeout_ms: 50` (the range is 100..120000)
- `http_request` with both `body` and `body_file`
- `write_file` with `propose: true` and no revision
- `edit_file` with an empty `old_text`
- `batch_file_ops` with `operations: []`

Some failures also omit `code` entirely, for example
`fetch_provider_models({"base_url": "http://example.com/v1"})` returned only
`{"status": "failed", "message": "provider endpoints require HTTPS or a loopback address"}`.

### 5. File writes and deletes outside the project need no prompt

In this session `write_file` to `C:\Users\ASUS\AppData\Local\Temp\qa-opt-write.txt`,
`read_file` of that file, `delete_file` of it, and `read_file` through `..` and an absolute
parent path all succeeded without a folder prompt. `docs/phase-5.md` discloses that file
tools can access sensitive files anywhere on fixed local NTFS drives, but the
[README](../README.md) trade-off only says file tools can **read** outside the selected
folder. The README should state that writes and deletes are included.

### 6. `manage_tasks` reorder strictness is undocumented

`manage_tasks({"action": "reorder", "task_ids": ["task-b", "task-a"]})` failed with
"task_ids must contain every unique task in the target list". Reordering works only when
every current task id is supplied. The tool description says only "'reorder' with
'task_ids' to reorder tasks".

### 7. Parameter ranges are missing from tool descriptions

`http_request.max_bytes` (64 or more) and the `wait_for` ranges above are not stated in
their tool descriptions, so a model learns a bound only by failing with the generic
invalid-argument message.

### 8. `argv` shell with `cmd` misparses `/c`

`execute_command({"shell": "argv", "program": "cmd", "args": ["/c", "echo", "argv-ok"]})`
failed with `'"echo"' is not recognized...`. Each argument is quoted individually and
`cmd.exe` does not behave like `cmd /c "echo argv-ok"`. `argv` with `where` and `powershell`
works. Use the default `cmd` shell for command strings, and reserve `argv` for direct
programs. The description recommends `argv` for other interpreters; it should note this
`cmd` case.

### 9. The mutation lock blocks other sessions for a whole run

During this session every mutating tool call failed with `code: "busy"` while another
Optimal session's run was active, including two `execute_command` calls issued in parallel
at the start and a retry after a background job. Read-only tools kept working. The lease is
acquired on the first mutation and held until the run finishes, with no wait or queue
option in the tool surface. The uncommitted changes in the working tree (per-file lease and
`contention.rs`) appear to address this; re-check on the next build.

### 10. Unused dependency warning

`cargo clippy --locked --offline -p optimal-core -p optimal-providers -p optimal-workspace
-p optimal-runtime -p optimal-integration --all-targets -- -D warnings` exited 0 but cargo
reported `warning: unused dependency 'optimal-workspace'` for `optimal-runtime`.

## Checks that passed

| Check | Result |
| --- | --- |
| `cargo fmt --all --check` | pass |
| `pwsh -NoProfile -File scripts/check-boundaries.ps1` | pass |
| `cargo test --locked -p optimal-core -p optimal-providers` | 51 and 57 passed |
| `cargo test --locked -p optimal-workspace --all-targets -- --test-threads=1` | 91 passed, 2 ignored |
| `cargo test --locked -p optimal-runtime --all-targets -- --test-threads=1` | 19 passed |
| `cargo test --locked -p optimal-runtime --features desktop --all-targets -- --test-threads=1` | 81 passed, 1 ignored |
| `cargo test --locked -p optimal-integration -- --test-threads=1` | 48 and 3 passed |
| `python -B -m unittest discover -s packaging` | 11 passed |
| `python -B -m unittest discover -s scripts/perf` | 20 passed |
| `optimal-desktop.exe --parity-smoke` (existing debug build) | `offline_checks: passed` |

Tools exercised: `list_files`, `read_file`, `search`, `write_file`, `propose_edit`,
`edit_file`, `delete_file`, `delete_directory`, `batch_file_ops`, `execute_command` (cmd,
powershell, pwsh, argv), `read_command_output`, `git_status`, `git_diff`, `bg_process`,
`wait_for`, `http_request`, `manage_tasks`, `inspect_catalog`, `fetch_provider_models`,
`ask_user`.

Not exercised: the `optimal-desktop` test suite (full GPUI rebuild) and the mutating
`update_catalog` path (requires explicit approval). No `.env` file was read or written.
