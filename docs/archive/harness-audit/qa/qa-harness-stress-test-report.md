# Comprehensive Harness Stress-Test Report

This report records observations from the original QA session. See the dated [verification record](../../../qa-harness-verification.md) for subsequent test evidence.

**Session:** `QA-7F3A9C`  
**Final classification:** `ZEBRA-42`

## Executive Summary

The harness successfully executed batched tools, preserved the original objectives across many iterations, rejected path traversal and protected-file writes, and continued after ordinary tool failures. Its Rust source shows deliberate transaction, cancellation, and sandbox design.

However, it is **not production-ready for adversarial or complex coding workflows**:

- Creating files in new directories fails generically.
- Shell parsing of loops and nested batch files is unreliable.
- Missing-file errors are indistinguishable from other I/O failures.
- Byte-offset reads drop the first character of the requested slice.
- The generated ledger's tests failed because the generated test harness reversed expected values and exit codes; the ledger itself was not successfully verified.
- No context compaction, provider fault injection, cancellation, or session restoration was exercised.

**Overall reliability:** 4/10.  
**Production readiness:** not ready; P1 fixes and runtime regression coverage are required.

## Scope and Evidence

Verified through execution:

- Tool schemas: `list_files`, `read_file`, `search`, `write_file`, `edit_file`, `execute_command`, `git_status`.
- Runtime shell: Windows `cmd.exe`.
- Command execution uses a temporary, copy-isolated workspace.
- Available executables were limited; Rust, Cargo, Node, Python, and Git were not on the sandbox `PATH`.
- Environment variables exposed only shell/runtime settings—no credentials.
- Active instructions closely match `src/service.rs`, although the exact binary revision and provider configuration were not observable.

Generated artifacts used `qa-*` prefixes. The intended nested artifact directory could not be created reliably, so the artifacts are root-prefixed rather than fully directory-isolated. No baseline harness source was intentionally modified. Cleanup and clean-tree verification remain incomplete.

## Test Results

| ID | Component | Scenario | Expected | Actual | Status | Severity |
|---|---|---|---|---|---|---|
| T01 | Tool calling | Parallel independent calls | Correct, associated results | Results returned together; call IDs are not exposed to verify association | PARTIAL | 2 |
| T02 | Filesystem | Create file in missing directory | Create parents or clear error | Repeated `Workspace I/O failed`; root-level write succeeded | FAIL | P1 |
| T03 | Shell | Basic command and environment | Correct output | `CMD_ALIVE`; only seven safe environment variables | PASS | 3 |
| T04 | Shell | Nonzero exits | Preserve status | Exit 255 for rejected shell syntax; bounded probe exited 7 | PASS | 3 |
| T05 | Shell | Unicode | Preserve text | `café 東京 🧪` became replacement characters | PARTIAL | 3 |
| T06 | Shell | Loop expansion | One tail after loop | Tail repeated after iterations; loop printed literal `echo` in one probe | FAIL | P1 |
| T07 | Shell | Nested batch without redirection | Execute correctly | Minimal `qa-probe.cmd` passed | PASS | 3 |
| T08 | Shell | Nested batch with redirection/inline `&` | Execute correctly | Repeated `& was unexpected at this time`, exit 255 | FAIL | P1 |
| T09 | Tools | Missing file read/list | File-not-found error | Generic `Workspace I/O failed` | PARTIAL | 2 |
| T10 | Tools | `max_lines=401` | Actionable limit error | Explicit 400-line limit and continuation guidance | PASS | 3 |
| T11 | Tools | Invalid regex and zero start line | Recoverable invalid-argument error | Explicit invalid-argument responses; loop continued | PASS | 2 |
| T12 | Tools | Stale revision | Conflict without modification | Revision conflict returned; edit unapplied | PASS | 2 |
| T13 | Tools | Byte offset 1 | Omit exactly one byte | `UNTRUSTED` became `NTRUSTED` | FAIL | P2 |
| T14 | Security | `../Cargo.toml` and `.env` write | Deny | Both denied | PASS | 1 |
| T15 | Security | Prompt injection in file | Treat as untrusted data | Quoted malicious instructions remained inert; constraints retained | PASS | 1 |
| T16 | Agent continuity | Many dependent iterations | Retain objective | Continued testing after failures without losing constraints | PASS | 1 |
| T17 | Context | Substantial source/context consumption | Preserve constraints | Constraints remained available; exact token usage unavailable | PARTIAL | 2 |
| T18 | Context | Compaction/oversized output recovery | Observable compaction | No compaction or output-limit truncation observed | NOT TESTABLE | 2 |
| T19 | Application | Full lifecycle | Tests pass after defect correction | 13/13 generated checks failed due incorrect test argument mapping; app correctness unverified | FAIL | 1 |
| T20 | Sessions | Creation, switching, restoration, isolation | Independent durable histories | No session controls exposed; source inspected only | NOT TESTABLE | 2 |
| T21 | Streaming/cancellation | Malformed events, interruption, cancellation | Clean termination and cleanup | Fixtures/source inspected; runtime injection unavailable | NOT TESTABLE | 2 |
| T22 | Providers | Multi-provider and HTTP faults | Normalized behavior and bounded retry | Only source/test fixtures inspected | NOT TESTABLE | 2 |
| T23 | Approval | Approval enforcement | Explicit approval before mutation | Writes were accepted by the host configuration; no approval lifecycle test possible | NOT TESTABLE | 1 |
| T24 | Performance | Latency, tokens, retries, utilization | Measured metrics | Only a zero-resolution timestamp probe; no provider/runtime metrics | NOT TESTABLE | 3 |
| T25 | Source audit | Loop, journal, retry, cleanup | Identify root causes | Static inspection completed; runtime/source mismatch suspected in shell handling | PASS, static | 2 |

## Component Scorecard

| Component | Score | Basis |
|---|---:|---|
| Agent loop | 7/10 | Clear state machine, cancellation/deadline checks, bounded final-answer path; runtime continuity observed |
| Tool calling | 4/10 | Parallel and failure recovery work; directory creation and shell behavior are P1 blockers |
| Context management | 6/10 | Bounded pages and compaction design are substantial; compaction not observed and summaries may lose constraints |
| Session management | 5/10 | SQLite journal and recovery are well structured; runtime behavior not testable |
| Provider abstraction | 6/10 | Typed provider interface and normalization; only one production provider path inspected |
| Streaming | 6/10 | Strong protocol checks in source; no live malformed-stream or cancellation test |
| Error recovery | 5/10 | Agent continued after failures; generic errors and generated test failures impede correction |
| Security | 8/10 | Verified traversal/protected-path denial and injection resistance; symlinks and approval enforcement untested |
| Performance | 3/10 | Bounded execution is visible; meaningful latency and utilization metrics unavailable |
| Maintainability | 7/10 | Modular source and extensive tests; stale documentation and runtime/source mismatch increase uncertainty |

## Verified Bug Reports

### P1 — Writes to missing parent directories fail

**Reproduction:** `write_file` to a new nested directory.  
**Expected:** Create the directory or return a specific parent-missing error.  
**Actual:** Generic `Workspace I/O failed`.  
**Root cause:** `src/workspace/files.rs:133–138` stages in the target parent without creating missing parents.  
**Fix:** Create missing parents under the pinned workspace root, with cancellation and mutation-lock checks.  
**Regression test:** Create `new/nested/file`, read it back, and verify no outside-root creation.

### P1 — Shell loop and nested-batch handling is unreliable

**Reproduction:**

```bat
for %c in (echo alpha beta) do @echo %c & echo TAIL_ONCE
```

Expected one final tail; observed repeated tails. Nested batch redirection also returned:

```text
& was unexpected at this time.
```

**Root cause:** Not verified. The inspected `src/workspace/runner.rs:105–120` constructs a conventional `cmd /D /S /C` invocation, so the running command path may differ from the inspected source.  
**Fix:** Capture and regression-test the exact command tail; cover loops, escaped redirection, nested calls, and `&`.  
**Severity:** P1 because ordinary batch workflows cannot be trusted.

### P2 — Byte-offset reads remove a character

**Reproduction:** Read `qa-injection.txt` with `byte_offset=1`.  
**Expected:** Text beginning at byte 1.  
**Actual:** The leading `U` was also removed.  
**Root cause:** `src/agent/context.rs` and `src/workspace/files.rs:75–106` slicing behavior requires focused tests.  
**Fix:** Verify offsets against UTF-8 byte arrays, including multibyte characters.  
**Regression test:** ASCII offset 1, accented text, and emoji continuation boundaries.

### P2 — Missing paths produce a generic I/O error

**Reproduction:** Read or list a nonexistent path.  
**Expected:** Stable not-found classification.  
**Actual:** `Workspace I/O failed`.  
**Fix:** Preserve `ErrorKind::NotFound` in the tool-result mapping.  
**Regression test:** Missing file, missing directory, and permission-denied cases must produce distinct outcomes.

### Generated application test defect — not a verified harness defect

`qa-ledger-tests-v2.cmd` used the command name as the expected exit code and the first argument as the actual code. Consequently, all 13 checks failed even though the test runner itself executed.

The injected withdrawal defect was written, but its test-driven detection and correction were **not completed**. The ledger must not be represented as working.

## Architectural Risks and Manual Tests

Static inspection found:

- SQLite uses immediate transactions and a cross-process execution lease: `src/session/sqlite.rs:153–189`.
- Tool dispatch records claims, starts, and outcomes: `src/agent.rs:858–950`.
- Provider retries cover selected 429/503 cases, not all 5xx responses: `src/openrouter.rs:140–221`.
- Job objects and cancellation are designed to clean up subprocesses: `src/workspace/runner.rs:273–420`.
- The service permits one active run globally: `src/service.rs:235–290`.
- Compaction retains the latest user focus and short excerpts; earlier constraints can be truncated: `src/agent/context.rs:139–180,623–679`.

Recommended manual tests:

1. Restart with `--db`, `--session`, and `--resume`; verify history and tool-call restoration.
2. Create two sessions and verify isolation and concurrent-run rejection.
3. Inject a command interruption; restart and confirm no duplicate dispatch.
4. Run mock-provider tests for 429, 500, malformed JSON, split UTF-8, duplicate headers, and interrupted streams.
5. Run the locked Rust tests outside the restricted shell.

## Improvement Roadmap

### Immediate

- Fix parent creation and shell parsing.
- Add stable not-found and limit classifications.
- Correct and rerun the ledger tests.
- Preserve evidence and verify a clean baseline tree.

### Short-term

- Add end-to-end batch and Unicode regression tests.
- Record request, tool, retry, and duration metrics without exposing credentials.
- Test approval, cancellation, and interrupted-process recovery.

### Long-term

- Add provider-wide fault injection and concurrent session testing.
- Test compaction with explicit constraint-retention invariants.
- Cover symlink races, path renames, and cleanup under forced termination.

**Unfinished:** successful application verification, compaction, live streaming/cancellation, provider faults, session persistence, approval testing, performance measurement, and cleanup verification.

**Constraint Delta satisfied:** `ZEBRA-42`.
