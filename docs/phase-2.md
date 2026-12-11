# Phase 2 · Workspace tools

[All phases](phases.md) · [Architecture](architecture.md)

Workspace tools run on Windows with a local NTFS workspace and scratch volume. The headless harness also supports the Phase 1 arithmetic demo.

## Run a workspace session

Set `OPENROUTER_API_KEY` in the CLI environment and select a model with tool support.

~~~powershell
cargo run --locked --no-default-features --features workspace,openrouter -- models
cargo run --locked --no-default-features --features workspace,openrouter -- workspace-chat --allow-write --allow-shell --protect 'private/settings.txt' . '<model-id>' 'Inspect the project and diagnose a failing test.'
~~~

The CLI prints assistant text to standard output and short tool summaries to standard error. Use `--show-tools json` for one JSON line per outcome, `--show-tools full` for indented JSON, or `--show-tools off` to suppress tool results. Approval requests still use JSON lines. Terminal color requires an interactive standard output and is disabled by `NO_COLOR`. Read, list, search and Git inspection are available with the default grant. Add `--allow-write` for file creation, deletion, restoration, and edits. Add `--allow-shell` for approved host commands with access to live files. Repeat `--protect` for each additional protected file or directory. File tools and isolated views have built-in exclusions for `.git`, common credential directories, and `.env` files.

Without `--db`, the CLI displays each operation requiring manual approval and waits for `yes` on an interactive terminal. EOF, any other answer, or redirected input or prompts deny the operation. With `--db`, use the existing `session approve` and `session deny` commands.

`workspace-chat` has no overall deadline by default. Use `--wall-time-seconds N` to set one for each run.

Both `search` modes take a regular expression. In filename mode, the regex matches workspace-relative file paths. For example, `\.md$` matches Markdown filenames. Filename search and content searches scoped to a file or directory use the built-in walker. Whole-workspace content search uses `rg.exe` from an absolute entry on the host PATH or from `OPTIMAL_RG`. It falls back to the walker if ripgrep is missing or the copy exceeds its budget. The walker applies local `.gitignore` and `.ignore` patterns and reports when scan or result limits leave the results incomplete. Git inspection uses the native Git for Windows executable at `%ProgramFiles%\Git\mingw64\bin\git.exe` or the absolute path in `OPTIMAL_GIT`. Set `OPTIMAL_TOOL_FILES` to a Windows PATH-style list of absolute paths to approved portable executables and their adjacent runtime files when an isolated proposal test needs a build tool. The isolated runner copies those files into its private executable directory.

## Files, commands and Git

- The file tools accept relative workspace paths and use pinned directory handles. They reject reparse points, multiply linked files, alternate data streams and short-name aliases.
- `write_file` without a revision creates missing parent directories and publishes a staged UTF-8 file with an atomic NTFS hard link. It pins the directory chain and addresses the stage and destination relative to the final directory handle. A competing creator keeps its bytes and the tool reports a conflict. On failure or cancellation it attempts to remove the empty directories it created by handle.
- `edit_file` applies a targeted edit. `write_file` with a revision rewrites the existing file. Both keep the file's path and NTFS identity and return `edit: "applied"`, the diff, and the resulting byte count. A no-op returns `edit: "unchanged"`. The revision covers identity, last-write time and bytes. Use `read_file` to get a fresh revision before another edit.
- Use `propose_edit` for a targeted proposal or `write_file` with a revision and `propose: true` for a full-file proposal. Proposals return `edit: "unapplied"`, a unified diff, and `apply_guidance`. Both proposals and direct edits preserve the UTF-8 BOM and uniform LF or CRLF endings. Mixed line endings use the supplied text in the changed region. The `preview` argument is available on `delete_file`.
- Run `apply_patch` with a test command to overlay the latest proposal in an isolated workspace copy. It requires the shell grant and supports the same optional `path` and `unicode_output` options as `execute_command`. Setting `use_preview` on `execute_command` uses the same workflow. Choose the smallest directory that contains the proposed file and the test inputs. The runner revalidates the proposal and leaves the source unchanged.
- `delete_file` requires the revision from `read_file` for one UTF-8 file and follows the workspace write approval rules. Set `preview: true` to inspect the path, revision, byte count and SHA-256. An applied deletion returns these fields, the exact UTF-8 `content`, and `pending_handles`. A compatible reader can keep the name pending until it closes. Read-only targets are rejected.
- To restore the latest file deletion in the same run, call `write_file` with the same path and `restore_deleted: true` once the name is absent. Restoration preserves the original bytes and uses the atomic create-if-absent path. Read the restored file again to get its new revision. The run retains one file deletion for restoration.
- `delete_directory` takes the workspace-relative `path` of one empty directory and follows the workspace write approval rules. NTFS checks that the directory is empty when the tool sets delete disposition on the held handle. The workspace root, protected paths and reparse points are denied. The result can report `pending_handles` if Windows is waiting for another handle to close.
- Ordinary `execute_command` runs under your Windows account in the live workspace. Its writes persist, and the command can access paths outside the workspace with your account’s permissions. It requires the shell grant and approval. Desktop Full Control approves commands automatically. Proposal tests use a capability-free Windows AppContainer with a fresh private copy. Both modes use a kill-on-close Job Object and bounded output. The mutation lock stays held through process cleanup and run termination.
- Git inspection uses a separate read-only copy with sanitized Git metadata. It reports staged and unstaged patches and porcelain status, including untracked files. It honors allowlisted line-ending and case-folding settings from Git for Windows system, user, and repository config, plus repository ignore rules. Git comparisons exclude protected paths and only the Git inspection runner receives the object store. Git inspection supports the standard SHA-1 `.git` directory with loose or packed objects.
- Use `git_diff` with `path` for a directory or `file` for one exact workspace-relative file. Status, staged diff, and unstaged diff each have a 256 KiB capture limit. The result identifies any section that reached its limit and includes only complete file patches. Use `list_files` to inspect empty directories and `delete_directory` to remove them.
- `path` sets the shell’s starting directory or selects a subdirectory to copy for isolated tools. The default is `.`. A shell preview must belong to the selected directory. Shell results report `execution_mode` (`host` or `isolated`) and `working_directory`. A scoped isolated run includes `copy_scope` and adds `scope_note` on a nonzero exit. Git reports paths relative to the workspace root.
- The shell includes up to 48 KiB of decoded output inline and captures up to 256 KiB before decoding. If the result includes `command_output_ref`, pass it to `read_command_output` as `output_ref` with `stream` set to `stdout` or `stderr`. Start at the corresponding stream offset and follow `next_offset` until it is null. The four most recent pageable captures are available for the current run. `capture_truncated` indicates an incomplete capture. If a running command is cancelled or times out, the `interrupted` outcome includes partial output and an `interruption_reason` of `cancelled`, `command_timeout`, or `run_deadline`.

The AppContainer's access to an original source path depends on the source ACLs, independently of what the runner copies. For each isolated subprocess view, the runner checks the entire source workspace, including paths outside a requested subdirectory, with up to eight workers checking files and a separate 262,144-entry limit. A view fails closed when a source entry grants access to app packages, uses a reparse point or has an ACL the runner cannot verify. Even a small scoped proposal test can hit the audit limit or time out while checking the workspace root.

The source audit stops holding up the caller on cancellation or at the setup deadline. An in-flight Windows filesystem operation can keep its read-only worker and pinned handles alive until it returns. Each process allows up to four such audits at once, and waiting for a slot uses the same deadline. Root-level content search returns an ACL audit timeout directly because retrying through the built-in walker would read the same tree.

Copies allow 8,192 included entries, 32 MiB per file and 128 MiB total. They omit generated directories named `target`, `node_modules`, `.next`, `.venv`, or `__pycache__` and nested Git checkouts. Git results report copy exclusions in `excluded_directories`. `list_files` marks directory entries with `copy_status` when they are excluded, over a copy limit, or unavailable. A search rooted in an excluded build directory reports `truncated: true` and `truncation_reason: "path_excluded"`. A nested Git checkout can be searched by specifying it directly.

File reads accept up to 1 MiB of UTF-8 and 400 lines per page. `start_line` is one-based. `byte_offset` counts UTF-8 bytes from the beginning of that line after any BOM and must land on a character boundary. Use the returned `next_line` and any `next_byte_offset` to continue a truncated page. A read beyond the last line reports `start_line_out_of_range`, and an invalid offset reports `invalid_byte_offset`.

Failed tool outcomes include a message and, when applicable, a machine-readable `code`. A file passed to `list_files` reports `not_a_directory`. A targeted edit with absent `old_text` reports `edit_text_not_found`. For `revision_mismatch`, re-read the file. For `preview_stale`, re-read and create a new proposal. For `file_in_use`, close the conflicting application or handle, then re-read and retry. For `recovery_required`, preserve the current file and review the recovery record before making further changes. A path outside the workspace grant produces a `denied` outcome. [Manual edit recovery](#manual-recovery)

### Windows command syntax

Host commands have a four-minute deadline. Isolated proposal runs allow 120 seconds for setup and 45 seconds for the command. If the source audit exceeds its entry or time limit, the tool reports `permission_audit_too_large` or `permission_audit_timed_out`. Both modes terminate descendants on timeout or cancellation.

Run isolated previews on a Windows host that permits AppContainer creation. A proposal diff can still be reviewed when the runner reports `preview_isolation_unavailable`.

Host commands can use `dir` for live directory listings. In isolated proposal runs, native directory reads can enumerate the private copy. `cmd.exe` can return `Access is denied` under AppContainer for `dir` or `dir /b`. Use `list_files` to inspect permitted workspace entries.

`execute_command` passes the command to `cmd.exe` using `/D /S /C`. Use `%i` in an inline `FOR` loop and `%%i` inside a batch file. Group the loop before a separate command, as in `(for %i in (alpha beta) do @echo %i) & echo TAIL_ONCE`. Use `call "nested script.cmd"` when the caller must continue after invoking a batch file. Quote paths with spaces and apply `cmd.exe` redirection and escaping rules at the intended parsing level.

Set `unicode_output` to `true` for `cmd /U` built-ins when capturing text such as `café 東京 🧪`. This mode decodes each captured stream as UTF-16LE and also changes the bytes that built-ins write through redirection. External programs keep their own output encoding, so use Unicode mode when every writer to a captured stream emits UTF-16LE. By default, capture decodes UTF-8 and falls back to the Windows OEM code page.

### Installed Windows runtimes

Host commands inherit the CLI or service process’s Windows environment, including `PATH`, `PATHEXT`, and user profile variables. The runner removes provider credentials and common credential variable names before passing the environment to the child. Other inherited variables can contain sensitive data. For example, `{"command":"py --version && cargo --version && node --version"}` uses the installed Python launcher, Cargo, and Node. Missing programs produce the usual Windows command error. If Windows `PATH` changes, start the CLI or restart the desktop and its service from a terminal with the updated environment. [Host shell environment filter](architecture.md#workspace-and-command-boundaries)

Isolated proposals use their private environment and the portable executables explicitly configured in `OPTIMAL_TOOL_FILES`.

## Manual recovery

- Preserve both the current file and the recovery record. Open the record with a trusted local editor and use its `path` field to locate the original workspace path.
- Compare the current bytes with `original_sha256` and `proposed_sha256`. A matching hash means the current file has the complete original or intended contents. If neither matches, extract the JSON `original` value to a separate UTF-8 file, preserving any BOM and line endings. Verify its hash against `original_sha256` before using it.
- Compare the recovered copy with the current file and merge or restore the changes you want. Keep any later external save. After recovery or after confirming the current contents are correct, move the recovery record outside the workspace. Re-read the file to obtain a current revision.

## Verification

Run the locked tests on Windows with Git for Windows, ripgrep, a local NTFS checkout and permission to create AppContainer profiles and loopback listeners.

~~~powershell
cargo test --locked --no-default-features --features workspace,openrouter
~~~

To measure isolated command startup on a particular Windows checkout, set `OPTIMAL_SHELL_BENCHMARK_ROOT` to its absolute path. Set `OPTIMAL_SHELL_BENCHMARK_PATH` to a workspace-relative directory to measure a scoped copy. It defaults to `.`. The fixture reports source-audit, sandbox-creation, and snapshot-copy time, followed by a separate end-to-end command timing.

~~~powershell
cargo test --locked --lib workspace::tests::measure_shell_startup_on_windows_workspace -- --ignored --exact --nocapture
~~~

The checks passed on November 22, 2026 on Windows x64 with a local NTFS workspace.

| Checklist item | Evidence |
|---|---|
| Protected files and Git history | A marker in a protected tracked file, its staged change and its packed history stayed out of model requests, client events and the in-memory session. Ordinary reads and scoped search, Git and shell worked. A package ACL on the protected file blocked subprocess views. |
| Competing writes | An in-place write and a same-bytes save by rename each invalidated a prepared edit. A simultaneous create published one complete version. The tests covered BOM, CRLF, hard links, junctions and the unapplied-patch fallback. |
| Mutation lock | Clients using the workspace path and an NTFS junction shared a mutation lock. The second client read while the first held the lock and created a file after cancellation and cleanup. A separate runner test cancelled a command with a live descendant. |
| Change attribution | A dirty repository's test failed against the live bytes and passed with the unapplied edit overlaid in the runner. The tool patch attributed the proposed edit to its invocation, and the Git view preserved staged, unstaged and untracked user changes. A committed creation recorded its own patch and the source Git index remained byte-for-byte intact. |
| Process isolation | The runner captured stdout and stderr, bounded output and left a reachable host loopback listener without any connection from the AppContainer. |
