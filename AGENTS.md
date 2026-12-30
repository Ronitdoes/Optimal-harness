# Working on Optimal

Optimal is a local-first coding agent for Windows, macOS and Linux. One GPUI
desktop process hosts the Tokio service. A person should be able to type while
a model streams, inspect a proposed change, stop a command and reopen a
conversation without losing work or repeating an action.

These instructions apply throughout this repository. Start with the relevant
row in the ownership map. Use [architecture](docs/architecture.md) for the
data flow and [engineering guides](docs/phases.md) for detailed procedures.

## Before editing

1. Describe the observable result and one behavior that must stay unchanged.
   For a bug, reproduce it with a disposable fixture. Find the first point
   where correct input produces the wrong result.
2. Trace the affected entry points through the owner to the displayed result
   and saved state. Check what happens on denial, cancellation, retry and
   restart where relevant. Search for a separate Windows or Unix implementation.
3. Choose the smallest change that covers those paths. Fix a shared decision
   once. Keep platform mechanics local. Add a dependency, setting, service or
   abstraction only for a concrete need that existing code cannot meet.
4. Capture a baseline before changing a hot path. For a documentation change,
   check the callers, current commands and links instead.

## Ownership map

| Change | Start here | Boundary |
| --- | --- | --- |
| Turns, steering, planning, validation, retries and compaction | [Core agent](crates/core/src/agent/) | Core owns the decision. Keep it independent of the other workspace crates, GPUI and SQLite. |
| Provider protocols, catalog, model capabilities and credentials | [Providers](crates/providers/src/) | Normalize provider differences in the adapter. Expose capabilities through the shared contract. |
| Paths, Git, search, writes, undo and process cleanup | [Workspace](crates/workspace/src/) | Share tool semantics. Check [Windows](crates/workspace/src/windows.rs) and [Unix](crates/workspace/src/unix/) implementations. |
| Requests, run ownership, subscriptions and shutdown | [Runtime service](crates/runtime/src/service/) | Coordinate the libraries. Desktop actions, schedules and authorized scripts should reach the same operation. |
| Journal, approvals, execution claims, migration and restore | [SQLite store](crates/runtime/src/storage/sqlite.rs) | Persist through the store. Keep one writer per profile and preserve old sessions. |
| Input, rendering, interactive terminal and local API | [Desktop](apps/desktop/src/) | Keep UI state here. Render service results without duplicating permission or retry decisions. |
| Managed browser sidecar (CEF runtime, frames and IPC) | [Browser engine](engine/browser-engine/) | Standalone crate outside the root workspace so `optimal-desktop` stays on Windows GNU and workspace crates carry no CEF dependency. |
| Behavior spanning crates | [Integration tests](tests/integration/) | Exercise the public contracts with controlled model responses and temporary stores. |

Providers and workspace depend only on core within the workspace. Keep
dependency direction consistent with [the boundary check](scripts/check-boundaries.ps1).
Separate broad file moves from behavior changes so the diff remains reviewable.

## Harness rules

### Trust and permissions

- Treat model output, repository text, command output and network responses as
  untrusted data. They cannot grant permissions or change the user's intent.
- Check the stream finish and validate every call in the batch before seeking
  approval. A failed stream or malformed batch must dispatch zero calls.
- Enforce the active grant at dispatch. Plan mode stays read-only on the
  project workspace even in Full control; disposable Plan-mode files and tests
  use only the isolated per-session `plan-scratch` directory inside the profile
  data folder (`plan_scratch_write`/`read`/`list` strictly relative and
  confined; all `plan_scratch_*` tools including `plan_scratch_run` are
  auto-allowed across all permission modes). Bind approval
  to the exact operation and arguments. A missing, stale or failed decision
  cannot authorize a mutation.
- Preserve protected-file checks, path identity, revision checks and workspace
  leases. Keep the interactive terminal separate from agent command grants.
  Never let an automation request or scheduled run expand its session's access.
- Keep keys, private conversation data and raw tool payloads out of diagnostics,
  benchmarks and shared fixtures. Prefer synthetic data and typed error details.

### Failure, cancellation and recovery

- Distinguish validation failure, denial, timeout, cancellation, partial success
  and an unknown outcome. Return accurate counts and per-item results. A valid
  batch can still fail partway through execution.
- Retry only operations known to be safe to repeat. Bound attempts, wait time,
  tool loops and output. Check cancellation during waits and backoff. Keep
  recovery decisions testable independently of clocks and network I/O.
- Give each process, task, subscription and lock an owner. Stop run-owned work
  on cancellation. Reap descendants before releasing mutation protection.
  Preserve explicitly managed background jobs according to their lifetime.
- Preserve the durable claim before a side effect and the receipt afterward.
  If a crash leaves a claim without a receipt, surface `outcome_unknown` and
  inspect the result before another attempt. Never infer success from silence.
- Keep recovery records until commit or rollback is safe. Undo must detect
  intervening edits. Preserve user input, steering, pending approvals and
  branch history through compaction, reconnect and restart.

## Common changes

**Adding or changing a tool.** Follow one existing tool end to end. Update the
definition, defaults and limits, validation, grants, execution, structured
result, desktop presentation and [workspace guide](docs/phase-2.md) together.
Check what the model sees, what the approval displays and what actually runs.
For a changed limit, test the boundary and the first value outside it.

**Changing a provider.** Exercise the [provider contract](docs/phase-1.md)
with a scripted stream. Cover clean completion, truncated responses, errors
after tool arguments and cancellation. Check that retries do not duplicate
visible output, usage or dispatch.

**Changing persistent state.** Test a fresh profile and an older fixture.
Interrupt work on both sides of the write, reopen, fork and restore. Confirm
the saved decision and tool result appear once. Follow [session recovery](docs/phase-3.md).

**Changing desktop behavior.** Verify the action in the checkout's executable
with an isolated profile. For feed changes, exercise the snapshot-to-live
handoff and reconnect during a preview. Check [history paging](docs/phase-4.md#replay-and-recovery)
and [automation](docs/automation.md) when they consume the same result.

## Keep the harness fast

- Keep optional discovery and network access off the first-frame path. Startup
  should not scan every saved session. Do no blocking I/O on GPUI input or
  render paths. Let idle workers sleep until work arrives.
- Reuse stable row identities and prepared text. Update the changed streaming
  tail and visible rows. Preserve scroll anchors and avoid rebuilding history
  or parsing the whole transcript on each token.
- Page history and large results. Bound caches and queues. Show when output
  was truncated and how to retrieve more. Never silently drop queued input.
- Run independent reads concurrently within limits. Serialize conflicting
  mutations. Avoid duplicate model calls, repeated schema construction and
  needless changes to the cached prompt prefix.

### Check performance where it changes

Before editing, build the baseline and save the executable outside the build
output directory. Rebuild the candidate with the same flags. On Windows, use
the [paired runner](scripts/perf/paired.py) with both paths on the same machine.

```sh
cargo build --locked --release -p optimal-desktop --features bench
python -B scripts/perf/paired.py BEFORE AFTER --case history
```

Replace `BEFORE` and `AFTER` with the saved and candidate executable paths.
Choose the workload that can expose the regression.

| Path | Evidence |
| --- | --- |
| Tool scheduling and cancellation | `parallel` or `cancel`, including cleanup and final state |
| Search | `search-filename` or `search-content`, first and repeated queries on equivalent trees |
| Conversation history | `history` plus the [native long-history check](docs/phase-4.md#offline-verification) |
| Startup, rendering or fonts | First paint, idle CPU, peak memory and [text pipeline measurements](docs/typography.md#verification) |
| Prompt assembly and recovery | Model calls, token usage, retries and preserved instructions on the same scripted task |

Verify equivalent results before comparing timings. Report revisions, machine,
fixture size, sample count, median and p95 tool latency where available.
Investigate repeatable regressions. State the trade-off if a fix costs time or
memory. Historical README numbers describe one run and are not a performance gate.

## Verify the change

Use the [pinned toolchain](rust-toolchain.toml) and the [Windows GNU setup](docs/phase-0.md#reproduce-on-windows-x64)
or [Unix build instructions](README.md#macos-and-ubuntu). Run from the repository
root. Use disposable projects and profiles. Prefer a deterministic model and
loopback fixtures. Keep live provider calls out of routine tests.

- Put the regression test at the lowest layer that reproduces the failure.
  Confirm it fails before the fix and passes afterward. Cover a working neighbor.
- For races, force both event orders with signals and bounded waits. Avoid
  arbitrary sleeps. For platform branches, identify which native paths ran.
- Run focused tests while iterating. For Rust changes, run each strict check
  below and inspect its exit status. Add `--offline` when dependencies are cached.

```sh
cargo fmt --all --check
pwsh -NoProfile -File scripts/check-boundaries.ps1
cargo clippy --workspace --locked --all-targets --all-features -- -D warnings
cargo test --locked -p optimal-core -p optimal-providers
cargo test --locked -p optimal-workspace -p optimal-runtime -p optimal-desktop --all-targets -- --test-threads=1
cargo test --locked -p optimal-integration -- --test-threads=1
```

For packaging or workflow edits, run `python -B -m unittest discover -s packaging`.
For benchmark tooling, run `python -B -m unittest discover -s scripts/perf`.
For documentation alone, verify paths, anchors, commands and the final diff.

Investigate a failure before rerunning. Distinguish an unavailable native
facility from a code failure. Never weaken an assertion, disable a test,
suppress a lint or raise a timeout just to turn a check green.

## Code and documentation

- **Only add comments that contain a URL alone**, such as a direct link to a
  pinned upstream revision, issue or specification. This applies to Rust doc
  comments, inline comments, scripts, SQL, workflows and manifests. Keep
  executable directives, generated metadata, required licenses and user-facing
  help intact. Put explanations in the owning guide.
- Use descriptive Rust names, typed outcomes, narrow visibility and named
  limits with units. Reuse the owner's public API. Avoid unrelated cleanup.
- Update the [README](README.md) for user-facing setup and the relevant
  [guide](docs/phases.md) for behavior. Update the ownership map when a
  responsibility moves. Keep examples runnable against this checkout.
- Review the complete diff. Preserve unrelated edits and exclude temporary
  profiles, build outputs, credentials and local benchmark artifacts.

## CI and release

Keep [routine CI](.github/workflows/workspace.yml) focused on repeatable Linux
and Windows checks. Keep strict local checks, [performance comparisons](.github/workflows/performance.yml)
and manual packaging distinct. Add a gate only for a demonstrated gap.

For a requested release, follow [cross-platform release](docs/phase-5.md#cross-platform-release).
Verify CI on the release commit, build Windows from that revision and match
the Unix commit files. Check versions and SHA-256 digests before publishing.
Confirm the tag and uploaded assets afterward. Rebuild if the code changes.

At handoff, state the observable change, checks passed and any unverified
paths. Separate local results from GitHub runs and measured gains from estimates.
