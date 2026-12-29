# Desktop automation

Open **Models and providers → Automation**. The runtime shares the desktop process. The default profile is `%LOCALAPPDATA%\Optimal` on Windows, `$HOME/Library/Application Support/Optimal` on macOS and `$XDG_DATA_HOME/optimal` (normally `$HOME/.local/share/optimal`) on Linux. A profile can be open in only one process at a time.

## Workflows and background operation

Open a saved conversation. Enter a workflow name, a prompt and an optional repeat interval in whole minutes. Leave the interval empty for manual runs. Saving the same name replaces the workflow. Choose **Run now** to submit it immediately. Remove the workflow to stop future runs. Work already in progress continues.

Schedules run while Optimal is running, including when minimized. After a restart, a missed interval runs once. Schedules require a running desktop session. A run uses the current conversation's workspace settings, including Full Control if enabled. A busy session can decline a scheduled start. Reopen the panel to see the last start status.

Automatic approval for built-in Computer Use applies only to runs started interactively in the desktop. Scheduled and API runs still require desktop approval for each computer operation. Scripts cannot steer or answer questions for an active interactive Full control run.

Closing a busy window sends Optimal to the Windows tray or minimizes it on macOS and Linux. Reopen it from the tray, Dock or desktop task switcher to review approvals. In Automation, use **Stop background processes** to stop managed jobs, **Disable API and revoke key** to disconnect scripts or **Quit Optimal** to exit. Finish active work first.

## Desktop actions and advanced requests

Use the embedded service through the desktop or the authenticated API. The standalone chat CLI has been retired. The desktop executable still supports [backup and restore](../README.md#back-up-and-restore-conversations). Open **Automation** for backups, recovery, diagnostics, the demo and advanced JSON requests. Backups are new SQLite snapshots in the profile directory. They contain private conversation data and exclude project files.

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
