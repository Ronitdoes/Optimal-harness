# Phase 2 · Workspace tools

[Engineering guides](phases.md) · [Architecture](architecture.md)

## Run a workspace session

Choose a project and a tool-capable model in the desktop. Review [session permissions](../README.md#session-permissions) before starting. Plan mode restricts dispatch to inspection even with broader session grants. Review pending edits and commands in the desktop or through an authorized [automation client](automation.md#local-scripts).

### Managed browser

Optimal uses the installed CEF engine when enabled and available. Otherwise, install Chrome, Edge, Brave or Chromium in its standard system location. On Windows, Optimal also detects per-user installations under Local App Data. Each browser's tabs share a profile separate from your everyday browser.

#### Browse on your own and share one tab

1. Select the **globe** beside the terminal button. You can do this before starting a chat or choosing a model. Type an HTTP or HTTPS address and press Enter. Use **+** and another address to open a tab. Select a tab to switch.
2. To ask for help, choose a tool-capable model in a new or idle chat outside Plan mode. On the page you want to share, select **Give tab to agent**. The prompt box shows which site you are about to share. Select **×** on that notice to cancel sharing.
3. Type a task such as `Check the form I filled in and tell me which fields are missing.` Sending the prompt gives the agent access to that site in the selected tab for one run, including signed-in pages and existing form contents. The agent starts by observing the current page. If you switch tabs or reload before sending, select the page again. Optimal keeps your draft.
4. Use **Take over** during the task if you need to interact with the page. **Stop** or normal completion returns control and leaves the browser open. The globe hides and reopens the pane. While idle, **×** closes all tabs. Use **Clear data** to remove the saved browser profile.

The agent starts from the shared tab and can open new tabs (and switch between or close tabs it opened) while keeping the shared tab open. Other pre-existing tabs remain private and cannot be listed, switched to or closed by the agent. It can use accessible tab history within approved sites. Other tabs in the profile can affect the same site’s login state. Browsing by yourself or sending a regular prompt without a selection gives the agent no browser access.

#### Start a fresh browser with a task

Use a tool-capable model outside Plan mode. The browser starts on the first authorized navigation. For example, with a local app running, enter `/browser Open http://localhost:3000, search for blue and compare the results with the home page in another tab.` The prefix is optional.

**Stop** and normal completion leave the tabs open under your control. In the same conversation branch, ask a follow-up such as `Compare the prices on those two tabs.` The agent can inspect the selected task tab again if its URL still matches. In Ask mode, approve access to that site again for the new run. Other task tabs at that origin can then be used too. In **Full control**, all unchanged task tabs are available. Manually opened tabs require **Give tab to agent**. A prompt that uses no browser tools leaves the browser alone.

Up to four browsers stay live at once in one Optimal process. When the saved browser profile is in use, another chat starts with a temporary profile and separate sign-ins. **Clear data** in that browser closes only the temporary session. When all four slots are occupied and another conversation needs a browser, Optimal automatically suspends the least recently used idle conversation browser without interrupting any active run, keeping its tab list, active tab and task-tab ownership in memory. Switching back to that chat (or running a follow-up web task there) automatically restores all of its tabs; if all four slots are held by active runs, the chat stays suspended until a slot frees up and shows **Restore**. Closing the browser, deleting the conversation or quitting Optimal ends the live session. Reopening saved conversation history does not restore live tabs.

#### Site access

**Allow** grants access to the displayed origin (scheme, host and port) for this run. The agent can read the page, enter text, click buttons and submit forms there. Use a test account and avoid secrets. A site can send network requests, including requests to other sites. Page data, tool arguments and results can reach your provider and remain in conversation history. Website actions cannot be undone by restoring a file or conversation. **Deny** prevents the requested navigation.

Sharing a tab grants its current origin when you send the prompt. Outside **Full control**, each new origin needs approval, and the browser pane stays open while you review **Allow** or **Deny** (side by side in split view, or above the approval bar on narrow windows). In interactive desktop **Full control** runs outside Plan mode, the managed browser permits HTTP(S) navigation, redirects and actions without asking, including shared tabs for that run. Plan mode, child agents, retries, resume, schedules, the automation API, non-HTTP(S) schemes, password/file/OTP inputs and human verification gates remain restricted or paused.

During agent browsing, a lime pointer with a white outline follows the same short glide as the Computer Use cursor. Ripples mark clicks and scrolling. A label shows the current action and flips away from the edges of the preview. The cursor persists across tab switches and clears immediately when you click **Take over**.

#### Take over the browser

1. Select **Take over**. Wait for **You have control**. The current step can finish before control changes. A model response already streaming can finish, but the next browser action waits. The run and browser time limits still apply.
2. Click, type, paste, scroll or follow links on approved sites. During the task the current tab stays selected. Ask the agent to navigate to a new origin to request approval.
3. Select **Return to agent** when ready. The agent resumes on your active tab and must observe again before acting. The live display stays local. The model can request a separate screenshot after handoff.

**Hide browser** collapses the pane without changing control. **Show browser** reopens it.

#### Model tools

The [batch validator](../crates/core/src/agent/validation.rs) accepts up to eight distinct browser calls in order. Only `new_tab` and `browser_observe` may follow the first call. Request a screenshot last. For example, open three known URLs in one response and use the most recent observation to choose the next action. Each operation keeps its own permission check and receipt. A denial, failure or uncertain result stops the sequence. The [driver](../crates/workspace/src/browser/) offers no raw JavaScript or DevTools command tool.

| Call | Behavior |
| --- | --- |
| `browser_act` with `action=navigate` and `url` | Opens an absolute HTTP(S) URL without embedded credentials, up to 4,096 bytes. A new origin requires desktop approval. The driver intercepts document requests and blocks unapproved redirects. Use explicit navigation to request another origin. |
| `browser_act` with `action=new_tab` and `url` | Opens and selects a tab under the same origin approval rules as navigation. |
| `browser_act` with `action=switch_tab` or `action=close_tab` | Requires the latest `observation_id` and a `tab_id` from the tab list. Closing the active tab selects a neighbor. |
| `browser_observe` | Returns `active_tab`, `tabs`, URL, title, viewport, scroll position, headings, rendered text and numbered controls. Use `next_offset` as `offset` for the next 80 controls or `next_text_offset` as `text_offset` for the next 6,000 UTF-16 units. Traversal visits at most 30,000 elements and descends into accessible same-origin frames and open shadow roots. |
| `browser_observe` with `screenshot=true` | Available for vision models. A viewport JPEG is attached to the following request in memory. Image bytes stay out of SQLite. The driver limits the encoded image to 512 KiB and attempts at most 12 captures per run. |
| `browser_act` with the latest `observation_id` | Use `click` or `hover` with a numeric `ref`, `type` with `ref` and up to 4,096 bytes of `text`, or `press_key` with `ref` and a supported `key`. Other actions include `scroll` with `direction` (`up` or `down`), `back`, `forward` and `wait_for` with visible `text` (five seconds). Actions normally return a new observation. |

Before the first navigation, `browser_observe` in a fresh interactive chat returns an empty tab list without launching the browser. The driver validates the document and referenced element, checks visibility and hit testing, and uses Chromium input events. The agent cannot target password and file inputs. Unsolicited popups are closed, downloads are denied and JavaScript dialogs are dismissed. The origin check governs document navigation. It does not filter every page resource, script request or browser feature.

Each agent run allows up to 120 browser steps over 30 minutes. Each step has a 15-second timeout. If the page changes, request a fresh observation. If a dispatched action cannot be verified, inspect the page before attempting it again. Pending browser approvals expire on restart. An interrupted execution claim without a receipt remains `outcome_unknown`.

Run the native fixture with a supported browser installed. It uses a temporary profile and loopback servers.

```sh
cargo test --locked -p optimal-workspace browser::tests::managed_browser_loopback -- --ignored
```

For the CEF handoff check, stage the engine in `browser-engine/1` under a disposable directory. Set `OPTIMAL_TEST_CEF_DIR` to that directory. The test creates an isolated browser profile there.

```sh
cargo test --locked -p optimal-workspace browser::tests::cef_conversation_loopback -- --ignored
```

### Project instructions

Optimal looks for `AGENTS.md` at the selected root before each model turn, including in
Plan mode. It checks ancestor directories of workspace-relative paths in the current
task's prompts and tool calls. Mention `src/ui/button.rs` or `src/ui/` to load the root,
`src/AGENTS.md` and `src/ui/AGENTS.md` before the first answer. A path first discovered
through a tool call contributes guidance on the next model turn. Edits and removals
also take effect on the next turn. No restart is needed.

The harness orders parent files first and asks the model to prefer narrower guidance
within its directory. It treats the contents as untrusted repository data. The files
do not authorize tools, change grants or amend the user's task. Only use projects
whose guidance you are willing to send to the selected provider.

Discovery examines the initial task message and up to 128 recent task messages. It checks
at most 24 candidate locations including the root, without walking the project tree.
It skips external paths, links, invalid UTF-8, binary text containing NUL and files over
64 KiB. Use plain relative paths or explicit tool paths to identify subdirectories.
The combined budget including guidance framing is 4,096 estimated tokens or one eighth
of the available input limit, whichever is smaller. Long sources are clipped at a UTF-8
boundary. A source that cannot fit its label and any text is omitted.

The harness rebuilds this part of the prompt outside the compacted conversation.
Context reports the last request's sources and estimated costs under **Setup & rules**.
Expanding **Project instructions** shows relative paths and truncation labels. Select
a path to inspect the guidance sent with that request. The local session journal
keeps instruction previews separately from chat messages.

### Skills

Add a UTF-8 file at `.optimal/skills/review/SKILL.md` in the project. Include YAML front matter and a Markdown body.

```markdown
---
name: review
description: Review a pending Git diff for missing tests and behavior changes.
---

Inspect the staged and unstaged changes. For each behavior change, find its closest test.
Report uncovered cases with file names and line numbers.
```

Enter **/skills**, choose **review**, and finish the draft with a task such as “check my pending changes”. Type to filter, use the arrow keys to move, press Enter or Tab to choose, or Escape to close. The model can also select a matching skill during a normal conversation. A tool-capable model sees the names and descriptions. The `skill` tool takes an exact `id` and returns the Markdown body, its base directory and content hash. If the file changes or disappears after indexing, start a new task to refresh the index.

Optimal looks one folder deep in the following locations, in order. The first occurrence of each name wins. Folder names within each location are sorted.

1. Project `.optimal/skills/`
2. Project `.agents/skills/`
3. Project `.opencode/skills/`
4. Project `.claude/skills/`
5. Profile `skills/`

Use 1–64 ASCII letters, digits, periods, hyphens or underscores for names and folder names. Start with a letter or digit. Descriptions must be nonempty and fit in 512 UTF-8 bytes after whitespace normalization. A manifest can be up to 64 KiB with up to 8 KiB of front matter. Each location may have up to 512 entries. The shared index stops at 64 skills or 16 KiB of names and descriptions. Links, invalid manifests and inaccessible files are skipped.

Project and profile skills are available to the main agent in Plan mode too. The name `computer-use` is reserved for the built-in skill. Treat their contents as untrusted instructions. Referenced files and scripts still use normal workspace tools, grants and approvals. Loading a skill runs no scripts.

### Computer use

Ask a tool-capable model to work in an installed desktop app. Try “Open Notepad and type hello.” Or enter **/skills**, choose **computer-use** and finish the draft. Both paths use the same desktop and Optimal profile. You can start with the app closed. No extra driver installation, MCP configuration, command or project selection is required.

1. Leave Plan mode. If a project is open, use **Ask before edits and commands** or **Full control**. In a chat without a project, Computer Use works independently of project tools.
2. Name the app and describe the result you want. If several windows match, specify which one. For a webpage, use the [managed browser](#managed-browser).
3. By default, review driver discovery, app launches, observations and actions. **Details** shows the arguments. To skip these prompts for the built-in driver, select **Full control** in the shield menu before starting a task. In a chat without a project, file tools and shell commands remain off. You can switch back to **Ask before computer use** between runs.

**Taking back control.** The **Optimal has control** badge appears before the first desktop operation and stays visible between actions. Its cursor animates unless reduced motion is enabled. On macOS and Linux, clicking the badge also stops the run. Press **Esc three times within 1.5 seconds** or choose **Stop**. This cancels the owning run, including any further input. A dispatched action may already have taken effect. Check the app before retrying. Launched apps stay open.

The driver draws a separate agent cursor with a short glide, click ripple and drag feedback on supported desktops. The cursor label uses the app name. Your mouse remains available. Windows registers Escape only during desktop control. On macOS Optimal watches for Escape during control. On Linux, use Escape in Optimal or click **Stop** on the indicator. Window placement and global shortcuts depend on the compositor.

**Opening an app.** The `open_app` operation takes one installed display name, such as `{"app":"Notepad"}`, up to 96 characters. Use the name shown in Windows Apps, the macOS application name or the Linux desktop entry’s default name. Windows and Linux require a unique match, ignoring case. Linux uses `/usr/bin/gio` with system desktop entries, including system Flatpak and Snap exports. Paths, URLs and command-line options are unsupported.

With the built-in driver, `{"app":"Notepad","observe":true}` also inspects the window. If the app is still starting, Optimal checks for a unique match for up to five seconds. The receipt keeps the launch result even if inspection fails. Use the returned `observation` directly when present. One approval covers the exact launch and requested inspection. Input is a separate operation.

The operating system can restore previous windows or tabs. A launch receipt confirms the request and the agent must inspect the window before input. For new work it should use a blank document and preserve any restored content. If startup is slow, the agent can check the window again. Optimal blocks a second launch of the same app within a run after an accepted or uncertain request.

Optimal includes the native [Cua driver 0.79.3](https://github.com/trycua/cua/tree/eef1c31fdd28bd0d842539c8e2a903ccd8b0619c/libs/cua-driver/rust) for Windows, Linux and macOS on x64 and ARM64. Skill loading and built-in tool discovery start no processes. The first authorized window or app inspection starts a local, run-owned driver from a verified payload in the profile’s temporary directory. Optimal disables driver telemetry and update checks. It stops the process and removes its directory when the desktop session ends. The OS can still require permissions. On macOS allow Accessibility and, for images, Screen Recording. Linux needs a graphical session with AT-SPI. Wayland can restrict background input and overlays.

**Optional overrides.** To disable Computer Use for new tasks, set `"open-computer-use": {"enabled": false}` in the `mcp` object of the [profile configuration](#mcp-servers). An existing local entry under that name takes precedence and requires a project with commands and writes enabled. A remote or invalid entry is rejected. The built-in driver stays out of the **/mcp** picker. A project cannot replace the skill or driver.

**Privacy and control.** The server runs as you and can affect apps outside the project. A click can submit a form. File undo cannot reverse desktop actions. App names, window text, tool arguments and returned text can reach the provider and stay in conversation history. Handle sign-in and private fields yourself. The local API cannot approve these operations, and subagents cannot use this server.

**How it works.** Choosing **computer-use** from **/skills** loads the bundled instructions and catalog for that run. For an ordinary prompt, the agent can load the skill once to obtain both. A follow-up can reuse a catalog matching both the driver and its host schemas in recent history. If it is missing or outdated, or you configured a different driver, the agent discovers tools with `mcp_list_tools` in a separate response. Built-in catalog discovery preserves a live driver. Each run needs a fresh window observation before input.

For a running app, inspect it directly. `get_app_state` accepts a case-insensitive `title` substring to select a unique window. Use `wait_for` with a distinctive accessibility label, role, value or automation ID for delayed feedback. For example, `{"app":"Editor","title":"Notes","wait_for":"All changes saved","include_screenshot":false}` returns the latest view and a `matched` flag. The driver polls for up to three seconds within its read budget. Only visible, nonprivate rows can satisfy this check. Confirm the result in context before relying on it.

A text-only preflight that detects a changed target in the same window can return `not_sent`, `revision_mismatch` and a fresh observation. No input ran. Re-select the target from that view and submit a new operation. Check the window, site and value again. If the outcome is uncertain, inspect the result without repeating the input. Consecutive identical inspections and unsuccessful inputs prompt a change of strategy. Verified actions such as repeated calculator digits can continue. When a single Computer Use request is rejected before dispatch, the model gets a correction. Three consecutive rejections of the same operation and arguments stop that loop, even if the model changes the call ID. A different request, a successful dispatch or new user instructions reset the count.

The agent can send up to eight distinct Computer Use `mcp_call` operations together. A launch or input must come first, followed only by inspections. For example, the agent can request `open_app` and `get_app_state` together. A screenshot goes last. Operations run in order and stop on denial, failure or an uncertain result. The built-in catalog also offers `list_apps`, `list_windows`, `click`, `type_text`, `set_value`, `press_key`, `scroll` and `drag`. No separate Cua account, service or Python installation is required. The internal server ID stays `open-computer-use` for compatibility.

- **Targeting.** When a launch already has a unique visible match, its receipt includes the PID, window ID and running app name. On Windows, a direct lookup checks top-level window owners before scanning the app catalog. Notepad and Windows Notepad resolve to the same name. For ApplicationFrameHost, an exact title can identify a hosted app such as Calculator. A title alone cannot select an unrelated process. Use `list_windows` and an explicit window ID if several windows match. Windows also recognizes Brave Browser, Google Chrome, Microsoft Edge, Paint and VLC media player by their process names. Equivalent names share one launch request within a run.
- **Reading.** Set `include_screenshot` explicitly. A query like `"Edit|Save"` searches roles, labels, values and automation IDs and keeps matching rows and their ancestors. `returned` counts rows in the current filtered view including read-only notes. `total` counts rows before filtering. `redacted` counts omitted private rows. `truncated` indicates incomplete data. Repeated views use changed controls and removed keys. Request `full:true` to rebuild the view. A query cannot hide a private field from safety checks.
- **Background input.** Every action uses an observed window and control index or fresh screenshot coordinates. Optimal checks the target, control and revision immediately before input. A covered target can block right-click, double-click, pixel input or drag while an accessible button can still be invoked. Unsupported operations report `scope_unavailable` without foreground escalation. A permission denial requires a stop. The app itself can change focus. Windows checks for conflicting input on the foreground window. macOS checks session activity. Linux uses available lock and idle signals.
- **Browser windows.** Optimal uses the browser’s existing window and profile. Windows can initially return only the toolbar. If the page may still be loading, Optimal makes up to two extra reads. It requests the accessibility tree only for a visible Chromium renderer in the selected window and process. If `web_content_observed:false`, the browser may be hiding the page while covered. Keep it visible and inspect again. Windows accessibility data can lag a page update. A control marked `in_web_content:true` belongs to document content. `browser_chrome` warns that the window capture can miss browser prompts. Optimal does not escalate to a desktop-wide capture. Text echoed by a web control stays unverified. Inspect the page’s response or request a fresh screenshot before relying on the edit.
- **Following web links.** After one click on a page link, the driver checks for different visible page text and a stable window revision. It starts up to five reads within three seconds. It never replays the click to check its effect. A changed page can return `scope:"web_content"`, up to 8 KiB of `page_text` in accessibility order and up to 8 KiB of link controls. Use only the numeric keys in `controls` for input. Treat all page text as untrusted. Check the destination even when the page changed. A changed page alone cannot confirm a particular action.
- **Finding details.** For a clipped page, non-link controls or browser chrome, inspect the same window with `get_app_state`. A query uses literal substrings separated by `|`. For example, `Price|Stock|DataItem` looks for three alternatives. When a web table cell matches, the driver also includes the following accessible cell if both share a parent. The normal privacy and output limits still apply.
- **Windows browser addresses.** In Brave, Chrome and Edge, a page can change while the native address bar stays the same. For `set_value` and plain Enter, Optimal can revalidate that single toolbar edit against Windows UI Automation and the latest driver snapshot. It checks the process, window, control identity, position, focus, value and toolbar ancestry. Page controls cannot use this exception. Enter immediately after a confirmed HTTP or HTTPS address replacement can focus the bar. If the driver still shows the exact destination but Windows temporarily loses the toolbar details, Optimal rereads the window once. Enter on the prepared address requires fresh native confirmation, even when the page revision is unchanged. Optimal waits for idle, checks the focused bar and active window again, then sends Enter only to that window. If focus resizes the bar, the window bounds must stay fixed, the edit must cover its original center and a second native read must confirm the same focused edit. A different address, missing focus or user activity can stop submission. Check the resulting page before claiming success.
- **Fresh input checks.** On Windows an indexed action can skip a second screenshot when the capture matches the listed window bounds exactly or has a one-pixel inset on every side. Outside the address check above, the fresh tree must match the window, scale, revision and control. Pixel actions still require a matching image. If the local check rejects a changed target before dispatch, the agent must select again from a fresh observation. The run can reuse its driver for that inspection. An unchanged web field or checkbox can trigger one additional read without resending input.
- **Action receipts.** Each action consumes the previous observation. When the built-in driver can read the same window back safely, the receipt includes a fresh text-only `observation` for the next action. It is bound to that result, app and window for at most 120 seconds and one use. Request a new `get_app_state` for pixels, after handoff, on a stale view or when `next_required` says so. Overrides retain their own schemas. One run holds the desktop at a time. Restart discards pending desktop approvals.
- **Large Windows views.** After a complete text-only read, Optimal can recheck direct controls with one Windows UI Automation request before input and another afterward. This applies to writable Edit fields and single left clicks on checkboxes in windows with at least 16 controls. Optimal checks the window, runtime IDs, positions, focus, enabled states, values and siblings. A detected change before dispatch stops the action. Screenshots, other actions and unsupported layouts use the full driver path.
- **Reading a partial result.** A receipt with `scope:"direct_controls"` and `truncated:true` covers the immediate controls only. Its counts refer to that scope. A new `view:"full"` replaces the prior view. Request `get_app_state` to see deeper controls. Repeated partial results keep the original driver snapshot’s expiration. Returning to a full read requires a matching live set of direct controls and a fresh driver token.
- **Editing.** On nonempty fields, `type_text` requires an explicit position. `position:"end"` appends by replacing the checked value of a readable, writable plain Edit field. The current value must fit in the 4,096-character view and the result in 16,384 characters. `position:"caret"` uses the app’s selection. The optional `value` is the expected final text for verification at that position. Use `set_value` for an intentional replacement, which can reset the caret.
- **Verification.** An observation can change for unrelated reasons. Only `verified:true` confirms an effect. An omitted value can represent an empty nonprivate Edit field. Scroll verification requires consistent movement of multiple descendants in the requested direction within a stationary control. Inspect unverified results before continuing. The agent must never repeat an uncertain action. Driver loss after dispatch can leave the outcome unknown.

Use `include_screenshot: false` for accessibility inspection. Only vision models can request `true`. The following model request can receive one PNG or JPEG up to 2 MiB. If a larger capture fits the transport limit, Optimal can recompress it as a JPEG while preserving its pixel coordinates. Conversion is bounded to 6 MiB of input and 12 million pixels. Pixel actions compare the original captures as well as the delivered images. Optimal keeps the image in memory and saves only the textual receipt. The server may capture a local image during action readback. Optimal discards those images. Explicit global input methods are disabled. Some apps and OS input methods can still change focus.

#### Test desktop navigation on Windows

With Brave installed in its standard Program Files location, run the following on an idle interactive desktop. The tests launch disposable profiles, use a changing loopback page and exercise a scripted provider through the agent and SQLite. They check the returned page, the single search request and the journal entries. The plain prompt uses four calls including skill loading. The skill picker uses three. The recovery case waits until Windows reports a changed button, checks that the stale click sent no input, then finishes from the replacement observation in four calls.

```sh
cargo test --locked -p optimal-runtime --features desktop --lib subagents::brave:: -- --ignored --nocapture --test-threads=1
```

#### Live Brave checks with Dory

These checks are opt-in and use public websites. Start the local Dory model in Optimal first. The test reads the `llamacpp` provider entry from the Windows Optimal profile and requires the loopback endpoint `http://127.0.0.1:8080/v1` and model ID `dory`. Use an idle interactive desktop with Brave in its standard Program Files location.

```powershell
$env:OPTIMAL_BRAVE_CASE = 'books'
cargo test --offline --locked -p optimal-runtime --features desktop --lib live_brave::public_site -- --ignored --nocapture --test-threads=1
Remove-Item Env:OPTIMAL_BRAVE_CASE
```

Choose `books`, `quotes`, `python` or `iana`. Run one case per process. The harness opens the starting page in a disposable profile and passes the new browser process ID to the model. It uses the real provider, agent and desktop driver with a test control indicator. The test restricts operations to inspecting that process and clicking observed web links. It excludes system-wide app discovery, typing, forms, shell access and personal profiles. The run has a four-minute agent budget plus finalization and independent limits on model turns and tool calls. A passing check requires the expected link sequence, evidence in the returned views and the requested facts in the final response. A completed model turn alone is insufficient. External pages can change, so inspect the returned counts and the site before diagnosing a failure.

### MCP servers

Optimal treats configured MCP calls as potentially effectful. If a call returns a tool error or loses its reply after dispatch, the effect may be unknown. Inspect the target before deciding what to do next. Within the current task, including a continuation, Optimal withholds matching uncertain actions even after a fresh observation. Desktop observation and listing calls remain available. Browser action matching uses the observed tab and ignores the changing observation ID. A new user prompt starts a separate task.

Create `mcp.json` next to `sessions.sqlite` in the Optimal profile. A custom `--data-dir` selects a different profile.

| Platform | Default profile |
| --- | --- |
| Windows | `%LOCALAPPDATA%\Optimal` |
| macOS | `~/Library/Application Support/Optimal` |
| Linux | `$XDG_DATA_HOME/optimal` or `~/.local/share/optimal` |

The example uses OpenCode’s local and remote configuration shapes. Replace the example program path or URL with a server you trust and enable that entry.

```json
{
  "mcp": {
    "notes": {
      "type": "local",
      "command": ["node", "/absolute/path/to/notes-server.mjs"],
      "environment": { "LOG_LEVEL": "warn" },
      "timeout": 30000,
      "enabled": false
    },
    "docs": {
      "type": "remote",
      "url": "http://127.0.0.1:8080/mcp",
      "headers": {},
      "enabled": false
    }
  }
}
```

Use an absolute executable path or an executable name on PATH. Pass each argument separately. On Windows use an executable such as `node.exe` with an absolute script path. The local program starts in the selected project, with a filtered environment plus the configured `environment` values. It runs as your user, can change files outside the project and may send data elsewhere. Review the command and scripts carefully. Changes made by external tools may be impossible to undo.

Remote servers use HTTPS, with plain HTTP allowed for localhost, 127.0.0.1 and ::1. Redirects are disabled. Headers and environment values are literal, stored in plain text in the profile. Keep credentials out of command arguments and URLs. Only use trusted servers. Their replies can be sent to the model and saved in the conversation. OAuth sign-in and legacy HTTP+SSE endpoints are unsupported.

The profile accepts up to 32 enabled servers in a 128 KiB file. Server IDs follow the skill name rules. Entries are enabled by default. The optional `timeout` is in milliseconds, from 1 to 120000 with a default of 30000. Project MCP files are ignored. Changes take effect on the next task.

1. Choose a project, a tool-capable model and either **Ask before edits and commands** or **Full control**. Exit Plan mode.
2. Enter **/mcp** to filter configured servers locally. Choosing one inserts a draft. Complete it with your request and send.
3. Review the server and arguments in each approval. `mcp_list_tools` takes a `server` and optional `cursor`. Approving it starts the program or contacts the server and fetches available tool schemas. The model can use `nextCursor` to fetch another page.
4. `mcp_call` takes the same `server`, a listed `tool` and an `arguments` object. Optimal checks the object against the listed schema before requesting a separate approval. Denying a request prevents that operation. Configured servers, including local Computer Use overrides, require approval even in Full control.

Each operation normally opens its own connection and performs the [MCP initialization handshake](https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle). Local processes stop and remote sessions close after each operation. [Computer Use](#computer-use) retains the built-in driver during consecutive desktop operations or a configured override for an observation and action pair. Use servers whose tools work across independent connections. The main agent supports tool discovery and calls. MCP prompts, separate resource browsing, server-initiated actions and subagent access are unavailable.

Protocol responses are capped at 512 KiB, or 8 MiB for computer-use observations and action readbacks that can contain encoded images. A discovery page can return 128 tools totaling 64 KiB, with up to 16 KiB per entry. The result reports skipped entries. Relist tools if the server changes or its listing is older than 256 messages. Calls return up to 64 KiB of text and up to 64 KiB of structured content. The result flags truncated text, omitted oversized structured content and the count of omitted non-text blocks. If the server disconnects or a request is cancelled after a call may have been sent, check the external state before retrying an `outcome_unknown` operation.

### Concurrent sessions

Two runs can edit different files in the same project. A contested reservation waits up to
two seconds before returning a busy result. Cancellation interrupts the wait. Waiting retries
only the reservation. It never repeats a command or a write. A file can change while a run
waits, so a stale revision still requires a fresh read.

On Windows, runs reserve their file targets through run cleanup. A batch reserves its
targets together. An unrestricted command, a background process start, write or stop, or an empty-directory
deletion needs exclusive project access. A run that has edited files can take exclusive
access once the other writers finish. If two runs each hold a file and both need exclusive
access, the bounded wait lets them report contention instead of deadlocking.

On Unix, file publications share a project lock and use file locks, revision checks and
exclusive staging paths. Unrestricted commands, directory deletion and undo retain exclusive
project locking.

### Concurrent shell diagnostics

Independent runs can execute recognized foreground diagnostics together and alongside file
edits. These commands still require the session's shell grant and the usual approval. They
can observe files changing while they run. A command with unknown effects needs exclusive
access. Each command retains its own timeout, cancellation and output.

On Windows use `shell=powershell` directly for checks such as
`[Environment]::OSVersion.VersionString; Get-PSDrive C | Select-Object Used,Free | Format-List`.
Every statement must qualify. Simple cmd built-ins such as `ver`, `cd`, `dir /b` and
`type README.md` also qualify. Run external tools such as `winget` and `vswhere` separately.
Wrapping PowerShell in cmd, redirecting output or adding an unrecognized statement makes
the entire command exclusive.

On Unix use `pwd` or a supported absolute system path such as `/bin/ls -la` or
`/usr/bin/uname -a`. Executables found through PATH can be project-specific, so they
retain exclusive access. Prefer the file, search and Git inspection tools for concurrent
reads when shell access is unnecessary.

The [workspace crate](../crates/workspace/src/) owns tool validation, file access, command supervision and recovery. Windows uses pinned NTFS handles and Job Objects. The [Unix backend](../crates/workspace/src/unix/) resolves paths relative to directory handles, stages replacements under a project lock and checks identity and content during undo. Use APFS on macOS and ext4 on Ubuntu. Shell commands run as the signed-in user and can change files outside the project.

Tool schemas use strict field validation and enums for fixed choices (`search.mode`, `read_command_output.stream`, `bg_process.stream`). `http_request.headers` accepts a JSON object or JSON object string. Conditional failures identify the missing requirement, including `write_file` content, `wait_for` kind fields, `bg_process` action fields and indexed `batch_file_ops` items.

Mutating calls to the same path in one model batch are rejected before approval or execution. `batch_file_ops` rejects duplicate paths inside its operations list with the 1-based item index. Issue one mutation, then re-read the file before the next. Duplicate identical harness calls inside one batch are rejected. A second consecutive identical harness-tool batch (`manage_tasks`, `submit_plan`, `ask_user` or `finish_discussion`, for example) is rejected with guidance; a third stops the run with `tool_call_loop`. Read, search, Git and polling calls keep their existing retry and reuse behavior. The stale-revision error asks for a fresh read and says not to batch multiple edits to one path. Repeated `old_text` reports the occurrence count so the caller can add surrounding context.

Workspace file tools and shell commands clear the project-instruction cache immediately. External `AGENTS.md` edits refresh through the workspace watcher, so the next model turn after a change sees the updated guidance without a restart. PowerShell and `pwsh` commands preserve the last native exit code even when native stderr is redirected or piped. When `pwsh` comes from a WindowsApps package, the runner resolves the package executable and stages a `cmd` wrapper so the process can still join its cleanup job; `cmd /c` runs the same encoded PowerShell command and reports its exit code. Runner startup failures include the `CreateProcessW` OS error detail.

## Windows search and file operations

Both `search` modes take a regular expression (case-sensitive by default; use `(?i)` or `case_sensitive: false` for case-insensitive matching). Invalid regular expressions are rejected as `invalid_argument` before any path-exclusion check. In filename mode, the regex matches returned file paths. For example, `\.md$` matches Markdown filenames. All searches run through the built-in in-process walker, which applies local `.gitignore` and `.ignore` patterns, skips `target`, `node_modules`, `.next`, `.venv`, `__pycache__`, nested Git checkouts, and lockfiles by default, returns `truncation_reason: "path_excluded"` with `coverage_complete: false` for excluded or gitignored directory roots, and supports `max_matches` (default 100, max 1000), `include_excluded`, and `include_lockfiles`. Leading UTF-8 BOMs are stripped consistently with `read_file`. Results return string `matches`; set `include_hits: true` to also include structured `hits` (`{path, line?, text?}`). Git inspection uses the native Git for Windows executable resolved by the workspace or the absolute path in `OPTIMAL_GIT`. Set `OPTIMAL_TOOL_FILES` to a Windows PATH-style list of absolute paths to add extra directories onto `PATH` for configured tools.

## Files, commands and Git

- The file tools accept workspace-relative paths, parent-relative paths such as `../shared/config.json` and absolute paths such as `D:\projects\other\file.txt` on fixed local NTFS drives and use pinned directory handles. They reject reparse points, multiply linked files, alternate data streams and short-name aliases. `list_files` reports skipped reparse entries and multiply linked files as `skipped_reparse_entries` and `skipped_hard_links`, setting `truncated` and `truncation_reason` when entries were omitted.
- During directory traversal, filename search checks the file name before opening a file. An unreadable file with an unrelated name no longer blocks the search. Matching files and explicitly requested files still require full validation.
- `write_file` without a revision creates missing parent directories and publishes a staged UTF-8 file with an atomic NTFS hard link. It pins the directory chain and addresses the stage and destination relative to the final directory handle. A competing creator keeps its bytes and the tool reports a conflict. On failure or cancellation it attempts to remove the empty directories it created by handle.
- `edit_file` applies a targeted edit. `write_file` with a revision rewrites the existing file. Both keep the file's path and NTFS identity and return `edit: "applied"`, the diff, and the resulting byte count. A no-op returns `edit: "unchanged"`. The revision covers identity, last-write time and bytes. Use `read_file` to get a fresh revision before another edit.
- Use `propose_edit` for a targeted proposal or `write_file` with a revision and `propose: true` for a full-file proposal. Proposals return `edit: "unapplied"`, a unified diff, and `apply_guidance`. Both proposals and direct edits preserve the UTF-8 BOM and uniform LF or CRLF endings. Mixed line endings use the supplied text in the changed region. The `preview` argument is available on `delete_file`.
- Review the returned diff before applying changes. Run tests on the live files after applying the edit. In Plan mode, the project workspace stays strictly read-only even in Full control (`write_file`, `edit_file`, `delete_file`, `execute_command`, `bg_process`, `wait_for`, and `http_request` are disabled). To create disposable files or run exploratory tests during planning, use `plan_scratch_write`, `plan_scratch_read`, `plan_scratch_list`, and `plan_scratch_run`, which target an isolated per-session directory under `<profile_dir>/plan-scratch/<slug>-<hash8>/` (cleaned up when the session is deleted). Scratch paths must be relative and reject traversal, drive prefixes, alternate data streams, links, and protected `.env` files. All four `plan_scratch_*` tools (including `plan_scratch_run`) are auto-allowed across all permission modes in Plan mode; note that `plan_scratch_run` shell commands run as the OS user and can reach files outside the scratch folder.
- `delete_file` requires the revision from `read_file` or `list_files(include_revisions: true)` for one UTF-8 or binary file and follows the workspace write approval rules. Deletion runs directly in one call; `preview: true` is optional to inspect the path, revision, byte count and SHA-256 without deleting. An applied deletion returns these fields, `pending_handles`, and either the exact UTF-8 `content` or `binary: true` (omitting `content` for non-UTF-8/NUL files). A compatible reader can keep the name pending until it closes. Read-only targets are rejected.
- To restore the latest file deletion in the same run, call `write_file` with the same path and `restore_deleted: true` once the name is absent. Calling `restore_deleted: true` when the target already exists returns `destination_exists`. Restoration preserves the original raw bytes and uses the atomic create-if-absent path. Read the restored file again to get its new revision (or use `list_files(include_revisions: true)` for binaries). The run retains one file deletion for restoration.
- `batch_file_ops` runs multiple revision-checked file operations under a single approval and returns per-file `results` alongside aggregate `status` (`"applied"`, `"partial"`, `"unchanged"`, or `"failed"`), `applied_count`, `unchanged_count`, and `failed_count`. Pre-execution validation collects all errors across the batch and rejects the whole batch before dispatch; execution failures such as stale revisions fail only that item.
- `delete_directory` takes the `path` of one empty directory and follows the workspace write approval rules. NTFS checks that the directory is empty when the tool sets delete disposition on the held handle. The workspace root, drive roots and reparse points are rejected with `permission_denied`. The result can report `pending_handles` if Windows is waiting for another handle to close.
- Ordinary `execute_command` runs under your Windows account in the live workspace. Its writes persist, and it supports `shell` (`"cmd"`, `"powershell"`, `"pwsh"`, or `"argv"`), configurable `timeout_seconds` (`1..=600`, default 240; out-of-range values return `invalid_timeout`), `raw_stderr` (default `false`; PowerShell CLIXML stderr is decoded to plain text automatically), and `elapsed_ms` reporting. `cmd` emits `encoding_note` when non-ASCII text is present with `unicode_output: false`. `bg_process` manages session-scoped background processes/ConPTYs (`start`/`list`/`logs`/`write`/`stop`/`port_owner`) across tool calls and turns (unknown session IDs return `not_found` naming the missing ID); non-PTY PowerShell stderr decodes CLIXML automatically, ConPTY logs strip CSI/OSC escape sequences, and ConPTY PowerShell sessions (`pty: true`) run interactively so `Read-Host` works. `wait_for` provides `port`, `http`, `sleep`, `process_exit`, and `log_match` readiness probes and returns `{kind, session_id, exited: true, exit_code, logs, elapsed_ms}` when a watched session exits early; `http_request` sends HTTP/HTTPS requests directly without shell quoting, rejects non-ASCII header values, and includes underlying connection/OS error causes on failure.
- Git inspects the live repository. The Git for Windows fallback disables optional locks, external diffs and text conversion. Status and diff leave the index unchanged. Nested Git checkouts are reported as untracked directory entries in the parent view; explicit paths or files inside a nested checkout are inspected against that nested repository.
- Both `git_status` and `git_diff` accept `path` for a directory or `file` for one exact local file (not both together; passing a file in `path` fails with guidance to use `file`). Missing visible files return `not_found`, while deleted tracked files continue to report their deletion status/diff. Status, staged diff, and unstaged diff each have a 256 KiB capture limit. The result identifies any section that reached its limit and includes only complete file patches. Results include `path_base` and `porcelain` (paths are relative to `path_base`); set `include_changes: true` to also include structured `changes`. `git_diff` additionally supports `stat: true` (per-file added/removed counts), `scope` (`"all"`, `"staged"`, `"unstaged"`, filtering `porcelain` and `changes` to match the selected scope), and `range` (Windows safe revision or `A..B` range), and emits `note` when scoped to an unchanged existing file. Use `list_files` to inspect empty directories (entries are sorted deterministically and paged via `offset`, returning `total_entries` and `next_offset` when truncated; entries skipped by default search are annotated with `excluded_from_default_search: true`; pass `include_revisions: true` for file SHA-256 revisions) and `delete_directory` to remove them.
- `http_request` treats POST, PUT, PATCH and DELETE as potential changes. Optimal disables automatic transport retries for those requests. A connection failure before the first request is a failure. Cancellation before dispatch interrupts the call. Once dispatch starts, cancellation, a lost reply or an incomplete response can leave the outcome unknown. Check the server state before taking further action. The requested response size limit still produces a normal truncated result.
- Within a task, the agent blocks a duplicate uncertain HTTP change even if a new proposal changes the timeout, response size limit, method casing, header name casing or URL fragment. This comparison leaves the exact request bound to its approval unchanged.
- The working directory for commands and background processes defaults to `.`. The same local paths work for `http_request.body_file`.
- The shell includes up to 48 KiB of decoded output inline and captures up to 1 MiB before decoding. If the result includes `command_output_ref`, pass it to `read_command_output` as `output_ref` with `stream` set to `stdout` or `stderr`. Page 4–16,384 bytes per call (`max_bytes`) or supply `pattern` for regex filtering across the 16 most recent captures in the current run; older references return `not_found` with guidance to rerun the command or redirect output. `capture_truncated` indicates an incomplete capture. If a running command is cancelled or times out, the `interrupted` outcome includes partial output and an `interruption_reason` of `cancelled`, `command_timeout`, or `run_deadline`.

Run diffs and undo include external edits made by file tools. Shell change detection scans the project directory only. A command can also change files elsewhere on the computer, so check its arguments before approving it.


When a projected tool result or completed call carries `context_truncated` and an `output_ref`, use `read_tool_output` to page the saved JSON. Pass `next_offset` as the next UTF-8 byte offset. Each page accepts a `max_bytes` value from 4 to 2,048. A stale reference or offset inside a character fails validation.

File reads accept UTF-8 files of any size and return up to 2000 lines per page with a default 2000-character line width cap (`max_line_chars`: `64..=65536`) and a 65,536-byte budget for serialized line entries including JSON escaping and line metadata. Files over 1 MiB are streamed while hashing so the returned revision still covers the whole file; a NUL byte or invalid UTF-8 anywhere in the file returns an error. `start_line` is one-based. `byte_offset` is a UTF-8 byte offset from the beginning of that line after any BOM and must land on a character boundary. `fully_read` covers a single response starting at line 1 byte 0 to EOF, `reached_eof` reports whether this response reached EOF, and `truncation_reason` reports `line_limit`, `line_width`, or `byte_budget`. Clipped lines set `line_truncated: true` and `remaining_chars`. Use the returned `next_line` and any `next_byte_offset` to continue a truncated page. A read beyond the last line reports `start_line_out_of_range`, and an invalid offset reports `invalid_byte_offset`.

Failed tool outcomes include a message and, when applicable, a machine-readable `code`. Validation failures report their specific message instead of a bare `denied` outcome, including `wait_for` duration, port and status bounds, `http_request` URL, header and body selection, `search` `max_matches` (`1..=1000`) and `batch_file_ops` count (`1..=64`). A file passed to `list_files` reports `not_a_directory`. A targeted edit with absent `old_text` reports `edit_text_not_found`. For `revision_mismatch`, re-read the file. For `file_in_use`, close the conflicting application or handle, then re-read and retry; sharing violations on reads and edits report `file_in_use`. For `recovery_required`, preserve the current file and review the recovery record before making further changes. Unsupported devices, links, alternate data streams, reserved names and restricted paths produce a failed `permission_denied` outcome with a message; calls blocked by missing grants or internal recovery paths remain `denied`. [Manual edit recovery](#manual-recovery)

### Windows command syntax

Host commands default to a four-minute deadline (configurable `1..=600` s via `timeout_seconds`). The runner terminates descendants on timeout or cancellation. For non-ASCII command-line literals, use `shell: "powershell"` or `shell: "argv"` rather than `cmd`.

`execute_command` supports `shell: "cmd"` (default), `"powershell"` (UTF-8 `-EncodedCommand` with UTF-8 `Out-File` defaults), `"pwsh"` (PowerShell Core on PATH), and `"argv"` (direct `program` + `args` without shell quoting). Shell names accept mixed case and surrounding spaces. Both command tools accept `cmd.exe`, `powershell.exe` and `pwsh.exe` as aliases. For other interpreters use `argv` with `program` and `args`, omitting `command`. In `cmd` mode, use `%i` in an inline `FOR` loop and `%%i` inside a batch file, group the loop before `&`, and note that `&` runs subsequent commands even after an earlier failure (use `&&` to stop on failure).

By default, capture decodes UTF-8, auto-detects UTF-16LE (BOM or NUL-interleaved), and falls back to the Windows OEM code page. Set `unicode_output: true` for `cmd /U` built-ins.

### Installed Windows runtimes

Host commands receive a curated allowlist of Windows OS and developer toolchain variables (`PATH`, `PATHEXT`, `SystemRoot`, `TEMP`, `TMP`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `CARGO_HOME`, `RUSTUP_HOME`, `GOPATH`, etc., plus `PYTHONUTF8=1` and `PYTHONIOENCODING=utf-8`), with provider credentials and secret-shaped variable names stripped. [Host shell environment filter](architecture.md#workspace-and-command-boundaries)

## Subagents

Ask a tool-capable model to split independent work among named helpers. For example, try “Use a read-only subagent called parser to inspect argument handling and one called tests to check coverage. Summarize the risks.” Give each writer separate files. Children work in the same project and see each other's changes. The parent remains responsible for checking their conclusions. Each child uses additional model requests.

The [subagent tool](../crates/core/src/subagent.rs) accepts flat JSON. An example starting a worker follows.

```json
{"action":"message","agent":"parser","profile":"read_only","message":"Review argument handling and report the file paths and risks."}
```

| Action | Fields and behavior |
| --- | --- |
| `message` | Supply `agent` and `message`. Starts a child, continues its conversation or queues a follow-up and returns immediately. A child can send a message to `parent`. |
| `wait` | Wakes on the next message, approval request or report from any child. An optional name does not narrow the wait. Returns idle when no children are working or timeout after 60 seconds. |
| `status` | Lists names, settings, state and queue sizes. Supply `agent` for one child and its latest report. |
| `stop` | Cancels the named child's current work, including descendants, and reports the number of queued messages discarded. The conversation remains available. |
| `close` | Supply either one `agent` or a nonempty `agents` list of distinct names. Stops and detaches those conversations. Reusing a closed name starts fresh. Check the per-name results for partial failure. |
| `approve`, `deny` | Decide the pending review seen for one `agent`. An optional denial `message` explains why. A model cannot grant an operation that needs the user's approval. |

Use 1–64 lowercase ASCII letters, digits, underscores or hyphens for a name, starting with a letter or digit. The name `parent` is reserved. Messages and optional role `instructions` each allow 64 KiB. A parent can keep 256 named children with up to 64 queued messages per working child. A run can have four children working at once across all levels. Each delegated turn has a 15-minute budget. If capacity is exhausted, wait for progress or close idle conversations before sending more work.

New children inherit the parent's model and reasoning setting. Creation accepts a configured `model` ID on the same provider, a supported `effort` and a `profile`. The default `main` profile uses the parent grant. `read_only` limits descendants to inspection and task management. `review` asks for a decision on operations such as file writes even under Full control and cannot delegate further. User approvals remain bound to the exact operation. Child messages never authorize protected dotenv access. Plan mode retains its project restrictions.

The optional `report` rule persists for the named child. `final` reports when its queue drains, `every_turn` reports after each assignment and `never` suppresses successful automatic reports. Explicit messages and failures still reach the parent. Reports contain up to 16 KiB of final text, a truncation flag, state and reported token counts. Request specific details from the same child when a report is shortened. The parent consumes reports between model calls or through `wait`. If it tries to finish early, Optimal waits for outstanding work and lets the parent incorporate the results. Stop the parent to cancel all of its workers.

## Manual recovery

- Preserve both the current file and the recovery record. Open the record with a trusted local editor and use its `path` field to locate the original workspace path.
- Compare the current bytes with `original_sha256` and `proposed_sha256`. A matching hash means the current file has the complete original or intended contents. If neither matches, extract the JSON `original` value to a separate UTF-8 file, preserving any BOM and line endings. Verify its hash against `original_sha256` before using it.
- Compare the recovered copy with the current file and merge or restore the changes you want. Keep any later external save. After recovery or after confirming the current contents are correct, move the recovery record outside the workspace. Re-read the file to obtain a current revision.

## Verification

Run the locked tests on Windows with Git for Windows, ripgrep, a local NTFS checkout and permission to create loopback listeners.

~~~powershell
cargo test --locked -p optimal-workspace --features desktop --lib -- --test-threads=1
~~~

The tests cover paths outside the project, live commands, Git index preservation, revision conflicts and undo.
