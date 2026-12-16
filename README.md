# Optimal

Optimal is a local-first coding agent for Windows with a desktop app and a Rust command-line harness. Connect a model provider, open a local project, and choose what the agent can read, edit, and run. The desktop stores chat history locally and starts its companion service when needed. Model requests go to your configured provider.

![Optimal desktop with the project sidebar and prompt composer](docs/media/optimal-desktop.png)

## Install on Windows

1. Download **optimal-0.1.1-windows-x64-setup.exe** and its SHA-256 file from [GitHub Releases](https://github.com/Ronitdoes/Optimal-harness/releases/latest).
2. Check the download with PowerShell. The hash should match the value in the SHA-256 file.

   ```powershell
   Get-FileHash .\optimal-0.1.1-windows-x64-setup.exe -Algorithm SHA256
   ```

3. Run Setup and open **Optimal** from the Start menu. Enter **/connect** in the prompt to connect a provider, then use **/models** to choose a model.

The installer requires Windows 11 x64 build 26100 or later. The installer in this release is unsigned. See the [Windows install guide](docs/phase-5.md#build-and-install) for build requirements, upgrades, and recovery.

## Work with a project

- **Set the workspace.** Open a project folder, start a chat, and choose the file and shell permissions for the session.
- **Plan before editing.** Enter **/plan** to prepare a read-only plan. Sessions with shell access can use scoped, read-only command inspection in the Windows sandbox.
- **Give the agent context.** Type **@** to select a project file, or use **+** to add media. Image input depends on the selected model.
- **Review what changed.** Inspect diffs, tool output, and approvals in the desktop. Reopen prior chats from the project sidebar.

![Optimal composer with Plan mode active and README.md attached](docs/media/optimal-composer.png)

### Enter Plan mode

![Recording of the Optimal command menu and entry into Plan mode](docs/media/plan-mode.gif)

### Attach a workspace file

![Recording of the Optimal file picker opened with @ and README.md added to the prompt](docs/media/attach-file.gif)

## Try the CLI offline

From a source checkout, run the built-in demo without a provider account.

```powershell
cargo run -p optimal-cli --locked --offline --no-default-features -- demo
```

Omit the offline flag the first time if Cargo needs to fetch dependencies.

## Build from source

Follow the [Windows toolchain setup](docs/phase-0.md#reproduce-on-windows-x64), then build the desktop and CLI together.

```powershell
cargo build --locked --release -p optimal-cli -p optimal-desktop --features optimal-cli/service --bins
```

For the installer, use the [packaging instructions](docs/phase-5.md#build-and-install). See the [architecture](docs/architecture.md), [native verification commands](docs/phases.md#native-verification), and [workspace permissions](docs/phase-2.md#files-commands-and-git) for details.

For provider setup and connection errors, see [Connect a model provider](docs/phase-1.md#connect-a-model-provider).

## Rust workspace

See [Windows performance benchmarks](docs/performance.md) to compare the CLI with Pi, OMP and OpenCode using a local scripted model.

The [CLI](apps/cli/) and [desktop](apps/desktop/) are separate applications. Shared code lives in [crates](crates/). See the [architecture guide](docs/architecture.md) for package ownership.

    cargo run -p optimal-cli -- demo
    cargo run -p optimal-desktop
    cargo test --workspace --locked
