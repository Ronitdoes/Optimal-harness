# Optimal

Optimal is a local-first coding agent for Windows with a native GPUI desktop app (`optimal-desktop.exe`) and a Rust command-line harness (`optimal.exe`). Connect a model provider, open a local project, and choose what the agent can read, edit, and run. The desktop stores chat history locally in SQLite and manages its companion service automatically.

## Install on Windows

1. Download **optimal-0.1.4-windows-x64-setup.exe** and its `.sha256` sidecar from [GitHub Releases](https://github.com/Ronitdoes/Optimal-harness/releases/latest).
2. Verify the download in PowerShell:

   ```powershell
   Get-FileHash .\optimal-0.1.4-windows-x64-setup.exe -Algorithm SHA256
   ```

3. Run Setup and launch **Optimal** from the Start menu. Enter **/connect** in the prompt to connect a provider, then use **/models** to choose a model.

Requires Windows 11 x64 build 26100 or later. Local qualification installers are unsigned. See the [Windows install guide](docs/phase-5.md#build-and-install) for build requirements, upgrades, and recovery.

## Benchmarks vs. Other Harnesses

Measured on Windows 11 x64 using [scripts/perf](scripts/perf/) against **Pi 1.6.0**, **OMP 19.1.1**, and **OpenCode 2.4.1** with a local scripted model (3 warm-ups, 30 measured runs per task, 50,000-file generated search tree; see [target/perf/full/leaderboard.md](target/perf/full/leaderboard.md) and [docs/performance.md](docs/performance.md)).

### Overall Geometric Mean (6 Shared Tasks)

Shared tasks: `explore`, `fix`, `git`, `history`, `parallel`, `refactor`.

| Harness | Geometric Mean (ms) | Relative to Optimal |
|---|---:|---:|
| **Optimal** | **388.72** | **1.00x** |
| Pi 1.6.0 | 1,268.55 | 3.26x slower |
| OMP 19.1.1 | 2,833.82 | 7.29x slower |
| OpenCode 2.4.1 | 8,689.70 | 22.35x slower |

Optimal uses **30.6%** of the fastest competitor's geometric-mean time.

### Per-Task Comparison (Median / p95 / Startup / Peak Memory)

| Task | Optimal | Pi 1.6.0 | OMP 19.1.1 | OpenCode 2.4.1 |
|---|---:|---:|---:|---:|
| **Parallel reads** | **95.06 ms** (p95 108.80, 30.7 MiB) | 723.67 ms (95.2 MiB) | 1,480.53 ms (257.1 MiB) | 4,300.01 ms (88.9 MiB) |
| **Bug fix** | **317.64 ms** (p95 593.63, 34.7 MiB) | 824.86 ms (119.1 MiB) | 1,565.79 ms (249.7 MiB) | 4,630.51 ms (88.9 MiB) |
| **Ten-file refactor** | 935.92 ms (p95 3,434.14, 36.8 MiB) | **828.77 ms** (121.3 MiB) | 1,857.04 ms (261.4 MiB) | 4,937.76 ms (88.9 MiB) |
| **Git inspection** | **283.03 ms** (p95 1,179.40, 29.5 MiB) | 1,397.65 ms (96.3 MiB) | 2,479.03 ms (263.4 MiB) | 11,178.89 ms (88.7 MiB) |
| **History** | **313.78 ms** (p95 361.55, 29.7 MiB) | 2,504.47 ms (118.3 MiB) | 6,785.35 ms (270.2 MiB) | 20,701.77 ms (87.2 MiB) |
| **Exploration** | **1,374.66 ms** (p95 1,575.73, 31.5 MiB) | 2,406.42 ms (119.2 MiB) | 7,151.65 ms (260.8 MiB) | 18,923.11 ms (87.1 MiB) |
| **Cancel** | **357.05 ms** (p95 388.59, 28.6 MiB) | 374.41 ms (95.3 MiB) | 500.36 ms (240.2 MiB) | incomplete |

- **Cold startup**: Optimal starts in **75–168 ms** across tasks vs. **637–1,993 ms** (Pi), **1,293–5,341 ms** (OMP), and **1,850–7,107 ms** (OpenCode).

## Memory Footprint: Native Rust/GPUI vs. Electron

Electron-based coding apps bundle a full Chromium renderer, V8 JavaScript runtime, and Node.js backend, spawning multiple helper processes (main, GPU, renderer, utility/extension hosts) for each window.

Optimal is compiled to native x64 machine code with no browser engine or JS VM:

- **Desktop UI (`optimal-desktop.exe`)**: Rendered directly on Direct3D via [Zed GPUI](https://github.com/zed-industries/gpui) in a single GUI process, paired with one lightweight companion service (`optimal.exe`).
- **CLI / Service Peak Working Set**: **28.6–36.8 MiB** across all benchmarked workloads, compared to **87–89 MiB** (OpenCode), **95–121 MiB** (Pi), and **240–270 MiB** (OMP).
- **Measure on your machine**: Run [scripts/perf/desktop-memory.ps1](scripts/perf/desktop-memory.ps1) to sample `WorkingSetPrivate` across the full process tree of `optimal-desktop.exe` (+ `optimal.exe`) side-by-side against an Electron IDE.

## Work with a Project

- **Set the workspace.** Open a project folder, start a chat, and choose file and shell permissions for the session.
- **Plan before editing.** Enter **/plan** to inspect files and Git changes without shell access or file edits.
- **Review access before starting.** File tools can access sensitive files anywhere on fixed local NTFS drives, including outside the selected project. Commands run as your Windows user and change live files.
- **Give the agent context.** Type **@** to select a project file, or use **+** to add media (image input depends on the selected model).
- **Review what changed.** Inspect diffs, tool output, and approvals in the desktop. Reopen prior chats from the project sidebar.

## Try the CLI Offline

From a source checkout, run the built-in demo without a provider account:

```powershell
cargo run -p optimal-cli --locked --offline --no-default-features -- demo
```

Omit `--offline` the first time if Cargo needs to fetch dependencies.

## Build from Source

Follow the [Windows toolchain setup](docs/phase-0.md#reproduce-on-windows-x64) and set the GNU toolchain variables in PowerShell before running `cargo`:

```powershell
$env:RUSTUP_TOOLCHAIN = '1.100.0-x86_64-pc-windows-gnu'
$env:RUSTFLAGS = '-C link-self-contained=yes'
cargo build --locked --release -p optimal-cli -p optimal-desktop --features optimal-cli/service --bins
```

To build the Windows installer:

```powershell
.\packaging\build-windows.ps1 -IsccPath 'C:\Program Files\Inno Setup 7\ISCC.exe' -Offline
```

See [architecture](docs/architecture.md), [native verification commands](docs/phases.md#native-verification), [workspace permissions](docs/phase-2.md#files-commands-and-git), and [provider setup](docs/phase-1.md#connect-a-model-provider) for details.

## Rust Workspace

The [CLI](apps/cli/) and [desktop](apps/desktop/) are separate applications; shared code lives in [crates](crates/).

```powershell
cargo run -p optimal-cli -- demo
cargo run -p optimal-desktop
cargo test --workspace --locked
```
