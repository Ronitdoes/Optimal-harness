# Engineering guides

Optimal ships one native desktop executable per platform. GPUI owns the interface and a Tokio runtime hosts the service in the same process. The numbered guides follow subsystem boundaries. Start with [architecture](architecture.md) for the data flow.

| Guide | What to check |
| --- | --- |
| [Windows build](phase-0.md) | GNU toolchain, shader compiler, native probes and filesystem guarantees |
| [Agent and providers](phase-1.md) | Streaming, validation, bounded recovery and provider selection |
| [Workspace](phase-2.md) | File revisions, command supervision, permissions and undo |
| [Durable sessions](phase-3.md) | SQLite migrations, execution claims, branching and recovery |
| [Desktop](phase-4.md) | Snapshot handoff, paged history, context and terminal |
| [Deployment](phase-5.md) | Windows installation, upgrade checks and cross-platform publication |
| [Automation](automation.md) | Local API authentication, scheduling and background work |
| [Typography](typography.md) | Bundled fonts, Markdown rendering and shaping benchmarks |
| [Next-prompt suggestions](design/next-prompt-suggestions.md) | Composer next-prompt ghost text accepted with Tab |

## Proposed designs

| Design note | What it covers |
| --- | --- |
| [Agent capabilities](design/agent-capabilities.md) | Proposed browser-first computer use plus skills and MCP, orchestrator and cost meter; not implemented |
| [Voice dictation](design/voice-dictation.md) | Proposed in-app dictation using OS recognizers on Windows and macOS, a user-configured local engine on Linux, and system-dictation compatibility; not implemented |

## Native verification

Use the [Windows GNU setup](phase-0.md#reproduce-on-windows-x64) or [Unix build instructions](../README.md#macos-and-ubuntu). Run the [strict local checks](../AGENTS.md#verify-the-change) from the repository root. Add `--offline` to Cargo commands when dependencies are cached. Native tests need temporary directories, local IPC, loopback listeners, child processes and access to the platform credential store for disposable credentials.

The [workspace workflow](../.github/workflows/workspace.yml) runs packaging unit tests and Rust suites on Linux and Windows. Manual dispatch builds Linux and macOS packages. The Windows installer uses the [local packaging script](../packaging/build-windows.ps1). Test the installed application separately from unit tests.

For performance work, compare equivalent release builds using [paired trials](../AGENTS.md#check-performance-where-it-changes). The [Windows comparison workflow](../.github/workflows/performance.yml) runs independently.
