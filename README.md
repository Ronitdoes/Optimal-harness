# Optimal

A native coding agent for Windows, macOS and Linux. Review file changes, run commands
and steer a conversation while the model responds. Optimal stores your sessions locally
and runs the agent and desktop interface in one Rust process.

[Download](https://github.com/Ronitdoes/Optimal-harness/releases) · [Installation](#install-and-connect) · [Windows benchmarks](#windows-benchmarks) · [Build from source](#build-from-source)

![Optimal on Windows showing four projects, the pricing discussion, price.test.js, workspace files and three passing tests in PowerShell](docs/media/workspace.png)

*An example storefront project in Optimal for Windows. The chats are sample data. The integrated terminal shows a real Node.js test run.*

## Review a change

Choose **New**, select a project and type `@` to include a file. Here the question is
why a storefront treats a price of zero as missing.

![Typing a question in Optimal and selecting price.js from the project file picker](docs/media/mention.gif)

Start with `/plan` to investigate. The agent can read files, search the project and inspect
Git changes. Plan mode blocks edits and shell commands even in a Full control session.

When you're ready to make changes, leave Plan mode and ask for a patch. With the default
permissions, you approve the edit and the test command separately. Open **Inspect output**
to check the exit status and see the diff alongside your staged and unstaged changes.

Press **Enter** to steer the active run or **Esc three times** within 1.5 seconds to stop it. Stopping leaves completed
changes in place. File undo checks for intervening edits before restoring a previous version.

After a run finishes in a focused window with an empty composer, Optimal can suggest a next
prompt as ghost text. Press **Tab** to insert it as editable draft text or **Escape** to
dismiss it; toggle **Next-prompt suggestions** in the model popover footer.

## Give Optimal project instructions

Put an `AGENTS.md` file at the root of the project you open in Optimal. For example,
you can tell the agent which test command to use and which generated files to leave alone.
Add `src/AGENTS.md` for conventions specific to `src/`. Mention a relative file path such
as `src/price.js` in your prompt to include that directory's guidance from the first turn.

Optimal refreshes the files before each model turn. Open **Context → Setup & rules →
Project instructions** to see the sources and estimated tokens used by the last request.
The selected model receives the included text, so keep secrets out of these files.
Project guidance cannot grant tool permissions or override approvals.
See [discovery and limits](docs/phase-2.md#project-instructions).

## Inspect the context window

Click the context indicator beside the model name to see how much of the window the
conversation uses. The panel breaks down messages, system instructions and tool definitions.
It shares the preview area with the file viewer, so the workspace tree and terminal stay in place.

![Context showing the Cache chart and token use for files, shell, thinking, HTTP and media, planning, notices and messages](docs/media/context.png)

*This 23-turn demo uses simulated token counts and cache activity to show how the panel works.*

## Why switch

| When you want to… | What Optimal gives you |
| --- | --- |
| Review a patch alongside your own work | Separate labels for proposed edits, staged changes and unstaged changes. Expand one file, inspect line numbers or copy its patch. |
| Protect an edit you made while the agent was working | File tools check the expected revision before writing. Turn-level undo checks for intervening edits before restoring files. |
| See what uses the context window | The Context panel shows token usage, cache activity and tool definitions. Open a schema when you need its details. |
| Try another approach | Fork a conversation to explore an alternative while keeping the original discussion. Both branches can still affect the same working files. |
| Resume interrupted work | A local SQLite journal retains messages, approvals and tool results. If the app lost a result after starting an operation, inspect the outcome before retrying. |
| Choose a model for each task | Connect OpenRouter, GitHub Copilot or a compatible endpoint. Adjust reasoning effort when the selected model supports it. |

**Local-first storage still leaves you in charge of what you share.** Conversations live on
your machine. A remote provider receives the prompts and context sent to its model, which
can include file contents and command output. Read the [permission guide](#session-permissions)
before opening a sensitive project.

## Windows benchmarks

Optimal had the lowest median time on each of six scripted tasks among the four native
Windows harnesses tested. Its geometric mean was about one fifth of Pi's.

![Median task times for Optimal, Pi, OMP and OpenCode. Optimal ranged from 76.30 ms for parallel reads to 181.20 ms for exploration.](docs/media/tasks.png)

| Harness | Mean task time¹ | Cold start | Peak working set | Cancel |
| --- | ---: | ---: | ---: | ---: |
| **Optimal 0.1.7** | **114.86 ms** | **46.6–75.4 ms** | **20.5–26.0 MiB** | **18.30 ms** |
| Pi 1.6.0 | 584.67 ms | 282.0–562.7 ms | 91.6–118.0 MiB | 77.70 ms |
| OMP 19.1.1 | 1,391.76 ms | 562.3–1,500.6 ms | 252.4–287.8 MiB | 113.33 ms |
| OpenCode 2.4.1 | 4,095.43 ms | 873.0–2,369.1 ms | 88.4–90.7 MiB | 2,504.38 ms |

¹ The score is the geometric mean of median times for exploration, a bug fix, Git inspection,
history, parallel reads and a ten-file refactor. Cancellation was measured separately.
The 50,000-file search was excluded because OMP timed out.

**How to read these numbers.** The [historical report](https://github.com/Ronitdoes/Optimal-harness/blob/e88bae95e02e942b4808987342c4281644d38db8/docs/benchmarks-desktop-2026-12-19.md)
used a scripted local model on Windows 11 x64. The reference results came from December 19,
2026. Optimal 0.1.7 came from a later verification run with 30 measured pairs per shared task.
Treat the comparison as directional. It measures harness overhead under controlled responses.
Live model speed, answer quality and time to first visible window are separate questions.
See the [benchmark scripts](scripts/perf/) for the current tooling.

**What will Task Manager show?** The table measures individual benchmark processes.
In a separate [Windows desktop test](docs/phase-4.md#historical-windows-benchmark-results)
with 10,000 saved messages, Optimal's sampled working set peaked at **130.20 MiB** while
paging and streaming. Expand the Optimal group in Task Manager to see the desktop process
separately from PowerShell, Cargo, Clippy and other tools it launched.

## Automate a recurring review

Set a saved conversation to **Read only**, then open **Models and providers → Automation**.
Name a workflow **Test coverage review** and give it a focused prompt.

> Review the current Git diff. For each changed behavior, point to a matching test or describe
> one missing case. Include file paths. Skip formatting-only changes.

Choose **Run now** to check the first result. Set the repeat interval to **60 minutes** for
an hourly review, or leave it blank for manual use. Results stay with the conversation.

Schedules run while the desktop is running, including while minimized. After a restart,
a missed interval runs once. Check the conversation's current permissions before scheduling.
For scripts, see the [authenticated local API](docs/automation.md#local-scripts).


## Honest trade-offs

- Shell commands run as your user — Optimal tracks project file undo, not arbitrary shell side effects.
- File tools can read, write, and delete outside the selected folder (within OS permissions and `.env` rules).
- Windows installers are unsigned and macOS disk images are not notarized.

## Install and connect

Check [GitHub Releases](https://github.com/Ronitdoes/Optimal-harness/releases) for the packages published for your version. Download the package and its matching `.sha256` file. If a package is missing, see [Build from source](#build-from-source).

| Target | Package | Installation |
| --- | --- | --- |
| Windows 11 x64, build 26100 or later | `optimal-<version>-windows-x64-setup.exe` | Run Setup and open Optimal from Start. |
| macOS 15 or later on Apple silicon | `optimal-<version>-macos-arm64.dmg` | Open the image and drag Optimal to Applications. |
| Ubuntu 24.04 amd64 with Wayland | `optimal-<version>-linux-amd64.deb` | Run `sudo apt install ./optimal-<version>-linux-amd64.deb` with the actual filename. |


Before installing, verify your download from its directory. Substitute the actual version. In PowerShell, compare the result with the value in the checksum file.

```powershell
Get-FileHash -LiteralPath '.\optimal-<version>-windows-x64-setup.exe' -Algorithm SHA256
```

On macOS, run the following from the download directory.

```sh
shasum -a 256 -c 'optimal-<version>-macos-arm64.dmg.sha256'
```

On Ubuntu, run the following from the download directory.

```sh
sha256sum -c 'optimal-<version>-linux-amd64.deb.sha256'
```

Enter **/connect** to choose a provider and **/models** to select a model. GitHub Copilot uses a device sign-in code. To try Optimal without credentials, open **Models and providers → Automation → Run offline demo**.

## Use an app on your computer

Ask a tool-capable model to “Open Notepad and type hello.” Optimal can launch the installed app, inspect its window and type into a blank document. You can also select **computer-use** from **/skills**. [Computer Use](docs/phase-2.md#computer-use) works in a regular chat without a project, extra profile, commands or MCP setup. On Windows, repeated edits and checkbox clicks can use a faster check of the window’s immediate controls.

For an existing Brave or Chrome window, try “Read the heading on the current page in Brave.” Keep the page visible so Windows can expose its controls. Optimal uses the selected window without requiring a browser extension.

The built-in Cua driver targets one window and uses background input so you can keep working in another app. Opening an app can bring it forward. Optimal checks each action and uses the fresh window state for the next step when available. You can ask it to append text to a plain field. It marks uncertain changes as unverified and pauses for protected prompts or conflicting user input. Some apps cannot accept background input.

The default mode asks before each desktop operation. Choose **Full control** in the shield menu to let Optimal complete the task without approval prompts. A compact **Optimal has control** badge shows an animated cursor. Press **Esc three times** within 1.5 seconds or choose **Stop** to take back control and cancel the run. On Linux, press Esc in Optimal. Opened apps stay open.

## Work with a project

- Select a project and start a chat. Use **@** for project files and **+** for attachments. Available media types depend on your model.
- Enter **/plan** to inspect files and Git changes with edits and shell commands disabled.
- Enter **/skills** to search built-in, project and profile skills. Add a `SKILL.md` with a name and description under `.optimal/skills/<name>/` to teach a reusable workflow. [Skill format and discovery](docs/phase-2.md#skills)
- Enter **/mcp** to browse servers configured in your profile’s `mcp.json`. Optimal supports local stdio and Streamable HTTP. Selecting an entry drafts a prompt. Connecting and calling tools each require approval, including in Full control. [MCP setup](docs/phase-2.md#mcp-servers)
- Click the **globe** beside the terminal button to [open the browser](docs/phase-2.md#managed-browser) without starting a chat. Enter an address or use **+** to open another tab. Optimal uses an installed Chrome, Edge, Brave or Chromium with a temporary profile. The globe hides and reopens the pane. **×** closes the manual browser and clears its profile.
- To share the current tab for one task, select **Give tab to agent**, review the site in the prompt box and send your instructions with a tool-capable model. **Take over** pauses the agent for manual input. **Return to agent** resumes it. When the task finishes or you press **Stop**, you keep the open tabs.
- For a fresh browser that closes with the task, close the manual browser and start a prompt with **/browser**. Try `/browser Open http://localhost:3000 and compare the home and search pages in separate tabs.` Review each new site before allowing access.
- Ask a tool-capable model to [delegate work to named subagents](docs/phase-2.md#subagents). For example, “Have two read-only subagents review the parser and its tests in parallel. Compare their findings.” Each child has its own conversation, uses the same project and respects the chat’s permissions. You can stop an individual child above the composer. Additional model requests count toward provider usage.
- Review file diffs, tool output and pending approvals. Reopen conversations from the sidebar.
- Open the integrated terminal from the toolbar or press **Ctrl + backtick**. Switch between PowerShell and cmd on Windows or your default shell and sh on macOS and Linux. Switching restarts the terminal. Commands you type there run independently of the agent permission menu.
- Open **Automation** to save prompts, schedule runs, manage the local API or run an advanced JSON request. See [desktop automation](docs/automation.md) for background behavior and scripts.

### Session permissions

Choose the permission level in the composer. For a review that should leave files
untouched, select **Read only**.

<img src="docs/media/permissions.gif" width="680" alt="Opening the permission menu in Optimal and switching from Ask before edits and commands to Read only">

| Project mode | File changes | Agent commands | Built-in Computer Use |
| --- | --- | --- | --- |
| Read only | Off | Off | Off |
| Ask before edits | Ask each time | Off | Off |
| **Ask before edits and commands** (default) | Ask each time | Ask each time | Ask each time |
| Full control | Automatic | Automatic | Automatic for desktop chats |

![Optimal on Windows waiting for permission to write optimal-demo.txt, with the proposed contents and Allow and Deny buttons visible](docs/media/approval.png)

*The offline demo pauses before writing a file. You can check the destination and contents before choosing Allow or Deny.*

Selecting a project sets the working directory. **File tools can read, write, and delete local files outside it without a folder prompt.** Their contents can reach the model and remain in history. Operating system permissions and protected-file checks still apply. Use local NTFS on Windows, APFS on macOS or ext4 on Ubuntu. The app can refuse links, special files and unsafe replacements.

Shell commands run as your user. They can change live files outside the project, and file undo cannot reverse shell effects. Scheduled workflows inherit the saved conversation’s permissions.

### Back up and restore conversations

Choose **Back up conversations** in Automation or use the desktop executable as shown below. Store the backup in a private location. Restoring into a new profile resets file and shell grants and interrupts unfinished runs. Backups exclude project files and provider credentials.

```sh
optimal-desktop --backup-conversations conversations.sqlite
optimal-desktop --restore-conversations conversations.sqlite --data-dir restored-profile
optimal-desktop --data-dir restored-profile
```

## Build from source

Use Rust 1.100.0, the checked-in lockfile and Python 3.11 or later for package verification. Run the build on the target OS.

### Windows x64

Follow the [Windows toolchain guide](docs/phase-0.md#reproduce-on-windows-x64) for GNU Rust and the Windows SDK shader compiler. The [installer](docs/phase-5.md#build-and-install) requires Inno Setup 7.1.1.

```powershell
. .\scripts\windows-dev-env.ps1
cargo build --locked --release -p optimal-desktop
.\packaging\build-windows.ps1 -IsccPath 'C:\Program Files\Inno Setup 7\ISCC.exe'
```

The helper script sets the GNU Rust toolchain, linker flags and shader compiler path described in the [Windows toolchain guide](docs/phase-0.md#reproduce-on-windows-x64).

### macOS and Ubuntu

On macOS, install the Xcode command line tools and `librsvg` for rendering the icon. On Ubuntu, install these build and desktop dependencies.

```sh
sudo apt update
sudo apt install build-essential pkg-config libfontconfig-dev libwayland-dev \
  libxkbcommon-dev libxcb1-dev libxkbcommon-x11-dev libvulkan1 mesa-vulkan-drivers \
  dbus-daemon gnome-keyring lsof dpkg-dev desktop-file-utils
```

On either system, run the following from a clean checkout. Packages and checksums go to `target/dist/preview/`.

```sh
cargo build --locked --release -p optimal-desktop
python3 -B packaging/build_unix.py
```

## Verify a build

See [architecture](docs/architecture.md), [engineering guides](docs/phases.md) and [contributor rules](AGENTS.md) for the embedded service, platform boundaries and strict local checks.

Run `cargo run --locked -p optimal-desktop -- --parity-smoke` to check permissions, file access, commands, terminal input, scheduling, local API startup and restore in a temporary profile. This uses an offline model.

The [Rust workspace workflow](.github/workflows/workspace.yml) tests Linux and Windows on pull requests and pushes to main. Run it manually to build the Debian package and smoke-test the macOS disk image. Build the Windows installer from the same commit and verify all three checksums before publishing.
