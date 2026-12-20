# Optimal

Optimal is a Windows coding agent. One desktop executable hosts the interface, agent runtime, workflows and local SQLite history. Commands started by tools can still create child processes.

See [Desktop automation](docs/automation.md) for workflows, script migration and tray behavior.

Experimental [macOS and Linux builds](docs/macos-linux-release.md#run-the-development-preview) support chat, project browsing, search, Git inspection and approved text edits with undo. Projects start read-only. Linux also offers individually approved foreground commands that run with your user access and can change files outside the project. See [internal packages](docs/macos-linux-release.md#internal-packages) for DMG and Debian build instructions. [Back up and restore conversations](docs/macos-linux-release.md#back-up-and-restore-conversations) before testing an upgrade. Windows remains the supported release.

## Install on Windows

1. Download **optimal-0.1.7-windows-x64-setup.exe** and its `.sha256` sidecar from [GitHub Releases](https://github.com/Ronitdoes/Optimal-harness/releases/latest).
2. Verify the download in PowerShell:

   ```powershell
   Get-FileHash .\optimal-0.1.7-windows-x64-setup.exe -Algorithm SHA256
   ```

3. Run Setup and launch **Optimal** from the Start menu. Enter **/connect** in the prompt to connect a provider, then use **/models** to choose a model.

Requires Windows 11 x64 build 26100 or later. Local qualification installers are unsigned. See the [Windows install guide](docs/phase-5.md#build-and-install) for build requirements, upgrades, and recovery.

## Benchmarks vs. Other Harnesses

Measured on Windows 11 x64 using [scripts/perf](scripts/perf/) against **fx 0.0.20 (WSL2/Linux)**, **Pi 1.6.0**, **OMP 19.1.1**, and **OpenCode 2.4.1** with a local scripted model (see [docs/benchmarks-desktop-2026-12-19.md](docs/benchmarks-desktop-2026-12-19.md)). Optimal desktop numbers reflect the latest `0.1.7` (`a6d586d2…`) Optimal-only paired verification run (`target/perf/plan-verify/`).

### Overall Geometric Mean (6 Shared Tasks)

Shared tasks: `explore`, `fix`, `git`, `history`, `parallel`, `refactor`.

| Harness | Geometric Mean (ms) | Relative to Optimal |
|---|---:|---:|
| fx 0.0.20 (WSL2/Linux) | 56.74 | 0.49x (2.02x faster) |
| **Optimal desktop 0.1.7** | **114.86** | **1.00x** |
| Pi 1.6.0 | 584.67 | 5.09x slower |
| OMP 19.1.1 | 1,391.76 | 12.12x slower |
| OpenCode 2.4.1 | 4,095.43 | 35.65x slower |

Optimal uses **19.6%** of the fastest native Windows competitor's geometric-mean time (Pi 1.6.0).

### Per-Task Comparison (Median Total Time, ms)

| Task | Optimal 0.1.7 | fx 0.0.20 (WSL2/Linux) | Pi 1.6.0 | OMP 19.1.1 | OpenCode 2.4.1 |
|---|---:|---:|---:|---:|---:|
| **Parallel reads** | 76.30 | **40.75** | 487.36 | 1,332.36 | 4,222.09 |
| **Bug fix** | 88.25 | **46.29** | 572.64 | 1,352.19 | 4,338.66 |
| **Ten-file refactor** | 141.29 | **101.79** | 371.61 | 720.23 | 2,101.52 |
| **Git inspection** | 107.10 | **61.81** | 829.88 | 1,687.58 | 5,475.79 |
| **History** | 124.39 | **58.54** | 638.51 | 1,563.15 | 4,894.27 |
| **Cancel (`cancel_ms`)** | 18.30 | **10.50** | 77.70 | 113.33 | 2,504.38 |
| **Exploration** | 181.20 | **48.03** | 726.86 | 2,123.24 | 4,573.48 |
| **Large search (50k files)** | 2,033.00 | **215.85** | 3,265.75 | incomplete | 9,582.99 |

- **Cold startup**: Optimal starts in **46.6–75.4 ms** across shared tasks vs. **33.2–38.4 ms** (fx WSL2), **282.0–562.7 ms** (Pi), **562.3–1,500.6 ms** (OMP), and **873.0–2,369.1 ms** (OpenCode).
- **Peak memory**: Optimal uses **20.5–26.0 MiB** working set vs. **91.6–118.0 MiB** (Pi), **252.4–287.8 MiB** (OMP), and **88.4–90.7 MiB** (OpenCode).

## Memory Footprint: Native Rust/GPUI vs. Electron

Electron-based coding apps bundle a full Chromium renderer, V8 JavaScript runtime, and Node.js backend, spawning multiple helper processes (main, GPU, renderer, utility/extension hosts) for each window.

Optimal is compiled to native x64 machine code with no browser engine or JS VM:

The performance figures above describe the previous release. Measure the current desktop with [desktop-memory.ps1](scripts/perf/desktop-memory.ps1). The script checks for a single Optimal process.

## Work with a Project

- **Set the workspace.** Open a project folder, start a chat, and choose file and shell permissions for the session.
- **Plan before editing.** Enter **/plan** to inspect files and Git changes without shell access or file edits.
- **Review access before starting.** File tools can access sensitive files anywhere on fixed local NTFS drives, including outside the selected project. Commands run as your Windows user and change live files.
- **Give the agent context.** Type **@** to select a project file, or use **+** to add media (image input depends on the selected model).
- **Review what changed.** Inspect diffs, tool output, and approvals in the desktop. Reopen prior chats from the project sidebar.

## Try the offline demo

Open **Models and providers → Automation → Run offline demo** to exercise the local agent and its arithmetic tools.

## Build from Source

Follow the [Windows toolchain setup](docs/phase-0.md#reproduce-on-windows-x64) and set the GNU toolchain variables in PowerShell before running `cargo`:

```powershell
$env:RUSTUP_TOOLCHAIN = '1.100.0-x86_64-pc-windows-gnu'
$env:RUSTFLAGS = '-C link-self-contained=yes'
cargo build --locked --release -p optimal-desktop
```

To build the Windows installer:

```powershell
.\packaging\build-windows.ps1 -IsccPath 'C:\Program Files\Inno Setup 7\ISCC.exe' -Offline
```

See [architecture](docs/architecture.md), [native verification commands](docs/phases.md#native-verification), [workspace permissions](docs/phase-2.md#files-commands-and-git), and [provider setup](docs/phase-1.md#connect-a-model-provider) for details.

## Rust Workspace

The [desktop](apps/desktop/) hosts the runtime. Shared code lives in [crates](crates/).

```powershell
cargo run -p optimal-desktop
cargo test --workspace --locked
```
