# Phase 4 desktop and service

## Start the desktop

Build the Windows GPUI client and headless service with the [Phase 0 Windows build setup](phase-0.md).

~~~powershell
cargo build --locked --features desktop --bins
.\target\debug\optimal-desktop.exe
~~~

The desktop connects to an existing default service or starts the sibling `optimal.exe` in the background. The default database is `%LOCALAPPDATA%\Optimal\sessions.sqlite`. A startup failure appears in the desktop with the location of `service.log`. Click **Refresh** to retry after fixing it.

To run a service in its own terminal with a separate database, give both commands the same instance name.

~~~powershell
.\target\debug\optimal.exe serve .\target\manual.sqlite --instance manual
.\target\debug\optimal-desktop.exe --instance manual
~~~

Run the desktop command in a second terminal. An explicit instance uses that running service. Add `--data-dir <directory>` to the desktop command if you want it to manage an isolated service and database there.

Choose **New** to set a workspace directory, session name, model and any protected paths. OpenRouter settings can save a key to Windows Credential Manager and load the model catalog. Enable the workspace write or shell grant when the session needs it. Approve individual operations in the Activity pane. Click **Inspect output** on a tool result to view captured output, exit status and diffs.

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

The service uses a versioned per-user Windows named pipe. The protocol also has a Unix-domain socket transport for headless Unix clients. The GPUI desktop and the workspace tool backend are Windows builds. Each service database has one active agent run. Window connections can close and reconnect while it runs.

## Replay and recovery

Each branch feed pages SQLite events through a captured high-water mark. It then sends the active preview and its byte offset. Later journal events use the same cursor, and live preview updates carry a message ID and byte offset. The client deduplicates durable events by sequence and replaces the preview with the committed message of the same ID. A service restart reconciles interrupted runs from SQLite and clears the transient preview.

The desktop virtualizes conversation rows and batches incoming updates. It keeps full committed conversation text and caps cached tool details at 2 MiB. Archived tool receipts remain available through session replay, and the latest saved patch can be opened from the Activity pane. Within a fork, inherited messages remain visible and approval controls belong to the branch that owns the operation.

## Offline verification

Run tests with the desktop feature enabled.

~~~powershell
cargo test --locked --features desktop --all-targets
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

For the long-history smoke, set `OPTIMAL_PHASE4_NATIVE_HISTORY` to the path of a fresh scratch database and run `cargo test --locked --features desktop native_history_fixture`. Start the offline service on that database and use `--stress-smoke` on the desktop. The fixture seeds 2,200 rows with large tool receipts. The smoke requires the full history, an open tool-output panel and multiple renders during streaming.

The integration tests and native desktop smoke checks passed on Windows x64.

| Check | Evidence |
|---|---|
| Windows IPC | Clients reconnect mid-response and after a committed answer whose delivery was interrupted. Restored text, message IDs and order match an uninterrupted client. |
| Replay handoff | A commit while the initial replay is backpressured arrives in the next journal range. Duplicate durable events and overlapping preview bytes are discarded. |
| Process recovery | Killing the service during an active preview leaves an interrupted run and no partial committed response. |
| Approval | Reopened clients recover pending approval IDs. Two competing replies produce one durable decision, and both native windows display it. |
| Session and run controls | Tests verify schema migration, branch history, steering, cancellation and retry through the service. |
| Large history | The native smoke opens a large tool receipt while streaming against a 2,200-row history. The projection test verifies the output cache bound. |
