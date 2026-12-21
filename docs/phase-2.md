# Phase 2 · Workspace tools

> Historical command examples refer to the retired CLI. See [desktop automation](automation.md) for the current interface.

[All phases](phases.md) · [Architecture](architecture.md)

Workspace tools run on Windows with a local NTFS workspace and scratch volume. The headless harness also supports the Phase 1 arithmetic demo.

## Run a workspace session

Set `OPENROUTER_API_KEY` in the CLI environment and select a model with tool support.

~~~powershell
cargo run -p optimal-cli --locked --no-default-features --features workspace,openrouter -- models
cargo run -p optimal-cli --locked --no-default-features --features workspace,openrouter -- workspace-chat --allow-write --allow-shell . '<model-id>' 'Inspect the project and diagnose a failing test.'
~~~

The CLI prints assistant text to standard output and short tool summaries to standard error. Use `--show-tools json` for one JSON line per outcome, `--show-tools full` for indented JSON, or `--show-tools off` to suppress tool results. Approval requests still use JSON lines. Terminal color requires an interactive standard output and is disabled by `NO_COLOR`. Read, list, search and Git inspection are available with the default grant. Add `--allow-write` for file creation, deletion, restoration, and edits. Add `--allow-shell` for approved host commands with access to live files. The workspace sets the default directory. File tools can read sensitive data, including credentials and repository metadata. Their results can be sent to the model and retained in session history.

Without `--db`, the CLI displays each operation requiring manual approval and waits for `yes` on an interactive terminal. EOF, any other answer, or redirected input or prompts deny the operation. With `--db`, use the existing `session approve` and `session deny` commands.

`workspace-chat` has no overall deadline by default. Use `--wall-time-seconds N` to set one for each run.

Both `search` modes take a regular expression (case-sensitive by default; use `(?i)` or `case_sensitive: false` for case-insensitive matching). Invalid regular expressions are rejected as `invalid_argument` before any path-exclusion check. In filename mode, the regex matches returned file paths. For example, `\.md$` matches Markdown filenames. All searches run through the built-in in-process walker, which applies local `.gitignore` and `.ignore` patterns, skips `target`, `node_modules`, `.next`, `.venv`, `__pycache__`, nested Git checkouts, and lockfiles by default, returns `truncation_reason: "path_excluded"` with `coverage_complete: false` for excluded or gitignored directory roots, and supports `max_matches` (default 100, max 1000), `include_excluded`, and `include_lockfiles`. Git inspection uses the native Git for Windows executable at `%ProgramFiles%\Git\mingw64\bin\git.exe` or the absolute path in `OPTIMAL_GIT`. Set `OPTIMAL_TOOL_FILES` to a Windows PATH-style list of absolute paths to add extra directories onto `PATH` for temporary-copy runs.

## Files, commands and Git

- The file tools accept workspace-relative paths, parent-relative paths such as `../shared/config.json` and absolute paths such as `D:\projects\other\file.txt` on fixed local NTFS drives and use pinned directory handles. They reject reparse points, multiply linked files, alternate data streams and short-name aliases.
- During directory traversal, filename search checks the file name before opening a file. An unreadable file with an unrelated name no longer blocks the search. Matching files and explicitly requested files still require full validation.
- `write_file` without a revision creates missing parent directories and publishes a staged UTF-8 file with an atomic NTFS hard link. It pins the directory chain and addresses the stage and destination relative to the final directory handle. A competing creator keeps its bytes and the tool reports a conflict. On failure or cancellation it attempts to remove the empty directories it created by handle.
- `edit_file` applies a targeted edit. `write_file` with a revision rewrites the existing file. Both keep the file's path and NTFS identity and return `edit: "applied"`, the diff, and the resulting byte count. A no-op returns `edit: "unchanged"`. The revision covers identity, last-write time and bytes. Use `read_file` to get a fresh revision before another edit.
- Use `propose_edit` for a targeted proposal or `write_file` with a revision and `propose: true` for a full-file proposal. Proposals return `edit: "unapplied"`, a unified diff, and `apply_guidance`. Both proposals and direct edits preserve the UTF-8 BOM and uniform LF or CRLF endings. Mixed line endings use the supplied text in the changed region. The `preview` argument is available on `delete_file`.
- Review the returned diff before applying changes. Run tests on the live files after applying the edit. Plan mode has no shell access.
- `delete_file` requires the revision from `read_file` for one UTF-8 file and follows the workspace write approval rules. Set `preview: true` to inspect the path, revision, byte count and SHA-256. An applied deletion returns these fields, the exact UTF-8 `content`, and `pending_handles`. A compatible reader can keep the name pending until it closes. Read-only targets are rejected.
- To restore the latest file deletion in the same run, call `write_file` with the same path and `restore_deleted: true` once the name is absent. Calling `restore_deleted: true` when the target already exists returns `destination_exists`. Restoration preserves the original bytes and uses the atomic create-if-absent path. Read the restored file again to get its new revision. The run retains one file deletion for restoration.
- `batch_file_ops` runs multiple revision-checked file operations under a single approval and returns per-file `results` alongside aggregate `status` (`"applied"`, `"partial"`, `"unchanged"`, or `"failed"`), `applied_count`, `unchanged_count`, and `failed_count`.
- `delete_directory` takes the `path` of one empty directory and follows the workspace write approval rules. NTFS checks that the directory is empty when the tool sets delete disposition on the held handle. The workspace root, drive roots and reparse points are denied. The result can report `pending_handles` if Windows is waiting for another handle to close.
- Ordinary `execute_command` runs under your Windows account in the live workspace. Its writes persist, and it supports `shell` (`"cmd"`, `"powershell"`, `"pwsh"`, or `"argv"`), configurable `timeout_seconds` (`1..=600`, default 240; out-of-range values return `invalid_timeout`), and `elapsed_ms` reporting. `bg_process` manages session-scoped background processes/ConPTYs (`start`/`list`/`logs`/`write`/`stop`/`port_owner`) across tool calls and turns (unknown session IDs return `not_found` naming the missing ID); `wait_for` provides `port`/`http`/`sleep` readiness probes and returns `{kind, session_id, exited: true, exit_code, logs, elapsed_ms}` (with `waited: false` for `sleep` or `ready: false` for `port`/`http`) when a watched session exits early; `http_request` sends HTTP/HTTPS requests directly without shell quoting.
- Git inspects the live repository. The Git for Windows fallback disables optional locks, external diffs and text conversion. Status and diff leave the index unchanged.
- Both `git_status` and `git_diff` accept `path` for a directory or `file` for one exact local file (not both together). Missing visible files return `not_found`, while deleted tracked files continue to report their deletion status/diff. Status, staged diff, and unstaged diff each have a 256 KiB capture limit. The result identifies any section that reached its limit and includes only complete file patches. Use `list_files` to inspect empty directories (and pass `include_revisions: true` for file SHA-256 revisions) and `delete_directory` to remove them.
- The working directory for commands and background processes defaults to `.`. The same local paths work for `http_request.body_file`.
- The shell includes up to 48 KiB of decoded output inline and captures up to 1 MiB before decoding. If the result includes `command_output_ref`, pass it to `read_command_output` as `output_ref` with `stream` set to `stdout` or `stderr`. Page up to 16 KiB per call or supply `pattern` for regex filtering across the 16 most recent captures in the current run. `capture_truncated` indicates an incomplete capture. If a running command is cancelled or times out, the `interrupted` outcome includes partial output and an `interruption_reason` of `cancelled`, `command_timeout`, or `run_deadline`.

Run diffs and undo include external edits made by file tools. Shell change detection scans the project directory only. A command can also change files elsewhere on the computer, so check its arguments before approving it.


File reads accept up to 1 MiB of UTF-8, 2000 lines per page, and a 65,536-byte budget for serialized line entries including JSON escaping and line metadata. By default a read returns a full page. `start_line` is one-based. `byte_offset` counts UTF-8 bytes from the beginning of that line after any BOM and must land on a character boundary. Use the returned `next_line` and any `next_byte_offset` to continue a truncated page. A read beyond the last line reports `start_line_out_of_range`, and an invalid offset reports `invalid_byte_offset`.

Failed tool outcomes include a message and, when applicable, a machine-readable `code`. A file passed to `list_files` reports `not_a_directory`. A targeted edit with absent `old_text` reports `edit_text_not_found`. For `revision_mismatch`, re-read the file. For `file_in_use`, close the conflicting application or handle, then re-read and retry. For `recovery_required`, preserve the current file and review the recovery record before making further changes. An unsupported device or network path produces a `denied` outcome. [Manual edit recovery](#manual-recovery)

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
cargo test --locked -p optimal-workspace -p optimal-providers
~~~

The tests cover paths outside the project, live commands, Git index preservation, revision conflicts and undo.
