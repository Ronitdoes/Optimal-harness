# OPTIMAL architecture

OPTIMAL is a local-first coding agent. A Rust engine runs behind a Windows GPUI desktop and a command-line harness. Use the [development phases](phases.md) for the roadmap, build commands, and verification.

## Components and data flow

| Component | Responsibility |
|---|---|
| `src/agent.rs` and `src/agent/` | Run the agent loop, assemble context, validate tool calls, schedule work, and handle steering and cancellation. |
| `src/model.rs` and `src/providers/` | Define the provider interface, resolve catalog routes, and translate streamed responses into engine events. |
| `src/workspace.rs` and `src/workspace/` | Apply workspace grants, execute tools, manage file revisions and recovery, and capture command output. |
| `src/session/` | Provide in-memory and SQLite session stores. Persist runs, branches, tool decisions, outcomes, and history. |
| `src/service.rs` and `src/protocol/desktop.rs` | Serve versioned local IPC, coordinate active branches, and deliver history and live events. |
| `src/main.rs` and `src/bin/desktop_ui/` | Expose the CLI and desktop flows. Both use the shared engine and tool contracts. |

The desktop uses a per-user Windows named pipe and can launch the sibling service binary. The CLI can also run the engine with an in-memory session or its own SQLite session. The protocol has a Unix socket transport for headless use. The desktop and workspace backend are Windows features. [Build and run the desktop](phase-4.md#start-the-desktop)

## Agent and provider

The engine assembles a request from the task, steering, session history, model capabilities, and tool schemas. Provider transports select the route and translate streamed responses into model events. The engine checks the finish reason and validates the complete tool-call batch before authorization. Windows builds can use Credential Manager or environment credentials. [Provider setup](phase-1.md#connect-a-model-provider)

Independent read-only tools can run together. Mutating operations acquire a workspace lease keyed to the resolved NTFS directory identity. The lease survives process cleanup until run termination. The engine limits tool calls, model turns, output, elapsed time, and context size, and defers a text-only final answer up to a bounded number of reminders while the current run still has open tasks. Compaction reduces model context while preserving durable history and the current task’s original instructions. [Headless harness](phase-1.md)

## Workspace and command boundaries

| Surface | Access model |
|---|---|
| File tools | Relative paths in the granted workspace. Pinned NTFS handles and built-in exclusions protect paths. Writes require the write grant and follow the configured approval policy. |
| Ordinary `execute_command` | `cmd.exe` in the live workspace with an inherited environment filtered by variable name. The filter drops provider credentials, `AWS_*`, `GH_*`, `GITHUB_*`, SSH agent variables, and names ending in `_TOKEN`, `_KEY`, `_SECRET`, `_PAT`, `_PASSWORD`, or `_PASSPHRASE`. Variables with other names may contain sensitive data. Commands can write live files and reach other paths allowed by the Windows account. |
| Proposal testing | `apply_patch` and `execute_command` with `use_preview: true` overlay the latest proposal in an AppContainer copy. The runner rechecks the source revision. |
| Search and Git | Direct scoped search uses the built-in walker. Subprocess-backed search and Git use isolated views. Git uses sanitized metadata and keeps staged, unstaged, and untracked changes separate. |

Host commands require the shell grant. Per-operation approval is the default for write-capable operations. The desktop’s Full Control mode permits automatic execution. Protected paths apply to file tools and isolated views. Host shell access follows the Windows account’s permissions. Both command modes use Job Objects for descendant cleanup, deadlines, bounded output, and paging. [Tool contracts and Windows runtimes](phase-2.md)

## Editing and recovery

`read_file` returns a revision derived from file identity, last-write time, and content. `edit_file` and revision-checked `write_file` use an exclusive handle to update the same file. A stale revision, sharing conflict, or invalid target stops the edit before writing. A synced recovery record preserves original bytes before the write. The runner flushes the result or rolls back through the same handle. Incomplete recovery leaves a record for manual review.

Revisionless `write_file` only creates an absent destination. `propose_edit` and revision-checked `write_file` with `propose: true` return diffs for review. `delete_file` checks the revision and can restore the last deleted file in the same run once its name is free. Tool diffs describe the operation’s own changes. Git status and diff describe the wider workspace. [Manual edit recovery](phase-2.md#manual-recovery)

## Sessions and desktop projection

SQLite stores the event journal, branch heads, approvals, tool execution claims, and result artifacts. An approval belongs to a specific operation and can be claimed once. Recovery distinguishes recorded outcomes from uncertain execution. Branches share an earlier conversation prefix. File changes follow the workspace state independently of chat branching.

The service hands off a journal snapshot, active preview bytes, and a cursor to the desktop. The live feed continues from that position. The desktop deduplicates committed events and replaces a streamed preview with the committed message. Indexed history ranges support paging and a bounded transcript window. Large tool results remain accessible by reference. [Durable sessions](phase-3.md) · [Desktop history and recovery](phase-4.md#replay-and-recovery)

## Engineering constraints

Keep the engine independent of GPUI and SQLite through provider, tool, and session interfaces. Treat authentication, authorization, transport, and rendering as separate responsibilities. Use deterministic provider and Windows fixtures to qualify the runtime before expanding platform or extension support. [Verification and release criteria](phases.md)
