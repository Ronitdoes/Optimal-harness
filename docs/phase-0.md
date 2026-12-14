# Phase 0 · Foundation and Windows build

[All phases](phases.md) · [Architecture](architecture.md)

The workspace has one package with a GPUI-independent protocol library, a CLI, and an optional Windows GPUI binary. Both clients send the same typed, versioned command to a Tokio worker. Each demonstration emits a start event, five progress events and a completion event over a bounded channel with sequences 1 through 7.

## Reproduce on Windows x64

Run the native harness qualification suites on the Windows host, where the tests can create AppContainer profiles and Job Objects. Ordinary shell commands can use the [installed Windows toolchain](phase-2.md#installed-windows-runtimes).

Install Rustup and put the 64-bit compiler before any older MinGW installations on `PATH`. The Windows reference build uses [w64devkit 2.11.0](https://github.com/skeeto/w64devkit/releases/tag/v2.11.0) for C dependencies and native build tools. The Rust toolchain is selected by `rust-toolchain.toml`. Both debug and release desktop builds compile Direct3D shaders. Install the Windows SDK and set `GPUI_FXC_PATH` to the full path of its x64 `fxc.exe` if automatic detection fails.

The desktop uses [Zed GPUI 0.3.0](https://github.com/zed-industries/gpui/tree/fec8316f3b2a38c5b6b5c75c4b19c287a7114b04) and [GPUI Kit 1.0.0](https://github.com/longbridge/gpui-kit/tree/244df25c7d591918fe74535de7020fdd9e19c98f). Cargo fetches both Git revisions on the first build. Kit’s `gpui-pre` feature selects the official GPUI runtime. The upstream Windows backend defers power notifications to the foreground executor.

```powershell
rustup toolchain install 1.100.0-x86_64-pc-windows-gnu --profile minimal --component rustfmt --component clippy
$env:RUSTUP_TOOLCHAIN = '1.100.0-x86_64-pc-windows-gnu'

# Select the runtime libraries shipped with Rust for the GNU linker.
$env:RUSTFLAGS = '-C link-self-contained=yes'
$env:CARGO_PROFILE_DEV_DEBUG = '0'

# w64devkit 2.11.0 omits the import library for this Windows system DLL.
if ((gcc.exe -print-file-name=libktmw32.a) -eq 'libktmw32.a') {
    $imports = New-Item -ItemType Directory -Force -Path target/phase0-imports
    Push-Location $imports.FullName
    try {
        gendef.exe "$env:SystemRoot/System32/ktmw32.dll"
        if ($LASTEXITCODE -ne 0) { throw 'gendef failed' }
        dlltool.exe --dllname ktmw32.dll --input-def ktmw32.def --output-lib libktmw32.a
        if ($LASTEXITCODE -ne 0) { throw 'dlltool failed' }
    } finally {
        Pop-Location
    }
    $env:LIBRARY_PATH = $imports.FullName
}
cargo build --locked -p optimal-cli -p optimal-desktop --features optimal-cli/service

cargo run -p optimal-cli --locked -- events
cargo run -p optimal-cli --locked -- http
cargo run -p optimal-cli --locked -- sqlite
cargo run -p optimal-cli --locked -- files
cargo run -p optimal-cli --locked -- isolation
cargo run -p optimal-desktop --locked -- --smoke
```

Run the desktop command without `--smoke` to keep the window open. Click **Check responsiveness** while progress is streaming. Smoke mode verifies that the window renders multiple times while receiving events, checks the final sequence and exits automatically. Use a Windows session with a display and a working Direct3D driver. For the installed release build, see [Phase 5](phase-5.md#build-and-install).

The SQLite, filesystem and isolation probes accept a scratch parent as an optional argument. They create temporary files below that directory, which defaults to the current working directory. Choose a parent on the filesystem under evaluation. Use the debug build for the desktop check.

## What each probe checks

| Command | Evidence produced |
|---|---|
| `events` | JSON events with protocol version, run ID, sequence and payload. |
| `http` | Reqwest reads the first part of a local chunked response while the server withholds the second part. The fixture validates the complete body and has a five-second timeout. |
| `sqlite` | A blocking worker writes events in WAL transactions. A duplicate sequence is rejected and a reopened connection replays the exact event stream. |
| `files` | Two creators race to publish synced, staged bytes. Exactly one wins. The Windows check tests an in-place save and a same-bytes save by rename before acquiring the guard, then checks the effect of both saves with the guard held. |
| `isolation` | An AppContainer with zero capabilities reads a staged fixture and receives access denied on protected paths and writes. The TCP attempt must be denied or time out without reaching the host listener, which accepts unrestricted connections before and after the attempt. Closing the Job Object must terminate the reported descendant. |
| Desktop `--smoke` | A native GPUI window renders multiple times during the Tokio run and observes all sequenced events through completion. |

## Filesystem strategy

Create-if-absent stages completed bytes in the target directory and publishes with `std::fs::hard_link`. Linking introduces the final name in one operation and fails if that name already exists. It requires same-volume hard-link support. The probe tests the commit primitive in a fresh scratch directory. Workspace path authorization, link and junction handling, and crash durability remain separate qualification work. [CreateHardLinkW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-createhardlinkw)

The original prototype tested publishing a replacement while holding a Windows read handle. The guard blocked writes, saves by rename and the prototype's own replacement. The direct edit workflow instead holds an exclusive read/write handle and updates that same file, with a synced recovery record kept until commit or rollback. [Manual edit recovery](phase-2.md#manual-recovery)

The follow-up Windows x64 NTFS probe used `FILE_SHARE_READ | FILE_SHARE_DELETE`. An independent write encountered error 32 (`ERROR_SHARING_VIOLATION`). Ordinary replacement with `MoveFileExW` or `FileRenameInfo` encountered error 5 (`ERROR_ACCESS_DENIED`). With `FileRenameInfoEx` and POSIX replace flags, both the independent rename and the tool rename succeeded while the guard and a second reader held the original file open. The reader still saw the original bytes. This share mode cannot protect a replacement from a competing save by rename. [Tool contract](phase-2.md#files-commands-and-git)

Revision-checked deletion uses a handle with read and delete access that shares reads. The tool validates the revision and sets delete disposition on the same handle. A reader that shares delete access can keep the name pending until it closes. [Tool contract](phase-2.md#files-commands-and-git)

## Isolation strategy

The Windows candidate uses a temporary, capability-free AppContainer with an ACL grant on a staged read-only directory. The probe launches its own fixture executable in a kill-on-close Job Object via process creation attributes. It supplies only the Windows-required `LOCALAPPDATA` and `SystemRoot` environment entries and inherits no handles. Setup or verification failure returns an error and leaves tool execution unavailable. The runner only launches the probe fixture. [AppContainer isolation](https://learn.microsoft.com/en-us/windows/win32/secauthz/appcontainer-isolation), [Windows Job Objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)

The evidence covers the staged ACL, a protected sibling file, a reachable loopback endpoint and process-tree cleanup. Release qualification still needs a sanitized filesystem view for real repositories, testing of external network restrictions and the release checks in the roadmap.

## Verification record

Ran on November 22, 2026 on Windows x64, build 26300, with a local NTFS scratch directory. The locked debug build, formatting check, and Clippy with `-D warnings` passed under Rust 1.100.0. Cargo reported a future-compatibility warning in the transitive `proc-macro-error2` dependency.

| Check | Observed result |
|---|---|
| CLI and GPUI | CLI emitted sequences 1–7 in order. The native window rendered multiple times before consuming the completion event. |
| Streaming HTTP | The client consumed the first body part while the server held the second. |
| SQLite | Reopening the database reproduced all seven events. SQLite rejected a duplicate sequence. |
| NTFS create and replace | Exactly one hard link published. A write and a same-bytes rename before the guard were both detected. While guarded, both competing saves and the proposed replacement were blocked. The original bytes were preserved and the patch was printed as unapplied. |
| AppContainer and Job Object | The staged read succeeded. The protected read, protected write and staged write received access denied. The restricted loopback connection timed out while both host controls succeeded. The reported descendant was live in the job and terminated when its handle closed. |
