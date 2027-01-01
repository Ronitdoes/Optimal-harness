# Optimal

**Six scripted tasks. Fastest on all six.**

Optimal is a local-first coding agent for Windows, macOS and Linux. Reproduce a bug, file it and test the fix from one chat.

[Download](https://github.com/Ronitdoes/Optimal-harness/releases) · [Quick start](#install-and-connect) · [Permissions](#session-permissions) · [Build](#build-from-source) · [Benchmarks](#windows-benchmarks)

## Windows benchmarks

![Median time on six scripted tasks comparing Optimal, Pi, OMP and OpenCode](docs/media/tasks.png)

Optimal 0.1.7 had the lowest median time on all six tasks. The benchmark measures agent overhead with a scripted model.

<details>
<summary>Historical results for Optimal 0.1.7 with a scripted model</summary>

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

</details>

## Browser Use

**Does the discount stick?** Watch Optimal apply `TRAIL20` to an $80 cart and verify the $64 total at checkout.

![Optimal’s browser pane showing Agent browsing and Take over as the cursor enters TRAIL20, clicks Apply and verifies the $64 total](docs/media/browser-use.gif)

Start with [`/browser`](docs/phase-2.md#managed-browser) or ask Optimal to open a site. Tabs stay open when the task finishes or you press **Stop**. Ask a follow-up in the same chat to continue on the current page. The **globe** hides or shows the pane. Use **×** while idle to close the browser.

Other chats can browse separately while your tabs stay open. If the saved profile is busy, the new browser uses a temporary profile with separate sign-ins. To share a page you opened yourself, choose **Give tab to agent** for that task. Use **Take over** to step in and **Return to agent** to resume.

## Computer Use

> File a high-priority bug with steps to reproduce the checkout issue.

![Optimal’s cursor moves between desktop issue fields, marks it high priority and creates issue 128](docs/media/computer-use.gif)

Choose **computer-use** from [`/skills`](docs/phase-2.md#computer-use) or ask a tool-capable model to open an app. No project required. Choosing the skill loads its tools immediately. Optimal can open and inspect an app in one operation, reuse the view returned after input and wait for a visible result. Each new task starts with a fresh view.

Choose **Stop** or press **Esc three times** within 1.5 seconds to cancel (in Optimal on Linux). Opened apps stay open.

*Both demos use scripted tool calls on local sample apps. Cursor motion is smoothed for playback.*

## Code and review

| Attach a file with `@` | Choose a permission level |
| --- | --- |
| ![Picking price.js in chat](docs/media/mention.gif) | ![Switching to Read only](docs/media/permissions.gif) |

Switch chats with **Ctrl+Tab**, inspect changes with **/plan**, or ask [subagents](docs/phase-2.md#subagents) to review code in parallel.

[Project skills](docs/phase-2.md#skills) · [MCP servers](docs/phase-2.md#mcp-servers) · [Schedules and local API](docs/automation.md)

## Install and connect

1. [Download a release](https://github.com/Ronitdoes/Optimal-harness/releases) and its matching `.sha256` file.
2. Verify the package, install it and open Optimal.
3. Use **/connect** to choose a provider and **/models** to pick a model.

**Try it offline** with **Models and providers → Automation → Run offline demo**.

<details>
<summary>Supported systems, installers and checksums</summary>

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

</details>

## Session permissions

| Project mode | File changes | Agent commands | Built-in Computer Use |
| --- | --- | --- | --- |
| Read only | Off | Off | Off |
| Ask before edits | Ask each time | Off | Off |
| **Ask before edits and commands** (default) | Ask each time | Ask each time | Ask each time |
| Full control | Automatic | Automatic | Automatic for desktop chats |

**Full control** also skips site approvals for ordinary HTTP(S) browsing in interactive desktop runs outside Plan mode. [Browser limits](docs/phase-2.md#managed-browser)

**File tools can read, write and delete files outside the project without another folder prompt.** Contents may reach the model and remain in history. Shell commands run as you, and file undo cannot reverse their effects. The interactive terminal runs independently of agent permissions.

<details>
<summary>Inspect context usage</summary>

![Context showing the Cache chart and token use for files, shell, thinking, HTTP and media, planning, notices and messages](docs/media/context.png)

</details>

### Back up and restore conversations

Choose **Back up conversations** in Automation or use the desktop executable as shown below. Store the backup in a private location. Restoring into a new profile resets file and shell grants and interrupts unfinished runs. Backups exclude project files and provider credentials.

```sh
optimal-desktop --backup-conversations conversations.sqlite
optimal-desktop --restore-conversations conversations.sqlite --data-dir restored-profile
optimal-desktop --data-dir restored-profile
```

## Build from source

Use Rust 1.101.0, the checked-in lockfile and Python 3.11 or later for package verification. Run the build on the target OS.

<details>
<summary>Build and verify on Windows, macOS or Ubuntu</summary>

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

</details>
