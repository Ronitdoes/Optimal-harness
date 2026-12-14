# OPTIMAL architecture

OPTIMAL is a local-first coding agent. A Rust engine runs behind a Windows GPUI desktop and a command-line harness. Use the [development phases](phases.md) for the roadmap, build commands, and verification.

## Components and data flow

| Package | Responsibility |
|---|---|
| [optimal-core](../crates/core/src/) | Agent loop, model and tool contracts, planning, questions, memory sessions and presentation data. |
| [optimal-providers](../crates/providers/src/) | Provider catalog, credentials, request routing, streaming and operations. |
| [optimal-workspace](../crates/workspace/src/) | Windows filesystem grants, execution, inspection, changes and recovery. |
| [optimal-runtime](../crates/runtime/src/) | SQLite persistence, IPC protocol, service lifecycle and coordination. |
| [optimal-cli](../apps/cli/src/) | Commands, probes, headless harness and service entry point. |
| [optimal-desktop](../apps/desktop/src/) | Windows GPUI application, features, layout and rendering. |

Core is independent of the other packages. Providers and workspace depend only on core. Runtime coordinates these libraries and owns the shared database and protocol types. Both apps can use the libraries directly. Keep application dependencies out of libraries. Use the [integration tests](../tests/integration/) for scenarios crossing these boundaries.

The desktop uses a per-user Windows named pipe and can launch the sibling service binary. The CLI can also run the engine with an in-memory session or its own SQLite session. The protocol has a Unix socket transport for headless use. The desktop and workspace backend are Windows features. [Build and run the desktop](phase-4.md#start-the-desktop)

## Agent and provider

The engine assembles a request from the task, steering, session history, model capabilities, and tool schemas. Provider transports select the route and translate streamed responses into model events. The engine checks the finish reason and validates the complete tool-call batch before authorization. Windows builds can use Credential Manager or environment credentials. [Provider setup](phase-1.md#connect-a-model-provider)

Independent read-only tools can run together. Mutating operations acquire a workspace lease keyed to the resolved NTFS directory identity. The lease survives process cleanup until run termination. The engine limits tool calls, model turns, output, elapsed time, and context size, and defers a text-only final answer up to a bounded number of reminders while the current run still has open tasks. Compaction reduces model context while preserving durable history and the current task’s original instructions. [Headless harness](phase-1.md)

## Workspace and command boundaries

| Surface | Access model |
|---|---|
| File tools | Relative paths in the granted workspace. Pinned NTFS handles and built-in exclusions protect paths. Writes require the write grant and follow the configured approval policy. `batch_file_ops` executes multiple revision-checked writes/edits/deletes under one approval. |
| Ordinary `execute_command` | Runs `cmd.exe` (default), `powershell.exe` (UTF-8 `-EncodedCommand`), or direct `argv` in the live workspace with a curated OS/toolchain environment allowlist plus secret-pattern stripping (`AWS_*`, `GH_*`, `GITHUB_*`, SSH agent vars, `*_TOKEN`, `*_KEY`, `*_SECRET`, `*_PAT`, `*_PASSWORD`, `*_PASSPHRASE`). Reports `elapsed_ms` and configurable `timeout_seconds`. |
| Proposal testing | `apply_patch` and `execute_command` with `use_preview: true` overlay the latest proposal in a private temporary copy of the scoped workspace directory (omitting protected paths and `.git`), rechecking the source revision and leaving live files untouched. `inspect_command` marks copied files read-only. |
| Background processes & HTTP | `bg_process` manages session-scoped Job/ConPTY background processes (`start`/`list`/`logs`/`write`/`stop`/`port_owner`) across tool calls and turns; `wait_for` waits on TCP ports, HTTP health endpoints, or sleep with early exit if a watched session dies; `http_request` sends HTTP/HTTPS requests without shell quoting. |
| Search and Git | `search` uses the in-process Rust walker (default cap 100 matches, skips build directories and lockfiles unless `include_excluded` / `include_lockfiles` is set). Git tools use a sanitized temporary copy and allowlisted Git config, keeping staged, unstaged, and untracked changes separate. |

Host commands, background processes, and HTTP requests require the shell grant. Per-operation approval is the default for write-capable operations. The desktop’s Full Control mode permits automatic execution. Protected paths apply to file tools and temporary copies. Command modes use Job Objects for descendant cleanup, deadlines, UTF-8/UTF-16LE output decoding, bounded output, and paging/regex search. [Tool contracts and Windows runtimes](phase-2.md)

## Editing and recovery

`read_file` returns a revision derived from file identity, last-write time, and content. `edit_file` and revision-checked `write_file` use an exclusive handle to update the same file. A stale revision, sharing conflict, or invalid target stops the edit before writing. A synced recovery record preserves original bytes before the write. The runner flushes the result or rolls back through the same handle. Incomplete recovery leaves a record for manual review.

Revisionless `write_file` only creates an absent destination. `propose_edit` and revision-checked `write_file` with `propose: true` return diffs for review. `delete_file` checks the revision and can restore the last deleted file in the same run once its name is free. Tool diffs describe the operation’s own changes. Git status and diff describe the wider workspace. [Manual edit recovery](phase-2.md#manual-recovery)

## Sessions and desktop projection

SQLite stores the event journal, branch heads, approvals, tool execution claims, and result artifacts. An approval belongs to a specific operation and can be claimed once. Recovery distinguishes recorded outcomes from uncertain execution. Branches share an earlier conversation prefix. File changes follow the workspace state independently of chat branching.

The service hands off a journal snapshot, active preview bytes, and a cursor to the desktop. The live feed continues from that position. The desktop deduplicates committed events and replaces a streamed preview with the committed message. Indexed history ranges support paging and a bounded transcript window. Large tool results remain accessible by reference. [Durable sessions](phase-3.md) · [Desktop history and recovery](phase-4.md#replay-and-recovery)

## Engineering constraints

Keep the engine independent of GPUI and SQLite through provider, tool, and session interfaces. Treat authentication, authorization, transport, and rendering as separate responsibilities. Use deterministic provider and Windows fixtures to qualify the runtime before expanding platform or extension support. [Verification and release criteria](phases.md)
