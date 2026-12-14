# Phase 4 · Desktop and service

[All phases](phases.md) · [Architecture](architecture.md)

For the per-user Windows installer, upgrades, and troubleshooting, see [Phase 5](phase-5.md).

## Start the desktop

Build the Windows GPUI client and headless service with the [Phase 0 Windows build setup](phase-0.md).

~~~powershell
cargo build --locked -p optimal-cli -p optimal-desktop --features optimal-cli/service --bins
.\target\debug\optimal-desktop.exe
~~~

The desktop connects to an existing default service or starts the sibling `optimal.exe` in the background. The default database is `%LOCALAPPDATA%\Optimal\sessions.sqlite`. Startup status appears in the desktop with the location of `service.log`. Click **Refresh** to reconnect after a slow startup or to retry after fixing a failure.

Ordinary shell commands use the running service’s Windows environment. When `PATH` changes, close the desktop windows, run `optimal.exe service-stop`, and start the desktop from a terminal with the updated environment. [Installed Windows runtimes](phase-2.md#installed-windows-runtimes)

To run a service in its own terminal with a separate database, give both commands the same instance name.

~~~powershell
.\target\debug\optimal.exe serve .\target\manual.sqlite --instance manual
.\target\debug\optimal-desktop.exe --instance manual
~~~

Run the desktop command in a second terminal. An explicit instance uses that running service. Add `--data-dir <directory>` to the desktop command if you want it to manage an isolated service and database there.

Choose **New** to set a workspace directory, session name, model and any protected paths. Use **Models and providers** to select a provider and save its key to Windows Credential Manager. Enable the workspace write or shell grant when the session needs it. Approve individual operations in the Activity pane. Click **Inspect output** on a tool result to view captured output, exit status and diffs. [Provider setup](phase-1.md#connect-a-model-provider)

Tool results with captured file changes put collapsed diff cards in the conversation. Open a file to see old and new line numbers and highlighted changes. **Copy file patch** copies that file’s captured patch. Proposed edits and staged and unstaged Git changes have separate labels. **Show more files** loads the next group of cards. The Activity pane uses the same diff viewer and also shows Git status and command output.

The composer shows **Reasoning** when the selected model advertises reasoning controls. **Auto** follows the model default. Choose an advertised effort, or choose **Off** when the model allows it. Models with a fixed setting show that setting beside the model picker. The chat remembers the selection, and changing models resets it to **Auto**. Continuing a suspended run uses the saved setting for that run. [OpenRouter reasoning guide](https://openrouter.ai/docs/guides/best-practices/reasoning-tokens)

Open another window with **New window**. Both windows can select the same session and see the durable approval decision. Use **Fork branch** in settings to create another conversation branch from the selected history. The service stores workspace and session settings in the SQLite database.

| Shortcut | Action |
|---|---|
| Enter | Send a prompt or steer the active run |
| Shift+Enter | Insert a new line |
| Escape | Stop the active run |
| Ctrl+R | Retry the latest user prompt |
| Ctrl+Shift+R | Continue an interrupted run or suspended approval |
| Ctrl+L | Focus the prompt |
| Ctrl+K | Open or close settings |
| Ctrl+N | Set up a new session |

The service uses a versioned per-user Windows named pipe. The protocol also has a Unix-domain socket transport for headless Unix clients. The GPUI desktop and the workspace tool backend are Windows builds. The service tracks active runs by branch. Window connections can close and reconnect while a run continues.

## Replay and recovery

The desktop opens a conversation with up to 30 recent messages and the current run state. Set `OPTIMAL_HISTORY_PAGE_SIZE` to an integer from 10 to 100 to change the batch size. Scrolling up within 300 px of the top fetches older messages and preserves the visible anchor. The desktop virtualizes variable-height rows, including expanded tool activity, and keeps a bounded message window. Scrolling down reloads evicted newer pages. **Scroll to bottom** opens the latest messages directly when needed.

The service uses the journal sequence as the history cursor and an index that follows branch ancestry. The live feed starts at the same journal mark as the initial snapshot. It streams previews by message ID and byte offset and sends commits independently of history requests. The desktop keeps the last two inactive history windows and restores a saved reading position after eviction when possible. Archived tool output can be reopened from its row, and the latest saved patch remains in the Activity pane. In a fork, inherited messages remain visible and approval controls belong to the branch that owns the operation.

Archived patch results keep the first 32 file headers in the history page. Expanding a card or choosing **Show more files** retrieves the captured patch for that event on demand.

Deploy the desktop and service binaries together and restart a separately running service. On first open the service builds the desktop history index alongside the existing journal in a version 3 SQLite migration. Very large histories can extend that first startup. A page can contain fewer messages when it reaches the transport budget. Individual records exceeding the desktop IPC limit receive a display notice and stay in the journal.

## Offline verification

Run tests with the desktop feature enabled.

~~~powershell
cargo test -p optimal-runtime --locked --features desktop --all-targets
~~~

For the native smoke checks, start a fresh offline service with a scratch SQLite path and create a separate empty scratch workspace. Run the desktop commands from the other terminal using the same instance name.

~~~powershell
.\target\debug\optimal.exe serve .\target\phase4-smoke.sqlite --demo --instance phase4
~~~

~~~powershell
.\target\debug\optimal-desktop.exe --instance phase4 --service-smoke
.\target\debug\optimal-desktop.exe --instance phase4 --prepare-approval-smoke '<scratch-workspace>'
.\target\debug\optimal-desktop.exe --instance phase4 --approval-smoke
~~~

The first check renders streamed previews and reads the committed answer. The second closes the desktop while its write approval is pending. The third opens two new GPUI windows, races the decisions and checks that both render the same result. The offline approval fixture may create `optimal-demo.txt` inside the supplied scratch workspace when approval wins.

For the long-history smoke, set `OPTIMAL_PHASE4_NATIVE_HISTORY` to the path of a fresh scratch database and run `cargo test -p optimal-runtime --locked --features desktop native_history_fixture`. Start the offline service on that database and use `--stress-smoke` on the desktop. The fixture seeds 2,200 messages with Markdown, reasoning, and large tool receipts. It also includes a proposed edit, an applied edit, and archived Git changes for checking the diff viewer. Set `OPTIMAL_PHASE4_HISTORY_MESSAGES` to change the fixture size. The smoke scrolls up to load an older page, checks anchor drift and viewport rendering, then streams a response while requesting another page.

Run the history benchmark with `cargo test -p optimal-runtime --locked --features desktop --lib benchmark_desktop_history_open -- --ignored --nocapture`. It compares the legacy recursive replay and the indexed snapshot on the same databases and reports opening time, query time, and encoded payload sizes.

The integration tests and native desktop smoke checks passed on Windows x64.

| Check | Evidence |
|---|---|
| Windows IPC | Clients reconnect mid-response and after a committed answer whose delivery was interrupted. Restored text, message IDs and order match an uninterrupted client. |
| Replay handoff | A commit while the initial replay is backpressured arrives in the next journal range. Duplicate durable events and overlapping preview bytes are discarded. |
| Process recovery | Killing the service during an active preview leaves an interrupted run and no partial committed response. |
| Approval | Reopened clients recover pending approval IDs. Two competing replies produce one durable decision, and both native windows display it. |
| Session and run controls | Tests verify schema migration, branch history, steering, cancellation and retry through the service. |
| Large history | The new history tests traverse sessions of 10, 100, 1,000, and 10,000 messages in both directions. They verify index use, fork ancestry, migration, archived tool detail, and the full model history. |

## History benchmark results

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

### Implementation files

- SQLite migration, keyset queries, and branch lifecycle. [SQLite store](../crates/runtime/src/storage/sqlite.rs), [history index](../crates/runtime/src/storage/sqlite/migrations/history.sql), [history queries](../crates/runtime/src/storage/sqlite/history.rs), [session feed](../crates/runtime/src/storage/sqlite/feed.rs)
- Initial snapshots, history requests, and live delivery. [Service](../crates/runtime/src/service/mod.rs), [desktop protocol](../crates/runtime/src/protocol/desktop.rs)
- History windows, scroll anchors, tab retention, and rendering. [History controller](../apps/desktop/src/features/history/mod.rs), [desktop controller](../apps/desktop/src/app/mod.rs), [sessions](../apps/desktop/src/features/sessions/mod.rs), [scrolling](../apps/desktop/src/components/scroll.rs), [transcript view](../apps/desktop/src/layout/shell.rs), [Markdown](../apps/desktop/src/rendering/markdown.rs), [code panels](../apps/desktop/src/rendering/code.rs)
- Storage and feed regressions, fixture seeding, and benchmarks. [History tests](../crates/runtime/src/storage/sqlite/history/tests/mod.rs), [service tests](../crates/runtime/src/service/tests/mod.rs)
