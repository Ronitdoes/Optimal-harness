# Phase 2 workspace tools

Workspace tools run on Windows with a local NTFS workspace and scratch volume. The headless harness also supports the Phase 1 arithmetic demo.

## Run a workspace session

Set `OPENROUTER_API_KEY` in the CLI environment and select a model with tool support.

~~~powershell
cargo run --locked --no-default-features --features workspace,openrouter -- models
cargo run --locked --no-default-features --features workspace,openrouter -- workspace-chat --allow-write --allow-shell --protect 'private/settings.txt' . '<model-id>' 'Inspect the project and diagnose a failing test.'
~~~

The CLI prints assistant text to standard output and tool outcomes with their call IDs as JSON lines to standard error. Read, list, search and Git inspection are available with the default grant. Add `--allow-write` for file creation and edit proposals, and `--allow-shell` for commands in a writable workspace copy. Repeat `--protect` for each additional protected file or directory. Built-in exclusions include `.git`, common credential directories and `.env` files.

Without `--db`, the CLI displays each operation requiring manual approval and waits for `yes` on an interactive terminal. EOF, any other answer, or redirected input or prompts deny the operation. With `--db`, use the existing `session approve` and `session deny` commands.

Filename search and content searches scoped to a file or directory use the built-in walker. Whole-workspace content search uses `rg.exe` from an absolute entry on the host PATH or from `OPTIMAL_RG`. It falls back to the walker if ripgrep is missing or the copy exceeds its budget. The walker applies local `.gitignore` and `.ignore` patterns and reports when scan or result limits leave the results incomplete. Git inspection uses the native Git for Windows executable at `%ProgramFiles%\Git\mingw64\bin\git.exe` or the absolute path in `OPTIMAL_GIT`. Set `OPTIMAL_TOOL_FILES` to a Windows PATH-style list of absolute paths to approved portable executables and their adjacent runtime files when a command needs a build tool. The runner copies those files into its private executable directory.

## Files, commands and Git

- The file tools accept relative workspace paths and use pinned directory handles. They reject reparse points, multiply linked files, alternate data streams and short-name aliases.
- `write_file` without a revision creates missing parent directories and publishes a staged UTF-8 file with an atomic NTFS hard link. It pins the directory chain and addresses the stage and destination relative to the final directory handle. A competing creator keeps its bytes and the tool reports a conflict. On failure or cancellation it attempts to remove the empty directories it created by handle.
- `edit_file` and `write_file` with a revision use the revision returned by `read_file`. The revision covers file identity and bytes. Existing-file changes return `edit: "unapplied"` with a unified diff and `apply_guidance`. Review the diff and apply it with your editor. If the file has changed, read it again to get a current revision before requesting a new proposal. A preview preserves the UTF-8 BOM and uniform LF or CRLF endings. Mixed line endings use the supplied text in the changed region.
- Set `use_preview` on `execute_command` to test the latest unapplied edit from that run. The runner validates the revision and overlays the edit only in its copy. This lets a run validate a fix before the user applies it.
- Commands run in a capability-free Windows AppContainer and a kill-on-close Job Object. Each command gets a fresh, ACL-scoped copy, a small environment allowlist, bounded output and a deadline. Command writes stay in the copy. The mutation lock uses the resolved directory identity and stays held through command-tree cleanup and run termination.
- Git inspection uses a separate read-only copy with sanitized Git metadata. It reports staged and unstaged patches and porcelain status, including untracked paths. The view uses local line-ending, case-folding and ignore settings. Git comparisons exclude protected paths and only the Git inspection runner receives the object store. Git inspection supports the standard SHA-1 `.git` directory with loose or packed objects.
- Give `execute_command`, `git_status`, or `git_diff` an optional `path` to copy an existing workspace subdirectory. The shell starts in that directory, and Git reports paths relative to the workspace root. A shell preview must belong to the selected directory. The default path is `.`.
- The shell includes up to 48 KiB of decoded output inline and captures up to 256 KiB before decoding. If the result includes `command_output_ref`, pass it to `read_command_output` as `output_ref` with `stream` set to `stdout` or `stderr`. Start at the corresponding stream offset and follow `next_offset` until it is null. The four most recent pageable captures are available for the current run. `capture_truncated` indicates the capture cap discarded bytes.

The AppContainer's access to an original source path depends on the source ACLs, independently of what the runner copies. For each subprocess view, the runner checks the entire source workspace, including paths outside a requested subdirectory, with up to eight workers checking files and a separate 262,144-entry limit. A view fails closed when a source entry grants access to app packages, uses a reparse point or has an ACL the runner cannot verify. Even a small scoped command can hit the audit limit or time out while checking the workspace root.

The source audit stops holding up the caller on cancellation or at the setup deadline. An in-flight Windows filesystem operation can keep its read-only worker and pinned handles alive until it returns. Each process allows up to four such audits at once, and waiting for a slot uses the same deadline. Root-level content search returns an ACL audit timeout directly because retrying through the built-in walker would read the same tree.

Copies allow 8,192 included entries, 32 MiB per file and 128 MiB total. They omit generated directories named `target`, `node_modules`, `.next`, `.venv`, or `__pycache__` and nested Git checkouts. Git results report copy exclusions in `excluded_directories`. `list_files` marks directory entries with `copy_status` when they are excluded, over a copy limit, or unavailable. File reads accept up to 1 MiB of UTF-8 and 400 lines per page. `start_line` is one-based. `byte_offset` counts UTF-8 bytes from the beginning of that line after any BOM and must land on a character boundary. Use the returned `next_line` and any `next_byte_offset` to continue a truncated page.

Failed tool outcomes include a message and, when applicable, a `code` of `not_found`, `permission_denied`, `limit_exceeded`, or `invalid_argument`. A path outside the workspace grant produces a `denied` outcome.

### Windows command syntax

Each `execute_command` has a 45-second budget from the start of sandbox preparation through command execution. A timeout during the permissions scan, sandbox creation, or copy reports the setup stage. The runner then releases the sandbox and confirms child process cleanup.

`execute_command` passes the command to `cmd.exe` using `/D /S /C`. Use `%i` in an inline `FOR` loop and `%%i` inside a batch file. Group the loop before a separate command, as in `(for %i in (alpha beta) do @echo %i) & echo TAIL_ONCE`. Use `call "nested script.cmd"` when the caller must continue after invoking a batch file. Quote paths with spaces and apply `cmd.exe` redirection and escaping rules at the intended parsing level.

Set `unicode_output` to `true` for `cmd /U` built-ins when capturing text such as `café 東京 🧪`. This mode decodes each captured stream as UTF-16LE and also changes the bytes that built-ins write through redirection. External programs keep their own output encoding, so use Unicode mode when every writer to a captured stream emits UTF-16LE. By default, capture decodes UTF-8 and falls back to the Windows OEM code page.

## Verification

Run the locked tests on Windows with Git for Windows, ripgrep, a local NTFS checkout and permission to create AppContainer profiles and loopback listeners.

~~~powershell
cargo test --locked --no-default-features --features workspace,openrouter
~~~

To measure command startup on a particular Windows checkout, set `OPTIMAL_SHELL_BENCHMARK_ROOT` to its absolute path. Set `OPTIMAL_SHELL_BENCHMARK_PATH` to a workspace-relative directory to measure a scoped copy. It defaults to `.`. The fixture reports source-audit, sandbox-creation, and snapshot-copy time, followed by a separate end-to-end command timing.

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
