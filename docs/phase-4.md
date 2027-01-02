# Phase 4 · Desktop and service

[All phases](phases.md) · [Architecture](architecture.md)

For the per-user Windows installer, upgrades, and troubleshooting, see [Phase 5](phase-5.md).

## Start the desktop

The GPUI desktop embeds the runtime on all three platforms. See [macOS and Ubuntu builds](../README.md#macos-and-ubuntu) or follow the [Windows build setup](phase-0.md) and run the following in PowerShell.

~~~powershell
cargo build --locked -p optimal-desktop
.\target\debug\optimal-desktop.exe
~~~

On Windows the desktop opens `%LOCALAPPDATA%\Optimal\sessions.sqlite` and hosts the service in the same process. Use `--data-dir` for a separate profile. Open the [automation dashboard](automation.md) to manage scripts and schedules.

Choose **New** to set a workspace directory, session name and model. Use **Models and providers** to select a provider and configure its credentials. Choose the [permission mode](../README.md#session-permissions) for this conversation. Approve individual operations in the Activity pane. Click **Inspect output** on a tool result to view captured output, exit status and diffs. [Provider setup](phase-1.md#connect-a-model-provider)

Tool results with captured file changes put collapsed diff cards in the conversation. Open a file to see old and new line numbers and highlighted changes. **Copy file patch** copies that file’s captured patch. Proposed edits and staged and unstaged Git changes have separate labels. **Show more files** loads the next group of cards. The Activity pane uses the same diff viewer and also shows Git status and command output.

The composer shows **Reasoning** when the selected model advertises reasoning controls. **Auto** follows the model default. Choose an advertised effort, or choose **Off** when the model allows it. Models with a fixed setting show that setting beside the model picker. The chat remembers the selection, and changing models resets it to **Auto**. Continuing a suspended run uses the saved setting for that run. [OpenRouter reasoning guide](https://openrouter.ai/docs/guides/best-practices/reasoning-tokens)

After a qualifying run finishes in the active session of a focused window with an empty composer, Optimal requests one transient next-prompt suggestion from the session's model and provider. The suggestion appears as single-line muted ghost text with a **Tab to accept · Esc to dismiss** hint. Press **Tab** to insert it into the draft as one undo step (it is never sent automatically); typing, **Escape**, switching sessions or models, losing window focus, or starting a new run dismisses it and cancels any in-flight request. Turn the feature off from the **Next-prompt suggestions** toggle in the composer model popover footer (`preferences.json` in the profile directory). See [next-prompt suggestions](design/next-prompt-suggestions.md).

In Plan mode, the project workspace stays strictly read-only even in Full control, while the composer keeps showing the session's selected permission picker (such as **Full control** or **Read only**) across both Plan and Execute modes instead of replacing it with a blue **Read only** badge. Disposable files and exploratory tests use the isolated per-session `plan-scratch/` directory inside the profile data directory via `plan_scratch_write`, `plan_scratch_read`, `plan_scratch_list`, and `plan_scratch_run`. All four `plan_scratch_*` tools (including `plan_scratch_run`) are auto-allowed without a manual approval prompt across all permission modes (the legacy approval notice remains intact for older saved pending approvals). Deleting a session removes its scratch folder.

User prompt bubbles show icon-only **Revert to this message** and **Copy prompt** buttons with tooltips and accessibility labels. Clicking **Revert to this message** checks whether that turn or any later turn on the current branch has un-undone workspace file changes; if none exist, it rewinds the branch in place immediately without a confirmation dialog. If files are affected or external conflicts exist, a dialog lists the affected files and conflicts with **Cancel**, **Revert conversation only**, and **Revert & undo files** (disabled on conflicts). After rewinding, the transcript reloads cleanly and the reverted message's plain text is restored to the composer draft.

| Shortcut | Action |
|---|---|
| Enter | Send a prompt or steer the active run |
| Shift+Enter | Insert a new line |
| Esc three times within 1.5 seconds | Stop the active run. During [Computer Use](phase-2.md#computer-use), stop the run controlling the desktop even if another chat is selected. |
| Ctrl+R | Retry the latest user prompt |
| Ctrl+Shift+R | Continue an interrupted run or suspended approval |
| Ctrl+L | Focus the prompt |
| Ctrl+K | Open or close settings |
| Ctrl+N | Set up a new session |

## Terminal and context

In an idle conversation, type `/compact` to summarize earlier turns before the automatic threshold. Clear attachments and shared tabs first. The command reports whether enough history could be shortened. While the summary model runs, a single **Compacting context** indicator appears above the composer. Stop cancels the run. Earlier messages stay available in history.

Open the terminal from the toolbar or with Ctrl + backtick. The interactive shell uses ConPTY on Windows and a PTY on Unix. It runs independently of the agent tool policy. Switching shells starts a new terminal session.

Open **Context** to inspect token usage and cache activity. Expand any category under **Session** or **Setup & rules**, then select an entry to read it. Use the arrows to move within that category. Each session category lists up to eight leading contributors. Text previews show up to 16 KiB per entry. Images and opaque provider continuation data have descriptive labels. Older sessions may show a matching current built-in instruction or only the saved name and token count. Raw JSON and exported summaries omit instruction and session preview bodies. Reopen Context to load a new snapshot.

The transcript shows **Thinking** during reasoning and **Thought (12s)** after completion. The time measures streamed reasoning from its first delta until answer text, a tool call or stream completion. Entries without timing data show **Thought**. See [typography and streaming](typography.md#rendering-and-streaming) for the incremental Markdown path.

## Replay and recovery

The desktop opens a conversation with up to 30 recent messages and the current run state. Set `OPTIMAL_HISTORY_PAGE_SIZE` to an integer from 10 to 100 to change the batch size. Scrolling up within 300 px of the top fetches older messages and preserves the visible anchor. The desktop virtualizes variable-height rows, including expanded tool activity, and keeps a bounded message window. Scrolling down reloads evicted newer pages. **Scroll to bottom** opens the latest messages directly when needed.

The service uses the journal sequence as the history cursor and an index that follows branch ancestry. The live feed starts at the same journal mark as the initial snapshot. It streams previews by message ID and byte offset and sends commits independently of history requests. The desktop keeps the last two inactive history windows and restores a saved reading position after eviction when possible. Archived tool output can be reopened from its row, and the latest saved patch remains in the Activity pane. In a fork, inherited messages remain visible and approval controls belong to the branch that owns the operation.

Archived patch results keep the first 32 file headers in the history page. Expanding a card or choosing **Show more files** retrieves the captured patch for that event on demand.

The service migrates older profiles to [schema version 15](phase-3.md) and builds missing history indexes. Very large histories can extend that first startup. A page can contain fewer messages when it reaches the transport budget. Individual records exceeding the desktop IPC limit receive a display notice and stay in the journal.

Active [subagents](phase-2.md#subagents) appear above the composer with their name, model, current state or tool, and an individual **Stop** button. A child approval card names the requester and shows the exact tool arguments. Reconnecting restores live workers and pending decisions. The transcript labels automatic reports separately from your prompts. A report received through an explicit wait appears in that tool's result.

## Offline verification

Run tests with the desktop feature enabled.

~~~powershell
cargo test -p optimal-runtime --locked --features desktop --all-targets -- --test-threads=1
~~~

Run the desktop with `--data-dir <empty-directory> --service-smoke`. For the long history check, set `OPTIMAL_PHASE4_NATIVE_HISTORY` to a new `sessions.sqlite` in a scratch directory, run `cargo test -p optimal-runtime --locked --features desktop native_history_fixture`, then run the desktop with `--data-dir <scratch-directory> --stress-smoke`. Never point smoke tests at a real user profile.

Run the history benchmark with `cargo test -p optimal-runtime --locked --features desktop --lib benchmark_desktop_history_open -- --ignored --nocapture`. It compares the legacy recursive replay and the indexed snapshot on the same databases and reports opening time, query time, and encoded payload sizes.

Use the following cases to verify the embedded service and desktop together.

| Check | Evidence |
|---|---|
| Desktop feed | Clients reconnect mid-response and after a committed answer whose delivery was interrupted. Restored text, message IDs and order match an uninterrupted client. |
| Replay handoff | A commit while the initial replay is backpressured arrives in the next journal range. Duplicate durable events and overlapping preview bytes are discarded. |
| Process recovery | Interrupting the desktop process during an active preview leaves an interrupted run and no partial committed response. |
| Approval | Reopened clients recover pending approval IDs. Two competing replies produce one durable decision, and subscribers see the same result. |
| Session and run controls | Tests verify schema migration, branch history, steering, cancellation and retry through the service. |
| Large history | The new history tests traverse sessions of 10, 100, 1,000, and 10,000 messages in both directions. They verify index use, fork ancestry, migration, archived tool detail, and the full model history. |

## Historical Windows benchmark results

The SQLite benchmark uses identical in-memory fixtures with text, Markdown, fenced code, reasoning, and tool receipts. Five runs compare recursive replay in 16-event chunks with a 30-message indexed seek. Opening includes the queries and JSON decoding. Peak memory is the Python heap during decoding.

| Messages | Replay opening median / p95 | Indexed opening median / p95 | Replay → indexed query median | Replay → indexed peak decode memory |
|---:|---:|---:|---:|---:|
| 10 | 0.09 / 0.28 ms | 0.10 / 0.22 ms | 0.04 → 0.02 ms | 0.02 → 0.02 MiB |
| 100 | 6.21 / 6.59 ms | 1.35 / 1.63 ms | 3.55 → 0.27 ms | 0.59 → 0.34 MiB |
| 1,000 | 152.99 / 162.02 ms | 0.77 / 0.96 ms | 133.95 → 0.09 ms | 5.54 → 0.23 MiB |
| 10,000 | 22,350.64 / 23,395.82 ms | 0.97 / 1.28 ms | 22,042.72 → 0.11 ms | 54.98 → 0.34 MiB |

The Rust benchmark includes the SQLite worker and desktop protocol encoding and decoding. Seven Windows debug-build runs gave these results.

| Messages | Replay opening median / p95 | Indexed opening median / p95 | Older page median / p95 | Replay → indexed bytes across the wire |
|---:|---:|---:|---:|---:|
| 10 | 1.85 / 11.65 ms | 2.09 / 5.25 ms | — | 7,962 → 7,719 |
| 100 | 68.92 / 75.83 ms | 18.73 / 20.15 ms | 8.46 / 8.62 ms | 536,229 → 175,860 |
| 1,000 | 1,034.00 / 1,117.68 ms | 14.88 / 15.45 ms | 8.71 / 8.88 ms | 5,340,161 → 121,797 |
| 10,000 | 80,075.64 / 82,628.56 ms | 48.74 / 65.63 ms | 12.20 / 12.78 ms | 53,886,094 → 176,051 |

Both benchmarks measure the history-loading path. Model generation can still load the complete journal into its own context store.

In the native Windows smoke with 10,000 seeded messages, the desktop opened the first 30 in 590 ms. After prepending a page, GPUI constructed 12 rows from the 60 loaded messages and measured 0 px of anchor drift. The scroll to the stable page took 243 ms, and a warm tab switch restored the anchor in 2.32 ms. The desktop process peaked at 130.20 MiB of sampled working set while the smoke paged and streamed a response.

## Implementation files

- SQLite migration, keyset queries, and branch lifecycle. [SQLite store](../crates/runtime/src/storage/sqlite.rs), [history index](../crates/runtime/src/storage/sqlite/migrations/history.sql), [history queries](../crates/runtime/src/storage/sqlite/history.rs), [session feed](../crates/runtime/src/storage/sqlite/feed.rs)
- Initial snapshots, history requests, and live delivery. [Service](../crates/runtime/src/service/mod.rs), [desktop protocol](../crates/runtime/src/protocol/desktop.rs)
- History windows, scroll anchors, tab retention, and rendering. [History controller](../apps/desktop/src/features/history/mod.rs), [desktop controller](../apps/desktop/src/app/mod.rs), [sessions](../apps/desktop/src/features/sessions/mod.rs), [scrolling](../apps/desktop/src/components/scroll.rs), [transcript view](../apps/desktop/src/layout/shell.rs), [Markdown](../apps/desktop/src/rendering/markdown.rs), [code panels](../apps/desktop/src/rendering/code.rs)
- Storage and feed regressions, fixture seeding, and benchmarks. [History tests](../crates/runtime/src/storage/sqlite/history/tests/mod.rs), [service tests](../crates/runtime/src/service/tests/mod.rs)
