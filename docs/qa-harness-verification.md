# QA harness stress-test verification

Session `QA-7F3A9C` was rechecked on November 27, 2026 using native Windows x64 permissions and a local NTFS checkout. The build used Rust and Cargo 1.100.0, the repository’s w64devkit setup, and the working tree based on `b7febb0c70b85c6c98167a484d411e964e4bc69d`. The SHA-256 of the service-feature library test executable was `b877c7357fbc291e5e55721871242a9783e0f899cc6f74ee001bd59d82867c4e`.

The locked service-feature run passed **71 library tests and 14 integration tests**. The desktop-feature run passed those same tests plus **12 desktop tests**. The AppContainer, process, named-pipe, SQLite, and loopback fixtures ran with native Windows permissions. The provider checks used the offline provider and a local HTTP server.

```powershell
cargo test --locked --offline --features service --all-targets -- --test-threads=1 --nocapture
cargo test --locked --offline --features desktop --all-targets -- --test-threads=1
```

Use the [Phase 0 Windows build setup](phase-0.md) for the native compiler and linker configuration. Test workspaces use the ignored `target/qa-scratch` directory. The runner deletes its private copy on scope exit. The baseline comparison preserved the original QA files and pre-existing desktop edits. No test-created files appeared outside scratch locations in the final Git status.

## Scenario results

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

## Measured replay sample

| Event | Duration | Provider requests | Retries | Provider-reported tokens |
|---|---:|---:|---:|---:|
| Model turn ending in a tool call | 21 ms | 2 | 1 | Unavailable |
| Tool dispatch | Under 1 ms | 0 | 0 | — |
| Model turn ending in an answer | 24 ms | 1 | 0 | 16 |

The model-turn counts cover completion requests. The fixture also made one catalog request. Durations include local HTTP transfer and fixture delays. The replay test verified that diagnostic events omitted its key, prompt, tool argument, and output.

## Windows command startup follow-up

The original desktop journal recorded 78.8 seconds for `echo RETEST_ALIVE`. The updated runner completed the same command on this NTFS checkout in 28.4 and 27.2 seconds. An isolated fixture with 147,000 generated files completed it in 20.1 and 19.1 seconds. The locked native service suite passed 87 tests, including checks for the shared setup and execution deadline and for changes to permissions on excluded files.
