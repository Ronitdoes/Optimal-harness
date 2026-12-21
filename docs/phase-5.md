# Phase 5 · Windows release hardening

[All phases](phases.md) · [Architecture](architecture.md)

## Build and install

The installer requires native x64 Windows 11 build 26100 or later. Use local NTFS for the install, database, and workspaces, and a Windows desktop session with a working Direct3D driver. The release qualification matrix covers 24H2, 25H2, and 26H2 on x64. [Windows 11 release information](https://learn.microsoft.com/en-us/windows/release-health/windows11-release-information)

Follow the [Windows build setup](phase-0.md#reproduce-on-windows-x64). Install the Windows SDK shader compiler and set `GPUI_FXC_PATH` to the full path of the SDK's `fxc.exe` if it is outside `PATH`. Provision `ISCC.exe` from Inno Setup 7.1.1 with the appropriate license for the build. [Inno Setup downloads](https://jrsoftware.org/inno-setup/downloads)

```powershell
.\packaging\build-windows.ps1 -IsccPath 'C:\tools\Inno Setup 7\ISCC.exe' -Offline
```

The script writes `optimal-<version>-windows-x64-setup.exe` and its SHA-256 sidecar under `target\dist`. Compare the sidecar with `Get-FileHash -Algorithm SHA256` before running Setup. These local qualification artifacts are unsigned.

Run Setup as the Windows user who will use the app. The Start menu entry **Optimal** launches the installed desktop, which runs the service internally. The default install is `%LOCALAPPDATA%\Programs\Optimal`. Setup verifies the desktop executable before updating the shortcut. Earlier release files stay available until uninstall. Uninstall removes installed releases and the shortcut and preserves `%LOCALAPPDATA%\Optimal` and the OpenRouter entry in Windows Credential Manager.

## Upgrade and recover

Use **Models and providers → Automation → Back up conversations** before upgrading. Save the snapshot in a safe location. Finish or cancel runs, stop background commands, disable the API and schedules, then close Optimal. When upgrading from an older two-process build, stop the old service after its work finishes.

The destination directory must already exist. The backup includes committed data in SQLite's write-ahead log. It contains your local conversation and workspace history, so keep it where you keep other private backups.

Run the newer Setup over the existing install. First startup can take longer when SQLite builds the history index.

Use the [restore command](../README.md#back-up-and-restore-conversations) with a fresh profile. Verify the conversation history and review permissions before resuming work. Preserve the original profile and backup until verification is complete.

After a crash, check Activity and replay before repeating a write or shell command. A pending approval can be restored. An `outcome_unknown` entry means the workspace needs inspection because the tool may already have run. If an edit reports `recovery_required`, preserve both the target and its recovery record. [Session recovery](phase-3.md#recover-resume-and-replay) · [Manual edit recovery](phase-2.md#manual-recovery)

## Diagnostics and limits

Startup diagnostics are stored in `%LOCALAPPDATA%\Optimal\service.log` or the selected test directory. The desktop owns the runtime until exit.

The service allows four active runs, including runs awaiting approval. A fifth submission can be retried when a run finishes. Commands use a 32-process Windows Job Object with descendant cleanup. The default command timeout is 240 seconds. Requests can select 1 to 600 seconds. The runner captures up to 1 MiB of output and returns up to 48 KiB in the initial response. Desktop IPC frames are capped at 8 MiB. [Workspace limits](phase-2.md) · [Desktop history](phase-4.md#replay-and-recovery)

| Desktop permission | Behavior |
| --- | --- |
| **Read only** | File inspection and Git tools only. Edits and shell commands are disabled. |
| **Ask before edits** | File writes require approval. Shell commands are disabled. |
| **Ask before edits and commands** (default) | File writes and live Windows commands require approval. |
| **Full control** | Allowed writes and shell operations run without an approval prompt. |

File tools can access sensitive files anywhere on fixed local NTFS drives, including outside the selected project. Commands run as your Windows user and change live files. Plan mode disables command execution and file changes.

## Release qualification

Run the [native checks](phases.md#native-verification) and the [desktop service and approval smoke tests](phase-4.md#offline-verification) on local NTFS. Check deadline and output handling, mixed permissions, approval restarts, migration of older histories, and backup and restore. Use a fresh standard-user profile for setup checks and a separate scratch workspace for fixtures.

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

Invoke-DesktopCheck '--version' 'version'
Invoke-DesktopCheck "--instance $instance --data-dir `"$scratch`" --service-smoke" 'service-smoke'
```

| Check | Expected result |
|---|---|
| Clean install | Setup completes without a UAC prompt. The Start menu opens the installed desktop without a terminal and the runtime starts in the same process. |
| Upgrade | Setup blocks while the installed desktop is running. After shutdown, Setup updates the shortcut to the verified desktop executable. Existing history opens from the same state directory. |
| Failed upgrade | An injected payload verification failure leaves the previous Start menu target intact and launchable. |
| Uninstall and reinstall | Uninstall removes the release files and shortcut. Reinstall opens the preserved database and can still use the saved credential. |

To exercise the failed-upgrade path on a disposable profile, compile a fixture with `packaging/optimal.iss` using a distinct `OptPayloadId` and an intentionally wrong `OptDesktopHash`. Run it over a healthy installed release and verify the result before installing the real artifact.

Record each run's exact Windows build, installer SHA-256, and observed outcomes. Qualify the release only after the supported Windows configurations have passing records.

## Cross-platform release

The [workspace workflow](../.github/workflows/workspace.yml) runs tests for pushes to main and pull requests. Manually dispatch it on the tested revision to build the Ubuntu amd64 Debian package and Apple silicon disk image. The macOS job also smoke-tests the mounted app. Both jobs check SHA-256 files before uploading artifacts. A version tag alone does not start packaging.

Build the Windows x64 installer locally from the same revision. Check the two Unix `.commit` files against the tested SHA, confirm all three versions and verify the checksums. Attach each installer and its matching `.sha256` file to the release. Confirm the release tag resolves to the tested commit. Publication, signing and full native upgrade checks are separate from CI.
