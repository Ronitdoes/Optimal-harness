# Desktop automation

Open **Automations** in the left sidebar. The runtime shares the desktop process. The default profile is `%LOCALAPPDATA%\Optimal` on Windows, `$HOME/Library/Application Support/Optimal` on macOS and `$XDG_DATA_HOME/optimal` (normally `$HOME/.local/share/optimal`) on Linux. A profile can be open in only one process at a time.

## Scheduled tasks and background operation

On the **Automations** tab, use **Create scheduled task** or pick a template (**Morning dev brief**, **Risk scan**, **Release brief** or **Documentation sync check**) to save a prompt bound to an existing conversation. Schedules support daily, weekday, weekly, fixed-interval (every N minutes), one-shot idle-time and manual runs. Use the row switch to pause or resume a task, **Run now** to submit it immediately, or the row menu to edit or remove it.

Tasks are stored in `workflows.json` inside the profile directory. Existing interval and manual entries remain compatible. Schedules run while Optimal is running, including when minimized. After a restart, a missed interval or calendar occurrence runs once and advances to the next future time. Idle-time tasks wait until no run is active, execute once and pause themselves. A run uses the target conversation's workspace settings, including Full control if enabled. A busy session can decline a scheduled start. Reopen **Automations** to inspect the last status.

Enable **Keep your computer awake while Optimal is running a chat.** to prevent idle system sleep while a run is active. On Windows Optimal calls `SetThreadExecutionState`; on macOS it runs `caffeinate`; on Linux it uses `systemd-inhibit` when installed. The preference is saved in `preferences.json`.

Automatic approval for built-in Computer Use applies only to runs started interactively in the desktop. Scheduled and API runs still require desktop approval for each computer operation. Scripts cannot steer or answer questions for an active interactive Full control run.

Closing a busy window sends Optimal to the Windows tray or minimizes it on macOS and Linux. Reopen it from the tray, Dock or desktop task switcher to review approvals. Inside **Automations → Local API, backups & diagnostics**, use **Stop background processes** to stop managed jobs, **Disable API and revoke key** to disconnect scripts or **Quit Optimal** to exit. Finish active work first.

## Saved workflows

Switch to **Automations → Workflows** to browse reusable Markdown workflows saved in your profile (`workflows/<id>.md`, visible from every project) or in open projects (`.optimal/workflows/<id>.md`). Each file uses YAML frontmatter (`name`, `description` and optional `arguments`) followed by a prompt body containing `{{argument_name}}` placeholders. Invalid files and symlinks are skipped safely.

Choose **+ Create in chat** to open a new draft pre-filled with the target directory and format so Optimal can help write and save the file. Choose **Run** to fill in any arguments (or review the rendered prompt when **Workflow settings** is set to **Review before run**) and open a new chat draft using normal permissions. Substitution is single-pass and literal; workflow files never grant permissions or execute automatically.

## Desktop actions and advanced requests

Use the embedded service through the desktop or the authenticated API. The standalone chat CLI has been retired. The desktop executable still supports [backup and restore](../README.md#back-up-and-restore-conversations). Expand **Automations → Local API, backups & diagnostics** for backups, recovery, diagnostics, the demo and advanced JSON requests. Backups are new SQLite snapshots in the profile directory. They contain private conversation data and exclude project files.

| Task | Desktop action |
| --- | --- |
| Start or stop the service | Launch or close Optimal. Disable the API and remove schedules first if you want to exit. |
| Provider login, import, model selection | Open Models and providers. Use the key field or Copilot sign-in. |
| Chat and workspace chat | Open a conversation, select a model and set workspace permissions. |
| Provider operations | Use Model operations or a `run_provider_operation` request. |
| Pending approvals, approve or deny | Review in the conversation or use `pending` and `resolve`. |
| Fork, replay, clear credentials | Use the advanced requests below. |
| Event, file, HTTP and SQLite checks | Run diagnostics. |

Examples for the advanced request field, one request at a time. Substitute your session and branch names. Clearing a credential removes it from the operating system’s credential store.

```json
{"type":"list"}
{"type":"fork","key":{"session":"example","branch":"main"},"branch":"experiment"}
{"type":"replay","session":"example","after":0}
{"type":"pending"}
{"type":"clear_credential","provider":"openrouter"}
```

## Local scripts

The API starts disabled. **Enable API and copy key** creates a random key for this launch and shows the local endpoint. Clear clipboard history after storing the key securely. Disabling the API revokes that key. Re-enabling it issues a new key.

**All holders of the current key can read conversations and approve pending workspace operations, including their own.** Only the desktop composer can start [managed browsing](phase-2.md#managed-browser). Only desktop approval cards can authorize a site or approve discovery and individual calls for [computer use](phase-2.md#computer-use). The API and scheduled prompts treat `/browser` as plain text. A shared key identifies a credential, not a specific script. Requests to resolve approvals are logged in `automation-decisions.jsonl` in the profile directory. The session journal stores the recorded decision. Disabling access does not cancel work already accepted.

Example from the repository root using Python and the bundled [client](../scripts/perf/desktop_api.py).

```python
from getpass import getpass
from scripts.perf.desktop_api import DesktopAPI

api = DesktopAPI(input("Endpoint: "), getpass("API key: "))
sessions = api.call(type="list")["entries"]
for entry in sessions:
    print(entry["key"])
key = {"session": "example", "branch": "main"}
api.call(type="start", key=key, input={"mode": "prompt", "text": "Summarize the project"})
while True:
    status = api.call(type="wait_run", key=key, timeout_ms=5000)
    if not status["active"] or status["pending"] or status["state"] == "waiting_for_user":
        print(status)
        break
```

After `start`, use `wait_run` to wait for this branch to finish or need input. It returns `active`, `state` and the branch's pending approvals. A timeout returns the latest snapshot and leaves the run active if it is still working. The default and maximum wait are five seconds. Use zero for an immediate snapshot. Only branches started in the current process have live status. Use `replay` for saved history.

For [delegated work](phase-2.md#subagents), `wait_run` also returns live child approvals under the parent branch. Check `pending` even when the parent is still streaming. The requester's name is in `scope.subagent`. Inspect the exact call and resolve it by its approval ID. Stopping the parent cancels its entire tree. Session replay includes internal child branches, so filter by branch when extracting the parent's final answer.

Use `stop` with the same key to cancel. Use `run_workflow` with a saved `name` or list `workflows`. Read session events with `replay` and an `after` sequence. Review the exact operation before submitting `resolve` with an integer `id` and a `decision` of `allow` or `deny`. Scripts cannot change the workspace configuration, delete sessions, shut down the service, or manage credentials through these requests.

The client connects through a current-user named pipe on Windows or a private Unix socket on macOS and Linux. Read a 32-byte challenge. Send a four-byte big-endian JSON byte length, HMAC-SHA256 over the challenge followed by the JSON bytes using the hex-decoded key, then the JSON bytes. Requests are limited to 1 MiB. Read the JSON response containing `result` or `error` until disconnect. An unauthenticated connection closes without a response.

## Developer verification

Build the isolated benchmark host with `cargo build --locked --release -p optimal-desktop --features bench`. The regular installer excludes that feature. Benchmark hosts use a temporary database and issue a short-lived key to the test client. Historical CLI performance numbers are not directly comparable with desktop API timings.
