# Optimal

The native coding agent that boots in 50 ms, fits in 26 MiB, and refuses to trash your repo.

Most coding agents are terminal wrappers or Electron apps that spend half a second booting,
eat 100–300 MiB of RAM, and treat your working tree like a scratchpad. Optimal is a native
Rust + GPUI desktop app built around one rule: **fast to run, safe to trust, easy to inspect.**

[Download](https://github.com/Ronitdoes/Optimal-harness/releases) · [Benchmarks](#numbers-not-adjectives) · [Build from source](#build-from-source)

---

## Numbers, not adjectives

Measured on Windows 11 x64 (`scripts/perf`, scripted local model, 6 shared tasks):

| Harness | Geometric Mean | vs Optimal | Cold Start | Peak RAM | Cancel |
| --- | ---: | ---: | ---: | ---: | ---: |
| **Optimal** | **114.86 ms** | **1.00×** | **46.6–75.4 ms** | **20.5–26.0 MiB** | **18.3 ms** |
| Pi 1.6.0 | 584.67 ms | 5.09× slower | 282–563 ms | 91.6–118.0 MiB | 77.7 ms |
| OMP 19.1.1 | 1,391.76 ms | 12.12× slower | 562–1,501 ms | 252.4–287.8 MiB | 113.3 ms |
| OpenCode 2.4.1 | 4,095.43 ms | 35.65× slower | 873–2,369 ms | 88.4–90.7 MiB | 2,504.4 ms |

*These measurements are from the historical 0.1.7 run (`a6d586d2…`). Reproduce with [scripts/perf](scripts/perf/).*

---

## Why switch

**It stays out of your way until you need control.**
Review changes before approving them. File tools check the expected file
revision through pinned handles, write a synced recovery record before touching disk, and keep
turn-level undo separate from shell side effects. Protected `.env` files require explicit approval for reads even in Full control.

**It doesn't hide what it's sending to the model.**
Open the Context panel to see where every token went (Files, Shell, Thinking, Messages, Setup),
your actual prompt cache hit rate, an adaptively bucketed timeline across long sessions, and the
exact JSON schema of every tool.

**Crash-proof local history.**
Everything lives in a local SQLite journal — messages, approvals, tool claims, branches, and
compaction checkpoints. Restart, fork a branch, resume a pending approval, or back up the whole
database in one file.

**Bring your own models.**
`/connect` to OpenRouter, GitHub Copilot, or your own OpenAI-compatible/Anthropic/Gemini endpoint.
Edit or add models live without restarting. Run offline with the built-in demo when testing.

**Built-in workbench, no tab juggling.**
Integrated ConPTY/PTY terminal, persistent background processes with port-owner lookup, HTTP
requests without shell quoting, scheduled workflows, and an authenticated local automation API.

---

## Honest trade-offs

- Shell commands run as your user — Optimal tracks project file undo, not arbitrary shell side effects.
- File tools can read outside the selected folder (within OS permissions and `.env` rules).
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

## Work with a project

- Select a project and start a chat. Use **@** for project files and **+** for attachments. Available media types depend on your model.
- Enter **/plan** to inspect files and Git changes with edits and shell commands disabled.
- Review file diffs, tool output and pending approvals. Reopen conversations from the sidebar.
- Open the integrated terminal from the toolbar or press **Ctrl + backtick**. Switch between PowerShell and cmd on Windows or your default shell and sh on macOS and Linux. Switching restarts the terminal. Commands you type there run independently of the agent permission menu.
- Open **Automation** to save prompts, schedule runs, manage the local API or run an advanced JSON request. See [desktop automation](docs/automation.md) for background behavior and scripts.

### Session permissions

| Mode | File changes | Agent commands |
| --- | --- | --- |
| Read only | Off | Off |
| Ask before edits | Ask each time | Off |
| **Ask before edits and commands** (default) | Ask each time | Ask each time |
| Full control | Automatic | Automatic |

Selecting a project sets the working directory. **File tools can read local files outside it without a folder prompt.** Their contents can reach the model and remain in history. Operating system permissions and protected-file checks still apply. Use local NTFS on Windows, APFS on macOS or ext4 on Ubuntu. The app can refuse links, special files and unsafe replacements.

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
$env:RUSTUP_TOOLCHAIN = '1.100.0-x86_64-pc-windows-gnu'
$env:RUSTFLAGS = '-C link-self-contained=yes'
cargo build --locked --release -p optimal-desktop
.\packaging\build-windows.ps1 -IsccPath 'C:\Program Files\Inno Setup 7\ISCC.exe'
```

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
