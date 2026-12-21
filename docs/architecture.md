# OPTIMAL architecture

OPTIMAL is a local-first coding agent. A Rust engine runs inside the GPUI desktop on Windows, macOS, and Linux. Use the [development phases](phases.md) for the roadmap, build commands, and verification.

## Components and data flow

| Package | Responsibility |
|---|---|
| [optimal-core](../crates/core/src/) | Agent loop, model and tool contracts, planning, questions, memory sessions and presentation data. |
| [optimal-providers](../crates/providers/src/) | Provider catalog, credentials, request routing, streaming and operations. |
| [optimal-workspace](../crates/workspace/src/) | File and Git inspection, editing, recovery and undo across platforms, and native command execution on Windows, macOS and Linux. |
| [optimal-runtime](../crates/runtime/src/) | SQLite persistence, IPC protocol, service lifecycle and coordination. |
| [optimal-desktop](../apps/desktop/src/) | GPUI application, features, layout and rendering. |

Core is independent of the other packages. Providers and workspace depend only on core. Runtime coordinates these libraries and owns the shared database and protocol types. The desktop uses the libraries directly. Keep application dependencies out of libraries. Use the [integration tests](../tests/integration/) for scenarios crossing these boundaries.

The desktop runs one service in its Tokio runtime. Requests and subscriptions use private in-memory streams. The optional [automation API](automation.md) uses an authenticated current-user named pipe on Windows or a private Unix socket on macOS and Linux. The desktop owns the database and service lifetime. Saved workflows and authorized scripts submit work to that same runtime. The integrated terminal runs an interactive shell separately from agent command approvals.

## Agent and provider

The engine assembles a request from the task, steering, session history, model capabilities, and tool schemas. Provider transports select the route and translate streamed responses into model events. The engine checks the finish reason and validates the complete tool-call batch before authorization. The provider layer handles operating-system credential storage and supported environment credentials. The desktop offers catalog inspection and approved configuration updates through the runtime. [Provider setup](phase-1.md#connect-a-model-provider)

Independent read-only tools can run together. On Windows, mutating operations acquire a workspace lease keyed to the resolved NTFS directory identity. That lease survives process cleanup until run termination. The engine limits tool calls, model turns, output, elapsed time, and context size, caps consecutive rejected tool batches at five (stopping immediately on repeated protected-file rejections while preserving the cached prompt prefix for transient correction feedback), and defers a text-only final answer up to a bounded number of reminders while the current run still has open tasks. Compaction reduces model context while preserving durable history and the current task’s original instructions. [Desktop automation](automation.md)

### Plan mode

Plan mode filters tools before prompting and enforces read-only access at dispatch, even in a full-control session. The agent can inspect files and Git, show investigation tasks, ask questions, and answer informational requests. Shell, network, background processes and file mutations are unavailable. A change request ends with a structured plan awaiting approval and a brief chat summary. Drafts stay unfinished. Revisions carry forward the original request and prior plan. Approving starts an implementation run with a separate execution task list and the session's usual permissions.

### Automatic context compaction

The agent [selects a conversation window](../crates/core/src/agent/context/compactor.rs) at 80% of the input space left after reserving output, instructions and tool schemas. The target after compaction is 20% of usable input. Up to four recent turns share 40% of the conversation portion of that target. The active task's user messages and latest tool batch can require more space. A provider overflow triggers an earlier, smaller retry.

The active model writes notes about the newly archived turns and folds the preceding ledger into a short history. These requests use no tools and consume additional provider tokens. Each attempt is recorded with usage when available, separately from visible conversation messages. Invalid notes or an oversized request allow one retry. For very small windows, unavailable models or failed retries, local excerpts and observed tool outcomes provide a fallback. Cancellation leaves the last committed checkpoint intact.

The session journal retains originals and earlier checkpoints on each branch. A checkpoint stores its message boundary, up to 64 KiB of summary text and optional versioned rules, status and open items. Legacy checkpoints remain readable. When tools are enabled and there is space, `search_compacted_history` ranks matches for a `query` and `read_compacted_record` reads an `id` in 2 KiB pages using `offset` and `next_offset`. M identifiers address turns, T identifiers address tool calls with results and L identifiers address previous summaries. Provider reasoning and replay metadata are excluded from retrieved turns.

## Workspace and command boundaries

The [macOS and Linux backend](../crates/workspace/src/unix/) supports the [session permission modes](../README.md#session-permissions). Native command supervision handles timeouts, cancellation and descendant cleanup. File tools resolve relative paths from a pinned directory. Protected dotenv files require explicit approval for reads and cannot be edited. The desktop browser and project attachment picker omit them.

The [Unix writer](../crates/workspace/src/unix/publish.rs) takes an advisory project lock, stages a complete file, saves the original, and installs the replacement only if the destination is free. Concurrent saves can interrupt publication. Undo checks the project identity and the hash of each published result against the current file.

The following table describes the Windows backend.

| Surface | Access model |
|---|---|
| File tools | Workspace-relative, parent-relative and absolute paths on fixed local NTFS drives use pinned directory handles. Direct access to .env and .env.* (except .env.example) requires an explicit request naming the file and fresh approval per call, including in Full Control. Broad scans omit these protected files. Live programs can still load files independently. Writes and batches retain the session’s approval policy, revision checks, per-target leases, recovery records and undo tracking. |
| Ordinary `execute_command` | Runs `cmd.exe` (default), `powershell.exe` (UTF-8 `-EncodedCommand`), `pwsh.exe` (if installed on PATH), or direct `argv` in the live workspace with a curated OS/toolchain environment allowlist plus secret-pattern stripping (`AWS_*`, `GH_*`, `GITHUB_*`, SSH agent vars, `*_TOKEN`, `*_KEY`, `*_SECRET`, `*_PAT`, `*_PASSWORD`, `*_PASSPHRASE`). Reports `elapsed_ms` and validates `timeout_seconds` in `1..=600` (default 240, returning `invalid_timeout` outside that range). |
| Proposals and planning | Proposals return unapplied diffs. Plan mode exposes file and Git inspection without shell or file mutations. |
| Background processes & HTTP | `bg_process` manages session-scoped Job/ConPTY background processes (`start`/`list`/`logs`/`write`/`stop`/`port_owner`) across tool calls and turns (unknown session IDs return `not_found` naming the ID); `wait_for` waits on TCP ports, HTTP health endpoints, or sleep and returns a structured `{kind, session_id, exited: true, exit_code, logs, ready/waited: false}` result if a watched session exits early; `http_request` sends HTTP/HTTPS requests without shell quoting. |
| Search and Git | `search` uses the in-process Rust walker (default cap 100 matches, validates regex before path exclusion, skips build directories and lockfiles unless `include_excluded` / `include_lockfiles` is set, and returns `path_excluded` for excluded or gitignored roots). Git tools (`git_status` and `git_diff`) use live read-only inspection with optional Git locks disabled, accept `path` (directory) or `file` (exact local file; missing visible files return `not_found`), and keep staged, unstaged, and untracked changes separate. |

Host commands, background processes, and HTTP requests require the shell grant. Per-operation approval is the default for write-capable operations. The desktop’s Full Control mode permits automatic execution. Command modes use Job Objects for descendant cleanup, deadlines, UTF-8/UTF-16LE output decoding, bounded output, and paging/regex search. [Tool contracts and Windows runtimes](phase-2.md)

## Editing and recovery

`read_file` returns a revision derived from file identity, last-write time, and content. `edit_file` and revision-checked `write_file` use an exclusive handle to update the same file. A stale revision, sharing conflict, or invalid target stops the edit before writing. A synced recovery record preserves original bytes before the write. The runner flushes the result or rolls back through the same handle. Incomplete recovery leaves a record for manual review.

Revisionless `write_file` only creates an absent destination. `propose_edit` and revision-checked `write_file` with `propose: true` return diffs for review. `delete_file` checks the revision and can restore the last deleted file in the same run once its name is free (returning `destination_exists` if a target already exists). `batch_file_ops` reports per-file outcomes plus aggregate `status` (`applied`, `partial`, `unchanged`, or `failed`) and counts. Tool diffs describe the operation’s own changes. Git status and diff describe the wider workspace. [Manual edit recovery](phase-2.md#manual-recovery)

## Sessions and desktop projection

SQLite stores the event journal, branch heads, approvals, tool execution claims, and result artifacts. An approval belongs to a specific operation and can be claimed once. Recovery distinguishes recorded outcomes from uncertain execution. Branches share an earlier conversation prefix. File changes follow the workspace state independently of chat branching.

The service hands off a journal snapshot, active preview bytes, and a cursor to the desktop. The live feed continues from that position. The desktop deduplicates committed events and replaces a streamed preview with the committed message. Indexed history ranges support paging and a bounded transcript window. Large tool results remain accessible by reference. The desktop Context panel shows cache hit rate, an adaptively bucketed timeline (up to 48 bars with outlier-resistant scaling), linked category hover across tiles, bars, and session rows, and clickable tool schema inspection populated on demand from live definitions (without bloating SQLite). [Durable sessions](phase-3.md) · [Desktop history and recovery](phase-4.md#replay-and-recovery)

## Engineering constraints

Keep the engine independent of GPUI and SQLite through provider, tool, and session interfaces. Treat authentication, authorization, transport, and rendering as separate responsibilities. Use deterministic provider fixtures and native tests for platform-specific paths. See [engineering rules](../AGENTS.md) for strict checks and paired performance measurements. [Verification and release criteria](phases.md)
