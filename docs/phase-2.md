# Phase 2 · Workspace tools

[All phases](phases.md) · [Architecture](architecture.md)

Workspace tools run on Windows with a local NTFS workspace and scratch volume. The headless harness also supports the Phase 1 arithmetic demo.

## Run a workspace session

Set `OPENROUTER_API_KEY` in the CLI environment and select a model with tool support.

~~~powershell
cargo run -p optimal-cli --locked --no-default-features --features workspace,openrouter -- models
cargo run -p optimal-cli --locked --no-default-features --features workspace,openrouter -- workspace-chat --allow-write --allow-shell --protect 'private/settings.txt' . '<model-id>' 'Inspect the project and diagnose a failing test.'
~~~

The CLI prints assistant text to standard output and short tool summaries to standard error. Use `--show-tools json` for one JSON line per outcome, `--show-tools full` for indented JSON, or `--show-tools off` to suppress tool results. Approval requests still use JSON lines. Terminal color requires an interactive standard output and is disabled by `NO_COLOR`. Read, list, search and Git inspection are available with the default grant. Add `--allow-write` for file creation, deletion, restoration, and edits. Add `--allow-shell` for approved host commands with access to live files. Repeat `--protect` for each additional protected file or directory. File tools and isolated views have built-in exclusions for `.git`, common credential directories, and `.env` files.

Without `--db`, the CLI displays each operation requiring manual approval and waits for `yes` on an interactive terminal. EOF, any other answer, or redirected input or prompts deny the operation. With `--db`, use the existing `session approve` and `session deny` commands.

`workspace-chat` has no overall deadline by default. Use `--wall-time-seconds N` to set one for each run.

Both `search` modes take a regular expression (case-sensitive by default; use `(?i)` or `case_sensitive: false` for case-insensitive matching). In filename mode, the regex matches workspace-relative file paths. For example, `\.md$` matches Markdown filenames. All searches run through the built-in in-process walker, which applies local `.gitignore` and `.ignore` patterns, skips `target`, `node_modules`, `.next`, `.venv`, `__pycache__`, nested Git checkouts, and lockfiles by default, and supports `max_matches` (default 100, max 1000), `include_excluded`, and `include_lockfiles`. Git inspection uses the native Git for Windows executable at `%ProgramFiles%\Git\mingw64\bin\git.exe` or the absolute path in `OPTIMAL_GIT`. Set `OPTIMAL_TOOL_FILES` to a Windows PATH-style list of absolute paths to add extra directories onto `PATH` for temporary-copy runs.

## Files, commands and Git

- The file tools accept relative workspace paths and use pinned directory handles. They reject reparse points, multiply linked files, alternate data streams and short-name aliases.
- During directory traversal, filename search checks the workspace-relative name before opening a file. An unreadable file with an unrelated name no longer blocks the search. Matching files and explicitly requested files still require full validation.
- `write_file` without a revision creates missing parent directories and publishes a staged UTF-8 file with an atomic NTFS hard link. It pins the directory chain and addresses the stage and destination relative to the final directory handle. A competing creator keeps its bytes and the tool reports a conflict. On failure or cancellation it attempts to remove the empty directories it created by handle.
- `edit_file` applies a targeted edit. `write_file` with a revision rewrites the existing file. Both keep the file's path and NTFS identity and return `edit: "applied"`, the diff, and the resulting byte count. A no-op returns `edit: "unchanged"`. The revision covers identity, last-write time and bytes. Use `read_file` to get a fresh revision before another edit.
- Use `propose_edit` for a targeted proposal or `write_file` with a revision and `propose: true` for a full-file proposal. Proposals return `edit: "unapplied"`, a unified diff, and `apply_guidance`. Both proposals and direct edits preserve the UTF-8 BOM and uniform LF or CRLF endings. Mixed line endings use the supplied text in the changed region. The `preview` argument is available on `delete_file`.
- Run `apply_patch` with a test command to overlay the latest proposal in an isolated workspace copy. It requires the shell grant and supports the same optional `path` and `unicode_output` options as `execute_command`. Setting `use_preview` on `execute_command` uses the same workflow. Choose the smallest directory that contains the proposed file and the test inputs. The runner revalidates the proposal and leaves the source unchanged.
- `delete_file` requires the revision from `read_file` for one UTF-8 file and follows the workspace write approval rules. Set `preview: true` to inspect the path, revision, byte count and SHA-256. An applied deletion returns these fields, the exact UTF-8 `content`, and `pending_handles`. A compatible reader can keep the name pending until it closes. Read-only targets are rejected.
- To restore the latest file deletion in the same run, call `write_file` with the same path and `restore_deleted: true` once the name is absent. Restoration preserves the original bytes and uses the atomic create-if-absent path. Read the restored file again to get its new revision. The run retains one file deletion for restoration.
- `delete_directory` takes the workspace-relative `path` of one empty directory and follows the workspace write approval rules. NTFS checks that the directory is empty when the tool sets delete disposition on the held handle. The workspace root, protected paths and reparse points are denied. The result can report `pending_handles` if Windows is waiting for another handle to close.
- Ordinary `execute_command` runs under your Windows account in the live workspace. Its writes persist, and it supports `shell` (`"cmd"`, `"powershell"`, or `"argv"`), configurable `timeout_seconds` (default 240, max 600), and `elapsed_ms` reporting. Proposal tests (`apply_patch` / `use_preview`) and `inspect_command` run in a fresh temporary copy of the scoped directory (omitting `.git`, protected paths, and excluded build trees), using a kill-on-close Job Object and bounded output (`inspect_command` marks copied files read-only). `bg_process` manages session-scoped background processes/ConPTYs (`start`/`list`/`logs`/`write`/`stop`/`port_owner`) across tool calls and turns; `wait_for` provides `port`/`http`/`sleep` readiness probes; `http_request` sends HTTP/HTTPS requests directly without shell quoting.
- Git inspection uses a separate temporary copy with sanitized Git metadata and no full-root permission audit. It reports staged and unstaged patches and porcelain status, including untracked files. It honors allowlisted line-ending and case-folding settings from Git for Windows system, user, and repository config, plus repository ignore rules. Git comparisons exclude protected paths and only the Git inspection copy receives the object store. Git inspection supports the standard SHA-1 `.git` directory with loose or packed objects.
- Use `git_diff` with `path` for a directory or `file` for one exact workspace-relative file. Status, staged diff, and unstaged diff each have a 256 KiB capture limit. The result identifies any section that reached its limit and includes only complete file patches. Use `list_files` to inspect empty directories (and pass `include_revisions: true` for file SHA-256 revisions) and `delete_directory` to remove them.
- `path` sets the shell’s starting directory or selects a subdirectory to copy for temporary-copy tools. The default is `.`. A shell preview must belong to the selected directory. Shell results report `execution_mode` (`host` or `isolated`), `working_directory`, `elapsed_ms`, and `timeout_seconds`. A scoped isolated run includes `copy_scope` and adds `scope_note` on a nonzero exit. Git reports paths relative to the workspace root.
- The shell includes up to 48 KiB of decoded output inline and captures up to 1 MiB before decoding. If the result includes `command_output_ref`, pass it to `read_command_output` as `output_ref` with `stream` set to `stdout` or `stderr`. Page up to 16 KiB per call or supply `pattern` for regex filtering across the 16 most recent captures in the current run. `capture_truncated` indicates an incomplete capture. If a running command is cancelled or times out, the `interrupted` outcome includes partial output and an `interruption_reason` of `cancelled`, `command_timeout`, or `run_deadline`.

Copies allow 8,192 included entries, 32 MiB per file and 128 MiB total. They omit generated directories named `target`, `node_modules`, `.next`, `.venv`, or `__pycache__` and nested Git checkouts. A search rooted in an excluded build directory reports `truncated: true` and `truncation_reason: "path_excluded"` unless `include_excluded: true` is passed. A nested Git checkout can be searched directly or with `include_excluded: true`.

`list_files` marks immediate exclusions with `copy_status: "excluded"`. Set `include_copy_status: true` for a recursive size and accessibility check that can also return `over_limit` or `unavailable`. An absent status on a shallow listing gives no assurance the directory can be copied. Isolated commands always validate the copy independently. File revisions remain a separate option.

File reads accept up to 1 MiB of UTF-8, 2000 lines per page, and a 65,536-byte budget for serialized line entries including JSON escaping and line metadata. By default a read returns a full page. `start_line` is one-based. `byte_offset` counts UTF-8 bytes from the beginning of that line after any BOM and must land on a character boundary. Use the returned `next_line` and any `next_byte_offset` to continue a truncated page. A read beyond the last line reports `start_line_out_of_range`, and an invalid offset reports `invalid_byte_offset`.

Failed tool outcomes include a message and, when applicable, a machine-readable `code`. A file passed to `list_files` reports `not_a_directory`. A targeted edit with absent `old_text` reports `edit_text_not_found`. For `revision_mismatch`, re-read the file. For `preview_stale`, re-read and create a new proposal. For `file_in_use`, close the conflicting application or handle, then re-read and retry. For `recovery_required`, preserve the current file and review the recovery record before making further changes. A path outside the workspace grant produces a `denied` outcome. [Manual edit recovery](#manual-recovery)

### Windows command syntax

Host commands default to a four-minute deadline (configurable `1..=600` s via `timeout_seconds`). Temporary-copy proposal runs allow 120 seconds for setup and 45 seconds (configurable `1..=300` s) for the command. Both modes terminate descendants on timeout or cancellation.

`execute_command` supports `shell: "cmd"` (default), `"powershell"` (UTF-8 `-EncodedCommand` with UTF-8 `Out-File` defaults), and `"argv"` (direct `program` + `args` without shell quoting). In `cmd` mode, use `%i` in an inline `FOR` loop and `%%i` inside a batch file, group the loop before `&`, and note that `&` runs subsequent commands even after an earlier failure (use `&&` to stop on failure).

By default, capture decodes UTF-8, auto-detects UTF-16LE (BOM or NUL-interleaved), and falls back to the Windows OEM code page. Set `unicode_output: true` for `cmd /U` built-ins.

### Installed Windows runtimes

Host and temporary-copy commands receive a curated allowlist of Windows OS and developer toolchain variables (`PATH`, `PATHEXT`, `SystemRoot`, `TEMP`, `TMP`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `CARGO_HOME`, `RUSTUP_HOME`, `GOPATH`, etc., plus `PYTHONUTF8=1` and `PYTHONIOENCODING=utf-8`), with provider credentials and secret-shaped variable names stripped. [Host shell environment filter](architecture.md#workspace-and-command-boundaries)

## Manual recovery

- Preserve both the current file and the recovery record. Open the record with a trusted local editor and use its `path` field to locate the original workspace path.
- Compare the current bytes with `original_sha256` and `proposed_sha256`. A matching hash means the current file has the complete original or intended contents. If neither matches, extract the JSON `original` value to a separate UTF-8 file, preserving any BOM and line endings. Verify its hash against `original_sha256` before using it.
- Compare the recovered copy with the current file and merge or restore the changes you want. Keep any later external save. After recovery or after confirming the current contents are correct, move the recovery record outside the workspace. Re-read the file to obtain a current revision.

## Verification

Run the locked tests on Windows with Git for Windows, ripgrep, a local NTFS checkout and permission to create AppContainer profiles and loopback listeners.

~~~powershell
cargo test --locked -p optimal-workspace -p optimal-providers
~~~

To measure isolated command startup on a particular Windows checkout, set `OPTIMAL_SHELL_BENCHMARK_ROOT` to its absolute path. Set `OPTIMAL_SHELL_BENCHMARK_PATH` to a workspace-relative directory to measure a scoped copy. It defaults to `.`. The fixture reports source-audit, sandbox-creation, and snapshot-copy time, followed by a separate end-to-end command timing.

~~~powershell
cargo test -p optimal-workspace --locked --lib tests::measure_shell_startup_on_windows_workspace -- --ignored --exact --nocapture
~~~

The checks passed on November 22, 2026 on Windows x64 with a local NTFS workspace.

| Checklist item | Evidence |
|---|---|
| Protected files and Git history | A marker in a protected tracked file, its staged change and its packed history stayed out of model requests, client events and the in-memory session. Ordinary reads and scoped search, Git and shell worked. A package ACL on the protected file blocked subprocess views. |
| Competing writes | An in-place write and a same-bytes save by rename each invalidated a prepared edit. A simultaneous create published one complete version. The tests covered BOM, CRLF, hard links, junctions and the unapplied-patch fallback. |
| Mutation lock | Clients using the workspace path and an NTFS junction shared a mutation lock. The second client read while the first held the lock and created a file after cancellation and cleanup. A separate runner test cancelled a command with a live descendant. |
| Change attribution | A dirty repository's test failed against the live bytes and passed with the unapplied edit overlaid in the runner. The tool patch attributed the proposed edit to its invocation, and the Git view preserved staged, unstaged and untracked user changes. A committed creation recorded its own patch and the source Git index remained byte-for-byte intact. |
| Process isolation | The runner captured stdout and stderr, bounded output and left a reachable host loopback listener without any connection from the AppContainer. |
