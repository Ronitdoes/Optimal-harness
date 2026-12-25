# Phase 2 · Workspace tools

[Engineering guides](phases.md) · [Architecture](architecture.md)

## Run a workspace session

Choose a project and a tool-capable model in the desktop. Review [session permissions](../README.md#session-permissions) before starting. Plan mode restricts dispatch to inspection even with broader session grants. Review pending edits and commands in the desktop or through an authorized [automation client](automation.md#local-scripts).

### Project instructions

Optimal looks for `AGENTS.md` at the selected root before each model turn, including in
Plan mode. It checks ancestor directories of workspace-relative paths in the current
task's prompts and tool calls. Mention `src/ui/button.rs` or `src/ui/` to load the root,
`src/AGENTS.md` and `src/ui/AGENTS.md` before the first answer. A path first discovered
through a tool call contributes guidance on the next model turn. Edits and removals
also take effect on the next turn. No restart is needed.

The harness orders parent files first and asks the model to prefer narrower guidance
within its directory. It treats the contents as untrusted repository data. The files
do not authorize tools, change grants or amend the user's task. Only use projects
whose guidance you are willing to send to the selected provider.

Discovery examines the initial task message and up to 128 recent task messages. It checks
at most 24 candidate locations including the root, without walking the project tree.
It skips external paths, links, invalid UTF-8, binary text containing NUL and files over
64 KiB. Use plain relative paths or explicit tool paths to identify subdirectories.
The combined budget including guidance framing is 4,096 estimated tokens or one eighth
of the available input limit, whichever is smaller. Long sources are clipped at a UTF-8
boundary. A source that cannot fit its label and any text is omitted.

The harness rebuilds this part of the prompt outside the compacted conversation.
Context reports the last request's sources and estimated costs under **Setup & rules**.
Expanding **Project instructions** shows relative paths and truncation labels. Select
a path to inspect the guidance sent with that request. The local session journal
keeps instruction previews separately from chat messages.

### Concurrent sessions

Two runs can edit different files in the same project. A contested reservation waits up to
two seconds before returning a busy result. Cancellation interrupts the wait. Waiting retries
only the reservation. It never repeats a command or a write. A file can change while a run
waits, so a stale revision still requires a fresh read.

On Windows, runs reserve their file targets through run cleanup. A batch reserves its
targets together. An unrestricted command, a background process start, write or stop, or an empty-directory
deletion needs exclusive project access. A run that has edited files can take exclusive
access once the other writers finish. If two runs each hold a file and both need exclusive
access, the bounded wait lets them report contention instead of deadlocking.

On Unix, file publications share a project lock and use file locks, revision checks and
exclusive staging paths. Unrestricted commands, directory deletion and undo retain exclusive
project locking.

### Concurrent shell diagnostics

Independent runs can execute recognized foreground diagnostics together and alongside file
edits. These commands still require the session's shell grant and the usual approval. They
can observe files changing while they run. A command with unknown effects needs exclusive
access. Each command retains its own timeout, cancellation and output.

On Windows use `shell=powershell` directly for checks such as
`[Environment]::OSVersion.VersionString; Get-PSDrive C | Select-Object Used,Free | Format-List`.
Every statement must qualify. Simple cmd built-ins such as `ver`, `cd`, `dir /b` and
`type README.md` also qualify. Run external tools such as `winget` and `vswhere` separately.
Wrapping PowerShell in cmd, redirecting output or adding an unrecognized statement makes
the entire command exclusive.

On Unix use `pwd` or a supported absolute system path such as `/bin/ls -la` or
`/usr/bin/uname -a`. Executables found through PATH can be project-specific, so they
retain exclusive access. Prefer the file, search and Git inspection tools for concurrent
reads when shell access is unnecessary.

The [workspace crate](../crates/workspace/src/) owns tool validation, file access, command supervision and recovery. Windows uses pinned NTFS handles and Job Objects. The [Unix backend](../crates/workspace/src/unix/) resolves paths relative to directory handles, stages replacements under a project lock and checks identity and content during undo. Use APFS on macOS and ext4 on Ubuntu. Shell commands run as the signed-in user and can change files outside the project.

Tool schemas use strict field validation and enums for fixed choices (`search.mode`, `read_command_output.stream`, `bg_process.stream`). `http_request.headers` accepts a JSON object or JSON object string. Conditional failures identify the missing requirement, including `write_file` content, `wait_for` kind fields, `bg_process` action fields and indexed `batch_file_ops` items.

Mutating calls to the same path in one model batch are rejected before approval or execution. `batch_file_ops` rejects duplicate paths inside its operations list with the 1-based item index. Issue one mutation, then re-read the file before the next. Duplicate identical harness calls inside one batch are rejected. A second consecutive identical harness-tool batch (`manage_tasks`, `submit_plan`, `ask_user` or `finish_discussion`, for example) is rejected with guidance; a third stops the run with `tool_call_loop`. Read, search, Git and polling calls keep their existing retry and reuse behavior. The stale-revision error asks for a fresh read and says not to batch multiple edits to one path. Repeated `old_text` reports the occurrence count so the caller can add surrounding context.

Workspace file tools and shell commands clear the project-instruction cache immediately. External `AGENTS.md` edits refresh through the workspace watcher, so the next model turn after a change sees the updated guidance without a restart. PowerShell and `pwsh` commands preserve the last native exit code even when native stderr is redirected or piped. When `pwsh` comes from a WindowsApps package, the runner resolves the package executable and stages a `cmd` wrapper so the process can still join its cleanup job; `cmd /c` runs the same encoded PowerShell command and reports its exit code. Runner startup failures include the `CreateProcessW` OS error detail.

## Windows search and file operations

Both `search` modes take a regular expression (case-sensitive by default; use `(?i)` or `case_sensitive: false` for case-insensitive matching). Invalid regular expressions are rejected as `invalid_argument` before any path-exclusion check. In filename mode, the regex matches returned file paths. For example, `\.md$` matches Markdown filenames. All searches run through the built-in in-process walker, which applies local `.gitignore` and `.ignore` patterns, skips `target`, `node_modules`, `.next`, `.venv`, `__pycache__`, nested Git checkouts, and lockfiles by default, returns `truncation_reason: "path_excluded"` with `coverage_complete: false` for excluded or gitignored directory roots, and supports `max_matches` (default 100, max 1000), `include_excluded`, and `include_lockfiles`. Leading UTF-8 BOMs are stripped consistently with `read_file`. Results return string `matches`; set `include_hits: true` to also include structured `hits` (`{path, line?, text?}`). Git inspection uses the native Git for Windows executable resolved by the workspace or the absolute path in `OPTIMAL_GIT`. Set `OPTIMAL_TOOL_FILES` to a Windows PATH-style list of absolute paths to add extra directories onto `PATH` for configured tools.

## Files, commands and Git

- The file tools accept workspace-relative paths, parent-relative paths such as `../shared/config.json` and absolute paths such as `D:\projects\other\file.txt` on fixed local NTFS drives and use pinned directory handles. They reject reparse points, multiply linked files, alternate data streams and short-name aliases. `list_files` reports skipped reparse entries and multiply linked files as `skipped_reparse_entries` and `skipped_hard_links`, setting `truncated` and `truncation_reason` when entries were omitted.
- During directory traversal, filename search checks the file name before opening a file. An unreadable file with an unrelated name no longer blocks the search. Matching files and explicitly requested files still require full validation.
- `write_file` without a revision creates missing parent directories and publishes a staged UTF-8 file with an atomic NTFS hard link. It pins the directory chain and addresses the stage and destination relative to the final directory handle. A competing creator keeps its bytes and the tool reports a conflict. On failure or cancellation it attempts to remove the empty directories it created by handle.
- `edit_file` applies a targeted edit. `write_file` with a revision rewrites the existing file. Both keep the file's path and NTFS identity and return `edit: "applied"`, the diff, and the resulting byte count. A no-op returns `edit: "unchanged"`. The revision covers identity, last-write time and bytes. Use `read_file` to get a fresh revision before another edit.
- Use `propose_edit` for a targeted proposal or `write_file` with a revision and `propose: true` for a full-file proposal. Proposals return `edit: "unapplied"`, a unified diff, and `apply_guidance`. Both proposals and direct edits preserve the UTF-8 BOM and uniform LF or CRLF endings. Mixed line endings use the supplied text in the changed region. The `preview` argument is available on `delete_file`.
- Review the returned diff before applying changes. Run tests on the live files after applying the edit. In Plan mode, the project workspace stays strictly read-only even in Full control (`write_file`, `edit_file`, `delete_file`, `execute_command`, `bg_process`, `wait_for`, and `http_request` are disabled). To create disposable files or run exploratory tests during planning, use `plan_scratch_write`, `plan_scratch_read`, `plan_scratch_list`, and `plan_scratch_run`, which target an isolated per-session directory under `<profile_dir>/plan-scratch/<slug>-<hash8>/` (cleaned up when the session is deleted). Scratch paths must be relative and reject traversal, drive prefixes, alternate data streams, links, and protected `.env` files. All four `plan_scratch_*` tools (including `plan_scratch_run`) are auto-allowed across all permission modes in Plan mode; note that `plan_scratch_run` shell commands run as the OS user and can reach files outside the scratch folder.
- `delete_file` requires the revision from `read_file` or `list_files(include_revisions: true)` for one UTF-8 or binary file and follows the workspace write approval rules. Deletion runs directly in one call; `preview: true` is optional to inspect the path, revision, byte count and SHA-256 without deleting. An applied deletion returns these fields, `pending_handles`, and either the exact UTF-8 `content` or `binary: true` (omitting `content` for non-UTF-8/NUL files). A compatible reader can keep the name pending until it closes. Read-only targets are rejected.
- To restore the latest file deletion in the same run, call `write_file` with the same path and `restore_deleted: true` once the name is absent. Calling `restore_deleted: true` when the target already exists returns `destination_exists`. Restoration preserves the original raw bytes and uses the atomic create-if-absent path. Read the restored file again to get its new revision (or use `list_files(include_revisions: true)` for binaries). The run retains one file deletion for restoration.
- `batch_file_ops` runs multiple revision-checked file operations under a single approval and returns per-file `results` alongside aggregate `status` (`"applied"`, `"partial"`, `"unchanged"`, or `"failed"`), `applied_count`, `unchanged_count`, and `failed_count`. Pre-execution validation collects all errors across the batch and rejects the whole batch before dispatch; execution failures such as stale revisions fail only that item.
- `delete_directory` takes the `path` of one empty directory and follows the workspace write approval rules. NTFS checks that the directory is empty when the tool sets delete disposition on the held handle. The workspace root, drive roots and reparse points are rejected with `permission_denied`. The result can report `pending_handles` if Windows is waiting for another handle to close.
- Ordinary `execute_command` runs under your Windows account in the live workspace. Its writes persist, and it supports `shell` (`"cmd"`, `"powershell"`, `"pwsh"`, or `"argv"`), configurable `timeout_seconds` (`1..=600`, default 240; out-of-range values return `invalid_timeout`), `raw_stderr` (default `false`; PowerShell CLIXML stderr is decoded to plain text automatically), and `elapsed_ms` reporting. `cmd` emits `encoding_note` when non-ASCII text is present with `unicode_output: false`. `bg_process` manages session-scoped background processes/ConPTYs (`start`/`list`/`logs`/`write`/`stop`/`port_owner`) across tool calls and turns (unknown session IDs return `not_found` naming the missing ID); non-PTY PowerShell stderr decodes CLIXML automatically, ConPTY logs strip CSI/OSC escape sequences, and ConPTY PowerShell sessions (`pty: true`) run interactively so `Read-Host` works. `wait_for` provides `port`, `http`, `sleep`, `process_exit`, and `log_match` readiness probes and returns `{kind, session_id, exited: true, exit_code, logs, elapsed_ms}` when a watched session exits early; `http_request` sends HTTP/HTTPS requests directly without shell quoting, rejects non-ASCII header values, and includes underlying connection/OS error causes on failure.
- Git inspects the live repository. The Git for Windows fallback disables optional locks, external diffs and text conversion. Status and diff leave the index unchanged. Nested Git checkouts are reported as untracked directory entries in the parent view; explicit paths or files inside a nested checkout are inspected against that nested repository.
- Both `git_status` and `git_diff` accept `path` for a directory or `file` for one exact local file (not both together; passing a file in `path` fails with guidance to use `file`). Missing visible files return `not_found`, while deleted tracked files continue to report their deletion status/diff. Status, staged diff, and unstaged diff each have a 256 KiB capture limit. The result identifies any section that reached its limit and includes only complete file patches. Results include `path_base` and `porcelain` (paths are relative to `path_base`); set `include_changes: true` to also include structured `changes`. `git_diff` additionally supports `stat: true` (per-file added/removed counts), `scope` (`"all"`, `"staged"`, `"unstaged"`, filtering `porcelain` and `changes` to match the selected scope), and `range` (Windows safe revision or `A..B` range), and emits `note` when scoped to an unchanged existing file. Use `list_files` to inspect empty directories (entries are sorted deterministically and paged via `offset`, returning `total_entries` and `next_offset` when truncated; entries skipped by default search are annotated with `excluded_from_default_search: true`; pass `include_revisions: true` for file SHA-256 revisions) and `delete_directory` to remove them.
- The working directory for commands and background processes defaults to `.`. The same local paths work for `http_request.body_file`.
- The shell includes up to 48 KiB of decoded output inline and captures up to 1 MiB before decoding. If the result includes `command_output_ref`, pass it to `read_command_output` as `output_ref` with `stream` set to `stdout` or `stderr`. Page 4–16,384 bytes per call (`max_bytes`) or supply `pattern` for regex filtering across the 16 most recent captures in the current run; older references return `not_found` with guidance to rerun the command or redirect output. `capture_truncated` indicates an incomplete capture. If a running command is cancelled or times out, the `interrupted` outcome includes partial output and an `interruption_reason` of `cancelled`, `command_timeout`, or `run_deadline`.

Run diffs and undo include external edits made by file tools. Shell change detection scans the project directory only. A command can also change files elsewhere on the computer, so check its arguments before approving it.


When a projected tool result or completed call carries `context_truncated` and an `output_ref`, use `read_tool_output` to page the saved JSON. Pass `next_offset` as the next UTF-8 byte offset. Each page accepts a `max_bytes` value from 4 to 2,048. A stale reference or offset inside a character fails validation.

File reads accept UTF-8 files of any size and return up to 2000 lines per page with a default 2000-character line width cap (`max_line_chars`: `64..=65536`) and a 65,536-byte budget for serialized line entries including JSON escaping and line metadata. Files over 1 MiB are streamed while hashing so the returned revision still covers the whole file; a NUL byte or invalid UTF-8 anywhere in the file returns an error. `start_line` is one-based. `byte_offset` is a UTF-8 byte offset from the beginning of that line after any BOM and must land on a character boundary. `fully_read` covers a single response starting at line 1 byte 0 to EOF, `reached_eof` reports whether this response reached EOF, and `truncation_reason` reports `line_limit`, `line_width`, or `byte_budget`. Clipped lines set `line_truncated: true` and `remaining_chars`. Use the returned `next_line` and any `next_byte_offset` to continue a truncated page. A read beyond the last line reports `start_line_out_of_range`, and an invalid offset reports `invalid_byte_offset`.

Failed tool outcomes include a message and, when applicable, a machine-readable `code`. Validation failures report their specific message instead of a bare `denied` outcome, including `wait_for` duration, port and status bounds, `http_request` URL, header and body selection, `search` `max_matches` (`1..=1000`) and `batch_file_ops` count (`1..=64`). A file passed to `list_files` reports `not_a_directory`. A targeted edit with absent `old_text` reports `edit_text_not_found`. For `revision_mismatch`, re-read the file. For `file_in_use`, close the conflicting application or handle, then re-read and retry; sharing violations on reads and edits report `file_in_use`. For `recovery_required`, preserve the current file and review the recovery record before making further changes. Unsupported devices, links, alternate data streams, reserved names and restricted paths produce a failed `permission_denied` outcome with a message; calls blocked by missing grants or internal recovery paths remain `denied`. [Manual edit recovery](#manual-recovery)

### Windows command syntax

Host commands default to a four-minute deadline (configurable `1..=600` s via `timeout_seconds`). The runner terminates descendants on timeout or cancellation. For non-ASCII command-line literals, use `shell: "powershell"` or `shell: "argv"` rather than `cmd`.

`execute_command` supports `shell: "cmd"` (default), `"powershell"` (UTF-8 `-EncodedCommand` with UTF-8 `Out-File` defaults), `"pwsh"` (PowerShell Core on PATH), and `"argv"` (direct `program` + `args` without shell quoting). Shell names accept mixed case and surrounding spaces. Both command tools accept `cmd.exe`, `powershell.exe` and `pwsh.exe` as aliases. For other interpreters use `argv` with `program` and `args`, omitting `command`. In `cmd` mode, use `%i` in an inline `FOR` loop and `%%i` inside a batch file, group the loop before `&`, and note that `&` runs subsequent commands even after an earlier failure (use `&&` to stop on failure).

By default, capture decodes UTF-8, auto-detects UTF-16LE (BOM or NUL-interleaved), and falls back to the Windows OEM code page. Set `unicode_output: true` for `cmd /U` built-ins.

### Installed Windows runtimes

Host commands receive a curated allowlist of Windows OS and developer toolchain variables (`PATH`, `PATHEXT`, `SystemRoot`, `TEMP`, `TMP`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `CARGO_HOME`, `RUSTUP_HOME`, `GOPATH`, etc., plus `PYTHONUTF8=1` and `PYTHONIOENCODING=utf-8`), with provider credentials and secret-shaped variable names stripped. [Host shell environment filter](architecture.md#workspace-and-command-boundaries)

## Manual recovery

- Preserve both the current file and the recovery record. Open the record with a trusted local editor and use its `path` field to locate the original workspace path.
- Compare the current bytes with `original_sha256` and `proposed_sha256`. A matching hash means the current file has the complete original or intended contents. If neither matches, extract the JSON `original` value to a separate UTF-8 file, preserving any BOM and line endings. Verify its hash against `original_sha256` before using it.
- Compare the recovered copy with the current file and merge or restore the changes you want. Keep any later external save. After recovery or after confirming the current contents are correct, move the recovery record outside the workspace. Re-read the file to obtain a current revision.

## Verification

Run the locked tests on Windows with Git for Windows, ripgrep, a local NTFS checkout and permission to create loopback listeners.

~~~powershell
cargo test --locked -p optimal-workspace --features desktop --lib -- --test-threads=1
~~~

The tests cover paths outside the project, live commands, Git index preservation, revision conflicts and undo.
