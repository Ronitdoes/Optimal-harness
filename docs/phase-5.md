# Phase 5 · Windows release hardening

[All phases](phases.md) · [Architecture](architecture.md)

## Build and install

The installer requires native x64 Windows 11 build 26100 or later. Use local NTFS for the install, database, and workspaces, and a Windows desktop session with a working Direct3D driver. The release qualification matrix covers 24H2, 25H2, and 26H2 on x64. [Windows 11 release information](https://learn.microsoft.com/en-us/windows/release-health/windows11-release-information)

Follow the [Windows build setup](phase-0.md#reproduce-on-windows-x64). Install the Windows SDK shader compiler and set `GPUI_FXC_PATH` to the full path of the SDK's `fxc.exe` if it is outside `PATH`. Provision `ISCC.exe` from Inno Setup 7.1.1 with the appropriate license for the build. [Inno Setup downloads](https://jrsoftware.org/inno-setup/downloads)

```powershell
.\packaging\build-windows.ps1 -IsccPath 'C:\tools\Inno Setup 7\ISCC.exe' -Offline
```

The script writes `optimal-<version>-windows-x64-setup.exe` and its SHA-256 sidecar under `target\dist`. Compare the sidecar with `Get-FileHash -Algorithm SHA256` before running Setup. These local qualification artifacts are unsigned.

Run Setup as the Windows user who will use the app. The Start menu entry **Optimal** launches the installed desktop, which starts the sibling service when needed. The default install is `%LOCALAPPDATA%\Programs\Optimal`. Setup verifies both binaries before updating the shortcut. Earlier release files stay available until uninstall. Uninstall removes installed releases and the shortcut and preserves `%LOCALAPPDATA%\Optimal` and the OpenRouter entry in Windows Credential Manager.

## Upgrade and recover

Finish or cancel active runs, close the installed Optimal windows, and run `optimal.exe service-stop` from the directory of the installed desktop. The service refuses shutdown while a run is active, including during an approval. Add `--instance <name>` for a separate instance. If a development instance uses the default service address and database, stop it before launching the installed desktop. To stop a foreground service that predates `service-stop`, use Ctrl+C. A managed older service can be closed from Task Manager after its runs have finished.

Before upgrading, save a SQLite snapshot to a new file outside the application directory. Use the CLI from the new build to make a backup when upgrading from a version without the backup command.

```powershell
$state = Join-Path $env:LOCALAPPDATA 'Optimal'
.\optimal.exe session (Join-Path $state 'sessions.sqlite') backup 'D:\Backups\optimal-before-upgrade.sqlite'
```

The destination directory must already exist. The backup includes committed data in SQLite's write-ahead log. It contains your local conversation and workspace history, so keep it where you keep other private backups.

Run the newer Setup over the existing install. First startup can take longer when SQLite builds the history index. If startup takes longer than eight seconds, the desktop shows that the service is still starting. Use **Refresh** when the log shows `ready`.

To inspect a snapshot, copy it to a fresh scratch directory as `sessions.sqlite`. Launch `optimal-desktop.exe --instance restore-check --data-dir <scratch-directory>`. The isolated instance can migrate the inspection copy when it opens. To restore a verified backup, close all desktop windows and stop the service for the destination instance. Move its current `sessions.sqlite`, `sessions.sqlite-wal`, `sessions.sqlite-shm`, and `sessions.sqlite.runner.lock`, where present, to a separate recovery directory. Copy the verified snapshot into the state directory as `sessions.sqlite` and start the desktop. Keep the original snapshot and the preserved database files until you verify the restored history.

After a crash, check Activity and replay before repeating a write or shell command. A pending approval can be restored. An `outcome_unknown` entry means the workspace needs inspection because the tool may already have run. If an edit reports `recovery_required`, preserve both the target and its recovery record. [Session recovery](phase-3.md#recover-resume-and-replay) · [Manual edit recovery](phase-2.md#manual-recovery)

## Diagnostics and limits

For a managed service, `%LOCALAPPDATA%\Optimal\service.log` and `service.log.1` each hold up to 256 KiB. A custom `--data-dir` keeps the logs there. Entries include startup stages, version numbers, and failure categories. They omit prompts, command arguments, output, workspace paths, and credentials. The first managed startup replaces legacy raw stderr logs. For a missing `optimal.exe`, repair the install. If the service exits before it can write a log, check access to the state directory and available disk space.

The managed service starts with the desktop's Windows environment and leaves the caller's output pipe free to close when the desktop exits. The service allows four active runs, including runs awaiting approval. A fifth submission can be retried when a run finishes. Commands use a 32-process Windows Job Object with descendant cleanup. Host commands have a four-minute deadline. Isolated proposal runs allow up to 120 seconds for setup and 45 seconds for execution. The runner captures up to 256 KiB of output and returns up to 48 KiB in the initial response. Desktop IPC frames are capped at 8 MiB. [Workspace limits](phase-2.md) · [Desktop history](phase-4.md#replay-and-recovery)

| Desktop permission | Behavior |
| --- | --- |
| **Shell off** | File writes require approval. Windows shell and isolated proposal tests are disabled. |
| **Shell on** | File writes, ordinary Windows shell commands, and isolated proposal tests require approval. |
| **Full control** | Allowed writes and shell operations run without an approval prompt. |

Ordinary commands run in the live workspace as your Windows user. They can reach files outside the workspace, including paths protected by the file tools, and their writes persist. `apply_patch` and `execute_command` with `use_preview: true` test an unapplied proposal in an isolated copy. The approval card shows which execution mode applies. [Workspace tool contracts](phase-2.md#files-commands-and-git)

## Release qualification

Run both [locked offline native suites](phases.md#native-verification) and the [desktop service and approval smoke tests](phase-4.md#offline-verification) on local NTFS. Check deadline and output handling, mixed permissions, approval restarts, version 2 history migration, and backup and restore. Use a fresh standard-user profile for setup checks and a separate scratch workspace for fixtures.

Open the directory containing the installed executables in PowerShell. Optimal Desktop launches as a GUI app without opening a terminal. Use redirected output and wait for the desktop process when running release checks.

```powershell
$instance = 'release-smoke-' + [guid]::NewGuid().ToString('N').Substring(0, 10)
$scratch = (New-Item -ItemType Directory -Path (Join-Path $env:TEMP $instance)).FullName

function Invoke-DesktopCheck([string] $Arguments, [string] $Name) {
    $stdout = Join-Path $scratch "$Name.out.log"
    $stderr = Join-Path $scratch "$Name.err.log"
    $process = Start-Process -FilePath .\optimal-desktop.exe -ArgumentList $Arguments `
        -RedirectStandardOutput $stdout -RedirectStandardError $stderr -PassThru
    if (!$process.WaitForExit(45000)) { throw "Desktop check $Name timed out." }
    Get-Content -LiteralPath $stdout, $stderr
    if ($process.ExitCode -ne 0) { throw "Desktop check $Name failed with exit code $($process.ExitCode)." }
}

.\optimal.exe --help
Invoke-DesktopCheck '--version' 'version'
try {
    Invoke-DesktopCheck "--instance $instance --data-dir `"$scratch`" --service-smoke" 'service-smoke'
} finally {
    .\optimal.exe service-stop --instance $instance
}
```

`WaitForExit` waits for the desktop process. The managed service stays available after the smoke window closes and is shut down separately.

| Installer check | Passing result |
| --- | --- |
| Clean install | Setup completes without a UAC prompt. The Start menu opens the installed desktop without a terminal and it connects to its sibling service. |
| Upgrade | Setup blocks while a desktop or service is running. After shutdown, Setup updates the shortcut to the new verified pair. Existing history opens from the same state directory. |
| Failed upgrade | An injected payload verification failure leaves the previous Start menu target intact and launchable. |
| Uninstall and reinstall | Uninstall removes the release files and shortcut. Reinstall opens the preserved database and can still use the saved credential. |

To exercise the failed-upgrade path on a disposable profile, compile a fixture with `packaging/optimal.iss` using a distinct `OptPayloadId` and an intentionally wrong `OptDesktopHash`. Run it over a healthy installed release and verify the result before installing the real artifact.

Record each run's exact Windows build, installer SHA-256, and observed outcomes. Qualify the release only after the supported Windows configurations have passing records.

On December 2, 2026, Windows 11 26H2 x64 build 26300.9974 passed 136 service tests and 173 desktop tests with zero failures. Each suite reported three ignored tests. The runs covered the fifth-run rejection, approval restoration through the history window feed, SQLite backup and schema migration, and recovery after an interrupted tool claim.

The desktop library and binary rerun passed 156 tests after the final process-launch changes. Native installer tests with a non-elevated account passed clean installation, an upgrade blocked by a running installed service, rejection of a bad payload before registration, migration of version 2 history, two-window approval recovery, and preservation of history across uninstall and reinstall. The piped desktop smoke returned while its managed service kept running, using a scratch data path with spaces and Unicode characters. The tested installer SHA-256 was `29ed72f36e162d11ea5694c3149336ce02f08f13f4038cae5153a53190f58ce0`.

The desktop console fix was verified on the same Windows build. Debug and release desktop binaries used the Windows GUI subsystem, and the release CLI used the Windows console subsystem. A same-version scratch upgrade preserved history and launched the desktop from its Start menu shortcut. Redirected version output, error output, and the offline smoke all returned the expected exit codes. The rebuilt installer SHA-256 was `8cd45c7f45549fd98229d077333dc06f659d2feb969531bacb4e4f89d3f0af98`.

| Windows configuration | Status |
| --- | --- |
| Windows 11 24H2 x64 (26100) | Pending native qualification. |
| Windows 11 25H2 x64 (26200) | Pending native qualification. |
| Windows 11 26H2 x64 (26300.9974) | Native suites and installer lifecycle passed December 2, 2026. |
