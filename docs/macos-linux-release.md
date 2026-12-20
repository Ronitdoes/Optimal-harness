# Optimal desktop release plan for macOS and Linux

[Development phases](phases.md) · [Architecture](architecture.md) · [Windows release checklist](phase-5.md)

**Status — development preview.** Windows is the only supported desktop today. The macOS and Linux source builds share the Rust engine, GPUI interface, in-process service and SQLite history. Promote each platform independently once it passes the checks below.

## Run the development preview

Use an Apple silicon Mac with Xcode or Ubuntu 24.04 x86-64 with a Wayland session and working graphics driver. Install Rust through rustup. On Ubuntu install the build dependencies below.

```sh
sudo apt-get install build-essential pkg-config libfontconfig-dev libwayland-dev \
  libxkbcommon-dev libxcb1-dev libxkbcommon-x11-dev libvulkan1
```

From the repository root on either system, run the offline conversation with a fresh profile, then launch the desktop normally.

```sh
cargo build --locked -p optimal-desktop
scratch="$(mktemp -d)" || exit 1
target/debug/optimal-desktop --data-dir "$scratch" --service-smoke
target/debug/optimal-desktop
```

Use **Models and providers** to select a provider, save or remove a key, and choose a model. Saved keys use macOS Keychain or the unlocked default collection of a Linux Secret Service. If the store is unavailable, unlock it or launch Optimal with the provider's environment variable set. Saved keys take precedence. Keys are shared across profiles for the same OS user. The offline smoke test requires no key.

On macOS, data lives under `~/Library/Application Support/Optimal`. On Linux it lives under `$XDG_DATA_HOME/optimal`, defaulting to `~/.local/share/optimal`. An explicit `--data-dir` must be private to the current user (mode 0700). Use **Models and providers → Automation** for the offline demo and conversation backups.

**Project access.** Start a chat without a project or use the folder picker to select a project on local APFS or Linux ext4. Projects start read-only. Open **Workspace files** to browse, use `@` to attach a project file, or ask the model to read a file, search the project or inspect Git changes. The model can read sensitive files in that project. Select a narrow project directory. Access to `.env` and `.env.*` requires an explicit chat request naming each file and fresh approval per read. Only `.env.example` is exempt.

**Editing.** In a project chat, open **Read only** in the composer and choose **Ask before edits**. Review each proposed change before allowing it. Use the run summary to review the diff or undo changes. Keep other editors and sync tools paused during saves. Read [recovery and concurrency](#recovery-and-concurrency) before working on important files.

**Interrupted approvals.** Reopen the original chat after a restart. Review each pending request and choose **Allow** or **Deny**. Once all decisions are saved, choose **Resume run** to continue the interrupted turn. Only one window can resume that request. A denial stays in effect. If the project or model has changed, review the project before starting a fresh turn.

**Linux commands.** In a project chat, choose **Ask before edits and commands** to offer foreground commands. Review the program or script, arguments, working directory and timeout before allowing each request. Both direct programs and shell scripts run with your account's access. They can use the network, read sensitive files and change files outside the project. Optimal cannot undo those changes. Cancelling stops the processes but leaves changes already made. Keep commands disabled for untrusted projects.

macOS command execution remains disabled pending descendant cleanup qualification. The interactive terminal, background jobs, schedules, tray, external API and Copilot sign-in remain disabled on both systems. Native rendering, credential storage and installation still need qualification. No macOS or Linux installers are published by this change.

## Back up and restore conversations

Before upgrading, let active runs finish and select **Models and providers → Automation → Back up conversations**. Keep the resulting `backup-*.sqlite` outside the profile in a private location. The snapshot includes committed conversation history, tool output, workspace paths and edit records. It can contain sensitive text. It does not back up project files, provider credentials or app preferences.

You can also create and restore a snapshot from a terminal without starting a window or migrating the original database. On Ubuntu use `app=optimal-desktop`. On macOS use `app=/Applications/Optimal.app/Contents/MacOS/optimal-desktop`. Set `app` to the path of a local build if testing from source.

```sh
backup="$HOME/Optimal conversations.sqlite"
restored="$HOME/Optimal restored"
"$app" --backup-conversations "$backup"
"$app" --restore-conversations "$backup" --data-dir "$restored"
"```

For a custom source profile, append `--data-dir "$source_profile"` to the backup command. To restore a snapshot you already have, run only the restore command with that file. Use a trusted standalone Optimal snapshot on a local filesystem. The parent directories must exist. Both commands refuse to replace an existing destination, including an empty profile directory. If the snapshot has SQLite sidecars such as `-wal`, create a fresh backup from the original profile. Keep the sidecars with the original database.

After a successful restore, run `"$app" --data-dir "$restored"` and verify your chats. The app migrates only the copy. Its projects start read-only and unfinished runs are marked interrupted. Review the workspace before granting access or resubmitting work. An operation may already have changed files in the original project. Launching Optimal normally still opens the original profile.

For rollback, use the earlier binary with its own pre-upgrade snapshot in a separate profile. Keep the newer database and the original backup until you verify the older version can read the restored history.

## First release targets

| Platform | Proposed qualification environment | GitHub Releases asset |
| --- | --- | --- |
| macOS | Apple silicon, macOS 15 and the latest stable macOS, local APFS | `optimal-<version>-macos-arm64.dmg` |
| Linux | Ubuntu 24.04 LTS x86-64, GNOME Wayland, local ext4 | `optimal-<version>-linux-amd64.deb` |
| Windows | Existing [Windows 11 x64 matrix](phase-5.md#build-and-install), local NTFS | `optimal-<version>-windows-x64-setup.exe` |

Confirm the proposed minimum versions on native machines before announcing support. Start with one package per new platform to keep installation and recovery testing repeatable. Defer Intel Macs, Linux ARM64, X11, other distributions and additional package formats until separately tested.

The first stable ports should let a user connect a provider, open a project, plan, inspect Git changes, approve edits, undo them, run and cancel commands, and resume a conversation after restart. Treat tray residency, unattended schedules, external automation, interactive terminals, background jobs and Copilot sign-in as follow-ups where unqualified. Hide unavailable controls and omit unavailable tools from the model's schema. Keep backup and restore available independently of automation.

## Implementation order

### 1. Prove a real desktop build on both systems

- [Workspace CI](../.github/workflows/workspace.yml) defines Apple silicon and Ubuntu jobs with the pinned Rust toolchain, locked dependencies and [dependency checks](../scripts/check-boundaries.ps1). Both run tests and build the desktop. Linux also runs the [Wayland smoke test](../scripts/wayland-smoke.sh) under Weston.
- The [desktop manifest](../apps/desktop/Cargo.toml) shares GPUI and rendering dependencies. The pinned [GPUI Kit manifest](https://github.com/longbridge/gpui-kit/blob/244df25c7d591918fe74535de7020fdd9e19c98f/Cargo.toml) selects Wayland. Its [X11 feature](https://github.com/longbridge/gpui-kit/blob/244df25c7d591918fe74535de7020fdd9e19c98f/crates/kit/Cargo.toml) is optional with defaults disabled.
- [Startup](../apps/desktop/src/main.rs) shares the application entry point. Installer locks, native error dialogs and tray behavior remain Windows-specific. The preview defaults to reduced motion until native preferences are wired up.

**Exit check.** Run the following against a release build on each graphical desktop. Require a rendered, committed transcript from the actual application.

```sh
cargo build --locked --release -p optimal-desktop
target/release/optimal-desktop --version
scratch="$(mktemp -d)" || exit 1
target/release/optimal-desktop --data-dir "$scratch" --service-smoke
```

### 2. Make profiles and provider sign-in portable

- [Connection setup](../apps/desktop/src/services/connection.rs) uses Application Support on macOS and the [XDG data directory](https://specifications.freedesktop.org/basedir/latest/) on Linux. It checks Unix profile ownership and permissions before opening SQLite.
- [Credential operations](../crates/providers/src/credentials/mod.rs) use Windows Credential Manager, macOS Keychain or Linux [Secret Service](https://specifications.freedesktop.org/secret-service/latest/). To verify a native store with an isolated test entry, run `cargo test --locked -p optimal-providers native_credential_round_trip_and_delete -- --ignored` on macOS or Linux.

**Exit check.** Launch from Finder and the Linux app menu. Save, reload and clear a test credential. Test a locked store, a second launch, a restart with history, and a backup restored into an isolated profile. Check logs and SQLite for the test secret.

### 3. Port workspace access in two steps

**Read-only milestone implemented for preview.** The [Unix workspace](../crates/workspace/src/unix/mod.rs) exposes `list_files`, `read_file`, `search`, `git_status` and `git_diff`. The [runtime](../crates/runtime/src/service/backend.rs) rejects full control and checks platform-specific command grants at configuration and again when opening tools. The desktop starts without a selected project. The engine shares tool definitions, approval checks, read pagination and Git object decoding across platforms.

- Use exact project-relative paths, with `.` for the root. The reader pins an open directory for the run and checks each component, device and mount. It rejects links, special files, absolute paths, parent traversal and reserved metadata paths. Linux requires an ext-family filesystem, kernel mount IDs and `/proc/self/fd`. macOS requires local APFS.
- Text reads accept UTF-8 up to 1 MiB per file. Search respects project ignore rules, skips generated directories and lockfiles by default and reports incomplete coverage. Broad scans and the project attachment picker exclude protected dotenv files.
- Git inspection reads ordinary SHA-1 repositories with a local `.git` directory and v2 or v3 index. It compares raw bytes, including loose and packed objects, without launching Git, hooks or filters. Untracked files follow search exclusions. Worktrees with a `.git` pointer, submodules, unmerged indexes and binary patches are outside this preview.

**Editing milestone implemented for preview.** The [editing tools](../crates/workspace/src/unix/edit.rs) add `write_file`, `propose_edit`, `edit_file` and `delete_file` when enabled. Plan mode always retains inspection access only. Previews leave files unchanged. Every mutation requires approval. Use an existing parent directory and a fresh revision for replacement or deletion. New files use mode 0600. Existing files must be owned by the current user, readable and writable, with ordinary mode bits and no extended attributes. Protected dotenv writes, directory operations and batch changes are unavailable. The preview limits individual tool patches to 64 KiB.

#### Recovery and concurrency

The [writer](../crates/workspace/src/unix/publish.rs) takes advisory locks for each operation. Other programs can ignore them. Replacement briefly removes the live name while Optimal checks the moved original and installs the staged file. If another process creates the destination, Optimal leaves that file in place. A writer with an old open descriptor can still change the saved original. A completed save changes the file identity. Reopen the file before resuming work in another editor.

Each operation retains a private `.optimal-recovery-*` directory at the project root. A pending `.optimal-stage-*` directory blocks a second edit of the same path. These directories can contain sensitive data. Optimal excludes them from project tools and adds a local Git ignore rule inside them. Other programs and backups can still copy them.

1. If Optimal reports `recovery_required`, stop editing. Preserve the named directory and any live file separately before resolving the conflict.
2. Check `record.json` for the target path and before and after hashes. Compare `baseline` (saved bytes), `original` (the moved file), `next` (an unpublished replacement, if present) and the live file. A `committed` marker indicates that Optimal verified publication. A crash can leave some of these files absent.
3. Reconcile changes manually, verify the result, then move the pending directory to a private location outside the project. Keep recovery copies until you have verified the project and backups. The preview does not expire them automatically.

Undo checks all affected paths before applying changes and attempts rollback if a later file fails. It cannot guarantee an atomic multi-file transaction against other editors. Unix profiles migrate to SQLite schema 12 for the original mode, project identity and suspended run snapshots. Use a separate preview profile or back up older profiles before upgrading. Windows continues to use schema 11.

**Verification.** With Git installed, run `cargo test --locked -p optimal-workspace --features desktop --lib` and `cargo test --locked -p optimal-runtime --features desktop --lib -- --test-threads=1` on each target. Verify the desktop picker, file previews and approval flow on a native machine before promotion.

**Exit check.** Run shared fixtures against all three backends. Cover case and Unicode aliases, symlink swaps, hard links, stale revisions, simultaneous writers, interrupted writes, recovery and undo. Verify plan mode cannot mutate files or invoke a shell. Restore a pending approval after restart and prove two windows can apply it only once.

### 4. Qualify command execution separately

**Linux preview implemented.** The [Unix runner](../crates/workspace/src/unix/command.rs) accepts `sh` with a command for `/bin/sh` or `argv` with a program and literal arguments. It infers the mode when omitted. Only an editable Linux project can opt in. Plan mode always omits commands. Working directories are opened relative to the pinned project. Each command gets a filtered environment, closed input, a 60-second default deadline (1–600 seconds) and up to 32 KiB each of stdout and stderr. Truncation is flagged. Command changes have no recovery record.

The desktop launches a separate supervisor per command. It holds the project write lock, watches for a disconnected desktop, and terminates the process group even on normal exit. Linux also requires child subreaping and readable `/proc/self/task/*/children` to collect descendants that create another session. If Optimal reports `cleanup_unconfirmed`, writes and further commands stay locked in the running desktop. Check for surviving processes and review live changes before restarting. The command runs without a sandbox.

**macOS release blocker.** The prototype passes a socket to the command. If a descendant keeps it open after cleanup, Optimal reports unconfirmed cleanup and retains the project lock. A process can close that socket and escape the process group. Commands therefore remain disabled. The [escape fixture](../crates/workspace/src/unix/command/tests.rs) checks both inherited and redirected streams, reports a surviving fixture and retires it. Before enabling commands or promoting macOS, select `require_macos_cleanup` in the manual workflow or run the strict check below on a native Mac. A surviving child fails this check even with the permission switch hidden.

```sh
OPTIMAL_REQUIRE_MACOS_COMMAND_CLEANUP=1 cargo test --locked -p optimal-workspace \
  --features desktop --lib unix::command::tests -- --show-output
```

**Separate qualification.** The [Unix PTY](../apps/desktop/src/features/terminal/pty.rs) has descriptor, resize, EOF and shutdown checks. The [Unix socket](../crates/runtime/src/service/transport.rs) tests private permissions, stale socket recovery and competing listeners. Run the [desktop tests](../apps/desktop/src/services/automation.rs) for authentication, revocation and replay rejection before enabling automation. Interactive terminal and external automation controls remain hidden. Adapt the Windows pipe-based benchmark client separately.

**Exit check.** Exercise approval denial, quoting, paths with spaces, a filtered test secret, large output, timeouts, cancellation and application exit with running descendants. Confirm no unexpected children survive and subsequent runs can acquire the lease after successful cleanup.

## Package and promote each platform

### Internal packages

Use the [native package builder](../packaging/build_unix.py) on both targets. It checks the Rust toolchain, architecture and executable version, reads Cargo metadata, generates the launcher icon from [theta.svg](../apps/desktop/assets/theta.svg) and bundles the IBM Plex and OpenCode notices. Both platforms use the identifier `io.github.ronitdoes.Optimal`. Keep it stable across upgrades.

- On Ubuntu 24.04 amd64, install the build dependencies above plus `dpkg-dev` and `desktop-file-utils`. The builder analyzes the linked executable with [dpkg-shlibdeps](https://manpages.debian.org/bookworm/dpkg-dev/dpkg-shlibdeps.1.en.html), adds dynamically loaded desktop libraries, validates the launcher and checks the extracted files.
- On Apple silicon, use macOS 15 or later, Xcode command-line tools and `rsvg-convert` from `brew install librsvg`. The builder sets a macOS 15 deployment target, creates an ad-hoc signed `Optimal.app` and mounts the read-only disk image to check the app signature and version. Add `--mac-smoke` to exercise the offline conversation from the mounted app. Ad-hoc builds are for local testing only.

From the repository root, run the following on each target at the same clean commit. For development, `--debug` allows local edits and writes to `target/dist/debug`. Add `--offline` for cached Cargo dependencies.

```sh
python3 -B -m unittest discover -s packaging
python3 -B packaging/build_unix.py
cd target/dist/preview
shasum -a 256 -c ./*.sha256
```

### Qualify the packaged desktop

The [Rust workspace workflow](../.github/workflows/workspace.yml) checks debug packages for pushes and pull requests. A manual run builds release-mode previews and also [tests installation and removal](../packaging/check-ubuntu.sh) in a disposable Ubuntu container. Successful manual jobs retain the package, checksum, source commit and qualification report for seven days. The workflow does not publish releases or use Apple signing credentials.

The [qualification script](../packaging/qualify_unix.py) runs offline chats in temporary profiles. It checks that the project stays unchanged until approval, restarts with two windows, then verifies one dispatch, one completed run, a saved diff and one committed edit. It backs up committed WAL data, restores the 2,200-message fixture, compares all journal events and checks scroll restoration in the restored profile. Linux additionally exercises supervisor cancellation with a detached child and a filtered environment. The separate runtime tests cover migration from schema 11, interrupted approvals, concurrent restores and competing resume requests for both Allow and Deny.

The clean Ubuntu installation check creates a conversation in the default profile, takes a backup, removes and reinstalls the Debian package and restores into a separate directory. It verifies that the original history and backup retain their SHA-256 hashes throughout.

To reproduce the checks, generate the synthetic history on the target system. Keep the scratch directory on a supported local filesystem.

```sh
scratch="$(mktemp -d)" || exit 1
OPTIMAL_PHASE4_NATIVE_HISTORY="$scratch/history.sqlite" cargo test --locked \
  -p optimal-runtime --features desktop --lib native_history_fixture
```

On macOS, run `python3 -B packaging/build_unix.py --debug --mac-smoke --history "$scratch/history.sqlite"` to test the mounted image before ejecting it. On Ubuntu, install Weston, Xvfb, xauth, dbus-daemon and mesa-vulkan-drivers, then run the following.

```sh
python3 -B packaging/build_unix.py --debug
dpkg-deb -x target/dist/debug/optimal-*-linux-amd64.deb "$scratch/payload"
dbus-run-session -- bash scripts/wayland-smoke.sh "$scratch/payload/usr/bin/optimal-desktop" \
  "$scratch/history.sqlite" target/dist/debug/linux-qualification.json
```

Compare the executable SHA-256 in each `*-qualification.json` with the tested payload. Each launch records time to first frame, elapsed time and peak resident memory in bytes. Compare runs on the same platform, hardware and build profile. Software-rendered debug results do not establish release performance.

### Signing and promotion

On a trusted Mac with a Developer ID Application identity and a saved `notarytool` Keychain profile, the following opt-in command signs the app and DMG and **uploads the disk image to Apple** for [notarization](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution). It requires acceptance, staples the ticket, checks the mounted app and hashes the final DMG in `target/dist/notarized`. Keep the signing identity and profile outside pull request jobs.

```sh
python3 -B packaging/build_unix.py --identity "$DEVELOPER_ID_APPLICATION" \
  --notary-profile "$OPTIMAL_NOTARY_PROFILE" --mac-smoke
```

Compare the `.commit` files before pairing packages. Verify the checksums again after transfer. Complete all native acceptance checks before linking downloads.

| Target | Package acceptance checks |
| --- | --- |
| macOS | Bundle `Optimal.app` with a stable identifier, icon and minimum OS version. Sign with Developer ID Application and hardened runtime, create and sign the DMG, [notarize and staple it](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution). Verify Gatekeeper on a fresh Mac using the downloaded image. |
| Ubuntu | Build the Debian package on the oldest supported Ubuntu release. Include a desktop entry and icons. Derive runtime library dependencies from the binary and verify rendering, clipboard, file picker and keyring on a clean Wayland installation without development packages. |

1. **Internal build.** After steps 1–2, test the offline demo and provider chat. After step 3, exercise a real project. Record failures per platform and keep incomplete builds out of the stable download links.
2. **Public prerelease.** After step 4, build in trusted release jobs with signing credentials isolated from pull requests. Attach a SHA-256 sidecar for each final package. Run the same scripted project on all three systems, including diff review, command cancellation, long history and crash recovery. Record startup time and memory per OS as separate baselines.
3. **Stable release.** Verify clean install, upgrade from the prerelease, uninstall with history preserved, reinstall and recovery from a pre-upgrade backup. Record the tested OS, architecture, filesystem, display session, commit and checksums. Publish only passing assets. Update the [README](../README.md) and install guides with supported versions, permissions, missing features and recovery instructions.
4. **Rollback.** If a package loses data, leaks credentials or bypasses approvals, withdraw that platform's asset and direct users to the last qualified build if available. Preserve the affected profile for recovery. Restore a compatible backup into a separate directory before opening it with an older binary.
