# Development phases

Use [Architecture](architecture.md) for the current design. Phases 0–5 cover the working product and its release process. Phase 6 describes expansion work.

| Phase | Guide or focus | Verification or exit criterion |
|---|---|---|
| 0 · Foundation | [Windows build and probes](phase-0.md) | Reproduce the native build, filesystem probes, and a responsive GPUI smoke run. |
| 1 · Harness | [Headless agent and provider transport](phase-1.md) | Complete the offline multi-step demo. Dispatch validated calls once on a clean stream and zero times on a failed stream. |
| 2 · Workspace tools | [File edits, permissions, and Windows shell](phase-2.md) | Verify direct edits and recovery, host commands and cancellations, and diff previews and live Git inspection. |
| 3 · Persistence | [SQLite sessions and approvals](phase-3.md) | Recover completed answers and pending approvals. Surface uncertain execution and claim a tool call at most once. |
| 4 · Desktop | [Build, launch, and reconnect](phase-4.md) | Exercise the core GPUI workflows, history paging, reconnect, and competing approval responses. |
| 5 · Release hardening | [Windows installer, diagnostics, and recovery](phase-5.md) | Qualify clean install, upgrade, uninstall, and recovery on the Windows 11 x64 release matrix. Verify runtime limits and the file and shell permission labels. |
| 6 · Expansion | macOS and Linux desktop qualification, additional providers, skills, MCP, interactive terminals, Git worktrees, and code indexing | Qualify each new platform and capability against the existing provider, permission, persistence, and recovery contracts. |

## Native verification

Use PowerShell and the [Windows build setup](phase-0.md#reproduce-on-windows-x64). These suites use temporary NTFS workspaces and need permission to start native test processes, named pipes, and loopback listeners.

```powershell
cargo test -p optimal-runtime --locked --offline --features service --all-targets -- --test-threads=1
cargo test -p optimal-desktop --locked --offline --all-targets -- --test-threads=1
cargo clippy --workspace --locked --offline --all-targets --all-features -- -D warnings
```

Before timed verification, warm the test build with `cargo test -p optimal-desktop --locked --offline --all-targets --no-run`. Run the service and desktop suites separately so each has its own time budget and results.

On December 21, 2026, Windows x64 workspace verification (GNU toolchain with `RUSTFLAGS=-C link-self-contained=yes`) recorded **417 passing tests, 0 failures, and 4 ignored tests** (`optimal-core`: 51, `optimal-providers`: 57, `optimal-workspace`: 85 + 2 ignored, `optimal-runtime`: 81 + 1 ignored, `optimal-desktop`: 92 + 1 ignored, `optimal-integration`: 48 agent + 3 persistence). Strict Clippy (`--workspace --locked --all-targets --all-features -- -D warnings`) runs in CI on Linux and macOS; locally on Windows it is blocked by missing MinGW `cc1.exe` during the `gpui` build script.
