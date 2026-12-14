# Development phases

Use [Architecture](architecture.md) for the current design. Phases 0–5 cover the working product and its release process. Phase 6 describes expansion work.

| Phase | Guide or focus | Verification or exit criterion |
|---|---|---|
| 0 · Foundation | [Windows build and probes](phase-0.md) | Reproduce the native build, filesystem and process isolation probes, and a responsive GPUI smoke run. |
| 1 · Harness | [Headless agent and provider transport](phase-1.md) | Complete the offline multi-step demo. Dispatch validated calls once on a clean stream and zero times on a failed stream. |
| 2 · Workspace tools | [File edits, permissions, and Windows shell](phase-2.md) | Verify direct edits and recovery, host commands and cancellations, and isolated proposal tests and Git inspection. |
| 3 · Persistence | [SQLite sessions and approvals](phase-3.md) | Recover completed answers and pending approvals. Surface uncertain execution and claim a tool call at most once. |
| 4 · Desktop | [Build, launch, and reconnect](phase-4.md) | Exercise the core GPUI workflows, history paging, reconnect, and competing approval responses. |
| 5 · Release hardening | [Windows installer, diagnostics, and recovery](phase-5.md) | Qualify clean install, upgrade, uninstall, and recovery on the Windows 11 x64 release matrix. Verify runtime limits and the host and isolated tool permission labels. |
| 6 · Expansion | Additional providers, skills, MCP, interactive terminals, Git worktrees, and code indexing | Qualify each new capability against the existing provider, permission, persistence, and recovery contracts. |

## Native verification

Use PowerShell and the [Windows build setup](phase-0.md#reproduce-on-windows-x64). These suites use temporary NTFS workspaces and need permission to start native test processes, AppContainers, named pipes, and loopback listeners.

```powershell
cargo test -p optimal-runtime --locked --offline --features service --all-targets -- --test-threads=1
cargo test -p optimal-desktop --locked --offline --all-targets -- --test-threads=1
cargo clippy --workspace --locked --offline --all-targets --all-features -- -D warnings
```

Before timed verification, warm the test build with `cargo test -p optimal-desktop --locked --offline --all-targets --no-run`. Run the service and desktop suites separately so each has its own time budget and results.

The December 3, 2026 Windows host verification recorded 158 passing service tests and 199 passing desktop tests, with zero failures and three ignored tests in each suite. Strict desktop Clippy passed.
