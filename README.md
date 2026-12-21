# Optimal

Optimal is a native Rust coding agent for Windows, macOS and Linux. The desktop app hosts the agent, integrated terminal, scheduled workflows and local SQLite conversation history.

## Install and connect

Check [GitHub Releases](https://github.com/Ronitdoes/Optimal-harness/releases) for the packages published for your version. Download the package and its matching `.sha256` file. If a package is missing, see [Build from source](#build-from-source).

| Target | Package | Installation |
| --- | --- | --- |
| Windows 11 x64, build 26100 or later | `optimal-<version>-windows-x64-setup.exe` | Run Setup and open Optimal from Start. |
| macOS 15 or later on Apple silicon | `optimal-<version>-macos-arm64.dmg` | Open the image and drag Optimal to Applications. |
| Ubuntu 24.04 amd64 with Wayland | `optimal-<version>-linux-amd64.deb` | Run `sudo apt install ./optimal-<version>-linux-amd64.deb` with the actual filename. |

**Verification status.** These are build targets. Full parity still requires passing native reports for all three packages from one commit, including macOS command cancellation. CI previews are for testing. Local Windows installers are unsigned. Public macOS distribution requires signing and notarization.

Before installing, verify your download from its directory. Substitute the actual version. In PowerShell, compare the result with the value in the checksum file.

```powershell
Get-FileHash -LiteralPath '.\optimal-<version>-windows-x64-setup.exe' -Algorithm SHA256
```

```sh
# macOS
shasum -a 256 -c 'optimal-<version>-macos-arm64.dmg.sha256'
# Ubuntu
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

Run `cargo run --locked -p optimal-desktop -- --parity-smoke` to check permissions, file access, commands, terminal input, scheduling, local API startup and restore in a temporary profile. This uses an offline model.

The [Rust workspace workflow](.github/workflows/workspace.yml) runs native checks on every pull request. Before publishing, run it manually on the release commit or push a version tag such as `v1.2.3`. For Windows, build the installer on a clean checkout of that commit. Stage the installer and checksum in a GitHub draft release named with the version tag. Set the draft target to the full commit SHA before pushing the tag. The workflow downloads the staged files and tests the installed application on a fresh Windows runner.

Alternatively, set `OPTIMAL_WINDOWS_PACKAGE_RUNNER` to the label of a disposable desktop runner with Inno Setup 7.1.1 and a graphical session. That runner builds the installer directly. Set `ISCC_PATH` there if the compiler is outside the default folder.

Use the packages that passed **Verify all three release packages**. The workflow checks the version, commit, checksums, permission menus and tool lists. Review native results and check live provider sign-in, shortcuts, layout and reopening with work in progress on each desktop. Publishing is separate.

See [architecture](docs/architecture.md), [native verification commands](docs/phases.md#native-verification) and [provider setup](docs/phase-1.md#connect-a-model-provider).

## Windows benchmarks for Optimal 0.1.7

Measured on Windows 11 x64 using [scripts/perf](scripts/perf/) against **Pi 1.6.0**, **OMP 19.1.1**, and **OpenCode 2.4.1** with a local scripted model. These historical numbers reflect the `0.1.7` (`a6d586d2…`) Optimal-only paired verification run (`target/perf/plan-verify/`); current workspace packages are version `0.1.10`.

### Overall Geometric Mean (6 Shared Tasks)

Shared tasks: `explore`, `fix`, `git`, `history`, `parallel`, `refactor`.

| Harness | Geometric Mean (ms) | Relative to Optimal |
|---|---:|---:|
| **Optimal desktop 0.1.7** | **114.86** | **1.00x** |
| Pi 1.6.0 | 584.67 | 5.09x slower |
| OMP 19.1.1 | 1,391.76 | 12.12x slower |
| OpenCode 2.4.1 | 4,095.43 | 35.65x slower |

Optimal uses **19.6%** of the fastest native Windows competitor's geometric-mean time (Pi 1.6.0).

### Per-Task Comparison (Median Total Time, ms)

| Task | Optimal 0.1.7 | Pi 1.6.0 | OMP 19.1.1 | OpenCode 2.4.1 |
|---|---:|---:|---:|---:|
| **Parallel reads** | **76.30** | 487.36 | 1,332.36 | 4,222.09 |
| **Bug fix** | **88.25** | 572.64 | 1,352.19 | 4,338.66 |
| **Ten-file refactor** | **141.29** | 371.61 | 720.23 | 2,101.52 |
| **Git inspection** | **107.10** | 829.88 | 1,687.58 | 5,475.79 |
| **History** | **124.39** | 638.51 | 1,563.15 | 4,894.27 |
| **Cancel (`cancel_ms`)** | **18.30** | 77.70 | 113.33 | 2,504.38 |
| **Exploration** | **181.20** | 726.86 | 2,123.24 | 4,573.48 |
| **Large search (50k files)** | **2,033.00** | 3,265.75 | incomplete | 9,582.99 |

- **Cold startup**: Optimal starts in **46.6–75.4 ms** across shared tasks vs. **282.0–562.7 ms** (Pi), **562.3–1,500.6 ms** (OMP), and **873.0–2,369.1 ms** (OpenCode).
- **Peak memory**: Optimal uses **20.5–26.0 MiB** working set vs. **91.6–118.0 MiB** (Pi), **252.4–287.8 MiB** (OMP), and **88.4–90.7 MiB** (OpenCode).

Measure the current Windows build with [desktop-memory.ps1](scripts/perf/desktop-memory.ps1). Commands and terminals can start additional processes.
