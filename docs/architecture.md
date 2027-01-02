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

### Skills and MCP

The runtime [extension index](../crates/runtime/src/service/extensions/) reads built-in, project and profile skills on a worker at task start. It exposes only descriptions until the main agent requests a skill. The desktop uses the same discovery code for its local pickers. The profile alone supplies custom MCP endpoints. The core validates each call against the offered definition and asks the registry to check the selected skill or server and any previously listed tool schema before binding a batch.

MCP discovery and calls use the existing journal, approvals and cancellation path. The approval scope includes a digest of the server configuration. Dispatch checks the configuration again before connecting. The runtime owns each protocol exchange. Workspace owns local process launch, workspace leases and cleanup on Windows and Unix. See [skills](phase-2.md#skills) and [MCP servers](phase-2.md#mcp-servers).

The main agent can select the [computer-use skill](../crates/runtime/src/service/extensions/computer_use/SKILL.md) from a natural-language request. The [bundled driver](../crates/runtime/src/service/extensions/bundled.rs) uses local MCP internally. Its manifest digest binds both the catalog and the approval scope. After approval, the runtime verifies the packaged files in a private working directory and launches the absolute executable. The project tracker retains its normal lease. In chats without a project a temporary tracker controls only the driver directory. No workspace tools or configured servers become available through that tracker.

The [runtime controller](../crates/runtime/src/service/extensions/computer_use/mod.rs) adds `open_app` to the Computer Use catalog. The [platform launcher](../crates/workspace/src/desktop_app/) asks Windows Apps, macOS Launch Services or Linux GIO to open an installed application after authorization. The app belongs to the user. The controller closes any old observation before launch and requires a fresh observation before input. Custom drivers cannot replace this host operation.

The [desktop driver adapter](../crates/runtime/src/service/extensions/computer_use/driver/) owns a bounded catalog and one local connection across consecutive desktop operations. It stores the last projected view for change reporting. A separate single-use observation binds the process, window, UI revision, control tokens and optional temporary image. The adapter checks [session availability](../crates/workspace/src/desktop_app/availability.rs), re-reads the target before background dispatch and compares the result with a readback. It keeps driver settings, raw element tokens and verification reads out of the model’s tool surface.

The bundled skill supplies the tool catalog. Later turns can reuse a catalog with a matching driver identity, while window observations expire with the controller. Core accepts up to eight distinct calls to the driver in one batch. Only inspections may follow the first call. The journal records each decision and retires pending desktop operations on restart. Interactive Full control can authorize the bundled driver automatically. Configured servers and automation retain desktop approval. The controller acquires exclusive access and waits for the [control indicator](../apps/desktop/src/services/computer_control/) before operating the desktop. The driver draws its own agent cursor. Optimal owns the stop shortcut and cancellation token. Ending the run or switching tools releases the indicator. See [computer use](phase-2.md#computer-use).

### Managed browser

The desktop owns a manually opened [browser](phase-2.md#managed-browser) independently of chat sessions. Selecting **Give tab to agent** binds the next submission to the current tab and URL. The browser worker validates the selection at handoff. This run can use that tab and any tabs it creates.

For an agent-started browser, the live conversation branch owns the browser and each eligible interactive run gets a separate handle. The first authorized browser call starts the worker or requests control of a retained tab. Completion or cancellation revokes the handle and site permissions, invalidates element references and returns control to the user. Tab IDs and URLs kept in memory distinguish task tabs from private tabs on the next handoff. Closing the browser, deleting the branch or shutting down ends the session.

The runtime adds the core browser definitions only to the authorized run’s root agent. A batch can contain up to eight browser calls. Only new tabs and observations may follow the first call. Browser and Computer Use batches run serially with individual approvals, claims and receipts. A failure or unverified result stops later dispatches.

Workspace manages up to four live browser workers. When all four slots are occupied and another conversation or browser action needs a slot, Optimal automatically suspends the least recently used idle conversation browser (no active run handle and not attached or restoring), saves its open tabs, active tab and retained task-tab URL map, shuts down its worker process and releases its slot and saved profile lease. Active runs, non-conversation runs and manually opened standalone browsers are never suspended; if all four slots are held by active runs or non-suspendable browsers, launching returns a busy limit error without interrupting any run. Returning to a suspended chat (or running a follow-up browser step in it) restores all saved tabs asynchronously with their original logical tab IDs while keeping retained-tab ownership intact. One live worker can use the saved profile at a time; other workers use temporary profiles and the same choice of CEF sidecar or Chromium debugging pipe. The [GPUI pane](../apps/desktop/src/features/browser/) subscribes to the active tab’s latest frame and decodes it off the UI thread. Those frames stay out of the journal and model context. A separate requested screenshot travels in memory as a transient image on the next vision request.

The browser worker serializes agent steps with desktop input. Each handoff invalidates element references. The core waits at turn boundaries during manual control, subject to run cancellation and time limits. Returning control requires another observation before acting. Recovery retires outstanding browser approvals and never restores an interactive browser.

### Subagents

The [core contract](../crates/core/src/subagent.rs) validates each control before the batch can dispatch. The [runtime](../crates/runtime/src/service/subagents/) owns named workers, queues, routing and cancellation. Each worker runs the same agent loop in its own SQLite branch, using the parent workspace, grants and edit tracker. Only the root releases workspace resources after workers exit. The model receives [bounded reports](phase-2.md#subagents) separately from direct user instructions. Desktop snapshots include live child activity and approval details.

### Plan mode

Plan mode filters tools before prompting and enforces read-only access at dispatch, even in a full-control session. The agent can inspect files and Git, show investigation tasks, ask questions, and answer informational requests. Shell, network, background processes and file mutations are unavailable. A change request ends with a structured plan awaiting approval and a brief chat summary. Drafts stay unfinished. Revisions carry forward the original request and prior plan. Approving starts an implementation run with a separate execution task list and the session's usual permissions.

### Automatic context compaction

The agent [selects a conversation window](../crates/core/src/agent/context/compactor.rs) at 80% of the input space left after reserving output, instructions and tool schemas. The target after compaction is 20% of usable input. Up to four recent turns share 40% of the conversation portion of that target. The active task's user messages and latest tool batch can require more space. A provider overflow triggers an earlier, smaller retry.

Automatic compaction and the desktop `/compact` command use the same checkpoint writer. Manual compaction bypasses the 80% trigger and still requires a smaller prompt. It finishes without requesting a normal answer or a follow-up suggestion.

The first checkpoint can skip inference when completed turns contain only text and successful, complete file reads, file listings or browser observations. All conversation text, arguments and receipts must fit, and the model must be able to retrieve the original results. The current task stays outside this shortcut.

For plain text on a supported direct Anthropic Messages route, the first checkpoint can use [on-demand compaction](https://platform.claude.com/docs/en/build-with-claude/compaction-on-demand). This path skips overflow recovery, active tasks with open items, prior checkpoints and conversations containing tool calls, images or thinking blocks. The provider adapter checks the terminal reason, model and signed block. A fitting block is saved with its model and provider binding. Only the matching direct route replays the signature. Other routes receive the summary as historical text. If the block is unavailable or too large, the regular writer uses the remaining time.

Otherwise the active model writes notes for newly archived turns and folds the preceding ledger into a short history. For a single chunk of plain text on a loopback chat provider, the writer can reuse the conversation prefix if it fits and costs at most twice the standalone estimate. It disables tool choice when preserving tool definitions. Other requests send a separate prompt with bounded argument and result excerpts. The writer never dispatches tools.

Each attempt records usage when available. The output allowance grows with record count and stays within 4,096 tokens and the model budget. Up to eight chunks share 45 seconds of inference time, subject to the earlier run deadline. Each chunk allows one corrective request. Grouped IDs can share a note. If valid notes omit records, the follow-up requests just those records. Partial notes survive a failed repair. Unsupported rules and uncertain tool outcomes carry verification warnings. Small budgets, unavailable models and writer timeouts use local excerpts and observed tool outcomes. Cancellation and run expiry stop preparation before checkpoint commit.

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
