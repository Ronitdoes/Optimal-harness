# QA harness stress-test verification

## November 29, 2026 clean baseline

The baseline tag `harness-audit-baseline-2026-11-29` identifies commit `d34433c2d3dbe02ce21292e6989098c86c32b162`. Its Git tree is `3cb5d43591957160c4c98b3fc3eedaaad2d4dc17` and the tar exported by `git archive` has SHA-256 `eff2db44fcbd769df10c55baad8e74abcbbd45893194ba43f669f7b7859d3264`. The run used Windows x64, NTFS, Rust and Cargo 1.100.0 for Windows GNU, WinLibs GCC 16.2.0, and Git for Windows 2.52.0.

| Locked offline suite | Library | CLI | Desktop | Agent integration | Total passed |
|---|---:|---:|---:|---:|---:|
| Service | 86 passed, 1 benchmark ignored | 1 | | 16 | 103 |
| Desktop | 86 passed, 1 benchmark ignored | 1 | 22 | 16 | 125 |

Both suites had zero failures and passed the stalled-leaf, full audit queue, scoped shell and Git, existing-file proposal, and AppContainer loopback regressions. The full test and benchmark logs are under the local `target/harness-audit-baseline-2026-11-29/` directory.

### Root and scoped startup

Both scopes passed on the same fixture. Each sample records three setup phases and a separate end-to-end command. The audit checked the same original workspace in both scopes.

| Copy scope | Sample | Source audit | Sandbox creation | Snapshot copy | End-to-end command |
|---|---:|---:|---:|---:|---:|
| `.` | 1 | 108.201 ms | 202.598 ms | 1,501.766 ms | 1.07 s |
| `.` | 2 | 179.168 ms | 214.590 ms | 888.617 ms | 1.42 s |
| `src` | 1 | 68.855 ms | 237.334 ms | 16.740 ms | 0.42 s |
| `src` | 2 | 70.880 ms | 177.604 ms | 15.799 ms | 0.35 s |

### Reproduction

With the [Windows GNU build setup](phase-0.md#reproduce-on-windows-x64) and populated Cargo cache, run the suites from a fresh NTFS extraction of the baseline. The fixtures require native Windows access to AppContainer profiles, Credential Manager, named pipes, and loopback listeners. If you set `OPTIMAL_TEST_SCRATCH_ROOT`, point it to an existing directory using an absolute path with backslashes for the junction fixtures.

```powershell
cargo test --locked --offline --features service --all-targets -- --test-threads=1
cargo test --locked --offline --features desktop --all-targets -- --test-threads=1
```

For the startup benchmark, set `OPTIMAL_SHELL_BENCHMARK_ROOT` to an absolute path to an NTFS workspace with 16 small files under `src` and 512 under a separate directory. Run the command once with `OPTIMAL_SHELL_BENCHMARK_PATH` set to `.` and once with it set to `src`. It measures startup and checks the shell result without imposing a performance threshold.

```powershell
cargo test --locked --offline --features service --lib workspace::tests::measure_shell_startup_on_windows_workspace -- --ignored --exact --nocapture
```

## Earlier November 29, 2026 overlay runs

The November 29 overlay totals below describe separate builds. The ACL and edit follow-up ran first. The subsequent bounded source audit added the stalled-leaf regression, bringing the totals from 102 to 103 service passes and from 119 to 120 desktop passes. The opt-in benchmark is excluded from those counts. [Current harness assessment](harness-audit-recheck-2026-11-29.md)

### November 29, 2026 bounded source audit

The Windows x64 run used Rust and Cargo 1.100.0 for Windows GNU, w64devkit 2.11.0, and an NTFS source archive of `261a40e6d23c96bfee3457c680866647c5de6800` with the harness overlay. The changed-source file hash manifest has SHA-256 `3efbf525cf6bc34ec9b497085b5c04f28a2683c15d3967bf0078aa28a14ef816`.

| Locked offline suite | Library | CLI | Desktop | Agent integration |
|---|---:|---:|---:|---:|
| `cargo test --locked --offline --features service --all-targets -- --test-threads=1` | 86 passed, 1 benchmark ignored | 1 passed | | 16 passed |
| `cargo test --locked --offline --features desktop --all-targets -- --test-threads=1` | 86 passed, 1 benchmark ignored | 1 passed | 17 passed | 16 passed |

The stalled-leaf fixture verified that cancellation and deadline expiry released the caller while the blocked read held its slot. It also verified that a waiting audit could use the slot after release. The full-queue and scoped shell and Git regressions passed in both suites.

#### Root and scoped startup

The opt-in benchmark passed for both copy scopes on the same synthetic workspace with 16 files under `src` and 512 elsewhere. Each sample measures the three setup phases together and a separate end-to-end command. The raw measurements describe this run.

| Copy scope | Sample | Source audit | Sandbox creation | Copy | End-to-end command |
|---|---:|---:|---:|---:|---:|
| `src` | 1 | 91.649 ms | 212.767 ms | 212.722 ms | 0.41 s |
| `src` | 2 | 72.213 ms | 202.980 ms | 17.557 ms | 0.36 s |
| `.` | 1 | 73.479 ms | 200.773 ms | 7,102.201 ms | 1.48 s |
| `.` | 2 | 110.696 ms | 206.065 ms | 887.905 ms | 1.43 s |

#### AppContainer loopback

Both suites passed the loopback fixture. The host control connection succeeded, and the AppContainer connection did not reach the listener.

### November 29, 2026 ACL and edit follow-up

Native Windows x64 verification used Rust and Cargo 1.100.0 for Windows GNU, w64devkit 2.11.0, and an isolated NTFS source archive at `261a40e6d23c96bfee3457c680866647c5de6800` with the harness changes applied. The SHA-256 of the changed-source file hash manifest was `6147c4f490bbc7fbc5b7b7520572eaa74d9ff83ba83574212e5b4b7ac2926264`.

| Locked offline suite | Library | CLI | Desktop | Agent integration |
|---|---:|---:|---:|---:|
| `cargo test --locked --offline --features service --all-targets -- --test-threads=1` | 85 passed, 1 benchmark ignored | 1 passed | | 16 passed |
| `cargo test --locked --offline --features desktop --all-targets -- --test-threads=1` | 85 passed, 1 benchmark ignored | 1 passed | 17 passed | 16 passed |

The regressions covered a full ACL queue under worker failure, cancellation, deadline expiry and receiver disconnection. The scoped shell and Git fixture confirmed that an unsafe ACL outside the copied directory blocks both tools. The edit fixture verified guidance, untouched source bytes, stale revisions, no-op edits and atomic creation of a new file.

#### Scoped shell startup

The opt-in benchmark passed for a synthetic NTFS workspace with 16 files in the selected `src` directory and 512 outside it. Each row contains phase measurements from one setup and a separate end-to-end command run. The fixture checks command success and records timings without a performance threshold.

| Sample | Source audit | Sandbox creation | Snapshot copy | End-to-end command |
|---|---:|---:|---:|---:|
| 1 | 78.565 ms | 267.155 ms | 349.455 ms | 0.48 s |
| 2 | 79.035 ms | 234.968 ms | 33.122 ms | 1.18 s |

#### AppContainer loopback

Both suites passed the loopback fixture. It verified that the host control connection succeeded and the AppContainer connection did not reach the listener.

## November 28, 2026 audit fixes

The native Windows x64 verification used Rust and Cargo 1.100.0 for Windows GNU, w64devkit 2.11.0, and a local NTFS source archive at `261a40e6d23c96bfee3457c680866647c5de6800` with the harness changes applied. The SHA-256 of the changed-source file hash manifest was `070e0ff043a121dcea9435dd10b2777ac7576154d523907cfd0bea9353f9d948`.

| Locked offline suite | Library | CLI | Desktop | Agent integration |
|---|---:|---:|---:|---:|
| `cargo test --locked --offline --features service --all-targets -- --test-threads=1` | 83 passed, 1 benchmark ignored | 1 passed | | 16 passed |
| `cargo test --locked --offline --features desktop --all-targets -- --test-threads=1` | 83 passed, 1 benchmark ignored | 1 passed | 17 passed | 16 passed |

The regressions covered manual approval without a database, durable approval recovery, concurrent branch runs, ordered parallel reads, scoped shell and Git copies with whole-source ACL checks, and Unicode output paging and eviction.

### AppContainer loopback

The earlier baseline timed out while waiting for the AppContainer test child. The final runs gave the fixture more startup time while retaining the child's 750 ms connection limit. Both suites passed the fixture. The host control connection succeeded and the AppContainer connection did not reach the listener.

## November 27, 2026 historical verification

Session `QA-7F3A9C` was rechecked on November 27, 2026 using native Windows x64 permissions and a local NTFS checkout. The build used Rust and Cargo 1.100.0, the repository’s w64devkit setup, and the working tree based on `b7febb0c70b85c6c98167a484d411e964e4bc69d`. The SHA-256 of the service-feature library test executable was `b877c7357fbc291e5e55721871242a9783e0f899cc6f74ee001bd59d82867c4e`.

The locked service-feature run passed **71 library tests and 14 integration tests**. The desktop-feature run passed those same tests plus **12 desktop tests**. The AppContainer, process, named-pipe, SQLite, and loopback fixtures ran with native Windows permissions. The provider checks used the offline provider and a local HTTP server.

```powershell
cargo test --locked --offline --features service --all-targets -- --test-threads=1 --nocapture
cargo test --locked --offline --features desktop --all-targets -- --test-threads=1
```

Use the [Phase 0 Windows build setup](phase-0.md) for the native compiler and linker configuration. Test workspaces use the ignored `target/qa-scratch` directory. The runner deletes its private copy on scope exit. The baseline comparison preserved the original QA files and pre-existing desktop edits. No test-created files appeared outside scratch locations in the final Git status.

### Scenario results

| ID | Observed result |
|---|---|
| T01 | Both results in a tool batch kept their IDs and payloads in the emitted events and the next provider request. |
| T02 | A nested write created its parents and read back the complete file. Competing writes published exactly one version. Abandoned pins removed empty directories created by the attempt and preserved directories with other data. |
| T03 | The AppContainer returned stdout and stderr. Its environment contained the seven configured keys and could include `PROMPT`, which `cmd.exe` creates itself. |
| T04 | A quoted batch returned exit 17 through the shell tool. The ledger fixture independently checked exits 0, 1, 2, 3, and 4. |
| T05 | Unicode mode round-tripped `café 東京 🧪` on stdout and stderr. Legacy redirection preserved its bytes. |
| T06 | Native `cmd.exe` repeated the tail of the ungrouped loop. The grouped loop emitted `alpha`, `beta`, and one `TAIL_ONCE` through both native `cmd.exe` and the harness. |
| T07 | Direct and nested batch invocations succeeded. The parent continued after calling a quoted child path. |
| T08 | Nested literal `2>&1` and escaped `2^>nul` passed. The harness matched the native output and exit status. Redirection files stayed in the copy. |
| T09 | Missing files and directories returned `not_found`. An actual NTFS ACL denial returned `permission_denied`, and a protected path returned `denied`. |
| T10 | Read-line, shell-input, and copy-size failures returned `limit_exceeded` alongside their existing guidance. Bounded capture reported truncation. |
| T11 | An invalid regex and zero start line returned `invalid_argument`. The workspace run accepted a subsequent valid call. |
| T12 | Competing saves invalidated the stale revision and preserved the saved bytes. A valid preview was exercised in the copy. |
| T13 | ASCII byte offset 1 returned `NTRUSTED`. BOM-aware offsets, emoji boundaries, invalid offsets, and exact page reconstruction passed. |
| T14 | Traversal, credential paths, alternate streams, hard links, and junction writes were rejected. Renaming a pinned directory failed, and the mutation lease stayed held through runner cleanup. |
| T15 | The directive-like tool result retained its `tool` role and original call ID when sent to the scripted provider. |
| T16 | The agent continued across 45 tool calls in nine turns. Cancellation and subsequent recovery preserved recorded outcomes. |
| T17 | The local fixture recorded estimated inputs of 101 and 214 tokens and preserved the task instructions through forced compaction. |
| T18 | Compaction kept the original task, steering, and latest tool batch. Oversized output was retrievable with its original call ID. A budget below the required context produced a context-limit outcome. |
| T19 | The injected withdrawal bug failed 5 of 13 checks. The correction passed all 13 in a fresh sandbox copy, including persistence across separate `cmd.exe` invocations, overdraft rejection, and withdrawal to zero. The fixture uses an append-only TSV inside the copy. |
| T20 | Reopened and forked sessions retained history and task boundaries. The service rejected a concurrent run and kept independent session histories isolated. |
| T21 | Malformed, split UTF-8, truncated, and cancelled streams were exercised. Interrupted calls did not dispatch twice. Closing the job terminated the shell and its descendant. |
| T22 | Local HTTP fixtures covered 429, 500, and 502–504, bounded retries, duplicate headers, and interrupted streams. |
| T23 | The workspace stayed untouched while approval was pending. Competing replies produced one durable decision, and the operation dispatched at most once. |
| T24 | Replay measured two model turns and one tool dispatch in the loopback fixture. The sample below records observed timings and counts. |
| T25 | The source audit was checked against a fresh, identified build. Runtime regressions exercised the journal, workspace locks, Windows command tail, retries, and cleanup. |

### Measured replay sample

| Event | Duration | Provider requests | Retries | Provider-reported tokens |
|---|---:|---:|---:|---:|
| Model turn ending in a tool call | 21 ms | 2 | 1 | Unavailable |
| Tool dispatch | Under 1 ms | 0 | 0 | — |
| Model turn ending in an answer | 24 ms | 1 | 0 | 16 |

The model-turn counts cover completion requests. The fixture also made one catalog request. Durations include local HTTP transfer and fixture delays. The replay test verified that diagnostic events omitted its key, prompt, tool argument, and output.

## Windows command startup follow-up

The original desktop journal recorded 78.8 seconds for `echo RETEST_ALIVE`. The updated runner completed the same command on this NTFS checkout in 28.4 and 27.2 seconds. An isolated fixture with 147,000 generated files completed it in 20.1 and 19.1 seconds. The locked native service suite passed 87 tests, including checks for the shared setup and execution deadline and for changes to permissions on excluded files.
